//! CameoDB Studio and the Console through the real binary (Z5, Z8): their files are served to anyone,
//! what they show is not, a node told not to serve one of them has no such routes, and changed files
//! are served in place of Studio's until something says they should not be. Two nodes are in
//! `mcp_texts.rs`.

use std::path::Path;
use std::process::{Child, Command, Stdio};

use reqwest::{Client, Response, header};
use serde_json::{Value, json};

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

    async fn text(&self, path: &str) -> String {
        let response = self.get(path).await;
        assert_eq!(response.status(), 200, "{path}");
        response.text().await.expect("body")
    }

    async fn put_files(&self, body: Value) -> (u16, Value) {
        let request = http()
            .put(format!("{}/_studio/files", self.url))
            .json(&body);
        let response = request.send().await.expect("request");
        let status = response.status().as_u16();
        (status, response.json().await.expect("JSON"))
    }

    async fn health(&self, key: Option<&str>) -> Value {
        let mut request = http().get(format!("{}/_cluster/health", self.url));
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.expect("request");
        response.json().await.expect("JSON")
    }

    /// `cameodb studio …` against this node, as an operator types it: what it printed, or the
    /// reason it failed.
    fn studio(&self, key: Option<&str>, args: &[&str]) -> Result<String, String> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cameodb"));
        command
            .arg("studio")
            .args(args)
            .args(["--connect", &self.url])
            .env_remove("CAMEODB_API_KEY")
            .env_remove("CAMEODB_API_KEY_FILE");
        if let Some(key) = key {
            command.env("CAMEODB_API_KEY", key);
        }
        let output = command.output().expect("run the client");
        let text = |bytes| String::from_utf8(bytes).expect("UTF-8");
        if output.status.success() {
            Ok(text(output.stdout))
        } else {
            Err(text(output.stderr))
        }
    }

    fn studio_json(&self, key: Option<&str>, args: &[&str]) -> Value {
        let said = self
            .studio(key, args)
            .unwrap_or_else(|err| panic!("{args:?}: {err}"));
        serde_json::from_str(&said).unwrap_or_else(|err| panic!("{args:?}: {err} in {said}"))
    }
}

