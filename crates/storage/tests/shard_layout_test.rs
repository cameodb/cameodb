//! One redb file per index, in the index's directory, and the upgrade to it (ROADMAP F13).
//!
//! A shard is `<shard>/_registry.redb` and, for each index, `<shard>/<index>/` holding its
//! `store.redb` beside its Tantivy segments. A shard kept in the layout before it — one
//! `store.redb` for every index, and their Tantivy indexes under `indices/` — is upgraded in place
//! when it opens. The old layout is made here from a new one by [`fold_into_old_layout`], which
//! puts every index's tables back into one file the way a 0.3 node kept them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use redb::{Database, Key, ReadableDatabase, ReadableTable, TableDefinition, Value};
use serde_json::{Value as JsonValue, json};
use storage::{HybridStore, IndexSchema, SchemaState, StorageConfig, StoreError, WalOp};
use tempfile::TempDir;

const SCHEMA: TableDefinition<&str, &[u8]> = TableDefinition::new("schema");
const RECOVERY: TableDefinition<&str, u64> = TableDefinition::new("_recovery_meta");
const DOC_DICT: TableDefinition<&str, &[u8]> = TableDefinition::new("_doc_dict");
const LIVE: TableDefinition<&str, ()> = TableDefinition::new("indexes");
const DROPPED: TableDefinition<&str, u64> = TableDefinition::new("dropped");

fn config(shard: &Path) -> StorageConfig {
    StorageConfig {
        shard_path: shard.to_path_buf(),
        default_batch_size: 100_000,
        ..StorageConfig::default()
    }
}

fn open(shard: &Path) -> HybridStore {
    HybridStore::new(config(shard), 1).expect("open the shard")
}

fn body(index: &str, n: u32) -> JsonValue {
    json!({
        "title": format!("{index} document {n} about the weather and the sea"),
        "n": n,
    })
}

/// `docs` documents into `index`, made above any drop of its name, committed.
fn fill(store: &HybridStore, index: &str, docs: u32) {
    let schema = IndexSchema {
        version: store.dropped_at(index).expect("read") + 1,
        ..IndexSchema::default()
    };
    store
        .store_schema_and_cache(index, &schema)
        .expect("store schema");
    for n in 0..docs {
        store
            .apply_write(
                index,
                WalOp::Put {
                    id: format!("doc-{n}"),
                    json_blob: Some(body(index, n)),
                },
            )
            .expect("write");
    }
    store.commit_index(index).expect("commit");
}

fn stored(store: &HybridStore, index: &str, n: u32) -> Option<JsonValue> {
    store
        .get_by_key(index, &format!("doc-{n}"))
        .expect("get by key")
        .map(|bytes| {
            let row: JsonValue = serde_json::from_slice(&bytes).expect("a stored row is JSON");
            row["json_blob"].clone()
        })
}

fn hits(store: &HybridStore, index: &str, query: &str) -> usize {
    store
        .search_documents(index, query, 1_000, None)
        .unwrap_or_else(|e| panic!("search {index} {query:?}: {e}"))
        .hits
        .len()
}

/// Copy table `name` of `src` into `dst` under the same name, if `src` has it.
fn copy_table<K: Key + 'static, V: Value + 'static>(
    src: &redb::ReadTransaction,
    dst: &redb::WriteTransaction,
    name: &str,
) {
    let def = TableDefinition::<K, V>::new(name);
    let Ok(table) = src.open_table(def) else {
        return;
    };
    let mut out = dst.open_table(def).expect("open the copy's table");
    for row in table.iter().expect("iterate") {
        let (key, value) = row.expect("row");
        out.insert(key.value(), value.value()).expect("insert");
    }
}

/// Copy `index`'s row of the keyed table `def` from `src` into `dst`.
fn copy_row<V: Value + 'static>(
    src: &redb::ReadTransaction,
    dst: &redb::WriteTransaction,
    def: TableDefinition<&str, V>,
    index: &str,
) {
    let Ok(table) = src.open_table(def) else {
        return;
    };
    if let Some(value) = table.get(index).expect("get") {
        dst.open_table(def)
            .expect("open")
            .insert(index, value.value())
            .expect("insert");
    }
}

