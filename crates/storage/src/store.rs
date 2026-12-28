//! `HybridStore` state and the write side: index and writer lifecycle, batch
//! and single writes, commits and checkpoints, WAL persistence and recovery,
//! warmup, and schema storage.
use crate::cache_pool::CachePool;
use crate::doc_codec::{DocDict, TABLE_DOC_DICT};
use crate::index_state::{IndexLock, IndexLockGuard, IndexStates, WriterArc};
use crate::layout::CLEAR_MARKER;
use crate::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use redb::{
    Database, Durability, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition,
};
use tantivy::collector::TopDocs;
use tantivy::query::AllQuery;
use tantivy::schema::{FAST, INDEXED, STORED, STRING, Schema, TEXT, Value as TantivyValue};
use tantivy::{Index, IndexReader, IndexWriter, Order};
use tracing::trace;

/// Schema metadata table: maps index names to their schema definitions.
pub(crate) const TABLE_SCHEMA: TableDefinition<&str, &[u8]> = TableDefinition::new("schema");

/// Recovery metadata table: maps index names to their last committed Tantivy sequence.
///
/// Written in the same transaction that truncates the WAL after a successful Tantivy commit.
/// Since the checkpoint moved into Tantivy's own commit payload this is a fallback rather
/// than the primary record: it is what tells recovery where an index stands when that index
/// was last committed by a build that predates the payload stamp. Nothing on the boot path
/// reads it for an index whose WAL is empty.
pub(crate) const TABLE_RECOVERY_META: TableDefinition<&str, u64> =
    TableDefinition::new("_recovery_meta");

/// Tag byte introducing a WAL entry that records only the document id.
///
/// The WAL exists to say *which documents* Tantivy may be behind on, and it is written in the
/// same redb transaction as the `data_<index>` row for that document. The row is therefore
/// always there to be read at replay time, and storing the document a second time in the WAL
/// bought nothing while doubling the bytes every write serialises and fsyncs.
///
/// Recovery reads the id, looks it up in `data_<index>`, and lets the answer decide the
/// operation: a row means the document should be indexed as it now stands, no row means it was
/// deleted. That is not a weaker record than the old one — replay converges on the committed
/// state of each id rather than re-enacting a log, so a put later overwritten, or deleted, in
/// the same tail resolves in one step instead of several.
///
/// `0x01` cannot begin a legacy entry: those are JSON objects, so they begin with `{`.
pub(crate) const WAL_ENTRY_ID_ONLY: u8 = 0x01;

/// Encode a WAL entry: the tag byte followed by the document id.
pub(crate) fn encode_wal_entry(id: &str) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(id.len() + 1);
    encoded.push(WAL_ENTRY_ID_ONLY);
    encoded.extend_from_slice(id.as_bytes());
    encoded
}

/// Read the document id out of a WAL entry, in either format.
///
/// Entries written before the id-only format are whole `WalOp` JSON values. They still decode
/// here — only their id is taken, and the document body they carry is ignored in favour of the
/// `data_<index>` row, so one replay path serves both formats and an upgrade needs no migration
/// of a WAL tail left behind by the previous build.
pub(crate) fn decode_wal_entry(bytes: &[u8]) -> Result<String, StoreError> {
    if let Some((&WAL_ENTRY_ID_ONLY, id_bytes)) = bytes.split_first() {
        return std::str::from_utf8(id_bytes)
            .map(str::to_string)
            .map_err(|e| {
                StoreError::Serialization(format!("WAL entry id is not valid UTF-8: {e}"))
            });
    }

    let legacy: WalOp =
        serde_json::from_slice(bytes).map_err(|e| StoreError::Serialization(e.to_string()))?;
    Ok(match legacy {
        WalOp::Put { id, .. } => id,
        WalOp::Delete { id } => id,
    })
}

/// Prefix of the string cameodb stamps into every Tantivy commit payload. The number after
/// it is the `wal_<index>` sequence that commit covers.
///
/// Tantivy writes the payload into `meta.json` as part of the commit itself, which is the
/// whole reason the checkpoint lives there. A checkpoint kept anywhere else is a second
/// write that can be interrupted, and the two orderings fail differently: recorded too early
/// it claims documents Tantivy never got, recorded too late it forces a replay of a tail
/// Tantivy already has. Inside the commit there is no window at all — if the segments are on
/// disk, so is the sequence that describes them.
pub(crate) const CHECKPOINT_PAYLOAD_PREFIX: &str = "cameodb:wal_seq=";

pub(crate) fn encode_checkpoint_payload(seq: u64) -> String {
    format!("{CHECKPOINT_PAYLOAD_PREFIX}{seq}")
}

pub(crate) fn decode_checkpoint_payload(payload: &str) -> Option<u64> {
    payload
        .strip_prefix(CHECKPOINT_PAYLOAD_PREFIX)?
        .parse()
        .ok()
}

/// Commit `writer`, recording `seq` as the WAL sequence the commit covers.
///
/// Every Tantivy commit in the process goes through here. One that skips the stamp leaves
/// the checkpoint behind on an index that is in fact up to date, and the next boot pays for
/// it by replaying a tail that is already indexed.
pub(crate) fn commit_writer_at(writer: &mut IndexWriter, seq: u64) -> Result<(), StoreError> {
    let mut prepared = writer.prepare_commit()?;
    prepared.set_payload(&encode_checkpoint_payload(seq));
    prepared.commit()?;
    Ok(())
}

/// The WAL sequence recorded in `tantivy_index`'s last commit.
///
/// Reads `meta.json` and nothing else, so the cost does not move with the size of the index.
/// `None` means the last commit predates the stamp; the caller resolves those from redb.
/// A `meta.json` that cannot be read is an error: taken for no stamp, it would seed the sequence
/// counter from an older checkpoint, below numbers already used.
pub(crate) fn tantivy_checkpoint_seq(tantivy_index: &Index) -> Result<Option<u64>, StoreError> {
    Ok(tantivy_index
        .load_metas()?
        .payload
        .as_deref()
        .and_then(decode_checkpoint_payload))
}

/// How many times a write reopens an index whose writer was detached under it before it
/// gives up with [`StoreError::WriterClosed`]. Eviction cannot cause the detach any more —
/// the write holds the index's init lock from open to writer lock, and `close_index` needs
/// the same lock — so what is left is a dead writer's retirement or a forced removal, both
/// rarer than the race the bound was sized for.
const LIVE_WRITER_ATTEMPTS: usize = 3;

/// Open an index's writer, waiting out a close that is still letting go of the previous one.
///
/// Tantivy's lockfile belongs to the `IndexWriter` and is released when it is dropped, which is
/// when its last `Arc` goes. A close on another thread detaches the writer and drops its guard
/// before it drops its own clone, so a write that reopens the index in that instant finds the
/// lock still held. A few milliseconds settle it; anything longer is a real second writer and
/// is reported as the error it is.
fn open_writer_past_a_close(
    tantivy_index: &Index,
    options: tantivy::indexer::IndexWriterOptions,
) -> Result<IndexWriter, tantivy::TantivyError> {
    const ATTEMPTS: u32 = 20;
    const PAUSE: Duration = Duration::from_millis(5);
    let mut attempt = 1;
    loop {
        match tantivy_index.writer_with_options(options.clone()) {
            Err(tantivy::TantivyError::LockFailure(
                tantivy::directory::error::LockError::LockBusy,
                _,
            )) if attempt < ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(PAUSE);
            }
            other => return other,
        }
    }
}

/// Lock an index writer, recovering it from a poisoned mutex: a panic applying one write is
/// caught per operation and the writer rebuilt, so poison is not a reason to fail the next.
fn lock_writer<'w>(writer: &'w Mutex<IndexWriter>, index: &str) -> MutexGuard<'w, IndexWriter> {
    writer.lock().unwrap_or_else(|poisoned| {
        tracing::error!(index = %index, "Writer mutex was poisoned, recovering");
        poisoned.into_inner()
    })
}

/// [`lock_writer`], waiting at most `timeout`: `None` if the writer stays held that long.
fn lock_writer_within<'w>(
    writer: &'w Mutex<IndexWriter>,
    index: &str,
    timeout: Duration,
) -> Option<MutexGuard<'w, IndexWriter>> {
    let start = Instant::now();
    loop {
        match writer.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                tracing::error!(index = %index, "Writer mutex was poisoned, recovering");
                return Some(poisoned.into_inner());
            }
            Err(std::sync::TryLockError::WouldBlock) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::sync::TryLockError::WouldBlock) => return None,
        }
    }
}

/// `pending_since` holds this while an index has nothing waiting for a commit.
pub(crate) const NOTHING_PENDING: u64 = 0;

/// How far past the count threshold an index may run before it commits regardless of the clock.
/// The interval is what normally triggers a commit; this, with [`COMMIT_BACKSTOP_ARENAS`], bounds
/// the WAL tail a restart replays when writes arrive faster than an interval can cover. Counted
/// in operations because a delete costs the writer a queued term whatever its size.
///
/// A hundred, so that at the default `default_batch_size` of 1,000 the interval stays the
/// trigger under a bulk load. At twenty, a shard taking 15,000 documents a second reached the
/// count in 1.3 s, ahead of its 2 s interval, and committed half again as often as the
/// interval asks: bulk measured 57–59k docs/s against 61–63k with the count out of the way.
/// The bytes bound what a restart replays whatever the document size, so the count is left to
/// bound what bytes do not measure — the operations themselves, deletes above all.
pub(crate) const COMMIT_BACKSTOP_MULTIPLE: u64 = 100;

/// The uncommitted bytes an index may hold on a shard before it commits regardless of the
/// clock, in writer arenas (`indexer_memory_min_mb`): what a restart replays is re-indexed
/// through that arena, so this bounds the replay at a few arena fills per index per shard.
///
/// Counted in bytes because the operation count alone said nothing about them: the same count
/// of one-megabyte documents is a thousand times the tail of one-kilobyte ones.
pub(crate) const COMMIT_BACKSTOP_ARENAS: u64 = 4;

/// What a drain's writes made of an index's next commit — see [`HybridStore::commit_due`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitDue {
    /// Not due: the interval has not passed and the count is under its threshold.
    No,
    /// Due by the interval or the count threshold; may wait a drain behind another commit.
    Due,
    /// At the backstop: commit now.
    AtBackstop,
}

/// How long startup warmup may spend faulting in segment structures before it gives up on
/// the indices it has not reached. Indices are warmed smallest-first, so the budget buys the
/// largest number of warm indices it can and leaves the rest to warm on demand.
pub(crate) const WARMUP_BUDGET: Duration = Duration::from_secs(60);

/// Counting semaphore bounding how many indices replay their WAL tail at once, across every
/// shard in the process.
///
/// Replay needs an `IndexWriter`, and an `IndexWriter` is worker threads plus an indexing
/// arena that reaches hundreds of megabytes on a large index. Recovery is driven per shard
/// and every shard on a node starts at the same moment, so a per-shard limit silently
/// multiplies by the shard count — the 16-shard node that was just killed for using too much
/// memory would answer by allocating 16 × cores arenas to recover from it. The cap is global
/// for that reason.
pub(crate) struct RecoveryGate {
    pub(crate) permits: Mutex<usize>,
    pub(crate) released: Condvar,
}

impl RecoveryGate {
    pub(crate) fn acquire(&self) -> RecoveryPermit<'_> {
        let mut permits = self
            .permits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while *permits == 0 {
            permits = self
                .released
                .wait(permits)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        *permits -= 1;
        RecoveryPermit { gate: self }
    }
}

pub(crate) struct RecoveryPermit<'a> {
    pub(crate) gate: &'a RecoveryGate,
}

impl Drop for RecoveryPermit<'_> {
    fn drop(&mut self) {
        let mut permits = self
            .gate
            .permits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *permits += 1;
        self.gate.released.notify_one();
    }
}

/// Four concurrent replays is enough to keep the disk busy without letting the arenas add up
/// to something the node cannot hold. It bounds a path that only runs at boot, and only for
/// the handful of indices that were mid-write when the process stopped.
pub(crate) static RECOVERY_GATE: LazyLock<RecoveryGate> = LazyLock::new(|| RecoveryGate {
    permits: Mutex::new(
        std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(4)
            .clamp(1, 4),
    ),
    released: Condvar::new(),
});

/// Opens the Tantivy index at `path` with this engine's tokenizers registered, through
/// [`IndexDirectory`](crate::directory::IndexDirectory).
pub(crate) fn open_tantivy_index(path: &Path) -> Result<Index, StoreError> {
    let index = Index::open(
        crate::directory::IndexDirectory::open(path).map_err(tantivy::TantivyError::from)?,
    )?;
    register_tokenizers(&index);
    Ok(index)
}

/// Creates a Tantivy index at `path` with this engine's tokenizers registered, through
/// [`IndexDirectory`](crate::directory::IndexDirectory).
pub(crate) fn create_tantivy_index(path: &Path, schema: Schema) -> Result<Index, StoreError> {
    let directory =
        crate::directory::IndexDirectory::open(path).map_err(tantivy::TantivyError::from)?;
    // What `Index::create_in_dir` checks, which `Index::create` would instead overwrite.
    if Index::exists(&directory).map_err(tantivy::TantivyError::from)? {
        return Err(tantivy::TantivyError::IndexAlreadyExists.into());
    }
    let index = Index::create(directory, schema, tantivy::IndexSettings::default())?;
    register_tokenizers(&index);
    Ok(index)
}

/// The name of an index's redb file in its directory, beside the Tantivy segments.
pub(crate) const INDEX_STORE_FILE: &str = "store.redb";

/// The name the redb file for `path` is made under, before it takes its own.
pub(crate) fn unfinished(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    path.with_file_name(name)
}

/// Make a new redb file at `path`: under another name, renamed once it is complete.
///
/// redb writes a new file in several steps, and one stopped among them is a file no open takes,
/// not even to make it again: a shard whose registry was left so could not open.
fn create_redb_file(builder: &redb::Builder, path: &Path) -> Result<Database, StoreError> {
    let part = unfinished(path);
    crate::layout::remove_if_present(&part)?;
    let db = builder.create(&part)?;
    fs::rename(&part, path)?;
    if let Some(dir) = path.parent() {
        crate::layout::sync_dir(dir)?;
    }
    Ok(db)
}

/// Open the redb file at `path` with a cache of `cache_bytes`, creating it if `create` and it
/// does not exist or is empty: an empty file holds nothing, and redb opens none.
///
/// redb repairs a file it was not closed cleanly on before `open` returns, and without a
/// recorded allocator state that repair walks the whole file. It is invisible unless reported:
/// the open just takes minutes. So it is reported, on the console as well as in the log.
pub(crate) fn open_redb_file(
    path: &Path,
    cache_bytes: usize,
    create: bool,
) -> Result<Database, StoreError> {
    let mut builder = redb::Builder::new();
    builder.set_cache_size(cache_bytes);
    let file_size = match fs::metadata(path) {
        Ok(metadata) if metadata.len() == 0 && create => return create_redb_file(&builder, path),
        Ok(metadata) => metadata.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => {
            return create_redb_file(&builder, path);
        }
        Err(e) => return Err(e.into()),
    };

    let repair_start = Instant::now();
    let repaired = Arc::new(AtomicBool::new(false));
    builder.set_repair_callback({
        let repaired = Arc::clone(&repaired);
        let db_path = path.display().to_string();
        move |session| {
            if !repaired.swap(true, Ordering::Relaxed) {
                // On the console as well as in the log, the one place this crate writes there:
                // a node logs at ERROR unless `RUST_LOG` says otherwise, and a repair can hold
                // the start for minutes before the startup banner, so without this the console
                // says nothing while it runs.
                println!(
                    "Repairing {db_path} ({} MB): it was not closed cleanly",
                    file_size / (1024 * 1024)
                );
                tracing::warn!(
                    db_path = %db_path,
                    file_size_mb = file_size / (1024 * 1024),
                    "Database was not closed cleanly; redb is repairing it before it opens"
                );
            }
            tracing::info!(
                db_path = %db_path,
                progress_percent = (session.progress() * 100.0).round() as u32,
                elapsed_ms = repair_start.elapsed().as_millis(),
                "redb repair in progress"
            );
        }
    });
    let db = builder.open(path)?;
    if repaired.load(Ordering::Relaxed) {
        println!(
            "Repaired {} in {:.1?}",
            path.display(),
            repair_start.elapsed()
        );
        tracing::warn!(
            db_path = %path.display(),
            file_size_mb = file_size / (1024 * 1024),
            elapsed_ms = repair_start.elapsed().as_millis(),
            "redb repair complete"
        );
    }
    Ok(db)
}

/// Begin a write transaction on `db` carrying the `quick_repair` setting.
///
/// Every write transaction is begun here. redb skips the repair on open only when the last
/// durable commit recorded its allocator state, so a single commit made without the setting is
/// enough to make the next crash pay for a full repair.
pub(crate) fn begin_write_on(
    db: &Database,
    quick_repair: bool,
) -> Result<redb::WriteTransaction, redb::TransactionError> {
    let mut txn = db.begin_write()?;
    txn.set_quick_repair(quick_repair);
    Ok(txn)
}

/// The schema row `db` stores for `index`, if any.
pub(crate) fn read_schema_row(
    read_txn: &redb::ReadTransaction,
    index: &str,
) -> Result<Option<IndexSchema>, StoreError> {
    let schema_table = match read_txn.open_table(TABLE_SCHEMA) {
        Ok(table) => table,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    match schema_table.get(index)? {
        Some(value) => serde_json::from_slice(value.value())
            .map(Some)
            .map_err(|e| StoreError::Serialization(e.to_string())),
        None => Ok(None),
    }
}

/// The highest sequence in `index`'s WAL table in `db`, or 0 when it is empty or absent.
///
/// `last()` descends to the rightmost leaf; it does not scan the table.
pub(crate) fn wal_tail_end(
    read_txn: &redb::ReadTransaction,
    index: &str,
) -> Result<u64, StoreError> {
    let wal_table_name = format!("wal_{}", index);
    let wal_table_def = TableDefinition::<u64, &[u8]>::new(&wal_table_name);
    match read_txn.open_table(wal_table_def) {
        Ok(table) => Ok(table.last()?.map_or(0, |(seq, _)| seq.value())),
        // No table at all: the index has never been written to.
        Err(redb::TableError::TableDoesNotExist(_)) => Ok(0),
        Err(err) => Err(err.into()),
    }
}

/// An empty `Immediate` commit on `db`: every commit before it is durable when it returns.
pub(crate) fn flush_db(db: &Database, quick_repair: bool) -> Result<(), StoreError> {
    let mut txn = begin_write_on(db, quick_repair)?;
    txn.set_durability(Durability::Immediate)?;
    txn.commit()?;
    Ok(())
}

/// The cache of an index's file opened for one read or write and closed after it: a few pages
/// of a few tables are all such a call reads.
pub(crate) const TRANSIENT_CACHE_BYTES: usize = 1024 * 1024;

/// Open the term dictionary of every indexed field of a segment, so that the first query on it
/// does not wait for the page faults behind them.
///
/// Only inverted indexes are warmed, because in tantivy 0.26 they are the only thing a
/// `SegmentReader` keeps: `inverted_index()` memoizes into `inv_idx_reader_cache`, so every
/// later query on the same searcher reuses the work. The two obvious neighbours do not memoize
/// and were dropped from this function:
///
/// - fast fields — `FastFieldReaders::u64()` and friends go through `read_columns()`, which
///   re-reads the columnar on every call; nothing is cached to hand the next query.
/// - the doc store — `SegmentReader::get_store_reader()` returns a *fresh* `StoreReader` with
///   its own block cache, dropped the moment warming returns, and the searcher builds its own
///   store readers regardless.
///
/// Warming those two bought page-cache residency and nothing else — which a segment this
/// process just wrote already has.
///
/// Called once for each segment, not for each searcher: a reload rebuilds every `SegmentReader`
/// and loses what it kept, but the segment's pages were read once already, and opening a
/// dictionary again is left to the query that wants that field. See [`HybridStore::warm_index`].
pub(crate) fn warm_segment(index: &str, segment_reader: &tantivy::SegmentReader) {
    for (field, field_entry) in segment_reader.schema().fields() {
        if !field_entry.is_indexed() {
            continue;
        }
        // Builds and caches this field's InvertedIndexReader (term dictionary).
        if let Err(e) = segment_reader.inverted_index(field) {
            trace!(
                index = %index,
                field = field_entry.name(),
                error = %e,
                "Warmup: could not open inverted index for field"
            );
        }
    }
}

/// The dictionary for the rows of one read transaction; see [`HybridStore::decode_row`].
///
/// An index cleared while it is read starts a dictionary of its own over again, and the rows the
/// read still sees were compressed against the one before: decoded with the new one they are an
/// error, or another document.
pub(crate) struct RowDict<'t> {
    txn: &'t redb::ReadTransaction,
    epoch: u64,
    held: Option<Arc<DocDict>>,
}

impl<'t> RowDict<'t> {
    /// `epoch` is [`HybridStore::dict_epoch`] from before `txn` began.
    pub(crate) fn new(txn: &'t redb::ReadTransaction, epoch: u64) -> Self {
        Self {
            txn,
            epoch,
            held: None,
        }
    }
}

/// `index`'s document dictionary as `txn` sees it; empty when it has none.
fn read_doc_dict(txn: &redb::ReadTransaction, index: &str) -> Result<DocDict, StoreError> {
    let bytes = match txn.open_table(TABLE_DOC_DICT) {
        Ok(table) => table
            .get(index)?
            .map_or_else(Vec::new, |bytes| bytes.value().to_vec()),
        Err(redb::TableError::TableDoesNotExist(_)) => Vec::new(),
        Err(err) => return Err(err.into()),
    };
    Ok(DocDict::new(bytes))
}

