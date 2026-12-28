//! CameoDB Configuration Management
//!
//! This module provides comprehensive configuration management for CameoDB,
//! supporting multiple configuration sources: files, environment variables,
//! and command-line arguments.
//!
//! ## Configuration Structure
//!
//! ```toml
//! network:
//!   http:
//!     port: 9480
//!     bind_address: "0.0.0.0"
//! storage:
//!   data_paths:
//!     - "/mnt/disk1/cameodb"
//!     - "/mnt/disk2/cameodb"
//! search:
//!   indexer_memory_min_mb: 64
//!   indexer_memory_max_mb: 512
//!   memory_pressure_threshold_percent: 80
//! ```

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::PathBuf;
use thiserror::Error;
use tracing::{info, warn};

mod include;
mod overrides;

/// Where [`CameoDbConfig::resolve_config_path`] looks when neither `--config` nor
/// `CAMEODB_CONFIG` names a file, in the order they are tried.
const IMPLICIT_CONFIG_PATHS: &[&str] = &[
    "cameodb.toml",
    "cameodb.yaml",
    "cameodb.yml",
    "config/cameodb.toml",
    "config/cameodb.yaml",
    "/etc/cameodb/cameodb.toml",
    "/etc/cameodb/config.toml",
];

#[cfg(test)]
mod tests;

pub use include::{KeyFile, PlannedFile};
pub use overrides::*;

/// Configuration errors that can occur during loading or validation
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("Configuration file not found: {path}")]
    FileNotFound { path: String },

    #[error("Memory configuration error: {message}")]
    MemoryConfig { message: String },

    #[error("Storage configuration error: {message}")]
    StorageConfig { message: String },

    #[error("Network configuration error: {message}")]
    NetworkConfig { message: String },

    #[error("Security configuration error: {message}")]
    SecurityConfig { message: String },

    #[error("MCP configuration error: {message}")]
    McpConfig { message: String },

    #[error("Logging configuration error: {message}")]
    LoggingConfig { message: String },

    #[error("Settings of an earlier version: {message}")]
    OldSettings { message: String },

    #[error("{message}\n\nRun `cameodb --help` for the list of options.")]
    CommandLine { message: String },
}

/// Complete CameoDB configuration structure.
///
/// Every struct in this module carries a container-level `#[serde(default)]`, so a config
/// file may contain as much or as little as it wants: name only the settings you are
/// changing, and everything else — whole sections included — comes from [`Default`]. Each
/// Every section carries its own `Default`, built from the same `default_*()` functions its
/// `#[serde(default = "...")]` attributes use, so the two can never disagree about a value.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CameoDbConfig {
    /// Files of keys and tenants to add to `[security]`, relative to this file's folder: a
    /// path, or a `*` in the file name (`keys.d/*.toml`). See `config/include.rs`. First, so
    /// a sample config serializes it above every table, where TOML requires it.
    pub include: Vec<String>,

    /// Node-level configuration (sharding, identity)
    pub node: NodeConfig,

    /// Network configuration (HTTP, cluster)
    pub network: NetworkConfig,

    /// Storage configuration (data paths, sharding)
    pub storage: StorageConfig,

    /// Search engine configuration (Tantivy settings)
    pub search: SearchConfig,

    /// Authentication: API keys, their roles, and their index scopes.
    #[serde(default)]
    pub security: crate::auth::SecurityConfig,

    /// How large a thing may get on this node: `[limits]`.
    #[serde(default)]
    pub limits: LimitsConfig,

    /// The MCP endpoint, and what an agent may be told about an index: `[mcp]`.
    #[serde(default)]
    pub mcp: McpConfig,

    /// The browser workbench the node serves: `[studio]`.
    #[serde(default)]
    pub studio: StudioConfig,

    /// The page the node is managed on: `[console]`.
    #[serde(default)]
    pub console: ConsoleConfig,

    /// Where the node's log goes besides standard output: `[logging]`.
    #[serde(default)]
    pub logging: LoggingConfig,

    /// Moved to `[limits] max_record_size_mb`. Kept only to refuse a file that sets it here, naming the new
    /// place; see `refuse_old_settings`.
    #[serde(default)]
    pub max_record_size_mb: Option<usize>,

    /// What this node was given of [`REMOVED_SETTINGS`], each as `name: what to know instead`.
    /// Read past, and named at startup and by `check-config`; see
    /// [`Self::ignored_settings_report`].
    #[serde(skip)]
    pub ignored_settings: Vec<String>,
}

/// `[mcp]` — the MCP endpoint, how long a conversation with it lives, and how much an index may
/// say of itself to an agent.
///
/// Deliberately not `[security.limits]`, which meters what one *key* may spend, and not
/// `[limits]`, which bounds how large a thing may get. Most of it is about the transport: which
/// of it is mounted, and how long the server keeps the state a client's session id names. The
/// description limits are here because agents are who descriptions are written for; they hold for
/// every schema declared on the node, with `/mcp` mounted or not.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct McpConfig {
    /// Whether `/mcp` is mounted at all (default: true).
    ///
    /// Unmounts the routes rather than refusing them, the same way `[network.http]
    /// admin_enabled` withholds the admin API: a route that is absent has nothing to probe and
    /// no guard to misconfigure.
    pub enabled: bool,

    /// How long a session may sit idle before the server forgets it (default: 1800).
    ///
    /// Idle means nothing arrived on it *and* no connection is open for it: a client holding
    /// its listening stream open is never idle, however long it pauses. So this is the gap a
    /// disconnected client may leave and still find its session — after which its next call is
    /// answered `404` and it has to `initialize` again.
    ///
    /// Thirty minutes rather than the five this used to be fixed at. A session holds no
    /// conversation state — an id, an activity clock, and the key that owns it — so holding one
    /// longer costs almost nothing, while losing one costs an agent a re-initialize in the
    /// middle of a task. `max_sessions` is what bounds the memory, not this.
    pub session_idle_timeout_secs: u64,

    /// The most sessions the node will hold at once (default: 1024).
    ///
    /// `initialize` is reachable before any rate limit and mints a session every time, so
    /// without a cap the registry's size is chosen by whoever sends requests fastest. At the cap
    /// the longest-idle session is evicted rather than the new one refused.
    pub max_sessions: usize,

    /// How often an idle SSE stream is written to (default: 15).
    ///
    /// The number that decides whether an intermediary calls the connection dead, so it has to
    /// be below the shortest idle-read timeout between this node and its clients — which is a
    /// property of someone else's load balancer, and the reason this is configurable at all.
    pub sse_keepalive_secs: u64,

    /// Whether the superseded HTTP+SSE transport is mounted (default: true).
    ///
    /// `/mcp/sse` and `/mcp/messages`, the 2024-11-05 transport. Current clients negotiate
    /// Streamable HTTP on `/mcp` and never touch these; turning them off removes the surface.
    /// On by default because turning it off strands any client still configured for it.
    pub legacy_sse_enabled: bool,

    /// The most requests one session may hold in flight at once (default: 32).
    ///
    /// Bounds the legacy transport's spawned work: `/mcp/messages` answers `202` and runs the
    /// request on a task afterwards, so without this a session's queued work grows without
    /// bound — the request's own concurrency permit and timeout end when the `202` is written.
    /// Past the bound a request is refused `429` rather than queued. Well past what an agent's
    /// parallel tool calls reach for; the loop this stops is the one that does not stop.
    pub max_in_flight_per_session: usize,

    /// Longest description an index may carry, in characters (default: 512).
    ///
    /// `list_indexes` returns one per index, so this times the indexes an agent can see is what
    /// a listing puts in its context. Held against a schema as `PUT /api/{index}/_config`
    /// declares it, by the node that receives it. A stored description is never measured again,
    /// so lowering a limit changes no index.
    pub max_index_description_chars: usize,

    /// Longest description a field may carry, in characters (default: 200).
    ///
    /// `describe_index` returns one per described field. Held as the index's is.
    pub max_field_description_chars: usize,
}

/// Written out rather than derived, so a config built in code and one parsed from an absent
/// `[mcp]` are the same config. A derived `Default` would zero every number here, and each of
/// them means something else at zero.
impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: default_mcp_enabled(),
            session_idle_timeout_secs: default_session_idle_timeout_secs(),
            max_sessions: default_max_sessions(),
            sse_keepalive_secs: default_sse_keepalive_secs(),
            legacy_sse_enabled: default_legacy_sse_enabled(),
            max_in_flight_per_session: default_max_in_flight_per_session(),
            max_index_description_chars: storage::DEFAULT_MAX_INDEX_DESCRIPTION_CHARS,
            max_field_description_chars: storage::DEFAULT_MAX_FIELD_DESCRIPTION_CHARS,
        }
    }
}

/// `[studio]` — CameoDB Studio, the browser workbench, at `/studio/`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct StudioConfig {
    /// Whether the node serves it (default: yes, except under profile `external`).
    ///
    /// Unset, the profile decides — see [`CameoDbConfig::pages`]. Off, its routes are absent
    /// rather than refusing. The files are public and hold no data: what the page shows, it reads
    /// through the API with the key its user gives it.
    pub enabled: Option<bool>,
}

/// `[console]` — the CameoDB Console, where the node is managed, at `/console/`.
///
/// Apart from `[studio]`, so that a node can offer the one to everybody who searches it without
/// the other.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ConsoleConfig {
    /// Whether the node serves it (default: yes, except under profile `external`), as
    /// [`StudioConfig::enabled`] is read. Public files too, and of no use without a key that may
    /// manage the node.
    pub enabled: Option<bool>,
}

/// Which of its web pages a node serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pages {
    pub studio: bool,
    pub console: bool,
}

/// `[logging]` — a log file beside standard output, and the level both are written at.
///
/// Standard output is where a node under systemd logs, into the journal. A Windows service has
/// no standard output at all, so there the file is the only log there is; anywhere else it is
/// optional.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct LoggingConfig {
    /// Directory for log files (default: none, standard output only).
    ///
    /// One file a day, `cameodb.YYYY-MM-DD.log`, created along with the directory if missing.
    /// The node refuses to start if it cannot write here, rather than run with no log.
    pub directory: Option<PathBuf>,

    /// Days of log files kept (default: 14); older ones are deleted as a new day starts.
    pub max_files: usize,

    /// What is logged, as a `RUST_LOG` filter: `info`, or `warn,storage=debug` (default: none,
    /// which logs errors only). `RUST_LOG` itself, when set, takes precedence.
    pub level: Option<String>,
}

fn default_log_max_files() -> usize {
    14
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            directory: None,
            max_files: default_log_max_files(),
            level: None,
        }
    }
}

impl McpConfig {
    /// The two description limits as the schema check takes them.
    pub fn description_limits(&self) -> storage::DescriptionLimits {
        storage::DescriptionLimits {
            index: self.max_index_description_chars,
            field: self.max_field_description_chars,
        }
    }

