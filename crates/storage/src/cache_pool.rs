//! How a shard's redb cache is shared out among the index files it holds open (ROADMAP F13,
//! *The redb cache budget*).
//!
//! The node's pool is divided equally among its shards, since an index's documents are spread
//! over every shard, and each shard shares out its own part here. A file's share grows with the
//! square root of its size, so a large index gets more than a small one without taking all of
//! it. redb fixes a cache's size when a file opens; the share is taken then, and taken again by
//! closing and reopening the file once it could be twice what it is
//! (`HybridStore::grow_index_cache`).
//!
//! **A very large file needs more than its square root.** With `quick_repair`, each commit
//! replaces redb's record of the file's free pages, 128 KB for each GB of file. redb reads the
//! old one to free its pages, and builds the new one in the write buffer, which is half of the
//! cache. Measured on files of 32, 64 and 128 GB: with a cache four times the record a commit
//! reads nothing and writes the record once; at twice it reads some 2 MB; at the record's own
//! size or less it reads the record two to three times over and writes it as often, for a single
//! row too. In a node, a shard of 1.3 TB given 256 MB read 189 MB for a batch of 4 MB, and 4 MB
//! once given 600.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const MIB: u64 = 1024 * 1024;
/// The least a file is given: below this redb's cache holds little more than a tree's upper pages.
const MIN_FLOOR: u64 = MIB;
/// The most one file is given for its rows, the largest size measured.
const MAX_GRANT: u64 = 256 * MIB;
/// The bytes of file for one byte of redb's record of its free pages: 128 KB for each GB.
const FILE_BYTES_PER_RECORD_BYTE: u64 = 8192;
/// A file is reopened only for a cache this many times its own: with a square root, four times
/// the data, so an index loaded from nothing to 10 GB is reopened a handful of times.
const GROWTH_FACTOR: u64 = 2;

/// One shard's part of the node's redb cache.
pub(crate) struct CachePool {
    bytes: u64,
    /// The files the shard can hold open at once, each of which is kept its floor.
    slots: u64,
    /// Whether each commit writes the record of the file's free pages (`quick_repair`).
    records_free_pages: bool,
    granted: Mutex<Granted>,
    /// Moves when a share is given back: a file that found the pool short may now have more.
    returns: AtomicU64,
}

#[derive(Default)]
struct Granted {
    bytes: u64,
    files: u64,
}

/// A file's share of the pool, given back when it is dropped. Held beside the file.
pub(crate) struct CacheGrant {
    pool: Arc<CachePool>,
    bytes: u64,
}

impl CachePool {
    /// A pool of `bytes` for a shard that opens at most `slots` files.
    pub(crate) fn new(bytes: u64, slots: usize, records_free_pages: bool) -> Arc<Self> {
        Arc::new(Self {
            bytes,
            slots: (slots as u64).max(1),
            records_free_pages,
            granted: Mutex::default(),
            returns: AtomicU64::new(0),
        })
    }

    /// An equal share.
    fn base(&self) -> u64 {
        self.bytes / self.slots
    }

    fn floor(&self) -> u64 {
        (self.base() / 4).max(MIN_FLOOR)
    }

    /// The size of redb's record of the free pages of a file of `size` bytes, which each commit
    /// writes whole; `0` where none does.
    pub(crate) fn free_page_record(&self, size: u64) -> u64 {
        if self.records_free_pages {
            size / FILE_BYTES_PER_RECORD_BYTE
        } else {
            0
        }
    }

    /// What a file of `size` bytes is given while the pool has it: the square root of its size
    /// times the equal share, and an equal share at least, since an index about to be loaded is
    /// small and its first batches need the write buffer; and four times its free-page record. At
    /// most half the pool, so that the first large index opened leaves room for a second, but for
    /// twice the record, below which every commit reads it back.
    fn target(&self, size: u64) -> u64 {
        let record = self.free_page_record(size);
        let rows = ((size as f64 * self.base() as f64).sqrt() as u64).max(self.base());
        let wanted = rows.min(MAX_GRANT).max(4 * record);
        let most = (self.bytes / 2).max(2 * record);
        wanted.min(most).max(self.floor())
    }

    /// The target, less what the pool cannot spare: every file not yet open is kept its floor.
    /// So a file always finds its floor free, and the shares of the files within `slots` never
    /// add up to more than the pool. One admitted past `slots` gets the floor.
    fn share(&self, granted: &Granted, size: u64) -> u64 {
        let reserved = self.floor() * self.slots.saturating_sub(granted.files + 1);
        let spare = self.bytes.saturating_sub(granted.bytes + reserved);
        self.target(size).min(spare).max(self.floor())
    }

    /// The share of a file of `size` bytes about to be opened; a new one's size is `0`.
    pub(crate) fn grant(self: &Arc<Self>, size: u64) -> CacheGrant {
        let mut granted = self.lock();
        let bytes = self.share(&granted, size);
        granted.bytes += bytes;
        granted.files += 1;
        CacheGrant {
            pool: Arc::clone(self),
            bytes,
        }
    }

