//! Everything a shard holds in memory for its indexes, in one map keyed by index name
//! (ROADMAP N15).
//!
//! It used to be eighteen fields of [`HybridStore`](crate::HybridStore), each a map keyed by
//! the same name. An eviction listed them by hand, shutdown cleared a different subset, and the
//! locks (opening, the schema row, reader reloads, and since F13 the redb file) were never removed — so they grew with
//! every index name ever used, and tenants choose index names. Here an index's state is one
//! entry: what it holds ([`Held`]) is taken out as a whole, and the entry itself goes once
//! nothing is held and none of its locks is in use.
//!
//! **No guard on the map leaves this module.** Every method looks up, clones out what it
//! needs, and releases the map's shard lock before it returns, so no caller can hold one entry
//! while it waits on another, or on a writer. That is the shape OB14 deadlocked on, and with
//! one map in place of eighteen every index on a shard shares the same shard locks. A closure
//! run under a shard lock here touches only the entry it was given, and never drops anything
//! costly: what is removed is returned, and dropped by the caller after the lock is released.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dashmap::DashMap;
use parking_lot::ArcMutexGuard;
use redb::Database;
use tantivy::index::SegmentId;
use tantivy::{IndexReader, IndexWriter};

use crate::cache_pool::CacheGrant;
use crate::doc_codec::DocDict;
use crate::search::{IndexSizeCache, MetaProbe, MetaStamp};
use crate::store::NOTHING_PENDING;
use crate::{IndexSchema, IndexWarmupState, SchemaFields};

/// A shared handle to an index's writer; the mutex is what a write holds for its whole batch.
pub(crate) type WriterArc = Arc<Mutex<IndexWriter>>;

/// One of an index's locks. A lock serializes work on its index *name*, so it lives as long as
/// anyone holds or waits on it, past an eviction or a drop of what the index held.
type NameLock = Arc<parking_lot::Mutex<()>>;

/// Which of an index's four locks.
#[derive(Clone, Copy)]
pub(crate) enum IndexLock {
    /// Serializes opening the index, and — held into the write that follows the open — its
    /// close; see `HybridStore::get_or_create_index`.
    Init,
    /// Serializes every read-modify-write of the index's schema row; see
    /// `HybridStore::lock_schema`.
    Schema,
    /// Serializes the reader's reloads and its first open; see `HybridStore::reload_lock`.
    Reload,
    /// Serializes opening, creating and deleting the index's redb file; see
    /// `HybridStore::with_index_db`. Taken last: whoever holds it takes no other lock of any
    /// index, so it can be taken while holding any of the others.
    File,
}

/// Every index's state on this shard, and the open-index bookkeeping the LRU cap reads.
pub(crate) struct IndexStates {
    map: DashMap<String, IndexState>,
    /// How many entries are open (their `last_used` set): the number `max_open_indexes` bounds.
    /// Moved only under the entry's shard lock, with the mark it counts.
    open: AtomicUsize,
    /// Monotonic counter stamped onto an index each time it is used.
    ///
    /// A counter and not a clock. LRU needs an ordering and nothing more, and an atomic
    /// increment is free next to the work it is ordering, while `Instant::now` on the hot read
    /// path is the mistake M0-j already caught once.
    tick: AtomicU64,
}

/// One index name's entry: its locks, and what this shard holds for it.
struct IndexState {
    init: NameLock,
    schema: NameLock,
    reload: NameLock,
    file: NameLock,
    /// `None` when nothing is held. An entry whose `held` is `None` and whose locks nobody
    /// holds or waits on is removed.
    held: Option<Held>,
}

impl IndexState {
    fn new() -> Self {
        Self {
            init: NameLock::default(),
            schema: NameLock::default(),
            reload: NameLock::default(),
            file: NameLock::default(),
            held: None,
        }
    }

