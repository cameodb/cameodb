//! An index adopted by a tenant, and released, through the real binary (R7).
//!
//! The owner of an index is stamped from the key that creates it and kept by every later
//! change. An index the operator loaded, or a key with no tenant made, belonged to nobody for
//! good. `PUT /_tenants/{t}/indexes/{index}` gives it an owner and `DELETE` takes it back, as a
//! schema change that moves `tenant` alone; these tests check that the change is reached from the
//! route, that the ceilings and both scopes hold it, and that the owner it leaves is the one every
//! listing reports.

use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

mod common;

/// A node with indexes no tenant owns, and three tenants to give them to.
///
/// `publisher` takes `bulletin_*` and may own two indexes; `small` takes `small-*` and may
/// occupy one byte; `open` takes `other*`. `idle` declares no scope, so it takes `idle-*`.
struct TestNode {
    child: Child,
    url: String,
    /// Admin with no tenant: loads the data, which nobody then owns.
    operator: String,
    /// Provisioner with no bounds: the service.
    service: String,
    /// Provisioner held to `bulletin_*` by its own `allowed_indexes`.
    product: String,
    /// Writer in `publisher`: a data key, which manages nothing.
    clerk: String,
    _dir: tempfile::TempDir,
}

impl TestNode {
    async fn start() -> TestNode {
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).expect("data dir");

        let (operator, operator_hash) = keygen(dir.path(), "admin", "operator");
        let (service, service_hash) = keygen(dir.path(), "provisioner", "service");
        let (product, product_hash) = keygen(dir.path(), "provisioner", "product");
        let (clerk, clerk_hash) = keygen(dir.path(), "writer", "clerk");

        let config_for = |port: u16| {
            format!(
                r#"
[node]
label = "adoption-test"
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
key_hash_file = "{service_hash}"
role = "provisioner"
label = "service"

[[security.api_keys]]
key_hash_file = "{product_hash}"
role = "provisioner"
label = "product"
allowed_indexes = ["bulletin_*"]

[[security.api_keys]]
key_hash_file = "{clerk_hash}"
role = "writer"
label = "clerk"
tenant = "publisher"

[security.tenants.publisher]
max_indexes = 2
allowed_indexes = ["bulletin_*"]

[security.tenants.small]
max_bytes = 1
allowed_indexes = ["small-*"]

[security.tenants.open]
allowed_indexes = ["other*"]

[security.tenants.idle]
"#,
                data = posix(&data),
                operator_hash = posix(&operator_hash),
                service_hash = posix(&service_hash),
                product_hash = posix(&product_hash),
                clerk_hash = posix(&clerk_hash),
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
            clerk,
            _dir: dir,
        }
    }

    async fn write(&self, key: &str, index: &str) -> u16 {
        http()
            .put(format!("{}/api/{index}/document", self.url))
            .bearer_auth(key)
            .json(&json!({"id": "1", "doc": {"id": "1", "title": "a notice published once"}}))
            .send()
            .await
            .expect("write")
            .status()
            .as_u16()
    }

