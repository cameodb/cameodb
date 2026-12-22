//! A tenant in a cluster, through the real binary: two nodes on loopback.
//!
//! Key files are each node's own, but the indexes a tenant owns are the cluster's, and one a
//! write made is held only by the nodes its documents went to.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

mod common;

const PSK: &str = "6b1f0c3a5d7e9f2b4c6d8e0f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e2f4a6b";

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
    /// One of two nodes that know each other at `cluster_ports`, `own` of them its own, with
    /// tenant files it manages and the operator key both share.
    async fn start(dir: &Path, name: &str, own: u16, cluster_ports: [u16; 2], hash: &Path) -> Node {
        let home = dir.join(name);
        let data = home.join("data");
        std::fs::create_dir_all(&data).expect("data dir");
        std::fs::create_dir_all(home.join("keys.d")).expect("keys.d");
        let members = cluster_ports
            .map(|port| format!("\"127.0.0.1:{port}\""))
            .join(", ");
        let config_path = home.join("cameodb.toml");
        let (port, child) = common::start_node(|port| {
            let config = format!(
                r#"
include = ["keys.d/*.toml"]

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
cluster_name = "tenant-cluster-test"
seed_nodes = [{members}]
cluster_nodes = [{members}]
psk = "{PSK}"

[storage]
data_paths = ["{data}"]
num_shards_init = 1
max_shards_per_node = 1

[security]
enabled = true

[security.managed_files]
dir = "keys.d"
keys = "keys.toml"
tenant = "tenant-{{tenant}}.toml"

[[security.api_keys]]
key_hash_file = "{hash}"
role = "admin"
label = "operator"
"#,
                data = posix(&data),
                hash = posix(hash),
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
            .bearer_auth(key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let resp = request.send().await.expect("request");
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    async fn lists(&self, key: &str, index: &str) -> bool {
        let (status, listing) = self.call(key, "GET", "/_indexes", None).await;
        assert_eq!(status, 200, "{listing}");
        listing["indexes"]
            .as_array()
            .expect("indexes")
            .iter()
            .any(|held| held["name"] == json!(index))
    }
}

/// A tenant is not deleted through a node that holds none of its indexes while another node
/// holds one: left without its owner, the index would count against nobody's quota, and a new
/// tenant of the name would find it its own. With a node down the question has no answer, and
/// is refused as one to ask again.
#[tokio::test]
async fn a_tenant_owning_an_index_on_another_node_is_not_deleted() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (operator, hash) = keygen(dir.path());
    let ports = [common::reserve_port(), common::reserve_port()];
    let (first, second) = tokio::join!(
        Node::start(dir.path(), "first", ports[0], ports, &hash),
        Node::start(dir.path(), "second", ports[1], ports, &hash),
    );
    let mut nodes = [first, second];

    // Whole before anything is written: a write that cannot ask every node is refused.
    let deadline = Instant::now() + Duration::from_secs(60);
    for node in &nodes {
        loop {
            let (_, status) = node.call(&operator, "GET", "/_cluster/health", None).await;
            if status["connected_nodes"] == json!(2) {
                break;
            }
            assert!(Instant::now() < deadline, "never formed: {status}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let (status, body) = node
            .call(&operator, "PUT", "/_tenants/acme", Some(json!({})))
            .await;
        assert_eq!(status, 200, "{body}");
    }

    // The tenant's own indexes, one document each, until one is held by a single node.
    let (status, minted) = nodes[0]
        .call(
            &operator,
            "POST",
            "/_tenants/acme/keys",
            Some(json!({"role": "writer", "label": "loader"})),
        )
        .await;
    assert_eq!(status, 201, "{minted}");
    let writer = minted["key"].as_str().expect("key").to_string();
    let mut found = None;
    for n in 0..30 {
        let index = format!("acme-{n}");
        let (status, body) = nodes[0]
            .call(
                &writer,
                "PUT",
                &format!("/api/{index}/document"),
                Some(json!({"id": format!("doc-{n}"), "doc": {"title": "a document"}})),
            )
            .await;
        assert!(status == 200 || status == 201, "{status} {body}");
        let held = [
            nodes[0].lists(&operator, &index).await,
            nodes[1].lists(&operator, &index).await,
        ];
        assert!(held[0] || held[1], "somebody holds {index}");
        if let Some(without) = held.iter().position(|holds| !holds) {
            found = Some((index, without));
            break;
        }
        // Held by both: dropped, so that no index either node lists is the tenant's.
        let (status, body) = nodes[0]
            .call(
                &operator,
                "DELETE",
                &format!("/api/{index}?delete_schema=true"),
                None,
            )
            .await;
        assert_eq!(status, 200, "{body}");
    }
    let (index, without) = found.expect("an index only one node holds");

    let (status, body) = nodes[without]
        .call(&operator, "DELETE", "/_tenants/acme", None)
        .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.to_string().contains(&index), "names the index: {body}");

    // Dropped everywhere, the tenant can go, from that node's files.
    let (status, body) = nodes[without]
        .call(
            &operator,
            "DELETE",
            &format!("/api/{index}?delete_schema=true"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = nodes[without]
        .call(&operator, "DELETE", "/_tenants/acme", None)
        .await;
    assert_eq!(status, 204, "{body}");

    // With the other node down, nobody can say what it holds.
    let (status, body) = nodes[without]
        .call(&operator, "PUT", "/_tenants/acme", Some(json!({})))
        .await;
    assert_eq!(status, 200, "{body}");
    let other = &mut nodes[1 - without];
    other.child.kill().expect("stop the other node");
    other.child.wait().expect("the other node exits");
    let (status, body) = nodes[without]
        .call(&operator, "DELETE", "/_tenants/acme", None)
        .await;
    assert_eq!(status, 503, "{body}");
    let (status, _) = nodes[without]
        .call(&operator, "GET", "/_tenants/acme", None)
        .await;
    assert_eq!(status, 200, "the tenant is still there");
}

fn keygen(dir: &Path) -> (String, PathBuf) {
    let key_path = dir.join("operator.key");
    let hash_path = dir.join("operator.hash");
    let output = Command::new(env!("CARGO_BIN_EXE_cameodb"))
        .args(["keygen", "--role", "admin", "--label", "operator"])
        .arg("--key-out")
        .arg(&key_path)
        .arg("--hash-out")
        .arg(&hash_path)
        .output()
        .expect("run keygen");
    assert!(output.status.success(), "keygen failed: {output:?}");
    let key = std::fs::read_to_string(&key_path).expect("the key");
    (key.trim().to_string(), hash_path)
}

fn http() -> reqwest::Client {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    reqwest::Client::new()
}

/// Paths go into a TOML string, where a Windows backslash would be an escape.
fn posix(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}
