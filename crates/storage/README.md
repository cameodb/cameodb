# Storage Engine - Multi-Tenant Hybrid KV + Search Storage

The `storage` crate provides a production-grade multi-tenant hybrid storage engine built with **Rust 2024 Edition** that combines ACID-compliant key-value storage with full-text search capabilities. Each index operates as an isolated tenant with independent data tables, search indices, and sequence counters.

## Architecture: The "Hybrid" Concept

CameoDB's storage engine combines two complementary storage systems:

### redb: Durable Key-Value Store
- **Purpose**: Primary data storage with ACID guarantees
- **Strengths**: Fast random access, transactions, durability
- **Use Cases**: Document storage, metadata, write-ahead logging

### tantivy: Full-Text Search Index
- **Purpose**: Fast text search and query capabilities  
- **Strengths**: Inverted indexes, relevance scoring, complex queries
- **Use Cases**: Full-text search, filtering, analytics
- **Storage Strategy**: Index-only (except `id` field) - complete data retrieved from redb
- **Text analysis**: a text field names its tokenizer; `src/analysis` holds the list a schema may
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

### Multi-Tenant Architecture

CameoDB's storage engine supports multiple isolated indices within a single storage instance:

| Feature | Implementation | Benefit |
|---------|---------------|---------|
| **Data Isolation** | `data_{index}` and `wal_{index}` tables per index | Complete tenant separation |
| **Search Isolation** | `indices/{index_name}/` directories per index | Independent search performance |
| **Sequence Independence** | Per-index AtomicU64 counters | Parallel write scaling |
| **Cache Efficiency** | Per-index IndexWriter and IndexReader caches | Optimized memory usage |

### Why Both Storage Engines?

| Operation | redb | tantivy | Hybrid Advantage |
|-----------|------|---------|------------------|
| Get by ID | ✅ Fast | ❌ Slow | Best of both |
| Full-text search | ❌ No support | ✅ Fast | Complete solution |
| ACID transactions | ✅ Yes | ❌ No | Consistency guaranteed |
| Range queries | ✅ B-tree | ✅ Inverted index | Multiple access patterns |

**The hybrid approach provides:**
- **Fast point lookups** via redb's B-tree structure
- **Rich search capabilities** via tantivy's inverted indexes
- **ACID guarantees** for all operations
- **Single API** for both access patterns

## Atomic Write Operations

All write operations follow a strict sequence to ensure atomicity across both storage engines:

### Write Sequence (apply_write)

```
1. Generate Sequence ID
   ├─ AtomicU64::fetch_add(1) → seq_id
   └─ Ensures monotonic ordering

2. Begin redb Transaction  
   ├─ Database::begin_write() → write_txn
   └─ Provides ACID isolation

3. Write to WAL Table
   ├─ Serialize WalOp → JSON bytes
   ├─ TABLE_WAL.insert(seq_id, bytes)
   └─ Ensures durability (operation logged before applied)

4. Write to Data Table
   ├─ For Put: TABLE_DATA.insert(id, complete_document_json)
   ├─ For Delete: TABLE_DATA.remove(id)
   └─ Apply the actual operation (redb stores ALL fields)

5. Update tantivy Index (In-Memory)
   ├─ For Put: IndexWriter.add_document(id_only_doc)
   ├─ For Delete: IndexWriter.delete_term(id_term)
   └─ Update search index buffer (Tantivy stores ONLY indexed fields, id always stored)

6. Commit redb Transaction
   ├─ write_txn.commit()
   ├─ Optional fsync() based on wal_sync config
   └─ Durability checkpoint

7. Increment Operations
   ├─ add_operations(index, n) - Track operation count
   └─ Tantivy commit deferred (see "Commit policy"):
      ├─ Interval: once the oldest uncommitted write has waited commit_interval_ms
      │   (2 s on a node), checked by the writer thread after each drain, after replying
      ├─ Backstop: 100× default_batch_size in operations, or 4 writer arenas in bytes
      └─ Idle: supervisor_timeout_secs after the last write (3 s by default),
          enforced by the idle-commit supervisor in the server crate
```

### Storage Optimization: Index-Only Tantivy Strategy

CameoDB implements an optimized storage strategy to minimize disk usage:

**Tantivy Storage:**
- **Only stores**: `id` field (always) + indexed fields (without STORED flag)
- **Purpose**: Pure search indexing and document ID retrieval
- **Benefit**: Minimal index size, faster search performance

**redb Storage:**
- **Stores**: Complete JSON documents with ALL fields
- **Purpose**: Authoritative data source and document retrieval
- **Benefit**: Full document fidelity, single source of truth

**Search & Retrieval Flow:**
1. **Search**: Query Tantivy → get matching document IDs + scores
2. **Retrieve**: Batch fetch complete documents from redb using IDs
3. **Return**: Full JSON documents with all original fields

**This split-storage strategy provides:**
- Smaller Tantivy indices (no duplicated stored fields)
- Faster search performance due to leaner segments
- Full-fidelity documents retrieved from redb every time
- A single source of truth for API responses

### Date Field Range Limits

