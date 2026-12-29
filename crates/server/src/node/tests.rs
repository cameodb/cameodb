use crate::cluster_coordinator::{RingGap, Topology};
use crate::remote_peer_pool::RemotePeerPool;
use anyhow::Result;
use arc_swap::ArcSwap;
use cluster::{ConsistentRing, NodeIdentity};
use serde_json::Value as JsonValue;
use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering as AtomicOrdering},
};
use std::time::{Duration, Instant};
use storage::{FieldDef, HybridStore, IndexSchema, StorageConfig, StoreError, TantivyFieldType};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::router::Coverage;
use super::routing::routing_key_without_schema;
use super::*;
use serde_json::json;

/// A panic inside a read must cost one request, not the node.
///
/// The whole point of `panic = "unwind"` in the release profile is that a panic raised deep
/// in tantivy or redb — on a query or document shape a validator missed — unwinds into the
/// read task's `JoinHandle` instead of aborting the process. `dispatch_read_pool` is the
/// boundary that catches it, and this pins both halves of what that buys: the panicking read
/// comes back as an error, and the same pool that ran it serves the next read.
///
/// `cargo test` always unwinds, so this exercises the code-level isolation rather than the
/// release profile flag; a release-profile smoke test against the built binary is the
/// separate half of proving finding 01.
#[test]
fn a_panicking_read_is_an_error_and_the_read_pool_keeps_serving() {
    // The pool a shard builds: one worker thread, a bounded blocking pool.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .expect("read runtime");
    let handle = runtime.handle().clone();

    let health = Arc::new(ReadPoolHealth::new(2));

    runtime.block_on(async {
        // The dedicated-pool path a real search takes, tracked so the in-flight bracket is
        // exercised across the panic too.
        let panicked: Result<(), OrchestratorError> =
            dispatch_read_pool(Some(&handle), Some(Arc::clone(&health)), None, || {
                panic!("tantivy panicked on a document")
            })
            .await;
        assert!(
            panicked.is_err(),
            "a panic in a read must surface as an error, not take the process down"
        );
        let after: u32 = dispatch_read_pool(Some(&handle), Some(Arc::clone(&health)), None, || 7)
            .await
            .expect("the dedicated read pool serves the next read after a panic");
        assert_eq!(after, 7);
        // The guard drops on both the panicking and the clean read, so nothing stays counted.
        assert_eq!(
            health.gauge().0,
            0,
            "a read that panicked still left the in-flight count"
        );

        // And the fallback path, for a shard with no dedicated pool.
        let panicked: Result<(), OrchestratorError> =
            dispatch_read_pool(None, None, None, || panic!("redb panicked")).await;
        assert!(panicked.is_err(), "the fallback pool isolates a panic too");
        let after: u32 = dispatch_read_pool(None, None, None, || 9)
            .await
            .expect("the fallback pool serves the next read after a panic");
        assert_eq!(after, 9);
    });
}

/// The F7 fix: a read that has outlived its request is refused at dequeue, not run.
///
/// The pool is one thread wide and the first read holds it, so the second is still queued
/// when its budget expires — which is exactly the shape of the measured failure, where a
/// backlog of searches was worked through for clients that had all timed out. The closure
/// must not run: proving that is the entire point, since the wasted work is uncancellable
/// once it starts.
#[test]
fn a_read_that_outlived_its_request_is_refused_instead_of_run() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("read runtime");
    let handle = runtime.handle().clone();
    let health = Arc::new(ReadPoolHealth::new(1));
    let ran = Arc::new(AtomicBool::new(false));

    runtime.block_on(async {
        let budget = Duration::from_millis(50);

        // Occupy the only pool thread for longer than the second read's budget.
        let blocker = {
            let handle = handle.clone();
            let health = Arc::clone(&health);
            tokio::spawn(async move {
                dispatch_read_pool(Some(&handle), Some(health), None, || {
                    std::thread::sleep(Duration::from_millis(250));
                })
                .await
            })
        };
        // Let the blocker reach the pool thread before the queued read is offered.
        tokio::time::sleep(Duration::from_millis(20)).await;

        let ran_flag = Arc::clone(&ran);
        let queued: Result<(), OrchestratorError> = dispatch_read_pool(
            Some(&handle),
            Some(Arc::clone(&health)),
            Some(budget),
            move || {
                ran_flag.store(true, AtomicOrdering::SeqCst);
            },
        )
        .await;

        match queued {
            Err(OrchestratorError::ReadDeadlineExpired {
                waited_ms,
                budget_ms,
            }) => {
                assert_eq!(budget_ms, 50);
                assert!(
                    waited_ms >= 50,
                    "a refused read reports what it actually waited, got {waited_ms}ms"
                );
            }
            other => panic!("expected the queued read to be refused, got {other:?}"),
        }
        assert!(
            !ran.load(AtomicOrdering::SeqCst),
            "the closure ran anyway — the work this fix exists to avoid is still being done"
        );
        assert_eq!(
            health.abandoned(),
            1,
            "a refused read must be counted, or the shed is invisible"
        );

        blocker.await.expect("blocker joined").expect("blocker ran");
        assert_eq!(
            health.gauge().0,
            0,
            "a refused read must never have been counted as in flight"
        );
    });
}

/// The other half: the check costs a comparison and changes nothing when the node keeps up.
/// A budget is not a deadline on the work itself — a read that starts in time runs to
/// completion however long it takes.
#[test]
fn a_read_within_its_budget_runs_normally_however_slow() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .expect("read runtime");
    let handle = runtime.handle().clone();
    let health = Arc::new(ReadPoolHealth::new(2));

    runtime.block_on(async {
        // Dequeued immediately, so the budget is never in play.
        let served: u32 = dispatch_read_pool(
            Some(&handle),
            Some(Arc::clone(&health)),
            Some(Duration::from_millis(50)),
            || 42,
        )
        .await
        .expect("an unqueued read is served");
        assert_eq!(served, 42);

        // And once running, it is not interrupted by its own budget.
        let slow: u32 = dispatch_read_pool(
            Some(&handle),
            Some(Arc::clone(&health)),
            Some(Duration::from_millis(10)),
            || {
                std::thread::sleep(Duration::from_millis(60));
                7
            },
        )
        .await
        .expect("a read that started in time runs to completion");
        assert_eq!(slow, 7);

        assert_eq!(
            health.abandoned(),
            0,
            "nothing was shed on a pool that kept up"
        );
    });
}

/// `None` is the escape hatch, and it must mean what it says: a shard with no configured
/// timeout runs every queued read however long it waited.
#[test]
fn no_budget_runs_a_stale_read() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("read runtime");
    let handle = runtime.handle().clone();
    let health = Arc::new(ReadPoolHealth::new(1));

    runtime.block_on(async {
        let blocker = {
            let handle = handle.clone();
            let health = Arc::clone(&health);
            tokio::spawn(async move {
                dispatch_read_pool(Some(&handle), Some(health), None, || {
                    std::thread::sleep(Duration::from_millis(120));
                })
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;

        let queued: u32 = dispatch_read_pool(Some(&handle), Some(Arc::clone(&health)), None, || 5)
            .await
            .expect("no budget means no refusal");
        assert_eq!(queued, 5);
        assert_eq!(health.abandoned(), 0);
        blocker.await.expect("blocker joined").expect("blocker ran");
    });
}

/// A shed read is a `503`, the same answer the admission guard already gives, so a client
/// under overload sees one behaviour rather than two.
#[test]
fn a_shed_read_is_unavailable_not_a_fault() {
    let err = OrchestratorError::ReadDeadlineExpired {
        waited_ms: 3_000,
        budget_ms: 1_000,
    };
    assert_eq!(err.verdict(), RemoteVerdict::Unavailable);
}

/// A saturated read pool is load, not a fault; a saturated pool that has stopped making
/// progress is a wedge and turns the node red. Driven against a supplied clock (`is_wedged_at`)
/// so the stall lands without a 60-second wait.
#[test]
fn a_stuck_read_pool_reads_as_wedged_and_a_busy_one_does_not() {
    let pool = Arc::new(ReadPoolHealth::new(2));
    let threshold = READ_POOL_WEDGE_THRESHOLD.as_millis() as u64;

    // Idle: never wedged, however stale the progress tick.
    assert!(!pool.is_wedged_at(10 * threshold));

    // Two reads start (capacity full) and make progress at tick 1_000.
    let g1 = pool.track();
    let g2 = pool.track();
    pool.last_progress.store(1_000, AtomicOrdering::Relaxed);
    assert_eq!(
        pool.gauge(),
        (2, 2),
        "both reads are in flight against a width of two"
    );

    // At capacity but progress happened recently: saturated, not wedged.
    assert!(!pool.is_wedged_at(1_000 + threshold - 1));
    // At capacity with no progress past the threshold: wedged.
    assert!(pool.is_wedged_at(1_000 + threshold));

    // One read finishes: below capacity, so not wedged even long after.
    drop(g1);
    assert!(!pool.is_wedged_at(u64::MAX));
    drop(g2);
    assert_eq!(pool.gauge().0, 0);
}

/// A burst that saturates a pool which has been idle a long while is *not* a wedge.
///
/// This is the case that makes the start edge load-bearing. Track only completions and
/// `last_progress` is the age of the last read to finish, which on a quiet node is however
/// long ago that was — so the first traffic in a minute would saturate the pool and read as
/// wedged immediately, turning a healthy node red until the first read landed. A node idle
/// long enough to hit this is exactly a small one, where `max(2, cores / 2)` threads are
/// saturated by one fanned-out search.
///
/// Both halves are asserted against the same pool, because a check that cannot still catch
/// the genuine stall afterwards has bought the false negative rather than fixed anything.
#[test]
fn a_burst_after_a_long_idle_is_not_a_wedge_but_a_stall_in_it_still_is() {
    let pool = Arc::new(ReadPoolHealth::new(2));
    let threshold = READ_POOL_WEDGE_THRESHOLD.as_millis() as u64;

    // The pool served reads an hour ago and has been quiet since.
    let last_completion = 60 * threshold;
    pool.last_progress
        .store(last_completion, AtomicOrdering::Relaxed);

    // Five minutes later a burst arrives and fills every thread. `track` stamps the start,
    // so the reads that just began count as progress rather than as an hour of silence.
    let started = last_completion + 5 * threshold;
    let _g1 = pool.track_at(started);
    let _g2 = pool.track_at(started);
    assert_eq!(pool.gauge(), (2, 2), "the burst saturated the pool");

    assert!(
        !pool.is_wedged_at(started),
        "a pool saturated by work that just started reads as wedged"
    );
    assert!(
        !pool.is_wedged_at(started + threshold - 1),
        "a saturated pool is a fault before its work has had the threshold to finish"
    );

    // And the stall is still caught: those same reads, now stuck past the threshold.
    assert!(
        pool.is_wedged_at(started + threshold),
        "a pool whose reads have been stuck for the threshold is not reported wedged"
    );
}

/// A writer wedged mid-batch is as unavailable as a dead one, and an idle writer is not.
///
/// `down` catches a writer that *exited*; it can never catch one blocked inside a redb or
/// tantivy call, because that thread never returns to bump it. The heartbeat closes that gap:
/// a stamp that stops advancing while non-zero is a stuck writer, a 0 stamp is one idle on its
/// channel. This drives the stamps by hand — no writer thread — to pin the fold health reads.
#[test]
fn a_wedged_writer_counts_as_unavailable_and_an_idle_one_does_not() {
    let liveness = WriterLiveness::default();
    let heartbeat = liveness.register_writer();
    let threshold = WRITER_STALL_THRESHOLD.as_millis() as u64;

    // Idle on the channel (stamp 0): never stalled, however much time passes.
    assert_eq!(liveness.stalled_count(threshold * 10, threshold), 0);

    // Mid-batch since tick 1_000, but not yet past the threshold: still healthy.
    heartbeat.store(1_000, AtomicOrdering::Relaxed);
    assert_eq!(liveness.stalled_count(1_000 + threshold - 1, threshold), 0);

    // Mid-batch past the threshold: wedged.
    assert_eq!(liveness.stalled_count(1_000 + threshold, threshold), 1);

    // The writer finished its batch and went back to waiting: healthy again.
    heartbeat.store(0, AtomicOrdering::Relaxed);
    assert_eq!(liveness.stalled_count(u64::MAX, threshold), 0);
}

/// `unavailable_writers` is the single number the health branch folds: dead writers plus
/// wedged ones, from the same struct, so one call decides the whole data-path verdict. Driven
/// against a supplied clock (`unavailable_at`) so the stall lands without a 60-second wait.
#[test]
fn unavailable_writers_sums_dead_and_wedged() {
    let liveness = WriterLiveness::default();
    let threshold = WRITER_STALL_THRESHOLD.as_millis() as u64;
    let now = 10 * threshold; // well past any stamp we place below
    assert_eq!(liveness.unavailable_at(now), 0);

    // One writer exits abnormally.
    liveness.mark_writer_down();
    assert_eq!(liveness.unavailable_at(now), 1);

    // A second writer is registered and wedges mid-batch a full threshold ago.
    let heartbeat = liveness.register_writer();
    heartbeat.store(now - threshold, AtomicOrdering::Relaxed);
    assert_eq!(
        liveness.unavailable_at(now),
        2,
        "dead and wedged both count"
    );

    // That writer unblocks and returns to waiting: only the dead one remains.
    heartbeat.store(0, AtomicOrdering::Relaxed);
    assert_eq!(liveness.unavailable_at(now), 1);
}

fn writer_test_config(path: std::path::PathBuf) -> StorageConfig {
    StorageConfig {
        max_open_indexes: 0,
        shard_path: path,
        indexer_memory_budget: 32 * 1024 * 1024,
        indexer_memory_min_mb: 16,
        indexer_memory_max_mb: 256,
        total_memory_limit_bytes: 4 * 1024 * 1024 * 1024,
        memory_pressure_threshold_percent: 80,
        indexer_num_threads: 1,
        merge_num_threads: 1,
        reclaim_deleted_ratio: 0.0,
        default_batch_size: 1000,
        wal_sync: true,
        quick_repair: true,
        document_compression: Default::default(),
        commit_interval_ms: 0,
        query: Default::default(),
    }
}

/// A panic applying a write is caught and reported, not left to unwind the writer thread.
///
/// This is the per-command boundary the writer loop wraps every op in: a panic in tantivy or
/// redb becomes a `WriterPanicked` error for that index's caller — retriable, because the
/// writer is dropped and rebuilt on the next write — while the thread goes on. A normal result
/// passes straight through.
#[test]
fn guard_writer_op_turns_a_panic_into_a_retriable_writer_reset() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = HybridStore::new(writer_test_config(dir.path().to_path_buf()), 1).expect("store");

    let ok: Result<u32, StoreError> = guard_writer_op(&store, "idx", || Ok(7));
    assert_eq!(ok.expect("a normal op passes through"), 7);

    let panicked: Result<u32, StoreError> =
        guard_writer_op(&store, "idx", || panic!("tantivy panicked mid-write"));
    assert!(
        matches!(&panicked, Err(StoreError::WriterPanicked(index)) if index == "idx"),
        "a panicked write is reported as a writer reset, got {panicked:?}"
    );
}

/// Each writer that stops raises the count the health endpoint reads.
#[test]
fn writer_liveness_counts_the_writers_that_have_stopped() {
    let liveness = WriterLiveness::default();
    assert_eq!(liveness.unavailable_writers(), 0);
    liveness.mark_writer_down();
    liveness.mark_writer_down();
    assert_eq!(liveness.unavailable_writers(), 2);
}

/// Respawning a dead writer clears its down-count, so a shard that self-heals reports green
/// again — and the clear can never drive the count below the writers actually down.
#[test]
fn respawning_a_writer_clears_its_down_count() {
    let liveness = WriterLiveness::default();
    liveness.mark_writer_down();
    assert_eq!(liveness.unavailable_writers(), 1, "a dead writer counts");

    liveness.mark_writer_up();
    assert_eq!(
        liveness.unavailable_writers(),
        0,
        "its replacement clears the count"
    );

    // Saturating: an extra up with nothing down cannot wrap the count back up.
    liveness.mark_writer_up();
    assert_eq!(liveness.unavailable_writers(), 0);
}

/// An engine with no shards and no coordinator. Enough to exercise `execute`'s dispatch
/// table, which decides what the worker pool will and will not serve before any shard,
/// schema or store is touched.
fn bare_engine() -> OrchestratorEngine {
    OrchestratorEngine {
        shards: ArcSwap::from_pointee(HashMap::new()),
        routing_ring: Arc::new(ArcSwap::from_pointee(ConsistentRing::new())),
        schema_cache: Arc::new(SchemaCache::new()),
        quotas: Arc::new(TenantQuotas::new(crate::auth::TenantLimits::default())),
        coordinator: None,
        identity: NodeIdentity::new(),
        default_search_limit: 10,
        max_concurrent_shard_searches: 4,
        remote_peer_pool: Arc::new(RemotePeerPool::new()),
        canvass: SchemaCanvass {
            clustered: false,
            coordinator: None,
            pool: None,
        },
        request_budget: None,
    }
}

/// What a write is routed by, and in which order.
///
/// The document's routing field outranks the caller's `routing_key`, and that precedence is
/// the whole reason the shard-affine hint may not choose the shard: the hint is computed from
/// `routing_key.or(id)` before any schema is in hand, so on an index that routes by a
/// non-key field the two disagree. Taking the hint used to put such a document on a shard the
/// ring did not own, and a later write of the same id through a hintless path put a second
/// copy on the shard that did. The hint now picks only the worker; this pins the rule it used
/// to be able to overrule.
#[test]
fn the_routing_key_comes_from_the_document_before_the_caller() {
    let mut schema = IndexSchema::default();
    schema.fields.insert(
        "tenant_id".to_string(),
        FieldDef::new("tenant_id".to_string(), TantivyFieldType::String),
    );
    schema
        .set_routing_field("tenant_id".to_string())
        .expect("the field exists");

    let doc = json!({"id": "d1", "tenant_id": "acme", "title": "Dune"});

    assert_eq!(
        effective_routing_key(&schema, "d1", Some("d1".to_string()), &doc).as_deref(),
        Some("acme"),
        "the schema's routing field decides, even against an explicit routing_key"
    );
    assert_eq!(
        effective_routing_key(&schema, "d1", None, &doc).as_deref(),
        Some("acme"),
        "and with no routing_key at all"
    );

    // A document that does not carry the routing field falls through the rest of the order.
    let bare = json!({"id": "d1", "title": "Dune"});
    assert_eq!(
        effective_routing_key(&schema, "d1", Some("caller".to_string()), &bare).as_deref(),
        Some("caller"),
        "the caller's key is honoured only where the document is silent"
    );
    assert_eq!(
        effective_routing_key(&schema, "d1", None, &bare).as_deref(),
        Some("d1"),
        "then the id"
    );
    assert!(
        effective_routing_key(&schema, "", None, &bare).is_some(),
        "and finally a hash of the document, so an unkeyed write is still deterministic"
    );

    // The default index routes by the key, which is what makes a delete-by-id unicast.
    let default_schema = IndexSchema::default();
    assert_eq!(
        effective_routing_key(&default_schema, "d1", None, &bare).as_deref(),
        Some("d1"),
        "routing_field defaults to `id`"
    );
}

/// A bulk delete entry is either a bare id or an object naming its routing key.
///
/// Untagged enums resolve by trying each variant in order, which is exactly the kind of
/// deserialization that works until someone reorders the variants. Both shapes and both
/// accessors are pinned here, along with the rejection of an entry that is neither.
#[test]
fn a_delete_entry_reads_as_a_bare_id_or_as_an_object() {
    let parsed: Vec<DeletePayload> = serde_json::from_value(json!([
        "b1",
        {"id": "b2"},
        {"id": "b3", "routing_key": "acme"},
    ]))
    .expect("both shapes deserialize");

    let seen: Vec<(&str, Option<&str>)> = parsed
        .iter()
        .map(|entry| (entry.id(), entry.routing_key()))
        .collect();
    assert_eq!(
        seen,
        vec![("b1", None), ("b2", None), ("b3", Some("acme")),]
    );

    // A bare id round-trips as a bare id, so a forwarded batch reaches a peer in the shape
    // the caller sent.
    assert_eq!(
        serde_json::to_value(&parsed[0]).expect("serialize"),
        json!("b1")
    );

    assert!(
        serde_json::from_value::<Vec<DeletePayload>>(json!([{"document": "b1"}])).is_err(),
        "an entry that names no id is refused rather than read as something else"
    );
}

/// A search from a peer that predates the array cap reads as "whole arrays", and a search that
/// carries one keeps it through the widening every broadcast applies before it fans out.
///
/// Decoded through `serde_json`, which shares the missing-field rule with the
/// `rmp_serde::to_vec_named` encoding kameo uses — see the `forwarded` test below.
#[test]
fn a_search_without_an_array_limit_reads_as_whole_arrays_and_one_with_it_keeps_it() {
    let old: ClientOp = serde_json::from_str(
        r#"{"Search":{"index":"i","query":"*","limit":10,"offset":null,"fields":null,"sort":null}}"#,
    )
    .expect("a Search from a peer that does not send `array_limit`");
    assert!(matches!(
        old,
        ClientOp::Search {
            array_limit: None,
            match_elements: false,
            ..
        }
    ));

    let op = ClientOp::Search {
        spent_ms: None,
        wait_ms: None,
        index: "i".to_string(),
        query: "*".to_string(),
        limit: Some(10),
        offset: Some(20),
        fields: None,
        sort: None,
        array_limit: Some(7),
        match_elements: true,
        metrics: None,
        grep: None,
    };
    let widened = super::router::widen_broadcast_op(
        op,
        SearchWindow {
            offset: 20,
            limit: 10,
        },
    );
    assert!(
        matches!(
            widened,
            ClientOp::Search {
                limit: Some(30),
                offset: None,
                array_limit: Some(7),
                match_elements: true,
                ..
            }
        ),
        "the widening dropped or changed the cap: {widened:?}"
    );
}

/// The node's own pass over a merged response caps what an older peer sent whole, and leaves a
/// hit an up-to-date shard already capped exactly as it was.
#[test]
fn the_exit_cap_shortens_an_old_peers_hit_and_keeps_a_capped_one() {
    let mut response = json!({
        "hits": [
            {"id": "old", "ips": ["a", "b", "c", "d"]},
            {"id": "new", "ips": ["a", "b"], "_truncated_arrays": {"ips": 9}},
        ],
        "total_hits": 2,
    });
    cap_hit_arrays(&mut response, 2);
    assert_eq!(response["hits"][0]["ips"], json!(["a", "b"]));
    assert_eq!(response["hits"][0]["_truncated_arrays"], json!({"ips": 4}));
    assert_eq!(
        response["hits"][1],
        json!({"id": "new", "ips": ["a", "b"], "_truncated_arrays": {"ips": 9}})
    );
}

/// An op from a peer that predates `forwarded` reads as a first hop.
///
/// The flag is what stops two nodes disagreeing about a shard from passing one write between
/// them, and it is a field added to an op that crosses the wire. kameo encodes a remote
/// message with `rmp_serde::to_vec_named`, so fields travel by name and `#[serde(default)]`
/// is what makes an older peer's message — which carries no such field — decode as `false`,
/// the behaviour every op had before this existed. Asserted through `serde_json`, which has
/// the same rule for a missing field; what is pinned here is the `default`, not the codec.
#[test]
fn an_op_without_the_forwarded_flag_reads_as_a_first_hop() {
    let write: ClientOp = serde_json::from_str(
        r#"{"Write":{"index":"i","id":"d1","routing_key":null,"doc":{"t":1}}}"#,
    )
    .expect("a Write from a peer that does not send `forwarded`");
    assert!(
        matches!(
            write,
            ClientOp::Write {
                forwarded: false,
                ..
            }
        ),
        "an absent flag is a first hop, which is what every op was before it existed"
    );

    let delete: ClientOp =
        serde_json::from_str(r#"{"Delete":{"index":"i","id":"d1","routing_key":null}}"#)
            .expect("a Delete from a peer that does not send `forwarded`");
    assert!(matches!(
        delete,
        ClientOp::Delete {
            forwarded: false,
            ..
        }
    ));

    // And a hop that was forwarded says so, so the owner can refuse to forward again.
    let hop: ClientOp = serde_json::from_str(
        r#"{"Delete":{"index":"i","id":"d1","routing_key":"acme","forwarded":true}}"#,
    )
    .expect("a Delete forwarded by a peer running this code");
    assert!(matches!(
        hop,
        ClientOp::Delete {
            forwarded: true,
            ..
        }
    ));
}

/// What a delete is routed by, and when it cannot be routed at all.
///
/// A write reads its key out of the document, which is the authority. A delete has no
/// document, so the schema decides whether the id is enough: it is where the routing field is
/// the key — `id`, or a shadow field whose value *is* the key — and it is not where the index
/// routes by a tenant or a customer. The refusal in that case is deliberate; fanning out to
/// every shard is correct and costs shards × nodes transactions to remove one row.
#[test]
fn a_delete_routes_by_the_id_unless_the_index_routes_by_something_else() {
    // The default: the routing field is the key, so the id is the key.
    let default_schema = IndexSchema::default();
    assert_eq!(
        effective_delete_routing_key(&default_schema, "d1", None).expect("routable"),
        "d1"
    );

    // A shadow index: the routing field is `sha1`, whose value is the document key, so the
    // id routes exactly as the original write did.
    let mut shadow = IndexSchema::default();
    shadow.add_shadow_field("sha1".to_string(), TantivyFieldType::String);
    shadow
        .set_routing_field("sha1".to_string())
        .expect("the field exists");
    assert!(shadow.is_shadow_field("sha1"));
    assert_eq!(
        effective_delete_routing_key(&shadow, "abc123", None).expect("routable"),
        "abc123"
    );

    // A tenant index: the id says nothing about which shard holds the row.
    let mut tenanted = IndexSchema::default();
    tenanted.fields.insert(
        "tenant_id".to_string(),
        FieldDef::new("tenant_id".to_string(), TantivyFieldType::String),
    );
    tenanted
        .set_routing_field("tenant_id".to_string())
        .expect("the field exists");

    let refused = effective_delete_routing_key(&tenanted, "d1", None)
        .expect_err("a keyless delete on a tenant index cannot be routed");
    let message = refused.to_string();
    assert!(
        message.contains("tenant_id"),
        "the refusal must name the field to supply: {message}"
    );
    assert!(
        message.contains("id:d1"),
        "and how to find its value: {message}"
    );
    assert!(
        matches!(&refused, OrchestratorError::Validation(_)),
        "Validation is what `AppError::from_route` turns into a 400 rather than a 500"
    );

    // ...and with the key supplied a tenant index routes by it.
    assert_eq!(
        effective_delete_routing_key(&tenanted, "d1", Some("acme".to_string())).expect("routable"),
        "acme"
    );
    // On a key-routed index the id still wins, so a stray routing_key cannot retarget the
    // delete to a shard that holds no such row and answer "deleted" for nothing.
    assert_eq!(
        effective_delete_routing_key(&default_schema, "d1", Some("acme".to_string()))
            .expect("routable"),
        "d1"
    );
    assert_eq!(
        effective_delete_routing_key(&shadow, "abc123", Some("elsewhere".to_string()))
            .expect("routable"),
        "abc123"
    );

    // An empty key on a tenant index is the same as no key: refused, not routed by "".
    let empty = effective_delete_routing_key(&tenanted, "d1", Some(String::new()))
        .expect_err("an empty routing_key cannot route");
    assert!(
        empty.to_string().contains("tenant_id"),
        "the refusal names the field: {empty}"
    );
}

/// A shard is registered for routing as soon as `start` returns, so by then a tail replayed from
/// the WAL has to be searchable. It used to be committed after `start` had returned, and a
/// search in between answered without writes acknowledged before the crash (ROADMAP OB25).
#[tokio::test(flavor = "multi_thread")]
async fn a_started_shard_searches_its_replayed_tail() {
    let dir = tempfile::tempdir().expect("temp dir");
    let index = "replayed";
    {
        let store =
            HybridStore::new(writer_test_config(dir.path().to_path_buf()), 1).expect("open store");
        store
            .store_schema_and_cache(index, &IndexSchema::default())
            .expect("store schema");
        for n in 0..50u32 {
            store
                .apply_write(
                    index,
                    storage::WalOp::Put {
                        id: format!("doc-{n}"),
                        json_blob: Some(json!({ "title": format!("document {n}") })),
                    },
                )
                .expect("write");
        }
        // No commit: the WAL holds all fifty and Tantivy none — the state a crash leaves.
    }

    let mut shard = MicroshardActor::new(
        Uuid::new_v4(),
        writer_test_config(dir.path().to_path_buf()),
        ShardRuntime {
            default_search_limit: 10,
            read_pool_handle: None,
            read_pool_health: None,
            read_budget: None,
            total_shards: 1,
            writer_shutdown_timeout_secs: 5,
            supervisor_timeout_secs: 5,
            writer_pin: WriterPin {
                target: None,
                outcome: Arc::new(AtomicI64::new(UNPINNED)),
            },
            writer_liveness: Arc::new(WriterLiveness::default()),
        },
    );
    shard.start().await.expect("start");

    let store = Arc::clone(shard.store.as_ref().expect("started shard has a store"));
    let found = store
        .search_documents(index, "*", 0, None)
        .expect("search")
        .total_hits;
    shard.shutdown_writer().await;
    assert_eq!(
        found, 50,
        "every replayed write must be searchable once start returns"
    );
}

/// The engine cannot evolve a schema — it holds snapshots, not `&mut NodeOrchestrator`.
/// What matters is that declining returns the *op*, not a sentinel error: the caller
/// moved the op into the job and has nothing left to retry with otherwise. A write to an
/// index with no schema used to reach the client as a 500.
#[tokio::test]
async fn an_op_the_engine_declines_comes_back_whole() {
    let dir = tempfile::tempdir().expect("temp dir");
    let engine = bare_engine();

    // A shard in the map is what takes the op past the "no shards" refusal to the schema
    // question. Never started, so nothing behind it runs: the unsettled index it cannot
    // serve is what defers.
    let shard_id = Uuid::new_v4();
    let shard = MicroshardActor::new(
        shard_id,
        writer_test_config(dir.path().to_path_buf()),
        ShardRuntime {
            default_search_limit: 10,
            read_pool_handle: None,
            read_pool_health: None,
            read_budget: None,
            total_shards: 1,
            writer_shutdown_timeout_secs: 5,
            supervisor_timeout_secs: 5,
            writer_pin: WriterPin {
                target: None,
                outcome: Arc::new(AtomicI64::new(UNPINNED)),
            },
            writer_liveness: Arc::new(WriterLiveness::default()),
        },
    );
    engine
        .shards
        .store(Arc::new(HashMap::from([(shard_id, shard)])));

    let outcome = engine
        .execute(ClientOp::BulkWrite {
            spent_ms: None,
            index: "books".to_string(),
            docs: vec![DocPayload {
                id: "b1".to_string(),
                routing_key: None,
                doc: json!({"title": "Dune"}),
            }],
            forwarded: false,
            schema_body: None,
            tenant: None,
        })
        .await;

    match outcome {
        WorkerOutcome::UseActor(op) => match *op {
            ClientOp::BulkWrite { index, docs, .. } => {
                assert_eq!(index, "books");
                assert_eq!(
                    docs.len(),
                    1,
                    "the documents have to survive the round trip"
                );
                assert_eq!(docs[0].doc, json!({"title": "Dune"}));
            }
            other => panic!("the op came back as a different op: {other:?}"),
        },
        WorkerOutcome::Done(result) => {
            panic!("bulk write should defer to the actor, got {result:?}")
        }
    }
}

/// `GET /_config` for an index this node holds goes on to the actor, which reads its built
/// columns; for one it does not hold, the worker asks the peers — and a node with none says
/// not found, rather than the answer a loader once took as leave to declare its own schema.
#[tokio::test]
async fn a_config_this_node_does_not_hold_is_asked_of_its_peers() {
    let engine = bare_engine();
    let mut held = IndexSchema::default();
    held.fields.insert(
        "title".to_string(),
        FieldDef::new("title".to_string(), TantivyFieldType::Text),
    );
    engine.schema_cache.put("books", &held);

    match engine
        .execute(ClientOp::GetConfig {
            index: "books".to_string(),
            paths_under: None,
        })
        .await
    {
        WorkerOutcome::UseActor(op) => {
            assert!(matches!(*op, ClientOp::GetConfig { ref index, .. } if index == "books"));
        }
        WorkerOutcome::Done(result) => panic!("a held schema is the actor's, got {result:?}"),
    }

    let mut dropped = held.clone();
    dropped.state = storage::SchemaState::Dropped;
    dropped.version = held.version + 1;
    engine.schema_cache.put("gone", &dropped);
    for index in ["films", "gone"] {
        match engine
            .execute(ClientOp::GetConfig {
                index: index.to_string(),
                paths_under: None,
            })
            .await
        {
            WorkerOutcome::Done(Err(OrchestratorError::Storage(StoreError::IndexNotFound(
                name,
            )))) => assert_eq!(name, index),
            WorkerOutcome::Done(other) => panic!("{index}: expected not found, got {other:?}"),
            WorkerOutcome::UseActor(op) => panic!("{index}: went to the actor: {op:?}"),
        }
    }
}

/// The actor answers `GET /_config` for an index this node does not hold as a worker does: with
/// its peers' schema, or not found once each has said it holds none. It reads this node alone
/// only for one it holds, so a node whose workers were all busy said "not found" of an index its
/// peers had.
#[tokio::test]
async fn the_actor_asks_the_peers_for_a_config_this_node_does_not_hold() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut orchestrator = clustered_orchestrator(dir.path()).await;
    assert_eq!(orchestrator.create_initial_shards(1).await, 1);
    let answer = orchestrator
        .handle_client_op(ClientOp::GetConfig {
            index: "books".to_string(),
            paths_under: None,
        })
        .await;
    let Answer::Later(asked) = answer else {
        panic!("the peers are asked off the mailbox");
    };
    let answer = asked.await;
    assert!(
        matches!(
            answer,
            Err(OrchestratorError::Storage(StoreError::IndexNotFound(_)))
        ),
        "no peer holds it, as there is none: {answer:?}"
    );
}

/// A worker operation whose future is boxed so the runner closures below can be named in
/// a return type. The loop never inspects the op, only how many are running.
type TestOp = std::pin::Pin<Box<dyn std::future::Future<Output = WorkerOutcome> + Send>>;

fn placeholder_op() -> Box<ClientOp> {
    Box::new(ClientOp::Search {
        spent_ms: None,
        wait_ms: None,
        index: "bench".to_string(),
        query: "*".to_string(),
        limit: Some(10),
        offset: None,
        fields: None,
        sort: None,
        array_limit: None,
        match_elements: false,
        metrics: None,
        grep: None,
    })
}

/// An operation that lands on a shard's writer thread, for the tests about how writer work
/// shares a worker's slots.
fn writer_op() -> Box<ClientOp> {
    Box::new(ClientOp::Write {
        spent_ms: None,
        index: "bench".to_string(),
        id: "d1".to_string(),
        routing_key: None,
        doc: json!({"title": "Dune"}),
        forwarded: false,
        schema_body: None,
        tenant: None,
    })
}

/// Bucketing must never report a service time *below* what was measured: admission that
/// under-reads a cost admits work that cannot finish, which is the failure the whole gate
/// exists to prevent. Checked across the range a real sample can land in.
#[test]
fn a_bucketed_service_time_never_reads_low() {
    for sample_us in [
        0u64, 1, 15, 16, 17, 100, 999, 1_000, 8_500, 54_000, 1_000_000,
    ] {
        let bucket = ServiceHistogram::bucket_of(sample_us);
        let reported = ServiceHistogram::bucket_upper_us(bucket);
        assert!(
            reported >= sample_us,
            "sample {sample_us}µs landed in bucket {bucket} reported as {reported}µs"
        );
    }
}

/// The wait ahead of a new arrival is a sum of service times, so its spread grows as the
/// root of the depth and not with it. Pinned as the property the first cut got wrong: a
/// per-request quantile multiplied by depth grows the margin linearly, which over-predicts
/// a deep queue and admits a shallower one than the budget can carry.
#[test]
fn a_queues_predicted_spread_grows_with_the_root_of_its_depth() {
    let hist = ServiceHistogram::new();
    // A spread-out distribution, so sigma is meaningfully non-zero.
    for _ in 0..50 {
        hist.record(Duration::from_millis(5));
    }
    for _ in 0..50 {
        hist.record(Duration::from_millis(45));
    }
    let (mean_us, sigma_us) = hist
        .moments_of(hist.active.load(AtomicOrdering::Relaxed) & 1)
        .expect("samples recorded");
    assert!(sigma_us > 0, "a two-valued distribution has spread");

    // The margin over the mean at depth 4d must be 2x the margin at depth d, not 4x.
    let margin = |depth: f64| SERVICE_ADMISSION_SIGMAS * sigma_us as f64 * depth.sqrt();
    let ratio = margin(400.0) / margin(100.0);
    assert!(
        (ratio - 2.0).abs() < 1e-9,
        "quadrupling depth must double the margin, got {ratio}x"
    );
    assert!(mean_us > 0);
}

/// A quantile has to actually separate the body of the distribution from its tail, and
/// which quantile does that depends on how heavy the tail is. 90 samples at 8ms and 10 at
/// 200ms: the p90 sits exactly on the boundary and still reads 8ms, while the p95 is in the
/// tail. Pinned because it is the trap in "reserve a percentile instead of the mean" — a
/// percentile chosen at the weight of the tail reports the body.
#[test]
fn a_quantile_reports_the_tail_only_once_it_is_past_it() {
    let hist = ServiceHistogram::new();
    for _ in 0..90 {
        hist.record(Duration::from_millis(8));
    }
    for _ in 0..10 {
        hist.record(Duration::from_millis(200));
    }
    let generation = hist.active.load(AtomicOrdering::Relaxed) & 1;

    let p90 = hist
        .quantile_of(generation, 0.90)
        .expect("samples recorded");
    assert!(p90 < 16_000, "p90 sits on the boundary and reads the body");

    let p95 = hist
        .quantile_of(generation, 0.95)
        .expect("samples recorded");
    assert!(
        p95 >= 200_000,
        "p95 should be inside the 200ms tail, read {p95}µs"
    );
}

/// A window with no samples must not reset the estimate to zero — that would admit
/// everything the moment a node went quiet, which is when its next burst arrives.
#[test]
fn an_empty_window_leaves_the_estimate_alone() {
    let hist = ServiceHistogram::new();
    assert_eq!(
        hist.quantile_of(hist.active.load(AtomicOrdering::Relaxed) & 1, 0.90),
        None,
        "an empty generation has no quantile to report"
    );
    assert_eq!(hist.estimate_us(), 0, "and nothing is cached from it");
}

/// Without a routing field in the schema, the key is exactly the schema-free ladder. That
/// ladder once had a second copy in the HTTP layer's bulk hint, and the two had drifted onto
/// different hashes of different byte ranges; the hint is gone, and the ladder is still one.
#[test]
fn without_a_routing_field_the_key_is_the_schema_free_ladder() {
    // No routing field, so `effective_routing_key` falls straight through.
    let schema = IndexSchema::default();
    let doc = json!({"title": "Dune", "author": "Herbert"});

    // No schema routing field, so `effective_routing_key` falls straight through to the
    // shared ladder and the two must produce the same answer at every rung.
    for (id, caller) in [("d1", Some("caller".to_string())), ("d1", None), ("", None)] {
        assert_eq!(
            effective_routing_key(&schema, id, caller.clone(), &doc),
            routing_key_without_schema(caller.clone(), id, &doc),
            "the key left the schema-free ladder for id={id:?} caller={caller:?}"
        );
    }
}

/// The unkeyed rung is the orchestrator's own derivation, and deliberately not the HTTP
/// layer's former `xxh3_64`. Which shard a document lands on is decided here, so unifying
/// the two spellings had to keep *this* one: a changed hash would move unkeyed documents to
/// different shards across an upgrade.
#[test]
fn the_unkeyed_rung_keeps_the_derivation_that_places_shards() {
    let doc = json!({"title": "Dune"});
    let derived = routing_key_without_schema(None, "", &doc).expect("a key is derived");
    assert_eq!(
        derived,
        derive_routing_key_from_doc(&doc).expect("the same derivation"),
        "the shared ladder's last rung is the orchestrator's derivation"
    );
    // Hex of a JSON prefix, so it is even-length hex and not a 16-char xxh3 digest.
    assert!(derived.len().is_multiple_of(2) && derived.chars().all(|c| c.is_ascii_hexdigit()));
}

/// A bulk delete from a peer built before the hop marker existed must read as a first hop.
///
/// `serde(default)` is the compatibility promise, and it points the safe way for a *mixed*
/// cluster: an older peer's forward reads as `false`, which is the behaviour that node
/// already had, rather than as `true`, which would make this node refuse a batch it can
/// place. The bound closes once both ends are new.
#[test]
fn a_bulk_delete_without_a_hop_marker_reads_as_a_first_hop() {
    let op = ClientOp::BulkDelete {
        spent_ms: None,
        index: "books".to_string(),
        docs: vec![],
        forwarded: true,
    };
    let mut wire = serde_json::to_value(&op).expect("serializes");

    // Strip the field, which is exactly what an older peer sends.
    let body = wire
        .get_mut("BulkDelete")
        .and_then(|v| v.as_object_mut())
        .expect("externally tagged");
    assert!(
        body.remove("forwarded").is_some(),
        "the marker is on the wire when this node sends it"
    );

    let parsed: ClientOp = serde_json::from_value(wire).expect("deserializes without it");
    match parsed {
        ClientOp::BulkDelete { forwarded, .. } => assert!(
            !forwarded,
            "a batch with no marker is a first hop, not a forwarded one"
        ),
        other => panic!("round-tripped into {other:?}"),
    }
}

/// Writes that arrive in one drain are applied in the order they came, as one transaction, and
/// each caller is told the sequences of its own operations and nobody else's.
#[test]
fn writes_of_one_drain_answer_each_caller_for_its_own_operations() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = HybridStore::new(writer_test_config(dir.path().to_path_buf()), 1).expect("store");
    let put = |id: &str, n: u64| storage::WalOp::Put {
        id: id.to_string(),
        json_blob: Some(json!({"n": n})),
    };
    let mut writes = IndexWrites::default();
    let mut answers = Vec::new();
    // One document, a batch of three, a delete, and a batch that writes the first id again.
    for (ops, defer_commit) in [
        (vec![put("a", 1)], true),
        (vec![put("b", 2), put("c", 3), put("d", 4)], true),
        (vec![storage::WalOp::Delete { id: "c".into() }], true),
        (vec![put("e", 5), put("a", 6)], false),
    ] {
        let (reply, answer) = tokio::sync::oneshot::channel();
        writes.push(ops, defer_commit, reply);
        answers.push(answer);
    }
    assert!(writes.apply(&store, "drained"));

    let sequences: Vec<std::ops::Range<u64>> = answers
        .into_iter()
        .map(|mut answer| answer.try_recv().expect("answered").expect("written"))
        .collect();
    let lengths: Vec<u64> = sequences.iter().map(|s| s.end - s.start).collect();
    assert_eq!(lengths, [1, 3, 1, 2], "one sequence an operation");
    for (before, after) in sequences.iter().zip(&sequences[1..]) {
        assert_eq!(
            before.end, after.start,
            "in the order they came: {sequences:?}"
        );
    }
    let held = |id: &str| store.get_by_key("drained", id).expect("read");
    assert!(held("c").is_none(), "the delete came after its put");
    for id in ["a", "b", "d", "e"] {
        assert!(held(id).is_some(), "{id} was written");
    }
}