/// Turn a closed shard in this build's layout into the layout a 0.3 node kept: every index's
/// tables in `<shard>/store.redb`, a drop as a schema row recording it, no registry, and the
/// Tantivy indexes under `indices/`.
fn fold_into_old_layout(shard: &Path) {
    let registry = Database::open(shard.join("_registry.redb")).expect("open the registry");
    let (live, dropped): (Vec<String>, Vec<(String, u64)>) = {
        let txn = registry.begin_read().expect("read");
        let live = match txn.open_table(LIVE) {
            Ok(table) => table
                .iter()
                .expect("iterate")
                .map(|row| row.expect("row").0.value().to_string())
                .collect(),
            Err(_) => Vec::new(),
        };
        let dropped = match txn.open_table(DROPPED) {
            Ok(table) => table
                .iter()
                .expect("iterate")
                .map(|row| {
                    let (name, version) = row.expect("row");
                    (name.value().to_string(), version.value())
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        (live, dropped)
    };
    drop(registry);

    // Made under a name no index has, and given the old file's name only once the directories
    // are under `indices/`: an index may be called `store.redb`.
    let folded = shard.join("_folded.redb");
    let old = Database::create(&folded).expect("create the old file");
    let out = old.begin_write().expect("write");
    for index in &live {
        let path = shard.join(index).join("store.redb");
        {
            let db = Database::open(&path).expect("open an index's file");
            let txn = db.begin_read().expect("read");
            copy_table::<&str, &[u8]>(&txn, &out, &format!("data_{index}"));
            copy_table::<u64, &[u8]>(&txn, &out, &format!("wal_{index}"));
            copy_row(&txn, &out, SCHEMA, index);
            copy_row(&txn, &out, RECOVERY, index);
            copy_row(&txn, &out, DOC_DICT, index);
        }
        std::fs::remove_file(&path).expect("remove the index's file");
    }
    for (index, version) in &dropped {
        let mut marker = IndexSchema {
            state: SchemaState::Dropped,
            version: *version,
            ..IndexSchema::default()
        };
        marker.fields.clear();
        let bytes = serde_json::to_vec(&marker).expect("encode");
        out.open_table(SCHEMA)
            .expect("open")
            .insert(index.as_str(), bytes.as_slice())
            .expect("insert");
    }
    out.commit().expect("commit");
    drop(old);
    std::fs::remove_file(shard.join("_registry.redb")).expect("remove the registry");

    // Through names of their own first: an index may be called `indices`.
    let parked = shard.join("_parked");
    std::fs::create_dir_all(&parked).expect("_parked/");
    for index in &live {
        let dir = shard.join(index);
        if dir.exists() {
            std::fs::rename(&dir, parked.join(index)).expect("park");
        }
    }
    std::fs::rename(&parked, shard.join("indices")).expect("indices/");
    std::fs::rename(&folded, shard.join("store.redb")).expect("the old file's name");
}

/// What a test compares across an upgrade: every index's schema record, and its documents.
fn snapshot(store: &HybridStore, indexes: &[&str], docs: u32) -> BTreeMap<String, JsonValue> {
    let mut seen = BTreeMap::new();
    for record in store.schema_records().expect("schema records") {
        seen.insert(
            format!("record {}", record.index),
            json!([record.version, record.dropped, record.thumbprint]),
        );
    }
    for index in indexes {
        seen.insert(
            format!("count {index}"),
            json!(store.document_count(index).expect("count")),
        );
        for n in 0..docs {
            seen.insert(
                format!("{index} doc-{n}"),
                stored(store, index, n).unwrap_or(JsonValue::Null),
            );
        }
    }
    seen
}

fn assert_new_layout(shard: &Path, indexes: &[&str]) {
    assert!(shard.join("_registry.redb").is_file(), "the registry");
    // `indices/` stays only as the directory of an index of that name.
    assert!(
        !shard.join("indices").exists() || indexes.contains(&"indices"),
        "no indices/ left"
    );
    assert!(!shard.join("_migrating").exists(), "no _migrating/ left");
    assert!(!shard.join("_store.redb").exists(), "no _store.redb left");
    for index in indexes {
        assert!(
            shard.join(index).join("store.redb").is_file(),
            "{index} has its own file"
        );
        assert!(
            shard.join(index).join("meta.json").is_file(),
            "{index}'s segments sit beside it"
        );
    }
}

#[test]
fn a_shard_of_several_indexes_is_split_and_keeps_everything() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    // Enough documents for each index's dictionary to fill, so the rows are compressed against
    // one and come back only if it came through.
    let docs = 300;
    let before = {
        let store = open(shard);
        fill(&store, "alpha", docs);
        fill(&store, "beta", docs);
        fill(&store, "gamma", 5);
        store.drop_index("gamma", 0).expect("drop gamma");
        let before = snapshot(&store, &["alpha", "beta"], docs);
        store.shutdown().expect("shutdown");
        before
    };
    fold_into_old_layout(shard);
    assert!(shard.join("store.redb").is_file() && shard.join("indices/alpha").is_dir());

    let store = open(shard);
    let plan = store.recover_indices().expect("recover");
    assert!(
        plan.failed.is_empty() && plan.recovered.is_empty(),
        "{plan:?}"
    );
    assert_new_layout(shard, &["alpha", "beta"]);
    assert!(
        !shard.join("gamma").exists(),
        "a dropped index has no directory"
    );
    assert_eq!(snapshot(&store, &["alpha", "beta"], docs), before);
    assert_eq!(hits(&store, "alpha", "*"), docs as usize);
    assert_eq!(hits(&store, "beta", "*"), docs as usize);
    let gamma = store
        .get_schema("gamma")
        .expect("gamma's record")
        .expect("kept");
    assert_eq!(gamma.state, SchemaState::Dropped);
}

#[cfg(unix)]
#[test]
fn a_shard_of_one_index_is_split_by_renaming_its_file() {
    use std::os::unix::fs::MetadataExt;

    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let before = {
        let store = open(shard);
        fill(&store, "solo", 50);
        fill(&store, "gone", 5);
        store.drop_index("gone", 0).expect("drop gone");
        let before = snapshot(&store, &["solo"], 50);
        store.shutdown().expect("shutdown");
        before
    };
    fold_into_old_layout(shard);
    let inode = std::fs::metadata(shard.join("store.redb")).unwrap().ino();

    let store = open(shard);
    assert_new_layout(shard, &["solo"]);
    assert_eq!(
        std::fs::metadata(shard.join("solo/store.redb"))
            .unwrap()
            .ino(),
        inode,
        "the shard's file became the index's, by rename"
    );
    assert_eq!(snapshot(&store, &["solo"], 50), before);
    let gone = store
        .get_schema("gone")
        .expect("gone's record")
        .expect("kept");
    assert_eq!(
        gone.state,
        SchemaState::Dropped,
        "its drop marker is in the registry"
    );
    drop(store);

    // And the file holds nothing of the dropped index any more.
    let db = Database::open(shard.join("solo/store.redb")).unwrap();
    let txn = db.begin_read().unwrap();
    let names: Vec<String> = txn
        .open_table(SCHEMA)
        .unwrap()
        .iter()
        .unwrap()
        .map(|row| row.unwrap().0.value().to_string())
        .collect();
    assert_eq!(names, ["solo"]);
}

/// The names of the tables in the redb file at `path`, and the keys of its `schema` table.
fn tables_and_schema_rows(path: &Path) -> (Vec<String>, Vec<String>) {
    use redb::TableHandle;
    let db = Database::open(path).unwrap();
    let txn = db.begin_read().unwrap();
    let mut tables: Vec<String> = txn
        .list_tables()
        .unwrap()
        .map(|t| t.name().to_string())
        .collect();
    tables.sort();
    let rows = txn
        .open_table(SCHEMA)
        .unwrap()
        .iter()
        .unwrap()
        .map(|row| row.unwrap().0.value().to_string())
        .collect();
    (tables, rows)
}

#[cfg(unix)]
#[test]
fn of_several_indexes_the_largest_keeps_the_shards_file_and_the_others_are_copied() {
    use std::os::unix::fs::MetadataExt;

    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let indexes = ["alpha", "beta", "gamma"];
    let before = {
        let store = open(shard);
        fill(&store, "alpha", 30);
        fill(&store, "beta", 400);
        fill(&store, "gamma", 20);
        fill(&store, "gone", 5);
        store.drop_index("gone", 0).expect("drop gone");
        let before = snapshot(&store, &indexes, 20);
        store.shutdown().expect("shutdown");
        before
    };
    fold_into_old_layout(shard);
    let inode = std::fs::metadata(shard.join("store.redb")).unwrap().ino();

    let store = open(shard);
    assert_new_layout(shard, &indexes);
    let inode_of = |index: &str| {
        std::fs::metadata(shard.join(index).join("store.redb"))
            .unwrap()
            .ino()
    };
    assert_eq!(
        inode_of("beta"),
        inode,
        "beta, the largest, kept the shard's file"
    );
    assert_ne!(inode_of("alpha"), inode);
    assert_ne!(inode_of("gamma"), inode);
    assert_eq!(snapshot(&store, &indexes, 20), before);
    assert_eq!(hits(&store, "alpha", "*"), 30);
    assert_eq!(hits(&store, "beta", "*"), 400);
    assert_eq!(hits(&store, "gamma", "*"), 20);
    let gone = store.get_schema("gone").unwrap().expect("gone's record");
    assert_eq!(gone.state, SchemaState::Dropped);
    store.shutdown().expect("shutdown");

    // Each file holds its own index and nothing of another's: the moved one no longer has the
    // copied indexes' tables, nor the dropped index's marker.
    for index in indexes {
        let (tables, rows) = tables_and_schema_rows(&shard.join(index).join("store.redb"));
        assert!(
            tables.iter().all(|t| t
                .strip_prefix("data_")
                .or_else(|| t.strip_prefix("wal_"))
                .is_none_or(|of| of == index)),
            "{index}: {tables:?}"
        );
        assert_eq!(rows, [index], "{index}");
    }
}

#[test]
fn indexes_named_like_the_old_layouts_files_each_get_their_own_directory() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let names = ["indices", "store.redb", "registry.redb"];
    let before = {
        let store = open(shard);
        for name in names {
            fill(&store, name, 20);
        }
        let before = snapshot(&store, &names, 20);
        store.shutdown().expect("shutdown");
        before
    };
    fold_into_old_layout(shard);
    assert!(shard.join("store.redb").is_file() && shard.join("indices/indices").is_dir());

    let store = open(shard);
    assert_new_layout(shard, &names);
    assert_eq!(snapshot(&store, &names, 20), before);
    for name in names {
        assert_eq!(hits(&store, name, "*"), 20, "{name}");
    }
}

/// The upgrade stopped after each of its steps, and the shard opened again.
#[test]
fn an_upgrade_stopped_at_any_step_finishes_on_the_next_start() {
    #[derive(Debug, Clone, Copy)]
    enum Stop {
        FileRenamed,
        IndicesRenamed,
        OneDirectoryMoved,
        EveryDirectoryMoved,
        OneIndexCopied,
        OthersDeletedFromTheFile,
    }
    for stop in [
        Stop::FileRenamed,
        Stop::IndicesRenamed,
        Stop::OneDirectoryMoved,
        Stop::EveryDirectoryMoved,
        Stop::OneIndexCopied,
        Stop::OthersDeletedFromTheFile,
    ] {
        let temp = TempDir::new().unwrap();
        let shard = temp.path();
        let saved = temp.path().join("_saved_alpha.redb");
        let before = {
            let store = open(shard);
            fill(&store, "alpha", 40);
            fill(&store, "beta", 40);
            let before = snapshot(&store, &["alpha", "beta"], 40);
            store.shutdown().expect("shutdown");
            before
        };
        // alpha's file as a finished copy would leave it.
        std::fs::copy(shard.join("alpha/store.redb"), &saved).unwrap();
        fold_into_old_layout(shard);

        std::fs::rename(shard.join("store.redb"), shard.join("_store.redb")).unwrap();
        if !matches!(stop, Stop::FileRenamed) {
            std::fs::rename(shard.join("indices"), shard.join("_migrating")).unwrap();
        }
        let copied = matches!(stop, Stop::OneIndexCopied | Stop::OthersDeletedFromTheFile);
        if matches!(stop, Stop::OneDirectoryMoved | Stop::EveryDirectoryMoved) || copied {
            std::fs::rename(shard.join("_migrating/alpha"), shard.join("alpha")).unwrap();
        }
        if matches!(stop, Stop::EveryDirectoryMoved) || copied {
            std::fs::rename(shard.join("_migrating/beta"), shard.join("beta")).unwrap();
            std::fs::remove_dir(shard.join("_migrating")).unwrap();
        }
        if copied {
            // alpha copied out; beta, a tie the last name wins, is the one the file becomes.
            std::fs::rename(&saved, shard.join("alpha/store.redb")).unwrap();
            // A partial copy of the index to keep, as a run that chose otherwise would leave.
            std::fs::write(shard.join("beta/store.redb.split"), b"half a copy").unwrap();
        }
        if matches!(stop, Stop::OthersDeletedFromTheFile) {
            let db = Database::open(shard.join("_store.redb")).unwrap();
            let txn = db.begin_write().unwrap();
            txn.delete_table(TableDefinition::<&str, &[u8]>::new("data_alpha"))
                .unwrap();
            txn.delete_table(TableDefinition::<u64, &[u8]>::new("wal_alpha"))
                .unwrap();
            for def in [SCHEMA, DOC_DICT] {
                txn.open_table(def)
                    .unwrap()
                    .retain(|name, _| name == "beta")
                    .unwrap();
            }
            txn.open_table(RECOVERY)
                .unwrap()
                .retain(|name, _| name == "beta")
                .unwrap();
            txn.commit().unwrap();
        }

        let store = open(shard);
        assert_new_layout(shard, &["alpha", "beta"]);
        assert!(!shard.join("beta/store.redb.split").exists(), "{stop:?}");
        assert_eq!(snapshot(&store, &["alpha", "beta"], 40), before, "{stop:?}");
    }
}

#[test]
fn a_drop_stopped_after_its_marker_is_finished_on_the_next_start() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    {
        let store = open(shard);
        fill(&store, "keep", 10);
        fill(&store, "doomed", 10);
        store.shutdown().expect("shutdown");
    }
    // What the drop writes before it deletes the directory: the index no longer listed, and
    // its marker. A directory the registry never listed — a create that did not finish — goes
    // too; one that is no index's is left alone.
    {
        let registry = Database::open(shard.join("_registry.redb")).unwrap();
        let txn = registry.begin_write().unwrap();
        txn.open_table(LIVE).unwrap().remove("doomed").unwrap();
        txn.open_table(DROPPED)
            .unwrap()
            .insert("doomed", 7)
            .unwrap();
        txn.commit().unwrap();
    }
    std::fs::create_dir_all(shard.join("unfinished")).unwrap();
    std::fs::write(shard.join("unfinished/store.redb"), b"").unwrap();
    std::fs::create_dir_all(shard.join("notes")).unwrap();
    std::fs::write(shard.join("notes/todo.txt"), b"an operator's file").unwrap();

    let store = open(shard);
    assert!(!shard.join("doomed").exists(), "the drop is finished");
    assert!(!shard.join("unfinished").exists(), "the create is undone");
    assert!(
        shard.join("notes/todo.txt").exists(),
        "anything else is left"
    );
    let doomed = store.get_schema("doomed").unwrap().expect("its marker");
    assert_eq!((doomed.state, doomed.version), (SchemaState::Dropped, 7));
    assert!(!store.index_exists("doomed").unwrap());
    assert_eq!(store.get_index_names().unwrap(), ["keep"]);
    assert_eq!(stored(&store, "keep", 3), Some(body("keep", 3)));
}

