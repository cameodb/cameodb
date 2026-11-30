//! The read side of `HybridStore`: reader pool, query validation, `search_documents`, key
//! lookups and index statistics.
//!
//! There is no cache of document bodies here. There used to be — 1024 per index, mirroring rows
//! of `data_<index>` — and it was removed on 2026-09-19 because it was a third caching layer
//! over two that already work: redb's page cache (32 MB per shard at the floor, tiered by
//! database size) and the operating system's. Measured, a point read costs 0.62 µs without it,
//! and what it removed from that was one B-tree descent — the body is copied out either way.
//! What it cost was a generation protocol whose only purpose was to stop it serving a body a
//! write had superseded. `get_by_key` reads redb and is right by construction.
use crate::matched::ElementMatcher;
use crate::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition};
use serde_json::Value as JsonValue;
use tantivy::schema::{Document, Value as TantivyValue};
use tantivy::{Index, IndexReader};
use tracing::{debug, trace, warn};
use walkdir::WalkDir;

/// What `search_documents` needs beyond the query string: how long it may run, which
/// fields the answer has to carry, and how many elements of each array.
///
/// All default to "as before" — no deadline, every field, whole arrays — so the plain call
/// and the dozen tests on it change nothing.
#[derive(Default)]
pub struct SearchOptions<'a> {
    /// The request's own budget, from the same clock the dequeue check measures against.
    /// Wrapped around the parsed query, so each segment walk reads it from inside — the
    /// only place a running search can still be stopped.
    pub deadline: Option<SearchDeadline>,
    /// Fields to project each hit down to, applied after sorting and reconstruction.
    /// `None` returns the whole document.
    pub fields: Option<&'a [String]>,
    /// Most elements kept of each array in a hit, applied after the projection — see
    /// [`cap_document_arrays`]. `None` returns every array whole.
    pub array_limit: Option<usize>,
    /// The query whose matching elements a cut array leads with — see
    /// [`fetch_documents`](HybridStore::fetch_documents). `None` cuts every array to its head.
    pub match_query: Option<&'a str>,
    /// Fields whose lowest and highest value over the matching documents the answer carries —
    /// see [`crate::MetricsSpec`]. `None` measures nothing.
    pub metrics: Option<&'a crate::MetricsSpec>,
    /// A regex over one field's stored text (ROADMAP Y6): the matches are the query's
    /// documents whose text the pattern matches, and each hit carries its matching lines —
    /// see [`crate::grep`]. `None` greps nothing.
    pub grep: Option<&'a crate::grep::GrepSpec>,
}

/// For each array of `doc` the cap will cut and `matcher` tests, the positions it matched.
///
/// Only top-level arrays the caller will see: one projected away is never scanned.
fn matched_positions(
    matcher: &mut ElementMatcher,
    doc: &JsonValue,
    fields: Option<&[String]>,
    max: usize,
) -> HashMap<String, Vec<usize>> {
    let mut leading = HashMap::new();
    let Some(body) = doc.as_object() else {
        return leading;
    };
    let limit = if max == 0 {
        MATCHED_POSITIONS_WITHOUT_ELEMENTS
    } else {
        max
    };
    for (key, value) in body {
        let Some(items) = value.as_array().filter(|items| items.len() > max) else {
            continue;
        };
        if !matcher.tests(key) || fields.is_some_and(|wanted| !wanted.contains(key)) {
            continue;
        }
        let positions = matcher.positions(body, key, items, limit);
        if !positions.is_empty() {
            leading.insert(key.clone(), positions);
        }
    }
    leading
}

/// Wrap the parsed query so the segment walks it drives sample the deadline from inside.
///
/// Identity when there is no deadline: the wrapper exists to stop work, and a search with
/// no budget to spend has nothing to stop.
pub(crate) fn with_deadline(
    parsed_query: Box<dyn tantivy::query::Query>,
    deadline: Option<&SearchDeadline>,
) -> Box<dyn tantivy::query::Query> {
    match deadline {
        Some(deadline) => Box::new(DeadlineQuery::new(parsed_query, deadline.clone())),
        None => parsed_query,
    }
}

/// Whether the index answers `query`'s count without walking its matches: a single term's
/// count is its document frequency and match-all's the live document count, both read off
/// a segment with no deletes. Taken before [`with_deadline`] wraps the query.
///
/// It decides more than the count. A page collected beside a count walks every match —
/// the count needs them all — and that walk is one tantivy cannot prune. Counted apart,
/// the page walks alone and Block-WAND skips the blocks that cannot reach it. Any other
/// query keeps the single walk: its count is a walk of its own, which costs about what
/// the pruning saves, and more than that on a conjunction, which prunes nothing.
fn counted_by_the_index(query: &dyn tantivy::query::Query) -> bool {
    query.is::<tantivy::query::TermQuery>() || query.is::<tantivy::query::AllQuery>()
}

/// The count of `query`'s matches, with the metrics' extremes over them when asked.
fn count_matches(
    searcher: &tantivy::Searcher,
    query: &dyn tantivy::query::Query,
    counted_by_the_index: bool,
    metrics: Option<&crate::metrics::MetricsCollector>,
    deadline: Option<&SearchDeadline>,
) -> Result<(usize, Option<crate::metrics::Measured>), StoreError> {
    use tantivy::collector::Count;
    Ok(match metrics {
        None if counted_by_the_index => (deadline_or(query.count(searcher), deadline)?, None),
        None => (deadline_or(searcher.search(query, &Count), deadline)?, None),
        Some(metrics) => {
            let (count, extremes) =
                deadline_or(searcher.search(query, &(Count, metrics.clone())), deadline)?;
            (count, Some(extremes))
        }
    })
}

/// A page's fruit, the match count, and the metrics' extremes when they were asked for.
type Collected<F> = (F, usize, Option<crate::metrics::Measured>);

/// `page` collected over `query`, with the match count and, when asked, the metrics'
/// extremes: one walk for all three, except a relevance page whose count the index answers
/// (see [`counted_by_the_index`]), which walks alone so it can prune. Metrics need every
/// match, so asking for them always takes the single walk.
fn collect_page<C: tantivy::collector::Collector>(
    searcher: &tantivy::Searcher,
    query: &dyn tantivy::query::Query,
    page: C,
    count_apart: bool,
    metrics: Option<&crate::metrics::MetricsCollector>,
    deadline: Option<&SearchDeadline>,
) -> Result<Collected<C::Fruit>, StoreError> {
    use tantivy::collector::Count;
    Ok(match metrics {
        None if count_apart => {
            let fruit = deadline_or(searcher.search(query, &page), deadline)?;
            let (count, _) = count_matches(searcher, query, true, None, deadline)?;
            (fruit, count, None)
        }
        None => {
            let (fruit, count) = deadline_or(searcher.search(query, &(page, Count)), deadline)?;
            (fruit, count, None)
        }
        Some(metrics) => {
            let (fruit, count, extremes) = deadline_or(
                searcher.search(query, &(page, Count, metrics.clone())),
                deadline,
            )?;
            (fruit, count, Some(extremes))
        }
    })
}

/// A search error under a tripped deadline is the deadline's error, whatever it rode out
/// on. The walk reports through tantivy's error channel, which has no deadline variant,
/// so the flag — not the message text — is what decides.
pub(crate) fn deadline_or<T>(
    result: tantivy::Result<T>,
    deadline: Option<&SearchDeadline>,
) -> Result<T, StoreError> {
    match result {
        Ok(value) => Ok(value),
        Err(err) => {
            if let Some(deadline) = deadline
                && deadline.tripped()
            {
                deadline.check()?;
            }
            Err(StoreError::from(err))
        }
    }
}

/// Wrapper to handle both sorted (u64) and unsorted (f32) search results
pub(crate) enum SearchResult {
    Unsorted(Vec<(f32, tantivy::DocAddress)>),
    /// The collector's ordering value, normalized to a [`SortKey`], travelling beside
    /// the hit so a merge can order it without ever seeing the document. On a
    /// document-key sort the key is also the hit's id, already read off the column,
    /// and answers the resolve stage outright.
    Sorted(Vec<(Option<SortKey>, tantivy::DocAddress)>),
}

pub(crate) const TANTIVY_DATA_FILE_EXTENSIONS: &[&str] =
    &["store", "fast", "idx", "doc", "pos", "term"];

/// Measure the on-disk size of a Tantivy index.
///
/// Callers pass the index directory (`<shard>/indices/<name>`). `fs::metadata(dir).len()`
/// reports the size of the directory entry itself — a couple of KB regardless of contents —
/// so summing the files inside is the only way to size an index. Tantivy lays its segment
/// files out flat, so one non-recursive `read_dir` suffices: a `getdents` plus a `stat`
/// per file.
///
/// A plain file path is measured directly, so the function is meaningful for any path a
/// caller might reasonably hand it.
///
/// Returns `None` when the path does not exist yet (a brand-new index).
pub(crate) fn index_size_bytes(index_path: &Path) -> Option<u64> {
    let metadata = fs::metadata(index_path).ok()?;
    if metadata.is_file() {
        return Some(metadata.len());
    }

    let mut total = 0u64;
    for entry in fs::read_dir(index_path).ok()?.flatten() {
        if let Ok(entry_meta) = entry.metadata()
            && entry_meta.is_file()
        {
            total = total.saturating_add(entry_meta.len());
        }
    }
    Some(total)
}

/// Keys [`HybridStore::keys_present_with`] reads under one redb read transaction: a few
/// milliseconds of point lookups, so no transaction it opens outlives a writer's commit by much.
pub(crate) const PRESENCE_TXN_KEYS: usize = 4_096;

/// Unified cache entry for index sizes (both Tantivy directory and Redb table) with timestamp
#[derive(Clone)]
pub(crate) struct IndexSizeCache {
    pub(crate) tantivy_bytes: u64,
    pub(crate) redb_bytes: u64,
    pub(crate) document_count: u64,
    pub(crate) timestamp: Instant,
}

/// Result of batch index size measurement
pub(crate) struct IndexSizes {
    pub(crate) tantivy_bytes: u64,
    pub(crate) redb_bytes: u64,
    pub(crate) document_count: u64,
}

/// The shortest time between two looks at an open index's `meta.json` on the search path.
const META_PROBE_INTERVAL_MS: u64 = 1_000;

/// The state of an index's `meta.json`, which changes whenever a commit or a merge publishes a
/// new set of segments.
type MetaStamp = (std::time::SystemTime, u64);

/// What a cached reader last saw of its index's `meta.json`, and when it was last checked.
pub(crate) struct MetaProbe {
    /// On the commit clock, so a search decides whether a look is due with one atomic read.
    probed_ms: std::sync::atomic::AtomicU64,
    seen: std::sync::Mutex<Option<MetaStamp>>,
    /// Held across a reload or a first open of the index's reader; see
    /// [`HybridStore::reload_lock`].
    reload: Arc<std::sync::Mutex<()>>,
}

impl MetaProbe {
    fn new(seen: Option<MetaStamp>) -> Self {
        Self {
            probed_ms: std::sync::atomic::AtomicU64::new(0),
            seen: std::sync::Mutex::new(seen),
            reload: Arc::new(std::sync::Mutex::new(())),
        }
    }
}

/// Whether a reload waits for one already running on the index, or leaves it to that one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReloadTurn {
    /// A commit, a close, a finished merge: the caller's own change must be in the reader
    /// when this returns.
    Wait,
    /// A search that noticed a change: any reload will do, and a search does not queue.
    Skip,
}

