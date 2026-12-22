//! Rate limits per key and per tenant through the real binary (R12).
//!
//! `[security.limits]` is the node's default for every caller. A key's own `limits` replace it
//! for that key, a tenant's `limits` are one bucket its keys share, and a key's rate lies within
//! its tenant's. A tenant's administrator divides its allowance and raises nothing. A reload
//! that changes a rate keeps the bucket, and a stream refused part-way says where to resume.

use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

mod common;

/// A node writing 600 documents a minute per caller, 100 at once, with streams cut into
/// batches of ten; an operator unmetered, and a provisioning service.
struct TestNode {
    child: Child,
    url: String,
    operator: String,
    service: String,
    _dir: tempfile::TempDir,
}

impl TestNode {
    async fn start() -> TestNode {
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).expect("data dir");
        std::fs::create_dir_all(dir.path().join("keys.d")).expect("keys.d");

        let (operator, operator_hash) = keygen(dir.path(), "admin", "operator");
        let (service, service_hash) = keygen(dir.path(), "provisioner", "service");

        let config_for = |port: u16| {
            format!(
                r#"
include = ["keys.d/*.toml"]

[node]
label = "rate-limits-test"
profile = "local"

[network.http]
bind_address = "127.0.0.1"
port = {port}

[network.cluster]
enabled = false

[storage]
data_paths = ["{data}"]
num_shards_init = 1
max_shards_per_node = 1

[search]
stream_batch_size = 10

[security]
enabled = true

[security.limits]
write_documents_per_minute = 600
write_burst = 100

[security.managed_files]
dir = "keys.d"
keys = "keys.toml"
tenant = "tenant-{{tenant}}.toml"

[[security.api_keys]]
key_hash_file = "{operator_hash}"
role = "admin"
label = "operator"
limits = {{ write_documents_per_minute = 0 }}

[[security.api_keys]]
key_hash_file = "{service_hash}"
role = "provisioner"
label = "service"
"#,
                data = posix(&data),
                operator_hash = posix(&operator_hash),
                service_hash = posix(&service_hash),
            )
        };
        let config_path = dir.path().join("cameodb.toml");
        let (port, child) = common::start_node(|port| {
            std::fs::write(&config_path, config_for(port)).expect("write config");
            let mut command = Command::new(env!("CARGO_BIN_EXE_cameodb"));
            command
                .arg("-c")
                .arg(&config_path)
                .env("RUST_LOG", "warn")
                .stdout(Stdio::null());
            command
        })
        .await;