    fn lock(&self, which: IndexLock) -> &NameLock {
        match which {
            IndexLock::Init => &self.init,
            IndexLock::Schema => &self.schema,
            IndexLock::Reload => &self.reload,
            IndexLock::File => &self.file,
        }
    }

    /// Whether only this entry refers to its locks. Every other reference is a clone taken
    /// under the map's shard lock, so with that lock held for writing this cannot change.
    fn locks_unused(&self) -> bool {
        [&self.init, &self.schema, &self.reload, &self.file]
            .into_iter()
            .all(|lock| Arc::strong_count(lock) == 1)
    }

    fn idle(&self) -> bool {
        self.held.is_none() && self.locks_unused()
    }

    fn held_mut(&mut self) -> &mut Held {
        self.held.get_or_insert_with(Held::default)
    }
}

/// What this shard holds in memory for one index: taken out as a whole when the index is
/// evicted, dropped or the store shuts down, so nothing is left behind by a list that missed it.
#[derive(Default)]
pub(crate) struct Held {
    /// Set while the index is open — its file, a writer or a reader was opened for it — to the
    /// tick of its last use; what LRU orders by.
    last_used: Option<AtomicU64>,
    /// The index's redb file, held while the index is open, and only then: closing the index
    /// closes it.
    db: Option<Arc<Database>>,
    /// The file's share of the shard's cache, given back when the file is let go. After `db`, so
    /// that it is dropped after it.
    cache: Option<HeldCache>,
    writer: Option<WriterArc>,
    reader: Option<IndexReader>,
    /// What the reader last saw of the index's `meta.json`; see
    /// `HybridStore::refresh_if_merged`.
    meta_probe: Option<Arc<MetaProbe>>,
    /// The last WAL sequence handed out. Seeded when the writer opens.
    seq: Option<AtomicU64>,
    /// Operations since the last commit — what a commit is decided on.
    operations: AtomicU64,
    /// Bytes written since the last commit — the documents and their WAL entries — which is
    /// what a restart would replay.
    uncommitted_bytes: AtomicU64,
    /// Deletes since the last commit. The searcher still holds those documents, so a delete by
    /// query checks its matches against the store while this is not zero.
    uncommitted_deletes: AtomicU64,
    /// When the oldest uncommitted operation was counted, in milliseconds on the commit clock,
    /// or `NOTHING_PENDING`.
    pending_since: AtomicU64,
    schema: Option<Arc<IndexSchema>>,
    fields: Option<SchemaFields>,
    /// The document dictionary as last read from or written to its table. May be behind the
    /// table, never ahead of it.
    doc_dict: Option<Arc<DocDict>>,
    /// The segments of the searcher last warmed; the next warm-up opens only the others.
    warmed_segments: Arc<HashSet<SegmentId>>,
    warmup_state: Option<IndexWarmupState>,
    /// The cached sizes, `[fast, full]`: without and with the redb data size.
    sizes: [Option<IndexSizeCache>; 2],
}

/// A held file's share of the cache, and when it was last weighed against its size.
struct HeldCache {
    grant: CacheGrant,
    /// The pool's `returns` when the share was last weighed.
    weighed_at: AtomicU64,
}

impl Held {
    /// The index's redb file, if it was open.
    pub(crate) fn db(&self) -> Option<&Arc<Database>> {
        self.db.as_ref()
    }
}

/// One of an index's locks, held. Releasing it removes the index's entry if that leaves the
/// entry idle, which is what keeps a name that only ever took a lock from staying in the map.
pub(crate) struct IndexLockGuard<'a> {
    states: &'a IndexStates,
    index: &'a str,
    held: Option<ArcMutexGuard<parking_lot::RawMutex, ()>>,
}

impl Drop for IndexLockGuard<'_> {
    fn drop(&mut self) {
        // Released first, so this guard's own reference is not what keeps the entry.
        self.held.take();
        self.states.forget_if_idle(self.index);
    }
}

impl IndexStates {
    pub(crate) fn new() -> Self {
        Self {
            map: DashMap::new(),
            open: AtomicUsize::new(0),
            tick: AtomicU64::new(0),
        }
    }

