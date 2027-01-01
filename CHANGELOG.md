# Changelog

All notable changes to CameoDB are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **A modern books example.** `examples/data/books_modern.tsv.gz` holds 34,254 books up to 2026,
  each with author, publication date and summary, and with genres, publisher, language, pages,
  ISBN, series, setting, subjects, characters, awards and ratings where the sources state them. It
  loads with `cameodb client data load`, or with `examples/ingest_books_modern.py`, which also
  describes the fields for agents. `tools/books-dataset` builds it from Wikipedia, Wikidata and
  Open Library. The examples README now names the licence of both book files, CC BY-SA.

- **Homebrew installs CameoDB on macOS.** `brew install cameodb/tap/cameodb` puts the program, a
  config and its directories in place on Apple Silicon, and `brew services start cameodb` runs it
  at login, started again after a failure. The config it installs keeps the node to the Mac it runs
  on: profile `local`, on `127.0.0.1`. An upgrade keeps an edited config. See DEPLOYMENT, "macOS:
  Homebrew".

### Fixed

- **A node no longer runs out of open files after a few indexes.** It ran under the limit it was
  started with, which is 256 for a service on macOS: there, writes failed with "Too many open
  files" from the tenth index on. It now raises the limit to the highest the system lets it have,
  at startup, as do `compact` and `migrate`. This concerns Linux too, where systemd starts a
  service at 1,024. The node logs its limit, with a warning when that is under 4,096.

## [0.4.0] - 2026-12-29

**Upgrading from 0.3: the data directory is upgraded in place, and a 0.3 node cannot read it
afterwards.** Each shard's one `store.redb` becomes a file per index, in the index's directory,
and the index directories move up out of `indices/`. The node does this itself on its first
start, shard by shard, or ahead of it with the node stopped, by `cameodb migrate`. Each shard's
file becomes the file of its largest index by a rename; the other indexes are copied into files
of their own, so the upgrade needs free disk for those copies only. Stopped at any point, the
upgrade carries on at the next start. Take a backup with the node stopped if you may need to go
back; a 0.3 node started on upgraded data finds none of it, and the shard is then refused until
what that node wrote is moved away. The layout is each node's own, so a cluster can be upgraded
one node at a time. See
DEPLOYMENT, "Upgrading data from 0.3: one file per index".

### Added

- **Groups of indexes.** `[security.groups.<name>] indexes = [...]` gathers index names,
  prefixes and other groups under one name, which a key's or a tenant's `allowed_indexes`, a
  provisioner's own and `index_overrides` name `@name`. Indexes named before any convention are
  gathered without a rename, and a change to a group reaches every key and tenant naming it at
  the reload it makes. Groups are expanded when the keys load, so a request costs what it did;
  listings show `@name`. Tenant scopes are checked for overlap on what their groups expand to. A
  cycle, an undefined group, an empty group and a group defined twice are refused at startup.
  - **`/_groups`** (`GET`, and `GET`/`PUT`/`DELETE /_groups/{group}`) manages them in the file
    `[security.managed_files] groups` names, with the revision, `If-Match` and rollback of the
    other managed files. A group still named is not deleted (`409`, naming who names it); a
    provisioner bounded by `allowed_tenants` reaches no group, and one with `allowed_indexes`
    only groups wholly inside them.
  - **`cameodb client groups list|show|put|delete`**, and the SDK's `list_groups`, `get_group`,
    `put_group` and `delete_group`.
  - A group is a name in a scope only: requests still name an index by its own name.

- **System indexes.** An index named `_<name>`, such as `_notes`, is one an application or the
  node keeps for itself. It is stored, searched, compacted and answered from every node as any
  index is, in `_system/<name>/` of each shard. No write creates it: it is declared with `PUT
  /api/_notes/_config`. A key reaches it, and sees it listed over HTTP and MCP, only when its
  `allowed_indexes` or its tenant's names it; a key with no list does not, whatever its role.
  `allowed_indexes = ["*", "_notes"]` is every ordinary index and that one: `*` is taken there,
  and still refused where no system index is named beside it. A provisioner grants one only when
  its own list names it. Before, a name starting with `_` was refused.

- **How long a description may be is a setting.** `[mcp] max_index_description_chars` (512) and
  `max_field_description_chars` (200), with a flag and an environment variable each, bound the
  descriptions `PUT /api/{index}/_config` accepts; both were fixed at those values. A refusal
  names the setting. Stored descriptions are not checked again, so lowering a limit changes no
  index. `cameodb check-config` prints both.

- **What an agent is told, edited without a build.** The instructions an MCP client receives, the
  prompt, and the description of every tool and argument have names, and any of them can be
  replaced while the node runs, with **`cameodb mcp list|show|set|restore|reset`** or
  **`/_mcp/texts`** (`GET`, and `GET`/`PUT`/`DELETE /_mcp/texts/{name}`; an `admin` key). The
  defaults stay compiled in and the node stores only what was changed, in `_system/store.redb`
  under its first data path, with the last ten revisions of each text to go back to. An edit is
  applied on every node of a cluster, and a node that was down takes it when it connects.
  - A text may use `{{syntax}}` for the query syntax reference and `{{max_search_limit}}`,
    `{{max_array_limit}}`, `{{max_federated_indexes}}` and `{{max_queries}}` for the bounds of the
    node that sends it. An unknown placeholder, an empty text and one past its size bound are
    refused.
  - Tool names, arguments, types and bounds are not texts and cannot be edited. A node with no
    edits sends what it sent before, byte for byte.
  - The SDK's `list_mcp_texts`, `get_mcp_text`, `set_mcp_text`, `restore_mcp_text` and
    `reset_mcp_text`.

- **What an index answers an agent that does not say.** An answer shape sets the `fields`, `limit`
  and `chars` an MCP search uses where its call names none, a `note` returned with the index's
  answers, and whether `describe_index` carries its `hints`. One is set for all indexes, and one
  for any index where it differs, each setting looked up apart; with **`cameodb mcp shape
  list|show|set|restore|reset`** or **`/_mcp/shapes`** (an `admin` key), kept and applied on every
  node as the texts are, from the next call on. An index with nothing set answers as before.
  - The call wins, and `fields: ["*"]` asks for whole documents. An answer names what was filled in
    as `defaults_applied`, and `describe_index` gives the values as `answer_defaults`.
  - `search_across_indexes` takes each index's own `fields`, `chars` and note, and the `limit` set
    for all.
  - The HTTP search routes are not affected.
  - The SDK's `list_answer_shapes`, `get_answer_shape`, `set_answer_shape`, `restore_answer_shape`
    and `reset_answer_shape`.

- **An index adopted by a tenant.** `PUT /_tenants/{tenant}/indexes/{index}` gives an index no
  tenant owns, one loaded by the operator or before its tenant existed, to the tenant, which then
  lists it and counts it against its `max_indexes` and `max_bytes`; `DELETE` releases it, and the
  index stays, owned by nobody. Before, such an index could get an owner only by being dropped
  and loaded again. The change moves the owner alone, through the schema round, so every node
  records it at one version. A release by a tenant that does not own the index is refused
  (`409`), and so is an adoption of an index another tenant owns: a transfer is a release and
  then an adoption, by a tenant whose scope reaches the index. The tenant's `allowed_indexes` must reach the index (`400`), the
  caller must reach it (`403`), and an adoption past either ceiling is refused (`403`). The
  client's `tenants adopt` and `tenants release`, and the SDK's `adopt_index` and
  `release_index`.

- **The `maintainer` role.** It reads, writes, and declares, changes and drops indexes
  (`index-admin`), and neither runs the node nor manages keys; the roles that touch data are
  ordered `admin`, `maintainer`, `writer`, `reader`. Before, declaring a schema or dropping an
  index took `admin`, so an ingestion job that declared its schema needed a key that could run
  the node, and a tenant could not change or drop its own indexes. Every `index-admin` route
  names its index, so a key's and a tenant's scope bound what a maintainer drops; an index a
  tenant's maintainer declares is the tenant's and counts against `max_indexes`, and an
  `index_overrides` entry may hold it to `writer` on some indexes. `keygen --role maintainer`;
  `/_keys` and `/_tenants/{tenant}/keys` mint it, but not for a key that would reach every
  index (`403`); the client's `--role maintainer`.

- **Tenant administrators: a company manages its own keys.** A `provisioner` key that carries
  `tenant` administers that tenant alone. It reads it — `GET /_tenants/{tenant}`, now with
  `usage`, the indexes owned and their bytes on the node that answered — and mints, re-scopes and
  revokes the tenant's keys, up to `maintainer`, and other administrators of the tenant, so it
  rotates its own. Before, every key change went through the provisioning service. What widens
  a reach stays the service's and is refused the administrator (`403`): the tenant's settings,
  its deletion, adoption and release, `/_groups`, `/_keys`, and every other tenant; it reads and
  writes no data. The service mints the first administrator with `POST /_tenants/{tenant}/keys`
  and `"role": "provisioner"`; the API mints a provisioner only into a tenant (`403` in the keys
  file), and `allowed_tenants` on one carrying a tenant is refused at startup.
  - **`PATCH /_tenants/{tenant}/keys/{key_id}`** rewrites a tenant key's `allowed_indexes` in
    place, within the tenant's scope and the caller's, as `PATCH /_keys/{key_id}` does.
  - **`max_keys`** on `[security.tenants.<name>]` and `PUT /_tenants/{tenant}` bounds the keys
    in the tenant's file, `0` (the default) unlimited; a mint past it is `403`.
  - The client's `tenants set-key-indexes`, `tenants put --max-keys` and
    `tenants create-key --role provisioner`; the SDK's `update_tenant_key_indexes`,
    `TenantRequest::max_keys` and `TenantResponse::{max_keys, usage}`.

- **Read shares: a tenant's keys read what it does not own.** `read_shares` on
  `[security.tenants.<name>]`, and on `PUT /_tenants/{tenant}`, gives every key of the tenant
  `read` on indexes past its scope — names, prefixes and `@group`s — and nothing more: a write,
  a schema change or a drop there is `403`, naming the share, whatever the key's role. Before,
  a tenant's keys could not be given a catalogue the service publishes, or another tenant's
  index; only a key with no tenant could read across tenants. Shares are left out of the overlap
  check, so two tenants may read one index, count against no quota and change no owner. A key's
  own `allowed_indexes` may name them and narrows them. They are set within the caller's own
  scope, never by a tenant administrator, and `[]` removes them. Listings and MCP show them. The
  client's `tenants put --read-shares`; the SDK's `TenantRequest::read_shares` and
  `TenantResponse::read_shares`.

- **A key suspended, a key that expires, and a tenant suspended.** `disabled` and `expires_at`
  (RFC 3339) on a key, written by hand or set in place by `PATCH /_keys/{key_id}` and
  `PATCH /_tenants/{tenant}/keys/{key_id}`, which now take any of `allowed_indexes`, `disabled`
  and `expires_at`; a mint takes `expires_at` too, refused when already past. Before, a key was
  either present or revoked: pausing a person meant revoking and re-minting the key they had
  configured, and a fixed-term key ended only when someone remembered to revoke it. A suspended
  key is `403`, an expired one `401`, checked as the key authenticates against the node's clock,
  with no sweep; an OAuth token of either is refused, and none is issued. `disabled` on
  `[security.tenants.<name>]` and `PUT /_tenants/{tenant}` suspends every key of the tenant,
  its administrator's included, and leaves its keys, scope and quota as they were. A key never
  suspends itself, nor changes or removes its own expiry, and a caller with its own
  `allowed_indexes` resumes or extends only a key, and resumes only a tenant, that reaches nothing
  outside them. A tenant administrator whose key expires makes no administrator that outlasts it.
  Listings show both. The client's `keys update` and
  `tenants update-key` (`--suspend`, `--resume`, `--expires-at`, `--no-expiry`, `--indexes`),
  `tenants put --suspend`/`--resume` and `--expires-at` at mint; the SDK's `update_key`,
  `update_tenant_key`, `KeyPatchRequest`, `KeyRequest::expires_at`, `TenantRequest::disabled`,
  and `disabled`/`expires_at` on `ManagedKey` and `TenantResponse`.

- **Rates per key and per tenant, and a client that waits out a `429`.** `limits` on a key and
  on `[security.tenants.<name>]`, taking the four rates of `[security.limits]`, set by hand or
  through `POST`/`PATCH` on the key routes and `PUT /_tenants/{tenant}`. Before, one rate held
  for every caller, so a shared public key, an ingestion key and a person's key had the same
  budget, and a tenant minting keys multiplied its allowance. A key's own rate replaces the
  node's default for it (`0` lifting a meter); a tenant's is one bucket its keys share, charged
  with the key's own, both or neither. A key's rate lies within its tenant's (`400`), a tenant's
  administrator divides its tenant's allowance and raises nothing (`403`), and a reload changing
  a rate keeps the buckets. A stream's `429` names `resume_from_line`. The client and SDK send a
  request refused `429` again after its `Retry-After`, and `data load` resumes a refused batch
  from its resume line, so a limited load slows down instead of failing part-way. A stream that
  fails in the end carries how far it got (the SDK's `stream_stopped`), and a load that stops says
  which lines were not written and which may have been. The SDK's `without_rate_waits` returns the
  `429` instead of waiting, as `cameodb-bench` now does for what it measures. The client's
  `--tool-calls-per-minute`, `--tool-call-burst`, `--write-documents-per-minute` and
  `--write-burst` on `keys create`/`update`, `tenants create-key`/`update-key` and
  `tenants put`, and `--no-limits`; the SDK's `RateLimits`, on the key and tenant requests and
  responses.

- **CameoDB Studio, served by the node** at `/studio/`, compiled into the binary; `/` leads to it.
  Search and browse an index, narrow it by its values and ranges, match a regular expression where
  the index has a `trigram` field, read a record beside the table, look through a schema, and see all
  indexes with their documents and storage, and how to connect to them, in an overview. Dark or
  light. It is for everyone who searches: it changes no document, schema or key.

- **The CameoDB Console, served by the node** at `/console/`, for whoever runs it: a page that takes
  a key with `node-admin`. Studio links to it for that key alone, and it links back. A key that may
  only search is told so.
  - **Its Node page** shows the node's load, memory, shards, workers and storage, refreshed as often
    as you choose.
  - **Its Agents page edits what agents are told and what an index answers them**: the MCP texts,
    checked as they are typed and compared with the default or an earlier revision; and the answer
    shapes, beside what an agent gets with them. Texts whose default an upgrade changed are pointed
    out, and so are edits it made unusable, opened to be corrected. For it, `/_mcp/texts` gives each text's `max_bytes` and an `unsent` edit, and
    `/_mcp/shapes` the node's `defaults`.
  - **Its WebUI page edits Studio's looks**: `custom.css`, shown in the editor's window while it is
    typed and in everybody's Studio once saved. It also shows which files are changed, compares them
    with the node's own, restores an earlier set, and accepts or resets one an upgrade switched off.
  - **Its editors show text in colour**, as it is typed and in comparisons: CSS, JavaScript, HTML and
    SVG with line numbers, each colour a style sheet names underlined in itself; and in the texts for
    agents, names in backquotes and placeholders, one that does not exist marked. Tab and Shift+Tab
    move lines in and out, and Enter keeps the indent; Esc, then Tab, leaves the text.

- **For Studio and the Console:**
  - Their files are public and hold no data. What a page shows it asks of the API, with the key its
    user pastes, which is kept for the browser tab and holds in both.
  - **Studio's files can be changed**, on every node, with no build and no restart: `cameodb studio
    pull|push|status|accept|restore|reset`, `/_studio/files` and the SDK's `studio_files`, with a key
    holding `node-admin`. `custom.css`, empty and loaded last, is for a change of looks. An upgrade
    that brings other Studio files switches changed ones off until an admin accepts them, unless only
    `custom.css` was changed or files only added; and so do keys, on a node where the files were
    changed without one. The Console loads none of them, so a change that broke Studio is undone
    there.
  - **`[studio] enabled` and `[console] enabled`** turn each off by itself, its routes then absent.
    Left out, a node of profile `external` does not serve them and any other does. `check-config` has
    a rule for each.
  - **The node goes by its `[node] label`**, with its short name beside it, `workbench (OUG)`. For the
    pages, `/_cluster/health` tells a key the `node_label`, and in `pages` which of the two it can
    use.
  - Before, Studio was a page of its own project behind a proxy of its own.

- **`cameodb migrate`** upgrades a stopped node's data to this build's layout, ahead of the
  node's first start, and reports each shard it upgraded. It claims the data directories as the
  node does, so it refuses while a node holds them.

- **`cameodb generate-config --profile <local|internal|external>`** writes a configuration that
  meets its profile: an API key and rate limits for `internal`, and TLS, an audit trail and no
  `/_admin/*` as well for `external`. The files it names are listed at its top with the command
  that makes them. Without the option it writes `local`, now stated in the file.

### Changed

- **A query may hold 1,024 clauses.** Each word, phrase, range and regex is one; a longer query is
  refused with `400`, naming the limit. There was none, and 1 MB of words took 2.7 GB of memory on a
  node of 4 shards, so a key that may only read could use up the node's. A set of any length,
  `sku: IN [a b c]`, is one clause, except at a path of a json field and on a `trigram` field, where
  each of its values is one. A phrase of more than 128 words is one for every 128 of them, and a large
  regex several, so the heaviest phrase or regexes a query may hold take about 1 GB on such a node.
  **Check before upgrading:** a client that joins more than 1,024 values with `OR` has to
  send a set, or the node a higher `[search] max_query_clauses` (`--max-query-clauses`,
  `CAMEODB_MAX_QUERY_CLAUSES`; `0` is no limit).

- **A regex over a field's terms is lighter, and more of them run.** `title:/pattern/` is run by an
  automaton of some kilobytes where the one before took hundreds, or megabytes. `/\w+9/` is answered
  four times as fast, and one with `[^\w]` 150 times. `/.*error.{8}/`, `/.{0,60}/` and `/[^\w]{5}/`,
  refused as too large before, run, and so does lazy repetition. What a pattern matches is unchanged.

- A bulk write leaves one line in the log at `info`. Its request, routing and forwarding lines are at
  `debug`.

- **A bulk write to a cluster is faster.** The node that takes it sends the other nodes their
  documents while it writes its own; it did one after the other. On three nodes, batches of 1,000
  documents load 32% faster from one client and 41% from six, and batches of 50 by two thirds.

- **A write stream loads almost three times as fast.** `POST /api/{index}/document/stream` wrote its body 400
  documents at a time, one write after another. While one write is under way it now gathers what
  arrives, up to 4,000 documents or 4 MB, and writes that next. 60,000 small documents go in at
  258,000/s on one node, where 0.3.11 took 91,000/s. The order of the documents, the write rate and the answer are as before, but `batches` in it counts fewer,
  larger writes. A body that arrives slowly is still written as it comes. `[search]
  stream_batch_size` sets the 400; a write takes at most ten times that. Documents of 10 KB and
  more are still written 400 at a time, since those already fill the 4 MB: `_bulk`, or a larger
  `stream_batch_size`, is faster for them.

- **An index of terabytes no longer reads its record of free pages back with every write.** With
  `quick_repair` each commit replaces that record, 128 KB for each GB of a shard's file. One file's
  cache was at most 256 MB, so from about 1 TB a shard, or with less memory, the record did not fit:
  each commit read it back and wrote it more than once, up to three times. A file's cache now grows to four times
  its record, within `total_memory_limit_mb`. On a shard of 1.3 TB a batch of 4 MB reads 4 MB instead
  of 189 and writes 178 MB instead of 324. A node with too little memory for it says so in its log, at
  `warn`; [CONFIGURATION](docs/CONFIGURATION.md) says how much an index needs.

- **Sorting by text, counting values and deleting by query are faster.** The text of a value is
  read from the index together with its neighbours instead of one at a time. On 300,000 documents
  and one node, a page of 1,000 hits sorted by a text field takes 4 ms instead of 42, the 1,000 most
  frequent values of a field 3 ms instead of 38, and a delete by query of 200,000 documents 0.4 s
  instead of 0.9.

- **A bulk write that did not store every document answers `207`, not `200`.** The same for the
  write stream (`document/stream`) and `_bulk/delete`. The reasons were always in `errors`, but
  under a `200` a client that looked at the code alone took the batch as stored. `200` now means
  every document was applied, `207` that `errors` has to be read, and a `4xx` or `5xx` still
  that the request was refused. The body of all three has `status`: `ok`, `partial`, or `failed`
  when nothing was applied. **Check before upgrading:** a client that takes only `200` as success
  now stops on a partial batch, and one that takes any `2xx` still has to read `status`.
- **The nodes of a cluster no longer compare what they hold on a clock.** Each node asked every peer
  for its shard map every 10 s, and for all its schema records and edits every 30 s, whether or not
  anything had changed: 0.7–1.1 MB per node each minute with 1,000 indexes. Two nodes in sync now
  exchange nothing but liveness pings, and what one of them misses is sent as soon as it can take
  it, by another member too when the node it was made on cannot reach it.
- **Health names a connected peer that this node is not in sync with.** A peer that was connected but
  could not be found, or did not answer, was counted as well as any: health said `green` while writes
  to it answered `503`. It is now under `nodes_not_ready` with the reason, and the status is `yellow`
  until the peer holds what this node holds.
- **MCP sessions are swept when their idle timeout runs out**, within a second. They were looked for on a
  clock, every tenth of the timeout, and could outlive it by up to a minute.
- **`cameodb client data load` exits with an error when documents were not written**, once it has
  loaded the rest and printed its totals. It exited `0`, with the count in `failed=`.
- **The packaged configurations meter each caller** — the DEB and RPM's, the Windows
  installer's and the Docker image's. `[security.limits]` there gives one caller (a key, or with
  authentication off an address) half of what an 8-core node sustains, so a runaway caller always
  leaves the other half: 36,000 tool calls and searches a minute with a burst of 6,000, and
  7,200,000 written documents a minute with a burst of 480,000. The rates were measured with `cameodb-bench` on the image's own config:
  77,000 searches a minute over a 500,000-document index and 14.8 million bulk-loaded documents.
  Before, they shipped no limits, so one caller could take the whole node and `check-config`
  warned on `internal`. The built-in default is unchanged, off. **Check before upgrading:** a
  packaged config you never edited, and the Docker image's, is replaced by the new one; a single
  `data load` there writes at most 120,000 documents a second once its burst is spent, about
  four-fifths of what it reached alone. Give an ingestion or service key its own `limits`, or
  raise the defaults. With authentication off behind a reverse proxy, every caller is the
  proxy's one address and shares one allowance, and so is every client of the Docker image
  under Docker Desktop, and every client on the host itself, which arrive from Docker's gateway.

- **A `provisioner` key that carries `tenant` manages that tenant alone**, as its administrator.
  Before, a provisioner's `tenant` changed nothing about which tenants it managed. **Check before
  upgrading:** a provisioning service's key written with a `tenant` now reaches only that
  tenant; remove `tenant` from it.

- **A tenant that declares no `allowed_indexes` is scoped to `<tenant>-*`**, as a tenant made
  through `/_tenants` is, and so is a tenant a key names that has no `[security.tenants]` entry.
  Before, such a tenant only metered, and its keys reached every index their own lists did,
  other tenants' included. **Check before upgrading:** a key of such a tenant whose own
  `allowed_indexes` or `index_overrides` names an index outside `<tenant>-*` now refuses to load,
  as do two such tenants whose names make their scopes overlap (`acme` and `acme-eu`); the
  refusal names the tenant. Give the tenant `allowed_indexes`, or move a key that reads several
  tenants' indexes out of the tenant. `GET /_tenants/{tenant}` reports the scope in force.

- **One redb file per index** (`shard-<uuid>/<index>/store.redb`, beside the index's Tantivy
  segments), with a per-shard `_registry.redb` listing the indexes and the drop markers. Before,
  one file per shard held every index.
  - **Dropping an index gives its disk back at once:** the drop is a marker in the registry,
    then the index's directory is deleted. Its pages used to stay in the shard's file until an
    offline `cameodb compact`.
  - **A durable commit flushes only its own index**, where it flushed every index in the shard.
  - **An index's file opens with the index and closes when the open-index cap evicts it.** At
    start the node opens every index's file read-only, a few at a time, to see whether it has
    writes to replay, and closes those that have none. Listings, schema reads and counts of an
    index that is not open read its file read-only as well, writing nothing to it.
  - **An index's `data_size_bytes` is the size of its redb files**, read from the file system,
    where it was an estimate sampled from its tables and scaled to the shard's file. The size
    quotas count the same bytes.
  - **redb's cache follows each index's size:** the node's caches together have the memory they had,
    a share of `limits.total_memory_limit_mb`, divided equally among its shards. In each, an index's
    file gets a cache that grows with the square root of its size, up to half the shard's part and
    256 MB, with a minimum kept for every index the shard can still open. An index that grows is
    given more as it is loaded, and one that is only read when another closes. Each shard used to
    take at least 32 MB, and the caches of a node with many shards could add up to more than its
    share.
  - **`cameodb compact`** works on each index's file and on the registry, and `--index <NAME>`
    limits it to one index's files, in every shard.
  - **The storage engine refuses an index name the HTTP API refuses**, so a name from a peer or
    a tool cannot reach the shard's own files (`_registry.redb`).

- **`index_overrides` takes prefixes and groups, and refuses an entry no index can match.** A
  pattern such as `{ "logs-*" = "reader" }` loaded and matched no index, so the key kept its whole
  role on every `logs-` index; it now covers them, and `{ "@archive" = "reader" }` covers a
  group's indexes. Where several overrides match one index, the most restrictive wins. An entry no
  index can match (`"a b"`, `"*"`, an undefined `@group`) is refused at startup and by
  `cameodb check-config`, naming the entry, and by `POST /_keys` and
  `POST /_tenants/{tenant}/keys` with `400` before anything is written.

- **Two keys with one `key_id` are refused at startup**, naming both entries. The `key_id`, the
  hash's first eight hex characters, is what revocation, `PATCH /_keys/{key_id}` and the audit
  trail go by: two keys under one could not be told apart, and revoking one removed both. A key
  minted through the API is drawn again when its `key_id` is already held.

- **`[search] default_search_limit = 0` is refused at startup**, as `max_search_limit = 0`
  already is. It was changed to 1 on load with a warning, so the node ran with a number the
  operator had not written. A config that sets it to 0 now fails `cameodb check-config` and
  startup, naming the setting.

### Removed

- **The four settings that moved to `[limits]` in 0.3.3 are no longer read under their old names:**
  `max_record_size_mb` at the file root, `network.http.max_body_size_mb`,
  `search.total_memory_limit_mb` and `security.limits.max_response_bytes`. They were read with a
  warning until now. **Check before upgrading:** a node whose file still sets one does not start,
  naming each and where it went, rather than running with that limit at its default.
  `cameodb check-config` reports the same.

- **Eight settings that nothing read:** `[node] zone` (with `--node-zone` and `CAMEODB_NODE_ZONE`),
  `[storage] disk_usage_threshold_percent` and `wal_segment_size_mb`, `[search]
  enable_streaming_search` and `enable_early_termination`, `[network.cluster] bootstrap_peers`, and
  `[network.cluster.messaging] max_concurrent_requests` and `connection_pool_size`. Whoever set a
  disk threshold believed the node watches the disk. A file that sets one still starts the node,
  which runs as it did with it; the file 0.3's packages installed sets five. Each is named with its
  reason when the node starts and by `cameodb check-config`. See CONFIGURATION, "The settings that
  are gone".

- **The SDK's `http()`**, which handed out the HTTP client that carries the API key in its
  default headers. Nothing called it, and a request sent through it to any other host would
  have carried the key there. Remote sources are fetched with `source_http()`, which carries
  none.

### Fixed

- **An index of terabytes that is written to no longer reads from its disk without end.** After every
  commit the node opened each indexed field of every segment again, so that the next query would not
  wait for it. Each opening reads a few pages, and the disk's read-ahead around each: a node with an
  index of 10 TB in 636 segments, on an array of disks, read almost 6 GB a second for this alone, and
  what it read pushed the pages of the round before out of memory. A commit now opens only the
  segments it added; a query opens what it needs of the others.
- **systemd and Docker Compose no longer kill a node that is still closing its files.** A node gives itself 120 s to stop;
  systemd waited 90 and Compose 10. Both now wait 150. A node killed too early loses nothing it acknowledged, but without `quick_repair` its
  next start reads each index's file whole.
- **An index written to without pause no longer holds memory for the files it has deleted.** Some 320
  bytes stayed for every file of every segment that a merge had replaced, until the index was closed
  or the node restarted.
- **A long query of clauses that cannot run, or of many `min(…)` or `max(…)` fields, no longer holds a
  search thread for seconds.** Each note about a dropped clause was compared with all before it, and
  each measured field too: a query of 1 MB naming 83,000 unknown fields took 24 s, and now 0.2 s. At
  most 100 notes are listed in `_discarded_clauses`, with one more that counts the rest.
- **A cluster can be IPv6 only, and `listen_addrs` is listened on.** A seed node's name was looked up
  for IPv4 addresses alone. A cluster `bind_address` of `::`, or another IPv6 address without
  brackets, was not understood, and the node listened on every IPv4 interface instead. `::` is every
  interface now, over IPv6 and IPv4. `[network.cluster] listen_addrs` did nothing beside a
  `bind_address`, which has a default. **Check before upgrading:** an address there, or a
  `bind_address`, that cannot be used now stops the start and is named; the node listened on every
  interface in its place.
- The write stream (`document/stream`) reported the empty line of a file with Windows line ends as a
  document that does not parse. It is blank, and skipped.
- **A node with clustering off is not red for `cluster_nodes` it still lists.** Health counted the
  listed nodes as missing. `connected_nodes` no longer counts a node that was refused, either.
- **A first step between two nodes that failed is tried again.** A node that could not register
  its two addresses with its peers, with several of them not answering, was asked by no other until
  it was started again. A peer whose introduction failed was unknown for up to five minutes, and one
  taken in while it was being told that it was refused was sent nothing for as long as it stayed.
- **A member that is stopping takes no new node in.** In the last moments of a stop its indexes
  are closed already, and it took a node that its cluster refuses for one of its own, and saved it.
- **A member that lost its shard map is a member again.** Started once with clustering off, as
  its refusal to start suggests to a node that never was in a cluster, it made a cluster ID of its
  own and knew nobody. The members then took each other for strangers, with one ID or two, or
  exchanged their maps without a pause, a core each. The map of the others names its shards, and by
  that it knows them.
- **A failed dial of a connected node no longer fails the requests that node is running.** It could
  while a node came back at another address, or as the nodes met: a write that was stored was
  reported as failed, or sent a second time. Such a request is now reported as not confirmed, and a
  node is not dialed while it is connected.
- **A member routes by the cluster's ring from its first request after a restart.** For a moment it
  had only its own shards on the ring, and a write it took then was stored on one of them, whoever
  the document belonged to.
- **A clustered node that cannot take part in its cluster does not start.** With its cluster port in
  use, or no name server set on the system, it went on alone: with no `cluster_nodes` it reported a
  healthy cluster of one and took writes the others never saw. A system without a name server is no
  reason any more: peers given by address, or by a name in the hosts file, are found.
- **Declaring an index while a first write creates it gives one index.** On a cluster the two could
  overlap: the nodes the write had reached built the index from its document, and the rest from
  the declaration. A first write now waits for a declaration that has begun, and takes its schema;
  a declaration waits for a first write that is creating the index.
- **A schema change this node refused is not sent to the others.** Documents that arrived between
  its two phases, or a newer change, had it refused here and stored there, to be put back after.
- **On a cluster, a search that cannot run is refused through every node.** Asked through a node
  that holds nothing of the index, a query that does not parse, a sort or a metric with no column
  or a bad `grep` pattern was answered `200` with no hits. It is a `400`, as through the others.
- **A first write that is refused creates no index.** A document refused by validation, or a bulk
  with every document refused, left an index holding only its key. Every field of the corrected
  write was then an addition to it: stored, listed, and never searchable. On a cluster, a write
  that had left the creation to that node now creates the index itself.
- **A deleted index stays deleted, whatever is still being written to it.** While `DELETE
  /api/{index}?delete_schema=true` ran across a cluster, a node that had dropped the index already,
  or had never held it, took it back from the writes of a node that had not. The delete answered
  that the index was gone, and it was there again, with the documents of those writes. Every node
  now records the drop, and refuses a schema from before it.
- **Pages of a search are slices of one order, whichever node of a cluster each is asked of.**
  Among documents that tie, on the sort field or on the score, each node put its own first. So a
  search paged through a load balancer repeated some documents and missed others.
- **`cameodb client data load` keeps an empty list.** A `[]` in a JSON or NDJSON file was stored as
  `null`.
- **A query is read one way from end to end.** The passes that prepare a query found its phrases,
  names and values each by rules of their own, which were not the search grammar's. They share one
  reading now, the grammar's:
  - **A query can be written over several lines.** A line break or a tab was taken for a letter of the
    field name after it, so `rust` and `title:go` on two lines asked for a field that does not
    exist, and an `AND`, `OR` or `NOT` at the end of a line was searched for as a word.
  - **A value in single quotes is that value.** `title:'a NOT b'` was changed to `title:'a -b'`, for a
    delete by query too; a name and a colon inside one were taken for a field; and `id:'x'` looked
    for a document whose id has the quotes in it.
  - **A quote inside a word opens nothing.** In `5" pipe NOT steel` everything after the `"` was
    taken for a phrase, and the `NOT` with it.
  - **A `NOT` behind an escaped bracket or space is part of the term.** `NOT \(NOT x` was a `500`.
  - **A date is read with a space after its colon, in single quotes and with a boost**:
    `created: 2024-06-15` and `created:2024-06-15^2` were dropped as invalid.
  - `path:/a OR path:/b`, two paths that need quotes, is reported as two dropped clauses, not one.
  - **What stands in quotes is looked for as it is written.** A line break, a tab, a wide space or a
    space of any other kind became a plain space inside a quoted value, so `tag:"山田　太郎"` found
    `山田 太郎`, and a delete by query deleted it. Two spaces became one when `limit 5` or another
    inline modifier followed the value. A set takes a value holding a space first in its list, and
    a date set a quoted time: `created: IN ["2024-06-15 12:00:00"]`.
  - **A value means the same inside `field:( … )` as after `field:`.** `label:(>"S")`,
    `title:(pre* OR other)`, `created:(2024-06-15)`, `path:(/usr/lib)` and a leading wildcard were
    read by other rules there, and found nothing or the wrong documents.
  - **A quoted `"*"` as the bound of a range is refused, not read as no bound.**
- **A clause of a query runs whole, or is dropped and named.** A range with one bad bound,
  `year:[1990 TO abc]`, ran open at that end. A required value with no word in it, `title:"=>" AND …`,
  was left out without a note. On an index with a json field, a clause on a field the index does not
  have was reported as dropped and still counted, so a search with it found nothing. Each is dropped
  and named now. An `IN` set runs with the values its field can hold and names the others.
- **A range at a path of a json field compares every kind of value.** `cells.amount:[1 TO 2.5]`, a full
  timestamp beside a date and `cells.paid:>false` were a `500`. `cells.amount:>2.5` found 2 where the
  values are whole numbers, and `cells.when:>2024-06-01` found no timestamp. A set at a path finds
  what each of its values finds alone: `cells.unit: IN [EUR]` found nothing.
- **An exclusion in a group is an exclusion.** `rust AND (-tag:draft)`, `lang:en AND title:(NOT alpha)`
  and `title:(go OR NOT rust)` matched nothing for the group. `-tag:draft` alone no longer reports a
  dropped clause beside its right answer.
- **Clauses at the edge of what they take find what they name:**
  - A prefix holding a bracket, a quote or a `|` at its end: `path:app/[locale]/*`.
  - `src:<::` and a range above the last ip address find nothing, where they found every address.
  - A field declared with a dot in its name, beside a json field named like its first half, or answered
    by a ghost with a dot in its name.
  - `id:IN[a b]`, with no space, is a set, not the key `IN[a`.
  - `grep` finds a text holding `İ`, or `Σ` at the end of a word.
- **Sorted on text without a fast column, descending, a document without the field comes last.** It
  came first, and took the place of documents that have it.
- **A cut array leads with the element that matched on a `cjk` field too.** A phrase there was never
  recognised in the element.
- **MCP: a search narrowed to some default fields still says so when its answer was cut to size.** One
  warning took the place of the other. The syntax reference no longer tells an agent to put a
  backslash before `+`, `!` and `*`, which the grammar does not take: a value holding them is quoted.
- **A query that cannot run is refused on a small index too.** A shard that holds nothing of an index
  answered no hits, and that counted as an answer beside the other shards' refusals: an index of a
  few documents gave `200`, no hits and the reason in `errors`, where a larger one gave `400`. The
  shards that hold some of the index decide now. When each of those is damaged, or refused the search
  for its backlog, the answer is `503`.
- **A write whose connection to its node closed is not confirmed, rather than failed.** The node that
  stores a document may have stored it before the connection went, but the answer said the node could
  not be reached, and the write was sent again while the first might still run. It is a `503` saying
  that the write may have taken effect, as one that ran out of time already was. A search is asked
  again, as before.
- **Deleting an index right after a node restarts names the peers it has not met again.** They were left
  out, so the delete said the index was gone from every node while such a peer still held it. The
  answer names them now, as it does a peer that is down.
- **A write is refused with `503`, not `404` or `500`, while the cluster settles.** One for a shard whose
  owner was not known yet, or that two nodes each took for the other's, was answered as a missing
  thing or a failure of the node, so a client did not send it again. A bulk request gives the
  document the same reason.
- **The first write to a new index keeps to its request's time.** It waits for the peers to say whether
  they know the index, and that wait was not counted: a write could be stored after its client had
  been answered that it was too late.
- **`GET /_config` on a busy node asks its peers too.** When every worker's queue was full, an index that
  only other nodes held was answered with `404`.
- **A node that cannot read its data no longer fails a search its peers can answer.** Sent to that node,
  the search was a `500`; sent to another, it had the other nodes' hits and named the failed shards.
  It has them either way now.
- **`GET /_cluster/_indexes` lists an index as `GET /_indexes` does.** `tenant`, `default_fields` and
  `default_fields_truncated` were left out of the cluster's listing.
- **A node does not count finished work as waiting.** A very short request could be done before it was
  counted, and the count then stood one too high until the node restarted. New requests are refused
  by that count, so a node that had run for long could answer `503` with nothing to do.
  `/_admin/workers` also shows `broadcasts`, the searches and listings sent to every node and the
  nodes that failed them.
- **MCP: a malformed JSON-RPC request is answered with its `id`.** The answer was an error that carried
  another error as its message, and no `id`.
- **MCP: `validate_query` no longer warns of what the engine accepts.** `title:"a (b"` was called
  unbalanced beside `parses: true`, and a query with the word `limit` or `return` in it was said to use
  the clause.
- **MCP: `search_across_indexes` refuses sorts that differ between its indexes.** The hits were merged
  under the first one named, so those of an index with another sort, or none, came last or fell off
  the page. The answer also carries `schema_divergence`, by index, which it lost.
- **A node left alone finds its seeds at the addresses they come back at.** It kept what their names
  resolved to for as long as the DNS records said, ten minutes in Docker, and redialed the old
  addresses until then. Containers get other addresses when they are made again, so a node whose peers
  had all been replaced stayed cut off; in a cluster of two, losing the one peer is enough. Names are
  now looked up at every dial.
- **The audit trail's write totals are written while the node is busy.** They were flushed only when the
  writer found its queue empty, so on a node whose audit queue stayed full they were not written until
  the load let up. `rollup_secs` now counts from the first write in a window, and the writer sleeps
  while there is nothing to write.
- **`cameodb health` says why a node is yellow.** The client dropped every field it had no name for:
  `degraded` and the queue figures of the health answer, the requests refused in `admin workers`, the
  tenant and default fields of an index. They are printed, and the SDK's types hold them in `about`.
  `SearchRequest` also takes `array`, `chars` and `matches`.
- **Every refusal over HTTP is JSON.** `Too many concurrent requests`, a predicted backlog and a body the
  node could not read were plain text. A body that is not what the route takes is a `400` now, not a
  `422`. An index or schema change on a node whose coordinator did not answer is a `503`, which can be
  sent again, not a `500`.
- **A web page on a configured origin can edit keys, tenants and texts, and speak MCP.** Browsers refused
  to send `If-Match` and `MCP-Protocol-Version`, and hid `Retry-After` and `ETag`, unless
  `cors_allowed_origins` was `["*"]`.
- **A search refuses an option it does not know.** `{"limt": 1}` and a `sort` with `ordr` were answered as
  if the option had not been given, and are a `400` that names the key. A client that sends keys of
  its own beside the options has to leave them out. `PATCH /_schema` does the same.
- **Over MCP, a cluster's indexes are described whole, whichever node is asked.** `list_indexes`,
  `describe_index` and `get_catalog_stats` read the node they were sent to, while `search_index`
  searches them all: an index held elsewhere was "not found", and a count was of one node's part.
  When a node does not answer, `_warning` says the answer is without it.
- **A delete on a shard whose registry cannot be read is an error.** It was answered as a delete
  from an index that does not exist, so the client could take the document as gone.
- **`index_size_bytes` counts every file of the search index.** The field norms and the delete files
  were left out, in the listings, in a merge's before and after, and in a tenant's byte quota, so all
  three rise a little.
- **A fault while replaying into the search index is not reported as a damaged file.** The index was
  marked damaged, refused every write, and the log said to restore a backup, though the file was whole.
- **An `allowed_indexes` or `read_shares` entry that can match no index is a warning.** `"acme docs"`
  loaded without a word and reached nothing, where a group with the same entry is refused.
- **A change to a managed key file is checked before it is written.** The file was written, loaded and
  put back when the loader refused it, so a node that stopped in between did not start again.
- **A managed key file that a hand edit broke is not written over.** The next change through the API
  dropped what the loader did not know, without a word. It is now a `409` with the loader's reason.
- **A tenant is never made with a default scope its maker may not grant.** One deleted by another
  request at the same moment could be.
- **`GET /_indexes` is answered by the node asked.** On a cluster the request went to every node and
  all but one answer was thrown away, so a listing took as long as the slowest peer, and could be
  another node's when this one's failed. `GET /_cluster/_indexes` asks them all, as before.
- **In the shell, `delete <index> --query` with nothing after it is refused.** The flag was left out
  and the line read as a delete of the whole index, which is what it then asked to confirm.
- **The audit record of an MCP batch names all of it.** A `search_index` call with several `queries`
  was recorded under the call's own `index` alone, with no query text, so a search of an index
  named by an entry left no trace. The record now names every index searched and, where
  `record_query_text` is on, every query.
- **`data load --id <column> --recreate` keeps the whole schema.** The schema rebuilt for the new id
  lost each ghost field's source, a json field's `paths` and `expand_dots`, and which fields a write
  had added, with the documents already deleted. A field is now carried over with all it declares,
  and a schema that cannot be kept with the new id is refused before anything is deleted.
- **A key can be suspended while the node is overloaded.** A node refusing requests for its backlog
  answered `/_keys`, `/_tenants` and `/_groups` with the same `503`, so the caller flooding it could
  not be stopped until the flood was over. These pass now, as `/_admin/*` and Studio do; the limit
  of `max_concurrent_requests` still counts them.
- **An HTTPS node whose port is taken stops.** It printed one line, kept running and served nobody,
  so a service manager saw a node that was up. The port is now taken before the node says it is
  starting, for HTTPS as for HTTP, and the error names the address.
- **A cluster's search answer says what was dropped from the query.** With `enable_streaming_search`
  on, the default, an answer merged from several nodes left out `_discarded_clauses`,
  `_approximate_sort` and `_narrowed_default_fields`, so a query that lost a clause looked complete,
  and MCP, which refuses such a query, returned its hits. There is one merge now, for both values:
  the setting is still read and changes nothing.
- **A damaged index file no longer affects the other indexes.** When the `store.redb` of one index
  was damaged, redb could panic reading it, and the panic ended the shard's recovery at start: the
  documents every other index there had written since its last commit stayed out of searches. Each
  index now recovers on its own.
  - **Health says so.** `/_cluster/health` is `yellow`, and `damaged_indexes` names each such index
    the key reaches and on how many of the node's shards it is damaged. Before, it could stay
    `green`.
  - **The answer says what is wrong.** What cannot be done on a damaged shard is refused with `503`
    and `index '<name>' is damaged`, not a bare `500`, and the shard takes no more writes for that
    index. Searches are answered, and the index's settings read, from the other shards, on every
    start, and a search says what is missing;
    before, whether they were answered or failed could change from one start to the next.
  - The damage is logged once, with the file and the reason. A damaged index can be deleted
    with `?delete_schema=true` and loaded again. See DEPLOYMENT, "When an index's `store.redb` is damaged".

- **A cluster's search answer accounts for every shard it is missing.** `stats.shards` counted the
  node asked as one shard and a node that was down as one, and a shard that failed on another node
  was not counted at all: the answer said `failed: 0`, without `errors`, and left out that shard's
  documents. The counts and `errors` are now added up from every node's own answer, another node's
  reasons under its id. A node that gives no answer is named in the new `stats.nodes.failed`, and
  all its shards count as failed.
  - Nodes past `[network.cluster.messaging] broadcast_fanout_limit` (16) are named there too, and
    in the answer of a delete by query, and counted in a listing's `nodes_failed`. Before, they were
    left out without a word.
  - MCP `search_across_indexes` names in `errors` an index it read in part, and the instructions
    say what `errors` means for a single index as well.

- **`cameodb-bench` counts the documents written**, not those sent: a batch answered with some
  refused counted whole. A run now says how many were not written and why, and stops when its
  seed documents are not all stored.
- **Reading a document by id reports a failed read.** Any error opening the index's table was
  answered as if the document did not exist.
- **Two nodes started at the same moment find each other.** Nodes dial from their cluster port, so
  two that dial each other at once use the same pair of addresses. When the dials collided, macOS
  refused every redial over that pair with "address already in use", and the nodes stayed apart
  for over a minute. A redial now leaves from a port of its own.
- **A `metadata.redb` that is no longer a database is damage.** With its header overwritten, or the
  file cut short, the node stopped at start with "Not a redb database" as if the disk had failed.
  A single node now sets it aside and rebuilds it, and a cluster member names the remedy, as for
  damage inside the file.
- **A cluster member that lost its `metadata.redb` does not start on its own shards alone.** It took
  every other node's shards for a stranger's and left them out, and the others kept theirs: its
  searches missed what they hold, writes sent to it were stored a second time, and its health said
  `green`. A member without the file, whose shards hold an index, now refuses to start and names the
  remedy, as with a damaged one. A node connected to another whose
  shards it leaves out, one of a second cluster that holds data for example, is `yellow` and names it
  under `nodes_not_ready`.
- **A node the cluster refused leaves nothing behind.** After a new node was refused by a cluster that
  holds an index, and had stopped, the members went on asking it: every search named a failed node and
  shard, and no index could be created (`503`, "has no reachable orchestrator") until each member was
  restarted, with health `green` throughout. They no longer ask it for anything. One that stopped before it had told
  a member which shards it holds is no longer waited for by that member either.
- **A cluster agrees on refusing a new node.** An index made by a few writes is only on the members that
  store its documents, and only those refused a new node. The others took it in: once it had stopped they
  counted a node too many, were `yellow` or `red`, a restart included, and writes through them to its
  keys answered `503`. The member that refuses now tells the others, which leave the node out as well.
  Clusters with a declared index, or with more than a few documents, were not exposed.
  Members still on 0.3 do as before until they are upgraded.
- **A node of another cluster no longer stops a member.** When a node with an index of its own was started with
  this cluster's name and key, by a copied configuration for example, every member that held no document took
  itself for a new node that had been refused, and stopped: all of them in a cluster whose indexes were
  empty. A cluster now has an ID, made as soon as all of `cluster_nodes` are up and know each other (or with its
  first index, where `cluster_nodes` is not set), kept by each member and shown as `cluster_id` in
  `/_cluster/health`. A member goes on, and the two clusters leave each other's nodes out. **Two clusters formed
  apart no longer become one when they meet, with no index either:** to move a node to another cluster, start
  it on an empty data directory. Clusters from 0.3 get their ID at the first start of the new version, those
  without an index once the last node is upgraded.
- **`cluster_name` is compared.** Nodes with the same key formed one cluster whatever their names, each showing its
  own. A new node with another `cluster_name` is now left out, by the members and by itself: neither stops, and
  `/_cluster/health` says why under `nodes_not_ready`. Members that know each other already stay together, so
  an upgrade parts no cluster, and log a warning when their names differ: give every node the same.
- **A member that comes back no longer stops a new node over an index that is gone.** When a cluster's last
  index was dropped while a member was away, and a node joined meanwhile, the member came back with the index,
  refused the new node, and that one stopped; started again, it was taken in. The new node now asks the other
  members first, and stays when one of them knows of the drop.
- **`connected_nodes` in health counts members only.** A node that was refused and stayed connected was
  counted, so a cluster of two said three.
- **Members of a cluster find each other in every case.** Two members could stay apart for up to five
  minutes, each connected to the others: no index could be created meanwhile (`503`), and each answered `503`
  for the keys of the other. It happened when nodes were started together, now and then with four or more, as
  each dialed the other at the same moment; and about every second time in a cluster of four when several
  members came back at new addresses at once, since the one that had stayed did not use the address its seeds
  told it. A member now looks for one it lacks until it is connected. And a node that met its cluster after a
  while alone and lost it again soon after tries again within a second, not after up to 30.
- **Connections between members leave from a port of their own,** no longer from the cluster port: a
  firewall that lets members' traffic through by its *source* port has to go by the destination.
- **A delete by query judges its limit on a whole count.** A shard or a node that could not count was
  left out of the sum compared with `max_docs`, and the delete still went ahead, to a node only slow to count
  as well. It is refused now with `503` and `"code": "delete_count_incomplete"`, naming what is missing, and
  nothing is deleted; `"confirm": true` deletes without the count. **So while a cluster member is
  down, or an index's file is damaged on a shard, a delete by query needs `confirm`.** Deletes by id do not,
  and a `dry_run` counts what it can.
- **`cameodb keys`, `tenants` and `groups` run without the word `client`**, as the other client commands
  do. The help shown for `cameodb --help` lists every one of them.
- **`generate-config` no longer writes the core count of the machine it ran on** as
  `search_threads`, which held a larger server to that many concurrent searches.
- **The templates of `config-manager.sh` start.** `performance` and `multi-disk`, and the
  environment template, listened on every address without the profile that needs, so the node
  refused them. `validate` runs `cameodb check-config`; it called any file valid before.
- **A search that overlaps a clear returns the documents it found.** Rows read from before the
  clear were decoded with the index's current compression dictionary, not their own: the search
  failed naming a corrupt index, or read the wrong bytes once new documents were written.
- **A schema change that failed on one shard is finished by sending it again.** A node answered for
  its schema from one of its shards, so with the change stored there the retry was reported as
  already made, and the shard that had failed, its disk full, never got it.
- **An index dropped while its schema was being changed stays dropped.** The change and the
  record of the drop could end at the same version, and the change could win: the index came back,
  empty on the nodes that had dropped it. The drop wins.
- **A deleted tenant stays deleted after a power loss.** Its file's deletion was not made durable,
  so the file, and the tenant's keys with it, could be back at the next start.
- **The rate limiter forgets keys no longer in use.** It kept an entry for every key that ever
  made a request, so a service minting a key per session grew the node's memory with each.
- **Overlapping key reloads end with the newest keys.** The key watcher, SIGHUP,
  `/_admin/keys/reload` and every key change through the node reload on their own, and one that
  had read the files before a change could finish after the reload that picked it up: a key just
  revoked worked again until the next reload. They now run one at a time.
- **A tenant is not deleted while another node holds an index of its.** `DELETE
  /_tenants/{tenant}` asked only the node that received it, and an index a write made is held by
  the nodes its documents went to. Every node is asked now, and with one of them down the
  deletion is refused (`503`).
- **A write stream stopped part-way is answered, not cut off.** The node answered the `429` or
  `413` of `POST /api/{index}/document/stream` without reading the rest of the body, so a client
  still sending a large one could find the connection broken in place of the answer that says what
  was written. The rest is now read first, within limits, and the `413` names `resume_from_line`.
- **A parallel load that stops counts every batch in flight.** Only the first one to fail was
  counted.
- **A node no longer starts beside shards it could not open.** A shard that failed to open was
  logged and skipped, and a node with every shard skipped took its data paths for empty ones: it
  created new shards, answered as an empty node and accepted writes into them. A node with shards
  on disk, none of which opens, now exits with an error. So does one with a shard whose upgrade to
  this release's layout fails, naming what is in the way; shards are upgraded one at a time before
  any opens. A single damaged shard is still reported while the others serve.
- **A delete a shard could not finish is no longer answered as a success.** It is a `500`, with
  each shard and its reason in the node's log.
- **Two index names that differ only in case no longer share files on macOS and Windows.** `logs`
  beside `Logs` was one directory on a disk that ignores case, so a write to either damaged the
  other and dropping one deleted both. The second name is now refused (`400`), naming the index
  that has it; Linux keeps the two apart as before. An upgrade from 0.3 that finds such a pair on
  such a disk stops, naming both.
- **A clear that fails or is interrupted is finished.** `DELETE /api/{index}` deletes the
  documents, then their search segments; stopped in between, searches went on counting documents
  that no longer existed. The next search or write of the index now finishes it first.
- **Crash recovery fails on data it cannot read, rather than treating it as absent.** An index
  whose documents could not be read while its last writes were replayed had those documents
  removed from search; the open is now an error, and the documents stay.
- **A misspelt field of a key in the main config file is reported.** `disable = true` for
  `disabled`, or `expire_at` for `expires_at`, left the key working with nothing said; it is now
  the "Ignoring unknown setting" warning any other setting gets, naming the entry
  (`security.api_keys[2].disable`).
- **Deleting a tenant is refused while a key outside its file names it** (`409`, naming the keys).
  Only the tenant's file was removed, so a key of it in the main config file kept working with
  none of the tenant's settings.
- **A tenant or a group in the main config file is no longer reported as an ignored setting.**
  Every `[security.tenants.<name>]` written in `cameodb.toml`, and every
  `[security.groups.<name>]`, logged "Ignoring unknown setting" at startup while it was applied.
  A typo inside one is still refused when the file is read.

- **A node no longer keeps memory for every index name it has seen.** Each shard kept three
  locks and a reload probe for any name that was ever opened, written, closed or refused, and
  never removed them, so a node serving tenants who create and drop indexes grew for as long as
  it ran. What a shard holds for an index is now one entry, removed when the index is closed or
  dropped and nothing holds its locks. Shutdown also releases everything it held, where it left
  the open-index set, warmup states and cached field handles behind.

- **`POST /_admin/memory/purge` purges.** On Linux both purges named an arena jemalloc 5 does
  not have (`arena.4294967295`, jemalloc 4's "every arena"), so `mallctl` answered `ENOENT` and
  the report carried `"purge_result": 2` with nothing returned to the OS; they now use jemalloc
  5's `arena.4096.purge` (`?force=true`) and `arena.4096.decay`. A purge without `?force` was
  also refused with `400` (`missing field 'force'`), as was `cameodb client admin memory purge`
  without `--force`; `force` now defaults to `false`, as documented.
- **A node is found by its peers however fast it starts.** A node dialed its seeds before its own
  cluster listener had an address. When a connection came first, it told its peers that it had no
  address, and they could not look it up until the next exchange, five minutes later. Until then
  the cluster refused writes meant for that node and every write to a new index with `503`
  ("remote orchestrator for node … not found"), while each node's health said `green`. A node
  dials once it has its address now, and one that gets an address later tells its peers at once.
  0.3 nodes can meet this too; restarting the node that is not found clears it.
- **A node knows its peers from their connections.** A peer's UUID was looked up in the DHT at every
  introduction, since the field that was meant to carry it was never filled in. It is derived from
  the key the connection was made with, as the peer derives it, so nothing is asked and nothing a
  peer says of itself is relied on. A peer is announced once per connection to it, where every
  repeat of the introduction ran the whole exchange of shard maps. A node's log shows the version
  each peer runs. 0.3 nodes still find a 0.4 node as before, for an upgrade one node at a time.

- **An index created while a cluster was still forming could store documents twice, and stop a
  node.** A node that stalled for more than 5 s just as it connected left its peers without its
  shards: they went on with a partial ring, reported `green`, and created an index by it. Documents
  that belong on the missing node were then stored on another, a later write of the same id
  through a whole node left that copy behind, and some 10 s later the missing node was taken for a newcomer and shut
  itself down. An index is now created only when every node has every other's shard map; until then
  a first write to a new index and `PUT /api/{index}/_config` for one answer `503`, and nothing is
  created. `GET /_cluster/health` is `yellow` meanwhile and names the node it waits for under the
  new `nodes_not_ready`, which the SDK and Studio show. Only a cluster being formed was exposed: a
  restarted node starts from the shard map it saved.

- **A node the cluster had refused joined when it was started again.** A node that brings new
  shards to a cluster holding an index is refused and stops. Each member told it so once, for as
  long as that member ran: on its second start nobody did, it reported `green`, and it wrote
  documents by a ring that included its own shards. 300 stored ids written again through it left
  101 of them stored twice. A service that restarts a failed node, as the packaged Linux service
  does, was enough. It is now told on every connection, until it answers, and stops each time.

- **A peer that missed something while connected was brought in line only by a timer.** A shard
  map, a schema change, a drop or an edited MCP text that a connected peer did not take was sent
  once; the exchange gave up on the first timeout, and the next try was the 10 s or 30 s tick.
  Each node now keeps what it owes every peer and tries again within 100 ms, then at most 5 s
  apart, until the peer confirms it or disconnects. Records are compared with the peer that
  connected as soon as it answers, not 2 s later with every peer.

- **A shard map that arrived late could undo a newer one, or mark a lost peer as connected.** A
  node took every shard in a peer's map as that peer described it, other nodes' included, so a
  peer that was behind could put back what the owner had replaced; and any map marked its sender
  connected, also when it arrived after the connection had closed. The node that holds a shard now
  decides where it is, and only a connection says that a peer is connected.

- **A client that hung up could leave a schema change or a delete made on some nodes only.** `PUT
  /api/{index}/_config`, `PATCH /api/{index}/_schema` and `DELETE /api/{index}` ran as part of their
  request, so a client that closed the connection, or a request that ran out of time, stopped them
  between two nodes. On 0.3.11, of 60 schema changes and 60 deletes whose clients hung up right after
  sending them, 7 and 2 were made on some nodes only. The schemas agreed again after about a minute; a
  delete that keeps the schema was never finished, and its documents stayed on the other nodes. Such
  a change now runs to its end once it has started, and so do an index's new owner and the edits of MCP
  texts, answer shapes and Studio.

- **Nodes stopped trying to agree on the fields that writes taught them.** When a new field reaches
  two nodes with different values, the nodes agree on one schema in a round that takes every node.
  With a node away or not answering it was given up after 30 tries, some 13 minutes, each with a
  warning. It now waits for the missing node to connect, and otherwise goes on until the nodes
  agree, with one warning after 5 s.

- **An RPM upgrade keeps a configuration you changed.** When a release changed the shipped
  `/etc/cameodb/cameodb.toml`, as this one does, `rpm -U` moved an edited one aside as
  `cameodb.toml.rpmsave`, put the default in its place and restarted the node on it: without its
  keys, if it had `[security]` on. The edited file now stays, and the new default lies beside it as
  `cameodb.toml.rpmnew`. The new package decides, so an upgrade from any earlier release is covered.
  The DEB kept the file already.

### Security

- **A short query can no longer stop a node.** A query nested thousands of levels deep overflowed
  the stack and ended the process, and the limit of 64 levels, there since 0.3.6, could be passed:
  it stopped counting after a `"` or a bracket inside a word, as in `x" ((((`, where the grammar
  still reads groups. About 4 KB was enough, from anyone allowed to search or validate a query. The
  depth is now counted as the grammar reads the text, before and after the query is rewritten, and
  such a query is not run. A bracket inside a single-quoted phrase or a regex is no longer counted
  as a level.

- **A short regex can no longer stop a node.** `title:/((a?)?){100000}/`, 25 characters, overflowed
  the stack while its automaton was built, and ended the process; `/(a?){200000}/` took gigabytes
  and minutes instead. Anyone allowed to search or validate a query could send one. The automaton is
  now built without recursion, and a pattern that would make one of more than 4 MB is refused, the
  two above within milliseconds.

- **`CAMEODB_SECURITY_ENABLED=on` turned authentication off.** A switch given by a flag or an
  environment variable was on for `true`, `1` and `yes`, and off for anything else, a misspelling
  included, without a word. `on` is now on; `false`, `0`, `no` and `off` are off; and any other
  value, an empty one included, stops the node at start, naming the setting. The same for
  `CAMEODB_STORAGE_WAL_SYNC`, `CAMEODB_STORAGE_QUICK_REPAIR`, `CAMEODB_CLUSTER_ENABLED` and the
  rest. **Check before upgrading:** a unit file or a compose file that passes a switch empty.

- **A web page can no longer use a node without keys.** With authentication off, which is the
  default on loopback, any page open in a browser on the machine could reach the node: read
  everything through DNS rebinding, a name of its own pointed at `127.0.0.1`; and, with no
  rebinding, write to `POST /api/{index}/document/stream` or call the `/_admin` routes that take
  no body, since a browser sends such a cross-site `POST` unasked. Now a request whose `Host` is a
  name a page could have is refused (`421`), and so is a change carrying another site's `Origin`
  (`403`). Nodes with `[security]` on are unchanged. **Check before upgrading:** a node without
  keys that clients reach by a DNS name, `db.example.com`, must list it in the new `[network.http]
  allowed_hosts`. Addresses, `localhost`, one-label names such as a container's, and names under
  `.localhost`, `.local`, `.internal` and `.home.arpa` need nothing. A browser page of yours that
  writes to such a node belongs in `cors_allowed_origins`, as it already does to read the answer.
  `check-config` reports it as the `hosts` rule.

- **serde_json 1.0.154 → 1.0.157**, for three advisories of 2026-12-06. RUSTSEC-2026-0650 is the
  one that reaches the node: parsing a `Value` from untrusted input could overflow the stack, and
  every request body, document and peer message is parsed that way. RUSTSEC-2026-0649
  (`RawValue` deserialized from a map skipping validation) and RUSTSEC-2026-0659 (a `bool` map key
  producing a non-UTF-8 error message) concern features the node does not use. The workspace now
  requires 1.0.157, so no build can resolve an affected version.

- **snow 0.10.0 → 0.10.2**, for RUSTSEC-2026-0626: an error in a Noise handshake did not roll back
  its cipher state, which the advisory rates as an unauthenticated denial of service and a
  potential leak of an encrypted public key. snow is the Noise implementation under
  libp2p-noise, which encrypts every connection between nodes. 0.10.2 moves to
  curve25519-dalek 5, which retires the RUSTSEC-2026-0620 exception (curve25519-dalek 4.1.3's
  AVX-512 backend). Two advisories remain excepted: RUSTSEC-2024-0436 (`paste`) and
  RUSTSEC-2026-0543 (`chrono`).

### Performance

Measured 2026-12-28 against the 0.3.11 image: Linux containers on an Apple M5 Pro, data on XFS, the
packaged defaults without their rate limits, the client on the same machine, four rounds in
alternating order, medians. One node had 8 cores.

| Workload | 0.3.11 | This release | |
|---|---|---|---|
| One node, a write stream of 60,000 documents | 90,904 docs/s | 257,731 docs/s | +184% |
| One node, bulk of 4,000 | 272,994 docs/s | 269,976 docs/s | −1% |
| One node, bulk of 50 | 63,883 docs/s | 58,223 docs/s | −9% |
| One node, single writes | 2,566/s | 2,530/s | −1% |
| One node, two words or sorted, 10 hits | 7,130/s, 7,517/s | 7,088/s, 7,623/s | −1%, +1% |
| One node, one word, 10 hits | 18,745/s | 18,092/s | −3% |
| One node, by id, a count | 28,625/s, 30,696/s | 26,972/s, 28,661/s | −6%, −7% |
| Three nodes, bulk of 1,000, one client and six | 64,250, 134,375 docs/s | 84,125, 184,125 docs/s | +31%, +37% |
| Three nodes, bulk of 50, six clients | 9,469 docs/s | 17,081 docs/s | +80% |
| Three nodes, single writes | 1,243/s | 1,739/s | +40% |
| Three nodes, searches | 8,435/s, 810/s, 713/s | 8,334/s, 809/s, 705/s | −1% to 0% |

A cluster writes faster, and a stream does on one node. The shortest requests to one node, tens of
thousands a second, are up to 7% slower, and small batches 9%.

## [0.3.11] - 2026-11-30

**Windows: the first release with the C runtime linked in (files rebuilt 2026-12-03).**
`cameodb.exe` and the MSI were rebuilt from the same 0.3.11 code with the C runtime linked
statically, so they run on a fresh Windows without the Visual C++ Redistributable. Every earlier
Windows build, and the 0.3.11 files published on 2026-11-30, imported `VCRUNTIME140.dll` and
exited at once with `0xC0000135` on a machine that did not have it. The Windows release pass now
refuses a build that imports the runtime.

**Upgrading from 0.3.10.** Existing indexes are unchanged, their json fields included. Three
things need every node of a cluster upgraded first:

- **An index declaring `code`, `code_ident`, `code_stem`, `trigram` or `default_fold`** — an older
  node cannot build them, and a peer still on 0.3.10 refuses the schema with `400`.
- **A ghost with functions (`"fn"`)** — an older node cannot read it; while any node runs 0.3.10
  such a schema is refused with `400`, naming the nodes.
- **A json field declared or created from now on indexes its paths**, unless it says
  `"paths": false`. While any node runs 0.3.10 such a schema is refused with `400`, naming the
  nodes; a json field declared with `"paths": false` is accepted as before. A json field with
  paths is `fast` by default. A sort on the json field itself is refused with `400` — it has no
  single value to order by — and a sort names a path inside it instead, which a node still on
  0.3.10 refuses.

Some searches also need every node upgraded first, because a search reaches every node holding
the index and peers read each other's requests by field name:

- **`grep`** — a node still on 0.3.10 does not know the field and skips it, so it answers the
  query without the regex: its hits are merged unverified and the answer's `grep` report counts
  only the upgraded nodes.
- **`metrics.values`** — a node still on 0.3.10 cannot read a request that carries it; its share
  fails and the answer is partial, naming it in `errors`.
- **Term regex (`field:/pattern/`) and leading wildcards (`*suffix`)** — a node still on 0.3.10
  reads these clauses under its own rules, not these.

`queries`, `chars` and the MCP answer shape are applied by the node answering the caller and work
as soon as that node is upgraded.

The cluster transport moves to libp2p 0.57 (see Security). Its wire protocols are unchanged, so
0.3.10 and 0.3.11 nodes form one cluster, either way round, and a cluster can be upgraded a node at
a time.

### Added

- **Json fields indexed by path** (ROADMAP P5). Beside the words of the whole value, which
  `cells:kn` still matches, each value is indexed under its key's path and by its own type:
  `cells.unit:kn`, `cells.amount:5`, `cells.paid:true`, an RFC 3339 timestamp as a date, and each
  object of an array under the same paths. Ranges and comparisons at a path —
  `cells.amount:>3`, `cells.when:[2024-01-01T00:00:00Z TO *]` — run from a fast column per path,
  which the field has unless declared `fast: false`. `expand_dots: true` reads a key holding a dot
  as nested keys. `paths: false` is the text-only field of before, which every json field of an
  existing index reads as, its thumbprint unchanged. `GET /_config` reports `paths` and
  `expand_dots`, so a saved read restores them; changing either on an index holding documents is
  refused with `409`, like a tokenizer. A path into a text-only json field, a range at a path
  without the column, and a range on the field itself are dropped and reported, each saying what
  works instead. The MCP syntax reference and agent guidance describe both modes.
- **The paths a json field holds, listed.** `GET /_config` and MCP `describe_index` carry
  `paths_seen` on a json field with paths — each path the index holds, as a query writes it, with
  the types found there, at most 200 — and `validate_query` names a path the index does not hold
  with the nearest ones, or the paths under one that is an object. `schema detect --report` lists
  a source's json paths, how often each is filled and what it holds, before anything is loaded.
- **A sort on a json path** (ROADMAP P7). `sort cells.amount:desc` orders on the path's column,
  on any json field `GET /_config` reports `paths_sortable`; a key holding a dot is
  `sort cells.k8s\.node`. A path holding several kinds of value orders them kind by kind —
  numbers, then dates, then text, then booleans, each in the order asked, the kinds in that order
  whichever way the sort goes — identically on every shard and node, and a page holding several
  carries `_sort_kinds` naming them, which MCP search turns into a note. A sort on a path into a
  field without paths or without columns is refused with `400` naming the declaration to change.
  `validate_query` checks a sort field as it checks a clause: a path the index does not hold is
  named with the nearest, and one holding several kinds says how they order.
- **Ghost functions** (ROADMAP Y3). A ghost may transform its source's value before its tokenizer
  reads it: `"ghost": {"source": "path", "fn": "extension"}`, or a list applied in order.
  `basename`, `dirname` and `extension` cut a path, `host` reduces a URL or an email address to its
  host, lowercased, and `reverse` reverses the characters, so a suffix is a prefix of a reversed
  column (`name_rev:redaoler*`). Each element of a list is transformed alone, at write, at WAL
  replay and in the array-match probe alike. The functions are part of the column: hashed, read
  back as declared, and a change on a populated index refused with `409`; `reverse` is accepted
  only under `raw`, `raw_fold`, `default`, `default_fold`, `whitespace` and `code_ident`. A schema
  body that cannot be read — an unknown function, a field of the wrong shape — is now refused with
  `400` and the reason, where it was a plain-text `422`.
- **Leading wildcards answered from ghosts** (ROADMAP Y4). `name:*Reloader` runs as a prefix of a
  `reverse` ghost of `name`, the suffix reversed through the ghost's tokenizer, and `name:*load*`
  as a phrase of a `trigram` ghost — chosen from the schema before any shard sees the query, so
  `normalized_query` shows it, and meaning the same written on the ghost itself. A source that is
  not indexed is searched this way too. Where no ghost answers, the clause is dropped and the note
  names the ghost to declare, where it was matched as the literal term; a ghost declared on a
  populated index is named as waiting for a rebuild. The node's `min_prefix_length` applies to a
  suffix as to a prefix, an infix needs three characters, and a delete by query refuses either.
  The MCP syntax reference lists both forms as supported where the index declares the ghost.
- **Grep: a regular expression over stored text** (ROADMAP Y6). `grep: {field, pattern,
  case_sensitive}` on a search, and the inline `grep field:/pattern/`, run a regex over a field's
  stored text: the pattern's required literals are found as phrases on the field's trigram column,
  each candidate's text is read and the pattern run on it, and the query runs restricted to the
  verified documents — so `total_hits`, sorting and `metrics` see real matches only. Each hit carries
  `_grep` with its matching lines, numbers and byte ranges, capped at 20 lines; the answer carries
  `grep` with the candidates found and verified, summed across shards and nodes. `[search]
  grep_max_candidates` (default 50,000 per shard) caps the verification, past which the answer says
  `partial: true`. A field with no trigram column, a pattern that does not compile or holds no
  three-character literal on a wide query is refused with `400`. MCP `search_index` and the SDK's
  `SearchRequest` take `grep`.
- **Term regular expressions** (ROADMAP Y5). `field:/pattern/` runs a regex over a field's terms:
  a whole value on a `string` field, an identifier on `code_ident`, one lowercased term on other
  text fields, anchored at both ends. A pattern ends where its clause does, so a path-shaped value
  such as `location:/electronics/phones` is still dropped and reported, with a note asking for
  quotes, and no longer leaves a stray term behind. A pattern over 1024 characters or with too
  large an automaton is refused with `400`; a regex with no field, or on a `trigram` field, is
  dropped and reported. A delete by query still refuses a regex. `\w`, `\W` and other wide
  Unicode classes match every non-ASCII character, which builds in under a millisecond where the
  exact class took 250–400 ms a shard and refused `a\w{2,8}`.
- **A wide json field listed a part at a time** (ROADMAP Y8). A listing cut at 200 paths — a field
  whose keys are data, such as dependency names — names the field's top-level keys as
  `paths_seen_top`, and `GET /_config?paths_under=data.package` (MCP `describe_index` with
  `paths_under`) lists one part in full: that path and every path beneath it. `validate_query`
  lists the part a path sits in for each path a query or sort names, so a misspelled path in a wide
  field is still named with the nearest rather than passed unchecked.
- **The code index loader reads C and C++** (ROADMAP Y7). `tools/code-index` indexes namespaces,
  classes, structs and `extern "C"` blocks as containers, a run of `#include` and `using` lines as
  one imports row naming each header, and a function declared in a header beside its definition
  in a source file: `is_declaration` tells them apart, and the qualified name
  (`StorageMerge::read`) gives the definition its owner and symbol. Base classes are in `bases`;
  tests written with `TEST` or `TEST_F` are named by test and suite. The index is named after the
  repository, lowercased (`cameodb`), no longer `code`. A file whose first element starts on its first
  byte no longer loses that element's row, in any language. Checked on a codebase of 13.7 million
  lines: 496,867 rows in 69 s, every text file rebuilt byte for byte.

- **`code`, `code_ident` and `code_stem` tokenizers, for source code in any programming
  language.** `code` cuts each identifier into its words at `_` and at changes of case and
  lowercases them, so `KeyReloader`, `key_reloader`, `KEY_RELOADER` and the words `key reloader`
  in a comment are one phrase; `HTTPServer` is `http` `server`, digits stay with their letters
  (`sha256`, `u64`) and numbers stay whole. `code_ident` keeps each identifier whole with its `_`,
  so `key_reloader` finds only that identifier, in any case. `code_stem` English-stems the words
  of `code`, so `reload` finds `KeyReloader`. An identifier and its words need a column each; two
  ghosts of one stored field give both (API reference, "Tokenizers").
- **`trigram` and `default_fold` tokenizers** (ROADMAP Y2). `trigram` indexes every window of three
  characters, spaces and punctuation included, lowercased, at consecutive positions, so a value of
  three characters or more is the phrase of its windows and is found wherever those characters
  stand together: `text_sub:reload` finds `KeyReloader`, `text_sub:"fn spawn("` finds it across
  the space and the parenthesis — exactly, with nothing to verify afterwards. It costs several
  times the text in postings, so it belongs on a ghost of a stored field. On a trigram field a
  value of one or two characters, a `*` and a range are dropped and reported rather than matching
  nothing, `field:IN [a b]` is each value as a substring, and a bare term does not search the
  field unless `default_fields` names it. `default_fold` is `default` with diacritics folded and no
  language: `zupanija` finds `Županija`, word by word, where `raw_fold` keeps the whole value.
- **`chars`: the head of each long string in a hit** (ROADMAP Y10). `"chars": N` on a search, or inline
  `chars N`, keeps at most N characters of every string in each hit, at any depth; the top-level
  `id` and `_`-prefixed metadata stay whole. A hit that lost characters names each string in
  `_truncated_strings` with the length it had, by the paths `_truncated_arrays` uses. Off by
  default, so nothing changes unless asked. Applied by the node answering, on the page it returns,
  after a grep read the whole text; `_search/stream` refuses it with `400`. MCP `search_index` and
  `search_across_indexes` take it. On a code index, projecting `text` with `chars` returns short
  elements whole and the head of long ones in the same call that locates them, rather than a
  separate file read per hit.
- **Several searches in one MCP `search_index` call** (ROADMAP Y10). `queries` takes a query string, an object
  with its own `query` and any of `index`, `limit`, `offset`, `fields`, `sort`, `array`, `chars`,
  `matches`, `metrics` and `grep`, or a list of up to 20 of them. What an entry leaves out comes
  from the call's own arguments. A list is answered as `results`, one answer per search in order,
  each with its `query` first, and a failing search carries `error` in its place while the rest
  still answer; a single entry answers as `query` does. Every entry is checked — window, array
  bound, index scope — before any runs. The searches run concurrently, share the byte allowance of
  one answer, and count against a rate limit as that many searches. Measured on a feature
  investigation over a 13.7-million-line repository, an agent spent 37 turns where a shell agent
  spent 22, one search per call; `queries` lets a survey of several questions be one turn.
- **A field's values over the matches, with counts** (ROADMAP A10). `"metrics": {"values":
  [fields], "top": N}` on a search, or `values(field)` and `top N` inline, answers each field's most
  frequent values over every document the query matches — not the page — each with how many
  matching documents hold it: `metrics.values.FIELD = {"counts": [{"value", "count"}], "other":
  N}`, `top` of them (10 by default, at most 1000), `other` summing the rest. String and boolean
  fields, text fields under `raw` or `raw_fold` (so a `dirname` ghost counts by directory), and
  numeric and date fields with a fast column; a text field that splits words, `id` and the rest
  are refused with `400` before any shard runs. Read from the fast column when there is one,
  otherwise from the field's postings intersected with the matches, so a string field needs no
  column to be counted. Each segment, shard and node keeps at most 1,000 values and the node
  answering cuts to `top`; a source holding more marks the field `"exact": false`. Over 2 million
  matches with a distinct value each it takes about 90 ms from a column and 170 ms from postings.
  A list counts each distinct element once per document. HTTP, MCP `search_index`, the SDK and
  `cameodb search --values F --top N`.
- **The query syntax reference as an MCP resource, `cameodb://syntax`** (ROADMAP A2). Listed
  first by `resources/list` and readable by any key, since it names no index. The session
  instructions and the tool descriptions point there; `validate_query` with no arguments still
  returns the same document, for a client that does not read resources.

### Changed

- **MCP search answers are shaped for the agent reading them** (ROADMAP Y9). With `fields`, `search_index`
  and `search_across_indexes` answer with a table: `columns` names the fields once, in the order
  asked, then any metadata a hit carries (`_grep`, `_truncated_arrays`, `_matched_elements`), and
  `rows` holds one array per hit. Without `fields` the hits stay whole documents. The engine's
  account of itself — `stats`, `took_ms`, `hits_returned` — is left off; `total_hits`, `limit`,
  `offset`, `errors`, `grep` and `_warning` stay. `_score` comes back only when named in
  `fields`, to three significant digits, and a grep's lines come as `[line, text]`. On a set of
  nine code-navigation tasks the answers are 58% of their former size, and the tokens an agent
  spends on them fell from 6,349 to 4,080 — against 7,868 for the same tasks done with `rg`. The
  HTTP API is unchanged and still returns all of it.
- **`describe_index` states each flag's default once** (ROADMAP Y9). A field carries `searchable`,
  `sortable`, `returned`, `default_search` and `shadow` only where it differs from
  `field_defaults`, and `query_hints` lists per type the forms it supports (`types`) and per form
  what changes its result (`caveats`), once instead of under every type sharing the form. Nothing
  is dropped; a code index's description fell from 25.6 KB to 18.0 KB. `describe_index` takes
  `fields` to describe some fields only, with the hints their types need, and refuses a name the
  index does not have with the ones it resembles.

### Fixed

- **A string field the stored schema lacked read back as text.** When a field is in the built
  index but not in the stored schema, its type is derived from the column, and the derivation took
  every indexed string column for text. It now reads the column's tokenizer: the raw tokenizer
  with basic postings is a string (ROADMAP N17).
- **Listing an index's searchable and sortable fields opened it from disk on every call.** Both
  now read the cached reader's schema when the index has one, and `meta.json` once otherwise
  (ROADMAP N17).

### Security

- **The cluster transport moves to libp2p 0.57**, which retires eighteen advisories the node
  carried through libp2p 0.56: the seventeen in hickory-proto and -resolver 0.25 (now 0.26.4) —
  among them RUSTSEC-2026-0491, a spoofed DNS or mDNS packet making the decoder reserve ~18 MB —
  and libp2p-gossipsub's (now 0.50.1). kameo, the actor library, has not released its move to
  libp2p 0.57, so it is taken from its repository at a pinned commit (`1b6bffb`, five commits past
  0.22.2) until it does; the SBOMs name that commit. yamux moves from 0.12/0.13 to 0.14, and a
  connection carries at most 4,096 concurrent streams, where it carried 8,192: the most yamux 0.14
  takes at its connection window.
- **url 2.5.8 → 2.5.9** (with form_urlencoded 1.2.3), for RUSTSEC-2026-0592.
- **Three advisories remain excepted**, review-by 2027-03-31: RUSTSEC-2026-0620 (curve25519-dalek
  4.1.3's AVX-512 backend, compiled only on a nightly compiler, still reached through libp2p-noise's
  `snow`), RUSTSEC-2024-0436 (`paste`, a finished proc-macro, through libp2p's interface watcher on
  Linux) and RUSTSEC-2026-0543 (`chrono` unmaintained: no vulnerability, no fixed upgrade, replaced
  in 0.4.x).
- **The Docker Compose files run every container with no Linux capabilities.** Each node and the
  single-node service drop them all (`cap_drop: [ALL]`) and set `no-new-privileges`; a node runs
  as a non-root user on ports above 1024 and used none, so nothing it does changes. The cluster
  file's load balancer is now `nginxinc/nginx-unprivileged`, which needs none either: it listens
  on 8080 inside its container, and the cluster is still reached on host port 9480. The stock
  `nginx:alpine` needed `CHOWN`, `SETUID`, `SETGID` and `NET_BIND_SERVICE`.
- **`tools/hr-lexicon`'s review cache is JSON, not a pickle**, so reading it runs no code.

### Performance

Measured 2026-11-29 with `cameodb-bench` on one node: Apple M5 Pro (15 cores), 4 shards, default
configuration (`wal_sync = true`, `quick_repair = true`), closed loop, 15 s after a 5 s warmup,
client on the same machine. Operations per second, documents per second for bulk.

| Workload | 0.3.6 | This release |
|---|---|---|
| Search, 4 concurrent | 16,698/s, p99 344 µs | 15,838/s, p99 352 µs |
| Search, 12 concurrent | 26,900/s, p99 790 µs | 26,767/s, p99 690 µs |
| Bulk, 500 documents per request, 16 concurrent | 125,724 docs/s | 124,000 docs/s |
| Bulk, 5,000 documents per request, 32 concurrent | 340,402 docs/s | 324,000 docs/s |
| Single writes, 16 concurrent | 591/s | 400–560/s |
| Single writes, 64 concurrent | 2,011/s | 990–1,220/s; 1,980–2,000/s with `quick_repair = false` |

Search and bulk hold their 0.3.6 numbers, with a lower tail on search. The new search features —
term regex, grep, leading wildcards — run only when a query asks for them, and cost the others
nothing. Durable single writes are lower since 0.3.7 because of `quick_repair`, on by default:

- **What it is.** `[storage] quick_repair` records the store's allocator state on every commit,
  so a node killed rather than shut down — a crash, an out-of-memory kill, a power loss — reopens
  each shard in milliseconds. Without it, each shard's file is checked and repaired page by page
  before it opens: seconds per gigabyte, minutes for a large shard.
- **What it costs.** A second flush per durable commit. Large concurrent bulk spreads it over
  many documents and does not show it (the table above); single writes and light bulk do. On
  macOS, where every flush is a full-device `F_FULLFSYNC`, that is up to half of single writes at
  64 concurrent and about 30% of bulk at 4; a Linux host with a fast disk pays less. It changes
  nothing about what a crash keeps — that is `wal_sync`'s.
- **When to turn it off.** On a node whose job is maximum durable write throughput and which can
  afford a slow restart after a crash. Details and measurements:
  [What `quick_repair` decides](docs/CONFIGURATION.md#what-quick_repair-decides).

## [0.3.10] - 2026-11-15

**Upgrading from 0.3.9.** No config change is needed for a node to start, and every new setting
is off until set. 0.3.10 opens 0.3.9's data as it is. Six things change what an existing
deployment sees:

- **0.3.9 cannot read what 0.3.10 writes.** Documents are now stored compressed (see Added), and
  a 0.3.9 node reading a compressed row fails that read. There is no downgrade once 0.3.10 has
  written to a data directory; keep a copy of the data directory if you need a way back.

- **An index declaring `raw_fold`, `cjk`, `cjk_fold`, `cjk_ja_fold` or `cjk_ko_fold` needs
  0.3.10.** A 0.3.9 node cannot build them, so it cannot open such an index after a downgrade,
  and on a cluster a peer still on 0.3.9 refuses the schema with `400`: upgrade every node before
  declaring one. Existing fields are unchanged.
- **MCP `describe_index` no longer returns `indexed`, `stored`, `fast` or `index_record_option`.**
  A client that read them reads `searchable`, `sortable`, `returned` and `tokenizer` instead (see
  Changed). `GET /api/{index}/_config` still reports the declaration.
- **A cluster that holds an index refuses a node it has never known.** A node started with an
  empty data directory is refused and exits with a failing status, where it used to be taken in
  and leave documents in two places (see Fixed). Grow a cluster before its first index; a node
  whose disks move to another machine rejoins as itself (DEPLOYMENT, "Moving a node to another
  machine").
- **The audit trail records a request refused with `429` or `403` as `denied`**, no longer
  `allowed`: a consumer counting refusals by `outcome` now sees them.
- **A delete by query that runs out of time answers `200` with `"complete": false`.** Where a
  large delete used to outrun the request timeout and answer `408`, leaving what it removed
  unknown, it now stops between rounds, keeps what it deleted and reports `remaining` (see
  Changed). A client that reads `200` as "every match is gone" checks `complete`, and sends the
  same request again to continue.

On a cluster, upgrade the nodes together: until all run 0.3.10, old and new nodes disagree on the
shard-map checksum and send each other their full maps, which costs only those sends. A 0.3.9
peer ignores the spent-budget field a forwarded operation now carries.

### Added

- **Documents are stored compressed.** A document row in a shard's `store.redb` is LZ4-compressed
  against a dictionary of the index's own first documents: up to 64 KB, filled as they are
  written, then fixed. Each row records how much of the dictionary it was compressed against, so
  every row stays readable as the dictionary fills and nothing is ever re-encoded. Nothing
  needs configuring; zstd can be chosen instead (next entry). Existing rows are read as they are and compressed when next written;
  `cameodb compact --rewrite` compresses every row of a stopped node's files in one pass, each
  index against a full dictionary. Measured on text indexes, rows take 29% and 61% of their
  former bytes; a 3.0 GB shard of mostly synthetic benchmark documents rewrote to 310 MB in 9 s.
  On the benchmark, bulk ingestion rose from 32–33k to 38–39k documents a second, and single
  writes and search latency were unchanged. A dictionary holds text of the documents that
  filled it until the index is deleted, including ones deleted since.

- **`[storage] document_compression`: LZ4 or zstd for stored documents.** `"lz4"` is the
  default, and what a config without the setting gets; `"zstd"` compresses at zstd's level 1
  against the same 64 KB dictionary. Measured on one shard's rows, each against a full
  dictionary: prose of 2.7 KB a document is stored at 45.0% of its bytes with zstd against
  61.0% with LZ4, short text records at 25.2% against 29.6%, generated benchmark documents at
  12.0% against 13.2%. A row compresses in 2.3–9.0 µs with zstd against 4.5–9.0 µs with LZ4,
  and decompresses in 1.1–4.2 µs against 0.3–1.3 µs; an index written with zstd keeps 110 KB
  more per shard in memory. No node-level benchmark was run with zstd. The setting decides
  writes only: a row records its method, a node reads both whatever it is set to, an index may
  hold both, and changing the setting re-encodes nothing. `cameodb compact --rewrite`
  recompresses every document with the configured method, in either direction, and
  `--rewrite --dry-run` estimates the result. Per node; also `--storage-document-compression`
  and `CAMEODB_STORAGE_DOCUMENT_COMPRESSION`. The startup summary names the method. No new
  dependency is built: it is the zstd Tantivy already links.

- **`raw_fold` tokenizer: a whole value matched in any case.** `raw` keeps a value whole and keeps
  its case, and every analyzer that lowercases also splits into words, so a field of names, codes or
  labels whose case varies in the data had no exact match a reader could hit: `Vlada Republike
  Hrvatske` beside `PREDSJEDNICA REPUBLIKE HRVATSKE`, `RJEŠENJE` where a reader types `rjesenje`.
  `raw_fold` keeps the value as one term, lowercased and with diacritics removed, on a `text` field;
  a value, a quoted value, a prefix, range bounds and an `IN` set are folded the same way, and hits
  return the value as written. Its postings default to `Basic`. A new name: no existing field
  changes, and a field that already holds data takes it by reindexing.
- **`cjk` and `cjk_fold` tokenizers: Chinese, Japanese and Korean searchable by word.** Every
  analyzer so far made one term of a whole clause between two punctuation marks, so only a query
  for exactly that clause matched (on a sample of classical Chinese books, `道` found 11% of the
  chunks holding it and `孔子` 4%). `cjk` indexes each Han, kana or Hangul character alone and
  paired with the next, at one position, and a query word becomes a phrase over them: a character
  matches wherever it stands, a word where its characters stand together. Latin words and numbers
  in the same text index as under `default`. `cjk_fold` folds traditional Chinese to simplified
  first, by a 12 KB table of 2,974 pairs derived from OpenCC's `TSCharacters.txt` (Apache-2.0)
  with reviewed overrides (`著`→`着`, `藉`→`借`, `瞭`→`了` and others), so either script finds both;
  it is for Chinese only. Both are new names: existing fields are unchanged, and a field uses them
  by declaring one. The table is built by `tools/cjk-fold`.
- **`cjk_ja_fold` and `cjk_ko_fold` tokenizers: old and new Japanese kanji, Korean Hanja and
  Hangul, find each other.** `cjk` keeps two spellings of one word apart, and `cjk_fold`'s Chinese
  table would turn Japanese into Chinese forms (氣 to 气, where Japanese writes 気). `cjk_ja_fold`
  folds old-style kanji to the post-war forms first (`淸吉` and `清吉`, `讀書` and `読書`), by a
  table of 905 pairs from OpenCC's `JPShinjitaiCharacters.txt` reversed and Unihan
  `kJapaneseNewVariant`, with reviewed additions and the compatibility ideographs; on 21 Japanese
  novels of 1900–1930 it folds about 6% of the kanji. `cjk_ko_fold` reads each Hanja as its Hangul
  syllable by Unihan `kHangul`, with the initial-sound rule on the first of a run (`女子` and
  `여자`, `子女` and `자녀`), and composes decomposed Hangul. New names: existing fields, `cjk_fold`
  included, are unchanged. The tables are built by `tools/cjk-fold`, which replaces
  `tools/zh-fold` and gives the Chinese table unchanged. Unihan is under the Unicode License v3,
  added as `licenses/LICENSE-UNICODE-3.0`.
- **`[search] reclaim_deleted_ratio`: the disk deleted documents hold, given back without
  asking.** A delete marks a document dead in its segment, and the default merging never rewrites
  a segment because of deletes alone, nor one past ten million live documents — so after a large
  delete the disk stayed taken until `POST /_admin/index/{index}/merge`. Set between 0 and 1, every
  segment whose deleted share passes it is rewritten on its own, on the index's merge threads,
  after the commit that made the deletes count: one segment at a time, so each rewrite costs that
  segment's live documents and needs free disk for them while it runs. Each is logged as
  `Reclaiming deleted documents`. Default `0`, off: a node that does not set it merges exactly as
  before. `--reclaim-deleted-ratio` / `CAMEODB_RECLAIM_DELETED_RATIO`. The documents themselves, in
  redb, are still returned by `cameodb compact`.
- **Min and max: `"metrics": {"min": [...], "max": [...]}` on a search.** The lowest and highest
  value of `i64`, `u64`, `f64` and `date` fields over every document the query matches — not only
  the page — returned as `metrics` beside `total_hits`; with `"limit": 0`, the count and the range
  alone. Read from each field's fast column in its own type, so an integer is exact at any size
  (Tantivy's aggregation API, which answers in `f64`, would have returned 2⁵³ + 1 as 2⁵³) and a date
  comes back as RFC 3339. An array counts every element; a field no matching document holds is
  `null`, not `0`. Merged across shards and nodes, carried in the streamed search's footer, taken by
  MCP `search_index` as `metrics`, by the SDK's new `search_request` and by `cameodb client search
  --min FIELD --max FIELD`. Any other field — text and string included, whose column would answer a
  null that reads as "no data" — is refused with `400` before any shard runs.
- **`min(field)` and `max(field)` in the query itself.** The metrics above can be written as
  clauses in the run of modifiers that ends a query — `title:rust min(price) max(year)`,
  repeatable and comma-listing (`min(a, b)`) — so the REPL, `cameodb client search`, HTTP and MCP
  `search_index` reach them through one grammar. A `"metrics"` field given beside them wins, the
  precedence every explicit field holds over its inline form. A clause on
  `search_across_indexes`, which drops metrics, is refused, as is an unmeasurable field. The REPL
  completes the clauses, and the numeric and date fields inside them.
- **The REPL completes fields in `delete --query`.** The words after `--query` are the delete's
  own query until the next flag, so they complete to the index's fields the way a search does;
  `--ids-file` completes paths.
- **Moving a cluster node to another machine, documented.** DEPLOYMENT describes starting a
  node's whole data directory on a machine with another address, where it rejoins as itself, and
  the cluster suite rehearses it.

### Changed

- **MCP: a field says how a query value meets it.** `describe_index` describes each field by what a
  query can do with it: `searchable`, `sortable`, and the new `returned` (false for a ghost alone),
  without the schema's `indexed`, `stored`, `fast` and `index_record_option` — `stored: false` was
  read as "hits do not carry this field" when every hit does. `GET /api/{index}/_config` still
  reports them. A new `tokenizer_hints` array gives each tokenizer's matching rule once — whether
  case counts, whether a word finds its other forms, whether an unaccented word finds an accented
  one — and `validate_query` gives it per field the query names. The per-type `query_hint` carries
  only the caveats true of that type, each under its operator, and the `string` hint says that the
  whole value is one term, case included: `authors:"austen, jane"` matches nothing where the data
  holds `Austen, Jane`, and nothing said so. The session instructions and the orchestrator skill
  tell an agent how to read a field's description and how to learn a field's values before
  filtering on them: a value in the case the description's examples show first, and a value from
  the question that finds nothing retried once with its spellings in one `IN` set. A search that
  matches nothing — on `search_index`, or on every index of `search_across_indexes`, each against
  its own schema — checks each plain value or `IN` set on a field matched as a whole value as written
  (a `string` field, or a `text` one under `raw`) alone, at most three counts side by side, and
  every one that matches nothing on its own is named in `_warning`, several sharing one
  explanation — a value with that set written out (`authors: IN ["austen, jane" "Austen, jane" "Austen, Jane" "AUSTEN, JANE"]`;
  a value with no letters, such as an id, and a set, the retry already made, get no retry,
  only where the field's values are written),
  in place of the general advice about `AND` and phrases, which pointed elsewhere; without such a
  clause the general advice stays, and no longer reads a quoted value as a phrase; `describe_index` gives every field its keys
  in one order.
- **Under a bulk load, the commit interval decides the commits again.** With
  `commit_interval_ms` set, an index also commits once it holds a count of uncommitted operations
  whatever the clock says, to bound what a restart replays. That count was 20 ×
  `default_batch_size` — 20,000 by default, which a shard taking 15,000 documents a second
  reaches in 1.3 s, ahead of its 2-second interval, so a bulk load committed about half again as
  often as the interval asks. It is now 100 × `default_batch_size`, 100,000 by default; bulk at
  eight connections on a 4-shard node measured 61–63k documents a second against 57–59k. An
  index still commits once it holds four writer arenas (`indexer_memory_min_mb`) of uncommitted
  bytes, so large documents do not stretch the replay. Both limits are per index, per shard. A
  node that set `default_batch_size` to move this count gets five times the count it had.
- **A delete by query on an index that is being written to no longer looks every match up in
  the document store.** A document deleted since the last commit is still in the index the find
  reads, so the find checked each match against the store whenever the index had any uncommitted
  write, and its count walked every candidate for the same reason. On an index under continuous
  ingestion that was every delete by query. Only an uncommitted delete can make a match stale,
  so the check — and the walk a count needed — now runs only while one is waiting; otherwise the
  count is the index's own and the find resolves ids alone. On a 4-shard node taking bulk and
  single writes beside 500 searches a second, a delete of 50,000 documents took 0.37–0.59 s
  against 0.53–1.14 s, and the searches beside the deletes had a median of 11 ms against 66–82 ms.
- **A flood of searches no longer shuts writes out at the door, nor a flood of writes
  searches.** `max_concurrent_requests` was one count for every request, so a search storm held
  every permit and the node answered its writes and deletes `503` while its writer threads were
  idle. Searches (both search routes and `/mcp`) may now hold three quarters of the count at
  once, and so may writes (the document, bulk and delete-by-query routes); other routes are
  bounded by the count alone. With 16 permits, 64 search connections and 4 writers, 40,222 writes
  were refused in 15 s before and none after, the searches served at the same rate. The `503`
  names the bound it met: `Too many concurrent search requests`, `Too many concurrent write
  requests`, or `Too many concurrent requests`. A node that serves one kind only now admits
  three quarters of the count — 96 of the default 128; one that runs pinned at the count on a
  single kind raises it by a third to keep what it had.
- **A delete by query is paced to the request's budget and bounded.** It runs in rounds of
  10,000 spread over the shards that hold matches, sharing their writers with regular writes and
  committing each shard once at the end rather than per round. When the budget cannot cover
  another round it stops, starts the commit of what it removed without waiting for it, and
  answers `200` with `"complete": false` and `remaining`, the matched count less what was
  deleted; the same request continues it, and nothing is deleted twice. A request deletes at most
  a million documents per node, answering the rest as `remaining`. A delete's response carries
  `remaining` and `complete`. The count is charged one search against `tool_calls_per_minute`, so
  a `dry_run` and a delete refused past `max_docs` cost one search; the delete is admitted
  against `write_documents_per_minute` on its matched count, as a bulk delete is on its document
  count, and charged only what it deleted.
- **Shards no longer all commit at once.** Each shard's `commit_interval_ms` runs up to half
  again as long, staggered by its place on the node, and a shard's writer makes at most one
  interval-due commit per drain, carrying the rest to the next; the backstop still commits at
  once.
- **A single term or `*` is counted from the index, and its page pruned.** A relevance page was
  collected beside its count, which walked every match and kept Tantivy from skipping the blocks
  that cannot reach the page. A single term (`field:value`) or match-all now collects its page
  alone and takes its count from the index — the term's document frequency or the index's live
  count, or an unscored walk of the term's postings on a segment with deletes — and a `limit 0`
  count of either reads it the same way. Other queries and sorted pages keep the single walk,
  since a count apart would walk their matches twice. Min and max ride the page's walk rather
  than a second parse and walk.
- **Searches are not held behind writes waiting for a worker.** A write that cannot take a
  worker slot is set aside, and the searches queued behind it are served. Writes still start in
  arrival order, hold at most three quarters of a worker's slots, and are refused at their
  deadline while set aside. And a merge that finishes after an index's last commit is picked up
  by the next search, which checks the index's `meta.json` at most once a second and reloads its
  reader when the segments changed; no timer or thread is added.
- **redb 4.4.0 → 4.6.0.** A damaged store file is reported as `Corrupted` rather than panicking
  (4.5.0), and 4.6.0's repair no longer falls back to a commit slot that failed its checksum,
  which could open a damaged file as an empty one. A new database file starts at 72 KiB rather
  than about 1 MiB, and redb trims a file's unused tail the first time it is opened again.

### Fixed

- **`sort seq asc` sorted nothing.** Only `sort seq:asc` was a sort; with a space the three words
  were searched for, ORed, so `book_id:1342 sort seq asc` — the recipe schema descriptions give
  for reading a record in order — returned a million rows of a 19.7M-row index by relevance, with
  no warning. `sort field asc` and `sort field desc` are now the same as the colon form, on HTTP
  and MCP; `sort by date` stays query text.

- **On a cluster, a search the index cannot answer is refused, not answered as a partial page.** An
  unsortable sort, or a query whose every clause was dropped, is decided by each node against the
  same schema; the node that received the request answered its own refusal as an empty block, and
  its peers' copies of it as failures inside a `200` (`stats.shards.failed` and `errors`). The
  receiving node's refusal is now the answer — the `400` a single node gives — on both the plain and
  the streamed cluster merge.
- **An index's document count could stay at its pre-commit value for an hour.** `/_indexes`
  serves counts and sizes from a per-shard cache kept up to an hour. A write batch dropped the
  entry, but before the commit that made the batch searchable, so a request in between measured
  the old reader and cached it, and the commit did not drop it again. A client that cannot
  commit (a key without `node-admin`, waiting on the node's own commit clock) read the old count
  for the hour: a load with deletes on a 4-shard node reported 181 documents more than it held,
  while a search counted the right number. Every reader reload — on a commit, after recovery,
  after a merge — now drops the index's cached sizes, so the count follows the next commit
  (about 4 s after the deletes on a 2-second commit clock, where it stayed past 90 s before).
  The cache stays: a count with `data_size=true` walks the document store.
- **Startup reports the shards the node runs with, not the setting.** The configuration block
  printed `Number of shards:` from `num_shards_init`, which is read only on the first start from
  empty data paths: a node restarted with the setting changed kept its shards on disk while
  reporting the new number. It now prints the node's shard count, and when that differs from
  `num_shards_init` says so on the line (`1 (num_shards_init = 4 applies only to empty data
  paths)`). CONFIGURATION describes
  `num_shards_init` as the node's shard count, fixed when its data is created, and the two ways to
  change it.
- **A second Ctrl+C ends a node that is shutting down.** "Press Ctrl+C again to force" did
  nothing: the node checked for a second signal only while it waited for the first, and with its
  own handler installed the default one no longer ended the process. The 120-second shutdown
  limit could not fire either — it was checked between phases whose own timeouts sum to 100 s, so
  only a phase hung past its timeout could exceed it, and that phase never returned to be checked.
  A watchdog started with the shutdown now exits with status 1 on a second SIGINT or SIGTERM
  (Ctrl+C, close or shutdown on Windows), or once the shutdown passes 120 s.
- **The audit trail records a rate-limited or quota-refused request as `denied`.** The key had
  passed the gate before `[security.limits]` (`429`) or a tenant's quota or scope (`403`)
  refused the request, and the record said `"outcome": "allowed"`. It now says `denied`, with the
  reason the caller was given; a refused write is counted in a `write_stats` total of its own.
- **A streamed search keeps its query out of the log and in the audit trail.** `POST
  /api/{index}/search/stream` logged the caller's query at `info`, where the plain search logs
  it at `debug`, and with `record_query_text = true` its audit record carried no query. It now
  matches the plain search on both.
- **Listing indexes no longer opens them.** `GET /_indexes` counted each index's documents
  through a reader, and opening one for a closed index is an admission to the open set: under
  `max_open_indexes`, one listing closed the indexes in use to open each one it listed, then
  closed those again. A closed index is now counted from its stored documents, the count it
  reports open.
- **`client data load`: a code column keeps its leading zeros in an index that lacks it.** A CSV
  column the existing index had no field for was read cell by cell, so `007` was sent as the number
  7 while the scan reported the column as text, and the node created an integer field from it. Such
  a column is now loaded as the scan typed it. A field the index declares still decides, and JSON
  sources, whose values carry their own type, are unchanged.
- **`client data load`: a JSON Lines file is no longer read as one JSON document when the 64 KiB
  sample ends inside a multibyte character.** The sample failed as UTF-8 as a whole, which skipped
  the JSON Lines check; the cut character is now left out of the sample.
- **A cluster node's saved topology is the latest one.** Each change to the cluster wrote its
  snapshot to `metadata.redb` from a task of its own, so two close together could commit in either
  order, and the node could restart on the older ring and assignments. One writer now takes them in
  turn, the latest last.
- **Nodes built apart agree on whether their shard maps match.** The checksum two nodes compare
  came from Rust's `DefaultHasher`, whose output can change from one Rust release to the next, so
  nodes built with different toolchains never matched and sent each other their full map at every
  exchange. It is now xxh3 over a fixed layout. Upgrade note: during a rolling upgrade from an
  earlier 0.3.x, the old and new nodes disagree on it until all are upgraded, which costs only
  those full-map sends.
- **Cluster nodes trade shard maps as soon as they connect, with a node down.** A node exchanged
  its shard map with a peer only once every configured node was connected, so with one node down
  — a fresh cluster missing a node, or a restart while one was stopped — the others learned each
  other's shards only from the 10-second pull, 12–15 s in. The exchange now runs on every
  connection and every shard registration. The shard records nodes published to the DHT, which no
  node read any more, are no longer written; the DHT still maps peer ids to node ids.
- **A node with new shards is refused by a cluster that holds an index.** A node the cluster had
  never known — started with an empty data directory — brought shards whose tokens took key
  ranges from every index, while no document moved: a later write of an existing id landed on the
  new node and left the old copy behind, so a search returned both and a delete by id missed one.
  The members now leave such a node's shards out of their ring and tell it why; the node, holding
  no documents, shuts down with that reason and a failing exit status. A node restarted on its own
  data directory is never refused, nor is any node while no index exists.
- **A cluster node no longer runs work for a request whose time is already up.** An operation
  forwarded to the node that owns it started a fresh clock there, so the owner ran a search or a
  write for a client the first node had already answered with a timeout, and a retried forward
  spent the owner's writer time again. A forwarded operation now carries how much of its request's
  time is spent, the owner refuses it with `503` when none is left, and its deadline checks run on
  the request's clock. Older peers neither send nor need the field.
- **Shutdown ends every task a node has waiting on a peer.** The shard-map sync, the schema sweep,
  the sweep after a peer connects and the exchange after shards are registered ran outside the
  cancellation that ends peer tasks before the swarm stops, so one still waiting on a peer at that
  moment could panic inside the actor library.
- **An index keeps its idle commit after a shard's writer thread is replaced.** A shard replaces
  its writer thread if that thread dies. An index with an idle commit pending at that moment got
  no idle commit again until the node restarted: the writes that ended a burst were durable, and
  stayed out of search until a later write to the index brought a commit. The idle commit now
  goes to the replacement writer, so the writes acknowledged before the crash are searchable
  after `supervisor_timeout_secs` with no further write.
- **A search and a commit no longer reload an index's reader at the same time.** A search that
  finds a background merge has finished reloads the index's reader, and so does every commit.
  Two reloads at once finish in either order, so a search's reload begun before a commit could
  replace the commit's, leaving the reader without the newest commit until the next commit or
  merge — the reader a delete by query takes to be current. Found by reading the reload path,
  not seen in a run. Reloads of one index, and the first open of its reader, now run one at a
  time; a commit waits its turn, and a search leaves the reload to the one already running.
- **A request the node had not started when it shut down is answered as not started.** A
  request taken by a worker but still waiting for a slot when the node stopped was dropped, and
  its client was told the outcome was not confirmed — the answer for an operation that may have
  run. These had not run: each is now answered `503` with `the node is shutting down; the
  operation was not started`, so a client can retry a write without checking for it first.
- **A bulk request refused under load reads as `503`, not as a broken connection.** The door
  refused a request without reading its body, and the connection closed while the client was
  still sending: the client reported the `503` or a transport error, whichever it noticed first,
  and in the second case had no `Retry-After` to wait by. Small requests were not affected. A
  refused request's body is now read and discarded first, up to 4 MB and 250 ms; of 33,000
  refused bulk batches of 2,000 documents, 1,258 reached the client as transport errors before
  and none after, with no change in throughput. A larger or slower body is answered at once, as
  before, with `Connection: close`.
- **A worker goes on serving searches however many writes wait on it.** A worker sets a write
  aside when no writer slot is free and serves the reads behind it, but it took reads and writes
  off one queue, and stopped taking either once it held twice its width in set-aside writes — 22
  writes on one worker at the default width of 8. The searches behind them then waited for a
  writer thread they did not need. Out of reach on a node of four or more shards at the default
  `max_concurrent_requests`, and reachable with one or two shards, or a raised limit, when a
  writer thread is slow. Each worker now has a queue for reads and one for writes: at its limit
  of set-aside writes it stops taking writes and goes on taking reads, and a full write queue
  refuses writes alone. `/_admin/workers` reports `queue_capacity` for both queues together,
  twice the figure it gave.
- **A search no longer closes an index that is being written to.** Opening an index for a
  search could evict a colder one to stay under `max_open_indexes`, and closing an index with a
  writer commits it, so a search could commit someone else's writes on a read thread. A search now
  makes room only among indexes open for reading; when every colder one holds a writer, the
  search's index is admitted one past the cap and the next search's takes its place. CONFIGURATION
  now says what the cap counts: one opening per index per shard, so 32 at 4 shards holds 8 index
  names.

## [0.3.9] - 2026-11-05

**Upgrading from 0.3.8.** No config change is needed for a node to start; every new section is
off until set. Three things change what an existing deployment sees:

- **Reindex** fields under `it_stem` or `it_stem_fold`, and fields under `hr_stem` or
  `hr_stem_fold` that hold Cyrillic text: queries are now analyzed to terms those fields were not
  indexed with (see Changed).
- **On a cluster, upgrade every node first.** A schema with ghost fields is refused while any node
  runs 0.3.8, and a node on 0.3.8 answers a cut array with its head rather than its matching
  elements.
- **A node claims its data directories** (`cameodb.lock`, `cameodb.owner`) before it reads them.
  A container *re-created* after an unclean exit has a new host name and is refused until
  `cameodb unlock <data path>`; a restarted one takes the record over. See DEPLOYMENT, "One
  process per data directory".

Upgrading from 0.3.7 or earlier, the 0.3.8 note on API key digests below applies as well.

A key minted, changed or revoked through `/_keys` or `/_tenants` applies on the node that took
the request; on a cluster, the other nodes do not see it.

### Added

- **OAuth for MCP clients.** With `[security.oauth]` (`enabled`, `issuer`, `signing_key_file`), the
  node is the OAuth 2.1 authorization server for its own `/mcp`, so ChatGPT, claude.ai, Claude
  Desktop and other clients that connect by URL sign in without a header: discovery
  (`/.well-known/oauth-protected-resource`, `/.well-known/oauth-authorization-server`), dynamic
  client registration (`POST /oauth/register`), an approval page where the user pastes the key
  they already hold (`/oauth/authorize`, PKCE `S256` only), and `POST /oauth/token` with refresh.
  The token acts as that key with `read` alone, on `/mcp` alone, and stops working when the key is
  revoked. Nothing is stored: registrations, codes and tokens are signed with one secret, made by
  `cameodb keygen --oauth-secret-out` and the same on every node. Refreshing never reaches past
  `approval_max_age_secs` (90 days) from the user's approval, so a leaked refresh token, which
  stays usable after use, has an end. Redirect URIs are printable ASCII, loopback ones exactly
  `host[:port]`, and request errors are shown on the page rather than redirected before the user
  acts. The `401` from `/mcp` now names
  `resource_metadata` when the section is on, and every `401` for a presented key or token carries
  `error="invalid_token"`.
- **Keys minted and revoked through the node.** A `provisioner` key — a new role holding the new
  `key-manage` capability and nothing else — mints `writer` and `reader` keys over HTTP and
  revokes them: `POST /_keys`, `GET /_keys`, `DELETE /_keys/{key_id}` for users and agents with
  no tenant, each scoped by its own `allowed_indexes`, and `/_tenants/{tenant}` and its `keys`
  for companies as tenants. The node writes the keys to files named by
  `[security.managed_files]` (`dir`, `keys`, `tenant`), reloads them at once, and undoes a change
  its own loader refuses; the key itself appears only in the minting response, the file holds
  its digest, in a file only the service can read (0600). Changes carry a `revision`, checked with `If-Match` (`412`). `allowed_tenants`
  bounds a provisioner to some tenants. Outside `/_admin`, so the routes are mounted under the
  `external` profile. On a cluster a change applies on the node that received it.
- **A key's indexes change in place.** `PATCH /_keys/{key_id}` with `{"allowed_indexes": [...]}`
  rewrites the scope of a key with no tenant; its holder keeps the key, and the new scope holds
  from its next request on. The list is required and replaces the old one: a key is never
  widened to every index this way. `client keys set-indexes` and the SDK's `update_key_indexes`
  do the same.
- **A provisioner grants only its own indexes.** A `provisioner` key with `allowed_indexes`
  mints and changes keys, and scopes tenants, only within that list (`403` otherwise); a key
  with no list, which would reach every index, is refused to it. Without the list it grants any
  index, as before.
- **`include`: key and tenant files beside the config.** `include = ["keys.d/*.toml"]` adds
  `[[security.api_keys]]` entries and `[security.tenants.<name>]` tables from other files,
  relative to the config file's folder; anything else in them is refused, and a tenant or key
  hash defined twice is refused naming both files. A change to an included file reloads the key
  ring by itself — on Windows, the first reload besides the endpoint. The DEB, RPM and MSI create
  `keys.d` writable by the service; under systemd, `ReadWritePaths` opens that one folder.
- **A tenant can scope its keys.** `allowed_indexes` on `[security.tenants.<name>]` bounds every
  key of that tenant; a key's own list narrows within it. A key list reaching past its tenant,
  and two tenants' overlapping scopes, are refused at startup. Tenants stay opt-in: a key with no
  tenant is scoped by its own list as before.
- **`client keys` and `client tenants`.** The bundled client mints, lists and revokes keys and
  manages tenants; a minted key goes alone to stdout, or with `--key-out` to a new 0600 file. The
  SDK has the same calls, the minted key held as a redacted `Credential`.
- **`allowed_indexes` takes prefixes.** `["logs-*", "audit"]` reaches `logs-2026` and `audit`; an
  index created later under the prefix needs no new key. A bare `*` is refused.

- **Ghost fields: one stored text, a column per analyzer.** A text field declared with
  `"ghost": {"source": "text", "when": {"field": "lang", "in": ["en"]}}` is a search column filled
  from `text` for the documents whose `lang` is one of the listed values, analysed by its own
  tokenizer, and never stored. `not_in` takes the complement, so an `in` and a `not_in` on one list
  cover every document exactly once; without `when` every document with the source feeds it. The
  document store keeps the text once however many columns search it — one stemmed column per
  language beside the text as written, or the text unindexed and searched only through its ghosts.
  A document naming a ghost is refused — `400` from `PUT /document`, an entry in `errors` from
  `_bulk` and `document/stream` — and a ghost cannot be the routing field; hits never carry one, a projection naming one says
  where its value is, and a sort on one is refused. Making a populated field a ghost, or changing a
  ghost's condition, applies to documents written from then on and is listed under
  `applies_to_new_writes`; a ghost added beside a built index is listed under
  `pending_reindex_fields`. `GET /_config` reports the property and a saved read restores it. On a
  cluster, a schema with ghosts is refused while any node runs a build that does not know them —
  upgrade every node first.

- **`pt_stem`, a Portuguese analyzer.** Plurals are reduced to their singular, and the feminines
  Snowball leaves apart to their masculine, then the Portuguese Snowball stemmer runs, so
  `decisões` finds `decisão`, `municipais` finds `municipal`, `obrigatórias` finds `obrigatório`
  and `portuguesa` finds `português`. On the UD Portuguese treebank, 99.3% of plural nouns and
  93.5% of plural adjectives reach their singular's term, against 80.9% and 71.8% for Snowball
  alone, and 97.6% of feminines reach the masculine's, against 89.2%; verbs analyze as Snowball
  does.
  Accents are kept, so a query must write them.
- **`es_stem_fold`, `fr_stem_fold`, `pt_stem_fold` and `de_stem_fold`.** Accent-insensitive
  variants, as `it_stem_fold` is for Italian: a query typed without accents finds the accented
  word (`informacion` → `información`, `situee` → `située`, `decisoes` → `decisões`). Suffixes the
  stemmer reads only with their accent get it back before stemming, so forms still meet: on the UD
  treebanks, forms reaching their lemma's term fall from 90.8% to 90.6% (French), 94.0% to 93.7%
  (Portuguese) and 92.6% to 90.6% (Spanish, where the preterite `-ió` and imperfect `-ía` look
  like nouns once folded). `de_stem_fold` reads `ae`, `oe` and `ue` as umlauts, so `Haeuser`
  finds `Häuser`; `de_stem` already finds `Hauser`. The plain analyzers are unchanged.

- **A cut array leads with the elements the query matched.** A clause matches an element
  anywhere in an array, often far past what the `array` cap keeps, so a hit used to show none of
  what made it one. An array the cap cuts now keeps its matching elements first, in stored order,
  fills the rest of the cap from the others, and the hit names their stored positions:
  `"_matched_elements": {"string_ipv4": [1834]}`. A match is the query's positive clauses on
  that field, read by the field's own analyzer — terms, phrases, prefixes, ranges, sets, CIDR
  blocks, bare terms on the default fields; a clause on a ghost field leads its source's array. An
  array that is not cut keeps its order, so a response with nothing cut is unchanged. On by
  default (`[search] match_elements_first`); `"matches": false`, an inline `matches off` or the
  MCP tools' `matches` keeps every array's head. With `array 0`, the positions alone. On a
  cluster a node on an older build sends the head.

- **Delete by query.** `POST /api/{index}/delete` with `{"query": ...}` removes the documents
  the query matches, on every shard of every node, whatever the index's routing field. Exact
  clauses only — value, `IN` and range on `string`, numeric, `date` and `ip` fields, `true`/`false`
  on `boolean`, values on the document key, and a quoted phrase on a `text` field, checked against
  the stored value so `company:"Acme Corp"` does not delete `ACME CORP`; prefixes, wildcards, `*`,
  bare terms and a query with a dropped clause are refused before anything is deleted. A match
  past `max_docs` (`[search] delete_max_docs`, 100000 by default) answers `409` with the count and
  deletes nothing; `"confirm": true` deletes them. `dry_run` counts, `refresh` commits at the end.
  It deletes what matched at each shard's last commit, with no version check, and names nodes
  that did not answer. Charged per document like a bulk delete. The SDK's `delete_by_query` and
  `cameodb client delete <index> --query '…'` do the same.

### Changed

- **Tenant quotas reload live.** A changed `[security.tenants.*]` takes effect on SIGHUP,
  `POST /_admin/keys/reload` or a changed included file, checked against the usage already
  measured; it was reported as not applied until a restart.
- **`GET /_indexes` names each index's owning tenant** (`"tenant"`), absent for an unowned one.
- **A 404 says what is missing.** A missing tenant or key answers `"code": "tenant_not_found"` or
  `"key_not_found"`; an index still answers `"index_not_found"`.

- **`it_stem` and `it_stem_fold` bring together forms Snowball left apart.** A word of four
  letters or more that the stemmer left whole loses its final vowel as a longer word does, so
  `anni` finds `anno` and `altre` finds `altro`; every form of an `-iano`/`-icano` adjective meets
  the masculine (`italiane` → `italiano`); and `-trice` meets `-tore` (`scrittrice` →
  `scrittore`). On the UD Italian treebank, plurals reaching their lemma's term rise from 90.7% to
  95.5% and feminines from 89.3% to 98.0%; verbs analyze as before. **Reindex note:** fields under
  either analyzer were indexed with the old terms, and a query is now analyzed to the new ones, so
  such a field misses words like `anni` and `italiana` until its documents are written again.
- **`hr_stem` and `hr_stem_fold` read Serbian Cyrillic.** A word in Serbian Cyrillic is mapped to
  its Latin spelling before it is folded and stemmed (`љ` → `lj`, `њ` → `nj`, `џ` → `dž`, `ђ` → `đ`,
  `ћ` → `ć`), so `камен` and `kamen` reach one term and a query in either script finds text in
  both. A word with any Cyrillic letter outside the Serbian alphabet (Russian, Bulgarian,
  Ukrainian, Macedonian) is left as written. Latin text analyzes exactly as before.
  **Reindex note:** a field under either analyzer that already holds Cyrillic text was indexed with
  Cyrillic terms, while a Cyrillic query is now analyzed to Latin ones, so such a field finds
  nothing for a Cyrillic query until its documents are written again. Fields holding only Latin
  text are unaffected.

### Fixed

- **On Windows, a write could leave an index unwritable and its documents unsearchable.**
  Tantivy replaces `.managed.json` before each new segment file and `meta.json` at each commit by
  renaming a temporary file over it, and Windows refuses that rename while another handle — most
  often the antivirus scanning the copy written a moment earlier — holds the old file. The
  indexing writer died with `Access is denied` naming a segment file, and on a machine with
  Defender on, a first write to a new index hit it more often than not. The replace is now
  retried for up to about two seconds while the file is held. Separately, on every platform: a
  commit that found its writer gone, after a writer died or was removed, logged an error every
  few seconds and left the documents it held unsearchable until the next write to the index. It
  now reopens the index, which replays them from the WAL, and commits them.
- **`cameodb compact` failed on Windows** syncing the data directory after a rewrite, which
  Windows does not allow; it no longer syncs a directory there.
- **Two processes could open one data directory.** redb's file locks do not cross a container's
  bind mount (Docker Desktop, OrbStack, WSL2 on `/mnt/c`, some NFS mounts), and a node opens every
  store before it binds its port, so a node in a container and a node on its host could both open,
  and write, the same files. A node now claims every directory in `storage.data_paths` before it
  reads anything there: `cameodb.lock`, held with an OS lock, and `cameodb.owner`, naming the host,
  process, start time, version and node. A second process is refused with that name. A record left
  on this host by a process that did not exit cleanly is taken over at the next start; one naming
  another host — a container is a host of its own — is refused until `cameodb unlock <data path>`
  removes it. `cameodb compact` takes the same claim.
- **A damaged `metadata.redb` panicked the node at startup.** The file holds cluster bookkeeping
  — configuration, shard assignments, the node registry, the ring snapshot — not documents. It is
  now checked with redb's integrity check before it is read (6–7 ms on files of 0.8–3 MB). A
  single node renames a damaged one `metadata.redb.damaged-<UTC timestamp>`, logs an error naming
  both files, and rebuilds it from its shards at that start; a node with clustering enabled refuses
  to start, naming the file and the remedy, and leaves it in place. A panic inside redb while the
  file opens is caught and handled the same way, and an error that is not damage — permissions,
  a full disk — stops the node with that error instead of a panic.
- **A write to a key whose owner was never reached answered `500`.** On a cluster, a write
  whose shard belongs to a node this one has not connected to since it started — a peer still
  joining, or the old identity of a node rebuilt with an empty data directory — answered
  `500 Write operation cannot be broadcast - routing failed`. It now answers `503` naming the
  owning node, as for a peer that was lost. A write arriving before any shard claims its key
  answers `503` too.

## [0.3.8] - 2026-10-25

**Upgrading from 0.3.7 or earlier: every configured API key digest has to be replaced once.**
A key's digest is now SHA-256 of its 43-character body, not of the whole `cameo_v1_…` string, so
a digest computed by an earlier `keygen` no longer matches its key. The node starts and
`check-config` passes, and every request is then refused `401`, "the API key presented is not
recognised". The keys themselves are unchanged: nothing is re-issued and no key file is edited.
Replace the digests in `[[security.api_keys]]` `key_hash`, in each `key_hash_file`, and in
`CAMEODB_API_KEY_HASH` or `--api-key-hash`, on each node together with its binary — a new digest
does not match on the old build, and an old one does not match on the new — then reload
(`systemctl reload cameodb`, SIGHUP, or `POST /_admin/keys/reload`). Keep the old digests until
the upgrade is confirmed: a downgrade needs them back.

With the keys at hand, `scripts/ops/key-rehash.sh <key-dir> [hash-dir]` rewrites the digest files
in place and reports what it would change without `--write`; `scripts/ops/key-digest.sh
<key-file>` prints one digest. Without the source tree, the same digest is
`tr -d '[:space:]' < agent.key | sed 's/^cameo_v1_//' | sha256sum` (`shasum -a 256` on macOS),
prefixed `sha256:`. A key's `key_id` in logs and in the audit trail changes with its digest.

### Added

- **A hit's arrays are capped the way its hits are.** One field of a threat-intelligence record
  can hold a few hundred thousand network addresses, megabytes in a single hit, and a search
  returned every element. Each array in a hit now keeps at most `array` elements — the first
  ones, in stored order, at any depth — cut on the shard that holds the document, so the rest
  never cross the network. `"array": N` in the HTTP search body, an inline `array N` in the
  query, and an `array` argument on both MCP search tools; `[search] default_array_limit` (1000)
  applies when a search names none, and a value past `[security.limits] max_array_limit`
  (100000) is refused with `400`, as a `limit` past `max_search_limit` is. A hit that lost
  elements carries `_truncated_arrays`, naming each shortened array by its path with the length
  it had; `array 0` returns the lengths without the elements. `CAMEODB_DEFAULT_ARRAY_LIMIT` sets
  the default from the environment.
- **Ip fields are queried the way addresses are.** A CIDR block is its exact range —
  `src:10.0.0.0/8`, `src:"2001:db8::/32"` — where it was refused as a malformed address. A bare
  address or block, `8.8.8.8`, also searches every ip field, which no bare term reached before. An
  ip field may declare `fast: true` and then sorts by address (`9.9.9.9` before `10.1.2.3`, IPv4
  before IPv6); without it a sort is refused naming the declaration that would allow one. A prefix
  (`src:10.1.*`) is reported with the block it stands for.
- **A schema read is a schema write.** `PUT /api/{index}/_config` takes exactly what
  `GET /api/{index}/_config` returns — `fields` as a list, `type`, `shadow`, and the read-only keys
  ignored — so a saved read restores the schema it came from, and its `thumbprint` proves it. The
  read reports what it lacked for that: each `text` and `string` field's `index_record_option`
  and resolved `tokenizer`, `learned: true` on a field added by a write, and `routing_field_name`
  when it is not `id`. MCP `describe_index` leaves the record option out.

- **A renewed TLS certificate is picked up on SIGHUP.** A node serving HTTPS read its certificate
  and key once, so each renewal — every 60 to 90 days under Let's Encrypt — needed a restart.
  `systemctl reload cameodb`, the signal that already reloads the key ring, now re-reads
  `cert_file` and `key_file` too: the next handshake presents the new certificate and open
  connections finish on the old one. A reload that cannot read the files logs a warning and
  keeps the certificate in use.
- **The packages create the key and log directories.** The DEB and RPM create
  `/etc/cameodb/keys`, `root:cameodb` `0750`, for `key_hash_file` digests the service reads and
  cannot change, and `/var/log/cameodb`, `cameodb:cameodb` `0750`, for `[logging]` and the audit
  file; each only when missing, so an operator's own ownership survives an upgrade. The RPM now
  sets the config `root:cameodb` `0640`, as the DEB does, and a DEB purge removes
  `/var/log/cameodb` too. The MSI creates `C:\ProgramData\CameoDB\keys`, readable by the service
  and writable by Administrators only.

### Changed

- **An API key's digest covers its 43-character body, not the `cameo_v1_` prefix.** The prefix
  is still required and checked before anything is hashed; only what is hashed changed, so the
  digest no longer depends on how the prefix is spelled. Configured digests have to be replaced
  once: see the upgrade note at the top of this section. `scripts/ops/key-digest.sh <key-file>`
  prints the new `sha256:…` without printing the key, and `scripts/ops/key-rehash.sh` replaces
  a directory of digest files in place.
- **Existing callers receive arrays of at most 1000 elements** unless they ask for more, because
  the cap is on by default. A hit that was cut says so in `_truncated_arrays`; set
  `[search] default_array_limit` up to `max_array_limit` to restore longer arrays without
  changing callers.
- **A schema lists its default fields once.** `GET /api/{index}/_config`, `GET /_indexes` and
  the MCP `describe_index` no longer carry `searched_by_default`. It repeated `default_fields`
  whenever one was declared, and each field's `default_search` already said the same thing.
  `default_fields` is the one list: present when declared, exactly as declared, and never
  generated when not. What a bare term searches is each field's `default_search`, and
  `default_fields_truncated` still says when the node's cap cut it. A caller that read
  `searched_by_default` takes the fields whose `default_search` is `true`.
- **An index created before `_seq` was retired gets a new thumbprint, once.** The thumbprint no
  longer hashes the legacy `_seq` entry such a schema still holds. Its version and stored schema
  are unchanged. Nodes of one cluster compare thumbprints, so upgrade them together: a node on
  the earlier build reports these indexes as diverged until it is upgraded too.
- **Linux builds land in `target/<triple>/release/`, natively or in Docker.**
  `scripts/build/build-packages.sh` builds under the `release` profile, not `release-docker`, and
  copies the binary, `.deb` and `.rpm` out of its Docker volume into that directory, where
  `build-musl.sh` already put its binary.

### Fixed

- **A saved schema read could not reproduce the thumbprint of an older index.** A schema created
  before `_seq` was retired keeps that field, which every read leaves out but the thumbprint
  hashed, so a restored read never matched its source. The thumbprint now covers exactly what a
  read reports.

- **`data load --id` kept an index's fields but not its declared default fields.** Loading an
  index by another id rewrites its schema, carrying over each field's type, tokenizer and
  description; the `default_fields` list was dropped, so bare terms went back to searching every
  text field. It is kept now, less a field the new id turns into its shadow.
- **Two range shapes the index cannot run were not reported.** `field:[* TO *]` was dropped by
  the parser without a word: alone it answered zero, beside another clause it widened the query.
  A range or comparison on a json field was accepted and then refused by the shard building it,
  so the search failed with `500 Internal Server Error`. Both are now dropped clauses like any
  other: named in `_discarded_clauses` — the first as the presence test it reads as, the second
  with the value form that works — and a query left with nothing else is refused with `400`.
- **A query whose every clause was dropped could answer every document.** When the parser dropped
  each clause of a conjunction — `nosuch:x AND title:*` — it read the empty remainder as a query
  of exclusions only and added match-all to make it runnable: the dropped clauses were reported,
  and the search ran as `*`. Such a query is now emptied, matches nothing and is refused with
  `400`, and the parser's "Invalid query: Only excluding terms given" is no longer reported
  beside the clauses that caused it. A query of exclusions alone, `-tag:archived`, runs as before.
- **A clause on a path inside a json field matched nothing, unreported.** A json field is indexed
  as the words of its value, so `cells.unit:kn` never matched; it is now a dropped clause naming
  the form that works, `cells:value`. `validate_query` no longer lists such a path as an unknown
  field with a "did you mean".
- **An open-ended IPv4 range on an ip field reached IPv6 addresses.** Every address is held as
  IPv6, IPv4 in `::ffff:0:0/96`, so `src:>10.1.2.3` matched every IPv6 address above that block and
  `src:<10.0.0.0` every one below it, `::1` included. An IPv4 bound now keeps such a range among
  IPv4 addresses.
- **A value an ip field could not hold was refused without saying which.** `expected Ip, got Text`
  named neither the value nor the list element; the refusal now quotes it, and says why for a CIDR
  block, an address with a port, and one with whitespace around it.
- **`data load --id` read a field's record option from its tokenizer.** It now takes the one the
  node reports, so a `raw` text field with positions keeps them; against a node that reports
  none, `raw` still reads as `Basic`, the postings the loader gives its category columns.
- **The DEB installed as a package named `server`, and failed without a `cameodb` user.** The
  package is `cameodb` now, and its `preinst` creates the `cameodb` system user and group the
  unit runs as. The config is installed `root:cameodb` 640; an upgrade keeps the service enabled
  and restarts it only if it was running; `apt purge` also removes the user and `/etc/cameodb`.
- **Tab in a shell `return` clause did not list the next field.** After `return` with no space
  it offered nothing, after `title,` it offered `title` again, and after `title,a` nothing. The
  keyword now completes first, then each Tab offers the fields not yet in the clause, whether the
  list is written with commas alone or with spaces.
- **`keygen --hash-out` printed a stanza wider than the key it minted.** The `key_hash_file`
  form named only the file and the role, leaving out `label` and `allowed_indexes`, so pasting
  it as printed configured a key scoped to some indexes as one that reaches every index. Every
  form `keygen` prints now carries both, and quotes labels and paths as TOML strings.
- **`check-config` called a loopback bind network-reachable.** Under `profile = "internal"` the
  `tls` rule warned that API keys travel in the clear even when the node listened on
  `127.0.0.1`, behind a reverse proxy on the same host terminating TLS, and the `bind` rule on
  the line above passed it as loopback only. Plaintext on a loopback bind now passes, as it
  already did for `auth` and `admin_api`; `external` still requires TLS whatever the bind.
- **The RPM installed as a package named `server`.** The build scripts passed
  `--set-metadata 'package.name="cameodb"'`, which `cargo generate-rpm` ignores without a word:
  the key in its table is `name`. The name is now set in the package metadata, so every way of
  building gets `cameodb`. Its scriptlets also called `systemctl` unconditionally and failed
  where there is no systemd, a container or a chroot; they are guarded now, as the DEB's are.
- **A digest written by `keygen --hash-out` was unreadable to the service.** It was created
  `0600` by whoever ran `keygen`, root in practice, so every key needed a `chgrp` and `chmod`
  by hand; one that missed it made `check-config` refuse the config and the node refuse to
  start. The digest is now `0640` in the group of its directory, which in the packages'
  `/etc/cameodb/keys` is the service's, and the mode is set regardless of the umask. The key
  file stays `0600`. A digest the node cannot read is reported with the command that fixes it.
- **A service that would not start failed the package install.** The DEB's `postinst` started
  or restarted the service under `set -e`, so a config the unit's `check-config` refused left
  dpkg half-configured until `dpkg --configure -a`. The install now completes and says the
  service did not start, with the commands that show why and start it again; an RPM upgrade
  whose restart fails says the same.

### Security

- **rustls-webpki 0.103.15 → 0.103.16 and webpki-root-certs 1.0.9 → 1.0.11**, for
  RUSTSEC-2026-0382 (certificate verification accepting distrusted intermediates) and
  RUSTSEC-2026-0383 (the bundled roots trusting distrusted emSign intermediates). Both are in the
  path of every outbound HTTPS connection and of the libp2p QUIC handshake. `ctutils` 0.4.3 →
  0.4.5 for RUSTSEC-2026-0385, and the yanked `clipboard-win` and `inout` replaced.

## [0.3.7] - 2026-10-18

### Added

- **Windows installer: `cameodb-<version>-x64.msi` installs CameoDB as a Windows service,** as
  the `.deb` and `.rpm` install it under systemd. The program goes to `C:\Program Files\CameoDB`
  and onto the system `PATH`; config, data and logs to `C:\ProgramData\CameoDB`, kept across
  upgrades and uninstalls, the config never overwritten. The service runs as the virtual account
  `NT SERVICE\CameoDB`, the only one besides SYSTEM and Administrators that can read the data,
  starts with Windows, and restarts 10 s after a failure. The installed config is the Linux
  packages' own with Windows paths: `0.0.0.0`, profile `internal`, authentication off until
  `[security]` is enabled, and Windows Firewall closed to the port until a rule opens it. Built on Windows by `scripts/build/build-msi.ps1` with WiX Toolset v7,
  optionally Authenticode-signed; `scripts/release/build.sh` checks a staged `.msi` is this
  release's and packages the `.exe` published beside it.
- **`cameodb service run`, the node as a Windows service.** A console program registered as a
  service is killed by Windows after 30 s (error 1053), and a service never receives the Ctrl+C
  and console-close events the node shut down on. The entry point answers the service manager:
  start pending, with progress, until the port is bound; a stop runs the same graceful shutdown
  as Ctrl+C, with progress; a failure is logged and reported as a service-specific exit code.
- **`[logging]`: a daily log file, and a log level from the config.** `directory` writes
  `cameodb.YYYY-MM-DD.log` beside standard output, keeping `max_files` days (14); `level` takes
  a `RUST_LOG` filter, which `RUST_LOG` itself still overrides. Also `--log-dir`/`--log-level`
  and `CAMEODB_LOG_DIR`/`CAMEODB_LOG_LEVEL`. A Windows service has no standard output, so there
  this is the only log; anywhere else it is optional. The config is now read before it is
  validated, so that a config the node refuses is refused into the log file too.
- **`cameodb compact --rewrite` copies each redb file into a new one and switches to it.**
  In-place compaction ends at the first page it finds no room below for; a rewrite does not
  depend on how the old file's free space is laid out. Every table is copied beside the file,
  row counts checked, the copy compacted and renamed over the original, which is only read
  until then. The original is deleted, or with `--keep` stays as `store.redb.old`. Each copy
  needs free disk about the size `--dry-run` reports, checked before it starts: a file without
  room is left alone and counted in the summary. One file at a time by default; Ctrl+C
  abandons copies in progress and deletes them. It ends where in-place compaction can, no
  smaller: it is for a file compaction leaves well above its `--dry-run` size.
- **`cameodb compact` returns the disk a delete frees.** A delete freed space inside a shard's
  redb file but never gave it back: the files stayed at their largest size, however much was
  deleted. With the node stopped, `cameodb compact -c <config>` shrinks every shard's
  `store.redb`, and the node's `metadata.redb`, to the data they hold; `--dry-run` reports what
  each would give back and changes nothing. It refuses to run while the node holds the files,
  works on every file at once with a 256 MB cache each (`--jobs N` to limit it), and stops
  cleanly on Ctrl+C: files in progress finish, the rest are listed, and running it again
  continues. Four 1.4 GB shards with half their documents deleted took 18 s, at 1.5 GB of
  memory, where one at a time took 29 s.
  `retention-prune.sh` says so when a delete finishes.
- **`POST /_admin/index/{index}/merge` returns the disk the search index holds for deleted
  documents.** A delete only marks a document dead in its Tantivy segment, and the default merge
  policy may never rewrite a large segment, so after a big delete the index kept its size or
  grew. The endpoint commits the index and merges each shard's segments into one, on Tantivy's
  merge threads: it returns at once with what it started, writes and searches carry on, and
  each shard logs `Merge complete` with its size before and after. Also
  `cameodb client admin index <name> merge`. 150 MB per shard with 40% deleted went to 95 MB in
  about 2.4 s, inserts unaffected meanwhile.
- **A restart after a crash opens each shard in milliseconds: `[storage] quick_repair`,
  default on.** A node killed rather than shut down — a crash, an OOM kill, a `SIGKILL` — left
  every shard's redb file to be repaired before the shard could open: up to three passes over
  the whole file, so the restart cost time in proportion to the data held, not to the writes in
  flight (0.4–0.7 s per gigabyte with the file in the page cache, minutes per shard read from
  disk). Every commit now records redb's allocator state, and the reopen loads it. The cost is a
  second flush per durable commit: on a flush-bound disk about 30% fewer durable writes, bulk
  and single alike (measured on macOS, and in a three-node Docker cluster on the same machine);
  `quick_repair = false` (or `--storage-quick-repair=false`) restores the old trade.
- **A redb repair is reported.** A shard whose file needs one prints `Repairing <file>` on the
  console as it starts and `Repaired <file> in <time>` as it ends, whatever the log level — a
  node logs at `ERROR` unless `RUST_LOG` says otherwise, so a repair holding a shard for minutes
  used to show nothing until the startup banner. The log has the same at `warn`, with progress
  at `info`.
- **A search says where its time went.** `stats.timings_ms` reports the stages — `parse`, `walk`
  (the segment walk), `resolve`, `fetch`, `build` — each the slowest shard's, since shards run in
  parallel, plus the node's own `merge`; `stats.fetched_docs` counts the documents the shards
  read to build the page.
- **`scripts/ops/retention-prune.sh`: delete what is older than a cutoff, in reviewed steps.**
  CameoDB has no delete-by-query, so the script selects the ids of documents whose date field
  is older than a cutoff (`--months N` or `--older-than DATE`) into a file, lets you review it,
  and bulk-deletes it — a dry run unless `--execute`. `check` verifies the connection, key,
  index, field and disk first; `fields` lists the date fields that can serve as the cutoff;
  `count` shows how many documents match before and after. The selection walks the time range
  in parallel windows under the 10,000-hit search cap and resumes where it stopped.

### Changed

- **No `unsafe` left outside `admin/memory.rs`.** The cluster key is wiped on drop with
  `zeroize`, as API keys already were, and the tests' port lock uses the standard library's
  file lock. Config tests pass their environment to the loader instead of setting it on the
  process, which raced every test reading it in parallel. `unsafe_code` is now denied across
  the workspace, `admin/memory.rs` (macOS process memory, jemalloc stats and purge) excepted.
- **A node starts up to twice as many shards at once: `max(2, cores / 2)`, from `cores / 4`.**
  Opening a shard is bound by the disk — redb's open, a whole-file repair after a crash without
  `quick_repair` — and each shard's cache is its share of the memory limit, so more at once costs
  no extra memory. A crash restart of four 1.4 GB shards without `quick_repair` went from
  11.3–12.0 s to 7.3 s on a 15-core machine.
- **redb 4.3.0 → 4.4.0**, for its fix to page-cache memory growing without bound under write
  workloads, and to `Durability::None` commits lost on a clean close after a panic caught inside
  an earlier write transaction (`wal_sync = false` with a recovered writer panic).
- **A search fetches only the page it returns.** Each shard used to read its own best `limit`
  documents in full, and the gather discarded all but `limit` of them. Shards now answer with
  keys first — score, id, sort key — the gather orders and windows them, and only the documents
  that made the page are fetched, from the shards that hold them. On 4 shards at `limit` 10,000
  the documents read fall from 40,000 to 10,000, and warm latency is 2.5–7× lower. A projection
  (`fields`) is applied on the shard, so only the fields asked for — and those the merge needs
  to order hits — travel back.
- **A running search answers to the request's budget.** The request timeout used to refuse a
  search only while it waited in the queue; once it held a read thread, it ran to the end
  however long that took. The deadline is now checked inside the segment walk, and a search
  that passes it is answered `408` — refused whole, since a page from a search that did not
  finish is not an answer.
- **MCP `validate_query` no longer echoes the index's schema.** On a wide index every call
  returned every field with its query hint, plus the syntax reference — most of it what
  `describe_index` already gives, and costly in an agent's context. It now returns hints only
  for the fields the query names, the syntax reference only when called without arguments, and
  a pointer to `describe_index` for an index named without a query. An unknown field is
  answered with up to ten close matches, scored by word overlap and character similarity,
  instead of every name containing a substring of it.
- **Every conversation with a peer runs under a deadline.** The shard-map exchanges — when a
  peer is discovered, when the cluster becomes stable, and the push that falls back from a failed
  exchange — looked the peer up and asked it with no deadline, so a wedged peer held the task
  that asked until shutdown. Each is now one conversation of at most 5 s, and a peer already
  known to be lost is not asked. Deleting an index across the cluster runs each peer's part under
  the remote timeout, and answers a lost peer at once instead of dialling it.
- **Direct dependencies on their authors' current major versions:** `sha2` 0.11, `getrandom`
  0.4 and `base64` 0.23 for API keys, `dirs` 7, `zip` 9 for `.zip` sources, and `serde-saphyr`
  2 for YAML configuration. A key's hash is unchanged, so configured keys keep working. A `.zip`
  source whose first file's name cannot be decoded is refused with an error naming the entry.
- **Built with Rust 1.99.0, pinned in `rust-toolchain.toml`.** The file is the one place the
  compiler is named: rustup uses it on every build machine, and the Docker builds take their
  `RUST_VERSION` from it. Three atomic read-modify-writes moved from the deprecated
  `fetch_update` to `update`.

### Fixed

- **`--data-paths` and `CAMEODB_DATA_PATHS` split as `PATH` is: on `;` on Windows.** They split
  on `:`, which on Windows is part of every drive letter, so `C:\data` became `C` and `\data`.
  Unchanged on Linux and macOS.
- **`--help` on `compact`, `check-config` and `generate-config` describes the command.**
  `compact --help` and `check-config --help` failed with "Unknown option", and
  `generate-config --help` printed a sample config. `cameodb --help` points to them, and its
  client example `cameodb client index list`, a command that never existed, is now
  `cameodb client list indexes`.
- **`cameodb admin …` runs the client's admin commands, as its own help says.** The
  shortcut without `client` worked for every client command but `admin`, and was offered for
  `index`, which the client does not have.
- **0.3.6's Linux binary was built by Rust 1.95.0, not the 1.98.1 the repo pinned.** The musl
  builder image was cached under `:latest` and never rebuilt when the pin moved; the macOS and
  Windows binaries were 1.98.1. Builder images are now tagged with the compiler they carry, and
  the release build refuses any binary — macOS, Linux or Windows — whose recorded compiler is not
  the pinned one. The 0.3.6 binaries behave as tested; this records how they were built.
- **A search right after a restart answered without the writes replayed from the WAL.** A shard
  was opened for searches when its store opened, and the commit that makes a replayed tail
  searchable landed a moment later — so a search in between answered without writes that were
  acknowledged before the crash, with nothing in the answer to say so. A shard is now served
  once that commit has landed; the tail is one commit interval of writes, so the wait is
  milliseconds.
- **A search on a node rejoining a cluster answered from part of the cluster as if it were
  all.** A restarted node knows its peers from its saved cluster state before it has met them
  again, and a search in that moment skipped the ones it had not met: measured, 5 of 9 shards
  answered as `failed: 0`. A peer the node expects and has not reached is now counted as a node
  that did not answer — in `stats.shards.failed`, with an error naming it — as a lost peer
  already was.
- **With `wal_sync = false`, a crash could leave the search index ahead of the document
  store.** The index committed without a durable store commit ahead of it, so a kill could keep
  documents searchable whose rows the store had lost — hits `GET` reported as missing, which
  recovery could not repair. Every index commit is now preceded by a durable store commit,
  which costs one flush per index commit, not one per write; a crash still loses the writes
  since the last index commit, from both alike.
- **MCP `search_index` errors for a missing field now suggest the fields meant.** They were
  meant to list the index's fields and never did — the code read the schema's field list as an
  object, and it arrives as an array. They now carry the same suggestions as `validate_query`.
- **MCP: the refusal for a dropped query clause points to `describe_index`,** the tool that
  lists fields and their operators, rather than to `validate_query`, which no longer returns
  them.

### Security

- **rustls 0.23.45 → 0.23.46**, the TLS stack for HTTPS and outbound connections, for
  RUSTSEC-2026-0346 to 0349: client session `Debug` output exposing TLS secrets, a downgrade to
  classical key exchange through an unauthenticated ServerHello, Brotli certificate
  decompression allocating up to 1 GiB before authentication, and buffered data sent to the outer
  server after an ECH rejection. Taken with the rest of the in-range dependency updates (tokio
  1.53.3, hyper 1.12, h2, serde_json, uuid 1.28 among them) and a yanked `yoke-derive` replaced.
- **The three libp2p advisory exceptions are renewed to 2026-12-31.** The fix needs libp2p 0.57,
  and kameo, which carries the cluster transport, still pins 0.56. RUSTSEC-2026-0118 is in DNSSEC
  validation, which this build does not compile in; RUSTSEC-2026-0119 is reachable only through
  resolving a `/dns` peer address.

## [0.3.6] - 2026-10-07

### Added

- **A search says which schema it ran under, and whether its nodes agreed.** Each answer carries
  `stats.schema` (`version`, `thumbprint`). An answer merged from nodes holding different schemas
  for the index — for a moment after a change, while it reaches each node — carries
  `schema_divergence` listing them instead of answering as if the result were whole, and the
  merging node asks the cluster to agree, so a divergence a search meets is repaired by it.
- **`data load --parallel N`: up to N batches in flight.** A load read and converted a batch,
  sent it, and waited for the answer before reading on, so the client and the nodes took turns
  idling. `--parallel` (default 1, at most 16 — half of a node's 32 concurrent requests in the
  shipped configuration) keeps N batches in flight, each converted in its own task. On a 3-node
  cluster the 5.17-million-row telecom KPI file loaded in 185 s at `--parallel 4` against 357 s
  at 1; the batch size alone, 4,000 to 25,000, had gained 5%. A batch repeating an id sent
  before waits for the batches ahead of it, so the later row still replaces the earlier one.

- **`schema detect --report`: what a source holds, and why each column became its field.**
  Prints how the source was scanned, its row count (counted, or estimated from bytes per row),
  which column identifies a row — or which ones repeat, where, and which pairs are unique together
  — and for every column the kinds of value seen, with the line each kind first appears on.
- **`--id COLUMN[,COLUMN...]` on `schema detect`, `schema load` and `data load`.** One column names
  the id; several make it from their values joined with `|` in the order given
  (`--id Hr,cmMacAddress` → `2026-10-05 06:00:00|00:7A:A4:E5:90:28`). A composite id's columns stay
  ordinary fields, returned apart; only a single column not named `id` becomes a shadow field.
- **An index records how its ids are made, and every load keys documents the same way.** The
  schema gains `id_fields` — `["Hr", "cmMacAddress"]` — written by `schema detect` and the first
  load, and reported by `GET /_config`. A load without `--id` uses it: one that forgot the first
  load's `--id` fell back to another column and overwrote every row sharing that column's value,
  56% of a 300,000-row test file. A load naming another id than the index records updates the
  schema when the index is empty, and is refused before a row is sent when it is not.
- **`data load --recreate`** deletes the index's documents, keeps its schema, and loads again —
  the way to change the id on an index that holds documents.
- **A load reports the ids it could not keep.** Rows repeating an id already sent each replace the
  document before it; a load now counts them and names the first, and counts the rows skipped for
  having no id, instead of finishing with fewer documents and nothing said.
- **A load and `schema detect --report` say which dates a date field cannot place.** A date field
  holds 1677-09-21 to 2262-04-11, and an earlier or later date is indexed at the nearer end —
  stored as written, but searched and sorted as that end. The book summaries example dates 48
  books earlier, back to the year 398; they sorted together, and no range below 1677 found them,
  with nothing said. `data load` now counts such values per field and names the first, and the
  report counts them beside the column's type. The range is in the API reference.
- **Language analyzers for text fields: `hr_stem`, `hr_stem_fold`, `it_stem`, `it_stem_fold`,
  `de_stem`, `fr_stem` and `es_stem`.** A text field names one as its `tokenizer`, and index-time and
  query-time analysis both use it, so a query for one form of a word finds the others. Italian,
  German, French and Spanish use tantivy's Snowball stemmers. `it_stem_fold` removes accents
  before stemming, so a query typed `attivita` finds `attività`; stemming first and folding
  after missed 10% of the accented words in the Italian gazette (`-ità` nouns, `-erà` futures).
- **Croatian analysis of our own.** No Croatian stemmer exists in tantivy or Snowball, so
  `hr_stem` maps each word to its dictionary form (`člancima` → `članak`, `Umagu` → `umag`) from
  data built in `tools/hr-lexicon`: 1.7 million word forms learned from CLASSLA-web.hr, a CC0
  corpus of 3 billion words annotated with lemmas, suffix rules for the words it lacks, and
  corrections for Istrian place names. `hr_stem_fold` does the same with diacritics removed
  first, so `fazana` finds `Fažana`. Against hand-checked Croatian (hr500k), a base-form query
  scores 97.1% F1 under `hr_stem`, and one typed without diacritics reaches 97.6% of the accented
  occurrences under `hr_stem_fold`. The data adds 5.5 MB to the binary, maps straight from it,
  and costs about 40 ns per token for common words.

### Fixed

- **A storage error answers with its own status.** Several paths turned a storage error into a
  generic one: reading or storing a schema, applying a schema change, and every write that the
  writer merged with others. So an index that did not exist, a writer closed under a write, and a
  value the field refuses all answered 500. They answer 404, 503 and 400 again.
- **A streamed search through a clustered node merges every node's hits.** With
  `enable_streaming_search` off, a streamed search broadcast answered with the hits of one node
  — on two nodes holding 94 and 106 documents, 94 — because only a plain search was merged. A
  stream is now read as the search it names wherever an op enters a node.
- **Two nodes on one host form a cluster.** The check that keeps a node from dialing itself
  compared only the IP of each seed address, so on one host — where every node shares the IP —
  each node skipped the other as its own and neither dialed. A seed is now this node only at its
  own port, whether written as an IP or a name. In containers, where each node has an IP of its
  own, it never showed.
- **A new node shares its memory evenly between its shards from the first boot.** Each shard's
  share of the node's cache and of its open-index cap is fixed when the shard opens, and a first
  boot gave each shard the share of one among the shards created so far: the first took the
  whole cache and could hold the node's whole open-index cap, the second half of each. A
  restart corrected it. A node that finds more shards on disk than `max_shards_per_node` now
  leaves the rest unopened, instead of opening them and dropping them without a shutdown.
- **CSV header type hints: dotted column names are kept, and hints mean what a schema means.**
  The hint was read at the first dot, so `geo.lat` and `geo.lon` both became a column `geo`, one
  value overwriting the other. It is now what follows the last dot, and only when it names a type.
  A hint is read by the schema's own type names, where `u64` had meant a signed integer and
  `string` tokenized text; `unsigned`, `datetime`, `bytes` and the other schema aliases now work
  too.
- **`data load` names `--recreate` when a new id is refused for the documents in the way.** The
  advice depended on the refusal's status, which only three SDK calls kept; every call now
  reports a refusal with its status.
- **A query rewrite touches only the clauses of the field it is for.** Date, facet and prefix
  clauses were found by searching the query for `field:`, so beside a date field named `date`
  the clause `update:2024` was rewritten into a date and matched nothing, and a field name
  inside a quoted phrase was rewritten as if it were a clause. A date in a group,
  `(date:2024-06-15)`, is now rewritten as well.
- **A node whose identity file is damaged refuses to start, instead of becoming another node.**
  `node_identity.json` holds the node's private key, and its id is derived from that key. A file
  that could not be read, or a key that did not decode, was replaced by a new key with a warning,
  so the node came up under a new id over the same data, which the ring and the persisted shard
  assignments no longer named. It now stops with the file named and left as it was; remove the
  file to start the node as a new one. A failed save of a new identity stops the start too.
- **A schema change a peer refuses answers 400, with the peer's reason.** A peer's error
  reaches the coordinating node in a form that keeps only its verdict, and the refusal check
  matched the variant — so a tokenizer an older node cannot build came back as 503, "retry once
  the cluster is whole", a retry that could never succeed.
- **A batch of writes learns the fields its documents bring, as a single write does.** The
  server learns them before a write reaches storage, so this mattered only for a write reaching
  the store another way — a recreation racing a drop — where only a lone write named its new
  fields. A single write is now a batch of one, and the WAL replay builds documents with the
  same code as the write.
- **A `HEAD` request is authorized as the `GET` it runs.** The route table had no `HEAD` rows,
  so any valid key passed the gate, and axum answered with the route's `GET` handler: a reader
  could run `/_admin/*` handlers and tell from the status whether an index outside its scope
  existed. A `HEAD` now needs what its `GET` needs.
- **Range queries on text and string fields, and on the id, answer what they say.** The query
  grammar reads a range bound as a bare word, so on a field kept whole a quoted bound compared
  against its quote characters: `label:>"S"` matched every document and `label:["A" TO "M"]` none,
  and a bound with a space could not be written at all. A range clause with a quoted bound is now
  held aside while the query is parsed and put back as the range it names, so
  `category:["Film & Animation" TO Music]` works in every range and comparison form. And a whole
  query `id:>9000` was answered as a lookup of the key `>9000`, finding nothing, while
  `id:{9000 TO *}` found 691; a range on the id is now always the parser's.
- **The batch that creates an index types each field by all its values.** An index created by
  a write was typed from its first 200 documents by a rule that could narrow: `"hello"` then `5`
  made an indexed `i64`, and the first document was refused — which one depended on the order.
  The minting batch is now typed whole, each field by the join of every value's type, so no
  document in it is refused for one before it; the minted schema lists `id` as a declared one
  does. A shard's own evolution follows the same rules — a field it adds is learned, a declared
  field keeps its type, the version is left to the cluster — and the narrowing rule is gone.
- **An index created again after it was dropped no longer looks dropped on some nodes.** A node
  still holding the dropped index's record answered a peer's canvass with nothing, so the peer
  minted below the record; the node adopting the new schema moved its version backwards and
  kept reporting the index as dropped until restarted. Peers now report the record's version and
  the mint goes above it. Creating an index's tantivy files also adds `id` to the schema as it
  stands under the schema lock, instead of writing back a snapshot taken before.
- **An index dropped while a node was down stays dropped when that node returns.** The node
  came back holding the old schema and documents, and the first lookup through any other node
  adopted that schema over the record of the drop, bringing the index back everywhere with only
  the late node's documents. A drop's record now overtakes any schema at or below its version:
  lookups, schema changes and the fields-learned reconcile ignore such a schema and tell its
  node to finish the drop, and every node compares its schema records with a peer's when the
  peer connects (and every 30 s), dropping what it missed — so the late node drops it within
  seconds of rejoining, and the retried `DELETE` the `503` asked for answers `404`. A write
  creating the index again goes above the drop, as before.
- **A remote source is read once per load, and an error page is not read as data.** A load into
  an index with a schema that had to look past its first batch downloaded the source again, and
  asked for its first bytes three times; it now scans the bytes it already has. Fetching a remote
  source for `schema detect` or a compressed load accepted any answer, so a `404` page was parsed
  as the source; every remote fetch now refuses a status that is not a success, naming it.
- **`schema detect --report` explains the schema it goes with.** A column typed by a header hint
  (`price.f64`) was reported with the type its values suggested; the report now shows the type
  the schema takes, noted as declared in the header.
- **A load that fails says how far it got.** A failing batch let the batches in flight finish and
  counted them, and the error names the rows loaded and refused; a JSON load reports the send
  that failed rather than the reader stopping behind it; the shell prints an error's cause.
- **A field added by writes is typed the same on every node, and no longer refuses documents.**
  A field first arriving after an index existed was typed by the first value each node saw and
  never reconciled: one field written through three nodes became `i64`, `f64` and `text` at the
  same version, and documents whose value did not fit a node's guess were refused — 18 of one
  30-document batch in the reproduction, and on a single node any later value of another type.
  Such a field is now marked learned and widens to hold each value (`i64`/`f64` to `f64`, mixed
  with text to `text`) instead of refusing it; a declared field stays strict, an indexed one
  pinned to its column. A node that learns or widens a field asks the cluster to agree in the
  background — the same two-step change as `PUT /_config`, coalesced per index, retried until
  every node is connected — so every node settles on the joined type at one version. A schema
  applied over a node keeps the learned fields it does not list.
- **`PATCH /api/{index}/_schema` changes the schema on every node of a cluster.** It set the
  `indexed` flags and default fields on the node that received it alone, so its peers kept the
  old flags and an unqualified term searched different fields depending on the node asked. The
  edit is now made to the schema the cluster holds and applied through the same two steps as
  `PUT /_config`: one version for the whole request (it advanced once per field), `503` with
  nothing changed while a node is missing, and a change landing in between is built on rather
  than overwritten. A field marked indexed on an index with no documents is searchable at once,
  and an edit that changes nothing writes nothing. Fields only some nodes learned from writes are
  kept on every node. The response adds `version` and `nodes`.
- **`PUT /api/{index}/_config` changes the schema on every node of a cluster.** It applied on the
  node that received it alone: peers kept their schema and built columns, nothing reconciled them
  later, and each node judged a retype by its own documents — a node holding none of the index
  accepted a change that the node holding the data refused, leaving one field typed two ways. The
  receiving node now asks every node first (`PrepareSchema`) and decides once: one version past
  the highest held, the owner already recorded, and a `409` for a change the built index would act
  against while the cluster holds any of its documents. Every node then stores that schema
  (`ApplySchema`), rebuilding where needed. A missing node refuses the change with `503`. Two
  changes at once are applied one after the other: each holds the index on every node between
  its two steps, and one finding it held waits and asks again, so neither caller is told a change
  was applied that another then overwrote.

- **A schema change no longer drops documents written while it rebuilds an empty index.** The
  rebuild deleted each shard's data from a blocking task beside the shard's writer, so a write
  acknowledged between the document count and the delete went with the data, and the delete could
  tear down a writer in use. Each shard now counts and rebuilds in one step on its writer thread,
  after any write already queued; documents found there stop the rebuild, and a conflicting change
  is undone on the shards it reached and refused with `409`.
- **`GET /api/{index}/_config` answers for an index its peers hold.** A node holds a schema only
  once a document reaches it, and answered `404` before then. The loader read that — and any other
  failure — as "no schema", declared one of its own at version 1 beside the cluster's, skipped
  `--recreate`, and keyed ids without the recorded `id_fields`. A node holding none now asks its
  peers and answers with theirs, marked `held_here: false`; the loader takes only a `404` as no
  schema and stops on any other failure.
- **A forwarded share refused for a disputed shard names the document's position.** It named the
  document's id, which the node returning the reasons to the caller read as a position when the id
  was a number, blaming another row.

- **A schema change now reaches the built index, or is refused.** `PUT /_config` stored the new
  schema and left the Tantivy index as first built, empty or not: a field retyped `i64` to `f64`
  refused range queries with decimals and silently skipped every decimal written, and a changed
  tokenizer was ignored. A change to a built column, or to `id_fields`, now rebuilds an index
  that holds no documents; on one that does, a change the index would act against — a retype, a
  tokenizer, an index record option, another id — is refused with `409`, naming each change and
  the document count. A column declared ahead of the index is still accepted, and reported not
  searchable or sortable until a rebuild. Columns are compared as they build, not as they are
  named: `string` and a `text` field with the raw tokenizer and `Basic` postings are one Tantivy
  column, so retyping one to the other is accepted on a populated index.
- **`schema detect data.csv > schema.json` saves valid JSON.** The progress spinner wrote its
  frames to stdout ahead of the schema; it now writes to stderr, and only to a terminal.
- **Detecting a CSV delimiter no longer reads the whole file into memory.** `schema detect` and
  `data load` held all 5.2 GB of a 5.2 GB file to look at its first line. The delimiter is read
  from the first 64 KB, and the file is streamed.
- **A `string` field takes every string.** The write path asked what type a string's spelling
  inferred, so a version `284.08.25` or a code `10.0.0.1` — a date and an address to the
  inference — was refused from a `string` field the writer stores any string in.
- **`NOT` beside `AND`/`OR` or at the head of a query now answers the boolean it reads as.** The
  parser accepted every one of these forms, and evaluated none of them: `a AND NOT b` matched
  nothing, `a OR NOT b` silently dropped the `NOT` arm, and a bare `NOT b` matched correctly while
  reporting a discarded clause. The query is rewritten before it reaches the parser — `a AND NOT b`
  to `a AND -b`, `a OR NOT b` and a leading or grouped `NOT` to `(* -b)` — and `validate_query`
  shows the rewritten form. `a NOT b` keeps its exclusion meaning. The one form left alone is a
  `NOT` needing the `(* -x)` shape inside `field:( ... )`, where the `*` would take the field's
  scope and `field:*` is refused.
- **A query nested more than 64 levels deep is refused with `400`, not run.** Tantivy's
  parser recurses once per level, and on a read thread's 2 MiB stack a few hundred levels — a
  query under 2 KB — ran it out, which aborts the node. Each parenthesised group and each `NOT`
  is a level, so `NOT (NOT (a))` is four deep and `a AND NOT b AND NOT c` one. `validate_query`
  reports such a query as invalid and names the limit.
- **A schema naming a tokenizer the node does not have is refused.** It used to be stored, and
  its writes were accepted into the WAL, and then every commit of the index failed with "Error
  getting tokenizer for field" while searches found nothing. `PUT /api/{index}/_config` now
  answers `400` naming the field and listing the tokenizers available, and the store refuses
  such a schema by any other route, including one adopted from a peer.

### Changed

- **Searching an index that does not exist is a `404`.** `POST /api/{index}/search` and its
  streamed form answered a name no node held — never created, or deleted with its schema — with
  `200` and no hits, and stats saying every shard had answered, so a misspelled index read as a
  query that matched nothing. Both now answer `404` with `"code": "index_not_found"`, as `GET
  /_config` and `DELETE` already did. On a cluster the answer is a `404` only when every node
  answered and none holds the index; a node that has not yet heard of a new one is not counted as
  a failure. Writes still create an index, and an index emptied with its schema kept still exists.
- **The MCP search tools no longer look an index up after an empty result.** They asked the
  catalogue whether the index existed whenever a search matched nothing, to tell "no such index"
  from "no hits". The search says so itself now, so an empty result costs no second lookup.
- **A refused streamed search answers with its status.** The search ran after the response had
  started, so every refusal — a missing index, an unsortable field, a busy node — was a `200`
  whose body was one `_error` line. It runs first now, and a refusal is the same status and body
  as on `POST /api/{index}/search`.
- **Declaring the schema an index already has keeps its version.** A `PUT /_config` repeating the
  schema every node holds took the next version anyway, so a loader declaring its schema on every
  run moved the index's version each time with nothing changed. It now writes nothing and answers
  `"unchanged": true` at the version it has, as a `PATCH /_schema` that changes nothing does.
- **The load summary counts `repeated_ids`, not `replaced`.** The count was of rows whose id an
  earlier row of the same load had; a reload that replaced every document reported
  `replaced=0`. The report also says when a text column's missing markers (`NA`, `None`) are kept
  as text, as the load keeps them.
- **The Python examples declare their schema and share one loader.** `ingest_books.py` and
  `ingest_ted.py` are worked examples of loading with hand-written transformations — genres and
  tags as lists, a timestamp made of two columns, a duration in seconds — beside `data load`,
  which the examples README now leads with. Both declare their schema with the id as a shadow
  field recorded in `id_fields`; the books script had left its declaration commented out, so its
  id was an ordinary indexed field. A count the source writes as `NA` is left out rather than
  sent as 0, and the cluster's shard count is reported rather than one node's.
- **A load into an index that has a schema reads only its first batch ahead, not the file.** The
  scan typed columns the schema had already typed: a file up to 1 GB was read whole before its
  first row was sent, about 10 s of a 600,000-row, 600 MB load. The schema types the fields and
  the index records the id, so the loader now reads one batch of rows ahead, for the date order
  and lists a schema does not hold, and the same load finishes about 23% sooner. An index
  recording no id, loaded from a source without an `id` column, is sampled instead, since its id
  is chosen by its values; a new index, or `--id` naming another id, is scanned as before. When
  that batch leaves a guess — numeric dates that read either way round, a column with no value yet,
  a declared JSON field it never showed — the source is sampled instead, and a JSON field the
  schema declares is fitted to its type even where no scan met it. `--recreate` deletes the
  documents only once the source is read and its id settled.
- **Schema detection reads a source across its length, and types a column by every value it
  saw.** It used to type each column from the first 200 rows, one value at a time: a file sorted
  by hour showed one hour, and `no data` then `true` made a boolean column whose `no data` rows
  were all refused. A local file up to 1 GB is now read whole; a larger one from the head until
  two batches teach nothing new about any column (at least 50,000 rows), then in 64 blocks spread
  over the rest, enough rows to show a repeated key; compressed and remote sources from the head
  only. On a 5.2 GB, 5.2-million-row file the scan takes about 3 s and estimates the row count
  within 0.01%. A column takes a type only if every value fits it, else it is text: `abc` beside
  `5` is text whatever order they come in; a leading zero keeps `007` a code; in a column named as
  an identifier, a number too long for a double or written with an exponent stays text.
- **Detected fields are shaped for how they are searched.** A short set of repeated values — a
  status, a vendor — becomes a `string` with a fast column. A column of codes (no spaces, about
  one per row: a MAC address, a serial) is `text` with the `raw` tokenizer, matched whole rather
  than split at its punctuation. A cell holding a list, `['a', 'b']`, is loaded as several values
  of the field.
- **The id is chosen by its values, not only its name.** A column must be filled and distinct in
  every scanned row; among those, names rank a digest (longest first), a hash, a uuid, an `…id`,
  a key, then a sequence or serial number. A load into an index keeps the index's own shadow
  field. With no unique column the best name is used as before, with a warning that suggests the
  pair of columns that is unique.
- **A blank is no value in every field, a boolean one included,** and a JSON source's values are
  fitted to their fields as a CSV's are: `"12"` in a count is 12, `"NA"` or `""` no value, `"TRUE"`
  in a flag `true`.
- **A list in a `text` field is several values, not one.** It was indexed as its JSON spelling,
  so a phrase matched across two elements and, under the `raw` tokenizer, no element matched at
  all. Each element is now a value of its own, as numeric and `string` fields already took them.
  Documents written before keep the old indexing until the index is rebuilt.
- **The search-window bound is spelled once.** The MCP dispatcher and the node's own
  `SearchWindow::checked` enforced `offset + limit ≤ max_search_limit` with two copies of the
  arithmetic whose refusal text had already drifted; both now call
  `cameodb_mcp::checked_search_window`, beside the bounds the tool schemas advertise, so a
  change to the rule cannot land on one surface only. The two MCP refusals now read like the
  HTTP ones.
- **MCP↔storage sort translation happens in one function.** The four written-out matches —
  one of them a storage→MCP→storage round trip that existed only to merge an argument sort
  with an inline one — are a single `to_storage_sort` beside the call sites.

### Documentation

- **`docs/MCP.md` is the operator's entry point to the MCP surface** — what is mounted, the
  `[mcp]` configuration and securing the endpoint, and how to shape an index for agent use:
  descriptions, fields declared up front with `PUT /api/{index}/_config`, and types picked
  for the operators `describe_index` advertises. The stale "Recent Changes" section in
  `crates/mcp/README.md` is removed; this file holds the one history.

## [0.3.5] - 2026-09-28

### Fixed

- **A write no longer loses its freshly opened index to a concurrent close.** The per-index
  init lock was released as soon as the index was opened, so a close — under an eviction storm,
  as many as three — could land between the write getting its writer and locking it, exhaust
  the live-writer retries and fail the write. Write paths now hold the init lock from open
  through the writer lock, and a close that finds an index mid-open reports it busy, the same
  answer as for a busy writer.

- **A recovery thread that panics at startup is counted, and a failed replay is retried once.**
  The startup fan-out discarded each thread's join result, so an index whose recovery panicked
  stayed `Recovering` forever — in neither the recovered nor the failed list, with nothing
  logged. And a recovery that returned an error was marked failed for good: the warning promised
  a retry on first access, but reads never open a writer, so queries served the last committed
  state until something wrote. A panic is now recorded as a failure, and every first-pass failure
  is rerun once after the startup gate drains, so a failure caused by boot pressure is transient;
  one that fails twice stays failed, and the log says what that means for reads.

- **Reopening an index after its writer died is retried, bounded.** The reopen ran once, and its
  likeliest failure is one of our own: another write queued on the dead writer can still hold a
  clone of it, and Tantivy's lockfile stays held until the last one drops — longer than the
  100 ms the open waits, so the write failed although its documents were already durable in
  redb. The reopen now gets three attempts 10 ms apart; each resumes from the last checkpoint,
  and a failure that outlasts them is still reported.

- **Recreating an index after `delete --delete-schema` no longer loses most of what is written
  to it.** The drop leaves a record in place of the schema, so a write already in flight cannot
  reinstall the old one — and that record was treated as a schema. `GET /_config` answered with
  it, so the loader applied none of the types a file declared; and the node never cached the
  schema the next write minted from its documents, because the mint added the fields itself and
  nothing "evolved". Every later batch minted again from its own sample, each overwriting the
  stored types while the Tantivy index kept the first one's, until a value its column could not
  hold killed the writer. Loading `booksummaries.tsv` that way wrote 1,030 of 16,559 documents
  and reported 500 failures. Now a write caches whatever schema it settles on, so an index is
  minted once; a dropped index reads as one that never existed — `404` from `GET /_config`, absent
  from `/_indexes`, "no schema" to a peer's canvass, including from a peer on an older build that
  still sends the record — and the index created over it is versioned above the record. The same
  load now writes all 16,559.

- **A Tantivy writer that dies no longer takes its index down on that shard until restart.** A
  value added under the stored schema's type rather than its column's killed Tantivy's indexing
  thread, and the dead writer stayed cached: every later write to the index answered "An index
  writer was killed", every commit failed, and nothing buffered since the last commit was
  committed. Values are now added by the column the index built, so a schema that disagrees with
  its column — an edit waiting for its rebuild, or a defect — cannot kill the writer, and saving
  one logs a warning naming the fields. A writer that dies anyway, on an I/O error, is retired:
  the next write reopens the index and replays from its last commit everything the dead writer
  held, and a write that met the dead writer is answered as written, because it was durable in
  redb before Tantivy was asked.

- **`data load` counts every failed document and names it by its place in the file.** The node
  lists the first hundred reasons per request and counts the rest in `suppressed_errors`, which
  the loader ignored — so `loaded` plus `failed` fell thousands short of what was sent. And each
  batch is its own request, so a reason's line number restarted at 1 per batch; it is now the
  line of the source file, or the document's number in a JSON source. An index whose schema has
  no fields is treated as having none, so the loader applies the one it detects. And a refusal is
  shown once: the node sends a client error's message as both `error` and `details`, and the CLI
  printed the raw body, so `search … sort publication_date:desc` on an index without a fast date
  column said "cannot sort by 'publication_date' …" twice. The response itself is unchanged.

- **A CSV cell is read by the type of the field it lands in.** The loader typed each cell by its
  look, which went wrong three ways on real exports. `NA` — what R and pandas write for a missing
  value — in a count column was sent as text and refused its row: `youtube_ted_2024.csv` loaded
  4,517 of 4,641 talks. A date cell such as `20240315` or `2024` was sent as a number, which a
  date field reads as seconds since 1970, so the row indexed in 1970. And a text column's `007`
  became the number 7. Now `NA`, `N/A`, `NaN`, `null`, `None`, `-` and the like are no value in a
  numeric, date, boolean or ip field (and stay text in a text field), a date goes as the text it
  is, a text cell as written, and a boolean takes `yes`/`no` and `1`/`0`. Schema detection reads
  missing markers the same way. The ted example loads all 4,641.

- **A refused row is named by the file line it starts on, in a CRLF file too.** The CSV reader
  positions a record before consuming the `\n` of the previous record's `\r\n`, and before any
  blank lines, so on a Windows-saved file every reported line was the one above the row. The
  line is now taken from where the reader stands after the record.

- **A date with a two-digit year is refused instead of read as the first century.** chrono reads
  `%Y` from any number of digits, so `24-03-15` was indexed as the 15th of March in the year 24,
  sorting before every real date. Every naive date shape now needs its year written as four
  digits; `0476-09-04` is still a date.

- **A date sent as epoch seconds sorts in its place across shards.** The writer indexes a number
  in a date field as epoch seconds, and each shard ordered it correctly, but the merge keyed dates
  by their text alone: such a hit had no key and sorted among the undated ones, after every other
  row ascending. The merge now reads a date in every shape the writer indexes.

- **Closing an index from another thread no longer loses the writes in flight on it.** Past the
  open-index cap, admitting an index closes a colder one from whichever thread is opening — a
  search on the read pool, an index creation — and closing commits. A write held its index
  writer only around the Tantivy add, so a close landing between the write reserving its
  sequences and adding its documents stamped those sequences durable in a commit that did not
  contain them, truncated their WAL entries, and dropped the writer they were then added to. The
  documents stayed in redb (so `id:` lookups found them) and were gone from the search index for
  good. A write now holds its writer from before it reserves a sequence until it is counted, and
  a close only takes a writer that is free and holds it through the commit and the teardown.
  Found by audit; the regression test lost 136 of 600 writes on the old code.

- **A schema edit and a write that evolves the schema no longer overwrite each other.** The
  writer thread adds fields when a document brings new ones, and `default_fields` and indexing
  flags are edited from the blocking pool; each read, changed and wrote the schema back
  unserialized, so one could erase the other in redb and in the cache. A per-index schema lock
  now covers every such read-modify-write, and a schema loaded on a cache miss no longer
  replaces one a committed write cached while it loaded.

- **A streaming search counts against the concurrency limit, and gives up on a client that
  stops reading.** The search ran in a task spawned after the handler returned, so it held no
  permit, and a client that kept the connection open without reading parked it — and the whole
  result — indefinitely. The permit now lasts as long as the body, a line the client has not
  taken in 30 s ends the stream, and the task measures its deadline from when the request
  arrived rather than from when it was spawned.

- **Two clustered deadlocks are gone.** A cluster-wide index delete awaited the local
  orchestrator from inside the coordinator's mailbox while orchestrator handlers ask the
  coordinator, and the periodic shard exchange awaited the peer's coordinator from inside its
  own while the peer did the same; neither ask had a timeout. The coordinator now only answers
  who to reach, and both round trips run outside its mailbox. A standalone node was not affected.

- **A fresh cluster no longer keeps a partial ring.** Started together, one node often held only
  some of its peers' shards and never caught up (4 of 5 starts in the new cluster suite). A shard
  merge skipped any push whose generation and checksum it had recorded for that peer before —
  from the peer's DHT metadata, or from an earlier pull, which always carries `(0, 0)` — so only a
  node's first pull from a peer ever merged; and the stable-phase exchange never pushed, because
  its state query recorded the caller's state and then asked whether it had seen it. Merges are
  no longer deduplicated (they are idempotent, and move the generation only when shards move),
  the query answers by checksum, and every node pulls its peers' maps every 10 s.

- **A node started before its seeds joins once they are up.** Seeds were dialed once, at startup;
  a node whose dials were refused stayed alone for good. A node with no peers now redials its
  seeds with backoff (1 s, doubling to 30 s), and a routing failure asks for a redial at once.

- **A live peer is no longer marked lost when one of its connections closes.** Every node held
  four or five connections to each peer, and the first to close — an idle one reaching the idle
  timeout — marked the peer lost. A peer is now lost with its last connection, discovered with
  its first, and a Kademlia routing update no longer dials a peer already connected or being
  dialed: one connection per peer on first contact, down from four or five.

- **A Docker image could contain crates from an older build.** The builder's `target` cache is
  shared between builds and cargo judges freshness by mtime, which `COPY` preserves, so sources
  older than the cached artifacts were not recompiled. The build now touches the workspace
  sources first.

- **A peer that stops answering no longer holds an orchestrator for longer than the remote
  timeout.** The orchestrator forwards a bulk batch, a bulk delete or a misrouted write to the
  owning node from its mailbox, and only the transport bounded each step: the registry lookup had
  no bound, and a forward that needed the schema resent could wait the timeout twice. The lookup,
  the ask and the resend now share one deadline, and a peer that could not be reached is answered
  `503` (retry) rather than `500`.

- **A stale reference to a restarted peer is dropped on the first failure.** Cached peer actor
  references were evicted only when the peer was seen to disconnect; until then a restarted
  peer's old reference kept failing. A request that fails to reach a peer now drops that peer's
  references and the next one looks it up afresh. A peer's own error answers do not.

- **The newest cluster topology is never dropped on its way to the orchestrator.** Ring updates
  went through a 16-slot queue that discarded the *newest* ring once full, so an orchestrator
  behind a busy mailbox could keep routing on an older one until the next change. A `watch`
  channel now holds the latest ring, and a backlog collapses into one update.

- **A clustered node no longer panics while it shuts down.** A peer ask the coordinator had
  spawned — a shard exchange triggered by a peer event arriving during shutdown — could still be
  waiting when the swarm stopped, and kameo unwraps the reply channel the swarm drops. The
  coordinator's peer tasks are now cancelled before the swarm stops, and none start after.

- **A peer that hangs is detected, and requests for it are answered at once.** A node that stops
  answering without closing its connections — hung, paused, cut off — stayed "connected": health
  stayed green, every write it owned waited 20 s before a `503`, every search waited 5 s for it,
  and requests already delivered to it waited the full 60 s. Nodes now ping each connection
  (`[network.cluster] ping_interval_secs`, `ping_timeout_secs`, 10 s each, or
  `CAMEODB_CLUSTER_PING_INTERVAL_SECS` / `_TIMEOUT_SECS`; two misses in a row close it — 35 s
  measured at the defaults, 25 s at 5 s / 5 s). A lost peer's writes are answered `503` at once, searches
  count it as a failed node without waiting, bulk and forwarded shares for it fail at once, health
  reports it, and the node keeps redialing it — including when other peers are still connected.
  Its shards stay assigned. Those `503`s are logged at `DEBUG`, not one `ERROR` each.

- **Bulk writes sent through every node at once no longer stall for 60 s.** A bulk batch was
  routed as a whole by its first document's key, so behind a load balancer two batches in three
  were shipped to another node and ran inside its orchestrator mailbox, forwarding the other
  shares from there. Two nodes doing that at once waited on each other's mailboxes until the
  peer timeout: every batch in the suite's cross-node run answered `408` after 60 s. A bulk
  write or delete now runs on the node that received it, which splits it by document anyway —
  10,197 batches in 20 s, p50 0.01 s, none failed.

- **New indexes can be created through every node at once.** A first write to a new index
  canvasses every peer for a schema, and each peer answers through its orchestrator mailbox.
  The canvass ran inside the asking node's mailbox, so two nodes minting at once — or one minting
  while another looked an index up to delete it — waited on each other until the 5 s timeout and
  refused. New indexes created through every node were measured at 0.1/s with most refused, and
  index deletes during the storm at 13 refusals in 16. The canvass now runs off the mailbox and
  only deciding and saving the schema comes back to it; the delete's lookup runs on a worker.
  While a node is minting an index, a peer asking for it is told so at once, which refuses the
  peer's own mint rather than letting two nodes invent two schemas. Measured: 134 new indexes/s
  through every node and 74/s under the storm, p50 0.04–0.08 s, none refused.

- **An orchestrator no longer waits on a peer while holding its mailbox.** After deciding a
  schema it forwarded a write, a delete or a bulk batch's shares from inside the mailbox, so a
  first bulk write to a new index through every node — each node minting, then forwarding —
  stalled the same way: 12 of 12 refused or timed out. The forward now runs in a task that
  answers the caller when the peer does. 354 such batches in 20 s, p50 0.33 s, none failed.

- **Several nodes creating the same index at once settle it instead of refusing each other.**
  A tenant's first burst into a new index behind a load balancer reaches several owners, and
  each mints. They refused each other with `503`, and under a steady burst nobody won: 88 of
  120 such writes were refused and 11 of 20 indexes were never created. A mint now tells the
  peers it asks that it is minting, a peer minting the same index says so, and every contender
  settles it the same way — the lowest node id mints and the others wait for its schema and
  adopt it. 120 of 120 written, p50 0.04 s, each index minted by exactly one node.

- **A write that loses a race with an index close reopens the index instead of failing.** Past
  the open-index cap, opening one index closes a colder one from whichever thread is opening. A
  write that fetched an index's writer just before a close retried with that writer still in
  hand, and Tantivy's lockfile belongs to a writer until its last reference is dropped — so the
  reopen failed with `LockBusy` and the write answered `500`. The retry now lets go of it first,
  and opening a writer waits out the few milliseconds a close on another thread takes to let go
  of its own. Seen in the cluster suite on the first write to a new index on a node holding
  thousands; the new stress test lost 113 of 3,000 writes to it before the fix and none after.

- **A health check no longer costs more the more indexes a node holds.** The expanded body's
  `total_indexes` and `indexes_with_data` were counted on every probe, by reading stats for
  every index on every shard: about 0.2 s at 3,000 indexes, and past the probe's 5 s budget at
  9,000, where the node reported itself degraded for being large. They are now counted in the
  background, at most every 30 s and only while someone is asking, and `index_counts_age_secs`
  says how old the reading is. A probe answered in 0.18 s at 2,900 indexes; it answers in about
  1 ms.

- **A health check no longer waits behind writes for the node's own identity.** `node_id`,
  `node_name` and `active_shards` came from a `GetIdentity` ask that a worker answers, so under
  write overload it queued behind the writes, spent the probe's whole budget — half the request
  timeout — and logged an `ERROR` on nearly every probe while reporting both fields degraded.
  The identity is now read from state set at startup and the shard count from the lock-free
  shard placement, so neither is asked for and neither can be degraded. Under bulk overload at
  a 1 s request timeout, health p99 fell from 502 ms to 0.9 ms and the node's log from 116
  `ERROR` lines to none.

- **A search whose every shard was shed answers `503`, not `500`.** When each shard's read
  outlived its budget waiting for a read thread, the gather folded the refusals into "no shard
  could run this query" and classified it as a server fault: a `500` telling the client not to
  retry, and an `ERROR` line per search. It now answers with the shed itself — the `503` with
  `Retry-After` any other shed request gets, counted rather than logged. A shed shard also no
  longer turns a query the other shards refused as the caller's mistake into a `500`: the shards
  that ran the query decide whose fault it was. Measured on reads against a large, merging index
  at a 1 s timeout: 49 `500`s and 405 `ERROR` lines per run before, none after.

- **A refused request no longer costs a log line, and single-write overload no longer halves
  goodput.** Every `503` was logged at `ERROR` — twice, by the trace layer and by the error
  handler — synchronously on the runtime the write path shares. A default node filters at
  `ERROR`, so these were the only lines it wrote and no ordinary `RUST_LOG` setting silenced
  them. At twice its write capacity a node kept 1,116 of ~2,000 writes/s, timed out 15% of
  requests, and failed its health probe; with the fix it serves 2,621 writes/s at 2× and 2,541
  at 4×, every refusal a `503` and none a `408`. Refusals — `503`, `408` and `429` — are now
  counted and summarised in one `WARN` per 10 seconds, the first at once; exact counts remain
  `refused_at_admission` and `abandoned` on `/_admin/workers`. A `503` that is not load shedding,
  such as an unreachable peer, still logs at `ERROR`. A write refused at dequeue now says
  `request abandoned` rather than `read abandoned`, and three per-shard `INFO` lines per bulk
  request are `DEBUG`.

- **Compressed request bodies are decompressed — they never were.** The router mounted
  tower-http's `DecompressionLayer`, which decompresses *responses*, so no request body was ever
  inflated, for any codec: a `content-encoding: gzip` body reached the handler as compressed
  bytes and failed to parse. `RequestDecompressionLayer` replaces it, gzip and deflate join
  brotli, and an encoding outside that set is refused `415` rather than read as text.

  Two things follow. A body is now measured **after** it inflates, so a compression bomb is
  charged its real size — the NDJSON stream handler takes a raw `Body` that no extractor limit
  reaches, and counts what it drains against `limits.max_body_size_mb`, refusing past it with
  `413` reporting what it had already written. And `CompressionLayer` reaches the wire for the
  first time: the old layer had been filling in `accept-encoding: br` on every request and
  inflating the response again on the way out, so nothing compressed ever left the process.

- **`security.implicit_index_creation` gates whether a write may mint an index.** A write to
  an index that does not exist samples the documents into a schema and creates it — so any
  caller with `write` (or anyone, when authentication is off) could grow the node's disk
  with arbitrarily many indexes, the resource decision `index-admin` exists to own. The
  setting defaults to `true`, so upgrades keep today's behavior; set it `false` and a write
  to an index with no schema anywhere is refused `400` naming the remedy — create it
  explicitly with `PUT /api/{index}/_config`, which needs `index-admin`. Adopting a schema
  that already exists on a peer is not gated: that applies an existing declaration rather
  than minting one.

- **MCP tool errors no longer leak the node's internals.** A failed `tools/call` answered with
  the engine's error verbatim — shard and storage diagnostics, forwarded peer fault text —
  while HTTP masks exactly this class behind a `500`. Tool failures now travel as a typed
  `ToolError`, classified by the routing layer's own verdict: errors written for the caller
  (bad arguments, a missing index, a refused key) pass through unchanged, and internal faults
  answer `Internal server error` — the same mask HTTP uses. The real detail still reaches the
  audit record and the log; the federated search's per-index `errors` array is masked the same
  way.

- **A session-less `GET /mcp` listening stream is refused.** It was answered with an infinite
  keep-alive stream that created no session — so `max_sessions` never bounded how many a caller
  held open — and carried nothing but keep-alives, since the server never initiates requests.
  The handler now answers `400` without the `MCP-Session-Id` header; a live session's listener
  is unchanged.

- **A legacy-SSE session can no longer queue unbounded work.** Every `POST /mcp/messages`
  spawned the request's task and answered `202`, so the concurrency semaphore's permit and
  the request timeout ended before the work began — one session could hold any number of
  concurrent searches. `mcp.max_in_flight_per_session` (default **32**) bounds the in-flight
  registry each session holds: a request past the bound is refused `429` with a
  `Retry-After` rather than queued, checked and registered under the session's own lock.
  Notifications are exempt — theirs is a trivial task, answered with silence before dispatch.

- **`/_cluster/health` answers its own identity while the node is shedding writes.** Two of the
  three things it reports about the node came from the orchestrator's mailbox, where they queued
  behind whatever bulk write was holding it. `GetIdentity` is answered by the worker pool now,
  from an identity that never changes and a shard map behind an `ArcSwap`, so it never enters
  that mailbox. Health also asked twice for what one call answers: it requested the shard count
  and then the identity, two round-trips out of one budget, when the identity response already
  carries `total_shards` and both were reading the same `shards.len()`. Under a bulk ingest at
  twice capacity, the incomplete-fields list shrank from `["active_shards", "node_id",
  "total_indexes"]` to `["total_indexes"]`.

  The unused `RouterActor::shard_count`, the `GetShardCount` message and its handler are removed
  with it. A topology-update log line reported `ring_nodes` from a count of vnode tokens, which
  is not a number of nodes; it says `ring_tokens` now.

- **One routing ladder instead of four.** "Document's routing field, then the caller's routing
  key, then the id, then a hash of the document" was written out in four places, and the two
  "hash the document" rungs disagreed — one hashed the whole document with xxh3, the other
  hex-encoded a 64-byte JSON prefix. So a bulk request's routing hint could point at a different
  node than the key it stood in for, costing a forwarding hop. They share one implementation now.
  It is the orchestrator's derivation that survived, deliberately: the hint only picks a node and
  may change, while that rung decides which shard an unkeyed document lands on, and changing it
  would place documents differently across an upgrade.

- **A single write and a bulk write to the same index no longer cost two transactions.** The
  writer thread grouped the two kinds separately and drained them in separate phases, so an index
  that received both in one pass paid two redb transactions — and with `wal_sync` on, two fsyncs
  — for work one transaction covers. The comment above that loop had described them as merged
  since before they were. Only an index that received both kinds takes the merged path; a pass
  holding one kind runs exactly the code it did before.

  Instrumented on a mixed workload, roughly one transaction in nine was saved. It does not show
  up as latency: across three repeats of a 30s arm at writer saturation, two favour the merge and
  the third reverses it, so the ranges overlap and there is no measurable difference. It is kept
  because the second transaction was unnecessary, not because it is faster.

- **Bulk writes are now refused under overload instead of timing out.** The admission gate and the
  dequeue deadline check both watch the worker pool, and a `BulkWrite` then never entered it —
  it was served from the orchestrator's actor mailbox, which nothing gated. Measured at roughly twice
  capacity: every request answered `408` after waiting its full budget, no documents written, and
  not one refusal recorded by any gate. The mailbox now has its own backlog gate, sized for a lane
  that runs one operation at a time, and refuses with `503` and `Retry-After` before a request
  queues. At 120 requests/s the node went from 0 to 55,500 documents written; a node inside its
  capacity is untouched.

  Admission predicts the wait from a **measured spread** rather than from a mean, because a mean
  cannot see a tail: a queue held where the average request fits the budget still lets the slow
  ones past it. The wait ahead of an arrival is a sum of service times, so it is estimated as
  `depth x mean + 3 x sigma x sqrt(depth)` — the spread of a sum grows with the root of the
  depth, not with the depth. A decaying log-bucketed histogram supplies both figures: recorded
  with a single atomic add, rotated every two seconds so it tracks load that changed, and reduced
  once per rotation so the admission check itself stays one atomic load.

  Measured from a wiped volume re-seeded to 200,000 documents, so both columns start from the
  same index. At 120 requests/s: **6 ok/s and 1,084 timeouts became 57 ok/s and none**, with
  573,000 documents written against 58,000. At 300/s: 1 ok/s and 1,492 timeouts became 59 ok/s
  and 6. Goodput is flat across that range instead of collapsing to zero within three seconds,
  and a node inside its capacity is untouched.

  Search admission moved to the same basis, which costs nothing and buys latency: at 3,000
  searches/s offered, 899 ok/s at a p50 of 893ms became 894 ok/s at **820ms**, with the p99
  down from 904ms to 828ms. Holding a shallower queue answers the same number of requests
  sooner. A node inside its capacity still sheds nothing and answers in 5.71ms at p99.

  `/_cluster/health` also reports `mailbox_service_p90_ms`. The node published no service
  percentile at all before, so an operator could see how much work was queued but not how long
  the node's own work was taking — and could not tell a node that had got slower from one that
  had got busier.

  `/_cluster/health` gained `mailbox_depth` and `mailbox_predicted_wait_ms` for the lane, reported
  separately from the worker pool's `queue_depth` because a node can be idle on one and shedding
  on the other.

- **The index listing no longer queues behind a bulk write.** `ListIndexes` was the last read
  still served from the orchestrator's mailbox, where it waited behind whatever write held the
  lane — the reason `/_cluster/health` could not report `total_indexes` under load. The
  aggregation (per-shard stats folded per index, then one schema read per index) asks only
  `&self` questions — it always asked `GetShardStats` on a shard clone rather than the shard's
  mailbox — so it is a free function now, taking the shard map, the `SchemaCache` and the
  identity as borrows. `ListIndexes` and `ListClusterIndexes` are worker-eligible, and the
  local half of a cluster listing computes the identical answer from the engine's `ArcSwap`
  snapshots. The actor's handler delegates to the same body, so the mailbox fallback answers
  identically.

- **A starting-up node now answers `503` instead of `500`.** The error enum carried almost
  everything as a kind-tagged `io::Error`, and the kind was the semantics: `verdict` and the
  `RemoteError` conversions re-derived them by matching `ErrorKind` one way and flattening
  four kinds the other. Three dedicated variants carry it now — `Validation` (still `400`),
  `NotReady` and `Missing`. The verdicts were assigned by reading the sites, not by the kind
  they happened to use: "No shards", not-initialized writer channels, store handles and
  pools, and the absent local orchestrator are `Unavailable` — the node is not broken, it is
  not up, and the request may succeed once it is — where the `NotFound` kind had them answer
  `500`. Internal inconsistencies (a shard the ring selected that the map does not hold, no
  local stores to write a schema into) keep `500` under `Missing`, and the four "remote
  orchestrator for node N not found" sites moved to the existing `PeerUnreachable`, `500` →
  `503`. A peer's `InvalidData` no longer flattens to `Io` on the wire and arrives as a
  `500`: it round-trips as the `400` it was raised as.

### Changed

- **Built with Rust 1.98.1, the toolchain every 0.3.5 test ran on.** The release image and the
  musl builds used 1.95, so the shipped binary came from a compiler no test had seen. The
  Dockerfile pins the exact release rather than a channel, and `RUST_VERSION` is now declared
  inside the builder stage — before `FROM` it was invisible there, and the rust-std fallback
  download had 1.95.0 hard-coded.

- **Dependencies: 67 compatible updates and serde-saphyr 1.3.** tantivy 0.26.2 fixes a buffered
  union seek on OR queries; redb 4.3.0 fixes a recovery that could roll back a commit, iterators
  that skipped data after an error, and pages leaked by a panic. serde-saphyr moves from 0.0.28
  to its stable 1.3 line; `check-config` output is byte-identical. kameo, libp2p and yamux are
  unchanged — libp2p 0.57 waits on kameo.

- **A node serves its peers' writes and searches concurrently: bulk writes through every node
  2.0–2.9× faster.** A share of a bulk write forwarded from a peer, a single write the router
  sent to its owner and the local half of a peer's search all arrived in the orchestrator's
  mailbox and were served one at a time, whatever the node's shards and cores. They now run on
  a lane of their own beside the worker pool, as many at once as the pool can carry; one that
  needs a schema written still goes to the actor. The lane is separate so that its work, which
  waits on no peer, can always drain — two nodes whose workers were all waiting on each other
  could not otherwise serve the shares both were waiting for — and when it is full the op waits
  its turn on the mailbox, as before. Measured with 8 writers per node: 446–582 bulk batches/s
  before, 1,165–1,312 after, p99 0.15–0.29 s to 0.04–0.07 s.

- **A clustered search no longer waits behind the actor's work for its local half.** With
  streaming search on (the default), a search with no routing key asked this node's own shards
  through the orchestrator's mailbox, one search at a time and behind whatever else was queued
  there — a new index being created, a schema edit. It now runs on the worker pool like the
  non-streaming path. Measured while new indexes were being created on every node: 39.5
  searches/s, p50 0.15 s before; 164/s, p50 under 0.01 s after. With the mailbox idle the gain is
  10–16%.

- **Writes become searchable on a clock, not a count: bulk ingest 1.8–6.6× faster.** A commit
  is what makes writes visible to search, and it was triggered at 1,000 operations on a new
  index — so a bulk load committed on nearly every batch, the writer and Tantivy's indexer taking
  turns, and a steady trickle below the count was not searchable until it reached it (about 17
  minutes at one write per second; the idle commit only fires after a pause). An index now
  commits once its oldest uncommitted write has waited `[search] commit_interval_ms` (2,000 by
  default), with 20× the old count as a backstop, and commits after `supervisor_timeout_secs` of
  quiet, now 3 s by default instead of 5. The writer answers a drain's callers before committing,
  so no write waits for a commit and a failed commit no longer fails a write already durable.
  Measured on the release build, 4 shards, `wal_sync = true`: 500-document batches at
  concurrency 16 went from 19,700 to 130,000 docs/s (p50 420 → 53 ms), 5,000-document batches at
  32 from 184,000 to 328,000; single writes held (611 → 588/s at concurrency 16, 1,734 → 1,836 at
  64). A 1 s interval was measured too and cost 16 concurrent single writers 15% on macOS, where
  every sync is a full-device flush — hence 2 s. `commit_interval_ms = 0` restores the
  count-only policy.

- **`search_threads` defaults to the cores the process is given, not a fixed 8.** Searches are
  CPU-bound and nothing else in the read path serializes them: on 15 cores, 2, 6 and 12 threads
  served 1,900, 6,250 and 11,600 searches/s on 2.1, 6.5 and 12.8 cores. In a container the
  default follows the CPU quota; `docker/cameodb-docker.toml` no longer pins 8.

- **The per-index document read cache is gone.** It held 1024 document bodies per index,
  mirroring rows of `data_<index>` on top of redb's page cache and the OS page cache below that,
  and served them as a clone — the same memcpy redb makes from a page it already holds, so the
  only work it removed was one B-tree descent. The path a search takes to fetch hits opened the
  read transaction and the table *before* consulting it, so a hit still paid for the transaction
  the cache existed to avoid. Measured, a scanning read is 35% faster without it; a hot key set
  loses 0.34 µs. The `cache_generation` counter goes with it, and with it the write-visibility
  race it existed to guard.

- **`cli.rs`, `config.rs` and `cluster_coordinator.rs` are directories now** (L13). The
  client's 5,100-line `cli.rs` split by surface: `cli/mod.rs` keeps the clap grammar,
  `run_cli` dispatch and the list/output helpers; `cli/ingest.rs` holds the whole ingest
  pipeline (source and compression detection, the JSON chunk parsers, schema detection, the
  loaders); `cli/shell.rs` holds the interactive session, `IndexCompleter` and the command
  dispatch; `cli/tests.rs` the tests. The interactive help is generated from a `usage`
  module that every `Usage:` error in the dispatch quotes — the hand-written copy it
  replaced had already drifted from the grammar. `config.rs` kept the model, loading and
  validation; the `OVERRIDES` table, `CliOverrides`, unknown-key reporting and `cli_help`
  moved to `config/overrides.rs`, tests to `config/tests.rs`. Its stale module-doc TOML
  example now names real sections, and a stray `impl StorageConfig` follows its struct.
  `cluster_coordinator.rs` split the way `node/` did: `coordinator.rs` (the actor and its
  handlers), `messages.rs` (the ~30 wire types), `tests.rs`, and a `mod.rs` of declarations
  and re-exports. Same flattening as the earlier splits — `pub(crate)` on what the single
  files already shared; every `crate::cli::X`, `config::X` and `cluster_coordinator::X`
  path resolves unchanged.

- **`storage/src/lib.rs` is five siblings, split by what the code is** (L12). The 10,200-line
  file that held the query machinery, the data model and the whole `HybridStore` in one impl
  block now reads the way the roadmap drew it: `lib.rs` (465 lines) keeps the crate doc,
  `StorageConfig`, `StoreError`, the wire types — `SortSpec`/`SortOrder`,
  `SearchOutcome`/`QueryValidation`, the stats and warmup shapes — and re-exports the
  siblings by glob, so every `storage::X` import resolves unchanged. `query.rs` is the pure
  query machinery — whitespace/date/prefix/shadow normalization, field-reference scanning,
  parser preparation, discarded-clause reports. `schema.rs` is the data model — `FieldDef`,
  `IndexSchema`, `SchemaState`, date typing, document building, WAL/`StoredDoc` types and the
  tokenizers. `store.rs` holds `HybridStore`'s state plus the write side: lifecycle,
  `get_or_create_index`, `apply_write`/`apply_batch`, commits, checkpoints, WAL, recovery and
  warmup. `search.rs` holds the read side in a second `impl HybridStore`: the reader pool,
  read caches, `validate_query`, `search_documents`, key lookups and stats. The unit tests
  moved to `tests.rs` verbatim. The split's only non-pure move is the same as L11's: the
  single-module privacy model flattened to `pub(crate)` on the items, fields and methods the
  code already shared, and `use crate::*` carries intra-crate names through the re-exports.

- **`config.rs` validates by section, not by repetition** (L19). `CameoDbConfig::validate`
  was ~330 lines of one repeated `if … return Err` shape; it is five `validate_*` methods —
  `security`, `mcp`, `network`, `storage`, `memory` — called in the order the checks always
  ran, with their rationale comments moved verbatim. `adopt_moved_settings` wrote the
  take/adopt/warn protocol four times; it is `adopt_moved`, called four times. The 45
  one-line `default_*` functions serde names in `#[serde(default = "…")]` are one
  `config_defaults!` invocation. And `merge_configs` is deleted rather than implemented:
  its `base` argument was always ignored because the file parse already layers over serde
  defaults — the comment promising per-key merging was the false abstraction.

- **The CLI's data-load paths are one pipeline, one ranking, one finalizer** (L18). The two
  JSON single-pass loaders — the HTTP stream and the blocking reader behind a channel — ran
  the same sample-detect-schema-replay-batch protocol written out twice; it is one
  `JsonIngestPipeline` now, reporting `JsonIngestEvent`s (`CreateSchema`, `DataBatch`) that
  each side delivers its own way through the same `deliver_json_ingest_event` match.
  Id-field detection existed in three flavours re-implementing one priority ranking —
  exact `id`, then `sha256`/`sha1`/`md5`, then `*id`, then any `id` substring, else the
  first field — which is `id_field_rank` + `detect_id_field_index` now; the CSV and JSON
  wrappers keep only their different projections. And the CSV schema finalization that a
  "CRITICAL: apply the same logic" comment copied between `detect_schema_from_csv` and the
  loader is `finalize_csv_schema`, run from both. Three fixes fell out: a CSV smaller than
  the sample limit now gets the index-marking and header type hints the larger path always
  applied (its fields would otherwise have loaded unsearchable), the loader no longer
  reports "Schema was missing" when the index already had one, and an empty HTTP source
  loads zero documents instead of erroring — the reader path's existing leniency, unified.

- **The two broadcast fan-outs share one** (L16). `handle_broadcast` and
  `handle_broadcast_streaming` each spelled out the same preamble — the broadcasts counter,
  the `GetKnownPeers` ask, the window widening, the per-peer timeout, the remote-concurrency
  cap and the dispatch-order restore — and the two copies had already drifted. All of it is
  `RouterActor::broadcast_fanout` now, returning a `BroadcastFanout` with the local answer and
  every peer's `(node_id, answer-or-timeout)` in dispatch order. What stays per-path is what
  the roadmap said differed: the local future (worker-pool dispatch vs a direct orchestrator
  ask) and the merge — `push_hits`/`BroadcastStats` on one side, source-keyed blocks on the
  other. `StreamingSearchResult` is gone with the second fan-out, and the streaming local
  block no longer drops hits that carry no `_score` or round-trips scores through `f32`.

- **One `SchemaCache` owns the schema cache** (L15). The `ArcSwap` map behind the engine's
  and the actor's identical cache fields is a newtype now — `get`, `put` (version decides,
  not arrival order), `put_arc` and `remove` are its methods, and "cache, then the first
  shard's store, then `None`" is `SchemaCache::durable`, with `schema_for` adding the
  empty-schema answer the write paths want. "Load schema from the first shard's store" —
  written three times with the same double `map_err` — is `schema_from_shards` over
  `schema_from_store`, which every reader including the iterate-all-shards schema handler
  now calls. The per-owner `load_schema`/`durable_schema` are one-line delegations.

- **`node_orchestrator` is a `node/` directory module** (L11). The 15,900-line file holding four
  actors, a worker pool, an engine and ~90 tests is split by architectural role the way
  `http_server/`, `swarm/` and `admin/` already were: `mod.rs` keeps the module doc, consts
  and the wire/error types and re-exports the siblings; `search.rs` holds the read-side
  machinery — the merge primitives CH2 always wanted their own module for — plus validation
  and reason accounting; `shard.rs` the `MicroshardActor`, writer thread and liveness
  machinery; `router.rs` the `RouterActor` whole; `orchestrator.rs` the `NodeOrchestrator`,
  engine and worker pool; `tests.rs` the unit tests. Two moves were not pure: the
  single-module privacy model flattened to `pub(crate)` on the items, fields and inherent
  methods the code already shared, and `validate_document` became the free function CH10's
  `WriteCtx` gate already treated it as. Every `crate::node::…` import resolves untouched.

- **The single-write and delete paths are written once** (CH10). `engine_write`/`orch_write`
  and `engine_delete`/`orch_delete` were near-duplicates that had already drifted once — the
  OB3 ring-over-hint fix had to be made in both. Validation, stable-schema caching, effective
  routing-key derivation, ring routing and shard dispatch now live on `WriteCtx`, the borrowed
  view both lanes build: the actor from its own fields, a worker from the engine's `ArcSwap`
  snapshots. The lanes still differ where the lane is the point — a worker answers
  `NeedsActor` where the actor forwards to the owning node, and only the actor runs
  `staged_schema_validation` — but that slow path now routes and dispatches through the same
  code as the fast one. The schema cache's `get`/`put`/`put_arc` machinery, byte-identical on
  both types, became three free functions over the `ArcSwap` map.

- **A dead-code sweep ahead of the orchestrator split** (L17). `StreamingSearchResult::Local`
  dropped the `shard_id` (always `Uuid::nil()`) and `took_ms` fields nothing read. The
  `new_docs` count the writer channel split across callers with remainder arithmetic — and
  both callers discarded — is out of the channel and reply types. `GetWorkerStats` had no
  caller and no handler and is gone, as is `MergedWriteReply::Batch`'s never-read op count.
  The blanket `allow(dead_code)` suppressions came off types the bulk move made live, so the
  compiler reports the next corpse instead of hiding it. The broadcast hot path's per-request
  `info!` — the per-peer loop, fan-out summary, streaming banner, remote-attempt line — is
  `debug!`. In the client, the dead `_extension` parameter took its `source_extension` helper
  with it.

- **The scatter-gather is written once.** `engine_search` and `orch_search` were ~150-line
  near-duplicates — fan-out, gather accounting, sort-key stamping, merge, projection, response
  assembly — and three separate fixes had already been made in both. The body lives in
  `ScatterCtx::gather` now, the borrowed view each lane builds: the actor from its own shard
  map, a worker from the engine's `ArcSwap` snapshot. What stays per-lane is what the lane
  owns: the empty-shards early return and `load_schema`. No behaviour changed; the point is
  that the next change cannot be made in only one of them.

- **A shard's writer thread no longer allocates its working set per drained batch.**
  `pending_cmds` was already reused across iterations; the grouping maps and reply lists
  (`write_groups`, `batch_groups`, `commits`, `evictions`, `deletions`, `committed_indices`,
  `mixed`) were rebuilt every batch and are now hoisted and cleared — `HashMap::clear` keeps
  the backing table, so a writer draining at saturation pays each buffer's growth once. The
  per-index merge vectors inside a group still allocate per batch: they are consumed by the
  apply call, and reusing them would mean threading emptied buffers back out of it.

- **A search hit's identifier is read off the `id` column in one dictionary walk per
  segment.** `id` is built `STRING | STORED | FAST` on new indexes. A per-hit ordinal read
  turned out slower than the stored-document fetch it replaced — each `ord_to_str` re-opens
  the term block and scans it from the top — so the column is used only where it amortizes:
  a segment contributing enough hits, packed densely enough in term order, resolves all of
  them in a single walk. Sparse hits and indexes built before the column existed keep the
  stored-document read. One consequence is worth the name change it earned: a sort on the
  document key — `id`, or a shadow field that stands for it — is now exact over every match
  rather than the post-fetch order of a top-scoring window, so `_approximate_sort` no longer
  appears on those responses. A field with no column still sorts the way it did and still
  reports it.

- **`BulkWrite` and `BulkDelete` are served by the worker pool, not the orchestrator mailbox.**
  A bulk op used to hold the single actor lane for its whole duration — validation, routing,
  per-shard batches, remote forwarding — so every mailbox-served operation queued or was
  refused behind it, and none of the pool's overload machinery could see it. The fan-out is
  written once now, against `BulkCtx`, the borrowed view both lanes build: the actor from its
  own fields, a worker from the engine's `ArcSwap` snapshots, so the two paths share routing,
  grouping, the one-hop forwarding bound and per-item accounting and cannot drift.

  What stays on the mailbox is what needs its serialisation: a bulk write whose batch has to
  *decide* a schema — an unsettled index, or a document carrying a field the schema does not
  know — comes back to the actor as `UseActor`, where `staged_schema_validation` evolves it
  serially. Two bulks growing one index at once is the race that serialisation exists for.
  A bulk delete never defers: it carries nothing that could grow a schema, and a peer's
  forwarded share still arrives at the actor directly, where the one-hop bound applies.

  Bulk ops are measured on their own service estimate (`OpClass::Bulk`), so a fan-out's cost
  is no longer reserved for, or blended into, a single write's — under a mixed ingest the
  write estimate would have been a bulk's, and single writes refused on work they never pay.

- **`/_cluster/health` reports `yellow` when it could not read its own state.** Green is a claim
  that the node is operating normally, and a node that failed to answer its own metadata inside
  its budget cannot make it. Yellow rather than red: it is congested, not stopped, and red stays
  reserved for a data path that has stopped. A status already worse than green is left alone.

- **`/_cluster/health` no longer fails its own probe on a node under write load.** The expanded
  body makes four actor round-trips, and each was guarded by a fixed five-second timeout so that
  "a slow node [does not] fail its own health probe". It could not work: the calls are
  sequential, so four five-second waits are a twenty-second worst case; one of them (`GetStatus`)
  had no guard at all; and five seconds sits outside a request budget that may be one, so
  `TimeoutLayer` abandoned the request as a `408` a full second before any fallback could run. A
  guard larger than the budget it guards never fires.

  The four calls now share a single deadline rather than one each, and it is derived from the
  node's own resolved request timeout — half of it, clamped to 50ms–5s — so it always expires
  before the request does. The response gained an optional `degraded` array naming the fields
  that could not be read in time, because a busy node reporting `active_shards: 0` is otherwise
  indistinguishable from one that has no shards.

  Measured under a bulk ingest at roughly twice capacity, where health previously returned `408`
  at 1,001ms on twelve of twelve probes: **`200` on twelve of twelve at ~505ms**, carrying
  `degraded: ["active_shards", "node_id", "total_indexes"]`. An idle node's body is unchanged.
  Note this is the endpoint being made honest, not the overload being fixed. It also predates
  bulk ops moving onto the worker pool: `queue_depth` under bulk load read 0 because a
  `BulkWrite` never entered the pool it is counted from — it does now, so the figure is real.

- **An overloaded node no longer works for clients that have gone.** A search dispatched to the
  worker pool ran whatever happened next: nothing downstream is cancellable, so when the request
  timeout fired the node kept the work, finished it, and produced an answer nobody was waiting
  for. Under sustained overload that was every request — goodput did not degrade, it reached
  zero while the node stayed fully busy. A job is now refused when it is dequeued with less
  budget left than the work is measured to take, which costs one comparison and returns the
  admission slot immediately. The budget is measured from when the request *arrived*, not when
  it was dispatched — the body read, parse and routing it already paid for are spent budget too
  — and the work's cost is estimated per class of operation, so a point search is not held to
  a bulk write's service time nor a write let through on a search's.

  On an M1 with a 200k-document index and a 1s request timeout: 1,000/s offered went from 1 ok/s
  with 14,949 timeouts to **572 ok/s with none**, and 3,000/s from ~0 to **554 ok/s**, flat.
  Refusals are now `503`s the caller can retry rather than `408`s after a wasted second — at
  3,000/s a 0.037% tail still times out. A node that keeps up is unaffected — at 300/s it sheds
  nothing and answers in 10ms at p99 — and the check is inert on a default node, where the
  budget exceeds any plausible queue by three orders of magnitude.

  The same change fixes `/_cluster/health` answering 408 under that overload, which had looked
  like a middleware ordering problem and was not: the endpoint and the layer order are untouched,
  and sixteen consecutive probes under 3,000/s now return 200 in ~160ms.

  Not yet recovered: the full ~730/s the node can serve. The reserve is twice the measured
  service time, capped at half the budget — the cap is what stops a slow node from reserving
  more than it has and refusing everything for good, which would have been F7's own failure
  shape rebuilt inside its fix. Bounding the backlog at admission is the remaining half.

- **An overloaded node now refuses at the door rather than at a worker.** Admission counted
  requests, not the work they imply — 3,000 permits against a node serving ~500 searches/s is
  seconds of backlog against a one-second budget — so a request that could not be answered in
  time still paid for its body, its parse, a permit and a hop to a worker before being refused
  there. The node now estimates, from the pool's outstanding-work counter and the service time
  it already tracks, how long an arriving request would wait, and refuses it before reading a
  body when that wait cannot fit the budget the request has left. At 3,000/s offered, 19,112
  requests were refused at admission against 144 at a worker, where previously it was 133,039
  at a worker and none at admission.

  Throughput and latency are unchanged: the difference is smaller than the 8% spread between
  consecutive runs of the same binary on the test machine. What changes is the cost of a
  refusal, what the caller is told — `503 Overloaded: a 832ms backlog against a 1000ms request`
  rather than `read abandoned` — and one queue that had no deadline check at all: a full worker
  queue used to divert to the actor mailbox, which waits for a slot rather than failing and
  checks no budget on the way through.

- **`cameodb check-config` now says when admission is set wider than the request timeout can
  cover.** The new `overload` rule divides `max_concurrent_requests` by the timeout to give the
  rate the node has to beat to stay out of the regime where the timeout, rather than the
  admission guard, decides what gets shed. No service rate is assumed — the tool cannot know
  one, so it reports the threshold and names both knobs that move it. A default node sits three
  orders of magnitude clear and the rule stays quiet; it speaks up on the configuration an
  operator reaches by raising `max_concurrent_requests` because the node is answering 503,
  which is exactly the way into the problem.

- **Every `503` this node raises now carries `Retry-After`, and where the refusal knows its
  backlog the header says when it clears.** The admission guard always did; a refusal arriving
  through the error path — an overloaded pool, an unreachable peer, an unconfirmed schema — did
  not, so the same condition advised a caller differently depending on which layer noticed it,
  and a client that retried immediately deepened the overload. A refusal made on a predicted
  wait now carries that wait as the delay, rather than a fixed second that could send the
  client back into the backlog it was shed from.

- `GET /_cluster/health` gained `read_pool_abandoned`, `queue_depth` and `predicted_wait_ms`,
  and `GET /_admin/workers` gained `dispatch.abandoned` and `dispatch.refused_at_admission`.
  The first pair were unobservable by construction: refused work runs nowhere, so it lands in no
  latency sample and no completion tally, and a node shedding hard looked exactly like one
  sitting idle. The rest are the numbers the refusals are actually made on, so an operator can
  read why a node is returning 503 instead of inferring it.

### Changed

- **`request_timeout_secs = 30` now means 30 seconds.** The setting was read as a `u64`
  defaulting to 30, and "differs from the default" stood in for "the operator set it" — so 30,
  the one value the file could not express, resolved to the derived `max(60,
  max_record_size_mb / 10)` instead. It is `Option<u64>` now: written is honoured, absent is
  derived, and no value is reserved.

  **This changes what a node runs.** All three shipped example configs wrote exactly `30`, so
  anyone who started from one has been running 60s and will now run 30s. At the default 64 MB
  record size a record needs ~6s on the wire, so 30s remains ample; the setting is worth
  re-reading on a node whose `max_record_size_mb` is above 300 MB, where 30s is below what a
  maximum-size record needs. The examples no longer write the key, `cameodb check-config`
  reports `timeout 60s (derived)` or `(set)`, and a written timeout under
  `max_record_size_mb / 10` is warned about at startup — warned, not refused, since a node that
  serves searches and accepts no large writes is entitled to a short timeout.

  `network.cluster.messaging.request_timeout_secs` had the same defect and the same fix. It
  also had a consumer that bypassed the resolution entirely: `RouterActor` read the raw field,
  so a default node forwarded between nodes with a 30s deadline underneath a 60s HTTP timeout,
  abandoning forwarded work while the client that asked for it was still waiting. Unset, the
  remote deadline now follows the HTTP one as it was always documented to.

### Added

- **More date shapes: slash and dotted dates with the year last, named months and RFC 2822.** A
  date field now takes `03/15/2024` (American, always month first), `15.03.2024` (European, always
  day first), either with an optional time, `Mar 15, 2024`, `15 March 2024` and
  `Fri, 15 Mar 2024 16:13:13 +0000`, besides the ISO, compact, epoch, year-month and year forms it
  took before; inference and query literals read the same list. A value only the other order can
  read (`15/03/2024`, `03.15.2024`) is refused rather than guessed. The full list is in the server
  README's date section.

- **`data load` reads a date column in the order it is written.** The node reads each separator
  one way, so the loader decides per column from its sample: a slash column holding `15/03/2024`
  and nothing only month-first can read is day first, a dotted column holding `03.15.2024` and
  nothing only day-first can read is month first, and such dates are sent as ISO
  (`03/04/2024` → `2024-04-03`), with a line naming the column. A sample with no such evidence, or
  evidence both ways, keeps the node's order. `schema detect` and `schema load` decide the same
  way, so such a column is typed `date`.

- **`[security.limits] min_prefix_length` puts a floor under prefix queries, default 2.**
  `field:pre*` runs as a range over the term dictionary, and a range has no ceiling: its cost is
  the number of distinct terms it covers. Measured on a 10M-document shard, one character on a
  hash field covered 625k terms and held a read thread for 165 ms; two cost 11 ms, three under
  1 ms. A prefix shorter than the floor is no longer expanded — it matches the literal term and
  is reported in `_discarded_clauses`, so the rest of the query still runs (the MCP search
  tools refuse it, as they refuse every reported clause). `0` expands every prefix. **This
  changes results** for one-character prefixes, which previously expanded.

- **Every wildcard tantivy silently ignores is now reported.** The grammar drops a `*` it
  cannot use without raising an error and matches what is left, so these answered a wildcard
  search the caller never got: a prefix naming no field (`pre*` matched the term `pre`), a
  leading or inner wildcard (`*fix`, `pre*fix`), and a prefix inside a field group
  (`title:(pre*)`). Each now carries a note in `_discarded_clauses` naming the form that works.
  A quoted phrase prefix (`"big bad wo"*`) and a `*` a raw field keeps inside its term are
  unaffected.

- **`[security.limits] max_default_fields` caps how many fields an unqualified term searches,
  default 64; an index can choose them with `default_fields`.** A term with no field is one
  clause per indexed text, string and JSON field, so its cost followed the schema's width —
  worse than linearly: measured on a shard whose fields share a vocabulary, a 5-term query cost
  513 ms across 64 fields at 1M documents and 5.2 s across 400 at 200k. Past the cap a bare term
  searches the index's declared `default_fields` in order, or else its fields by name, up to the
  cap — narrowed, not refused, and reported: `searched_by_default` and
  `default_fields_truncated` on the index, `default_search` on each field, in `GET /_config`, the
  listing and the MCP tools; and on the search itself, `_narrowed_default_fields` names the fields
  a bare term reached whenever the cap cut them, with an MCP `_warning` — advisory, like
  `_approximate_sort`, so the MCP tools do not refuse on it. `default_fields` is set in `PUT /_config` or `PATCH /_schema`
  (`[]` clears it), takes effect on the next search with no reindex, and is refused `400` if it
  names anything but an indexed text, string or JSON field. `0` lifts the cap. **This changes
  results** for unqualified queries on indexes with more than 64 such fields.

- **A bare `pre*` searches the default fields (`[security.limits] expand_unqualified_prefix`,
  on by default).** Before, tantivy dropped the `*` and matched the term `pre`. Now `qui*` is
  rewritten into one prefix range per text default field,
  OR'd, with `min_prefix_length` applied to each — the fields an unqualified term already
  searches. A prefix inside a field group stays that field's. The rewrite runs only when the
  node's reading of the query agrees with tantivy's own parse; otherwise it declines and reports
  the prefix, rather than risk rewriting it into something that matches differently.

- **Tenant quotas: a key may carry a `tenant`, and `[security.tenants.<name>]` bounds what that
  tenant's indexes add up to.** The index a tenanted key creates is stamped with its tenant at
  creation — from the key, never the request body, and never moved afterwards, so re-declaring
  a schema with an admin key cannot unstamp it. `max_indexes` is checked at creation on both
  paths, a write's implicit creation and `PUT /_config`, and is exact: both run on the
  orchestrator's mailbox, so concurrent creations cannot both slip under it. `max_bytes` is
  checked on every write to the tenant's indexes against a usage reading refreshed off the
  write path every ten seconds, so a tenant can overshoot by up to that much ingest — the
  alternative is a directory walk per index per write. Refusals answer `403` naming the tenant
  and the ceiling. Both ceilings default to `0`, unlimited, and a tenant with no entry has none,
  so an upgrade changes nothing until an operator writes one.

- **`index_overrides` holds a key to a reduced role on named indexes.** A `writer` that must be
  read-only on one sensitive index keeps write everywhere else with one key rather than two:
  `index_overrides = { audit = "reader" }`. Subtraction only — an override granting a
  capability the key's own role lacks, or naming an index outside `allowed_indexes`, is refused
  at startup. Enforced on REST and on `/mcp` alike; a refusal names the effective role, so it
  reads differently from an index outside `allowed_indexes`.

- **Per-caller rate limiting on the write surface, and a bucket of their own for anonymous
  callers.** Every write route — `PUT /api/{index}/document`, `DELETE .../document`,
  `POST .../_bulk`, `POST .../_bulk/delete` and `POST .../document/stream` — was governed only
  by `max_concurrent_requests` and body size, which bound how many requests are in flight and
  place no ceiling on how many arrive. `[security.limits] write_documents_per_minute` and
  `write_burst` (both `0`, meaning off) meter them in **documents** rather than requests: a
  `_bulk` body may carry thousands, so charging it the single token a search costs would leave
  the expensive direction — the one that also grows the disk — bounded by nothing. The charge is
  taken before any of the work happens, so a refusal leaves the index untouched; the streaming
  route, whose total is not known until the body has been read, charges per micro-batch and
  answers `429` with the counts it had already written. Deliberately separate from
  `tool_calls_per_minute`, so an upgrade cannot start refusing ingest.

  Callers with no key are metered per IPv4 address or IPv6 /64 instead of sharing a single
  bucket, so one anonymous client can no longer spend everybody's allowance on a node with
  `[security]` off. That map is bounded and spills back to the shared bucket under an address
  flood rather than growing. Every `429` now carries `Retry-After`, and `cameodb check-config`
  reports both meters under a new `rate` rule, warning off-`local` when either is open.

- **`limits.max_open_indexes` bounds how many indexes a node holds open.** An open index costs a
  writer arena and three OS threads whatever it holds, so resident memory tracked how many index
  names a workload had touched rather than how much data it stored — and on a node where callers
  name their own indexes, that is a number the operator does not choose. Past the cap the least
  recently used index is committed and closed, and the next reference reopens it. A count rather
  than a byte budget, because a megabyte ceiling leaves the thread count uncapped. `0`, the
  default, derives it from `limits.total_memory_limit_mb` and the smallest writer arena, clamped
  to 8–256; `GET /_admin/memory` reports the open set per shard, and `check-config` reports what
  the cap implies in arenas and writer threads.

- **`--request-timeout-secs` / `CAMEODB_REQUEST_TIMEOUT_SECS`.** The timeout was reachable only
  by editing a config file, while the limit it interacts with most —
  `--max-concurrent-requests` — already had both.

## [0.3.4] - 2026-09-07

### Changed

- **Default HTTP bind address is now loopback (`127.0.0.1`) and default CORS origins are empty.**
  New configs that omit `bind_address` now start on loopback, which infers `profile = "local"`
  and permits `cors_allowed_origins = ["*"]`. A non-loopback bind must explicitly set a
  `profile` and declare CORS origins. This closes the previous example default of `0.0.0.0`
  with a wildcard origin.

- **An MCP request must declare `"jsonrpc": "2.0"`.** The field was never checked, so a message
  that omitted it — or named another version — was dispatched as if it had asked correctly.
  Missing or wrong is now `-32600 Invalid Request`, with the request's `id` echoed when it
  carried one, as the JSON-RPC 2.0 spec requires of an error response.

  **This can refuse a client that worked before.** Anything hand-rolled against the endpoint that
  left the field out will now be refused rather than served; adding one key to the request body
  fixes it. Every conforming MCP client already sends it, so nothing that speaks the protocol
  properly is affected.

- **A slow legacy-SSE reader loses events instead of growing the server.** The push channel behind
  `/mcp/sse` was unbounded, so a client that opened the stream and then stopped reading it — a
  paused agent, a stalled proxy, a connection the kernel has given up on — had its queue grow with
  every response the server pushed, on the server's heap, with nothing bounding it but the client's
  eventual return. It holds 128 events now, and a full buffer is treated exactly as a closed one:
  the event is dropped and logged, and the caller is never stalled. A client that cannot keep up
  with 128 queued responses has stopped reading, not fallen behind.

- **A Streamable HTTP listening stream is refused rather than opened onto a dead session.** `GET
  /mcp` checked the session, then registered the listener as a second step, and served a
  keep-alive stream regardless of whether that registration took. A session swept or terminated
  in the gap left the client holding an open connection to a session the server no longer had —
  reading keep-alives from something that would answer its next POST with `404`. It now answers
  the unknown-session refusal, which is what tells a client to re-`initialize`.

### Added

- **`[mcp]` — the MCP transport's own settings, and a session that outlives a coffee break.**
  Session lifetime was four constants compiled into the transport, and the shortest of them was
  the one operators met: five minutes of idle, after which a paused agent's next tool call came
  back `transport error: failed to send request: session terminated (404). need to
  re-initialize`. Nothing in a config file could move it.

  ```toml
  [mcp]
  enabled = true                     # false unmounts /mcp entirely
  session_idle_timeout_secs = 1800   # was a fixed 300
  max_sessions = 1024                # unchanged default
  sse_keepalive_secs = 15            # unchanged default, previously duplicated in two handlers
  legacy_sse_enabled = true          # false unmounts /mcp/sse and /mcp/messages
  ```

  The default idle timeout is now **thirty minutes** rather than five. A Streamable HTTP session
  holds no conversation state — an id, an activity clock, and the key that owns it — so holding
  one for half an hour costs a few hundred bytes, while losing one costs an agent a
  re-initialize in the middle of a task. `max_sessions` is what bounds the memory, and it still
  evicts the idlest at the cap rather than refusing a new caller.

  The sweep interval is *not* configurable, and is now derived as a tenth of the idle timeout
  (between 1 s and 60 s). Two independent knobs admit a config where the sweep is slower than
  the timeout, and then the sweep interval silently becomes the timeout — a session set to
  expire in five minutes living for an hour, with nothing to read that says why.

  `legacy_sse_enabled = false` and `enabled = false` *unmount* their routes rather than refusing
  them, the same way `admin_enabled` withholds the admin API: a route that is absent has nothing
  to probe and no guard to misconfigure. Both are on by default, so an upgrade strands nobody.
  If you are reaching for the legacy transport to get longer sessions, don't: it never idles
  out, but it ties the session to one TCP connection and forgets it the instant that connection
  drops — no grace period at all, where a Streamable HTTP session survives the reconnect. For a
  client that pauses and comes back, that is the worse trade.

- **`notifications/cancelled` stops work an agent has abandoned.** The notification was listed as
  a supported method and did nothing with it: an agent that gave up on a tool call — a human
  cancelling mid-task, a client tearing down a turn — had its search run to completion anyway,
  spending a read-pool thread on an answer nobody would read. A session now tracks its in-flight
  requests by JSON-RPC id, and the notification stops the one it names.

  Accepted on both transports, though only the legacy HTTP+SSE one has anything to stop: a
  Streamable HTTP request is answered inline on its own POST, so its work is already tied to the
  connection and a client that goes away drops it. The notification is acknowledged there rather
  than refused, because a compliant client should not get an error for following the spec.

  A request without an id is a notification, which nothing can refer to and so nothing can
  cancel; those run to completion as they always did.

- **`[security.limits] max_federated_indexes`** — the most indexes one `search_across_indexes`
  may name, previously fixed at 20. It sits beside `max_search_limit` because it is the same
  kind of bound, metered against the same subject: each name is a full scatter-gather across
  that index's shards, so the argument is a multiplier on what one call costs, which is why the
  rate limiter already charges a federated search per index named rather than per call.
  Advertised as the tool's `maxItems` and enforced by the dispatcher, so a schema-driven client
  never builds a call that will be refused, and it also caps what one call may be *charged* —
  otherwise a node that narrowed its fan-out would still bill twenty. `0` is refused at load.
- **Health reports a node whose data path has stopped serving.** `/_cluster/health` reported the
  cluster's view of itself and nothing about whether this node could still do work, so a shard
  that had stopped taking writes — or a read pool with every thread stuck — still answered
  `green` while an orchestrator kept routing to it. Three local conditions now force `red`,
  whatever the cluster status says:

  - a **writer thread that has exited**, which it records as it stops;
  - a **writer alive but wedged**, stamped by a per-writer heartbeat and read as stuck once it has
    been mid-batch for sixty seconds — the case an exit count can never catch, because the thread
    never returns to report itself;
  - a **read pool that is wedged**: every thread in flight, and no read having *finished* for
    sixty seconds. Completion is the edge that gets stamped, and only completion: a pool with
    every thread stuck starts nothing, so a start edge cannot distinguish a wedge from a burst
    it is working through.

  The identified body also gains `read_pool_in_flight` and `read_pool_capacity`. Saturation is a
  gauge and deliberately never colours the status — a pool draining a burst is doing its job, and
  only a pool that has stopped making progress is a fault. The whole verdict is a handful of
  atomic loads against a monotonic origin shared by every writer and the reader: it touches no
  actor and no work path, so the check cannot queue behind the thing it reports on, and a
  wall-clock step can neither fake a stall nor mask one.

### Fixed

- **A burst of reads after a quiet spell no longer reports the node as wedged.** The read-pool
  wedge check stamped its progress tick on completions only, so on a node that had served no read
  for a minute that tick was however old the last one was — and the next burst to fill every
  blocking thread was read as a stall on the spot, forcing `/_cluster/health` to `red` until the
  first read landed. That is the status a load balancer reads and an orchestrator drains a node
  on, and `read_threads` defaults to `max(2, cores / 2)`, so on a small node a single fanned-out
  search is enough to saturate the pool and trip it.

  A read *beginning* counts as progress again. That cannot hide a real wedge, which is what makes
  it safe rather than merely lenient: the bracket is taken inside the closure, on the pool thread,
  once the closure has begun executing, and the capacity it is compared against is the pool's
  `max_blocking_threads` — so a start edge can only land while a thread is free, and a pool whose
  every thread is stuck starts nothing. The reasoning is now recorded on the type, because it is
  the step that was got wrong. A test drives a burst arriving after an hour of quiet and asserts
  both halves: not wedged when the work has just started, still wedged once that same work has
  been stuck for the threshold.

- **A WAL tail is no longer stranded by a failure after the commit.** `commit_index` reset the
  operations counter as its first post-commit step, before the checkpoint that records the durable
  sequence and drops the WAL entries it covers. Anything failing in between — the reader refresh,
  the budget recalculation, the checkpoint's own redb transaction — left the counter at zero with
  the WAL untruncated, and zero pending operations is exactly what makes the *next* commit skip
  truncation. The entries then sat in the log until the process restarted and replayed them: not a
  correctness loss, since replay is what the log is for, but an unbounded log and a slower start,
  arrived at by a path that reported success. The reset now happens only once the checkpoint is
  durable, so a post-commit failure leaves the counter high and the next commit retries the
  checkpoint.

- **The cluster PSK no longer leaks through `Debug`.** `ClusterPsk` and `ApiKey` redact themselves,
  but `ClusterConfig` derived `Debug` and printed the field it holds — so any `debug!("{:?}",
  config)` on the config, or on the `CameoDbConfig` containing it, wrote the shared secret to the
  log. `ClusterConfig` now hand-implements `Debug` and prints `<redacted>` for a PSK that is set,
  leaving `Serialize` untouched so nothing that legitimately round-trips the config is affected. A
  test asserts the secret appears in neither struct's `Debug` output.

- **A busy node no longer fails its own health probe.** The identified `/_cluster/health` body asks
  the orchestrator for its shard count, identity and index list, and those asks queue behind real
  work — so on a node under load the health request could wait on the very saturation it exists to
  report, and a probe with a timeout of its own would record a node as *down* that was merely busy.
  Each ask is now bounded at five seconds and falls back to a safe default. The concurrency-limit
  exemption that keeps a node at `max_concurrent_requests` answering its own health probe also
  stopped mattering the moment a probe was configured with a trailing slash — it matched the path
  exactly — so `/_cluster/health/` was queued with ordinary traffic and starved out by exactly the
  load it needed to report. It is matched with any number of trailing slashes now. The anonymous
  status was always a handful of atomic loads and is unchanged; this is the expanded body catching
  up to it.

- **The startup banner lists the endpoints the node actually mounted.** It printed the full route
  table unconditionally, so a node with `admin_enabled = false`, `[mcp] enabled = false` or
  `legacy_sse_enabled = false` advertised `/_admin/*`, `/mcp` and `/mcp/sse` on the operator's
  first screen of output — routes that answer `404`. Each group is now printed only when it is
  mounted, with a line naming what is disabled instead, so the banner and the router agree.

- **The legacy MCP SSE transport answers again.** Every `POST /mcp/messages` was accepted with a
  202 and then never answered: the client's stream carried keep-alives and nothing else, until it
  gave up. The transport processes a message on a spawned task because it has to answer 202 before
  the work is done and push the result down the SSE stream afterwards — and that task had been
  given an abort guard living in the POST's response extensions, on the reasoning that a client
  disconnecting before the 202 lands should not leave work running. But hyper drops that response
  as soon as it has *written* the 202, success included, so the guard cancelled the work a few
  microseconds after it started. Never on the error path, always on the happy one.

  A request's lifetime belongs to its **session**, which is where the answer is going, and it now
  hangs there: the in-flight registry cancels what it still holds when the session is swept,
  terminated or evicted, and the task holds only a weak reference back, so a running request no
  longer keeps alive the registry whose disappearance is meant to stop it. A POST being done with
  a request means nothing about whether anyone is still waiting for it.

  Registration also moved to *before* the task is spawned, which closed a leak the old order
  carried: a request that finished first had its guard remove an entry that did not exist yet,
  and the insertion that followed was one nothing would ever take out — a stale entry per such
  request, held until the session ended. The registry keys a `CancellationToken` rather than a
  task's `AbortHandle` precisely because a token can be minted before the work it cancels exists,
  which is what makes that order possible; `start_request` hands back the token and the guard
  together, so the two cannot be sequenced wrongly by a caller.

  Three tests asserted the legacy endpoint was mounted and returned `text/event-stream`, which is
  why a full green suite reported a transport that answered nothing — *mounted* and *working* are
  two claims and only the first was being made. `a_legacy_sse_request_is_answered_on_the_stream`
  now makes the second, by reading the reply off the stream; it fails against the broken code.

- **A panic no longer takes the node down.** The release profile built with `panic = "abort"`, so
  a panic anywhere — one malformed request reaching a corner of tantivy or redb — ended the
  process and every shard on it. The profile now unwinds, and four boundaries catch what unwinds:

  - **A read** runs as a blocking closure on the read pool, whose join already mapped a failure to
    an error, so a panicking search fails that one request and the pool serves the next.
  - **A write, commit or delete** on a writer thread runs through a per-command guard that drops
    that index's writer — the next write rebuilds it, exactly as an eviction does — and answers
    `503`, retriable, because a panicked write cannot trust what it touched. The thread goes on
    serving every other index.
  - **A handler panic** is caught by a layer just inside the trace layer and outside every other
    one, so a panic in auth, the concurrency guard or a body limit is answered with the same
    masked `{"error": "Internal server error"}` any server fault gets, rather than unwinding out
    of the task and resetting the connection. Nothing from the panic message reaches the wire.
  - **A warm** is best-effort and now stays that way: a panic warming one index is logged and the
    re-warm loop continues, instead of ending warming for the whole shard and leaving every later
    commit unwarmed and every query paying cold-start latency.

  Binary size grows about 4.5 MB, which is what the unwinding tables cost. The blast radius is
  worth more than the bytes.

  A smoke test drives a real panic over HTTP into the read pool, the request handler, the
  per-command write guard and the writer thread itself, against the built **release** binary —
  the only way to prove the shipped profile unwinds, since `cargo test` builds a profile that
  always does. It runs with the rest of the suite rather than behind `#[ignore]`, because a proof
  nobody runs is not one: the cost is that `cargo test` now compiles a release binary once, and
  `PANIC_SMOKE_PROFILE=dev` trades that proof for a faster build while iterating.

  That binary is built into **`target/panic-smoke/`** rather than the ordinary target directory,
  which matters for the release process rather than for the test. The default location is
  `target/release/cameodb` — the exact path `scripts/validate/lib.sh` picks up with no rebuild of
  its own, and the one `scripts/release/build.sh` copies into `dist/`. Running `cargo test`
  between the build and the validation steps therefore replaced the release artifact with a
  fault-injection build, and the whole suite would have passed against it and recorded the pass:
  a validation of a binary carrying an unauthenticated `/__fault/panic` route that nobody was
  going to ship. Separate directories also stop the two invalidating each other's cache, since
  they differ by a feature flag.

  `scripts/validate/all.sh` now refuses such a binary before any suite runs, so the guarantee
  does not rest on the test's build flags staying correct: it catches a hand-run
  `cargo build --release --features fault-injection` and a `CAMEODB_BIN` pointed at one just the
  same. **`cameodb --version` reports `+fault-injection` under the feature**, and the check reads
  that — a declaration the binary makes about itself rather than something inferred from it. It is
  also the answer to "what am I actually holding?" for anyone who ends up with a stray build.

  Grepping the binary for its compiled-in seams was the obvious approach and does not work, which
  is recorded where the check lives so it is not tried again. The `/__fault/panic` route path is
  in *every* binary, because `ROUTES` in `authz.rs` classifies the route whether or not it is
  mounted — a check on that refuses every release build. The trap constants are in *neither*:
  they are only ever compared against, so at `opt-level = 3` with LTO the comparison is inlined
  to immediates and no literal survives in `.rodata` — a check on those never fires at all, in
  the fault build included. A test asserts the version marker in both directions, present under
  the feature and absent without it, so neither failure can return silently.

  `scripts/release/build.sh` refuses one too, which closes a hole the marker made visible. It
  validated the hand-copied `windows/cameodb.exe` by checking that its reported version
  *contains* the release version — and `cameodb 0.3.4 +fault-injection` contains `0.3.4`, so such
  a build would have been accepted, signed and published. Windows is the one artifact that
  arrives pre-built from another machine, and therefore the only one a stray `cargo test` over
  there could have replaced; the mac and linux binaries are built by that script with the feature
  off, and the mac one is now checked anyway, for the edit that changes how it is built. Nothing
  after the build stage is affected: `sign.sh`, `sbom.sh` and `publish.sh` read `dist/` rather
  than `target/`, and take the version from the manifests rather than from a binary.

- **A crashed writer thread is replaced instead of leaving the shard unable to write.** A panic
  that escaped the per-command guard ended the thread, and the shard took no further writes until
  the process restarted. Each writer now has a monitor that owns its handle and parks in `join` at
  no cost until it exits: a clean exit stops the monitor, a crash rebuilds the writer over the
  same store and keeps supervising, so the shard heals itself and health returns to green with no
  restart. The command sender lives in a shared slot the monitor swaps on relaunch, so every clone
  of the actor sees the replacement at once; a write racing the brief relaunch window fails
  retriably, as a closed channel always did.

  A writer wedged but alive is out of scope — Rust has no safe way to kill a running thread — and
  stays surfaced red by the heartbeat above.

- **A query containing untokenizable whitespace no longer grows memory without bound.** The
  lenient set parser advances over inter-element space with an ASCII-only match and takes anything
  that is not `char::is_whitespace()` as a term character. A non-breaking space, a form feed or an
  ideographic space is neither, so an unterminated set such as `IN[\u{a0}` consumed nothing: the
  element loop spun, appending an error each turn until the process was out of memory — and that
  reached the parser straight from a request body.

  Every parser is now built through one path that first folds each such character to the plain
  space it stands for, so search, count and validation are covered by the single fold. Inside a
  quoted phrase it merges tokens the default tokenizer already splits on, so a search returns what
  it did before. A generated and a hand-written corpus of these shapes now drive the parsers in
  `query_panic_safety_test`, which grew memory without bound partway through the generated run
  before the fold.

- **A replayed WAL tail is committed before recovery reports the shard queryable.** Replay left
  the recovered entries in the Tantivy writer's buffer and seeded the operation counter for a
  later flush — but both flush triggers are write-driven, so an index taking no writes after
  recovery kept its tail buffered and out of content search until unrelated traffic arrived. The
  log meanwhile reported the shard queryable while those documents were only in the buffer.
  Recovery now sends a commit for each recovered index and logs phase 1 complete only after they
  land. The commits run on the writer thread, serialized against writes already queued, and
  truncate the WAL so the next start has nothing to replay.

- **Deleting an index no longer lets a racing write recreate it untyped.** A write resolves its
  schema before it reaches the writer thread. With the schema row *removed* on delete, a deletion
  landing in that gap left the write to type the index from its own document — every discovered
  field non-indexed, in a column only a reindex can change. A deletion is now recorded rather than
  removed: the row is rewritten as dropped, its fields cleared and its version raised. Existence
  checks, listings and stats read a dropped row as absent and a write against one is refused with
  `IndexNotFound`; the next write to that name samples afresh, and the schema cache orders by
  version so a write that resolved against the dropped schema cannot install it back over the
  deletion.

- **Recreating a deleted index warms it again.** Deleting an index left its warmed-generation and
  warmup-state entries keyed by the deleted name. Warming is invalidated by generation equality,
  and a deleted name's next reader numbers generations from zero — so the stale entry matched the
  recreated index's first generation and warming was skipped: `segments_warmed` 0, state `Warm`,
  and every segment cache cold until a later commit advanced past the stale value. Both entries
  are now dropped with the rest of the index's caches, and a name that holds no data reads as not
  warm.

- **A client holding its MCP listening stream open no longer has its session swept.** The
  Streamable HTTP `GET /mcp` stream registered nothing with the session registry, so the
  sweeper could only see the time since the last POST. A client that opened its listening
  channel and then paused — which is what an agent waiting on a human does — was read as idle
  and had its session taken while the server was still writing keep-alives to the socket it was
  reading. Its next tool call was answered `404`.

  The legacy transport never had this problem: a session with a live push channel is kept
  regardless of how long its client is quiet. That exemption now covers both transports, on the
  same reasoning — a connection the server is holding open says more about whether the client
  is there than the time since its last request does. Closing the stream returns the session to
  the ordinary idle timeout rather than ending it, which is the difference from a legacy SSE
  session and the reason a client whose stream was cut can still resume on its next POST.

- **The packaged systemd unit stopped the node it was documented to let start.** The unit gates
  `ExecStart` on `ExecStartPre=cameodb check-config`, and this release made that check fail a
  network-reachable node with authentication off — deliberately, with "the node itself will
  still start in this state" in the failure text and in three documents. It did not: the DEB and
  RPM install a config in exactly that state, so on an existing `internal` deployment the
  pre-flight exited 1 and systemd never ran `ExecStart`. The upgrade stopped a working node over
  a value nobody wrote, which is the outcome the split between tool and boot existed to prevent.

  The unit now passes `--allow-unauthenticated` on that line. Everything else the check fails —
  `external` without TLS, a cluster with no PSK, a config that contradicts its declared
  `profile` — still stops the start before the port opens, and enabling authentication makes the
  flag a no-op rather than something to remember to remove. Drop it from a drop-in override
  (`sudo systemctl edit cameodb`) if you want a host to refuse to run an open node at all.

  Neither file was wrong on its own, which is why review did not catch it, so
  `scripts/validate/posture.sh` now runs one against the other: it reads the `ExecStartPre` line
  out of the shipped unit and requires those exact flags to pass the shipped config.

  If a node is already stuck in this state, `systemctl edit cameodb` and override
  `ExecStartPre` with the flag appended (an empty `ExecStartPre=` first, to clear the packaged
  one), or enable `[security]` — which is the better answer for a node that is genuinely
  reachable off-box.

- **`docker-push.sh --no-push` rehearses the push on both platforms.** It built `linux/amd64`
  alone, so the rehearsal said nothing about the architecture it skipped: an aarch64-only break
  would compile for the first time during the real `--push`, after the amd64 manifest had already
  been uploaded. On an arm64 host it was also the emulated architecture that got checked and the
  native one that did not. It now builds `${PLATFORMS}` — the same variable the push path reads,
  so the two cannot drift apart again.

  Keeping a runnable local image took some care, because a manifest list only fits in the local
  image store when the containerd snapshotter is enabled; the classic store rejects it with
  `docker exporter does not currently support exporting manifest lists`. Where it fits, one
  `--load` build both verifies and loads. Where it does not, the verification exports
  `type=cacheonly` and the host architecture is re-exported in a second pass — an export off warm
  cache, not a second compile.

  Three documents described this path as single-platform, and `docker/README.md` told the reader
  to test with `docker run --rm cameodb:latest`, which never matched the `goranc/cameodb:latest`
  the script tags.

- **The documented streaming-write response named two fields the server does not emit.**
  `docs/API_REFERENCE.md` gave `POST /api/{index}/document/stream` as `took_ms` and
  `items_received`, and omitted `status`, `lines_received` and `batches` — so a client written
  against the page would have broken on fields it never receives and missed the three that carry
  the result. `_bulk` was documented with `took_ms` for what is `duration_ms`. Both are corrected
  against a live node, and the stream entry now describes what it means for a bad line to be
  reported rather than fatal, including the two cases that are still a `400`.

  The posture suite had drifted the same way and in the more confusing direction: its
  `oversized single record on /document/stream` check still asserted the `413` that path answered
  before a bad line became a reason instead of a status, so the suite failed against correct
  behaviour and accused the product. It asserts the response body now — `items_written` and the
  reason naming the line — which is also what the original check was for, since a `200` that
  quietly *wrote* an oversized record would satisfy a status check.

### Performance

- **A bulk write no longer copies its batch to validate it.** `parallel_validate_schema` took the
  batch by reference and called `docs.to_vec()` to get the `'static` that `spawn_blocking` needs —
  a second copy of the whole request body, allocated and dropped per bulk write, to run read-only
  checks over it. It takes the batch by value now and hands it back beside the verdicts, which
  costs a `Vec` of pointers and copies nothing. `apply_batch` likewise builds its Tantivy
  documents *before* it opens the redb write transaction: shadow filtering, the stored-body
  serialisation and the `add_json_value_to_doc` pass all read the batch and the schema and touch
  no table, so none of them needed to hold the write lock. The transaction is now the two inserts
  and the bookkeeping that depends on what they displaced.

  **Honest about what that buys: nothing measurable, and that was predicted rather than
  discovered.** Three binaries built from the same tree — neither half, the first, both — run
  interleaved, 3 repeats of a 500-document bulk load at each durability setting:

  | | both halves | first half | neither |
  |---|---|---|---|
  | `wal_sync = true` | 12,147 docs/s | 12,134 | 12,255 |
  | `wal_sync = false` | 15,304 | 15,470 | 15,162 |

  Everything inside 1–2%, with overlapping ranges. The clone is why: copying a 400-document,
  1.77 MB batch measures **133 µs** against ~47 ms of batch service time — 0.3%, under the noise
  floor. The transaction half measures as nothing *here* for a narrower reason — the bench settles
  its schema during seeding, so nothing else opens a write transaction while it runs, and the
  contention that exists is `persist_schema_to_stores` during evolution and creation, which a
  steady-state bench does not exercise.

  So the reason to have done it is that the work was unconditional and unnecessary. What is left
  after the null result is worth naming: a second copy of the request body no longer held live
  across validation, the filtered body dropped once its bytes and its document exist rather than
  surviving the transaction, and a refused value that fails before any table is opened instead of
  by dropping a transaction that had already staged rows. That last is a change in *when*, not in
  *what*, and nothing pinned it — `batch_refusal_test` now does, asserting that one bad value
  writes none of its batch and leaves the index usable. It passes against the pre-change code too,
  which is what makes it evidence the restructure preserved the guarantee rather than evidence the
  new code agrees with itself.

## [0.3.3] - 2026-09-02

### Added

- **A schema carries a version and a thumbprint, and `GET /api/{index}/_config` reports both.**
  Neither existed as anything an operator could read. `version` was set to 1 at construction and
  never incremented, so a schema edited a dozen times still called itself version 1; the
  fingerprint hashed field *names* alone, which is blind to the one disagreement a cluster most
  needs to see — `{amount: f64, label: text}` and `{amount: i64, label: i64}` hashed identically.

  ```json
  { "name": "books", "version": 3, "thumbprint": "f69a0b9e2146f661", "field_count": 3, "fields": [...] }
  ```

  `version` advances on every local edit — a `PUT /_config`, a field a write adds, a flag
  `PATCH /_schema` flips — through one `mark_modified` that moves it together with `updated_at`.
  It is monotonic and not a count of requests: one request touching three fields may advance it
  three times, so compare versions for order and never for how much happened. A `PUT /_config`
  assigns it server-side rather than taking the caller's, because a caller who could set it could
  name 999 on a first `PUT` and win every later change on any node.

  `thumbprint` hashes everything that decides how the index behaves — types, `indexed`, `stored`,
  the resolved `fast`, the shadow flag, tokenizer, record option, both descriptions and
  `routing_field_name`, which earns its place more than any type does, since two nodes disagreeing
  about it route the same document to different shards. It hashes the **resolved** schema, so a
  node holding only a declaration and a node that has built the index agree: an omitted tokenizer
  and the default it fills in are the same schema, and were previously two permanently different
  hashes.

  Between them these make divergence answerable from outside the process, which it was not before:
  compare the two values per node — same/same is agreement, a differing `version` is a change in
  flight, and one `version` with two thumbprints is a split that needs a reindex.

- **Record deletion.** CameoDB could delete an index and never a document. Two endpoints, both
  needing `write` — a key that can write can already overwrite any document with anything, so
  withholding removal protects nothing:

  ```
  DELETE /api/{index}/document?id=<id>[&routing_key=<key>]
  POST   /api/{index}/_bulk/delete          body: ["b1", {"id": "b2", "routing_key": "acme"}]
  ```

  The single delete answers what a write answers, one word apart: the id, `"result": "deleted"`,
  the sequence it took and the shard that served it. The bulk one answers as `_bulk` does, and
  takes either entry shape — a list of bare ids is what almost every caller has, and making them
  wrap each one in an object to say nothing extra is a worse API than accepting both.

  The id travels in the query rather than in a path segment, and both alternatives were rejected
  on their merits. `DELETE /api/{index}/document/{id}` would need a second placeholder in the
  matcher that classifies every request for authorization, and an id is an arbitrary string:
  authorization reads the raw path while the handler reads the decoded one, so an id containing
  `%2F` is two different documents to the two of them. A body on `DELETE` is what proxies drop.
  Deleting an index already carries its parameters in the query.

  Almost none of this is new machinery. `WalOp::Delete` has always existed and both storage write
  paths have always handled it, so a delete is coalesced into the same transaction as the writes
  that arrive with it, counts toward the same commit threshold, and recovers through the same WAL
  replay. It is also the first operation the engine can always serve: carrying no document, it
  cannot present a field the schema does not know, so there is no schema-evolution path to defer
  to the actor.

  **Deleting is idempotent.** An id the index does not hold is answered as `deleted`, the same way
  writing over an existing document is answered as `created`. A missing *index* is a 404, and the
  delete creates nothing on its way to saying so.

  **Visibility has two tiers, because two engines answer.** An `id:VALUE` lookup is served from the
  key-value store, so a delete is visible there immediately; a content query is served by the
  search index, where the removal lands at the next commit — the idle timeout, sooner under load,
  or at once through the admin commit endpoint. Until then the document is counted in `total_hits`
  but absent from `hits`, which is the honest reading of a mid-flight delete: reducing the count
  instead would break the arithmetic that pages through results.

  **Routing.** On a normal index, and on one with a shadow key such as `sha1`, the id routes the
  delete on its own. On an index that routes by some other field — a tenant, a customer — the id
  does not say which shard holds the row, so the delete must carry the same `routing_key` the
  write used, and without it the request is refused with a `400` naming the field. Fanning a
  keyless delete out to every shard would be correct and is deliberately not done: it costs
  shards × nodes writer transactions to remove one row, and the router already refuses to
  broadcast a write. Deleting by query is not available; the ids have to be named.

- **`CameoClient::delete_document` and `CameoClient::delete_documents`**, and `delete <index>
  --id <ID[,ID…]>` in the CLI and the REPL, with `--ids-file <PATH>` for a longer list and
  `--routing-key <KEY>` for a custom-routing index. One `--id` may name several ids
  comma-separated, and the flag also repeats: `--id b1,b2` and `--id b1 --id b2` are the same
  request, and they compose. A file line is one id taken whole rather than a list, which is what
  keeps an id containing a comma nameable at all.

  `delete <index>` naming no documents still deletes the index, which is what it has always
  meant. The direction that had to be made impossible is the other one, so *naming* ids and
  yielding none — an empty ids file, `--id ,`, `--id ""` — is refused rather than falling through
  to deleting the index. The command line and the REPL share the one function that decides this,
  so the comma rule and the refusal cannot drift apart; the REPL gained `--ids-file` on the way,
  which it had not had. `delete <index>` with no ids named still deletes the index,
  which is what it has always meant; the mistake that had to be impossible is the other
  direction, so an ids file that yields no ids is an error rather than a fall-through.

### Changed

- **A node asks the cluster before inventing a schema for an index.** Three nodes held three
  different schemas for one index and nothing reconciled them. Whichever node received
  `PUT /_config` kept the declaration; every other node typed the same index from the first
  document that reached it, because a write to an index with no schema builds one by sampling. A
  tantivy column is built once, so the types then diverged for good. The cost was not theoretical:
  31 documents valid against the declared schema, written through one node, came back **18
  accepted and 13 refused**, decided by which node owned the shard.

  "This index is new" now means *no schema exists anywhere I can see*, rather than *none here*,
  and only that licenses sampling. A peer's declaration is adopted verbatim — version included,
  since the node is applying an agreed schema rather than making a change. Two candidates are
  settled by `preferred_schema`: newer version wins, ties to the lower thumbprint, which is pure
  and symmetric, so every node reaches the same verdict with no communication.

  **A clustered node that is not whole refuses to create an index**, answering `503`. "Nobody
  holds one" and "I could not ask" are different answers and only the first is a licence to
  sample, so the check requires every configured member to be connected — a node that boots alone
  would otherwise satisfy "asked every known peer" by asking nobody, which is the case that
  produced the divergence. The scope is narrow: an index any node already holds is unaffected,
  because the schema is read from disk before the question is asked. What it costs is that a bulk
  import discovering a *new* index during an outage is refused until the cluster is whole, where
  it previously succeeded and diverged silently. Retrying once every node is connected finishes
  the job.

  Standalone never asks. `[network.cluster] enabled = false` is static configuration, and it is
  read before any coordinator hop.

- **`cameodb check-config` fails a network-reachable node with no authentication.** `[security]
  enabled` defaults to `false`, and on the `internal` profile that was a warning the check exited
  0 on — so `Result: OK (3 warnings)` was the same answer for a locked-down node and one whose
  every route, `/_admin/*` included, was open to anyone who could reach the port. Every other
  warning is a risk an operator may reasonably accept for the profile they declared; this one is
  reached by *omitting* a setting rather than writing one, so it can be true of a config nobody
  read.

  **The node still starts, and that is deliberate.** A config in this state was valid in 0.3.2,
  and refusing to boot would stop a working deployment over a value nobody ever wrote — not
  something a patch release should do. Whether a config is *fit to deploy* is a different
  question from whether a node may run, and it is the one a deploy step asks. So the tool fails
  and the node warns.

  The acceptance lives on the invocation rather than in the file:

  ```bash
  cameodb check-config -c /etc/cameodb/cameodb.toml --allow-unauthenticated
  ```

  **No new configuration setting**, on purpose. `[node] profile` is already the operator's
  explicit statement of reach — it cannot be inferred for a non-loopback bind, so a node with
  neither refuses to start — and a second setting restating it would be one more thing to get
  wrong, plus a value whose absence could stop a node booting after an upgrade. The bind decides,
  not the label: `internal` over a loopback bind has overstated its reach rather than exposed
  anything, and neither warns nor fails.

  The `/_admin/*` posture line was also wrong in the opposite direction: with authentication on
  but no key holding `node-admin`, it reported the endpoints as "unauthenticated" when `authz`
  requires that capability on every one of them, so they were reachable by nobody rather than by
  everybody. It now names the missing capability.

- **The two shipped configs no longer over-commit memory.** `cameodb.example.toml` and the config
  the DEB and RPM install to `/etc/cameodb/cameodb.toml` both carried
  `max_concurrent_requests = 128` against a 128 MB body ceiling and a 4 GB budget — 16 GB of
  possible in-flight request data, which this release's own `limits` rule reports. Both are 32
  now, the value the docker config was already corrected to, making the product exactly the
  budget.

- **The size and memory ceilings live together, under `[limits]`.** `max_record_size_mb` was a
  bare top-level key — it had no section because no subsystem owns it: it is the source of truth
  the HTTP body ceiling, the inter-node message size, the request timeout and the largest MCP
  response all derive from. The three values that override one of those derivations were filed
  with whichever subsystem enforced them, so setting a size meant knowing which of four places
  to look in.

  ```toml
  [limits]
  max_record_size_mb = 64      # was top level
  max_body_size_mb = 0         # was network.http.max_body_size_mb
  total_memory_limit_mb = 2048 # was search.total_memory_limit_mb
  # max_response_bytes         # was security.limits.max_response_bytes
  ```

  `[security.limits]` stays where it is and keeps `max_search_limit`: it bounds what one caller
  may ask of the node, where `[limits]` bounds what the node can do at all. `total_memory_limit_mb`
  moves because it is the node's budget rather than a search setting — startup already weighs it
  against `max_body_size_mb × max_concurrent_requests`, which is now one section's arithmetic
  instead of three.

  **The old spellings still work, until 0.4.0.** A file written for an earlier build starts
  unchanged and resolves to the same ceilings — nothing is quietly reverted to a default, which
  matters most for `max_record_size_mb`, where the alternative is a node that starts and then
  refuses the writes it was configured for. Each one warns where it went:

  ```
  WARN cameodb.toml: max_record_size_mb has moved to limits.max_record_size_mb; applying 420.
       Move it before 0.4.0, when the old spelling goes.
  ```

  `[limits]` wins where it names the setting itself. Unknown keys inside `[limits]` are still
  refused outright, so a typo cannot leave a ceiling silently at its default, and
  `[security.limits]` keeps the same strictness it has always had.

  `cameodb check-config` now prints what each limit resolved to, since most of them are derived
  rather than written:

  ```
  Limits: record 420MB, HTTP body 512MB, remote msg 525MB, MCP response 16MB, timeout 90s, memory budget 96000MB
  ```

  `CAMEODB_MAX_RECORD_SIZE_MB`, `CAMEODB_MAX_BODY_SIZE_MB`, `CAMEODB_TOTAL_MEMORY_LIMIT_MB` and
  their `--flag` forms are unchanged.

- **The MCP query-syntax reference now describes the engine it documents.** It is a single source
  rendered into four surfaces — the `search_index` description, the answer `validate_query`
  returns, the per-field `query_hint` on `describe_index` and `list_indexes`, and the crate
  README — so an agent builds queries from it rather than from experiment, and a wrong entry is
  wrong in four places. An audit against the query path, then against a running node, found:

  - **`_seq` was documented as "present in every index and technically queryable"**, having been
    retired: a new index never declares it, every field listing filters the name, and a sort
    naming it is refused. The rule is deleted, not corrected — an agent never sees the field.
  - **Date literals were understated to two of about ten forms.** A datetime with no zone,
    `YYYY/MM/DD`, `YYYY.MM.DD`, `YYYYMMDD`, `YYYYMMDDHHMM`, `YYYYMMDDHHMMSS`, Unix epoch
    seconds, a bare month and a bare year all parse, and all work in a range, a comparison and an
    `IN` set. Two rules came out of probing rather than reading: a bare date is an **exact
    instant**, so `created:2024-06-15` means midnight and matches nothing unless a document sits
    on that second — a day is a range — and a literal containing a space **must be quoted**, or
    the value ends at the space and `12:00:00` is read as a new clause. A literal outside the
    representable range is clamped rather than refused.
  - **An unsortable field is a refusal, not a degraded result.** The rules said such a field
    "needs a fast column to be sorted at all"; the request actually fails with `cannot sort by
    'FIELD'` and the reason, before any shard runs. Boolean, ip, json and facet are the types
    this catches in practice.
  - **A shadow field can be sorted**, approximately, ordering by the identifier it stands for and
    reporting `_approximate_sort` under the name the hits carry it by. The shadow rule covered
    querying and projection and was silent on the third thing the field is for.
  - **`limit 0` — count-only, and the cheapest way to ask how many documents match** — was
    documented only in a hand-written schema string, so it was missing from the reference and the
    README.
  - Two caveats gained the behaviour they were thinner than: a prefix the analyzer cannot reduce
    to one term is matched as that term exactly and reported, and a facet path ends at the first
    space.

- **A bulk write no longer stores documents that failed validation.** It collected the validation
  errors, logged that it would continue with the valid documents, and then did neither: nothing
  was dropped, so an invalid document was written exactly as if it had passed, and nothing was
  reported, so the response counted it among the successes. A single write refused the same
  document outright, which made the rule a property of which endpoint the caller used rather than
  of the index.

  The validation summary now carries each failure's position in the batch, the rejected rows are
  left unwritten, and their reasons reach the caller in the response's `errors` — so
  `items_received` minus `items_written` is accounted for. Rejecting the whole batch was the other
  defensible policy and is not this one's: a bulk write already reports partial success, and one
  unstorable row in an import is no reason to discard the rows around it.

  **This changes what an existing pipeline sees.** A caller that was writing documents which fail
  schema validation — a value the declared type cannot hold, a shadow field disagreeing with the
  identifier, a body `id` contradicting the key it was written under — will see `items_written`
  fall and `errors` appear where neither did before. Those documents were being stored wrong, and
  the count that called them written was the thing that was false.

  Dropping the rows also exposed how much of what failed should never have failed: a body that
  does not repeat its `id`, a list under a numeric or date field, and an explicit null are all
  valid. See **Fixed**.

- **A document whose shadow field disagrees with its identifier is refused.** A shadow field is
  the document key under the source's own name and nothing holds a second copy of the value: the
  write path strips the field out of the stored body and the read path writes the key back under
  it. That round trip returns what was written only while the two agree, so a document saying
  otherwise had the value it carried silently and unrecoverably discarded —
  `{"id": "AAA", "md5": "BBB"}` came back as `md5: "AAA"`, and `md5:BBB` matched nothing while
  `md5:AAA` matched. Both write paths now refuse it, naming the field and both values.

  The value is held against the identifier the write arrived with rather than one read out of the
  document body, so the rule applies whether or not the body repeats `id`. Reading it from the
  body left the check with nothing to compare on every document written in the shape the API
  documents — which is the one shape a bulk loader sends, so the case the check exists for was
  the case it did not cover.

  The rest of the design already rested on this invariant: `document_key_field` picks any one
  shadow name to read the key back under and reconstruction writes the key under every one, both
  defensible only if all of them mean the key. The bundled importer checks it before promoting a
  column to shadow; this is the same rule for a write arriving by any other route. A document may
  still omit the shadow field entirely, which is the ordinary shape of a rewritten document.

- **A body whose `id` disagrees with the key it was written under is refused.** The identifier
  travels beside the body — `{"id": "...", "doc": {...}}` — and a body repeating it is the older
  shape, valid only while the two agree. When they disagreed the stored body kept its own `id` and
  the read path preferred it, so the document answered to the key it was stored under and reported
  a different one to whoever found it; on a single write the body's value silently became the key,
  contradicting the id the response reported. The refusal names both values.

### Fixed

- **A first bulk write into a new index lost most of its documents on a healthy cluster.** The
  schema gate this release adds runs inside the orchestrator's message handler, and a fan-out
  asked its peers for a schema *through the very mailbox those peers were using to run the
  forwarded writes* — each of which was asking back. Three nodes waited on each other until the
  five-second peer-lookup timeout broke the circle, and every document whose forward fell inside
  that window was refused.

  | | before | after |
  |---|---|---|
  | 46 documents, new index, spread across shards | **15 written, 31 refused, 5.02s** | 46 written, 0 refused, 1.72s |
  | the same 46 under one `routing_key` | 46 written, 0.03s | unchanged |
  | retrying the failed batch | 18 of 46, then 18 again — it never converged | n/a |

  How many survived depended on which forwards won the race: 14 to 20 of 46 across six runs,
  every one of them taking a whole five-second window.

  A forwarded write now **carries what it was validated against**, so the node receiving a share
  neither asks the cluster nor samples its own. That is what the gate was arguing for in the first
  place: one schema decision per index, not one per node.

  **What travels is one bit, and no schema.** A forwarded write is a share of a decision another
  node already made, so the receiver never needs to be *told* what that decision was — it needs to
  know that inventing one is not its job, and then it can simply ask. `forwarded` already existed
  on a single write, so **a single write costs nothing extra at all**; a bulk share gained the same
  bit, about 18 bytes per shard-group. A receiver holding no schema for the index answers, and the
  forwarding node resends that one write with the schema attached — 5 times across 261 documents
  into five fresh indexes, in the verification run.

  Nothing speculative goes on the wire, which matters most where it is worst: on a single
  cross-node write, a schema is 602 bytes for three fields and 3,478 for twenty against a 49-byte
  document — 12× to 71× the payload, to answer a question the receiver almost always already
  knows.

  A node that already holds a schema ignores a body it is handed, because the adopt path is only
  reached when it holds none, and an *empty* schema is never sent, since adopting one would mark
  the index as already existing and record every field of the arriving document as unsearchable.
  A receiving node also never samples its own share: a subset of a batch holding no negative
  values types a field differently from the whole, so two nodes sampling their own shares could
  build two different indexes from one request with no bug anywhere.

  Only the whole-cluster case is affected. A single-node deployment never asked anyone, and a
  batch whose documents all route to one node never fanned out — which is why it took a
  46-document import across three nodes to see it.

  The refusal itself is unchanged: a clustered node that is not whole still answers `503` on a
  new index, now immediately rather than after a five-second wait, and the retry once every node
  is connected still finishes the job.


- **A paged search returned page 1 at every offset, on a clustered node.** The streaming fan-out
  matched the search and dropped the offset, and an unkeyed search on a clustered node routes
  `Broadcast` and lands there whenever `enable_streaming_search` is on — the default, and what the
  shipped docker config sets. Every offset returned the same ten documents, including offsets past
  the end of the result set, with a `200` and nothing to tell the caller. Standalone was never
  affected, which is why it stayed hidden: an unkeyed search there routes `Local` and reaches the
  real window.

  Two things were missing rather than one. The offset had to survive the match, and every source
  had to be asked for `offset + limit` rather than `limit` — a merge handed only `limit` per source
  has too little to page through, and a source that skipped its own offset would drop rows
  belonging on the page. The skip is still applied once, after the merge. Reading the page off an
  operation is now one function shared by both fan-outs, which had disagreed twice. The response
  reports `offset` beside `limit`, as the non-streaming path already did; without it a caller
  cannot tell a correct page from page 1 returned twice.

  Verified on a three-node cluster over 46 documents with streaming both on and off: five pages of
  ten tile the full order with no duplicates, `limit=5 offset=41` returns the last five, and an
  offset past the end returns nothing with `total_hits` still 46. The `offset + limit` ceiling
  still refuses a page too deep, so the widened fetch adds no exposure.

- **A search whose limit was below the match count could return the wrong documents.** The
  streaming fan-out's early-exit `break` sat *after* a result had already been handed over, so it
  threw that result away: one source's hits never entered the merge and its `total_hits` was never
  added. Measured on a three-node cluster over 46 documents, `total_hits` came back 29, 33 and 29
  on identical count-only queries, and a sorted top-5 returned `[46,45,44,43,42]` on three runs and
  `[45,44,43,40,38]` on two — the wrong five documents, silently, with `"failed": 0` in the stats.
  Every part of the guard was satisfied only when no work remained to skip, so it saved nothing.

  **`[search] enable_early_termination` is now accepted and inert.** That `break` was its only
  behavioural use in the workspace. There is no replacement: stopping a scatter-gather before every
  source has answered means a merged top-k that may not hold the top k, and a correct early exit
  needs a per-source bound on the best value it could still contribute, which nothing here
  computes.

- **A node just booted told its peers it held no schema for indexes it holds on disk.** The schema
  cache is filled lazily by the first operation to touch an index, and that cache was what a peer's
  "do you hold a schema" question read — so the gate above was open again after any restart.
  Declaring `n: u64` on one node, restarting it, and writing through another had the third node
  sample `n: i64` against the declaration, with nothing logged, because "nobody holds one" is
  silent by design. There is now one answer to "does this node hold a schema" — cache, then the
  store, `None` only when neither has it.

  Two more of the same mistake, found by checking every cached read whose answer escapes the
  process or gets written down: a cold node stamped `version = 1` over an existing v3, and since
  version is how the cluster orders two schemas, that node was behind for good rather than merely
  short an increment; and both search paths took an empty schema, making the shadow-field
  projection a no-op, so the first search after a boot dropped any field a shadow name refers to.

- **A peer's verdict survives the hop.** `OrchestratorError`'s wire form collapsed every variant to
  one, so nothing a peer decided survived: a document whose type its schema will never accept came
  back as `500` with the reason masked, and so did a schema the cluster could not agree on. Four
  call sites had each hand-written the same conversion, which is why they all had the same bug.
  Classification now lives in one place and is used twice — by the HTTP surface to pick a status,
  and by the wire form to carry a verdict home. Mixed versions degrade in both directions.

  A peer that *answered* is no longer retried: the second attempt reaches the same schema and the
  same verdict, the transport worked, and a malformed document no longer nudges cluster membership
  by triggering a redial. Every attempt failing to *reach* the owning node was also a `500`, which
  says this node is broken when this node is fine and a peer is missing — and discourages the one
  thing that fixes it. It is a `503`. Verified on the cluster: a type mismatch on a remote shard is
  eight of eight `400` carrying the reason, where every one was a masked `500`; a new index refused
  while degraded is ten of ten `503`, and all ten succeeded on retry.

- **Deleting an index removed it from whoever was asked, not from the cluster.** The existence check
  in front of the delete was node-local and bypassed routing, so it saw only the schemas the
  receiving node happened to hold: deleting through any other node answered `404`, the cluster-wide
  delete never ran, and the index stayed alive on every node that did hold it. Always wrong, and
  ordinary rather than rare now that a node holds a schema only if a document routed to it or it
  adopted one.

  The check asks the cluster, for names only — the old path walked every shard's statistics and
  every index's schema on every node to look up one name, and could not tell "no node holds this"
  from "one node did not answer", reading the second as the first. A name no node has is a `404`
  that says which question it answered; anything else is a delete that no-ops where the index is
  absent. Verified on the cluster: ten indexes spread across two nodes, every one deleted through a
  third node that held none of them.

- **A bulk delete now names every id it could not remove.** A peer's per-id reasons were read,
  logged and dropped, so a peer refusing part of its share arrived as a shortfall in the count with
  nothing to explain it, and `items_received == items_deleted + errors.len()` did not hold. Two more
  paths broke the same invariant — a local shard batch that failed, and a forward that never reached
  a node — each giving one reason for many ids. All three name each id they lose.

  Measured on a three-node cluster with one node stopped, deleting 30 ids: **before, 17 deleted and
  one error naming no id, adding to 18; after, 17 deleted and 13 errors, one per id, adding to 30**,
  and the retry once the cluster was whole deleted all 30. A caller could previously see that 13
  ids were missing with no way to learn which.

  Unlike the bulk *write* path, nothing is renumbered: a write's reasons name positions, meaningful
  only in the batch they were numbered against, while a delete's name ids, which mean the same thing
  on every node — so a peer's reason about a forwarded id passes through as the peer said it, and
  only a reason in some other shape is attributed to the node. The caller gets one flat list keyed
  by id whichever node handled it.

- **A declared `u64` refused every ordinary integer, and a declared `f64` every whole number.**
  Numeric validation compared inferred type *names*, and type inference reads any integer fitting
  in an `i64` as `i64` — so a `u64` field accepted only values exceeding `i64::MAX` and refused `0`
  and `2018`, while an `f64` field accepted only values written with a fraction. The writer would
  have stored all of them. Validation now asks the writer's own question instead of comparing
  names, so the two cannot disagree, and the refusals that prevent silent loss still stand: a
  negative into a `u64`, a fraction into an integer, an integer past `i64::MAX` into an `i64`.

- **The compose cluster starts, and its load balancer with it.** `profile = "internal"` rejects a
  clustered node with no pre-shared key and none was set, so the three-node cluster could not boot;
  every node now carries the same PSK, defaulting to a throwaway so it comes up unattended. An
  apostrophe in a single-quoted `echo` killed the shell that writes the nginx config, so the cluster
  had no load balancer on `:9480`. `CAMEODB_DEFAULT_BATCH_SIZE` is not a variable and was silently
  ignored. And a `--mount=type=secret` is not hashed by BuildKit, so an image built once without a
  corporate CA kept that layer and every later build failed with `UnknownIssuer`.

- **A single write or delete reaches a shard on another node.** Both handlers default their
  routing hint to the id, and the engine then re-derives the key from the schema's routing
  field — so on an index that routes by a tenant or a customer the ring could place the write on
  a shard this node does not host, and `engine_write`/`orch_write` answered `"Shard not found"`
  instead of forwarding. The bulk paths have always forwarded; this was the single-op divergence.
  The engine now hands the op back (`NeedsActor`) and the actor forwards it to the owner through
  the peer pool the bulk paths already use.

  Exactly one hop. Both ends decide from their own view of the ring, and those views disagree
  while membership is changing, so a forwarded op carries a flag and the node it reaches refuses
  rather than forwarding it on — two nodes each certain the other owns the shard would otherwise
  pass one write between them until something timed out. The flag defaults when absent, so a
  peer that predates it reads as a first hop.

- **A `routing_key` can no longer retarget a delete on a key-routed index.** Where the routing
  field *is* the key — `id`, or a shadow field whose value is the key — the id routes, and a
  caller-supplied key that disagreed used to send the delete to a shard holding no such row,
  which removed nothing and still answered `"deleted"`. On an index that routes by a real field
  the key is still required, and an empty one is now refused as plainly as a missing one.

- **A failed redb commit can no longer leave a document in the search index.** `apply_write` ran
  `delete_term`/`add_document` inside the open transaction; if the commit then failed, the
  document was already buffered in the `IndexWriter` and the next commit flushed a document redb
  never accepted — with no WAL entry to repair it. It now commits redb first and applies Tantivy
  after, the shape `apply_batch` already had.

- **A batch that names one id more than once writes one document.** `apply_batch` issued one
  `delete_term` per *updated* id but an `add_document` for every put, so two puts of one id
  became two documents under one term while redb kept a single row. The batch now coalesces to
  the last operation per id, in first-occurrence order so the add order stays deterministic.

  Including the case a delete makes: whether an id needs its prior version removed is decided on
  the id's **first** appearance in the batch and not revised. Reading it from each `insert` in
  turn meant a delete earlier in the same batch had already emptied the row, so the re-put looked
  like a new document, no `delete_term` was issued, and the version committed by an earlier batch
  stayed in the index beside the replacement. Reachable without a hand-built batch: a single
  delete travels as a `WalOp::Delete` and coalesces into the same `apply_batch` as the writes
  that arrive with it.

- **An indexed field's type is pinned to the column the index built for it.** Inline evolution
  upgraded a declared type with no `indexed` guard and no rebuild, so the writer wrote the new
  type against the old handle — Tantivy silently skips a non-matching value for a `Str` field
  and errors on numeric→numeric, and the value was stored in redb and never indexed. A type
  change goes through a schema edit and a rebuild; a non-indexed field, which has no column yet,
  still evolves.

- **A float in an integer field is refused rather than silently unindexed.** The validator waved
  `F64` into an `I64`/`U64` field while the writer read it with `as_i64()`/`as_u64()`, got
  `None`, and skipped it. `String`→`Text` is the only widening the write path performs on its own.

- **A list inside a list is refused where a numeric field is declared.** Typing a list by its
  elements is right for a field nobody declared and wrong for judging one value of a declared
  one: it made `[[1, 2]]` read as `I64`, so the nested form passed validation and the writer's
  `as_i64()` then skipped it — a document stored with the field unindexed and nothing said. A
  list under a field is several values of it, flattened exactly one level, so a list or an object
  among those elements is now refused by name. An object where a scalar is declared is refused in
  the same words.

- **A line at the record limit means the same thing however the wire split it.** The streaming
  ingest path checked the size of a line still arriving — the buffer has outgrown the limit and
  no newline has appeared — which a line only just over the limit never reaches, because the
  chunk carrying the overflow carries the newline too. Such a line was parsed and written. The
  limit is now applied to a complete line as well, in the same words.

- **A `500` no longer prints this node's internal error text.** The response masked the message
  to `"Internal server error"` and then returned the unmasked text in `details` beside it. A
  server error answers with the mask alone; the text goes to the `error!` log, which is where an
  operator reads it. A client error still carries its real message in `details`, which is what
  the caller has to act on.

- **A peer's surplus reasons are carried rather than dropped.** `renumber_reasons` returns exactly
  one reason per item unwritten, which is what makes a bulk answer add up — but it discarded
  anything past that count. A reason someone took the trouble to send is the only account of a
  failure that exists, so a surplus is now folded onto the last reason. The bulk-write and
  write-stream accounting assertions also log in a release build, where the assertion is compiled
  out and the caller is served the unbalanced total anyway.

### Performance

- **A single-node deployment no longer asks a cluster it does not have.** Every *keyless*
  operation — every ordinary search, every streaming search, every `GET /_indexes` — paid a
  mailbox round trip to the `ClusterCoordinator` for a routing decision that could only ever come
  back `Local`, because a node with clustering off has one node in its member list. Keyed writes
  already resolved locally from the published ring; a search has no routing key to resolve, so it
  took the ask every time. And the bulk paths asked for the shard-assignment map and the peer
  address map *before* they knew whether any document had routed off this node — maps read only in
  the branch that forwards to a peer, so on one node they were fetched to discover that everything
  was local. Both are now read only when something is actually remote.

  Counted on a release build, from the coordinator's own log: **150 coordinator asks across 250
  standalone operations, down to zero.**

  Honest about what that buys: a real improvement to the single-request tail (search p99 at
  concurrency 1 from 0.504ms to a 0.402–0.476ms band over five repeats, outside the run-to-run
  spread) and **nothing measurable** at concurrency 16 or on the bulk paths, where the read pool's
  search threads and the redb commit are the constraints. It is not a throughput change. What it
  removes is unconditional work, and one queue in front of an actor that also serves gossip,
  shard registration and snapshot persistence.

- **A bulk write no longer serializes its response twice.** The completion log line called
  `serde_json::to_string` on the whole response for its length alone — a second full pass over
  something axum was about to serialize itself, into a `String` dropped on the next line, at
  `info!`, on every bulk write. On a 5,000-document batch that was the largest allocation anywhere
  on the write path, spent on a log line. A bulk response is `items_written` plus one reason per
  failed item, so its size is its reasons plus a few dozen bytes of framing; summing the reason
  lengths costs nothing and is what the large-response warning was reading a whole serialization to
  learn. The line now reports items written, error count and reason bytes.

- **A cross-node operation is no longer deep-cloned once per attempt.** The remote retry loop cloned
  the whole operation at the top of every attempt, including the first — so an ordinary cross-node
  write copied its entire document for a call that then succeeded. The clone was never needed at
  all: the send path serializes from a reference and only ever borrowed it, so taking the operation
  by value obliged every caller to hand over a copy it could not get back. A fan-out still clones
  once per peer, which is real: those futures run concurrently and each needs its own.

- **The single-write path no longer clones the schema and the document body on every write.**
  The schema is cloned only when the document carries a field the schema has not seen, and the
  body is moved into shadow filtering rather than copied. The Tantivy document is also built
  before `begin_write` rather than inside the transaction, so the redb critical section — and the
  time the writer lock is held — covers the write and nothing else.

- **A field first seen holding a list is typed by what the list holds.** Every tantivy field is
  multivalued, so a list of numbers is a numeric field with several values in it — the reading
  the rest of the write path already takes, since a list is checked element by element and the
  writer adds one value per element. Typing the list itself as text made the two disagree on the
  case that matters: `{"risk_score": [9, 12]}` arriving at a field nobody had declared produced a
  text field, and no range query ever matched it again. A list whose elements disagree, or which
  holds lists or objects, is still text; a `null` element is passed over rather than counted
  against the type, because the writer stores nothing for one.

  Fixing it turned up why it was possible: there were **two** implementations of "what type is
  this value", one in the orchestrator and `FieldDef::infer_type_from_value` in storage, and the
  second is the one that runs when a write creates an index. They agreed only for as long as
  nobody edited one of them. There is one now.

- **A date field takes a timestamp counted as well as one written.** `infer_type_from_value`
  knows only the written form — it reads a number as an integer — so a declared date field
  refused every epoch timestamp, which is the shape most exporters emit. Seconds, never
  milliseconds: no value says which was meant, and guessing by magnitude turns a date in 2033
  into one in 1970 with nothing to show for it. A caller holding milliseconds sends a string.

- **HTTP status codes are decided by an error's type, not by its text.** The fallback classifier
  read the message: anything containing "not found" answered `404` with the message replaced by
  "Resource not found", so a write that failed because a *shard* was missing told the caller
  their index did not exist; anything containing "parse" answered `400 Invalid query format`
  whatever it was about. Both are now typed — `StoreError::IndexNotFound` is a 404,
  `QueryParser` and `InvalidIndexName` are 400s — the catalogue handlers classify through
  `from_route` like every other route, and an error nobody classified is this node's problem and
  says so.

- **An NDJSON import survives a line it cannot use.** `POST /api/{index}/document/stream` commits
  its micro-batches as the body is read, so aborting on a bad line left documents written that
  the response never reported: a `400`, no counts, and nothing to resume from. A line that will
  not parse, or that is larger than one record may be, is now answered the way `_bulk` has always
  answered a bad row — a reason naming it, and the rest of the file still loaded.

  Reasons name the line as it sits in the file. They were numbered against the micro-batch, so
  `document 3` meant the fourth document of some five hundred and pointed at nothing an operator
  could open; and blank lines were not counted, so even the line numbers that did appear were
  short by however many blanks preceded them. Both fixed: `line 41` is what `sed -n 41p` prints.
  The renumbering is the same function the bulk path uses for a peer's reasons.

  A body where nothing parsed and nothing was written is still a `400` — that request was the
  wrong shape entirely, which is the one thing a caller cannot tell from a partial success. A
  body that stops arriving mid-request still fails outright; there is no honest answer to give
  about a request that did not finish.

  `items_written` plus the reasons is the number of documents the body held, checked by
  `debug_assert_eq!` as the bulk path is.

- **A bulk write accounts for every item it received.** `items_written` plus one reason per
  document that was not written now equals `items_received`, and each reason names the document
  by the position the caller sent it in. The response already claimed this and only delivered it
  for documents validation refused; three paths past that point logged what they lost and left
  the caller a 200 with a shortfall and nothing to explain it.

  A peer's rejections were thrown away — `forward_bulk_to_remote` read `items_written` off the
  response and dropped its `errors`, so a node refusing half a batch contributed nothing. They
  are now forwarded, renumbered from the batch the peer received into the batch the caller sent,
  because a position from someone else's batch names a real document that is fine. A reason in
  any other shape is attributed to the node against a document it did not write, and a peer
  whose own numbers do not add up leaves a stated shortfall rather than a silent one.

  A failed shard batch was one error for however many documents it held. A shard applies its
  batch in one transaction, so a failure loses all of them, and they are now reported one by
  one: a caller cannot act on a single line standing for five hundred rows.

  A document that routes nowhere was logged and forgotten. Both arms now refuse it by position.
  Neither is reachable today — `derive_routing_key_from_doc` only fails if serialising a
  `JsonValue` fails — but a path that drops a document silently is the thing being fixed.

  The position travels with the document from validation through routing, grouping, the local
  write and the forward, which is what any of this needed; it used to be discarded the moment
  validation's rejects were filtered out. `debug_assert_eq!` on the arithmetic makes a path that
  stops accounting a test failure rather than a quiet shortfall in production.

- **Every element of a `bytes` field is checked as a byte.** The validator asked only whether the
  value was an array, and the writer then read it with `filter_map(as_u64).map(|n| n as u8)`. A
  list of words was accepted and indexed as nothing; a list of numbers over 255 was accepted and
  truncated, so `[300, 70000]` was stored as bytes 44 and 112 — not a value the caller sent, and
  no error to say so.

  Both sides now use one rule, `storage::byte_value_error`. A list means something different
  under this type than under any other — `[1, 2]` in an `i64` field is two values of the field,
  while under `bytes` it is one two-byte value — so an element that does not fit refuses the
  value rather than itself, and on replay the whole field is skipped rather than the element,
  since dropping one byte rewrites the value instead of losing one of a set.

  `BadFacet` is now `BadValue`: a facet path and a byte value are both checked by content rather
  than by JSON type, so both need the same ingest-refuses/replay-warns split.

- **A declared `facet` field can now be written to.** Everything under the write was already
  built for it — `add_json_value_to_doc` has a facet arm, `normalize_facet_query` quotes a path
  so the parser resolves it to a facet term, and the type is declarable as `facet`, `category`
  or `tag`. The validator refused every value before any of it ran: a facet path is a string,
  `infer_field_type` reads a string as text, and text was not a type a facet field accepted. So
  the type was declarable and unusable, and `{"cat": "/electronics/phones"}` answered
  `400 Type mismatch for field 'cat': expected Facet, got Text`.

  A facet is the one type whose *value* rather than type decides the answer, so the validator
  now asks the parser the writer uses — `storage::facet_path_error`, one reading of what a path
  is, shared by both. A list is several values of the field as it is everywhere else: each
  element is held to the parser on its own, so `{"cat": ["/electronics/laptops", "/clearance"]}`
  is found by either path, and one unparseable element refuses the document wherever it sits.

  Judged in the validator rather than left to the writer, which is what makes a bad path a
  per-document `document 1: …` rejection in a bulk write instead of a failure of the whole shard
  batch. `infer_field_type` still never *infers* a facet: a path-shaped string in a field the
  schema has not seen is text, because a Unix path is not a hierarchy anyone asked for.

- **An index is identified by its name, and by nothing else.** A reverse lookup keyed by a hash
  of the field names sat in front of the schema cache and answered with whichever index of that
  shape had been cached last, without checking the index being written to:

  ```rust
  fn get_schema_by_fingerprint(&self, fingerprint: u64) -> Option<Arc<IndexSchema>> {
      let fp_map = self.fingerprint_index.load();
      if let Some(index_name) = fp_map.get(&fingerprint) {
          return self.schema_cache.load().get(index_name).cloned();
      }
  ```

  Two indexes of the same shape are ordinary — a monthly partition, a per-tenant index, a
  re-import beside the original — and `IndexSchema::calculate_fingerprint` hashes field names,
  so they collide by design. All three write paths consulted it first, so a write to one index
  could be judged by another's schema. It armed on any schema carrying a non-zero fingerprint:
  one a `PATCH /_schema` computed, or one a caller supplied through `PUT /_config` — which the
  bundled importer did on every import.

  Three symptoms, each now a test. A fresh index refusing a value its own schema would have
  accepted (`Type mismatch for field 'n': expected I64, got Text`). A fresh index refusing an
  ordinary column because a different index declares that name a shadow of its key. And the
  quiet one: where the other schema *accepted* the document, validation reported no new field,
  so the index the document was written to never learned it — `items_written: 1, errors: []`,
  and the field unqueryable.

  The lookup is now by index name, which every caller already holds. That is also faster: on a
  batch of 1000 documents of 20 fields, building the hash key cost 858µs against 19ns for the
  name lookup it replaced, because `extract_field_names` cloned every key of every document.

- **`IndexSchema.fingerprint` is computed rather than stored.** Nothing compared two
  fingerprints anywhere, and the value could not have been compared: the orchestrator's own
  evolution path never recomputed it, so a schema's fingerprint routinely described a shape it
  no longer had. `calculate_fingerprint()` is 724ns for a twenty-field schema, so there is
  nothing to save by carrying it. Field names are now separated by a NUL when hashed, so
  `{"ab", "c"}` and `{"a", "bc"}` no longer collide.

  Nothing to migrate. An existing schema blob carries the key and it is ignored on read; a new
  one omits it, and an older build reads the absence as `0` — the one value that build refuses
  to register, so a downgrade disarms the lookup rather than restoring it.

- **A document written in the shape the API documents was refused for having no `id`.** The write
  API carries the key beside the body — `{"id": "...", "doc": {...}}`, on both
  `PUT /api/{index}/document` and `POST /api/{index}/_bulk` — and that is the copy the store
  keeps: the redb key, the term tantivy indexes, and the value reconstruction writes back into
  every hit all come from it. The stored body deliberately holds no second copy. Validation
  demanded `id` inside `doc` anyway, and the single-write path read the key out of the body rather
  than out of the request that carried it, so a caller following the documentation had every
  document refused — a `400` on a single write, and, once a bulk write stopped storing what failed
  validation, `items_written: 0` with one error per row.

  Both the validator and the write path now take the identifier from the request, so a body that
  omits `id` is accepted on every route and the document is stored, updated and found under the
  key it was written with. A body that carries `id` is the older shape and still works, as long as
  it agrees — see **Changed**.

- **A list under a numeric or date field was silently dropped.** Every tantivy field is
  multivalued: two `add_i64` calls under one field store two values of it, the fast column reports
  `Cardinality::Multivalued`, and a range or term query matches a document if any one of its
  values matches. The write path did not use that. It read the value with `as_i64`, `as_bool` or
  `as_str`, got nothing for a list, and skipped the field — so `{"risk_score": [9, 12]}` was
  written, kept both numbers in the stored body, and left the column empty. The value read back
  correctly while no range query over the field ever matched, on every document that carried more
  than one value, with nothing logged and no error to see.

  A list under a typed field is now indexed value by value, one level deep, and validation accepts
  it — each element held to the declared type on its own. Text and json fields are deliberately
  unchanged: they take the whole value serialized, so a list under them is already indexed as its
  own JSON text and splitting it would change what those fields have always held. Sorting is the
  one place several values are not simply more: `order_by_fast_field` reads one value per
  document, and for a multivalued column that is the first one written.

  **An explicit `null` is accepted too**, in a field of any type. It is the absence of a value:
  the writer stores nothing for it, no query matches it, and the document reads back as written —
  so refusing a document for spelling out a null where omitting the key would have been identical
  to everything downstream was a distinction without a difference.

  The three copies of the value-to-document match — both write paths and WAL replay — are now
  one function. They had already drifted: only replay logged a clamped date, and only replay
  survived a value that is not a facet path, so a document could index differently on recovery
  than it did on the write.

- **Batch size decided whether a document was valid.** Two validators judged a written document
  and the batch size chose between them: a "fast" one for single writes, small batches and
  anything under a thousand documents, a slower one above that. They disagreed twice over.

  The fast one required a value's type to *equal* the declared type. The slow one asked what the
  engine can actually store, which is wider: a text field takes any value, since anything that is
  not already a string is serialized into it and tokenized as text. So a number, a boolean or an
  object under a text field was refused below a thousand documents and written above it — for a
  loader whose batch size follows traffic, the same record accepted at midday and rejected at
  midnight.

  The fast one also never reported a field the schema does not have, which left `needs_evolution`
  permanently false on the path whose caller reads it to decide whether the schema must grow. A
  batch of twelve hundred taught the index a new field; the same document written singly, or in a
  batch of two, did not — the value was stored in the body while the field stayed absent from
  every description of the index.

  One validator now judges every write, unified on the storability question the larger batches
  already asked, so nothing that was being written is refused. Type inference and the
  compatibility rule are each written once, and the writer they have to agree with is the single
  function above. Batch size still decides *where* validation runs — inline up to 64 documents,
  fanned out over rayon above that — which was the only difference worth keeping.

- **A shadow field only worked alone.** It is the document key under the source's own name, and
  only the bare `sha256:VALUE` lookup ever resolved: named inside a larger query the clause was
  dropped and reported, and a projection asking for `id` returned a document with nothing in it.
  The code meant to handle this parsed the query as a JSON query DSL that this engine does not
  speak, so it matched nothing and had never done anything.

  A shadow reference is now rewritten to `id` before the parser sees it, so it composes like any
  other clause — in a conjunction, a negation, a range, a set or a prefix — and a projection
  naming `id` is rewritten to the name the hits carry. Sorting by either name orders by the
  identifier and reports `_approximate_sort` under the name the documents use.

- **The key-value fast path and the parser disagreed about the same identifier.** A whole-query
  `id:VALUE` is answered from the key-value store without parsing, and it took the value
  literally: `sha256:urn\:x\:1` looked up a key with the backslash still in it and found
  nothing, while the same clause inside a conjunction reached the parser, which resolves the
  escape, and returned the document. `sha256:VALUE^2` missed for the same reason — a boost is
  syntax the key-value store cannot answer.

  Escapes are resolved before the lookup, and `^` now falls through to the search index, which
  understands it. An identifier that genuinely contains one stays reachable by escaping it, and
  identically from both paths. `~` is deliberately left on the fast path: Tantivy reads it as
  slop only after a quoted phrase, so against a bare term it is an ordinary character an
  identifier may contain.

- **`validate_query` reported fields the query did not name.** Three separate scanners answered
  "where are the field names in this query", and the one furthest from the engine knew nothing of
  phrases, ranges, or where a value begins. It read `00` out of an RFC3339 timestamp and `https`
  out of a URL, so a working query came back with two or three confident warnings about fields
  the index does not have — from the tool the guidance sends an agent to when it doubts a query,
  which is the one place a false alarm is indistinguishable from a real one.

  There is now one scanner, in the engine: the shadow rewriter splices over its spans, the schema
  check classifies its names, and the MCP layer lists them, so the three cannot drift. It also
  splits a token at `(`, since a parenthesis ends one clause and begins another without needing a
  space — read whole, `AND(sha256:x)` named a field called `AND(sha256`.

- **`describe_index` listed `id` and a shadow field as unrelated fields.** On such an index both
  are searchable text fields standing for the same value, and `id` is the one an agent reaches
  for — it is the field every other index has, and the syntax reference calls it the fastest
  retrieval there is. Querying it works, so the description cannot simply drop it; without
  something relating the two, hits carrying no `id` had no explanation.

  The `id` entry now carries `returned_as`, naming the field the hits use in its place, on
  `describe_index` and on `validate_query`'s `available_fields`. Omitting `id` instead was
  rejected: `id:VALUE` still answers on such an index, so a description without it would make
  `validate_query` report the working form as an unknown field.

- **A declared `id` type contradicted the key the index builds.** The index builder skips `id` and
  creates the key itself — raw-tokenized, stored, never fast, whatever the schema declared — but
  enrichment pinned only the indexed, stored and tokenizer flags. The declared type and `fast`
  survived, and three readers trusted them: `_config` reported the declaration, write validation
  compared it against the `Text` it infers for a key, and a sort merge built its key from it.

  An index declaring `id` as `i64` therefore refused every document written to it — 1200 sent,
  1200 rejected against a type the index does not use. One declaring it `date` answered an
  ascending sort with `k20, k30, k10`, because the merge key
  parsed each identifier as a date, got nothing, and sorted every hit last. Neither reported an
  error. `_config` also showed `fast: true` next to `sortable: false`, the mismatch `can_be_fast`
  already settles for the types that carry no column. Enrichment now pins the type and `fast`
  alongside the other three.

- **A facet value the type could not hold would have aborted the node.**
  `Facet: From<&str>` is `Facet::from_text(path).unwrap()`, and a facet path must be non-empty and
  begin with `/` — so `add_facet(field, "electronics/phones")` panics, on the shard's writer
  thread, from a document body. With `panic = "abort"` in the release profile that ends the
  process rather than the request.

  Nothing reached it: the orchestrator infers `Text` from every JSON string and refuses it against
  a declared `facet` field, which is why a facet field cannot be written to at all. That refusal
  was load-bearing by accident, and the wrong thing to rely on — making facets writable would have
  turned a dead field type into a way to stop a node from a document. The value is now checked
  where it enters the index, on both write paths, and refused as a bad value naming the field and
  what a facet path looks like. The replay path skips it with a warning instead: the value is
  already committed, and failing an index open over one field of one document serves nobody.

- **A malformed document answered `500 Internal server error`.** Every document-validation
  refusal — a value the declared type cannot hold, a body contradicting the key it was written
  under — is the caller's fault, and `500` is both wrong about that and an instruction to retry a
  request that cannot succeed. They are now `400`s naming the field.

  Two things were in the way. The write handlers classified errors by text rather than through
  `AppError::from_route`, and `io::ErrorKind::InvalidData` — which every one of those refusals
  carries — was not among the kinds it read as a bad request. Worse, `ask_orchestrator` formatted
  the actor's error into a string and wrapped it in `io::Error::other`, flattening the kind to
  `Other`, so *any* operation answered through the actor mailbox arrived at the HTTP layer
  unclassifiable. It now returns the handler's own error unchanged and describes only the delivery
  failures, which the handler cannot describe for itself.

- **A search that could not return every document it counted said nothing about it.** A search
  counts matches in the search index and fetches bodies from the key-value store, and a deletion
  clears the store first — so between a delete and the next commit a match is counted and has no
  body, and `total_hits` of five arrives with four hits. Reachable in ordinary operation only
  since record deletion shipped, and invisible in the hits themselves, every one of which is
  real. An MCP search now carries a `_warning` saying how many documents could not be read back
  and why, on the one condition paging cannot explain: fewer hits than `min(limit, total_hits −
  offset)`. Silent on a full page, a last page holding the remainder, an empty result and a
  count-only query.

  Document counts keep their number and gain a stated boundary. `document_count` is the count in
  the search index as of its last commit, which is exactly what `total_hits` is — reading redb
  instead would give a figure no search agrees with, and two honest-looking numbers that never
  match is worse than one number with its meaning written down. `describe_index`, `list_indexes`
  and `get_catalog_stats` now say so.

- **Two tool descriptions shipped runs of nine and five literal spaces** after every paragraph
  break. A `\` at the end of a line in a Rust string swallows the indentation that follows; a
  `\n` written into the string keeps it. A tool description sits in the caller's context for the
  whole session, and this is the one class of defect in it that no reviewer notices, because the
  source looks right. A test now walks every description and refuses a run of two spaces outside
  the syntax reference's own padded table.

- **A document read once and then updated or deleted kept serving its previous body.** The
  per-index read cache in front of redb is populated by every search that hydrates a document
  body, and until now it was cleared in exactly one place: deleting the whole index. Neither the
  single-write path nor the batch path touched it, so a row that changed under a cached entry was
  never noticed — an update served the body from before it, and the only thing that eventually
  corrected either was the 1024-entries-per-index FIFO evicting the entry.

  The window was short and unpredictable, which is why it went unseen: the entry point is a search
  hydration, so it needed the same document to be read and then written. It is now impossible.
  The ids a write touched are dropped from the cache by the same code that writes the rows, after
  the redb transaction commits rather than before.

  Removing the entries is not sufficient on its own. A reader that opened its transaction before
  the write committed legitimately still sees the pre-write row, and if it installs that body
  after the removal, nothing will take it out again. Each index's cache therefore carries a
  generation: a reader reads it before opening its transaction and quotes it back when it caches,
  and an insert whose generation a write has moved on from is declined. Both sides touch the cache
  under the same entry guard, so the check and the insert cannot interleave with a write's bump and
  removal.

  Two regression tests cover it — update and delete on both write paths, and the two halves of the
  reader/writer race driven in the order that produces it, which a single thread cannot interleave.

- **Shard-affine dispatch could place a document on a shard the routing ring did not own.** The
  hint that picks a worker is computed from the request's routing key before any schema is loaded,
  while the write itself routes by the document's own routing field, which outranks it. On an index
  whose routing field is a real, non-key field the two disagree — and the write took the hint. The
  result was a document on a shard the ring believed belonged elsewhere: invisible to searches,
  which are scatter-gather, until the same id was written again through a path that carries no hint
  and landed on the shard the ring does name, leaving one id in two places for a search to return
  twice.

  The hint now chooses only the worker, which is what it exists for and what actually saves the
  cross-core wakeup; the ring always chooses the shard. It is no longer possible to express the
  divergence: the hint is not passed to the engine at all. Only deployments with
  `shard_affine_dispatch = true`, which is not the default, could reach this.

  The routing rule the hint used to overrule was written out identically in three places, so it is
  now one function with its precedence documented and pinned by a test: the document's routing
  field, then the caller's routing key, then the id, then a hash of the document.

- **A batch of deletions left the index size and document count stale** in `/_indexes` until the
  measurement cache expired: the invalidation asked whether the batch had written or updated a
  document, and a batch of pure deletions does neither.

- **The route-authorization guard compared paths and ignored methods.** The test that proves
  every mounted route has a row in the authorization table matched on the path alone, so a second
  verb on an already-classified path satisfied it while every request to that verb was refused
  authentication. Closed rather than open, but silent — and it is exactly the shape a new verb on
  an existing resource takes, which is what record deletion needed. The guard now matches
  (method, path) in both directions, and fails outright on a route it cannot parse rather than
  quietly leaving it out of the check.

- **One MCP test failed intermittently on a timing figure.** The regression test that pins a tool
  result to one shape whatever protocol revision a client states compared whole response
  envelopes, `took_ms` included — so two calls that agreed on every hit, score and count failed
  the comparison when one took 10 ms and the other 1 ms. Durations are now flattened on both sides
  before the comparison; everything else still has to match exactly.

## [0.3.2] - 2026-08-20

### Fixed

- **`PUT /api/{index}/_config` reported `_seq` as a field of the index.** `_seq` is the engine's
  internal WAL sequence number. Every other listing hides it, but the create-config response is
  the one that does not go through the shared field-describing path — and it normalizes the
  submitted schema first, which *inserts* `_seq`. Creating an index therefore advertised a field
  the caller never declared and cannot use.

- **`sort=_seq` was accepted and silently returned a partial ordering.** The field is `fast`, so
  every check in the sort path passed and results were ordered correctly *within* a shard. But
  document bodies are served from redb, which has no `_seq` key, so no sort key was stamped on
  the results and a scatter-gather merge across shards had nothing to order by. The engine now
  refuses it like any other unknown field, which is what `sortable_fields` already advertised.

- **A sort the index could not answer came back as an empty result page.** A sort fails in every
  shard at once or in none of them, and a scatter-gather reports the first as a partial failure:
  `200`, `hits: []`, `total_hits: 0`, and the reason only in per-shard `errors`. A caller reading
  the hits saw "nothing matched" for a query that was never run.

  The sort field is now checked before the fan-out and an unusable one is a `400` naming it. The
  question asked is the engine's own — "can I order by this column?" — rather than the narrower
  "does a column of this name exist", because both refusals reach the caller identically. So a
  boolean or any other non-text field with no fast column is refused, and so is `_seq`, whose
  schema record survives on every index built before the field was retired: looking the name up
  in the schema found it there and passed it through, on precisely the indexes that have it.
  Nothing that worked before is refused: a field with no fast column still sorts approximately,
  as `_approximate_sort` reports, and `id` still sorts.

- **`sort` by a shadow field did not work, and `sort=id` on an index that has one was ordered
  per shard.** A shadow field is the document key under the source's own name, and the query
  path already maps it to `id` — a sort did not, so `sort=sha1` named a column that does not
  exist and matched the empty-page case above. It now maps the same way the query does, in the
  engine, so every caller of `search_documents` gets it and not only the HTTP router.

  The same mapping was missing on the way back, which is why `sort=id` was affected too:
  reconstruction answers with the shadow name *instead of* `id`, so a merge looking for `id` on
  the hits found no key to order by and returned each shard's block in turn — the right
  documents in the wrong order, with nothing in the response saying so. The key is now read
  under the name the document carries. `_approximate_sort` reports the field the caller asked
  for rather than the column the engine ordered on.

- **An index could be re-examined by recovery on every boot forever.** If the process stopped
  between a Tantivy commit and the WAL truncation that follows it, the WAL kept entries the
  checkpoint already covered. Recovery correctly replayed nothing — but it also left them there,
  and startup reads a non-empty WAL as "needs recovery", so the index opened an `IndexWriter` to
  discover there was nothing to do at every subsequent boot, and only stopped once it happened to
  take another write. Recovery now finishes the truncation, which it can prove is safe.

- **Documents written after a clean restart could disappear from the search index.** The WAL
  sequence counter was seeded from the WAL alone, and a commit truncates the WAL — so every
  cleanly stopped index reopened with an empty one and restarted numbering at zero, reissuing
  sequence numbers it had already spent. If the process was then killed before the next commit,
  recovery compared that reissued tail against a checkpoint far above it, concluded there was
  nothing to replay, and skipped it. redb still held the documents and `GET` by key returned
  them; they were simply missing from every search. The counter is now seeded from the durable
  checkpoint as well, which is monotonic across restarts by construction.

### Changed

- **The WAL no longer stores a second copy of every document.** A `wal_<index>` entry held the
  whole operation, body included, while the same transaction wrote that body to `data_<index>` —
  so every write serialised the document twice and fsynced it twice. Entries are now the document
  id and one tag byte. On a 1 KB document that is roughly 6 bytes where there were over a
  thousand, and it is on the hot path of every write.

  Nothing is lost by it. The WAL's job is to say *which* documents Tantivy may be behind on, and
  the authoritative body is in `data_<index>` in the same transaction. Recovery reads the id and
  lets the committed row decide the operation: a row means index the document as it now stands,
  no row means it was deleted — a put always writes the row and a delete always removes it, so
  the two cases are exact.

  Replay therefore converges on committed state instead of re-enacting a log, which makes it
  strictly less work: each id is applied once, so a tail that wrote one document twenty times, or
  put a document and then deleted it, resolves in a single Tantivy operation rather than twenty
  or two. WAL entries written by earlier builds still decode — only their id is taken — so an
  upgrade needs no migration of a tail left behind by the process that died.

- **New indices no longer carry the `_seq` field.** It was a `stored` + `fast` u64 on every
  document, costing 8 bytes in the row store plus a columnar entry re-merged on every segment
  merge, and its only reader was the checkpoint scan that the commit payload replaced. Since the
  Tantivy document holds just `id` and the indexed fields — bodies live in redb — it was a large
  share of a narrow index's doc store.

  Indices that already have the column keep it, are still written to, and still recover through
  it, so no migration is required and no on-disk index changes shape. Rebuilding an index drops
  the field. One visible consequence: `_seq` was always resolvable in a query and matched
  nothing useful; on an index built without it, `_seq:>0` is now correctly reported as an unknown
  field.

- **Crash recovery is bounded by what was in flight, not by how much data the node holds.**
  Recovery on a large multi-shard node took minutes, because deciding whether an index needed
  replay could require opening it and ordering its `_seq` fast field — O(segments × docs) per
  index, on every boot, for any index not yet carrying recovery metadata.

  The checkpoint now travels inside Tantivy's own commit payload, written by the same operation
  that publishes the segments, so it cannot describe a segment set a crash prevented from
  landing. Since a commit deletes the WAL entries it covers, an empty `wal_<index>` is now
  sufficient proof that an index is in sync: startup partitions every index in a single redb
  read transaction per shard, asking each WAL table for its last key. An idle 30 TB index costs
  one B-tree descent, the same as an empty one, and no Tantivy index, writer or searcher is
  opened for it. Only indices with an actual tail are replayed, and only over that tail.

  Existing data needs no migration. An index whose last commit predates the stamp falls back to
  the `_recovery_meta` row, and one with neither is scanned once and backfilled, so the
  expensive path runs at most once per index rather than on every boot.

- **Recovery can no longer re-trigger the OOM it is recovering from.** The number of indices
  holding an `IndexWriter` during replay is now capped process-wide rather than per shard, so a
  16-shard node no longer allocates 16 × cores indexing arenas at once to recover.

- **Startup reader warmup runs under a 60-second budget.** Warming faults term dictionaries in
  from mmap across every shard simultaneously; past that point the IO storm costs the queries
  already arriving more than it saves the ones that have not. Indices are warmed smallest-first,
  what is skipped is logged, and the remainder warms on first access as before.

### Added

- **`HybridStore::pending_wal_entries`** — how many writes are waiting for Tantivy to catch up on
  an index. This is the quantity that decides recovery cost, and zero is what lets startup skip an
  index entirely; a value that keeps climbing means commits are not keeping pace with writes.

- **`HybridStore::has_open_writer`** — whether an index currently holds an `IndexWriter`, the
  expensive per-index resource. Distinguishes a boot that scales with in-flight writes from one
  that scales with stored data.

### Documentation

- **`wal_sync = false` is now described accurately** in the configuration guide, the example
  config, and the "speed" profile that emits it. It was listed only as a risk of losing recent
  writes. The sharper hazard is that redb's durability drops to `None`, so a kill can lose rows
  Tantivy had already committed — leaving the derived search index *ahead* of the document store
  it is derived from. Recovery only replays forward and cannot repair that, so searches return
  hits whose documents no longer exist until they are rewritten or the index is rebuilt.

## [0.3.1] - 2026-08-16

### Added

- **Paging: `offset` on a search.** `total_hits` reported how many documents matched and there was
  no way to reach the eleventh. Both HTTP search routes, both MCP search tools, the bundled SDK
  (`search(..., offset, ...)`), the `cameodb search --offset` flag and the query grammar
  (`title:rust limit 10 offset 20`) now take one, and every search response reports the `offset` it
  ran with beside its `limit`.

  The skip is applied **once, after merging**, never inside a source. Every shard and every index
  is asked for `offset + limit` hits from the front, because all of one page may come from one of
  them — a source that skipped `offset` of its own hits would drop rows belonging on the page and
  promote rows that do not. This is also why Tantivy's `and_offset` is not used: right for one
  segment, wrong for a scatter-gather.

  The consequence a caller has to know is that **`max_search_limit` bounds `offset + limit`**, not
  either alone: the window is what gets fetched, so a deep page costs what a large limit costs. The
  bound is enforced on every surface, and an `offset` sent with no `limit` counts the node's
  default against it.

  Paging past the end returns an empty page with `total_hits` intact and a warning naming the last
  offset that holds a document — not an error, and not a report that the query matched nothing.

- **Text and string fields can be sorted exactly.** Declaring such a field `fast` now builds the
  string fast column Tantivy orders on by term ordinal, giving a true lexicographic order over
  every match instead of the old approximation. The column is written at index time, so the
  declaration has to be in place before the data is.

- **`sortable` on every field description**, beside `searchable`, and for the same reason: `fast`
  is a declaration and `sortable` is whether the built index carries the column a sort orders on.
  They differ for a field declared after the index was built, and only the engine can tell — a
  numeric sort on a `fast` field with no column fails, and a text sort on one silently returns an
  approximate order. Reported by `GET /api/{index}/_config`, `GET /_indexes`,
  `GET /_cluster/_indexes` and `describe_index`.

- **An approximate sort is reported on the response that carries it.** A sort on a text field with
  no fast column returns the alphabetical order of the top-scoring candidates rather than of every
  match, and the hits look exactly like an exact answer. The response now carries
  `_approximate_sort` naming the field, and the MCP tools add a `_warning` explaining what it means
  for the order and why paging through it does not work. It was previously a line in the node's
  log, where the caller could not see it.

- **`validate_query` runs the real parser.** It checked that quotes and parentheses balanced and
  that named fields existed, which left out the case the tool is recommended for: a query that
  balances fine and still does not parse. `title:`, `title:[2020 TO`, `year:{2020 TO 2021` and a
  leading `AND` all pass a structural check and none of them parse. The tool now reports `parses`,
  `syntax_errors` (the parser's own message, with position), `normalized_query` (what the engine
  actually runs after rewriting) and `discarded_clauses` (clauses that parse but can never match).
  `parses` is `null` rather than `true` when the query could not be checked, so an unchecked query
  never reads as a passing one. Backed by a new `HybridStore::validate_query`, which parses
  against an index without searching it — field-name resolution needs a built index, so nothing
  above the engine could answer this.

### Fixed

- **A federated page was the wrong page.** `search_across_indexes` passed the caller's `offset` down
  to each index *and* applied it again to the merged result, so page 2 was page 3 of an order
  assembled from the wrong candidates — each index having already dropped its own first `offset`
  hits, which are not the same documents as the merged first `offset`. Each index is now asked for
  `offset + limit` from the front and the skip happens once, after the merge.

- **`POST /api/{index}/search` enforced no limit at all.** Neither `limit` nor `offset` was checked
  against `max_search_limit` on the HTTP surface — the ceiling existed only on the MCP tools. Since
  the engine fetches `offset + limit` hits and Tantivy's collector allocates against that number
  before matching anything, `{"limit": 10, "offset": 500000000}` was a request that looks like ten
  documents and asks the node for an allocation of its own choosing. Both routes now bound the
  window and refuse with `400`.

- **`POST /api/{index}/search/stream` accepted an `offset` and ignored it.** Both routes share one
  payload type, so the field deserialized and was dropped: a client paging over the stream received
  page 1 every time with nothing saying so. A non-zero offset is now refused, naming the route that
  does page.

- **A page past the end was reported as a query that matched nothing.** The MCP zero-results advice
  reads only the query text, so an agent that paged too far was told its quoted phrase or `AND`
  clause was too narrow — about a query that had matched hundreds of documents. The two cases are
  now told apart, and the paging one names the last offset that holds a hit.

- **An omitted `limit` counted as zero when bounding a window**, so `offset` at exactly
  `max_search_limit` passed a check the engine then exceeded by the default limit. The advertised
  ceiling is now the enforced one.

- **The cluster index listing no longer describes the same index two ways.** `GET
  /_cluster/_indexes` dropped `memory_*` and `warm_shards` from its top-level rollup while
  keeping them in the nested per-node array, because the merge went through a private struct
  that lacked those fields. It now renders the per-index shape a single node renders.
- **`cameodb://indexes/{index}/schema` returned `null` for every index.** The resource read a
  `schema` key that `describe_index` had already removed, so it paid for the lookup and answered
  nothing. No test covered it.
- **`validate_query` reported two different field counts in one response**, because `_seq` was
  filtered out of some field lists and not others. It is filtered in one place now.
- **`PATCH /api/{index}/_schema` works.** It answered `500` for every index that had ever been
  written to. The cause was not the endpoint: persisting *any* schema against an index whose
  writer is open stranded that writer, because storing a schema evicts the field-handle cache
  while the writer cache keeps the writer, and the acquisition path needed both — so a live
  index fell through to opening a second `IndexWriter` against a lockfile the first still held.
  A cached writer with no cached field handles now rebuilds them from its own index. The same
  trap was reachable from the write and bulk-write paths with no HTTP involved.
- **A schema edit no longer erases the rest of the schema.** The handler read the schema out
  through the `GET /_config` response and wrote it back, and that response carries only `fields`
  and `description` — so every edit silently reset `routing_field_name` to `id`, changing which
  shard a document routes to, along with `version`, `fingerprint`, `created_at` and `updated_at`.
  The schema is now edited in place and nothing round-trips through a response shape.

### Changed

- **One description of an index, built once by the engine.** `GET /_indexes`,
  `GET /_cluster/_indexes` and `GET /api/{index}/_config` now return the same per-index shape,
  and every field in it carries the same keys: `name`, `type`, `indexed`, `stored`, `fast`,
  `shadow`, `searchable`, and `description` where one was written. Identity is `name`
  everywhere, and `fields` is an ordered array (`id` first, then alphabetical) rather than a map
  in one place and a name list in another. **Breaking**: the listing's `field_names` is replaced
  by `fields`; `/api/{index}/_config` returns `{name, description?, field_count, fields[]}`
  instead of a map keyed by field name; `field_type` is now `type` and `is_shadow` is `shadow`.
  - **The listing carries field types for the first time.** It previously gave names only, so
    every caller fetched the schema again per index to learn the types — the bundled client
    sequentially. `cameodb list indexes` and `list index <name>` now make **one** request
    instead of `1 + N` and `2`; the interactive REPL made `1 + 2N`, because its completion cache
    re-fetched every schema the command had just read.
  - **`searchable` is new, and is not `indexed`.** `indexed` is what the schema declares;
    `searchable` is whether the built index has a column for the field. They differ for a field
    declared after the index was built, which is `indexed` and yet matches nothing until the
    index data is rebuilt. Only the engine can tell them apart, so it now reports it rather than
    leaving each caller to guess — the MCP tools previously called such a field queryable.
  - **Sizes are reported in bytes** (`index_size_bytes`, `memory_bytes`, `data_size_bytes`)
    instead of pre-rounded megabytes. The cluster listing sums these across nodes, and summing
    values already rounded to whole megabytes lost up to a megabyte per node.
- **A field type is reported in lowercase, matching every other surface.** A schema serialized
  `Date` and `Boolean` while the query syntax reference, the per-field query hints and the
  deserializer's own canonical list all say `date` and `boolean` — so an agent reading a schema
  and then reading how to query it was given two spellings of one type. Serialization now
  delegates to the same function those surfaces use, so a new type cannot introduce a third
  spelling. **Backward compatible in both directions**: deserialization already lowercased before
  matching, so schemas persisted with the capitalized form still load, and API callers may still
  send either form (plus the existing aliases such as `integer`, `datetime`, `bool`). Only
  consumers that string-match the capitalized output need to change.
- **`PATCH /api/{index}/_schema` reports a field it cannot make searchable yet, instead of
  quietly succeeding.** A Tantivy index only has columns for the fields declared when it was
  built, so marking a later-discovered field `indexed` does not make it searchable right away.
  The edit is still applied — the stored schema is the declaration the index is rebuilt from, so
  this is the first step of declare-then-reingest — and the response now names those fields under
  `pending_reindex_fields` with a note saying what completes the change. Until the rebuild, a
  query naming such a field matches nothing and reports the clause as discarded rather than
  returning a narrower answer silently. See `docs/API_REFERENCE.md`.
- A field name **no shard** recognises refuses the whole request with `409`; a name absent from
  only some shards does not. Shards normally agree — a declared schema is fanned out to all of
  them, and an inferred one is sampled from the first 200 documents and persisted everywhere
  before the first write — but semi-structured input written a document at a time can leave a
  field on only the shards that received it, and those are exactly the shards that can act on it.
- An empty `field_updates` is now `400` rather than a success that changed nothing.

## [0.3.0] - 2026-08-10

The authentication release. A node can now require a credential on every route, decide what
that credential may do and which indexes it may touch, meter what it costs, and keep a record
of what it did — none of which existed in 0.2.x. Alongside it, the write path was measured
and reworked rather than tuned by assumption.

Headline changes, each detailed below: API key authentication with capabilities and per-key
index scoping (enforced at one ingress chokepoint, MCP included), HTTPS via rustls, a cluster
pre-shared key, security posture profiles that refuse to start a misconfigured node, MCP tool
rate limiting, an audit trail, and +65-70% write throughput from letting a worker carry more
than one operation at a time.

**Upgrading from 0.2.x:** every new security feature is off by default — authentication, TLS,
rate limiting and the audit trail — so none of them has to be adopted. Two changed defaults
can still stop a node that started before: 0.2.3 shipped `bind_address = "0.0.0.0"` and
`cors_allowed_origins = ["*"]` in its example config, and a non-loopback bind now requires
`[node] profile` while `"*"` is accepted only under `local`. Run `cameodb check-config -c
<your config>` before upgrading — it reports both. See Migration below, and to turn security
on start from `cameodb keygen`; [docs/CONFIGURATION.md](docs/CONFIGURATION.md) and
[docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) have the detail.

### Added
- **API key authentication.** Off by default. With `[security] enabled = true`, every route
  except `/_cluster/health` requires `Authorization: Bearer <key>`. Keys are `cameo_v1_`
  followed by 256 bits of OS entropy; the config stores only `sha256:<hex>`, compared in
  constant time, so a leaked config file holds nothing that can authenticate. The key-shape
  check runs before hashing, which is what makes an unsalted digest defensible: a passphrase
  or a UUID can never authenticate regardless of what digest is configured.
  - `cameodb keygen --role <admin|writer|reader>` mints one, printing the key to stdout and
    the config stanza to stderr. `--key-out` / `--hash-out` write the two files instead —
    `0600`, never overwriting an existing one.
  - Three roles bundle four capabilities: `admin` (all), `writer` (read + write), `reader`
    (read). `allowed_indexes` restricts a key to named indexes for any role.
  - Authorization is one route table and one middleware in front of the router, mounted
    inside CORS and outside the timeout, concurrency guard and body limits — a refused
    request takes no permit and buffers no body. Deny by default: an unclassified path needs
    a key like any other, so no handler can forget to check because no handler checks. Unit
    tests read the router's own source and fail the build if a route has no row.
  - Scoping holds through enumeration, not only when an index is named: `/_indexes`,
    `/_cluster/_indexes`, the MCP catalog and the MCP resource list return only what a key
    may see, counts included.
  - MCP is authorized per tool and per index, not just at the endpoint, with a capability
    table that denies by default. Sessions are bound to the key that opened them on all three
    verbs, and `tools/list` advertises only what the caller could call.
  - An anonymous caller gets `{"status": …}` from the health endpoint and nothing more. Node
    identity and cluster shape are free reconnaissance for anyone who can reach the port.
  - `--api-key`, `--api-key-file` and `CAMEODB_API_KEY` on the client, with the key in the
    HTTP client's default headers so no call site can omit it — and never on the client used
    for remote data sources. `--allow-plaintext-key` is deliberately separate from
    `--insecure`: one accepts a bad certificate on an encrypted connection, the other puts a
    bearer token on the wire in the clear. In the REPL a key is bound to its origin, and
    `key file <path>` / `key show` / `key clear` change it mid-session.
  - Rotation is add key → restart → migrate clients → remove key → restart. Keys are read at
    startup; there is no hot reload, and no lockout on failed authentication (against a
    256-bit key it buys nothing and is itself a denial-of-service lever).
- **Security posture profiles.** `[node] profile = "local" | "internal" | "external"`
  declares how far a node can be reached; the server enforces the matching rules and refuses
  to start if the config contradicts them. Profiles assert, they never rewrite values.
  Omitting it is valid only for a loopback bind, which infers `local`. The names describe
  reach rather than an environment (`dev`, `staging`) because every rule keys off the bind
  address — a lifecycle name invites picking by what the box is for and being rejected for it.
- `cameodb check-config [-c <path>]` prints the posture matrix and exits non-zero on
  failure — the manual equivalent of a CI gate.
- `--profile` / `CAMEODB_PROFILE` override.
- `[network.http] admin_enabled` (default `true`) removes the unauthenticated `/_admin/*`
  routes entirely when disabled; required off by the `external` profile.
- **TLS/HTTPS for the HTTP server**, via `axum-server` with rustls. `[network.http.tls]` takes
  `enabled`, `cert_file` and `key_file`; the config layer requires both paths when enabled and
  checks the files exist, and the material is loaded before storage init and before the startup
  banner, so a bad certificate fails early rather than mid-flight.
- `--insecure` on the client accepts an invalid certificate — per command for a single
  operation, and per session in the REPL, where it persists across `connect`.
- `--insecure-source`, separate from `--insecure`. Accepting an untrusted data source no
  longer disables verification on the connection to CameoDB itself.
- **Rate limiting for MCP tool calls** (`[security.limits]`, Phase 14 C1). Authentication
  answers *who* and `allowed_indexes` answers *what*; neither has anything to say about
  **how often**. The caller that matters here is not an attacker but a legitimate `reader`
  key held by an agent that loops on `search_indexes` — every call authorized, and each one
  fanning out across every shard.
  A token bucket per key, because agent traffic is bursty and a fixed window either refuses
  the flurry or never bites. Charged before the tool runs *and* before the per-tool
  capability check, so a rate-limited caller cannot infer which tools it would otherwise be
  allowed to call. The budget is shared across tools: it bounds what a key costs the node,
  not how often it may call one thing. Refusals name a retry delay and come back as an MCP
  tool error rather than a transport failure, since the request was well-formed and the tool
  simply did not run.
  Off by default. The policy lives in the server crate behind a `McpBackend` hook, so the
  `mcp` crate stays free of deployment opinions exactly as it does for authorization. Nine
  tests: six over the bucket arithmetic, three driving a real node over HTTP to prove the
  config actually reaches the dispatcher.
- **An audit trail** (`[security.audit]`, Phase 14 C2). Refusals have always been logged, so
  a node could say who it turned away — but successful access was a `debug!` line, which
  meant it could not say who legitimately read which index. That is the question an incident
  asks, and it now has an answer.
  The design's one non-obvious decision is **detail for reads, totals for writes**. A
  knowledge base ingests far more than it retrieves, so at the measured ~6 900 writes/s a
  record per write would bury the handful of reads worth looking at; writes fold into a
  per-key, per-index count flushed on an interval, while reads, MCP tool calls and admin
  actions keep a line each. The same rule keeps the trail from becoming a denial-of-service
  lever: a refusal of a *valid* key is listed, since its volume is bounded by the credentials
  in circulation, but a refusal of an unidentified caller is counted, since its volume is
  chosen by whoever can reach the port.
  Nothing touches the request path — emitting is a timestamp and a non-blocking hand-off to a
  dedicated OS thread rather than a tokio task, so the trail keeps draining while the runtime
  is saturated. A full queue drops the record, counts it, and writes a `gap` record naming
  the loss, because a trail that quietly skips entries lies about what it contains.
  Two sinks: a bounded in-memory ring served by `GET /_admin/audit` (node-admin, and reading
  it is itself audited), and an optional rotating JSON Lines file. Every record is also a
  `tracing` event on the target `cameodb::audit`, so an existing log collector gets it
  without a second path being configured. No key ever appears in a record — the `key_id` is
  the digest prefix minted for exactly this — and a test asserts it for accepted and rejected
  tokens alike. `record_query_text` is off by default and documented as keeping *data*: a
  search for a person's name records that name.
  MCP needed its own hook (`McpBackend::record_tool_call`), because from the HTTP layer every
  agent call is `POST /mcp` and which tool and index are in play exist only inside the
  dispatcher — the same host-owns-the-policy split used for authorization and rate limiting.
  Off by default, with a posture row that says so. 14 unit tests and 9 integration tests
  against a real node with three keys.
- **`cameodb-bench`, a latency harness** (`crates/bench`, not shipped). Reports
  p50/p90/p95/p99/p99.9 for writes and searches, the node's own `took_ms` beside the
  client-observed figure so the gap shows queueing rather than query cost, and per-worker job
  counts, core placement and dispatch counters over the measured window. Closed-loop, and it
  says so: compare runs at equal concurrency rather than reading the percentiles as an SLA.
  `scripts/testing/load-test.sh` remains as a smoke test but is now marked not to be quoted —
  it forks `curl` per request and times it in bash, so its latencies are process spawn.
  The harness doubles as a worked example of the client SDK: it depends on `client` and never
  on the server crate, and issues no request the SDK cannot express. `--mode bulk` measures
  batched ingest per request and reports docs/s, which on a 4-shard node showed batching
  worth ~9× at 50 documents per request and ~24× at 500 against one-per-request writes.
- **`CameoClient::write_document`.** Writing one document was reachable over HTTP but absent
  from the SDK, so any consumer needing it had to hand-roll the request.
- **Every shipped config is now parsed by a test**, and asserted to name no setting no field
  claims and to state all three affinity flags. Nothing checked the files this repository
  ships, which is how two flags stayed missing from all of them for a whole phase.
- **Integration tests for the server, which had none.** `crates/server` carried 160 unit
  tests and zero end-to-end coverage: it is a binary-only crate, so `tests/` has no library
  to link against, and a `NodeOrchestrator` needs a data directory, threads and a socket
  before it does anything — which is why every existing test covers a pure helper.
  `crates/server/tests/node_http_api.rs` starts the built binary as a subprocess on a free
  port with a temporary data directory and drives it through the shipped SDK, so the config
  loader, the routes and the client are the ones that actually ship. Six tests covering
  startup from a config file, write-then-read by id, commit-then-search by content, index
  creation via the listing, and the two contracts below.
  Writing them immediately turned up an API sharp edge worth pinning: `write_document` takes
  an `id` parameter but the document body must *also* contain `id`, and omitting it answers
  **500 Internal Server Error** for what is plainly a client error. Both that and the fact
  that searching an unknown index returns an empty result rather than failing are now tests,
  so neither can change silently.
- **`scripts/validate/artifact.sh`**, checking what a Linux release binary actually links
  against: no interpreter, no `NEEDED` entries, and the hardening that is supposed to be
  there. Every one of those properties is silently droppable — rustc falls back from
  `-static-pie` to `-static` with a warning when the linker refuses it — so "we passed the
  flag" and "the binary has the property" needed to become different claims. Runs in a
  container when the host has no `readelf`, and starts the binary when the host can execute
  it. Wired into `all.sh`.
- [`scripts/validate/`](scripts/validate/README.md): manual validation suite (deps, unit,
  posture, auth, tls, remote-sources, artifact) with a single `all.sh` entry point, plus
  [RELEASE-CHECKLIST.md](RELEASE-CHECKLIST.md). There is no CI by design; this is the gate.
- **`scripts/release/`, a four-stage release pipeline** (`build`, `sbom`, `sign`, `publish`)
  driven by `release.sh --stage`, staging into `dist/<version>/`. The version is read from
  `crates/*/Cargo.toml` and never passed in, so a filename cannot disagree with what the binary
  reports — the previous script carried its own hardcoded `0.2.3` and labelled 0.3.0 packages
  with it. The DEB and RPM now wrap the same binary that ships standalone instead of a
  separately rebuilt one, each stage refuses to run on a tree the previous stage did not
  complete, every signature is verified against the public key downloaders actually fetch, and
  `publish.sh` is a dry run until `--commit`.

- **Docker builds take a corporate CA** through a vendor-neutral `corporate-ca` build secret
  (`--mount=type=secret,id=corporate-ca`, plus `update-ca-certificates` in the first apt-get
  chain), renamed from the previous `zscaler`.
### Changed
- **An orchestrator worker carries eight operations at once instead of one.** The worker loop
  awaited `execute` inline, which made `worker_count` the node's entire operation concurrency
  — and an operation is mostly spent *awaiting* a shard writer rather than burning CPU, so
  the pool sat idle while requests queued. Worth **+65-70% write throughput (4 178 → 6 901-
  7 118 ok/s across two measurement sets) and −64% on p90 (29.30ms → 10.45ms)** on an 8-core
  node at concurrency 64. The width is a constant, not a setting: swept 1/2/4/8/16,
  throughput peaks at 8 and *falls* at 16, with every width-8 repeat beating every width-16
  repeat.
  Read it as a saturation fix. At concurrency 16 against the default 16-worker pool the same
  sweep is flat, because even one operation per worker already covers what the client has
  outstanding; the win starts where demand exceeds `worker_count`.
  The permit is taken *before* the receive, so a saturated worker stops draining its channel
  and the existing backpressure — queue fills, dispatch falls through to a neighbour — works
  unchanged. Shutdown now waits for accepted operations to answer: on the pinned path the
  loop is the argument to `block_on`, so returning would drop the worker's runtime and cancel
  in-flight work, handing those callers a dropped channel instead of a reply.
- **The CPU affinity flags are documented and measured, and the recommendation is to leave
  them off.** `shard_affine_dispatch` and `worker_core_affinity` were absent from every shipped
  config and from `docs/CONFIGURATION.md`; both are now stated explicitly, with what they cost.
  Measured with `cameodb-bench` on an 8-core Linux node, three repeats per arm:
  shard-affine dispatch costs 13-20% of write throughput at concurrency 8, 16 and 32 and
  roughly doubles write p90, and after workers went eight operations wide it still costs 24% at
  concurrency 64 — default's worst repeat beat every affinity repeat. Pinning the workers on
  top adds nothing to writes and takes a further 11-15% off search throughput with p99 roughly
  doubled. `writer_core_affinity` measured neutral and stays on.
  The cause is the constraint itself rather than the pinning, which the width change above was
  expected to absolve and did not: a shard's jobs may only run on `S % worker_count`, so skew
  idles workers while their neighbours queue, and round-robin cannot be unlucky that way.
  Searches confirm it from the other side — affine dispatch is neutral for them, since they
  dispatch round-robin regardless. No default changed; what changed is that the choice is now
  visible, evidenced, and explained by a reason that survived a test meant to overturn it.
- **`docker/cameodb-docker.toml` shipped `search_threads = 16`** — double the code default,
  on containers typically given 4-8 cores. It now ships the default 8, with the sizing rule
  written next to it. The read pool shares cores with the pinned shard writers, so allowing
  more concurrent searches than there are cores moves queueing from the pool into the kernel
  and charges the write path for it. Measured on an 8-core node under simultaneous read and
  write load, 16 was worse than 8 on every axis — search p99 15.44ms vs 13.46ms, write
  throughput 1 776 vs 1 895 ok/s — and several times less predictable run to run.
- **Mixed read/write load is now measured, and documented.** Every performance figure this
  project had published was taken with writes alone or searches alone. Run together on an
  8-core node, each drops by roughly half (writes 4 074 -> 1 776 ok/s, searches 5 880 ->
  3 284) **while one and a half cores sit idle** — so the loss is not capacity.
  It is also not core placement, which is worth stating because the obvious fix is to
  isolate readers from writers: unpinning the shard writers changes nothing (1 758 vs
  1 776 ok/s), and partitioning cores would take them from searches, the only CPU-bound
  party here, to give them to writers that spend their time blocked in `fsync`. What the
  measurement does show is the cost of a durable commit tripling under read load —
  ~4.6ms to ~12.5ms — because segment reads contend with WAL fsync for IO and page cache.
  `wal_sync = false` recovers +86% of write throughput under the same load.
  Recorded in ROADMAP "Mixed read/write load, measured".
  A **bounded linger before commit was built to exploit this and then removed**: the writer
  already merges every queued write into one transaction, but commits whatever is queued at
  that instant — about 2.5 writes — so waiting briefly for more looked like free
  amortisation. Measured at 200/500/1000µs against a no-linger control, it produced nothing
  distinguishable from noise at c16 or c64. The arithmetic explains it: only ~0.05 writes
  arrive at a given shard during a 200µs window (~0.18 at c64), and a closed-loop client
  cannot issue the next write until this one is answered — so the writer would wait for
  writes that cannot arrive until it stops waiting. The negative result and its precondition
  (an open-loop load generator) are recorded rather than the code.
- **`build-musl.sh` builds in a container by default, and both architectures.** It was
  x86_64-only and always used `cargo zigbuild`, which produces a *less* hardened binary than
  the published image: zig's linker does not advertise `-static-pie`, so rustc silently falls
  back to `-static` and the result is fully static but loads at a fixed address. The script
  now prefers a Linux container matching the target architecture — the same toolchain the
  Dockerfile uses — takes an arch argument (`x86_64` | `aarch64` | `both`), keeps zigbuild as
  the no-Docker fallback, and checks what it produced instead of assuming. Documented, with
  the aarch64 caveats, in `docs/BUILDING.md`.
- **The Dockerfile's manual `rust-std` fallback works.** It runs when `rustup component add`
  cannot reach the target, and both halves were wrong: the download URL carried a date prefix
  the canonical path does not use, and the tarball was extracted without `-J` or
  `--strip-components=1`, so `install.sh` was never where the next line looked for it.
- **`.cargo/config.toml` is tracked.** `.gitignore` excluded the whole `.cargo/` directory, so
  the file carrying the musl link flags, the hardening flags and jemalloc's page size existed
  only on machines that happened to have it: a fresh clone built release binaries with none
  of them, silently, and nothing in the tree said so. Now only credentials are ignored.
- **`.cargo/config.toml` covers `aarch64-unknown-linux-musl`**, which had no section at all
  and so got none of the hardening x86_64 gets. It deliberately does *not* set
  `relocation-model=pie`: static-pie is broken on that target — forcing it links and then
  segfaults before `main`, on a hello-world crate with no dependencies — which is why rustc
  defaults it to `-no-pie`. aarch64 binaries load at a fixed address as a result; the reason
  is recorded next to the flags and reported as a SKIP by `artifact.sh` so it resurfaces if
  the toolchain is ever fixed. Also documents that `JEMALLOC_SYS_WITH_LG_PAGE = "12"` fixes
  jemalloc to 4 KiB pages, which aborts at startup on aarch64 hosts configured with 16 KiB or
  64 KiB pages — fine for the platforms currently targeted, a decision to revisit before
  shipping aarch64 packages to distros outside them.
- **Shard-affine dispatch no longer collides.** Worker selection and writer-thread pinning
  both hashed the shard id, and the hash domain (the shard set) is smaller than the core
  count: with the shipped defaults — 4 shards, 8 cores — 40 affine writes reached 3 of 8
  workers and two shards' writer threads shared a core. Both now derive from a dense
  per-shard ordinal, so the same run reaches one worker per shard with one writer per core.
  Searches are unaffected; they round-robin the whole pool as before.
- **Worker sizing and thread pinning count the same cores.** Sizing read
  `available_parallelism()` while pinning indexed `core_affinity::get_core_ids()`. Under a
  cgroup CPU quota those disagree — `docker --cpus=4` on a 32-core host reports 4 and 32 —
  so the co-location the design exists for silently stopped holding. A single `CoreLayout`
  now reconciles them.
- **Keyed operations skip the coordinator.** Every write and every search took a mailbox
  round trip to a single actor to ask where to route, in front of a worker pool built to
  avoid exactly that. A keyed operation whose shard is local is now decided from the
  published routing ring and shard placement, both already in hand. Unkeyed operations
  (searches) still ask — that decision depends on cluster size.
- **`GET /_admin/workers` reports pinning outcomes, not requests.** It previously showed
  `pinned: true` and a `core_id` per worker on hosts where every `set_for_current` call had
  failed, which is every call on macOS. `pinned` is replaced by `pinning_requested` plus
  `pinned_workers`; `hash_aligned` is now `core_aligned` (there is no hash any more); each
  worker carries both `target_core_id` and the `core_id` it actually took; and a new `shards`
  section reports per-shard ordinal, requested core, taken core, and whether the shard is
  serving.
- **`[search] supervisor_timeout_secs` was silently ignored.** The idle-commit supervisor read
  `CAMEODB_SUPERVISOR_TIMEOUT_SECS` from the environment directly rather than from the config,
  so the setting in a config file and the `--supervisor-timeout-secs` flag both did nothing —
  the environment variable appeared to work only because it bypassed the config system
  entirely. It now comes from the config, which still maps that variable onto the field, so
  the env var keeps working and the file and flag start working. Its doc comment also claimed
  a default of 10 while the code used 5; the code was right.
- **The client SDK's worker-report type went stale when the node's field names changed.**
  `AdminWorkersResponse` still required `pinned` and `hash_aligned`, so `cameodb client admin
  workers` would have failed to parse a report from the node it shipped with. Every field is
  now `#[serde(default)]`: a client and a node version independently, and a renamed or added
  counter should degrade to a zero rather than take down the whole report. Covered by tests
  that parse both the current payload and a sparse one.
- **`scripts/validate/auth.sh` file-mode checks were broken on Linux.** They tried BSD `stat -f`
  first and fell back to GNU `stat -c`, but GNU `stat` reads `-f` as "filesystem", takes the
  format string as a filename, still exits 0 for the operand that existed, and returns a
  paragraph of filesystem info — so the fallback never fired and the comparison failed against
  files that were correctly 0600. Order reversed; macOS rejects `-c` cleanly, which is what
  makes GNU-first safe on both.
- **Hot-path logging moved to `debug`.** One search at `RUST_LOG=info` emitted seven lines —
  two per-request routing lines from the coordinator, a handler line carrying the caller's
  query text, and one `No tantivy reader found` warning *per shard* for the normal case of an
  index with no commits. A write and a search now emit none.
- **Single TLS stack.** The client moved from native-tls/vendored OpenSSL to
  `reqwest/rustls-no-provider`. `rustls-platform-verifier` uses the OS trust store, which
  is what native-tls provided and what a corporate CA requires — verified against
  `dl.cameodb.com` and other real sources. Vendored OpenSSL and `aws-lc-rs` are gone from
  every build path, so musl and Windows cross-builds no longer need a C toolchain for TLS.
  The `client/native-tls*` features were removed; build invocations no longer pass them.
- **Default bind is now `127.0.0.1`** (was `0.0.0.0`). A reachable bind additionally
  requires a declared profile.
- **Default `cors_allowed_origins` is now `[]`** (was `["*"]`). CORS governs browsers only,
  so this costs API and MCP clients nothing; `"*"` is accepted only under `local`. An empty
  list is no longer a config error.
- Cluster PSK is held in a `ClusterPsk` newtype that redacts its `Debug`, is never
  serialized, and zeroizes on drop. Format validation lives in `load_psk()` alone, which
  `validate()` now calls, so a config that validates is one the swarm can start with.
  `psk_file` permissions are checked, and a PSK combined with a `/quic-v1` address is
  rejected at config time (`pnet` wraps TCP only).
- Every index path is built through `HybridStore::index_dir`, including internally sourced
  names, so the traversal guarantee has one construction site.
- Renamed the cluster messaging `default_max_concurrent_requests` to
  `default_messaging_max_concurrent_requests` to distinguish it from the HTTP knob.
- `deny.toml`: advisory exceptions carry `review-by` dates that `deps.sh` enforces; added
  `CDLA-Permissive-2.0` for the Mozilla CA bundle shipped via `rustls-platform-verifier`.

### Fixed
- **Writes to an index with no schema returned 500.** The worker pool's engine holds `ArcSwap`
  snapshots, so it can read a schema but not evolve one — that needs the actor. It signalled
  this by returning a sentinel error, and the caller, which had already moved the op into the
  worker job, had nothing left to retry with and surfaced the sentinel to the client instead.
  Since a new index has an empty schema, *every* first write to an index failed. The engine
  now hands the op back (`WorkerOutcome::UseActor`) and the caller retries it on the actor,
  with no clone on the fast path. Creating an index by writing to it works again.
- **Auto-created indexes were write-only.** Fields inferred when an index is first written
  were marked non-indexed, so documents went in and nothing but `id` could find them again —
  permanently, because a tantivy schema is fixed at index creation and nothing promotes a
  field afterwards. Fields discovered at creation are now indexed (and, as before, not
  stored: hits are rebuilt from redb). Fields that arrive later stay unindexed, which is the
  only thing tantivy allows; they exist for redb/tantivy schema parity. The bundled client
  already applied this rule before PUTting a detected schema, so `cameodb data load` was
  unaffected — the two now agree instead of one compensating for the other.
- **The initial schema was never persisted, and fields past the sampling limit were dropped.**
  Sampling filled the in-memory schema, which made the evolution stage — the only thing that
  wrote to storage — decide there was nothing new, so the storage layer re-derived its own
  schema from the document. Two more places recomputed "is this initial creation?" from
  `fields.is_empty()` *after* sampling had filled it, reading false on exactly the call where
  it was true; one of them selected a validator that does not report new fields, so a field
  first appearing past document 200 of a bulk load never reached the schema at all.

### Security

Two of these affected a published version: the unbounded streaming ingest and the missing HTTP
request timeout, both present in 0.2.3. The rest were introduced and fixed inside this release
cycle — API keys, TLS, the posture gate and restricted CORS are all new in 0.3.0 — so no 0.2.x
node was ever exposed to them, and nothing here calls for a credential rotation.

- **The client's remote-source fetches used the credential-carrying HTTP client.** `CameoClient`
  builds two: one with the API key in its default headers for CameoDB, and one with no
  credential for the schema and data URLs a caller supplies, because those name somebody else's
  host. Four of the five source fetches used the first — `fetch_source_prefix_bytes`,
  `open_csv_source`, `for_each_json_document_in_http_source` and
  `load_data_from_http_json_source_single_pass` — so `schema detect` and `data load` against an
  `http(s)://` source presented the caller's bearer token to that host, in the clear over
  plaintext. The same mix-up left `--insecure-source` with no effect on those paths while
  `--insecure` wrongly governed them, since source trust was being read from the server's
  setting. All five now use the credential-free client. Introduced and fixed inside this
  release cycle — API keys did not exist in 0.2.3, so no published version ever sent one to a
  source host — and recorded here because the guarantee is stated as a feature above.
  `scripts/validate/remote-sources.sh` was the check that caught it.
- **Corporate CA certificates were silently dropped by both compose files.** The `zscaler` →
  `corporate-ca` rename reached the Dockerfiles but not `docker-compose.yml`,
  `docker-compose-cluster.yml` or `docs/BUILDING.md`, and a secret id that does not match the
  one the Dockerfile mounts fails without an error — the build reports "No corporate CA
  certificate provided" and produces an image that cannot reach a TLS-intercepting proxy. All
  of them now use `corporate-ca`, sourced from `CAMEODB_CA_CERT` (default `/dev/null`, so a
  build with no corporate CA needs nothing set). `scripts/build/docker-push.sh` reads the same
  variable; its hardcoded path had also disagreed with the one the docs told you to use.
- **The shipped Docker config could not start.** It declared no `[node] profile` while binding
  `0.0.0.0`, which the posture check refuses rather than guessing at — so the example config
  failed the gate the same release added. Now `profile = "internal"`, which is what a published
  container port actually is, with `cors_allowed_origins = []` to match.
- **`port` under `[network.cluster]` was silently ignored.** The field is `cluster_port`, and
  unrecognised keys were not reported, so every shipped config and the configuration guide set
  a cluster port that had no effect.
- **Unrecognised-key detection reported every `Option` field as a typo.** The schema it
  compared against was built by serializing to TOML, which drops `None`, so `node.profile`,
  `tls.cert_file`, `tls.key_file` and `cluster.psk_file` were all flagged as unknown settings.
- **TLS never worked.** The server panicked on every HTTPS startup — `axum-server/tls-rustls`
  force-enables `rustls/aws-lc-rs` while libp2p-quic enables `rustls/ring`, and rustls 0.23
  refuses to choose between two providers. The panic landed after the startup banner, so a
  failed boot looked like a successful one. Now uses `tls-rustls-no-provider` with `ring`
  installed explicitly at the top of `main`.
- **Streaming ingest ignored every body limit.** `DefaultBodyLimit` only constrains
  extractors, so `POST /api/{index}/document/stream`, which takes a raw `Body`, was
  unbounded: a 150 MB single-line request under a 1 MB configured limit was accepted and
  drove RSS from 44 MB to 889 MB. Added `RequestBodyLimitLayer` (wire bytes) and a
  per-record cap inside the handler.
- **`request_timeout_secs` was never applied to HTTP.** With no timeout, the new
  concurrency guard made denial of service *cheaper*: four uploads at 300 B/s held every
  permit indefinitely and took the node offline, health check included. Added
  `TimeoutLayer`, exempted `/_cluster/health` from the guard, and added `Retry-After` to
  the 503.
- **TLS lost graceful shutdown.** The drain signal only reached the plaintext listener, so
  every TLS shutdown burned the full 10 s timeout and then cut in-flight requests. Now
  driven by `axum_server::Handle`.
- **Restricting CORS broke browser MCP clients.** `mcp-session-id` was neither an allowed
  request header nor exposed on responses, so the Streamable HTTP transport could not work
  from a browser once origins were restricted.

### Removed
- `CAMEODB_ACCEPT_INVALID_CERTS`, replaced by `--insecure` and `--insecure-source`.

### Migration
- Configs binding a non-loopback address must add `[node] profile = "..."`.
- Configs with `cors_allowed_origins = ["*"]` must list explicit origins or use `[]`, unless
  the profile is `local`.
- `CAMEODB_ACCEPT_INVALID_CERTS` no longer does anything. It governed both connections, so
  replace it with `--insecure` for the connection to CameoDB, `--insecure-source` for a remote
  schema or data URL, or both.
- Build scripts passing `--features client/native-tls-vendored` must drop the flag.
- Docker builds passing the `zscaler` build secret must pass `corporate-ca`.

---

## [0.2.3] - 2026-06-30

### Added
- MCP Streamable HTTP transport mode alongside existing SSE transport
- Worker pool statistics endpoint (`GET /_admin/workers`) with per-worker and dispatch metrics
- Admin CLI commands for worker stats (`cameodb admin workers`)
- Shard-affine worker dispatch: route operations targeting the same shard to the same worker
- Hash-space alignment between worker pool and writer thread pinning
- Pinned worker runtimes: dedicated `current_thread` tokio runtimes per core when all affinity flags enabled
- Configurable Tantivy merge thread count via `StorageConfig.merge_num_threads` (default: 1)
  - Implemented via `IndexWriterOptions::builder()` with explicit `num_merge_threads()`
- Per-index memory stats (`memory_mb` field) in `/_indexes` response
- Admin memory module extracted to `crates/server/src/admin/memory.rs`
- `--force` flag for aggressive jemalloc purge bypassing decay timers
- Cross-node field-sort merge with date normalization and i64 key support
- `limit 0` as count-only query mode
- Inline query sort modifiers in search syntax

### Changed
- Upgraded kameo to 0.22, yamux to 0.14, tikv-jemalloc to 0.7
- Removed `axum-extra` dependency (inlined functionality)
- Upgraded Rust toolchain to 1.95
- Migrated cluster state serialization from bincode to JSON
- Use lenient query parsing in storage layer
- Restrict default search fields to text types only
- Upgraded core dependencies to latest versions

### Fixed
- Corrected WAL checkpoint semantics and index initialization races
- Fixed two-phase index warmup with persisted recovery metadata
- Stopped reloading readers twice per commit and warming discarded segments
- Fixed read/write pool sizing and serialized index deletion
- Corrected sequence counter initialization (Tantivy descending sort key inversion)
- Fixed federated search document sort and projection for MCP agents
- Preserved projection field order and expanded sort capabilities

---

## [0.2.2] - 2026-03-20

### Added
- MCP server integration for AI agent search capabilities
  - 6 MCP tools: `search_index`, `search_indexes`, `get_index`, `validate_query`, `get_index_stats`, `list_indexes`
  - MCP prompts capability with `cameodb-orchestrator` skill for agent context injection
  - 4 resource URIs for index exploration (indexes, metadata, schema, stats)
  - Spec-compliant SSE transport with session lifecycle management
  - Direct HTTP JSON-RPC transport mode
  - Field-type-aware query validation with syntax reference and "did you mean" suggestions
  - Compact field list and deduplicated query hints in index metadata
- Transparent gzip and zip compression support for all data sources
- Sort support for search queries with inline syntax and JSON payload options
- Inline query modifiers applied to MCP search tools
- Graceful MCP server shutdown with session cleanup
- Release build profile with thin LTO and reduced codegen units
- Comprehensive query syntax reference in MCP README

### Changed
- Upgraded workspace dependencies to latest stable versions
- Restructured MCP index metadata responses (removed schema, added compact field display)
- Streamlined Docker build configuration with unified `release-docker` profile
- Upgraded Rust toolchain to 1.94
- Improved Docker CA certificate handling with conditional corporate proxy support

### Fixed
- Corrected sequence counter initialization by inverting Tantivy descending sort keys
- Ensured all CSV fields are marked as indexed during single-pass data loading

---

## [0.2.1] - 2026-01-17

### Added
- Interactive CLI shell with rustyline-based completion, history persistence, and field-aware query suggestions
- CSV/TSV schema detection and bulk data ingestion with delimiter auto-detection
- Tab completion for schema, data, delete, and connect commands
- File path completion for data loading commands
- Interactive delete command with confirmation prompt and `--delete-schema` flag
- Connection management with `connect` command in interactive REPL
- Comprehensive JSON/JSONL/NDJSON support with automatic format detection and schema inference
- True end-to-end search streaming with incremental NDJSON response delivery
- Incremental NDJSON write-stream ingestion with bounded micro-batching
- Bounded top-K merge with score-aware pruning for distributed search results
- Bounded concurrency for scatter-gather search operations
- Field projection for search responses with inline query syntax (`return field1,field2`)
- Query modifier completion and hints for CLI search
- 4-phase graceful shutdown with tiered redb cache sizing and per-shard memory budgeting
- `u64::MAX` guard to sequence counter initialization with corruption detection
- `stream_batch_size` config and CPU-scaled shard hydration concurrency
- Background index warmup with bounded concurrency
- RPM packaging support with systemd integration and cross-compilation
- Cosign signing and verification for release artifacts
- Fingerprint-based schema versioning with pre-computed shadow field cache and routing field auto-detection
- Deterministic shard placement across multiple storage paths with balanced UUID mining
- Index-only Tantivy storage strategy to eliminate redundant field storage (50-80% index size reduction)
- Per-index idle-timeout commit supervision with async RwLock migration
- Parallel schema validation and document routing using rayon for bulk write performance
- Parallel local shard processing in bulk write operations
- Configurable WAL durability with environment variable override
- NDJSON streaming support for search results with per-hit chunked responses
- Brotli compression/decompression support
- CLI client mode with clap-based command interface
- `exact` field type with untokenized string indexing for efficient exact match queries

### Changed
- Migrated from `serde_yaml` to `serde_yml`
- Migrated route path syntax from `:param` to `{param}` for axum 0.8 compatibility
- Disabled default reqwest features and removed OpenSSL dependency from Docker build
- Replaced SHA256 with XXH3 for consistent hashing (improved performance)
- Implemented DHT-based shard discovery and ring reconstruction from persisted state
- Topology subscription pattern for real-time ring updates to orchestrator
- Event-driven cluster metadata persistence and state reconciliation
- Schema-driven field indexing with per-field Tantivy mapping and `fields_cache`
- Early-exit search optimization with local-first result merging and global limit enforcement
- Remote bulk write forwarding with shard-aware routing and XXH3-based routing hints
- Upsert semantics for Tantivy indexing (delete existing documents before add operations)
- Bidirectional shard metadata push to fix race condition between early and late joining peers
- Traffic light health model (green/yellow/red) based on missing node count
- Deterministic node identity from libp2p PeerId with push-based shard synchronization
- Standardized terminology: "bootstrap" → "seed" nodes, "writer" → "indexer" memory
- Reorganized config schema with node identity, network sections, and search defaults
- Parallel reader warmup during node startup using DashMap for concurrent caches
- Smart reader cache refresh strategy after commits
- Index statistics caching with separate fast/full modes and hybrid redb size estimation

### Fixed
- Schema cache staleness by always loading from Tantivy source of truth
- Prevented `id` field evolution during schema updates
- Date parsing robustness with Tantivy DateTime range clamping for out-of-bounds dates
- Self-dial prevention with DNS-to-IP conversion and IPv4 preference for seed node resolution
- Cluster state management with accurate node tracking and health transitions

---

## [0.2.0] - 2025-12-28

### Added
- Distributed actor system with Kameo remote actors and Docker cluster deployment
- Multi-tenant hybrid storage with production-grade optimizations
- Bulk write API with optimized batch processing and shard-aware distribution
- Automatic shard initialization and routing-key based write distribution
- Comprehensive configuration system with TOML/YAML/ENV support
- HTTP API with streaming search and channel-based result aggregation
- MicroshardActor and RouterActor with distributed search
- Index listing API with comprehensive statistics and multi-dataset ingestion support
- Dynamic memory budgets and smart commit strategy for multi-tenant performance
- Solr-style query timing metrics with shard aggregation
- Schema-driven selective indexing with PATCH API and `default_indexed=false` for new fields
- Optimized write path with routing key defaults, zero-copy serialization, and budget caching
- Schema caching in NodeOrchestrator with ordered field serialization
- Deterministic routing key derivation with document ID fallback
- Remote actor wiring and cross-node scatter-gather for distributed operations
- Routing key-based shard lookup and ring distribution tests
- Swarm event wiring to coordinator with shard registration and tracking
- ClusterCoordinator actor with message-based swarm lifecycle management
- Dedicated swarm runtime task with graceful shutdown controls
- Kademlia DHT swarm adoption with config documentation
- NodeOrchestrator `ClientOp` message handler with routing and schema validation
- Cluster-wide coordinated index deletion with single-node routing optimization
- Intelligent shard exchange with generation-based deduplication
- Lightweight index listing endpoint with schema preloading
- Cached directory size calculation with deterministic keys
- Streaming write endpoint and renamed search stream route for API consistency
- DELETE `/api/{index}` endpoint for permanent index deletion
- Environment variable support for node configuration
- Node name in cluster peer information and API responses

### Changed
- Upgraded axum to 0.8 and tower-http to 0.6
- Renamed binary from `server` to `cameodb`
- Standardized data directory path from `cameodb-data/` to `data/cameodb/`
- Replaced string-based field types with `TantivyFieldType` enum
- Enhanced schema evolution with type inference and compatibility rules
- Persisted schema updates to all local shards
- Added support for numeric, date, and boolean field types in schema evolution
- Marked new schema fields as indexed by default during evolution
- Included `id` field in schema evolution and explicit definition in index creation

### Fixed
- Applied clippy lint fixes for Rust 2024 compliance

---

## [0.1.0] - 2025-11-21

### Added
- Initial CameoDB implementation with hybrid storage and distributed topology
- Hybrid storage engine combining redb (KV store) and Tantivy (full-text search)
- Microshard architecture: each shard contains both a redb file and Tantivy directory
- Sequence ID tracking and WAL (Write-Ahead Log) for durability and recovery
- WAL replay with `get_last_indexed_seq`/`recover_index` and automatic recovery on index open
- Shadow field replacement with O(1) HashSet lookup
- Automatic index warmup on startup with recovery procedures
- Kameo-based actor system for shard management with `MicroshardActor`
- `StorageCommand` enum for thread-safe operations
- Writer thread pattern for async/sync isolation
- Consistent hashing ring for node distribution
- Basic HTTP API with search, write, and bulk operations
- Configuration system with TOML support
- Development scripts and tooling
- Project structure with workspace crates: `cluster`, `storage`, `server`, `client`
