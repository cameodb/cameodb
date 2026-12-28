# Distributed Hybrid-Search Database: Architecture Design Document

**Version:** 0.3.11
**Stack:** Rust, Kameo (Actors), Tokio, Redb, Tantivy, Axum, Libp2p
**Crates:** `server`, `storage`, `cluster`, `client`, `mcp` (+ `bench`, a latency harness that
doubles as a worked SDK example; not shipped)

---

## 1. System Overview

This project is a high-performance, distributed, shared-nothing database and search engine. It utilizes a **Hybrid Storage Architecture** combining a Key-Value store (`redb`) for durability and raw data retrieval, with an Inverted Index engine (`tantivy`) for full-text search capabilities.

The system is designed without a central master ("Leaderless" / "Decentralized"), relying on **Consistent Hashing** to place documents and on a **Distributed Hash Table (DHT)** for nodes to find each other.

### Key Architectural Principles
1.  **State is Emergent:** The cluster state is the aggregate of local states announced by nodes.
2.  **Hybrid Storage:** Every shard is an atomic unit containing both KV storage and Search Indices.
3.  **Any Node Answers:** A client needs the address of one node; that node sends each request to the shards it concerns.
4.  **Async/Sync Isolation:** Storage calls block, so they run on threads of their own, never on the async runtime.
5.  **One Source of Truth:** redb holds the documents. The search index is derived from them and can always be brought up to date from them.
6.  **Events, Not Polling:** Nodes exchange what an event says is owed, and compare nothing on a clock.

---

## 2. Network Topology & Identity

### 2.1. Node Identity
Nodes are "Self-Sovereign." They do not request an ID from a master.
* **UUID (v5):** Derived from the node's libp2p peer id, and so from its private key: the same
  key always gives the same UUID.
