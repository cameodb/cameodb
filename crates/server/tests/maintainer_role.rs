//! The `maintainer` role through the real binary (R8).
//!
//! A maintainer reads, writes, and declares, changes and drops indexes, within its scope; it
//! cannot run the node or manage keys. The unit tests cover the role table and the gate. These
//! check that the role is reached from a key file `keygen` wrote, that an index a tenant's
//! maintainer declares is stamped and counted as the tenant's, and that an override to `writer`
//! withholds index administration on the index it names.

use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

mod common;

/// A node with an operator and two maintainers.
///
/// `keeper` is in tenant `acme`, which declares no scope and may own one index, so it reaches
/// `acme-*` alone. `librarian` has no tenant; its own list holds it to `docs-*`, and an override
/// holds it to `writer` on `docs-audit`.
struct TestNode {
    child: Child,
    url: String,
    operator: String,
    keeper: String,
    librarian: String,
    _dir: tempfile::TempDir,
}

impl TestNode {
    async fn start() -> TestNode {
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).expect("data dir");

        let (operator, operator_hash) = keygen(dir.path(), "admin", "operator");
        let (keeper, keeper_hash) = keygen(dir.path(), "maintainer", "keeper");
        let (librarian, librarian_hash) = keygen(dir.path(), "maintainer", "librarian");

        let config_for = |port: u16| {
            format!(
                r#"
[node]
label = "maintainer-test"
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

[security]
enabled = true

[[security.api_keys]]
key_hash_file = "{operator_hash}"
role = "admin"
label = "operator"

[[security.api_keys]]
key_hash_file = "{keeper_hash}"
role = "maintainer"
label = "keeper"
tenant = "acme"

[[security.api_keys]]
key_hash_file = "{librarian_hash}"
role = "maintainer"
label = "librarian"
allowed_indexes = ["docs-*"]
index_overrides = {{ "docs-audit" = "writer" }}

[security.tenants.acme]
max_indexes = 1
"#,
                data = posix(&data),
                operator_hash = posix(&operator_hash),
                keeper_hash = posix(&keeper_hash),
                librarian_hash = posix(&librarian_hash),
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
            keeper,
            librarian,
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

    async fn declare(&self, key: &str, index: &str) -> (u16, Value) {
        let schema = json!({
            "fields": {
                "id": {"name": "id", "field_type": "text", "indexed": true},
                "title": {"name": "title", "field_type": "text", "indexed": true},
            }
        });
        self.call(key, "PUT", &format!("/api/{index}/_config"), Some(schema))
            .await
    }

    async fn drop_index(&self, key: &str, index: &str) -> u16 {
        self.call(
            key,
            "DELETE",
            &format!("/api/{index}?delete_schema=true"),
            None,
        )
        .await
        .0
    }

    /// The owner `/_indexes` reports for `index`.
    async fn listed_owner(&self, index: &str) -> Value {
        let (_, listing) = self.call(&self.operator, "GET", "/_indexes", None).await;
        listing["indexes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["name"] == index)
            .map(|entry| entry["tenant"].clone())
            .unwrap_or_else(|| panic!("{index} is not listed: {listing}"))
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A tenant's maintainer declares, changes and drops its own indexes, stamped and counted as
/// the tenant's; a maintainer with no tenant is held by its list and its override; neither runs
/// the node or manages keys.
#[tokio::test]
async fn a_maintainer_administers_the_indexes_in_its_scope() {
    let node = TestNode::start().await;

    // Declared, stamped with the tenant, changed.
    let (status, body) = node.declare(&node.keeper, "acme-docs").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.listed_owner("acme-docs").await, json!("acme"));
    let (status, body) = node
        .call(
            &node.keeper,
            "PATCH",
            "/api/acme-docs/_schema",
            Some(json!({"field_updates": {"title": false}})),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    // Counted against the tenant's ceiling; held to `acme-*`, the scope of a tenant that
    // declares none.
    let (status, body) = node.declare(&node.keeper, "acme-more").await;
    assert_eq!(status, 403, "{body}");
    assert!(body.to_string().contains("1 of 1"), "{body}");
    assert_eq!(node.declare(&node.keeper, "wiki").await.0, 403);

    // Neither the node nor the keys.
    for (method, path) in [
        ("GET", "/_admin/memory"),
        ("POST", "/_admin/index/acme-docs/commit"),
        ("GET", "/_keys"),
        ("GET", "/_tenants/acme"),
    ] {
        let (status, body) = node.call(&node.keeper, method, path, None).await;
        assert_eq!(status, 403, "{method} {path}: {body}");
    }

    // Dropped, which frees the tenant's slot.
    assert_eq!(node.drop_index(&node.keeper, "acme-docs").await, 200);
    let (status, body) = node.declare(&node.keeper, "acme-more").await;
    assert_eq!(status, 200, "{body}");

    // A maintainer with no tenant: its list bounds it, and the index it declares has no owner.
    let (status, body) = node.declare(&node.librarian, "docs-hr").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.listed_owner("docs-hr").await, Value::Null);
    assert_eq!(node.declare(&node.librarian, "acme-x").await.0, 403);

    // An override to `writer` withholds index administration on its index, and leaves writing.
    assert_eq!(node.declare(&node.librarian, "docs-audit").await.0, 403);
    let (status, body) = node.declare(&node.operator, "docs-audit").await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = node
        .call(
            &node.librarian,
            "PUT",
            "/api/docs-audit/document",
            Some(json!({"id": "1", "doc": {"id": "1", "title": "kept"}})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.drop_index(&node.librarian, "docs-audit").await, 403);
    assert_eq!(node.drop_index(&node.librarian, "docs-hr").await, 200);
}

/// Mint a key with the shipped `keygen`, returning the token and the path to its digest.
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
