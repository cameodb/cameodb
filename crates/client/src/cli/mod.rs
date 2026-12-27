//! The non-interactive command surface: the clap grammar, top-level dispatch, and
//! the list/output helpers shared with the interactive shell in `shell.rs`. The ingest
//! pipeline lives in `ingest.rs`, and what a source's sample says about its fields in
//! `detect.rs`.

mod detect;
mod ingest;
mod profile;
mod scan;
mod shell;
mod studio;

#[cfg(test)]
mod tests;

pub(crate) use detect::*;
pub(crate) use ingest::*;
pub(crate) use profile::*;
pub(crate) use scan::*;
pub(crate) use shell::*;
use studio::StudioCommand;

use crate::sdk::{
    AnswerShape, CameoClient, ClientAuth, Credential, DeleteByQueryOptions, IndexInfo,
    KeyPatchRequest, KeyRequest, ListIndexesResponse, MintedKey, RateLimits, SearchRequest,
    TenantRequest, TlsTrust,
};
use anyhow::{Context, Result, anyhow};
use clap::{Parser, Subcommand, ValueEnum};
use colored_json;
use reqwest::Url;
use serde::Serialize;
use serde_json::Map as JsonMap;
use serde_json::Value as JsonValue;
use serde_json::json;
use std::fs;
use std::path::PathBuf;

// Only import colored on non-Windows platforms

#[derive(Parser)]
#[command(name = "cameodb-client", about = "CameoDB CLI Client")]
pub struct ClientCli {
    /// Enable interactive shell mode
    #[arg(short = 'i', long = "interactive", global = true)]
    pub interactive: bool,

    #[command(subcommand)]
    pub command: Option<ClientCommand>,

    /// CameoDB Server URL
    #[arg(
        short = 'c',
        long = "connect",
        alias = "url",
        default_value = "http://localhost:9480",
        global = true
    )]
    pub connect: String,

    /// Accept invalid TLS certificates from the CameoDB server (self-signed certs in development)
    #[arg(long = "insecure", global = true)]
    pub insecure: bool,

    /// Accept invalid TLS certificates when fetching remote schema/data source URLs.
    ///
    /// Deliberately separate from --insecure: relaxing trust for a data source must not
    /// also relax it for the connection carrying your writes.
    #[arg(long = "insecure-source", global = true)]
    pub insecure_source: bool,

    /// Path to a file holding one API key. Preferred over --api-key: a path is not visible
    /// in `ps` and does not land in shell history.
    #[arg(long = "api-key-file", env = "CAMEODB_API_KEY_FILE", global = true)]
    pub api_key_file: Option<PathBuf>,

    /// API key to present to the server.
    ///
    /// On most systems the full command line of a running process is readable by other
    /// users, so prefer CAMEODB_API_KEY or --api-key-file for anything but a scratch node.
    #[arg(
        long = "api-key",
        env = "CAMEODB_API_KEY",
        hide_env_values = true,
        global = true
    )]
    pub api_key: Option<String>,

    /// Send the API key over plaintext HTTP to a host that is not loopback.
    ///
    /// Deliberately separate from --insecure, which accepts a bad certificate on a
    /// connection that is still encrypted. This one puts a bearer token on the wire in the
    /// clear; only pass it when something else already protects the hop.
    #[arg(long = "allow-plaintext-key", global = true)]
    pub allow_plaintext_key: bool,
}

/// Resolve the key from the four places it may come from.
///
/// A file beats an inline key, and clap has already resolved each flag against its
/// environment variable. So: `--api-key-file` > `CAMEODB_API_KEY_FILE` > `--api-key` >
/// `CAMEODB_API_KEY`. Preferring the file means an exported `CAMEODB_API_KEY` left over from
/// another session cannot quietly override the key a command names explicitly.
fn resolve_credential(cli: &ClientCli) -> Result<Option<Credential>> {
    if let Some(path) = &cli.api_key_file {
        // Silently preferring one of two keys is how someone spends an afternoon wondering
        // which identity their command ran as.
        if cli.api_key.is_some() {
            eprintln!(
                "⚠️  Both an API key and a key file were given; using the file {}.",
                path.display()
            );
        }
        return Credential::from_file(path).map(Some);
    }
    match cli.api_key.as_deref() {
        Some(raw) => Credential::parse(raw)
            .context("--api-key / CAMEODB_API_KEY")
            .map(Some),
        None => Ok(None),
    }
}

fn normalize_connect_target(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Connection target cannot be empty"));
    }

    let candidate = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.contains(':') {
        format!("http://{}", trimmed)
    } else {
        format!("http://{}:9480", trimmed)
    };

    // Validate URL format
    Url::parse(&candidate).map_err(|e| anyhow!("Invalid connection URL: {}", e))?;
    Ok(candidate)
}

async fn handle_list_command(
    client: &CameoClient,
    resource: ListResource,
    name: Option<String>,
    include_data_size: bool,
    extended: bool,
) -> Result<Option<ListIndexesResponse>> {
    match resource {
        ListResource::Indexes => {
            let indexes = client.list_indexes(include_data_size).await?;
            let mut entries = Vec::new();
            let mut enriched_indexes = Vec::new();

            // One request for the whole catalogue. Each entry already describes its fields, so
            // the `_config` call this used to make per index — sequentially, so a catalogue of
            // two hundred indexes was two hundred round trips — is gone.
            for index_info in &indexes.indexes {
                let stats = index_stats_json(index_info);
                let compact_fields = format_compact_fields(&index_info.fields);
                entries.push((index_info.name.clone(), stats.clone(), compact_fields));

                if extended {
                    enriched_indexes.push(json!({
                        "name": index_info.name,
                        "stats": stats,
                        "schema": json!({ "fields": index_info.fields }),
                    }));
                }
            }

            if extended {
                let response = json!({
                    "indexes": enriched_indexes,
                    "total_indexes": indexes.total_indexes,
                    "total_shards": indexes.total_shards,
                    "node_id": indexes.node_id,
                });
                print_json(&response)?;
            } else {
                print_compact_indexes_output(
                    &entries,
                    indexes.total_indexes,
                    indexes.total_shards,
                    &indexes.node_id,
                )?;
            }
            Ok(Some(indexes))
        }
        ListResource::Index => {
            let index_name = name.ok_or_else(|| anyhow!("Usage: list index <name>"))?;
            let indexes = client.list_indexes(include_data_size).await?;
            let info = indexes
                .indexes
                .iter()
                .find(|idx| idx.name.eq_ignore_ascii_case(&index_name))
                .ok_or_else(|| {
                    anyhow!(
                        "Index '{}' not found. Use 'list indexes' to see available indexes.",
                        index_name
                    )
                })?;

            // No second request: the listing entry already describes the index in full. It is
            // the same shape `/api/{index}/_config` returns, so both read the same either way.
            let stats = index_stats_json(info);

            if extended {
                let enriched = json!({
                    "index": info.name,
                    "stats": stats,
                    "schema": json!({ "fields": info.fields }),
                });
                print_json(&enriched)?;
            } else {
                let compact_fields = format_compact_fields(&info.fields);
                print_compact_index_output(&info.name, &stats, &compact_fields)?;
            }
            Ok(Some(indexes))
        }
    }
}

