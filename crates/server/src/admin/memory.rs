//! Memory observability and admin operations.
//!
//! Contains:
//! - Process/Jemalloc memory stats types and platform-specific readers
//! - Admin message types (`GetAdminMemory`, `PurgeAdminMemory`, etc.)
//! - Report types (`AdminMemoryReport`, `AdminIndexCommitReport`, `AdminIndexMergeReport`, etc.)
//! - `Message` implementations on `NodeOrchestrator`
//! - Orchestrator helper methods for admin operations
//!
//! The one place `unsafe` is allowed (the workspace denies it): the macOS process reader calls
//! `proc_pidinfo`, and the jemalloc stats and purge call `mallctl`. Both are tested and working,
//! and the crates that would wrap them make the same calls inside.
#![allow(unsafe_code)]

#[cfg(target_os = "linux")]
use std::fs;

use kameo::message::{Context, Message};
use serde::{Deserialize, Serialize};

use crate::node::{NodeOrchestrator, OrchestratorError};

// ── Memory stat structs ──

/// Memory snapshot read from /proc/self/status (Linux-only; fields are None on other OSes).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessMemoryStats {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_size_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_rss_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_anon_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_file_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_shmem_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_data_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_swap_kb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u64>,
}

/// Jemalloc-native allocator statistics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JemallocStats {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allocated: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resident: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained: Option<u64>,
}

/// What one shard is holding open, against what it is allowed to hold.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShardOpenIndexes {
    pub shard_id: String,
    pub open: usize,
    /// This shard's share of the node-wide cap; `0` when uncapped.
    pub cap: usize,
}

/// The open-index set across the node — the extent `limits.max_open_indexes` bounds.
///
/// Reported per shard as well as summed, because a node evicting hard on one shard while
/// another sits idle has a routing problem rather than a capacity one, and the sum is exactly
/// what hides that.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenIndexStats {
    pub open: usize,
    pub cap: usize,
    pub per_shard: Vec<ShardOpenIndexes>,
}

/// Report returned by GET /_admin/memory and POST /_admin/memory/purge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminMemoryReport {
    pub process: ProcessMemoryStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_after_purge: Option<ProcessMemoryStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jemalloc: Option<JemallocStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purge_result: Option<i32>,
    /// Open indexes, per shard and in total. The one number here that a caller can move.
    pub indexes: OpenIndexStats,
}

// ── Index admin report structs ──

/// Per-shard error detail for index admin operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShardError {
    pub shard_id: String,
    pub error: String,
}

/// Report returned by POST /_admin/index/{index}/commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminIndexCommitReport {
    pub index: String,
    pub shards_total: usize,
    pub shards_committed: usize,
    pub errors: Vec<ShardError>,
}

/// Report returned by POST /_admin/index/{index}/merge: what was started, not what finished.
///
/// A merge of large segments runs for minutes, so the request returns once every shard has
/// started its own, and each shard logs "Merge complete" with the size it ended at.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminIndexMergeReport {
    pub index: String,
    pub shards_total: usize,
    /// Shards whose segments are now merging into one.
    pub shards_merging: usize,
    /// Shards with nothing to merge: already one segment with no deletes, or no such index.
    pub shards_unchanged: usize,
    /// Segments being merged, across the shards merging.
    pub segments: usize,
    /// Documents the merged segments will hold.
    pub live_docs: u64,
    /// Deleted documents the merges drop.
    pub deleted_docs: u64,
    /// The merging shards' Tantivy files before the merge, in bytes.
    pub bytes_before: u64,
    pub errors: Vec<ShardError>,
}

/// Report returned by POST /_admin/index/{index}/evict_writer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminIndexEvictWriterReport {
    pub index: String,
    pub shards_total: usize,
    pub writers_evicted: usize,
    pub writers_missing: usize,
    pub errors: Vec<ShardError>,
}

// ── Admin message types ──

#[derive(Debug, Clone)]
pub struct GetAdminMemory;

