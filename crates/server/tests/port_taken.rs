//! A node whose port another program holds stops and says so, over HTTPS as over HTTP. The HTTPS
//! one ran on and served nobody: a service manager saw a node that was up.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod common;

/// A node's config under `dir`, with a certificate and its key beside it.
fn write_config(dir: &Path, port: u16, tls: bool) -> PathBuf {
    let made = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
        .expect("self-signed certificate");
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    std::fs::write(&cert, made.cert.pem()).expect("write cert");
    std::fs::write(&key, made.key_pair.serialize_pem()).expect("write key");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).expect("data dir");

    let posix = |path: PathBuf| path.display().to_string().replace('\\', "/");
    let config = format!(
        r#"
[node]
label = "port-taken-test"
profile = "local"

[network.http]
bind_address = "127.0.0.1"
port = {port}

[network.http.tls]
enabled = {tls}
cert_file = "{cert}"
key_file = "{key}"

[network.cluster]
enabled = false

[storage]
data_paths = ["{data}"]
num_shards_init = 1
max_shards_per_node = 1
"#,
        cert = posix(cert),
        key = posix(key),
        data = posix(data),
    );
    let path = dir.join("cameodb.toml");
    std::fs::write(&path, config).expect("write config");
    path
}

#[test]
fn a_node_whose_port_is_taken_stops() {
    let port = common::reserve_port();
    let _holder = std::net::TcpListener::bind(("127.0.0.1", port)).expect("hold the port");

    for tls in [true, false] {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut node = Command::new(env!("CARGO_BIN_EXE_cameodb"))
            .arg("-c")
            .arg(write_config(dir.path(), port, tls))
            .env("RUST_LOG", "warn")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn cameodb");

        let deadline = Instant::now() + Duration::from_secs(30);
        while node.try_wait().expect("poll node").is_none() {
            if Instant::now() >= deadline {
                let _ = node.kill();
                let _ = node.wait();
                panic!("tls {tls}: still running");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let output = node.wait_with_output().expect("output");
        assert!(!output.status.success(), "tls {tls}: {}", output.status);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(said.contains(&format!("127.0.0.1:{port}")), "{said}");
        // The message on Unix; Windows says it as WSAEADDRINUSE's number.
        assert!(
            said.contains("Address already in use") || said.contains("os error 10048"),
            "{said}"
        );
        let banner = String::from_utf8_lossy(&output.stdout);
        assert!(!banner.contains("Server starting on"), "{banner}");
    }
}