impl HybridStore {
    /// The state of `index`'s `meta.json` now, or `None` when it cannot be read.
    fn meta_stamp(&self, index: &str) -> Option<MetaStamp> {
        let meta = fs::metadata(self.index_dir(index).ok()?.join("meta.json")).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    /// Reload `index`'s reader if its segments changed without a commit of ours — a background
    /// merge finished — and nothing has looked since.
    ///
    /// The reader is reloaded by `commit_index`, and by nothing else, which is right while an
    /// index is written to: a merge is started by a commit, and the next commit sees what it
    /// published. A merge that finishes after the last commit has no next one to wait for, so
    /// the reader went on holding the pre-merge segments — their files undeletable, their
    /// deleted documents still searched, the merge's work unused — for as long as the index
    /// went unwritten.
    ///
    /// Looked for on the search path rather than on a timer: an index nobody searches costs
    /// nothing, and the reader tantivy would watch the file with (`OnCommitWithDelay`) is a
    /// thread per open index waking twice a second. A look is one `stat`, at most once per
    /// [`META_PROBE_INTERVAL_MS`] per index, and the first search to find a change pays the
    /// reload that every search after it benefits from.
    fn refresh_if_merged(&self, index: &str) {
        let Some(probe) = self.meta_probes.get(index) else {
            return;
        };
        let now = self.commit_clock_now();
        let last = probe.probed_ms.load(std::sync::atomic::Ordering::Relaxed);
        if now.saturating_sub(last) < META_PROBE_INTERVAL_MS
            || probe
                .probed_ms
                .compare_exchange(
                    last,
                    now,
                    std::sync::atomic::Ordering::Relaxed,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_err()
        {
            return;
        }
        let stamp = self.meta_stamp(index);
        let changed =
            stamp.is_some() && *probe.seen.lock().unwrap_or_else(|e| e.into_inner()) != stamp;
        // Released before the reload, which writes this map.
        drop(probe);
        // Not waited for: a reload already running is either a commit's, which will see what
        // this search saw, or began before it — and then the stamp it recorded differs from the
        // file's, so the next look reloads.
        if changed && let Err(e) = self.refresh_reader(index, ReloadTurn::Skip) {
            tracing::warn!(index = %index, error = %e, "Reload after a background merge failed");
        }
    }

    /// The lock that puts `index`'s reader reloads, and its first open, one after another.
    ///
    /// Tantivy's reload reads `meta.json`, builds a searcher from it, and then stores the
    /// searcher; two reloads at once store in whichever order they finish. A search that
    /// noticed a merge could begin its reload before a commit published, and store after the
    /// commit's own reload had: the reader then held the pre-commit searcher while the index's
    /// pending count read zero, which a delete by query takes to mean the searcher is current.
    /// And the later of two reloads of the same segments discarded the caches warmed for the
    /// first. One at a time, each reads the file after the one before it stored.
    pub(crate) fn reload_lock(&self, index: &str) -> Arc<std::sync::Mutex<()>> {
        if let Some(probe) = self.meta_probes.get(index) {
            return Arc::clone(&probe.reload);
        }
        Arc::clone(
            &self
                .meta_probes
                .entry(index.to_string())
                .or_insert_with(|| MetaProbe::new(None))
                .reload,
        )
    }

    /// Record what `index`'s `meta.json` looked like **before** a reader was opened or reloaded,
    /// so a change landing during the reload reads as a change afterwards, not as already seen.
    fn note_meta_seen(&self, index: &str, stamp: Option<MetaStamp>) {
        match self.meta_probes.get(index) {
            Some(probe) => {
                *probe.seen.lock().unwrap_or_else(|e| e.into_inner()) = stamp;
            }
            None => {
                self.meta_probes
                    .insert(index.to_string(), MetaProbe::new(stamp));
            }
        }
    }

    /// Smart refresh strategy for reader cache
    /// Tries fast reload first, falls back to remove + recreate if reload fails
    /// This preserves cache when possible while ensuring data freshness
    ///
    /// Either way the searchable view changes here, so the index's cached sizes go with it.
    /// The write that preceded a commit dropped them already, but a stats request in between
    /// measured the reader as it stood and cached that for `index_cache_expiry`; without this
    /// a client waiting on the node's own commit read the pre-commit count for the hour.
    pub(crate) fn smart_refresh_reader(&self, index: &str) -> Result<(), StoreError> {
        self.refresh_reader(index, ReloadTurn::Wait)
    }

    /// [`Self::smart_refresh_reader`], waiting for a reload already running on `index` or
    /// leaving the work to it — see [`ReloadTurn`] and [`Self::reload_lock`].
    pub(crate) fn refresh_reader(&self, index: &str, turn: ReloadTurn) -> Result<(), StoreError> {
        let lock = self.reload_lock(index);
        let _reloading = match turn {
            ReloadTurn::Wait => lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            ReloadTurn::Skip => match lock.try_lock() {
                Ok(held) => held,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
            },
        };

        // Dropped after the reload, on both paths, not before it: a stats request between a
        // drop and the reload would measure the old reader and cache it again.
        // Fast path: Try to reload existing reader. Cloned out of the map first — a clone shares
        // the reload — so the map's shard lock is not held across it: a reload rebuilds every
        // segment reader, and a first open of another index hashed to the same map shard would
        // queue behind it, with every search of the indexes on that shard queued behind the open.
        let cached = self.readers.get(index).map(|reader| reader.value().clone());
        if let Some(reader) = cached {
            let before = self.meta_stamp(index);
            match reader.reload() {
                Ok(_) => {
                    self.note_meta_seen(index, before);
                    tracing::debug!(index = %index, "Reader reloaded successfully (fast path)");
                    self.invalidate_size_cache(index);
                    return Ok(());
                }
                Err(e) => {
                    tracing::warn!(index = %index, error = %e, "Reader reload failed, falling back to recreation");
                }
            }
        }

        // Fallback: Remove and recreate (reliable path)
        self.readers.remove(index);
        self.invalidate_size_cache(index);
        tracing::debug!(index = %index, "Reader cache cleared, will recreate on next search (reliable path)");
        Ok(())
    }

    /// Get document by key from specific index
    pub fn get_by_key(&self, index: &str, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        // A key lookup opens nothing — redb's tables are shared and this reads one directly —
        // but it is still a reference to this index, and the eviction order is "least recently
        // used", not "least recently opened". An index answering lookups all day would
        // otherwise read as the coldest thing on the shard and be evicted out from under a
        // tenant who is plainly using it. `touch_open_index` only stamps an index that is
        // already open, so this cannot admit one.
        self.touch_open_index(index);

        let data_table_name = format!("data_{}", index);
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);

        let read_txn = self.kv.begin_read()?;

        match read_txn.open_table(data_table_def) {
            Ok(data_table) => match data_table.get(key)? {
                Some(value) => Ok(Some(
                    self.decode_row(index, value.value(), &mut None)?
                        .into_owned(),
                )),
                None => Ok(None),
            },
            Err(_) => Ok(None), // Table doesn't exist (index was deleted)
        }
    }

    /// Batch retrieve documents by keys from specific index
    /// More efficient than multiple get_by_key calls - uses single transaction
    pub fn get_batch_by_keys(
        &self,
        index: &str,
        keys: &[String],
    ) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        self.get_batch_by_keys_with(index, keys, None)
    }