    /// `f` over what `index` holds, under its shard's read lock; `None` when it holds nothing.
    fn read<R>(&self, index: &str, f: impl FnOnce(&Held) -> Option<R>) -> Option<R> {
        let state = self.map.get(index)?;
        f(state.held.as_ref()?)
    }

    /// `f` over what `index` holds, creating the entry if there is none, under its shard's write
    /// lock. For what sets a value; what only removes one uses [`Self::modify`], which creates
    /// nothing.
    fn write<R>(&self, index: &str, f: impl FnOnce(&mut Held) -> R) -> R {
        let mut state = self
            .map
            .entry(index.to_string())
            .or_insert_with(IndexState::new);
        f(state.held_mut())
    }

    /// `f` over what `index` holds, if it holds anything, under its shard's write lock.
    fn modify<R>(&self, index: &str, f: impl FnOnce(&mut Held) -> R) -> Option<R> {
        let mut state = self.map.get_mut(index)?;
        state.held.as_mut().map(f)
    }

    // ---- Locks -------------------------------------------------------------------------------

    /// A reference to one of `index`'s locks, taken under the map's shard lock so the entry
    /// cannot be judged idle and removed between the lookup and the clone.
    fn name_lock(&self, index: &str, which: IndexLock) -> NameLock {
        if let Some(state) = self.map.get(index) {
            return Arc::clone(state.lock(which));
        }
        let state = self
            .map
            .entry(index.to_string())
            .or_insert_with(IndexState::new);
        Arc::clone(state.lock(which))
    }

    /// Take one of `index`'s locks, waiting for it. The map is not locked while this waits.
    pub(crate) fn lock<'a>(&'a self, index: &'a str, which: IndexLock) -> IndexLockGuard<'a> {
        let lock = self.name_lock(index, which);
        IndexLockGuard {
            states: self,
            index,
            held: Some(lock.lock_arc()),
        }
    }

