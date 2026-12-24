//! CameoDB Studio through the real binary (Z5): its files are served to anyone, what they show is
//! not, and a node told not to serve them has no such routes.

use std::path::Path;
use std::process::{Child, Command, Stdio};

use reqwest::{Client, Response, header};

mod common;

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
    async fn start(dir: &Path, extra: &str) -> Node {
        let data = dir.join("data").display().to_string().replace('\\', "/");
        let path = dir.join("cameodb.toml");
        std::fs::create_dir_all(dir.join("data")).expect("data dir");
        let (port, child) = common::start_node(|port| {
            let config = format!(
                "[network.http]\nport = {port}\n[storage]\ndata_paths = [\"{data}\"]\n\
                 num_shards_init = 1\n{extra}"
            );
            std::fs::write(&path, config).expect("write config");
            let mut command = Command::new(env!("CARGO_BIN_EXE_cameodb"));
            command
                .arg("-c")
                .arg(&path)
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

    async fn get(&self, path: &str) -> Response {
        http()
            .get(format!("{}{path}", self.url))
            .send()
            .await
            .expect("request")
    }
}

fn http() -> Client {
    // The node's TLS stack is not involved, but the client builds one.
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

fn header(response: &Response, name: header::HeaderName) -> &str {
    response
        .headers()
        .get(&name)
        .unwrap_or_else(|| panic!("no {name}"))
        .to_str()
        .expect("text")
}

#[tokio::test]
async fn a_node_with_keys_serves_the_page_to_anyone_and_its_data_to_nobody() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hash = dir.path().join("reader.hash");
    let key = dir.path().join("reader.key");
    let minted = Command::new(env!("CARGO_BIN_EXE_cameodb"))
        .args(["keygen", "--role", "reader", "--label", "studio"])
        .arg("--hash-out")
        .arg(&hash)
        .arg("--key-out")
        .arg(&key)
        .output()
        .expect("keygen");
    assert!(minted.status.success(), "{minted:?}");
    let node = Node::start(
        dir.path(),
        &format!(
            "[security]\nenabled = true\n[[security.api_keys]]\nkey_hash_file = \"{}\"\n\
             role = \"reader\"\nlabel = \"studio\"\n",
            hash.display().to_string().replace('\\', "/")
        ),
    )
    .await;

    // Both ways in lead to the page, by an address that holds behind a proxy's path.
    for path in ["/", "/studio"] {
        let response = node.get(path).await;
        assert_eq!(response.status(), 307, "{path}");
        assert_eq!(header(&response, header::LOCATION), "studio/");
    }
    for (path, kind, holds) in [
        ("/studio/", "text/html", "studio.js"),
        ("/studio/index.html", "text/html", "studio.js"),
        ("/studio/studio.js", "text/javascript", "'use strict'"),
        ("/studio/agents.js", "text/javascript", "'use strict'"),
        ("/studio/studio.css", "text/css", "--accent"),
        ("/studio/favicon.svg", "image/svg+xml", "<svg"),
    ] {
        let response = node.get(path).await;
        assert_eq!(response.status(), 200, "{path}");
        assert!(header(&response, header::CONTENT_TYPE).starts_with(kind));
        assert_eq!(header(&response, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
        assert_eq!(header(&response, header::CACHE_CONTROL), "no-cache");
        let policy = header(&response, header::CONTENT_SECURITY_POLICY).to_string();
        assert!(policy.contains("script-src 'self';") && !policy.contains("unsafe"));
        assert!(
            response.text().await.expect("body").contains(holds),
            "{path}"
        );
    }

    // A browser that has the file is told so.
    let tag = header(&node.get("/studio/studio.js").await, header::ETAG).to_string();
    let again = http()
        .get(format!("{}/studio/studio.js", node.url))
        .header(header::IF_NONE_MATCH, tag)
        .send()
        .await
        .expect("request");
    assert_eq!(again.status(), 304);

    assert_eq!(node.get("/studio/secrets.txt").await.status(), 404);
    assert_eq!(node.get("/studio/..%2Fcameodb.toml").await.status(), 404);

    // What the page asks for is refused without the key, and answered with it.
    assert_eq!(node.get("/_indexes").await.status(), 401);
    let key = std::fs::read_to_string(&key).expect("key");
    let listed = http()
        .get(format!("{}/_indexes", node.url))
        .bearer_auth(key.trim())
        .send()
        .await
        .expect("request");
    assert_eq!(listed.status(), 200);
}

#[tokio::test]
async fn a_node_told_not_to_serve_studio_has_no_such_routes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let node = Node::start(dir.path(), "[studio]\nenabled = false\n").await;
    for path in ["/", "/studio", "/studio/", "/studio/studio.js"] {
        assert_eq!(node.get(path).await.status(), 404, "{path}");
    }
    assert_eq!(node.get("/_indexes").await.status(), 200);
}