Tantivy stores dates as nanosecond timestamps (`DateTime::from_timestamp_secs`). The conversion uses `i64` math, so the supported range is finite:

| Limit | RFC3339 Timestamp | Unix Seconds |
|-------|-------------------|--------------|
| Minimum | `1677-09-21T00:12:44Z` | `-9_223_372_036` |
| Maximum | `2262-04-11T23:47:16Z` | `9_223_372_036` |

To keep indexing safe we clamp any out-of-range date **only when writing to Tantivy**. The original RFC3339 string remains untouched in redb's `json_blob`, so API responses still return the real publication (or ingestion) date. Practical implications:

- Historical documents (e.g., books from the 1500s) will retrieve their true date but are indexed at the minimum bound (`1677-09-21`), so they won't satisfy queries that look for newer publication dates.
- Far-future timestamps are clamped to the maximum bound.
- Modern datasets (roughly 1900–present) fall inside the supported interval and incur no special handling.

If you rely on date range queries, ensure that emitted timestamps stay within Tantivy's supported window or account for this clamping behavior when interpreting search results.

```rust
let timestamp_secs = dt.timestamp();
let clamped = timestamp_secs
    .clamp(TANTIVY_MIN_TIMESTAMP_SECS, TANTIVY_MAX_TIMESTAMP_SECS);
let tantivy_dt = DateTime::from_timestamp_secs(clamped);
if timestamp_secs != clamped {
    tracing::debug!(
        input = %s,
        original_ts = %timestamp_secs,
        clamped_ts = %clamped,
        "Date clamped to Tantivy safe range"
    );
}
tantivy_doc.add_date(field, tantivy_dt);
```

### Atomicity Guarantees

- **All-or-Nothing**: If any step fails, entire operation rolls back
- **Consistency**: Both stores always reflect the same logical state
- **Isolation**: Concurrent operations don't interfere
- **Durability**: WAL ensures operations survive crashes

### Error Handling

```rust
pub fn apply_write(&self, index: &str, op: WalOp) -> Result<u64, StoreError> {
    // Get or create the index and its Tantivy writer
    let (writer_arc, fields) = self.get_or_create_index(index)?;

    // Per-index sequence ID
    let seq_id = {
        let seq_map = self.current_seq.read().unwrap();
        let counter = seq_map.get(index).ok_or_else(|| {
            StoreError::IndexNotFound(format!(
                "Sequence counter not found for index: {}",
                index
            ))
        })?;
        counter.fetch_add(1, Ordering::SeqCst) + 1
    };

    // WAL + data tables are per-index
    let data_table_name = format!("data_{}", index);
    let wal_table_name = format!("wal_{}", index);
    let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);
    let wal_table_def = TableDefinition::<u64, &[u8]>::new(&wal_table_name);

    // WAL write (durability) + data update in a single redb transaction
    let wal_data = serde_json::to_vec(&op)
        .map_err(|e| StoreError::Serialization(e.to_string()))?;

    let write_txn = self.kv.begin_write()?;
    {
        let mut wal_table = write_txn.open_table(wal_table_def)?;
        wal_table.insert(seq_id, wal_data.as_slice())?;

        match &op {
            WalOp::Put { id, json_blob } => {
                let doc_data = StoredDoc {
                    json_blob: json_blob.as_ref(),
                };
                let doc_bytes = serde_json::to_vec(&doc_data)
                    .map_err(|e| StoreError::Serialization(e.to_string()))?;

                let mut data_table = write_txn.open_table(data_table_def)?;
                data_table.insert(id.as_str(), doc_bytes.as_slice())?;

                // Prepare Tantivy document with indexed fields
                let schema = if let Some(schema) = self.get_schema_cached(index)? {
                    schema
                } else {
                    self.get_schema(index)?
                        .map(Arc::new)
                        .unwrap_or_else(|| Arc::new(IndexSchema::default()))
                };

                let mut tantivy_doc = doc!(
                    fields.id => id.as_str(),
                    fields.seq => seq_id
                );

                // Add indexed fields from json_blob
                if let Some(json_obj) = json_blob.as_ref().and_then(|v| v.as_object()) {
                    for (field_name, field_value) in json_obj {
                        if let Some(field_def) = schema.fields.get(field_name)
                            && field_def.indexed
                            && let Some(tantivy_field) = fields.indexed_fields.get(field_name)
                        {
                            self.add_field_to_tantivy_doc(
                                &mut tantivy_doc,
                                *tantivy_field,
                                field_def,
                                field_value,
                            )?;
                        }
                    }
                }

                let writer = writer_arc.lock().unwrap();
                writer.add_document(tantivy_doc)?;
            }
            WalOp::Delete { id } => {
                let mut data_table = write_txn.open_table(data_table_def)?;
                data_table.remove(id.as_str())?;

                // Delete from Tantivy index
                let term = tantivy::Term::from_field_text(fields.id, id);
                let writer = writer_arc.lock().unwrap();
                writer.delete_term(term);
            }
        }
    }

    // Commit redb transaction (WAL + data)
    write_txn.commit()?;

    // Supervised Smart Commits: may or may not commit Tantivy immediately
    self.add_operations(index, 1);
    self.maybe_commit_writer(index)?;

    Ok(seq_id)
}
```

