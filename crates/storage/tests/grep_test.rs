//! Grep through the store (ROADMAP Y6): a regex over a field's stored text, its candidates found
//! on the field's trigram ghost, verified against the text, counted as real matches, and each
//! hit carrying its matching lines.

use serde_json::{Value, json};
use storage::grep::GrepSpec;
use storage::{HybridStore, IndexSchema, SearchOptions, StorageConfig, WalOp};
use tempfile::TempDir;

const INDEX: &str = "code";

fn config(path: &std::path::Path, cap: usize) -> StorageConfig {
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
        query: storage::QueryPolicy {
            grep_max_candidates: cap,
            ..Default::default()
        },
    }
}

fn store(temp: &TempDir, cap: usize) -> HybridStore {
    let body = json!({"fields": {
        "path": {"type": "string"},
        "text": {"type": "text"},
        "plain": {"type": "text"},
        "text_sub": {"type": "text", "tokenizer": "trigram", "ghost": {"source": "text"}},
    }});
    let mut schema: IndexSchema = serde_json::from_value(body).expect("declaration");
    schema.normalize_after_deserialization();
    schema.validate_ghosts().expect("valid ghosts");
    let store = HybridStore::new(config(temp.path(), cap), 1).expect("store");
    store.store_schema_and_cache(INDEX, &schema).unwrap();
    for (id, path, text) in [
        (
            "watch",
            "src/key_watch.rs",
            "use std::sync::Arc;\n\npub fn spawn_reload(keys: Arc<Keys>) {\n    keys.reload();\n}\n",
        ),
        (
            "auth",
            "src/auth.rs",
            "fn key_reload() {}\nfn other() {\n    // reload here\n}\n",
        ),
        (
            "mention",
            "docs/notes.md",
            "The fn that does a _reload( is elsewhere.\n",
        ),
        ("split", "src/split.rs", "pub fn\n  late_reload(x: u8) {}\n"),
    ] {
        store
            .apply_write(
                INDEX,
                WalOp::Put {
                    id: id.to_string(),
                    json_blob: Some(json!({"path": path, "text": text, "plain": text})),
                },
            )
            .expect("write");
    }
    store.commit_index(INDEX).unwrap();
    store
}

fn spec(pattern: &str) -> GrepSpec {
    GrepSpec {
        field: "text".into(),
        pattern: pattern.into(),
        case_sensitive: false,
    }
}

fn grep(store: &HybridStore, query: &str, spec: &GrepSpec, limit: usize) -> storage::SearchOutcome {
    store
        .search_documents_with(
            INDEX,
            query,
            limit,
            None,
            &SearchOptions {
                grep: Some(spec),
                ..Default::default()
            },
        )
        .unwrap_or_else(|err| panic!("{query:?} {spec:?}: {err}"))
}

fn ids(outcome: &storage::SearchOutcome) -> Vec<String> {
    let mut ids: Vec<String> = outcome
        .hits
        .iter()
        .map(|(_, hit)| hit["id"].as_str().expect("id").to_string())
        .collect();
    ids.sort();
    ids
}

#[test]
fn a_pattern_matches_across_punctuation_and_line_ends() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 0);
    // `_reload(` is the literal: the mention holds it too, and the regex drops it.
    let outcome = grep(&store, "*", &spec(r"fn\s+\w+_reload\("), 10);
    assert_eq!(ids(&outcome), ["auth", "split", "watch"]);
    assert_eq!(outcome.total_hits, 3, "the count is of verified matches");
    let report = outcome.grep.expect("a report");
    assert_eq!(report.candidates, 4);
    assert_eq!(report.verified, 4);
    assert!(!report.partial);
    // With the rest of the query.
    let outcome = grep(&store, "path:src*", &spec(r"fn\s+\w+_reload\("), 10);
    assert_eq!(ids(&outcome), ["auth", "split", "watch"]);
    let outcome = grep(
        &store,
        "path:\"src/auth.rs\"",
        &spec(r"fn\s+\w+_reload\("),
        10,
    );
    assert_eq!(ids(&outcome), ["auth"]);
    // Counted alone.
    assert_eq!(
        grep(&store, "*", &spec(r"fn\s+\w+_reload\("), 0).total_hits,
        3
    );
}