/// A shard whose registry is lost takes its index directories as the indexes they are. A start
/// that creates the new registry and stops before it lists them must not leave the next one
/// reading "no index is listed" as "every directory is a drop to finish".
#[test]
fn a_start_stopped_before_a_lost_registry_is_rebuilt_loses_no_index() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    {
        let store = open(shard);
        fill(&store, "alpha", 10);
        fill(&store, "beta", 5);
        store.shutdown().expect("shutdown");
    }
    std::fs::remove_file(shard.join("_registry.redb")).unwrap();
    // What the stopped start leaves: a registry file with nothing recorded in it.
    drop(Database::create(shard.join("_registry.redb")).unwrap());

    {
        let store = open(shard);
        assert_eq!(store.get_index_names().unwrap(), ["alpha", "beta"]);
        assert_eq!(stored(&store, "alpha", 3), Some(body("alpha", 3)));
        assert_eq!(hits(&store, "beta", "*"), 5);
        store.shutdown().expect("shutdown");
    }

    // Listed from then on: a directory it does not list is an unfinished create again.
    std::fs::create_dir_all(shard.join("unfinished")).unwrap();
    std::fs::write(shard.join("unfinished/store.redb"), b"").unwrap();
    let store = open(shard);
    assert!(!shard.join("unfinished").exists());
    assert_eq!(store.get_index_names().unwrap(), ["alpha", "beta"]);
}