    /// This section as the MCP crate's own transport configuration.
    ///
    /// The conversion lives here rather than in that crate so it depends on nothing of the
    /// server's — and it is the only place the seconds an operator wrote become durations.
    pub fn transport(&self) -> cameodb_mcp::McpTransportConfig {
        cameodb_mcp::McpTransportConfig {
            session_idle_timeout: std::time::Duration::from_secs(self.session_idle_timeout_secs),
            max_sessions: self.max_sessions,
            sse_keepalive: std::time::Duration::from_secs(self.sse_keepalive_secs),
            legacy_sse_enabled: self.legacy_sse_enabled,
            max_in_flight_per_session: self.max_in_flight_per_session,
        }
    }
}

/// What this node accepts and holds, as opposed to what a caller may ask for.
///
/// The size ceilings live together because they are one chain rather than four settings:
/// `max_record_size_mb` is the source of truth and the rest derive from it unless an operator
/// says otherwise.
///
/// | Derived limit                     | Formula                                     |
/// |-----------------------------------|---------------------------------------------|
/// | HTTP max body size                | `max_record_size_mb + 64` MB (overhead)     |
/// | Kameo remote request/response max | `max_record_size_mb * 1.25` (25 % headroom) |
/// | HTTP request timeout              | `max(60, max_record_size_mb / 10)` seconds  |
/// | Largest MCP search response       | the HTTP max body size — what is accepted in one message is what is sent in one |
///
/// `[security.limits]` is the other half of the question and deliberately separate: it bounds
/// what one caller may ask of the node, where this bounds what the node can do at all.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    /// Largest single record, in MB (default: 64).
    ///
    /// The single source of truth for message size: the table above derives from it, so raising
    /// it for large documents moves every dependent limit with it.
    #[serde(default = "default_max_record_size_mb")]
    pub max_record_size_mb: usize,

    /// HTTP request body ceiling, in MB. `0` derives it from `max_record_size_mb`.
    #[serde(default)]
    pub max_body_size_mb: usize,

    /// Largest MCP search response, in bytes. Unset follows the HTTP body ceiling.
    ///
    /// A search well inside `security.limits.max_search_limit` can still be more bytes than
    /// this node carries in one message. Past this the hits that do not fit are left out and the
    /// response says so, carrying `_truncated`, `_omitted_hits` and advice to narrow the query.
    /// Set it only to go *below* the message size, which is worth doing when the callers are
    /// agents whose context is smaller than what the node can send.
    #[serde(default)]
    pub max_response_bytes: Option<usize>,

    /// Largest number of index openings held at once. `0` derives it from the memory budget.
    ///
    /// Counted once per index per shard: an index is open on every shard that holds part of it,
    /// so 32 at 4 shards holds 8 index names. Each such opening with a writer has its own arena
    /// and threads, which is what this bounds; one open only for searching has neither, and a
    /// search never closes an index with a writer to make room for it.
    ///
    /// An open index costs an indexing arena and, with it, `indexer_num_threads +
    /// merge_num_threads` OS threads. None of that is proportional to how much data the index
    /// holds, so a node whose callers choose their own index names — a tenant-per-index or
    /// date-partitioned layout — has a footprint set by a number it does not control. Past
    /// this many, the least recently used index is committed and closed; its data is untouched
    /// and the next reference to it reopens it.
    ///
    /// `0` derives rather than disables, the same way `max_body_size_mb` does: there is no
    /// setting for "unbounded", because a node that was unbounded here is what this release
    /// exists to stop. An operator who wants the old behaviour sets a number larger than the
    /// index count they expect, and owns the arithmetic.
    #[serde(default)]
    pub max_open_indexes: usize,

    /// The node's memory budget, in MB (default: 2048).
    ///
    /// Sizes the indexer pool and is what `max_body_size_mb × max_concurrent_requests` is
    /// weighed against at startup: in-flight request bodies are held in memory, so a body
    /// ceiling and a concurrency limit that multiply past this are a way to run the node out of
    /// memory from outside.
    #[serde(default = "default_total_memory_limit_mb")]
    pub total_memory_limit_mb: usize,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_record_size_mb: default_max_record_size_mb(),
            max_body_size_mb: 0,
            max_open_indexes: 0,
            max_response_bytes: None,
            total_memory_limit_mb: default_total_memory_limit_mb(),
        }
    }
}

/// Network configuration wrapper
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NetworkConfig {
    /// HTTP server configuration
    pub http: HttpConfig,

    /// Cluster configuration for distributed deployment
    #[serde(default)]
    pub cluster: ClusterConfig,
}

/// HTTP server specific configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HttpConfig {
    /// Bind address for HTTP server (default: "127.0.0.1", loopback only)
    #[serde(default = "default_http_bind_address")]
    pub bind_address: String,

    /// Port for HTTP server (default: 9480)
    #[serde(default = "default_http_port")]
    pub port: u16,

    /// Request timeout in seconds. Unset, it is derived from
    /// [`LimitsConfig::max_record_size_mb`]; see
    /// [`CameoDbConfig::effective_request_timeout_secs`].
    ///
    /// `Option` rather than a defaulted `u64` because the two states are different answers and
    /// the node acts differently on them. It was a `u64` defaulting to 30, with "differs from
    /// the default" standing in for "the operator set it" — which made 30 the one value the
    /// file could not express, and every example config shipped with it written out.
    #[serde(default)]
    pub request_timeout_secs: Option<u64>,

    /// CORS allowed origins (default: none)
    #[serde(default = "default_cors_allowed_origins")]
    pub cors_allowed_origins: Vec<String>,

    /// Host names this node answers to while authentication is off, beside addresses,
    /// `localhost`, names of one label and the private suffixes, which it always answers to
    /// (default: none). `["*"]` is any name.
    ///
    /// A page using DNS rebinding reaches a node under a public name of its own, and a node that
    /// asks for no key has nothing else to tell it by. Not read when `[security]` is on.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,

    /// Maximum concurrent in-flight HTTP requests (default: 128).
    ///
    /// Requests exceeding this limit receive HTTP 503 Service Unavailable.
    /// This protects against connection-flooding DoS attacks. Searches may hold three quarters
    /// of the count at once, and so may writes, so a flood of one kind leaves room for the
    /// other — see `http_server::door`.
    #[serde(default = "default_http_max_concurrent_requests")]
    pub max_concurrent_requests: usize,

    /// Expose the `/_admin/*` endpoints (default: true).
    ///
    /// These allow memory purges, forced commits, and writer eviction, and are
    /// unauthenticated like everything else. Turning them off removes the routes
    /// entirely, so they 404 rather than merely erroring.
    #[serde(default = "default_admin_enabled")]
    pub admin_enabled: bool,

    /// TLS configuration for HTTPS (optional)
    /// When enabled, server will use HTTPS instead of HTTP
    #[serde(default)]
    pub tls: TlsConfig,

    /// Moved to `[limits] max_body_size_mb`. Kept only to refuse a file that sets it here, naming the new
    /// place; see `refuse_old_settings`.
    #[serde(default)]
    pub max_body_size_mb: Option<usize>,
}

/// TLS configuration for HTTPS
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TlsConfig {
    /// Enable TLS/HTTPS (default: false)
    #[serde(default)]
    pub enabled: bool,

    /// Path to TLS certificate file (PEM format)
    /// Required when tls.enabled = true
    #[serde(default)]
    pub cert_file: Option<PathBuf>,

    /// Path to TLS private key file (PEM format)
    /// Required when tls.enabled = true
    #[serde(default)]
    pub key_file: Option<PathBuf>,
}

/// Node-level configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeConfig {
    /// What people call this node: printed at start, in the health answer a key gets, and shown in
    /// Studio and the Console with the node's own short name beside it, `label (NAME)`.
    #[serde(default = "default_node_label_opt")]
    pub label: Option<String>,

    /// Security posture preset: `local`, `internal`, or `external`.
    ///
    /// Declares where this node sits on the network; the rules that go with that answer
    /// are enforced at startup (see [`crate::posture`]). When omitted, a loopback bind
    /// infers `local` and any other bind is an error — a node reachable from other hosts
    /// has to state its posture rather than inherit the most permissive one.
    #[serde(default)]
    pub profile: Option<crate::posture::Profile>,
}

/// Storage configuration for data persistence
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// List of data directories for multi-disk setups
    /// Each path serves as a mount point for data storage
    pub data_paths: Vec<PathBuf>,

    /// Enable WAL fsync for durability (default: true)
    #[serde(default = "default_wal_sync")]
    pub wal_sync: bool,

    /// Record redb's allocator state on every commit, so a restart after a crash or an OOM kill
    /// opens each shard in milliseconds instead of repairing the whole file (default: true).
    /// Costs a second flush per durable commit, which lowers the single-write ceiling on a
    /// flush-bound disk; a clean shutdown needs no repair either way.
    #[serde(default = "default_quick_repair")]
    pub quick_repair: bool,

    /// What a stored document is compressed with when this node writes it: `"lz4"` (default)
    /// or `"zstd"`. zstd, at level 1, makes smaller rows for more CPU per document written and
    /// read. It decides writes only: rows of either kind are read whatever this is, an index
    /// may hold both, and changing it re-encodes nothing. Each node has its own.
    #[serde(default)]
    pub document_compression: storage::doc_codec::DocCompression,

    /// Default batch size for smart commit calculations (default: 1000)
    #[serde(default = "default_default_batch_size")]
    pub default_batch_size: usize,

    /// If no shards exist on first startup, create this many shards (default: 4)
    /// Set to 0 to disable automatic initialization. Read only then: a node with shards on disk
    /// keeps them whatever this says (see `StorageConfig::shard_report`).
    #[serde(default = "default_num_shards_init")]
    pub num_shards_init: usize,

    /// Maximum number of shards this node can host (default: 8)
    #[serde(default = "default_max_shards_per_node")]
    pub max_shards_per_node: usize,

    /// Pin per-shard writer threads to a CPU core (default: true).
    /// Each shard's writer thread is pinned to the core matching its placement
    /// ordinal, so a shard keeps its redb and tantivy structures cache-hot on one
    /// core. Measured neutral on throughput and latency, and it is what gives the
    /// two flags below something to align to; no reason to turn it off.
    /// A no-op on platforms that cannot pin (macOS), where it is reported as
    /// requested-but-refused rather than silently ignored.
    #[serde(default = "default_writer_core_affinity")]
    pub writer_core_affinity: bool,

    /// Enable shard-affine worker dispatch (default: false).
    /// Routes operations for a shard to the worker whose index matches that
    /// shard's placement ordinal, so the op and the writer it hands off to share
    /// a core. Scatter-gather operations still dispatch round-robin.
    ///
    /// **Measured a regression twice; leave it off.** On an 8-core Linux node with
    /// 8 shards it cost 13-20% of write throughput and roughly doubled write p90.
    /// That was first blamed on workers running one operation at a time, halved by
    /// the `worker_count` this flag forces down to `cores`. Workers now carry eight
    /// each, and re-measuring changed nothing: still 24% off write throughput at
    /// concurrency 64, with every affine repeat below every default repeat.
    ///
    /// The cause is the constraint itself. A job for shard S may only run on worker
    /// `S % worker_count`, so any instantaneous skew across shards leaves workers
    /// idle while their neighbours queue; round-robin cannot be unlucky that way.
    /// Neutral for searches, which dispatch round-robin regardless.
    #[serde(default = "default_shard_affine_dispatch")]
    pub shard_affine_dispatch: bool,

    /// Pin orchestrator workers to CPU cores as dedicated OS threads
    /// (default: false). Requires `shard_affine_dispatch = true` AND
    /// `writer_core_affinity = true` to take effect; otherwise silently no-op.
    ///
    /// Each worker runs on its own `tokio::current_thread` runtime pinned to
    /// `core_for(worker_id)`, which together with the dispatch flag puts the worker
    /// and the writer for the same shard on one core.
    ///
    /// **Measured a regression; leave it off.** It adds nothing to the write cost
    /// of `shard_affine_dispatch` above, and takes a further 11% off search
    /// throughput with p99 up by half (6 326 -> 5 618 ok/s, 5.75ms -> 8.62ms on an
    /// 8-core node) — searches are CPU-heavy and fan out across every shard, so
    /// confining the driving worker to one core hurts. Re-confirmed after workers
    /// gained per-operation concurrency; that changed neither figure.
    #[serde(default = "default_worker_core_affinity")]
    pub worker_core_affinity: bool,
}

