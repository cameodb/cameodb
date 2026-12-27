//! A node's limit on the clauses of a query (`QueryPolicy::max_query_clauses`), on every path that
//! reads one: a search, a count, a validation and a delete by query.

use std::collections::HashMap;

use storage::{
    FieldDef, HybridStore, IndexSchema, QueryPolicy, StorageConfig, TantivyFieldType, WalOp,
};
use tempfile::TempDir;

const DOCUMENTS: usize = 40;

fn field(field_type: TantivyFieldType, tokenizer: Option<&str>) -> FieldDef {
    let mut def = FieldDef::new("placeholder".to_string(), field_type);
    def.tokenizer = tokenizer.map(str::to_string);
    def
}

/// Forty documents on a node that takes `max_query_clauses` clauses in a query.
fn store(temp: &TempDir, max_query_clauses: usize) -> HybridStore {
    let config = StorageConfig {
        shard_path: temp.path().to_path_buf(),
        commit_interval_ms: 0,
        query: QueryPolicy {
            max_query_clauses,
            expand_unqualified_prefix: true,
            ..QueryPolicy::default()
        },
        ..StorageConfig::default()
    };
    let store = HybridStore::new(config, 1).unwrap();
    let fields = HashMap::from([
        ("title".into(), field(TantivyFieldType::Text, None)),
        ("body".into(), field(TantivyFieldType::Text, None)),
        ("tag".into(), field(TantivyFieldType::String, None)),
        (
            "code".into(),
            field(TantivyFieldType::Text, Some("trigram")),
        ),
        ("cells".into(), field(TantivyFieldType::Json, None)),
    ]);
    let schema = IndexSchema {
        fields,
        ..Default::default()
    };
    store.store_schema_and_cache("docs", &schema).unwrap();
    for n in 0..DOCUMENTS {
        let document = serde_json::json!({
            "title": format!("word{n}"), "body": "common", "tag": format!("t{n}"),
            "code": format!("code{n:04}"), "cells": {"unit": format!("u{n}")},
        });
        let put = WalOp::Put {
            id: format!("d{n}"),
            json_blob: Some(document),
        };
        store.apply_write("docs", put).unwrap();
    }
    store.commit_index("docs").unwrap();
    store
}

/// `count` values, each a document's own.
fn values(prefix: &str, count: usize) -> String {
    let values: Vec<String> = (0..count).map(|n| format!("{prefix}{n}")).collect();
    values.join(" ")
}

fn refusal<T: std::fmt::Debug>(answer: Result<T, storage::StoreError>) -> String {
    let refusal = answer.expect_err("a query past the limit").to_string();
    assert!(refusal.contains("max_query_clauses"), "{refusal}");
    refusal
}

#[test]
fn a_query_past_the_limit_is_refused_on_every_path_that_reads_one() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 8);
    let past = format!("title:({})", values("word", DOCUMENTS));

    for limit in [10, 0] {
        let refusal = refusal(store.search_documents("docs", &past, limit, None));
        assert!(refusal.contains("at least 40 clauses"), "{refusal}");
        assert!(refusal.contains("limit of 8"), "{refusal}");
    }
    let validation = store.validate_query("docs", &past).unwrap().unwrap();
    assert!(validation.syntax_errors[0].contains("max_query_clauses"));

    refusal(store.delete_query_count("docs", &past, None));
    refusal(store.delete_query_matches("docs", &past, 1000, None));

    let eight = format!("title:({})", values("word", 8));
    let outcome = store.search_documents("docs", &eight, 10, None).unwrap();
    assert_eq!(outcome.total_hits, 8);
}

/// A set is one walk over a field's terms, so it is the way to ask for many values — except where it
/// is built as a clause for each.
#[test]
fn a_set_is_one_clause_but_where_it_is_built_from_its_elements() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 8);
    for query in [
        format!("tag: IN [{}]", values("t", DOCUMENTS)),
        format!("title: IN [{}] AND body:common", values("word", DOCUMENTS)),
    ] {
        let outcome = store.search_documents("docs", &query, 10, None).unwrap();
        assert_eq!(outcome.total_hits, DOCUMENTS, "{query}");
        assert!(outcome.discarded.is_empty(), "{:?}", outcome.discarded);
    }
    for query in [
        format!("cells.unit: IN [{}]", values("u", DOCUMENTS)),
        format!("code: IN [{}]", values("code", DOCUMENTS)),
    ] {
        refusal(store.search_documents("docs", &query, 10, None));
    }
}

/// A bare `pre*` is written out as a range on every default field before the grammar reads it, which
/// is not the caller's to count.
#[test]
fn a_bare_prefix_is_one_clause_whatever_it_becomes() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 8);
    let prefixes = [
        "word1*", "word2*", "word3*", "t1*", "t2*", "t3*", "xa*", "xb*",
    ];
    let outcome = store
        .search_documents("docs", &prefixes.join(" "), 100, None)
        .unwrap();
    assert_eq!(outcome.total_hits, 33);
}

/// A phrase of more than 128 words is a clause for each 128 of them, and so is any value looked up as so
/// many terms.
#[test]
fn a_long_phrase_is_several_clauses() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 8);
    let phrase = |field: &str, words: usize| format!("{field}:\"{}\"", values("w", words));
    let search = |query: String| store.search_documents("docs", &query, 10, None);
    assert_eq!(search(phrase("title", 1024)).unwrap().total_hits, 0);
    refusal(search(phrase("title", 1025)));
    // One value, on a field that does not split it.
    assert!(search(phrase("tag", 5000)).is_ok());
    // A window for each character but the last two.
    assert!(search(format!("code:{}", "x".repeat(1026))).is_ok());
    refusal(search(format!("code:{}", "x".repeat(1027))));
    // In each of the default fields, which are four.
    assert!(search(format!("\"{}\"", values("w", 200))).is_ok());
    refusal(search(format!("\"{}\"", values("w", 600))));
}

/// A regex counts for the memory its automaton takes, which is one clause for nearly all of them.
#[test]
fn a_large_regex_is_several_clauses() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 8);
    let search = |query: String| store.search_documents("docs", &query, 100, None);
    let ordinary: Vec<String> = (0..8)
        .map(|n| format!("tag:/.*{n}[a-z]{{0,30}}/"))
        .collect();
    assert_eq!(search(ordinary.join(" ")).unwrap().total_hits, 32);
    let large = |n: usize| format!(r"tag:/t{n}[\p{{L}}--x]{{1,8}}/");
    assert!(search(large(0)).is_ok());
    let large: Vec<String> = (0..7).map(large).collect();
    refusal(search(large.join(" ")));
}

#[test]
fn zero_is_no_limit() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp, 0);
    let query = format!(
        "title:({}) {}",
        values("word", DOCUMENTS),
        "other ".repeat(5000)
    );
    let outcome = store.search_documents("docs", &query, 10, None).unwrap();
    assert_eq!(outcome.total_hits, DOCUMENTS);
}
