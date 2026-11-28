//! Ghost functions (ROADMAP Y3): a ghost's value transformed before its tokenizer reads it.
//!
//! The index is files: `path` and `url` stored once, `names` a list, with ghosts cutting the
//! path into its parts, reducing the URL to its host and reversing the names.

use serde_json::{Value as JsonValue, json};
use storage::{HybridStore, IndexSchema, SearchOptions, StorageConfig, WalOp};
use tempfile::TempDir;

const INDEX: &str = "files";

fn config(path: &std::path::Path) -> StorageConfig {
    StorageConfig {
        max_open_indexes: 0,
        shard_path: path.to_path_buf(),
        indexer_memory_budget: 32 * 1024 * 1024,
        indexer_memory_min_mb: 16,
        indexer_memory_max_mb: 256,
        total_memory_limit_bytes: 2048 * 1024 * 1024,
        memory_pressure_threshold_percent: 80,
        indexer_num_threads: 1,
        merge_num_threads: 1,
        reclaim_deleted_ratio: 0.0,
        default_batch_size: 100_000,
        wal_sync: true,
        quick_repair: true,
        document_compression: Default::default(),
        commit_interval_ms: 0,
        query: Default::default(),
    }
}

/// A schema as `PUT /_config` takes it, normalized and checked as every node stores it.
fn declared(body: JsonValue) -> Result<IndexSchema, String> {
    let mut schema: IndexSchema = serde_json::from_value(body).map_err(|err| err.to_string())?;
    schema.normalize_after_deserialization();
    schema.validate_ghosts()?;
    Ok(schema)
}

fn files() -> IndexSchema {
    declared(json!({"fields": {
        "path": {"type": "string"},
        "url": {"type": "string"},
        "names": {"type": "string"},
        "path_base": {"type": "text", "tokenizer": "raw", "ghost": {"source": "path", "fn": "basename"}},
        "path_dir": {"type": "text", "tokenizer": "raw", "ghost": {"source": "path", "fn": "dirname"}},
        "path_ext": {"type": "text", "tokenizer": "raw_fold", "ghost": {"source": "path", "fn": "extension"}},
        "url_host": {"type": "text", "tokenizer": "raw_fold", "ghost": {"source": "url", "fn": "host"}},
        "names_rev": {"type": "text", "tokenizer": "raw_fold", "ghost": {"source": "names", "fn": "reverse"}},
        "base_rev": {"type": "text", "tokenizer": "raw_fold",
                     "ghost": {"source": "path", "fn": ["basename", "reverse"]}},
    }}))
    .expect("valid declaration")
}

fn write(store: &HybridStore) {
    for (id, body) in [
        (
            "lib",
            json!({"path": "crates/storage/src/lib.rs", "url": "https://Docs.example.com:8443/storage",
                   "names": ["KeyReloader", "ShardWriter"]}),
        ),
        (
            "readme",
            json!({"path": "README.md", "url": "mailto:team@example.org", "names": ["Overview"]}),
        ),
        (
            "archive",
            json!({"path": "dist/cameodb.TAR.GZ", "url": "not a url at all/",
                   "names": ["Reloader", "TarWriter"]}),
        ),
    ] {
        store
            .apply_write(
                INDEX,
                WalOp::Put {
                    id: id.to_string(),
                    json_blob: Some(body),
                },
            )
            .expect("write");
    }
}

fn store(temp: &TempDir) -> HybridStore {
    let store = HybridStore::new(config(temp.path()), 1).expect("store");
    store.store_schema_and_cache(INDEX, &files()).unwrap();
    write(&store);
    store.commit_index(INDEX).unwrap();
    store
}

fn found(store: &HybridStore, query: &str) -> Vec<String> {
    let outcome = store
        .search_documents(INDEX, query, 100, None)
        .unwrap_or_else(|err| panic!("{query:?}: {err}"));
    assert!(
        outcome.discarded.is_empty(),
        "{query}: {:?}",
        outcome.discarded
    );
    let mut ids: Vec<String> = outcome
        .hits
        .iter()
        .map(|(_, hit)| hit["id"].as_str().expect("id").to_string())
        .collect();
    ids.sort();
    ids
}

