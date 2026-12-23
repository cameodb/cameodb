# CameoDB Client CLI

An interactive command-line client for CameoDB with rich ergonomics, persistent history, and index-aware completions. Built with Rustyline on top of the CameoDB HTTP SDK, it is designed for day-to-day cluster administration and exploratory search.

## ✨ Capabilities

- **Interactive REPL** with prompt `cameodb@<host> ▶`
- **Persistent history** stored at `~/.cameodb/client_history`
- **Command completion** for:
  - Top-level commands (`health`, `list`, `search`, `connect`, ...)
  - `list index` suggestions for known indexes
  - `search <index>` field completions with type hints (e.g., `title: [text]`)
  - Subcommands of `list`, `schema`, `data`, `admin` and `key`, and file paths for the commands that read one
  - Flags and their values (`--data-size`, `--delimiter comma`), offered by position
- **Completed words close themselves**: a word the command continues past arrives with its space, so one Tab settles the word and the next moves on to the position after it. A word that ends the command stays bare.
- **Field-aware caching** that fetches schema metadata and surfaces field types
- **Smart index cache refresh** after `connect`, `list index`, and `list indexes`
- **Robust Rustyline navigation** (arrow keys, Home/End, Ctrl-R reverse search)
- **Inline modifiers** (`return`, `limit`, `sort`) passed straight through to the server, which owns where a modifier run may appear
- **Safe async/blocking isolation** via Tokio + `spawn_blocking`
- **Colorized JSON output** for all responses (similar to `jq`), with plain fallback

## 🚀 Getting Started

```bash
# Single binary distribution includes the client subcommand
cargo run --bin cameodb -- client -i

# Once built/installed, run the same binary directly
./target/debug/cameodb client -i
```

Flags:
- `--connect http://host:port` – default `http://localhost:9480`
- `--interactive` / `-i` – launch the REPL
- `--insecure` – accept an unverified TLS certificate on the **server connection** (for a self-signed cert you issued yourself, on a node you control)
- `--insecure-source` – skip certificate validation for **remote schema/data sources** only

The two flags are deliberately separate and neither implies the other: accepting an
untrusted data source must not also stop verifying the connection carrying your writes.

### TLS/HTTPS Support

The client supports HTTPS connections with TLS certificate validation:

```bash
# Connect to HTTPS server with valid certificate
cameodb client -i --connect https://cameodb.example.com

# Connect to HTTPS server with self-signed certificate (development only)
cameodb client -i --connect https://localhost:9480 --insecure
```

**`--insecure-source` for remote sources:**
```bash
# Fetch a schema from an external HTTPS URL whose certificate does not validate
cameodb client schema detect https://external.com/schema.csv --insecure-source

# Same for a data load
cameodb client data load myindex https://external.com/data.csv --insecure-source
```

## 🧭 Available Commands

