//! # Multi-Tenant Hybrid Storage Engine - CameoDB
//!
//! This crate provides a production-grade multi-tenant hybrid storage engine that combines:
//! - **redb**: ACID key-value storage, one file per index, for durability and consistency
//! - **tantivy**: per-index full-text search indexing for query capabilities
//!
//! ## Multi-Tenant Architecture
//!
//! ```text
//! <shard>/
//! ├── _registry.redb        live index names and drop markers
//! ├── index1/
//! │   ├── store.redb        data_index1, wal_index1, and index1's rows of the
//! │   │                     schema, _recovery_meta and _doc_dict tables
//! │   ├── meta.json         Tantivy
//! │   └── *.idx, *.store, …
//! └── index2/
//!     ├── store.redb
//!     └── …
//! ```
//!
//! An index's `store.redb` opens when the index does and closes when it is evicted; a drop is
//! a marker in the registry, then its directory deleted. A shard in the layout before this one
//! (one `store.redb` for every index, Tantivy under `indices/`) is upgraded in place when it
//! opens; see [`upgrade_shard`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use tantivy::doc;
use tantivy::query::QueryParserError;
use thiserror::Error;

mod analysis;
mod cache_pool;
mod clause_limit;
mod damage;
mod deadline;
mod delete_query;
mod directory;
pub mod doc_codec;
mod ghost_fn;
pub mod grep;
mod index_state;
mod json_range;
mod json_sort;
mod layout;
mod leading_wildcard;
mod lexer;
mod matched;
mod merge;
mod metrics;
mod nesting;
mod projection;
mod query;
mod query_build;
mod registry;
mod schema;
mod search;
mod store;
mod term_regex;
mod text_column;

#[cfg(test)]
mod held_file_tests;
#[cfg(test)]
mod tests;

// The crate's public API, named. Before these lists, `lib.rs` re-exported `query`, `schema` and
// `store` whole, so any `pub` added in those modules widened the crate's API with no review step
// (O4). Now widening it is an edit here: an item a caller outside the crate needs goes in the
// list, on purpose, and everything else stays the crate's own business.
pub use analysis::TOKENIZERS;
pub use damage::quiet_catch_unwind;
pub use deadline::{DeadlineQuery, SearchDeadline};
pub use delete_query::{DeleteCount, DeleteMatches};
pub use ghost_fn::GhostFn;
pub use layout::{
    index_directories, index_directory, index_name_problem, is_system_index, upgrade_shard,
};
pub use merge::MergeStarted;
pub use metrics::{
    DEFAULT_VALUES_TOP, FieldMetrics, MAX_VALUES_TOP, MetricValue, MetricsSpec, SOURCE_VALUES,
    ValueCount, ValueCounts, finish_metrics_json, merge_metrics_json,
};
pub use projection::{
    MATCHED_ELEMENTS_FIELD, MATCHED_POSITIONS_WITHOUT_ELEMENTS, TRUNCATED_ARRAYS_FIELD,
    TRUNCATED_STRINGS_FIELD, apply_field_projection, cap_document_arrays,
    cap_document_arrays_leading, cap_document_strings,
};
pub use query::{FieldReference, field_references};
pub use schema::{
    DEFAULT_MAX_FIELD_DESCRIPTION_CHARS, DEFAULT_MAX_INDEX_DESCRIPTION_CHARS, DescriptionLimits,
    DropsCounted, FieldDef, Ghost, GhostCondition, IndexSchema, SchemaChange, SchemaFieldUpdate,
    SchemaFields, SchemaRecord, SchemaState, SchemaVersion, TantivyFieldType, UnknownFieldType,
    WalOp, byte_value_error, count_drops, date_out_of_range, date_sort_secs, document_key_field,
    facet_path_error, is_date_value, parse_date_to_timestamp_secs, select_default_fields,
};
pub use search::{JsonPaths, MAX_JSON_PATHS_LISTED, SearchOptions};
pub use store::{CommitDue, HybridStore};
// `SchemaFields` is in the list because `HybridStore::get_or_create_index` returns it, not because
// a caller reads it: its fields are crate-private, so outside the crate it is a handle to hold and
// drop. The node calls `open_index`; the wide method is public for the integration tests.
// Narrowing the type makes that signature a `private_interfaces` warning, which the `-D warnings`
// clippy gate turns into a failure — so this line is held in place.

// Inside the crate every module reaches its siblings through `crate::*`, so these stay globs —
// scoped to the crate and no wider, which is what makes the lists above the whole public surface.
pub(crate) use analysis::*;
pub(crate) use layout::resolve_index_dir;
pub(crate) use query::*;
pub(crate) use registry::Registry;
pub(crate) use schema::*;
pub(crate) use search::*;
pub(crate) use store::*;

