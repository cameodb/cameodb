//! What an index's open file is held by, from inside the crate: a read that takes its time, and
//! a creation that fails. Neither can be stopped half way through the public interface.

use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;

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

fn make(store: &HybridStore, index: &str) {
    store
        .store_schema_and_cache(index, &IndexSchema::default())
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

    store.delete_index_data("docs", false).expect("clear");
    assert_eq!(store.document_count("docs").expect("count"), 0);
    put(&store, "docs", "doc-2");
    store.commit_index("docs").expect("commit");
    assert!(store.get_by_key("docs", "doc-1").expect("read").is_none());
    assert!(store.get_by_key("docs", "doc-2").expect("read").is_some());
    assert_eq!(store.open_index_count(), 1, "open once, counted once");

    // A second clear, then the read ends and the index closes as any other does.
    store.delete_index_data("docs", false).expect("clear again");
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
        store.delete_index_data("docs", true).expect("drop");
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