**Recovery Strategy**: If tantivy update fails after redb commit, the WAL entry remains and can be replayed during recovery.

## File Layout

The storage engine creates a well-organized directory structure:

```
{shard_path}/
├── store.redb                      # redb database file (shared across all indices)
│   ├── data_index_1                # Data table for index_1 (string → bytes)
│   ├── wal_index_1                 # WAL table for index_1 (u64 → bytes)
│   ├── data_index_2                # Data table for index_2
│   ├── wal_index_2                 # WAL table for index_2
│   └── schema                      # Schema metadata table (index name → bytes)
└── indices/                        # tantivy index directories (per index)
    ├── index_1/
    │   ├── meta.json               # Index metadata and schema
    │   ├── .managed.json           # Managed files list
    │   ├── seg_0*                  # Index segments (fieldnorm, idx, pos, store, term, ...)
    │   └── ...
    └── index_2/
        └── ...
```

### File Descriptions

#### redb Files
- **`store.redb`**: Single-file database containing all KV data and metadata
  - Per-index tables: `data_{index}`, `wal_{index}`
  - Shared `schema` table for index schemas
  - Uses B+ trees for efficient range queries
  - Includes transaction log for ACID compliance
  - Supports concurrent readers with MVCC

#### tantivy Directories
- **`indices/{index_name}/`**: Tantivy index for a specific tenant
  - **`meta.json`**: Index configuration and schema definition
  - **`.managed.json`**: Tracks active index segments
  - **`seg_*`**: Index segments containing inverted indexes
    - **`.idx`**: Inverted index (term → document list)
    - **`.pos`**: Term positions for phrase queries
    - **`.store`**: Stored field values for retrieval
    - **`.term`**: Term dictionary for efficient lookups
    - **`.fieldnorm`**: Field normalization factors for scoring

### Storage Characteristics

| Aspect | redb | tantivy |
|--------|------|---------|
| **File Format** | Single file | Multiple segments |
| **Concurrency** | MVCC readers | Immutable segments |
| **Durability** | Per-index WAL tables + fsync | Atomic segment creation |
| **Compression** | Built-in | Per-segment compression |
| **Size Growth** | Append-only pages | Segment merging |

### Index Metadata and Statistics

Beyond raw storage, the engine tracks per-index metadata and stats:

- **Schema metadata**
  - Stored in a shared `schema` table inside `store.redb`
  - API:
    - `store.store_schema(index_name, &IndexSchema)`
    - `store.get_schema(index_name) -> Option<IndexSchema>`

- **Index listing**
  - Discover all known indices with statistics:
    - `store.get_index_names() -> Vec<String>`
    - `store.gather_index_stats(include_data_size) -> ShardStatsSnapshot`

- **Caching**
  - Schema cache: In-memory caching of parsed schemas for fast access
  - Directory size cache: Cached Tantivy index directory sizes with TTL
  - Read cache: Optional bounded cache for frequently accessed documents

### Schema Versioning and Fingerprints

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

**Example:**
```rust
let schema = store.get_schema("employees")?;
if let Some(schema) = schema {
    println!("Schema version: {}", schema.version);
    println!("Fingerprint: {:016x}", schema.calculate_fingerprint());
}
```

## Usage Examples

### Basic Operations

```rust
use storage::{HybridStore, StorageConfig, WalOp};
use serde_json::json;
use std::path::PathBuf;

// Configure storage with performance optimizations
let config = StorageConfig {
    shard_path: PathBuf::from("./data/shard1"),
    indexer_memory_budget: 64 * 1024 * 1024, // 64MB default
    indexer_memory_min_mb: 64,               // 64MB minimum
    indexer_memory_max_mb: 512,              // 512MB maximum
    total_memory_limit_bytes: 2048 * 1024 * 1024, // 2GB total memory budget
    memory_pressure_threshold_percent: 80,   // Use 80% of configured limit for cache
    default_batch_size: 1000,                // Base of the commit count (see "Commit policy")
    wal_sync: true,                          // Maximum durability
    quick_repair: true,
};

// Initialize store
let store = HybridStore::new(config)?;

// Multi-tenant write operations
let put_op = WalOp::Put {
    id: "user:123".to_string(),
    json_blob: Some(json!({
        "name": "John Doe",
        "role": "software engineer",
        "company": "Acme Corp",
        "email": "john@acme.com",
        "department": "engineering",
        "hire_date": "2024-01-15"
    })),
};

// Write to specific index (tenant)
let seq_id = store.apply_write("employees", put_op)?;
println!("Document stored with sequence ID: {}", seq_id);

// Read operations from specific index
let data = store.get_by_key("employees", "user:123")?;
if let Some(bytes) = data {
    // Stored documents are wrapped in { "json_blob": {...} }
    #[derive(serde::Deserialize)]
    struct StoredDoc {
        json_blob: Option<serde_json::Value>,
    }
    let stored: StoredDoc = serde_json::from_slice(&bytes)?;
    if let Some(json) = stored.json_blob {
        println!("Name: {}", json["name"]);
        println!("Email: {}", json["email"]);
    }
}

// Search within specific index
let (results, total_hits) = store.search_documents("employees", "software engineer", 10, None)?;
for (score, doc) in results {
    println!("Score: {:.3}, ID: {}", score, doc["id"]);
}

// Delete all data for an index (including schema)
store.delete_index_data("employees", true)?;
println!("Index 'employees' deleted successfully");
```

