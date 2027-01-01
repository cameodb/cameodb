//! The process's limit on open files, raised at startup to what the system allows.
//!
//! Every index keeps files open in each shard — its `store.redb` and its Tantivy segments — so a
//! node holds 14 to 25 per index at four shards, and each connection takes one more. The limit a
//! process starts under is made for small programs: 256 on macOS, where launchd gives it to every
//! service and the tenth index already failed with "Too many open files"; 1,024 under systemd and
//! in most shells. That is the soft limit, which a process may raise itself up to the hard one.
//! Windows has no such limit on files opened as the node opens them.

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// The most asked for, where the hard limit is higher or there is none. macOS accepts and reports
/// it, and still stops a process at `kern.maxfilesperproc`, 92,160 on the Mac this was written on.
const MOST: u64 = 1 << 20;

/// Under this a node is told at startup that it has room for few indexes.
const FEW: u64 = 4096;

/// Raise the soft limit as far as the hard one allows, up to [`MOST`]. A limit that cannot be
/// raised stays as it was: [`report`] says what the node has.
pub fn raise() {
    let limit = getrlimit(Resource::Nofile);
    if let Some(current) = raised(limit) {
        let _ = setrlimit(
            Resource::Nofile,
            Rlimit {
                current: Some(current),
                maximum: limit.maximum,
            },
        );
    }
}

/// The soft limit to set, or `None` when what is there is as high already. `None` inside a
/// limit is no limit.
fn raised(limit: Rlimit) -> Option<u64> {
    let most = limit.maximum.map_or(MOST, |hard| hard.min(MOST));
    limit.current.filter(|current| *current < most)?;
    Some(most)
}

/// Log the limit the node runs under.
pub fn report() {
    match getrlimit(Resource::Nofile).current {
        Some(limit) if limit < FEW => tracing::warn!(
            limit,
            "The node may open few files: each index keeps up to 25 open at four shards, and \
             writes fail once the limit is reached. Raise the hard limit it is started under \
             (LimitNOFILE in systemd, --ulimit nofile in Docker)"
        ),
        Some(limit) => tracing::info!(limit, "Open files limit"),
        None => tracing::info!("No limit on open files"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(current: Option<u64>, maximum: Option<u64>) -> Option<u64> {
        raised(Rlimit { current, maximum })
    }

    #[test]
    fn the_soft_limit_goes_up_to_the_hard_one_and_never_down() {
        // launchd, systemd, a container with a low hard limit.
        assert_eq!(limit(Some(256), None), Some(MOST));
        assert_eq!(limit(Some(1024), Some(524_288)), Some(524_288));
        assert_eq!(limit(Some(1024), Some(4096)), Some(4096));
        // Nothing to raise.
        assert_eq!(limit(Some(4096), Some(4096)), None);
        assert_eq!(limit(Some(MOST * 2), None), None);
        assert_eq!(limit(None, None), None);
    }

    #[test]
    fn the_system_takes_the_raised_limit() {
        let before = getrlimit(Resource::Nofile);
        raise();
        let after = getrlimit(Resource::Nofile);
        assert_eq!(after.maximum, before.maximum);
        if let Some(asked) = raised(before) {
            let (before, after) = (before.current.unwrap(), after.current.unwrap());
            assert!(after > before && after <= asked, "{before} -> {after}");
        }
    }
}
