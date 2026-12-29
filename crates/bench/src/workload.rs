//! The workloads themselves — all of them ordinary SDK calls.

use crate::args::Args;
use crate::stats::{DocTally, Samples, Summary};
use anyhow::{Context, Result};
use client::sdk::AdminWorkersResponse;
use client::{CameoClient, failure_status};
use serde_json::json;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Words the generated documents are built from, so searches have predictable selectivity:
/// every document contains `bench`, and the rest vary.
const WORDS: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta",
];

/// A schema, declared rather than inferred.
///
/// Inference would also work — the node builds a schema from the first documents it sees —
/// but a benchmark should not measure schema evolution by accident on its first requests.
pub async fn prepare_index(client: &CameoClient, args: &Args) -> Result<()> {
    let schema = json!({
        "fields": {
            "title": {"name": "title", "field_type": "text", "indexed": true},
            "body":  {"name": "body",  "field_type": "text", "indexed": true},
            "seq":   {"name": "seq",   "field_type": "i64",  "indexed": true, "fast": true}
        }
    });

    client
        .put_index_config(&args.index, &schema)
        .await
        .with_context(|| format!("could not create the schema for '{}'", args.index))?;

    if args.seed_docs == 0 {
        return Ok(());
    }

    // Seed in batches. `bulk_index` exists precisely so that loading data is not measured as
    // one request per document — which is also why the write workload below, which *is*
    // measuring one write, uses `write_document` instead.
    print!("seeding {} documents… ", args.seed_docs);
    let started = Instant::now();
    const BATCH: usize = 500;
    let mut written = 0usize;
    while written < args.seed_docs {
        let batch: Vec<_> = (written..(written + BATCH).min(args.seed_docs))
            .map(|i| {
                let id = format!("seed-{i}");
                json!({"id": id, "doc": document(&id, i, args.doc_bytes)})
            })
            .collect();
        written += batch.len();
        let answer = client
            .bulk_index(&args.index, &batch)
            .await
            .context("seeding failed")?;
        // A run over fewer documents than it says is not the run that was asked for.
        if let Some(shortfall) = DocTally::of_batch(batch.len(), &answer).shortfall() {
            anyhow::bail!("seeding failed: {shortfall}");
        }
    }

    // Commit so the seeded documents are searchable before measurement starts; otherwise the
    // search workload would run against an empty searcher for its first seconds.
    let _ = client.admin_index_commit(&args.index).await;
    println!("done in {:.1}s", started.elapsed().as_secs_f64());
    Ok(())
}

/// The document for `seq`. Every published figure up to 0.4.0 was taken with the short one, which
/// `doc_bytes` 0 still is; a larger `doc_bytes` fills the body with text to that size.
pub(crate) fn document(id: &str, seq: usize, doc_bytes: usize) -> serde_json::Value {
    let a = WORDS[seq % WORDS.len()];
    let b = WORDS[(seq / WORDS.len()) % WORDS.len()];
    let mut body = format!("document {seq} covering {a} and {b} for the bench corpus");
    let frame = r#"{"id":"","title":"bench  ","body":"","seq":}"#.len();
    let short = frame + id.len() + a.len() + b.len() + body.len() + seq.to_string().len();
    if let Some(missing) = doc_bytes.checked_sub(short + 1).filter(|n| *n > 0) {
        body.push(' ');
        body.push_str(filler(seq, missing));
    }
    json!({
        "id": id,
        "title": format!("bench {a} {b}"),
        "body": body,
        "seq": seq as i64,
    })
}

/// The JSON of this run's documents, in bytes, averaged over a spread of them.
pub fn mean_document_bytes(doc_bytes: usize) -> f64 {
    const SAMPLE: usize = 500;
    let total: usize = (0..SAMPLE)
        .map(|i| {
            let seq = i * 7_919;
            document(&format!("b0-{seq}"), seq, doc_bytes)
                .to_string()
                .len()
        })
        .sum();
    total as f64 / SAMPLE as f64
}

