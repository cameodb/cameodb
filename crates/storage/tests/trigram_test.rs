//! `trigram` and `default_fold` through the store (ROADMAP Y2): a substring found as the phrase of
//! its trigrams on a ghost of the stored text, the clauses a substring column cannot answer
//! dropped and noted, and words matched with or without their diacritics.
//!
//! The index is source code stored once in `text`, with `text_sub`, its trigram ghost, and `name`,
//! a `default_fold` field of names.

use serde_json::json;
use storage::{HybridStore, IndexSchema, StorageConfig, WalOp};
use tempfile::TempDir;

const INDEX: &str = "code";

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

/// The index, with `default_fields` as given.
fn store(temp: &TempDir, default_fields: Option<&[&str]>) -> HybridStore {
    let mut body = json!({"fields": {
        "text": {"type": "text"},
        "name": {"type": "text", "tokenizer": "default_fold"},
        "text_sub": {"type": "text", "tokenizer": "trigram", "ghost": {"source": "text"}},
    }});
    if let Some(fields) = default_fields {
        body["default_fields"] = json!(fields);
    }
    let mut schema: IndexSchema = serde_json::from_value(body).expect("declaration");
    schema.normalize_after_deserialization();
    schema.validate_ghosts().expect("valid ghosts");

    let store = HybridStore::new(config(temp.path()), 1).expect("store");
    store.store_schema_and_cache(INDEX, &schema).unwrap();
    for (id, body) in [
        (
            "reloader",
            json!({"text": "let r = KeyReloader::new();", "name": "Županija Istarska"}),
        ),
        (
            "spawn",
            json!({"text": "pub fn spawn(keys: Arc<Keys>)", "name": "Grad Pula"}),
        ),
        (
            "apart",
            json!({"text": "rel ... oad elo loa", "name": "Općina Fažana"}),
        ),
        (
            "spawner",
            json!({"text": "fn spawner() {}", "name": "Crikvenica"}),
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
    store.commit_index(INDEX).unwrap();
    store
}

/// The ids a query finds, sorted, and what it reported dropped.
fn found(store: &HybridStore, query: &str) -> (Vec<String>, Vec<String>) {
    let outcome = store
        .search_documents(INDEX, query, 100, None)
        .unwrap_or_else(|err| panic!("{query:?}: {err}"));
    let mut ids: Vec<String> = outcome
        .hits
        .iter()
        .map(|(_, hit)| hit["id"].as_str().expect("id").to_string())
        .collect();
    ids.sort();
    (ids, outcome.discarded)
}

fn ids(found: (Vec<String>, Vec<String>)) -> Vec<String> {
    assert!(
        found.1.is_empty(),
        "nothing should be dropped: {:?}",
        found.1
    );
    found.0
}

#[test]
fn a_substring_is_found_where_its_characters_stand_together() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, None);

    assert_eq!(ids(found(&store, "text_sub:RELOAD")), ["reloader"]);
    assert_eq!(ids(found(&store, "text_sub:eyrel")), ["reloader"]);
    assert_eq!(ids(found(&store, r#"text_sub:"fn spawn(""#)), ["spawn"]);
    assert_eq!(
        ids(found(&store, r#"text_sub:"fn spawn""#)),
        ["spawn", "spawner"]
    );
    // A set is each value as a substring, ORed.
    assert_eq!(
        ids(found(&store, "text_sub:IN [reload \"arc<\"]")),
        ["reloader", "spawn"]
    );
    // The stored text is returned whole; the ghost adds no field to a hit.
    let outcome = store
        .search_documents(INDEX, "text_sub:reload", 10, None)
        .unwrap();
    let hit = &outcome.hits[0].1;
    assert_eq!(hit["text"], "let r = KeyReloader::new();");
    assert!(hit.get("text_sub").is_none(), "{hit}");
}

#[test]
fn what_a_substring_column_cannot_answer_is_dropped_and_said() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, None);

    // Too short for a trigram: dropped, and the rest of the query still runs.
    let (hits, dropped) = found(&store, "text_sub:ab OR text_sub:spawn");
    assert_eq!(hits, ["spawn", "spawner"]);
    assert!(
        dropped
            .iter()
            .any(|note| note.contains("`text_sub:ab` is shorter than three characters")),
        "{dropped:?}"
    );
    // A short value in a set goes, the rest of the set stays.
    let (hits, dropped) = found(&store, "text_sub:IN [ab reload]");
    assert_eq!(hits, ["reloader"]);
    assert_eq!(dropped.len(), 1, "{dropped:?}");

    for (query, says) in [
        (
            "text_sub:rel*",
            "the wildcard in `text_sub:rel*` was dropped",
        ),
        ("text_sub:[a TO c]", "the range on `text_sub` was dropped"),
    ] {
        let (hits, dropped) = found(&store, query);
        assert!(hits.is_empty(), "{query}: {hits:?}");
        assert!(
            dropped.iter().any(|note| note.contains(says)),
            "{query}: {dropped:?}"
        );
    }
}

/// A bare term does not reach a trigram field unless `default_fields` names it, so a word stays a
/// word: `eloa` is no word of any document, only a substring of one.
#[test]
fn a_trigram_field_is_searched_by_default_only_when_declared() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, None);
    assert!(ids(found(&store, "eloa")).is_empty());
    assert_eq!(ids(found(&store, "text_sub:eloa")), ["reloader"]);

    let temp = TempDir::new().unwrap();
    let store = self::store(&temp, Some(&["text", "text_sub"]));
    assert_eq!(ids(found(&store, "eloa")), ["reloader"]);
}

#[test]
fn default_fold_matches_a_word_with_or_without_its_diacritics() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, None);
    for query in [
        "name:zupanija",
        "name:ŽUPANIJA",
        "name:fazana",
        "name:Fažana",
    ] {
        assert!(
            !ids(found(&store, query)).is_empty(),
            "{query} finds its document"
        );
    }
    assert_eq!(ids(found(&store, r#"name:"opcina fazana""#)), ["apart"]);
    // Per word, not the whole value as `raw_fold` keeps it.
    assert_eq!(ids(found(&store, "name:istarska")), ["reloader"]);
}
