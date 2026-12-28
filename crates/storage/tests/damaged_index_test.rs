//! One index's `store.redb` damaged, on a shard whose other indexes are not (ROADMAP OB32).
//!
//! Each index has a file of its own (F13), so its damage is its own: the other indexes recover,
//! are listed and answer whole, and the damaged one is named rather than read as empty.

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::json;
use storage::{HybridStore, IndexSchema, StorageConfig, StoreError, WalOp};
use tempfile::TempDir;

fn open(shard: &Path) -> HybridStore {
    let config = StorageConfig {
        shard_path: shard.to_path_buf(),
        default_batch_size: 100_000,
        ..StorageConfig::default()
    };
    HybridStore::new(config, 1).expect("open the shard")
}

fn put_op(index: &str, id: String) -> WalOp {
    let doc = json!({
        "title": format!("{index} document about the sea"),
        "body": "salt ".repeat(60),
    });
    WalOp::Put {
        id,
        json_blob: Some(doc),
    }
}

fn put(store: &HybridStore, index: &str, id: &str) -> Result<u64, StoreError> {
    store.apply_write(index, put_op(index, id.to_string()))
}

/// `docs` documents into `index`, committed.
fn fill(store: &HybridStore, index: &str, docs: u32) {
    store
        .store_schema_and_cache(index, &IndexSchema::default())
        .expect("store schema");
    let batch = (0..docs)
        .map(|n| put_op(index, format!("doc-{n}")))
        .collect();
    store.apply_batch(index, batch).expect("write");
    store.commit_index(index).expect("commit");
}

/// A copy of a shard holding `whole` and `damaged`, 300 documents each, `whole` with five more in
/// its WAL alone, as a crash leaves them. The shard is made once for all the tests.
///
/// The copy is of a closed shard, and of the one file the five documents then went to: a search
/// index being written has files that come and go under whoever copies it. The store is dropped
/// before that file is copied, which commits nothing: Windows locks an open redb file.
fn crashed_shard(temp: &TempDir) -> PathBuf {
    static CRASHED: LazyLock<TempDir> = LazyLock::new(|| {
        let (live, crashed) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let store = open(live.path());
        fill(&store, "whole", 300);
        fill(&store, "damaged", 300);
        store.shutdown().expect("shutdown");
        drop(store);
        copy_dir(live.path(), crashed.path());

        let store = open(live.path());
        for n in 0..5 {
            put(&store, "whole", &format!("tail-{n}")).expect("write");
        }
        drop(store);
        let file = "whole/store.redb";
        std::fs::copy(live.path().join(file), crashed.path().join(file)).unwrap();
        crashed
    });
    let shard = temp.path().join("shard");
    copy_dir(CRASHED.path(), &shard);
    shard
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else if !entry.file_name().to_string_lossy().ends_with(".lock") {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

const KINDS: [&str; 5] = [
    "replaced",
    "emptied",
    "cut short",
    "pages overwritten",
    "header zeroed",
];

fn damage(kind: &str, file: &Path) {
    let len = std::fs::metadata(file).unwrap().len();
    let mut open = std::fs::OpenOptions::new().write(true).open(file).unwrap();
    match kind {
        "replaced" => std::fs::write(file, b"not a database").unwrap(),
        "emptied" => open.set_len(0).unwrap(),
        "cut short" => open.set_len(len / 2).unwrap(),
        "pages overwritten" => {
            open.seek(SeekFrom::Start(8192)).unwrap();
            open.write_all(&vec![0xff; (len - 8192) as usize]).unwrap();
        }
        "header zeroed" => open.write_all(&[0; 512]).unwrap(),
        other => panic!("{other}"),
    }
}

fn damaged_shard(kind: &str, temp: &TempDir) -> HybridStore {
    let shard = crashed_shard(temp);
    damage(kind, &shard.join("damaged/store.redb"));
    open(&shard)
}

/// The damage of one index stops neither the shard's recovery nor its listing: the index beside
/// it has its WAL tail replayed, and both are listed.
#[test]
fn the_other_indexes_recover_and_are_listed() {
    for kind in KINDS {
        let temp = TempDir::new().unwrap();
        let store = damaged_shard(kind, &temp);
        let plan = store.recover_indices().expect(kind);
        assert_eq!(plan.recovered, ["whole"], "{kind}");
        assert_eq!(plan.failed, ["damaged"], "{kind}");
        store.commit_index("whole").expect("commit the tail");

        for data_size in [false, true] {
            let stats = store.gather_index_stats(data_size).expect(kind).per_index;
            assert_eq!(stats["whole"].document_count, 305, "{kind}");
            assert!(stats.contains_key("damaged"), "{kind}");
        }
        let records = store.schema_records().expect(kind);
        assert!(records.iter().any(|r| r.index == "whole"), "{kind}");
    }
}

/// Every use of the damaged file says it is damaged, names the index, and is remembered; the
/// store never reads the damage as an index that holds nothing.
#[test]
fn a_damaged_index_is_named_and_remembered() {
    for kind in KINDS {
        let temp = TempDir::new().unwrap();
        let store = damaged_shard(kind, &temp);
        assert!(store.damaged_indexes().is_empty(), "{kind}");
        store.recover_indices().expect(kind);
        assert_eq!(store.damaged_indexes(), ["damaged"], "{kind}");

        let is_named = |e: &StoreError| matches!(e, StoreError::DamagedIndex(i) if i == "damaged");
        let read = store.get_by_key("damaged", "doc-1").expect_err(kind);
        assert!(is_named(&read), "{kind}: {read}");
        let written = put(&store, "damaged", "doc-new").expect_err(kind);
        assert!(is_named(&written), "{kind}: {written}");

        put(&store, "whole", "doc-new").expect(kind);
        assert!(store.get_by_key("whole", "doc-new").unwrap().is_some());
    }
}

/// Damage is met first by whoever reads the page: here a lookup, on an index that opened well.
#[test]
fn damage_found_by_a_read_stops_the_writes() {
    let temp = TempDir::new().unwrap();
    let store = damaged_shard("pages overwritten", &temp);
    let read = store
        .get_by_key("damaged", "doc-1")
        .expect_err("a damaged page");
    assert!(matches!(read, StoreError::DamagedIndex(_)), "{read}");
    let written = put(&store, "damaged", "doc-new").expect_err("a damaged file");
    assert!(matches!(written, StoreError::DamagedIndex(_)), "{written}");
}

/// Deleting the index is one of the two ways out: it works on a damaged file, and the name is
/// whole again.
#[test]
fn a_damaged_index_can_be_deleted_and_made_again() {
    for kind in KINDS {
        let temp = TempDir::new().unwrap();
        let store = damaged_shard(kind, &temp);
        store.recover_indices().expect(kind);
        store.drop_index("damaged", 0).expect(kind);
        assert!(store.damaged_indexes().is_empty(), "{kind}");
        fill(&store, "damaged", 3);
        assert_eq!(store.document_count("damaged").unwrap(), 3, "{kind}");
        assert!(store.get_by_key("damaged", "doc-1").unwrap().is_some());
    }
}