impl StorageConfig {
    /// Sort and de-duplicate data paths to ensure deterministic ordering.
    pub fn normalize_paths(&mut self) {
        self.data_paths.retain(|path| !path.as_os_str().is_empty());
        self.data_paths.sort();
        self.data_paths.dedup();
    }

    /// Return the primary data path (first in sorted list), if configured.
    pub fn primary_path(&self) -> Option<&PathBuf> {
        self.data_paths.first()
    }

    /// The startup line on shards: the node's shard count, and the setting when it disagrees.
    ///
    /// Shards belong to the node. They are created once, on empty data paths, and found again on
    /// every later start; `num_shards_init` is not read then. Printing only the setting told an
    /// operator who had changed it that the node now had that many shards, when it kept the ones
    /// on disk. `active` is the node's shard count after startup; `created` is true when this
    /// start created them.
    pub fn shard_report(&self, active: usize, created: bool) -> String {
        let configured = self.num_shards_init;
        if created || active == configured {
            format!("{active}")
        } else if configured == 0 {
            format!("{active} (num_shards_init = 0: none created automatically)")
        } else {
            format!("{active} (num_shards_init = {configured} applies only to empty data paths)")
        }
    }
}

/// Cluster configuration for distributed actor system
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClusterConfig {
    /// Enable distributed cluster mode (default: false)
    #[serde(default = "default_cluster_enabled")]
    pub enabled: bool,

    /// Bind address for cluster communication (default: "0.0.0.0")
    #[serde(default = "default_cluster_bind_address")]
    pub bind_address: String,

    /// Cluster communication port for libp2p (default: 9580)
    #[serde(default = "default_cluster_port")]
    pub cluster_port: u16,

    /// Seed nodes for initial cluster discovery
    #[serde(default)]
    pub seed_nodes: Vec<String>,

    /// Optional: Expected cluster nodes for validation (not used for strict cluster formation)
    /// Used to compare against discovered nodes and emit warnings if mismatched
    /// Format: same as seed_nodes (e.g., "/ip4/10.0.1.5/tcp/9580" or "hostname:port")
    #[serde(default)]
    pub cluster_nodes: Vec<String>,

    // Peer discovery handled by Kademlia DHT
    /// The same on every node of a cluster (default: "cameodb-cluster"): a new node with another
    /// name is left out. Who may connect at all is up to the key.
    #[serde(default = "default_cluster_name")]
    pub cluster_name: String,

    /// More addresses to listen on, besides `bind_address` (default: none)
    #[serde(default)]
    pub listen_addrs: Vec<String>,

    /// Inline pre-shared key (PSK) for cluster join authentication.
    /// 32-byte key hex-encoded (64 characters). When set, all TCP connections
    /// are wrapped with XSalsa20 encryption. Peers without the matching key
    /// cannot join the cluster. QUIC is disabled when PSK is enabled.
    ///
    /// Never serialized: the value is read from config but omitted from any output, so a
    /// config dump cannot leak it. Prefer `psk_file` — an inline key is visible in `ps`
    /// when it arrives via `--cluster-psk`.
    #[serde(default, skip_serializing)]
    pub psk: Option<String>,

    /// Path to a file containing the cluster PSK (same format as `psk`).
    /// Useful for secrets management — the file can have restricted permissions.
    /// If both `psk` and `psk_file` are set, `psk` takes precedence.
    #[serde(default)]
    pub psk_file: Option<PathBuf>,

    /// Seconds between liveness pings on each peer connection. `0` turns pinging off.
    ///
    /// A peer that stops answering without closing its connections — hung, paused, cut off by
    /// the network — otherwise stays "connected", and every request to it waits out its timeout.
    #[serde(default = "default_ping_interval_secs")]
    pub ping_interval_secs: u64,

    /// Seconds a ping may go unanswered. Two misses in a row close the connection — libp2p lets
    /// the first pass — and the peer counts as lost if it was its last one. Detection takes up
    /// to `2 × interval + timeout + 10 s`, the last term libp2p's fixed stream-open timeout.
    #[serde(default = "default_ping_timeout_secs")]
    pub ping_timeout_secs: u64,

    /// Messaging configuration
    #[serde(default)]
    pub messaging: MessagingConfig,
}

fn default_ping_interval_secs() -> u64 {
    10
}

fn default_ping_timeout_secs() -> u64 {
    10
}

impl fmt::Debug for ClusterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClusterConfig")
            .field("enabled", &self.enabled)
            .field("bind_address", &self.bind_address)
            .field("cluster_port", &self.cluster_port)
            .field("seed_nodes", &self.seed_nodes)
            .field("cluster_nodes", &self.cluster_nodes)
            .field("cluster_name", &self.cluster_name)
            .field("listen_addrs", &self.listen_addrs)
            .field("psk", &self.psk.as_ref().map(|_| "<redacted>"))
            .field("psk_file", &self.psk_file)
            .field("ping_interval_secs", &self.ping_interval_secs)
            .field("ping_timeout_secs", &self.ping_timeout_secs)
            .field("messaging", &self.messaging)
            .finish()
    }
}

/// Messaging configuration for Kameo remote actors
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MessagingConfig {
    /// Request timeout in seconds for inter-node asks. Unset, it follows the HTTP timeout; see
    /// [`CameoDbConfig::effective_remote_timeout_secs`].
    ///
    /// `Option` for the same reason as its HTTP counterpart.
    #[serde(default)]
    pub request_timeout_secs: Option<u64>,

    /// How many remote retry attempts to perform before surfacing an error
    #[serde(default = "default_remote_retry_attempts")]
    pub remote_retry_attempts: u8,

    /// Timeout for broadcast scatter-gather operations in seconds
    #[serde(default = "default_broadcast_timeout_secs")]
    pub broadcast_timeout_secs: u64,

    /// How many other nodes a broadcast asks. In a larger cluster an answer names the rest as
    /// nodes that did not give their part.
    #[serde(default = "default_broadcast_fanout_limit")]
    pub broadcast_fanout_limit: usize,
}

