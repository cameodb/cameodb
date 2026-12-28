//! Index warmup: the background work that makes the first query fast.
//!
//! Queries go through the *reader* cache. Recovery and writes go through the *writer* cache.
//! Warmup exists to populate the former, because the first query against a cold index
//! otherwise pays for opening the index, resolving its schema, and faulting in every segment
//! structure it touches.

use serde_json::json;
use storage::{HybridStore, IndexSchema, IndexWarmupState, StorageConfig, WalOp};
use tempfile::TempDir;

fn test_config(shard_path: &std::path::Path) -> StorageConfig {
    StorageConfig {
        max_open_indexes: 0,
        shard_path: shard_path.to_path_buf(),
        indexer_memory_budget: 32 * 1024 * 1024,
        indexer_memory_min_mb: 16,
        indexer_memory_max_mb: 256,
        total_memory_limit_bytes: 4 * 1024 * 1024 * 1024,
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

fn open_store(shard_path: &std::path::Path) -> HybridStore {
    HybridStore::new(test_config(shard_path), 1).expect("Failed to open HybridStore")
}

/// Populate `index` with `count` documents and commit them.
fn seed_index(store: &HybridStore, index: &str, count: u32) {
    let schema = IndexSchema {
        version: store.dropped_at(index).expect("read") + 1,
        ..IndexSchema::default()
    };
    store
        .store_schema_and_cache(index, &schema)
        .expect("store schema");

    let ops: Vec<WalOp> = (1..=count)
        .map(|id| WalOp::Put {
            id: format!("doc-{id}"),
            json_blob: Some(json!({
                "title": format!("document {id}"),
                "body": "the quick brown fox jumps over the lazy dog",
                "n": id,
            })),
        })
        .collect();

    store.apply_batch(index, ops).expect("apply_batch");
    store.commit_index(index).expect("commit");
}

#[test]
fn warm_index_reports_segments_and_documents() {
    let temp_dir = TempDir::new().expect("temp dir");
    let index = "warm_me";

    {
        let store = open_store(temp_dir.path());
        seed_index(&store, index, 100);
        store.shutdown().expect("shutdown");
    }

    // Fresh process view: nothing cached.
    let store = open_store(temp_dir.path());
    assert!(
        !store.is_index_warm(index),
        "a freshly opened store has no warm indices"
    );

    let stats = store
        .warm_index(index)
        .expect("warm_index failed")
        .expect("index has a Tantivy directory, so it should report stats");

    assert_eq!(stats.index, index);
    assert_eq!(
        stats.num_docs, 100,
        "warmed reader should see all documents"
    );
    assert!(stats.segments > 0, "committed data must produce a segment");
    assert!(store.is_index_warm(index), "index should be marked warm");
}

/// Warmup must populate the cache the *search* path reads, which is the reader cache. The
/// previous implementation warmed writers instead, leaving every first query cold.
#[test]
fn warm_index_makes_queries_serve_from_cache() {
    let temp_dir = TempDir::new().expect("temp dir");
    let index = "query_after_warm";

    {
        let store = open_store(temp_dir.path());
        seed_index(&store, index, 50);
        store.shutdown().expect("shutdown");
    }

    let store = open_store(temp_dir.path());
    store.warm_index(index).expect("warm_index failed");

    // The query must return the same results it would have from cold, and the index must
    // still be warm afterwards (warmup is not consumed by querying).
    let total_hits = store
        .search_documents(index, "*", 0, None)
        .expect("search failed")
        .total_hits;
    assert_eq!(total_hits, 50);
    assert!(store.is_index_warm(index));
}

/// Warmup is idempotent and safe to call from several threads, because the orchestrator
/// runs it concurrently with live traffic that may warm the same index on demand.
#[test]
fn warm_index_is_idempotent_and_thread_safe() {
    let temp_dir = TempDir::new().expect("temp dir");
    let index = "contended_warm";

    {
        let store = open_store(temp_dir.path());
        seed_index(&store, index, 40);
        store.shutdown().expect("shutdown");
    }

    let store = open_store(temp_dir.path());
    let errors = std::sync::Mutex::new(Vec::new());

    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                if let Err(e) = store.warm_index(index) {
                    errors.lock().unwrap().push(e.to_string());
                }
            });
        }
    });

    let errors = errors.into_inner().unwrap();
    assert!(errors.is_empty(), "concurrent warmup failed: {errors:?}");
    assert!(store.is_index_warm(index));
    assert_eq!(
        store
            .search_documents(index, "*", 0, None)
            .expect("search")
            .total_hits,
        40
    );
}