/// The largest `--doc-bytes`: a quarter of the text the bodies are cut from, so that documents
/// of any size still start at many different places in it.
pub const MAX_DOC_BYTES: usize = TEXT_BYTES / 4;
const TEXT_BYTES: usize = 8 << 20;

/// `len` bytes of text, starting at a word that `seq` decides.
fn filler(seq: usize, len: usize) -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    let text = TEXT.get_or_init(|| running_text(TEXT_BYTES));
    let from = mix(seq as u64) as usize % (text.len() - MAX_DOC_BYTES - 64);
    let from = from + text[from..].find(' ').map_or(0, |space| space + 1);
    &text[from..from + len]
}

/// The `n`th search: two words. In filled documents they are of the text, neither its commonest nor
/// its rarest, so a search matches a share of the index as a person's does. In the short ones the
/// first is in every document, and each search matches all of them.
pub(crate) fn query(n: usize, doc_bytes: usize) -> String {
    if doc_bytes == 0 {
        return format!("bench {}", WORDS[n % WORDS.len()]);
    }
    let rank = |salt| 100 + mix(2 * n as u64 + salt) as usize % 1_900;
    format!("{} {}", word(rank(0)), word(rank(1)))
}

const VOCABULARY: usize = 20_000;

/// The word of a rank in the vocabulary: the rank in base 32, so that no two are alike and the
/// common ones are short.
fn word(rank: usize) -> String {
    const SYLLABLES: [&str; 32] = [
        "ka", "ro", "mi", "ten", "sol", "ver", "na", "li", "dor", "pe", "sta", "ne", "gra", "ti",
        "mo", "lan", "ce", "bu", "ri", "fen", "ta", "os", "qui", "dal", "ha", "pre", "sun", "jo",
        "wa", "cle", "ir", "zu",
    ];
    let mut word = String::new();
    let mut rest = rank + SYLLABLES.len();
    while rest > 0 {
        word.push_str(SYLLABLES[rest % SYLLABLES.len()]);
        rest /= SYLLABLES.len();
    }
    word
}

/// Lowercase ASCII words from a vocabulary of 20,000, a word's frequency falling with its rank as
/// in a natural text: a few common words, and a long tail of rare ones for the index to hold.
fn running_text(bytes: usize) -> String {
    let words: Vec<String> = (0..VOCABULARY).map(word).collect();

    let mut text = String::with_capacity(bytes + 32);
    let mut draw = 0u64;
    while text.len() < bytes {
        draw += 1;
        let unit = mix(draw) as f64 / u64::MAX as f64;
        let rank = (VOCABULARY as f64).powf(unit) as usize - 1;
        text.push_str(&words[rank.min(VOCABULARY - 1)]);
        text.push(' ');
    }
    text
}

/// SplitMix64: a number spread over all 64 bits, the same for the same input in every run.
fn mix(n: u64) -> u64 {
    let n = n.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    n ^ (n >> 31)
}

pub struct Report {
    pub writes: Samples,
    /// One sample per *request*, not per document — a 500-document request that takes 200ms
    /// is one 200ms sample. `docs` carries the document count so per-document cost can be
    /// derived without pretending 500 documents each took 200ms.
    pub bulk: Samples,
    pub bulk_docs: DocTally,
    pub searches: Samples,
    /// The node's own `took_ms` for each search, as microseconds so it shares a scale with
    /// the client-side samples.
    pub server_side: Samples,
}