    /// [`get_batch_by_keys`](Self::get_batch_by_keys) under a search deadline.
    ///
    /// A `limit` cap bounds the key count, not the work each key costs: the whole batch
    /// runs in one read transaction, so a search that came to its deadline during the
    /// Tantivy walk still pays the full fetch for a page nobody will read. The deadline is
    /// sampled every 256 keys — cheap enough to answer the budget, sparse enough to cost
    /// nothing against a B-tree lookup per key.
    pub fn get_batch_by_keys_with(
        &self,
        index: &str,
        keys: &[String],
        deadline: Option<&SearchDeadline>,
    ) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }

        let data_table_name = format!("data_{}", index);
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);

        // Single read transaction for all keys.
        let read_txn = self.kv.begin_read()?;
        let data_table = match read_txn.open_table(data_table_def) {
            Ok(table) => table,
            // An index never written holds nothing. Any other failure is the store's, and
            // answering it as "no such documents" would hide it behind an empty page.
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };

        let mut results = Vec::with_capacity(keys.len());
        // One copy of the dictionary for the page, taken on the first row that needs it.
        let mut doc_dict = None;

        for (i, key) in keys.iter().enumerate() {
            if i.is_multiple_of(256)
                && let Some(deadline) = deadline
            {
                deadline.check()?;
            }
            if let Some(value) = data_table.get(key.as_str())? {
                let doc = self.decode_row(index, value.value(), &mut doc_dict)?;
                results.push((key.clone(), doc.into_owned()));
            }
            // Skip keys that don't exist (document may have been deleted)
        }

        Ok(results)
    }

    /// Which of `keys` the store holds a row for, in `keys`' order, under a search deadline.
    ///
    /// [`get_batch_by_keys_with`](Self::get_batch_by_keys_with) without the bodies: a delete by
    /// query asks this of its matches to drop the ones deleted since the last commit, and has
    /// no use for the document itself unless a `text` clause is to be checked against it.
    ///
    /// One read transaction per [`PRESENCE_TXN_KEYS`] keys rather than one for the lot: a
    /// delete by query can ask this of millions of ids, and a read transaction held that long
    /// keeps every page the writer frees meanwhile from being reused. Each key is answered as
    /// of the transaction that read it, which is all a check against a moving store can be.
    pub fn keys_present_with(
        &self,
        index: &str,
        keys: &[String],
        deadline: Option<&SearchDeadline>,
    ) -> Result<Vec<bool>, StoreError> {
        let data_table_name = format!("data_{}", index);
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);
        let mut present = Vec::with_capacity(keys.len());
        for chunk in keys.chunks(PRESENCE_TXN_KEYS) {
            let read_txn = self.kv.begin_read()?;
            let data_table = match read_txn.open_table(data_table_def) {
                Ok(table) => table,
                // An index never written holds none of them. Any other failure is the store's,
                // and reading it as "none present" would make a delete match nothing and call
                // itself complete.
                Err(redb::TableError::TableDoesNotExist(_)) => {
                    present.resize(keys.len(), false);
                    return Ok(present);
                }
                Err(err) => return Err(err.into()),
            };
            for (i, key) in chunk.iter().enumerate() {
                if i.is_multiple_of(256)
                    && let Some(deadline) = deadline
                {
                    deadline.check()?;
                }
                present.push(data_table.get(key.as_str())?.is_some());
            }
        }
        Ok(present)
    }

    /// Helper: Get fields cache (Lock-Free Read)
    pub(crate) fn get_fields_for_index(
        &self,
        index: &str,
        tantivy_index: &Index,
    ) -> Result<SchemaFields, StoreError> {
        // Fast path: fields already cached
        if let Some(fields) = self.fields_cache.get(index) {
            return Ok(fields.value().clone());
        }

        // Derive fields from the opened Tantivy index (Field handles must match the index)
        let fields = Self::load_fields_from_existing_index(tantivy_index)?;
        self.fields_cache.insert(index.to_string(), fields.clone());
        Ok(fields)
    }

    /// Get or create a cached IndexReader for the given index.
    ///
    /// Lock-free fast path via DashMap. A reader reloads when `commit_index` tells it to, and
    /// when a search finds a background merge has published segments since
    /// ([`Self::refresh_if_merged`]).
    pub(crate) fn get_reader(
        &self,
        index: &str,
    ) -> Result<Option<(IndexReader, SchemaFields)>, StoreError> {
        self.touch_open_index(index);

        // Before the lookup below, which holds the map's shard lock while it runs: a reload
        // takes that lock itself.
        self.refresh_if_merged(index);

        // Fast path: Zero-lock retrieval from cache
        if let Some(reader_ref) = self.readers.get(index) {
            let reader = reader_ref.value();
            // No reload() here: `commit_index` reloads through `smart_refresh_reader` as part
            // of the commit, so a cached reader is already current.

            // Get fields (fast lookup)
            let tantivy_index = reader.searcher().index().clone();
            let fields = self.get_fields_for_index(index, &tantivy_index)?;

            return Ok(Some((reader.clone(), fields)));
        }

        // Slow path: Index not cached, need to open and cache it
        let index_path = self.index_dir(index)?;
        if !index_path.exists() || !index_path.join("meta.json").exists() {
            return Ok(None);
        }

        // A reader is an open index too. `readers` holds an `IndexReader` with its segment
        // readers and their fast-field caches, which is the largest of the ten per-index
        // structures now that the document cache is gone — counting only writers would leave
        // a search-only workload unbounded. Admitted as a reader: it may close only indexes
        // that hold no writer, so a search never pays another index's commit.
        self.admit_open_index(index, false);

        // An open is a reload's equal: it reads `meta.json` and publishes a searcher. Under
        // the reload lock, a commit's reload either finds the reader this puts in the map or
        // ran before the file was read here — never in between, where it would find no reader
        // to reload and leave this one on the pre-commit segments.
        let reload_lock = self.reload_lock(index);
        let opening = reload_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Taken before the open, for the same reason a reload takes it first.
        let opened_at = self.meta_stamp(index);

        // Use DashMap entry API for concurrent-safe creation
        let reader = self
            .readers
            .entry(index.to_string())
            .or_try_insert_with(|| {
                let tantivy_index = open_tantivy_index(&index_path)?;

                // `ReloadPolicy::Manual`, deliberately. Every commit in this process goes
                // through `commit_index`, which reloads the reader itself, so the alternative
                // (`OnCommitWithDelay`) would only ever reload a *second* time for a commit
                // already reflected here. That redundant reload is not free:
                //
                // - it makes tantivy spawn a `thread-tantivy-meta-file-watcher` per open
                //   index, each waking every 500ms forever to read and checksum meta.json,
                // - and because reload() rebuilds every SegmentReader, it discards the caches
                //   `warm_index` had just filled for the generation the first reload made.
                //
                // What manual reloading gives up: segments published by a background merge
                // become visible at the next commit rather than within 500ms. Nothing reads
                // stale data — the live searcher keeps its own (pre-merge) segments
                // referenced, and merges are triggered by commits anyway. A merge that ends
                // after the last commit is picked up by the first search that looks
                // (`refresh_if_merged`), which costs one `stat` a second instead of a thread.
                //
                // Also deliberately no tantivy `Warmer`: warmers run synchronously inside
                // reload(), which happens on the shard writer thread, so one would put
                // warming on the write hot path — and cost another thread per open index.
                // Warming is driven explicitly by `warm_index` instead.
                let reader = tantivy_index
                    .reader_builder()
                    .reload_policy(tantivy::ReloadPolicy::Manual)
                    .try_into()?;

                Ok::<IndexReader, StoreError>(reader)
            })?;

        self.note_meta_seen(index, opened_at);
        drop(opening);

        // Warm up fields cache
        let tantivy_index = reader.value().searcher().index().clone();
        let fields = self.get_fields_for_index(index, &tantivy_index)?;

        Ok(Some((reader.value().clone(), fields)))
    }

    /// Parse a query against an index without running it, and report what the parser found.
    ///
    /// This exists because the only way to learn whether a query parses used to be to run it and
    /// read what a search discarded. Checking that quotes and parentheses balance is not the same
    /// question: the interesting failure is a query that balances fine and still does not parse,
    /// and resolving a field name needs the index, so nothing above the engine can answer it.
    ///
    /// Parses through exactly the path a search takes — same normalization, same default field
    /// set, same lenient parser — so a query this accepts is one a search will run, and the
    /// clauses it reports as discarded are the clauses that search would drop.
    ///
    /// `Ok(None)` when the index has no Tantivy directory yet: an index that has a schema but has
    /// never been written to has nothing to resolve field names against. That is not an error,
    /// and it is the same distinction [`HybridStore::warm_index`] draws.
    pub fn validate_query(
        &self,
        index: &str,
        query: &str,
    ) -> Result<Option<QueryValidation>, StoreError> {
        let Some((reader, fields)) = self.get_reader(index)? else {
            return Ok(None);
        };

        let searcher = reader.searcher();
        let tantivy_index = searcher.index();
        let schema = self
            .get_schema_cached(index)?
            .unwrap_or_else(|| Arc::new(IndexSchema::default()));

        // An exact id or shadow-field lookup never reaches the parser on the search path —
        // `parse_exact_id_query` answers it from the key-value store — so validating it must
        // not report the identifier's field as a discarded clause.
        if parse_exact_id_query(query, &schema).is_some() {
            return Ok(Some(QueryValidation {
                normalized_query: query.to_string(),
                syntax_errors: Vec::new(),
                discarded: Vec::new(),
            }));
        }

        // A query refused before parsing — nested too deep — is a verdict here, not a failure:
        // the search it predicts would refuse it for the reason given.
        let prepared = match prepare_query_parser(
            tantivy_index,
            &fields,
            &schema,
            query,
            &self.config.query,
        ) {
            Ok(prepared) => prepared,
            Err(StoreError::QueryParser(tantivy::query::QueryParserError::SyntaxError(detail))) => {
                return Ok(Some(QueryValidation {
                    normalized_query: query.to_string(),
                    syntax_errors: vec![detail],
                    discarded: Vec::new(),
                }));
            }
            Err(e) => return Err(e),
        };

        // The query itself is discarded: what is wanted is the error list, which is the half a
        // search throws away after deciding it can still run.
        let (_parsed_query, parse_errors, range_notes) = prepared.parse();

        let syntax_errors: Vec<String> = parse_errors
            .iter()
            .filter(|err| !is_recovered_ambiguity(err))
            .filter_map(|err| match err {
                tantivy::query::QueryParserError::SyntaxError(detail) => Some(detail.clone()),
                _ => None,
            })
            .collect();

        // Syntax errors are reported above with the parser's own wording and position, so they
        // are kept out of the discarded list rather than appearing twice in weaker words.
        let semantic_errors: Vec<tantivy::query::QueryParserError> = parse_errors
            .into_iter()
            .filter(|err| !matches!(err, tantivy::query::QueryParserError::SyntaxError(_)))
            .collect();

        let mut discarded = describe_discarded_all(&semantic_errors, &prepared.named, &schema);
        discarded.extend(prepared.notes.iter().cloned());
        discarded.extend(range_notes);

        Ok(Some(QueryValidation {
            normalized_query: prepared.shown(),
            syntax_errors,
            discarded,
        }))
    }

    /// Search documents in a specific index
    /// Uses tantivy for search, then batch-retrieves complete documents from redb
    /// Returns (results, total_hits) where total_hits is the total number of matching documents
    pub fn search_documents(
        &self,
        index: &str,
        query: &str,
        limit: usize,
        _sort: Option<&SortSpec>,
    ) -> Result<SearchOutcome, StoreError> {
        self.search_documents_with(index, query, limit, _sort, &SearchOptions::default())
    }

    /// [`search_documents`](Self::search_documents) with the two things a node wants the
    /// shard to know: how long the search may run, and which fields the answer needs.
    ///
    /// This is the composition of the two phases a scatter-gather runs —
    /// [`search_keys`](Self::search_keys) then [`fetch_documents`](Self::fetch_documents)
    /// — so a one-shot call pays the same phases rather than a different path, and the
    /// whole storage test suite keeps answering it.
    pub fn search_documents_with(
        &self,
        index: &str,
        query: &str,
        limit: usize,
        sort: Option<&SortSpec>,
        opts: &SearchOptions<'_>,
    ) -> Result<SearchOutcome, StoreError> {
        let key_outcome = self.search_keys(index, query, limit, sort, opts)?;

        let ids: Vec<String> = key_outcome.hits.iter().map(|hit| hit.id.clone()).collect();
        let fetch = self.fetch_documents(
            index,
            &ids,
            opts.fields,
            opts.array_limit,
            opts.match_query,
            opts.grep,
            opts.deadline.as_ref(),
        )?;
        let fetched_count = fetch.docs.len();

        // The keys fixed the order; the fetch answered the documents. Re-attach each
        // key's score to its document in key order — an id whose document never came
        // back is skipped, exactly as a doc_map miss was before.
        let doc_map: HashMap<String, JsonValue> = fetch.docs.into_iter().collect();
        let hits: Vec<(f32, JsonValue)> = key_outcome
            .hits
            .iter()
            .filter_map(|hit| doc_map.get(&hit.id).map(|doc| (hit.score, doc.clone())))
            .collect();

        let mut timings = key_outcome.timings;
        timings.fetch_ms += fetch.fetch_ms;
        timings.build_ms += fetch.build_ms;
        timings.fetched_docs += fetched_count;
        debug!(index = %index, ?timings, "search stage timings");
        Ok(SearchOutcome {
            hits,
            total_hits: key_outcome.total_hits,
            discarded: key_outcome.discarded,
            approximate_sort: key_outcome.approximate_sort,
            narrowed_default_fields: key_outcome.narrowed_default_fields,
            emptied: key_outcome.emptied,
            grep: key_outcome.grep,
            timings,
        })
    }

    /// The first phase of [`search_documents_with`]: parse, walk, and resolve — the
    /// document keys the query's page needs, each with its score and normalized sort
    /// key, and no document bodies.
    ///
    /// `limit` bounds the *response size*, not the work: a `limit = 10` over a million
    /// matches still walks every match to rank them. `opts.deadline` is what bounds the
    /// work — it is wrapped around the parsed query so each segment walk checks the clock
    /// from inside, which is the only place a running `spawn_blocking` search can be
    /// stopped (the request timeout abandons the future; it cannot reach in here).
    ///
    /// `opts.fields` is answered by the fetch phase, not this one: a key has no fields
    /// to trim.
    pub fn search_keys(
        &self,
        index: &str,
        query: &str,
        limit: usize,
        sort: Option<&SortSpec>,
        opts: &SearchOptions<'_>,
    ) -> Result<KeyOutcome, StoreError> {
        let mut outcome = self.walk_keys(index, query, limit, sort, opts)?;
        // The walk measured as it went; a path that answered without one — an exact id,
        // an index with no commit yet — is measured on its own.
        if let (Some(spec), None) = (opts.metrics, &outcome.metrics) {
            outcome.metrics = Some(self.measure(index, query, spec, opts.deadline.as_ref())?);
        }
        Ok(outcome)
    }

    /// [`search_keys`](Self::search_keys)'s page of keys and count, and the metrics when it
    /// walked the matches for them.
    fn walk_keys(
        &self,
        index: &str,
        query: &str,
        limit: usize,
        _sort: Option<&SortSpec>,
        opts: &SearchOptions<'_>,
    ) -> Result<KeyOutcome, StoreError> {
        // Get reader and field mapping from cache or disk
        let (reader, fields) = match self.get_reader(index)? {
            Some(r) => r,
            None => {
                // Normal for an index with no commits yet, and emitted once per shard per
                // search — four lines for one query against an empty index at `warn`.
                debug!(index = %index, "No tantivy reader found for index");
                return Ok(KeyOutcome::default());
            }
        };

        let searcher = reader.searcher();
        let tantivy_index = searcher.index();

        // Get cached schema to determine which fields are indexed
        let schema = self
            .get_schema_cached(index)?
            .unwrap_or_else(|| Arc::new(IndexSchema::default()));

        let mut timings = SearchTimings::default();

        // Built here so the walks below can measure as they collect.
        let metrics = opts
            .metrics
            .map(|spec| crate::metrics::MetricsCollector::new(&tantivy_index.schema(), spec))
            .map(|collector| collector.map(|c| c.with_deadline(opts.deadline.as_ref())))
            .transpose()?;
        let measured = |extremes: Option<crate::metrics::Measured>| {
            metrics
                .as_ref()
                .zip(extremes)
                .map(|(m, e)| m.metrics_from(e))
        };

        // Count-only mode: limit=0 means return just total_hits without document data.
        // Counts without collecting a page, and skips all redb lookups.
        if limit == 0 {
            // For exact ID queries, we can short-circuit: total_hits is 0 or 1
            if let Some((id_value, _)) =
                parse_exact_id_query(query, &schema).filter(|_| opts.grep.is_none())
            {
                let fetch_start = Instant::now();
                let exists = self.get_batch_by_keys(index, &[id_value])?.len();
                timings.fetch_ms = fetch_start.elapsed().as_millis() as u64;
                timings.fetched_docs = exists;
                let total_hits = if exists > 0 { 1 } else { 0 };
                // No parse happens on this path, so nothing can be discarded.
                debug!(index = %index, ?timings, "search stage timings");
                return Ok(KeyOutcome {
                    total_hits,
                    timings,
                    ..Default::default()
                });
            }

            let parse_start = Instant::now();
            let prepared =
                prepare_query_parser(tantivy_index, &fields, &schema, query, &self.config.query)?;
            let (parsed_query, parse_errors, range_notes) = prepared.parse();
            timings.parse_ms = parse_start.elapsed().as_millis() as u64;
            let mut discarded = describe_discarded_all(&parse_errors, &prepared.named, &schema);
            discarded.extend(prepared.notes.iter().cloned());
            discarded.extend(range_notes);
            let normalized_query = prepared.shown();
            let narrowed_default_fields = prepared.narrowed.clone();

            let emptied =
                !discarded.is_empty() && nothing_survived(parsed_query.as_ref(), &parse_errors);

            if !discarded.is_empty() {
                if emptied {
                    warn!(
                        index = %index,
                        query = %normalized_query,
                        discarded = ?discarded,
                        "Count-only: every clause was discarded; nothing was left to run and the count is zero"
                    );
                } else {
                    warn!(
                        index = %index,
                        query = %normalized_query,
                        discarded = ?discarded,
                        "Count-only: query parser discarded clauses; the count does not answer the query as written"
                    );
                }
            }

            // Emptied is emptied whatever the parser built: it may have put match-all in place of
            // the clauses it dropped (`match_all_substituted`), which would count every document.
            let parsed_query: Box<dyn tantivy::query::Query> = if emptied {
                Box::new(tantivy::query::EmptyQuery)
            } else {
                parsed_query
            };
            let (parsed_query, grep) = self.grep_restrict(
                index,
                &searcher,
                &schema,
                fields.id,
                parsed_query,
                emptied,
                opts,
                &mut timings,
            )?;
            let countable = counted_by_the_index(parsed_query.as_ref());
            let parsed_query = with_deadline(parsed_query, opts.deadline.as_ref());
            let walk_start = Instant::now();
            let (total_hits, extremes) = count_matches(
                &searcher,
                parsed_query.as_ref(),
                countable,
                metrics.as_ref(),
                opts.deadline.as_ref(),
            )?;
            timings.walk_ms = walk_start.elapsed().as_millis() as u64;

            debug!(
                index = %index,
                total_hits = total_hits,
                "Count-only search completed (limit=0)"
            );

            debug!(index = %index, ?timings, "search stage timings");
            return Ok(KeyOutcome {
                total_hits,
                discarded,
                narrowed_default_fields,
                emptied,
                timings,
                metrics: measured(extremes),
                grep,
                ..Default::default()
            });
        }

        // Check if this is an exact ID lookup (id:field or shadow field) that can bypass Tantivy
        if let Some((id_value, _is_exact_id_query)) =
            parse_exact_id_query(query, &schema).filter(|_| opts.grep.is_none())
        {
            debug!(
                index = %index,
                id_value = %id_value,
                "Exact ID query detected, bypassing Tantivy search"
            );

            // The key phase answers keys, not documents — but an id that names no stored
            // document is no hit at all, so existence is checked here the same way the
            // count path checks it.
            let fetch_start = Instant::now();
            let exists = !self
                .get_batch_by_keys(index, std::slice::from_ref(&id_value))?
                .is_empty();
            timings.fetch_ms = fetch_start.elapsed().as_millis() as u64;
            timings.fetched_docs = exists as usize;

            let hits = if exists {
                vec![KeyHit {
                    score: 1.0,
                    id: id_value,
                    sort_key: None,
                }]
            } else {
                Vec::new()
            };
            let total_hits = hits.len();
            // No parse happens on this path, so nothing can be discarded.
            debug!(index = %index, ?timings, "search stage timings");
            return Ok(KeyOutcome {
                hits,
                total_hits,
                timings,
                ..Default::default()
            });
        }

        let parse_start = Instant::now();
        let prepared =
            prepare_query_parser(tantivy_index, &fields, &schema, query, &self.config.query)?;

        // Lenient, so one bad clause does not fail the whole query; what it drops is reported
        // through `SearchOutcome::discarded` rather than swallowed.
        let (parsed_query, parse_errors, range_notes) = prepared.parse();
        timings.parse_ms = parse_start.elapsed().as_millis() as u64;
        let mut discarded = describe_discarded_all(&parse_errors, &prepared.named, &schema);
        discarded.extend(prepared.notes.iter().cloned());
        discarded.extend(range_notes);
        let normalized_query = prepared.shown();
        let narrowed_default_fields = prepared.narrowed.clone();

        let emptied =
            !discarded.is_empty() && nothing_survived(parsed_query.as_ref(), &parse_errors);

        if !discarded.is_empty() {
            // A dropped clause does not move the result set one way: it widens a conjunction,
            // narrows a disjunction, and empties a query that had nothing else to run. Only the
            // last is knowable from here, and it is the one worth separating — the zero an
            // emptied query reports is not a negative answer, it is no answer at all.
            if emptied {
                warn!(
                    index = %index,
                    query = %normalized_query,
                    discarded = ?discarded,
                    "Every clause was discarded; nothing was left to run and the result set is empty"
                );
            } else {
                warn!(
                    index = %index,
                    query = %normalized_query,
                    discarded = ?discarded,
                    "Query parser discarded clauses; the results do not answer the query as written"
                );
            }
        }

        // Emptied is emptied whatever the parser built: it may have put match-all in place of the
        // clauses it dropped (`match_all_substituted`), which would answer every document.
        let parsed_query: Box<dyn tantivy::query::Query> = if emptied {
            Box::new(tantivy::query::EmptyQuery)
        } else {
            parsed_query
        };
        let (parsed_query, grep) = self.grep_restrict(
            index,
            &searcher,
            &schema,
            fields.id,
            parsed_query,
            emptied,
            opts,
            &mut timings,
        )?;
        let countable = counted_by_the_index(parsed_query.as_ref());
        // The deadline rides on the query from here on: every collector path below —
        // scored, sorted, count-only — walks segments through it.
        let parsed_query = with_deadline(parsed_query, opts.deadline.as_ref());

        // Flag set when sorting by a string field with no fast column (post-resolve
        // alphabetic sort). The field name and order are captured here and used after
        // the candidate fetch.
        let mut string_sort: Option<(String, SortOrder)> = None;

        // A sort on `id` or a shadow name is a sort on the document key: the resolve
        // stage reads the ids straight off the sort keys rather than the store.
        // Declared out here because the resolve stage is outside the sort block.
        let mut sorted_by_document_key = false;

        let (top_docs, total_hits, extremes) = if let Some(sort_spec) = _sort {
            // A sort names one value under two names, and on an index with a shadow field they
            // are not the same name.
            //
            // A shadow field *is* the document key under the source's own name: the query path
            // maps it to `id` (`rewrite_shadow_fields`), so a sort maps the same way or the two
            // disagree about what the caller's name means. That gives the column to order on.
            // But the value the caller reads back is not under that name — shadow
            // reconstruction *replaces* `id` with the shadow field on the way out (see
            // `reconstruct_shadow_fields_owned`), so the post-fetch sort below, and every merge
            // above this one, has to look for it under the name the document actually carries.
            let sorts_by_document_key =
                sort_spec.field == "id" || schema.is_shadow_field(&sort_spec.field);
            sorted_by_document_key = sorts_by_document_key;
            let column_name: &str = if sorts_by_document_key {
                "id"
            } else {
                &sort_spec.field
            };
            let document_name: String = if sorts_by_document_key {
                document_key_field(&schema)
            } else {
                sort_spec.field.clone()
            };

            // Get field from schema to check type and FAST flag
            let schema = tantivy_index.schema();

            // `_seq` is FAST, so it would otherwise satisfy every check below and sort — but
            // only within one shard. Document bodies are served from redb, which has no `_seq`
            // key, so nothing is stamped for a scatter-gather merge to order by: the caller
            // gets a partial ordering and no error. Every field listing already hides `_seq`,
            // so refusing it here is what makes the engine agree with what `sortable_fields`
            // advertises.
            if sort_spec.field == "_seq" {
                return Err(StoreError::FieldNotFound(sort_spec.field.clone()));
            }

            // A name that is no field of its own may be a path inside a json field:
            // `cells.amount`, `cells.k8s\.node`. Anything else after a dot names nothing.
            let (field, json_path) = match schema.get_field(column_name) {
                Ok(field) => (field, ""),
                Err(_) => schema
                    .find_field(column_name)
                    .filter(|(field, path)| {
                        !path.is_empty()
                            && matches!(
                                schema.get_field_entry(*field).field_type(),
                                tantivy::schema::FieldType::JsonObject(_)
                            )
                    })
                    .ok_or_else(|| StoreError::FieldNotFound(sort_spec.field.clone()))?,
            };

            let field_entry = schema.get_field_entry(field);

            // Text/String fields don't require the FAST flag — they use a post-fetch sort.
            let is_str_field =
                matches!(field_entry.field_type(), tantivy::schema::FieldType::Str(_));

            if !field_entry.is_fast() && !is_str_field {
                return Err(StoreError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "Field '{}' is not marked as FAST. Only FAST fields support sorting.",
                        sort_spec.field
                    ),
                )));
            }

            let order = match sort_spec.order {
                SortOrder::Asc => tantivy::Order::Asc,
                SortOrder::Desc => tantivy::Order::Desc,
            };

            // Run a TopDocs sort ordered by a FAST field of the given type. The generic
            // type MUST match the field's actual type — `order_by_fast_field::<u64>` on an
            // i64/f64/date field returns a Tantivy SchemaError at collection time.
            // The collector's ordering value is kept, normalized to `SortKey` by the
            // conversion each branch passes: the merge above orders on it, so it is no
            // longer discarded the way a full-document search discarded it.
            macro_rules! collect_sorted {
                ($t:ty, $key:expr) => {{
                    let top_docs_collector = tantivy::collector::TopDocs::with_limit(limit)
                        .order_by_fast_field::<$t>(column_name, order);

                    // A sorted page gains nothing from a count apart: it walks every match
                    // whatever the count does, so one walk collects both.
                    let walk_start = Instant::now();
                    let (sorted, total_hits, extremes): (
                        Vec<(Option<$t>, tantivy::DocAddress)>,
                        _,
                        _,
                    ) = collect_page(
                        &searcher,
                        parsed_query.as_ref(),
                        top_docs_collector,
                        false,
                        metrics.as_ref(),
                        opts.deadline.as_ref(),
                    )?;
                    timings.walk_ms += walk_start.elapsed().as_millis() as u64;

                    let docs: Vec<(Option<SortKey>, tantivy::DocAddress)> = sorted
                        .into_iter()
                        .map(|(key, addr)| (($key)(key), addr))
                        .collect();
                    (SearchResult::Sorted(docs), total_hits, extremes)
                }};
            }

            // u64, i64, f64 and Date sort on their FAST column; text sorts on its own when it
            // has one, and falls back to a post-fetch sort of scored candidates when it does not.
            match field_entry.field_type() {
                tantivy::schema::FieldType::U64(_) => {
                    collect_sorted!(u64, |v: Option<u64>| v.map(SortKey::U64))
                }
                tantivy::schema::FieldType::I64(_) => {
                    collect_sorted!(i64, |v: Option<i64>| v.map(SortKey::I64))
                }
                tantivy::schema::FieldType::F64(_) => {
                    collect_sorted!(f64, |v: Option<f64>| v.map(SortKey::F64))
                }
                tantivy::schema::FieldType::Date(_) => {
                    collect_sorted!(tantivy::DateTime, |v: Option<tantivy::DateTime>| {
                        v.map(|d| SortKey::Date(d.into_timestamp_secs()))
                    })
                }
                // Tantivy has no typed collector for an ip column — its values are 128-bit, and
                // `order_by_fast_field` takes a `FastValue` — so the column is read here. Each
                // address is ranked so that the collector, which keeps the greatest, keeps them in
                // the order asked; a document without one ranks below every address and comes last
                // either way, as in every other sort. A list sorts by its first address.
                tantivy::schema::FieldType::IpAddr(_) => {
                    let descending = matches!(order, tantivy::Order::Desc);
                    let name = column_name.to_string();
                    let top_docs_collector = tantivy::collector::TopDocs::with_limit(limit)
                        .order_by(move |segment: &tantivy::SegmentReader| {
                            let column = segment.fast_fields().ip_addr(&name).ok();
                            move |doc: tantivy::DocId| -> (bool, u128) {
                                match column.as_ref().and_then(|column| column.first(doc)) {
                                    Some(address) => {
                                        let value = u128::from(address);
                                        (true, if descending { value } else { u128::MAX - value })
                                    }
                                    None => (false, 0),
                                }
                            }
                        });
                    let walk_start = Instant::now();
                    let (sorted, total_hits, extremes): (
                        Vec<((bool, u128), tantivy::DocAddress)>,
                        _,
                        _,
                    ) = collect_page(
                        &searcher,
                        parsed_query.as_ref(),
                        top_docs_collector,
                        false,
                        metrics.as_ref(),
                        opts.deadline.as_ref(),
                    )?;
                    timings.walk_ms += walk_start.elapsed().as_millis() as u64;
                    let docs: Vec<(Option<SortKey>, tantivy::DocAddress)> = sorted
                        .into_iter()
                        .map(|((present, ranked), addr)| {
                            let value = if descending {
                                ranked
                            } else {
                                u128::MAX - ranked
                            };
                            (present.then(|| SortKey::Ip(format!("{value:032x}"))), addr)
                        })
                        .collect();
                    (SearchResult::Sorted(docs), total_hits, extremes)
                }
                // A path inside a json field: numbers, then dates, then text, then booleans,
                // each in the order asked — see `json_sort`. The fast check above is the json
                // field's, which has a column per path only when it indexes paths.
                tantivy::schema::FieldType::JsonObject(_) if !json_path.is_empty() => {
                    let descending = matches!(order, tantivy::Order::Desc);
                    let top_docs_collector =
                        tantivy::collector::TopDocs::with_limit(limit).order_by(
                            crate::json_sort::SortByJsonPath::new(column_name, descending),
                        );
                    let walk_start = Instant::now();
                    let (sorted, total_hits, extremes): (
                        Vec<(crate::json_sort::PathSortKey, tantivy::DocAddress)>,
                        _,
                        _,
                    ) = collect_page(
                        &searcher,
                        parsed_query.as_ref(),
                        top_docs_collector,
                        false,
                        metrics.as_ref(),
                        opts.deadline.as_ref(),
                    )?;
                    timings.walk_ms += walk_start.elapsed().as_millis() as u64;
                    let docs: Vec<(Option<SortKey>, tantivy::DocAddress)> = sorted
                        .into_iter()
                        .map(|(key, addr)| (key.into_sort_key(), addr))
                        .collect();
                    (SearchResult::Sorted(docs), total_hits, extremes)
                }
                // A text field with a fast column is sorted by the column, in the collector,
                // like any other sortable type. Tantivy keys this on the term ordinal, which
                // its term dictionary holds in lexicographic order, so the result is a true
                // alphabetical total order over *every* match rather than over a sample —
                // which is what makes a deep page of a text sort mean anything.
                tantivy::schema::FieldType::Str(_) if field_entry.is_fast() => {
                    let top_docs_collector = tantivy::collector::TopDocs::with_limit(limit)
                        .order_by_string_fast_field(column_name, order);
                    let walk_start = Instant::now();
                    let (sorted, total_hits, extremes): (
                        Vec<(Option<String>, tantivy::DocAddress)>,
                        _,
                        _,
                    ) = collect_page(
                        &searcher,
                        parsed_query.as_ref(),
                        top_docs_collector,
                        false,
                        metrics.as_ref(),
                        opts.deadline.as_ref(),
                    )?;
                    timings.walk_ms += walk_start.elapsed().as_millis() as u64;

                    // The key is the sort value — kept for every string sort now, since
                    // the merge orders on it. When the sort named the document key the
                    // column ordered on is `id`, so each key is also the hit's
                    // identifier and the resolve stage reads it straight back.
                    let docs: Vec<(Option<SortKey>, tantivy::DocAddress)> = sorted
                        .into_iter()
                        .map(|(key, addr)| (key.map(SortKey::Str), addr))
                        .collect();
                    (SearchResult::Sorted(docs), total_hits, extremes)
                }
                tantivy::schema::FieldType::Str(_) => {
                    // No fast column on this field, so there is nothing to order on in the
                    // collector: candidates are taken by relevance and sorted alphabetically
                    // after the redb fetch. The result is the alphabetical order *of the
                    // highest-scoring `limit * 2`*, not of everything that matched — the
                    // alphabetically first document does not score its way in unless the query
                    // happens to favour it.
                    //
                    // Declaring the field `fast` takes the branch above instead and removes the
                    // approximation. The column is written at index time, so that declaration
                    // has to be in place before the data is: on an index that already exists
                    // there is no way to add one, and no reindex to add it with (ROADMAP
                    // Phase 15). `sortable` on the field's description reports which case an
                    // index is in.
                    //
                    // `debug`, not `warn`: this fires once per shard per search, and the caller
                    // is told in the response itself through `approximate_sort` — which is where
                    // it can be acted on. A log line per query would be noise in front of an
                    // operator who cannot fix it from there anyway.
                    debug!(
                        index = %index,
                        field = %sort_spec.field,
                        "sorting on a text field without a fast column; the order returned is \
                         the alphabetical order of the top-scoring candidates, not of all matches"
                    );
                    let budget = limit.saturating_mul(2);
                    string_sort = Some((document_name, sort_spec.order));

                    let top_docs_collector =
                        tantivy::collector::TopDocs::with_limit(budget).order_by_score();
                    // A relevance page, so it prunes like the default one below.
                    let walk_start = Instant::now();
                    let (top_docs, total_hits, extremes) = collect_page(
                        &searcher,
                        parsed_query.as_ref(),
                        top_docs_collector,
                        countable,
                        metrics.as_ref(),
                        opts.deadline.as_ref(),
                    )?;
                    timings.walk_ms += walk_start.elapsed().as_millis() as u64;
                    (SearchResult::Unsorted(top_docs), total_hits, extremes)
                }
                _ => {
                    return Err(StoreError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "Field '{}' type {:?} is not sortable. Supported types: u64, i64, f64, date (FAST), text, string.",
                            sort_spec.field,
                            field_entry.field_type()
                        ),
                    )));
                }
            }
        } else {
            // Default: by relevance. A query whose count the index answers collects its page
            // alone, so the walk prunes (see `counted_by_the_index`).
            let top_docs_collector =
                tantivy::collector::TopDocs::with_limit(limit).order_by_score();
            let walk_start = Instant::now();
            let (top_docs, total_hits, extremes) = collect_page(
                &searcher,
                parsed_query.as_ref(),
                top_docs_collector,
                countable,
                metrics.as_ref(),
                opts.deadline.as_ref(),
            )?;
            timings.walk_ms += walk_start.elapsed().as_millis() as u64;

            (SearchResult::Unsorted(top_docs), total_hits, extremes)
        };

        debug!(
            index = %index,
            hits_returned = match &top_docs {
                SearchResult::Sorted(docs) => docs.len(),
                SearchResult::Unsorted(docs) => docs.len(),
            },
            total_hits = total_hits,
            "Tantivy search completed"
        );

        let metrics = measured(extremes);
        let is_empty = match &top_docs {
            SearchResult::Sorted(docs) => docs.is_empty(),
            SearchResult::Unsorted(docs) => docs.is_empty(),
        };

        if is_empty {
            debug!(index = %index, ?timings, "search stage timings");
            return Ok(KeyOutcome {
                total_hits,
                discarded,
                narrowed_default_fields,
                emptied,
                timings,
                metrics,
                grep,
                ..Default::default()
            });
        }

        // The resolve stage starts here: doc addresses in, document ids out — the
        // fast-column batch reads first, the stored-document loop for what they miss.
        let resolve_start = Instant::now();

        // Step 1: Extract document IDs from Tantivy results. `id` carries a fast column on
        // indexes built since it gained one, but a per-hit `ord_to_str` re-opens the term
        // block and scans it from the top — slower than a stored-document read on a warm
        // block cache. The column pays off only as a batch: collect a segment's hit ords,
        // sort them, and let `sorted_ords_to_term_cb` walk the dictionary once. That is
        // worth doing only when a segment contributes enough hits packed densely enough —
        // a handful of hits spread over the term range would scan most of the dictionary
        // to answer a few ids, so sparse hits keep the stored-document read, which is also
        // the fallback for a hit the column does not answer. Whether this index has the
        // column at all is a question its own schema answers — the declared `fast` is the
        // builder's intent, not what an older index was built with — so a legacy index
        // takes the stored-document path it always used.
        const DENSE_HIT_MIN: usize = 32;
        const DENSE_HIT_SPAN: u64 = 4;

        let capacity = match &top_docs {
            SearchResult::Sorted(docs) => docs.len(),
            SearchResult::Unsorted(docs) => docs.len(),
        };
        let mut resolved: Vec<Option<String>> = Vec::with_capacity(capacity);
        let hits: Vec<(f32, Option<SortKey>, tantivy::DocAddress)> = match top_docs {
            // For sorted results the order is what matters, and the key travels with the
            // hit: a document-key sort's key is the id itself, so it answers every
            // position outright; every other hit starts unresolved. The score is a 1.0
            // placeholder, exactly as before.
            SearchResult::Sorted(docs) => docs
                .into_iter()
                .map(|(key, addr)| {
                    let id = match &key {
                        Some(SortKey::Str(id)) if sorted_by_document_key => Some(id.clone()),
                        _ => None,
                    };
                    resolved.push(id);
                    (1.0, key, addr)
                })
                .collect(),
            SearchResult::Unsorted(docs) => docs
                .into_iter()
                .map(|(score, addr)| {
                    resolved.push(None);
                    (score, None, addr)
                })
                .collect(),
        };
        let mut keyed: Vec<KeyHit> = Vec::with_capacity(capacity);

        let id_is_fast = tantivy_index.schema().get_field_entry(fields.id).is_fast();
        if id_is_fast && hits.len() >= DENSE_HIT_MIN {
            let mut by_segment: Vec<Vec<usize>> = (0..searcher.segment_readers().len())
                .map(|_| Vec::new())
                .collect();
            for (pos, (_, _, doc_address)) in hits.iter().enumerate() {
                if resolved[pos].is_none() {
                    by_segment[doc_address.segment_ord as usize].push(pos);
                }
            }
            for (segment_ord, positions) in by_segment.iter().enumerate() {
                if positions.len() < DENSE_HIT_MIN {
                    continue;
                }
                let Some(column) = searcher.segment_readers()[segment_ord]
                    .fast_fields()
                    .str("id")
                    .ok()
                    .flatten()
                else {
                    continue;
                };
                let mut ord_pos: Vec<(u64, usize)> = positions
                    .iter()
                    .filter_map(|&pos| {
                        column
                            .term_ords(hits[pos].2.doc_id)
                            .next()
                            .map(|ord| (ord, pos))
                    })
                    .collect();
                ord_pos.sort_unstable_by_key(|&(ord, _)| ord);
                let (Some(&(first_ord, _)), Some(&(last_ord, _))) =
                    (ord_pos.first(), ord_pos.last())
                else {
                    continue;
                };
                if last_ord - first_ord + 1 > DENSE_HIT_SPAN * ord_pos.len() as u64 {
                    continue;
                }
                // One walk over the hit ords; the callback fires once per ord in order. A
                // failed or truncated walk leaves positions unresolved, and the stored
                // document answers them below.
                let mut positions_it = ord_pos.iter().map(|&(_, pos)| pos);
                let _ = column.dictionary().sorted_ords_to_term_cb(
                    ord_pos.iter().map(|&(ord, _)| ord),
                    |term| {
                        if let Some(pos) = positions_it.next() {
                            resolved[pos] = std::str::from_utf8(term).ok().map(str::to_string);
                        }
                        Ok(())
                    },
                );
            }
        }

        for (pos, (score, sort_key, doc_address)) in hits.into_iter().enumerate() {
            if pos.is_multiple_of(256)
                && let Some(deadline) = opts.deadline.as_ref()
            {
                deadline.check()?;
            }
            let id_str = match resolved[pos].take() {
                Some(id) => Some(id),
                None => {
                    let doc: tantivy::TantivyDocument = searcher.doc(doc_address)?;
                    doc.get_first(fields.id)
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                }
            };
            match id_str {
                Some(id_str) => {
                    debug!(
                        index = %index,
                        doc_id = %id_str,
                        doc_addr = ?doc_address,
                        "Tantivy document matched"
                    );
                    keyed.push(KeyHit {
                        score,
                        id: id_str,
                        sort_key,
                    });
                }
                None => {
                    // The stored document answered nothing — fetch it once more only to say
                    // what it was. Corrupt-state logging, not a hot path.
                    let tantivy_doc = searcher
                        .doc(doc_address)
                        .map(|doc: tantivy::TantivyDocument| doc.to_json(&tantivy_index.schema()))
                        .unwrap_or_else(|_| "<unreadable>".to_string());
                    warn!(
                        index = %index,
                        doc_addr = ?doc_address,
                        tantivy_doc = %tantivy_doc,
                        "Tantivy document missing or invalid 'id' field"
                    );
                }
            }
        }

        debug!(
            index = %index,
            ids_extracted = keyed.len(),
            "Extracted document IDs from tantivy results"
        );

        timings.resolve_ms = resolve_start.elapsed().as_millis() as u64;

        // Read before the sort below consumes it: an approximate order is a property of
        // the answer, and the caller has to be able to see it on the answer.
        //
        // Named as the *documents* name it, not as the request did. The two differ only
        // when the sort is on the document key of a shadow index, where a caller may say
        // `id` and every hit comes back carrying the shadow name instead — reporting
        // `id` there names a field absent from every hit in the same response, which is
        // the one thing a caller cannot check the order against.
        let approximate_sort = string_sort.as_ref().map(|(name, _)| name.clone());

        // The one branch that must read documents to order them: `limit * 2` candidates
        // were collected by score, so the sort field is fetched for those alone, the
        // candidates are ordered on it, and the result is cut back to `limit`. The
        // bodies are dropped at the cut — the fetch phase re-reads the page that
        // survives, which is cheaper than carrying twice the documents forward.
        if let Some((document_name, order)) = string_sort {
            if let Some(deadline) = opts.deadline.as_ref() {
                deadline.check()?;
            }
            let candidate_ids: Vec<String> = keyed.iter().map(|hit| hit.id.clone()).collect();
            let projected = [document_name.clone()];
            // Uncapped: the sort reads the field's value off the whole document, and these
            // bodies are dropped at the cut below — the page is fetched again, capped.
            let fetch = self.fetch_documents(
                index,
                &candidate_ids,
                Some(&projected),
                None,
                // Uncapped, so nothing is cut and nothing to lead with.
                None,
                // The sort reads one field; no lines.
                None,
                opts.deadline.as_ref(),
            )?;
            timings.fetch_ms += fetch.fetch_ms;
            timings.build_ms += fetch.build_ms;
            timings.fetched_docs += fetch.docs.len();
            let doc_map: HashMap<String, JsonValue> = fetch.docs.into_iter().collect();

            // The documents arrive in Tantivy's order, which is total — it breaks its
            // own ties on document address — so a value repeated across documents falls
            // back to that order rather than to whatever the comparison happened to
            // leave in place. Stated as a comparison on the original position instead of
            // relying on the sort being stable: a later switch to `sort_unstable_by`
            // would otherwise make this shard's answer vary between runs, and every
            // merge above it inherits that.
            let mut ranked: Vec<(usize, Option<String>, KeyHit)> = keyed
                .into_iter()
                .enumerate()
                .filter_map(|(position, hit)| {
                    doc_map.get(&hit.id).map(|doc| {
                        let value = doc
                            .get(&document_name)
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        (position, value, hit)
                    })
                })
                .collect();
            ranked.sort_by(|(left_position, av, _), (right_position, bv, _)| {
                let base = match (av, bv) {
                    (Some(ax), Some(bx)) => ax.cmp(bx),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                };
                let base = match order {
                    SortOrder::Asc => base,
                    SortOrder::Desc => base.reverse(),
                };
                base.then_with(|| left_position.cmp(right_position))
            });
            ranked.truncate(limit);
            keyed = ranked
                .into_iter()
                .map(|(_, value, mut hit)| {
                    hit.sort_key = value.map(SortKey::Str);
                    hit
                })
                .collect();
        }

        debug!(index = %index, ?timings, "search stage timings");
        Ok(KeyOutcome {
            hits: keyed,
            total_hits,
            discarded,
            approximate_sort,
            narrowed_default_fields,
            emptied,
            timings,
            metrics,
            grep,
        })
    }

    /// `query` restricted to the documents whose stored text `opts.grep` matches (ROADMAP Y6),
    /// with what the grep did; `query` as it is when no grep was asked.
    ///
    /// The candidates are `query` ANDed with the pattern's required literals as phrases on the
    /// field's trigram column; each one's stored row is read and the pattern run on its text, up
    /// to the node's `grep_max_candidates`. The query returned matches the verified documents
    /// alone and scores them as `query` does, so every walk after it — page, sort, count,
    /// metrics — sees only real matches.
    #[allow(clippy::too_many_arguments)]
    fn grep_restrict(
        &self,
        index: &str,
        searcher: &tantivy::Searcher,
        schema: &IndexSchema,
        id_field: tantivy::schema::Field,
        query: Box<dyn tantivy::query::Query>,
        emptied: bool,
        opts: &SearchOptions<'_>,
        timings: &mut SearchTimings,
    ) -> Result<
        (
            Box<dyn tantivy::query::Query>,
            Option<crate::grep::GrepReport>,
        ),
        StoreError,
    > {
        use crate::grep::{
            GrepReport, VerifiedDocs, candidate_query, compile, matches, required_literals,
            trigram_column,
        };
        use tantivy::query::{BooleanQuery, ConstScoreQuery, Occur};
        let Some(spec) = opts.grep else {
            return Ok((query, None));
        };
        let refused = |message: String| {
            StoreError::QueryParser(tantivy::query::QueryParserError::SyntaxError(message))
        };
        let regex = compile(spec)?;
        let column_name = trigram_column(schema, &spec.field)?;
        if emptied {
            return Ok((query, Some(GrepReport::default())));
        }
        let tantivy_index = searcher.index();
        let column = tantivy_index
            .schema()
            .get_field(&column_name)
            .map_err(|_| {
                refused(format!(
                    "the trigram column '{column_name}' of '{}' is declared but not built yet; \
                 rebuild the index",
                    spec.field
                ))
            })?;
        let literals = required_literals(&spec.pattern)?;
        // `0` is the library default: no cap.
        let cap = match self.config.query.grep_max_candidates {
            0 => usize::MAX,
            cap => cap,
        };
        let walk_start = Instant::now();
        let candidates: Box<dyn tantivy::query::Query> =
            match candidate_query(tantivy_index, column, &literals)? {
                Some(trigrams) => Box::new(BooleanQuery::new(vec![
                    (Occur::Must, query.box_clone()),
                    (Occur::Must, Box::new(ConstScoreQuery::new(trigrams, 0.0))),
                ])),
                None => query.box_clone(),
            };
        let candidates = with_deadline(candidates, opts.deadline.as_ref());
        let found = deadline_or(
            searcher.search(candidates.as_ref(), &tantivy::collector::DocSetCollector),
            opts.deadline.as_ref(),
        )?;
        timings.walk_ms += walk_start.elapsed().as_millis() as u64;
        if literals.is_empty() && found.len() > cap {
            return Err(refused(format!(
                "the grep pattern `{}` holds no literal of three characters to find candidates \
                 by, and the rest of the query leaves {} documents on a shard, past the {cap} a \
                 search verifies; put a literal in the pattern or narrow the query",
                spec.pattern,
                found.len()
            )));
        }
        let mut addresses: Vec<tantivy::DocAddress> = found.into_iter().collect();
        addresses.sort_unstable_by_key(|address| (address.segment_ord, address.doc_id));
        let mut report = GrepReport {
            candidates: addresses.len(),
            verified: 0,
            partial: addresses.len() > cap,
        };
        addresses.truncate(cap);

        let fetch_start = Instant::now();
        let data_table_name = format!("data_{index}");
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);
        let read_txn = self.kv.begin_read()?;
        let data_table = match read_txn.open_table(data_table_def) {
            Ok(table) => Some(table),
            Err(redb::TableError::TableDoesNotExist(_)) => None,
            Err(err) => return Err(err.into()),
        };
        let mut doc_dict = None;
        let mut verified: HashMap<tantivy::index::SegmentId, Vec<tantivy::DocId>> = HashMap::new();
        let segments = searcher.segment_readers();
        for (position, address) in addresses.iter().enumerate() {
            if position.is_multiple_of(256)
                && let Some(deadline) = opts.deadline.as_ref()
            {
                deadline.check()?;
            }
            let Some(table) = data_table.as_ref() else {
                break;
            };
            report.verified += 1;
            let doc: tantivy::TantivyDocument = searcher.doc(*address)?;
            let Some(id) = doc.get_first(id_field).and_then(|value| value.as_str()) else {
                continue;
            };
            let Some(row) = table.get(id)? else {
                continue;
            };
            let bytes = self.decode_row(index, row.value(), &mut doc_dict)?;
            let stored: StoredDocOwned = serde_json::from_slice(&bytes)
                .map_err(|e| StoreError::Serialization(e.to_string()))?;
            if stored
                .json_blob
                .as_ref()
                .is_some_and(|body| matches(&regex, body, &spec.field))
            {
                verified
                    .entry(segments[address.segment_ord as usize].segment_id())
                    .or_default()
                    .push(address.doc_id);
            }
        }
        timings.fetch_ms += fetch_start.elapsed().as_millis() as u64;
        timings.fetched_docs += report.verified;
        Ok((VerifiedDocs::new(verified).restrict(query), Some(report)))
    }

    /// The extremes `spec` asks for over the documents `query` matches (ROADMAP K1).
    ///
    /// Parsed exactly as the key phase parses it — the same discarded clauses, and the same rule
    /// that a query with nothing left of it matches nothing — so the extremes are over the
    /// documents the count counted, under the same deadline. An index with no commit yet holds
    /// no document: every field asked for has no value.
    fn measure(
        &self,
        index: &str,
        query: &str,
        spec: &MetricsSpec,
        deadline: Option<&SearchDeadline>,
    ) -> Result<FieldMetrics, StoreError> {
        let Some((reader, fields)) = self.get_reader(index)? else {
            return Ok(FieldMetrics::nothing(spec));
        };
        let searcher = reader.searcher();
        let tantivy_index = searcher.index();
        let collector = crate::metrics::MetricsCollector::new(&tantivy_index.schema(), spec)?
            .with_deadline(deadline);
        let schema = self
            .get_schema_cached(index)?
            .unwrap_or_else(|| Arc::new(IndexSchema::default()));

        let prepared =
            prepare_query_parser(tantivy_index, &fields, &schema, query, &self.config.query)?;
        let (parsed_query, parse_errors, range_notes) = prepared.parse();
        let mut discarded = describe_discarded_all(&parse_errors, &prepared.named, &schema);
        discarded.extend(prepared.notes.iter().cloned());
        discarded.extend(range_notes);
        let emptied =
            !discarded.is_empty() && nothing_survived(parsed_query.as_ref(), &parse_errors);
        let parsed_query: Box<dyn tantivy::query::Query> = if emptied {
            Box::new(tantivy::query::EmptyQuery)
        } else {
            parsed_query
        };
        let parsed_query = with_deadline(parsed_query, deadline);
        let extremes = deadline_or(searcher.search(&parsed_query, &collector), deadline)?;
        Ok(collector.metrics_from(extremes))
    }

    /// The second phase of [`search_documents_with`]: the documents behind a list of
    /// document keys — one redb batch read, deserialize, shadow reconstruction, the
    /// caller's projection and array cap — answered in the order the keys were given.
    ///
    /// Every hit a search returns is built here, whatever the surface or the route, which
    /// is what makes this the one place `array_limit` has to be applied.
    ///
    /// Written for the window a scatter-gather kept: the keys arrive in final order and
    /// the answer preserves it, so assembling the page is a lookup rather than another
    /// sort. An id with no stored document is skipped — it was deleted between the
    /// phases, and a missing row is what the lookup map already tolerated.
    ///
    /// With `match_query`, an array the cap cuts leads with the elements that query matched,
    /// and the hit names their positions — see [`cap_document_arrays_leading`]. The query is
    /// the one the key phase ran, parsed again here once for the batch: on a cluster this runs
    /// on the owning shard, which is handed only the query text.
    #[allow(clippy::too_many_arguments)]
    pub fn fetch_documents(
        &self,
        index: &str,
        ids: &[String],
        fields: Option<&[String]>,
        array_limit: Option<usize>,
        match_query: Option<&str>,
        grep: Option<&crate::grep::GrepSpec>,
        deadline: Option<&SearchDeadline>,
    ) -> Result<FetchOutcome, StoreError> {
        if let Some(deadline) = deadline {
            deadline.check()?;
        }
        // The pattern the key phase verified with, compiled once for the batch's lines.
        let grep = grep
            .map(|spec| crate::grep::compile(spec).map(|regex| (spec, regex)))
            .transpose()?;
        let fetch_start = Instant::now();
        let redb_docs = self.get_batch_by_keys_with(index, ids, deadline)?;
        let fetch_ms = fetch_start.elapsed().as_millis() as u64;

        debug!(
            index = %index,
            requested_ids = ids.len(),
            retrieved_docs = redb_docs.len(),
            "Retrieved documents from redb"
        );

        // Create lookup map for O(1) access
        let doc_map: std::collections::HashMap<String, Vec<u8>> = redb_docs.into_iter().collect();

        let build_start = Instant::now();

        // One schema read for the batch: shadow reconstruction asks it of every document,
        // and the cache already made the per-document call cheap — this makes it free.
        let schema = if let Some(schema) = self.get_schema_cached(index)? {
            schema
        } else {
            self.get_schema(index)?
                .map(Arc::new)
                .unwrap_or_else(|| Arc::new(IndexSchema::default()))
        };

        // Only an array the cap cuts is reordered, so without a cap there is nothing to match.
        let mut matcher = match (array_limit, match_query) {
            (Some(_), Some(query)) => self.element_matcher(index, &schema, query)?,
            _ => None,
        };

        let mut docs = Vec::with_capacity(ids.len());
        for doc_id in ids {
            let Some(doc_bytes) = doc_map.get(doc_id) else {
                trace!(index = %index, doc_id = %doc_id, "Document not found in redb lookup map");
                continue;
            };
            let stored_doc: StoredDocOwned = serde_json::from_slice(doc_bytes)
                .map_err(|e| StoreError::Serialization(e.to_string()))?;

            // OPTIMIZATION: Pass ownership to avoid cloning all fields
            let mut doc = if let Some(json_blob) = stored_doc.json_blob {
                reconstruct_shadow_fields_owned(json_blob, &schema, doc_id)
            } else {
                // Fallback if blob was empty
                serde_json::json!({ "id": doc_id })
            };

            // Read from the whole record, before the projection: a ghost's condition can name a
            // field the caller did not ask for.
            let leading = match (&mut matcher, array_limit) {
                (Some(matcher), Some(max)) => matched_positions(matcher, &doc, fields, max),
                _ => HashMap::new(),
            };
            // From the whole record too: the grep field need not be projected to be grepped.
            let lines = grep
                .as_ref()
                .map(|(spec, regex)| crate::grep::grep_lines(regex, &doc, &spec.field));
            // The projection is the last thing before the answer leaves: shadow
            // reconstruction — and anything else reading the full document — works on
            // the whole record.
            if let Some(field_list) = fields {
                doc = apply_field_projection(doc, field_list);
            }
            // After the projection, so only the arrays the caller will see are walked.
            if let Some(max) = array_limit {
                cap_document_arrays_leading(&mut doc, max, &leading);
            }
            // After the cap, which counts its own lines: `lines_total` says what it cut.
            if let (Some(lines), JsonValue::Object(map)) = (lines, &mut doc) {
                map.insert("_grep".to_string(), lines);
            }
            docs.push((doc_id.clone(), doc));
        }

        Ok(FetchOutcome {
            docs,
            fetch_ms,
            build_ms: build_start.elapsed().as_millis() as u64,
        })
    }

    /// The matcher for `query` on this shard's copy of `index`, or `None` when nothing in it
    /// can name an element — or the index has no reader yet, so no document to match.
    fn element_matcher(
        &self,
        index: &str,
        schema: &IndexSchema,
        query: &str,
    ) -> Result<Option<ElementMatcher>, StoreError> {
        let Some((reader, fields)) = self.get_reader(index)? else {
            return Ok(None);
        };
        let searcher = reader.searcher();
        let tantivy_index = searcher.index();
        let prepared =
            prepare_query_parser(tantivy_index, &fields, schema, query, &self.config.query)?;
        Ok(ElementMatcher::new(
            &prepared,
            tantivy_index,
            schema,
            &fields,
        ))
    }

    /// Get adaptive sample count based on table size.
    /// Larger tables get more samples for better statistical accuracy,
    /// while maintaining O(1) fixed cost (not O(N)).
    pub(crate) fn get_adaptive_sample_count(table_count: u64) -> u64 {
        match table_count {
            0..=200 => table_count,     // Exact for tiny tables
            201..=10_000 => 200,        // 200 samples for small tables
            10_001..=100_000 => 300,    // 300 samples for medium tables
            100_001..=1_000_000 => 400, // 400 samples for large tables
            _ => 500,                   // 500 samples for huge tables (millions+)
        }
    }

    /// Calculate table size using Hybrid Exact/Sampling Estimation algorithm
    ///
    /// Uses adaptive sampling: larger tables get more samples for better accuracy.
    /// - Tiny tables (≤200): Exact calculation by iterating all records
    /// - Small tables (≤10K): 200 samples
    /// - Medium tables (≤100K): 300 samples
    /// - Large tables (≤1M): 400 samples
    /// - Huge tables (>1M): 500 samples
    ///
    /// Returns (raw_size, is_estimated) where raw_size is the calculated/estimated size
    /// and is_estimated indicates whether sampling was used
    pub(crate) fn calculate_table_size_estimated(
        &self,
        table: &redb::ReadOnlyTable<&str, &[u8]>,
    ) -> Result<(u64, bool), StoreError> {
        let count = table.len()?;
        let sample_count = Self::get_adaptive_sample_count(count);

        if count <= sample_count {
            // Exact calculation for small tables
            let mut total_size = 0u64;
            for result in table.iter()? {
                let (key, value): (redb::AccessGuard<&str>, redb::AccessGuard<&[u8]>) = result?;
                total_size += key.value().len() as u64 + value.value().len() as u64;
            }
            Ok((total_size, false))
        } else {
            // Sample-based estimation for large tables
            let mut sample_size = 0u64;
            let mut actual_samples = 0u64;

            for result in table.iter()?.take(sample_count as usize) {
                let (key, value): (redb::AccessGuard<&str>, redb::AccessGuard<&[u8]>) = result?;
                sample_size += key.value().len() as u64 + value.value().len() as u64;
                actual_samples += 1;
            }

            let average_row_size = if actual_samples > 0 {
                sample_size as f64 / actual_samples as f64
            } else {
                0.0
            };

            let estimated_raw_size = (average_row_size * count as f64) as u64;

            tracing::trace!(
                table_count = count,
                sample_count = actual_samples,
                avg_row_size = average_row_size as u64,
                estimated_size = estimated_raw_size,
                "Adaptive sampling used for table size estimation"
            );

            Ok((estimated_raw_size, true))
        }
    }

    /// Gather per-index statistics and timing information for this shard.
    ///
    /// PERFORMANCE: This function now uses batch measurement to avoid N² complexity.
    /// All indexes are measured once in a single pass, reusing a single transaction.
    pub fn gather_index_stats(
        &self,
        include_data_size: bool,
    ) -> Result<ShardStatsSnapshot, StoreError> {
        let mut per_index = HashMap::new();

        let mut index_names: HashSet<String> = HashSet::new();
        let redb_phase_start = Instant::now();
        let read_txn = self.kv.begin_read()?;

        if let Ok(schema_table) = read_txn.open_table(TABLE_SCHEMA) {
            for result in schema_table.iter()? {
                let (index_name, bytes) = result?;
                if schema_records_a_deletion(bytes.value()) {
                    continue;
                }
                index_names.insert(index_name.value().to_string());
            }
        }

        let indices_dir = self.config.shard_path.join("indices");
        if indices_dir.exists() {
            for entry in fs::read_dir(&indices_dir)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    index_names.insert(entry.file_name().to_string_lossy().to_string());
                }
            }
        }

        // Batch measure all indexes once (eliminates N² pattern)
        let all_sizes =
            self.batch_measure_all_indexes(&index_names, &read_txn, include_data_size)?;

        // Build result from batch measurements
        for index_name in &index_names {
            if let Some(sizes) = all_sizes.get(index_name) {
                // Check if Tantivy index directory exists (not just if it has size)
                // This ensures empty indexes (after schema creation) are counted
                let tantivy_index_exists = self
                    .index_dir(index_name)
                    .map(|p| p.join("meta.json").exists())
                    .unwrap_or(false);

                per_index.insert(
                    index_name.clone(),
                    IndexShardStats {
                        document_count: sizes.document_count,
                        redb_bytes: sizes.redb_bytes,
                        tantivy_bytes: sizes.tantivy_bytes,
                        tantivy_index_exists,
                        tantivy_scan_ms: 0,
                        warmup_state: self
                            .warmup_states
                            .get(index_name)
                            .map(|state| *state.value())
                            .unwrap_or(IndexWarmupState::Cold),
                        searchable_fields: self.searchable_fields(index_name),
                        sortable_fields: self.sortable_fields(index_name),
                    },
                );
            }
        }
        let redb_duration = redb_phase_start.elapsed();
        drop(read_txn);

        Ok(ShardStatsSnapshot {
            per_index,
            timings: ShardStatsTimings {
                redb_ms: redb_duration.as_millis(),
                tantivy_ms: 0, // Included in redb calculation now
                total_ms: redb_duration.as_millis(),
            },
        })
    }

    /// Field names the built Tantivy index has a column for.
    ///
    /// Answers "can a query reach this field *now*", which the schema alone cannot: `indexed`
    /// there is a declaration, and a field declared after the index was built has no column until
    /// the data is rebuilt. See [`IndexShardStats::searchable_fields`].
    ///
    /// Free when the index has been touched — the field handles are already cached — and one
    /// `meta.json` read when it has not. Returns empty rather than erroring for an index with no
    /// built directory, since that is a normal state and not a failure to report.
    /// Both paths report the same set: every column except `_seq`, which is WAL bookkeeping and
    /// not something a caller queries. `id` *is* included — `id:value` is answerable, and is in
    /// fact the one lookup served without touching the search index at all — even though
    /// [`SchemaFields::indexed_fields`] omits it, since that map exists to drive document
    /// building where `id` is handled separately.
    pub fn searchable_fields(&self, index: &str) -> HashSet<String> {
        if let Some(fields) = self.fields_cache.get(index) {
            let mut names: HashSet<String> = fields.indexed_fields.keys().cloned().collect();
            names.insert("id".to_string());
            return names;
        }

        self.built_schema(index)
            .map(|schema| {
                schema
                    .fields()
                    .map(|(_, entry)| entry.name().to_string())
                    .filter(|name| name != "_seq")
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Field names the built Tantivy index has a *fast column* for, and can therefore sort
    /// exactly.
    ///
    /// The same distinction [`Self::searchable_fields`] draws, one property along: `fast` in the
    /// schema is a declaration, the column is written at index time from that declaration, and
    /// the two part company for any field declared after the index was built. A caller that
    /// reads the declaration and sorts on it gets an answer — an approximate one for a text
    /// field, an error for a numeric one — so the declaration alone cannot answer "will a sort
    /// on this field be exact".
    ///
    /// Read from the built index rather than from the cached field handles, because
    /// [`SchemaFields`] records which fields exist and not which carry a column. Empty for an
    /// index with no built directory, as above.
    pub fn sortable_fields(&self, index: &str) -> HashSet<String> {
        self.built_schema(index)
            .map(|schema| {
                schema
                    .fields()
                    // A json field's column is one per path; the field itself has no value to
                    // order by.
                    .filter(|(_, entry)| entry.is_fast() && !entry.field_type().is_json())
                    .map(|(_, entry)| entry.name().to_string())
                    .filter(|name| name != "_seq")
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The built index's Tantivy schema, or `None` when nothing is built yet (ROADMAP N17).
    ///
    /// From the cached reader when the index has one, which is free; otherwise one read of
    /// `meta.json`. Never through [`Self::get_reader`], which would open and cache the index and
    /// so churn the open-index cap for a listing, and never through the writer, whose lock a
    /// write may hold. Opening from disk reads `meta.json` only and takes no writer lockfile, so
    /// it is safe beside a live writer.
    pub(crate) fn built_schema(&self, index: &str) -> Option<tantivy::schema::Schema> {
        if let Some(reader) = self.readers.get(index) {
            return Some(reader.value().searcher().schema().clone());
        }
        let index_path = self.index_dir(index).ok()?;
        if !index_path.join("meta.json").exists() {
            return None;
        }
        match open_tantivy_index(&index_path) {
            Ok(opened) => Some(opened.schema()),
            Err(err) => {
                tracing::debug!(index = %index, error = %err, "Could not read the built schema");
                None
            }
        }
    }

    /// The paths each json field that indexes them holds on this shard, with the types of the
    /// values found at each — `amount` → `i64`, `when` → `date`, `lines.sku` → `text` — so a
    /// caller can write `field.path:value` without guessing the keys (P5).
    ///
    /// Read from the term dictionary, where a json term is its path, a terminator, a type byte
    /// and the value: one seek per path and type skips every value, so the cost is the number of
    /// distinct paths, not of terms. The words of the whole value sit at the empty path and are
    /// skipped the same way. At most [`MAX_JSON_PATHS_LISTED`] paths per field; a field with
    /// more says so with `truncated`; the field's top-level keys are listed as `top` either way,
    /// so a listing cut only once shards' listings merge still names the whole of it. Empty for an index with no built directory or no json field
    /// with paths.
    pub fn json_paths(&self, index: &str) -> BTreeMap<String, JsonPaths> {
        self.json_paths_under(index, None)
    }

    /// [`Self::json_paths`] for one json field's paths under one of its paths, when `under` names
    /// a field and a path in it, `("data", "package.sdist")`: that path and every path beneath it,
    /// capped as the whole listing is. A field too wide to list in one read is listed a part at a
    /// time this way. The path is written as a query writes it, a dot inside a key escaped; an
    /// empty path is the whole field.
    pub fn json_paths_under(
        &self,
        index: &str,
        under: Option<(&str, &str)>,
    ) -> BTreeMap<String, JsonPaths> {
        let mut listed = BTreeMap::new();
        let Ok(Some(schema)) = self.get_schema_cached(index) else {
            return listed;
        };
        let fields: Vec<&String> = schema
            .fields
            .iter()
            .filter(|(_, field)| field.indexed && field.indexes_paths())
            .filter(|(name, _)| under.is_none_or(|(field, _)| field == String::as_str(name)))
            .map(|(name, _)| name)
            .collect();
        let prefix = under
            .map(|(_, path)| encode_json_path(path))
            .unwrap_or_default();
        if fields.is_empty() {
            return listed;
        }
        let Ok(index_path) = self.index_dir(index) else {
            return listed;
        };
        if !index_path.join("meta.json").exists() {
            return listed;
        }
        let searcher = match open_tantivy_index(&index_path).and_then(|opened| {
            opened
                .reader()
                .map(|reader| reader.searcher())
                .map_err(StoreError::from)
        }) {
            Ok(searcher) => searcher,
            Err(err) => {
                tracing::debug!(index = %index, error = %err, "Could not read json paths");
                return listed;
            }
        };
        let tantivy_schema = searcher.schema();
        for name in fields {
            let Ok(field) = tantivy_schema.get_field(name) else {
                continue;
            };
            let mut paths = JsonPaths::default();
            for segment in searcher.segment_readers() {
                let Ok(inverted) = segment.inverted_index(field) else {
                    continue;
                };
                if !list_json_paths(inverted.terms(), &prefix, &mut paths) {
                    break;
                }
            }
            // The field's top-level keys, one seek each, so a listing cut short still names the
            // part of it not listed, which can be listed under its own key. Read whether or not
            // this shard's listing was cut: one cut only once shards' listings merge has no shard
            // that saw the cut, and the read reports the keys only when the merged listing is.
            if prefix.is_empty() {
                for segment in searcher.segment_readers() {
                    let Ok(inverted) = segment.inverted_index(field) else {
                        continue;
                    };
                    if !list_json_keys(inverted.terms(), &mut paths) {
                        break;
                    }
                }
            }
            if !paths.paths.is_empty() {
                listed.insert(name.clone(), paths);
            }
        }
        listed
    }

    /// Get list of index names from redb schema table only
    pub fn get_index_names(&self) -> Result<Vec<String>, StoreError> {
        let mut index_names = Vec::new();

        let read_txn = self.kv.begin_read()?;

        // Only check redb schema table - no filesystem access, no Tantivy loading
        match read_txn.open_table(TABLE_SCHEMA) {
            Ok(schema_table) => {
                for result in schema_table.iter()? {
                    let (index_name, bytes) = result?;
                    if schema_records_a_deletion(bytes.value()) {
                        continue;
                    }
                    index_names.push(index_name.value().to_string());
                }
            }
            Err(_) => {
                // Schema table doesn't exist yet - return empty list
            }
        }

        Ok(index_names)
    }

    /// What this store holds for every index, a dropped index's record included.
    pub fn schema_records(&self) -> Result<Vec<SchemaRecord>, StoreError> {
        let read_txn = self.kv.begin_read()?;
        let Ok(schema_table) = read_txn.open_table(TABLE_SCHEMA) else {
            return Ok(Vec::new());
        };
        let mut records = Vec::new();
        for result in schema_table.iter()? {
            let (name, bytes) = result?;
            let schema: IndexSchema = serde_json::from_slice(bytes.value())
                .map_err(|e| StoreError::Serialization(e.to_string()))?;
            records.push(SchemaRecord::of(name.value().to_string(), &schema));
        }
        Ok(records)
    }

    pub(crate) fn measure_tantivy_bytes(&self, index_name: &str) -> Result<u64, StoreError> {
        let index_dir = self.index_dir(index_name)?;
        if !index_dir.exists() {
            return Ok(0);
        }

        let mut total_size = 0u64;
        for entry in WalkDir::new(&index_dir)
            .follow_links(false)
            .into_iter()
            .filter_map(Result::ok)
        {
            if let Ok(metadata) = entry.metadata()
                && metadata.is_file()
                && Self::is_tantivy_data_file(entry.path())
            {
                total_size += metadata.len();
            }
        }

        Ok(total_size)
    }

    /// Measure redb stats using an existing transaction (avoids opening new transaction).
    /// This is more efficient when measuring multiple indexes.
    pub(crate) fn measure_redb_stats_with_txn(
        &self,
        index_name: &str,
        read_txn: &redb::ReadTransaction,
    ) -> Result<(u64, u64), StoreError> {
        let data_table_name = format!("data_{}", index_name);
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);

        let (doc_count, raw_bytes) = match read_txn.open_table(data_table_def) {
            Ok(data_table) => {
                let doc_count = data_table.len().unwrap_or(0);
                let (raw_size, _) = self.calculate_table_size_estimated(&data_table)?;
                (doc_count, raw_size)
            }
            Err(_) => (0, 0),
        };

        Ok((doc_count, raw_bytes))
    }

    /// The document count an index listing reports, without opening the index.
    ///
    /// The listing used [`Self::get_document_count_from_tantivy`], which opens a reader for an
    /// index that is not open and so admits it to the open set: under `max_open_indexes`, one
    /// `GET /_indexes` closed and reopened every index the shard held, evicting the ones in use
    /// for ones nobody had asked for. Now:
    ///
    /// - a cached reader answers, read without stamping the index as used;
    /// - an index open only for writing opens its reader, which admits nothing new, so the count
    ///   still follows its commits;
    /// - a closed index answers from its redb data table. Closing commits it, so that is the
    ///   count it would report open — and on a restart before its WAL tail is replayed it is the
    ///   truer one, since redb already holds those documents.
    pub(crate) fn listed_document_count(
        &self,
        index_name: &str,
        read_txn: &redb::ReadTransaction,
    ) -> Result<u64, StoreError> {
        if let Some(reader) = self.readers.get(index_name) {
            return Ok(reader.value().searcher().num_docs());
        }
        if self.open_indexes.contains_key(index_name) {
            return self.get_document_count_from_tantivy(index_name);
        }
        let data_table_name = format!("data_{}", index_name);
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);
        match read_txn.open_table(data_table_def) {
            Ok(table) => Ok(table.len()?),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(0),
            Err(err) => Err(err.into()),
        }
    }

    /// Get document count from Tantivy index (O(1) operation).
    /// This is faster than querying redb when we don't need size calculation.
    pub(crate) fn get_document_count_from_tantivy(
        &self,
        index_name: &str,
    ) -> Result<u64, StoreError> {
        // get_reader owns the reader cache: it serves the cached reader when there is one and
        // otherwise opens the index and caches it. The previous implementation fell back to
        // get_or_create_index, which only populates the *writer* cache, so the follow-up
        // reader lookup always missed and this reported 0 documents for any index that had
        // not been searched yet.
        match self.get_reader(index_name) {
            Ok(Some((reader, _fields))) => Ok(reader.searcher().num_docs()),
            Ok(None) => Ok(0), // Index has no Tantivy directory yet
            Err(e) => {
                tracing::debug!(index = %index_name, error = %e, "Failed to open reader for document count");
                Ok(0)
            }
        }
    }

    /// Drop both cached size entries (`fast` and `full`) for `index`.
    ///
    /// The tuple key is what makes this exact: the cache's keys used to be the formatted
    /// string `{shard}:{fast|full}:{index}`, and invalidation was a `contains(":{index}")`
    /// match — evicting `"a"` also evicted `"ab"`, `"aa"` and every other index name holding
    /// the substring, silently. Deleting or committing one index costing its neighbours their
    /// cached sizes is invisible to tests because an over-eager cache is still correct, only
    /// slower. Exact keys mean only this index's entries go.
    pub(crate) fn invalidate_size_cache(&self, index: &str) {
        let mut size_cache = self
            .index_size_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        size_cache.remove(&(false, index.to_string()));
        size_cache.remove(&(true, index.to_string()));
    }

    /// Batch measure all indexes in a single pass with shared transaction.
    /// This eliminates the N² complexity of the old approach where get_index_sizes_cached
    /// was called once per index, and each call measured ALL indexes.
    ///
    /// Returns a HashMap of index_name -> IndexSizes for all indexes.
    pub(crate) fn batch_measure_all_indexes(
        &self,
        index_names: &HashSet<String>,
        read_txn: &redb::ReadTransaction,
        include_data_size: bool,
    ) -> Result<HashMap<String, IndexSizes>, StoreError> {
        let mut results = HashMap::new();

        // Check cache first for all indexes
        {
            let cache = self
                .index_size_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for index_name in index_names {
                if let Some(entry) = cache.get(&(include_data_size, index_name.clone()))
                    && entry.timestamp.elapsed() < self.index_cache_expiry
                {
                    results.insert(
                        index_name.clone(),
                        IndexSizes {
                            tantivy_bytes: entry.tantivy_bytes,
                            redb_bytes: entry.redb_bytes,
                            document_count: entry.document_count,
                        },
                    );
                }
            }
        }

        // If all cached, return early
        if results.len() == index_names.len() {
            tracing::debug!(
                shard = %self.config.shard_path.display(),
                cached_count = results.len(),
                "All index sizes retrieved from cache"
            );
            return Ok(results);
        }

        // Measure uncached indexes
        let mut per_index_stats = Vec::new();
        let mut total_raw_redb_size = 0u64;

        for idx_name in index_names {
            if results.contains_key(idx_name) {
                continue; // Skip cached
            }

            let tantivy_bytes = self.measure_tantivy_bytes(idx_name)?;

            let (doc_count, raw_redb_bytes) = if include_data_size {
                // When calculating data size, get count from redb for consistency
                self.measure_redb_stats_with_txn(idx_name, read_txn)?
            } else {
                (self.listed_document_count(idx_name, read_txn)?, 0)
            };

            per_index_stats.push((idx_name.clone(), tantivy_bytes, doc_count, raw_redb_bytes));
            total_raw_redb_size = total_raw_redb_size.saturating_add(raw_redb_bytes);
        }

        tracing::debug!(
            shard = %self.config.shard_path.display(),
            uncached_count = per_index_stats.len(),
            cached_count = results.len(),
            "Measured uncached indexes"
        );

        // Calculate correction factor (only when include_data_size is true)
        let correction_factor = if include_data_size && total_raw_redb_size > 0 {
            let physical_db_size =
                match std::fs::metadata(self.config.shard_path.join("store.redb")) {
                    Ok(metadata) => metadata.len(),
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "Failed to get database file size, using raw estimation"
                        );
                        total_raw_redb_size
                    }
                };
            physical_db_size as f64 / total_raw_redb_size as f64
        } else {
            1.0
        };

        // Cache and build results for uncached indexes
        // OPTIMIZATION: Populate BOTH fast and full cache entries to enable cache sharing
        {
            let mut cache = self
                .index_size_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            for (idx_name, tantivy_bytes, doc_count, raw_redb_bytes) in per_index_stats {
                let corrected_redb_bytes = if include_data_size {
                    (raw_redb_bytes as f64 * correction_factor) as u64
                } else {
                    0
                };

                // Always cache the "fast" entry (tantivy bytes + doc count, no redb size)
                cache.insert(
                    (false, idx_name.clone()),
                    IndexSizeCache {
                        tantivy_bytes,
                        redb_bytes: 0,
                        document_count: doc_count,
                        timestamp: Instant::now(),
                    },
                );

                // When we have redb data, also cache the "full" entry
                if include_data_size {
                    cache.insert(
                        (true, idx_name.clone()),
                        IndexSizeCache {
                            tantivy_bytes,
                            redb_bytes: corrected_redb_bytes,
                            document_count: doc_count,
                            timestamp: Instant::now(),
                        },
                    );
                }

                results.insert(
                    idx_name.clone(),
                    IndexSizes {
                        tantivy_bytes,
                        redb_bytes: corrected_redb_bytes,
                        document_count: doc_count,
                    },
                );
            }
        }

        Ok(results)
    }

    pub(crate) fn is_tantivy_data_file(path: &std::path::Path) -> bool {
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| TANTIVY_DATA_FILE_EXTENSIONS.contains(&ext))
            .unwrap_or(false)
    }

    /// Get field names from actual documents in an index by sampling
    pub fn get_index_field_names(&self, index: &str) -> Result<Vec<String>, StoreError> {
        let data_table_name = format!("data_{}", index);
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);

        let read_txn = self.kv.begin_read()?;
        let mut field_names = std::collections::HashSet::new();

        match read_txn.open_table(data_table_def) {
            Ok(data_table) => {
                const MAX_SAMPLES: usize = 100; // Sample up to 100 documents
                let mut doc_dict = None;

                for (sample_count, result) in data_table.iter()?.enumerate() {
                    if sample_count >= MAX_SAMPLES {
                        break;
                    }

                    let (_, value) = result?;
                    let doc = self.decode_row(index, value.value(), &mut doc_dict)?;

                    // Parse the document JSON to extract field names
                    if let Ok(doc_data) = serde_json::from_slice::<JsonValue>(&doc) {
                        if let Some(json_blob) = doc_data.get("json_blob")
                            && let Some(json_obj) = json_blob.as_object()
                        {
                            for field_name in json_obj.keys() {
                                field_names.insert(field_name.clone());
                            }
                        }

                        // Also check top-level fields in the document
                        if let Some(doc_obj) = doc_data.as_object() {
                            for field_name in doc_obj.keys() {
                                if field_name != "body" && field_name != "json_blob" {
                                    field_names.insert(field_name.clone());
                                }
                            }
                        }
                    }
                }
            }
            Err(_) => {
                // Table doesn't exist, return empty list
            }
        }

        let mut field_names_vec: Vec<String> = field_names.into_iter().collect();

        // Sort fields with "id" first, then alphabetically
        field_names_vec.sort_by(|a, b| {
            match (a.as_str(), b.as_str()) {
                ("id", "id") => std::cmp::Ordering::Equal,
                ("id", _) => std::cmp::Ordering::Less, // "id" comes first
                (_, "id") => std::cmp::Ordering::Greater, // "id" comes first
                (a, b) => a.cmp(b),                    // alphabetical for others
            }
        });

        Ok(field_names_vec)
    }
}

