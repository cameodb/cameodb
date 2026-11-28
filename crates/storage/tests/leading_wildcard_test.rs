//! Leading wildcards answered from ghosts (ROADMAP Y4): `field:*suffix` as a prefix of a `reverse`
//! ghost, `field:*infix*` as a phrase of a `trigram` ghost.
//!
//! `name` has both ghosts, `title` a reverse ghost that reads words, `path` is stored only and
//! searched through its reverse ghost, and `plain` has none.

use serde_json::{Value as JsonValue, json};
use storage::{
    HybridStore, IndexSchema, QueryPolicy, SearchOptions, SearchOutcome, StorageConfig, StoreError,
    WalOp,
};
use tempfile::TempDir;

const INDEX: &str = "code";

fn config(path: &std::path::Path, query: QueryPolicy) -> StorageConfig {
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
        query,
    }
}

fn declared(body: JsonValue) -> IndexSchema {
    let mut schema: IndexSchema = serde_json::from_value(body).expect("schema");
    schema.normalize_after_deserialization();
    schema.validate_ghosts().expect("valid ghosts");
    schema
}

fn schema() -> IndexSchema {
    declared(json!({"fields": {
        "name": {"type": "string"},
        "name_rev": {"type": "text", "tokenizer": "raw_fold",
                     "ghost": {"source": "name", "fn": "reverse"}},
        "name_sub": {"type": "text", "tokenizer": "trigram", "ghost": {"source": "name"}},
        "title": {"type": "text"},
        "title_rev": {"type": "text", "tokenizer": "default_fold",
                      "ghost": {"source": "title", "fn": "reverse"}},
        "path": {"type": "string", "indexed": false},
        "path_rev": {"type": "text", "tokenizer": "raw", "ghost": {"source": "path", "fn": "reverse"}},
        "plain": {"type": "string"},
    }}))
}

fn store_with(temp: &TempDir, schema: &IndexSchema, policy: QueryPolicy) -> HybridStore {
    let store = HybridStore::new(config(temp.path(), policy), 1).expect("store");
    store.store_schema_and_cache(INDEX, schema).unwrap();
    for (id, body) in [
        (
            "a",
            json!({"name": ["KeyReloader", "ShardWriter"], "title": "Reload the shard writer",
                   "path": "crates/storage/src/lib.rs", "plain": "x1"}),
        ),
        (
            "b",
            json!({"name": "Reloader", "title": "Overview of loading", "path": "README.md",
                   "plain": "x2"}),
        ),
        (
            "c",
            json!({"name": "TarWriter", "title": "Writers and readers", "path": "src/main.rs",
                   "plain": "x3"}),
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

fn store(temp: &TempDir) -> HybridStore {
    store_with(temp, &schema(), QueryPolicy::default())
}

fn outcome(store: &HybridStore, query: &str) -> SearchOutcome {
    store
        .search_documents(INDEX, query, 100, None)
        .unwrap_or_else(|err| panic!("{query:?}: {err}"))
}

fn ids(outcome: &SearchOutcome) -> Vec<String> {
    let mut ids: Vec<String> = outcome
        .hits
        .iter()
        .map(|(_, hit)| hit["id"].as_str().expect("id").to_string())
        .collect();
    ids.sort();
    ids
}

/// The ids a query finds, with nothing of it dropped.
fn found(store: &HybridStore, query: &str) -> Vec<String> {
    let outcome = outcome(store, query);
    assert!(
        outcome.discarded.is_empty(),
        "{query}: {:?}",
        outcome.discarded
    );
    ids(&outcome)
}

/// What validation says the engine runs for `query`.
fn normalized(store: &HybridStore, query: &str) -> String {
    store
        .validate_query(INDEX, query)
        .unwrap()
        .expect("a built index")
        .normalized_query
}

#[test]
fn a_suffix_is_a_prefix_of_the_reverse_ghost() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);

    assert_eq!(found(&store, "name:*Reloader"), ["a", "b"]);
    assert_eq!(found(&store, "name:*Writer"), ["a", "c"]);
    // `raw_fold` folds the reversed suffix as it folded the values.
    assert_eq!(found(&store, "name:*RELOADER"), ["a", "b"]);
    assert_eq!(
        normalized(&store, "name:*Reloader"),
        "name_rev:[redaoler TO redaoles}"
    );
    // A boost, a sign and the rest of the query are kept where they were.
    assert_eq!(
        normalized(&store, "+name:*Reloader^2 AND plain:x1"),
        "+name_rev:[redaoler TO redaoles}^2 AND plain:x1"
    );
    assert_eq!(found(&store, "name:*Reloader AND plain:x1"), ["a"]);
    // Written on the ghost itself, it means the same.
    assert_eq!(found(&store, "name_rev:*Writer"), ["a", "c"]);
}

#[test]
fn a_suffix_on_a_ghost_that_reads_words_is_the_end_of_a_word() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    assert_eq!(found(&store, "title:*writer"), ["a"]);
    assert_eq!(found(&store, "title:*ers"), ["c"]);
    assert_eq!(found(&store, "title:*ing"), ["b"]);
    // Two words under the ghost's tokenizer are not one suffix.
    let two = outcome(&store, "title:*shard.writer OR plain:x2");
    assert_eq!(ids(&two), ["b"]);
    assert!(
        two.discarded
            .iter()
            .any(|note| note.contains("title:*shard.writer") && note.contains("one term")),
        "{:?}",
        two.discarded
    );
}