    /// Whether the file holding `current` would be given enough more, at `size` bytes, to be
    /// worth reopening. Only ever more: a cache is a limit, and one larger than its file is not
    /// filled.
    pub(crate) fn worth_growing(&self, current: u64, size: u64) -> bool {
        // The common answer, without the lock.
        if self.target(size) < current.saturating_mul(GROWTH_FACTOR) {
            return false;
        }
        let granted = self.lock();
        let others = Granted {
            bytes: granted.bytes.saturating_sub(current),
            files: granted.files.saturating_sub(1),
        };
        self.share(&others, size) >= current.saturating_mul(GROWTH_FACTOR)
    }

    /// Moves each time a share is given back.
    pub(crate) fn returns(&self) -> u64 {
        self.returns.load(Ordering::Acquire)
    }

    /// The pool's size and an equal share of it, for the log.
    pub(crate) fn describe(&self) -> (u64, u64) {
        (self.bytes, self.base())
    }

    #[cfg(test)]
    pub(crate) fn granted_bytes(&self) -> u64 {
        self.lock().bytes
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Granted> {
        self.granted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl CacheGrant {
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for CacheGrant {
    fn drop(&mut self) {
        {
            let mut granted = self.pool.lock();
            granted.bytes = granted.bytes.saturating_sub(self.bytes);
            granted.files = granted.files.saturating_sub(1);
        }
        self.pool.returns.fetch_add(1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * MIB;

    /// A shard of the default node: 409 MB over four shards, 32 openings over four shards.
    fn default_shard() -> Arc<CachePool> {
        CachePool::new(409 * MIB / 4, 8, true)
    }

    #[test]
    fn a_share_follows_the_square_root_of_the_file() {
        let pool = CachePool::new(2048 * MIB, 32, true);
        let share = |size| pool.grant(size).bytes();
        assert_eq!(share(64 * MIB), 64 * MIB);
        assert_eq!(
            share(256 * MIB),
            128 * MIB,
            "four times the data, twice the cache"
        );
        assert_eq!(share(0), 64 * MIB, "and at least an equal share");
        assert_eq!(
            share(100 * GIB),
            256 * MIB,
            "nor above the largest measured"
        );
    }

    /// Whatever opens, in whatever order, the shares of the files open at once fit in the pool,
    /// and none is below its floor.
    #[test]
    fn the_shares_never_add_up_to_more_than_the_pool() {
        for first in [0, MIB, GIB, 100 * GIB] {
            let pool = default_shard();
            let mut open = vec![pool.grant(first)];
            for i in 1..8u64 {
                open.push(pool.grant(GIB >> (i % 4 * 3)));
                assert!(pool.granted_bytes() <= pool.bytes, "{first}, {i} open");
            }
            assert!(open.iter().all(|grant| grant.bytes() >= pool.floor()));
            drop(open);
            assert_eq!(pool.granted_bytes(), 0, "all of it given back");
        }
    }

    /// An index of 10 TB over 16 shards, on a node with a limit of 96,000 MB, and on smaller ones.
    #[test]
    fn a_very_large_file_can_hold_its_free_page_record() {
        let size = 640 * GIB;
        let share = |pool_mib: u64, quick_repair| {
            let pool = CachePool::new(pool_mib * MIB, 2, quick_repair);
            assert_eq!(
                pool.free_page_record(size),
                if quick_repair { 80 * MIB } else { 0 }
            );
            pool.grant(size).bytes() / MIB
        };
        assert_eq!(share(1200, true), 320, "four times the record");
        assert_eq!(share(1200, false), 256, "no commit writes one");
        assert_eq!(share(400, true), 200, "half the pool");
        assert_eq!(
            share(200, true),
            160,
            "more than half, for twice the record"
        );
        assert_eq!(share(100, true), 87, "all but another file's floor");
    }

    #[test]
    fn one_large_index_leaves_room_for_a_second() {
        let pool = default_shard();
        let first = pool.grant(10 * GIB);
        let second = pool.grant(10 * GIB);
        assert_eq!(first.bytes(), pool.bytes / 2);
        assert!(second.bytes() > 2 * pool.base(), "{}", second.bytes());
    }

    #[test]
    fn a_file_grows_at_four_times_the_data_and_only_into_what_is_free() {
        let pool = default_shard();
        let base = pool.base();
        let grant = pool.grant(base);
        assert!(!pool.worth_growing(grant.bytes(), base * 3));
        assert!(pool.worth_growing(grant.bytes(), base * 4 + MIB));

        let others = [pool.grant(10 * GIB), pool.grant(10 * GIB)];
        assert!(!pool.worth_growing(grant.bytes(), GIB), "nothing to spare");
        let before = pool.returns();
        drop(others);
        assert_ne!(pool.returns(), before, "what tells the file to look again");
        assert!(pool.worth_growing(grant.bytes(), GIB));
    }

    /// An index admitted past the cap gets its floor, and a pool too small for its files gives
    /// each the least redb is run with.
    #[test]
    fn past_the_cap_or_the_pool_a_file_gets_the_floor() {
        let pool = CachePool::new(8 * MIB, 2, true);
        let _open = [pool.grant(GIB), pool.grant(GIB)];
        assert_eq!(pool.grant(GIB).bytes(), pool.floor());
        assert_eq!(CachePool::new(0, 0, true).grant(GIB).bytes(), MIN_FLOOR);
    }
}
