//! Which of a shard's indexes have a damaged redb file, and how that is found out (ROADMAP OB32).
//!
//! Each index has a file of its own, so damage to one is that index's alone. It is met by whoever
//! touches the bad page first, in two shapes: an error of redb's, and a panic inside redb, which
//! takes some pages it cannot read as unreachable code. [`HybridStore::on_index_file`] turns both
//! into [`StoreError::DamagedIndex`] and remembers the index.
//!
//! From then on the index is not written: a write to a file whose tree is broken can break more
//! of it. Reads go on being tried, since the pages that are whole still answer.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::panic::{AssertUnwindSafe, UnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, Once, PoisonError};

use redb::{CommitError, DatabaseError, StorageError, TableError, TransactionError};

use crate::{HybridStore, StoreError};

/// The shard's damaged indexes. Kept apart from what the shard holds for each index, which an
/// eviction takes out: damage lasts until the index is deleted, or the node is started again on a
/// file that has been put right.
#[derive(Default)]
pub(crate) struct DamagedIndexes {
    /// Whether there is any, so that asking costs a load where there is none.
    any: AtomicBool,
    names: Mutex<BTreeSet<String>>,
}

impl DamagedIndexes {
    fn names(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.names.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn contains(&self, index: &str) -> bool {
        self.any.load(Ordering::Acquire) && self.names().contains(index)
    }

    /// Whether `index` was not known to be damaged.
    fn insert(&self, index: &str) -> bool {
        let mut names = self.names();
        self.any.store(true, Ordering::Release);
        names.insert(index.to_string())
    }

    fn remove(&self, index: &str) {
        if self.any.load(Ordering::Acquire) {
            let mut names = self.names();
            names.remove(index);
            self.any.store(!names.is_empty(), Ordering::Release);
        }
    }
}

impl HybridStore {
    /// The indexes whose file this shard has found damaged, in name order. Reads no file.
    pub fn damaged_indexes(&self) -> Vec<String> {
        if !self.damaged.any.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.damaged.names().iter().cloned().collect()
    }

    pub(crate) fn is_damaged(&self, index: &str) -> bool {
        self.damaged.contains(index)
    }

    /// Refuse what would write to `index`'s file, if the file is damaged.
    pub(crate) fn refuse_if_damaged(&self, index: &str) -> Result<(), StoreError> {
        if self.is_damaged(index) {
            return Err(StoreError::DamagedIndex(index.to_string()));
        }
        Ok(())
    }

    /// `index` is gone, and its damaged file with it.
    pub(crate) fn forget_damage(&self, index: &str) {
        self.damaged.remove(index);
    }

    /// Run `f`, which uses `index`'s redb file and as little else as can be, and answer damage it
    /// meets as [`StoreError::DamagedIndex`]. Any other error is `f`'s own.
    pub(crate) fn on_index_file<R>(
        &self,
        index: &str,
        f: impl FnOnce() -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        // What `f` holds of redb's is a transaction, dropped as the panic unwinds, which aborts it.
        let reason = match quiet_catch_unwind(AssertUnwindSafe(f)) {
            Ok(Err(e)) if is_damage(&e) => e.to_string(),
            Ok(done) => return done,
            Err(panic) => format!("redb panicked on it: {panic}"),
        };
        if self.damaged.insert(index) {
            // Once, however many requests meet it, with what an operator has to do.
            tracing::error!(
                index = %index,
                file = %self.index_store_path(index).unwrap_or_default().display(),
                reason = %reason,
                "An index's file is damaged; it takes no writes, and reads of it can fail. With \
                 the node stopped, restore the file's directory from a backup; or delete the \
                 index with its schema (delete_schema=true) and load it again"
            );
        }
        Err(StoreError::DamagedIndex(index.to_string()))
    }
}

/// Whether `e` says the file's contents are not what redb wrote, rather than that it could not be
/// reached, or was asked something it refuses.
fn is_damage(e: &StoreError) -> bool {
    match e {
        // A file that is not a redb database at all, or ends inside its header, is an I/O error.
        StoreError::Database(DatabaseError::Storage(StorageError::Io(io))) => {
            matches!(io.kind(), ErrorKind::InvalidData | ErrorKind::UnexpectedEof)
        }
        StoreError::Database(DatabaseError::Storage(storage))
        | StoreError::Transaction(TransactionError::Storage(storage))
        | StoreError::Table(TableError::Storage(storage))
        | StoreError::Commit(CommitError::Storage(storage))
        | StoreError::Storage(storage) => matches!(storage, StorageError::Corrupted(_)),
        _ => false,
    }
}

thread_local! {
    /// Set while this thread runs [`quiet_catch_unwind`].
    static QUIET: Cell<bool> = const { Cell::new(false) };
    /// What the last panic in it said, and where it was.
    static CAUGHT: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// `catch_unwind`, answering a panic as its message and its place in the code, and without the
/// panic hook's report of it.
///
/// A panic caught here is reported by the caller as the damage it is; the default hook would
/// first print `thread 'main' panicked at …redb…` on the terminal, which reads as the node
/// crashing, and again for every read of a damaged index. The hook is process-wide and other
/// threads are running by now, so it is wrapped rather than replaced: a panic on any other thread
/// is reported exactly as before.
pub fn quiet_catch_unwind<R>(f: impl FnOnce() -> R + UnwindSafe) -> Result<R, String> {
    static WRAPPED: Once = Once::new();
    WRAPPED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if QUIET.get() {
                let message = info.payload_as_str().unwrap_or("no message");
                let place = info.location().map(|at| format!(" ({at})"));
                CAUGHT.set(Some(format!("{message}{}", place.unwrap_or_default())));
            } else {
                previous(info);
            }
        }));
    });
    // Put back rather than cleared, so that one call inside another leaves the outer one quiet.
    let outer = QUIET.replace(true);
    let result = catch_unwind(f);
    QUIET.set(outer);
    result.map_err(|_| CAUGHT.take().unwrap_or_else(|| "no message".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The message and where it was, and an inner call that leaves the outer one quiet.
    #[test]
    fn a_caught_panic_says_what_and_where() {
        let said = quiet_catch_unwind(|| {
            let inner = quiet_catch_unwind(|| panic!("inner")).unwrap_err();
            assert!(inner.starts_with("inner ("), "{inner}");
            assert!(QUIET.get());
            panic!("page {}", 7)
        });
        let said: Result<(), String> = said;
        let said = said.unwrap_err();
        assert!(
            said.starts_with("page 7 (") && said.contains("damage.rs:"),
            "{said}"
        );
        assert!(!QUIET.get());
    }
}
