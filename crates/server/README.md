# CameoDB Node

The `server` crate is the CameoDB node: the `cameodb` program. It serves the HTTP and MCP surfaces, runs
the shards of this node on the [`storage`](../storage/README.md) crate, and joins other nodes into a
cluster with libp2p and Kameo remote actors.

This document is about how the node works inside. For using it, see
[API_REFERENCE.md](../../docs/API_REFERENCE.md), [CONFIGURATION.md](../../docs/CONFIGURATION.md) and
[DEPLOYMENT.md](../../docs/DEPLOYMENT.md); for how one request crosses a cluster, with diagrams,
[docs/README.md](../../docs/README.md#how-a-request-crosses-the-cluster).

---

## 1. The HTTP surface

`src/http_server/` holds the routes and `src/mcp/` the MCP backend; the protocol itself is the
[`cameodb_mcp`](../mcp/README.md) crate. Every route is in
[API_REFERENCE.md](../../docs/API_REFERENCE.md). By family:

| Path | What it is | Mounted |
|---|---|---|
| `/api/{index}/…` | Documents, bulk, search, delete by query, schema | always |
| `/_indexes`, `/_cluster/…` | Listings and health | always |
| `/_keys`, `/_tenants`, `/_groups` | Keys, tenants and groups of indexes | always |
| `/_admin/…` | Memory, workers, audit, key reload, and commit, merge and writer eviction of an index | when `admin_enabled` is on; `external` requires it off |
| `/_mcp/…` | The texts an agent reads, and the answer shapes | with MCP |
| `/mcp` | The MCP server | unless `[mcp] enabled = false`; the older SSE transport unless `legacy_sse_enabled = false` |
| `/studio/`, `/_studio/files` | Studio, and the files it is made of | with `[studio]` |
| `/console/` | The Console, where the node is managed | with `[console]` |
| `/.well-known/oauth-…`, `/oauth/…` | Sign-in of MCP clients | when `[security.oauth]` is on |

A handler turns a request into a `ClientOp`, the one type every operation takes from here on, on this node
or on another, and hands it to the `RouterActor`. `/api/{index}/search/stream` always answers NDJSON; a
request it refuses gets a JSON error with its own status before the stream starts.

Every request passes these layers, outermost first: trace, catch-panic (a panicking handler becomes a masked `500` rather than a dropped connection), the browser guard (with authentication off, another site's `Host` or `Origin` refused), CORS, authentication, request timeout, arrival stamp (`REQUEST_STARTED_AT`, taken just inside the timeout so the deadline checks downstream measure the same budget the client is waiting on), admission guard, body limit, decompression, compression. The admission guard is two refusals in one layer: a count of the requests in progress — one total, and within it three quarters at most for searches and for writes, so neither can shut out the other — and a backlog gate that refuses when the pool's predicted wait plus the work's estimated cost exceeds the budget the request has left — both `503`, both carrying `Retry-After`. `/_cluster/health` is exempt from the count, and `/_admin/*`, `/_keys`, `/_tenants`, `/_groups`, Studio and the Console from the backlog gate, so neither the probe that evicts a node, nor the pages that explain why it is refusing, nor the calls that can stop the caller responsible are starved by the load. CORS is deny-all by default and permissive only when `cors_allowed_origins` contains `"*"`, which the `internal` and `external` profiles reject; the OAuth endpoints a browser client reads answer any origin when OAuth is on.

---

## 2. The parts

### 2.1 RouterActor

`src/node/router.rs`. The entrance of every operation. It decides where a `ClientOp` runs:

- **Schema and listing operations, and bulk writes and deletes**, run on the node that received them. A
  bulk is split there by document, and each share goes to its owner.
- **A write or delete of one document** goes to the shard its routing key names. `resolve_local` answers
  first, from the published ring, without a message to anyone. For a key of another node, the coordinator
  answers with a `RoutingDecision`: `Remote`, `Unavailable`, or `Broadcast`, which a write refuses. The
  table is in [docs/README.md](../../docs/README.md#a-write-that-belongs-to-another-node).
- **A search, a cluster listing and a delete by query** go to every node, and their answers are merged.

It is built and called as a value. It has no mailbox.

### 2.2 NodeOrchestrator

`src/node/orchestrator.rs`. Owns the node's shards: finds them on disk at start, creates them on a new
node, registers them with the coordinator, and applies operations to them. An operation takes one of three
lanes:

- **The worker pool.** Documents, bulks, searches, deletes by query and listings (`worker_eligible`) run on
  a pool of worker threads, over a snapshot of the shard map that is read without a lock.
- **The peer lane.** The same operations sent by another node arrive as `Message<ClientOp>` and run in a
  task of their own, bounded by a semaphore the size of the pool. A full lane falls back to the actor.
- **The actor.** Schema and config changes, index deletes, and what a worker hands back
  (`Message<OnActor>`) run one at a time in the actor's mailbox. One that has to wait on a peer is answered
  from a task through a `DelegatedReply`, so the mailbox never waits on another node.

What keeps an overloaded node answering:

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

### 2.3 MicroshardActor

`src/node/shard.rs`. One shard: a `HybridStore` with its writer thread. Despite the name it is not an
actor. The orchestrator holds its shards in a map and calls them, and a peer reaches a shard only through
the orchestrator's `ClientOp`.

No storage I/O runs on the async runtime. Writes and commits of a shard run on its own thread,
`writer-shard-<id>`, and searches on a shared pool, `cameodb-read`, sized by `search_threads`. The whole
list of threads is at the head of [`src/node/mod.rs`](src/node/mod.rs).

### 2.4 ClusterCoordinator

`src/cluster_coordinator/`. What this node knows of the cluster: which node holds each shard, the ring
made of those shards, which nodes are connected, and the cluster's state. It publishes the ring to the
router on every change, and keeps the last known state in `metadata.redb`.

- **Links** (`link.rs`). Each peer has a link with three debts: the shard map, the schema records, and the
  edited MCP texts, answer shapes and Studio files. An event marks a debt; a task settles it by an exchange
  that leaves both nodes the same, and tries again, from 100 ms up to 5 s apart, until the peer answers or
  is lost. Two nodes in sync cost nothing: nothing is compared on a clock.
- **Schema changes** (`schema_change.rs`). See [4.3](#43-schema-changes).
- **The swarm** (`src/swarm/`). Discovery, connections and the liveness ping.

---

## 3. Networking and remote actors

The swarm speaks TCP and QUIC with Noise and Yamux. With a cluster PSK, TCP is wrapped in it and QUIC is
off. Its behaviour has four parts: Kameo's remote messaging, Kademlia for finding peers, Identify, and
Ping, which finds a peer that is connected and no longer answers.

A node's UUID is derived from its libp2p peer id, which a connection proves, so a peer cannot claim to be
another. Shard maps do not go through the DHT: coordinators exchange them directly.

When clustering is on, a node registers two actors under names other nodes can look up:

| Name | Actor |
|---|---|
| `orchestrator-{node_id}` | `NodeOrchestrator`, which takes a `ClientOp` as `cameo.orchestrator.client_op` |
| `coordinator-{node_id}` | `ClusterCoordinator`, for shard maps, schema records and edits |

`RemotePeerPool` keeps the reference of each peer's actors, so the DHT is asked once per peer and not once
per call.

**A call to a peer** (`handle_remote`) carries the time its request has already spent, so the peer counts
the same budget. It makes up to `remote_retry_attempts` attempts, one in all when that is 1, and tries
again only when the peer was **not reached**. These are final:

- an error the peer answered: it is returned as it is, with the peer's status;
- a timeout, and for a write a connection that closed before the answer: the peer may have done the work,
  so the caller is told it is not confirmed (`503`).

---

## 4. Routing and distribution

### 4.1 The key of a document

The ring maps a key to a shard, and the shard map says which node holds that shard. The key of a write is
the first of these there is:

1. the document's routing field, `id` unless the schema names another;
2. the `routing_key` of the request;
3. the document's id;
4. the first 64 bytes of the document, in hex, so the same document sent twice lands on the same shard.

The HTTP handler has no schema at hand, so it picks a node by the second or third; the orchestrator there
applies the schema's routing field, and forwards the write if that names a shard of another node.

A delete carries no document. Where the index routes by a field other than the id, it has to carry the
`routing_key` the write used, and is refused without one.

### 4.2 Asking every node

1. The coordinator names the peers, those lost or not yet found included, each with the number of shards
   the shard map gives it.
2. Up to `broadcast_fanout_limit` of them are asked at once, beside this node's own shards, each within
   `broadcast_timeout_secs`; a delete by query may take the request's whole budget. A peer that was not
   asked, or did not answer, counts as failed.
3. For a search, every node is asked for the first `offset + limit` hits. They are put in one order, that
   of the requested sort or else of the score, equal ones in the order of the nodes, and `offset` and
   `limit` are applied once.
4. `total_hits`, `stats.shards` and `errors` are added up. A node that did not answer is named in
   `stats.nodes.failed`, and all its shards count as failed.

Broadcasts and the nodes that failed them are counted under `broadcasts` on `/_admin/workers`.

### 4.3 Schema changes

`GET /_config` and `GET /_indexes` answer from the node that received them. `GET /_config` for an index
this node holds no schema for asks the other nodes and answers with theirs, marked `held_here: false`.
`GET /_cluster/_indexes` asks every node and adds up.

**Schema changes** (`PUT /_config`, `PATCH /_schema`) are decided once for the cluster: the receiving node's HTTP task asks every node `PrepareSchema` (what it holds, its documents, the built columns the change touches), decides one version, owner and verdict, then sends every node `ApplySchema`. Each node reserves the index for the change between the two steps, so concurrent changes are applied one after the other. Fields a write adds are agreed the same way, in the background (`SchemaReconciler`): each is learned, its type widened to hold every value, and the merged schema applied on every node. `PATCH /_schema` takes the same round: its flag edits are made to the schema the cluster holds — the preferred one, with fields only some nodes learned from writes — and phase one confirms that is still what the cluster holds, making the edit again on top of a change that landed first. A dropped index leaves a record one version above it, and that record overtakes any schema at or below it (`storage::count_drops`): a node that was down for the drop and still holds the index is told to finish it (`FinishDrop`) by any lookup, schema change or reconcile that meets it, and two nodes compare their records when they connect, and again after anything that may have left them different: a change one of them did not confirm, or the loss of a third. The comparison is tried until the other node answers; nothing is compared on a clock. See `cluster_coordinator/schema_change.rs` and the API reference.

---

## 5. Errors and shutdown

A failure in the node is an `OrchestratorError`, which says whether the caller, the node or a peer is at
fault, and so which HTTP status it becomes. A peer's failure comes back as one too, as the error half of its
answer.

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
- Stop the writer threads, each finishing the write it has begun
- Commit any pending Tantivy writes
- Flush every redb file with an `Immediate` transaction
- Drop the readers, writers and files, so their locks are free for the next process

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

## 6. Cluster metadata

### 6.1 What is kept

`metadata.redb`, in the node's first data directory, holds what the coordinator knew last: the generation
and the number of nodes expected (`cluster_config`), each shard's owner and tokens (`shard_assignments`),
and each node's address and shard count (`node_registry`). Values are JSON. The ring is worked out from
the owners and tokens.

It is written by one task that always takes the latest state, when a shard changed its owner or tokens, or
a node came or went. A change in document counts alone is not written.

A file that fails redb's check at start is set aside and rebuilt on a single node; a member of a cluster
refuses to start, as it does without the file when its shards hold an index. See
[When `metadata.redb` is damaged or missing](../../docs/DEPLOYMENT.md#when-metadataredb-is-damaged-or-missing).

### 6.2 Starting again

1. The nodes of the last run are read as disconnected, and the ring is built from the saved assignments.
   So a key of a node that is not back yet is known to be its, and is answered `503` rather than written
   elsewhere.
2. The cluster state is set by the rule in [6.3](#63-cluster-state).
3. When a peer connects, the two coordinators exchange shard maps: this node asks the peer for its map,
   merges it, and sends its own back.

**What a peer's map decides.** A node is believed about its own shards, except one that this node holds,
which stays here. What it says of a third node only fills in one this node knows nothing of. The merge is
logged against the saved assignments: shards that are new, changed or missing.

**A node nobody knows.** The shards of a node that is in neither the map nor the snapshot are refused while
the cluster holds any index: they would take key ranges whose documents do not move. The node is told why
(`JoinRefused`) and, holding no documents, shuts down. With no index, it is taken in like any other.

Only a member that holds an index can refuse on it, and an index made by a write is on the members its
documents went to. So the one that refuses tells the others whom (`NodesRefused`). One that holds no index
drops the shards it took of that node, and says so to the node as well. One that holds an index goes by its
own map.

### 6.3 Cluster state

The nodes expected are those in `cluster_nodes` or those known, whichever is more.

| State | When |
|---|---|
| Active | none of them is missing |
| Degraded | one is missing |
| Failed | more than one is missing |

There is no quorum: a node goes on serving the shards it holds in every state. The state is worked out again
whenever a node connects or is lost, and when a merge changed the shard map.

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
4. Single writes, batches and WAL replay parse alike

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
- `FAST` - Enables sorting and metrics (lowest, highest, most frequent values)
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

## 8. TLS/HTTPS Configuration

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
└── key.pem                  # Private key file (640 root:cameodb)
```

**Security best practices for production:**
```bash
# Create certificate directory
sudo mkdir -p /etc/cameodb/certs
sudo chmod 755 /etc/cameodb/certs

# Copy certificates with proper permissions
sudo cp cert.pem /etc/cameodb/certs/
sudo cp key.pem /etc/cameodb/certs/

# The certificate is public. The key is read by the service, which runs as `cameodb`,
# and by nobody else; the service cannot change it.
sudo chown root:root /etc/cameodb/certs/cert.pem
sudo chmod 644 /etc/cameodb/certs/cert.pem
sudo chown root:cameodb /etc/cameodb/certs/key.pem
sudo chmod 640 /etc/cameodb/certs/key.pem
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
- **Key Permissions**: The key is readable by the user the node runs as and by nobody else: `640 root:cameodb` for the packaged service, `600` for a node you run yourself.
- **Certificate Rotation**: After a renewal, run `sudo systemctl reload cameodb`, which sends SIGHUP. New connections get the new certificate; one that cannot be loaded is reported in the log and the one in use stays. A changed path in the config, and any change on Windows, needs a restart.
- **Mutual TLS (mTLS)**: Not currently supported. All client connections are accepted if TLS handshake succeeds.

### Troubleshooting TLS

**Certificate errors**: Verify certificate and key files are valid PEM format:
```bash
openssl x509 -in cert.pem -text -noout  # Validate certificate
openssl rsa -in key.pem -check -noout   # Validate private key
```

**Connection refused**: Ensure the server is listening on HTTPS (check startup logs for "HTTPS Server starting on https://").

**Client certificate verification failed**: Use `--insecure` flag for self-signed certificates, or add the CA certificate to your system's trust store.