    /// Take one of `index`'s locks if it is free; `None`, waiting for nothing, if it is not.
    pub(crate) fn try_lock<'a>(
        &'a self,
        index: &'a str,
        which: IndexLock,
    ) -> Option<IndexLockGuard<'a>> {
        let lock = self.name_lock(index, which);
        let held = lock.try_lock_arc()?;
        Some(IndexLockGuard {
            states: self,
            index,
            held: Some(held),
        })
    }

    /// Remove `index`'s entry if it holds nothing and nobody holds or waits on its locks.
    fn forget_if_idle(&self, index: &str) {
        // Looked at under the read lock first: the common release finds the index still holding
        // something, and need not queue for the write lock to learn it.
        if self.map.get(index).is_some_and(|state| state.idle()) {
            self.map.remove_if(index, |_, state| state.idle());
        }
    }

    // ---- What the index holds, as a whole ----------------------------------------------------

    /// Take out everything this shard holds for `index`, leaving its locks to whoever holds
    /// them. The caller drops what is returned, after the map's lock is released: the last
    /// reference to a writer joins its indexing threads when it goes.
    pub(crate) fn take(&self, index: &str) -> Option<Held> {
        let mut taken = None;
        self.map.remove_if_mut(index, |_, state| {
            taken = state.held.take();
            if taken.as_ref().is_some_and(|held| held.last_used.is_some()) {
                self.open.fetch_sub(1, Ordering::Relaxed);
            }
            state.locks_unused()
        });
        taken
    }

    /// [`Self::take`], unless someone else is using the index's file: then nothing is taken,
    /// and `None` is returned. What closing an index takes: redb refuses to open a file this
    /// process already has open, so a file closed while a read still held it could not be
    /// opened again until that read ended.
    pub(crate) fn take_unshared(&self, index: &str) -> Option<Option<Held>> {
        let mut taken = Some(None);
        self.map.remove_if_mut(index, |_, state| {
            let shared = state
                .held
                .as_ref()
                .and_then(|held| held.db.as_ref())
                .is_some_and(|db| Arc::strong_count(db) > 1);
            if shared {
                taken = None;
                return false;
            }
            let held = state.held.take();
            if held.as_ref().is_some_and(|held| held.last_used.is_some()) {
                self.open.fetch_sub(1, Ordering::Relaxed);
            }
            taken = Some(held);
            state.locks_unused()
        });
        taken
    }

    /// [`Self::take`], except the index's file: open, it stays open, and the index with it.
    ///
    /// For what goes on to use the file. A read may hold it for as long as it likes, and redb
    /// refuses to open a file this process still has open: closed here, the file could not be
    /// opened again until that read ended.
    pub(crate) fn take_all_but_db(&self, index: &str) -> (Option<Held>, Option<Arc<Database>>) {
        let mut taken = None;
        let mut db = None;
        self.map.remove_if_mut(index, |_, state| {
            taken = state.held.take();
            if let Some(held) = taken.as_mut() {
                db = held.db.take();
                if db.is_some() {
                    state.held = Some(Held {
                        last_used: held.last_used.take(),
                        db: db.clone(),
                        cache: held.cache.take(),
                        ..Held::default()
                    });
                } else if held.last_used.is_some() {
                    self.open.fetch_sub(1, Ordering::Relaxed);
                }
            }
            state.held.is_none() && state.locks_unused()
        });
        (taken, db)
    }

    /// Take out everything held for every index, as [`Self::take`] does for one.
    pub(crate) fn take_all(&self) -> Vec<Held> {
        let mut taken = Vec::new();
        self.map.retain(|_, state| {
            if let Some(held) = state.held.take() {
                if held.last_used.is_some() {
                    self.open.fetch_sub(1, Ordering::Relaxed);
                }
                taken.push(held);
            }
            !state.locks_unused()
        });
        taken
    }

    // ---- The open set ------------------------------------------------------------------------

    /// Stamp `index` as just used, if it is open; whether it is.
    pub(crate) fn touch(&self, index: &str) -> bool {
        self.read(index, |held| {
            held.last_used.as_ref().map(|last| self.stamp(last))
        })
        .is_some()
    }

    fn stamp(&self, last_used: &AtomicU64) {
        let tick = self.tick.fetch_add(1, Ordering::Relaxed);
        last_used.store(tick, Ordering::Relaxed);
    }

    /// Mark `index` open, used now.
    pub(crate) fn mark_open(&self, index: &str) {
        let tick = self.tick.fetch_add(1, Ordering::Relaxed);
        self.write(index, |held| match &held.last_used {
            Some(last) => last.store(tick, Ordering::Relaxed),
            None => {
                held.last_used = Some(AtomicU64::new(tick));
                self.open.fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    pub(crate) fn is_open(&self, index: &str) -> bool {
        self.read(index, |held| held.last_used.as_ref().map(|_| ()))
            .is_some()
    }

    pub(crate) fn open_count(&self) -> usize {
        self.open.load(Ordering::Relaxed)
    }

    /// The least recently used open index that can be closed without waiting on anyone, other
    /// than `exclude` and those in `busy`, which the caller has tried and could not close: not
    /// one whose writer a write holds, not one whose file a read holds, and not one being opened
    /// (its init lock held). With `writers_too` false, not one that holds a writer at all.
    pub(crate) fn coldest_closable(
        &self,
        exclude: &str,
        busy: &[String],
        writers_too: bool,
    ) -> Option<String> {
        let mut coldest: Option<(u64, String)> = None;
        for entry in self.map.iter() {
            let (name, state) = (entry.key(), entry.value());
            let Some(held) = &state.held else { continue };
            let Some(last_used) = &held.last_used else {
                continue;
            };
            if name == exclude || busy.contains(name) {
                continue;
            }
            // A long read keeps its index coldest for as long as it runs: it would be chosen,
            // and refused, by every admission until then.
            if held.db.as_ref().is_some_and(|db| Arc::strong_count(db) > 1) {
                continue;
            }
            if let Some(writer) = &held.writer
                && (!writers_too || writer.try_lock().is_err())
            {
                continue;
            }
            // `get_or_create_index` marks its index open before it finishes building the
            // writer, so closing a name whose init lock is held would drop what the holder is
            // about to fill and leave it open but unaccounted.
            if state.init.is_locked() {
                continue;
            }
            let used = last_used.load(Ordering::Relaxed);
            if coldest.as_ref().is_none_or(|(best, _)| used < *best) {
                coldest = Some((used, name.clone()));
            }
        }
        coldest.map(|(_, name)| name)
    }

    // ---- The file ----------------------------------------------------------------------------

    /// The index's redb file, if it is open.
    pub(crate) fn db(&self, index: &str) -> Option<Arc<Database>> {
        self.read(index, |held| held.db.clone())
    }

    /// Hold `db` as the index's file, and mark the index open if it is not: a held file is
    /// what closing the index closes, so it is never held by an index outside the open set.
    /// The caller holds the index's file lock, so no other file can be installed meanwhile.
    pub(crate) fn install_db(
        &self,
        index: &str,
        db: Arc<Database>,
        grant: CacheGrant,
        returns: u64,
    ) {
        let tick = self.tick.fetch_add(1, Ordering::Relaxed);
        let replaced = self.write(index, |held| {
            match &held.last_used {
                Some(last) => last.store(tick, Ordering::Relaxed),
                None => {
                    held.last_used = Some(AtomicU64::new(tick));
                    self.open.fetch_add(1, Ordering::Relaxed);
                }
            }
            let cache = HeldCache {
                grant,
                weighed_at: AtomicU64::new(returns),
            };
            (held.db.replace(db), held.cache.replace(cache))
        });
        drop(replaced);
    }

    /// The held file's share of the cache in bytes, and the pool's `returns` when it was last
    /// weighed; `None` when the file is not open.
    pub(crate) fn cache(&self, index: &str) -> Option<(u64, u64)> {
        self.read(index, |held| {
            let cache = held.cache.as_ref()?;
            Some((
                cache.grant.bytes(),
                cache.weighed_at.load(Ordering::Relaxed),
            ))
        })
    }

    /// Record that the held file's share was weighed when the pool's `returns` was this.
    pub(crate) fn cache_weighed(&self, index: &str, returns: u64) {
        self.read(index, |held| {
            held.cache
                .as_ref()
                .map(|cache| cache.weighed_at.store(returns, Ordering::Relaxed))
        });
    }

    /// Take the index's file out, to be reopened with another cache, unless someone is using it.
    /// The index stays open: the caller holds its file lock until a file is back.
    pub(crate) fn take_db_unshared(&self, index: &str) -> Option<(Arc<Database>, CacheGrant)> {
        self.modify(index, |held| {
            if Arc::strong_count(held.db.as_ref()?) > 1 {
                return None;
            }
            Some((held.db.take()?, held.cache.take()?.grant))
        })
        .flatten()
    }

    // ---- The writer --------------------------------------------------------------------------

    pub(crate) fn writer(&self, index: &str) -> Option<WriterArc> {
        self.read(index, |held| held.writer.clone())
    }

    pub(crate) fn has_writer(&self, index: &str) -> bool {
        self.read(index, |held| held.writer.as_ref().map(|_| ()))
            .is_some()
    }

    /// The writer and the field handles, when both are cached: the fast path of an open.
    pub(crate) fn writer_and_fields(&self, index: &str) -> Option<(WriterArc, SchemaFields)> {
        self.read(index, |held| {
            Some((held.writer.clone()?, held.fields.clone()?))
        })
    }

    /// Whether `writer` is still the writer held for `index`.
    pub(crate) fn is_writer(&self, index: &str, writer: &WriterArc) -> bool {
        self.read(index, |held| {
            held.writer
                .as_ref()
                .filter(|held| Arc::ptr_eq(held, writer))
                .map(|_| ())
        })
        .is_some()
    }

    /// Detach `index`'s writer, whatever it is.
    pub(crate) fn take_writer(&self, index: &str) -> Option<WriterArc> {
        self.modify(index, |held| held.writer.take()).flatten()
    }

    /// Detach `index`'s writer if it is still `writer`; whether it was.
    pub(crate) fn retire_writer(&self, index: &str, writer: &WriterArc) -> bool {
        self.modify(index, |held| {
            let current = held.writer.as_ref().is_some_and(|w| Arc::ptr_eq(w, writer));
            current.then(|| held.writer.take())
        })
        .flatten()
        .is_some()
    }

    /// Cache a writer just opened, with the field handles it resolves against.
    pub(crate) fn install_writer(&self, index: &str, writer: WriterArc, fields: SchemaFields) {
        let replaced = self.write(index, |held| {
            held.fields = Some(fields);
            held.writer.replace(writer)
        });
        drop(replaced);
    }

    // ---- The reader --------------------------------------------------------------------------

    pub(crate) fn reader(&self, index: &str) -> Option<IndexReader> {
        self.read(index, |held| held.reader.clone())
    }

    /// Detach `index`'s reader; the caller drops it, after the map's lock is released.
    pub(crate) fn take_reader(&self, index: &str) -> Option<IndexReader> {
        self.modify(index, |held| held.reader.take()).flatten()
    }

    /// Cache a reader just opened, unless one is cached already; the one cached either way.
    pub(crate) fn install_reader(&self, index: &str, reader: IndexReader) -> IndexReader {
        let (cached, unused) = self.write(index, |held| match &held.reader {
            Some(cached) => (cached.clone(), Some(reader)),
            None => {
                held.reader = Some(reader.clone());
                (reader, None)
            }
        });
        // A reader that lost the race is dropped here, outside the map's lock.
        drop(unused);
        cached
    }

    pub(crate) fn meta_probe(&self, index: &str) -> Option<Arc<MetaProbe>> {
        self.read(index, |held| held.meta_probe.clone())
    }

    /// Record `stamp` as what the reader has seen of `meta.json`.
    pub(crate) fn note_meta_seen(&self, index: &str, stamp: Option<MetaStamp>) {
        self.write(index, |held| match &held.meta_probe {
            Some(probe) => probe.see(stamp),
            None => held.meta_probe = Some(Arc::new(MetaProbe::new(stamp))),
        });
    }

    // ---- Sequences and the commit counters ---------------------------------------------------

    /// Set the sequence counter to `seed()`, unless it is already set.
    pub(crate) fn seed_seq(&self, index: &str, seed: impl FnOnce() -> u64) {
        self.write(index, |held| {
            if held.seq.is_none() {
                held.seq = Some(AtomicU64::new(seed()));
            }
        });
    }

    /// The last sequence handed out, if the counter is set.
    pub(crate) fn seq(&self, index: &str) -> Option<u64> {
        self.read(index, |held| {
            held.seq.as_ref().map(|seq| seq.load(Ordering::SeqCst))
        })
    }

    /// Reserve `count` sequences; the last one handed out before them, or `None` when the
    /// counter is not set.
    pub(crate) fn reserve_seqs(&self, index: &str, count: u64) -> Option<u64> {
        self.read(index, |held| {
            held.seq
                .as_ref()
                .map(|seq| seq.fetch_add(count, Ordering::SeqCst))
        })
    }

    /// Count `operations`, of `bytes` in all and `deletes` of them deletes, toward the next
    /// commit.
    pub(crate) fn add_operations(&self, index: &str, operations: u64, bytes: u64, deletes: u64) {
        let add = |held: &Held| {
            // Before the operations, which is the count a commit is decided on: a commit that
            // sees the operations then resets a delete count that already includes them.
            if deletes > 0 {
                held.uncommitted_deletes
                    .fetch_add(deletes, Ordering::SeqCst);
            }
            held.operations.fetch_add(operations, Ordering::SeqCst);
            held.uncommitted_bytes.fetch_add(bytes, Ordering::Relaxed);
        };
        let counted = self
            .read(index, |held| {
                add(held);
                Some(())
            })
            .is_some();
        if !counted {
            self.write(index, |held| add(held));
        }
    }

    pub(crate) fn operations(&self, index: &str) -> u64 {
        self.read(index, |held| Some(held.operations.load(Ordering::SeqCst)))
            .unwrap_or(0)
    }

    pub(crate) fn uncommitted_bytes(&self, index: &str) -> u64 {
        self.read(index, |held| {
            Some(held.uncommitted_bytes.load(Ordering::Relaxed))
        })
        .unwrap_or(0)
    }

    pub(crate) fn uncommitted_deletes(&self, index: &str) -> u64 {
        self.read(index, |held| {
            Some(held.uncommitted_deletes.load(Ordering::SeqCst))
        })
        .unwrap_or(0)
    }

    /// Zero the counters after a commit; the next operation starts a fresh interval.
    pub(crate) fn reset_operations(&self, index: &str) {
        self.read(index, |held| {
            held.operations.store(0, Ordering::SeqCst);
            held.uncommitted_bytes.store(0, Ordering::Relaxed);
            held.uncommitted_deletes.store(0, Ordering::SeqCst);
            held.pending_since.store(NOTHING_PENDING, Ordering::Relaxed);
            Some(())
        });
    }

    /// When the oldest uncommitted operation arrived, on the commit clock: `now` if it is the
    /// first since the last commit, which starts the clock there.
    pub(crate) fn start_pending_clock(&self, index: &str, now: u64) -> u64 {
        let start = |held: &Held| {
            let _ = held.pending_since.compare_exchange(
                NOTHING_PENDING,
                now,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            held.pending_since.load(Ordering::Relaxed)
        };
        match self.read(index, |held| Some(start(held))) {
            Some(since) => since,
            None => self.write(index, |held| start(held)),
        }
    }

    /// When the oldest uncommitted operation arrived, or `NOTHING_PENDING`.
    #[cfg(test)]
    pub(crate) fn pending_since(&self, index: &str) -> u64 {
        self.read(index, |held| {
            Some(held.pending_since.load(Ordering::Relaxed))
        })
        .unwrap_or(NOTHING_PENDING)
    }

    /// The indexes with operations not yet committed.
    pub(crate) fn pending_operations(&self) -> Vec<String> {
        self.map
            .iter()
            .filter(|entry| {
                entry
                    .held
                    .as_ref()
                    .is_some_and(|held| held.operations.load(Ordering::SeqCst) > 0)
            })
            .map(|entry| entry.key().clone())
            .collect()
    }

    // ---- The schema and the field handles ----------------------------------------------------

    pub(crate) fn schema(&self, index: &str) -> Option<Arc<IndexSchema>> {
        self.read(index, |held| held.schema.clone())
    }

    pub(crate) fn set_schema(&self, index: &str, schema: Arc<IndexSchema>) {
        self.write(index, |held| held.schema = Some(schema));
    }

    /// Cache `loaded` unless a schema is cached already; the one cached either way.
    pub(crate) fn schema_or_insert(&self, index: &str, loaded: IndexSchema) -> Arc<IndexSchema> {
        self.write(index, |held| {
            Arc::clone(held.schema.get_or_insert_with(|| Arc::new(loaded)))
        })
    }

    /// Cache `schema`, and drop the field handles so they are rebuilt against the index.
    pub(crate) fn set_schema_forget_fields(&self, index: &str, schema: Arc<IndexSchema>) {
        self.write(index, |held| {
            held.schema = Some(schema);
            held.fields = None;
        });
    }

    /// Drop the cached schema and field handles.
    pub(crate) fn forget_schema(&self, index: &str) {
        self.modify(index, |held| {
            held.schema = None;
            held.fields = None;
        });
    }

    pub(crate) fn fields(&self, index: &str) -> Option<SchemaFields> {
        self.read(index, |held| held.fields.clone())
    }

    pub(crate) fn set_fields(&self, index: &str, fields: SchemaFields) {
        self.write(index, |held| held.fields = Some(fields));
    }

    // ---- The document dictionary -------------------------------------------------------------

    pub(crate) fn doc_dict(&self, index: &str) -> Option<Arc<DocDict>> {
        self.read(index, |held| held.doc_dict.clone())
    }

    /// Cache `dict` if `still_current()` and the cache holds less of it. `still_current` runs
    /// under the entry's write lock, so a forget that moves what it reads before it takes that
    /// lock either makes this refuse or removes what this put.
    pub(crate) fn publish_doc_dict(
        &self,
        index: &str,
        dict: &Arc<DocDict>,
        still_current: impl FnOnce() -> bool,
    ) {
        let refused = {
            let mut state = self
                .map
                .entry(index.to_string())
                .or_insert_with(IndexState::new);
            let refused = !still_current();
            if !refused {
                let held = state.held_mut();
                if held
                    .doc_dict
                    .as_ref()
                    .is_none_or(|cached| cached.len() < dict.len())
                {
                    held.doc_dict = Some(Arc::clone(dict));
                }
            }
            refused
        };
        // The entry may have been made for this call alone.
        if refused {
            self.forget_if_idle(index);
        }
    }

    pub(crate) fn forget_doc_dict(&self, index: &str) {
        self.modify(index, |held| held.doc_dict = None);
    }

    // ---- Warming -----------------------------------------------------------------------------

    /// The segments last warmed; none for an index not warmed since it was opened.
    pub(crate) fn warmed_segments(&self, index: &str) -> Arc<HashSet<SegmentId>> {
        self.read(index, |held| Some(Arc::clone(&held.warmed_segments)))
            .unwrap_or_default()
    }

    pub(crate) fn set_warmed_segments(&self, index: &str, segments: HashSet<SegmentId>) {
        self.write(index, |held| held.warmed_segments = Arc::new(segments));
    }

    pub(crate) fn warmup_state(&self, index: &str) -> Option<IndexWarmupState> {
        self.read(index, |held| held.warmup_state)
    }

    pub(crate) fn set_warmup_state(&self, index: &str, state: IndexWarmupState) {
        self.write(index, |held| held.warmup_state = Some(state));
    }

    /// The warmup state of every index that has one.
    pub(crate) fn warmup_states(&self) -> HashMap<String, IndexWarmupState> {
        self.map
            .iter()
            .filter_map(|entry| {
                let state = entry.held.as_ref()?.warmup_state?;
                Some((entry.key().clone(), state))
            })
            .collect()
    }

    // ---- Sizes -------------------------------------------------------------------------------

    pub(crate) fn cached_size(&self, index: &str, full: bool) -> Option<IndexSizeCache> {
        self.read(index, |held| held.sizes[usize::from(full)].clone())
    }

    pub(crate) fn cache_size(&self, index: &str, full: bool, size: IndexSizeCache) {
        self.write(index, |held| held.sizes[usize::from(full)] = Some(size));
    }

    /// Drop both cached sizes, `fast` and `full`.
    pub(crate) fn forget_sizes(&self, index: &str) {
        self.modify(index, |held| held.sizes = [None, None]);
    }

    /// The LRU counter's current value: moves whenever an index is admitted or stamped.
    #[cfg(test)]
    pub(crate) fn tick(&self) -> u64 {
        self.tick.load(Ordering::Relaxed)
    }

    /// How many entries the map holds, idle or not. For the tests that check none is left.
    #[cfg(test)]
    pub(crate) fn entry_count(&self) -> usize {
        self.map.len()
    }
}