/// Sort specification for search results
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SortSpec {
    /// Field name to sort by
    pub field: String,
    /// Sort order (default: Asc)
    #[serde(default)]
    pub order: SortOrder,
}

/// Sort order direction
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

/// Configuration for the multi-tenant hybrid storage engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageConfig {
    /// The root folder for this shard's data files.
    pub shard_path: PathBuf,

    /// Largest number of indexes this **node** may hold open at once; `0` means no cap.
    ///
    /// Divided by the shard count in `HybridStore::new`, the same way
    /// `total_memory_limit_bytes` is, because the number that matters to an operator is the
    /// node's and the number that matters to a shard is its share.
    ///
    /// A count rather than a byte budget, and that is the whole point. An open index costs an
    /// indexing arena *and* `indexer_num_threads + merge_num_threads` OS threads — three, at
    /// the defaults. A cap expressed in megabytes would bound the first and leave the second
    /// growing with however many index names the workload touches, which on a node whose
    /// tenants choose their own names is not a number this process gets to pick. Capping the
    /// count bounds both.
    pub max_open_indexes: usize,

    // Memory Budget Configuration
    /// Default memory budget for each tantivy IndexWriter in bytes.
    pub indexer_memory_budget: usize,
    /// Minimum memory budget for IndexWriter in MB.
    pub indexer_memory_min_mb: usize,
    /// Maximum memory budget for IndexWriter in MB.
    pub indexer_memory_max_mb: usize,

    /// Total memory limit available to this node (across all shards) in bytes.
    /// Used to derive per-shard cache sizing without probing the host OS each time.
    pub total_memory_limit_bytes: u64,
    /// Percentage of the total memory limit considered safe for cache allocations (0-100).
    pub memory_pressure_threshold_percent: u8,

    // Thread Configuration
    /// Number of indexing worker threads per tantivy IndexWriter.
    /// Each worker creates one segment per commit. Default: 1 (optimal for
    /// CameoDB's single-writer-thread-per-shard architecture).
    pub indexer_num_threads: usize,
    /// Number of background merge (compaction) threads per tantivy IndexWriter.
    /// Controls how many segment merges run concurrently. Tantivy default is 4,
    /// but on memory-constrained nodes with many indices this causes mmap storms.
    /// Default: 1. Scale up on nodes with ample RAM and high write throughput.
    pub merge_num_threads: usize,
    /// The deleted share above which a segment is rewritten on its own, returning the disk its
    /// deleted documents hold; `0` leaves merging to Tantivy's default policy alone.
    ///
    /// The default policy merges segments of similar size once there are enough of them, and
    /// never a segment past ten million live documents, so after a large delete the space can
    /// stay indefinitely. Above `0`, every segment whose deleted documents exceed this share of
    /// it is also proposed for a merge of its own — one segment at a time, so the cost of each
    /// is that segment's size, never the level around it. Values from `0` up to, not including,
    /// `1`; the policy is `ReclaimDeletesMergePolicy` in `merge.rs`.
    #[serde(default)]
    pub reclaim_deleted_ratio: f32,

    // Other Configuration
    /// Default batch size for smart commit calculations.
    pub default_batch_size: usize,
    /// Whether to call fsync() on every redb commit.
    pub wal_sync: bool,
    /// Whether every redb commit records its allocator state, so reopening after an unclean
    /// stop loads it instead of repairing the file.
    ///
    /// Without it, redb opened after a crash walks the whole database — verifying checksums
    /// and rebuilding the allocator from every reachable page — so the restart costs time in
    /// proportion to the data the shard holds, not to the writes that were in flight. With it,
    /// each commit is two-phase and writes the allocator state alongside the data: a second
    /// flush per durable commit, which lowers the ceiling of a flush-bound single-write
    /// workload, in exchange for a reopen that takes milliseconds at any size. A clean close
    /// records the state either way; this only decides what a crash costs.
    #[serde(default = "default_quick_repair")]
    pub quick_repair: bool,
    /// What a document row is compressed with when this store writes one: `lz4`, the default,
    /// or `zstd`.
    ///
    /// It decides writes only. A row records how it was compressed, so rows of either kind are
    /// read whatever this is, and changing it re-encodes nothing; see [`doc_codec`].
    #[serde(default)]
    pub document_compression: doc_codec::DocCompression,
    /// How long, in milliseconds, an index's oldest uncommitted write may wait for the commit
    /// that makes it searchable, while writes keep arriving; `0` commits by count alone.
    ///
    /// A commit is what makes a write visible to search, and it is the expensive half of a
    /// write: Tantivy waits for its indexer to flush a segment and syncs every file of it. By
    /// count alone — the threshold derived from `default_batch_size` — a bulk load crosses the
    /// threshold on nearly every drain and pays that on every one, while a steady trickle that
    /// never reaches it is not searchable until it does. Measured by time, the first costs one
    /// commit per interval however fast documents arrive, and the second is bounded too.
    ///
    /// With an interval the count still applies, a hundred times higher, as a backstop bounding
    /// the WAL tail a restart replays. The idle commit after the last write is the node's, not
    /// this crate's: see `supervisor_timeout_secs`. `0` here is the count-only policy the
    /// library's own tests are written against; the node sets `[search] commit_interval_ms`.
    #[serde(default)]
    pub commit_interval_ms: u64,

    /// How much one query may ask of the index: the node's query-cost policy, grouped so a new
    /// bound is one field here rather than one more line in every place a config is built.
    #[serde(default)]
    pub query: QueryPolicy,
}