#[test]
fn case_is_ignored_unless_asked_for() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 0);
    assert_eq!(ids(&grep(&store, "*", &spec("ARC<KEYS>"), 10)), ["watch"]);
    let exact = GrepSpec {
        case_sensitive: true,
        ..spec("ARC<KEYS>")
    };
    assert!(ids(&grep(&store, "*", &exact, 10)).is_empty());
    let exact = GrepSpec {
        case_sensitive: true,
        ..spec("Arc<Keys>")
    };
    assert_eq!(ids(&grep(&store, "*", &exact, 10)), ["watch"]);
}

#[test]
fn a_hit_carries_its_lines_and_ranges() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 0);
    let outcome = grep(
        &store,
        "path:\"src/key_watch.rs\"",
        &spec(r"\breload\("),
        10,
    );
    let hit: &Value = &outcome.hits[0].1;
    assert_eq!(
        hit["_grep"],
        json!({"field": "text", "lines": [
            {"line": 4, "text": "    keys.reload();", "ranges": [[9, 16]]}
        ]})
    );
    // The field need not be projected to be grepped.
    let outcome = store
        .search_documents_with(
            INDEX,
            "*",
            10,
            None,
            &SearchOptions {
                grep: Some(&spec(r"pub fn\s+late")),
                fields: Some(&["path".to_string()]),
                ..Default::default()
            },
        )
        .unwrap();
    let hit = &outcome.hits[0].1;
    assert!(hit.get("text").is_none(), "{hit}");
    assert_eq!(hit["_grep"]["lines"][0]["line"], 1);
    assert_eq!(hit["_grep"]["lines"][1]["text"], "  late_reload(x: u8) {}");
    assert_eq!(hit["_grep"]["lines"][1]["ranges"], json!([[0, 6]]));
}

#[test]
fn past_the_cap_the_result_is_partial() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 2);
    let outcome = grep(&store, "*", &spec(r"reload"), 10);
    let report = outcome.grep.expect("a report");
    assert!(report.partial);
    assert_eq!(report.candidates, 4);
    assert_eq!(report.verified, 2);
    assert_eq!(outcome.total_hits, 2);
}

#[test]
fn a_pattern_with_no_literal_needs_a_narrow_query() {
    let temp = TempDir::new().unwrap();
    // Under the cap, the rest of the query is the candidate set.
    let narrow = store(&temp, 0);
    assert_eq!(
        ids(&grep(
            &narrow,
            "path:\"src/auth.rs\"",
            &spec(r"\w+_\w+\("),
            10
        )),
        ["auth"]
    );
    drop(narrow);
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 2);
    let err = store
        .search_documents_with(
            INDEX,
            "*",
            10,
            None,
            &SearchOptions {
                grep: Some(&spec(r"\w+_\w+\(")),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("no literal"), "{err}");
    assert_eq!(
        ids(&grep(
            &store,
            "path:\"src/auth.rs\"",
            &spec(r"\w+_\w+\("),
            10
        )),
        ["auth"]
    );
}

#[test]
fn a_field_without_a_trigram_column_is_refused_by_name() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 0);
    let plain = GrepSpec {
        field: "plain".into(),
        ..spec("reload")
    };
    let err = store
        .search_documents_with(
            INDEX,
            "*",
            10,
            None,
            &SearchOptions {
                grep: Some(&plain),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("trigram column of 'plain'"),
        "{err}"
    );
    let bad = spec("(unclosed");
    let err = store
        .search_documents_with(
            INDEX,
            "*",
            10,
            None,
            &SearchOptions {
                grep: Some(&bad),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("does not parse"), "{err}");
}
