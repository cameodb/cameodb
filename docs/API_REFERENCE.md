# 📡 HTTP API Reference

CameoDB provides a comprehensive REST API for document management, search, and system administration.

### 🔐 Authentication

Authentication is **off by default**. With `[security] enabled = true`
([configuration](CONFIGURATION.md#authentication-security)), every route below except the
health check — and the [OAuth endpoints](#-oauth-for-mcp-clients), when they are on — requires a
key:

```bash
curl -H "Authorization: Bearer cameo_v1_…" http://localhost:9480/_indexes
```

The header is the only accepted place for a key — a query parameter is not a credential and is
refused. Refusals are:

| Status | Meaning |
|--------|---------|
| `401 Unauthorized` | No key, a key this node does not know, or a key past its `expires_at`. Carries `WWW-Authenticate: Bearer realm="cameodb"`, with `error="invalid_token"` when a key or token was presented and refused, and on the MCP routes of a node with [OAuth](#-oauth-for-mcp-clients) on, `resource_metadata="<issuer>/.well-known/oauth-protected-resource/mcp"` |
| `403 Forbidden` | Authenticated, but the role, `allowed_indexes` or `index_overrides` do not cover this request — or the request would take the index owner's tenant past a quota ([Tenant quotas](CONFIGURATION.md#tenant-quotas-securitytenants)) — or the key, or its tenant, is suspended (`disabled`) |

Every refusal is a JSON object, and `error` is the one key all of them have. Refused for the key itself, it is
`{"error": "Unauthorized" | "Forbidden", "message": …}`, with the reason in `message`; any other `4xx` is
`{"error": reason, "details": reason}`, with a `code` where a program has to tell cases apart, and a `5xx` has
`error` alone. A body that is not JSON, or not what the route takes, is a `400`, one sent without
`Content-Type: application/json` a `415`, and one over the size limit a `413`. An unknown path answers `401` without a key and
`404` with one, so path probing tells an unauthenticated caller nothing.

With authentication off, a node refuses what only a web page would send: `421 Misdirected Request`
for a `Host` it does not answer to, and `403` for a change carrying another site's `Origin`. See
[Web pages and a node without keys](CONFIGURATION.md#web-pages-and-a-node-without-keys).

#### Capability required per endpoint

| Method | Path | Capability |
|--------|------|-----------|
| `GET` | `/_cluster/health` | none (public) |
| `POST` | `/api/{index}/search` | `read` |
| `POST` | `/api/{index}/search/stream` | `read` |
| `GET` | `/api/{index}/_config` | `read` |
| `GET` | `/_indexes` | `read` |
| `GET` | `/_cluster/_indexes` | `read` |
| `PUT` | `/api/{index}/document` | `write` |
| `DELETE` | `/api/{index}/document` | `write` |
| `POST` | `/api/{index}/document/stream` | `write` |
| `POST` | `/api/{index}/_bulk` | `write` |
| `POST` | `/api/{index}/_bulk/delete` | `write` |
| `POST` | `/api/{index}/delete` | `write` |
| `PUT` | `/api/{index}/_config` | `index-admin` |
| `PATCH` | `/api/{index}/_schema` | `index-admin` |
| `DELETE` | `/api/{index}` | `index-admin` |
| `GET` | `/_admin/memory` | `node-admin` |
| `POST` | `/_admin/memory/purge` | `node-admin` |
| `GET` | `/_admin/workers` | `node-admin` |
| `GET` | `/_admin/audit` | `node-admin` |
| `POST` | `/_admin/keys/reload` | `node-admin` |
| `POST` | `/_admin/index/{index}/commit` | `node-admin` |
| `POST` | `/_admin/index/{index}/merge` | `node-admin` |
| `POST` | `/_admin/index/{index}/evict-writer` | `node-admin` |
| `GET` `PUT` `DELETE` | `/_mcp/texts`, `/_mcp/texts/{name}` | `node-admin` |
| `GET` `PUT` `DELETE` | `/_mcp/shapes`, `/_mcp/shapes/{index}` | `node-admin` |
| `GET` `PUT` `DELETE` | `/_studio/files` | `node-admin`, with [Studio](#-studios-files) on |
| `GET` `POST` `PATCH` `DELETE` | `/_keys`, `/_keys/{key_id}` | `key-manage` |
| `GET` `PUT` `DELETE` | `/_tenants`, `/_tenants/{tenant}` | `key-manage` |
| `POST` `PATCH` `DELETE` | `/_tenants/{tenant}/keys`, `/_tenants/{tenant}/keys/{key_id}` | `key-manage` |
| `PUT` `DELETE` | `/_tenants/{tenant}/indexes/{index}` | `key-manage`, on the index |
| `GET` `PUT` `DELETE` | `/_groups`, `/_groups/{group}` | `key-manage` |
| `POST` `GET` `DELETE` | `/mcp` | `read` at the endpoint, then per tool |
| `GET` `POST` | `/mcp/sse` | `read` at the endpoint, then per tool |
| `POST` | `/mcp/messages` | `read` at the endpoint, then per tool |
| `GET` | `/`, `/studio`, `/studio/`, `/studio/{file}` | none (public), with [Studio](CONFIGURATION.md#studio-studio) on: a page and its files, no data |
| `GET` | `/console`, `/console/`, `/console/{file}` | none (public), with the [Console](CONFIGURATION.md#console-console) on: a page and its files, no data. `/` leads here with Studio off |
| `GET` | `/.well-known/oauth-protected-resource`, `…/mcp`, `/.well-known/oauth-authorization-server` | none (public), with [OAuth](#-oauth-for-mcp-clients) on |
| `POST` | `/oauth/register`, `/oauth/token` | none (public), with OAuth on |
| `GET` `POST` | `/oauth/authorize` | none (public) — the page takes a key, with OAuth on |

Roles bundle these: `admin` holds all five, `maintainer` holds `read`, `write` and
`index-admin`, `writer` holds `read` and `write`, `reader` holds `read`, and `provisioner` holds
`key-manage` alone. Every `index-admin` route names an `{index}`, so a maintainer's scope bounds
the indexes it may declare, change and drop. Where a path contains `{index}`, a key restricted with `allowed_indexes` is refused
unless that index is in its list.

A `write` call on an index that does not exist creates it — the documents are sampled into a
schema — so `write` includes minting indexes unless the node sets
`security.implicit_index_creation = false` (see
[Configuration](CONFIGURATION.md#authentication-security)). With that off, such a write is
refused `400` and the index has to be created explicitly with `PUT /api/{index}/_config`.

An index name starts with an ASCII letter or a digit and holds ASCII letters, digits, `_`, `-` and `.`, up to
255 characters and never `..`. One `_`
before such a name makes it a **system index**, such as `_notes`: every route takes it as any
index, but it is created only with `PUT /api/_notes/_config`, and a key reaches it and sees it
listed only when `allowed_indexes` names it (`403` otherwise; see
[Configuration](CONFIGURATION.md#authentication-security)). In a cluster, declare one once every
node runs 0.4.

**Health is the one public data-plane route, and its body depends on who is asking.** (The files
of Studio and the Console and the OAuth endpoints are public too, when they are on; they answer the same to everyone.) An anonymous
caller gets liveness only; presenting any valid key returns the full body, and so does a node with
authentication off, to everyone:

```bash
# anonymous
{"status":"green"}

# with a key
{"status":"green","node_id":"…","active_shards":4,"cluster_enabled":false,…}
```

Node identity and cluster shape are free reconnaissance for anyone who can reach the port, and
a load balancer needs neither.

**Listings are filtered, not refused.** `/_indexes` and `/_cluster/_indexes` return only the
indexes the key may see, with `total_indexes` adjusted to match — a count over a shorter list
would itself disclose how many were withheld.

### 🔓 OAuth for MCP clients

With [`[security.oauth]`](CONFIGURATION.md#oauth-for-mcp-clients-securityoauth) on, the node is
the OAuth 2.1 authorization server for its own `/mcp`, as the MCP authorization specification
describes. A client given only the URL `https://<host>/mcp` runs the flow itself; nothing here is
called by hand. Every route below is mounted only when the section is on.

| Method | Path | Standard | |
|--------|------|----------|---|
| `GET` | `/.well-known/oauth-protected-resource/mcp` (and without `/mcp`) | RFC 9728 | `resource` (`<issuer>/mcp`), `authorization_servers`, `scopes_supported: ["read"]` |
| `GET` | `/.well-known/oauth-authorization-server` | RFC 8414 | The endpoints below; `code` with PKCE `S256` only; grants `authorization_code` and `refresh_token` |
| `POST` | `/oauth/register` | RFC 7591 | JSON: `redirect_uris` (required, printable ASCII, no fragment: `https` with no userinfo, `http` to `localhost`, `127.0.0.1` or `[::1]` on any port, or a private-use scheme such as `com.example.app:/cb`), `client_name` (invisible and bidi-control characters removed), `token_endpoint_auth_method` (`none`, `client_secret_post`, `client_secret_basic`). `201` with `client_id`, and `client_secret` when one was asked for |
| `GET` | `/oauth/authorize` | RFC 6749, 7636, 8707, 9207 | The approval page. `response_type=code`, `client_id`, `redirect_uri`, `code_challenge` with `code_challenge_method=S256`, `state`, `resource` (this node's `/mcp` if given) |
| `POST` | `/oauth/authorize` | | The page's form: the user's key and `approve` or `deny`. Answers `303` to the client's `redirect_uri` with `code`, `state` and `iss`, or `error=access_denied` |
| `POST` | `/oauth/token` | RFC 6749 | Form-encoded. `grant_type=authorization_code` with `code`, `redirect_uri`, `code_verifier`, `client_id`; or `grant_type=refresh_token` with `refresh_token`, `client_id`. A
client registered with a secret sends `client_secret` too, or both in `Authorization: Basic`. Answers `access_token` (`cameo_at1_…`), `token_type: "Bearer"`, `expires_in`, `refresh_token` (rotated on each use), `scope: "read"` |

**The token.** `Authorization: Bearer cameo_at1_…` on `/mcp` acts as the key that approved it,
holding `read` alone: the key's `allowed_indexes`, rate limits, tenant budget and session
ownership apply, and a tool needing more is refused. Any other route answers it `401`. Revoking the
key revokes its tokens at their next request.

**Refusals.** A malformed authorization request (an unknown `client_id` or `redirect_uri`, a
`response_type` other than `code`, missing or non-`S256` PKCE, another `resource`) is answered
on the page (`400`) and never redirected, since anyone can register a client and its address.
The client hears back only after the user acts: `code`, or `error=access_denied`. A wrong key
re-shows the page. The token endpoint answers `400` with `invalid_grant`
(a used, expired or foreign code, a wrong verifier, a revoked key), `invalid_request`,
`unsupported_grant_type` or `invalid_target`, and `401` with `invalid_client`. The discovery,
registration and token endpoints answer cross-origin requests from any origin, without
credentials; the approval page cannot be framed.

### 🚦 Refusals under load

A node that cannot answer a request in the time the request has left refuses it rather than
queueing it. Every such refusal is a `503` carrying `Retry-After`, on any route:

```
HTTP/1.1 503 Service Unavailable
retry-after: 1

{"error": "overloaded: a 803ms backlog against a 1000ms request"}
```

The refusal is made at the door, before the request is parsed or queued, from the node's own
estimate of the backlog against the time left on `request_timeout_secs`. `Retry-After` is that
predicted wait rounded up to whole seconds where the refusal knows it, and one second otherwise (60 for a damaged index, below) —
retrying sooner puts the request back into the backlog it was shed from.

The door also bounds how many requests are in flight at once
(`[network.http] max_concurrent_requests`), and how many of one kind: searches (both search
routes and `/mcp`) may hold three quarters of that count, and so may writes (the document, bulk
and delete-by-query routes), so a flood of one kind leaves room for the other. The body of the
`503` says which bound was met: `Too many concurrent search requests`, `Too many concurrent write
requests`, or `Too many concurrent requests` when the whole count is in use.

A refused request's body is read and discarded before the `503` is sent, up to 4 MB and 250 ms,
so a client still sending a bulk batch reads the refusal and its `Retry-After` rather than a
closed connection. A larger or slower body is not waited for: the `503` carries `Connection:
close`, and a client mid-upload may see the connection close instead.

| Status | What it means | What a client should do |
|--------|---------------|-------------------------|
| `503` + `Retry-After` | The node refused the work up front; nothing was executed | Retry after the header says, ideally with jitter |
| `503`, *the node that owns this key (…) is not reachable* | On a cluster, a single-document write or delete whose owning node is down, still joining, or was never reached since this node started; nothing was written | Retry. If it lasts, the owner is down — or was started again with an empty data directory, which leaves its old identity owning those keys; see [Deployment](DEPLOYMENT.md#2-multi-node-cluster-deployment) |
| `503`, *no index is created on this node yet: still waiting for …* | On a cluster being formed, a node does not know yet which shards another holds. A first write to a new index and `PUT /api/{index}/_config` for one are refused by every node until each has every other's shard map; nothing was created. Indexes that exist are not affected | Retry in a moment. If it lasts, `GET /_cluster/health` on the node named says which peer it waits for, under `nodes_not_ready`; a configured node it has never met has no name there, and shows as `connected_nodes` below `total_nodes` |
| `503`, *request abandoned: spent …ms of a …ms budget* | The request waited in the node's queue until its time was spent, and nothing of it ran. On a cluster it can also be the node that owns a share: the node that owns a share of the request refused it because the request's time was already spent by the time it got there — the first node passes on how much it has used, and the owner judges the share against what is left. A bulk write or delete may have landed on the other owners; one write or delete forwarded and retried may have landed on the owner before the retry was refused | Retry the whole request: writes and deletes are keyed by id, so applying one twice leaves the same document |
| `503`, *… did not answer within …; not confirmed, it may still have taken effect* | On a cluster, the node that owns a write or delete was sent it and did not answer in time. It may still be running it, so the write is neither confirmed nor refused, and it is not resent. In a bulk answer the same text marks each document of a forwarded share that got no answer: those are counted under `errors`, but *not confirmed* means they may be stored | Treat as unknown, like a `408`: read the documents back, or retry, since writes and deletes are keyed by id |
| `503` + `Retry-After: 60`, *index '…' is damaged on one of this node's shards* | The index's file on that shard cannot be read: it takes no writes there, and a search only that shard could answer has no answer | Do not retry: an administrator has to restore the file or load the index again. See [Deployment](DEPLOYMENT.md#when-an-indexs-storeredb-is-damaged) |
| `503`, `"code": "delete_count_incomplete"` | A shard or a node could not count what a delete by query matches, so its limit could not be judged; nothing was deleted | Send it again once they answer, or with `confirm`; see [Delete by Query](#delete-by-query) |
| `207` | A bulk write, a write stream or a bulk delete was run, and some or all of its documents were not applied. `status` is `partial` or `failed`, and `errors` has a reason for each | Read `errors`, and send again what it names: see [Bulk Write Documents](#bulk-write-documents) |
| `408` | The request timeout fired on work already in progress. A search that uses up its own share of it answers `408` too: *search exceeded its … ms budget* | A write: treat as unknown, it may or may not have landed. A search: send it again narrower, sorted on a fast field, or with `limit` 0 for the count |
| `429` + `Retry-After` | A rate limit, not a capacity limit — the per-caller token buckets in [`[security.limits]`](CONFIGURATION.md#rate-limiting-tool-calls-search-and-writes-securitylimits), or a key's or its tenant's own `limits`. One meters MCP tool calls and both search routes, and the count of a delete by query; the other meters the write routes and what a delete by query deletes, in documents. Both off by default | Wait what the header says; the node is not overloaded. The bundled client and SDK do |

A `429` on the write routes is refused **before** any of the request is applied, so nothing
landed and it is safe to resend whole. The one exception is `POST /api/{index}/document/stream`,
whose total is not known until the body has been read: it stops mid-file and answers `429` with
the same summary the size limit gives — `items_written`, `lines_received`, `batches` and
`retry_after_secs` — and `resume_from_line`, the first line not written: every line before it was
written or is listed in `errors`, so a client resends the body from that line on. Reasons for lines
from there on are left to the resent part. The `413` of a compressed body that inflates past the
size limit names `resume_from_line` too. Either way the node reads the rest of the body before it
answers, up to the size limit again and for at most five seconds, so a client still sending reads
the answer; past that the answer carries `Connection: close`.

`408` under load is the outcome worth alerting on: a `503` costs the node almost nothing, while
a `408` means a client waited its whole budget. `/_cluster/health`, `/_admin/*`, `/studio/` and
`/console/` are exempt from the backlog gate, so a node stays diagnosable while it is shedding, and so are `/_keys`,
`/_tenants` and `/_groups`, so that the key causing the load can be suspended or limited.

### 🔍 Search Operations

#### Standard Search
Search documents within an index with relevance scoring. Returns a single JSON payload (non-streaming).

```bash
POST /api/{index}/search
```

**Example:**
```bash
curl -s -X POST http://localhost:9480/api/books/search \
  -H "Content-Type: application/json" \
  -d '{
    "query": "science fiction space",
    "limit": 10
  }'
```

> **An option the node does not know is a `400`** that names it, in the body, in `sort`, `grep` and
> `metrics` alike: a misspelt `limt` is not a search without a limit.

> **An index that does not exist is a `404`.** Searching a name no node holds — never created, or
> deleted with `delete_schema=true` — answers
> `{"error": "index 'books' does not exist", "details": …, "code": "index_not_found"}`, on this
> route and on the streamed one. Match on `code`: a path no route serves is also a `404`, without
> it. An index emptied by a delete that kept its schema still exists and answers an empty result.
> On a cluster the answer is a `404` only when every node answered and none holds the index, so a
> name written a moment ago through another node is found rather than refused.

> **Return fields list:** You can ask CameoDB to return only a subset of document fields by either:
>
> 1. Supplying an explicit list in the payload: `"fields": ["title", "author", "year"]`
> 2. Embedding a `return` clause at the end of the Tantivy query: `"query": "space opera return title,author"`
>
> The JSON payload always wins over inline `return` clauses. Keys starting with `_` (`_score`, `_grep`, `_truncated_arrays`, …) come with every hit. **`id` does not**: it is returned when the list names it.
>
> A field list needs a comma between names, and the clause must sit in one run of `return`/`limit`/`offset`/`sort`/`array`/`chars`/`matches`/`grep`/`top` and `min(…)`/`max(…)`/`values(…)` at the end of the query with query text in front of it. Anywhere else the keyword is searched for as a word, so `find tax return forms` is four terms. A `return` naming a field the index does not have is reported in `_discarded_clauses`.

> **Array elements (`array`):** each array in a hit keeps at most `array` elements — the first
> ones, in stored order, at any depth, including arrays inside objects and arrays of objects; a cut
> array of a document field leads with the elements the query matched instead (see `matches`
> below). One
> field of a threat-intelligence record can hold hundreds of thousands of addresses, megabytes on
> its own, so the cap is on by default: a search that names none gets the node's
> `[search] default_array_limit` (1000). Supply it in the payload — `"array": 50` — or inline, as
> `"query": "string_ipv4:10.0.0.1 array 50"`; the payload wins. A value past
> `[security.limits] max_array_limit` (100000) is refused with `400` naming both numbers, the way a
> `limit` past `max_search_limit` is; an operator who wants longer arrays raises the maximum.
>
> A hit that lost elements says so, with the length each array had:
>
> ```json
> {"id": "r1", "string_ipv4": ["10.0.0.0", "10.0.0.1"], "_truncated_arrays": {"string_ipv4": 312455, "hosts[0].ports": 1200}}
> ```
>
> Paths are dotted through objects and carry `[i]` through array elements. `_truncated_arrays` is
> absent when nothing was cut, and `"array": 0` returns every array empty with its length — the
> sizes without the payload. The cap runs on the shard that holds the document, after the field
> projection, so a projected-away array is neither sent nor reported.

> **Matching elements first (`matches`):** a clause matches an element anywhere in an array, often
> far past what the cap keeps, so a cut array leads with the elements the query matched: those
> first, in stored order, then the rest of the cap from the others in stored order, none twice. The
> hit names the stored positions of the elements that lead, by the same paths
> `_truncated_arrays` uses:
>
> ```json
> {"id": "r1", "string_ipv4": ["10.0.7.42", "10.0.0.0"], "_truncated_arrays": {"string_ipv4": 2000}, "_matched_elements": {"string_ipv4": [1834]}}
> ```
>
> - **Only an array that is cut is reordered.** An array of `array` elements or fewer is whole and
>   keeps its stored order, so a response with nothing cut is the same with or without it.
> - **On by default**, from the node's `[search] match_elements_first`. `"matches": false` in the
>   payload, or `matches off` inline, keeps every array's head; the payload wins.
> - **`"array": 0`** returns the arrays empty and still names the matched positions, up to 100
>   per array — which elements matched, without the payload.
> - **What counts as a match:** the query's positive clauses, each on its own field — a term, a
>   phrase with its slop, a prefix, a range or `IN` set, a CIDR block, a bare term on the default
>   fields — matched by the field's own analyzer, so a match is what the index would match. A
>   `NOT` clause is never evidence. For `a:x AND b:y` each array leads with its own matches. A
>   clause on a ghost field leads its source's array, for a document the ghost is fed from.
> - **Not matched:** a clause on a json, bytes or facet field, a regex, `*`, and an array of
>   objects or an array inside one, which keep their head. A phrase with slop can, rarely, match
>   across two adjacent elements; that match has no single element to lead with.
> - **On a cluster** the shard that holds the document does this. A node on an older build
>   ignores it and sends the head.

> **String characters (`chars`):** each string in a hit keeps at most `chars` characters — the
> first ones, at any depth, including strings inside arrays and objects. The top-level `id` and
> the `_`-prefixed metadata stay whole. Off by default: a search that names none returns every
> string whole. Supply it in the payload — `"chars": 2000` — or inline, as
> `"query": "name:spawn return id,path,text chars 2000"`; the payload wins. With a projection naming a
> long text field, it returns short values whole and the head of long ones, so a page of hits can
> carry their text without one of them filling the answer.
>
> A hit that lost characters says so, with the length in characters each string had, by the paths
> `_truncated_arrays` uses:
>
> ```json
> {"id": "src/a.rs#00012", "path": "src/a.rs", "text": "fn spawn(…", "_truncated_strings": {"text": 18234}}
> ```
>
> The cut is made by the node answering the request, on the page it returns, after a `grep` has
> read the whole text — so `_grep` lines are found in, and quote, the uncut text. `POST /api/{index}/search/stream`
> refuses `chars` with `400`, as it refuses `offset`.

> **Paging (`offset`):** `limit` is the page size and `offset` is where the page starts, so page N
> is `offset = N * limit`. Supply it in the payload — `"offset": 20` — or inline, as
> `"query": "space opera limit 10 offset 20"`; the payload wins. The response reports both, and
> there are more results when `offset + hits_returned < total_hits`.
>
> **The ceiling applies to `offset + limit`, not to either alone.** A page is served by asking every
> shard for the whole window from the front and taking the slice after merging them — the skip
> cannot be pushed down into a shard, because every hit on the page may have come from one of them.
> So the node fetches `offset + limit` hits however small the page is, and
> `[security.limits] max_search_limit` bounds that sum: a request past it is refused with `400`
> naming the window and the bound. An `offset` with no `limit` still counts the node's default limit
> against the ceiling.
>
> A page needs an order to be a page of. With a `sort` on a `sortable` field the order is total and
> pages are consecutive slices of it; without one the order is by relevance, which is stable for one
> query against unchanged data but not across writes. Either order is the same through every node of
> a cluster, so pages may be fetched through a load balancer. Paging is not a cursor and does not
> snapshot the index. Do not page through an approximate sort — see below.
>
> Paging past the end returns an empty `hits` with `total_hits` intact, rather than an error.
>
> ```bash
> curl -s -X POST http://localhost:9480/api/books/search \
>   -H "Content-Type: application/json" \
>   -d '{"query": "science fiction", "limit": 10, "offset": 20, "sort": {"field": "publication_year", "order": "desc"}}'
> ```

> **Sort results:** You can sort search results by either:
>
> 1. Supplying a sort specification in the payload: `"sort": {"field": "year", "order": "desc"}`
> 2. Embedding a `sort` clause at the end of the Tantivy query: `"query": "space opera sort year:desc"`
>
> Sorting is exact on a field the built index has a fast column for, which `GET /api/{index}/_config` reports per field as `sortable`. A numeric or date field needs one to be sorted at all. A text or string field without one is sorted *approximately* rather than refused: the top `2 × limit` matches by relevance are collected and then ordered alphabetically, so the result is not the alphabetically first documents in the index. Such a response carries `_approximate_sort` naming the field — do not page through one, since each page orders a different set of candidates and the pages are not slices of a single order.
>
> A path inside a `json` field sorts on its own column: `"sort": {"field": "cells.amount", "order": "desc"}`. Values of several kinds at one path come numbers, then dates, then text, then booleans, whichever way the sort goes, and a page holding several carries `_sort_kinds` naming them — see **JSON fields**.
>
> **Narrowed default fields (`_narrowed_default_fields`):** a term with no field in front of it searches the index's default fields, capped by `[security.limits] max_default_fields` (default 64). When the cap cut them short *and* the query had such a term, the response says which fields it reached, beside the hits:
>
> ```json
> "_narrowed_default_fields": {"searched": ["abstract", "author"], "available": 120, "declared": false}
> ```
>
> `available` is how many default fields the index has (or lists, when `declared` is `true` and the fields came from its `default_fields`). Nothing was dropped, so this is not a `_discarded_clauses` entry and the MCP tools do not refuse on it — they attach a `_warning` instead; `search_across_indexes` keys it by index. A word held only in a field outside `searched` was not looked for there: name the field to search it. A query naming every field it searches never carries the key.
>
> The column is written when the index is built, so `sortable` cannot be turned on for an index that already holds data: declare the field `fast` in the schema before writing to it. `fast` is the declaration and `sortable` is whether the built index carries it; the two differ for a field declared after the fact.
>
> Order is `asc` unless `desc` is given, and an inline order must be exactly one of those words. The JSON payload always wins over inline `sort` clauses, and a `sort` naming a field the index does not have is reported in `_discarded_clauses`.

**Example with sort:**
```bash
curl -s -X POST http://localhost:9480/api/books/search \
  -H "Content-Type: application/json" \
  -d '{
    "query": "science fiction space",
    "sort": {"field": "publication_year", "order": "desc"},
    "limit": 10
  }'
```

**Example with inline sort:**
```bash
curl -s -X POST http://localhost:9480/api/books/search \
  -H "Content-Type: application/json" \
  -d '{
    "query": "science fiction space sort publication_year:desc limit 10"
  }'
```

> **Count-Only Mode (`limit: 0`):** Pass `"limit": 0` (or inline `limit 0` in the query) to retrieve only the total hit count without any document data. The response will contain an empty `hits` array, but `total_hits`, `took_ms`, and shard statistics are still returned. This is significantly faster than a regular search because it skips document retrieval from the KV store entirely and collects no page. A single term (`field:value`) or `*` is counted from the index without walking its matches; any other query is counted by one walk.
>
> ```bash
> curl -s -X POST http://localhost:9480/api/books/search \
>   -H "Content-Type: application/json" \
>   -d '{"query": "science fiction", "limit": 0}'
> ```
>
> **Response (count-only):**
> ```json
> {
>   "hits": [],
>   "hits_returned": 0,
>   "total_hits": 42,
>   "limit": 0,
>   "offset": 0,
>   "took_ms": 3,
>   "stats": {"shards": {"total": 4, "responded": 4, "failed": 0}, "schema": {"version": 3, "thumbprint": "af00d0f44b0e2b7e"}}
> }
> ```

> **Min and max (`metrics`):** name fields in `"metrics": {"min": [...], "max": [...]}` — or write
> `min(field)`/`max(field)` clauses in the query itself, repeatable and comma-listing
> (`min(a, b)`) — and the response carries `metrics` with the lowest and highest value of each over
> **every** document the query matches — not only the page. With `"limit": 0` that is the count and
> the range alone; with a real limit the page comes with it. On a cluster the nodes' answers are
> merged, and the streamed route carries `metrics` in its footer. Both may be given; the `"metrics"`
> field wins over the clauses, the precedence every explicit field holds over its inline form.
>
> ```bash
> curl -s -X POST http://localhost:9480/api/books/search \
>   -H "Content-Type: application/json" \
>   -d '{"query": "genre:scifi", "limit": 0,
>        "metrics": {"min": ["publication_year", "added"], "max": ["publication_year", "price"]}}'
> ```
>
> ```json
> {
>   "hits": [],
>   "total_hits": 42,
>   "metrics": {
>     "min": {"publication_year": 1951, "added": "2024-02-11T09:30:00Z"},
>     "max": {"publication_year": 2025, "price": 39.99}
>   }
> }
> ```
>
> - **Which fields:** `i64`, `u64`, `f64` and `date` fields with a fast column — the numeric and
>   date fields `describe_index` reports `sortable`. Any other field, text and string included, is
>   refused with `400` and `cannot take the min or max of 'FIELD'`, before any shard runs: a text
>   column would answer with a null that reads as "no data".
> - **Exact:** an integer comes back exactly at any size (it is read from the column in its own
>   type, not through a floating-point value), and a date as RFC 3339 in UTC.
> - **Arrays** count every element. A field that no matching document holds is `null`, which is not
>   `0`; so is every field when nothing matched.
> - **Partial answers say so:** a shard or node that did not answer is counted in
>   `stats.shards.failed`, as for the hits, so a range over fewer shards than the index has is never
>   silently narrowed.
> - The query is the search's own: clauses dropped from it are dropped from the metrics too, and
>   reported once in `_discarded_clauses`.

> **Values and their counts (`metrics.values`):** name fields in `"metrics": {"values": [...],
> "top": N}` — or write `values(field)` and `top N` in the query itself — and `metrics.values`
> carries each field's most frequent values over **every** document the query matches, each with
> the number of matching documents that hold it, most frequent first. It is how to learn the values
> a field holds as they are written, and how often, in one request: `refs:Context limit 0
> values(path_dir)` counts the directories that mention a name.
>
> ```bash
> curl -s -X POST http://localhost:9480/api/books/search \
>   -H "Content-Type: application/json" \
>   -d '{"query": "genre:scifi", "limit": 0, "metrics": {"values": ["language"], "top": 2}}'
> ```
>
> ```json
> {
>   "hits": [],
>   "total_hits": 42,
>   "metrics": {
>     "values": {
>       "language": {"counts": [{"value": "en", "count": 30}, {"value": "de", "count": 7}], "other": 5}
>     }
>   }
> }
> ```
>
> - **Which fields:** `string` and `bool` fields, a `text` field whose tokenizer keeps the whole
>   value (`raw`, `raw_fold` — the way a ghost is declared, so a `dirname` ghost counts by
>   directory), and `i64`, `u64`, `f64` and `date` fields with a fast column. A text field that
>   splits words, `id`, and any other field are refused with `400` and `cannot count the values
>   of 'FIELD'`, before any shard runs.
> - **How it reads:** from the field's fast column when it has one; otherwise from its postings,
>   each term's documents intersected with the matches — a walk over the field's postings, so
>   declaring a string field `fast` makes counts over few matches cheaper.
> - **`top`:** how many values each field lists, `10` by default, at most `1000`. `other` sums the
>   counts of the values not listed, and is left out when nothing was.
> - **Lists** count each distinct element once per document. A value's text is as the index holds
>   it: a `raw_fold` field's values are folded.
> - **Exact unless it says otherwise:** each index segment, shard and node keeps at most 1,000
>   values of a field; one holding more distinct values among its matches keeps its most frequent,
>   sums the rest into `other`, and the field then carries `"exact": false` — a listed count may be
>   lower than the truth.
> - **Cost:** on 2 million documents each holding a distinct value, counting every match takes
>   about 25 ms from a fast column and 60 ms from postings; a field of 20 values, 6 ms. The
>   postings walk answers to the search's deadline.

**Response:**
```json
{
  "hits": [
    {
      "_score": 2.45,
      "id": "2080",
      "title": "A Fire Upon the Deep",
      "author": "Vernor Vinge",
      "genres": ["Hard science fiction", "Science Fiction"]
    }
  ],
  "hits_returned": 1,
  "total_hits": 42,
  "limit": 10,
  "offset": 0,
  "took_ms": 12,
  "stats": {
    "shards": {"total": 4, "responded": 4, "failed": 0},
    "schema": {"version": 3, "thumbprint": "af00d0f44b0e2b7e"}
  }
}
```

> **`stats`.** A node that searched alone adds `timings_ms`, the milliseconds of each step, and
> `fetched_docs`; an answer merged from several nodes has `nodes` instead.

> **What the answer covers (`stats.shards`, `stats.nodes`, `errors`):** a search answers `200` with
> what it could read. `stats.shards.failed` above `0` means documents may be missing, and `errors`
> then says why, one line for each shard or node, those from another node under its id. `errors` is
> absent when every shard answered.
>
> In a cluster the counts are those of all its nodes, whichever one was asked: a shard that failed
> on another node counts as it does in that node's own answer. `stats.nodes` has `contacted`, this
> node and every other one the search concerned, and `failed`, those that gave no answer: down, too
> slow, or past `[network.cluster.messaging] broadcast_fanout_limit` and so not asked. Each is a
> node id, or `this node`, and all of its shards count as failed.
>
> ```json
> "stats": {
>   "shards": {"total": 8, "responded": 4, "failed": 4},
>   "nodes": {"contacted": 2, "failed": ["7c9e6679-7425-40de-944b-e07fc1f90ae7"]}
> },
> "errors": ["Remote node 7c9e6679-7425-40de-944b-e07fc1f90ae7 search failed: node 7c9e6679-7425-40de-944b-e07fc1f90ae7 is not reachable"]
> ```

> **The schema searched (`stats.schema`, `schema_divergence`):** `stats.schema` names the
> `version` and `thumbprint` of the schema the search ran under, spelled as `GET /_config` spells
> them. In a cluster each node searches under its own copy, and for a moment after a change —
> while it reaches each node in turn, or while a field one node learned from a write is being
> agreed — those copies can differ, so a field may match on one node and not another. Such an
> answer carries `schema_divergence` instead, listing each schema the answering nodes held,
> and the node that merged it asks the cluster to agree; the same search shortly after answers
> from one schema. The key is absent whenever every node searched the same schema.
>
> ```json
> "schema_divergence": {
>   "schemas": [{"version": 3, "thumbprint": "af00d0f44b0e2b7e"}, {"version": 4, "thumbprint": "62e419a9147b82eb"}],
>   "note": "the nodes answering this search held different schemas for the index, …"
> }
> ```

> **Dropped clauses (`_discarded_clauses`):** a clause the query parser cannot interpret is
> dropped and whatever is left runs. In a conjunction that widens the result set; in a
> disjunction it narrows it; in a negation it disables the exclusion. None of that is visible in
> the hits, so every dropped clause is reported:
>
> ```json
> {
>   "hits": [ /* ... */ ],
>   "total_hits": 42,
>   "_discarded_clauses": [
>     "unknown field 'athor' — the clause naming it was dropped, so this result set does not match what the query asked for"
>   ]
> }
> ```
>
> The key is absent on a clean parse rather than present and empty, so testing for its presence is
> enough. At most 100 notes are listed, and past them a last one counts the rest.
> Execution stays lenient here — the hits are returned alongside the note, because a person
> reading a result page can see it. The one exception is a query with *nothing* left after the
> drop, which is refused with `400` instead: there are no hits to attach the note to, and the zero
> it would otherwise report cannot be told apart from a search that ran and matched nothing. The MCP tools make the opposite choice and fail the call, since
> an agent presents rows as fact. A clause runs whole or not at all: a range with one bound that
> cannot be read is dropped, not run open at that end. An `IN` set, which is any of its elements,
> runs with those its field can hold and names the others. Causes include an unknown or unindexed
> field name, a value that does not match its field's type, a required value with no letter or digit
> in it (`title:"=>" AND …`), an unsupported form such as `field:*` or `field:[* TO *]` (a
> range open at both ends, which reads as the same presence test), a range or comparison on a json
> field itself (its whole value has nothing to compare), a clause on a path inside a json field
> declared `paths: false` (`cells.unit:kn` — such a field is the words of its value, not paths),
> a range at a path of a json field without its fast column, a lowercase `to` or `in`
> where the keyword was meant, and an inline `return` or `sort` naming a field the index does not
> have.
>
> Wildcards are reported too, since tantivy drops a `*` it cannot use without an error and
> matches what is left: a prefix shorter than `[security.limits] min_prefix_length` (default 2),
> a prefix that names no field (`pre*`, but only when `expand_unqualified_prefix` is turned off —
> by default it searches the default fields), an inner wildcard (`pre*fix`), and a prefix at a path
> inside a json field (`cells.unit:pre*`). Each is matched as the literal term, and the note names
> the form that works. A leading wildcard with no ghost to answer it (see *Leading wildcards*
> below) is dropped, and its note names the ghost to declare. A quoted phrase prefix
> (`"big bad wo"*`) is tantivy's own and is not reported.
>
> **Groups on a field:** inside `field:( … )` a value means what it means after `field:` — a
> prefix, a leading wildcard, a date, a range, a facet or a path — so `title:(pre* OR other)` is
> `title:pre* OR title:other`.
>
> **Quotes keep a value as it is written:** a space, a line break or any other whitespace inside
> quotes is part of the value, in a phrase, a range bound (`label:>"S"`, `label:["a b" TO "a c"]`)
> and a set element (`label: IN ["a  b" c]`). Outside quotes whitespace only separates clauses.
>
> **Keyword case:** `AND`, `OR`, `NOT`, `TO` and `IN` are keywords in uppercase only, and lowercase
> is query text. `to` and `in` break the clause around them, so they surface as dropped clauses
> above. `and`, `or` and `not` do not: they are searched for as ordinary words, which widens a query
> silently — `a not b` matches everything rather than excluding `b`.
>
> `NOT` composes with the other two: `a AND NOT b` keeps what matches `a` and not `b`, `a OR NOT b`
> adds everything not matching `b`, and `a NOT b` or a leading `NOT b` are the exclusion forms. `-b`
> says the same as `NOT b`, and both mean it at any depth and inside `field:( … )`:
> `a AND (NOT b)`, `title:(go OR NOT rust)`.
>
> **Nesting:** a query may nest 64 levels deep. Each parenthesised group, including
> `field:( ... )`, is a level until it closes, and each `NOT` a level until the term or group it
> negates ends — `NOT (NOT (a))` is four. A deeper query is refused with `400`, and
> `validate_query` reports it as a syntax error naming the limit.
>
> **Length:** a query may hold 1,024 clauses, or as many as the node's `[search] max_query_clauses`
> says. Each word, phrase, range and regex is one, and a longer query is refused the same way. A phrase
> of more than 128 words is one for every 128 of them, and a regex that makes a large automaton is
> several. To ask for many values of a field write a set, `sku: IN [a b c]`: it is one clause of any
> length, except at a path of a json field and on a `trigram` field, where each of its values is one.

#### Streaming Search
The same search, its hits written one per line, so a client reads them without holding the whole answer.

```bash
POST /api/{index}/search/stream
```

**Example:**
```bash
curl -s -X POST http://localhost:9480/api/books/search/stream \
  -H "Content-Type: application/json" \
  -d '{"query": "fantasy adventure"}' \
  --no-buffer
```

**Response** (`application/x-ndjson`): one hit per line, then a last line with `"_footer": true` that holds
everything `POST /api/{index}/search` puts beside `hits`:

```
{"id": "1", "title": "The Hobbit", "_score": 3.1}
{"id": "7", "title": "The Dragonbone Chair", "_score": 2.8}
{"_footer": true, "hits_returned": 2, "total_hits": 2, "limit": 10, "offset": 0, "took_ms": 4, "stats": {…}}
```

A client that takes every line for a hit gets one too many: look for `_footer`. A stream that ends without it
was cut off.

> **A refusal answers with its status.** The search runs before the response starts, so an index
> that does not exist is a `404`, a sort the index cannot answer a `400`, a busy node a `503` —
> the same statuses and bodies as `POST /api/{index}/search`.

> **No `offset` and no `chars` here.** A stream carries the first `limit` hits, the node's default when
> none is given. `chars` is refused with `400`, and so is a non-zero `offset`, rather than ignored: a
> silently dropped offset would return the first page for every page requested. Use
> `POST /api/{index}/search` for a page, or read the stream with a larger `limit` and skip what you do not want.
> `"offset": 0` is accepted, so a client that always sends the field needs no special case.
> `limit` is bounded by `max_search_limit`, and `array` caps each hit's arrays
> exactly as it does on `POST /api/{index}/search`.

### 📝 Document Operations

#### Write Single Document
Insert or update a single document.

```bash
PUT /api/{index}/document
```

**Example:**
```bash
curl -s -X PUT http://localhost:9480/api/books/document \
  -H "Content-Type: application/json" \
  -d '{
    "id": "book_001",
    "routing_key": "book_001",
    "doc": {
      "title": "The Rust Programming Language",
      "author": "Steve Klabnik",
      "publication_year": 2018,
      "genres": ["Programming", "Technical"],
      "description": "The official guide to Rust programming language"
    }
  }'
```

**Response:**
```json
{
  "id": "book_001",
  "result": "created",
  "version": 1001,
  "shard_id": "a1b2c3d4-e5f6-7890-abcd-ef1234567890"
}
```

> **The `id` beside the body is the key; the body does not repeat it.** It is what the document is
> stored, updated, deleted and looked up under, and it is written back into every hit — so `doc`
> needs no `id` of its own, and leaving one out is the ordinary shape. A `doc` that *does* carry
> `id` must carry the same value: a disagreement is refused with a `400` naming both, because the
> body's copy would be read back in preference to the key the document was actually stored under.
> The same rule applies to a shadow field, which is this key under another name.

#### Bulk Write Documents
Insert or update multiple documents in one request. The batch is not one transaction: each
document is stored or refused on its own, and the answer accounts for every one.

```bash
POST /api/{index}/_bulk
```

**Example:**
```bash
curl -s -X POST http://localhost:9480/api/books/_bulk \
  -H "Content-Type: application/json" \
  -d '[
    {
      "id": "book_002",
      "doc": {
        "title": "Clean Code",
        "author": "Robert C. Martin",
        "genres": ["Programming"]
      }
    },
    {
      "id": "book_003", 
      "doc": {
        "title": "Design Patterns",
        "author": "Gang of Four",
        "genres": ["Programming", "Software Engineering"]
      }
    }
  ]'
```

**Response:**
```json
{
  "status": "ok",
  "items_written": 2,
  "items_received": 2,
  "errors": [],
  "duration_ms": 7
}
```

**`200` means every document was stored; `207` means `errors` has to be read.** A document the
schema refuses, or one owned by a cluster node that cannot be reached, does not stop the others:

```json
{
  "status": "partial",
  "items_written": 1,
  "items_received": 3,
  "errors": [
    "document 1: Type mismatch for field 'year': expected I64, got Text",
    "document 2: forwarding to node 8da172e0-… failed: node 8da172e0-… is not reachable"
  ],
  "duration_ms": 9
}
```

- `status` is `ok`, `partial`, or `failed` when none was stored. A batch of which nothing was
  stored is a `207` too. A `4xx` or `5xx` is a refusal of the request: what it says of the
  documents is in [the table of refusals](#-refusals-under-load).
- `document N` is the document's place in the array sent, counted from 0. `items_written` and
  the length of `errors` add up to `items_received`.
- A reason saying *not confirmed* means the node owning the document did not answer: it may have
  been stored. Any other document in `errors` was not.
- `207` is a success code, so a client that only checks for `4xx` and `5xx` does not see it: check
  for `200`, or read `status`. Sending a document again is safe, since writes are keyed by id.

**Sizing a batch.** This is the highest-throughput write path, and how much you put in one
request matters more than anything else you can tune — measured at roughly **11x between batches
of 500 and batches of 20,000**. Send few large batches from a small number of connections rather
than many small ones from many; the node's ceiling is set by *documents in flight* (batch size x
concurrent requests), and past roughly 400,000 of those it stops gaining throughput and only adds
latency. Keep the body inside `limits.max_body_size_mb`, which is what actually bounds a batch.
See [Write throughput](CONFIGURATION.md#write-throughput-what-actually-moves-it) for the
measurements and the knee.

#### Streaming Write Documents
Insert or update multiple documents using NDJSON streaming for large datasets.

```bash
POST /api/{index}/document/stream
```

**Example:**
```bash
cat << 'EOF' | curl -s -X POST http://localhost:9480/api/books/document/stream \
  -H "Content-Type: application/json" \
  --data-binary @-
{"id": "book_002", "doc": {"title": "Clean Code", "author": "Robert C. Martin", "genres": ["Programming"]}}
{"id": "book_003", "doc": {"title": "Design Patterns", "author": "Gang of Four", "genres": ["Programming", "Software Engineering"]}}
EOF
```

**Response:**
```json
{
  "status": "ok",
  "items_written": 2,
  "lines_received": 2,
  "batches": 1,
  "errors": [],
  "suppressed_errors": 0
}
```

**The body is written as it arrives**, in batches of `[search] stream_batch_size` documents, 400 by
default. While one write is under way the next gathers what arrives, up to ten batches or 4 MB, and
starts when the one before it ends. So a body that arrives faster than it is written goes in fewer,
larger writes, and one that arrives slowly is not held back. Documents keep their order: of two
lines with one id, the later one stays. `batches` in the answer counts the writes.

**A bad line is reported, not fatal.** What was written stays written, so a line that will not parse
— or one larger than `limits.max_record_size_mb` — is answered with a reason naming it while the
rest of the file still loads. Aborting instead would leave the documents already committed
unreported, with no count and nowhere to resume.

```json
{
  "status": "partial",
  "items_written": 1,
  "lines_received": 2,
  "batches": 1,
  "errors": ["line 2: key must be a string at line 1 column 2"],
  "suppressed_errors": 0
}
```

The code is `207` whenever any line failed and `200` otherwise, as for a
[bulk write](#bulk-write-documents); `status` is `partial`, or `failed` when no document was
stored. Line numbers count physical
lines including blanks, so `line 2` is what `sed -n 2p` prints — an oversized record reads
`line 2: exceeds the 1 MB single-record limit`.

**`errors` is capped at the first 100 reasons; `suppressed_errors` counts the rest.** A body of
two-byte garbage lines turns each line into an error string, all held at once and serialized
whole, so an unbounded list lets a small hostile upload amplify into a large response. The
accounting still covers every line — `items_written + errors.length + suppressed_errors` equals
`lines_received` — so a caller reconciling a load reads the totals, not the length of `errors`.

The request fails outright with `400` when the body holds no documents at all, when nothing parsed and
nothing was written — the shape that means the upload was not NDJSON rather than that one row of it was
bad — and when the body breaks off and cannot be read to its end. `lines_received` counts the lines that
are not blank; the `line N` of an error counts every line, as an editor does.

> **Note:** Streaming write accepts NDJSON (one JSON document per line) for memory-efficient processing of large datasets.

#### Delete Single Document
Remove one document by its key.

```bash
DELETE /api/{index}/document?id=<id>[&routing_key=<key>]
```

**Example:**
```bash
curl -s -X DELETE "http://localhost:9480/api/books/document?id=book_001"
```

**Response:**
```json
{
  "id": "book_001",
  "result": "deleted",
  "version": 1042,
  "shard_id": "a1b2c3d4-e5f6-7890-abcd-ef1234567890"
}
```

#### Bulk Delete Documents
Remove many documents in a single request.

```bash
POST /api/{index}/_bulk/delete
```

Each entry is either a bare id or an object naming its routing key, and the two may be mixed:

**Example:**
```bash
curl -s -X POST http://localhost:9480/api/books/_bulk/delete \
  -H "Content-Type: application/json" \
  -d '["book_002", {"id": "book_003", "routing_key": "acme"}]'
```

**Response:**
```json
{
  "status": "ok",
  "items_received": 2,
  "items_deleted": 2,
  "errors": [],
  "duration_ms": 3
}
```

An id that cannot be routed is reported in `errors` against that id; the rest of the batch is still
applied, and the answer is a `207` with `status` `partial` or `failed`, as for a
[bulk write](#bulk-write-documents).

#### What deletion promises

**Deleting is idempotent.** An id the index does not hold is answered as `deleted`, the same way writing over an existing document is answered as `created`. A *missing index* is different: it is a 404, and the delete creates nothing on its way to saying so.

**Visibility has two tiers, because two engines answer.** The document body lives in the key-value store and the searchable terms live in the index:

| Query | When the delete shows |
|---|---|
| `id:VALUE` | **Immediately.** An exact key lookup is answered from the key-value store without consulting the search index. |
| Any content query | **At the next commit** — within `commit_interval_ms` (2 s by default) while writes to the index keep arriving, within the idle-commit timeout (`supervisor_timeout_secs`, 3 s by default) after the last one, or at once via `POST /_admin/index/{index}/commit`. |

Until that commit, a deleted document is counted in `total_hits` but absent from `hits`: the count comes from the search index while the bodies come from the key-value store. This is the honest reading of a mid-flight delete — reducing the count instead would break the arithmetic that pages through results.

**Routing.** On a normal index, and on one with a shadow key such as `sha1`, the id routes the delete on its own and `routing_key` is unnecessary. On an index that routes by some *other* field — a tenant, a customer — the id does not say which shard holds the row, so the delete must carry the same `routing_key` the write used. Without it the request is refused with a `400` naming the field. Its value is on the document, one search away:

```bash
curl -s -X POST http://localhost:9480/api/orders/search \
  -H "Content-Type: application/json" -d '{"query": "id:order_77", "limit": 1}'
# → read tenant_id off the hit, then:
curl -s -X DELETE "http://localhost:9480/api/orders/document?id=order_77&routing_key=acme"
```

#### Delete by Query
Remove the documents a query matches, on every shard of every node.

```bash
POST /api/{index}/delete
```

| Field | Meaning |
|---|---|
| `query` | The documents to delete. Exact clauses only — see below |
| `max_docs` | Most documents deleted without `confirm`; absent is the node's `[search] delete_max_docs` (100000) |
| `confirm` | Delete even past `max_docs`, or while a shard or a node cannot count — the operator has seen the count and decided |
| `dry_run` | Count what would be deleted, and delete nothing, at any size |
| `refresh` | Commit at the end, so search reflects the delete at once |

The same query that searched for the documents deletes them: search first, then send it here.

```bash
curl -s -X POST http://localhost:9480/api/events/delete \
  -H "Content-Type: application/json" -d '{"query": "status:expired"}'
```

A match past `max_docs` is refused with the count, and nothing is deleted:

```json
409 {"error": "the query matches 240512 documents, above max_docs 100000; nothing was deleted. …",
     "code": "delete_limit_exceeded", "matched": 240512, "deleted": 0, "max_docs": 100000, …}
```

So is one that a shard or a node could not count, since the limit cannot be judged without it. `matched` is
then what the others counted, and `errors` says why the rest is missing:

```json
503 {"error": "the documents to delete could not all be counted: no count from 6af298e2-…; nothing was deleted. …",
     "code": "delete_count_incomplete", "matched": 1200, "deleted": 0,
     "nodes": {"contacted": 3, "failed": ["6af298e2-…"]}, "errors": ["node 6af298e2-…: …"], …}
```

So while a member of a cluster is down, a delete by query needs `confirm`, and leaves that member's documents.
Deletes by id do not.

The same request with `"confirm": true` deletes them:

```json
{
  "matched": 240512,
  "deleted": 240512,
  "skipped_inexact": 0,
  "remaining": 0,
  "complete": true,
  "max_docs": 100000,
  "dry_run": false,
  "shards": {"total": 12, "failed": 0},
  "nodes": {"contacted": 3, "failed": []},
  "took_ms": 8412
}
```

A `dry_run` and a refusal deleted nothing, so their `remaining` is what matched and `complete` is `false`.
`errors` is there when a shard or a node failed, with the reason for each.

**Exact clauses only.** A search answers a near miss with a lower score; a delete would remove it.
So a delete matches values, not analyzed terms:

| Field type | Clauses | Matches |
|---|---|---|
| `string` | `f:value`, `f: IN [a b]`, `f:[a TO b]` | the whole value, case-sensitive |
| `text` | `f:"Acme Corp"`, quoted, joined to the rest with `AND` | the whole stored value, case-sensitive — or one element of an array |
| `i64`, `u64`, `f64` | value, `IN`, range | numerically |
| `date` | value, range | to the second, as indexed |
| `ip` | address, CIDR block, `IN`, range | as addresses |
| `boolean` | `true` / `false` | exactly |
| `id`, a shadow field | value, `IN` | the document key |

Clauses combine with `AND`, `OR` and `-`/`NOT`, with at least one that is not negated. A `text`
clause finds its candidates through the index, which lowercases (and, with a stemming analyzer,
stems), and each is then compared with its stored value: `company:"Acme Corp"` does not delete
`ACME CORP`. Candidates turned away are counted in `skipped_inexact`.

**Refused with `400`, before anything is deleted:** a term naming no field, `*`, a prefix or
wildcard, a regex, a phrase with slop, a range or `IN` set on a `text` field, a `text` clause under
`OR` or `NOT`, a ghost field, a `json`, `bytes` or `facet` field, and **any query a clause of which
was dropped** — a search runs what is left and reports the rest, but under `AND` what is left
matches more. The error names the clause and why.

**What it promises:**

- **What matched at each shard's last commit.** A document written since is not deleted; one
  updated since is deleted all the same. There is no version check.
- **Two phases across the cluster.** Every node counts its matches; the limit is decided once, on
  the sum; then every node deletes. With `confirm`, a node that did not answer the count is still sent the
  delete, unless the others matched nothing. Neither phase is atomic across nodes. `nodes.failed` names a node
  that did not answer in time, and its documents are *not confirmed* deleted: a node that was
  slow, not down, still deletes once the request reaches it. Send a `dry_run` of the same query
  to see what is left.
- **A delete that cannot finish in time says so, it does not just fail.** The delete runs in
  rounds across a node's shards, sharing their writers with regular writes. When the request's
  own budget cannot cover another round the node stops cleanly, starts the commit of what it
  removed without waiting for it, and answers `200` with `"complete": false` and `remaining` —
  the matched count minus what was deleted. Sending the same request again continues the delete
  from there; nothing is deleted twice. `complete` is also false when a shard or node failed
  partway.
- **At most a million documents per node per request.** A larger match deletes what it found
  first and answers the rest as `remaining`, with `"complete": false`; the same request continues
  it. Past that limit a `text` clause's candidates are counted before their stored-value check, so
  `remaining` can then include some the check will turn away.
- **The count is charged as a search**, against `tool_calls_per_minute` when that is on — a
  `dry_run`, and a delete refused past `max_docs` or without a whole count, cost one search.
- **The delete is charged like a bulk delete**, against
  [`write_documents_per_minute`](CONFIGURATION.md#rate-limiting-tool-calls-search-and-writes-securitylimits)
  when that is on: admitted on the matched count, as a bulk delete is on its document count —
  at most the whole allowance, so a caller without it gets `429` before anything is deleted —
  and then charged only what it deleted. A delete that fails partway is charged what it was
  admitted on. `confirm` does not skip this check.
- **Visibility** as for any delete — see above — or at once with `"refresh": true`. The disk is
  returned when a merge rewrites the segments (`POST /_admin/index/{index}/merge`, or without
  asking with `[search] reclaim_deleted_ratio`).

### ⚙️ Index Management

#### Create/Update Index Schema
Define or modify the schema for an index.

```bash
PUT /api/{index}/_config
```

**Example:**
```bash
curl -s -X PUT http://localhost:9480/api/books/_config \
  -H "Content-Type: application/json" \
  -d '{
    "shard_count": 256,
    "description": "Library catalogue, one document per edition.",
    "fields": {
      "title": {
        "name": "title",
        "field_type": "text",
        "indexed": true,
        "description": "Title as printed on the edition."
      },
      "author": {
        "name": "author", 
        "field_type": "text",
        "indexed": true
      },
      "publication_year": {
        "name": "publication_year",
        "field_type": "number",
        "indexed": false
      }
    }
  }'
```

**Descriptions.** `description` is optional on the index and on each field, and is the only part of
a schema that says what the data *is* rather than how it is shaped — field names and types describe
the shape. Nothing infers one; it is carried verbatim to every reader, including the discovery tools
an agent uses to choose an index. An index description may be up to 512 characters and a field
description up to 200, or what the node sets under
[`[mcp]`](CONFIGURATION.md#max_index_description_chars-max_field_description_chars--how-much-an-index-may-say),
counted in characters rather than bytes; a longer one is refused with `400` naming the offending
field, the limit and its setting, since a description truncated mid-sentence still reads as the
whole statement. A blank description is stored as no description, and an absent one is omitted from
the schema entirely rather than serialised as null.

**Fast columns.** `fast` is optional on each field and has three states, not two. Omit it and the
default for the type applies: a numeric or date field gets a fast column, because a range or a
sort on one is the ordinary reason to declare it, and a text field does not, because a column
costs a full copy of every value. Set it to `true` on a text field to make its sort exact rather
than approximate. Set it to `false` on a numeric or date field to decline the column — the field
keeps its equality, ranges and comparisons, which are answered from the inverted index and never
needed one; what it loses is sorting, which is then refused with `400` naming the field. The
column is written when the index is built, so the declaration has to be in place before the data
is written; `GET /api/{index}/_config` reports what the caller declared as `fast` and what the
built index actually carries as `sortable`.

Only `text`, `string`, `i64`, `u64`, `f64`, `date`, `ip` and `json` can carry a column. On a
`boolean`, `bytes` or `facet` field the request is accepted and `fast` reads back as `false`, because
no column is built for those types and reporting `true` would describe an index that does not exist.
A `json` field carries one only where it indexes paths, a column per path, and is fast by default
there: a range or a sort at a path runs from it. A sort naming a `boolean`, `bytes`, `facet` or
`json` field is refused with `400` saying so — a json field has no single value to order by, and a
sort names a path inside it instead (see **JSON fields**). An `ip` field has no column unless it
declares `fast: true` — ranges run without one; a sort needs it.

**Tokenizers.** `tokenizer` is optional on a `text` field and decides how its text becomes
searchable terms. Index-time and query-time analysis use the same one, so a query is analysed
exactly as the documents were. Omitted, it is `default`.

| Tokenizer | What it does |
|---|---|
| `default` | Splits on anything not a letter or digit, lowercases. Matches the forms written |
| `default_fold` | `default` with diacritics removed, no language: `zupanija` finds `Županija`, `cafe` finds `café`. For names, mixed text and comments in code — what `raw_fold` does for a whole value, done per word |
| `trigram` | Substrings. Every window of three characters, spaces and punctuation included, lowercased, at consecutive positions, so a value of three characters or more is the phrase of its windows and is found wherever those characters stand together: `reload` finds `KeyReloader`, `"fn spawn("` finds it across the space and the parenthesis. About one term per character, with positions — several times the text — so it belongs on a ghost of a stored field (below), not on a field by default |
| `raw` | The whole value as one term; exact match only |
| `raw_fold` | The whole value as one term, lowercased and with diacritics removed, so `rjesenje` finds `RJEŠENJE` and `"hrvatski sabor"` finds `Hrvatski sabor`, and a word or part of the value still finds nothing. For names, codes and labels whose case varies in the data; hits return the value as written. Its postings default to `Basic`: one term has no positions |
| `whitespace` | Splits on whitespace only; no lowercasing |
| `en_stem` · `de_stem` · `fr_stem` · `es_stem` | `default`, then the language's Snowball stemmer, so `concejales` finds `concejal` |
| `it_stem` | `default`, then the Italian Snowball stemmer with the forms it leaves apart brought together, so `regolamenti` finds `regolamento`, `anni` finds `anno`, `italiane` finds `italiano` and `scrittrice` finds `scrittore` |
| `it_stem_fold` | `default` with accents removed, then the stemmer of `it_stem`, so `citta` finds `città` and `attivita` finds `attività`. Words whose accent carries grammar stem shorter than under `it_stem` (`sanità` → `san`) |
| `pt_stem` | `default`, then plurals to their singular, feminines to their masculine and the Portuguese Snowball stemmer, so `decisões` finds `decisão`, `municipais` finds `municipal` and `portuguesa` finds `português`. Terms keep their accents |
| `es_stem_fold` · `fr_stem_fold` · `pt_stem_fold` | `default` with accents removed, then the language's stemmer (for Portuguese, after the plural step), so `informacion` finds `información`, `situee` finds `située` and `decisoes` finds `decisões`. Suffixes the stemmer reads only accented (`-ción`, `-ée`, `-ões`) get their accent back first, so forms still meet; the Spanish preterite and imperfect (`perdió`, `tenía`) stem apart from their infinitive more often than under `es_stem` |
| `de_stem_fold` | `default`, then umlauts written `ae` `oe` `ue` read as the umlaut (`ue` not after a vowel or `q`), accents removed, and the German stemmer, so `Haeuser` finds `Häuser` and `Groesse` finds `Größe`. `de_stem` already finds `Hauser` |
| `hr_stem` | `default`, then each word to its dictionary form: `članka`, `člancima` → `članak`; `odlučila` → `odlučiti`; `Umagu` → `umag`. Terms keep their diacritics. Serbian Cyrillic is read as its Latin spelling, so `камен` and `kamen` are one term |
| `hr_stem_fold` | The same with diacritics removed first, so `zupanija` finds `županije` and `fazana` finds `Fažana`, and with Serbian Cyrillic read as Latin. The usual choice for Croatian text people search |
| `cjk` | For Chinese, Japanese and Korean. `default`, then each run of CJK characters (Han, kana, Hangul) indexed as every character alone and every pair of neighbours, so `道` finds the character anywhere and `孔子` finds 孔 and 子 only where they stand together. Latin words and numbers in the same text are indexed as `default` indexes them |
| `cjk_fold` | `cjk` with traditional Chinese folded to simplified first, so `學習` finds `学习`, `為` finds `爲` and `为`, and `看着` finds `看著`. For Chinese only; Japanese takes `cjk_ja_fold` |
| `cjk_ja_fold` | `cjk` with Japanese old-style kanji (旧字体) folded to the post-war forms first, so `清吉` finds `淸吉`, `読書` finds `讀書` and `気` finds `氣`. For Japanese only |
| `cjk_ko_fold` | `cjk` with Korean Hanja read as Hangul first, so `가족` finds `家族` and `여자` finds `女子`, and decomposed Hangul (jamo) read as the syllables it spells. For Korean only |
| `code` | Source code in any programming language. Each identifier is cut into its words at `_` and at changes of case (`HTTPServer` is `http` `server`), then lowercased, so `KeyReloader`, `key_reloader`, `KEY_RELOADER` and `key reloader` in a comment are one phrase. Digits stay with their letters (`sha256`, `u64`), and a number stays whole |
| `code_ident` | Source code, each identifier whole with `_` kept, lowercased: `key_reloader` finds `KEY_RELOADER` but not `KeyReloader` or the words `key reloader` |
| `code_stem` | `code`, then the English Snowball stemmer on each word, so `reload` finds `KeyReloader` and `reloading_keys` |

Tokens longer than 128 bytes are dropped by every tokenizer but `raw`, `raw_fold`, `whitespace` and `trigram`. A name
not in this table is refused with `400` naming the field: the node could not build the index.
The tokenizer decides which terms are written, so changing a field's tokenizer means rebuilding
the index. The Snowball stemmers are rules and cut words to stems (`regolament`), with the usual
misses. The Croatian analyzers are dictionary-based: 1.7 million word forms learned from a
3-billion-word corpus, plus suffix rules for words the dictionary lacks, so terms are real words
and irregular forms meet (`ljudi` → `čovjek`). Where a form belongs to two words, the more common
one wins: `mora` is read as *must* (`morati`), not *of the sea*. A passive participle reaches its
verb (`određeni` → `odrediti`). Serbian, Bosnian and Montenegrin text reads well through them, in
either script: a word in Serbian Cyrillic is mapped to Latin letter for letter (`љ` → `lj`,
`џ` → `dž`, `ћ` → `ć`) before it is looked up, so a query in one script finds text in the other. A
word holding any Cyrillic letter outside the Serbian alphabet — Russian, Bulgarian, Ukrainian,
Macedonian — is left as written. The dictionary is Croatian and so ijekavian: an ekavian form often
meets its ijekavian word (`vreme` → `vrijeme`), but not always (`pesma` stays `pesma`). A text in
two languages is best split into a field per language, each with its own tokenizer.

Chinese and Japanese put no spaces between words, so `default` makes one term of everything
between two punctuation marks, and only a query for that whole clause finds it. `cjk` needs no
dictionary: a query word is analysed into its characters and pairs and matched as a phrase, so it
finds exactly the places where its characters stand in that order, as a word or inside a longer
one. Write a query word without spaces (`孔子`, not `孔 子`). The terms are more numerous than
the text's words — about one character and one pair per character — which is the index's cost.
`cjk_fold` folds each traditional character to its simplified form by a table of 2,974 pairs
derived from OpenCC's character list, one character to one, so a query in either script finds
text in both, and variant spellings meet (`裏`, `裡`, `里`; `著`, `着`). Folding joins a few
different words that simplified spells alike: 雲 *cloud* and 云 *say*, 後 *after* and 后
*empress*, 髮 *hair* and 發 *emit*, 乾 *dry* and 幹 *do*, 穀 *grain* and 谷 *valley*. A word of two
or more characters mostly tells them apart again. Pairs that are different words in both scripts
stay apart (`象`/`像`, `坐`/`座`), as do `覆` and `复`. Japanese kanji must not take that table —
it would turn old-style kanji into Chinese forms Japanese does not use (氣 is 気 in Japanese, 气 in
Chinese) — so a corpus in several of these languages takes a field per language.

`cjk_ja_fold` folds Japanese old-style kanji, as books printed before the post-war reforms write
them, to the forms in use since, by a table of 905 pairs: OpenCC's Japanese list reversed and
Unihan's `kJapaneseNewVariant`, with reviewed additions for old forms both lack (`淸`, `靑`, `逹`,
`强`, `敎`), and the compatibility ideographs taken to the characters they stand for. Two
characters that the 1956 spelling reform replaced one by the other (`慾` and `欲`, `歎` and `嘆`)
stay apart.

`cjk_ko_fold` reads each Hanja as its Hangul syllable, by Unihan's `kHangul` (8,465 characters),
so text written in Hanja and a query in Hangul find each other, and a query in Hanja is read the
same way. The first Hanja of a run takes the initial-sound rule of South Korean spelling (`女子`
is `여자`, `子女` is `자녀`, `李` is `이`). One reading serves each character, so a character with
two meanings read apart takes the common one (`金` is `금`, not the surname `김`), and a word that
starts inside a run of Hanja keeps its dictionary reading (`新女性` reads `신녀성`). Hangul stored
decomposed, as conjoining jamo, is read as the syllables it spells.

The `code` analyzers read identifiers as every programming language writes them: anything that is
not a letter, a digit or `_` separates them — operators, `::`, `.`, `-` (so kebab-case splits),
sigils such as `$`, `@` and `#` — and a run of `_` alone is not a term. A word boundary inside an
identifier is a `_`, a lower-case letter or digit followed by a capital, or the last capital of a
run followed by lower case: `parseHTTPRequest` is `parse` `http` `request`, `X509Certificate` is
`x509` `certificate`, `Ipv4Addr` is `ipv4` `addr`. A run that starts with a digit is a number and
stays whole (`1_000_000`, `0xFF`). Under `code` a query is analysed the same way, so
`text:KeyReloader` is the phrase `"key reloader"`. An identifier and its words cannot share a
column — the index has no way to say that `keyreloader` spans the two positions of `key` and
`reloader`, so phrases on one side would break — and a field searched both ways is two ghosts of
one source:

```json
"text":       {"type": "text"},
"lang":       {"type": "string"},
"text_words": {"type": "text", "tokenizer": "code",
               "ghost": {"source": "text", "when": {"field": "lang", "in": ["rust", "python", "bash"]}}},
"text_ident": {"type": "text", "tokenizer": "code_ident",
               "ghost": {"source": "text", "when": {"field": "lang", "in": ["rust", "python", "bash"]}}}
```

A `trigram` column answers what a word column cannot: a piece of a word, or a run of text across
punctuation. `text_sub:reload` is the phrase `rel elo loa oad`, which matches only where those six
characters stand together, so there is no false match to filter out afterwards; quote a value
holding a space or punctuation, `text_sub:"Arc<Key"`. A value of one or two characters has no
trigram, and a `*` or a range compares windows rather than text; each is dropped and reported
rather than run as a clause that cannot match. `text_sub:IN [reload spawn]` is each value as a
substring. A bare term does not search a trigram field unless `default_fields` names it, so
adding one does not turn every word search into a substring search. As a ghost of the stored text:

```json
"text_sub": {"type": "text", "tokenizer": "trigram", "ghost": {"source": "text"}}
```

**Ghost fields.** A text searched under more than one analyzer — stemmed and as written, or
stemmed by the language of its row — needs a column per analyzer, and a column is filled from a
field of the document; without ghosts the document carries the text once per column. A `ghost`
field is a column filled from another field instead, so the text is stored once:

```json
"text":    {"type": "text"},
"lang":    {"type": "string"},
"text_en": {"type": "text", "tokenizer": "en_stem",
            "ghost": {"source": "text", "when": {"field": "lang", "in": ["en"]}}},
"text_hr": {"type": "text", "tokenizer": "hr_stem_fold",
            "ghost": {"source": "text", "when": {"field": "lang", "in": ["hr", "sr", "bs", "cnr"]}}},
"text_other": {"type": "text",
            "ghost": {"source": "text", "when": {"field": "lang", "not_in": ["en", "hr", "sr", "bs", "cnr"]}}}
```

A document whose `text` is set and whose `lang` is one of the `in` values feeds `text_en` with
that text, analysed by `en_stem`; any other document leaves it empty. `not_in` is the exact
complement — a document without `lang`, or with a value of another type, is not `in` any list and
so is `not_in` every one — which makes an `in` and a `not_in` on one list cover every document with
the source exactly once, and lets a catch-all reach languages that first appear later. Without
`when`, every document with the source feeds the ghost: `"text_stem": {"type": "text", "tokenizer":
"en_stem", "ghost": {"source": "text"}}` beside `text` searches one language both stemmed and as
written. A value in `in` or `not_in` may be given alone for a list of one. An array discriminator
is `in` when any element is. A source feeds any number of ghosts, and conditions may overlap.

A ghost is searched like any text field, can be a default field, and is never stored or returned:
no hit carries it, a projection naming it says its value is in the source, and a sort on it is
refused with `400` pointing at the source. A document naming it is refused, as any document the
index will not take is: `PUT /document` answers `400`, while `_bulk` and `document/stream` write the
rest of the batch and name it in `errors` (`document 0: …`, `line 1: …`). The source may
be unindexed: the text is then stored once and searched only through the ghosts, a query naming
the source says which ghosts search it, and a document matching no ghost is not searchable by its
text — the reason for a `not_in` catch-all.

Refused with `400` where declared: a ghost that is not `text`, or is `stored`, `fast`, `id`, a
shadow or the index's `routing_field_name` — no document carries a ghost, so none could be routed
by it and no delete could find its shard; a source that is not a declared `text` or `string` field, is a ghost itself, or is `id` or
a shadow; a `when.field` that is not a declared `text`, `string`, integer or `boolean` field, or is
a ghost; a condition with both lists, neither, or an empty one, or a value of another type than
the field; a ghost without a condition on an indexed source under the source's own analysis, which
would build the same column twice; and a declaration that leaves out a field a ghost reads. On a
cluster a schema with ghosts is refused while any node runs a build that does not know them.

**Ghost functions.** A ghost may change its source's value before its tokenizer reads it: `fn`
names one function, or a list applied in order.

```json
"path_ext": {"type": "text", "tokenizer": "raw_fold", "ghost": {"source": "path", "fn": "extension"}},
"path_dir": {"type": "text", "tokenizer": "raw",      "ghost": {"source": "path", "fn": "dirname"}},
"url_host": {"type": "text", "tokenizer": "raw_fold", "ghost": {"source": "url",  "fn": "host"}},
"name_rev": {"type": "text", "tokenizer": "raw_fold", "ghost": {"source": "name", "fn": "reverse"}}
```

| Function | The value it makes |
|---|---|
| `reverse` | The characters in reverse order: `KeyReloader` → `redaoleRyeK`, so a suffix is a prefix of the reversed value — `name:*Reloader` runs as `name_rev:redaoler*` (below) |
| `basename` | The last part of a `/` or `\` path: `crates/storage/src/lib.rs` → `lib.rs` |
| `dirname` | Everything before it: `crates/storage/src`; a path with no directory gives nothing, a file at the root gives `/` |
| `extension` | The part of the last part after its last `.`: `archive.tar.gz` → `gz`; nothing for `Makefile` or a hidden `.gitignore` |
| `host` | The host of a URL — scheme, user information and port left out — or the domain of an email address, lowercased: `https://user@Docs.example.com:8443/a` → `docs.example.com`, `Ana <ana@example.hr>` → `example.hr` |

Each element of a list is transformed alone, and a value a function has nothing to give leaves
the ghost without it. A query is written in the function's output — `path_ext:rs` — through the
ghost's tokenizer as usual. The functions are part of the column, as the tokenizer is: in the
thumbprint, read back by `GET /_config` as declared (one name alone, more as a list), and a change
on an index holding documents refused with `409`. `reverse` is accepted only under a tokenizer whose
terms read the same either way — `raw`, `raw_fold`, `default`, `default_fold`, `whitespace`,
`code_ident` — since a stemmer or the `code` split read backwards makes terms that mean nothing.
An unknown name is refused with `400` listing the functions. A ghost with functions is never the
same column as its source, so it needs no condition or other tokenizer to differ from it. On a
cluster a schema with functions is refused while any node runs a build that does not know them.

**Leading wildcards.** `field:*suffix` and `field:*infix*` would walk a field's whole term
dictionary, so they run on a ghost built for them, which the query need not name:

| Clause | Runs as | Needs |
|---|---|---|
| `name:*Reloader` | `name_rev:[redaoler TO redaoles}` — the suffix reversed, through the ghost's tokenizer, as a prefix | a ghost of `name` with `"fn": "reverse"` |
| `name:*load*` | `name_sub:"load"` — a phrase of three-character windows | a ghost of `name` with `"tokenizer": "trigram"` |

The ghost must feed every document (no `when`) and apply nothing else; among several, one under the
source's own tokenizer is chosen, then the first by name. Its tokenizer decides what matches: under
`raw_fold` the whole value in any case, under `raw` in its case, under `default_fold` the end of
each word. Written on the ghost itself, `name_rev:*Reloader` or `name_sub:*load*`, a clause means
the same. A source that is not indexed is searched this way too. `normalized_query` shows the
rewrite. The clause is dropped and reported when no ghost answers it — the note names the ghost to
declare — when the ghost has no column yet (declared on an index holding documents, it waits for a
rebuild), and when the suffix is under the node's `min_prefix_length`, is more than one term under
the ghost's tokenizer, or the infix is under three characters. A delete by query never expands
one.

**Term regular expressions.** `field:/pattern/` runs a regular expression over the terms of one
field, as an automaton over its term dictionary. What a term is depends on the field: the whole
value on a `string` field and under `raw` or `raw_fold`, an identifier under `code_ident`, one
analysed term — lowercased, stemmed where the analyzer stems — on any other text field. The match
is anchored at both ends, as in Lucene: `title:/run/` matches the term `run`, not `running`; write
`/run.*/`. Examples: `path:/crates\/[a-z]+\/tests\/.*/`, `ident:/.*_reload(er)?/`. A `/` inside the
pattern is written `\/`.

A regex literal ends where its clause ends — the closing slash is followed by whitespace, a `)` or
the end of the query. So `location:/electronics/phones` is not a regex: it is dropped and reported
with a note asking for quotes, `location:"/electronics/phones"`, as it always was; a facet field's
path is its own value and is not affected. A pattern of more than 1024 characters, or one whose
automaton passes 4 MB, is refused with `400`; an invalid one, and one with `^`, `$` or `\b`, is
dropped and reported. A regex must name its field, is dropped on a `trigram`
field, and is refused by a delete by query, which matches values. A hit does not report the array
elements a regex matched.

`\w`, `\W` and the other wide Unicode classes, such as `\p{L}`, are run as their ASCII part plus
every non-ASCII character: exact, such a class makes an automaton a hundred times as large, and
`\w{1,64}` is too large to run at all. So `/\w+/` matches `žličnjak` and `日本語` as
Unicode `\w` does, and also a term that holds a non-ASCII symbol such as `–` or `€`. Inside a
negated class, `[^\w]`, or a class set operation (`&&`, `--`, `~~`), a class is exact. `\d` and
`\s` are exact.

**Grep — a regular expression over stored text.** `grep` on a search runs a regular expression over
one field's stored text and answers the query's documents whose text it matches, with the matching
lines:

```json
{"query": "path:src*", "limit": 20,
 "grep": {"field": "text", "pattern": "fn\\s+\\w+_reload\\(", "case_sensitive": false}}
```

Inline, as a modifier: `path:src* grep text:/fn\s+\w+_reload\(/` — one token, so the pattern holds
no space (`\s` stands for one), and case is ignored unless the pattern opens with `(?-i)`. The
body's `grep` wins over the inline one. The pattern is Rust `regex` syntax, matched anywhere in the
text, with `^` and `$` at line ends; it is linear in the text, so no pattern can blow up.

The field must have a trigram column — be a `trigram` field, or the source of a `trigram` ghost with
no `fn` and no `when` — or the search is refused with `400` naming the declaration to add. The
pattern's required literals (`_reload(` above; `(foo|bar)baz` needs `foobaz` or `barbaz`) are found
as phrases on that column, ANDed with the query, and each candidate's stored text is read and the
pattern run on it; what does not match is dropped before the search ranks, sorts, counts or measures,
so `total_hits` counts real matches. A pattern with no literal of three characters is refused with
`400` unless the rest of the query leaves fewer documents on a shard than the node verifies. A
pattern longer than 1024 characters, too large to compile, or that does not parse is refused with
`400`.

Each hit carries `_grep`:

```json
{"field": "text", "lines": [{"line": 4, "text": "    keys.reload();", "ranges": [[9, 16]]}]}
```

`line` counts from 1 within the field's text (with `element` naming the element of a list), `ranges`
are byte ranges of the matches within `text`, and a match across a line end marks each line it
touches. At most 20 lines are listed, with `lines_total` past them; a line is cut at 1024 bytes. The
field need not be projected to be grepped. The answer carries `grep`: `{"candidates", "verified",
"partial"}`, summed over shards and nodes. A node verifies at most `[search] grep_max_candidates`
candidates per shard (50,000 by default); past it the hits and `total_hits` are of the verified ones
and `partial` is `true` — narrow the query. MCP `search_index` takes the same `grep` argument;
`search_across_indexes` refuses a grep, which names one index's field.

**IP addresses.** An `ip` field takes an IPv4 or IPv6 address as a string — `"10.1.2.3"`,
`"2001:db8::1"`, `"::ffff:10.1.2.3"` — or a list of them. Each is held as IPv6, an IPv4 address in
its mapped form, so `10.1.2.3` and `::ffff:10.1.2.3` are one value; the document keeps the address as
written. Anything else is refused with `400` naming the value: a CIDR block (a query, not a value),
an address with a port, one with whitespace around it, `n/a`. In a list every element must be an
address.

A query takes an address (`src:10.1.2.3`, `src:"2001:db8::1"`), a set (`src: IN [10.1.2.3
10.1.2.4]`), a range (`src:[10.1.2.0 TO 10.1.2.255]`) or a CIDR block, which is that range exactly
(`src:10.0.0.0/8`, `src:"2001:db8::/32"`). A range open at one end with an IPv4 bound stays among
IPv4 addresses — `src:>10.1.2.3` does not reach `2001:db8::1`, which as IPv6 lies above every IPv4
address; give an IPv6 bound to range over IPv6. A bare address or block, `8.8.8.8` or
`10.0.0.0/8`, also searches every ip field, beside the default fields. A prefix (`src:10.1.*`) is
dropped and reported with the CIDR block it stands for. Declared `fast`, an ip field sorts by
address: `9.9.9.9` before `10.1.2.3`, IPv4 before IPv6.

**JSON fields.** A `json` field takes an object, or a list of them, and is searched two ways. The
words of the whole value, keys and values alike, are at the field itself: `cells:kn` matches a
document whose `cells` holds `kn` anywhere. With `paths` — the default for a json field declared or
created from now on — each value is also indexed under its key's path and by its own type:

```json
"cells": {"type": "json"}
```
```text
cells.unit:kn                              a string at a path
cells.amount:5   cells.paid:true           a number, a boolean
cells.when:[2024-01-01T00:00:00Z TO *]     an RFC 3339 timestamp is a date
cells.amount:>3   cells.amount:[1 TO 6]    ranges and comparisons at a path
cells.lines.sku:A-17                       each object of an array, under the same paths
```

A range or comparison at a path runs from the field's fast column, a column per path, which a json
field with paths has unless it declares `fast: false`; without one the clause is dropped and
reported, as is a range on the field itself. It compares each value as the kind it is: `>2.5` the
whole numbers and the fractions, `[2024-06-01 TO 2024-06-30]` the timestamps, and the strings by
their text; between booleans there is no order, and a range of them is dropped and reported. A set
holds a value at a path as `field.path:value` does: `cells.unit: IN [EUR kn]`. A key holding a dot is
a path written escaped —
`cells.k8s\.node:n1` — unless the field declares `expand_dots: true`, which reads it as nested keys
(`cells.k8s.node:n1`). The stored document is returned as it was written.

A json field is not sorted on itself, since its whole value has nothing to order by, but a path
inside it is, on the path's column, wherever `GET /_config` reports the field `paths_sortable`:
`sort cells.amount:desc`, or `sort cells.k8s\.node` for a dotted key. A path is free to hold values
of several kinds (`amount` a number in most documents and `"n/a"` in a few, which `paths_seen`
shows), so the order runs kind by kind, the same on every shard and node:

```text
numbers  →  dates  →  text  →  booleans  →  no value at the path
```

Each kind is in the order asked and the kinds keep theirs under `desc`, so a descending sort on
amounts still leads with the amounts. Integers and floats are one kind, compared by value. A
document holding several values at the path, in an array, sorts by its first. A page whose hits
ordered on more than one kind says which, as `_sort_kinds: ["number", "text"]`. A path no document
holds is not an error: every hit sorts as missing, so take the path from `paths_seen`. A sort on a
path into a field without `paths`, or one declared `fast: false`, is refused with `400` naming the
declaration that would allow it.

`paths: false` keeps the field the words of its value alone, which is what every json field was
before paths existed: an index created then reads as `paths: false` and is unchanged, its
thumbprint included. `GET /_config` reports `paths` on every json field, and `expand_dots` where
paths are on, so a saved read restores the field as it is. Both decide the terms a document writes:
changed on an index holding documents, they are refused with `409`, like a tokenizer. `paths` or
`expand_dots` on a field of another type is refused with `400`. The cost of paths is about twice the
json field's postings, and with `fast` a column for each distinct path — cheap for a regular object
such as a table row, large for a wide or irregular one; `fast: false` keeps the paths and declines
the columns. `cameodb client schema detect --report` lists the paths a source's objects hold, how
often each is filled and what it holds, before anything is loaded; `GET /_config` lists the paths
the answering node's documents hold as `paths_seen`, at most 200 per field. A field with more — one whose keys are data,
such as dependency names or one key per host — is cut at 200 in path order with
`paths_seen_truncated: true`, and its top-level keys listed as `paths_seen_top`, so none of it is
out of sight; `GET /_config?paths_under=data.package` lists one part in full, that path and every
path beneath it, and MCP `describe_index` takes the same `paths_under`. `validate_query` does this
itself for each path a query or sort names in a cut listing, so a misspelled path there is still
named with the nearest.

A JSON value sent to a `text` field is the other way to make a blob searchable without declaring
its shape: it is serialized and indexed as prose, keys alongside values, so `blob:color` matches
`{"color": "red"}`. Nothing in it is typed — `blob:42` is the word `42` — and it has no paths: a
clause on `blob.color` names a field the index does not have and is reported.

On a `text` or `string` field, a value that opens and closes with `/` runs as a regular expression
(`location:/electr.*/`), and one that only opens with it is dropped and reported: write a path stored as text
quoted, `location:"/electronics/phones"`. A `facet` field takes the bare form.

**Date values.** A `date` field takes a string in any of the shapes listed in the
[date handling reference](../crates/server/README.md#71-write-path-date-normalization) — ISO 8601 /
RFC 3339, RFC 2822, `YYYY-MM-DD` with `-`, `/` or `.`, `YYYYMMDD`, American `MM/DD/YYYY`, European
`DD.MM.YYYY`, named months such as `Mar 15, 2024`, `YYYY-MM` and `YYYY` — or a JSON number of whole
seconds since the epoch. A value without an offset is read as UTC. Each separator has one reading:
a slash date is **month first** and a dotted date **day first**, so `03/04/2024` is March 4th,
`03.04.2024` is April 3rd, and a value only the other order can read (`15/03/2024`, `03.15.2024`)
is refused with `400` rather than guessed. A year must be written as four digits. The document is
stored exactly as sent; only the indexed value is normalized. The same shapes are accepted in
query literals.

The index holds dates from 1677-09-21 to 2262-04-11, the range its nanosecond timestamps reach.
A date outside it is accepted and stored as written, but indexed at the nearer end: `1605` is
searched and sorted as 1677-09-21, so a range below that date does not find it and dates before it
sort together. `data load` and `schema detect --report` count such values per field and say so.

**Changing a schema.** A `PUT` over an index that already has a schema replaces it, and a
change to a built column — a field's type, tokenizer, index record option, a column added or
dropped, a fast column — or to `id_fields` needs the index built again. An index with no documents
is rebuilt from the new schema as part of the `PUT`. An index holding documents is refused with
`409` for a change it would act against — a retype, a tokenizer, a record option, another
`id_fields` — naming each change and the document count; delete its documents
(`DELETE /api/{index}`, which keeps the schema), apply the schema, and load again. A column
declared ahead of the index is accepted, and `GET /_config` reports it `searchable` or `sortable`
`false` until a rebuild. The rebuild runs on each shard's writer, which counts the index's
documents again in the same step: documents reaching it after the first count stop it there, and a
conflicting change is then undone on the shards it reached and refused with `409` as above. Fields
are compared as they build: `string` is a `text` field with
tokenizer `raw` and `index_record_option` `Basic`, so changing one to the other changes no column
and is accepted on an index holding documents.

A change to where a column's values come from keeps the column and applies from the change on: a
field made a ghost or a plain field again, or a ghost given another source or condition, is
accepted on an index holding documents and listed under `applies_to_new_writes`. Documents written
before keep what they were indexed with until they are written again — a body written before its
field became a ghost keeps its own copy in the document store, and no hit returns it. A ghost added
to an index holding documents has no column there until a rebuild, as any field declared ahead of
the index, and is listed under `pending_reindex_fields`. A ghost's tokenizer or type is a built
column like any other: changing it on an index holding documents is refused with `409`.

**On a cluster, a schema is decided once and stored on every node.** The node receiving the
`PUT` asks every node first what the change would ask of it — the version it holds, its documents
of the index, the built columns the change touches — and decides from all of them: the new
`version` is one past the highest any node holds, the index keeps the owner it was created with,
and a change the built index would act against is refused with `409` while the cluster holds any
document of the index, naming each node holding some. Then every node stores that schema,
rebuilding its shards where the change needs it. Every configured node has to be connected: with
one missing the request is refused with `503` and nothing is changed. A node lost between the two
steps leaves the change stored on the rest, which the `503` says; sending the same request again
finishes it. Two changes sent at once are applied one after the other: each holds the index on
every node from its first step to its second, and one that finds another there waits a moment and
asks again — so both are applied, the later at the next version. One still finding the index busy
after a few tries answers `409` with nothing changed. `PATCH /_schema` takes the same two steps.


**`id_fields`** records the fields whose values, joined with `|` in order, make each document's
id — `["Hr", "cmMacAddress"]`. The CLI loader writes it and keys every later load the same way.

**Response:**
```json
{
  "acknowledged": true,
  "index": "books",
  "version": 1,
  "nodes": 3,
  "field_names": ["id", "author", "publication_year", "title"]
}
```

`version` is the schema's new version and `nodes` how many nodes stored it — `1` on a standalone
node. On an index holding documents, `applies_to_new_writes` lists the ghost changes that apply to
documents written from now on, and `pending_reindex_fields` the indexed fields its built index has
no column for yet; each is present only when it lists something. A change refused while the index holds documents answers `409` naming each change and the
documents in the way; one that could not reach every node answers `503` and says whether anything
was stored. `shard_count` in a body is accepted and ignored: a node's shard count is its own
configuration.

**A schema read is a schema write.** The body may also be exactly what
[`GET /api/{index}/_config`](#get-index-schema) returns: `fields` as a list of named fields rather
than a map, `type` for `field_type`, `shadow` for `is_shadow`. The keys only a read carries —
`name`, `version`, `thumbprint`, `field_count`, `held_here`, `default_fields_truncated`, and per
field `searchable`, `sortable`, `default_search`, `returned_as`, `paths_sortable` and the `paths_seen` keys —
are ignored; the node decides the version. So is **any other key the node does not know**: a misspelt `tokeniser`
is accepted and lost, so read the schema back after a change. A field declared without them is `indexed` and not
`stored`. A list naming a field twice, or a field without its name, is refused with `400`.

So a read saved to a file restores the schema it was read from:

```bash
curl -s http://localhost:9480/api/books/_config > books.v3.json           # save
curl -s -X PUT http://localhost:9480/api/books/_config \
  -H "Content-Type: application/json" -d @books.v3.json                    # restore
```

Sent back to the index it came from, unchanged, it answers `"unchanged": true` at the same
version. Restored anywhere else, the restored schema's `thumbprint` equal to the one in the file
proves it is the same schema: the thumbprint covers every property that defines one, descriptions
included.

#### Get Index Schema
Retrieve the current schema for an index.

```bash
GET /api/{index}/_config
```

**Example:**
```bash
curl -s http://localhost:9480/api/books/_config
```

`?paths_under=FIELD.PATH` — a json field, or a path inside one — lists that part of the field's
paths in full in place of every json field's capped listing, and names it on the field as
`paths_seen_under`; a name that is neither is refused with `400`. See **JSON fields**.

**Response:**
```json
{
  "name": "books",
  "version": 3,
  "thumbprint": "f69a0b9e2146f661",
  "description": "Library catalogue, one document per edition.",
  "default_fields": ["title", "author"],
  "field_count": 3,
  "fields": [
    {"name": "id", "type": "text", "indexed": true, "stored": true, "fast": true, "shadow": false, "searchable": true, "sortable": true, "default_search": false, "tokenizer": "raw", "index_record_option": "Basic"},
    {"name": "author", "type": "text", "indexed": true, "stored": false, "fast": false, "shadow": false, "searchable": true, "sortable": false, "default_search": true, "tokenizer": "default", "index_record_option": "WithFreqsAndPositions"},
    {"name": "title", "type": "text", "indexed": true, "stored": false, "fast": false, "shadow": false, "searchable": true, "sortable": false, "default_search": true, "tokenizer": "default", "index_record_option": "WithFreqsAndPositions",
     "description": "Title as printed on the edition."}
  ]
}
```

Every field carries the same keys, in the same spelling, here and in `GET /_indexes` — one index
has one description; only the `paths_seen` keys are here alone. On a cluster, `searchable`, `sortable` and
`paths_seen` are read from the indexes of the node that answers. `fields` is ordered with `id` first, then alphabetically.

The response is a complete definition: every property the thumbprint covers is in it, resolved
the way the index is built — a tokenizer or record option a field never declared is reported as
the default it took — so `PUT /_config` takes it back as it is (see
[Create/Update Index Schema](#createupdate-index-schema)). The MCP `describe_index` tool returns the
same block less each field's `index_record_option`, which no query can act on.

`version` and `thumbprint` describe the schema as a whole rather than any field:

| Key | Meaning |
|-----|---------|
| `version` | Advances on every change to this schema the cluster agrees, starting at 1 — a `PUT /_config`, a `PATCH /_schema`, and the round that agrees on fields learned from writes. Once per change however many fields it touches; a node that has just learned a field holds it at the version it had until that round, so for a moment two nodes can report the same version with different thumbprints. Compare versions for order and never for how much happened. Adopting a schema that already exists elsewhere keeps the version it came with, and declaring or editing it to what it already is changes nothing and the version stays: a `PUT` answers `"unchanged": true`, a `PATCH` lists the names under `unchanged_fields`. Two nodes reporting a different version or thumbprint for one index have not converged yet |
| `default_fields` | Present only when declared, exactly as declared: the fields an unqualified term searches, in priority order. The one list of default fields a schema has, and part of the schema like its fields; under the name `PUT /_config` accepts. Absent when nothing is declared — nothing is generated in its place, since a list here would read as a declaration — and each field's `default_search` then says what a bare term searches |
| `id_fields` | Present only when recorded: the fields whose values, joined in this order with a vertical bar, make each document's id |
| `routing_field_name` | Present only when it is not `id`: the field a document is routed to its shard by |
| `held_here` | Present, and `false`, when this node holds no copy of the schema and answered with the one its peers hold. A node takes an index's schema once one of its documents reaches it, so on a cluster a new index is held by some nodes before others. Its fields are then reported as declared: `searchable` when indexed, `sortable` when fast. Not found (`404`) only when every peer answered and none holds one; a peer that could not be asked is `503` |
| `default_fields_truncated` | Present, and `true`, when the node's `[security.limits] max_default_fields` (default 64) cut what a bare term searches short. A bare term then misses the fields left out — their `default_search` is `false` — and a query naming a field reaches it at any width |
| `thumbprint` | 16 hex digits over the **resolved** schema, so two nodes agree whenever they would build the same index. A declaration and the index built from it therefore match: it hashes what a field resolves to, not what was written, so an omitted tokenizer and the default it fills in are the same schema. Different thumbprints at the same `version` are usually a field one node has just learned, which the nodes settle among themselves |

The pair is what makes divergence answerable from outside the process. Compare
`GET /api/{index}/_config` on each node: same `version` and same `thumbprint` is agreement,
different `version` is a change still in flight, and same `version` with different thumbprints is
usually a field one node has just learned. The nodes agree on both by themselves, within moments or once a
missing node is back. One that lasts is in the log, with its reason, as `The nodes hold different schemas
for an index; trying until they agree`.

The per-field keys:

| Key | Meaning |
|-----|---------|
| `type` | Lowercase, and the same name the query syntax reference uses — `text`, `date`, `i64` |
| `indexed` | What the schema **declares** |
| `searchable` | Whether the built index can actually match on it. Differs from `indexed` for a field declared after the index was built — see `PATCH /api/{index}/_schema` |
| `sortable` | Whether the built index can sort on it exactly. The same distinction `searchable` draws, for the fast column a sort orders on: `fast` is the declaration, this is whether the column exists. A numeric sort on a field that is `fast` but not `sortable` fails; a text sort on one returns an approximate order |
| `fast` | Whether the field **declares** a fast column. Required to sort on a numeric or date field, where it is also the default; declaring `false` on one declines the column and gives up sorting it, keeping its ranges and comparisons. Always `false` on a `boolean`, `bytes` or `facet` field, which carry no column, and on a `json` field without `paths`; `true` by default on a `json` field with them, a column per path for ranges at a path |
| `paths` | On a `json` field: whether each value is indexed under its path and by its own type beside the words of the whole value. `true` unless declared `false`; `false` on a field of an index created before paths existed |
| `expand_dots` | On a `json` field with `paths`: whether a key holding a dot is read as nested keys. `false` unless declared |
| `paths_sortable` | On a `json` field: whether a sort can order on a path inside it — the field indexes `paths` and has their columns. The field itself always reports `sortable: false`. Read-only, ignored when the read is written back |
| `paths_seen` | On a `json` field with `paths` that holds documents: each path the index holds, as a query writes it, to the types of the values found there — `{"amount": ["f64", "i64"], "lines.sku": ["text"]}`. At most 200; `paths_seen_truncated: true` when there are more, with `paths_seen_top` the field's top-level keys. Under `?paths_under=`, the paths of that part alone, named by `paths_seen_under`. Read-only, ignored when the read is written back |
| `shadow` | The field carries the identifier under its original name; queried through `id` |
| `returned_as` | Present on `id` alone, and only on an index that has a shadow field: names the field hits carry the identifier under instead, since no hit on such an index carries an `id` |
| `stored` | Kept in the search index as well as the document store |
| `tokenizer` | On an indexed `text` or `string` field: how its values become terms, the default it took when none was declared — `default` for `text`, `raw` for `string` |
| `index_record_option` | On an indexed `text` or `string` field: what its postings keep — `Basic`, `WithFreqs` or `WithFreqsAndPositions`. `WithFreqsAndPositions` for `text` unless declared otherwise, `Basic` for `string` and for a `text` field under `raw_fold`. A field without positions matches no phrase; the CLI loader writes its category columns as `text` with `raw` and `Basic` |
| `learned` | Present, and `true`, on a field added by a write rather than declared: not indexed, and its type widens to take each new value rather than refusing it |
| `ghost` | Present on a ghost field, as declared: the `source` its column is filled from, and the `when` condition, if any, on which documents feed it. Searched, never returned — see [Ghost fields](#createupdate-index-schema) |
| `default_search` | Whether a term with no field in front of it searches this field. With `default_fields` declared: the declared fields the built index can search. Without: every field it can search as indexed text, string or json, other than `id` and a shadow, by name. Either way the first `max_default_fields` of them. Computed on each read, never stored |

#### Change Field Indexing Flags
Turn a field's `indexed` flag on or off on an existing schema.

```bash
PATCH /api/{index}/_schema
```

**Example:**
```bash
curl -s -X PATCH http://localhost:9480/api/books/_schema \
  -H "Content-Type: application/json" \
  -d '{"field_updates": {"publication_year": false}}'
```

**Response:**
```json
{
  "acknowledged": true,
  "index": "books",
  "updated_fields": ["publication_year"],
  "unchanged_fields": [],
  "version": 4,
  "nodes": 3
}
```

The edit is made to the schema the cluster holds and applied on every node, as a `PUT /_config`
is: one `version` for the whole request, stored by `nodes` nodes. With a configured node not
connected it is refused with `503` and nothing changes. A change landing between the two steps is
not overwritten — the edit is made again on top of it. A field marked indexed on an index with no
documents is searchable at once, because the index is built again with its column; an edit that
changes nothing (every flag already as asked) writes nothing and keeps the version.

A name the schema does not have refuses the whole request with `409`, and nothing is written. A
request with neither `field_updates` nor `default_fields` is a `400`.

**Choosing the default search fields.** The same endpoint declares which fields a term with no
field in front of it searches, in priority order — no rebuild, it applies to the next search:

```bash
curl -s -X PATCH http://localhost:9480/api/books/_schema \
  -H "Content-Type: application/json" \
  -d '{"default_fields": ["title", "author"]}'
```

`[]` removes the declaration, so every text field is searched again; leaving the key out leaves it
as it is. The answer then carries `default_fields`, the list as it is now, or `null` with none. It can be sent with `field_updates` or alone, and can also be written in the body of
`PUT /api/{index}/_config`. Every name must be an indexed text, string or JSON field of the index,
or the request is refused `400` and nothing changes — as is a `field_updates` turning off a field
the list names. A list longer than the node's `max_default_fields` is accepted and searched up to
the cap, first entries first.

**A field added by a write.** A field that first appears after the index exists is recorded
non-indexed and *learned*: its type is what its values have been. A value that does not fit
widens it — `i64` and `f64` to `f64`, anything mixed with text to `text` — rather than refusing
the document; its values are kept as sent. In a cluster each node learns from the writes it
receives, and then asks every node to agree, so within a moment every node holds the field at
the type joining what each saw, at one new version (or retries until a missing node is back). A
field declared with `PUT /_config` keeps its declared type and refuses values that do not fit it,
and a field marked indexed is pinned to its column. A `PUT /_config` that leaves out a learned
field keeps it: the documents hold its values.

**Declaring a field that the index cannot search yet.** A field is only searchable if the
Tantivy index has a column for it, and that is fixed when the index is built. Fields present on
the **first** write are indexed then; a field that first appears in a **later** document is
recorded non-indexed, so on an index that holds documents, marking it `indexed` does not make it
searchable immediately. The edit is still accepted, because the stored schema is the *declaration* the index gets rebuilt from —
so this is the first step of making the field searchable, not a mistake. Such fields come back
under `pending_reindex_fields`:

```json
{
  "acknowledged": true,
  "index": "books",
  "updated_fields": ["notes"],
  "unchanged_fields": [],
  "pending_reindex_fields": ["notes"],
  "note": "Marked indexed and saved, but not searchable yet: notes. …",
  "version": 4,
  "nodes": 1
}
```

To complete it, rebuild the index data from the schema — delete the index data *without*
deleting the schema, then re-ingest:

```bash
curl -s -X PATCH http://localhost:9480/api/books/_schema \
  -H "Content-Type: application/json" \
  -d '{"field_updates": {"notes": true}}'

curl -s -X DELETE "http://localhost:9480/api/books?delete_schema=false"
# re-ingest, and `notes` is now searchable
```

Until the rebuild, a query naming the field matches nothing — and says so: the search reports it
under `_discarded_clauses`, and the MCP tools refuse such a search outright rather than returning
a narrower answer as though it were complete.

To avoid the situation entirely, declare fields up front with `PUT /api/{index}/_config`, or make
sure the first document written carries every field you intend to search.

Demoting a field (`true` → `false`) takes effect on the next write; documents already indexed
under it stay searchable until the index is rebuilt.

#### 🗑️ Delete Index
Permanently delete an index and all its data across the cluster.

```bash
DELETE /api/{index}
```

**Example:**
```bash
curl -s -X DELETE http://localhost:9480/api/books
```

**Response:**
```json
{
  "status": "success",
  "message": "Index deleted everywhere it was held",
  "index": "books",
  "delete_schema": false
}
```

On a cluster, a node that is down or does not answer makes it a `503`: the index is deleted on the nodes that
answered and not confirmed on the others, which the text names. With `?delete_schema=true` those finish the
drop themselves when they are back. Without it nothing does it for them: send the delete again once the cluster
is whole. A `404` then means nothing was left.

A delete this node could not finish, a file it could not remove for instance, is a `500`; the
node's log names each shard and its reason. Repeat it; with `?delete_schema=true` the index is
gone all the same, and what is left on disk is removed by the next write to its name or the
node's next start. Without it, once the documents have started to go the next search or write of
the index finishes the delete.

On macOS and Windows, whose disks ignore case in file names by default, a name that differs only
in case from an index the node holds is refused on every route (`400`), naming that index.

By default the schema is kept, so the name keeps its declared fields and the next write rebuilds
the data against them — the rebuild path above. `?delete_schema=true` drops the schema too: the
index then reads as one that never existed (`GET /api/{index}/_config` answers `404`, and
`/_indexes` does not list it), and the next write — or `PUT /api/{index}/_config`, or a load that
declares its types — creates it afresh. Internally the node keeps a record of the drop, versioned
above the dropped schema, so a write that was already in flight when the index was deleted
cannot bring the old schema back; that record is never reported as a schema. A node that was down
when the index was dropped finishes the drop itself within seconds of rejoining — it compares its
schemas with its peers' records when it connects — and until it has, no node takes the dropped
schema back from it.

#### List All Indexes
Every index this node holds, described in full. `GET /_cluster/_indexes` does the same for the whole cluster.

```bash
GET /_indexes
```

**Example:**
```bash
curl -s http://localhost:9480/_indexes
```

**Response:**
```json
{
  "indexes": [
    {
      "name": "books",
      "description": "Library catalogue, one document per edition.",
      "document_count": 16559,
      "index_size_bytes": 45231680,
      "memory_bytes": 45231680,
      "shard_count": 4,
      "warm_shards": 4,
      "tenant": "acme",
      "field_count": 3,
      "fields": [
        {"name": "id", "type": "text", "indexed": true, "stored": true, "fast": true, "shadow": false, "searchable": true, "sortable": true, "default_search": false, "tokenizer": "raw", "index_record_option": "Basic"},
        {"name": "publication_date", "type": "date", "indexed": true, "stored": false, "fast": true, "shadow": false, "searchable": true, "sortable": true, "default_search": false},
        {"name": "title", "type": "text", "indexed": true, "stored": false, "fast": false, "shadow": false, "searchable": true, "sortable": false, "default_search": true, "tokenizer": "default", "index_record_option": "WithFreqsAndPositions"}
      ]
    }
  ],
  "total_indexes": 1,
  "total_shards": 4,
  "node_id": "550e8400-e29b-41d4-a716-446655440000",
  "node_name": "node-a",
  "took_ms": 3
}
```

The listing describes each index in full, so learning a field's type costs no extra request.
`tenant` names the owning tenant, stamped when the index was created; it is absent for an index
nobody owns.
Field entries are those of `GET /api/{index}/_config`, less its `paths_seen` keys.

Sizes are **bytes**, not megabytes: `GET /_cluster/_indexes` sums them across nodes, and summing
values already rounded to whole megabytes lost up to a megabyte per node. `data_size_bytes` and
`total_size_bytes` appear only with `?data_size=true`, since measuring the document store is the
expensive half of the call. `memory_bytes` is disk too, whatever its name says: the index files, and with
`?data_size=true` the documents as well.

`GET /_cluster/_indexes` returns `indexes`, summed over the nodes and of the same shape, `total_indexes`,
`nodes_contacted` (the nodes that answered), `nodes_failed` (how many did not) and `nodes[]`, each node's own
listing with its `node_id`, `node_name` and `total_shards`. A node that is down does not make it fail: check
`nodes_failed` before trusting a count. With clustering off, the answer is that of `GET /_indexes`.

### 🏥 System Operations

#### Health Check
Get cluster health and node information.

```bash
GET /_cluster/health
```

**Example:**
```bash
curl -s http://localhost:9480/_cluster/health
```

**Response (anonymous):** liveness only, computed from local atomics — no coordinator
round-trip, so a probe flood cannot become mailbox pressure.

```json
{"status": "green"}
```

**Response (with any valid key, or with authentication off):**
```json
{
  "status": "green",
  "node_id": "550e8400-e29b-41d4-a716-446655440000",
  "node_name": "17R4",
  "node_label": "cameo-node-01",
  "pages": ["studio", "console"],
  "cluster_name": "cameodb-cluster",
  "cluster_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "cluster_enabled": false,
  "total_nodes": 1,
  "connected_nodes": 1,
  "cluster_total_shards": 4,
  "active_shards": 4,
  "total_indexes": 1,
  "indexes_with_data": 1,
  "index_counts_age_secs": 4,
  "read_pool_in_flight": 0,
  "read_pool_capacity": 2,
  "read_pool_abandoned": 0,
  "queue_depth": 0,
  "predicted_wait_ms": 0,
  "dial_failures": 0,
  "ping_failures": 0,
  "bootstrap_successes": 0,
  "routing_updates": 0,
  "mailbox_depth": 0,
  "mailbox_predicted_wait_ms": 0,
  "mailbox_service_p90_ms": 0
}
```

`status` is `green`, `yellow` or `red`. Without a key it is **this node's own**: its writers, its read
pool and its damaged indexes. A load balancer needs no more, and does not see there that another member is lost.
The full body adds the cluster:

| `status` | When |
|---|---|
| `red` | A writer of this node ended or stalled, or its read pool is stuck. Or two or more members are not connected |
| `yellow` | One member is not connected; a node is under `nodes_not_ready`; an index of this node is damaged; or part of the body could not be read in time (`degraded`) |

`total_indexes` and `indexes_with_data` are counted in the background, at most every 30
seconds and only while health is being asked, and `index_counts_age_secs` says how old the
reading is. Counting walks every index on every shard, so a probe that did it itself cost more
the more indexes the node held. The first probe after start waits for a count inside its usual
budget; if the count is not done by then, both read `0` and `degraded` names `total_indexes`. It names `cluster_status` when the cluster's state could not be
read in time; `cluster_name`, `cluster_enabled`, `total_nodes`, `connected_nodes` and `cluster_total_shards` are then `null`. `node_id`, `node_name` and
`active_shards` are read without waiting on anything, so they are never degraded. A writer that exited abnormally or stalled mid-batch,
or a read pool saturated with no progress, turns the node `red`.

`node_name` is the short name the node was given, and `node_label` what `[node] label` calls it, absent
where that is empty. `pages` names the [web pages](CONFIGURATION.md#studio-studio) this node serves that
the caller's key can use: `studio`, and `console` for a key with `node-admin`. It is absent when there is none.

`damaged_indexes` lists the indexes whose file is damaged on this node, as `[{"index": "books",
"shards": 1}]` with the number of its shards affected, and turns the node `yellow`; it is absent
when there are none. It names only indexes the caller's key reaches, while the status counts them
all. See DEPLOYMENT, "When an index's `store.redb` is damaged".

`cluster_id` is made when all of `cluster_nodes` are first up and know each other, or with the first index where
`cluster_nodes` is not set. It is the same on every member, stays the same from then on, and is absent until then. It
tells the cluster from another one with the same key.

`nodes_not_ready` lists the nodes this one is connected to, or waits for, and cannot work with, as
`[{"node_id": "…", "node_name": "7G2", "reason": "…"}]`, and turns the node `yellow`; it is absent
when there are none. `reason` says which of four it is:

- *it has not said which shards it holds*: from the moment a node connects until it does, which takes
  milliseconds unless it stalls. No index is created meanwhile.
- *exchanging the shard map* (or *the schema records*, *the edits*, *the refused nodes*) *failed and is tried again*, with the
  error, or *is not done after* so many seconds: the node is connected, but it cannot be found, does not
  answer, or could not take what it lacks. Requests that need it may answer `503`. It is tried again
  at least every 5 s, and the node is off the list as soon as one try succeeds.
- *it holds shards this node has never known, while this node holds an index*, or, on a member that holds no
  part of any index, *it holds shards that node … refused, which holds an index*: a new node was started beside
  a cluster that holds data. Its shards are left out, and it stops by itself and is then off the list.
- *it belongs to another cluster, …, with this one's key*, or *it is configured for another cluster, with cluster_name
  '…'*: two clusters with the same key have met, or a node has the wrong name. They leave each other's shards
  out, so each answers from its own alone, and neither stops. The node stays on the list until it no longer
  connects: take out the seed that led here, correct the name, or give one of the clusters another key (`psk`).
  See [Deployment](DEPLOYMENT.md#2-multi-node-cluster-deployment).

A member that is not connected is listed only if it never said which shards it holds; otherwise it is the
difference between `connected_nodes` and `total_nodes`.

The load fields are what an operator reads when a node starts answering `503`:

| Field | Meaning |
|-------|---------|
| `read_pool_in_flight` / `read_pool_capacity` | Reads executing now against the pool's width. At capacity is a busy node; at capacity with no progress is a wedged one, and that is what turns it red |
| `read_pool_abandoned` | Reads refused at dequeue since start, because they had waited longer than the request that asked for them. Refused work runs nowhere, so it appears in no latency sample — a climbing count beside a comfortable in-flight number is a node shedding, not one at rest |
| `queue_depth` | Jobs queued or running across the worker pool: everything a new arrival waits behind |
| `predicted_wait_ms` | What the node predicts a request arriving now would wait before starting. Refusals are made on this number against the request's remaining budget |
| `mailbox_depth` / `mailbox_predicted_wait_ms` / `mailbox_service_p90_ms` | The same for the queue in front of the node's own coordinator of requests: how many wait, for how long, and how long one takes at the 90th percentile |

`dial_failures`, `ping_failures` (connections closed because the peer stopped answering), `bootstrap_successes`
(seeds dialed at the start, reached or not) and `routing_updates` count since the node started.

`queue_depth` and `predicted_wait_ms` are omitted on a node with no worker pool, the `mailbox` fields on one with
no request timeout. Under load
the same body reads, for example, `"read_pool_abandoned": 28, "queue_depth": 449,
"predicted_wait_ms": 805` — which is the arithmetic behind a `503` saying `a 803ms backlog
against a 1000ms request`.

Every `/_admin/*` route below reads and changes **the node that receives it**, with its own shards, and no other.
On a cluster, send the request to each node.

#### Worker Pool
Per-worker queue and dispatch state, and where refusals are being made.

```bash
GET /_admin/workers
```

**Example:**
```bash
curl -s http://localhost:9480/_admin/workers
```

**Response:**
```json
{
  "pinning_requested": false,
  "pinned_workers": 0,
  "core_aligned": false,
  "worker_count": 8,
  "workers": [
    {
      "id": 0,
      "queue_depth": 0,
      "queue_capacity": 1024,
      "in_flight": 0,
      "in_flight_capacity": 8,
      "jobs_completed": 0
    }
  ],
  "shards": [
    {
      "shard_id": "0947e593-fd62-445e-af4d-e61c5faee93d",
      "ordinal": 0,
      "serving": true,
      "target_core_id": 0
    }
  ],
  "dispatch": {
    "affine_sends": 0,
    "affine_full_fallbacks": 0,
    "round_robin_sends": 0,
    "actor_mailbox_fallbacks": 0,
    "abandoned": 0,
    "refused_at_admission": 0,
    "jobs_dropped": 0
  },
  "broadcasts": {
    "sent": 0,
    "nodes_failed": 0
  }
}
```

A worker has two queues, one for searches and other reads and one for writes, bulk requests and
deletes, each holding half of `queue_capacity`; `queue_depth` counts both. Writes may hold three
quarters of a worker's `in_flight_capacity`, and a worker that cannot start a write goes on
taking reads, so a stalled or busy writer thread does not hold searches back; a full write queue
refuses writes alone.

`workers[]` is the balance check: an even `jobs_completed` row with a bad p99 is a different
problem from a lopsided one, and `in_flight` at `in_flight_capacity` means the worker is the
bottleneck. `jobs_completed` over the run is also how to measure this node's real service rate,
which is the number `check-config`'s `overload` rule asks you to compare against.

`broadcasts` is what this node asked of the whole cluster: `sent` counts the searches and
listings it sent to every node, `nodes_failed` the nodes that answered one with an error or not at
all.

`dispatch` says where work went, and where it was refused:

| Counter | Meaning |
|---------|---------|
| `affine_sends` / `round_robin_sends` | Jobs routed by shard affinity against ordinary round-robin |
| `affine_full_fallbacks` | Affine target was full, so the job went elsewhere |
| `actor_mailbox_fallbacks` | Worker queues were full and the job took the overflow path |
| `refused_at_admission` | Refused at the door, before a body was read, on the predicted wait |
| `abandoned` | Refused at a worker on dequeue, because the budget could no longer cover the work |
| `jobs_dropped` | Jobs that left the pool without finishing. **Expected to be `0`** — see below |

Under overload the first of those two should dominate: refusing at the door costs a comparison,
while refusing at a worker means the request already paid for its body, its parse, a permit and
a channel hop. A run shedding mostly at `abandoned` means requests are getting past the door —
worth reporting rather than tuning around.

These counters, not the log, are the record of shedding. A refused request — `503`, `408` or
`429` — writes no line of its own: refusals are summarised in one `WARN` per 10 seconds on the
target `cameodb::http_server::shed`, the first at once, so an overload cannot turn into a log
flood. A node started without `RUST_LOG` filters at `ERROR` and prints no summary; run at
`RUST_LOG=warn` or above to see it. A `503` that is not load shedding — an unreachable peer, a
schema the cluster cannot agree — still logs at `ERROR` with its reason.

**`jobs_dropped` is a defect signal, not a tuning dial.** A job that reaches a worker either
finishes or is counted here; anything other than `0` means an operation stopped without
completing — it was dropped, it panicked, or it ran so far past its budget that the pool
reclaimed its slot to stay alive. Each of those is a bug to report, with the node's logs from
the same window, rather than something to configure around. A non-zero reading is also worth
acting on quickly: the counter exists because the failure it reports used to be silent until the
node stopped serving altogether.

**Reading the counters together, when something looks wrong.** `round_robin_sends` minus the
summed `jobs_completed` is *not* a leak measure once anything is being shed: a job refused at
dequeue is sent and never completed, by design, so that difference legitimately equals
`abandoned`. The three numbers that mean work was lost are `in_flight` (which must fall back to
`0` on an idle node), `queue_depth`, and `jobs_dropped`. An idle node reporting a non-zero
`in_flight` has lost slots, and a node whose `in_flight` sits at `in_flight_capacity` while
`jobs_completed` stops moving has lost all of them.

#### Memory Statistics
Get process memory and jemalloc allocator statistics.

```bash
GET /_admin/memory
```

**Example:**
```bash
curl -s http://localhost:9480/_admin/memory
```

**Response (Linux with jemalloc):**
```json
{
  "process": {
    "vm_rss_kb": 46208,
    "vm_size_kb": 2150400,
    "rss_anon_kb": 39000,
    "rss_file_kb": 7208,
    "vm_data_kb": 123000,
    "threads": 12
  },
  "jemalloc": {
    "allocated": 33554432,
    "active": 41943040,
    "resident": 47349760,
    "metadata": 1048576,
    "retained": 8388608
  },
  "indexes": {
    "open": 4,
    "cap": 32,
    "per_shard": [{"shard_id": "5410dcfd-…", "open": 1, "cap": 8}]
  }
}
```

`indexes` says how many index files are open on this node, and how many may be: `limits.max_open_indexes`, `0` for
no limit. The purge below reports it too.

> **Note:** Fields vary by platform. macOS and Windows provide `vm_rss_kb`, `vm_size_kb`, and `threads`. Linux additionally provides `rss_anon_kb`, `rss_file_kb`, `rss_shmem_kb`, `vm_data_kb`, `vm_swap_kb`, and jemalloc-native stats (when jemalloc is enabled). Fields that cannot be determined on a platform are omitted.

#### Memory Purge
Trigger a jemalloc memory purge to return dirty pages to the OS.

```bash
POST /_admin/memory/purge?force=<bool>
```

**Parameters:**
- `force` (query, optional, default: `false`): When `true`, performs an aggressive purge that bypasses decay timers and immediately purges all dirty and muzzy pages. When `false`, uses decay-based purge respecting `dirty_decay_ms` / `muzzy_decay_ms`.

**Example (decay-based purge):**
```bash
curl -s -X POST http://localhost:9480/_admin/memory/purge
```

**Example (aggressive purge):**
```bash
curl -s -X POST 'http://localhost:9480/_admin/memory/purge?force=true'
```

**Response:**
```json
{
  "process": {
    "vm_rss_kb": 46208,
    "vm_size_kb": 2150400,
    "threads": 12
  },
  "process_after_purge": {
    "vm_rss_kb": 32100,
    "vm_size_kb": 2150400,
    "threads": 12
  },
  "jemalloc": {
    "allocated": 33554432,
    "active": 41943040,
    "resident": 32833536
  },
  "indexes": {"open": 4, "cap": 32, "per_shard": […]},
  "purge_result": 0
}
```

> **Note:** `purge_result` is `0` on success, non-zero jemalloc `mallctl` error code on failure. `process_after_purge` shows memory state after the purge. On non-Linux platforms, jemalloc and `purge_result` are omitted.

#### Index Commit
Force an index writer commit across all of the node's shards for the given index. `errors` names each shard
that failed: `[{"shard_id": "…", "error": "…"}]`.

```bash
POST /_admin/index/{index}/commit
```

**Example:**
```bash
curl -s -X POST http://localhost:9480/_admin/index/books/commit
```

**Response:**
```json
{
  "index": "books",
  "shards_total": 4,
  "shards_committed": 4,
  "errors": []
}
```

#### Merge Index Segments
Merge each shard's segments of the index into one, dropping the documents deleted from it. A
delete only marks a document dead in its segment; its disk comes back when the segment is
merged, and after a large delete the automatic merging may not get to it for a long time, or
ever for segments past ten million documents.

```bash
POST /_admin/index/{index}/merge
```

**Example:**
```bash
curl -s -X POST http://localhost:9480/_admin/index/books/merge
```

**Response:**
```json
{
  "index": "books",
  "shards_total": 4,
  "shards_merging": 4,
  "shards_unchanged": 0,
  "segments": 19,
  "live_docs": 1300000,
  "deleted_docs": 849894,
  "bytes_before": 655756029,
  "errors": []
}
```

The request commits the index, starts a merge on every shard and returns: the report is what
the merges started from. They finish in the background, on Tantivy's merge threads, so writes
and searches carry on meanwhile; each shard logs `Merge complete` with `mb_before` and
`mb_after` when its merge ends. `shards_unchanged` counts shards with nothing to merge — one
segment with no deletes, or none of this index — so asking again until every shard is
unchanged is how to wait for the merges from outside.

A merge needs free disk for the merged segment while it runs, up to the size of the documents
it keeps. A shard reported under `errors` was already merging some of those segments on its own;
asking again once that merge ends merges the rest. Measured locally: 150 MB per shard with 40%
of its documents deleted went to 95 MB in about 2.4 s, inserts unaffected meanwhile.

This is the index files only. The documents themselves are held in redb, which never returns
deleted space while the node runs; see `cameodb compact` in DEPLOYMENT.md.

To have deleted documents given back without asking, set `[search] reclaim_deleted_ratio`
([CONFIGURATION.md](CONFIGURATION.md)): every segment whose deleted share passes it is rewritten on its own after
the commit that made the deletes count.

#### Evict Index Writer
Evict the index writer from cache for the given index, freeing its memory.

```bash
POST /_admin/index/{index}/evict-writer
```

**Example:**
```bash
curl -s -X POST http://localhost:9480/_admin/index/books/evict-writer
```

**Response:**
```json
{
  "index": "books",
  "shards_total": 4,
  "writers_evicted": 4,
  "writers_missing": 0,
  "errors": []
}
```

#### Audit Trail
Return the most recent audit records, newest first. Requires `[security.audit] enabled = true`;
on a node without it, `records` is empty and `enabled` is `false`.

```bash
GET /_admin/audit?limit=<1..1000>       # default 100
```

**Example:**
```bash
curl -s -H "Authorization: Bearer $ADMIN_KEY" \
  'http://localhost:9480/_admin/audit?limit=50'
```

**Response:**
```json
{
  "enabled": true,
  "dropped": 0,
  "count": 3,
  "records": [
    {
      "ts": "2026-08-10T09:14:02.331Z",
      "event": "http",
      "outcome": "allowed",
      "key_id": "k_1c8e",
      "label": "analyst",
      "role": "reader",
      "peer": "10.0.4.19",
      "method": "POST",
      "path": "/api/customers/search",
      "index": "customers",
      "status": 200
    },
    {
      "ts": "2026-08-10T09:14:00.000Z",
      "event": "write_stats",
      "outcome": "allowed",
      "key_id": "k_7f3a",
      "label": "ingest-pipeline",
      "role": "writer",
      "index": "docs",
      "ops": 48213,
      "errors": 2,
      "window_start": "2026-08-10T09:13:50.000Z"
    },
    {
      "ts": "2026-08-10T09:13:58.104Z",
      "event": "mcp_tool",
      "outcome": "denied",
      "key_id": "k_1c8e",
      "label": "analyst",
      "role": "reader",
      "tool": "search_index",
      "index": "payroll",
      "reason": "this key is not permitted on index 'payroll'"
    }
  ]
}
```

`dropped` is the running count of records lost to a full writer queue since the node started;
a non-zero value means the window shown is incomplete, and a record with `"event": "gap"` marks the place. Reads, MCP tool calls, admin actions
and refusals of a valid key are recorded individually; writes, health checks and
unauthenticated refusals arrive as counted `*_stats` records. Reading this endpoint is itself
recorded. Field-by-field detail is in [CONFIGURATION.md](CONFIGURATION.md).

#### 🔑 Keys Without Tenants

Mint and revoke keys for users and agents on a running node, each scoped by its own
`allowed_indexes` — no tenant involved. The keys live in the one file `[security.managed_files]
keys` names (see the configuration guide), which the node writes once the loader startup uses has
read the configuration with the change made; one it refuses is never written.

Every route needs `key-manage` — the `provisioner` role, or `admin` — held without
`allowed_tenants` and outside a tenant: a key bounded to some tenants, or a tenant's
administrator, manages those tenants only (`403` here). The API mints no `provisioner` here: one
with no tenant would manage every tenant (`403`).

| Method | Path | |
|--------|------|---|
| `GET` | `/_keys` | The file's keys and `revision` |
| `POST` | `/_keys` | Mint a key: `role` (`maintainer`, `writer` or `reader`), `label`, `allowed_indexes`, `index_overrides`, `expires_at`, `limits` |
| `PATCH` | `/_keys/{key_id}` | Change a key in place — `allowed_indexes`, `disabled`, `expires_at`, `limits`; the holder keeps the key |
| `DELETE` | `/_keys/{key_id}` | Revoke a key, from its next request on |

**These keys are this node's.** On a cluster, send every change to every node, a revocation above all: a key
revoked or suspended on one node still works on the others.

**Example:**
```bash
curl -s -X POST http://localhost:9480/_keys \
  -H "Authorization: Bearer $PROVISIONER_KEY" -H "Content-Type: application/json" \
  -H 'If-Match: 0' \
  -d '{"role": "writer", "label": "jane@company.com", "allowed_indexes": ["docs-*"]}'
```

**Response** (`201`, with `POST /_tenants/{tenant}/keys` the only responses that carry a key):
```json
{"key": "cameo_v1_…", "key_id": "b9b140f4", "revision": 1}
```

A key without `allowed_indexes` reaches every index, as any key without the list does — tenants'
indexes included: a tenant's scope bounds its own keys and reserves nothing from keys with no
tenant, so naming a tenant's index here is how it is shared. The file's `revision` starts at `0`
before the first key; send it as `If-Match` to have a change refused with `412` if the file changed
in between. `admin` and `provisioner` keys are refused (`403`), and so is a `maintainer` without
`allowed_indexes`, which could drop every index; an `allowed_indexes` pattern the loader does not
take is `400`, and so is an `index_overrides` entry no index can match (an override takes a name, a
prefix or an `@group`). Both may name groups as `@group`. The `key_id` returned is held by no other
key on the node. `PATCH` takes what the tenant route below takes — see "Suspending a key, and a
key that expires". A missing key is `404` with `"code": "key_not_found"`, and without a `keys` file
configured every request here answers `409`, `GET` included. A revocation answers `200` with the keys that remain.
A key is listed with its scope in words, as `indexes`.

#### 🏢 Tenants and Their Keys

Create tenants, mint and revoke their keys, on a running node. Each managed tenant is one file
where `[security.managed_files] tenant` says (see the configuration guide). The node writes it once
the loader startup uses has read the configuration with the change made; one it refuses is never
written. A tenant written by hand is listed and never changed (`409`). So is a file of the node's
that a hand edit left with something the loader refuses: the `409` says what, and the file is as you
left it.

Every route needs `key-manage` — the `provisioner` role, or `admin`. A key with
`allowed_tenants` reaches only those tenants (`403` otherwise), sees only them in a listing, and
may scope a tenant only to indexes named after it (`{tenant}-…`). These routes are not under
`/_admin`, so they are mounted under every profile, `external` included.

**A tenant's administrator** is a `provisioner` key that carries `tenant`: the company manages
its own people through it. It reaches its own tenant and no other: `GET /_tenants/{tenant}`, and
minting, re-scoping and revoking the tenant's keys — up to `maintainer`, and other
administrators of the tenant, so it rotates its own. One whose key expires makes no administrator
that outlasts it: another it mints, resumes or extends has an `expires_at` no later than its own
(`403`). The other keys it mints are not held to that. What widens a reach stays the provisioning
service's, and the administrator is refused it (`403`): `PUT` and `DELETE /_tenants/{tenant}`,
adoption and release, `/_keys` and `/_groups`. It reads and writes no data; a person who also
maintains data holds a `maintainer` key as well. The service mints the first one:

```bash
curl -s -X POST http://localhost:9480/_tenants/acme/keys \
  -H "Authorization: Bearer $PROVISIONER_KEY" -H "Content-Type: application/json" \
  -d '{"role": "provisioner", "label": "it@acme.com"}'
```

**A change applies on the node that received it**: on a cluster, send it to every node. An
adoption or a release is the exception: a schema change, stored on every node.

| Method | Path | |
|--------|------|---|
| `GET` | `/_tenants` | Every tenant the caller may manage |
| `PUT` | `/_tenants/{tenant}` | Create, or change `max_indexes`, `max_bytes`, `max_keys`, `allowed_indexes`, `read_shares`, `disabled`, `limits` |
| `GET` | `/_tenants/{tenant}` | Settings, keys, the indexes it owns, and its `usage` on this node |
| `DELETE` | `/_tenants/{tenant}` | The tenant and its keys, answered `204` with no body; `409` while it owns an index, or a key outside its file names it |
| `POST` | `/_tenants/{tenant}/keys` | Mint a key: `role` (`provisioner`, `maintainer`, `writer` or `reader`), `label`, `allowed_indexes`, `index_overrides`, `expires_at`, `limits` |
| `PATCH` | `/_tenants/{tenant}/keys/{key_id}` | Change a key in place — `allowed_indexes`, `disabled`, `expires_at`, `limits`; the holder keeps the key |
| `DELETE` | `/_tenants/{tenant}/keys/{key_id}` | Revoke a key, from its next request on |
| `PUT` | `/_tenants/{tenant}/indexes/{index}` | Adopt an index no tenant owns |
| `DELETE` | `/_tenants/{tenant}/indexes/{index}` | Release an index the tenant owns; the index stays, owned by nobody |

**Example:**
```bash
curl -s -X PUT http://localhost:9480/_tenants/acme \
  -H "Authorization: Bearer $PROVISIONER_KEY" -H "Content-Type: application/json" \
  -d '{"max_indexes": 20}'

curl -s -X POST http://localhost:9480/_tenants/acme/keys \
  -H "Authorization: Bearer $PROVISIONER_KEY" -H "Content-Type: application/json" \
  -H 'If-Match: 1' \
  -d '{"role": "writer", "label": "jane@acme.com"}'
```

**Response** (`201`, the only response that ever carries a key):
```json
{"key": "cameo_v1_…", "key_id": "ca432e14", "tenant": "acme", "revision": 2}
```

A tenant's response carries its `revision`, which rises by one with every change. Send it back
as `If-Match` to have a change refused with `412` if someone changed the tenant in between.

- **Names.** A tenant the node creates is letters, digits, `.`, `_` and `-`, starting with a
  letter or digit, at most 64 characters (`400` otherwise) — it becomes a file name.
- **Defaults.** A new tenant without `allowed_indexes` is scoped to `["{tenant}-*"]`, as a
  tenant written in a file without them is, and the tenant's view reports that scope. On a
  change, an omitted field keeps its value. A key without `allowed_indexes` has its tenant's
  whole scope; one reaching past it is refused `400`, as is anything else the loader refuses —
  a scope overlapping another tenant's, for one.
- **No escalation.** The API mints `maintainer`, `writer` and `reader` keys, and a tenant's
  administrator (`provisioner`), always in the route's tenant; `admin` is `403`. A tenant's maintainer declares,
  changes and drops indexes within the tenant's scope; each index it declares is the tenant's
  and counts against `max_indexes`. A listing shows each key's `key_id`, `label`,
  `role` and scope, never a digest.
- **`max_keys`.** The most keys the tenant's file may hold, `0` (the default) unlimited. A mint
  past it is `403`; revoking a key frees its place. Every change rewrites the tenant's file and
  reloads the key ring, so a tenant minting without end would slow both for every tenant.
- **Changing a key's indexes.** `PATCH /_tenants/{tenant}/keys/{key_id}` takes
  `{"allowed_indexes": [...]}`, never empty and never `null`, and rewrites the key in place: the
  holder keeps the key, and the new list holds from its next request. It must lie within the
  tenant's scope (`400`) and the caller's own (`403`).
- **Suspending a key, and a key that expires.** The same `PATCH` takes `disabled` and
  `expires_at` too, and `limits` — any of the four, at least one (`400` with none); one left out keeps its
  value. `{"disabled": true}` suspends the key: it is refused `403`, saying so, until
  `{"disabled": false}` resumes it, the same key. `expires_at` is an RFC 3339 instant
  (`2027-03-31T23:59:59Z`, any offset; a malformed one is `400`), from which the key is refused
  `401`; `null` removes it, and one already past ends the key at once, leaving it listed until
  revoked. A mint takes `expires_at` too, refused `400` when already past. Both are checked as the
  key authenticates, against the clock of the node it reaches, with no sweep; an OAuth token
  minted from the key is refused with it, and none is issued for it. A key never suspends itself,
  nor sets, changes or removes its own expiry (`403`): another key that manages it does. A caller
  with its own `allowed_indexes` resumes a key, or puts off or removes its expiry, only when that
  key reaches nothing outside them (`403`), as when it mints one; suspending it or bringing its
  expiry forward is not bounded so. Listings show `"disabled": true` and `expires_at` (UTC) on the
  keys that have them.
- **Suspending a tenant.** `PUT /_tenants/{tenant}` with `{"disabled": true}` refuses every key
  of the tenant, its administrator's included, with `403` naming the tenant, until
  `{"disabled": false}` resumes it. Its keys, scope, quota and indexes stay as they are. The
  tenant's view shows `"disabled": true` while it is suspended. A caller with its own
  `allowed_indexes` resumes a tenant only when its scope and read shares lie within them (`403`).
  A tenant's administrator,
  suspended with it, cannot resume it: that is the provisioning service's.
- **Rates.** `limits` takes the rates of `[security.limits]` — `tool_calls_per_minute`,
  `tool_call_burst`, `write_documents_per_minute`, `write_burst` — on a key (mint and `PATCH`,
  `null` returning it to the node's defaults) and on a tenant (`PUT`, `{}` removing it). A
  key's replace the node's default for it; a tenant's are one bucket its keys share. A key's
  rate past its tenant's, a tenant lowered below one of its keys', and a burst without its
  rate are `400`. A tenant's administrator sets its keys' rates within the tenant's, or the
  node's default where the tenant sets none (`403`), and never the tenant's own. Listings show
  `limits` where set. See the configuration guide, "Rates per key and per tenant".
- **Read shares.** `read_shares` lists indexes past the tenant's scope — names, prefixes,
  `@group`s — that every key of the tenant may read and never change: a write, a schema change
  or a drop there is `403`, naming the share. They must lie within the caller's own
  `allowed_indexes` (`403`), and a key bounded by `allowed_tenants` sets them only with
  `allowed_indexes` of its own. A tenant's administrator sets none. `[]` removes them; a share
  naming an unknown group is `400`. Two tenants may share one index.
- **Usage.** `GET /_tenants/{tenant}` adds `usage`: `indexes`, how many of those it owns this node holds, and `bytes`,
  what they occupy on the node that answered — Tantivy and redb, measured as the response is
  made, what `max_bytes` is checked against there.
- **Not configured.** Without `[security.managed_files] tenant` every change answers `409`
  saying so.
- A missing tenant answers `404` with `"code": "tenant_not_found"`, a missing key
  `"code": "key_not_found"`.

**Adopting an index.** An index belongs to the tenant of the key that created it, and no later
write or schema change moves it. One loaded by the operator, or by a key with no tenant, belongs
to nobody: its bytes count against no tenant and no tenant lists it. `PUT
/_tenants/{tenant}/indexes/{index}` gives such an index to the tenant, and `DELETE` takes it
back; the index and its documents stay as they are.

```bash
curl -s -X PUT http://localhost:9480/_tenants/publisher/indexes/bulletin_hr \
  -H "Authorization: Bearer $PROVISIONER_KEY"
```
```json
{"acknowledged": true, "index": "bulletin_hr", "tenant": "publisher", "version": 4, "nodes": 3, "unchanged": false}
```

- **Scopes.** The caller must reach the index (`403`), as on every route naming one, and the
  tenant's `allowed_indexes` must reach it too (`400`), so its own keys can use what it owns. A
  key with `allowed_tenants` adopts only into those tenants.
- **Ceilings.** An adoption counts against `max_indexes` as a new index does, and one that would
  take the tenant's indexes past `max_bytes` is refused; both are `403`. The bytes are measured
  at the adoption, on the node that receives it. Raise the ceiling first.
- **Another owner.** An index another tenant owns is `409` both ways. A transfer is a release
  by its owner and then an adoption, two steps with a record each in the audit trail.
- **Once.** The same request made again answers `200` with `"unchanged": true` and writes
  nothing. A release of an index nobody owns does the same.
- **Every node.** The change is a schema change that moves the owner alone, stored on every node
  at one version (`503` while a node cannot be reached, as for `PUT /_config`). A missing index
  is `404`.

#### 🗂️ Groups of Indexes

Gather indexes under one name that keys and tenants name `@group` in their scopes (see
[Groups of indexes](CONFIGURATION.md#groups-of-indexes-securitygroups)). The node writes them to
the file `[security.managed_files] groups` names, once the loader has read the configuration with
the change made; one it refuses is never written. A group defined anywhere else is listed and never
changed (`409`).

Every route needs `key-manage` held without `allowed_tenants` (`403`): a group reaches keys of
every tenant. A caller with its own `allowed_indexes` sees and changes only groups lying wholly
inside them, before and after the change.

| Method | Path | |
|--------|------|---|
| `GET` | `/_groups` | Every group the caller's scope covers, and the file's `revision` |
| `GET` | `/_groups/{group}` | The group as written, and what it reaches |
| `PUT` | `/_groups/{group}` | Create the group, or replace its list: `{"indexes": [...]}` |
| `DELETE` | `/_groups/{group}` | Remove it; `409` while a key, a tenant or another group names it |

The file is this node's: on a cluster, send every change to every node.

**Example:**
```bash
curl -s -X PUT http://localhost:9480/_groups/bulletin \
  -H "Authorization: Bearer $PROVISIONER_KEY" -H "Content-Type: application/json" \
  -H 'If-Match: 0' \
  -d '{"indexes": ["bulletin_hr", "bulletin_it"]}'
```

**Response:**
```json
{
  "group": "bulletin",
  "managed": true,
  "revision": 1,
  "indexes": ["bulletin_hr", "bulletin_it"],
  "reaches": ["bulletin_hr", "bulletin_it"]
}
```

`indexes` is the list as written — names, prefixes ending in `*`, and other groups as `@name` —
and `reaches` what it expands to. A change reaches every key and tenant naming the group from the
reload it makes. The file's `revision` starts at `0`; send it as `If-Match` to have a change
refused with `412` if the file changed in between. A name outside the tenant-name rule, an
empty list, an entry no index can match, an undefined `@group` and a group naming itself are
`400`; a missing group answers `404` with `"code": "group_not_found"`. Without
`[security.managed_files] groups` every change answers `409`. A removal answers `200` with the groups that
remain.

A group is a name in a scope only: a search, a write or an admin route takes an index's own name,
never `@group`.

#### 💬 MCP Texts

What an MCP client is told by the node — the instructions, the prompt, the descriptions of tools and
their arguments — listed, replaced and put back while the node runs. The defaults are compiled in;
the node stores only the changes. See
[Editing what an agent is told](MCP.md#editing-what-an-agent-is-told) for the names, the placeholders
and the commands. Every route needs `node-admin`, and is absent while `[mcp] enabled = false`.

| Method | Path | |
|--------|------|---|
| `GET` | `/_mcp/texts` | Every text: `name`, `kind`, `edited`, `revision`, `bytes`, `max_bytes`, `default_changed`; and the `placeholders` one may use |
| `GET` | `/_mcp/texts/{name}` | One in full: the `text` sent now, the `default` it replaces, the last ten revisions as `history` |
| `PUT` | `/_mcp/texts/{name}` | Replace it, `{"text": "..."}`, or put an earlier revision back, `{"restore": 3}` |
| `DELETE` | `/_mcp/texts/{name}` | Send the default again; the edit stays in the history |

**Example:**
```bash
curl -s -X PUT http://localhost:9480/_mcp/texts/tool.search_index.limit \
  -H "Authorization: Bearer $ADMIN_KEY" -H "Content-Type: application/json" \
  -d '{"text": "At most {{max_search_limit}} hits; start with 5."}'
```

**Response:**
```json
{
  "name": "tool.search_index.limit",
  "kind": "argument",
  "edited": true,
  "revision": 1,
  "bytes": 48,
  "max_bytes": 16384,
  "default_changed": false,
  "edited_at": "2026-12-23T10:12:44Z",
  "edited_by": "6eb82d35",
  "warnings": [],
  "nodes": 2
}
```

- **Every node.** The change is applied where it is made and sent to every peer; `nodes` counts
  those that hold it. A node that could not be reached is named in `missed`, with the reason, and
  takes what it missed when it connects again. Two edits of one text made on two nodes at the
  same moment settle on one, the same on every node.
- **Checked.** An empty text, one past its bound (`max_bytes`: 16 KB for the instructions or an
  argument, 32 KB for a tool, 128 KB for a prompt) and an unknown `{{placeholder}}` are `400`, and a
  name no text has `404` with `"code": "text_not_found"`. `warnings` lists what is allowed and worth
  a second look: a placeholder of the default left out, a query form that does not work,
  instructions past 400 words.
- **An edit this version cannot send**, as one naming a placeholder an upgrade took away, is kept
  and agents get the default. `problem` says why, and `unsent` is the edit, to be corrected.
- **Revisions.** Each change adds one; a text never edited is at `0`. Send it as `If-Match` to have
  the change refused with `412` if the text changed in between. Setting a text to what it already
  is changes nothing, except where `default_changed` is set: it keeps the text beside the new
  default and clears the mark.
- **Rolling upgrade.** A 0.3 node does not take an edit and is reported in `missed`; it has the
  edits once it runs 0.4.

#### 📐 MCP Answer Shapes

What an index answers over MCP to a call that does not say, set for all indexes and for one where it
differs. See [Setting what an index answers](MCP.md#setting-what-an-index-answers) for the settings,
how they combine and the commands. Every route needs `node-admin`, and is absent while
`[mcp] enabled = false`. The search routes of this API are not affected.

| Method | Path | |
|--------|------|---|
| `GET` | `/_mcp/shapes` | Every shape that is set, and the node's `defaults` for `limit` and `hints` |
| `GET` | `/_mcp/shapes/{index}` | One: the `shape` set, the settings `in_effect` with those of `*`, `warnings`, the last ten revisions as `history`. An index with nothing set answers revision 0 |
| `PUT` | `/_mcp/shapes/{index}` | Replace it whole, `{"shape": {...}}`, or put an earlier revision back, `{"restore": 3}` |
| `DELETE` | `/_mcp/shapes/{index}` | Set nothing; what was set stays in the history |

`{index}` is an index, which need not exist yet, or `*` for all of them.

| Setting | Type | |
|---|---|---|
| `fields` | array of strings | Fields of a hit; at most 100, and not on `*` |
| `limit` | integer | Hits returned, from 1 to the node's `max_search_limit` |
| `chars` | integer | Characters kept of each string in a hit, from 1 |
| `note` | string | Returned with the index's answers, up to 2,000 bytes; `""` for none where `*` has one |
| `hints` | boolean | Whether `describe_index` returns `query_hints` and `tokenizer_hints` |

**Example:**
```bash
curl -s -X PUT http://localhost:9480/_mcp/shapes/books \
  -H "Authorization: Bearer $ADMIN_KEY" -H "Content-Type: application/json" \
  -d '{"shape": {"fields": ["title", "author", "year"]}}'
```

**Response:**
```json
{
  "index": "books",
  "revision": 1,
  "shape": {"fields": ["title", "author", "year"]},
  "edited_at": "2026-12-23T14:02:10Z",
  "edited_by": "6eb82d35",
  "in_effect": {"fields": ["title", "author", "year"], "limit": 5, "chars": 300},
  "warnings": [],
  "nodes": 2
}
```

`nodes`, `missed`, `If-Match` and two edits made at once are as for the [texts](#-mcp-texts). A
setting this version does not know, and one out of its range, is `400`. `warnings` names an index
this node does not have, and fields the index does not have or no hit carries.

#### 🖥 Studio's Files

The files `/studio/` serves, replaced or added to on every node. See
[Changing Studio's files](CONFIGURATION.md#changing-studios-files) for the commands, when changed files
are switched off, and what they may hold. Every route needs `node-admin`, and is absent while
`[studio] enabled = false`.

| Method | Path | |
|--------|------|---|
| `GET` | `/_studio/files` | Every file: `name`, `bytes`, `built_in`, `changed`; and the last ten sets as `history`. `?content=changed` adds what each holds, `?content=built_in` gives the files the node came with instead |
| `PUT` | `/_studio/files` | Replace all changed files, `{"files": {...}}`; put an earlier set back, `{"restore": 3}`; or serve a set that is switched off, `{"accept": true}` |
| `DELETE` | `/_studio/files` | Serve the files the node came with; the changed ones stay in the history |

```bash
curl -s -X PUT http://localhost:9480/_studio/files \
  -H "Authorization: Bearer $ADMIN_KEY" -H 'Content-Type: application/json' \
  -d '{"files": {"custom.css": ":root { --accent: #c26d00; }"}}'
```

```json
{
  "revision": 1,
  "served": true,
  "fingerprint": "5f0c…",
  "max_bytes": 524288,
  "files": [
    {"name": "ui.js", "bytes": 23399, "built_in": true, "changed": false},
    {"name": "custom.css", "bytes": 28, "built_in": true, "changed": true}
  ],
  "history": [],
  "edited_at": "2026-12-24T09:12:44Z",
  "edited_by": "6eb82d35",
  "warnings": [],
  "nodes": 2
}
```

- **`files` is the whole set.** A file left out is the node's own again, one that is as the node came
  with it is not kept, and none left is a reset. Text goes in as a string, anything else as
  `{"base64": "…"}`, and comes back the same way.
- **`served`** is there when files are changed. Where it is `false`, `why_not` is `upgraded`,
  `made_without_key` or `problem`, and `problem` says it in words.
- **`fingerprint`** tells the files this node came with from another version's, `custom.css` aside.
  `made_over`, there when one of them is replaced, is the one the changed files were made over. A
  `PUT` may carry the `fingerprint` its files were made from, and is `409` on a node with others.
- `nodes`, `missed`, `If-Match` and two edits made at once are as for the [texts](#-mcp-texts). A set
  that cannot be served is `400`, with the reason. What can be served and will not work, such as an
  inline script or a style that loads from another host, is in `warnings`.

#### Key Ring Reload
Re-resolve `[[security.api_keys]]` — and any `key_hash_file` they name — from the
configuration file this node booted from, and swap the live key ring without a restart.
SIGHUP drives the same reload.

```bash
POST /_admin/keys/reload
```

**Example:**
```bash
curl -s -X POST -H "Authorization: Bearer $ADMIN_KEY" \
  http://localhost:9480/_admin/keys/reload
```

**Response:**
```json
{
  "enabled": true,
  "source": "/etc/cameodb/cameodb.toml",
  "keys": [
    {
      "key_id": "a1b2c3d4",
      "label": "ops",
      "role": "admin",
      "indexes": "all indexes"
    }
  ],
  "summary": "1 key (1 admin)",
  "not_applied": []
}
```

`not_applied` names `[security]` fields the file changed that a running node cannot adopt —
`security.limits`, `security.audit`, `security.oauth` and `security.implicit_index_creation` are bound at
startup and take effect on restart. `enabled`, the key list and the tenant quotas are the ones that move — a changed
ceiling is checked against the usage already measured; an
`--api-key-hash`/`CAMEODB_API_KEY_HASH` override survives the reload, since it never came
from the file.

A `400` means the reload was refused — `details` carries the reason (a file the node would
refuse to boot with, or a result that leaves no key holding `node-admin`) — and the previous
ring is still in effect.
