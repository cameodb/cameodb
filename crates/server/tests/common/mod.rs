//! Shared helpers for the server integration tests.
//!
//! These live in a `tests/common/mod.rs` module so every integration-test binary can include
//! them without introducing a new crate. Each binary compiles its own copy, which is fine: the
//! helpers are tiny, and what keeps two binaries apart is held by the OS, not in-process state.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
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
/// The reservation holds until this process ends, however it ends: see [`Reserved`].
#[allow(dead_code)] // most test binaries start their nodes through `start_node`
pub fn reserve_port() -> u16 {
    static HELD: Mutex<Vec<Reserved>> = Mutex::new(Vec::new());

    let reserved = Reserved::any();
    let port = reserved.port;
    HELD.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(reserved);
    port
}

/// A port no other test takes while this lives, in this binary or in one running beside it.
///
/// That is what the UDP socket of the same number is for, which a node does not use. With nothing
/// held, two tests could take one port before either node had bound it, and the one whose node came
/// second talked to the other's.
struct Reserved {
    port: u16,
    _held: UdpSocket,
}

impl Reserved {
    fn any() -> Self {
        static TRIED: AtomicU16 = AtomicU16::new(0);

        let span = PORT_RANGE.end - PORT_RANGE.start;
        // Binaries started together look from different places, which only saves them the search.
        let base = (u64::from(std::process::id()) * 7417 % u64::from(span)) as u16;
        for _ in 0..span {
            let offset = (base + TRIED.fetch_add(1, Ordering::Relaxed) % span) % span;
            let port = PORT_RANGE.start + offset;
            if let Ok(held) = UdpSocket::bind(("127.0.0.1", port))
                && TcpListener::bind(("127.0.0.1", port)).is_ok()
            {
                return Self { port, _held: held };
            }
        }
        panic!("no free port in {PORT_RANGE:?}");
    }
}

/// How many ports a node is offered before its start is given up.
const START_ATTEMPTS: usize = 5;

/// Start a node on a port of its own and wait until it answers health.
///
/// `command(port)` writes the node's config for `port` and returns the command that runs it;
/// its stderr is taken here and passed through. There is a gap between finding a port free and the
/// node binding it, seconds long under load. No other test fills it (see [`Reserved`]), but any
/// application may listen there. The node then exits with "Address already in use": that exit, and
/// no other, is retried on a new port. A node that exits for any other reason, or never answers,
/// fails the test as before.
#[allow(dead_code)] // not every test binary starts its nodes through this
pub async fn start_node(mut command: impl FnMut(u16) -> Command) -> (u16, Child) {
    for _ in 0..START_ATTEMPTS {
        // Held until the node answers, which is after it bound the port.
        let reserved = Reserved::any();
        let port = reserved.port;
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
