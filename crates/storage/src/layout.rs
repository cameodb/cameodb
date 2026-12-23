//! Where a shard keeps its files, and which index names may become a path in it.

use std::fs;
use std::path::{Path, PathBuf};

use redb::{
    Database, Key, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition,
    TableHandle, Value,
};

use crate::{IndexSchema, Registry, SchemaState, StoreError};

/// What is wrong with `index` as an index name, or `None` when it may be one.
///
/// The one rule for every name, wherever it comes from: the HTTP routes answer with this
/// message, and the storage crate refuses a name it rejects before deriving any path from it,
/// because names also arrive from peers and from the command-line tools. A name starts with a
/// letter or a digit, holds only letters, digits, `_`, `-` and `.`, has no `..`, and is at
/// most 255 bytes. So it is always one normal path component, and never starts with `_`, the
/// prefix a shard keeps for its own files. One `_` before such a name makes it a system index's
/// ([`is_system_index`]), which has its directory elsewhere.
pub fn index_name_problem(index: &str) -> Option<&'static str> {
    if index.len() > 255 {
        return Some("index name must not exceed 255 characters");
    }
    directory_name_problem(index.strip_prefix(SYSTEM_PREFIX).unwrap_or(index))
}

/// Whether `index` names a system index: one the node or an application on it keeps for itself,
/// such as `_notes`. Stored, searched and compacted as any index is, but made only by declaring
/// it, and reached only by a key that names it.
pub fn is_system_index(index: &str) -> bool {
    index.starts_with(SYSTEM_PREFIX)
}

/// What a system index's name starts with, and no other index's.
const SYSTEM_PREFIX: char = '_';

/// The directory in a shard that holds its system indexes, each under its name without the `_`.
const SYSTEM_DIR: &str = "_system";

/// What is wrong with `index` as the name of an index's directory, or `None`: the rule of
/// [`index_name_problem`] for what follows a system index's `_`, and for any other name whole.
fn directory_name_problem(index: &str) -> Option<&'static str> {
    if index.is_empty() {
        return Some("index name must not be empty");
    }
    if index.len() > 255 {
        return Some("index name must not exceed 255 characters");
    }
    if !index.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return Some("index name must start with an alphanumeric character");
    }
    if index.contains("..") {
        return Some("index name must not contain '..'");
    }
    if index.contains('/') || index.contains('\\') {
        return Some("index name must not contain path separators");
    }
    if !index
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return Some("index name contains invalid characters (allowed: a-z, A-Z, 0-9, _, -, .)");
    }
    None
}

/// Resolve an index name to its on-disk directory under `base`.
///
/// Refuses any name [`index_name_problem`] refuses. That is a purely lexical check, so it holds
/// for indexes that do not exist yet, the case where a traversal attempt would otherwise
/// create a directory outside the shard.
pub(crate) fn resolve_index_dir(base: &Path, index: &str) -> Result<PathBuf, StoreError> {
    if let Some(problem) = index_name_problem(index) {
        return Err(StoreError::InvalidIndexName(format!(
            "'{index}': {problem}"
        )));
    }
    Ok(index_directory(base, index))
}

/// Where `shard` keeps `index`, whose name [`index_name_problem`] has passed: a system index in
/// `_system/`, any other beside it.
pub fn index_directory(shard: &Path, index: &str) -> PathBuf {
    match index.strip_prefix(SYSTEM_PREFIX) {
        Some(name) => shard.join(SYSTEM_DIR).join(name),
        None => shard.join(index),
    }
}

/// Every directory in `shard` named as an index's is, with the index it would be: those directly
/// in the shard, and those in `_system/`. Whether an index is in it is the caller's to see.
pub fn index_directories(shard: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    let mut list = |dir: &Path, prefix: &str| -> std::io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Some(name) = entry.file_name().to_str()
                && directory_name_problem(name).is_none()
            {
                found.push((format!("{prefix}{name}"), entry.path()));
            }
        }
        Ok(())
    };
    list(shard, "")?;
    let system = shard.join(SYSTEM_DIR);
    if system.is_dir() {
        list(&system, "_")?;
    }
    Ok(found)
}