impl Report {
    /// `document_bytes` is what [`mean_document_bytes`] says of this run's documents.
    pub fn print(self, wall: Duration, document_bytes: f64) {
        let Report {
            writes,
            bulk,
            bulk_docs,
            searches,
            server_side,
        } = self;

        let secs = wall.as_secs_f64();
        let per_second = |documents: u64| {
            if secs > 0.0 {
                documents as f64 / secs
            } else {
                0.0
            }
        };
        let megabytes = |documents: u64| per_second(documents) * document_bytes / 1e6;
        let single_writes = writes.outcomes.ok;

        let searched = !searches.is_empty();
        let bulked = !bulk.is_empty();

        let mut summaries: Vec<Summary> = Vec::new();
        if !writes.is_empty() {
            summaries.push(writes.summarize("writes (client-observed)", wall));
        }
        if bulked {
            summaries.push(bulk.summarize("bulk requests (client-observed)", wall));
        }
        if searched {
            summaries.push(searches.summarize("searches (client-observed)", wall));
            summaries.push(server_side.summarize("searches (node-reported took_ms)", wall));
        }
        for summary in summaries {
            summary.print();
        }

        if single_writes > 0 {
            println!(
                "\n  {:>10}  {single_writes} documents, {:.1} MB/s of JSON",
                "write total",
                megabytes(single_writes)
            );
        }
        if bulked {
            println!(
                "\n  {:>10}  {} documents, {:.0} docs/s, {:.1} MB/s of JSON",
                "bulk total",
                bulk_docs.written,
                per_second(bulk_docs.written),
                megabytes(bulk_docs.written)
            );
            if let Some(shortfall) = bulk_docs.shortfall() {
                println!("  {:>10}  {shortfall}", "");
            }
            println!(
                "  {:>10}  compare docs/s against the write mode's ok/s — that ratio is what\n\
                 {:>12}batching buys. Per-request latency rises with batch size; per-document\n\
                 {:>12}cost is what falls.",
                "", "", ""
            );
        }

        if searched {
            println!(
                "\nThe gap between client-observed and node-reported search latency is queueing,\n\
                 the worker hop and the network — everything outside the search itself."
            );
        }
    }
}

/// Run both workloads for `duration`, then report.
///
/// Each worker owns its own `Samples` and they are merged at the end, so nothing is shared
/// across tasks on the hot path — a mutex around the sample vector would show up in the very
/// numbers being collected.
pub async fn run(
    client: Arc<CameoClient>,
    args: &Args,
    concurrency: usize,
    duration: Duration,
) -> Result<Report> {
    let deadline = Instant::now() + duration;
    let mut tasks = Vec::new();

    if args.mode.writes() {
        for worker in 0..concurrency {
            let client = Arc::clone(&client);
            let index = args.index.clone();
            let doc_bytes = args.doc_bytes;
            tasks.push(tokio::spawn(async move {
                write_worker(client, index, worker, doc_bytes, deadline).await
            }));
        }
    }

    if args.mode.bulk() {
        for worker in 0..concurrency {
            let client = Arc::clone(&client);
            let index = args.index.clone();
            let batch_size = args.batch_size;
            let doc_bytes = args.doc_bytes;
            tasks.push(tokio::spawn(async move {
                bulk_worker(client, index, worker, batch_size, doc_bytes, deadline).await
            }));
        }
    }

    if args.mode.searches() {
        for worker in 0..concurrency {
            let client = Arc::clone(&client);
            let index = args.index.clone();
            let doc_bytes = args.doc_bytes;
            tasks.push(tokio::spawn(async move {
                search_worker(client, index, worker, doc_bytes, deadline).await
            }));
        }
    }

    let mut report = Report {
        writes: Samples::default(),
        bulk: Samples::default(),
        bulk_docs: DocTally::default(),
        searches: Samples::default(),
        server_side: Samples::default(),
    };
    for task in tasks {
        let outcome = task.await.context("a workload task panicked")?;
        match outcome {
            WorkerOutput::Writes(samples) => report.writes.merge(samples),
            WorkerOutput::Bulk { samples, docs } => {
                report.bulk.merge(samples);
                report.bulk_docs.merge(docs);
            }
            WorkerOutput::Searches { client, server } => {
                report.searches.merge(client);
                report.server_side.merge(server);
            }
        }
    }
    Ok(report)
}

enum WorkerOutput {
    Writes(Samples),
    Bulk { samples: Samples, docs: DocTally },
    Searches { client: Samples, server: Samples },
}