#[test]
fn an_infix_is_a_phrase_of_the_trigram_ghost() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    assert_eq!(found(&store, "name:*load*"), ["a", "b"]);
    assert_eq!(found(&store, "name:*rWri*"), ["c"]);
    assert_eq!(normalized(&store, "name:*load*"), r#"name_sub:"load""#);
    assert_eq!(found(&store, "name_sub:*load*"), ["a", "b"]);
    // A source with both ghosts answers each shape from its own.
    assert_eq!(found(&store, "name:*Writer AND name:*Shard*"), ["a"]);

    let short = outcome(&store, "name:*lo* OR plain:x3");
    assert_eq!(ids(&short), ["c"]);
    assert!(
        short
            .discarded
            .iter()
            .any(|note| note.contains("name:*lo*") && note.contains("windows of three")),
        "{:?}",
        short.discarded
    );
}

/// A source that is not indexed is answered by its ghost, and not reported as unsearchable.
#[test]
fn a_source_that_is_not_indexed_is_answered_by_its_ghost() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    assert_eq!(found(&store, "path:*.rs"), ["a", "c"]);
    assert_eq!(found(&store, "path:*/main.rs"), ["c"]);
    // `raw` keeps case, as the source does.
    assert_eq!(found(&store, "path:*.md"), ["b"]);
    assert!(found(&store, "path:*.MD").is_empty());
}

#[test]
fn with_no_ghost_the_clause_is_dropped_and_the_note_names_the_ghost_to_declare() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);

    let suffix = outcome(&store, "plain:*1 OR name:*Reloader");
    assert_eq!(ids(&suffix), ["a", "b"], "the rest of the query runs");
    assert_eq!(suffix.discarded.len(), 1, "{:?}", suffix.discarded);
    let note = &suffix.discarded[0];
    assert!(
        note.contains("'plain:*1' was dropped")
            && note.contains(r#""plain_rev": {"type": "text", "tokenizer": "raw_fold""#)
            && note.contains(r#""fn": "reverse""#),
        "{note}"
    );

    let infix = outcome(&store, "title:*load*");
    assert!(infix.hits.is_empty() && infix.emptied, "{infix:?}");
    assert!(
        infix
            .discarded
            .iter()
            .any(|note| note.contains("'title:*load*' was dropped")
                && note.contains(r#""title_sub": {"type": "text", "tokenizer": "trigram""#)),
        "{:?}",
        infix.discarded
    );
    // Once, not again as an ignored `*`.
    assert_eq!(infix.discarded.len(), 1, "{:?}", infix.discarded);
}

/// A ghost declared on a populated index has no column until the index is rebuilt; the note
/// says so rather than asking for a ghost that is there.
#[test]
fn a_ghost_with_no_column_yet_is_named() {
    let temp = TempDir::new().unwrap();
    let mut before = schema();
    before.fields.remove("title_rev");
    let store = store_with(&temp, &before, QueryPolicy::default());
    store.store_schema_and_cache(INDEX, &schema()).unwrap();

    let pending = outcome(&store, "title:*ing OR plain:x1");
    assert_eq!(ids(&pending), ["a"]);
    assert!(
        pending
            .discarded
            .iter()
            .any(|note| note.contains("'title_rev' has no column")),
        "{:?}",
        pending.discarded
    );
}

#[test]
fn the_node_minimum_applies_to_a_suffix() {
    let temp = TempDir::new().unwrap();
    let policy = QueryPolicy {
        min_prefix_length: 3,
        ..Default::default()
    };
    let store = store_with(&temp, &schema(), policy);
    assert_eq!(found(&store, "name:*ter"), ["a", "c"]);
    let short = outcome(&store, "name:*er OR plain:x2");
    assert_eq!(ids(&short), ["b"]);
    assert!(
        short
            .discarded
            .iter()
            .any(|note| note.contains("'name:*er' was dropped") && note.contains("at least 3")),
        "{:?}",
        short.discarded
    );
}

/// A delete matches whole values, so a leading wildcard refuses it as a prefix does.
#[test]
fn a_delete_does_not_expand_a_leading_wildcard() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for query in ["name:*Reloader", "name:*Reloader*", "plain:*1"] {
        match store.delete_query_matches(INDEX, query, usize::MAX, None) {
            Ok(found) => panic!("{query}: accepted, matching {:?}", found.ids),
            Err(err @ StoreError::QueryParser(_)) => {
                let text = err.to_string();
                assert!(text.contains("whole values only"), "{query}: {text}");
            }
            Err(other) => panic!("{query}: refused the wrong way: {other}"),
        }
    }
}

/// A cut array leads with the elements the rewritten clause matched.
#[test]
fn a_cut_array_leads_with_the_elements_a_suffix_matched() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    let query = "name:*Writer";
    let opts = SearchOptions {
        array_limit: Some(1),
        match_query: Some(query),
        ..Default::default()
    };
    let outcome = store
        .search_documents_with(INDEX, query, 10, None, &opts)
        .expect("search");
    let a = outcome
        .hits
        .iter()
        .map(|(_, hit)| hit)
        .find(|hit| hit["id"] == "a")
        .expect("a");
    assert_eq!(a["name"], json!(["ShardWriter"]), "{a}");
    assert_eq!(a["_matched_elements"]["name"], json!([1]), "{a}");
}
