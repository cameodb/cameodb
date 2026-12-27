//! The command-line and environment override layer: the flag table, `CliOverrides`,
//! and unknown-key reporting.

use super::*;
use anyhow::{Result, bail};

/// Whether a flag carries a value or is a bare switch.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlagKind {
    /// `--http-port 9480` or `--http-port=9480`.
    Value,
    /// `--cluster-enabled` (means `true`), or an explicit `--cluster-enabled=false`.
    Switch,
}

/// One setting that can be overridden after the config file is read.
///
/// Each entry ties a flag and an environment variable to a single setter, which is the point:
/// the two layers are declared together, so neither can be added, renamed or given different
/// parsing rules without the other. [`CameoDbConfig::apply_overrides`] walks this table, and
/// [`cli_help`] renders it into `--help`, so the flag list cannot go stale either.
pub(crate) struct Override {
    /// Long flag, including the leading dashes.
    pub(crate) flag: &'static str,
    /// Environment variable with the same effect.
    pub(crate) env: &'static str,
    pub(crate) kind: FlagKind,
    /// Value placeholder shown in `--help` (empty for switches).
    pub(crate) placeholder: &'static str,
    pub(crate) help: &'static str,
    /// Applies a raw string — from either layer — to the config.
    pub(crate) apply: fn(&mut CameoDbConfig, &str) -> Result<()>,
}

/// Read a switch, the same for a flag and its environment variable. Any other spelling is refused:
/// taken as false, `CAMEODB_SECURITY_ENABLED=on` turned authentication off.
fn parse_bool(raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => bail!("expected true or false (or 1/0, yes/no, on/off)"),
    }
}