### Async Integration (Critical)

**⚠️ NEVER call storage methods directly from async contexts!**

```rust
use tokio::task;

// ❌ WRONG: Will block async runtime
async fn wrong_usage(store: HybridStore, index: String, op: WalOp) {
    let result = store.apply_write(&index, op); // Blocks entire async runtime!
}

// ✅ CORRECT: Use spawn_blocking
async fn correct_usage(store: HybridStore, index: String, op: WalOp) -> Result<u64, StoreError> {
    let result = task::spawn_blocking(move || {
        store.apply_write(&index, op) // Safe: runs on blocking thread pool
    }).await.map_err(|_| StoreError::Serialization("Task panicked".to_string()))??;
    
    Ok(result)
}
```

### Multi-Tenant Batch Operations

```rust
use storage::{HybridStore, WalOp};

async fn batch_insert(
    store: HybridStore, 
    index: &str,
    documents: Vec<(String, serde_json::Value)>
) -> Result<Vec<u64>, StoreError> {
    let ops: Vec<WalOp> = documents.into_iter().map(|(id, content)| {
        WalOp::Put {
            id,
            json_blob: Some(content),
        }
    }).collect();
    
    // Atomic batch processing with Supervised Smart Commits
    let sequence_ids = tokio::task::spawn_blocking({
        let store = store.clone();
        let index = index.to_string();
        move || store.apply_batch(&index, ops)
    }).await??;

    Ok(sequence_ids)
}

// Alternative: Individual operations (less efficient)
async fn individual_insert(
    store: HybridStore,
    index: &str,
    documents: Vec<(String, serde_json::Value)>
) -> Result<Vec<u64>, StoreError> {
    let mut sequence_ids = Vec::new();

    for (id, content) in documents {
        let op = WalOp::Put {
            id,
            json_blob: Some(content),
        };
        
        let seq_id = tokio::task::spawn_blocking({
            let store = store.clone();
            let index = index.to_string();
            move || store.apply_write(&index, op)
        }).await??;
        
        sequence_ids.push(seq_id);
    }
    
    Ok(sequence_ids)
}
```

### Configuration Tuning

```rust
use storage::StorageConfig;
use std::path::PathBuf;

// High-performance configuration with Supervised Smart Commits
let high_perf_config = StorageConfig {
    shard_path: PathBuf::from("/fast-ssd/shard1"),
    indexer_memory_budget: 64 * 1024 * 1024, // 64MB default
    indexer_memory_min_mb: 64,               // 64MB minimum
    indexer_memory_max_mb: 512,              // 512MB maximum
    total_memory_limit_bytes: 8192 * 1024 * 1024, // 8GB total memory budget
    memory_pressure_threshold_percent: 90,   // Aggressive memory usage
    default_batch_size: 2000,                // Higher commit threshold
    wal_sync: false,                         // Skip fsync for speed
    quick_repair: true,
};

// High-durability configuration with frequent commits
let high_durability_config = StorageConfig {
    shard_path: PathBuf::from("/redundant-storage/shard1"),
    indexer_memory_budget: 32 * 1024 * 1024, // 32MB default
    indexer_memory_min_mb: 64,               // 64MB minimum
    indexer_memory_max_mb: 128,              // 128MB maximum
    total_memory_limit_bytes: 1024 * 1024 * 1024, // 1GB total memory budget
    memory_pressure_threshold_percent: 80,
    default_batch_size: 500,                 // Lower commit threshold
    wal_sync: true,                          // Always fsync
    quick_repair: true,
};

// Memory-constrained configuration
let low_memory_config = StorageConfig {
    shard_path: PathBuf::from("./shard1"),
    indexer_memory_budget: 32 * 1024 * 1024, // 32MB default
    indexer_memory_min_mb: 16,               // 16MB absolute floor (validation enforces >= 16)
    indexer_memory_max_mb: 64,               // 64MB maximum
    total_memory_limit_bytes: 512 * 1024 * 1024, // 512MB total memory budget
    memory_pressure_threshold_percent: 80,
    default_batch_size: 250,                 // Very low commit threshold
    wal_sync: true,
    quick_repair: true,
};
```

## Commit policy

A write is **durable** once its redb transaction commits — before the caller is answered,
whatever the settings below say. A Tantivy **commit** is what makes it **searchable**, and it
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
default 64. Both are per index, per shard, and together they bound the WAL tail a restart
replays when writes arrive faster than an interval covers.

The interval runs from the **oldest pending** write, not from the last commit, so an index
that has been idle takes a write, waits an interval, and commits once — rather than committing
on its first write and every write after it. The writer thread decides once per index per
drain, **after every caller in that drain has been answered**, so no write waits for a commit,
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
- A crash loses nothing acknowledged: uncommitted writes are replayed from the WAL on startup.

