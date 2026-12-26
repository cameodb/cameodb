//! A shard's `_registry.redb`: which indexes it holds, and the drop markers of those it no
//! longer holds (ROADMAP F13).
//!
//! Each index keeps its own data in `<shard>/<index>/store.redb`. What is left for the shard is
//! the list: an index is in it from the moment its file is complete until the moment its drop
//! is decided, so a directory the list does not name is a create or a drop that did not finish,
//! and the next start removes it. A drop marker keeps the version of the schema the index was
//! dropped at, which a later index of the same name has to go above.

use std::path::Path;

use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};

use crate::StoreError;

/// The indexes this shard holds.
const TABLE_LIVE: TableDefinition<&str, ()> = TableDefinition::new("indexes");

/// The indexes dropped from this shard, each with the version of its drop marker.
const TABLE_DROPPED: TableDefinition<&str, u64> = TableDefinition::new("dropped");

/// The registry file's name in the shard's directory. A shard's own names start with `_`,
/// which no index name may.
pub(crate) const REGISTRY_FILE: &str = "_registry.redb";

/// Cache for the registry file: it holds one short row per index.
const REGISTRY_CACHE_BYTES: usize = 1024 * 1024;

pub(crate) struct Registry {
    db: Database,
    quick_repair: bool,
}

impl Registry {
    /// Open the shard's registry, creating it if there is none.
    pub(crate) fn open(shard_path: &Path, quick_repair: bool) -> Result<Self, StoreError> {
        let path = shard_path.join(REGISTRY_FILE);
        let db = crate::store::open_redb_file(&path, REGISTRY_CACHE_BYTES, true)?;
        Ok(Self { db, quick_repair })
    }