| Command | Description |
| --- | --- |
| `health` | Fetch `_cluster/health` and pretty-print response |
| `list indexes` | List all indexes with stats + cached field names |
| `list index <name>` | Show detailed stats and schema for one index |
| `search <index> <query>` | Run hybrid search. The query may end in a run of `return`/`limit`/`sort` clauses plus `min(field)`/`max(field)` for the lowest and highest value of a numeric or date field over every match; the subcommand also takes `--limit N`, and `--min FIELD` / `--max FIELD` (repeatable) for the same |
| `schema detect <file> [--delimiter ...] [--id COL[,COL...]] [--report]` | Detect schema from CSV/TSV/JSON/JSONL/NDJSON (auto or forced delimiter, supports compression & HTTP(S)); `--report` explains each column and the keys found |
| `schema load <index> <file> [--delimiter ...] [--id COL[,COL...]]` | Detect schema from CSV/TSV/JSON/JSONL/NDJSON, or read a schema file, and apply it to an index (supports compression & HTTP(S)) |
| `data load <index> <file> [--delimiter ...] [--batch-size N] [--parallel N] [--id COL[,COL...]] [--recreate]` | Ingest CSV/TSV/JSON/JSONL/NDJSON data in batches, up to N at once (supports compression & HTTP(S)) |
| `delete <index> --id <ID[,ID…]> [--routing-key K]` | Delete documents by id (comma-separated, or `--ids-file <PATH>` for one id per line) |
| `delete <index> --query '<query>' [--dry-run] [--confirm] [--max-docs N] [--refresh]` | Delete the documents a query matches: exact clauses only (`status:expired`, `port:[1 TO 1024]`, `company:"Acme Corp"`). Past the limit it prints the count, deletes nothing and exits non-zero; `--confirm` deletes them |
| `delete <index> [--delete-schema]` | Delete an index; prompts `Delete index "<name>"? [yes/NO]:` and only proceeds on `yes` |
| `admin memory stats` / `admin memory purge [--force]` | Read memory statistics / trigger a jemalloc purge |
| `admin index <name> commit` / `evict-writer` | Force a commit across the index's shards / evict its writers from cache |
| `admin workers` | Worker pool: jobs per worker, core placement, dispatch counters |
| `key file <path>` / `key show` / `key clear` | Change, inspect, or drop the API key mid-session (bound to the origin it was given for) |
| `connect <host[:port]>` | Switch target server and refresh cache |
| `help` | Display built-in command reference |
| `exit` / `quit` / `\q` | Leave the REPL |

### Data & Schema helpers

- `schema detect <file> [--delimiter detect|comma|tab|semicolon] [--id COL[,COL...]] [--report]` – auto-detect schema from CSV, TSV, JSON, JSONL, or NDJSON. Supports local files and HTTP(S) URLs. Automatically decompresses Gzip (.gz/.gzip) and Zip archives. `--report` prints what was scanned, the keys found unique, and why each column got its type, instead of the schema.
- `schema load <index> <file> [--delimiter ...] [--id ...]` – detect schema from CSV, TSV, JSON, JSONL, or NDJSON, or read a schema file, and apply it to an index. Supports local files and HTTP(S) URLs. Automatically decompresses Gzip (.gz/.gzip) and Zip archives.
- `data load <index> <file> [--delimiter ...] [--batch-size N] [--parallel N] [--id ...] [--recreate]` – ingest CSV, TSV, JSON, JSONL, or NDJSON data in batches. Supports local files and HTTP(S) URLs. Automatically decompresses Gzip (.gz/.gzip) and Zip archives. Default batch size is 4000 documents.
  - `--parallel N` (1 to 16, default 1) keeps up to N batches in flight; 4 halved the load of a 5.2 GB file on a 3-node cluster. A batch repeating an id sent before waits for the batches ahead of it, so the later row still replaces the earlier one.
  - `--id COL[,COL...]` names the column, or the columns joined with `|` in order, whose values make each document's id; the index records it and later loads use it without the flag. Rows repeating an id replace the earlier document.
  - A rate limit slows a load down rather than failing it. A batch refused `429` part-way is resumed after the wait the node gives (`Retry-After`), sending only the lines it did not write, so no row is written twice; every other request refused `429` is sent again after its wait. A wait past five minutes, or twenty refusals in a row with nothing written, ends the load with the `429`.
  - A load that stops says how many rows went in, which lines it had sent that were not written, and which may have been written or not because the connection broke or the node did not say. Loading those again is safe when the rows have ids of their own: each replaces the row with its id.
  - A load that left documents out loads the rest, prints its totals and the first reasons of each batch, and exits with an error, so a script can tell it from a whole one. Documents the node refused will be refused again until the source or the schema changes.
  - `--recreate` deletes the index's documents first, keeping its schema, and loads again — what a change of id needs on an index that holds documents. A field's type or tokenizer is changed with the documents gone and the edited schema applied before the load: `delete <index>` (keeps the schema), `schema load <index> schema.json`, then `data load`.

### How a source is scanned