/// An index with a schema but no data has nothing to warm. That is a normal state, not an
/// error, and it must not leave the index stuck in a non-warm state.
#[test]
fn warm_index_handles_index_without_data() {
    let temp_dir = TempDir::new().expect("temp dir");
    let index = "empty_index";

    let store = open_store(temp_dir.path());
    store
        .store_schema_and_cache(index, &IndexSchema::default())
        .expect("store schema");

    let stats = store.warm_index(index).expect("warm_index failed");
    assert!(stats.is_none(), "no Tantivy directory means no stats");
    assert!(
        store.is_index_warm(index),
        "an index with nothing to warm counts as warm"
    );
}

/// The recovery phase must hand every queryable index to the warmup phase — including ones
/// it just recovered, since recovery populates the writer cache and queries read through
/// the reader cache.
#[test]
fn recovery_plan_queues_every_index_for_warmup() {
    let temp_dir = TempDir::new().expect("temp dir");

    {
        let store = open_store(temp_dir.path());
        seed_index(&store, "committed", 20);

        // Written but never committed: this one needs recovery.
        store
            .store_schema_and_cache("uncommitted", &IndexSchema::default())
            .expect("store schema");
        store
            .apply_write(
                "uncommitted",
                WalOp::Put {
                    id: "doc-1".to_string(),
                    json_blob: Some(json!({ "title": "pending" })),
                },
            )
            .expect("apply_write");
        // Crash: no commit, no shutdown.
    }

    let store = open_store(temp_dir.path());
    let plan = store.recover_indices().expect("recover_indices failed");

    assert_eq!(
        plan.recovered,
        vec!["uncommitted".to_string()],
        "only the index with an uncommitted WAL tail needs recovery"
    );
    assert!(plan.failed.is_empty());

    let mut pending = plan.pending_warmup.clone();
    pending.sort();
    assert_eq!(
        pending,
        vec!["committed".to_string(), "uncommitted".to_string()],
        "both indices need their readers warmed, recovered or not"
    );

    let warmed = store.warm_indices(&plan.pending_warmup);
    assert_eq!(warmed, 2, "both indices should warm successfully");

    let states = store.warmup_states();
    assert_eq!(states.get("committed"), Some(&IndexWarmupState::Warm));
    assert_eq!(states.get("uncommitted"), Some(&IndexWarmupState::Warm));
}

/// Warmup is ordered smallest-first so the greatest number of indices become warm soonest.
#[test]
fn warmup_plan_is_ordered_smallest_first() {
    let temp_dir = TempDir::new().expect("temp dir");

    {
        let store = open_store(temp_dir.path());
        seed_index(&store, "small", 10);
        seed_index(&store, "large", 400);
        store.shutdown().expect("shutdown");
    }

    let store = open_store(temp_dir.path());
    let plan = store.recover_indices().expect("recover_indices failed");

    assert_eq!(
        plan.pending_warmup,
        vec!["small".to_string(), "large".to_string()],
        "smaller indices should be warmed before larger ones"
    );
}