fn keygen(dir: &Path, role: &str) -> (String, String) {
    let (hash, key) = (
        dir.join(format!("{role}.hash")),
        dir.join(format!("{role}.key")),
    );
    let minted = Command::new(env!("CARGO_BIN_EXE_cameodb"))
        .args(["keygen", "--role", role, "--label", role])
        .arg("--hash-out")
        .arg(&hash)
        .arg("--key-out")
        .arg(&key)
        .output()
        .expect("keygen");
    assert!(minted.status.success(), "{minted:?}");
    let config = format!(
        "[[security.api_keys]]\nkey_hash_file = \"{}\"\nrole = \"{role}\"\nlabel = \"{role}\"\n",
        hash.display().to_string().replace('\\', "/")
    );
    let key = std::fs::read_to_string(&key).expect("key");
    (key.trim().to_string(), config)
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
async fn a_node_with_keys_serves_its_pages_to_anyone_and_its_data_to_nobody() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (key, keys) = keygen(dir.path(), "reader");
    let node = Node::start(dir.path(), &format!("[security]\nenabled = true\n{keys}")).await;

    // Every way in leads to a page, by an address that holds behind a proxy's path.
    for (path, to) in [
        ("/", "studio/"),
        ("/studio", "studio/"),
        ("/console", "console/"),
    ] {
        let response = node.get(path).await;
        assert_eq!(response.status(), 307, "{path}");
        assert_eq!(header(&response, header::LOCATION), to);
    }
    for (path, kind, holds) in [
        ("/studio/", "text/html", "studio.js"),
        ("/studio/index.html", "text/html", "studio.js"),
        ("/studio/ui.js", "text/javascript", "'use strict'"),
        ("/studio/studio.js", "text/javascript", "'use strict'"),
        ("/studio/ui.css", "text/css", "--accent"),
        ("/studio/studio.css", "text/css", ".record"),
        ("/studio/favicon.svg", "image/svg+xml", "<svg"),
        ("/console/", "text/html", "console.js"),
        ("/console/ui.js", "text/javascript", "'use strict'"),
        ("/console/console.js", "text/javascript", "'use strict'"),
        ("/console/code.js", "text/javascript", "'use strict'"),
        ("/console/agents.js", "text/javascript", "'use strict'"),
        ("/console/files.js", "text/javascript", "'use strict'"),
        ("/console/console.css", "text/css", ".nside"),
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

    for path in [
        "/studio/secrets.txt",
        "/studio/..%2Fcameodb.toml",
        "/studio/console.js",
        "/console/studio.js",
        "/console/..%2Fcameodb.toml",
    ] {
        assert_eq!(node.get(path).await.status(), 404, "{path}");
    }

    // What the page asks for is refused without the key, and answered with it.
    assert_eq!(node.get("/_indexes").await.status(), 401);
    let listed = http()
        .get(format!("{}/_indexes", node.url))
        .bearer_auth(&key)
        .send()
        .await
        .expect("request");
    assert_eq!(listed.status(), 200);
}

/// Each page is switched off by itself, `/` leads to the one there is, and the node says which
/// those are.
#[tokio::test]
async fn a_node_told_not_to_serve_a_page_has_no_such_routes() {
    let studio = ["/studio", "/studio/", "/studio/studio.js", "/_studio/files"];
    let console = ["/console", "/console/", "/console/console.js"];
    for (config, off, home, pages) in [
        (
            "[studio]\nenabled = false\n",
            &studio[..],
            Some("console/"),
            json!(["console"]),
        ),
        (
            "[console]\nenabled = false\n",
            &console[..],
            Some("studio/"),
            json!(["studio"]),
        ),
        (
            "[studio]\nenabled = false\n[console]\nenabled = false\n",
            &[&studio[..], &console[..]].concat(),
            None,
            Value::Null,
        ),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let node = Node::start(dir.path(), config).await;
        for path in studio.iter().chain(&console) {
            let status = node.get(path).await.status().as_u16();
            assert_eq!(status == 404, off.contains(path), "{path}: {config}");
        }
        let root = node.get("/").await;
        match home {
            Some(to) => assert_eq!(header(&root, header::LOCATION), to, "{config}"),
            None => assert_eq!(root.status(), 404),
        }
        assert_eq!(node.health(None).await["pages"], pages, "{config}");
        assert_eq!(node.get("/_indexes").await.status(), 200);
    }
}

/// Who asks decides which pages they are told of: the Console is of use to a key that may manage the
/// node. The node goes by its label, which nobody without a key is told.
#[tokio::test]
async fn a_key_is_told_the_nodes_label_and_the_pages_it_can_use() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (admin, admins) = keygen(dir.path(), "admin");
    let (reader, readers) = keygen(dir.path(), "reader");
    let config =
        format!("[node]\nlabel = \" workbench \"\n[security]\nenabled = true\n{admins}{readers}");
    let node = Node::start(dir.path(), &config).await;
    let nobody = node.health(None).await;
    assert_eq!(nobody, json!({"status": nobody["status"]}));
    for (key, pages) in [
        (&admin, json!(["studio", "console"])),
        (&reader, json!(["studio"])),
    ] {
        let told = node.health(Some(key)).await;
        assert_eq!(told["pages"], pages);
        assert_eq!(told["node_label"], json!("workbench"));
        // Two bytes in Base36: three characters, or four.
        let name = told["node_name"].as_str().expect("a name");
        assert!((3..=4).contains(&name.len()), "{told}");
    }
}