### Configuration

```toml
[search]
commit_interval_ms = 2000       # longest a write waits to become searchable under load
supervisor_timeout_secs = 3     # idle commit after the last write; keep >= the interval

[storage]
default_batch_size = 1000       # base of the count threshold (and of the 100x backstop)
```

## Tiered Cache Sizing for redb

CameoDB implements intelligent cache sizing for the redb storage engine that optimizes
steady-state memory usage across many shards on one node. A single cache size is chosen at
open time; the earlier two-phase "init boost" scheme was removed once recovery switched to
the persisted committed sequence, which needs no large startup cache.

### Database Size Tiers

| Database Size | Standard Cache |
|---------------|----------------|
| < 1MB         | 32MB           |
| < 100MB       | 64MB           |
| 100MB - 1GB   | 128MB          |
| > 1GB         | 256MB          |

### Per-Shard Memory Budgeting

When multiple shards run on a single node, memory is automatically divided to prevent overallocation:

- **Configured Limit**: Uses `total_memory_limit_bytes` when configured (> 0), otherwise falls back to system memory stats
- **Available Memory Pool**: 25% of the configured/detected available memory
- **Per-Shard Budget**: Divided equally among all shards
- **Safety Caps**: the tier figure is capped at the per-shard share of both the available
  pool (25% of available memory) and the total pool (50% of total memory), with a 32MB floor
  per shard (prevents OOM with many large shards)
- **Cross-Platform**: Uses system memory detection with macOS fallback (25% of total if unavailable)

### Example Log Output

```
HybridStore: calculated cache size (per-shard) \
  file_size_mb=2078 available_memory_mb=4096 total_memory_mb=16384 \
  max_shards=4 per_shard_available_mb=256 standard_cache_mb=256
HybridStore: Opening existing database normal_cache_mb=256
```

## Performance Characteristics

### Write Performance (Rust 2024 Optimized)
- **Single Operations**: ~0.5-3ms per operation (depends on fsync setting)
- **Batch Operations**: ~0.05-0.5ms per operation in batch (significant improvement)
- **Throughput**: ~2000-15000 ops/sec individual, ~10000-100000 ops/sec batched
- **Supervised Smart Commits**: Adaptive commit frequency based on memory budget and batch size, with eventual durability guarantees via async supervision
- **Modern Error Handling**: Rust 2024 `std::io::Error::other()` for better performance
- **Bottlenecks**: Disk I/O (fsync), tantivy indexing, mutex contention

### Multi-Tenant Performance
- **Index Isolation**: No performance interference between indices
- **Memory Scaling**: Dynamic memory budgets based on index size (32MB-512MB)
- **Commit Optimization**: Per-index Supervised Smart Commits with configurable thresholds and eventual durability guarantees
- **Cache Efficiency**: Independent IndexWriter/IndexReader caches per index

### Read Performance  
- **Point Queries**: ~0.1ms (redb B-tree lookup)
- **Range Queries**: ~1-10ms (depends on range size)
- **Search Queries**: ~10-100ms (depends on index size and query complexity)
- **Phrase Queries**: Supported via Tantivy's positional indexes (cost similar to search queries)

### Storage Efficiency
- **Compression**: Both redb and tantivy use compression
- **Overhead**: ~20-50% overhead for search indexes
- **Growth**: WAL grows monotonically (compaction planned)

### Memory Usage
- **Base**: ~10MB for empty store
- **Per Document**: ~1KB overhead for indexing
- **Configurable**: `indexer_memory_budget` controls tantivy buffer size

## Concurrency Model

### Thread Safety
```rust
// HybridStore implements Send + Sync
let store = Arc::new(HybridStore::new(config)?);

// Safe to share across threads and actors
let store1 = Arc::clone(&store);
let store2 = Arc::clone(&store);

tokio::spawn(async move {
    // Each task offloads blocking work to a dedicated thread pool
    let result = tokio::task::spawn_blocking(move || {
        store1.get_by_key("employees", "user:123")
    }).await;
});
```

### Locking & Caching Strategy

- **IndexWriter cache**
  - `IndexWriter` is cached per index in an `Arc<Mutex<IndexWriter>>`
  - Writers are created on first access and reused across writes
  - Supervised Smart Commits logic uses per-index operation counters to decide when to call `commit()`

- **IndexReader cache (internal)**
  - `HybridStore` maintains an internal reader cache, but `search_documents` currently:
    - Ensures the index exists via `get_or_create_index`
    - Opens a fresh Tantivy `Index` and `IndexReader` for each call
  - This leaves room to hook in reader reuse later without changing the external API.

- **Sequence counters**
  - A per-index `AtomicU64`, held in the index's entry (see *Per-index state* below)
  - Ensure per-tenant monotonic WAL IDs

- **Per-index state**
  - Everything a shard holds in memory for an index — writer, reader, sequence and commit
    counters, cached schema and field handles, document dictionary, warmup state, cached
    sizes — is one entry of one `DashMap` keyed by index name (`index_state.rs`)
  - An eviction, a drop and shutdown take the entry's contents out whole; the entry itself
    goes once nothing is held and none of its three locks (open, schema, reader reload) is
    held or waited on

