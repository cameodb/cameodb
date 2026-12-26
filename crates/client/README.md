# CameoDB Client CLI

The command-line client of CameoDB: one-shot commands for scripts and administration, and an interactive shell with history and index-aware completion. Both are built on the HTTP SDK in the same crate.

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
- **Inline modifiers** (`return`, `limit`, `sort` and [the rest](#inline-query-modifiers)) passed straight through to the server, which owns where a modifier run may appear
- **Colorized JSON output** for all responses (similar to `jq`), with plain fallback

## 🚀 Getting Started

```bash
# Single binary distribution includes the client subcommand
cargo run --bin cameodb -- client -i

# Once built/installed, run the same binary directly
./target/debug/cameodb client -i
```

Flags:
- `--connect http://host:port` / `-c` – default `http://localhost:9480`
- `--interactive` / `-i` – launch the REPL
- `--insecure` – accept an unverified TLS certificate on the **server connection** (for a self-signed cert you issued yourself, on a node you control)
- `--insecure-source` – skip certificate validation for **remote schema/data sources** only
- `--api-key-file <PATH>` or `CAMEODB_API_KEY_FILE` – a file holding the API key to send
- `--api-key <KEY>` or `CAMEODB_API_KEY` – the key itself. A key on the command line shows in `ps`; the file wins when both are given
- `--allow-plaintext-key` – send the key over plain HTTP to a host that is not this machine

The two certificate flags are deliberately separate and neither implies the other: accepting an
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

`cameodb client <command> --help` has every option of a command. Most commands also run without the
word `client` (`cameodb search books rust`); `keys`, `tenants` and `groups` need it.

### One-shot commands

| Command | Description |
| --- | --- |
| `health` | Fetch `_cluster/health` and pretty-print response |
| `list indexes [--extended] [--data-size]` | List all indexes with stats and field names; `--extended` adds each index's schema, `--data-size` the space it takes |
| `list index <name> [--extended]` | Show detailed stats and schema for one index |
| `search <index> <query> [--limit N] [--offset N] [--min F] [--max F] [--values F [--top N]]` | Run a search. `--min` and `--max` add the lowest and highest value of a numeric or date field over every match, `--values` the most frequent values of a field; each can be repeated. The query may say the same [inline](#inline-query-modifiers) |
| `schema detect <file> [--delimiter ...] [--id COL[,COL...]] [--report]` | Detect schema from CSV/TSV/JSON/JSONL/NDJSON (auto or forced delimiter, supports compression & HTTP(S)); `--report` explains each column and the keys found |
| `schema load <index> <file> [--delimiter ...] [--id COL[,COL...]]` | Detect schema from CSV/TSV/JSON/JSONL/NDJSON, or read a schema file, and apply it to an index (supports compression & HTTP(S)) |
| `data load <index> <file> [--delimiter ...] [--batch-size N] [--parallel N] [--id COL[,COL...]] [--recreate]` | Ingest CSV/TSV/JSON/JSONL/NDJSON data in batches, up to N at once (supports compression & HTTP(S)) |
| `delete <index> --id <ID[,ID…]> [--routing-key K]` | Delete documents by id (comma-separated, or `--ids-file <PATH>` for one id per line) |
| `delete <index> --query '<query>' [--dry-run] [--confirm] [--max-docs N] [--refresh]` | Delete the documents a query matches: exact clauses only (`status:expired`, `port:[1 TO 1024]`, `company:"Acme Corp"`). Past the limit it prints the count, deletes nothing and exits non-zero, as it does when a shard or a node could not count its own; `--confirm` deletes them |
| `delete <index> [--delete-schema]` | Delete an index with its documents, **at once and without asking**. Its schema is kept unless `--delete-schema` is given |
| `admin memory stats` / `admin memory purge [--force]` | Read memory statistics / trigger a jemalloc purge |
| `admin index <name> commit` / `merge` / `evict-writer` | Commit the index's writes on every shard / merge its segments, giving back the space of deleted documents / close its writers |
| `admin workers` | Worker pool: jobs per worker, core placement, dispatch counters |
| `mcp list` / `show` / `set` / `restore` / `reset` / `shape …` | The texts an agent reads from the node, and what an index answers a call that does not say. Needs an admin key; see [docs/MCP.md](../../docs/MCP.md#editing-what-an-agent-is-told) |
| `studio status` / `pull` / `push` / `accept` / `restore` / `reset` | The files of Studio, changed in a folder and served by every node. Needs an admin key; see [Studio](../../docs/CONFIGURATION.md#studio-studio) |
| `keys …`, `tenants …`, `groups …` | Keys, tenants and groups of indexes, managed through the node. Need a key that may manage keys; see [docs/DEPLOYMENT.md](../../docs/DEPLOYMENT.md) |

### In the interactive shell

The shell has `health`, `list`, `search`, `schema`, `data`, `delete` and `admin`, and these of its own:

| Command | Description |
| --- | --- |
| `key file <path>` / `key show` / `key clear` | Change, inspect, or drop the API key mid-session (bound to the origin it was given for) |
| `connect <host[:port]>` | Switch target server and refresh cache |
| `help` | Display built-in command reference |
| `exit` / `quit` / `\q` | Leave the shell |

Two commands differ from the one-shot form. `delete <index>` asks `Delete index "<name>"? [yes/NO]:`
and goes on only with `yes`. `search` takes no flags: everything after the index is the query, so a
limit is written `limit 15`, not `--limit 15`.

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
is read whole; a larger one from the head, until the column types stop changing. The scan of the head
stops after 10 seconds whatever the size. For a large CSV or TSV file, blocks spread over the rest
follow, up to 20 seconds in all; JSON, and a compressed or remote source, is read from the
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
- **HTTP(S) sources:** Load data directly from public URLs (e.g., Hugging Face datasets, S3 presigned URLs); nothing is written to the local disk.
- **Memory:** Uncompressed JSON from a URL is streamed. A CSV/TSV from a URL, and anything compressed, is held in memory decompressed, so download and unpack a very large one first.

**Examples:**
```bash
# Load from a compressed remote JSONL dataset
cameodb client data load hugdata https://huggingface.co/datasets/.../data.jsonl.gz

# Detect the schema of a file in a local Zip archive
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
2. After `connect` / `conn`, and after a change of key
3. After successful `list indexes`
4. After `list index <name>`
5. After `schema load`, and after deleting an index

This enables:
- Tab completion of index names/fields
- Field type hints for search clauses

## 🔍 Search UX Enhancements

- The limit is written at the end of the query: `search books author:doe limit 15`. The one-shot command also takes it as `--limit 15` or `-l 15`.
- Field completions insert `field_name:` so you can immediately type values.
- Boolean fields display `[true/false]` hints to avoid mis-typed literals.
- Field hints surface human-friendly labels (`[numeric]`, `[decimal]`, `[text]`, `[true/false]`; `text` and `string` fields both show `[text]`).
- Leading modifiers (`+required`, `-excluded`) are preserved when completing field names.

### Query syntax shortcuts

The query goes to the node as written. These are the common forms; the full reference, with `IN` sets,
slop, regular expressions and the rules per field type, is in
[crates/mcp/README.md](../mcp/README.md#cameodb-query-syntax-reference).

| Syntax | Example | Notes |
| --- | --- | --- |
| Field scoping | `title:rust` | A dotted field name is written unescaped (`k8s.node:worker-1`); a path inside a json field is written the same way (`cells.unit:kn`), unless the field was declared with `paths` off. |
| Phrase | `"hybrid search"` | Requires fields indexed with positions. |
| Boolean | `foo AND bar`, `foo OR -bar` | Unary `+`/`-` preserved via completion. |
| Range / comparisons | `price:[10 TO 20]`, `rating:>=4` | Hinter ignores `> < = !` so hints still show. |
| Prefix | `tag:rust*` | Type `*` manually after completion. Rewritten to a lexicographic range of one term. Without a field it searches the default fields. |
| Boost | `title:rust^2` | Manual entry; CLI does not alter caret syntax. |
| Sort | `sort field:desc` | Numeric and date fields need the `fast` flag; a text or string field without it sorts approximately. Order optional (defaults to `asc`). |

**Keyword case:** `AND`, `OR`, `NOT`, `TO` and `IN` are keywords in uppercase only. Lowercase is query text — `to` and `in` break the clause around them and are reported in `_discarded_clauses`, but `and`, `or` and `not` are searched for as words and silently change what the query means (`a not b` matches everything).

### Inline query modifiers

CameoDB supports inline modifiers in the query string for convenience:

| Modifier | Syntax | Example | Description |
| --- | --- | --- | --- |
| Return fields | `return field1,field2` | `title:rust return title,author` | Project only specific fields |
| Limit results | `limit N` | `title:rust limit 10` | Limit number of results. Use `limit 0` for count-only queries (returns total_hits without documents) |
| Sort results | `sort field:order` | `title:rust sort year:desc` | Sort by a field |
| Skip results | `offset N` | `title:rust limit 10 offset 20` | The page, where `limit` is the page size |
| Shorten values | `array N`, `chars N` | `title:rust chars 200` | Most elements kept of each array, most characters of each string |
| Matching elements first | `matches on` / `matches off` | `ip:10.0.0.1 array 5 matches on` | Whether a shortened array leads with the elements the query matched |
| Metrics | `min(f)`, `max(f)`, `values(f) top N` | `* values(status) top 5 limit 0` | Lowest and highest value of a field, or its most frequent values, over every match |
| Lines | `grep field:/regex/` | `lang:rust grep text:/unsafe \{/` | Only the documents whose stored text matches, with the matching lines. The index needs a `trigram` column of the field: a ghost of it with that tokenizer |

**Modifier rules:**
- The clauses form one run at the end of the query, with query text in front of them. Elsewhere the keyword is searched for as a word, so `find tax return forms` is four terms and `* limit 10` is how to ask for a bare limit.
- A field list needs a comma between names, a limit needs a number, and a sort order must be exactly `asc` or `desc`. A run that does not parse stays in the query rather than being applied in part.
- Naming a field the index does not have is reported in `_discarded_clauses`.

**Sorting details:**
- Numeric and date fields (`u64`, `i64`, `f64`, `date`) need the `fast` flag, which `list index` reports
- Text and string fields sort exactly when they were declared `fast` before the data was loaded. Without it the sort is approximate: the top `2 × limit` matches by relevance are collected and then ordered alphabetically, and the answer says so
- Order is `asc` unless `desc` is given
- The completer offers sortable fields with their `:asc`/`:desc` suffixes, and `return` fields with their commas
- Example: `search books title:rust sort publication_year:asc limit 20`

**Combined Example:**
```bash
search books +title:rust +publication_date:[2020 TO *] return title,author,year limit 10 sort year:desc
```

### Date field queries

CameoDB automatically normalizes date literals in search queries to match the indexed format. You can use **naive date formats** directly without manual RFC3339 conversion:

**A date alone is one instant, not a period.** `publication_date:2024` means midnight on 1 January 2024
and matches only documents that sit on that second. A day, a month or a year is a range:

| Written | Read as |
| --- | --- |
| `publication_date:2024` | `2024-01-01T00:00:00Z` |
| `publication_date:2024-06` | `2024-06-01T00:00:00Z` |
| `publication_date:2024-01-05` | `2024-01-05T00:00:00Z` |
| `publication_date:2024-01-05T12:00:00` | `2024-01-05T12:00:00Z` |
| `publication_date:"2024-01-05 12:00:00"` | The same; a value with a space needs the quotes |

```bash
# All of 2024: from its first instant up to, not including, 2025's
search books publication_date:[2024 TO 2025}

# June 2024
search books publication_date:[2024-06 TO 2024-07}

# One day
search books publication_date:[2024-01-05 TO 2024-01-06}

# From 2001 on
search books publication_date:[2001 TO *]

# After 2011: from the start of 2012
search books publication_date:>=2012

# Before December 2020
search books publication_date:<2020-12

# With other clauses
search books +title:rust +publication_date:[2020 TO *]
```

**Important Notes:**
- A date without a time is **UTC midnight**; a time without a zone is **UTC**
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