fn print_compact_index_output(index: &str, stats: &JsonValue, fields: &JsonValue) -> Result<()> {
    let (open, close) = color_json_braces();
    println!("{}", open);
    print_compact_index_entry_body("index", index, stats, fields, "  ")?;
    println!("{}", close);
    Ok(())
}

/// Shared helper to print the body of a compact index entry (name/stats/fields).
fn print_compact_index_entry_body(
    key: &str,
    value: &str,
    stats: &JsonValue,
    fields: &JsonValue,
    indent: &str,
) -> Result<()> {
    let fields_obj = fields
        .as_object()
        .ok_or_else(|| anyhow!("Expected compact fields to be an object"))?;

    // Print key-value line
    println!(
        "{}  {}: {},",
        indent,
        color_json_key(key),
        color_json_string(value)
    );

    // Print stats via colored_json
    let stats_wrapper = json!({ "stats": stats });
    let colored_stats = colored_json::to_colored_json_auto(&stats_wrapper).unwrap_or_default();
    let stats_lines: Vec<&str> = colored_stats.lines().collect();
    for line in stats_lines
        .iter()
        .skip(1)
        .take(stats_lines.len().saturating_sub(2))
    {
        println!("{}  {}", indent, line.trim());
    }

    // Print compact fields section with colored key and braces
    let fields_key_colored = color_json_key("fields");
    let (open, close) = color_json_braces();
    println!("{}  {}: {}", indent, fields_key_colored, open);
    let field_indent = format!("{}    ", indent);
    let mut iter = fields_obj.iter().peekable();
    while let Some((field_name, props)) = iter.next() {
        let comma = if iter.peek().is_some() { "," } else { "" };
        let entry = json!({ field_name: props });
        let colored = colored_json::to_colored_json_auto(&entry).unwrap_or_default();
        let inline = collapse_single_field_colored(&colored);
        println!("{}{}{}", field_indent, inline, comma);
    }

    println!("{}  {}", indent, close);
    Ok(())
}

/// Collapse a single-field colored JSON object to an inline entry.
///
/// Input (from colored_json pretty-print of `{"field_name": {...}}`):
///   {
///     "field_name": {
///       "type": "text"
///     }
///   }
///
/// Output:
///   "field_name": { "type": "text" }
///
/// This works because we strip the first `{` and last `}` lines, then
/// join the remaining (indented) lines with single spaces.
fn collapse_single_field_colored(colored: &str) -> String {
    let lines: Vec<&str> = colored.lines().collect();
    if lines.len() < 3 {
        return colored.to_string();
    }
    lines[1..lines.len() - 1] // skip first `{` and last `}`
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Print multiple indexes with compact single-line field entries.
fn print_compact_indexes_output(
    indexes: &[(String, JsonValue, JsonValue)],
    total_indexes: usize,
    total_shards: usize,
    node_id: &str,
) -> Result<()> {
    let (open, close) = color_json_braces();
    println!("{}", open);
    println!("  {}: [", color_json_key("indexes"));

    for (i, (name, stats, fields)) in indexes.iter().enumerate() {
        let comma = if i < indexes.len() - 1 { "," } else { "" };
        println!("    {}", open);
        print_compact_index_entry_body("name", name, stats, fields, "      ")?;
        println!("    {}{}", close, comma);
    }

    println!("  ],");
    println!("  {}: {},", color_json_key("total_indexes"), total_indexes);
    println!("  {}: {},", color_json_key("total_shards"), total_shards);
    println!(
        "  {}: {},",
        color_json_key("node_id"),
        serde_json::to_string(node_id)?
    );
    println!("{}", close);
    Ok(())
}

/// Extract a colored JSON key string matching colored_json's cyan key color scheme.
fn color_json_key(key: &str) -> String {
    let dummy = json!({ key: serde_json::Value::Null });
    let colored = colored_json::to_colored_json_auto(&dummy).unwrap_or_default();
    colored
        .lines()
        .nth(1)
        .and_then(|line| line.split(':').next())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| format!("\"{}\"", key))
}

/// Extract a colored JSON string value matching colored_json's green string color scheme.
fn color_json_string(value: &str) -> String {
    let dummy = json!({ "k": value });
    let colored = colored_json::to_colored_json_auto(&dummy).unwrap_or_default();
    colored
        .lines()
        .nth(1)
        .and_then(|line| line.split(':').nth(1))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| serde_json::to_string(value).unwrap_or_default())
}

/// Extract colored braces from colored_json output for consistent coloring.
fn color_json_braces() -> (String, String) {
    ("{".to_string(), "}".to_string())
}

/// The statistics a listing entry carries, as the client displays them.
///
/// Megabytes are computed here, once, from the bytes the node reports. They used to arrive
/// pre-rounded, which the cluster listing then summed across nodes.
fn index_stats_json(info: &IndexInfo) -> JsonValue {
    let mut stats = serde_json::Map::new();
    stats.insert("document_count".to_string(), json!(info.document_count));
    if let Some(total_size) = info.total_size_bytes {
        stats.insert("total_size_bytes".to_string(), json!(total_size));
    }
    if let Some(mb) = IndexInfo::megabytes(info.index_size_bytes) {
        stats.insert("index_size_mb".to_string(), json!(mb));
    }
    if let Some(mb) = IndexInfo::megabytes(info.data_size_bytes) {
        stats.insert("data_size_mb".to_string(), json!(mb));
    }
    stats.insert("shard_count".to_string(), json!(info.shard_count));
    JsonValue::Object(stats)
}

/// Format schema fields as compact one-line-per-field JSON objects.
///
/// Only non-default properties are shown:
/// - `indexed` is omitted when true (all fields are indexed by default)
/// - `stored` is omitted when false (most fields are not stored)
/// - `fast` is omitted when false
/// - `tokenizer` is omitted when absent or "default"
/// - `shadow` is omitted when false
/// - `searchable` is omitted when true — it differs from `indexed` only for a field the
///   schema declares but the built index has no column for
/// - `description` is omitted when absent
fn format_compact_fields(fields: &[JsonValue]) -> JsonValue {
    let mut result = JsonMap::new();
    for field_val in fields {
        let Some(name) = field_val.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let mut compact = JsonMap::new();

        if let Some(ft) = field_val.get("type") {
            compact.insert("type".to_string(), ft.clone());
        }

        // indexed: only show when false (default is true)
        if let Some(JsonValue::Bool(false)) = field_val.get("indexed") {
            compact.insert("indexed".to_string(), json!(false));
        }

        // A field the schema declares but the built index has no column for. It is `indexed`
        // and yet matches nothing until the index data is rebuilt, so saying only `indexed`
        // here would describe it as ready to query.
        if let Some(JsonValue::Bool(false)) = field_val.get("searchable") {
            compact.insert("searchable".to_string(), json!(false));
        }

        // stored: only show when true (default is false)
        if let Some(JsonValue::Bool(true)) = field_val.get("stored") {
            compact.insert("stored".to_string(), json!(true));
        }

        // fast: only show when true (default is false)
        if let Some(JsonValue::Bool(true)) = field_val.get("fast") {
            compact.insert("fast".to_string(), json!(true));
        }

        // tokenizer: only show when present and not "default"
        if let Some(JsonValue::String(tok)) = field_val.get("tokenizer")
            && tok != "default"
        {
            compact.insert("tokenizer".to_string(), json!(tok));
        }

        // shadow: only show when true
        if let Some(JsonValue::Bool(true)) = field_val.get("shadow") {
            compact.insert("shadow".to_string(), json!(true));
        }

        // description: the one property with no default to fall back on, so it is shown
        // whenever it exists.
        if let Some(JsonValue::String(text)) = field_val.get("description") {
            compact.insert("description".to_string(), json!(text));
        }

        result.insert(name.to_string(), JsonValue::Object(compact));
    }
    JsonValue::Object(result)
}