/// An index whose file has just been made and that the registry does not list yet: what it
/// holds keeps a name that differs only in case from being made meanwhile.
struct Unregistered<'a> {
    _creating: Option<std::sync::MutexGuard<'a, ()>>,
}

/// Multi-tenant hybrid storage engine combining redb and tantivy.
pub struct HybridStore {
    /// The shard's `_registry.redb`: which indexes it holds, and the drop markers.
    pub(crate) registry: Registry,
    /// Whether the shard's disk ignores case in file names, so that two indexes whose names
    /// differ only in case would share one directory.
    ignores_case: bool,
    /// Held while an index is made on such a disk, so two names that differ only in case are not
    /// both found free.
    creating: Mutex<()>,
    /// This shard's part of the node's redb cache, shared out among the files it holds open.
    pub(crate) cache_pool: Arc<CachePool>,
    /// Everything this shard holds in memory for each index — writer, reader, counters,
    /// caches and locks — one entry per index name; see [`crate::index_state`].
    pub(crate) indexes: IndexStates,
    /// The indexes whose file was found damaged; see [`crate::damage`].
    pub(crate) damaged: crate::damage::DamagedIndexes,
    /// The origin `pending_since` is measured from.
    pub(crate) commit_clock_epoch: std::time::Instant,
    /// Moves whenever an index's dictionary stops existing. A dictionary read under one value
    /// is not cached under another.
    pub(crate) doc_dict_epoch: Arc<AtomicU64>,
    /// Largest number of indexes *this shard* may hold open; `0` means no cap.
    ///
    /// The node-level `StorageConfig::max_open_indexes` divided by the shard count, so the
    /// figure an operator sets is the one the node obeys.
    pub(crate) max_open_indexes: usize,
    /// Cache expiration duration for index sizes (1 hour)
    pub(crate) index_cache_expiry: Duration,
    /// Storage configuration
    pub(crate) config: StorageConfig,
}

impl HybridStore {
    /// The node's redb cache, all its shards' together: a quarter of what the node may use before
    /// memory pressure, which is a share of its one memory limit (`limits.total_memory_limit_mb`).
    fn node_cache_bytes(config: &StorageConfig) -> u64 {
        use sysinfo::{MemoryRefreshKind, System};

        let available = if config.total_memory_limit_bytes > 0 {
            let pressure = config.memory_pressure_threshold_percent.clamp(1, 100) as u64;
            config.total_memory_limit_bytes.saturating_mul(pressure) / 100
        } else {
            let mut system = System::new();
            system.refresh_memory_specifics(MemoryRefreshKind::everything());
            if system.available_memory() > 0 {
                system.available_memory()
            } else {
                system.total_memory() / 4
            }
        };
        available / 4
    }

    /// Opens a shard's storage: upgrades a shard kept in the single-file layout first, then
    /// opens its registry and finishes whatever a stop interrupted.
    ///
    /// Nothing of an index is opened here: each index's file opens with the index, and closes
    /// when it is evicted (ROADMAP F13).
    ///
    /// # Arguments
    /// * `config` - Storage configuration
    /// * `total_shards` - Total number of shards on this node, among which its open-index cap
    ///   and its redb cache are divided
    pub fn new(config: StorageConfig, total_shards: usize) -> Result<Self, StoreError> {
        /// The indexes a node is taken to hold open when no cap is set.
        const UNCAPPED_OPEN_INDEXES: usize = 32;

        let init_start = Instant::now();
        fs::create_dir_all(&config.shard_path)?;

        crate::layout::upgrade_shard(&config.shard_path, config.quick_repair)?;

        let registry = Registry::open(&config.shard_path, config.quick_repair)?;
        crate::layout::settle_shard(&config.shard_path, &registry)?;

        let max_open_indexes =
            Self::per_shard_open_index_cap(config.max_open_indexes, total_shards);
        let cache_pool = CachePool::new(
            Self::node_cache_bytes(&config) / total_shards.max(1) as u64,
            match max_open_indexes {
                0 => Self::per_shard_open_index_cap(UNCAPPED_OPEN_INDEXES, total_shards),
                cap => cap,
            },
            config.quick_repair,
        );
        let (pool_bytes, share_bytes) = cache_pool.describe();
        tracing::info!(
            shard_path = %config.shard_path.display(),
            cache_pool_mb = pool_bytes / (1024 * 1024),
            equal_share_mb = share_bytes / (1024 * 1024),
            elapsed_ms = init_start.elapsed().as_millis(),
            "HybridStore: shard opened"
        );

        Ok(HybridStore {
            ignores_case: crate::layout::disk_ignores_case(
                &config.shard_path,
                crate::registry::REGISTRY_FILE,
            ),
            creating: Mutex::new(()),
            registry,
            cache_pool,
            indexes: IndexStates::new(),
            damaged: Default::default(),
            commit_clock_epoch: std::time::Instant::now(),
            doc_dict_epoch: Arc::new(AtomicU64::new(0)),
            max_open_indexes,
            index_cache_expiry: Duration::from_secs(3600), // 1 hour
            config: config.clone(),
        })
    }

    /// This index's document dictionary: the cached copy, or the table's if there is none.
    pub(crate) fn doc_dict(&self, index: &str) -> Result<Arc<DocDict>, StoreError> {
        if let Some(dict) = self.indexes.doc_dict(index) {
            return Ok(dict);
        }
        self.reload_doc_dict(index)
    }

    /// Read this index's dictionary from the table, and cache it if it is news.
    pub(crate) fn reload_doc_dict(&self, index: &str) -> Result<Arc<DocDict>, StoreError> {
        let epoch = self.dict_epoch();
        let dict = Arc::new(
            self.read_index(index, |read_txn| read_doc_dict(read_txn, index))?
                .unwrap_or_else(|| DocDict::new(Vec::new())),
        );
        self.publish_doc_dict(index, &dict, epoch);
        Ok(dict)
    }

    /// Cache `dict`, read or written while the epoch was `epoch`, unless an index has been
    /// deleted since or the cache already holds more of it.
    ///
    /// The check and the insert are under the map's lock for this name, and
    /// [`Self::forget_doc_dict`] moves the epoch before it takes that lock: so a dictionary read
    /// before a delete is either refused here or removed there.
    fn publish_doc_dict(&self, index: &str, dict: &Arc<DocDict>, epoch: u64) {
        self.indexes.publish_doc_dict(index, dict, || {
            self.doc_dict_epoch.load(Ordering::SeqCst) == epoch
        });
    }

    /// What a dictionary read now belongs to: it moves when an index's dictionary is deleted.
    pub(crate) fn dict_epoch(&self) -> u64 {
        self.doc_dict_epoch.load(Ordering::SeqCst)
    }

    /// The index's dictionary has just stopped existing: no copy of it may outlive that.
    fn forget_doc_dict(&self, index: &str) {
        self.doc_dict_epoch.fetch_add(1, Ordering::SeqCst);
        self.indexes.forget_doc_dict(index);
    }