* **Friendly Name:** A Base36 string derived from the first 2 bytes of the UUID (e.g., `7FX`).
* **Node Label:** A human-readable identifier configured via `node.label` (e.g., `cameodb-node-1`).
* **Storage:** The key is generated on the first boot and saved, owner-only, to
  `node_identity.json` in the first data path. Back it up with the data. A node whose file is
  there but cannot be read, or holds a key that does not decode, refuses to start rather than
  make a new key — which would bring it up as another node over the same data. Removing the
  file is how to start it as a new node deliberately — and a new node is refused by a cluster
  that holds an index, since its shards would take key ranges whose documents do not move (see
  [Deployment](DEPLOYMENT.md#2-multi-node-cluster-deployment)).

### 2.2. The Ring (Consistent Hashing)
To ensure uniform data distribution without coordination:
* **Virtual Nodes (VNodes):** Each physical node generates 256 deterministic tokens (`hash(uuid + index)`).
* **Placement:** These tokens are placed on a `u64` hash ring.
* **Ownership:** A key belongs to the first VNode found clockwise on the ring.

### 2.3. Cluster Discovery
* **Mechanism:** libp2p for connections and identity — nodes dial the configured seed list, and the Kademlia DHT maps each libp2p peer id to its node UUID — and Kameo actor messages between coordinators for the shard maps.
* **Finding a member that is missing:** a node looks for every peer it lost, and for every one it heard of from another and could not reach, until it is connected (`MissingPeers`, `swarm/mod.rs`). Each try asks the connected peers where it is and dials what they answer, so a node that is no seed is found at an address nobody configured. An address that is news is dialed at once, beside a dial still hanging on the old one: a machine that is gone does not refuse a connection, it leaves it unanswered for ten seconds. When none knows, or no peer is left to ask, the peer is dialed where it last was. Tries wait from 1 s up to 30 s, and any peer that introduces itself starts them anew at once. A node without any peer redials its seeds, whose names are looked up at each dial, after 1 s and then at waits that double up to 30 s; a connection ends them, so the next loss begins at 1 s again.
* **The port a dial leaves from:** one of its own, never the listening port (`swarm/transport.rs`), which is what libp2p does by default. Two nodes that dial each other at the same moment, as members started together do, made one TCP connection of it on which both were the caller, and both failed.
* **Exchange:** three things each node keeps for itself have to end the same on all of them: the shard map, the schema records (live versions and drops), and the edits of MCP texts, answer shapes and Studio files. For each peer a coordinator holds a link (`cluster_coordinator/link.rs`): connected or not, and which of them it owes. Events only mark a debt. A peer connecting owes all three, whether or not every expected node is up — a node that is down is the steady state a cluster serves in; a node's shards registered while it is connected owe the map; a schema change, a drop or an edit that did not reach a connected peer owes that one. A parked task per debt settles it with that peer alone, in both directions and confirmed by the peer (`GetShardAssignments` then `MergeRemoteShards`; `SchemaRecords` then `FinishDrop` or the reconcile; `CompareEdits` then `ApplyEdits`), and runs it again, from 100 ms up to every 5 s, until the peer answers or is lost.
* **No comparison on a clock:** two nodes in sync exchange nothing, so whatever can leave them different marks the debt itself. Besides the events above: a node that takes an edit, or finishes a drop, from a peer owes it to every other peer, and a node that could not tell a peer of a drop has the ones it did tell owe it, so both also reach a node that only some members are connected to; a peer that is lost may have told some nodes of a change and not the rest, so those left compare their records and edits; and a change to several nodes runs to its end whether or not its client waits. The nodes agree on the fields that writes taught them in rounds, which take every member: they go on until the nodes hold the same schema, and wait for a member that is away to connect. The cluster suite ends by comparing every node's ring, schemas and edits (`cluster_probe.py alike`).
* **What still runs on a clock:** the liveness ping (10 s), since nothing but a clock notices silence; what libp2p does for itself (the DHT's refresh and the identify exchange, every 5 minutes). Everything else that waits, waits for a deadline that an event set, and there is none when nothing is due: the retry after a failure, the redial of the seeds after a start or the loss of the last peer, the next try for a missing one, a shard's idle commit after a write, the audit totals after the first record of a window, and the sweep of MCP sessions at the first idle timeout to run out.
* **What health says of a peer:** what its link knows. A connected peer whose last exchange failed, or whose first has run for 5 s, is named under `nodes_not_ready` with the reason, and the status is `yellow` until it holds what this node holds. A request that finds no orchestrator of a peer owes it its schema records, which begins with the same lookup, so a peer that cannot be found is looked for until it is, and named meanwhile, whether or not requests keep coming.
* **Whose word counts:** a node decides which shards it holds. Another node's map only fills in an owner nothing is known of, so a map that is behind cannot undo what the owner said; and a map says nothing of who is connected, which only the connection does.
* **A node that is refused:** a node that brings shards the cluster never knew, while the cluster holds an index, is told so by the members on every connection until it answers, and stops (`JoinRefused`) — unless it belongs to a cluster or holds documents. It is owed nothing else. The rules of who is taken in are in `cluster_coordinator/membership.rs`.
* **The cluster ID:** what tells two clusters apart that have the same name and key: a random UUID, made once and saved in `metadata.redb`. One node makes it, the one with the smallest node ID, when the cluster is first whole: as many nodes as `cluster_nodes` lists, two at least, are connected, know each other's shards, and have taken each other in. A node alone makes none, since it may have listed only the others. Without `cluster_nodes` nobody knows when a cluster is whole, and the node that creates the first index makes the ID. Nodes tell it with their shard maps. Members that made one each, as those of a 0.3 cluster that holds an index do at their first start on 0.4, end with the smallest.
* **Joining a cluster:** a node that takes in a member is told the ID, and is joining until every member has taken it in; one of them could still refuse it. A peer's own map, sent to this node, says that it has (`MergeRemoteShards`). From then on the node is a member, says the ID itself, and does not stop whoever refuses it. One that is joining stops only when a node of the cluster it is joining refuses it.
* **Two clusters that meet:** each leaves the other's nodes out and goes on. A node asked for its map (`GetShardMap`) says with it the name it is configured with, and the ID of the cluster it is a member of. A node this one does not know by its shards is left out when either is another than its own, before its shards are looked at. The one with another name is not told, since a new node would stop on it, and it finds the same by itself. A node known by its shards is a member, whatever name or ID it says: nothing compared the names before 0.4, so those of a running cluster may differ, and it logs a warning instead. A node of 0.3 says neither, and is judged by its shards alone.
* **A refusal binds every member.** A member can only refuse on an index it holds, and an index made by a write is on the members its documents went to; a declared one is on all. So the member that refuses owes the others the names of the nodes it refused (`NodesRefused`), and one that holds no index drops what it took of them and passes the refusal on to the node. One that holds an index goes by its own map, in which the node may be a member with documents. The word can come before the node does, or the node may not reach the member that would refuse it, so a member that takes a node in owes the others its shard map, which names it. A node left out on a member's word is taken in again on its own word or that member's, since the index may be gone, and on no other's.
* **A refusal that is out of date.** A member that was away while an index was dropped comes back with it, meets a node that joined meanwhile, and refuses it: the shard maps are exchanged before the records of drops. So a refusal names the index and its version. A member that has that drop on record does not leave the node out, and a newcomer that is refused asks the nodes it is connected to whether they have it (`WasDropped`) and stops only when none does; a node of another cluster, told by the cluster ID in the question, answers no. The one that was away hears of the drop in its next exchange, finishes it, and then owes every peer its shard map again, which takes the new node in.
* **Creating an index:** needs every member's map on every node. The coordinator tells the orchestrator its ring together with what the ring lacks (`Topology`, `RingGap`), and an orchestrator whose ring lacks a member's map refuses its part in creating an index: its own mint, a peer's canvass for one, `PrepareSchema`. So no index exists beside a partial ring, and a write to an index that exists needs no such check.
* **Registry:** Each coordinator persists the aggregated shard map + consistent ring locally, replaying it on restart for deterministic routing.
* **Ring Management:** Local consistent hashing with deterministic token generation; ring updates are broadcast to subscribers (e.g., `NodeOrchestrator`) via actor channels.

---

## 3. Node Architecture (The Actor System)

The internal structure of a node is hierarchical, managed by the Kameo Actor Framework.

```mermaid
graph TD
    Entry[main.rs] -->|Spawns| Orchestrator[NodeOrchestrator Actor]
    Entry -->|Spawns| API[Axum HTTP API]
    Entry -->|Spawns| Router[RouterActor <br/> Request Distribution]
    Entry -->|Spawns| Coord[ClusterCoordinator Actor]
    Orchestrator -->|Manages| Shard1[MicroshardActor <br/> UUID-A]
    Orchestrator -->|Manages| Shard2[MicroshardActor <br/> UUID-B]
    
    API -->|Sends ClientOp| Router
    Router -->|RouteOperation| Coord
    Coord -->|RoutingDecision| Router
    Router -->|Local/Remote| Orchestrator
    Orchestrator --> Shard1
    Orchestrator --> Shard2
    Shard1 -->|spawn_blocking| HybridStore1[HybridStore <br/> Redb + Tantivy]
    Shard2 -->|spawn_blocking| HybridStore2[HybridStore <br/> Redb + Tantivy]
    
    subgraph "Async/Sync Boundary"
        HybridStore1
        HybridStore2
    end
```

### 3.1. The Node Orchestrator
* **Role:** Owns the node's shards and serves the operations on them.
* **Startup:** Scans the data paths for shard directories (`shard-<uuid>`) and opens them, a few at a time; on empty data paths it creates `num_shards_init` of them. A shard in the 0.3 layout is upgraded first.
* **Shard limit:** At most `max_shards_per_node` shards are opened. More on disk are named in a warning and not served.
* **Two lanes:** Searches, writes, deletes and index listings run on a pool of workers (`orch-worker-N`), over a lock-free snapshot of the shards, the ring and the schemas (`OrchestratorEngine`). What has to change a schema or drop an index goes through the actor's mailbox, one at a time. A write that turns out to need a new field is handed from the first lane to the second.

### 3.2. The RouterActor
* **Role:** The front door of every client operation: decides where it runs, and merges what comes back.
* **Routing Logic:**
    - A key owned by a shard of this node is resolved from the published ring, without a message. Anything else is put to `ClusterCoordinator::RouteOperation`, which answers **Local**, **Remote**, **Broadcast**, or **Unavailable** when the owner is known and lost.
    - **Remote:** the operation is sent to the owner's `NodeOrchestrator`. Only an attempt that did not reach the peer is tried again, and when none did the coordinator is asked to redial the seeds. A write whose answer was lost is reported as unconfirmed, not repeated.
    - **Broadcast:** a search asks this node and every connected peer at once, waits for each up to the broadcast timeout, and merges what arrived. A peer that did not answer is named in the response. A write is never broadcast.
* **Streaming:** `/search/stream` runs the search first and then sends the finished page as NDJSON, a line for each hit and a footer, so a refusal keeps its own HTTP status.

### 3.3. The Microshard
* **Role:** One shard: its `HybridStore` and the thread that writes to it. `MicroshardActor` is a plain value the orchestrator holds and calls, not a spawned actor, whatever the name says; a peer reaches a shard only through its node's orchestrator.
* **Writes:** Every write and commit of a shard goes through its one writer thread (`writer-shard-<id>`), which takes all that is waiting and applies it as one batch per index. A panic in one index's write becomes that index's error; a thread that dies is replaced.
* **Reads:** Searches and document reads run on a pool the node's shards share (`cameodb-read`), as wide as `search_threads`.
* **Roles:** A shard serves the reads and writes of its keys on the node that holds it. There is no follower and no forwarding role yet: see [5](#5-replication--consistency).

---

## 4. Storage Engine: The "Hybrid Shard"

To solve the trade-off between Search (Tantivy) and Retrieval (Redb), both engines run side-by-side within a Shard, letting Tantivy handle high-throughput indexing/query execution while redb keeps point lookups and WAL mutation costs predictable.

**Durability & Query Guarantees:** redb provides ACID durability for every document (WAL + crash-safe commits), while Tantivy offers specialized index structures (text, numeric/date fast fields, exact tokenizers) plus the standard Tantivy query syntax for expressive search.

**Directory Structure:**
```text
/data/cameodb/shard-{uuid}/
├── _registry.redb     # The indexes the shard holds, and the drop markers
├── {index_name_1}/     # One directory per index
│   ├── store.redb     # The index's redb file: data, WAL, schema row, checkpoint, dictionary
│   └── meta.json, …   # Its Tantivy segments, beside it
├── {index_name_2}/
│   └── …
└── _system/            # The system indexes, each under its name without the `_`
    └── {name}/         # The index `_{name}`
        └── …
```

Each index has its own redb file, so a drop is a marker in the registry followed by deleting the
index's directory, an index's size is the size of its files, and a durable commit flushes only
its own index. A file opens with the index's writer or reader and closes when the open-index
cap evicts it. A name at the shard level that starts with `_` is the shard's own; an index name
starts with a letter or a digit, after one `_` for a system index, and the storage crate refuses
any other. A system index (`_notes`) is one an application or the node keeps for itself: its
documents are placed, searched and compacted as any index's, but no write creates it and only a
key that names it reaches it. A shard kept in the
0.3 layout (one `store.redb` for every index, the Tantivy indexes under `indices/`) is upgraded
in place on the first start of a 0.4 node, or ahead of it by `cameodb migrate`.

**The node's own store.** `{first data path}/_system/store.redb` holds what was changed through the
API about the node rather than about an index: the edited MCP texts, the answer shapes and Studio's
changed files, one table for each kind. Studio's files are one record, so they change, and are
restored, together. The defaults are compiled in and only changes are stored, so the file appears with the
first edit, and an upgrade brings its new defaults. Each edit has a revision, the digest of the
default it was written over, and the ten revisions before it. It is not an index, because an index is
spread over shards and a node that is down would take part of it away: every node holds every
edit. The node an edit is made on sends it to the peers; a node that connects asks for the edits
newer than its own; and the higher revision stands, then the higher node id. The store is read
whole at start and answered from memory.

### 4.1. The Atomic Write Transaction
Writes are durable only if committed to Redb. Tantivy is treated as a "View."
1.  **Begin Redb Write Transaction.**
2.  **Insert Data:** Store the document in `data_<index>` (id -> row). A row is the JSON body,
    compressed with LZ4 or zstd against a dictionary of the index's own.
3.  **Append Log:** Store the document *id* in `wal_<index>` (sequence -> id). The document itself
    goes to `data_<index>` in this same transaction, so the log records which document changed
    and leaves the content to the one authoritative copy. A field the schema has not seen is
    added to it in this transaction too.
4.  **Commit Redb.** The data is safe: on disk with `wal_sync = true`, the default. With it off, a
    commit is on disk with the next Tantivy commit, which makes redb durable first.
5.  **Update Tantivy:** The document built from the indexed fields is added to the index's writer.
    It is built before the transaction opens, so a value its column cannot take refuses the
    batch before anything is written. A ghost field
    is filled here from its source field's value, when the document matches its condition, and
    never from a value of its own: the row holds the text once, however many
    columns analyse it. The one document builder serves the write and the WAL replay, so a
    replayed document indexes as it did when written.

A write is therefore durable when it is answered, and can be found by a search after the next
Tantivy commit: `commit_interval_ms` after it, or once the shard has been idle, or when enough
writes are waiting.

### 4.2. Schema Strategy
* **Whole documents are stored:** redb keeps the document as it was sent, whatever its fields.
* **Fields are learned, columns are declared:** a write that brings a new field adds it to the schema with the type its value shows. Which fields are indexed is in the schema: a new index's from its first documents or from a declaration, and any later change from the schema API.
* **What a field becomes in Tantivy:**
    * `id` is the primary key in redb and an exact term in Tantivy.
    * The routing field, `id` unless the schema names another, decides the shard by consistent hashing.
    * Text is tokenized by the analyzer the field names (`default`, a stemmer such as `it_stem` or `it_stem_fold`, or the Croatian `hr_stem` / `hr_stem_fold`, which map Serbian Cyrillic to Latin before folding and stemming); see the Tokenizers table in the API reference.
    * Numbers and dates get fast fields, for ranges, sorting and metrics.
    * A ghost field is a text column filled from another field of the stored body, for every document or under an `in` / `not_in` condition on a discriminator field. It is never stored, and taken out of every hit.

### 4.3. From a Match to a Hit
Tantivy answers which documents match; redb answers what is in them. A shard search therefore has two
phases, and only the second reads documents:

1.  **`search_keys`** parses the query, walks the index, and returns the document id, the score and
    the sort key of each match in the window.
2.  **`fetch_documents`** reads those ids' rows from redb, decompresses them, fills in shadow
    fields, and keeps the fields that were asked for.

The node orders the keys of all its shards between the two phases, so it reads the documents of one
page and not of one page per shard. A hit is the document as redb holds it now: one deleted since the
last Tantivy commit is left out, not answered from the index. Hits are JSON values from here on,
between nodes as well as to the client.

---

## 5. Replication & Consistency

> **Planned — not yet implemented.** A cluster is partitioned: each document is on one node, and the
> documents of a node that is down are not served until it is back. Nothing below exists in the code.

The design is in [ROADMAP V](../ROADMAP.md#v-cluster-ha--replication-the-two-node-mirror-and-elasticity--partial).
In short:

* **`replication_factor`** says on how many nodes each document is kept: `1`, as today, or more. A
  **mirror** is a cluster whose factor is its node count, and two nodes in a mirror come first.
* **Replication is logical.** A replica reads documents and writes them through its own write path,
  building its own index. No redb or Tantivy file is copied between nodes.
* **Documents carry a version**, and where two copies meet the newer one stands. Writes do not wait
  on an agreement between nodes.
* **One copy operation**, with catch-up from the source's WAL, fills a replica, moves a shard,
  reindexes under a new schema, and splits a shard.

---

## 6. API Interface (Tantivy-Native)

The system exposes a RESTful API built on **Axum**. It rejects the complexity of the Elasticsearch JSON DSL in favor of the direct **Tantivy Query Language**.

### 6.1. Search Endpoint
* **Method:** `POST /api/{index}/search`
* **Request Body:**
  ```json
  {
    "query": "description:\"distributed database\" AND stars: >500",
    "limit": 20,
    "routing_key": "optional_key_for_unicast"
  }
  ```
* **Routing Architecture:**
  - **Unicast Mode:** With `routing_key`, routes to specific shard via consistent hashing
  - **Scatter-Gather Mode:** Without `routing_key`, asks every shard of every node and merges the results. If `limit` is omitted, the configured `default_search_limit` is used.
* **Response Format:**
  ```json
  {
    "hits": [{"_score": 0.95, "title": "...", "body": "..."}],
    "hits_returned": 1,
    "total_hits": 42,
    "limit": 20,
    "offset": 0,
    "took_ms": 12,
    "stats": {"shards": {"total": 4, "responded": 4, "failed": 0}}
  }
  ```
* **Query Capabilities:** The supported query syntax — Boolean operators (`AND`, `OR`, `NOT`, `+`/`-`), phrase queries with optional slop (`"foo bar"~2`), prefix queries (`field:pre*`), range queries (`[10 TO 20]`, `{10 TO 20}`), comparisons (`field:>=4`), and `IN` sets — is defined in one place (`crates/mcp/src/syntax.rs`) and rendered identically into the MCP tools' reference. Fuzzy matching is **not** supported: a trailing `~N` on a bare term is only phrase slop.

### 6.2. Ingestion Endpoint
* **Method:** `PUT /api/{index}/document`
* **Body:**
  ```json
  {
    "id": "user_123",
    "doc": { "name": "Alice", "role": "admin", "meta": { "login_count": 5 } }
  }
  ```
* **Logic:** The routing key (`id`, unless the schema names another field) is hashed to find the one shard that takes the document. The `doc` is stored whole in redb, and its indexed fields go to Tantivy.

---

## 7. Threads and Locks

### 7.1. Where the Work Runs
redb and Tantivy block; Kameo actors, Axum and libp2p are async. The two meet in few places:

| Threads | What runs there |
|---|---|
| main runtime | HTTP, the coordinator, the orchestrator's mailbox, the libp2p swarm |
| `orch-worker-N` | Searches, writes, deletes and listings: routing, validation, merging. Each worker carries several operations at a time |
| `writer-shard-<id>` | One per shard: every redb write transaction and Tantivy commit of the shard |
| `cameodb-read` | Searches and document reads, `search_threads` at a time |
| `warmup-shard-<id>` | One per shard: opens an index's segments after a start, and those each commit adds. Never on a request's path |
| Tantivy's own | `indexer_num_threads` and `merge_num_threads` for each index with an open writer |

An async caller reaches the writer thread through a channel and the read pool through
`spawn_blocking`, and waits for the answer. A read that waited longer than its request has left is
refused instead of run. Other blocking calls — reading a schema, routing a large batch — use the
runtime's own blocking pool. The module comment of `crates/server/src/node/mod.rs` has the details.

### 7.2. HybridStore Thread Safety
* **Sharing:** One `Arc<HybridStore>` per shard, used by its writer thread and the read pool at once.
* **What puts writes in order:** the shard's writer thread. It is the only caller that writes
  documents, so two writes to one shard never run at the same time.
* **The writer's mutex:** each index's `IndexWriter` is behind a `Mutex`, held from before a write
  reserves its sequence until its document is in Tantivy. A commit takes the same lock, so the
  sequence it records covers every document it holds. It guards against an index being closed or
  dropped mid-write, not against a second writer.
* **Per-index state:** One `DashMap` entry per index name holds everything the shard keeps in
  memory for it (its redb file, writer, reader, counters, caches) and its four locks (open,
  schema, reader reload, file). An eviction takes the contents out whole; the entry goes once no lock is held or
  waited on. No guard on that map is held across a call, so no thread waits on one index, or
  on a writer, while holding another's entry
* **redb cache:** Each shard shares out its part of the node's cache among the index files it
  holds open, by the square root of their sizes (`cache_pool.rs`). redb fixes a cache when a file
  opens, so a file that has come to deserve twice its share is closed and reopened, under its
  file lock and only while nobody is using it: after a commit, or at a fetch once another file
  has given its share back

### 7.3. Merging Pages
`ScatterCtx::gather` asks every shard of the node for the whole window (`offset + limit`) from the
front, since any of them may hold all of it, a bounded number at a time, and orders what they return.
The receiving node does the same with its peers' pages. Hits are ordered by score or by the requested
sort; equal ones by the source they came from and their place in it, never by who answered first, so
one query has one answer. The offset is applied once, after the last merge.

## 8. Modular Crate Architecture

### 8.1. Modular Design

```mermaid
flowchart TB
    subgraph Application["Application Layer"]
        Server["CameoDB Node<br/>Actor System<br/>HTTP API<br/>Request Routing<br/>Orchestration"]
        Client["client crate<br/>SDK / Client Libraries"]
        Mcp["mcp crate<br/>MCP protocol, tools and transports"]
    end

    subgraph Core["Core Infrastructure"]
        Storage["storage crate<br/>Hybrid Engine<br/>redb + Tantivy<br/>WAL / Search"]
        Cluster["cluster crate<br/>Consistent Hashing<br/>Node Identity<br/>Topology / Routing"]
    end

    Server -->|uses| Storage
    Server -->|routing decisions| Cluster
    Server -->|nests MCP router| Mcp
    Server -->|bundled CLI| Client
```

### 8.2. Crate Responsibilities
- **`server`:** Actor system (Kameo + Libp2p), HTTP API (Axum), request routing, orchestration, admin endpoints, thread-per-core worker pool
- **`storage`:** Hybrid storage engine (redb + tantivy), WAL, search functionality, schema evolution
- **`cluster`:** Consistent hashing (XXH3), node identity, topology management
- **`client`:** SDK for applications, and the commands and shell of the `cameodb` binary
- **`mcp`:** Model Context Protocol server for AI agents (Streamable HTTP plus the legacy SSE transport, JSON-RPC, tool definitions). It asks the server for data through a trait, and knows no other crate

## 9. Resilience & Recovery

### 9.1. Cold Boot / Crash Recovery

Both engines recover themselves, and neither takes time proportional to the data it holds.
redb uses shadow paging, so an unclean stop is resolved by pointing back at the last commit
root; Tantivy opens the immutable segments its last commit published and memory-maps them.
What cameodb has to recover is neither engine's state but the **gap between them**: redb is the
ACID source of truth, the Tantivy index is derived from it, and writes are batched into Tantivy
commits, so a kill can leave writes durable in redb that Tantivy never indexed.

That gap is recorded in one place. Every Tantivy commit carries a **payload stamped with the
redb WAL sequence it covers**, written inside the commit itself — so a checkpoint can never
describe segments that are not on disk. Once the commit returns, the WAL entries it covers are
deleted.

The WAL itself holds **only the document id**, not the document. The id and the document row in
`data_<index>` are written in the same redb transaction, so the row is always there to be read
at replay time and a second copy in the WAL bought nothing while doubling the bytes each write
serialised and fsynced. Recovery reads the id and lets the committed row decide the operation:
a row means index the document as it now stands, no row means it was deleted. That makes replay
a **convergence on committed state** rather than a re-enactment of a log — a document put and
then deleted inside one tail, or updated twenty times, resolves in a single Tantivy operation.

Those facts give boot its cheap test:

1.  **Partition** — every index's redb file opened read-only, a few at a time per shard, for
    one read transaction each that looks at whether `wal_<index>` has a last entry. Empty means
    every write it ever took is in Tantivy, so the index is skipped without opening Tantivy at
    all, and its file is closed again. A read-only open writes nothing, where a read-write one
    writes and flushes the file's header on open and on close; a file not closed cleanly is
    opened read-write once, which repairs it. A 30 TB index that was idle costs a file open and
    one B-tree descent, the same as an empty one.
2.  **Replay** — only for indices with a tail. Read the sequence from the Tantivy commit
    payload, then for each distinct id in `wal_<index>` above it, apply that id's committed
    row. Replay is idempotent (each put deletes its `id` term before adding), so a checkpoint
    that lags is safe; one that leads would not be, which is why it lives inside the commit. A
    global semaphore bounds how many indices hold an `IndexWriter` at once, since every shard
    on the node starts at the same moment.
3.  **Warmup** — latency only, never gating. Readers are faulted in smallest-index-first under
    a time budget; whatever is not reached warms on first query.

Recovery time therefore tracks **what was in flight when the process stopped**, not how much
data the node stores.

Around that, at the cluster level:

1.  **Orchestrator** starts; shards recover as above and become routable.
2.  **Network Join:** dials the seeds and finds the other members through the DHT.
3.  **Reconciliation:** the node loads its persisted topology snapshot as *expectations* and
    converges on what peers actually report (matched / changed / added / missing are logged;
    the remote report wins). No shard changes its node: moving, draining and rebalancing are
    part of the design in [5](#5-replication--consistency).

## 🧠 Distributed Architecture Overview

CameoDB is designed as a **distributed, shared-nothing cluster**:

- **Per-node storage** is the `storage` crate, redb + Tantivy, one `HybridStore` per shard; the `server` crate's `NodeOrchestrator` owns the shards.
- **Routing & clustering** use a `ClusterCoordinator` actor with a consistent hash ring and libp2p Kademlia DHT.
- **Remote execution** is powered by Kameo remote actors over a custom libp2p swarm (TCP/QUIC/Noise/Yamux, no mDNS).
- **Scatter–gather** search is the `RouterActor`'s: it asks every node and merges. A bulk write is split by document on the node that received it, which forwards each share to its owner.
- **Event-driven metadata** - Cluster state changes, and is persisted, only when a message says so (`PeerDiscovered`, `PeerLost`, `MergeRemoteShards`). Nodes do not compare what they hold on a clock; what is left of clocks is in [2.3](#23-cluster-discovery).
- **State reconciliation** - On boot, nodes compare expected cluster topology from snapshots vs actual peer reports, logging discrepancies and converging to distributed reality.

For a detailed walkthrough of the node-side actors, routing decisions, remote flows, and metadata persistence, see:

- [`docs/README.md`](README.md) — the docs index, and how a write and a search cross the cluster

## 🔀 Operation Routing Workflows

How a write to another node and a search cross a cluster, step by step and with each refusal, is in
[docs/README.md](README.md#how-a-request-crosses-the-cluster). This is the same seen from the code:
which function decides, and which thread the work runs on.

### Routing Decision Logic

`RouterActor::route_and_handle` takes the first line that applies:

| The operation | Where it runs |
|---|---|
| A schema or catalogue question about this node, or a message of a schema change | Here (`is_answered_here`) |
| A bulk write or bulk delete | Here: it is split by document further on, so no route for the whole batch saves a hop |
| A node with clustering off | Here |
| A key whose shard is on this node | Here (`resolve_local`, from the published ring) |
| Anything else | As the coordinator's `decide_route` says |

`decide_route` answers with one of four:

- **`Local`**: this node owns the key.
- **`Remote { node_id, peer_addr }`**: a connected peer owns it.
- **`Unavailable { node_id }`**: the owner is known and is lost, or was never reached. A `503` at once.
- **`Broadcast`**: no key, so a search; every node is asked. A write that gets this answer finds no
  shard for its key yet, and is refused with a `503`.

### Search

```
HTTP POST /api/{index}/search
  │
  ▼
RouterActor::route_and_handle ──→ RoutingDecision::Broadcast ──→ broadcast_search()
  │     every source is asked for offset + limit hits from the front
  │
  ├── LOCAL ──→ worker pool ──→ OrchestratorEngine::engine_search()
  │               └── ScatterCtx::gather()
  │                     ├── search_keys on every shard        (read pool)
  │                     ├── order the keys, keep the window
  │                     └── fetch_documents for those ids     (read pool)
  │
  └── REMOTE, each connected peer ──→ try_remote()
        └── remote_ref.ask(&ClientOp::Search) ──→ the same gather on the peer
  │
  ▼
order_hit_blocks(): merge the pages, apply the offset once, answer
```

- This node and its peers work at the same time, bounded by `max_concurrent_shard_searches` and
  `max_concurrent_remote_searches`.
- Each peer is waited for up to `broadcast_timeout_secs`, and told so, so that it stops there too.
- At most `broadcast_fanout_limit` peers are asked. A peer that was not asked, is lost, or did not
  answer is named in the response, and its shards count as failed.

### Write (Single Document)

```
HTTP PUT /api/{index}/document
  │
  ▼
RouterActor::route_and_handle(routing_key = the document's routing field)
  │
  ├── Local ──→ worker pool ──→ OrchestratorEngine::engine_write()
  │     │         └── the shard's writer thread: redb (row + WAL), then Tantivy
  │     └── a new index or a new field: NodeOrchestrator::orch_write(), in the mailbox,
  │         which settles the schema first
  │
  └── Remote ──→ handle_remote() ──→ try_remote() ──→ remote_ref.ask(&ClientOp::Write)
                    └── the owner runs the same local path
```

- A write is never broadcast.
- Only an attempt that did not reach the owner is tried again, up to `remote_retry_attempts`. One that
  may have reached it, but whose answer was lost or late, is answered as not confirmed.
- When every attempt fails to reach the owner, the caller gets a `503` and the coordinator is asked
  to redial (`RequestBootstrapRedial`).

### Bulk Write

```
HTTP POST /api/{index}/_bulk
  │
  ▼
worker pool: OrchestratorEngine::engine_bulk_write()
  │   validates the documents against the schema, in parallel
  │
  ├── the index is new, or a document brings a new field:
  │     NodeOrchestrator::orch_bulk_write() settles the schema in the mailbox,
  │     then runs the rest in a task, off the mailbox
  ▼
BulkCtx::apply_bulk_write()
  ├── 1. hash each document's routing key to its shard           (in parallel)
  ├── 2. local_shard_writes(): a batch per local shard           (its writer thread)
  └── 3. forward_write(): a batch per other node, all at once
            └── remote_ref.ask(&ClientOp::BulkWrite { forwarded: true })
```

- The two halves account for every document: each is counted as written, or named in `errors` with
  its reason.
- A forwarded batch goes one hop and no further. A document in it that is not the receiver's either is
  refused, since the two nodes disagree about who owns it.
- The forwarding node sends no schema. An owner that holds none says so and is sent the batch again
  with it.

### Cached Peer References

Asking the swarm for a peer's actor takes a lookup, so `RemotePeerPool` keeps the reference to each
peer's orchestrator and coordinator. A peer's references are dropped when its connection is lost and
when an ask fails in a way that an old reference explains, and the next call looks it up afresh. The
pool also knows which peers are lost, so a conversation with one is refused at once instead of waited
on, and a lookup that finds no orchestrator marks a debt on the peer's link
([2.3](#23-cluster-discovery)), which goes on looking.

| Call Site | Reference | Purpose |
|---|---|---|
| `RouterActor::try_remote` | Orchestrator | One operation routed to a peer, or a peer's share of a search |
| `BulkCtx::forward_write` and its delete counterpart | Orchestrator | A bulk write's or delete's share for another node |
| `schema_change.rs`, `edits.rs` | Orchestrator | Schema changes, drops, and the edits of the system store |
| `link.rs` | Coordinator | The exchange of shard maps |