#[derive(Subcommand)]
pub enum ClientCommand {
    /// Check cluster health
    Health,

    /// List cluster resources
    List {
        /// Resource type to list
        #[arg(value_enum, default_value_t = ListResource::Indexes)]
        resource: ListResource,
        /// Name of the resource (required for `list index <name>`)
        name: Option<String>,
        /// Show full extended schema with all field properties (for list indexes, also fetches and displays field schemas for each index)
        #[arg(long, default_value_t = false)]
        extended: bool,
        /// Include data size information (default: false)
        #[arg(long, default_value_t = false)]
        data_size: bool,
    },

    /// Search an index
    Search {
        /// Index name
        index: String,
        /// Query string
        query: String,
        /// Max results
        #[arg(short, long)]
        limit: Option<usize>,
        /// Skip this many results — the page, where --limit is the page size
        #[arg(short = 'o', long)]
        offset: Option<usize>,
        /// Also answer the lowest value of this numeric or date field over every match (repeatable)
        #[arg(long = "min", value_name = "FIELD")]
        min: Vec<String>,
        /// Also answer the highest value of this numeric or date field over every match (repeatable)
        #[arg(long = "max", value_name = "FIELD")]
        max: Vec<String>,
        /// Also answer the most frequent values of this string, boolean, numeric or date field over
        /// every match, each with how many matches hold it (repeatable)
        #[arg(long = "values", value_name = "FIELD")]
        values: Vec<String>,
        /// How many values of each --values field to list (default 10, at most 1000)
        #[arg(long = "top", value_name = "N", requires = "values")]
        top: Option<usize>,
    },

    /// Schema utilities
    Schema {
        /// Operation to perform
        #[arg(value_enum)]
        operation: SchemaOperation,
        /// `detect <FILE>`, or `load <INDEX> <FILE>` — the index first, as `data load` takes it.
        /// FILE is a path or HTTP(S) URL to a schema or data source
        #[arg(value_name = "[INDEX] FILE", num_args = 1..=2, required = true)]
        args: Vec<String>,
        /// Target index name for `load`, when it is not given before the file
        #[arg(long, short = 'n')]
        index: Option<String>,
        /// Delimiter override (default: auto-detect first line)
        #[arg(long, value_enum, default_value_t = Delimiter::Detect)]
        delimiter: Delimiter,
        /// The column that identifies each row, or several comma-separated whose values joined
        /// with `|` make the id. Several stay fields of their own; one not named `id` becomes a
        /// shadow field. Default: detected from the scanned rows.
        #[arg(long = "id", value_name = "COLUMN[,COLUMN...]")]
        id: Option<String>,
        /// Print how the source was scanned and why each column became the field it did,
        /// instead of the schema (`detect` only)
        #[arg(long, default_value_t = false)]
        report: bool,
    },

    /// Data ingestion
    Data {
        /// Operation to perform
        #[arg(value_enum)]
        operation: DataOperation,
        /// Target index name
        index: String,
        /// Path or HTTP(S) URL to data source
        file: String,
        /// Delimiter override (default: auto-detect first line)
        #[arg(long, value_enum, default_value_t = Delimiter::Detect)]
        delimiter: Delimiter,
        /// Maximum documents per batch
        #[arg(long, default_value_t = DEFAULT_BATCH_SIZE)]
        batch_size: usize,
        /// Batches sent at once, 1 to 16. One at a time by default; several keep the nodes
        /// busy while the next batches are read — 4 loaded 2.4× as fast as 1 on a 3-node
        /// cluster. A batch repeating an id sent before still lands after it.
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=16))]
        parallel: u16,
        /// The column that identifies each row, or several comma-separated whose values joined
        /// with `|` make the id. Default: the id the index records, else detected from the
        /// scanned rows. Another id than the index records needs the index empty, or --recreate.
        #[arg(long = "id", value_name = "COLUMN[,COLUMN...]")]
        id: Option<String>,
        /// Delete the index's documents first, keeping its schema, then load. What a change of
        /// --id, or of a field's type or tokenizer, needs on an index that holds documents.
        #[arg(long, default_value_t = false)]
        recreate: bool,
    },

    /// Delete documents from an index, or the whole index
    ///
    /// With no `--id` and no `--ids-file`, deletes the index itself, which is what this
    /// command has always meant. Naming documents deletes those instead and leaves the
    /// index in place.
    Delete {
        /// Target index name
        index: String,
        /// Delete these documents rather than the index: one id, or several comma-separated.
        /// Repeatable.
        #[arg(long = "id", value_name = "ID[,ID...]")]
        ids: Vec<String>,
        /// Delete the documents whose ids are in this file, one per line. A line is one id
        /// taken whole, so this is where an id containing a comma can be named.
        #[arg(long, value_name = "PATH")]
        ids_file: Option<String>,
        /// Routing key for the named documents, where the index routes by a field that is
        /// not the document key
        #[arg(long, value_name = "KEY")]
        routing_key: Option<String>,
        /// Also delete stored schema/config. Only meaningful when deleting the index.
        #[arg(long, default_value_t = false)]
        delete_schema: bool,
        /// Delete the documents this query matches rather than the index. Exact clauses only:
        /// field:value on string, numeric, date, ip, boolean and id fields, a quoted phrase equal
        /// to the whole value on a text field.
        #[arg(long, value_name = "QUERY")]
        query: Option<String>,
        /// With --query: count what would be deleted, and delete nothing
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// With --query: delete even past the limit, having seen the count, or while a shard or
        /// a node cannot count
        #[arg(long, default_value_t = false)]
        confirm: bool,
        /// With --query: most documents deleted without --confirm (default: the node's
        /// [search] delete_max_docs)
        #[arg(long, value_name = "N")]
        max_docs: Option<usize>,
        /// With --query: commit at the end, so search reflects the delete at once
        #[arg(long, default_value_t = false)]
        refresh: bool,
    },

    /// Admin operations
    Admin {
        /// Admin subcommand
        #[command(subcommand)]
        subcommand: AdminCommand,
    },

    /// The texts an agent reads from the node over MCP: its instructions, its prompt, and the
    /// descriptions of its tools and their arguments; and, under `shape`, what an index answers
    /// a call that does not say. Edited here, in force on every node from the next request on, with no build and no restart. Needs an admin key.
    Mcp {
        #[command(subcommand)]
        subcommand: McpCommand,
    },

    /// The files of CameoDB Studio, the workbench the node serves at /studio/: taken into a
    /// folder, changed there, and served on every node in place of the ones it came with, with
    /// no build and no restart. The Console at /console/ loads none of them, so a Studio that no
    /// longer works can be mended there. Needs an admin key.
    Studio {
        #[command(subcommand)]
        subcommand: StudioCommand,
    },

    /// Keys with no tenant, managed through the node: users and agents, each scoped by its own
    /// --indexes. Needs a key holding key-manage (role provisioner or admin).
    Keys {
        #[command(subcommand)]
        subcommand: KeysCommand,
    },

    /// Tenants and their keys, managed through the node. Needs a key holding key-manage.
    Tenants {
        #[command(subcommand)]
        subcommand: TenantsCommand,
    },

    /// Groups of indexes, which a key's or a tenant's --indexes names @group. Managed through
    /// the node; needs a key holding key-manage.
    Groups {
        #[command(subcommand)]
        subcommand: GroupsCommand,
    },
}