// ---- The shard's directory ---------------------------------------------------------------------

/// The single-file layout's shard file, while an upgrade splits it: renamed first, out of the
/// way of an index named `store.redb`.
const OLD_SHARD_FILE: &str = "_store.redb";

/// The single-file layout's directory of Tantivy indexes.
const OLD_INDICES_DIR: &str = "indices";

/// `indices/` while an upgrade moves the index directories out of it: renamed first, out of the
/// way of an index named `indices`.
const MIGRATING_DIR: &str = "_migrating";

/// An index's file while the upgrade copies it, in the index's directory.
const SPLIT_PART_FILE: &str = "store.redb.split";

/// In an index's directory while the index is being cleared: made before anything is deleted and
/// removed last, so a clear that failed or was stopped is finished before the index is next used.
/// No name of Tantivy's starts with `_`.
pub(crate) const CLEAR_MARKER: &str = "_clearing";

/// The cache the single-file layout's shard file is read with while it is split.
const SPLIT_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Rows copied into an index's new file per transaction during the split.
const SPLIT_BATCH_BYTES: usize = 64 * 1024 * 1024;

/// Upgrade a shard kept in the single-file layout to one file per index (ROADMAP F13), in place
/// and before the shard opens; a shard already upgraded is left as it is.
///
/// The single-file layout keeps every index's tables in `<shard>/store.redb`, and their Tantivy
/// indexes in `<shard>/indices/<index>/`. The upgrade:
///
/// 1. renames the file to `_store.redb`, then `indices/` to `_migrating/`, then each
///    `_migrating/<index>` to `<index>`, and removes `_migrating/`: each step one atomic rename
///    in the shard's directory, and each name it frees out of the way of an index of that name;
/// 2. records in a new registry which indexes the file holds, and the drop markers it keeps;
/// 3. splits the file: every index but the one with the most rows is copied into a file of its
///    own, row counts checked; then everything else is deleted from the file in one transaction
///    — the other indexes' tables and rows, the drop markers, tables of no index — and the file
///    is renamed into that index's directory. A shard of one index is only the rename; one of
///    none has its file deleted. The space the deleted tables held stays in the file, as pages
///    the index reuses for its own writes, until `cameodb compact`.
///
/// Run again after a stop at any point, it carries on: what a step finds already done, it skips.
/// Whether there was anything to upgrade. [`HybridStore::new`](crate::HybridStore::new) runs it
/// on every start; `cameodb migrate` runs it ahead of one.
pub fn upgrade_shard(shard: &Path, quick_repair: bool) -> Result<bool, StoreError> {
    let in_place_file = shard.join(crate::store::INDEX_STORE_FILE);
    let old_file = shard.join(OLD_SHARD_FILE);
    let indices = shard.join(OLD_INDICES_DIR);
    let migrating = shard.join(MIGRATING_DIR);
    // An index named `store.redb` has a directory of that name once upgraded, so only a
    // `store.redb` file is the old layout; for `indices/`, see [`is_old_indices_dir`].
    let old_layout = in_place_file.is_file()
        || old_file.exists()
        || migrating.exists()
        || is_old_indices_dir(&indices);
    if !old_layout {
        return Ok(false);
    }

    let started = std::time::Instant::now();
    println!(
        "Upgrading {} to one storage file per index",
        shard.display()
    );
    tracing::warn!(
        shard = %shard.display(),
        "Upgrading the shard to one storage file per index (ROADMAP F13)"
    );

    if in_place_file.is_file() {
        // The first step takes this file away, and the registry comes after it: with one, the
        // shard was upgraded already, and a 0.3 node has run on it since. What that node wrote
        // cannot be told from what the shard held before, and is not the shard's to discard.
        if shard.join(crate::registry::REGISTRY_FILE).is_file()
            && Registry::open(shard, quick_repair)?.is_recorded()?
        {
            return Err(upgrade_error(
                shard,
                "the shard was upgraded before, and a 0.3 node has started on it since: \
                 store.redb and indices/ hold only what that node wrote. Nothing was changed. \
                 Move both out of the shard's directory and start again to go on with the \
                 upgraded data",
            ));
        }
        if old_file.exists() {
            return Err(upgrade_error(
                shard,
                "both store.redb and _store.redb exist",
            ));
        }
        fs::rename(&in_place_file, &old_file)?;
        sync_dir(shard)?;
    }
    if is_old_indices_dir(&indices) {
        if migrating.exists() {
            return Err(upgrade_error(shard, "both indices/ and _migrating/ exist"));
        }
        fs::rename(&indices, &migrating)?;
        sync_dir(shard)?;
    }
    if migrating.is_dir() {
        for entry in fs::read_dir(&migrating)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name
                .to_str()
                .filter(|name| directory_name_problem(name).is_none())
            else {
                return Err(upgrade_error(
                    shard,
                    &format!(
                        "_migrating/{} is not a valid index name; move it out of the shard's \
                         directory and start again",
                        entry.file_name().to_string_lossy()
                    ),
                ));
            };
            let target = shard.join(name);
            if target.exists() {
                return Err(upgrade_error(
                    shard,
                    &format!("{name} exists both in _migrating/ and in the shard's directory"),
                ));
            }
            fs::rename(entry.path(), &target)?;
        }
        sync_dir(shard)?;
        fs::remove_dir(&migrating)?;
        sync_dir(shard)?;
    }
    if old_file.exists() {
        split_shard_file(shard, &old_file, quick_repair)?;
    }

    println!("Upgraded {} in {:.1?}", shard.display(), started.elapsed());
    tracing::warn!(
        shard = %shard.display(),
        elapsed_ms = started.elapsed().as_millis(),
        "Shard upgraded to one storage file per index"
    );
    Ok(true)
}