/// The clauses a node takes in one query unless it is told otherwise. Lucene's own limit.
pub const DEFAULT_MAX_QUERY_CLAUSES: usize = 1024;

/// What a query may cost, decided by the node and applied where the query is rewritten.
///
/// The library default imposes nothing — every bound `0`, every expansion off — because policy is
/// the node's to set; `[security.limits]` supplies the defaults a deployment actually runs with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueryPolicy {
    /// Shortest prefix a `field:pre*` clause is expanded for, in characters; `0` expands any.
    ///
    /// A prefix is rewritten into a range over the term dictionary, and the range's cost is the
    /// number of distinct terms it covers, with no ceiling: one character on a field of hashes
    /// covers a sixteenth of every term the field holds. A shorter prefix is not expanded — it
    /// matches the term as written, with a note saying so.
    pub min_prefix_length: usize,

    /// Whether a prefix naming no field — a bare `pre*` — is expanded across the default fields.
    ///
    /// Off, tantivy drops the `*` and matches `pre` as a term, and the caller is told. On, it
    /// becomes one prefix range per text default field, OR'd — the same fields an unqualified term
    /// searches, so its cost is a prefix's cost times their number.
    pub expand_unqualified_prefix: bool,

    /// Most fields an unqualified term searches; `0` searches every one.
    ///
    /// Every indexed text, string and JSON field is a default field, and an unqualified term is
    /// one clause per default field — so its cost grows with the schema's width, which the
    /// tenant chooses. Measured (ROADMAP M8), worse than linearly: when the fields share a
    /// vocabulary, doubling them multiplies the cost by about four. Past the cap the first
    /// `max_default_fields` are searched, by name, or by the index's declared `default_fields`
    /// order; see [`select_default_fields`].
    pub max_default_fields: usize,

    /// Most clauses a query may hold (`[search] max_query_clauses`); `0` is no limit. A query past it
    /// is refused before it is parsed.
    ///
    /// Each word a query looks for takes some 2 KB in each field and segment while it runs, so a
    /// query as long as a request may be took gigabytes. A word, a phrase, a range and a regex are a
    /// clause each, and several where they take more than 256 KB; so is a set, except where it is
    /// built as a clause for each element.
    pub max_query_clauses: usize,

    /// Most candidates a grep verifies on one shard (ROADMAP Y6, `[search]
    /// grep_max_candidates`). Each is a stored row read and the pattern run on its text; past
    /// the cap the search answers from the ones verified and says the result is partial. `0`
    /// verifies every candidate.
    pub grep_max_candidates: usize,
}

