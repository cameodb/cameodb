//! Shared helpers for the server integration tests.
//!
//! These live in a `tests/common/mod.rs` module so every integration-test binary can include
//! them without introducing a new crate. Each binary compiles its own copy, which is fine: the
//! helpers are tiny and the synchronization uses an OS-level file lock, not in-process state.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::time::{Duration, Instant};

/// Ports handed out here, all below every OS's ephemeral range (macOS and Windows start at
/// 49152, Linux at 32768).
const PORT_RANGE: std::ops::Range<u16> = 20000..32000;

/// Reserve a port for a node this test is about to spawn.
///
/// The port is free when this returns, but the node binds it only once it has started, which
/// under load takes seconds. A port taken with `bind(0)` comes from the ephemeral range, the
/// same pool every outbound connection draws from, and the tests around this one open
/// thousands of those: one of them landed on a reserved port and the node exited with
/// "Address already in use" (seen under a saturated CPU). Below the ephemeral range nothing
/// is handed out implicitly, so only another listener can collide, and the bind below skips
/// any port one already holds.
///
/// Within a binary a counter keeps concurrent tests apart; between binaries the start depends on
/// the process id and the cross-process file lock serializes the bind check. Binaries run side by
/// side have ids close to each other, so the ids are spread: any two less than 50 apart start more
/// than 170 ports from each other. Started one id apart, each took the ports the other had reserved
/// and not bound yet, and a test talked to another test's node.
pub fn reserve_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);

    #[cfg(unix)]
    let _lock = PortLock::acquire();

    let span = PORT_RANGE.end - PORT_RANGE.start;
    let base = (u64::from(std::process::id()) * 7417 % u64::from(span)) as u16;
    for _ in 0..span {
        let offset = (base + NEXT.fetch_add(1, Ordering::Relaxed) % span) % span;
        let port = PORT_RANGE.start + offset;
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port in {PORT_RANGE:?}");
}

#[cfg(unix)]
struct PortLock(std::fs::File);

#[cfg(unix)]
impl PortLock {
    fn acquire() -> Self {
        let path = std::env::temp_dir().join("cameodb_test_port.lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("open port reservation lock file");
        file.lock().expect("acquire port reservation lock");
        Self(file)
    }
}

#[cfg(unix)]
impl Drop for PortLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// How many ports a node is offered before its start is given up.
const START_ATTEMPTS: usize = 5;

/// Start a node on a port of its own and wait until it answers health.
///
/// `command(port)` writes the node's config for `port` and returns the command that runs it;
/// its stderr is taken here and passed through. [`reserve_port`] leaves a gap between finding a
/// port free and the node binding it, and below the ephemeral range only another listener can
/// fill it — but any application may listen there, and under load the gap is seconds long. The
/// node then exits with "Address already in use": that exit, and no other, is retried on a new
/// port. A node that exits for any other reason, or never answers, fails the test as before.
#[allow(dead_code)] // not every test binary starts its nodes through this
pub async fn start_node(mut command: impl FnMut(u16) -> Command) -> (u16, Child) {
    for _ in 0..START_ATTEMPTS {
        let port = reserve_port();
        let mut child = command(port)
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn cameodb");

        let port_taken = Arc::new(AtomicBool::new(false));
        let stderr = child.stderr.take().expect("piped stderr");
        let forwarder = {
            let port_taken = Arc::clone(&port_taken);
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    // The message on Unix; Windows says it as WSAEADDRINUSE's number.
                    if line.contains("Address already in use") || line.contains("os error 10048") {
                        port_taken.store(true, Ordering::Relaxed);
                    }
                    let _ = writeln!(std::io::stderr(), "{line}");
                }
            })
        };

        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if answers_health(port).await {
                return (port, child);
            }
            if let Some(status) = child.try_wait().expect("poll node") {
                // Its stderr is read to the end, so the flag has seen every line.
                let _ = forwarder.join();
                if port_taken.load(Ordering::Relaxed) {
                    break;
                }
                panic!("node on port {port} exited before it became healthy: {status}");
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("node on port {port} never became healthy");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    panic!("no node started in {START_ATTEMPTS} attempts: each port was taken before it bound");
}

/// Whether `GET /_cluster/health` on `port` answers 2xx. A raw request rather than a client, so
/// a listener that is not a node, holding the port, is never taken for one.
#[allow(dead_code)]
async fn answers_health(port: u16) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let probe = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .ok()?;
        stream
            .write_all(b"GET /_cluster/health HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .ok()?;
        // "HTTP/1.1 200": the status's first digit is the tenth byte.
        let mut head = [0u8; 12];
        stream.read_exact(&mut head).await.ok()?;
        Some(head.starts_with(b"HTTP/1.") && head[9] == b'2')
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(2), probe).await,
        Ok(Some(true))
    )
}