/// A shard that has never held an index settles its registry at its first open, so an
/// unfinished create found at the second is undone rather than taken for an index.
#[test]
fn a_new_shard_settles_its_registry_at_its_first_open() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    open(shard).shutdown().expect("shutdown");
    std::fs::create_dir_all(shard.join("unfinished")).unwrap();
    std::fs::write(shard.join("unfinished/store.redb"), b"").unwrap();
    let store = open(shard);
    assert!(!shard.join("unfinished").exists());
    assert!(store.get_index_names().unwrap().is_empty());
}

/// A drop whose directory delete failed part way leaves files of the old index behind while the
/// node runs on. The name created again is a new index: none of them is served as its own.
#[test]
fn a_name_created_over_the_leftovers_of_its_drop_starts_empty() {
    for leftover in ["everything", "only the segments"] {
        let temp = TempDir::new().unwrap();
        let shard = temp.path().join("shard");
        let aside = temp.path().join("aside");
        {
            let store = open(&shard);
            fill(&store, "doomed", 10);
            store.shutdown().expect("shutdown");
        }
        copy_dir(&shard.join("doomed"), &aside);
        if leftover == "only the segments" {
            std::fs::remove_file(aside.join("store.redb")).unwrap();
        }

        let store = open(&shard);
        store.drop_index("doomed", 0).unwrap();
        // The files the delete could not remove.
        copy_dir(&aside, &shard.join("doomed"));

        fill(&store, "doomed", 2);
        assert_eq!(store.document_count("doomed").unwrap(), 2, "{leftover}");
        assert_eq!(hits(&store, "doomed", "*"), 2, "{leftover}");
        assert_eq!(stored(&store, "doomed", 7), None, "{leftover}");
        assert_eq!(
            stored(&store, "doomed", 1),
            Some(body("doomed", 1)),
            "{leftover}"
        );
    }
}