/// The results of a search, and the clauses that did not survive parsing.
///
/// Tantivy parses leniently: a clause it cannot interpret is dropped and the rest of the query
/// executes. In a conjunction that widens the result set; in a negation it disables the
/// exclusion. Neither is visible in the hits, so a caller that needs the query to have meant
/// what it said checks [`discarded`](Self::discarded) before trusting the rows.
#[derive(Debug, Clone, Default)]
pub struct SearchOutcome {
    /// Matching documents, ordered by relevance or by the requested sort field.
    pub hits: Vec<(f32, JsonValue)>,
    /// Total matches, which exceeds `hits.len()` when a limit applied.
    pub total_hits: usize,
    /// One entry per dropped clause, phrased for the caller. Empty on a clean parse.
    pub discarded: Vec<String>,
    /// The sorted field, when the order returned is an approximation of the one asked for.
    ///
    /// Set only for a text or string sort on a field with no fast column: those candidates are
    /// taken by relevance and alphabetised afterwards, so the answer is the alphabetical order
    /// of the top-scoring `limit * 2` rather than of everything that matched. Separate from
    /// [`Self::discarded`] because the two mean different things and a caller acts on them
    /// differently — a discarded clause means the query that ran is not the one written, while
    /// this means the query ran as written and the *order* is a sample.
    ///
    /// `None` whenever the order is exact, which is every other sort and every unsorted search.
    pub approximate_sort: Option<String>,
    /// The default fields a term with no field in front of it searched, when the node's
    /// `max_default_fields` cut them short.
    ///
    /// Set only when both hold: the cap narrowed this index's default fields, and the query
    /// actually had an unqualified clause — a query naming every field it searches reached them
    /// all, and saying otherwise would be noise. Separate from [`Self::discarded`] for the
    /// reason [`Self::approximate_sort`] is: nothing was dropped, the query ran as the node's
    /// policy defines it, and a caller that reads a discarded clause as "this is not the query I
    /// wrote" — as the MCP tools do, refusing the search — would be wrong to here.
    pub narrowed_default_fields: Option<NarrowedDefaultFields>,
    /// Every clause was discarded, so the query that ran was empty and matched nothing.
    ///
    /// Distinct from a `discarded` list that still left something to run: those hits answer a
    /// different question, while these are not an answer at all. The zero reported alongside
    /// this says nothing about the data — read as "no document matches", it is a claim about a
    /// query that never ran.
    pub emptied: bool,
    /// What a grep did — see [`KeyOutcome::grep`].
    pub grep: Option<grep::GrepReport>,
    /// Where the search spent its wall time, per stage. See [`SearchTimings`].
    pub timings: SearchTimings,
}

/// Where one `search_documents` call spent its time, in milliseconds per stage.
///
/// A search is five stages, and they answer different questions: `walk` is the tantivy
/// segment walk (bounded by `limit` only in the hits it keeps, not in the matches it
/// touches), `resolve` is turning doc addresses into document keys, `fetch` is the redb
/// batch read, `build` is deserialization plus shadow reconstruction plus the post-fetch
/// sort and projection, and `parse` is what the query cost before any of it ran.
/// `fetched_docs` is the row count `fetch` returned — the payload size the later stages
/// scale with.
///
/// Stages a path never ran stay `0`: a count-only search has no resolve, fetch or build,
/// and an exact-id lookup has no parse or walk because it never reaches the query engine — its
/// look at the key counts as `fetch`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchTimings {
    /// `prepare_query_parser` and `read`: normalization, rewriting, tree building.
    pub parse_ms: u64,
    /// The `searcher.search` call — the segment walk itself.
    pub walk_ms: u64,
    /// Turning collected doc addresses into document ids (fast-column reads plus the
    /// stored-document fallback loop).
    pub resolve_ms: u64,
    /// The redb `get_batch_by_keys_with` call.
    pub fetch_ms: u64,
    /// Deserialize + shadow reconstruction + post-fetch sort + projection.
    pub build_ms: u64,
    /// Documents the fetch stage returned.
    pub fetched_docs: usize,
}

/// The normalized value a sorted hit ordered on, carried beside the hit rather than
/// inside it.
///
/// Carrying it is what makes a two-phase search work: phase one returns keys only, so
/// the merge above has no document to read the sort field back off — and a projection
/// may have trimmed that field anyway. The variants mirror the collector's ordering
/// types exactly, and [`SortKey::to_json`] spells one as the same JSON a `_sort_key`
/// stamped from the full document carries, so a cross-node merge comparing the two
/// sees equal values either way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SortKey {
    U64(u64),
    I64(i64),
    F64(f64),
    /// Epoch seconds, as the date fast column holds them.
    Date(i64),
    Str(String),
    /// An ip address as 32 lowercase hex digits of its IPv6 value, IPv4 mapped. Text rather than
    /// a `u128`, which a JSON number cannot carry exactly; fixed-width, so it orders as text in
    /// the order the addresses do, and both merges compare it as they compare a string.
    Ip(String),
    /// A date at a path inside a json field, as epoch seconds. Not [`SortKey::Date`], because a
    /// path may hold numbers as well and a sort there places every date after every number; the
    /// JSON form, `{"date": seconds}`, is what lets a merge tell the two apart.
    JsonDate(i64),
    /// A boolean at a path inside a json field: `false` before `true`, after every other kind.
    Bool(bool),
}

