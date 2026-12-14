//! `cameodb migrate`: upgrade a node's data to the layout of this build, with the node stopped.
//!
//! A node does this itself on its first start with a new layout, one shard at a time and before
//! the shard opens (ROADMAP F13). This command does the same work ahead of that start, for an
//! operator who wants the upgrade done and seen before the node is back. It claims the data
//! directories the way the node does (`data_lock.rs`), so it refuses to run against a node that
//! holds them, and it is safe to stop and run again: the upgrade carries on where it was.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::config::{self, CameoDbConfig};

/// Run the subcommand. `args` is everything after `migrate`.
pub fn run(args: impl Iterator<Item = String>) -> Result<()> {
    const USAGE: &str = "\
cameodb migrate — upgrade the node's data to this build's layout, with the node stopped

Usage:
  cameodb migrate [-c <PATH>]

The node upgrades its data itself on its first start after an upgrade; this does it ahead
of that start. Run it with the node stopped: it claims the data directories as the node
does, and refuses while a node holds them.

From 0.3: each shard's one store.redb is split into a file per index, in the index's
directory, and the index directories move up out of indices/. A shard holding one index
is upgraded by renaming its file; one holding several copies each index into a file of its
own, so it needs free disk for the copies until the original is deleted.

Options:
  -c, --config <PATH>   The node's config file, for its data paths
  -h, --help            Show this message

Stopped part way, it can be run again, or the node started: the upgrade carries on.";

    let mut rest = Vec::new();
    for arg in args {
        if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            return Ok(());
        }
        rest.push(arg);
    }
    let overrides = config::CliOverrides::parse(rest)?;
    let config = CameoDbConfig::load_unvalidated(&overrides)?;

    // Only the directories that exist: a mistyped path is reported below as holding no shards,
    // not created.
    let existing: Vec<PathBuf> = config
        .storage
        .data_paths
        .iter()
        .filter(|p| p.is_dir())
        .cloned()
        .collect();
    let _data_lock = crate::data_lock::DataDirLock::acquire(&existing, "migrate")?;

    let shards = shard_dirs(&config);
    if shards.is_empty() {
        bail!(
            "no shards under {:?}: is this the data path the node runs with?",
            config.storage.data_paths
        );
    }

    let started = Instant::now();
    let mut upgraded = 0usize;
    for shard in &shards {
        if storage::upgrade_shard(shard, config.storage.quick_repair)
            .with_context(|| format!("upgrading {}", shard.display()))?
        {
            upgraded += 1;
        }
    }
    if upgraded == 0 {
        println!(
            "All {} shard(s) already have this build's layout; nothing to do",
            shards.len()
        );
    } else {
        println!(
            "Upgraded {upgraded} of {} shard(s) in {:.1?}",
            shards.len(),
            started.elapsed()
        );
    }
    Ok(())
}

/// The shard directories under the node's data paths, sorted: `shard-<uuid>`, as the node names
/// them.
fn shard_dirs(config: &CameoDbConfig) -> Vec<PathBuf> {
    let mut shards = Vec::new();
    for base in &config.storage.data_paths {
        let Ok(entries) = std::fs::read_dir(base) else {
            continue;
        };
        shards.extend(
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .and_then(|name| name.strip_prefix("shard-"))
                        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
                }),
        );
    }
    shards.sort();
    shards
}
