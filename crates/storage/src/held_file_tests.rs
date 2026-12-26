//! What an index's open file is held by, from inside the crate: a read that takes its time, and
//! a creation that fails. Neither can be stopped half way through the public interface.

use std::sync::Arc;

use redb::ReadableDatabase;
use serde_json::json;
use tempfile::TempDir;

use crate::store::RowDict;
use crate::{HybridStore, IndexSchema, SchemaState, StorageConfig, StoreError, WalOp};

fn open(dir: &TempDir, cap: usize) -> HybridStore {
    HybridStore::new(
        StorageConfig {
            shard_path: dir.path().to_path_buf(),
            default_batch_size: 100_000,
            max_open_indexes: cap,
            ..StorageConfig::default()
        },
        1,
    )
    .expect("open the shard")
}

fn put(store: &HybridStore, index: &str, id: &str) {
    store
        .apply_write(
            index,
            WalOp::Put {
                id: id.to_string(),
                json_blob: Some(json!({ "title": format!("{id} of {index}") })),
            },
        )
        .expect("write");
}

/// Create the index, above any drop of its name, and write one document.
fn make(store: &HybridStore, index: &str) {
    let schema = IndexSchema {
        version: store.dropped_at(index).expect("read") + 1,
        ..IndexSchema::default()
    };
    store
        .store_schema_and_cache(index, &schema)
        .expect("store the schema");
    put(store, index, "doc-1");
    store.commit_index(index).expect("commit");
}

/// An index can be cleared while a read is going over it, and used again before that read ends.
/// The clear used to close the file under the read, and redb refuses to open a file this process
/// still has open: every write and read of the index failed until the read was done.
#[test]
fn a_clear_during_a_long_read_leaves_the_index_usable() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir, 0);
    make(&store, "docs");

    // What a long read holds: the index's file.
    let reading = store.indexes.db("docs").expect("the index is open");

    store.clear_index("docs").expect("clear");
    assert_eq!(store.document_count("docs").expect("count"), 0);
    put(&store, "docs", "doc-2");
    store.commit_index("docs").expect("commit");
    assert!(store.get_by_key("docs", "doc-1").expect("read").is_none());
    assert!(store.get_by_key("docs", "doc-2").expect("read").is_some());
    assert_eq!(store.open_index_count(), 1, "open once, counted once");

    // A second clear, then the read ends and the index closes as any other does.
    store.clear_index("docs").expect("clear again");
    drop(reading);
    assert!(store.close_index("docs"));
    assert_eq!(store.open_index_count(), 0);
    assert_eq!(store.document_count("docs").expect("count"), 0);
}

/// One index in use by a long read does not keep the others open. It stays the coldest for as
/// long as the read runs, and was the only one an admission ever tried to close.
#[test]
fn a_long_read_does_not_stop_colder_indexes_from_being_closed() {
    let dir = TempDir::new().unwrap();
    let cap = 3;
    let store = open(&dir, cap);
    make(&store, "read-for-long");
    let reading = store.indexes.db("read-for-long").expect("open");

    for n in 0..8 {
        make(&store, &format!("other-{n}"));
        assert!(
            store.open_index_count() <= cap,
            "{} open after other-{n}, over a cap of {cap}",
            store.open_index_count()
        );
    }
    assert!(store.is_index_open("read-for-long"), "in use, so kept");
    drop(reading);

    make(&store, "last");
    assert!(!store.is_index_open("read-for-long"), "free, and coldest");
}

/// An index whose creation fails was never made: nothing lists it, and the marker of the index
/// dropped under its name before is still there, which is what stops a node that missed the drop
/// from bringing the old one back.
#[test]
fn a_creation_that_fails_keeps_the_drop_marker() {
    let dir = TempDir::new().unwrap();
    let dropped_at = {
        let store = open(&dir, 0);
        make(&store, "docs");
        store.drop_index("docs", 0).expect("drop");
        let marker = store.get_schema("docs").expect("read").expect("a marker");
        assert!(marker.state == SchemaState::Dropped);

        let failed = store.with_index_db("docs", true, |_| -> Result<(), StoreError> {
            Err(StoreError::Serialization("the disk is full".to_string()))
        });
        assert!(failed.is_err());

        let after = store.get_schema("docs").expect("read").expect("a marker");
        assert!(after.state == SchemaState::Dropped, "still dropped");
        assert_eq!(after.version, marker.version);
        assert!(!dir.path().join("docs").exists(), "nothing half-made stays");
        marker.version
    };

    // And after a restart; the name is then free for a new index.
    let store = open(&dir, 0);
    let marker = store.get_schema("docs").expect("read").expect("a marker");
    assert!(marker.state == SchemaState::Dropped && marker.version == dropped_at);
    make(&store, "docs");
    assert_eq!(store.document_count("docs").expect("count"), 1);
    let schema: Arc<IndexSchema> = store
        .get_schema_cached("docs")
        .expect("read")
        .expect("a schema");
    assert!(schema.state == SchemaState::Active);
}

