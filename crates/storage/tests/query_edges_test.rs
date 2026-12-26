//! Clauses at the edge of what their field or their operator takes: values holding the grammar's own
//! characters, letters whose lower case is longer, the first and the last address, a field named
//! like a path, and documents without the field a search is sorted on.

use serde_json::json;
use storage::grep::GrepSpec;
use storage::{HybridStore, IndexSchema, SearchOptions, SortOrder, SortSpec, StorageConfig, WalOp};
use tempfile::TempDir;

const INDEX: &str = "edges";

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
        "tag": {"type": "string"},
        "title": {"type": "text", "fast": false},
        "src": {"type": "ip"},
        "data": {"type": "json", "paths": false},
        "data.kind": {"type": "string"},
        "host.name": {"type": "string"},
        "host.name_rev": {"type": "text", "tokenizer": "raw",
                          "ghost": {"source": "host.name", "fn": "reverse"}},
        "code": {"type": "text", "tokenizer": "trigram"},
    }}))
    .expect("schema");
    schema.normalize_after_deserialization();
    schema.validate_ghosts().expect("ghosts");
    store
        .store_schema_and_cache(INDEX, &schema)
        .expect("store schema");
    let ops = [
        (
            "page",
            json!({"tag": "app/[locale]/page.tsx", "title": "beta"}),
        ),
        ("quote", json!({"tag": "say \"hi\" now", "title": "alpha"})),
        ("pipe", json!({"tag": "C|x"})),
        ("low", json!({"src": "::1", "title": "gamma"})),
        ("four", json!({"src": "10.0.0.1"})),
        ("kind", json!({"data": {"kind": "a"}, "data.kind": "leaf"})),
        ("host", json!({"host.name": "db.example.com"})),
        ("city", json!({"code": "İstanbul is large"})),
        ("street", json!({"code": "ΟΔΟΣ here"})),
    ]
    .into_iter()
    .map(|(id, body)| WalOp::Put {
        id: id.to_string(),
        json_blob: Some(body),
    })
    .collect();
    store.apply_batch(INDEX, ops).expect("write");
    store.commit_index(INDEX).expect("commit");
    store
}

/// The ids `query` finds, sorted. The query must run whole.
fn found(store: &HybridStore, query: &str, options: &SearchOptions) -> Vec<String> {
    let outcome = store
        .search_documents_with(INDEX, query, 100, None, options)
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

#[test]
fn a_clause_at_the_edge_finds_what_it_names() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for (query, wanted) in [
        // A prefix holding what closes a range, or what a quote has to escape.
        ("tag:app/[locale]/*", &["page"][..]),
        (r"tag:app/\[locale\]/*", &["page"]),
        ("tag:C|*", &["pipe"]),
        (r#"tag:say\ \"hi*"#, &["quote"]),
        // No address is below the first or above the last.
        ("src:<::", &[]),
        ("src:>ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", &[]),
        ("src:>=::", &["four", "low"]),
        // A field of its own beside a json field of the first half of its name.
        ("data.kind:leaf", &["kind"]),
        // A ghost whose name holds a dot.
        ("host.name:*example.com", &["host"]),
        // A set on the key, with no space before its bracket.
        ("id:IN[page pipe]", &["page", "pipe"]),
        ("id:IN[page]", &["page"]),
    ] {
        assert_eq!(
            found(&store, query, &SearchOptions::default()),
            wanted,
            "{query:?}"
        );
    }
}

/// `İ` is two characters in lower case, and `Σ` at the end of a word has a lower case of its own.
#[test]
fn a_grep_finds_letters_whose_lower_case_differs() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for (pattern, wanted) in [("İstanbul", "city"), ("ΟΔΟΣ", "street"), ("οδοσ", "street")]
    {
        let grep = GrepSpec {
            field: "code".to_string(),
            pattern: pattern.to_string(),
            case_sensitive: false,
        };
        let options = SearchOptions {
            grep: Some(&grep),
            ..Default::default()
        };
        assert_eq!(found(&store, "*", &options), [wanted], "{pattern}");
    }
}

/// Sorted on text without a column, a document without the field comes last, whichever way.
#[test]
fn a_document_without_the_sort_field_comes_last() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for (order, wanted) in [
        (SortOrder::Asc, ["quote", "page", "low"]),
        (SortOrder::Desc, ["low", "page", "quote"]),
    ] {
        let sort = SortSpec {
            field: "title".to_string(),
            order,
        };
        let outcome = store.search_documents(INDEX, "*", 5, Some(&sort)).unwrap();
        let ids: Vec<&str> = outcome
            .hits
            .iter()
            .filter_map(|(_, doc)| doc["id"].as_str())
            .collect();
        assert_eq!(ids[..3], wanted, "{order:?}");
        assert_eq!(ids.len(), 5);
    }
}