/// Whether `dir`, a shard's `indices/`, is the single-file layout's directory of indexes, rather
/// than the directory of an index named `indices`.
///
/// The old one holds directories only: `indices/store.redb/` in it is an index of that name. An
/// index's own holds its files, and has its Tantivy ones from the moment the upgrade moves it
/// here, before the split gives it a `store.redb`: an upgrade stopped in between finds it so.
fn is_old_indices_dir(dir: &Path) -> bool {
    dir.is_dir()
        && !["meta.json", ".managed.json", crate::store::INDEX_STORE_FILE]
            .iter()
            .any(|file| dir.join(file).is_file())
}

/// Whether the disk `shard` is on ignores case in file names, as macOS and Windows do by
/// default: asked of `file`, one of the shard's own files, by its name in capitals.
pub(crate) fn disk_ignores_case(shard: &Path, file: &str) -> bool {
    shard.join(file.to_ascii_uppercase()).exists()
}

fn upgrade_error(shard: &Path, what: &str) -> StoreError {
    StoreError::CorruptIndex(format!(
        "upgrading {} to one storage file per index: {what}",
        shard.display()
    ))
}

/// What the single-file layout's shard file holds: the live indexes, and the drop markers.
struct OldShardFile {
    live: Vec<String>,
    dropped: Vec<(String, u64)>,
    /// Tables that belong to no live index and are not one of the shared three.
    unclaimed: Vec<String>,
}