/// Rows read from before a clear are the documents that were written, whatever has been written
/// since. They were decoded with the index's current dictionary: none right after the clear, an
/// error, and once new documents had started another one, the wrong bytes.
#[test]
fn a_read_from_before_a_clear_decodes_its_rows_with_their_own_dictionary() {
    let dir = TempDir::new().unwrap();
    let store = open(&dir, 0);
    store
        .store_schema_and_cache("docs", &IndexSchema::default())
        .expect("store the schema");
    let fill = |word: &str| {
        for n in 0..60 {
            let text = format!("{word} {n} ").repeat(8);
            store
                .apply_write(
                    "docs",
                    WalOp::Put {
                        id: format!("doc-{n}"),
                        json_blob: Some(json!({ "title": text, "of": word })),
                    },
                )
                .expect("write");
        }
        store.commit_index("docs").expect("commit");
    };
    fill("the first text of this index");
    let before = store
        .get_by_key("docs", "doc-59")
        .expect("read")
        .expect("a document");

    let db = store.indexes.db("docs").expect("open");
    let epoch = store.dict_epoch();
    let txn = db.begin_read().expect("begin");
    let table = txn
        .open_table(redb::TableDefinition::<&str, &[u8]>::new("data_docs"))
        .expect("the documents");
    let row = table.get("doc-59").expect("get").expect("a row");
    assert!(
        crate::doc_codec::dictionary_needed(row.value()) > 0,
        "compressed against the dictionary, or this proves nothing"
    );
    let decoded = || {
        store
            .decode_row("docs", row.value(), &mut RowDict::new(&txn, epoch))
            .expect("decode")
            .into_owned()
    };

    store.clear_index("docs").expect("clear");
    assert_eq!(decoded(), before, "after the clear");
    fill("something else entirely, written over it");
    assert_eq!(decoded(), before, "after new documents");
    let after = store
        .get_by_key("docs", "doc-59")
        .expect("read")
        .expect("a document");
    assert_ne!(after, before);
    assert!(String::from_utf8_lossy(&after).contains("something else entirely"));
}

/// A shard with 16 MB of cache for four files at most: an equal share of 4 MB, and a floor of 1.
fn small_cache(dir: &TempDir, wal_sync: bool) -> HybridStore {
    HybridStore::new(
        StorageConfig {
            shard_path: dir.path().to_path_buf(),
            default_batch_size: 100_000,
            max_open_indexes: 4,
            total_memory_limit_bytes: 4 * 16 * MIB,
            memory_pressure_threshold_percent: 100,
            wal_sync,
            ..StorageConfig::default()
        },
        1,
    )
    .expect("open the shard")
}

const MIB: u64 = 1024 * 1024;

/// `count` documents of about 16 KB that do not compress, from `from` on.
fn load(store: &HybridStore, index: &str, from: u64, count: u64) {
    let ops = (from..from + count)
        .map(|i| {
            let mut state = i + 1;
            let body: String = std::iter::repeat_with(|| {
                state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
                format!("{state:016x}")
            })
            .take(1024)
            .collect();
            WalOp::Put {
                id: format!("doc-{i:06}"),
                json_blob: Some(json!({ "n": i, "body": body })),
            }
        })
        .collect();
    store.apply_batch(index, ops).expect("batch");
}

fn cache_of(store: &HybridStore, index: &str) -> u64 {
    store.indexes.cache(index).expect("the file is open").0
}

fn read(store: &HybridStore, index: &str, i: u64) -> usize {
    store
        .get_batch_by_keys(index, &[format!("doc-{i:06}")])
        .expect("fetch")
        .len()
}