impl SortKey {
    /// The key as JSON: numbers as numbers, a date as its epoch second, a string as a
    /// string — the shapes `compare_hits_by_field` already knows how to order.
    pub fn to_json(&self) -> JsonValue {
        match self {
            SortKey::U64(value) => JsonValue::Number((*value).into()),
            SortKey::I64(value) | SortKey::Date(value) => JsonValue::Number((*value).into()),
            SortKey::F64(value) => serde_json::Number::from_f64(*value)
                .map(JsonValue::Number)
                .unwrap_or(JsonValue::Null),
            SortKey::Str(value) | SortKey::Ip(value) => JsonValue::String(value.clone()),
            SortKey::JsonDate(value) => serde_json::json!({ "date": value }),
            SortKey::Bool(value) => JsonValue::Bool(*value),
        }
    }
}

/// One match in the key phase of a search: everything a merge needs to order the hit
/// and address its document, and nothing else — the body is fetched only if the hit
/// survives the merge's window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyHit {
    /// Relevance score; `1.0` on a field sort, whose order the sort key carries.
    pub score: f32,
    /// The document key — the redb key the fetch phase looks the body up under.
    pub id: String,
    /// The normalized sort value, when the search was ordered; `None` on a score sort
    /// or a hit with no value in the sort field.
    pub sort_key: Option<SortKey>,
}

/// What `search_keys` answers: the parse, walk and resolve of a search, as keys.
///
/// The refusal-shaped fields match [`SearchOutcome`]'s because they are all decided
/// before a document body is read — the parser drops clauses, the approximate sort is
/// a property of the ordering, and an emptied query matched nothing — so the key
/// phase reports them exactly as a full search would.
#[derive(Debug, Clone, Default)]
pub struct KeyOutcome {
    /// The page of keys, in the same order a full search's hits would be.
    pub hits: Vec<KeyHit>,
    /// Matches the query produced, counted over every segment — not `hits.len()`.
    pub total_hits: usize,
    /// Clauses the query parser dropped; see [`SearchOutcome::discarded`].
    pub discarded: Vec<String>,
    /// The field whose order is approximate; see [`SearchOutcome::approximate_sort`].
    pub approximate_sort: Option<String>,
    /// The default fields an unqualified term searched; see
    /// [`SearchOutcome::narrowed_default_fields`].
    pub narrowed_default_fields: Option<NarrowedDefaultFields>,
    /// Every clause was discarded; see [`SearchOutcome::emptied`].
    pub emptied: bool,
    /// Where the key phase spent its time. Fetch and build stay zero unless the
    /// approximate sort path fetched candidate documents to order them.
    pub timings: SearchTimings,
    /// The extremes asked for with [`SearchOptions::metrics`], over the same matching documents;
    /// `None` when none were asked for.
    pub metrics: Option<FieldMetrics>,
    /// What the grep asked with [`SearchOptions::grep`] did; `None` when none was asked.
    pub grep: Option<grep::GrepReport>,
    /// The shard has no built index of this name, so the query was not looked at: no hits, and no
    /// word on whether it could run.
    pub holds_nothing: bool,
}

/// What `fetch_documents` answers: the documents behind a list of document keys, in
/// the order the keys were given.
#[derive(Debug, Clone, Default)]
pub struct FetchOutcome {
    /// `(id, doc)` in input order. An id with no stored document is absent — it was
    /// deleted between the key phase and the fetch, which the caller tolerates.
    pub docs: Vec<(String, JsonValue)>,
    /// The redb batch read.
    pub fetch_ms: u64,
    /// Deserialization, shadow reconstruction and projection.
    pub build_ms: u64,
}

/// Which default fields an unqualified term searched, out of how many it could have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NarrowedDefaultFields {
    /// The fields searched, in the order they were chosen: the index's declared `default_fields`
    /// order, or by name.
    pub searched: Vec<String>,
    /// How many default fields the index has — or, with a declared list, how many it lists —
    /// before the cap.
    pub available: usize,
    /// Whether the fields came from the index's declared `default_fields` rather than by name.
    pub declared: bool,
}

