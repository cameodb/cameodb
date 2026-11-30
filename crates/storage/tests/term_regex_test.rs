//! Term regexes through the store (ROADMAP Y5): `field:/pattern/` over a field's terms — whole
//! values on a `string` field, identifiers on `code_ident`, one lowercased term elsewhere —
//! anchored at both ends, capped, and kept apart from a path-shaped value.

use serde_json::json;
use storage::{HybridStore, IndexSchema, StorageConfig, WalOp};
use tempfile::TempDir;

const INDEX: &str = "regex";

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

fn store(temp: &TempDir) -> HybridStore {
    let body = json!({"fields": {
        "path": {"type": "string"},
        "ident": {"type": "text", "tokenizer": "code_ident"},
        "title": {"type": "text", "tokenizer": "en_stem"},
        "text_sub": {"type": "text", "tokenizer": "trigram", "ghost": {"source": "ident"}},
    }});
    let mut schema: IndexSchema = serde_json::from_value(body).expect("declaration");
    schema.normalize_after_deserialization();
    schema.validate_ghosts().expect("valid ghosts");
    let store = HybridStore::new(config(temp.path()), 1).expect("store");
    store.store_schema_and_cache(INDEX, &schema).unwrap();
    for (id, path, ident, title) in [
        (
            "a",
            "crates/server/tests/auth.rs",
            "key_reload",
            "Running horses",
        ),
        (
            "b",
            "crates/storage/tests/trigram.rs",
            "reload_keys",
            "The run of a horse",
        ),
        ("c", "crates/server/src/main.rs", "KeyReloader", "Loading"),
        ("d", "/electronics/phones", "load", "load"),
    ] {
        store
            .apply_write(
                INDEX,
                WalOp::Put {
                    id: id.to_string(),
                    json_blob: Some(json!({"path": path, "ident": ident, "title": title})),
                },
            )
            .expect("write");
    }
    store.commit_index(INDEX).unwrap();
    store
}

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
fn a_regex_on_a_string_field_matches_whole_values() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    assert_eq!(
        ids(found(&store, r"path:/crates\/[a-z]+\/tests\/.*/")),
        ["a", "b"]
    );
    // Anchored at both ends: a piece of a value is not a match.
    assert!(ids(found(&store, "path:/server/")).is_empty());
    assert_eq!(ids(found(&store, "path:/.*server.*/")), ["a", "c"]);
    // Within a group, beside other clauses, and negated.
    assert_eq!(
        ids(found(&store, r"(path:/.*\.rs/) AND NOT path:/.*main.*/")),
        ["a", "b"]
    );
}

#[test]
fn a_regex_on_code_ident_matches_one_identifier() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    // `code_ident` keeps an identifier whole and lowercased: `KeyReloader` is `keyreloader`.
    assert_eq!(
        ids(found(&store, "ident:/.*reload(er)?.*/")),
        ["a", "b", "c"]
    );
    assert_eq!(ids(found(&store, "ident:/key_.*/")), ["a"]);
    assert_eq!(ids(found(&store, "ident:/.*_reload/")), ["a"]);
    // Anchored: the part `reload` is not a term here.
    assert!(ids(found(&store, "ident:/reload/")).is_empty());
}

#[test]
fn a_regex_on_a_stemmed_field_matches_a_stem() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    // `Running` and `run` are the term `run`; `horses` and `horse` are `hors`.
    assert_eq!(ids(found(&store, "title:/run/")), ["a", "b"]);
    assert_eq!(ids(found(&store, "title:/hors.*/")), ["a", "b"]);
    // The pattern is read against lowercased terms.
    assert!(ids(found(&store, "title:/Run/")).is_empty());
}

#[test]
fn a_path_shaped_value_is_not_a_regex() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    let (hits, notes) = found(&store, "path:/electronics/phones");
    assert!(hits.is_empty());
    assert!(notes.iter().any(|n| n.contains("not a regex")), "{notes:?}");
    // Dropped alone it must not leak a stray term, and beside another clause it narrows nothing.
    let (hits, notes) = found(&store, "ident:load AND path:/electronics/phones");
    assert_eq!(hits, ["d"]);
    assert!(notes.iter().any(|n| n.contains("not a regex")), "{notes:?}");
    // Quoted, it is a value.
    assert_eq!(ids(found(&store, r#"path:"/electronics/phones""#)), ["d"]);
    // The pattern with an escaped slash is a regex.
    assert_eq!(ids(found(&store, r"path:/\/electronics\/.*/")), ["d"]);
}

#[test]
fn a_regex_naming_no_field_or_a_trigram_field_is_dropped_and_noted() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    let (hits, notes) = found(&store, "ident:load AND /rel.*/");
    assert_eq!(hits, ["d"]);
    assert!(
        notes.iter().any(|n| n.contains("names no field")),
        "{notes:?}"
    );
    let (_, notes) = found(&store, "text_sub:/rel/");
    assert!(notes.iter().any(|n| n.contains("trigram")), "{notes:?}");
}

#[test]
fn a_pattern_past_the_cap_is_refused() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    let long = format!("path:/{}/", "a".repeat(1025));
    let err = store.search_documents(INDEX, &long, 10, None).unwrap_err();
    assert!(err.to_string().contains("limit"), "{err}");
    // An automaton too large to build.
    let wide = "path:/(\\w{1,100}){1,100}\\w{1,100}/".to_string();
    let err = store.search_documents(INDEX, &wide, 10, None).unwrap_err();
    assert!(err.to_string().contains("too large"), "{err}");
    // A pattern that does not parse is dropped and reported, as any clause is.
    let (_, notes) = found(&store, "path:/[a-/ OR path:/.*main.*/");
    assert!(notes.iter().any(|n| n.contains("regex")), "{notes:?}");
}

#[test]
fn a_word_class_matches_non_ascii_terms_without_a_slow_build() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp);
    for (id, path) in [("e", "žličnjak"), ("f", "日本語"), ("g", "a–b")] {
        store
            .apply_write(
                INDEX,
                WalOp::Put {
                    id: id.to_string(),
                    json_blob: Some(json!({"path": path})),
                },
            )
            .expect("write");
    }
    store.commit_index(INDEX).unwrap();
    let started = std::time::Instant::now();
    // `\w` keeps its Unicode meaning: Croatian and CJK values are words — and, a superset, so is
    // a value holding a non-ASCII symbol.
    assert_eq!(ids(found(&store, r"path:/\w+/")), ["e", "f", "g"]);
    assert_eq!(ids(found(&store, r"path:/žli\w{2,8}/")), ["e"]);
    // Built as written, this pattern was refused as too large; widened, it runs.
    assert_eq!(ids(found(&store, r"path:/a\w{2,8}/")), ["g"]);
    // A superset: a non-ASCII symbol counts as a word character.
    assert_eq!(ids(found(&store, r"path:/a\wb/")), ["g"]);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    // Negated, the class stays exact, and builds as slowly as it did.
    assert_eq!(ids(found(&store, r"path:/a[^\w]b/")), ["g"]);
}