/// Split a comma- or semicolon-separated list, dropping empty entries.
fn parse_list(raw: &str) -> Vec<String> {
    raw.split([',', ';'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect()
}

/// Every setting overridable from the command line or the environment.
#[rustfmt::skip]
pub(crate) const OVERRIDES: &[Override] = &[
    Override {
        flag: "--http-port", env: "CAMEODB_HTTP_PORT", kind: FlagKind::Value,
        placeholder: "<PORT>", help: "HTTP API listen port",
        apply: |c, v| { c.network.http.port = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--http-bind-address", env: "CAMEODB_HTTP_BIND_ADDRESS", kind: FlagKind::Value,
        placeholder: "<ADDR>", help: "HTTP API bind address",
        apply: |c, v| { c.network.http.bind_address = v.to_string(); Ok(()) },
    },
    Override {
        flag: "--max-record-size-mb", env: "CAMEODB_MAX_RECORD_SIZE_MB", kind: FlagKind::Value,
        placeholder: "<MB>", help: "Largest accepted record; derives body and message limits",
        apply: |c, v| { c.limits.max_record_size_mb = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--max-body-size-mb", env: "CAMEODB_MAX_BODY_SIZE_MB", kind: FlagKind::Value,
        placeholder: "<MB>", help: "HTTP body limit (defaults to derived from record size)",
        apply: |c, v| { c.limits.max_body_size_mb = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--max-open-indexes", env: "CAMEODB_MAX_OPEN_INDEXES", kind: FlagKind::Value,
        placeholder: "<N>", help: "Indexes held open at once (defaults to derived from memory budget)",
        apply: |c, v| { c.limits.max_open_indexes = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--max-index-description-chars", env: "CAMEODB_MAX_INDEX_DESCRIPTION_CHARS", kind: FlagKind::Value,
        placeholder: "<N>", help: "Longest description an index may be given, in characters (default: 512)",
        apply: |c, v| { c.mcp.max_index_description_chars = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--max-field-description-chars", env: "CAMEODB_MAX_FIELD_DESCRIPTION_CHARS", kind: FlagKind::Value,
        placeholder: "<N>", help: "Longest description a field may be given, in characters (default: 200)",
        apply: |c, v| { c.mcp.max_field_description_chars = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--max-concurrent-requests", env: "CAMEODB_MAX_CONCURRENT_REQUESTS", kind: FlagKind::Value,
        placeholder: "<N>", help: "Max concurrent in-flight HTTP requests (default: 128)",
        apply: |c, v| { c.network.http.max_concurrent_requests = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--request-timeout-secs", env: "CAMEODB_REQUEST_TIMEOUT_SECS", kind: FlagKind::Value,
        placeholder: "<SECS>", help: "HTTP request timeout (defaults to derived from record size)",
        apply: |c, v| { c.network.http.request_timeout_secs = Some(v.parse()?); Ok(()) },
    },
    Override {
        flag: "--data-paths", env: "CAMEODB_DATA_PATHS", kind: FlagKind::Value,
        placeholder: "<PATHS>", help: "Storage directories, separated as in PATH: ':', or ';' on Windows",
        // As PATH is split: on Windows a ':' is part of every drive letter.
        apply: |c, v| { c.storage.data_paths = std::env::split_paths(v).collect(); Ok(()) },
    },
    Override {
        flag: "--storage-wal-sync", env: "CAMEODB_STORAGE_WAL_SYNC", kind: FlagKind::Switch,
        placeholder: "", help: "fsync the WAL on every write",
        apply: |c, v| { c.storage.wal_sync = parse_bool(v)?; Ok(()) },
    },
    Override {
        flag: "--storage-quick-repair", env: "CAMEODB_STORAGE_QUICK_REPAIR", kind: FlagKind::Switch,
        placeholder: "", help: "Record allocator state per commit so a crash restart skips the redb repair (=false to disable)",
        apply: |c, v| { c.storage.quick_repair = parse_bool(v)?; Ok(()) },
    },
    Override {
        flag: "--storage-document-compression", env: "CAMEODB_STORAGE_DOCUMENT_COMPRESSION", kind: FlagKind::Value,
        placeholder: "<lz4|zstd>", help: "What stored documents are compressed with when written (default: lz4)",
        apply: |c, v| { c.storage.document_compression = v.parse().map_err(anyhow::Error::msg)?; Ok(()) },
    },
    Override {
        flag: "--storage-default-batch-size", env: "CAMEODB_STORAGE_DEFAULT_BATCH_SIZE", kind: FlagKind::Value,
        placeholder: "<N>", help: "Documents per write batch before an automatic commit",
        apply: |c, v| { c.storage.default_batch_size = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--indexer-memory-min-mb", env: "CAMEODB_INDEXER_MEMORY_MIN_MB", kind: FlagKind::Value,
        placeholder: "<MB>", help: "Lower bound on per-index writer memory",
        apply: |c, v| { c.search.indexer_memory_min_mb = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--indexer-memory-max-mb", env: "CAMEODB_INDEXER_MEMORY_MAX_MB", kind: FlagKind::Value,
        placeholder: "<MB>", help: "Upper bound on per-index writer memory",
        apply: |c, v| { c.search.indexer_memory_max_mb = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--total-memory-limit-mb", env: "CAMEODB_TOTAL_MEMORY_LIMIT_MB", kind: FlagKind::Value,
        placeholder: "<MB>", help: "Memory budget shared by all indices on this node",
        apply: |c, v| { c.limits.total_memory_limit_mb = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--memory-pressure-threshold-percent", env: "CAMEODB_MEMORY_PRESSURE_THRESHOLD_PERCENT", kind: FlagKind::Value,
        placeholder: "<PCT>", help: "Percent of the budget that counts as memory pressure",
        apply: |c, v| { c.search.memory_pressure_threshold_percent = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--default-search-limit", env: "CAMEODB_DEFAULT_SEARCH_LIMIT", kind: FlagKind::Value,
        placeholder: "<N>", help: "Hits returned when a query names no limit",
        apply: |c, v| { c.search.default_search_limit = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--default-array-limit", env: "CAMEODB_DEFAULT_ARRAY_LIMIT", kind: FlagKind::Value,
        placeholder: "<N>", help: "Elements kept of each array in a hit when a query names no array",
        apply: |c, v| { c.search.default_array_limit = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--match-elements-first", env: "CAMEODB_MATCH_ELEMENTS_FIRST", kind: FlagKind::Switch,
        placeholder: "", help: "A cut array leads with the elements the query matched (=false to keep its head)",
        apply: |c, v| { c.search.match_elements_first = parse_bool(v)?; Ok(()) },
    },
    Override {
        flag: "--delete-max-docs", env: "CAMEODB_DELETE_MAX_DOCS", kind: FlagKind::Value,
        placeholder: "<N>", help: "Documents a delete by query removes without confirm",
        apply: |c, v| { c.search.delete_max_docs = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--supervisor-timeout-secs", env: "CAMEODB_SUPERVISOR_TIMEOUT_SECS", kind: FlagKind::Value,
        placeholder: "<SECS>", help: "Shard supervisor timeout",
        apply: |c, v| { c.search.supervisor_timeout_secs = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--commit-interval-ms", env: "CAMEODB_COMMIT_INTERVAL_MS", kind: FlagKind::Value,
        placeholder: "<MS>", help: "Longest a write waits to become searchable under load (0: by count)",
        apply: |c, v| { c.search.commit_interval_ms = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--reclaim-deleted-ratio", env: "CAMEODB_RECLAIM_DELETED_RATIO", kind: FlagKind::Value,
        placeholder: "<RATIO>", help: "Deleted share past which a segment is rewritten alone (0: off)",
        apply: |c, v| { c.search.reclaim_deleted_ratio = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--grep-max-candidates", env: "CAMEODB_GREP_MAX_CANDIDATES", kind: FlagKind::Value,
        placeholder: "<N>", help: "Most candidates a grep verifies per shard (0: all)",
        apply: |c, v| { c.search.grep_max_candidates = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--max-query-clauses", env: "CAMEODB_MAX_QUERY_CLAUSES", kind: FlagKind::Value,
        placeholder: "<N>", help: "Most clauses a query may hold (0: no limit)",
        apply: |c, v| { c.search.max_query_clauses = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--node-label", env: "CAMEODB_NODE_LABEL", kind: FlagKind::Value,
        placeholder: "<NAME>", help: "Human-readable name for this node",
        apply: |c, v| { c.node.label = Some(v.to_string()); Ok(()) },
    },
    Override {
        flag: "--profile", env: "CAMEODB_PROFILE", kind: FlagKind::Value,
        placeholder: "<NAME>", help: "Security posture: local, internal, or external",
        apply: |c, v| {
            c.node.profile = Some(crate::posture::Profile::parse(v).map_err(|e| ConfigError::NetworkConfig { message: e })?);
            Ok(())
        },
    },
    Override {
        flag: "--security-enabled", env: "CAMEODB_SECURITY_ENABLED", kind: FlagKind::Switch,
        placeholder: "", help: "Require an API key on HTTP and MCP requests",
        apply: |c, v| { c.security.enabled = parse_bool(v)?; Ok(()) },
    },
    // A *hash*, never a key: the server has no use for a key and nothing that holds one can
    // leak it. This is also why there is no `CAMEODB_API_KEY` here — that name belongs to
    // the client, and the two would collide the first time both ran in one compose file.
    Override {
        flag: "--api-key-hash", env: "CAMEODB_API_KEY_HASH", kind: FlagKind::Value,
        placeholder: "<SHA256>", help: "Single API key digest, 'sha256:<hex>' from `cameodb keygen`",
        apply: |c, v| { c.security.override_key_mut().key_hash = Some(v.to_string()); Ok(()) },
    },
    Override {
        flag: "--api-key-role", env: "CAMEODB_API_KEY_ROLE", kind: FlagKind::Value,
        placeholder: "<ROLE>", help: "Role for --api-key-hash: admin, writer, or reader",
        apply: |c, v| {
            c.security.override_key_mut().role = Some(crate::auth::Role::parse(v).map_err(|e| ConfigError::SecurityConfig { message: e })?);
            Ok(())
        },
    },
    Override {
        flag: "--cluster-enabled", env: "CAMEODB_CLUSTER_ENABLED", kind: FlagKind::Switch,
        placeholder: "", help: "Join a cluster instead of running single-node",
        apply: |c, v| { c.network.cluster.enabled = parse_bool(v)?; Ok(()) },
    },
    Override {
        flag: "--cluster-bind-address", env: "CAMEODB_CLUSTER_BIND_ADDRESS", kind: FlagKind::Value,
        placeholder: "<ADDR>", help: "Cluster transport bind address",
        apply: |c, v| { c.network.cluster.bind_address = v.to_string(); Ok(()) },
    },
    Override {
        flag: "--cluster-port", env: "CAMEODB_CLUSTER_PORT", kind: FlagKind::Value,
        placeholder: "<PORT>", help: "Cluster transport port",
        apply: |c, v| { c.network.cluster.cluster_port = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--cluster-name", env: "CAMEODB_CLUSTER_NAME", kind: FlagKind::Value,
        placeholder: "<NAME>", help: "Cluster this node belongs to (ignored if empty)",
        apply: |c, v| {
            if !v.trim().is_empty() { c.network.cluster.cluster_name = v.to_string(); }
            Ok(())
        },
    },
    Override {
        flag: "--seed-nodes", env: "CAMEODB_SEED_NODES", kind: FlagKind::Value,
        placeholder: "<ADDRS>", help: "Comma-separated seed node addresses (ignored if empty)",
        apply: |c, v| {
            let parsed = parse_list(v);
            if !parsed.is_empty() { c.network.cluster.seed_nodes = parsed; }
            Ok(())
        },
    },
    Override {
        flag: "--cluster-nodes", env: "CAMEODB_CLUSTER_NODES", kind: FlagKind::Value,
        placeholder: "<ADDRS>", help: "Comma-separated static cluster members (ignored if empty)",
        apply: |c, v| {
            let parsed = parse_list(v);
            if !parsed.is_empty() { c.network.cluster.cluster_nodes = parsed; }
            Ok(())
        },
    },
    Override {
        flag: "--cluster-ping-interval-secs", env: "CAMEODB_CLUSTER_PING_INTERVAL_SECS",
        kind: FlagKind::Value, placeholder: "<SECS>",
        help: "Seconds between liveness pings to each peer (0 turns them off)",
        apply: |c, v| { c.network.cluster.ping_interval_secs = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--cluster-ping-timeout-secs", env: "CAMEODB_CLUSTER_PING_TIMEOUT_SECS",
        kind: FlagKind::Value, placeholder: "<SECS>",
        help: "Seconds a liveness ping may go unanswered",
        apply: |c, v| { c.network.cluster.ping_timeout_secs = v.parse()?; Ok(()) },
    },
    Override {
        flag: "--log-dir", env: "CAMEODB_LOG_DIR", kind: FlagKind::Value,
        placeholder: "<PATH>", help: "Write a daily log file here, besides standard output",
        apply: |c, v| { c.logging.directory = Some(PathBuf::from(v)); Ok(()) },
    },
    Override {
        flag: "--log-level", env: "CAMEODB_LOG_LEVEL", kind: FlagKind::Value,
        placeholder: "<FILTER>", help: "What is logged: info, debug, or a RUST_LOG filter (default: errors)",
        apply: |c, v| { c.logging.level = Some(v.to_string()); Ok(()) },
    },
    Override {
        flag: "--cluster-psk", env: "CAMEODB_CLUSTER_PSK", kind: FlagKind::Value,
        placeholder: "<HEX>", help: "Inline hex-encoded 32-byte cluster pre-shared key",
        apply: |c, v| { c.network.cluster.psk = Some(v.to_string()); Ok(()) },
    },
    Override {
        flag: "--cluster-psk-file", env: "CAMEODB_CLUSTER_PSK_FILE", kind: FlagKind::Value,
        placeholder: "<PATH>", help: "Path to file containing hex-encoded 32-byte cluster PSK",
        apply: |c, v| { c.network.cluster.psk_file = Some(PathBuf::from(v)); Ok(()) },
    },
];

/// Configuration overrides collected from the command line.
///
/// Values are kept as raw strings and interpreted by [`OVERRIDES`] during
/// [`CameoDbConfig::load_with_cli`], so parsing a command line never depends on config state
/// and can be unit-tested on its own.
#[derive(Debug, Default, Clone)]
pub struct CliOverrides {
    /// `--config <path>`, if given.
    pub config_path: Option<String>,
    /// `(flag, raw value)` in the order the flags appeared; a repeated flag keeps the last.
    values: Vec<(&'static str, String)>,
    /// Whether [`REMOVED_FLAG`] was among them.
    pub(super) removed_flag: bool,
    /// The environment the [`OVERRIDES`] are read from: the process's own unless a test gave
    /// one. `CAMEODB_CONFIG`, which picks the file rather than overriding a setting, is
    /// always the process's. Setting a variable on the process is unsafe while other threads
    /// read it — which every parallel test does — so tests hand theirs in here instead.
    environment: Option<Vec<(&'static str, String)>>,
}

impl CliOverrides {
    /// Parse server flags from `args`, which must not include the program name.
    ///
    /// Unknown flags and missing values are hard errors. Silently ignoring them is what let
    /// `cameodb --config foo.toml` start on a completely different configuration than asked.
    pub fn parse<I>(args: I) -> Result<Self>
    where
        I: IntoIterator<Item = String>,
    {
        let mut parsed = Self::default();
        let mut args = args.into_iter().peekable();

        while let Some(arg) = args.next() {
            let (name, inline_value) = match arg.split_once('=') {
                Some((name, value)) => (name.to_string(), Some(value.to_string())),
                None => (arg.clone(), None),
            };

            if name == "--config" || name == "-c" {
                let path = match inline_value {
                    Some(value) => value,
                    None => args.next().ok_or_else(|| ConfigError::CommandLine {
                        message: format!("{name} requires a path"),
                    })?,
                };
                parsed.config_path = Some(path);
                continue;
            }

            if name == REMOVED_FLAG {
                if inline_value.is_none() {
                    args.next();
                }
                parsed.removed_flag = true;
                continue;
            }

            let Some(entry) = OVERRIDES.iter().find(|entry| entry.flag == name) else {
                return Err(ConfigError::CommandLine {
                    message: format!("Unknown option: {arg}"),
                }
                .into());
            };

            let value = match (inline_value, entry.kind) {
                (Some(value), _) => value,
                // A bare switch means "true"; it must not swallow the next argument.
                (None, FlagKind::Switch) => "true".to_string(),
                (None, FlagKind::Value) => args.next().ok_or_else(|| ConfigError::CommandLine {
                    message: format!("{} requires a value {}", entry.flag, entry.placeholder),
                })?,
            };

            parsed.values.retain(|(flag, _)| *flag != entry.flag);
            parsed.values.push((entry.flag, value));
        }

        Ok(parsed)
    }

    /// Whether the operator named a config file on the command line.
    pub(crate) fn has_explicit_config_path(&self) -> bool {
        self.config_path.is_some() || std::env::var_os("CAMEODB_CONFIG").is_some()
    }

    /// The override variable `name`, from [`Self::with_environment`] if a test set one.
    pub(crate) fn env_var(&self, name: &str) -> Option<String> {
        match &self.environment {
            Some(vars) => vars
                .iter()
                .find(|(var, _)| *var == name)
                .map(|(_, value)| value.clone()),
            None => std::env::var(name).ok(),
        }
    }

    /// Read environment overrides from `vars` alone, in place of the process environment.
    #[cfg(test)]
    pub(crate) fn with_environment(mut self, vars: &[(&'static str, &str)]) -> Self {
        self.environment = Some(vars.iter().map(|(k, v)| (*k, v.to_string())).collect());
        self
    }

    /// The raw value given for `flag`, if any.
    pub(crate) fn value_for(&self, flag: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(name, _)| *name == flag)
            .map(|(_, value)| value.as_str())
    }
}

/// Dotted paths in `content` that no configuration field claims, deepest name last
/// (`storrage`, `network.http.prot`).
///
/// TOML only: it is the documented format, the one `generate-config` emits, and the one a
/// generic value tree is cheap to build for. A YAML file simply gets no report.
pub(crate) fn unrecognized_keys(content: &str) -> Vec<String> {
    let Ok(parsed) = toml::from_str::<toml::Value>(content) else {
        return Vec::new();
    };
    // The schema is the serialized default config: exactly the set of keys that mean
    // something, derived from the structs themselves rather than a hand-maintained list.
    //
    // Serialized as JSON rather than TOML because `None` becomes `null` and therefore still
    // *appears*. A TOML schema silently drops every optional setting that happens to default
    // to unset, so `node.profile`, `tls.cert_file`, `tls.key_file` and `cluster.psk_file`
    // were each reported as a typo to anyone who set them — the opposite of this function's
    // job.
    let Ok(schema) = serde_json::to_value(CameoDbConfig::default()) else {
        return Vec::new();
    };

    let mut unknown = Vec::new();
    collect_unrecognized(&parsed, &schema, "", &mut unknown);
    unknown.retain(|key| !NEVER_SERIALIZED_SETTINGS.contains(&key.as_str()));
    unknown.extend(unrecognized_key_fields(&parsed));
    unknown
}

/// Settings that were taken out in 0.4.0 because nothing read them, each with what an operator who
/// set it should know instead.
///
/// Ignored, so that a file of an earlier version still starts the node, which runs as it did with
/// them. Named with their reason rather than reported as unknown: whoever wrote a disk threshold
/// believes the node watches the disk. The settings that moved to `[limits]` are refused instead,
/// because there a value would be lost.
pub(super) const REMOVED_SETTINGS: &[(&str, &str)] = &[
    ("node.zone", NO_ZONES),
    (
        "storage.disk_usage_threshold_percent",
        "the node does not watch the disk's free space; have your monitoring do it",
    ),
    ("storage.wal_segment_size_mb", "there are no WAL segments"),
    (
        "network.cluster.bootstrap_peers",
        "the nodes to dial are seed_nodes",
    ),
    (
        "network.cluster.messaging.max_concurrent_requests",
        "what bounds the requests to other nodes is [search] max_concurrent_remote_searches and \
         broadcast_fanout_limit",
    ),
    (
        "network.cluster.messaging.connection_pool_size",
        "libp2p keeps the connections to the other nodes",
    ),
    (
        "search.enable_streaming_search",
        "a cluster's answers are merged in one way",
    ),
    (
        "search.enable_early_termination",
        "a search waits for every node it asked, up to its deadline",
    ),
];

pub(super) const NO_ZONES: &str = "no node places documents by zone";

/// The environment variable and the flag of `node.zone`, taken out with it.
pub(super) const REMOVED_ENV: &str = "CAMEODB_NODE_ZONE";
pub(super) const REMOVED_FLAG: &str = "--node-zone";

/// Which of [`REMOVED_SETTINGS`] this file sets, TOML or YAML.
pub(super) fn removed_settings(content: &str) -> Vec<(&'static str, &'static str)> {
    let Some(parsed) = toml::from_str::<serde_json::Value>(content)
        .ok()
        .or_else(|| serde_saphyr::from_str(content).ok())
    else {
        return Vec::new();
    };
    REMOVED_SETTINGS
        .iter()
        .copied()
        .filter(|(name, _)| {
            name.split('.')
                .try_fold(&parsed, |table, key| table.get(key))
                .is_some()
        })
        .collect()
}

/// The fields of `[[security.api_keys]]` entries that no key has, each entry named by its place
/// in the file: `security.api_keys[2].disable`.
///
/// A field nobody reads matters most here. `disable = true`, for `disabled`, leaves a key working
/// that its operator believes is suspended.
fn unrecognized_key_fields(parsed: &toml::Value) -> Vec<String> {
    let entries = parsed
        .get("security")
        .and_then(|security| security.get("api_keys"))
        .and_then(toml::Value::as_array);
    let known = super::include::api_key_fields();
    entries
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(at, entry)| Some((at + 1, entry.as_table()?)))
        .flat_map(|(at, entry)| {
            entry
                .keys()
                .filter(|field| !known.contains(*field))
                .map(move |field| format!("security.api_keys[{at}].{field}"))
        })
        .collect()
}

/// Settings a config file may set that no serialization can contain, and which therefore
/// cannot appear in the schema above.
///
/// One entry, and it earns it: the cluster PSK is `skip_serializing` precisely so that no
/// config dump can leak it, which also means the schema cannot see it.
const NEVER_SERIALIZED_SETTINGS: &[&str] = &["network.cluster.psk"];

/// Tables keyed by names the operator chooses — `[security.tenants.<name>]`,
/// `[security.groups.<name>]` — rather than by settings. Empty in the default config, so the
/// schema holds no key for any entry, and every tenant and group written in the main file was
/// reported as an ignored setting while it was applied. Each entry's own fields deny unknown
/// ones when parsed, so a typo inside one is refused there instead.
const NAMED_TABLES: &[&str] = &["security.tenants", "security.groups"];

/// Walk `parsed` against `schema`, recording paths absent from the schema.
///
/// Only tables are recursed into. The one array of tables, `[[security.api_keys]]`, is checked
/// here for existence, and its entries' fields by [`unrecognized_key_fields`].
fn collect_unrecognized(
    parsed: &toml::Value,
    schema: &serde_json::Value,
    prefix: &str,
    unknown: &mut Vec<String>,
) {
    let (Some(parsed), Some(schema)) = (parsed.as_table(), schema.as_object()) else {
        return;
    };

    for (key, value) in parsed {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };

        match schema.get(key) {
            Some(_) if NAMED_TABLES.contains(&path.as_str()) => {}
            // Recurse only into nested tables; a table where the schema wants a value (or the
            // reverse) is a type error the parse above would already have rejected.
            Some(known) => collect_unrecognized(value, known, &path, unknown),
            None => unknown.push(path),
        }
    }
}

/// Render the server options for `--help`, straight from [`OVERRIDES`].
pub fn cli_help() -> String {
    let mut lines = vec![format!(
        "  {:<44}{}",
        "-c, --config <PATH>", "Configuration file to load (TOML or YAML)"
    )];

    for entry in OVERRIDES {
        let flag = if entry.placeholder.is_empty() {
            entry.flag.to_string()
        } else {
            format!("{} {}", entry.flag, entry.placeholder)
        };
        lines.push(format!("  {:<44}{} [{}]", flag, entry.help, entry.env));
    }

    lines.join("\n")
}