#[test]
fn a_dropped_index_is_its_directory_deleted() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let store = open(shard);
    fill(&store, "short", 10);
    assert!(shard.join("short/store.redb").is_file());
    store.drop_index("short", 0).unwrap();
    assert!(!shard.join("short").exists());
    assert_eq!(
        store
            .get_schema("short")
            .unwrap()
            .map(|schema| schema.state),
        Some(SchemaState::Dropped)
    );

    // The name again is a new index: its marker goes, and nothing of the old one is read.
    fill(&store, "short", 3);
    assert!(store.index_exists("short").unwrap());
    assert_eq!(store.document_count("short").unwrap(), 3);
    assert_eq!(hits(&store, "short", "*"), 3);
}

/// A system index is an index like any other, in `_system/` under its name without the `_`: it
/// shares nothing with an index of that name, a start finds it, and one the registry does not
/// list is a drop to finish, there as beside it.
#[test]
fn a_system_index_has_its_directory_in_system_and_is_kept_and_dropped_as_any() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let store = open(shard);
    fill(&store, "_notes", 12);
    fill(&store, "notes", 5);
    assert!(shard.join("_system/notes/store.redb").is_file());
    assert!(shard.join("notes/store.redb").is_file());
    assert_eq!(hits(&store, "_notes", "*"), 12);
    assert_eq!(hits(&store, "notes", "*"), 5);
    drop(store);

    // Left by a drop that stopped before its directory was deleted.
    std::fs::create_dir_all(shard.join("_system/gone")).unwrap();
    let store = open(shard);
    assert!(!shard.join("_system/gone").exists());
    let mut names = store.get_index_names().unwrap();
    names.sort();
    assert_eq!(names, ["_notes", "notes"]);
    assert_eq!(hits(&store, "_notes", "*"), 12);
    assert_eq!(stored(&store, "_notes", 3), Some(body("_notes", 3)));

    store.drop_index("notes", 0).unwrap();
    assert_eq!(hits(&store, "_notes", "*"), 12);
    store.drop_index("_notes", 0).unwrap();
    assert!(!shard.join("_system/notes").exists());
    drop(store);

    // A registry lost with the shard's indexes in place takes them as they are.
    let store = open(shard);
    fill(&store, "_notes", 4);
    drop(store);
    std::fs::remove_file(shard.join("_registry.redb")).unwrap();
    assert_eq!(hits(&open(shard), "_notes", "*"), 4);
}

#[test]
fn the_storage_crate_refuses_a_name_the_http_rule_refuses() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let store = open(shard);
    for name in ["_", "__migrating", "_../a", "a..b", ".hidden", "a b"] {
        let refused = store.store_schema_and_cache(name, &IndexSchema::default());
        assert!(
            matches!(refused, Err(StoreError::InvalidIndexName(_))),
            "{name}: {refused:?}"
        );
        let refused = store.apply_write(
            name,
            WalOp::Put {
                id: "x".to_string(),
                json_blob: Some(json!({"n": 1})),
            },
        );
        assert!(
            matches!(refused, Err(StoreError::InvalidIndexName(_))),
            "{name}: {refused:?}"
        );
    }
    drop(store);
    let registry = Database::open(shard.join("_registry.redb")).expect("the registry is intact");
    let txn = registry.begin_read().unwrap();
    let listed = txn.open_table(LIVE).unwrap().iter().unwrap().count();
    assert_eq!(listed, 0, "nothing was registered");
}

/// Whether the disk `dir` is on ignores case in file names.
fn ignores_case(dir: &Path) -> bool {
    std::fs::write(dir.join("_probe"), b"").unwrap();
    let ignores = dir.join("_PROBE").exists();
    std::fs::remove_file(dir.join("_probe")).unwrap();
    ignores
}

/// On a disk that ignores case, `logs` is the directory of `Logs`: the name is refused, before
/// anything is read, written or deleted there. On any other the two are two indexes.
#[test]
fn a_name_that_differs_only_in_case_never_touches_the_index_that_has_it() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path().join("shard");
    let store = open(&shard);
    fill(&store, "Logs", 10);
    store.shutdown().expect("shutdown");
    drop(store);

    // Closed, the older index's file would open under the other name too.
    let store = open(&shard);
    if ignores_case(temp.path()) {
        let put = WalOp::Put {
            id: "x".to_string(),
            json_blob: Some(json!({"n": 1})),
        };
        for refused in [
            store.store_schema_and_cache("logs", &IndexSchema::default()),
            store.apply_write("logs", put).map(drop),
            store.clear_index("logs"),
            store.drop_index("logs", 0).map(drop),
        ] {
            let Err(StoreError::InvalidIndexName(why)) = &refused else {
                panic!("{refused:?}");
            };
            assert!(why.contains("'Logs'"), "{why}");
        }
        assert_eq!(store.get_index_names().unwrap(), ["Logs"]);
    } else {
        fill(&store, "logs", 3);
        assert_eq!(hits(&store, "logs", "*"), 3);
        store.drop_index("logs", 0).unwrap();
    }
    assert_eq!(hits(&store, "Logs", "*"), 10);
    assert_eq!(stored(&store, "Logs", 4), Some(body("Logs", 4)));

    // Dropped, the name is free in either case.
    store.drop_index("Logs", 0).unwrap();
    fill(&store, "logs", 2);
    assert_eq!(hits(&store, "logs", "*"), 2);
    store.shutdown().expect("shutdown");
    drop(store);
    let store = open(&shard);
    assert_eq!(store.get_index_names().unwrap(), ["logs"]);
    assert_eq!(hits(&store, "logs", "*"), 2);
}