/// Most paths [`HybridStore::json_paths`] lists for one json field. A regular object — a table
/// row, an event — has a few dozen; a field past this is wide or irregular, and a listing of all
/// of it would be the bulk of a schema read.
pub const MAX_JSON_PATHS_LISTED: usize = 200;

/// The paths of one json field and the types of the values at each — see
/// [`HybridStore::json_paths`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JsonPaths {
    /// Each path as a query writes it (`lines.sku`, a dot inside a key escaped), to the types its
    /// values were indexed as: `text`, `i64`, `u64`, `f64`, `boolean`, `date`.
    pub paths: BTreeMap<String, BTreeSet<String>>,
    /// More paths than [`MAX_JSON_PATHS_LISTED`] exist; the listing holds the first in order.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// On a listing of a whole field, its top-level keys as a query writes them, at most
    /// [`MAX_JSON_PATHS_LISTED`]; each can be listed in full on its own. A read reports them only
    /// when the listing is `truncated`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub top: BTreeSet<String>,
}

impl JsonPaths {
    /// Fold another shard's listing in: every path and type of either, capped again.
    pub fn merge(&mut self, other: JsonPaths) {
        self.truncated |= other.truncated;
        for key in other.top {
            if self.top.len() < MAX_JSON_PATHS_LISTED {
                self.top.insert(key);
            }
        }
        for (path, types) in other.paths {
            if !self.paths.contains_key(&path) && self.paths.len() >= MAX_JSON_PATHS_LISTED {
                self.truncated = true;
                continue;
            }
            self.paths.entry(path).or_default().extend(types);
        }
    }
}