/// Tantivy search engine configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    /// Minimum indexer memory in MB (default: 64). Per index writer on each shard, not divided
    /// between shards; four times it is the bytes backstop on a shard's uncommitted writes.
    #[serde(default = "default_indexer_memory_min_mb")]
    pub indexer_memory_min_mb: usize,

    /// Maximum indexer memory in MB (default: 512)
    #[serde(default = "default_indexer_memory_max_mb")]
    pub indexer_memory_max_mb: usize,

    /// Memory pressure threshold in percent (0-100, default: 80)
    #[serde(default = "default_memory_pressure_threshold_percent")]
    pub memory_pressure_threshold_percent: u8,

    /// Maximum number of searches executing concurrently on this node (default: the number
    /// of cores available to the process, at least 2).
    ///
    /// Sizes the dedicated read pool's blocking threads, which is where search and stats
    /// work actually runs. Queries beyond this limit queue rather than adding threads, so
    /// raising it trades memory and CPU contention for concurrency. Setting it to 0 derives
    /// `max(2, cpu_cores / 2)`.
    ///
    /// A search is CPU-bound and nothing else in the read path serializes it: measured on 15
    /// cores, 2, 6 and 12 threads served 1,900, 6,250 and 11,600 searches/s on 2.1, 6.5 and
    /// 12.8 cores. The default used to be a fixed 8, which was the core count of the node it
    /// was measured on and left most of a larger one idle. Available cores, not the host's:
    /// in a container the standard library reads the CPU quota the container is given.
    ///
    /// Note this bounds concurrency across all queries; `max_concurrent_shard_searches`
    /// separately bounds the shard fan-out of a single query, and cannot exceed this in
    /// practice for local shards.
    #[serde(default = "default_search_threads")]
    pub search_threads: usize,

    /// Most local shards one search reads at a time
    #[serde(default = "default_max_concurrent_shard_searches")]
    pub max_concurrent_shard_searches: usize,

    /// Most other nodes one search asks at a time
    #[serde(default = "default_max_concurrent_remote_searches")]
    pub max_concurrent_remote_searches: usize,

    /// Default search result limit when not specified in request (default: 10)
    #[serde(default = "default_search_limit")]
    pub default_search_limit: usize,

    /// Most elements kept of each array in a hit when the request names no `array`
    /// (default: 1000).
    ///
    /// Finite by default: a threat-intelligence record can carry a few hundred thousand
    /// network addresses in one field, and returning them whole floods every client. A hit
    /// that lost elements says so in `_truncated_arrays`. Bounded by
    /// `[security.limits] max_array_limit`; `0` returns every array empty with its length.
    #[serde(default = "default_array_limit")]
    pub default_array_limit: usize,

    /// Whether an array a hit's cap cuts leads with the elements the query matched, when the
    /// request does not say (default: true).
    ///
    /// The cap keeps an array's first elements, and a clause matches an element anywhere in it —
    /// so a cut hit showed none of what made it a hit. On, the matching elements come first, in
    /// stored order, the rest of the cap is filled from the others, and `_matched_elements` names
    /// their stored positions. An array that is not cut keeps its order, so a response with
    /// nothing cut is the same either way. A request turns it off with `matches false`.
    #[serde(default = "default_match_elements_first")]
    pub match_elements_first: bool,

    /// Most documents a delete by query removes without `confirm`, when the request names no
    /// `max_docs` (default: 100000).
    ///
    /// A query broader than meant is refused with the count, and nothing is deleted; the operator
    /// reads the number and sends the request again with `confirm` to delete them anyway. A
    /// threshold, not a ceiling: `[security.limits] max_search_limit` bounds what a search may
    /// return, while this only asks a large delete to be confirmed.
    #[serde(default = "default_delete_max_docs")]
    pub delete_max_docs: usize,

    /// Seconds of write inactivity on an index before it is committed anyway (default: 3).
    ///
    /// The idle commit. While writes keep arriving, `commit_interval_ms` bounds how long one
    /// waits to become searchable; that check runs as writes arrive, so the writes that end a
    /// burst — with nothing after them to trigger it — are committed by this one instead.
    /// A second above the default interval, so the idle bound is of the same order as the
    /// loaded one while a writer that pauses briefly between requests does not commit on
    /// every pause.
    ///
    /// Keep it at or above `commit_interval_ms`: below it, the idle commit would fire inside
    /// an interval and take over the job the interval is there to batch.
    #[serde(default = "default_supervisor_timeout_secs")]
    pub supervisor_timeout_secs: u64,

    /// Longest an index's oldest uncommitted write waits to become searchable while writes
    /// keep arriving, in milliseconds (default: 2000). `0` commits by operation count alone.
    ///
    /// A commit is what makes a write visible to search, and the expensive half of a write:
    /// the indexer flushes a segment and every file of it is synced. It used to be triggered
    /// by operation count — `[storage] default_batch_size`, 1,000 on a new index — so a bulk
    /// load committed on nearly every batch, and a trickle that never reached the count was
    /// not searchable until it did. By time, a bulk load commits once per interval however
    /// fast it arrives, and a trickle is searchable within one. The count still applies,
    /// a hundred times higher, as a backstop bounding what a restart replays, and so do the bytes:
    /// four writer arenas (`indexer_memory_min_mb`) per index per shard.
    ///
    /// Each shard runs a little longer than this, by up to half of it in steps of its ordinal,
    /// so the shards of a node do not all commit in the same instant; and a shard's writer
    /// makes one due commit per drain, so a write waits behind one commit, not every index's.
    ///
    /// Durability is not what this trades: a write is durable when it is acknowledged,
    /// whatever this is set to. It trades how soon a search sees a write against how much
    /// work each commit amortizes.
    #[serde(default = "default_commit_interval_ms")]
    pub commit_interval_ms: u64,

    /// Documents per batch of an NDJSON write stream (default: 400). One write takes up to ten
    /// of them, where the body arrives faster than it is written.
    #[serde(default = "default_stream_batch_size")]
    pub stream_batch_size: usize,

    /// Number of indexing worker threads per tantivy IndexWriter (default: 1).
    /// Each worker creates one segment per commit.
    #[serde(default = "default_indexer_num_threads")]
    pub indexer_num_threads: usize,

    /// Number of background merge (compaction) threads per IndexWriter (default: 2).
    ///
    /// Tantivy's own default is 4, which on memory-constrained nodes with many indices
    /// causes mmap storms. Two rather than one leaves headroom to merge in parallel while
    /// the node is under load, instead of serialising compaction behind a single thread.
    ///
    /// Note this is *per open index*, so the thread count grows with how many indices are
    /// open, not with shard count. Scale up on nodes with ample RAM and few indices.
    #[serde(default = "default_merge_num_threads")]
    pub merge_num_threads: usize,

    /// The deleted share past which a segment is rewritten on its own, returning the disk its
    /// deleted documents hold (default: 0, off).
    ///
    /// Off, an index merges as it always has: segments of similar size once there are enough of
    /// them, never because of deletes alone, and never a segment past ten million live
    /// documents — so after a large delete the disk can stay taken until
    /// `POST /_admin/index/{index}/merge`. Between 0 and 1, every segment whose deleted
    /// documents pass that share of it is also rewritten, alone, on the merge threads.
    #[serde(default)]
    pub reclaim_deleted_ratio: f32,

    /// Most candidates a grep verifies on one shard (default: 50,000; 0 verifies all).
    ///
    /// A grep (ROADMAP Y6) finds candidates by the pattern's literals on a trigram column, then
    /// reads each one's stored text and runs the pattern on it — a row read per candidate. Past
    /// the cap the search answers from the candidates it verified, and says it is partial.
    #[serde(default = "default_grep_max_candidates")]
    pub grep_max_candidates: usize,

    /// Most clauses a query may hold (default: 1,024; 0 is no limit). A query past it is refused.
    ///
    /// A word, a phrase, a range and a regex are a clause each, a group none. A set of any length,
    /// `field: IN [a b c]`, is one, except at a path of a json field and on a trigram field, where
    /// each of its values is one. A phrase of more than 128 words is one for every 128 of them, and a
    /// regex one for every 256 KB of its automaton. Each word a query looks for takes some 2 KB in
    /// each field and shard while it runs, so without a limit a query of a megabyte took gigabytes;
    /// at the default the heaviest phrase or regexes take about one on a node of 4 shards.
    #[serde(default = "default_max_query_clauses")]
    pub max_query_clauses: usize,

    /// Moved to `[limits] total_memory_limit_mb`. Kept only to refuse a file that sets it here, naming the new
    /// place; see `refuse_old_settings`.
    #[serde(default)]
    pub total_memory_limit_mb: Option<usize>,
}

impl CameoDbConfig {
    /// Effective HTTP max body size in MB.
    ///
    /// If the user set `limits.max_body_size_mb` explicitly (non-zero),
    /// that value wins.  Otherwise it is derived as `max_record_size_mb + 64`
    /// to leave headroom for JSON framing, bulk-write arrays, etc.
    pub fn effective_max_body_size_mb(&self) -> usize {
        if self.limits.max_body_size_mb > 0 {
            self.limits.max_body_size_mb
        } else {
            self.limits.max_record_size_mb + 64
        }
    }

    /// Largest number of indexes held open at once, across the node.
    ///
    /// Derived from the memory budget when unset, for the same reason the body ceiling is
    /// derived from the record size: an operator who has already told the node how much memory
    /// it may use has said most of what is needed, and a second unrelated number to keep in
    /// step with the first is a number that drifts. One writer arena per open index, at the
    /// smallest size an arena is ever given, is the worst case this divides out.
    ///
    /// Clamped at both ends. The floor keeps a node with a small budget usable — below a
    /// handful of indexes the cap would be evicting on nearly every request. The ceiling is
    /// about the *other* resource an open index costs: at three OS threads apiece, a derived
    /// cap in the thousands would bound the megabytes and let the thread count be the thing
    /// that takes the node down.
    pub fn effective_max_open_indexes(&self) -> usize {
        if self.limits.max_open_indexes > 0 {
            return self.limits.max_open_indexes;
        }
        const FLOOR: usize = 8;
        const CEILING: usize = 256;
        let arena_mb = self.search.indexer_memory_min_mb.max(1);
        (self.limits.total_memory_limit_mb / arena_mb).clamp(FLOOR, CEILING)
    }

    /// Largest MCP search response in **bytes**.
    ///
    /// Derived from the HTTP body limit rather than chosen independently: a response is a
    /// message, and the node has already been told how large one message may be. Deriving it
    /// means an operator who raises `max_record_size_mb` for large documents does not then find
    /// searches over those documents trimmed by a bound nobody moved.
    ///
    /// `[security.limits] max_response_bytes` overrides it, and is worth setting when the
    /// callers are agents whose context is smaller than the node's message size.
    pub fn effective_max_response_bytes(&self) -> usize {
        self.limits
            .max_response_bytes
            .unwrap_or_else(|| self.effective_max_body_size_mb() * 1024 * 1024)
    }

    /// Effective Kameo remote messaging size limit in **bytes**.
    ///
    /// The envelope must accommodate a single large record plus serialization
    /// overhead (JSON framing, field names, routing metadata).  We add 25 %
    /// headroom on top of the configured record size.
    pub fn effective_remote_message_size_bytes(&self) -> usize {
        // max_record_size_mb converted to bytes + 25 % overhead
        let base = self.limits.max_record_size_mb * 1024 * 1024;
        base + base / 4
    }

    /// Effective HTTP request timeout in seconds.
    ///
    /// Written, it is honoured — any value, including one equal to a default. Unset, it scales
    /// with record size: `max(60, max_record_size_mb / 10)`, because a node that accepts a
    /// 2 GB record has to allow time to receive one.
    ///
    /// The floor in that formula is also what makes a written value sound or not:
    /// `max_record_size_mb / 10` is the time a maximum-size record needs at the ~10 MB/s the
    /// derivation assumes, so a timeout under it means the configured record size can never be
    /// received. [`Self::timeout_floor_secs`] computes it and `validate` warns on it; the
    /// value is still honoured, because a search-only node that wants a short timeout is
    /// entitled to one.
    pub fn effective_request_timeout_secs(&self) -> u64 {
        self.network
            .http
            .request_timeout_secs
            .unwrap_or_else(|| self.timeout_floor_secs().max(60))
    }

    /// Seconds a maximum-size record needs on the wire, at the ~10 MB/s the derived timeout
    /// assumes. The lower bound a written timeout is measured against, and the variable part
    /// of the derived one.
    pub fn timeout_floor_secs(&self) -> u64 {
        (self.limits.max_record_size_mb as u64) / 10
    }

    /// Effective Kameo remote messaging timeout in seconds.
    ///
    /// Unset, it follows the HTTP timeout, so that a forwarded request is not cut short before
    /// the origin request it is serving has given up. Every consumer of a remote deadline must
    /// come through here rather than read the field: `RouterActor` read the raw field and so
    /// forwarded with 30 s under a 60 s HTTP timeout, which is the bug this accessor exists to
    /// prevent.
    pub fn effective_remote_timeout_secs(&self) -> u64 {
        self.network
            .cluster
            .messaging
            .request_timeout_secs
            .unwrap_or_else(|| self.effective_request_timeout_secs())
    }