    /// `PUT` (adopt) or `DELETE` (release) `/_tenants/{tenant}/indexes/{index}`.
    async fn owner(&self, key: &str, adopt: bool, tenant: &str, index: &str) -> (u16, Value) {
        let url = format!("{}/_tenants/{tenant}/indexes/{index}", self.url);
        let request = if adopt {
            http().put(url)
        } else {
            http().delete(url)
        };
        let resp = request.bearer_auth(key).send().await.expect("owner");
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    /// The owner `/_indexes` reports for `index`.
    async fn listed_owner(&self, index: &str) -> Value {
        let listing: Value = http()
            .get(format!("{}/_indexes", self.url))
            .bearer_auth(&self.operator)
            .send()
            .await
            .expect("list")
            .json()
            .await
            .expect("listing");
        listing["indexes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["name"] == index)
            .map(|entry| entry["tenant"].clone())
            .unwrap_or_else(|| panic!("{index} is not listed: {listing}"))
    }

    async fn tenant_indexes(&self, tenant: &str) -> Value {
        let view: Value = http()
            .get(format!("{}/_tenants/{tenant}", self.url))
            .bearer_auth(&self.service)
            .send()
            .await
            .expect("tenant")
            .json()
            .await
            .expect("tenant view");
        view["indexes"].clone()
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Indexes loaded before their tenant existed are adopted, counted and listed as its own, and
/// released back to nobody; the ceilings and both scopes hold the adoption.
#[tokio::test]
async fn an_index_nobody_owns_is_adopted_and_released() {
    let node = TestNode::start().await;
    for index in [
        "bulletin_hr",
        "bulletin_it",
        "bulletin_de",
        "small-a",
        "other",
    ] {
        assert_eq!(node.write(&node.operator, index).await, 200, "{index}");
    }
    assert_eq!(node.listed_owner("bulletin_hr").await, Value::Null);

    // Adopted, once: the same request again changes nothing.
    let (status, body) = node
        .owner(&node.service, true, "publisher", "bulletin_hr")
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["tenant"], &body["unchanged"]),
        (&json!("publisher"), &json!(false))
    );
    let version = body["version"].as_u64().expect("a version");
    let (status, body) = node
        .owner(&node.service, true, "publisher", "bulletin_hr")
        .await;
    assert_eq!(
        (status, &body["unchanged"], body["version"].as_u64()),
        (200, &json!(true), Some(version)),
        "{body}"
    );
    assert_eq!(node.listed_owner("bulletin_hr").await, json!("publisher"));
    assert_eq!(
        node.tenant_indexes("publisher").await,
        json!(["bulletin_hr"])
    );

    // The index ceiling counts an adoption as it counts a mint.
    let (status, body) = node
        .owner(&node.service, true, "publisher", "bulletin_it")
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = node
        .owner(&node.service, true, "publisher", "bulletin_de")
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(detail(&body).contains("2 of 2"), "{body}");
    assert_eq!(node.listed_owner("bulletin_de").await, Value::Null);

    // The byte ceiling, measured at the adoption: the index alone is past it.
    let (status, body) = node.owner(&node.service, true, "small", "small-a").await;
    assert_eq!(status, 403, "{body}");
    assert!(detail(&body).contains("max_bytes"), "{body}");
    assert_eq!(node.listed_owner("small-a").await, Value::Null);

    // The tenant's scope, the caller's scope, a data key, and what does not exist.
    let (status, body) = node.owner(&node.service, true, "publisher", "other").await;
    assert_eq!(status, 400, "{body}");
    assert!(detail(&body).contains("bulletin_*"), "{body}");
    assert_eq!(
        node.owner(&node.product, true, "open", "other").await.0,
        403
    );
    assert_eq!(
        node.owner(&node.clerk, true, "publisher", "bulletin_de")
            .await
            .0,
        403
    );
    assert_eq!(
        node.owner(&node.service, true, "nobody", "other").await.0,
        404
    );
    assert_eq!(
        node.owner(&node.service, true, "open", "other-missing")
            .await
            .0,
        404
    );
    // A tenant that declares no scope takes the indexes named after it, and no other.
    let (status, body) = node.owner(&node.service, true, "idle", "other").await;
    assert_eq!(status, 400, "{body}");
    assert!(detail(&body).contains("idle-*"), "{body}");

    // Owned elsewhere: no other tenant's scope reaches the index, and a release by another
    // tenant is refused; the owner stays.
    assert_eq!(
        node.owner(&node.service, true, "open", "bulletin_hr")
            .await
            .0,
        400
    );
    assert_eq!(
        node.owner(&node.service, false, "open", "bulletin_hr")
            .await
            .0,
        409
    );
    assert_eq!(node.listed_owner("bulletin_hr").await, json!("publisher"));

    // Released: the index and its document stay, owned by nobody, and a release made again
    // changes nothing.
    let (status, body) = node
        .owner(&node.product, false, "publisher", "bulletin_hr")
        .await;
    assert_eq!((status, &body["tenant"]), (200, &Value::Null), "{body}");
    assert_eq!(
        node.owner(&node.service, false, "publisher", "bulletin_hr")
            .await
            .1["unchanged"],
        json!(true)
    );
    assert_eq!(node.listed_owner("bulletin_hr").await, Value::Null);
    assert_eq!(
        node.tenant_indexes("publisher").await,
        json!(["bulletin_it"])
    );
    let (status, body) = node.owner(&node.service, true, "open", "other").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(node.listed_owner("other").await, json!("open"));
    // Searched until the write's commit lands; the document stays through the release.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let hits: Value = http()
            .post(format!("{}/api/bulletin_hr/search", node.url))
            .bearer_auth(&node.operator)
            .json(&json!({"query": "*"}))
            .send()
            .await
            .expect("search")
            .json()
            .await
            .unwrap_or(Value::Null);
        if hits["total_hits"].as_u64() == Some(1) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the document is not found: {hits}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }

    // A freed slot is a slot: publisher holds one index again, so it takes another.
    assert_eq!(
        node.owner(&node.service, true, "publisher", "bulletin_de")
            .await
            .0,
        200
    );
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

fn detail(body: &Value) -> String {
    body["details"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .unwrap_or_default()
        .to_string()
}
