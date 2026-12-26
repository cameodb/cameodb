//! What a cluster does with a node it has never known, through the real binary: nodes on loopback.
//! While the cluster holds an index the node is refused (ROADMAP V1), and by every member alike,
//! those that hold no part of that index too (ROADMAP AA23). A new node stops then, unless the
//! index was dropped while the member that refuses it was away (ROADMAP AA26); a node of another
//! cluster goes on, and so do the members it refuses in turn (ROADMAP AA24), whether or not they
//! ever held an index, and one that is configured with another name (ROADMAP AA27).

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use reqwest::{Client, Method};
use serde_json::{Value, json};

mod common;

/// On each node.
const SHARDS: u64 = 3;

const NAME: &str = "newcomer-test";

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

/// The command that runs a node of the cluster `members` and of that `name`, HTTP on `port` and
/// cluster on `own`.
fn node(home: &Path, port: u16, own: u16, members: &[u16], name: &str) -> Command {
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
cluster_name = "{name}"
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
        Self::start_as(NAME, home, own, members).await
    }

    async fn start_as(name: &str, home: &Path, own: u16, members: &[u16]) -> Node {
        let (port, child) = common::start_node(|port| node(home, port, own, members, name)).await;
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
        self.sees_of(nodes, nodes, when).await;
    }

    /// As [`sees`](Self::sees), with only `connected` of the nodes there.
    async fn sees_of(&self, connected: u64, nodes: u64, when: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, health) = self
                .call(Method::GET, "/_cluster/health", Value::Null)
                .await;
            if (health["status"] == "green") == (connected == nodes)
                && health["connected_nodes"] == connected
                && health["total_nodes"] == nodes
                && health["cluster_total_shards"] == nodes * SHARDS
            {
                return;
            }
            assert!(Instant::now() < deadline, "{when}: {health}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// What health says of the cluster's ID, once it is there.
    async fn cluster_id(&self) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let path = "/_cluster/health";
            let (_, health) = self.call(Method::GET, path, Value::Null).await;
            if let Some(id) = health["cluster_id"].as_str() {
                return id.to_string();
            }
            assert!(Instant::now() < deadline, "no ID: {health}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait until this node names one node it leaves out, for a reason that says `reason`, and
    /// counts `connected` of its two members.
    async fn leaves_out_one(&self, reason: &str, connected: u64) {
        self.leaves_out_one_of(reason, connected, 2).await;
    }

    /// As [`leaves_out_one`](Self::leaves_out_one), of a cluster of `nodes`.
    async fn leaves_out_one_of(&self, reason: &str, connected: u64, nodes: u64) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let path = "/_cluster/health";
            let (_, health) = self.call(Method::GET, path, Value::Null).await;
            let named = health["nodes_not_ready"].as_array();
            if named.is_some_and(|named| {
                let said = |node: &Value| node["reason"].as_str().unwrap().contains(reason);
                named.len() == 1 && said(&named[0])
            }) && health["total_nodes"] == nodes
                && health["connected_nodes"] == connected
                && health["cluster_total_shards"] == nodes * SHARDS
            {
                return;
            }
            assert!(Instant::now() < deadline, "{reason}: {health}");
            tokio::time::sleep(Duration::from_millis(50)).await;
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

/// Write one document, searchable, to a new index of the cluster `nodes`, and say which of them
/// holds it: one, as an index made by a write is where its documents are.
async fn write_one(index: &str, nodes: &[&Node]) -> usize {
    let one = json!({"id": "s1", "doc": {"title": "alone"}});
    let path = format!("/api/{index}/document");
    let (status, stored) = nodes[0].call(Method::PUT, &path, one).await;
    assert_eq!(status, 200, "{stored}");
    let mut holders = Vec::new();
    for (n, node) in nodes.iter().enumerate() {
        // Of the node it is sent to.
        let path = format!("/_admin/index/{index}/commit");
        let (status, done) = node.call(Method::POST, &path, json!({})).await;
        assert_eq!(status, 200, "{done}");
        if node.holds(index).await {
            holders.push(n);
        }
    }
    assert_eq!(holders.len(), 1, "one holds it, or this shows nothing");
    holders[0]
}

/// Run a node that is to be refused, and wait until it has stopped by itself.
async fn refused(home: &Path, own: u16, members: &[u16]) {
    let mut child = node(home, common::reserve_port(), own, members, NAME)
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

    write_one("solo", &[&first, &second]).await;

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

/// A member is away while the last index is dropped and a new node joins. It comes back with the
/// index, and refuses the new node before it hears of the drop; the new node stopped, every time.
#[tokio::test]
async fn a_member_that_missed_a_drop_stops_no_new_node() {
    let dir = tempfile::tempdir().expect("temp dir");
    let homes = ["first", "away", "new"].map(|name| dir.path().join(name));
    let ports = homes.each_ref().map(|_| common::reserve_port());
    let members = &ports[..2];
    let start = |n: usize| Node::start(&homes[n], ports[n], members);
    let (first, away) = tokio::join!(start(0), start(1));
    tokio::join!(first.sees(2, "formed"), away.sees(2, "formed"));
    let schema = json!({"fields": {"title": {"type": "text"}}});
    let (status, made) = first.call(Method::PUT, "/api/old/_config", schema).await;
    assert_eq!(status, 200, "{made}");
    assert!(away.holds("old").await, "or it has nothing to refuse on");

    drop(away);
    first.sees_of(1, 2, "one away").await;
    let path = "/api/old?delete_schema=true";
    let (status, gone) = first.call(Method::DELETE, path, Value::Null).await;
    assert_eq!(status, 503, "dropped here, and one was not told: {gone}");
    let mut new = start(2).await;
    tokio::join!(
        first.sees_of(2, 3, "a new node"),
        new.sees_of(2, 3, "a new node")
    );

    let away = start(1).await;
    for node in [&first, &away, &new] {
        node.sees(3, "back").await;
    }
    assert!(new.child.try_wait().expect("poll node").is_none());
    assert!(!away.holds("old").await, "it has finished the drop");
    let id = first.cluster_id().await;
    assert_eq!(new.cluster_id().await, id);
    assert_eq!(away.cluster_id().await, id);
    for (n, node) in [&first, &away, &new].into_iter().enumerate() {
        let doc = json!({"id": "d1", "doc": {"title": "new"}});
        let path = format!("/api/made-{n}/document");
        let (status, stored) = node.call(Method::PUT, &path, doc).await;
        assert_eq!(status, 200, "{stored}");
    }
}

/// Two clusters with the same name and key meet. The member that holds no document looked like a
/// new node to the other cluster's, and stopped when it was refused. It knows its cluster by its ID,
/// and leaves the other's node out by itself too: after a restart, with no other member there.
#[tokio::test]
async fn a_node_of_another_cluster_stops_no_member() {
    let dir = tempfile::tempdir().expect("temp dir");
    let homes = ["first", "second", "stranger"].map(|name| dir.path().join(name));
    let ports = homes.each_ref().map(|_| common::reserve_port());
    let members = &ports[..2];
    let theirs = {
        let alone = Node::start(&homes[2], ports[2], &ports[2..]).await;
        write_one("theirs", &[&alone]).await;
        alone.cluster_id().await
    };

    let start = |n: usize| Node::start(&homes[n], ports[n], members);
    let (first, second) = tokio::join!(start(0), start(1));
    tokio::join!(first.sees(2, "formed"), second.sees(2, "formed"));
    let holder = write_one("solo", &[&first, &second]).await;
    let empty = 1 - holder;
    let ours = first.cluster_id().await;
    assert_eq!(second.cluster_id().await, ours, "the member is told");
    assert_ne!(ours, theirs);
    let stranger = start(2).await;
    for node in [&first, &second] {
        node.leaves_out_one("belongs to another cluster", 2).await;
        let search = json!({"query": "*"});
        let (status, found) = node.call(Method::POST, "/api/solo/search", search).await;
        assert_eq!(status, 200, "{found}");
        assert_eq!(found["total_hits"], 1, "{found}");
    }

    drop((first, second));
    let alone = start(empty).await;
    alone.leaves_out_one("belongs to another cluster", 1).await;
    assert_eq!(alone.cluster_id().await, ours, "kept over a restart");
    let back = start(holder).await;
    for node in [&back, &alone] {
        node.leaves_out_one("belongs to another cluster", 2).await;
    }
    let search = json!({"query": "*"});
    let path = "/api/theirs/search";
    let (status, found) = stranger.call(Method::POST, path, search).await;
    assert_eq!(status, 200, "the stranger goes on as well: {found}");
    assert_eq!(found["hits"].as_array().expect("hits").len(), 1, "{found}");
    assert_eq!(stranger.cluster_id().await, theirs);
    drop(stranger);
    tokio::join!(alone.sees(2, "on their own"), back.sees(2, "on their own"));
}

/// A cluster has its ID once it is whole, with no index to make it, and a node that joins later is
/// told it. Without one its members stopped, any or all of them, when a node of another cluster
/// that holds an index refused them.
#[tokio::test]
async fn members_that_hold_no_index_go_on_beside_another_cluster() {
    let dir = tempfile::tempdir().expect("temp dir");
    let homes = ["first", "second", "third", "stranger"].map(|name| dir.path().join(name));
    let ports = homes.each_ref().map(|_| common::reserve_port());
    let members = &ports[..2];
    let theirs = {
        let alone = Node::start(&homes[3], ports[3], &ports[3..]).await;
        write_one("theirs", &[&alone]).await;
        alone.cluster_id().await
    };

    let start = |n: usize| Node::start(&homes[n], ports[n], members);
    let (first, second) = tokio::join!(start(0), start(1));
    tokio::join!(first.sees(2, "formed"), second.sees(2, "formed"));
    let ours = first.cluster_id().await;
    let third = start(2).await;
    let mut nodes = [first, second, third];
    for node in &nodes {
        node.sees(3, "joined").await;
        assert_eq!(node.cluster_id().await, ours);
    }
    assert_ne!(ours, theirs);

    let stranger = start(3).await;
    for node in &nodes {
        node.leaves_out_one_of("belongs to another cluster", 3, 3)
            .await;
    }
    // Refused by it at every meeting: enough of them for one that would stop to have done so.
    drop(stranger);
    let stranger = start(3).await;
    for node in &mut nodes {
        node.leaves_out_one_of("belongs to another cluster", 3, 3)
            .await;
        assert_eq!(node.cluster_id().await, ours);
        assert!(node.child.try_wait().expect("poll node").is_none());
    }
    assert_eq!(stranger.cluster_id().await, theirs);
}

/// A node that lists only the others is whole, as it sees it, while it is alone. It is no cluster
/// then: with an ID of its own it would stay apart from the ones it is configured for.
#[tokio::test]
async fn nodes_that_list_only_each_other_form_one_cluster() {
    let dir = tempfile::tempdir().expect("temp dir");
    let homes = ["first", "second"].map(|name| dir.path().join(name));
    let ports = homes.each_ref().map(|_| common::reserve_port());
    let first = Node::start(&homes[0], ports[0], &ports[1..]).await;
    first.sees(1, "alone").await;
    let second = Node::start(&homes[1], ports[1], &ports[..1]).await;
    tokio::join!(first.sees(2, "met"), second.sees(2, "met"));
    assert_eq!(first.cluster_id().await, second.cluster_id().await);
}

/// Two nodes with one key and two names became one cluster. Now neither takes the other in and
/// neither stops, and health says why, with an index held and without; started with the cluster's
/// name, the same node is one like any other.
#[tokio::test]
async fn a_node_with_another_cluster_name_is_left_out_and_goes_on() {
    let dir = tempfile::tempdir().expect("temp dir");
    let homes = ["first", "second", "misnamed"].map(|name| dir.path().join(name));
    let ports = homes.each_ref().map(|_| common::reserve_port());
    let members = &ports[..2];
    let start = |n: usize| Node::start(&homes[n], ports[n], members);
    let (first, second) = tokio::join!(start(0), start(1));
    tokio::join!(first.sees(2, "formed"), second.sees(2, "formed"));

    for holds_index in [false, true] {
        if holds_index {
            write_one("solo", &[&first, &second]).await;
        }
        let mut other = Node::start_as("another", &homes[2], ports[2], members).await;
        for node in [&first, &second] {
            node.leaves_out_one("cluster_name 'another'", 2).await;
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let path = "/_cluster/health";
            let (_, health) = other.call(Method::GET, path, Value::Null).await;
            let named = health["nodes_not_ready"].as_array().expect("a list");
            let ours = format!("cluster_name '{NAME}'");
            let said = |node: &Value| node["reason"].as_str().unwrap().contains(&ours);
            if named.len() == 2 && named.iter().all(said) {
                assert_eq!(health["cluster_total_shards"], SHARDS, "{health}");
                break;
            }
            assert!(Instant::now() < deadline, "{health}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(other.child.try_wait().expect("poll node").is_none());
        drop(other);
        tokio::join!(first.sees(2, "gone"), second.sees(2, "gone"));
    }

    refused(&homes[2], ports[2], members).await;
    let holder = if first.holds("solo").await {
        &first
    } else {
        &second
    };
    holder.drop_index("solo").await;
    let third = start(2).await;
    for node in [&first, &second, &third] {
        node.sees(3, "with the cluster's name").await;
    }
}