/// What parsing a query against an index found, without running it.
///
/// The two lists are separate because they fail differently. A syntax error means the query is
/// malformed and the parser recovered by dropping something; a discarded clause parsed fine and
/// simply cannot match. An agent can fix the first from the message alone, while the second
/// usually means looking at the schema.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueryValidation {
    /// The query as the engine parses it, after date, facet and prefix normalization.
    ///
    /// Worth returning even when nothing is wrong: a query is rewritten before it runs, and the
    /// rewrite is where a surprising result usually comes from.
    pub normalized_query: String,
    /// Malformed syntax, in the parser's own words, including the position it reached.
    ///
    /// This is the case a structural check cannot reach — a query whose quotes and parentheses
    /// balance and which still does not parse.
    pub syntax_errors: Vec<String>,
    /// Clauses that parse but cannot match: unknown fields, fields that are not indexed,
    /// constructs the parser does not support. The same notes a search reports as discarded.
    pub discarded: Vec<String>,
}

impl QueryValidation {
    /// Whether the query runs, and every clause in it can match something.
    pub fn is_valid(&self) -> bool {
        self.syntax_errors.is_empty() && self.discarded.is_empty()
    }
}

fn default_quick_repair() -> bool {
    true
}

impl Default for StorageConfig {
    fn default() -> Self {
        const DEFAULT_TOTAL_MEMORY_LIMIT_MB: u64 = 1024;
        const DEFAULT_MEMORY_PRESSURE_THRESHOLD_PERCENT: u8 = 80;
        Self {
            shard_path: PathBuf::from("/var/tmp/cameodb"),
            max_open_indexes: 0,

            // Memory Budget Configuration
            indexer_memory_budget: 64 * 1024 * 1024,
            indexer_memory_min_mb: 32,
            indexer_memory_max_mb: 512,
            total_memory_limit_bytes: DEFAULT_TOTAL_MEMORY_LIMIT_MB * 1024 * 1024,
            memory_pressure_threshold_percent: DEFAULT_MEMORY_PRESSURE_THRESHOLD_PERCENT,

            // Thread Configuration
            indexer_num_threads: 1,
            merge_num_threads: 2,
            reclaim_deleted_ratio: 0.0,

            // Other Configuration
            default_batch_size: 1000,
            wal_sync: true,
            quick_repair: default_quick_repair(),
            document_compression: doc_codec::DocCompression::default(),
            commit_interval_ms: 0,
            query: QueryPolicy::default(),
        }
    }
}

impl StorageConfig {
    /// Calculate optimal memory budget based on index size with consistent linear scaling.
    ///
    /// Scaling algorithm:
    /// - 0-100MB index    → 32MB (min)
    /// - 101-500MB index  → 64MB (default)
    /// - 501-2000MB index → 128MB (4x min)
    /// - 2001-8000MB index → 256MB (8x min)
    /// - >8000MB index    → 512MB (max)
    ///
    /// Field-count awareness: Schemas with many indexed fields require more memory
    /// for segment building (each field has its own postings writer and fast-field writer).
    /// If field_count is provided, scales budget by 1.25x for >50 fields, 1.5x for >100 fields.
    pub fn get_optimal_memory_budget(
        &self,
        index_path: &Path,
        field_count: Option<usize>,
    ) -> usize {
        let min_budget_bytes = self.indexer_memory_min_mb * 1024 * 1024;
        let max_budget_bytes = self.indexer_memory_max_mb * 1024 * 1024;
        let default_budget_bytes = self.indexer_memory_budget;

        // Check index size and adjust budget dynamically within configurable range
        let size_based_budget = if let Some(index_bytes) = index_size_bytes(index_path) {
            let size_mb = index_bytes / (1024 * 1024);
            let optimal_budget = match size_mb {
                0..=100 => min_budget_bytes,         // 32MB - very small
                101..=500 => default_budget_bytes,   // 64MB - small
                501..=2000 => min_budget_bytes * 4,  // 128MB - medium
                2001..=8000 => min_budget_bytes * 8, // 256MB - large
                _ => max_budget_bytes,               // 512MB - very large
            };

            // Ensure result is within configured bounds
            optimal_budget.max(min_budget_bytes).min(max_budget_bytes)
        } else {
            // New index, use minimum budget (starting point will scale as data is written)
            min_budget_bytes
        };

        // Apply field-count scaling if provided
        if let Some(fc) = field_count {
            let field_multiplier = if fc > 100 {
                1.5
            } else if fc > 50 {
                1.25
            } else {
                1.0
            };
            let field_adjusted = (size_based_budget as f64 * field_multiplier) as usize;
            field_adjusted.min(max_budget_bytes)
        } else {
            size_based_budget
        }
    }
}

