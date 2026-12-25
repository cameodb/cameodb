//! What a delete by query finds on a shard (ROADMAP S1): exact clauses only, every match, and a
//! `text` clause checked against the stored value.

use serde_json::{Value as JsonValue, json};
use storage::{HybridStore, IndexSchema, StorageConfig, StoreError, WalOp};
use tempfile::TempDir;

const INDEX: &str = "events";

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

fn store_with(temp: &TempDir, docs: &[(&str, JsonValue)]) -> HybridStore {
    let store = HybridStore::new(config(temp.path()), 1).expect("store");
    let mut schema: IndexSchema = serde_json::from_value(json!({"fields": {
        "status": {"type": "string"},
        "company": {"type": "text"},
        "notes": {"type": "text"},
        "port": {"type": "u64"},
        "score": {"type": "f64"},
        "seen": {"type": "date"},
        "addr": {"type": "ip"},
        "active": {"type": "boolean"},
        "meta": {"type": "json"},
        "lang": {"type": "string"},
        "notes_en": {"type": "text", "tokenizer": "en_stem",
                     "ghost": {"source": "notes", "when": {"field": "lang", "in": ["en"]}}},
    }}))
    .expect("schema");
    schema.normalize_after_deserialization();
    schema.validate_ghosts().expect("ghosts");
    store
        .store_schema_and_cache(INDEX, &schema)
        .expect("store schema");
    let ops = docs
        .iter()
        .map(|(id, body)| WalOp::Put {
            id: id.to_string(),
            json_blob: Some(body.clone()),
        })
        .collect();
    store.apply_batch(INDEX, ops).expect("write");
    store.commit_index(INDEX).expect("commit");
    store
}

fn sample(temp: &TempDir) -> HybridStore {
    store_with(
        temp,
        &[
            (
                "a",
                json!({"status": "expired", "company": "Acme Corp", "port": 22, "score": 1.5,
                         "seen": "2025-01-10T00:00:00Z", "addr": "10.0.0.1", "active": false}),
            ),
            (
                "b",
                json!({"status": "expired", "company": "ACME CORP", "port": 443, "score": 7.0,
                         "seen": "2026-03-01T00:00:00Z", "addr": "10.0.9.9", "active": true}),
            ),
            (
                "c",
                json!({"status": "live", "company": ["Other Ltd", "Acme Corp"], "port": 3389,
                         "score": 9.5, "seen": "2026-06-01T00:00:00Z", "addr": "192.168.1.1",
                         "active": true}),
            ),
            (
                "d",
                json!({"status": "Expired", "company": "Beta", "port": 8080, "score": 3.0,
                         "seen": "2024-01-01T00:00:00Z", "addr": "2001:db8::1", "active": false}),
            ),
        ],
    )
}

fn matched(store: &HybridStore, query: &str) -> (Vec<String>, usize) {
    let found = store
        .delete_query_matches(INDEX, query, usize::MAX, None)
        .unwrap_or_else(|err| panic!("{query}: {err}"));
    let mut ids = found.ids;
    ids.sort();
    (ids, found.skipped_inexact)
}

fn counted(store: &HybridStore, query: &str) -> (usize, usize) {
    let count = store
        .delete_query_count(INDEX, query, None)
        .unwrap_or_else(|err| panic!("{query}: {err}"));
    (count.matched, count.skipped_inexact)
}

fn refusal(store: &HybridStore, query: &str) -> String {
    match store.delete_query_matches(INDEX, query, usize::MAX, None) {
        Ok(found) => panic!("{query}: accepted, matching {:?}", found.ids),
        Err(err @ StoreError::QueryParser(_)) => err.to_string(),
        Err(other) => panic!("{query}: refused the wrong way: {other}"),
    }
}

#[test]
fn exact_clauses_on_every_allowed_type() {
    let temp = TempDir::new().unwrap();
    let store = sample(&temp);
    let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    for (query, expected) in [
        ("status:expired", ids(&["a", "b"])),
        ("status: IN [live Expired]", ids(&["c", "d"])),
        ("status:[expired TO live]", ids(&["a", "b", "c"])),
        ("port:443", ids(&["b"])),
        ("port:[1000 TO 9000]", ids(&["c", "d"])),
        ("port: IN [22 8080]", ids(&["a", "d"])),
        ("score:>5", ids(&["b", "c"])),
        ("seen:<2025-06-01T00:00:00Z", ids(&["a", "d"])),
        ("addr:10.0.0.0/16", ids(&["a", "b"])),
        ("addr:2001:db8::1", ids(&["d"])),
        ("active:true", ids(&["b", "c"])),
        ("id:a", ids(&["a"])),
        ("id: IN [a c]", ids(&["a", "c"])),
        ("status:expired AND port:22", ids(&["a"])),
        ("status:expired OR status:live", ids(&["a", "b", "c"])),
        ("status:expired -port:22", ids(&["b"])),
    ] {
        assert_eq!(matched(&store, query), (expected, 0), "{query}");
    }
}

