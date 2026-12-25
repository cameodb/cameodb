# Distributed Hybrid-Search Database: Architecture Design Document

**Version:** 0.3.11
**Stack:** Rust, Kameo (Actors), Tokio, Redb, Tantivy, Axum, Libp2p
**Crates:** `server`, `storage`, `cluster`, `client`, `mcp` (+ `bench`, a latency harness that
doubles as a worked SDK example; not shipped)

---

## 1. System Overview

This project is a high-performance, distributed, shared-nothing database and search engine. It utilizes a **Hybrid Storage Architecture** combining a Key-Value store (`redb`) for durability and raw data retrieval, with an Inverted Index engine (`tantivy`) for full-text search capabilities.

The system is designed without a central master ("Leaderless" / "Decentralized"), relying on **Consistent Hashing** and **Distributed Hash Tables (DHT)** for topology management.

### Key Architectural Principles
1.  **State is Emergent:** The cluster state is the aggregate of local states announced by nodes.
2.  **Hybrid Storage:** Every shard is an atomic unit containing both KV storage and Search Indices.
3.  **Smart Routing:** Clients participate in topology awareness; Nodes act as mesh routers.
4.  **Async/Sync Isolation:** Blocking storage operations are properly isolated from async actor runtime.
5.  **Unified Replication:** Migration and Rebalancing are treated as standard replication events.
6.  **Serializable Search:** Search results use JSON serialization for distributed actor communication.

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
* **Exchange:** three things each node keeps for itself have to end the same on all of them: the shard map, the schema records (live versions and drops), and the edits of MCP texts, answer shapes and Studio files. For each peer a coordinator holds a link (`cluster_coordinator/link.rs`): connected or not, and which of the three it owes. Events only mark a debt. A peer connecting owes all three, whether or not every expected node is up — a node that is down is the steady state a cluster serves in; a node's shards registered while it is connected owe the map; a schema change, a drop or an edit that did not reach a connected peer owes that one. A parked task per debt settles it with that peer alone, in both directions and confirmed by the peer (`GetShardAssignments` then `MergeRemoteShards`; `SchemaRecords` then `FinishDrop` or the reconcile; `CompareEdits` then `ApplyEdits`), and runs it again, from 100 ms up to every 5 s, until the peer answers or is lost.
* **No comparison on a clock:** two nodes in sync exchange nothing, so whatever can leave them different marks the debt itself. Besides the events above: a node that takes an edit, or finishes a drop, from a peer owes it to every other peer, and a node that could not tell a peer of a drop has the ones it did tell owe it, so both also reach a node that only some members are connected to; a peer that is lost may have told some nodes of a change and not the rest, so those left compare their records and edits; and a change to several nodes runs to its end whether or not its client waits. The nodes agree on the fields that writes taught them in rounds, which take every member: they go on until the nodes hold the same schema, and wait for a member that is away to connect. The cluster suite ends by comparing every node's ring, schemas and edits (`cluster_probe.py alike`).
* **What still runs on a clock:** the liveness ping (10 s), since nothing but a clock notices silence; what libp2p does for itself (the DHT's refresh and the identify exchange, every 5 minutes). Everything else that waits, waits for a deadline that an event set, and there is none when nothing is due: the retry after a failure, the redial of the seeds after a start or the loss of the last peer, a shard's idle commit after a write, the audit totals after the first record of a window, and the sweep of MCP sessions at the first idle timeout to run out.
* **What health says of a peer:** what its link knows. A connected peer whose last exchange failed, or whose first has run for 5 s, is named under `nodes_not_ready` with the reason, and the status is `yellow` until it holds what this node holds. A request that finds no orchestrator of a peer owes it its schema records, which begins with the same lookup, so a peer that cannot be found is looked for until it is, and named meanwhile, whether or not requests keep coming.
* **Whose word counts:** a node decides which shards it holds. Another node's map only fills in an owner nothing is known of, so a map that is behind cannot undo what the owner said; and a map says nothing of who is connected, which only the connection does.
* **A node that is refused:** a node that brings shards the cluster never knew, while the cluster holds an index, is told so by every member on every connection until it answers, and stops (`JoinRefused`). It is owed nothing else.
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
* **Role:** Local Resource Manager and Parent.
* **Startup:** Scans `./data/cameodb/`. Detects existing shard directories (e.g., `shard-<uuid>`). Spawns `MicroshardActors` for them.
* **Lifecycle:** Handles `ProposeNewShard`, `GetStatus`, and `Shutdown` signals.
* **Resource Guard:** Enforces `max_shards` and disk usage limits before accepting new work.

### 3.2. The RouterActor
* **Role:** Request distribution and result aggregation across the cluster via actor messaging (no shared locks).
* **Routing Logic:**
    - Delegates every client op to `ClusterCoordinator::RouteOperation` to decide between **Local**, **Remote**, or **Broadcast** execution. Write ops are never broadcast.
    - **Remote fan-out:** Looks up remote `NodeOrchestrator` actors, retries with configurable backoff, and alerts the coordinator to redial seeds when routing fails.
    - **Scatter-Gather:** When broadcasting reads/searches, caps fan-out, enforces per-request timeouts, and can stream shard responses incrementally with early termination once limits are satisfied.
* **Async Patterns:** Integrates streaming NDJSON fan-in, remote retries, and topology updates without blocking, while keeping storage calls isolated inside shard actors.

### 3.3. The MicroshardActor
* **Role:** The atomic unit of data processing with strict async/sync isolation (spawn-blocking for `HybridStore`).
* **Threading Model:** All blocking storage operations use `tokio::task::spawn_blocking` to prevent async runtime blocking.
* **State Machine:**
    - **Hosting (current):** Active shard role handling reads/writes locally.

    - **Follower (planned):** Passive replica that replays WAL streams (replication roadmap).
    - **Forwarding (planned):** Soft-handoff role that forwards traffic during migration.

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
2.  **Insert Data:** Store generic JSON blob in `TABLE_DATA` (Key -> Blob).
3.  **Append Log:** Store the document *id* in `TABLE_WAL` (SeqID -> id). The document itself is
    already going to `TABLE_DATA` in this same transaction, so the log records which document
    changed and leaves the content to the one authoritative copy.
4.  **Commit Redb.** (Data is safe).
5.  **Update Tantivy:** Parse JSON, extract indexed fields, add to Inverted Index. A ghost field
    is filled here from its source field's value, when the document matches its condition, and
    never from a value of its own: the body in `TABLE_DATA` holds the text once, however many
    columns analyse it. The one document builder serves the write and the WAL replay, so a
    replayed document indexes as it did when written.

**Threading Isolation:** All redb and tantivy operations are executed via `tokio::task::spawn_blocking` when called from async actors to maintain runtime performance.

### 4.2. Schema Strategy
* **Schemaless Storage:** Redb stores the full original JSON document for maximum flexibility.
* **Dynamic Indexing:** The ingest pipeline automatically detects and processes field types:
    * `id` -> Primary Key (Redb)
    * `routing_key` -> Sharding Key for consistent hashing
    * `text_fields` -> Tantivy Text fields, tokenized by the analyzer the field names (`default`, a Snowball stemmer such as `it_stem` or `it_stem_fold`, or the Croatian `hr_stem` / `hr_stem_fold`, which map Serbian Cyrillic to Latin before folding and stemming); see the Tokenizers table in the API reference
    * `numeric_fields` -> Tantivy FastField for range queries and aggregations
    * `ghost` fields -> Tantivy Text fields filled from another field of the stored body, for every document or under an `in` / `not_in` condition on a discriminator field; never stored, and taken out of every hit

### 4.3. Search Result Serialization
**Design Challenge:** Tantivy documents must be serializable for distributed actor communication.

**Solution:** JSON-based serialization pipeline using tantivy's native conversion:
```rust
// Convert tantivy documents to JSON for network transmission
let doc: TantivyDocument = searcher.doc(doc_address)?;
let json_string = doc.to_json(&schema);  // Native tantivy serialization
let json_doc: JsonValue = serde_json::from_str(&json_string)?;
// Returns Vec<(f32, JsonValue)> - fully serializable for actor messages
```

**Architecture Benefits:**
- **Network Compatibility:** JSON format enables cross-language client support
- **Type Safety:** Maintains Rust's type system throughout the conversion pipeline
- **Performance:** Uses Tantivy's native JSON conversion to avoid redundant marshaling, keeping high-QPS search fan-out responsive
- **Durability:** Documents are serialized only after redb commits (WAL-backed), ensuring every hit represents fully durable state even during replication recovery.
- **Actor Integration:** `Vec<(f32, JsonValue)>` seamlessly integrates with Kameo message passing

---

## 5. Replication & Consistency

> **Planned — not yet implemented.** Cluster nodes today each own their shards outright; there
> is no follower replication, `Promote`, or `Forwarding` role in the code. This section is the
> intended design, kept here because surrounding routing and WAL choices were made with it in
> mind.

The design is a **Unified Replication Model**. There is no distinct "Migration" code; migration is simply replication followed by a role switch.

### 5.1. The Protocol
1.  **Handshake:** Follower sends `CurrentSeqID`.
2.  **Snapshot (Cold):** If `CurrentSeqID == 0`, Leader streams:
    * Tantivy Segment Files (Immutable).
    * Redb Key/Value pairs (Iterated).
3.  **Catchup (Warm):** Leader streams live events from `TABLE_WAL`.
4.  **Synced:** Follower is within $N$ milliseconds of Leader.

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
  - **Scatter-Gather Mode:** Without `routing_key`, broadcasts across all shards and aggregates results. If `limit` is omitted, the configured `default_search_limit` is used.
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
* **Logic:** The `id` is hashed to determine the target Shard (Unicast). The `doc` is stored raw in Redb and indexed dynamically in Tantivy.

---

## 7. Async/Sync Integration Architecture

### 7.1. Threading Model: Async/Sync Isolation
**Architectural Constraint:** `redb` and `tantivy` are blocking/synchronous libraries, while Kameo actors and Axum operate in async context.

**Design Solution:** Strict isolation boundary using `tokio::task::spawn_blocking`:

```rust
// ✅ CORRECT: Actor method properly isolates blocking calls
async fn handle_search(&self, request: SearchRequest) -> Result<Vec<(f32, JsonValue)>, Error> {
    let store = Arc::clone(&self.store);
    
    // Offload blocking tantivy operations to thread pool
    let results = tokio::task::spawn_blocking(move || {
        store.search_documents(&request.query, request.limit)
    }).await??;
    
    Ok(results) // Can be serialized and sent to other actors
}

// ❌ WRONG: This would block the entire async runtime
async fn bad_example(&self, request: SearchRequest) -> Result<Vec<(f32, JsonValue)>, Error> {
    self.store.search_documents(&request.query, request.limit) // BLOCKS ASYNC RUNTIME!
}
```

### 7.2. HybridStore Thread Safety
* **Design:** `HybridStore` implements `Arc<T> + Send + Sync` for safe sharing
* **IndexWriter:** Protected by `Arc<Mutex<IndexWriter>>` for concurrent access
* **Sequence Counter:** Lock-free `AtomicU64` for WAL sequence generation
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
* **Pattern:** Clone `Arc<HybridStore>` into blocking tasks

### 7.3. Actor Communication Patterns
```rust
// Scatter-gather search across multiple shards
let mut search_tasks = Vec::new();
for shard_id in &shard_ids {
    let task = tokio::spawn(async move {
        let results = shard.handle_search(search_request).await;
        (shard_id, results)
    });
    search_tasks.push(task);
}

// Aggregate results from all shards
let mut all_results = Vec::new();
for task in search_tasks {
    match task.await {
        Ok((shard_id, Ok(shard_results))) => {
            for (score, doc) in shard_results {
                all_results.push((score, doc, shard_id));
            }
        }
        Ok((shard_id, Err(e))) => warn!("Shard {} failed: {}", shard_id, e),
        Err(e) => warn!("Task failed: {}", e),
    }
}

// Sort by relevance score and return top results
all_results.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
all_results.truncate(limit);
```

## 8. Modular Crate Architecture

### 8.1. Modular Design

```mermaid
flowchart TB
    subgraph Application["Application Layer"]
        Server["CameoDB Node<br/>Actor System<br/>HTTP API<br/>Request Routing<br/>Orchestration"]
        Client["client crate<br/>SDK / Client Libraries"]
        Mcp["mcp crate<br/>MCP Server<br/>AI Agent Tools<br/>Streamable HTTP + SSE Transport"]
    end

    subgraph Core["Core Infrastructure"]
        Storage["storage crate<br/>Hybrid Engine<br/>redb + Tantivy<br/>WAL / Search"]
        Cluster["cluster crate<br/>Consistent Hashing<br/>Node Identity<br/>Topology / Routing"]
    end

    Server -->|uses| Storage
    Server -->|routing decisions| Cluster
    Server -->|nests MCP router| Mcp
    Client -->|optional topology| Cluster
    Storage -->|shard metadata| Cluster
```

### 8.2. Crate Responsibilities
- **`server`:** Actor system (Kameo + Libp2p), HTTP API (Axum), request routing, orchestration, admin endpoints, thread-per-core worker pool
- **`storage`:** Hybrid storage engine (redb + tantivy), WAL, search functionality, schema evolution
- **`cluster`:** Consistent hashing (XXH3), node identity, topology management
- **`client`:** SDK for application integration (HTTP client, CLI REPL)
- **`mcp`:** Model Context Protocol server for AI agents (Streamable HTTP plus the legacy SSE transport, JSON-RPC, tool definitions)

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
2.  **Network Join:** Connects to DHT.
3.  **Reconciliation:** the node loads its persisted topology snapshot as *expectations* and
    converges on what peers actually report (matched / changed / added / missing are logged;
    the remote report wins). What it does **not** do yet is re-own shards: the
    ownership-check-and-`Forwarding` step listed in earlier drafts is part of the planned
    follower design in §5, and no shard migration happens today.

### 9.2. Zero-Downtime Migration (Soft Handoff)

> **Planned — not yet implemented**, like the follower protocol in §5 it depends on.

1.  **Candidate** joins as Follower.
2.  **Sync** completes.
3.  **Orchestrator** issues `Promote`.
4.  **Old Leader** switches to `Forwarding` state (updates internal pointer).
5.  **New Leader** takes over.
6.  **DHT** is updated.
## 🧠 Distributed Architecture Overview

CameoDB is designed as a **distributed, shared-nothing cluster**:

- **Per-node storage** is handled by the `server` crate with actors (`NodeOrchestrator`, `MicroshardActor`) on top of redb + Tantivy.
- **Routing & clustering** use a `ClusterCoordinator` actor with a consistent hash ring and libp2p Kademlia DHT.
- **Remote execution** is powered by Kameo remote actors over a custom libp2p swarm (TCP/QUIC/Noise/Yamux, no mDNS).
- **Scatter–gather** search and multi-node writes are implemented via a `RouterActor` that fans out to peers and aggregates results.
- **Event-driven metadata** - Cluster state changes, and is persisted, only when a message says so (`PeerDiscovered`, `PeerLost`, `MergeRemoteShards`). Nodes do not compare what they hold on a clock; what is left of clocks is in [2.3](#23-cluster-discovery).
- **State reconciliation** - On boot, nodes compare expected cluster topology from snapshots vs actual peer reports, logging discrepancies and converging to distributed reality.

For a detailed walkthrough of the node-side actors, routing decisions, remote flows, and metadata persistence, see:

- [`docs/README.md`](README.md) — the docs index, and how a write and a search cross the cluster

## 🔀 Operation Routing Workflows

Every client request follows the same top-level path: **HTTP handler → RouterActor → ClusterCoordinator routing decision → execute**. The routing decision determines whether the operation runs locally, is forwarded to a single remote node (unicast), or is fanned out to all nodes (broadcast).

### Routing Decision Logic

```
                         ┌──────────────────────┐
                         │  ClusterCoordinator  │
                         │  RouteOperation msg  │
                         └─────────┬────────────┘
                                    │
                         routing_key present?
                           ┌────────┴────────┐
                          YES                NO
                           │                 │
                    Hash ring lookup    RoutingDecision::
                           │              Broadcast
                    owner == local?
                     ┌─────┴─────┐
                    YES          NO
                     │           │
              RoutingDecision  RoutingDecision::Remote
                ::Local        { node_id, peer_addr }
```

- **Local**: The owning shard lives on this node. Execute directly.
- **Remote**: The owning shard lives on another node. Forward via cached `RemoteActorRef`.
- **Broadcast**: No routing key (e.g. search). Fan out to local + all known peers, merge results.

### Read (Search) Workflow

Searches have no routing key, so they always broadcast to gather results from all nodes.

```
HTTP POST /api/{index}/search
  │
  ▼
RouterActor::route_and_handle(routing_key=None)
  │
  ▼ RoutingDecision::Broadcast
  │
  ├── LOCAL ──→ Worker Pool (or actor mailbox fallback)
  │               └── OrchestratorEngine::orch_search()
  │                     └── Fan out to all local MicroshardActors
  │                           └── spawn_blocking { store.search() }
  │
  └── REMOTE (per peer, up to fanout_limit) ──→ try_remote()
        │
        ▼
      RemotePeerPool::get_orchestrator(node_id)    ◄── cache hit: O(1)
        ├── RwLock read → HashMap lookup           ◄── cache miss: swarm lookup, then cached
        │
        ▼
      remote_ref.ask(&ClientOp::Search)
        │
        ▼
      Remote node executes same local search path
        │
        ▼
  ┌────────────────────────────────────────────┐
  │  Merge: bounded score-aware top-K merge,   │
  │  then truncate to the requested limit      │
  └────────────────────────────────────────────┘
```

**Key characteristics:**
- Concurrent local + remote execution via `tokio::join!`
- Bounded shard and remote fan-out using configured concurrency limits
- Score-aware top-K merge keeps the strongest hits even when better remote results arrive later
- Configurable `broadcast_timeout` and `broadcast_fanout_limit`
- Streaming search variant available (`/search/stream`) returning NDJSON

### Write (Single Document) Workflow

Single writes always have a routing key (defaults to `doc.id`), so they are unicast to the owning node.

```
HTTP PUT /api/{index}/document
  │
  ▼
RouterActor::route_and_handle(routing_key=Some(doc.id))
  │
  ▼ Hash ring lookup → shard owner
  │
  ├── RoutingDecision::Local
  │     │
  │     ▼
  │   Worker Pool (Write is hot-path eligible)
  │     └── OrchestratorEngine::orch_write()
  │           └── Route to specific MicroshardActor via hash ring
  │                 └── writer_thread → redb WAL + Tantivy index
  │
  └── RoutingDecision::Remote { node_id, peer_addr }
        │
        ▼
      RouterActor::handle_remote() ──→ retry loop (configurable attempts)
        │
        ▼
      RouterActor::try_remote()
        │
        ▼
      RemotePeerPool::get_orchestrator(node_id)    ◄── cached lookup
        │
        ▼
      remote_ref.ask(&ClientOp::Write)
        │
        ▼
      Remote node executes same local write path
```

**Key characteristics:**
- Writes are **never broadcast** — the router rejects broadcast routing for writes
- Retry with configurable `remote_retry_attempts` and `remote_timeout`
- On repeated failure, triggers `RequestBootstrapRedial` to recover connectivity
- Each shard has a dedicated writer thread (no lock contention)

### Bulk Write Workflow

Bulk writes are the most complex path: documents are routed individually, then grouped by owning node for batched forwarding.

```
HTTP POST /api/{index}/_bulk
  │
  ▼
RouterActor::route_and_handle(no routing key)
  │
  ▼ Always runs on the node that received it: the fan-out below splits the batch by
  │ document, so no route for the whole batch saves a hop (OB22)
  │
  ▼
worker pool (engine_bulk_write) — or, when the batch must mint or grow the schema,
NodeOrchestrator::orch_bulk_write(index, docs[]), which settles the schema in the
mailbox and runs steps 3–6 in a task, off the mailbox
  │
  ├── 1. Schema Resolution
  │     └── Fingerprint cache → shard fallback
  │
  ├── 2. Staged Schema Validation
  │     └── Parallel Rayon validation + sequential evolution
  │
  ├── 3. Per-Document Routing (spawn_blocking + Rayon par_iter)
  │     └── For each doc: hash(routing_key) → ConsistentRing → target shard
  │
  ├── 4. Separate Local vs Remote
  │     ├── shard in self.shards → local_docs
  │     └── shard owned by other node → remote_docs (grouped by node_id)
  │
  ├── 5. Phase 3.1: Parallel Local Shard Processing
  │     └── Per-shard MicroshardActor::write_batch()
  │           └── writer_thread → redb WAL + Tantivy index
  │
  └── 6. Phase 3.2: Parallel Remote Forwarding (futures::join_all)
        │
        for each (node_id, docs_for_remote):
          │
          ▼
        NodeOrchestrator::forward_bulk_to_remote()
          │
          ▼
        RemotePeerPool::get_orchestrator(node_id)    ◄── cached lookup
          │
          ▼
        remote_ref.ask(&ClientOp::BulkWrite)
          │
          ▼
        Remote node runs orch_bulk_write() (recursive, same path)
```

**Key characteristics:**
- Documents are individually routed then batched by destination node
- Local and remote processing run in parallel
- Schema validation happens once on the entry node before routing
- Remote forwarding uses the same `RemotePeerPool` cache as other operations

### Connection Pool & Cache Invalidation

The `RemotePeerPool` eliminates repeated swarm registry/DHT lookups on every remote operation:

```
                    ┌───────────────────────────────────┐
                    │         RemotePeerPool            │
                    │  RwLock<HashMap<(Uuid, Channel),  │
                    │         RemoteActorRef>>          │
                    ├───────────────────────────────────┤
                    │  get_orchestrator(node, channel)  │──→ cache hit: clone ref
                    │  get_coordinator(node)            │──→ cache miss: lookup + cache
                    │  invalidate_peer(node)            │──→ evict all refs for node
                    │  invalidate_all()                 │──→ full cache clear
                    └───────────────────────────────────┘
                                    ▲
                                    │ invalidate_peer()
                    ┌───────────────┴───────────────┐
                    │  ClusterCoordinator           │
                    │  handle(PeerLost { node_id }) │
                    └───────────────────────────────┘
                                    ▲
                                    │ swarm event
                              Peer disconnected
```

**Integration points:**

| Call Site | Lookup Type | Purpose |
|---|---|---|
| `RouterActor::try_remote` | Orchestrator | Routed single operations (search, write) |
| `NodeOrchestrator::forward_bulk_to_remote` | Orchestrator | Bulk write forwarding |
| `ClusterCoordinator::exchange_shards_with_peer` | Coordinator | Shard metadata exchange |
| `ClusterCoordinator` peer discovery | Coordinator | Push this node's shard map to a new peer and pull the peer's |
| `ClusterCoordinator` delete forwarding | Orchestrator | Cross-cluster index deletion |

