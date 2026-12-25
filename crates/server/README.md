# CameoDB Node

The `server` crate hosts the CameoDB node process: a high-performance, actor-based database node that combines local hybrid storage (redb + Tantivy) with distributed coordination, routing, and remote execution over libp2p + Kameo.

This document focuses on the *node-side* architecture and the distributed workflows currently implemented.

---

## 1. Core Responsibilities

- **HTTP API surface**
  - Routes: `/api/{index}/search` (JSON), `/api/{index}/search/stream` (NDJSON, JSON fallback), `/api/{index}/document` (PUT, DELETE), `/api/{index}/document/stream` (NDJSON), `/api/{index}/_bulk` (POST), `/api/{index}/_bulk/delete` (POST), `/api/{index}/_config` (GET/PUT), `/api/{index}/_schema` (PATCH), `/api/{index}` (DELETE), `/_indexes`, `/_cluster/_indexes`, `/_cluster/health`.
  - Admin routes, mounted only when `admin_enabled` is on and required off by the `external` profile: `/_admin/memory` (GET), `/_admin/memory/purge` (POST), `/_admin/workers` (GET), `/_admin/audit` (GET), `/_admin/index/{index}/commit` (POST), `/_admin/index/{index}/evict-writer` (POST).
  - MCP routes, mounted unless `[mcp] enabled = false`: `/mcp` (POST — JSON-RPC; GET — Streamable HTTP listening stream; DELETE — session termination), and unless `legacy_sse_enabled = false`: `/mcp/sse` (GET — legacy SSE transport, POST — compatibility), `/mcp/messages?session_id=...` (POST — legacy message endpoint).
  - Translates requests into strongly-typed operations (`ClientOp`) and hands them to `RouterActor`.
  - Middleware, outermost first: trace, catch-panic (a panicking handler becomes a masked `500` rather than a dropped connection), the browser guard (with authentication off, another site's `Host` or `Origin` refused), CORS, authentication, request timeout, arrival stamp (`REQUEST_STARTED_AT`, taken just inside the timeout so the deadline checks downstream measure the same budget the client is waiting on), admission guard, body limit, decompression, compression. The admission guard is two refusals in one layer: a concurrency semaphore, and a backlog gate that refuses when the pool's predicted wait plus the work's estimated cost exceeds the budget the request has left — both `503`, both carrying `Retry-After`. `/_cluster/health` is exempt from the semaphore and `/_admin/*` from the backlog gate, so neither the probe that evicts a node nor the endpoint that explains why it is refusing is starved by the load it is reporting on. CORS is deny-all by default and permissive only when `cors_allowed_origins` contains `"*"`, which the `internal` and `external` profiles reject. ConnectInfo is enabled at serve for client-address extraction.
- **Local orchestration**
  - Manages microshards (`MicroshardActor`) and their storage configuration.
  - Ensures all redb/tantivy I/O is executed via `tokio::task::spawn_blocking`.
- **Cluster coordination**
  - Manages the libp2p swarm and Kademlia DHT.
  - Tracks peer nodes, shard ownership, and consistent-hash routing.
- **Distributed execution**
  - Uses Kameo remote actors over libp2p to forward operations to remote nodes.
  - Implements scatter–gather broadcast for search and multi-node writes.

---

## 2. Main Actors & Data Flow

### 2.1 RouterActor

The `RouterActor` is the primary ingress for database operations on a node.

- Input: `ClientOp`, representing logical client operations:
  - `Search { index, query, limit, fields, sort }` - Search with optional field projection and sorting
  - `Stream { index, query, limit, fields, sort }` - Streaming search with optional field projection and sorting
  - `Write { index, id, routing_key, doc }` - Single document write
  - `BulkWrite { index, docs }` - Batch document write
  - `GetConfig { index }`, and `PrepareSchema` / `ApplySchema` / `ReleaseSchemaChange` (the two phases of a cluster-wide `PUT /_config`, sent node to node) (Schema management)
  - `GetRawSchema { index }`, `ReconcileSchema { index }`, `FinishDrop { index, dropped_at }`, `SchemaRecords` (node to node: a peer's schema as stored, a request to agree on learned fields, finishing a drop a node was down for, and every schema record a node holds)
  - `ListIndexes { include_data_size }`, `ListClusterIndexes { include_data_size }` (Metadata)
  - `GetIdentity` (Node identity information)
  - `DeleteIndex { index, delete_schema }` (Index Management)
- Responsibilities:
  - Ask the `ClusterCoordinator` for a routing decision:
    - `RoutingDecision::Local`
    - `RoutingDecision::Remote { node_id, peer_addr }`
    - `RoutingDecision::Broadcast`
  - Execute the chosen path:
    - Local → delegate to `NodeOrchestrator` on this node via the hot-path worker pool when eligible.
    - Remote → call `handle_remote` / `try_remote` with retries + timeouts.
    - Broadcast → fan out to local + remote nodes with bounded concurrency and aggregate results using score-aware top-K merging.
- Telemetry:
  - Tracks broadcast attempts and failures via `AtomicU64` counters.

### 2.2 NodeOrchestrator

`NodeOrchestrator` owns the node’s identity and all local shards.

- **Core Fields:**
  - `identity: NodeIdentity` (UUID, name, vnode tokens)
  - `shards: HashMap<Uuid, MicroshardActor>` (all local microshards)
  - `routing_ring: ConsistentRing` (for shard placement)
  - `config: NodeConfig` (node configuration)
  - `coordinator: Option<ActorRef<ClusterCoordinator>>` (for shard registration)
- **Performance Optimizations:**
  - `schema_cache: Arc<ArcSwap<HashMap<String, Arc<IndexSchema>>>>` (lock-free schema cache)
  - `fingerprint_index: Arc<ArcSwap<HashMap<u64, String>>>` (reverse lookup for cache hits)
  - `engine: Option<Arc<OrchestratorEngine>>` (shared lock-free state for worker pool)
  - `worker_tx: Option<OrchestratorWorkerTx>` (hot-path worker pool for Write/Search operations)
  - `read_runtime: Option<Arc<tokio::runtime::Runtime>>` (dedicated runtime for read I/O isolation)
  - `remote_peer_pool: Option<Arc<RemotePeerPool>>` (cached remote actor references)
- **Startup:**
  - Hydrates existing shards from disk
  - Registers shard assignments with `ClusterCoordinator`
  - Spawns worker pool for concurrent hot-path operations
- **Message handling:**
  - `Message<ClientOp>` is the peer entry: what a worker can serve (`worker_eligible`) runs on
    the peer lane — `engine.execute` in a task, bounded by a semaphore sized like the worker
    pool — and falls back to the actor when the lane is full or the op needs the actor
  - `Message<OnActor>` is the actor's own handling, used by this node's router for ops a worker
    declined or could not take; an op whose rest waits on a peer (a canvass, a forward) is
    answered through a `DelegatedReply` from a task, so the mailbox never waits on a peer
  - Hot-path operations (Write, Search) bypass actor mailbox via worker pool
  - Uses `spawn_blocking` for all redb/tantivy calls
  - A worker re-checks the deadline when it dequeues a job: time spent since the request
    arrived, plus twice the measured service time for that class of operation, must fit the
    budget left, or the job is refused instead of run and counted as `dispatch.abandoned`. The
    reserve is capped at half the budget, so a freshly arrived job is always admitted — an
    uncapped reserve refuses everything, stops the samples that would correct the estimate, and
    never recovers
  - When every worker queue is full, a node with a request timeout refuses rather than diverting
    to the actor mailbox: that path waits for a slot rather than failing and checks no deadline,
    so it reinstated the overload it was meant to relieve. A node with no timeout configured has
    no deadline to fail and still takes the fallback, counted as `dispatch.actor_mailbox_fallbacks`
- **Remote capability:**
  - `#[derive(Actor, RemoteActor)]`
  - `#[remote_message("cameo.orchestrator.client_op")] impl Message<ClientOp>` enables remote `ask`

### 2.3 MicroshardActor

Each `MicroshardActor` manages a single shard’s data and index. Despite the name it is not
spawned as an actor: the node orchestrator holds its shards in a map and calls them directly, and
a peer reaches a shard only through the orchestrator's `ClientOp`.

- Storage:
  - redb for durable KV and WAL.
  - Tantivy for full-text search.
- All storage operations are executed inside `spawn_blocking` to avoid blocking async executors.

### 2.4 ClusterCoordinator & DistributedCluster

`ClusterCoordinator` owns a `DistributedCluster` and exposes cluster operations via actor messages.

- **Core State**:
  - `cluster: DistributedCluster` - The underlying distributed cluster instance
  - `shard_assignments: HashMap<Uuid, ShardMetadata>` - Which shards live on which nodes
  - `ring: ConsistentRing` - Used for consistent hashing
  - `state: ClusterState` - Current cluster health (`Active`, `Degraded`, `Failed`)
  - `expected_nodes: HashMap<Uuid, NodeInfo>` - Authoritative registry of all known cluster nodes (active or disconnected)
  - `expected_shards: HashMap<Uuid, ShardMetadata>` - Shards expected from snapshot for reconciliation
  - `generation: u64` - Cluster state generation number for versioning
  - `state_store: Option<Arc<ClusterStateStore>>` - Persistent metadata storage (metadata.redb)
  - `local_orchestrator: Option<ActorRef<NodeOrchestrator>>` - Reference to local orchestrator for coordinated operations
  - `topology_subscribers: Vec<watch::Sender<ConsistentRing>>` - Subscribers for topology updates; each holds the latest ring
  - `remote_peer_pool: Option<Arc<RemotePeerPool>>` - Cached remote actor references

- **Key Messages**:
  - `InitSwarm` / `ShutdownSwarm` - Swarm lifecycle.
  - `DiscoverPeers`, `GetStatus` - Cluster observability.
  - `RegisterLocalShards` + `rebuild_ring()` - Maintain shard metadata.
  - `RouteOperation` → `RoutingDecision` - Read/write routing.
  - `GetKnownPeers` → `Vec<KnownPeer>` - Broadcast fan-out.
  - `PeerDiscovered` / `PeerLost` - Membership events trigger state transitions.
  - `MergeRemoteShards` - Reconcile remote node shard reports with local expectations.

- **Event-Driven State Management**:
  - Nothing is compared on a clock: an event marks what a peer is owed, and an exchange with it is tried until the peer has it (`cluster_coordinator/link.rs`).
  - State transitions occur only on membership events (`PeerDiscovered`, `PeerLost`).
  - Cluster metadata persisted inline with state changes to `metadata.redb`.
  - Pure Kameo actor message-driven lifecycle.

---

## 3. Networking & Remote Actors

### 3.1 Libp2p Swarm & Kademlia

The node builds a custom libp2p swarm with:

- TCP (nodelay), QUIC, Noise, Yamux.
- Kademlia DHT for peer discovery, and a record per node mapping its libp2p peer id to its node
  UUID. Shard maps do not go through the DHT: coordinators push and pull them directly, on every
  connection and every shard registration.
- Custom `DhtBehaviour`:
  - `kademlia: kad::Behaviour<MemoryStore>`.
  - `kameo: kameo::remote::Behaviour`.

After the swarm is built, the code calls:

```rust
swarm.behaviour_mut().kameo.init_global();
```

This wires Kameo’s remote registry into the swarm so actor lookups and remote messaging flow over libp2p.

### 3.2 Remote Actor Naming & Registration

To make nodes discoverable for remote calls, CameoDB uses stable actor names:

- `orchestrator-{node_id}` for `NodeOrchestrator`.
- `shard-{shard_id}` for `MicroshardActor` (planned for direct shard-to-shard calls).

On startup, after `NodeOrchestrator` is spawned, the node:

1. Computes the name using `orchestrator_remote_name(node_id)`.
2. Calls `orchestrator_ref.register(name).await` to register with the Kameo registry.

### 3.3 Remote Call Path (`RouterActor::try_remote`)

When `ClusterCoordinator` decides that an operation should be routed to a remote node:

1. `RouterActor::handle_remote` applies retries and timeouts.
2. Each attempt calls `RouterActor::try_remote`:
   - Builds the orchestrator name from the target node’s UUID.
   - Uses `RemoteActorRef::<NodeOrchestrator>::lookup(name).await`.
   - On success, forwards the original `ClientOp` with `remote.ask(&op).await`.
3. Errors and timeouts are logged and converted into `OrchestratorError`.

This path reuses the same `ClientOp` semantics on remote nodes as on the local node.

---

## 4. Routing & Distribution Semantics

### 4.1 Single-Key Read/Write Routing

For **writes**, the system derives an effective `routing_key` using the following priority:

1. **Explicit routing_key from the client payload** (if provided).
2. **Document id field**: if the JSON document has an `"id"` field, that value is used.
3. **Derived key from document bytes**: if neither of the above is present, the document is
   serialized to JSON, hashed using XXH3-64, and hex-encoded into a stable key.

This effective key is then used consistently across the cluster:

1. `RouterActor` sends `RouteOperation { routing_key, operation_type }` to `ClusterCoordinator`.
2. `ClusterCoordinator::decide_route`:
   - Uses `ConsistentRing::get_owner(key)` (XXH3 based) to map key → `shard_id`.
   - Uses `shard_owner(shard_id)` to map `shard_id` → `node_id`.
   - Looks up node address in `peer_nodes`.
   - Returns:
     - `RoutingDecision::Local` if the owner node is the local node.
     - `RoutingDecision::Remote { node_id, peer_addr }` if a remote owner is known.
     - `RoutingDecision::Broadcast` if metadata is missing.
3. `RouterActor` executes the routing decision:
   - Local: calls `NodeOrchestrator` directly.
   - Remote: uses Kameo remote actors as described above.
   - Broadcast: falls through to scatter–gather.

This gives you single-owner semantics for keyed **writes** across the cluster while still
providing a deterministic, evenly distributed fallback when clients do not specify a
routing key explicitly.

**Metadata operations** (`GetConfig`, `ListIndexes`) execute on the node handling the HTTP request, from its local `HybridStore`. `GetConfig` for an index this node holds no schema for asks its peers (on the worker lane, never the mailbox) and answers with theirs, marked `held_here: false`.

**Schema changes** (`PUT /_config`, `PATCH /_schema`) are decided once for the cluster: the receiving node's HTTP task asks every node `PrepareSchema` (what it holds, its documents, the built columns the change touches), decides one version, owner and verdict, then sends every node `ApplySchema`. Each node reserves the index for the change between the two steps, so concurrent changes are applied one after the other. Fields a write adds are agreed the same way, in the background (`SchemaReconciler`): each is learned, its type widened to hold every value, and the merged schema applied on every node. `PATCH /_schema` takes the same round: its flag edits are made to the schema the cluster holds — the preferred one, with fields only some nodes learned from writes — and phase one confirms that is still what the cluster holds, making the edit again on top of a change that landed first. A dropped index leaves a record one version above it, and that record overtakes any schema at or below it (`storage::count_drops`): a node that was down for the drop and still holds the index is told to finish it (`FinishDrop`) by any lookup, schema change or reconcile that meets it, and each node compares its records with a peer's when the peer connects and every 30 s (`sweep_schemas`), so the late node drops it within seconds. See `cluster_coordinator/schema_change.rs` and the API reference.

**Cluster-wide Metadata** (`ListClusterIndexes`) is an exception: it broadcasts to all nodes to aggregate index statistics and shard counts across the cluster.

Schema metadata is cached per node inside `NodeOrchestrator` to avoid repeated redb reads on every request. The cache is populated on first read (`_config`), updated on schema evolution or `ApplySchema`, and returned on subsequent requests with fields sorted (`id` first, others alphabetical).

### 4.2 Broadcast / Scatter–Gather

When there is **no routing_key**, or the coordinator chooses `Broadcast` because of missing metadata, the router performs a scatter–gather:

1. Ask `ClusterCoordinator` for the peers via `GetBroadcastPeers`, those lost or not yet discovered
   included, each with the number of shards the shard map gives it.
2. Ask up to `broadcast_fanout_limit` of them. The rest count as nodes that did not answer.
3. Execute in parallel:
   - Local `handle_client_op` over local microshards, with shard-level concurrency bounded by `max_concurrent_shard_searches`.
   - Remote `try_remote` calls to selected peers, each wrapped in `timeout(broadcast_timeout, ...)` and bounded by `max_concurrent_remote_searches`.
4. Aggregate results:
    - **Search**:
      - Collect `hits` arrays from successful responses.
      - Merge into a bounded score-aware top-K set capped by the requested limit.
      - Allow later higher-scoring remote hits to displace weaker early hits.
      - Report `hits_returned`, `total_hits`, `limit`, `offset`.
      - Add up `stats.shards` and `errors` from each node's own answer (`Coverage`). A node that did
        not answer is named in `stats.nodes.failed`, and all its shards count as failed.
   - **Write/BulkWrite**:
     - Report number of nodes contacted, succeeded, and failed.
   - Other operations:
     - Return first successful result or an aggregated failure.
5. Count the broadcast and the nodes that failed it (`broadcasts` on `/_admin/workers`).

This implements a distributed search/read path suitable for fan-out queries across nodes while preserving timeouts, bounded concurrency, and bounded in-memory result merging.

---

## 5. Error Handling & Telemetry

- **Error types**:
  - `OrchestratorError` for node-level orchestration failures. A peer's failure comes back as
    one too: it is the error half of the remote `ClientOp` reply.
- **Retries & timeouts**:
  - Remote routing uses bounded retries (`remote_retry_attempts`) and per-attempt `remote_timeout`.
  - Broadcast uses `broadcast_timeout` per remote call.
- **Telemetry**:
  - Broadcast paths track:
    - Total broadcast attempts.
    - Broadcast failures (per failed shard/node).

### Graceful Shutdown

CameoDB implements a 5-phase graceful shutdown process, with an emergency timeout of 120s
that forces process exit if the whole sequence overruns:

| Phase | Operation | Timeout | Critical |
|-------|-----------|---------|----------|
| 1 | Close MCP sessions | 5s | No |
| 2 | Drain HTTP connections | 10s | No |
| 3 | Shutdown all shards | 60s | **Yes** |
| 4 | Shutdown the read thread pool | 10s | No |
| 5 | Shutdown coordinator | 10s | No |

Phase 4 runs after the shards because their shutdown is what the last reads execute against.
The audit sink is flushed last of all, after every other subsystem, so its final rollups land
in the trail rather than being lost with the process.

**Phase 3 (Shard Shutdown) includes:**
- Commit any pending Tantivy writes with data durability
- Flush redb WAL via `Durability::Immediate` transaction
- Clear all in-memory caches
- Stop writer threads

**Signal Handling:**
- The first SIGINT (Ctrl+C) or SIGTERM starts the graceful shutdown
- A second SIGINT or SIGTERM during it exits at once with status 1, as does a shutdown still
  running at 120 s. An acknowledged write is replayed from the WAL at the next start; with
  `wal_sync = false`, the writes since the last commit can be lost, as in a crash
- Windows: CTRL+C, CTRL_CLOSE and CTRL_SHUTDOWN, and a service stop from the service manager
- A node a cluster refused to take in (it brought new shards to a cluster that holds an index)
  shuts down the same way and exits with the reason as its error

This ensures clean state for fast startup (zero WAL replay) on next boot.

---

## 6. Cluster Metadata Persistence & State Reconciliation

### 6.1 Event-Driven Persistence

Cluster metadata is persisted to `metadata.redb` using a **zero-polling, event-driven** approach:

- **No background tasks** - All persistence triggered inline with state-changing actor messages.
- **No timeouts** - State transitions occur only on actual membership events.
- **Message-driven lifecycle** - Fully aligned with Kameo actor model.
- **Serialization format** - All metadata is serialized as JSON (`serde_json`) for unified, debuggable persistence. Deserialization errors on startup are treated as fresh cluster state (graceful upgrade from older formats).

**Persistence Triggers:**
- `PeerDiscovered` → Update node registry, evaluate cluster state, persist snapshot.
- `PeerLost` → Mark node inactive, transition state (e.g., Active → Degraded), persist.
- `MergeRemoteShards` → Reconcile shard metadata, update assignments, persist.

**Persisted Data (`metadata.redb` tables):**
- `cluster_config` - Generation number, expected node count, last stable timestamp.
- `shard_assignments` - Per-shard metadata (node owner, vnode tokens, document count, storage bytes).
- `node_registry` - Node info (UUID, address, shard count, first/last seen timestamps).
- `ring_snapshot` - (Reserved for future ring serialization optimization).

### 6.2 State Reconciliation on Boot

When a node restarts with persisted metadata, it performs **snapshot-vs-reality reconciliation**:

**Boot Sequence:**
1. Load `metadata.redb` → `PersistedClusterTopology`.
2. Extract `expected_nodes` (nodes from last run) → mark as Inactive.
3. Extract `expected_shards` (shard assignments from snapshot) → store for comparison.
4. Set initial state to `Degraded` (only local node active, others expected).
5. Wait for peer discovery via libp2p Kademlia.

**Reconciliation on Peer Join:**
When a remote node sends `PeerDiscovered` and reports its shards via `MergeRemoteShards`, the
shards of a node this node has never known — no shard of its in the map or the snapshot — are
refused first while any index exists: they would take key ranges whose documents do not move.
They stay out of the ring, the node is told why (`JoinRefused`) and, holding no documents, shuts
down. With no index, a new node is taken in like any other. Then:

1. **Compare** actual reported shards vs expected shards from snapshot.
2. **Categorize**:
   - **Matched**: Shard exists, metadata unchanged (document count, storage bytes match).
   - **Changed**: Shard exists but metadata differs (e.g., +200 docs since last shutdown).
   - **Added**: Shard not in snapshot (new shard created on remote node).
   - **Missing**: Expected from snapshot but not reported (possible data loss or migration).
3. **Log** detailed reconciliation results for operational visibility.
4. **Accept** remote node's reported state as source of truth.
5. **Persist** reconciled cluster topology to `metadata.redb`.

**Example Reconciliation Log:**
```
INFO ClusterCoordinator: reconciling node state with snapshot
  node=b2c3d4e5-... matched=1 added=1 changed=1 missing=1

INFO New shards not in snapshot
  node=b2c3d4e5-... shards=[shard-uuid-4]

INFO Shard state changed since snapshot
  node=b2c3d4e5-... shard=shard-uuid-1
  expected_docs=1000 actual_docs=1200
  expected_bytes=5242880 actual_bytes=6291456

WARN Expected shards from snapshot not reported by node
  node=b2c3d4e5-... shards=[shard-uuid-3]
```

### 6.3 Cluster State Machine

Simplified reactive state machine with three states:

- **Active** - All expected nodes present and healthy.
- **Degraded** - Some expected nodes inactive or missing.
- **Failed** - Too few nodes to operate reliably (< 50% quorum).

**State Transitions:**
- `PeerDiscovered` → May transition Degraded → Active if all nodes rejoined.
- `PeerLost` → May transition Active → Degraded or Degraded → Failed.
- No waiting states, no timeouts - purely reactive to membership events.

---

## 7. Date Field Handling & Indexing

CameoDB provides flexible date handling that accepts multiple input formats during writes and automatically normalizes them for Tantivy indexing while preserving the original JSON in redb.

### 7.1 Write Path: Date Normalization

When documents are indexed with date fields, the storage layer (`crates/storage`) automatically detects and normalizes various date formats:

**Supported Input Formats** (one parser, `parse_date_str_to_tantivy`, serves writes, WAL replay and query literals alike):

| Shape | Examples | Read as |
|---|---|---|
| RFC 3339 with an offset | `2024-01-05T12:00:00Z`, `2024-01-05T12:00:00+01:00`, `2024-01-05T12:00:00.123Z` | that instant |
| RFC 2822 (mail and HTTP headers) | `Fri, 05 Jan 2024 12:00:00 +0000` | that instant |
| Naive datetime, year first | `2024-01-05 12:00:00`, `2024-01-05T12:00`, `2024/01/05 12:00:00`, `2024.01.05T12:00:00` | UTC |
| Date, year first | `2024-01-05`, `2024/01/05`, `2024.01.05`, `20240105` | midnight UTC |
| Slash date, year last: month first (American) | `01/05/2024`, `1/5/2024`, `01/05/2024 12:00`, `01/05/2024 12:00:00` | January 5th, UTC |
| Dotted date, year last: day first (European) | `05.01.2024`, `5.1.2024`, `05.01.2024 12:00`, `05.01.2024 12:00:00` | January 5th, UTC |
| Named month | `Jan 5, 2024`, `January 5, 2024`, `Jan 5 2024`, `5 Jan 2024`, `5 January 2024` | midnight UTC |
| Compact datetime | `20240105120000`, `202401051200` | UTC |
| Epoch seconds as text | `1704456000` (10–11 digits, 2000 onward) | that second |
| Year-month | `2024-06` | first day of the month |
| Year | `2024` | January 1st |

A JSON **number** in a date field is whole seconds since the epoch, never milliseconds: guessing the
unit from the magnitude would silently move a date by decades.

**One reading per separator.** A slash date is always read month first and a dotted date always
day first, so `03/04/2024` is March 4th and `03.04.2024` is April 3rd. A value only the other order
can read — `15/03/2024`, `03.15.2024` — is refused rather than read that way: accepting it would
read one field's dates two ways, with nothing to say which row used which. The year must be
written out as four digits in every naive shape (`0476-09-04` is fine), so `01/05/24`, `24-01-05`
and `Jan 5, 24` are refused — chrono would read each as the year 24. A refused value refuses its
document with `400`, naming the field.

**Sources written the other way round.** `cameodb client data load` decides the order per date
column and per separator from its sample. A column whose sample holds a value only the other order
can read (`15/03/2024` with slashes, `03.15.2024` with dots) and none only the node's order can is
read that way, and its cells are sent as ISO dates (`2024-03-15`) — so the node always receives a
date it reads one way. With no such evidence, or evidence both ways, the column keeps the node's
order. See the client README.

**Indexing Behavior:**
1. Original JSON document stored unchanged in redb (preserves exact input)
2. Date strings parsed and normalized to Tantivy `DateTime` (UTC timestamps)
3. Timestamps clamped to Tantivy safe range to avoid i64 overflow
4. Both single writes (`apply_op`) and batch writes (`apply_batch`) use consistent parsing

**Example:**
```json
{
  "id": "book123",
  "title": "Database Systems",
  "publication_date": "2001"
}
```

Stored in redb as-is, but indexed in Tantivy as `2001-01-01T00:00:00Z` for efficient range queries and sorting.

### 7.2 Schema Type Inference

The `FieldDef::infer_type_from_value` method automatically detects date strings during schema evolution:

1. Checks if string matches RFC 3339 or RFC 2822
2. Checks if string matches a naive date or datetime shape — the same list the writer parses
   (`parse_naive_datetime`), so a column inferred as a date is one the writer can index
3. If any match, field type is set to `TantivyFieldType::Date`

Epoch seconds, compact datetimes, year-month and year-only strings are parsed on write but not
inferred: as a string, `2024` or `1704456000` is as likely an identifier as a date.

This enables automatic date field detection when ingesting CSV/JSON data without explicit schema definition.

### 7.3 Date Field Configuration

Date fields in Tantivy are indexed with:
- `INDEXED` - Enables range queries and filtering
- `FAST` - Enables sorting and aggregations
- Stored in redb only (not in Tantivy) to minimize index size

**Schema Example:**
```json
{
  "fields": {
    "publication_date": {
      "field_type": "date",
      "indexed": true,
      "stored": false,
      "fast": true
    }
  }
}
```

### 7.4 Implementation Details

**Parser location**: `crates/storage/src/schema.rs` — `parse_date_str_to_tantivy` returns
`(tantivy_datetime, original_timestamp, clamped_timestamp)`; `parse_naive_datetime` holds the
naive shapes both it and inference read.

**Writing**: `add_json_value_to_doc` is the one place a JSON value becomes a Tantivy value, called
by single writes, batch writes and WAL replay, so a document indexes on recovery exactly as it did
on write. A date field takes a parseable string or whole epoch seconds; a list is several values.

**Sorting across shards**: each shard orders by its fast column, and the gather merges by
`storage::date_sort_secs`, which reads a value in every shape the writer indexes — text, epoch
seconds, or a list's first value — so the merged order is the shards' order.

---

## 8. Current Distributed Feature Coverage

The `server` crate currently supports:

- Local hybrid-search storage with per-shard actors and blocking I/O isolation.
- Clustered routing using consistent hashing and shard assignments.
- Remote execution of logical `ClientOp` operations on other nodes via Kameo + libp2p.
- Scatter–gather broadcast for unkeyed search and multi-node writes.
- **Event-driven cluster metadata persistence** with zero-polling architecture.
- **Snapshot-based state reconciliation** on boot with discrepancy logging.
- **Simplified cluster state machine** (Active/Degraded/Failed) triggered by membership events.
- Basic resilience hooks (retries, timeouts) and telemetry.

Planned future work includes:

- Ring snapshot persistence optimization for faster boot (10-40x) on large clusters.
- Cluster state history tracking for SLA monitoring and failure forensics.
- Health metrics persistence for capacity planning.
- Dedicated remote registry/connector module to cache `RemoteActorRef`s.
- Configurable fallback modes (e.g. local-only when remoting is disabled).

---

## 9. Distributed Flows (Sequence Diagrams)

This section illustrates the main distributed workflows implemented by the `server` crate.

### 9.1 Local Read/Write

```mermaid
sequenceDiagram
    autonumber
    participant Client
    participant HTTP as HTTP API
    participant Router as RouterActor
    participant Coord as ClusterCoordinator
    participant Orchestrator as NodeOrchestrator
    participant Shards as MicroshardActors

    Client->>HTTP: HTTP request (Search / Write / BulkWrite)
    HTTP->>Router: ClientOp
    Router->>Coord: RouteOperation { routing_key, op_type }
    Coord-->>Router: RoutingDecision::Local

    Router->>Orchestrator: ClientOp
    Orchestrator->>Shards: per-shard ops (via Actor messages)
    Shards->>Shards: redb + Tantivy via spawn_blocking
    Shards-->>Orchestrator: shard-level replies
    Orchestrator-->>Router: aggregated JSON result
    Router-->>HTTP: JSON result
    HTTP-->>Client: HTTP response
```

### 9.2 Remote Read/Write

```mermaid
sequenceDiagram
    autonumber
    participant Client
    participant HTTP as HTTP API
    participant Router as RouterActor (local)
    participant Coord as ClusterCoordinator (local)
    participant RemoteOrch as NodeOrchestrator (remote node)
    participant RemoteShards as MicroshardActors (remote)

    Client->>HTTP: HTTP request (Search / Write / BulkWrite)
    HTTP->>Router: ClientOp
    Router->>Coord: RouteOperation { routing_key, op_type }
    Coord-->>Router: RoutingDecision::Remote { node_id, peer_addr }

    loop up to remote_retry_attempts
        Router->>Router: handle_remote (timeout + retry)
        Router->>RemoteOrch: Kameo remote ask(ClientOp) via libp2p and kameo::remote::Behaviour
        RemoteOrch->>RemoteShards: per-shard ops
        RemoteShards->>RemoteShards: redb + Tantivy via spawn_blocking
        RemoteShards-->>RemoteOrch: shard-level replies
        RemoteOrch-->>Router: aggregated JSON result
    end

    Router-->>HTTP: JSON result or OrchestratorError
    HTTP-->>Client: HTTP response
```

### 9.3 Broadcast Search (Scatter–Gather)

```mermaid
sequenceDiagram
    autonumber
    participant Client
    participant HTTP as HTTP API
    participant Router as RouterActor (local)
    participant Coord as ClusterCoordinator
    participant LocalOrch as NodeOrchestrator (local)
    participant LocalShards as MicroshardActors (local)
    participant RemoteOrchN as NodeOrchestrator (remote peers)
    participant RemoteShardsN as MicroshardActors (remote peers)

    Client->>HTTP: HTTP search without routing_key
    HTTP->>Router: ClientOp::Search
    Router->>Coord: RouteOperation { routing_key = None, Read }
    Coord-->>Router: RoutingDecision::Broadcast

    Router->>Coord: GetKnownPeers
    Coord-->>Router: Vec<KnownPeer> (node_id, address)
    Router->>Router: select up to broadcast_fanout_limit peers

    par Local search
        Router->>LocalOrch: ClientOp::Search
        LocalOrch->>LocalShards: shard-level search
        LocalShards->>LocalShards: Tantivy search via spawn_blocking
        LocalShards-->>LocalOrch: hits per shard
        LocalOrch-->>Router: local JSON result { hits, ... }
    and Remote fan-out
        loop for each selected peer
            Router->>RemoteOrchN: Kameo remote ask(ClientOp::Search) with broadcast_timeout
            RemoteOrchN->>RemoteShardsN: shard-level search
            RemoteShardsN->>RemoteShardsN: Tantivy search via spawn_blocking
            RemoteShardsN-->>RemoteOrchN: hits per shard
            RemoteOrchN-->>Router: remote JSON result { hits, ... } or error
        end
    end

    Router->>Router: bounded top-K merge by _score, shards and errors added up
    Router-->>HTTP: aggregated JSON { hits, stats, errors }
    HTTP-->>Client: HTTP response
```

---

## 10. TLS/HTTPS Configuration

The server supports native HTTPS via rustls for encrypted client connections. This is essential for production deployments where data security is required.

### Configuration

Add TLS configuration to your `cameodb.toml`:

```toml
[network.http]
bind_address = "127.0.0.1"
port = 9480

[network.http.tls]
enabled = true
cert_file = "/path/to/cert.pem"
key_file = "/path/to/key.pem"
```

A loopback bind infers `profile = "local"`. Serving TLS off-box means a non-loopback
`bind_address`, and that requires a declared `profile` under `[node]` plus the posture it
enforces — `external` requires authentication and refuses to start without it. See
[docs/CONFIGURATION.md](../../docs/CONFIGURATION.md) for the profiles and a complete
reachable-node example.

### Quick Start with TLS

1. **Generate a self-signed certificate** (for testing/development):
```bash
openssl req -x509 -newkey rsa:4096 -keyout key.pem -out cert.pem -days 365 -nodes \
  -subj "/C=US/ST=State/L=City/O=Organization/CN=localhost"
```

2. **Configure TLS in cameodb.toml**:
```toml
[network.http.tls]
enabled = true
cert_file = "/path/to/cert.pem"
key_file = "/path/to/key.pem"
```

3. **Start the server**:
```bash
cameodb
# Server will now be available on https://localhost:9480
```

### Production Certificates

For production deployments, use certificates from a trusted Certificate Authority (CA):

```toml
[network.http.tls]
enabled = true
cert_file = "/etc/letsencrypt/live/yourdomain.com/fullchain.pem"
key_file = "/etc/letsencrypt/live/yourdomain.com/privkey.pem"
```

### Linux System Certificate Paths

For production Linux deployments, follow standard filesystem hierarchy and security practices:

**Recommended directory structure:**
```
/etc/cameodb/certs/          # CameoDB-specific certificate directory
├── cert.pem                 # Certificate file (644 root:root)
├── key.pem                  # Private key file (600 root:root)
└── ca-cert.pem              # CA certificate for client validation (644 root:root)
```

**Security best practices for production:**
```bash
# Create certificate directory
sudo mkdir -p /etc/cameodb/certs
sudo chmod 755 /etc/cameodb/certs

# Copy certificates with proper permissions
sudo cp cert.pem /etc/cameodb/certs/
sudo cp key.pem /etc/cameodb/certs/

# Set restrictive permissions
sudo chmod 644 /etc/cameodb/certs/cert.pem    # Certificate can be world-readable
sudo chmod 600 /etc/cameodb/certs/key.pem     # Private key must be restricted
sudo chown root:root /etc/cameodb/certs/*.pem
```

**Configuration with standard paths:**
```toml
[network.http.tls]
enabled = true
cert_file = "/etc/cameodb/certs/cert.pem"
key_file = "/etc/cameodb/certs/key.pem"
```

### Client Connection with TLS

When connecting to a TLS-enabled CameoDB server:

```bash
# Interactive CLI with HTTPS
cameodb client --interactive --connect https://localhost:9480

# For self-signed certificates (development only)
cameodb client --interactive --connect https://localhost:9480 --insecure
```

**`--insecure-source` for remote data sources** (deliberately separate from `--insecure`,
which concerns the connection to the CameoDB server):
```bash
# Load schema from an external HTTPS URL whose certificate does not validate
cameodb client schema detect https://external.com/schema.csv --insecure-source

# Same for a data load
cameodb client data load myindex https://external.com/data.csv --insecure-source
```

### TLS Configuration Options

| Option | Description | Required |
|--------|-------------|----------|
| `enabled` | Enable/disable TLS (default: `false`) | No |
| `cert_file` | Path to PEM certificate file | Yes (when enabled) |
| `key_file` | Path to PEM private key file | Yes (when enabled) |

### Security Considerations

- **Certificate Validation**: Clients validate server certificates by default. Use `--insecure` flag only for development.
- **Key Permissions**: Ensure private key files have restricted permissions (`chmod 600 key.pem`).
- **Certificate Rotation**: Update certificates before expiration; CameoDB requires restart to load new certificates.
- **Mutual TLS (mTLS)**: Not currently supported. All client connections are accepted if TLS handshake succeeds.

### Troubleshooting TLS

**Certificate errors**: Verify certificate and key files are valid PEM format:
```bash
openssl x509 -in cert.pem -text -noout  # Validate certificate
openssl rsa -in key.pem -check -noout   # Validate private key
```

**Connection refused**: Ensure the server is listening on HTTPS (check startup logs for "HTTPS Server starting on https://").

**Client certificate verification failed**: Use `--insecure` flag for self-signed certificates, or add the CA certificate to your system's trust store.

This approach follows the **Filesystem Hierarchy Standard (FHS)** and ensures proper isolation and security for production deployments.