/// Batched writes through `bulk_index`.
///
/// The counterpart to `write_worker`. One request carries `batch_size` documents, so the
/// latency sample is per request and the interesting number is documents per second — a
/// batch amortises the round trip, the redb transaction and the commit-threshold check
/// across every document in it.
async fn bulk_worker(
    client: Arc<CameoClient>,
    index: String,
    worker: usize,
    batch_size: usize,
    doc_bytes: usize,
    deadline: Instant,
) -> WorkerOutput {
    let mut samples = Samples::default();
    let mut docs = DocTally::default();
    let mut seq = 0usize;
    while Instant::now() < deadline {
        let batch: Vec<_> = (0..batch_size)
            .map(|i| {
                let id = format!("b{worker}-{}", seq + i);
                json!({"id": id, "doc": document(&id, worker * 10_000_000 + seq + i, doc_bytes)})
            })
            .collect();
        seq += batch_size;

        let started = Instant::now();
        match client.bulk_index(&index, &batch).await {
            Ok(answer) => {
                samples.record(started.elapsed());
                docs.merge(DocTally::of_batch(batch_size, &answer));
            }
            Err(err) => samples.record_failure(failure_status(&err), &err),
        }
    }
    WorkerOutput::Bulk { samples, docs }
}

async fn write_worker(
    client: Arc<CameoClient>,
    index: String,
    worker: usize,
    doc_bytes: usize,
    deadline: Instant,
) -> WorkerOutput {
    let mut samples = Samples::default();
    let mut seq = 0usize;
    while Instant::now() < deadline {
        // Ids are unique per worker so concurrent writers never collide on one document,
        // which would turn the workload into a contended update of a single key.
        let id = format!("w{worker}-{seq}");
        let doc = document(&id, worker * 1_000_000 + seq, doc_bytes);
        seq += 1;

        let started = Instant::now();
        match client.write_document(&index, &id, &doc, None).await {
            Ok(_) => samples.record(started.elapsed()),
            Err(err) => samples.record_failure(failure_status(&err), &err),
        }
    }
    WorkerOutput::Writes(samples)
}

async fn search_worker(
    client: Arc<CameoClient>,
    index: String,
    worker: usize,
    doc_bytes: usize,
    deadline: Instant,
) -> WorkerOutput {
    let mut observed = Samples::default();
    let mut server = Samples::default();
    // The short documents have eight queries, taken in turn. The others are not run out of.
    let stride = if doc_bytes == 0 { 1 } else { 1_021 };
    let mut round = 0usize;
    while Instant::now() < deadline {
        // Vary the term so every query does not hit the same warmed posting list.
        let query = query(worker + round * stride, doc_bytes);
        round += 1;

        let started = Instant::now();
        match client
            .search(&index, &query, Some(10), None, None, None)
            .await
        {
            Ok(response) => {
                observed.record(started.elapsed());
                if let Some(took) = response.get("took_ms").and_then(|v| v.as_u64()) {
                    server.record(Duration::from_millis(took));
                }
            }
            Err(err) => observed.record_failure(failure_status(&err), &err),
        }
    }
    WorkerOutput::Searches {
        client: observed,
        server,
    }
}