/// Two indexes of the old layout that differ only in case cannot each have a directory on a disk
/// that ignores it: the upgrade says so, and leaves the shard's file as it was.
#[test]
fn an_upgrade_does_not_merge_two_names_that_differ_only_in_case() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path().join("shard");
    {
        let store = open(&shard);
        fill(&store, "Logs", 10);
        store.shutdown().expect("shutdown");
    }
    fold_into_old_layout(&shard);
    {
        let db = Database::open(shard.join("store.redb")).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut schemas = txn.open_table(SCHEMA).unwrap();
            let row = schemas.get("Logs").unwrap().unwrap().value().to_vec();
            schemas.insert("logs", row.as_slice()).unwrap();
            let name = "data_logs";
            txn.open_table(TableDefinition::<&str, &[u8]>::new(name))
                .unwrap()
                .insert("doc-0", b"{}".as_slice())
                .unwrap();
        }
        txn.commit().unwrap();
    }
    let opened = HybridStore::new(config(&shard), 1);
    if !ignores_case(temp.path()) {
        assert_eq!(opened.unwrap().get_index_names().unwrap(), ["Logs", "logs"]);
        return;
    }
    let why = opened.err().expect("refused").to_string();
    assert!(why.contains("'Logs' and 'logs'"), "{why}");
    let (tables, rows) = tables_and_schema_rows(&shard.join("_store.redb"));
    assert_eq!(rows, ["Logs", "logs"]);
    assert!(tables.contains(&"data_Logs".to_string()), "{tables:?}");
}

/// The index named `indices` moved to its place by an upgrade stopped before the split: its
/// directory is not the old layout's, and is not taken apart as one.
#[test]
fn an_upgrade_stopped_with_the_index_named_indices_moved_finishes() {
    for all_moved in [false, true] {
        let temp = TempDir::new().unwrap();
        let shard = temp.path();
        let names = ["indices", "other"];
        let before = {
            let store = open(shard);
            for name in names {
                fill(&store, name, 20);
            }
            let before = snapshot(&store, &names, 20);
            store.shutdown().expect("shutdown");
            before
        };
        fold_into_old_layout(shard);
        std::fs::rename(shard.join("store.redb"), shard.join("_store.redb")).unwrap();
        std::fs::rename(shard.join("indices"), shard.join("_migrating")).unwrap();
        std::fs::rename(shard.join("_migrating/indices"), shard.join("indices")).unwrap();
        if all_moved {
            std::fs::rename(shard.join("_migrating/other"), shard.join("other")).unwrap();
            std::fs::remove_dir(shard.join("_migrating")).unwrap();
        }

        let store = open(shard);
        assert_new_layout(shard, &names);
        assert_eq!(snapshot(&store, &names, 20), before, "{all_moved}");
        for name in names {
            assert_eq!(hits(&store, name, "*"), 20, "{name} {all_moved}");
        }
    }
}

/// A file whose create was cut short is made again, and the shard opens with what it holds.
#[test]
fn a_storage_file_left_empty_or_unfinished_is_made_again() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    {
        let store = open(shard);
        fill(&store, "alpha", 10);
        store.shutdown().expect("shutdown");
    }
    std::fs::write(shard.join("_registry.redb"), b"").unwrap();
    std::fs::write(shard.join("_registry.redb.new"), b"half a file").unwrap();
    std::fs::create_dir_all(shard.join("beta")).unwrap();
    std::fs::write(shard.join("beta/store.redb.new"), b"half a file").unwrap();

    let store = open(shard);
    assert_eq!(store.get_index_names().unwrap(), ["alpha"]);
    assert_eq!(hits(&store, "alpha", "*"), 10);
    assert!(!shard.join("beta").exists(), "a create that did not finish");
    fill(&store, "beta", 3);
    assert_eq!(hits(&store, "beta", "*"), 3);
    for file in ["_registry.redb.new", "beta/store.redb.new"] {
        assert!(!shard.join(file).exists(), "{file}");
    }
}

/// A clear stopped after the documents' rows went and before their segments did. The next use of
/// the index finishes it, a search or a write, and what is written after stays.
#[test]
fn a_clear_stopped_half_way_is_finished_before_the_index_is_used() {
    for write_first in [false, true] {
        let temp = TempDir::new().unwrap();
        let shard = temp.path().join("shard");
        let aside = temp.path().join("aside");
        {
            let store = open(&shard);
            fill(&store, "docs", 10);
            store.shutdown().expect("shutdown");
        }
        copy_dir(&shard.join("docs"), &aside);
        std::fs::remove_file(aside.join("store.redb")).unwrap();
        {
            let store = open(&shard);
            store.clear_index("docs").unwrap();
            assert!(!shard.join("docs/_clearing").exists());
            store.shutdown().expect("shutdown");
        }
        // As the stop left it: the rows gone, the segments and the marker there.
        copy_dir(&aside, &shard.join("docs"));
        std::fs::write(shard.join("docs/_clearing"), b"").unwrap();

        let store = open(&shard);
        if !write_first {
            assert_eq!(hits(&store, "docs", "*"), 0);
        }
        fill(&store, "docs", 2);
        assert_eq!(hits(&store, "docs", "*"), 2, "{write_first}");
        assert!(!shard.join("docs/_clearing").exists());
        store.shutdown().expect("shutdown");
        drop(store);
        let store = open(&shard);
        assert_eq!(hits(&store, "docs", "*"), 2, "{write_first}");
        assert_eq!(store.document_count("docs").unwrap(), 2);
    }
}

