//! A node one of whose indexes has a damaged file: it serves the others whole, says which index
//! is damaged and on how many shards, and answers for it without a bare `500` (ROADMAP OB32).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};

mod common;

const SHARDS: usize = 4;
const DOCS: usize = 400;

struct Node {
    child: Child,
    url: String,
    http: Client,
}

impl Node {
    async fn start(dir: &Path) -> Node {
        Node::start_with(dir, "").await
    }

    /// Start with `security` at the end of the config.
    async fn start_with(dir: &Path, security: &str) -> Node {
        let (port, child) = common::start_node(|port| {
            let config = dir.join("cameodb.toml");
            let text = format!(
                r#"
[node]
profile = "local"

[network.http]
bind_address = "127.0.0.1"
port = {port}

[network.cluster]
enabled = false

[storage]
data_paths = ["{}"]
num_shards_init = {SHARDS}
max_shards_per_node = {SHARDS}
{security}
"#,
                dir.join("data").display().to_string().replace('\\', "/"),
            );
            std::fs::write(&config, text).expect("config");
            let mut command = Command::new(env!("CARGO_BIN_EXE_cameodb"));
            command.arg("-c").arg(config).stdout(Stdio::null());
            command
        })
        .await;
        let _ = rustls::crypto::ring::default_provider().install_default();
        Node {
            child,
            url: format!("http://127.0.0.1:{port}"),
            http: Client::new(),
        }
    }

    async fn call(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let answer = self
            .http
            .request(method, format!("{}{path}", self.url))
            .header("accept", "application/json, text/event-stream")
            .json(&body)
            .send()
            .await
            .expect(path);
        let status = answer.status();
        (status, answer.json().await.unwrap_or(Value::Null))
    }

    async fn load(&self, index: &str) {
        let docs: Vec<Value> = (0..DOCS)
            .map(|n| json!({"id": format!("d{n}"), "doc": {"title": format!("sea {n}"), "body": "salt ".repeat(60)}}))
            .collect();
        let (status, answer) = self
            .call(Method::POST, &format!("/api/{index}/_bulk"), json!(docs))
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (status, answer) = self
            .call(
                Method::POST,
                &format!("/_admin/index/{index}/commit"),
                json!({}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }

    async fn search(&self, index: &str) -> (StatusCode, Value) {
        let query = json!({"query": "title:sea", "limit": DOCS});
        self.call(Method::POST, &format!("/api/{index}/search"), query)
            .await
    }

    async fn health(&self) -> Value {
        self.call(Method::GET, "/_cluster/health", Value::Null)
            .await
            .1
    }

    /// A crash: nothing is flushed or committed on the way down.
    fn kill(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

fn files_of(data: &Path, index: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(data)
        .expect("data")
        .map(|entry| entry.expect("entry").path().join(index).join("store.redb"))
        .filter(|file| file.exists())
        .collect();
    files.sort();
    files
}

/// Every page past the first two overwritten: the file opens, and redb panics on what it reads.
fn overwrite_pages(file: &Path) {
    let mut bytes = std::fs::read(file).expect("file");
    bytes[8192..].fill(0xff);
    std::fs::write(file, bytes).expect("damage");
}

fn replace(file: &Path) {
    std::fs::write(file, b"not a database").expect("damage");
}

#[tokio::test]
async fn a_damaged_index_is_reported_and_the_rest_is_served() {
    for damage in [overwrite_pages, replace] {
        let dir = tempfile::tempdir().expect("temp dir");
        let node = Node::start(dir.path()).await;
        for index in ["whole", "part", "lost"] {
            node.load(index).await;
        }
        node.kill();

        // `part` keeps one whole shard, so whichever shard is asked first, most starts meet a
        // damaged one; `lost` keeps none.
        let data = dir.path().join("data");
        let part = files_of(&data, "part");
        assert_eq!(part.len(), SHARDS);
        part[1..].iter().for_each(|file| damage(file));
        files_of(&data, "lost").iter().for_each(|file| damage(file));

        let node = Node::start(dir.path()).await;

        // The listing health counts the indexes with does not fail on them, so it need not wait
        // out its budget for a count that never comes.
        let asked = Instant::now();
        let health = node.health().await;
        assert!(asked.elapsed() < Duration::from_secs(3), "{health}");
        assert_eq!(health["status"], "yellow");
        assert_eq!(health["total_indexes"], 3, "{health}");
        assert_eq!(
            health["damaged_indexes"],
            json!([{"index": "lost", "shards": SHARDS}, {"index": "part", "shards": SHARDS - 1}])
        );

        let (status, whole) = node.search("whole").await;
        assert_eq!(status, StatusCode::OK, "{whole}");
        assert_eq!(whole["total_hits"], DOCS);
        assert_eq!(whole["stats"]["shards"]["failed"], 0);

        // Partial, and said to be.
        let (status, partial) = node.search("part").await;
        assert_eq!(status, StatusCode::OK, "{partial}");
        assert_eq!(partial["stats"]["shards"]["failed"], SHARDS - 1);
        assert!(partial["total_hits"].as_u64().unwrap() > 0, "{partial}");
        let errors = partial["errors"].to_string();
        assert!(errors.contains("'part' is damaged"), "{errors}");

        // Its settings are read from the shard that is whole, whichever is asked first.
        let (status, config) = node
            .call(Method::GET, "/api/part/_config", Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{config}");

        // An agent's search over several indexes says which of them it read in part.
        let (_, called) = node
            .call(
                Method::POST,
                "/mcp",
                json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                    "name": "search_across_indexes",
                    "arguments": {"indexes": [{"index": "whole"}, {"index": "part"}], "query": "title:sea"},
                }}),
            )
            .await;
        let text = called["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{called}"));
        let across: Value = serde_json::from_str(text).expect("a result");
        let errors = across["errors"].as_array().expect("errors");
        assert_eq!(errors.len(), 1, "{across}");
        assert_eq!(errors[0]["index"], "part");
        assert!(errors[0].to_string().contains("'part' is damaged"));

        // No shard left to answer: the reason, not a masked fault.
        let (status, none) = node.search("lost").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{none}");
        assert!(none.to_string().contains("'lost' is damaged"), "{none}");

        let mut refused = 0;
        for n in 0..24 {
            let doc = json!({"id": format!("n{n}"), "doc": {"title": "sea new"}});
            let (status, answer) = node
                .call(Method::PUT, "/api/part/document", doc.clone())
                .await;
            if status != StatusCode::OK {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
                assert!(answer.to_string().contains("'part' is damaged"), "{answer}");
                refused += 1;
            }
            let (status, answer) = node.call(Method::PUT, "/api/whole/document", doc).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
        }
        assert!(refused > 0, "three of four shards take no writes");

        // A clear keeps the schema, which is in the file that cannot be read.
        let (status, answer) = node.call(Method::DELETE, "/api/lost", Value::Null).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
        assert!(
            answer.to_string().contains("delete_schema=true"),
            "{answer}"
        );

        // The way out that needs no backup.
        for index in ["part", "lost"] {
            let (status, answer) = node
                .call(
                    Method::DELETE,
                    &format!("/api/{index}?delete_schema=true"),
                    Value::Null,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{answer}");
        }
        let health = node.health().await;
        assert_eq!(health["status"], "green", "{health}");
        assert!(health.get("damaged_indexes").is_none(), "{health}");
        node.load("lost").await;
        assert_eq!(node.search("lost").await.1["total_hits"], DOCS);
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("dir");
    for entry in std::fs::read_dir(from).expect("dir") {
        let entry = entry.expect("entry");
        let to = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).expect("copy");
        }
    }
}

/// The other way out: the index's directory in the shard, put back from a backup.
#[tokio::test]
async fn a_damaged_index_is_whole_again_once_its_directory_is_restored() {
    let dir = tempfile::tempdir().expect("temp dir");
    let node = Node::start(dir.path()).await;
    node.load("part").await;
    node.kill();

    let file = files_of(&dir.path().join("data"), "part").remove(0);
    let index_dir = file.parent().unwrap();
    let backup = dir.path().join("backup");
    copy_dir(index_dir, &backup);
    overwrite_pages(&file);

    let node = Node::start(dir.path()).await;
    let health = node.health().await;
    assert_eq!(
        health["damaged_indexes"],
        json!([{"index": "part", "shards": 1}])
    );
    node.kill();

    std::fs::remove_dir_all(index_dir).expect("remove");
    copy_dir(&backup, index_dir);
    let node = Node::start(dir.path()).await;
    let health = node.health().await;
    assert_eq!(health["status"], "green", "{health}");
    let (status, answer) = node.search("part").await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["total_hits"], DOCS);
    let doc = json!({"id": "d0", "doc": {"title": "sea again"}});
    let (status, answer) = node.call(Method::PUT, "/api/part/document", doc).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

/// Health is asked by every tenant: each reads that the node is not well, and the names of its own
/// indexes only.
#[tokio::test]
async fn health_names_a_damaged_index_only_to_a_key_that_reaches_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let node = Node::start(dir.path()).await;
    for index in ["acme-books", "zeta-books"] {
        node.load(index).await;
    }
    node.kill();
    let data = dir.path().join("data");
    replace(&files_of(&data, "acme-books")[0]);
    replace(&files_of(&data, "zeta-books")[0]);

