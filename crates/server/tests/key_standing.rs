//! Suspended and expiring keys through the real binary (R11).
//!
//! A key carries `disabled` and `expires_at`, and a tenant `disabled`; all are changed in place
//! through `PATCH` and `PUT`, so a holder keeps the key it has. Each is checked when a key
//! authenticates, against the clock: a suspended key, or one of a suspended tenant, is `403`,
//! an expired one `401`. The unit tests cover the loader, the gate and OAuth; these check that
//! the routes reach them.

use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

mod common;

/// A node that manages tenant files and keys, with an operator and a provisioning service.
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
label = "key-standing-test"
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

    /// Mint a key at `path`, returning the key and its id.
    async fn mint(&self, caller: &str, path: &str, spec: Value) -> (String, String) {
        let (status, body) = self.call(caller, "POST", path, Some(spec)).await;
        assert_eq!(status, 201, "{body}");
        (
            body["key"].as_str().expect("key").to_string(),
            body["key_id"].as_str().expect("key_id").to_string(),
        )
    }

    /// The status a search of `index` with `key` answers, and its message.
    async fn search(&self, key: &str, index: &str) -> (u16, String) {
        let (status, body) = self
            .call(
                key,
                "POST",
                &format!("/api/{index}/search"),
                Some(json!({"query": "*"})),
            )
            .await;
        let message = body["message"].as_str().unwrap_or_default().to_string();
        (status, message)
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An RFC 3339 instant `seconds` from now (negative: in the past).
fn from_now(seconds: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(seconds))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// A tenant administrator suspends and resumes one of its tenant's keys, and gives it an expiry
/// that ends it at its instant; the key is the same throughout. It never suspends itself.
#[tokio::test]
async fn a_key_is_suspended_resumed_and_expires_and_its_holder_keeps_it() {
    let node = TestNode::start().await;
    let doc = json!({"id": "1", "doc": {"id": "1", "t": "a notice"}});
    let (status, body) = node
        .call(&node.operator, "PUT", "/api/acme-docs/document", Some(doc))
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = node
        .call(&node.service, "PUT", "/_tenants/acme", Some(json!({})))
        .await;
    assert_eq!(status, 200, "{body}");
    let (boss, boss_id) = node
        .mint(
            &node.service,
            "/_tenants/acme/keys",
            json!({"role": "provisioner", "label": "boss"}),
        )
        .await;
    let (ana, ana_id) = node
        .mint(
            &boss,
            "/_tenants/acme/keys",
            json!({"role": "reader", "label": "ana"}),
        )
        .await;
    let ana_path = format!("/_tenants/acme/keys/{ana_id}");
    assert_eq!(node.search(&ana, "acme-docs").await.0, 200);

    // Suspended: refused 403, named; listed as such.
    let (status, body) = node
        .call(&boss, "PATCH", &ana_path, Some(json!({"disabled": true})))
        .await;
    assert_eq!(status, 200, "{body}");
    let listed = body["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|key| key["key_id"] == ana_id.as_str())
        .cloned()
        .unwrap();
    assert_eq!(listed["disabled"], true, "{listed}");
    let (status, message) = node.search(&ana, "acme-docs").await;
    assert_eq!(status, 403, "{message}");
    assert!(message.contains("suspended"), "{message}");

    // Never itself.
    let (status, body) = node
        .call(
            &boss,
            "PATCH",
            &format!("/_tenants/acme/keys/{boss_id}"),
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(status, 403, "{body}");

    // Resumed: the same key works again.
    let (status, body) = node
        .call(&boss, "PATCH", &ana_path, Some(json!({"disabled": false})))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.search(&ana, "acme-docs").await.0, 200);

    // An expiry a few seconds off: accepted until its instant, 401 from then on.
    let at = from_now(3);
    let (status, body) = node
        .call(&boss, "PATCH", &ana_path, Some(json!({"expires_at": at})))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.search(&ana, "acme-docs").await.0, 200);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let message = loop {
        let (status, message) = node.search(&ana, "acme-docs").await;
        if status == 401 {
            break message;
        }
        assert_eq!(status, 200, "{message}");
        assert!(
            std::time::Instant::now() < deadline,
            "the key never expired"
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    };
    assert!(message.contains(&format!("expired at {at}")), "{message}");

    // The expiry removed: the key works again, until revoked.
    let (status, body) = node
        .call(&boss, "PATCH", &ana_path, Some(json!({"expires_at": null})))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.search(&ana, "acme-docs").await.0, 200);

    // A patch naming nothing, a malformed time, and a key minted expired are refused.
    for patch in [json!({}), json!({"expires_at": "next week"})] {
        let (status, body) = node.call(&boss, "PATCH", &ana_path, Some(patch)).await;
        assert_eq!(status, 400, "{body}");
    }
    let (status, body) = node
        .call(
            &boss,
            "POST",
            "/_tenants/acme/keys",
            Some(json!({"role": "reader", "expires_at": from_now(-60)})),
        )
        .await;
    assert_eq!(status, 400, "{body}");
}

/// A suspended tenant's keys, its administrator's included, are refused until the provisioning
/// service resumes it; its keys and indexes stay. A key with no tenant is suspended through
/// /_keys the same way.
#[tokio::test]
async fn a_tenant_is_suspended_and_resumed_whole() {
    let node = TestNode::start().await;
    let doc = json!({"id": "1", "doc": {"id": "1", "t": "a notice"}});
    for index in ["acme-docs", "catalog"] {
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
    let (status, body) = node
        .call(&node.service, "PUT", "/_tenants/acme", Some(json!({})))
        .await;
    assert_eq!(status, 200, "{body}");
    let (boss, _) = node
        .mint(
            &node.service,
            "/_tenants/acme/keys",
            json!({"role": "provisioner", "label": "boss"}),
        )
        .await;
    let (ana, _) = node
        .mint(
            &node.service,
            "/_tenants/acme/keys",
            json!({"role": "writer", "label": "ana"}),
        )
        .await;

    let (status, body) = node
        .call(
            &node.service,
            "PUT",
            "/_tenants/acme",
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["disabled"], true, "{body}");
    let (status, message) = node.search(&ana, "acme-docs").await;
    assert_eq!(status, 403, "{message}");
    assert!(message.contains("tenant 'acme' is suspended"), "{message}");
    // Its administrator too: it cannot list, mint, or resume its tenant.
    let (status, _) = node.call(&boss, "GET", "/_tenants/acme", None).await;
    assert_eq!(status, 403);
    let (status, _) = node
        .call(
            &boss,
            "PUT",
            "/_tenants/acme",
            Some(json!({"disabled": false})),
        )
        .await;
    assert_eq!(status, 403);

    let (status, body) = node
        .call(
            &node.service,
            "PUT",
            "/_tenants/acme",
            Some(json!({"disabled": false})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.get("disabled").is_none(), "{body}");
    assert_eq!(body["keys"].as_array().map(Vec::len), Some(2), "{body}");
    assert_eq!(node.search(&ana, "acme-docs").await.0, 200);
    let (status, _) = node.call(&boss, "GET", "/_tenants/acme", None).await;
    assert_eq!(status, 200);

    // A key with no tenant, through /_keys.
    let (agent, agent_id) = node
        .mint(
            &node.service,
            "/_keys",
            json!({"role": "reader", "label": "agent", "allowed_indexes": ["catalog"]}),
        )
        .await;
    assert_eq!(node.search(&agent, "catalog").await.0, 200);
    let agent_path = format!("/_keys/{agent_id}");
    let (status, body) = node
        .call(
            &node.service,
            "PATCH",
            &agent_path,
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.search(&agent, "catalog").await.0, 403);
    let (status, body) = node
        .call(
            &node.service,
            "PATCH",
            &agent_path,
            Some(json!({"disabled": false, "allowed_indexes": ["catalog", "acme-docs"]})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.search(&agent, "catalog").await.0, 200);
    // `allowed_indexes: null` would widen the key to every index: refused, not read as that.
    let (status, _) = node
        .call(
            &node.service,
            "PATCH",
            &agent_path,
            Some(json!({"allowed_indexes": null})),
        )
        .await;
    assert!((400..500).contains(&status), "{status}");
    assert_eq!(node.search(&agent, "catalog").await.0, 200);
}

/// With authentication on, neither the host's name nor the page's origin is asked about: a web page
/// holds no key, and a node behind a public name needs no list of its names.
#[tokio::test]
async fn a_node_with_keys_answers_to_any_name() {
    let node = TestNode::start().await;
    let get = |key: Option<&str>| {
        let mut request = http()
            .get(format!("{}/_indexes", node.url))
            .header("host", "db.example.com");
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        request.send()
    };
    assert_eq!(
        get(Some(&node.operator)).await.expect("request").status(),
        200
    );
    assert_eq!(get(None).await.expect("request").status(), 401);

    let write = http()
        .post(format!("{}/api/docs/document/stream", node.url))
        .header("origin", "https://app.example.com")
        .bearer_auth(&node.operator)
        .body("{\"id\": \"a\", \"doc\": {\"t\": \"x\"}}\n")
        .send()
        .await
        .expect("request");
    assert_eq!(write.status(), 200);
}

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