    /// Load configuration from every source, in this order of precedence:
    ///
    /// 1. Command-line arguments (`--http-port 9999`) — highest
    /// 2. Environment variables (`CAMEODB_HTTP_PORT=9999`)
    /// 3. Configuration file (`--config <path>`, `CAMEODB_CONFIG`, or the search list in
    ///    [`CameoDbConfig::load_from_file`])
    /// 4. Defaults — lowest
    ///
    /// The same order picks the config file itself: `--config` wins over `CAMEODB_CONFIG`.
    /// Every overridable setting has both a flag and an environment variable, defined once as
    /// a pair in [`OVERRIDES`], so the two layers can never drift apart.
    ///
    /// Node startup does the same in two steps, [`Self::load_unvalidated`] then
    /// [`Self::validate`], to open its log file in between.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "node startup loads and validates in two steps")
    )]
    pub fn load_with_cli(cli: &CliOverrides) -> Result<Self> {
        let config = Self::load_unvalidated(cli)?;
        config.validate()?;
        Ok(config)
    }

    /// Resolve the configuration from all sources without validating it.
    ///
    /// For tooling that needs to *report* on an invalid config — `check-config` has to show
    /// which rules a bad file breaks, which it cannot do if loading refuses to hand it over —
    /// and for node startup, which opens its log file from `[logging]` before it calls
    /// [`Self::validate`], so that a refusal is logged there. Startup never runs on a config
    /// that has not passed it.
    pub fn load_unvalidated(cli: &CliOverrides) -> Result<Self> {
        // Start with defaults
        let mut config = Self::default();

        // Layer the config file on top, if there is one
        match Self::load_from_file(cli.config_path.as_deref()) {
            // The file is already a complete config — every field it omits arrived at
            // its serde default inside the parse — so layering is replacement, not merge.
            Ok(file_config) => config = file_config,
            // Only a *missing* file from the implicit search list is survivable. A file the
            // operator explicitly named, or one that exists but does not parse, is an error:
            // booting on defaults because a config was unreadable is how a node quietly comes
            // up on the wrong port with the wrong data directory.
            Err(e) => match e.downcast_ref::<ConfigError>() {
                Some(ConfigError::FileNotFound { .. }) if !cli.has_explicit_config_path() => {
                    info!("No configuration file found; using defaults, environment and flags");
                }
                _ => return Err(e),
            },
        }

        // Apply environment then command-line overrides — command line last, so it wins.
        config = Self::apply_overrides(config, cli)?;

        // Normalize storage paths for deterministic behavior
        config.storage.normalize_paths();

        Ok(config)
    }

    /// The one place "which file does this invocation read" is answered.
    ///
    /// An explicit `--config`/`CAMEODB_CONFIG` wins and is returned even if unreadable — a
    /// named file that cannot be read is an error the caller raises, never a reason to try a
    /// different one. Otherwise the first readable entry of [`IMPLICIT_CONFIG_PATHS`], or
    /// `None` for a node configured by environment and flags alone.
    ///
    /// Key reload pins the answer this returns at startup: the file this node booted on is
    /// the file it reloads, and the implicit list is never re-walked — a `cameodb.toml`
    /// dropped into the working directory after boot must not become this node's
    /// configuration.
    pub fn resolve_config_path(cli_path: Option<&str>) -> Option<PathBuf> {
        let env_path = std::env::var("CAMEODB_CONFIG").ok();
        if let Some(path) = cli_path.or(env_path.as_deref()) {
            return Some(PathBuf::from(path));
        }
        IMPLICIT_CONFIG_PATHS
            .iter()
            .find(|path| fs::read_to_string(path).is_ok())
            .map(PathBuf::from)
    }

    /// Read and parse one config file. The "📄 Loading" line sits between the read and the
    /// parse, as startup has always done, so which file was picked is logged before any
    /// complaint about its contents.
    fn load_config_file(path: &std::path::Path) -> Result<Self> {
        Self::load_config_file_with(path, None)
    }

    /// [`Self::load_config_file`], with an included file read as `planned` has it.
    fn load_config_file_with(
        path: &std::path::Path,
        planned: Option<PlannedFile<'_>>,
    ) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file: {}", path.display()))?;
        info!("📄 Loading configuration from: {}", path.display());
        let mut config = Self::parse_config_content(&content, &path.to_string_lossy())
            .with_context(|| format!("Failed to parse config file: {}", path.display()))?;
        config.apply_includes(path, planned)?;
        Ok(config)
    }

    /// Load configuration from a YAML or TOML file.
    ///
    /// `cli_path` is the `--config` argument; it takes precedence over `CAMEODB_CONFIG`, per
    /// the precedence documented on [`CameoDbConfig::load_with_cli`]. When both are set and
    /// disagree, the losing one is logged rather than silently ignored. If either is set, the
    /// implicit search list is skipped entirely — an operator who named a file gets that file
    /// or an error, never a different one.
    pub fn load_from_file(cli_path: Option<&str>) -> Result<Self> {
        let env_path = std::env::var("CAMEODB_CONFIG").ok();

        if let (Some(env_path), Some(cli_path)) = (env_path.as_deref(), cli_path)
            && env_path != cli_path
        {
            info!(
                "--config {} overrides CAMEODB_CONFIG={} (command line has higher precedence)",
                cli_path, env_path
            );
        }

        let Some(path) = Self::resolve_config_path(cli_path) else {
            return Err(ConfigError::FileNotFound {
                path: IMPLICIT_CONFIG_PATHS.join(", "),
            }
            .into());
        };
        Self::load_config_file(&path)
    }

    /// Re-resolve the configuration for a live reload, against the file this node booted
    /// from.
    ///
    /// `source` is what [`Self::resolve_config_path`] settled on at startup, pinned: the
    /// implicit search list is not re-walked, so a file appearing in it after boot cannot
    /// become this node's configuration, and a deleted `source` is an error rather than a
    /// silent slide onto defaults. `None` means no file was ever in play — the reload is
    /// then environment and flags over defaults, which is still worth running: it is the
    /// path an `CAMEODB_API_KEY_HASH`-only deployment reloads through.
    ///
    /// Everything startup did, redone — file, then environment, then command line (which is
    /// how an `--api-key-hash` override survives the file being re-read), then the full
    /// [`Self::validate`]. A config this node would refuse to boot with is a config it
    /// refuses to adopt.
    ///
    /// With `planned`, an included file is read as the change about to be made to it would leave
    /// it: whether the node could load what is about to be written, asked before it is.
    pub fn reload(
        cli: &CliOverrides,
        source: Option<&std::path::Path>,
        planned: Option<PlannedFile<'_>>,
    ) -> Result<Self> {
        let mut config = match source {
            Some(path) => Self::load_config_file_with(path, planned)?,
            None => Self::default(),
        };
        config = Self::apply_overrides(config, cli)?;
        config.storage.normalize_paths();
        config.validate()?;
        Ok(config)
    }

    /// Parse configuration content based on file extension.
    ///
    /// Files are partial by design (see [`CameoDbConfig`]), which means a misspelled key is
    /// indistinguishable from an omitted one — it silently leaves the default in place. So
    /// every key that survived parsing without landing anywhere is reported.
    fn parse_config_content(content: &str, path: &str) -> Result<Self> {
        let mut config: Self = if path.ends_with(".toml") {
            toml::from_str(content).with_context(|| "Failed to parse TOML configuration")?
        } else if path.ends_with(".yaml") || path.ends_with(".yml") {
            serde_saphyr::from_str(content).with_context(|| "Failed to parse YAML configuration")?
        } else {
            // Try TOML first, then YAML
            toml::from_str(content)
                .or_else(|_| serde_saphyr::from_str(content))
                .with_context(|| "Failed to parse configuration (tried TOML and YAML)")?
        };

        config.refuse_old_settings(path)?;

        let removed = removed_settings(content);
        for key in unrecognized_keys(content) {
            if !removed.iter().any(|(name, _)| *name == key) {
                warn!("Ignoring unknown setting in {}: {}", path, key);
            }
        }
        for (name, why) in removed {
            warn!("Ignoring a setting that is gone in {path}: {name}: {why}");
            config.ignored_settings.push(format!("{name}: {why}"));
        }

        Ok(config)
    }

    /// Refuse a file that still sets any of the four ceilings under the name it had before
    /// `[limits]`, naming where each one went.
    ///
    /// The old names were read, with a warning, from 0.3.3 until 0.4.0. Refused rather than
    /// left to the unknown-key report, which is a line in the log and a node that starts: a
    /// memory limit or a record ceiling back at its default is not a node the operator
    /// configured, and the first sign of it would be the writes it refuses. All of them are
    /// named at once, so one edit fixes the file.
    ///
    /// [`REMOVED_SETTINGS`] are not refused: the node runs without them as it did with them.
    fn refuse_old_settings(&self, path: &str) -> Result<()> {
        let moved: Vec<String> = [
            (
                "max_record_size_mb",
                "max_record_size_mb",
                self.max_record_size_mb,
            ),
            (
                "network.http.max_body_size_mb",
                "max_body_size_mb",
                self.network.http.max_body_size_mb,
            ),
            (
                "search.total_memory_limit_mb",
                "total_memory_limit_mb",
                self.search.total_memory_limit_mb,
            ),
            (
                "security.limits.max_response_bytes",
                "max_response_bytes",
                self.security.limits.max_response_bytes,
            ),
        ]
        .into_iter()
        .filter_map(|(old, new, value)| Some((old, new, value?)))
        .map(|(old, new, value)| format!("{old} is now {new} = {value} under [limits]"))
        .collect();

        if moved.is_empty() {
            return Ok(());
        }
        Err(ConfigError::OldSettings {
            message: format!(
                "{path}: {}. The old names are no longer read; move them and start again.",
                moved.join("; ")
            ),
        }
        .into())
    }

    /// The settings this node was given that are gone, one a line, or `None` without any.
    ///
    /// For the console, where startup and `check-config` print it: the log has only errors by
    /// default, and whoever set a disk threshold has to learn that the node does not watch the disk.
    pub fn ignored_settings_report(&self) -> Option<String> {
        if self.ignored_settings.is_empty() {
            return None;
        }
        Some(format!(
            "Ignored: settings that are gone, and never did anything. Their lines can be \
             deleted.\n  - {}\n",
            self.ignored_settings.join("\n  - ")
        ))
    }

    /// Apply the environment and then the command line over `config`.
    ///
    /// Both layers walk the same [`OVERRIDES`] table and hand the same raw string to the same
    /// setter, so a flag and its environment variable cannot disagree about what a value
    /// means. The command line is applied second and therefore wins.
    fn apply_overrides(mut config: Self, cli: &CliOverrides) -> Result<Self> {
        let zone = [
            (REMOVED_FLAG, cli.removed_flag),
            (REMOVED_ENV, cli.env_var(REMOVED_ENV).is_some()),
        ];
        for (name, _) in zone.iter().filter(|(_, given)| *given) {
            config.ignored_settings.push(format!("{name}: {NO_ZONES}"));
        }

        for entry in OVERRIDES {
            if let Some(value) = cli.env_var(entry.env) {
                (entry.apply)(&mut config, &value)
                    .with_context(|| format!("Invalid {}: {value:?}", entry.env))?;
            }

            if let Some(value) = cli.value_for(entry.flag) {
                (entry.apply)(&mut config, value)
                    .with_context(|| format!("Invalid {}: {value:?}", entry.flag))?;
            }
        }

        Ok(config)
    }

    /// Validate the configuration for consistency and constraints
    pub fn validate(&self) -> Result<()> {
        self.validate_security()?;
        self.validate_mcp()?;
        self.validate_network()?;
        self.validate_storage()?;
        self.validate_memory()?;
        self.validate_logging()?;

        // A trail configured into uselessness — a zero-length buffer, a zero-slot queue —
        // is caught here rather than discovered empty during the incident it was turned on
        // for.
        self.security
            .audit
            .validate()
            .map_err(|message| ConfigError::SecurityConfig { message })?;
        self.security
            .oauth
            .validate(self.security.enabled, self.mcp.enabled)
            .map_err(|message| ConfigError::SecurityConfig { message })?;

        // Posture rules run last: the checks above establish that individual values are
        // usable, and this decides whether the combination is allowed where this node sits.
        self.check_posture()?;

        for scope in self.security.scopes_matching_nothing() {
            warn!("{scope}");
        }

        Ok(())
    }

    /// Which web pages this node serves: for each what its `enabled` says, or else yes unless the
    /// node is declared reachable from an untrusted network, where nothing is served by default
    /// that a client does not need.
    pub fn pages(&self) -> Pages {
        let otherwise = self.node.profile != Some(crate::posture::Profile::External);
        Pages {
            studio: self.studio.enabled.unwrap_or(otherwise),
            console: self.console.enabled.unwrap_or(otherwise),
        }
    }

    fn validate_logging(&self) -> Result<()> {
        let invalid = |message: String| ConfigError::LoggingConfig { message };
        if self.logging.directory.is_some() && self.logging.max_files == 0 {
            return Err(invalid(
                "logging.max_files is 0, which would delete every log file as it is \
                 written; keep at least 1 day"
                    .to_string(),
            )
            .into());
        }
        if let Some(level) = &self.logging.level {
            tracing_subscriber::EnvFilter::try_new(level).map_err(|e| {
                invalid(format!(
                    "logging.level {level:?} is not a filter like \"info\" or \
                     \"warn,storage=debug\": {e}"
                ))
            })?;
        }
        Ok(())
    }

    fn validate_security(&self) -> Result<()> {
        // A ceiling of zero would mean no search may return anything. Refused rather than read
        // as "no ceiling", because a bound whose zero inverts its meaning is a trap: an
        // operator who wants a high ceiling should write a high number.
        if self.security.limits.max_search_limit == 0 {
            return Err(ConfigError::SecurityConfig {
                message: "security.limits.max_search_limit is 0, which would refuse every \
                          search; set the largest limit a search may ask for"
                    .to_string(),
            }
            .into());
        }

        // Nothing fits in zero bytes, and one hit always survives the trim — so a ceiling of
        // zero would not refuse a response, it would just describe every response as truncated.
        if self.limits.max_response_bytes == Some(0) {
            return Err(ConfigError::SecurityConfig {
                message: "limits.max_response_bytes is 0, which would report every response as \
                          truncated; set the largest response a search may return"
                    .to_string(),
            }
            .into());
        }

        // A default of zero is refused, as the ceiling's is, rather than changed: a search that
        // names no limit would otherwise run with a number the operator did not write.
        if self.search.default_search_limit == 0 {
            return Err(ConfigError::SecurityConfig {
                message: "search.default_search_limit is 0, which would leave a search that \
                          names no limit with no page to fill; set the number of hits such a \
                          search returns"
                    .to_string(),
            }
            .into());
        }

        // A default above the ceiling contradicts itself, and the contradiction is invisible
        // from the caller's side: a search naming no limit is filled in with the default, and
        // would then run past the bound the MCP tools advertise. Refused rather than clamped,
        // so that the number an operator wrote is the number that runs — or startup says why
        // not.
        if self.search.default_search_limit > self.security.limits.max_search_limit {
            return Err(ConfigError::SecurityConfig {
                message: format!(
                    "search.default_search_limit ({}) is above \
                     security.limits.max_search_limit ({}); a search that names no limit \
                     would exceed the ceiling the MCP tools advertise",
                    self.search.default_search_limit, self.security.limits.max_search_limit
                ),
            }
            .into());
        }

        // The array bound follows the hit bound exactly: zero would empty every array of every
        // hit rather than mean "no ceiling", and a default above the ceiling would fill a request
        // that names none with a number the ceiling refuses.
        if self.security.limits.max_array_limit == 0 {
            return Err(ConfigError::SecurityConfig {
                message: "security.limits.max_array_limit is 0, which would empty every array \
                          in every hit; set the most elements of each array a search may ask for"
                    .to_string(),
            }
            .into());
        }
        if self.search.default_array_limit > self.security.limits.max_array_limit {
            return Err(ConfigError::SecurityConfig {
                message: format!(
                    "search.default_array_limit ({}) is above \
                     security.limits.max_array_limit ({}); a search that names no array \
                     would exceed the ceiling every surface enforces",
                    self.search.default_array_limit, self.security.limits.max_array_limit
                ),
            }
            .into());
        }

        // A fan-out of zero would refuse every federated search, and there is no reading of
        // "no bound" that is a number — the same trap as `max_search_limit` above.
        if self.security.limits.max_federated_indexes == 0 {
            return Err(ConfigError::SecurityConfig {
                message: "security.limits.max_federated_indexes is 0, which would refuse every \
                          federated search; set the most indexes one search may name"
                    .to_string(),
            }
            .into());
        }

        Ok(())
    }

    fn validate_mcp(&self) -> Result<()> {
        // A timeout of zero expires a session before its next request can arrive, so every
        // call after `initialize` would be answered 404. Refused rather than read as "never
        // expire", which is what an operator wanting a long-lived session should write as a
        // long number.
        if self.mcp.session_idle_timeout_secs == 0 {
            return Err(ConfigError::McpConfig {
                message: "mcp.session_idle_timeout_secs is 0, which would expire every session \
                          before its next request; set how long a client may pause"
                    .to_string(),
            }
            .into());
        }

        // Zero sessions means `initialize` mints one and immediately evicts it.
        if self.mcp.max_sessions == 0 {
            return Err(ConfigError::McpConfig {
                message: "mcp.max_sessions is 0, which would evict every session as it is \
                          created; set how many concurrent MCP clients this node will hold"
                    .to_string(),
            }
            .into());
        }

        // A keep-alive of zero writes to every open stream as fast as the runtime will let it.
        if self.mcp.sse_keepalive_secs == 0 {
            return Err(ConfigError::McpConfig {
                message: "mcp.sse_keepalive_secs is 0, which would write to every open stream \
                          continuously; set how often an idle stream is kept alive"
                    .to_string(),
            }
            .into());
        }

        // Zero in flight means every legacy request is refused the moment it arrives — the
        // transport would accept the session and then refuse the work forever.
        if self.mcp.max_in_flight_per_session == 0 {
            return Err(ConfigError::McpConfig {
                message: "mcp.max_in_flight_per_session is 0, which would refuse every request \
                          on a session; set how many in-flight requests one session may hold"
                    .to_string(),
            }
            .into());
        }

        // Zero would refuse every description, and could as easily be meant as "no limit".
        // Neither is guessed at.
        for (name, limit) in [
            (
                "max_index_description_chars",
                self.mcp.max_index_description_chars,
            ),
            (
                "max_field_description_chars",
                self.mcp.max_field_description_chars,
            ),
        ] {
            if limit == 0 {
                return Err(ConfigError::McpConfig {
                    message: format!(
                        "mcp.{name} is 0, which would refuse every description; set the most \
                         characters one may have"
                    ),
                }
                .into());
            }
        }

        // A keep-alive that fires less often than a session expires cannot hold one open: the
        // stream would be swept between two writes. Refused because the two settings look
        // independent and are not — an operator who shortened the timeout for a reason should
        // hear that this is the number that now decides it.
        if self.mcp.sse_keepalive_secs >= self.mcp.session_idle_timeout_secs {
            return Err(ConfigError::McpConfig {
                message: format!(
                    "mcp.sse_keepalive_secs ({}) is not below mcp.session_idle_timeout_secs \
                     ({}); a stream written to less often than its session expires cannot keep \
                     that session open",
                    self.mcp.sse_keepalive_secs, self.mcp.session_idle_timeout_secs
                ),
            }
            .into());
        }

        Ok(())
    }

    fn validate_network(&self) -> Result<()> {
        if self.network.http.port == 0 {
            return Err(ConfigError::NetworkConfig {
                message: "HTTP port cannot be 0".to_string(),
            }
            .into());
        }

        if self.network.http.request_timeout_secs == Some(0) {
            return Err(ConfigError::NetworkConfig {
                message: "Request timeout must be positive".to_string(),
            }
            .into());
        }

        if self.network.cluster.messaging.request_timeout_secs == Some(0) {
            return Err(ConfigError::NetworkConfig {
                message: "Cluster messaging request timeout must be positive".to_string(),
            }
            .into());
        }

        // A written timeout is honoured whatever it says, but one below the time a
        // maximum-size record needs on the wire means `max_record_size_mb` describes a record
        // this node will never finish receiving. Warn rather than refuse: a short timeout is a
        // reasonable choice on a node that serves searches and accepts no large writes, and
        // refusing would make that node unconfigurable.
        let floor = self.timeout_floor_secs();
        if let Some(written) = self.network.http.request_timeout_secs
            && written < floor
        {
            warn!(
                "network.http.request_timeout_secs is {written}s, below the {floor}s a \
                 {}MB record needs to arrive. Honouring {written}s — writes near the record \
                 limit will time out. Raise the timeout or lower limits.max_record_size_mb.",
                self.limits.max_record_size_mb
            );
        }

        // The remote deadline serves an HTTP request that has its own. Shorter, a forwarded
        // ask is abandoned while the client is still waiting, turning a slow cross-node read
        // into an error the origin had time to avoid.
        let remote = self.effective_remote_timeout_secs();
        let http = self.effective_request_timeout_secs();
        if remote < http {
            warn!(
                "network.cluster.messaging.request_timeout_secs resolves to {remote}s, under \
                 the {http}s HTTP timeout: a forwarded request gives up while its client is \
                 still waiting."
            );
        }

        // Validate TLS configuration
        if self.network.http.tls.enabled {
            if self.network.http.tls.cert_file.is_none() {
                return Err(ConfigError::NetworkConfig {
                    message: "TLS enabled but cert_file not configured".to_string(),
                }
                .into());
            }
            if self.network.http.tls.key_file.is_none() {
                return Err(ConfigError::NetworkConfig {
                    message: "TLS enabled but key_file not configured".to_string(),
                }
                .into());
            }

            // Validate TLS files exist
            if let Some(cert_file) = &self.network.http.tls.cert_file
                && !cert_file.exists()
            {
                return Err(ConfigError::NetworkConfig {
                    message: format!("TLS certificate file not found: {}", cert_file.display()),
                }
                .into());
            }
            if let Some(key_file) = &self.network.http.tls.key_file
                && !key_file.exists()
            {
                return Err(ConfigError::NetworkConfig {
                    message: format!("TLS key file not found: {}", key_file.display()),
                }
                .into());
            }
        }

        // Validate record size limit
        if self.limits.max_record_size_mb == 0 {
            return Err(ConfigError::NetworkConfig {
                message: "limits.max_record_size_mb must be positive".to_string(),
            }
            .into());
        }

        // Validate concurrency limit
        if self.network.http.max_concurrent_requests == 0 {
            return Err(ConfigError::NetworkConfig {
                message: "max_concurrent_requests must be positive".to_string(),
            }
            .into());
        }

        // Validate CORS origins. An unparseable origin would otherwise be dropped
        // silently when building the CORS layer, turning a typo into deny-all.
        let cors_origins = &self.network.http.cors_allowed_origins;
        if cors_origins.iter().any(|o| o == "*") && cors_origins.len() > 1 {
            return Err(ConfigError::NetworkConfig {
                message: "cors_allowed_origins cannot mix \"*\" with specific origins".to_string(),
            }
            .into());
        }
        for origin in cors_origins {
            if origin == "*" {
                continue;
            }
            if origin.parse::<axum::http::HeaderValue>().is_err() {
                return Err(ConfigError::NetworkConfig {
                    message: format!("invalid CORS origin '{}': not a valid header value", origin),
                }
                .into());
            }
            if !origin.starts_with("http://") && !origin.starts_with("https://") {
                return Err(ConfigError::NetworkConfig {
                    message: format!(
                        "invalid CORS origin '{}': must include scheme (http:// or https://)",
                        origin
                    ),
                }
                .into());
            }
        }

        // A host with a scheme or a port in it would match nothing, and the node would refuse the
        // very name the operator listed.
        for host in &self.network.http.allowed_hosts {
            let is_name = !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
            if host != "*" && !is_name {
                return Err(ConfigError::NetworkConfig {
                    message: format!(
                        "invalid allowed_hosts entry '{host}': write the host name alone, such as \
                         \"db.example.com\", with no scheme, port or wildcard (\"*\" alone is \
                         any name)"
                    ),
                }
                .into());
            }
        }

        // Validate the cluster PSK by loading it through exactly the same path the swarm
        // will use at startup. Re-implementing the format check here is what previously
        // left three copies of the same rules free to drift apart.
        self.network
            .cluster
            .load_psk()
            .map_err(|e| ConfigError::NetworkConfig {
                message: e.to_string(),
            })?;

        // pnet only wraps TCP, so enabling a PSK silently drops QUIC support. An address
        // that can never be used should fail here rather than as a dial error at runtime.
        if self.network.cluster.psk.is_some() || self.network.cluster.psk_file.is_some() {
            let quic_addrs: Vec<&String> = self
                .network
                .cluster
                .listen_addrs
                .iter()
                .chain(self.network.cluster.seed_nodes.iter())
                .filter(|a| a.contains("/quic"))
                .collect();
            if !quic_addrs.is_empty() {
                return Err(ConfigError::NetworkConfig {
                    message: format!(
                        "cluster PSK is set, which disables QUIC (pnet wraps TCP only), but these \
                         addresses use QUIC: {:?}. Use /tcp/ addresses or remove the PSK",
                        quic_addrs
                    ),
                }
                .into());
            }
        }

        Ok(())
    }

    fn validate_storage(&self) -> Result<()> {
        if self.storage.data_paths.is_empty() {
            return Err(ConfigError::StorageConfig {
                message: "At least one data path must be specified".to_string(),
            }
            .into());
        }

        // At 1 or above no segment could ever pass it, which reads as on and is off; a negative
        // value or NaN means nothing at all.
        if !(0.0..1.0).contains(&self.search.reclaim_deleted_ratio) {
            return Err(ConfigError::StorageConfig {
                message: format!(
                    "[search] reclaim_deleted_ratio must be at least 0 (off) and below 1, got {}",
                    self.search.reclaim_deleted_ratio
                ),
            }
            .into());
        }

        // A warning rather than a refusal: either order commits everything eventually. Inverted,
        // the idle commit fires inside every interval and does the batching the interval is for,
        // which costs throughput and is almost certainly not what the operator meant.
        let idle_ms = self.search.supervisor_timeout_secs.saturating_mul(1000);
        if self.search.commit_interval_ms > 0 && idle_ms < self.search.commit_interval_ms {
            warn!(
                supervisor_timeout_secs = self.search.supervisor_timeout_secs,
                commit_interval_ms = self.search.commit_interval_ms,
                "The idle commit is shorter than the commit interval, so it will commit inside \
                 every interval; set supervisor_timeout_secs at or above the interval"
            );
        }

        Ok(())
    }

    fn validate_memory(&self) -> Result<()> {
        if self.search.indexer_memory_min_mb < 16 {
            return Err(ConfigError::MemoryConfig {
                message: "Indexer memory minimum cannot be less than 16MB".to_string(),
            }
            .into());
        }

        if self.search.indexer_memory_max_mb > 4096 {
            return Err(ConfigError::MemoryConfig {
                message: "Indexer memory maximum cannot exceed 4096MB".to_string(),
            }
            .into());
        }

        if self.search.indexer_memory_min_mb >= self.search.indexer_memory_max_mb {
            return Err(ConfigError::MemoryConfig {
                message: "Indexer memory minimum must be less than maximum".to_string(),
            }
            .into());
        }

        if self.search.memory_pressure_threshold_percent > 100 {
            return Err(ConfigError::MemoryConfig {
                message: "Memory pressure threshold must be between 0 and 100 percent".to_string(),
            }
            .into());
        }

        if self.limits.total_memory_limit_mb < self.search.indexer_memory_max_mb {
            return Err(ConfigError::MemoryConfig {
                message: "Total memory limit must be at least as large as max indexer memory"
                    .to_string(),
            }
            .into());
        }

        Ok(())
    }

    /// Evaluate the security posture and reject a config that contradicts its profile.
    ///
    /// Warnings are logged rather than returned — they describe accepted risk, and a
    /// posture that blocked on every one of them would just teach operators to pick a
    /// weaker profile.
    pub fn check_posture(&self) -> Result<crate::posture::Posture> {
        let posture = crate::posture::evaluate(self)
            .map_err(|message| ConfigError::NetworkConfig { message })?;

        for check in posture.warnings() {
            warn!(
                profile = %posture.profile,
                rule = check.rule,
                "posture: {}",
                check.outcome.message()
            );
        }

        let failures: Vec<String> = posture
            .failures()
            .map(|c| format!("[{}] {}", c.rule, c.outcome.message()))
            .collect();
        if !failures.is_empty() {
            return Err(ConfigError::NetworkConfig {
                message: format!(
                    "security profile '{}' rejected this configuration:\n  - {}",
                    posture.profile,
                    failures.join("\n  - ")
                ),
            }
            .into());
        }

        Ok(posture)
    }

    /// A configuration file for `profile`: every setting at its default, and what the profile
    /// requires filled in, so a node starts on it once the files it names exist.
    ///
    /// Serialized from the settings themselves, so it cannot fall behind them. What only the
    /// operator has — a key's digest, a certificate — is named by path, and listed at the top.
    pub fn generate_sample_config(profile: crate::posture::Profile) -> Result<String> {
        use crate::posture::Profile;

        let dir = if cfg!(windows) {
            r"C:\ProgramData\CameoDB"
        } else {
            "/etc/cameodb"
        };
        let in_dir = |parts: &[&str]| parts.iter().fold(PathBuf::from(dir), |p, x| p.join(x));

        let mut config = Self::default();
        config.node.profile = Some(profile);
        // What the profile decides when nothing is written, written where an operator looks.
        let pages = config.pages();
        config.studio.enabled = Some(pages.studio);
        config.console.enabled = Some(pages.console);
        let mut needs = Vec::new();
        if profile != Profile::Local {
            let http = &mut config.network.http;
            http.bind_address = "0.0.0.0".to_string();
            // Bodies in flight are held in memory: this many of them fill the default budget.
            http.max_concurrent_requests = 16;

            let digest = in_dir(&["keys", "admin.hash"]);
            needs.push(format!(
                "an API key: cameodb keygen --role admin --label admin --hash-out {} --key-out admin.key",
                digest.display()
            ));
            config.security.enabled = true;
            config.security.api_keys = vec![crate::auth::ApiKeyConfig {
                key_hash_file: Some(digest),
                role: Some(crate::auth::Role::Admin),
                label: Some("admin".to_string()),
                ..Default::default()
            }];

            // The packaged configurations' rates: half of what an 8-core node serves.
            let limits = &mut config.security.limits;
            limits.tool_calls_per_minute = 36_000;
            limits.tool_call_burst = 6_000;
            limits.write_documents_per_minute = 7_200_000;
            limits.write_burst = 480_000;
        }
        if profile == Profile::External {
            let (cert, key) = (
                in_dir(&["certs", "cert.pem"]),
                in_dir(&["certs", "key.pem"]),
            );
            needs.push(format!(
                "a TLS certificate and its key: {} and {}",
                cert.display(),
                key.display()
            ));
            let tls = &mut config.network.http.tls;
            tls.enabled = true;
            tls.cert_file = Some(cert);
            tls.key_file = Some(key);
            config.network.http.admin_enabled = false;

            // In a file: the copy in memory is read through /_admin/audit, which is off here.
            let trail = if cfg!(windows) {
                in_dir(&["logs", "audit.jsonl"])
            } else {
                PathBuf::from("/var/log/cameodb/audit.jsonl")
            };
            needs.push(format!(
                "a folder the node can write its audit trail in: {}",
                trail.parent().unwrap_or(&trail).display()
            ));
            config.security.audit.enabled = true;
            config.security.audit.file = Some(trail);
        }

        let body = toml::to_string_pretty(&config)
            .with_context(|| "Failed to serialize sample configuration")?;

        let mut out = format!(
            "# CameoDB configuration for the '{profile}' profile, every setting at its default except\n\
             # what the profile requires. Check it with `cameodb check-config -c <this file>`.\n"
        );
        if profile == Profile::Local {
            out.push_str(
                "#\n# Reachable from this machine only. For a node other hosts reach:\n\
                 # `cameodb generate-config --profile internal`, or `external`.\n",
            );
        } else {
            out.push_str("#\n# The node starts once these exist:\n");
            for need in &needs {
                out.push_str(&format!("#   - {need}\n"));
            }
        }
        out.push('\n');
        for line in body.lines() {
            // The core count of the machine that ran this, which would cap a larger one.
            if line.starts_with("search_threads = ") {
                out.push_str("# search_threads = 8    # unset: the cores the node has\n");
                continue;
            }
            if line == "[network.http.tls]" && profile == Profile::Internal {
                out.push_str(
                    "# Without TLS every API key crosses the network in the clear. To enable it, set\n\
                     # enabled = true, cert_file and key_file.\n",
                );
            }
            if line == "[network.cluster]" {
                out.push_str(
                    "# A cluster needs one pre-shared key on every node: `openssl rand -hex 32` into a file\n\
                     # named here as psk_file. Required unless the profile is local.\n",
                );
            }
            if line.starts_with("max_index_description_chars = ") {
                out.push_str(
                    "# Longest description an index and a field may be given, in characters: what an agent\n\
                     # chooses them by. Raise them where the data needs more explained.\n",
                );
            }
            out.push_str(line);
            out.push('\n');
        }
        Ok(out)
    }
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            bind_address: default_http_bind_address(),
            port: default_http_port(),
            request_timeout_secs: None,
            max_concurrent_requests: default_http_max_concurrent_requests(),
            cors_allowed_origins: default_cors_allowed_origins(),
            allowed_hosts: Vec::new(),
            admin_enabled: default_admin_enabled(),
            tls: TlsConfig::default(),
            max_body_size_mb: None,
        }
    }
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            label: default_node_label_opt(),
            profile: None,
        }
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            data_paths: vec![PathBuf::from("./data/cameodb")],
            wal_sync: default_wal_sync(),
            quick_repair: default_quick_repair(),
            document_compression: Default::default(),
            default_batch_size: default_default_batch_size(),
            num_shards_init: default_num_shards_init(),
            max_shards_per_node: default_max_shards_per_node(),
            writer_core_affinity: default_writer_core_affinity(),
            shard_affine_dispatch: default_shard_affine_dispatch(),
            worker_core_affinity: default_worker_core_affinity(),
        }
    }
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            indexer_memory_min_mb: default_indexer_memory_min_mb(),
            indexer_memory_max_mb: default_indexer_memory_max_mb(),
            memory_pressure_threshold_percent: default_memory_pressure_threshold_percent(),
            search_threads: default_search_threads(),
            max_concurrent_shard_searches: default_max_concurrent_shard_searches(),
            max_concurrent_remote_searches: default_max_concurrent_remote_searches(),
            default_search_limit: default_search_limit(),
            default_array_limit: default_array_limit(),
            match_elements_first: default_match_elements_first(),
            delete_max_docs: default_delete_max_docs(),
            supervisor_timeout_secs: default_supervisor_timeout_secs(),
            commit_interval_ms: default_commit_interval_ms(),
            stream_batch_size: default_stream_batch_size(),
            indexer_num_threads: default_indexer_num_threads(),
            merge_num_threads: default_merge_num_threads(),
            reclaim_deleted_ratio: 0.0,
            grep_max_candidates: default_grep_max_candidates(),
            max_query_clauses: default_max_query_clauses(),
            total_memory_limit_mb: None,
        }
    }
}

