//! The MCP texts edited through the API and the command line (Z3), through the real binary: two
//! nodes on loopback, where an edit made on one is what every node sends its clients, a node
//! that was down takes what it missed, and nobody but an administrator changes one. Studio's
//! changed files (Z5) go the same way, so they are here too.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

mod common;

const PSK: &str = "6b1f0c3a5d7e9f2b4c6d8e0f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e2f4a6b";
const LIMIT: &str = "tool.search_index.limit";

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
    /// One of two nodes that know each other at `ports`, `own` of them its own. Its data stays
    /// in `dir`, so starting it again is a restart.
    async fn start(dir: &Path, name: &str, own: u16, ports: [u16; 2]) -> Node {
        let home = dir.join(name);
        std::fs::create_dir_all(home.join("data")).expect("data dir");
        let members = ports.map(|port| format!("\"127.0.0.1:{port}\"")).join(", ");
        let config_path = home.join("cameodb.toml");
        let posix = |path: PathBuf| path.display().to_string().replace('\\', "/");
        let (port, child) = common::start_node(|port| {
            let config = format!(
                r#"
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
cluster_name = "mcp-texts-test"
seed_nodes = [{members}]
cluster_nodes = [{members}]
psk = "{PSK}"
[storage]
data_paths = ["{data}"]
num_shards_init = 1
[security]
enabled = true
[security.limits]
max_search_limit = 77
[[security.api_keys]]
key_hash_file = "{admin}"
role = "admin"
label = "operator"
[[security.api_keys]]
key_hash_file = "{reader}"
role = "reader"
label = "agent"
"#,
                data = posix(home.join("data")),
                admin = posix(dir.join("admin.hash")),
                reader = posix(dir.join("reader.hash")),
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
            .bearer_auth(key)
            .header("Accept", "application/json, text/event-stream");
        if let Some(body) = body {
            request = request.json(&body);
        }
        let resp = request.send().await.expect("request");
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    async fn rpc(&self, key: &str, method: &str) -> Value {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {}});
        self.call(key, "POST", "/mcp", Some(body)).await.1["result"].take()
    }

    async fn instructions(&self, key: &str) -> String {
        let answer = self.rpc(key, "initialize").await;
        answer["instructions"].as_str().unwrap().to_string()
    }

    /// `search_index`'s `limit`, as an agent is told of it.
    async fn limit(&self, key: &str) -> Value {
        let tools = self.rpc(key, "tools/list").await;
        let tools = tools["tools"].as_array().unwrap();
        let search = tools.iter().find(|tool| tool["name"] == "search_index");
        search.unwrap()["inputSchema"]["properties"]["limit"].clone()
    }

    /// What a tool answers, as the agent reads it.
    async fn tool(&self, key: &str, name: &str, arguments: Value) -> Value {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": name, "arguments": arguments}});
        let (_, mut answer) = self.call(key, "POST", "/mcp", Some(body)).await;
        let result = answer["result"].take();
        assert_eq!(result["isError"], json!(false), "{name}: {result}{answer}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    /// `cameodb mcp …` against this node, as an operator types it.
    fn cli(&self, key: &str, args: &[&str]) -> (bool, String) {
        self.run(key, &[&["mcp"], args].concat())
    }

    fn run(&self, key: &str, args: &[&str]) -> (bool, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_cameodb"))
            .args(args)
            .args(["--connect", &self.url])
            .env("CAMEODB_API_KEY", key)
            .env_remove("CAMEODB_API_KEY_FILE")
            .output()
            .expect("run the client");
        let said = [output.stdout, output.stderr].concat();
        (
            output.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }

    /// Wait until this node is connected to the other.
    async fn meets_the_other(&self, key: &str) {
        eventually("the nodes meet", async || {
            let (_, health) = self.call(key, "GET", "/_cluster/health", None).await;
            health["connected_nodes"] == json!(2)
        })
        .await;
    }
}

async fn eventually(what: &str, check: impl AsyncFn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !check().await {
        assert!(Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn keygen(dir: &Path, role: &str) -> String {
    let key = dir.join(format!("{role}.key"));
    let output = Command::new(env!("CARGO_BIN_EXE_cameodb"))
        .args(["keygen", "--role", role, "--label", role, "--key-out"])
        .arg(&key)
        .arg("--hash-out")
        .arg(dir.join(format!("{role}.hash")))
        .output()
        .expect("run keygen");
    assert!(output.status.success(), "keygen: {output:?}");
    std::fs::read_to_string(&key).unwrap().trim().to_string()
}

fn http() -> reqwest::Client {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    reqwest::Client::new()
}

#[tokio::test]
async fn an_edited_text_is_what_every_node_sends() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (admin, agent) = (keygen(dir.path(), "admin"), keygen(dir.path(), "reader"));
    let ports = [common::reserve_port(), common::reserve_port()];
    let (first, second) = tokio::join!(
        Node::start(dir.path(), "first", ports[0], ports),
        Node::start(dir.path(), "second", ports[1], ports),
    );
    tokio::join!(
        first.meets_the_other(&admin),
        second.meets_the_other(&admin)
    );
    let default = first.instructions(&agent).await;
    let path = |name: &str| format!("/_mcp/texts/{name}");

    // An argument's description, its bound filled in by the node that sends it, and nothing
    // else of the argument changed.
    let before = second.limit(&agent).await;
    let edit = json!({"text": "At most {{max_search_limit}} hits; ask for few."});
    let (status, body) = first.call(&admin, "PUT", &path(LIMIT), Some(edit)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["revision"], &body["nodes"], &body["warnings"]),
        (&json!(1), &json!(2), &json!([])),
        "{body}"
    );
    for node in [&first, &second] {
        let mut limit = node.limit(&agent).await;
        assert_eq!(limit["description"], "At most 77 hits; ask for few.");
        limit["description"] = before["description"].clone();
        assert_eq!(limit, before);
    }

    // The instructions, from the command line, through the other node.
    let (done, said) = second.cli(&admin, &["set", "instructions", "Search, then answer."]);
    assert!(done, "{said}");
    assert_eq!(first.instructions(&agent).await, "Search, then answer.");
    let (_, raw) = first.cli(&admin, &["show", "instructions", "--raw"]);
    assert_eq!(raw, "Search, then answer.\n");
    let (_, raw) = first.cli(&admin, &["show", "instructions", "--raw", "--default"]);
    assert_eq!(raw.trim_end(), default);
    let (_, listing) = first.cli(&admin, &["list", "--edited"]);
    assert_eq!(listing.matches("\"name\"").count(), 2, "{listing}");

    // A reader is sent the texts and may not read or change what is behind them.
    for (method, body) in [("GET", None), ("PUT", Some(json!({"text": "x"})))] {
        let (status, _) = first
            .call(&agent, method, &path("instructions"), body)
            .await;
        assert_eq!(status, 403);
    }
    let (status, _) = first.call(&agent, "GET", "/_mcp/texts", None).await;
    assert_eq!(status, 403);

    // The bound of each text is told with it, so an editor can say so before it is sent.
    let (_, listed) = first.call(&admin, "GET", "/_mcp/texts", None).await;
    let bound = |name: &str| {
        let texts = listed["texts"].as_array().expect("texts");
        let text = texts.iter().find(|text| text["name"] == name);
        text.expect(name)["max_bytes"].as_u64().expect("a bound") as usize
    };
    for name in ["instructions", "tool.search_index", LIMIT] {
        let edit = json!({"text": "x".repeat(bound(name) + 1)});
        let (status, body) = first.call(&admin, "PUT", &path(name), Some(edit)).await;
        assert_eq!(status, 400, "{name}: {body}");
    }
    assert!(bound("tool.search_index") > bound(LIMIT));

    // Refused, with the reason, and nothing changed.
    for (name, body, expected) in [
        ("instructions", json!({"text": "see {{syntaks}}"}), 400),
        ("instructions", json!({"text": " "}), 400),
        ("instructions", json!({}), 400),
        ("instructions", json!({"restore": 9}), 400),
        ("tool.nope", json!({"text": "x"}), 404),
    ] {
        let (status, answer) = first.call(&admin, "PUT", &path(name), Some(body)).await;
        assert_eq!(status, expected, "{answer}");
    }
    let (done, said) = first.cli(&admin, &["set", LIMIT, "Late.", "--if-match", "0"]);
    assert!(!done && said.contains("is at revision 1, not 0"), "{said}");

    // A node that is down misses an edit and a reset; the answer names it. Started again, it
    // has what it held before, and takes the rest.
    drop(second);
    eventually("the loss is seen", async || {
        let (_, health) = first.call(&admin, "GET", "/_cluster/health", None).await;
        health["connected_nodes"] == json!(1)
    })
    .await;
    let edit = json!({"text": "Edited while the other was down."});
    let (status, body) = first
        .call(&admin, "PUT", &path("tool.list_indexes"), Some(edit))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["nodes"], json!(1), "{body}");
    assert!(
        body["missed"][0]["node"]
            .as_str()
            .is_some_and(|node| !node.is_empty()),
        "{body}"
    );
    let (done, said) = first.cli(&admin, &["reset", "instructions"]);
    assert!(done, "{said}");

    let second = Node::start(dir.path(), "second", ports[1], ports).await;
    assert_eq!(
        second.limit(&agent).await["description"],
        "At most 77 hits; ask for few."
    );
    eventually("the restarted node catches up", async || {
        second.instructions(&agent).await == default
    })
    .await;
    let (_, tool) = second
        .call(&admin, "GET", &path("tool.list_indexes"), None)
        .await;
    assert_eq!(tool["text"], "Edited while the other was down.");

    // What was reset is still in the history, on either node.
    let (done, said) = second.cli(&admin, &["restore", "instructions", "--revision", "1"]);
    assert!(done, "{said}");
    assert_eq!(first.instructions(&agent).await, "Search, then answer.");
}

/// What the operator sets for all indexes and for one is what a call that does not say is
/// answered with, on every node, and never what a call that says is.
#[tokio::test]
async fn an_answer_shape_fills_in_what_a_call_leaves_out() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (admin, agent) = (keygen(dir.path(), "admin"), keygen(dir.path(), "reader"));
    let ports = [common::reserve_port(), common::reserve_port()];
    let (first, second) = tokio::join!(
        Node::start(dir.path(), "first", ports[0], ports),
        Node::start(dir.path(), "second", ports[1], ports),
    );
    tokio::join!(
        first.meets_the_other(&admin),
        second.meets_the_other(&admin)
    );
    let text = "word ".repeat(40);
    for index in ["books", "news"] {
        let docs: Vec<Value> = (0..12)
            .map(|n| {
                json!({"id": format!("{index}-{n}"),
                       "doc": {"title": format!("Title {n}"), "body": text}})
            })
            .collect();
        let path = format!("/api/{index}/_bulk");
        let (status, body) = first.call(&admin, "POST", &path, Some(json!(docs))).await;
        assert_eq!(status, 200, "{body}");
    }
    let all = json!({"index": "books", "query": "word"});
    for node in [&first, &second] {
        eventually("the documents are searched", async || {
            let both = json!({"indexes": ["books", "news"], "query": "word", "limit": 0});
            node.tool(&agent, "search_across_indexes", both).await["total_hits"] == json!(24)
        })
        .await;
    }

    // Nothing set: whole documents, ten of them, and no word of defaults.
    let plain = first.tool(&agent, "search_index", all.clone()).await;
    assert_eq!(plain["hits"].as_array().unwrap().len(), 10, "{plain}");
    let (_, nothing) = first.call(&admin, "GET", "/_mcp/shapes", None).await;
    assert_eq!(
        nothing,
        json!({"shapes": [], "defaults": {"limit": 10, "hints": true}})
    );
    assert_eq!(plain["hits"][0]["body"], json!(text));
    let described = json!({"index": "books"});
    let plain_description = first
        .tool(&agent, "describe_index", described.clone())
        .await;
    for (answer, keys) in [
        (&plain, ["defaults_applied", "note"]),
        (&plain_description, ["answer_defaults", "note"]),
    ] {
        assert!(keys.iter().all(|key| answer.get(key).is_none()), "{answer}");
    }

    // For all indexes, through the API; for one of them, from the command line, through the
    // other node, one setting at a time.
    let shape = json!({"shape": {"limit": 3, "chars": 20, "hints": false}});
    let (status, body) = first
        .call(&admin, "PUT", "/_mcp/shapes/*", Some(shape))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["revision"], &body["nodes"], &body["warnings"]),
        (&json!(1), &json!(2), &json!([])),
        "{body}"
    );
    let (done, said) = second.cli(
        &admin,
        &["shape", "set", "books", "--fields", "title,colour"],
    );
    assert!(done && said.contains("no field 'colour'"), "{said}");
    let (done, said) = second.cli(&admin, &["shape", "set", "books", "--note", "By edition."]);
    assert!(done, "{said}");

    for node in [&first, &second] {
        let answer = node.tool(&agent, "search_index", all.clone()).await;
        assert_eq!(answer["columns"], json!(["title"]), "{answer}");
        assert_eq!(answer["rows"].as_array().unwrap().len(), 3);
        assert_eq!(answer["total_hits"], json!(12));
        assert_eq!(
            answer["defaults_applied"],
            json!(["fields", "chars", "limit"])
        );
        assert_eq!(answer["note"], "By edition.");

        // The index without a record of its own takes the one for all.
        let news = json!({"index": "news", "query": "word"});
        let news = node.tool(&agent, "search_index", news).await;
        assert_eq!(news["defaults_applied"], json!(["chars", "limit"]));
        assert_eq!(news["hits"][0]["body"], json!(&text[..20]), "{news}");
        assert!(news.get("note").is_none());

        let mut description = node.tool(&agent, "describe_index", described.clone()).await;
        assert_eq!(
            description["answer_defaults"],
            json!({"fields": ["title", "colour"], "limit": 3, "chars": 20, "hints": false})
        );
        assert_eq!(description["note"], "By edition.");
        assert!(description.get("query_hints").is_none());
        assert!(description.get("tokenizer_hints").is_none());
        assert_eq!(description["fields"].take(), plain_description["fields"]);
    }

    // The call wins, setting by setting, inline or as an argument.
    let said = json!({"index": "books", "query": "word limit 1", "fields": ["id"], "chars": 9000});
    let answer = first.tool(&agent, "search_index", said).await;
    assert_eq!(answer["columns"], json!(["id"]));
    assert_eq!(answer["rows"].as_array().unwrap().len(), 1);
    assert!(answer.get("defaults_applied").is_none(), "{answer}");
    let whole = json!({"index": "books", "query": "word", "fields": ["*"], "chars": 9000});
    let answer = first.tool(&agent, "search_index", whole).await;
    assert_eq!(answer["hits"][0]["body"], json!(text), "{answer}");
    let count = json!({"index": "books", "query": "word", "limit": 0});
    let answer = first.tool(&agent, "search_index", count).await;
    assert!(answer.get("defaults_applied").is_none(), "{answer}");

    // Several searches say the note once; several indexes say whose is what.
    let several = json!({"index": "books", "queries": ["word", "title"]});
    let answer = second.tool(&agent, "search_index", several).await;
    assert_eq!(answer.to_string().matches("By edition.").count(), 1);
    let both = json!({"indexes": ["books", "news"], "query": "word"});
    let answer = second.tool(&agent, "search_across_indexes", both).await;
    assert_eq!(answer["hits"].as_array().unwrap().len(), 3, "{answer}");
    assert_eq!(
        answer["defaults_applied"],
        json!({"*": ["limit"], "books": ["fields", "chars"], "news": ["chars"]})
    );
    assert_eq!(answer["notes"], json!({"books": "By edition."}));
    for hit in answer["hits"].as_array().unwrap() {
        assert_eq!(
            hit.get("body").is_none(),
            hit["_index_source"] == "books",
            "{hit}"
        );
    }
    // Fields on both, whoever chose them, make one table.
    let table = json!({"indexes": ["books", {"index": "news", "fields": ["id"]}],
                       "query": "word", "limit": 24});
    let answer = first.tool(&agent, "search_across_indexes", table).await;
    // After the source, in the order the first hits carry them.
    let mut columns: Vec<&str> = answer["columns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(columns[0], "_index_source");
    columns.sort_unstable();
    assert_eq!(columns, ["_index_source", "id", "title"]);
    assert_eq!(answer["rows"].as_array().unwrap().len(), 24);

    // Fields the index no longer has are given up rather than answered with empty rows.
    let gone = json!({"shape": {"fields": ["colour"]}});
    let (_, body) = first
        .call(&admin, "PUT", "/_mcp/shapes/books", Some(gone))
        .await;
    assert_eq!(body["revision"], json!(3), "{body}");
    let answer = second.tool(&agent, "search_index", all.clone()).await;
    assert_eq!(
        answer["hits"][0]["title"].as_str().map(|t| &t[..5]),
        Some("Title")
    );
    assert_eq!(answer["defaults_applied"], json!(["chars", "limit"]));

    let (_, shown) = first.cli(&admin, &["shape", "show", "books"]);
    assert!(shown.contains("no field 'colour'"), "{shown}");

    // Over HTTP nothing changed.
    let search = json!({"query": "word"});
    let (_, answer) = first
        .call(&agent, "POST", "/api/books/search", Some(search))
        .await;
    assert_eq!(answer["hits"].as_array().unwrap().len(), 10);
    assert_eq!(answer["hits"][0]["body"], json!(text));

    // Refused, by name, and only an administrator's to change.
    for (index, shape, reason) in [
        ("*", json!({"fields": ["title"]}), "named index"),
        ("books", json!({"colour": 1}), "colour"),
        ("books", json!({"limit": 78}), "at most 77"),
        ("no%20such", json!({"limit": 1}), "index name"),
    ] {
        let path = format!("/_mcp/shapes/{index}");
        let (status, body) = first
            .call(&admin, "PUT", &path, Some(json!({ "shape": shape })))
            .await;
        assert_eq!(status, 400, "{body}");
        assert!(body.to_string().contains(reason), "{body}");
    }
    for path in ["/_mcp/shapes", "/_mcp/shapes/books"] {
        assert_eq!(first.call(&agent, "GET", path, None).await.0, 403);
    }

    // Reset, both, and the answers are as they were; what was set can be put back.
    for args in [vec!["shape", "reset"], vec!["shape", "reset", "books"]] {
        let (done, said) = first.cli(&admin, &args);
        assert!(done, "{said}");
    }
    let mut again = second.tool(&agent, "search_index", all.clone()).await;
    assert_eq!(again["hits"].as_array().unwrap().len(), 10);
    again["hits"] = plain["hits"].clone();
    assert_eq!(again, plain);
    assert_eq!(
        second.tool(&agent, "describe_index", described).await["query_hints"],
        plain_description["query_hints"]
    );
    let restore = ["shape", "restore", "books", "--revision", "2"];
    let (done, said) = second.cli(&admin, &restore);
    assert!(done, "{said}");
    let answer = first.tool(&agent, "search_index", all).await;
    assert_eq!(answer["defaults_applied"], json!(["fields"]), "{answer}");
}

/// Studio's files changed on one node are served by both, all of them or none, and by a node that
/// was down as soon as it is back.
#[tokio::test]
async fn studio_files_changed_on_one_node_are_served_by_both() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (admin, _) = (keygen(dir.path(), "admin"), keygen(dir.path(), "reader"));
    let ports = [common::reserve_port(), common::reserve_port()];
    let (first, second) = tokio::join!(
        Node::start(dir.path(), "first", ports[0], ports),
        Node::start(dir.path(), "second", ports[1], ports),
    );
    tokio::join!(
        first.meets_the_other(&admin),
        second.meets_the_other(&admin)
    );
    async fn served(node: &Node, name: &str) -> String {
        let request = http().get(format!("{}/studio/{name}", node.url));
        request
            .send()
            .await
            .expect("request")
            .text()
            .await
            .expect("body")
    }
    let own = served(&first, "studio.js").await;

    // As large as a set may be, and through the command line on the other node.
    let folder = dir.path().join("look");
    let look = folder.to_str().expect("UTF-8");
    let (done, said) = second.run(&admin, &["studio", "pull", look]);
    assert!(done, "{said}");
    let large = format!("/* {} */", "x".repeat(500 * 1024));
    std::fs::write(folder.join("studio.js"), &large).unwrap();
    std::fs::write(folder.join("custom.css"), "b {}").unwrap();
    let (done, said) = second.run(&admin, &["studio", "push", look]);
    assert!(
        done && said.contains("\"nodes\": 2") && !said.contains("missed"),
        "{said}"
    );
    for node in [&first, &second] {
        assert!(served(node, "studio.js").await == large);
        assert_eq!(served(node, "custom.css").await, "b {}");
    }

    // Changed ten times more while one is down, which leaves the record as large as it gets.
    drop(second);
    for n in 0..10 {
        let body = json!({"files": {"studio.js": format!("{large} // {n}")}});
        let (status, answer) = first
            .call(&admin, "PUT", "/_studio/files", Some(body))
            .await;
        assert_eq!((status, &answer["served"]), (200, &json!(true)), "{answer}");
    }
    let second = Node::start(dir.path(), "second", ports[1], ports).await;
    let last = format!("{large} // 9");
    eventually("the node takes what it missed", async || {
        served(&second, "studio.js").await == last
    })
    .await;
    let own_sheet = served(&second, "custom.css").await;
    assert!(own_sheet.starts_with("/*"), "{own_sheet}");

    let (status, _) = second.call(&admin, "DELETE", "/_studio/files", None).await;
    assert_eq!(status, 200);
    assert!(served(&first, "studio.js").await == own);
}
