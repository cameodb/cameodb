//! A tenant administrator through the real binary (R9).
//!
//! A `provisioner` minted into a tenant administers that tenant alone: it reads the tenant
//! with its usage, and mints, re-scopes and revokes the tenant's keys — other administrators
//! included — within `max_keys`. What widens a reach stays the provisioning service's. The unit
//! tests cover the store and the loader; these check that the routes reach them.

use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

mod common;

/// A node that manages tenant files, with an operator and a provisioning service.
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
label = "tenant-admin-test"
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

/// The service creates a tenant and mints its first administrator; the administrator reads its
/// tenant and usage, mints a maintainer and a writer, re-scopes and revokes, meets `max_keys`,
/// and rotates itself through a second administrator — and is refused everything that widens a
/// reach, another tenant, and every data route.
#[tokio::test]
async fn a_tenant_administrator_manages_its_own_keys() {
    let node = TestNode::start().await;
    let (status, body) = node
        .call(
            &node.service,
            "PUT",
            "/_tenants/acme",
            Some(json!({"max_keys": 3})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = node
        .call(&node.service, "PUT", "/_tenants/beta", Some(json!({})))
        .await;
    assert_eq!(status, 200, "{body}");
    let (admin, admin_id) = node
        .mint(
            &node.service,
            "acme",
            json!({"role": "provisioner", "label": "it@acme.com"}),
        )
        .await;

    // Its tenant, with its usage.
    let (status, view) = node.call(&admin, "GET", "/_tenants/acme", None).await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["max_keys"], json!(3));
    assert_eq!(view["usage"], json!({"indexes": 0, "bytes": 0}));
    let (_, listing) = node.call(&admin, "GET", "/_tenants", None).await;
    let names: Vec<&str> = listing["tenants"]
        .as_array()
        .expect("tenants")
        .iter()
        .filter_map(|t| t["tenant"].as_str())
        .collect();
    assert_eq!(names, ["acme"]);

    // A maintainer it mints declares an index, which the usage then counts.
    let (maintainer, _) = node
        .mint(
            &admin,
            "acme",
            json!({"role": "maintainer", "label": "ops"}),
        )
        .await;
    let schema = json!({"fields": {"t": {"name": "t", "field_type": "text", "indexed": true}}});
    let (status, body) = node
        .call(&maintainer, "PUT", "/api/acme-docs/_config", Some(schema))
        .await;
    assert_eq!(status, 200, "{body}");
    let (_, view) = node.call(&admin, "GET", "/_tenants/acme", None).await;
    assert_eq!(view["indexes"], json!(["acme-docs"]));
    assert_eq!(view["usage"]["indexes"], json!(1));

    // A writer, re-scoped in place, within the tenant and never past it.
    let (writer, writer_id) = node
        .mint(
            &admin,
            "acme",
            json!({"role": "writer", "allowed_indexes": ["acme-docs"]}),
        )
        .await;
    let doc = json!({"id": "1", "doc": {"id": "1", "t": "a"}});
    let write = |key: String, index: &'static str| {
        let node = &node;
        let doc = doc.clone();
        async move {
            node.call(&key, "PUT", &format!("/api/{index}/document"), Some(doc))
                .await
                .0
        }
    };
    assert_eq!(write(writer.clone(), "acme-docs").await, 200);
    // The written document reaches the usage once it is on disk.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let (_, view) = node.call(&admin, "GET", "/_tenants/acme", None).await;
        if view["usage"]["bytes"].as_u64().unwrap_or(0) > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no bytes counted: {view}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let key_path = format!("/_tenants/acme/keys/{writer_id}");
    let (status, body) = node
        .call(
            &admin,
            "PATCH",
            &key_path,
            Some(json!({"allowed_indexes": ["acme-wiki"]})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(write(writer.clone(), "acme-docs").await, 403);
    let (status, body) = node
        .call(
            &admin,
            "PATCH",
            &key_path,
            Some(json!({"allowed_indexes": ["beta-docs"]})),
        )
        .await;
    assert_eq!(status, 403, "{body}");

    // `max_keys`: the administrator, the maintainer and the writer fill the tenant's three.
    let (status, body) = node
        .call(
            &admin,
            "POST",
            "/_tenants/acme/keys",
            Some(json!({"role": "reader"})),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(body.to_string().contains("3 of 3"), "{body}");
    let (status, body) = node.call(&admin, "DELETE", &key_path, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(write(writer, "acme-wiki").await, 401);

    // Refused: what widens a reach, another tenant, no-tenant keys, groups, and data.
    for (method, path, body) in [
        ("PUT", "/_tenants/acme", Some(json!({"max_keys": 9}))),
        ("DELETE", "/_tenants/acme", None),
        ("PUT", "/_tenants/acme/indexes/acme-docs", None),
        ("DELETE", "/_tenants/acme/indexes/acme-docs", None),
        ("GET", "/_tenants/beta", None),
        (
            "POST",
            "/_tenants/beta/keys",
            Some(json!({"role": "reader"})),
        ),
        ("GET", "/_keys", None),
        ("POST", "/_keys", Some(json!({"role": "reader"}))),
        ("GET", "/_groups", None),
        (
            "PUT",
            "/_groups/mine",
            Some(json!({"indexes": ["acme-docs"]})),
        ),
        ("POST", "/api/acme-docs/search", Some(json!({"query": "*"}))),
        ("GET", "/_admin/memory", None),
        (
            "POST",
            "/_tenants/acme/keys",
            Some(json!({"role": "admin"})),
        ),
    ] {
        let (status, answer) = node.call(&admin, method, path, body).await;
        assert_eq!(status, 403, "{method} {path}: {answer}");
    }

    // Rotation: a second administrator, which revokes the first.
    let (second, _) = node
        .mint(
            &admin,
            "acme",
            json!({"role": "provisioner", "label": "it2@acme.com"}),
        )
        .await;
    let (status, body) = node
        .call(
            &second,
            "DELETE",
            &format!("/_tenants/acme/keys/{admin_id}"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        node.call(&admin, "GET", "/_tenants/acme", None).await.0,
        401
    );
    assert_eq!(
        node.call(&second, "GET", "/_tenants/acme", None).await.0,
        200
    );
    // The service keeps every tenant.
    assert_eq!(
        node.call(&node.service, "GET", "/_tenants/beta", None)
            .await
            .0,
        200
    );
    assert_eq!(
        node.call(&node.operator, "GET", "/_tenants/acme", None)
            .await
            .0,
        200
    );
}

/// An administrator whose key expires makes no other administrator that outlasts it: not by a
/// mint, nor by resuming one or putting its expiry off, which two could otherwise do for each
/// other. The keys of people and services it mints are not held to its expiry.
#[tokio::test]
async fn an_expiring_administrator_leaves_no_administrator_that_outlasts_it() {
    let node = TestNode::start().await;
    let (status, body) = node
        .call(&node.service, "PUT", "/_tenants/acme", Some(json!({})))
        .await;
    assert_eq!(status, 200, "{body}");
    let own = "2999-06-01T00:00:00Z";
    let administrator =
        |expires_at: Value| json!({"role": "provisioner", "expires_at": expires_at});
    let (boss, boss_id) = node
        .mint(&node.service, "acme", administrator(json!(own)))
        .await;
    let (_, standing_id) = node
        .mint(&node.service, "acme", json!({"role": "provisioner"}))
        .await;

    for spec in [
        json!({"role": "provisioner"}),
        administrator(json!("2999-06-01T00:00:01Z")),
    ] {
        let (status, body) = node
            .call(&boss, "POST", "/_tenants/acme/keys", Some(spec))
            .await;
        assert_eq!(status, 403, "{body}");
        assert!(body.to_string().contains(own), "{body}");
    }
    node.mint(&boss, "acme", administrator(json!(own))).await;
    let (deputy, deputy_id) = node
        .mint(&boss, "acme", administrator(json!("2999-01-01T00:00:00Z")))
        .await;
    node.mint(&boss, "acme", json!({"role": "writer"})).await;

    for (caller, key_id, change, expected) in [
        (&boss, &deputy_id, json!({"expires_at": null}), 403),
        (
            &boss,
            &deputy_id,
            json!({"expires_at": "2999-07-01T00:00:00Z"}),
            403,
        ),
        (
            &boss,
            &deputy_id,
            json!({"expires_at": "2999-02-01T00:00:00Z"}),
            200,
        ),
        // The deputy, whose key ends sooner, does not lengthen the one that made it.
        (&deputy, &boss_id, json!({"expires_at": null}), 403),
        (
            &deputy,
            &boss_id,
            json!({"expires_at": "2999-07-01T00:00:00Z"}),
            403,
        ),
        // One that never expires may be suspended, and is the service's to resume, unless it is
        // given an end within the administrator's own.
        (&boss, &standing_id, json!({"disabled": true}), 200),
        (&boss, &standing_id, json!({"disabled": false}), 403),
        (&node.service, &standing_id, json!({"disabled": false}), 200),
        (&boss, &standing_id, json!({"disabled": true}), 200),
        (
            &boss,
            &standing_id,
            json!({"disabled": false, "expires_at": own}),
            200,
        ),
        (&node.service, &boss_id, json!({"expires_at": null}), 200),
        (&boss, &deputy_id, json!({"expires_at": null}), 200),
    ] {
        let (status, body) = node
            .call(
                caller,
                "PATCH",
                &format!("/_tenants/acme/keys/{key_id}"),
                Some(change.clone()),
            )
            .await;
        assert_eq!(status, expected, "{key_id} {change}: {body}");
    }
    // Its own expiry gone, it makes one that never ends.
    node.mint(&boss, "acme", json!({"role": "provisioner"}))
        .await;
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
