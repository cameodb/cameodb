//! System indexes through the real binary (Z2): an index named `_<name>`, stored and searched as
//! any other, declared rather than created by a write, and reached only by a key that names it —
//! over HTTP, over MCP and in every listing.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

mod common;

/// `operator` is an admin with no list, `keeper` one whose list is `["*", "_notes"]`.
struct TestNode {
    child: Child,
    url: String,
    operator: String,
    keeper: String,
    dir: tempfile::TempDir,
}

fn keygen(dir: &std::path::Path, label: &str) -> String {
    let key = dir.join(format!("{label}.key"));
    let output = Command::new(env!("CARGO_BIN_EXE_cameodb"))
        .args(["keygen", "--role", "admin", "--label", label, "--key-out"])
        .arg(&key)
        .arg("--hash-out")
        .arg(dir.join(format!("{label}.hash")))
        .output()
        .expect("run keygen");
    assert!(output.status.success(), "keygen: {output:?}");
    std::fs::read_to_string(&key).unwrap().trim().to_string()
}

fn http() -> reqwest::Client {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    reqwest::Client::new()
}

async fn boot(dir: &std::path::Path) -> (Child, String) {
    let config = dir.join("cameodb.toml");
    let posix = |path: std::path::PathBuf| path.display().to_string().replace('\\', "/");
    let text = |port: u16| {
        format!(
            r#"
[network.http]
bind_address = "127.0.0.1"
port = {port}
[network.cluster]
enabled = false
[storage]
data_paths = ["{data}"]
num_shards_init = 2
[security]
enabled = true
[[security.api_keys]]
key_hash_file = "{operator}"
role = "admin"
label = "operator"
[[security.api_keys]]
key_hash_file = "{keeper}"
role = "admin"
label = "keeper"
allowed_indexes = ["*", "_notes"]
"#,
            data = posix(dir.join("data")),
            operator = posix(dir.join("operator.hash")),
            keeper = posix(dir.join("keeper.hash")),
        )
    };
    let (port, child) = common::start_node(|port| {
        std::fs::write(&config, text(port)).expect("write config");
        let mut command = Command::new(env!("CARGO_BIN_EXE_cameodb"));
        command
            .arg("-c")
            .arg(&config)
            .env("RUST_LOG", "warn")
            .stdout(Stdio::null());
        command
    })
    .await;
    (child, format!("http://127.0.0.1:{port}"))
}

impl TestNode {
    async fn start() -> TestNode {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(dir.path().join("data")).expect("data dir");
        let operator = keygen(dir.path(), "operator");
        let keeper = keygen(dir.path(), "keeper");
        let (child, url) = boot(dir.path()).await;
        TestNode {
            child,
            url,
            operator,
            keeper,
            dir,
        }
    }

    async fn call(&self, key: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("method");
        let mut request = http()
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(key)
            .header("Accept", "application/json, text/event-stream");
        if let Some(body) = body {
            request = request.json(&body);
        }
        let resp = request.send().await.expect("request");
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    async fn found(&self, key: &str, index: &str) -> u64 {
        let path = format!("/api/{index}/search");
        let body = json!({"query": "text:redial"});
        let (status, answer) = self.call(key, "POST", &path, Some(body)).await;
        assert_eq!(status, 200, "{answer}");
        answer["total_hits"].as_u64().unwrap()
    }

    async fn tool(&self, key: &str, name: &str, arguments: Value) -> String {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}});
        self.call(key, "POST", "/mcp", Some(body))
            .await
            .1
            .to_string()
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn a_system_index_is_declared_searched_kept_and_reached_by_name_alone() {
    let mut node = TestNode::start().await;
    let (operator, keeper) = (node.operator.clone(), node.keeper.clone());
    let doc = |id: &str| json!({"id": id, "doc": {"text": "a redial leaves from its own port"}});
    let schema = json!({"fields": {"text": {"field_type": "text", "indexed": true}}});

    // No write creates one, though it creates any other index.
    let (status, body) = node
        .call(&keeper, "PUT", "/api/_notes/document", Some(doc("a")))
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("a system index"), "{body}");

    let (status, body) = node
        .call(&keeper, "PUT", "/api/_notes/_config", Some(schema.clone()))
        .await;
    assert_eq!(status, 200, "{body}");
    for index in ["_notes", "notes"] {
        let path = format!("/api/{index}/document");
        let (status, body) = node.call(&keeper, "PUT", &path, Some(doc("a"))).await;
        assert_eq!(status, 200, "{body}");
    }
    for _ in 0..100 {
        if node.found(&keeper, "_notes").await + node.found(&keeper, "notes").await == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(node.found(&keeper, "_notes").await, 1);

    // An admin key with no list reaches every other index, and does not learn of this one.
    for (method, path, body) in [
        ("POST", "/api/_notes/search", Some(json!({"query": "*"}))),
        ("PUT", "/api/_notes/document", Some(doc("b"))),
        ("PUT", "/api/_other/_config", Some(schema)),
        ("GET", "/api/_notes/_config", None),
        ("DELETE", "/api/_notes", None),
    ] {
        let (status, body) = node.call(&operator, method, path, body).await;
        assert_eq!(status, 403, "{method} {path}: {body}");
    }
    assert_eq!(node.found(&operator, "notes").await, 1);
    for path in ["/_indexes", "/_cluster/_indexes"] {
        let (_, seen) = node.call(&operator, "GET", path, None).await;
        assert!(!seen.to_string().contains("_notes"), "{path}: {seen}");
        let (_, seen) = node.call(&keeper, "GET", path, None).await;
        assert!(seen.to_string().contains("\"_notes\""), "{path}: {seen}");
    }
    let search = json!({"index": "_notes", "query": "text:redial"});
    let seen = node.tool(&operator, "search_index", search.clone()).await;
    assert!(!seen.contains("own port"), "{seen}");
    let seen = node.tool(&keeper, "search_index", search).await;
    assert!(seen.contains("own port"), "{seen}");
    let seen = node.tool(&operator, "list_indexes", json!({})).await;
    assert!(seen.contains("notes") && !seen.contains("_notes"), "{seen}");

    // Kept over a restart, apart from the index of the same name.
    node.child.kill().unwrap();
    node.child.wait().unwrap();
    (node.child, node.url) = boot(node.dir.path()).await;
    let (status, body) = node
        .call(&keeper, "DELETE", "/api/notes?delete_schema=true", None)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.found(&keeper, "_notes").await, 1);
}