/// A clear that fails on a file it cannot delete, in a node that runs on: the deleted documents
/// are not searched, and once the cause is gone the next use finishes it.
#[cfg(unix)]
#[test]
fn a_clear_that_failed_serves_none_of_the_deleted_documents() {
    use std::os::unix::fs::PermissionsExt;
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let store = open(shard);
    fill(&store, "docs", 10);
    let stuck = shard.join("docs/stuck");
    std::fs::create_dir_all(&stuck).unwrap();
    std::fs::write(stuck.join("file"), b"").unwrap();
    let mode = |mode| std::fs::set_permissions(&stuck, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o555);

    let cleared = store.clear_index("docs");
    let searched = store.search_documents("docs", "*", 10, None);
    mode(0o755);
    cleared.expect_err("a file could not be deleted");
    if let Ok(found) = searched {
        assert_eq!(found.hits.len(), 0);
    }
    assert_eq!(hits(&store, "docs", "*"), 0);
    fill(&store, "docs", 2);
    assert_eq!(hits(&store, "docs", "*"), 2);
}

/// A tail to replay, and a documents table that cannot be read: the open fails, rather than take
/// every document in the tail for a deleted one.
#[test]
fn a_replay_that_cannot_read_the_documents_fails_and_deletes_none() {
    let temp = TempDir::new().unwrap();
    let live = temp.path().join("live");
    let crashed = temp.path().join("crashed");
    let store = open(&live);
    fill(&store, "docs", 10);
    for n in 0..5 {
        store
            .apply_write(
                "docs",
                WalOp::Put {
                    id: format!("doc-{n}"),
                    json_blob: Some(body("docs", n + 100)),
                },
            )
            .expect("write");
    }
    // Dropped without a commit, so the five stay in the WAL alone; and before the copy, because
    // Windows locks an open redb file against reading.
    drop(store);
    copy_dir(&live, &crashed);

    let data = TableDefinition::<&str, &[u8]>::new("data_docs");
    let aside = TableDefinition::<&str, &[u8]>::new("aside");
    let unreadable = TableDefinition::<u64, u64>::new("data_docs");
    let file = crashed.join("docs/store.redb");
    {
        let db = Database::open(&file).unwrap();
        let txn = db.begin_write().unwrap();
        txn.rename_table(data, aside).unwrap();
        txn.open_table(unreadable).unwrap();
        txn.commit().unwrap();
    }
    {
        let store = open(&crashed);
        assert!(store.open_index("docs").is_err());
    }
    {
        let db = Database::open(&file).unwrap();
        let txn = db.begin_write().unwrap();
        txn.delete_table(unreadable).unwrap();
        txn.rename_table(aside, data).unwrap();
        txn.commit().unwrap();
    }
    let store = open(&crashed);
    store.open_index("docs").expect("open");
    assert_eq!(hits(&store, "docs", "*"), 10);
    assert_eq!(stored(&store, "docs", 2), Some(body("docs", 102)));
}

/// Whether some other open of `path` would succeed: redb refuses a file this process has open.
fn file_is_closed(path: &Path) -> bool {
    // Read-only: a read-write open would itself write the file's header.
    match redb::Builder::new().open_read_only(path) {
        Ok(_) => true,
        Err(redb::DatabaseError::DatabaseAlreadyOpen) => false,
        Err(e) => panic!("{}: {e}", path.display()),
    }
}

#[test]
fn an_evicted_index_closes_its_file_and_reopens_it_on_the_next_search() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let store = HybridStore::new(
        StorageConfig {
            max_open_indexes: 1,
            ..config(shard)
        },
        1,
    )
    .unwrap();
    fill(&store, "first", 10);
    assert!(
        !file_is_closed(&shard.join("first/store.redb")),
        "open with its index"
    );
    fill(&store, "second", 10);

    assert!(!store.is_index_open("first"), "evicted for the second");
    assert!(
        file_is_closed(&shard.join("first/store.redb")),
        "and its file closed"
    );

    assert_eq!(hits(&store, "first", "*"), 10);
    assert_eq!(stored(&store, "first", 4), Some(body("first", 4)));
    assert!(store.is_index_open("first"));
    assert!(!file_is_closed(&shard.join("first/store.redb")));
}

/// Copy a shard the store has open. A file listed and then gone before its copy is one the
/// store's merges or garbage collection deleted meanwhile; a killed process would not have left
/// it either, so it is skipped.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target: PathBuf = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            match std::fs::copy(entry.path(), &target) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => panic!("copy {}: {e}", entry.path().display()),
            }
        }
    }
}

/// The crash is a copy of the shard taken while the store has its files open: what a killed
/// process leaves on disk. Unix only: Windows locks an open redb file against reading.
#[cfg(unix)]
#[test]
fn a_crash_replays_the_index_with_a_tail_and_leaves_every_other_file_closed() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path().join("shard");
    let crashed = temp.path().join("crashed");
    {
        let store = open(&shard);
        fill(&store, "busy", 10);
        fill(&store, "idle", 10);
        fill(&store, "quiet", 10);
        for n in 10..15 {
            store
                .apply_write(
                    "busy",
                    WalOp::Put {
                        id: format!("doc-{n}"),
                        json_blob: Some(body("busy", n)),
                    },
                )
                .unwrap();
        }
        copy_dir(&shard, &crashed);
    }

    let store = open(&crashed);
    let plan = store.recover_indices().expect("recover");
    assert_eq!(plan.recovered, ["busy"]);
    assert!(plan.failed.is_empty());
    assert!(store.is_index_open("busy"));
    for index in ["idle", "quiet"] {
        assert!(!store.is_index_open(index), "{index} has nothing to replay");
        assert!(
            file_is_closed(&crashed.join(index).join("store.redb")),
            "{index}'s file was opened to look, and closed"
        );
    }
    store.commit_index("busy").unwrap();
    assert_eq!(hits(&store, "busy", "*"), 15);
}

