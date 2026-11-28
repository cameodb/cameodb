//! A json field that indexes its paths (P5): each leaf under its key's path and by its own type,
//! beside the words of the whole value, with a fast column per path for ranges.
//!
//! What a json field written as text alone answers — the words, and a note for every path and
//! range — is `discarded_clauses_test`'s and `unresolvable_fields_test`'s; this is the other mode.

use std::collections::HashMap;

use serde_json::json;
use storage::{FieldDef, HybridStore, IndexSchema, StorageConfig, TantivyFieldType, WalOp};
use tempfile::TempDir;

fn config(path: std::path::PathBuf) -> StorageConfig {
    StorageConfig {
        max_open_indexes: 0,
        shard_path: path,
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

/// A json field `cells` as declared, `tag` beside it, and the documents written.
fn store_with(temp: &TempDir, cells: FieldDef, docs: &[(&str, serde_json::Value)]) -> HybridStore {
    let store = HybridStore::new(config(temp.path().to_path_buf()), 1).unwrap();
    let mut fields = HashMap::new();
    let mut tag = FieldDef::new("tag".to_string(), TantivyFieldType::String);
    tag.fast = Some(false);
    fields.insert("tag".to_string(), tag);
    fields.insert("cells".to_string(), cells);
    let schema = IndexSchema {
        fields,
        ..Default::default()
    };
    store.store_schema_and_cache("t", &schema).unwrap();
    for (id, body) in docs {
        store
            .apply_write(
                "t",
                WalOp::Put {
                    id: id.to_string(),
                    json_blob: Some(body.clone()),
                },
            )
            .unwrap();
    }
    store.commit_index("t").unwrap();
    store
}

fn cells(fast: bool) -> FieldDef {
    let mut field = FieldDef::new("cells".to_string(), TantivyFieldType::Json);
    assert!(
        field.indexes_paths(),
        "a json field made now indexes its paths"
    );
    field.fast = Some(fast);
    field
}

fn rows() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        (
            "r1",
            json!({"tag": "a", "cells": {"unit": "kn", "amount": 5, "paid": true,
                    "when": "2024-03-01T10:00:00Z", "note": "first payment"}}),
        ),
        (
            "r2",
            json!({"tag": "b", "cells": {"unit": "eur", "amount": 40, "paid": false,
                    "when": "2023-11-20T08:30:00Z", "note": "second payment"}}),
        ),
        (
            "r3",
            json!({"tag": "c", "cells": {"unit": "kn", "amount": 2.5,
                    "lines": [{"sku": "x1", "qty": 2}, {"sku": "y7", "qty": 9}]}}),
        ),
    ]
}