#[derive(Debug, Clone)]
pub struct PurgeAdminMemory {
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct CommitAdminIndex {
    pub index: String,
}

#[derive(Debug, Clone)]
pub struct EvictAdminIndexWriter {
    pub index: String,
}

#[derive(Debug, Clone)]
pub struct MergeAdminIndex {
    pub index: String,
}

// ── Platform-specific memory readers ──

#[cfg(target_os = "linux")]
fn read_process_memory_stats() -> ProcessMemoryStats {
    let mut stats = ProcessMemoryStats::default();
    let Ok(contents) = fs::read_to_string("/proc/self/status") else {
        return stats;
    };
    for line in contents.lines() {
        let parse = |l: &str| -> Option<u64> { l.split_whitespace().nth(1)?.parse().ok() };
        if line.starts_with("VmSize:") {
            stats.vm_size_kb = parse(line);
        } else if line.starts_with("VmRSS:") {
            stats.vm_rss_kb = parse(line);
        } else if line.starts_with("RssAnon:") {
            stats.rss_anon_kb = parse(line);
        } else if line.starts_with("RssFile:") {
            stats.rss_file_kb = parse(line);
        } else if line.starts_with("RssShmem:") {
            stats.rss_shmem_kb = parse(line);
        } else if line.starts_with("VmData:") {
            stats.vm_data_kb = parse(line);
        } else if line.starts_with("VmSwap:") {
            stats.vm_swap_kb = parse(line);
        } else if line.starts_with("Threads:") {
            stats.threads = parse(line);
        }
    }
    stats
}

#[cfg(target_os = "macos")]
fn read_process_memory_stats() -> ProcessMemoryStats {
    let mut stats = ProcessMemoryStats::default();
    unsafe {
        let pid = std::process::id() as i32;
        let mut info: libc::proc_taskinfo = std::mem::zeroed();
        let size = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            &mut info as *mut _ as *mut libc::c_void,
            std::mem::size_of::<libc::proc_taskinfo>() as i32,
        );
        if size == std::mem::size_of::<libc::proc_taskinfo>() as i32 {
            stats.vm_rss_kb = Some(info.pti_resident_size / 1024);
            stats.vm_size_kb = Some(info.pti_virtual_size / 1024);
            stats.threads = Some(info.pti_threadnum as u64);
        } else {
            tracing::warn!("proc_pidinfo(PROC_PIDTASKINFO) failed, size={}", size);
        }
    }
    stats
}

#[cfg(target_os = "windows")]
fn read_process_memory_stats() -> ProcessMemoryStats {
    let mut stats = ProcessMemoryStats::default();
    let pid = std::process::id();
    let output = match std::process::Command::new("wmic")
        .args([
            "process",
            "where",
            &format!("ProcessId={}", pid),
            "get",
            "VirtualSize,WorkingSetSize,ThreadCount",
            "/format:list",
        ])
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!("wmic command failed: {}", e);
            return stats;
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Ok(num) = value.trim().parse::<u64>() else {
            continue;
        };
        match key.trim() {
            "VirtualSize" => stats.vm_size_kb = Some(num / 1024),
            "WorkingSetSize" => stats.vm_rss_kb = Some(num / 1024),
            "ThreadCount" => stats.threads = Some(num),
            _ => {}
        }
    }
    stats
}