    /// The document a stored row of `index` holds.
    ///
    /// `dict` is the dictionary as the read transaction the rows come from sees it, kept across
    /// a batch of them: the cached one if it is that one, fetched on the first row that needs
    /// it, and otherwise the transaction's own, which holds all its rows need.
    pub(crate) fn decode_row<'a>(
        &self,
        index: &str,
        stored: &'a [u8],
        dict: &mut RowDict<'_>,
    ) -> Result<std::borrow::Cow<'a, [u8]>, StoreError> {
        let needed = doc_codec::dictionary_needed(stored);
        if needed > 0 && dict.held.is_none() {
            // The epoch after the copy: unmoved, no delete came between the rows and it.
            dict.held = self
                .indexes
                .doc_dict(index)
                .filter(|_| self.dict_epoch() == dict.epoch);
        }
        if needed > dict.held.as_ref().map_or(0, |held| held.len()) {
            let own = Arc::new(read_doc_dict(dict.txn, index)?);
            self.publish_doc_dict(index, &own, dict.epoch);
            dict.held = Some(own);
        }
        let held = dict.held.as_deref().map_or(&[][..], DocDict::as_bytes);
        doc_codec::decode(stored, held).map_err(|e| {
            StoreError::CorruptIndex(format!("a document row of index '{index}': {e}"))
        })
    }

    /// Begin a write transaction on an index's file; see [`begin_write_on`].
    fn begin_write(&self, db: &Database) -> Result<redb::WriteTransaction, redb::TransactionError> {
        begin_write_on(db, self.config.quick_repair)
    }

    /// Where `index`'s redb file is, whether or not it exists.
    pub(crate) fn index_store_path(&self, index: &str) -> Result<PathBuf, StoreError> {
        Ok(self.index_dir(index)?.join(INDEX_STORE_FILE))
    }

    /// `index`'s redb file, opened and held if it is not open yet, which admits the index to the
    /// open set as a writer or a reader does; `None` when the index has no file and `create` is
    /// false.
    ///
    /// What the paths that serve an index use: its writer, and the reads of its documents. Its
    /// reader does not open the file: a search reads it only to fetch the page's documents. A
    /// file created here is registered before this returns.
    pub(crate) fn open_index_db(
        &self,
        index: &str,
        may_close_writers: bool,
        create: bool,
    ) -> Result<Option<Arc<Database>>, StoreError> {
        if let Some(db) = self.indexes.db(index) {
            self.indexes.touch(index);
            return Ok(Some(db));
        }
        let path = self.index_store_path(index)?;
        // Before admitting it: an index with nothing to open takes no place in the open set.
        if !create && !path.exists() {
            return Ok(None);
        }
        self.admit_open_index(index, may_close_writers);
        let file = self.indexes.lock(index, IndexLock::File);
        if let Some(db) = self.indexes.db(index) {
            return Ok(Some(db));
        }
        // A share by the file's size: a new index starts with an equal one, if the pool has it, and
        // is given more by the commits that make it larger.
        let returns = self.cache_pool.returns();
        let size = fs::metadata(&path).map_or(0, |m| m.len());
        let grant = self.cache_pool.grant(size);
        let Some((db, new)) =
            self.open_index_file(index, &path, create, grant.bytes() as usize, &file)?
        else {
            return Ok(None);
        };
        if new.is_some() {
            self.registry.register(index)?;
        }
        drop(new);
        let record = self.cache_pool.free_page_record(size);
        if grant.bytes() < 2 * record {
            tracing::warn!(
                index = %index,
                file_gb = size >> 30,
                record_mb = record >> 20,
                cache_mb = grant.bytes() >> 20,
                "Every commit to this index reads its record of free pages back from disk, up to \
                 three times over: its cache holds less than twice the record. Raise \
                 limits.total_memory_limit_mb"
            );
        }
        let db = Arc::new(db);
        self.indexes
            .install_db(index, Arc::clone(&db), grant, returns);
        Ok(Some(db))
    }

    /// Reopen `index`'s file with a larger cache, if its size has come to deserve at least twice
    /// what it has and the pool can spare it.
    ///
    /// Asked after a commit, when the file may have grown, and by a fetch once another file has
    /// given its share back ([`Self::regrow_index_cache`]). redb fixes a cache's size when a file
    /// opens, so the file is closed and opened again: a few milliseconds, and an empty cache.
    /// Nothing waits for this but callers that need the file meanwhile, which find its lock held.
    /// It is put off, to the next commit, while anyone is using the file: redb refuses to open a
    /// file this process still has open.
    pub(crate) fn grow_index_cache(&self, index: &str) {
        let Some((current, _)) = self.indexes.cache(index) else {
            return;
        };
        let returns = self.cache_pool.returns();
        let Ok(path) = self.index_store_path(index) else {
            return;
        };
        let Ok(size) = fs::metadata(&path).map(|m| m.len()) else {
            return;
        };
        if !self.cache_pool.worth_growing(current, size) {
            self.indexes.cache_weighed(index, returns);
            return;
        }
        let Some(_file) = self.indexes.try_lock(index, IndexLock::File) else {
            return;
        };
        let Some((db, grant)) = self.indexes.take_db_unshared(index) else {
            return;
        };
        // With `wal_sync` off, rows a write was answered for may be in redb's buffer alone. redb
        // writes them out as it closes, but can only log a failure to: so they are flushed here,
        // and a file that cannot be flushed is put back as it was.
        if !self.config.wal_sync
            && let Err(e) = flush_db(&db, self.config.quick_repair)
        {
            tracing::warn!(index = %index, error = %e, "Cache not resized: the flush before it failed");
            self.indexes.install_db(index, db, grant, returns);
            return;
        }
        drop(db);
        drop(grant);

        let returns = self.cache_pool.returns();
        let grant = self.cache_pool.grant(size);
        match open_redb_file(&path, grant.bytes() as usize, false) {
            Ok(db) => {
                tracing::debug!(
                    index = %index,
                    from_mb = current / (1024 * 1024),
                    to_mb = grant.bytes() / (1024 * 1024),
                    file_mb = size / (1024 * 1024),
                    "Index file reopened with a larger cache"
                );
                self.indexes.install_db(index, Arc::new(db), grant, returns);
            }
            // The index is open without its file: whoever needs it next opens it again, and
            // answers for it if it still cannot be opened.
            Err(e) => {
                tracing::warn!(index = %index, error = %e, "Could not reopen an index's file after resizing its cache");
            }
        }
    }

    /// [`Self::grow_index_cache`] for an index that is read and not written, which no commit asks
    /// for: only when a share has been given back since its own was last weighed, so an ordinary
    /// fetch pays a lookup.
    pub(crate) fn regrow_index_cache(&self, index: &str) {
        if let Some((_, weighed_at)) = self.indexes.cache(index)
            && weighed_at != self.cache_pool.returns()
        {
            self.grow_index_cache(index);
        }
    }

    /// The held file of an index whose writer the caller holds. A writer is closed together with
    /// its file, so neither means the index was dropped while the caller waited for the writer:
    /// retried, the write finds out. A writer without a file is one whose file is being reopened
    /// with another cache ([`Self::grow_index_cache`]): waited for, or opened here if that failed.
    fn writer_db(&self, index: &str) -> Result<Arc<Database>, StoreError> {
        self.refuse_if_damaged(index)?;
        if let Some(db) = self.indexes.db(index) {
            return Ok(db);
        }
        if self.indexes.writer(index).is_some()
            && let Some(db) = self.open_index_db(index, true, false)?
        {
            return Ok(db);
        }
        Err(StoreError::WriterClosed(index.to_string()))
    }

    /// Run `f` on `index`'s redb file: the held one when the index is open, otherwise one opened
    /// for this call alone, which leaves the open set as it was. `None`, without running `f`,
    /// when the index has no file and `create` is false.
    ///
    /// What writes about an index use when it may be closed — its schema row, its checkpoint,
    /// the durability barrier — so that they do not evict the indexes in use. Reads go through
    /// [`Self::read_index`], which writes nothing to the file. A file created here holds what `f`
    /// wrote before it is registered: if `f` fails, or the node stops before that, the index was
    /// never made, and a drop marker for its name is still there.
    pub(crate) fn with_index_db<R>(
        &self,
        index: &str,
        create: bool,
        f: impl FnOnce(&Database) -> Result<R, StoreError>,
    ) -> Result<Option<R>, StoreError> {
        self.refuse_if_damaged(index)?;
        if let Some(db) = self.indexes.db(index) {
            return self.on_index_file(index, || f(&db)).map(Some);
        }
        let path = self.index_store_path(index)?;
        if !create && !path.exists() {
            return Ok(None);
        }
        let file = self.indexes.lock(index, IndexLock::File);
        self.with_index_db_locked(index, create, &file, f)
    }

    /// [`Self::with_index_db`] for a caller that holds the index's file lock.
    fn with_index_db_locked<R>(
        &self,
        index: &str,
        create: bool,
        file: &IndexLockGuard<'_>,
        f: impl FnOnce(&Database) -> Result<R, StoreError>,
    ) -> Result<Option<R>, StoreError> {
        self.refuse_if_damaged(index)?;
        if let Some(db) = self.indexes.db(index) {
            return self.on_index_file(index, || f(&db)).map(Some);
        }
        let path = self.index_store_path(index)?;
        let Some((db, new)) =
            self.open_index_file(index, &path, create, TRANSIENT_CACHE_BYTES, file)?
        else {
            return Ok(None);
        };
        let done = self.on_index_file(index, || f(&db));
        if new.is_some() {
            match &done {
                Ok(_) => self.registry.register(index)?,
                Err(_) => {
                    drop(db);
                    self.discard_unregistered(index, &path);
                }
            }
        }
        done.map(Some)
    }

    /// Delete the file at `path` of an index whose creation failed before it was registered,
    /// and its directory if that leaves it empty. Best effort: what stays is nobody's, and the
    /// next creation of the name or the next start deletes it.
    fn discard_unregistered(&self, index: &str, path: &Path) {
        if let Err(e) = fs::remove_file(path) {
            tracing::warn!(
                index = %index,
                error = %e,
                "Could not delete the file of an index whose creation failed"
            );
        }
        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir(dir);
        }
    }

    /// Run `f` in a read transaction on `index`'s redb file: the held one when the index is open,
    /// otherwise one opened read-only for this call alone. `None`, without running `f`, when the
    /// index has no file.
    ///
    /// What reads about an index use — its schema, its WAL tail, its counts — and every read that
    /// goes over all of a shard's indexes. A read-write open is no place for them: redb writes and
    /// flushes the file's header when it opens one and again when it closes it, so a listing, a
    /// schema survey or boot's WAL scan over thousands of indexes was thousands of flushes. A
    /// read-only open writes nothing, and leaves the open set as it was. A file that was not
    /// closed cleanly cannot be opened read-only; it is opened read-write once, which repairs it.
    pub(crate) fn read_index<R>(
        &self,
        index: &str,
        f: impl FnOnce(&redb::ReadTransaction) -> Result<R, StoreError>,
    ) -> Result<Option<R>, StoreError> {
        if let Some(db) = self.indexes.db(index) {
            return self.on_index_file(index, || f(&db.begin_read()?)).map(Some);
        }
        if !self.index_store_path(index)?.exists() {
            return Ok(None);
        }
        let file = self.indexes.lock(index, IndexLock::File);
        self.read_index_locked(index, &file, f)
    }

    /// [`Self::read_index`] for a caller that holds the index's file lock.
    fn read_index_locked<R>(
        &self,
        index: &str,
        _file: &IndexLockGuard<'_>,
        f: impl FnOnce(&redb::ReadTransaction) -> Result<R, StoreError>,
    ) -> Result<Option<R>, StoreError> {
        if let Some(db) = self.indexes.db(index) {
            return self.on_index_file(index, || f(&db.begin_read()?)).map(Some);
        }
        let path = self.index_store_path(index)?;
        let mut builder = redb::Builder::new();
        builder.set_cache_size(TRANSIENT_CACHE_BYTES);
        self.on_index_file(index, || match builder.open_read_only(&path) {
            Ok(db) => f(&db.begin_read()?).map(Some),
            Err(redb::DatabaseError::Storage(redb::StorageError::Io(e)))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(None)
            }
            Err(redb::DatabaseError::RepairAborted) => {
                let db = open_redb_file(&path, TRANSIENT_CACHE_BYTES, false)?;
                f(&db.begin_read()?).map(Some)
            }
            Err(e) => Err(e.into()),
        })
    }

    /// Open `index`'s file at `path`, or create it when `create`; `None` when it does not exist
    /// and `create` is false. With an [`Unregistered`], the index is new: the caller registers
    /// it, and it exists from then on. A start that finds it unregistered deletes it, since it
    /// was not done.
    fn open_index_file(
        &self,
        index: &str,
        path: &Path,
        create: bool,
        cache_bytes: usize,
        _file: &IndexLockGuard<'_>,
    ) -> Result<Option<(Database, Option<Unregistered<'_>>)>, StoreError> {
        // Until it is registered, and asked again under the lock: a name that differs only in
        // case may have been made since `path` was resolved, and the directory is then its own.
        let new = (create && !self.registry.is_live(index)?).then(|| Unregistered {
            _creating: self.ignores_case.then(|| {
                self.creating
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            }),
        });
        if new.is_some() {
            self.index_dir(index)?;
            if let Some(dir) = path.parent()
                && dir.exists()
            {
                crate::layout::clear_leftovers(dir)?;
            }
        }
        if path.exists() {
            let db = self.on_index_file(index, || open_redb_file(path, cache_bytes, false))?;
            return Ok(Some((db, new)));
        }
        if !create {
            return Ok(None);
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let db = open_redb_file(path, cache_bytes, true)?;
        Ok(Some((db, new)))
    }

    /// Make every redb commit so far on `index`'s file durable, ahead of a Tantivy commit that
    /// may cite it.
    ///
    /// With `wal_sync` off, writes commit at `Durability::None`: visible, not yet on disk. A
    /// Tantivy commit is durable when it returns, so without this a crash after one could keep
    /// documents in the search index whose rows redb never wrote — the derived index ahead of
    /// its source, which replay cannot repair because it only ever replays forward (ROADMAP
    /// O1). redb makes every non-durable commit durable with the next durable one, so an empty
    /// `Immediate` transaction is the whole barrier: one flush per Tantivy commit, not one per
    /// write. With `wal_sync` on every write is durable already, and this does nothing. Each
    /// index has a file of its own, so the flush covers this index's writes and no other's.
    pub(crate) fn durability_barrier(&self, index: &str) -> Result<(), StoreError> {
        if self.config.wal_sync {
            return Ok(());
        }
        self.with_index_db(index, false, |db| flush_db(db, self.config.quick_repair))?;
        Ok(())
    }

    /// Gracefully shutdown the HybridStore, releasing all locks and resources
    pub fn shutdown(&self) -> Result<(), StoreError> {
        tracing::info!("HybridStore: Starting graceful shutdown");

        // Check which indices have pending operations
        let indices_with_pending_ops: Vec<String> = self.indexes.pending_operations();

        if indices_with_pending_ops.is_empty() {
            tracing::info!("No pending operations, skipping commits during shutdown");
        } else {
            tracing::info!(
                indices_count = indices_with_pending_ops.len(),
                indices = ?indices_with_pending_ops,
                "Committing indices with pending operations during shutdown"
            );
        }

        // The writers to commit, collected before any is locked: waiting on a writer while
        // iterating the map held one of its shards against every open and close of an index in
        // it, for as long as the wait lasted.
        let pending: Vec<(String, WriterArc)> = indices_with_pending_ops
            .iter()
            .filter_map(|index| Some((index.clone(), self.indexes.writer(index)?)))
            .collect();

        for (index, writer_arc) in pending {
            let Some(mut writer) = lock_writer_within(&writer_arc, &index, Duration::from_secs(5))
            else {
                tracing::error!(
                    index = %index,
                    "Writer lock timeout during shutdown, skipping commit; the WAL still holds \
                     what it buffered, and the next open replays it"
                );
                continue;
            };
            // Committed and checkpointed as a close commits it, the sequence read under the lock.
            let committed = self
                .commit_locked_writer(&index, &mut writer)
                .and_then(|seq| self.checkpoint_after_commit(&index, seq));
            drop(writer);
            if let Err(e) = committed {
                tracing::warn!(
                    index = %index,
                    error = %e,
                    "Failed to commit index during shutdown; the next open replays the WAL tail"
                );
            }
        }

        // Release everything held for every index, rather than leaving it to whenever the last
        // `Arc` to this store happens to drop: the readers hold every open index's mmaps and the
        // writers tantivy's `.tantivy-writer.lock` flock. Dropping an `IndexWriter` joins its
        // merge threads, so that cost lands here — inside the caller's shutdown timeout —
        // instead of on whichever thread outlives it. Dropped after the map's locks are
        // released, as an eviction drops them.
        let held = self.indexes.take_all();

        // A final durable commit on every open index's file before it closes, so the next start
        // finds each one closed cleanly and replays nothing it need not.
        let redb_start = std::time::Instant::now();
        for db in held.iter().filter_map(|held| held.db()) {
            if let Err(e) = flush_db(db, self.config.quick_repair) {
                tracing::warn!(error = %e, "Failed to flush an index's file at shutdown");
            }
        }
        drop(held);
        let redb_elapsed = redb_start.elapsed();
        if redb_elapsed > std::time::Duration::from_secs(10) {
            tracing::warn!(elapsed = ?redb_elapsed, "Redb shutdown flush exceeded 10s");
        } else {
            tracing::debug!(elapsed = ?redb_elapsed, "Redb shutdown flush completed");
        }

        tracing::info!("HybridStore: Graceful shutdown completed");
        Ok(())
    }

    /// Whether an `IndexWriter` is currently open for `index`.
    ///
    /// A writer is the expensive resource in this engine — worker threads plus an indexing
    /// arena — so this answers "did that operation have to open one", which is the difference
    /// between a boot that scales with in-flight writes and one that scales with stored data.
    pub fn has_open_writer(&self, index: &str) -> bool {
        self.indexes.has_writer(index)
    }

    /// Forcefully remove a writer from cache, even if locked.
    /// Last-resort operation for stuck writers. WARNING: May cause data loss.
    /// Returns true if writer was removed, false if not found.
    pub fn force_remove_writer(&self, index: &str) -> bool {
        if let Some(writer_arc) = self.indexes.take_writer(index) {
            if writer_arc.try_lock().is_ok() {
                tracing::warn!(index = %index, "Force-removing writer (lock available)");
            } else {
                tracing::error!(index = %index, "Force-removing LOCKED writer - data loss possible");
            }
            drop(writer_arc);
            true
        } else {
            tracing::debug!(index = %index, "No writer to force-remove");
            false
        }
    }

    /// Drop everything this shard holds in memory for `index`, leaving the disk alone.
    ///
    /// **This is the unit of eviction.** The writer is the part worth evicting — it owns the
    /// indexing arena and the `indexer_num_threads + merge_num_threads` OS threads that come
    /// with it — but the reader is not a small one either: an `IndexReader` with its segment
    /// readers and their fast-field caches. An index is closed when everything held for it
    /// is, which is why it is all one entry, taken out whole ([`crate::index_state`]).
    ///
    /// The index's locks are not dropped while anyone holds or waits on them: a concurrent
    /// `get_or_create_index` may hold the init lock, and replacing it would let a later caller
    /// initialize the same index in parallel with that holder. The entry goes when the last of
    /// them is released.
    ///
    /// The caller holds the index's reload lock (`_reload`), which a reader's first open holds
    /// from before it reads `meta.json` until the reader is cached. So an open either finished
    /// before this, and its reader goes with the rest, or starts after it; without that, a
    /// reader opened before a drop was cached after it, on the dropped index's schema.
    ///
    /// The caller holds the index's file lock (`_file`) as well, until what was held is dropped
    /// here: the file is closed before any open of it can start, which redb would refuse while
    /// this process still has it open.
    ///
    /// Callers that are *evicting* must commit first, and use [`Self::close_index_caches`].
    /// Callers that are *deleting* must not, and call this directly.
    fn drop_index_caches(
        &self,
        index: &str,
        _reload: &IndexLockGuard<'_>,
        _file: &IndexLockGuard<'_>,
    ) {
        // Dropped here, outside the map's lock: the last reference to a writer joins its threads.
        drop(self.indexes.take(index));
    }

    /// [`Self::drop_index_caches`] for an index that goes on under the same name: everything
    /// but its file, returned if it was open, which stays open.
    fn drop_caches_but_db(
        &self,
        index: &str,
        _reload: &IndexLockGuard<'_>,
        _file: &IndexLockGuard<'_>,
    ) -> Option<Arc<Database>> {
        let (caches, db) = self.indexes.take_all_but_db(index);
        drop(caches);
        db
    }

    /// [`Self::drop_index_caches`] for an eviction: nothing is taken, and `false` returned, while
    /// a read still holds the index's file, which would otherwise stay open past the close.
    fn close_index_caches(
        &self,
        index: &str,
        _reload: &IndexLockGuard<'_>,
        _file: &IndexLockGuard<'_>,
    ) -> bool {
        match self.indexes.take_unshared(index) {
            Some(held) => {
                drop(held);
                true
            }
            None => false,
        }
    }

    /// This shard's share of the node-wide open-index cap.
    ///
    /// Rounded *up*, and never to zero: a node configured for fewer open indexes than it has
    /// shards would otherwise give each shard a cap of zero, and a cap of zero reads as "no
    /// cap" everywhere else in this file. One per shard is the smallest honest answer.
    fn per_shard_open_index_cap(node_cap: usize, total_shards: usize) -> usize {
        if node_cap == 0 {
            return 0;
        }
        let shards = total_shards.max(1);
        node_cap.div_ceil(shards).max(1)
    }

    /// Record that `index` was used, if this shard is holding it open.
    ///
    /// Takes the map's shared guard rather than an exclusive one: the stamp is an atomic store
    /// through `&OpenIndex`, so concurrent readers of different indexes never queue behind each
    /// other, and two uses of the same index racing to stamp it is a race whose outcome is
    /// "recently used" either way.
    pub(crate) fn touch_open_index(&self, index: &str) {
        self.indexes.touch(index);
    }

    /// Admit `index` to the open set, closing colder indexes first if it is full.
    ///
    /// Called on the path that is *about to* open a writer or a reader, so the admission and
    /// the work it accounts for cannot drift apart.
    ///
    /// **The cap is enforced, not guaranteed, and the difference is deliberate.** A victim is
    /// skipped when its writer mutex is not free, because taking it here would mean blocking
    /// an opener on somebody else's commit — and, in the one case that matters, blocking it on
    /// a lock the *calling thread* already holds, which is a deadlock rather than a delay.
    /// When no victim can be closed the index is admitted anyway and the overshoot is logged:
    /// exceeding the cap is recoverable and the next admission will try again, while a
    /// deadlocked writer thread is not.
    ///
    /// **A reader evicts readers only** (`may_close_writers` false). Closing an index with a
    /// writer commits what it buffered, and an admission for a search runs on a read-pool
    /// thread: a cold index's first search paid an unrelated index's commit and fsyncs, while
    /// the reader it was making room for holds no arena and no threads — not the cost the cap
    /// exists to bound. So a reader takes the place of the coldest index open for reading
    /// only, and when every colder index holds a writer it is admitted past the cap. That
    /// overshoot is one at most: the next reader's admission closes this one first.
    pub(crate) fn admit_open_index(&self, index: &str, may_close_writers: bool) {
        if self.indexes.touch(index) {
            return;
        }

        if self.max_open_indexes > 0 {
            // A victim can be taken by a write or a read between being chosen and being closed.
            // It is not chosen again by this call, which goes on to the next coldest: one index
            // that stays in use would otherwise keep every other from being closed. Each round
            // closes an index or rules one out, so the loop ends.
            let mut busy: Vec<String> = Vec::new();
            // `>=` because this call is about to add one.
            while self.indexes.open_count() >= self.max_open_indexes {
                match self
                    .indexes
                    .coldest_closable(index, &busy, may_close_writers)
                {
                    Some(victim) => {
                        if !self.close_index(&victim) {
                            busy.push(victim);
                        }
                    }
                    None if !may_close_writers => {
                        tracing::debug!(
                            index = %index,
                            open = self.indexes.open_count(),
                            cap = self.max_open_indexes,
                            "Open-index cap: every colder index holds a writer or is being \
                             read; reader admitted past it"
                        );
                        break;
                    }
                    None => {
                        tracing::warn!(
                            index = %index,
                            open = self.indexes.open_count(),
                            cap = self.max_open_indexes,
                            "Open-index cap exceeded: every colder index is busy"
                        );
                        break;
                    }
                }
            }
        }

        self.indexes.mark_open(index);
    }

    /// How many indexes this shard is holding open — the number `max_open_indexes` bounds.
    pub fn open_index_count(&self) -> usize {
        self.indexes.open_count()
    }

    /// This shard's share of the open-index cap; `0` when uncapped.
    pub fn open_index_cap(&self) -> usize {
        self.max_open_indexes
    }

    /// Whether this shard currently holds `index` open. Says nothing about whether the index
    /// exists: a closed index and an absent one look the same from memory, which is the point.
    pub fn is_index_open(&self, index: &str) -> bool {
        self.indexes.is_open(index)
    }

    /// Commit what `index` holds and drop every structure this shard keeps for it.
    ///
    /// The eviction path, and the inverse of opening one. The data on disk is untouched: the
    /// next reference to this name reopens it and replays whatever the commit did not capture.
    ///
    /// A failed commit evicts anyway, which is the behaviour the admin eviction endpoint
    /// already has and `writer_eviction_test` already pins: the documents are in redb's WAL
    /// until a commit checkpoints past them, so dropping an uncommitted writer costs a replay
    /// on reopen rather than the documents.
    ///
    /// Runs on whichever thread is admitting another index, not on this one's writer thread,
    /// so it takes the writer only if it is free and holds it from the commit through dropping
    /// the caches: a write either finished before (and is in the commit) or starts after (and
    /// finds the writer gone, see `lock_live_writer`). Returns `false`, closing nothing, when a
    /// write holds the writer — the caller picks another victim rather than wait on it.
    pub fn close_index(&self, index: &str) -> bool {
        // The init lock first, and only ever by trying. A write holds it from before the index
        // is opened until its writer is locked, so a lock that is not free means the index is
        // mid-open — and a close landing in that span would drop caches the opener is about to
        // fill, then have the opener's writer removed under it. Reported like a busy writer:
        // nothing closed, the caller picks another victim. Getting it makes the rest of this
        // atomic against an open, the commit included.
        //
        // Declared before the writer, so it is released after the writer goes: the last
        // reference to it drops here, and an open waiting on this lock finds the lockfile free.
        let Some(_init_guard) = self.indexes.try_lock(index, IndexLock::Init) else {
            return false;
        };

        let Some(writer_arc) = self.indexes.writer(index) else {
            // Open for reading only: nothing buffered, nothing to commit. A reader being opened
            // holds the reload lock, and is skipped like a busy writer.
            let Some(reload) = self.indexes.try_lock(index, IndexLock::Reload) else {
                return false;
            };
            let Some(file) = self.indexes.try_lock(index, IndexLock::File) else {
                return false;
            };
            if !self.close_index_caches(index, &reload, &file) {
                return false;
            }
            tracing::debug!(index = %index, "Index closed");
            return true;
        };
        let mut writer = match writer_arc.try_lock() {
            Ok(writer) => writer,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };

        if self.get_operations_count(index) > 0 {
            // Reloaded between the commit and the checkpoint, as `commit_index` does: the
            // reader is dropped from the map below, but a caller that cloned it before the
            // close still searches through it, and a clone shares the reload. Without it that
            // clone kept the pre-commit searcher while the count it is read beside went to
            // zero — which a delete by query reads as "the searcher is current" and skips its
            // presence check on.
            let committed = self
                .commit_locked_writer(index, &mut writer)
                .and_then(|seq| {
                    self.smart_refresh_reader(index)?;
                    self.checkpoint_after_commit(index, seq)
                });
            if let Err(e) = committed {
                tracing::warn!(
                    index = %index,
                    error = %e,
                    "Close: commit failed, closing anyway; the WAL still holds what it buffered"
                );
            }
        }
        // Taken after the commit, whose reload takes it too. Busy means a reader is being
        // opened or reloaded: what was committed stays committed, and nothing is closed.
        let Some(reload) = self.indexes.try_lock(index, IndexLock::Reload) else {
            return false;
        };
        // Busy means the file is being opened, or read without the index being open.
        let Some(file) = self.indexes.try_lock(index, IndexLock::File) else {
            return false;
        };
        if !self.close_index_caches(index, &reload, &file) {
            return false;
        }
        drop(writer);
        tracing::debug!(index = %index, "Index closed");
        true
    }

    /// Highest `_seq` present in the index, found by ordering on the `_seq` fast field.
    ///
    /// Last resort only. Despite returning a single document this reads the `_seq` column of
    /// every segment, so it costs O(segments × docs) — on a multi-terabyte index, minutes.
    /// It is reachable for one index at most once: an index that still has a WAL tail and
    /// whose last commit carries neither a payload stamp nor a `_recovery_meta` row. The
    /// commit that ends that replay stamps a payload, and the path is dead for that index
    /// from then on.
    pub(crate) fn get_highest_indexed_seq(&self, tantivy_index: &Index) -> Result<u64, StoreError> {
        let reader: IndexReader = tantivy_index
            .reader_builder()
            .reload_policy(tantivy::ReloadPolicy::Manual)
            .try_into()?;
        let searcher = reader.searcher();
        let schema = searcher.index().schema();
        let doc_count = searcher.num_docs();

        // Get the _seq field from schema
        let seq_field = schema
            .get_field("_seq")
            .map_err(|_| StoreError::FieldNotFound("_seq field missing".to_string()))?;

        // Get one document sorted by _seq descending to find the highest value
        let top_collector = TopDocs::with_limit(1).order_by_u64_field("_seq", Order::Desc);
        let top_docs = searcher.search(&AllQuery, &top_collector)?;

        tracing::debug!(
            doc_count = doc_count,
            top_docs_len = top_docs.len(),
            "get_highest_indexed_seq: Tantivy search completed"
        );

        // CRITICAL: The sort key returned by order_by_u64_field is u64::MAX - actual_value
        // We must retrieve the actual _seq value from the document's stored fields
        if let Some((inverted_sort_key, doc_address)) = top_docs.first() {
            let doc: tantivy::TantivyDocument = searcher.doc(*doc_address)?;
            if let Some(value) = doc.get_first(seq_field)
                && let Some(seq) = value.as_u64()
            {
                tracing::debug!(
                    inverted_sort_key = ?inverted_sort_key,
                    actual_seq = seq,
                    doc_address = ?doc_address,
                    "get_highest_indexed_seq: Retrieved actual _seq from stored fields"
                );
                return Ok(seq);
            } else {
                // The fast field orders this document as the highest `_seq`, and the stored
                // fields cannot read a value on it. Nothing here can reconstruct one the
                // caller could trust, and a wrong checkpoint seeds a replay window — so the
                // scan fails, and with it the index open that asked.
                return Err(StoreError::CorruptIndex(format!(
                    "the top document by _seq ({inverted_sort_key:?} at {doc_address:?}) \
                     carries no stored _seq value to read"
                )));
            }
        } else {
            tracing::debug!("get_highest_indexed_seq: No documents found in index");
        }

        // No documents found, return 0
        Ok(0)
    }

    /// The WAL sequence Tantivy has durably indexed for `index`.
    ///
    /// Three sources, in descending order of trust:
    ///
    /// 1. The Tantivy commit payload, written inside the commit, so it cannot describe a
    ///    segment set that is not on disk.
    /// 2. `_recovery_meta`, written in the transaction that truncates the WAL right after a
    ///    successful commit. It can lag the payload by one commit but never lead it, because
    ///    nothing writes it until the commit it describes has returned.
    /// 3. The `_seq` fast field, scanned. Correct but expensive, available only on an index
    ///    old enough to carry the field, and needed only when the two above have no answer.
    ///
    /// Taking the maximum is safe precisely because none of the three can report a sequence
    /// Tantivy does not have, and it keeps a build transition from replaying a tail twice.
    pub(crate) fn checkpoint_seq(
        &self,
        index: &str,
        tantivy_index: &Index,
    ) -> Result<u64, StoreError> {
        let stamped = tantivy_checkpoint_seq(tantivy_index)?;
        let persisted = self.get_persisted_committed_seq(index)?;

        if let Some(seq) = stamped.into_iter().chain(persisted).max() {
            tracing::debug!(
                index = %index,
                stamped = ?stamped,
                persisted = ?persisted,
                checkpoint_seq = seq,
                "Resolved Tantivy checkpoint without scanning the index"
            );
            return Ok(seq);
        }

        // No `_seq` column, so there is nothing to scan and nothing to find. An index built
        // without the field is one built after commits started carrying a payload, so the only
        // way to reach here is an index that has never committed — which has nothing indexed,
        // and whose checkpoint is therefore 0.
        if tantivy_index.schema().get_field("_seq").is_err() {
            tracing::debug!(
                index = %index,
                "No checkpoint recorded and no _seq column; index has never been committed"
            );
            return Ok(0);
        }

        // Neither cheap source exists. Either this index was last committed by a build
        // predating both, or it has never been committed at all — a freshly created index
        // looks identical here, and the scan is what distinguishes them.
        let scan_start = Instant::now();
        let scanned = self.get_highest_indexed_seq(tantivy_index)?;

        if scanned == 0 {
            // Nothing indexed, so there is no checkpoint to remember and the scan was free.
            // This is the ordinary path for an index that was just created.
            tracing::debug!(index = %index, "Index has no indexed documents; checkpoint is 0");
            return Ok(0);
        }

        // Record what the scan found, so it is a one-time cost for this index rather than
        // something every open repeats: the stamped payload only appears on the *next*
        // commit, and an index that is read but never written again would otherwise pay the
        // scan forever.
        tracing::warn!(
            index = %index,
            checkpoint_seq = scanned,
            elapsed_ms = scan_start.elapsed().as_millis(),
            "No commit payload and no recovery metadata; scanned the _seq field to locate the \
             checkpoint and backfilled it. This index will not scan again."
        );

        if let Err(e) = self.persist_committed_seq(index, scanned) {
            tracing::warn!(
                index = %index,
                error = %e,
                "Could not backfill the recovery checkpoint; the next open will scan again"
            );
        }

        Ok(scanned)
    }

    /// Replay into Tantivy the writes redb has committed but Tantivy has not.
    ///
    /// redb is the ACID source of truth and the Tantivy index is derived from it, so the only
    /// state that can be stale after an unclean stop is Tantivy's, and only by the writes redb
    /// made durable after Tantivy's last commit. That difference is exactly the `wal_<index>`
    /// entries above [`Self::checkpoint_seq`], and it is all this touches — both engines have
    /// already finished their own recovery by the time it runs, and no part of the corpus is
    /// read to work out where to start.
    ///
    /// The tail is small by construction: [`Self::checkpoint_committed`] deletes every WAL
    /// entry a commit covers, so what remains is one commit interval's worth of writes at
    /// most, whatever the size of the index underneath.
    ///
    /// Idempotent. Every replayed put deletes its `id` term before adding the document, so
    /// replaying a range Tantivy already has changes nothing, which is what lets recovery
    /// resume from a checkpoint that is behind rather than needing one that is exact.
    ///
    /// Only what is read of the redb file goes through [`Self::on_index_file`]. A panic of
    /// Tantivy's, or in the building of a document, says nothing of that file, and marking it
    /// damaged would refuse the index's writes and send an operator to a backup.
    ///
    /// Returns `(replayed_count, max_wal_seq, checkpoint_seq)` so the caller can seed the
    /// sequence counter without repeating the lookups.
    pub(crate) fn recover_index(
        &self,
        index: &str,
        writer: &mut IndexWriter,
        tantivy_index: &Index,
    ) -> Result<(usize, u64, u64), StoreError> {
        let max_wal_seq = self.get_max_wal_id_for_index(index)?;

        if max_wal_seq == 0 {
            // Nothing is waiting. Read the checkpoint anyway, and fail the open if it cannot
            // be read: it is the durable high-water mark of the sequence counter, and
            // defaulting it to zero would hand out sequence numbers this index has already
            // used — which a later crash reads as a tail already covered and never replays.
            let checkpoint = self.checkpoint_seq(index, tantivy_index)?;
            tracing::debug!(
                index = %index,
                checkpoint_seq = checkpoint,
                "WAL tail is empty; index is in sync with redb"
            );
            return Ok((0, 0, checkpoint));
        }

        let last_committed_seq = self.checkpoint_seq(index, tantivy_index)?;

        // If all sequences are committed, nothing to recover
        if last_committed_seq >= max_wal_seq {
            tracing::info!(
                index = %index,
                checkpoint_seq = last_committed_seq,
                max_wal_seq = max_wal_seq,
                "WAL tail is already indexed; truncating it and skipping replay"
            );

            // Finish the truncation the commit that indexed these entries did not get to.
            // A crash between the Tantivy commit and `checkpoint_committed` leaves entries
            // behind that the checkpoint already covers, and without this they stay: the
            // partition in `recover_indices` reads a non-empty WAL as "needs recovery", so
            // the index would open a writer to discover there is nothing to do on *every*
            // subsequent boot, and would only stop once it happened to take another write.
            // The checkpoint proves these entries are in Tantivy, which is exactly the
            // precondition `checkpoint_committed` asks of its caller.
            if let Err(e) = self.checkpoint_committed(index, last_committed_seq) {
                tracing::warn!(
                    index = %index,
                    error = %e,
                    "Could not truncate the already-indexed WAL tail; recovery will look at it again next boot"
                );
            }

            return Ok((0, max_wal_seq, last_committed_seq));
        }

        // Start recovery from the first missing sequence
        let range_start = last_committed_seq + 1;

        tracing::info!(
            index = %index,
            range_start = range_start,
            max_wal_seq = max_wal_seq,
            pending = max_wal_seq - last_committed_seq,
            "Replaying the WAL tail redb committed after Tantivy's last commit"
        );

        // A read transaction on the index's file, opened with its writer.
        let db = self.writer_db(index)?;
        let dict_epoch = self.dict_epoch();
        let read_txn = self.on_index_file(index, || Ok(db.begin_read()?))?;
        let wal_table_name = format!("wal_{}", index);
        let wal_table_def = TableDefinition::<u64, &[u8]>::new(&wal_table_name);

        let tail = self.on_index_file(index, || match read_txn.open_table(wal_table_def) {
            Ok(table) => Ok(Some(table.range(range_start..=max_wal_seq)?)),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(None),
            Err(err) => Err(err.into()),
        })?;
        let Some(mut tail) = tail else {
            tracing::debug!(index = %index, "No WAL table found");
            return Ok((0, max_wal_seq, last_committed_seq));
        };

        // The document bodies, read from the same snapshot as the WAL so the two cannot
        // disagree about what was committed. No table means every document is deleted; one that
        // cannot be read means nothing, and fails the open rather than delete them all.
        let data_table_name = format!("data_{}", index);
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);
        let data_table =
            self.on_index_file(index, || match read_txn.open_table(data_table_def) {
                Ok(table) => Ok(Some(table)),
                Err(redb::TableError::TableDoesNotExist(_)) => Ok(None),
                Err(err) => Err(err.into()),
            })?;

        // Get schema for building documents
        let index_schema = self
            .get_schema_cached(index)?
            .unwrap_or_else(|| Arc::new(IndexSchema::default()));

        // The columns as this index built them, read the way every open reads them.
        let fields = Self::load_fields_from_existing_index(tantivy_index)?;

        // Replay commits are checkpoints, not throughput throttles: size them well above the
        // steady-state write threshold so a large WAL produces a handful of big segments
        // rather than one small segment per batch.
        let recovery_commit_threshold = self.recovery_commit_threshold();

        // Each id is applied once. A tail that touched the same document repeatedly — the
        // shape a bursty updater produces, and the one most likely to be long — collapses to
        // one Tantivy operation per distinct id, because every entry for that id resolves to
        // the same committed row. Applying at the first occurrence rather than the last is
        // what keeps the mid-replay checkpoints meaningful: everything below the stamped
        // sequence really has been applied.
        let mut replayed_count = 0;
        let mut replayed_since_commit = 0u64;
        let mut replayed_bytes_since_commit = 0u64;
        let mut replayed_deletes_since_commit = 0u64;
        let mut skipped_duplicates = 0usize;
        let mut applied_ids: HashSet<String> = HashSet::new();
        let mut doc_dict = RowDict::new(&read_txn, dict_epoch);

        while let Some((seq_id, id, entry_bytes)) = self.on_index_file(index, || {
            let Some((seq, entry)) = tail.next().transpose()? else {
                return Ok(None);
            };
            let entry = entry.value();
            Ok(Some((seq.value(), decode_wal_entry(entry)?, entry.len())))
        })? {
            replayed_bytes_since_commit += entry_bytes as u64;

            if !applied_ids.insert(id.clone()) {
                skipped_duplicates += 1;
                replayed_count += 1;
                replayed_since_commit += 1;
                continue;
            }

            // The committed state of this id decides the operation. A row means the document
            // stands as written; no row means it was deleted. Nothing else can be true — a put
            // always writes the row and a delete always removes it, in the same transaction
            // that appended the WAL entry being read here.
            let stored = self.on_index_file(index, || {
                let Some(table) = data_table.as_ref() else {
                    return Ok(None);
                };
                let Some(row) = table.get(id.as_str())? else {
                    return Ok(None);
                };
                let bytes = self.decode_row(index, row.value(), &mut doc_dict)?;
                Ok(Some(bytes.into_owned()))
            })?;

            match stored {
                Some(doc_bytes) => {
                    replayed_bytes_since_commit += doc_bytes.len() as u64;
                    let stored_doc: StoredDocOwned = serde_json::from_slice(&doc_bytes)
                        .map_err(|e| StoreError::Serialization(e.to_string()))?;

                    // Built as the write built it; a value its column cannot take is skipped
                    // rather than refused, because this body is durable already.
                    let tantivy_doc = fields.document(
                        &index_schema,
                        &id,
                        seq_id,
                        stored_doc.json_blob.as_ref(),
                        BadValue::SkipAndWarn,
                    )?;

                    let term = tantivy::Term::from_field_text(fields.id, &id);
                    writer.delete_term(term);
                    writer.add_document(tantivy_doc)?;
                }
                None => {
                    let term = tantivy::Term::from_field_text(fields.id, &id);
                    writer.delete_term(term);
                    replayed_deletes_since_commit += 1;
                }
            }

            replayed_count += 1;
            replayed_since_commit += 1;

            // Periodic commit during replay, on a much coarser threshold than steady-state
            // writes: each commit seals a segment and fsyncs, so replaying a large WAL at the
            // normal batch threshold would produce hundreds of tiny segments and the merge
            // storm that follows. Stamping the sequence into each one is what makes them
            // worth taking — a crash mid-recovery resumes from the last stamp instead of
            // replaying the tail from the start. Nothing is written to redb here; the WAL is
            // being iterated inside an open read transaction, and the stamp already records
            // the progress that a redb write would have.
            if replayed_since_commit >= recovery_commit_threshold {
                tracing::info!(
                    index = %index,
                    replayed = replayed_count,
                    replayed_since_commit = replayed_since_commit,
                    checkpoint_seq = seq_id,
                    "Recovery: threshold commit during WAL replay"
                );
                // Replay reads committed rows, which on an index reopened in a running process
                // can still be non-durable ones.
                self.durability_barrier(index)?;
                commit_writer_at(writer, seq_id)?;
                replayed_since_commit = 0;
                replayed_bytes_since_commit = 0;
                replayed_deletes_since_commit = 0;
            }

            // Log progress every 1000 documents
            if replayed_count % 1000 == 0 {
                tracing::info!(
                    index = %index,
                    replayed = replayed_count,
                    range_start = range_start,
                    max_wal_seq = max_wal_seq,
                    "Recovery progress"
                );
            }
        }

        // Documents replayed since the last commit are in the writer's buffer but not yet
        // durable. Seed the operations counter with them so the normal commit path (threshold
        // or supervisor idle timeout) flushes them; otherwise the no-op guard in commit_index
        // would leave them buffered until unrelated traffic arrives for this index.
        if replayed_since_commit > 0 {
            self.add_operations(
                index,
                replayed_since_commit,
                replayed_bytes_since_commit,
                replayed_deletes_since_commit,
            );
        }

        tracing::info!(
            index = %index,
            replayed_count = replayed_count,
            distinct_documents = applied_ids.len(),
            skipped_duplicates = skipped_duplicates,
            uncommitted = replayed_since_commit,
            "WAL recovery completed - replayed missing operations"
        );

        Ok((replayed_count, max_wal_seq, last_committed_seq))
    }

    /// Build Tantivy schema and field map from index schema definition using native Tantivy types.
    pub(crate) fn create_schema_from_definition(
        index_schema: &IndexSchema,
    ) -> (Schema, SchemaFields) {
        use tantivy::schema::{TextFieldIndexing, TextOptions};

        let mut schema_builder = Schema::builder();

        // ID field is always present - untokenized string for exact matching, stored so the
        // document answers standalone, and a fast column so a hit's id is a term-ordinal
        // read rather than a stored-document decompression per hit. STORED stays because
        // indexes built before the column existed have no `id` fast field and still answer
        // it from the stored document — the reader falls back per index, not per hit.
        let id_field = schema_builder.add_text_field("id", STRING | STORED | FAST);

        // No `_seq` field. It cost 8 stored bytes plus a fast column per document, and its
        // only reader was the checkpoint scan that `order_by_u64_field` needs — which the
        // commit payload replaced. Indices that already have the column keep it and keep
        // being written to; nothing new grows one.

        let mut indexed_fields = HashMap::new();

        for (name, field_def) in &index_schema.fields {
            // Skip reserved fields (id, _seq), non-indexed fields, and shadow fields
            if name == "id" || name == "_seq" || !field_def.indexed || field_def.is_shadow {
                continue;
            }

            let field = match field_def.field_type {
                TantivyFieldType::Text => {
                    let mut options = TextOptions::default().set_indexing_options(
                        TextFieldIndexing::default()
                            .set_tokenizer(field_def.tokenizer.as_deref().unwrap_or("default"))
                            .set_index_option(crate::schema::index_record_option(
                                field_def.index_record_option.as_deref(),
                            )),
                    );
                    if field_def.stored {
                        options = options.set_stored();
                    }
                    // `fast` on a text field builds the string fast column that a sort needs.
                    // `None` rather than a tokenizer name on purpose: the column then holds the
                    // whole untokenized value, which is what an alphabetical sort orders on. A
                    // tokenized fast column would sort by whichever token came first.
                    //
                    // Without this the field has no column, and `search_documents` has to pick
                    // sort candidates by relevance and reorder them afterwards — an ordering that
                    // is only approximately right and cannot be paged through. See the sort
                    // branch there.
                    if field_def.is_fast() {
                        options = options.set_fast(None);
                    }
                    schema_builder.add_text_field(name, options)
                }
                TantivyFieldType::String => {
                    if field_def.is_fast() {
                        schema_builder.add_text_field(name, STRING | FAST)
                    } else {
                        schema_builder.add_text_field(name, STRING)
                    }
                }
                TantivyFieldType::I64 => {
                    if field_def.is_fast() {
                        schema_builder.add_i64_field(name, INDEXED | FAST)
                    } else {
                        schema_builder.add_i64_field(name, INDEXED)
                    }
                }
                TantivyFieldType::U64 => {
                    if field_def.is_fast() {
                        schema_builder.add_u64_field(name, INDEXED | FAST)
                    } else {
                        schema_builder.add_u64_field(name, INDEXED)
                    }
                }
                TantivyFieldType::F64 => {
                    if field_def.is_fast() {
                        schema_builder.add_f64_field(name, INDEXED | FAST)
                    } else {
                        schema_builder.add_f64_field(name, INDEXED)
                    }
                }
                TantivyFieldType::Date => {
                    if field_def.is_fast() {
                        schema_builder.add_date_field(name, INDEXED | FAST)
                    } else {
                        schema_builder.add_date_field(name, INDEXED)
                    }
                }
                TantivyFieldType::Boolean => schema_builder.add_bool_field(name, INDEXED),
                TantivyFieldType::Bytes => schema_builder.add_bytes_field(name, INDEXED),
                // Not fast by default: a column is an opt-in a sort needs; ranges run without one.
                TantivyFieldType::Ip => {
                    if field_def.is_fast() {
                        schema_builder.add_ip_addr_field(name, INDEXED | FAST)
                    } else {
                        schema_builder.add_ip_addr_field(name, INDEXED)
                    }
                }
                // Text-only json is the words of the value at the root. With paths, the same plus
                // every leaf under its path; `fast` then builds a column per path, which is what
                // a range at a path runs on, its strings whole (`raw`) as a text column's are.
                TantivyFieldType::Json => {
                    let mut options = tantivy::schema::JsonObjectOptions::from(TEXT);
                    if field_def.indexes_paths() {
                        if field_def.is_fast() {
                            options = options.set_fast(Some("raw"));
                        }
                        if field_def.expands_dots() {
                            options = options.set_expand_dots_enabled();
                        }
                    }
                    schema_builder.add_json_field(name, options)
                }
                TantivyFieldType::Facet => schema_builder.add_facet_field(name, INDEXED),
            };

            indexed_fields.insert(name.clone(), field);
        }

        let schema = schema_builder.build();
        let built_types = SchemaFields::built_types_of(&schema, &indexed_fields);
        let fields = SchemaFields {
            id: id_field,
            seq: None,
            indexed_fields,
            built_types,
        };

        (schema, fields)
    }

    /// Derive Tantivy field mapping from an existing index schema on disk.
    pub(crate) fn load_fields_from_existing_index(
        tantivy_index: &Index,
    ) -> Result<SchemaFields, StoreError> {
        let schema = tantivy_index.schema();

        let id = schema
            .get_field("id")
            .map_err(|_| StoreError::FieldNotFound("id".to_string()))?;

        // Absent on any index built without it; that is not an error, it is the new normal.
        // This runs on every open of an existing index, so treating it as required here is
        // what would make an index built either way unopenable by the other.
        let seq = schema.get_field("_seq").ok();

        let mut indexed_fields = HashMap::new();
        for (field, field_entry) in schema.fields() {
            let name = field_entry.name();
            if name == "id" || name == "_seq" {
                continue;
            }
            indexed_fields.insert(name.to_string(), field);
        }

        let built_types = SchemaFields::built_types_of(&schema, &indexed_fields);
        Ok(SchemaFields {
            id,
            seq,
            indexed_fields,
            built_types,
        })
    }

    /// Derive IndexSchema from a Tantivy index's schema.
    /// This reads back the actual persisted schema from Tantivy and converts it
    /// to our IndexSchema format, ensuring we're in sync with what Tantivy has.
    /// NOTE: Excludes the mandatory 'id' field since it's implicit in Tantivy
    pub(crate) fn derive_index_schema_from_tantivy(tantivy_index: &Index) -> IndexSchema {
        use tantivy::schema::FieldType;

        let schema = tantivy_index.schema();
        let mut fields = HashMap::new();

        for (_field, field_entry) in schema.fields() {
            let name = field_entry.name();
            if name == "id" {
                continue; // Skip the mandatory id field - it's implicit in Tantivy
            }
            if name == "_seq" {
                // Present only on an index built before the field was retired. Carrying it
                // into a derived schema would put it back into a document nobody declared it
                // in, and every listing filters it out again downstream anyway.
                continue;
            }

            let field_type = match field_entry.field_type() {
                // A `string` field builds Tantivy's STRING: the raw tokenizer with basic
                // postings, so that is what reads back as one. A `text` field declared with the
                // same two builds the same column and reads back the same way, which is faithful:
                // the two match alike. Reading it off `stored && !indexed` never matched what the
                // builder makes — an indexed, unstored column — so every string read back as text.
                // An unindexed column says nothing either way, and keeps the old reading.
                FieldType::Str(options) => match options.get_indexing_options() {
                    Some(indexing)
                        if indexing.tokenizer() == "raw"
                            && indexing.index_option()
                                == tantivy::schema::IndexRecordOption::Basic =>
                    {
                        TantivyFieldType::String
                    }
                    Some(_) => TantivyFieldType::Text,
                    None if field_entry.is_stored() => TantivyFieldType::String,
                    None => TantivyFieldType::Text,
                },
                FieldType::U64(_) => TantivyFieldType::U64,
                FieldType::I64(_) => TantivyFieldType::I64,
                FieldType::F64(_) => TantivyFieldType::F64,
                FieldType::Bool(_) => TantivyFieldType::Boolean,
                FieldType::Date(_) => TantivyFieldType::Date,
                FieldType::Bytes(_) => TantivyFieldType::Bytes,
                FieldType::JsonObject(_) => TantivyFieldType::Json,
                FieldType::IpAddr(_) => TantivyFieldType::Ip,
                FieldType::Facet(_) => TantivyFieldType::Facet,
            };

            // Determine field options from Tantivy's field entry
            let indexed = field_entry.is_indexed();
            let stored = field_entry.is_stored();
            let fast = field_entry.is_fast();

            // Capture additional options for Text fields
            let (tokenizer, index_record_option) = if let FieldType::Str(text_options) =
                field_entry.field_type()
            {
                // Extract the actual tokenizer and index options from Tantivy
                let tokenizer_name = match text_options.get_indexing_options() {
                    Some(opts) => {
                        let token_name = opts.tokenizer().to_string();
                        tracing::trace!(field_name = %name, tokenizer = %token_name, "Extracted tokenizer from Tantivy");
                        Some(token_name)
                    }
                    None => {
                        tracing::trace!(field_name = %name, "No indexing options found, using default tokenizer");
                        Some("default".to_string())
                    }
                };

                let index_option = match text_options.get_indexing_options() {
                    Some(opts) => {
                        let opt_str = match opts.index_option() {
                            tantivy::schema::IndexRecordOption::Basic => "Basic".to_string(),
                            tantivy::schema::IndexRecordOption::WithFreqs => {
                                "WithFreqs".to_string()
                            }
                            tantivy::schema::IndexRecordOption::WithFreqsAndPositions => {
                                "WithFreqsAndPositions".to_string()
                            }
                        };
                        tracing::trace!(field_name = %name, index_option = %opt_str, "Extracted index option from Tantivy");
                        Some(opt_str)
                    }
                    None => {
                        tracing::trace!(field_name = %name, "No indexing options found, using default index option");
                        Some("WithFreqsAndPositions".to_string())
                    }
                };
                (tokenizer_name, index_option)
            } else {
                tracing::trace!(field_name = %name, field_type = ?field_entry.field_type(), "Non-text field, no tokenizer options");
                (None, None)
            };

            fields.insert(
                name.to_string(),
                FieldDef {
                    name: name.to_string(),
                    field_type,
                    indexed,
                    stored,
                    // Derived from the built index, so this is what the index actually has
                    // rather than what a schema asked for: concrete, never unresolved.
                    fast: Some(fast),
                    is_shadow: false, // Fields derived from Tantivy schema are not shadow fields
                    // Tantivy stores no description; one lives only in the schema record.
                    description: None,
                    tokenizer,
                    index_record_option,
                    learned: false,
                    ghost: None,
                    // Not readable from the built index: a json field without a fast column is
                    // built alike with paths or without. The stored schema says which, and wins
                    // where both are merged.
                    paths: None,
                    expand_dots: None,
                },
            );
        }

        let text_count = fields
            .values()
            .filter(|f| matches!(f.field_type, TantivyFieldType::Text))
            .count();
        let fast_count = fields.values().filter(|f| f.is_fast()).count();
        tracing::debug!(
            total_fields = fields.len(),
            text_fields = text_count,
            fast_fields = fast_count,
            "Derived index schema from Tantivy"
        );

        IndexSchema {
            fields,
            // Derived from an index on disk, so it describes a live one.
            state: SchemaState::Active,
            version: 1,
            description: None,
            // Tantivy stores fields, not ownership, so there is nothing to recover here. Safe
            // because this value is only ever used for its `fields`: `get_schema_cached` merges
            // them onto the *stored* schema, which is where `tenant` — and `description` — come
            // from. A caller that used this whole value as a schema would silently unstamp the
            // index.
            tenant: None,
            // Query-time only, and never in tantivy; recovered from the stored schema the same
            // way `tenant` is.
            default_fields: None,
            // Nothing in tantivy says how ids were made; the stored schema does.
            id_fields: Vec::new(),
            routing_field_name: "id".to_string(),
        }
    }

    /// The directory of `index` in this shard: its redb file and its Tantivy segments, side by
    /// side, directly in the shard's directory (ROADMAP F13), or in `_system/` for a system index
    /// ([`crate::is_system_index`]).
    ///
    /// Every path derived from an index name goes through here rather than joining
    /// directly, so that a name the index-name rule refuses — one with `..` or a path
    /// separator, or one starting with the `_` of the shard's own files — can never become a
    /// path. That includes names read back from the registry or the filesystem: one
    /// construction site is what keeps the guarantee checkable.
    ///
    /// On a disk that ignores case, a name that differs only in case from an index this shard
    /// holds is refused too: its directory is that index's, whose documents it would read, write
    /// over and delete.
    pub fn index_dir(&self, index: &str) -> Result<PathBuf, StoreError> {
        let dir = resolve_index_dir(&self.config.shard_path, index)?;
        if self.ignores_case
            && let Some(held) = self.registry.case_twin(index)?
        {
            return Err(StoreError::InvalidIndexName(format!(
                "'{index}' differs only in case from the index '{held}', and this node's disk \
                 keeps both in one directory"
            )));
        }
        Ok(dir)
    }

    /// Whether the index directory `index_path` holds a built Tantivy index: not while a clear of
    /// it is unfinished, whose segments are of documents already deleted.
    pub(crate) fn is_built(index_path: &Path) -> bool {
        index_path.join("meta.json").exists() && !index_path.join(CLEAR_MARKER).exists()
    }

    /// Opens `index`'s Tantivy index and writer, creating them from the stored schema if this
    /// shard has none yet — what a schema write does on every shard, so the index exists before
    /// its first document.
    pub fn open_index(&self, index: &str) -> Result<(), StoreError> {
        self.get_or_create_index(index).map(drop)
    }

    /// The writer and field handles of `index`, opened or created as [`Self::open_index`] does.
    ///
    /// Public for the crate's integration tests, one of which holds the writer; the node calls
    /// [`Self::open_index`].
    pub fn get_or_create_index(
        &self,
        index: &str,
    ) -> Result<(WriterArc, SchemaFields), StoreError> {
        // Any return from here marks this index as used, so the LRU ordering reflects every
        // reference and not only the ones that had to open something.
        self.touch_open_index(index);

        // Fast path: Check writers cache first
        if let Some(cached) = self.indexes.writer_and_fields(index) {
            return Ok(cached);
        }

        // Slow path: serialize initialization per index. `get_or_create_index` is reachable
        // concurrently from the shard writer thread, the read pool (stats) and the startup
        // warmup threads. Without this guard two of them can both miss the fast path and
        // both call `writer_with_options`, where tantivy's non-blocking `.tantivy-writer.lock`
        // makes the loser fail with `LockError::LockBusy`.
        let _init_guard = self.lock_init(index);
        self.get_or_create_index_locked(index)
    }

    /// Take this index's init lock: the mutex that serializes opening it, and — held into the
    /// write that follows the open — its close as well. It outlives an eviction or a drop of the
    /// index while anyone holds or waits on it (see `drop_index_caches`): the lock is not a
    /// cache, and replacing it would unserialize what it serializes.
    fn lock_init<'a>(&'a self, index: &'a str) -> IndexLockGuard<'a> {
        self.indexes.lock(index, IndexLock::Init)
    }

    /// `get_or_create_index` with the index's init lock already held.
    ///
    /// The write paths call this rather than the public wrapper, because they keep the lock
    /// until they hold the writer lock — `close_index` takes the same lock, so the index
    /// cannot be closed out from between being opened and its writer being taken.
    fn get_or_create_index_locked(
        &self,
        index: &str,
    ) -> Result<(WriterArc, SchemaFields), StoreError> {
        // Re-check under the init lock: another thread may have finished initialization
        // while we were waiting for it.
        if let Some(cached) = self.indexes.writer_and_fields(index) {
            return Ok(cached);
        }

        // A writer is cached but its field handles are not. Persisting a schema evicts the
        // field cache without touching the writer — `store_schema_and_cache` and
        // `invalidate_schema_cache` both do — so a live index can arrive here with half of the
        // pair the fast path needs. Rebuilding the handles from the writer's own index is the
        // only correct response: the slow path below would open a *second* `IndexWriter`
        // against the lockfile this one still holds and fail with `LockBusy`, which is what
        // made every schema write against an open index a 500.
        //
        // Deriving them from the cached writer is also what keeps the two in step by
        // construction — the handles resolve against exactly the index the writer is writing
        // to, rather than against a schema read from somewhere else.
        if let Some(writer_arc) = self.indexes.writer(index) {
            let fields = {
                let guard = writer_arc.lock().unwrap_or_else(|poisoned| {
                    tracing::error!(index = %index, "Writer mutex was poisoned, recovering");
                    poisoned.into_inner()
                });
                Self::load_fields_from_existing_index(guard.index())?
            };

            self.indexes.set_fields(index, fields.clone());
            tracing::debug!(
                index = %index,
                "Rebuilt field handles for a live index from its cached writer"
            );
            return Ok((writer_arc, fields));
        }

        self.refuse_if_damaged(index)?;

        // Create index directory and Tantivy index if it doesn't exist.
        // `index_dir` rejects any name the index-name rule does, so a traversal attempt cannot
        // reach the `create_dir_all` below.
        let index_path = self.index_dir(index)?;
        let init_start = Instant::now();

        self.finish_clear(index, &index_path)?;

        // The index's file first, created and registered if this is a new index: the replay
        // below reads its WAL tail, and every write the writer takes goes to it. Opening it
        // admits the index to the open set.
        self.open_index_db(index, true, true)?;

        // Determine schema for this index
        let index_schema = self
            .get_schema_cached(index)?
            .unwrap_or_else(|| Arc::new(IndexSchema::default()));

        let (schema, _) = Self::create_schema_from_definition(&index_schema);

        // Create or open tantivy index, and get the correct field handles
        let open_start = Instant::now();
        let (tantivy_index, fields, sync_schema) = if index_path.join("meta.json").exists() {
            // Opening existing index: must use Field handles from the opened index's schema
            let opened_index = open_tantivy_index(&index_path)?;
            let fields = Self::load_fields_from_existing_index(&opened_index)?;
            (opened_index, fields, false)
        } else {
            // Creating new index: use the schema and fields we just built
            fs::create_dir_all(&index_path)?;
            let new_index = create_tantivy_index(&index_path, schema)?;

            // After creating the index, read back the actual Tantivy schema and sync it.
            // This ensures our cached schema matches exactly what Tantivy persisted.
            let fields = Self::load_fields_from_existing_index(&new_index)?;
            (new_index, fields, true)
        };

        // IMPORTANT: Only sync schema when we actually created a new index
        // This ensures we don't overwrite persisted schema when index was deleted
        if sync_schema {
            // Only `id` is added, to the schema as it stands now: under the schema lock and read
            // again, so a schema stored while this index was being built — a cluster change
            // applied on another thread — is not overwritten by the snapshot taken above.
            let _schema_guard = self.lock_schema(index);
            let current = self
                .get_schema_cached(index)?
                .unwrap_or_else(|| Arc::clone(&index_schema));
            if !current.fields.contains_key("id") {
                let mut synced = (*current).clone();
                synced.fields.insert(
                    "id".to_string(),
                    FieldDef {
                        name: "id".to_string(),
                        field_type: TantivyFieldType::Text,
                        indexed: true,
                        stored: true,
                        fast: Some(true),
                        is_shadow: false, // The canonical 'id' field is not a shadow field
                        description: None,
                        tokenizer: Some("raw".to_string()),
                        index_record_option: Some("Basic".to_string()),
                        learned: false,
                        ghost: None,
                        paths: None,
                        expand_dots: None,
                    },
                );
                self.store_schema(index, &synced)?;
                self.indexes.set_schema(index, Arc::new(synced));
            }

            // CRITICAL: Clear reader cache to ensure search sees latest commits
            // This prevents searches from using stale readers that don't see newly written documents
            drop(self.indexes.take_reader(index));

            tracing::debug!(index = %index, "Schema synced: Tantivy schema merged with stored metadata, cached and persisted");
        }

        let open_elapsed = open_start.elapsed();

        // Create writer with dynamic memory budget based on index size and field count
        let writer_start = Instant::now();
        let field_count = Some(fields.indexed_fields.len());
        let optimal_budget = self
            .config
            .get_optimal_memory_budget(&index_path, field_count);

        let num_worker_threads = self.config.indexer_num_threads.max(1);
        let num_merge_threads = self.config.merge_num_threads.max(1);
        let memory_per_thread = optimal_budget / num_worker_threads;

        let writer_options = tantivy::indexer::IndexWriterOptions::builder()
            .num_worker_threads(num_worker_threads)
            .memory_budget_per_thread(memory_per_thread)
            .num_merge_threads(num_merge_threads)
            .build();
        let mut writer = open_writer_past_a_close(&tantivy_index, writer_options)?;
        // At `0` the writer keeps Tantivy's default policy, so a node that does not set it merges
        // exactly as before.
        if self.config.reclaim_deleted_ratio > 0.0 {
            writer.set_merge_policy(Box::new(crate::merge::ReclaimDeletesMergePolicy::new(
                index,
                self.config.reclaim_deleted_ratio,
            )));
        }

        tracing::info!(
            index = %index,
            worker_threads = num_worker_threads,
            merge_threads = num_merge_threads,
            budget_mb = optimal_budget / (1024 * 1024),
            "IndexWriter created with explicit thread configuration"
        );

        let writer_elapsed = writer_start.elapsed();

        // Bring Tantivy up to what redb has already made durable. Normally this reads two
        // numbers and stops. No reader is opened for it: the checkpoint comes from the commit
        // payload in `meta.json`, so nothing here has to touch a searcher, and on a large
        // index building one is real work that the query path would only have to redo.
        let recovery_start = Instant::now();
        let (replayed_count, max_wal_seq, last_committed_seq) =
            self.recover_index(index, &mut writer, &tantivy_index)?;

        if replayed_count > 0 {
            tracing::info!(
                index = %index,
                count = replayed_count,
                "Recovered {} operations from WAL for index {}",
                replayed_count,
                index
            );

            // CRITICAL FIX: Do NOT commit immediately after recovery.
            // The blocking commit() call can take a very long time (segment merging, fsync, etc.)
            // which blocks the writer thread and causes HTTP requests to timeout.
            // Instead, rely on the normal commit flow:
            //   1. Operations are already in Tantivy's in-memory buffer
            //   2. The next normal commit (via maybe_commit_writer) will persist them
            //   3. If the process crashes before that commit, WAL recovery will replay again
            // This is safe because:
            //   - WAL entries are still present until after the next commit
            //   - The sequence counter is set to max(max_wal_seq, last_committed_seq)
            //   - Recovery is idempotent - replaying again is safe
            tracing::info!(
                index = %index,
                "Recovery complete - {} operations in Tantivy buffer, will persist on next commit",
                replayed_count
            );

            // Replay may have made threshold commits, and a query arriving during recovery
            // can already have cached a reader for this directory — the shard answers
            // searches throughout startup. Readers reload only when told to, and the next
            // `commit_index` may be far off on an index that stops taking writes here, so
            // tell them now rather than serving the pre-recovery segment set until then.
            if let Err(e) = self.smart_refresh_reader(index) {
                tracing::warn!(
                    index = %index,
                    error = %e,
                    "Could not refresh reader after recovery; it will refresh on the next commit"
                );
            }
        }

        let recovery_elapsed = recovery_start.elapsed();
        let total_elapsed = init_start.elapsed();

        tracing::info!(
            index = %index,
            open_ms = open_elapsed.as_millis(),
            writer_ms = writer_elapsed.as_millis(),
            recovery_ms = recovery_elapsed.as_millis(),
            total_ms = total_elapsed.as_millis(),
            replayed = replayed_count,
            budget_mb = optimal_budget / (1024 * 1024),
            "Index initialization complete"
        );

        let writer_arc = Arc::new(Mutex::new(writer));

        // Opening the file admitted the index, and the init lock held here keeps any close off
        // it; this stamps it as just used.
        self.admit_open_index(index, true);

        // Store in cache
        self.indexes
            .install_writer(index, Arc::clone(&writer_arc), fields.clone());

        // Seed the sequence counter from what `recover_index` already read.
        //
        // Both terms matter. The WAL tail is empty on every clean restart, because the last
        // commit truncated it, so `max_wal_seq` alone would restart numbering from zero and
        // hand out sequences this index has already used — and the next crash would then find
        // a checkpoint far *above* the reissued tail and skip replaying it, dropping those
        // documents from the search index while redb still held them. The checkpoint is the
        // durable high-water mark that keeps numbering monotonic across restarts.
        self.indexes.seed_seq(index, || {
            let max_seq = max_wal_seq.max(last_committed_seq);
            // Guard against u64::MAX which indicates corruption or uninitialized state.
            // u64::MAX is not a valid sequence number (would overflow on first write).
            let max_seq = if max_seq == u64::MAX {
                tracing::warn!(
                    index = %index,
                    max_wal_seq = max_wal_seq,
                    last_committed_seq = last_committed_seq,
                    "Sequence counter detected u64::MAX (corrupted state), resetting to 0"
                );
                0
            } else {
                max_seq
            };
            tracing::debug!(
                index = %index,
                max_wal_seq = max_wal_seq,
                last_committed_seq = last_committed_seq,
                initialized_seq = max_seq,
                "Initialized sequence counter"
            );
            max_seq
        });

        Ok((writer_arc, fields))
    }

    /// Whether `index`'s commit is due with `operations_since_commit` pending: at the count
    /// threshold, or — with a commit interval set — once the oldest of them has waited an
    /// interval; and at the backstop either way.
    pub(crate) fn should_commit_writer(&self, index: &str, operations_since_commit: u64) -> bool {
        if self.config.commit_interval_ms > 0 {
            return self.interval_commit_due(index, operations_since_commit);
        }
        operations_since_commit >= self.commit_base_ops()
            || self.at_commit_backstop(index, operations_since_commit)
    }

    /// The most operations an index may hold uncommitted however the commit is otherwise
    /// decided: [`COMMIT_BACKSTOP_MULTIPLE`] times the count threshold. The interval policy's
    /// own ceiling, and the one a writer whose batches all defer the commit decision is still
    /// held to — see `StorageCommand::BatchWrite::defer_commit` in the server.
    pub fn commit_backstop_ops(&self) -> u64 {
        self.commit_base_ops()
            .saturating_mul(COMMIT_BACKSTOP_MULTIPLE)
    }

    /// The most bytes an index may hold uncommitted on this shard however the commit is
    /// otherwise decided: [`COMMIT_BACKSTOP_ARENAS`] writer arenas.
    ///
    /// Per index and per shard, like the arena it is counted in: an index spread over several
    /// shards holds up to this much on each, and each shard replays its own in parallel.
    pub fn commit_backstop_bytes(&self) -> u64 {
        (self.config.indexer_memory_min_mb.max(1) as u64)
            .saturating_mul(1024 * 1024)
            .saturating_mul(COMMIT_BACKSTOP_ARENAS)
    }

    /// Whether `index` has reached either backstop: the operations or the bytes since its last
    /// commit.
    fn at_commit_backstop(&self, index: &str, pending_ops: u64) -> bool {
        pending_ops >= self.commit_backstop_ops()
            || self.get_uncommitted_bytes(index) >= self.commit_backstop_bytes()
    }

    /// The operation count a commit is decided on when no interval is set, and the unit the
    /// operation backstop is counted in: `default_batch_size`.
    ///
    /// This used to scale with a size class of the index, read by walking its directory — a
    /// `stat` per file on the writer thread, every thirty seconds per index — to choose a
    /// number whose only use, on a node, was the backstop. The bytes now bound what the size
    /// class was standing in for.
    fn commit_base_ops(&self) -> u64 {
        (self.config.default_batch_size as u64).max(1)
    }

    /// The commit policy when `commit_interval_ms` is set: commit once the oldest uncommitted
    /// operation has waited an interval, or once the count runs [`COMMIT_BACKSTOP_MULTIPLE`]
    /// past `base_ops`.
    ///
    /// Measured from the oldest pending operation rather than from the last commit, so an index
    /// that has been idle for an hour does not commit on its first write and on every write
    /// after it: a quiet index takes a write, waits an interval for company, and commits once.
    /// Called on the writer thread after each drain, which is when a write can have arrived;
    /// an index whose writes stop inside an interval is committed by the node's idle commit.
    fn interval_commit_due(&self, index: &str, pending_ops: u64) -> bool {
        if pending_ops == 0 {
            return false;
        }
        if self.at_commit_backstop(index, pending_ops) {
            return true;
        }

        let now = self.commit_clock_now();
        let since = self.start_pending_clock(index, now);
        now.saturating_sub(since) >= self.config.commit_interval_ms
    }

    /// The commit clock's reading now: never zero, so a mark set in the first millisecond is
    /// not read as "nothing pending".
    pub(crate) fn commit_clock_now(&self) -> u64 {
        (self.commit_clock_epoch.elapsed().as_millis() as u64).max(1)
    }

    /// When `index`'s oldest uncommitted operation arrived, on the commit clock — `now` if it
    /// is the first since the last commit, which starts the clock there.
    ///
    /// Started lazily, by whoever first decides on a commit after the operation, so it must be
    /// started on every drain that writes: a drain that skipped it left the next one to start
    /// the clock from its own operation, and the interval measured from that instead.
    fn start_pending_clock(&self, index: &str, now: u64) -> u64 {
        self.indexes.start_pending_clock(index, now)
    }

    /// Number of replayed WAL entries between commits during recovery.
    ///
    /// Recovery has different economics from steady-state writes. There is no client waiting
    /// on durability, so the only reasons to commit mid-replay are bounding the writer's
    /// in-memory buffer and checkpointing progress. Each commit costs an fsync and seals a
    /// segment, so committing at the steady-state threshold turns a large WAL into hundreds
    /// of tiny segments and a long merge tail. Scaled off the configured batch size, with a
    /// floor that keeps a small `default_batch_size` from checkpointing constantly.
    pub(crate) fn recovery_commit_threshold(&self) -> u64 {
        const RECOVERY_THRESHOLD_MULTIPLIER: u64 = 10;
        const MIN_RECOVERY_COMMIT_OPS: u64 = 25_000;

        let steady_state = self.config.default_batch_size.max(1) as u64;
        steady_state
            .saturating_mul(RECOVERY_THRESHOLD_MULTIPLIER)
            .max(MIN_RECOVERY_COMMIT_OPS)
    }

    /// Get operation count for an index since last commit
    pub fn get_operations_count(&self, index: &str) -> u64 {
        self.indexes.operations(index)
    }

    /// Bytes written to `index` since its last commit.
    pub fn get_uncommitted_bytes(&self, index: &str) -> u64 {
        self.indexes.uncommitted_bytes(index)
    }

    /// Deletes applied to `index` since its last commit.
    ///
    /// What a delete by query asks before it trusts the searcher: a document deleted since the
    /// commit is still in the last searcher and no longer in the store. A put since the commit
    /// leaves every document the searcher holds in the store, so puts alone — an index under
    /// continuous ingestion — are no reason to look each match up.
    pub fn get_uncommitted_deletes(&self, index: &str) -> u64 {
        self.indexes.uncommitted_deletes(index)
    }

    /// Count `operations`, of `bytes` in all and `deletes` of them deletes, toward the
    /// index's next commit.
    pub(crate) fn add_operations(&self, index: &str, operations: u64, bytes: u64, deletes: u64) {
        self.indexes
            .add_operations(index, operations, bytes, deletes);
    }

    /// Reset operation counter after commit
    pub fn reset_operations_counter(&self, index: &str) {
        self.indexes.reset_operations(index);
    }

    /// Force a commit for a specific index.
    /// Skips the commit if there are no pending operations (no-op guard).
    /// After commit, checkpoints the durable sequence and truncates the WAL entries
    /// that are now safely persisted in Tantivy.
    pub fn commit_index(&self, index: &str) -> Result<(), StoreError> {
        // No-op guard: skip commit if no operations pending since last commit.
        let ops_pending = self.get_operations_count(index);
        if ops_pending == 0 {
            tracing::debug!(index = %index, "commit_index: skipping, no pending operations");
            return Ok(());
        }

        // Cloned out, and the map's shard guard released, before blocking on the writer. The
        // guard used to live to the end of the commit, so opening or closing any index on that
        // shard of the map waited out a Tantivy commit; and a thread holding a map guard while
        // it waits on a mutex is the shape OB14 deadlocked on.
        let cached = self.indexes.writer(index);
        let writer_arc = match cached {
            Some(writer_arc) => writer_arc,
            None => {
                // Pending operations with no writer: the buffered documents were dropped
                // together with the writer (a dead writer retired, a forced removal). They are
                // not in Tantivy, but they are durable in redb with their WAL entries, and the
                // checkpoint has not moved past them — so opening the index replays them into a
                // fresh writer, which this commit then publishes.
                //
                // Reporting the missing writer and waiting for the next write to reopen it, as
                // this used to, left an acknowledged document unsearchable for as long as the
                // index went unwritten, with the supervisor logging the same error every tick.
                tracing::warn!(
                    index = %index,
                    ops_pending = ops_pending,
                    "commit_index: no writer for pending operations; reopening the index, \
                     which replays them"
                );
                let (writer_arc, _) = self.get_or_create_index(index)?;
                self.invalidate_size_cache(index);
                writer_arc
            }
        };

        let committed_seq = {
            let mut writer = lock_writer(&writer_arc, index);
            match self.commit_locked_writer(index, &mut writer) {
                Ok(seq) => seq,
                Err(e) => {
                    // A failed commit leaves a writer Tantivy does not promise is usable, and
                    // one whose indexing thread died fails every commit from here on. The
                    // checkpoint has not moved, so reopening replays what it held, and the
                    // next commit publishes it.
                    drop(writer);
                    if let Err(reopen) = self.reopen_after_dead_writer(index, writer_arc, &e) {
                        tracing::warn!(
                            index = %index,
                            error = %reopen,
                            "Reopen after a failed commit failed; the next commit retries it"
                        );
                    }
                    return Err(e);
                }
            }
        };

        // All post-commit operations happen WITHOUT holding the writer lock
        tracing::debug!(index = %index, ops_committed = ops_pending, "commit_index: committed");

        // CRITICAL: Smart refresh reader cache after commit to ensure search sees latest data
        self.smart_refresh_reader(index)?;

        self.checkpoint_after_commit(index, committed_seq)?;

        // What the commit wrote may have made the file large enough for a larger cache.
        self.grow_index_cache(index);
        Ok(())
    }

    /// Commit a writer its caller has locked, stamping the sequence it covers into the commit.
    ///
    /// The sequence is read under the lock, and that is what makes it exact: a write holds its
    /// writer from before it reserves a sequence until its document is added (see
    /// `lock_live_writer`), so with the lock in hand every reserved sequence is in the writer
    /// and nothing is half-applied. Read before the lock, as it used to be, it could include a
    /// write another thread had reserved and not yet added — stamping as durable a document
    /// this commit did not contain, and letting the checkpoint truncate its WAL entry.
    pub(crate) fn commit_locked_writer(
        &self,
        index: &str,
        writer: &mut IndexWriter,
    ) -> Result<Option<u64>, StoreError> {
        let committed_seq = self.indexes.seq(index);
        // Every write in this writer committed its rows to redb before its document was added,
        // so with the lock held, making redb durable now covers everything this commit publishes.
        self.durability_barrier(index)?;
        // Stamp the sequence into the commit itself, so the checkpoint lands atomically with
        // the segments rather than in a second write that a crash can separate them from.
        match committed_seq {
            Some(seq) => commit_writer_at(writer, seq)?,
            None => {
                writer.commit()?;
            }
        }
        Ok(committed_seq)
    }

    /// Record a commit's sequence as durable and drop the WAL entries it covers, then zero
    /// the index's pending count.
    ///
    /// AFTER the Tantivy commit succeeds, and both in one redb transaction so a crash can never
    /// leave the checkpoint ahead of the WAL. The count is reset only once the checkpoint is
    /// durable; otherwise a later failure would make the next commit see zero pending
    /// operations and skip the WAL truncation, leaving the replay tail until the next restart.
    fn checkpoint_after_commit(
        &self,
        index: &str,
        committed_seq: Option<u64>,
    ) -> Result<(), StoreError> {
        if let Some(seq) = committed_seq {
            self.checkpoint_committed(index, seq)?;
        }
        self.reset_operations_counter(index);
        Ok(())
    }

    /// Record `committed_seq` as durable in Tantivy and drop the WAL entries it covers.
    ///
    /// Both writes share a single `Durability::Immediate` transaction: one fsync instead of
    /// two, and no window where the checkpoint has advanced but the WAL entries it claims
    /// are still present (or, worse, the reverse).
    ///
    /// The caller must have completed a successful `IndexWriter::commit()` covering every
    /// sequence up to and including `committed_seq`.
    pub(crate) fn checkpoint_committed(
        &self,
        index: &str,
        committed_seq: u64,
    ) -> Result<(), StoreError> {
        if committed_seq == 0 {
            return Ok(());
        }

        let wal_table_name = format!("wal_{}", index);
        let wal_table_def = TableDefinition::<u64, &[u8]>::new(&wal_table_name);

        // No file means the index was dropped since its commit: nothing is left to checkpoint.
        self.with_index_db(index, false, |db| {
            let mut write_txn = self.begin_write(db)?;
            write_txn.set_durability(Durability::Immediate)?;

            let mut deleted_count = 0usize;
            {
                let mut wal_table = write_txn.open_table(wal_table_def)?;
                // retain_in deletes in-place over the range — no Vec of keys to materialize.
                wal_table.retain_in(0..=committed_seq, |_, _| {
                    deleted_count += 1;
                    false
                })?;
            }
            {
                let mut meta_table = write_txn.open_table(TABLE_RECOVERY_META)?;
                meta_table.insert(index, committed_seq)?;
            }

            if deleted_count > 0 {
                tracing::debug!(
                    index = %index,
                    deleted = deleted_count,
                    up_to_seq = committed_seq,
                    "Checkpointed committed sequence and truncated WAL"
                );
            }
            write_txn.commit()?;
            Ok(())
        })?;

        Ok(())
    }

    /// Perform smart commit based on operation count.
    /// Returns Ok(true) if a commit was performed, Ok(false) if threshold not yet reached.
    pub fn maybe_commit_writer(&self, index: &str) -> Result<bool, StoreError> {
        self.commit_if(index, self.commit_due(index, false) != CommitDue::No)
    }

    /// Commit only if the index has reached its backstop ([`Self::commit_backstop_ops`],
    /// [`Self::commit_backstop_bytes`]) — the
    /// decision [`Self::commit_due`] makes for a `deferred` drain.
    pub fn maybe_commit_writer_at_backstop(&self, index: &str) -> Result<bool, StoreError> {
        self.commit_if(index, self.commit_due(index, true) == CommitDue::AtBackstop)
    }

    fn commit_if(&self, index: &str, due: bool) -> Result<bool, StoreError> {
        if due {
            self.commit_index(index)?;
        }
        Ok(due)
    }

    /// Whether a drain's writes made `index`'s commit due, without making it.
    ///
    /// The shard's writer decides once per drain and commits at most one index that is merely
    /// [`CommitDue::Due`] per drain, the rest carried to the next — a commit holds the writer
    /// for every index on the shard. One [`CommitDue::AtBackstop`] commits at once: the backstop
    /// is the bound on the WAL tail a restart replays, and is not to be carried past.
    ///
    /// `deferred` is a drain whose every write left the commit decision to its sender: the
    /// interval and the count threshold are left to that sender, but not the ceiling — a sender
    /// that keeps writing for its whole budget would otherwise grow the WAL tail and the
    /// writer's delete queue without bound until it finished. The interval's clock is still
    /// started, so a sender's commit that never comes is made up for by the next undeferred
    /// write's interval measured from these operations, not from its own.
    pub fn commit_due(&self, index: &str, deferred: bool) -> CommitDue {
        let pending = self.get_operations_count(index);
        // A damaged index's commit cannot be made: asked for, it would fail on every drain.
        if pending == 0 || self.is_damaged(index) {
            return CommitDue::No;
        }
        if self.at_commit_backstop(index, pending) {
            return CommitDue::AtBackstop;
        }
        if deferred {
            if self.config.commit_interval_ms > 0 {
                self.start_pending_clock(index, self.commit_clock_now());
            }
            return CommitDue::No;
        }
        if self.should_commit_writer(index, pending) {
            CommitDue::Due
        } else {
            CommitDue::No
        }
    }

    /// Apply a single write and commit if the cumulative operations threshold is met.
    /// Returns (seq_id, committed) where committed indicates if a Tantivy commit was performed.
    pub fn apply_write_and_maybe_commit(
        &self,
        index: &str,
        op: WalOp,
    ) -> Result<(u64, bool), StoreError> {
        let seq_id = self.apply_write(index, op)?;
        let committed = self.maybe_commit_writer(index)?;
        Ok((seq_id, committed))
    }

    /// Whether this name's index was dropped: the shard keeps a drop marker for it.
    ///
    /// Answered from the schema cache in the ordinary case, so a write pays a registry read only
    /// for a name this shard has not touched since it opened.
    pub(crate) fn index_was_dropped(&self, index: &str) -> Result<bool, StoreError> {
        if let Some(cached) = self.indexes.schema(index) {
            return Ok(cached.state == SchemaState::Dropped);
        }
        Ok(self.registry.dropped_version(index)?.is_some())
    }

    /// Whether this shard holds `index`, without opening or creating anything.
    ///
    /// The registry lists an index from the moment its file is complete, whether or not a
    /// document has ever been written to it, until its drop. The schema cache is checked first
    /// because it answers both questions at once and costs no transaction.
    ///
    /// A registry that cannot be read is an error, not an absent index: a caller told "no such
    /// index" would take the delete it asked for as made.
    pub fn index_exists(&self, index: &str) -> Result<bool, StoreError> {
        if let Some(cached) = self.indexes.schema(index) {
            return Ok(cached.state == SchemaState::Active);
        }
        if self.indexes.has_writer(index) {
            return Ok(true);
        }
        self.registry.is_live(index)
    }

    /// Apply one write: a batch of one, so a single write and a batch cannot differ in what
    /// they check, learn or index. Returns the write's sequence.
    pub fn apply_write(&self, index: &str, op: WalOp) -> Result<u64, StoreError> {
        // A batch of one is given exactly one sequence.
        Ok(self.apply_batch(index, vec![op])?.start)
    }

    /// Lock `writer_arc`, and hand the guard back only if it is still the writer this shard
    /// holds for `index`.
    ///
    /// **A write holds its index's writer from before it reserves a sequence until the
    /// document is in Tantivy and counted**, and this is where that starts. The writer thread
    /// is the only one that writes, but it is not the only one that commits: admitting an index
    /// past the open-index cap closes a colder one from whatever thread is opening — a search on
    /// the read pool, an index creation — and closing commits. It used to find the writer mutex
    /// free for most of a write, which took it only around `add_document`, so a close landing
    /// between the sequence reservation and the add stamped the reserved sequences as durable
    /// in a commit that did not contain them, truncated their WAL entries, and dropped the
    /// writer the documents were then added to. They stayed in redb and never reached the
    /// search index, on the restart that should have replayed them or on any other.
    ///
    /// Held for the whole write, the mutex makes a close either finish before the write starts
    /// or wait for it to end (`close_index` only ever `try_lock`s, so it skips a busy index
    /// rather than waiting — and now `try_lock`s the index's init lock first, which the
    /// caller holds across this call, so a close cannot interpose at all). What can still
    /// detach a writer between hand-out and lock is `retire_dead_writer` and the last-resort
    /// `force_remove_writer`, which take no init lock; `None` says so, and the caller reopens
    /// before it has touched anything.
    fn lock_live_writer<'w>(
        &self,
        index: &str,
        writer_arc: &'w WriterArc,
    ) -> Option<MutexGuard<'w, IndexWriter>> {
        let guard = lock_writer(writer_arc, index);
        self.indexes.is_writer(index, writer_arc).then_some(guard)
    }

    /// Drop a writer whose indexing threads have died, so the next use of the index reopens it.
    ///
    /// Tantivy's indexing thread fails — a value of the wrong kind for its column, an I/O error
    /// — by exiting, and from then on every `add_document` on that writer answers "An index
    /// writer was killed" and every commit fails. Kept cached, the writer made the index
    /// unwritable on this shard until the process restarted, and nothing it had buffered since
    /// its last commit was ever committed.
    ///
    /// Retiring it loses nothing. Every document the dead writer held is durable in redb with a
    /// WAL entry, the checkpoint has not moved past it, and opening the index replays from the
    /// checkpoint (`recover_index`) — so the next open rebuilds exactly what died with it.
    /// Removed only while it is still the writer held for `index`, so a writer another thread
    /// has already reopened is never the one dropped.
    fn retire_dead_writer(
        &self,
        index: &str,
        writer_arc: &Arc<Mutex<IndexWriter>>,
        cause: &dyn std::fmt::Display,
    ) {
        let retired = self.indexes.retire_writer(index, writer_arc);
        if retired {
            tracing::error!(
                index = %index,
                error = %cause,
                "Tantivy writer died; retired it, and the index reopens on its next use, \
                 replaying everything since its last commit"
            );
        }
    }

    /// Retire a writer that just died under a write (`cause`), and reopen the index now rather
    /// than leaving the cost to the next use: the write's documents are already durable in
    /// redb, and the open replays them along with everything else the dead writer held.
    ///
    /// The reopen is retried, because its likeliest transient failure is of this method's own
    /// making: another thread queued on this write's writer may still hold a clone of `writer_arc`,
    /// and until the last clone drops the lockfile is still held. `open_writer_past_a_close`
    /// waits that out, but only for a short window; a brief pause here covers the slow tail.
    /// Every retry is idempotent — an interrupted replay resumes from the last stamped
    /// checkpoint. A failure that outlives the attempts keeps surfacing as the error it is,
    /// with the data still durable for the next successful open.
    fn reopen_after_dead_writer(
        &self,
        index: &str,
        writer_arc: Arc<Mutex<IndexWriter>>,
        cause: &dyn std::fmt::Display,
    ) -> Result<(), StoreError> {
        const ATTEMPTS: u32 = 3;
        const PAUSE: Duration = Duration::from_millis(10);

        self.retire_dead_writer(index, &writer_arc, cause);
        // Held through the first reopen, this clone made it fail with LockBusy — the same
        // wait the write path's retry documents.
        drop(writer_arc);

        let mut attempt = 1;
        loop {
            match self.get_or_create_index(index) {
                Ok(_) => {
                    self.invalidate_size_cache(index);
                    return Ok(());
                }
                Err(e) => {
                    if attempt == ATTEMPTS {
                        return Err(e);
                    }
                    tracing::warn!(
                        index = %index,
                        error = %e,
                        attempt,
                        "Reopen after a dead writer failed; retrying"
                    );
                    attempt += 1;
                    std::thread::sleep(PAUSE);
                }
            }
        }
    }

    /// This index's schema lock, which every read-modify-write of its schema row holds from
    /// the read to the cache update.
    ///
    /// The row has more than one writer: the writer thread evolves it when a document brings a
    /// field it has not seen, and the admin paths edit default fields and indexing flags from
    /// the blocking pool. Each read the schema, changed a copy and wrote it back with nothing
    /// between them, so one could write over what the other had just added — a field, or the
    /// operator's `default_fields` — in redb and in the cache alike.
    ///
    /// Ordering: a writer thread takes this while holding its index writer, and takes the redb
    /// write slot while holding this. Nothing that holds this waits on an index writer, which
    /// is what keeps the three from forming a cycle. It outlives an eviction or a drop of the
    /// index while anyone holds or waits on it, like the init lock and for the same reason.
    fn lock_schema<'a>(&'a self, index: &'a str) -> IndexLockGuard<'a> {
        self.indexes.lock(index, IndexLock::Schema)
    }

    /// Documents the index holds on this store, read from its data table: exact, and as cheap as
    /// one table's length. Zero when the index has never held one.
    pub fn document_count(&self, index: &str) -> Result<u64, StoreError> {
        let data_table_name = format!("data_{}", index);
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);
        let count = self.read_index(index, |read_txn| {
            match read_txn.open_table(data_table_def) {
                Ok(table) => Ok(table.len()?),
                Err(redb::TableError::TableDoesNotExist(_)) => Ok(0),
                Err(err) => Err(err.into()),
            }
        })?;
        Ok(count.unwrap_or(0))
    }

    /// The version `index`'s drop is recorded at on this shard, `0` when none is.
    pub fn dropped_at(&self, index: &str) -> Result<u64, StoreError> {
        Ok(self.registry.dropped_version(index)?.unwrap_or(0))
    }

    /// Drop an index: its documents, its schema and its name. Answers the version the drop is
    /// recorded at, `0` when there is nothing to record.
    ///
    /// Two steps. The registry records the drop durably — the index no longer listed, and a drop
    /// marker kept — and then the index's directory is deleted, its file and its segments with it.
    /// A start that finds the directory of an index the registry does not list finishes the
    /// delete.
    ///
    /// The marker goes above the dropped schema's version, and nothing at or below it is stored
    /// again (see [`Self::store_schema`]), so a write still carrying that schema cannot bring the
    /// index back. Such a write may reach a shard that never held the index too, which is what
    /// `at_least` is for: the version another node records the same drop at, `0` when there is
    /// none.
    pub fn drop_index(&self, index: &str, at_least: u64) -> Result<u64, StoreError> {
        // Resolve (and validate) the directory before mutating any state, so an
        // invalid name cannot drop caches or redb tables on its way to failing.
        let index_path = self.index_dir(index)?;

        // Held until the directory is gone, so a reader's open either finished first, and is
        // dropped with the rest, or finds no index to open; and so is the file lock, so that no
        // read opens the file meanwhile, and no schema is stored between the marker and the end.
        let reload = self.indexes.lock(index, IndexLock::Reload);
        let file = self.indexes.lock(index, IndexLock::File);

        // The schema as stored, read before the file closes: the marker goes above it. A
        // file that cannot be read does not stop its own drop; the cached schema stands in.
        let cached = self.indexes.schema(index);
        let stored = match self.read_index_locked(index, &file, |txn| read_schema_row(txn, index)) {
            Ok(stored) => stored.flatten(),
            Err(e) => {
                tracing::warn!(
                    index = %index,
                    error = %e,
                    "Could not read the schema of the index being dropped; dropping it anyway"
                );
                None
            }
        };
        let held = stored.map(|schema| schema.version).or_else(|| {
            cached
                .filter(|schema| schema.state == SchemaState::Active)
                .map(|schema| schema.version)
        });

        // Remove from caches first — everything an eviction drops, and deliberately without
        // the commit that precedes one: this data is about to stop existing.
        self.drop_index_caches(index, &reload, &file);

        let dropped_at = held
            .map_or(0, |version| version.saturating_add(1))
            .max(at_least)
            .max(self.dropped_at(index)?);
        self.registry
            .record_drop(index, (dropped_at > 0).then_some(dropped_at))?;
        self.forget_doc_dict(index);
        if dropped_at > 0 {
            tracing::debug!(
                index = %index,
                version = dropped_at,
                "Index dropped; its marker is in the registry"
            );
            // What lets `index_was_dropped` answer from memory.
            self.indexes
                .set_schema(index, Arc::new(IndexSchema::drop_marker(dropped_at)));
        }

        if index_path.exists() {
            fs::remove_dir_all(&index_path)?;
        }
        self.forget_damage(index);
        Ok(dropped_at)
    }

    /// Delete an index's documents and keep the index, with its schema: its file loses the
    /// documents, the WAL, the dictionary and the recovery checkpoint in one transaction, and
    /// the Tantivy files go, so the next write builds the index afresh. One that fails or is
    /// stopped once the documents are gone is finished before the index is next used.
    pub fn clear_index(&self, index: &str) -> Result<(), StoreError> {
        // The name checked and the locks taken as a drop does, and for its reasons.
        let index_path = self.index_dir(index)?;
        let reload = self.indexes.lock(index, IndexLock::Reload);
        let file = self.indexes.lock(index, IndexLock::File);

        if !index_path.exists() {
            self.drop_index_caches(index, &reload, &file);
            self.forget_doc_dict(index);
            return Ok(());
        }
        let marker = index_path.join(CLEAR_MARKER);
        fs::File::create(&marker)?.sync_all()?;
        crate::layout::sync_dir(&index_path)?;
        self.clear_documents(index, &index_path, &reload, &file)?;
        tracing::debug!(index = %index, "Index cleared; its schema is kept");
        Ok(())
    }

    /// Finish a clear of `index` that failed or was stopped, before the index is used again.
    ///
    /// Its rows and its segments go in two steps, so one that did only the first left a search
    /// index of documents that no longer exist. Every open of an index's writer or reader comes
    /// here first; without a marker it costs one look at the directory.
    pub(crate) fn finish_clear(&self, index: &str, index_path: &Path) -> Result<(), StoreError> {
        let marker = index_path.join(CLEAR_MARKER);
        if !marker.exists() {
            return Ok(());
        }
        let reload = self.indexes.lock(index, IndexLock::Reload);
        let file = self.indexes.lock(index, IndexLock::File);
        // Or a clear that was only under way, and has finished.
        if !marker.exists() {
            return Ok(());
        }
        tracing::warn!(index = %index, "Finishing a clear of the index that did not complete");
        self.clear_documents(index, index_path, &reload, &file)
    }

    /// Delete the documents of `index`, whose directory holds the clear marker, and the marker.
    /// Safe to run again after stopping at any point.
    fn clear_documents(
        &self,
        index: &str,
        index_path: &Path,
        reload: &IndexLockGuard<'_>,
        file: &IndexLockGuard<'_>,
    ) -> Result<(), StoreError> {
        // The file is cleared through the handle the index holds, which stays open: a read may
        // hold it too, and closed under that read it could not be opened again until the read
        // ended. An index that is not open has it opened for this alone.
        let held = self.drop_caches_but_db(index, reload, file);
        let committing = std::cell::Cell::new(false);
        let clear = |db: &Database| -> Result<(), StoreError> {
            let mut write_txn = self.begin_write(db)?;
            write_txn.set_durability(Durability::Immediate)?;
            let data_table_name = format!("data_{}", index);
            let wal_table_name = format!("wal_{}", index);
            let _ =
                write_txn.delete_table(TableDefinition::<&str, &[u8]>::new(&data_table_name))?;
            let _ = write_txn.delete_table(TableDefinition::<u64, &[u8]>::new(&wal_table_name))?;
            // The dictionary goes with the rows compressed against it: the name's next rows
            // start one of their own.
            {
                let mut dict_table = write_txn.open_table(TABLE_DOC_DICT)?;
                let _ = dict_table.remove(index)?;
            }
            // And the recovery checkpoint with the data it describes: kept, it would read as
            // "already synced" far beyond the new WAL, and skip a replay the index needs.
            {
                let mut meta_table = write_txn.open_table(TABLE_RECOVERY_META)?;
                let _ = meta_table.remove(index)?;
            }
            committing.set(true);
            write_txn.commit()?;
            Ok(())
        };
        let cleared = match held {
            Some(db) => self
                .refuse_if_damaged(index)
                .and_then(|()| self.on_index_file(index, || clear(&db))),
            None => self
                .with_index_db_locked(index, false, file, clear)
                .map(drop),
        };
        if let Err(err) = cleared {
            // Refused before the commit, nothing was deleted, and nothing is left to finish.
            if !committing.get() {
                let _ = fs::remove_file(index_path.join(CLEAR_MARKER));
            }
            return Err(err);
        }
        self.forget_doc_dict(index);

        // The Tantivy files: everything in the directory but the index's own file, and the
        // marker, which goes last.
        for entry in fs::read_dir(index_path)? {
            let entry = entry?;
            if entry.file_name() == INDEX_STORE_FILE || entry.file_name() == CLEAR_MARKER {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        crate::layout::sync_dir(index_path)?;
        fs::remove_file(index_path.join(CLEAR_MARKER))?;
        Ok(())
    }

    /// Store schema for an index, creating the index's file if it has none.
    pub fn store_schema(&self, index_name: &str, schema: &IndexSchema) -> Result<(), StoreError> {
        let file = self.indexes.lock(index_name, IndexLock::File);
        self.store_schema_locked(index_name, schema, &file)
    }

    /// [`Self::store_schema`] for a caller that holds the index's file lock.
    ///
    /// Over the marker of a drop, only a schema above it is stored: [`StoreError::IndexDropped`]
    /// is what one read before the drop gets. Every way a schema reaches a shard ends here, so
    /// this is where a dropped index is kept from coming back. The lock is the one a drop holds:
    /// the drop is seen here, or it runs after and takes this schema with it.
    fn store_schema_locked(
        &self,
        index_name: &str,
        schema: &IndexSchema,
        file: &IndexLockGuard<'_>,
    ) -> Result<(), StoreError> {
        let schema_bytes =
            serde_json::to_vec(schema).map_err(|e| StoreError::Serialization(e.to_string()))?;

        if let Some(dropped_at) = self.registry.dropped_version(index_name)?
            && schema.version <= dropped_at
        {
            return Err(StoreError::IndexDropped {
                index: index_name.to_string(),
                version: schema.version,
                dropped_at,
            });
        }
        self.with_index_db_locked(index_name, true, file, |db| {
            let mut write_txn = self.begin_write(db)?;
            // Schema changes always use Immediate durability for critical metadata
            write_txn.set_durability(Durability::Immediate)?;
            {
                let mut schema_table = write_txn.open_table(TABLE_SCHEMA)?;
                schema_table.insert(index_name, schema_bytes.as_slice())?;
            }
            write_txn.commit()?;
            Ok(())
        })?;
        Ok(())
    }

    /// The query-cost policy this store applies — the node's `[security.limits]` query bounds.
    pub fn query_policy(&self) -> &QueryPolicy {
        &self.config.query
    }

    /// The schema an index's file stores, or its drop marker when the index was dropped.
    pub fn get_schema(&self, index_name: &str) -> Result<Option<IndexSchema>, StoreError> {
        if let Some(version) = self.registry.dropped_version(index_name)? {
            return Ok(Some(IndexSchema::drop_marker(version)));
        }
        Ok(self
            .read_index(index_name, |txn| read_schema_row(txn, index_name))?
            .flatten())
    }

    /// Get schema from cache, or load from Tantivy and cache it
    /// IMPORTANT: Always prefers Tantivy schema (source of truth) over stored schema
    pub fn get_schema_cached(&self, index: &str) -> Result<Option<Arc<IndexSchema>>, StoreError> {
        // Fast path: check cache first
        if let Some(schema) = self.indexes.schema(index) {
            return Ok(Some(schema));
        }

        // Slow path: load from Tantivy (source of truth), not from stored schema
        // Get the index path and open the Tantivy index directly
        let index_path = self.index_dir(index)?;

        // Always load stored schema first (may contain non-indexed fields)
        let stored_schema = self.get_schema(index)?;

        // A Tantivy index, not just the directory: the index's file is in the directory from
        // before its first segment.
        if Self::is_built(&index_path) {
            let tantivy_index = open_tantivy_index(&index_path)?;

            // Derive schema from Tantivy (indexed fields only, excludes 'id')
            let tantivy_schema = Self::derive_index_schema_from_tantivy(&tantivy_index);

            // If Tantivy has no indexed fields (empty or only 'id'), prefer stored schema
            if tantivy_schema.fields.is_empty()
                && let Some(stored) = stored_schema
            {
                tracing::debug!(index = %index, "Using stored schema (Tantivy has no indexed fields yet)");
                return Ok(Some(self.cache_loaded_schema(index, stored)));
            }

            // Use stored schema as base, then add indexed fields from Tantivy
            // This preserves all field definitions including non-indexed ones
            let mut merged_schema = stored_schema.unwrap_or_default();

            // Add indexed fields from Tantivy that might be missing
            for (name, field_def) in tantivy_schema.fields {
                merged_schema.fields.entry(name).or_insert(field_def);
            }

            tracing::debug!(index = %index, "Loaded and cached merged schema (Tantivy + stored metadata)");
            Ok(Some(self.cache_loaded_schema(index, merged_schema)))
        } else {
            // Fallback: try to load from stored schema (metadata only)
            if let Some(stored) = stored_schema {
                tracing::debug!(index = %index, "Using stored schema as fallback (Tantivy not available)");
                Ok(Some(self.cache_loaded_schema(index, stored)))
            } else {
                Ok(None)
            }
        }
    }

    /// Cache a schema this thread *loaded* on a miss, unless another one arrived meanwhile, and
    /// return whichever is cached.
    ///
    /// Loading reads the stored row and opens the Tantivy index, which is slow, and a write
    /// that evolves or edits the schema can commit and cache its result inside that window.
    /// Inserting over it, as this used to, put the older schema back — and the next evolving
    /// write, starting from the cache, wrote a row without the field the newer one had added.
    /// Anything that reached the cache while this was loading came from a committed write and
    /// is at least as new as what this read, so it wins.
    pub(crate) fn cache_loaded_schema(&self, index: &str, loaded: IndexSchema) -> Arc<IndexSchema> {
        self.indexes.schema_or_insert(index, loaded)
    }

    /// Invalidate cache entry when schema is updated
    pub fn invalidate_schema_cache(&self, index: &str) {
        self.indexes.forget_schema(index);
        tracing::debug!(index = %index, "Invalidated schema and fields cache");
    }

    /// Update both redb and cache atomically
    pub fn store_schema_and_cache(
        &self,
        index: &str,
        schema: &IndexSchema,
    ) -> Result<(), StoreError> {
        // The declaration path refuses an unknown tokenizer with a message for the caller; this
        // is the backstop for the paths that never pass through it — a schema adopted from a
        // peer, or re-stored by evolution. Storing one would leave an index no commit can reach.
        schema
            .validate_tokenizers()
            .map_err(StoreError::Serialization)?;

        let _schema_guard = self.lock_schema(index);

        // A declaration that retypes a column the index has already built is legitimate while
        // its rebuild is pending, and a defect otherwise — a schema re-minted from a later batch
        // did exactly this. Either way the writer adds by the built column (`writable_type`), so
        // it is not fatal; it is said once here rather than discovered as missing documents.
        if let Some(fields) = self.indexes.fields(index) {
            let mut retyped: Vec<String> = schema
                .fields
                .iter()
                .filter(|(name, def)| {
                    def.indexed && fields.write_type(name, &def.field_type) != def.field_type
                })
                .map(|(name, def)| format!("{name} ({} declared)", def.field_type.as_str()))
                .collect();
            if !retyped.is_empty() {
                retyped.sort();
                tracing::warn!(
                    index = %index,
                    fields = %retyped.join(", "),
                    "A stored schema retypes columns this index has already built; values are \
                     added by the built columns until the index is rebuilt"
                );
            }
        }

        // To redb first, then the cache, the field handles dropped so that they rebuild on next
        // access. One lock over both: cached after a drop had run, the schema would let the next
        // write bring the index back.
        let file = self.indexes.lock(index, IndexLock::File);
        self.store_schema_locked(index, schema, &file)?;
        self.indexes
            .set_schema_forget_fields(index, Arc::new(schema.clone()));

        Ok(())
    }

    /// Which of `fields` the built index has no column for: marked indexed after it was built,
    /// they match nothing until it is built again. None while nothing is built — the first
    /// write builds it from the schema as it stands. Opening the index reads `meta.json` only,
    /// so a live writer is not disturbed.
    pub fn unbuilt_fields(
        &self,
        index: &str,
        fields: &[String],
    ) -> Result<Vec<String>, StoreError> {
        let index_path = self.index_dir(index)?;
        if !Self::is_built(&index_path) {
            return Ok(Vec::new());
        }
        let built = open_tantivy_index(&index_path)?.schema();
        Ok(fields
            .iter()
            .filter(|name| built.get_field(name).is_err())
            .cloned()
            .collect())
    }

    /// How many WAL entries are waiting for Tantivy to catch up on this index.
    ///
    /// This is the quantity that decides recovery cost: it is what a replay would have to
    /// read, and zero is what lets startup skip the index without opening Tantivy at all. In
    /// steady state it returns to zero at every commit, so a value that keeps climbing means
    /// commits are not keeping up with writes.
    pub fn pending_wal_entries(&self, index: &str) -> Result<u64, StoreError> {
        let wal_table_name = format!("wal_{}", index);
        let wal_table_def = TableDefinition::<u64, &[u8]>::new(&wal_table_name);

        let pending = self.read_index(index, |read_txn| {
            match read_txn.open_table(wal_table_def) {
                Ok(table) => Ok(table.len()?),
                // No table at all: the index has never been written to.
                Err(redb::TableError::TableDoesNotExist(_)) => Ok(0),
                Err(err) => Err(err.into()),
            }
        })?;
        Ok(pending.unwrap_or(0))
    }

    /// The highest sequence in `index`'s WAL, or 0 when its WAL is empty.
    pub(crate) fn get_max_wal_id_for_index(&self, index: &str) -> Result<u64, StoreError> {
        let max_id = self
            .read_index(index, |txn| wal_tail_end(txn, index))?
            .unwrap_or(0);
        tracing::debug!(index = %index, max_wal_id = max_id, "Read the end of the WAL");
        Ok(max_id)
    }

    /// Record `seq` in the recovery metadata table on its own.
    ///
    /// Only the backfill in [`Self::checkpoint_seq`] uses this. The steady-state path writes
    /// the same table through [`Self::checkpoint_committed`], together with the WAL truncation
    /// the checkpoint authorises, so that the two can never be separated by a crash.
    pub(crate) fn persist_committed_seq(&self, index: &str, seq: u64) -> Result<(), StoreError> {
        self.with_index_db(index, false, |db| {
            let mut write_txn = self.begin_write(db)?;
            write_txn.set_durability(Durability::Immediate)?;
            {
                let mut meta_table = write_txn.open_table(TABLE_RECOVERY_META)?;
                meta_table.insert(index, seq)?;
            }
            write_txn.commit()?;
            Ok(())
        })?;
        Ok(())
    }

    /// Read the persisted last committed sequence for an index from the recovery metadata table.
    ///
    /// The checkpoint now travels inside Tantivy's commit payload, so this is the fallback
    /// [`Self::checkpoint_seq`] consults for an index whose last commit predates the stamp.
    /// Returns `None` when no row exists.
    pub(crate) fn get_persisted_committed_seq(
        &self,
        index: &str,
    ) -> Result<Option<u64>, StoreError> {
        let persisted = self.read_index(index, |read_txn| {
            match read_txn.open_table(TABLE_RECOVERY_META) {
                Ok(meta_table) => Ok(meta_table.get(index)?.map(|guard| guard.value())),
                Err(redb::TableError::TableDoesNotExist(_)) => Ok(None),
                Err(err) => Err(err.into()),
            }
        })?;
        Ok(persisted.flatten())
    }

    /// Warm one index so the first query does not pay cold-start costs.
    ///
    /// Opens and caches the `IndexReader` (which is what the search path uses — the *writer*
    /// cache is irrelevant to queries), populates the schema and field caches, and builds each
    /// segment's term dictionaries. See [`warm_segment`] for why that is the whole list.
    ///
    /// Best-effort by design. Warming is driven explicitly — at startup and after commits —
    /// rather than by a registered tantivy `Warmer`, which would run on the writer thread
    /// inside `reload()` and cost a background thread per open index. The gap that buys:
    /// segments published by a background merge are not warmed until the next commit on that
    /// index. That is a cheap gap, because a merge writes its output segment through this
    /// process, so the merged data is already in page cache — the part warming cannot
    /// reconstruct for free — and merges are themselves triggered by commits, so an active
    /// index warms its merged segments on the following commit.
    ///
    /// Only the segments added since the last call are opened (AA64). Opening one touches some
    /// four pages for each indexed field, and each page not in memory is read with the disk's
    /// read-ahead around it, megabytes on a large array. With every segment opened after every
    /// commit, an index of terabytes read without end, and what it read pushed the pages of the
    /// round before out of memory.
    ///
    /// Safe to call concurrently and repeatedly: with no new segment it is a no-op. Returns
    /// `None` when the index has no Tantivy directory yet (nothing to warm).
    pub fn warm_index(&self, index: &str) -> Result<Option<IndexWarmupStats>, StoreError> {
        let start = Instant::now();
        self.indexes
            .set_warmup_state(index, IndexWarmupState::Warming);

        // Loading the schema here keeps the first query off the redb metadata path.
        if let Err(e) = self.get_schema_cached(index) {
            self.indexes
                .set_warmup_state(index, IndexWarmupState::Failed);
            return Err(e);
        }

        let reader = match self.get_reader(index) {
            Ok(Some((reader, _fields))) => reader,
            Ok(None) => {
                // No Tantivy directory: an index that has a schema but has never been
                // written to. Nothing to warm, and nothing wrong.
                self.indexes.set_warmup_state(index, IndexWarmupState::Warm);
                return Ok(None);
            }
            Err(e) => {
                self.indexes
                    .set_warmup_state(index, IndexWarmupState::Failed);
                return Err(e);
            }
        };

        let searcher = reader.searcher();
        let generation = searcher.generation().generation_id();
        let segment_readers = searcher.segment_readers();
        let segments = segment_readers.len();

        // A segment's files never change, and its ID is never given again: deletes make a new
        // file beside the same term dictionaries, and a merge makes a segment with a new ID.
        let warmed = self.indexes.warmed_segments(index);
        let mut segments_warmed = 0;
        for segment_reader in segment_readers {
            if !warmed.contains(&segment_reader.segment_id()) {
                warm_segment(index, segment_reader);
                segments_warmed += 1;
            }
        }
        // Replaced, not added to: segments merged away are forgotten with it.
        if segments_warmed > 0 || warmed.len() != segments {
            let current = segment_readers.iter().map(|s| s.segment_id()).collect();
            self.indexes.set_warmed_segments(index, current);
        }

        let stats = IndexWarmupStats {
            index: index.to_string(),
            segments,
            segments_warmed,
            generation,
            num_docs: searcher.num_docs(),
            elapsed_ms: start.elapsed().as_millis(),
        };

        self.indexes.set_warmup_state(index, IndexWarmupState::Warm);

        if segments_warmed > 0 {
            tracing::debug!(
                index = %index,
                segments = stats.segments,
                segments_warmed = stats.segments_warmed,
                generation = generation,
                num_docs = stats.num_docs,
                elapsed_ms = stats.elapsed_ms,
                "Index warmed"
            );
        }

        Ok(Some(stats))
    }

    /// Current warmup state for every index this store knows about.
    pub fn warmup_states(&self) -> HashMap<String, IndexWarmupState> {
        self.indexes.warmup_states()
    }

    /// Whether an index has completed warmup and will answer from warm buffers.
    pub fn is_index_warm(&self, index: &str) -> bool {
        self.indexes.warmup_state(index) == Some(IndexWarmupState::Warm)
    }

    /// Write a batch of puts and deletes to one index, all of them or none.
    ///
    /// The documents, their WAL entries and any field learned from them go in one redb
    /// transaction; when it commits the batch is stored. The operations are then handed to the
    /// index's Tantivy writer and counted, and **are not searchable yet**: that takes a commit,
    /// which the caller decides on ([`commit_due`](Self::commit_due),
    /// [`commit_index`](Self::commit_index)).
    ///
    /// Returns the sequences the operations were given, one each and in order.
    pub fn apply_batch(&self, index: &str, ops: Vec<WalOp>) -> Result<Range<u64>, StoreError> {
        self.apply_batch_attempt(index, ops, 1)
    }

    fn apply_batch_attempt(
        &self,
        index: &str,
        ops: Vec<WalOp>,
        attempt: usize,
    ) -> Result<Range<u64>, StoreError> {
        let ops_len = ops.len();
        if ops.is_empty() {
            return Ok(0..0);
        }
        self.refuse_if_damaged(index)?;
        let batch_deletes = ops
            .iter()
            .filter(|op| matches!(op, WalOp::Delete { .. }))
            .count() as u64;

        // A delete must not bring an index into existence: `get_or_create_index` below creates
        // one when it is absent, which is what a put wants and the opposite of what removing a
        // document that cannot be there wants. A batch carrying even one put may create the
        // index, because that put is a caller asking for it; a batch of nothing but deletes may
        // not.
        if ops.iter().all(|op| matches!(op, WalOp::Delete { .. })) && !self.index_exists(index)? {
            return Err(StoreError::IndexNotFound(index.to_string()));
        }

        // Nor may a put recreate an index whose schema has been dropped. The caller settles a
        // schema before dispatching, replacing the record of the deletion, so a write that
        // still finds that record raced the drop and has no settled schema to be indexed under.
        if self.index_was_dropped(index)? {
            return Err(StoreError::IndexNotFound(index.to_string()));
        }

        // Get or create the index, and hold its writer for the rest of the batch — see
        // `lock_live_writer` for what a close landing mid-batch used to do. The init lock is
        // held from the open through the writer lock — `close_index` takes the same lock before
        // it detaches anything, so a close cannot land between them; the retry is for a dead
        // writer's retirement and the last-resort forced removal.
        let init_guard = self.lock_init(index);
        let (writer_arc, fields) = self.get_or_create_index_locked(index)?;
        let Some(writer) = self.lock_live_writer(index, &writer_arc) else {
            drop(init_guard);
            if attempt >= LIVE_WRITER_ATTEMPTS {
                return Err(StoreError::WriterClosed(index.to_string()));
            }
            // Let go of the detached writer before reopening. Tantivy's lockfile is released
            // when the `IndexWriter` is dropped, which is when its last `Arc` goes; held
            // through the retry, it made the reopen below fail with `LockBusy` — a write that
            // lost its race with a close answered 500 instead of reopening the index.
            drop(writer_arc);
            return self.apply_batch_attempt(index, ops, attempt + 1);
        };
        drop(init_guard);
        // The file the index holds while its writer is held, taken before any sequence is
        // reserved: a writer still live has its file.
        let db = self.writer_db(index)?;

        // Read before the transaction: evolution, shadow filtering and the Tantivy documents all
        // need it, and none of them needs the txn.
        let schema = if let Some(schema) = self.get_schema_cached(index)? {
            schema
        } else {
            self.get_schema(index)?
                .map(Arc::new)
                .unwrap_or_else(|| Arc::new(IndexSchema::default()))
        };

        // A put bringing a field the schema has not seen evolves it — learned, not indexed (see
        // `IndexSchema::evolve_from_document`) — and the evolved schema commits in this batch's
        // transaction. The server learns a batch's fields before it dispatches, so there this
        // finds them described; it is what keeps a write reaching the store any other way — a
        // recreation racing a drop, a caller of this crate — from making a document durable
        // under a schema that does not name its fields.
        //
        // The schema lock is held from the re-read below until the evolved schema is cached, so
        // an admin edit cannot land between this batch's read and its write-back. Ordering: the
        // writer is held, then this lock, then the redb write slot — see `lock_schema`.
        let brings_new_field = ops.iter().any(|op| match op {
            WalOp::Put {
                json_blob: Some(blob),
                ..
            } => blob
                .as_object()
                .is_some_and(|obj| obj.keys().any(|name| !schema.fields.contains_key(name))),
            _ => false,
        });
        let _schema_guard = brings_new_field.then(|| self.lock_schema(index));
        let evolved_schema = if brings_new_field {
            // Evolve the schema as it stands now, not the snapshot read before the lock: an edit
            // that committed in between is part of what gets written.
            let mut evolving = (*self
                .get_schema_cached(index)?
                .unwrap_or_else(|| Arc::clone(&schema)))
            .clone();
            let mut evolved_fields = Vec::new();
            for op in &ops {
                if let WalOp::Put {
                    json_blob: Some(blob),
                    ..
                } = op
                {
                    evolved_fields.extend(evolving.evolve_from_document(blob));
                }
            }
            (!evolved_fields.is_empty()).then(|| {
                tracing::debug!(
                    index = %index,
                    evolved_fields = ?evolved_fields,
                    "Evolved schema with new non-indexed fields (persists in the data transaction)"
                );
                evolving
            })
        } else {
            None
        };
        // Serialised out here for the same reason the documents are: it walks the field map
        // and touches no table.
        let evolved_schema_bytes = evolved_schema
            .as_ref()
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| StoreError::Serialization(e.to_string()))?;

        // Reserve a contiguous block of sequence IDs atomically, one for each op in order.
        // fetch_add returns the previous value; +1 gives the first usable seq.
        let before = self
            .indexes
            .reserve_seqs(index, ops_len as u64)
            .ok_or_else(|| {
                StoreError::IndexNotFound(format!(
                    "Sequence counter not found for index: {}",
                    index
                ))
            })?;
        let sequences = before + 1..before + 1 + ops_len as u64;

        let data_table_name = format!("data_{}", index);
        let wal_table_name = format!("wal_{}", index);
        let data_table_def = TableDefinition::<&str, &[u8]>::new(&data_table_name);
        let wal_table_def = TableDefinition::<u64, &[u8]>::new(&wal_table_name);

        enum PreparedKind {
            /// The Tantivy document this put will add, built before the transaction opens.
            Put {
                tantivy_doc: tantivy::TantivyDocument,
            },
            Delete,
        }

        struct PreparedOp {
            wal_bytes: Vec<u8>,
            /// The row as it will be stored: compressed, or as written.
            doc_bytes: Option<Vec<u8>>,
            /// The document's length before compression: what the Tantivy side will hold.
            raw_len: usize,
            /// The document as written, kept only while the dictionary still has room for it.
            dict_feed: Option<Vec<u8>>,
            id: String,
            seq_id: u64,
            kind: PreparedKind,
        }

        let has_unstored_fields = schema.has_shadow_fields() || schema.has_ghost_fields();

        // Step 1: everything that is CPU and not redb, done before the write transaction opens.
        //
        // Shadow and ghost filtering, the stored-body serialisation *and* the Tantivy document
        // build all read the batch and the schema and touch no table, so none of them needs to be
        // inside the transaction — and while they were, every document's field traversal held
        // the redb write lock against every other writer of this store. The transaction below is
        // now the two `insert`s and the bookkeeping that depends on what they displaced, which is
        // the only part that genuinely needs to be there.
        //
        // A refused value still aborts the whole batch and writes nothing; it now does so
        // before any table is opened rather than by dropping a transaction that had already
        // staged three hundred rows.
        //
        // Compression is here too. A row is compressed against the dictionary as this store
        // last saw it committed, which is all a row may ever name; what this batch adds to the
        // dictionary serves the batches after it.
        let dict_epoch = self.doc_dict_epoch.load(Ordering::SeqCst);
        let doc_dict = self.doc_dict(index)?;
        let dict_has_room = doc_dict.len() < doc_codec::DICT_CAP;
        let mut prepared_ops = Vec::with_capacity(ops_len);
        for (op, seq_id) in ops.into_iter().zip(sequences.clone()) {
            match op {
                WalOp::Put { id, json_blob } => {
                    let filtered_json_blob = if has_unstored_fields {
                        json_blob.map(|blob| filter_unstored_fields_owned(blob, &schema))
                    } else {
                        json_blob
                    };

                    // Id only: the document goes to `data_<index>` in the same transaction,
                    // which is where recovery reads it from.
                    let wal_bytes = encode_wal_entry(&id);

                    let raw = serde_json::to_vec(&StoredDoc {
                        json_blob: filtered_json_blob.as_ref(),
                    })
                    .map_err(|e| StoreError::Serialization(e.to_string()))?;
                    let raw_len = raw.len();
                    let compressed =
                        doc_codec::encode(&raw, &doc_dict, self.config.document_compression);
                    let (doc_bytes, dict_feed) = match compressed {
                        Some(compressed) => (compressed, dict_has_room.then_some(raw)),
                        None if dict_has_room => (raw.clone(), Some(raw)),
                        None => (raw, None),
                    };

                    let tantivy_doc = fields.document(
                        &schema,
                        &id,
                        seq_id,
                        filtered_json_blob.as_ref(),
                        BadValue::Refuse,
                    )?;

                    prepared_ops.push(PreparedOp {
                        wal_bytes,
                        doc_bytes: Some(doc_bytes),
                        raw_len,
                        dict_feed,
                        id,
                        seq_id,
                        kind: PreparedKind::Put { tantivy_doc },
                    });
                }
                WalOp::Delete { id } => {
                    let wal_bytes = encode_wal_entry(&id);

                    prepared_ops.push(PreparedOp {
                        wal_bytes,
                        doc_bytes: None,
                        raw_len: 0,
                        dict_feed: None,
                        id,
                        seq_id,
                        kind: PreparedKind::Delete,
                    });
                }
            }
        }

        let batch_size = ops_len as u64;

        /// The last operation for an id in this batch. A batch may name the same id several
        /// times, and Tantivy has to end with the document the last one left behind, not one per
        /// put. redb already keeps the last row (last write wins); this list makes the index
        /// agree, keeping first-occurrence order so the add order — and therefore the doc ids
        /// Tantivy assigns, which break score ties — stays deterministic.
        enum FinalOp {
            Add(tantivy::TantivyDocument),
            Delete,
        }

        /// One distinct id, and everything the Tantivy pass needs to know about it.
        struct FinalEntry {
            id: String,
            /// Whether redb held a row for this id *before this batch began*.
            ///
            /// Decided on the id's first appearance and never revised, which is the whole point:
            /// a delete earlier in the same batch removes the row, so a later put's `insert`
            /// reports nothing displaced for a document the index has had all along. Reading it
            /// per-operation left that document in Tantivy with no `delete_term` to remove it,
            /// and the re-put added a second one beside it.
            existed_before: bool,
            op: FinalOp,
        }

        /// Record `op` as this id's latest, keeping the `existed_before` its first appearance
        /// decided. `touched_existing_row` is what redb just reported, and is consulted only
        /// when the id is new to this batch.
        fn record_final(
            final_ops: &mut Vec<FinalEntry>,
            final_index: &mut HashMap<String, usize>,
            id: String,
            touched_existing_row: bool,
            op: FinalOp,
        ) {
            match final_index.get(&id).copied() {
                Some(idx) => final_ops[idx].op = op,
                None => {
                    final_index.insert(id.clone(), final_ops.len());
                    final_ops.push(FinalEntry {
                        id,
                        existed_before: touched_existing_row,
                        op,
                    });
                }
            }
        }

        // Single transaction for all operations.
        let (final_ops, batch_bytes, grown_dict) = self.on_index_file(index, || {
            let mut write_txn = self.begin_write(&db)?;
            let mut final_ops: Vec<FinalEntry> = Vec::with_capacity(ops_len);
            // Where in `final_ops` an id's entry lives, so a repeat put or delete overwrites in place
            // rather than appending a second entry.
            let mut final_index: HashMap<String, usize> = HashMap::with_capacity(ops_len);

            let mut batch_bytes = 0u64;
            let mut grown_dict: Option<Vec<u8>> = None;

            {
                // A schema row is metadata and is always written with `Immediate`; folding it into
                // this transaction must not quietly downgrade that. A batch that evolves the schema
                // therefore commits durably whatever `wal_sync` says.
                let durability = if self.config.wal_sync || evolved_schema_bytes.is_some() {
                    Durability::Immediate
                } else {
                    Durability::None
                };
                write_txn.set_durability(durability)?;
                tracing::trace!(
                    index = %index,
                    batch_size = batch_size,
                    durability = ?durability,
                    "Data transaction durability set (user data)"
                );

                // redb commits the WAL entries, the document rows and any schema the batch evolved
                // together, before Tantivy sees any of them: the search index cannot run ahead of
                // the store, and a document that introduces a field cannot become durable without
                // the schema that names it.
                if let Some(schema_bytes) = &evolved_schema_bytes {
                    let mut schema_table = write_txn.open_table(TABLE_SCHEMA)?;
                    schema_table.insert(index, schema_bytes.as_slice())?;
                }

                let mut wal_table = write_txn.open_table(wal_table_def)?;
                let mut data_table = write_txn.open_table(data_table_def)?;

                // The dictionary as the table holds it, while it may still grow. Read here, under
                // the write lock, because the cached copy can be behind it.
                let mut dict_table = if dict_has_room {
                    Some(write_txn.open_table(TABLE_DOC_DICT)?)
                } else {
                    None
                };
                let mut growing: Option<Vec<u8>> = match &dict_table {
                    Some(table) => Some(
                        table
                            .get(index)?
                            .map_or_else(Vec::new, |d| d.value().to_vec()),
                    ),
                    None => None,
                };
                let mut dict_grew = false;

                // Step 2: the transaction itself — the two table writes, and the bookkeeping that
                // depends on what they displaced. Every document was built above.
                for prepared in prepared_ops {
                    let PreparedOp {
                        wal_bytes,
                        doc_bytes,
                        raw_len,
                        dict_feed,
                        id,
                        seq_id,
                        kind,
                    } = prepared;

                    // Write to WAL
                    wal_table.insert(seq_id, wal_bytes.as_slice())?;
                    batch_bytes += (wal_bytes.len() + raw_len) as u64;
                    if let (Some(dict), Some(feed)) = (growing.as_mut(), dict_feed.as_deref()) {
                        dict_grew |= doc_codec::grow(dict, feed);
                    }

                    match kind {
                        PreparedKind::Put { tantivy_doc } => {
                            // What `insert` displaced, which says whether the id already had a row —
                            // but only on this id's first appearance in the batch. `record_final`
                            // below is what enforces that.
                            let displaced_a_row = match &doc_bytes {
                                Some(bytes) => {
                                    data_table.insert(id.as_str(), bytes.as_slice())?.is_some()
                                }
                                None => false,
                            };

                            record_final(
                                &mut final_ops,
                                &mut final_index,
                                id,
                                displaced_a_row,
                                FinalOp::Add(tantivy_doc),
                            );
                        }
                        PreparedKind::Delete => {
                            // `remove` answers the same question `insert` does, for the arm that
                            // would otherwise hide it from a later put of the same id.
                            let removed_a_row = data_table.remove(id.as_str())?.is_some();
                            record_final(
                                &mut final_ops,
                                &mut final_index,
                                id,
                                removed_a_row,
                                FinalOp::Delete,
                            );
                        }
                    }
                }

                // What the batch added to the dictionary commits with the batch. Kept either way:
                // the table may simply have held more than the cached copy did.
                if let (Some(table), Some(dict)) = (dict_table.as_mut(), growing) {
                    if dict_grew {
                        table.insert(index, dict.as_slice())?;
                    }
                    grown_dict = Some(dict);
                }
            }

            write_txn.commit()?;
            Ok((final_ops, batch_bytes, grown_dict))
        })?;

        // Committed, so rows may now be compressed against it.
        if let Some(dict) = grown_dict {
            self.publish_doc_dict(index, &Arc::new(DocDict::new(dict)), dict_epoch);
        }

        // The schema cache moves only once the row it describes is durable.
        if let Some(evolved) = evolved_schema {
            self.indexes.set_schema(index, Arc::new(evolved));
        }

        // Apply the final Tantivy operation per id, in the order redb committed: the prior
        // version removed where there was one, then the batch's last put or delete for that id.
        //
        // Interleaved per id rather than done as a delete pass and an add pass. Tantivy resolves
        // a `delete_term` against the documents added before it, so `delete_term` immediately
        // followed by `add_document` under the same id is correct and reads as the one
        // replacement it is. The two-pass shape said the same thing less clearly, and its delete
        // list was built from what each `insert` displaced — which a delete of the same id
        // earlier in the batch had already emptied.
        let mut new_documents_count = 0usize;
        let mut replaced_documents = 0usize;
        {
            let mut died = None;
            for FinalEntry {
                id,
                existed_before,
                op,
            } in final_ops
            {
                if let FinalOp::Add(_) = &op {
                    if existed_before {
                        replaced_documents += 1;
                    } else {
                        new_documents_count += 1;
                    }
                }
                // Past a dead writer the rest are counted and not added: the reopen below
                // replays them from redb, where the transaction above already put them.
                if died.is_some() {
                    continue;
                }

                // A version to remove: one this batch is replacing, or one it is deleting. A
                // delete always issues the term even where redb held no row, which is what keeps
                // the batch a repair for an index holding a document the store does not.
                if existed_before || matches!(op, FinalOp::Delete) {
                    let term = tantivy::Term::from_field_text(fields.id, &id);
                    writer.delete_term(term);
                }

                if let FinalOp::Add(tantivy_doc) = op
                    && let Err(e) = writer.add_document(tantivy_doc)
                {
                    died = Some(e);
                }
            }

            if let Some(died) = died {
                // The batch is durable in redb, so it is written: reopening the index replays
                // it along with everything else the dead writer held since its last commit.
                drop(writer);
                self.reopen_after_dead_writer(index, writer_arc, &died)?;
                return Ok(sequences);
            }

            // Counted before the writer is released, so a commit never sees the documents
            // without the count that makes it commit them.
            self.add_operations(index, batch_size, batch_bytes, batch_deletes);

            tracing::debug!(
                index = %index,
                batch_size = batch_size,
                new_docs = new_documents_count,
                updated_docs = replaced_documents,
                "Bulk write completed"
            );

            // Released only once the documents are in and counted, which is what makes a close
            // on another thread either precede this batch or include all of it.
            drop(writer);
        }

        // Invalidate size cache for this index to ensure fresh stats on next query.
        //
        // Unconditional, where this used to ask for a new or updated document first: a batch of
        // pure deletes satisfies neither test and still changes every figure in there. An empty
        // batch cannot reach this point — `ops.is_empty()` returned at the top.
        self.invalidate_size_cache(index);

        Ok(sequences)
    }

    /// Run `recover` for every index, each on its own scoped thread. A thread per index is
    /// cheap; the writer arenas they can hold are not, and the gate inside `recover` rations
    /// those.
    ///
    /// Every index is answered for exactly once, whatever its thread's fate: the push that
    /// records the outcome is the thread's last act, so a thread that panics reaches no push
    /// at all, and the join loop answers `false` in its place. An index whose thread vanished
    /// without a record used to sit in `Recovering` forever, absent from both outcome lists.
    pub(crate) fn recovery_fanout<F>(indices: &[String], recover: &F) -> Vec<(String, bool)>
    where
        F: Fn(&str) -> Result<(), StoreError> + Sync,
    {
        let results = std::sync::Mutex::new(Vec::<(String, bool)>::new());
        std::thread::scope(|scope| {
            let handles: Vec<_> = indices
                .iter()
                .map(|index_name| {
                    let results = &results;
                    scope.spawn(move || {
                        let ok = recover(index_name).is_ok();
                        results
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push((index_name.clone(), ok));
                    })
                })
                .collect();

            for (index_name, handle) in indices.iter().zip(handles) {
                if handle.join().is_err() {
                    tracing::error!(
                        index = %index_name,
                        "Recovery thread panicked; treated as failed recovery"
                    );
                    results
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push((index_name.clone(), false));
                }
            }
        });
        results.into_inner().unwrap_or_else(|p| p.into_inner())
    }

    /// `recover` every index once, and the failures once more after the first pass has
    /// drained: a boot-time failure can be an accident of startup pressure, and the retry
    /// turns a permanently stale read state into a transient one. What fails twice stays
    /// failed — reads answer from the last committed state, and the tail replays on the
    /// index's next write. Queries do not open a writer, so claiming retry "on first
    /// access" would promise a write that only a write ever made.
    pub(crate) fn recover_with_a_retry<F>(
        indices: &[String],
        recover: &F,
    ) -> (Vec<String>, Vec<String>)
    where
        F: Fn(&str) -> Result<(), StoreError> + Sync,
    {
        let mut recovered = Vec::new();
        let mut first_failed = Vec::new();
        for (index_name, ok) in Self::recovery_fanout(indices, recover) {
            if ok {
                recovered.push(index_name);
            } else {
                first_failed.push(index_name);
            }
        }

        let mut failed = Vec::new();
        if !first_failed.is_empty() {
            tracing::warn!(
                count = first_failed.len(),
                "Phase 1: retrying the failed recoveries once, with the gate drained"
            );
            for (index_name, ok) in Self::recovery_fanout(&first_failed, recover) {
                if ok {
                    tracing::info!(index = %index_name, "Recovery succeeded on the retry pass");
                    recovered.push(index_name);
                } else {
                    tracing::error!(
                        index = %index_name,
                        "Recovery failed twice; reads serve the last committed state until \
                         the next write replays the WAL tail"
                    );
                    failed.push(index_name);
                }
            }
        }

        (recovered, failed)
    }

    /// Whether each of `indexes` has a WAL tail, in their order: each index's file opened for
    /// the look and closed after it unless the index is already open, by as many threads as
    /// [`RECOVERY_GATE`] lets read at once.
    fn scan_wal_tails(&self, indexes: &[String]) -> Vec<bool> {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let found: Vec<std::sync::OnceLock<bool>> =
            indexes.iter().map(|_| std::sync::OnceLock::new()).collect();
        let workers = std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(4)
            .clamp(1, 4)
            .min(indexes.len());
        std::thread::scope(|scope| {
            let worker = || {
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(index) = indexes.get(at) else {
                        break;
                    };
                    let _permit = RECOVERY_GATE.acquire();
                    let has_tail = match self.read_index(index, |txn| wal_tail_end(txn, index)) {
                        Ok(end) => end.unwrap_or(0) > 0,
                        Err(e) => {
                            tracing::warn!(
                                index = %index,
                                error = %e,
                                "Could not read the WAL tail; recovery will try the index"
                            );
                            true
                        }
                    };
                    let _ = found[at].set(has_tail);
                }
            };
            let workers: Vec<_> = (0..workers).map(|_| scope.spawn(worker)).collect();
            // Joined here: a scope raises again the panic of a thread it had to join itself, and
            // that would end the recovery of every index on the shard.
            for worker in workers {
                if worker.join().is_err() {
                    tracing::error!("A thread reading WAL tails panicked");
                }
            }
        });
        // A worker that panicked left its index unread: recovery tries it, as a read error does.
        found
            .into_iter()
            .map(|has_tail| has_tail.into_inner().unwrap_or(true))
            .collect()
    }

    /// Phase 1 of startup: replay the WAL tail of every index that has one.
    ///
    /// redb and Tantivy have each finished their own recovery before this runs — redb by
    /// pointing back at its last commit root, Tantivy by opening the segments its last commit
    /// published. Neither costs time proportional to the data it holds. All that is left is
    /// the gap between them, and this closes it.
    ///
    /// Finding the indices in that gap means opening every index's file and looking at its
    /// WAL: one B-tree descent each, in parallel, as many at once as [`RECOVERY_GATE`] allows
    /// (ROADMAP F13, question 1). A commit deletes the WAL entries it covers, so a non-empty
    /// `wal_<index>` is exactly the set of writes Tantivy may be missing, and an empty one means
    /// the index is in sync: its file is closed again, and no Tantivy open, no metadata lookup,
    /// no searcher follows. That is what keeps boot bounded by how much was in flight when the
    /// process stopped rather than by how much data the node holds — an idle 30 TB index costs
    /// what an empty one does. A file that cannot be read is counted as having a tail, so its
    /// recovery fails, and says why, where it would otherwise be skipped.
    ///
    /// Returns the plan for phase 2. Recovery and warmup are deliberately split: recovery
    /// is a correctness requirement and blocks, warmup is a latency optimization and does
    /// not. See [`HybridStore::warm_index`] for phase 2.
    pub fn recover_indices(&self) -> Result<WarmupPlan, StoreError> {
        let start = Instant::now();
        let index_names = self.get_index_names()?;

        if index_names.is_empty() {
            tracing::debug!("No indices to recover");
            return Ok(WarmupPlan::default());
        }

        let has_tail = self.scan_wal_tails(&index_names);
        let mut needs_recovery = Vec::new();
        // Found damaged by the scan: there is no replaying it, and nothing to retry.
        let mut damaged = Vec::new();
        for (index_name, has_tail) in index_names.iter().zip(has_tail) {
            if self.is_damaged(index_name) {
                damaged.push(index_name.clone());
            } else if has_tail {
                self.indexes
                    .set_warmup_state(index_name, IndexWarmupState::Recovering);
                needs_recovery.push(index_name.clone());
            } else {
                self.indexes
                    .set_warmup_state(index_name, IndexWarmupState::Cold);
            }
        }

        tracing::info!(
            total = index_names.len(),
            needs_recovery = needs_recovery.len(),
            partition_ms = start.elapsed().as_millis(),
            "Phase 1: replaying the WAL tail of indices redb committed past Tantivy"
        );

        // Every index that needs replay gets a thread, and `RECOVERY_GATE` decides how many
        // of them hold an `IndexWriter` at once. The threads are the cheap part; the arenas
        // are what has to be rationed, and rationing them by gate rather than by chunking
        // means a slow replay does not hold back the rest of its chunk.
        // `get_or_create_index` runs `recover_index` as a side effect.
        let attempt = |index_name: &str| -> Result<(), StoreError> {
            let _permit = RECOVERY_GATE.acquire();
            self.get_or_create_index(index_name)
                .map(|_| ())
                .inspect_err(|e| {
                    tracing::warn!(index = %index_name, error = %e, "WAL replay failed");
                })
        };
        let (recovered, mut failed) = Self::recover_with_a_retry(&needs_recovery, &attempt);
        failed.append(&mut damaged);

        for index_name in &recovered {
            // Recovered, but the reader is still cold — phase 2 warms it.
            self.indexes
                .set_warmup_state(index_name, IndexWarmupState::Cold);
        }
        for index_name in &failed {
            self.indexes
                .set_warmup_state(index_name, IndexWarmupState::Failed);
        }

        // Phase 2 covers every index, recovered or not: recovery populates the *writer*
        // cache, which queries never touch. Order smallest-first so the greatest number of
        // indices become warm soonest — a large index left for last still answers queries,
        // it just pays its own cold cost once.
        let mut pending_warmup: Vec<String> = index_names
            .iter()
            .filter(|name| !failed.contains(name))
            .cloned()
            .collect();
        // Each measured once: the size is a look at every file of the index.
        pending_warmup.sort_by_cached_key(|name| {
            self.index_dir(name)
                .ok()
                .and_then(|path| index_size_bytes(&path))
                .unwrap_or(0)
        });

        let plan = WarmupPlan {
            recovered,
            failed,
            pending_warmup,
        };

        tracing::info!(
            total = index_names.len(),
            recovered = plan.recovered.len(),
            failed = plan.failed.len(),
            pending_warmup = plan.pending_warmup.len(),
            elapsed_ms = start.elapsed().as_millis(),
            "Phase 1 complete: all indices are queryable"
        );

        Ok(plan)
    }

    /// Phase 2 of startup: warm the readers for `indices`, in the order given.
    ///
    /// Runs on the calling thread — callers put it on a background thread so it never delays
    /// serving. Individual failures are logged and skipped: a failed warmup costs latency on
    /// the first query, not correctness.
    ///
    /// Returns the number of indices warmed.
    pub fn warm_indices(&self, indices: &[String]) -> usize {
        if indices.is_empty() {
            return 0;
        }

        let start = Instant::now();
        let mut warmed = 0usize;
        let mut total_segments = 0usize;
        let mut total_docs = 0u64;
        let mut skipped = 0usize;

        for (position, index) in indices.iter().enumerate() {
            // Warming faults term dictionaries in from mmap, so on a multi-terabyte shard it
            // is sustained random IO — and every shard on the node is doing it at the same
            // time. Past this budget the storm costs the queries that are already arriving
            // more than it saves the ones that have not. Whatever is left warms on first
            // access through the same path, which is where an index nobody queries should
            // have been paying anyway.
            if start.elapsed() >= WARMUP_BUDGET {
                skipped = indices.len() - position;
                break;
            }

            match self.warm_index(index) {
                Ok(Some(stats)) => {
                    warmed += 1;
                    total_segments += stats.segments;
                    total_docs += stats.num_docs;
                }
                Ok(None) => {
                    // Schema exists but nothing was ever written; nothing to warm.
                    warmed += 1;
                }
                Err(e) => {
                    tracing::warn!(
                        index = %index,
                        error = %e,
                        "Warmup failed; first query for this index will pay the cold cost"
                    );
                }
            }
        }

        if skipped > 0 {
            tracing::warn!(
                requested = indices.len(),
                warmed = warmed,
                skipped = skipped,
                budget_secs = WARMUP_BUDGET.as_secs(),
                "Phase 2 hit its time budget; the remaining indices will warm on first query"
            );
        }

        tracing::info!(
            requested = indices.len(),
            warmed = warmed,
            skipped = skipped,
            segments = total_segments,
            documents = total_docs,
            elapsed_ms = start.elapsed().as_millis(),
            "Phase 2 complete: index readers warmed"
        );

        warmed
    }
}
