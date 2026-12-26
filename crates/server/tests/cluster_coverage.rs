//! What a cluster's search answer says of its shards, through the real binary: two nodes on
//! loopback. A shard that failed on a node that answered was left out of the count, and the
//! answer said every shard had responded with that shard's documents missing (ROADMAP OB34).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use reqwest::{Client, Method};
use serde_json::{Value, json};

mod common;

/// On each node.
const SHARDS: u64 = 3;
const DOCS: u64 = 300;

struct Node {
    child: Child,
    url: String,
    http: Client,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Node {
    async fn start(home: &Path, own: u16, cluster_ports: [u16; 2]) -> Node {
        let data = home.join("data").display().to_string().replace('\\', "/");
        let config_path = home.join("cameodb.toml");
        std::fs::create_dir_all(home.join("data")).expect("data dir");
        let members = cluster_ports
            .map(|port| format!("\"127.0.0.1:{port}\""))
            .join(", ");
        let (port, child) = common::start_node(|port| {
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
cluster_name = "coverage-test"
seed_nodes = [{members}]
cluster_nodes = [{members}]
psk = "6b1f0c3a5d7e9f2b4c6d8e0f1a3b5c7d9e0f2a4b6c8d0e1f3a5b7c9d1e2f4a6b"

[storage]
data_paths = ["{data}"]
num_shards_init = {SHARDS}
max_shards_per_node = {SHARDS}
"#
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

    async fn joined(&self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let (_, health) = self
                .call(Method::GET, "/_cluster/health", Value::Null)
                .await;
            // Its own shards, and the other's in its map.
            if health["connected_nodes"] == 2 && health["cluster_total_shards"] == 2 * SHARDS {
                return;
            }
            assert!(Instant::now() < deadline, "never formed: {health}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn search(&self) -> Value {
        self.search_for(json!({"query": "title:sea", "limit": 1}))
            .await
    }

    async fn search_for(&self, query: Value) -> Value {
        let (status, answer) = self.call(Method::POST, "/api/tides/search", query).await;
        assert_eq!(status, 200, "{answer}");
        answer
    }

    async fn delete(&self, body: Value, expected: u16) -> Value {
        let (status, answer) = self.call(Method::POST, "/api/tides/delete", body).await;
        assert_eq!(status, expected, "{answer}");
        answer
    }

    async fn mcp_search(&self, query: &str) -> Value {
        self.mcp(
            "search_index",
            json!({"index": "tides", "query": query, "limit": 1}),
        )
        .await
    }

    /// What a tool answers, read from its text.
    async fn mcp_said(&self, tool: &str, arguments: Value) -> Value {
        let answer = self.mcp(tool, arguments).await;
        let text = answer["content"][0]["text"].as_str().expect("text");
        serde_json::from_str(text).unwrap_or_else(|_| json!(text))
    }

    async fn mcp(&self, tool: &str, arguments: Value) -> Value {
        let call = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        });
        let answer = self
            .http
            .post(format!("{}/mcp", self.url))
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .json(&call)
            .send()
            .await
            .expect("mcp");
        let mut answer: Value = answer.json().await.expect("mcp json");
        answer["result"].take()
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn shards(answer: &Value) -> [u64; 3] {
    ["total", "responded", "failed"].map(|name| {
        answer["stats"]["shards"][name]
            .as_u64()
            .unwrap_or_else(|| panic!("no {name}: {answer}"))
    })
}

fn one_file_of(data: &Path) -> PathBuf {
    std::fs::read_dir(data)
        .expect("data")
        .map(|entry| entry.expect("entry").path().join("tides/store.redb"))
        .find(|file| file.exists())
        .expect("a shard holding the index")
}

#[tokio::test]
async fn a_cluster_search_accounts_for_every_shard() {
    let dir = tempfile::tempdir().expect("temp dir");
    let homes = ["first", "second"].map(|name| dir.path().join(name));
    let ports = [common::reserve_port(), common::reserve_port()];
    let (first, mut second) = tokio::join!(
        Node::start(&homes[0], ports[0], ports),
        Node::start(&homes[1], ports[1], ports),
    );
    tokio::join!(first.joined(), second.joined());

    let docs: Vec<Value> = (0..DOCS)
        .map(|n| {
            json!({"id": format!("d{n}"),
                   "doc": {"title": format!("sea {n}"), "rank": n, "tide": n % 3}})
        })
        .collect();
    let (status, stored) = first
        .call(Method::POST, "/api/tides/_bulk", json!(docs))
        .await;
    assert_eq!(status, 200, "{stored}");
    for node in [&first, &second] {
        let (status, done) = node
            .call(Method::POST, "/_admin/index/tides/commit", json!({}))
            .await;
        assert_eq!(status, 200, "{done}");
    }

    for node in [&first, &second] {
        let whole = node.search().await;
        assert_eq!(whole["total_hits"], DOCS, "{whole}");
        assert_eq!(shards(&whole), [2 * SHARDS, 2 * SHARDS, 0]);
        assert_eq!(
            whole["stats"]["nodes"],
            json!({"contacted": 2, "failed": []})
        );
        assert!(whole.get("errors").is_none(), "{whole}");

        // What each node says of the query itself is in the merged answer too: a clause it
        // dropped, and a sort it could only approximate.
        assert!(whole.get("_discarded_clauses").is_none(), "{whole}");
        let part = node
            .search_for(json!({"query": "title:sea OR rank:deep"}))
            .await;
        assert_eq!(part["total_hits"], DOCS, "{part}");
        let dropped = part["_discarded_clauses"].to_string();
        assert!(dropped.contains("did not match its field's type"), "{part}");
        let sorted = json!({"query": "title:sea", "sort": {"field": "title", "order": "asc"}});
        let sorted = node.search_for(sorted).await;
        assert_eq!(sorted["_approximate_sort"], "title", "{sorted}");
        // Over MCP a query that lost a clause is refused, which it can only be by that note.
        let refused = node.mcp_search("title:sea OR rank:deep").await;
        assert_eq!(refused["isError"], true, "{refused}");
        let found = node.mcp_search("title:sea").await;
        assert_ne!(found["isError"], true, "{found}");
    }

    // Pages are slices of one order whichever node each is fetched through, as behind a load
    // balancer. A hundred documents tie on each `tide`, and all of them on the score of `*`.
    for sort in [Value::Null, json!({"field": "tide", "order": "desc"})] {
        let mut paged = Vec::new();
        for (page, node) in (0..DOCS.div_ceil(40)).zip([&first, &second].into_iter().cycle()) {
            let query = json!({"query": "*", "sort": sort, "limit": 40, "offset": page * 40});
            let answer = node.search_for(query).await;
            let hits = answer["hits"].as_array().expect("hits").clone();
            paged.extend(hits.into_iter().map(|hit| hit["id"].to_string()));
        }
        assert_eq!(paged.len() as u64, DOCS);
        paged.sort();
        paged.dedup();
        assert_eq!(paged.len() as u64, DOCS, "sorted by {sort}");
    }

    // A node lists what it holds, under its own id, and the cluster's listing what they all do.
    for node in [&first, &second] {
        let (_, health) = node
            .call(Method::GET, "/_cluster/health", Value::Null)
            .await;
        let (status, own) = node.call(Method::GET, "/_indexes", Value::Null).await;
        assert_eq!(status, 200, "{own}");
        assert_eq!(own["node_id"], health["node_id"], "{own}");
        assert_eq!(own["indexes"][0]["name"], "tides", "{own}");
        assert_eq!(own["indexes"][0]["shard_count"], SHARDS, "{own}");
        let (_, all) = node
            .call(Method::GET, "/_cluster/_indexes", Value::Null)
            .await;
        assert_eq!(all["nodes_contacted"], 2, "{all}");
        assert_eq!(all["indexes"][0]["document_count"], DOCS, "{all}");
    }

    // One document of `buoys` is on one node alone.
    let (status, stored) = first
        .call(
            Method::PUT,
            "/api/buoys/document",
            json!({"id": "b1", "doc": {"title": "red"}}),
        )
        .await;
    assert_eq!(status, 200, "{stored}");
    // A commit is of the node it is sent to, and this does not know which one has the document.
    for node in [&first, &second] {
        let (status, done) = node
            .call(Method::POST, "/_admin/index/buoys/commit", json!({}))
            .await;
        assert_eq!(status, 200, "{done}");
    }
    // A search no node can run is refused through either. The node holding nothing of the index
    // has nothing to refuse it with, and answered `200` with no hits (ROADMAP AA32).
    let refused = [
        json!({"query": "title:("}),
        json!({"query": "*", "metrics": {"min": ["title"]}}),
        json!({"query": "*", "grep": {"field": "title", "pattern": "("}}),
    ];
    for search in refused {
        for node in [&first, &second] {
            let (status, answer) = node
                .call(Method::POST, "/api/buoys/search", search.clone())
                .await;
            assert_eq!(status, 400, "{search}: {answer}");
        }
    }
    // Over MCP an index is what a search of it reaches, whichever node is asked: the one without
    // the document said it could not find the index.
    for node in [&first, &second] {
        let tides = node
            .mcp_said("describe_index", json!({"index": "tides"}))
            .await;
        assert_eq!(tides["document_count"], DOCS, "{tides}");
        assert!(tides.get("_warning").is_none(), "{tides}");
        let buoys = node
            .mcp_said("describe_index", json!({"index": "buoys"}))
            .await;
        assert_eq!(buoys["document_count"], 1, "{buoys}");
        let listed = node.mcp_said("list_indexes", json!({})).await;
        assert_eq!(listed["total_indexes"], 2, "{listed}");
        assert_eq!(listed["total_shards"], 2 * SHARDS, "{listed}");
        let totals = node.mcp_said("get_catalog_stats", json!({})).await;
        assert_eq!(totals["total_documents"], DOCS + 1, "{totals}");
    }

    // One shard of the second node loses its file: that node answers, without its documents.
    second.stop();
    std::fs::write(one_file_of(&homes[1].join("data")), b"not a database").expect("damage");
    let mut second = Node::start(&homes[1], ports[1], ports).await;
    tokio::join!(first.joined(), second.joined());
    for node in [&first, &second] {
        let part = node.search().await;
        assert!(part["total_hits"].as_u64() < Some(DOCS), "{part}");
        assert_eq!(shards(&part), [2 * SHARDS, 2 * SHARDS - 1, 1], "{part}");
        assert_eq!(part["stats"]["nodes"]["failed"], json!([]));
        let errors = part["errors"].to_string();
        assert!(errors.contains("'tides' is damaged"), "{part}");
        // Whose shard it is, when it is not the one's asked.
        assert_eq!(
            errors.contains("Remote node"),
            node.url == first.url,
            "{part}"
        );
    }

    // A delete by query's limit is judged on the count, so one with a shard missing from it is
    // refused, whichever node is asked, and a dry run counts what it can (ROADMAP AA21).
    for node in [&first, &second] {
        let refused = node.delete(json!({"query": "rank:[0 TO 99]"}), 503).await;
        assert_eq!(refused["code"], "delete_count_incomplete", "{refused}");
        assert_eq!(refused["deleted"], 0, "{refused}");
        assert_eq!(refused["shards"]["failed"], 1, "{refused}");
        assert_eq!(refused["nodes"]["failed"], json!([]), "{refused}");
        let errors = refused["errors"].to_string();
        assert!(errors.contains("'tides' is damaged"), "{refused}");
        let counted = node
            .delete(json!({"query": "rank:[0 TO 99]", "dry_run": true}), 200)
            .await;
        assert_eq!(counted["matched"], refused["matched"], "{counted}");
        assert_eq!(counted["shards"]["failed"], 1, "{counted}");
    }

    // The whole node gone: every shard it held is missing.
    second.stop();
    let deadline = Instant::now() + Duration::from_secs(30);
    let without = loop {
        let answer = first.search().await;
        if answer["stats"]["nodes"]["failed"] != json!([]) {
            break answer;
        }
        assert!(Instant::now() < deadline, "{answer}");
    };
    assert_eq!(shards(&without), [2 * SHARDS, SHARDS, SHARDS], "{without}");
    let lost = without["stats"]["nodes"]["failed"][0].as_str().expect("id");
    assert!(without["errors"].to_string().contains(lost), "{without}");

    // Nor is a delete's limit judged without a node's count, even where the rest match nothing;
    // confirmed, what can be reached is deleted, and the answer is not complete.
    for query in ["rank:[0 TO 99]", "rank:4000"] {
        let refused = first.delete(json!({"query": query}), 503).await;
        assert_eq!(refused["code"], "delete_count_incomplete", "{refused}");
        assert_eq!(refused["nodes"]["failed"], json!([lost]), "{refused}");
        assert!(refused["error"].as_str().unwrap().contains(lost));
    }
    let query = json!({"query": "rank:[0 TO 99]", "confirm": true, "refresh": true});
    let done = first.delete(query, 200).await;
    assert!(done["deleted"].as_u64() > Some(0), "{done}");
    assert_eq!(done["deleted"], done["matched"], "{done}");
    assert_eq!(done["complete"], false, "{done}");
    let left = first.search().await;
    assert_eq!(
        left["total_hits"].as_u64().expect("hits") + done["deleted"].as_u64().expect("deleted"),
        without["total_hits"].as_u64().expect("hits"),
        "{left}"
    );

    // And a description says it is without that node's part.
    let part = first
        .mcp_said("describe_index", json!({"index": "tides"}))
        .await;
    let said = part["_warning"].as_str().unwrap_or_default();
    assert!(said.starts_with("1 of 2 nodes did not answer"), "{part}");
    let absent = first
        .mcp_said("describe_index", json!({"index": "wrecks"}))
        .await;
    let said = absent.as_str().unwrap_or_default();
    assert!(said.starts_with("Index 'wrecks' not found."), "{absent}");
    assert!(said.contains("1 of 2 nodes"), "{absent}");
}
