//! What a query quotes is what it finds, and a value means the same inside `field:( … )` as after
//! `field:`.
//!
//! The passes that rewrite a query before tantivy reads it work on its text. Each used to find the
//! quotes and the groups for itself, so one of them changed a character inside a quoted value, or
//! left a value inside a group as it was. A delete by query runs the same passes, so there the
//! wrong character was a document lost.

use serde_json::json;
use storage::{HybridStore, IndexSchema, StorageConfig, StoreError, WalOp};
use tempfile::TempDir;

const INDEX: &str = "values";

/// Names that differ only in their whitespace.
const NAMES: [(&str, &str); 7] = [
    ("one", "a b"),
    ("two", "a  b"),
    ("tab", "a\tb"),
    ("line", "a\nb"),
    ("nbsp", "a\u{a0}b"),
    ("wide", "a\u{3000}b"),
    ("next", "a\u{85}b"),
];

fn store(temp: &TempDir) -> HybridStore {
    let config = StorageConfig {
        max_open_indexes: 0,
        shard_path: temp.path().to_path_buf(),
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
    };
    let store = HybridStore::new(config, 1).expect("store");
    let mut schema: IndexSchema = serde_json::from_value(json!({"fields": {
        "label": {"type": "string"},
        "title": {"type": "text"},
        "seen": {"type": "date"},
        "path": {"type": "facet"},
    }}))
    .expect("schema");
    schema.normalize_after_deserialization();
    store
        .store_schema_and_cache(INDEX, &schema)
        .expect("store schema");
    let mut ops: Vec<WalOp> = NAMES
        .iter()
        .map(|(id, label)| put(id, json!({"label": label})))
        .collect();
    ops.push(put(
        "morning",
        json!({"title": "Quick brown fox", "seen": "2024-06-15T10:00:00Z", "path": "/usr/lib"}),
    ));
    ops.push(put(
        "noon",
        json!({"title": "zebra", "seen": "2024-06-15T12:00:00Z", "path": "/usr/bin"}),
    ));
    store.apply_batch(INDEX, ops).expect("write");
    store.commit_index(INDEX).expect("commit");
    store
}

fn put(id: &str, body: serde_json::Value) -> WalOp {
    WalOp::Put {
        id: id.to_string(),
        json_blob: Some(body),
    }
}

/// The ids `query` finds, sorted. The query must run whole.
fn found(store: &HybridStore, query: &str) -> Vec<String> {
    let outcome = store
        .search_documents(INDEX, query, 100, None)
        .unwrap_or_else(|error| panic!("{query:?}: {error}"));
    assert!(
        outcome.discarded.is_empty(),
        "{query:?}: {:?}",
        outcome.discarded
    );
    let mut ids: Vec<String> = outcome
        .hits
        .iter()
        .map(|(_, doc)| doc["id"].as_str().unwrap_or_default().to_string())
        .collect();
    ids.sort();
    ids
}

/// A quoted value finds itself alone, whatever whitespace it holds: in a phrase, a set, a range.
#[test]
fn a_quoted_value_keeps_its_whitespace() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for (id, label) in NAMES {
        for query in [
            format!("label:\"{label}\""),
            format!("label:(\"{label}\")"),
            format!("label: IN [\"{label}\"]"),
            format!("label: IN [ \"{label}\" none ]"),
            format!("label:[\"{label}\" TO \"{label}\"]"),
            format!("label:([\"{label}\" TO \"{label}\"])"),
            format!("(label:\"{label}\" AND NOT label:none)"),
        ] {
            assert_eq!(found(&store, &query), [id], "{query:?}");
        }
    }
}

/// A delete by query deletes the document its quoted value names, and no other.
#[test]
fn a_delete_finds_the_quoted_value_alone() -> Result<(), StoreError> {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for (id, label) in NAMES {
        let matches =
            store.delete_query_matches(INDEX, &format!("label:\"{label}\""), 100, None)?;
        assert_eq!(matches.ids, [id], "{label:?}");
    }
    Ok(())
}

/// Whitespace outside quotes separates clauses, whichever character it is.
#[test]
fn whitespace_outside_quotes_separates_clauses() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for space in [" ", "\t", "\n", "\r\n", "\u{a0}", "\u{3000}", "\u{85}"] {
        let query = format!("title:zebra{space}OR{space}title:quick");
        assert_eq!(found(&store, &query), ["morning", "noon"], "{query:?}");
        let query = format!("label: IN [\"a b\"{space}\"a  b\"]");
        assert_eq!(found(&store, &query), ["one", "two"], "{query:?}");
    }
}

/// Every form a value takes after `field:` it takes inside `field:( … )`.
#[test]
fn a_value_means_the_same_inside_a_group() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for (alone, grouped) in [
        ("title:qui*", "title:(qui*)"),
        ("title:qui* OR title:zebra", "title:(qui* OR zebra)"),
        ("path:/usr/lib", "path:(/usr/lib)"),
        (
            "seen:\"2024-06-15 10:00:00\"",
            "seen:(\"2024-06-15 10:00:00\")",
        ),
        (
            "seen:[2024-06-15T11:00:00 TO 2024-06-16]",
            "seen:([2024-06-15T11:00:00 TO 2024-06-16])",
        ),
        (
            "seen:>\"2024-06-15 11:00:00\"",
            "seen:(>\"2024-06-15 11:00:00\")",
        ),
        ("label:>\"a b\"", "label:(>\"a b\")"),
    ] {
        let wanted = found(&store, alone);
        assert!(!wanted.is_empty(), "{alone:?}");
        assert_eq!(found(&store, grouped), wanted, "{grouped:?}");
    }
}

/// A set of dates is split where its elements end, not at the space inside a quoted one.
#[test]
fn a_date_set_takes_a_quoted_time() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    assert_eq!(
        found(
            &store,
            "seen: IN [\"2024-06-15 10:00:00\" 2024-06-15T12:00:00Z]"
        ),
        ["morning", "noon"]
    );
}

/// `"*"` in quotes is a star, which the grammar would read as an open end. The range is dropped
/// and named rather than run without its bound.
#[test]
fn a_quoted_star_is_no_open_end() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for query in [
        "label:one OR label:[\"*\" TO \"b\"]",
        "label:one OR label:>\"*\"",
        "label:one OR label:([a TO \"*\"])",
    ] {
        let outcome = store.search_documents(INDEX, query, 100, None).unwrap();
        assert_eq!(outcome.total_hits, 0, "{query:?}");
        assert_eq!(
            outcome.discarded.len(),
            1,
            "{query:?}: {:?}",
            outcome.discarded
        );
    }
    assert!(
        store
            .delete_query_matches(INDEX, "label:>\"*\"", 100, None)
            .is_err(),
        "a delete never runs a range without its bound"
    );
}
