# Storage

The `storage` crate is what one shard of a CameoDB node keeps on disk. It joins two engines: **redb**,
a transactional key-value store that holds the documents, and **Tantivy**, a search index over them.
A caller writes and reads through one type, `HybridStore`.

It knows nothing of the network, of other shards or of other nodes. Which shard holds a document is
decided by the [`server`](../server/README.md) crate, which runs one `HybridStore` per shard.

## The two engines

| | redb | Tantivy |
|---|---|---|
| Holds | every document whole, the write-ahead log, the schema | the terms, positions and fast columns of the indexed fields, and each document's `id` |
| Answers | a lookup by `id`, the body of every hit | which documents match, their score and order |
| Is the source of truth | yes | no |

Tantivy stores no document. A search finds ids in Tantivy and reads the bodies from redb, so a hit is
the document as it was written, whatever its schema indexes.

## File layout

```
<shard>/
├── _registry.redb        which indexes the shard holds, and the drop markers of those it no longer does
├── books/
│   ├── store.redb        the documents, WAL and schema of `books`
│   ├── meta.json         Tantivy: its schema and its segments
│   ├── .managed.json     Tantivy: the files it owns
│   └── <segment id>.*    Tantivy: .idx .pos .term .store .fast .fieldnorm, and .del after deletes
├── papers/
│   └── …
└── _system/
    └── <name>/           an index of the node's own, laid out the same way
```

Each index has its own directory and its own redb file, so two indexes share no lock, no transaction
and no cache page, and damage to one file is that index's alone. The tables of `store.redb`:

| Table | Key → value |
|---|---|
| `data_<index>` | document id → the document, compressed |
| `wal_<index>` | sequence → the id written |
| `schema` | index name → its schema, as JSON |
| `_recovery_meta` | index name → the sequence the last Tantivy commit covers |
| `_doc_dict` | index name → the dictionary its documents are compressed against |

An index is dropped by a marker in the registry, then its directory is deleted. A drop that was
interrupted is finished at the next start. A shard in the layout before 0.4 (one `store.redb` for
every index, Tantivy under `indices/`) is upgraded in place when it opens, or ahead of time by
`cameodb migrate`; an interrupted upgrade carries on where it stopped.

**Compression.** A document is compressed with LZ4 (the default) or zstd against a dictionary of the
first documents written to its index, at most 64 KB of them. Each row says how it was compressed, so
changing the method re-encodes nothing and applies to the rows written after it. The format is in
[`src/doc_codec.rs`](src/doc_codec.rs).

## Using it

```rust
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use storage::{FieldDef, HybridStore, IndexSchema, StorageConfig, TantivyFieldType, WalOp};

fn example() -> Result<(), Box<dyn std::error::Error>> {
    let config = StorageConfig {
        shard_path: PathBuf::from("./data/shard1"),
        ..StorageConfig::default()
    };
    // The second argument is how many shards the node runs: its memory is divided among them.
    let store = Arc::new(HybridStore::new(config, 1)?);

    // Declare the fields to search. A field learned from a document is stored, not indexed.
    let mut schema = IndexSchema::default();
    for (name, field_type) in [
        ("name", TantivyFieldType::Text),
        ("role", TantivyFieldType::Text),
        ("hired", TantivyFieldType::Date),
    ] {
        schema
            .fields
            .insert(name.to_string(), FieldDef::new(name.to_string(), field_type));
    }
    store.store_schema_and_cache("employees", &schema)?;

    // One transaction for the whole batch. Returns the sequences, and how many ids are new.
    let (sequences, new_documents) = store.apply_batch(
        "employees",
        vec![
            WalOp::Put {
                id: "123".to_string(),
                json_blob: Some(json!({
                    "name": "Ana Horvat", "role": "software engineer", "hired": "2024-01-15"
                })),
            },
            WalOp::Delete { id: "7".to_string() },
        ],
    )?;
    println!("{} written, {new_documents} new", sequences.len());

    // By id: seen at once.
    if let Some(row) = store.get_by_key("employees", "123")? {
        let row: Value = serde_json::from_slice(&row)?;
        println!("{}", row["json_blob"]["name"]);
    }

    // By content: seen after a commit. A node commits on its own; here it is asked for.
    store.commit_index("employees")?;
    let found = store.search_documents("employees", "role:engineer", 10, None)?;
    println!("{} matched", found.total_hits);
    for (score, document) in &found.hits {
        println!("{score:.3} {}", document["name"]);
    }

    // Close the writers and flush: the next start has nothing to replay.
    store.shutdown()?;
    Ok(())
}
```