/// A drain whose writes cannot be applied tells everyone who waits for it why.
#[test]
fn writes_that_fail_are_answered_to_every_caller() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = HybridStore::new(writer_test_config(dir.path().to_path_buf()), 1).expect("store");
    let mut writes = IndexWrites::default();
    let mut answers = Vec::new();
    for id in ["a", "b", "c"] {
        let (reply, answer) = tokio::sync::oneshot::channel();
        // A delete does not bring an index into being, so there is nothing to take these.
        writes.push(vec![storage::WalOp::Delete { id: id.into() }], false, reply);
        answers.push(answer);
    }
    assert!(!writes.apply(&store, "absent"));
    for mut answer in answers {
        let failure = answer.try_recv().expect("answered").expect_err("refused");
        assert!(matches!(failure, StoreError::IndexNotFound(index) if index == "absent"));
    }
}

/// A cancelled ask must still give its slot back. `TimeoutLayer` drops the request future
/// when the budget expires — under overload, most of them — and an increment that survives
/// its request makes the lane's depth climb monotonically until the gate refuses everything
/// and no sample can ever correct it. Measured before the guard existed: `mailbox_depth` 63
/// on an idle node, 100% of requests refused (ROADMAP F8).
#[test]
fn a_dropped_mailbox_ask_gives_its_slot_back() {
    let stats = Arc::new(DispatchCounters::default());

    let slot = MailboxSlot::enter(Arc::clone(&stats));
    assert_eq!(stats.outstanding.load(AtomicOrdering::Relaxed), 1);

    // Dropping without awaiting anything is what a cancelled request does.
    drop(slot);
    assert_eq!(
        stats.outstanding.load(AtomicOrdering::Relaxed),
        0,
        "a cancelled ask must not leave its increment behind"
    );

    // And the lane is usable again rather than permanently one deeper.
    let next = MailboxSlot::enter(Arc::clone(&stats));
    drop(next);
    assert_eq!(stats.outstanding.load(AtomicOrdering::Relaxed), 0);
}

/// Overlapping asks each account for themselves, in any release order — the depth the gate
/// reads is the number actually outstanding, not the number that happened to finish in order.
#[test]
fn overlapping_mailbox_asks_each_release_their_own_slot() {
    let stats = Arc::new(DispatchCounters::default());
    let first = MailboxSlot::enter(Arc::clone(&stats));
    let second = MailboxSlot::enter(Arc::clone(&stats));
    assert_eq!(stats.outstanding.load(AtomicOrdering::Relaxed), 2);

    drop(first);
    assert_eq!(stats.outstanding.load(AtomicOrdering::Relaxed), 1);
    drop(second);
    assert_eq!(stats.outstanding.load(AtomicOrdering::Relaxed), 0);
}

/// The estimate is what makes the dequeue check work, so its two properties are pinned:
/// it starts permissive, and it reserves more than one service time.
#[test]
fn the_service_estimate_starts_permissive_and_reserves_a_margin() {
    let budget = Duration::from_secs(10);
    let stats = DispatchCounters::default();
    assert_eq!(
        stats.service_reserve_for(OpClass::Read, budget),
        Duration::ZERO,
        "a node with no evidence must admit everything"
    );

    // The first sample is taken whole rather than averaged against a zero that means
    // "unknown" — otherwise the estimate spends its first jobs climbing out of a value it
    // never measured.
    stats.record_service(OpClass::Read, Duration::from_millis(200));
    assert_eq!(
        stats.service_reserve_for(OpClass::Read, budget),
        Duration::from_millis(400)
    );

    // And it tracks, rather than jumping, once it has a history.
    for _ in 0..40 {
        stats.record_service(OpClass::Read, Duration::from_millis(100));
    }
    let reserve = stats.service_reserve_for(OpClass::Read, budget);
    assert!(
        reserve > Duration::from_millis(190) && reserve < Duration::from_millis(215),
        "the estimate should have converged on ~100ms, reserving ~200ms, got {reserve:?}"
    );
}

/// A bulk sample counts in the blend and the histogram the door predicts from, as well as in
/// its own class. Keeping it out was tried: a lane whose backlog is bulk ops then predicted no
/// wait at all, admitted everything, and timed everything out.
#[test]
fn a_bulk_sample_counts_in_the_depth_prediction() {
    let mut stats = DispatchCounters::default();
    stats.record_service(OpClass::Bulk, Duration::from_secs(3));
    // The sample lands in the active generation; the prediction reads the one that closed.
    // Age the window's base so `maybe_rotate` folds it — `rotated_at_us` is already zero on a
    // fresh histogram, so storing zero there rotates nothing.
    stats.service_hist.base = Instant::now() - SERVICE_WINDOW;
    stats.service_hist.maybe_rotate();

    assert_eq!(stats.service_estimate_for(OpClass::Bulk), 3_000_000);
    assert_eq!(
        stats.service_ewma_us.load(AtomicOrdering::Relaxed),
        3_000_000,
        "the blend carries it"
    );
    assert!(
        stats.service_hist.estimate_us() >= 3_000_000,
        "and so does the histogram, got {}",
        stats.service_hist.estimate_us()
    );
}

/// The cap, which is what keeps this fix from becoming the failure it fixes.
///
/// An estimate above half the budget would make the reserve exceed the budget, refusing
/// every job including one that has waited no time at all. Nothing completes, nothing
/// updates the estimate, and the node refuses everything for good. A freshly arrived job
/// must always be admitted, whatever the estimate says.
#[test]
fn a_service_estimate_larger_than_the_budget_cannot_wedge_the_node() {
    let budget = Duration::from_secs(1);
    let stats = DispatchCounters::default();

    // Far beyond the budget — a node that was very slow, or a budget that was lowered.
    stats.record_service(OpClass::Any, Duration::from_secs(30));

    let reserve = stats.service_reserve_for(OpClass::Read, budget);
    assert_eq!(
        reserve,
        budget / 2,
        "the reserve must be capped at half the budget, got {reserve:?}"
    );
    assert!(
        reserve < budget,
        "a reserve at or above the budget refuses a job that has waited no time at all"
    );
    // Which is the property that matters: a job arriving now still fits.
    assert!(Duration::ZERO + reserve < budget);
}

/// The F7 fix, at the queue the measurement found it in.
///
/// A job that has been queued longer than its budget is refused at dequeue rather than run,
/// and the refusal is a `503` the client can act on rather than work done for nobody.
#[tokio::test]
async fn a_job_that_outlived_its_request_is_refused_at_dequeue() {
    let (tx, rx) = worker_channel(8);
    let stats = Arc::new(DispatchCounters::default());
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    tokio::spawn(orchestrator_worker_loop(
        rx,
        recording_runner(
            Duration::from_millis(5),
            Arc::clone(&live),
            Arc::clone(&peak),
        ),
        0,
        None,
        4,
        Some(Duration::from_millis(50)),
        Some(Arc::clone(&stats)),
    ));

    // Enqueued as though it had already been waiting longer than its budget.
    let (reply, answer) = tokio::sync::oneshot::channel();
    tx.send(OrchestratorJob::Execute {
        arrived_at: Instant::now() - Duration::from_millis(500),
        op: placeholder_op(),
        affinity_shard: None,
        reply,
    })
    .await
    .expect("the worker channel is open");

    match answer.await.expect("the worker answers") {
        WorkerOutcome::Done(Err(OrchestratorError::ReadDeadlineExpired {
            waited_ms,
            budget_ms,
        })) => {
            assert!(waited_ms >= 500, "got {waited_ms}ms");
            assert_eq!(budget_ms, 50);
        }
        WorkerOutcome::Done(Err(other)) => panic!("expected a refusal, got {other:?}"),
        _ => panic!("expected a refusal, got an answer"),
    }
    assert_eq!(stats.abandoned.load(AtomicOrdering::Relaxed), 1);
    assert_eq!(
        peak.load(AtomicOrdering::Relaxed),
        0,
        "the operation ran anyway — the wasted work is still being done"
    );

    // And a fresh job on the same worker is served: shedding is per job, not a mode the
    // worker latches into.
    let answer = submit(&tx).await;
    assert!(matches!(
        answer.await.expect("the worker answers"),
        WorkerOutcome::Done(Ok(_))
    ));
    assert_eq!(stats.abandoned.load(AtomicOrdering::Relaxed), 1);
}

/// No budget is the pre-F7 behaviour, and it has to stay reachable: a stale job runs.
#[tokio::test]
async fn without_a_budget_a_stale_job_still_runs() {
    let (tx, rx) = worker_channel(8);
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    tokio::spawn(orchestrator_worker_loop(
        rx,
        recording_runner(
            Duration::from_millis(5),
            Arc::clone(&live),
            Arc::clone(&peak),
        ),
        0,
        None,
        4,
        None,
        None,
    ));

    let (reply, answer) = tokio::sync::oneshot::channel();
    tx.send(OrchestratorJob::Execute {
        arrived_at: Instant::now() - Duration::from_secs(60),
        op: placeholder_op(),
        affinity_shard: None,
        reply,
    })
    .await
    .expect("the worker channel is open");

    assert!(matches!(
        answer.await.expect("the worker answers"),
        WorkerOutcome::Done(Ok(_))
    ));
    assert_eq!(peak.load(AtomicOrdering::Relaxed), 1);
}

// ------------------------------------------------------------------
// F7 fix 2 — refusing at admission rather than at a worker.
// ------------------------------------------------------------------

/// Build a load signal whose pool-wide `outstanding` is set by hand, so the prediction can
/// be checked against a backlog the test decides. The split between `queued` and `running`
/// describes the scenario — the gate reads only their sum.
fn queue_load_with(
    queued: &[usize],
    running: &[usize],
    width: usize,
    budget: Option<Duration>,
) -> (QueueLoad, Arc<DispatchCounters>) {
    let dispatch = Arc::new(DispatchCounters::default());
    dispatch.outstanding.store(
        queued.iter().sum::<usize>() + running.iter().sum::<usize>(),
        AtomicOrdering::Relaxed,
    );
    let load = QueueLoad::new(Arc::clone(&dispatch), width, budget);
    (load, dispatch)
}

/// Little's law over the gauges the pool already keeps: work ahead, divided by how much of
/// it runs at once, times what one job costs.
#[test]
fn the_predicted_wait_is_the_backlog_divided_by_how_much_runs_at_once() {
    // Width 4, so four jobs can be in service at once.
    let (load, dispatch) = queue_load_with(&[0, 0], &[2, 2], 4, Some(Duration::from_secs(1)));
    dispatch.record_service(OpClass::Read, Duration::from_millis(100));

    // Exactly full and nothing queued: an arrival waits for the next slot, not a round.
    assert_eq!(load.depth(), 4);
    assert_eq!(load.predicted_wait(), Duration::ZERO);

    // One full round of work ahead of the arrival.
    let (load, dispatch) = queue_load_with(&[2, 2], &[2, 2], 4, Some(Duration::from_secs(1)));
    dispatch.record_service(OpClass::Read, Duration::from_millis(100));
    assert_eq!(load.depth(), 8);
    assert_eq!(load.predicted_wait(), Duration::from_millis(100));

    // Three rounds ahead. This is the number the semaphore cannot see: the same 16
    // requests are 16 permits either way, but only one of the two says 300ms.
    let (load, dispatch) = queue_load_with(&[6, 6], &[2, 2], 4, Some(Duration::from_secs(1)));
    dispatch.record_service(OpClass::Read, Duration::from_millis(100));
    assert_eq!(load.depth(), 16);
    assert_eq!(load.predicted_wait(), Duration::from_millis(300));
}

/// A partly-filled round still has to finish before the next one starts, so the arithmetic
/// rounds up. Rounding down would predict zero wait for a backlog that plainly has one.
#[test]
fn a_partly_filled_round_still_counts_as_a_round() {
    let (load, dispatch) = queue_load_with(&[1, 0], &[2, 2], 4, Some(Duration::from_secs(1)));
    dispatch.record_service(OpClass::Read, Duration::from_millis(100));
    assert_eq!(load.depth(), 5);
    assert_eq!(load.predicted_wait(), Duration::from_millis(100));
}

/// The invariant that keeps this gate from becoming the failure it prevents.
///
/// The estimate is only ever updated by jobs that complete. A gate that can refuse an
/// arrival into a pool with a free slot can therefore stop every job, stop every sample,
/// and go on refusing forever against a number nothing will correct. F7's own reserve had
/// this exact shape before it was capped; this is the same mistake one layer out, and it
/// is ruled out by construction rather than by the estimate happening to stay small.
#[test]
fn a_pool_with_a_free_slot_admits_whatever_the_estimate_says() {
    let budget = Duration::from_millis(100);
    // Width 8, only 7 jobs anywhere in the pool — one slot free.
    let (load, dispatch) = queue_load_with(&[3, 0], &[2, 2], 8, Some(budget));
    // An estimate hundreds of times the budget, which is what a lowered timeout or a very
    // slow index produces.
    dispatch.record_service(OpClass::Read, Duration::from_secs(30));

    assert!(load.depth() < 8);
    assert_eq!(
        load.would_refuse(OpClass::Any),
        None,
        "a pool with a free slot must admit, or nothing ever completes to correct the estimate"
    );
}

/// The gate itself: a backlog that cannot clear inside the budget is refused before it is
/// queued, and the refusal is counted where an operator can read it.
#[test]
fn a_backlog_that_cannot_clear_in_time_is_refused_at_admission() {
    let budget = Duration::from_secs(1);
    // Width 4 with 16 jobs in the pool — three rounds ahead.
    let (load, dispatch) = queue_load_with(&[6, 6], &[2, 2], 4, Some(budget));
    dispatch.record_service(OpClass::Read, Duration::from_millis(400));

    // 3 rounds x 400ms predicted, plus the 500ms reserve (2x400ms capped at half the
    // budget), against a 1s budget.
    let predicted = load
        .would_refuse(OpClass::Any)
        .expect("this backlog cannot be served in time");
    assert_eq!(predicted, Duration::from_millis(1200));

    assert_eq!(
        dispatch.refused_at_admission.load(AtomicOrdering::Relaxed),
        0
    );
    let err = load.refuse(predicted);
    assert_eq!(
        dispatch.refused_at_admission.load(AtomicOrdering::Relaxed),
        1
    );
    assert!(matches!(
        err,
        OrchestratorError::Overloaded {
            predicted_wait_ms: 1200,
            budget_ms: 1000
        }
    ));

    // And a backlog that *can* clear is admitted: the gate is about the deadline, not
    // about the queue being non-empty.
    let (load, dispatch) = queue_load_with(&[1, 1], &[2, 2], 4, Some(budget));
    dispatch.record_service(OpClass::Read, Duration::from_millis(50));
    assert_eq!(load.would_refuse(OpClass::Any), None);
}