/// What a minted key is: shared by `keys create` and `tenants create-key`.
#[derive(clap::Args)]
pub struct MintArgs {
    /// maintainer (read, write, and declare, change and drop indexes), writer (read and write)
    /// or reader (read only); in a tenant, also provisioner, the tenant's administrator. The
    /// node mints nothing more, and a maintainer only with a scope
    #[arg(long, value_enum)]
    role: MintRole,
    /// Who the key is for — an email address, an agent's name. Shown in listings and logs
    #[arg(long)]
    label: Option<String>,
    /// Indexes the key may reach: names, prefixes ending in `*` and @groups, comma-separated.
    /// Omitted, it reaches every index — and, beside tenants, every tenant's too; in a
    /// tenant, every index of the tenant's
    #[arg(long = "indexes", value_name = "INDEX[,INDEX...]")]
    indexes: Option<String>,
    /// When the key stops working: an RFC 3339 time such as 2027-03-31T23:59:59Z. Omitted, it
    /// works until it is revoked
    #[arg(long, value_name = "TIME")]
    expires_at: Option<String>,
    /// The key's own rates; left out, the node's defaults
    #[command(flatten)]
    limits: LimitArgs,
    /// Write the key to this new file (mode 0600) instead of standard output
    #[arg(long, value_name = "PATH")]
    key_out: Option<PathBuf>,
    /// The revision last seen: refused if the file has changed since
    #[arg(long)]
    if_match: Option<u64>,
}

/// Rates for a key or a tenant, as `[security.limits]` takes them: shared by minting, `update`
/// and `tenants put`. A meter left out is not set.
#[derive(clap::Args)]
pub struct LimitArgs {
    /// Tool calls and searches per minute; on a key, 0 lifts the meter for that key
    #[arg(long, value_name = "N")]
    tool_calls_per_minute: Option<u32>,
    /// How many of those may be spent at once (0 = one minute's worth)
    #[arg(long, value_name = "N", requires = "tool_calls_per_minute")]
    tool_call_burst: Option<u32>,
    /// Documents written per minute; on a key, 0 lifts the meter for that key
    #[arg(long, value_name = "N")]
    write_documents_per_minute: Option<u32>,
    /// How many of those may be written at once (0 = one minute's worth)
    #[arg(long, value_name = "N", requires = "write_documents_per_minute")]
    write_burst: Option<u32>,
}

impl LimitArgs {
    /// The rates given, or `None` when none is.
    fn limits(&self) -> Option<RateLimits> {
        let limits = RateLimits {
            tool_calls_per_minute: self.tool_calls_per_minute,
            tool_call_burst: self.tool_call_burst,
            write_documents_per_minute: self.write_documents_per_minute,
            write_burst: self.write_burst,
        };
        (limits != RateLimits::default()).then_some(limits)
    }
}

/// A change to a key, made in place: shared by `keys update` and `tenants update-key`. At least
/// one option is given; one left out keeps its value.
#[derive(clap::Args)]
pub struct KeyPatchArgs {
    /// Indexes the key may reach from now on: names, prefixes ending in `*` and @groups,
    /// comma-separated. They replace the key's list
    #[arg(long = "indexes", value_name = "INDEX[,INDEX...]")]
    indexes: Option<String>,
    /// Suspend the key: it is refused until resumed, and its holder keeps it
    #[arg(long, conflicts_with = "resume")]
    suspend: bool,
    /// Resume a suspended key
    #[arg(long)]
    resume: bool,
    /// When the key stops working: an RFC 3339 time such as 2027-03-31T23:59:59Z; one already
    /// past ends it now
    #[arg(long, value_name = "TIME", conflicts_with = "no_expiry")]
    expires_at: Option<String>,
    /// Remove the key's expiry: it works until it is revoked
    #[arg(long)]
    no_expiry: bool,
    /// The key's own rates, replacing those it had
    #[command(flatten)]
    limits: LimitArgs,
    /// Return the key to the node's default rates
    #[arg(long, conflicts_with_all = ["tool_calls_per_minute", "write_documents_per_minute"])]
    no_limits: bool,
    /// The revision last seen: refused if the file has changed since
    #[arg(long)]
    if_match: Option<u64>,
}

impl KeyPatchArgs {
    fn request(&self) -> Result<KeyPatchRequest> {
        let patch = KeyPatchRequest {
            allowed_indexes: self.indexes.as_deref().map(split_ids),
            disabled: match (self.suspend, self.resume) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            },
            expires_at: match (&self.expires_at, self.no_expiry) {
                (Some(at), _) => Some(Some(at.clone())),
                (None, true) => Some(None),
                (None, false) => None,
            },
            limits: match (self.limits.limits(), self.no_limits) {
                (Some(limits), _) => Some(Some(limits)),
                (None, true) => Some(None),
                (None, false) => None,
            },
        };
        if patch.allowed_indexes.is_none()
            && patch.disabled.is_none()
            && patch.expires_at.is_none()
            && patch.limits.is_none()
        {
            return Err(anyhow!(
                "name a change: --indexes, --suspend, --resume, --expires-at, --no-expiry, a \
                 rate or --no-limits"
            ));
        }
        Ok(patch)
    }
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum MintRole {
    /// A tenant's administrator: minted into a tenant only
    Provisioner,
    Maintainer,
    Writer,
    Reader,
}

