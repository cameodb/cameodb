# CameoDB Configuration Guide

This guide covers comprehensive configuration management for CameoDB, including network settings, storage paths, and Tantivy search engine tuning.

## Table of Contents

- [Quick Start](#quick-start)
- [Configuration Sources](#configuration-sources)
- [Configuration Reference](#configuration-reference)
- [Security and Posture](#security-and-posture)
- [Environment Variables](#environment-variables)
- [Multi-Disk Setup](#multi-disk-setup)
- [Performance Tuning](#performance-tuning)
  - [Write throughput: what actually moves it](#write-throughput-what-actually-moves-it)
- [Production Deployment](#production-deployment)
- [Troubleshooting](#troubleshooting)

## Quick Start

### 1. Generate Default Configuration

```bash
# Every setting, at its default, for a node only this machine reaches
cameodb generate-config > cameodb.toml

# For a node other hosts reach: a trusted network, or an untrusted one
cameodb generate-config --profile internal > cameodb.toml
cameodb generate-config --profile external > cameodb.toml

# The same through the configuration manager
./scripts/setup/config-manager.sh generate cameodb.toml internal
```

The file states its [security profile](#security-profiles-node-profile) and what that profile
requires: an API key and rate limits for `internal`; TLS, an audit trail and no `/_admin/*` as
well for `external`. The files it names, such as the key's digest, are listed at its top with the
command that makes them.

### 2. Basic Configuration

Edit `cameodb.toml`:

```toml
[node]
label = "cameo-node-01"
# Omitted only for a loopback bind, which infers "local". Anything reachable from
# another host must state its posture — see Security profiles.
profile = "local"

[network.http]
bind_address = "127.0.0.1"
port = 9480

[storage]
data_paths = ["./data/cameodb"]

[limits]
total_memory_limit_mb = 2048

[search]
indexer_memory_min_mb = 64
indexer_memory_max_mb = 512
default_search_limit = 10
```

### 3. Start CameoDB

```bash
cargo run --release --bin cameodb
```

## Configuration Sources

CameoDB loads configuration from multiple sources with the following precedence (highest to lowest):

1. **Command-line flags** (e.g. `--http-port 9999`)
2. **Environment Variables**
3. **Configuration Files**
4. **Default Values** (lowest priority)

### Configuration File Locations

CameoDB searches for configuration files in this order:

1. `cameodb.toml`, `cameodb.yaml`, `cameodb.yml` (current directory)
2. `config/cameodb.toml`, `config/cameodb.yaml`
3. `/etc/cameodb/cameodb.toml`, `/etc/cameodb/config.toml`

Both TOML and YAML formats are supported. An explicit `--config <path>` (or
`CAMEODB_CONFIG`) bypasses the search entirely.

## Configuration Reference

### Network Configuration

```toml
[network.http]
# Port for HTTP (default: 9480)
port = 9480

# Bind address for HTTP (default: "127.0.0.1" — loopback only).
# A non-loopback address is reachable from other hosts, so it requires an explicit
# `profile` under [node]; see Security profiles.
bind_address = "127.0.0.1"

# Request timeout in seconds. Unset, it is derived from limits.max_record_size_mb; see
# Size and memory limits below. Write it only to override that derivation.
# request_timeout_secs = 60

# CORS allowed origins (default: [] — no cross-origin browser access).
# `["*"]` is permitted only on a `local` profile, and warned about there.
# CORS governs browsers only: no API or MCP client is affected by an empty list.
cors_allowed_origins = []

# Host names this node answers to while authentication is off, beside addresses, localhost and
# private names (default: []). See Web pages and a node without keys.
# allowed_hosts = ["db.example.com"]
```

### Web pages and a node without keys

A node with `[security]` off answers whoever reaches it, and on loopback that includes every page
open in a browser on the machine. Two checks keep such pages out. They apply only while
authentication is off: with it on, a page holds no key and is refused for that.

- **The name in `Host`.** A page can point a name of its own at `127.0.0.1` (DNS rebinding) and
  read the node as if it were its own site. The node therefore answers only to names no page can
  have, and refuses the rest with `421`:
  - an IP address, `localhost`, and any name of one label, such as a container's (`cameodb-node1`);
  - a name ending in `.localhost`, `.local` (so a Kubernetes service's full name,
    `….svc.cluster.local`), `.internal` or `.home.arpa`;
  - `bind_address`, when it is a name;
  - the names in `allowed_hosts`: host names alone, no scheme or port. `["*"]` is any name, and
    `check-config` warns about it.
- **The page in `Origin`.** A browser lets any page send a `POST` it cannot read the answer to. A
  request that changes something and carries an `Origin` is refused with `403`, unless the origin is
  the node's own or is in `cors_allowed_origins`. Programs send no `Origin` and are not affected.

A node without keys that clients reach by a public-style DNS name (`db.example.com`,
`cameodb.prod.svc`), directly or through a proxy that passes the client's `Host` on, needs that name
in `allowed_hosts`. `check-config` reports what applies as the `hosts` rule.

### Size and memory limits

```toml
[limits]
# Largest single record in MB (default: 64). The source of truth for message size.
max_record_size_mb = 64

# HTTP body ceiling in MB. 0 (default) derives it from max_record_size_mb.
max_body_size_mb = 0

# The node's memory budget in MB (default: 2048).
total_memory_limit_mb = 2048

# Largest number of index openings held at once, counted once per index per shard: at 4 shards
# a cap of 32 holds 8 index names. 0 (default) derives it from the memory budget.
max_open_indexes = 0

# Largest MCP search response in bytes. Unset, it follows the HTTP body ceiling.
# max_response_bytes = 16777216
```

`max_record_size_mb` is the only one of these an operator usually sets, because the rest derive
from it:

| Derived limit | Formula | At the default 64 MB |
|---|---|---|
| HTTP max body size | `max_record_size_mb + 64` MB | 128 MB |
| Inter-node message max | `max_record_size_mb × 1.25` | 80 MB |
| HTTP request timeout | `max(60, max_record_size_mb / 10)` s | 60 s |
| Largest MCP search response | the HTTP body size | 128 MB |
| Open indexes | `total_memory_limit_mb / indexer_memory_min_mb`, clamped to 8–256 | 32 |

Each derived value can be pinned on its own — `limits.max_body_size_mb`,
`limits.max_response_bytes`, `limits.max_open_indexes`, `network.http.request_timeout_secs` —
and a written value always wins, whatever it says. Because most of them are *not* written in the file, `cameodb
check-config` prints what the node resolved, and says of the timeout which of the two it is:

```
Limits: record 420MB, HTTP body 512MB, remote msg 525MB, MCP response 16MB, timeout 90s (derived), memory budget 96000MB
```

`max_record_size_mb / 10` is also the floor a written timeout is measured against: it is how
long a maximum-size record needs to arrive, so a shorter timeout means the record size
configured here can never be received. The node warns and honours the value — a search-only
node that accepts no large writes is entitled to a short timeout — but on a node that does take
them, the two settings need to agree.

The timeout can be tried without editing the file: `--request-timeout-secs` /
`CAMEODB_REQUEST_TIMEOUT_SECS`. So can the record size, the body limit, the memory budget and the open
indexes; see [Environment Variables](#environment-variables).

Inter-node forwarding has its own deadline, `network.cluster.messaging.request_timeout_secs`.
Unset, it follows the HTTP timeout, so that a forwarded request is not abandoned while the
client that triggered it is still waiting; set it shorter only deliberately. The other
direction holds too: a forwarded operation carries how much of its request's time the first node
has spent, and the node that owns it judges it against what is left of its own
`request_timeout_secs` — one that arrives with nothing left is refused with `503` rather than run
for a client that has already been answered.

**`limits.max_open_indexes` bounds what the node holds open, not what it stores.** Every open
index costs an indexing arena and `indexer_num_threads + merge_num_threads` OS threads — three
at the defaults — and none of that is proportional to how much data the index holds. On a node
where callers create their own indexes, that makes resident memory a function of how many index
*names* have been touched. Past the cap the least recently used index is committed and closed;
its data is untouched and the next request for it reopens it, paying one reopen. Listing the
indexes (`GET /_indexes`, `list_indexes`) is not a use: it counts a closed index from its stored
documents without opening it, so a listing never evicts the indexes being worked on.

The cap counts an index once per shard it is open on, and an index is open on every shard that
holds part of it — so 32 at 4 shards is 8 index names. That is the right unit for what it
bounds: each (shard, index) opening with a writer has its own arena and threads. An index opened
only for searching holds neither, so a search makes room only among indexes open for reading: it
never closes, and so never commits, an index that holds a writer. When every colder index holds
one, the search's index is admitted one past the cap, and the next search's takes its place.
Startup and `check-config` print what a given cap implies in both currencies:

```text
  limits           PASS  32 index openings at once (one per index per shard) = 2048 MB of arenas and 96 writer threads worst case
```

There is no setting for "unbounded" — `0` derives rather than disables. A deployment that
genuinely wants every index resident sets a number past its index count.

**The document store's cache is a share of `total_memory_limit_mb`, and follows each index's
size.** All of the node's document caches together may hold a quarter of what the node uses before
memory pressure — `total_memory_limit_mb × search.memory_pressure_threshold_percent ÷ 4`, 409 MB at
the defaults — divided equally among its shards. In each shard an open index's cache grows with the
square root of its file, so four times the data gets twice the cache: at the defaults
13 MB, an equal share, for a file of up to 13 MB, 26 MB for one of 51 MB, and from 205 MB up half the
shard's part, 51 MB, which is the most one file is given there; with more memory, 256 MB. A quarter of
an equal share is kept for every index the shard can still open, so each finds at least that and the
caches never add up to more than the share. The cache follows an index as it is loaded: once it could
be twice as large, its file is closed and reopened after a commit, in a few milliseconds. There is no
setting of its own: raise `total_memory_limit_mb`, or lower `max_open_indexes` where fewer indexes are
in use, to give each more.

**An index of terabytes needs the memory for its record of free pages.** With `quick_repair` each
commit writes that record whole, 128 KB for each GB of a shard's file, and a cache smaller than twice
the record has every commit read it back from disk and write it again, up to three times. So a file is given up to
four times its record, past the 256 MB, and past half of its shard's part where that is less than
twice the record. The limit that gives the four times is about 5 GB for each TB of the index, whatever
the number of shards; half of it is enough for nearly all of the gain. A 10 TB index over 16 shards has
80 MB of record in each, and is given 320 MB for each from a `total_memory_limit_mb` of about 52,000. A
node with too little says so when it opens the index, in its log at `warn`.

**`max_body_size_mb × network.http.max_concurrent_requests` has to fit inside
`total_memory_limit_mb`.** In-flight request bodies are held in memory, so a large body ceiling
and a high concurrency limit multiply into a way to run the node out of memory from outside.
Startup and `check-config` weigh the product and warn:

```
[WARN] limits   max_concurrent_requests (128) × body limit (484 MB) allows 61952 MB of in-flight
                request data, over this node's limits.total_memory_limit_mb (2048 MB)
```

**`max_concurrent_requests` also has to fit inside the request timeout, and that is a separate
check.** The memory arithmetic above bounds how much body the node holds; this one bounds how
much *work* it admits. A permit is a request, not the time the request implies, so admitting
3,000 of them on a node that serves 500 searches a second is six seconds of backlog against
whatever budget the timeout allows. Past that point it is the timeout, not admission, that
decides what gets shed — and a request shed by the timeout has already consumed a full budget's
worth of the node's capacity on a client that has gone. `check-config` reports the rate the
configuration requires:

```
[PASS] overload    128 concurrent / 30s timeout = safe above 5 requests/s
[WARN] overload    max_concurrent_requests (3000) against a 1s request timeout admits more
                   work than the budget covers unless this node serves over 3000 requests/s…
```

The division is arithmetic with no assumption in it: the tool cannot know a node's service
rate, so it hands you the threshold and names both knobs that move it. Measure the node's own
rate from `jobs_completed` on [`/_admin/workers`](API_REFERENCE.md#worker-pool) and compare.

A default node sits three orders of magnitude clear of this, which is why the rule is normally
quiet. The way in is to raise `max_concurrent_requests` because the node is answering `503` —
which is the opposite of the fix. A `503` is the node refusing work it cannot finish in time,
at a cost of one comparison; widening admission does not create capacity, it converts cheap
refusals into expensive timeouts. If a node is shedding, either give it more capacity or
lengthen the budget its callers allow.

**One kind of request cannot take the whole count.** Searches — both search routes and `/mcp` —
may hold three quarters of `max_concurrent_requests` at once, and so may writes — the document,
bulk and delete-by-query routes; every other route is bounded by the count alone. At the
default 128 that is 96 of each, so a flood of searches leaves 32 permits a search cannot take,
and a write still gets in. Under one shared count a search flood held every permit and the node
refused its writes while its writer threads were idle: with 16 permits, 64 search connections
and 4 writers, 40,222 writes were refused in 15 s, and none with the shares. The price is that a
node serving one kind only admits three quarters of the count: a pure bulk load pinned at the
limit — reachable with a small count, not at the default — moved 15% fewer documents until the
count was raised by a third. The `503` names the bound: `Too many concurrent search requests`,
`Too many concurrent write requests`, or `Too many concurrent requests`.

`[limits]` is what this node can hold; [`[security.limits]`](#rate-limiting-tool-calls-search-and-writes-securitylimits)
is what one caller may ask of it. Unknown keys inside `[limits]` are refused at startup rather
than ignored, so a typo cannot leave a limit silently at its default.

#### The spellings these replaced

These four were scattered across three tables and the file root before 0.3.3. Until 0.4.0 the old
names were still read, with a warning. They no longer are: a node whose file sets one does not
start, and `cameodb check-config` fails, naming each one and where it went. Move the values:

| Old | New |
|---|---|
| `max_record_size_mb` (file root) | `limits.max_record_size_mb` |
| `network.http.max_body_size_mb` | `limits.max_body_size_mb` |
| `search.total_memory_limit_mb` | `limits.total_memory_limit_mb` |
| `security.limits.max_response_bytes` | `limits.max_response_bytes` |

```
old.toml: search.total_memory_limit_mb is now total_memory_limit_mb = 96000 under [limits].
The old names are no longer read; move them and start again.
```

#### The settings that are gone

Eight more were accepted until 0.4.0 and never did anything. A file that sets one still starts the node, which runs as
it did with it: the setting is ignored, and named with its reason when the node starts and by `cameodb check-config`,
which does not fail for it. The configuration that 0.3's packages installed sets the first five. Delete their lines
when you next edit the file.

| Setting | What to know instead |
|---|---|
| `node.zone`, `CAMEODB_NODE_ZONE`, `--node-zone` | No node places documents by zone |
| `storage.disk_usage_threshold_percent` | The node does not watch the disk's free space: have your monitoring do it |
| `storage.wal_segment_size_mb` | There are no WAL segments |
| `search.enable_streaming_search` | A cluster's answers are merged in one way |
| `search.enable_early_termination` | A search waits for every node it asked, up to its deadline |
| `network.cluster.bootstrap_peers` | The nodes to dial are `seed_nodes` |
| `network.cluster.messaging.max_concurrent_requests` | `[search] max_concurrent_remote_searches` and `broadcast_fanout_limit` bound the requests to other nodes |
| `network.cluster.messaging.connection_pool_size` | libp2p keeps the connections to the other nodes |

This prints a file without them, for you to look at before it replaces the old one, if you want them gone. It leaves a
`max_concurrent_requests` alone, since `[network.http]` has one that is a setting:

```bash
sed -E '/^[[:space:]]*(zone|disk_usage_threshold_percent|wal_segment_size_mb|enable_streaming_search|enable_early_termination|connection_pool_size)[[:space:]]*=/d' \
  /etc/cameodb/cameodb.toml
```

### Node Configuration

```toml
[node]
# What people call this node (optional). Studio and the Console show it, with the short name the
# node was given beside it: "cameo-node-01 (OUG)"
label = "cameo-node-01"
```

### Logging (`[logging]`)

Where the log goes besides standard output, and what is in it. Under systemd, standard output
is the journal and nothing here is needed. A Windows service has no standard output, so there
the log file is the only log; the MSI's config sets it, and so does Homebrew's on macOS.

```toml
[logging]
# A daily file, cameodb.YYYY-MM-DD.log, in this directory (default: none). Created if
# missing; the node refuses to start if it cannot write here, rather than run with no log.
directory = "/var/log/cameodb"
# Days of files kept (default: 14). Older ones are deleted as a new day starts.
max_files = 14
# What is logged, as a RUST_LOG filter (default: none, which logs errors only). Applies to
# standard output and the file alike. RUST_LOG, when set, takes precedence.
level = "warn,cameodb=info,cameodb::http_server=warn"
```

`info` everywhere logs a line per bulk write request, which on a busy node comes to millions a
day. The filter above keeps warnings from everywhere and the node's own start and stop
messages, without them. The file has no colour codes, and is written as each line is logged,
so a process that ends abruptly loses nothing it had already logged.

The level and the file take effect after the config is read: anything logged while reading
it — which file was chosen, an unknown setting — goes to standard output only, at `RUST_LOG`'s
level. A config the node refuses is refused into the file too.

| Flag | Environment variable |
|---|---|
| `--log-dir <PATH>` | `CAMEODB_LOG_DIR` |
| `--log-level <FILTER>` | `CAMEODB_LOG_LEVEL` |

### Search Configuration

```toml
[search]
# Minimum memory for each indexer thread in MB (default: 64). Per index writer, on each shard:
# not divided between shards. Four times this, per index per shard, is the most uncommitted
# writes an index holds before it commits regardless of commit_interval_ms.
indexer_memory_min_mb = 64

# Maximum memory for each indexer thread in MB (default: 512)
indexer_memory_max_mb = 512

# The share of limits.total_memory_limit_mb the document store's cache is sized from (percent,
# default: 80): the cache gets a quarter of it. It is not an alarm; nothing is refused at it.
memory_pressure_threshold_percent = 80

# Maximum searches running concurrently on this node
# (default: the cores available to the process, at least 2; max(2, CPU/2) if set to 0)
# Searches beyond this limit queue instead of spawning more threads. Left unset here: a value
# under the core count holds searches to that many threads while the other cores sit idle.
# search_threads = 8

# Default search result limit (default: 10); 0 is refused at startup
# Note: Explicit limit 0 in queries means count-only mode (returns total_hits without documents)
default_search_limit = 10

# Most elements kept of each array in a hit when a search names no `array` (default: 1000).
# A hit that lost elements carries `_truncated_arrays` with the length each array had.
# Bounded by [security.limits] max_array_limit.
default_array_limit = 1000

# Whether a cut array leads with the elements the query matched (default: true): those first,
# then the rest of the cap in stored order, their stored positions in `_matched_elements`. An
# array that is not cut keeps its order. A request turns it off with `matches false`.
match_elements_first = true

# Most documents a delete by query removes without `confirm` (default: 100000). A match past it
# is refused with the count and nothing is deleted; the same request with "confirm": true
# deletes them. A request's own `max_docs` takes its place for that request. When a shard or a
# node cannot count its matches, the request is refused the same way.
delete_max_docs = 100000

# Longest a write waits to become searchable while writes to its index keep arriving, in
# milliseconds (default: 2000). A commit is what makes writes visible to search and it is the
# expensive half of a write, so this is also what a bulk load's commit cost is amortized over.
# 0 commits by operation count alone (`default_batch_size`), the policy before 0.3.5. Each shard
# runs up to half again as long, staggered by its place on the node, so shards do not all commit
# at once.
commit_interval_ms = 2000

# Seconds after an index's last write before it is committed anyway (default: 3): the idle
# commit, for the writes that end a burst. Keep it at or above commit_interval_ms.
supervisor_timeout_secs = 3

# Documents in a batch of `POST /api/{index}/document/stream` (default: 400): what a write rate is
# charged by, and the least a write takes before the body ends. While one write is under way the
# next gathers up to ten batches, or 4 MB, and starts when it ends.
stream_batch_size = 400

# The deleted share past which a segment is rewritten on its own, giving back the disk its deleted
# documents hold (default: 0, off). Between 0 and 1; 0.3 rewrites a segment once more than 30% of
# its documents are deleted.
reclaim_deleted_ratio = 0

# Most candidates a `grep` verifies on one shard (default: 50000; 0: all). Past it the search
# answers from those it verified and says `partial`.
grep_max_candidates = 50000

# Most clauses a query may hold (default: 1024; 0: no limit). A query past it is refused with `400`.
# A set of any length, `field: IN [a b c]`, is one clause.
max_query_clauses = 1024

# Most local shards one search reads at a time, and most other nodes it asks at a time
# (defaults: 32 and 8).
max_concurrent_shard_searches = 32
max_concurrent_remote_searches = 8
```

**`max_query_clauses` — how long a query may be.** Each word a query looks for takes some 2 KB of
memory in each field and shard while it runs, whether or not the index holds it. A query may be as
long as a request, so without a limit a megabyte of words took 2.7 GB on a node of 4 shards, and a
key that may only read could use up the node's memory with a few of them. At the default the longest
phrase and the largest regexes a query may hold take about 1 GB on such a node.

- **A word, a phrase, a range, a comparison and a regex are a clause each.** A group is none, and
  neither is an operator. A word with no field in front of it is one clause, although it is looked for
  in every default field ([`max_default_fields`](#max_default_fields--how-many-fields-an-unqualified-term-searches)).
- **A long phrase is one for every 128 words,** in all the fields it is looked for in: 300 words in one
  field are 3 clauses, and with no field in front and three default fields 8. The same holds for any
  value its field splits into that many words, and on a `trigram` field for every 128 characters.
- **A large regex is one for every 256 KB of the automaton it is run as.** Nearly every pattern written by
  hand is under that, `[^\w]+` and `.*error.{8}` included, and the largest allowed, of 4 MB, is 16
  clauses.
- **A prefix, a text range and a regex grow with the index:** each also holds a bit for every document of the
  segment it reads. On a node of 4 shards 1,024 of them take another 1 GB at ten million documents.
- **A set is one clause, however long:** `sku: IN [a b c]` is how to ask for many values of a field. At
  a path of a json field (`cells.unit: IN [a b]`) and on a `trigram` field a set is built as a clause
  for each of its values, so there each value is one.
- **It holds for every query:** a search, a count, a delete by query and an MCP tool call. A refusal
  names the setting; `validate_query` reports it as a syntax error.
- **Each node applies its own**, on the shards it holds, so set it the same on every node of a cluster.
  A node that refuses a query others take counts as failed in their answer: the hits are those of the
  other shards, and `errors` has the refusal.

**`reclaim_deleted_ratio` — deleted documents given back without asking.** A delete only marks
a document dead in its segment; the disk comes back when the segment is merged. Off, an index
merges as it always has: segments of similar size once there are enough of them, never because of
deletes alone, and never a segment past ten million live documents — so after a large delete the
disk can stay taken until [`POST /_admin/index/{index}/merge`](API_REFERENCE.md) asks for it. Set
between 0 and 1, every segment whose deleted documents pass that share of it is also rewritten,
alone, on the index's merge threads (`merge_num_threads`), after the commit that made the deletes
count. Writes and searches carry on meanwhile.

- **The cost is one segment at a time:** a rewrite reads and writes that segment's live documents,
  never the rest of its level, and needs free disk for them while it runs. The whole old segment
  goes when it ends.
- **Lower is sooner and busier.** At 0.1 a steady trickle of deletes rewrites the largest segments
  often, each time for a tenth of their size; at 0.5 a segment holds up to half dead documents
  before its rewrite. 0.3 is a reasonable start for an index that deletes in bulk, such as a
  retention prune.
- **Each rewrite is logged** at `info` as `Reclaiming deleted documents`, with the index, the
  segment and its deleted and total documents.
- **This is the index files only.** The documents themselves are held in redb, which never returns
  deleted space while the node runs; see `cameodb compact` in [DEPLOYMENT.md](DEPLOYMENT.md).

`--reclaim-deleted-ratio` / `CAMEODB_RECLAIM_DELETED_RATIO` set it without editing the file.

### The MCP endpoint (`[mcp]`)

```toml
[mcp]
enabled = true                     # false unmounts /mcp entirely
session_idle_timeout_secs = 1800   # how long a disconnected client may pause
max_sessions = 1024                # concurrent MCP clients held, idlest evicted at the cap
sse_keepalive_secs = 15            # how often an idle SSE stream is written to
legacy_sse_enabled = true          # the superseded /mcp/sse + /mcp/messages transport
max_in_flight_per_session = 32     # requests one session may hold in flight on /mcp/messages
max_index_description_chars = 512  # longest description an index may be given
max_field_description_chars = 200  # longest description a field may be given
```

The endpoint itself, as opposed to what a caller may spend on it — that is
[`[security.limits]`](#rate-limiting-tool-calls-search-and-writes-securitylimits), which meters a *key*.
The last two bound what an index may say of itself to an agent; the rest is about the transport,
and the protocol is the same either way.

#### `session_idle_timeout_secs` — how long a paused client keeps its session

The setting to reach for when an agent comes back from a pause to:

```
transport error: failed to send request: session terminated (404). need to re-initialize
```

A session id names server-side state, and a request presenting one the node no longer holds is
answered `404` — which the Streamable HTTP spec requires, and which is the only way a client
learns to start over. This is how long that state survives.

- **Idle means nothing arrived *and* no connection is open.** A client holding its listening
  `GET /mcp` stream open is never idle, however long it pauses. So this bounds the
  disconnected case: the gap a client may leave and still find its session.
- **Defaults to 1800** (thirty minutes). A session holds no conversation state — an id, an
  activity clock and the key that owns it — so holding one longer costs almost nothing, while
  losing one costs an agent a re-initialize mid-task. `max_sessions` is what bounds the memory.
- **Re-initializing is cheap and needs no cleanup.** An `initialize` carrying a stale session id
  is allowed through and answers with a new one, so a client recovers in one round trip
  without clearing anything first.
- **A session is removed within a second of it running out.** The sweep is due when the first idle
  session's timeout is, so there is no interval to configure beside it.
- **`0` is refused.** It would expire every session before its next request could arrive.

#### `sse_keepalive_secs` — holding a stream open through the middle

How often an idle SSE stream is written to, on both transports. It has to be below the shortest
idle-read timeout between this node and its clients, and that is a property of someone else's
load balancer — 30 s on nginx by default, 60 s on an AWS ALB. It defaults to **15**.

It also has to be below `session_idle_timeout_secs`, or a stream written to less often than its
session expires cannot keep that session open; the node refuses to start rather than leaving
the contradiction to be discovered as a 404.

#### `max_in_flight_per_session` — the bound on a session's outstanding work

Only the legacy `/mcp/messages` transport needs this number: it answers `202` and runs the
request on a spawned task, so the request's own guards — the concurrency semaphore, the
timeout — end before the work begins. This is the bound on that work, counted per session
because the session is where the requests accumulate.

- **Defaults to 32** — well past what an agent's parallel tool calls reach for. The bound
  exists for the loop that does not stop, not for a client that batches a few calls.
- **Past the bound a request is refused `429`** with a `Retry-After` hint rather than queued.
  One more in-flight request on a saturated session is backlog the node is better off not
  taking on.
- **`0` is refused** — it would refuse every request on an otherwise valid session.

#### `legacy_sse_enabled` — the superseded transport

`/mcp/sse` and `/mcp/messages`, the 2024-11-05 HTTP+SSE transport. Current clients negotiate
Streamable HTTP on `/mcp` and never touch these. `false` **unmounts** them rather than refusing
them, the same way `admin_enabled` withholds the admin API: a route that is absent has nothing
to probe and no guard to misconfigure. On by default, because turning it off strands any client
still configured for it.

Worth knowing if you are considering it as a way to get longer sessions: it does not idle out
at all — a session with a live push channel is kept regardless of how long the client pauses —
but it ties that session to one TCP connection, and the session is forgotten the instant the
connection drops. A laptop sleeping or a proxy recycling the connection ends it with no grace
period, where a Streamable HTTP session survives the reconnect for
`session_idle_timeout_secs`. For a client that pauses and reconnects, that is the worse trade.

#### `max_index_description_chars`, `max_field_description_chars` — how much an index may say

An index and each of its fields can carry a `description`, set with `PUT /api/{index}/_config`. It
is what an agent chooses an index and writes a query by. These two settings bound its length, in
characters, and the defaults, 512 and 200, suit a node of many indexes. Raise them where the data
needs more said: few indexes, coded values to explain, rules on how fields combine.

- **What a longer description costs is the agent's context.** `list_indexes` returns the
  description of every index the caller can see, so a hundred indexes at 4,000 characters is
  400,000 characters in each listing. `describe_index` returns every field's.
- **Checked when a schema is declared.** One past its limit is refused with `400`, naming the
  field, the limit and the setting; nothing is cut. A stored description is never checked again:
  after a limit is lowered, the indexes described before it open and answer as they did, and a
  longer description is refused only when that schema is next sent.
- **They hold for every schema declared on the node**, with `enabled = false` as well: the HTTP
  API returns the same descriptions.
- **The node that receives the request decides.** The others apply what it accepted, so give every
  node of a cluster the same values, or the answer depends on which node was asked.
- `0` is refused at startup. Flags: `--max-index-description-chars` and
  `--max-field-description-chars`.

#### `enabled` — withholding MCP altogether

`false` unmounts `/mcp` and everything under it. For a node whose callers are all using the
HTTP API, this removes the surface rather than guarding it.

### Studio (`[studio]`)

```toml
[studio]
enabled = true   # left out, it follows the profile: served, except under "external"
```

CameoDB Studio is the browser workbench the node serves at `/studio/`, compiled into the binary, for
everyone who searches: search and browse an index, read a record, look through a schema. Its Overview
shows the node's status, all indexes with their documents and storage, and the commands that connect
an agent or a program. It changes no document, schema or key, and asks nothing that takes an admin's.
What manages the node is [the Console](#console-console). `/` leads to Studio.

- **The files are public and hold no data.** They are the same on every node, and an admin may
  [change them](#changing-studios-files). Whatever the page shows, it asks of this API from the
  browser, with the key its user pastes, and is refused what that key is refused: a `reader` sees
  the indexes its scope allows. The key is kept for the browser tab, there and in the Console, and
  forgotten when the tab closes.
- **Without keys, anyone who reaches the port reads the data**, with Studio or without it. Studio
  changes what is convenient there, not what is allowed.
- **Off means absent.** `false` leaves `/studio`, `/_studio` and all under them unmounted, as
  `admin_enabled` does the admin API, and `/` leads to the Console. Left out, a node of profile
  `external` does not serve it, and any other does; `cameodb check-config` says which, as the
  `studio` rule, and warns where it is set on under `external`.
- **A link to the Console** is in the sidebar for a key that may manage the node, on a node that
  serves it. Nobody else sees one.
- **The node is shown by its `[node] label`**, with the short name it was given beside it:
  `workbench (OUG)`.
- **Behind a proxy that gives the node a path of its own** (`https://example.com/db/studio/`) it works
  as it is: every address in it is relative. In front of a node without keys the proxy has to pass
  the client's `Host` on, or the page's origin has to be in `cors_allowed_origins`; otherwise its
  searches are refused as [another site's](#web-pages-and-a-node-without-keys).
- **Its pages load scripts and make requests to this node alone**, by a `Content-Security-Policy`
  that also refuses inline scripts and being framed. The Console's do too.

#### Changing Studio's files

Studio's page, scripts and styles can be replaced, and files added, without a build or a restart, on
every node of a cluster. It needs a key with `node-admin`.

**In the Console**, the WebUI page shows which files are changed and whether they are served,
compares each with the node's own, restores an earlier set and resets. `custom.css` is edited there,
in colour, with each colour it names underlined in itself: what you type is shown in your own window
while the page is open, and in everybody's Studio once it is saved. Tab indents there; Esc, then Tab,
leaves the text. The other files are changed in a folder, **with the client**:

```bash
cameodb studio pull look              # the files, into the folder look
$EDITOR look/custom.css               # change them there
cameodb studio push look              # served by every node from the next request on
cameodb studio status                 # which are changed, whether they are served, the earlier sets
cameodb studio restore --revision 1   # an earlier set, whole
cameodb studio reset                  # the ones the node came with
```

- **`custom.css` is the place for a change of looks.** It is empty and loaded last, so its rules
  win: `:root { --accent: #c26d00; }` changes the accent colour of the dark theme, and
  `:root[data-theme="light"] { … }` is for the light one. A rule that loads something from another
  host is warned about when it is saved, as the browser refuses it.
- **An upgrade that brings other Studio files switches the changed ones off**, since they were made
  for the page as it was. They are kept, the node says so when it starts and in `status`, and it
  serves its new files. Put your changes into those, your `custom.css` too, and send them
  (`cameodb studio pull new --built-in`, then `cameodb studio push new`), or serve the kept ones as
  they are with `cameodb studio accept`. Where only `custom.css` is changed, or files are only added,
  they stay on through upgrades. In a rolling upgrade each node decides this for itself.
- **The Console is never changed by it**: it loads none of these files, not even in place of one the
  two share (`ui.js`, `ui.css`). So a change that broke Studio is mended there, or everything reset.
- **Whoever may change a script here can act with every user's key**: it runs in the browser of
  everyone who opens Studio and pastes one. That is why it takes `node-admin`, and why files changed
  on a node without keys are switched off once it has them, until an admin runs `cameodb studio
  accept`.
- **The files are public to anyone who reaches the port**, as Studio's own are. Put no secret in one.
- **The `Content-Security-Policy` is not among them and stays**: scripts, styles, images and fonts
  are files of the folder, neither inline nor from elsewhere. `push` warns of an inline script or
  style in a page, and of a file a page names that is not there.
- **At most 64 changed files and 512 KB, in one folder**: `html`, `js`, `css`, `svg`, `png`, `ico`
  and `woff2`. A file that is as the node came with it is not kept. The ten sets before are.
- **`push` is refused when the node's files changed after the folder was pulled**, by somebody else
  or by an upgrade. `--force` sends them anyway.

### Console (`[console]`)

```toml
[console]
enabled = true   # left out, it follows the profile as Studio does
```

The CameoDB Console, at `/console/`, is where the node is managed. It takes a key with `node-admin`,
or a node without keys; a key that may only search is told so, and stays in the tab for Studio.
Where the node serves Studio, a link at the bottom of the sidebar leads to it. Its pages:

- **Node:** the node's status, load and memory, its shards and workers, and the storage of every
  index, refreshed every 10, 30 or 60 seconds or by hand. It reads `/_admin/memory` and
  `/_admin/workers`; with `admin_enabled = false` it says so in their place.
- **Agents:** [what an agent is told](MCP.md#editing-what-an-agent-is-told) over MCP, and
  [what an index answers it](MCP.md#setting-what-an-index-answers). With `[mcp] enabled = false` it
  says so.
- **WebUI:** [the files Studio is made of](#changing-studios-files). With `[studio] enabled = false`
  it says so.

It is served, and kept safe, as Studio is: public files that hold no data, the key kept for the tab,
absent when off, and the `console` rule of `cameodb check-config`. It is set by itself, so a node can
offer Studio to everyone who searches it and not the Console. Its files are always the ones the node
came with. Keys, tenants and the audit log are managed with the [client](DEPLOYMENT.md) and the API.

### Storage Configuration

```toml
[storage]
# Data directories for shard storage (default: ["./data/cameodb"])
data_paths = ["./data/cameodb"]

# Enable fsync after WAL batches for durability (default: true).
# Turning this off lets a crash lose the writes since the last index commit — see "What
# `wal_sync = false` actually costs" below.
wal_sync = true

# Record redb's allocator state on every commit (default: true), so a restart after a crash
# or an OOM kill opens each shard in milliseconds instead of repairing its whole file. Costs a
# second flush per durable commit — see "What `quick_repair` decides" below.
quick_repair = true

# What a stored document is compressed with when this node writes it: "lz4" (default, and what
# a config without the line gets) or "zstd", at level 1. Decides writes only; rows of either
# kind are read whatever this is — see "What `document_compression` decides" below.
document_compression = "lz4"

# Default batch size for bulk ingestion; also the base of the commit count (default: 1000).
# With `[search] commit_interval_ms` set (the default), time triggers a commit and a hundred times
# this count is only a backstop bounding what a restart replays; with it at 0, this count is
# the commit threshold itself. Either way an index also commits once it holds four writer
# arenas (4 x `indexer_memory_min_mb`) of uncommitted writes on a shard, so large documents
# do not stretch the replay the count was meant to bound. Both are per index, per shard.
#
# This is an internal commit-cadence parameter, NOT the number of documents to put in a
# `_bulk` request. The two are easy to confuse and only the second one moves ingest
# throughput much — see "Write throughput: what actually moves it".
default_batch_size = 1000

# Number of shards the node creates on its first start (default: 4).
#
# Shards belong to the node, not to an index: every index on the node is spread over all of
# them. They are created once, when the node starts on empty data paths, and persisted there —
# one `shard-<uuid>` directory each. Every later start discovers those directories and opens
# them; this setting is not read again. So the shard count is fixed when the node's data is
# initialized — with indexes or without, empty or not: what counts is the shard directories.
# Changing it, with the node stopped:
#   - a fresh data directory, then reload the data; or
#   - remove only the `shard-*` directories: the node keeps its identity and creates the new
#     shards on the next start. Every index goes with the old shards, its schema as well as its
#     documents: save each schema first (GET /api/{index}/_config), then create the index with
#     it and load the data again.
# Startup reports the count the node runs with, "Number of shards: 1", and when it differs
# from this setting says so on that line:
#   Number of shards: 1 (num_shards_init = 4 applies only to empty data paths)
#
# Four is the measured optimum for write throughput on a single node, and eight is roughly
# a third slower — a bulk request fans out to every shard and waits for the slowest. Raise
# this for data volume and parallel recovery, not for ingest speed.
num_shards_init = 4

# Maximum shards allowed on this node (default: 8). Not lower than the shards already on
# disk: past the cap a shard is left unopened (a warning at startup), and its documents go
# unserved.
max_shards_per_node = 8

# Pin each shard's writer thread to a dedicated CPU core (default: true)
writer_core_affinity = true

# Route a shard's operations to one worker (default: false)
shard_affine_dispatch = false

# Pin each orchestrator worker to its own core (default: false)
worker_core_affinity = false
```

**CameoDB does not watch the disk.** Free space is for the host's monitoring to follow: the node goes
on taking writes until there is none.

#### `data_paths` — one process per directory

A node claims every directory in `data_paths` before it reads anything in it, and holds the
claim until it exits: `cameodb.lock`, held with an OS lock, and `cameodb.owner`, which names the
holder — host, process, start time, version and node. A second process on a claimed directory is
refused with that name, whether it is another node or `cameodb compact`. List each directory once,
and give each node directories of its own.

The OS lock does not cross a container's bind mount (Docker Desktop, OrbStack, WSL2 on `/mnt/c`,
some NFS mounts), so the owner record is what a process on the other side sees: a record naming
another host — and a container is a host of its own — refuses the start. A process on this host
that ended without a clean exit is taken over by the next start; one on another host is not, and
`cameodb unlock <data path>` removes its record once that process is known not to be running.
See DEPLOYMENT.md, "One process per data directory".

#### CPU affinity

Three flags, and only the first is on. All three place threads by a shard's **placement
ordinal** — a dense counter assigned when the shard is first seen, so shard ordinals are
`0, 1, 2, …` and map onto cores without collisions. Placement is not a hash of the shard
UUID; a hash leaves cores empty and doubles up on others.

The core budget is `min(get_core_ids().len(), available_parallelism())`, so a container with
a CPU quota pins within the quota rather than to cores the scheduler will never give it.

| Flag | Default | Effect |
|---|---|---|
| `writer_core_affinity` | `true` | Each shard's writer thread pinned to `core[ordinal]` |
| `shard_affine_dispatch` | `false` | Operations for a shard go to `worker[ordinal]` |
| `worker_core_affinity` | `false` | Each worker is an OS thread pinned to `core[worker_id]` |

The last two compose: `worker_core_affinity` requires the other two and is otherwise a
silent no-op.

**Turning the last two on makes things slower.** Measured with `cameodb-bench` on an
8-core aarch64 Linux node, 8 shards, three repeats per arm, medians:

| Arm | write ok/s @16 | write p90 | search ok/s @16 | search p99 |
|---|---|---|---|---|
| no affinity at all | 3 339 | 6.57ms | — | — |
| `writer_core_affinity` only (default) | 3 375 | 6.63ms | 5 055 | 8.3ms |
| `+ shard_affine_dispatch` | 2 797 | 10.15ms | 4 850 | 8.9ms |
| `+ worker_core_affinity` | 2 815 | 9.94ms | 4 320 | 16.5ms |

Writer pinning is free — neutral against no affinity at all, and it is what gives the other
two something to align to. Shard-affine dispatch costs 13–20% of write throughput at every
concurrency tested (8, 16 and 32) and roughly doubles write p90. Pinning the workers on top
adds nothing to writes and takes a further 15% off search, with p99 roughly doubled.

The cause is not the pinning, and it is worth being precise about what it *is*, because the
first answer turned out to be incomplete.

Enabling affine dispatch forces `worker_count` down from `min(shards × 2, cores × 2)` to
`cores`. At the time of that first run a worker awaited each operation inline, so halving the
pool halved the node's operation concurrency, and that looked like the whole explanation. It
was testable, and it was tested: a worker now carries eight operations at once, and the flags
were re-measured on the same rig (2026-08-10, concurrency 64, where the pool is actually the
constraint).

| Arm | write ok/s @64 | write p99 | search ok/s @16 | search p99 |
|---|---|---|---|---|
| `writer_core_affinity` only (default) | 7 118 | 61.53ms | 6 326 | 5.75ms |
| `+ shard_affine_dispatch` | 5 393 | 141.62ms | 6 298 | 5.78ms |
| `+ worker_core_affinity` | 6 735 | 92.78ms | 5 618 | 8.62ms |

Affine dispatch still costs 24% of write throughput, and the default arm's worst repeat beat
every affinity repeat. What remains is the constraint itself: a job for shard S may only run
on worker `S % worker_count`, so any instantaneous skew across shards leaves workers idle
while their neighbours queue — round-robin cannot be unlucky that way. Searches show the same
thing from the other side: affine dispatch is *neutral* for them, because searches dispatch
round-robin regardless, while confining the driving worker to one core costs 11% and half
again on p99 (searches are CPU-heavy and fan out across every shard).

So leave them off. Two independent measurements now say so, the second designed to overturn
the first.

### Sizing the read pool

`search_threads` bounds how many searches may run at once. It is the mechanism this design
uses instead of partitioning cores between readers and writers, and it is the one knob in
this area that measurably helps.

Keep it **at or below the number of cores the node actually has** — in a container, the
cores the container is given, not the host's. Reads share cores with the pinned shard
writers; allowing more concurrent searches than there are cores does not create throughput,
it moves queueing out of the pool and into the kernel scheduler, where the write path pays
for it too.

Measured on an 8-core node under simultaneous read and write load:

| `search_threads` | write ok/s | write p99 | search ok/s | search p99 |
|---|---|---|---|---|
| 16 (2x cores) | 1 776 | 27.0ms | 3 284 | 15.44ms |
| 8 (= cores, now the default) | 1 895 | 22.3ms | 3 329 | 13.46ms |
| 6 | 1 837 | 23.1ms | 3 434 | 12.49ms |

Oversizing was worse on every axis, and it was also far less *predictable*: run-to-run write
throughput spread 1 477-1 853 at 16 against 1 837-1 842 at 6. `docker/cameodb-docker.toml`
shipped 16 and now ships the default 8.

The default is the number of cores available to the process (at least 2), which is where the
table above says to put it. It used to be a fixed 8 — right for that node, and a ceiling on a
larger one: searches scale with cores and nothing else in the read path serializes them.
Measured read-only on 15 cores, 2, 6 and 12 threads served 1 900, 6 250 and 11 600 searches/s
on 2.1, 6.5 and 12.8 cores.

### What mixed read/write load costs

Worth knowing before you size anything from the numbers above them: run searches and writes
at the same time and both drop by roughly half — writes 4 074 -> 1 776 ok/s, searches
5 880 -> 3 284, on a node with one and a half cores still idle. The cause is not core
contention (unpinning the writers changes nothing) but the cost of a durable commit: with
searches running, a WAL fsync competes with tantivy segment reads for IO and page cache, and
the per-commit cost roughly triples. Setting `wal_sync = false` recovers most of the write
throughput, at the durability cost that implies.

Note this is specific to *mixed* load. On write-only bulk ingest the same flag makes no
measurable difference — see "What does not help" under Write throughput — so the trade is worth
considering only when reads and writes are competing.

Plan capacity from a mixed measurement, not from a single-workload one.

Pinning is a no-op on macOS. It is reported as requested-and-refused rather than silently
ignored: `GET /_admin/workers` returns `pinning_requested`, `pinned_workers` and a
`target_core_id`/`core_id` pair per worker, so a config that asked for pinning and did not
get it is visible. Check that endpoint rather than assuming a flag took effect — this is
how the table above was produced.

### Cluster Configuration

```toml
[network.cluster]
# Enable distributed cluster mode (default: false)
enabled = true

# Bind address for cluster communication (default: "0.0.0.0"): an IP address or a host name, which
# stands for its IPv4 address, else its IPv6 one. "::" is every interface, over IPv6 and IPv4.
bind_address = "0.0.0.0"

# Cluster communication port (default: 9580)
# Note the name: `port` under [network.cluster] is not a recognised key and is ignored.
cluster_port = 9580

# The cluster this node is of (default: "cameodb-cluster"). The same on every node: a new node with
# another name is left out, and health says so. Against anyone who can reach the port, see psk_file.
cluster_name = "cameodb-cluster"

# Seed nodes for initial discovery
seed_nodes = ["10.0.1.5:9580", "10.0.1.6:9580"]

# Pre-shared key for the private peer-to-peer network (libp2p pnet), on top of the Noise
# encryption every connection already gets. Without it, anyone who can reach the cluster
# port can join the swarm. Required by the internal and external profiles.
# Exactly 64 hex characters: openssl rand -hex 32
psk_file = "/etc/cameodb/cluster.psk"     # or psk = "…" / CAMEODB_CLUSTER_PSK

# Liveness pings on every peer connection (default: 10 s, 10 s; interval 0 turns them off).
ping_interval_secs = 10
ping_timeout_secs = 10
```

Fewer needed:

| Key | Default | What it does |
|---|---|---|
| `cluster_nodes` | none | The members the cluster is meant to have. Health and index creation wait for them all; members met on the network count as well |
| `listen_addrs` | none | More addresses to listen on besides `bind_address`: each an IP address or a host name, alone (at `cluster_port`) or with a port, or a libp2p multiaddress |

A clustered node that cannot listen on `cluster_port`, or on an address given here, does not start:
alone it would take writes that the other nodes never see.

How long nodes wait for each other is under `[network.cluster.messaging]`:

| Key | Default | What it does |
|---|---|---|
| `request_timeout_secs` | the HTTP request timeout | How long an operation sent to another node may take |
| `remote_retry_attempts` | 2 | Attempts to reach the node that owns a key. Only an attempt that did not reach it is repeated |
| `broadcast_timeout_secs` | 5 | How long a search waits for each other node, then answers without it and names it |
| `broadcast_fanout_limit` | 16 | Most other nodes a search asks. In a larger cluster the answer names the rest as nodes that did not give their part |

**Liveness pings.** A peer that hangs, is paused, or is cut off without its TCP connection
closing still looks connected, and every request to it waits out its timeout. With pings, a
connection whose peer misses **two in a row** is closed — libp2p lets the first miss pass, so a
single slow answer never costs a live peer its connection. That takes up to
`2 × ping_interval_secs + ping_timeout_secs + 10 s` (the last term is libp2p's fixed timeout for
opening the second ping's stream): about 40 s by default, 35 s measured. When that was the last connection to it, the peer is marked lost: health
reports it (`connected_nodes`, `ping_failures`), a write whose key it owns is answered `503`
at once, and a search names it in `stats.nodes.failed`, its shards counted in
`stats.shards.failed`, without waiting for it. Its shards stay
assigned — nothing is moved — and the node keeps redialing it, so it is back as soon as it
answers. Shorter settings detect sooner at the risk of declaring a node lost that is only
slow; the validation suite checks that none is under its write-and-delete storm. Measured on
a three-node cluster: 35 s to detect at the defaults, 25 s at 5 s / 5 s. Both can be set without
editing the file: `--cluster-ping-interval-secs` / `CAMEODB_CLUSTER_PING_INTERVAL_SECS`, and
`--cluster-ping-timeout-secs` / `CAMEODB_CLUSTER_PING_TIMEOUT_SECS`.

Every node in a cluster must carry the same PSK; there is no rotation path short of stopping
every node. Cluster peers are trusted by this key, which is why API-key index scoping is
enforced at the HTTP/MCP ingress and is **not** a defense against a compromised peer.

## Security and Posture

Two independent settings: `[node] profile` declares how far this node can be reached and is
enforced as a set of assertions, and `[security]` decides who may call it.

### Security profiles (`[node] profile`)

The profile is not a preset that rewrites your config — it is a claim the rest of the config
has to be consistent with. A node whose settings contradict its profile **refuses to start**.

```toml
[node]
profile = "internal"   # local | internal | external
```

| | `local` | `internal` | `external` |
|---|---|---|---|
| Reachable from | this machine only | a trusted network | untrusted networks |
| Bind address | loopback only | any | any |
| TLS | optional | warned if off | **required** |
| CORS `"*"` | allowed (warned) | rejected | rejected |
| `/_admin/*` | allowed | allowed | **must be disabled** |
| [Studio](#studio-studio) at `/studio/`, [the Console](#console-console) at `/console/` | served | served | not served unless set |
| Cluster PSK | warned | **required** | **required** |
| Authentication | optional | warned if off; fails `check-config` off a loopback bind | **required** |

Choose by who can reach the bind address, not by what the environment is for — a shared test
box is `internal`, not `local`. Omitting `profile` is valid only for a loopback bind, which
infers `local`; a node reachable from other hosts must state its posture.

Check a config without starting the node:

```bash
cameodb check-config -c /etc/cameodb/cameodb.toml
```

It prints one line per rule (`pass` / `warn` / `fail`) and exits non-zero on any failure, so
it works as a pre-flight step in a deploy script.

**One warning fails the check even though the node starts on it**: an `internal` node with a
non-loopback bind and no authentication. Every other warning is a risk you may reasonably accept
for the profile you declared; this one means every route, `/_admin/*` included, is open to anyone
who can reach the port — and `[security] enabled` defaults to `false`, so a config reaches that
state by *omitting* a setting rather than writing one. `Result: OK (3 warnings)` was the same
answer for a locked-down node and a wide-open one.

Whether the node *boots* stays permissive, deliberately: refusing would stop a deployment that
had been running this way over a value nobody wrote. Whether a config is *fit to deploy* is a
different question, and it is the one a deploy step asks. To accept the exposure, say so on the
command line rather than in the file:

```bash
cameodb check-config -c /etc/cameodb/cameodb.toml --allow-unauthenticated
```

The bind decides, not the label: `internal` over a loopback bind has overstated its reach rather
than exposed anything, and neither warns nor fails the check.

The packaged systemd unit runs the check as `ExecStartPre`, and passes `--allow-unauthenticated`
there for the same reason — without it the unit would convert this failure into the refusal to
boot the design rejected, and the config the packages install to `/etc/cameodb/cameodb.toml` is
exactly the one it fails on. Every other failure still stops the start before the port opens.
Drop the flag from the unit (`sudo systemctl edit cameodb`, override `ExecStartPre`) if you want
this host to refuse to run an unauthenticated node at all.

### Authentication (`[security]`)

Off by default. When enabled, every route except liveness requires
`Authorization: Bearer <key>`; see [API Reference](API_REFERENCE.md#capability-required-per-endpoint) for the
capability each endpoint needs.

```toml
[security]
# Enforce authentication on every route (default: false)
enabled = true

# Whether a write to an index that does not exist may create it (default: true).
# Set false where minting indexes must be an explicit decision — a write to an
# unknown index is then refused, and the index has to be created with
# PUT /api/{index}/_config, which needs the index-admin capability.
implicit_index_creation = true

[[security.api_keys]]
# The SHA-256 digest of the key — never the key itself
key_hash = "sha256:1db44a37dcf74ef70439a8887862839803d9686a41fe7c9d75d8fdfa0c72cdb1"
# admin (everything) | maintainer (read + write + index-admin) | writer (read + write)
# | reader (read only) | provisioner (key-manage only)
role = "writer"
# Audit identity used in logs. Not a secret, not a credential.
label = "team-a"
# Optional: restrict this key to these indexes, for any role
allowed_indexes = ["docs", "wiki"]
# Optional: hold a reduced role on a named index. This key writes to "wiki" and
# reads "docs", with one key rather than two.
index_overrides = { docs = "reader" }
# Optional: the tenant this key acts for. Indexes it creates are owned by that
# tenant and count against [security.tenants.<name>].
tenant = "team-a"
# Optional: refuse the key from this instant on (RFC 3339). Omitted, it works
# until it is revoked.
expires_at = "2027-03-31T23:59:59Z"
# Optional: suspend the key; it is refused until this is removed.
# disabled = true

[[security.api_keys]]
# Or keep the digest out of the config file entirely
key_hash_file = "/etc/cameodb/keys/agent"
role = "reader"
label = "agent"
```

The configs this repo ships — `cameodb.example.toml`, and the one the DEB and RPM install to
`/etc/cameodb/cameodb.toml` — bind `0.0.0.0` with authentication off, so a fresh install runs and
`check-config` tells you it is open. Enable authentication for anything holding data worth
keeping.

Only digests are stored, so a leaked config file contains nothing that can authenticate. A
key that is lost is replaced, not recovered.

Roles bundle five capabilities:

| Role | `read` | `write` | `index-admin` | `node-admin` | `key-manage` |
|------|:---:|:---:|:---:|:---:|:---:|
| `admin` | ✅ | ✅ | ✅ | ✅ | ✅ |
| `maintainer` | ✅ | ✅ | ✅ | | |
| `writer` | ✅ | ✅ | | | |
| `reader` | ✅ | | | | |
| `provisioner` | | | | | ✅ |

The roles that touch data are ordered — `admin`, `maintainer`, `writer`, `reader` — each holding
the next one's capabilities and more, and an `index_overrides` entry may name any role below the
key's own. `maintainer` is the data's own administrator: it declares, changes and drops indexes
(`PUT /_config`, `PATCH /_schema`, `DELETE /api/{index}`) besides reading and writing, and
reaches neither `/_admin/*` nor the key routes. Each of those routes names its index, so
`allowed_indexes`, and a tenant's scope, bound what a maintainer can drop as they bound the
rest; an index a tenant's maintainer declares is the tenant's and counts against its
`max_indexes`. An override to `writer` withholds `index-admin` on the indexes it names. Give a
maintainer a scope: one reaching every index can drop every index, and the API mints none
without one.

`provisioner` is for a service that signs tenants up and mints their keys: `key-manage` guards
the tenant routes and nothing else, so it reads and writes no data and reaches no `/_admin/*`
route. Mint it like any key (`cameodb keygen --role provisioner --label portal`) and keep it in
`cameodb.toml` or `keys/`, which the node cannot write. `allowed_tenants` bounds which tenants it
may manage — exact names or `prefix-*`, as `allowed_indexes` takes indexes — and is refused on a
key without `key-manage`:

```toml
[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/partner-x-portal"
role = "provisioner"
label = "partner-x-portal"
allowed_tenants = ["partner-x-*"]
```

A `provisioner` that carries `tenant` is that **tenant's administrator**: a company manages its
own people through it. It reads its tenant and mints, re-scopes and revokes the tenant's keys —
up to `maintainer`, and other administrators, none of which outlasts it when its own key expires —
and nothing else: no other tenant, no tenant
setting, no adoption, no group, no key with no tenant. `allowed_tenants` on it is refused at
startup. The provisioning service mints the first one through `POST /_tenants/{tenant}/keys`;
the API mints a provisioner into a tenant only.

`allowed_indexes` applies on top of the role and holds everywhere a key can reach: naming
another index is refused, and `/_indexes`, the MCP catalog and the MCP resource list return
only the indexes that key may see. An entry is an exact index name, a prefix ending in `*`, or a
group written `@name` ([Groups of indexes](#groups-of-indexes-securitygroups)) —
`["logs-*", "audit"]` reaches `logs-2026` and `audit`, and an index created later under the
prefix needs no new key. A bare `*` is refused (omit the field to allow every index), and so is a
`*` anywhere but the end.

**A system index is reached only by naming it.** An index whose name starts with `_`, such as
`_notes`, is one an application or the node keeps for itself. A key with no `allowed_indexes`
reaches every index but those, whatever its role, and does not see them listed. To reach both,
write `*` beside the name — the one place it is taken, where it means every index that is not a
system one:

```toml
allowed_indexes = ["*", "_notes"]    # every ordinary index, and _notes
allowed_indexes = ["_notes"]         # _notes alone
```

`_*` is every system index. A provisioner grants one only if its own list names it. With
`enabled = false` a system index is open, as every index is.

**`index_overrides` reduces a key on one index.** The case it exists for is a `writer` that
must be read-only on a single sensitive index while keeping write everywhere else — one key
instead of two, and no fourth role:

```toml
role = "writer"
index_overrides = { audit = "reader" }
```

A write to `audit` is then refused `403` naming the effective role, while a write anywhere else
succeeds and a read of `audit` still works. The two refusals stay distinguishable on purpose:
*"this key is not permitted on index 'x'"* means the index is outside `allowed_indexes`, while
*"this key is restricted to role 'reader' on index 'x'"* means it may reach the index but not
that way. They send you to different parts of the stanza.

**It can only subtract.** An override naming a role that holds a capability the key's own role
does not is refused at startup, naming the capabilities it would have added — this is a
mechanism for reducing a key's reach, never for widening it, and a config that reads as if it
widens one is a mistake worth stopping rather than honouring. An override naming an index that
is not in `allowed_indexes` is refused too: the key cannot reach that index at all, so the
override would read as protection and provide none.

**An override names an index, a prefix or a group.** `{ "audit-*" = "reader" }` covers every
`audit-` index, and `{ "@archive" = "reader" }` every index the group holds, including ones
added to it later. Where several overrides match one index — a prefix and a name inside it —
the most restrictive wins, whatever order they are written in: an override only subtracts. An
entry no index can match, such as `"a b"`, `"*"` or a group no `[security.groups]` defines, is
refused, since the key would keep its whole role while the stanza read as if it did not.

**A key can be suspended, and can expire.** `disabled = true` refuses the key `403`, saying it
is suspended, until the line is removed; its holder keeps the key, and nothing needs minting
again. `expires_at`, an RFC 3339 instant with its offset, refuses it `401` from that instant on —
a contractor's key, a trial's, a partner's for a fixed term. Both are checked as the key
authenticates, against the clock of the node a request reaches; nothing sweeps the files, so an
expired key stays listed until it is revoked. An OAuth token minted from the key is refused with
it. Through the API they are set by `PATCH` on the key's route, and `expires_at` at mint too
(see the API reference, "Suspending a key, and a key that expires").

Enforced on REST and on `/mcp` alike. That is worth stating because the two check in different
places — the HTTP gate classifies a path, while an MCP tool is checked after its arguments are
decoded, since a single JSON-RPC path cannot be classified from the outside.

**`implicit_index_creation`** decides whether a write may mint an index. On by default: a write
to an index that does not exist samples the documents into a schema and creates it, which is
what makes semi-structured input work — and what lets any caller with `write` grow the node's
disk with arbitrarily many indexes. Set it `false` where creating indexes must be an explicit
decision: a write to an index with no schema anywhere is then refused `400` naming the remedy,
and the index has to be created with `PUT /api/{index}/_config` — the `index-admin`
capability's route. The setting decides what a write may cause, so it holds whoever sends the
write, key or no key. A system index (`_<name>`) is never created by a write, whatever the
setting says.

The config is validated even when `enabled = false`, so a key stanza cannot be wrong in a way
you only discover on the day you turn authentication on. These all refuse to start:

- `enabled = true` with no keys — every request would be refused
- a `key_hash` with no `role`
- a hash that is not `sha256:<64 hex>`
- two entries with the same hash — one key cannot hold two roles
- two keys with the same `key_id`, the hash's first eight hex characters — revocation and the
  audit trail go by it; mint one of the two again
- `allowed_indexes = []`, which reads as "no restriction" but means "no index at all"
- `allowed_indexes` holding a bare `*` with no system index beside it, or a `*` that is not at
  the end
- an `index_overrides` entry that grants more than the key's own role
- an `index_overrides` entry naming an index outside `allowed_indexes`
- an `index_overrides` entry no index can match, such as `"a b"` or `"*"`
- a blank `tenant`
- an `expires_at` that is not an RFC 3339 instant with its offset
- a key's `allowed_indexes` or `index_overrides` reaching past its tenant's `allowed_indexes`
- two tenants whose scopes overlap, directly or through a group — a tenant without
  `allowed_indexes` counting as `<tenant>-*`; `read_shares` are not checked for overlap
- a key's list or override reaching past both its tenant's scope and its read shares
- an `@name` that no `[security.groups]` defines, a group that names itself through others, and
  a group with no indexes

### Groups of indexes (`[security.groups]`)

Indexes named before any convention — one per language, one per source — cannot be gathered by a
prefix. A group gathers them under one name, without a rename, and a scope names it `@name`:

```toml
[security.groups.bulletin]
indexes = ["bulletin_hr", "bulletin_it"]

[security.groups.catalog]
indexes = ["@bulletin", "laws", "acts-*"]   # names, prefixes, and other groups

[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/reader"
role = "reader"
allowed_indexes = ["@catalog"]               # bulletin_hr, bulletin_it, laws, acts-2026, ...
```

`@name` is taken wherever a scope is written: a key's `allowed_indexes`, a tenant's, a
provisioner's own, and `index_overrides`. A group is expanded when the keys load, so a request
costs the same whether its key names indexes or groups, and listings show the scope as written
(`@catalog`). Changing a group changes what every key and tenant naming it reaches, from the
reload that change makes. Tenant scopes are checked for overlap on what their groups expand to,
so a group cannot carry one tenant's index into another's scope.

A group's name is letters, digits, `.`, `_` and `-`, starting with a letter or digit, at most 64
characters. Its entries are index names, prefixes ending in `*` and `@` groups; an entry no index
can match, such as `"a b"` or `"*"`, is refused, as are an empty group, a group naming one that
is not defined, and a group that names itself through others. A group is defined once, in the
main file or an included one; defined twice, it is refused naming both files.

A group is a name in a scope only. A request names an index by its own name: a search, a write or
an admin route never takes `@name`.

### Tenant quotas (`[security.tenants]`)

A key may carry a `tenant`. The tenant owns every index that key creates, and
`[security.tenants.<name>]` bounds what those indexes may add up to on this node:

```toml
[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/acme"
role = "writer"
label = "acme-ingest"
tenant = "acme"

[security.tenants.acme]
max_indexes = 20                 # most indexes acme may own (0 = unlimited)
max_bytes = 53687091200          # 50 GiB across all of them (0 = unlimited)
max_keys = 50                    # most keys acme's file may hold (0 = unlimited)
```

`max_keys` bounds the keys in the tenant's own file, which its administrator mints into: every
key minted through the node rewrites that file and reloads the key ring, so a tenant minting
without end would slow both for every tenant. A mint past it is refused `403`.

The ceilings default to `0`, unlimited, and a tenant with no `[security.tenants]` entry has no
ceiling at all — so an upgrade, or a key given a tenant before anyone has decided its limits,
changes nothing. Several keys may name one tenant; they share its quota.

**A tenant scopes its keys' indexes.** `allowed_indexes` on the tenant bounds every key that
names it, and a key's own list narrows within that. A tenant that declares none — and one a key
names with no `[security.tenants]` entry at all — is scoped to `<tenant>-*`, as a tenant made
through the API is, so no key of a tenant reaches another tenant's indexes:

```toml
[security.tenants.acme]
allowed_indexes = ["acme-*"]     # every acme key, whatever else it says

[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/jane"
role = "reader"
tenant = "acme"
allowed_indexes = ["acme-wiki"]  # narrower still; ["beta-docs"] would be refused at startup
```

A key's list or `index_overrides` reaching past its tenant's scope is refused rather than
silently cut down, and two tenants whose scopes overlap — `acme-*` and `acme-eu-*`, or two lists
naming one index — are refused, since an index both match is one both tenants' keys can reach.
A key with no `tenant` is scoped by its own list alone; without one it reaches every index,
tenants' included.

**A tenant can read what it does not own.** `read_shares` gives every key of the tenant `read`
on indexes past its scope — a catalogue the service publishes, another tenant's index — and
nothing more: a write, a schema change or a drop there is refused `403`, naming the share,
whatever the key's role. A key's own `allowed_indexes` may name shared indexes and narrows them
as it narrows the scope. Shares take names, prefixes and `@group`s, are left out of the overlap
check (two tenants may read one index), count against no quota, and change no index's owner.
Listings and MCP show a shared index like any other the key reaches:

```toml
[security.tenants.acme]
allowed_indexes = ["acme-*"]     # acme's own, with each key's role
read_shares = ["@catalog"]       # read only, for every acme key
```

**A tenant can be suspended.** `disabled = true` in `[security.tenants.<name>]` refuses every key
of the tenant, its administrator's included, with `403` naming the tenant, until it is removed.
The tenant's keys, scope, quota and indexes stay as they are, so resuming it restores what it
had. Through the API, `PUT /_tenants/{tenant}` with `{"disabled": true}` sets it and
`{"disabled": false}` clears it — the provisioning service's to change, not the tenant's
administrator's.

**Ownership is decided once, when the index is created,** and stamped on its schema. The stamp
comes from the key, never the request body: a write or `PUT /_config` naming someone else's
tenant, or none, is overwritten with the caller's own. Later writes do not move it — a tenant
cannot shed usage by having another key write into their index — and re-declaring the schema
with an admin key keeps the owner. A key with no tenant creates indexes nobody owns, which no
quota counts. Such an index, or one loaded before its tenant existed, is given an owner by
an adoption, `PUT /_tenants/{tenant}/indexes/{index}`, and taken back by a release (`DELETE`
on the same path); see the API reference, "Adopting an index". It is the one change that moves
the stamp.

**`max_indexes` is exact.** It is checked when an index is created, by either path — the
implicit creation a write performs and `PUT /api/{index}/_config` — and both happen on the
orchestrator's single mailbox, so two concurrent creations cannot both slip under the ceiling.
The count is of live indexes: clearing an index's documents (`DELETE /api/{index}`) leaves it,
and its slot, in place; dropping it with `?delete_schema=true` frees the slot. An adoption
counts as a creation, and is refused at the ceiling as one is; a release frees the slot.

**`max_bytes` can be overshot by up to ten seconds of ingest.** Usage is the listing's
`total_size_bytes` — tantivy plus the document store — summed over the tenant's indexes, and
it is measured off the write path and refreshed at most every ten seconds rather than
recomputed per write, since an exact figure is a directory walk per index on every request.
Writes are checked against the latest reading, so a tenant writing flat out can land one
refresh interval's worth of data past the ceiling before being refused. Set the ceiling with
that margin in mind. The first write after startup has no reading to check against and starts
one.

Bytes are charged to the index's **owner**, not the key writing: once a tenant is at their
ceiling, a write into one of their indexes is refused whoever sends it, including an admin key.
Raising the ceiling, or deleting data, is the remedy — the refusal names both. An adoption is
checked against a fresh measurement instead: the index and the tenant's indexes together may not
pass the ceiling.

Refusals answer **`403`** and name the tenant and the ceiling:

```json
{"error": "quota exceeded for tenant 'acme': tenant already owns 20 of 20 permitted indexes; delete one or ask the operator to raise max_indexes"}
```

Not a `400`, since nothing about the request is malformed, and not a `503`, since retrying the
same request will not help until room is made. Quotas are per node: in a cluster each node
holds its own share of a tenant's data and checks its own ceiling.

### Rate limiting tool calls, search and writes (`[security.limits]`)

```toml
[security.limits]
tool_calls_per_minute = 120       # 0 (the default) disables limiting entirely
tool_call_burst = 30              # spendable at once; 0 means one minute's worth
write_documents_per_minute = 5000 # the write surface, metered in documents; 0 disables it
write_burst = 20000               # spendable at once; 0 means one minute's worth
max_search_limit = 10000          # largest `limit` an MCP search may ask for
max_federated_indexes = 20        # most indexes one `search_across_indexes` may name
max_array_limit = 100000          # largest `array` a search may ask for
min_prefix_length = 2             # shortest `field:pre*` expanded; 0 expands any
expand_unqualified_prefix = true  # a bare `pre*` searches the default fields
max_default_fields = 64           # most fields an unqualified term searches; 0 = all
```

**Two meters, and both are off until you set them.** The first pair meters *calls* — MCP tools
and HTTP search. The second meters *documents* through the write routes. They are separate
settings because they are separate units, and setting one does not set the other.

The companion size ceiling, `max_response_bytes`, lives in [`[limits]`](#size-and-memory-limits)
with the other message sizes it derives from.

Authentication answers *who*, and `allowed_indexes` answers *what*. Neither says anything
about **how often**, and the caller this matters for is not an attacker: it is a legitimate
`reader` key held by an agent that decides to call `search_across_indexes` in a loop. Every one of
those calls is authorized, and a search fans out across every shard, so the loop costs the
node far more than it costs the agent.

**The same bucket meters HTTP search.** `POST /api/{index}/search` and
`/api/{index}/search/stream` each spend one token from the caller's own bucket, refusing with
`429` and a retry delay, because the same work is reachable over either surface and a limit only
one of them honours is not a limit. `max_search_limit` is enforced on both for the same reason —
a deep `offset` asks for the same work as a large `limit` while looking like a request for ten
documents.

A token bucket rather than a fixed window. Agent traffic is bursty by nature — a plan, then
a flurry of lookups, then a pause — and a fixed window either refuses the flurry or is set
so loose it never bites. The bucket lets the burst through and meters the sustained rate.

Points worth knowing:

- **Metered per key**, so one noisy agent cannot refuse another. With `[security]` off there
  is no key to meter, and the caller's **address** is used instead — an IPv4 address, or an
  IPv6 /64, since a single host is routinely given a whole one. So one anonymous client cannot
  spend everybody's allowance on an unauthenticated node either. A key always outranks the
  address it connected from: two keys behind one NAT are two tenants.
- **The address map is bounded.** Past 4096 address groups per meter, buckets that have
  refilled to full are dropped (a full bucket and an absent one admit exactly the same next
  request, so nothing is given away), and if every tracked group is still spending, further
  addresses share one bucket. A limiter must not become the memory-exhaustion lever it exists
  to prevent.
- **Charged before the tool runs**, and before the per-tool capability check — so being rate
  limited never reveals which tools a key would otherwise be allowed to call.
- **The budget is shared across tools.** It bounds what a key costs the node, not how often
  it may call any one thing.
- **Charged by fan-out, not per call.** A federated search over five indexes spends five
  tokens, because it is five scatter-gathers dispatched by one request. Charging per call
  would make the budget a count of requests, and one request can name twenty indexes. A cost
  above the whole bucket empties it rather than being refused forever.
- **A refusal names a wait**: `Rate limit exceeded for tool 'x'. Retry after Ns.`, returned
  as an MCP tool error (`isError: true`) rather than a transport failure, because the
  request was well-formed and the tool simply did not run. Agents that are given a number
  back off correctly; ones told only "too many requests" usually retry immediately.

Off by default: an upgrade must not start refusing calls a deployment used to serve.

**The packaged configurations set them**, measured on 2026-12-20 so that one caller on the
default takes at most half of the node, so a runaway caller always leaves the other half to
everyone else. `cameodb-bench` ran against the Docker image's own
config on 8 cores: three runs per arm, 15 s each after a 5 s warmup, the client outside the
container.

| Workload | Node, 8 cores | Half, per minute | Shipped |
|---|---|---|---|
| Search over 500,000 documents, every one matching, concurrency 12 | 1,290/s | 38,700 | `tool_calls_per_minute = 36000`, `tool_call_burst = 6000` |
| Search over 5,000 documents, concurrency 12 | 17,270/s | — | (request handling alone) |
| Bulk, 4,000 documents a request, concurrency 8 | 246,400 docs/s | 7,392,000 | `write_documents_per_minute = 7200000`, `write_burst = 480000` |
| Bulk, 4,000 documents a request, one in flight (a plain `data load`) | 149,500 docs/s | — | slowed to 120,000/s once the burst is spent |
| Single writes, concurrency 16 | 2,215/s | — | |

On 4 cores, measured the same way, heavy search reached 762/s (45,700 a minute), so one caller on
the default can take up to 79% of it; writes were unchanged (245,100 docs/s for bulk at
concurrency 8), since they wait on the shard writers rather than on cores. The defaults are set
for 8 cores, which most machines now have; a 4-core node holds a caller to half with
`tool_calls_per_minute = 22800` and `tool_call_burst = 3800`.

The heavy search sets the tool-call rate, since a call's cost is the search behind it. The burst
is ten seconds of the rate for calls, and 120 of the batches `data load` sends for writes. A
smaller machine gives a caller a larger share of itself; re-measure on yours, and give a key that
needs more — an ingestion or service key — its own `limits`, as below. With authentication off,
the caller is the address, so behind a reverse proxy every caller shares the proxy's one
allowance: turn authentication on there, or raise the defaults. A container's published port is
the same case. Docker Desktop delivers every client from its gateway's address, and a Linux host
does that for clients on the host itself, so the Docker image's allowance is shared by all of
them; remote clients of a Linux host keep their own addresses.

#### `write_documents_per_minute` — metering the write surface

```toml
[security.limits]
write_documents_per_minute = 5000
write_burst = 20000
```

Writes are the expensive direction and the one that grows the disk, so a node that meters
search and not writes has metered the wrong half. This is the ceiling on sustained ingest from
one caller; `network.http.max_concurrent_requests` bounds how many requests are in flight at
one instant and says nothing about how many arrive in an hour.

- **Counted in documents, not requests.** A `_bulk` body may carry thousands, and charging it
  the single token a search costs would leave the budget bounding nothing that matters. The
  charge is what the request asks the node to index or remove: **1** for `PUT
  /api/{index}/document` and `DELETE /api/{index}/document`, the array length for
  `POST /api/{index}/_bulk` and `POST /api/{index}/_bulk/delete`, and one charge per
  batch of `[search] stream_batch_size` for `POST /api/{index}/document/stream`, however many
  batches a write takes.
- **A delete costs what a write costs.** It is a document through the writer, a commit and a
  merge — cheaper to send, not cheaper to serve.
- **Charged before any of the work happens**, so a refused request leaves the index untouched
  and there is nothing for the caller to reconcile. The streaming route is the one exception
  and cannot be otherwise: how many documents the body holds is not known until it has been
  read. When a stream runs out mid-file it stops, and answers `429` with the same summary the
  size limit gives — `items_written`, `lines_received`, `batches` and `retry_after_secs` — and
  `resume_from_line`: every line before it was written or is listed in `errors`, and the body
  from that line on was not written. The bundled client sends only that part again.
- **Set the burst above the sustained rate** more readily than on the read side. An import is
  one burst of many documents and then nothing; a burst equal to a minute's sustained rate
  refuses the second half of a file that a burst of twice that accepts whole.
- **Refusals carry `Retry-After`.** Every 429 from either meter does, and obeying it works —
  that is the bucket's contract, and it is pinned by a test.
- **It does not inherit `tool_calls_per_minute`.** An operator who metered tool calls chose a
  number for tool calls; charging their bulk imports against it on upgrade would be a release
  that broke ingest. Writes stay unmetered until this setting says otherwise.

`check-config` reports the state of both meters under the `rate` rule, and warns on a
non-`local` profile when either one is open.

#### Rates per key and per tenant

`[security.limits]` is the node's default, one rate for every caller. A key or a tenant sets its
own with `limits`, which takes the four rates above:

```toml
[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/sync"
role = "writer"
label = "sync"
limits = { write_documents_per_minute = 120000, write_burst = 20000 }

[security.tenants.acme]
limits = { tool_calls_per_minute = 600, write_documents_per_minute = 6000 }
```

- **A key's own rate replaces the default for that key**, above it for an ingestion key or
  below it for a shared public one. A meter the key leaves out keeps the default, and `0`
  lifts the meter for that key alone.
- **A tenant's rate is one bucket its keys share.** Every request of a tenant key is charged
  against its own bucket and the tenant's, both or neither, so a tenant cannot multiply its
  allowance by minting keys. A refusal names the longer of the two waits. A meter the tenant
  leaves out, or sets to `0`, has no shared bucket: each of its keys then has the whole default
  to itself, a key minted a moment ago included. Set a rate on any tenant that mints its own keys.
- **A key's rate lies within its tenant's**: neither unmetered nor faster, nor spending more at
  once. A key past it is refused at startup and by the API (`400`), and so is a tenant lowered
  below a rate one of its keys holds.
- **A burst is set with its rate**; a burst alone is refused. `0` is one minute's worth, as
  above.
- **Changed on reload, buckets kept.** Rates live with the keys, so a change through the API
  or a file holds from the next request, and what a caller has spent stays spent: a raised
  rate refills faster from there rather than handing out a full bucket.
- **Who sets them.** The provisioning service sets a tenant's, and any key's. A tenant's
  administrator divides its tenant's allowance among its keys: a rate it gives a key lies within
  the tenant's, or, for a meter the tenant leaves out, within the node's default (`403`
  otherwise).

#### `max_search_limit` — how much one search may ask for

The rate above is off by default; this one is not. There is no reading of "no ceiling" that is
a number, and without one the caller decides how many hits the node builds, merges and
serializes for a single request. It defaults to **10000**, which is where one request stops
being one request for this architecture: a search fans out across every shard of an index, and
each hit is a redb lookup, a merge entry and a serialized document.

- **Enforced on `POST /api/{index}/search` too**, though it lives with the MCP limits because
  that is the caller it was written for — an agent choosing its own limit. The HTTP surface can
  ask for exactly the same work, so a ceiling only one door honours is not a ceiling.
- **Advertised as well as enforced.** Both search tools render it as their `inputSchema`
  `maximum`, so a schema-driven client never constructs a call that will be refused — and a
  caller is never refused for exceeding a bound it was not shown.
- **Both doors are checked.** A `limit` argument above the ceiling is refused, and so is an
  inline `limit N` written into the query string, which reaches the search by a different route.
- **`search.default_search_limit` may not exceed it.** A search naming no limit is filled in
  with that default, so the pair would contradict each other; the node refuses to start rather
  than clamping, so the number an operator wrote is the number that runs.
- **`0` is refused**, not read as unlimited. A bound whose zero inverts its meaning is a trap;
  an operator who wants a high ceiling writes a high number.

#### `max_federated_indexes` — how wide one search may fan out

The other half of what one call may cost, and always in force for the same reasons
`max_search_limit` is. It defaults to **20**. Each name in a federated search is a full
scatter-gather across that index's shards, so the argument is a multiplier on everything the
call does — which is why the rate limiter charges a federated search per index named rather
than per call.

- **Advertised as well as enforced**, as the `maxItems` of `search_across_indexes`'s `indexes`
  array and in its description, so a schema-driven client never builds a call that will be
  refused.
- **It also caps what one call may be charged.** A list longer than this is refused when it is
  decoded, so charging for fan-out that cannot happen would let a malformed call empty a
  caller's budget.
- **A caller that wants the whole catalogue is asking a different question.** `list_indexes`
  answers it in one request.
- **`0` is refused**, not read as unlimited.

#### `max_array_limit` — how large one hit may be

`max_search_limit` bounds how many hits come back; this bounds how large each one is. A single
field of a threat-intelligence record can hold a few hundred thousand network addresses —
megabytes in one hit, and a page of such hits floods any client or agent context. Every array in
a hit keeps at most `array` elements: the first ones in stored order — or the ones the query
matched first, under `[search] match_elements_first` — at any depth, cut on the
shard that holds the document so the rest never cross the network. It defaults to **100000**,
past which a caller is asking for an export rather than a search.

- **The cap is on by default.** A search naming no `array` gets `[search] default_array_limit`,
  **1000** by default, and a hit that lost elements says so in `_truncated_arrays` — each
  shortened array by its path, with the length it had — so the default is never silent.
- **Enforced on every surface.** `POST /api/{index}/search`, the stream route and both MCP
  search tools, as an argument or as an inline `array N`. A value past the ceiling is refused
  with the two numbers named, not clamped; an operator who wants longer arrays raises this.
- **Advertised** as the `maximum` of each MCP search schema's `array`.
- **`search.default_array_limit` may not exceed it**, for the reason the search default may not
  exceed `max_search_limit`.
- **`0` is refused** here, not read as unlimited. A request's `array 0` is allowed: it returns
  every array empty with its length.
- **In a mixed-version cluster** a peer on an older build ignores the cap and sends whole
  arrays; the node answering the caller caps the merged page again, so the response is bounded
  either way — only the traffic from that peer is not.

#### `min_prefix_length` — how short a prefix query may be

`field:pre*` runs as a range over the field's term dictionary: every term starting with `pre` is
visited and its postings read. Tantivy caps its own phrase prefix (`"big bad wo"*`) at 50 terms
per segment, but puts no cap on a range, so the cost of a prefix is the number of distinct terms
it covers — a property of the field, not of the query. It defaults to **2**.

Measured on one shard of 10M documents, one distinct term per document (ROADMAP M8):

| Prefix length | Hash field (16 hex chars) | | Base36 id (10 chars) | | Text (20 words/doc) | |
|---|---:|---:|---:|---:|---:|---:|
| | terms | ms | terms | ms | terms | ms |
| 1 | 625,427 | **164.7** | 277,783 | **57.8** | 44,404 | 31.4 |
| 2 | 38,929 | 10.6 | 7,729 | 1.8 | 1,738 | 1.6 |
| 3 | 2,458 | 0.7 | 216 | 0.1 | 70 | 0.1 |
| 4 | 146 | 0.1 | 4 | 0.06 | 0 | 0.06 |

Each character divides the cost by the size of the field's alphabet, and the whole table scales
with the shard — the same measurement at 1M documents came in at roughly a tenth of these figures
(8–13×). Identifier
fields (hashes, UUIDs, URLs, emails) are where it bites: one character on a hash field holds a read
thread for 165 ms per shard, and a search fans out to every shard. On natural text a one-character
prefix costs about the same as searching its most common word, because the vocabulary is small.

- **A shorter prefix is not refused.** It is matched as the literal term, like any prefix the
  rewrite cannot expand, and reported in `_discarded_clauses`, so the rest of the query still runs.
  The MCP search tools refuse a search with a reported clause, as they do for every such note.
- **`0` expands every prefix**, and is accepted: unlike `max_search_limit`, nothing about "no
  floor" is incoherent, only expensive. Raise it to `3` where a shard's identifier fields hold
  hundreds of millions of values: at 160M hex values per shard, two characters costs what one
  does at 10M.
- **Characters, not bytes**, counted after the field's analyzer has run.

#### `max_default_fields` — how many fields an unqualified term searches

A term with no field in front of it — `alpha`, `"a phrase"` — is searched in every default field,
one clause per field, and every indexed text, string and JSON field is a default field. So the
cost of an unqualified query follows the width of the schema, which is whatever the tenant's
first documents or `PUT /_config` made it. It defaults to **64**; `0` searches every field.

Measured on one shard with the fields sharing a vocabulary — the worst case, as with log records
or a wide CSV of similar columns (ROADMAP M8):

| Default fields | 200k docs, 1 term | 200k docs, 5 terms | 1M docs, 1 term | 1M docs, 5 terms |
|---:|---:|---:|---:|---:|
| 5 | 0.08 ms | 0.8 ms | 0.44 ms | 3.3 ms |
| 32 | 1.5 ms | 24 ms | 6.0 ms | 120 ms |
| 64 | 5.7 ms | 97 ms | 26 ms | 513 ms |
| 100 | 12.6 ms | 232 ms | | |
| 200 | 54 ms | 1,067 ms | | |
| 400 | 229 ms | 5,211 ms | | |

The cost grows faster than the field count — about four times per doubling — and with the
shard. Where each field holds its own vocabulary the other fields are dictionary misses and even
400 cost 0.25 ms; a query naming its field is 0.01 ms at every width.

- **Past the cap a bare term is narrowed, not refused.** It searches the index's declared
  `default_fields` in their order, or else its fields **by name**, up to the cap. By name because
  every shard has to pick the same fields, and each shard's own field order is an accident of how
  its index was built. Each field's `default_search` in `GET /api/{index}/_config` says whether a
  bare term reaches it, and the index carries `default_fields_truncated: true` when the cap cut
  the set; `default_fields` appears only when declared.
  A search it narrowed carries `_narrowed_default_fields` naming the fields reached, and the MCP
  tools add a `_warning` — advisory, as for an approximate sort, never a refusal.
- **Choose the fields with `default_fields`** on the index, in `PUT /api/{index}/_config` or
  `PATCH /api/{index}/_schema` — no reindex; it applies to the next search. See
  [API Reference](API_REFERENCE.md#change-field-indexing-flags).
- **Query-time only.** No index is rebuilt and nothing on disk changes, so the cap applies to
  existing indexes the moment the node starts. Set it the same on every node of a cluster: shards
  on nodes with different caps would search different fields for one query. A declared list
  travels with the schema and avoids the question.
- **The number of words is not bounded here**, but by [`[search]
  max_query_clauses`](#search-configuration): a query of K words looks each up in up to 64 fields.
- **It also bounds `expand_unqualified_prefix`**, which expands a bare prefix across these same
  fields.

#### `expand_unqualified_prefix` — whether `pre*` needs a field

On by default. Tantivy's grammar has no unqualified prefix: on its own, a bare `pre*` has its
`*` dropped and matches the term `pre`. With this on, the node rewrites it into one prefix range
per text field an unqualified term searches, OR'd together — `qui*` becomes
`(body:[qui TO quj} OR title:[qui TO quj})` — so it finds what it looks like it should. Set it
`false` and a bare prefix matches the literal term again, reported in `_discarded_clauses`.

- **It costs one prefix per default field.** Every indexed text field is a default field, so on
  a wide index one bare prefix is that many ranges. `min_prefix_length` applies to each, which
  is what keeps any single one of them cheap; `max_default_fields` bounds how many there are,
  which is what let this default on.
- **Only unqualified prefixes.** `title:pre*` is rewritten as before; a prefix inside a field
  group — `title:(pre*)` — belongs to that field and is never sent to the others. It is still
  reported rather than expanded.
- **Text fields only.** A JSON field supports a range only as a fast column, so it is left out of
  the expansion.
- **Declined rather than guessed.** The node rewrites only when its reading of where the bare
  prefixes are agrees with tantivy's own parse of the query. If they ever disagree — an escape or
  nesting read differently — the query is left as written and each prefix is reported, rather
  than rewritten into something that matches differently without saying so.

#### `limits.max_response_bytes` — how large one response may be

Set under [`[limits]`](#size-and-memory-limits) rather than here, because it is a message size
and derives from one; it is documented alongside `max_search_limit` because the two bound the
same request from different directions.

`max_search_limit` bounds how many hits come back; nothing bounds how large they are. A search
well inside it can still be more bytes than this node carries in one message.

**Leave it unset.** It then derives from `limits.max_record_size_mb`, the single source of truth for
message size — the same place the HTTP body limit, the inter-node message size and the request
timeout come from. What a node accepts in one message is what it will send in one: with the
default 64 MB record size that is **128 MB**, and raising the record size for large documents
raises this with it rather than leaving searches over those documents trimmed by a bound nobody
moved. See [the derived limits table](#configuration-reference).

Past the ceiling the hits that do not fit are left out and the response says so: `_truncated:
true`, `_omitted_hits: N`, and a `_warning` naming the byte figure it hit and telling the caller
to narrow the query. The hits returned are the front of the same order, so the answer stays
usable as far as it goes — the point of the flag is that an agent which thinks it read
everything will report it as everything.

- Set it explicitly only to go **below** the message size, which is worth doing when the
  callers are agents whose context is smaller than what the node can send. To go above it,
  raise `limits.max_record_size_mb` and every limit moves together.
- `total_hits` still counts what matched; the `rows` (or `hits`) left are what came back.
- One hit always survives, even one larger than the whole allowance: a response trimmed to
  nothing is indistinguishable from a query that matched nothing.
- Applies to the MCP search tools, like `max_search_limit`, and for the same reason.
- An explicit `0` is refused — it would report every response as truncated rather than
  refusing any.
- **It bounds one result, not the packet.** The message adds a JSON-RPC envelope around it, so
  it runs slightly over the ceiling. Bounding the answer is the more useful of the two, and the
  difference is a small constant rather than a surprise.

### The audit trail (`[security.audit]`)

```toml
[security.audit]
enabled = false                            # off by default
file = "/var/log/cameodb/audit.jsonl"      # optional; without it the trail is memory-only
buffer_capacity = 2048                     # records kept for /_admin/audit
queue_capacity = 8192                      # hand-off depth to the writer thread
max_file_bytes = 104857600                 # rotate past 100 MiB
max_files = 5                              # audit.jsonl.1 … .5, oldest discarded
record_query_text = false                  # see the warning below
rollup_secs = 10                           # counted totals are flushed this long after the first
```

Authentication decides *who*, `allowed_indexes` decides *what*, `[security.limits]` decides
*how often*. None of them keeps a record. Without this section a node can tell you it turned
somebody away — refusals have always been logged — but not who legitimately read which index,
which is the question an incident actually asks.

**Detail for reads, totals for writes.** A knowledge base ingests far more than it retrieves,
so a record per write would bury the handful of reads worth looking at. Writes are folded
into a per-key, per-index count, flushed `rollup_secs` after the first write in it; reads keep a line
each:

```json
{"ts":"2026-08-09T14:22:31.118Z","event":"http","outcome":"allowed","key_id":"k_7f3a",
 "label":"analyst","role":"reader","peer":"10.0.4.19","method":"POST",
 "path":"/api/customers/search","index":"customers","status":200}
{"ts":"2026-08-09T14:22:40.000Z","event":"write_stats","key_id":"k_1c8e","label":"ingest",
 "role":"writer","index":"docs","ops":48213,"errors":2,"window_start":"2026-08-09T14:22:30.000Z"}
```

| `event` | What it is | Detail or total |
|---|---|---|
| `http` | One request through the API | Detail |
| `mcp_tool` | One MCP tool call — which tool, which index | Detail |
| `write_stats` | Writes by one key to one index in a window | Total |
| `public_stats` | Health checks, which are not an access to anyone's data | Total |
| `auth_denied_stats` | Refusals of callers who presented no key | Total |
| `gap` | Records lost to a full queue, and how many | — |

Refusals of a **valid** key always keep their own line: that is bounded by the credentials in
circulation, and "this key reached for an index it does not hold" is the shape of both a
misconfiguration and a compromised credential. Refusals of an *unidentified* caller are
counted instead, because their volume is chosen by whoever can reach the port — listing them
individually would hand a stranger a way to fill the disk.

`outcome` says whether the action happened. A request its key was allowed to make is still
`denied`, with the caller's `reason`, when `[security.limits]` refused it (`429`) or a tenant's
quota or scope did (`403`). A write refused for its rate is counted like any write, in a
`write_stats` total of its own with `outcome: "denied"`, so a key past its allowance shows as
one line beside the writes that landed rather than a line per refusal.

Points worth knowing:

- **Never on the request path.** Emitting is a timestamp and a non-blocking hand-off; the
  file writing, rotation and serialization happen on a dedicated thread. A slow disk cannot
  become a slow node.
- **Loss is admitted.** If the queue fills, the record is dropped, counted, and a `gap`
  record naming the number lost is written. `/_admin/audit` reports the running total, so an
  operator reading the trail can see the window is incomplete.
- **No key is ever written.** The `key_id` is a digest prefix minted for exactly this: it
  ties a line to a credential without the credential appearing. It names one key: the node
  refuses two keys under one `key_id`, and a key minted through the API is drawn again if its
  `key_id` is taken. There is no code path that can put a token in a record, and a test
  asserts it for accepted *and* rejected tokens.
- **`peer` is the socket address**, not `X-Forwarded-For`. That header is written by the
  client, so trusting it would let a caller choose what the trail says about them. Behind a
  proxy this records the proxy, which is at least true.
- **Reading the trail takes `node-admin`** and is itself recorded, refusals included.

> **`record_query_text` keeps data, not just metadata.** A search for a person's name records
> that name, so a trail turned on to answer "who read the customer index" starts accumulating
> the customers who were looked up. Off by default; when you turn it on, treat the audit file
> as sensitive as the index it describes. It covers `POST /api/{index}/search`, the streamed
> `POST /api/{index}/search/stream`, and MCP tool calls.

### Reading it back

```bash
curl -H "Authorization: Bearer $ADMIN_KEY" 'http://localhost:9480/_admin/audit?limit=200'
```

Answers `{enabled, dropped, count, records}` with the newest first, capped at 1000. The
endpoint needs `[network.http] admin_enabled = true`. It reads the in-memory ring, so it
works without a file sink — and dies with the process, which is what the file is for.

```bash
# Who read the payroll index?
jq -c 'select(.index=="payroll" and .outcome=="allowed")' /var/log/cameodb/audit.jsonl

# What did each key ingest?
jq -s 'map(select(.event=="write_stats")) | group_by(.label)
       | map({key: .[0].label, ops: map(.ops) | add})' /var/log/cameodb/audit.jsonl
```

Every record is also emitted as a `tracing` event on the target `cameodb::audit`, so a
deployment already shipping logs to a collector gets the trail without configuring a second
path — and can route or silence it independently of everything else the node says.

### Minting keys

```bash
# Print the key to stdout and the config stanza to stderr
cameodb keygen --role writer --label team-a --allowed-indexes docs,wiki

# Or write both files directly, never overwritten: the key 0600, the digest 0640 in the
# group of its directory (in /etc/cameodb/keys, the service's)
cameodb keygen --role reader --label agent \
  --key-out ~/.cameodb/agent.key \          # for the client's --api-key-file
  --hash-out /etc/cameodb/keys/agent         # for key_hash_file above
```

Keys are `cameo_v1_` followed by 43 base64url characters — 256 bits from the OS. Anything
else is rejected before it is hashed, so a passphrase or a UUID can never authenticate
regardless of what digest is configured. The digest is SHA-256 of the 43 characters after the
prefix, not of the whole key; the prefix is the format and version marker and is checked, not
hashed.

Up to 0.3.7 the digest covered the whole key, prefix included, and such a digest no longer
matches. The key itself is still good: replace its digest with the one this prints from the
key file — the digest only, never the key:

```bash
scripts/ops/key-digest.sh ~/.cameodb/agent.key    # sha256:<64 hex>
```

If the node runs as its own user, `chown` any `key_hash_file` to it: the file is read at
startup. CameoDB warns if a `key_hash_file` is writable by group or others — a digest is not
secret, but a writable one lets anyone mint themselves a role.

### Key and tenant files (`include`)

Keys and tenants can live in files of their own beside `cameodb.toml` — one per tenant, say —
named by `include` at the top of the main file:

```toml
include = ["keys.d/*.toml"]      # relative to this file's folder

[security]
enabled = true
```

```toml
# keys.d/acme.toml
[security.tenants.acme]
max_indexes = 20
allowed_indexes = ["acme-*"]

[[security.api_keys]]
key_hash = "sha256:…"
role = "writer"
label = "ingest@acme.com"
tenant = "acme"
```

A path is relative to the folder of the config file, not the working directory, so the same
line reads `/etc/cameodb/keys.d` under the Linux packages and `C:\ProgramData\CameoDB\keys.d`
under the MSI. `*` is accepted in the file name only; a wildcard may match nothing (an empty
folder is fine), never matches a name starting with a dot, and files are read in name order. A
literal path that does not exist, or a missing folder, refuses the config.

An included file **adds** keys and tenants and can do nothing else: `[[security.api_keys]]`,
`[security.tenants.<name>]` and the `[provisioning]` table a node-written file carries are
accepted, and any other setting — a port, the profile, `[security] enabled` — is refused,
naming the file. So is an unknown field on a key entry, which in the main file is only a
warning. Nothing overrides anything: a tenant defined in two files, or a key hash in two, is
refused naming both.

**A change to an included file reloads the key ring by itself.** The node watches the include
folders and runs the same reload SIGHUP does, a quarter of a second after the last change, on
every platform — on Windows, the only reload besides the endpoint. A file that does not load is
logged and the ring in use stays in use. Write a file to a temporary name starting with a dot
and rename it into place, so the watcher never reads it half-written.

### Keys managed through the node (`[security.managed_files]`)

With a `provisioner` key and this section, a provisioning service mints and revokes keys
through the node — `/_keys` for users and agents with no tenant, `/_tenants` for tenants and
their keys, `/_groups` for the groups their scopes name (see the API reference) — and the node
writes the files itself:

```toml
include = ["keys.d/*.toml"]

[security.managed_files]
dir = "keys.d"                   # relative to this file's folder
keys = "keys.toml"               # keys with no tenant, through /_keys
tenant = "{tenant}.toml"         # one file per tenant, through /_tenants; any name with {tenant}
groups = "groups.toml"           # groups of indexes, through /_groups
```

Name only what you use: `keys` alone is a deployment with no tenants, where each key is scoped
by its own `allowed_indexes` and nothing else; `tenant` alone manages tenants only. A name left
out turns its routes off — they answer `409` saying so.

Startup refuses a `dir` that does not exist, a section naming none of the files, a `tenant` name
without `{tenant}` exactly once, a name with a path separator, wildcard or leading dot, `keys`
and `groups` naming one file, and a layout no `include` pattern reads back — a file the node
writes and never loads would hold keys that silently never work.

**Groups through the node.** The `groups` file holds groups alone. A group still named by a key,
a tenant or another group cannot be deleted (`409`, naming them), and a group defined anywhere
but that file is listed and never changed. A provisioner bounded by `allowed_tenants` reaches no
group, since a group reaches keys of every tenant; one with its own `allowed_indexes` sees and
changes only groups lying wholly inside them, so a portal scoped `@catalog` cannot grow
`catalog`.

**Tenants and individuals on one node.** With both names set, companies are tenants and
individuals are keys with no tenant, side by side: their files, revisions and listings are
separate, and changing one never touches the other. A tenant's `allowed_indexes` bounds its own
keys and **reserves nothing** from anyone else — an individual key with no list, or one naming a
tenant's index, reaches it. That is how an index is shared (name it in the individual's list),
and it is why keeping companies and individuals apart is the provisioning service's job: list a
company's indexes in its tenant, give every individual a list, and leave tenant indexes out of
it unless they are meant to be shared.

A managed file carries a `[provisioning]` table — `revision`, `written_by` (the node's id) and
`written_at` — which is how the node tells its own files from yours. It never rewrites a file it
did not write, nor a tenant defined anywhere else, and a tenant whose file would be the `keys`
or `groups` file is refused. The files it writes are mode 0600, the service's alone. The packages create `keys.d` writable by the service; `keys/` and this file
stay read-only to it, so the operator's own keys — the `provisioner` key among them — are out of
the node's reach.

### OAuth for MCP clients (`[security.oauth]`)

Web and desktop MCP clients — ChatGPT, claude.ai, Claude Desktop — connect to a remote server by
its URL and sign in through OAuth; they have nowhere to put an `Authorization` header. With this
section the node is that sign-in: the user adds `https://<host>/mcp` to the client, a browser tab
opens on the node's approval page, and they paste the `cameo_v1_…` key they already hold. The
client gets a token; the key stays with the user.

```bash
# Once: the signing secret, the same file on every node of a cluster.
sudo cameodb keygen --oauth-secret-out /etc/cameodb/keys/oauth-signing
```

```toml
[security]
enabled = true                       # required: a token is issued against a key

[security.oauth]
enabled = true
issuer = "https://db.example.com"    # the URL clients reach the node at; https unless loopback
signing_key_file = "/etc/cameodb/keys/oauth-signing"
# access_token_ttl_secs = 3600       # default: one hour
# refresh_token_ttl_secs = 2592000   # default: 30 days without use, then the key again
# approval_max_age_secs = 7776000    # default: 90 days from the approval, refreshes included
```

**A token is its key, read only.** It is bound to the key's full digest and looked up in the live
key ring on every request, so revoking the key — `DELETE /_keys/{key_id}`, or removing its stanza
and reloading — ends every token minted from it at its next request, and a changed
`allowed_indexes` applies to the next call. Rate limits, the tenant budget, MCP session ownership
and the audit label are the key's. A token is accepted on `/mcp` alone, and grants `read` whatever
the key's role; REST callers keep using keys. Any key holding `read` can sign in.

**Nothing is stored.** Client registrations, codes and tokens are signed with the secret, so a
code issued by one node is redeemed on another and a restart forgets nothing. The cost: one grant
cannot be revoked apart from its key, and a refresh token stays valid to its expiry even after it
has been used, which OAuth 2.1 asks a public client's not to. What bounds it is
`approval_max_age_secs`: every token carries the time the user approved, and no refresh reaches
past that plus the maximum, so a leaked refresh token is worth that long at most. Then the user
pastes their key again. Replacing the secret signs every client out.

`issuer` is the external URL, scheme and host only: behind a proxy the node cannot learn it from a
request, and every URL a client is sent to, and the audience of every token, is built from it.
Startup refuses the section without `[security] enabled`, without `[mcp] enabled`, without an
issuer or a secret, with an `http` issuer that is not loopback (`localhost`, `127.0.0.1`, `[::1]`), or a secret file it cannot read.
The section is bound at startup; a reload names it under `not_applied`.

### Rotation

Keys are read at startup, and re-read on demand: `POST /_admin/keys/reload` (a `node-admin`
route, mounted with the rest of `/_admin/*`) re-resolves `[[security.api_keys]]` — and any
`key_hash_file` they name — and swaps the live key ring. SIGHUP does the same, for
`kill -HUP` and for a unit carrying `ExecReload=/bin/kill -HUP $MAINPID`.

Rotating is therefore:

1. `cameodb keygen` a replacement and add it as a second `[[security.api_keys]]` entry
2. Reload — the node now accepts both keys
3. Move clients across
4. Remove the old entry and reload again

A reload runs the same validation a boot does, so a file the node would refuse to start on
is refused, and the ring already in place keeps deciding requests — the reload reports the
error rather than adopting it. One state is refused outright: a reload that leaves no key
holding `node-admin`, or suspends or expires the last one still usable, which would make
`/_admin/*` unreachable until a restart. An admin key that ran out earlier does not hold up a
reload that changes something else. A request
already past the gate finishes on the entry it authenticated as; a revoked key fails its
next request.

What moves with a reload is `enabled`, the key list and the tenant quotas
(`[security.tenants.*]`), plus the `--api-key-hash` override, which is re-applied rather than
read from the file. A changed quota applies to the next mint and write, against the usage
already measured — the reading is kept, not reset. `limits`, `audit`, `oauth` and
`implicit_index_creation` do not move — they are bound at startup, and the reload response
names them under `not_applied` when the file changed them.

### TLS certificate renewal

With `[network.http.tls] enabled = true`, the certificate and key are read at startup and again on
SIGHUP — the signal that reloads the key ring — so a renewed certificate takes effect without a
restart. Point `cert_file` and `key_file` at the files the renewal tool rewrites, and have it send
the signal when it is done:

```bash
# certbot: /etc/letsencrypt/renewal-hooks/deploy/cameodb
cd /etc/letsencrypt/live/data.example.org
install -o root -g cameodb -m 644 fullchain.pem /etc/cameodb/certs/cert.pem
install -o root -g cameodb -m 640 privkey.pem   /etc/cameodb/certs/key.pem     # the service reads it by group
systemctl reload cameodb
```

The next handshake presents the new certificate; connections already open keep the one they began
with. The paths are the ones read at startup, so changing them in the file still needs a restart.
A reload that cannot read or parse the files is a warning in the log, and the certificate in use
stays in use, so a renewal that went wrong does not take the node's HTTPS down. The reload
checks nothing the startup does not: the node does not compare the new certificate with the
domain, and a key that does not match its certificate is refused.

## Environment Variables

These settings can be given by an environment variable, over what the file says. Each has a
command-line flag as well; `cameodb --help` lists them side by side.

A switch, given by a variable or a flag, takes `true`, `1`, `yes` or `on`, and `false`, `0`, `no` or
`off`. Any other value, an empty one included, stops the node at start.

### Node Configuration
- `CAMEODB_NODE_LABEL`: Node label

### Network Configuration
- `CAMEODB_HTTP_PORT`: HTTP port
- `CAMEODB_HTTP_BIND_ADDRESS`: HTTP bind address
- `CAMEODB_CLUSTER_ENABLED`: Enable/disable cluster (`true`/`false`)
- `CAMEODB_CLUSTER_PORT`: Cluster communication port
- `CAMEODB_CLUSTER_BIND_ADDRESS`: Cluster bind address
- `CAMEODB_CLUSTER_NAME`: Cluster name
- `CAMEODB_SEED_NODES`: Comma-separated list of seed nodes
- `CAMEODB_CLUSTER_NODES`: Comma-separated list of the cluster's expected members
- `CAMEODB_CLUSTER_PSK`, `CAMEODB_CLUSTER_PSK_FILE`: Cluster pre-shared key, or a file holding it
- `CAMEODB_CLUSTER_PING_INTERVAL_SECS`, `CAMEODB_CLUSTER_PING_TIMEOUT_SECS`: Liveness pings between nodes
- `CAMEODB_REQUEST_TIMEOUT_SECS`: HTTP request timeout
- `CAMEODB_MAX_CONCURRENT_REQUESTS`: Most HTTP requests in progress at once

### Security Configuration
- `CAMEODB_SECURITY_ENABLED`: Enforce authentication (`true`/`false`)
- `CAMEODB_API_KEY_HASH`: A single key digest, for a node configured entirely from the environment
- `CAMEODB_API_KEY_ROLE`: The role for `CAMEODB_API_KEY_HASH` (required with it)
- `CAMEODB_PROFILE`: Security profile (`local`/`internal`/`external`)

There is deliberately no `CAMEODB_API_KEY` on the server: a node never needs a key in the
clear, only digests. That variable is read by the **client**.

### Storage Configuration
- `CAMEODB_DATA_PATHS`: Data paths, separated as in `PATH`: `:`, or `;` on Windows
- `CAMEODB_STORAGE_WAL_SYNC`: Flush every write to disk before it is answered (`true`/`false`)
- `CAMEODB_STORAGE_QUICK_REPAIR`: Record what a fast restart after a crash needs (`true`/`false`)
- `CAMEODB_STORAGE_DOCUMENT_COMPRESSION`: `lz4` or `zstd`, for documents written from now on
- `CAMEODB_STORAGE_DEFAULT_BATCH_SIZE`: The base of the commit count

### Logging
- `CAMEODB_LOG_DIR`: Directory for a daily log file
- `CAMEODB_LOG_LEVEL`: What is logged, as a `RUST_LOG` filter

### Limits
- `CAMEODB_MAX_RECORD_SIZE_MB`: Largest single record; the other message sizes derive from it
- `CAMEODB_MAX_BODY_SIZE_MB`: HTTP body ceiling, overriding the derived one
- `CAMEODB_TOTAL_MEMORY_LIMIT_MB`: The node's memory budget
- `CAMEODB_MAX_OPEN_INDEXES`: Indexes held open at once

### MCP
- `CAMEODB_MAX_INDEX_DESCRIPTION_CHARS`: Longest description an index may be given, in characters
- `CAMEODB_MAX_FIELD_DESCRIPTION_CHARS`: Longest description a field may be given, in characters

### Search Configuration
- `CAMEODB_INDEXER_MEMORY_MIN_MB`: Minimum indexer memory
- `CAMEODB_INDEXER_MEMORY_MAX_MB`: Maximum indexer memory
- `CAMEODB_MEMORY_PRESSURE_THRESHOLD_PERCENT`: The share of the memory budget the document cache is sized from
- `CAMEODB_DEFAULT_SEARCH_LIMIT`: Default search result limit
- `CAMEODB_DEFAULT_ARRAY_LIMIT`: Elements kept of each array in a hit when a search names no `array`
- `CAMEODB_MATCH_ELEMENTS_FIRST`: Whether a cut array leads with the elements the query matched (`false` keeps its head)
- `CAMEODB_DELETE_MAX_DOCS`: Most documents a delete by query removes without `confirm`
- `CAMEODB_COMMIT_INTERVAL_MS`: Longest a write waits to become searchable while writes keep arriving
- `CAMEODB_SUPERVISOR_TIMEOUT_SECS`: Seconds after an index's last write before it is committed anyway
- `CAMEODB_RECLAIM_DELETED_RATIO`: Deleted share past which a segment is rewritten on its own
- `CAMEODB_GREP_MAX_CANDIDATES`: Most candidates a grep verifies on one shard

## Multi-Disk Setup

For high-throughput deployments with multiple storage devices:

### Generate Multi-Disk Configuration

```bash
./scripts/setup/config-manager.sh multi-disk
```

### Manual Configuration

```toml
[node]
label = "cameodb-multi-disk"

[network.http]
port = 9480
# Loopback, so this example needs no `profile` — it is about `data_paths` below.
# For a node reachable from other hosts, see the production example at the end of
# this document: a non-loopback bind needs a declared profile, and the posture
# that goes with it.
bind_address = "127.0.0.1"

[storage]
data_paths = [
  "/mnt/nvme1/cameodb",
  "/mnt/nvme2/cameodb", 
  "/mnt/ssd1/cameodb",
  "/mnt/ssd2/cameodb"
]
max_shards_per_node = 50

[limits]
total_memory_limit_mb = 4096

[search]
indexer_memory_max_mb = 512
# Sized for a host with at least this many cores — see "Sizing the read pool" below.
# Exceeding the core count costs the write path more than it gains the read path.
search_threads = 16
```

### Benefits

- **Parallel I/O**: Distribute shards across multiple disks
- **A failed disk takes its own shards only**: the others go on serving, and answers say which shards are missing. There is no second copy: the failed disk's documents come back from a backup
- **Performance**: Increased throughput and reduced latency

## Performance Tuning

### High-Performance Configuration

```bash
./scripts/setup/config-manager.sh performance
```

### Key Performance Parameters

#### Memory Configuration

```toml
[limits]
total_memory_limit_mb = 8192

[search]
# Higher memory allocation for better write performance
indexer_memory_min_mb = 64
indexer_memory_max_mb = 1024

# A larger share of the budget for the document cache
memory_pressure_threshold_percent = 90
# Assumes >= 16 cores. This is a ceiling on concurrent searches, not a throughput dial:
# past the core count it buys queueing in the kernel instead of queueing in the pool, and
# the write path pays for it. See "Sizing the read pool".
search_threads = 16
```

#### Storage Optimization

```toml
[storage]
# Disable fsync for maximum write speed. Only for data you can reload from elsewhere:
# a crash loses the writes since the last index commit.
#
# Measure before accepting this trade. On write-only bulk ingest it made no measurable
# difference at saturation (370,932 docs/s with fsync on against 365,382 with it off), so
# the durability is usually free. It earns its keep only under mixed read/write load, where
# a durable commit competes with segment reads for IO.
wal_sync = false
```

### Write throughput: what actually moves it

Measured 2026-09-25 on a 15-core M5 Pro, release build, single node, bulk ingest, harness
co-located. Single runs — read the shapes, not the third digit — but the shapes held across
every sweep, and the reversals below were each reproduced.

**The short version: send few large batches, not many small ones.** That one change is worth
more than every setting in this section combined.

| What you change | Effect on ingest |
|---|---|
| Batch size 500 → 20,000 | **~11x** |
| Concurrency, up to the knee | ~2x |
| Concurrency, past the knee | nothing, and latency grows |
| `num_shards_init` 1 → 4 | ~1.4x |
| `num_shards_init` 4 → 8 | **−36%** |
| `wal_sync = false` on bulk ingest | nothing measurable |
| `indexer_num_threads` 1 → 4 | nothing measurable |

#### Batch size and concurrency are one dial, not two

What the node responds to is **documents in flight** — batch size multiplied by concurrent
requests. The plateau is around 400,000 of them, at roughly 320,000–370,000 documents/second.
Past that, offering more work buys latency and nothing else.

| Concurrency | Batch | Docs in flight | Docs/sec | p50 |
|---|---|---|---|---|
| 16 | 500 | 8k | 25,000 | 324ms |
| 64 | 2,000 | 128k | 158,000 | 725ms |
| 32 | 10,000 | 320k | 265,000 | 1.0s |
| **8** | **50,000** | 400k | **321,000** | **1.1s** |
| **32** | **20,000** | 640k | **324,000** | 1.5s |
| 32 | 50,000 | 1.6M | 234,000 | 4.9s |

Two rows are worth dwelling on. **The last one is slower than the ones above it** and has five
times the latency — over-feeding the node costs throughput, it does not merely fail to add any.
And the `8 x 50,000` row reaches the plateau with **a third of the latency** of `32 x 20,000`.
Given a choice, prefer fewer connections sending larger batches: same ceiling, far better tail.

So the knee moves with batch size, and a single "recommended concurrency" would be wrong at
least half the time:

- at batch 500, more concurrency helps up to about 64
- at batch 20,000, concurrency 32 already beats 64
- at batch 50,000, concurrency 8 beats both

**If you tune one thing, raise the batch size and leave concurrency low.**

#### Shard count: the default of 4 is the right default

Measured at a load point that saturates, not at an idle one — this matters, see the warning
below.

| `num_shards_init` | Docs/sec |
|---|---|
| 1 | 122,000 |
| 2 | 163,000 |
| **4 (default)** | **172,000** |
| 8 | 110,000 |

Sharding pays to about four and then reverses. A bulk request fans out to *every* shard and
waits for the slowest, so each added shard buys parallelism and pays a tail-latency tax on every
request; past four the tax wins. Raise `num_shards_init` for data volume and parallel recovery
if you need to — not for write throughput. The setting only acts when the node first creates its
data: an existing node keeps the shards it has (see `num_shards_init` above), so measuring
another count means starting from empty data paths.

#### What does not help

- **`wal_sync = false` on bulk ingest.** Measured at saturation: 370,932 docs/sec with fsync on
  against 365,382 with it off, and a repeat pair of 357,220 and 358,223 — no difference outside
  run-to-run noise. **You do not need to trade durability for bulk ingest speed.** (This is
  specific to write-only bulk load. Under *mixed* read and write load a durable commit is
  genuinely expensive — see "What mixed read/write load costs" above, where turning it off does
  recover throughput.)
- **`indexer_num_threads`.** 1, 2 and 4 measured within noise of each other on bulk ingest.
- **More cores.** See below.

#### Do not size this node by CPU

**CPU peaked at 3.9 of 15 cores — 26% — at the 324,000 docs/sec plateau**, and sat at 0.6–0.8
cores for every configuration below it. The write path is bound by latency and serialization,
not by processor time: one writer thread per shard, a reply round-trip per slice, coalescing in
between.

The practical consequences:

- A node that looks idle in `top` while ingest feels slow is **not** under-provisioned. Look at
  batch size first.
- Adding cores will not raise ingest throughput. Adding *offered load*, in the shape above, will.
- Capacity-plan ingest from documents/second and documents in flight, not from CPU headroom.

**Remeasured 2026-09-26, after commits moved to a clock** (`commit_interval_ms`, ROADMAP F9). Much
of what the tables above attribute to batch size was the commit: at the old count of 1,000
operations a small-batch load committed on nearly every request, and a stack profile showed the
shard writers waiting on the indexer 41% of the time. With the interval, 500-document batches at
concurrency 16 do **130,000 docs/s** where the table shows 25,000, and 5,000-document batches at 32
do 328,000. Larger batches still help, by far less. And the idle CPU is not contention: with
`wal_sync = false` single writes reach 65,000/s on 9.5 cores. On macOS a durable sync is a
full-device flush, which is what bounds durable single writes there; measure on the platform you
deploy to.

#### Measure before you tune

```bash
# The knee, found in one pass
cameodb-bench --url http://localhost:9480 --index yours \
  --mode bulk --batch-size 20000 --concurrency 32 --duration 30
```

Then read `GET /_admin/workers`. `in_flight` against `in_flight_capacity` says whether the pool
is the bottleneck, `jobs_completed` over the run is this node's real service rate, and
`jobs_dropped` must be `0` — see
[Worker Pool](API_REFERENCE.md#worker-pool) for what each counter means.

> **A warning that cost us a wrong answer.** The shard table above was first measured at
> concurrency 16 / batch 500 and appeared to show that *one shard beats four*. That was an
> artefact of offering too little load: at a point that actually saturates, four beats one by
> 41%. **A scaling comparison taken below the knee measures your load generator, not the node.**
> Find the knee first, then compare configurations at it.

### Performance vs Durability Trade-offs

| Setting | Performance | Durability | Note |
|---------|-------------|------------|------|
| `wal_sync = false` | ⬆️ High | ⬇️ Low | A crash loses the writes since the last index commit — at most `commit_interval_ms` of them — see below |
| `quick_repair = false` | ⬆️ Single writes on a flush-bound disk | ➡️ Same | A restart after a crash repairs each shard's whole redb file before it opens — see below |
| `indexer_memory_max_mb = 1024` | ⬆️ High | ➡️ Same | Uses more RAM |
| `memory_pressure_threshold_percent = 90` | ⬆️ High | ➡️ Same | Higher memory usage |

#### What `wal_sync = false` actually costs

Crash recovery rests on redb being the authority: the Tantivy index is derived from it, so
startup replays whatever redb has that Tantivy does not. `wal_sync = false` sets redb's
durability to `None` for document writes: a write is acknowledged once it is committed in
memory, and reaches disk with the next durable commit. A process kill loses every write since
that commit — acknowledged writes, gone from the document store and the search index alike.

How many: every index commit — every `commit_interval_ms` (2 s by default) under load, and the
idle commit after a burst — is preceded by a durable redb commit, so the loss is bounded by
the commit interval. A write that teaches the schema a new field commits durably whatever this
says.

That barrier is also what keeps the two engines agreeing. Before 0.3.7 the index commit had no
durable redb commit ahead of it, so a kill could keep documents in the search index whose rows
the store had lost — matches with no document behind them, which replay, only
ever going forward, could not repair. It costs one flush per index commit instead of one per
write, which is the whole of what `wal_sync = false` buys.

Use it for bulk-loading data you can replay from an external source, and turn it back on before
the node holds anything you cannot regenerate.

#### What `document_compression` decides

Every document is stored compressed, against a 64 KB dictionary of its index's own first
documents; this picks the method a node compresses with when it writes one. There is no "off": a
row that would not shrink is stored as written either way.

| | `"lz4"` (default) | `"zstd"` |
|---|---|---|
| Stored rows, prose of 2.7 KB a document | 61.0% of the bytes as written | 45.0% |
| Stored rows, short text records of 1.7 KB | 29.6% | 25.2% |
| Stored rows, generated documents of 1.8 KB | 13.2% | 12.0% |
| To compress a row, one thread | 4.5–9.0 µs | 2.3–9.0 µs |
| To decompress a row | 0.3–1.3 µs | 1.1–4.2 µs |
| Memory per index per shard, beside the dictionary | none | 110 KB, once the index has a zstd write |

Measured on one shard of a development node, on rows that did not fill the dictionary
(`cargo run --release -p storage --example doc_compression_cost -- <copy of a store.redb>`
measures your own). zstd runs at level 1 and gains most where LZ4 gains least, on long running
text. A page of ten hits decompresses ten rows, so the difference on a search is 10–30 µs.

**It decides writes only.** A row records how it was compressed, so a node reads LZ4 and zstd
rows whatever it is set to, and one index can hold both. Changing the setting takes a restart
and re-encodes nothing: documents written afterwards use the new method, and the rest stay as
they are until written again. `cameodb compact --rewrite`, with the node stopped, recompresses
every document with the method the config names — the way to convert a whole data directory, in
either direction.

**It is per node.** Nodes of a cluster may differ; nothing about it crosses the wire. Set it
the same everywhere unless you are comparing.

**Versions.** 0.3.10 is the first version that compresses documents and the first that reads
either kind, so the choice adds nothing to the upgrade: 0.3.9 can read neither.

Also `--storage-document-compression <lz4|zstd>` and `CAMEODB_STORAGE_DOCUMENT_COMPRESSION`.

#### What `quick_repair` decides

How long a node takes to start after it was killed rather than shut down — a crash, an OOM
kill, a `SIGKILL`, a power loss. It changes nothing about what survives: durability is
`wal_sync`'s, and a clean shutdown needs no repair either way.

redb marks its file while it is open and clears the mark on a clean close. Found still marked,
it either loads the allocator state the last commit recorded, or — when that commit recorded
none — repairs the file: up to three passes over every page, verifying checksums and rebuilding
the allocator, before the shard can open. That costs time in proportion to the data the shard
holds, not to the writes that were in flight, and at most `max(2, cores / 2)` shards open at
once. With `quick_repair = true` every commit records the state, and the reopen takes
milliseconds at any size.

Measured on Apple M5 Pro, file already in the page cache: a 1 GB shard took 0.4–0.7 s to repair
against 5–8 ms to open cleanly, and a 4 GB file 1.57 s against 7 ms with `quick_repair`. A
repair read from disk, at hundreds of gigabytes per shard, takes minutes per shard.

The cost is on the write side: each durable commit is two-phase, flushes twice, and records the
allocator state. Measured through the node with `cameodb-bench` and `wal_sync = true`, the same
build with the setting off and on, on macOS (4 shards, three interleaved runs each):

| Workload | `quick_repair = false` | `quick_repair = true` |
|---|---|---|
| Bulk, 500 documents per request, 4 concurrent | 48–61k docs/s | 34–41k docs/s |
| Single writes, 16 concurrent | 578–1,003/s | 405–767/s |

About 30% fewer durable writes, both ways. macOS is the expensive case — `F_FULLFSYNC` flushes
the whole device on every sync — so a Linux host with a fast disk should pay less; measure it on
your hardware with `cameodb-bench` if write throughput is what the node is for. With
`wal_sync = false` most commits do not flush, and the cost is smaller.

A repair is printed on the console whatever the log level — `Repairing <file> (<size> MB): it
was not closed cleanly` as it starts, `Repaired <file> in <time>` as it ends — so a slow start
after a crash is visible. The log has the same at `warn`, with progress at `info`. The
first restart after turning `quick_repair` on can still repair once, if the crash came before
any commit that recorded the state.

## Production Deployment

### Recommended Production Configuration

```toml
[node]
label = "cameo-prod-01"
# Required for a non-loopback bind. "external" is the strictest: TLS, authentication and
# admin endpoints off are all enforced, and the node refuses to start without them.
profile = "external"

[network.http]
port = 9480
bind_address = "0.0.0.0"
request_timeout_secs = 60
cors_allowed_origins = []  # "*" is rejected by internal and external
admin_enabled = false      # required off by the external profile

[network.http.tls]
enabled = true
cert_file = "/etc/cameodb/certs/cert.pem"
key_file = "/etc/cameodb/certs/key.pem"

[security]
enabled = true

[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/ops"   # cameodb keygen --role admin --hash-out …
role = "admin"
label = "ops"

[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/ingest"
role = "writer"
label = "ingest"

[storage]
data_paths = ["/data/cameodb"]  # Dedicated data volume
wal_sync = true  # Enable for durability
default_batch_size = 1000
max_shards_per_node = 20
writer_core_affinity = true
shard_affine_dispatch = false   # measured a regression; see "CPU affinity" above
worker_core_affinity = false    # ditto

[limits]
max_body_size_mb = 50
total_memory_limit_mb = 2048

[search]
indexer_memory_min_mb = 64
indexer_memory_max_mb = 512
memory_pressure_threshold_percent = 80
# search_threads is left at its default: the cores available to the process
default_search_limit = 10

[network.cluster]
enabled = true
cluster_port = 9580
cluster_name = "cameodb-production"
seed_nodes = ["10.0.1.5:9580", "10.0.1.6:9580"]
# Required by internal and external whenever the cluster is enabled: without it, anyone who
# can reach the cluster port can join the swarm. Generate with `openssl rand -hex 32`.
psk_file = "/etc/cameodb/cluster.psk"
```

Verify it before the service starts — this config refuses to boot if any of the above is
missing or inconsistent:

```bash
cameodb check-config -c /etc/cameodb/cameodb.toml
```

### System Requirements

| Component | Minimum | Recommended | High-Performance |
|-----------|---------|-------------|------------------|
| **CPU** | 2 cores | 4-8 cores | 16+ cores |
| **RAM** | 2GB | 8GB | 32GB+ |
| **Storage** | 10GB SSD | 100GB NVMe | Multiple NVMe drives |
| **Network** | 100Mbps | 1Gbps | 10Gbps+ |

### Monitoring

Monitor these key metrics:

- **Memory**: the process against `limits.total_memory_limit_mb`; `GET /_admin/memory` breaks it down
- **Free disk space** on every data path, from the host: the node does not watch it
- **Health**: `GET /_cluster/health` names peers that are away, damaged indexes and writers that stopped
- **Load**: `GET /_admin/workers` has the queues, what was refused, and the time operations took

## Troubleshooting

### Common Issues

#### 1. The node uses too much memory

The budget is `limits.total_memory_limit_mb`, and three things are paid from it: the document cache,
the writers of the open indexes, and the bodies of requests in progress. Lower `max_open_indexes` or
`[network.http] max_concurrent_requests`, or raise the budget; `cameodb check-config` warns when the
request bodies alone can pass it. See [Size and memory limits](#size-and-memory-limits).

#### 2. The disk is full

Writes fail until there is room. Deleted documents give their space back in two steps: a merge
(`POST /_admin/index/{index}/merge`, or `reclaim_deleted_ratio`) for the search index, and
`cameodb compact`, with the node stopped, for the stored documents. Another data path helps new nodes
only: the shards a node has stay where they are.

#### 3. Configuration Validation

```bash
# Check a configuration as the node would, without starting it
cameodb check-config -c cameodb.toml
```

#### 4. Performance Issues

**Slow Writes**:
- Send larger batches; see [Write throughput](#write-throughput-what-actually-moves-it)
- Use storage that flushes faster: single durable writes wait for the disk

**Slow Searches**:
- Check that `search_threads` is not set below the core count
- Add more RAM for caching
- Check `warm_shards` vs `shard_count` in `/_indexes` — if it is short, first queries are
  still paying cold-start costs while background warmup catches up

### Debug Configuration Loading

Set environment variable to see configuration details:

```bash
RUST_LOG=debug cargo run --release --bin cameodb
```

## Configuration Templates

### Development

```bash
./scripts/setup/config-manager.sh minimal
```

### Production

```bash
cameodb generate-config --profile external > cameodb.toml   # or internal
# Make the files listed at its top, then edit data_paths and the memory limits
```

### High-Performance

```bash
./scripts/setup/config-manager.sh performance
# Review durability trade-offs
```

### Multi-Disk

```bash
./scripts/setup/config-manager.sh multi-disk
# Customize mount points
```

The last three listen on this machine only. For a node other hosts reach, set `profile` and
`bind_address` and add what the profile requires, as `generate-config --profile` writes it.

---

For more configuration examples and advanced scenarios, see the [scripts/setup/config-manager.sh](../scripts/setup/config-manager.sh) tool.