- **redb concurrency**
  - Relies on redb’s internal MVCC and transaction model for safe concurrent reads/writes

### Read Behavior and Caching

- **Per-index read cache**
  - `get_by_key(index, key)` first checks an in-memory cache keyed by `(index, id)`
  - On cache hit: returns the cached `Vec<u8>` without touching redb
  - On cache miss: performs a redb lookup, then inserts the bytes into the cache
  - Bounded to a fixed number of entries per index (simple eviction when full)

- **Planned enhancements**
  - A more advanced LRU policy and negative caching are planned, but the current design
    already provides good locality for hot keys while keeping the implementation simple.

## Error Handling and Recovery

### Error Types

At a high level, storage operations can fail with the following **error categories**:

- **redb errors**
  - Low-level issues from the embedded KV store (I/O, storage, transaction, commit)
  - Typically indicate disk, filesystem, or data corruption problems

- **Indexing errors (tantivy)**
  - Failures while writing to or reading from the search index
  - Examples: index directory missing, schema mismatch, segment corruption

- **Serialization errors**
  - JSON encoding/decoding issues for WAL entries, documents, or schemas

- **Query errors**
  - Problems parsing or executing search queries (invalid syntax, unknown fields)

- **Not-found / logical errors**
  - Index or field does not exist (`IndexNotFound`, `FieldNotFound`)
  - Usually indicate a bug in higher layers or an incorrect API call

The `StoreError` enum captures these categories in a strongly typed way:

```rust
#[derive(Debug, thiserror::Error)]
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

    #[error("tantivy error: {0}")]
    Tantivy(#[from] tantivy::TantivyError),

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
}
```

### Recovery Scenarios

#### Partial Write Failure
```
Scenario: redb commit succeeds, tantivy commit fails
Recovery: WAL entry exists, can replay tantivy update
Status: Consistent (redb authoritative)
```

#### Crash During Write
```
Scenario: Process crashes mid-operation
Recovery: WAL replay on startup via recover_index()
Status: Consistent (uncommitted operations lost)
```

**WAL Recovery Implementation:**

Each Tantivy commit is stamped with the WAL sequence it covers, in the commit payload Tantivy
writes into `meta.json`. Because the stamp is written by the operation that publishes the
segments, it can never describe segments a crash prevented from landing. A commit then deletes
the WAL entries it covers, which is what makes the WAL itself the signal:

1. **Partition** (`recover_indices`) — one redb read transaction per shard. An index whose
   `wal_<index>` has no last entry has everything it ever took in Tantivy, and is skipped
   without opening Tantivy at all. This is a B-tree descent per index, not a scan, so an idle
   multi-terabyte index costs the same as an empty one.
2. **Replay** (`recover_index`) — only for indices with a tail. Read the checkpoint
   (`checkpoint_seq`: commit payload, else the `_recovery_meta` fallback, else a one-time
   `_seq` scan that backfills its answer), then apply every distinct id in `wal_<index>` above
   it. A WAL entry is just an id; the committed `data_<index>` row for that id decides the
   operation — a row means index the document as it stands, no row means it was deleted. Replay
   converges on committed state rather than re-enacting a log, so repeated writes to one
   document, or a put later deleted, cost one Tantivy operation instead of several.
3. **Seed the sequence counter** to `max(max_wal_seq, checkpoint_seq)`. The checkpoint term is
   required, not belt-and-braces: a clean stop leaves the WAL empty, so the WAL alone would
   restart numbering at zero and reissue sequences the index already spent.

Replay is idempotent — each put deletes its `id` term before adding the document — so a
checkpoint that lags is safe and a crash mid-recovery resumes from the last stamp. Recovery
cost therefore tracks what was in flight when the process stopped, not how much data is stored.

#### Index Corruption
```
Scenario: tantivy index becomes corrupted
Recovery: Rebuild index from redb data using WAL
Status: Recoverable (redb contains all data)
```

## Testing

The storage engine includes comprehensive integration tests:

```bash
# Run all storage tests
cargo test -p storage

# Run specific test suites
cargo test -p storage --test integration
cargo test -p storage search_documents
cargo test -p storage test_persistence
cargo test -p storage test_atomic_operations
```

### Test Coverage
- **Basic Operations**: Put, Get, Delete operations
- **Search Functionality**: Full-text search with relevance scoring
- **Serialization**: JSON conversion and serde compatibility
- **Atomicity**: Consistency across both storage engines
- **Persistence**: Data survives process restart
- **Concurrency**: Thread safety and performance
- **Error Handling**: Various failure scenarios
- **Async Integration**: spawn_blocking patterns with actors

## Search Functionality

### Overview
The storage engine now provides full-text search capabilities through the `search_documents` method, which integrates tantivy's search engine with serde-compatible serialization.

### Multi-Tenant Search API
```rust
pub fn search_documents(
    &self,
    index: &str,
    query: &str,
    limit: usize,
    _sort: Option<&SortSpec>,
) -> Result<(Vec<(f32, JsonValue)>, usize), StoreError>
```