/// A folder pulled, changed and pushed is what the node serves; what it came with stays in reach,
/// and comes back.
#[tokio::test]
async fn changed_files_are_served_in_place_of_the_nodes_own() {
    let dir = tempfile::tempdir().expect("tempdir");
    let node = Node::start(dir.path(), "").await;
    let folder = dir.path().join("look");
    let look = folder.to_str().expect("UTF-8");
    let (page, script) = (
        node.text("/studio/").await,
        node.text("/studio/ui.js").await,
    );

    let said = node.studio(None, &["pull", look]).expect("pull");
    assert!(said.contains("files written to"), "{said}");
    assert_eq!(
        std::fs::read_to_string(folder.join("index.html")).unwrap(),
        page
    );
    let icon = node.get("/studio/favicon.ico").await.bytes().await.unwrap();
    assert_eq!(std::fs::read(folder.join("favicon.ico")).unwrap(), icon);
    // Sent back as it is, nothing is changed.
    let status = node.studio_json(None, &["push", look]);
    assert_eq!(
        (&status["revision"], &status["served"]),
        (&json!(0), &Value::Null)
    );

    let font = [0x77, 0x4f, 0x46, 0x32, 0x00, 0xff, 0xfe];
    let mine = script.replacen("'use strict'", "'use strict'; /* ours */", 1);
    std::fs::write(folder.join("custom.css"), "body { --mine: 1; }\n").unwrap();
    std::fs::write(folder.join("ui.js"), &mine).unwrap();
    std::fs::write(folder.join("ours.woff2"), font).unwrap();
    std::fs::write(folder.join(".DS_Store"), "x").unwrap();
    let tag = header(&node.get("/studio/ui.js").await, header::ETAG).to_string();
    let pushed = node.studio_json(None, &["push", look]);
    assert_eq!(
        (&pushed["revision"], &pushed["served"], &pushed["warnings"]),
        (&json!(1), &json!(true), &json!([])),
        "{pushed}"
    );
    let changed = |view: &Value| -> Vec<String> {
        let files = view["files"].as_array().expect("files").iter();
        let changed = files.filter(|file| file["changed"] == json!(true));
        changed
            .map(|file| file["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(changed(&pushed), ["custom.css", "ours.woff2", "ui.js"]);

    // To anyone, under the same policy, and new to a browser that has the old one.
    let served = http()
        .get(format!("{}/studio/ui.js", node.url))
        .header(header::IF_NONE_MATCH, tag)
        .send()
        .await
        .expect("request");
    assert_eq!(served.status(), 200);
    assert!(header(&served, header::CONTENT_SECURITY_POLICY).contains("script-src 'self';"));
    assert_eq!(served.text().await.unwrap(), mine);
    let served = node.get("/studio/ours.woff2").await;
    assert_eq!(header(&served, header::CONTENT_TYPE), "font/woff2");
    assert_eq!(served.bytes().await.unwrap(), &font[..]);
    assert_eq!(node.text("/studio/").await, page);

    // The way back in when a change broke Studio: the Console loads none of them, not even in place
    // of a file the two share.
    assert_eq!(node.text("/console/ui.js").await, script);
    for path in ["/console/ours.woff2", "/console/custom.css"] {
        assert_eq!(node.get(path).await.status(), 404, "{path}");
    }

    // A folder that is behind, and one that never saw the node's files, replace nothing.
    let (status, _) = node
        .put_files(json!({"files": {"custom.css": "b {}"}}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(node.text("/studio/ui.js").await, script);
    std::fs::write(folder.join("custom.css"), "i {}").unwrap();
    let refused = node.studio(None, &["push", look]).expect_err("behind");
    assert!(refused.contains("412"), "{refused}");
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("custom.css"), "u {}").unwrap();
    let refused = node
        .studio(None, &["push", other.to_str().unwrap()])
        .expect_err("new");
    assert!(refused.contains("not pulled"), "{refused}");
    // Nor does a pull write over what was changed in the folder.
    let refused = node.studio(None, &["pull", look]).expect_err("differs");
    assert!(refused.contains("custom.css"), "{refused}");
    assert_eq!(
        std::fs::read_to_string(folder.join("custom.css")).unwrap(),
        "i {}"
    );

    // Refused, with the reason, and nothing changed.
    for (body, expected, reason) in [
        (json!({"files": {"notes.txt": "x"}}), 400, "the types are"),
        (json!({"files": {"a/b.js": "x"}}), 400, "no folders"),
        (
            json!({"files": {"a.png": {"base64": "%"}}}),
            400,
            "not base64",
        ),
        (
            json!({"files": {"a.js": "x"}, "fingerprint": "of another"}),
            409,
            "another version",
        ),
        (json!({"files": {}, "accept": true}), 400, "send one of"),
        (json!({}), 400, "send one of"),
        (json!({"restore": 9}), 400, "9"),
    ] {
        let (status, answer) = node.put_files(body.clone()).await;
        assert_eq!(status, expected, "{body}: {answer}");
        assert!(answer.to_string().contains(reason), "{body}: {answer}");
    }

    node.studio_json(None, &["restore", "--revision", "1", "--if-match", "2"]);
    assert_eq!(node.text("/studio/ui.js").await, mine);
    // After a restart as before it.
    drop(node);
    let node = Node::start(dir.path(), "").await;
    assert_eq!(node.text("/studio/ui.js").await, mine);
    let reset = node.studio_json(None, &["reset"]);
    assert_eq!(changed(&reset), [""; 0]);
    assert_eq!(node.text("/studio/ui.js").await, script);
    assert_eq!(node.get("/studio/ours.woff2").await.status(), 404);
    let kept: Vec<_> = reset["history"].as_array().unwrap().iter().collect();
    assert_eq!(
        kept[0]["files"],
        json!(["custom.css", "ours.woff2", "ui.js"])
    );
}

/// Whoever reached a node without keys could change its Studio, and a script in it would be given
/// the keys that were made afterwards.
#[tokio::test]
async fn files_changed_without_a_key_wait_for_an_admin_once_there_are_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let node = Node::start(dir.path(), "").await;
    let own = node.text("/studio/custom.css").await;
    let (status, _) = node
        .put_files(json!({"files": {"custom.css": "b {}"}}))
        .await;
    assert_eq!(
        (status, node.text("/studio/custom.css").await),
        (200, "b {}".to_string())
    );
    drop(node);

    let (admin, admins) = keygen(dir.path(), "admin");
    let (reader, readers) = keygen(dir.path(), "reader");
    let keys = format!("[security]\nenabled = true\n{admins}{readers}");
    let node = Node::start(dir.path(), &keys).await;
    assert_eq!(node.text("/studio/custom.css").await, own);
    let status = node.studio_json(Some(&admin), &["status"]);
    assert_eq!(
        (&status["served"], &status["why_not"]),
        (&json!(false), &json!("made_without_key"))
    );
    // Seen by the admin, and by nobody who is not one.
    let folder = dir.path().join("kept");
    let kept = folder.to_str().expect("UTF-8");
    let said = node.studio(Some(&admin), &["pull", kept]).expect("pull");
    assert!(said.contains("not served"), "{said}");
    assert_eq!(
        std::fs::read_to_string(folder.join("custom.css")).unwrap(),
        "b {}"
    );
    for args in [&["status"][..], &["push", kept], &["accept"], &["reset"]] {
        let refused = node.studio(Some(&reader), args).expect_err("a reader");
        assert!(refused.contains("403"), "{args:?}: {refused}");
    }
    assert_eq!(node.get("/_studio/files").await.status(), 401);

    let accepted = node.studio_json(Some(&admin), &["accept"]);
    assert_eq!(
        (&accepted["served"], &accepted["revision"]),
        (&json!(true), &json!(2))
    );
    assert_eq!(node.text("/studio/custom.css").await, "b {}");
}