Before anything is sent, the loader scans the source to type its columns. A local file up to 1 GB
is read whole; a larger one from the head, until the column types stop changing, then in blocks
spread over the rest — within a 10-second budget. A compressed or remote source is read from the
head only. Every value is classified strictly, so a column holding one non-number among its
numbers is text, a code with leading zeros stays text, a list written into a cell (`['a', 'b']`)
becomes several values of one field, and a column with few distinct values repeated often becomes
a `string` category; other identifier-like columns become `text` with the `raw` tokenizer.
`schema detect --report` shows all of it.

A header can name a column's type instead: `publication_date.date`, `price.f64`, `code.string`.
The hint is what follows the last dot, read by the same type names a schema's `field_type` takes
(`u64`/`unsigned`, `string`/`exact`, `datetime`, `bytes`, …), and only when it names one — so
`geo.lat` and `geo.lon` are two columns with those names, and `geo.lat.f64` is a hinted `geo.lat`.

A load into an index that already has a schema reads only the first batch of rows ahead: its
fields are typed and its id is recorded, and the batch settles what a schema does not hold — the
order a column writes its numeric dates in, and whether it holds lists. When the batch leaves
either a guess — dates that read either way round, a column with no value yet, a JSON field the
schema declares but the batch never showed — or the id has to be chosen by its values (an index
recording none, a source without an `id` column), the source is sampled from the head and in
spread blocks instead. `--id` naming another id than the index records means a new schema, and a
full scan. With `--recreate` the documents are deleted only after the source has been read and
its id settled, so a load that cannot run leaves the index as it was.

### How CSV/TSV cells are read

A delimited file has no types, so each cell is read by the type of the field it lands in: the
index's field for that column when it has one, and otherwise the type the scan gave the column —
also when the index exists but has no field for it, so the node creates that field with the type
the scan reported. Nothing is sent until the scan has settled how every column is read.