/// Per-index statistics gathered from a single shard.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndexShardStats {
    pub document_count: u64,
    pub redb_bytes: u64,
    pub tantivy_bytes: u64,
    pub tantivy_index_exists: bool,
    /// Where this index sits in the startup warmup lifecycle. `Cold` means the first query
    /// will pay the open-and-fault cost; `Warm` means it is served from warm buffers.
    pub warmup_state: IndexWarmupState,
    /// Field names the built Tantivy index actually has a column for, on this shard.
    ///
    /// Distinct from the schema's `indexed` flag, which is a *declaration*. A field declared
    /// after the index was built has no column until the index data is rebuilt from the schema,
    /// so it is `indexed` and yet matches nothing — the state `PATCH /_schema` reports as
    /// `pending_reindex`. Nothing above the engine can tell the two apart, which is why this is
    /// gathered here rather than inferred by a caller.
    ///
    /// Empty when the index has not been built on this shard.
    pub searchable_fields: HashSet<String>,
    /// Field names the built Tantivy index has a *fast column* for, on this shard.
    ///
    /// The same distinction as `searchable_fields`, applied to sorting: `fast` in the schema is a
    /// declaration, and the column it asks for is written at index time. See
    /// [`HybridStore::sortable_fields`].
    pub sortable_fields: HashSet<String>,
}

/// Timing metadata for shard-level statistics gathering.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShardStatsTimings {
    pub redb_ms: u128,
    pub total_ms: u128,
}

/// Snapshot of all index stats within a shard along with timing info.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShardStatsSnapshot {
    pub per_index: HashMap<String, IndexShardStats>,
    pub timings: ShardStatsTimings,
}