Returns a tuple of `(results, total_hits)` where `total_hits` is the total number of matching documents (may exceed `limit`).

### Return Format
- **`f32`**: Relevance score (higher = more relevant)
- **`JsonValue`**: Document content as serde-compatible JSON
- **Vector**: Sorted by relevance score (descending)

### Usage Example
```rust
use storage::{HybridStore, StorageConfig};
use serde_json::Value as JsonValue;

// Multi-tenant search (no sorting)
let (results, total_hits) = store.search_documents("employees", "software engineer", 10, None)?;
println!("Total matches: {}", total_hits);

for (score, document) in results {
    println!("Score: {:.3}", score);
    println!("Title: {}", document["title"].as_str().unwrap_or("N/A"));
    println!("Content: {}", document["body"].as_str().unwrap_or("N/A"));
    println!("Index: employees");
    println!("---");
}

// Search across multiple indices
let indices = ["employees", "contractors", "vendors"];
for index in &indices {
    let (results, total) = store.search_documents(index, "software engineer", 5, None)?;
    println!("Results from {}: {}/{} matches", index, results.len(), total);
}
```

### Async Integration for Search
```rust
use tokio::task;

async fn async_multi_tenant_search(
    store: HybridStore,
    index: String,
    query: String,
    limit: usize
) -> Result<(Vec<(f32, JsonValue)>, usize), StoreError> {
    let (results, total_hits) = task::spawn_blocking(move || {
        store.search_documents(&index, &query, limit, None)
    }).await.map_err(|_| StoreError::Serialization("Task panicked".to_string()))??;
    
    Ok((results, total_hits))
}
```

### Query Syntax
Supports standard tantivy query syntax:
- **Simple terms**: `"engineer"` — searches all text/string fields by default
- **Phrase queries**: `"software engineer"`
- **Boolean operators**: `"software AND engineer"`
- **Field-specific**: `"title:manager"` (if fields are properly indexed)
- **Range queries**: `year:[2020 TO 2024]`, `price:{10 TO 100}`
- **Comparison operators**: `created_at:>2024-01-01`, `score:>=4.5`
- **Set operator**: `status: IN [active pending review]`

**Default Search Fields**: Only `text` and `json` fields are used as default search fields for unqualified queries (no `field:` prefix). Numeric, date, boolean, bytes, IP, and facet fields require explicit `field:value` syntax. This prevents parse errors when a generic text search would otherwise try to match against numeric fields.

**Lenient Parsing**: Queries are parsed with `parse_query_lenient()`, which gracefully handles type mismatches (e.g., `field:hello` on a numeric field skips that field instead of failing the entire query). Non-fatal parse errors are logged at debug level.

### Search Performance Characteristics
- **Latency**: ~10-100ms per index (depends on index size and query complexity)
- **Multi-tenant Isolation**: Each index maintains independent search performance
- **Memory Scaling**: Dynamic memory budgets (32MB-512MB) based on index size
- **Indexing**: Automatic when documents are written via `apply_write` or `apply_batch`
- **Supervised Smart Commits**: Configurable commit frequency optimizes search freshness vs performance with eventual durability guarantees

## Supported Schema Field Types

CameoDB supports a rich set of field types for indexing and storage. These types map directly to Tantivy schema definitions:

| Type | Description | Tantivy Mapping |
|------|-------------|-----------------|
| **`text`** | Standard full-text search field. Tokenized and indexed. | `TEXT` |
| **`string`** | Exact match field. Not tokenized; punctuation preserved. Case-sensitive. | `STRING` |
| **`boolean`** | Boolean value. Stored as true/false. Alias: `bool`. | `bool` |
| **`i64`** | 64-bit signed integer. Supports range queries and sorting. Aliases: `integer`, `int`, `number`, `signed`. | `i64` (FAST) |
| **`u64`** | 64-bit unsigned integer. Supports range queries and sorting. Aliases: `unsigned`, `uint`. | `u64` (FAST) |
| **`f64`** | 64-bit floating point. Supports range queries and sorting. Aliases: `float`, `double`, `decimal`. | `f64` (FAST) |
| **`date`** | DateTime field. Supports RFC3339, naive datetime, date-only, year-month, and year-only formats. Aliases: `datetime`, `timestamp`. | `date` (FAST) |
| **`bytes`** | Binary data field. Stored as byte arrays. Aliases: `binary`, `blob`. | `bytes` |
| **`ip`** | IP address field (IPv4/IPv6). IPv4 addresses are mapped to IPv6. | `ip` (IPv6) |
| **`json`** | Nested JSON object field. Searchable as unstructured text. Aliases: `object`, `document`. | JsonObject |
| **`facet`** | Categorical/hierarchical facet field for faceted search. Aliases: `category`, `tag`. | `facet` |

There is no separate `array` field type: every Tantivy field is multivalued, so a JSON array
takes the type its elements infer to (`{"risk_score": [9, 12]}` is an `i64` field holding two
values, `{"tags": ["a", "b"]}` a `text` field holding two terms).

