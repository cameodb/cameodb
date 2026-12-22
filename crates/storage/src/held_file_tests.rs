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

    store.delete_index_data("docs", false).expect("clear");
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
