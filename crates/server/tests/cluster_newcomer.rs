//! What a cluster does with a node it has never known, through the real binary: nodes on loopback.
//! While the cluster holds an index the node is refused (ROADMAP V1), and by every member alike,
//! those that hold no part of that index too (ROADMAP AA23).

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use reqwest::{Client, Method};
use serde_json::{Value, json};

mod common;

/// On each node.
const SHARDS: u64 = 3;

struct Node {
    child: Child,
    url: String,
    http: Client,
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The command that runs a node of the cluster `members`, HTTP on `port` and cluster on `own`.
fn node(home: &Path, port: u16, own: u16, members: &[u16]) -> Command {
    let data = home.join("data");
    std::fs::create_dir_all(&data).expect("data dir");
    let data = data.display().to_string().replace('\\', "/");
    let members: Vec<String> = members
        .iter()
        .map(|port| format!("\"127.0.0.1:{port}\""))
        .collect();
    let members = members.join(", ");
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
cluster_name = "newcomer-test"
seed_nodes = [{members}]
cluster_nodes = [{members}]
psk = "2f1c0b3a5d7e9f2b4c6d8e0f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e2f4a6b"

[storage]
data_paths = ["{data}"]
num_shards_init = {SHARDS}
max_shards_per_node = {SHARDS}
"#
    );
    let config_path = home.join("cameodb.toml");
    std::fs::write(&config_path, config).expect("write config");
    let mut command = Command::new(env!("CARGO_BIN_EXE_cameodb"));
    command
        .arg("-c")
        .arg(&config_path)
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null());
    command
}

impl Node {
    async fn start(home: &Path, own: u16, members: &[u16]) -> Node {
        let (port, child) = common::start_node(|port| node(home, port, own, members)).await;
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

    /// Wait until the cluster is, as this node sees it, whole and made of `nodes` nodes.
    async fn sees(&self, nodes: u64, when: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, health) = self
                .call(Method::GET, "/_cluster/health", Value::Null)
                .await;
            if health["status"] == "green"
                && health["connected_nodes"] == nodes
                && health["total_nodes"] == nodes
                && health["cluster_total_shards"] == nodes * SHARDS
            {
                return;
            }
            assert!(Instant::now() < deadline, "{when}: {health}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Drop `index` with its schema: a node that keeps the schema holds the index still.
    async fn drop_index(&self, index: &str) {
        let path = format!("/api/{index}?delete_schema=true");
        let (status, gone) = self.call(Method::DELETE, &path, Value::Null).await;
        assert_eq!(status, 200, "{gone}");
    }

    async fn holds(&self, index: &str) -> bool {
        let (_, own) = self.call(Method::GET, "/_indexes", Value::Null).await;
        own["indexes"]
            .as_array()
            .expect("indexes")
            .iter()
            .any(|held| held["name"] == index)
    }
}

/// Run a node that is to be refused, and wait until it has stopped by itself.
async fn refused(home: &Path, own: u16, members: &[u16]) {
    let mut child = node(home, common::reserve_port(), own, members)
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn cameodb");
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll node") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the new node was not refused");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(!status.success(), "refused, and exited as if all was well");
}

/// An index made by one write is on the member that stored the document, and the other has never
/// heard of it. That one took the new node in where the first refused it, and kept the shards of a
/// node that had stopped: red in the end, a restart included.
#[tokio::test]
async fn a_member_without_the_index_leaves_a_refused_node_out_too() {
    let dir = tempfile::tempdir().expect("temp dir");
    let homes = ["first", "second", "third", "fourth"].map(|name| dir.path().join(name));
    let ports = homes.each_ref().map(|_| common::reserve_port());
    let members = &ports[..2];
    let (first, second) = tokio::join!(
        Node::start(&homes[0], ports[0], members),
        Node::start(&homes[1], ports[1], members),
    );
    tokio::join!(first.sees(2, "formed"), second.sees(2, "formed"));

    let one = json!({"id": "s1", "doc": {"title": "alone"}});
    let (status, stored) = first.call(Method::PUT, "/api/solo/document", one).await;
    assert_eq!(status, 200, "{stored}");
    // A commit is of the node it is sent to, and this does not know which one has the document.
    for node in [&first, &second] {
        let path = "/_admin/index/solo/commit";
        let (status, done) = node.call(Method::POST, path, json!({})).await;
        assert_eq!(status, 200, "{done}");
    }
    assert_ne!(
        first.holds("solo").await,
        second.holds("solo").await,
        "one member holds the index, or this shows nothing"
    );

    // Two new nodes, the first of them started twice: it knows the members then.
    for (start, new) in [(1, 2), (2, 2), (3, 3)] {
        refused(&homes[new], ports[new], members).await;
        let when = format!("after start {start}");
        for (n, node) in [&first, &second].into_iter().enumerate() {
            node.sees(2, &when).await;
            let search = json!({"query": "title:alone"});
            let (status, found) = node.call(Method::POST, "/api/solo/search", search).await;
            assert_eq!(status, 200, "{when}: {found}");
            assert_eq!(found["total_hits"], 1, "{when}: {found}");
            let nodes = json!({"contacted": 2, "failed": []});
            assert_eq!(found["stats"]["nodes"], nodes, "{when}: {found}");

            // A new index asks every member, those it only waits for too.
            let index = format!("made-{start}-{n}");
            let doc = json!({"id": "d1", "doc": {"title": "new"}});
            let path = format!("/api/{index}/document");
            let (status, stored) = node.call(Method::PUT, &path, doc).await;
            assert_eq!(status, 200, "{when}: {stored}");
            node.drop_index(&index).await;
        }
        let held = [first.holds("solo").await, second.holds("solo").await];
        assert_ne!(held[0], held[1], "{when}");
    }

    // With the index gone there is no ground to refuse it, and the same node is taken in.
    second.drop_index("solo").await;
    let third = Node::start(&homes[2], ports[2], members).await;
    for node in [&first, &second, &third] {
        node.sees(3, "with no index left").await;
    }
}