/// `arena.<i>.purge` returns every unused dirty page to the OS now; `arena.<i>.decay` returns
/// only the pages `dirty_decay_ms` / `muzzy_decay_ms` have aged out. `4096` is jemalloc's
/// `MALLCTL_ARENAS_ALL` (jemalloc_macros.h), the index meaning every arena, which
/// tikv-jemalloc-sys does not export. jemalloc 4 used `UINT_MAX` there; 5.x reads that as an
/// arena past `narenas` and answers `ENOENT`, so neither purge ever ran.
#[cfg(target_os = "linux")]
fn call_memory_purge(force: bool) -> i32 {
    let name: &std::ffi::CStr = if force {
        c"arena.4096.purge"
    } else {
        c"arena.4096.decay"
    };
    unsafe {
        tikv_jemalloc_sys::mallctl(
            name.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    }
}

#[cfg(target_os = "linux")]
fn read_jemalloc_stats() -> JemallocStats {
    let mut stats = JemallocStats::default();

    // Advance epoch to refresh cached statistics before reading.
    let mut epoch: u64 = 1;
    let mut epoch_sz = std::mem::size_of::<u64>();
    let epoch_ret = unsafe {
        tikv_jemalloc_sys::mallctl(
            c"epoch".as_ptr(),
            (&mut epoch as *mut u64).cast(),
            &mut epoch_sz,
            std::ptr::null_mut(),
            0,
        )
    };
    if epoch_ret != 0 {
        tracing::warn!("jemalloc epoch refresh failed with code {}", epoch_ret);
    }

    let read_u64 = |name: &std::ffi::CStr| -> Option<u64> {
        let mut value: u64 = 0;
        let mut sz = std::mem::size_of::<u64>();
        let ret = unsafe {
            tikv_jemalloc_sys::mallctl(
                name.as_ptr(),
                (&mut value as *mut u64).cast(),
                &mut sz,
                std::ptr::null_mut(),
                0,
            )
        };
        if ret == 0 {
            Some(value)
        } else {
            tracing::warn!(
                "jemalloc mallctl '{}' failed with code {} (errno {})",
                name.to_string_lossy(),
                ret,
                ret
            );
            None
        }
    };

    stats.allocated = read_u64(c"stats.allocated");
    stats.active = read_u64(c"stats.active");
    stats.resident = read_u64(c"stats.resident");
    stats.metadata = read_u64(c"stats.metadata");
    stats.retained = read_u64(c"stats.retained");

    stats
}

// ── Message implementations on NodeOrchestrator ──

impl Message<GetAdminMemory> for NodeOrchestrator {
    type Reply = Result<AdminMemoryReport, OrchestratorError>;

    async fn handle(
        &mut self,
        _msg: GetAdminMemory,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut report = tokio::task::spawn_blocking(|| {
            #[cfg(target_os = "linux")]
            let jemalloc = Some(read_jemalloc_stats());
            #[cfg(not(target_os = "linux"))]
            let jemalloc = None;

            AdminMemoryReport {
                process: read_process_memory_stats(),
                process_after_purge: None,
                jemalloc,
                purge_result: None,
                indexes: OpenIndexStats::default(),
            }
        })
        .await
        .map_err(|e| OrchestratorError::Io(std::io::Error::other(e.to_string())))?;

        report.indexes = self.open_index_stats();
        Ok(report)
    }
}

impl Message<PurgeAdminMemory> for NodeOrchestrator {
    type Reply = Result<AdminMemoryReport, OrchestratorError>;

    async fn handle(
        &mut self,
        msg: PurgeAdminMemory,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        #[allow(unused_variables)]
        let force = msg.force;
        let mut report = tokio::task::spawn_blocking(move || {
            let process = read_process_memory_stats();
            #[cfg(target_os = "linux")]
            let purge_result = Some(call_memory_purge(force));
            #[cfg(not(target_os = "linux"))]
            let purge_result = None;
            let process_after_purge = read_process_memory_stats();

            #[cfg(target_os = "linux")]
            let jemalloc = Some(read_jemalloc_stats());
            #[cfg(not(target_os = "linux"))]
            let jemalloc = None;

            AdminMemoryReport {
                process,
                process_after_purge: Some(process_after_purge),
                jemalloc,
                purge_result,
                indexes: OpenIndexStats::default(),
            }
        })
        .await
        .map_err(|e| OrchestratorError::Io(std::io::Error::other(e.to_string())))?;

        report.indexes = self.open_index_stats();
        Ok(report)
    }
}

impl Message<CommitAdminIndex> for NodeOrchestrator {
    type Reply = Result<AdminIndexCommitReport, OrchestratorError>;

    async fn handle(
        &mut self,
        msg: CommitAdminIndex,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.orch_admin_commit_index(msg.index).await
    }
}

impl Message<MergeAdminIndex> for NodeOrchestrator {
    type Reply = Result<AdminIndexMergeReport, OrchestratorError>;

    async fn handle(
        &mut self,
        msg: MergeAdminIndex,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.orch_admin_merge_index(msg.index).await
    }
}

impl Message<EvictAdminIndexWriter> for NodeOrchestrator {
    type Reply = Result<AdminIndexEvictWriterReport, OrchestratorError>;

    async fn handle(
        &mut self,
        msg: EvictAdminIndexWriter,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.orch_admin_evict_index_writer(msg.index).await
    }
}

// ── NodeOrchestrator helper methods for admin operations ──

impl NodeOrchestrator {
    /// The open-index set, read straight off each shard's store.
    ///
    /// No channel: the count is the length of a `DashMap`, so asking the writer thread for it
    /// would queue an observation behind whatever writes are in flight — and the moment an
    /// operator most wants this number is the moment that queue is longest.
    fn open_index_stats(&self) -> OpenIndexStats {
        let mut stats = OpenIndexStats::default();
        for (shard_id, shard) in &self.shards {
            let (open, cap) = shard.open_index_counts();
            stats.open += open;
            stats.cap += cap;
            stats.per_shard.push(ShardOpenIndexes {
                shard_id: shard_id.to_string(),
                open,
                cap,
            });
        }
        stats
    }

    pub(crate) async fn orch_admin_commit_index(
        &self,
        index: String,
    ) -> Result<AdminIndexCommitReport, OrchestratorError> {
        let mut committed = 0usize;
        let mut errors: Vec<ShardError> = Vec::new();
        for (shard_id, shard) in &self.shards {
            match shard.admin_commit_via_channel(index.clone()).await {
                Ok(()) => committed += 1,
                Err(e) => errors.push(ShardError {
                    shard_id: shard_id.to_string(),
                    error: e.to_string(),
                }),
            }
        }
        Ok(AdminIndexCommitReport {
            index,
            shards_total: self.shards.len(),
            shards_committed: committed,
            errors,
        })
    }

    pub(crate) async fn orch_admin_merge_index(
        &self,
        index: String,
    ) -> Result<AdminIndexMergeReport, OrchestratorError> {
        let mut report = AdminIndexMergeReport {
            index,
            shards_total: self.shards.len(),
            shards_merging: 0,
            shards_unchanged: 0,
            segments: 0,
            live_docs: 0,
            deleted_docs: 0,
            bytes_before: 0,
            errors: Vec::new(),
        };
        for (shard_id, shard) in &self.shards {
            match shard.admin_merge_via_channel(report.index.clone()).await {
                Ok(Some(started)) => {
                    report.shards_merging += 1;
                    report.segments += started.segments;
                    report.live_docs += started.live_docs;
                    report.deleted_docs += started.deleted_docs;
                    report.bytes_before += started.bytes_before;
                }
                Ok(None) => report.shards_unchanged += 1,
                Err(e) => report.errors.push(ShardError {
                    shard_id: shard_id.to_string(),
                    error: e.to_string(),
                }),
            }
        }
        Ok(report)
    }

    pub(crate) async fn orch_admin_evict_index_writer(
        &self,
        index: String,
    ) -> Result<AdminIndexEvictWriterReport, OrchestratorError> {
        let mut evicted = 0usize;
        let mut missing = 0usize;
        let mut errors: Vec<ShardError> = Vec::new();
        for (shard_id, shard) in &self.shards {
            match shard.admin_evict_writer_via_channel(index.clone()).await {
                Ok(true) => evicted += 1,
                Ok(false) => missing += 1,
                Err(e) => errors.push(ShardError {
                    shard_id: shard_id.to_string(),
                    error: e.to_string(),
                }),
            }
        }
        Ok(AdminIndexEvictWriterReport {
            index,
            shards_total: self.shards.len(),
            writers_evicted: evicted,
            writers_missing: missing,
            errors,
        })
    }
}
