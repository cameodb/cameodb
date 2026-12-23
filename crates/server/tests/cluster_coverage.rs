//! What a cluster's search answer says of its shards, through the real binary: two nodes on
//! loopback. A shard that failed on a node that answered was left out of the count, and the
//! answer said every shard had responded with that shard's documents missing (ROADMAP OB34).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use reqwest::{Client, Method};
use serde_json::{Value, json};

mod common;

/// On each node.
const SHARDS: u64 = 3;
const DOCS: u64 = 300;

struct Node {
    child: Child,
    url: String,
    http: Client,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Node {
    async fn start(home: &Path, own: u16, cluster_ports: [u16; 2], streaming: bool) -> Node {
        let data = home.join("data").display().to_string().replace('\\', "/");
        let config_path = home.join("cameodb.toml");
        std::fs::create_dir_all(home.join("data")).expect("data dir");
        let members = cluster_ports
            .map(|port| format!("\"127.0.0.1:{port}\""))
            .join(", ");
        let (port, child) = common::start_node(|port| {
            let config = format!(
                r#"
[node]
profile = "local"

[network.http]
bind_address = "127.0.0.1"
port = {port}

[network.cluster]
enabled = true
bind_address = "127.0.0.1"
cluster_port = {own}
cluster_name = "coverage-test"
seed_nodes = [{members}]
cluster_nodes = [{members}]
psk = "6b1f0c3a5d7e9f2b4c6d8e0f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e2f4a6b"

[storage]
data_paths = ["{data}"]
num_shards_init = {SHARDS}
max_shards_per_node = {SHARDS}

[search]
enable_streaming_search = {streaming}
"#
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
        let _ = rustls::crypto::ring::default_provider().install_default();
        Node {
            child,
            url: format!("http://127.0.0.1:{port}"),
            http: Client::new(),
        }
    }

    async fn call(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let answer = self
            .http
            .request(method, format!("{}{path}", self.url))
            .json(&body)
            .send()
            .await
            .expect(path);
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or(Value::Null))
    }

    async fn joined(&self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let (_, health) = self
                .call(Method::GET, "/_cluster/health", Value::Null)
                .await;
            // Its own shards, and the other's in its map.
            if health["connected_nodes"] == 2 && health["cluster_total_shards"] == 2 * SHARDS {
                return;
            }
            assert!(Instant::now() < deadline, "never formed: {health}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn search(&self) -> Value {
        let query = json!({"query": "title:sea", "limit": 1});
        let (status, answer) = self.call(Method::POST, "/api/tides/search", query).await;
        assert_eq!(status, 200, "{answer}");
        answer
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn shards(answer: &Value) -> [u64; 3] {
    ["total", "responded", "failed"].map(|name| {
        answer["stats"]["shards"][name]
            .as_u64()
            .unwrap_or_else(|| panic!("no {name}: {answer}"))
    })
}

fn one_file_of(data: &Path) -> PathBuf {
    std::fs::read_dir(data)
        .expect("data")
        .map(|entry| entry.expect("entry").path().join("tides/store.redb"))
        .find(|file| file.exists())
        .expect("a shard holding the index")
}

async fn every_shard_is_accounted_for(streaming: bool) {
    let dir = tempfile::tempdir().expect("temp dir");
    let homes = ["first", "second"].map(|name| dir.path().join(name));
    let ports = [common::reserve_port(), common::reserve_port()];
    let (first, mut second) = tokio::join!(
        Node::start(&homes[0], ports[0], ports, streaming),
        Node::start(&homes[1], ports[1], ports, streaming),
    );
    tokio::join!(first.joined(), second.joined());

    let docs: Vec<Value> = (0..DOCS)
        .map(|n| json!({"id": format!("d{n}"), "doc": {"title": format!("sea {n}")}}))
        .collect();
    let (status, stored) = first
        .call(Method::POST, "/api/tides/_bulk", json!(docs))
        .await;
    assert_eq!(status, 200, "{stored}");
    for node in [&first, &second] {
        let (status, done) = node
            .call(Method::POST, "/_admin/index/tides/commit", json!({}))
            .await;
        assert_eq!(status, 200, "{done}");
    }

    for node in [&first, &second] {
        let whole = node.search().await;
        assert_eq!(whole["total_hits"], DOCS, "{whole}");
        assert_eq!(shards(&whole), [2 * SHARDS, 2 * SHARDS, 0]);
        assert_eq!(
            whole["stats"]["nodes"],
            json!({"contacted": 2, "failed": []})
        );
        assert!(whole.get("errors").is_none(), "{whole}");
    }

    // One shard of the second node loses its file: that node answers, without its documents.
    second.stop();
    std::fs::write(one_file_of(&homes[1].join("data")), b"not a database").expect("damage");
    let mut second = Node::start(&homes[1], ports[1], ports, streaming).await;
    tokio::join!(first.joined(), second.joined());
    for node in [&first, &second] {
        let part = node.search().await;
        assert!(part["total_hits"].as_u64() < Some(DOCS), "{part}");
        assert_eq!(shards(&part), [2 * SHARDS, 2 * SHARDS - 1, 1], "{part}");
        assert_eq!(part["stats"]["nodes"]["failed"], json!([]));
        let errors = part["errors"].to_string();
        assert!(errors.contains("'tides' is damaged"), "{part}");
        // Whose shard it is, when it is not the one's asked.
        assert_eq!(
            errors.contains("Remote node"),
            node.url == first.url,
            "{part}"
        );
    }

    // The whole node gone: every shard it held is missing.
    second.stop();
    let deadline = Instant::now() + Duration::from_secs(30);
    let without = loop {
        let answer = first.search().await;
        if answer["stats"]["nodes"]["failed"] != json!([]) {
            break answer;
        }
        assert!(Instant::now() < deadline, "{answer}");
    };
    assert_eq!(shards(&without), [2 * SHARDS, SHARDS, SHARDS], "{without}");
    let lost = without["stats"]["nodes"]["failed"][0].as_str().expect("id");
    assert!(without["errors"].to_string().contains(lost), "{without}");
}

#[tokio::test]
async fn a_cluster_search_accounts_for_every_shard() {
    every_shard_is_accounted_for(true).await;
}

#[tokio::test]
async fn a_cluster_search_without_streaming_accounts_for_every_shard() {
    every_shard_is_accounted_for(false).await;
}