/// A refusal at the door is the same `503` the semaphore already answers, not a `500` and
/// not the `408` the timeout used to produce. Nothing about the request is wrong.
#[test]
fn an_admission_refusal_is_retryable_rather_than_a_fault() {
    let err = OrchestratorError::Overloaded {
        predicted_wait_ms: 1200,
        budget_ms: 1000,
    };
    assert!(matches!(err.verdict(), RemoteVerdict::Unavailable));
    assert!(
        err.to_string().contains("1200ms backlog"),
        "the refusal should say what it predicted: {err}"
    );
}

/// No budget is no deadline to miss, so there is nothing to predict against and the gate
/// stays out of the way — the same shape as the dequeue check without a budget.
#[test]
fn without_a_budget_nothing_is_refused_at_admission() {
    let (load, dispatch) = queue_load_with(&[500, 500], &[2, 2], 4, None);
    dispatch.record_service(OpClass::Read, Duration::from_secs(30));
    assert_eq!(load.would_refuse(OpClass::Any), None);
    assert_eq!(load.budget(), None);
}

/// The gate measures the request's *remaining* budget, not the configured one: time the
/// request already spent being received, parsed and routed is budget it no longer has.
/// A backlog that fits a fresh 1s budget is refused by a request that arrived 800ms ago —
/// the case deadline propagation exists for.
#[tokio::test]
async fn spent_budget_counts_against_the_request_not_just_the_queue_wait() {
    let budget = Duration::from_secs(1);
    // One round of 400ms work ahead: predicted 400ms + 500ms reserve (2x400ms capped at
    // half the remaining budget) — admitted against a full second, refused against the
    // ~200ms a nearly-spent request actually has.
    let (load, dispatch) = queue_load_with(&[2, 2], &[2, 2], 4, Some(budget));
    dispatch.record_service(OpClass::Read, Duration::from_millis(400));

    assert_eq!(
        load.would_refuse(OpClass::Any),
        None,
        "outside a request scope the whole budget remains, and this backlog fits"
    );

    let refused = REQUEST_STARTED_AT
        .scope(Instant::now() - Duration::from_millis(800), async {
            load.would_refuse(OpClass::Any)
        })
        .await;
    assert_eq!(
        refused,
        Some(Duration::from_millis(400)),
        "200ms left of a 1s budget cannot cover a 400ms backlog plus the reserve"
    );
}

/// A class with no samples of its own reserves against the blend, not zero: a node that
/// has only ever served searches still knows what *a* job costs when the first write
/// arrives.
#[test]
fn a_class_with_no_samples_reserves_against_the_blend() {
    let budget = Duration::from_secs(10);
    let stats = DispatchCounters::default();
    stats.record_service(OpClass::Read, Duration::from_millis(100));

    assert_eq!(
        stats.service_reserve_for(OpClass::Write, budget),
        Duration::from_millis(200),
        "no write samples yet, so the write reserve reads the blended estimate"
    );
    // Once writes have their own history, theirs is the one used.
    stats.record_service(OpClass::Write, Duration::from_millis(900));
    let reserve = stats.service_reserve_for(OpClass::Write, budget);
    assert!(
        reserve > Duration::from_millis(200),
        "a write estimate exists now; the reserve must track it, got {reserve:?}"
    );
}

/// A runner that holds each operation for `hold` and records the high-water mark of how
/// many were running at once. That mark is the whole subject of per-worker concurrency
/// and is not observable from outside the loop any other way.
fn recording_runner(
    hold: Duration,
    live: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
) -> impl Fn(Box<ClientOp>, Option<Uuid>) -> TestOp + Clone {
    move |_op, _shard| {
        let live = Arc::clone(&live);
        let peak = Arc::clone(&peak);
        Box::pin(async move {
            let now = live.fetch_add(1, AtomicOrdering::Relaxed) + 1;
            peak.fetch_max(now, AtomicOrdering::Relaxed);
            tokio::time::sleep(hold).await;
            live.fetch_sub(1, AtomicOrdering::Relaxed);
            WorkerOutcome::Done(Ok(json!({"ok": true})))
        })
    }
}

/// A runner whose writer work never returns while everything else answers at once: a shard
/// writer that has stopped, seen from the worker pool.
fn stalled_writer_runner() -> impl Fn(Box<ClientOp>, Option<Uuid>) -> TestOp + Clone {
    move |op, _shard| {
        Box::pin(async move {
            if is_writer_work(&op) {
                std::future::pending::<WorkerOutcome>().await
            } else {
                WorkerOutcome::Done(Ok(json!({"ok": true})))
            }
        })
    }
}

async fn submit_op(
    tx: &WorkerLane,
    op: Box<ClientOp>,
) -> tokio::sync::oneshot::Receiver<WorkerOutcome> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    tx.send(OrchestratorJob::Execute {
        arrived_at: Instant::now(),
        op,
        affinity_shard: None,
        reply,
    })
    .await
    .expect("the worker channel is open");
    answer
}

/// However many writes a worker has set aside, it goes on taking reads. With one queue for
/// both kinds, a worker holding its limit of set-aside writes stopped taking jobs at all, and
/// the search queued behind them waited for a writer it never needed: at a width of four,
/// three writes running and eight set aside were enough.
#[tokio::test]
async fn reads_are_served_however_many_writes_are_set_aside() {
    let (tx, rx) = worker_channel(64);
    tokio::spawn(orchestrator_worker_loop(
        rx,
        stalled_writer_runner(),
        0,
        None,
        4,
        None,
        None,
    ));
    // Three run, eight are set aside — the limit — and the rest stay in the write queue.
    let mut writes = Vec::new();
    for _ in 0..40 {
        writes.push(submit_op(&tx, writer_op()).await);
    }
    for _ in 0..5 {
        let answer = submit_op(&tx, placeholder_op()).await;
        let served = tokio::time::timeout(Duration::from_secs(2), answer).await;
        assert!(
            matches!(served, Ok(Ok(WorkerOutcome::Done(Ok(_))))),
            "a search behind stalled writes is served"
        );
    }
    drop(writes);
}

/// A full write queue refuses writes and leaves the read queue open.
#[tokio::test]
async fn a_full_write_queue_does_not_refuse_reads() {
    let (tx, _rx) = worker_channel(2);
    let job = |op: Box<ClientOp>| OrchestratorJob::Execute {
        arrived_at: Instant::now(),
        op,
        affinity_shard: None,
        reply: tokio::sync::oneshot::channel().0,
    };
    tx.try_send(job(writer_op())).expect("first write");
    tx.try_send(job(writer_op())).expect("second write");
    assert!(matches!(
        tx.try_send(job(writer_op())),
        Err(mpsc::error::TrySendError::Full(_))
    ));
    tx.try_send(job(placeholder_op()))
        .expect("a read still has its queue");
}

/// What a node refuses requests by is what its workers hold, however fast they are. Counted after
/// it was sent, a job done first was taken off a count that did not have it yet, and the count
/// stood one too high for good.
#[test]
fn a_job_done_before_its_sender_looks_again_is_not_counted_for_good() {
    let (lane, mut inbox) = worker_channel(16);
    let dispatch = Arc::new(DispatchCounters::default());
    let counters = Arc::new(WorkerCounters::default());
    let pool = OrchestratorWorkerTx::new_with_stats(
        vec![lane],
        Arc::new(vec![Arc::clone(&counters)]),
        Arc::clone(&dispatch),
        16,
        false,
        false,
        CoreLayout::detect(),
        Arc::new(ArcSwap::from_pointee(ShardPlacement::default())),
        None,
    );
    let job = || OrchestratorJob::Execute {
        arrived_at: Instant::now(),
        op: placeholder_op(),
        affinity_shard: None,
        reply: tokio::sync::oneshot::channel().0,
    };
    let held = || {
        (
            dispatch.outstanding.load(AtomicOrdering::Relaxed),
            counters.queue_depth.load(AtomicOrdering::Relaxed),
        )
    };

    // One nobody could take is not held.
    for _ in 0..16 {
        pool.try_send(job()).expect("room in the queue");
    }
    assert!(pool.try_send(job()).is_err(), "the queue is full");
    assert_eq!(held(), (16, 16));

    const JOBS: usize = 20_000;
    std::thread::scope(|threads| {
        let (dispatch, counters) = (&dispatch, &counters);
        threads.spawn(move || {
            for _ in 0..JOBS + 16 {
                while inbox.reads.try_recv().is_err() {
                    std::hint::spin_loop();
                }
                counters.queue_depth.fetch_sub(1, AtomicOrdering::Relaxed);
                dispatch.job_left_pool();
            }
        });
        for _ in 0..JOBS {
            while pool.try_send(job()).is_err() {
                std::hint::spin_loop();
            }
        }
    });
    assert_eq!(held(), (0, 0));
}

/// A job the worker took but never started is answered at shutdown, and the answer says it
/// did not run. Dropped, it reached its caller as a closed channel, which reads as "may have
/// run" — true of a job that started, not of these.
#[tokio::test]
async fn jobs_never_started_are_refused_at_worker_shutdown() {
    let (tx, rx) = worker_channel(64);
    tokio::spawn(orchestrator_worker_loop(
        rx,
        stalled_writer_runner(),
        0,
        None,
        4,
        None,
        None,
    ));
    // Width 4 runs three writes; the other three are set aside.
    let mut answers = Vec::new();
    for _ in 0..6 {
        answers.push(submit_op(&tx, writer_op()).await);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    tx.send(OrchestratorJob::Shutdown).await.expect("shutdown");
    // Queued behind the shutdown: never taken off the channel at all.
    let behind = tokio::sync::oneshot::channel();
    let queued = tx
        .send(OrchestratorJob::Execute {
            arrived_at: Instant::now(),
            op: writer_op(),
            affinity_shard: None,
            reply: behind.0,
        })
        .await;

    let mut refused = 0;
    for answer in answers.drain(3..) {
        match tokio::time::timeout(Duration::from_secs(2), answer).await {
            Ok(Ok(WorkerOutcome::Done(Err(OrchestratorError::NotReady(_))))) => refused += 1,
            Ok(Ok(_)) => panic!("a job that never started was answered as if it ran"),
            Ok(Err(_)) => panic!("a job that never started was dropped without an answer"),
            Err(_) => panic!("a job that never started was left waiting"),
        }
    }
    assert_eq!(refused, 3);
    if queued.is_ok() {
        let answer = tokio::time::timeout(Duration::from_secs(2), behind.1)
            .await
            .expect("answered");
        assert!(matches!(
            answer,
            Ok(WorkerOutcome::Done(Err(OrchestratorError::NotReady(_))))
        ));
    }
}

/// waited for a writer it never needed. Reads are served past them.
#[tokio::test]
async fn reads_are_served_while_writes_wait_for_a_stalled_writer() {
    let (tx, rx) = worker_channel(64);
    tokio::spawn(orchestrator_worker_loop(
        rx,
        stalled_writer_runner(),
        0,
        None,
        4,
        None,
        None,
    ));

    // More writes than the worker has slots, all of them stuck.
    let mut writes = Vec::new();
    for _ in 0..10 {
        writes.push(submit_op(&tx, writer_op()).await);
    }
    // Searches arrive behind every one of them.
    for n in 0..20 {
        let answer = submit_op(&tx, placeholder_op()).await;
        let served = tokio::time::timeout(Duration::from_secs(2), answer)
            .await
            .unwrap_or_else(|_| panic!("search {n} waited behind a stalled write"));
        assert!(matches!(served, Ok(WorkerOutcome::Done(Ok(_)))));
    }
    drop(writes);
}

/// The slots left to reads: writer work never holds the whole width, whatever is queued.
#[tokio::test]
async fn writer_work_never_holds_the_whole_width() {
    let (tx, rx) = worker_channel(64);
    let writing = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let runner = {
        let (writing, peak) = (Arc::clone(&writing), Arc::clone(&peak));
        move |op: Box<ClientOp>, _shard: Option<Uuid>| -> TestOp {
            let (writing, peak) = (Arc::clone(&writing), Arc::clone(&peak));
            Box::pin(async move {
                if is_writer_work(&op) {
                    let now = writing.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                    peak.fetch_max(now, AtomicOrdering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    writing.fetch_sub(1, AtomicOrdering::SeqCst);
                }
                WorkerOutcome::Done(Ok(json!({"ok": true})))
            })
        }
    };
    tokio::spawn(orchestrator_worker_loop(rx, runner, 0, None, 4, None, None));

    let mut answers = Vec::new();
    for _ in 0..24 {
        answers.push(submit_op(&tx, writer_op()).await);
    }
    for answer in answers {
        answer.await.expect("every write is answered eventually");
    }
    assert_eq!(
        peak.load(AtomicOrdering::SeqCst),
        writer_slot_cap(4),
        "writes use every slot they are given and no more"
    );
    assert_eq!(writer_slot_cap(4), 3);
    assert_eq!(writer_slot_cap(8), 6);
    assert_eq!(
        writer_slot_cap(1),
        1,
        "a width of one has nothing to reserve"
    );
}

/// Waiting does not suspend the budget: a write parked behind a stalled writer is refused at
/// its deadline, with the read-side error a client already handles, rather than held until
/// something else happens to finish.
#[tokio::test]
async fn a_parked_write_is_refused_at_its_deadline() {
    let (tx, rx) = worker_channel(64);
    let stats = Arc::new(DispatchCounters::default());
    tokio::spawn(orchestrator_worker_loop(
        rx,
        stalled_writer_runner(),
        0,
        None,
        4,
        Some(Duration::from_millis(200)),
        Some(Arc::clone(&stats)),
    ));
    let mut writes = Vec::new();
    for _ in 0..6 {
        writes.push(submit_op(&tx, writer_op()).await);
    }
    // The last three could not start. Each is answered at its deadline, and the first three,
    // which did start, are left to the liveness cap.
    for late in writes.drain(3..) {
        match tokio::time::timeout(Duration::from_secs(2), late).await {
            Ok(Ok(WorkerOutcome::Done(Err(OrchestratorError::ReadDeadlineExpired { .. })))) => {}
            _ => panic!("a parked write must be refused at its deadline"),
        }
    }
    assert_eq!(stats.abandoned.load(AtomicOrdering::Relaxed), 3);
}

/// Writes still start in the order they arrived: setting them aside does not reorder them.
#[tokio::test]
async fn parked_writes_start_in_arrival_order() {
    let (tx, rx) = worker_channel(64);
    let started = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let runner = {
        let started = Arc::clone(&started);
        move |op: Box<ClientOp>, _shard: Option<Uuid>| -> TestOp {
            let started = Arc::clone(&started);
            Box::pin(async move {
                if let ClientOp::Write { id, .. } = &*op {
                    started.lock().expect("lock").push(id.clone());
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                WorkerOutcome::Done(Ok(json!({"ok": true})))
            })
        }
    };
    tokio::spawn(orchestrator_worker_loop(rx, runner, 0, None, 4, None, None));

    let mut answers = Vec::new();
    for n in 0..12 {
        let mut op = writer_op();
        if let ClientOp::Write { id, .. } = &mut *op {
            *id = format!("{n:02}");
        }
        answers.push(submit_op(&tx, op).await);
    }
    for answer in answers {
        answer.await.expect("answered");
    }
    let order = started.lock().expect("lock").clone();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(order, sorted, "writes began out of order: {order:?}");
    assert_eq!(order.len(), 12);
}

/// A runner whose operation never returns, for the two properties that are only observable
/// when one does not.
fn parking_runner() -> impl Fn(Box<ClientOp>, Option<Uuid>) -> TestOp + Clone {
    move |_op, _shard| Box::pin(async move { std::future::pending::<WorkerOutcome>().await })
}

async fn submit_aged(
    tx: &WorkerLane,
    age: Duration,
) -> tokio::sync::oneshot::Receiver<WorkerOutcome> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    tx.send(OrchestratorJob::Execute {
        arrived_at: Instant::now() - age,
        op: placeholder_op(),
        affinity_shard: None,
        reply,
    })
    .await
    .expect("the worker channel is open");
    answer
}

/// An operation that never returns costs one slot, not the pool.
///
/// This is [OB14]'s shape reduced to its mechanism. There, four writer threads deadlocked and
/// every request behind them parked; each one kept its `in_flight` count, its `outstanding`
/// count and its semaphore permit, because all three were released by statements at the tail of
/// a task that never reached its tail. At the width the pool was gone — searches, metadata reads
/// and the node's own health probe with it.
///
/// Two guarantees are asserted together because either alone is worthless. The gauges must come
/// back, so the admission gate is predicting against a number that means something; and the
/// worker must serve the next job, so the pool is genuinely usable rather than merely
/// well-reported.
///
/// [OB14]: the shard-writer deadlock found by the first M6 arm, 2026-09-25.
#[tokio::test]
async fn an_operation_that_never_returns_costs_one_slot_not_the_pool() {
    let (tx, rx) = worker_channel(8);
    let stats = Arc::new(DispatchCounters::default());
    let counters = Arc::new(WorkerCounters::default());
    // Small, so twenty budgets is a wall-clock fraction of a second.
    let budget = Duration::from_millis(20);

    tokio::spawn(orchestrator_worker_loop(
        rx,
        parking_runner(),
        0,
        Some(Arc::clone(&counters)),
        2, // width 2, so two parked jobs would have been the whole pool
        Some(budget),
        Some(Arc::clone(&stats)),
    ));

    // Fill the width with operations that will never return.
    stats.outstanding.fetch_add(2, AtomicOrdering::Relaxed);
    let first = submit_aged(&tx, Duration::ZERO).await;
    let second = submit_aged(&tx, Duration::ZERO).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        counters.in_flight.load(AtomicOrdering::Relaxed),
        2,
        "both jobs should be running"
    );

    // Past the liveness cap — twenty budgets, so a second here against 50ms — the slots are
    // reclaimed and both callers are answered rather than left hanging.
    tokio::time::sleep(budget * WORKER_LIVENESS_MULTIPLE + Duration::from_millis(50)).await;

    // Awaited against a deadline, not bare: without the cap these never resolve, and a test
    // that hangs reports nothing. The regression has to be a failure, not a stall.
    for answer in [first, second] {
        match tokio::time::timeout(Duration::from_millis(500), answer).await {
            // Unconfirmed, not failed: an abandoned job may still finish.
            Ok(Ok(WorkerOutcome::Done(Err(OrchestratorError::Unanswered { .. })))) => {}
            Ok(Ok(_)) => panic!("a job past the liveness cap must answer unconfirmed"),
            Ok(Err(_)) => panic!("a job past the liveness cap dropped its reply channel"),
            Err(_) => panic!(
                "a parked job was never answered — its slot is still held and the pool is short one"
            ),
        }
    }
    assert_eq!(
        counters.in_flight.load(AtomicOrdering::Relaxed),
        0,
        "in_flight must return to zero — this is the gauge OB14 left permanently inflated"
    );
    assert_eq!(
        stats.outstanding.load(AtomicOrdering::Relaxed),
        0,
        "outstanding is what the admission gate predicts against, so it must return too"
    );
    assert_eq!(
        stats.jobs_dropped.load(AtomicOrdering::Relaxed),
        2,
        "a job that left without answering has to be counted, or the next leak is silent too"
    );
    assert_eq!(
        counters.jobs_completed.load(AtomicOrdering::Relaxed),
        0,
        "nothing answered, so nothing may be tallied as completed"
    );

    // The pool is usable, which is the claim that matters.
    stats.outstanding.fetch_add(1, AtomicOrdering::Relaxed);
    let (reply, answer) = tokio::sync::oneshot::channel();
    tx.send(OrchestratorJob::Execute {
        arrived_at: Instant::now(),
        op: placeholder_op(),
        affinity_shard: None,
        reply,
    })
    .await
    .expect("the worker channel is open");
    drop(answer);
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        counters.in_flight.load(AtomicOrdering::Relaxed),
        1,
        "the worker has to accept new work after reclaiming the parked slots"
    );
}

/// A stale job is shed even when every permit is held.
///
/// The loop used to acquire a permit and *then* receive, so a pool whose width was held could
/// not reach the deadline comparison at all — the guard that sheds stale work was unreachable in
/// exactly the state it exists for. OB14 measured the consequence: `abandoned` stayed at 0
/// through arms where every job waited seconds against a one-second budget, while the queue grew
/// without bound behind permits nothing would return.
///
/// Receiving first and checking before the wait also means a job that is already dead never
/// occupies a slot a live job could have used.
#[tokio::test]
async fn a_stale_job_is_shed_even_when_every_permit_is_held() {
    let (tx, rx) = worker_channel(8);
    let stats = Arc::new(DispatchCounters::default());
    // Deliberately long enough that the liveness cap — twenty budgets, so four seconds here —
    // cannot fire inside this test. Otherwise the cap would release the parked job's permit and
    // the shed would happen for the wrong reason, which is exactly what an earlier draft of this
    // test measured: it passed against the old ordering because the cap masked it.
    let budget = Duration::from_millis(200);

    tokio::spawn(orchestrator_worker_loop(
        rx,
        parking_runner(),
        0,
        None,
        1, // width 1: one parked job is the whole pool
        Some(budget),
        Some(Arc::clone(&stats)),
    ));

    // Take the only permit with an operation that will not give it back.
    stats.outstanding.fetch_add(1, AtomicOrdering::Relaxed);
    let _parked = submit_aged(&tx, Duration::ZERO).await;
    tokio::time::sleep(Duration::from_millis(5)).await;

    // A job that arrived long before its budget allowed. With the width held, the old order
    // never looked at it.
    stats.outstanding.fetch_add(1, AtomicOrdering::Relaxed);
    let stale = submit_aged(&tx, Duration::from_secs(5)).await;

    match tokio::time::timeout(Duration::from_millis(500), stale).await {
        Ok(Ok(WorkerOutcome::Done(Err(OrchestratorError::ReadDeadlineExpired {
            waited_ms,
            budget_ms,
        })))) => {
            assert!(waited_ms >= 5_000, "got {waited_ms}ms");
            assert_eq!(budget_ms, 200);
        }
        Ok(Ok(_)) => panic!("expected the stale job to be shed, got an answer"),
        Ok(Err(_)) => panic!("the stale job's reply channel was dropped"),
        Err(_) => panic!("the stale job was never answered, so it was never shed"),
    }
    assert_eq!(
        stats.abandoned.load(AtomicOrdering::Relaxed),
        1,
        "the shed has to be counted; a silent one reads as an idle node"
    );
}

async fn submit(tx: &WorkerLane) -> tokio::sync::oneshot::Receiver<WorkerOutcome> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    tx.send(OrchestratorJob::Execute {
        arrived_at: Instant::now(),
        op: placeholder_op(),
        affinity_shard: None,
        reply,
    })
    .await
    .expect("the worker channel is open");
    answer
}

/// The point of the whole change: a worker carries several operations at once. The loop
/// used to await `execute` inline, which pinned this peak at 1 however many jobs were
/// queued — and that, not thread placement, is what made shard-affine dispatch a
/// measured 13-20% write regression, because enabling it halves `worker_count`.
#[tokio::test]
async fn a_worker_runs_several_operations_at_once() {
    let (tx, rx) = worker_channel(16);
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    tokio::spawn(orchestrator_worker_loop(
        rx,
        recording_runner(
            Duration::from_millis(50),
            Arc::clone(&live),
            Arc::clone(&peak),
        ),
        0,
        None,
        4,
        None,
        None,
    ));

    let mut answers = Vec::new();
    for _ in 0..4 {
        answers.push(submit(&tx).await);
    }
    for answer in answers {
        answer.await.expect("every operation is answered");
    }

    assert_eq!(
        peak.load(AtomicOrdering::Relaxed),
        4,
        "four jobs and a width of four should have overlapped; a peak of 1 means the \
             loop went back to awaiting each operation inline"
    );
}

/// The other half of the contract. Width is an admission limit, not a suggestion: past
/// the point where every shard writer already has work queued, more in-flight operations
/// only move the queue from the channel into memory.
#[tokio::test]
async fn a_worker_never_exceeds_its_width() {
    let (tx, rx) = worker_channel(16);
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    tokio::spawn(orchestrator_worker_loop(
        rx,
        recording_runner(
            Duration::from_millis(20),
            Arc::clone(&live),
            Arc::clone(&peak),
        ),
        0,
        None,
        2,
        None,
        None,
    ));

    let mut answers = Vec::new();
    for _ in 0..8 {
        answers.push(submit(&tx).await);
    }
    for answer in answers {
        answer.await.expect("every operation is answered");
    }

    assert_eq!(
        peak.load(AtomicOrdering::Relaxed),
        2,
        "a width of two must never run three at once"
    );
}

/// Shutdown must answer what it already accepted.
///
/// This mirrors the pinned path deliberately: there the loop is the argument to
/// `block_on` on the worker's own `current_thread` runtime, so *returning* from it drops
/// that runtime and cancels every task still on it. Operations run as spawned tasks now,
/// so without the drain a shutdown mid-flight abandons accepted writes and hands their
/// callers a dropped channel instead of an answer. A plain `#[tokio::test]` would not
/// catch it — the test runtime outlives the loop and the tasks would finish anyway.
#[test]
fn shutdown_answers_operations_it_already_accepted() {
    let (tx, rx) = worker_channel(16);

    // The first operation is quick and the rest are slow, so the loop is guaranteed to
    // read `Shutdown` — which needs a freed permit — while three are still running. With
    // one uniform duration the whole batch finishes together and the test proves nothing.
    let seq = Arc::new(AtomicUsize::new(0));
    let runner = move |_op: Box<ClientOp>, _shard: Option<Uuid>| -> TestOp {
        let nth = seq.fetch_add(1, AtomicOrdering::Relaxed);
        Box::pin(async move {
            let hold = if nth == 0 { 10 } else { 200 };
            tokio::time::sleep(Duration::from_millis(hold)).await;
            WorkerOutcome::Done(Ok(json!({"nth": nth})))
        })
    };

    let worker = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("worker runtime");
        rt.block_on(orchestrator_worker_loop(rx, runner, 0, None, 4, None, None));
    });

    let mut answers = Vec::new();
    for _ in 0..4 {
        let (reply, answer) = tokio::sync::oneshot::channel();
        tx.blocking_send(OrchestratorJob::Execute {
            arrived_at: Instant::now(),
            op: placeholder_op(),
            affinity_shard: None,
            reply,
        })
        .expect("the worker channel is open");
        answers.push(answer);
    }
    tx.blocking_send(OrchestratorJob::Shutdown)
        .expect("the worker channel is open");
    drop(tx);

    worker.join().expect("the worker thread exits cleanly");

    for (nth, answer) in answers.into_iter().enumerate() {
        assert!(
            answer.blocking_recv().is_ok(),
            "operation {nth} was accepted and then abandoned at shutdown"
        );
    }
}

/// The defect that made shard-affine dispatch worth avoiding: `xxh3(shard) % workers`
/// draws from a domain smaller than the pool, so most workers never see a write. With
/// the shipped defaults — 4 shards, 8 workers — a measured run reached 3 of 8. Ordinals
/// reach every worker up to the shard count, which is the real ceiling: one writer
/// thread per shard serialises that shard's writes regardless.
#[test]
fn every_shard_gets_its_own_worker_until_the_pool_runs_out() {
    let mut placement = ShardPlacement::default();
    let layout = CoreLayout::detect();
    let shards: Vec<Uuid> = (0..4).map(|_| Uuid::new_v4()).collect();
    for &shard in &shards {
        placement.assign(shard, &layout, false);
    }

    let workers = 8;
    let assigned: HashSet<usize> = shards
        .iter()
        .map(|shard| placement.ordinal(shard).unwrap() % workers)
        .collect();

    assert_eq!(
        assigned.len(),
        shards.len(),
        "four shards must reach four distinct workers, not collide onto fewer"
    );
}

/// More shards than workers is the normal steady state; they have to wrap evenly rather
/// than pile onto one worker.
#[test]
fn shards_past_the_worker_count_wrap_evenly() {
    let mut placement = ShardPlacement::default();
    let layout = CoreLayout::detect();
    let shards: Vec<Uuid> = (0..16).map(|_| Uuid::new_v4()).collect();
    for &shard in &shards {
        placement.assign(shard, &layout, false);
    }

    let workers = 8;
    let mut per_worker = vec![0usize; workers];
    for shard in &shards {
        per_worker[placement.ordinal(shard).unwrap() % workers] += 1;
    }

    assert!(
        per_worker.iter().all(|count| *count == 2),
        "16 shards over 8 workers should be 2 each, got {per_worker:?}"
    );
}

/// A writer thread pins itself using the ordinal it was given at startup and cannot be
/// re-pinned afterwards. Assigning ordinals from a set that gets re-sorted on every
/// membership change would strand those threads, so an ordinal is fixed for the process.
#[test]
fn an_ordinal_survives_later_shards_arriving() {
    let mut placement = ShardPlacement::default();
    let layout = CoreLayout::detect();
    let first = Uuid::new_v4();
    let ordinal = placement.assign(first, &layout, false).ordinal;

    for _ in 0..5 {
        placement.assign(Uuid::new_v4(), &layout, false);
    }
    // A shard that starts twice — a restarted actor, a repeated registration — keeps the
    // core its writer already pinned to.
    assert_eq!(placement.assign(first, &layout, false).ordinal, ordinal);
    assert_eq!(placement.ordinal(&first), Some(ordinal));
}