/// An index loaded from nothing gets a larger cache as it grows, with every document kept, those
/// a write had only in redb's buffer when the file was closed included.
#[test]
fn a_growing_index_is_given_a_larger_cache() {
    for wal_sync in [true, false] {
        let dir = TempDir::new().unwrap();
        let store = small_cache(&dir, wal_sync);
        store
            .store_schema_and_cache("docs", &IndexSchema::default())
            .expect("schema");
        load(&store, "docs", 0, 10);
        store.commit_index("docs").expect("commit");
        assert!(cache_of(&store, "docs") == 4 * MIB, "an equal share");

        for batch in 0..6 {
            load(&store, "docs", 10 + batch * 150, 150);
            store.commit_index("docs").expect("commit");
        }
        assert!(cache_of(&store, "docs") >= 8 * MIB, "grown with the file");
        assert!(store.cache_pool.granted_bytes() <= 16 * MIB);

        // Resized with nothing committed since the last write: rows only redb's buffer holds.
        load(&store, "docs", 910, 10);
        let (db, grant) = store.indexes.take_db_unshared("docs").expect("not in use");
        drop(grant);
        store
            .indexes
            .install_db("docs", db, store.cache_pool.grant(0), 0);
        store.grow_index_cache("docs");
        assert!(
            cache_of(&store, "docs") >= 8 * MIB,
            "reopened from an equal share"
        );

        assert_eq!(store.document_count("docs").expect("count"), 920);
        load(&store, "docs", 920, 1);
        store.commit_index("docs").expect("commit");
        drop(store);
        let store = small_cache(&dir, wal_sync);
        assert_eq!(store.document_count("docs").expect("count"), 921);
        assert_eq!(read(&store, "docs", 915), 1);
    }
}

/// While a read holds the file its cache is left alone, and grown at a later commit.
#[test]
fn a_file_in_use_is_not_reopened() {
    let dir = TempDir::new().unwrap();
    let store = small_cache(&dir, true);
    store
        .store_schema_and_cache("docs", &IndexSchema::default())
        .expect("schema");
    load(&store, "docs", 0, 10);
    let before = cache_of(&store, "docs");
    let reading = store.indexes.db("docs").expect("open");
    for batch in 0..6 {
        load(&store, "docs", 10 + batch * 150, 150);
    }
    store.commit_index("docs").expect("commit");
    assert_eq!(cache_of(&store, "docs"), before);
    drop(reading);

    load(&store, "docs", 5000, 1);
    store.commit_index("docs").expect("commit");
    assert!(cache_of(&store, "docs") >= 8 * MIB);
}

/// An index that is only read has no commit to grow at: it grows at a fetch, once an index that
/// had the pool is closed.
#[test]
fn a_share_given_back_is_taken_up_by_an_index_that_is_only_read() {
    let dir = TempDir::new().unwrap();
    let store = small_cache(&dir, true);
    for index in ["first", "second", "third"] {
        store
            .store_schema_and_cache(index, &IndexSchema::default())
            .expect("schema");
        for batch in 0..6 {
            load(&store, index, batch * 150, 150);
        }
        store.commit_index(index).expect("commit");
        assert!(store.close_index(index));
    }
    for index in ["first", "second", "third"] {
        assert_eq!(read(&store, index, 1), 1);
    }
    let before = cache_of(&store, "third");
    assert!(before < cache_of(&store, "first"), "the pool ran short");
    assert_eq!(read(&store, "third", 2), 1);
    assert_eq!(cache_of(&store, "third"), before, "nothing came back");

    assert!(store.close_index("first"));
    assert_eq!(read(&store, "third", 3), 1);
    assert!(cache_of(&store, "third") >= 2 * before);
}

/// Fetches and writes go on while the file is reopened under them: none fails, none is lost.
#[test]
fn reads_and_writes_go_on_across_resizes() {
    let dir = TempDir::new().unwrap();
    let store = small_cache(&dir, false);
    store
        .store_schema_and_cache("docs", &IndexSchema::default())
        .expect("schema");
    load(&store, "docs", 0, 20);
    store.commit_index("docs").expect("commit");

    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    assert_eq!(read(&store, "docs", 7), 1);
                }
            });
        }
        // Shrinks the share and grows it again, as fast as the file comes free.
        scope.spawn(|| {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                {
                    let _file = store
                        .indexes
                        .lock("docs", crate::index_state::IndexLock::File);
                    if let Some((db, grant)) = store.indexes.take_db_unshared("docs") {
                        drop(grant);
                        let floor = store.cache_pool.grant(0);
                        store.indexes.install_db("docs", db, floor, 0);
                    }
                }
                store.grow_index_cache("docs");
            }
        });
        for batch in 0..40 {
            load(&store, "docs", 20 + batch * 50, 50);
            if batch % 10 == 9 {
                store.commit_index("docs").expect("commit");
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    store.commit_index("docs").expect("commit");
    assert_eq!(store.document_count("docs").expect("count"), 2020);
    drop(store);
    let store = small_cache(&dir, false);
    assert_eq!(store.document_count("docs").expect("count"), 2020);
}