/// A commit publishes a new segment, which the next warm-up must open — a warm that skipped it
/// would leave a write-active index permanently cold — while the segments warmed before are left
/// alone. Opened again after every commit, an index of terabytes read from its disk without end
/// (AA64). In the server this re-warm is driven by the shard's warmup thread,
/// which the writer thread notifies after each commit.
#[test]
fn a_commit_warms_the_segments_it_added_and_no_others() {
    let temp_dir = TempDir::new().expect("temp dir");
    let index = "growing";

    let store = open_store(temp_dir.path());
    seed_index(&store, index, 20);

    let first = store.warm_index(index).expect("warm_index").expect("stats");
    assert!(first.segments_warmed > 0, "first warm must do work");

    // Without a commit there is nothing new to warm.
    let repeat = store.warm_index(index).expect("warm_index").expect("stats");
    assert_eq!(
        repeat.segments_warmed, 0,
        "unchanged segments must not be re-warmed"
    );

    assert_eq!(
        store
            .search_documents(index, "*", 0, None)
            .expect("search")
            .total_hits,
        20
    );

    // A second batch creates a new segment on commit.
    let ops: Vec<WalOp> = (21..=40)
        .map(|id| WalOp::Put {
            id: format!("doc-{id}"),
            json_blob: Some(json!({ "title": format!("document {id}") })),
        })
        .collect();
    store.apply_batch(index, ops).expect("apply_batch");
    store.commit_index(index).expect("commit");

    // Data is visible regardless of warmup — warmup is latency, not correctness.
    assert_eq!(
        store
            .search_documents(index, "*", 0, None)
            .expect("search")
            .total_hits,
        40,
        "documents from the new segment must be visible"
    );

    let after_commit = store.warm_index(index).expect("warm_index").expect("stats");
    assert_ne!(after_commit.generation, first.generation);
    assert_eq!(
        after_commit.segments_warmed,
        after_commit.segments - first.segments,
        "the commit's own segment must be warmed, and only that one"
    );
    assert!(after_commit.segments_warmed > 0);
    assert_eq!(after_commit.num_docs, 40);
    assert!(store.is_index_warm(index));

    // A delete alone reloads the searcher, and leaves every segment with the dictionaries it had.
    store
        .apply_batch(
            index,
            vec![WalOp::Delete {
                id: "doc-1".to_string(),
            }],
        )
        .expect("delete");
    store.commit_index(index).expect("commit");
    let after_delete = store.warm_index(index).expect("warm_index").expect("stats");
    assert_ne!(after_delete.generation, after_commit.generation);
    assert_eq!(after_delete.num_docs, 39);
    assert_eq!(
        after_delete.segments_warmed, 0,
        "a delete adds no segment, so there is nothing to warm"
    );
}

/// Deleting an index drops its Tantivy directory and its reader, so the name's next reader
/// numbers its generations from zero again. The recreated index has segments of its own, and must
/// be warmed whatever its predecessor left behind.
#[test]
fn an_index_recreated_after_deletion_is_warmed_again() {
    for delete_schema in [false, true] {
        let temp_dir = TempDir::new().expect("temp dir");
        let index = "recycled";

        let store = open_store(temp_dir.path());
        seed_index(&store, index, 20);

        let first = store.warm_index(index).expect("warm_index").expect("stats");
        assert!(first.segments_warmed > 0, "first warm must do work");

        if delete_schema {
            store.drop_index(index, 0).expect("drop");
        } else {
            store.clear_index(index).expect("clear");
        }

        seed_index(&store, index, 20);

        let second = store.warm_index(index).expect("warm_index").expect("stats");
        assert_eq!(
            second.num_docs, 20,
            "the recreated index holds its documents"
        );
        assert!(
            second.segments_warmed > 0,
            "delete_schema={delete_schema}: the recreated index must be warmed, \
             not skipped against what its predecessor warmed"
        );
    }
}

/// An index that no longer exists is not warm. Warmup state is keyed by name, so leaving the
/// entry behind reports the name as warm with no directory and no data underneath it.
#[test]
fn deleting_an_index_takes_its_warmup_state_with_it() {
    for delete_schema in [false, true] {
        let temp_dir = TempDir::new().expect("temp dir");
        let index = "discarded";

        let store = open_store(temp_dir.path());
        seed_index(&store, index, 10);
        store.warm_index(index).expect("warm_index");
        assert!(store.is_index_warm(index));

        if delete_schema {
            store.drop_index(index, 0).expect("drop");
        } else {
            store.clear_index(index).expect("clear");
        }

        assert!(
            !store.is_index_warm(index),
            "delete_schema={delete_schema}: a deleted index must not report warm"
        );
        assert_eq!(
            store.warmup_states().get(index),
            None,
            "delete_schema={delete_schema}: a deleted index must leave no warmup state"
        );
    }
}