/// Local routing reads this to skip the coordinator, so a shard that is not ours must
/// never look like one that is — including a shard that got an ordinal on its way to
/// starting and then failed to hydrate. Routing writes at it would send them to a shard
/// this node cannot serve, where the coordinator would have found the real owner.
#[test]
fn placement_claims_only_shards_that_actually_started() {
    let mut placement = ShardPlacement::default();
    let layout = CoreLayout::detect();
    let serving = Uuid::new_v4();
    let failed_to_hydrate = Uuid::new_v4();

    placement.assign(serving, &layout, false);
    placement.activate(serving);
    placement.assign(failed_to_hydrate, &layout, false);

    assert!(placement.is_local(&serving));
    assert!(
        !placement.is_local(&failed_to_hydrate),
        "an ordinal is not a claim; only a started shard is"
    );
    assert!(!placement.is_local(&Uuid::new_v4()));
    assert!(
        placement.ordinal(&failed_to_hydrate).is_some(),
        "the ordinal is still spent — reusing it would move a live writer's core"
    );
}

/// Asking for a core is not the same as getting one — `set_for_current` is a no-op on
/// macOS and can be refused by a cpuset on Linux. The report used to show the request as
/// though it were the result, which made it useless as evidence for exactly the thing it
/// exists to show.
#[test]
fn a_requested_core_is_not_reported_as_a_taken_one() {
    let mut placement = ShardPlacement::default();
    let layout = CoreLayout::detect();
    let shard = Uuid::new_v4();

    let slot = placement.assign(shard, &layout, true);
    placement.activate(shard);

    let before = &placement.report()[0];
    assert_eq!(
        before.core_id, None,
        "nothing has pinned yet, so no core is taken"
    );
    if layout.pinning_available() {
        assert!(
            before.target_core_id.is_some(),
            "but one was requested, and that has to be visible too"
        );
    }

    // Stand in for the writer thread reporting success.
    slot.pinned_core.store(3, AtomicOrdering::Relaxed);

    let after = &placement.report()[0];
    assert_eq!(after.core_id, Some(3));
    assert!(after.serving);
}

/// A shard that never started still holds its ordinal, and the report has to say so
/// rather than quietly omitting it — an unexplained gap in the ordinals is exactly the
/// kind of thing an operator needs to see.
#[test]
fn the_report_shows_a_shard_that_holds_an_ordinal_without_serving() {
    let mut placement = ShardPlacement::default();
    let layout = CoreLayout::detect();
    let serving = Uuid::new_v4();
    let stalled = Uuid::new_v4();

    placement.assign(serving, &layout, true);
    placement.activate(serving);
    placement.assign(stalled, &layout, true);

    let report = placement.report();
    assert_eq!(report.len(), 2, "both shards appear");
    assert_eq!(report[0].ordinal, 0, "report is ordered by ordinal");
    assert_eq!(report[1].ordinal, 1);
    assert!(report[0].serving);
    assert!(!report[1].serving);
}

/// Pinning off means no core was requested, so nothing should imply one was.
#[test]
fn no_core_is_requested_when_pinning_is_off() {
    let mut placement = ShardPlacement::default();
    let shard = Uuid::new_v4();
    placement.assign(shard, &CoreLayout::detect(), false);

    let report = placement.report();
    assert_eq!(report[0].target_core_id, None);
    assert_eq!(report[0].core_id, None);
}

/// A quota-limited process sees more cores than it may use. Placing threads across cores
/// the scheduler will not schedule spreads the work without spreading the CPU, and it is
/// how worker and writer placement stopped agreeing in the first place.
#[test]
fn the_core_layout_never_exceeds_the_cpu_budget() {
    let layout = CoreLayout::detect();

    assert!(layout.budget() >= 1);
    assert!(
        layout.cores.len() <= layout.budget(),
        "pinnable cores ({}) must not exceed the budget ({})",
        layout.cores.len(),
        layout.budget()
    );
    if layout.pinning_available() {
        // Ordinals past the end wrap rather than falling off it.
        assert!(layout.core_for(layout.cores.len() * 3 + 1).is_some());
    } else {
        assert!(layout.core_for(0).is_none());
    }
}

/// The identifier travels under the shadow name on the way out, so a projection naming `id`
/// has to be rewritten to that name before it is applied. The rewrite is the only crossing
/// point between the two names on read, and it has to hold for both directions of the
/// mapping: `id` becomes the shadow name, the shadow name is left alone, and unrelated
/// fields pass through untouched. On a plain index the rewrite is identity, so the helper
/// is a no-op there.
#[test]
fn normalize_projection_fields_rewrites_id_to_the_shadow_name() {
    let mut shadow = IndexSchema::default();
    shadow.add_shadow_field("sha1".to_string(), TantivyFieldType::String);
    shadow.fields.insert(
        "title".to_string(),
        FieldDef::new("title".to_string(), TantivyFieldType::String),
    );

    assert_eq!(
        normalize_projection_fields(&shadow, &["id".to_string(), "title".to_string()]),
        vec!["sha1".to_string(), "title".to_string()],
        "`id` is rewritten to the shadow name; other fields are left alone"
    );
    assert_eq!(
        normalize_projection_fields(&shadow, &["sha1".to_string()]),
        vec!["sha1".to_string()],
        "the shadow name is already the name hits carry, so it is a no-op"
    );
    assert_eq!(
        normalize_projection_fields(&shadow, &[]),
        Vec::<String>::new(),
        "an empty projection stays empty"
    );

    let plain = IndexSchema::default();
    assert_eq!(
        normalize_projection_fields(&plain, &["id".to_string(), "title".to_string()]),
        vec!["id".to_string(), "title".to_string()],
        "on a plain index the key is `id`, so the rewrite is identity"
    );
}

/// A metadata op the pool has no answer for must be handed to the actor rather than
/// answered with an error — the same contract. `GetIdentity` and the index listing are
/// metadata the pool *does* answer, and so is a schema this node holds no copy of; the rest
/// still defer.
#[tokio::test]
async fn a_metadata_op_defers_rather_than_failing() {
    let engine = bare_engine();

    let outcome = engine
        .execute(ClientOp::GetRawSchema {
            index: "books".to_string(),
            minting_by: None,
        })
        .await;

    assert!(
        matches!(outcome, WorkerOutcome::UseActor(op) if matches!(*op, ClientOp::GetRawSchema { .. })),
        "a metadata op must be deferred to the actor, carrying its own op"
    );
}

/// The cluster-wide schema lookup is answered by a worker, never handed to the actor.
///
/// It canvasses peers, and each peer answers through its own orchestrator mailbox. On this
/// node's mailbox the canvass held it while waiting, so a peer canvassing this node at the same
/// moment waited too, until both timed out: index deletes answered 503 whenever new indexes
/// were being minted elsewhere. A standalone engine holding nothing answers `null` — the index
/// does not exist — without asking anyone.
#[tokio::test]
async fn the_cluster_schema_lookup_is_answered_by_the_worker() {
    let engine = bare_engine();

    let outcome = engine
        .execute(ClientOp::FindSchemaInCluster {
            index: "books".to_string(),
        })
        .await;

    match outcome {
        WorkerOutcome::Done(Ok(answer)) => assert!(answer.is_null(), "got {answer}"),
        WorkerOutcome::Done(Err(err)) => panic!("expected null, got {err:?}"),
        WorkerOutcome::UseActor(_) => {
            panic!("the cluster schema lookup must not be deferred to the actor")
        }
    }
}

/// The index listing is a metadata read — shard stats asked on a clone, one schema per
/// index, an identity that never changes — so a worker answers it from snapshots and
/// never hands it back. The day it defers, "what indexes exist" queues behind a held
/// mailbox again, which is what moved it off the actor (ROADMAP CH12).
#[tokio::test]
async fn the_index_listing_is_answered_by_the_worker() {
    let engine = bare_engine();

    for op in [
        ClientOp::ListIndexes {
            include_data_size: false,
        },
        ClientOp::ListIndexes {
            include_data_size: true,
        },
        ClientOp::ListClusterIndexes {
            include_data_size: false,
        },
    ] {
        match engine.execute(op).await {
            WorkerOutcome::Done(Ok(json)) => {
                assert_eq!(json["total_indexes"], 0);
                assert_eq!(json["total_shards"], 0);
            }
            WorkerOutcome::UseActor(_) => {
                panic!("the index listing must not be deferred to the actor")
            }
            WorkerOutcome::Done(Err(other)) => panic!("expected a listing, got {other:?}"),
        }
    }
}

/// A node is standalone unless its configuration says otherwise.
///
/// `peer_schema_for` takes its no-peers arm off this flag before asking the coordinator
/// anything, so the default decides what a node with no cluster configuration does on the
/// first write to a new index: sample a schema from the documents, in-process, rather than
/// wait on a canvass of peers that cannot exist.
#[test]
fn a_node_is_standalone_until_configured_otherwise() {
    assert!(
        !NodeConfig::default().clustered,
        "the default configuration must not claim to be part of a cluster"
    );
}

/// An ordinary forward carries no schema information at all, and the body only on request.
///
/// Three cuts of this. The first sent the whole schema on every forward — 602 bytes for
/// three fields against a 49-byte document. The second sent a 61-byte stamp. Both were
/// answering "does the receiver have a schema", and neither needed to: a forwarded write is
/// a share of a decision another node already made, so the receiver can simply *ask* when
/// it has nothing to run the share against. `ClientOp::Write` already carried the bit that
/// says so, so a single write costs nothing extra; `BulkWrite` gained it.
#[test]
fn an_ordinary_forward_carries_no_schema_at_all() {
    let mut settled = IndexSchema::default();
    for i in 0..3 {
        settled.fields.insert(
            format!("f{i}"),
            FieldDef::new(format!("f{i}"), TantivyFieldType::Text),
        );
    }

    let forward = ClientOp::BulkWrite {
        spent_ms: None,
        index: "books".to_string(),
        docs: vec![DocPayload {
            id: "b1".to_string(),
            routing_key: None,
            doc: json!({"f0": "Dune"}),
        }],
        forwarded: true,
        schema_body: None,
        tenant: None,
    };
    let wire = serde_json::to_string(&forward).unwrap();
    assert!(
        !wire.contains("field_type") && !wire.contains("thumbprint"),
        "no schema and no stamp may appear on an ordinary forward: {wire}"
    );

    // The body exists, and is what a resend attaches — never a first attempt.
    let body = schema_to_carry(&settled).expect("a schema with fields can be sent");
    assert!(body.fields.contains_key("f0"));
    assert!(
        schema_to_carry(&IndexSchema::default()).is_none(),
        "an empty schema must not travel: the receiver would adopt it and index nothing"
    );

    // What the resend costs, against what it replaces on every forward.
    let resent = with_schema_body(&forward, &settled).expect("a bulk write can carry one");
    let resent_len = serde_json::to_string(&resent).unwrap().len();
    assert!(
        wire.len() * 3 < resent_len,
        "the point of asking is that the body is large: forward {} vs resend {}",
        wire.len(),
        resent_len
    );
}

/// A peer that cannot run a share asks for the body, and the resend attaches it.
#[test]
fn a_resend_attaches_the_body_the_peer_asked_for() {
    let mut settled = IndexSchema::default();
    settled.fields.insert(
        "title".to_string(),
        FieldDef::new("title".to_string(), TantivyFieldType::Text),
    );

    let forwarded = ClientOp::Write {
        spent_ms: None,
        index: "books".to_string(),
        id: "b1".to_string(),
        routing_key: None,
        doc: json!({"title": "Dune"}),
        forwarded: true,
        schema_body: None,
        tenant: None,
    };

    match with_schema_body(&forwarded, &settled).expect("a write can carry a schema") {
        ClientOp::Write {
            schema_body: Some(body),
            id,
            forwarded: true,
            ..
        } => {
            assert_eq!(id, "b1", "the write itself has to be the same write");
            assert!(body.fields.contains_key("title"));
        }
        other => panic!("expected a body on the resend, got {other:?}"),
    }

    // The verdict is what the forwarding node matches on, rather than the message text —
    // reading the text is what the classification work removed.
    let asked = OrchestratorError::SchemaBodyRequired {
        index: "books".to_string(),
    };
    assert!(matches!(asked.verdict(), RemoteVerdict::SchemaRequired));
    assert_eq!(
        RemoteVerdict::from_tag(RemoteVerdict::SchemaRequired.tag()),
        Some(RemoteVerdict::SchemaRequired),
        "the verdict has to survive the wire, or the retry never happens"
    );

    // Nothing without a document can be asked for a schema.
    assert!(
        with_schema_body(
            &ClientOp::Delete {
                spent_ms: None,
                index: "books".to_string(),
                id: "b1".to_string(),
                routing_key: None,
                forwarded: true,
            },
            &settled
        )
        .is_none()
    );
}

#[test]
fn test_apply_field_projection_single_field() {
    let doc = json!({
        "title": "Rust Programming",
        "author": "John Doe",
        "year": 2024,
        "_score": 0.95,
        "_id": "abc123"
    });

    let fields = vec!["title".to_string()];
    let result = apply_field_projection(doc, &fields);

    // Should only have title and metadata fields (those starting with _)
    assert_eq!(result.get("title").unwrap(), "Rust Programming");
    assert_eq!(result.get("_score").unwrap(), 0.95);
    assert_eq!(result.get("_id").unwrap(), "abc123");
    assert!(result.get("author").is_none());
    assert!(result.get("year").is_none());
}

#[test]
fn test_apply_field_projection_multiple_fields() {
    let doc = json!({
        "title": "Rust Programming",
        "author": "John Doe",
        "year": 2024,
        "isbn": "123-456",
        "_score": 0.95
    });

    let fields = vec!["title".to_string(), "author".to_string()];
    let result = apply_field_projection(doc, &fields);

    assert_eq!(result.get("title").unwrap(), "Rust Programming");
    assert_eq!(result.get("author").unwrap(), "John Doe");
    assert_eq!(result.get("_score").unwrap(), 0.95);
    assert!(result.get("year").is_none());
    assert!(result.get("isbn").is_none());
}

#[test]
fn test_apply_field_projection_preserves_all_metadata() {
    let doc = json!({
        "title": "Rust Programming",
        "author": "John Doe",
        "_score": 0.95,
        "_id": "doc123",
        "_timestamp": 1234567890,
        "_shard_id": "abc123"
    });

    let fields = vec!["title".to_string()];
    let result = apply_field_projection(doc, &fields);

    // All metadata fields (starting with _) should be preserved
    assert_eq!(result.get("title").unwrap(), "Rust Programming");
    assert_eq!(result.get("_score").unwrap(), 0.95);
    assert_eq!(result.get("_id").unwrap(), "doc123");
    assert_eq!(result.get("_timestamp").unwrap(), 1234567890);
    assert_eq!(result.get("_shard_id").unwrap(), "abc123");
    assert!(result.get("author").is_none());
}

#[test]
fn test_apply_field_projection_nonexistent_field() {
    let doc = json!({
        "title": "Rust Programming",
        "author": "John Doe",
        "_score": 0.95
    });

    let fields = vec!["title".to_string(), "nonexistent".to_string()];
    let result = apply_field_projection(doc, &fields);

    // Should have title and metadata, but not nonexistent field
    assert_eq!(result.get("title").unwrap(), "Rust Programming");
    assert_eq!(result.get("_score").unwrap(), 0.95);
    assert!(result.get("nonexistent").is_none());
    assert!(result.get("author").is_none());
}

#[test]
fn test_apply_field_projection_empty_fields() {
    let doc = json!({
        "title": "Rust Programming",
        "author": "John Doe",
        "_score": 0.95
    });

    let fields: Vec<String> = vec![];
    let result = apply_field_projection(doc, &fields);

    // Should only have metadata fields
    assert_eq!(result.get("_score").unwrap(), 0.95);
    assert!(result.get("title").is_none());
    assert!(result.get("author").is_none());
}

#[test]
fn test_apply_field_projection_non_object() {
    let doc = json!("not an object");
    let fields = vec!["title".to_string()];
    let result = apply_field_projection(doc, &fields);

    // Should return the original value unchanged
    assert_eq!(result, json!("not an object"));
}

#[test]
fn test_apply_field_projection_nested_fields() {
    let doc = json!({
        "title": "Rust Programming",
        "author": {
            "name": "John Doe",
            "email": "john@example.com"
        },
        "_score": 0.95
    });

    let fields = vec!["author".to_string()];
    let result = apply_field_projection(doc, &fields);

    // Should preserve the entire nested object
    assert_eq!(
        result.get("author").unwrap().get("name").unwrap(),
        "John Doe"
    );
    assert_eq!(
        result.get("author").unwrap().get("email").unwrap(),
        "john@example.com"
    );
    assert_eq!(result.get("_score").unwrap(), 0.95);
    assert!(result.get("title").is_none());
}

#[test]
fn test_apply_field_projection_preserves_user_order() {
    let doc = json!({
        "id": "doc1",
        "title": "Rust Programming",
        "author": "John Doe",
        "year": 2024,
        "_score": 0.95
    });

    let fields = vec![
        "year".to_string(),
        "title".to_string(),
        "author".to_string(),
    ];
    let result = apply_field_projection(doc, &fields);

    // User fields should appear first, in projection order
    let keys: Vec<&str> = result
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(keys, vec!["year", "title", "author", "_score"]);
}

#[test]
fn test_apply_field_projection_order_with_sort_key() {
    // Simulate a document after stamp_sort_keys + _score insertion
    let doc = json!({
        "id": "doc1",
        "title": "Rust Programming",
        "author": "John Doe",
        "year": 2024,
        "_sort_key": 2024,
        "_score": 1.0,
        "shard_id": "abc-123"
    });

    let fields = vec![
        "year".to_string(),
        "title".to_string(),
        "author".to_string(),
    ];
    let mut result = apply_field_projection(doc, &fields);

    // Strip _sort_key as route_and_handle would
    if let Some(o) = result.as_object_mut() {
        o.remove(SORT_KEY_FIELD);
    }

    // After stripping, order should be: user fields (in projection order), then _score
    let keys: Vec<&str> = result
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(keys, vec!["year", "title", "author", "_score"]);
}

#[test]
fn test_apply_field_projection_order_without_sort_key() {
    // Same document but without _sort_key (no sort applied)
    let doc = json!({
        "id": "doc1",
        "title": "Rust Programming",
        "author": "John Doe",
        "year": 2024,
        "_score": 1.0,
        "shard_id": "abc-123"
    });

    let fields = vec![
        "year".to_string(),
        "title".to_string(),
        "author".to_string(),
    ];
    let result = apply_field_projection(doc, &fields);

    // Order should be: user fields (in projection order), then _score
    let keys: Vec<&str> = result
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(keys, vec!["year", "title", "author", "_score"]);
}

// ---- Field-sort merge helpers (`_sort_key`) ----