// tantivy's json term layout (`tantivy_common::json_path_writer`), part of its index format: the
// path's segments joined by 1, then 0, then the value's type byte and the value.
const JSON_PATH_SEGMENT_SEP: u8 = 1;
const JSON_END_OF_PATH: u8 = 0;

/// A path as a query writes it, `package.sdist` or `k8s\.node`, as the term dictionary keeps it:
/// its segments joined by the separator, an escaped dot kept inside its segment.
fn encode_json_path(path: &str) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(path.len());
    let mut chars = path.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&'.') => {
                chars.next();
                encoded.push(b'.');
            }
            '.' => encoded.push(JSON_PATH_SEGMENT_SEP),
            ch => {
                let mut buffer = [0u8; 4];
                encoded.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
    encoded
}

/// A term-dictionary path as a query writes it: segments joined by dots, a dot inside one escaped.
fn written_json_path(path: &[u8]) -> String {
    path.split(|byte| *byte == JSON_PATH_SEGMENT_SEP)
        .map(|segment| String::from_utf8_lossy(segment).replace('.', "\\."))
        .collect::<Vec<_>>()
        .join(".")
}

/// Walk one segment's json terms path by path into `paths`, from `prefix` — an encoded path, or
/// empty for the whole field — to the last path beneath it. `false` once the cap is reached, so
/// the caller stops reading further segments.
fn list_json_paths(
    terms: &tantivy::termdict::TermDictionary,
    prefix: &[u8],
    paths: &mut JsonPaths,
) -> bool {
    let mut from: Vec<u8> = prefix.to_vec();
    loop {
        let Ok(mut stream) = terms.range().ge(&from).into_stream() else {
            return true;
        };
        if !stream.advance() {
            return true;
        }
        let key = stream.key();
        // Past the prefix: the path itself ends in 0 and a path beneath it continues with the
        // separator, and both sort before any other key the prefix starts.
        if !prefix.is_empty()
            && !(key.starts_with(prefix)
                && matches!(
                    key.get(prefix.len()),
                    Some(&JSON_END_OF_PATH | &JSON_PATH_SEGMENT_SEP)
                ))
        {
            return true;
        }
        let Some(end) = key.iter().position(|byte| *byte == JSON_END_OF_PATH) else {
            return true;
        };
        let Some(&code) = key.get(end + 1) else {
            return true;
        };
        let path = &key[..end];
        if !path.is_empty() {
            let written = written_json_path(path);
            if !paths.paths.contains_key(&written) && paths.paths.len() >= MAX_JSON_PATHS_LISTED {
                paths.truncated = true;
                return false;
            }
            let kind = match code {
                b's' => "text",
                b'i' => "i64",
                b'u' => "u64",
                b'f' => "f64",
                b'o' => "boolean",
                b'd' => "date",
                b'b' => "bytes",
                b'p' => "ip",
                _ => "other",
            };
            paths
                .paths
                .entry(written)
                .or_default()
                .insert(kind.to_string());
        }
        // Past every value of this path and type: the same path, the next type byte.
        if code == u8::MAX {
            return true;
        }
        from.clear();
        from.extend_from_slice(&key[..=end]);
        from.push(code + 1);
    }
}

/// Walk one segment's json terms top-level key by top-level key into `paths.top`, one seek each:
/// past every path under a key is the first one under the next. `false` once the cap is reached.
fn list_json_keys(terms: &tantivy::termdict::TermDictionary, paths: &mut JsonPaths) -> bool {
    let mut from: Vec<u8> = Vec::new();
    loop {
        let Ok(mut stream) = terms.range().ge(&from).into_stream() else {
            return true;
        };
        if !stream.advance() {
            return true;
        }
        let key = stream.key();
        let Some(end) = key
            .iter()
            .position(|byte| matches!(*byte, JSON_END_OF_PATH | JSON_PATH_SEGMENT_SEP))
        else {
            return true;
        };
        // The words of the whole value sit at the empty path, which is no key.
        if end > 0 {
            let written = written_json_path(&key[..end]);
            if !paths.top.contains(&written) && paths.top.len() >= MAX_JSON_PATHS_LISTED {
                return false;
            }
            paths.top.insert(written);
        }
        // The key's own values end in 0 and its paths continue with 1: 2 is past both.
        from.clear();
        from.extend_from_slice(&key[..end]);
        from.push(JSON_PATH_SEGMENT_SEP + 1);
    }
}