/// Comprehensive error types for storage engine operations.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("redb error: {0}")]
    Redb(#[from] redb::Error),

    #[error("redb database error: {0}")]
    Database(#[from] redb::DatabaseError),

    #[error("redb transaction error: {0}")]
    Transaction(#[from] redb::TransactionError),

    #[error("redb table error: {0}")]
    Table(#[from] redb::TableError),

    #[error("redb storage error: {0}")]
    Storage(#[from] redb::StorageError),

    #[error("redb commit error: {0}")]
    Commit(#[from] redb::CommitError),

    #[error("redb durability error: {0}")]
    Durability(#[from] redb::SetDurabilityError),

    #[error("tantivy error: {0}")]
    Tantivy(#[from] tantivy::TantivyError),

    /// An index whose contents contradict the engine's own bookkeeping — e.g. a document the
    /// `_seq` fast field orders but whose stored fields cannot read the value. Not the
    /// caller's fault and not fixable by retrying: a checkpoint reconstructed from nothing
    /// seeds a replay window from a number nobody can trust, so the read that finds this
    /// fails rather than inventing one.
    #[error("corrupt index state: {0}")]
    CorruptIndex(String),

    /// The index's file on this shard is damaged. Nothing is written to it from then on, and a
    /// read fails where it needs what is damaged; retrying changes nothing until the file is
    /// restored or the index deleted. The reason and the path are in the log, not here: this
    /// text reaches the caller.
    #[error(
        "index '{0}' is damaged on one of this node's shards: it takes no writes there, and reads \
         are partial; an administrator has to restore its files from a backup, or delete the \
         index with its schema (delete_schema=true) and load it again"
    )]
    DamagedIndex(String),

    #[error("serialization error: {0}")]
    Serialization(String),

    #[error("field not found: {0}")]
    FieldNotFound(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("query parser error: {0}")]
    QueryParser(#[from] QueryParserError),

    #[error("index '{0}' does not exist")]
    IndexNotFound(String),

    /// A schema at or below the version its index's drop is recorded at. A write or a schema change
    /// read it before the drop and arrived after it; stored, it would bring the index back.
    /// Nothing was applied, and a retry finds the index gone, or made again.
    #[error(
        "index '{index}' was dropped while this request was on its way: it carries the schema at \
         version {version}, and the drop is recorded at {dropped_at}; retry the request"
    )]
    IndexDropped {
        index: String,
        version: u64,
        dropped_at: u64,
    },

    /// A write whose index writer panicked and was reset. The document was not applied and the
    /// writer has been dropped so the next write rebuilds it, so the operation is safe to retry.
    /// Its own variant so the writer thread can reply it in place of an unwind that would end the
    /// thread, and so the HTTP layer can answer a retriable failure rather than a bad request.
    #[error("index writer for '{0}' panicked and was reset; retry the write")]
    WriterPanicked(String),

    /// A write whose index was closed by eviction every time it was reopened for it. Nothing
    /// was applied — the writer is confirmed live before a sequence is reserved — so the
    /// operation is safe to retry. Needs the open-index cap to evict this index repeatedly
    /// within one write, so it is a busy shard's answer rather than a fault.
    #[error("index '{0}' was closed while a write was opening it; retry the write")]
    WriterClosed(String),

    #[error("invalid index name: {0}")]
    InvalidIndexName(String),

    /// A document value the field's type cannot hold. The caller's fault, not the node's, which
    /// is why it is its own variant rather than an `Io` — the HTTP layer answers `400` on the
    /// `InvalidInput` kind and would otherwise call a bad document an internal error.
    #[error("invalid value for field '{field}': {reason}")]
    InvalidFieldValue { field: String, reason: String },

    /// A search that outlived the request's budget while it was running. The HTTP timeout
    /// abandons the *answer* but cannot cancel the walk — `spawn_blocking` work is
    /// uncancellable — so this is the search refusing itself, from inside, before it holds a
    /// read thread for a client that has already gone.
    ///
    /// The advice is the caller's, not an apology: the budget is the request's timeout, so
    /// spending it all on one segment walk means the query asked for more work than the
    /// deadline covers, and the message says how to ask for less.
    #[error(
        "search exceeded its {budget_ms} ms budget after {elapsed_ms} ms; narrow the query, \
         sort on a fast field, or use limit 0 to count"
    )]
    SearchDeadlineExceeded { elapsed_ms: u64, budget_ms: u64 },
}

impl StoreError {
    /// This error again, for each caller of a write that failed for all of them — a coalesced
    /// batch answers every caller it merged.
    ///
    /// What a caller acts on survives the copy: the variants that decide an answer's status —
    /// what is missing, what to retry, what was refused and why — are plain data and are copied
    /// whole. The rest wrap a library error that cannot be copied, and every one of those is a
    /// fault of the node, so its message is all that was ever going to reach the caller.
    pub fn duplicate(&self) -> StoreError {
        match self {
            StoreError::IndexNotFound(index) => StoreError::IndexNotFound(index.clone()),
            StoreError::IndexDropped {
                index,
                version,
                dropped_at,
            } => StoreError::IndexDropped {
                index: index.clone(),
                version: *version,
                dropped_at: *dropped_at,
            },
            StoreError::WriterPanicked(index) => StoreError::WriterPanicked(index.clone()),
            StoreError::WriterClosed(index) => StoreError::WriterClosed(index.clone()),
            StoreError::InvalidIndexName(name) => StoreError::InvalidIndexName(name.clone()),
            StoreError::InvalidFieldValue { field, reason } => StoreError::InvalidFieldValue {
                field: field.clone(),
                reason: reason.clone(),
            },
            StoreError::CorruptIndex(reason) => StoreError::CorruptIndex(reason.clone()),
            StoreError::DamagedIndex(index) => StoreError::DamagedIndex(index.clone()),
            StoreError::FieldNotFound(field) => StoreError::FieldNotFound(field.clone()),
            other => StoreError::Serialization(other.to_string()),
        }
    }
}

/// Where an index sits in the startup warmup lifecycle.
///
/// Queries are served in every state — a cold index just pays the open-and-fault cost on
/// the first query instead of having paid it in the background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexWarmupState {
    /// Not yet touched. The first query opens and faults in everything it needs.
    Cold,
    /// Replaying WAL entries that were not committed to Tantivy before the last shutdown.
    /// Searches against this index can miss the uncommitted tail until replay finishes.
    Recovering,
    /// Reader is being opened and its segment structures faulted in.
    Warming,
    /// Reader cached and every segment warmed. Queries hit warm buffers.
    Warm,
    /// Warmup failed; the index still works, the first query just pays the cold cost.
    Failed,
}

/// Result of the blocking recovery phase, and the work handed to the background phase.
#[derive(Debug, Clone, Default)]
pub struct WarmupPlan {
    /// Indices that had uncommitted WAL entries and were replayed synchronously.
    pub recovered: Vec<String>,
    /// Indices whose recovery failed. They are excluded from warmup and will retry on
    /// first access.
    pub failed: Vec<String>,
    /// Indices to warm in the background, ordered smallest first.
    pub pending_warmup: Vec<String>,
}

/// What a single index's warmup accomplished.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexWarmupStats {
    pub index: String,
    /// Segments in the searcher that was warmed.
    pub segments: usize,
    /// Segments actually warmed by this call. Zero means the searcher generation was already
    /// warm and the call was a no-op.
    pub segments_warmed: usize,
    /// Searcher generation this call observed. Tantivy mints a new one on every
    /// `IndexReader::reload()`, and readers here reload only from `commit_index`, so this
    /// changes exactly once per commit.
    pub generation: u64,
    pub num_docs: u64,
    pub elapsed_ms: u128,
}