fn titles(hits: &[JsonValue]) -> Vec<String> {
    hits.iter()
        .map(|h| h["title"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Even when the sort field itself is projected away, the `_sort_key` metadata lets a
/// cross-node merge interleave per-node blocks correctly.
#[test]
fn a_merge_interleaves_nodes_by_sort_key_without_the_sort_field() {
    let spec = SortSpec {
        field: "year".to_string(),
        order: SortOrder::Desc,
    };
    // Two nodes, each already field-sorted and projected (no `year`).
    let hits = order_hit_blocks(
        vec![
            vec![
                json!({"title": "a", "_sort_key": 2020}),
                json!({"title": "c", "_sort_key": 2018}),
            ],
            vec![
                json!({"title": "d", "_sort_key": 2024}),
                json!({"title": "b", "_sort_key": 2022}),
            ],
        ],
        Some(&spec),
        SearchWindow::first(10),
    );
    assert_eq!(titles(&hits), vec!["d", "b", "a", "c"]);
}

#[test]
fn a_merge_sorts_ascending_and_puts_a_missing_key_last() {
    let spec = SortSpec {
        field: "year".to_string(),
        order: SortOrder::Asc,
    };
    let hits = order_hit_blocks(
        vec![
            vec![
                json!({"title": "b", "_sort_key": 2022}),
                json!({"title": "missing"}), // no `_sort_key` → sorts last
            ],
            vec![json!({"title": "a", "_sort_key": 2018})],
        ],
        Some(&spec),
        SearchWindow::first(10),
    );
    assert_eq!(titles(&hits), vec!["a", "b", "missing"]);
}

/// Ties fall back to the source's rank and then to the hit's place within that source.
///
/// Sources are polled concurrently and answer in whatever order they finish, so without
/// this a tie is settled by whoever replied first and one query has two answers. Every
/// hit here has the same sort key, which is the ordinary case rather than a contrived
/// one: every document matching a single term scores identically.
#[test]
fn a_tie_falls_back_to_source_rank_and_then_to_position() {
    let spec = SortSpec {
        field: "year".to_string(),
        order: SortOrder::Desc,
    };
    let blocks = vec![
        vec![
            json!({"title": "a1", "_sort_key": 2020}),
            json!({"title": "a2", "_sort_key": 2020}),
        ],
        vec![
            json!({"title": "b1", "_sort_key": 2020}),
            json!({"title": "b2", "_sort_key": 2020}),
        ],
    ];
    let hits = order_hit_blocks(blocks.clone(), Some(&spec), SearchWindow::first(10));
    assert_eq!(titles(&hits), vec!["a1", "a2", "b1", "b2"]);

    // The same blocks in the other dispatch order give the other answer, and that is the
    // point: the order is the caller's, not the network's.
    let swapped = vec![blocks[1].clone(), blocks[0].clone()];
    let hits = order_hit_blocks(swapped, Some(&spec), SearchWindow::first(10));
    assert_eq!(titles(&hits), vec!["b1", "b2", "a1", "a2"]);
}

/// Hits that tie come in one order whichever node merges them: a client's pages arrive through
/// whichever node the load balancer picks, and each node used to put its own hits first.
#[test]
fn every_node_merges_ties_into_one_order() {
    use super::router::merge_nodes;
    let spec = SortSpec {
        field: "year".to_string(),
        order: SortOrder::Asc,
    };
    let blocks: Vec<(Uuid, Vec<JsonValue>)> = (1..=3u128)
        .map(|node| {
            let hits = (0..4)
                .map(
                    |n| json!({"title": format!("n{node}-{n}"), "_sort_key": n / 2, "_score": 1.0}),
                )
                .collect();
            (Uuid::from_u128(node), hits)
        })
        .collect();
    for sort in [Some(&spec), None] {
        let whole = titles(&merge_nodes(blocks.clone(), sort, SearchWindow::first(12)));
        assert_eq!(whole.len(), 12);
        for asked in 0..3 {
            // What the node asked holds is there first, and the others in the order they answer.
            let mut seen = blocks.clone();
            seen.rotate_left(asked);
            for offset in (0..12).step_by(5) {
                let window = SearchWindow { offset, limit: 5 };
                assert_eq!(
                    titles(&merge_nodes(seen.clone(), sort, window)),
                    whole[offset..(offset + 5).min(12)],
                    "page at {offset} through node {asked}"
                );
            }
        }
    }
}

/// A truncated page is the prefix of an untruncated one.
///
/// The property paging will rest on, and the one a running top-K could not provide: it had
/// to decide what to discard while later sources were still unheard, so which of a tied run
/// it kept depended on arrival order.
#[test]
fn a_limited_merge_is_a_prefix_of_the_unlimited_one() {
    let blocks = vec![
        vec![
            json!({"title": "a1", "_score": 1.0}),
            json!({"title": "a2", "_score": 1.0}),
        ],
        vec![
            json!({"title": "b1", "_score": 1.0}),
            json!({"title": "b2", "_score": 2.0}),
        ],
    ];
    let full = titles(&order_hit_blocks(
        blocks.clone(),
        None,
        SearchWindow::first(10),
    ));
    for limit in 1..=full.len() {
        let page = titles(&order_hit_blocks(
            blocks.clone(),
            None,
            SearchWindow::first(limit),
        ));
        assert_eq!(page, full[..limit], "limit {limit} is not a prefix");
    }
}

/// `SearchWindow::fetch_count` is `offset + limit` — the number each source must return
/// for the window to be servable after a merge.
#[test]
fn search_window_fetch_count_is_offset_plus_limit() {
    assert_eq!(SearchWindow::first(10).fetch_count(), 10);
    assert_eq!(
        SearchWindow {
            offset: 30,
            limit: 10
        }
        .fetch_count(),
        40
    );
    // Saturating: a huge offset does not overflow.
    assert_eq!(
        SearchWindow {
            offset: usize::MAX,
            limit: 1
        }
        .fetch_count(),
        usize::MAX
    );
}

/// `SearchWindow::apply` takes the slice `[offset, offset+limit)` from an ordered vec.
#[test]
fn search_window_apply_takes_the_right_slice() {
    let hits: Vec<usize> = (0..100).collect();
    let page = SearchWindow {
        offset: 30,
        limit: 10,
    }
    .apply(hits);
    assert_eq!(page, (30..40usize).collect::<Vec<_>>());
}

/// `apply` clamps to what is available rather than panicking.
#[test]
fn search_window_apply_clamps_to_available() {
    let hits: Vec<usize> = vec![1, 2, 3];
    assert_eq!(
        SearchWindow {
            offset: 0,
            limit: 10
        }
        .apply(hits.clone()),
        vec![1usize, 2, 3]
    );
    assert_eq!(
        SearchWindow {
            offset: 2,
            limit: 10
        }
        .apply(hits.clone()),
        vec![3usize]
    );
    assert_eq!(
        SearchWindow {
            offset: 5,
            limit: 10
        }
        .apply(hits),
        Vec::<usize>::new()
    );
}

/// A paged merge is the middle of an untruncated one, not a re-run of it.
///
/// `order_hit_blocks` with a window of `offset=2, limit=2` returns the third and fourth
/// hits of the full order, which is what a caller paging through results expects.
#[test]
fn a_paged_merge_returns_the_right_slice_of_the_full_order() {
    let blocks = vec![
        vec![
            json!({"title": "a1", "_score": 1.0}),
            json!({"title": "a2", "_score": 1.0}),
        ],
        vec![
            json!({"title": "b1", "_score": 1.0}),
            json!({"title": "b2", "_score": 2.0}),
        ],
    ];
    let full = titles(&order_hit_blocks(
        blocks.clone(),
        None,
        SearchWindow::first(10),
    ));
    let page = titles(&order_hit_blocks(
        blocks,
        None,
        SearchWindow {
            offset: 2,
            limit: 2,
        },
    ));
    assert_eq!(page, full[2..4].to_vec());
}

/// Every fan-out reads the same page out of the same operation.
///
/// The streaming fan-out used to discard `offset` here, so a paged search answered page 1
/// (ROADMAP OB8), and the two fan-outs disagreed about a `Stream`'s limit. This is the one
/// reading both of them now use.
#[test]
fn a_fan_out_reads_the_page_off_the_operation() {
    let search = |limit: Option<usize>, offset: Option<usize>| ClientOp::Search {
        spent_ms: None,
        wait_ms: None,
        index: "books".to_string(),
        query: "rust".to_string(),
        limit,
        offset,
        fields: None,
        sort: None,
        array_limit: None,
        match_elements: false,
        metrics: None,
        grep: None,
    };

    assert_eq!(
        search_window_for(&search(Some(10), Some(20)), 7),
        SearchWindow {
            offset: 20,
            limit: 10
        },
        "a paged search keeps both halves of its page"
    );
    assert_eq!(
        search_window_for(&search(None, Some(20)), 7),
        SearchWindow {
            offset: 20,
            limit: 7
        },
        "an absent limit is the node default, and does not take the offset with it"
    );
    assert_eq!(
        search_window_for(&search(Some(10), None), 7),
        SearchWindow::first(10),
        "an unpaged search starts at the front"
    );

    // A stream from a peer on an earlier build is the search it names: its own limit, from
    // the front. Read as anything else, the plain broadcast answered it with one node's hits.
    let streamed = ClientOp::Stream {
        index: "books".to_string(),
        query: "rust".to_string(),
        limit: Some(50),
        fields: None,
        sort: None,
    }
    .normalized();
    assert!(
        matches!(streamed, ClientOp::Search { offset: None, .. }),
        "{streamed:?}"
    );
    assert_eq!(
        search_window_for(&streamed, 7),
        SearchWindow::first(50),
        "a stream's limit is its own"
    );

    // Nothing else is paged, and the value must not read as a page either way.
    assert_eq!(
        search_window_for(
            &ClientOp::GetConfig {
                index: "books".to_string(),
                paths_under: None,
            },
            7
        ),
        SearchWindow::first(7),
        "an unpaged operation starts at the front"
    );
}

/// Finding #2: i64 keys beyond f64's exact-integer range must order precisely.
#[test]
fn compare_hits_by_field_distinguishes_large_i64_keys() {
    use std::cmp::Ordering;
    let big = 9_007_199_254_740_992i64; // 2^53
    let bigger = big + 1; // not representable distinctly as f64
    let a = json!({ "_sort_key": bigger });
    let b = json!({ "_sort_key": big });
    assert_eq!(
        compare_hits_by_field(&a, &b, "_sort_key", SortOrder::Asc),
        Ordering::Greater
    );
}

/// The merge over key-phase hits: same primary rules the stamped-key merge uses,
/// shard id then shard position as the tie-break.
#[test]
fn order_key_hits_orders_on_the_key_then_breaks_ties() {
    use storage::SortKey;

    let shard_a = Uuid::from_u128(1);
    let shard_b = Uuid::from_u128(2);
    let key = |id: &str, sort_key: Option<SortKey>| storage::KeyHit {
        score: 0.0,
        id: id.to_string(),
        sort_key,
    };

    // Numbers order on their value; Desc reverses only the value, not the placement of
    // hits that carry none — missing always lands last, in either order.
    let mut hits = vec![
        (shard_a, 0, key("n1", None)),
        (shard_a, 1, key("n2", Some(SortKey::U64(3)))),
        (shard_b, 0, key("n3", Some(SortKey::U64(9)))),
        (shard_b, 1, key("n4", Some(SortKey::U64(1)))),
    ];
    let desc = SortSpec {
        field: "n".to_string(),
        order: SortOrder::Desc,
    };
    order_key_hits(&mut hits, Some(&desc));
    let ids: Vec<&str> = hits.iter().map(|(_, _, h)| h.id.as_str()).collect();
    assert_eq!(
        ids,
        ["n3", "n2", "n4", "n1"],
        "desc: biggest first, missing last"
    );

    let asc = SortSpec {
        order: SortOrder::Asc,
        ..desc.clone()
    };
    order_key_hits(&mut hits, Some(&asc));
    let ids: Vec<&str> = hits.iter().map(|(_, _, h)| h.id.as_str()).collect();
    assert_eq!(
        ids,
        ["n4", "n2", "n3", "n1"],
        "asc: smallest first, missing last"
    );

    // Equal keys fall to the shard id, then to the hit's place inside that shard —
    // the order the gather's contiguity already fixed.
    let mut tied = vec![
        (shard_b, 0, key("b0", Some(SortKey::U64(5)))),
        (shard_a, 0, key("a0", Some(SortKey::U64(5)))),
        (shard_b, 1, key("b1", Some(SortKey::U64(5)))),
        (shard_a, 1, key("a1", Some(SortKey::U64(5)))),
    ];
    order_key_hits(&mut tied, Some(&asc));
    let ids: Vec<&str> = tied.iter().map(|(_, _, h)| h.id.as_str()).collect();
    assert_eq!(ids, ["a0", "a1", "b0", "b1"]);

    // Unsorted is score descending, same tie-break.
    let mut scored = vec![
        (shard_b, 0, key("lo", None)),
        (shard_a, 0, key("hi", None)),
        (shard_b, 1, key("mid", None)),
    ];
    scored[0].2.score = 0.2;
    scored[1].2.score = 0.9;
    scored[2].2.score = 0.5;
    order_key_hits(&mut scored, None);
    let ids: Vec<&str> = scored.iter().map(|(_, _, h)| h.id.as_str()).collect();
    assert_eq!(ids, ["hi", "mid", "lo"]);
}

/// One fetch request per owning shard, ids inside it in the window's own order.
#[test]
fn group_window_by_shard_keeps_the_windows_order() {
    let shard_a = Uuid::from_u128(1);
    let shard_b = Uuid::from_u128(2);
    let key = |id: &str| storage::KeyHit {
        score: 0.0,
        id: id.to_string(),
        sort_key: None,
    };

    let window = vec![
        (shard_a, 0, key("a-first")),
        (shard_b, 0, key("b-first")),
        (shard_a, 1, key("a-second")),
        (shard_b, 1, key("b-second")),
        (shard_a, 2, key("a-third")),
    ];
    let groups = group_window_by_shard(&window);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].0, shard_a);
    assert_eq!(groups[0].1, ["a-first", "a-second", "a-third"]);
    assert_eq!(groups[1].0, shard_b);
    assert_eq!(groups[1].1, ["b-first", "b-second"]);
}

#[test]
fn strip_sort_keys_removes_only_the_metadata_key() {
    let mut response = json!({
        "hits": [
            {"title": "a", "_score": 1.0, "_sort_key": 2020},
            {"title": "b", "_score": 0.9, "_sort_key": 2018},
        ],
        "hits_returned": 2
    });
    strip_sort_keys(&mut response);
    let hits = response["hits"].as_array().unwrap();
    for hit in hits {
        assert!(
            hit.get(SORT_KEY_FIELD).is_none(),
            "_sort_key must be stripped"
        );
        assert!(hit.get("_score").is_some(), "other metadata preserved");
        assert!(hit.get("title").is_some(), "content preserved");
    }
}

/// A schema record that still declares `_seq` does not make it sortable.
///
/// Only reachable as a unit test: the field is retired, so no index created now records it,
/// and every index created before the retirement still does. The engine refuses it in each
/// shard either way — so a guard that decides by looking the name up in the schema passes it
/// through on exactly the indexes that have the field, which is every index that predates
/// the change and none of the ones a test creates.
#[test]
fn a_retired_seq_column_in_the_schema_record_does_not_make_it_sortable() {
    let mut schema = IndexSchema::default();
    for (name, field_type) in [
        ("rank", TantivyFieldType::U64),
        ("title", TantivyFieldType::Text),
        ("flag", TantivyFieldType::Boolean),
        ("_seq", TantivyFieldType::U64),
    ] {
        schema.fields.insert(
            name.to_string(),
            FieldDef::new(name.to_string(), field_type),
        );
    }
    schema.fields.insert("doi".to_string(), shadow_field("doi"));

    let refused = |field: &str| {
        unsortable_sort_field(
            &schema,
            Some(&SortSpec {
                field: field.to_string(),
                order: SortOrder::Asc,
            }),
        )
    };

    // `_seq` is a fast u64 sitting in the record, so nothing about the declaration itself
    // distinguishes it from `rank`. It is refused by name.
    assert!(
        refused("_seq").is_some(),
        "a legacy _seq column must not be sortable"
    );
    // In the schema, no fast column, not text: the engine refuses this one too.
    assert!(
        refused("flag").is_some(),
        "a non-text field with no fast column must not be sortable"
    );
    assert!(
        refused("no_such_field").is_some(),
        "a name absent from the schema must not be sortable"
    );

    for field in ["rank", "title", "id", "doi"] {
        assert!(
            refused(field).is_none(),
            "'{field}' must still sort: a fast column, a text field, the key, and the key's \
                 shadow name"
        );
    }
}

/// A verdict reached on one node has to arrive intact on the next.
///
/// Everything a peer raised used to come back as an unclassified `Io` and answer `500`: a
/// document whose type the schema refuses was reported as this node's fault, and a schema the
/// cluster could not agree on as a defect rather than as something to retry. The classified
/// verdict is what crosses now, so a routed request is answered the same way a local one is.
#[test]
fn a_verdict_survives_the_wire() {
    let round_trip = |err: &OrchestratorError| -> OrchestratorError {
        let encoded = serde_json::to_string(err).expect("serialise");
        serde_json::from_str(&encoded).expect("deserialise")
    };

    let cases = [
        (
            OrchestratorError::SchemaUnconfirmed {
                index: "docs".into(),
                reason: "2 of 3 nodes connected".into(),
            },
            RemoteVerdict::Unavailable,
        ),
        (
            OrchestratorError::Validation(
                "Type mismatch for field 'n': expected I64, got F64".into(),
            ),
            RemoteVerdict::BadRequest,
        ),
        (
            OrchestratorError::NotReady("No shards".into()),
            RemoteVerdict::Unavailable,
        ),
        (
            OrchestratorError::Missing("Local shard 7 not found".into()),
            RemoteVerdict::ServerFault,
        ),
        (
            OrchestratorError::UnsortableField {
                field: "title".into(),
                reason: "no fast column".into(),
            },
            RemoteVerdict::BadRequest,
        ),
        (
            OrchestratorError::Storage(StoreError::IndexNotFound("gone".into())),
            RemoteVerdict::NotFound,
        ),
        (
            OrchestratorError::PeerUnreachable {
                message: "remote orchestrator for node 1 not found".into(),
            },
            RemoteVerdict::Unavailable,
        ),
        (
            OrchestratorError::Unanswered {
                message: "node 1 did not answer within 30s".into(),
            },
            RemoteVerdict::Unavailable,
        ),
        (
            OrchestratorError::Io(std::io::Error::other("a disk gave up")),
            RemoteVerdict::ServerFault,
        ),
        // A peer's quota refusal must stay a refusal: read as a fault, a forwarded write to a
        // tenant at its ceiling would answer 500 and invite the retry that cannot succeed.
        (
            OrchestratorError::QuotaExceeded {
                tenant: "acme".into(),
                detail: "tenant already owns 2 of 2 permitted indexes".into(),
            },
            RemoteVerdict::QuotaExceeded,
        ),
        // A peer minting the index must arrive as a rival, not as a peer that failed to answer:
        // the canvass settles the first and refuses on the second.
        (
            OrchestratorError::SchemaBeingMinted {
                index: "books".into(),
                node: Uuid::nil(),
            },
            RemoteVerdict::Minting,
        ),
    ];

    for (err, expected) in cases {
        assert_eq!(err.verdict(), expected, "local verdict for {err}");
        let arrived = round_trip(&err);
        assert_eq!(
            arrived.verdict(),
            expected,
            "verdict changed crossing the wire for {err}"
        );
        assert_eq!(
            arrived.to_string(),
            err.to_string(),
            "the message must arrive unchanged, and without the tag"
        );
    }
}

/// An item a failed call carried is refused when the call failed, and unconfirmed when it got
/// no answer: the other side may have applied it, and saying "failed" would count a stored
/// document as missing.
#[test]
fn an_unanswered_call_leaves_its_items_unconfirmed_not_failed() {
    let unanswered = OrchestratorError::Unanswered {
        message: "node n1 did not answer within 30s".into(),
    };
    let reason = unanswered.item_reason("document 3", "forwarding to node n1");
    assert!(reason.starts_with("document 3: not confirmed"), "{reason}");
    assert!(reason.contains("may still have taken effect"), "{reason}");
    assert!(!reason.contains("failed"), "{reason}");

    let unreachable = OrchestratorError::PeerUnreachable {
        message: "node n1 is not reachable".into(),
    };
    assert_eq!(
        unreachable.item_reason("document 3", "forwarding to node n1"),
        "document 3: forwarding to node n1 failed: node n1 is not reachable"
    );
}

/// A node that predates the tagged form still gets an answer, and its answers are still read.
///
/// Forward and backward: an untagged string is what an older peer sends, and it has to read
/// as the cautious verdict rather than as a parse failure. An unknown tag is what a *newer*
/// peer sends, naming a verdict this build has not heard of, and takes the same route.
#[test]
fn an_untagged_or_unknown_verdict_is_read_as_a_server_fault() {
    let untagged: OrchestratorError =
        serde_json::from_str("\"something an older node said\"").expect("deserialise");
    assert_eq!(untagged.verdict(), RemoteVerdict::ServerFault);
    assert_eq!(untagged.to_string(), "something an older node said");

    // `\u001f` as JSON escapes it, which is how serde_json writes the separator: a raw
    // control byte is not legal in a JSON string, so the wire form stays valid JSON.
    let unknown: OrchestratorError =
        serde_json::from_str(r#""teapot\u001fa verdict from the future""#).expect("deserialise");
    assert_eq!(unknown.verdict(), RemoteVerdict::ServerFault);
    assert_eq!(unknown.to_string(), "a verdict from the future");
}

/// Two nodes holding different schemas for one index must pick the same winner without
/// talking to each other.
///
/// That is what lets schemas converge with no leader and no consensus round: the choice is a
/// pure function of the two candidates, so every node computes the same answer. The property
/// that matters is symmetry — if the verdict depended on which schema was passed first, two
/// nodes comparing the same pair would disagree and both would think they had won.
#[test]
fn the_schema_tie_break_is_deterministic_and_symmetric() {
    let schema = |version: u64, field: &str, field_type: TantivyFieldType| {
        let mut s = IndexSchema {
            version,
            ..Default::default()
        };
        s.fields
            .insert(field.into(), FieldDef::new(field.into(), field_type));
        s
    };

    // A newer version wins outright, whichever side it is passed on.
    let older = schema(4, "a", TantivyFieldType::Text);
    let newer = schema(9, "b", TantivyFieldType::I64);
    assert_eq!(
        NodeOrchestrator::preferred_schema(older.clone(), newer.clone()).version,
        9
    );
    assert_eq!(
        NodeOrchestrator::preferred_schema(newer.clone(), older.clone()).version,
        9
    );

    // At the same version the lower thumbprint wins, and the answer does not depend on
    // argument order. This is the concurrent-creation case: two nodes each declared version 1
    // for the same index and neither can be called the origin.
    let left = schema(1, "amount", TantivyFieldType::F64);
    let right = schema(1, "amount", TantivyFieldType::I64);
    assert_ne!(
        left.calculate_fingerprint(),
        right.calculate_fingerprint(),
        "the two candidates must be distinguishable or this proves nothing"
    );

    let from_left = NodeOrchestrator::preferred_schema(left.clone(), right.clone());
    let from_right = NodeOrchestrator::preferred_schema(right.clone(), left.clone());
    assert_eq!(
        from_left.calculate_fingerprint(),
        from_right.calculate_fingerprint(),
        "the tie-break disagreed with itself when the arguments were swapped"
    );
    assert_eq!(
        from_left.calculate_fingerprint(),
        left.calculate_fingerprint()
            .min(right.calculate_fingerprint()),
        "the lower thumbprint should have won"
    );

    // Against the record of a drop, a schema at its version loses whichever has the lower
    // thumbprint: it is a change made to the dropped index while it was being dropped.
    let mut outcomes = std::collections::HashSet::new();
    for n in 0..16 {
        let changed = schema(6, &format!("field_{n}"), TantivyFieldType::Text);
        let dropped = IndexSchema {
            state: storage::SchemaState::Dropped,
            version: 6,
            ..Default::default()
        };
        outcomes.insert(changed.calculate_fingerprint() < dropped.calculate_fingerprint());
        for kept in [
            NodeOrchestrator::preferred_schema(changed.clone(), dropped.clone()),
            NodeOrchestrator::preferred_schema(dropped.clone(), changed.clone()),
        ] {
            assert_eq!(kept.state, storage::SchemaState::Dropped, "field_{n}");
        }
        // And above it, the index was made again.
        let again = schema(7, "x", TantivyFieldType::Text);
        assert_eq!(
            NodeOrchestrator::preferred_schema(dropped, again).state,
            storage::SchemaState::Active
        );
    }
    assert_eq!(outcomes.len(), 2, "both orders of thumbprint were tried");

    // Identical candidates are a no-op rather than a coin flip.
    let same = schema(3, "x", TantivyFieldType::Text);
    assert_eq!(
        NodeOrchestrator::preferred_schema(same.clone(), same.clone()).calculate_fingerprint(),
        same.calculate_fingerprint()
    );
}

/// A numeric field holds what the writer can store, which is not "what the name infers".
///
/// `infer_type_from_value` reads every integer that fits in an `i64` as `I64`, so comparing
/// inferred names refused a declared `u64` every ordinary integer — `0` and `2018` included —
/// and accepted only what exceeds `i64::MAX`. A declared `f64` likewise refused every whole
/// number and took only a value written with a fraction. Both refused documents the engine
/// holds perfectly well: `add_json_value_to_doc` would have stored each one through
/// `as_u64()`/`as_f64()`.
#[test]
fn a_numeric_field_takes_every_value_the_writer_can_store() {
    let storable = |declared, value| unstorable_value("n", &declared, &value).is_none();

    // The cases the old name comparison refused.
    assert!(storable(TantivyFieldType::U64, json!(2018)));
    assert!(storable(TantivyFieldType::U64, json!(0)));
    assert!(storable(TantivyFieldType::F64, json!(3)));
    assert!(storable(TantivyFieldType::F64, json!(0)));
    assert!(storable(TantivyFieldType::F64, json!(-5)));

    // The ones it already allowed, still allowed.
    assert!(storable(TantivyFieldType::U64, json!(u64::MAX)));
    assert!(storable(TantivyFieldType::I64, json!(2018)));
    assert!(storable(TantivyFieldType::I64, json!(-5)));
    assert!(storable(TantivyFieldType::F64, json!(3.5)));

    // A list is several values of the field, each judged on its own.
    assert!(storable(TantivyFieldType::U64, json!([1, 2, 3])));
    assert!(storable(TantivyFieldType::F64, json!([1, 2.5])));
}

/// The refusals that prevent silent loss are the ones `as_*` returns `None` for, and they
/// have to survive the widening above — a value the writer would skip must still be refused
/// here, or the document is stored with the field quietly unindexed.
#[test]
fn a_numeric_field_still_refuses_what_the_writer_would_skip() {
    let refused = |declared, value| unstorable_value("n", &declared, &value).is_some();

    assert!(refused(TantivyFieldType::U64, json!(-5))); // as_u64() -> None
    assert!(refused(TantivyFieldType::U64, json!(3.5))); // as_u64() -> None
    assert!(refused(TantivyFieldType::I64, json!(3.5))); // as_i64() -> None
    assert!(refused(TantivyFieldType::I64, json!(u64::MAX))); // past i64::MAX
    assert!(refused(TantivyFieldType::U64, json!("2018"))); // a word, not a number
    assert!(refused(TantivyFieldType::F64, json!(true)));

    // And an element inside a list is held to the same rule.
    assert!(refused(TantivyFieldType::U64, json!([1, -2])));
}

/// A string field holds any string, as the writer stores it, whatever type its spelling would
/// infer: a version that reads as a date, a code that reads as an address. It still refuses
/// what the writer would skip.
#[test]
fn a_string_field_takes_every_string() {
    let storable = |value| unstorable_value("s", &TantivyFieldType::String, &value).is_none();
    for value in [
        "no data",
        "284.08.25",
        "2026-10-05",
        "10.0.0.1",
        "true",
        "12",
    ] {
        assert!(storable(json!(value)), "{value}");
    }
    assert!(storable(json!(["ok", "2026-10-05"])));
    assert!(!storable(json!(12)));
    assert!(!storable(json!(true)));
}

/// A declaration cannot make a column exist, and the refusal says which case it is.
///
/// The guard reads the declaration, and for these four types the index builder never reads it
/// back — `add_bool_field`, `add_bytes_field`, `add_json_field` and `add_facet_field` take no
/// `fast`. An ip field does carry one when declared, and sorts. So a declared `fast: true` passed the guard and was then
/// refused by every shard, which a scatter-gather reports as `200` with an empty page. Refused
/// here instead, with a reason that does not send the caller off to declare a flag that
/// changes nothing.
#[test]
fn a_declared_fast_on_a_type_with_no_column_is_still_refused() {
    let mut schema = IndexSchema::default();
    for (name, field_type) in [
        ("flag", TantivyFieldType::Boolean),
        ("addr", TantivyFieldType::Ip),
        ("blob", TantivyFieldType::Json),
        ("category", TantivyFieldType::Facet),
        ("raw", TantivyFieldType::Bytes),
        ("rank", TantivyFieldType::U64),
    ] {
        let mut def = FieldDef::new(name.to_string(), field_type);
        def.fast = Some(true);
        schema.fields.insert(name.to_string(), def);
    }

    let refusal = |field: &str| {
        unsortable_sort_field(
            &schema,
            Some(&SortSpec {
                field: field.to_string(),
                order: SortOrder::Asc,
            }),
        )
    };

    for field in ["flag", "category", "raw"] {
        let Some(OrchestratorError::UnsortableField { reason, .. }) = refusal(field) else {
            panic!("'{field}' declares a column its type cannot carry and must be refused");
        };
        assert!(
            reason.contains("cannot give it one"),
            "the reason must not ask for a declaration that already exists: {reason}"
        );
    }
    // A json field with paths does have columns, one per path, for ranges at a path; the whole
    // value still has nothing to order by.
    let Some(OrchestratorError::UnsortableField { reason, .. }) = refusal("blob") else {
        panic!("a json field must be refused as a sort field");
    };
    assert!(reason.contains("no single value to sort by"), "{reason}");

    assert!(
        refusal("rank").is_none(),
        "a u64 field declared fast does carry a column and must still sort"
    );
    assert!(
        refusal("addr").is_none(),
        "an ip field declared fast carries a column and sorts"
    );
}

/// A path inside a json field sorts on its column, when the field indexes paths and has them
/// (ROADMAP P7); otherwise the refusal names the declaration that would give it one.
#[test]
fn a_path_inside_a_json_field_sorts_when_the_field_has_its_columns() {
    let mut schema = IndexSchema::default();
    let mut words = FieldDef::new("words".to_string(), TantivyFieldType::Json);
    words.paths = Some(false);
    let mut slim = FieldDef::new("slim".to_string(), TantivyFieldType::Json);
    slim.fast = Some(false);
    for def in [
        FieldDef::new("cells".to_string(), TantivyFieldType::Json),
        words,
        slim,
    ] {
        schema.fields.insert(def.name.clone(), def);
    }
    let refusal = |field: &str| {
        unsortable_sort_field(
            &schema,
            Some(&SortSpec {
                field: field.to_string(),
                order: SortOrder::Desc,
            }),
        )
        .map(|refused| match refused {
            OrchestratorError::UnsortableField { reason, .. } => reason,
            other => panic!("{other:?}"),
        })
    };

    for field in ["cells.amount", "cells.lines.qty", r"cells.k8s\.node"] {
        assert_eq!(refusal(field), None, "{field}");
    }
    let whole = refusal("cells").expect("the whole value has nothing to order by");
    assert!(whole.contains("'cells.<path>'"), "{whole}");
    let words = refusal("words.amount").expect("a field without paths has no path to sort");
    assert!(words.contains("`paths: true`"), "{words}");
    let slim = refusal("slim.amount").expect("a field without columns cannot sort");
    assert!(slim.contains("`fast: true`"), "{slim}");
}

/// Keys of different kinds order kind by kind, whichever way the sort goes, as a shard orders
/// a json path holding several kinds; and a page holding several says which.
#[test]
fn sort_keys_of_several_kinds_order_by_kind_and_are_named() {
    use std::cmp::Ordering;
    let date = json!({"date": 1_700_000_000});
    let (number, text, boolean) = (json!(5), json!("n/a"), json!(true));
    for order in [SortOrder::Asc, SortOrder::Desc] {
        let ordered = [&number, &date, &text, &boolean];
        for pair in ordered.windows(2) {
            assert_eq!(
                compare_sort_values(Some(pair[0]), Some(pair[1]), order),
                Ordering::Less,
                "{order:?}: {} before {}",
                pair[0],
                pair[1]
            );
        }
        assert_eq!(
            compare_sort_values(Some(&boolean), None, order),
            Ordering::Less
        );
    }
    assert_eq!(
        compare_sort_values(
            Some(&date),
            Some(&json!({"date": 1_600_000_000})),
            SortOrder::Desc
        ),
        Ordering::Less
    );

    let mut response = json!({
        "hits": [
            {"_sort_key": 5}, {"_sort_key": "n/a"}, {"_sort_key": 7}, {"title": "no key"},
        ],
    });
    strip_sort_keys(&mut response);
    assert_eq!(response[SORT_KINDS_FIELD], json!(["number", "text"]));
    let mut one_kind = json!({"hits": [{"_sort_key": 5}, {"_sort_key": 7}]});
    strip_sort_keys(&mut one_kind);
    assert!(one_kind.get(SORT_KINDS_FIELD).is_none(), "{one_kind}");
}

/// A gather with no successful shard refuses, and carries whose fault it was.
///
/// The verdict decides the status — 400 for a request the caller can fix, 500 for a node that
/// could not read its own data — and it cannot be recovered from the message text, which is
/// how "field not found: added" used to be classified as a missing resource and answered 404.
#[test]
fn a_gather_that_answered_nowhere_refuses_and_says_whose_fault_it_was() {
    let shard = Uuid::nil();
    let refused = |kind, text: &str| {
        (
            shard,
            OrchestratorError::Io(std::io::Error::new(kind, text.to_string())),
        )
    };

    // One shard answering makes the rest a partial outage, which is reported as hits plus
    // `errors` rather than as a refusal.
    assert!(
        no_shard_answered(
            "papers",
            1,
            &[refused(
                std::io::ErrorKind::InvalidInput,
                "field not found: x"
            )]
        )
        .is_none(),
        "a partial answer is still an answer"
    );
    assert!(
        no_shard_answered("papers", 0, &[]).is_none(),
        "no shards and no failures is an empty index, not a refusal"
    );

    // Every shard runs the same query against the same schema, so they fail identically —
    // and one reason repeated per shard would read as several distinct problems.
    let Some(OrchestratorError::NoShardAnswered {
        index,
        reasons,
        caller_error,
    }) = no_shard_answered(
        "papers",
        0,
        &[
            refused(std::io::ErrorKind::InvalidInput, "field not found: added"),
            refused(std::io::ErrorKind::InvalidInput, "field not found: added"),
        ],
    )
    else {
        panic!("a gather no shard could answer must refuse");
    };
    assert_eq!(index, "papers");
    assert_eq!(reasons, "field not found: added");
    assert!(
        caller_error,
        "a field the index has no column for is the request's to fix"
    );

    // One node-level failure is enough to stop calling it the caller's fault: the request may
    // have been perfectly good and unreadable data is not an answer about it.
    let Some(OrchestratorError::NoShardAnswered { caller_error, .. }) = no_shard_answered(
        "papers",
        0,
        &[
            refused(std::io::ErrorKind::InvalidInput, "field not found: added"),
            refused(std::io::ErrorKind::PermissionDenied, "cannot open index"),
        ],
    ) else {
        panic!("still a refusal");
    };
    assert!(
        !caller_error,
        "a shard that could not read its data is this node's problem"
    );
}

/// A gather where every shard was shed answers as the shed — `503`, retry — not as a fault.
///
/// Measured before the fix: a search whose every shard outlived its budget waiting for a read
/// thread answered `500 Internal Server Error`, which tells a client not to retry the one
/// request it should, and logged an `ERROR` for each (ROADMAP M6, session 4).
#[test]
fn a_gather_whose_every_shard_was_shed_is_a_shed_not_a_fault() {
    let shard = Uuid::nil();
    let shed = |waited_ms| {
        (
            shard,
            OrchestratorError::ReadDeadlineExpired {
                waited_ms,
                budget_ms: 1000,
            },
        )
    };
    let io = |kind, text: &str| {
        (
            shard,
            OrchestratorError::Io(std::io::Error::new(kind, text.to_string())),
        )
    };

    let answer = no_shard_answered("papers", 0, &[shed(1000), shed(1001)]);
    assert!(
        matches!(
            answer,
            Some(OrchestratorError::ReadDeadlineExpired {
                budget_ms: 1000,
                ..
            })
        ),
        "every shard shed is the shed itself, got {answer:?}"
    );
    assert_eq!(
        answer.map(|err| err.verdict()),
        Some(RemoteVerdict::Unavailable)
    );

    // A shed shard never ran the query, so the shards that did decide whose fault it was.
    let Some(OrchestratorError::NoShardAnswered { caller_error, .. }) = no_shard_answered(
        "papers",
        0,
        &[
            shed(1000),
            io(std::io::ErrorKind::InvalidInput, "field not found: added"),
        ],
    ) else {
        panic!("a query the shards that ran it refused is still a refusal");
    };
    assert!(
        caller_error,
        "the node being busy elsewhere does not make the caller's query a fault"
    );

    let Some(OrchestratorError::NoShardAnswered { caller_error, .. }) = no_shard_answered(
        "papers",
        0,
        &[
            shed(1000),
            io(std::io::ErrorKind::PermissionDenied, "cannot open index"),
        ],
    ) else {
        panic!("a shard that failed is still a refusal");
    };
    assert!(
        !caller_error,
        "a shard that could not read its data stays this node's problem"
    );

    // A node none of whose shards answered says itself whose fault that was, and one that could
    // not read its data did not become the caller's by being asked from another node.
    for caller_error in [true, false] {
        assert_eq!(
            is_caller_error(&OrchestratorError::NoShardAnswered {
                index: "papers".to_string(),
                reasons: "every shard failed".to_string(),
                caller_error,
            }),
            caller_error
        );
    }
}

/// A search that outran its deadline is the request's to fix, not this node's.
///
/// The classification is what a caller acts on: `BadRequest` everywhere it is read — the
/// verdict the HTTP surface and the wire form both consult, and `is_caller_error`, which
/// is how a gather where every shard refused decides whose fault the empty page was.
#[test]
fn a_search_that_outran_its_deadline_is_the_callers_error() {
    let err = OrchestratorError::SearchDeadlineExceeded {
        elapsed_ms: 1200,
        budget_ms: 1000,
    };
    assert_eq!(err.verdict(), RemoteVerdict::BadRequest);
    assert!(is_caller_error(&err));
    assert!(
        !matches!(
            no_shard_answered("papers", 0, &[(Uuid::nil(), err)]),
            Some(OrchestratorError::NoShardAnswered {
                caller_error: false,
                ..
            })
        ),
        "a query every shard ran out of budget on is a caller's refusal"
    );
}

/// Health reads the shard count from the placement snapshot, so it must be the shard map's.
///
/// It was asked for through `GetIdentity`, which a worker answers from the shard map — and under
/// write overload that ask queued behind the writes and ran out of health's budget on nearly
/// every probe (ROADMAP M6, session 4). The placement is lock-free and never queues; this pins
/// that it counts the same shards.
#[tokio::test]
async fn the_placement_counts_the_same_shards_as_the_shard_map() {
    let dir = tempfile::tempdir().expect("temp dir");
    // Both paths: a shard is placed under `storage_paths`, whose default is the working
    // directory's `./data`, not under `storage_path`.
    let mut orchestrator = NodeOrchestrator::new(
        NodeConfig {
            storage_path: dir.path().to_path_buf(),
            storage_paths: vec![dir.path().to_path_buf()],
            ..NodeConfig::default()
        },
        NodeIdentity::new(),
        10,
        4,
    )
    .await
    .expect("an orchestrator with no shards");
    let placement = orchestrator.shard_placement();
    assert_eq!(placement.load().live.len(), 0);

    for created in 1..=2 {
        orchestrator
            .create_shard(Uuid::new_v4(), 2)
            .await
            .expect("a shard under the cap starts");
        assert_eq!(placement.load().live.len(), created);
        assert_eq!(orchestrator.shard_count(), created);
    }
}

/// A peer's op runs on the peer lane, beside the worker pool rather than in it, but on the same
/// read pool and writers — so the door has to see it. It is counted in the pool's depth while it
/// runs and its service time is folded into the estimate the door refuses against.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peers_op_is_counted_where_the_door_looks() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut orchestrator = NodeOrchestrator::new(
        NodeConfig {
            storage_path: dir.path().to_path_buf(),
            storage_paths: vec![dir.path().to_path_buf()],
            ..NodeConfig::default()
        },
        NodeIdentity::new(),
        10,
        4,
    )
    .await
    .expect("an orchestrator with no shards");
    orchestrator.create_initial_shards(1).await;
    orchestrator.spawn_worker_pool();
    let stats = Arc::clone(
        &orchestrator
            .worker_tx
            .as_ref()
            .expect("a pool")
            .dispatch_stats,
    );
    assert_eq!(stats.service_ewma_read_us.load(AtomicOrdering::Relaxed), 0);
    let actor = <NodeOrchestrator as kameo::actor::Spawn>::spawn(orchestrator);

    // As a peer sends it: through the actor's `ClientOp` handler, not the router.
    let _ = actor
        .ask(ClientOp::Search {
            index: "books".into(),
            query: "*".into(),
            limit: Some(10),
            offset: None,
            fields: None,
            sort: None,
            array_limit: None,
            match_elements: false,
            metrics: None,
            grep: None,
            spent_ms: Some(0),
            wait_ms: None,
        })
        .await;

    assert!(
        stats.service_ewma_read_us.load(AtomicOrdering::Relaxed) > 0,
        "the peer's search was not folded into the read estimate"
    );
    // The answer is sent just before the op's task ends, and the count goes with the task.
    let gone = tokio::time::timeout(Duration::from_secs(10), async {
        while stats.outstanding.load(AtomicOrdering::Relaxed) != 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    assert!(gone.is_ok(), "the peer's op left its count behind");
}

/// Stops `node` and waits until the files of its shards under `dir` are closed, so that the test
/// can start another on them. A shard's warm-up thread ends on its own just after the shutdown and
/// holds the store until then: a node started meanwhile finds the file locked and serves without
/// that shard. A service that restarts is a new process, which holds nothing of the last.
async fn stop_for_a_restart(mut node: NodeOrchestrator, dir: &std::path::Path) {
    node.shutdown_all_shards().await.expect("shutdown");
    drop(node);
    for shard in shard_directories(dir) {
        let file = std::fs::File::open(shard.join("_registry.redb")).expect("the shard's registry");
        let closed = tokio::time::timeout(Duration::from_secs(10), async {
            while file.try_lock().is_err() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        assert!(closed.is_ok(), "a stopped node still holds {shard:?}");
    }
}

/// A first boot budgets every shard as one of the shards it creates. A shard's share of the
/// node's cache and open-index cap is fixed when its store opens, and the first shard used to be
/// budgeted as the only one — the whole node's cache and cap — until a restart.
#[tokio::test]
async fn a_first_boot_budgets_every_shard_as_one_of_all() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut orchestrator = NodeOrchestrator::new(
        NodeConfig {
            storage_path: dir.path().to_path_buf(),
            storage_paths: vec![dir.path().to_path_buf()],
            max_shards: 3,
            ..NodeConfig::default()
        },
        NodeIdentity::new(),
        10,
        4,
    )
    .await
    .expect("an orchestrator with no shards");

    // Asked for more than the cap allows, it creates up to the cap and budgets for that many.
    assert_eq!(orchestrator.create_initial_shards(5).await, 3);
    let budgets: Vec<usize> = orchestrator
        .shards
        .values()
        .map(|shard| shard.total_shards)
        .collect();
    assert_eq!(budgets, vec![3, 3, 3]);

    // A restart under a lower cap opens only as many as it allows, and budgets for those.
    stop_for_a_restart(orchestrator, dir.path()).await;
    let restarted = NodeOrchestrator::new(
        NodeConfig {
            storage_path: dir.path().to_path_buf(),
            storage_paths: vec![dir.path().to_path_buf()],
            max_shards: 2,
            ..NodeConfig::default()
        },
        NodeIdentity::new(),
        10,
        4,
    )
    .await
    .expect("a restart");
    let budgets: Vec<usize> = restarted
        .shards
        .values()
        .map(|shard| shard.total_shards)
        .collect();
    assert_eq!(budgets, vec![2, 2]);
}

/// A node on `dir`, opening the shards it finds there.
async fn node_on(dir: &std::path::Path) -> Result<NodeOrchestrator, OrchestratorError> {
    NodeOrchestrator::new(
        NodeConfig {
            storage_path: dir.to_path_buf(),
            storage_paths: vec![dir.to_path_buf()],
            max_shards: 4,
            ..NodeConfig::default()
        },
        NodeIdentity::new(),
        10,
        4,
    )
    .await
}

/// A schema stored on one of a node's shards and not on the rest, as a change that met a full
/// disk leaves it, is finished by sending the change again. The shard asked for the node's schema
/// held it already, so the retry was answered as made, and the others stayed without it.
#[tokio::test]
async fn a_schema_change_that_reached_some_shards_is_finished_by_a_retry() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut node = node_on(dir.path()).await.expect("a first start");
    assert_eq!(node.create_initial_shards(3).await, 3);
    let declared = |version: u64, fields: &[&str]| {
        let mut schema = IndexSchema {
            version,
            ..Default::default()
        };
        for name in fields {
            let field = FieldDef::new(name.to_string(), TantivyFieldType::Text);
            schema.fields.insert(name.to_string(), field);
        }
        schema.normalize_after_deserialization();
        schema
    };
    let versions = |node: &NodeOrchestrator, index: &str| -> Vec<Option<u64>> {
        node.shards
            .values()
            .map(|shard| {
                let store = shard.store.as_ref().expect("a store");
                store
                    .get_schema(index)
                    .expect("read")
                    .map(|held| held.version)
            })
            .collect()
    };
    node.orch_apply_schema("changed", declared(1, &["title"]), false)
        .await
        .expect("applied");
    assert_eq!(versions(&node, "changed"), vec![Some(1); 3]);

    // A change to an index there is, and an index just being made.
    for (index, version, fields) in [
        ("changed", 2, &["title", "body"][..]),
        ("made", 1, &["title"]),
    ] {
        let next = NodeOrchestrator::checked_declaration(declared(version, fields)).expect("valid");
        let first = node.shards.values().next().expect("a shard");
        let store = first.store.as_ref().expect("a store");
        store.store_schema_and_cache(index, &next).expect("store");
        node.schema_cache.remove(index);

        let ready: SchemaReadiness = serde_json::from_value(
            node.orch_prepare_schema(index, next.clone(), false)
                .await
                .expect("prepare"),
        )
        .expect("a readiness");
        assert!(ready.uneven, "{index}: not on every shard");
        let applied: SchemaApplied = serde_json::from_value(
            node.orch_apply_schema(index, next.clone(), false)
                .await
                .expect("apply"),
        )
        .expect("an outcome");
        assert!(applied.applied && !applied.superseded, "{index}");
        assert_eq!(versions(&node, index), vec![Some(version); 3], "{index}");

        let ready: SchemaReadiness = serde_json::from_value(
            node.orch_prepare_schema(index, next, false)
                .await
                .expect("prepare"),
        )
        .expect("a readiness");
        assert!(ready.unchanged && !ready.uneven, "{index}: settled");
    }
    node.shutdown_all_shards().await.expect("shutdown");
}

/// The shard directories under `dir`, sorted, of a node started there with `count` new shards
/// and stopped.
async fn stopped_node_with_shards(dir: &std::path::Path, count: usize) -> Vec<PathBuf> {
    let mut orchestrator = node_on(dir).await.expect("a first start");
    assert_eq!(orchestrator.create_initial_shards(count).await, count);
    stop_for_a_restart(orchestrator, dir).await;
    shard_directories(dir)
}

fn shard_directories(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut shards: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read the data directory")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("shard-"))
        })
        .collect();
    shards.sort();
    shards
}