#[derive(Subcommand)]
pub enum KeysCommand {
    /// The keys and the file's revision
    List,
    /// Mint a key; it is shown once and stored nowhere but as a digest
    Create(MintArgs),
    /// Change a key's indexes in place; its holder keeps the key it has
    SetIndexes {
        key_id: String,
        /// Indexes the key may reach from now on: names, prefixes ending in `*` and @groups,
        /// comma-separated. They replace the key's list
        #[arg(long = "indexes", value_name = "INDEX[,INDEX...]")]
        indexes: String,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Change a key in place — its indexes, whether it is suspended, when it expires; its
    /// holder keeps the key it has
    Update {
        key_id: String,
        #[command(flatten)]
        patch: KeyPatchArgs,
    },
    /// Revoke a key by its key_id; it fails from its next request on
    Revoke {
        key_id: String,
        #[arg(long)]
        if_match: Option<u64>,
    },
}

#[derive(Subcommand)]
pub enum TenantsCommand {
    /// Every tenant this key may manage
    List,
    /// One tenant: settings, keys and the indexes it owns
    Show { tenant: String },
    /// Create a tenant, or change its settings; an option left out keeps its value
    Put {
        tenant: String,
        /// Most indexes the tenant may own (0 = unlimited)
        #[arg(long)]
        max_indexes: Option<usize>,
        /// Most bytes its indexes may occupy (0 = unlimited)
        #[arg(long)]
        max_bytes: Option<u64>,
        /// Most keys its file may hold (0 = unlimited)
        #[arg(long)]
        max_keys: Option<usize>,
        /// The tenant's indexes, names, prefixes ending in `*` and @groups, comma-separated; a
        /// new tenant without it is scoped to `<tenant>-*`
        #[arg(long = "indexes", value_name = "INDEX[,INDEX...]")]
        indexes: Option<String>,
        /// Indexes past the tenant's scope its keys may read and never change: names, prefixes
        /// and @groups, comma-separated; an empty value removes them
        #[arg(long = "read-shares", value_name = "INDEX[,INDEX...]")]
        read_shares: Option<String>,
        /// Suspend the tenant: every key of it is refused until it is resumed; its keys,
        /// indexes and quota stay
        #[arg(long, conflicts_with = "resume")]
        suspend: bool,
        /// Resume a suspended tenant
        #[arg(long)]
        resume: bool,
        /// The allowance every key of the tenant shares, replacing the one it had
        #[command(flatten)]
        limits: LimitArgs,
        /// Remove the tenant's shared allowance
        #[arg(long, conflicts_with_all = ["tool_calls_per_minute", "write_documents_per_minute"])]
        no_limits: bool,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Remove a tenant and its keys; refused while it owns an index
    Delete {
        tenant: String,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Mint a key in a tenant
    CreateKey {
        tenant: String,
        #[command(flatten)]
        mint: MintArgs,
    },
    /// Replace the indexes one of a tenant's keys may reach; the holder keeps the key
    SetKeyIndexes {
        tenant: String,
        key_id: String,
        /// Indexes the key may reach from now on, within the tenant's: names, prefixes ending
        /// in `*` and @groups, comma-separated
        #[arg(long = "indexes", value_name = "INDEX[,INDEX...]")]
        indexes: String,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Change one of a tenant's keys in place — its indexes, whether it is suspended, when it
    /// expires; the holder keeps the key
    UpdateKey {
        tenant: String,
        key_id: String,
        #[command(flatten)]
        patch: KeyPatchArgs,
    },
    /// Revoke one of a tenant's keys
    RevokeKey {
        tenant: String,
        key_id: String,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Give the tenant an index no tenant owns: counted, listed and owned as its own from now on
    Adopt { tenant: String, index: String },
    /// Take an index from the tenant; the index and its documents stay, owned by nobody
    Release { tenant: String, index: String },
}

#[derive(Subcommand)]
pub enum McpCommand {
    /// Every text by name, which are edited, and the placeholders one may use
    List {
        /// Only the edited ones
        #[arg(long, default_value_t = false)]
        edited: bool,
    },
    /// One text: what is sent now, the default it replaces, and its earlier revisions
    Show {
        name: String,
        /// Print the text alone, as `set --file` takes it back
        #[arg(long, default_value_t = false)]
        raw: bool,
        /// With --raw: the compiled-in default rather than what is sent now
        #[arg(long, default_value_t = false, requires = "raw")]
        default: bool,
    },
    /// Replace a text on every node
    Set {
        name: String,
        /// The new text
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        text: Option<String>,
        /// Read the new text from this file, or from standard input with `-`
        #[arg(long, value_name = "PATH")]
        file: Option<PathBuf>,
        /// Refuse the change unless the text is at this revision
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Put back what a text was at an earlier revision
    Restore {
        name: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Send the compiled-in default again; the edit stays in the history
    Reset {
        name: String,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// What an index answers an agent whose call does not say: its fields, how many hits, how
    /// much of each string, a note, and whether the description carries hints. Set for all
    /// indexes, and for one where it differs. A call that says is answered as it asks.
    Shape {
        #[command(subcommand)]
        subcommand: ShapeCommand,
    },
}

#[derive(Subcommand)]
pub enum ShapeCommand {
    /// Every shape that is set
    List,
    /// What is set, what is in effect, and the earlier revisions
    Show {
        /// The index; the shape for all indexes when left out
        #[arg(default_value = "*", hide_default_value = true)]
        index: String,
    },
    /// Change the settings given, on every node; the others stay as they are
    Set {
        /// The index; the shape for all indexes when left out
        #[arg(default_value = "*", hide_default_value = true)]
        index: String,
        #[command(flatten)]
        settings: ShapeSettings,
        /// Refuse the change unless the shape is at this revision
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Put back what a shape was at an earlier revision
    Restore {
        /// The index; the shape for all indexes when left out
        #[arg(default_value = "*", hide_default_value = true)]
        index: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Set nothing; what was set stays in the history
    Reset {
        /// The index; the shape for all indexes when left out
        #[arg(default_value = "*", hide_default_value = true)]
        index: String,
        #[arg(long)]
        if_match: Option<u64>,
    },
}

#[derive(clap::Args)]
#[group(required = true, multiple = true)]
pub struct ShapeSettings {
    /// Fields a hit carries, comma-separated; on a named index only
    #[arg(long, value_name = "FIELDS")]
    fields: Option<String>,
    /// Hits returned
    #[arg(long)]
    limit: Option<usize>,
    /// Characters kept of each string in a hit
    #[arg(long)]
    chars: Option<usize>,
    /// A line returned with the index's answers; "" for none where all indexes have one
    #[arg(long)]
    note: Option<String>,
    /// Whether describe_index returns its operator and tokenizer hints
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    hints: Option<bool>,
    /// Settings to take out again, comma-separated
    #[arg(long, value_name = "SETTINGS", value_delimiter = ',')]
    unset: Vec<ShapeSetting>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ShapeSetting {
    Fields,
    Limit,
    Chars,
    Note,
    Hints,
}

impl ShapeSettings {
    /// `shape` with these settings changed.
    fn applied_to(self, mut shape: AnswerShape) -> AnswerShape {
        for setting in self.unset {
            match setting {
                ShapeSetting::Fields => shape.fields = None,
                ShapeSetting::Limit => shape.limit = None,
                ShapeSetting::Chars => shape.chars = None,
                ShapeSetting::Note => shape.note = None,
                ShapeSetting::Hints => shape.hints = None,
            }
        }
        AnswerShape {
            fields: self.fields.as_deref().map(split_ids).or(shape.fields),
            limit: self.limit.or(shape.limit),
            chars: self.chars.or(shape.chars),
            note: self.note.or(shape.note),
            hints: self.hints.or(shape.hints),
        }
    }
}

#[derive(Subcommand)]
pub enum GroupsCommand {
    /// Every group this key's scope covers, and the groups file's revision
    List,
    /// One group: its list as written, and what it reaches
    Show { group: String },
    /// Create a group, or replace its list; every key and tenant naming it follows
    Put {
        group: String,
        /// Index names, prefixes ending in `*` and other @groups, comma-separated. They
        /// replace the group's list
        #[arg(long = "indexes", value_name = "INDEX[,INDEX...]")]
        indexes: String,
        #[arg(long)]
        if_match: Option<u64>,
    },
    /// Remove a group; refused while a key, a tenant or another group names it
    Delete {
        group: String,
        #[arg(long)]
        if_match: Option<u64>,
    },
}

impl MintArgs {
    fn request(&self) -> KeyRequest {
        KeyRequest {
            role: match self.role {
                MintRole::Provisioner => "provisioner",
                MintRole::Maintainer => "maintainer",
                MintRole::Writer => "writer",
                MintRole::Reader => "reader",
            }
            .to_string(),
            label: self.label.clone(),
            allowed_indexes: self.indexes.as_deref().map(split_ids),
            index_overrides: None,
            expires_at: self.expires_at.clone(),
            limits: self.limits.limits(),
        }
    }
}

/// Hand over a key just minted the way `cameodb keygen` does: to a new 0600 file, or alone on
/// standard output with everything else on standard error, so redirecting stdout captures the
/// key and nothing else.
fn deliver_minted(minted: &MintedKey, key_out: Option<&std::path::Path>) -> Result<()> {
    let about = json!({
        "key_id": minted.key_id,
        "tenant": minted.tenant,
        "revision": minted.revision,
    });
    match key_out {
        Some(path) => {
            write_new_key_file(path, minted.key.expose())?;
            eprintln!("Key written to {} (mode 0600)", path.display());
        }
        None => {
            println!("{}", minted.key.expose());
            eprintln!("The key above is shown once and stored nowhere but as a digest.");
        }
    }
    eprintln!("{}", serde_json::to_string_pretty(&about)?);
    Ok(())
}

/// Create `path` holding `key`, readable by its owner alone, refusing to replace a file
/// already there: overwriting a key file is how a working client stops working.
fn write_new_key_file(path: &std::path::Path, key: &str) -> Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).with_context(|| {
        format!(
            "cannot create {} (it must not already exist)",
            path.display()
        )
    })?;
    writeln!(file, "{key}").with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

#[derive(Subcommand)]
pub enum AdminCommand {
    /// Memory management operations
    Memory {
        /// Memory operation to perform
        #[arg(value_enum)]
        operation: MemoryOperation,
        /// Force aggressive purge (ignore decay timers, purge all pages immediately)
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Index admin operations
    Index {
        /// Target index name
        index: String,
        /// Operation to perform
        #[arg(value_enum)]
        operation: IndexAdminOperation,
    },
    /// Worker pool statistics (queue depth, jobs completed, dispatch metrics)
    Workers,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum MemoryOperation {
    /// Show memory statistics (process + jemalloc)
    Stats,
    /// Trigger jemalloc memory purge
    Purge,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum IndexAdminOperation {
    /// Force commit the index writer
    Commit,
    /// Merge each shard's segments into one, dropping deleted documents; returns once started
    Merge,
    /// Evict the index writer from cache
    EvictWriter,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum SchemaOperation {
    /// Detect schema from CSV, JSON, JSONL, or NDJSON
    Detect,
    /// Detect schema and apply it to an index
    Load,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum DataOperation {
    /// Load CSV, JSON, JSONL, or NDJSON data into an index
    Load,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum Delimiter {
    /// Auto-detect using first line (default)
    Detect,
    /// Comma-separated
    Comma,
    /// Tab-separated
    Tab,
    /// Semicolon-separated
    Semicolon,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum ListResource {
    /// List all indexes (default)
    Indexes,
    /// Show details for a single index (requires a name)
    Index,
}

/// One `--id` value, which may name several ids: `--id b1,b2` and `--id b1 --id b2` are the same
/// request.
///
/// Commas rather than spaces, because a space-separated list would need quoting to survive the
/// shell and would be ambiguous against the positional index name. Blank segments are dropped, so
/// a trailing comma or a doubled one costs nothing.
///
/// Shared with the REPL, which parses its own flags: one rule, or the two syntaxes drift.
fn split_ids(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect()
}

/// The document ids a `delete` names, or `None` when it names none and therefore means the index.
///
/// Both sources are read together so `--id` and `--ids-file` compose; a file that contains no ids
/// is an error rather than a silent fall-through to deleting the index, which is the one mistake
/// this command must not make quietly.
///
/// A `--id` value may name several ids at once, comma-separated. A file line may not: it is one
/// id, taken whole. That asymmetry is deliberate — an id containing a comma is a legal id, and
/// the file is where it can still be named.
///
/// The rule is uniform in the direction that matters: naming ids in *any* form and yielding none
/// is an error, and only naming none at all means the index.
fn collect_delete_ids(ids: &[String], ids_file: Option<&str>) -> Result<Option<Vec<String>>> {
    let mut named: Vec<String> = ids.iter().flat_map(|value| split_ids(value)).collect();

    // `--id` was given and named nothing usable — `--id ,` or `--id ""`. Falling through would
    // delete the *index*, which is the one direction this command must never take by accident,
    // and it is the same refusal an ids file with no ids gets below.
    if !ids.is_empty() && named.is_empty() {
        return Err(anyhow!(
            "--id named no document ids; refusing to fall back to deleting the index"
        ));
    }

    if let Some(path) = ids_file {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("Failed to read ids from '{}'", path))?;
        let from_file: Vec<String> = contents
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_string)
            .collect();
        if from_file.is_empty() {
            return Err(anyhow!(
                "'{}' contains no ids; refusing to fall back to deleting the index",
                path
            ));
        }
        named.extend(from_file);
    }

    named.retain(|id| !id.is_empty());
    Ok((!named.is_empty()).then_some(named))
}

/// Delete what `query` matches and print the answer; a refusal past the limit is printed with
/// its count and fails the command, so a script stops there.
pub(crate) async fn delete_by_query(
    client: &CameoClient,
    index: &str,
    query: &str,
    options: &DeleteByQueryOptions,
) -> Result<()> {
    let answer = client.delete_by_query(index, query, options).await?;
    print_json(&answer)?;
    if answer["code"] == "delete_limit_exceeded" {
        return Err(anyhow!(
            "nothing was deleted: the query matches {} documents, above the limit of {}; run it \
             again with --confirm to delete them",
            answer["matched"],
            answer["max_docs"]
        ));
    }
    Ok(())
}

/// Delete one document or many, choosing the endpoint that fits.
///
/// One id goes to the single-document route so the answer names the shard that served it; more
/// than one goes to the bulk route, which groups them by shard and takes one transaction each.
async fn delete_named_documents(
    client: &CameoClient,
    index: &str,
    ids: &[String],
    routing_key: Option<&str>,
) -> Result<JsonValue> {
    if let [only] = ids {
        return client.delete_document(index, only, routing_key).await;
    }

    let entries: Vec<JsonValue> = ids
        .iter()
        .map(|id| match routing_key {
            Some(key) => json!({"id": id, "routing_key": key}),
            None => json!(id),
        })
        .collect();
    client.delete_documents(index, &entries).await
}

/// The client's top-level commands, as its grammar names them. Each also runs without the word
/// `client`, and `cameodb` asks here which they are.
pub fn command_names() -> Vec<String> {
    <ClientCli as clap::CommandFactory>::command()
        .get_subcommands()
        .map(|command| command.get_name().to_string())
        .collect()
}

pub async fn run_cli() -> Result<()> {
    let raw_args: Vec<String> = std::env::args().collect();
    let program = raw_args
        .first()
        .cloned()
        .unwrap_or_else(|| "cameodb".to_string());

    let mut filtered_args = Vec::with_capacity(raw_args.len());
    filtered_args.push(program);

    // Drop the first occurrence of "client" (if any) so users can run
    // `cameodb client ...`, `cameodb -i client`, etc.
    let mut client_removed = false;
    for arg in raw_args.into_iter().skip(1) {
        if !client_removed && arg == "client" {
            client_removed = true;
            continue;
        }
        filtered_args.push(arg);
    }

    let cli = ClientCli::parse_from(filtered_args);

    let normalized_connect = normalize_connect_target(&cli.connect)?;
    let trust = TlsTrust {
        insecure_server: cli.insecure,
        insecure_source: cli.insecure_source,
    };
    let auth = ClientAuth {
        credential: resolve_credential(&cli)?,
        allow_plaintext: cli.allow_plaintext_key,
    };

    if cli.interactive {
        return run_interactive_shell(normalized_connect, trust, auth).await;
    }

    let client = CameoClient::new_with_options(&normalized_connect, trust, auth)?;

    let command = cli.command.ok_or_else(|| {
        anyhow!(
            "No command provided. Provide a subcommand (e.g. `health`) or use --interactive/-i."
        )
    })?;

    match command {
        ClientCommand::Health => {
            let health = client.health().await?;
            print_json(&health)?;
        }
        ClientCommand::List {
            resource,
            name,
            extended,
            data_size,
        } => {
            handle_list_command(&client, resource, name, data_size, extended).await?;
        }
        ClientCommand::Search {
            index,
            query,
            limit,
            offset,
            min,
            max,
            values,
            top,
        } => {
            if query.trim().is_empty() {
                anyhow::bail!("Query cannot be empty");
            }
            // Inline `return`, `limit`, `offset` and `sort` are read by the server, which owns
            // the one definition of where a modifier run may appear. The flags here win over
            // the inline form, which is what lets a caller page through a query it did not
            // write itself.
            let metrics = (!min.is_empty() || !max.is_empty() || !values.is_empty()).then_some(
                storage::MetricsSpec {
                    min,
                    max,
                    values,
                    top,
                },
            );
            let results = client
                .search_request(
                    &index,
                    &SearchRequest {
                        query,
                        limit,
                        offset,
                        metrics,
                        ..Default::default()
                    },
                )
                .await?;
            print_json(&results)?;
        }
        ClientCommand::Schema {
            operation,
            args,
            index,
            delimiter,
            id,
            report,
        } => {
            let id = id.as_deref().map(IdSpec::parse).transpose()?;
            let (index, file) = schema_targets(operation, args, index)?;
            match operation {
                SchemaOperation::Detect if report => {
                    print!(
                        "{}",
                        report_source(&client, &file, delimiter, id.as_ref()).await?
                    );
                }
                SchemaOperation::Detect => {
                    let schema_json =
                        detect_schema_from_source(&client, &file, delimiter, id.as_ref()).await?;
                    print_json(&schema_json)?;
                }
                SchemaOperation::Load => {
                    let index_name = index
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            anyhow!("Index name is required. Usage: schema load <index> <file>")
                        })?;

                    if report {
                        return Err(anyhow!("--report applies to schema detect"));
                    }
                    let schema_json =
                        detect_schema_from_source(&client, &file, delimiter, id.as_ref()).await?;
                    client.put_index_config(index_name, &schema_json).await?;
                    println!("Schema applied to index '{}'", index_name);
                }
            }
        }
        ClientCommand::Data {
            operation,
            index,
            file,
            delimiter,
            batch_size,
            parallel,
            id,
            recreate,
        } => match operation {
            DataOperation::Load => {
                let id = id.as_deref().map(IdSpec::parse).transpose()?;
                load_data_from_source(
                    &client,
                    &index,
                    &file,
                    delimiter,
                    LoadPace {
                        batch_size,
                        parallel: usize::from(parallel),
                    },
                    id.as_ref(),
                    recreate,
                )
                .await?;
            }
        },
        ClientCommand::Delete {
            index,
            ids,
            ids_file,
            routing_key,
            delete_schema,
            query,
            dry_run,
            confirm,
            max_docs,
            refresh,
        } => {
            if let Some(query) = query {
                if !ids.is_empty() || ids_file.is_some() || delete_schema {
                    return Err(anyhow!(
                        "--query deletes what it matches; it does not combine with --id, \
                         --ids-file or --delete-schema"
                    ));
                }
                let options = DeleteByQueryOptions {
                    max_docs,
                    confirm,
                    dry_run,
                    refresh,
                };
                return delete_by_query(&client, &index, &query, &options).await;
            }
            if dry_run || confirm || refresh || max_docs.is_some() {
                return Err(anyhow!(
                    "--dry-run, --confirm, --max-docs and --refresh go with --query"
                ));
            }
            let named = collect_delete_ids(&ids, ids_file.as_deref())?;
            match named {
                Some(named) => {
                    if delete_schema {
                        return Err(anyhow!(
                            "--delete-schema deletes the index, which is not what naming \
                             documents asks for; drop one of the two"
                        ));
                    }
                    let result =
                        delete_named_documents(&client, &index, &named, routing_key.as_deref())
                            .await?;
                    print_json(&result)?;
                }
                None => {
                    let result = client.delete_index(&index, delete_schema).await?;
                    print_json(&result)?;
                }
            }
        }
        ClientCommand::Admin { subcommand } => match subcommand {
            AdminCommand::Memory { operation, force } => match operation {
                MemoryOperation::Stats => {
                    let result = client.admin_memory_stats().await?;
                    print_json(&result)?;
                }
                MemoryOperation::Purge => {
                    let result = client.admin_memory_purge(force).await?;
                    print_json(&result)?;
                }
            },
            AdminCommand::Index { index, operation } => match operation {
                IndexAdminOperation::Commit => {
                    let result = client.admin_index_commit(&index).await?;
                    print_json(&result)?;
                }
                IndexAdminOperation::Merge => {
                    let result = client.admin_index_merge(&index).await?;
                    print_json(&result)?;
                }
                IndexAdminOperation::EvictWriter => {
                    let result = client.admin_index_evict_writer(&index).await?;
                    print_json(&result)?;
                }
            },
            AdminCommand::Workers => {
                let result = client.admin_worker_stats().await?;
                print_json(&result)?;
            }
        },
        ClientCommand::Keys { subcommand } => match subcommand {
            KeysCommand::List => print_json(&client.list_keys().await?)?,
            KeysCommand::Create(mint) => {
                let minted = client.create_key(&mint.request(), mint.if_match).await?;
                deliver_minted(&minted, mint.key_out.as_deref())?;
            }
            KeysCommand::SetIndexes {
                key_id,
                indexes,
                if_match,
            } => print_json(
                &client
                    .update_key_indexes(&key_id, &split_ids(&indexes), if_match)
                    .await?,
            )?,
            KeysCommand::Update { key_id, patch } => print_json(
                &client
                    .update_key(&key_id, &patch.request()?, patch.if_match)
                    .await?,
            )?,
            KeysCommand::Revoke { key_id, if_match } => {
                print_json(&client.revoke_key(&key_id, if_match).await?)?
            }
        },
        ClientCommand::Tenants { subcommand } => match subcommand {
            TenantsCommand::List => print_json(&client.list_tenants().await?)?,
            TenantsCommand::Show { tenant } => print_json(&client.get_tenant(&tenant).await?)?,
            TenantsCommand::Put {
                tenant,
                max_indexes,
                max_bytes,
                max_keys,
                indexes,
                read_shares,
                suspend,
                resume,
                limits,
                no_limits,
                if_match,
            } => {
                let request = TenantRequest {
                    max_indexes,
                    max_bytes,
                    max_keys,
                    allowed_indexes: indexes.as_deref().map(split_ids),
                    read_shares: read_shares.as_deref().map(split_ids),
                    disabled: match (suspend, resume) {
                        (true, _) => Some(true),
                        (_, true) => Some(false),
                        _ => None,
                    },
                    limits: match (limits.limits(), no_limits) {
                        (Some(limits), _) => Some(limits),
                        (None, true) => Some(RateLimits::default()),
                        (None, false) => None,
                    },
                };
                print_json(&client.put_tenant(&tenant, &request, if_match).await?)?
            }
            TenantsCommand::Delete { tenant, if_match } => {
                client.delete_tenant(&tenant, if_match).await?;
                eprintln!("Tenant '{tenant}' deleted");
            }
            TenantsCommand::CreateKey { tenant, mint } => {
                let minted = client
                    .create_tenant_key(&tenant, &mint.request(), mint.if_match)
                    .await?;
                deliver_minted(&minted, mint.key_out.as_deref())?;
            }
            TenantsCommand::SetKeyIndexes {
                tenant,
                key_id,
                indexes,
                if_match,
            } => print_json(
                &client
                    .update_tenant_key_indexes(&tenant, &key_id, &split_ids(&indexes), if_match)
                    .await?,
            )?,
            TenantsCommand::UpdateKey {
                tenant,
                key_id,
                patch,
            } => print_json(
                &client
                    .update_tenant_key(&tenant, &key_id, &patch.request()?, patch.if_match)
                    .await?,
            )?,
            TenantsCommand::RevokeKey {
                tenant,
                key_id,
                if_match,
            } => print_json(&client.revoke_tenant_key(&tenant, &key_id, if_match).await?)?,
            TenantsCommand::Adopt { tenant, index } => {
                print_json(&client.adopt_index(&tenant, &index).await?)?
            }
            TenantsCommand::Release { tenant, index } => {
                print_json(&client.release_index(&tenant, &index).await?)?
            }
        },
        ClientCommand::Studio { subcommand } => studio::run(&client, subcommand).await?,
        ClientCommand::Mcp { subcommand } => match subcommand {
            McpCommand::List { edited } => {
                let mut listing = client.list_mcp_texts().await?;
                if edited && let Some(texts) = listing["texts"].as_array_mut() {
                    // An edit the node cannot send any more is not `edited`, and is one to look at.
                    texts.retain(|text| {
                        text["edited"] == json!(true) || text["problem"].is_string()
                    });
                }
                print_json(&listing)?
            }
            McpCommand::Show { name, raw, default } => {
                let text = client.get_mcp_text(&name).await?;
                match (raw, default) {
                    (false, _) => print_json(&text)?,
                    (true, false) => println!("{}", text.text),
                    // No `default` in the answer means the text sent now is the default.
                    (true, true) => println!("{}", text.default.unwrap_or(text.text)),
                }
            }
            McpCommand::Set {
                name,
                text,
                file,
                if_match,
            } => {
                let text = match (text, file) {
                    (Some(text), _) => text,
                    (None, Some(path)) if path.as_os_str() == "-" => {
                        std::io::read_to_string(std::io::stdin())
                            .context("Failed to read the text from standard input")?
                    }
                    (None, Some(path)) => fs::read_to_string(&path)
                        .with_context(|| format!("Failed to read {}", path.display()))?,
                    (None, None) => return Err(anyhow!("Usage: mcp set <name> <text>")),
                };
                print_json(&client.set_mcp_text(&name, &text, if_match).await?)?
            }
            McpCommand::Restore {
                name,
                revision,
                if_match,
            } => print_json(&client.restore_mcp_text(&name, revision, if_match).await?)?,
            McpCommand::Reset { name, if_match } => {
                print_json(&client.reset_mcp_text(&name, if_match).await?)?
            }
            McpCommand::Shape { subcommand } => match subcommand {
                ShapeCommand::List => print_json(&client.list_answer_shapes().await?)?,
                ShapeCommand::Show { index } => {
                    print_json(&client.get_answer_shape(&index).await?)?
                }
                ShapeCommand::Set {
                    index,
                    settings,
                    if_match,
                } => {
                    // The route takes a whole shape. Held to the revision read here, so a change
                    // made meanwhile is refused and not undone.
                    let held = client.get_answer_shape(&index).await?;
                    let shape = settings.applied_to(held.shape);
                    let if_match = if_match.or(Some(held.revision));
                    print_json(&client.set_answer_shape(&index, &shape, if_match).await?)?
                }
                ShapeCommand::Restore {
                    index,
                    revision,
                    if_match,
                } => print_json(
                    &client
                        .restore_answer_shape(&index, revision, if_match)
                        .await?,
                )?,
                ShapeCommand::Reset { index, if_match } => {
                    print_json(&client.reset_answer_shape(&index, if_match).await?)?
                }
            },
        },
        ClientCommand::Groups { subcommand } => match subcommand {
            GroupsCommand::List => print_json(&client.list_groups().await?)?,
            GroupsCommand::Show { group } => print_json(&client.get_group(&group).await?)?,
            GroupsCommand::Put {
                group,
                indexes,
                if_match,
            } => print_json(
                &client
                    .put_group(&group, &split_ids(&indexes), if_match)
                    .await?,
            )?,
            GroupsCommand::Delete { group, if_match } => {
                print_json(&client.delete_group(&group, if_match).await?)?
            }
        },
    }

    Ok(())
}

fn print_json<T: Serialize>(val: &T) -> Result<()> {
    let pretty = serde_json::to_string_pretty(val)?;
    let value: JsonValue = serde_json::from_str(&pretty)?;
    match colored_json::to_colored_json_auto(&value) {
        Ok(colored) => {
            println!("{}", colored);
        }
        Err(_) => {
            println!("{}", pretty);
        }
    }
    Ok(())
}

/// The index and file `schema` names: `detect <file>`, `load <index> <file>`, or — as it was
/// first written — `load <file> --index <index>`.
fn schema_targets(
    operation: SchemaOperation,
    args: Vec<String>,
    index: Option<String>,
) -> Result<(Option<String>, String)> {
    let mut args = args.into_iter();
    let (first, second) = (args.next(), args.next());
    match (operation, first, second) {
        (SchemaOperation::Detect, Some(file), None) => Ok((index, file)),
        (SchemaOperation::Detect, _, _) => Err(anyhow!("Usage: schema detect <file>")),
        (SchemaOperation::Load, Some(named), Some(file)) => match index {
            Some(flag) if flag != named => Err(anyhow!(
                "schema load names two indexes, '{named}' and --index '{flag}'"
            )),
            _ => Ok((Some(named), file)),
        },
        (SchemaOperation::Load, Some(file), None) => Ok((index, file)),
        (SchemaOperation::Load, None, _) => Err(anyhow!("Usage: schema load <index> <file>")),
    }
}