/// The ids a query finds, sorted, with what it reported dropped.
fn found(store: &HybridStore, query: &str) -> (Vec<String>, Vec<String>) {
    let outcome = store
        .search_documents("t", query, 10, None)
        .unwrap_or_else(|err| panic!("{query:?} failed: {err}"));
    let mut ids: Vec<String> = outcome
        .hits
        .iter()
        .map(|(_, hit)| hit["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    (ids, outcome.discarded)
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn a_value_at_a_path_matches_by_its_own_type_and_the_words_still_match() {
    let temp = TempDir::new().unwrap();
    let store = store_with(&temp, cells(true), &rows());

    for (query, want) in [
        // A string at a path, alone, as a phrase and in a set.
        ("cells.unit:kn", &["r1", "r3"][..]),
        ("cells.note:\"second payment\"", &["r2"]),
        ("cells.unit: IN [eur]", &["r2"]),
        // A number, an integer and a float, and a boolean.
        ("cells.amount:5", &["r1"]),
        ("cells.amount:2.5", &["r3"]),
        ("cells.paid:true", &["r1"]),
        // An RFC 3339 string is a date.
        ("cells.when:2024-03-01T10:00:00Z", &["r1"]),
        // Each object of an array under the same paths.
        ("cells.lines.sku:y7", &["r3"]),
        // The words of the whole value, as every json field has them: keys and values alike.
        ("cells:kn", &["r1", "r3"]),
        ("cells:payment", &["r1", "r2"]),
        ("cells:amount", &["r1", "r2", "r3"]),
        // Beside another field.
        ("tag:a AND cells.unit:kn", &["r1"]),
    ] {
        let (hits, dropped) = found(&store, query);
        assert_eq!(hits, ids(want), "{query:?}");
        assert!(dropped.is_empty(), "{query:?}: {dropped:?}");
    }
    // A value at the wrong path is a miss, not a match through the words.
    assert!(found(&store, "cells.unit:payment").0.is_empty());
}

#[test]
fn a_range_at_a_path_runs_from_the_fast_column() {
    let temp = TempDir::new().unwrap();
    let store = store_with(&temp, cells(true), &rows());

    for (query, want) in [
        ("cells.amount:>3", &["r1", "r2"][..]),
        ("cells.amount:[1 TO 6]", &["r1", "r3"]),
        ("cells.amount:<=2.5", &["r3"]),
        ("cells.when:[2024-01-01T00:00:00Z TO *]", &["r1"]),
        ("cells.when:<2024-01-01T00:00:00Z", &["r2"]),
        ("cells.lines.qty:>5", &["r3"]),
        ("cells.unit:[a TO f]", &["r2"]),
    ] {
        let (hits, dropped) = found(&store, query);
        assert_eq!(hits, ids(want), "{query:?}");
        assert!(dropped.is_empty(), "{query:?}: {dropped:?}");
    }

    // The root holds the words of the whole value: nothing to compare, and the note says where to.
    let (hits, dropped) = found(&store, "cells:>3");
    assert!(hits.is_empty());
    assert!(
        dropped
            .iter()
            .any(|note| note.contains("Range on a path inside it")),
        "{dropped:?}"
    );
}

#[test]
fn without_a_fast_column_a_path_matches_and_a_range_at_it_is_reported() {
    let temp = TempDir::new().unwrap();
    let store = store_with(&temp, cells(false), &rows());

    assert_eq!(found(&store, "cells.unit:kn").0, ids(&["r1", "r3"]));
    let (hits, dropped) = found(&store, "cells.amount:>3");
    assert!(hits.is_empty());
    assert!(
        dropped
            .iter()
            .any(|note| note.contains("has no fast column") && note.contains("fast: true")),
        "{dropped:?}"
    );
    // The rest of a query still runs.
    let (hits, dropped) = found(&store, "tag:b AND cells.amount:>3");
    assert_eq!(hits, ids(&["r2"]));
    assert_eq!(dropped.len(), 1, "{dropped:?}");
}

#[test]
fn a_dotted_key_is_nested_only_with_expand_dots() {
    let docs = [("k1", json!({"tag": "a", "cells": {"k8s.node": "n1"}}))];

    let temp = TempDir::new().unwrap();
    let store = store_with(&temp, cells(true), &docs);
    assert!(found(&store, "cells.k8s.node:n1").0.is_empty());
    assert_eq!(found(&store, "cells.k8s\\.node:n1").0, ids(&["k1"]));

    let temp = TempDir::new().unwrap();
    let mut expanded = cells(true);
    expanded.expand_dots = Some(true);
    let store = store_with(&temp, expanded, &docs);
    assert_eq!(found(&store, "cells.k8s.node:n1").0, ids(&["k1"]));
}

#[test]
fn a_schema_stored_before_paths_keeps_its_build_and_its_thumbprint() {
    let stored: IndexSchema = serde_json::from_value(json!({
        "fields": {"cells": {"field_type": "json", "indexed": true}}
    }))
    .unwrap();
    let mut normalized = stored.clone();
    normalized.normalize_after_deserialization();
    let field = &normalized.fields["cells"];
    assert_eq!(field.paths, Some(false));
    assert!(!field.indexes_paths() && !field.is_fast());

    // Written out and read again — as `GET /_config` reports it — it is the same schema.
    let written = serde_json::to_value(&normalized).unwrap();
    assert_eq!(written["fields"]["cells"]["paths"], json!(false));
    let reread: IndexSchema = serde_json::from_value(written).unwrap();
    assert_eq!(
        reread.calculate_fingerprint(),
        stored.calculate_fingerprint()
    );

    // Declared with nothing said, a json field indexes paths, and that is another schema.
    let mut declared = stored.clone();
    declared.declare_json_paths();
    assert!(declared.fields["cells"].indexes_paths());
    assert_ne!(
        declared.calculate_fingerprint(),
        stored.calculate_fingerprint()
    );
}

#[test]
fn paths_are_a_built_property_and_are_refused_where_they_mean_nothing() {
    let schema = |cells: serde_json::Value| -> IndexSchema {
        serde_json::from_value(json!({"fields": {"cells": cells}})).unwrap()
    };
    let text_only = schema(json!({"field_type": "json", "paths": false}));
    let with_paths = schema(json!({"field_type": "json", "paths": true}));
    let expanded = schema(json!({"field_type": "json", "paths": true, "expand_dots": true}));

    let changes = text_only.rebuild_changes(&with_paths);
    assert!(
        changes
            .iter()
            .any(|c| c.what.contains("cells: paths false → true")),
        "{changes:?}"
    );
    let changes = with_paths.rebuild_changes(&expanded);
    assert!(
        changes
            .iter()
            .any(|c| c.what.contains("cells: expand_dots false → true")),
        "{changes:?}"
    );
    assert!(with_paths.rebuild_changes(&with_paths).is_empty());

    for (cells, says) in [
        (
            json!({"field_type": "text", "paths": true}),
            "only a json field",
        ),
        (
            json!({"field_type": "i64", "expand_dots": true}),
            "only a json field",
        ),
        (
            json!({"field_type": "json", "paths": false, "expand_dots": true}),
            "expand_dots without paths",
        ),
    ] {
        let err = schema(cells.clone()).validate_json_options().unwrap_err();
        assert!(err.contains(says), "{cells}: {err}");
    }
    assert!(expanded.validate_json_options().is_ok());
}

/// The paths a json field holds, with the types found at each, read from the index so a caller
/// can write a path without guessing the keys. The words of the whole value are not a path.
#[test]
fn the_paths_a_field_holds_are_listed_with_their_types() {
    let temp = TempDir::new().unwrap();
    let mut docs = rows();
    docs.push((
        "r4",
        json!({"tag": "d", "cells": {"k8s.node": "n1", "amount": "unknown"}}),
    ));
    let store = store_with(&temp, cells(true), &docs);

    let listed = store.json_paths("t");
    let cells = &listed["cells"];
    assert!(!cells.truncated);
    let types =
        |path: &str| -> Vec<&str> { cells.paths[path].iter().map(String::as_str).collect() };
    assert_eq!(types("unit"), ["text"]);
    assert_eq!(types("amount"), ["f64", "i64", "text"], "{cells:?}");
    assert_eq!(types("paid"), ["boolean"]);
    assert_eq!(types("when"), ["date"]);
    assert_eq!(types("lines.sku"), ["text"]);
    assert_eq!(types("lines.qty"), ["i64"]);
    assert_eq!(
        types("k8s\\.node"),
        ["text"],
        "a dot inside a key, written escaped"
    );
    assert!(!cells.paths.contains_key(""), "{cells:?}");
    assert!(!listed.contains_key("tag"), "only json fields");

    // A wide object is listed up to the cap, and says it was cut.
    let temp = TempDir::new().unwrap();
    let wide: serde_json::Map<String, serde_json::Value> = (0..storage::MAX_JSON_PATHS_LISTED + 20)
        .map(|n| (format!("k{n:04}"), json!(n)))
        .collect();
    let store = store_with(&temp, self::cells(true), &[("w", json!({"cells": wide}))]);
    let listed = store.json_paths("t");
    assert_eq!(listed["cells"].paths.len(), storage::MAX_JSON_PATHS_LISTED);
    assert!(listed["cells"].truncated);
}
