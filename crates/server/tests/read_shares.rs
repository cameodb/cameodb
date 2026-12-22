//! Read shares through the real binary (R10).
//!
//! A tenant's keys reach their tenant's scope with their own role. `read_shares` gives them
//! `read` on indexes past it — a catalogue the service publishes, another tenant's index — and
//! nothing more: no write, no schema change, no drop. Shares stay out of the overlap check, so
//! two tenants may read one index. The unit tests cover the loader and the gate; these check
//! that the routes reach them.

use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

mod common;

/// A node that manages tenant files, with an operator, a provisioning service, and a
/// provisioner bounded to two tenants' indexes.
struct TestNode {
    child: Child,
    url: String,
    operator: String,
    service: String,
    /// Provisioner held to `acme-*` and `beta-*` by its own `allowed_indexes`.
    product: String,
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
        let (product, product_hash) = keygen(dir.path(), "provisioner", "product");

        let config_for = |port: u16| {
            format!(
                r#"
include = ["keys.d/*.toml"]

[node]
label = "read-shares-test"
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

[security.managed_files]
dir = "keys.d"
keys = "keys.toml"
tenant = "tenant-{{tenant}}.toml"
groups = "groups.toml"

[[security.api_keys]]
key_hash_file = "{operator_hash}"
role = "admin"
label = "operator"

[[security.api_keys]]
key_hash_file = "{service_hash}"
role = "provisioner"
label = "service"

[[security.api_keys]]
key_hash_file = "{product_hash}"
role = "provisioner"
label = "product"
allowed_indexes = ["acme-*", "beta-*"]
"#,
                data = posix(&data),
                operator_hash = posix(&operator_hash),
                service_hash = posix(&service_hash),
                product_hash = posix(&product_hash),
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
            product,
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

    /// Mint a key in `tenant`, returning the key and its id.
    async fn mint(&self, caller: &str, tenant: &str, spec: Value) -> (String, String) {
        let (status, body) = self
            .call(
                caller,
                "POST",
                &format!("/_tenants/{tenant}/keys"),
                Some(spec),
            )
            .await;
        assert_eq!(status, 201, "{body}");
        (
            body["key"].as_str().expect("key").to_string(),
            body["key_id"].as_str().expect("key_id").to_string(),
        )
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Polls a search of `index` until it answers `status` with `hits`, or gives up.
async fn search_until(node: &TestNode, key: &str, index: &str, status: u16, hits: u64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let (got, body) = node
            .call(
                key,
                "POST",
                &format!("/api/{index}/search"),
                Some(json!({"query": "*"})),
            )
            .await;
        if got == status && (status != 200 || body["total_hits"].as_u64() == Some(hits)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "search of {index}: {got} {body}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

/// Two tenants read one shared index and change nothing in it; the share is listed, set only
/// within the caller's scope, never by a tenant administrator, and removed by an empty list.
#[tokio::test]
async fn a_shared_index_is_read_by_two_tenants_and_changed_by_neither() {
    let node = TestNode::start().await;
    let doc = json!({"id": "1", "doc": {"id": "1", "t": "a published notice"}});
    for index in ["catalog", "acme-docs"] {
        let (status, body) = node
            .call(
                &node.operator,
                "PUT",
                &format!("/api/{index}/document"),
                Some(doc.clone()),
            )
            .await;
        assert_eq!(status, 200, "{index}: {body}");
    }

    for tenant in ["acme", "beta"] {
        let (status, body) = node
            .call(
                &node.service,
                "PUT",
                &format!("/_tenants/{tenant}"),
                Some(json!({"read_shares": ["catalog"]})),
            )
            .await;
        assert_eq!(status, 200, "{tenant}: {body}");
        assert_eq!(body["read_shares"], json!(["catalog"]), "{body}");
    }
    let (acme, acme_id) = node
        .mint(&node.service, "acme", json!({"role": "maintainer"}))
        .await;
    let (beta, _) = node
        .mint(&node.service, "beta", json!({"role": "reader"}))
        .await;

    // Read by both, listed, and changed by neither.
    search_until(&node, &acme, "catalog", 200, 1).await;
    search_until(&node, &beta, "catalog", 200, 1).await;
    let (_, listing) = node.call(&acme, "GET", "/_indexes", None).await;
    let names: Vec<&str> = listing["indexes"]
        .as_array()
        .expect("indexes")
        .iter()
        .filter_map(|index| index["name"].as_str())
        .collect();
    assert!(names.contains(&"catalog"), "{listing}");
    assert!(names.contains(&"acme-docs"), "{listing}");
    for (method, path, body) in [
        ("PUT", "/api/catalog/document", Some(doc.clone())),
        ("PUT", "/api/catalog/_config", Some(json!({"fields": {}}))),
        ("DELETE", "/api/catalog", None),
    ] {
        let (status, answer) = node.call(&acme, method, path, body).await;
        assert_eq!(status, 403, "{method} {path}: {answer}");
        assert!(
            answer.to_string().contains("read share of tenant 'acme'"),
            "{answer}"
        );
    }
    // Its own scope keeps the key's role.
    let (status, body) = node
        .call(&acme, "PUT", "/api/acme-docs/document", Some(doc.clone()))
        .await;
    assert_eq!(status, 200, "{body}");

    // Set within the caller's scope only, and never by the tenant's administrator.
    let (status, body) = node
        .call(
            &node.product,
            "PUT",
            "/_tenants/acme",
            Some(json!({"read_shares": ["catalog"]})),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    let (administrator, _) = node
        .mint(&node.service, "acme", json!({"role": "provisioner"}))
        .await;
    let (status, body) = node
        .call(
            &administrator,
            "PUT",
            "/_tenants/acme",
            Some(json!({"read_shares": ["catalog"]})),
        )
        .await;
    assert_eq!(status, 403, "{body}");

    // A key minted with no list reaches what its tenant does, the shares too: the caller must
    // reach them, as when it names them. The product's service reaches `acme-*` alone.
    for spec in [
        json!({"role": "reader", "allowed_indexes": ["catalog"]}),
        json!({"role": "reader"}),
    ] {
        let (status, body) = node
            .call(&node.product, "POST", "/_tenants/acme/keys", Some(spec))
            .await;
        assert_eq!(status, 403, "{body}");
        assert!(body.to_string().contains("catalog"), "{body}");
    }
    let (_, within_id) = node
        .mint(
            &node.product,
            "acme",
            json!({"role": "reader", "allowed_indexes": ["acme-*"]}),
        )
        .await;

    // Nor does it give use back to a key it could not mint: it may end that key's use, or bring
    // its expiry forward, and not resume it or put its expiry off. One within its scope, it may.
    let patch = async |caller: &str, key_id: &str, change: Value| {
        node.call(
            caller,
            "PATCH",
            &format!("/_tenants/acme/keys/{key_id}"),
            Some(change),
        )
        .await
    };
    for (key_id, restored) in [(&acme_id, 403), (&within_id, 200)] {
        for (change, expected) in [
            (json!({"disabled": true}), 200),
            (json!({"disabled": false}), restored),
            (json!({"expires_at": "2999-06-01T00:00:00Z"}), 200),
            (json!({"expires_at": "2999-01-01T00:00:00Z"}), 200),
            (json!({"expires_at": "2999-03-01T00:00:00Z"}), restored),
            (json!({"expires_at": null}), restored),
        ] {
            let (status, body) = patch(&node.product, key_id, change.clone()).await;
            assert_eq!(status, expected, "{key_id} {change}: {body}");
        }
    }
    let (status, body) = patch(
        &node.service,
        &acme_id,
        json!({"disabled": false, "expires_at": null}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    // Its administrator reaches all of it, and still mints without a list.
    node.mint(&administrator, "acme", json!({"role": "reader"}))
        .await;

    // A suspended tenant is resumed on the same terms: all its keys come back, and one with no
    // list reaches the share. The product's service may suspend it, and not resume it.
    for (caller, disabled, expected) in [
        (&node.product, true, 200),
        (&node.product, false, 403),
        (&node.service, false, 200),
        // Resumed already, saying so again gives nothing back.
        (&node.product, false, 200),
    ] {
        let (status, body) = node
            .call(
                caller,
                "PUT",
                "/_tenants/acme",
                Some(json!({"disabled": disabled})),
            )
            .await;
        assert_eq!(status, expected, "{disabled}: {body}");
    }

    // Removed by an empty list: acme no longer reaches it, beta still does.
    let (status, body) = node
        .call(
            &node.service,
            "PUT",
            "/_tenants/acme",
            Some(json!({"read_shares": []})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.get("read_shares").is_none(), "{body}");
    search_until(&node, &acme, "catalog", 403, 0).await;
    // Within the service's scope again, the tenant is its to suspend and resume.
    for disabled in [true, false] {
        let (status, body) = node
            .call(
                &node.product,
                "PUT",
                "/_tenants/acme",
                Some(json!({"disabled": disabled})),
            )
            .await;
        assert_eq!(status, 200, "{disabled}: {body}");
    }
    search_until(&node, &beta, "catalog", 200, 1).await;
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