#[test]
fn each_function_feeds_its_column() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);

    assert_eq!(found(&store, "path_base:lib.rs"), ["lib"]);
    assert_eq!(found(&store, r#"path_dir:"crates/storage/src""#), ["lib"]);
    assert_eq!(found(&store, "path_dir:dist"), ["archive"]);
    // README.md has no directory, so it gives the column nothing.
    assert_eq!(found(&store, "path_ext:md"), ["readme"]);
    assert_eq!(
        found(&store, "path_ext:gz"),
        ["archive"],
        "folded by raw_fold"
    );
    assert_eq!(found(&store, "url_host:docs.example.com"), ["lib"]);
    assert_eq!(found(&store, "url_host:example.org"), ["readme"]);
    // Each element of a list, reversed: a suffix is a prefix of the reversed value.
    assert_eq!(found(&store, "names_rev:redaoler*"), ["archive", "lib"]);
    assert_eq!(found(&store, "names_rev:retirw*"), ["archive", "lib"]);
    // Functions compose in order: the file name, reversed.
    assert_eq!(found(&store, "base_rev:sr.*"), ["lib"]);

    // The stored body is as written, and no ghost is in a hit.
    let outcome = store
        .search_documents(INDEX, "path_base:lib.rs", 10, None)
        .unwrap();
    let hit = &outcome.hits[0].1;
    assert_eq!(hit["path"], "crates/storage/src/lib.rs");
    assert!(
        hit.get("path_base").is_none() && hit.get("names_rev").is_none(),
        "{hit}"
    );
}

/// The builder is the write's and the replay's, so a document replayed from the WAL is
/// transformed exactly as it was when written.
#[test]
fn a_replayed_document_is_transformed_as_the_write_was() {
    let temp = TempDir::new().unwrap();
    {
        let store = HybridStore::new(config(temp.path()), 1).expect("store");
        store.store_schema_and_cache(INDEX, &files()).unwrap();
        write(&store);
        // No commit: this is the crash.
    }
    let store = HybridStore::new(config(temp.path()), 1).expect("store");
    store.recover_indices().expect("recovery");
    store.commit_index(INDEX).unwrap();
    assert_eq!(found(&store, "path_ext:rs"), ["lib"]);
    assert_eq!(found(&store, "names_rev:redaoler*"), ["archive", "lib"]);
}

/// A cut array leads with the elements a ghost's clause matched, tested as the ghost wrote them.
#[test]
fn a_cut_array_leads_with_the_elements_a_transformed_ghost_matched() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    let query = "names_rev:retirwdrahs";
    let opts = SearchOptions {
        array_limit: Some(1),
        match_query: Some(query),
        ..Default::default()
    };
    let outcome = store
        .search_documents_with(INDEX, query, 10, None, &opts)
        .expect("search");
    let hit = &outcome.hits[0].1;
    assert_eq!(hit["names"], json!(["ShardWriter"]), "{hit}");
    assert_eq!(hit["_matched_elements"]["names"], json!([1]), "{hit}");
}

#[test]
fn functions_are_declared_by_name_and_read_back_as_written() {
    let schema = files();
    let ghost =
        |name: &str| serde_json::to_value(schema.fields[name].ghost.as_ref().unwrap()).unwrap();
    assert_eq!(
        ghost("path_ext"),
        json!({"source": "path", "fn": "extension"})
    );
    assert_eq!(
        ghost("base_rev"),
        json!({"source": "path", "fn": ["basename", "reverse"]})
    );

    let unknown = declared(json!({"fields": {
        "path": {"type": "string"},
        "path_x": {"type": "text", "ghost": {"source": "path", "fn": "reversed"}},
    }}))
    .expect_err("an unknown function");
    assert!(
        unknown.contains("\"reversed\"")
            && unknown.contains("reverse, basename, dirname, extension, host"),
        "{unknown}"
    );

    // `reverse` reads words in both directions only where words are whole values or split at
    // spaces and punctuation.
    for tokenizer in ["code", "en_stem", "trigram"] {
        let refused = declared(json!({"fields": {
            "name": {"type": "string"},
            "name_rev": {"type": "text", "tokenizer": tokenizer,
                         "ghost": {"source": "name", "fn": "reverse"}},
        }}))
        .expect_err(tokenizer);
        assert!(refused.contains("reverse under raw, raw_fold"), "{refused}");
    }
    for tokenizer in ["raw", "default_fold", "code_ident"] {
        declared(json!({"fields": {
            "name": {"type": "string"},
            "name_rev": {"type": "text", "tokenizer": tokenizer,
                         "ghost": {"source": "name", "fn": "reverse"}},
        }}))
        .unwrap_or_else(|err| panic!("{tokenizer}: {err}"));
    }

    // A ghost reading every value under its source's analysis builds the same column twice —
    // unless a function changes the values.
    let twice = declared(json!({"fields": {
        "title": {"type": "text"},
        "title_copy": {"type": "text", "ghost": {"source": "title"}},
    }}))
    .expect_err("the same column twice");
    assert!(twice.contains("same column twice"), "{twice}");
    declared(json!({"fields": {
        "title": {"type": "text"},
        "title_rev": {"type": "text", "ghost": {"source": "title", "fn": "reverse"}},
    }}))
    .expect("a function makes it another column");
}

/// The functions are part of the column: hashed, and a change refused on a populated index,
/// where a change of source is for new writes.
#[test]
fn a_change_of_functions_is_a_conflict_and_is_hashed() {
    let base = files();
    let mut changed = base.clone();
    changed
        .fields
        .get_mut("path_ext")
        .unwrap()
        .ghost
        .as_mut()
        .unwrap()
        .functions = vec![storage::GhostFn::Basename];
    let changes = base.rebuild_changes(&changed);
    assert!(
        changes
            .iter()
            .any(|change| change.conflicts && change.what == "path_ext: fn extension → basename"),
        "{changes:?}"
    );
    assert_ne!(
        base.calculate_fingerprint(),
        changed.calculate_fingerprint()
    );

    // Without functions a ghost is written as before they existed, with no `fn` key, which is
    // what keeps its thumbprint the one it had.
    let plain = declared(json!({"fields": {
        "path": {"type": "string"},
        "path_text": {"type": "text", "ghost": {"source": "path"}},
    }}))
    .unwrap();
    let ghost = serde_json::to_value(plain.fields["path_text"].ghost.as_ref().unwrap()).unwrap();
    assert_eq!(ghost, json!({"source": "path"}));
}