/// Reads over closed indexes write nothing to their files. redb writes and flushes a file's
/// header when it opens it for writing and again when it closes it, so boot's WAL scan, a
/// listing or a schema survey over thousands of indexes that opened each file that way was
/// thousands of flushes; they open it read-only.
#[test]
fn reading_closed_indexes_leaves_their_files_untouched() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let names = ["one", "two", "three"];
    {
        let store = open(shard);
        for name in names {
            fill(&store, name, 5);
        }
        store.shutdown().expect("shutdown");
    }
    let files = |names: &[&str]| -> Vec<(Vec<u8>, std::time::SystemTime)> {
        names
            .iter()
            .map(|name| {
                let path = shard.join(name).join("store.redb");
                let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
                (std::fs::read(&path).unwrap(), modified)
            })
            .collect()
    };
    let before = files(&names);

    let store = open(shard);
    let plan = store.recover_indices().expect("recover");
    assert!(
        plan.recovered.is_empty() && plan.failed.is_empty(),
        "{plan:?}"
    );
    assert_eq!(store.get_index_names().unwrap().len(), names.len());
    assert_eq!(store.schema_records().unwrap().len(), names.len());
    for name in names {
        assert_eq!(store.document_count(name).unwrap(), 5);
        assert!(store.get_schema(name).unwrap().is_some());
        assert!(file_is_closed(&shard.join(name).join("store.redb")));
    }
    assert!(files(&names) == before, "a read changed an index's file");
}

/// An index dropped before the upgrade stays dropped when the upgrade is stopped after it has
/// taken the drop markers out of the file. What the drop had not deleted — the index's Tantivy
/// directory — is by then the only trace of it in the old layout, and read as one it was an
/// index: the next start brought it back, and its marker was lost.
#[test]
fn an_index_dropped_before_an_interrupted_upgrade_stays_dropped() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path();
    let left_behind = temp.path().join("_left_behind");
    {
        let store = open(shard);
        fill(&store, "gone", 5);
        fill(&store, "kept", 5);
        store.close_index("gone");
        copy_dir(&shard.join("gone"), &left_behind);
        std::fs::remove_file(left_behind.join("store.redb")).unwrap();
        store.drop_index("gone", 0).expect("drop");
        store.shutdown().expect("shutdown");
    }
    fold_into_old_layout(shard);

    // The upgrade, up to the transaction that leaves one index in the file: the directories
    // moved, the registry written, the markers taken out.
    std::fs::rename(shard.join("store.redb"), shard.join("_store.redb")).unwrap();
    std::fs::rename(shard.join("indices/kept"), shard.join("kept")).unwrap();
    std::fs::remove_dir(shard.join("indices")).unwrap();
    std::fs::rename(&left_behind, shard.join("gone")).unwrap();
    let version = {
        let db = Database::open(shard.join("_store.redb")).unwrap();
        let txn = db.begin_write().unwrap();
        let version = {
            let mut schemas = txn.open_table(SCHEMA).unwrap();
            let marker: IndexSchema =
                serde_json::from_slice(schemas.get("gone").unwrap().expect("a marker").value())
                    .unwrap();
            schemas.remove("gone").unwrap();
            marker.version
        };
        txn.commit().unwrap();
        let registry = Database::create(shard.join("_registry.redb")).unwrap();
        let txn = registry.begin_write().unwrap();
        txn.open_table(LIVE).unwrap().insert("kept", ()).unwrap();
        txn.open_table(DROPPED)
            .unwrap()
            .insert("gone", version)
            .unwrap();
        txn.commit().unwrap();
        version
    };

    let store = open(shard);
    assert_new_layout(shard, &["kept"]);
    assert!(!shard.join("gone").exists());
    let marker = store.get_schema("gone").unwrap().expect("its marker");
    assert_eq!(marker.state, SchemaState::Dropped);
    assert_eq!(marker.version, version);
    assert_eq!(hits(&store, "kept", "*"), 5);
}

/// A 0.3 node started on an upgraded shard finds none of its data and begins an old layout
/// beside it. The next upgrade takes neither for the other: it refuses, with every index as it
/// was, and goes on once what the old node wrote is moved away.
#[test]
fn a_shard_an_old_node_ran_on_after_its_upgrade_is_refused_untouched() {
    let temp = TempDir::new().unwrap();
    let shard = temp.path().join("shard");
    let other = temp.path().join("other");
    std::fs::create_dir_all(&shard).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let before = {
        let store = open(&shard);
        fill(&store, "docs", 10);
        let before = snapshot(&store, &["docs"], 10);
        store.shutdown().expect("shutdown");
        before
    };
    {
        let store = open(&other);
        fill(&store, "docs", 3);
        store.shutdown().expect("shutdown");
    }
    fold_into_old_layout(&other);
    for name in ["store.redb", "indices"] {
        std::fs::rename(other.join(name), shard.join(name)).unwrap();
    }

    for _ in 0..2 {
        let err = HybridStore::new(config(&shard), 1)
            .err()
            .expect("not one shard's data, but two");
        assert!(err.to_string().contains("0.3 node has started"), "{err}");
        assert!(shard.join("store.redb").is_file() && shard.join("indices/docs").is_dir());
    }

    for name in ["store.redb", "indices"] {
        std::fs::rename(shard.join(name), other.join(name)).unwrap();
    }
    let store = open(&shard);
    assert_eq!(snapshot(&store, &["docs"], 10), before);
}