`HybridStore` is `Send + Sync` and is shared as an `Arc`. Every method blocks, on disk or on a lock, so
async code calls it from a thread of its own (`tokio::task::spawn_blocking`). On a node, each shard has
one writer thread, and searches run on a separate read pool.

## Writing

`apply_batch` takes any mix of puts and deletes for one index; `apply_write` is a batch of one.

1. The index is opened if it is not open, and its Tantivy writer is locked for the whole batch.
2. Fields the schema does not know are learned, and the batch takes its sequence numbers, one per
   operation.
3. The rows are compressed and the Tantivy documents built. A value its field's type cannot hold
   refuses the whole batch here, before anything is written.
4. **One redb transaction** writes the documents, one WAL entry per operation, and the schema if a new
   field was learned. When it commits, the batch is stored: from here on nothing is rolled back.
5. The operations are handed to the Tantivy writer, and are searchable after its next
   [commit](#commit-policy).

A step that fails before step 4 commits leaves nothing behind. A Tantivy writer that dies in step 5 is
closed and opened again, and the open replays what it had not committed.

A WAL entry is only an id, since the document itself is in the same transaction. A Tantivy commit
deletes the WAL entries it covers, so the WAL holds only what a restart has to replay.

**Durability** follows `[storage] wal_sync`. On, the default, every redb commit is flushed to disk
before the write is answered. Off, the operating system writes it when it does, and a crash can lose
the writes since the last Tantivy commit, which always flushes. A write that changes the schema is
flushed either way.

## Commit policy

With `wal_sync` on, the default, a write is **durable** once its redb transaction commits, which is
before the caller is answered. A Tantivy **commit** is what makes it **searchable**, and it
is the expensive half of a write: the indexer flushes its segment, every file of it is synced,
the reader reloads, and a checkpoint transaction truncates the WAL it covers.

### When an index commits

| Trigger | Where | Rule |
|---|---|---|
| **Interval** | writer thread, after each drain | the oldest uncommitted write has waited `commit_interval_ms` |
| **Backstop** | writer thread, after each drain | pending operations reach 100× the count threshold, or pending bytes reach 4 writer arenas |
| **Idle** | server crate's per-index supervisor | `supervisor_timeout_secs` with no writes to the index |
| **Explicit** | writer thread | admin commit, eviction, the recovered tail at boot, shutdown |

The count threshold is `default_batch_size`: 1,000 operations by default, so the operation
backstop is 100,000. The bytes backstop is four times `indexer_memory_min_mb` — 256 MB at the
node's default of 64. Both are per index, per shard, and together they bound the WAL tail a restart
replays when writes arrive faster than an interval covers.

The interval runs from the **oldest pending** write, not from the last commit, so an index
that has been idle takes a write, waits an interval, and commits once — rather than committing
on its first write and every write after it. The writer thread decides once per index per
drain, **after every caller in that drain has been answered**, so a write does not wait for the commit it brings about,
and a failed commit is logged and retried by the next trigger instead of failing a write that
is already durable.

`commit_interval_ms = 0` is the count-only policy — commit at the threshold itself — which the
tests in this crate are written against and which the library default keeps. A node sets
`[search] commit_interval_ms`, 2000 by default.

### Why time and not count

By count alone, a bulk load crossed the 1,000-operation threshold on nearly every drain, so the
writer thread and Tantivy's indexer took turns instead of working at once, and a steady trickle
that never reached the threshold — and never paused long enough for the idle commit — was not
searchable until it did: about 17 minutes at one write per second. Measured against the default
2 s interval (4 shards, `wal_sync = true`, release build):

| Load | By count (1,000) | 2 s interval |
|---|---|---|
| bulk, 5,000-doc batches, 32 clients | 184k docs/s | 328k docs/s |
| bulk, 500-doc batches, 16 clients | 20k docs/s, p50 420 ms | 130k docs/s, p50 53 ms |
| single writes, 16 / 64 clients | 611 / 1,734 per s | 588 / 1,836 per s |

### What a caller can rely on

- `id:VALUE` lookups see a write as soon as it is acknowledged (redb answers them).
- A content query sees it within `commit_interval_ms` while writes to the index keep arriving,
  and within `supervisor_timeout_secs` after the last one.
- With `wal_sync` on, a crash loses nothing acknowledged: uncommitted writes are replayed from the
  WAL on startup. With it off, a crash can lose the writes since the last Tantivy commit.

### Configuration

```toml
[search]
commit_interval_ms = 2000       # longest a write waits to become searchable under load
supervisor_timeout_secs = 3     # idle commit after the last write; keep >= the interval

[storage]
default_batch_size = 1000       # base of the count threshold (and of the 100x backstop)
```

## Searching

`search_documents` runs a query and returns a `SearchOutcome`:

| Field | Holds |
|---|---|
| `hits` | score and document, best first or in the order of the sort |
| `total_hits` | everything that matched, whatever the limit |
| `discarded` | the clauses that were dropped, each with the reason. Not empty means the query that ran is not the one written |
| `emptied` | every clause was dropped, so nothing ran |
| `approximate_sort` | the sorted field, when its order is a sample: a text field without a fast column |
| `narrowed_default_fields` | the default fields searched, when `max_default_fields` cut them short |
| `grep` | what a grep read, and whether it stopped before the end |
| `timings` | milliseconds per stage |

`search_documents_with` also takes `SearchOptions`: a deadline, a projection, an array limit, metrics
(`min`, `max` and most frequent values over every match) and a grep.

A node with several shards runs the two halves apart. `search_keys` returns ids, scores and sort keys;
the node orders those of every shard, keeps the page, and asks `fetch_documents` for its bodies alone.

- **Default fields.** A term with no field in front of it searches the indexed `text`, `string` and
  `json` fields, or those the schema lists in `default_fields`. A `trigram` field is left out unless it
  is listed. On a node at most 64 are searched (`[security.limits] max_default_fields`).
- **Readers.** Each open index keeps one Tantivy reader, reloaded after a commit. A search never opens
  a writer.
- **Deadline.** A search is stopped from inside its segment walk when its budget is spent
  (`SearchDeadlineExceeded`); one that ran out reports no partial result.

The query language is described in [crates/mcp/README.md](../mcp/README.md#cameodb-query-syntax-reference).

## Field types

| Type | Aliases | What it is |
|---|---|---|
| `text` | | Text cut into terms by its `tokenizer` |
| `string` | `exact` | One exact, case-sensitive value |
| `i64` | `integer`, `int`, `number`, `numeric`, `signed` | 64-bit signed integer |
| `u64` | `unsigned`, `uint` | 64-bit unsigned integer |
| `f64` | `float`, `double`, `decimal` | 64-bit floating point |
| `date` | `datetime`, `timestamp` | An instant, in UTC |
| `boolean` | `bool` | `true` or `false` |
| `ip` | | IPv4 or IPv6 address, searched by address, range or CIDR block |
| `json` | `object`, `document` | An object, searched whole or by a path inside it (`cells.unit:kn`) |
| `facet` | `category`, `tag` | A path in a hierarchy, starting with `/` |
| `bytes` | `binary`, `blob` | Base64 of binary data |

Every field may hold several values, so there is no array type: `{"tags": ["a", "b"]}` is a `text`
field with two values. The `id` field is always one exact value, and always indexed.

A numeric or date field sorts and measures only with a **fast** column, which an indexed one has unless
its schema says `fast: false`. A `text` or `string` field gets one with `fast: true`. The column is
written with the document, so it has to be declared before the data.

### Tokenizers

A text field names its tokenizer; `src/analysis` holds the list a schema may
name (anything else is refused where it is declared) and registers them on every index:
`default`, `default_fold` (`default` with diacritics folded), `raw`, `raw_fold` (the whole
value as one term, lowercased and diacritics folded), `whitespace`, `trigram` (every window of
three characters at consecutive positions, so a substring is a phrase: `src/analysis/trigram.rs`), the Snowball stemmers `en_stem` · `de_stem` ·
`fr_stem` · `es_stem`, `it_stem` (Snowball with steps around it for short words, `-iano` and
`-trice`), `pt_stem` (plurals to the singular and feminines to the masculine, then Snowball), the accent-insensitive `it_stem_fold` · `es_stem_fold` ·
`fr_stem_fold` · `pt_stem_fold` · `de_stem_fold` (`src/analysis/accents.rs`, `german.rs`), and `hr_stem` / `hr_stem_fold`, a Croatian lemmatizer whose data
(`src/analysis/croatian/data`, 5.45 MB, embedded) is built by
[`tools/hr-lexicon`](../../tools/hr-lexicon/README.md), and `cjk` · `cjk_fold` ·
`cjk_ja_fold` · `cjk_ko_fold` for Chinese, Japanese and Korean (`src/analysis/cjk`: each
character alone and paired with the next; the folds take traditional Chinese to simplified,
Japanese old-style kanji to new, and Korean Hanja to Hangul, by tables of 12, 4 and 34 KB built
by [`tools/cjk-fold`](../../tools/cjk-fold/README.md)), and `code` · `code_ident` · `code_stem`
for source code (`src/analysis/code.rs`: identifiers cut into their words at `_` and at changes
of case, kept whole, or cut and English stemmed). The tokenizer decides the terms written,
so a change to what a name produces means reindexing the fields that use it.

### Dates

The formats a date is read from are listed in
[crates/server/README.md](../server/README.md#7-date-field-handling--indexing). A date without a time is
midnight UTC, and a time without a zone is UTC. The document keeps the value as written.

Tantivy counts dates in nanoseconds in 64 bits, so an indexed date lies between
`1677-09-21T00:12:44Z` and `2262-04-11T23:47:16Z`. A date outside it is indexed at the nearer end and
returned as written: a book of 1543 sorts and searches as one of 1677.

## Schemas

A schema is kept per index, in its `store.redb`. `store_schema_and_cache` writes one, `get_schema`
reads it, `get_schema_cached` answers from memory, joined with what the built index says of itself. A
field a write brings that the schema does not know is **learned**: typed from its value, widened as
other values arrive, stored and not indexed until the schema is changed to index it.

CameoDB tracks schema changes through versioning and deterministic fingerprinting:

**Schema Version (`version: u64`)**
- Advances on every change the cluster agrees: a `PUT /_config`, a `PATCH /_schema`, and the round
  that agrees on fields learned from writes. Monotonic, not a count of changes. A dropped index
  leaves a record one above it, and an index created again over it starts above the record.
- On a cluster, a `PUT /_config` sets one version for every node — one past the highest any node
  holds — and two schemas for the same index are settled by it: the newer version wins, a tie goes
  to the lower fingerprint.
- Default: `1` for new schemas.

**Schema Fingerprint (`calculate_fingerprint()`, shown as `thumbprint`)**
- XXH3 over the *resolved* schema, not the declaration as written: every field with its type,
  `indexed`, `stored`, `fast`, shadow flag, description, tokenizer and index record option, and
  whether it was learned from writes (only when it was), then
  the routing field, the index description, the default search fields and the recorded
  `id_fields`. A declaration and the index built from it therefore hash alike (an
  omitted tokenizer and the `default` it resolves to are one schema).
- Two nodes with the same version and different fingerprints have genuinely diverged.

**Schema changes against a built index (`rebuild_changes`)**
- Lists what moving to a new schema asks of an index already built: a column added, dropped,
  retyped, re-tokenized or made fast, and a different id. Columns are compared as they build, so
  `string` and a `text` field with the `raw` tokenizer and `Basic` record option are one column.
- A *conflicting* change (retype, tokenizer, record option, id) needs the index built again: free
  while it holds no documents, refused with `409` while it holds some. The rest only declare a
  column the built index lacks.

## Memory

- **redb cache.** The node's pool is a quarter of `[memory] limit_mb` × its pressure threshold (or of
  the free memory when no limit is set), divided equally among the shards. Within a shard, a file's
  share grows with the square root of its size, up to half the shard's pool or 256 MB, whichever is
  less. redb sets a cache when a file opens, so a file that has outgrown its share is closed and
  opened again with a larger one. The figures of each shard are logged at start:

  ```
  HybridStore: shard opened shard_path=… cache_pool_mb=204 equal_share_mb=6 elapsed_ms=3
  ```

- **Indexing arenas.** Each open Tantivy writer has a memory arena, between `indexer_memory_min_mb` and
  `indexer_memory_max_mb`, by the size of its index.
- **Open indexes.** `max_open_indexes` caps how many indexes a node holds open; past it, the one unused
  the longest is committed and closed, and opens again when it is next asked for. The cap also bounds
  the threads, since every writer has its own.
- **No cache of documents.** Between redb's page cache and the operating system's, a third was measured
  and removed.

## Recovery

Opening a shard is not a rebuild. redb opens at its last commit and Tantivy at the segments its last
commit published; what is left is the gap between them, and `recover_indices` closes it:

1. **Find the gap.** Each index's WAL is asked for its last entry. None means Tantivy has everything,
   and the index is closed again without opening Tantivy, whatever its size.
2. **Replay.** For the rest, each distinct id in the WAL above the last Tantivy commit is read from
   `data_<index>`: a row is indexed as it stands, no row is a delete. So a document written many times is
   indexed once. Replaying twice changes nothing.
3. **Continue the sequence** from the higher of the WAL's last entry and the commit's.

Each Tantivy commit carries the sequence it covers in its own `meta.json`, so the two cannot disagree
after a crash. With `[storage] quick_repair` on, the default, redb also opens in milliseconds after an
unclean stop, for a second flush per durable commit; off, it checks the whole file first.

**A damaged file.** When redb meets a page it cannot read, the index is marked damaged on that shard:
it takes no more writes, reads go on where the pages are whole, and calls that fail answer
`StoreError::DamagedIndex`. The file is never set aside or rebuilt by the node. Restore it from a backup,
or delete the index with its schema and load it again; the steps are in
[docs/DEPLOYMENT.md](../../docs/DEPLOYMENT.md#when-an-indexs-storeredb-is-damaged).

## Errors

Every method answers `StoreError` ([`src/lib.rs`](src/lib.rs)). What a caller does with one:

| Variant | Meaning | Do |
|---|---|---|
| `InvalidFieldValue`, `InvalidIndexName`, `QueryParser` | the caller's input is wrong | correct it |
| `IndexNotFound`, `FieldNotFound` | there is no such index or field | |
| `WriterPanicked`, `WriterClosed` | the write was not applied | retry it |
| `SearchDeadlineExceeded` | the query needs more time than it was given | narrow it |
| `DamagedIndex`, `CorruptIndex` | the index's files are at fault | restore the file, see above |
| `Io`, `Tantivy`, `Serialization`, and redb's own | a fault of the node: the disk, a file, a bug | look in the log |

## Concurrency

- **One writer per index.** A write holds its index's Tantivy writer from before it takes a sequence until
  the documents are handed over. Commits and closes wait for it. Writes to different indexes do not meet.
- **Readers do not wait for writers.** redb gives a reader the state of the last commit, and Tantivy's
  segments never change once written.
- **State per index.** What a shard holds in memory for an index (writer, reader, counters, schema,
  dictionary) is one entry of one map, with four locks: for opening it, for its schema, for reloading its
  reader and for its redb file. An eviction or a drop takes the entry out whole
  ([`src/index_state.rs`](src/index_state.rs)).

## Testing

```bash
cargo test -p storage

# One area
cargo test -p storage --test integration
cargo test -p storage --test recovery_checkpoint_test
cargo test -p storage --test crash_repair_test
cargo test -p storage --test shard_layout_test
cargo test -p storage --test writer_eviction_test
```

The programs in `examples/` measure single decisions: what compressing a document costs, what preparing
a query costs, what a write that learns a field costs. Run them with `--release`.
