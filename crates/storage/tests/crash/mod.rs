//! What a process that ends without closing its files leaves on disk, on every system.
//!
//! The files are written by a second process, this test binary running the same test again, which
//! ends in the middle of it. A copy of the files taken while a store has them open shows the same,
//! and Windows locks an open redb file against reading.

use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

/// Set for the second process: the directory it writes to.
const DIR: &str = "CAMEODB_TEST_CRASH_DIR";

/// What the second process exits with. Not 0, which a test name that matches nothing exits with,
/// and not 101, which a failed test does.
const ENDED: i32 = 86;

/// The directory `write` was given, as a process that ended right after `write` leaves it. What
/// `write` returns is still open then.
///
/// `test` is the full name of the test that calls this, which calls it once and before anything
/// else: the second process runs that test again and gets no further than this.
pub fn crashed<T>(test: &str, write: impl FnOnce(&Path) -> T) -> TempDir {
    if let Some(dir) = std::env::var_os(DIR) {
        let _open = write(Path::new(&dir));
        // Ends the process here, and drops nothing.
        std::process::exit(ENDED);
    }
    let dir = TempDir::new().expect("temp dir");
    let output = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", test, "--nocapture"])
        .env(DIR, dir.path())
        .output()
        .expect("run the test in a second process");
    assert_eq!(
        output.status.code(),
        Some(ENDED),
        "{test}, in the second process:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    dir
}