    /// Whether this registry has ever recorded what the shard holds, an empty list included.
    ///
    /// Asked of the table and not of the file: a start creates the file first and records the
    /// list last, and one stopped in between leaves a registry that lists nothing because
    /// nobody has written to it. Read as a list, it would name every index directory a leftover.
    pub(crate) fn is_recorded(&self) -> Result<bool, StoreError> {
        match self.db.begin_read()?.open_table(TABLE_LIVE) {
            Ok(_) => Ok(true),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn begin_write(&self) -> Result<redb::WriteTransaction, StoreError> {
        let mut txn = self.db.begin_write()?;
        txn.set_quick_repair(self.quick_repair);
        txn.set_durability(Durability::Immediate)?;
        Ok(txn)
    }

    /// The names of every index this shard holds, in name order.
    pub(crate) fn live_names(&self) -> Result<Vec<String>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = match txn.open_table(TABLE_LIVE) {
            Ok(table) => table,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut names = Vec::new();
        for row in table.iter()? {
            names.push(row?.0.value().to_string());
        }
        Ok(names)
    }

    /// Whether this shard holds `index`.
    pub(crate) fn is_live(&self, index: &str) -> Result<bool, StoreError> {
        let txn = self.db.begin_read()?;
        match txn.open_table(TABLE_LIVE) {
            Ok(table) => Ok(table.get(index)?.is_some()),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// The index this shard holds whose name differs from `index` only in case, when it does not
    /// hold `index` itself. On a disk that ignores case the two would share one directory.
    pub(crate) fn case_twin(&self, index: &str) -> Result<Option<String>, StoreError> {
        if self.is_live(index)? {
            return Ok(None);
        }
        Ok(self
            .live_names()?
            .into_iter()
            .find(|held| held.eq_ignore_ascii_case(index)))
    }

    /// The version `index` was dropped at, if a drop marker for it is kept.
    pub(crate) fn dropped_version(&self, index: &str) -> Result<Option<u64>, StoreError> {
        let txn = self.db.begin_read()?;
        match txn.open_table(TABLE_DROPPED) {
            Ok(table) => Ok(table.get(index)?.map(|version| version.value())),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Every drop marker, in name order.
    pub(crate) fn markers(&self) -> Result<Vec<(String, u64)>, StoreError> {
        let txn = self.db.begin_read()?;
        let table = match txn.open_table(TABLE_DROPPED) {
            Ok(table) => table,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut markers = Vec::new();
        for row in table.iter()? {
            let (name, version) = row?;
            markers.push((name.value().to_string(), version.value()));
        }
        Ok(markers)
    }

    /// Record that this shard holds `index`, and forget any drop marker for its name: what is
    /// written there now is a new index. Durable before it returns; a name already listed with
    /// no marker writes nothing.
    pub(crate) fn register(&self, index: &str) -> Result<(), StoreError> {
        if self.is_live(index)? && self.dropped_version(index)?.is_none() {
            return Ok(());
        }
        self.register_all(&[index.to_string()], &[])
    }

    /// Record `live` as held and `dropped` as dropped at their versions, in one durable
    /// transaction. What the upgrade from the single-file layout writes first.
    pub(crate) fn register_all(
        &self,
        live: &[String],
        dropped: &[(String, u64)],
    ) -> Result<(), StoreError> {
        let txn = self.begin_write()?;
        {
            let mut live_table = txn.open_table(TABLE_LIVE)?;
            let mut dropped_table = txn.open_table(TABLE_DROPPED)?;
            for index in live {
                live_table.insert(index.as_str(), ())?;
                dropped_table.remove(index.as_str())?;
            }
            for (index, version) in dropped {
                live_table.remove(index.as_str())?;
                dropped_table.insert(index.as_str(), *version)?;
            }
        }
        txn.commit()?;
        Ok(())
    }

    /// Record that `index` is dropped: no longer held, and with a marker at `marker` when its
    /// schema is to be remembered. Durable before it returns, and before its directory is
    /// deleted: a start that finds the directory finishes the delete. A drop recorded already
    /// writes nothing.
    pub(crate) fn record_drop(&self, index: &str, marker: Option<u64>) -> Result<(), StoreError> {
        if !self.is_live(index)? && (marker.is_none() || self.dropped_version(index)? == marker) {
            return Ok(());
        }
        let txn = self.begin_write()?;
        {
            let mut live_table = txn.open_table(TABLE_LIVE)?;
            live_table.remove(index)?;
            if let Some(version) = marker {
                let mut dropped_table = txn.open_table(TABLE_DROPPED)?;
                dropped_table.insert(index, version)?;
            }
        }
        txn.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HybridStore, StorageConfig, WalOp};

    /// "No such index" is an answer about an index, and a registry that cannot be read has none
    /// to give: a delete answered so was taken as one there was nothing to do for.
    #[test]
    fn a_registry_that_cannot_be_read_is_an_error_and_not_an_absent_index() {
        let dir = tempfile::tempdir().unwrap();
        let config = StorageConfig {
            shard_path: dir.path().to_path_buf(),
            ..StorageConfig::default()
        };
        let store = HybridStore::new(config, 1).unwrap();
        assert!(!store.index_exists("books").unwrap());
        assert!(!store.index_was_dropped("books").unwrap());

        // A table of another type under each name, which no read of it gets past.
        let txn = store.registry.begin_write().unwrap();
        for table in ["indexes", "dropped"] {
            let _ = txn.delete_table(TableDefinition::<&str, ()>::new(table));
            let _ = txn.delete_table(TableDefinition::<&str, u64>::new(table));
            txn.open_table(TableDefinition::<u64, u64>::new(table))
                .unwrap();
        }
        txn.commit().unwrap();

        assert!(store.index_exists("books").is_err());
        assert!(store.index_was_dropped("books").is_err());
        let id = "d1".to_string();
        let refused = store.apply_write("books", WalOp::Delete { id });
        assert!(
            !matches!(refused, Ok(_) | Err(StoreError::IndexNotFound(_))),
            "{refused:?}"
        );
    }
}