        TestNode {
            child,
            url: format!("http://127.0.0.1:{port}"),
            operator,
            service,
            _dir: dir,
        }
    }

    async fn call(&self, key: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("method");
        let mut request = http()
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let resp = request.send().await.expect("request");
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    /// Mint a key at `path`, returning the key and its id.
    async fn mint(&self, caller: &str, path: &str, spec: Value) -> (String, String) {
        let (status, body) = self.call(caller, "POST", path, Some(spec)).await;
        assert_eq!(status, 201, "{body}");
        (
            body["key"].as_str().expect("key").to_string(),
            body["key_id"].as_str().expect("key_id").to_string(),
        )
    }

    /// `count` documents to `index` in one `_bulk`, ids starting at `from`; the status.
    async fn bulk(&self, key: &str, index: &str, from: usize, count: usize) -> u16 {
        let docs: Vec<Value> = (from..from + count)
            .map(|i| json!({"id": format!("d-{i}"), "doc": {"id": format!("d-{i}")}}))
            .collect();
        let (status, body) = self
            .call(
                key,
                "POST",
                &format!("/api/{index}/_bulk"),
                Some(Value::Array(docs)),
            )
            .await;
        assert!(status == 200 || status == 429, "{status} {body}");
        status
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A key's own rate replaces the node's default for it alone: an ingestion key loads what a
/// person's key may not, and a key with none keeps the default.
#[tokio::test]
async fn a_keys_own_rate_replaces_the_default() {
    let node = TestNode::start().await;
    let (sync, _) = node
        .mint(
            &node.service,
            "/_keys",
            json!({"role": "writer", "label": "sync", "allowed_indexes": ["docs"],
                   "limits": {"write_documents_per_minute": 60000, "write_burst": 5000}}),
        )
        .await;
    let (person, _) = node
        .mint(
            &node.service,
            "/_keys",
            json!({"role": "writer", "label": "person", "allowed_indexes": ["docs"]}),
        )
        .await;
    assert_eq!(node.bulk(&sync, "docs", 0, 1000).await, 200);
    assert_eq!(node.bulk(&sync, "docs", 1000, 1000).await, 200);
    // The default spends its whole burst of 100 on the first, and has nothing for the second.
    assert_eq!(node.bulk(&person, "docs", 0, 1000).await, 200);
    assert_eq!(node.bulk(&person, "docs", 0, 50).await, 429);
    let (status, body) = node.call(&node.service, "GET", "/_keys", None).await;
    assert_eq!(status, 200);
    let shown = body["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|key| key["label"] == "sync")
        .cloned()
        .unwrap();
    assert_eq!(
        shown["limits"],
        json!({"write_documents_per_minute": 60000, "write_burst": 5000})
    );
}

/// A tenant's keys share its bucket; its administrator divides it and raises nothing; a reload
/// that raises the rate keeps what was spent; a stream refused part-way names its resume line.
#[tokio::test]
async fn a_tenants_keys_share_its_allowance() {
    let node = TestNode::start().await;
    let (status, body) = node
        .call(
            &node.service,
            "PUT",
            "/_tenants/acme",
            Some(json!({"limits": {"write_documents_per_minute": 60, "write_burst": 50}})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["limits"]["write_burst"], 50, "{body}");
    let (boss, _) = node
        .mint(
            &node.service,
            "/_tenants/acme/keys",
            json!({"role": "provisioner", "label": "boss"}),
        )
        .await;
    let (ana, _) = node
        .mint(
            &boss,
            "/_tenants/acme/keys",
            json!({"role": "writer", "label": "ana"}),
        )
        .await;
    let (bo, bo_id) = node
        .mint(
            &boss,
            "/_tenants/acme/keys",
            json!({"role": "writer", "label": "bo",
                   "limits": {"write_documents_per_minute": 30, "write_burst": 20}}),
        )
        .await;

    // One allowance of 50 for both: ana spends 40, bo has 10 left of it, not his own 20.
    assert_eq!(node.bulk(&ana, "acme-docs", 0, 40).await, 200);
    assert_eq!(node.bulk(&bo, "acme-docs", 100, 15).await, 429);

    // The administrator divides the allowance and raises nothing: not past the tenant's, and
    // not the tenant's own.
    let (status, body) = node
        .call(
            &boss,
            "POST",
            "/_tenants/acme/keys",
            Some(json!({"role": "reader", "limits": {"write_documents_per_minute": 600}})),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("divides"),
        "{body}"
    );
    let (status, _) = node
        .call(
            &boss,
            "PUT",
            "/_tenants/acme",
            Some(json!({"limits": {"write_documents_per_minute": 6000}})),
        )
        .await;
    assert_eq!(status, 403);
    // The service cannot give a key more than its tenant either: the loader refuses it.
    let (status, body) = node
        .call(
            &node.service,
            "POST",
            "/_tenants/acme/keys",
            Some(json!({"role": "reader", "limits": {"write_documents_per_minute": 600}})),
        )
        .await;
    assert_eq!(status, 400, "{body}");

    // Raised, the bucket is kept: what was spent stays spent, rather than a full new one.
    let (status, body) = node
        .call(
            &node.service,
            "PUT",
            "/_tenants/acme",
            Some(json!({"limits": {"write_documents_per_minute": 120, "write_burst": 1000}})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.bulk(&ana, "acme-docs", 200, 100).await, 429);

    // Lowered below what one of its keys holds, the tenant is refused: bo's burst of 20 would
    // lie past it. Once bo is back on the defaults, it is lowered.
    let lowered = json!({"limits": {"write_documents_per_minute": 900, "write_burst": 15}});
    let (status, body) = node
        .call(
            &node.service,
            "PUT",
            "/_tenants/acme",
            Some(lowered.clone()),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = node
        .call(
            &boss,
            "PATCH",
            &format!("/_tenants/acme/keys/{bo_id}"),
            Some(json!({"limits": null})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = node
        .call(&node.service, "PUT", "/_tenants/acme", Some(lowered))
        .await;
    assert_eq!(status, 200, "{body}");

    // A stream refused part-way: the bucket full at 15, its first batch of ten is written and
    // the second refused, the rest to be sent from line 11 on.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    // Line 13 is no document; it is after the resume line, so it is the resent part's to report.
    let body: String = (0..30)
        .map(|i| match i {
            12 => "not json\n".to_string(),
            _ => format!("{{\"id\":\"s-{i}\",\"doc\":{{\"id\":\"s-{i}\"}}}}\n"),
        })
        .collect();
    let resp = http()
        .post(format!("{}/api/acme-docs/document/stream", node.url))
        .bearer_auth(&ana)
        .header("content-type", "application/x-ndjson")
        .body(body)
        .send()
        .await
        .expect("stream");
    assert_eq!(resp.status().as_u16(), 429);
    let summary: Value = resp.json().await.unwrap();
    assert_eq!(summary["items_written"], 10, "{summary}");
    assert_eq!(summary["resume_from_line"], 11, "{summary}");
    assert_eq!(summary["errors"], json!([]), "{summary}");

    // A client that sends its whole body before it reads: more than any socket buffer holds, so
    // the node answering without reading the rest would break the connection under it.
    let (address, key) = (node.url.replace("http://", ""), ana.clone());
    let answer = tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let line = format!(
            "{{\"id\":\"b\",\"doc\":{{\"t\":\"{}\"}}}}\n",
            "x".repeat(1000)
        );
        let body = line.repeat(20_000);
        let mut socket = std::net::TcpStream::connect(address)?;
        write!(
            socket,
            "POST /api/acme-docs/document/stream HTTP/1.1\r\nhost: node\r\n\
             authorization: Bearer {key}\r\ncontent-type: application/x-ndjson\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        )?;
        socket.write_all(body.as_bytes())?;
        let mut answer = String::new();
        socket.read_to_string(&mut answer)?;
        std::io::Result::Ok(answer)
    })
    .await
    .unwrap()
    .expect("the refusal, not a broken connection");
    assert!(answer.starts_with("HTTP/1.1 429"), "{answer}");
    assert!(answer.contains("resume_from_line"), "{answer}");

    // A tenant's `0` sets no shared bucket, as leaving the rate out does: its administrator is
    // then held to the node's default, 600 a minute, and not to nothing.
    for (limits, rate, expected) in [
        (json!({}), 0, 403),
        (json!({"write_documents_per_minute": 0}), 0, 403),
        (json!({"write_documents_per_minute": 0}), 6000, 403),
        (json!({"write_documents_per_minute": 0}), 60, 201),
    ] {
        let (status, body) = node
            .call(
                &node.service,
                "PUT",
                "/_tenants/acme",
                Some(json!({ "limits": limits })),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let (status, body) = node
            .call(
                &boss,
                "POST",
                "/_tenants/acme/keys",
                Some(json!({"role": "reader", "limits": {"write_documents_per_minute": rate}})),
            )
            .await;
        assert_eq!(status, expected, "tenant {limits}, key {rate}: {body}");
    }
    let _ = (&node.operator, &bo);
}

fn keygen(dir: &std::path::Path, role: &str, label: &str) -> (String, std::path::PathBuf) {
    let key_path = dir.join(format!("{label}.key"));
    let hash_path = dir.join(format!("{label}.hash"));
    let output = Command::new(env!("CARGO_BIN_EXE_cameodb"))
        .arg("keygen")
        .arg("--role")
        .arg(role)
        .arg("--label")
        .arg(label)
        .arg("--key-out")
        .arg(&key_path)
        .arg("--hash-out")
        .arg(&hash_path)
        .output()
        .expect("run keygen");
    assert!(
        output.status.success(),
        "keygen failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let key = std::fs::read_to_string(&key_path)
        .expect("key file")
        .trim()
        .to_string();
    (key, hash_path)
}

fn http() -> reqwest::Client {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    reqwest::Client::new()
}

/// Paths go into a TOML string, where a Windows backslash would be an escape.
fn posix(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "/")
}