impl Default for MessagingConfig {
    fn default() -> Self {
        Self {
            request_timeout_secs: None,
            remote_retry_attempts: default_remote_retry_attempts(),
            broadcast_timeout_secs: default_broadcast_timeout_secs(),
            broadcast_fanout_limit: default_broadcast_fanout_limit(),
        }
    }
}

/// A 32-byte cluster pre-shared key that cannot be printed or serialized by accident.
///
/// The key used to live in a plain `String` inside a `Debug + Serialize` struct, so any
/// future config dump, debug log, or admin endpoint would have leaked it. Wrapping it
/// makes the safe behaviour the default rather than something every call site has to
/// remember, and zeroizes the bytes on drop.
pub struct ClusterPsk([u8; 32]);

impl ClusterPsk {
    pub fn bytes(&self) -> [u8; 32] {
        self.0
    }

    /// Short, non-reversible identifier for logs, so two nodes can be confirmed to hold
    /// the same key without either of them printing it.
    pub fn fingerprint(&self) -> String {
        let digest = xxhash_rust::xxh3::xxh3_128(&self.0);
        format!("{:032x}", digest)[..16].to_string()
    }
}

impl fmt::Debug for ClusterPsk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ClusterPsk(<redacted:{}>)", self.fingerprint())
    }
}