| Field type | Cell handling |
|---|---|
| `text`, `string` | Sent as written (trimmed): `007` stays `007`, `NA` stays `NA` |
| `i64`, `u64`, `f64`, `date`, `boolean`, `ip` | `NA`, `N/A`, `#N/A`, `NaN`, `null`, `None`, `nil` and `-` (any case) mean *no value*: the row loads without that field |
| `date` | Sent as text whenever the text is a date, so `20240315` and `2024` are dates, not seconds since 1970; a number the node does not read as a date string (seconds before 2000, or negative) is sent as epoch seconds. The accepted shapes are listed in the [date handling reference](../server/README.md#71-write-path-date-normalization) |
| `boolean` | `true`/`false`, `yes`/`no`, `y`/`n`, `1`/`0`, in any case; a blank cell is *no value*, never `false` |
| a list column (`text[]`) | `['a', 'b']` or `["a", "b"]` sent as an array: each element is a value of the field, matched on its own |
| a column the scan could not type (no value in the sample) | Read by its look: numbers, booleans, else text |

**Date order.** The node reads a slash date month first (`03/04/2024` is March 4th) and a dotted
date day first (`03.04.2024` is April 3rd). The loader decides per date column, and per separator,
from its sample: a column holding a value only the other order can read and none only the node's
order can is written the other way round, and its dates are sent as ISO, with a line saying which
column was read that way.

| Column's sample holds | Read as | Sent as |
|---|---|---|
| `15/03/2024` and no `03/15/2024`-style value | slashes day first | `03/04/2024` → `2024-04-03`, `15/03/2024 16:13` → `2024-03-15 16:13` |
| `03.15.2024` and no `15.03.2024`-style value | dots month first | `03.04.2024` → `2024-03-04` |
| no such value, or both kinds | the node's order | as written |

When a column keeps the node's order, a date only the other order can read is refused with its
line. The same decision types the column when `schema detect` or `schema load` samples the file,
so a day-first slash column is detected as a `date`.

**Refusals** are reported with the file line the row starts on — right for LF and CRLF files,
quoted fields spanning lines, and blank lines — and counted in the closing `loaded=… failed=…`.

### 🗜️ Compression & Remote Sources

The CLI client features robust support for compressed data and remote HTTP(S) sources:

- **Compression Formats:** Automatically detects and decompresses `Gzip (.gz/.gzip)` and `Zip` archives on the fly.
- **HTTP(S) Streaming:** Load data directly from public URLs (e.g., Hugging Face datasets, S3 presigned URLs) without downloading locally first.
- **Zero-Copy Processing:** Decompression happens in-memory for optimal performance.

**Examples:**
```bash
# Load from a compressed remote JSONL dataset
cameodb client data load hugdata https://huggingface.co/datasets/.../data.jsonl.gz

# Load from a local Zip archive
cameodb client schema detect ./data/archive.zip
```

## ⌨️ Completion & History

- Completions are context-aware:
  - Empty line → show commands
  - `list <TAB>` → `indexes`, `index`
  - `list index <TAB>` → known index names
  - `search <index> <TAB>` → field names with `[type]` hints
- History file resides at `~/.cameodb/client_history` and is automatically created.

## 🧠 Index Metadata Cache

The session maintains an `Arc<RwLock<HashMap<String, IndexMetadata>>>` that stores:
- `fields: Vec<FieldInfo>` where every entry includes `{ name, field_type }`

Cache refresh occurs:
1. On REPL startup
2. After `connect` / `conn`
3. After successful `list indexes`
4. After `list index <name>`

This enables:
- Tab completion of index names/fields
- Field type hints for search clauses

## 🔍 Search UX Enhancements

- Commands accept optional numeric limit either as a flag (`--limit 10` or `-l 10`) or inline at the end of the query (`search books author:doe 15`).
- Field completions insert `field_name:` so you can immediately type values.
- Boolean fields display `[true/false]` hints to avoid mis-typed literals.
- Field hints surface human-friendly labels (`[numeric]`, `[decimal]`, `[text]`, `[exact]`, `[true/false]`).
- Leading modifiers (`+required`, `-excluded`, `!prohibited`) are preserved when completing field names.

### Query syntax shortcuts

The CLI mirrors Tantivy's query parser (see [docs](https://docs.rs/tantivy/latest/tantivy/query/struct.QueryParser.html)) and the REPL helps with these patterns:

| Syntax | Example | Notes |
| --- | --- | --- |
| Field scoping | `title:rust` | A dotted field name is written unescaped (`k8s.node:worker-1`); a path into a json field is not queryable. |
| Phrase | `"hybrid search"` | Requires fields indexed with positions. |
| Boolean | `foo AND bar`, `foo OR -bar` | Unary `+`/`-` preserved via completion. |
| Range / comparisons | `price:[10 TO 20]`, `rating:>=4` | Hinter ignores `> < = !` so hints still show. |
| Prefix | `tag:rust*` | Type `*` manually after completion. Rewritten to a lexicographic range; one term, and the field is required. |
| Boost | `title:rust^2` | Manual entry; CLI does not alter caret syntax. |
| Sort | `sort field:desc` | Numeric and date fields need the `fast` flag; text and string sort approximately. Order optional (defaults to `asc`). |

**Keyword case:** `AND`, `OR`, `NOT`, `TO` and `IN` are keywords in uppercase only. Lowercase is query text — `to` and `in` break the clause around them and are reported in `_discarded_clauses`, but `and`, `or` and `not` are searched for as words and silently change what the query means (`a not b` matches everything).

If Tantivy adds more operators, update this table and (optionally) extend the completer to understand them.

### Inline query modifiers

CameoDB supports inline modifiers in the query string for convenience:

| Modifier | Syntax | Example | Description |
| --- | --- | --- | --- |
| Return fields | `return field1,field2` | `title:rust return title,author` | Project only specific fields |
| Limit results | `limit N` | `title:rust limit 10` | Limit number of results. Use `limit 0` for count-only queries (returns total_hits without documents) |
| Sort results | `sort field:order` | `title:rust sort year:desc` | Sort by FAST field |

**Modifier rules:**
- The clauses form one run at the end of the query, with query text in front of them. Elsewhere the keyword is searched for as a word, so `find tax return forms` is four terms and `* limit 10` is how to ask for a bare limit.
- A field list needs a comma between names, a limit needs a number, and a sort order must be exactly `asc` or `desc`. A run that does not parse stays in the query rather than being applied in part.
- Naming a field the index does not have is reported in `_discarded_clauses`.

**Sorting details:**
- Numeric and date fields (`u64`, `i64`, `f64`, `date`) need the `fast` flag, which `list index` reports
- Text and string fields sort approximately: the top `2 × limit` matches by relevance are collected and then ordered alphabetically
- Order is `asc` unless `desc` is given
- The completer offers sortable fields with their `:asc`/`:desc` suffixes, and `return` fields with their commas
- Example: `search books title:rust sort publication_year:asc limit 20`

**Combined Example:**
```bash
search books +title:rust +publication_date:[2020 TO *] return title,author,year limit 10 sort year:desc
```

### Date field queries

CameoDB automatically normalizes date literals in search queries to match the indexed format. You can use **naive date formats** directly without manual RFC3339 conversion:

**Supported Date Query Formats:**

| Input Format | Example Query | Normalized To | Use Case |
| --- | --- | --- | --- |
| Year-month | `publication_date:2024-06` | `publication_date:2024-06-01T00:00:00Z` | Match documents from a specific month |
| Year-only | `publication_date:2024` | `publication_date:2024-01-01T00:00:00Z` | Match documents from a specific year |
| Date-only | `publication_date:2024-01-05` | `publication_date:2024-01-05T00:00:00Z` | Match documents from a specific day |
| Naive datetime | `publication_date:2024-01-05 12:00:00` | `publication_date:2024-01-05T12:00:00Z` | Match documents at a specific time |
| RFC3339 | `publication_date:2024-01-05T12:00:00Z` | No change | Already normalized |

**Range Queries:**

```bash
# All documents from 2001 onwards
search books publication_date:[2001 TO *]

# Documents between 2001 and 2014 (inclusive start of each year)
search books publication_date:[2001 TO 2014]

# Documents from a specific date range
search books publication_date:[2020-01-01 TO 2020-12-31]

# Documents from a specific month range
search books publication_date:[2020-06 TO 2020-12]

# Documents from a specific month to present
search books publication_date:[2024-06 TO *]
```

**Comparison Queries:**

```bash
# Documents published after 2011
search books publication_date:>2011

# Documents published before 2009-01-01
search books publication_date:<2009-01-01

# Documents published on or after a specific date
search books publication_date:>=2020-06-15

# Documents published after a specific month
search books publication_date:>2024-06

# Documents published before a specific month
search books publication_date:<2020-12
```

**Combined Queries:**

```bash
# Recent Rust books
search books +title:rust +publication_date:[2020 TO *]

# Classic database books
search books +title:database +publication_date:<2000

# Books from a specific year
search books +title:programming +publication_date:2024

# Books from a specific month
search books +title:machine +publication_date:2024-06
```

**Important Notes:**
- All naive dates are interpreted as **UTC midnight** for date-only, year-month, and year-only inputs
- Naive datetime inputs (without timezone) are assumed to be **UTC**
- The server automatically normalizes your input before querying Tantivy
- Original document JSON is preserved exactly as written (normalization only affects indexing and search)

## 🛡️ Async + Blocking Safety

- All HTTP calls remain async (`reqwest::Client`).
- Blocking Rustyline loop runs inside `tokio::task::spawn_blocking` to keep the runtime healthy.
- Cache refreshes perform HTTP fetches without holding locks (build updates first, then swap into `RwLock`).

## 🧪 Development

```bash
# Lint the client crate
cargo clippy -p client --all-targets

# Run tests
cargo test -p client
```

## 📚 Related Files

- `crates/client/src/cli/` – commands, the interactive shell, and the source scan and load
- `crates/client/src/sdk.rs` – HTTP client wrapper for CameoDB API
- `crates/client/Cargo.toml` – dependencies (`rustyline`, `dirs`, `reqwest`, `flate2`, `zip`, ...)
- `examples/` – the book summaries and TED talks datasets, loaded with `data load` or with the Python scripts there, which reshape values by hand (see `examples/README.md`)

---
The client is ready for cluster operators and developers to explore indexes, run searches, and inspect schemas with ergonomic completions and safe async runtime integration.
