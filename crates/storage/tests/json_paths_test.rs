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
    found_up_to(store, query, 10)
}

fn found_up_to(store: &HybridStore, query: &str, limit: usize) -> (Vec<String>, Vec<String>) {
    let outcome = store
        .search_documents("t", query, limit, None)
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

/// A page sorted on a path (P7): each hit's id with the key it ordered on, as JSON.
fn sorted(
    store: &HybridStore,
    query: &str,
    field: &str,
    order: storage::SortOrder,
    limit: usize,
) -> Vec<(String, Option<serde_json::Value>)> {
    let sort = storage::SortSpec {
        field: field.to_string(),
        order,
    };
    store
        .search_keys(
            "t",
            query,
            limit,
            Some(&sort),
            &storage::SearchOptions::default(),
        )
        .unwrap_or_else(|err| panic!("sort on {field:?} failed: {err}"))
        .hits
        .into_iter()
        .map(|hit| (hit.id, hit.sort_key.map(|key| key.to_json())))
        .collect()
}

fn order_of(page: &[(String, Option<serde_json::Value>)]) -> Vec<&str> {
    page.iter().map(|(id, _)| id.as_str()).collect()
}

/// A path holding every kind, written across segments: integers and a float share one
/// segment's column, another segment holds integers alone, and the first segment written holds
/// no value at the path at all.
fn mixed_store(temp: &TempDir) -> HybridStore {
    let store = store_with(temp, cells(true), &[("none", json!({"tag": "x"}))]);
    let batches = [
        vec![
            ("five", json!({"cells": {"amount": 5}})),
            ("half", json!({"cells": {"amount": 2.5}})),
        ],
        vec![
            ("forty", json!({"cells": {"amount": 40}})),
            ("text", json!({"cells": {"amount": "n/a"}})),
            ("date", json!({"cells": {"amount": "2024-03-01T10:00:00Z"}})),
            ("yes", json!({"cells": {"amount": true}})),
            ("empty", json!({"cells": {"unit": "kn"}})),
        ],
    ];
    for batch in batches {
        for (id, body) in batch {
            let mut body = body;
            body["tag"] = json!("x");
            store
                .apply_write(
                    "t",
                    WalOp::Put {
                        id: id.to_string(),
                        json_blob: Some(body),
                    },
                )
                .unwrap();
        }
        store.commit_index("t").unwrap();
    }
    store
}

#[test]
fn a_sort_on_a_path_orders_kind_by_kind_across_segments() {
    use storage::SortOrder::{Asc, Desc};
    let temp = TempDir::new().unwrap();
    let store = mixed_store(&temp);

    let ascending = sorted(&store, "tag:x", "cells.amount", Asc, 20);
    assert_eq!(
        order_of(&ascending)[..6],
        ["half", "five", "forty", "date", "text", "yes"],
        "{ascending:?}"
    );
    // Missing last, whichever way.
    let mut tail: Vec<&str> = order_of(&ascending)[6..].to_vec();
    tail.sort();
    assert_eq!(tail, ["empty", "none"]);
    assert!(ascending[6..].iter().all(|(_, key)| key.is_none()));

    let keys: HashMap<&str, serde_json::Value> = ascending
        .iter()
        .filter_map(|(id, key)| Some((id.as_str(), key.clone()?)))
        .collect();
    assert_eq!(keys["half"], json!(2.5));
    assert_eq!(keys["forty"], json!(40));
    assert_eq!(keys["text"], json!("n/a"));
    assert_eq!(keys["yes"], json!(true));
    let when = chrono::DateTime::parse_from_rfc3339("2024-03-01T10:00:00Z").unwrap();
    assert_eq!(keys["date"], json!({"date": when.timestamp()}));

    // The kinds keep their order; the values in each turn around.
    let descending = sorted(&store, "tag:x", "cells.amount", Desc, 20);
    assert_eq!(
        order_of(&descending)[..6],
        ["forty", "five", "half", "date", "text", "yes"],
        "{descending:?}"
    );

    // A page shorter than the matches keeps the first of that order, not a sample of it.
    assert_eq!(
        order_of(&sorted(&store, "tag:x", "cells.amount", Desc, 2)),
        ["forty", "five"]
    );
}

#[test]
fn a_sort_on_a_path_orders_text_and_an_arrays_first_value() {
    use storage::SortOrder::{Asc, Desc};
    let temp = TempDir::new().unwrap();
    let store = store_with(&temp, cells(true), &rows());

    assert_eq!(
        order_of(&sorted(
            &store,
            "cells:payment OR tag:c",
            "cells.unit",
            Asc,
            10
        ))[..1],
        ["r2"],
        "eur before kn"
    );
    // r3's lines hold qty 2 and 9: it sorts by the first.
    let by_qty = sorted(&store, "tag:c", "cells.lines.qty", Desc, 10);
    assert_eq!(by_qty, vec![("r3".to_string(), Some(json!(2)))]);
    let by_when = sorted(&store, "cells:payment", "cells.when", Desc, 10);
    assert_eq!(order_of(&by_when), ["r1", "r2"]);
}

#[test]
fn a_sort_reaches_a_dotted_key_escaped_or_expanded() {
    use storage::SortOrder::Asc;
    let docs = [
        ("k1", json!({"tag": "a", "cells": {"k8s.node": "n2"}})),
        ("k2", json!({"tag": "a", "cells": {"k8s.node": "n1"}})),
    ];

    let temp = TempDir::new().unwrap();
    let store = store_with(&temp, cells(true), &docs);
    assert_eq!(
        order_of(&sorted(&store, "tag:a", r"cells.k8s\.node", Asc, 10)),
        ["k2", "k1"]
    );

    let temp = TempDir::new().unwrap();
    let mut expanded = cells(true);
    expanded.expand_dots = Some(true);
    let store = store_with(&temp, expanded, &docs);
    assert_eq!(
        order_of(&sorted(&store, "tag:a", "cells.k8s.node", Asc, 10)),
        ["k2", "k1"]
    );
}

#[test]
fn a_sort_on_a_path_without_columns_is_refused() {
    let temp = TempDir::new().unwrap();
    let store = store_with(&temp, cells(false), &rows());
    let sort = storage::SortSpec {
        field: "cells.amount".to_string(),
        order: storage::SortOrder::Asc,
    };
    let refused = store
        .search_keys(
            "t",
            "tag:a",
            10,
            Some(&sort),
            &storage::SearchOptions::default(),
        )
        .expect_err("no column, no sort");
    assert!(refused.to_string().contains("FAST"), "{refused}");
}

/// A field too wide for one listing is still in view: a cut listing names its top-level keys, and
/// the paths under any one path are listed on their own — that path, everything beneath it, and
/// nothing that merely starts with the same characters.
#[test]
fn a_wide_field_is_listed_a_part_at_a_time() {
    let mut deps = serde_json::Map::new();
    for n in 0..250 {
        deps.insert(format!("k{n:03}"), json!("1.0"));
    }
    let body = json!({"cells": {
        "deps": deps,
        "package": {"name": "x", "version": "0.1", "sdist": {"size": 12}},
        "packaged": true,
        "profile": {"release": {"lto": true}},
        "k8s.node": "n1",
    }});
    let temp = TempDir::new().unwrap();
    let store = store_with(&temp, self::cells(true), &[("w", body)]);

    let whole = &store.json_paths("t")["cells"];
    assert!(whole.truncated);
    assert_eq!(
        whole.top.iter().map(String::as_str).collect::<Vec<_>>(),
        ["deps", r"k8s\.node", "package", "packaged", "profile"]
    );

    let under = |path: &str| {
        store
            .json_paths_under("t", Some(("cells", path)))
            .remove("cells")
    };
    let package = under("package").expect("package holds paths");
    assert_eq!(
        package.paths.keys().map(String::as_str).collect::<Vec<_>>(),
        ["package.name", "package.sdist.size", "package.version"]
    );
    assert!(!package.truncated && package.top.is_empty());
    assert_eq!(
        under("package.sdist.size")
            .unwrap()
            .paths
            .keys()
            .collect::<Vec<_>>(),
        ["package.sdist.size"]
    );
    assert_eq!(
        under(r"k8s\.node")
            .unwrap()
            .paths
            .keys()
            .collect::<Vec<_>>(),
        [r"k8s\.node"]
    );
    assert!(under("pack").is_none(), "a part of a key is no path");
    assert!(under("package.sdist.siz").is_none());
    assert!(under("deps").unwrap().truncated, "250 keys under one path");
    // Another field, or none named, is not listed.
    assert!(store.json_paths_under("t", Some(("tag", ""))).is_empty());
}

/// A range compares each value as what it is — whole numbers, fractions, dates, strings — whichever
/// of them its bounds are, and whichever a segment happens to hold.
#[test]
fn a_range_at_a_path_compares_each_kind_of_value() {
    let temp = TempDir::new().unwrap();
    let store = store_with(&temp, cells(true), &[]);
    // A commit after each group, so that whole numbers, fractions and strings stand in columns of
    // their own.
    let groups = [
        vec![
            ("w0", json!(0)),
            ("w1", json!(1)),
            ("w2", json!(2)),
            ("w3", json!(3)),
            ("neg", json!(-4)),
        ],
        vec![("f1", json!(1.5)), ("f2", json!(2.5)), ("f3", json!(3.0))],
        vec![("big", json!(u64::MAX)), ("w9", json!(9))],
        vec![
            ("d1", json!("2024-06-01T00:00:00Z")),
            ("d2", json!("2024-06-15T12:00:00.5Z")),
        ],
        vec![
            ("s1", json!("2024-06-10")),
            ("s2", json!("kiwi")),
            ("yes", json!(true)),
        ],
    ];
    for group in groups {
        let puts = group
            .into_iter()
            .map(|(id, value)| WalOp::Put {
                id: id.to_string(),
                json_blob: Some(json!({"cells": {"v": value}})),
            })
            .collect();
        store.apply_batch("t", puts).unwrap();
        store.commit_index("t").unwrap();
    }
    for (query, want) in [
        ("cells.v:[1 TO 2.5]", &["f1", "f2", "w1", "w2"][..]),
        ("cells.v:[0.5 TO 3]", &["f1", "f2", "f3", "w1", "w2", "w3"]),
        ("cells.v:>2.5", &["big", "f3", "w3", "w9"]),
        ("cells.v:>=2.5", &["big", "f2", "f3", "w3", "w9"]),
        ("cells.v:{1 TO 3}", &["f1", "f2", "w2"]),
        ("cells.v:<-0.5", &["neg"]),
        ("cells.v:<-1e19", &[]),
        ("cells.v:>9223372036854775807", &["big"]),
        ("cells.v:[4 TO 18446744073709551615]", &["big", "w9"]),
        ("cells.v:[-4 TO 0]", &["neg", "w0"]),
        // A date compares the date-times, and the strings by their text.
        ("cells.v:>2024-06-05", &["d2", "s1", "s2"]),
        ("cells.v:[2024-06-01 TO 2024-06-30]", &["d1", "d2", "s1"]),
        (
            "cells.v:[2024-06-01T00:00:00Z TO 2024-06-30]",
            &["d1", "d2", "s1"],
        ),
        ("cells.v:<2024-06-15T12:00:00.5Z", &["d1"]),
        ("cells.v:>2024-06-15T12:00:00Z", &["d2"]),
        ("cells.v:[2024 TO 2025}", &["d1", "d2"]),
        // A number beside a word is a string.
        ("cells.v:[1 TO l}", &["s1", "s2"]),
        (
            "cells.v: IN [Kiwi 9 2.5 2024-06-01T00:00:00Z]",
            &["d1", "f2", "s2", "w9"],
        ),
    ] {
        let (hits, dropped) = found_up_to(&store, query, 50);
        assert_eq!(hits, ids(want), "{query:?}");
        assert!(dropped.is_empty(), "{query:?}: {dropped:?}");
    }
    let (hits, dropped) = found_up_to(&store, "cells.v:9 OR cells.v:>false", 50);
    assert_eq!(hits, ids(&["w9"]));
    assert!(dropped[0].contains("`cells.v:true`"), "{dropped:?}");
}