    let mut security = String::from("[security]\nenabled = true\n");
    let mut keys = Vec::new();
    for (label, scope) in [("operator", ""), ("acme", "allowed_indexes = [\"acme-*\"]")] {
        let role = if scope.is_empty() { "admin" } else { "reader" };
        let (key, hash) = keygen(dir.path(), role, label);
        security += &format!(
            "[[security.api_keys]]\nkey_hash_file = \"{}\"\nrole = \"{role}\"\nlabel = \"{label}\"\n{scope}\n",
            hash.display().to_string().replace('\\', "/"),
        );
        keys.push(key);
    }
    let node = Node::start_with(dir.path(), &security).await;

    let ask = async |key: Option<&str>| -> Value {
        let mut request = node.http.get(format!("{}/_cluster/health", node.url));
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        request
            .send()
            .await
            .expect("health")
            .json()
            .await
            .expect("json")
    };
    assert_eq!(ask(None).await, json!({"status": "yellow"}));
    let [acme, zeta] =
        ["acme-books", "zeta-books"].map(|index| json!({"index": index, "shards": 1}));
    let all = ask(Some(&keys[0])).await;
    assert_eq!(all["damaged_indexes"], json!([acme, zeta]), "{all}");
    let own = ask(Some(&keys[1])).await;
    assert_eq!(own["status"], "yellow", "{own}");
    assert_eq!(own["damaged_indexes"], json!([acme]), "{own}");
    assert!(!own.to_string().contains("zeta"), "{own}");
}

fn keygen(dir: &Path, role: &str, label: &str) -> (String, PathBuf) {
    let key = dir.join(format!("{label}.key"));
    let hash = dir.join(format!("{label}.hash"));
    let output = Command::new(env!("CARGO_BIN_EXE_cameodb"))
        .args(["keygen", "--role", role, "--label", label, "--key-out"])
        .arg(&key)
        .arg("--hash-out")
        .arg(&hash)
        .output()
        .expect("run keygen");
    assert!(output.status.success(), "{output:?}");
    let key = std::fs::read_to_string(&key).expect("key file");
    (key.trim().to_string(), hash)
}