#[test]
fn a_text_clause_deletes_only_the_exact_stored_value() {
    let temp = TempDir::new().unwrap();
    let store = sample(&temp);
    // The phrase finds "Acme Corp", "ACME CORP" (the index lowercases) and an array holding
    // "Acme Corp"; only the exact values are kept.
    assert_eq!(
        matched(&store, r#"company:"Acme Corp""#),
        (vec!["a".to_string(), "c".to_string()], 1)
    );
    assert_eq!(
        matched(&store, r#"company:"Acme Corp" AND status:expired"#),
        (vec!["a".to_string()], 1),
        "b is expired too, and holds ACME CORP"
    );
    assert_eq!(
        matched(&store, r#"company:"acme corp""#),
        (vec![], 3),
        "case counts"
    );
}

/// A value in single quotes is that value: an operator or a colon in it is not the query's.
#[test]
fn a_value_in_single_quotes_is_deleted_as_written() {
    let temp = TempDir::new().unwrap();
    let store = store_with(
        &temp,
        &[
            ("not", json!({"status": "a NOT b"})),
            ("minus", json!({"status": "a -b"})),
            ("colon", json!({"status": "see sha1:x"})),
        ],
    );
    for (query, expected) in [
        ("status:'a NOT b'", "not"),
        ("status:'a -b'", "minus"),
        ("status:'see sha1:x'", "colon"),
    ] {
        assert_eq!(
            matched(&store, query),
            (vec![expected.to_string()], 0),
            "{query}"
        );
    }
}

#[test]
fn what_a_delete_cannot_run_is_refused() {
    let temp = TempDir::new().unwrap();
    let store = sample(&temp);
    for (query, says) in [
        ("expired", "names no field"),
        ("*", "every document"),
        ("status:exp*", "prefix"),
        ("status:*ired", "wildcard"),
        (r#"company:"acme corp"~2"#, "slop"),
        ("company:acme", "quoted phrase"),
        (r#"company:"Acme Corp" OR status:live"#, "must be required"),
        (r#"status:live -company:"Acme Corp""#, "must be required"),
        ("company:[a TO b]", "text field"),
        ("company: IN [acme beta]", "text field"),
        ("notes_en:running", "ghost field"),
        ("meta:x", "json field"),
        ("nosuch:x", "not a field"),
        ("id:[a TO c]", "document key"),
        ("-status:live", "nothing to match"),
        ("status:live OR NOT port:22", "every document"),
    ] {
        let text = refusal(&store, query);
        assert!(text.contains(says), "{query}: {text}");
        assert!(text.contains("nothing was deleted"), "{query}: {text}");
    }
}

#[test]
fn every_match_is_found_not_a_page() {
    let temp = TempDir::new().unwrap();
    let docs: Vec<(String, JsonValue)> = (0..5_000)
        .map(|n| {
            (
                format!("doc-{n:05}"),
                json!({"status": if n % 2 == 0 { "expired" } else { "live" }, "port": n}),
            )
        })
        .collect();
    let refs: Vec<(&str, JsonValue)> = docs
        .iter()
        .map(|(id, b)| (id.as_str(), b.clone()))
        .collect();
    let store = store_with(&temp, &refs);
    let (ids, _) = matched(&store, "status:expired");
    assert_eq!(ids.len(), 2_500);
    assert_eq!(ids.first().map(String::as_str), Some("doc-00000"));
}

/// A document deleted since the last commit is still in the searcher the matches are read
/// from — a delete by query its budget stopped leaves ids tombstoned but unpublished until a
/// commit lands — and its redb row is already gone. The request that continues the delete
/// must not find it again: it cannot be deleted a second time, and counting it would report
/// matches the continuing request will never remove.
#[test]
fn an_id_whose_row_is_already_gone_is_not_a_match() {
    let temp = TempDir::new().unwrap();
    let store = sample(&temp);

    // Applied, not committed: redb loses the row, the searcher still holds the document.
    store
        .apply_batch(
            INDEX,
            vec![WalOp::Delete {
                id: "b".to_string(),
            }],
        )
        .expect("uncommitted delete");
    assert_eq!(
        store
            .search_documents(INDEX, "status:expired", 10, None)
            .expect("search")
            .total_hits,
        2,
        "the last committed searcher must still see it, or this test proves nothing"
    );

    assert_eq!(
        matched(&store, "status:expired"),
        (vec!["a".to_string()], 0),
        "b's row is gone; finding it would double-count for the next request"
    );

    // The exact-check path drops it the same way — there is no stored body to check, so it
    // is neither kept nor counted skipped_inexact. A company value only "gone" holds makes
    // it the phrase's only index candidate.
    let temp2 = TempDir::new().unwrap();
    let store2 = store_with(
        &temp2,
        &[
            (
                "gone",
                json!({"status": "expired", "company": "Unique Corp"}),
            ),
            ("stay", json!({"status": "expired", "company": "Other Ltd"})),
        ],
    );
    store2
        .apply_batch(
            INDEX,
            vec![WalOp::Delete {
                id: "gone".to_string(),
            }],
        )
        .expect("uncommitted delete");
    assert_eq!(
        matched(&store2, r#"company:"Unique Corp""#),
        (vec![], 0),
        "a deleted row is not skipped_inexact; it is not a candidate at all"
    );
}

/// The count phase answers what the delete phase would find, on each of its paths: the index's
/// own count, the stored-value check of a `text` clause, and the presence check after a write
/// since the last commit.
#[test]
fn the_count_agrees_with_the_matches() {
    let temp = TempDir::new().unwrap();
    let store = sample(&temp);
    let agree = |store: &HybridStore, query: &str| {
        let (ids, skipped) = matched(store, query);
        assert_eq!(counted(store, query), (ids.len(), skipped), "{query}");
    };
    for query in [
        "status:expired",
        "status:expired OR status:live",
        "port:[1000 TO 9000]",
        r#"company:"Acme Corp""#,
        r#"company:"acme corp""#,
    ] {
        agree(&store, query);
    }

    store
        .apply_batch(
            INDEX,
            vec![WalOp::Delete {
                id: "b".to_string(),
            }],
        )
        .expect("uncommitted delete");
    assert_eq!(
        counted(&store, "status:expired"),
        (1, 0),
        "with a write since the commit, the count checks presence as the delete does"
    );
    agree(&store, "status:expired");
}

/// Past its cap a delete keeps no more ids, and counts the candidates it left: together they
/// are every match, and the ids kept stop within a chunk of the cap.
#[test]
fn the_matches_stop_near_the_cap_and_count_what_is_left() {
    let temp = TempDir::new().unwrap();
    let total = 20_000;
    let docs: Vec<(String, JsonValue)> = (0..total)
        .map(|n| (format!("doc-{n:05}"), json!({"status": "expired"})))
        .collect();
    let refs: Vec<(&str, JsonValue)> = docs
        .iter()
        .map(|(id, b)| (id.as_str(), b.clone()))
        .collect();
    let store = store_with(&temp, &refs);

    let cap = 5_000;
    let found = store
        .delete_query_matches(INDEX, "status:expired", cap, None)
        .expect("matches");
    assert!(found.ids.len() >= cap, "kept {}", found.ids.len());
    assert!(
        found.ids.len() < cap + 4_096 + 64,
        "kept {}",
        found.ids.len()
    );
    assert_eq!(found.ids.len() + found.unexamined, total);

    let all = store
        .delete_query_matches(INDEX, "status:expired", usize::MAX, None)
        .expect("matches");
    assert_eq!((all.ids.len(), all.unexamined), (total, 0));
}

#[test]
fn a_shard_without_the_index_has_nothing_to_delete() {
    let temp = TempDir::new().unwrap();
    let store = HybridStore::new(config(temp.path()), 1).expect("store");
    let found = store
        .delete_query_matches("absent", "status:expired", usize::MAX, None)
        .expect("no index is nothing to delete");
    assert!(found.ids.is_empty());
}

/// The matches are checked against the store only while a delete is waiting for its commit.
/// A put waiting for one removes nothing the searcher holds, so an index under ingestion is
/// found — and counted — from the index alone; a delete waiting is still in the searcher, and
/// is dropped by the check.
#[test]
fn only_an_uncommitted_delete_sends_the_matches_to_the_store() {
    let temp = TempDir::new().unwrap();
    let store = sample(&temp);
    let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();

    store
        .apply_batch(
            INDEX,
            vec![WalOp::Put {
                id: "e".to_string(),
                json_blob: Some(json!({"status": "live"})),
            }],
        )
        .expect("put");
    assert!(store.get_operations_count(INDEX) > 0);
    assert_eq!(store.get_uncommitted_deletes(INDEX), 0);
    assert_eq!(matched(&store, "status:expired"), (ids(&["a", "b"]), 0));
    assert_eq!(counted(&store, "status:expired"), (2, 0));

    store
        .apply_batch(
            INDEX,
            vec![WalOp::Delete {
                id: "b".to_string(),
            }],
        )
        .expect("delete");
    assert_eq!(store.get_uncommitted_deletes(INDEX), 1);
    assert_eq!(matched(&store, "status:expired"), (ids(&["a"]), 0));
    assert_eq!(counted(&store, "status:expired"), (1, 0));

    store.commit_index(INDEX).expect("commit");
    assert_eq!(store.get_uncommitted_deletes(INDEX), 0);
    assert_eq!(matched(&store, "status:expired"), (ids(&["a"]), 0));
    assert_eq!(counted(&store, "status:expired"), (1, 0));
}
