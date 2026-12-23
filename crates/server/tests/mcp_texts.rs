//! The MCP texts edited through the API and the command line (Z3), through the real binary: two
//! nodes on loopback, where an edit made on one is what every node sends its clients, a node
//! that was down takes what it missed, and nobody but an administrator changes one.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

mod common;

const PSK: &str = "6b1f0c3a5d7e9f2b4c6d8e0f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e2f4a6b";
const LIMIT: &str = "tool.search_index.limit";

struct Node {
    child: Child,
    url: String,
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Node {
    /// One of two nodes that know each other at `ports`, `own` of them its own. Its data stays
    /// in `dir`, so starting it again is a restart.
    async fn start(dir: &Path, name: &str, own: u16, ports: [u16; 2]) -> Node {
        let home = dir.join(name);
        std::fs::create_dir_all(home.join("data")).expect("data dir");
        let members = ports.map(|port| format!("\"127.0.0.1:{port}\"")).join(", ");
        let config_path = home.join("cameodb.toml");
        let posix = |path: PathBuf| path.display().to_string().replace('\\', "/");
        let (port, child) = common::start_node(|port| {
            let config = format!(
                r#"
[node]
label = "{name}"
profile = "local"
[network.http]
bind_address = "127.0.0.1"
port = {port}
[network.cluster]
enabled = true
bind_address = "127.0.0.1"
cluster_port = {own}
cluster_name = "mcp-texts-test"
seed_nodes = [{members}]
cluster_nodes = [{members}]
psk = "{PSK}"
[storage]
data_paths = ["{data}"]
num_shards_init = 1
[security]
enabled = true
[security.limits]
max_search_limit = 77
[[security.api_keys]]
key_hash_file = "{admin}"
role = "admin"
label = "operator"
[[security.api_keys]]
key_hash_file = "{reader}"
role = "reader"
label = "agent"
"#,
                data = posix(home.join("data")),
                admin = posix(dir.join("admin.hash")),
                reader = posix(dir.join("reader.hash")),
            );
            std::fs::write(&config_path, config).expect("write config");
            let mut command = Command::new(env!("CARGO_BIN_EXE_cameodb"));
            command
                .arg("-c")
                .arg(&config_path)
                .env("RUST_LOG", "warn")
                .stdout(Stdio::null());
            command
        })
        .await;
        Node {
            child,
            url: format!("http://127.0.0.1:{port}"),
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

    async fn rpc(&self, key: &str, method: &str) -> Value {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {}});
        self.call(key, "POST", "/mcp", Some(body)).await.1["result"].take()
    }

    async fn instructions(&self, key: &str) -> String {
        let answer = self.rpc(key, "initialize").await;
        answer["instructions"].as_str().unwrap().to_string()
    }

    /// `search_index`'s `limit`, as an agent is told of it.
    async fn limit(&self, key: &str) -> Value {
        let tools = self.rpc(key, "tools/list").await;
        let tools = tools["tools"].as_array().unwrap();
        let search = tools.iter().find(|tool| tool["name"] == "search_index");
        search.unwrap()["inputSchema"]["properties"]["limit"].clone()
    }

    /// `cameodb mcp …` against this node, as an operator types it.
    fn cli(&self, key: &str, args: &[&str]) -> (bool, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_cameodb"))
            .arg("mcp")
            .args(args)
            .args(["--connect", &self.url])
            .env("CAMEODB_API_KEY", key)
            .env_remove("CAMEODB_API_KEY_FILE")
            .output()
            .expect("run the client");
        let said = [output.stdout, output.stderr].concat();
        (
            output.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }

    /// Wait until this node is connected to the other.
    async fn meets_the_other(&self, key: &str) {
        eventually("the nodes meet", async || {
            let (_, health) = self.call(key, "GET", "/_cluster/health", None).await;
            health["connected_nodes"] == json!(2)
        })
        .await;
    }
}

async fn eventually(what: &str, check: impl AsyncFn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !check().await {
        assert!(Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn keygen(dir: &Path, role: &str) -> String {
    let key = dir.join(format!("{role}.key"));
    let output = Command::new(env!("CARGO_BIN_EXE_cameodb"))
        .args(["keygen", "--role", role, "--label", role, "--key-out"])
        .arg(&key)
        .arg("--hash-out")
        .arg(dir.join(format!("{role}.hash")))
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

#[tokio::test]
async fn an_edited_text_is_what_every_node_sends() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (admin, agent) = (keygen(dir.path(), "admin"), keygen(dir.path(), "reader"));
    let ports = [common::reserve_port(), common::reserve_port()];
    let (first, second) = tokio::join!(
        Node::start(dir.path(), "first", ports[0], ports),
        Node::start(dir.path(), "second", ports[1], ports),
    );
    tokio::join!(
        first.meets_the_other(&admin),
        second.meets_the_other(&admin)
    );
    let default = first.instructions(&agent).await;
    let path = |name: &str| format!("/_mcp/texts/{name}");

    // An argument's description, its bound filled in by the node that sends it, and nothing
    // else of the argument changed.
    let before = second.limit(&agent).await;
    let edit = json!({"text": "At most {{max_search_limit}} hits; ask for few."});
    let (status, body) = first.call(&admin, "PUT", &path(LIMIT), Some(edit)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["revision"], &body["nodes"], &body["warnings"]),
        (&json!(1), &json!(2), &json!([])),
        "{body}"
    );
    for node in [&first, &second] {
        let mut limit = node.limit(&agent).await;
        assert_eq!(limit["description"], "At most 77 hits; ask for few.");
        limit["description"] = before["description"].clone();
        assert_eq!(limit, before);
    }

    // The instructions, from the command line, through the other node.
    let (done, said) = second.cli(&admin, &["set", "instructions", "Search, then answer."]);
    assert!(done, "{said}");
    assert_eq!(first.instructions(&agent).await, "Search, then answer.");
    let (_, raw) = first.cli(&admin, &["show", "instructions", "--raw"]);
    assert_eq!(raw, "Search, then answer.\n");
    let (_, raw) = first.cli(&admin, &["show", "instructions", "--raw", "--default"]);
    assert_eq!(raw.trim_end(), default);
    let (_, listing) = first.cli(&admin, &["list", "--edited"]);
    assert_eq!(listing.matches("\"name\"").count(), 2, "{listing}");

    // A reader is sent the texts and may not read or change what is behind them.
    for (method, body) in [("GET", None), ("PUT", Some(json!({"text": "x"})))] {
        let (status, _) = first
            .call(&agent, method, &path("instructions"), body)
            .await;
        assert_eq!(status, 403);
    }
    let (status, _) = first.call(&agent, "GET", "/_mcp/texts", None).await;
    assert_eq!(status, 403);

    // Refused, with the reason, and nothing changed.
    for (name, body, expected) in [
        ("instructions", json!({"text": "see {{syntaks}}"}), 400),
        ("instructions", json!({"text": " "}), 400),
        ("instructions", json!({}), 400),
        ("instructions", json!({"restore": 9}), 400),
        ("tool.nope", json!({"text": "x"}), 404),
    ] {
        let (status, answer) = first.call(&admin, "PUT", &path(name), Some(body)).await;
        assert_eq!(status, expected, "{answer}");
    }
    let (done, said) = first.cli(&admin, &["set", LIMIT, "Late.", "--if-match", "0"]);
    assert!(!done && said.contains("is at revision 1, not 0"), "{said}");

    // A node that is down misses an edit and a reset; the answer names it. Started again, it
    // has what it held before, and takes the rest.
    drop(second);
    eventually("the loss is seen", async || {
        let (_, health) = first.call(&admin, "GET", "/_cluster/health", None).await;
        health["connected_nodes"] == json!(1)
    })
    .await;
    let edit = json!({"text": "Edited while the other was down."});
    let (status, body) = first
        .call(&admin, "PUT", &path("tool.list_indexes"), Some(edit))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["nodes"], json!(1), "{body}");
    assert!(
        body["missed"][0]["node"]
            .as_str()
            .is_some_and(|node| !node.is_empty()),
        "{body}"
    );
    let (done, said) = first.cli(&admin, &["reset", "instructions"]);
    assert!(done, "{said}");

    let second = Node::start(dir.path(), "second", ports[1], ports).await;
    assert_eq!(
        second.limit(&agent).await["description"],
        "At most 77 hits; ask for few."
    );
    eventually("the restarted node catches up", async || {
        second.instructions(&agent).await == default
    })
    .await;
    let (_, tool) = second
        .call(&admin, "GET", &path("tool.list_indexes"), None)
        .await;
    assert_eq!(tool["text"], "Edited while the other was down.");

    // What was reset is still in the history, on either node.
    let (done, said) = second.cli(&admin, &["restore", "instructions", "--revision", "1"]);
    assert!(done, "{said}");
    assert_eq!(first.instructions(&agent).await, "Search, then answer.");
}