> **Note:** The `id` field is always indexed as an untokenized `STRING` (exact match) and stored for document retrieval.

### Date Field Support

The `date` field type provides flexible date handling with automatic normalization:

**Supported Input Formats:**
- **RFC3339 with timezone**: `2024-01-05T12:00:00Z`, `2024-01-05T12:00:00+01:00`
- **Naive datetime** (no timezone, assumed UTC): `2024-01-05 12:00:00`, `2024-01-05T12:00:00`
- **Date-only** (midnight UTC): `2024-01-05`, `2024/01/05`, `20240105`
- **Year-month** (first day of month, midnight UTC): `2024-06`, `2001-12`
- **Year-only** (Jan 1 midnight UTC): `2024`, `2001`

**Normalization Behavior:**
- All naive formats are converted to UTC midnight timestamps
- RFC3339 timestamps are preserved as-is
- Original JSON values are stored unchanged in redb
- Tantivy indexes store normalized UTC timestamps for efficient queries

**Query Support:**
- Range queries: `publication_date:[2001 TO 2024]`
- Comparison queries: `publication_date:>2011`, `publication_date:<2020-06`
- Automatic query normalization for naive date inputs

## Serialization and Tantivy Integration

### The Challenge: Document Serialization

Initially, we attempted to return `Vec<tantivy::Document>` directly from actors for network transmission. However, this approach faced a critical limitation:

**Problem**: Tantivy does not provide serde features for `Document` serialization.

### Our Solution: JSON Conversion

Instead of trying to serialize tantivy documents directly, we leverage tantivy's built-in JSON conversion:

```rust
// ❌ ATTEMPTED: Direct serde serialization (not supported)
// Vec<tantivy::Document> // Cannot be serialized for actor communication

// ✅ SOLUTION: Convert to JSON via tantivy's built-in method
let doc: TantivyDocument = searcher.doc(doc_address)?;
let json_string = doc.to_json(&schema); // tantivy's built-in serialization
let json_doc: JsonValue = serde_json::from_str(&json_string)?; // Parse to serde type
```

### Key Technical Insights

#### Tantivy Type System
- **`tantivy::schema::Document`**: A trait defining document behavior
- **`tantivy::TantivyDocument`**: The concrete type implementing the Document trait
- **Trait Requirements**: The `to_json()` method requires the `Document` trait to be in scope

#### Import Strategy
```rust
use tantivy::schema::{Document, Field, Schema, STORED, STRING, TEXT};
use tantivy::TantivyDocument;

// Document trait must be in scope for to_json() method
let doc: TantivyDocument = searcher.doc(doc_address)?;
let json = doc.to_json(&schema); // Works because Document trait is imported
```

#### Serde Interoperability
```rust
// tantivy document → JSON string → serde Value → network serializable
TantivyDocument → String → JsonValue → Vec<u8> (for network transmission)
```

### Actor Integration Benefits

This approach enables distributed search across the actor system:

1. **Serializable Results**: `Vec<(f32, JsonValue)>` can be sent between actors
2. **Network Compatible**: JSON format works across language boundaries
3. **Type Safety**: Maintains Rust's type safety through the conversion pipeline
4. **Performance**: Leverages tantivy's optimized JSON serialization

### Thread Safety and Async Compatibility

```rust
// ✅ CORRECT: Actor usage pattern
impl MicroshardActor {
    pub async fn handle_search(&self, request: SearchRequest) -> Result<Vec<(f32, JsonValue)>, Error> {
        let store = Arc::clone(&self.store);
        
        // Offload blocking tantivy operations to thread pool
        let results = tokio::task::spawn_blocking(move || {
            store.search_documents(&request.query, request.limit, None)
        }).await??;
        
        Ok(results) // Can be serialized and sent to other actors
    }
}
```

## Future Enhancements

### Planned Features
- **Schema Evolution**: ✅ Implemented - Dynamic field addition with type inference and validation
- **Advanced Query Support**: Range queries ✅, faceted search, aggregations
- **WAL Compaction**: Periodic cleanup of old WAL entries
- **Cross-Index Search**: Federated search across multiple indices
- **Index Templates**: Predefined schemas for new indices
- **Backup/Restore**: Point-in-time backup capabilities per index
- **Replication**: Multi-node consistency with per-index replication
- **Compression**: Configurable compression algorithms
- **Metrics**: Performance monitoring and health checks per index

### Performance Optimizations
- **Supervised Smart Commits**: ✅ Implemented - Adaptive commit frequency based on memory budget with eventual durability guarantees via async supervision
- **Dynamic Memory Budgets**: ✅ Implemented - Per-index memory scaling (32MB-512MB)
- **Atomic Batch Processing**: ✅ Implemented - Single transaction for multiple operations
- **Multi-tenant Caching**: ✅ Implemented - Independent caches per index
- **Operation Counting**: ✅ Implemented - Lock-free AtomicU64 counters per index
- **Read Caching**: ✅ Implemented - Simple bounded cache (LRU policy planned)
- **Index Optimization**: Periodic segment merging (planned)
- **Async I/O**: Non-blocking operations where possible (planned)