impl Drop for ClusterPsk {
    fn drop(&mut self) {
        // Best-effort scrub. `zeroize` writes volatile, which the optimizer does not elide
        // the way it can a plain assignment to a soon-to-be-dead value.
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl ClusterConfig {
    /// Load, validate, and decode the cluster pre-shared key.
    ///
    /// The single place PSK format rules live: `validate()` calls this too, so a config
    /// that passes validation is exactly one that the swarm can start with.
    ///
    /// `psk` takes precedence over `psk_file`. Returns `None` when neither is configured.
    pub fn load_psk(&self) -> Result<Option<ClusterPsk>> {
        let hex_str = match (&self.psk, &self.psk_file) {
            (Some(psk), _) => psk.trim().to_string(),
            (None, Some(path)) => {
                if !path.exists() {
                    anyhow::bail!("cluster psk_file not found: {}", path.display());
                }
                Self::warn_if_psk_file_is_readable_by_others(path);
                std::fs::read_to_string(path)
                    .map_err(|e| {
                        anyhow::anyhow!("failed to read cluster psk_file {}: {}", path.display(), e)
                    })?
                    .trim()
                    .to_string()
            }
            (None, None) => return Ok(None),
        };

        if hex_str.len() != 64 || !hex_str.chars().all(|c| c.is_ascii_hexdigit()) {
            // Deliberately says nothing about the value itself — an error message is the
            // one place a malformed secret would otherwise end up in a log.
            anyhow::bail!(
                "cluster PSK must be exactly 64 hex characters (32 bytes); got {} character(s). \
                 Generate one with: openssl rand -hex 32",
                hex_str.len()
            );
        }

        let mut bytes = [0u8; 32];
        // 64 characters per the check above, so the pairs cover the string with no remainder.
        let (pairs, _) = hex_str.as_bytes().as_chunks::<2>();
        for (i, chunk) in pairs.iter().enumerate() {
            // Both bytes are ASCII hex digits per the check above, so this cannot fail.
            let hex = std::str::from_utf8(chunk).expect("ascii hex");
            bytes[i] = u8::from_str_radix(hex, 16).expect("validated hex digits");
        }

        Ok(Some(ClusterPsk(bytes)))
    }

    /// Warn when the key file is readable beyond its owner.
    ///
    /// A warning rather than an error: refusing to start over a permission bit would
    /// strand nodes on deployments where the file is managed by an orchestrator.
    #[cfg(unix)]
    fn warn_if_psk_file_is_readable_by_others(path: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mode = meta.permissions().mode() & 0o077;
            if mode != 0 {
                warn!(
                    path = %path.display(),
                    mode = format!("{:o}", meta.permissions().mode() & 0o777),
                    "cluster psk_file is readable by group or others; chmod 600 it"
                );
            }
        }
    }

    #[cfg(not(unix))]
    fn warn_if_psk_file_is_readable_by_others(_path: &std::path::Path) {}
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            enabled: default_cluster_enabled(),
            bind_address: default_cluster_bind_address(),
            cluster_port: default_cluster_port(),
            seed_nodes: Vec::new(),
            cluster_nodes: Vec::new(),
            cluster_name: default_cluster_name(),
            listen_addrs: Vec::new(),
            psk: None,
            psk_file: None,
            ping_interval_secs: default_ping_interval_secs(),
            ping_timeout_secs: default_ping_timeout_secs(),
            messaging: MessagingConfig::default(),
        }
    }
}