/// Read which indexes `db` holds. An index is live when its schema row says so, or when it has
/// a data or WAL table, or a directory in the shard, and no schema row at all: whatever the
/// file holds of an index is kept. A schema row recording a drop is a drop marker, and so is
/// each of `recorded` the file has no row for: what is left of such an index is a drop that did
/// not finish, not an index.
fn read_old_shard_file(
    shard: &Path,
    db: &Database,
    recorded: &[(String, u64)],
) -> Result<OldShardFile, StoreError> {
    use std::collections::{BTreeMap, BTreeSet};

    let ignores_case = disk_ignores_case(shard, OLD_SHARD_FILE);
    let txn = db.begin_read()?;
    let mut rows: BTreeMap<String, Option<u64>> = BTreeMap::new();
    match txn.open_table(crate::store::TABLE_SCHEMA) {
        Ok(table) => {
            for row in table.iter()? {
                let (name, bytes) = row?;
                let dropped = serde_json::from_slice::<IndexSchema>(bytes.value())
                    .ok()
                    .filter(|schema| schema.state == SchemaState::Dropped)
                    .map(|schema| schema.version);
                rows.insert(name.value().to_string(), dropped);
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(err) => return Err(err.into()),
    }
    for (name, version) in recorded {
        rows.entry(name.clone()).or_insert(Some(*version));
    }

    let mut live: BTreeSet<String> = rows
        .iter()
        .filter(|(_, dropped)| dropped.is_none())
        .map(|(name, _)| name.clone())
        .collect();
    let mut tables = Vec::new();
    for table in txn.list_tables()? {
        tables.push(table.name().to_string());
    }
    for name in &tables {
        if let Some(index) = name
            .strip_prefix("data_")
            .or_else(|| name.strip_prefix("wal_"))
            && !rows.contains_key(index)
        {
            live.insert(index.to_string());
        }
    }
    for entry in fs::read_dir(shard)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Some(name) = entry.file_name().to_str()
            && directory_name_problem(name).is_none()
            && !rows.contains_key(name)
            && !(ignores_case && rows.keys().any(|row| row.eq_ignore_ascii_case(name)))
        {
            live.insert(name.to_string());
        }
    }
    // Two such indexes had one Tantivy directory between them, and would have one file now.
    if ignores_case {
        let mut names: Vec<&String> = live.iter().collect();
        names.sort_by_key(|name| name.to_ascii_lowercase());
        if let Some(pair) = names
            .windows(2)
            .find(|pair| pair[0].eq_ignore_ascii_case(pair[1]))
        {
            return Err(upgrade_error(
                shard,
                &format!(
                    "the indexes '{}' and '{}' differ only in case, and this disk would keep \
                     both in one directory; drop one of them with the release this data came from",
                    pair[0], pair[1]
                ),
            ));
        }
    }
    for index in &live {
        if let Some(problem) = directory_name_problem(index) {
            return Err(upgrade_error(
                shard,
                &format!("the file holds an index named '{index}': {problem}"),
            ));
        }
    }

    let shared = [
        crate::store::TABLE_SCHEMA.name(),
        crate::store::TABLE_RECOVERY_META.name(),
        crate::doc_codec::TABLE_DOC_DICT.name(),
    ];
    let unclaimed = tables
        .into_iter()
        .filter(|name| !shared.contains(&name.as_str()))
        .filter(|name| {
            let index = name
                .strip_prefix("data_")
                .or_else(|| name.strip_prefix("wal_"));
            index.is_none_or(|index| !live.contains(index))
        })
        .collect();
    let dropped = rows
        .into_iter()
        .filter_map(|(name, dropped)| Some((name, dropped?)))
        .collect();
    Ok(OldShardFile {
        live: live.into_iter().collect(),
        dropped,
        unclaimed,
    })
}

/// Split the single-file layout's shard file at `old` into one file per index; see
/// [`upgrade_shard`].
fn split_shard_file(shard: &Path, old: &Path, quick_repair: bool) -> Result<(), StoreError> {
    let db = crate::store::open_redb_file(old, SPLIT_CACHE_BYTES, false)?;
    // The drops an earlier run recorded, before it was stopped. One stopped once it had taken
    // the drop markers out of the file finds them only here.
    let recorded = if shard.join(crate::registry::REGISTRY_FILE).is_file() {
        Registry::open(shard, quick_repair)?.markers()?
    } else {
        Vec::new()
    };
    let held = read_old_shard_file(shard, &db, &recorded)?;
    if !held.unclaimed.is_empty() {
        tracing::warn!(
            shard = %shard.display(),
            tables = ?held.unclaimed,
            "The shard file holds tables of no index; the upgrade does not keep them"
        );
    }

    // The registry first, so a stop from here on finds every index and marker recorded.
    let registry = Registry::open(shard, quick_repair)?;
    registry.register_all(&held.live, &held.dropped)?;

    let Some(keep) = largest(&db, &held.live)? else {
        drop(db);
        fs::remove_file(old)?;
        sync_dir(shard)?;
        return Ok(());
    };

    // Every other index is copied into a file of its own. One copied before a stop is skipped:
    // its file is renamed into place only once complete.
    for index in held.live.iter().filter(|index| **index != keep) {
        let dir = shard.join(index);
        let target = dir.join(crate::store::INDEX_STORE_FILE);
        if target.is_file() {
            continue;
        }
        fs::create_dir_all(&dir)?;
        let part = dir.join(SPLIT_PART_FILE);
        remove_if_present(&part)?;
        if let Err(err) = copy_index(&db, index, &part, quick_repair) {
            // A copy that failed, for lack of disk most likely, gives its space back; the
            // original is untouched, and the next run copies this index again.
            let _ = fs::remove_file(&part);
            return Err(err);
        }
        fs::rename(&part, &target)?;
        sync_dir(&dir)?;
    }

    // Then the file becomes `keep`'s: in one transaction, everything of every other index, the
    // drop markers and the tables of no index go, and what is `keep`'s stays as it was. A stop
    // after it finds a file holding one index, which this function moves.
    let txn = crate::store::begin_write_on(&db, quick_repair)?;
    {
        use redb::TableHandle;
        let present: Vec<redb::UntypedTableHandle> = txn.list_tables()?.collect();
        let shared = [
            crate::store::TABLE_SCHEMA.name(),
            crate::store::TABLE_RECOVERY_META.name(),
            crate::doc_codec::TABLE_DOC_DICT.name(),
        ];
        let mut has = Vec::new();
        for table in present {
            let name = table.name().to_string();
            let keeps = name
                .strip_prefix("data_")
                .or_else(|| name.strip_prefix("wal_"))
                .is_some_and(|index| index == keep);
            if shared.contains(&name.as_str()) {
                has.push(name);
            } else if !keeps {
                txn.delete_table(table)?;
            }
        }
        let has = |name: &str| has.iter().any(|p| p == name);
        // Only the tables the file has: opening one in a write transaction creates it.
        for table in [crate::store::TABLE_SCHEMA, crate::doc_codec::TABLE_DOC_DICT] {
            if has(table.name()) {
                txn.open_table(table)?
                    .retain(|name, _| name == keep.as_str())?;
            }
        }
        if has(crate::store::TABLE_RECOVERY_META.name()) {
            txn.open_table(crate::store::TABLE_RECOVERY_META)?
                .retain(|name, _| name == keep.as_str())?;
        }
    }
    txn.commit()?;
    drop(db);
    let dir = shard.join(&keep);
    fs::create_dir_all(&dir)?;
    let target = dir.join(crate::store::INDEX_STORE_FILE);
    if target.exists() {
        return Err(upgrade_error(
            shard,
            &format!("{keep}/store.redb exists beside the shard file it would replace"),
        ));
    }
    // A copy of it a run before this one began, when it was not the one to keep, if any.
    remove_if_present(&dir.join(SPLIT_PART_FILE))?;
    move_file(old, &target)?;
    sync_dir(shard)?;
    tracing::info!(
        shard = %shard.display(),
        indexes = held.live.len(),
        dropped = held.dropped.len(),
        "Shard file split into one file per index"
    );
    Ok(())
}

/// The index of `live` whose file the shard file becomes: the one with the most rows in its data
/// and WAL tables, so the most data stays where it is. A tie goes to the last name, so a run
/// after a stop picks the same one: the indexes copied out by then have no tables left in the
/// file, and count none. `None` when there is no live index.
fn largest(db: &Database, live: &[String]) -> Result<Option<String>, StoreError> {
    let txn = db.begin_read()?;
    let rows = |name: String| -> Result<u64, StoreError> {
        match txn.open_untyped_table(redb::TableDefinition::<&str, &[u8]>::new(&name)) {
            Ok(table) => Ok(redb::ReadableTableMetadata::len(&table)?),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(0),
            Err(err) => Err(err.into()),
        }
    };
    let mut best: Option<(u64, &String)> = None;
    for index in live {
        let n = rows(format!("data_{index}"))? + rows(format!("wal_{index}"))?;
        if best.is_none_or(|(most, _)| n >= most) {
            best = Some((n, index));
        }
    }
    Ok(best.map(|(_, index)| index.clone()))
}

/// Copy `index`'s tables and rows from the shard file `src` into a new file at `dest`, and check
/// each table's row count.
fn copy_index(
    src: &Database,
    index: &str,
    dest: &Path,
    quick_repair: bool,
) -> Result<(), StoreError> {
    let dst = crate::store::open_redb_file(dest, crate::store::TRANSIENT_CACHE_BYTES, true)?;
    let txn = src.begin_read()?;

    let data = format!("data_{index}");
    copy_table(
        &txn,
        &dst,
        TableDefinition::<&str, &[u8]>::new(&data),
        quick_repair,
    )?;
    let wal = format!("wal_{index}");
    copy_table(
        &txn,
        &dst,
        TableDefinition::<u64, &[u8]>::new(&wal),
        quick_repair,
    )?;

    // The index's rows of the three shared tables, in one transaction.
    let out = crate::store::begin_write_on(&dst, quick_repair)?;
    for def in [crate::store::TABLE_SCHEMA, crate::doc_codec::TABLE_DOC_DICT] {
        match txn.open_table(def) {
            Ok(table) => {
                if let Some(value) = table.get(index)? {
                    out.open_table(def)?.insert(index, value.value())?;
                }
            }
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(err) => return Err(err.into()),
        }
    }
    match txn.open_table(crate::store::TABLE_RECOVERY_META) {
        Ok(table) => {
            if let Some(value) = table.get(index)? {
                out.open_table(crate::store::TABLE_RECOVERY_META)?
                    .insert(index, value.value())?;
            }
        }
        Err(redb::TableError::TableDoesNotExist(_)) => {}
        Err(err) => return Err(err.into()),
    }
    out.commit()?;
    // Not compacted: measured on a 5.6 GB index, compaction took four times as long as the copy
    // and gave back 14 MB of disk. The rest of what it trims is the tail redb leaves when it
    // doubles a file, sparse on Linux and macOS, as in any file the node grows itself; `cameodb
    // compact` trims it.
    Ok(())
}

/// Copy table `def` from `src` into `dst` in batches, if `src` has it, and check the row count.
fn copy_table<K: Key + 'static, V: Value + 'static>(
    src: &redb::ReadTransaction,
    dst: &Database,
    def: TableDefinition<K, V>,
    quick_repair: bool,
) -> Result<(), StoreError> {
    let table = match src.open_table(def) {
        Ok(table) => table,
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let expected = table.len()?;
    let mut rows = table.iter()?;
    let mut copied = 0u64;
    loop {
        let txn = crate::store::begin_write_on(dst, quick_repair)?;
        let mut done = false;
        {
            // Opened even when there is nothing to copy, so an empty table is kept too.
            let mut out = txn.open_table(def)?;
            let mut bytes = 0;
            while bytes < SPLIT_BATCH_BYTES {
                let Some(row) = rows.next() else {
                    done = true;
                    break;
                };
                let (key, value) = row?;
                let (key, value) = (key.value(), value.value());
                bytes += K::as_bytes(&key).as_ref().len() + V::as_bytes(&value).as_ref().len();
                out.insert(key, value)?;
                copied += 1;
            }
        }
        txn.commit()?;
        if done {
            break;
        }
    }
    if copied != expected {
        return Err(StoreError::CorruptIndex(format!(
            "copying {}: {copied} rows of the {expected} it holds",
            def.name()
        )));
    }
    Ok(())
}

/// Move `from` to `to`: one rename on the same file system, or a copy, synced, then a delete
/// when `to` is on another one.
fn move_file(from: &Path, to: &Path) -> Result<(), StoreError> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            let part = to.with_file_name(SPLIT_PART_FILE);
            fs::copy(from, &part)?;
            fs::File::open(&part)?.sync_all()?;
            fs::rename(&part, to)?;
            if let Some(dir) = to.parent() {
                sync_dir(dir)?;
            }
            fs::remove_file(from)?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn remove_if_present(path: &Path) -> Result<(), StoreError> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Make the renames in directory `dir` durable. On Unix that is an fsync of the directory.
/// Windows cannot open a directory as a file, and NTFS journals the rename itself.
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> Result<(), StoreError> {
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn sync_dir(_dir: &Path) -> Result<(), StoreError> {
    Ok(())
}

/// Finish what a stop interrupted in a shard's directory, before the shard opens.
///
/// A directory of an index the registry does not list is a drop whose directory delete did not
/// finish, or a create that did not reach its registration — the caller was never told it
/// succeeded — and is deleted. Only a directory that looks like an index's is: one holding an
/// index file, a Tantivy index, or nothing; anything else is left, with a warning. A registry
/// that has [never recorded](Registry::is_recorded) what the shard holds lists nothing for that
/// reason alone: each directory holding an index file is taken as the index it is, rather than
/// deleted, and what was found is recorded, even when it is nothing.
pub(crate) fn settle_shard(shard: &Path, registry: &Registry) -> Result<(), StoreError> {
    let recorded = registry.is_recorded()?;
    let ignores_case = disk_ignores_case(shard, crate::registry::REGISTRY_FILE);
    let live: std::collections::HashSet<String> = registry.live_names()?.into_iter().collect();
    let mut adopted = Vec::new();
    for (name, dir) in index_directories(shard)? {
        if live.contains(&name)
            || (ignores_case && live.iter().any(|held| held.eq_ignore_ascii_case(&name)))
        {
            continue;
        }
        if !recorded && dir.join(crate::store::INDEX_STORE_FILE).exists() {
            adopted.push(name);
            continue;
        }
        if !looks_like_an_index(&dir)? {
            tracing::warn!(
                shard = %shard.display(),
                directory = %name,
                "A directory in the shard is no index this shard holds and does not look like \
                 one; it is left as it is"
            );
            continue;
        }
        tracing::warn!(
            shard = %shard.display(),
            index = %name,
            "Finishing an interrupted drop or create: deleting the directory of an index the \
             registry does not list"
        );
        fs::remove_dir_all(&dir)?;
    }
    if !adopted.is_empty() {
        tracing::warn!(
            shard = %shard.display(),
            indexes = ?adopted,
            "The shard had no registry; its index directories are registered as found"
        );
    }
    if !recorded {
        registry.register_all(&adopted, &[])?;
    }
    Ok(())
}

/// Whether the directory `dir` is what an index leaves: its file, a Tantivy index, or nothing.
fn looks_like_an_index(dir: &Path) -> Result<bool, StoreError> {
    Ok(dir.join(crate::store::INDEX_STORE_FILE).exists()
        || crate::store::unfinished(&dir.join(crate::store::INDEX_STORE_FILE)).exists()
        || dir.join("meta.json").exists()
        || dir.join(".managed.json").exists()
        || fs::read_dir(dir)?.next().is_none())
}

/// Delete what an earlier index left in `dir`, before a new one of its name is made there.
///
/// Only for an index the registry does not list. A drop is decided in the registry and its
/// directory deleted after, so a delete that failed part way leaves files behind that are
/// nobody's, and that the next start would remove. Made over them, the new index would open the
/// old one's file and serve its documents. A directory that does not look like an index's is
/// left as it is, as [`settle_shard`] leaves it.
pub(crate) fn clear_leftovers(dir: &Path) -> Result<(), StoreError> {
    if !dir.is_dir() || !looks_like_an_index(dir)? {
        return Ok(());
    }
    tracing::warn!(
        directory = %dir.display(),
        "Deleting what a drop that did not finish left of an index, before it is made again"
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}