/// Print how work was spread across the worker pool during the run.
///
/// This is the other half of a latency result. An even `jobs` row with a bad p99 is a
/// different problem from a lopsided one, and `affine_sends` versus `round_robin_sends`
/// says whether shard-affine dispatch was in play at all.
pub fn print_worker_delta(before: &AdminWorkersResponse, after: &AdminWorkersResponse) {
    println!("\nworker pool");
    println!("-----------");

    let jobs: Vec<u64> = after
        .workers
        .iter()
        .map(|worker| {
            let was = before
                .workers
                .iter()
                .find(|w| w.id == worker.id)
                .map(|w| w.jobs_completed)
                .unwrap_or(0);
            worker.jobs_completed.saturating_sub(was)
        })
        .collect();
    println!("  jobs per worker: {jobs:?}");

    let cores: Vec<String> = after
        .workers
        .iter()
        .map(|worker| match (worker.core_id, worker.target_core_id) {
            (Some(core), _) => core.to_string(),
            (None, Some(target)) => format!("({target})"),
            (None, None) => "-".to_string(),
        })
        .collect();
    println!(
        "  cores:           {} {}",
        cores.join(" "),
        if after.pinned_workers == 0 && after.pinning_requested {
            "  (requested but refused — pinning is a no-op on macOS)"
        } else {
            ""
        }
    );

    // Concurrency, as the pool actually used it. `in_flight` at the end of a run is a
    // sample rather than a mean, but a pool pinned at its ceiling reads very differently
    // from one sitting at zero, and the capacity beside it says which.
    let busy: Vec<String> = after
        .workers
        .iter()
        .map(|worker| format!("{}/{}", worker.in_flight, worker.in_flight_capacity))
        .collect();
    println!("  in flight:       {}", busy.join(" "));

    let d = &after.dispatch;
    let b = &before.dispatch;
    println!(
        "  dispatch:        affine {}  affine-full {}  round-robin {}  mailbox {}",
        d.affine_sends.saturating_sub(b.affine_sends),
        d.affine_full_fallbacks
            .saturating_sub(b.affine_full_fallbacks),
        d.round_robin_sends.saturating_sub(b.round_robin_sends),
        d.actor_mailbox_fallbacks
            .saturating_sub(b.actor_mailbox_fallbacks),
    );

    if !after.shards.is_empty() {
        let placement: Vec<String> = after
            .shards
            .iter()
            .map(|shard| match shard.core_id {
                Some(core) => format!("{}→core{}", shard.ordinal, core),
                None => format!("{}→unpinned", shard.ordinal),
            })
            .collect();
        println!("  shard writers:   {}", placement.join("  "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Figures published before `--doc-bytes` stay comparable only while this is the document.
    #[test]
    fn without_a_size_the_document_is_the_short_one() {
        assert_eq!(
            document("b0-9", 9, 0),
            json!({
                "id": "b0-9",
                "title": "bench beta beta",
                "body": "document 9 covering beta and beta for the bench corpus",
                "seq": 9,
            })
        );
    }

    #[test]
    fn a_document_is_filled_to_the_size_asked_for() {
        for size in [200, 1_024, 10_240, MAX_DOC_BYTES] {
            for seq in [0, 9, 123_456] {
                let id = format!("b3-{seq}");
                assert_eq!(document(&id, seq, size).to_string().len(), size);
            }
        }
        // Smaller than the short document: that one, whole.
        assert_eq!(document("x", 1, 10), document("x", 1, 0));
    }

    #[test]
    fn documents_differ_and_are_the_same_in_every_run() {
        let body = |seq| document("x", seq, 2_000)["body"].as_str().unwrap()[80..].to_string();
        assert_ne!(body(1), body(2));
        assert_eq!(body(1), body(1));
        assert_eq!(mean_document_bytes(1_024).round(), 1_024.0);
    }

    /// Searches ask for [`WORDS`]; in the filled text they would change what a search matches.
    #[test]
    fn the_filled_text_holds_none_of_the_words_searched_for() {
        let text = running_text(1 << 20);
        let mut found = std::collections::HashSet::new();
        for word in text.split_whitespace() {
            assert!(word != "bench" && !WORDS.contains(&word), "{word}");
            found.insert(word);
        }
        assert!(found.len() > 10_000, "{} words", found.len());
    }

    #[test]
    fn searches_ask_for_words_the_documents_hold() {
        assert_eq!(query(9, 0), "bench beta");
        let text = running_text(TEXT_BYTES);
        let held: std::collections::HashSet<_> = text.split_whitespace().collect();
        for n in 0..1_000 {
            let query = query(n, 1_024);
            assert_eq!(query.split(' ').count(), 2);
            assert!(query.split(' ').all(|word| held.contains(word)), "{query}");
        }
    }
}