/// A shard whose upgrade fails stops the start, naming what to do. It used to be skipped: the
/// node served without that shard's documents, and with every shard skipped it created new empty
/// ones beside them and took writes there.
#[tokio::test]
async fn a_shard_that_cannot_be_upgraded_stops_the_start() {
    let dir = tempfile::tempdir().expect("temp dir");
    let shards = stopped_node_with_shards(dir.path(), 2).await;
    // The old layout's `indices/`, holding what is no index: the upgrade refuses it.
    let stray = shards[1].join("indices");
    std::fs::create_dir(&stray).expect("indices/");
    std::fs::write(stray.join(".DS_Store"), b"").expect("a stray file");

    let err = node_on(dir.path())
        .await
        .expect_err("a start with a shard left behind")
        .to_string();
    assert!(err.contains(".DS_Store"), "{err}");
    assert_eq!(shard_directories(dir.path()), shards, "no shard was added");

    // The remedy the error names, and the node is whole again.
    std::fs::remove_dir_all(shards[1].join("_migrating")).expect("remove the stray file");
    let node = node_on(dir.path()).await.expect("a start");
    assert_eq!(node.shard_count(), 2);
}

/// One damaged shard of several is reported and the others serve, as before. None opening is no
/// node to start: its caller creates shards on a node that has none, and would put new empty
/// ones beside the data.
#[tokio::test]
async fn a_node_none_of_whose_shards_open_does_not_start() {
    let dir = tempfile::tempdir().expect("temp dir");
    let shards = stopped_node_with_shards(dir.path(), 2).await;
    std::fs::write(shards[0].join("_registry.redb"), b"damaged").expect("damage");
    let node = node_on(dir.path()).await.expect("one shard opens");
    assert_eq!(node.shard_count(), 1);
    stop_for_a_restart(node, dir.path()).await;

    std::fs::write(shards[1].join("_registry.redb"), b"damaged").expect("damage");
    let err = node_on(dir.path())
        .await
        .expect_err("a start with no shard open")
        .to_string();
    assert!(err.contains("none of the 2 shards"), "{err}");
    assert_eq!(shard_directories(dir.path()), shards);
}

/// A shard that could not finish a delete is the delete's answer, not a line in the log beside
/// a success.
#[tokio::test]
async fn a_delete_a_shard_could_not_finish_is_not_a_success() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut node = node_on(dir.path()).await.expect("a first start");
    assert_eq!(node.create_initial_shards(1).await, 1);
    // A file where the index's directory would be: there is no directory to delete.
    let shard = shard_directories(dir.path()).remove(0);
    std::fs::write(shard.join("docs"), b"not a directory").expect("write");

    let err = node
        .orch_delete_index("docs", true, 0)
        .await
        .expect_err("the shard could not delete it")
        .to_string();
    assert!(
        err.contains("docs") && err.contains("1 of 1 shard"),
        "{err}"
    );

    let done = node
        .orch_delete_index("other", true, 0)
        .await
        .expect("nothing to delete");
    assert_eq!(done["success"], true);
}

/// A shadow field as the schema records one: the caller's name for the key, carrying no
/// column of its own.
fn shadow_field(name: &str) -> FieldDef {
    let mut def = FieldDef::new(name.to_string(), TantivyFieldType::Text);
    def.indexed = false;
    def.is_shadow = true;
    def
}

/// A delete's reasons name ids, and an id needs no renumbering to mean the same thing.
///
/// The delete counterpart of the write path's renumbering, and the reason it is simpler:
/// a position is only meaningful in the batch it was numbered against, an id is meaningful
/// everywhere. So a peer's reason about an id this node forwarded is the caller's reason
/// already, and passing it through is what makes the answer one flat list keyed by id
/// whichever node handled the id.
#[test]
fn a_peers_delete_reasons_come_back_keyed_by_id() {
    let node = Uuid::nil();
    let ids = vec!["d05".to_string(), "d09".to_string()];

    assert_eq!(
        remote_delete_rejections(node, &ids, 1, &["d09: no shard available".to_string()]),
        vec!["d09: no shard available".to_string()],
        "a reason about a forwarded id is passed through as the peer said it"
    );

    // Not about one id — it cost ids without naming one — so it is attributed to the node
    // that said it and stands for an id that was not deleted.
    assert_eq!(
        remote_delete_rejections(node, &ids, 1, &["index is read-only".to_string()]),
        vec![format!("node {node}: index is read-only")],
        "a batch-level reason is attributed rather than dropped"
    );

    // An id from someone else's batch is not one of ours: naming it would report an id the
    // caller never sent, so it is kept as what the node said.
    let foreign = remote_delete_rejections(node, &ids, 1, &["zz1: gone".to_string()]);
    assert_eq!(foreign, vec![format!("node {node}: zz1: gone")]);
}

/// A bulk delete's answer has to add up: deleted plus reasons is what was sent.
///
/// The defect this closes is the shortfall, not the wording. A peer's reasons were logged
/// and thrown away, so a peer that refused two of the three ids forwarded to it reported one
/// deleted and no reasons — and the caller could see two ids missing without learning which,
/// or why. ROADMAP OB9.
#[test]
fn a_delete_shortfall_is_always_explained() {
    let node = Uuid::nil();
    let ids = vec!["a".to_string(), "b".to_string(), "c".to_string()];

    // Three forwarded, one deleted, and the peer accounted for only one of the other two.
    let short = remote_delete_rejections(node, &ids, 1, &["b: locked".to_string()]);
    assert_eq!(short.len(), 2, "one reason per id not deleted: {short:?}");
    assert_eq!(short[0], "b: locked");
    assert!(
        short[1].contains("neither deleted nor refused"),
        "the one it did not explain says so: {short:?}"
    );

    // A peer that deleted everything leaves nothing to report, whatever else it said.
    assert!(
        remote_delete_rejections(node, &ids, 3, &["b: locked".to_string()]).is_empty(),
        "nothing was lost, so there is nothing to account for"
    );

    // More reasons than ids to say them against: folded onto the last, because the count
    // has to hold and a reason someone sent is the only account of a failure there is.
    let surplus = remote_delete_rejections(
        node,
        &ids,
        2,
        &["a: locked".to_string(), "c: vanished".to_string()],
    );
    assert_eq!(surplus.len(), 1, "one id was not deleted: {surplus:?}");
    assert!(
        surplus[0].contains("a: locked") && surplus[0].contains("c: vanished"),
        "and neither reason is lost: {surplus:?}"
    );
}

/// A peer numbers its reasons against the batch it received, not the one the caller sent.
#[test]
fn a_peers_reasons_are_renumbered_into_this_batch() {
    let node = Uuid::nil();
    // Positions 4 and 9 of the caller's batch were the ones forwarded.
    let reasons = vec!["document 1: bad field".to_string()];
    assert_eq!(
        remote_rejections(node, &[4, 9], 1, &reasons),
        vec!["document 9: bad field".to_string()],
        "the peer's document 1 is the caller's document 9"
    );
}

/// A reason that is not about one document still stands for a document that was not written.
#[test]
fn a_peers_batch_level_reason_is_attributed_rather_than_dropped() {
    let node = Uuid::nil();
    let reasons = vec!["index is read-only".to_string()];
    assert_eq!(
        remote_rejections(node, &[0, 1], 1, &reasons),
        vec![format!("node {node}: index is read-only")]
    );
}

/// A position from someone else's batch is worse than none: it names a document that is fine.
#[test]
fn a_position_outside_this_batch_is_not_taken_as_one() {
    let node = Uuid::nil();
    let reasons = vec!["document 7: bad field".to_string()];
    let rejections = remote_rejections(node, &[0, 1], 1, &reasons);
    assert_eq!(rejections.len(), 1);
    assert!(
        rejections[0].starts_with(&format!("node {node}:")),
        "it is kept as what the node said, not renumbered onto a document: {rejections:?}"
    );
}

/// A peer whose numbers do not add up leaves a shortfall, and the shortfall is stated.
#[test]
fn a_shortfall_a_peer_did_not_explain_is_still_reported() {
    let node = Uuid::nil();
    // Three forwarded, one written, and the node gave only one reason for the other two.
    let reasons = vec!["document 0: bad field".to_string()];
    let rejections = remote_rejections(node, &[10, 11, 12], 1, &reasons);
    assert_eq!(
        rejections.len(),
        2,
        "one reason per document not written: {rejections:?}"
    );
    assert_eq!(rejections[0], "document 10: bad field");
    assert!(
        rejections[1].contains("neither written nor refused"),
        "and the one it did not explain says so: {rejections:?}"
    );
}

/// A peer that wrote everything leaves nothing to report, whatever it said.
#[test]
fn nothing_is_reported_for_a_batch_the_peer_wrote_whole() {
    let node = Uuid::nil();
    assert!(remote_rejections(node, &[0, 1, 2], 3, &[]).is_empty());
    // More reasons than documents unwritten cannot inflate the count either.
    assert!(
        remote_rejections(node, &[0], 1, &["document 0: stale".to_string()]).is_empty(),
        "a reason for a document the node also says it wrote is not an extra rejection"
    );
}

#[test]
fn a_document_reason_is_split_only_when_that_is_what_it_is() {
    assert_eq!(
        split_document_reason("document 12: because"),
        Some((12, "because"))
    );
    assert_eq!(split_document_reason("documents 12: because"), None);
    assert_eq!(split_document_reason("document twelve: because"), None);
    assert_eq!(split_document_reason("index is read-only"), None);
}

/// A streaming search gives up on a client that stops reading, instead of parking — holding the
/// whole result — for as long as the connection stays open. A client that has gone is noticed
/// at once, as before.
#[tokio::test]
async fn a_stream_abandons_a_client_that_stops_reading() {
    let stall = Duration::from_millis(50);
    let (tx, rx) = mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(1);
    let line = || bytes::Bytes::from_static(b"{}\n");

    assert!(
        RouterActor::send_or_abandon(&tx, line(), stall).await,
        "room in the channel: sent"
    );
    let started = Instant::now();
    assert!(
        !RouterActor::send_or_abandon(&tx, line(), stall).await,
        "nobody reading and the channel full: abandoned"
    );
    assert!(
        started.elapsed() >= stall,
        "after waiting out the stall bound, not before"
    );

    drop(rx);
    assert!(
        !RouterActor::send_or_abandon(&tx, line(), Duration::from_secs(30)).await,
        "a client that has gone is noticed without waiting"
    );
}

/// A clustered orchestrator with no shards, in a directory of its own.
async fn clustered_orchestrator(dir: &std::path::Path) -> NodeOrchestrator {
    let config = NodeConfig {
        storage_path: dir.to_path_buf(),
        storage_paths: vec![dir.to_path_buf()],
        clustered: true,
        ..NodeConfig::default()
    };
    NodeOrchestrator::new(config, NodeIdentity::new(), 10, 4)
        .await
        .expect("an orchestrator with no shards")
}

fn first_write(index: &str) -> ClientOp {
    ClientOp::Write {
        spent_ms: None,
        index: index.to_string(),
        id: "d1".to_string(),
        routing_key: None,
        doc: json!({"title": "Dune"}),
        forwarded: false,
        schema_body: None,
        tenant: None,
    }
}

/// While this node is minting an index's schema, a peer asking for it is told so — never "none".
///
/// The asker is canvassing to decide whether it may sample a schema of its own; answered
/// "none", it would mint a second schema for the same index. It is told who is minting, and an
/// asker minting the same index is recorded as a rival, so the two settle the race the same way.
#[tokio::test]
async fn a_schema_being_minted_is_not_reported_absent() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut orchestrator = clustered_orchestrator(dir.path()).await;
    let me = orchestrator.identity.uuid;
    let rival = Uuid::new_v4();
    let ask = |index: &str, minting_by| ClientOp::GetRawSchema {
        index: index.to_string(),
        minting_by,
    };

    let before = orchestrator
        .handle_client_op(ask("books", Some(rival)))
        .await
        .resolve()
        .await;
    assert!(
        matches!(&before, Ok(JsonValue::Null)),
        "nothing held and nothing minting is plainly absent, got {before:?}"
    );
    assert!(
        orchestrator.mint_rivals.is_empty(),
        "an asker is a rival only while this node is minting the same index"
    );

    orchestrator.minting.insert("books".to_string(), 1);
    let lookup = orchestrator
        .handle_client_op(ask("books", None))
        .await
        .resolve()
        .await;
    assert!(
        matches!(&lookup, Err(OrchestratorError::SchemaBeingMinted { index, node }) if index == "books" && *node == me),
        "an index being minted must not read as absent, got {lookup:?}"
    );
    assert!(
        orchestrator.mint_rivals.is_empty(),
        "a lookup that creates nothing is not a rival"
    );

    let _ = orchestrator
        .handle_client_op(ask("books", Some(rival)))
        .await
        .resolve()
        .await;
    assert_eq!(
        orchestrator
            .mint_rivals
            .get("books")
            .map(|r| r.contains(&rival)),
        Some(true),
        "a peer minting the same index must be recorded as a rival"
    );

    let other = orchestrator
        .handle_client_op(ask("films", Some(rival)))
        .await
        .resolve()
        .await;
    assert!(
        matches!(&other, Ok(JsonValue::Null)),
        "only the index being minted is affected, got {other:?}"
    );
}

/// A peer that wins the race to mint an index is answered with this node's record of its last
/// drop, which its schema has to go above. Told only that this node was minting too, it created
/// the index below the record, and the next node to compare the two dropped it again (AA30).
#[tokio::test]
async fn the_winner_of_a_mint_race_learns_of_the_drop_it_goes_above() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut node = clustered_orchestrator(dir.path()).await;
    assert_eq!(node.create_initial_shards(2).await, 2);
    // It never held the index, and records the drop.
    let dropped = node.orch_finish_drop("books", 5).await.expect("recorded");
    assert_eq!(dropped, json!(false));

    node.minting.insert("books".to_string(), 1);
    let (winner, loser) = (Uuid::nil(), Uuid::max());
    let mut answers = Vec::new();
    for rival in [winner, loser] {
        let ask = ClientOp::GetRawSchema {
            index: "books".to_string(),
            minting_by: Some(rival),
        };
        answers.push(node.handle_client_op(ask).await.resolve().await);
    }
    let record = answers[0].as_ref().expect("the record");
    assert_eq!(
        (&record["state"], &record["version"]),
        (&json!("dropped"), &json!(5))
    );
    assert!(
        matches!(answers[1], Err(OrchestratorError::SchemaBeingMinted { .. })),
        "{answers:?}"
    );
    let rivals = node.mint_rivals["books"].clone();
    assert!(rivals.contains(&winner) && rivals.contains(&loser));
}

/// A drop told to a node is recorded there whether or not it held the index, and one made again
/// above it is left alone.
#[tokio::test]
async fn a_drop_is_recorded_where_the_index_was_never_held() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut node = node_on(dir.path()).await.expect("a first start");
    assert_eq!(node.create_initial_shards(2).await, 2);
    let schema = |version| {
        let mut schema = IndexSchema {
            version,
            ..Default::default()
        };
        let title = FieldDef::new("title".to_string(), TantivyFieldType::Text);
        schema.fields.insert("title".to_string(), title);
        schema
    };
    let share = |body| ClientOp::Write {
        spent_ms: None,
        index: "books".to_string(),
        id: "d1".to_string(),
        routing_key: None,
        doc: json!({"title": "Dune"}),
        forwarded: true,
        schema_body: Some(Box::new(body)),
        tenant: None,
    };

    let delete = ClientOp::DeleteIndex {
        index: "books".to_string(),
        delete_schema: true,
        dropped_at: 5,
    };
    let answer = node.handle_client_op(delete).await.resolve().await;
    assert_eq!(answer.expect("nothing to fail at")["dropped_at"], 5);
    // A write from before the drop, sent on by a node that had not heard of it yet.
    let late = node
        .handle_client_op(share(schema(5)))
        .await
        .resolve()
        .await;
    let late = late.expect_err("it would bring the index back");
    assert_eq!(late.verdict(), RemoteVerdict::Unavailable, "{late}");
    assert!(late.caller_message().contains("was dropped"), "{late}");
    assert_eq!(node.dropped_here("books").await, 5);

    let again = node
        .handle_client_op(share(schema(6)))
        .await
        .resolve()
        .await;
    again.expect("made again above the drop");
    let finished = node.orch_finish_drop("books", 5).await.expect("answered");
    assert_eq!(finished, json!(false));
    let held = node.durable_schema("books").await.expect("read");
    assert_eq!(held.expect("still there").version, 6);
    let finished = node.orch_finish_drop("books", 6).await.expect("answered");
    assert_eq!(finished, json!(true), "a drop it had missed");
    node.shutdown_all_shards().await.expect("shutdown");
}

/// An index is made again above the highest record of its drop on any shard, whichever shard is
/// read first: one made since the drop has none, and each refuses a schema at or below its own.
#[tokio::test]
async fn an_index_is_made_again_above_every_shards_record() {
    for recorded_on in 0..2 {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut node = node_on(dir.path()).await.expect("a first start");
        assert_eq!(node.create_initial_shards(2).await, 2);
        let store = node.shards.values().nth(recorded_on).expect("a shard");
        let store = store.store.clone().expect("a store");
        for index in ["books", "films"] {
            store.drop_index(index, 5).expect("recorded");
        }

        let written = node.handle_client_op(first_write("books")).await;
        written.resolve().await.expect("minted");
        let held = node.durable_schema("books").await.expect("read");
        assert_eq!(held.expect("made").version, 6);

        let declared = NodeOrchestrator::checked_declaration({
            let mut schema = IndexSchema::default();
            let title = FieldDef::new("title".to_string(), TantivyFieldType::Text);
            schema.fields.insert("title".to_string(), title);
            schema
        });
        let declared = declared.expect("valid");
        let ready = node.orch_prepare_schema("films", declared, false).await;
        let ready: SchemaReadiness =
            serde_json::from_value(ready.expect("prepare")).expect("a readiness");
        assert_eq!(ready.current.expect("the drop's record").version, 5);
        node.shutdown_all_shards().await.expect("shutdown");
    }
}

/// A race to mint one index is won by the lowest node id, and every contender agrees on it.
///
/// Each contender runs the same function over the others' ids, so the one with the lowest id
/// finds no one to yield to and every other one yields to it — one schema, with nothing
/// exchanged but the ids the canvass already carried.
#[test]
fn the_lowest_node_id_wins_a_race_to_mint() {
    let mut ids: Vec<Uuid> = (0..4).map(|_| Uuid::new_v4()).collect();
    ids.sort();
    let lowest = ids[0];

    for me in &ids {
        let rivals = ids.iter().copied().filter(|id| id != me);
        let verdict = mint_winner(*me, rivals);
        if *me == lowest {
            assert_eq!(verdict, None, "the lowest id mints");
        } else {
            assert_eq!(
                verdict,
                Some(lowest),
                "every other contender yields to the lowest"
            );
        }
    }
    assert_eq!(mint_winner(lowest, []), None, "no rivals, no race");
}

/// A write creates an index only on its first hop, and with no schema carried: a forwarded share
/// asks its sender for one.
#[tokio::test]
async fn only_a_first_hop_with_no_schema_creates_an_index() {
    let dir = tempfile::tempdir().expect("temp dir");
    let orchestrator = clustered_orchestrator(dir.path()).await;
    let creates = async |op: &ClientOp| orchestrator.index_to_mint(op).await;

    assert_eq!(
        creates(&first_write("books")).await.as_deref(),
        Some("books")
    );
    let bulk = ClientOp::BulkWrite {
        spent_ms: None,
        index: "books".to_string(),
        docs: Vec::new(),
        forwarded: false,
        schema_body: None,
        tenant: None,
    };
    assert_eq!(creates(&bulk).await.as_deref(), Some("books"));

    let mut forwarded = first_write("books");
    if let ClientOp::Write { forwarded: f, .. } = &mut forwarded {
        *f = true;
    }
    assert_eq!(creates(&forwarded).await, None);

    let mut carried = first_write("books");
    if let ClientOp::Write { schema_body, .. } = &mut carried {
        let mut schema = IndexSchema::default();
        schema.fields.insert(
            "title".to_string(),
            FieldDef::new("title".to_string(), TantivyFieldType::Text),
        );
        *schema_body = Some(Box::new(schema));
    }
    assert_eq!(creates(&carried).await, None);

    let read = ClientOp::GetRawSchema {
        index: "books".to_string(),
        minting_by: None,
    };
    assert_eq!(creates(&read).await, None);
}