/// Every `#[serde(default = "...")]` name in this module resolves to one of these
/// functions — each exists only so serde can name it, so the macro writes each
/// constant exactly once.
macro_rules! config_defaults {
    ($($(#[$meta:meta])* $name:ident -> $ty:ty = $value:expr;)*) => {
        $(
            $(#[$meta])*
            fn $name() -> $ty {
                $value
            }
        )*
    };
}

config_defaults! {
    /// Loopback by default.
    ///
    /// Binding every interface out of the box put an unauthenticated read/write/delete API on
    /// the network the moment the binary ran. Reaching the node from other hosts is now a
    /// deliberate act — set `bind_address` and declare a `profile` to go with it.
    default_http_bind_address -> String = "127.0.0.1".to_string();
    default_http_port -> u16 = 9480;
    default_mcp_enabled -> bool = true;
    /// Thirty minutes. See [`McpConfig::session_idle_timeout_secs`] for why it is not five.
    default_session_idle_timeout_secs -> u64 = 1800;
    default_max_sessions -> usize = 1024;
    /// Fifteen seconds, which is under every idle-read timeout common in front of a node: 30 s on
    /// nginx by default, 60 s on an AWS ALB.
    default_sse_keepalive_secs -> u64 = 15;
    default_legacy_sse_enabled -> bool = true;
    /// Thirty-two — see [`McpConfig::max_in_flight_per_session`].
    default_max_in_flight_per_session -> usize = 32;
    default_max_record_size_mb -> usize = 64;
    default_http_max_concurrent_requests -> usize = 128;
    default_admin_enabled -> bool = true;
    /// No cross-origin browser access by default.
    ///
    /// CORS governs browsers and nothing else, so an empty list costs API and MCP clients
    /// nothing while removing the drive-by attack surface that `["*"]` handed to any web page
    /// the operator happened to visit — which mattered because no endpoint requires auth.
    default_cors_allowed_origins -> Vec<String> = Vec::new();
    default_node_label_opt -> Option<String> = Some("cameodb".to_string());
    default_wal_sync -> bool = true;
    default_quick_repair -> bool = true;
    default_default_batch_size -> usize = 1000;
    default_num_shards_init -> usize = 4;
    default_max_shards_per_node -> usize = 8;
    default_writer_core_affinity -> bool = true;
    default_shard_affine_dispatch -> bool = false;
    default_worker_core_affinity -> bool = false;
    default_indexer_memory_min_mb -> usize = 64;
    default_indexer_memory_max_mb -> usize = 512;
    default_total_memory_limit_mb -> usize = 2048;
    default_memory_pressure_threshold_percent -> u8 = 80;
    default_search_threads -> usize = std::thread::available_parallelism()
        .map(|cores| cores.get())
        .unwrap_or(8)
        .max(2);
    default_search_limit -> usize = 10;
    default_array_limit -> usize = cameodb_mcp::DEFAULT_ARRAY_LIMIT;
    default_match_elements_first -> bool = true;
    default_delete_max_docs -> usize = 100_000;
    default_indexer_num_threads -> usize = 1;
    default_merge_num_threads -> usize = 2;
    default_grep_max_candidates -> usize = storage::grep::DEFAULT_GREP_MAX_CANDIDATES;
    default_max_query_clauses -> usize = storage::DEFAULT_MAX_QUERY_CLAUSES;
    default_supervisor_timeout_secs -> u64 = 3;
    default_commit_interval_ms -> u64 = 2000;
    default_cluster_enabled -> bool = false;
    default_cluster_bind_address -> String = "0.0.0.0".to_string();
    default_cluster_port -> u16 = 9580;
    default_cluster_name -> String = "cameodb-cluster".to_string();
    default_remote_retry_attempts -> u8 = 2;
    default_broadcast_timeout_secs -> u64 = 5;
    default_broadcast_fanout_limit -> usize = 16;
    default_max_concurrent_shard_searches -> usize = 32;
    default_max_concurrent_remote_searches -> usize = 8;
    default_stream_batch_size -> usize = 400;
}