/// A first write to an index whose schema is being declared waits for the declaration, and takes
/// it. Run between the two phases, it built the index from its own document on the nodes it
/// reached, and the declaration on the rest. A change that finds the index being created waits
/// in its turn: it is told the index is busy.
#[tokio::test]
async fn a_first_write_and_a_declaration_of_its_index_take_turns() {
    for clustered in [false, true] {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut node = match clustered {
            true => clustered_orchestrator(dir.path()).await,
            false => node_on(dir.path()).await.expect("a first start"),
        };
        assert_eq!(node.create_initial_shards(1).await, 1);
        node.minting.insert("minted".to_string(), 1);
        let node = <NodeOrchestrator as kameo::actor::Spawn>::spawn(node);
        let ask = async |op: ClientOp| node.ask(OnActor::in_request(op)).await;

        let mut schema = IndexSchema::default();
        for (name, kind) in [
            ("id", TantivyFieldType::Text),
            ("title", TantivyFieldType::String),
        ] {
            let field = FieldDef::new(name.to_string(), kind);
            schema.fields.insert(name.to_string(), field);
        }
        schema.version = 1;
        let change = Uuid::new_v4();
        let prepare = |index: &str| ClientOp::PrepareSchema {
            index: index.to_string(),
            schema: schema.clone(),
            change,
        };
        let ready = ask(prepare("minted")).await.expect("an answer");
        assert_eq!(ready["busy"], true, "{ready}");

        for (index, end) in [
            (
                "declared",
                ClientOp::ApplySchema {
                    index: "declared".to_string(),
                    schema: schema.clone(),
                    check_quota: false,
                    change,
                },
            ),
            (
                "given_up",
                ClientOp::ReleaseSchemaChange {
                    index: "given_up".to_string(),
                    change,
                },
            ),
        ] {
            let ready = ask(prepare(index)).await.expect("an answer");
            assert_eq!(ready["busy"], false, "{ready}");
            let (writer, op) = (node.clone(), OnActor::in_request(first_write(index)));
            let write = tokio::spawn(async move { writer.ask(op).await });
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(!write.is_finished(), "{index}: it did not wait");
            ask(end).await.expect("the change ends");
            let written = tokio::time::timeout(Duration::from_secs(3), write).await;
            let written = written.expect("it goes on").expect("its task");
            written.expect("written");

            let held = ClientOp::GetRawSchema {
                index: index.to_string(),
                minting_by: None,
            };
            let held = ask(held).await.expect("created");
            // Text is what a first write takes a word to be, where no declaration says otherwise.
            let expected = match index {
                "declared" => "string",
                _ => "text",
            };
            assert_eq!(held["fields"]["title"]["field_type"], expected, "{held}");
        }
    }
}

/// A first write whose documents are all refused creates nothing. The index it left behind held
/// its key alone, so every field of the corrected write was an addition to it: stored, listed,
/// and never searchable.
#[tokio::test]
async fn a_first_write_that_is_refused_creates_no_index() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut node = node_on(dir.path()).await.expect("a first start");
    assert_eq!(node.create_initial_shards(2).await, 2);
    let bulk = |docs: &[JsonValue]| ClientOp::BulkWrite {
        spent_ms: None,
        index: "films".to_string(),
        docs: serde_json::from_value(json!(docs)).expect("a batch"),
        forwarded: false,
        schema_body: None,
        tenant: None,
    };
    let write = |doc: JsonValue| {
        let mut op = first_write("books");
        if let ClientOp::Write { doc: held, .. } = &mut op {
            *held = doc;
        }
        op
    };
    // A document that names another key than it is stored under is refused.
    let (bad, good) = (json!({"id": 2, "title": "Dune"}), json!({"title": "Dune"}));

    let refused = node.handle_client_op(write(bad.clone())).await;
    let refused = refused.resolve().await.expect_err("another key");
    assert_eq!(refused.verdict(), RemoteVerdict::BadRequest, "{refused}");
    let all_bad = [
        json!({"id": "1", "doc": bad}),
        json!({"id": "3", "doc": bad}),
    ];
    let answer = node.handle_client_op(bulk(&all_bad)).await.resolve().await;
    let answer = answer.expect("an answer for each document");
    assert_eq!(
        answer["errors"].as_array().map(Vec::len),
        Some(2),
        "{answer}"
    );
    for index in ["books", "films"] {
        let held = node.durable_schema(index).await.expect("a lookup");
        assert!(held.is_none(), "{index}: {held:?}");
    }

    let written = node.handle_client_op(write(good.clone())).await;
    written.resolve().await.expect("the corrected write");
    // One document of a batch is enough to create the index, from the documents it takes.
    let mixed = [
        json!({"id": "1", "doc": bad}),
        json!({"id": "2", "doc": good}),
    ];
    let answer = node.handle_client_op(bulk(&mixed)).await.resolve().await;
    let answer = answer.expect("an answer for each document");
    assert_eq!(
        answer["errors"].as_array().map(Vec::len),
        Some(1),
        "{answer}"
    );
    for index in ["books", "films"] {
        let held = node.durable_schema(index).await.expect("a lookup");
        let held = held.expect("created");
        assert!(held.fields["title"].indexed, "{index}: {held:?}");
    }
}

/// A write that yielded to a peer creating the same index creates it after all when that peer
/// did not: its document was refused, and nobody else is creating the index.
#[tokio::test]
async fn a_write_that_yielded_creates_the_index_its_winner_did_not() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut orchestrator = clustered_orchestrator(dir.path()).await;
    assert_eq!(orchestrator.create_initial_shards(1).await, 1);
    orchestrator.minting.insert("books".to_string(), 1);
    let rivals = std::collections::BTreeSet::from([Uuid::nil()]);
    orchestrator.mint_rivals.insert("books".to_string(), rivals);
    let orchestrator = <NodeOrchestrator as kameo::actor::Spawn>::spawn(orchestrator);
    let started = Instant::now();
    orchestrator
        .ask(MintAfterCanvass {
            index: "books".to_string(),
            op: first_write("books"),
            lookup: PeerSchemaLookup::NoneHeld { dropped_at: 0 },
            counted: true,
            started,
        })
        .await
        .expect("the actor answers")
        .resolve()
        .await
        .expect("written");
    assert!(started.elapsed() < Duration::from_secs(3));
}

/// A first write to a new index waits on its peers before it runs, and that wait is part of the
/// request. Run on a clock started afresh, a write whose client had been answered "too late" was
/// stored all the same, and its forwards told the peers none of the budget was spent.
#[tokio::test]
async fn a_first_write_whose_canvass_spent_its_budget_does_not_run() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut orchestrator = clustered_orchestrator(dir.path()).await;
    assert_eq!(orchestrator.create_initial_shards(1).await, 1);
    orchestrator.read_budget = Some(Duration::from_millis(500));
    orchestrator.minting.insert("books".to_string(), 1);
    let orchestrator = <NodeOrchestrator as kameo::actor::Spawn>::spawn(orchestrator);

    let after = |canvass: Duration| MintAfterCanvass {
        index: "books".to_string(),
        op: first_write("books"),
        lookup: PeerSchemaLookup::NoneHeld { dropped_at: 0 },
        counted: true,
        started: Instant::now().checked_sub(canvass).expect("a past instant"),
    };
    let late = orchestrator
        .ask(after(Duration::from_secs(2)))
        .await
        .expect("the actor answers")
        .resolve()
        .await;
    assert!(
        matches!(late, Err(OrchestratorError::ReadDeadlineExpired { .. })),
        "{late:?}"
    );
    // Nothing is left behind: the index is not being created any more, and does not exist.
    let asked = orchestrator
        .ask(OnActor::in_request(ClientOp::GetRawSchema {
            index: "books".to_string(),
            minting_by: None,
        }))
        .await
        .expect("a lookup");
    assert_eq!(asked, JsonValue::Null);

    let in_time = orchestrator
        .ask(after(Duration::ZERO))
        .await
        .expect("the actor answers")
        .resolve()
        .await;
    assert!(in_time.is_ok(), "{in_time:?}");
}

/// While this node's ring lacks a member's shards, it takes part in creating no index: not by a
/// first write of its own, not in a peer's canvass for one, not in a declaration. A lookup that
/// creates nothing is answered, and so is all that concerns an index it holds (AA16).
#[tokio::test]
async fn no_index_is_created_while_the_ring_is_partial() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut orchestrator = clustered_orchestrator(dir.path()).await;
    assert_eq!(orchestrator.create_initial_shards(1).await, 1);
    let orchestrator = <NodeOrchestrator as kameo::actor::Spawn>::spawn(orchestrator);
    let silent = Uuid::new_v4();
    let ring_lacks = async |gap: Option<RingGap>| {
        let ring = ConsistentRing::new();
        let topology = Topology {
            ring: Arc::new(ring),
            gap,
        };
        orchestrator
            .ask(UpdateTopology { topology })
            .await
            .expect("told");
    };
    let mint = async |index: &str| {
        orchestrator
            .ask(MintAfterCanvass {
                index: index.to_string(),
                op: first_write(index),
                lookup: PeerSchemaLookup::NoneHeld { dropped_at: 0 },
                counted: false,
                started: Instant::now(),
            })
            .await
            .expect("the actor answers")
            .resolve()
            .await
    };
    let ask = async |op: ClientOp| orchestrator.ask(OnActor::in_request(op)).await;
    let held_by_peer = |index: &str, minting_by| ClientOp::GetRawSchema {
        index: index.to_string(),
        minting_by,
    };
    let declare = |index: &str| ClientOp::PrepareSchema {
        index: index.to_string(),
        schema: {
            let mut schema = IndexSchema::default();
            for name in ["id", "title"] {
                let field = FieldDef::new(name.to_string(), TantivyFieldType::Text);
                schema.fields.insert(name.to_string(), field);
            }
            schema
        },
        change: Uuid::new_v4(),
    };

    mint("films").await.expect("the ring is whole");

    ring_lacks(Some(RingGap {
        silent: vec![silent],
        unmet: 0,
    }))
    .await;
    let refused = mint("books").await.expect_err("a partial ring");
    assert_eq!(refused.verdict(), RemoteVerdict::Unavailable);
    assert!(
        refused.to_string().contains(&silent.to_string()),
        "{refused}"
    );
    let rival = Some(Uuid::new_v4());
    assert!(ask(held_by_peer("books", rival)).await.is_err());
    assert!(ask(declare("books")).await.is_err());

    let absent = ask(held_by_peer("books", None)).await;
    assert_eq!(absent.expect("a lookup"), JsonValue::Null);
    mint("films").await.expect("an index that exists");
    ask(held_by_peer("films", rival)).await.expect("its schema");
    ask(declare("films")).await.expect("a change to it");

    ring_lacks(None).await;
    ask(held_by_peer("books", rival)).await.expect("none held");
    ask(declare("books")).await.expect("a new index");
}

/// A forward to a peer is handed back to run off the mailbox, never awaited inside it.
///
/// Awaited inside, two nodes forwarding to each other at once each waited on the other's
/// mailbox until the 60 s peer timeout — every bulk write sent through all three nodes at once
/// stalled. The one-hop bound is kept, and still answers at once: a node that was itself
/// forwarded to refuses rather than forwarding on.
#[tokio::test]
async fn a_forward_runs_off_the_mailbox() {
    let dir = tempfile::tempdir().expect("temp dir");
    let orchestrator = clustered_orchestrator(dir.path()).await;
    let target = Uuid::new_v4();
    let delete = |forwarded| ClientOp::Delete {
        spent_ms: None,
        index: "books".to_string(),
        id: "d1".to_string(),
        routing_key: None,
        forwarded,
    };

    assert!(
        matches!(
            orchestrator.forward_later(target, false, delete(true), None),
            Answer::Later(_)
        ),
        "a first hop's forward must be deferred"
    );
    match orchestrator.forward_later(target, true, delete(true), None) {
        Answer::Now(Err(err)) => {
            assert!(err.to_string().contains("disagree about who owns it"));
            assert_eq!(err.verdict(), RemoteVerdict::Unavailable);
        }
        Answer::Now(Ok(v)) => panic!("a second hop must be refused, got {v}"),
        Answer::Later(_) => panic!("a second hop is refused at once, not deferred"),
    }
}

/// A shard whose owner is not known is "not now": the shard map is still forming, and the same
/// request runs once it has. Told as a missing thing or a failure, a client did not send it again.
/// A coordinator that gave no answer is said to have given none, not read as "nobody owns it".
#[tokio::test]
async fn an_operation_whose_shard_has_no_known_owner_is_refused_as_not_now() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut orchestrator = clustered_orchestrator(dir.path()).await;
    let delete = || ClientOp::Delete {
        spent_ms: None,
        index: "books".to_string(),
        id: "d1".to_string(),
        routing_key: None,
        forwarded: false,
    };
    let coordinator =
        <crate::cluster_coordinator::ClusterCoordinator as kameo::actor::Spawn>::spawn(
            crate::cluster_coordinator::ClusterCoordinator::new(crate::DistributedCluster::new(
                crate::config::ClusterConfig::default(),
                Uuid::new_v4(),
                "TST".to_string(),
                libp2p::identity::Keypair::generate_ed25519(),
                64 * 1024 * 1024,
                60,
            )),
        );
    orchestrator.set_coordinator(coordinator.clone());
    orchestrator.set_remote_peer_pool(Arc::new(RemotePeerPool::new()));

    let refusal = async || {
        let refused = orchestrator
            .forward_later(Uuid::new_v4(), false, delete(), None)
            .resolve()
            .await
            .expect_err("nobody to forward to");
        assert_eq!(refused.verdict(), RemoteVerdict::Unavailable);
        refused.to_string()
    };
    let unclaimed = refusal().await;
    assert!(unclaimed.contains("no node claims it"), "{unclaimed}");

    coordinator.stop_gracefully().await.expect("stop");
    coordinator.wait_for_shutdown().await;
    let unasked = refusal().await;
    assert!(
        unasked.contains("the cluster coordinator did not answer"),
        "{unasked}"
    );
}

/// A peer's writes, shares and searches are served off the mailbox; what needs the actor is not.
///
/// The worker lane is where the router sends this node's own requests and where a peer's go
/// now, on the peer lane. An op that must write a schema or edit actor state has to stay on the
/// actor: offered to a worker it would only be handed back, and a config edit or index delete
/// run anywhere else would race the actor's own changes.
#[test]
fn only_what_a_worker_can_serve_leaves_the_mailbox() {
    let index = || "books".to_string();
    for op in [
        first_write("books"),
        ClientOp::BulkWrite {
            spent_ms: None,
            index: index(),
            docs: Vec::new(),
            forwarded: true,
            schema_body: None,
            tenant: None,
        },
        ClientOp::BulkDelete {
            spent_ms: None,
            index: index(),
            docs: Vec::new(),
            forwarded: true,
        },
        ClientOp::Search {
            spent_ms: None,
            wait_ms: None,
            index: index(),
            query: "*".to_string(),
            limit: None,
            offset: None,
            fields: None,
            sort: None,
            array_limit: None,
            match_elements: false,
            metrics: None,
            grep: None,
        },
        // Asks the peers when the schema is not held here; see
        // `a_config_this_node_does_not_hold_is_asked_of_its_peers`.
        ClientOp::GetConfig {
            index: index(),
            paths_under: None,
        },
    ] {
        assert!(worker_eligible(&op), "a worker must serve {op:?}");
    }
    for op in [
        ClientOp::DeleteIndex {
            index: index(),
            delete_schema: false,
            dropped_at: 0,
        },
        ClientOp::GetRawSchema {
            index: index(),
            minting_by: None,
        },
    ] {
        assert!(!worker_eligible(&op), "{op:?} must stay on the actor");
    }
}

/// A peer's dropped-index record, or a schema with no fields, is no schema to a canvass.
///
/// Adopted as one, the asking node counted the index as existing, so every field of the write
/// that asked became an addition — recorded, not searchable. A peer on an older build still
/// sends the record, so the asking side judges it rather than relying on the answer.
#[test]
fn a_canvass_reads_a_dropped_record_as_no_schema() {
    let mut live = IndexSchema::default();
    live.fields.insert(
        "title".to_string(),
        FieldDef::new("title".to_string(), TantivyFieldType::Text),
    );
    let as_answer = |schema: &IndexSchema| serde_json::to_value(schema).expect("serializes");

    let held = held_schema(as_answer(&live)).expect("a readable answer");
    assert!(
        held.is_some_and(|s| s.fields.contains_key("title")),
        "a live schema is held"
    );

    let mut dropped = live.clone();
    dropped.state = storage::SchemaState::Dropped;
    dropped.fields.clear();
    assert!(matches!(held_schema(as_answer(&dropped)), Ok(None)));

    let mut dropped_with_fields = live.clone();
    dropped_with_fields.state = storage::SchemaState::Dropped;
    assert!(
        matches!(held_schema(as_answer(&dropped_with_fields)), Ok(None)),
        "the state decides, not whether fields happen to be present"
    );

    assert!(matches!(
        held_schema(as_answer(&IndexSchema::default())),
        Ok(None)
    ));
    assert!(matches!(held_schema(JsonValue::Null), Ok(None)));
    assert!(
        held_schema(json!({"fields": "not a map"})).is_err(),
        "an unreadable answer is not \"none\": it must not license sampling"
    );
}

/// A field a write added has no column: a value its type cannot hold widens it rather than
/// refusing the document. A field someone declared still refuses it.
#[test]
fn a_learned_field_widens_where_a_declared_one_refuses() {
    let mut schema = IndexSchema::default();
    schema.fields.insert(
        "reading".to_string(),
        FieldDef::new_learned("reading".to_string(), TantivyFieldType::I64),
    );
    let mut declared = FieldDef::new("count".to_string(), TantivyFieldType::I64);
    declared.indexed = false;
    schema.fields.insert("count".to_string(), declared);

    let widened = validate_document("d1", &json!({"reading": 2.5}), &schema);
    assert!(widened.validation_error.is_none(), "{widened:?}");
    assert_eq!(
        widened.new_fields,
        vec![("reading".to_string(), TantivyFieldType::F64)]
    );
    let text = validate_document("d2", &json!({"reading": "high"}), &schema);
    assert!(text.validation_error.is_none(), "{text:?}");
    assert_eq!(
        text.new_fields,
        vec![("reading".to_string(), TantivyFieldType::Text)]
    );
    let fits = validate_document("d3", &json!({"reading": 7}), &schema);
    assert!(fits.validation_error.is_none() && fits.new_fields.is_empty());

    let refused = validate_document("d4", &json!({"count": "many"}), &schema);
    assert!(
        refused.validation_error.is_some(),
        "a declared type stays strict: {refused:?}"
    );
}

/// A merged search says which schema its nodes searched under: the one, when they agree, and
/// each of them beside a note when they do not.
#[test]
fn a_merged_search_says_whether_its_nodes_searched_one_schema() {
    let answer = |version: u64, thumbprint: &str| json!({"hits": [], "stats": {"schema": {"version": version, "thumbprint": thumbprint}}});
    let mut seen = std::collections::BTreeSet::new();
    seen.extend(searched_schema(&answer(3, "00000000000000aa")));
    seen.extend(searched_schema(&answer(3, "00000000000000aa")));
    let mut merged = json!({"hits": [], "stats": {}});
    assert!(!attach_searched_schema(&mut merged, &seen));
    assert_eq!(
        merged["stats"]["schema"],
        json!({"version": 3, "thumbprint": "00000000000000aa"})
    );
    assert!(merged.get(SCHEMA_DIVERGENCE_FIELD).is_none());

    seen.extend(searched_schema(&answer(2, "00000000000000bb")));
    let mut merged = json!({"hits": [], "stats": {}});
    assert!(attach_searched_schema(&mut merged, &seen));
    assert_eq!(
        merged[SCHEMA_DIVERGENCE_FIELD]["schemas"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "{merged}"
    );
    assert!(merged["stats"].get("schema").is_none());
}

/// A peer's dropped record is no schema, but its version is what a mint has to go above.
#[test]
fn a_dropped_record_answer_gives_its_version() {
    assert_eq!(
        dropped_version(&json!({"state": "dropped", "version": 6, "fields": {}})),
        6
    );
    assert_eq!(
        dropped_version(&json!({"state": "active", "version": 6})),
        0
    );
    assert_eq!(dropped_version(&JsonValue::Null), 0);
}

/// A store error keeps its verdict on the way out: copied to every caller of a failed batch, and
/// carried out of the blocking pool. Both used to become a message under an I/O or serialization
/// error, which answers 500 whatever the store said.
#[tokio::test]
async fn a_store_error_keeps_its_verdict() {
    let errors = || {
        vec![
            StoreError::IndexNotFound("docs".to_string()),
            StoreError::WriterClosed("docs".to_string()),
            StoreError::WriterPanicked("docs".to_string()),
            StoreError::InvalidIndexName("a b".to_string()),
            StoreError::InvalidFieldValue {
                field: "bytes".to_string(),
                reason: "999 is not a byte".to_string(),
            },
        ]
    };
    for error in errors() {
        let original = OrchestratorError::Storage(error.duplicate()).verdict();
        assert_eq!(
            OrchestratorError::Storage(error.duplicate()).verdict(),
            OrchestratorError::Storage(error).verdict()
        );
        assert_ne!(original, RemoteVerdict::ServerFault, "{original:?}");
    }
    for error in errors() {
        let expected = OrchestratorError::Storage(error.duplicate()).verdict();
        let carried = super::orchestrator::blocking(move || Err::<(), _>(error))
            .await
            .expect_err("the store's error");
        assert_eq!(carried.verdict(), expected);
    }
}

/// A node holds no index when it has no schema for it or only the record of its drop; a schema
/// with fields is an index, however empty of documents.
#[test]
fn no_schema_and_a_dropped_one_are_no_index() {
    use super::search::holds_no_index;
    assert!(holds_no_index(&IndexSchema::default()));

    let mut held = IndexSchema::default();
    held.fields.insert(
        "title".to_string(),
        FieldDef::new("title".to_string(), TantivyFieldType::Text),
    );
    assert!(!holds_no_index(&held));

    held.state = storage::SchemaState::Dropped;
    assert!(holds_no_index(&held));
}

/// A broadcast source that holds no such index is told apart from one that failed, whether it
/// answered here or across the wire — the merge answers 404 only when every source says so,
/// and counts no failure for a node that has not heard of the index yet.
#[test]
fn a_missing_index_is_told_apart_from_a_failure_across_the_wire() {
    use super::search::holds_no_such_index;
    let over_the_wire = |err: OrchestratorError| -> OrchestratorError {
        serde_json::from_value(serde_json::to_value(&err).expect("serialize")).expect("deserialize")
    };

    let missing = || OrchestratorError::Storage(StoreError::IndexNotFound("docs".to_string()));
    assert!(holds_no_such_index(&missing()));
    assert!(holds_no_such_index(&over_the_wire(missing())));
    assert_eq!(missing().caller_message(), "index 'docs' does not exist");

    let failed = || OrchestratorError::Storage(StoreError::WriterClosed("docs".to_string()));
    assert!(!holds_no_such_index(&failed()));
    assert!(!holds_no_such_index(&over_the_wire(failed())));
    assert!(!holds_no_such_index(&OrchestratorError::PeerUnreachable {
        message: "gone".to_string()
    }));
}

/// A min or max is refused before any shard runs for every field a shard would refuse, and for
/// the text and string fields a sort would approximate instead (ROADMAP K1): their fast column
/// answers a metric with a null that reads as "no data".
#[test]
fn a_metric_the_engine_cannot_answer_is_refused_before_any_shard_runs() {
    let mut schema = IndexSchema::default();
    for (name, field_type, fast) in [
        ("rank", TantivyFieldType::I64, None),
        ("seen", TantivyFieldType::Date, None),
        ("slow", TantivyFieldType::I64, Some(false)),
        ("title", TantivyFieldType::Text, None),
        ("status", TantivyFieldType::String, Some(true)),
        ("addr", TantivyFieldType::Ip, Some(true)),
    ] {
        let mut def = FieldDef::new(name.to_string(), field_type);
        def.fast = fast;
        schema.fields.insert(name.to_string(), def);
    }
    let mut ghost = FieldDef::new("rank_copy".to_string(), TantivyFieldType::I64);
    ghost.ghost = Some(storage::Ghost {
        source: "rank".to_string(),
        when: None,
        functions: Vec::new(),
    });
    schema.fields.insert("rank_copy".to_string(), ghost);

    let refusal = |field: &str| {
        unmeasurable_metric_field(
            &schema,
            Some(&storage::MetricsSpec {
                min: vec!["rank".to_string()],
                max: vec![field.to_string()],
                ..Default::default()
            }),
        )
    };
    assert!(refusal("rank").is_none());
    assert!(refusal("seen").is_none());
    for (field, says) in [
        ("slow", "declared fast"),
        ("title", "no min or max"),
        ("status", "no min or max"),
        ("addr", "no min or max"),
        ("rank_copy", "ghost"),
        ("id", "document key"),
        ("missing", "no column of that name"),
    ] {
        let Some(OrchestratorError::UnmeasurableField {
            field: named,
            reason,
        }) = refusal(field)
        else {
            panic!("'{field}' must be refused");
        };
        assert_eq!(named, field);
        assert!(reason.contains(says), "'{field}': {reason}");
    }
    assert!(
        unmeasurable_metric_field(
            &IndexSchema::default(),
            Some(&storage::MetricsSpec::default())
        )
        .is_none(),
        "an index whose schema is not known yet is left to its shards"
    );
}

/// A count of values is refused before any shard runs where a shard would have nothing to count
/// from (ROADMAP A10): text holds words, a number needs its column, the key is one per document.
/// A string ghost counts — that is how a path is counted by directory.
#[test]
fn a_values_count_the_engine_cannot_answer_is_refused_before_any_shard_runs() {
    let mut schema = IndexSchema::default();
    for (name, field_type, fast) in [
        ("rank", TantivyFieldType::I64, None),
        ("slow", TantivyFieldType::I64, Some(false)),
        ("title", TantivyFieldType::Text, None),
        ("status", TantivyFieldType::String, None),
        ("flag", TantivyFieldType::Boolean, None),
        ("addr", TantivyFieldType::Ip, Some(true)),
        ("path", TantivyFieldType::String, None),
    ] {
        let mut def = FieldDef::new(name.to_string(), field_type);
        def.fast = fast;
        schema.fields.insert(name.to_string(), def);
    }
    let mut ghost = FieldDef::new("path_dir".to_string(), TantivyFieldType::Text);
    ghost.tokenizer = Some("raw".to_string());
    ghost.ghost = Some(storage::Ghost {
        source: "path".to_string(),
        when: None,
        functions: Vec::new(),
    });
    schema.fields.insert("path_dir".to_string(), ghost);

    let asked = |field: &str, top: Option<usize>| {
        unmeasurable_metric_field(
            &schema,
            Some(&storage::MetricsSpec {
                values: vec![field.to_string()],
                top,
                ..Default::default()
            }),
        )
    };
    for field in ["rank", "status", "flag", "path_dir"] {
        assert!(asked(field, None).is_none(), "'{field}' counts");
    }
    for (field, says) in [
        ("slow", "declared fast"),
        ("title", "words, not values"),
        ("addr", "no values to count"),
        ("id", "document key"),
        ("missing", "no column of that name"),
    ] {
        let Some(OrchestratorError::UncountableField {
            field: named,
            reason,
        }) = asked(field, None)
        else {
            panic!("'{field}' must be refused");
        };
        assert_eq!(named, field);
        assert!(reason.contains(says), "'{field}': {reason}");
    }
    for top in [0, storage::MAX_VALUES_TOP + 1] {
        assert!(
            matches!(
                asked("status", Some(top)),
                Some(OrchestratorError::Validation(_))
            ),
            "top {top}"
        );
    }
    assert_eq!(
        storage::MAX_VALUES_TOP,
        cameodb_mcp::MAX_VALUES_TOP,
        "the MCP schema's bound is the engine's"
    );
}

/// The notes about a returned field are told from those about the query by what they say, so the
/// two are kept in step here.
#[test]
fn a_note_about_a_returned_field_names_it() {
    let schema: IndexSchema = serde_json::from_value(json!({"fields": {"title": {"type": "text"},
            "title_rev": {"type": "text", "ghost": {"source": "title", "fn": "reverse"}}}}))
    .expect("schema");
    let asked = ["title", "odd ' name", "title_rev"].map(String::from);
    let notes = super::search::unknown_projection_fields(&schema, Some(&asked));
    let named: Vec<_> = notes
        .iter()
        .map(|note| super::projected_field(note))
        .collect();
    assert_eq!(named, [Some("odd ' name"), Some("title_rev")], "{notes:?}");
    assert_eq!(
        super::projected_field("a value did not match its field"),
        None
    );
}

/// A clause one node dropped is the cluster's to report. A field to return that one node has not
/// learned yet is not missing from the index, and MCP would refuse the query over it.
#[test]
fn a_broadcast_reports_a_returned_field_only_when_no_node_has_it() {
    let schema = |fields| serde_json::from_value(json!({"fields": fields})).expect("schema");
    let (ahead, behind): (IndexSchema, IndexSchema) = (
        schema(json!({"title": {"type": "text"}, "colour": {"type": "text"}})),
        schema(json!({"title": {"type": "text"}})),
    );
    let asked = ["title", "colour", "nowhere"].map(String::from);
    let mut stats = BroadcastStats::default();
    let mut blocks = Vec::new();
    for (schema, clause) in [(&ahead, None), (&behind, Some("a dropped clause"))] {
        let mut notes = super::search::unknown_projection_fields(schema, Some(&asked));
        notes.extend(clause.map(String::from));
        let mut answer = json!({"hits": [], "total_hits": 1, "_discarded_clauses": notes});
        super::router::push_hits(Uuid::nil(), &mut answer, &mut blocks, &mut stats);
    }
    let reported = stats.discarded_clauses();
    let fields: Vec<_> = reported
        .iter()
        .map(|note| super::projected_field(note))
        .collect();
    assert_eq!(fields, [Some("nowhere"), None], "{reported:?}");
}

/// Each node's `metrics` fold into one answer as the broadcast merge takes its sources in
/// (ROADMAP K2): lowest low, highest high, a node that matched nothing changing neither.
#[test]
fn a_broadcast_merges_each_nodes_metrics_into_one() {
    let mut stats = BroadcastStats::default();
    let mut blocks = Vec::new();
    for mut answer in [
        json!({"hits": [], "total_hits": 3,
               "metrics": {"min": {"rank": 4}, "max": {"seen": "2026-01-02T00:00:00Z"}}}),
        json!({"hits": [], "total_hits": 0,
               "metrics": {"min": {"rank": null}, "max": {"seen": null}}}),
        json!({"hits": [], "total_hits": 2,
               "metrics": {"min": {"rank": -7}, "max": {"seen": "2026-03-01T00:00:00Z"}}}),
        // A node on a build without metrics answers without the key.
        json!({"hits": [], "total_hits": 1}),
    ] {
        super::router::push_hits(Uuid::nil(), &mut answer, &mut blocks, &mut stats);
    }
    assert_eq!(stats.total_hits_sum, 6);
    assert_eq!(
        stats.metrics,
        Some(json!({"min": {"rank": -7}, "max": {"seen": "2026-03-01T00:00:00Z"}}))
    );
}

/// `GET /_indexes` is what this node holds, so this node answers it: asked of every node, a hung
/// peer held it up, and a peer's listing stood in when this node's own failed.
#[test]
fn a_nodes_own_listing_is_not_asked_of_its_peers() {
    use super::router::is_answered_here;
    for include_data_size in [true, false] {
        assert!(is_answered_here(&ClientOp::ListIndexes {
            include_data_size
        }));
        let everywhere = ClientOp::ListClusterIndexes { include_data_size };
        assert!(!is_answered_here(&everywhere));
    }
}

/// A cluster's answer accounts for every shard of every node: one that failed on a node that
/// answered, and all of those on a node that did not (ROADMAP OB34).
#[test]
fn a_broadcast_accounts_for_every_nodes_shards() {
    let whole = json!({"stats": {"shards": {"total": 4, "responded": 4, "failed": 0}}});
    let part = json!({"stats": {"shards": {"total": 4, "responded": 3, "failed": 1}},
                      "errors": ["Shard a: index 'i' is damaged"]});
    let said = |coverage: Coverage| {
        let mut response = json!({"hits": []});
        coverage.attach(&mut response);
        response
    };

    let mut coverage = Coverage::default();
    coverage.answered(None, &whole);
    coverage.answered(Some(Uuid::nil()), &whole);
    coverage.holds_none();
    assert_eq!(
        said(coverage),
        json!({"hits": [], "stats": {
            "shards": {"total": 8, "responded": 8, "failed": 0},
            "nodes": {"contacted": 3, "failed": []},
        }}),
        "nothing missing, and no `errors` to say so"
    );

    let [lost, unknown, partial] = [1, 2, 3].map(Uuid::from_u128);
    let mut coverage = Coverage::default();
    coverage.local_failed(4, &OrchestratorError::Validation("why".into()));
    coverage.answered(Some(partial), &part);
    coverage.peer_failed(lost, 6, &"no answer in time");
    // Its shards are not in the map yet: counted as one, so that `failed` is not short of it.
    coverage.peer_failed(unknown, 0, &"no answer in time");
    let answer = said(coverage);
    assert_eq!(
        answer["stats"],
        json!({
            "shards": {"total": 15, "responded": 3, "failed": 12},
            "nodes": {"contacted": 4, "failed": ["this node", lost.to_string(), unknown.to_string()]},
        })
    );
    let errors = answer["errors"].as_array().expect("errors");
    assert_eq!(errors.len(), 4, "{answer}");
    assert_eq!(
        errors[1],
        format!("Remote node {partial}: Shard a: index 'i' is damaged")
    );
}

/// The nodes' grep reports are summed across a broadcast, and one partial node makes the answer
/// partial (ROADMAP Y6).
#[test]
fn a_broadcast_sums_each_nodes_grep_report() {
    let mut stats = BroadcastStats::default();
    let mut blocks = Vec::new();
    for mut answer in [
        json!({"hits": [], "total_hits": 3,
               "grep": {"candidates": 9, "verified": 9, "partial": false}}),
        json!({"hits": [], "total_hits": 2,
               "grep": {"candidates": 70, "verified": 50, "partial": true}}),
        // A node on a build without grep answers without the key.
        json!({"hits": [], "total_hits": 1}),
    ] {
        super::router::push_hits(Uuid::nil(), &mut answer, &mut blocks, &mut stats);
    }
    assert_eq!(
        stats.grep,
        Some(json!({"candidates": 79, "verified": 59, "partial": true}))
    );
}

/// An op from a peer that predates `spent_ms` carries none, and starts its clock on arrival; one
/// that carries it keeps it across the wire. Through `serde_json`, which has kameo's
/// missing-field rule — see `an_op_without_the_forwarded_flag_reads_as_a_first_hop`.
#[test]
fn an_op_without_spent_ms_reads_as_none_and_one_with_it_keeps_it() {
    let old: ClientOp = serde_json::from_str(
        r#"{"Write":{"index":"i","id":"d1","routing_key":null,"doc":{"t":1},"forwarded":true}}"#,
    )
    .expect("a Write from a peer that does not send `spent_ms`");
    assert_eq!(old.spent_ms(), None);

    let sent = ClientOp::Delete {
        index: "i".to_string(),
        id: "d1".to_string(),
        routing_key: None,
        forwarded: true,
        spent_ms: Some(840),
    };
    let wire = serde_json::to_string(&sent).unwrap();
    let read: ClientOp = serde_json::from_str(&wire).unwrap();
    assert_eq!(read.spent_ms(), Some(840));
}

/// An op sent inside a request carries what that request has spent; one sent outside any —
/// an internal call, with no client waiting — carries nothing (O4).
#[tokio::test]
async fn an_op_sent_from_a_request_carries_what_it_has_spent() {
    let op = || ClientOp::Delete {
        index: "i".to_string(),
        id: "d1".to_string(),
        routing_key: None,
        forwarded: true,
        spent_ms: None,
    };
    let started = Instant::now() - Duration::from_millis(300);
    let stamped = REQUEST_STARTED_AT
        .scope(started, async {
            let mut op = op();
            op.stamp_spent();
            op
        })
        .await;
    assert!(
        stamped.spent_ms().is_some_and(|ms| ms >= 300),
        "{:?}",
        stamped.spent_ms()
    );

    let mut internal = op();
    internal.stamp_spent();
    assert_eq!(internal.spent_ms(), None);
}

/// The peer's side (O4): an op arriving with its budget already spent is refused before it
/// runs, as the worker pool's dequeue check refuses a stale job; one with budget left counts
/// as having arrived when its request did; one with no `spent_ms` arrives now.
#[test]
fn a_peers_op_is_judged_against_its_requests_budget() {
    let budget = Some(Duration::from_millis(1_000));
    match peer_op_clock(Some(1_500), budget, None) {
        Err(OrchestratorError::ReadDeadlineExpired {
            waited_ms,
            budget_ms,
        }) => {
            assert!(waited_ms >= 1_500, "{waited_ms}");
            assert_eq!(budget_ms, 1_000);
        }
        other => panic!("expected the spent op refused, got {other:?}"),
    }

    let arrived = peer_op_clock(Some(400), budget, None).expect("budget left");
    assert!(arrived.elapsed() >= Duration::from_millis(400));

    let fresh = peer_op_clock(None, budget, None).expect("no spent_ms");
    assert!(fresh.elapsed() < Duration::from_millis(100));

    assert!(
        peer_op_clock(Some(60_000), None, None).is_ok(),
        "no budget, nothing refused"
    );
}

/// A share its sender waits on for less than the budget ends when the wait does: the rest of
/// the budget counts as spent. Judged against the peer's own budget — so a sender with a longer
/// timeout than this peer still gets its wait, not a refusal — and never extending a request
/// that has spent more than the wait leaves.
#[test]
fn a_waited_share_ends_where_its_sender_stops_waiting() {
    let budget = Some(Duration::from_millis(10_000));
    // 10s budget, waited on for 2s: starts 8s back, so 2s remain.
    let arrived = peer_op_clock(None, budget, Some(2_000)).expect("in budget");
    let left = Duration::from_millis(10_000).saturating_sub(arrived.elapsed());
    assert!(left <= Duration::from_millis(2_000), "{left:?}");
    assert!(left > Duration::from_millis(1_500), "{left:?}");

    // Spent more than the wait leaves: the spent clock stands.
    let arrived = peer_op_clock(Some(9_000), budget, Some(2_000)).expect("in budget");
    assert!(arrived.elapsed() >= Duration::from_millis(9_000));

    // A wait longer than this peer's budget is no reason to refuse.
    let arrived = peer_op_clock(Some(100), budget, Some(60_000)).expect("in budget");
    assert!(arrived.elapsed() < Duration::from_millis(1_000));

    // No budget here, nothing to shorten.
    let arrived = peer_op_clock(None, None, Some(2_000)).expect("no budget");
    assert!(arrived.elapsed() < Duration::from_millis(100));
}

/// The sender says the wait on a search share only.
#[test]
fn only_a_search_share_carries_its_wait() {
    let mut search = ClientOp::Search {
        index: "docs".into(),
        query: "*".into(),
        limit: Some(10),
        offset: None,
        fields: None,
        sort: None,
        array_limit: None,
        match_elements: false,
        metrics: None,
        grep: None,
        spent_ms: None,
        wait_ms: None,
    };
    search.set_wait(Duration::from_secs(5));
    assert_eq!(search.wait_ms(), Some(5_000));
}

/// And the clock the peer starts reaches its read pool: a search whose request had spent most
/// of its budget on the first node is refused at the pool once the wait there uses the rest.
#[test]
fn a_forwarded_reads_deadline_is_its_requests_deadline() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let arrived =
            peer_op_clock(Some(90), Some(Duration::from_millis(100)), None).expect("in budget");
        tokio::time::sleep(Duration::from_millis(20)).await;
        let read: Result<(), OrchestratorError> = REQUEST_STARTED_AT
            .scope(
                arrived,
                dispatch_read_pool(None, None, Some(Duration::from_millis(100)), || {}),
            )
            .await;
        assert!(
            matches!(read, Err(OrchestratorError::ReadDeadlineExpired { .. })),
            "a read on a fresh clock would have run: {read:?}"
        );
    });
}

// ---------------------------------------------------------------------------------------------
// Delete by query: the round loop (ROADMAP S1 pacing)
// ---------------------------------------------------------------------------------------------

use super::delete_query::{DeletesRounds, Pace, run_rounds};

/// A shard that deletes a round after a fixed delay, fails the nth round if told to, and
/// records every round it was given.
struct FakeShard {
    delay: Duration,
    fail_round: Option<usize>,
    rounds: std::sync::Mutex<Vec<usize>>,
}

impl FakeShard {
    fn new(delay: Duration, fail_round: Option<usize>) -> Self {
        Self {
            delay,
            fail_round,
            rounds: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn rounds(&self) -> Vec<usize> {
        self.rounds.lock().expect("rounds").clone()
    }
}

impl DeletesRounds for FakeShard {
    async fn delete_round(
        &self,
        _index: &str,
        ids: Vec<String>,
    ) -> Result<usize, OrchestratorError> {
        let n = {
            let mut rounds = self.rounds.lock().expect("rounds");
            rounds.push(ids.len());
            rounds.len()
        };
        tokio::time::sleep(self.delay).await;
        if self.fail_round == Some(n) {
            return Err(OrchestratorError::Io(std::io::Error::other(
                "writer thread closed",
            )));
        }
        Ok(ids.len())
    }
}

fn ids(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("d{i}")).collect()
}

fn pace(budget: Option<Duration>) -> Pace {
    Pace {
        started: Instant::now(),
        budget,
    }
}

/// Without a budget every id goes, in rounds of the share asked for, and nothing remains.
#[tokio::test]
async fn rounds_without_a_budget_delete_everything() {
    let shard = FakeShard::new(Duration::ZERO, None);
    let out = run_rounds(&shard, "idx", ids(2_500), 1_000, &pace(None)).await;
    assert_eq!(out.deleted, 2_500);
    assert_eq!(out.remaining, 0);
    assert!(!out.stopped && out.failed.is_none(), "{out:?}");
    assert_eq!(shard.rounds(), vec![1_000, 1_000, 500]);
}

/// The first round always runs, even when the find phases before it spent the budget: a
/// delete makes progress on every request, so a retry loop converges instead of deleting
/// nothing forever.
#[tokio::test]
async fn the_first_round_runs_with_the_budget_already_spent() {
    let shard = FakeShard::new(Duration::ZERO, None);
    let pace = Pace {
        started: Instant::now() - Duration::from_secs(5),
        budget: Some(Duration::from_secs(1)),
    };
    let out = run_rounds(&shard, "idx", ids(300), 100, &pace).await;
    assert_eq!(out.deleted, 100, "{out:?}");
    assert_eq!(out.remaining, 200);
    assert!(out.stopped);
    assert_eq!(shard.rounds(), vec![100]);
}

/// A stop between rounds: when a round like the longest so far, plus the answer's tail, no
/// longer fits, the loop stops and reports the rest as remaining — rather than running on
/// into the request timeout and losing the tally.
#[tokio::test]
async fn rounds_stop_when_the_next_one_would_not_fit() {
    // 40ms per round against a 300ms budget whose tail floor is 250ms: the first round runs
    // unconditionally, the second is refused (40 + 250 > 300 - elapsed).
    let shard = FakeShard::new(Duration::from_millis(40), None);
    let out = run_rounds(
        &shard,
        "idx",
        ids(1_000),
        100,
        &pace(Some(Duration::from_millis(300))),
    )
    .await;
    assert!(out.stopped, "{out:?}");
    assert!(out.failed.is_none());
    assert_eq!(
        out.deleted + out.remaining,
        1_000,
        "every id is accounted for"
    );
    assert!(out.deleted >= 100 && out.deleted < 1_000, "{out:?}");
}

/// A round that fails ends the shard's rounds: what it carried and what was left are both
/// remaining, the error is kept, and what earlier rounds deleted still counts.
#[tokio::test]
async fn a_failed_round_leaves_its_ids_remaining() {
    let shard = FakeShard::new(Duration::ZERO, Some(2));
    let out = run_rounds(&shard, "idx", ids(1_000), 300, &pace(None)).await;
    assert_eq!(out.deleted, 300, "{out:?}");
    assert_eq!(
        out.remaining, 700,
        "the failed round's 300 and the 400 never sent"
    );
    assert!(out.failed.is_some());
    assert!(!out.stopped);
    assert_eq!(shard.rounds(), vec![300, 300]);
}

/// A count — dry run or the phase a delete is decided on — waits on a peer for the broadcast
/// timeout, as a search's share does; a hung peer is named in the tally rather than holding
/// the request into its timeout.
#[test]
fn a_count_waits_on_a_peer_for_the_broadcast_timeout() {
    use super::delete_query::{DeleteMode, peer_wait};
    let wait = peer_wait(
        DeleteMode::Count,
        Some(Duration::from_secs(30)),
        Instant::now(),
        Duration::from_secs(5),
        Duration::from_secs(30),
    );
    assert_eq!(wait, Duration::from_secs(5));
}

/// A delete waits until half the answer tail before the request budget ends — after every
/// peer's last round, before the request timeout — measured from the request's start, and never
/// past the remote deadline. Without a budget the remote deadline alone.
#[test]
fn a_delete_waits_on_a_peer_until_just_before_the_budget_ends() {
    use super::delete_query::{DeleteMode, peer_wait};
    let broadcast = Duration::from_secs(5);
    let remote = Duration::from_secs(60);

    // 30 s budget: a 3 s tail, so 28.5 s from the start; 10 s already spent leaves 18.5 s.
    let started = Instant::now() - Duration::from_secs(10);
    let wait = peer_wait(
        DeleteMode::Delete,
        Some(Duration::from_secs(30)),
        started,
        broadcast,
        remote,
    );
    assert!(
        wait <= Duration::from_millis(18_500) && wait > Duration::from_millis(18_000),
        "{wait:?}"
    );

    // Capped by the remote deadline.
    let wait = peer_wait(
        DeleteMode::Delete,
        Some(Duration::from_secs(30)),
        Instant::now(),
        broadcast,
        Duration::from_secs(2),
    );
    assert_eq!(wait, Duration::from_secs(2));

    // A budget already spent waits not at all, rather than past the timeout.
    let wait = peer_wait(
        DeleteMode::Delete,
        Some(Duration::from_secs(1)),
        Instant::now() - Duration::from_secs(5),
        broadcast,
        remote,
    );
    assert_eq!(wait, Duration::ZERO);

    // No budget: the remote deadline.
    let wait = peer_wait(DeleteMode::Delete, None, Instant::now(), broadcast, remote);
    assert_eq!(wait, remote);
}

/// A delete by query's find takes at most half the read pool, and always at least one thread,
/// so searches keep the rest however many shards it walks.
#[test]
fn a_delete_find_takes_half_the_read_pool_at_most() {
    use super::delete_query::find_width;
    assert_eq!(find_width(16), 8);
    assert_eq!(find_width(5), 2);
    assert_eq!(find_width(2), 1);
    assert_eq!(find_width(1), 1, "a pool of one still runs the find");
}

/// Rounds come off the end of the list — moved, not copied — and the last round is the
/// remainder.
#[tokio::test]
async fn rounds_are_the_share_asked_for_and_the_remainder_last() {
    let shard = FakeShard::new(Duration::ZERO, None);
    let out = run_rounds(&shard, "idx", ids(1_250), 500, &pace(None)).await;
    assert_eq!(out.deleted, 1_250);
    assert_eq!(shard.rounds(), vec![500, 500, 250]);
}

// ---------------------------------------------------------------------------------------------
// Delete by query: deferred commits on the writer thread
// ---------------------------------------------------------------------------------------------

/// A shard whose every write commits at once — `default_batch_size = 1` in count mode — so a
/// commit the writer thread decides is visible to the next search, and one it does not decide
/// is not.
fn eager_commit_config(path: std::path::PathBuf) -> StorageConfig {
    StorageConfig {
        default_batch_size: 1,
        ..writer_test_config(path)
    }
}

async fn started_shard(config: StorageConfig) -> MicroshardActor {
    started_shard_with_idle(config, 600).await
}

/// A started shard whose idle commit fires after `idle_secs` without a write.
async fn started_shard_with_idle(config: StorageConfig, idle_secs: u64) -> MicroshardActor {
    let mut shard = MicroshardActor::new(
        Uuid::new_v4(),
        config,
        ShardRuntime {
            default_search_limit: 10,
            read_pool_handle: None,
            read_pool_health: None,
            read_budget: None,
            total_shards: 1,
            writer_shutdown_timeout_secs: 5,
            supervisor_timeout_secs: idle_secs,
            writer_pin: WriterPin {
                target: None,
                outcome: Arc::new(AtomicI64::new(UNPINNED)),
            },
            writer_liveness: Arc::new(WriterLiveness::default()),
        },
    );
    shard.start().await.expect("start");
    shard
}

fn searchable(shard: &MicroshardActor, index: &str) -> usize {
    shard
        .store
        .as_ref()
        .expect("store")
        .search_documents(index, "*", 0, None)
        .expect("search")
        .total_hits
}

/// Waits long enough for a disk that other tests keep busy. Where a test means to rule out the idle
/// commit, it has set that ten minutes away.
async fn wait_searchable(shard: &MicroshardActor, index: &str, expected: usize) {
    tokio::time::timeout(Duration::from_secs(60), async {
        while searchable(shard, index) != expected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("automatic commit publishes the expected count");
}

async fn seed(shard: &MicroshardActor, index: &str, n: usize) {
    let docs = (0..n)
        .map(|i| storage::WalOp::Put {
            id: format!("d{i}"),
            json_blob: Some(json!({"title": format!("document {i}")})),
        })
        .collect();
    shard
        .handle_batch_write(index.to_string(), docs)
        .await
        .expect("seed");
    shard
        .admin_commit_via_channel(index.to_string())
        .await
        .expect("commit");
}

/// The writer makes one due commit per drain and carries the rest; a carried commit is made
/// on the drains after, with no further write to bring it — the idle commit here is ten
/// minutes away, so only the carry can have published every index.
#[tokio::test(flavor = "multi_thread")]
async fn commits_due_together_are_carried_and_all_made() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut shard = started_shard(eager_commit_config(dir.path().to_path_buf())).await;
    let indexes: Vec<String> = (0..8).map(|n| format!("carried-{n}")).collect();

    // Sent together, so several land in one drain and fall due in it.
    futures::future::join_all(indexes.iter().map(|index| {
        shard.handle_batch_write(
            index.clone(),
            (0..3)
                .map(|i| storage::WalOp::Put {
                    id: format!("d{i}"),
                    json_blob: Some(json!({"title": format!("document {i}")})),
                })
                .collect(),
        )
    }))
    .await
    .into_iter()
    .for_each(|written| {
        written.expect("write");
    });

    for index in &indexes {
        wait_searchable(&shard, index, 3).await;
    }
    shard.shutdown_writer().await;
}

/// Shards' commit intervals are spread over up to half again the interval, by ordinal, and
/// never shortened; the count-only policy stays count-only.
#[test]
fn commit_intervals_are_staggered_by_shard_ordinal() {
    use super::orchestrator::staggered_commit_interval;
    let spread: Vec<u64> = (0..4)
        .map(|ordinal| staggered_commit_interval(2000, ordinal, 4))
        .collect();
    assert_eq!(spread, vec![2000, 2250, 2500, 2750]);
    assert_eq!(
        staggered_commit_interval(2000, 9, 8),
        2125,
        "an ordinal past the shard count wraps"
    );
    assert_eq!(staggered_commit_interval(2000, 0, 0), 2000);
    assert_eq!(staggered_commit_interval(0, 3, 4), 0);
}

/// A deferred batch delete does not decide a commit; an undeferred one does; and the commit
/// the deferring sender asks for publishes what it deferred.
#[tokio::test(flavor = "multi_thread")]
async fn a_deferred_batch_delete_leaves_the_commit_to_its_sender() {
    let dir = tempfile::tempdir().expect("temp dir");
    let index = "deferred";
    let mut shard = started_shard(eager_commit_config(dir.path().to_path_buf())).await;
    seed(&shard, index, 10).await;
    assert_eq!(searchable(&shard, index), 10);

    // Deferred: durable in the store, invisible to search until a commit.
    shard
        .handle_deferred_batch_delete(index.to_string(), ids(3))
        .await
        .expect("deferred delete");
    assert_eq!(
        searchable(&shard, index),
        10,
        "a deferred batch must not have committed on its own"
    );

    // The sender's commit publishes it.
    shard
        .admin_commit_via_channel(index.to_string())
        .await
        .expect("commit");
    assert_eq!(searchable(&shard, index), 7);

    // An undeferred batch of the same shape commits at once under this config.
    shard
        .handle_batch_delete(index.to_string(), vec!["d5".to_string()])
        .await
        .expect("delete");
    wait_searchable(&shard, index, 6).await;
    assert_eq!(
        searchable(&shard, index),
        6,
        "an undeferred batch decides its commit as it always did"
    );
    shard.shutdown_writer().await;
}

/// Deferred or not, an index is held to the backstop: a deferring sender that writes past
/// `COMMIT_BACKSTOP_MULTIPLE` times the threshold is committed by the writer thread anyway.
#[tokio::test(flavor = "multi_thread")]
async fn a_deferred_batch_still_commits_at_the_backstop() {
    let dir = tempfile::tempdir().expect("temp dir");
    let index = "backstop";
    let mut shard = started_shard(eager_commit_config(dir.path().to_path_buf())).await;
    seed(&shard, index, 150).await;
    let store = Arc::clone(shard.store.as_ref().expect("store"));
    let backstop = store.commit_backstop_ops() as usize;
    assert!(backstop > 1 && backstop < 150, "backstop {backstop}");

    // Under the backstop: no commit.
    shard
        .handle_deferred_batch_delete(index.to_string(), ids(backstop - 1))
        .await
        .expect("deferred delete");
    assert_eq!(searchable(&shard, index), 150);

    // One more deferred op reaches it: committed.
    shard
        .handle_deferred_batch_delete(index.to_string(), vec![format!("d{}", backstop - 1)])
        .await
        .expect("deferred delete");
    wait_searchable(&shard, index, 150 - backstop).await;
    assert_eq!(
        searchable(&shard, index),
        150 - backstop,
        "the backstop commits what a deferring sender has written"
    );
    shard.shutdown_writer().await;
}

/// An idle-commit entry whose task is gone is replaced by the next write, not nudged. A nudge
/// to it reaches nobody, so the index would get no idle commit again until restart — which is
/// what a writer-thread respawn used to leave behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_replaces_an_idle_commit_supervisor_that_is_gone() {
    let dir = tempfile::tempdir().expect("temp dir");
    let shard = started_shard_with_idle(writer_test_config(dir.path().to_path_buf()), 1).await;

    let (gone, receiver) = mpsc::channel::<()>(1);
    drop(receiver);
    shard
        .supervisors
        .write()
        .await
        .insert("idx".to_string(), gone);

    shard
        .handle_write(
            "idx".to_string(),
            "a".to_string(),
            json!({"title": "written over a dead supervisor entry"}),
        )
        .await
        .expect("write");

    let live = shard
        .supervisors
        .read()
        .await
        .get("idx")
        .map(|tx| !tx.is_closed());
    assert_eq!(live, Some(true), "the write armed a live supervisor");
    wait_searchable(&shard, "idx", 1).await;
}

/// The supervisor asks whichever writer is current when its timer runs out. While the writer
/// thread is down the ask fails and the supervisor stays armed; once a replacement is
/// published it gets the commit, with no further write to bring it.
#[tokio::test]
async fn the_idle_commit_reaches_a_writer_published_after_it_was_armed() {
    let (dead, dead_rx) = mpsc::channel::<StorageCommand>(1);
    drop(dead_rx);
    let slot = Arc::new(arc_swap::ArcSwapOption::new(Some(Arc::new(dead))));
    let supervisors = Arc::new(tokio::sync::RwLock::new(HashMap::new()));
    let (nudge, nudges) = mpsc::channel::<()>(8);
    supervisors
        .write()
        .await
        .insert("idx".to_string(), nudge.clone());
    let task = tokio::spawn(idle_commit_supervisor(
        "idx".to_string(),
        nudges,
        Duration::from_millis(40),
        Arc::clone(&slot),
        Arc::clone(&supervisors),
    ));

    // A few timeouts against the closed channel: still armed, entry still in the map.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !task.is_finished(),
        "a down writer does not end the supervisor"
    );
    assert!(supervisors.read().await.contains_key("idx"));

    let (live, mut commands) = mpsc::channel::<StorageCommand>(4);
    slot.store(Some(Arc::new(live)));
    let command = tokio::time::timeout(Duration::from_secs(5), commands.recv())
        .await
        .expect("the replacement writer is asked to commit")
        .expect("channel open");
    let StorageCommand::Commit { index, reply } = command else {
        panic!("the supervisor sends a commit");
    };
    assert_eq!(index, "idx");
    reply.send(Ok(())).expect("supervisor waits for the reply");

    task.await.expect("supervisor ends after a clean commit");
    assert!(
        !supervisors.read().await.contains_key("idx"),
        "an idle index keeps no supervisor"
    );
    drop(nudge);
}

/// End to end, on a build with the fault seams: the writer thread is killed while an index's
/// idle commit is armed, and the writes around the crash are still published by the idle
/// timeout. Run with `cargo test -p server --bin cameodb --features fault-injection`.
#[cfg(feature = "fault-injection")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_idle_commit_survives_a_writer_respawn() {
    let dir = tempfile::tempdir().expect("temp dir");
    let shard = started_shard_with_idle(writer_test_config(dir.path().to_path_buf()), 1).await;
    let write = |index: &str, id: &str| {
        shard.handle_write(
            index.to_string(),
            id.to_string(),
            json!({"title": "a document"}),
        )
    };

    write("idx", "armed").await.expect("write before the crash");
    let crashed = write("fault_kill_writer__", "boom").await;
    assert!(
        crashed.is_err(),
        "the trap index takes the writer thread down"
    );

    let mut respawned = false;
    for _ in 0..200 {
        if write("idx", "after").await.is_ok() {
            respawned = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(respawned, "the monitor respawns the writer");

    // No commit is asked for here: only the idle timeout can publish these two.
    wait_searchable(&shard, "idx", 2).await;
}
