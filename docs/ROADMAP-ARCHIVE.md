# CameoDB Roadmap — Archive

[ROADMAP.md](../ROADMAP.md) holds the plan and everything still open; this file is where an item goes once it
is ✅ Done. It keeps the heading and the ID the
item was filed under, so `ROADMAP F7` in a code comment resolves here or there. Two parts: the **delivered items**
moved out of the active groups, under the group they had, and the **phase history** — the original write-ups of
the phases, the measurements and the settled decisions.


Delivered work, kept in full rather than summarised away. Three kinds of entry earn their
place here beyond the record of what shipped:

- **Measurements**, so a claim about performance can be checked against the run that produced
  it rather than repeated from memory.
- **Rejections** — things built and removed, or designed and turned down. Each says why, so
  the reasoning that produced them does not produce them again.
- **Corrections**, where an item's own premise turned out to be wrong. Those are the entries
  most worth reading before opening adjacent work.

# Part I — Delivered items

## L. Post-0.3.4 review — preparing the next cycle ✅ Done

Reviewed 2026-09-08 against the 0.3.4 cut: the 37 commits since v0.3.3 (~6,980 insertions, of
which ~3,430 are non-test) read end to end, plus a workspace-wide posture audit. The verdict on
the release is that it stands — the panic containment is layered and each layer is tested,
including against the built binary; the correctness fixes (checkpoint ordering, the schema
tombstone, the parser whitespace fold, the bounded SSE channel) are root-cause fixes rather than
symptom patches. Nothing below is a defect in what 0.3.4 changed.

What the review found instead is what surrounds the changes: four small defects adjacent to
them, the remainder of the security surface the hardening did not reach, and a structural fact
that has been true for three releases and gets more expensive each one — every 0.3.3 and 0.3.4
fix had to be made inside one of five files, four of which are above 2,800 lines.

**The splitting rule for L11–L13, agreed 2026-09-08:** few files, grouped by feature and
architectural meaning — related changes should land in one file, occasionally split across two
or three. No per-function-family fragmentation: a module split that leaves you hunting twenty
files for one call chain has traded one readability problem for another. Where a file legitimately
stays large (the orchestrator's dispatch core), that size is a statement about what the code is,
and is kept together deliberately.

**Why this is one group and not scattered across C, G and H.** The items come from one review,
answer one question — *what does the next development cycle inherit* — and are sequenced
together ([L20](#l20--the-retrospective-and-the-sequence-into-the-next-cycle)). They are held
here, untouched, until 0.3.4 has settled and been delivered. What happens then is also part of
the group: a retrospective over the 0.3.3/0.3.4 stability-and-security cycle, whose output is
the goal set for the cycle after it — which of these items becomes the next phase, in which
order, and which are deliberately not taken up.

Fidelity note: the line numbers were read on 2026-09-08 and will drift; the named functions and
the shapes are the durable part.

### L1 — Size-cache invalidation by substring evicts neighbouring indexes

**Defect.** ✅ **Done** 2026-09-08. Cache re-keyed from the formatted
`{shard}:{fast|full}:{index}` string to a `(include_data_size, index)` tuple, with one
`invalidate_size_cache` helper removing both flavours exactly at the two (identical) old
`retain` sites — the helper also absorbed two of L3's nine poison-unwraps. Covered by the
regression test `invalidating_one_indexs_cached_sizes_leaves_its_neighbours_alone` in storage,
and `cargo check --workspace` green.

**Original entry.** `index_size_cache` was keyed by the formatted string
`{shard}:{fast|full}:{index}`, and both invalidation sites (`storage/src/lib.rs` ~5402 and
~7138) evict with `key.contains(&format!(":{}", index))`. Committing or deleting index `a`
therefore also evicts the cached sizes of `ab`, `aa`, `ba` and anything else containing the
substring — silent cross-index eviction, invisible to every test because a cache that misses too
often still answers correctly. Key the cache by a `(mode, index)` tuple instead of a formatted
string; the lock-poison unwraps on the same lines belong to L3.

### L2 — `get_highest_indexed_seq` returns a value its own comment calls wrong

**Defect.** ✅ **Done** 2026-09-08. The unreadable-checkpoint branch now returns a new
`StoreError::CorruptIndex` (the scan orders on the `_seq` fast field but the top document carries
no stored `_seq` value to trust), which `checkpoint_seq` propagates and `recover_index` turns
into a failed index open — the posture its own comment already stated. Covered by the regression
test `a_checkpoint_scan_it_cannot_read_fails_instead_of_lying` in storage (a fast-but-not-stored
`_seq` drives exactly that branch: the sort key exists, the stored read finds nothing), full
`cargo test -p storage` and `cargo check --workspace --all-targets` green.

**Original entry.** The unreadable-checkpoint branch in `storage/src/lib.rs` (~3805–3813)
logged an error and returned an `Ok` carrying what the comment itself called a *wrong* value
(`u64::MAX - inverted_sort_key`-style reconstruction). Every caller treats the answer as truth —
the right shape for "this should never happen" is `Err`, so the path cannot silently seed a
replay window from a number nobody can trust.

### L3 — Poison panics, nine sites, inconsistent with the unwind posture

**Defect.** ✅ **Done** 2026-09-08. Every remaining `.lock().unwrap()` on the three mutexes now
recovers with `unwrap_or_else(|poisoned| poisoned.into_inner())` — four on `index_size_cache`
(`storage/lib.rs` `shutdown`, `invalidate_size_cache`, both ends of `batch_measure_all_indexes`;
the fifth and sixth cache sites were already absorbed by L1's re-keying), three on
`writer_monitor_handle` (spawn and both ends of `shutdown_writer` in `node_orchestrator.rs`) and
one on `runtime_join_handle` (`swarm/mod.rs` `wait_for_shutdown`). Covered by the regression
tests `a_poisoned_size_cache_does_not_poison_the_calls_that_follow` (storage) and
`a_poisoned_join_handle_slot_does_not_poison_shutdown` (server), both of which poison the mutex
through a real panic before the call; full `cargo test -p storage`, `cargo test -p server` and
`cargo check --workspace --all-targets` green.

**Original entry.** The release chose `panic = "unwind"` so a contained panic costs one
request — but nine `.lock().unwrap()` sites panic again on a poisoned mutex: five on
`index_size_cache` (`storage/lib.rs` ~3705, 5402, 7137, 7708, 7788), three on
`writer_monitor_handle` (`node_orchestrator.rs` ~4900, 5035, 5049) and one on
`runtime_join_handle` (`swarm/mod.rs` ~133). Everywhere else the codebase recovers with
`into_inner()` (`audit.rs`, `session.rs`). One poisoned stats or shutdown call currently makes
every later one panic. Make the nine match the rest.

### L4 — The `unsafe impl Send/Sync` on `HybridStore` is redundant-or-unsound

**Defect.** ✅ **Done** 2026-09-08. The two `unsafe impl` lines were deleted, and the compiler
proves `Send + Sync` for `HybridStore` on its own — `cargo check --workspace --all-targets`,
full `cargo test -p storage` and `cargo test -p server` all green, so the impls were dead weight
and not load-bearing for any thread-safety claim.

**Original entry.** `storage/lib.rs` ~7906–7908 hand-implements `Send`/`Sync` with a
comment claiming every component is already `Send + Sync`. If the comment is true the impls are
dead weight and the compiler will prove it when they are deleted; if it is false the impls are
unsound. Either way, remove them.

### L5 — Legacy-SSE work outlives its request and bypasses the guards

**Security, medium.** ✅ **Done.** The per-session bound is `max_in_flight` on
`SessionLimits`, enforced inside `McpSession::start_request` — the check and the map insert
run under the one lock, so a refusal cannot race a registration. A session at its bound gets
`429 Too Many Requests` with `Retry-After` on the POST itself (`in_flight_refusal`), the same
admission shape the HTTP guards make; notifications are exempt because their spawned task is
trivial (a notification is answered with silence before any dispatch). The number is
configurable as `mcp.max_in_flight_per_session`, default **32** — past what an agent's
parallel calls reach for, since the bound exists for the loop that does not stop. `0` is
refused at load. Covered by `a_session_refuses_past_its_in_flight_bound_until_one_finishes`
(refusal at the cap, slot freed when a task's guard drops, bound holds again).

The `tool_calls_per_minute` default stays `0`, deliberately: `ratelimit.rs` documents that an
upgrade must not start refusing calls it used to serve, and the in-flight bound is what
bounds the runaway-loop case the finding names — a non-zero rate would change behaviour for
every existing deployment without being the fix this item needed.

**Original entry.** Every `POST /mcp/messages` `tokio::spawn`s the full
`handle_rpc_request` and answers 202 (`mcp/transport.rs` ~295–326). The concurrency semaphore
(`routes.rs` ~100–119) releases its permit at the 202, the timeout never applies to the work,
and the MCP rate limiter is inert by default — so one session can hold an unbounded number of
concurrent searches and the per-session in-flight map grows with them. Bound per-session
in-flight requests, and consider a small non-zero default for `tool_calls_per_minute`: the
threat model in `ratelimit.rs` already names the runaway-agent-loop scenario this is open to.

### L6 — A `GET /mcp` listening stream without a session is unbounded

**Security, medium.** ✅ **Done.** Refused rather than capped: `streamable_listen_handler` now
requires the `MCP-Session-Id` header and answers `400` (`anonymous_listener_refusal`) when it
is absent. Capping anonymous listeners was the alternative; refusing is the honest answer
because the stream carries keep-alives and nothing else — the server never initiates requests —
so a session-less one could only ever occupy a connection, and a client handed the refusal
learns to `initialize` first. `ListeningStream`'s guard is a `ListenerGuard` rather than an
`Option` — a stream now always belongs to a session. Covered by
`a_listening_stream_must_belong_to_a_session` in `mcp_federated` (anonymous → 400, unknown →
404, live session → 200).

**Original entry.** A `GET /mcp` with no `MCP-Session-Id` is answered with an
infinite keep-alive stream (`mcp/transport.rs` ~481–516). It creates no session (so
`max_sessions` never bounds it), holds no semaphore permit and no timeout (both end when the
headers stream), and repeats per connection. Refuse pre-`initialize` listeners, or cap a global
anonymous-listener count.

### L7 — MCP tool errors leak what HTTP deliberately masks

**Security, medium.** ✅ **Done** 2026-09-19. Tool failures now travel as a typed
`ToolError{Caller, Internal}` end to end — `McpBackend`'s every method returns it, the tool
dispatcher raises `Caller` for the refusals it owns (arguments, bounds, scope, unsupported
names), and `server/mcp/diagnostics.rs::tool_error` classifies a routing error by
`RemoteVerdict`: `BadRequest`/`NotFound` keep the message written for the caller;
`Unavailable`, `SchemaRequired` and `ServerFault` are masked. `rpc.rs` answers with
`into_response_text()` — caller text verbatim, internal as `Internal server error`, the same
mask HTTP puts on a `500` — while `record_tool_call` audits `detail()`, so the operator's
record keeps what the caller cannot see. The federated `errors` array is masked per entry the
same way, since it rides inside a successful result. Tests pin each verdict arm, the
envelope-level mask, and the caller passthrough.

**Original entry.** `rpc.rs` ~329–338 put any tool error verbatim into the response text, and
`server/mcp/search.rs` forwarded `OrchestratorError::to_string()` — shard and storage
diagnostics, forwarded peer fault text — while the HTTP layer masks exactly this class on 5xx
([C7](#c7--a-500-printed-the-nodes-internal-error-text) closed this on HTTP; MCP had no
equivalent).

### L8 — The streaming-ingest error vector grows one string per bad line

**Security, medium.** ✅ **Done** 2026-09-08. `write_stream_handler` now collects its reasons
through a `BoundedErrors` helper that keeps the first `MAX_LISTED_STREAM_ERRORS` (100) and
counts the rest, and the response carries `errors` (the listed) plus a `suppressed_errors`
count. The accounting arithmetic (`written + listed + suppressed == documents`) is unchanged,
so the `debug_assert!` and the partial-vs-ok status still hold. Covered by the regression test
`a_stream_of_bad_lines_reports_a_bounded_number_of_reasons` in `node_http_api` (5 000 garbage
lines → ≤100 listed reasons + a 4 900 suppressed count), the existing stream tests still green,
full `cargo test -p server` and `cargo check --workspace --all-targets` clean.

**Original entry.** `write_stream_handler` (`http_server/write.rs` ~259–341) pushed one
formatted error per oversized or unparseable line into a `Vec<String>` unbounded within the
request. The wire body limit (~128 MB) caps the input, not the amplification: 2-byte garbage
lines become tens of millions of serde error strings, all held at once and then serialized
whole into the response. Keep the first N reasons plus a count of the rest — the NDJSON
error-reporting contract survives that. Sits beside
[C5](#c5--a-decompression-cap-on-the-streaming-ingest-path), which bounds the same path's
*input* amplification.

### L9 — A `Writer` key can mint indexes

**Security, medium.** ✅ **Done.** Posture decided: implicit creation is now a config gate —
`security.implicit_index_creation`, default `true`, so upgrades keep today's behavior. The
refusal sits at the one place minting is decided: the `NoneHeld` arm of
`staged_schema_validation`, where sampling has confirmed no schema exists anywhere — a
`Validation` error naming the remedy (`PUT /api/{index}/_config`, the `index-admin` route).
Adopting a peer's schema or applying a forwarded `schema_body` is *not* gated: those apply an
existing declaration rather than mint one. `SecurityConfig` lost its derived `Default` for a
manual one (`derive` would have defaulted the bool `false`, silently inverting the gate on
`..Default::default()`); the plumbing is `CameoDbConfig → NodeConfig → engine`, the same route
`default_search_limit` takes. The capability reference now documents both postures: `write`
includes minting indexes unless the gate is off. Tests: parse/default test in `config/tests`,
and an end-to-end test proving a write to an unknown index is refused `400` with the gate off,
that explicit `_config` creation still succeeds, and that the subsequent write lands.

### L10 — The low findings, in one place

**Security, low.** ✅ **Done** 2026-09-08. Five of six items fixed; the sixth is a
documentation finding:

- `mcp/transport.rs` `caller()`: now warns on every request that arrives with no authz
  extension, so a trust boundary that fails open is no longer silent. The permissive default
  is kept (security-off is the intended state it represents), but the `warn!` is load-bearing.
- `http_server/health.rs`: the anonymous health check now returns from local liveness atomics
  only — the coordinator actor round-trip moved below the `!identified` early return, so a
  health flood no longer becomes mailbox pressure.
- `routes.rs` `fallback_handler`: echoes `uri.path()` only, not `uri.to_string()` — the query
  string (which may carry tokens) no longer reaches the response body the trace layer logs.
- Index-name validation: `validate_index_name` is now `pub(crate)` and called in the `authorize`
  middleware on every request whose classified route carries an `{index}` segment, so the strict
  check `PUT /_config` always had is the one every write, search, and admin route gets. The
  fault-injection trap index names were renamed to pass it (`__fault_panic_write_op__` →
  `fault_panic_write_op`, `__fault_kill_writer__` → `fault_kill_writer`).
- `serde-saphyr` / `hickory-proto`: **confirmed — there is no CI.** The project has no
  `.github/workflows/` directory; `cargo deny check` and `cargo audit` run only via the manual
  `scripts/validate/deps.sh` gate, which skips both tools when absent and still passes. The
  `review-by 2026-11-01` exceptions in `deny.toml` are not checked automatically. This is a
  decision item for the retrospective in [L20](#l20--the-retrospective-and-the-sequence-into-the-next-cycle),
  not a code fix.
- HTTP search routes: `search_handler` and `search_stream_handler` now call
  `state.tool_limiter.check(key_id, 1)` — the same per-key token bucket the MCP surface uses,
  keyed by the same `key_id`, off by the same default (`tool_calls_per_minute: 0` →
  `Verdict::Allow`). A refused caller gets a 429 with a retry-after.

Full `cargo test -p server` (275 unit + 56 node_http_api + all integration suites including
panic isolation), `cargo test -p cameodb_mcp`, and `cargo check --workspace --all-targets` green.

**Original entry.** Six items, each a few lines to fix:

- `mcp/transport.rs` ~85–87: `caller()` fails open to `McpUnrestricted` when the authz extension
  is absent — unreachable today, wrong default at a trust boundary. Warn loudly or refuse.
- `http_server/health.rs` ~76–82: an anonymous health check still pays a coordinator actor
  round-trip while being deliberately semaphore-exempt — a health flood becomes mailbox
  pressure. Anonymous callers need only the local liveness atomics.
- `routes.rs` ~295–303: the fallback 404 echoes the raw URI, query string included, into a body
  the trace layer logs in full — while the audit layer takes care to strip it. Echo the path
  only.
- Index-name validation is two-tier: strict on `PUT /api/{index}/_config`
  (`catalogue.rs`), lax on write/search (`resolve_index_dir` blocks traversal, nothing
  else). One shared validator on every path.
- `serde-saphyr 0.0.28` is a very young parsing crate in the operator-config path; the
  hickory-proto advisories ride a `review-by` of 2026-11-01. Both are fine *if* `cargo deny
  check` runs in CI on every PR — confirm it does.
- HTTP search routes have no rate limiter while the MCP surface does
  ([C8](#c8--rest-has-no-rate-limit-and-anonymous-mcp-callers-share-one-bucket) is the same
  item, recorded earlier). Reuse the token bucket keyed per key — off by default, as with MCP.

### L11 — `node_orchestrator.rs` is 13,669 lines and holds four actors

**Decomposition.** ✅ **Done 2026-09-17.** One module containing four actors, a worker pool, an
engine, ~60 free helpers, ~25 wire types and ~90 tests, split by the layout below. The landed
sizes: `mod.rs` 1,131 (module doc, consts, wire and error types, re-exports), `search.rs`
1,373, `shard.rs` 2,096, `router.rs` 1,686, `orchestrator.rs` 6,643, `tests.rs` 3,161. Two
notes beyond the pure move: the single-module privacy model flattened to `pub(crate)` on
items, fields and inherent methods — the visibility the code already relied on — and
`validate_document` became the free function CH10's gate already treated it as, with its three
call sites de-qualified. The directory landed as `node/` rather than `node_orchestrator/` —
the file names already say what each part does — so `crate::node::…` is the import path,
re-exported from the root's `pub use` as before. 319 bin, 56 `node_http_api`, 50
`mcp_federated` and 41 client tests pass; clippy clean.

**Deliberately coarse: a handful of files grouped by architectural role, not one file per
function family.** The point of the split is that a change to one actor, or to the read-side
machinery, happens in one place — not that no file ever exceeds a line budget. Convert to a
directory module — the crate already does this for `http_server/`, `swarm/`, `admin/` — with
`mod.rs` re-exporting so every `use crate::node::…` site compiles untouched:

```
node/
├── mod.rs           (~1,000) module doc (keep the thread-topology essay), shared consts,
│                              every wire/message type, and the error types
├── search.rs        (~1,700) the read-side machinery: merge primitives (this is what CH2
│                              always wanted), validation, sort keys, reason accounting
├── shard.rs         (~1,900) MicroshardActor, the writer thread and its monitor, warmup,
│                              WriterLiveness and ReadPoolHealth
├── router.rs        (~1,600) RouterActor, whole
├── orchestrator.rs  (~5,200) NodeOrchestrator, the engine and the worker pool — the dispatch
│                              core, and deliberately still the big file
└── tests.rs         (~2,300) the unit tests, moved out as one
```

`orchestrator.rs` staying large is the design, not a failure: it is the one place "how a client
operation flows" is read, and grouping beats fragmenting it across per-file quotas. If it keeps
growing *after* the L15/L16 dedup shrinks it, the engine and the worker pool are the natural
next extraction — not a first move. Longest functions to break while there: `handle_broadcast`
(568 lines), `spawn_writer_thread` (350), `orch_bulk_write` (318). Move only, first — the dedup
passes are L15 and L16.

**Amended 2026-09-19 by [M0](#m0--the-architecture-review-and-the-order-of-work).** Two claims
above have since been corrected in place. The flattening to `pub(crate)` was *not* "the
visibility the code already relied on": it was true of the 15 names that cross the boundary and
false of the other ~129, which had been visible to nothing inside the single file — O1 put them
back behind `pub(super)` and named the 15 in `node/mod.rs`. And the next extraction was not the
engine or the worker pool but **admission**, on a different test: not that `orchestrator.rs` had
grown — it had not, 6,649 against the 6,643 it landed at — but that admission is a subsystem
whose invariants are properties of the whole set, which is what F8 cost a production-shaped bug
to establish. The file is 5,782 lines now, beside `admission.rs` (783) and `routing.rs` (172).

### L12 — `storage/src/lib.rs` is 9,961 lines, of which one impl block is 4,460

**Decomposition.** ✅ **Done** 2026-09-19. Five siblings, grouped by what the code *is* — the
pure sections lifted verbatim, then `impl HybridStore` split into a second impl block along the
write/read boundary it already drew:

```
storage/src/
├── lib.rs      (465)   crate docs, StorageConfig, StoreError, SortSpec/SortOrder,
│                       SearchOutcome/QueryValidation, stats + warmup wire types, re-exports
├── query.rs    (970)   the pure query machinery: whitespace/date/prefix/shadow passes,
│                       field-reference scanning, parser preparation, discarded-clause reports
├── schema.rs   (1,683) the data model: FieldDef, IndexSchema, SchemaState, date typing,
│                       document building, WAL/StoredDoc types, tokenizers
├── store.rs    (3,356) HybridStore + the write path and everything that guards it: lifecycle,
│                       get_or_create_index, apply_write/apply_batch, commit and checkpoint,
│                       recovery and warmup
├── search.rs   (1,605) reader pool, read caches, search_documents, validate_query, stats
└── tests.rs    (2,160) the unit tests, verbatim (mod tests keeps its name behind an allow)
```

`lib.rs` re-exports by glob (`pub use query::*` etc.), so every `storage::X` path the ~12
consuming files and all integration tests import resolves unchanged. The long functions moved
whole rather than shrinking — `search_documents` (560 lines) into `search.rs`, `apply_batch`
(376) and `get_or_create_index` (278) into `store.rs`.

Same privacy flattening as L11: items, `HybridStore` fields and the private methods called
across the two impl blocks went `pub(crate)` — the visibility the single file already relied
on — and `use crate::*` carries intra-crate names through the glob re-exports. `search.rs` is
`pub(crate) use`d because it holds no public items; everything it exports is on `HybridStore`
itself.

### L13 — `cli.rs`, `config.rs` and `cluster_coordinator.rs` (5,387 / 2,955 / 2,840 lines)

**Decomposition.** ✅ **Done** 2026-09-19. Three files, same coarse rule — grouped by feature,
tests out:

- `cli.rs` → `cli/`: `mod.rs` (881 — the clap grammar, `run_cli` dispatch, the list/output
  helpers, `pub(crate) use` globs), `ingest.rs` (2,309 — source/compression detection, the
  JSON chunk parsers, schema detection, the CSV/JSON loaders), `shell.rs` (1,660 —
  `InteractiveSession`, `IndexCompleter`, the interactive dispatch), `tests.rs` (383). The
  interactive help is generated now: a `usage` module holds one string per command, the help
  table is built from it, and every `Usage:` error in the dispatch quotes the same strings —
  the hand-written copy had already drifted (it said `search … [limit]` where the grammar is
  `[limit N]`, and the delete error spelled placeholders differently than the help).
- `config.rs` (1,610 — the model, loading, validation) + `config/overrides.rs` (419 — the
  `OVERRIDES` table, `CliOverrides`, unknown-key reporting, the moved-key adoption protocol,
  `cli_help`) + `config/tests.rs` (1,001). The stale module-doc TOML example now names real
  sections (`network.http`, `storage.data_paths`, `search.*`), and the misplaced
  `impl StorageConfig` follows its struct. The `default_*` functions stayed in `config.rs`
  as the `config_defaults!` macro — L19 had already collapsed them, and the serde
  `#[serde(default = "…")]` attributes resolve the names in the config module's scope.
- `cluster_coordinator.rs` → `cluster_coordinator/`: `mod.rs` (12 — decls and re-exports),
  `coordinator.rs` (2,376 — the actor and every handler), `messages.rs` (235 — the ~30 wire
  types, the contiguous block they always were), `tests.rs` (237).

Same privacy flattening as L11/L12: `pub(crate)` on the items, fields and methods the single
files already shared (`Override`'s fields, `CliOverrides`'s lookup methods, the coordinator's
`decide_route`/`rebuild_ring` and fields, the cli cross-file calls). Every `crate::cli::X`,
`config::X` and `crate::cluster_coordinator::X` path resolves through the glob re-exports.

### L14 — `OrchestratorError::Io` is the wire's catch-all, and semantics round-trip through strings

**Simplification.** ✅ **Done** 2026-09-18. The `io::Error` kind channel is gone; three
dedicated variants carry what `ErrorKind` was carrying, and the verdicts were assigned by
reading the sites rather than by the kind they happened to use:

- `Validation(String)` → `BadRequest` — the `InvalidInput`/`InvalidData` sites: a routing
  key the index needs, a document the schema refuses, an id the body did not carry, and
  the shard boundary's `FieldNotFound`/`QueryParser` mapping. `is_caller_error` and
  `verdict` keep their `Io`-kind arms for genuine `io::Error`s from the `#[from]` path.
- `NotReady(String)` → `Unavailable` — "No shards", the not-initialized writer
  channels, store handles and pools, and the absent local orchestrator. These answered
  `500` as `NotFound`-kind `io::Error`s, which reported the node at fault for still
  starting up; `503` is the same "not now, worth retrying" `PeerUnreachable` already
  carries.
- `Missing(String)` → `ServerFault`, preserved — "Local shard {id} not found", "No
  local stores", a routed shard no node owns. Internal inconsistencies, not the caller's
  absence: a `NotFound` verdict would have answered `404` for the node's own internals,
  which is why the sketch's `NotFound` variant name did not survive contact with the
  sites.

Four "remote orchestrator for node {} not found" sites moved to the existing
`PeerUnreachable` — its literal purpose, `500` → `503`.

The `RemoteError` impls shrank to mapping rather than re-derivation: `Validation` ↔
`InvalidInput`, `Missing` ↔ `NotFound`, `NotReady` → `Io` (the microshard wire has no
"not now" kind, and the far side reads a fault as it did before). Inbound,
`RemoteError::InvalidInput` rebuilds `Validation` instead of a kind-tagged `Io` — which
also fixes a hole where a peer's `InvalidData` flattened to `Io` on the way out and
arrived as a `500`. A genuine `io::Error` still keeps its kind through the same mapping.

### L15 — The schema-cache machinery exists three times

**Simplification.** ✅ **Done 2026-09-17.** `get`/`put`/`put_arc` had already become free
functions under CH10; they are now the methods of `SchemaCache`, the `ArcSwap` map behind a
newtype both `OrchestratorEngine` and `NodeOrchestrator` hold as `Arc<SchemaCache>` — so the
version-ordering rule and the delete-path `remove` have one home. "Load schema from the first
shard's store" is `schema_from_shards`/`schema_from_store`, one `spawn_blocking` + verdict
mapping for every reader, and the per-owner `load_schema`/`durable_schema` bodies are one-line
delegations to `SchemaCache::schema_for`/`durable`.

### L16 — `handle_broadcast` and `handle_broadcast_streaming` are one fan-out written twice

**Simplification.** ✅ **Done 2026-09-17.** The shared phase is `broadcast_fanout`: the
counter, `GetKnownPeers`, window widening (`widen_broadcast_op`), the per-peer timeout, the
concurrency cap, dispatch-ordinal tagging and the local+remote join return a
`BroadcastFanout` — the local result and every peer's `(node_id, answer-or-timeout)` in
dispatch order. The local future and the merge stay per-path: the non-streaming merge folds
each response through `push_hits` into `BroadcastStats`; the streaming merge keeps its
source-keyed blocks. Along the way: `StreamingSearchResult` is gone — the fan-out carries
typed results, and the streaming local block no longer drops hits that lack `_score` or
round-trips scores through `f32`.

### L17 — Dead code and stale suppressions

**Simplification.** ✅ **Done** 2026-09-17. Each named item resolved, and the sweep found more
of the same kind along the way:

- `StreamingSearchResult::Local.{shard_id, took_ms}` are gone — `shard_id` was always
  `Uuid::nil()`, `took_ms` was never read. The variant carries only `results`.
- The `new_docs` count threaded through the writer channel — split across callers with
  integer-remainder arithmetic, then discarded by both (`let (sequences, _new_docs)`) — is out
  of `WriteResultsChannel` and `MergedWriteReply`. `apply_batch_and_maybe_commit` still
  computes it; its ~20 test callers keep their signature.
- `GetWorkerStats` deleted outright — no callers, no handler.
- The blanket `#[allow(dead_code)]` / `cfg_attr(not(test), ...)` sites in the orchestrator
  were stripped from types the bulk move made live; the unmasking surfaced exactly one real
  corpse, `MergedWriteReply::Batch`'s op-count field, also gone.
- cli's dead `_extension` parameter went with the `source_extension` helper that existed only
  to feed it; the coordinator's `_inactive_nodes` was already cleaned.
- The broadcast hot path's per-request `info!` — the per-peer loop, the fan-out summary, the
  streaming banner, `try_remote` — is `debug!`.

### L18 — `cli.rs` says the same thing three ways

**Simplification.** ✅ **Done 2026-09-18.** One `JsonIngestPipeline` runs the single-pass
protocol — buffer the sample, name the id field, emit the schema, replay, then batch —
and reports readiness as `JsonIngestEvent`s; the HTTP loader awaits them inline, the
reader loader's blocking producer sends them down a channel to the same
`deliver_json_ingest_event` match. `id_field_rank` + `detect_id_field_index` are the one
ranking; `detect_id_field` and `detect_id_field_name` keep only their different
projections (CSV canonicalizes exact/hash matches to lowercase, JSON keeps the spelling).
`finalize_csv_schema` is the one finalizer, called from `detect_schema_from_csv` and the
loader's `csv_sample_schema`; `CsvIngest` holds the batch state both loader phases write
through. Three fixes fell out: the small-file CSV branch now gets the index-marking and
type hints the "same logic" comment always promised, the loader no longer prints "Schema
was missing" when the index already had one, and an empty HTTP source loads zero
documents instead of erroring — the reader path's existing leniency, unified.

### L19 — `config.rs` validates by repetition

**Simplification.** ✅ **Done 2026-09-18.** `validate` is five `validate_*` methods —
`security`, `mcp`, `network`, `storage`, `memory` — called in the same order the checks
always ran in, with their rationale comments moved verbatim (the checks are bespoke and
cross-field, so per-section split won over table-driving). `adopt_moved_settings` writes
the take/adopt/warn protocol once as `adopt_moved`, called four times. The 45 one-line
`default_*` functions are one `config_defaults!` macro invocation — each constant written
once, serde still naming the same functions. And `merge_configs` is deleted rather than
implemented: the file parse already layers over serde defaults, so "merge" was always
replacement — the comment that promised per-key merging was the false abstraction.

### L20 — The retrospective, and the sequence into the next cycle

✅ **Run 2026-09-19**, against the 52 commits since the 0.3.4 cut (`fa3c972`): 96 files,
+40,139/−31,629, of which the moves are the bulk. The first thing the retrospective has to
record is that it did not gate anything — L1–L19 were all delivered before it ran. L1–L4, L8
and L10 landed 2026-09-08; L11–L19, then L5–L7 and L9, landed 2026-09-17 → 09-19. The sequence
below was followed in substance and not in order: L17 went first, and L14, L18 and L19
(simplifications, step 4) landed before L12 and L13 (splits, step 3). Nothing broke because of
it, and the gate should be read for what it turned out to be — a plan that was correct enough
to execute without being consulted.

**What the stability-and-security posture bought.** Two things that are visible in the tree
rather than in the release notes. The first is that the defect class changed: L1–L4 were four
defects *adjacent* to 0.3.4's changes rather than in them, and each was the kind that no test
catches — a cache that evicts too much still answers correctly, an `Ok` carrying a number its
own comment calls wrong is still an `Ok`, a poisoned-mutex panic only appears after another
panic, and a redundant `unsafe impl` is indistinguishable from a load-bearing one until it is
deleted. Finding them needed a read, not a suite. The second is that the security remainder
(L5–L10) closed the surface the hardening phase had reached past: the MCP transport now bounds
what a session holds, refuses what it cannot serve, and masks what HTTP already masked. Both
groups were bounded, and both landed in a working week.

**What it cost in review surface.** The review's own framing — *every 0.3.3 and 0.3.4 fix had
to be made inside one of five files* — is no longer true, and the four fixes that landed after
the splits are the first evidence. [L6](#l6--a-get-mcp-listening-stream-without-a-session-is-unbounded)
touched one production file; [L5](#l5--legacy-sse-work-outlives-its-request-and-bypasses-the-guards)
touched two plus its config; [L7](#l7--mcp-tool-errors-leak-what-http-deliberately-masks)
spanned the `mcp` crate and `server/src/mcp/`, which is a crate boundary and the shape the
change actually has; [L9](#l9--a-writer-key-can-mint-indexes)'s gate touched its config, its
enforcement point and the orchestrator that consults it. None of them reopened a 13,000-line
file. That is four commits over two days, so it is a signal and not yet a result — the measure
is whether it survives a feature phase.

**Decision — the fault-injection feature stays test-only.** It is a cargo feature with nine
`cfg` sites across `main.rs`, `http_server/routes.rs` and `node/shard.rs`, off in every shipped
build, and a `+fault-injection` marker in `--version` that `panic_isolation.rs` asserts in both
directions: a seam build must declare itself, an ordinary build must not claim the marker.
Those two assertions are what make a test-only seam safe to keep, and they already exist.
Promoting it would put panic seams in a shipped binary for no stated caller; removing it would
delete the only thing that tests panic containment against a real built binary, which this
review called the strongest part of 0.3.4. Kept, unchanged, and recorded here so it is not
re-opened as an open question.

**Decision — CI is deliberately not the next step.** [L10](#l10--the-low-findings-in-one-place)'s
sixth finding is confirmed and stands: `.github/` holds six templates and no workflows, so
`cargo deny check` and `cargo audit` run only through `scripts/validate/deps.sh`, which `skip`s
both when the tools are not installed and still passes, and the `review-by` dates in
`deny.toml` are enforced only by that same manual script. The cost is now measured rather than
argued: RUSTSEC-2026-0285 (rustls, medium) was published 2026-09-14 and was found on 2026-09-19
by running the gate by hand, five days later. **The project stays on manual testing and
deployment through 0.3.5 regardless** — that is a deliberate choice about where effort goes
before 0.4.0, not an oversight, and automating the gate is deferred to the 0.4.0 cleanup where
it belongs beside the rest of the release machinery. What the choice obliges instead is a
standing rule: `scripts/validate/all.sh` runs at every release cut with `cargo-audit` and
`cargo-deny` installed, and a `skip` line in its output is a failed gate, not a pass.

**The measures, answered.**

1. **Four to six production files apiece — met, with one exception named.** `node/` is five
   (`orchestrator` 6,649, `shard` 2,085, `router` 1,671, `search` 1,373, `mod` 1,163);
   `storage/src/` is five (`store` 3,372, `schema` 1,689, `search` 1,615, `query` 973, `lib`
   463); `cli/` is three, `config` is two — both below the band, which the coarse rule permits.
   `cluster_coordinator/` is the exception: `coordinator.rs` is 2,376 of the original 2,840,
   so 84% of the file moved intact and what landed was a tests-and-wire-types extraction rather
   than a decomposition. Recorded as such rather than counted as an equal fifth.
2. **One architectural concern touches one file — holding, on four data points.** See the
   review-surface paragraph above. Re-check after the next feature phase, not before.
3. **CH2's two tracked sizes stop growing between releases — not yet answerable.** No release
   has been cut since the splits. Since they landed, `node/` is +41 lines and `storage/src/` is
   +0, which is two days of evidence and not a trend. The measure also needs its baseline
   restated now that both units are directories and the old single-file figures counted tests
   that are siblings today: the comparison at 0.3.5 is `node/` 16,131 and `storage/src/` 10,273,
   totals including tests.
4. **The 0.4.0 cleanup list — unmet, all four, and now re-dated.** None were done and none
   carried a date. They are `adopt_moved_settings` (`config.rs` 883), the `max_response_bytes`
   migration (`config.rs` 912), `RouteShard`'s stub (`cluster_coordinator/coordinator.rs` 2150,
   still logging its own deprecation) and the coordinator's shard-query TODO (`coordinator.rs`
   1564 — the ~1794 this list recorded was the pre-split line). All four are re-dated to the
   0.4.0 cut and are not 0.3.5 work; automating the dependency gate joins them there.

**Bookkeeping the retrospective had to correct.** The `Done` stamps in this group had drifted
badly enough to be worth naming, in a document whose dependency exceptions are enforced by
date. L7 read 2026-10-06, L17 read 2026-10-12, and L18 and L19 read 2026-10-26 — all dates in
the future when written. L11, L15 and L16 read 2026-09-09 against commits of 2026-09-17. All
seven are corrected to their commit dates above. L1–L4, L8 and L10 check out exactly; L12 and
L13 read 2026-09-19 against commits made late on 2026-09-18, a night's drift, left as
recorded. Separately, [F8](#f8--the-overload-gates-do-not-cover-the-bulk-write-path)
was headed 📋 while two of its three items were ✅ and measured; its marker is corrected to ◐.
(Corrected again on 2026-09-25, to ✅ — the third item had been done on 2026-09-17, two days
before this paragraph was written. See [M6](#m6--close-and-re-measure-the-bulk-lane).)

**Output — the goal set for 0.3.5.** The next release is a stability-and-performance patch, and
its target is a node that can be exposed on the internet as a shared, multi-tenant test
deployment: many keys, index-scoped, in one process. That target is what orders the list, and
it is narrower than "everything open". Full statement in
[M — The 0.3.5 goal set](#m-the-035-goal-set--multi-tenant-exposure--done).

**Original entry.** 📋 Planned, and the gate on everything above. Once 0.3.4 is delivered and
settled, run the retrospective over the 0.3.3/0.3.4 cycle — what the stability-and-security
posture bought, what it cost in review surface (every fix inside one of five files), and what
the fault-injection feature should become (kept test-only, promoted, or removed — a decision,
not a default). Its output is this group's sequencing and the next cycle's goals:

1. **L1–L4 now**, small and independent — they are defects on today's code.
2. **L8 and the L10 bundle next**, same shape: small, bounded, security-adjacent.
3. **The moves in L11–L13** (tests and standalone types first, then the coarse feature groups
   each item names) *before* the next feature phase starts, so the next review does not read a
   13k-line diff context again.
4. **L14–L19 after the splits**, each with the per-module tests that the split creates.
5. **L5–L7 and L9 are done** — the decisions landed as bound, refuse, classify, and gate
   (`security.implicit_index_creation`, default on) respectively.

Measures of success for the group: the five tracked files each become a small set of
feature-grouped files (four to six production files apiece, not fifteen); a change of one
architectural concern touches one file; CH2's two tracked sizes stop growing between releases;
and the 0.4.0 cleanup list
(`adopt_moved_settings`, the `max_response_bytes` migration, `RouteShard`'s stub, the
coordinator's shard-query TODO at ~1794) is either done or re-dated.

---

## M. The 0.3.5 goal set — multi-tenant exposure ✅ Done

Set by the [L20](#l20--the-retrospective-and-the-sequence-into-the-next-cycle) retrospective,
2026-09-19. **0.3.5 is a stability-and-performance patch whose target is one concrete
deployment: a node reachable from the internet, serving several tenants out of a single
process, used to try real workloads.** Every item below is here because that deployment is
unsafe or unmeasured without it; everything else open in this document is deliberately not
0.3.5 work.

**[M0](#m0--the-architecture-review-and-the-order-of-work) comes first and is not one of the
eight.** It is the 2026-09-19 architecture review — organization, dependencies and exposure,
then the CPU, memory and disk paths — and it carries the order of work for this whole group.
Three of its steps precede M1–M8 outright, and one of them re-scopes what M1 *is*.

**What isolation the design can and cannot give, stated before the list.** A key carries a role
and an `allowed_indexes` allow-list, and listings are filtered through the same predicate
(`authz.rs` `retain_indexes`), so one tenant cannot read, write or enumerate another's indexes.
That is isolation of *data and capability*, and it already works. What a single process cannot
give is isolation of *resources*: tenants share the read pool, the writer arenas, the admission
gates and one disk. 0.3.5's job is therefore not to pretend otherwise but to put a ceiling on
what any one key can consume, so that a noisy tenant is refused rather than absorbed. A tenant
who needs a guaranteed share needs their own node, and that should be said in the deployment
docs rather than engineered around.

**The patch-release constraint, from [C3](#c3--fail-closed-on-unauthenticated-internal)'s
lesson.** *A patch release must not stop a working deployment over a value nobody wrote.* Every
limit below therefore ships defaulted to its current behaviour — unlimited, or off — exactly as
`security.implicit_index_creation` shipped defaulted to `true`. An operator opts into the
ceiling; an upgrade changes nothing until they do.

### M0 — The architecture review, and the order of work

✅ **Reviewed 2026-09-19** — the crate graph, the module boundaries left by
[L11](#l11--node_orchestratorrs-is-13669-lines-and-holds-four-actors)–[L13](#l13--clirs-configrs-and-cluster_coordinatorrs-5387--2955--2840-lines),
and all four operation paths — single write, bulk write, the search fan-out, streaming ingest —
read end to end from the HTTP handler down through `storage` into redb and tantivy.

**Nothing below was measured.** The findings divide in two, and the division is load-bearing:
those where the code either does the thing or does not, stated as fact and quoted by function;
and those whose *size* depends on the workload, marked ⏱ and owed a run before any number is
claimed. [F7](../ROADMAP.md#f7--the-request-timeout-sheds-the-client-not-the-work) and
[F8](#f8--the-overload-gates-do-not-cover-the-bulk-write-path) are why that line is drawn: this
node has twice behaved differently from how the reasoning predicted. Line numbers were read on
2026-09-19 and will drift; the named functions are the durable part.

**The verdict on the engine.** It is in good shape, and the bulk write path is the best of it —
`apply_batch` hoists every CPU pass out of the redb transaction, the writer loop reuses its
buffers across drains, the tantivy pass is id-deduped so a batch naming an id twice ends with
one document, and a drain is one transaction. None of what follows is a defect in an algorithm.
What the review found is a dimension: **several things scale with the number of distinct index
names a node has touched, and that is precisely the dimension
[M](#m-the-035-goal-set--multi-tenant-exposure--done) grows.**

#### Organization, dependencies and exposure

- **O1 — the privacy flattening overshot, and it is the main cost of the split.**
  `node/orchestrator.rs` carries **234 `pub(crate)` markers over 144 distinct items**. What
  `node/` actually needs to export is **~18 names** — `ClientOp`, `NodeOrchestrator`,
  `OrchestratorError`, `OpClass`, `QueueLoad`, `SearchWindow`, `RouterActor`, `RemoteVerdict`,
  `ReadPoolHealth`, `DocPayload`, `order_hit_blocks` and a few more. Inside the single file
  none of the other ~126 was visible to anything; the split made them crate-visible in one
  sweep, and nothing now stops `http_server/` reaching into orchestrator internals. L11 and
  L12 both describe this as "the visibility the code already relied on", which is true of the
  handful that cross the boundary and false of the rest. `pub(super)` confines an item to
  `node/` and restores what one file gave for free.

  ✅ **Done 2026-09-19.** The estimate was close: **15** names, not ~18. The compiler
  enumerated them rather than a judgement call — scope the globs to `node`, flip every marker
  to `pub(super)`, build, and widen back exactly what breaks. `node/mod.rs` now carries the
  whole boundary as one named `pub(crate) use` list, and the globs the submodules reach each
  other through are `pub(in crate::node)`, so a new `pub(super)` item cannot escape by being
  swept up in one. `orchestrator.rs` went from **233 `pub(crate)` declarations to 20**, with
  184 now `pub(super)` and the rest gone to the two extractions; across `node/` the names
  reachable as `crate::node::*` went from **162 to 48**, and 33 of those 48 are declared in
  `mod.rs` itself, which is the boundary file. What still crosses from the submodules is 22
  top-level items — the 15 named, plus 7 that appear
  only as the *type* of something in the list (`OrchestratorWorkerTx`, `ShardPlacement`,
  `MailboxLane`, `MicroshardActor` and the three `/_admin/workers` report structs) — and 48
  methods or fields on them. Two widenings carry a written reason at the declaration rather
  than a marker on its own: `NodeOrchestrator::shards`, because `crate::admin::memory`
  implements the admin-memory messages for the actor from outside `node/`, and
  `QueueLoad::refuse`, because the HTTP front door has to refuse with the same error and the
  same counter. Those two are the honest residue of the review's "nothing stops `http_server/`
  reaching into orchestrator internals": now two things can, each named and each for a reason.
- **O2 — `orchestrator.rs` is five concerns, and one of them should leave.** The dispatch core
  (`OrchestratorEngine`, `NodeOrchestrator`, the worker loop, the `Message` impls, ~3,900
  lines) is what L11 defends and it is right to. Beside it sit the admission and load
  accounting (`OpClass`, `WorkerCounters`, `ServiceHistogram`, `DispatchCounters`, `QueueLoad`,
  `MailboxLane`, `MailboxSlot` and the stats structs, ~700 lines), the schema machinery
  (`SchemaCache`, sampling, evolution, `staged_schema_validation`, `parallel_validate_schema`,
  ~600 lines) and placement and pinning (`CoreLayout`, `ShardPlacement`, `WriterPin`, ~220).
  **Admission is the one to extract first**: it is the whole F7/F8 machinery, it carries
  invariants of its own, and F8's worst bug — the lane counter decremented after the `await`,
  so a cancelled request leaked its slot and an *idle* node read `mailbox_depth 63` and refused
  everything for good — was an invariant-locality failure. Those invariants want one file.
  This is not L11's growth trigger firing (`orchestrator.rs` is 6,649 against the 6,643 it
  landed at, so it has not grown); it is the coherence question, which answers differently.

  ✅ **Done 2026-09-19.** `node/admission.rs`, 783 lines: `OpClass`, `WorkerCounters`, the
  `SERVICE_*` constants, `ServiceHistogram`, `DispatchCounters`, `QueueLoad`, `MailboxLane`,
  `MailboxSlot` and the four `/_admin/workers` report structs. `orchestrator.rs` is **5,782
  lines**, down from 6,649. The module doc states the invariant that had no home — every
  increment matched by exactly one decrement on every exit path, cancellation included — and
  names F8 as what it cost to learn, so the next reader meets the rule beside the counters
  rather than in a retrospective. The schema machinery and the placement types stay where they
  are: they are the next candidates, not this cut.
- **O3 — the split scattered one family.** Five routing-key functions sit together around
  `orchestrator.rs` 1192–1360; `derive_routing_key_from_doc` sits at ~6493, five thousand
  lines from its siblings. [CH11](#ch11--routing-key-derivation-is-written-four-times-with-two-algorithms)
  consolidated the *algorithms*; the move re-scattered the *family*.

  ✅ **Done 2026-09-19.** `node/routing.rs`, 172 lines, holds the whole ladder — a module
  rather than an adjacency, so the next split moves the file instead of scattering the members
  again. Two defects surfaced in the move: `derive_routing_key_from_doc`'s doc claimed a rung
  it does not implement ("if the document has an `id` field, use that directly" — that is the
  ladder's rung 3, one level up), and it declared its own prefix bound `pub(crate)` inside a
  function body, where the marker means nothing. Both corrected; the doc now says what the
  function does and why a truncated prefix costs placement skew and never correctness.
- **O4 — `storage`'s glob re-exports are an ungated public API.** `lib.rs` does
  `pub use query::*`, `pub use schema::*`, `pub use store::*` — 74 public items, and a new
  `pub` in any of those modules silently widens the crate's public API with no review step.
  (`search.rs` is correctly `pub(crate) use`, as L12 intended.) Named re-export lists make each
  widening deliberate; the glob makes it invisible.

  ✅ **Done 2026-09-25.** `lib.rs` names what it exports: `FieldReference` and `field_references`
  from `query`; `FieldDef`, `IndexSchema`, `SchemaFieldUpdate`, `SchemaFields`, `SchemaState`,
  `TantivyFieldType`, `WalOp` and six functions from `schema`; `HybridStore` from `store`. The list
  is every name another crate, or storage's own integration tests and examples, actually uses,
  plus the two types that appear in public signatures (`FieldReference`, returned by
  `field_references`; `SchemaFields`, returned by `get_or_create_index`). The three modules stay
  `pub(crate) use …::*` for the crate's own wiring — an explicit import outranks a glob, so the two
  coexist — which makes the lists the whole public surface. Of the 20 `pub` items the globs had
  been exporting, the four nothing outside used were narrowed to `pub(crate)`: the two description
  limits, `reconstruct_shadow_fields_owned` and `OpenIndex`. `SchemaFields` was narrowed too and
  put back when the compiler flagged it as private in `get_or_create_index`'s public signature —
  which is the review step the glob never offered.
- **O5 — the `server → client` edge is deliberate and should stay recorded as such.** The
  binary is one artifact: `main.rs` dispatches to `client::run_cli()`, so the server links the
  whole CLI — clap, the interactive shell, the CSV and compression paths. It costs binary size
  and link surface and nothing on a request path. Recorded here so the edge is not mistaken for
  a layering accident by the next reader.

#### Memory — the index dimension is unbounded in eleven places

- **M0-a — the eviction unit is wrong, and this rewrites [M1](#m1--bound-resident-memory-against-index-count).**
  `store.rs` declares **eleven per-index maps**, each keyed by index name and each unbounded:
  `writers`, `readers`, `current_seq`, `operations_counter`, `read_cache`, `budget_cache`,
  `schema_cache`, `fields_cache`, `index_init_locks`, `warmed_generations`, `warmup_states`,
  plus `index_size_cache` under a `Mutex`. [E5](#e5--a-cap-on-open-index-writers) caps one of
  them. Evicting a writer leaves the other ten resident — `readers` holds an `IndexReader` with
  its segment readers and fast-field caches, `read_cache` holds document bodies. **Cap the
  index, not the writer.**

  **Ten as of 2026-09-19**: `read_cache` is gone, deleted rather than capped — see **M0-k**.
  It was one of the two large ones, so the extent M1 has to bound is smaller than this entry
  describes, and the large one that remains is `readers`.
- **M0-b — threads scale with open indexes too, and E5 does not say so.** Each `IndexWriter` is
  built with `indexer_num_threads` (default 1) plus `merge_num_threads` (default 2): **three OS
  threads per open index**, on top of the arena. The thread-topology essay in `node/mod.rs`
  states this correctly and E5 does not. Two hundred tenant indexes is ~600 threads and
  ≥12.8 GiB of arenas before a document is served.
- **M0-c — the read cache is bounded per index and evicts arbitrarily.**
  `MAX_CACHE_ENTRIES_PER_INDEX` is 1024 in `search.rs::insert_into_cache`, so the real ceiling
  is 1024 × index count. Eviction takes `entries.keys().next()` — arbitrary `HashMap` order,
  neither LRU nor FIFO — so under pressure the hot set can go while cold entries stay.

  ✅ **Done 2026-09-19.** CLOCK, with the reference bit an `AtomicBool` inside the cached body
  so a *hit* can set it through the shared `DashMap` guard `get_from_cache` already takes —
  recording a hit any other way would make every read acquire the entry exclusively, which
  costs more than the policy is worth. A body starts its first round **unreferenced**, which is
  the part worth writing down: marking a freshly cached body as referenced is defensible, and
  would leave the cache defenceless against a scan, since every body a sequential pass touched
  would arrive protected and the hand would evict whatever the scan had not reached yet. A body
  now has to be asked for a second time to earn its second chance. The ring carries names an
  invalidation has emptied rather than paying an O(ring) scan per invalidated id on the writer
  thread; the sweep drops them as it reaches them and compacts in bulk if they outnumber the
  live ones. The test fills the cache twice over with cold traffic while re-reading one key;
  under the old policy it fails on every run, at a different insert each time, which is the
  arbitrariness stated as evidence.

  ⚠️ **Superseded the same day, and the work deleted with it.** **M0-k** removed the cache
  outright, which takes the CLOCK policy, its test and the fixed defect with it. The finding was
  correct — the eviction *was* arbitrary — and fixing it was the wrong move, because it
  answered "which body should go" without first asking whether the cache should exist.
  Recorded rather than quietly dropped: one of the four items in step 7's "cheap and certain
  set" turned out to be maintenance on something that should not have been there, and a review
  that ranks fixes should be read as also asking, of each one, whether the thing being fixed
  earns its place.
- **M0-d — a deep clone per bulk batch that an `Arc` already covers.**
  `parallel_validate_schema` takes `&IndexSchema` and clones it whole for the rayon path, while
  its caller holds the `Arc<IndexSchema>` that `load_schema` returned. Taking the `Arc` removes
  a field-map clone from every batch above 64 documents. The comment defending the clone as
  "bounded by field count" is true and beside the point.

  ✅ **Done 2026-09-19**, and wider than the entry proposed. `parallel_validate_schema` takes
  `&Arc<IndexSchema>` and bumps a refcount where it deep-copied a field map. Following it up
  the call chain, `staged_schema_validation` now takes `&mut Arc<IndexSchema>` and mutates
  through `Arc::make_mut`, which removed two more clones neither this entry nor the review had
  named: the actor-path single write did `(*schema).clone()` unconditionally before asking
  whether anything needed changing, and the actor-path bulk write did `Arc::unwrap_or_clone`.
  Both are copy-on-write now, so a write that turns out not to evolve the schema — the large
  majority — pays nothing at all for the possibility. Two more fell out at the other end: both
  call sites wrote the result back with `SchemaCache::put`, which deep-copies its argument to
  build an `Arc`, where `put_arc` was already there for exactly the caller that has one. Five
  schema clones removed from the write path, from an entry that named one.
- **M0-e — [CH6](#ch6--the-federated-merge-clones-every-hit) is worse than its own entry says.**
  `mcp/search.rs` deep-clones every hit to stamp `_index_source` on the copy, out of a response
  it already owns. On the MCP surface the hits *are* the documents, so it doubles peak memory of
  every federated response. `as_array_mut` + `mem::take` is the whole fix. Re-read CH6's
  "untidy rather than slow" against that.

  ✅ **Done 2026-09-19.** Exactly that: `get_mut("hits")`, `mem::take`, stamp in place. The
  response is owned by the merge loop and dropped at the end of the iteration, so the hits move
  out of it for the price of a pointer swap.

#### CPU — the search path repeats per-request work once per shard

- **M0-f ⏱ — query preparation is shard-independent and runs per shard.**
  `prepare_query_parser` runs the whitespace fold, the shadow rewrite, the date and facet
  normalisations, then the prefix pass, then rebuilds `default_query_fields` by walking every
  indexed field and checking its tantivy `FieldType`, then constructs a `QueryParser` — and
  every shard does all of it against the same query and the same schema. The gather loop
  already knows: its own comment reads *"Every shard parses the same query string"*, and it
  fans out `query.to_string()` per shard regardless. Only the final `parse_query_lenient` needs
  the per-shard index. The normalisations are schema-only work that belongs once in
  `ScatterCtx::gather`; `default_query_fields` belongs in `SchemaFields`, which is already
  cached per index. **The waste grows with the shard count added to buy parallelism**, which is
  what makes it worth doing — but how much of a search it is depends on query shape and field
  count, so it is owed an arm before any figure is claimed.

  ✅ **Measured 2026-09-19 — and the premise does not hold, so this is declined.**
  `cargo run -p storage --release --example query_prep_cost`: 500 documents of *fixed* width,
  2 000 searches per cell, schema width the only variable, best of three.

  | indexed fields | `alpha`, top 10 | `f0:alpha`, top 10 | `f0:alpha`, count only |
  |---|---|---|---|
  | 5 | 20.0 µs | 14.9 µs | 2.5 µs |
  | 25 | 37.8 µs | 12.0 µs | 2.9 µs |
  | 100 | 90.4 µs | 14.6 µs | 5.1 µs |
  | 200 | 160.0 µs (**8.0×**) | 17.2 µs (**1.15×**) | 8.1 µs (**3.2×**) |

  The field-qualified columns are the measurement, because a qualified query never touches the
  default-field set and so separates preparation from execution. The count-only column is the
  sharp instrument: no documents are fetched, so it is preparation, parsing and counting and
  little else. Preparation does scale with schema width — about **30 ns per indexed field**, so
  some 5.6 µs at two hundred fields — and that is the whole of what hoisting could recover, per
  extra shard. Against a search that costs 17 µs qualified and 160 µs unqualified at that width,
  and against paying for it by moving schema-dependent rewriting to a level where shard schemas
  are documented as legitimately divergent, it is not worth it.

  **Two candidate changes were implemented, measured and reverted**, which is the point of the
  ⏱ marker and the reason this entry is longer than a "done" would be.

  - *Make the date and facet passes read the query for field names instead of scanning the whole
    schema.* Genuine algorithmic improvement — O(query) rather than O(schema width), and it
    would have made the three rewrite passes agree on what counts as naming a field. Measured
    **identical**: 19.0 µs against 18.8 µs at two hundred fields. Reverted.
  - *Cache `default_query_fields` on `SchemaFields`*, which this entry proposed by name. Safe —
    a Tantivy schema is fixed when its index is created, so the derivation cannot go stale — and
    it does measure, at 20 000 searches per cell where noise is small enough to see it:
    **5.53 µs against 5.77 µs**, tight both sides. That is 0.24 µs at two hundred fields, about
    1 ns per field, and roughly 7% of the field-dependent cost; the other 93% is
    `QueryParser::for_index` and the parse themselves being handed two hundred default fields,
    which no cache reaches. A new invariant across two construction sites for 0.24 µs is the
    same trade [M0-h](#m0--the-architecture-review-and-the-order-of-work) refused, so it was
    refused here too. Reverted.

  **And the harness was wrong first.** Its first version declared wide schemas *and* wrote wide
  documents, so a top-10 search deserialised ten documents of N values each and the run reported
  a 10× "preparation" slope that was nothing of the kind. A second version plumbed a `limit`
  argument that never reached the call sites, so the count column silently measured the same
  thing as the column beside it. Both are recorded because this entry is the one that claims a
  negative, and a negative is only as good as the instrument: the harness now fixes document
  width, and takes `SEARCHES` and `FIELDS` from the environment so a single cell can be run with
  ten times the samples.

- **M0-k — the document read cache was a third layer over two that already work, and is
  deleted.** Raised on review of the measurements above: redb has its own page cache, sized by
  `calculate_cache_size` at 32 MB per shard on the floor and tiered up by database size, and the
  operating system's page cache sits under that. `read_cache` held 1024 document bodies per index
  on top of both, mirroring rows of `data_<index>`. Two details decided it. `get_from_cache`
  returned `bytes.clone()` — the same memcpy redb's `to_vec` performs from a page it already
  holds — so the only work it removed was one B-tree descent. And `get_batch_by_keys`, the path
  a search takes to fetch its hits, opened the redb read transaction *and* the table before
  consulting the cache, so a total hit still paid for the transaction the cache existed to avoid.

  Measured with `cargo run -p storage --release --example read_cache_value`, 20 000 documents,
  50 000 reads per workload, three runs each side:

  | workload | with the cache | without |
  |---|---|---|
  | hot — 100 keys, every read hits | 0.11 µs | 0.45–0.50 µs |
  | uniform — all 20 000 keys, nothing hits twice | 0.73 µs | **0.47–0.49 µs** |
  | search, top 10 | 86.5–87.9 µs | 88.5–90.8 µs |

  The uniform row is the finding: a scanning read got **35% faster** by deleting the cache,
  because every one of them was paying a miss, an insert and an eviction. Against that, a hot
  key set loses 0.34 µs per read — under 1% of an HTTP request — and a search loses ~2.5 µs
  of 88. The underlying read with no cache of ours is 0.47 µs, which is redb and the OS doing
  their job.

  **The performance is not the main argument.** `read_cache` is why `cache_generation` existed:
  a protocol whose whole purpose was to stop the cache serving a body a write had superseded,
  guarding a race the code documented at length. Deleting the cache deletes that surface —
  `get_by_key` reads redb and is right by construction. It also removes one of the two large
  per-index maps **M0-a** counts, and moots **M0-c**. The rule this settles on, and the one
  worth carrying into M1: *cache our own objects and derived metadata — schemas, field maps,
  budgets, counters, handles — and do not cache what redb and tantivy are already caching.* By
  that rule `read_cache` was the only offender of the thirteen maps in `store.rs`.

  One methodological note, because it changes a number reported earlier in the day. The first
  A/B was run through a `NO_READ_CACHE` environment switch checked inside `get_from_cache`, and
  `std::env::var` on every read is not free: it put the "without" side at 0.60–0.63 µs rather
  than 0.47. The figures above are from the real removal. An instrument in the hot path is part
  of the measurement.
- **M0-j — a wide schema makes an *unqualified* query expensive, and nothing bounds that.**
  Found while measuring M0-f, and the one real result of that run. Every indexed text field is a
  default search field, so a bare term is expanded into a disjunction across all of them: at two
  hundred fields `alpha` costs **160.0 µs against 20.0 µs at five** — 8.0×, close to linear
  in field count. That is genuine execution, not preparation — the posting lists are really read
  — so it cannot be hoisted or cached away; the query is simply doing what it was asked to do.
  It matters here because schema width is the *tenant's* choice while the cost lands on the
  node, and [M](#m-the-035-goal-set--multi-tenant-exposure--done) is about putting a
  multi-tenant node on the internet. It belongs with
  [M8](#m8--re-decide-the-query-complexity-caps), whose subject is exactly what a single query
  may cost, and it gives that decision the number it did not have. ⏱ for the *fan-out* multiple:
  this is one shard, and a broadcast search multiplies it.

#### Disk

- **M0-g — every commit stats the whole index directory.** `commit_index` calls
  `get_optimal_memory_budget`, which calls `index_size_bytes` — a `read_dir` plus a
  `metadata()` per file. A fifty-segment tantivy index is some three hundred files, so that is
  ~300 `stat` syscalls per commit, on the writer thread, in the window between the tantivy
  commit and the checkpoint transaction. It feeds a commit-*cadence* heuristic that needs no
  per-commit precision: recompute on a TTL or every N commits. The cheapest item in this
  review.

  ✅ **Done 2026-09-19.** `commit_index` no longer measures at all; `should_commit_writer` is
  the one place that does, behind a 30-second TTL carried on the cache entry itself rather than
  in a twelfth per-index map. Cheapest, and it also removed a *second* measuring path — the
  fallback inside `should_commit_writer` — leaving one. The regression guard is the timestamp:
  it is stamped when the budget is measured, so an unchanged one after three commits is proof
  no walk happened.

  **Measured 2026-09-19, and it does not show — which is the honest result.** `cameodb-bench`
  bulk mode, 1 shard, a commit every 100 operations, 500-document batches, alternating against
  `e8b8303`: 12 922 / 12 883 docs/s baseline against 13 013 / 12 885 on this build, p99 within
  noise of each other. The reason is measurable too: after that run the index directory holds
  **65 files**, not the ~300 this entry's fifty-segment figure assumes, so the walk removed some
  66 syscalls from a request that spends ~150 ms indexing 500 documents. The syscalls are gone —
  that part is mechanical and the timestamp test proves it — but the saving is invisible at this
  index size and grows with segment count, so no throughput claim is made for it.
- **M0-h — dead code that documents behaviour the engine does not have, and the decision it
  needs.** `StorageConfig::get_bulk_operation_budget` is called by nothing in production —
  its only caller is `crates/storage/tests/bulk_memory_budget_test.rs`. Its doc describes bulk
  writes receiving 1.5× and 2× arenas; they do not, because the writer's
  `memory_budget_per_thread` is fixed when the writer is built. Being `pub` on a library type,
  no dead-code lint ever saw it, which is how [L17](#l17--dead-code-and-stale-suppressions)'s
  sweep missed it. **This is a decision, and both branches are cheap:** either *activate* it —
  wire the batch-size scaling into the bulk path so the documented behaviour becomes real, and
  keep the test as its proof — or *delete* it together with `bulk_memory_budget_test.rs`, since
  a test whose only subject is an uncalled function pins nothing the product does. What it must
  not stay is what it is: a documented, tested claim about an engine that behaves otherwise.

  ✅ **Decided and done 2026-09-19 — deleted.** Activating it means making a writer's arena
  depend on batch size, and `memory_budget_per_thread` is fixed when the writer is built, so
  the only honest implementation rebuilds the writer per batch — which discards what it has
  buffered and forces a commit. That is not the cheap branch the entry assumed, and the
  direction is wrong besides: [M1](#m1--bound-resident-memory-against-index-count) is about
  *bounding* writer arenas against index count, and this would inflate them 2× on the bulk
  path, unmeasured. Deleted with its test. `bulk_memory_budget_test.rs` was **not** deleted
  whole, as the entry proposed: two of its three tests cover `get_optimal_memory_budget`, which
  is live and which M0-g has just made more load-bearing, so the file is renamed
  `memory_budget_test.rs` and keeps them. Its header now records what was removed and why, so
  the deletion is discoverable from the place someone would look for the behaviour.

#### The differentiator, and where it actually costs

Schema evolution and stream-correctness detection are the differentiation and are not up for
trade. Having traced them: **the validation is not the cost.** It is already tiered — inline at
or below 64 documents, rayon above, one validator so a document gets the same verdict at any
batch size, which is the disagreement L-group work already closed. The cost is structural:

- **M0-i — every evolving write pays two transactions and two fsyncs.** In `apply_write`, the
  data transaction commits, and *then* `persist_schema_evolution` opens a second `begin_write`
  with `Durability::Immediate` and commits again. The code knows the seam it leaves: the error
  arm logs `CRITICAL: Schema evolution failed after data commit. Data was saved but schema may
  be inconsistent.` So on the workload that *is* the differentiation — a stream teaching an
  index its own shape — every field-introducing write costs two fsyncs and carries an
  acknowledged inconsistency window. **Folding the schema row into the same redb transaction as
  the WAL and data inserts closes both at once**: one fsync instead of two, and redb makes the
  pair atomic so the window cannot exist. `apply_batch` already proves the pattern — it opens
  one transaction for everything that has to be atomic. This makes the differentiating feature
  cheaper *and* stronger, which is the rare direction and the reason it leads the list.

  ✅ **Done 2026-09-19.** The schema row is written into the document's own transaction, its
  bytes serialised outside it like `doc_bytes` already were. `persist_schema_evolution` stays
  for `update_field_indexing`, which is a metadata-only change with no document to ride along
  with, and its doc now says so. One consequence had to be decided rather than inherited: a
  schema row was always `Durability::Immediate`, and the data transaction is `Immediate` only
  when `wal_sync` is on, so the folded transaction commits durably whenever it carries a
  schema — which is the *same* single fsync the separate schema transaction was already paying,
  now covering the document as well rather than in addition to it.

  A third defect turned up in the fold, unnamed by the review. The evolved schema was written
  into `schema_cache` **before** the transaction opened, optimistically, and again after
  `persist_schema_evolution` returned. So any failure between those two points left the cache
  holding a field the store had never been told about — and one such failure is ordinary, not
  exotic: a document that introduces a new field *and* carries a bad value for an indexed one
  evolves the schema and then fails while its Tantivy document is built. The cache moves only
  after the commit now. That is what the new
  `crates/storage/tests/schema_evolution_atomicity_test.rs` pins, and it fails against the old
  ordering with the cache reporting `["note", "id", "payload"]` against a store that has two.
  What no in-process test can show is the atomicity itself — that needs a crash between two
  commits, and there is now no between.

  **Measured 2026-09-19.** `cargo run -p storage --release --example evolving_write_cost`, 400
  writes per cell, three rounds alternating between this build and `e8b8303`, on one developer
  machine (macOS, so every pinning path is a no-op) — relative figures, not an SLA.

  | 400 writes, `wal_sync=true` | baseline | this build |
  |---|---|---|
  | every write introduces a field | 2817 ms | **1503 ms** |
  | no write introduces a field | 1304 ms | 1304 ms |
  | ratio, evolving ÷ plain | **2.16** | **1.15** |

  **1.88× on the shipped default**, and the ratio is the clearer statement of it: an evolving
  write cost twice a plain one because it paid two fsyncs, and now costs roughly what a plain
  one costs. The plain column is identical across builds, which is what says the gain is on the
  evolving path rather than a general shift in the machine. With `wal_sync=false`, where both
  builds pay exactly one fsync, the gain is 1.08× — the second transaction's own overhead, and
  the right size for what is left after the fsync is not the difference.

  The harness is an example rather than a test: it asserts nothing and takes tens of seconds, so
  it does not belong in a gate, but without it this number could not be taken again. It exists
  because `cameodb-bench` declares its schema up front, deliberately, and so never exercises the
  write this item is about.

#### The order of work

Ranked by impact × certainty ÷ effort. Items 1–3 and 7 are mechanically verifiable — the code
either does the thing or it does not. Item 6 is ⏱ and is owed a run.

| # | Step | Lands in |
|---|---|---|
| 1 | ✅ Fold schema evolution into the data transaction (**M0-i**) — done 2026-09-19 | this group |
| 2 | Re-scope the cap to the *index* — all eleven maps — and record the three-threads-per-index fact (**M0-a**, **M0-b**) | [M1](#m1--bound-resident-memory-against-index-count) |
| 3 | ✅ Stop the per-commit directory walk (**M0-g**) — done 2026-09-19 | this group |
| 4 | ✅ `pub(crate)` → `pub(super)` across `node/`, and one named boundary list in `node/mod.rs` (**O1**) — done 2026-09-19 | this group |
| 5 | ✅ Extract the admission subsystem from `orchestrator.rs` (**O2** ✅); re-unite the routing-key family (**O3** ✅); replace `storage`'s glob re-exports with named lists (**O4** ✅) | this group |
| 6 | ✅ ⏱ Hoist shard-independent query preparation out of the fan-out (**M0-f**) — measured 2026-09-19 and **declined**; the measurement instead found **M0-j** | this group, beside [M6](#m6--close-and-re-measure-the-bulk-lane) |
| 7 | ✅ The cheap and certain set: the `Arc` in `parallel_validate_schema`, CH6's per-hit clone, the read cache's arbitrary eviction, and the delete-or-activate decision on `get_bulk_operation_budget` and its test (**M0-d**, **M0-e**, **M0-c**, **M0-h**) — done 2026-09-19 | this group, [CH6](#ch6--the-federated-merge-clones-every-hit) |

Steps 1–3 come before [M1](#m1--bound-resident-memory-against-index-count)–[M8](#m8--re-decide-the-query-complexity-caps) start, because 2 changes what M1 is and 1 and 3 touch the
paths M6 will measure. Steps 4 and 5 come before the next feature phase, for
[L20](#l20--the-retrospective-and-the-sequence-into-the-next-cycle)'s reason: a review should
not have to read around an avoidable surface twice.

**Where this stands.** All seven steps are closed, on 2026-09-19: 4 and 5 first (see below),
then 1, 3 and 7 in their ranked order, then 6. Step 2 was a re-scoping of
[M1](#m1--bound-resident-memory-against-index-count)'s own entry rather than code, and is
recorded there. Step 6 closed by being **declined on its measurement** rather than done, which
is what ⏱ is for; it left **M0-j** behind, for
[M8](#m8--re-decide-the-query-complexity-caps). **O4**, the last of step 5, closed on
2026-09-25, and with it this group. Together the finished steps removed two fsyncs' worth of
work and a window from every evolving write, ~300 `stat` syscalls from every commit, three
schema deep-copies from the write path, a deep copy of every hit from every federated MCP
response, and a documented claim the engine never implemented; they added four regression tests,
three of which fail against the code they replaced. Step 6 removed nothing, and that is its
result: it was declined on its own measurement.

**Steps 4 and 5 ran first, on 2026-09-19**, out of the ranked order and deliberately: they are
the only steps that change where the other five are *read*, and every one of them lands in
`node/` or in files the boundary now fences. Doing them after would have meant writing the M0-a
through M0-i work against a module layout that was about to move under it. O4 is what is left of
step 5; it is in `storage`, touches no `node/` path, and can ride with whichever storage-side
step reaches it first. `cargo clippy --workspace --all-targets` is clean and
**Validated 2026-09-19.** `scripts/validate/all.sh` against the release binary: deps 7, unit 1,
posture 46, auth 114, tls 9, remote-sources 4, artifact 8 — **7 suites, 189 checks, 0 failed,
0 skipped**, which is the standard
[L20](#l20--the-retrospective-and-the-sequence-into-the-next-cycle) set. A node-level A/B
against `e8b8303` on the mixed workload found no regression and no gain (375 → 373 writes/s,
19 008 → 18 652 searches/s, p99 34.0 → 35.0 ms and 600 → 597 µs) — expected, because the
harness declares its schema and so never evolves one. The change that *is* visible is recorded
under M0-i.

`scripts/validate/unit.sh` reports 829 tests across 44 targets, 0 skipped. Steps 4 and 5 are
behaviour-preserving by construction — visibility narrowing and code motion, no logic edited —
and the suite is the evidence, not the argument; steps 1, 3 and 7 do change behaviour, and each
carries a test that fails against what it replaced, except M0-e, whose change is a move of a
value this code already owns.

### M1 — Bound resident memory against index count

✅ **Done 2026-09-20**, and it was the blocker for the deployment rather than one item among
several.

`limits.max_open_indexes` bounds how many indexes a node holds open at once. Past it, the least
recently used index is committed and closed; its data is untouched and the next reference
reopens it. Unset, it is derived from `limits.total_memory_limit_mb` divided by the smallest
writer arena and clamped to `[8, 256]` — 32 at the defaults — for the reason
`effective_max_body_size_mb` is derived rather than chosen: an operator who has said how much
memory the node may use has already said most of it, and a second number to keep in step with
the first is a number that drifts.

**The unit is the index.** `close_index` commits the writer and drops all ten maps keyed by that
name; `delete_index_data` now calls the same cache-drop rather than carrying its own copy of
the list. Evicting the writer alone — which is what [E5](#e5--a-cap-on-open-index-writers)
asked for and what the admin endpoint still does — would leave `readers` resident, and that is
the largest of the ten now that the document cache is gone.

**The cap is a count, not a byte budget, and that is **M0-b** cashed in.** An open index costs
an arena *and* `indexer_num_threads + merge_num_threads` OS threads. Megabytes bound the first
and leave the second to grow with however many names the workload touches, which on a node
whose tenants choose their own names is not a number this process picks. A count bounds both,
and the posture line prints what a given cap implies in each currency.

**Enforced, not guaranteed — deliberately.** A victim whose writer mutex or init lock is not
free is passed over rather than waited for. Waiting would mean blocking an opener on someone
else's commit and, in the case that actually matters, on a lock the calling thread already
holds, which is a deadlock rather than a delay. When nothing can be closed the index is
admitted over the cap and the overshoot is logged: exceeding a cap is recoverable and the next
admission tries again, while a deadlocked writer thread is not. Skipping an index that is being
*opened* closes the other hole — `get_or_create_index` admits before the writer exists, so
closing that name would drop caches its opener is about to repopulate and leave it open but
uncounted, a hole in the very count the cap is of.

**"Recently used" means used, not opened.** `get_by_key` reads redb directly and opens nothing,
and the first version of the LRU therefore did not count it — so an index answering key lookups
all day read as the coldest thing on the shard. `the_coldest_index_is_the_one_evicted` is what
caught it; a search-only tenant would have hit the same thing through a different door.

**A behaviour change, and worth saying plainly:** every release before this one held indexes
open without limit. A node with more live indexes than the derived cap will now evict and
reopen, which costs a reopen on the next reference and nothing else. An operator who wants the
old behaviour sets a number past their index count and owns the arithmetic; there is no setting
for "unbounded", because unbounded here is what this release exists to stop.

Three tests, each failing against the uncapped build: the open set stays within its cap across
forty names, an evicted index still has its documents, and the index that goes is the coldest.
`/_admin/memory` reports the open count and cap per shard as well as summed — a node evicting
hard on one shard while another idles has a routing problem, not a capacity one, and the sum is
what hides that.

**The original finding.** This is
[E5](#e5--a-cap-on-open-index-writers), promoted: `writers` is a `DashMap` that grows with the
number of distinct index names written to, every entry holds a live Tantivy `IndexWriter` with
its own arena (`indexer_memory_budget`, default 64 MiB, scaled further by the optimal-budget
calculation), and nothing evicts by count or by total budget. E5 already names the exact pattern
this release is built for — *"a tenant-per-index or date-partitioned pattern reaches an
uncomfortable footprint quickly"* — which stops being a hypothetical the moment tenants pick
their own index names.

**Re-scoped 2026-09-19 by [M0](#m0--the-architecture-review-and-the-order-of-work), and the
change is not a detail — it is what this item is.** Capping `writers` caps one of *eleven*
per-index maps (**M0-a**). The other ten stay resident behind an evicted writer, and two of
them are the large ones: `readers` holds an `IndexReader` with its segment readers and
fast-field caches, `read_cache` holds document bodies at 1024 entries *per index* (**M0-c**).
**The unit of eviction is the index, not the writer** — one closing path that drops the whole
per-index set, with the admin endpoint's drop-and-rebuild as its inner step rather than its
whole extent. Two consequences to write into the design before it starts:

- **The budget being capped is threads as well as bytes (M0-b).** Every open `IndexWriter`
  carries `indexer_num_threads` (default 1) plus `merge_num_threads` (default 2) — three OS
  threads per open index, which the thread-topology essay in `node/mod.rs` states and E5 does
  not. A cap expressed only in megabytes leaves the thread count uncapped, and at two hundred
  tenant indexes that is the ~600 threads before the ~12.8 GiB.
- **`read_cache` is gone, so this item has one fewer extent to bound (M0-k, 2026-09-19).** It
  held 1024 document bodies per index — one of the two large maps, and 1024 × index count of
  resident memory that this item would otherwise have had to cap. It was deleted rather than
  capped, because it was a third caching layer over redb's page cache and the operating
  system's, and measured net-negative on any access pattern that is not a small hot set. The
  large map that remains is `readers`, which holds a tantivy `IndexReader` with its segment
  readers and fast-field caches, and that one is not duplicating anything: it *is* the object.

### M2 — Cap decompressed bytes on the streaming ingest path

✅ **Done 2026-09-20.** The cap is in, and getting there turned up two bugs the finding had
not suspected.

The cap itself is what [C5](#c5--a-decompression-cap-on-the-streaming-ingest-path) asked for.
`write_stream_handler` takes a raw `Body`, which no extractor limit reaches, so it counts each
chunk against `AppState::max_body_size_bytes` and stops the moment the total passes it. The
refusal is a 413 carrying the same summary the success path returns, with `"status":
"refused"` — because a stream cut mid-body leaves documents written, and whether those are in
the index is the one thing the caller cannot work out for itself.

**The threat was unreachable, for a reason worth recording.** The first run of the new test
sent a gzip body and got back 400 *"expected value at line 1 column 1"*: the NDJSON parser had
been handed raw gzip. `routes.rs` used `tower_http::decompression::DecompressionLayer`, whose
own documentation opens *"Decompresses **response** bodies of the underlying service"*. The
request-side layer is `RequestDecompressionLayer` — a different type in the same module, one
word apart. No request body was ever inflated, for any codec, and both comments in the layer
stack said otherwise: *"Allow compressed requests — decompresses before the body limit above"*
and *"a compression bomb is measured expanded, not compressed"*. Two confident comments stood
in for the one test that would have caught it. Had the cap gone in alone, it would have been
unreachable code asserted by a test passing for the wrong reason — the shape
[M0-h](#m0--the-architecture-review-and-the-order-of-work) had just finished deleting.

**The layer was not merely absent; it was costing.** It sat *outside* `CompressionLayer`, and
it fills in `accept-encoding: br` on any request lacking one. So a response to a client that
sent no `accept-encoding` was brotli-compressed by the inner layer and brotli-*de*compressed by
the outer one before it left the process. `CompressionLayer` has been configured and
unreachable since it went in: no client ever received a compressed body, and every response
paid to produce one. Measured both ways against the old stack and the new before it was
believed, and pinned by `a_response_is_compressed_only_when_the_client_asks`.

With the swap to `RequestDecompressionLayer` making compressed ingest real, the codec set
became a decision rather than an inheritance: `decompression-gzip` and `decompression-deflate`
join the `decompression-br` that was already there, because brotli alone is not what an ingest
client sends. An encoding outside that set now gets 415 with an `accept-encoding` list, where
before it got a 400 complaining about the caller's documents.

Four tests, one claim each:
`a_write_stream_refuses_a_body_that_inflates_past_the_limit` (8 MB of NDJSON, a few kB on the
wire, against a 1 MB ceiling — with the cap disabled it answers 200 having written all 20,000
documents, which is C5's threat made visible), `a_write_stream_takes_a_deflate_body`,
`an_unsupported_content_encoding_is_refused_as_unsupported`, and
`a_response_is_compressed_only_when_the_client_asks`.

### M3 — Meter the write surface, and give anonymous callers their own bucket

✅ **Done 2026-09-20.** The remainder of
[C8](#c8--rest-has-no-rate-limit-and-anonymous-mcp-callers-share-one-bucket), which closes with
it. Both halves, and a third thing the first half turned out to need.

**The write surface is metered in documents, not requests.** All five routes —
`write_handler`, `delete_document_handler`, `bulk_write_handler`, `bulk_delete_handler`,
`write_stream_handler` — now charge before they do any of the work. The unit is the point: a
`_bulk` body may carry thousands of documents, and charging it the single token a search costs
would have left the expensive direction — the one that also grows the disk — bounded by nothing
but `max_concurrent_requests`, which is a bound on instantaneous concurrency and not on rate.
So the charge is what the request asks the node to index or remove: one for a single write or
delete, the array length for the two bulk routes, and one charge per micro-batch for the NDJSON
stream. A delete costs what a write costs, because it is a document through the writer, a commit
and a merge.

**A second setting rather than a second use of the first.** `[security.limits]
write_documents_per_minute` and `write_burst`, both `0` — off — by default, and deliberately
*not* falling back to `tool_calls_per_minute`. An operator who set that chose a number for tool
calls; charging their bulk imports against it on upgrade would be a release that broke ingest
for everyone who had taken the earlier advice. The two meters are separate budgets end to end,
which `a_spent_write_allowance_does_not_refuse_a_search` pins.

**The streaming route is the one that cannot charge up front**, because how many documents the
body holds is not knowable until it has been read. It charges a micro-batch at a time and, when
the allowance runs out, stops and answers `429` carrying the same summary the decompressed-size
refusal from [M2](#m2--cap-decompressed-bytes-on-the-streaming-ingest-path) gives — `items_written`,
`lines_received`, `batches`, plus `retry_after_secs`. A bare 429 would leave the caller unable
to tell which half of its file is in the index, which on a partially-consumed stream is the one
thing it cannot work out for itself.

**Anonymous callers get their own bucket, and the map stays bounded.** Where there is no
`key_id` the caller's address is the subject: an IPv4 address, or an IPv6 **/64**, since a
single host is routinely handed a whole one and metering per address would let one machine mint
2^64 buckets — the unbounded-map problem that keying by `key_id` exists to avoid. An IPv4-mapped
address folds back to its IPv4 form, so a dual-stack listener does not hand one caller two
allowances. Past 4096 groups per meter, buckets that have refilled to capacity are dropped: a
full bucket and an absent one admit exactly the same next request, so nothing is given away.
If every tracked group is still spending, further addresses share the old single bucket — which
is to say the worst case under an address flood is exactly the behaviour this node had before,
and no worse. A key always outranks the address it connected from; two keys behind one NAT are
two tenants.

**What the first half needed.** The subject is decided once, in `authorize`, where the key and
the socket are both in hand, and travels to handlers as a `Caller` extension and to the MCP
dispatcher inside the identity handle — `McpAuthz` gained a defaulted `peer_addr()`, since
`/mcp` is one JSON-RPC path and everything below it sees only what the gate attached. The peer
address is now read on every request rather than only when the audit trail is on; it is one
extension lookup either way. `ToolRateLimiter` became `RateLimiter` because it no longer meters
only tools, and a 429 now carries `Retry-After` — the limiter always knows its number, and the
bucket's whole contract is that obeying it works, which is worth nothing to a caller never told
the number in a form a client library reads.

**`check-config` reports it.** A new `rate` rule names which meters are set, and warns on any
non-`local` profile when either is open — including the case M3 itself is about, reads metered
and writes not, which it calls the wrong half.

Nineteen tests. Thirteen in `ratelimit.rs` for the buckets (separation of the two meters, the
per-document charge, per-address metering, the /64, the mapped address, the bound on the map,
and that a full bucket is the only thing forgotten); three in `authz.rs` for the wire, which is
what a bucket test structurally cannot see — an address that never reaches the limiter leaves
every unit test passing; and six end-to-end in `tests/write_rate_limit.rs` against the real
binary, for the status codes and the `Retry-After` header an SDK is built to hide. All four
enforcement tests were run against the code with the charge removed and fail there; the two
that assert the surface stays *open* — unmetered by default, and unmetered by a tool rate alone
— pass either way, which is what they are for.

### M4 — Per-key resource quotas

✅ **Done 2026-09-25.** Built per *tenant* rather than per key, which is what the heading's
"single tenant" meant: a key carries `tenant = "acme"`, keys naming one tenant share its quota,
and `[security.tenants.acme]` sets `max_indexes` and `max_bytes`. Both `0`, unlimited, by
default, and a tenant with no entry has no ceiling — an upgrade changes nothing until an
operator writes one. Document count was dropped from the minimum set: bytes bound the disk,
count bounds resident memory, and a document cap bounds neither better than those two do.

**Ownership is a stamp on the schema, written once at the mint.** `IndexSchema.tenant` is set
where the index is created and nowhere else — not refreshed on later writes, so a tenant cannot
shed usage by having another key write once. Two holes were found wiring it and closed before
enforcement landed: a body-supplied `tenant` on a write or `PUT /_config` (now overwritten from
the key at the handler), and an admin re-declaration silently unstamping an index and handing
its owner their quota back (now preserved from durable state unless the prior record is a
deletion, in which case the declaring key owns what it creates).

**`max_indexes` is exact, at both mints.** The implicit mint in `staged_schema_validation` and
the explicit one in `orch_create_config` both run on the orchestrator mailbox, so a count taken
there from durable schemas cannot race another mint. Counted fresh per mint rather than cached —
mints are rare, and a running total is the thing that drifts. Clearing an index's data keeps its
schema and so its slot; `?delete_schema=true` frees it. The integration test caught that
distinction, and the test was wrong, not the code.

**`max_bytes` is checked against a reading, and the overshoot is stated.** A per-write exact
figure is a directory walk per index, the cost `commit_index` had removed. Instead
`TenantQuotas` holds a reading — the listing's `total_size_bytes` per index, summed under its
owner — refreshed off the write path, single-flight, when a write finds it older than 10s. A
stale reading still decides, so no write waits on a measurement; a refresh that fails or hangs
(30s timeout) keeps the previous reading and clears its flag, so it cannot wedge the table. The
cost is up to one interval of ingest past the ceiling, and that is in CONFIGURATION.md, not
glossed. Bytes are charged to the index's owner, not the writer: an admin writing into a tenant's
index at its ceiling is refused too. Checked on all four write paths (engine and actor, single
and bulk); for a write that mints, the minting tenant is the owner, so a fresh index is no way
round the ceiling. Per node: in a cluster each node checks its own share.

**Refused `403`, with its own verdict.** `OrchestratorError::QuotaExceeded` →
`RemoteVerdict::QuotaExceeded` (wire tag `quota-exceeded`), so a peer's refusal of a forwarded
write stays a refusal rather than reading as a `500` that invites a retry that cannot succeed.
Not `400` (nothing is malformed) and not `503` (retrying unchanged will not help). MCP maps it to
a caller error.

Tests: eight unit tests on the decisions (no entry is no ceiling, `0` is unlimited per ceiling,
refused *at* the cap and only for that tenant, unowned writes never refused, no reading allows,
byte ceiling per tenant, a stale reading decides then is replaced, owner follows stamp or mint),
the verdict surviving the wire, and two integration tests against the real binary — the
index ceiling on both mint paths with another tenant, the operator and an emptied index checked
alongside, and the byte ceiling refusing within one refresh interval, including through a fresh
index and an admin key.

### M5 — Per-index capability subtraction

✅ **Done 2026-09-25.** C1 (Phase 14 Stage C3) promoted, and its own entry already
named the reason: *risk if unfixed: multi-tenant isolation*.

`index_overrides = { audit = "reader" }` on a key stanza: on the named index the key holds that
role instead of its own. Written as a role rather than a capability list because a key's
authority has to stay legible at a glance, and because an override that can only name an
existing role cannot invent an authority the vocabulary does not have.

**Subtraction is enforced at load, not assumed.** An override holding a capability the key's own
role does not is refused at startup, naming the capabilities it would have added — the failure
worth preventing is an operator writing an override believing it restricts a key and it quietly
granting instead. Silently clamping was the other candidate and is worse: it honours a config
nobody wrote. An override naming an index outside `allowed_indexes` is refused too, because it
reads as protection and provides none.

**Both surfaces, which was the part that could have been a fiction.** The HTTP gate checks at
`decide`, after scope and separately from the role check, so *"your role cannot do this anywhere"*
and *"your role cannot do this here"* stay distinguishable to the caller and in the log. `/mcp`
could not reuse that: a single JSON-RPC path cannot be classified from the outside, so the
dispatcher checks capability before any argument is decoded and cannot know which index is in
play. `McpAuthz` therefore gained `has_on(capability, index)` — defaulted to the
index-independent answer so a host without the notion is unaffected — and `check_index`, which
every index-naming tool already passes through, now asks it. Enforcing on REST alone would have
left the surface where an agent does the writing unguarded.

Seven tests: the subtraction withholding write on one index and nowhere else, read surviving it,
the refusal naming role/index/capability, escalation refused at load, an out-of-scope override
refused at load, scope refused before the subtraction is consulted, and the MCP identity
honouring it. Verified live: `403 this key is restricted to role 'reader' on index 'audit',
which does not hold the 'write' capability`, with writes elsewhere still `200`.

### M6 — Close and re-measure the bulk lane

✅ **Done 2026-09-25 — the exit criterion is met; see session 3 below. Confirmed on the cut
binary 2026-09-27, session 4, with OB22 in it.** ◐ until then: measurement
only, and the first session found a blocker. Corrected 2026-09-25.
This entry was written on
2026-09-19 claiming [F8](#f8--the-overload-gates-do-not-cover-the-bulk-write-path) item 3 as the
last of its three still open. It was already closed: `490608b` landed it on 2026-09-17, two days
after F8 was written and two days before this entry said otherwise. Bulk ops are worker-eligible,
carry their own `OpClass`, and fold into the blend the door judges on — see
[F8 item 3](#f8--the-overload-gates-do-not-cover-the-bulk-write-path) for what shipped.

**F8's marker has now been wrong twice, in the same direction, for the same reason.**
[L20](#l20--the-retrospective-and-the-sequence-into-the-next-cycle) moved it 📋 → ◐ on
2026-09-19 because two of its three items were already done; this correction moves it ◐ → ✅
because the third was too, on a day that fell between those two events. The pattern is specific
and worth naming: an item is written up from a measurement, the fix lands in a later session
under a different heading, and nobody walks back to the entry that predicted it. Reading the code
before scheduling the work is [M7](#m7--redact-the-cluster-psk-in-debug)'s lesson, and it cost
twelve days there against eight here.

**So no code is owed and the measurement is the whole item** — which was always the larger half.
Three arms, one session, one harness:

- **The bulk lane**, which is the item's name. Every table in F8 was taken against a binary where
  a bulk write held the actor mailbox for its entire fan-out. `490608b` replaced that design and
  nothing has re-measured it, so the exit criterion — goodput that degrades rather than
  collapsing — has no evidence either way.
- **The single-write lane**, which F8's caveats flag and no arm has ever covered: `Write` *is*
  worker-eligible, so it should be covered, and that is an assumption until an arm says so.
  Whether a retrying client deepens any of it is the other half of the same caveat.
- **The read lane** — **M0-f rides the same session**: shard-independent query preparation is
  repeated per shard, and its size is owed an arm rather than an estimate.

**The harness is ready.** [F2](#f2--an-open-loop-load-generator)'s `cameodb-bench` takes
`--mode bulk|write|search`, `--rate` and `--rate-steps`, offers Poisson arrivals from a seed, and
judges itself first — reporting a run `INVALID as a statement about the node` rather than
presenting a number it cannot stand behind.

**Expect two runs, not one.** [M4](#m4--per-key-resource-quotas) and
[M5](#m5--per-index-capability-subtraction) add refusal paths on the write ingress and will move
the overload curve by design, and the exit criterion is a statement about the shipped binary. This
run is the baseline that attributes the curve to `490608b`; a shorter confirmation arm belongs at
the cut.

The F7/F8 precedent is the standard here: this lane's behaviour has twice been worse than the
reasoning predicted, and only a run has ever settled it.

**Session 1, 2026-09-25 — the bulk lane, and it did not reach an open-loop arm.** Three closed-loop
arms on the F8 protocol. Two results, one expected and one not.

*Expected, and it closes the question F8 left open.* `dispatch.round_robin_sends` is **non-zero on
every bulk arm** — 269, 217, 559 — against the **0** F8 measured, which was the tell that no bulk
work reached the worker pool at all. Bulk is served on the pool, `OpClass::Bulk` is carrying its
samples, and `490608b` does what its message says. The third time this lane has been measured is
the first time the gates can see it.

*Not expected.* The capacity probe wedged the node. Root-caused and fixed the same day as
[OB14](../ROADMAP.md#ob14--a-timed-out-request-never-leaves-the-worker-pool-and-the-node-degrades-until-it-is-restarted):
a `DashMap` self-deadlock in `should_commit_writer` parked every shard's writer thread once its
budget entry passed a 30s TTL, and each write that then timed out left a worker slot behind. With
it fixed the same arm pair runs clean at 26,000 docs/s, four arms back to back hold `gap 0` and
`green`, and `SIGTERM` stops the node again.

**The exit criterion — goodput that degrades rather than collapses — is still unmeasured**, and
saying otherwise from these arms would be the mistake this entry was just corrected for: they are
closed-loop, and the criterion is an open-loop statement. What changed is that the lane now stays
up long enough to ask. The three arms, from a wiped volume, in one session, are still owed.

**Session 2, 2026-09-25 — the scaling sweep.** Closed-loop, release profile (LTO, stripped),
M5 Pro, 15 cores, harness co-located, one index per node, each configuration from a wiped volume.
Single runs: read the shapes, not the third digit.

*Shard count, at a load point that actually saturates (concurrency 64, batch 2000):*

| shards | bulk docs/s | CPU cores of 15 | pool gap |
|---|---|---|---|
| 1 | 122,045 | 1.0 | 0 |
| 2 | 163,185 | 1.4 | 0 |
| **4** | **172,120** | **1.7** | 0 |
| 8 | 109,904 | 1.4 | 0 |

Sharding pays to about four and then reverses: 1→2 is +34%, 2→4 is +5%, 4→8 is **−36%**. A bulk
request fans out to every shard and waits for the slowest, so each added shard buys parallelism
and pays a tail-latency tax on every request; past four the tax wins. **The default of 4 is the
right default**, which is worth knowing rather than assuming.

*Load shape, at 4 shards — far the larger lever, and batch size is most of it:*

| concurrency | batch | in-flight docs | docs/s | p50 | cores |
|---|---|---|---|---|---|
| 8 | 500 | 4k | 15,117 | 267ms | 0.6 |
| 16 | 500 | 8k | 25,342 | 324ms | 0.8 |
| 64 | 2,000 | 128k | 157,514 | 725ms | 1.7 |
| 128 | 2,000 | 256k | 147,830 | 1,629ms | 2.0 |
| 32 | 5,000 | 160k | 185,388 | 787ms | 2.3 |
| 32 | 10,000 | 320k | 265,052 | 1,014ms | 3.1 |
| **8** | **50,000** | **400k** | **320,997** | **1,055ms** | 3.3 |
| **32** | **20,000** | **640k** | **324,435** | 1,520ms | 3.8 |
| 16 | 50,000 | 800k | 251,655 | 2,111ms | 3.1 |
| 32 | 50,000 | 1.6M | 233,579 | 4,921ms | 2.9 |

**28,261 → 324,435 docs/s, 11.5×, with no code change.** Batch size is the dominant term and
keeps paying to 20,000; concurrency is the smaller one and turns against you early. The two are
not independent — what the node responds to is roughly **documents in flight**, the product of
the two — and the plateau sits near 400,000 of them at about **320,000 docs/s**. Past that,
offering more buys latency and nothing else: 1.6M in flight is *slower* than 400k and five times
the p50.

**Where the two reversals matter for an operator.** At batch 500 more concurrency helps and the
knee is 64. At batch 20,000 concurrency 32 already beats 64, and at batch 50,000 concurrency 8
beats both — 320,997 docs/s at a p50 of 1,055ms against 233,579 at 4,921ms for four times the
concurrency. **The best operating point is few large batches, not many small ones**, and an
importer tuned the other way pays for it twice, in throughput and in tail latency.

*What is not the limiter, tested rather than assumed* (4 shards, concurrency 16, batch 500):

| variant | docs/s | cores |
|---|---|---|
| baseline, `wal_sync = true` | 28,261 | 0.8 |
| `wal_sync = false` | **22,006** | 0.6 |
| `indexer_num_threads = 2` | 27,219 | 0.8 |
| `indexer_num_threads = 4` | 27,384 | 0.8 |

Durability is not the constraint — turning fsync off made it *slower* — and indexer threads do
nothing. **CPU peaked at 3.9 of 15 cores, 26%, at the 324,000 docs/s plateau**, and sat at 0.6–0.8
for every configuration below it. The ceiling is not the box.

**The pool stayed honest throughout.** `round_robin_sends` minus `jobs_completed` read **0** after
every one of the twenty-eight arms above, across eleven-fold swings in offered load — which is
[OB14](../ROADMAP.md#ob14--a-timed-out-request-never-leaves-the-worker-pool-and-the-node-degrades-until-it-is-restarted)'s
fix holding under far more load than the run that found it.

**The diagnosis, and it is the same structure as OB14 seen from the other side.** High latency at
low concurrency (267ms for a 500-document batch at concurrency 8), throughput that rises with
offered load, CPU flat: the write path is **latency- and serialization-bound, not CPU-bound**.
One writer thread per shard, a oneshot round-trip per slice, coalescing in between — that is what
caps it, and it is the same machinery a single parked task was able to take down. The remaining
~9× of this box is behind that, and it is 0.4.0-shaped work rather than a patch.

**A correction worth keeping.** The first pass of this sweep ran at concurrency 16 / batch 500 and
concluded that *one shard beats four*. That was an artefact of offering too little load: at a
point that saturates, four beats one by 41%. A scaling claim taken below the knee measures the
harness, which is [F2](#f2--an-open-loop-load-generator)'s own lesson arriving by a different road.

**Not measured here.** Search throughput — the read arms ran after the write arms, so each
configuration searched an index of a different size and the numbers are not comparable across
rows. Open-loop behaviour, which is the exit criterion and is still owed.

**The three weaknesses OB14 exposed are now closed too** — ✅ 2026-09-25, in the same session.
They were not closed by OB14's fix and did not need to be; each is a way for *any* stuck
operation to take the pool down, and a node should survive one rather than depend on there never
being one.

- **The pool's accounting is RAII.** `PoolSlot` holds `in_flight`, `outstanding`, the completion
  tally and the semaphore permit, and releases all four in `Drop` — so they are released however
  a job ends, rather than by statements at the tail of a task that may never reach it. A job that
  leaves without finishing increments the new `jobs_dropped` counter, reported on
  `/_admin/workers`: the point is that the next leak of this kind is *audible*, which this one
  was not until the node stopped serving. `jobs_completed` and `jobs_dropped` are about the
  *work*; a capped job still answers its caller with an error, so nobody waits on a channel that
  will never be written.
- **F7's dequeue check is reachable under saturation.** The loop now receives first, checks the
  deadline *before* waiting for a permit, and checks it again once one is in hand — the wait for
  capacity is itself spent budget. An already-dead job is refused without occupying a slot a live
  one could use.
- **A worker task is bounded.** `WORKER_LIVENESS_MULTIPLE` (twenty budgets, ceiling five minutes)
  reclaims the slot of an operation that has stopped being slow and started being stuck. It is a
  liveness backstop and not a deadline — F7 deliberately lets admitted work finish, and a cap
  tight enough to act as a deadline would shed work about to succeed. Firing it logs at `error`
  and counts as dropped, because it is a defect report rather than a shedding path. No budget
  configured still means the pre-F7 contract, uncapped.

**Both tests were checked against the code they pin, not merely written.**
`an_operation_that_never_returns_costs_one_slot_not_the_pool` fails without the cap — *"a parked
job was never answered, its slot is still held"* — and `a_stale_job_is_shed_even_when_every_permit_is_held`
fails against the old ordering. The second needed correcting first: an earlier draft passed
against the old ordering because the liveness cap fired inside its window and shed the job for the
wrong reason. Its budget is now long enough that only the ordering can explain the result, which
is the difference between a test and a decoration.

**Measured end to end on the F8 overload configuration** — 1s timeout, `max_concurrent_requests`
3000, bulk at concurrency 256:

| | before | after |
|---|---|---|
| goodput under overload | **0 ok/s** | **89 ok/s** |
| refused at admission | 0 | **42,312** |
| `abandoned` — F7's shed | **0, unreachable** | **5, the guard fires** |
| `jobs_dropped` | — | **0** |
| `in_flight` at rest after | **pinned at the width** | **0** |
| `/_cluster/health` under load | `408` at 1,001ms | **`200` at 1.4ms, green** |

Goodput degrades instead of collapsing, the door refuses cheaply instead of absorbing, and the
node answers its own health probe throughout. **This is the exit criterion's shape but not its
evidence**: these arms are closed-loop, and the criterion is an open-loop statement. The three
arms are still owed.

*One reading note for whoever runs them.* `round_robin_sends` minus `jobs_completed` is a leak
indicator only while nothing is being shed — a job refused at dequeue is sent and never completed,
by design, so once `abandoned` is non-zero the difference equals it. The gauges that mean
"something was lost" are `in_flight`, `queue_depth` and `jobs_dropped`, and all three read zero
above.

**Capacity is not comparable to F8's tables and should not be read against them.** The probe
measured 11 bulk req/s at concurrency 4 against F8's 56, but the binary, the batch size, the seed
and the machine all differ, and the probe was itself degrading as it ran. It is a number for
choosing open-loop rates, not a regression.

**Session 3, 2026-09-25 — the three open-loop arms, and the exit criterion.** From a wiped volume
per arm, in one session: F8 protocol (4 shards, `search_threads = 2`,
`max_concurrent_requests = 3000`, `request_timeout_secs = 1`, `wal_sync = true`), 200,000
documents seeded, Poisson arrivals, 20s steps, release build, harness co-located. Every arm ran
on `bccb5b7` and on `9fd6b3d` — the build session 2 measured, before M5, M4, M8 and O4 — back to
back, so drift lands on both. Harness lag p99 stayed under 1.5ms and no arm dropped an arrival.

| lane | offered | `bccb5b7` ok/s | `9fd6b3d` ok/s | refused, `bccb5b7` |
|---|---|---|---|---|
| bulk, batch 500 | 60/s | 59, sustained | 59 | — |
| | 120/s | **105** (52,419 docs/s) | 104 | 275 × 503, **0 × 408** |
| | 300/s | **116** (57,754 docs/s) | 108 | 3,724 × 503, **0 × 408** |
| single write | 2,000/s | 1,987, sustained | 1,987 | — |
| | 4,000/s | 1,116 | 1,290 | 46,455 × 503, **10,218 × 408** |
| | 8,000/s | 951 | 1,045 | 132,520 × 503, 8,325 × 408 |
| read | 1,000 / 2,000 / 4,000/s | **836 / 852 / 847** | 876 / 876 / 860 | 503 only, 0 × 408 |

*Bulk and read meet the criterion outright.* Goodput is flat from 2× to 5× overload with the
excess refused as `503` — F8 measured **0 ok/s and 100% `408`** at the same bulk rates — health
answered `200` throughout, and an overload-then-relief ramp (300 → 15 bulk/s, 4,000 → 300
searches/s) served the full offered rate from the first second of relief, where F7 measured
4–12s of zero. `jobs_dropped` read 0 on every arm of both binaries; the pool's `gap` equals
`abandoned` exactly, which is the dequeue check shedding, not a leak.

*The single-write lane did not*, on either binary: at 2× it kept about half its capacity, 15% of
requests timed out, and health failed. That was
[OB15](#ob15--every-refused-request-was-an-error-line-and-under-write-overload-the-logging-cost-half-the-goodput)
— one `ERROR` line per refusal, written synchronously on the runtime the write path runs on —
found, isolated and fixed in this session. On the fixed binary the lane holds **2,621 ok/s at
2× and 2,541 at 4×**, zero `408`, health ≤ 518ms, full rate from the first second of relief; bulk
and read did not move.

*M4, M5, M8 and O4 cost nothing measurable.* Every pair is inside run-to-run noise, closed-loop
probes included (bulk 27 req/s on both, writes 643 against 645/s). Reads read ~3% lower on
`bccb5b7` in this session and higher than both on the fixed binary (884/872/871) in the next, so
that difference is noise and not M8's query preparation.

**The criterion is met** on the binary that carries the OB15 fix: goodput that degrades rather
than collapsing, on the bulk lane and the single-write lane, with the read lane holding too. What
remains is the short confirmation arm at the cut, which is release mechanics rather than this
item.

**Session 4, 2026-09-27 — the confirmation run, and OB22 costs a single node nothing.** The
question this time was narrower than the criterion: [OB22](#ob22--an-orchestrator-waited-on-peers-while-holding-its-mailbox)
rebuilt how the orchestrator answers — deferred answers, a peer lane, bulk always handled
locally, health counting indexes off the request path — and was measured only on a cluster.
So an A/B on one standalone node: `1456256` (the last commit before OB22) against `cd1c9c2`, both
release builds, M5 Pro, harness co-located, each binary from a wiped volume, two rounds with the
order reversed in the second so drift lands on both. The two arms that looked borderline after
two rounds were given four more.

*Closed loop, F5 protocol* (defaults, 4 shards, `wal_sync`, 5,000 seeded, 5 s + 20 s per arm):

| arm | `1456256` | `cd1c9c2` | Δ |
|---|---|---|---|
| search c8 / c16, ok/s | 22,353 / 31,010 | 22,454 / 30,774 | +0.5% / −0.8% |
| write c8 / c16, ok/s | 376 / 602 | 377 / 609 | +0.3% / +1.2% |
| mixed c8, search / write ok/s | 19,573 / 360 | 19,582 / 360 | 0% |
| mixed c16, search ok/s, n = 6 | 22,128 | 21,803 | −1.5% |
| bulk c4 / c16, batch 500, docs/s | 48,492 / 131,367 | 47,963 / 129,764 | −1.1% / −1.2% |
| bulk c64 × batch 2,000, docs/s, n = 6 | 303,707 | 301,648 | −0.7% |

After two rounds the bulk peak read −3.9% and mixed-c16 search −2.5%; neither survived the extra
rounds. The bulk peak's ranges overlap (293k–314k against 298k–310k) and mixed-c16's paired
differences run from −4.8% to +3.1% — while the box itself drifted ~10% between rounds, on both
binaries alike.

*Open loop, the session 3 protocol*, with the bulk lane pushed further because its capacity has
moved (below):

| lane | offered/s | `1456256` ok/s | `cd1c9c2` ok/s | refused |
|---|---|---|---|---|
| bulk, batch 500 | 60 / 120 / 300 | 59 / 118 / 300 | 59 / 119 / 302 | ≤ 29 × 503 |
| | 600 | 540 (270k docs/s) | 545 (272k docs/s) | 9–11% × 503 |
| | 1,500 | 536 | 536 | 64% × 503, 27–46 transport, **0 × 408** |
| single write | 2,000 / 4,000 / 8,000 | 1,987 / 2,630 / 2,487 | 1,987 / 2,634 / 2,437 | 503 only, **0 × 408** |
| read, 200k docs | 1,000 / 2,000 / 4,000 | 730 / 722 / 711 | 717 / 707 / 703 | 503 only, **0 × 408** |
| relief: bulk / write / read | 1,500 → 60, 8,000 → 300, 4,000 → 300 | full rate from the first second | the same | none after the drop |

Goodput is flat from just over capacity to about 3× it on the bulk and single-write lanes, and
to about 5× on reads, the excess refused as `503`. After every arm on both binaries
`jobs_dropped` and `in_flight` read 0, and all 8,250 health probes answered `200`. **The criterion still holds on the binary
being cut, and nothing in OB22 moved a single node's numbers outside run-to-run spread.**

*Two absolute shifts since session 3, on both binaries, so not OB22's and not isolated here.*
The bulk lane went from 116 ok/s at 300 offered to ~540 sustained — nearly 5× — which is most
likely [F9](#f9--commit-on-a-clock-not-a-count): session 3's commit by count committed on nearly
every batch of a bulk load. Reads went the other way, 703–730 against 836–884; that one is
unexplained and wants its own A/B before it is called anything.

*Three findings, all on both binaries. The first two are fixed — ✅ 2026-09-27, below — and the
third is a sizing note:*

- **A health probe's `GetIdentity` ask runs past its budget under write overload** — half of a 1 s
  request timeout, so health p99 sits at ~505 ms and every such probe logs an `ERROR` line.
  `cd1c9c2` logged half as many (1,241 against 2,377 over the session), because OB22's index
  counts took the `ListIndexes` ask off the probe; `GetIdentity` is the other half. The node's
  identity does not change while it runs, so the ask is avoidable, and a line per probe is
  [OB15](#ob15--every-refused-request-was-an-error-line-and-under-write-overload-the-logging-cost-half-the-goodput)'s
  shape on a smaller scale. **Fixed:** health reads the identity from state set at startup and
  the shard count from the lock-free shard placement — every shard enters the shard map and the
  placement's live set in one step and none leaves, which a test now pins. Nothing on the probe
  asks the orchestrator any more. Under bulk overload health p99 fell from 502 ms to 0.9 ms and
  the node's `ERROR` lines from 116 to none.
- **A search whose every shard was abandoned for budget answers `500 Internal Server Error`** —
  "no shard could run this query … spent 1000ms of a 1000ms budget before a worker could start
  it". That is F7's shed, and a shed should be the `503` the rest of the node answers; `500`
  tells a client not to retry what it should retry. **Fixed:** a gather whose every shard was
  shed answers with the shed itself, and a shed shard no longer outvotes the shards that refused
  a query as the caller's mistake. The test fails against the old code with exactly the measured
  shape. On the large-index read arm: 49 `500`s and 405 `ERROR` lines per run before, none
  after, with health p99 at 0.8 ms against 506 ms.
- **Reads on a large, still-merging index collapse under a 1 s timeout.** A first pass ran the
  read arm after the bulk and write arms, against ~5M documents, and took 7–31 ok/s with ~1,000
  `408`s per step on both binaries. That arm was discarded as a comparison against session 3 —
  which read a freshly seeded 200k — but the regime is real: at `search_threads = 2`, searches
  over that index cost close to the whole budget.

### M7 — Redact the cluster PSK in `Debug`

✅ **Done 2026-09-19 — by discovering it had been done on 2026-09-07.**
[C6](#c6--redact-the-cluster-psk-in-debug) carries the detail. Every route the key could take
out of the process was already closed: redacted `Debug` on both the config and the resolved key,
`skip_serializing` on the field, a fingerprint in the swarm's log, a scrubbing `Drop`, and a
refusal that reports a malformed key's length and nothing else.

One gap was real and is now closed. `psk_is_not_printable_or_serializable` pinned the `Debug` and
serialization routes, but nothing pinned the refusal — `load_psk`'s error message is the one
place a malformed secret reaches an operator's log, and a comment claiming it is safe is not a
test. `a_refused_psk_does_not_appear_in_its_own_error` covers both arms of that check, a value of
the wrong length and one of the right length that is not hex, and it fails when the message is
made to echo the value.

**Cost of the item as planned: zero. Cost of not checking first: the twelve days C6 spent
marked planned.** Worth remembering before the next "cheap and unchanged" item is picked up —
read the code before scheduling the work.

### M8 — Re-decide the query complexity caps

✅ **Closed 2026-09-25 — prefix floor and default-field cap shipped; the clause cap deferred.** Originally
📋 **a decision, not necessarily code — and its premise is now true.** [C2](../ROADMAP.md#c2--query-complexity-caps)
was deferred on the reasoning that *rate limiting already bounds what a key costs the node per
unit time*. That reasoning is sound, and the premise was false on the write surface until
[M3](#m3--meter-the-write-surface-and-give-anonymous-callers-their-own-bucket) closed it on
2026-09-20. What is left is to re-read C2 against a multi-tenant node and either re-affirm the
deferral, or take it up.

**Where a cap would go, corrected 2026-09-25.** There are three `parse_query_lenient` call sites,
not two, and since [L12](#l12--storagesrclibrs-is-9961-lines-of-which-one-impl-block-is-4460) they
are all in `storage/src/search.rs`: one in `validate_query`, which parses for its errors and
discards the query, and two in `search_documents`. The split bears on where a refusal belongs — a
cap enforced at the `validate_query` site can *report* the limit to a caller asking whether a query
is acceptable, instead of only refusing it at execution. The same file's header already records
one unauthenticated way to wedge a search thread through this parser
(`fold_untokenizable_whitespace`, `storage/src/query.rs`), which is the shape of reasoning this
decision is being asked to generalise.

One thing M3 changed that bears on the decision: the rate limiter now meters an *unidentified*
caller too, so the deferral no longer rests on a node having issued keys.

**2026-09-19 — [M0-j](#m0--the-architecture-review-and-the-order-of-work) gives this a number.**
An unqualified term is expanded across every indexed text field, so on a two-hundred-field index
`alpha` costs 160 µs against 20 µs on a five-field one — 8×, close to linear, and that is
real execution rather than overhead. Schema width is the tenant's choice and the cost is the
node's, which is the shape of problem a complexity cap exists for. Re-reading C2 now has this to
read against, and a cap on the *default-field count a bare term may expand to* is a candidate the
original entry did not consider, alongside the ones it did.

**2026-09-25 — the prefix half is taken up; the clause cap is still to decide.** Reading C2
against the code found what M0-j had not measured: tantivy's only built-in expansion cap is its
*phrase* prefix's `max_expansions = 50`, applied per segment (verified — one segment returned 50,
several returned all 100). An unquoted `field:pre*` is not a prefix to tantivy at all: the `*`
is dropped and `pre` matched as a term. CameoDB's rewrite into a range is what makes it a
prefix — and a range has no limit (`range_query.rs:116` passes `None`). Measured on a 10M-document
shard, a one-character prefix covered 625k terms on a hash field and cost **164.7 ms**; two cost
10.6 ms, three 0.7 ms; it scales with the shard (the 1M run was 8–13× smaller).

Shipped: **`[security.limits] min_prefix_length`, default 2** (`0` expands any). A shorter prefix
is matched as the literal term and noted, not refused — the treatment an unrewritable prefix
already had, so one short clause does not cost the caller the rest of the query. Two was chosen
over three because it removes the row that grows unbounded while keeping the two-character
prefixes people actually type. And the silent cases were closed while in the function: a prefix
with no field, a leading or inner wildcard, and a prefix inside a field group each matched a
literal term with no word to the caller, and each is now reported. Detected from tantivy's own
grammar parse rather than a text scan, and only where the field's analyzer really drops the `*`
— a raw field keeps it in the term, so `id:a*b` is an exact match and says nothing.

Then, the same day: **`expand_unqualified_prefix`** (off by default) turns a bare `pre*` from a
reported literal into one prefix range per text default field. Off because its cost is one range
per default field, and nothing yet bounds how many default fields there are — which is the next
item. The rewrite is placed by a text scan (it has to know *where* to write) but licensed by the
grammar: it runs only when the scan and tantivy's parse agree on which bare prefixes the query
holds, and declines to a note otherwise. The query settings also moved into one
`storage::QueryPolicy` on `StorageConfig`, so the next bound is a field there rather than
another edit to every place a config is built.

**Then B: `max_default_fields`, default 64, and a per-index `default_fields`.** Measured on a
realistic corpus rather than M0-j's 500 documents, which had understated it by some fifty times:
where the fields share a vocabulary the cost of an unqualified query grows about fourfold per
doubling of the fields, and with the shard — a 5-term query at 1M documents cost 120 ms across 32
fields, 513 ms across 64, and at 200k documents 5.2 s across 400. Where each field has its own
vocabulary, 400 fields cost 0.25 ms. Past the cap a bare term is **narrowed, not refused**: the
index's declared list in order, or its fields by name — name, because each shard's own field order
is a hash-map accident and every shard must pick the same fields. Refusal was proposed and
declined: a wide index without a declared list is a legitimate thing to have. What makes the
narrowing honest is that it is reported — `searched_by_default`, `default_fields_truncated`,
`default_search` per field, through `GET /_config`, the listing and the MCP tools, and on each
search it narrowed as `_narrowed_default_fields` with an MCP `_warning`, carried the way
`_approximate_sort` is — rather than attached as a discarded clause, which would have made every
MCP search on a wide index fail. Set only when the query had an unqualified clause, so a
qualified query on a wide index stays clean.
Query-time only: no reindex, and existing indexes pick it up on start. The list is in the schema
fingerprint only when declared, so no schema written before it changes thumbprint.

With the fields bounded, `expand_unqualified_prefix` defaults **on** (decided 2026-09-25): a
bare prefix costs one range per default field, and there are now at most 64 of them. The clause
cap (C) is left as it is — B bounds the width, `min_prefix_length` bounds each range, and M8
closes here.

Deferred, not done: a cap on clauses after expansion (terms × default fields), which would bound
a long query the way B bounds a wide schema; and cancelling a search already running on a read
thread, which is 0.4.0 work.

**Deliberately not in 0.3.5:** [D1–D3](../ROADMAP.md#d-phase-15--high-availability-reindex-replication--migration--planned)
(reindex, replication, migration), [A1](../ROADMAP.md#a1--mcp-streaming) and [A5](../ROADMAP.md#a5--semantic-routing),
[J2](#j2--a-json-field-should-mean-subfield-addressing)/[J3](#j3--the-flattening-lane-and-the-reference-that-describes-neither-lane-correctly),
[K1–K3](#k-phase-19--field-metrics-min-and-max--done),
[B1](../ROADMAP.md#b1--2f2--cpu-arenas-for-write--read--merge)/[B2](../ROADMAP.md#b2--2f3--per-arena-jemalloc-stats),
and the four 0.4.0 cleanup items together with automating the dependency gate — all of which
are 0.4.0 or later. [CH3](../ROADMAP.md#ch3--cursor-paging-search_after) is the closest call: deep paging is
a per-tenant cost multiplier and cursor paging is the fix, but it is a feature with a surface
change and it does not belong in a patch.

**Exit criteria for 0.3.5.** Resident memory is a function of data held rather than of index
names touched (M1, shown by a run that opens far more indexes than the cap); a compressed
ingest cannot expand past a stated ceiling (M2); every write route refuses past a per-key rate
(M3) and past a per-tenant total (M4); one key can be granted read-only on one index while keeping
write elsewhere (M5); an open-loop arm on the bulk lane and on the single-write lane both show
goodput that degrades rather than collapsing (M6); an evolving write costs one transaction and
one fsync rather than two, with no window between the document and the schema that made it
valid (M0-i); `node/` exports the ~18 names it is used for rather than 144 (M0 step 4);
`get_bulk_operation_budget` is either wired to the bulk path or deleted with its test, and not
both documented and dead (M0-h); and `scripts/validate/all.sh` runs clean at the cut, with
`cargo-audit` and `cargo-deny` installed and no `skip` line in its output.

## A. Phase 12 — MCP Server Integration — delivered items

The introduction to this group and its open items are in [ROADMAP.md](../ROADMAP.md), under [A. Phase 12 — MCP Server Integration](../ROADMAP.md#a-phase-12--mcp-server-integration--partial).

### A2 — The documentation pass

✅ **Done** 2026-11-30, in 0.3.11. The last piece was the syntax reference's home:
`validate_query` with no arguments returned the static reference, and every description pointed
there, so the only way to read the whole reference was a tool call that validates nothing. It is now
the `cameodb://syntax` resource, listed first by `resources/list` and readable by any key since it
names no index; `validate_query` with no arguments returns the same document, kept for a client
that does not read resources. The session instructions, the `validate_query` and
`search_across_indexes` descriptions, the crate README and `docs/MCP.md` name the resource as the
home, in the same change. The reference itself was not moved into `instructions`: those are held
short by a test, and the tool descriptions already carry the compact form.

Shipped earlier, in `crates/mcp/README.md` unless noted: client configuration for Claude Code,
Claude Desktop, Windsurf, Cursor and the MCP Inspector; a six-step usage workflow; the paging rules,
the resource URIs and the full query-syntax reference; session `instructions` from `initialize` and
the orchestrator skill over `prompts/get` (`crates/mcp/src/guidance.rs`). Done 2026-10-05:
`docs/MCP.md` with the operator's side of the surface and the index-design guidance for agent
context, and the stale "Recent Changes" section deleted.

### A4 — What a schema listing says about `id`, for projection and for sorting

✅ **Done** 2026-08-31. Two halves, both about the same field.

**Projection** ✅ **Done** 2026-08-31, and the remedy is the opposite of the one this item
proposed. The plan was that `id` "should stop being offered as something to *project*, while
remaining something to query". Withdrawing it from the listing turned out to be the worse of the
two options: `id:VALUE` still answers on a shadow index, so a description without `id` makes
`validate_query` report the working form as an unknown field — trading a silent empty projection
for a confident wrong warning.

So `id` stays listed, and the projection was made to work instead. A projection naming `id` is
rewritten to the name the hits carry before it is checked or applied, and the `id` entry carries
`returned_as` naming that field, on `describe_index` and on `validate_query`'s `available_fields`
alike. That is the only thing relating the two names on a surface where they otherwise read as
two searchable text fields of the same type. Opened by completion track item 3.

**Sorting** ✅ **Done** 2026-08-27, and smaller than this item first claimed. The audit filed it
as "`sortable: false` is wrong for `id` and its shadow name". Verification against a running node
narrowed it twice, and the correction is worth keeping: `sortable` means *exactly* sortable by
design — `the_schema_reports_which_fields_can_be_sorted_exactly` asserts `sortable: false` for a
text field with no fast column — so the flag was not lying, and the rule added to `SORT_RULES` in
the same session ("a text or string field without one is sorted approximately rather than
refused") already covers `id`, whose declared type is text.

What was genuinely missing was narrower and shadow-specific. A shadow field reads
`indexed: false, fast: false, sortable: false`, and the guidance says an unindexed field matches
nothing — so nothing told an agent that sorting by it works at all, let alone that it orders by
the identifier. Confirmed on a node: `sort=doi` on a shadow index returns the right order and
reports `_approximate_sort: "doi"`. `SHADOW_FIELD` and the orchestrator skill now say so, which is
one edit propagating to the per-field `query_hint`, the README, `validate_query` and the served
prompt.

Amended 2026-08-31: that name is the one the *hits carry*, not the one the request used. The two
differ when a caller sorts a shadow index by `id`, where reporting `id` named the single field
absent from every hit in the same response — leaving nothing to check the order against. Both
spellings now report the shadow name.

No flag changed. Reporting `sortable: true` for an approximate sort would break a contract a test
names, and adding a third state is not worth it while `fast` already answers "how well".

*Closed 2026-11-30:* the remainder filed here — the projection half, to be done with A2 — was done
2026-08-31, as above, and A2 closed on 2026-11-30, so the item moved to the archive.

### A6 — The syntax reference has drifted from the engine

✅ **Done** 2026-08-27, audited against the query path and then against a running node — which is
the part worth keeping, because probing corrected two claims that reading the code had produced.

**The machinery is sound and that is the point.** `crates/mcp/src/syntax.rs` is the single source
rendered into four surfaces — the `search_index` description, the reference `validate_query`
returns, the per-field and per-type `query_hint` on `describe_index` and `list_indexes`, and the
README block that `crates/mcp/tests/readme_syntax.rs` holds equal to it. `guidance.rs` is
test-pinned *not* to name query forms so the prose cannot drift either. Every correction below
lands in one file and propagates. What has drifted is content, not structure.

**Two entries are now false.**

- **`_seq`.** The rule says it is "present in every index and technically queryable". Stage 7
  retired it: a new index never declares it, `sort=_seq` is refused by name, and every listing
  filters it — `describe_fields`, `sorted_field_names`, `searchable_fields`, `sortable_fields`.
  The rule spends resident context telling an agent to ignore a field it cannot see. Delete it
  rather than correct it.
- **A refused sort is not described as a refusal.** 0.3.2 made a numeric or date field without a
  fast column a `400` naming the field, decided before any shard is asked. `SORT_RULES` says only
  that such a field "needs one to be sorted at all", which does not tell an agent whether the
  request errors or degrades — and that is the distinction that decides whether it retries with a
  different field or reads the results it got.

**Two entries understate what the engine accepts**, which costs an agent a conversion it did not
need to make, or a query form it avoided for no reason.

- **Dates.** The reference says "`YYYY-MM-DD` and RFC3339 are both accepted".
  `parse_date_str_to_tantivy` also takes naive datetimes (space or `T`, optional fractional
  seconds, dash or slash separators), `YYYY/MM/DD`, `YYYY.MM.DD`, `YYYYMMDD`, compact
  `YYYYMMDDHHMM` and `YYYYMMDDHHMMSS`, Unix epoch seconds at 10–11 digits, `YYYY-MM`, and a bare
  `YYYY`. The query path runs literals through the same parser, so every one of those works in a
  range, a comparison and an `IN` set: `created:2024` and `created:[2024-06 TO 2024-08]` are legal
  and undocumented. A literal outside Tantivy's representable range is silently clamped, which is
  also unstated.
- **Count-only.** `limit 0` returns `total_hits` and skips the key-value store entirely — the
  cheapest answer to "how many?" the engine has. It is documented only in the hand-written
  `search_index` schema string, so it is missing from `INLINE_MODIFIERS` and therefore from the
  README and from `validate_query`'s reference.

**Two caveats are thinner than the behaviour.** A prefix that cannot be rewritten as a range
matches the term exactly instead, and says so through the discarded-clause channel — which fails
an MCP call, so the agent needs to recognise it. And a facet path cannot contain a space: the
normalizer ends the path at whitespace or `)`.

**What the node said that the source did not.** Two of the date claims above were wrong when
first written, and both corrections are now rules in their own right: a bare date literal is an
*exact instant*, so `created:2024-06-15` means midnight and matches nothing unless a document
sits on that second — the most natural date query to write and the least likely to work — and a
literal containing a space must be quoted, because an unquoted value ends at the first space and
`12:00:00` is then read as a new clause reporting `12` as an unknown field. The sort refusal was
checked the same way, which is how the item learned that boolean, ip, json and facet are the
types that actually reach it, numeric ones being unreachable while [OB1](#ob1--fast-false-is-not-honoured-on-a-numeric-field)
stood — fixed 2026-08-27, so a numeric field that declines its column now reaches the refusal too.
`crates/storage/tests/date_query_forms_test.rs` pins all of it.

**One defect found while looking**, and fixed here because it is the same surface: two tool
descriptions shipped runs of nine and five literal spaces after each paragraph break. A `\` at
the end of a line in a Rust string swallows the following indentation; a `\n` written into the
string keeps it. A description sits in the caller's context for a whole session, and this is the
one class of defect there that no reviewer catches, because the source looks right. A test now
walks every tool description and refuses a run of two spaces outside the reference's own padded
table.

**Two more, filed rather than fixed:** [OB1](#ob1--fast-false-is-not-honoured-on-a-numeric-field)
reproduced, and [OB2](#ob2--a-facet-field-cannot-be-written-to) — a `facet` field cannot be
written to at all, which makes `field:/path/to/value` an operator advertised in four MCP surfaces
for a field type no document can carry.

**Verified aligned, recorded so it is not re-audited:** the `id:value` fast-path caveat matches
`parse_exact_id_query` condition for condition; a discarded clause does fail an MCP call;
`offset` and its `offset + limit` bound; the approximate-sort mechanics and `_approximate_sort`;
the shadow-field prose; `deny_unknown_fields` on every tool's arguments; the read-only hints and
the deliberate absence of `outputSchema`. The read-only claims in `INSTRUCTIONS` and the
orchestrator skill survive Phase 17 unchanged — deletion is a write, and no tool here writes.

### A7 — A short page and a stale count say nothing about why

✅ **Done** 2026-08-27. New with [Phase 17](#phase-17--record-deletion--done): deletion made a
transient state ordinary that used to be almost unreachable.

A search counts matches in Tantivy and fetches bodies from redb. A delete removes the redb row at
once and the Tantivy term at the next commit, so for the seconds in between a hit is counted and
has no body — `total_hits` says five and four hits arrive. `annotate_search_response` explains an
empty page, a page past the end and an approximate sort, and says nothing about
`hits_returned < min(limit, total_hits − offset)`, which is exactly this case.

The same divergence reaches the catalogue: `document_count` is Tantivy's `num_docs`, so
`list_indexes`, `describe_index` and `get_catalog_stats` over-report a deleted document until the
commit lands and the measurement cache expires.

It matters because of what the session instructions promise — *"never present an incomplete
result as a whole one"* — which an agent cannot honour on a signal it is not given.

**What landed.** `short_page_note` joins the `_warning` notes, on the one condition paging cannot
explain: fewer hits than `min(limit, total_hits − offset)`. It says how many are missing, why the
two numbers can disagree, and what the count then means. Silent on a full page, on a last page
holding the remainder, on an empty result — which `zero_results_advice` already speaks to — and
on a count-only query, which asks for no hits at all. Verified through `tools/call` across all
four states of one delete: clean, short, count-only, and after the commit.

**The count keeps its number**, which was the other decision and the less obvious one. It is
Tantivy's `num_docs`, so it is the count *as of the last commit* — and that is exactly what
`total_hits` is too. Making it read redb instead would give a number no search agrees with, and
two honest-looking figures that never match is worse than one figure with a stated boundary. So
`describe_index`, `list_indexes` and `get_catalog_stats` now say what their counts are counts of.

### A8 — What a field tells an agent about matching it

✅ **Done** 2026-11-09, in 0.3.10. Found by reading the live indexes the way an agent does: on a
19.7M-row book index, `authors:"Austen, Jane"` finds 24 books, `authors:"austen, jane"`,
`unit_type:Book` and `category:Novels` find none, and `validate_query` said all three parse with no
warning. A `string` field matches its whole value in its own case, and nothing an agent read said
so: the `string` hint was "Exact value, not tokenized" followed by every caveat of every operator
the type supports, a stemmed prefix's among them; an `i64` hint explained how text ranges compare.
The gazette's schemas showed how often it bites — one list of body names mixes
`Vlada Republike Hrvatske` with `PREDSJEDNICA REPUBLIKE HRVATSKE`, places are written
`Sastavljeno u Parizu` and `SASTAVLJENO U PARIZU`.

**What landed**, with no change to storage or the wire:

- **Hints carry only their type's caveats, each under its operator.** An operator's caveats are
  scoped to the types they are true of (`Caveat`), the hint attributes each to its form
  (`` `field:pre*`: … ``), and the comparison form no longer repeats the range's. The `string`
  summary says the whole value is one term, case, spaces and punctuation counting, quoted and
  copied as the data writes it; a string prefix is case-sensitive.
- **`tokenizer_hints` on `describe_index`**, one per tokenizer present: whether case counts, whether
  a word finds its other forms, whether an unaccented word finds an accented one. A field's
  `tokenizer` was a bare name. `validate_query` gives each field it names its `matching` rule.
  `TOKENIZER_RULES` is pinned against the engine's tokenizer list.
- **A field is described by what a query can do with it.** `describe_index` drops `indexed`,
  `stored`, `fast` and `index_record_option` — `stored: false` read as "hits do not carry this
  field" when every hit does — and adds `returned`, false for a ghost alone. `searchable` and
  `sortable`, already there, are the answers the instructions now name. `GET /_config` keeps the
  declarations.
- **A reader's contract for descriptions** in the session instructions and the orchestrator skill:
  which rows hold a field, its values as written, recipes to copy, and where a text is searched but
  returned elsewhere; values taken from a description or a hit, never from the question. The
  index-describe skill writes to the same contract.
- **How to learn a field's values**, a syntax rule: `limit 5` with the field in `fields`, a prefix
  in the right case, `metrics` for a number's span — and an empty result on a `string` field read
  as a value written differently before it is read as absent data.

Left as their own items: retrying a value that finds nothing in its other spellings
([A9](#a9--a-string-value-that-finds-nothing-is-retried-in-its-other-spellings)), a field's top values
([A10](#a10--the-values-a-field-holds-counted-over-the-matches)), a list flag
([A11](../ROADMAP.md#a11--a-field-declared-a-list)), and a whole-value tokenizer that ignores case
([U3](#u3--raw_fold-a-whole-value-matched-in-any-case)).

### A9 — A string value that finds nothing is retried in its other spellings

✅ **Done** 2026-11-09, in 0.3.10, as guidance rather than an engine change. Filed first as the node
looking up a missed term's other spellings in the term dictionary and naming the one that exists;
settled instead on the agent doing what that would have told it, in one request:

- **The case a description shows comes first.** Enriched descriptions give a field's values as
  stored (`ODLUKA, ZAKON, UREDBA`, `Vlada Republike Hrvatske`), so a value is written in the case
  its examples use before anything is retried.
- **One retry, every spelling in one set.** A value taken from the question that finds nothing is
  retried once as an `IN` set — as given, lowercase, first letter capitalised, each word
  capitalised, uppercase: `authors: IN ["austen, jane" "Austen, jane" "Austen, Jane" "AUSTEN,
  JANE"]`. On the 19.7M-row book index that finds the 24 books `"austen, jane"` alone missed, in
  one call; the `OR` of the same clauses does too.
- **`list` in a description** is read as several values per row: any one matching makes a hit,
  and hits carry an array.

In the syntax rule on learning a field's values, the session instructions and the orchestrator
skill; the index-describe skill writes values exactly as stored, a small closed set whole, and
`list` on every multi-valued field. The `IN` operator's examples show a quoted value. The engine
probe is not built: with descriptions written from the data and the retry costing one request,
naming the one spelling that exists would answer a question the agent no longer has to ask. What
the node does instead is cheaper: a search that matches nothing reads the schema, counts each
plain value or `IN` set on a whole-value field (`string`, or `text` under `raw`) alone, at most
three, and every one that matches nothing on its own is named in `_warning`, a value with its retry
written out — `authors: IN ["austen, jane" "Austen, jane" "Austen, Jane" "AUSTEN, JANE"]` — and
a set, or a value with no letters, with where the values are written; in place of the general
advice; `search_across_indexes` does the same per index. Checking the standard examples against the live index the same day found `sort seq asc`,
the descriptions' recipe for reading a record in order, searched as three ORed words; the spaced
order is now a sort.

### A10 — The values a field holds, counted over the matches

✅ **Done** 2026-11-30, in 0.3.11. Deferred 2026-11-09 on the ground that enriched
descriptions list a field's common values; picked up for 0.3.11 because navigating a code index
kept asking what a description cannot carry — counts over a query's matches, such as which
directories mention a name, or which helper most callers use — and answered it with one `limit 0`
search per candidate.

- **The surface:** `"metrics": {"values": [fields], "top": N}`, or `values(field)` and `top N`
  inline; `metrics.values.FIELD = {"counts": [{"value", "count"}], "other": N}`, most frequent
  first, ties in the value's order. `top` defaults to 10, at most 1000; `top` alone stays query
  text. HTTP, MCP `search_index`, the SDK, `cameodb search --values --top`.
- **What counts:** string and boolean fields, text under `raw` or `raw_fold` (how a ghost is
  declared, so a `dirname` ghost counts by directory), and numeric and date fields with a fast
  column. A text field that splits words, `id`, and the rest are refused by the declared schema
  before any shard runs (`UncountableField`), and again by the shard.
- **How:** the same walk as min and max, in the same collector. A fast column is counted by value
  or term ordinal per matching document; with no column, the matches are a bitmap and each term's
  postings are intersected with it after the walk, so a string field needs no column — declaring
  one makes counts over few matches cheaper. A document counts once per distinct value.
- **Bounded per segment:** a segment keeps its `SOURCE_VALUES` (1,000) most frequent values,
  selected on ordinals or numbers before any becomes a string, the rest summed into `other`; the
  postings walk keeps them in a heap and checks the search deadline every 4,096 terms, since it
  runs after the walk the query's own deadline checks. Measured on 2 million documents with a
  distinct value each, release build: a fast column 6.6 s before the bound, 90 ms after; postings
  1.4 s, 170 ms; 20 values, 6 ms; 2,000 matches, 6 ms from a column and 170 ms from postings.
- **Merging:** each shard sends at most `SOURCE_VALUES` (1,000) values; the node sums them, and a
  broadcast asks every node for the same, sums the rendered answers and cuts to the caller's `top`
  once, so a cluster's counts are exact while each node holds at most 1,000 distinct values among
  its matches. A source that held more marks the field `"exact": false`. A peer on an older build
  reads every request without `values` as before; one with `values` it refuses.

## C. Phase 14 — Security Hardening — delivered items

The introduction to this group and its open items are in [ROADMAP.md](../ROADMAP.md), under [C. Phase 14 — Security Hardening](../ROADMAP.md#c-phase-14--security-hardening--partial).

### C3 — Fail closed on unauthenticated `internal`

✅ **Done** 2026-09-02, ahead of the public 0.3.3 — and **not** as this item specified, for two
reasons that only became visible once it was built that way.

The item asked for `enabled = false` on `internal` to become a `Fail`, with
`allow_unauthenticated = true` as an escape hatch in `[security]`. Both halves were wrong:

- **A `Fail` breaks an in-place upgrade.** A config with `profile = "internal"`, an off-box bind
  and no `[security]` section was valid in 0.3.2 and would refuse to boot on 0.3.3. Not a parse
  error either — `serde(default)` handles a missing field, so the config loads cleanly and *then*
  the node declines to start. A patch release must not stop a working deployment over a value
  nobody wrote. `crates/server/cameodb.toml` is exactly that config, and it is what the DEB and
  RPM install.
- **The escape hatch says nothing new.** `[node] profile` is already the operator's explicit
  declaration of reach, and it cannot be inferred for a non-loopback bind — a node with neither
  refuses to start rather than guess. So `internal` was already stated deliberately, and a second
  setting re-affirming it is one more thing to get wrong and one more value whose absence can
  stop a boot.

**So the tool fails and the node warns**, which is what the item's own second sentence actually
asked for — "have `check-config` exit non-zero on that warning specifically". `Posture` records
`unauthenticated_off_box` as a fact rather than leaving it to be read out of a message, and
`cameodb check-config` exits 1 on it; `--allow-unauthenticated` accepts it and exits 0. The
acceptance lives on the *invocation*, where the operator is, and not in a file that a node has to
boot from. Whether a node may run and whether a config is fit to deploy are different questions,
and only the second one is a deploy step's business.

The bind still decides, not the label: `internal` over loopback has overstated its reach rather
than exposed anything, and neither warns nor fails.

Verified: the three shipped configs fail the plain check with the exposure named and pass with the
flag, reporting the same three accepted warnings the 0.3.0–0.3.2 records describe; and a node
started on the config that fails the check serves requests, so nothing that ran on 0.3.2 stops
running.

**Corrected 2026-09-03, from a real upgrade.** That last sentence was verified by starting the
binary by hand, which is not how the packages start it. The unit installed by the DEB and the
RPM gates `ExecStart` on `ExecStartPre=cameodb check-config` — added in Phase 15 (see the auth
record below), when every check failure was also a refusal to boot — so on an existing
`internal` node the pre-flight exited 1 and systemd never reached `ExecStart`. The split this
item is built on was undone by a file it never touched: the tool failed *and* the node stopped.
The unit now passes `--allow-unauthenticated` on that line, and `scripts/validate/posture.sh`
runs the unit's own `ExecStartPre` flags against the config the packages install, because
neither file was wrong when read alone.

### C4 — The admin API reachable off-box unauthenticated

✅ **Done** 2026-09-02, and **half of its premise was wrong**. C3's gate closes the
unauthenticated case, as the item expected. The other half — "an operator can enable auth and
still leave the admin API exposed to every key rather than to an admin one" — does not happen:
`authz.rs` (116–123) requires `Capability::NodeAdmin` on every `/_admin/*` route, so a `reader`
or `writer` key is refused there regardless of what else it can do.

What was actually wrong was the *message*. With authentication on but no key holding
`node-admin`, the rule reported `/_admin/*` as "reachable off-box and unauthenticated" — which
described the opposite configuration. Those endpoints are then reachable by *nobody*, which is
safe and still worth a line, because an operator who mounted keys expecting to use the admin API
has to be told which capability is missing. The rule now separates three cases: gated on a
`node-admin` key (pass), gated on a capability no key holds (warn, naming it), and genuinely
ungated (warn, naming memory purge, forced commit and writer eviction — reachable only because
C3's hatch accepted it).

Pinned by `an_admin_api_with_no_admin_key_is_closed_rather_than_open`, which asserts the word
"unauthenticated" does **not** appear for an authenticated node.

### C5 — A decompression cap on the streaming ingest path

✅ **Done 2026-09-20** (finding H3), by
[M2](#m2--cap-decompressed-bytes-on-the-streaming-ingest-path). The cap the finding asked for
is there. What the finding assumed — and what the router's own comments asserted — was that
`DecompressionLayer` inflated request bodies. It decompresses *responses*, so the threat was
unreachable and two neighbouring bugs were not. M2 has the account.

### C7 — A `500` printed the node's internal error text

✅ **Done** 2026-09-01, found reviewing the `from_route` classification. `AppError::into_response`
masks a server error's message to `"Internal server error"` — and then returned the unmasked text
in `details` in the same body, so the mask withheld nothing. A `5xx` now answers with the mask
alone and the text goes to the `error!` log, which is where an operator reads it and a caller does
not. A client error still carries its real message in `details`: that one is the caller's to act
on, and six tests read it.

### C6 — Redact the cluster PSK in `Debug`

✅ **Done 2026-09-07**, in `924f35d` — and carried as 📋 until **2026-09-19**, when
[M7](#m7--redact-the-cluster-psk-in-debug) went to do it and found it already done. The original
finding (H4): `ClusterConfig` derived `Debug` while holding `psk: Option<String>`, so any future
`debug!("{:?}", config)` would have leaked the key.

What is actually there now is more than the entry asked for. `ClusterConfig` has a hand-written
`Debug` that prints `<redacted>` in place of the key; `psk` is `#[serde(default,
skip_serializing)]`, so no config dump can carry it, which is why `overrides.rs` needs a
`NEVER_SERIALIZED_SETTINGS` list for it; `ClusterPsk` — the resolved 32 bytes — has its own
redacting `Debug` that prints a non-reversible fingerprint, and a `Drop` that scrubs the bytes
with `write_volatile`; the swarm logs that fingerprint rather than the key; and `load_psk`'s
refusal reports only the *length* of a malformed value, deliberately, because an error message
is the one place a bad secret would otherwise reach a log.

The stale marker is the lesson, not the code: this sat ✅-in-fact and 📋-on-paper for twelve
days, which is the same bookkeeping failure [L20](#l20--the-retrospective-and-the-sequence-into-the-next-cycle)
corrected seven dates for.

### C8 — REST has no rate limit, and anonymous MCP callers share one bucket

✅ **Done 2026-09-20 by [M3](#m3--meter-the-write-surface-and-give-anonymous-callers-their-own-bucket)**,
in two halves a year and a release apart. [L10](#l10--the-low-findings-in-one-place) metered the
two HTTP search handlers; M3 metered the five write routes and gave an unidentified caller a
bucket of its own. Both recommendations in the original finding were taken rather than the
deployment-docs alternative it offered.

The finding as filed (0.3.3 stability audit, finding 09): the token-bucket limiter was wired into
exactly one place — `tool_limiter.check(...)` in `mcp/governance.rs` (23) — so the REST read and
write API was governed only by `max_concurrent_requests` and body size, which bound instantaneous
concurrency and place no ceiling on sustained request rate from one caller. Separately, within MCP
every unidentified caller shared a single bucket (`ratelimit.rs` 141, 182): one anonymous client
could spend that budget and deny it to the rest, with no per-address dimension to fall back on.

## E. Phase 16 — Boot & OOM Recovery at Scale — delivered items

The introduction to this group and its open items are in [ROADMAP.md](../ROADMAP.md), under [E. Phase 16 — Boot & OOM Recovery at Scale](../ROADMAP.md#e-phase-16--boot--oom-recovery-at-scale--partial).

### E4 — Two compatibility paths with no end-to-end test

✅ **Done 2026-11-09**, as step 3 of the [0.3.10 order of work](../ROADMAP.md#the-order-of-the-remaining-work).
Both from Stage 7, and both unbuildable in-repo at the time:

- **An index built by an older build, opened by this one.** The compatibility path was real and
  exercised in the decoder unit tests, but `create_schema_from_definition` no longer declared
  `_seq`, so there was no way to *create* a legacy-shaped index to open. Verifying it needed a
  checked-in fixture index or a build-flag seam.
- **A legacy WAL tail replaying end to end**, for the same reason. `decode_wal_entry` was unit
  tested against both formats, and the replay body above it is format-agnostic by construction.

**What landed.** Fixtures, not a seam: a shard written by the release build itself is the only
evidence of what that build wrote. `crates/storage/tests/fixtures/compat/` holds two, each
written by its release commit in a worktree, with the generator kept beside it:

- **`v0.3.0`** (`3a952ae`) — the legacy shapes: `_seq` declared in the index, whole-`WalOp` JSON
  WAL entries, no checkpoint payload. 0.3.0 was released 2026-08-10 and the shapes were retired
  on 2026-08-19, so a deployment of 0.3.0 can hold them.
- **`v0.3.9`** (`3e36143`) — the shapes 0.3.x ends on, which 0.4.0 has to keep opening: id-only
  WAL entries, the checkpoint in the commit payload, a ghost field.

Each is left the way a killed process leaves it: committed documents with one deleted, then a
tail durable in redb that Tantivy never got — two documents added, one replaced, one deleted —
and `process::exit`, keeping the writer's lock files and a half-written segment.
`tests/compat_fixture_test.rs` opens a copy of each as a node starts a shard (`recover_indices`,
then the commit phase 1 makes) and checks that the tail replayed: every live document stored and
searchable, the deletes gone, the replaced title the only one left, each field type answering, min
and max over the fast columns, the ghost field on 0.3.9, and a write after the open surviving a
second open. Both pass on this build. The fixtures' README says how to add one for a release; a
fixture is never rewritten to make a test pass.

The scope was widened from the two legacy paths to "0.3.x data opens" when 0.4.0 took the
storage changes of [V. Cluster HA](../ROADMAP.md#v-cluster-ha--replication-the-two-node-mirror-and-elasticity--partial):
the 0.3.9 fixture is what lets 0.4.0 prove it still opens what 0.3.x wrote.

### E5 — A cap on open index writers

✅ **Done 2026-09-20** by [M1](#m1--bound-resident-memory-against-index-count), which caps
the *index* rather than the writer this entry names — see **M0-a** for why one of ten maps was
the wrong unit. The original finding (07, 0.3.3 stability audit): `writers` is a `DashMap` that grows with the
number of distinct indexes written to (`storage/src/lib.rs` 3410), and every entry is a live
Tantivy `IndexWriter` holding its own indexing arena — `indexer_memory_budget`, default 64 MiB
(1432), scaled up further by the optimal-budget calculation. Nothing evicts by count or by total
budget; the only eviction is the admin endpoint. Resident memory is therefore proportional to how
many index *names* a workload touches, not to how much data it holds — and since writes create
indexes implicitly, that count is caller-controlled, so a tenant-per-index or date-partitioned
pattern reaches an uncomfortable footprint quickly. Bound the set: an LRU or total-budget cap that
commits and drops the coldest writer when a new one would exceed it — the same drop-and-rebuild an
eviction already does.

### E6 — A crash restart repaired every shard's redb file

✅ **Done 2026-10-15.** Found by measuring the field report that opened the
[2026-10-15 reconciliation](../ROADMAP.md#reconciliation-2026-10-15). redb marks its file while it is open and
clears the mark on a clean close; found still marked, it loads the allocator state the last
commit recorded, or — when that commit recorded none — repairs the file: verifies the primary
root's checksums, then walks every reachable page to rebuild the allocator, up to three passes in
all. No commit here recorded one, so every shard of a node killed rather than stopped was repaired
inside `HybridStore::new`, before the shard could open and before HTTP bound, at most
`max(2, cores / 4)` shards at a time. The cost grew with the data the shard held — the opposite of
what Phase 16 was built to guarantee — and nothing logged it.

**What landed.** `[storage] quick_repair`, default `true` (`--storage-quick-repair`,
`CAMEODB_STORAGE_QUICK_REPAIR`). Every write transaction in the store is begun through
`HybridStore::begin_write`, which sets redb's quick-repair, so each commit is two-phase and records
the allocator state; one commit begun elsewhere would leave the next crash paying for a full
repair, which is why there is one entry point. `HybridStore::new` registers a repair callback that
logs the repair as it starts, its progress, and its duration. `crash_repair_test.rs` copies a
store's file while the store holds it open — the state a killed process leaves — and asserts the
reopen repairs nothing with the setting and repairs without it, the second case proving the copy
reproduces a crash. redb 4.4.0 was taken in the same change.

**Measured**, release build, 4 shards of ~1 GB, `SIGKILL` mid-ingest, files in the page cache:

| | each shard opens in | all shards hydrated |
|---|---|---|
| `quick_repair = true` | 12–18 ms | 26 ms |
| `quick_repair = false` | 2.1–2.5 s | 4.4 s |
| clean stop, either setting | 5–8 ms | 13 ms |

**The cost.** A second flush per durable commit. On redb alone, on this machine, single-record
durable commits fell from ~250/s to ~140/s — `F_FULLFSYNC` makes each flush expensive — and
bulk-sized commits by about 5%. Concurrent single writes share commits, so the node's ceiling falls
by less; the number that decides whether the default stays `true` is [E3](../ROADMAP.md#e3--measure-recovery-on-the-reporting-node)'s,
on the reporting node's hardware.

## F. Engine and performance, not filed under a phase — delivered items

The introduction to this group and its open items are in [ROADMAP.md](../ROADMAP.md), under [F. Engine and performance, not filed under a phase](../ROADMAP.md#f-engine-and-performance-not-filed-under-a-phase).

### F2 — An open-loop load generator

✅ **Done** 2026-09-15. `cameodb-bench --rate` offers requests on a schedule that does not
wait for answers. The closed-loop path is untouched and still the default, because every figure
in this section was taken with it and they stay comparable only if a bare invocation keeps
meaning what it meant.

**What it produces that the closed-loop mode could not.**

- **An arrival process.** Exponential inter-arrival gaps (`--arrival poisson`, the default) or
  exact spacing (`uniform`), seeded so two runs offer the same load. A saturated node now shows
  as a growing queue rather than as a shrinking offered rate — closed-loop, a node that slows
  down simply receives less work, which is why the overload never appeared.
- **Latency from the intended send time.** Reported as `total`, beside `service` (sent →
  answered) and the `harness lag` between them. Where they diverge the difference is queueing,
  and reporting only the first is the coordinated omission the mode exists to remove.
- **Outcomes told apart.** `503` (the concurrency guard refusing admission), `408` (the request
  timeout abandoning a client), `429`, any other status, and transport failures are counted
  separately. They were one `errors` number, which is exactly the number an overload run needs
  broken down. The status comes from `client::HttpFailure` rather than from parsing the message.
- **A verdict per step**, which refuses to present a number as an SLA point when it is not one.
  The harness is judged first and hardest: any arrival dropped at the `--max-in-flight` ceiling,
  or a p99 lag over 5ms, reports `INVALID as a statement about the node`. A generator that
  cannot keep its own schedule is measuring itself, and it shares a machine with the node.
- **A per-second series**, so a rate that holds and a rate that decays through the run are
  distinguishable. They have the same average.
- **Ramps.** `--rate-steps 1000,2000,4000` finds the knee in one pass.

**How it hits sub-millisecond arrival times.** Tokio's timer ticks at about a millisecond and
gaps at interesting rates are tens of microseconds, so the loop sleeps only while the next
arrival is far off and spins the last 1.5ms. That reserves a core, which is why harness lag is
reported beside every latency and why the tool says so when the node is on the same machine.

**The arrival schedulers get their own threads, and that was a finding rather than a detail.**
Sharing a runtime with the response handlers means the busier the node's answers make this
process, the later the generator dispatches — so the offered rate quietly falls exactly when the
node is under most load. That is the closed-loop coupling this mode exists to remove,
reintroduced through the scheduler. Measured, on a loopback node at 3,000/s: p99 lag **49.45ms**
sharing the runtime against **2.33ms** with one thread per active scheduler and requests
dispatched onto the main runtime through its handle. The first run was reported `INVALID`; the
second produced a capacity answer. The guard caught its own harness, which is the argument for
having it.

**Smoke-checked** on loopback, release harness against a debug node (so the node's absolute
numbers mean nothing — the harness behaviour is the point):

| offered | arrivals | ok/s | shed (503) | in flight peak | lag p50 / p99 | verdict |
|---|---|---|---|---|---|---|
| 500/s | 3,058 | 510 | 0 | 18 | 30µs / 1.70ms | sustained |
| 3,000/s | 17,968 | 1,881 | 6,681 | 241 | 77µs / 2.33ms | node declined 37.2% |

Both runs offered exactly what the rate asked for and the 3,000/s run reproduced its arrival
count across rebuilds, which is what the seed is for. The in-flight peak of 241 against the
node's admission limit of 128 is the shape an open-loop run is supposed to show: requests
outstanding at the client while the node refuses them, which no closed-loop configuration can
produce.

**What it unblocks, none of it measured yet:**

- [F1](../ROADMAP.md#f1--the-cost-of-a-durable-commit-under-read-load), and the bounded linger, which was
  rejected on arithmetic computed from a closed-loop rate — 0.046 writes arriving at a shard per
  200µs window at c16. Poisson arrivals are the condition it needed and never had.
- ✅ [F7](../ROADMAP.md#f7--the-request-timeout-sheds-the-client-not-the-work), **done the same day**. The
  `408` count broken out from the other outcomes, the per-second series and the co-located-harness
  verdict were between them exactly the instrument it needed: the failure is confirmed, it is
  larger than the audit described, and it surfaced [OB13](#ob13--the-health-endpoint-fails-under-overload-but-not-for-the-reason-it-looked-like)
  alongside. This is the item that paid for F2.
- The audit trail's **read path**, and the trail **under a queue-overrunning workload**, which
  is the case the `gap` record exists for.
- [A3](../ROADMAP.md#a3--protocol-compliance-tests-and-agent-query-benchmarks)'s agent-query latency figures.

**Every number elsewhere in this document is still closed-loop** and is labelled so where it is
tabulated. Nothing here re-measures them.

### F4 — The bulk paths asked the coordinator before they knew they needed to

✅ **Done** 2026-09-02, found auditing the single-node path after the cluster work.

`orch_bulk_write` fetched `GetShardAssignments` **and** `GetKnownPeers` at the top of every bulk
write, and `orch_bulk_delete` fetched `GetShardAssignments` at the top of every bulk delete. All
three maps are read only in the branch that forwards to a peer: the local/remote split uses
`self.shards`, which the node already holds. So a single-node deployment paid two coordinator
mailbox round trips per bulk write and one per bulk delete for maps whose only possible use was
to discover that everything was local — and a clustered node paid them on every batch that
happened to land locally, which a routing hint makes common.

They are fetched lazily now, once, only if some document actually routed off this node. The
delete path already asked for its *peers* lazily (`if !remote_by_node.is_empty()`), which is what
made the pattern obvious: the same function was doing it right for one map and wrong for the
other.

**Not a measurable win, and worth saying so.** A bulk write is commit-bound at ~80 ops/s on this
hardware whatever the concurrency, so two mailbox hops vanish into the fsync: p50 8.03ms before
and 8.02ms after, p99 within run-to-run spread. The reason to do it anyway is that the work was
unconditional and unnecessary, and the `ClusterCoordinator` is one actor that also serves gossip,
shard registration and snapshot persistence — nothing that does not need it should be queuing
behind it, whatever this hardware happens to show.

### F8 — The overload gates do not cover the bulk write path

✅ **Done — all three items closed, item 3 on 2026-09-17.** Measured before it was
planned, 2026-09-16, on the M5 Pro against `525740c` —
the binary that closed [F7](../ROADMAP.md#f7--the-request-timeout-sheds-the-client-not-the-work), with all
three of its fixes in.

⚠️ **Every table below predates the fix for item 3 and describes a design that no longer
exists.** `490608b` (2026-09-17) moved `BulkWrite` and `BulkDelete` off the actor mailbox and
onto the worker pool. The diagnosis below — a lane the gates could not see — is what motivated
that move and is kept for it, but the numbers record the node as it was on 2026-09-16 and are
not a description of `main`. Re-measuring is [M6](#m6--close-and-re-measure-the-bulk-lane).

Every F7 arm was a search. Its own closing note said the write path was not covered and has its
own queue. Measured now, the answer is worse than "not covered": **F7's mechanism is absent on
the bulk lane, and F7's original failure is intact there** — goodput does not degrade under bulk
overload, it goes to zero, and no gate refuses anything.

Same node and configuration as the M5 F7 run: 4 shards, `search_threads = 2`,
`max_concurrent_requests = 3000`, `request_timeout_secs = 1`, `--mode bulk --batch-size 500`,
20s arms. Capacity probed first rather than assumed — 56 requests/s closed-loop at concurrency 4
(28,000 docs/s, p50 54ms) — so the offered rates are multiples of a measured number.

| offered | ok/s | 408 | 503 | documents written |
|---|---|---|---|---|
| 30/s (under capacity) | 29 ok/s, `sustained` | 0 | 0 | 292,000 |
| 120/s (≥2×) | **0** | 2,370 (100%) | **0** | **0** |
| 300/s (≥5×) | **0** | 6,035 (100%) | **0** | **0** |

Zero for the whole 20s of both overload arms, at a steady `408 timeout/s` matching the offered
rate — F7's signature exactly. For contrast, on the same node and in the same session a *search*
at 2× overload served 923 ok/s with no 408 at all.

**No gate refused anything, and the counters are unambiguous.** Across both overload arms —
8,405 requests, every one abandoned at its deadline:

```
refused_at_admission 0    abandoned 0    actor_mailbox_fallbacks 0    round_robin_sends 0
```

`round_robin_sends` at 0 is the tell: no bulk work reached the worker pool at all. Two
independent reasons, both read from the code before the run and confirmed by it (line numbers
read 2026-09-16, and they drift — the shapes are the durable part):

- **The dequeue check never runs.** `handle_client_op`'s `is_worker_eligible`
  (`node_orchestrator.rs` ~6241) lists `Write`, `Delete`, `Search`, `Stream`. `BulkWrite` is
  not among them, so it goes to the orchestrator actor mailbox and never meets fix 1's check at
  `rx.recv()`. Fix 2 closed the *overflow* route into that mailbox from a full worker queue; the
  bulk path's *primary* route into it was never gated.
- **The door sees an idle node.** `QueueLoad::would_refuse` returns `None` early at
  `depth < self.width` (~3262), and `depth()` reads the pool-wide `outstanding` counter, which is
  incremented only where a job is sent to a worker. A bulk write never increments it, so however
  deep the mailbox gets, the door reads a depth of 0 and admits.

A third detail compounds it rather than causing it: `OpClass::of` maps anything outside
search/single-write to `Any` (~176), and `record_service` ignores `Any` (~3108) — so bulk service
time never enters any EWMA, and the blended estimate the door judges on is built from searches
and single writes only. *Not* a zero-reserve bug: `service_estimate_for` falls back to the blend
when a class has no samples, which is deliberate and documented at the function.

**[OB13](#ob13--the-health-endpoint-fails-under-overload-but-not-for-the-reason-it-looked-like)
reopens here, on a different mechanism.** Under bulk overload `/_cluster/health` returned **408 at
1,001ms on twelve of twelve probes**, and five of five on a repeat — the same signature the
pre-fix node produced under search overload. `/_admin/workers` was unaffected throughout,
answering **200 in 0.7ms**, and health returns to 0.7ms the moment load stops.

That split is the diagnosis. `/_admin/workers` reads dispatch atomics directly; health is
actor-served and queues behind the bulk write holding the mailbox — which is
[CH12](#ch12--write-path-serialization-and-round-trip-waste)'s third bullet ("a large `BulkWrite`
serializes on the orchestrator actor mailbox for its full duration, blocking other actor-served
operations"), demonstrated rather than reasoned about. F7 exempted health from the *semaphore and
the backlog gate*, which is why the search fix held; nothing exempts it from waiting on an actor.

So a node under bulk-ingest overload writes nothing, makes every client wait a full second to be
told 408, and fails the probe a load balancer evicts on — while `/_admin/workers` reports a node
in perfect health.

***The endpoint's own guards could not fire, and that is the part worth keeping.*** "Actor-served"
is true but too kind: the expanded body already wrapped its actor calls in
`HEALTH_ACTOR_TIMEOUT` precisely so "a slow node [does not] fail its own health probe". Three
things stopped that working, and each alone was enough:

- **The wait was per call, and the calls are sequential.** Four of them — `GetStatus`,
  `shard_count`, `GetIdentity`, `ListIndexes` — at a fixed 5s each is a 20s worst case for a body
  that is supposed to be the fast answer.
- **The guard was longer than the budget it guarded.** 5s against a node running
  `request_timeout_secs = 1`: `TimeoutLayer` abandons the request as a 408 a full second before
  any fallback can run. A guard above the request timeout is not a guard, and nothing related the
  two numbers.
- **`GetStatus` had no guard at all.**

And the fast path that exists for exactly this — the anonymous branch, whose comment says "a
health flood must not become mailbox pressure" — is **unreachable on an unauthenticated node**:
`is_identified()` is `!matches!(self, Authz::Anonymous)`, and `[security] enabled = false` yields
`Authz::Disabled`, which counts as identified. Every probe on a local or dev node takes the
actor path.

✅ **Fixed 2026-09-16**, and measured on the arm that found it. The four actor calls now share one
deadline rather than one each, so the total is bounded; the deadline is derived from the node's
own resolved request timeout (half of it, clamped to 50ms–5s) so it always fires before
`TimeoutLayer` does; `GetStatus` is inside it; and a `degraded` field names whichever lookups did
not answer, because `active_shards: 0` from a busy node is otherwise indistinguishable from a node
that has no shards. Under the same 120/s bulk arm: **200 on twelve of twelve probes at ~505ms**,
against 408 at 1,001ms before, carrying `degraded: ["active_shards", "node_id", "total_indexes"]`
— and *not* `cluster_status`, which localises the blocking actor to the orchestrator rather than
the coordinator. An idle node's body is byte-for-byte what it was.

`Authz::Disabled` was deliberately **not** rerouted to the anonymous fast path. It would have
removed the timeout by removing the body — that path returns `status` alone, dropping
`queue_depth`, `predicted_wait_ms` and `read_pool_abandoned` from precisely the unauthenticated
nodes F7 added them to. Bounding the waits keeps the full body and degrades it honestly instead.

**The instrument is restored, but it still cannot see this lane.** Health now answers under bulk
overload — reporting `green` with `queue_depth: 0`, because bulk work never enters the counter
`queue_depth` reads. That is the same root cause as the gap above, and it is fixed by item 1, not
by anything further here.

**What the fix has to do**, in the order the evidence supports:

1. ◐ **Make the bulk lane visible to the gates.** Partly done 2026-09-16. The mailbox lane got
   its own `QueueLoad` — width 1, because the actor serialises what it takes, and its own
   counters, because a bulk write's service time is three orders of magnitude above a point
   search's and one counter would mis-predict both. `ask_orchestrator` refuses against it before
   queueing. Routing `BulkWrite` through the worker pool was the alternative and was not taken:
   [OB12](../ROADMAP.md#ob12--the-schema-gate-deadlocked-a-fan-out-against-itself)'s invariants are written in
   terms of what holds that mailbox, and this lane can be gated without disturbing them.

   | offered | before | after |
   |---|---|---|
   | 30/s (under capacity) | 29 ok/s, sustained | 29 ok/s, sustained — untouched |
   | 120/s | **0 ok/s**, 0 documents, 100% × 408 | **6 ok/s**, 55,500 documents, 1,333 × 503, 926 × 408 |
   | 300/s | **0 ok/s**, 0 documents, 100% × 408 | 0 ok/s, 3,000 documents, 4,848 × 503, 1,181 × 408 |

   *Those two rows were taken on an index that had grown to 815 MB across the session's arms, so
   they are the right shape on the wrong baseline — the gate's own before-and-after below is
   re-measured from a wiped volume.*

   *Better, and not yet the flat goodput the search lane got.* At 120/s it opens at 77 ok/s and
   falls to zero within three seconds. Measured mid-arm: `mailbox_depth` 51 against
   `mailbox_predicted_wait_ms` 684 — the gate admits a queue that consumes ~70% of the budget,
   and this lane's service distribution has a p90 around **5×** its p50 (32ms against 152ms at
   30/s). Twice the mean does not reserve against that spread, so the back of an admitted queue
   times out. The worker pool never had this problem because its service time is milliseconds
   against a one-second budget.

   ✅ **Closed by predicting against a measured spread**, 2026-09-16 — which is F7's own open
   question (*a percentile of the service distribution rather than twice its mean*) answered
   with a run. A decaying log-bucketed histogram now sits beside the EWMAs: recording is one
   `fetch_add` against the EWMA's `fetch_update` CAS loop, two generations rotate every 2s so it
   tracks a node whose load changed, and the figures are computed once per rotation and cached
   in atomics — so the admission check stays the single load F7 built it to cost. The first cut
   multiplied out the p90 and the final form does not; see the sweep below.

   **Measured same-session, each arm from a wiped volume re-seeded to 200,000 documents, so both
   columns start from an identical index:**

   | offered | before | after |
   |---|---|---|
   | 30/s (under capacity) | 29 ok/s, 292,000 docs, 0 shed, green | 29 ok/s, 292,000 docs, 0 shed, green |
   | 120/s | **6 ok/s**, 58,000 docs, 1,170 × 503, **1,084 × 408** | **57 ok/s**, 573,000 docs, 1,224 × 503, **0 × 408** |
   | 300/s | **1 ok/s**, 8,000 docs, 4,527 × 503, **1,492 × 408** | **59 ok/s**, 585,000 docs, 4,827 × 503, 38 × 408 |
   | search, 3,000/s | 916 ok/s | 904 ok/s — inside the noise floor |
   | search, 3,000/s p50 | 893ms | **820ms**, once the lane went tail-aware too |

   Goodput is flat at ~57–59 ok/s from 120/s through 300/s where it used to collapse to zero in
   three seconds, nearly ten times the documents land, and the timeouts are gone: the refusals
   are 503s a client can act on. The under-capacity arm is untouched and still reports green.
   The 1.3% between the search columns is well inside the ~8% spread this document already
   records for back-to-back runs; what it shows is that the extra `fetch_add` per sample costs
   nothing measurable. (The search lane was held back from tail-aware admission at this point,
   and stopped being so later the same day — below.)

   ***A percentile is not automatically the tail, and that is the trap in the idea.*** With 90%
   of samples at 8ms and 10% at 200ms, the p90 sits exactly on the boundary and reports **8ms** —
   the body, not the tail. Which quantile separates them depends on how heavy the tail is, so
   "reserve a percentile" is a choice that has to be made against a measured distribution rather
   than assumed. A test pins it.

   ✅ **Both of those were closed the same day**, and the second one contradicted the reasoning
   that opened it.

   *The reserve is now `d·µ + k·σ√d`.* The wait ahead of an arrival is a **sum** of service
   times, so its mean scales with the depth and its spread only with the root of it — a
   per-request quantile multiplied by depth grows the margin linearly and over-predicts a deep
   queue. The histogram computes mean and standard deviation of the closed generation (in `f64`,
   once per rotation, because a bucket edge squared overflows `u64`), and `k` is a confidence
   level rather than a fudge factor. Swept at 300/s, three repeats' worth of arms from a wiped
   volume each:

   | form | 120/s | 300/s |
   |---|---|---|
   | p90 × depth | 57 ok/s, 573,000 docs, **0 × 408** | 59 ok/s, 585,000 docs, 38 × 408 |
   | `d·µ + 2σ√d` | — | 51 ok/s, 508,000 docs, 85 × 408 |
   | **`d·µ + 3σ√d`** | 56 ok/s, 564,000 docs, **0 × 408** | 57 ok/s, 572,500 docs, **6 × 408** |

   Throughput is flat across all three — every pair is inside the spread this document records
   for back-to-back runs — so the choice is made on the tail, where `k = 3` leaves **6 timeouts
   against 38**. `k = 2` is worse than both on both counts, which is the reading worth keeping:
   the theoretically tidy value is not the measured one, and under saturation service times are
   correlated rather than independent, so the √d model wants a wider `k` than its own statistics
   suggest.

   *The search lane is tail-aware too, and the reason to do it was not the one expected.* It was
   held back because F7's arms were measured against a mean and changing the basis without a run
   would invalidate them. The run says goodput is untouched and **latency is not**: at 3,000/s
   offered, 899 ok/s at p50 893ms / p99 904ms becomes 894 ok/s at p50 **820ms** / p99 **828ms** —
   0.6% on throughput, which is noise, against ~8% on the number an SLA is written against.
   Predicting conservatively holds a shallower queue, and a shallower queue is a faster one at
   the same goodput. The under-capacity arm is unchanged: 299 ok/s, nothing shed, p99 5.71ms.

   It also closed a reporting gap: **the node published no service percentiles at all**, so an
   operator could see how much work was queued but not how long the node's own work was taking,
   and could not tell a node that got slower from one that got busier.

   ***One bug worth keeping, because it was F7's failure rebuilt inside its own fix.*** The first
   cut decremented the lane counter after the `await`. `TimeoutLayer` drops the request future on
   timeout — under overload, most of them — so the increment survived and the decrement never
   ran. Measured: `mailbox_depth` **63 on an idle node**, every subsequent request refused, for
   good. An RAII guard now holds the slot, so a cancelled ask gives it back; a test drops one
   without awaiting anything. The service estimate moved too: sampled at the caller it could only
   be taken from uncontended asks, which are the fastest, and it settled near the idle p50. It is
   measured inside the actor now, where start-to-finish is service with no queue in it.
2. ✅ **Bound what health waits on.** Done 2026-09-16, above. The aim was "take health off the
   actor"; what it needed was for the guards it already had to be capable of firing — one shared
   deadline, sized from the request timeout, and a body that says which fields are fallbacks.
   Worth having done independently of 1: it is the difference between a degraded node and an
   undiagnosable one.
3. ✅ **Feed bulk into the service estimate**, so the blended figure the door uses reflects the
   workload with by far the largest per-request cost. **Done 2026-09-17 by `490608b`** — and by
   the route item 1 had considered and declined, rather than the one this item proposed.
   `BulkWrite` and `BulkDelete` became worker-eligible in `handle_client_op`, so a fan-out is
   served off the pool instead of holding the mailbox for its whole duration. `OpClass::of` maps
   both to `OpClass::Bulk`, and `record_service` folds every sample into the blend
   `service_ewma_us` as well as into the class's own EWMA — so the door's pre-body estimate
   sees bulk cost, which is what this item asked for.

   **Item 1's mailbox gate is still load-bearing, for a smaller lane.** A bulk write that needs
   a schema written hands itself back as `UseActor` and reaches the actor through
   `ask_orchestrator`, which still refuses against the mailbox `QueueLoad` before queueing, and
   that lane folds its own samples at the actor (`mailbox_lane.record_service`). Two lanes, two
   blends, each predicting against what it actually serves — which is what item 1 built the
   second set of counters for.

   **The fix is in and its effect is unmeasured.** That is
   [M6](#m6--close-and-re-measure-the-bulk-lane), and the caveat at the head of this entry.

**Caveats, so these are not over-read.** Single 20s runs, harness co-located. The 30/s arm wrote
292,000 documents, so capacity during the later arms was below the probed 56/s — "≥2×" is a
floor and the true multiple is higher. Neither affects the finding, which is qualitative: zero
goodput and zero refusals. Not measured: the single-write path (`Write` *is* worker-eligible, so it
should be covered, and that is an assumption until an arm says so), and whether a retrying client
deepens any of this.

### F11 — The disk a delete frees was never returned

✅ **Done 2026-11-09.** Raised from the field on 2026-10-16: a node of about 500M records had a large share
deleted to free disk, and the files kept their size.

**What was measured** (4 shards, 2.2M documents of about 800 B, 75% deleted):

| | After load | After the delete | Reclaimed |
|---|---|---|---|
| redb `store.redb`, per shard | 1,028 MB, holding 435 MB | 1,028 MB, unchanged | 310 MB with `compact`, 1.5 s |
| Tantivy index, per shard | 160 MB | 176 MB, 62% of it deleted | 65 MB with a merge, 1.3 s |

- **redb never returns space while it runs.** A delete frees pages inside the file and later writes
  reuse them, but only `Database::compact` truncates, and it needs the database to itself. A
  running node shares every shard's store, so this is offline.
- **The redb file was 2.3× its data before any delete.** The WAL tables live in the same file and
  are written and trimmed at every checkpoint, which is the likely cause. Not proven, and worth its
  own look: it means a node that never deletes still carries that much free space.
- **Tantivy keeps a deleted document until its segment is merged.** The default `LogMergePolicy`
  merges similar-sized segments once there are eight, never because of deletes alone
  (`del_docs_ratio_before_merge` is 1.0), and never a segment above ten million live documents.
  On a large node, the deleted documents in its biggest segments may never go.
- **Write speed after the delete was unchanged at this scale,** about 43k docs/s before, after and
  after reclaiming. The site's slowdown was not reproduced; its data is hundreds of times larger.

**✅ Done:**
- `cameodb compact [-c <PATH>] [--dry-run]` (`a648898`), with the node stopped: compacts every
  shard's `store.redb` and `metadata.redb`. `--dry-run` reports what each file would give back.
- `POST /_admin/index/{index}/merge` (`8647baf`), with the node running: commits, then merges each
  shard's segments into one on Tantivy's merge threads. It returns at once, and each shard logs
  `Merge complete`. Writes carried on at full rate during a merge of 850k deleted documents.
- `cameodb compact --rewrite [--keep]` (`9741dc5`): copies each file into a new one and renames it
  over the original, after checking the filesystem has room for the copy. Added after a
  production node of 17 shards of 1.5–1.8 TB, a few percent of its documents deleted, came out
  of 5–8 h of in-place compaction 0–6% smaller per file. The suspicion was in-place
  compaction stopping at a large page with no free run below it. Not reproduced: a dense file
  of mixed 2–72 KB documents with every 20th deleted compacted in place to its allocated size,
  and a rewrite ends there too, never smaller. The deciding number is that node's `--dry-run`
  size against its file size, not yet taken.

**✅ Done 2026-11-09: reclaim deleted documents automatically, behind a setting.** Postponed on
2026-10-16 in favour of the two manual tools above, and built for 0.3.10. Off by default, so a
node that does not set it merges exactly as it does today. The plan as filed:

- **The shape:** a merge policy wrapping `LogMergePolicy`. It keeps every candidate the default
  proposes and adds a single-segment merge for any segment whose deleted share is above a
  threshold, of any size. Rewriting one segment costs in proportion to that segment, which keeps a
  delete from pulling a whole level into one merge.
- **Not the built-in knob:** `set_del_docs_ratio_before_merge` alone would merge the whole level
  around such a segment, and still skips segments above ten million live documents, which are the
  ones that matter at the site's scale.
- **Where it plugs in:** the writer is built in `HybridStore::get_or_create_index_locked`
  (`store.rs`), beside `merge_num_threads`. The setting would follow the same path as
  `merge_num_threads` and `quick_repair`: `[search]` in the config, the CLI and environment
  overrides, `NodeConfig`, then `StorageConfig`.
- **Open questions:** the default threshold (0.3 is a starting point), and whether a rewrite
  should wait until the node is quiet. Every rewrite needs free disk for the new segment.

**What landed.** `[search] reclaim_deleted_ratio` (default `0`, off; `--reclaim-deleted-ratio`,
`CAMEODB_RECLAIM_DELETED_RATIO`), refused outside `[0, 1)` — at 1 no segment could pass it, which
reads as on and is off. Set, each index writer gets `ReclaimDeletesMergePolicy`
(`storage/src/merge.rs`): the default `LogMergePolicy`'s candidates unchanged, plus a merge of its
own for every other segment whose deleted share is above the ratio, at any size, and never a
segment in two candidates. Tantivy asks the policy after every commit and merge, so the commit
that makes the deletes count starts the rewrites; a rewritten segment has no deletes and is not
proposed again until new ones pass the ratio. Each rewrite is logged at `info` as `Reclaiming
deleted documents`. The open questions were settled by the shape: no default threshold — off
unless set, with 0.3 suggested in CONFIGURATION for bulk deletes — and no wait for a quiet node,
because the rewrites run on the index's merge threads, which `merge_num_threads` already bounds.

Tests: the policy against built segment metadata — a segment past the ratio rewritten alone and
one below left, the ratio itself not past it, a segment beyond ten million live documents that the
default never merges reclaimed, and the default's own merge of eight kept with no segment proposed
twice; end to end, four segments three quarters deleted rewritten unasked after the commit, to
less than half their bytes with all 1,000 live documents kept; and a store without the setting
keeping `LogMergePolicy` and its deletes. Docs: CONFIGURATION (`[search]`), API_REFERENCE beside
the merge route and delete by query, the example config; `CHANGELOG.md`.

## G. Code health, reviewed at 0.3.1 — delivered items

The introduction to this group and its open items are in [ROADMAP.md](../ROADMAP.md), under [G. Code health, reviewed at 0.3.1](../ROADMAP.md#g-code-health-reviewed-at-031).

### CH1 — One scatter-gather, written twice

✅ `engine_search` and `orch_search` were ~150-line near-duplicates: the same shard fan-out,
gather loop, sort-key stamping, merge, window application, projection and response assembly.
The paging change had to be made in both, and was — which is the warning, not the reassurance:
the next change to one of them would have been forgotten in the other. The gather now lives
once in `ScatterCtx::gather`, the borrowed view both lanes build — the actor from its own shard
map, the engine from its `ArcSwap` snapshot — same shape as `BulkCtx`. What stayed per-lane is
what the lanes genuinely own: the empty-shards early return and `load_schema`.

**2026-08-26:** the 0.3.2 sort work is the second change that had to be made twice.

**2026-09-01:** the OB3 forwarding fix is the third. `engine_write` and `orch_write` both had to
learn to hand a remote shard on, and `engine_delete`/`orch_delete` with them — which is CH10 and
CH1 charging the same toll on the write side.

### CH2 — The merge primitives deserve their own module

✅ **Done 2026-09-19**, by [L11](#l11--node_orchestratorrs-is-13669-lines-and-holds-four-actors) and [L12](#l12--storagesrclibrs-is-9961-lines-of-which-one-impl-block-is-4460); archived 2026-12-07, when it was found still standing as 📋 in ROADMAP.md.

`SearchWindow`, `order_hit_blocks`, `order_shard_hits`, `compare_hits_by_field`,
`stamp_sort_keys` and their tests are a coherent, self-contained unit inside
`node_orchestrator.rs` — and they are the unit every paging invariant lives in, imported by the
HTTP and MCP surfaces alike. A `search_merge` module shrinks the file everyone edits and gives
those invariants one place to be read. `storage/src/lib.rs` has the same disease and the same
cure — the sorted-collector logic, query preparation and schema description are separable.

**2026-08-26:** both files grew rather than shrank since the review —
`node_orchestrator.rs` 9,300 → **9,683** lines, `storage/src/lib.rs` 7,600 → **8,293**.

**2026-09-01:** and again, by more than the previous interval — `node_orchestrator.rs` 9,683 →
**11,012**, `storage/src/lib.rs` 8,293 → **9,226**. Both grew *while* being actively corrected,
which is the case for this item rather than against it: every fix in the 0.3.3 review had to be
made inside one of these two files.

**2026-09-17:** the server half is done — [L11](#l11--node_orchestratorrs-is-13669-lines-and-holds-four-actors)
landed the split, and the merge primitives, sort keys and validation live in
`node/search.rs` as this item always wanted. `storage/src/lib.rs` keeps the same
disease; its cure is [L12](#l12--storagesrclibrs-is-9961-lines-of-which-one-impl-block-is-4460).

**2026-09-19:** the storage half is done too — L12 split `storage/src/lib.rs` into `query.rs`,
`schema.rs`, `store.rs` and `search.rs`, so the sorted-collector logic lives in
`storage/src/search.rs`, query preparation in `storage/src/query.rs` and schema description in
`storage/src/schema.rs`. Both files this item tracked are now directories.

### CH4 — The window bound is spelled twice

✅ **Done 2026-10-05.** `SearchWindow::checked` (server) and `check_limit` +
`check_offset_window` (the `mcp` crate) enforced the same rule with independently maintained
arithmetic and error text, and the refusal text had already drifted between them. Both checks
remain — the schema is the `mcp` crate's promise, and a promise nothing enforces describes
nothing — but the arithmetic and its test vectors now live once in
`cameodb_mcp::checked_search_window` (`tools/limits.rs`), exported beside the
`DEFAULT_MAX_*` bounds so the advertised ceiling and the enforced one cannot drift. The
dispatcher resolves the window once per call rather than running a limit check and a window
check in sequence; the refusal text unified on the server's wording.

### CH5 — Sort type conversion, four times inline

✅ **Done 2026-10-05.** `crates/server/src/mcp/search.rs` converted `cameodb_mcp::SortSpec` ↔
`storage::SortSpec` with the same written-out match in four places — including a
storage→MCP→storage round trip that existed only to merge an argument sort with an inline
one. The `From` impls this item pictured cannot be written: both types are foreign to the
only crate that sees both, and the `mcp` crate deliberately holds no dependency on
`storage`. One `to_storage_sort` beside the call sites carries the translation instead, and
the round trip collapsed into `sort.map(to_storage_sort).or(parsed_sort)`.

### CH6 — The federated merge clones every hit

✅ **Done 2026-09-19.** `search_across_indexes` clones each hit out of the response it already owns in order to stamp
`_index_source` on the copy. Taking the array with `as_array_mut` + `std::mem::take` stamps in
place. Bounded by page size rather than corpus size, so this is the hot line of the federated
path being untidy rather than slow — worth doing when the function is next open.

**2026-09-19, re-read by [M0](#m0--the-architecture-review-and-the-order-of-work) (M0-e):**
"untidy rather than slow" understates it on the surface that matters. On the MCP path the hits
*are* the documents an agent asked for, so the clone doubles peak memory of every federated
response rather than costing a pointer copy. Carried in M0's step 7, and **done the same day**:
`get_mut("hits")`, `std::mem::take`, stamp in place. The response is owned by the merge loop and
dropped at the end of the iteration, so the hits move out of it for a pointer swap.

### CH7 — The string-fast collector repeats the macro's body

✅ **Done 2026-12-07.** Filed as: `collect_sorted!` in `storage/src/lib.rs` covers the
u64/i64/f64/date branches; the string-fast branch writes the same `MultiCollector` block out by
hand because its key type is `String` rather than a copyable numeric. Fold it in by
parameterizing the collector expression, so the next change to how a sorted search counts its
total touches one place.

By 2026-12-07 the block was `collect_page` rather than a `MultiCollector`, and it was written out
in three branches beside the macro: the fast string column, the ip column and the json path
(P7), each with its own walk timing, count and key conversion. `collect_sorted!` in
`storage/src/search.rs` now takes the collector and the conversion to `SortKey`, with a
`fast T` arm for the typed numeric and date columns, and every collector-sorted branch is one
call to it. The approximate text sort, a relevance page sorted after the fetch, stays apart.

### CH8 — The single-write path clones the whole schema and document

✅ **Done** 2026-09-01. `apply_write` now clones the schema only when the document carries a
field the schema has not seen (the `has_new_field` guard), and moves the body into shadow
filtering instead of cloning it — the two hot-path clones removed as part of the OB4 reorder.

### CH9 — Bulk validation clones the batch, and Tantivy docs are built inside the transaction

✅ **Done** 2026-09-07. The `apply_write` half landed 2026-09-01 with the OB4 reorder; the two
remaining pieces are now done too.

- **`parallel_validate_schema` no longer clones the batch.** It took `&[DocPayload]` and called
  `docs.to_vec()` to get the `'static` that `spawn_blocking` needs — a second copy of the whole
  request body, allocated and dropped per bulk write, to run read-only checks over it. The batch
  is taken by value and handed back beside the verdicts, which costs a `Vec` of pointers and
  copies nothing. `staged_schema_validation` threads the ownership through. The schema clone
  stays and should: it is one field map, bounded by declared fields rather than by batch size.
  `block_in_place` would have removed the clone *and* a thread hop, and was rejected — every
  `#[tokio::test]` in the crate is current-thread flavoured, so it would panic for the next test
  that bulk-writes past the inline threshold.
- **`apply_batch` builds its Tantivy documents before it opens the transaction.** Shadow
  filtering, the stored-body serialisation and the `add_json_value_to_doc` pass all read the
  batch and the schema and touch no table, so none of them needed to hold the redb write lock.
  The transaction is now the two `insert`s and the bookkeeping that depends on what they
  displaced. OB5's semantics are untouched: `existed_before` still comes from what redb reported
  inside the transaction, and `record_final` still keeps first-occurrence order.

**Neither is a measurable throughput win, and that was predicted rather than discovered.** Three
binaries — neither half, the first, both — built from the same tree and run interleaved, 3
repeats of a 500-document bulk load at each durability setting:

| | both halves | first half | neither |
|---|---|---|---|
| `wal_sync = true` | 12,147 docs/s | 12,134 | 12,255 |
| `wal_sync = false` | 15,304 | 15,470 | 15,162 |

Everything inside 1–2%, with overlapping ranges. The clone is why: measured directly, copying a
400-document, 1.77 MB batch costs **133 µs** against ~47 ms of batch service time — 0.3%, under
the noise floor of any harness in this document.

**Why the second half measures as nothing here, which is not the same as being nothing.** The
bench settles the schema during seeding and then writes steady-state, so nothing else opens a
write transaction on the store while it runs. The contention that does exist is narrower than the
whole write path and absent from this workload: `persist_schema_to_stores` writes each shard's
schema from `spawn_blocking` (`node_orchestrator.rs` 7767), off the writer thread, so a schema
write can block behind an open batch transaction — during evolution and initial creation, which
is exactly what a steady-state bench does not exercise.

So the reasons to have done it are the ones [F4](#f4--the-bulk-paths-asked-the-coordinator-before-they-knew-they-needed-to)
gives: the work was unconditional and unnecessary. What is left after the null result is real
enough to name — a second copy of the request body no longer held live across validation, the
filtered body dropped once its bytes and its document exist rather than surviving the
transaction, and a refused value that fails before any table is opened instead of by dropping a
transaction that had already staged rows.

That last one is a behaviour change in *when*, not in *what*, and nothing pinned it:
`batch_refusal_test.rs` now does, asserting that one bad value writes none of its batch and
leaves the index usable. It passes against the pre-change code as well, which is what makes it
evidence that the restructure preserved the guarantee rather than merely evidence that the new
code agrees with itself.

### CH10 — `engine_write` and `orch_write` are near-duplicates

✅ **Done** 2026-10-12, with `engine_delete`/`orch_delete` in the same sweep — the OB3 fix had
charged this toll on both pairs. The shared body is `WriteCtx`, the borrowed view the pattern
established: the actor builds it from its own fields, a worker from the engine's `ArcSwap`
snapshots. `gate` owns validation, the stable-schema cache populate, effective-key derivation
and ring routing; `dispatch`/`dispatch_delete` own the shard lookup, the request build and the
response shape. What stays per-lane is the divergence that defines each: a worker answers
`NeedsActor` where the actor calls `forward_op_to_owner`, and only the actor runs the
`staged_schema_validation` slow path — which now ends by routing through the same ctx.

The gate needed the schema cache, so its machinery — `get`/`put`/`put_arc`, byte-identical on
both types — became `schema_cache_get`/`schema_cache_put`/`schema_cache_put_arc`, free
functions over the `ArcSwap` map. That is a slice of [L15](#l15--the-schema-cache-machinery-exists-three-times)
paid early: two of its three spellings are one now (the differing `load_schema`s remain its
question).

### CH11 — Routing-key derivation is written four times, with two algorithms

✅ **Done** 2026-09-16. The precedence "document's routing field → caller's routing key → id →
hash of the document" was spelled out in four places, and the two "hash the document" rungs used
*different* hashes: `xxh3_64` of the whole document in `write.rs`, hex of a 64-byte JSON prefix in
`derive_routing_key_from_doc`. One ladder now, in two functions that differ only in what the
caller is holding — `routing_key_for` where the routing field is in hand, and
`routing_key_without_schema` for the rungs below it.

**It unified onto the orchestrator's derivation, not the prettier one, and that choice is the
whole point.** The HTTP layer's hash fed a *hint*, which picks a node before any schema is
resolved; `effective_routing_key` decides which shard a document lands on. A hint may change
freely — a wrong one costs the forwarding hop [OB3](#ob3--a-single-write-or-delete-can-land-on-the-wrong-shard)
bounded — whereas changing the shard rung would move unkeyed documents to different shards across
an upgrade, and leave a second copy behind on the old one. A test pins that the surviving rung is
the orchestrator's.

*The severity as filed was right and the obvious reading of it is not.* Reviewed as a live
routing inconsistency; it is not. Per-document placement was already single-sourced, and
`the_routing_key_comes_from_the_document_before_the_caller` records that the hint-decides-shard
hazard was a real bug and was fixed earlier. What was left was four spellings that had drifted
apart and would have been scattered across modules by [L11](#l11--node_orchestratorrs-is-13669-lines-and-holds-four-actors)'s
split, where a disagreement stops being visible in one grep. Closed before the split for that
reason.

Left alone deliberately: the delete path's `routing_key.or(id)` (`write.rs` ~135). A delete has
no document, so the lower rungs do not exist for it, and the comment there already explains that
the schema-aware refusal downstream is what catches a wrong hint.

### CH12 — Write-path serialization and round-trip waste

✅ **Done** 2026-09-18. The small ones collected, none of which alone justifies an item. The
first two landed ahead of the public 0.3.3; both were smaller than described, and neither needed
the mechanism proposed here:

- ✅ **The bulk response is no longer serialized twice.** Gating the measurement behind
  log-enablement was the proposal, and it would have bought nothing in the default deployment,
  where `info` is on. A bulk response is `items_written` plus one reason per failed item, so its
  size *is* its reasons: summing their lengths costs nothing, needs no gate, and is what the
  large-response warning was reading a whole serialization to learn. The line reports items
  written, error count and reason bytes.
- ✅ **`handle_remote` no longer clones the op per attempt.** "Move the owned op on the final
  attempt" would have left the first attempt cloning defensively, which is the case that matters
  because it is the case that normally succeeds. No clone is needed at all: `try_remote` took the
  op by value and then called `ask(&op)` — the send path serializes from a reference and only ever
  borrowed it, so taking ownership obliged every caller to hand over a copy it could not get back.
  It borrows now. The two fan-outs still clone once per peer, which is real: those futures run
  concurrently and each needs its own.
- ✅ Bulk writes never use the worker pool, so a large `BulkWrite` serializes on the orchestrator
  actor mailbox for its full duration, blocking other actor-served operations. **Filed here as
  efficiency and it was not** — [OB12](../ROADMAP.md#ob12--the-schema-gate-deadlocked-a-fan-out-against-itself)
  is what that blocking cost once something on the write path needed an answer from a peer that
  was itself inside a write.

  **The blocking itself is gone.** `BulkWrite` and `BulkDelete` are worker-eligible now: the
  fan-out — validation, routing, per-shard batches, bounded remote forwarding, per-item
  accounting — is written once against `BulkCtx`, the borrowed view the actor builds from its
  fields and a worker builds from the engine's `ArcSwap` snapshots. What stayed on the mailbox
  is the one thing that needs its serialisation: a batch that has to *write* a schema defers
  back as `UseActor`, because `staged_schema_validation` evolving two concurrent bulks into
  one index is the race the mailbox exists to prevent. Bulk service is estimated on its own
  class, so a fan-out's cost is no longer blended into a single write's reserve.

  **Closed from both sides** 2026-09-16. [F8](#f8--the-overload-gates-do-not-cover-the-bulk-write-path)
  reached it from the overload side: the lane is gated, so a metadata read arriving behind a bulk
  write is refused rather than queued behind it. This closes the other side for the read that
  mattered — `GetIdentity` is answered by the worker engine from an immutable identity and an
  `ArcSwap` shard map, so it never enters the mailbox at all.

  *And health stopped asking twice.* It called `shard_count()` and then `GetIdentity`, two actor
  round-trips out of one shared budget, when `GetIdentity` already reports `total_shards` and
  `GetShardCount`'s handler returned the same `shards.len()`. The first ask could spend the
  budget the second needed. One call now; `RouterActor::shard_count`, the `GetShardCount` message
  and its handler had no other caller and are gone.

  Measured under a bulk ingest at twice capacity on a one-second budget, health's `degraded` list
  went from `["active_shards", "node_id", "total_indexes"]` to **`["total_indexes"]`** — it now
  reports its real identity and shard count while shedding, and two probes in five answered in
  ~2ms rather than spending the whole actor budget.

  `ListIndexes` stayed on the actor by choice — moving it meant extracting the
  ~190-line aggregation, and the two different `load_schema`s it called were
  [L15](#l15--the-schema-cache-machinery-exists-three-times)'s question to settle first.
  **Moved** 2026-09-18. Both `load_schema`s now delegate to `SchemaCache::schema_for`, so
  there is one load-schema semantics to share and nothing to choose between. The
  aggregation is the free function `list_indexes` in `node/orchestrator.rs`, taking the
  shard map, the `SchemaCache` and the identity as borrows — the actor's
  `orch_list_indexes` delegates to it, and the engine calls it on its `ArcSwap` snapshot.
  `ListIndexes` and `ListClusterIndexes` are worker-eligible, so "what indexes exist" —
  and the local half of the cluster listing, which is the same body — no longer queues
  behind a bulk write. `GetShardStats` was always asked on a shard clone rather than the
  shard's mailbox, so the worker consults the same state the actor did.
- ✅ **The writer thread's two groups are merged** 2026-09-16, and the comment that said they
  already were is now true. `write_groups` and `batch_groups` were drained by separate phases,
  so an index that received both kinds in one drain paid two `apply_batch_and_maybe_commit`
  calls — two redb transactions, and with `wal_sync` on two fsyncs — for work one transaction
  covers. Only the indexes that received *both* take the merged path; a drain holding one kind
  runs exactly the code it did before, which keeps the common case untouched. Singles are
  ordered ahead of batches, the order the two phases applied them in, so which write wins a
  duplicated id does not change.

  **It fires, and it does not measure.** Instrumented over a 12s run with single writes and bulk
  writes against one index: 134 merged transactions against 1,077 ordinary coalesced ones — so
  roughly one transaction in nine was saved. Three repeats of a 30s mixed arm at writer
  saturation (1,092 single writes/s and 19 bulk/s, both offered open-loop):

  | repeat | before, mean / p90 | after, mean / p90 |
  |---|---|---|
  | 1 | 28.87ms / 41.13ms | 24.99ms / 29.40ms |
  | 2 | 29.05ms / 40.17ms | 25.66ms / 31.75ms |
  | 3 | 27.39ms / 37.96ms | **28.85ms / 45.93ms** |

  Two repeats favour the merge by 13–28% and the third reverses it, so the ranges overlap and
  there is no result here. *The first run alone read as a 28% cut to p90 and that figure is
  noise* — recorded because a single arm of this workload is exactly convincing enough to be
  quoted. Throughput cannot show anything either way: both generators are open-loop at a fixed
  rate, so before and after both deliver 1,092 ok/s by construction.

  So this lands for [CH9](#ch9--bulk-validation-clones-the-batch-and-tantivy-docs-are-built-inside-the-transaction)'s
  reason rather than a performance one: the second transaction was unconditional and
  unnecessary, and the code now matches the comment that has described it since before it was
  true. An `fsync` saved is real work removed even where a 30s arm cannot see it.

  *What the measurement did surface is dead weight.* `apply_batch_and_maybe_commit` returns a
  `new_docs` count that the writer thread splits across callers with careful integer remainder
  arithmetic — and **both callers discard it**, at `node_orchestrator.rs` ~6232 and ~6290
  (`let (sequences, _new_docs)`). The split is preserved here rather than removed, to keep this
  change to one thing; taking the figure out of the channel type belongs with
  [L17](#l17--dead-code-and-stale-suppressions).

## H. Observed — delivered items

The introduction to this group and its open items are in [ROADMAP.md](../ROADMAP.md), under [H. Observed](../ROADMAP.md#h-observed).

### OB1 — `fast: false` is not honoured on a numeric field

✅ **Done** 2026-08-27, as the first item of
[Phase 18](#j-phase-18--field-types-facet-and-json--done) and ahead of
[J2](#j2--a-json-field-should-mean-subfield-addressing), whose `fast` override it would otherwise
have eaten. Observed 2026-08-13, carried outside the repository, filed here 2026-08-26. The
evidence below is what was found; what landed is at the end of the entry.

A `PUT /api/{index}/_config` declaring an i64 field with `"fast": false` reads back from
`GET /api/{index}/_config` as `"fast": true`. **Reproduced 2026-08-27** on a running node while
auditing the sort rules, and it has a consequence worth recording: because every numeric and date
field is forced fast, the refusal `unsortable_sort_field` exists to deliver — "a numeric field
must be declared fast to sort" — is unreachable for those types. What reaches it in practice is a
boolean, ip, json or facet field.

**Mechanism confirmed 2026-08-27**, and it is not `FieldDef::new` — it is
`normalize_after_deserialization`, which ends its numeric arm with an unconditional
`field_def.fast = true;` under a comment reading "should be fast by default for range queries".
A default is what it meant; an assignment is what it is, and it runs on every deserialization, so
a declared `false` is overwritten every time the schema is read.

**The reason it cannot simply be made conditional** is one line above it in the struct:
`#[serde(default)] pub fast: bool`. A `bool` with a serde default cannot tell an absent key from
an explicit `false` — both arrive as `false` — so there is nothing for a condition to test. The
fix is therefore structural rather than a one-word edit: `fast` has to be three-state on the wire,
`Option<bool>`, resolved to a concrete value once during normalization. That is compatible in both
directions — a stored `"fast": true` or `false` reads back as `Some(..)`, and serializing a
resolved value emits the same concrete boolean any existing reader expects — so no schema on disk
changes shape.

**Fixing it is not retroactive**, which is worth knowing before it is fixed.
`orch_create_config` normalizes *before* storing, so the forced `true` is already baked into every
stored schema record and the column was built to match — record and index agree on every index
that exists. So the fix changes nothing for existing data: it only lets a *new* index express
`false`, and then that index gets no column. What follows for such an index is exactly the
contract already documented — ranges and comparisons keep working, since those need no column, and
a sort on the field is refused with a 400 naming it. The refusal becomes reachable rather than
changing.

A prerequisite rather than a curiosity, which is why it went first:
[J2](#j2--a-json-field-should-mean-subfield-addressing) defaults a `json` field to `fast` and lets
a caller turn it off, which is precisely the override this defect ate.

Not an MCP defect, and not a sort defect: the engine's fast-column guard refuses a genuinely
non-fast sort correctly. What was wrong is that the config said one thing and the index did
another, which is exactly the distinction `searchable` and `sortable` exist to report.

**What landed.** `fast` is `Option<bool>` on the wire, skipped when absent, and
`FieldDef::is_fast()` is now the only correct way to read it — `None` resolves through
`FieldDef::fast_by_default`, which states each type's default in one place instead of leaving it
implicit in an arm. `normalize_after_deserialization` resolves the value once, before any per-type
arm can reach it, and writes the concrete result back; the numeric arm that did the overwriting is
gone. A shadow field resolves to `false` whatever it declared, since it is never added to the
Tantivy index and a column it cannot have is not a claim worth reporting.

The compatibility prediction held in both directions: a normalized schema still serialises a plain
boolean for every field, so `_config`, the index listing and the MCP schema surfaces read exactly
what they read before, and no stored schema changes shape. So did the contract prediction — on a
field that declined its column, equality, ranges and comparisons all work and only the sort is
refused, naming the field.

Pinned by `crates/storage/tests/fast_column_declaration_test.rs` — the declaration survives, the
default still applies to a field that declared nothing, the built index carries no column for the
one that declined, and the sort is refused while the ranges are not — and by
`a_numeric_field_can_decline_the_fast_column_it_gets_by_default` in
`crates/server/tests/node_http_api.rs`, which is the reported symptom end to end: `PUT` with
`"fast": false`, `GET` reads `false`, `sortable` is `false`, a range returns its hits and a sort is
a `400`. All four storage tests were run against the restored override before the fix and all four
failed, the index-level one reporting `{"defaulted", "asked", "declined"}` as the sortable set.
`docs/API_REFERENCE.md` now documents the three states and what declining a column costs.

### OB2 — A `facet` field cannot be written to

✅ **Done** 2026-08-31. Found 2026-08-27 while auditing what the MCP syntax reference advertises,
and scoped the same day as [J1](#j1--a-facet-field-cannot-be-written-to), where the fix landed.
The evidence stays here; the plan is there.

Every JSON value shape is refused. `staged_schema_validation` infers a type from the value and
compares it with the declared one: a string infers `Text` (or `Date`, or `Ip`), a number infers a
numeric type, an object infers `Json`, an array infers `Text`. Nothing infers `Facet`, so a
document naming a declared facet field fails with `Type mismatch for field 'category': expected
Facet, got Text` whatever it carries. Confirmed against `"/electronics/phones"`,
`"electronics/phones"`, `["/electronics/phones"]` and `{"path": "…"}`.

**Everything below the validator is already built.** `create_schema_from_definition` declares the
column with `add_facet_field`, both write paths have a `TantivyFieldType::Facet` arm calling
`add_facet`, `normalize_facet_query` quotes the path so the grammar accepts it, and the type
round-trips through the schema record and back from Tantivy. The type is declarable, queryable in
principle, and unwritable in fact.

**Which makes it an advertised operator for a field no document can carry.** `field:/path/to/value`
is in the operator table, `facet` is in the field-type table, `hint_for_type("facet")` renders a
per-field hint, `describe_index` would show it in `query_hints` for any index declaring one, and
the orchestrator skill tells an agent that a facet path matches everything under it. An agent
following that guidance cannot be wrong about the syntax and cannot ever meet the data.

The fix belongs in the validator — accept a string for a declared `Facet` field, and let the
storage layer's existing arm index it — not in the reference, since deleting the operator would
document a bug as a decision. Worth checking `ip` and `boolean` for the same shape while there:
a string infers `Ip` only when it parses as an address, so a declared `ip` field is writable, but
the inference is the same single-guess design.

**The panic underneath it is fixed** (2026-08-27), and had to be first. `Facet: From<&str>` is
`from_text(..).unwrap()`, so `add_facet` panics on a value that is empty or does not begin with
`/` — on the shard's writer thread, from a document body, and with `panic = "abort"` in the
release profile that ends the process. This item was the only thing preventing it, which made the
defect load-bearing: relaxing the validator without fixing the constructor call would have turned
an unusable field type into a way to stop a node with one document. Values are now checked where
they enter the index, on both write paths, and refused by name; the replay path skips and warns
instead, since the value is already committed and failing an index open over one field serves
nobody. With the panic fixed, the remaining question — does the type earn its place — was a
decision about the feature, not about safety, and it landed as [J1](#j1--a-facet-field-cannot-be-written-to).

### OB3 — A single write or delete can land on the wrong shard

✅ **Done** 2026-09-01.

On an index that routes by a non-key field, the single-write and single-delete handlers default
their routing hint to `id` (`write.rs:37`, `write.rs:91`). The engine then re-derives the key
from the schema's routing field (`effective_routing_key`, `node_orchestrator.rs`) and routes by
the ring — but if that shard is on another node, both `engine_write` and `orch_write` answered
`"Shard not found"` instead of forwarding. The bulk path routes every document by the schema
field and forwards, so this was a single-path divergence, not a routing-model gap.

**What landed.** `engine_write`/`engine_delete` now return the op back (`NeedsActor`) when the
ring's target is not a local shard, and `orch_write`/`orch_delete` forward it to the owning node
through `forward_op_to_owner` (reusing the peer pool the bulk paths use). `effective_delete_routing_key`
no longer lets a caller-supplied key retarget a key-routed index: on a default or shadow index the
id routes whatever was sent, and on a tenant index a missing or empty key is refused. Pinned by the
updated `a_delete_routes_by_the_id_unless_the_index_routes_by_something_else`.

**And exactly one hop, added 2026-09-01 reviewing the fix.** Forwarding had no bound: the node an
op is forwarded to runs the same routing decision, from *its* ring view and *its* copy of the
shard assignments, and those disagree while membership is changing. Two nodes each certain the
other owns the shard would pass one write between them until something timed out — once per
write, on every single write and delete, where before this fix the same disagreement was a plain
error. `ClientOp::Write` and `ClientOp::Delete` now carry `forwarded`, set by the node that
forwards and refused by the node that receives one already set; the error names the disagreement
so a retry lands after the views converge. The flag is `#[serde(default)]` and kameo encodes a
remote message with `rmp_serde::to_vec_named`, so a peer that predates it decodes as a first hop —
pinned by `an_op_without_the_forwarded_flag_reads_as_a_first_hop`.

Not closed here: the *bulk* forwarding paths have the same unbounded shape, and always did. They
are one call each and the same flag fits them; left out because a bulk forward carries per-item
accounting that a refusal has to answer in, which is [OB9](#ob9--a-bulk-delete-drops-a-peers-per-id-errors)'s
territory rather than this item's.

### OB4 — The single-write path stages Tantivy before redb commits

✅ **Done** 2026-09-01.

`apply_write` ran `delete_term`/`add_document` *inside* the open redb transaction, before
`write_txn.commit()`. `apply_batch` committed redb first and applied Tantivy after. If the redb
commit failed, the single path had already buffered the document in the IndexWriter; the next
commit flushed a document redb never accepted — the "search index ahead of the document store"
hazard, with no WAL entry to repair it, and exactly the asymmetry the batch ordering exists to
prevent.

**What landed.** `apply_write` now commits redb first and applies Tantivy after, in the same
shape as `apply_batch` (the Put arm stages the Tantivy document before `begin_write` and applies
it after `commit`; the Delete arm removes the row in the transaction and `delete_term`s after).
The write/delete paths can no longer leave a document buffered in the writer that redb does not
have.

### OB5 — One batch can index the same id twice

✅ **Done** 2026-09-01.

`apply_batch` issued one `delete_term` per *updated* id but `add_document` for *every* put. Two
puts of the same id in one batch therefore became one delete plus two adds: two documents under
one id term, while redb kept only the last row. Reachable by a bulk write carrying a duplicate id,
or by two single writes of one id coalesced into one `apply_batch`.

**What landed.** `apply_batch` now coalesces to the last operation per id — a Vec kept in
first-occurrence order, with an index map that overwrites an id's entry in place on a repeat — so
each distinct id contributes one Tantivy document and the add order (which breaks score ties)
stays deterministic. Pinned by `a_batch_keeps_the_last_document_of_a_repeated_id`.

**The other half, found reviewing the fix on 2026-09-01 and now closed with it.** Coalescing the
*adds* left the *deletes* reading from the wrong place. Whether an id needed its prior version
removed came from what each `data_table.insert` displaced — and a delete earlier in the same
batch had already emptied that row, so a re-put of a committed id looked new, no `delete_term`
was issued, and the document from an earlier batch stayed in the index beside the replacement.
Two hits for one id, both reading back as the new body, because the read path joins to redb by
id and redb held one row. Reachable without a hand-built batch: `handle_delete` deliberately
sends a delete as a `WalOp::Delete` so it coalesces with the writes that arrive with it.

`existed_before` is now decided on an id's first appearance and never revised — the `Delete` arm
reads `remove`'s return value for exactly this — and the Tantivy pass interleaves the removal and
the add per id rather than running two passes over two differently-derived lists. Pinned by
`a_batch_replaces_a_committed_document_it_deletes_and_puts_again` and
`a_batch_that_puts_then_deletes_an_id_leaves_no_document`.

### OB6 — Evolving an already-indexed field's type silently unindexes its values

✅ **Done** 2026-09-01.

`should_evolve_field_static` upgraded an *indexed* field's declared type with no `indexed` guard
and no rebuild. The Tantivy column kept its old type, so `add_json_value_to_doc` wrote the new
type against the old handle: Tantivy silently skips non-matching values for `Str` fields, and
errors on numeric→numeric — the value stored in redb and never indexed.

**What landed.** `evolve_field` now refuses to change an indexed field's type: the type is pinned
to the column the index built for it, and a change goes through a schema edit and a rebuild. A
non-indexed field still evolves freely (it has no column yet). Pinned by
`an_indexed_fields_type_is_pinned_to_its_column`.

### OB7 — The validator and the writer disagree about floats in integer fields

✅ **Done** 2026-09-01.

`scalar_type_is_storable(I64|U64, F64) => true` waved a float into an integer field, but the
writer reads it with `as_i64()`/`as_u64()`, gets `None`, and skips it — the document stored with
the field silently unindexed.

**What landed.** `scalar_type_is_storable` no longer accepts `F64` in an `I64`/`U64` field:
`String`→`Text` is the only widening the write path performs on its own. A float in an integer
field is now a `400` naming the field, so the validator and the writer agree. Pinned by the new
case in `a_value_the_declared_type_cannot_hold_is_a_bad_request`.

**A second disagreement of the same kind, found 2026-09-01 and closed with it.** Typing a list by
its elements — right for a field nobody has declared, and landed the same day — made
`infer_field_type` answer `I64` for `[1, 2]`, and `unstorable_scalar` asks `infer_field_type`
about each element of a list. So `[[1, 2]]` under a declared `i64` field passed: the inner list
"is" an `I64`. The writer flattens exactly one level and reads each element with `as_i64()`,
which returns `None` for a list, so the value was skipped and the document stored with the field
unindexed. `unstorable_scalar` now refuses an array or an object before asking what type it
infers as, which is the only reading under which the writer and the validator agree.

### OB8 — A paged search loses its page on the streaming fan-out

✅ **Done** 2026-09-02, found 2026-09-01.

`handle_broadcast_streaming` matched `ClientOp::Search` and dropped `offset` (`offset: _` →
`offset: None`), and `route_and_handle_inner` sends a plain `Search` op down that path when
routing is `Broadcast` and `enable_streaming_search` is on. On a multi-node cluster with
streaming enabled — the default, and what the shipped docker config sets — a paged
`POST /api/{index}/search` silently returned page 1 at every offset, including offsets past the
end of the result set. A standalone node was never affected: an unkeyed search there routes
`Local` and reaches `orch_search` with the real window, which is why this stayed hidden.

**What landed.** The offset is honoured rather than refused, because the machinery to honour it
was already there — `order_hit_blocks` applies whatever `SearchWindow` it is handed, and the
non-streaming fan-out was already a working reference for the same three steps. Two of the three
were missing here: the offset had to survive the match, and every source had to be asked for
`offset + limit` rather than `limit` so the merge has enough to page through. A source that
skipped its own `offset` would drop rows belonging on the page, so the skip is still applied
once, after the merge.

The reading of the op is now one function, `search_window_for`, shared by both fan-outs. They
each had their own `match &op` and disagreed twice: the streaming one discarded the offset, and
they resolved a `Stream`'s limit differently (its own, versus falling through to the node
default). A `Stream` has no offset to read — the HTTP route refuses one rather than accepting one
it would not honour — and that is now the only difference between them. Pinned by
`a_fan_out_reads_the_page_off_the_operation`.

The response reports `offset` alongside `limit`, as the non-streaming path already did. Without
it a caller cannot tell a correct page from page 1 returned twice, which is most of why this
survived.

**Not fixable before `67c73b7`.** While the early-exit `break` that commit removed could discard
a source, a page assembled from whichever sources answered first is not the page that was asked
for, wherever the skip is applied. Every source always answers now.

**Verified on the 3-node compose cluster**, 46 documents over 9 shards, sorted `n desc`. Before:
every offset in 0/10/20/30/40 returned `[46…37]`, and `limit=10 offset=50` returned ten hits.
After: the five pages tile the full order exactly with no duplicates, deep pages with a small
limit are right (`limit=5 offset=41` → `[5,4,3,2,1]`), an offset past the end returns nothing with
`total_hits` still 46, and a sorted page is identical across five runs. Unsorted paging tiles the
order too. Both fan-outs pass the same script, with `enable_streaming_search` on and off. The
`offset + limit` ceiling still applies — `offset=10000, limit=10` is refused with the message
that says a deep page costs what a large limit costs — so the widened fetch adds no exposure.

Still true, and unchanged by this: no test in the workspace enables clustering, so nothing here is
covered by a regression test. A single-node test cannot reach the branch at all.

### OB9 — A bulk delete drops a peer's per-id errors

✅ **Done** 2026-09-02, found 2026-09-01.

`forward_bulk_delete_to_remote` read a peer's `errors` array, logged it, and returned only
`items_deleted` — so per-id failures on a peer arrived as a shortfall in the count with nothing
to explain it, breaking `items_received == items_deleted + errors.len()`.

**Two more paths broke the same invariant**, and fixing only the peer's reasons would have left
it broken, so all three landed together:

- **A local shard batch that failed** produced one reason for however many ids were in it.
- **A forward that never reached a node** produced one reason for the whole slice — the case
  that shows up the moment a node goes down, and the one measured below.
- **A node with no known address** produced one reason for its whole group.

**What landed.** `forward_bulk_delete_to_remote` returns `(deleted, reasons)` as the bulk-write
forward already did, and every failure path names each id it lost rather than the group. The
counting shell of `renumber_reasons` is now `balance_reasons`, shared by both paths: too few
reasons is padded so a shortfall is stated rather than left to be found by subtracting, too many
is folded onto the last reason so nothing anyone took the trouble to send is dropped.

The delete side needed no renumbering, which is where this differs from the ROADMAP's own
proposal. A write's reasons name positions, and a position is only meaningful in the batch it was
numbered against — hence `remote_rejections`. A delete's reasons name **ids**, and an id means
the same thing on every node, so `remote_delete_rejections` passes a peer's reason through as the
peer said it. Only a reason in some other shape — "the shard did not take the batch" — is
attributed to the node that said it, because there the node is the useful fact. The caller gets
one flat list keyed by id whichever node handled the id, matching how its own local failures
already read.

`orch_bulk_delete` now ends with the same `debug_assert_eq!` plus release-mode `error!` the bulk
write path has, so a path that stops accounting for what it drops becomes a test failure rather
than an unbalanced answer.

**Verified on the 3-node compose cluster.** With one node stopped, deleting 30 ids:

| | before | after |
|---|---|---|
| `items_deleted` | 17 | 17 |
| `errors` | **1** — "remote forwarding failed", naming no id | **13**, one per id |
| adds up to 30 | **no — 18** | yes |

Each of the 13 names a distinct id from the batch, so the caller knows exactly what to retry;
the retry once the cluster was whole deleted all 30 with no errors. Also balanced: a healthy
delete of all 30, absent ids counted as deleted rather than refused (the delete is idempotent —
`handle_batch_delete` returns one sequence per id it was given), an entry with an empty id, and
the degraded batch coordinated from each surviving node in turn.

**Not covered by the cluster test:** a peer that answers with per-id reasons of its own. Both
nodes split by the same shard map, so a peer never re-forwards a share it was given, and
provoking it needs fault injection. `remote_delete_rejections` is unit-tested for that branch —
pass-through, attribution, an id from another batch, padding and surplus — and its counting path
runs on every healthy cross-node delete above.

### OB10 — The record limit meant different things depending on how the wire split the line

✅ **Done** 2026-09-01, reviewing the 3e640b8 stream fix.

Moving the oversize check after the complete lines are drained fixed the false positives it was
written for, and left the check reachable only for a line *still arriving* — the buffer has
outgrown the limit and no newline has appeared yet. A line only just over the limit never gets
there: the chunk carrying the overflowing bytes carries the terminating newline too, the drain
sees a complete line and takes that path, and nothing measured it. The same file was accepted or
refused depending on framing, which is the one thing a caller cannot plan around.

**What landed.** The limit is applied to a complete line as well, in one wording shared by both
paths (`oversized_line`). Pinned by
`a_write_stream_refuses_an_oversized_line_delivered_whole`, which sets a 1 MB ceiling and sends a
line a kilobyte over — the delta is what puts the overflow and the newline in one chunk, and
without the fix that line is parsed and written.

### OB11 — Reasons and totals that went missing on the way out

✅ **Done** 2026-09-01, reviewing the 1c0fa02/3e640b8 accounting work.

Two small holes in code whose whole subject is not losing track of anything. `renumber_reasons`
returns exactly one reason per item unwritten, which is what makes a bulk answer add up — and it
discarded every reason past that count, so a peer that said more than the arithmetic expected had
the surplus dropped silently. A surplus is now folded onto the last reason: the count still holds
and nothing said is lost.

The `debug_assert_eq!` accounting invariants in `orch_bulk_write` and the write-stream handler are
compiled out of the build that actually serves the caller the unbalanced total. Both now log at
`error!` on the same condition, so the assertion catches an unaccounting path in a test and the
log catches it in production.

### OB13 — The health endpoint fails under overload, but not for the reason it looked like

✅ **Investigated, closed into [F7](../ROADMAP.md#f7--the-request-timeout-sheds-the-client-not-the-work) and
fixed by it on the search path** 2026-09-15 — **reopened on the write path and fixed there too**
2026-09-16. Under bulk overload health returned 408 at 1,001ms again on a different mechanism:
it is actor-served and queues behind the `BulkWrite` holding the orchestrator mailbox, where F7's
exemptions cover only the semaphore and the backlog gate, and its own `HEALTH_ACTOR_TIMEOUT`
could not fire — five seconds per call, four sequential calls, against a one-second request
budget. Bounded now against the node's resolved timeout, with a `degraded` field naming what fell
back: 200 on twelve of twelve probes at ~505ms. `/_admin/workers` stayed at 200 in 0.7ms
throughout, which is what localised it. See
[F8](#f8--the-overload-gates-do-not-cover-the-bulk-write-path); everything below stands as the
search-path record.

*Twice now this endpoint has failed for a reason other than the one it looked like* — first the
layer order, which was innocent, then "actor-served", which was true but hid that the guard was
simply larger than the budget. The lasting rule is the one the fix encodes: a timeout inside a
request must be derived from that request's own budget, never written as a constant beside it.

**The original observation**, the same day: `/_cluster/health` returned 408 during the F7
collapse. It does — but the layering explanation was wrong, and the fix it implied would not
have worked.

**Confirmed fixed by F7's dequeue rejection**, the same day: under 3,000/s against the node that
produced the 1001.8ms all-408 row below, sixteen consecutive probes returned **200 in ~160ms**.
No change was made to the health endpoint or to the layer order, which is the evidence that the
layering was never the cause. Re-measured 2026-09-16 against a binary built from the commit
before the fix, in the same session: that node answered its third probe onward with a 408 at
1,001ms while the current one held 200 at ~130ms, sixteen of sixteen.

**The original reading.** `HEALTH_PATH` is exempt from the concurrency guard (`routes.rs` 105) so
that "a load balancer would [not] evict a node that was merely busy". `TimeoutLayer` is applied
*after* the guard (`routes.rs` 241 against 112) and a later `Router::layer` is the **outer** one,
so a health request skips the semaphore and is still wrapped by the timeout. That much is
factually true. The inference — that reordering the layers would fix it — is not.

**Measured.** Health probed every 0.2–1s from a process separate from the load generator, while
the node was driven open-loop with release binaries co-located, 5,000- and 200,000-document
indices. The `timeout` column is the configured value; at the 128-admission rows the value the
node resolved is 60s either way — see the derivation noted in
[F7](../ROADMAP.md#f7--the-request-timeout-sheds-the-client-not-the-work), which `check-config` prints.

**Apple M1** (4+4 cores, capacity ~9,300/s at 5k and 8 read threads):

| admission | timeout | index | offered | health p50 | max | codes |
|---|---|---|---|---|---|---|
| — | — | 5k | idle | 1.6ms | 1.8ms | all 200 |
| **128 (default)** | 30s | 5k | 4,000/s | 0.9ms | 1.8ms | all 200 |
| **128 (default)** | 30s | 5k | 9,000/s | 3.1ms | 13.6ms | all 200 |
| **128 (default)** | 30s | 5k | 14,000/s | 11.3ms | 21.0ms | all 200 |
| 3000 | 300s | 5k | 14,000/s | 12.4ms | 373.8ms | all 200 |
| 3000 | 300s | 200k | 3,000/s | 117.6ms | 119.4ms | all 200 |
| 3000 | **1s** | 200k | 3,000/s | **1001.8ms** | 1002.5ms | **all 408** |

**Apple M5 Pro** (5+10 cores, capacity ~26,500/s at 5k and 8 read threads), 2026-09-15. The
overload rows are placed at this machine's own knee rather than at the M1's absolute rate, since
14,000/s is comfortably *below* it here and would not be an overload row at all:

| admission | timeout | index | offered | health p50 | max | codes |
|---|---|---|---|---|---|---|
| — | — | 5k | idle | 1.9ms | 28.1ms | all 200 |
| **128 (default)** | 30s | 5k | 4,000/s | 0.6ms | 4.4ms | all 200 |
| **128 (default)** | 30s | 5k | 9,000/s | 0.7ms | 4.5ms | all 200 |
| **128 (default)** | 30s | 5k | 14,000/s | 0.8ms | 5.1ms | all 200 |
| **128 (default)** | 30s | 5k | 40,000/s *(50% past knee)* | 3.1ms | 7.8ms | all 200 |
| 3000 | 300s | 5k | 40,000/s | 3.3ms | 7.0ms | all 200 |
| 3000 | 300s | 200k | 3,000/s | 76.2ms | 80.8ms | all 200 |
| 3000 | **1s** | 200k | 3,000/s | **1001.5ms** | 1012.9ms | **all 408** |

**It does not reproduce at defaults, on either machine.** 21ms worst case on the M1 and 7.8ms on
the M5, both at 50% past their own knee, every probe 200. No load balancer evicts on that, and the
exemption is doing its job. The M5's 28.1ms idle maximum is its first probe against a cold
process and is the largest number in its column — which is the sense of scale to keep when reading
the overload rows beneath it.

**The last two rows of each table are the finding**, and they reproduce across a hardware
generation. They are the same node, the same index, the same offered rate and the same admission
depth. The only difference is `request_timeout_secs`, and it moves health from a comfortable
118ms (M1) or 76ms (M5) to a hard 408 at ~1001ms on both. So the queue is not what health is
waiting behind — the anonymous body is built from atomics and never reaches the read pool
(`health.rs` 78-81), which those 118ms and 76ms rows confirm directly. What starves it is the
**churn**: at a 1s timeout the node fires ~3,000 timeouts a second, and each one drops a future,
builds a 408, releases a permit and admits a replacement. That recycling saturates the request
runtime, and the health task cannot get a worker slot.

**That the 408 latency is ~1001ms on both machines, while the healthy latency differs by 1.5×, is
itself the evidence.** Health is not being made slow and then timing out; it is waiting out the
timeout exactly, because it never runs at all until the deadline fires. Hardware moves the 76ms
against 118ms and leaves the 1001ms where it is.

Which is [F7](../ROADMAP.md#f7--the-request-timeout-sheds-the-client-not-the-work)'s own mechanism, seen from
the side. **Reordering the layers would not have helped**: it would convert a 408 into a >1s 200,
which a load-balancer probe treats identically. Fixing F7 — rejecting at dequeue so a request
whose deadline has passed never runs, which removes the recycling as well as the wasted work —
removes this too. No separate change is warranted, and the layer ordering should be left alone
until something demonstrates a problem it actually causes.

**Kept as an entry** because the wrong fix was one commit away, and because the default-config
row is worth having on record: it is the evidence that the exemption works where it matters.

### OB15 — Every refused request was an `ERROR` line, and under write overload the logging cost half the goodput

✅ **Found and fixed 2026-09-25**, by the single-write arm of [M6](#m6--close-and-re-measure-the-bulk-lane)
session 3, on the M5 Pro against `bccb5b7`, release build, harness co-located, F8 protocol.

**The shape.** Bulk and read overload degraded cleanly; single-write overload did not. At 2× the
write capacity (4,000/s offered against ~2,000/s sustained) goodput fell to **1,116 ok/s**, 15%
of requests ended as `408`, ~1,000 as transport errors, and `/_cluster/health` took up to 2.2s,
some probes answering `408` or refused at the socket. The pre-M4 baseline `9fd6b3d` did the same
(1,290 ok/s), so it was older than any of the M work.

**The cause was the log.** `TraceLayer::new_for_http()` logs every 5xx at `ERROR`, and
`AppError` logged every 503 at `ERROR` again — so each refusal cost a line, written synchronously
on the main runtime, where single-write jobs, their shard hand-offs and health all run. A default
node filters at `ERROR` (`tracing_subscriber::fmt::init` with `RUST_LOG` unset), so these were the
*only* lines it wrote, and nothing an operator would normally set turned them off: `RUST_LOG=warn`
measured 1,040 ok/s. 51,000 lines in a 20s arm at 4,000/s; 152,000 (31 MB) at 8,000/s. Reads
logged 90,000 and were not hurt, because search work runs on its own runtime.

Isolated before changing code — same binary, same arm, only the filter changed:

| `bccb5b7`, writes at 4,000/s | ok/s | `408` | health max |
|---|---|---|---|
| default filter | 1,116 | 10,218 | 1,990ms, failures |
| `RUST_LOG=warn` | 1,040 | 10,335 | 1,715ms, failures |
| `RUST_LOG=info,tower_http=off`, two runs | 2,506 / 2,419 | 201 / 1,111 | 681 / 564ms, all 200 |

It was also an amplifier on an internet-exposed node: every request a caller can get refused cost
a line, at the one level no deployment filters out.

**The fix.** Refusals are counted, not logged one by one. `http_server/shed.rs` hooks
`TraceLayer`'s `on_response`, which sees every response — the door's and the concurrency guard's
503s, the timeout's 408s, the limiter's 429s — and emits one `WARN` per 10s naming how many of
each, the first refusal after a quiet spell at once. Its `on_failure` leaves 503 to that summary
and logs every other 5xx exactly as before. `AppError` marks admission and dequeue refusals as
`shed` and logs them, and every 429, at `DEBUG`; any other 503 — a peer that cannot be reached, a
schema the cluster cannot agree — keeps its `ERROR` line, because an operator has to see those.
The dequeue refusal now reads `request abandoned` rather than `read abandoned`, since the worker
pool raises it for writes too, and three per-shard `INFO` lines per bulk request moved to `DEBUG`.

**Measured after**, fixed binary against `bccb5b7` back to back, default filter on both:

| writes offered | fixed | `bccb5b7` |
|---|---|---|
| 2,000/s | 1,987 ok/s, sustained | 1,987 ok/s, sustained |
| 4,000/s (2×) | **2,621 ok/s**, 0 × `408`, 0 transport, health ≤ 518ms | 1,056 ok/s, 9,043 × `408`, health ≤ 1,740ms, 4 failures |
| 8,000/s (4×) | **2,541 ok/s**, 0 × `408`, 0 transport, health ≤ 510ms | 982 ok/s, 7,711 × `408`, 712 transport |
| 4,000 → 300/s | 2,659 ok/s, then 293 from the first second | 1,206, then 293 |

Goodput is flat from 2× to 4× overload and every refusal is a `503` a client can act on — the
lane now degrades the way the other two do. Bulk and reads did not move (bulk 105/112 ok/s at
120/300 offered, reads 884/872/871 ok/s). At `RUST_LOG=warn` the same 4,000/s arm wrote 124 lines
in total, the summary reporting 13,956 and 14,723 refusals per 10s window.

**What it does not cover.** The summary is a `WARN`, so a node at the default filter prints none
of it; the counters on `/_admin/workers` are the always-on figure. `health actor budget exhausted`
is still an `ERROR` per identified probe under overload — bounded by the probe rate, and
unreachable anonymously once authentication is on, so left alone. And the writer is still a
synchronous `stderr`/`stdout` write on the runtime: a non-blocking appender would stop *any*
future burst from stalling it, at the price of dropping lines when its buffer fills. That is a
separate decision and not taken here.

### OB16 — Closing an index from another thread lost the writes in flight on it

✅ **Found and fixed 2026-09-26**, by the pre-release concurrency audit (two static audits of
`storage` and `server`, verified against the code, then a regression test run on both trees).

**The shape.** Past the open-index cap ([M1](#m1--bound-resident-memory-against-index-count)),
admitting an index closes a colder one from whichever thread is opening — a search on the read
pool, `get_or_create_index` from the blocking pool — and closing commits. `apply_write` and
`apply_batch` reserved their sequences, committed redb, and only then took the writer mutex, for
the Tantivy add. A close landing in that window found the mutex free, read `current_seq` —
including the reserved, unadded sequences — committed without them, checkpointed them as
durable, truncated their WAL entries and dropped the writer. The writer thread then added the
documents to the detached writer. They stayed in redb, so every `id:` lookup found them, and were
gone from the search index permanently: the replay that should have restored them had had its WAL
truncated. `an_evicted_index_keeps_its_documents` read by key and could not see it. The cap
defaults to 8–256 per node, so this is the multi-tenant case 0.3.5 exists for.

**The fix.** A write holds its writer from before it reserves a sequence until the document is
added and counted (`lock_live_writer`), and confirms after locking that the writer is still the
one the shard holds, reopening if a close got in first (`WriterClosed`, retriable, after three).
`close_index` only `try_lock`s, skips a busy index, and holds the writer through the commit, the
checkpoint and the teardown. `commit_index` reads the sequence to stamp under the lock, where it
is now exact, and no longer holds the `writers` shard guard across the commit — the OB14 shape.
Lock order: writer mutex → schema lock → redb write slot; nothing holding a later one waits on an
earlier one.

**Pinned by** `closing_an_index_from_another_thread_loses_no_write_in_flight` (cap 1, a search
thread contending with a writing thread, counting what a *search* finds): **464 of 600** on the
old tree, 600 on the new.

### OB17 — A schema edit and an evolving write overwrote each other

✅ **Found and fixed 2026-09-26**, same audit. The writer thread evolves the schema row when a
document brings a new field; `set_default_fields`, `update_field_indexing` and
`store_schema_and_cache` edit it from the blocking pool. Each read the schema, changed a copy and
wrote it back with nothing serializing them, so either could erase the other — a field, or the
operator's `default_fields` — in redb and in the cache. Separately, `get_schema_cached` loaded a
schema on a miss (slow: a redb read and a Tantivy open) and `insert`ed it over whatever a
committed write had cached meanwhile, so the cache went backwards and the next evolving write
wrote a row without the newer field. A per-index schema lock (`lock_schema`) now spans every
read-modify-write, and the loader only fills a vacant entry. **Pinned by**
`a_schema_edit_and_an_evolving_write_lose_neither_change` (fails on the old tree) and
`a_loaded_schema_does_not_overwrite_one_cached_meanwhile`.

### OB18 — A streaming search ran outside the concurrency limit, and waited forever on a stalled client

✅ **Found and fixed 2026-09-26**, same audit. `route_and_handle_stream` spawns the search and
returns a body; the semaphore permit and the request timeout both ended when the handler
returned, so the search held no permit, and a client that kept its connection open without
reading parked the task on `send().await` — holding the whole result — for as long as the
connection lived. And the node's own comment said `tokio::spawn` inherits the
`REQUEST_STARTED_AT` task-local; it does not, so the task's deadline checks started from zero.
The permit now moves into the body for a response marked `StreamedBody`, a line the client has not
taken within `STREAM_STALL_TIMEOUT` (30 s) ends the stream, and the stamp is carried across the
spawn by hand. **Pinned by** `a_streamed_body_holds_its_permit_until_it_ends` and
`a_stream_abandons_a_client_that_stops_reading`.

### OB19 — Two clustered deadlocks through the coordinator's mailbox

✅ **Found and fixed 2026-09-26**, same audit; the second while fixing the first. Standalone nodes
were not affected. (1) `DeleteIndexCluster` awaited the local orchestrator's `DeleteIndex` from
inside the coordinator's handler, while orchestrator handlers ask the coordinator
(`peer_schema_for`, `forward_op_to_owner`, shard registration) — no timeout on either side. (2)
`ExchangeShardsWithPeer` awaited the peer coordinator's `QueryClusterState` from inside its own
handler, and the peer runs the same exchange on the same timer; kameo remote asks carry no reply
timeout by default. The coordinator now answers `GetDeleteTargets` from its own state and the HTTP
task runs `delete_index_cluster`; the exchange snapshots what it reads and runs in a spawned task,
its results arriving as `MergeRemoteShards` messages. Not pinned by a test: reproducing either
needs a two-node cluster and an interleaving the suite cannot force.

### OB20 — A fresh cluster can keep a partial ring, and nothing repairs it

✅ **Found and fixed 2026-09-26** by the new cluster suite (`scripts/validate/cluster.sh`, opt-in: three
nodes in Docker). Started together, **4 of 5** fresh clusters failed to converge within 60 s:
three times one node held 8 of the 12 shards for the whole minute, all three nodes reporting
`connected_nodes` 3; once node3 stayed connected to no one. After every restart of two nodes the ring converged within a
second; started seeds first — the shipped compose file's order — it usually did, but not always.

**Why the ring stays partial.** On a fresh start the shard maps change hands in one burst of
about 50 ms. The node that ended at 8 fetched `GetShardAssignments` only from node1, five times
(one per duplicate connection) and each time before node1 had merged node3; node3's pushes to it
are fire-and-forget `tell`s and did not arrive. After that, shard maps move only when a node's
*own* shards change (`RegisterLocalShards` triggers the stable-phase exchange), so a map missed in
the burst is missed until the next local shard change. The exchange that should repair it cannot:
`QueryClusterState` records the caller's state in `last_seen_state` and then asks
`remote_needs_update`, whose first test is whether the caller's state equals `last_seen_state`, so
`needs_full_sync` is always `false` and the exchange never pushes.

**Why node3 stayed alone.** Seeds are dialed once at startup; a dial that finds the seed not yet
listening is never retried (`RequestBootstrapRedial` is a stub).

**Baseline**, `cameodb:validate` at `5d28b17`, OrbStack on an M5 Pro, two runs:

| | run 1 | run 2 |
|---|---|---|
| fresh start converged | 1 of 1 | 1 of 5 |
| storm: new-index writes, cluster-wide | 47 ops, 0.75 ok/s, p50 10.1 s | 47 ops, 0.78 ok/s, p50 10.1 s |
| storm: index deletes | 16, 13 × `503`, 1 timeout | 16, 13 × `503` |
| every node answers after the storm, and 60 s later | yes | yes |
| restart rounds converged / data intact | 3 of 3 / 30 of 30 | 3 of 3 / 30 of 30 |
| node1: connections established; closed; peer-lost for 6 real restarts | 34; 26; 6 | 34; 26; 6 |

The storm numbers are the schema-canvass stall — each new-index write waits on peers'
orchestrator mailboxes — and are what the cluster Phase 3 work moves. The connection counts are
the duplicate dials: two peers, and four or five connections to each on first contact.

**The fix, in three steps.**

1. *One connection per peer* (`swarm/mod.rs`). A peer is discovered on its first connection and
   lost with its last — the first `ConnectionClosed` used to mark a live peer lost while its
   other connections stayed up — and a Kademlia routing update dials only a peer not already
   connected or being dialed (`PeerCondition::DisconnectedAndNotDialing`).
2. *Seed redial*. A node with no peers redials its seeds from the swarm loop, 1 s doubling to
   30 s; `RequestBootstrapRedial`, a stub until now, asks for a check at once.
3. *Anti-entropy*. The merge no longer deduplicates on the pushed (generation, checksum) — that
   key was written by three handlers with three meanings, and every pull carries `(0, 0)`, so
   only a node's first pull from a peer ever merged. It is idempotent, and moves the generation,
   ring and snapshot only when a shard is added, removed or changes owner or tokens, not when its
   counts change. `QueryClusterState` answers `needs_full_sync` by checksum. Every node pulls each
   connected peer's map every 10 s (`spawn_shard_map_sync`), from spawned tasks with a 5 s bound
   on each step, so no mailbox waits on a peer. No wire change.

The suite gained a deterministic check for (2): node3 started 10 s before the seeds.

| | before | after |
|---|---|---|
| fresh start converged | 1 of 5 | **5 of 5**, each in under 1 s |
| node3 started before the seeds | alone after 60 s | **joined in 4 s** |
| seeds started first | usually converged; one run left node1 at 8 of 12 | not needed |
| node1: connections established; closed (6 real restarts) | 34; 26 | **8; 6** |
| dial failures, all nodes | 1–6 per node | **0** |
| ring rebuilds per node, whole run | — | 2, both at startup |

Storm and restart results are unchanged, as expected: the storm is bound by the schema canvass.

A Docker build also turned out able to link crates from an older build — the `target` cache is
shared and cargo judges freshness by mtime, which `COPY` preserves — and it surfaced here as an
image missing this week's storage changes. The build now touches the workspace sources first.

### OB21 — A peer that stops answering: detected, refused at once, and bounded while it lasts

✅ **Fixed 2026-09-26.** The cluster suite gained a frozen-peer phase: node3 is paused for
60 s (`docker pause` — the process stops, its TCP stays up) while node1 serves single writes, bulk
writes and searches.

**Fixed.** (1) The orchestrator's three forwards — bulk write, bulk delete, a write for a shard
owned elsewhere — run on its mailbox, and only the transport bounded each step; the registry
lookup had no bound and a schema resend doubled the wait. `RemotePeerPool::converse` now puts the
lookup, the ask and the resend under one deadline (the remote timeout) and answers
`PeerUnreachable`. (2) Peer references were evicted only on `PeerLost`; a request that fails to
reach a peer now evicts them, so a restarted peer is looked up afresh. (3) Topology went to the
orchestrator through a 16-slot queue that dropped the newest ring when full; it is a `watch`
channel now. No dropped ring was seen in any saved log — the risk was latent.

**Measured after (1)–(3), before 5.4** — the same as before them, because none of that changes what a frozen peer costs:

| during a 60 s freeze of node3 | result |
|---|---|
| single writes to keys node1 or node2 own | unaffected, 0.01 s |
| single writes to node3's keys | `503` after 20 s (two router attempts at libp2p's 10 s stream-open timeout) |
| bulk batches | node3's share fails after 10 s; the rest is written |
| searches | complete at the 5 s broadcast timeout, without node3's hits |
| node1's health | green, 3 connected, throughout |
| requests already delivered to node3 when it froze | wait the full 60 s request timeout |

**Fixed as well — 5.4, detecting a frozen peer.** (a) libp2p ping on every connection
(`ping_interval_secs`, `ping_timeout_secs`, 10 s each); libp2p 0.47 no longer closes a connection on
a failed ping, so the swarm does, and `PeerLost` follows when it was the last one. libp2p lets the
first miss pass, so detection takes up to 2 × interval + timeout + 10 s (the second ping's
stream-open timeout): ~40 s at the defaults, **35 s measured**. (b) A lost owner is
`RoutingDecision::Unavailable` — `503` at once; a search counts a lost peer as a failed node without
dispatching to it; the peer pool refuses lost peers, so bulk and forwarded shares fail at once too.
(c) The swarm redials every peer whose last connection closed, by peer id with backoff, so a peer
lost while others stay connected comes back. (d) The suite checks detection, fast failure after it,
and that no node failed a ping under the storm. Those refusals log at `DEBUG` — at 182 per minute in
the freeze, one `ERROR` each was the OB15 pattern again.

| during a 60 s freeze of node3 | before | after |
|---|---|---|
| single writes completed / refused `503` | ~46 / 8 | **515 / 171** |
| requests started once the loss was noticed | 20 s writes, 5 s searches | **all within 0.03 s** (506) |
| node1's health | green throughout | yellow **35 s** in |
| failed pings under the write-and-delete storm | — | **0** |

**Fixed as well — 5.5, a panic at shutdown.** A peer ask the coordinator spawned while the node was
shutting down was still waiting when the swarm stopped, and kameo 0.22 `unwrap`s the dropped reply
channel (`request/ask.rs:1010`); seen once in the baseline runs, contained to that task. Every
coordinator task that talks to a peer now goes through `spawn_peer_task`, which races it against a
cancellation token that `ShutdownSwarm` fires before it stops the swarm. Pinned by a test that
fails without the cancel.

Two things skewed early runs and are worth knowing before reading any cluster numbers: the Mac
sleeping mid-run (the suite now holds the Mac awake with `caffeinate`), and a fault landing
while a restarted node was still canvassing peers for a schema — the suite now warms the index
through every node first.

### OB22 — An orchestrator waited on peers while holding its mailbox

✅ **Found and fixed 2026-09-26.** The cluster suite gained a cross-node phase that sends requests
through all three nodes at once, as a load balancer does. Until then no phase made two nodes wait
on each other: the storm's writes all carry id `a`, so every index was minted on the one node that
owns that key, and the frozen-peer phase writes through node1 alone.

**The shape.** The orchestrator's mailbox runs one message at a time, and every request from a
peer lands in it. Four paths asked a peer from inside that mailbox and waited for the answer:
the schema canvass on a first write to a new index, the same canvass when an index delete looks
up a name this node does not hold, a forward of a write or delete whose shard is elsewhere, and
a bulk batch's shares. Two nodes on any of those paths at once each waited on the other's
mailbox until the canvass timeout (5 s) or the peer timeout (60 s), with everything queued
behind them — work that kept running for minutes after its clients had given up.

**Fixed.** (1) A bulk write or delete runs on the node that received it. It was routed whole by
its first document's key, which shipped two batches in three to another node's mailbox, where
the fan-out ran. The fan-out splits by document, so no route for the whole batch saves a hop.
(2) The index delete's lookup (`FindSchemaInCluster`) runs on a worker; the canvass it shares
with the write path is `SchemaCanvass`, which holds nothing of the actor. (3) A first write's
canvass runs in a task, and the op comes back to the mailbox as `MintAfterCanvass` to decide and
save the schema; the `ClientOp` reply is a kameo `DelegatedReply`, so the answer on the wire is
unchanged. While an index is being minted, `GetRawSchema` for it answers an error rather than
`null`: the asker refuses its own mint (retryable `503`) instead of inventing a second schema,
which is what the timeout used to do by accident. (4) Every forward — `forward_later`, and a
first-hop bulk's fan-out over an owned snapshot of the shard map and ring — is handed back as
`Answer::Later` and runs in a task.

**Measured** — `scripts/validate/cluster.sh`, 3 nodes, 20 s per cross-node load and 60 s of storm,
2 writers per node:

| | before | after |
|---|---|---|
| bulk writes through every node, index held by all | 6 batches, all `408` at 60 s | **10,197**, p50 0.01 s, max 0.18 s |
| new indexes, varied ids, through every node | 14, 0.1/s, 11 × `503`, p50 10 s | **2,687**, 134/s, p50 0.04 s |
| new indexes by bulk writes, through every node | 12, all `408` or `503` (measured with (1)–(3) in place) | **354**, 17.7/s, p50 0.33 s |
| storm: new-index writes | 47, 0.75/s, p50 10.08 s | **4,425**, 73.8/s, p50 0.08 s |
| storm: index deletes | 16, 13 × `503` and 2 timeouts | **1,195**, 19.9/s, p50 0.07 s, none refused |
| suite | 31 of 33 | **34 of 34**, `ERROR` 0 on every node |

**Fixed as well — the same index minted by several nodes at once.** With the canvass off the
mailbox, two nodes minting one index refused each other at once (the mint gate above), and
under a steady burst nobody won: first writes through every node to one new index, 6 at a time
for 20 indexes, were refused 88 times in 120, and 11 of the 20 indexes were never created. Now a
mint's canvass carries the asker's id (`GetRawSchema::minting_by`, defaulted), a node minting the
same index answers `SchemaBeingMinted` (verdict `minting`) and records the asker as a rival, and
each contender decides in `MintAfterCanvass` over every rival it heard of or was asked by: the
lowest node id mints (`mint_winner`), the rest wait off the mailbox for its schema and adopt it
(up to 5 s, then a retryable `503`). Any two contenders learn of each other, or one had already
saved, because deciding and saving happen within one mailbox message — so they agree, and the
lowest id never yields. An older peer reads the new verdict as a fault and refuses, as before.

| first writes to one new index, 6 nodes' writers at the same moment, 20 indexes | before | after |
|---|---|---|
| writes answered | 32 of 120, 88 × `503` | **120 of 120**, p50 0.04 s, max 0.07 s |
| indexes created | 9 of 20 | **20 of 20**, each minted by exactly one node |

**Fixed as well — a peer's ops on a lane of their own.** A forwarded share, a single write the
router sent to its owner and the local half of a peer's search still ran inside the receiving
node's mailbox. They waited on no peer, so they could not deadlock, but they were served one at a
time. `Message<ClientOp>` is now the peer entry only: what the worker lane can serve
(`worker_eligible`) runs on a peer lane — `engine.execute` in a task, under a semaphore sized like
the worker pool's in-flight capacity — and one that needs the actor comes back as `OnActor`, the
message this node's own router now uses, so a declined op is never offered to a worker twice.
The lane is separate from the worker pool on purpose: first hops on workers wait on peers' lanes,
and the lanes' work waits on no peer, so they always drain. Full, the op waits on the mailbox as
before, which is the back-pressure a peer used to get.

| 8 writers per node, 20 s, fresh cluster each | mailbox | peer lane |
|---|---|---|
| bulk batches through every node | 446–582/s, p99 0.15–0.29 s | **1,165–1,312/s**, p99 0.04–0.07 s |
| single writes through every node | 3,802–3,948/s | 3,887–4,108/s |
| new indexes by bulk writes | 18.3/s, p50 1.34 s | 18.4/s, p50 1.34 s |

A bulk mint's cost did not move, so it is not the mailbox, as this entry first guessed: it is the
mint itself — saving the schema and opening the index on every shard of every node — which is
the actor's by design. Single writes were never mailbox-bound at this load.

**Fixed as well — a streaming search's local half.** With `enable_streaming_search` on (the
default), `handle_broadcast_streaming` asked this node's own shards through the orchestrator's
mailbox — kept that way by the L16 refactor to preserve behaviour, not for a reason — so every
clustered search with no routing key served its local half one at a time, behind index creation
and schema edits. It now passes `handle_client_op`, as the non-streaming path does.

| searches through every node, 2 per node, 18 s | mailbox | worker pool |
|---|---|---|
| while bulk writes create indexes on every node | 39.5/s, p50 0.15 s, p99 0.50 s | **164/s**, p50 < 0.01 s, p99 0.32 s |
| mailbox idle | 1,671–1,721/s | 1,877/s |

**A single node pays nothing for any of it.** A standalone A/B against the commit before this
entry, closed- and open-loop, found every arm inside run-to-run spread — see
[M6](#m6--close-and-re-measure-the-bulk-lane), session 4.

### OB23 — Recreating an index after dropping its schema lost most of what was written

✅ **Found and fixed 2026-09-27**, loading `examples/data/booksummaries.tsv` after
`delete books --delete-schema` on a running node: `loaded=1030 failed=500` for 16,559 documents,
reasons that contradicted each other (`title` "expected I64" in one batch, `publication_date` in
another), and `An index writer was killed` on every batch to one shard. Reproduced on a fresh node
with the current build; a plain load, and an upgrade from 0.3.3 or 0.3.4, were never affected.

**Four defects, one chain.**

1. **The drop's record read as a schema.** `delete_schema` keeps a row versioned above the dropped
   schema so a write in flight cannot reinstall it. `GET /_config` returned it (no fields), so the
   loader saw a schema, applied none of the types the file's header declares, and the node typed
   every field from its documents.
2. **The minted schema was never cached** — the root cause. A write cached its schema only if it
   evolved or nothing was cached. A mint's sampling adds the fields itself, so nothing evolved, and
   the record stayed cached: every later batch read "no schema" and minted again from its own
   sample — 42 mints in one load — each overwriting the stored types while each shard's Tantivy
   index kept the first mint's.
3. **The writer added values by the stored type, not the built column.** When the two disagreed an
   integer reached a date column, Tantivy's indexing thread died (`Expected a Date for field
   "publication_date"`), and the dead writer stayed cached: every later write refused, every commit
   failed, nothing buffered since the last commit committed — until restart.
4. **The loader under-reported.** It counted the hundred reasons the node lists and ignored
   `suppressed_errors`, and each batch's line numbers restarted at 1.

**Fixed, in the same order.** A dropped index reads as absent everywhere a schema is reported —
`404` from `GET /_config`, "no schema" to a peer's canvass on either end, so an older peer still
sending the record is judged too — and the index minted over it is versioned above the record.
A write caches whatever schema validation settled on (`SchemaCache::keep_settled`: the handle is
no longer the cached `Arc`), so an index is minted once. Values are added by the built column
(`writable_type`) on the write, batch and replay paths, and saving a schema that retypes a built
column logs a warning — refusing it would break the designed edit-then-rebuild flow. A writer that
dies anyway is retired: the next use reopens the index and replays from the checkpoint, and a
write that met it is answered as written, since it was durable in redb first. The loader counts
listed plus suppressed, names each reason by its file line (or JSON document number), and treats a
schema with no fields as none.

| `booksummaries.tsv`, load → `delete --delete-schema` → load | before | after |
|---|---|---|
| second load | 1,030 written, "500" failed | **16,559 written, 0 failed** |
| mints in the second load | 42 | 0 (the loader declares the header's types) |
| writes without a declared schema after the drop, then commit | writer dead, **0 of 60 searchable** | 60 of 60 |
| a declared type that refuses 4,150 rows | `failed=` the listed 100 per batch | `loaded=12409 failed=4150`, lines as in the file |

Each test fails against the code it pins: `a_dropped_index_is_minted_once_by_the_writes_that_recreate_it`
(0 of 60 searchable on the old caching rule), `a_value_is_added_by_the_column_the_index_built`,
and the two dead-writer tests, which fail with retirement disabled.

### OB24 — `a AND NOT b` and `a OR NOT b` parsed cleanly and answered wrongly

✅ **Done 2026-10-05**, observed while scoping 0.3.6. Tantivy's grammar accepts `NOT leaf` in
every position a leaf can sit, but repairs an all-negative clause only at the top level —
`make_non_negative` appends a `?*` there and nowhere else. A `NOT` arm nested under `Must` or
`Should` therefore matched no documents, and the failure was silent: `title:rust AND NOT
tag:draft` answered 0 hits instead of the rust-but-not-draft set, `title:rust OR NOT tag:nosuch`
answered exactly `title:rust` with the `NOT` arm contributing nothing, and a bare `NOT
tag:draft` matched the right set while reporting `clause was dropped: Only excluding terms
given` — the correct answer wearing a false report. Verified on a store rather than read off the
grammar: rust/systems, go/systems, rust/draft, through `validate_query` and
`search_documents` alike.

**What landed.** `normalize_not_clauses` in `storage/src/query.rs`, first of the normalization
passes in `prepare_query_parser`, rewrites the text while it still says what the caller wrote:
`a AND NOT b` to `a AND -b`, `a OR NOT b` and a leading, grouped or signed `NOT` to `(* -b)` —
a `-b` appended to the disjunction instead would drop documents matching both arms — and
`a NOT b` to the `a -b` it already evaluated as. A run of `NOT`s collapses by parity, so
`NOT NOT a` is `a`. `NOT` counts only in uppercase at a leaf boundary, outside quotes and
outside `[]`/`{}` ranges and sets: `notes:x`, `a-NOT b`, `title:"a NOT b"` and `tag: IN [a NOT]`
are all untouched. The rewrite stays visible — `normalized_query` reports the engine's form,
which is the property [A6](#a6--the-syntax-reference-has-drifted-from-the-engine) established.

**The boundary kept.** Inside `field:( ... )` only the `-` rewrites apply: the `*` in `(* -x)`
would take the field's scope and `field:*` is refused, so `title:(NOT a)` is left for the parser
to report rather than rewritten into a form that means something else.
`not_query_forms_test.rs` pins the hits, the rewrites and the non-operators.

### OB25 — A search during a restart answered short without saying so

✅ **Done 2026-10-15**, both arms, the day it was filed. **Single node:** `MicroshardActor::start`
now returns once phase 1 has committed — it awaits a signal the recovery task sends after its
commits, after spawning the writer thread those commits run on; phase 2 still never blocks it.
`a_started_shard_searches_its_replayed_tail` finds 0 of 50 replayed documents without the wait
and 50 with it. **Clustered:** the broadcast fan-out asks the coordinator for
`GetBroadcastPeers` — the discovered peers, then every expected node not discovered yet, as not
connected — so the merge counts such a node as one that did not answer, the path a lost peer
already took. `GetKnownPeers` is unchanged: the bulk paths read addresses from it, and an
undiscovered node has none worth dialling. `a_broadcast_counts_expected_peers_not_yet_discovered`
pins both lists.

Observed 2026-10-15 in the crash measurements of the
[reconciliation](../ROADMAP.md#reconciliation-2026-10-15), on both topologies. Both windows are brief; what makes
them defects is that the answer claims to be whole.

- **Clustered.** Three nodes, 1.56 M documents, one node killed and restarted. 0.35 s after the
  restart the rejoining node answered `total_hits` 992,448 with `stats.shards` `{total: 5,
  responded: 5, failed: 0}` and `nodes.contacted: 2` — one peer's shards were not yet in its
  ring, so they were neither searched nor counted as failed. 0.2 s later every node answered
  9 of 9 shards and the full count. While the killed node was down, its peers did report it —
  `failed: 1` and a `not reachable` error — so the gap is the rejoining node's view, not the
  merge. Its persisted cluster snapshot already knows the shards to expect (12 shards on 3
  nodes); a search should count an expected owner's shards that are not yet reachable as
  failed, the way the merge already counts a known one that does not answer.
- **Single node.** HTTP binds when shard hydration completes, and a shard's phase-1 recovery
  commit runs after its hydration, on the writer thread — in one run 136 ms after the bind. A
  search in that window does not see the replayed tail: documents acknowledged before the crash,
  answered as absent, with nothing in the response to say recovery is still running. Either the
  shard reports itself as recovering in `stats` until its recovery commit lands, or that commit
  completes before the shard is registered for routing.

### OB26 — A restarted node waits on every expected peer before it leaves bootstrap

✅ **Done 2026-11-09** (step 5 of [the 0.3.10 order](../ROADMAP.md#the-order-of-the-remaining-work)). **Validated:** the
*peer down* phase passed on HEAD in two full `cluster.sh` runs (54 of 54 checks each, fresh
image), node1 and node2 holding each other's shards at once; on a 0.3.9 image built from
`3e36143` the same phase failed, each node holding only its own 4 shards after 8 s — the defect
as filed.

**What landed.** There is no bootstrap mode left to end. The push and pull of shard maps run on
every `PeerDiscovered` and every `RegisterLocalShards`, with any peer down; the stability push,
`bootstrap_complete` and `MarkBootstrapComplete` are gone. Without the gate, the DHT shard path
had no reader: nothing ever queried the `cameodb-shard-` records, and the `cameodb-node-` query ran
only from the bootstrap branch and the dead `TrackPushFailure`. Both record kinds, their publish,
the query, the two swarm events and their coordinator handlers went with it; the DHT keeps the
peer-id → node-UUID records it is still read for. No deadline was added: with the exchange
ungated nothing waits on one. `cluster.sh` gains a *peer down* phase: two of three nodes, the
third never started, must hold each other's shards within 8 s, under the first 10 s pull. What
[V6](../ROADMAP.md#v6--metadata-records-on-a-majority-of-voters) adds later is the readiness of its own quorum
records — when a quorum is reachable, at the first peer in a two-node mirror, or at a deadline —
not a gate on this exchange.

**The finding, as filed.** Read from the code 2026-10-15; reproduced in Docker 2026-10-18 at
`7696b4a` — the mode is real, and no client sees it. `bootstrap_complete` becomes true in
`evaluate_and_transition_state` only when no expected node is inactive (`coordinator.rs:510–513`) —
every node in the snapshot or the configuration, connected. Until then `PeerDiscovered` skips the
actor push and pull of shard maps (`:1388`) and so does `RegisterLocalShards` (`:789`), leaving the
node to the DHT records and the 10 s `SyncShardMaps` pull. A node restarted while any one peer is
down therefore never leaves that mode, and the event-driven exchange
[N15](../ROADMAP.md#n15--per-index-state-and-node-state-each-with-one-owner) intends does not run on it.
`MarkBootstrapComplete`, the override that would end the mode, is a struct with no handler and no
sender (dead surface, for [N12](../ROADMAP.md#n12--dead-surface-and-the-comments-that-no-longer-match)).

**Measured, three nodes, `cameodb.toml` listing all three:**

| Scenario | Leaves bootstrap | Shard maps | Data |
|---|---|---|---|
| Fresh cluster, node3 never started | Neither node | Each other's shards after 12.7 s and 14.8 s, from the 10 s pull. The DHT step fetched node metadata only. Instant once node3 joined (the stability push) | Not reachable: creating an index needs every configured node to answer the schema canvass (503, *only 2 of 3 cluster nodes are connected*) |
| node3 stopped, node2 restarted | node2 never (`Skipping actor-based shard exchange (discovery phase)`) | Whole at once: the snapshot restored them, and node1, never restarted, pushed and pulled 9 ms after Identify | Whole: node3's ids unavailable and reported (`failed: 1`), none misplaced or duplicated |
| Whole cluster restarted, node3 down | No node; no exchange runs | Whole at once, from the snapshot | Whole, as above |

So the snapshot carries the map across restarts, and any node that never restarted still pushes on
Identify. The only delay is the fresh cluster, where nothing can be written anyway. The fix is still
worth making because it deletes code and makes the exchange the one that actually runs, not because
a client is waiting on it.

The rule this should follow: bootstrap ends at the first peer connected, or on a deadline — a
peer that is down is the steady state the cluster has to serve in, not a phase before it. That
means the actor push and pull run on every `PeerDiscovered` and `RegisterLocalShards`; the
stability push in `evaluate_and_transition_state` then repeats what `PeerDiscovered` does and goes;
`MarkBootstrapComplete` goes. Roughly a day with a `cluster.sh` phase for the restart-with-a-peer-down
case. Today shard sets cannot change during a process's life, so pushing against a partial view
risks only what the 10 s pull already risks ([O3](../ROADMAP.md#o3--shard-maps-merge-on-a-version-not-on-recency)'s
narrow live case); it no longer has to wait for O3. Best done together with
[OB27](../ROADMAP.md#ob27--a-replaced-node-never-leaves-the-cluster), which touches the same count of expected nodes.

### OB28 — Two range shapes were dropped without a word or failed the search

✅ **Done 2026-10-21.** Found profiling a test index of legal acts for its descriptions, at `3815886`:

- **`field:[* TO *]` answered zero.** On four of its fields alike (`year` and `act_date` among them), with no
  `_discarded_clauses`. Tantivy's parser drops a range open at both ends as useless and reports
  nothing (`compute_logical_ast_lenient`, "there is no point emitting it"), so the search never
  learned a clause was gone: alone the query was emptied and answered 0 as if nothing matched, and
  `a AND year:[* TO *]` ran as `a`. `field:*` was already reported as a presence test.
- **A range on a json field was a 500.** `cells:["" TO *]` →
  `no shard could run this query against '<index>': tantivy error: An invalid argument was
  passed: 'RangeQuery on JSON is only supported for fast fields currently'`. The parser accepts the
  leaf; `RangeQuery::weight` refuses it on a shard, after the point where a clause can be dropped.
  CameoDB builds no json fast column, so every such range failed.

`PreparedQuery::parse` now always goes through the grammar's AST — `parse_query_lenient` is that
plus `compute_logical_ast_lenient`, so nothing else changes — and `screen_ranges` walks it before the
query is built. A range open at both ends is noted as a presence test; a range or comparison on a
json field without a fast column (`PreparedQuery::rangeless`, from the tantivy schema), or on a path
inside one, has its bounds opened so the parser drops it, and is noted naming the json field and the
value form. The notes come back from `parse` beside the parser's errors and join
`_discarded_clauses` at the three call sites — search, count and `validate_query` — so an emptied
query is refused with `400` as any is. Tests: `discarded_clauses_test.rs` (an unbounded range in a
conjunction, alone and as a count; ranges and a comparison on a json field, alone and beside another
clause) and an HTTP test that each shape is a `400` naming it and a one-sided range still answers.
The MCP syntax reference, guidance and the API reference's list of causes name both forms.

### OB29 — What verifying OB28 over MCP found

✅ **Done 2026-10-21.** `validate_query` on `cells.amount:>3 AND year:[* TO *]` reported both OB28
notes, a third — "clause was dropped: Invalid query: Only excluding terms given" — and
`cells.amount` as an unknown field. Each led further than its symptom:

- **The extra note was a match-all.** Tantivy leaves a group whose every clause it dropped empty,
  and `all_negative` counts an empty group as exclusions only: it reports `AllButQueryForbidden` and
  `make_non_negative` adds match-all. So `nosuch:x AND title:*` reported its two dropped clauses and
  ran as `*`, every document — `nothing_survived` checked for `EmptyQuery` alone. Now
  `match_all_substituted` reads the error beside another dropped clause as that substitution: the
  query is emptied, both search paths run `EmptyQuery` for it, and the note is not reported. Alone,
  the error is a query of exclusions only (`-tag:archived`), served as before. `screen_ranges`
  (now `screen_clauses`) also takes a dropped leaf out of the AST instead of opening its bounds for
  the parser to discard, so its own drops never reach that check.
- **A json path matched nothing, unreported.** A json field is written as the text of its value
  (`add_text` on the root), so no path holds a term: `cells.unit:kn` parsed, ran and answered 0 —
  the silent zero OB28 removed for ranges. `screen_clauses` now drops every leaf on a path inside a
  json field (value, phrase, set or range) with a note naming `field:value`.
  `unresolvable_fields_test` had listed `meta.source:api` among valid queries without checking a
  hit; it now asserts the path is reported and `meta:api` matches.
- **`unknown_fields`.** `analyze_query` gives a path inside a json field the json hint instead of
  an unknown-field entry and a "did you mean".

Tests: `discarded_clauses_test.rs` (a conjunction dropped whole reports only its clauses and
matches nothing; exclusions alone still run; every clause shape on a json path), the corrected
`unresolvable_fields_test.rs`, a `diagnostics.rs` unit test, and the HTTP range test extended to a
value on a path. The syntax reference, guidance and API reference say a path is dropped whatever the
clause. Native json — paths, typed values and fast columns, which tantivy has — would make these
clauses work rather than report them; that is a design decision of its own, not part of this fix.

### OB30 — Two processes can open one data directory

✅ **Done 2026-11-05.** Built 2026-11-04; found 2026-11-03. The native Windows run is recorded
with the 0.3.9 release (RELEASE-CHECKLIST.md, v0.3.9).

*Status.* `data_lock.rs` claims every directory of `storage.data_paths` right after the config is
validated — before `node_identity.json`, any store or `metadata.redb` — and the owner record gains
the node's name and id once its identity is read. `compact` claims the directories that exist;
`cameodb unlock` is in. The OS lock is `File::try_lock`; a filesystem that refuses locks (some NFS)
is warned about and claimed by the owner record alone. The record is created with `create_new`, so
of two processes on either side of a boundary only one writes it. Verified with OrbStack on macOS
against an image built from the change: a native node on a container's bind-mounted directory is
refused naming the container (the OS lock did not cross; the record did), a container on a native
node's directory is refused, a clean `docker stop` removes the record, and a container killed and
restarted under the same host name takes it over. Tests: `data_lock.rs` unit tests,
`tests/data_dir_lock.rs`. **Windows, native:** `scripts/validate/windows.ps1`, part of
`scripts/build/windows-release.ps1`, passed on HPENVY at 0.3.9 (`3e36143`, 2026-11-05), checking a second node, `compact` and `unlock` refused, a
Ctrl+C stop, a killed node's record, and another host's record. **Decided 2026-11-04: Docker
Desktop on Windows is not checked.** Windows users run the node natively (the MSI), WSL2 is not a
supported way to run it, and the mechanism — the owner record where the OS lock does not cross —
is the one verified with OrbStack on macOS. The script's optional `-DockerImage` checks stay for
anyone who wants them.


*What happened.* A node ran in a container with its data directory bind-mounted from the host. During
the day, the data was damaged: at the container's start its `metadata.redb` read cleanly, and the
next start after its clean shutdown panicked on it ([OB31](#ob31--a-damaged-metadataredb-panics-the-node)).
redb's `check_integrity` on a copy said *"Primary is corrupted despite 2-phase commit"*: the page the
user tables' root points to held redb's own system tree (`allocator_state`, `data_pages_allocated`, …)
and both commit slots point at that page, so there is no consistent commit to roll back to. A single
writer cannot do this — its allocator knows which pages are live. Two writers with separate views of
the file can. The shard's `store.redb` (10 GB) checked clean.

*Reproduced* on a clone of the directory: the same image in a container, then a native node on the
same directory. **Both opened `store.redb` and `metadata.redb`, and the native node came up healthy.**

*Why nothing stopped it.*

- redb locks its file with `fcntl` range locks (`LockFileEx` on Windows). Those work between processes
  of one kernel. A Linux container on macOS or Windows (Docker Desktop, OrbStack) runs in a VM and
  reaches the host's files through a file-sharing layer that does not carry the lock; WSL2 on `/mnt/c`
  is the same, and NFS depends on its configuration.
- The node opens every shard's store and `metadata.redb` **before** it binds its port. A second node
  started while the first holds the port fails on the bind — after it has opened, and possibly
  committed to, both. Nothing on the terminal says data was touched.
- `cameodb compact` relies on the same lock: its help says a running node is not a hazard because
  redb locks its files. Across that boundary it is.

**Change.**

1. **A data-directory lock, taken before anything in the directory is read** — before
   `node_identity.json`, before any store — for every directory in `storage.data_paths`. Two files:
   - `cameodb.lock`, held with an exclusive OS lock for the life of the process: `File::try_lock`,
     `flock` on Unix and `LockFileEx` on Windows. Released by the OS when the process ends, however it
     ends.
   - `cameodb.owner`, written once the lock is held: node id, host name, process id, start time,
     version. Removed on a clean shutdown. A separate file because a `LockFileEx` lock is mandatory: on
     Windows another process could not read the owner from the locked file itself.
2. **What startup decides:**
   - The OS lock is held by someone → refuse, naming the owner from `cameodb.owner`: another process on
     this machine.
   - The lock is free and there is no owner file → take it.
   - The owner file names **this host** → its process is gone (its OS lock would have stopped us) →
     take over, logging the stale record.
   - The owner file names **another host** — a container's host name is its own, so a container and its
     host are two hosts → refuse: the OS lock cannot see that process. The message names its host,
     process and start time, and says how to proceed: stop it, or `cameodb unlock <data path>` once it
     is known not to be running.
   - No timer and no heartbeat. A container restarted keeps its host name and takes over its own record;
     one *re-created* after a crash has a new name and is refused until `unlock` — the price of that
     case, paid only after an unclean exit.
3. **Offline commands take the same lock**: `cameodb compact`, and anything else that opens a data
   directory; `compact`'s help stops promising redb's lock.
4. **`cameodb unlock <data path>`**: removes a stale `cameodb.owner` after showing it; refuses while the
   OS lock is held on this machine.

**Windows.** The same design holds, with these points:

- Between native Windows processes on a local disk, redb's `LockFileEx` already refuses a second
  node; the gap is the same as elsewhere — Docker Desktop bind mounts from a Windows drive into a Linux
  container, and WSL2 processes on `/mnt/c`, whose Linux locks never reach Windows.
- `File::try_lock` maps to `LockFileEx` — mandatory, which is why the owner record is a separate file.
- The host name is `COMPUTERNAME` (`gethostname` on Unix). The MSI's service writes both files in its
  own data directory under `C:\ProgramData\CameoDB`, which it already owns.
- On an SMB share the server enforces `LockFileEx` across clients, so the OS lock holds there too.
- Verified on Windows itself before this is closed: native processes, by the script above. A
  Docker Desktop container against a native node is not (decided 2026-11-04, see Status).

**Tests.** A second process on the same directory is refused, naming the first. An owner record naming
another host is refused; one naming this host with no lock held is taken over. A clean shutdown removes
the record; a killed process leaves it, and the next start on the same host takes over. `compact` is
refused while a node holds the directory. `unlock` refuses while the lock is held. Every directory of
`data_paths` is locked, not only the first.

**Docs.** `docs/DEPLOYMENT.md`: one process per data directory, containers and bind mounts, `unlock`;
`docs/CONFIGURATION.md` under `storage.data_paths`; `CHANGELOG.md`.

### OB31 — A damaged `metadata.redb` panics the node

✅ **Done 2026-11-04.** Found 2026-11-03, with [OB30](#ob30--two-processes-can-open-one-data-directory)
as its cause: a node's `metadata.redb` was left with its user tables' root pointing at a page that
held redb's own system tree, and both commit slots sharing it. The release build panicked inside
redb loading the ring snapshot (`slice index starts at 60 but ends at 3`, `btree_base.rs`), the
debug build earlier in redb's own allocator assertion while the file opened, and around both
`ClusterStateStore::new` and `load_persisted_cluster` were called with `expect`.

- **Checked before it is read.** `ClusterStateStore::open_for_startup` opens the file, runs
  `check_integrity`, and only then loads it. Measured on three files of 0.8–3 MB: 6–7 ms for the
  check, 11–13 ms for the whole open (release build, macOS). Shard stores are not checked this way
  (78 s for a 10 GB store).
- **Damage, and what is not.** A `Corrupted` error from the open or the check, an error loading a
  file that passed the check other than I/O, and a panic anywhere in the open, check or load are
  damage. An I/O error, a file held by another process or one needing a format upgrade stop the
  node with that error and leave the file alone. The panic is caught with its report silenced on
  the opening thread only — the hook is wrapped, not replaced, so a panic on any other thread is
  reported as before — and its message goes into the log line instead of reading as a crash.
- **Single node:** renamed `metadata.redb.damaged-<UTC timestamp>`, an error naming both files —
  error, not warning, because a node logs errors only by default, the Docker image included — and
  a new file, rebuilt from the shards at that start. **Cluster member:** refuses, naming the
  file, what it holds and the remedy, and leaves it in place. The message says to restore the file
  or rebuild the node, not to move it aside and let the node relearn its ring from its peers:
  whether a member rebuilds correctly that way has not been verified.
- **No `expect` on that path**; a refusal is logged and exits non-zero.
- **A missing table and a damaged one are told apart.** The loaders treated any error opening a
  table as the table not existing yet, and any error reading the cluster config as a format change
  — both now only for `TableDoesNotExist` and a JSON error; anything else is returned.

What a refused member's file looks like afterwards: its pages are unchanged, but redb marks a file
it opened for writing as needing recovery and clears the mark only on a clean close, which a failed
check does not reach — so the header's flag byte differs.

Tests: unit tests in `cluster_state.rs` (an intact file loads in both modes; a new directory starts
fresh; the 2026-11-03 damage, reproduced by overwriting every page holding the table names with the
system tree's page, is set aside on a single node and refused on a member; a file of noise after its
header is damage; a directory where the file should be is an error and is left alone), run in debug
and release builds since they fail in different places; `tests/damaged_metadata.rs` end to end —
30 documents written, a clean SIGTERM stop, the damage, a clustered start refused with the file's
pages unchanged, a single-node start setting it aside and serving all 30, and a third start reading
the rebuilt file cleanly. Docs: `docs/DEPLOYMENT.md` "When `metadata.redb` is damaged";
`CHANGELOG.md`.

### OB32 — A damaged index file stops the recovery of its neighbours

✅ **Done 2026-12-23, for 0.4.0.** Found the same day, by damaging one index's `store.redb` in four
ways on a node of two indexes and four shards. Since
[F13](#f13--one-redb-file-per-index-in-the-indexs-directory) each index has a file of its own, so
the damage should have been that index's alone. It was not:

- **The other indexes' last writes stayed out of searches.** redb panics on some pages it cannot
  read (`entered unreachable code`, `btree.rs`). The threads that look for unfinished writes at
  start were joined by their scope, which raises such a panic again, so one bad file ended the
  recovery of every index on the shard.
- **Whether the damaged index answered was chance.** A node reads an index's schema from one shard,
  the first of a map whose order differs at each start. If that was the damaged one every search
  failed with `500`; if not, they were answered in part.
- **Health stayed `green`** in three of the four, and the count it makes in the background failed
  each time, so a probe waited out its 5 s.
- Writes to the shard answered a masked `500`, with an `ERROR` line each.

**One place that knows.** `HybridStore::on_index_file` (`crates/storage/src/damage.rs`) runs what
uses an index's file, and turns both an error of redb's that means damage and a panic inside redb
into `StoreError::DamagedIndex`. The first time, it logs the file, the reason and the remedy, and
remembers the index until it is deleted or the node restarts. From then on the index takes no
writes, since writing to a broken tree can break more of it; reads are still tried, since whole
pages still answer.

- A schema is read from the next shard where the first cannot give it, and so are the records a
  node sends its peers.
- `503` and `index '<name>' is damaged` for what cannot be done, with `Retry-After: 60` and no log
  line per request. A search is refused only when no shard can answer.
- Health is `yellow`, and names in `damaged_indexes` the indexes the key reaches. Not `red`:
  every other index is served, and recycling the node would put nothing right.
- `DELETE …?delete_schema=true` works, on an index damaged on every shard too. A clear is refused:
  the schema it would keep is in the file.
- A node with a damaged index is not taken for an empty one by the coordinator.

**Decided against.** *Setting the file aside*, as is done for `metadata.redb`: that file is rebuilt
from the shards, and this one holds the only copy of its documents, so the index would answer with
documents missing and nothing to say so. *Checking every file at start*: 78 s for a 10 GB store
(measured for OB31), so damage is found when it is read, and health reports what has been met.

**Tests.** `crates/storage/tests/damaged_index_test.rs`, five kinds of damage: the neighbours
recover, the index is named and remembered, a read that finds damage stops the writes, and the
index is deleted and made again. `crates/server/tests/damaged_index.rs`, on a running node: health,
whole, partial and refused searches, writes, a clear and a delete; a directory restored from a
backup is whole again; a key reads the names of its own indexes only.

### OB33 — A batch stored in part answered as one stored whole

✅ **Done 2026-12-23, for 0.4.0.** Found the same day, asking whether a client learns of the
documents a bulk write did not store. It does: on a three-node cluster with one node frozen, then
stopped, 540 documents went through another node by `_bulk` and by the stream. All 421 reported
written were stored, and all 119 reported failed were not, each named with its reason. But the
answer was a `200`, and what reads only the code missed it, our own tools among them: `cameodb-bench`
counted the whole batch, and `data load` and `examples/loader.py` exited `0`. `_bulk` had no
`status`, and the API reference called it "a single atomic operation".

- **`207` when any document was not applied**, on `_bulk`, `document/stream` and `_bulk/delete`,
  with `status` `ok`, `partial` or `failed` in the body. One function answers for all three
  (`batch_answer`, `http_server/write.rs`).
- `data load` and the example loaders report everything, then exit with an error.
- The benchmark counts the documents written and says how many were not; it does not start on seed
  documents that are not all stored.
- The cluster suite's frozen-node phase checks every bulk answer: each document stored or named,
  under the right code.

**Decided.** *`207` and not `200` with a field in the body*, which is what was being missed. *Not a
`4xx` or `5xx`*: documents were stored; most clients drop the body of an error, which holds the
reasons, and many send a `503` again whole. *`207` also when nothing was stored*: otherwise the code
would depend on how a load is cut into batches, and a loader would stop at a batch that happened to
hold only bad rows. A `4xx` or `5xx` stays a refusal of the request.

**Left as it was.** `POST /api/{index}/delete` answers `200` with `complete: false` for a delete its
budget cut short: it is continued by the same request, not mended document by document.

### OB34 — A cluster search did not count the shards it missed

✅ **Done 2026-12-23, for 0.4.0.** Found the same day, checking the built-in Studio on a cluster of
two nodes with two shards each. Healthy, a search reported 3 shards of 4: the node asked counted
itself as one. With the other node down it reported 1 shard, failed. And with one damaged index file
on a node that was up, it returned 32 of 40 documents with `failed: 0` and no `errors`, though that
node's own health named the damage. The merge read only `responded` from each node's answer and
dropped its `failed` and its `errors`. An MCP agent, which is sent `errors` and not the counts, was
told nothing at all.

- **One account, `Coverage` (`node/router.rs`), for both merge paths.** It adds up `total`,
  `responded`, `failed` and `errors` from each node's own answer, a peer's reasons under its id.
  The path without streaming never returned `errors`.
- **A node that did not answer counts by its shards**, which the coordinator now sends with each
  peer (`KnownPeer.shards`, from the shard map), and is named in `stats.nodes.failed`, as a delete by
  query already did. Shards not known yet count as one, so `failed` is never `0` over a partial answer.
- **This node's own failure is counted.** It was an empty block, with nothing said.
- **Nodes past `broadcast_fanout_limit` (16) are accounted for**: named by searches and deletes by
  query, and counted in a listing's `nodes_failed`. They were left out of the request and of the answer.
- **MCP `search_across_indexes`** names in `errors` an index that was read in part.
- **An index's settings are read past a damaged shard**, which [OB32](#ob32--a-damaged-index-file-stops-the-recovery-of-its-neighbours)
  had done for searches and writes: `GET /_config` was a `503` when that shard was asked first.

**Left as it was.** When no node could answer, for a reason other than a refusal, the answer is still
a `200`, with `responded: 0` and the reasons in `errors`.

**Tests.** `crates/server/tests/cluster_coverage.rs`, two nodes, with streaming and without: whole,
one damaged file, one node stopped. Unit tests for the account and for the peers' shard counts;
`damaged_index.rs` covers the search across indexes.

### F13 — One redb file per index, in the index's directory

✅ **Done 2026-12-22.** Planned 2026-12-08; for 0.4.0, ahead of [V2](../ROADMAP.md#v2--document-versions-and-delete-markers)
(in a later 0.4.x since 2026-12-22), decided 2026-12-14 with the five questions below. The layout
was built on 2026-12-14, reviewed and corrected up to 2026-12-22, and the cache budget built that day.

**Built 2026-12-14:** the layout (no `indices/` level, shard-level names starting with `_`, the
name rule in the storage crate), `_registry.redb` with its drop markers, a drop as a marker then
the directory deleted (finished at the next start if stopped between), the index's file owned by
its `IndexState`, opened with the index and closed on eviction, boot's partition step opening
every file read-only in parallel under the replay semaphore and closing those with no tail
(reads over closed indexes — schemas, counts, listings — open them read-only too: a read-write
open writes and flushes the header on open and close, which the cluster suite showed as
timeouts at about 4,000 indexes a shard), the in-place
upgrade of a 0.3 shard on start and as `cameodb migrate`, `cameodb compact` enumerating the
per-index files and the registry, the index size read from the file, and the docs (ARCHITECTURE,
DEPLOYMENT, the upgrade note). Tests: `crates/storage/tests/shard_layout_test.rs`, all of the list
below up to the cache budget. Built the same day after it: `cameodb compact --index <NAME>`;
the upgrade moving the largest index's file instead of copying every index (question 3, decided
on its measurement); the node's schema records and every row of a shard 0.3.9 wrote compared
across the upgrade (`compat_fixture_test.rs`). Built 2026-12-22: the cache budget, measured first, with what was built and what was changed from
the design under *Measured and built* below.

Feasibility measured 2026-10-16 on redb 4.4; the figures below are from that run.

**Before F13** (0.3). A shard is `shard-<uuid>/` holding one `store.redb` for every index, plus
`indices/<index>/` with that index's Tantivy files. `store.redb` holds `data_<index>` and
`wal_<index>` for each index, and three shared tables keyed by index name: `schema`,
`_recovery_meta` and `_doc_dict` (X1). `HybridStore` opens it as one `kv: Database`
(`store.rs:385`), and everything that sizes, repairs, compacts or drops data works on the whole
file:

- **Dropping an index** deletes its tables (`delete_index_data`, `store.rs:2878`), but the pages
  stay in the file until an offline `cameodb compact`, which covers every index in the shard (F11).
- **An index's size** comes from its tables scaled by a correction factor taken from the size of
  the whole file (`search.rs:2559`).
- **A repair after a crash** (E6) walks every index's pages before any of them opens.
- **A durable commit**, with `wal_sync = false`, also flushes the commits of neighbouring indexes,
  which share the file.

**The change.** Each index's redb data lives in its own file, under the index's directory, in
each shard, and the index's directory sits in the shard's directory itself, with no `indices/`
level between them (question 5):

```
<data>/                   metadata.redb, node_identity.json, cameodb.lock — unchanged
  shard-<uuid>/
    _registry.redb        index names, and the drop markers
    <index>/
      store.redb          data, wal, schema, recovery checkpoint, document dictionary
      <Tantivy files>
```

- **A shard-level name starts with `_`**: the registry, and any temporary or migration
  directory the shard keeps. An index name must start with a letter or a digit, so the two can
  never meet, while `registry.redb`, `store.redb.old` or `indices` are all valid index names.
- **The storage crate checks the index-name rule itself**, not only a single path component as
  `resolve_index_dir` does today: the whole rule `validate_index_name` applies at the HTTP
  boundary (a letter or digit first; letters, digits, `_`, `-`, `.`; no `..`; at most 255
  bytes). Inside `indices/`, a name that reached storage without that check could only make a
  directory; beside the registry, `_registry.redb` would replace it. Names arrive from peers and
  from the command-line tools too, so the storage crate is where the rule has to hold.

- **Within one index's file**, `data` and `wal` keep their roles. The schema row, the recovery
  checkpoint and the dictionary move into the same file, so all of an index's state commits
  together, as it does today. No CameoDB transaction spans two indexes, so nothing that is
  atomic now stops being atomic. **The file keeps today's table names and keys**: `data_<index>`,
  `wal_<index>`, and `schema`, `_recovery_meta` and `_doc_dict` keyed by the index name. So
  today's shard file that holds a single index is already a valid per-index file and can be
  moved, not copied (see the upgrade below), and the code that names tables stays as it is.
- **`_registry.redb`, one per shard,** lists the indexes the shard holds, and records a dropped
  index's marker: the role the `Dropped` schema row has today.
- **Dropping an index takes two steps:** the drop marker is written durably to the registry, then
  the directory is deleted. A start that finds a marker for a directory still on disk finishes
  the delete. Measured: 0.4 ms for the delete, against a table drop plus a `compact` of the whole
  shard today.
- **Tantivy shares the directory safely:** its garbage collection deletes only files it listed in
  `.managed.json` itself, so a `store.redb` beside the segments is left alone. **Decided
  2026-12-14:** the file sits beside the segments, and Tantivy does not move into a
  subdirectory; the upgrade renames each index's directory, and moves no file inside it.

**What it costs**, measured 2026-10-16 with CameoDB's commit pattern on 16 indexes:

- **Memory and disk:** about 0.07 MB per open file, and 1 MB minimum on disk per index per shard.
- **Opening:** 3.5 ms per file.
- **Writes:** with `wal_sync = true`, 1% slower; with `wal_sync = false`, 12% faster, because a
  durable commit no longer flushes the neighbouring indexes.

**Needed with it.**

- **The redb cache budget.** `calculate_cache_size` gives every file at least 32 MB
  (`store.rs:478`). Kept per index file, 50 indexes on 4 shards would need 6.4 GB of minimum
  cache. Replaced by one budget for the node, divided across the open index files: see
  *The redb cache budget* below.
- **Lazy opening.** An index's file opens with its writer or reader and closes when M1's LRU
  evicts the index. Boot's partition step (ARCHITECTURE "Recovery") reads every index's WAL tail
  in one read transaction per shard today. One file per index makes that a file opened per
  index, about 14 s at 1,000 indexes on 4 shards one at a time; boot opens them in parallel
  (question 1), and closes those with no tail to replay.
- **Upgrading a node in place.** A node with the old layout moves each shard's index
  directories up and splits its `store.redb` into per-index files once, offline, before the
  shard opens. The directories go first: `indices/` is renamed to `_migrating/`, then each
  `_migrating/<index>` to `<index>`, each one atomic rename in the shard's directory, and
  `_migrating/` is removed once empty. Renaming `indices/` first is what lets an index named
  `indices` move up without meeting the directory it came from. Then the split, by what the file
  holds:
  - **The index with the most rows keeps the file:** it is renamed to `<index>/store.redb`.
    Both paths are in the shard's directory, so it is one atomic rename on the same file
    system, whatever the file's size. The `Dropped` schema rows of earlier indexes move to the
    registry first. A rename that would cross file systems (`<index>` mounted elsewhere) falls
    back to a copy.
  - **Every other index is copied** into a new file of its own, each table's row count checked,
    the copy renamed into place once complete. Then one transaction deletes from the original
    everything not the kept index's — the copied indexes' tables and rows, the drop markers,
    tables of no index — before the rename. A shard of one index is the rename alone.
  - **No live index:** the drop markers move to the registry, and the file is removed.

  The migration can run again after a crash: `indices/` or `_migrating/` still in the shard's
  directory means the moves did not finish, an old-layout `store.redb` there means the split did
  not, and an index already moved, or whose new file is complete, is skipped.
  This replaces V2's "a single node upgrades in place with no migration": the layout is the
  0.4.0 storage change, and V2's rows stay compatible inside it.
- **The tools follow the layout:** `cameodb compact` (one index or all), its `--rewrite`, F11's
  reclaim, the open-time check, `quick_repair` (E6), the data-directory lock (OB30, unchanged),
  and the index size read from the file itself, with no correction factor.
- **The docs:** ARCHITECTURE's directory tree and boot sequence, DEPLOYMENT's compact and
  repair sections, and the release's upgrade note.

**The redb cache budget** (designed 2026-12-08; the
constants are set by the measurements below).

What redb does with its cache shapes the design (redb 4.6, `cached_file.rs`):

- **The cache is a limit, not an allocation.** It fills as pages are read, and its size is
  fixed when the file opens. A file's grant is therefore the most its cache can grow to, not
  memory spent when it opens.
- **Up to half of it is the write buffer.** With `wal_sync = false`, commits not yet flushed
  keep their pages there. A small cache on an index taking a bulk load pushes pages to disk in
  the middle of a transaction, so an index being written needs room even while it is small.
- **A page not in the cache is read with `pread`**, not through mmap, and is usually in the OS
  page cache, a few µs away. A large redb cache mostly holds the same pages twice, taking room
  from the page cache that Tantivy's mmap depends on. That is the case for sizes that grow more
  slowly than the file.
- **The number of open index files is bounded.** `max_open_indexes = 0` does not mean no cap:
  `effective_max_open_indexes` derives one for the whole node, the memory limit ÷
  `indexer_memory_min_mb`, clamped to 8–256 (`config.rs:913`). M1's LRU keeps the open set to
  the recently used indexes.

The design:

- **Pool.** B = `total_memory_limit_mb` × `memory_pressure_threshold_percent` ÷ 4: the share
  redb's caches get today, held as one pool for the node instead of a share per shard.
- **Base.** base = B ÷ N, where N is `effective_max_open_indexes`. It is a share that always
  fits. With the derived cap, base is the same at any memory limit: 12.8 MB at the defaults.
- **Target for one index's file**, from its size s: t = clamp(√(s × base), floor, 256 MB), where
  floor = max(1 MB, base ÷ 4), and 256 MB is today's largest tier.
- **A new index** is granted `base`, smaller than today's 32 MB. It is created by a write, so
  its write buffer needs that room from the first batch.
- **Opening a file** takes min(t, what the pool has free). If less than the floor is free, M1's
  eviction closes the least recently used idle index first. Closing a file returns its grant to
  the pool.
- **Resizing** a file means closing and reopening it: 3.5 ms, and its cache starts empty. So it
  happens only when the target and the grant differ by 2× or more, on two events: a commit that
  changes the file's size enough, and a grant returned to the pool while another file holds less
  than its target. Nothing runs on a timer.

| | 2048 MB node (default) | 4096 MB node (example config) |
|---|---|---|
| Pool B | 409 MB | 819 MB |
| Open index files N (derived) | 32 | 64 |
| base = B ÷ N | 12.8 MB | 12.8 MB |
| Target, 1 MB file | 3.6 MB | 3.6 MB |
| Target, 100 MB file | 36 MB | 36 MB |
| Target, 1 GB file | 114 MB | 114 MB |
| Target, 10 GB file | 256 MB (capped) | 256 MB (capped) |

**Measured and built, 2026-12-22.** One shard, one index, documents of 2 KB, on Linux (container,
8 CPUs, 4 KB pages), the page cache warm; B ÷ N at the defaults is 12.8 MB, and 102 MB is what
0.3.11 gave a shard's one file there.

| | 1–4 MB | 12.8 MB | 32 MB | 102 MB | 256 MB |
|---|---|---|---|---|---|
| New index, body indexed, `wal_sync` on, docs/s | 19,700–20,200 | 21,000 | 21,500 | 21,800 | |
| New index, body indexed, `wal_sync` off, docs/s | 36,200–37,600 | 38,200 | 40,600 | 45,000 | |
| Into 1 GB, `wal_sync` on, docs/s | 9,000 | 8,900 | 9,400 | 9,400 | |
| Into 1 GB, `wal_sync` off, docs/s | 28,900 | 28,600 | 30,600 | 32,300 | |
| Fetch of 10, 1 GB, 1 reader, any document, p50 µs | 25 | 27 | 26 | 25 | |
| Fetch of 10, 1 GB, 8 readers, hot documents, pages/s | 86,000 | 118,000 | 225,000 | 290,000 | |
| Fetch of 10, 8 GB, 8 readers, any document, pages/s | | 46,000 | | 66,000 | 79,000 |

- **√ over equal shares:** equal shares cost a node with one large index 3–6% of its bulk load with
  `wal_sync` on, about 15% with it off, and up to 60% of its fetch throughput at eight readers.
  With the page cache cold (8 GB, macOS) the cache made no difference: 1.32–1.33 ms a page of ten
  from 4 to 256 MB. Bulk loads into the 8 GB index varied too much to read.
- **Memory** follows the pool: 32 indexes open on four shards, every cache filled, held 430 MB
  against a pool of 410 MB, and 40 MB against one of 32 MB.
- **On macOS** a load into an existing index with `wal_sync` off ran at half speed at some sizes
  and not others (12.8 and 16 MB on a cloned file, 32 MB too on a copied one), reading from disk
  as it wrote. Linux showed none of it, so no constant follows it.

Changed from the design above:

- **The pool is the shard's**, B ÷ shards: an index's documents are on every shard, so a pool across
  shards would share the same way and need a lock between them.
- **No eviction for room.** Every grant leaves the floor free for each file the shard can still
  open, so a file always finds its floor and the grants never pass the pool. One file gets half the
  pool at most, so the first large index opened leaves room for a second.
- **Every small file is granted `base`** while the pool has it, not only a new one: an index's
  schema is stored before its first document, so its file is never new when the documents come. Sized
  by √ alone it started at the floor, grew only at its first commit, and loaded 5–11% slower.
- **Only growth.** A cache larger than its file is not filled, so a smaller one gains nothing. A
  file is reopened at 2× its grant, which is 4× its data: after a commit, or at a fetch once
  another file has given its grant back, and only while nobody is using it. What `wal_sync = false`
  left in redb's buffer is flushed first. An index under fetches that never pause keeps its size
  until they do.
- **No setting of its own:** B stays a share of `limits.total_memory_limit_mb`, the node's one
  memory limit (the user's choice, 2026-12-22).

Considered and not taken:

- **Shares proportional to file size.** One large index that nobody queries would take most of
  the pool, and small busy indexes would get almost none. The total also changes whenever any
  index opens, so every file would have to resize.
- **An equal B ÷ N for every file.** Simple, and the only waste is cache headroom that small
  files never fill. It is the fallback if √ does not measure better, but it starves the large
  file.
- **Weighting by access frequency.** M1's LRU already keeps the open set to the active set. It
  is added only if measurement shows size alone misallocates. Partitioning by hit rate would
  need redb's `cache_metrics` feature.
- **One cache shared by every file.** redb has none, and it would be a large change to redb.

Later improvements:

- **Resizing an open file's cache, upstream in redb.** `max_cache_size` is a plain `usize`, and
  the read and write paths already check the limit on every insert. Making it atomic with a
  setter is a small PR, and would remove the close and reopen.
- **Charging the pool min(grant, file size)**, since a cache never holds more than its file. The
  pool would then be debited at commit as files grow. This gives small files generous limits at
  no cost, at the price of more bookkeeping.

**Measurements** that set the constants, on per-index files with the existing bench:

1. **Bulk-load throughput at caches of 1, 2, 4, 8, 16 and 32 MB**, with `wal_sync` on and off.
   This sets `base` for a new index, and the floor. On the Mac, durable writes are limited by
   flushes, so the `wal_sync = false` runs are the ones that inform this.
2. **The latency of reading documents back for search results** at 10 MB, 1 GB and 10 GB
   indexes, with the OS page cache warm and cold. This decides between √ and equal shares.
3. **Resident memory with N indexes open on 4 shards**, against B.

**Where it sits in the order.**

- **[N15](../ROADMAP.md#n15--per-index-state-and-node-state-each-with-one-owner)'s storage half goes
  first, or with it** — done 2026-12-13. The one `IndexState` that replaced `HybridStore`'s
  maps becomes the owner of the index's `Database`, so per-index state is reworked once.
- **[V2](../ROADMAP.md#v2--document-versions-and-delete-markers) follows,** and creates `tomb_<index>` in
  the index's file. This way there is one storage migration, not two.
- **[V3](../ROADMAP.md#v3--the-wal-kept-until-replicas-confirm-it-and-the-change-stream):** a WAL kept for
  replicas grows only its own index's file.
- **[V4](../ROADMAP.md#v4--the-copy-operation-one-index-from-one-node-to-another-with-catch-up),
  [V10](../ROADMAP.md#v10--move-drain-and-rebalance), [V11](../ROADMAP.md#v11--online-reindex-and-index-aliases),
  [V12](../ROADMAP.md#v12--splitting-a-shard):** a copy, shadow index or split target is written into a file
  of its own, and the old copy is dropped as a directory.
- **Replication stays logical** (V's decision 1), for the reasons that do not depend on the
  layout: redb cannot copy a live file, Tantivy deletes the files a merge retires, and both
  formats are tied to the build.

**Questions, decided 2026-12-14:**

1. **Boot opens every file, in parallel.** Each shard's partition step opens every index's file,
   bounded by the replay semaphore, reads its WAL tail, and keeps open only those it replays.
   Considered and not taken: a "has a WAL tail" flag per index in the registry, set durably
   before the first WAL entry after a checkpoint, so that boot opens only flagged files. It
   would put a durable registry write on the write path once per index per commit cycle, and a
   second file whose state must agree with the index's own; boot time is the cheaper cost.
   Revisited only if a measured boot at a site's index count says otherwise.
2. **The split runs automatically** on the first start of the new build, one shard at a time,
   logged and on the console as E6's repair is, and as `cameodb migrate` for an operator who
   wants it done before the upgrade.
3. **Several indexes, one of them large: the largest is moved, the others copied.** Decided
   first as every index copied, then changed on its measurement (2026-12-14, one large index
   and four small in one shard, page cache warm): copying took 6.1 s at 1.4 GB, 106 s at 5.6 GB
   and 126 s at 11 GB, with twice the disk at its peak; moving the largest took 0.26 s at
   5.6 GB with no disk beyond the small copies. 84 of the 106 s were the compaction of the
   copy, which gave back 14 MB: what it trimmed was the tail redb leaves when it doubles a file,
   sparse on Linux and macOS. Copies are no longer compacted, and copy at about 280 MB/s. The
   cost taken: the space the copied indexes held stays in the moved file as free pages, reused
   by its index's writes, until `cameodb compact --index`. On Windows a copy's doubled tail is
   real disk until then, as in any file the node grows.
4. **Where the file sits:** beside the Tantivy segments, as above.
5. **No `indices/` level:** an index's directory sits in the shard's directory, with
   shard-level names starting with `_` and the name rule checked in the storage crate, as above.
   Decided now because F13's migration already rewrites every shard's layout; done later, it
   would be a second migration. What it gains is a flatter tree — `du -sh shard-*/<index>` —
   and eight characters of every path; Rust's file calls on Windows already take paths past 260
   characters, so the length matters for outside tools only. Considered and not taken: index
   directories directly under `<data>`, a shard inside each (`<data>/<index>/shard-<uuid>/`).
   The shard is the unit placed on one of several data paths, owned by a node, moved by V10,
   split by V12, and holding the registry; index-first would scatter it over every index's
   directory, and index names would meet `metadata.redb`, `node_identity.json` and
   `cameodb.lock` in the data root.

**Tests.**

- A drop interrupted between the registry marker and the directory delete is finished at the
  next start.
- A split of an old-layout shard keeps every index's rows, schema, checkpoint and dictionary, and
  the node's schema records are unchanged; on a shard 0.3.9 wrote, every row of every table.
- Of several indexes, the one with the most rows keeps the shard's file (its inode), the others
  are copied, and no file holds another index's tables or rows.
- A shard holding one live index is split by a rename (the file's inode is unchanged), and its
  drop markers are in the registry.
- An old-layout shard holding indexes named `indices`, `store.redb` and `registry.redb` comes
  up with each in its own directory and the shard's registry intact.
- The storage crate refuses an index name the HTTP rule refuses, `_registry.redb` among them.
- A split interrupted at each step completes on the next start, after the copies and after the
  original's cleanup included.
- An evicted index closes its file, and reopens it on the next search.
- A crash with a WAL tail in one index replays that index alone, and boot leaves no other
  index's file open.
- Boot's scan, a listing, schema reads and counts of closed indexes leave their files byte for
  byte as they were (read-only opens).
- The grants of the open files never add up to more than B, with N indexes open and more being
  opened.
- A file whose target reaches 2× its grant is reopened at the new size on its next commit or freed
  grant, not on a timer, and not while a read holds it; reads and writes going on meanwhile neither
  fail nor lose a document.
- Every file finds at least its floor free, whatever opened before it.
- `cameodb compact` works on one index's file without touching the others.

### F9 — Commit on a clock, not a count

✅ **Done 2026-09-26.** Found by the same pre-release profiling session: stack samples of bulk at
saturation (release build with symbols, `sample` on macOS) showed each shard writer **41%** of its
time in `join` — `prepare_commit` waiting for the indexer to flush — while the indexer sat **46%**
idle waiting for documents. A commit was triggered at `default_batch_size` operations (1,000 on a
new index), so bulk committed on nearly every drain and the two threads took turns. Raising the
threshold to 50,000 as a probe took 500-document batches from 21k to 151k docs/s.

The same rule left a trickle unsearchable: the idle commit fires only after a pause, so writes
arriving steadily below 1,000 waited for the thousandth — about 17 minutes at one per second.

**The policy now.** An index commits once its oldest uncommitted write has waited
`[search] commit_interval_ms` (2,000 by default); 20× the old count is a backstop bounding the WAL
tail; the idle commit (`supervisor_timeout_secs`, now 3 s, a second above the interval) takes the
tail of a burst. The writer answers a drain's callers first and commits once per index at the end of the
drain, so no write waits for a commit and a failed commit no longer fails a durable write. The
idle supervisor also no longer drops a nudge that arrives while its own commit runs. `0` keeps the
count-only policy, which the storage tests are written against.

**Measured**, release build, 4 shards, `wal_sync = true`, M5 Pro, back to back:

| load | before | 1 s interval | **2 s interval (default)** |
|---|---|---|---|
| bulk, batch 5,000, concurrency 32 | 183,528 docs/s, p50 845 ms | 344,668, p50 437 ms | **327,691**, p50 446 ms |
| bulk, batch 500, concurrency 16 | 19,746 docs/s, p50 420 ms | 130,595, p50 45 ms | **129,674**, p50 53 ms |
| single writes, concurrency 16 | 611 ok/s | 521 | **588** |
| single writes, concurrency 64 | 1,734 ok/s | 1,672 | **1,836** |

With `commit_interval_ms = 0` the new build does 627 and 1,710 single writes/s, so the other fixes
in this session cost nothing, and what moves single writes is the cadence. At 400–1,700
writes/s the count committed each shard every 2.4–6.6 s; at 1 s the clock committed every second
and 16 concurrent writers lost 15%, because on this machine every sync is `F_FULLFSYNC`, a
full-device flush (measured 297/s from one thread, 631/s from eight; plain `fsync`
15,000–31,000/s). At 2 s single writes are back inside run-to-run noise and bulk keeps its gain,
so 2 s with a 3 s idle commit is the default. A Linux host pays far less per commit.

**What the profile also settled.** The idle CPU on this box is not lock contention: with
`wal_sync = false` the same node did **65,285 single writes/s on 9.5 cores**, and reads scaled
linearly with `search_threads` to **11,593 searches/s on 12.8 cores** — which is why
`search_threads` now defaults to the available cores rather than a fixed 8. Durable single writes
on macOS are bound by the flush rate. Write-scaling claims should be confirmed on Linux.

## J. Phase 18 — Field types: Facet and JSON ✅ Done

Scoped 2026-08-27, measured against a running engine rather than read off the source.

Two field types exist in the schema and are advertised in the query reference. `facet` could not
be written to, and is fixed — [J1](#j1--a-facet-field-cannot-be-written-to) landed 2026-08-31, so a
declared facet field now takes a path and matches a hierarchy. `json` can be written to, and still
behaves exactly like `text` — same terms, same matches, no subfield addressing. That is the
remaining item, and it is not only a fix: it alters what an index means, which is why it is
planned rather than patched.

**The order is fixed, and one item was a prerequisite rather than a preference.**
[OB1](#ob1--fast-false-is-not-honoured-on-a-numeric-field) went first and **landed 2026-08-27**: J2
defaults a `json` field to `fast` and lets a schema turn it off, and OB1 was the defect that ate
exactly that override — an unconditional assignment over a `bool` that cannot express "unset".
Building J2's default the way the numeric types built theirs would have reproduced it, and the
promised override would silently not have existed. With `fast` three-state on the wire and
resolved in one place, J2 declares its default rather than assigning one. Then J1, which was
independent and small and is now done; then J2; then J3, which describes what the first three did.

    OB1 ✅ the override holds  →  J1 ✅ facet writable  →  J2 json subfields  →  J3 the reference

**Neither needs a migration**, which is what keeps the phase small. A `json` field expresses
nothing a `text` field does not, so there is no behaviour any existing index depends on — see J2's
own section for the measurement and the boundary that follows from it. `text` holding JSON is
untouched throughout, and the facet half shipped without one because no index had ever held a
facet value.

**The shape this phase settles**, and the reason it is worth stating before any of it is built:

| Declared type | What it is for | How it is queried |
|---|---|---|
| `text` holding an object | Search everything in a blob without declaring its shape. Deliberate, and staying. | `blob:red` — keys and values alike, one bag of words |
| `json` | Subfield addressing, with the subfield's own type | `blob.color:red`, `blob.size:>40` |
| `facet` | One hierarchical path per document, matched at any level | `cat:/electronics` matches every descendant |

The first two are not competitors. Declaring `text` is a decision to treat a blob as prose;
declaring `json` is a decision to address inside it. Both remain, and the reference has to say
which is which — today it describes only the second, and describes it wrongly.

### J1 — A facet field cannot be written to

✅ **Done** 2026-08-31. Smallest item here: one arm in the validator, then documentation.

`staged_schema_validation` infers a type from each JSON value and compares it with the declared
one. Nothing inferred `Facet` — a string inferred `Text`, a number a numeric type — so every
document naming a declared facet field was refused with a type mismatch, whatever it carried.
Filed as [OB2](#ob2--a-facet-field-cannot-be-written-to).

**What landed.** The validator now asks the parser the writer uses — `storage::facet_path_error` —
instead of `infer_field_type`, so a declared `facet` field accepts a string that is a path, and a
list of them judged element by element, and refuses a non-path by name rather than by type.
`infer_field_type` still never *infers* a facet: a path-shaped string in a field the schema has not
seen stays `text`, because a Unix path is not a hierarchy anyone asked for. Judged in the validator
rather than left to the writer, so a bad path is a per-document rejection in a bulk write rather
than a failure of the whole shard batch. Pinned end to end by
`a_facet_field_takes_a_path_and_a_list_of_them` and `one_unparseable_path_refuses_a_list_of_facets`
in `crates/server/tests/node_http_api.rs`.

**Everything below the validator was already built**, which is what made this small.
`create_schema_from_definition` declares the column with `add_facet_field`, both write paths call
`add_facet`, `normalize_facet_query` quotes the path so the grammar accepts it (without which
`cat:/a/b` parses as a *regex* — see J3), and since 2026-08-27 a value that is not a path is
refused by name rather than panicking the writer thread.

**What Tantivy's facet gives, measured** on `a=/electronics/phones`, `b=/electronics/phones/cases`,
`c=/electronics`, `d=/refurb/electronics/phones`, `e=/Electronics/Phones`:

| Query | Matches | |
|---|---|---|
| `cat:/electronics` | a, b, c | a parent matches every descendant |
| `cat:/electronics/phones` | a, b | at any level |
| `cat:/Electronics/Phones` | e | case-sensitive: no tokenizer runs |
| — | **not d** | anchored at the root, and matched on level boundaries |

The mechanism is worth recording because it is not what a reader assumes: the hierarchy is a
property of what was *written*, not of the query. Tantivy's `FacetTokenizer` emits the value and
every one of its ancestors, so `/electronics/phones/cases` writes four terms and a parent query is
an ordinary single-term lookup. One term per level per document; no prefix scan, no range.

**No migration, and not merely a small one.** A facet field had never accepted a document, so no
index held facet data and there was nothing to reindex, reconcile or read two ways. The type gained
a behaviour where it had none.

**Decisions considered but not decided here.** Whether a facet field should also be `fast` — today a
sort naming one is refused, and nothing has asked for it. Whether `/` remains the only separator a
caller may write. Neither blocked the item, and both stay open.

**Explicit non-goal: facet counts.** `FacetCollector` is not used anywhere and is not part of
making the type work. Counting documents per level is an aggregation feature, and CameoDB has no
aggregations — [Phase 19](#k-phase-19--field-metrics-min-and-max--done) adds min and max on a
fast field and nothing else — which is worth saying plainly, because per-level counts are what most
people mean when they ask for facets. What this item delivers is a hierarchical *filter*.

### J2 — A JSON field should mean subfield addressing

✅ **Done** 2026-11-28, in 0.3.11, built as [P5](#p5--native-json-fields-paths-typed-values-ranges), which settled the design this section measured. Planned as: The substantive item, and the one with a migration in it.

**Today `json` and `text` are the same field.** Measured on one document carrying
`{"color":"red","size":42,"nested":{"brand":"acme"},"tags":["a","b"]}` in both:

| Query | `json` field | `text` field |
|---|---|---|
| `f:red` | matches | matches |
| `f:color` | matches | matches |
| `f:acme` | matches | matches |
| `f:42` | matches | matches |
| `f.color:red` | **no match, silently** | no match, **reported** |

The cause is one line: the write path serializes the value with `serde_json::to_string` and calls
`add_text` on a field declared with `add_json_field`. A JSON field is handed a string, so it holds
one text blob and no paths. The type costs a different schema declaration and delivers nothing.

**The query half already works.** Tantivy's `Schema::find_field` splits `f.color` into a field and
a JSON path, so a subfield query parses today and reaches the right field — it simply finds
nothing there. `unresolvable_fields` deliberately lets a dotted name through when its root is a
real field ("whether the path is valid for that field's type is the parser's judgement"), so
nothing upstream objects either.

**Which makes the current failure the worst of the three shapes.** On a `text` field a path is
rejected and reported as a discarded clause, so a caller learns. On a `json` field it returns zero
hits with no note — indistinguishable from "nothing matched". An agent reading that reports an
empty answer to a question the index could have answered.

**The change is one arm of the write path**, and only that one. Each declared type has its own
arm; the `Json` arm calls `add_text` with a serialization and becomes `add_object` with the map.
The `Text` arm — which serializes a non-string value and indexes it as prose — is untouched, so a
JSON value in a `text` field behaves in every respect as it does today. Nothing about this change
reaches a field the caller declared `text`.
Each leaf is then indexed under its own path and by its own JSON type — measured on the term
dictionary, `{"color":"red","size":42,"nested":{"brand":"acme"}}` writes `color·s red`,
`nested|brand·s acme` and `size·i 42`, where `|` separates path levels and `·s` / `·i` mark the
leaf's type.

**Equality on a subfield comes with it; a range does not.** `blob.size:42` matches, and
`blob.size:>40` fails outright — *"RangeQuery on JSON is only supported for fast fields
currently"*. So `set_fast` is not the optional extra for sorting it first appeared to be: it is
what a numeric comparison on a subfield requires, and comparisons are a large part of why anyone
addresses a subfield at all. Treat the fast column as part of the feature rather than as a later
stage.

**And a JSON subfield is the exception, not the rule** — measured on a plain `i64` field built
without a column, which is the state a declared `"fast": false` describes:

| | plain numeric field | JSON subfield |
|---|---|---|
| `year:2020` / `blob.size:42` | works | works |
| `year:>2020`, `[a TO b]`, `{a TO b}`, `[a TO *]` | **all work, no column** | **needs the column** |
| sort | needs the column | needs the column |

A range on an ordinary numeric field is answered from the inverted index and needs nothing; the
reference already says so ("the `fast` flag is needed for sorting, not for ranges") and that is
now verified. A range *inside* a JSON field is the case that does not, which is the whole argument
for defaulting the column on here and the reason the reference will need an exception written into
that caveat once J2 lands.

**Decisions this item has to make, none of them forced by the code:**

- **`expand_dots`, and it is narrower than it first looked.** A dotted query path is split on the
  dots *whatever* this option says, so `k8s.node.id:5` already reaches a genuinely nested
  `{"k8s": {"node": {"id": 5}}}` without it. What the option changes is the *document* side: a
  flat key that itself contains dots. Measured on two documents in one field —
  `nested = {"node": {"id": 5}}` and `flatkey = {"node.id": 7}`:

  | Query | `expand_dots` off | `expand_dots` on |
  |---|---|---|
  | `k8s.node.id:5` | nested | nested |
  | `k8s.node.id:7` | — | flatkey |
  | `k8s.node\.id:7` | flatkey | flatkey |
  | `k8s.node\.id:5` | — | nested |

  So off, the two shapes stay distinguishable and a literal dotted key is addressed by escaping;
  on, they collapse — every form finds both. That collapse is the ambiguity Tantivy warns about,
  and whether it is a cost depends entirely on the data: it is a loss only if a caller needs to
  tell a dotted key from nesting, and a gain if they never should have to. **Flat dotted keys are
  what log and telemetry shippers emit**, which is the case that wants it on.
- **A dotted field name shadows a JSON path, and that is the right way round.** Measured on an
  index holding a `json` field `k8s` *and* a text field literally named `k8s.node.id`:
  `k8s.node.id:5` answers from the text field, and the JSON path needs `k8s.node\.id:5`. So the
  rule CameoDB already documents — a dotted field name is written unescaped — keeps working and
  keeps precedence, and no existing index changes meaning. What it costs is that a dotted field
  name prefixed by a JSON field's name makes that part of the JSON unreachable except by escaping,
  which is a schema-design rule to state rather than a defect to fix.
- **Indexing options for the string leaves** — `set_indexing_options` takes the same
  `TextFieldIndexing` a text field does, so tokenizer and position choices apply per JSON field
  rather than per leaf.
- **`set_fast` — decided: on by default, and a caller may turn it off.** A comparison on a
  subfield needs the column, and offering subfield addressing without comparisons would be
  offering half a feature, so the default carries the cost and a schema that does not want it says
  so. Two consequences to keep in view. It is a real cost: a fast JSON field builds columnar
  storage for *every leaf* the documents contain, which for a wide or deep blob is not a rounding
  error against the same data in a text field. And `set_fast` takes an optional tokenizer name for
  the string leaves — `None` keeps the untokenized value, which is what an ordering wants —
  whereas numeric leaves need no such choice.

  **This depended on [OB1](#ob1--fast-false-is-not-honoured-on-a-numeric-field), which landed
  2026-08-27.** Defaulting `fast` the way the numeric types used to do it is what caused that
  defect: an unconditional assignment in `normalize_after_deserialization`, over a `bool` that
  could not express "unset". Implemented the same way here, a caller's `"fast": false` on a json
  field would have been silently overwritten and the override this item promises would not have
  existed. It is now a two-line change instead: add `Json` to `FieldDef::fast_by_default`, and read
  the value through `FieldDef::is_fast()` like every other type. Nothing in this item resolves
  `fast` itself.

  `sortable` would then have to report per path rather than per field, which is a listing question
  no item currently holds — [A4](#a4--what-a-schema-listing-says-about-id-for-projection-and-for-sorting)
  was the nearest and closed without touching it, since a JSON subfield is not the case it was about.

**The two term spaces are disjoint, and that decides the migration** — measured by writing one
document each way into the same field and querying both:

| Query | Document written as text (today) | Document written as an object (J2) |
|---|---|---|
| `blob:red` | matches | **no match** |
| `blob:color` | matches — the *key* is a token | no match |
| `blob.color:red` | no match | matches |
| `blob.size:42` | no match | matches |

A query with no path reaches only the empty path; a query with one reaches only that path. Nothing
overlaps. So J2 does change what an existing query against a `json` field finds, and there is no
version of it that reads both forms.

**It needs no migration path anyway, and this is the point of the phase.** The remaining type
holds nothing worth preserving. A `json` field is today *indistinguishable from a `text` one* —
same terms, same matches — so nothing is expressible through it that a `text` field does not
already express, and nobody choosing bag-of-words search had a reason to reach for it. (The facet
half shipped with the same property: it became writable only in J1, so no index holds facet data
that predates the fix.) What the phase changes is what the type will mean, not what any existing
index relies on.

So: **a stated boundary, not [reindex](../ROADMAP.md#d1--reindex) first.** An existing `json` field's documents
keep the terms they were written with and stay findable by the query that finds them today; they
gain paths when they are next written. `text` holding JSON is untouched in every respect — same
declaration, same terms, same queries — which is the lane any existing deployment is actually
using. Recording it here so the absence of a migration is a decision with a reason behind it
rather than an omission.

**What does not change**, and it is what keeps the risk down: nothing about what a search
*returns*. Document bodies come from redb, so a hit's `blob` field is the object as written either
way. `add_object` changes only what matches.

### J3 — The flattening lane, and the reference that describes neither lane correctly

✅ **Done** 2026-11-28, in 0.3.11, with [P5](#p5--native-json-fields-paths-typed-values-ranges): the API reference's *JSON fields* section describes both lanes — a `json` field with and without paths, and a JSON value on a `text` field — the MCP syntax reference makes `field.subfield:value` type-dependent, and the path-shaped value read as a regex is documented, quoted, until [Y5](#y5--term-regex) resolves it in the grammar. Planned as: Documentation, plus one type-dependent rule.

A JSON value on a `text` field is serialized and tokenized as prose. That is by design and stays:
it is how a caller says "make this blob searchable without declaring its shape", and it costs one
field and no schema work. Its properties are worth writing down rather than leaving to be
discovered — keys are indexed alongside values, so `blob:color` matches; nothing is typed, so
`blob:42` is the string `42`; and there are no paths.

**The reference is wrong about both lanes.** It documents `json` as "searchable only as
unstructured text — its keys and values are indexed as a bag of words and paths into it cannot be
queried", which is an accurate description of *today's json field* and will be an inaccurate one
the moment J2 lands. And it says nothing at all about the text-flattening lane, which is the
pattern actually in use. After J2, `field.subfield:value` stops being a single entry in
`NOT_SUPPORTED` and becomes type-dependent: supported on `json`, reported as an error on `text`.

**One trap belongs here regardless of J1 and J2.** A path-shaped value is read as a *regex* by the
query grammar: `f:/electronics/phones` on a text or string field parses `/electronics/` as a regex
literal, regexes are disabled, and the clause is dropped and reported — while the same syntax on a
facet field works only because `normalize_facet_query` quotes it first. So a caller storing paths
in a text field must write `f:"/electronics/phones"`. That is true today, undocumented today, and
independent of everything else in this phase.

## K. Phase 19 — Field metrics: min and max ✅ Done

✅ **Done 2026-11-09, for 0.3.10.** K1–K3 built as below, with one change to the engine half: the
extremes are read by a collector over each field's fast column, not through `tantivy::aggregation`
— see [What landed](#k--what-landed). The scoping that follows is kept as written.

Scoped 2026-08-27, measured against tantivy 0.26.1 — the version already pinned — rather than read
off its documentation. Opened because the question "what is the lowest and highest value of this
field" has no answer in the API today, and it is not an exotic one.

**What exists today, and it is not nothing.** A match-all sorted to one hit gives the exact
extreme: `{"query": "*", "sort": {"field": "score", "order": "asc"}, "limit": 1}` for the minimum,
`"desc"` for the maximum. Measured the same day: `*` is a match-all, `*:*` is **not** — its clause
is dropped and reported — and a document missing the field sorts **last in both directions**, so it
never comes back as a false extreme. Two searches, exact values, and the value arrives from redb
rather than from a column, which matters below. What it costs is a full search per extreme, and it
answers only for a field the index can sort on.

**Why an aggregation instead.** Tantivy ships `tantivy::aggregation` in its default feature set, so
this needs no dependency change: `MinAggregation` and `MaxAggregation` are requested as
Elasticsearch-compatible JSON and return `SingleMetricResult { value: Option<f64> }`. It reads the
fast column instead of collecting documents, and — the reason it is worth building rather than
documenting the sort trick — it answers both extremes in one pass over the matching set, honouring
the query, which the sort trick cannot do without two round trips.

**Measured, 2026-08-27**, by running min and max over an in-RAM index of two documents. Everything
in this table is a fact the implementation has to respect, and three of them are surprises:

| Field | Result | What it means for this phase |
|---|---|---|
| `i64` with `FAST` | `{"lo": -5.0, "hi": 42.0}` | works, exact in this range |
| `i64` without `FAST` | `InvalidArgument: 'Field "i64_plain" is not configured as fast field'` | the column is required, exactly as it is for a sort |
| `f64` with `FAST` | `-1.6666666666666667` / `14.0` | works, and the native type is already `f64` |
| `u64` above 2⁵³ | `9007199254740993` → **`9007199254740992.0`** | **lossy.** The result is an `f64`, so an integer past 2⁵³ comes back wrong |
| `date` with `FAST` | `1.767225595e+18` | **nanoseconds since the epoch**, in an `f64` |
| `text` without `FAST` | same not-a-fast-field error | refused, not answered |
| `string` **with** `FAST` | `{"lo": null, "hi": null}` | **silently empty.** No error, no panic — a null that reads as "no data" |

Three consequences follow, and they are the substance of the phase rather than details of it:

- **The `f64` return is not a formality.** For `i64` and `u64` the exact value is in the column and
  is destroyed on the way out. Either the phase documents the 2⁵³ boundary, or a caller who needs
  an exact integer extreme is pointed at the sorted-top-1 path, which reads the value from redb and
  is exact at any magnitude. Recommended: report the metric, document the boundary, and say plainly
  which path is exact — inventing a lossless path through an API that returns `f64` is not
  available.
- **A date must be rendered, not returned.** `1.767225595e+18` is not an answer any caller wants,
  and it is not a form CameoDB accepts back as a query literal. The metric on a date field must
  come back as RFC3339, which is what every other date surface uses. The `f64` step at 2026 is
  ~256 ns, so second and millisecond precision survive and nanosecond precision does not — worth
  one sentence in the reference and no more.
- **A fast text field must be refused by type**, not passed through. It returns `null`, which is
  indistinguishable from "the field is empty" and is the worst of the three outcomes: the caller
  gets a shaped, confident, meaningless answer. No panic risk was found here — checked
  deliberately, because `panic = "abort"` in the release profile makes a thread panic a node
  outage, and [OB2](#ob2--a-facet-field-cannot-be-written-to) records one such panic reached from a
  document body. Tantivy's own conversion helper *does* panic on a non-numeric column type, so the
  absence of a panic here is a property of how the metric resolves its accessor, not a guarantee to
  rely on: refusing by type keeps it from being tested in production.

### K1 — min and max in the engine

✅ **Done 2026-11-09.** One entry point in `crates/storage`, alongside `search_documents` and sharing its
query path so a metric is over the same matching set a search would return: query parsing, shadow
mapping and clause discarding all behave identically or the two disagree about what the query
meant.

The guard is the interesting part, and it already has a shape to copy. `unsortable_sort_field` in
`node_orchestrator.rs` refuses an unsortable sort **before any shard runs**, so the caller gets a
`400` naming the field instead of an empty page assembled from per-shard failures. A metric on a
field with no fast column is the same class of request and gets the same treatment, with the same
`fast` / `sortable` distinction reported: `fast` is the declaration, the column is what the built
index carries, and only the second one can answer. A metric on a field whose *type* cannot produce
one — text, string, bytes, ip, facet — is refused there too, by type, before the null can be
returned.

Empty is `null`, not `0`: a query matching nothing has no minimum, and `0` is a value.

### K2 — the merge across shards and nodes

✅ **Done 2026-11-09.** Planned as straightforward, which is worth stating explicitly so it is not over-built: the
minimum of the shard minima is the minimum, the maximum of the maxima is the maximum, and `null`
from a shard that matched nothing is skipped rather than treated as zero. Both levels of the
existing fan-out need it — shards within a node, then nodes through the `RouterActor` — and both
already merge search results, so the metric rides the same responses.

Two things to keep in view. A partial failure has to stay visible: a metric merged from three
shards when four answered is wrong in a way that no shape of the response reveals, so it follows
the same `errors` convention the federated search already uses rather than being silently narrowed.
And if this ever grows past min and max, merging final results stops being correct — an average of
averages is not an average — at which point tantivy's own path is
`DistributedAggregationCollector`, which returns `IntermediateAggregationResults` for merging and
`into_final_result()` at the end. Min and max do not need it; anything with a denominator does.

### K3 — the surface

✅ **Done 2026-11-09.** The recommendation is a `metrics` block on the existing search request rather than a
new endpoint, because the query, the routing, the authorization, the scatter-gather and the MCP
search tool all already exist and a separate endpoint would duplicate every one of them:

```json
{"query": "status:active", "limit": 0, "metrics": {"min": ["score"], "max": ["score", "created"]}}
```

`limit: 0` is already count-only — `total_hits` and no hits, skipping the body fetches — so it
composes into "aggregate only" with nothing new invented. The same request with a real limit
returns hits and metrics together, which is the common case for a UI that shows a range alongside a
page.

What the surface work is: the request and response types, the client SDK and one CLI flag, then the
MCP side — the tool schema, and a line in `syntax.rs`, which is the single source rendered into the
`search_index` description, the `validate_query` reference, the per-type `query_hint` and the README
block. An agent that cannot see the metric will not ask for it, so the reference entry is not
optional polish; it is how the feature becomes reachable. `describe_index` already reports `fast`
and `sortable` per field, and a metric is answerable exactly when `sortable` is true and the type is
numeric or a date — so nothing new has to be advertised per field.

**Non-goals, so the phase does not grow into a framework.** No average, sum, count-distinct,
percentiles, histograms or terms aggregation, and no facet counts — the last is already a recorded
non-goal of [J1](#j1--a-facet-field-cannot-be-written-to). Min and max are worth their surface
because they answer a question about a field's range that nothing else in the API answers; the rest
are a different phase with a different design question, and each one merges differently.

**Rejected, and recorded so it is not proposed again.** `Column::min_value()` and `max_value()` in
`tantivy-columnar` give whole-column extremes with no scan at all, which is tempting and wrong:
they ignore the query and they ignore deleted documents, whose rows are removed from redb at once
and from the index at the next commit. They answer "what did this column ever hold", not "what does
this query match" — a different question, and one that gets more wrong the longer an index has been
written to.

### K — What landed

**The engine (K1)** — `storage/src/metrics.rs`. `MetricsSpec` (`{"min": [...], "max": [...]}`)
rides `SearchOptions::metrics`; `search_keys` answers the key phase as before, then, when metrics
were asked for, `measure` parses the query exactly as the key phase does — the same discarded
clauses, the same "nothing survived means nothing matched" — and walks the matches with
`MetricsCollector`, under the same deadline. The collector reads each field's fast column in its own
type (`fast_fields().i64/u64/f64/date`), every value of a document so an array counts each element,
and keeps the lowest and highest per field as `MetricValue::{I64, U64, F64, Date}`; a non-finite
`f64` is skipped. `FieldMetrics` maps each field asked for to its extreme or `None`.

**Why not the aggregation API, as scoped above.** It answers every metric as an `f64`. The 2⁵³ loss
this section recommended documenting is avoided altogether by reading the column, which holds the
exact value; a date is the column's seconds rendered as RFC 3339, with no nanosecond float to
convert. The cost is the collector — about a hundred lines against the aggregation request — and the
type refusal it needs anyway.

**The guard** — `unmeasurable_metric_field` (`server/src/node/search.rs`), beside
`unsortable_sort_field` and run in the same place, before any shard: the field must be declared,
not a ghost, an `i64`, `u64`, `f64` or `date`, and fast; `id` and its shadow names are strings and
refused. `OrchestratorError::UnmeasurableField`, a `400` naming the field. The collector refuses the
same cases again in each shard, for the field declared fast after its index was built.

**The merge (K2).** `SearchKeysRequest`/`SearchKeysReply` carry the spec and each shard's
`FieldMetrics`; `ScatterCtx::gather` merges them and attaches `metrics`. Across nodes the answers are
the JSON a caller reads, so `merge_metrics_json` compares rendered values — integers exactly, dates
by instant — in both broadcast paths (`push_hits` for the plain one, the streaming merge alongside
its totals). A source that failed is in `stats.shards.failed`, as for the hits. Found on the way:
both broadcast paths swallowed the receiving node's own refusal — an empty block — and reported
the peers' copies as failures inside a `200`; that was true of an unsortable sort before this, and
both now return a caller error from the local node as the cluster's answer (`is_caller_error`).

**The surface (K3).** `"metrics"` on `POST /api/{index}/search` and `/search/stream` (in the
footer); `ClientOp::Search.metrics`, `#[serde(default)]`, so a peer on an older build answers
without metrics and nothing else changes. MCP `search_index` takes `metrics` (`McpMetrics`, its
schema in `tools/schema.rs`); `search_across_indexes` does not — its rows come from different
indexes. `syntax.rs` gained `METRIC_RULES`, rendered into the JSON reference, the README block and
one line of the compact description. The SDK gained `SearchRequest` and `search_request`, which
`search` now delegates to; the CLI `search` takes `--min FIELD` and `--max FIELD`, repeatable.

**Tests.** Storage (`tests/metrics_test.rs`): each numeric type and a date exact over the matching
set, a `u64` past 2⁵³ returned as itself, a page and a count agreeing, arrays and nulls, a deleted
document leaving the extremes, refusals by type and by missing column, and both merges. Server:
the guard for every refused case and the unknown-schema skip, the broadcast merge of node answers,
an HTTP test on a two-shard node (count-only, paged, null, four refusals, the streamed footer), and
an MCP `search_index` call with metrics and with a text field refused. Docs: API_REFERENCE (search),
the MCP README block, the client README; `CHANGELOG.md`.

## N. Pre-0.3.6 whole-code review — delivered items

The introduction to this group and its open items are in [ROADMAP.md](../ROADMAP.md), under [N. Pre-0.3.6 whole-code review](../ROADMAP.md#n-pre-036-whole-code-review--partial).

### N1 — `HEAD` requests skip authorization

**Defect.** ✅ **Done** 2026-10-07. `classify` takes a `HEAD` as the `GET` axum serves it
with, so the gate asks of it what it asks of the `GET`. Covered by `a_head_needs_what_its_get_needs`
(unit, against `decide`) and `a_head_request_is_authorized_as_the_get_it_runs` (the binary: a
reader's `HEAD /_admin/audit` answered 200 before the change and 403 after).

**Original entry.** **Checked.** `authz::ROUTES` has no `HEAD` rows, so `classify("HEAD",
…)` is `None`, and `decide` lets any valid key through on an unclassified path to "a 404 from the
router" (`authz.rs:169`, `:607`). axum serves `HEAD` with the `get()` handler, so the router
runs the `GET` handler. A reader key scoped to one index can therefore reach `/_admin/memory`,
`/_admin/workers` and `/_admin/audit` (the body is stripped, the status and `Content-Length` are
not), and can probe an index outside its scope with `HEAD /api/{other}/_config` and read the
200-or-404. That request also skips `validate_index_name`, and its audit record carries no index.
`HEAD /mcp` reaches the MCP route with no `McpAuthzRef`, which the MCP transport covers with
`unrestricted()` and a warning on every request (`mcp/src/transport.rs:102`; whether session
ownership refuses it was not followed through). The guard test
`every_mounted_route_is_classified` parses `.route(` calls and cannot see the implicit `HEAD`.

**Change.** Fold `HEAD` into `GET` in `classify`, before the match. Test that a reader key is
refused `HEAD /_admin/memory` with 403, and that `HEAD /api/{index}/_config` answers as the
`GET` does for the same key. Longer term (N14): one declarative route table — method, path,
access, handler — replaces the three hand-kept lists (`routes.rs`, `authz::ROUTES`, the startup
banner) and makes this class of gap impossible.

### N2 — A batched write never learns a new field

**Defect.** ✅ **Done** 2026-10-07, and smaller than first filed. Through the server, every write —
single, coalesced or `_bulk` — has its fields learned upstream by `staged_schema_validation`
before it reaches storage (`a_field_learned_from_writes_widens_instead_of_refusing` covers
`_bulk`), so storage finds them described. Storage's own learning is the guard for a write that
reaches it otherwise — a recreation racing a drop (`concurrency_chaos.rs`), a caller of the
crate — and on that path only the single write learned. The review read storage alone and missed
the orchestrator above it.

Fixed as proposed: `apply_write` is `apply_batch` of one; the batch learns in its prepare step,
under the schema lock, and commits the evolved schema in its own transaction (durably, whatever
`wal_sync` says), caching it once durable; `SchemaFields::document` is the one Tantivy document
builder for the write and the WAL replay, which now reads its columns through
`load_fields_from_existing_index`; `add_operations(index, n)` is the one counter bump. Covered by
`a_batch_learns_what_single_writes_learn` (failed before the change: the batch learned nothing)
and `a_refused_batch_leaves_the_schema_alone`.

**Original entry.** **Checked**, in storage only. `HybridStore::apply_write` evolves the schema from the
document (`store.rs:2632`, `evolve_from_document`); `apply_batch` does not. The only call to
`evolve_from_document` is the single-write path. The server sends one write through `apply_write`
and two or more coalesced writes through `apply_batch` (`shard.rs:944–963`), and a `_bulk` goes
through `apply_batch` always. So whether a field a document introduces appears in the schema —
which `merge_learned`, the thumbprint and the readiness check all depend on — is decided by whether
the writer thread happened to coalesce it. WAL replay (`store.rs:1260`) builds the Tantivy
document a third way, rebuilding `indexed_fields` by hand (a copy of
`load_fields_from_existing_index`, `:1491`) and calling `writable_type` directly.

The two paths copy the existence and dropped-index checks, the init-lock and live-writer retry
block, the schema load, the sequence reservation, the table definitions, the durability choice
and the document loop (`:2660–2689` ≈ `:3449–3480`); only `apply_write` evolves, only
`apply_batch` invalidates the size cache.

**Change.** `apply_write(op)` becomes `apply_batch(vec![op])` and returns its one result;
evolution moves into the batch's prepare step so a batch evolves once, under the schema lock, and
persists in its data transaction. One `build_tantivy_doc(fields, schema, id, seq, blob, bad_value)`
serves both writes and the replay. A test writes the same new field through a single write, a
two-write batch and a `_bulk`, and asserts one schema.

### N3 — A peer's 400 during a schema change is answered as a 503

**Defect.** ✅ **Done** 2026-10-07. The prepare round reads a node's error by its verdict through
`refuses_the_change` — `BadRequest` and `QuotaExceeded` are the caller's answer, returned with the
peer's text — so a peer's refusal is a 400 again rather than "not every node could be asked".
Covered by `a_peer_refusal_is_read_by_its_verdict`, which pins the classification for a peer's
`Remote` refusal, a local `Validation`, and the unreachable and older-build cases that stay 503.
No other arm in `schema_change.rs` or `orchestrator.rs` matches a peer's error by variant.

**Original entry.** **Checked.** In `run_change`'s prepare loop the arm
`Err(err @ OrchestratorError::Validation(_))` (`schema_change.rs:321`) can never match for a peer:
every error a peer sends deserializes to `OrchestratorError::Remote { verdict, .. }`
(`node/mod.rs:741–765`). A peer refusing a tokenizer an older build cannot build therefore falls
to the arm below, is counted as "not every node could be asked", and returns 503 — advice to retry
a change that no retry will make. The comment on the arm describes what it was meant to do.

**Change.** Match on `err.verdict()`: `BadRequest` and `QuotaExceeded` are the caller's answer,
with the peer's text. A test with a peer that refuses (the cluster suite already has the older-build
tokenizer case) asserts a 400.

### N4 — Node identity is loaded twice, and a broken file is silently replaced

**Defect.** ✅ **Done** 2026-10-07. `swarm::load_node_identity` is called once, in `main`, and the
`Keypair` moves into `DistributedCluster` (which held a path only to load it again). A file that
is there but unreadable, or holds a key that does not decode, stops the start with the file named
and left untouched; a failed save stops it too; a file from an earlier build with no key is the
one given a new key. `cluster::NodeIdentity::load_or_create` is deleted, with its examples and
tests. Covered by `a_node_identity_is_generated_once_and_then_kept`,
`a_damaged_node_identity_stops_the_start`, `a_node_identity_without_a_key_is_given_one` and, through
the binary, `a_node_with_a_damaged_identity_does_not_start`. `ARCHITECTURE.md` now says the UUID
is v5 from the key and what a damaged file does.

**Original entry.** **Checked.** `main.rs:375` calls `load_or_generate_keypair` and throws
the keypair away (`_keypair`); `swarm/mod.rs:406` calls it again. Inside it, a corrupt
`node_identity.json`, or a keypair that does not decode, makes a new key with a `warn!` and goes
on (`:631–663`) — and since the node's UUID is derived from the key, the node becomes a different
node, which is exactly the harm `NodeIdentity::save`'s own doc describes. A failed save only warns
(`:690`), after which the second call can generate a *different* key from the first.

**Change.** Load once in `main` and pass the `Keypair` into `DistributedCluster`. An unparseable
file, an undecodable key, or a failed save is a refusal to start, with the path named; only a
missing file generates. Delete `cluster::NodeIdentity::load_or_create` (`cluster/src/lib.rs:289`),
which production does not call and which writes non-atomically where `save` does not.

### N5 — The query rewrites find a field name by substring

**Defect.** ✅ **Done** 2026-10-07. `rewrite_clause_values` walks `field_references` and splices
each claimed clause's value; the date rewrite (four value readers — range, set, comparison,
literal — in one pass), the facet quoting and the prefix rewrite all run on it. An unquoted value
ends at whitespace or at the `)` closing its group, for every rewrite. Covered by
`a_date_rewrite_touches_only_its_own_clauses`, `a_facet_rewrite_touches_only_its_own_clauses` and
`a_field_name_inside_a_phrase_is_not_a_prefix_clause`, all three failing before the change:
`update:2024` was rewritten as a date beside a field named `date`, `subcat:/a/b` was quoted as a
facet, and a prefix inside a phrase was noted.

**Original entry.** **Checked** for the mechanism; the example below is **reported**, not
run. `normalize_date_ranges`, `_in_sets`, `_comparisons` and `_literals` (`query.rs:57–263`),
`normalize_facet_query` (`:2072`) and `normalize_prefix_query` (`:1728`) each `find("{field}:")`
with no token boundary and no awareness of quoted phrases. With a date field `date`, the clause
`update:2024` contains `date:` and is rewritten; text inside a phrase is rewritten too.
`field_references` (`:1209`) was written to be the one shared scanner, and only
`rewrite_shadow_fields` uses it.

**Change.** One pass driven by `field_references` spans — which already know the boundary and
the quoting — dispatching on the field's type, in place of four passes per date field and one per
string field. Tests: `update:2024` beside a `date` field, a field name inside a quoted phrase, a
field name that is the suffix of another.

### N6 — Three client errors that lose or mislabel data

**Defect.** ✅ **Done** 2026-10-07. `impl FromStr for TantivyFieldType` in storage is the one table
of type names — the schema's `Deserialize` and the CSV header hint both read it — and a header's
hint is what follows the last dot, only when it names a type. Every SDK request goes through one
`send`/`checked`/`send_json` path, so every refusal is an `HttpFailure` carrying its status and the
loader's `--recreate` advice is reachable. Covered by `a_header_hint_is_the_type_after_the_last_dot`,
`a_header_hint_reads_type_names_as_a_schema_does`, and an SDK `put_index_config` refusal asserting
`failure_status == Some(409)` in `a_retype_rebuilds_an_empty_index_and_is_refused_on_a_populated_one`.
`sdk.rs` is 200 lines shorter.

**Original entry.** **Checked** (all three).

- **Dotted headers collapse.** `parse_header_with_hint` (`client/src/cli/ingest.rs:100`) splits at
  the first `.`, so `geo.lat` and `geo.lon` both become the column `geo`, and the second value
  overwrites the first. Nothing tests it.
- **The type aliases have drifted from storage.** `map_type_hint` (`:107`) maps `u64` to `I64`
  where storage's `U64` is unsigned, and `string` to `Text` where storage's `String` is
  untokenized; it lacks `unsigned`, `datetime`, `bytes`, `facet` and others storage accepts
  (`storage/src/schema.rs:186–220`).
- **The `--recreate` hint cannot appear.** `put_index_config` (`sdk.rs:480`) returns a plain
  `bail!`, so `failure_status(&err) == Some(409)` in `load_data_from_source`
  (`ingest.rs:2363`) is never true, though the server answers 409 (`catalogue.rs:159`). Only
  `search`, `write_document` and `bulk_index` return the typed `HttpFailure`.

**Change.** `impl FromStr for TantivyFieldType` in storage, used by its `Deserialize` and by the
header hint, and the split taken at the last `.` and only when the suffix is a known type. One
private `send(RequestBuilder, what) -> Result<Response>` in the SDK that always yields
`HttpFailure` with `refusal_text` and the hint, so each of the 17 request methods is three lines
and the 409 reaches the loader.

### N7 — The first shard's memory budget is the whole node's

**Defect.** ✅ **Done** 2026-10-07, and wider than filed: the same divisor sets each shard's share
of the open-index cap, so on a first boot the first shard could hold the node's whole cap open.
`create_initial_shards(count)` creates up to `max_shards` shards, each budgeted as one of that
many; `shard_runtime(id, total)` builds what a shard runs with for creation and hydration alike;
`create_shard(id, total)` replaces `handle_propose_shard`, and the `ProposeShard` wrapper is gone,
with the per-shard coordinator registration that `main` repeated for every shard. Hydration opens
only up to `max_shards` and leaves the rest on disk, where it used to open them and drop them
without a shutdown. Covered by `a_first_boot_budgets_every_shard_as_one_of_all`: three shards each
budgeted as one of three, then a restart under a cap of two opening two, each budgeted as one of
two.

**Original entry.** **Checked.** On a first boot `main.rs:476` calls `handle_propose_shard`
once per shard, and each call passes `total_shards = self.shards.len() + 1`
(`orchestrator.rs:4776`), so shard *k* of *N* is built with `HybridStore::new(cfg, k)`, which
divides the cache budget by *k* (`storage/src/store.rs:406`): the first shard budgets the node's
whole cache for itself, the last a *N*th of it. A restart's hydrate passes *N* and gets the
division right, so a node's memory behaviour differs between its first boot and every later one.
Hydrate also starts shards beyond `max_shards` and then drops them without a shutdown (`:4604`).

**Change.** One `create_shards(n)` that passes `n` to every shard, sharing a `shard_runtime(total,
pin)` with hydrate — the construction is written twice today (`:4547–4583`, `:4772–4790`) — and a
filter against `max_shards` before anything is spawned.

### N8 — A streaming search broadcast returns local hits only

**Defect.** ✅ **Done** 2026-10-07, confirmed first: on two clustered nodes with
`enable_streaming_search = false`, a streamed search of 200 documents answered 94 hits — what the
receiving node held — and 200 after the change. `ClientOp::normalized` reads a `Stream` as the
`Search` it names where an op enters a node (the router for this node's requests, the
orchestrator's handler for a peer's); the stream route builds a `Search`, and `Stream` stays on
the wire only for a peer on an earlier build. The `Stream` arms past entry, the unreachable search
and write merges in `handle_broadcast` and the fan-out field only they read are gone. Confirming it
found a second defect, filed and fixed on its own: two nodes on one host could not form a cluster,
because a seed was taken for this node on its IP alone.

**Original entry.** **Reported**, from reading `router.rs`. `handle_broadcast` returns early for `Search`
(`router.rs:983`), and a broadcast `Stream` falls to `_ => first result` (`:1406`), so with
`enable_streaming_search = false` the answer is the first node's rows. Beside it are arms that
cannot run: the Search merge arm marked "Unreachable" (`:1100–1167`), the Write and BulkWrite arm
(`:1168`, since writes are refused at `:673`), and the `handle_broadcast_request` pass-through
(`:1650`).

**Change.** Convert `Stream` to `Search` at the router's entry, and delete the `Stream` arms in
`handle_client_op` and `execute` and the dead arms above.

### N9 — Storage `shutdown` is a fourth commit path, with the race fixed elsewhere

**Defect.** ✅ **Done** 2026-10-07, and smaller than filed. The race does not exist today: every
write holds its writer from reserving its sequence until its document is added, so a sequence
`shutdown` read before locking belonged to a write finished by the time it had the lock, and the
commit contained it. What was real is the copy itself — its own lock loop, which waited out a
poisoned lock until it timed out — and the wait done while iterating `writers`, holding one of the
map's shards. `shutdown` now collects the writers first and commits each through
`commit_locked_writer` and `checkpoint_after_commit`, as `close_index` does, locking with
`lock_writer_within`. Covered by `shutdown_commits_a_writer_it_had_to_wait_for`: a writer held on
another thread through the shutdown is committed and checkpointed once released, and the next
open replays nothing. The subset of maps `shutdown` clears is left to N15.

**Original entry.** **Reported.** `HybridStore::shutdown` (`store.rs:584–643`) reads
`current_seq` before it locks the writer — the order `commit_locked_writer`'s doc (`:2211`)
describes as the bug it fixed — and its comment at `:588` says the opposite. It iterates
`self.writers` while spinning up to five seconds on a `try_lock`, holding a map shard guard while
it waits on a mutex, which is the shape OB14 deadlocked on. It clears a different subset of the
per-index maps than `drop_index_caches` does.

**Change.** Collect the `Arc`s first, then lock with the timeout and call `commit_locked_writer`
and `checkpoint_after_commit` as `close_index` does; N15 removes the "different subset" by
making the per-index state one thing.

### N10 — Storage errors are flattened, and lose their HTTP status

**Defect.** ✅ **Done** 2026-10-07. `orchestrator::blocking` runs a store call on the blocking pool
and keeps its error as `OrchestratorError::Storage`, so its verdict reaches the caller; the schema
reads, the schema persists, the apply, the record and document counts, the unbuilt-field check and
`validate_query` all go through it, and the persists and the apply run their shards with
`try_join_all` as before. The writer thread answers every caller of a failed batch with
`StoreError::duplicate`, which copies the variants that decide a status — not found, closed or
panicked writer, invalid name, refused value — and keeps the message of the library errors, all of
them faults of the node. Covered by `a_store_error_keeps_its_verdict`. The typed `NotSortable`
variant and typed validator errors are left to N14, since both answer correctly today.

**Original entry.** **Reported.** `OrchestratorError::Storage(#[from] StoreError)` has
verdicts — `IndexNotFound` is 404, a closed or panicked writer 503, `InvalidIndexName` and
`InvalidFieldValue` 400 — and these paths turn the error into `Io`, which is always 500:
`schema_from_store` (`orchestrator.rs:1017`, on every `load_schema`), `persist_schema_to_stores`
(`:3833`), `orch_apply_schema` (`:6145`). The writer thread rewrites every failure as
`StoreError::Serialization` (`shard.rs:870`, `:989`, `:1058`), so a 400-class
`InvalidFieldValue` reaches every caller of a coalesced batch as an internal error. "Not
sortable" travels as `StoreError::Io(InvalidInput)` and is decoded by error kind
(`search.rs:627`, `node/mod.rs:907`); the schema validators return `Result<(), String>`
(`schema.rs:1499`, `:1540`, `:1577`, `:1651`) and `IndexNotFound` carries sentences.

**Change.** One `blocking(store, f)` helper (a `JoinError` to `Io`, a `StoreError` to `Storage`
through `?`); `StoreError` made shareable (`Arc<StoreError>` fanned out from the writer, read
through by `verdict()`); a `NotSortable { field, reason }` variant; typed validator errors.

### N10a — A search of an index that does not exist answers 404

**Defect.** ✅ **Done** 2026-10-08, added to the 0.3.6 cut. A search of a name no node held — never
created, or deleted with its schema — answered `200`, no hits and `shards: 4 of 4 responded`, so a
misspelled index read as a query that matched nothing; `GET /_config` and `DELETE` already said
404. `ScatterCtx::gather` refuses an index its node holds no live schema for
(`StoreError::IndexNotFound`), and the broadcast merges — plain and streaming — count a source that
holds none as absent rather than failed: the answer is a 404 only when every source is absent, so
a node that has not yet heard of a new index neither fails the search nor hides the nodes that
have. The streamed route runs the search before the response starts (`route_and_handle_stream` is
`async` and returns the refusal), so a refusal there is its status, not a `200` with an `_error`
line — which also fixes the unsortable-field and overload refusals on that route. The 404 body
carries `"code": "index_not_found"`, which a path no route serves does not. Covered by
`searching_an_index_that_does_not_exist_is_a_not_found`, `a_refused_streamed_search_answers_with_its_status`,
the unit tests of the merge rule, and `probe missing` in the cluster suite (every node, before the
write, just after it through each node, and after the delete).

## O. Post-0.3.6 review — the base for the next iteration — delivered items

The introduction to this group and its open items are in [ROADMAP.md](../ROADMAP.md), under [O. Post-0.3.6 review — the base for the next iteration](../ROADMAP.md#o-post-036-review--the-base-for-the-next-iteration--partial).

### O1 — A durability barrier makes `wal_sync = false` safe

✅ **Done 2026-10-15.** `HybridStore::durability_barrier` commits an empty `Immediate` transaction
when `wal_sync` is off, and does nothing when it is on. `commit_locked_writer` runs it under the
writer lock before the Tantivy commit — every write in the writer committed its redb rows before
its document was added, so the barrier covers all the commit publishes — and so does the
threshold commit inside WAL replay, which on an index reopened in a running process can read
non-durable rows. The tests in `storage/src/tests.rs` (`durability_barrier`) copy the store's
file while it is open, the state a kill leaves: 1 of 20 unsynced rows survives without the
barrier (the one write that evolved the schema, which is always durable), 20 with it, and 20
copied between the Tantivy commit and the checkpoint transaction — the window this item names,
and the case that fails with the barrier removed from `commit_locked_writer`. The configuration
reference now says what `wal_sync = false` loses rather than that it can split the engines.

`apply_batch` commits the write transaction at `Durability::None` when `wal_sync` is off, and
Tantivy commits its segment on its own schedule; a kill between them leaves documents indexed
that redb never fsynced — durable in search, absent from the store, and unreachable by replay
(docs/CONFIGURATION.md "What `wal_sync = false` actually costs" states the same hazard).
Search hydrates hits from redb, so the symptom is over-counted `total_hits` and short pages
rather than wrong data — but the invariant "Tantivy is derived" is broken, and a recovery
that trusts it would index nothing the WAL lost.

redb's own contract closes it for a few lines: `Durability::None` commits persist once
*followed by* an `Immediate` commit. An empty `Immediate` write transaction immediately
before `commit_writer_at` in `commit_locked_writer` (`store.rs:2167`) makes durable every
redb row the Tantivy commit is about to publish — one fsync per Tantivy commit instead of
one per write. **Change:** add the barrier behind a named `durability_barrier()` so tests can
find it, keep the existing `Immediate` checkpoint after the commit, and pin it with a
`recovery_checkpoint_test` case proving no committed segment cites a redb row a crash could
have lost.

### O2 — Every remote conversation runs under a deadline

✅ **Done 2026-10-15.** Shard-map conversations with a peer's coordinator go through one function,
`converse_with_coordinator`: the pool's lost-peer check, then lookup and ask under
`SHARD_MAP_FETCH_TIMEOUT` (5 s) as a whole, the peer's cached ref dropped on a timeout, and a
coordinator not registered yet answered as `Ok(None)` so the one caller that retries it still can.
The exchange on `PeerDiscovered`, `exchange_shards_with_peer`, the stability push, the exchange's
fallback push and the periodic pull all use it; it is the only direct coordinator lookup left.
The 5× backoff in `PeerDiscovered` stays, each attempt now bounded, until N15 folds the handler
into the one exchange. Found while sweeping every remote `ask`: the cluster-wide index delete
asked each peer's orchestrator with no deadline and dialled lost peers; it now runs through
`RemotePeerPool::converse`. Every remote ask in the server is now inside `converse`, this
function, or an explicit timeout. `a_lost_peer_is_not_conversed_with` pins the short-circuit; a
wedged peer needs a live swarm and is left to the cluster suite.

`SyncShardMaps` bounds its peer asks (`SHARD_MAP_FETCH_TIMEOUT`, `coordinator.rs:2327`); the
`PeerDiscovered` push/pull task (`:1468–1507`), `exchange_shards_with_peer` (`:378`) and the
peer `RemoteActorRef::lookup` fallbacks do not, and kameo remote asks carry no reply timeout
of their own. A wedged peer then leaks a `peer_tasks` task until shutdown — bounded only
because the paths are rare. `RemotePeerPool::converse` already has the right shape: one
timeout over lookup-and-ask. **Change:** route all three through it. The hand-rolled 5×
backoff inside `PeerDiscovered` goes when N15 folds that handler into the one exchange —
the retry belongs to the exchange, not to the event handler.

### O4 — The request budget crosses the wire

✅ **Done 2026-11-09** (step 7 of [the 0.3.10 order](../ROADMAP.md#the-order-of-the-remaining-work)).
The six ops a node forwards — `Search`, `Write`, `BulkWrite`, `Delete`, `BulkDelete`,
`DeleteByQuery` — carry `spent_ms`, `#[serde(default)]`, so a peer on either side of the change
reads the other. It is how much of the request's budget was spent when the op left: stamped in
the router's `try_remote` on every attempt (so a retry tells the owner how much less is left), in
`forward_later` when it is called, and on the bulk shares as they are built — wherever the
request's `REQUEST_STARTED_AT` scope is in reach; an op sent outside one carries `None`. Elapsed
rather than the remaining budget the item first named: each node judges against its own
`request_timeout_secs`, and with equal timeouts the two are the same. On the peer,
`peer_op_clock` starts the clock that far back: an op already past `read_budget` is refused at
the door with `ReadDeadlineExpired` (`503`), and the rest run inside that scope on the peer lane
and on the mailbox, so the read pool's deadline and the search deadline measure the client's
budget, not a fresh one. API_REFERENCE says that a forwarded share refused this way may leave the
rest of a bulk request applied, and that a retry is safe because writes and deletes are keyed by
id. Tests: the field's absence and round trip, the stamp inside and outside a request, the
refusal and the clock, and a forwarded read refused at the pool on its request's deadline. Not
covered: an op that reaches the actor after a worker handed it back carries no scope there, so a
forward made from the actor carries `None`, as before.

**The finding, as filed.** F7 shedding measures `REQUEST_STARTED_AT`, a task-local: a forwarded
`ClientOp` starts a fresh clock on the peer, which then runs work for a client the first hop
already abandoned — and the router's retry in `handle_remote` spends the peer's writer time
again.

### O6 — The architecture document says what the code does

✅ **Done 2026-12-26**, with [AA11](#aa11--what-the-documents-and-comments-say). What ARCHITECTURE.md said of polling
was wrong both ways, with "no background polling or timeouts" in one place and two timers in another; it was
corrected 2026-12-25 with [AA18](#aa18--no-periodic-pull-and-no-periodic-sweep), which removed the timers, and names the
clocks that are left. The rest closed with AA11: hits are hydrated from redb, not by `doc.to_json`; writes are
serialised by the shard's writer thread, and the writer mutex is what a close waits on; ADR 002's sample showed a
WAL carrying the document, where it carries only the id. `docs/README.md` now says, under *Keeping these documents
true*, that the documents' claims are checked against the code at each release and each review.

## P. Post-0.3.7 features ✅ Done

Features agreed after the 0.3.7 release, for the iterations that follow it. Each is scoped against
the code as it stands at `1cf4f66`, so the paths and line numbers below are where the work starts,
not a promise they will not move.

### P1 — A hit's arrays are capped the way its hits are

✅ **Done 2026-10-19.** `storage::cap_document_arrays` keeps the first N elements of every array
at any depth and records each cut under `_truncated_arrays` by path — dotted through objects,
`[i]` through elements — with the original length; idempotent, and an entry already recorded is
kept. `fetch_documents` applies it after the projection from `SearchOptions::array_limit`; the
string-sort candidate fetch passes none. The value is resolved once at the surface by
`AppState::checked_array_limit` (through `cameodb_mcp::checked_array_limit`, which the MCP
dispatcher also applies to the argument) and travels as `array_limit` on `ClientOp::Search` and
`FetchDocsRequest` (and `SearchRequest`), each `#[serde(default)]`. The router caps the response
again on its way out (`cap_hit_arrays`), which bounds what a peer on an older build sends whole.
The MCP backend's search methods take `McpSearchBounds { limit, offset, array }` rather than a
third positional `Option<usize>`. Two departures from the plan below: `array` on
`search_across_indexes` is one top-level argument like `limit`, not per index entry — it is a
size bound, and the inline clause already applies to every index; and no field is exempt, because
the merge never reads the sort value off the document (see the corrected bullet). Covered by unit
tests in `projection.rs`, `limits.rs`, `query.rs`, `config/tests.rs` and `node/tests.rs`, the
storage test `projection_test.rs`, HTTP and MCP tests on a live node, and a cluster-suite probe
(`probe arrays`) that writes six documents of 300k addresses across three nodes and searches
through each.

Opened 2026-10-19, validating 0.3.7 against the threat-intel dataset. Some of its
fields are arrays of a few hundred thousand elements — `string_ipv4` and the other networking
fields — and a search returns every element of every one. A page of ten such hits is tens of MB,
which floods HTTP clients and every agent context. The MCP `max_response_bytes` trim
(`server/src/mcp/search.rs:87`) does not help: it drops whole hits, so the caller gets *fewer*
hits rather than *shorter* ones, and on this data often none.

The number of hits is bounded by a node default, a node maximum and a per-request value. The
elements of an array get the same three, with the same rules.

**The surface.**

| | Hits (today) | Array elements (this item) |
|---|---|---|
| Node default, used when the request names none | `[search] default_search_limit = 10` | `[search] default_array_limit = 1000` |
| Node maximum, a request above it refused with `400` | `[security.limits] max_search_limit = 10000` | `[security.limits] max_array_limit = 100000` |
| HTTP body | `"limit": N` | `"array": N` |
| Inline keyword | `... limit N` | `... array N` |
| MCP | `limit`, with `maximum` advertised | `array` on `search_index` and `search_across_indexes`, with `maximum` advertised |

The default is finite on purpose: the dataset that prompted this is the normal case for threat
intelligence, not an outlier. Both numbers are first guesses, to be checked against that dataset
before release. A request above the maximum is refused, not clamped, exactly as `limit` is: an
operator who wants whole arrays raises `max_array_limit`. Startup validation matches
`config.rs:1191–1222` — `max_array_limit = 0` is refused, and a default above the maximum is
refused. The runtime override in `config/overrides.rs` matches `default_search_limit`'s. The
request check goes in `crates/mcp/src/tools/limits.rs` beside `checked_search_window`, so the
bound the tool schema advertises and the bound HTTP enforces stay one rule.

**What a capped hit looks like.**

- The first N elements are kept, in stored order. The cap applies at every depth, including arrays
  inside objects and arrays of objects; an array of objects is capped at its own level, and each
  object it keeps is capped in turn.
- Every hit that lost elements says so, and how many it had, in the `_`-prefixed metadata that
  projection already carries through (`storage/src/projection.rs:31`):
  `"_truncated_arrays": {"string_ipv4": 312455}`. Absent when nothing was cut. The key is the
  field's dotted path, and the value is the array's original length, so a caller knows what it
  did not get and can ask again with a larger `array`.
- `array 0` is allowed and returns each array empty with its length reported: the sizes without
  the payload.
- No field needs an exemption. The document key and its shadow name are scalars, and the merge
  never reads the sort value off the document: within a node it travels on the `KeyHit`, across
  nodes as `_sort_key`, which is a scalar. *(Corrected at implementation: the plan exempted the
  sort field on the belief that a single-phase merge read it from the document; no such merge
  remains.)*

**Where it goes.** `HybridStore::fetch_documents` (`storage/src/search.rs:1228`) is the one place
every hit's body is built: decoded from redb, shadow fields rebuilt, then projected
(`:1284`). That covers both search phases, the `id:VALUE` lookup, `search/stream` and both MCP
tools. The cap is applied right after the projection, as `SearchOptions::array_limit`, so it runs
on the shard and a peer never sends the coordinator a 5 MB array it is about to discard. The
string-sort branch calls `fetch_documents` to order its candidates (`:1153`) and passes no cap.

The value travels the way `fields` does: `ClientOp::Search` → `SearchRequest` and
`FetchDocsRequest` (`server/src/node/mod.rs:884`, `:1152`) → `SearchOptions`. Each takes
`#[serde(default)] array_limit: Option<usize>`. The wire is `rmp_serde::to_vec_named`, so a peer
on an older build ignores the field and sends whole arrays. The coordinator therefore applies the
same cap once more after the merge. That pass is idempotent, cuts nothing an up-to-date shard
already cut, and keeps the shard's `_truncated_arrays`, so a mixed-version cluster still answers
within the cap.

The inline keyword joins `MODIFIER_KEYWORDS` in `server/src/query.rs:12` and follows the existing
parsing rules: a keyword only counts where it opens a run of modifiers that reaches the end of the
query, so `ip array 5` is a modifier and `array of addresses` stays query text. One consequence
to document: because an inline `return` list runs to the next keyword, a field literally named
`array` cannot appear in it. The body's `fields` is unaffected.

**Out of scope, filed here so they are not lost.**

- *Decode cost.* The shard still parses the whole stored record (`serde_json::from_slice`,
  `search.rs:1270`) and allocates every element before the cap discards most of them. This item
  saves the network, merge, serialization and client cost, not the shard's decode. A seeded
  deserializer that skips elements past N (`IgnoredAny`) is contained in `fetch_documents`.
  Reopen when `stats.timings_ms.build` dominates a capped search on this dataset.
- *Showing the element that matched.* `string_ipv4:1.2.3.4` can match an element far past the
  first N, so the hit shows none of what made it a hit. Keeping matching elements alongside the
  head needs per-element term matching, which is closer to highlighting than to projection.
  Filed with its design as [P6](#p6--a-hits-matching-elements-come-first).
- *Paging inside an array* (`array_offset`). A caller who needs all 300k elements is doing an
  export, not a search.
- *A per-field cap* (`{"string_ipv4": 50, "*": 1000}`). One number first; a map can be added
  later without breaking the scalar form.

**Tests.** Storage: the cap helper on nested arrays, arrays of objects, `array 0`, exempt key and
sort fields, idempotence, and its ordering after projection. Server: the HTTP body and inline
keyword, refusal above the maximum on HTTP and MCP, the MCP schema's advertised `maximum`, config
validation, and a two-node search over a document with a 300k-element array that asserts the
answer and `_truncated_arrays`. **Docs:** `docs/CONFIGURATION.md`, `docs/API_REFERENCE.md`, the MCP
syntax reference (`crates/mcp/src/syntax.rs`) and guidance, `cameodb.example.toml`, and a
`CHANGELOG.md` entry naming the new default, since existing callers start receiving shorter arrays.

### P2 — One declaration of an index's default fields

✅ **Done 2026-10-20.** Found writing descriptions for a test index: its `GET /_config` listed
the same five fields under `default_fields` and under `searched_by_default`, and a third time as
each field's `default_search`. Not an artifact of two periods — all three came in one commit,
`ee5e76e` (M8): the declaration for a read-modify-write, the effective set for a reader, the
flag per field. On an index that declares its list within the cap the second always equals the
first.

**The state.**

1. *Stored.* `IndexSchema::default_fields` is the only declaration. Present, it is part of the
   schema like its fields — set by `PUT /_config` or `PATCH /_schema`, versioned, no reindex.
   Absent, nothing is declared and the algorithm below decides.
2. *Effective, computed on each search and each read, never stored* (`select_default_fields`):
   the candidates are the fields the built index can search with a bare term — indexed text,
   string or json, not a shadow, not `id`. Declared: the declared names among them, in declared
   order. Undeclared: all of them by name, so every shard picks the same. Then the first
   `[security.limits] max_default_fields`.
3. *Reported* (`GET /_config`, `GET /_indexes`, `describe_index`): `default_fields` only when
   declared, exactly as declared — the one list. Nothing generated in its place: a list there
   reads as a declaration, and written back it becomes one. The effective set is each field's
   `default_search`; `default_fields_truncated: true` when the cap cut it. A search keeps its
   own `_narrowed_default_fields`.
4. *Written.* `PUT` with the key absent declares nothing, `[]` is refused, every name is checked.
   `PATCH` `[]` clears, since an absent key there leaves the list alone. A `PUT` replaces the
   whole schema, so a writer rebuilding the schema of an existing index carries the declaration
   over as it carries descriptions.
5. *Client.* `schema detect`, and `data load` into a new index, declare nothing. A load that
   rebuilds an existing index's schema for another id keeps the declaration. `schema load`
   replaces the schema with the one it is given: a schema file's own `default_fields` and
   descriptions, or none from a data file.

**What changed.**

- `NodeOrchestrator::insert_default_search` no longer writes `searched_by_default`; the
  effective set still feeds `describe_fields`, so `default_search` is unchanged. The HTTP test
  reads the flags in its place and asserts the key is gone from `/_config` and the listing.
- Client: `IndexConfigResponse::default_fields`, carried by `ExistingSchema`, and
  `schema_for_new_id` keeps the names the rebuilt schema can still search with a bare term — it
  drops only a field the new id makes its shadow, which the node would refuse.
- `schema load` needed no change: it already sends a schema file as written and a detected one
  with neither list nor descriptions.
- Docs: the `/_config` key table and example, `CONFIGURATION.md`'s cap section, a `CHANGELOG`
  entry under Changed (a response key removed) and one under Fixed (the `--id` reload).

### P3 — A schema read is a schema write

✅ **Done 2026-10-21.** Found keeping a history of a test index's schema: a saved
`GET /_config` could not be sent back. `PUT` refused it outright — `fields` a list where it takes a
map, `type` and `shadow` where it takes `field_type` and `is_shadow` — and the read was not a
complete definition either. It never reported `index_record_option`, `learned` or
`routing_field_name`, all three in the thumbprint. A missing property is filled with its default
by `normalize_after_deserialization`, so a read rebuilds exactly only where every value is the
default. That index does (its `raw` fields are `string`); a schema `data load` wrote does not:
its category columns are `text` + `raw` + `Basic`. Measured on a probe: the index read
`f3aa477f…`, the schema rebuilt from that read `e1da1e36…`, and the rebuild `PUT` back onto the
populated index was refused, `country: index record option Basic → WithFreqsAndPositions`. The
client worked around it with a guess (`raw` ⇒ `Basic` in `schema_for_new_id`), and the
`index-describe` skill's body builder had the same hole.

**What changed.**

- storage: `IndexSchema` reads `fields` as a map or as a list of named fields
  (`fields_by_name`, a visitor, so a bad field is still reported for what is wrong with it; a
  list naming a field twice or a field without a name is refused); `FieldDef` takes `type` and
  `shadow` as aliases. Read-only keys were already ignored, and the node already decides the
  version, so a read is a declaration. Schemas travel between nodes and to disk as JSON, so the
  wider reader is safe on every path.
- server: `describe_fields` reports each field from a normalized copy — the tokenizer and record
  option the index is built with — plus `learned: true` when set; `schema_response` reports
  `routing_field_name` when it is not `id`. Its doc comment claimed `PATCH` decodes this response;
  `PATCH` reads the stored schema through `FindSchemaInCluster`, and the comment says what the
  response is for now.
- MCP: `describe_index` drops `index_record_option` from each field — no query can act on it —
  and its doc comment, which described a projection that no longer exists, says what it does.
- client: `schema_for_new_id` takes the reported record option; the `raw` ⇒ `Basic` reading stays
  only for a node that reports none.
- skill: `schema_body.py` sends the read itself with descriptions replaced, and after `--apply`
  compares the reads before and after, everything but descriptions.
- tests: storage — a read-shaped and a declared schema hash the same, and without the record
  option the category column does not; a list's names are checked. HTTP — a populated index with
  a loader-style category column, a learned field and a routing field takes its own read back
  `unchanged`, at the same version and thumbprint.
- docs: the API reference's `PUT` section (save and restore with `curl`, the thumbprint as proof),
  the `GET` key tables, and a `CHANGELOG` entry under Added and one under Fixed.

### P4 — Ip fields queried the way addresses are

✅ **Done 2026-10-21.** Measured on a probe index before the change: exact match, sets and ranges
worked for IPv4 and IPv6 alike (tantivy holds every address as IPv6, IPv4 mapped), but

- a bare `8.8.8.8` found nothing in the ip field holding it — ip fields are never default fields,
  since a bare term that is not an address would fail against each;
- `src:10.0.0.0/8` was refused as a malformed address, and `src:10.1.*` likewise;
- `src:>10.1.2.3` matched `2001:db8::1`: IPv4 sits in `::ffff:0:0/96`, so an open IPv4 range ran
  on into IPv6, and `<10.0.0.0` down to `::1`;
- an ip field could not sort: the builder added it without `FAST`, and `can_be_fast` said so;
- a value the field could not hold was refused as `expected Ip, got Text`, naming no value.

**What changed.** In `screen_clauses` (`query.rs`), `screen_ip_leaf`: a bare term that parses as an
address or block becomes `(term OR ipfield:term …)` over the index's ip fields (`PreparedQuery::
ip_fields`, sorted so every shard expands alike); CIDR on an ip field becomes its inclusive range
(`cidr_range`, IPv4 and IPv6, host bits ignored); a trailing `*` on an ip field — the grammar leaves
it in the phrase — is dropped with `ip_prefix_note` naming the block; an IPv4 bound against an open
end clamps it to `0.0.0.0` or `255.255.255.255`. `describe_discarded` gives `IpFormatError` the
forms an ip field takes. `FieldDef::can_be_fast` admits `Ip`, the builder adds `INDEXED | FAST` when
declared (not by default — ranges need no column), and the sort reads the column through
`TopDocs::order_by` with a closure, ranking each address so the collector keeps the order asked and a
document without one last. `SortKey::Ip` carries the address as 32 hex digits rather than a `u128`,
which a JSON number cannot hold exactly; fixed-width, it orders as text the way addresses do, in both
merges. On write, `unstorable_scalar` asks an ip value of the parser the writer uses and
`ip_mismatch` quotes it, with the reason for a CIDR block, a port, or whitespace. The policy is
unchanged: a document with a value the field cannot hold is refused.

Tests: `ip_test.rs` (bare addresses and blocks, CIDR for both families, the IPv4 clamp, prefix and
non-address notes, a numeric sort with a missing value last), an HTTP test (sort through the merge,
the refusal for a plain field, CIDR and a bare address, each write refusal by value), and the two
no-column tests narrowed to the four types that still have none. Docs: the API reference's
column-type list and an *IP addresses* section; the MCP ip type hint.

### P5 — Native json fields: paths, typed values, ranges

✅ **Done** 2026-11-28, in 0.3.11, as decided below; the sort on a path is filed apart
as [P7](#p7--a-sort-on-a-json-path), since done. Filed 2026-10-21 from the json analysis behind OB28/OB29.

**What landed.** `paths` and `expand_dots` on a json field (`FieldDef`), three-state like `fast`:
absent on a stored schema reads `false`, the text-only build and thumbprint it had; a declaration
(`IndexSchema::declare_json_paths`, in `checked_declaration`) and a field inferred from a write
(`FieldDef::new`) take `true`. Both are hashed only when on, reported by `GET /_config`, and a change
on a populated index is a conflict (`409`); either on another type, or `expand_dots` without paths,
is refused with `400`. A json field with paths is fast by default (`fast_by_default`), and only
then can be (`is_fast`). The build gives it `set_fast(Some("raw"))` and `set_expand_dots_enabled`;
the write (`IndexFields::document`, shared with the WAL replay) adds the object beside the text
(`add_json_paths`), tantivy's conversion typing each leaf and reading an RFC 3339 string as a date.
`screen_clauses` keys on a `JsonMode` — text, paths, paths with ranges — so a path takes values,
phrases and sets on a paths field, ranges where the built column is fast, and each refusal names what
works. Sorting a json field is refused, and it is never `sortable` (P7 then sorted a path inside it). On a cluster a schema with paths
is refused while a node lacks the `json_paths` feature. Discovery: `HybridStore::json_paths` lists a
field's paths and types from the term dictionary, one seek per path and type, at most 200; `GET
/_config` and `describe_index` carry them as `paths_seen`, `validate_query` names a path the index
does not hold with the nearest, and `schema detect --report` lists a source's paths, coverage and
kinds. The API reference has a *JSON fields* section. J2 and J3 closed with it.

**Today.** A `json` field is built as tantivy's json field (`add_json_field(name, TEXT)`,
`store.rs`) but written as one string — the value serialized and `add_text` on the field's root
(`schema.rs`). So it is a bag of words: `cells:kn` matches any key or value inside, a path
(`cells.unit:kn`) never matches, a value has no type (`5` is the word "5"), and no range,
comparison or sort can run. Since OB28/OB29 those clauses are reported as dropped rather than
answered with a zero or a 500. The stored document is whole and returned unchanged.

**Measured** with a throwaway tantivy test, one json field fed both the object and today's text:

| Query | object + text | object + text, `fast` |
|---|---|---|
| `cells:kn`, `cells:unit` (bag of words, as today) | ✓ | ✓ |
| `cells.unit:kn` (path) | ✓ | ✓ |
| `cells.amount:5` (typed number) | ✓ | ✓ |
| `cells.amount:>3`, `cells.amount:[1 TO 6]` | tantivy refuses | ✓ |
| `cells.when:[2024-01-01T00:00:00Z TO *]` | tantivy refuses | 0 — an RFC 3339 string stays text |

Feeding both keeps every existing `field:value` query meaning what it does. A value at a path is
matched without a fast column; a range or comparison on a path needs one — `RangeQuery` on json
runs only from the fast column.

**Decided** (2026-10-21):

1. A json field declared or inferred from here on indexes paths (`paths: true`). A stored schema
   without the key reads as `paths: false`: today's text-only build, behaviour and thumbprint, until
   the index opts in and is rebuilt.
2. A string inside a json value that parses as RFC 3339 is written as a date, so date ranges at a
   path work.
3. A json field is `fast: true` by default, so ranges and comparisons at a path work — search
   needs no column, ranges do. The cost is one column per distinct path: cheap for a small regular
   object (a table row), large for a wide or irregular one (a threat-intel record); `fast: false`
   declines it, and `schema detect` reports the path count it profiled so the choice is visible.

**Design.**

- *Schema.* `paths` (and `expand_dots`, tantivy's `expand_dots_enabled`, for keys holding a dot) on
  a json field; `fast` admitted for json in `FieldDef::can_be_fast`. All built-column properties:
  in the thumbprint, reported by `GET /_config` (P3), a change refused with `409` on a populated
  index.
- *Write.* A `paths` field gets the object (`add_field_value`) beside the flattened text; arrays of
  objects index each element under its path; RFC 3339 strings at any depth as dates. The stored
  document is unchanged.
- *Build.* `JsonObjectOptions` from `TEXT`, `set_fast(Some("raw"))` when fast,
  `set_expand_dots_enabled` when asked.
- *Query.* `screen_clauses` keys on the field's mode rather than on "is json": on a `paths` field a
  path takes values, phrases and sets, and ranges and comparisons when fast; a range on the whole
  field stays dropped (no root value to range on); a `paths: false` field keeps today's notes.
- *Discovery.* The client profiler records each json field's paths, their value types and coverage;
  `schema detect` and `--report` print them; `describe_index` lists a field's leading paths (capped)
  and `validate_query` checks a path against them; the MCP json hint and syntax reference say what
  each mode takes; the API reference gets a *JSON fields* section.
- *Sort on a path* (`sort: cells.amount`) reads the path's dynamic column, as the ip sort reads
  its column (P4), the merge key typed by the column — after the rest.

**Cost.** The json field's postings roughly double (paths beside text); fast adds a column per
path; one more walk of each object on write. Existing indexes change only when they opt in and are
rebuilt; a node on an older build reading a `paths` schema builds text-only and its thumbprint
differs, so a cluster is upgraded before such a schema is applied.

**Tests.** A path, a typed value, a date, and ranges at a path on a fast field; the bag of words
unchanged; a `paths: false` field unchanged, notes included; arrays of objects; the thumbprint and
`GET /_config` round trip with the new properties; the profiler's path report.

### P6 — A hit's matching elements come first

✅ **Done 2026-11-02.** Built as decided below, with three departures:

- *Top-level fields only.* "Arrays of scalars, at any object path" (decision 5) became the arrays
  in a document's own fields: a schema field is top-level, and an array inside a json value is
  matched by no clause (P5). Arrays of objects keep their head.
- *No substring prefilter.* The `memchr::memmem` prefilter is unsound under folding and stemming
  analyzers — `Häuser` folds to `hauser`, which is no substring of the element — so it was
  dropped. In its place the term, range and set tests read tokens as they stream, without
  collecting them, and a phrase is collected only for an element holding its first word.
  Measured on a release build, one hit holding 300,000 elements, none matching: an ip array
  adds 4 ms to an 18 ms search, a text array 22 ms.
- *Positions shown are the ones that lead.* `_matched_elements` lists at most the cap; with
  `array 0`, up to `MATCHED_POSITIONS_WITHOUT_ELEMENTS` (100).

Where it is: `storage/src/matched.rs` — `ElementMatcher`, built once per fetch batch from
`PreparedQuery::screened_ast` (the tree `parse` now builds from) and the default fields the
parser was given; `cap_document_arrays_leading` and `lead_with` in `storage/src/projection.rs`,
the cap skipping every `_` key; `fetch_documents` takes `match_query`, finds positions on the
whole record before the projection — a ghost's condition may read a field the projection drops —
and only for top-level arrays the cap cuts and the caller sees. On the node, `ArrayCut` carries
the cap and the switch from the op to `FetchDocsRequest::match_query`; `ClientOp::Search` carries
`match_elements`, both `serde(default)` for older peers. Surfaces: `[search]
match_elements_first` (on), `--match-elements-first`, the body's `matches`, inline `matches
on|off`, the MCP tools' `matches`.

Tests: `matched_elements_test.rs` (each leaf kind, NOT excluded, default fields, a ghost fed and
not fed, projection, `array 0`, the match limit, a match at 250,000 of 300,000), unit tests for
the cap and the phrase check, the inline clause, an HTTP test on both routes, an MCP test on both
tools. Not run: a two-node search through `cluster.sh`; a single node already sends every fetch
to its shards as a `FetchDocsRequest`.

Filed 2026-10-21; redesigned and given priority 2026-11-02. Picks up the second out-of-scope note
of [P1](#p1--a-hits-arrays-are-capped-the-way-its-hits-are).

**Today.** The P1 cap keeps the first N elements of each array in stored order. A clause such as
`domains:"bad.example.com"` matches an element anywhere in the array, often far past N, so the
hit shows none of what made it a hit. An array stored sorted returns its alphabetical head, so the
matching element is reliably absent. The search index sees the whole array; the caller cannot see
which element matched without fetching the array whole, which past `max_array_limit` it cannot.

**Decided** (2026-11-02):

1. **An array that is cut puts its matching elements first.** The elements a query's positive
   clauses match lead, in stored order, up to N; the rest of the cap is filled from the elements
   that did not match, in stored order. No element appears twice.
2. **Only an array that is cut is reordered.** One of N elements or fewer is already whole and
   keeps its stored order, so a response in which nothing is cut is byte-identical to today's.
3. **The hit names what was moved.** `"_matched_elements": {"domains": [812345, 17, 2]}` — the
   stored positions of the leading elements, in the order they lead, keyed by the path
   `_truncated_arrays` uses. With `array 0` the elements are left out and the positions still
   reported: the compact answer to "which ones matched".
4. **On by default, off per request.** `[search] match_elements_first = true`; `"matches": false`
   in the body, `matches off` inline, `matches` on the MCP tools. No count of its own: the array
   cap already bounds the matches.
5. **Arrays of scalars, at any object path, first.** An array of objects, and an array inside one,
   keeps today's head: matching one means deciding which nested value counts. A follow-up.

**Where the facts are** (checked at `888cb27`).

- *The fetch phase has no query.* `search_keys` parses and walks; `fetch_documents`
  (`storage/src/search.rs`) builds every hit — redb read, shadow and ghost reconstruction,
  projection, cap — and on a cluster runs on the owning shard from a `FetchDocsRequest` that
  carries only ids, `fields` and `array_limit` (`server/src/node/mod.rs`). The approximate-sort
  path in `search_keys` also calls it, uncapped, and passes no matcher.
- *The built tantivy query is not enough.* `BooleanQuery::query_terms` visits `MustNot` clauses,
  `RangeQuery` keeps its bounds private, and `PhraseQuery` has no slop getter.
- *The screened AST is, but is not kept.* `PreparedQuery::parse` (`storage/src/query.rs`) builds
  it — `screen_clauses(restore_ranges(ast))` — and hands it straight to the query builder. Before
  it exists, `AND NOT` is rewritten to `-x` / `(* -x)`, shadow names to `id`, dates and facets
  normalized, and a prefix past `min_prefix_length` to a term range; a bare term has no field and
  means the selected default fields, capped by `max_default_fields`.
- *Elements are separate in the index.* tantivy leaves a position gap between a field's values,
  so a term or exact phrase hit always has one element that caused it.
- *Ghost fields.* A ghost column (Q1) is indexed text fed from `Ghost.source` under its `when`
  condition and never stored. A bare term can match only through a ghost's analyzer, and the source
  may be unindexed. The matcher maps a ghost leaf to its source: the source's elements, tokenized
  by the ghost's analyzer, for a document the condition admits, reported under the source's path.
- *The coordinator caps again after the merge* (`cap_hit_arrays`, `server/src/node/search.rs`).
  Keeping the first N keeps the matches, but `cap_document_arrays` (`storage/src/projection.rs`)
  skips only `_truncated_arrays`, and would cut `_matched_elements`.

**The approach.**

1. *Storage — the matcher.* `PreparedQuery` keeps the screened AST and the default fields it
   resolved. A matcher per field, built once per fetch batch from positive leaves only (a `MustNot`
   subtree is skipped): text and string tokenized by the field's analyzer
   (`index.tokenizer_for_field`) — a term, an exact phrase as contiguous tokens, a phrase with
   slop, a prefix range on a token; numeric, date and ip by typed equality, range and set, CIDR as
   its range; `*` and presence give no element evidence. Ghost leaves resolved to their source.
2. *Storage — the cap.* In `fetch_documents`, after the projection: for every array longer than N
   whose field the query names, the matching positions, scanning in stored order and stopping at N;
   a case-folded substring prefilter (`memchr::memmem`) rules out most elements before tokenizing.
   The cap then takes those first and fills from the rest, and records `_matched_elements`.
   `cap_document_arrays` skips every `_`-prefixed key.
3. *The wire.* `#[serde(default)] match_query: Option<String>` on `FetchDocsRequest` and
   `SearchOptions`; the owning shard re-parses it once per batch. A peer on an older build ignores
   it and returns the stored head: clean degradation, documented.
4. *The surface.* The node default, the body field, the inline keyword and the MCP parameter, as
   `array` is plumbed.

**Limits to document.** A phrase with slop can, rarely, match across two adjacent elements; that
hit has no single element to move. Matching is the query's positive clauses per field, not a
re-evaluation of the whole query: for `A AND B` over two fields each moves its own elements.

**Tests.** Storage: the matcher per leaf kind, `NOT` excluded, default-field and ghost expansion,
the prefilter agreeing with the tokenizer, the reorder (matches first, filled in stored order, no
duplicates, an uncut array untouched), the cap leaving `_` keys alone. Server: the body field,
inline keyword and MCP parameter, a 300k-element array matching at position 250,000, `array 0`
with positions, a projected-away field moving nothing, the coordinator's re-cap keeping the order
and the positions, and a two-node search answered by the owning shard. **Docs:**
`docs/API_REFERENCE.md` (P1's "first N in stored order" restated), `docs/CONFIGURATION.md`, the
MCP syntax reference (`crates/mcp/src/syntax.rs`), `cameodb.example.toml`, `CHANGELOG.md`.

### P7 — A sort on a json path

✅ **Done** 2026-11-28, in 0.3.11. Filed the same day as the part of
[P5](#p5--native-json-fields-paths-typed-values-ranges)'s design left for after the rest; built with
the kinds ordered one after another rather than one picked or refused (decided 2026-11-28).

**The problem.** A json field with paths has a fast column per path, and ranges at a path ran on
it, but a sort on one (`sort cells.amount`) was refused with `400`, as a sort on any json field
was. Tantivy's own collectors do not serve it: its typed sort checks the field's declared type,
which is json, and its type-erased sort fails on a segment holding no column at the path. A path
is also free to hold several kinds of value — numbers in most documents and `"n/a"` in a few — and
each shard sorting by whichever kind it holds would leave the merges comparing numbers with strings.

**What landed.**

- *One order across kinds.* Numbers, then dates, then text, then booleans, each kind in the order
  asked, a document with no value at the path last; the kinds keep their order under `desc`, so a
  descending sort on amounts still leads with the amounts. Integers and floats are one kind,
  compared by value across segments typed differently. A document with several values at the path
  sorts by the earliest kind it holds, and within it by the first value.
- *The engine* (`storage/src/json_sort.rs`). `SortByJsonPath`, a tantivy `SortKeyComputer`: per
  segment it opens the path's columns through `dynamic_column_handles`, which resolves `\.` escapes
  and `expand_dots` itself, each as the order-preserving `u64` the column stores (a string as its
  term ordinal); a segment without the path gives every document no value. The segment key is the
  kind's rank and the ranked value; the global key converts it back, so text ordinals never cross a
  segment. `walk_keys` resolves a sort name that is no field of its own with `find_field` and
  takes this arm for a json field.
- *The merges.* `SortKey` gains `JsonDate` (written `{"date": seconds}`, so a date at a path is told
  from a number) and `Bool`. `compare_sort_values` orders by kind before value, whichever way the
  sort goes — the same order the shard used — for the shard merge, the node merge and the MCP
  federated merge alike.
- *Saying so.* `strip_sort_keys`, the boundary every response passes, attaches `_sort_kinds` when
  the page's keys were of more than one kind; MCP search turns it into a note. The page's own kinds:
  a page of numbers says nothing, the page where the text begins does.
- *Refusals and reporting.* `unsortable_sort_field` resolves `root.path` with
  `IndexSchema::json_path_root`: a field without paths, or declared `fast: false`, is refused
  naming the declaration to change, and the field itself names `'field.<path>'`. `GET /_config`
  and `describe_index` report `paths_sortable` on a json field. The sort parser takes an escaped
  dot. `validate_query` reads the sort field as it reads a clause — a path not in `paths_seen` is
  named with the nearest — and warns when the path holds several kinds.

**Tests.** Storage: the kind order both ways and numbers across types (`json_sort`), and end to
end over three segments — integers and a float sharing a column, integers alone, a segment without
the path — with a short page keeping the head of the order; text, an array's first value, dates;
an escaped and an expanded dotted key; the refusal without columns. Server: the guard's cases, the
kind order in `compare_sort_values` and `_sort_kinds`, the escaped sort field, `validate_query` on a
sort, and an HTTP sort over four shards. **Docs:** `docs/API_REFERENCE.md` (*JSON fields*, the sort
note, `paths_sortable`), the MCP syntax reference and guidance, `CHANGELOG.md`.

## Q. Post-0.3.8 features ✅ Done

Features agreed after the 0.3.8 release, for the iterations that follow it. Each is scoped against
the code as it stands at `c04c63b`, so the paths below are where the work starts, not a promise
they will not move. Both came out of loading a multilingual full-text corpus as a test (350,798
passage rows, 376 MB of text, in 17 languages; "the sample" below).

### Q1 — Ghost fields: index columns derived from another field, under a condition

✅ **Done 2026-10-27.** Filed 2026-10-26; revised 2026-10-27 against the code — a change to a ghost
applies from the change on, ghosts leave hits at the shadow rewrite, and the read and write paths
that had to know. Built as written below, with four differences decided in the code:

- *A `text` discriminator is accepted* beside `string`, integer and boolean. A language field
  learned from writes is typed `text`, and the condition compares the stored JSON value exactly
  whatever the column's analysis, so refusing it would refuse the common case for nothing.
- *The put path also strips a ghost's name from the body* (`filter_unstored_fields_owned`, which
  was `filter_shadow_fields_owned`), as a net under the `400`: a write validated against the
  schema before its field became a ghost stores no copy either.
- *`PATCH /_schema` may set `indexed: false` on a ghost*: the builder adds only indexed fields, so
  it is simply no longer fed. A `PATCH` that indexes a source is checked against the
  no-condition rule.
- *The `PUT /_config` answer lists `pending_reindex_fields`* for any field a populated built index
  has no column for, not only a ghost — the `PATCH` answer already did.

The cluster gate is a `features` list on `SchemaReadiness` (`["ghost"]`), empty from a build that
predates it, so the reconcile loop never meets a peer without ghosts. Tests: storage
`ghost_field_tests` (conditions, the complement, serde, fingerprint, every refusal,
`rebuild_changes`) and `tests/ghost_fields_test.rs` (feeding, no condition, stripping, WAL replay,
an unindexed source, a field made a ghost); server `a_ghost_field_is_searched_through_and_never_written_or_returned`
and `a_ghost_change_on_a_populated_index_applies_to_new_writes`; the cluster suite's
`probe ghosts`.

**Measured 2026-10-27** on the same sample (1,039 Gutenberg books, 350,798 rows), each layout on its
own fresh node, allocated size after the merges. The text is stored once in `text_exact`, which is
indexed as written, and `text_en`, `text_de`, `text_fr`, `text_es`, `text_it` and `text_hr` are ghosts
of it fed by `lang`:

| Metadata on each chunk row | Without ghosts | With ghosts | redb | Tantivy |
|---|---|---|---|---|
| parent key and `lang` | 1,407 MB | **820 MB** (−42%) | 524 MB | 295 MB |
| plus title and author | 1,447 MB | **859 MB** (−41%) | 558 MB | 299 MB |
| the full book core | 1,511 MB | **926 MB** (−39%) | 621 MB | 304 MB |

Below the derived 860–875 MB: the Tantivy side shrank as well, because the layout without ghosts
also needed a `text_other` column for the languages with no stemmer, while with ghosts those are
searched in `text_exact` itself and indexed once. Hit counts on 35 queries — stemming, phrases, the
five Snowball languages, Serbian in both scripts, default fields, metadata filters, language
isolation — equal the layout without ghosts on 33; the other two find Cyrillic headings the old
layout's client-side transliteration had missed.

**Found in that measurement, fixed 2026-10-27.** A ghost could be named the index's
`routing_field_name`: no document carries it, so writes fell through to the id and every delete was
refused for want of a routing key no hit could supply. `validate_ghosts` refuses it. The API
reference and the changelog said a write naming a ghost is refused with `400`, which holds for
`PUT /document`; `_bulk` and `document/stream` report it in `errors` and write the rest of the batch,
as for any document they will not take, now said there and covered by the server test. The
`describe_index` tool description now says what the `ghost` object is, since the resident
instructions are at their word budget.

**Today.** Every analyzer an index wants on a text costs a copy of the text in redb. A Tantivy
column is fed from the document body, by field name (`SchemaFields::document`,
`storage/src/schema.rs`), and redb keeps that body whole, so to search one text stemmed and exact,
or stemmed by the language of its row, the document carries the text once per field. Measured on
the sample, rows with only a parent key and `lang` beside the text, each variant loaded on its own
fresh node and measured after the merges, allocated size:

| Layout | redb | Tantivy | Total |
|---|---|---|---|
| text in a stemmed language field and in `text_exact` (what a schema needs today) | 1,055 MB | 350 MB | 1,407 MB |
| the stemmed language field only | 524 MB | 180 MB | 705 MB |
| `text_exact` only, no stemming | 524 MB | 190 MB | 715 MB |
| **ghost: the text once, a stemmed column beside the exact one** | **about 524 MB** | **about 330–350 MB** | **about 860–875 MB** |

The last row was derived before the feature was built (the measured sizes are above): the Tantivy side is the same content as the first row (a
column per analyzer), and the redb side is the second row's. It is 38% below today's layout and 22%
above having no stemming at all.

**The feature.** A field property, `ghost`, says where a column's values come from instead of the
document body:

```json
"text_en": {
  "type": "text", "tokenizer": "en_stem",
  "ghost": {"source": "text_exact", "when": {"field": "lang", "in": ["en"]}}
}
```

Written in prose as `ghost(text_exact, lang, ["en"])`, `ghost(text_exact, lang, not ["en"])` for
the complement, and `ghost(text_exact)` for a ghost with no condition. A ghost is an indexed text column that is never stored and never in a document: for
a document whose body has the source field and which matches the condition (`when.field` equal to
one of the `in` values, or not, for `not_in`), the source's value is added to the ghost's column, under
the ghost's own tokenizer. Otherwise the ghost holds nothing for the document. redb keeps the body
as written, so the text is stored once.

- **A list of values.** `in` is an array, one value or many: Serbian, Slovenian, Bosnian,
  Montenegrin and Croatian text all feed one `hr_stem_fold` column,
  `"in": ["hr", "sr", "sl", "bs", "cnr"]`. A scalar is read as a list of one.
- **The discriminator is a string, integer or boolean field** of the document, and every value in
  the list has its type. Strings compare exactly (case included). An array-valued discriminator
  matches `in` when any element is in the list. A document without the discriminator, or with a
  value of another type, does not match `in`.
- **`not_in` is the complement of `in`, decided 2026-10-27.** `"when": {"field": "lang",
  "not_in": [...]}` matches exactly the documents that `in` with the same list does not: an array
  discriminator none of whose elements is in the list, and a document with no discriminator or one
  of another type. One rule rather than a second set of edge cases, and it makes a pair of ghosts on
  one list cover every row with the source exactly once. A condition has `in` or `not_in`, not both.
  It is the easier form wherever the rest is the open set: "every language without a stemmer" is
  `not_in` the stemmed ones, and a language that first appears next year is covered from its first
  write without a schema change.
- **A source feeds any number of ghosts**, and a document can match several of them; conditions
  need not be disjoint. Kept in step by hand: a value added to a stemmer's `in` but not to the
  catch-all's `not_in` is indexed in both columns — searchable, and scored twice in a default-field
  search, not lost.
- **A ghost without a condition, decided 2026-10-27.** `when` omitted: every document whose body
  has the source feeds the ghost. `"text": {"type": "text", "tokenizer": "default"}` and
  `"text_stem": {"type": "text", "tokenizer": "en_stem", "ghost": {"source": "text"}}` is a
  single-language index searched by exact form and by stem with the text stored once — the first
  row of the table above, at the size of the last, and the case most indexes have, since most hold
  one language. It is also the way to give an unindexed source one column under an analyzer of the
  operator's choosing, and to try an analyzer beside the column in use before switching to it.
- **A catch-all is optional.** With an indexed source, languages without a stemmer need no ghost:
  the source column, with the default tokenizer, is what they would have had. With an unindexed
  source, a `not_in` ghost is what keeps them searchable (below).
- **The source is an array of strings the way a text column is:** each element is indexed, with
  the position gap between elements a text field already has.

**What the schema refuses,** at `PUT /_config` and `PATCH /_schema`, in the way `validate_tokenizers`
and `validate_default_fields` refuse today:

- a `source` that is not declared, is not `text` or `string`, is itself a ghost (no chains), or is
  `id` or a shadow field — the put path strips a shadow name from the body before the document is
  built (`filter_shadow_fields_owned`), so a ghost on one would always be empty;
- a `when.field` that is not declared, is a ghost, or is not a string, integer or boolean field; a
  `when` with both `in` and `not_in`, or neither; an empty list in either (an empty `not_in`
  would mean every document: omit `when` for that); a value of another type than the field;
- a ghost that is `stored`, `fast` or `id`;
- a ghost with no condition on an indexed source, under the source's own analysis (tokenizer and
  record option, compared as `rebuild_changes` compares them): it would build the source's column a
  second time.

**The source may be unindexed, decided 2026-10-27.** A ghost reads its source from the stored
body, not from the source's column, and redb keeps every field of the body whatever its `indexed`
flag says — the put path strips shadow names and nothing else — so the source needs no column of
its own. Its life is its own, and the ghosts it feeds are untouched by it:

- *Declared unindexed.* No column is built for it; its value is in redb, comes back in every hit,
  and feeds the ghosts from the first write.
- *Indexed later* (`PATCH /_schema`, `indexed: true`). `FieldEdit::apply` pins it, clearing
  `learned`, as any promotion does. A shard that holds documents has no column for it, so it is
  `pending_reindex` there (`unbuilt_promotions`) like any field declared ahead of the index.
- *No longer indexed* (`indexed: false`). The builder stops feeding its column (it adds only
  `indexed` fields); the terms already in it stay until a rebuild and are not reachable, since a
  clause naming a non-indexed field is dropped with `non_indexed_field_note`. The ghosts go on
  being fed. `FieldEdit::apply` needs no new check for this.
- *Removed from the declaration* (a `PUT /_config` that leaves it out). Refused while a ghost names
  it, the way `validate_default_fields` refuses a listed field that is no longer indexed: "remove
  the ghost first, or in the same request". `merge_learned` treats a declared field a `PUT` leaves
  out as removed on purpose, and the next write carrying it would add it back as a learned field —
  the ghost would read a field the schema says it does not know. `indexed: false` is the way to
  stop indexing it.
- *A learned source.* A write cannot break the type rule — a learned text field only widens to
  text (`TantivyFieldType::widened`) — but the declaration that names it as a source clears its
  `learned`, as a promotion does, so the source is a declared field from then on.

A query naming an unindexed source has its clause dropped as today, and the note names where the
text is searched instead: "field `text_exact` is not indexed; its text is searched through
`text_en`, `text_hr`, …".

**What an unindexed source asks of the operator.** A row whose discriminator matches no ghost is
not searchable by its text at all. Covering those rows is a catch-all ghost — for an index with a
ghost per stemmer, a `text_other` ghost under the `default` tokenizer with
`"not_in": ["en", "de", "fr", "es", "it", "hr", "sr", "sl", "bs", "cnr"]`, the union of the stemmer
ghosts' lists. A language that shows up later is covered from its first row; one that later gets a
stemmer is moved by adding it to that ghost's `in` and to this `not_in` in one change, which by the
rule below applies to new writes. And the exact word forms of a stemmed language are no longer a
column of their own: only the stemmed one is.

A write whose body names a ghost is refused with `400`, naming the field, rather than dropped:
the value would be neither stored nor indexed, and nothing would say so. The check goes in
`validate_document` (`server/src/node/search.rs`), beside `disagreeing_shadow_field`; and
`evolve_field` (`schema.rs`) leaves a ghost alone, as it leaves a shadow field.

**Where the facts are.**

- *One builder for the write and the replay.* `SchemaFields::document` (`storage/src/schema.rs`) is
  called from exactly two places, the put path (`store.rs`, before the redb transaction opens) and
  the WAL replay (`store.rs`, in recovery), so a document indexes on recovery as it did when
  written. The ghost columns are added there, reading the stored body, and so need nothing the
  recovery does not have. The put path also strips shadow fields from the body before it is stored
  (`filter_shadow_fields_owned`): a precedent for the body and the index differing, in the other
  direction. Two rules in the builder:
  - *The body loop skips a ghost's name.* A body written before its field became a ghost still
    carries the value (below); the column is fed from the source alone, or a replay of such a
    document would index both copies.
  - *The ghosts are read from the `IndexSchema` the builder is handed,* not cached in
    `SchemaFields`: an index opened from disk gets its `SchemaFields` from the Tantivy schema alone
    (`load_fields_from_existing_index`, `store.rs`), which knows nothing of sources or conditions.
    A walk of the ghost list per document is cheap beside tokenizing the text; cache it only if a
    bench says otherwise.
- *The column build already takes any indexed text field.* `create_schema_from_definition`
  (`store.rs`) skips only `id`, `_seq`, non-indexed and shadow fields; a ghost is `indexed`, not
  shadow, and builds as a text column with its tokenizer and record option. `SchemaFields`
  records it in `indexed_fields` and `built_types` like any other.
- *The schema owns the rest.* `FieldDef` gains the property (`schema.rs`, beside `is_shadow`); the
  fingerprint (`fingerprint_of_effective`) includes source, field, operator and values — and a
  marker of its own for a ghost with no condition, so that none hashes like any list — since two nodes must
  agree on which documents a column holds; `normalize_after_deserialization` leaves it alone;
  `rebuild_changes` knows it (below); `GET /_config` reports it, `stored` false.
- *The schema takes a ghost out of every hit, the way it puts a shadow name in.* Every hit is built
  in `fetch_documents` (`storage/src/search.rs`) — both search paths and the `id:VALUE` lookup — and
  its one rewrite of the stored body, `reconstruct_shadow_fields_owned`, is where a ghost's name is
  removed, gated by a `has_ghost_fields()` as the shadow branch is by `has_shadow_fields()`. Before
  the projection and the array cap, as the shadow rewrite is, so a document written before its field
  became a ghost (and still holding the value) and one written after answer alike.
- *A projection naming a ghost says why it is empty.* `unknown_projection_fields`
  (`server/src/node/search.rs`) counts every schema field as known, so `fields: [text_en]` would
  return hits without it and no word. It gets the dropped-clause note other projections get, naming
  the source: "`text_en` is a ghost; its value is in `text_exact`".
- *A sort on a ghost is refused.* `unsortable_sort_field` lets a non-fast `text` field through and
  orders the candidates from the stored body afterwards; a ghost has no value there, so every row
  would sort as missing. It refuses a ghost by name, pointing at the source.
- A ghost can be a default search field (it is an indexed text column), so `default_fields` can
  list the language columns and `text_exact`.

**A change to a ghost is valid from the change on.** The rule, decided 2026-10-27: a schema change
that turns a field into a ghost, or changes the values of a ghost's condition, applies to writes
from that point; documents already written keep what they were indexed with until they are written
again. Nothing is backfilled and nothing is refused for being populated, with one exception the
engine imposes — a built Tantivy index's columns are fixed, so a column that does not exist yet
cannot be written into. `rebuild_changes` then knows three cases:

1. *An indexed field becomes a ghost* (today's `text_en`, fed from `text_exact` on `lang`), or a
   ghost becomes a plain field again. The column, its type and its tokenizer stay, so documents
   written before and after share it and answer the same queries. Old bodies keep the value in
   redb — the saving applies to documents written after the change, until the old ones are written
   again — and the hit rewrite above keeps it out of the answer. Accepted; reported as
   `applies to new writes`, not as a conflict. Today `rebuild_changes` compares type, tokenizer,
   record option and `fast` only, and would see no change here at all: it has to report this one.
2. *A ghost's `source` or `when` changes* (`bs` added to `text_hr`). From the change on, new `bs`
   rows feed the column; old ones do not until rewritten, and a value taken out leaves its old rows
   in the column. Adding a condition to a ghost that had none, or taking it away, is the same kind
   of change. Accepted and reported the same way.
3. *A ghost is added to an index whose shard already holds documents.* That shard has no column for
   it: `pending_reindex`, not searchable there until rebuilt, as for any field declared ahead of the
   index. An empty index, or a shard built fresh, gets the column and works from the first write.

A changed tokenizer or type on a ghost stays a conflict refused with `409`, as on any built column:
a query would be analysed differently from the terms the column holds.

The old copies are disk only. Two ways to take them back: write the documents again, or have the offline `cameodb compact --rewrite` ([F11](#f11--the-disk-a-delete-frees-was-never-returned))
drop ghost names from the bodies it rewrites. Case 3, and any wish to make cases 1 and 2 hold for
old rows too, is [D1](../ROADMAP.md#d1--reindex): the condition reads only what redb holds, so rebuilding a shard
from its documents under the new schema fills the ghosts exactly as the writes would have, and D1
stops needing the source to be re-ingested.

**Migrating an index that writes its text twice** is then one schema change and a change in the
writer, no reload. Take an index that writes every row's text to `text_exact` and again to a field
per language: `text_en`, `text_de`, … become ghosts of `text_exact` on `lang`, `text_hr` with
`"in": ["hr", "sr", "sl", "bs", "cnr"]` (after [Q2](#q2--the-croatian-analyzers-read-serbian-cyrillic),
so a writer that transliterated Serbian before writing need not), a `text_other` field that repeated
`text_exact` under the same `default` tokenizer for the languages without a stemmer leaves
`default_fields`, and the writer stops sending the language fields from the same moment — a write
still naming one is refused once it is a ghost.

The two layouts such an index can choose between, both with the text stored once, in its original
script:

| Layout | Columns | Allocated size, sample |
|---|---|---|
| source indexed: `text_exact` searched for exact forms and for the languages without a stemmer, a ghost per stemmer | exact + stemmed | about 860–875 MB (derived; the table above) |
| source unindexed: a ghost per stemmer, and `text_other` a `not_in` ghost for the rest | one per row | about 705 MB — the columns of the "stemmed language field only" row, measured |

The second builds what the "stemmed language field only" row built, with one difference: there the
writer stored only the language field, so text it had transliterated was stored transliterated;
here redb keeps the original script and the analyzer folds it (Q2).

**On a cluster.** The schema is decided once and stored on every node (`PrepareSchema` and
`ApplySchema`), and no document or wire message changes. A peer on a build that does not know
`ghost` deserializes the schema without it (`FieldDef` has no `deny_unknown_fields`) and builds a
plain text column that is never filled. That is not silent: the peer's stored schema then hashes
differently, and thumbprints are compared at apply and at reconcile (`schema_change.rs`), so the
likely result is a divergence reconciled again and again rather than one quiet empty column — to
be confirmed by tracing the reconcile loop. The `PUT` already needs every node connected, but not
at one version. The lean is a gate at `PrepareSchema`: a proposal with a ghost in it is refused
while any peer is on a build that does not know the property, rather than documenting "upgrade
every node first".

**Tests.** Storage: the document builder per condition kind (string, integer, boolean, array
discriminator, missing discriminator, wrong type, several values, several ghosts on a source,
overlapping conditions, an array source), each for `in` and for `not_in`, and an `in`/`not_in` pair
on one list feeding every document exactly once, and a ghost with no condition feeding every
document with the source and none without it; a ghost document and the same document replayed from the
WAL give equal Tantivy documents; a body that still carries the ghost's name indexes the source's
value only; the stored body holds no ghost; the fingerprint moves with the condition;
`rebuild_changes` for each of the three cases and the `409`; every refusal above. Server:
`PUT /_config` with ghosts, a write refused for naming one, a search by stem on a ghost and an exact
search on the source finding the same row, `GET /_config` reporting the property and a saved read
restoring it (P3); a populated index whose plain field becomes a ghost — old and new rows both
found by stem, neither hit carrying the field, the old row's redb body unchanged; a condition value
added on a populated index reaching new rows only; a ghost added to a populated index reported
`pending_reindex`; `fields: [ghost]` answered with the note, a sort on a ghost refused; an
unindexed source feeding its ghosts and coming back in hits, then indexed (`pending_reindex` on a
populated shard), then no longer indexed with its ghosts still fed, and a `PUT` that leaves it out
refused while a ghost names it; a query on an unindexed source answered with the note naming its
ghosts; an update
that changes the discriminator moving the row between ghosts. Cluster: a three-node schema with ghosts, and a
write through each node. **Measure** the table above on the sample, redb and Tantivy
separately, with and without ghosts. **Docs:** `docs/API_REFERENCE.md` (the field reference and the
tokenizer table), `docs/ARCHITECTURE.md` (the write path), the MCP syntax and schema descriptions
(`crates/mcp/src/syntax.rs`, `guidance.rs`, `server/src/mcp/schema.rs`, `discovery.rs`), and a
`CHANGELOG.md` entry.

**Not in this item:** deriving a value by transformation (a transliteration, a lower-casing)
rather than by analysis — the analyzer does that, and Q2 puts the Serbian one there; a
ghost fed from several sources; a condition on more than one discriminator or on a range.

### Q2 — The Croatian analyzers read Serbian Cyrillic

✅ **Done 2026-10-27.** `SerbianCyrillic` (`storage/src/analysis/croatian/cyrillic.rs`) is a token
filter placed right after the lower-caser in both chains, so before the ASCII fold in
`hr_stem_fold` and before the stemmer in both. It maps the 30 small letters of the Serbian
alphabet — `љ`, `њ`, `џ` to `lj`, `nj`, `dž`; `ђ`, `ћ`, `ч`, `ш`, `ж` to `đ`, `ć`, `č`, `š`, `ž` — and
the fold then takes `đ` to `d` as it does for Latin text. A token with no byte of the Cyrillic
block is passed over in one scan. Filed to wait on Q1, which wants it: a ghost reads the source
text as it was written, so a transliteration a writer does before sending the text has no place
to happen.

**Per token, decided 2026-10-27.** The filing said letters outside the Serbian alphabet pass
through unchanged; per letter, that turns Russian `язык` into `яzыk`, a term of neither script. A
token is mapped only when every Cyrillic letter in it is Serbian, and otherwise left whole —
Russian, Bulgarian, Ukrainian and Macedonian words alike. Montenegrin `с́` and `з́` are out: the
tokenizer splits a word at the combining accent before any filter sees it, and the model has no
`ś` or `ź` either.

**In the analyzers themselves, decided 2026-10-26.** No new name: a Cyrillic word used to reach the
stemmer unchanged and be left as it was, so mapping it only adds matches. The one effect, in the
CHANGELOG with a reindex note: a field that already holds Cyrillic text was indexed with Cyrillic
terms, and a Cyrillic query is now analyzed to Latin ones. `rebuild_changes` compares analyzer
names, not behaviour, so nothing refuses or reports it. (Filed and not taken: new names such as
`hr_stem_cyr`.) A token at the 128-byte cap whose `џ` becomes `dž` comes out a byte or two over
it; the cap keeps long atoms, it does not bound a term.

**Measured** on the 3 Serbian Cyrillic texts of the multilingual sample (471 passages, 71,831
tokens), against the same text transliterated letter for letter by the writer: 16 tokens differ,
every one a Russian or Bulgarian word in a citation (`Уваровъ`, `Сборникъ`, `Пещерата`) that the
reference half-mapped and the filter left whole. No Serbian word differs. The stemmer changes
55.3% of the tokens under `hr_stem` (60.4% under `hr_stem_fold`, counting folds).

**Found: the model is ijekavian.** The Serbian texts are ekavian, and an ekavian form meets its
ijekavian word only where the corpus had it: `време` → `vrijeme`, `лепа` → `lijep`, `деца` → `dijete`,
but `песма` stays `pesma`, `бела` stays `bela`, and the suffix rules send `река` to `reći` and `дете`
to `dati`. The same with Latin input, so a lexicon matter, not a script one. Judged not worth an
item, 2026-10-27: an index keeps ekavian and ijekavian text apart in practice, and a query in one
variant against text in the other is rare.

**Tests.** Every letter and digraph; Russian, Ukrainian and Macedonian tokens left whole; mixed
and digit tokens; Cyrillic and Latin spellings of twelve phrases analyzing to one term under both
analyzers, capitals included; `hr_stem` keeping `ћ` and `ч` apart where `hr_stem_fold` joins them;
every word of the stemmer's 3,642-word sample analyzing as it did through the chain without the
filter. An ignored test, `measure_hr_cyrillic_against_a_reference`, reads a JSON-lines file of
Cyrillic and reference Latin pairs (`HR_CYRILLIC_SAMPLE`) and prints the figures above. Docs: the
tokenizer table and the analyzer notes in `docs/API_REFERENCE.md`, `docs/ARCHITECTURE.md`, and a
`CHANGELOG.md` entry with the reindex note.

# Part II — Phase history, measurements and settled decisions

## R. Key and tenant provisioning — delivered items

The introduction to this group, its decisions and its open item are in [ROADMAP.md](../ROADMAP.md), under [R. Key and tenant provisioning](../ROADMAP.md#r-key-and-tenant-provisioning--partial).

### R1 — Included key and tenant files, reloaded when they change

✅ **Done 2026-11-01**, single node. `include` reads key and tenant files relative to the config
file's folder, adding keys and tenants only and refusing duplicates by file (`92007b4`); tenant
quotas swap live through `TenantLimits` with the usage reading kept (`cf876c7`); a tenant's
`allowed_indexes` bounds its keys and every scope takes `prefix-*` (`ff3a556`); a `notify`
watcher on the include folders reloads on change, on every platform (`d816751`); `keys.d` in the
DEB, RPM and MSI, with `ReadWritePaths` under systemd (`7da20b5`). Validated by
`scripts/validate/provisioning.sh` on macOS and on Linux arm64 (musl binary in a container, inotify watcher); not yet on the Windows MSI.

**Today.** Keys are `[[security.api_keys]]` in the one config file, a digest inline or behind
`key_hash_file` (`auth.rs`). `KeyReloader::reload` re-reads that file on `POST /_admin/keys/reload`
or SIGHUP and swaps the ring. A changed `[security.tenants]` is reported as not applied until a
restart: `TenantQuotas` (`node/quota.rs`) holds its limits in a plain `HashMap` built once in
`orchestrator.rs`. Windows has no SIGHUP, so a reload there is HTTP-only.

**Design.**

- *Config.* `include = ["keys.d/*.toml"]`, relative to the config file's folder — so
  `/etc/cameodb/keys.d` under the Linux packages and `C:\ProgramData\CameoDB\keys.d` under the MSI,
  with no per-OS default. Globs; files read in sorted order; dotfiles and `*.tmp` skipped, so a file
  being written is never read half-done.
- *Merge.* Add, never override. Keys append; a tenant table is added. A digest or tenant name
  defined twice — across files, or between a file and `cameodb.toml` — is refused, naming both
  files. Any other key in an included file is refused, naming it — except R2's `[provisioning]`
  table, which R1 parses and keeps with the tenant so the format is fixed before the API writes it.
- *Strictness.* As today: a bad file is refused at startup, and on reload the previous ring stays in
  effect. The admin-lockout check on reload is unchanged.
- *Reload on change.* A watcher (`notify`) on every included file and folder, debounced, runs the
  same reload SIGHUP does. Event-driven, and it gives Windows a reload without HTTP.
- *Tenant index scope.* `allowed_indexes` on `[security.tenants.<t>]`, and on keys, takes exact names
  or a prefix ending in `*` (`"acme-*"`); a bare `*` is refused — omit the field instead. A tenant
  key's scope is the tenant's intersected with its own, applied wherever `allows_index` is today, so
  listings, MCP and implicit index creation follow it. Refused at load: a key list or an
  `index_overrides` entry reaching outside its tenant's scope, and two tenants' scopes that overlap
  (one pattern's literal part a prefix of the other's). A tenant without the field keeps today's
  behaviour, and a key with no `tenant` is scoped by its own `allowed_indexes` alone — tenants are
  opt-in, and no existing deployment changes.
- *Live tenant quotas.* `TenantQuotas::limits` behind an `ArcSwap`, swapped by the reload; `usage`
  and its refresh are untouched, so what a tenant has used survives the swap. `security.tenants`
  leaves the not-applied list.
- *Packaging.* The DEB/RPM postinst creates `/etc/cameodb/keys.d`, `cameodb:cameodb` `0750`: the node
  writes it (R2). The MSI adds `keys.d` under `DATAROOT`, `Permanent`, with the service SID given
  modify where `keys` gives it read. `keys/` and `cameodb.toml` stay read-only to the service — the
  operator's own keys keep the protection the `.wxs` comment describes; the provisioned ones do not,
  and `docs/DEPLOYMENT.md` says so.

**Tests.** Scope: an `acme-*` tenant's key reaches `acme-docs`, is `403` on `beta-docs`, lists only
`acme-*`, and mints `acme-new` but not `other`; a key narrowed to `acme-wiki` reaches only that;
a key list outside the tenant's, an override outside it, overlapping tenant scopes and a bare `*` are
each refused at load; a tenant without the field behaves as today. Merge: append, a duplicate digest across two files, a duplicate tenant, a stray setting,
a relative path against the config's folder. Reload: a file added, changed and removed, each seen by
the watcher; a bad file leaves the ring as it was. Quotas: a lowered `max_indexes` refuses the next
create; the usage reading survives the swap.

### R2 — The `key-manage` capability and the tenant API

✅ **Done 2026-11-01**, single node. The `key-manage` capability, `provisioner` role and
`allowed_tenants` (`71bb15a`); `[security.managed_files]` and the store writing tenant files,
with rollback and `If-Match` (`2f2637c`); `/_keys` for keys with no tenant, which the
provisioning service's first version uses (`921060d`); tenants and individuals on one node,
separation left to the service (`e93c9d5`); `client keys` and `client tenants` and the SDK calls
(`c8ab89c`); the live suite, 41 checks (`f7b968a`). Added 2026-11-01 after the first cut:
`PATCH /_keys/{key_id}` changes a no-tenant key's `allowed_indexes` in place, the list required
and replacing the old one (`143f1b6`), and a `provisioner` key with its own `allowed_indexes`
grants, and scopes tenants, only within that list — `403` otherwise, and a key with no list is
refused to it (`af746bc`); both validated on Linux and across a restart (`55fd6a7`). On a cluster
a change applies on the node that received it until R3.

**Design.**

- *Capability.* `Capability::KeyManage`, held by a fourth role, `provisioner`, which holds nothing
  else — no read, no write, no `/_admin/*`. A deliberate exception to the "no fourth role" comment on
  `Role`: this is a different authority, not one between two existing ones. `admin` holds it too.
- *Routes.* Outside `/_admin`, which the `external` profile turns off and which a public node is:

  | Route | Does |
  |---|---|
  | `PUT /_tenants/{t}` | Create the tenant, or set its quota (`max_indexes`, `max_bytes`) |
  | `GET /_tenants`, `GET /_tenants/{t}` | The tenants; one tenant's quota, usage and keys |
  | `DELETE /_tenants/{t}` | Remove the tenant and every key it has; refused with `409` while it owns an index |
  | `POST /_tenants/{t}/keys` | `{role, label, allowed_indexes?, index_overrides?}` → the key once, its `key_id` |
  | `DELETE /_tenants/{t}/keys/{key_id}` | Revoke one key |

  A listing carries `key_id`, `label`, `role` and scope — never a digest, never a key.
- *Tenant scope through the API.* `PUT /_tenants/{t}` takes `allowed_indexes`; omitted, it is
  `["{t}-*"]`, so every API-made tenant is scoped from its first key. A provisioner bounded by
  `allowed_tenants` may set only patterns beginning `{t}-`, so a partner's tenants cannot reach past
  their own names. A key's `allowed_indexes` in `POST /_tenants/{t}/keys` must fall inside the
  tenant's scope (`400` otherwise); omitted, the key has the tenant's whole scope.
- *No escalation.* A key the API makes is at most `writer` and always has its tenant. `admin` and
  `provisioner` keys are written by an operator, in `cameodb.toml` or `keys/`.
- *Where.* `[security.managed_files]`: `dir`, relative to the config file's folder; `keys`, the
  file name of keys with no tenant (`"keys.toml"`); and `tenant`, a file name holding `{tenant}`
  exactly once (`"{tenant}.toml"`, `"tenant-{tenant}.toml"`) — no path separator, no leading dot.
  Refused at startup: a missing `dir`, neither name given, a malformed name, and a file no
  `include` pattern reads back, since a file the node writes and never reads is a
  tenant that silently has no keys. Without the section the tenant routes answer that tenant
  management is not configured. A tenant name the API accepts is letters, digits, `.`, `_` and
  `-`, starting with a letter or digit, so a name never becomes a path; hand-written tenants
  keep the names they have.
- *Writes.* The node owns the file `name` gives for a tenant it manages. Each change is
  read–change–write under one lock, written to a temp file starting with a dot in `dir`, fsynced,
  renamed; then the ring and the quotas are swapped directly, without waiting for the watcher. A
  file already at that path that is not the node's — no `[provisioning]`, or another tenant's —
  is never overwritten: `409`.
- *Ready for the cluster.* Everything R3 needs is written from the start, so R3 adds behaviour,
  not a format change. An API-written file opens with a `[provisioning]` table — `revision`
  (raised by one on every change to the tenant), `written_by` (the node id that made the change,
  R3's tie-break) and `written_at` (RFC 3339) — the one table besides keys and tenants an included
  file accepts. A file without it is hand-written: loaded, never rewritten by the API, which refuses
  to manage a tenant defined there with `409`. Every tenant response carries `revision`, and a
  change may send `If-Match: <revision>`, refused with `412` when the tenant has moved on — on one
  node that catches a provisioning service racing itself; in R3 it is the same check across nodes.
- *Who holds `provisioner`.* The operator, never the API: a `provisioner` key is minted with
  `cameodb keygen --role provisioner --label <service>` when the node is installed, its digest put
  in `cameodb.toml` or `keys/` — the operator-owned, service-read-only places — and the key handed
  to the provisioning service's secret store. It is that service's one credential to the node. It
  reads and writes no data: a tenant's data is reached with that tenant's keys, which the service
  mints and gives to the tenant's users and agents. The API caps what it mints at `writer`, so a
  provisioner cannot mint another provisioner or an admin. Rotation is any key's: mint a second,
  move the service over, remove the first. A deployment with no provisioning service needs no such
  key — `admin` holds `key-manage`, so an operator drives the same routes with an admin key.
- *`allowed_tenants`.* A field on `[[security.api_keys]]`: exact names, or a prefix ending in `*`
  (`"partner-x-*"`) — a provisioning service creates tenants as companies sign up, and an exact list
  would need an operator edit for each. Omitted means every tenant. Honoured on every tenant route:
  `PUT` of a tenant outside it is `403`, and `GET /_tenants` lists only what it allows, as
  `/_indexes` lists only what `allowed_indexes` allows. An empty list is refused at load, as an
  empty `allowed_indexes` is, and so is the field on a key that does not hold `key-manage`, where it
  would read as a restriction and be none. Operator-written only: the API never mints a key that
  carries it.
- *In a cluster, until R3.* A change applies on the node that received it and on no other; the
  API reference says so, and the response names that node.
- *Audit.* Each change is an audit event: who (the provisioner's `key_id`), which tenant, which
  `key_id`, never the key.

**Tests.** A provisioner can reach the tenant routes and nothing else; a writer and a reader cannot
reach them. An attempt to create an `admin` key is refused. A created key authenticates at once,
and fails at once after its revoke. Two concurrent creates for one tenant both land. A tenant with
an index refuses deletion. A stale `If-Match` is `412` and changes nothing; every change raises
`revision` by one and records `written_by`. A tenant defined in a hand-written file is `409`.
`keygen --role provisioner` mints a key that reaches the tenant routes and no data.
A tenant made without `allowed_indexes` is scoped `{t}-*`; a bounded provisioner setting
`["beta-*"]` on `partner-x-acme` is `403`; a key list outside the tenant scope is `400`.
`allowed_tenants`: a provisioner bound to `partner-x-*` creates `partner-x-acme`, is `403` on
`acme`, and lists only its own; an empty list and the field on a `writer` are refused at load. A key appears in no response but the one that created it, and in no log.

**Keys without tenants (`/_keys`).** `POST /_keys` mints a `writer` or `reader` key with its own
`allowed_indexes` and no tenant into the `keys` file; `GET /_keys` lists that file's keys;
`DELETE /_keys/{key_id}` revokes one. `key-manage` without `allowed_tenants` — a provisioner bound
to some tenants manages those tenants only. A tenant whose file would be the `keys` file is
refused. **Tests:** with no `[security.tenants]` anywhere — keys in included files scoped by
their own exact and prefix lists, listings filtered, a changed file reloaded, no quota measured or
enforced; through `/_keys`, a minted key authenticates and is scoped by its list, survives a
restart from the file, fails after revoke, a stale `If-Match` is `412`, a pattern the loader
refuses is `400` and undone, an `admin` key is `403`, and a bounded provisioner is `403`.

### R4 — An override that cannot match is refused

✅ **Done 2026-12-19.** `index_overrides` took exact names, but nothing checked that its names were
index names. `{ "acme-*" = "reader" }` on a key scoped `acme-*` passed the scope check at load,
because the text `acme-*` starts with `acme-`, and was never consulted, because no index name
holds `*`. The key kept its whole role everywhere: protection that read as present and was not,
which [M5](#m5--per-index-capability-subtraction) set out to refuse. The API reached it too, since
it wrote a minted key's `index_overrides` as given.

**Built.** `auth::override_name_problem` checks a name by `storage::index_name_problem`, the HTTP
index-name rule. The loader refuses the entry, before its scope check, naming it and saying that an
override takes one exact index name, not a pattern. The store's mint checks a key's overrides by
the same function before taking the lock, as it checks a scope pattern, and answers `400` with
nothing written. R6 is where overrides get patterns and groups.

**Tests.** `"acme-*"`, `"a b"`, `"@x"` and a path refused at load, naming the entry; an exact name
still loads and subtracts. Through the store, `"acme-*"`, `"a b"` and `"@x"` refused with the file
unchanged; the live suite's `POST /_keys` with `{"docs-*": "reader"}` is `400` at the same revision.

### R5 — A `key_id` names one key

✅ **Done 2026-12-19.** A `key_id` is the digest's first four bytes, eight hex characters, and
nothing kept it unique: two keys were refused only when the whole digest matched. Revoking by
`key_id` removed every key in the file that carried it, `PATCH` changed the first, and the audit
trail, and any service that joins on `key_id`, could not tell the two apart. The chance of a shared
id among N keys is about N²/2³³: 0.01% at a thousand keys, 1% at ten thousand, two in three at a
hundred thousand.

**Built.** The loader keeps each key's position by its `key_id` bytes and refuses a second key
under one id, naming both entries; one digest twice is still refused as one key holding two roles.
The map replaces a scan of every earlier key per entry, so a load is linear in the keys. The store
draws its key through a generator (`ApiKey::generate`, or a test's) and draws again when the id is
held by a key in the ring or in the file being written, up to eight draws, then answers an error
rather than looping. The id stays eight characters: every audit line and every record kept outside
the node carries it.

**Tests.** Two hand-written digests sharing their first four bytes refused at load, naming both,
and one byte apart both loaded; a generator returning the admin key and then an existing key's,
answered with a key of another id; its revoke removing exactly that key; a generator returning
only held keys answered with an error.

### R6 — Index groups, named in the key files

✅ **Done 2026-12-19**, single node. A key's or a tenant's reach was a list of names and `prefix-*`
patterns. Indexes named before any convention, such as one per language or one per source, were
gathered only by listing them in every key and tenant that needed them, and a new index meant
changing each of those.

**Built.**

- *Definition.* `[security.groups.<name>] indexes = [...]`, in the main file or an included one
  (`auth::GroupConfig`). `IndexGroups::resolve` expands every group when the keys load, depth
  first. A cycle is refused naming its path (`@a → @b → @a`), and so are an undefined group, an
  empty one, `*`, and a member no index can match (`storage::index_name_problem` on the name, or
  on a prefix's text). A group's name follows the tenant-name rule. A group defined twice is
  refused naming the file that defined it first; a stamped file holds groups alone, or keys and at
  most one tenant.
- *Use.* `IndexScope` keeps each pattern with the group it came through, and the list as written.
  `@name` is taken in a key's and a tenant's `allowed_indexes`, a provisioner's own, and
  `index_overrides`; `allowed_tenants` refuses it. A refusal names the group an entry came through
  (`'acme-x' (in @g)`), tenant overlap is checked on the expansion, and listings show the scope as
  written. `allows_index`, `has_on` and `role_on` keep their signatures and match the expanded
  patterns, so a request costs what it did.
- *Overrides.* An override takes an index name, a prefix or a group; `check_override` replaces
  R4's name-only check. An entry no index can match, one the key's or its tenant's scope cannot
  reach, and one named twice are refused. Where several match an index, each must hold the
  capability, and `role_on` reports the one with the fewest.
- *API.* `GET /_groups` and `GET`/`PUT`/`DELETE /_groups/{group}`, needing `key-manage`, written
  to `[security.managed_files] groups` through `TenantStore`, with its lock, revision, `If-Match`
  and rollback. `keys` and `groups` naming one file is refused at startup, and a tenant whose file
  would be the groups file is `409`. A delete answers `409` naming every key, tenant and group that
  still names the group. A provisioner bounded by `allowed_tenants` is `403`. One with
  `allowed_indexes` lists, reads and changes only groups wholly inside them, as they are and as
  the change would leave them. Key creation and `PATCH` check `@name` against the ring's groups
  before the lock. A group written by hand is listed `managed: false` and refused for change
  (`409`). Whether the store owns a group is told by what the groups file holds, not by its path:
  an included file keeps the path its pattern gave, which a symlinked folder (macOS `/var`)
  spells differently from the canonical managed `dir`.
- *Client.* `cameodb client groups list|show|put|delete`, and the SDK's `list_groups`,
  `get_group`, `put_group` and `delete_group`. `keygen` checks an `@name` by its syntax only,
  since it reads no config.
- *Not an alias.* A group is a name in a scope only, never an index name on a data route: a
  search, a write or an admin route takes the index's own name. Aliases stay
  [V11](../ROADMAP.md#v11--online-reindex-and-index-aliases)'s, a separate feature (decided
  2026-12-19, when groups as aliases were weighed and judged not to fit).
- *Compatibility.* An earlier build refuses `groups` in `[security.managed_files]` and an included
  file holding groups, as it refuses any setting it does not know there. A main-file
  `[security.groups]` it warns about and ignores; `@name` then loads as an exact name no index
  can have, so a key scoped by a group reaches nothing. A 0.3 build, which would drop an `@name`
  override unchecked, cannot read this cycle's data directory
  ([F13](#f13--one-redb-file-per-index-in-the-indexs-directory)).

**Tests.** Names, prefixes and nested groups expanded; a cycle, an undefined group, an empty
group, `*` and a member no index can match refused at load; an overlap found through a group;
overrides on a prefix and a group taking the least role; `keygen` checking a group by its name.
Groups merged from included files, one defined twice refused, and a stamped file holding groups
and keys refused. Through the store, a key scoped `@bulletin` reaching an index added to the group
from the reload the change makes, nested and under an override, and a hand-written group listed
and never changed. Every store test reaches its config through a symlinked folder; on the
path comparison the store first had, they fail. A caller scoped `docs-*` seeing and changing only
groups inside it. The live suite (`provisioning.sh`, 81 checks) gathers `bulletin_hr` and
`bulletin_it`, which share no prefix: a key minted `--indexes '@bulletin'` reads its member and is
`403` elsewhere, an index added through the client is reached at once, the key lists as
`@bulletin`, a search on `@bulletin` is `403`, a stale `If-Match` is `412`, a self-naming group is
`400` with the group unchanged, a group in use is `409` on delete, the partner and a data key are
`403`, the `docs-*` provisioner neither sees nor grows `bulletin` but makes and deletes a group
inside `docs-*`, and the group survives the restart. R4's live check now sends an override no
index can match, since `docs-*` is one R6 takes.

### R7 — An index adopted by a tenant

✅ **Done 2026-12-20.** An index's owner was stamped from the key that created it and kept
through every re-declaration ([M4](#m4--per-key-resource-quotas)). An index made by an operator,
or by a key with no tenant, therefore belonged to no tenant for good: its bytes counted against
nobody, `GET /_tenants/{t}` did not list it, and the only way to give it an owner was to drop and
recreate it.

**Built.**

- *Routes.* `PUT /_tenants/{tenant}/indexes/{index}` adopts an index no tenant owns; `DELETE`
  releases one, and the index and its documents stay, owned by nobody. `key-manage`, and the
  path carries `{index}`, so the gate holds the caller to the index as on every route naming one
  (`403`). The tenant must exist (`404`) and its `allowed_indexes`, groups expanded, must reach
  the index (`400`, `TenantStore::check_adoptable`), so its own keys can use what it owns. A key
  with `allowed_tenants` adopts only into those tenants. A tenant administrator (R9) gets neither
  route. Every call has its own audit record from the gate, the new owner attached.
- *The round.* `change_owner_cluster` runs an owner edit (`OwnerChange::Adopt` or `Release`)
  through the PATCH edit path: made to the schema the cluster holds, made again if another change
  landed first, and stored on every node at one new version. `tenant` stays outside the
  fingerprint, so no saved thumbprint changes; the round compares it beside the fingerprint for
  an owner edit, and skips the step that carries the held owner forward. A change already made
  answers `"unchanged": true` and writes nothing. An index another tenant owns is refused both
  ways (`409`): a transfer is a release and then an adoption, two records.
- *Ceilings.* The coordinating node's apply, where mints are serialised, now counts an index
  given to a tenant that did not own it as a mint against `max_indexes`, and checks `max_bytes`
  against a fresh measurement of the tenant's indexes and the adopted one
  (`TenantQuotas::check_adoption`), keeping that reading for the writes that follow. Both refuse
  `403`, as a mint does. Bytes are this node's: quotas are per node.
- *Client.* `cameodb client tenants adopt|release <tenant> <index>`, and the SDK's
  `adopt_index` and `release_index` (`IndexOwnerResponse`).
- *Found on the way.* Every `[security.tenants.<name>]` and `[security.groups.<name>]` written in
  the main config logged "Ignoring unknown setting" while it was applied: the unknown-setting
  sweep compares against the default config, where both maps are empty. Their names are skipped
  now; their entries deny unknown fields when parsed.

**Tests.** `OwnerChange` moving `tenant` alone, unchanged when made again, refused against
another owner both ways. Through the real binary (`tests/index_adoption.rs`): an index the
operator loaded adopted, listed by `/_indexes` and `GET /_tenants/{t}`, and unchanged when sent
again at the same version; the index ceiling refusing a third, the byte ceiling refusing an index
past it, an index outside the tenant's scope `400`, outside the caller's `403`, a data key
`403`, a missing tenant and a missing index `404`, an index another tenant owns `409` both ways;
a release leaving the document in place, then an adoption by another tenant, and a freed slot
taken again. The live suite (`provisioning.sh`, 101 checks) adopts through the client into a
tenant scoped `@bulletin`, refuses an index outside it, a partner, a provisioner scoped
`docs-*` and a data key, releases through the client with the group's key still reading, refuses
the tenant's deletion while it owns an index, keeps the owner over the restart, then releases
the last one and deletes the tenant. The cluster suite adopts through one node and releases
through another, every node reporting each owner at one schema version. The unknown-setting
sweep passes a tenant and a group and still reports a typo beside them.

### R8 — The `maintainer` role

✅ **Done 2026-12-20.** Decision 18. `index-admin` (declaring a schema, changing it, dropping an
index) was held by `admin` alone, together with `node-admin` and `key-manage`. An ingestion job
that declared its schema needed a key that could run the node; a tenant could not change or drop
its own indexes; and a tenant that owned an index could not be removed without the operator.

**Built.**

- *The role.* `Role::Maintainer` holds `read`, `write` and `index-admin`. The roles that touch
  data are ordered admin, maintainer, writer, reader, then provisioner, each holding the next
  one's capabilities. Every `index-admin` route names an `{index}`, so scope bounds them as it
  bounds any route; `/_admin/*` and the key routes stay `403`. An index a tenant's maintainer
  declares is stamped with the tenant and counted against `max_indexes` by the existing mint path.
  Overrides were already checked capability by capability, so `index_overrides` holds a maintainer
  to `writer` or `reader`, lets an admin hold `maintainer` on an index, and refuses `maintainer`
  on a writer. The note on `Role` now says an override reaches below a role, never between two.
- *Minting.* `/_keys` and `/_tenants/{t}/keys` mint `maintainer`, `writer` and `reader`. A
  maintainer in the keys file needs its own `allowed_indexes` (`403` without): one reaching every
  index could drop every index. A tenant's maintainer is bounded by the tenant's scope.
- *Every tenant is scoped.* A tenant that declared no `allowed_indexes`, written in a file, and a
  tenant a key named with no `[security.tenants]` table, bounded nothing: its keys reached every
  index, other tenants' included. Both are now scoped to `<tenant>-*`, as a tenant made through
  the API already was (`default_tenant_scope`, `TenantQuota::scope_list`). The loader checks
  these scopes like declared ones: a key list past one, and two that overlap (`acme`, `acme-eu`),
  are refused, naming the tenant. Adoption checks against the scope in force, and
  `GET /_tenants/{t}` reports it. With scopes now disjoint, adopting an index another tenant owns
  is refused `400` by the scope check before R7's `409`. That `409` is left for a scope changed
  after the adoption. A release by the wrong tenant still answers `409`.
- *Tools.* `cameodb keygen --role maintainer`, and the client's `--role maintainer` on
  `keys create` and `tenants create-key`.

**Tests.** The role's capabilities, its place in the order, and parsing. Overrides below a
maintainer and down to one from admin, with one granting `maintainer` to a writer refused. The
gate: a maintainer declares, changes and drops within `docs-*`, and is `403` outside it, on the
overridden index, on `/_admin/*`, `/_keys`, `/_tenants` and `/_groups`. The store mints a
maintainer with a list, and into a tenant, including one whose file was edited to declare no
scope, but refuses one with no list in the keys file. The loader scopes a tenant with no list,
and a tenant named only by a key, to `<tenant>-*`, refusing a key list past it and two default
scopes that overlap. Through the real binary (`tests/maintainer_role.rs`), with keys from
`keygen`:
- a tenant's maintainer declares an index, stamped with the tenant, then changes its schema;
- it is refused at the tenant's index ceiling and outside `acme-*`, and on node and key routes;
- it drops the index, which frees the slot;
- a maintainer with no tenant declares an index nobody owns;
- its override to `writer` leaves writing and refuses declaring and dropping.

`tests/index_adoption.rs` adds a tenant with no scope, refused outside `<tenant>-*`. The live
suite (`provisioning.sh`, 112 checks) mints a maintainer into a tenant through the client. It
drops one of the tenant's indexes, declares it again (owned by the tenant), changes its schema
and writes to it. It is refused outside the tenant, on a node route and on `/_keys`. A maintainer with no list
is refused at `/_keys`, and one with a list is minted.

### R9 — Tenant administrators: a company manages its own keys

✅ **Done 2026-12-20.** Decisions 16 and 19. Every key change went through the provisioning
service: a company could not add, re-scope or remove its own people.

**Built.**

- *Who.* A tenant administrator is a `provisioner` key that carries `tenant`
  (`KeyEntry::administers`). `allows_tenant` answers for its own tenant alone and
  `is_tenant_scoped` holds for it, so the existing refusals on `/_keys` and `/_groups` apply.
  `allowed_tenants` on it is refused at load. It still reads and writes no data. An `admin`
  carrying a tenant is no administrator: it keeps its whole authority.
- *What.* `GET /_tenants` (its own tenant only) and `GET /_tenants/{t}`, and `POST`, `PATCH`
  and `DELETE` on `/_tenants/{t}/keys/…`. It mints keys up to `maintainer`, and other
  administrators of the tenant, so it rotates its own. `PUT` and `DELETE /_tenants/{t}`,
  adoption and release are refused (`403`, `check_not_administrator`), as are `/_groups`,
  `/_keys` and every other tenant. Read shares, R10, will be refused the same way.
- *Minting one.* The API mints a `provisioner` into a tenant only, never into the keys file
  (`403`): one there would manage every tenant. The service mints the first administrator with
  `POST /_tenants/{t}/keys`. A provisioner an operator writes with no tenant stays the service's.
- *`PATCH /_tenants/{t}/keys/{key_id}`.* A tenant key's `allowed_indexes` rewritten in place,
  through the same store path as `PATCH /_keys/{key_id}` (`TenantStore::patch_key`). It must lie
  within the caller's scope (`403`) and the tenant's: the loader refuses a list past it (`400`)
  and the file is restored.
- *`max_keys`.* On `[security.tenants.<t>]` and `PUT /_tenants/{t}`, `0` (unlimited) by default
  and left out of a written file while it is `0`. It bounds the keys in the tenant's file. A
  mint past it is `403`; a revocation frees a place.
- *Usage.* `GET /_tenants/{t}` adds `usage`: the indexes the tenant owns and their bytes on the
  node that answered. The design read the bytes from the quota's cached reading, which lives in
  the orchestrator. The view instead adds up the listing's `total_size_bytes` for the owned
  indexes: Tantivy and redb, the measure the quota takes, fresh at each read.
- *Client.* `tenants set-key-indexes`, `tenants put --max-keys`, and
  `tenants create-key --role provisioner`. The SDK gains `update_tenant_key_indexes`,
  `TenantRequest::max_keys` and `TenantResponse::{max_keys, usage}`.
- *R3.* Administrators sit in their tenant's file and travel with it.

**Tests.**

Unit:
- A provisioner with a tenant administers it alone, and an admin with one does not.
- `allowed_tenants` on an administrator is refused at load.
- A provisioner is minted into a tenant and refused in the keys file.
- `max_keys` refuses the next mint, and a revocation frees a place.
- A tenant key is re-scoped in place. A list past the tenant is refused and leaves the key as it
  was; a missing key and a missing tenant are `404`.

Through the real binary (`tests/tenant_administrators.rs`), with keys from `keygen`:
- The service creates a tenant with `max_keys = 3` and mints its administrator.
- The administrator sees only its tenant in a listing, with zero usage.
- It mints a maintainer that declares an index, after which the usage counts it, and a writer
  whose written document reaches the usage's bytes.
- It re-scopes the writer in place and is refused a list past the tenant.
- It meets `max_keys`, and revokes.
- It is `403` on the tenant's settings and deletion, adoption, release, another tenant, `/_keys`,
  `/_groups`, a search, `/_admin` and an admin mint.
- It mints a second administrator, which revokes it.

The live suite (`provisioning.sh`, 127 checks):
- A portal mints acme's administrator through the client.
- The administrator reads its tenant's usage.
- Through the client it mints, re-scopes and revokes a reader, and it is refused a list past
  the tenant.
- It is refused settings, adoption, another tenant, `/_keys`, `/_groups` and data.
- A provisioner with no tenant is refused at `/_keys`.
- `max_keys` set by the service refuses its next mint.
- The administrator survives a restart.

### R10 — Read shares: a tenant's keys read what it does not own

✅ **Done 2026-12-20.** Decision 21. Uses R6's groups. A tenant key's reach lay inside its
tenant's scope, and two tenants' scopes may not overlap. A company's users therefore could not be
given read on a catalogue the service publishes, or on another tenant's index, while a key with no
tenant could.

**Built.**

- *Setting.* `read_shares` on `[security.tenants.<t>]` and `PUT /_tenants/{t}`. It takes names,
  prefixes and `@group`s, checked like `allowed_indexes`, unknown groups included. `[]` removes
  it. It is left out of a written file while unset, and `GET /_tenants/{t}` shows it.
- *Who sets it.* The service, within its own `allowed_indexes` (`check_grant`, `403`). A key bounded
  by `allowed_tenants` sets shares only with `allowed_indexes` of its own. A tenant administrator
  is refused with every other tenant setting.
- *Reach.* The loader keeps a tenant's scope and its shares apart (`TenantReach`), and a key
  carries both (`tenant_shares`).
  - `allows_index` admits an index the key's own list allows and the tenant's scope or shares
    reach.
  - `shared_only` marks one reached through a share alone. There, `has_on` holds `read` and
    nothing else whatever the role and overrides, and `role_on` reports `reader`.
  - A key's own list and overrides may name shared indexes. They are checked against the scope
    and the shares together, and a list past both is still refused.
  - A provisioner carrying a tenant grants within the same union.
- *Refusals.* A write, a schema change or a drop on a shared index is `403`: "index '…' is a read
  share of tenant '…': its keys read it and change nothing", logged as such.
- *What it does not touch.* Shares stay out of the overlap check, so two tenants may read one
  index. They count against no quota, and no index changes owner. Listings and MCP follow through
  `allows_index` and `has_on` with no change of their own. A group named only in a tenant's shares
  is in use, and its deletion is `409`.
- *Client.* `tenants put --read-shares` (an empty value removes them). The SDK gains
  `TenantRequest::read_shares` and `TenantResponse::read_shares`.

**Tests.** The loader:
- Two tenants share one index and both load.
- A writer of one reads the share, holds no write there, and is reported `reader` on it, while it
  keeps its role in its own scope.
- A key's own list narrows the shares and may name them; a list past scope and shares is refused.
- A share naming an unknown group is refused.

The gate:
- A maintainer searches and reads the config of a shared index.
- It is refused a write, a bulk write, a schema change and a drop there, each naming the share.
- The listing shows the share, and the MCP checks answer `read` only.

The store:
- Shares are set and shown, and their group cannot be deleted while they name it.
- A share the loader refuses is undone, and `[]` removes the shares.

Through the real binary (`tests/read_shares.rs`):
- Two tenants read one index the operator loaded.
- One tenant's maintainer is refused a write, a schema change and a drop there, and writes its
  own index.
- The listing shows the share.
- A provisioner scoped to other indexes and the tenant's administrator are refused setting one.
- `[]` removes the share for one tenant and leaves the other's.

The live suite (`provisioning.sh`, 137 checks):
- A share is set through the client, read by a tenant maintainer, and refused a write and a drop.
- A second tenant shares the same index.
- A share past a provisioner's scope is refused, and so is the tenant's administrator.
- An empty list removes the share.

### R11 — A key suspended, a key that expires, and a tenant suspended

✅ **Done 2026-12-20.** Decision 19. Uses R9's tenant administrators. A key was either present or
revoked. Pausing a person meant revoking and re-minting the key they had configured, and pausing a
company meant doing that for each of its keys. A key for a fixed term, such as a contractor's, a
trial's or a partner's, ended only when someone remembered to revoke it. Suspending a whole tenant
was added to the plan on 2026-12-20.

**Built.**

- *Settings.* `disabled` and `expires_at` (RFC 3339, any offset) on a key, and `disabled` on
  `[security.tenants.<t>]`. Each is left out of a written file while unset; an included file
  accepts them though a default key's serialisation does not list them. A malformed `expires_at`
  is refused at load, naming the entry.
- *The check.* `KeyEntry::standing(now)` answers `Live`, `Expired(at)`, `Suspended` or
  `TenantSuspended(tenant)`, expiry first: a key past it stays refused whatever is resumed. Asked
  once a key is recognised, against the clock, with no timer and no sweep; key lookup is unchanged
  and still compares every entry.
  - The gate answers `401` (`invalid_token`) for an expired key and `403` for a suspended one or
    one of a suspended tenant, attributed to the key and logged. An OAuth access token answers
    for its key there.
  - OAuth issues nothing for such a key: the approval page refuses it, and the code exchange and
    refresh (`live_key`) are `invalid_grant`, naming the state.
- *Setting them through the API.* `PATCH /_keys/{key_id}` and `PATCH /_tenants/{t}/keys/{key_id}`
  take any of `allowed_indexes`, `disabled` and `expires_at`, at least one (`400`). An omitted
  field keeps its value. `expires_at: null` removes the expiry, and `allowed_indexes: null` is
  refused rather than read as every index. An expiry is written as UTC to the second. One already
  past ends the key at once, and a mint already past is `400`. `PUT /_tenants/{t}` takes
  `disabled`.
- *Who sets them.* Whoever manages the key: the service, or the tenant's administrator for its
  tenant's keys (decision 19). A key never suspends or expires itself (`403`), which would leave
  its holder no key to undo it. A tenant's suspension is the service's: its administrator is
  refused tenant settings already, and is suspended with it.
- *Listings.* A key shows `"disabled": true` and `expires_at`, a tenant `"disabled": true`, when
  set.
- *Client.* `keys update` and `tenants update-key` (`--indexes`, `--suspend`, `--resume`,
  `--expires-at`, `--no-expiry`), `tenants put --suspend`/`--resume`, and `--expires-at` at mint.
  The SDK gains `update_key`, `update_tenant_key`, `KeyPatchRequest`, `KeyRequest::expires_at`,
  `TenantRequest::disabled`, and `disabled` and `expires_at` on `ManagedKey` and
  `TenantResponse`.

**Tests.** The loader:
- A key suspended by itself and by its tenant; an expiry, given with an offset, holds one second
  before its instant, and the key is expired at it and after, suspended or not.
- A malformed `expires_at` is refused, naming it.

The gate:
- A live key and one expiring later pass; a suspended key and one of a suspended tenant are `403`
  and attributed; an expired one is `401` with `invalid_token`, naming its instant in UTC.
- An OAuth token of each is refused the same way.

OAuth: a suspended and an expired key get no token from a code and no refresh.

The store:
- A key is suspended, survives a restart suspended, is resumed with its list intact, given an
  expiry, ended by one already past, and has it removed.
- A patch naming nothing and a malformed time are refused; `null` on `allowed_indexes` is refused
  and on `expires_at` removes it.
- A key is minted with an expiry and never already expired.
- A tenant is suspended and resumed, its quota and keys kept, its view saying so.

The routes: a key never suspends or expires itself, and may resume itself or change its indexes.

Through the real binary (`tests/key_standing.rs`):
- A tenant administrator suspends and resumes a key, is refused suspending itself, and gives the
  key an expiry it reaches a few seconds later (`401`, naming the instant), then removes it.
- A tenant suspended by the service refuses its keys and its administrator, which cannot resume
  it; resumed, both work and its keys are listed.
- A key with no tenant is suspended and resumed through `/_keys`, and `allowed_indexes: null` is
  refused.

The live suite (`provisioning.sh`, 151 checks):
- Through the client, the administrator suspends and resumes a key, and is refused suspending
  itself.
- A contractor's key minted with an expiry works until it and is refused from then on; its expiry
  removed, it works again.
- A key with no tenant is suspended, and stays suspended across the restart.
- A key minted expired is refused.
- A suspended tenant refuses its keys and its administrator while a key with no tenant works.

### R12 — Rate limits per key and per tenant

✅ **Done 2026-12-20.** `[security.limits]` set one rate for every caller, bound at startup. A shared
public key, an ingestion key and a person's key all get the same budget. Once R9 lets a company
mint keys, buckets per key alone would let it multiply its allowance by minting more, which is
why M4 metered quotas per tenant. Packaged configurations ship no limits until rates can be set
this way (agreed 2026-10-23).

**Design**, in the order agreed 2026-10-23:

1. *The client waits.* `data load`, the SDK and the CLI retry a `429` after its `retry_after`, so a
   limited bulk load slows down instead of failing part-way. None of them handles a `429` today.
2. *Per tenant and per key.* `limits = { … }`, taking the rates of `[security.limits]`, on a
   tenant, as one bucket its keys share, and on a key, within its tenant's. Both live in the key
   ring and change on reload, with each bucket kept by key and by tenant across a swap. A tenant
   administrator sets its keys' limits within the tenant's: that is how a company divides its
   allowance among its users. The node's `[security.limits]` stays the default for a key with
   none. Until this lands, R9's `max_keys` is what bounds the multiplication.
3. *Measured defaults* in the packaged `internal` configurations, measured with `cameodb-bench` on
   the target machine.

**Built.**

- *The client waits.* The SDK sends a request refused `429` again after its `Retry-After`, up to
  20 refusals in a row and a wait of five minutes. The NDJSON stream is the one route that can be
  refused after writing part of its body, so its `429` now names `resume_from_line`, the first
  line not written. The SDK resends only the body from there and adds up the parts, a reason's
  line counted from the start of the body, so `data load` slows down and writes no row twice.
- *Rates per key and per tenant.* `limits` on a key and on a tenant (`RateLimits`, the four rates
  of `[security.limits]`). The key ring keeps, by `key_id`, each key's own rates and its tenant's
  (`rates_of`). The limiter looks them up per request, so call sites are unchanged, and keeps its
  buckets across a reload: per key as before, and per tenant in a map of its own.
  - A key's own meter replaces the default for it, `0` lifting it. A tenant's meter is one bucket
    its keys share, charged with the key's own, both or neither, with the longer wait.
  - The loader refuses a key's rate past its tenant's (`Rate::within`), which also refuses a
    tenant lowered below one of its keys, and a burst without its rate.
  - Set through `POST`/`PATCH` on the key routes (`null` returns a key to the defaults) and
    `PUT /_tenants/{t}` (`{}` removes the tenant's). A tenant's administrator sets its keys'
    rates within the tenant's, or the node's default where the tenant sets none (`403`), and is
    refused the tenant's own with every other tenant setting. Listings show `limits`.
  - The client's rate flags on mint, `update`, `update-key` and `tenants put`, with
    `--no-limits`.

**Tests.** The limiter: a key's own rate above, below and lifting the default; a tenant's bucket
shared by two keys, a refusal taking from neither, the longer wait, a refund to both; a changed rate
keeping the bucket; limits read, a burst alone refused, `within`. The loader: rates by `key_id`, a
key past its tenant's refused. The store: limits set, shown and removed on a tenant and a key, a key
past its tenant's undone. The client, against a canned node: a `429` waited out and resent, one
asking too long a wait returned, a stream resumed from its line with its reasons counted once.
Through the real binary (`tests/rate_limits.rs`): an ingestion key loading what a person's key may
not; two tenant keys sharing a bucket; the administrator refused a rate past the tenant's and the
tenant's own; the service refused a key past it; a raised rate keeping the spent bucket; a tenant
lowered below a key's refused; a stream refused after its first batch naming line 11. The live
suite (`provisioning.sh`, 162 checks): a `data load` of 1,000 rows past its key's burst of 400 waits
and leaves exactly 1,000; a tenant's allowance divided by its administrator, who raises nothing.

**Step 3, measured defaults.** One caller on the default takes at most half of the node.
`cameodb-bench` ran against the Docker image's own `internal` config, in a Linux container given
8 cores, with the client outside it: three runs per arm, 15 s each after a 5 s warmup, every run
from an empty data volume, medians. Heavy search over 500,000 documents, every one matching
(concurrency 12), reached 1,290/s; 4,000-document bulk at concurrency 8 reached 246,400 docs/s;
one `data load` alone (concurrency 1), 149,500. Search over 5,000 documents ran at 17,270/s, but
the node reported 0 ms per search, so that figure is request handling and Docker's port
forwarding, not search. Half of the heavy-search and bulk figures, rounded down, is shipped
in the DEB/RPM, Windows and Docker configurations:

```toml
[security.limits]
tool_calls_per_minute = 36000        # ½ of 77,400 heavy searches a minute
tool_call_burst = 6000               # ten seconds of it
write_documents_per_minute = 7200000 # ½ of 14.8 million bulk documents a minute
write_burst = 480000                 # 120 of the 4,000-document batches data load sends
```

A quarter was proposed first. The user chose half (2026-12-20). It is less limiting where one caller
is a whole application, as with authentication off, where the caller is an address. It still
never gives one caller the whole node: a limit at the whole node guarantees others nothing, and
leaves writes unmetered in effect. Measured again on 4 cores: heavy search 762/s, so one default
caller can take 79% of it, and bulk unchanged at 245,100 docs/s, since writes wait on the four
shard writers rather than on cores. The user kept the 8-core basis: most machines now have 8
cores. CONFIGURATION gives the 4-core values.

The built-in default stays off, so a config that does not name them is unchanged. A packaged
config that was never edited, and the Docker image's, takes the new one at upgrade, which the
changelog says before upgrading: a single `data load` there is slowed to about four-fifths once
its burst is spent. With authentication off behind a reverse proxy every caller is one address,
which the shipped comment names.

**Docs.** `docs/CONFIGURATION.md` (the measurements beside the meters), `docs/API_REFERENCE.md`,
the client README, `CHANGELOG.md`.

---

## S. Delete by query ✅ Done

Opened 2026-11-02. Phase 17 delivered deletion by id, single and bulk, and filed `_delete_by_query`
as a phase of its own: a search-then-delete loop, a decision about consistency while documents keep
arriving, and the read-cache fix underneath it (I1, done). Scoped against the code at `38f75f0`.

### S1 — Delete the documents a query matches

✅ **Done 2026-11-02**, as decided below, with three things learned building it:

- *A `text` clause must be required.* The stored-value check is per document, so it can only
  narrow a conjunction: a `text` clause under `OR` or `NOT` is refused, naming why. Written into
  the refusals and the API reference.
- *Prefixes are refused by not expanding them.* The query is prepared with no prefix expanded, so
  `f:abc*` is either caught by the screen (`prefix`) or left as a dropped clause, which refuses
  the delete either way.
- *A node that did not answer is not confirmed, not untouched.* Verified on three nodes with one
  paused: it was named in `nodes.failed`, and its matches were deleted once it resumed — the
  request had reached it before the timeout. The API reference says *not confirmed*, and to send
  a `dry_run` to see what is left. A node on a build without `DeleteByQuery` cannot decode it and
  is reported the same way.

Where it is: `storage/src/delete_query.rs` — `HybridStore::delete_query_matches`: the screen over
`PreparedQuery::screened_ast`, every match from a `DocSetCollector`, ids from the fast `id` column
or the stored one, the `text` check in batches of 1024 against redb. `server/src/node/delete_query.rs`
— `ClientOp::DeleteByQuery { mode: Count | Delete, refresh }`, run on a node's own shards by the
engine or, for a peer, off the actor's mailbox; `RouterActor::delete_by_query` fans one phase out
through `broadcast_fanout` and sums `DeleteTally`. `MicroshardActor::handle_delete_by_query`
finds on the read pool and deletes through the writer, 10,000 ids per transaction. The handler,
`delete_by_query_handler`, decides the limit, `confirm`, `dry_run` and the write charge between
the two phases. `[search] delete_max_docs`, `--delete-max-docs`; SDK `delete_by_query` (a `409`
answered, not raised); CLI and REPL `delete <index> --query`.

Tests: `delete_query_test.rs` (every allowed type and clause, each refusal, the `text` check with
case and arrays, 2,500 of 5,000 matched, a shard without the index), an HTTP test (dry run, 409,
confirm with refresh, a request `max_docs`, the refusals, a missing index, the SDK's 409). On three
Docker nodes: a dry run, a 409 and a confirmed delete through one node, every node then holding
none of the matches and all the rest; a delete with one node paused.

**Today.** A delete names an id. `DELETE /api/{index}/document` routes it like a write;
`POST /api/{index}/_bulk/delete` groups ids by shard on the node that received it and forwards
each share. Either way the shard's writer removes the redb row and issues `delete_term` in the
transaction that appends the WAL entry (`handle_batch_delete`, `apply_batch`). On an index whose
routing field is not `id`, a caller without the routing key is refused: a keyless delete is
never fanned out. Removing every document that matches a condition means a search, a page at a
time, then the ids.

**Decided** (2026-11-02):

1. **A shard deletes what it holds.** The query runs on every shard of every node, and each shard
   deletes the matching ids it found — so no routing key is needed, whatever the routing field.
2. **Exact matching only.** Allowed clauses, combined with `AND`, `OR` and `-`/`NOT`, with at least
   one positive clause:

   | Type | Clauses | Matches |
   |---|---|---|
   | `string` | `f:value`, `f: IN [a b]`, `f:[a TO b]` | the whole value, case-sensitive |
   | `text` | `f:"exact value"`, quoted | the whole stored value, case-sensitive — see 3 |
   | `i64`, `u64`, `f64` | value, `IN`, range | numerically |
   | `date` | value, range | to the second, as indexed |
   | `ip` | address, CIDR, `IN`, range | as addresses |
   | `boolean` | `true` / `false` | exactly |
   | `id`, a shadow field | value, `IN` | the document key |

   Refused: `json`, `bytes` and `facet` fields, ghost columns, bare terms on the default fields,
   prefixes, wildcards, `*`, regexes, fuzzy, a phrase with slop — and **any query of which a clause
   was dropped**: a search runs what is left, but a dropped clause under `AND` widens a delete.
3. **`text` is exact against the stored value.** The phrase finds candidates through the index;
   the shard reads each candidate and deletes it only when the field's value, or one element of an
   array, equals the quoted text exactly. Analysis lowercases and stems, so the index alone cannot
   tell `"Acme Corp"` from `"acme corps"`. Candidates that fail are counted as `skipped_inexact`.
4. **Over `max_docs` is refused, with the count; `confirm` deletes anyway.** The operator decides,
   having seen the number — `confirm` rather than `force`, which reads as overriding a fault:
   ```json
   POST /api/intel/delete {"query": "status:expired"}
   409 {"error": "the query matches 240512 documents, above max_docs 100000; nothing was deleted",
        "code": "delete_limit_exceeded", "matched": 240512, "max_docs": 100000}

   POST /api/intel/delete {"query": "status:expired", "confirm": true}
   200 {"deleted": 240512, "matched": 240512, "skipped_inexact": 0,
        "nodes": {"contacted": 3, "failed": []}, "took_ms": 8412}
   ```
   The limit is `"max_docs"` on the request, else a new `[search] delete_max_docs`, **100000** by
   default — sized to what a node deletes comfortably in one request, not to a search page.
   Neither existing search setting fits: `default_search_limit` (10) is a page size, and
   `[security.limits] max_search_limit` (10000) is a hard ceiling no request may pass, where this
   is a threshold an operator may confirm past. `confirm` skips only this check: the clause rules,
   scopes and `write_documents_per_minute` still apply. `"dry_run": true` returns the count per
   node and deletes nothing, at any size.
5. **What matched at the last commit, no version check.** Each shard queries its last committed
   searcher: a document written since is not deleted, and one updated since is deleted by id all
   the same. Documented. `"refresh": true` commits at the end, so search reflects the deletion at
   once; otherwise within the commit interval.
6. **`POST /api/{index}/delete`, beside `search`.** A data operation takes a plain word, as
   `search` and `document` do; the underscore marks meta and batch routes (`_bulk`, `_config`,
   `_schema`). The query a caller searched with is the query it deletes with, so the two read as a
   pair, and deletion by id stays where it is (`DELETE …/document?id=`, `_bulk/delete`). Rejected:
   `_delete_by_query` (long), `search/delete` (a write nested under a read route), `_delete` (reads
   as batch, and beside `_bulk/delete`), and `DELETE` with a body, which proxies drop — Phase 17's
   reason for `_bulk/delete` being a `POST`.
7. **Not atomic across nodes.** The response sums what each node deleted and names the nodes and
   shards that failed; a partial result says so.

**The approach.**

- *Storage.* `HybridStore::delete_by_query(index, query, opts)`: `prepare_query_parser`, the type
  screen of decision 2 walked over `PreparedQuery::screened_ast` (the field resolution
  `matched.rs` does), refused on any discarded clause; every match collected (`DocSetCollector`, not
  `TopDocs`) and its id resolved from the fast `id` column, else the stored one, as `search_keys`
  does; for `text` clauses, the stored-value check; then the ids, in chunks (10,000 per redb
  transaction), under the request's deadline. A counting mode for `dry_run` and the `max_docs`
  check runs first and deletes nothing.
- *Node.* `ClientOp::DeleteByQuery`, run where it is received, as a bulk op is: the count phase on
  every node (this one and each broadcast peer), the limit decided once on the sum, then the delete
  phase; per-node results merged.
- *Surface.* `POST /api/{index}/delete` `{query, max_docs, confirm, dry_run, refresh}`,
  capability `write`, its authz row, tenant and key index scopes as any write. Each deleted
  document charged to `write_documents_per_minute`; one audit record with the query text. SDK
  `delete_by_query`, CLI `delete <index> --query '…' [--dry-run] [--confirm] [--max-docs N]`. No MCP
  tool: that surface does not write.

**Tests.** Storage: each allowed type and clause; each refusal, a dropped clause included; `text`
exactness (case, a stemmed near-miss skipped, an array element); `dry_run`; the limit and `confirm`;
a match spanning several chunks; ids from a fast `id` column and from a stored one. Server: the
route, its refusals and authz row, scopes, the 409 and `confirm`, `refresh`. Cluster: matches on all
three nodes deleted through one, a frozen node reported as failed.

**Docs.** `docs/API_REFERENCE.md` (the route, the type table, what it promises),
`docs/CONFIGURATION.md`, the client README, `CHANGELOG.md`.

---

## T. OAuth for MCP clients ✅ Done

Opened 2026-11-03. Web and desktop MCP clients (ChatGPT, Claude) connect to a remote MCP server
through the OAuth flow the MCP specification defines, not through a header the user pastes into a
config file. A user who holds a key — minted by an operator or by a provisioning portal through
`/_keys` — should be able to add the node's `/mcp` URL to such a client and connect.

### T1 — OAuth for MCP clients

✅ **Done** 2026-11-03. Built and tested: everything below, with the tests named and the docs. Not
yet connected from ChatGPT, claude.ai or Claude Desktop against a deployed node; what that check
turns up — a redirect URI or registration field a client sends that is refused — is a new
improvement item, not a reopening of this one.

*Today.* `/mcp` answers a request without a key `401` with `WWW-Authenticate: Bearer
realm="cameodb"`. A client following the MCP authorization spec then looks for the OAuth metadata
the header does not point to, falls back to `POST /register` at the root, and the deny-by-default
gate refuses that too: the connector fails with "Dynamic Client Registration rejected (HTTP 401)".

**Decided** (2026-11-03):

1. **The node is the authorization server**, in the same binary, for `/mcp` only. No identity
   provider and nothing new to run. REST keeps keys.
2. **The user signs in with the key they already hold**, on one HTML page the node serves at
   `/oauth/authorize`. The key is checked by the ring exactly as a header key is.
3. **A token is that key, narrowed to `read`.** It carries the key's full digest (never the 32-bit
   `key_id`), and every request looks the key up in the live ring: revoking the key revokes every
   token minted from it, and a changed `allowed_indexes` applies to the next request. Tenant
   budget, rate limits, MCP session ownership and the audit label are the key's.
4. **Stateless.** The client id, the authorization code, the access and refresh tokens are signed
   with one HMAC-SHA256 secret, `[security.oauth] signing_key_file`, made by `keygen
   --oauth-secret-out` and the same on every node. Nothing is stored or replicated, so a code
   issued by one node is redeemed on another without R3. A code is single-use per node.
5. Not in T1: delegating sign-in to a portal, tokens on REST, an external identity provider, Client
   ID Metadata Documents, and revoking one grant without revoking the key.

**Design.**

- *Config.* `[security.oauth]`: `enabled`, `issuer` (the external URL, `https` unless loopback),
  `signing_key_file`, `access_token_ttl_secs` (3600), `refresh_token_ttl_secs` (30 days). Needs
  `[security] enabled` and `[mcp] enabled`. Bound at startup; a reload reports a change.
- *Discovery*, public: `/.well-known/oauth-protected-resource` and its `/mcp` form (RFC 9728),
  `/.well-known/oauth-authorization-server` (RFC 8414). The `401` from `/mcp` carries
  `resource_metadata`.
- *Registration*, `POST /oauth/register` (RFC 7591): the client id is the signed list of redirect
  URIs — `https`, loopback `http` on any port, or a private-use scheme (RFC 8252). `none`,
  `client_secret_post` and `client_secret_basic`; a secret is derived from the client id.
- *Authorization*, `GET`/`POST /oauth/authorize`: `code` with PKCE `S256` only. The page names the
  client as unverified and the host it returns to; the request travels signed in the form. A bad
  client or redirect is shown, never redirected to. CSP `default-src 'none'`, `frame-ancestors
  'none'`, no referrer, no store. The code lives 60 s and carries `iss` back (RFC 9207).
- *Token*, `POST /oauth/token`: `authorization_code` with the verifier, and `refresh_token`, which
  rotates. `resource` (RFC 8707) must name this node's `/mcp`; the token's audience is it.
- *Gate.* A `cameo_at1_` bearer is verified — signature, expiry, audience — and resolved to the
  key; it is accepted on `/mcp` alone and holds `read` whatever the key's role.
- *CORS.* The discovery, registration and token endpoints answer any origin, without credentials.

**Tests.** The flow end to end against the binary: discovery, register, authorize with a key, token,
a tool call with the token; a refresh. Refused: a wrong verifier, a reused code, an expired or
altered token, a token from another secret, a token on a REST route, a token after its key is
revoked, an unregistered redirect.

**Docs.** `docs/CONFIGURATION.md` (`[security.oauth]`), `docs/API_REFERENCE.md` (the endpoints),
`docs/DEPLOYMENT.md` (the secret on every node, behind a proxy), the MCP README (connecting a client
by URL), a `CHANGELOG.md` entry.

---

## U. Post-0.3.9 features ✅ Done

Opened 2026-11-06. Scoped against the code at `992c2a2` (tantivy 0.26.1).

### U1 — CJK analyzers: Chinese, Japanese and Korean searchable by word

✅ **Done** 2026-11-06. Built and tested as designed below, with the tests named and the docs. Filed
the same day from the Project Gutenberg case, where the Chinese books were stored correctly but could
not be searched by word.

**As built**, where it differs from or settles the design:

- *The phrase over equal offsets works* (first step): `孔子` matches only adjacent 孔 and 子, two
  occurrences score above one, and tantivy's `SnippetGenerator` highlights `<b>孔子</b>`. No fallback.
- *The token cap comes last* in both chains, after the split. Ahead of it, as the design placed it,
  a clause longer than 42 characters would have been dropped whole. A Latin atom over the cap is
  still dropped.
- *Offsets* of each character and pair point into the original text. When lowercasing has changed a
  token's length (`İ`), every piece takes the whole token's offsets, so none can fall inside a
  character.
- *Table:* OpenCC commit `fae2a0a` (2026-10-29), which gives the measured 3,221 pairs; 2,974 after
  the steps, 11,896 bytes. 256 non-BMP pairs are dropped, not 257: 薴 already has an OpenCC entry
  (薴→苧→苎), so 9 of the 10 overrides add a pair. All 14 reviewed pairs agree with Unihan 18.0
  `kSimplifiedVariant`. Generator: `tools/zh-fold` (uv project, standard library only), `tools/cjk-fold` since U2.
- *MCP:* `describe_index` already reports each field's `tokenizer`; a query rule says how to write a
  word in a `cjk` or `cjk_fold` field.
- *Open items* below stay open: full-width Latin, the compatibility ideographs, and 覆→复.

**Measured end to end** (release build, one node, `default` on the text, `cjk` and `cjk_fold` as
ghosts). The 15 Chinese books, 3,546 chunks: `cjk` finds exactly the chunks containing the query
for every query tried.

| Query | Chunks containing it | `default` | `cjk` | `cjk_fold` |
|---|---|---|---|---|
| 道 | 2,555 | 155 | 2,555 | 2,555 |
| 天地 | 131 | 1 | 131 | 131 |
| 孔子 | 89 | 0 | 89 | 89 |
| 一個 / 一个 | 1,136 / 27 | 3 / 0 | 1,136 / 27 | 1,163 / 1,163 |
| 學而時習之 / 学而时习之 | 1 / 0 | 1 / 0 | 1 / 0 | 1 / 1 |

Japanese (羅生門, 刺靑) and Korean (Gutenberg's one Korean item, a Korean–English dictionary)
under `cjk`: 下人, 老婆, 京都 and きりぎりす are each found in every chunk that holds them, where
`default` found none or half. The Korean dictionary matches by Hangul word and by its English
glosses in the same field. `"내려 가다"` finds `내려가다`, so a Korean phrase does not depend on spacing.
Two limits come from the text, not the analyzer:
- A word broken by inline ruby (`世《よ》の中《なか》`) is not one run.
- `cjk` does not join Japanese old-style and new-style kanji (`淸吉` / `清吉`). That would be a
  Japanese fold: built as [U2](#u2--japanese-and-korean-folds-old-style-kanji-and-hanja).
- A loader must join hard-wrapped CJK lines without a space, as the Gutenberg extractor does.


**Today.** Every analyzer starts from tantivy's `SimpleTokenizer`, which splits on characters that
are not `char::is_alphanumeric`. A Han, kana or Hangul character is alphanumeric, and Chinese and
Japanese put no spaces between words, so a whole clause between two punctuation marks becomes one
term. Only a query that is exactly such a clause matches. On the 15 Chinese books of the Gutenberg
sample (1.4 M characters, `default` tokenizer):

| Query | Chunks containing it | Hits |
|---|---|---|
| 學而時習之 (a whole clause) | 1 | 1 |
| 道 | 2,737 | 292 (11%) |
| 天地 | 132 | 5 (4%) |
| 孔子 | 85 | 3 (4%) |

Those few hits are accidents: places where a line break or a stray character happened to cut a
clause. Clauses are short (median 5 characters), so the 128-byte cap
([`MAX_INDEXED_TOKEN_LEN`](../crates/storage/src/analysis/mod.rs)) drops almost nothing (3 of 243k tokens).

**What tantivy offers, and why not:**

- *`NgramTokenizer`* (built in): every token has position 0, so a query of several n-grams matches
  any document holding them anywhere, in any order; it also cuts Latin words into n-grams.
- *Dictionary segmenters* (third-party crates): `tantivy-jieba` / `cang-jie` (jieba, trained on modern simplified Chinese;
  Gutenberg's Chinese is about 99% traditional and mostly classical, which it segments badly),
  `lindera-tantivy` (IPADIC/UniDic for Japanese, ko-dic for Korean, CC-CEDICT for Chinese; best
  Japanese precision, tens of MB of dictionaries in the binary), ICU4X `icu_segmenter` (models
  trained on modern text). Each adds a dependency and a model for a precision gain bigrams mostly
  recover through phrase matching.

**Design.** Two analyzers, registered in `register_tokenizers` and listed in `TOKENIZERS`:

- *`cjk`* — `SimpleTokenizer`, the token cap, `LowerCaser`, then a `CjkBigram` filter. Within a token,
  each run of CJK characters (Han, Hiragana, Katakana, Hangul, and the compatibility ideographs)
  is emitted as every character alone *and* every overlapping pair, both at the position of the
  first character (Lucene's `CJKBigramFilter` with `outputUnigrams`). A run of one character is that
  character alone. Text outside a run comes out as `default` would emit it, so Latin words, numbers
  and digests in a CJK field still match as they do today. Pairs never cross punctuation, because
  the tokenizer has already split there.
- *`cjk_fold`* — the same, with a `ChineseFold` filter ahead of `CjkBigram`: each traditional
  character mapped to its simplified form, one character to one character, by our own table of
  2,974 pairs (see *Data*). The fold does not have to produce correct simplified text. It only needs
  a form that the text and the query both fold to. So none of OpenCC's phrase machinery is needed.
  Traditional to simplified is the direction that folds: many traditional forms map to one simplified one.
  The reverse direction branches (发 → 發 or 髮) and would need context. For Chinese only. Japanese kanji
  must not take it: the table maps old-style kanji to Chinese simplified forms Japanese text does not use.

*Query side.* The query parser already does the rest: a query word that analyzes into several
tokens becomes a `PhraseQuery` built from each token's position (`query_parser.rs`, the
`positions_and_terms` path), and `PhraseQuery::new_with_offset_and_slop` sorts by offset without
refusing equal ones. So `道` is one term; `孔子` is the phrase {孔@0, 孔子@0, 子@1}; `學而時習之` is the
phrase of its pairs and characters. Each matches exactly where the characters stand together. **First
step of the work:** a tantivy-level test that a phrase with two terms at one offset matches, scores
and highlights correctly. If it does not, the fallback is pairs only (one per position) plus the single
character for a one-character run, which loses one-character queries inside words.

*Data.* OpenCC is not used as a library: no crate, no C++ and no runtime dictionary. Most of
OpenCC serves conversion, not folding:
- `STPhrases` (1 MB) picks the right traditional character from context.
- The TW/HK phrase and variant tables carry regional vocabulary.
- The seal-script and Japanese shinjitai tables serve other scripts.

Only its character table, `TSCharacters.txt`, is a fold, and the table is derived from it. The table is
generated like the Croatian lexicon:

1. A `tools/zh-fold/` script reads `TSCharacters.txt` at a pinned OpenCC commit and takes the first
   value of each entry.
2. It applies `overrides.tsv`, a short hand-reviewed list of fixes. Each line names its reason and
   its reference, Unihan `kSimplifiedVariant` (see *Measured*).
3. It keeps only pairs where both characters are in the Basic Multilingual Plane, and resolves chains
   so that the fold is idempotent (`fold(fold(c)) == fold(c)`).
4. It writes `crates/storage/src/analysis/cjk/data/` with a `MANIFEST.txt`: the source, the commit,
   the overrides' sha256 and the counts.

The output is two sorted `[u16; 2974]` arrays, keys and values, included as a Rust constant: **12 KB**,
with no parsing at start-up and no allocation.

*Lookup.* A character outside U+3400–U+9FFF returns at once, which covers all Latin text and kana.
Otherwise a binary search runs, about 12 steps over 6 KB of keys that stay in the CPU cache. Every
key and value is a 3-byte UTF-8 character, so the fold rewrites the token's bytes in place without
reallocating. If profiling ever shows the search, a 3.4 KB presence bitmap over U+3400–U+9FFF with
per-word rank counts makes it constant time at the same total size. The pair generation costs far
more, so this is not planned.

*Attribution.* OpenCC is Apache-2.0, the licence of the storage crate, and
`licenses/LICENSE-APACHE-2.0` is already in the tree. OpenCC ships no `NOTICE` file. Apache-2.0
§4 asks a derived work to credit its source and say it was changed. The `MANIFEST.txt` and a
comment on the table say: "derived from OpenCC `TSCharacters.txt` (Apache-2.0, commit …), reduced
to BMP pairs, with overrides". The overrides are our own reviewed list. Unihan is cited there as
the reference, and no Unihan file is copied, so the Unicode licence notice is not needed.

**Measured** (Gutenberg sample, 15 Chinese books, Python simulation of both analyzers):

- *Fold reach.* Folding changes 26.3% of character occurrences (2,123 of 6,344 distinct characters).
  Of the 2,000 most frequent two-character words, 763 (38%) are spelled differently in simplified.
  680 of those find nothing typed in simplified without the fold; with it, all 763 find every
  occurrence.
- *Variants joined.* Variant spellings inside traditional text meet too: 爲 82 / 為 6,070,
  裏 1,444 / 裡 1,653, 個 7,874 / 个 689.
- *Price.* 4.2% of single-character hits and 3.5% of two-character hits come from another original
  form. Inspected, the largest are variants of one word (一個/一个, 那裏/那裡), which is the gain. Real
  merges of different words: 雲 cloud / 云 say, 後 after / 后 empress, 髮 hair / 發 emit,
  乾 dry / 幹 do / 干, 穀 grain / 谷 valley, 醜 / 丑, 薑 / 姜, 鬥 / 斗. A two-character query mostly
  separates them again, as `de_stem_fold` joins `Größe` and `große` and context separates them.
  (Fold reach and price measured with OpenCC's table alone. The overrides below change 0.4% of
  occurrences.)
- *Table source.* The test that matters is whether a simplified character a user types (the GB2312
  set) folds to the same character as its traditional form. Corpus occurrences the fold misses:

  | Table | Pairs | Missed occurrences |
  |---|---|---|
  | OpenCC `TSCharacters`, first value | 3,221 | 9,106 (0.65%) |
  | Unihan `kSimplifiedVariant`, first value | 6,870 | 7,964 (0.57%) |
  | OpenCC + Unihan where OpenCC leaves a character unchanged | 3,235 | 3,165 (0.23%) |
  | the same, BMP only | 2,978 | 3,165 (0.23%) |
  | the same, reviewed: 幺→么, 阪→坂, 戠→只 and 覆→复 dropped (the design) | 2,974 | 3,354 (0.24%) |

  - **OpenCC's one big gap is 著/着: 5,728 occurrences, 63% of its misses.** OpenCC keeps 著 apart
    because both characters exist in simplified, but traditional books write 著 for the particle
    too, so a simplified query for 看着 finds nothing. Unihan maps 著 → 着.
  - **Unihan alone misses** 裡/里 and 淨/净, which OpenCC folds.
  - **The merge adds 14 pairs. 10 are kept as overrides:**
    - 著→着, 藉→借, 瞭→了, 衹→只, 彞→彝, 嶴→岙;
    - the rare 薴→苎, 唚→吣, 垵→埯, 礆→硷.
  - **4 are dropped:**
    - 幺→么 and 阪→坂: both characters stand as written in simplified (幺 'smallest', 大阪);
    - 戠→只: not a simplification of the same word;
    - 覆→复: see *Open*.
  - **Dropping them costs 189 occurrences** of simplified-query misses.
  - **The 3,165 left should stay unmatched.** They are different words that both exist in both
    scripts (呆/待, 象/像, 坐/座, 具/俱), so a fix there would only merge words.
  - **Dropping the non-BMP pairs costs nothing.** They are 257 pairs between rare extension
    characters: 39 occurrences in the corpus, none in the miss count above.
- *Size.* 1.40 M single-character tokens (6,351 distinct) and 1.16 M pairs (313,882 distinct) on the sample, against
  245 k clause tokens today. Measured in Tantivy only: the stored body is unchanged, and with a
  ghost field ([Q1](#q1--ghost-fields-index-columns-derived-from-another-field-under-a-condition))
  redb pays nothing.

**Use.** A field per script, fed as a ghost by language. In the Gutenberg schema:
`text_zh` = `cjk_fold` for `lang` zh, and `text_ja` = `cjk` for ja and ko when such books are
loaded (full catalogue: zh 443, ja 21, ko 1).

**Open.**

- Fold full-width Latin and digits (Ａ１ → A1, NFKC width only) in both analyzers. Likely yes; it is cheap.
- 覆→复: Unihan's mapping holds for 答覆→答复, but 覆 (cover, 覆盖) is its own word in simplified too.
  Proposed: leave it out of the overrides, as the reviewed table does; revisit if a corpus shows 答覆.
- The 460 CJK compatibility ideographs (U+F900–FAFF) could fold to their unified forms in the same
  table, as NFC would. Cheap, but the Gutenberg sample holds none.
- Whether `cjk` should skip lowercasing outside the runs. It should not: `default` lowercases.
- A Japanese dictionary analyzer (`lindera`): deferred until a real Japanese corpus asks for it.

**Cost.** Two analyzers, two filters of about 150 lines together, one generated 12 KB table, one
generator script, no new crate.
Existing fields are unaffected: these are new names. Indexes start using them by declaring a field.

**Tests.** Per analyzer: a character, a pair, a clause and a mixed Latin/CJK token analyze as
designed; the phrase over equal offsets matches (the first step above); `cjk_fold` makes 學而 ≡ 学而,
為 ≡ 爲 ≡ 为, 裏 ≡ 裡 ≡ 里, 著 ≡ 着, and keeps 象 ≠ 像 and 坐 ≠ 座; Japanese kana are bigrammed, not
folded; the token cap test covers both names; the `every_listed_tokenizer_is_registered` test
passes with both added. On the table: keys strictly ascending, every key and value
in U+3400–U+9FFF, the fold idempotent, and the `MANIFEST.txt` sha256 matching the committed data.

**Docs.** Both rows in the tokenizer table of `docs/API_REFERENCE.md`, with the fold's merges
named, as for the other `_fold` analyzers; a `CHANGELOG.md` entry; the MCP `describe_index` text
names them.

---

### U2 — Japanese and Korean folds: old-style kanji and Hanja

✅ **Done** 2026-11-06. Built and tested as designed below, the same day it was filed from the
Project Gutenberg case, once its Japanese books were searchable under `cjk`. U1 recorded the limit:
`cjk` does not join `淸吉` and `清吉`.

**As built**, where it differs from or settles the design:

- *Japanese table: 905 pairs, 3.6 KB.*
  - 408 reversed OpenCC old forms, 364 `kJapaneseNewVariant` pairs, 44 overrides, 460
    compatibility ideographs and 47 chains resolved (劒→劍→剣).
  - OpenCC's six conflicts each carry a `# @reverse-prefer:` line in the file itself (鹽→塩, 畫→画,
    鋪→舗, 莊→荘, 鬥→闘, 驅→駆). The build follows those lines and refuses a conflict without one.
    With them, Unihan agrees with OpenCC on every character both hold.
  - No standard kanji (常用 2010) is a key.
- *The overrides are 44, not about a dozen.* Among them: the four old forms with no Unihan variant
  (逹 靑 淸 尙), 畵→画 (OpenCC maps 畵 to itself), two `kZVariant` and 38 `kSemanticVariant` pairs.
  The build checks each Unihan reference against `Unihan_Variants.txt`; that check caught one
  wrong code point, 泪, which now folds via 淚. 呑→吞 is left out because it points the wrong way:
  呑 is the Japanese standard form.
- *Korean table: 8,465 pairs, 33.9 KB*, as designed. The initial-sound rule and the jamo
  composition are done in code (`initial_sound`, `compose`), not in the table.
- *Runtime.* The Chinese-only `ChineseFold` became `CharFold`, with one `CHINESE` and one
  `JAPANESE` table, plus `KoreanFold`. The arrays are `static`, since 34 KB is over clippy's limit
  for a `const` array.
- *Generator.* `tools/cjk-fold` replaces `tools/zh-fold` and builds all three tables. The Chinese
  arrays come out identical; the file was renamed `fold_table.rs` → `zh_table.rs`.
- *Licence.* `licenses/LICENSE-UNICODE-3.0` is the text from unicode.org; the top-level `LICENSE`
  lists it.

**Measured end to end** (release build, a scratch node; the 21 Japanese books and the Korean
dictionary, with `cjk`, `cjk_ja_fold` and `cjk_ko_fold` as ghosts of one text). For every Japanese
query tried, `cjk_ja_fold` finds exactly the chunks holding the word in either form, and the old
form finds the same chunks:

| Query (old form) | Chunks with the new form | With either form | `cjk` | `cjk_ja_fold` |
|---|---|---|---|---|
| 清吉 (淸吉) | 0 | 11 | 0 | 11 |
| 学校 (學校) | 36 | 174 | 36 | 174 |
| 国 (國) | 244 | 467 | 244 | 467 |
| 達 (逹) | 167 | 417 | 167 | 417 |
| 気持 (氣持) | 150 | 215 | 150 | 215 |
| 強い (强い) | 103 | 174 | 103 | 174 |
| 世の中 | 59 | 59 | 59 | 59 |

Korean, on one document in Hanja (`女子大學에 入學한 李氏의 歷史 工夫`) and one in Hangul:
- under `cjk_ko_fold`, 여자, 女子, 대학, 입학, 이씨, 역사, 歷史 and 공부 each find both documents;
- under `cjk`, each finds only the one in its own script;
- a document stored as conjoining jamo is found by 한국 and 가족.

**Today.** Two scripts of one language stay apart under `cjk`.

- *Japanese* was written in old-style kanji (旧字体) until the 1946–1949 reforms. A modern query
  finds none of it: `清吉`, `読書` and `気持` miss `淸吉`, `讀書` and `氣持`.
- *Korean* writes many words in Hanja in older and formal text (`家族` for `가족`), so a Hangul query
  misses them. Korean can also be stored as conjoining jamo (NFD) instead of syllables, which
  match nothing typed normally.

`cjk_fold` is no answer for either. Japanese simplified its kanji differently from Chinese (氣 is
気 in Japanese, 气 in Chinese; 圖 is 図 and 图), so the Chinese table would turn old Japanese into
Chinese forms that no Japanese query uses.

**Measured** on the 21 Japanese books of Project Gutenberg (509,622 kanji, mostly 1900s–1920s
literature; Aozora ruby stripped by the loader):

| Table | Pairs | Kanji occurrences folded |
|---|---|---|
| OpenCC `JPShinjitaiCharacters.txt` (commit `fae2a0a`), reversed | 408 | 29,761 (5.84%) |
| Unihan 18.0 `kJapaneseNewVariant` | 364 | 27,494 (5.39%) |
| Both, merged | 470 | 29,761 (5.84%) |

- *The two sources agree* on 300 of the 302 characters they share. They differ on 鹽 (OpenCC 䀋,
  Unihan 塩) and 莊 (庄 / 荘); Unihan's form is the Japanese one in both cases.
- *OpenCC's reversed table has six conflicts*, where one old form sits under two new ones: 鹽, 畫,
  鋪, 莊, 驅 and 鬥. Each takes Unihan's value, or the 常用 form where Unihan has none.
- *Neither source holds the commonest old forms of this corpus.* These are variants of one
  component that Unicode encodes apart: 逹 342, 强 241, 靑 238, 淸 172, 敎 166, 飮 119, 吿 50,
  尙 49, 耻 33, 塲 27, 决 22, 囘 20. About 1,500 occurrences in all. They go in a reviewed
  `overrides.tsv`, each line with its reference (Unihan `kZVariant` or `kSemanticVariant` where
  it has one).
- *Unihan's semantic variants are too loose to take whole*: they include 只→子, 捌→八 and 愈→愉.
  The 1956 書きかえ pairs (慾→欲, 歎→嘆, 煖→暖, 廻→回, 盃→杯) are different characters that a
  modern text replaced. They are left out of the first table, and each is a judgment call to make
  against a corpus.

Korean has no corpus here. Gutenberg's one Korean item is a Korean–English dictionary (5739),
with 25 Hanja words. All 25 fold, by the rule below, to the dictionary's own Hangul headword (家族
가족, 工夫 공부, 無窮花 무궁화, 太極旗 태극기).

**Design.** Two analyzers, registered beside `cjk` and `cjk_fold`. Each places a fold filter
ahead of `CjkBigram`, as `cjk_fold` does:

- *`cjk_ja_fold`*: a `JapaneseFold` filter maps each old-style kanji to its new form, one
  character to one. The table merges the two sources above with the overrides. The compatibility
  ideographs U+F900–U+FAFF go to their canonical form (神 U+FA19 → 神 U+795E), and from there
  through the table. Chains are resolved so the fold is idempotent. BMP only, with every key and
  value a 3-byte character, so the token is rewritten in place and its offsets stay exact. Size
  is about 2 KB. Japanese only: `cjk_fold` stays the Chinese analyzer.
- *`cjk_ko_fold`*: a `KoreanFold` filter does three things.
  - *Jamo are composed into syllables* (the Hangul part of NFC, by arithmetic, with no tables).
  - *Each Hanja becomes its Hangul reading.* The table is Unihan `kHangul`: 8,465 BMP characters,
    of which 270 are compatibility ideographs. Where a character has several readings (383 do),
    the fold takes the one flagged `E`, then `0`, then the first. 74 characters take a reading
    other than the first listed (樂 → 락, not 낙).
  - *The initial-sound rule (두음법칙) applies to the first Hanja of each run.* So 女子 folds to 여자
    and 子女 to 자녀, 李 to 이, 樂園 to 낙원, as South Korean spelling writes them.
  The values are Hangul syllables, 3 bytes like the keys. Size is about 33 KB.

  A Hangul query then finds text written in Hanja, and a Hanja query is folded the same way.
  The fold is lossy where the language is ambiguous, and that is accepted:
  - one reading per character (金 is 금, never the surname 김);
  - the initial-sound rule misses a word that starts inside a Hanja run (新女性 → 신녀성, not 신여성);
  - North Korean spelling, which has no initial-sound rule, folds to the southern forms.

*Data.* `tools/zh-fold` becomes `tools/cjk-fold`, with one generator for all three tables. The
Chinese table must come out with identical arrays. Sources are pinned by commit or date and
sha256, and each table's `MANIFEST.txt` lines carry the counts and a checksum the storage tests
verify.
- *Licences:* OpenCC is Apache-2.0, credited as in U1. Unihan is under the Unicode License v3,
  which asks for its notice with the derived data. The plan is `licenses/LICENSE-UNICODE-3.0` plus
  the credit line in the manifest; `deny.toml` already accepts Unicode-3.0 for dependencies.

*Reindex.* None for existing fields: `cjk` and `cjk_fold` do not change. A field moved to a new
analyzer is rebuilt by reloading it.

**Tests.**
- *Japanese:* `淸吉` ≡ `清吉`, `讀書` ≡ `読書`, `氣` ≡ `気`, `鹽` ≡ `塩`. A 書きかえ pair such as 慾 /
  欲 stays apart. Kana, Hangul and Latin come out as under `cjk`.
- *Korean:* `家族` ≡ `가족`, `女子` ≡ `여자`, `子女` ≡ `자녀`. Jamo `ᄒ ᅡ ᆫ` (NFD) ≡ `한`. Kana and
  Latin come out as under `cjk`.
- *Both tables:* sorted, in range, idempotent, and matching the manifest. A fixture search with
  each fold.

**Consumer.** The Gutenberg case: `text_ja` moves to `cjk_ja_fold`, and Korean gets its own
`text_ko` on `cjk_ko_fold` once a Korean-language book is in its collection.

### U3 — `raw_fold`: a whole value matched in any case

✅ **Done** 2026-11-09, in 0.3.10, found with
[A8](#a8--what-a-field-tells-an-agent-about-matching-it). Every analyzer that lowercases also
split into words, and `raw`, the one that kept a value whole, kept its case — so a field of names,
codes or labels chose between exact-but-case-sensitive (`string`) and any-case-but-by-word
(`text`). Case varies within one field in real data: a gazette's body names mix `Vlada Republike
Hrvatske` and `PREDSJEDNICA REPUBLIKE HRVATSKE`, its document types are `RJEŠENJE` where a reader
types `rjesenje`, a CELEX number is `32013R1303`.

**What landed.** `raw_fold`: tantivy's `RawTokenizer`, then `LowerCaser` and `AsciiFoldingFilter`,
uncapped like `raw`, declared on a `text` field (a `string` field builds `raw` whatever it
declares). Its postings default to `Basic`, as a `string` field's do: one term has no positions,
and a quoted value is one term, not a phrase. Nothing on the query side needed changing — tantivy
analyses a range's bounds and an `IN` set's values with the field's analyzer, and the prefix
rewrite already ran its term through it — so `doc_type:rjesenje`, `passed_by:hrv*`,
`doc_type:[rjesenje TO zakon]` and `doc_type: IN [zakon uredba]` all fold, a word of the value
still matches nothing, and the hit returns the value as written. A fast column on such a field
holds the untokenized value, so a sort orders by the value as written. Its matching rule is in
`TOKENIZER_RULES`, so `describe_index` explains it. A new name: no existing field changes. A field that
holds data takes it with a reindex, declared on the field itself or, keeping a `string` field as it
is for exact matching, on a ghost of it.

## W. Mixed-workload review ✅ Done

Opened and closed 2026-11-13. Scoped against the code at `be89c87`, after the changes of
2026-11-11 that stopped reads waiting behind writes (`9622b20`), bounded uncommitted writes by
bytes (`5643279`) and paced a delete by query to its request's budget (`4f7eb9d`). The question
was whether a node taking searches, bulk and single writes and occasional deletes by query at
once — continuous ingestion beside agent and application searches — is in shape for production.

**How it was reviewed.** The write, commit, dispatch and delete paths read in full; a probe test
for each suspected defect, kept as a regression test where it failed; and a mixed run on one
4-shard node: 500 searches a second offered, bulk at four connections in batches of 500, four
single-write connections, and a delete by query of 50,000 documents every few seconds with one
of 200,000 among them. The node's configuration set `search_threads = 8` on 15 cores, about half
the default width, so the latencies below are those of a read pool run nearly full — see the
last paragraph of this section. Every delete was followed to completion, then a dry run and a search of a
deleted range, the node's health, and the worker pool's `abandoned`, `refused_at_admission` and
`jobs_dropped`.

**What held.** No lock or queue made reads wait for writes: with the read pool full and a
hundred requests queued, every read thread was on the CPU and the writer, merge and indexing
threads were idle. Every delete by query completed in one request; a dry run and a search of a
deleted range answered 0; health stayed green and the three counters stayed 0, before the
changes below and after them.

**Measured**, two runs a build in alternating order, the deletes running:

| | Before | After W1–W5 |
|---|---|---|
| Search p50 | 82, 66 ms | 11, 11 ms |
| Search p99 | 478, 407 ms | 367, 352 ms |
| Searches refused (`503`) | 624, 376 | 230, 178 |
| Bulk | 28.7k, 28.9k docs/s | 30.8k, 32.1k docs/s |
| Single writes | 79, 81 /s | 90, 93 /s |
| A delete of 50,000 | 0.53–1.14 s | 0.37–0.59 s |

Without deletes, searches beside bulk and single writes were unchanged: p99 9–12 ms on either
build. One run with W6 and W7 in gave the same shape — search p50 13 ms, p99 300 ms, 290
refused, no write or bulk batch refused.

**The search p99 above is the test configuration's, not a delete's.** The first reading was
that a delete by query's find, which walks every match on the read pool and takes up to half of
it, was what left search p99 at some 300 ms. Measured apart, it is not:

- Searches at 500 a second with one delete of 77,000 documents and no ingestion: p99 15 ms.
- The same beside bulk and single writes, five runs: p99 73–99 ms, nothing refused. With the
  find moved off the read pool, five runs: 44–99 ms. The pool's queue moved from about 9.5 to
  11 while the delete ran, either way.
- At 700 searches a second the pool of 8 filled as ingestion grew the index — the bench's
  search matches every document and counts them, so its cost follows the index's size — and
  refused 480–1,505 searches a run, starting some eight seconds after the delete had answered.
- With `search_threads` at its default, the 15 cores of the node: p99 21–27 ms at 700 a second
  and 8–9 ms at 500, nothing refused, and bulk and single writes no slower (32k documents and
  101–105 writes a second, against 28–31k and 81–93 at 8).
- `merge_num_threads` at 1, 2 and 4 made no difference to searches, bulk, single writes or the
  delete: the merge threads were idle throughout.

So the table above compares two builds fairly — both ran at 8 — and overstates what either
would show on a node left at its defaults. Nothing was changed in the code for it. The sample
configuration in `docs/CONFIGURATION.md` showed `search_threads = 8` as though it were the
default, and now shows the setting commented out.

**Left as found.** A delete by query still removes a document that was updated after the last
commit so that it no longer matches; the API reference says so.

### W1 — An index lost its idle commit when its writer thread was replaced

✅ **Found and fixed 2026-11-13** (`443fd76`). Each index with uncommitted writes has an
idle-commit supervisor: a task that asks the shard's writer thread to commit once no write has
arrived for `supervisor_timeout_secs`. It captured the writer's channel when it was armed. A
shard replaces its writer thread if that thread dies, on a new channel; the supervisor's next
commit request failed on the closed one and the task exited, leaving its entry in the map that
later writes look in. Those writes found the entry, sent their timer reset to nobody, and armed
no new supervisor — so the index had no idle commit again until the node restarted. Reproduced
on a build with the fault seams: three acknowledged writes were still out of search after four
idle timeouts. They were durable throughout, and appeared with the next commit a later write
brought.

The supervisor now reads the writer's sender from the shard's shared slot at each timeout, so
the same task reaches the replacement writer and commits what was acknowledged before the
crash, with no further write. A request that fails because the replacement is not published yet,
or a reply dropped by a writer that died with the commit in hand, leaves it armed for the next
timeout. A write that finds an entry whose task is gone replaces it. Pinned by two tests on any
build and one end to end on a fault-injection build.

### W2 — The operation backstop committed ahead of the interval under bulk

✅ **Done 2026-11-13** (`dfdde77`). With a commit interval set, an index also commits once it
holds a count of uncommitted operations whatever the clock says, to bound what a restart
replays. Until `5643279` that count grew with the index, from 20,000 to 400,000; since then it
was a flat 20 × `default_batch_size`, 20,000 by default. A shard taking 15,000 documents a
second reaches that in 1.3 s, ahead of its interval of 2 to 3 seconds by shard, so under bulk
the count decided the commits, about half again as many as the interval asks.

It is now 100 × `default_batch_size`. Bulk at eight connections, batches of 500, two runs a
build: 57.2k and 58.7k documents a second before, 61.4k and 62.6k after. The bytes backstop of
`5643279` — four writer arenas of uncommitted writes per index per shard — is unchanged and
bounds the replay whatever the document size, so the count is left to bound what bytes do not
measure: the operations, deletes above all. That the count was committing early is inferred
from the thresholds and the throughput; counting the commits directly needed debug logging,
which halved the load.

### W3 — A delete by query checked every match against the store under ingestion

✅ **Done 2026-11-13** (`d43df87`). The find reads the last commit, and a document deleted since
is still in it, so each match is checked against the document store — one point read a match,
the largest cost of the find — and a count walks every candidate to do the same. The check ran
whenever the index had any uncommitted write. On an index under continuous ingestion that is
always, though a put removes nothing the searcher holds: only a delete since the commit can
leave a match the store no longer has.

The store now counts uncommitted deletes per index beside its operations and bytes, and the
find checks against the store only while that count is not zero. Otherwise the count phase is
the index's own count and the find resolves ids alone. This is what moved the table above: the
count and the find hold read threads for less time, so the searches beside a delete wait less.

### W4 — Reader reloads were not serialized

✅ **Done 2026-11-13** (`d43df87`), found by reading, not seen in a run. A commit reloads its
index's reader on the writer thread; a search that finds a background merge has published new
segments reloads it on a read thread. Tantivy's reload builds a searcher from `meta.json` and
then stores it, with nothing ordering two callers, so a search's reload begun before a commit
could store after the commit's own and leave the reader without the newest commit until the
next commit or merge — while the index's pending count read zero, which a delete by query takes
to mean the reader is current. A second reload of the same segments also discards the caches
warmed for the first.

Reloads of one index's reader, and its first open, now take turns under a lock kept with the
index's `meta.json` probe. A commit, a close and a finished merge wait for their turn; a search
that noticed a merge leaves the work to a reload already running, and looks again a second later
if that one began before the change it saw.

### W5 — Three small hardening changes on the write path

✅ **Done 2026-11-13** (`e7edba2`), each a few lines.

- *Jobs never started are answered at shutdown.* A job a worker had taken and not started was
  dropped when the worker stopped, and its caller was told the outcome was not confirmed — the
  answer for an operation that may have run. These are now refused with `503`, *the node is
  shutting down; the operation was not started*, as are the jobs still in the worker's queue.
- *The coalesced batch reply split is checked.* Several bulk requests to one index are applied
  as one transaction and the sequence ids handed back by each request's count. The split
  sliced the ids unchecked, outside the guard that catches a panic per command, where the path
  beside it already checked; a wrong count would have taken the writer thread down.
- *One batch per bulk request.* The shard grouped a request's documents by index name, a map
  lookup and a clone of the name per document, though a request names one index.

### W6 — One kind of request could take every permit at the door

✅ **Done 2026-11-13** (`600ffbc`). `max_concurrent_requests` was one count for every request.
Inside the node the worker pool keeps writes to three quarters of a worker's slots so reads
always have some, and nothing did the same where requests arrive: a flood of searches held
every permit and the node answered its writes and deletes `503` while its writer threads were
idle. Under 2,000 searches a second offered, 10 of 12 deletes by query and 88% of single writes
were refused.

The door now classes a request by its method and path, before any body is read: searches (both
search routes and `/mcp`), writes (the document, bulk and delete-by-query routes), and the rest.
Searches may hold three quarters of the count at once, and so may writes; the rest are bounded
by the count alone. With 16 permits, 64 search connections and 4 writers: 40,222 writes refused
in 15 s before, none after, the searches served at the same rate. The `503` names the bound it
met. The cost: a node serving one kind only admits three quarters of the count. Pinned at a
count of 16 with bulk alone, it moved 15% fewer documents (252k against 295k a second), and
with the count raised to 21 — the same sixteen writes admitted — as many as before (298k). At
the default 128 the share is 96, past what a node's writer threads use.

*Refusals read as broken connections.* A refusal was answered without reading the request's
body, so the connection closed while a client was still sending a bulk batch, and the client
reported the `503` or a transport error, whichever it saw first: 1,258 of 33,085 refused batches
of 2,000 documents. A refused request's body is now read and discarded first, up to 4 MB and
250 ms — none of 30,279 refusals reached the client as a transport error, and throughput at an
equal write share was unchanged. Past those bounds the answer is immediate, as before, and says
`Connection: close`. Having the client announce the body with `Expect: 100-continue` was the
other option and was not taken: it needs every client to cooperate, and the drain serves the
ones that do not.

### W7 — Reads stalled once a worker held its limit of set-aside writes

✅ **Done 2026-11-13** (`09cce73`). Since `9622b20` a worker sets a write aside when no writer
slot is free and serves the reads behind it. It took both kinds off one queue, though, and
stopped taking jobs once it held twice its width in set-aside writes, so that the queue's own
capacity bounds the backlog: three writes running and eight set aside at a width of four, in the
probe; 22 outstanding writes on one worker at the default width of eight. From there the
searches queued behind them waited for a writer thread they did not need. Out of reach on a
node of four or more shards at the default `max_concurrent_requests` (eight workers, 176
writes), and reachable with one or two shards, or a raised limit, when a writer thread is slow.

Each worker now has a queue for reads and a queue for writer work. At its limit of set-aside
writes it stops reading the write queue and goes on reading the other; a full write queue
refuses writes alone, where a full shared queue refused both. The refusal on a limit, without a
second queue, was the smaller change and was not taken: it would have shed writes on a node
with no request budget, where nothing is shed today. `/_admin/workers` reports `queue_capacity`
for both queues together.

## X. Stored documents, compressed ✅ Done

Opened and closed 2026-11-13. A shard's `store.redb` holds every document as a JSON row in
`data_<index>`, and on a text collection that file is most of what the node keeps: 3.0 GB of
redb beside 211 MB of Tantivy files on the largest shard of the development node. The search
index does not hold the document (its fields are indexed, not stored, apart from the id), so the
row is the one copy, and the place a byte saved is a byte saved.

### X1 — A document row is LZ4-compressed against its index's own first documents

**What was measured first.** Documents here are small, a kilobyte or two, and repeat little
inside themselves; what they repeat is each other: the field names, the fixed values, the
phrasing of a collection. Each shard's rows were read from a copy of the file and recompressed
three ways.

| Sample (rows read) | LZ4 per row | LZ4 + a trained 64 KB dictionary | LZ4 over 16 neighbouring rows |
|---|---|---|---|
| Real text, 3,390 rows, 2.7 KB average | 75% of raw | 60% | 63% |
| Real text, 936 rows, 1.7 KB | 82% | 27% | 39% |
| Synthetic benchmark documents, 150,000 rows, 1.8 KB | 45% | 8% | 8% |

A row alone saves a fifth on real text; against a dictionary of the collection's own documents,
a half to three quarters. A decode costs 0.3–2.5 µs a row against 0.15 µs for a read of the raw
row, and a page of ten hits pays 10–25 µs against search times in milliseconds. A compress costs
1–9 µs a row. The samples of real text are small, and the third is generated, so the ratios are
indications, not a promise.

**Why not compress in blocks, as Tantivy's document store does.** It buffers documents to 16 KB
and compresses the block, with a skip index to find a document's block and a small cache of
decompressed ones. That works because a segment is written once and never changed. A row here is
keyed by its document id and is updated and deleted in place: every write would read, decompress,
change and rewrite 16 KB for a 1.7 KB document, and a second mapping from id to block would have
to be kept right on every write. The neighbouring-rows column above shows what blocks buy: no
more than the dictionary does on real text. Two ideas from Tantivy were kept: a stored row names
its own codec, and compression happens outside the write transaction (see below).

**What was built.** The row is either as written (a JSON object, first byte `{`, which is every
row any earlier version wrote) or `0x01`, the length as written, the length of dictionary it was
compressed against, and an LZ4 block. A row that would not shrink stays as written, and nothing
under 64 bytes is tried.

The dictionary is one per index per store, in a table `_doc_dict`, at most 65,535 bytes, which
is the most LZ4 can refer back. It is **append-only**: while it has room, the documents a batch
writes are appended to it whole, and once full it never changes. A row records how much of it
it was compressed against and is decompressed against that prefix, so a row written when it
held 12,000 bytes reads the same when it holds 65,535: nothing is versioned, nothing is
re-encoded. A batch is compressed against the dictionary as last committed, before the write
transaction opens, and the bytes it adds commit in that transaction; a row can only name bytes
the table holds. A copy kept in memory per index may be behind the table and never ahead of it;
a read that finds a row needing more than its copy holds reads the table again, once.

Simulated on the same rows before it was built, the dictionary the writes fill reaches 30–61%
of raw bytes where a trained one reaches 27–60% on the two real samples (the first 14 and 44
documents fill it), and 12% where a trained one reaches 8% on the synthetic one. Filling it
needs no training pass, no background work and no coordination: the shard's writer is the only
thing that appends.

**Where it reaches.** One write site, and the five reads of a stored row go through one decode:
the page fetch, `get_by_key`, WAL replay at boot, a delete by query's check of its matches
against the store, and the schema-field sample. `delete_index_data` removes the index's
dictionary in the transaction that removes its rows and moves an epoch so a copy read before the
delete is not put back after; the name's next documents start a dictionary of their own.

**`cameodb compact --rewrite`.** The one way to compress what a node wrote before, and to take
the early rows of a young index to the whole dictionary. For each data table it reads every row
(decoding a row compressed against a dictionary that was still filling), fills a fresh
dictionary from the table's first documents, and writes every row compressed against all of it,
the dictionary going into the first transaction that holds a row naming it. Each table's count
is checked as before. An in-place `compact` moves pages and does not touch a row.

**What it cost and what it bought.** Release builds, a fresh node, the default read pool
(15 threads), seeded with 200,000 documents, then bulk (four connections, batches of 500) and
four single-write connections for 15 s each, then 500 searches a second for 20 s; two runs each.

| | Before | After |
|---|---|---|
| Bulk ingest | 32.1k and 32.9k documents/s | 38.5k and 38.9k |
| Single-write latency, p50 and p99 | 21 ms, 94–103 ms | 21 ms, 93–95 ms |
| Search service time at 500/s on 200k documents, p50 / p99 | 1.10 ms / 1.77–1.91 ms | 0.97–1.10 ms / 1.49–1.89 ms |
| `store.redb`, 200k benchmark documents | 78–84 MB | 48–49 MB |

Bulk is faster because fewer bytes go into redb. Everything else is unchanged, within the spread
of the runs. On a copy of the development node's largest shard a rewrite took `store.redb` from
3,036 MB to 310 MB in nine seconds, every one of its 1,085,679 documents decoding to the same
bytes as before; the two real-text tables came to 60.6% and 28.5% of their stored bytes, the
synthetic one to 13.1%. Most of that shard is synthetic, so the shard total says more about the
benchmark data than about yours: the real-text figures are the guide.

**On a full collection of real text.** A node holding 19.8 million rows of plain book text in four
shards, written entirely before compression existed, had `compact --rewrite --dry-run` report
52.7 GB → about 34.2 GB (35% off), from a sample of 4,000 rows per index. The rewrite, one file at
a time with the node stopped, ended at 28.3 GB (46% off): 11.9–14.3 GB per shard became
6.5–7.6 GB. The node then started on the rewritten files and its load check found the index in
sync, all 19,784,894 documents present. The dry run is the cautious side of the result on text
like this: rows of long running prose compress less than rows of repeated field names, and the
estimate came out about 6 GB high. The Tantivy files of the same node (22.7 GB) are not touched
by any of this, so the node's total went from about 75 GB to 51 GB, the rest being the search
index. The estimate came with the same work: `--rewrite --dry-run` compresses a sample of each
data table against a dictionary filled as the rewrite will fill it and reports the file's size
less the share it saves of the table's pages, where a plain `--dry-run` measures only in-place
compaction and says so.

**What it changes for an operator.** A 0.3.9 node cannot read a row 0.3.10 compressed, so there
is no downgrade once 0.3.10 has written to a data directory; the changelog's upgrade note says
so. Nothing is configured, and nothing needs migrating. Rows written before are read as they
are and compressed when next written; a rewrite compresses them all. A rewrite now fails on a
row that is neither a JSON object nor a compressed row, naming the document; it used to copy
any bytes.

**What it keeps.** Up to 64 KB of the first documents' text stays in an index's dictionary until
the index is deleted, whether or not those documents are. A deployment for which that matters
has a smaller alternative, a dictionary of field names and structure alone, which saves less; it
was not built.

### X2 — zstd as a node's choice for the rows it writes

Done 2026-11-14. X1 compresses with LZ4 because it is the cheapest to read. On long running
text LZ4 leaves the most behind — 61% on the prose table below — and that is where zstd, which
entropy-codes what LZ4 only copies, gains.

**What was measured first.** Every option zstd offers for a row this size, on one shard of the
development node, release build, one thread. Each table was split as a node would see it: the
dictionary filled or trained from the table's first documents (at most 2 MB, at most half the
rows), and only the rows after those measured, so no row was compressed against itself. Sizes
include the row header.

| 64 KB raw dictionary unless named | Prose, 2.7 KB a row | Generated, 1.8 KB | Short records, 1.7 KB |
|---|---|---|---|
| LZ4 | 61.0% · 14.2 / 1.6 µs | 13.2% · 4.7 / 0.3 µs | 29.5% · 5.6 / 0.4 µs |
| zstd level −1 | 57.1% | 12.5% | 29.6% |
| zstd level 1 | 45.0% · 8.6 / 3.8 µs | 12.0% · 2.2 / 1.2 µs | 25.1% · 3.8 / 1.9 µs |
| zstd level 1, 128 KB / 256 KB / 512 KB | 43.6% / 44.3% / 44.3% | 12.6% / 12.6% / 12.5% | 24.1% / 24.5% / 24.5% |
| zstd level 3 | 42.0% · 11.5 / 4.5 µs | 11.8% · 1.9 / 1.0 µs | 23.8% · 4.9 / 2.3 µs |
| zstd level 3, 512 KB | 39.7% | 12.6% | 21.6% |
| zstd level 5 | 41.0% · 21.2 µs to compress | 12.1% | 22.5% |
| zstd level 1, trained 64 KB | 43.7% · 6.8 / 3.3 µs | 11.1% · 0.9 / 0.6 µs | 22.4% · 2.0 / 1.4 µs |
| zstd level 3, trained 64 KB | 39.4% · 9.0 / 3.8 µs | 10.7% · 1.0 / 0.6 µs | 20.4% · 2.4 / 1.3 µs |

(Times are to compress / to decompress a row.)

- **Dictionary size: 64 KB, the same as LZ4's.** At level 1 a larger raw dictionary bought at
  most 1.4 points, and on the generated documents it lost; only at level 3 and above did
  256–512 KB buy 2 points. Keeping LZ4's size is also what lets both share one dictionary.
- **Level: 1.** Level 3 saves 0.2–3 points for 25–35% more time to compress, and the prepared
  dictionary zstd keeps per index per shard grows from 110 KB at level 1 to 206 KB at level 2
  and 462 KB at level 3: 44 MB against 185 MB on a node with a hundred indexes on four shards.
  Level 5 doubles the time to compress for one more point; negative levels lose most of the
  gain on prose.
- **The frame: zstd's standard one, at its default flags.** The row header already holds the
  tag, the length and the dictionary, so the frame's magic number and content size are four to
  six bytes a row said twice: leaving them out saved 0.2–0.3 points, 2.5% of a stored generated
  row, at no measured cost. It was built that way first and then put back, because the
  magicless format is zstd's "experimental" API and needs a reader told the frame is not
  standard. Rows are the frame Tantivy writes for its own blocks, read by any zstd, and the
  dependency uses the stable API only.
- **Trained dictionaries were the best on every axis**, and are not built: see below.

zstd at level 1 compresses faster than the safe-Rust LZ4 encoder used here, and decompresses
about three times slower: 10–30 µs on a page of ten hits.

**What was built.** `[storage] document_compression`, `"lz4"` or `"zstd"`; `"lz4"` is the
default and what a config without the line gets. It is a setting of the node, read at each
write, and decides writes only. A zstd row is `0x02`, then the same header as an LZ4 row — the
length as written, the length of dictionary it was compressed against — then the frame. A store
reads rows of either tag whatever it is set to, so an index may hold both, a changed setting
re-encodes nothing, and two nodes of a cluster may differ.

Both methods share the one dictionary, still at most 65,535 bytes and still append-only. To
zstd it is a raw-content dictionary: text to refer back to, with no tables of its own, so a
prefix of it is one too and a row compressed while it was filling reads against that prefix as
an LZ4 row does. zstd prepares a dictionary before compressing against it, which per row would
cost many times the row; the prepared form is made on the first zstd row compressed against a
given length of dictionary and kept beside the cached bytes, and never made on a node set to
LZ4. Decompression needs none. Contexts are kept per thread, and each row sets its own
dictionary on the context, so no row can be compressed against another index's. A damaged
row's claimed length is refused before it is allocated, as for LZ4, against zstd's own bound
(32,768 to 1); a frame that decodes to more than the header says is refused by zstd.

`compact --rewrite` compresses with the configured method whatever each row was written with,
so it converts a data directory in either direction, and `--rewrite --dry-run` estimates the
result. The crate is the zstd Tantivy already links (`zstd-safe` 7.4), so nothing new is built.
`cargo run --release -p storage --example doc_compression_cost -- <copy of a store.redb>`
measures both methods on any shard, leaving out the rows that filled the dictionary; on this
shard it reports 61.0% / 45.0%, 13.2% / 12.0% and 29.6% / 25.2%.

**Not measured:** a node under load. The bulk, single-write and search figures of X1 were not
rerun with zstd.

**Left, not filed.**

- *A trained dictionary.* zstd can train a dictionary from samples (`ZDICT_trainFromBuffer`):
  16–61 ms on 0.75–2 MB of an index's first documents here. Against it rows came out 1–2.4
  points smaller than against the raw dictionary at level 1 (3–5 points at level 3), and both
  compressed and decompressed faster. It would also hold fragments of many documents rather
  than whole first ones. What it needs that this does not have: a point at which an index has
  enough documents to train from, a second dictionary per index (rows before that point keep
  naming the raw one) and a dictionary number in the row; LZ4 cannot use it. The way in would be
  a new tag, so it can come later without touching what is written now.
- *Level 3 for an index that is mostly read rarely and kept long.* Per-index, not per node; it
  would need the schema to carry it.

**Left by X1, not filed.**

- *A second dictionary for an index whose documents drift.* The dictionary reflects the first
  few dozen documents, so a collection that later changes shape compresses less well. The row's
  header could carry a dictionary number and a second be started without touching old rows. It
  waits for the drift to be seen.
- *Compressing a bulk batch in parallel.* Once the dictionary is full a document's compression
  depends only on the document and the dictionary, so a batch could be compressed on several
  threads before the writer takes its transaction, as Tantivy compresses blocks on a thread of
  its own. Bulk already rose by a fifth with the compression in the writer's own path, so it
  waits for a measurement that says it is needed.
- *A switch.* There is none: compression is always on. `store.redb` files already written stay as
  they are until rewritten.

## V. Cluster HA — delivered items

The introduction to this group and its open items are in [ROADMAP.md](../ROADMAP.md), under [V. Cluster HA](../ROADMAP.md#v-cluster-ha--replication-the-two-node-mirror-and-elasticity--partial).

### V1 — A node that brings new shards cannot join a cluster that holds data

✅ **Done 2026-11-09** (step 6 of [the 0.3.10 order](../ROADMAP.md#the-order-of-the-remaining-work)). Joining
with no shards is [V8](../ROADMAP.md#v8--shards-belong-to-the-cluster-placement-on-a-version-checked-at-the-replica)'s. **Reproduced, then refused:** on a 0.3.9 image built
from `3e36143`, the *newcomer* phase showed the defect: node3 joined instead of stopping, the
members' ring grew from 8 shards to 12, and after every document was rewritten with a new title
both members found the 30 new versions and still 5 old ones — the old copies of the ids the ring
now gave node3. On this build the same phase passes in full: node3 stops with the refusal (exit
1), the ring stays at 8, and no old version is found. The first cluster run also found that the
coordinator's strong handles on the shard stores kept every store open past shutdown (26
"Storage still referenced" warnings); it holds them weakly since `70b1dfd`.

**What landed.** A member leaves out of its ring the shards of every node it has never known
(no shard of that owner in its map or its snapshot) while it holds a live index, and tells that
node once, with the reason (`JoinRefused`). The test is an index, not a document count: schemas
are the same on every member, so every member decides alike and their rings stay alike, where
counts differ from node to node. A refused node is kept out of the node registry, so it does not
leave the cluster degraded once it is gone. The told node stops — through the same graceful
shutdown as a signal, exiting with the reason — only if it holds no stored document; one that
does is another cluster's member, keeps running and refuses the others in turn, so two clusters
that meet never stop each other. With no index, nothing is refused: a fresh cluster grows as
before. The `cluster.sh` *newcomer* phase: node1 and node2 configured, documents written, node3
(not in their list) started empty — it must stop with the refusal, and the two keep their ring and
every document, and after every document is rewritten with a new title no node finds an old
version (the probe's `rewrite`, which waits out the commit). DEPLOYMENT says it. A node started empty in place of an old one ([OB27](../ROADMAP.md#ob27--a-replaced-node-never-leaves-the-cluster)) is such a
newcomer, and is refused now rather than joining beside its old identity.

**The finding, as filed.** Read from the code 2026-11-08. A node started with an
empty data directory creates `num_shards_init` shards and registers them
(`RegisterLocalShards`, `orchestrator.rs:4863`); their tokens take over part of every index's key
space, and no document moves. A later write of an existing id lands on the new shard while the old
copy stays where it was: a search returns both, and a delete routed by the id misses the old one.
**Change:** a node whose shards would take key ranges from a cluster holding documents is refused
with the reason, until V8 lets it join with none.

### V13 — A node whose disks move to another machine rejoins as itself

✅ **Done 2026-11-09** (step 8 of [the 0.3.10 order](../ROADMAP.md#the-order-of-the-remaining-work)). **Validated:** the
*moved disks* phase passed in both full `cluster.sh` runs: node3b reported node3's id, the ring
converged at once, every node counted three nodes, all 30 committed documents were found, writes
and deletes went through every node, and node1, restarted after the move, found node3b again.
Nothing needed fixing, as the code read beforehand suggested.

**What landed.** The `cluster.sh` *moved disks* phase stops node3 and starts its data directory
as `node3b` — another hostname, so another address — while every other node's configuration
still names node3. It checks the node id is unchanged, the ring converges, every node counts three
nodes (the probe's new `nodes` command), no committed document is lost, every node writes and
deletes, and that node1, restarted after the move, finds node3b again. Read from the code
beforehand: the libp2p key is in the data directory, so the peer id is unchanged; nodes dial their
seeds and DHT-discovered addresses, never the persisted registry, whose address is updated from the
connection and persisted with the next generation. DEPLOYMENT gains *Moving a node to another machine*: keep the old machine from starting
it again, bring every data path over whole, change only its own bind addresses, start it, check
health, tidy the others' `seed_nodes` and `cluster_nodes` at their next restart.

**The item, as filed.** Phase 2. The recovery a partitioned cluster relies on when its HA is in the
hardware: a machine fails, its disks (or its data directory, restored whole) are put in another
machine with another address, and the node comes back as itself. Read from the code 2026-11-09,
not yet run: the identity is the data directory (`node_identity.json` beside the shards), the node
dials its `seed_nodes` and the peers learn its new address on that connection, while every peer's
node registry still holds the old one (`PersistedNodeInfo.address`, `cluster_state.rs:94`) and its
own `seed_nodes` may list it. **Change:** a `cluster.sh` phase that moves a node's data directory
to a container with another address and checks it rejoins with its shards, every write and search
answering as before, and the old address dropped from the registry; fix what it finds; DEPLOYMENT
describes the procedure, beside the existing "restore it whole" rule.

## Y. Indexing posture — code, substrings, regex and JSON ✅ Done

Opened 2026-11-28, from indexing a repository's own code into a node: one row per code element
(a function, a struct, an impl head, an imports block, the `}` that closes a block), every byte of
a tracked file in exactly one row, so a file is its rows in order. Searching it showed what the
engine lacked for code and for structured text generally: identifiers in their naming conventions
(Y1), substrings and suffixes (Y2–Y4), regular expressions (Y5, Y6), and paths into a json value
(P5). Y7 is the loader; Y8–Y10 were found using it — a wide json field, and what an agent pays in
context and turns to navigate through MCP. Delivered whole 2026-11-28 to 2026-11-30, for 0.3.11.

### Y1 — `code` analyzers: identifiers read in any naming convention

✅ **Done** 2026-11-28, in 0.3.11. Found indexing this repository's code: `default`
splits `key_reloader` at the `_` but keeps `KeyReloader` as one term `keyreloader`, so one name in
its conventions — `KeyReloader`, `key_reloader`, `KEY_RELOADER`, and `key reloader` in a comment —
met some of its spellings and not others, and `ShardWriter` found nothing at all where the code
says `shard_writer`. Tantivy has no analyzer for this (`SplitCompoundWords` splits by dictionary,
and a regex tokenizer cannot see `HTTPServer`'s boundary without lookahead). Lucene's
`word_delimiter_graph`, ParadeDB's `source_code` and charabia's camelCase segmenter all do it.

**What landed** (`crates/storage/src/analysis/code.rs`). One tokenizer in two modes, then the
token cap and `LowerCaser`, the split reading the case as written:

- `code` cuts each identifier into its words at `_`, at a lower-case letter or digit followed by a
  capital, and before the last capital of a run followed by lower case: `parseHTTPRequest` is
  `parse http request`, `X509Certificate` is `x509 certificate`, `Ipv4Addr` is `ipv4 addr`.
  Digits stay with their letters (`sha256`, `u64`); a run starting with a digit is a number and
  stays whole (`1_000_000`, `0xFF`). The words take consecutive positions, so a phrase matches
  across conventions, and a query is analysed the same way — `text:KeyReloader` is the phrase.
- `code_ident` keeps each identifier whole with its `_`: `key_reloader` finds `KEY_RELOADER` and
  not `KeyReloader` or the words in a comment.
- `code_stem` is `code` with the English stemmer, for names searched by intent: `reload` finds
  `KeyReloader`.

Anything that is not a letter, digit or `_` separates identifiers, so one family serves every
programming language: `::`, `.`, `->`, `-` (kebab-case), sigils. An identifier and its words cannot
share a column — with no position length in the index, `keyreloader` at the position of `key`
breaks a phrase on one side — so a field searched both ways is two ghosts of one source, which
the API reference shows. Named as a family like `cjk`, chosen over `source_code` for brevity.

**Measured** on this repository's code index (9,725 rows, 377 files), the same searches on
`default` and on the new ghosts: `ShardWriter` 0 → 18 rows, `"hash set"` 0 → 83, `key_reloader` as
an identifier 2 (one of them prose) → 1. Eight tests; the MCP tokenizer rules and the API
reference describe all three.

### Y2 — `trigram` and `default_fold`

✅ **Done** 2026-11-28, in 0.3.11. Filed the same day: two analyzers every search engine
of this kind offers and this one did not.

**What landed.** `TrigramTokenizer` (`storage/src/analysis/trigram.rs`) emits every window of three
Unicode scalar values at consecutive positions, with the byte offsets each covers, and `trigram`
is it followed by the lower-caser, with no length cap; `default_fold` is `default` followed by
`AsciiFoldingFilter`. Both are in `TOKENIZERS` and registered on every index. On the query side a
trigram field is screened apart (`screen_trigram_leaf`): a value shorter than three characters, a
`*` and a range are dropped and noted, and `field:IN [a b]` becomes each value as a quoted
substring, ORed, since tantivy's own set needs one term per value; both prefix rewrites leave a
trigram field alone, so a `*` there reaches the screen. Decided while building it: a trigram field
is not a default field unless `default_fields` names it (`IndexSchema::kept_from_default_search`,
read by the query path and by the listing alike), so adding one does not turn every bare term into
a substring search. The MCP tokenizer rules, the API reference and the CHANGELOG describe both.

**As filed.**

**`trigram`.** Every three-character window of the lowercased text, spaces and punctuation
included, each at the next position. Because the windows of a string overlap and stand at
consecutive positions, a substring is exactly a phrase of its trigrams: `reload` is `rel elo loa
oad`, and that phrase matches only where those six characters stand together — inside
`KeyReloader`, across `fn spawn(`, wherever. So a substring of three characters or more is
found exactly, with no verification step, in any case. Tantivy's `NgramTokenizer` puts every gram
at position 0, which makes a query an unordered bag of grams; this one is written for positions.
Its cost is about one term occurrence per character with positions — several times the text in
postings — so it belongs on a ghost declared where substring search is wanted, never on a field
by default. Precedent: Zoekt and GitHub's code search index trigrams; Elasticsearch has `ngram`.

**`default_fold`.** `default` with diacritics folded and no language: `zupanija` finds `Županija`
in a field that is not in one language — names, mixed text, comments in code. `raw_fold` does this
for whole values; nothing does it by word. Precedent: Lucene's `asciifolding`.

**Not filed: `edge_ngram`.** Prefix grams for type-ahead. `field:pre*` already matches every term
starting with a prefix, from the term dictionary, at no index cost, which is what an edge n-gram
column exists to make cheap elsewhere; its one gain, prefix matches scored as whole terms, has not
been asked for.

**Tests.** A substring found as a phrase inside a word and across punctuation and spaces, and not
found when its characters stand apart; one and two characters, which have no trigram, refused with
a note rather than matching nothing; offsets for highlighting; `default_fold` against `default` and
`raw_fold`.

### Y3 — Ghost functions: a value transformed before it is analysed

✅ **Done** 2026-11-28, in 0.3.11, as filed below, with two additions.

**What landed.** `GhostFn` (`storage/src/ghost_fn.rs`) is the five functions, each one pass over
a value, borrowing it where nothing changes and giving nothing where it has nothing to give (a path
with no directory, a name with no extension); `apply_all` runs a list in order. `Ghost.functions`
is declared as `"fn"`, one name or a list, read back as declared, and hashed only when present, so
every ghost declared before keeps its thumbprint. `Ghost::fed_value` transforms a value, an array
element by element, in `IndexFields::document` (the write and the WAL replay) and in the
array-match probe (`matched.rs`). A change of functions is a conflict in `rebuild_changes` (`409`);
a change of source or condition stays a change for new writes. `validate_ghosts` refuses `reverse`
outside `REVERSIBLE_TOKENIZERS` and exempts a ghost with functions from the same-column-twice
refusal. On a cluster, `ghost_fn` is a schema feature, and a schema with functions is refused while
a node lacks it. The additions: an unknown function is refused with `400` listing the functions,
which needed `PUT /_config` to read its body itself — a body the extractor could not read had been
a plain-text `422`, now `400` with the reason for every schema; and the API reference has a *Ghost
functions* section and the MCP texts say a ghost's `fn` decides the value a query is written in.

**As filed.** A ghost fed its column the source's value as it was. Some columns need the
value changed first — reversed, cut to the part of a path, reduced to the host of a URL — and no
analyzer is the right place: each change would multiply the analyzers (`raw_reverse`,
`raw_fold_reverse`, `code_ident_reverse` …), when it is one change composed with any of them.

**Shape.** A ghost names its functions, applied in order, then its tokenizer analyses the result:

```json
"name_rev":  {"type": "text", "tokenizer": "raw_fold", "ghost": {"source": "name", "fn": "reverse"}},
"path_dir":  {"type": "text", "tokenizer": "raw",      "ghost": {"source": "path", "fn": "dirname"}},
"url_host":  {"type": "text", "tokenizer": "raw_fold", "ghost": {"source": "url",  "fn": "host"}}
```

**The first list**, each one pass over the value, borrowing it where nothing changes:

| Function | Value | For |
|---|---|---|
| `reverse` | The characters in reverse order | Suffix search (Y4) |
| `basename` · `dirname` · `extension` | The last part of a `/` or `\` path, everything before it, the part after its last `.` | File paths: `path_ext:rs`, a directory as one value |
| `host` | The host of a URL, or the domain of an email address, lowercased | Links, senders, indicators: `url_host:example.com` |

Later, when asked for: `regex_extract` and `regex_replace` (a pattern compiled once per schema),
`json_path` (after P5), `registered_domain` (needs the public suffix list).

**Where it runs.** At write only, in the one place a ghost is filled
(`IndexFields::document`, shared by the write and the WAL replay, so a replay indexes as the write
did) and in the array-match probe (`matched.rs`). The functions are parsed into an enum when the
schema is loaded, so a write pays one match and one pass per value; an array is transformed per
element. A query value is written in the function's output — `path_ext:rs` — except under
`reverse`, which Y4 handles so that no caller writes reversed text.

**Rules.** The functions are part of the column, as the tokenizer is: in the thumbprint, reported
by `GET /_config`, and a change refused with `409` on a populated index. `reverse` is accepted only
with an analyzer whose word boundaries read the same in both directions (`raw`, `raw_fold`,
`default`, `default_fold`, `whitespace`, `code_ident`) and refused with the rest — a stemmer or the
`code` split read backwards produces terms that mean nothing. An unknown function is refused with
`400` naming it and listing the known ones. On a cluster, a schema with functions is refused while
any node runs a build that does not know them, as ghosts were.

**Tests.** Each function on its edge cases (a path with no directory, a URL with a port, user
information or none, an address with no `@`); arrays; a replay indexing as the write did; the
`409` on a change; `reverse` refused with `code` and `en_stem`.

### Y4 — Leading wildcards answered from ghosts

✅ **Done** 2026-11-28, in 0.3.11, as filed below, with three additions.

**What landed.** `storage/src/leading_wildcard.rs` is one pass over the query text, after the
shadow names are resolved and before every other rewrite. `rewrite_clauses` (`query.rs`, the
clause rewriter `rewrite_clause_values` now wraps) lets it put a clause on another field.
`field:*suffix` finds a ghost of the field with exactly `fn: reverse` and no `when`, reverses the
suffix with `GhostFn::Reverse` — the function that built the column — takes it through the ghost's
tokenizer as one term, and writes the prefix range the prefix pass would, under the node's
`min_prefix_length`; `field:*infix*` finds a `trigram` ghost with no functions and no `when` and
writes the phrase, three characters or more. Among several ghosts, one under the source's own
tokenizer wins, then the first by name. A clause written on the ghost itself is answered by it. A
clause left as written is noted and recorded in `PreparedQuery.dropped_wildcards`, which the screen
drops without a second word and the ignored-wildcard pass skips. The additions: the discarded-clause
notes are read from the query as it names its fields (`PreparedQuery.named`), so a source that is
not indexed is answered by its ghost rather than reported as unsearchable; a ghost declared on a
populated index, with no column yet, is named as waiting for a rebuild; and a delete by query
leaves the clause to its own screen, which refuses a leading `*` as it refuses a trailing one. The
MCP syntax reference lists `field:*suffix` and `field:*infix*` as operators, with `field:pre*fix`
the unsupported form; the API reference has a *Leading wildcards* section.

**As filed.** `field:*suffix` and `field:*infix*` are dropped today and reported: a leading
wildcard would walk the whole term dictionary. With Y2 and Y3 the index can hold what makes them
cheap, and the query should use it without the caller naming it:

- **`field:*suffix`** is answered as a prefix on a `reverse` ghost of the field with the suffix
  reversed: `name:*Reloader` runs as `name_rev:redaoler*`. Precedent: Solr's
  `ReversedWildcardFilterFactory`, which does the same rewrite.
- **`field:*infix*`** is answered as a phrase on a `trigram` ghost of the field: `name:*load*` runs
  as `name_tri:"load"`. Three characters or more.
- Either one written on the ghost itself means the same thing.
- **With no such ghost**, the clause is still dropped and reported, and the note names the ghost to
  declare — the same shape as the note a query on an unindexed ghost source gets now.

The rewrite is chosen from the schema before the query reaches a shard, so `validate_query` shows
it in `normalized_query`, and the MCP syntax reference moves `field:*suffix` from *not supported*
to *supported where the index declares a ghost for it*.

**Tests.** Each rewrite through the parser and against an index; the analyzer of the ghost applied
to the reversed suffix (`raw_fold` folds it); a source with both ghosts; neither, and the note.

### Y5 — Term regex

✅ **Done** 2026-11-29, in 0.3.11, as filed below.

**What landed.** `storage/src/term_regex.rs`. The parser is built with `allow_regexes()`. Before the
grammar reads the query, a pass finds each `field:/…` value that is not a regex literal — the
closing slash followed by more value, or none — and replaces it with a placeholder word the screen
drops, noting it and asking for quotes; the lenient parse would otherwise run it as a regex plus a
stray term. A facet field's path is left alone. `check_patterns` refuses with `400` a pattern over
1024 characters or one whose automaton `tantivy_fst::Regex` reports too big; an invalid pattern is
left to the parser's own dropped-clause report. The screen drops a regex naming no field, and one on
a `trigram` field, with a note. A delete by query already refused a regex. The MCP syntax reference
lists `field:/regex/` as an operator, and the API reference has a *Term regular expressions*
section.

**As filed.**

📋 **Planned.** `field:/pattern/` over a field's terms. Tantivy's `RegexQuery` runs a regex as an
automaton over the term dictionary; its query parser has it behind `allow_regexes()`, and the
engine leaves it off, so the clause is dropped and reported. What a term regex means depends on
the field's analyzer, and is useful on exactly the fields where a term is a whole thing:

- a `string` field, or `raw` / `raw_fold`: the whole value — `path:/crates\/[a-z]+\/tests\/.*/`;
- `code_ident`: an identifier — `text_ident:/.*_reload(er)?/`;
- any other text field: one analysed term, lowercased — stated in the reference, not hidden.

**Needed with it.** A cap on the pattern (length, and the automaton size the `tantivy-fst` regex
builder already bounds), answered with `400` when exceeded; the trap
[J3](#j3--the-flattening-lane-and-the-reference-that-describes-neither-lane-correctly) records — a
path-shaped value `f:/a/b` read as a regex — resolved by the grammar: a regex literal ends where
the clause ends (a space, `)` or the end of the query), so in `f:/electronics/phones` the closing
slash is followed by more value, the clause is not a regex, and it is reported as today; the regex
clause refused in delete by query, as now (`delete_query.rs`: a regex matches patterns, not
values); the MCP syntax reference and `validate_query`.

**Tests.** A regex on a string field, on `code_ident`, on a stemmed field; an anchored and an
unanchored pattern (a term regex is anchored at both ends, as in Lucene — said in the reference);
the cap; the path-shaped value.

### Y6 — Grep: a regex over stored text

✅ **Done** 2026-11-29, in 0.3.11, as filed below.

**What landed.** `storage/src/grep.rs`: `GrepSpec {field, pattern, case_sensitive}`; `compile` (Rust
`regex`, case-insensitive unless asked, multi-line, 1 MiB program cap, 1024 characters);
`trigram_column` (the field if it is a trigram field, else its trigram ghost with no `fn` and no
`when`, else `400` naming the declaration); `required_literals`, an AND of ORs read off the
`regex-syntax` HIR — literals, small classes multiplied out (case-folded classes are one letter),
repetitions of one or more keeping what their part requires, alternations ORing each branch's best
clause, any OR holding a string under three characters dropped; `candidate_query`, each literal a
phrase of the column's trigrams. `HybridStore::grep_restrict` (`search.rs`) runs in the key phase on
both the page and count paths: candidates = query AND literals, collected per shard, cut at `[search]
grep_max_candidates` (50,000 by default; `QueryPolicy.grep_max_candidates`, `0` = all) with
`partial` set past it, each candidate's id read from the doc store, its row from redb and the pattern
run on the field's text; the query then runs as itself AND `VerifiedDocs` (a const-score doc set per
segment), so pages, sorts, counts and metrics see verified matches only. A pattern with no
three-character literal is refused with `400` when the rest of the query leaves more than the cap on
a shard. The fetch phase adds `_grep` (`grep_lines`: line, text, byte ranges, 20 lines then
`lines_total`) after the array cap. `GrepReport {candidates, verified, partial}` rides `KeyOutcome`,
`SearchKeysReply`, the gather (summed) and the cross-node merges (`merge_report_json`) to the
answer's `grep`. Surfaces: HTTP `grep` body field and inline `grep field:/pattern/` (one token;
`(?-i)` for case), MCP `search_index` `grep` argument and syntax reference, SDK `SearchRequest.grep`;
`search_across_indexes` refuses a grep. The gather refuses a bad pattern or a field with no trigram
column before any shard runs. The code-index skill lists the recipe.

**Measured** 2026-11-29 on the dev node (4 shards, Apple M-series, warm), `limit 0`, no narrowing
query:

| Index | Pattern | Candidates | Matches | Took |
|---|---|---:|---:|---:|
| cameodb (10,167 rows) | `fn\s+\w+_reload\(` | 8 | 1 | 0 ms |
| cameodb | `impl\s+\w+\s+for\s+\w+` | 499 | 115 | 2 ms |
| cameodb | `pub\(crate\)\s+fn\s+\w+` | 724 | 417 | 2 ms |
| clickhouse (496,867 rows, 13.7 M lines) | `std::make_shared<\w+>` | 7,225 | 6,111 | 25 ms |
| clickhouse | `throw\s+Exception\(ErrorCodes::\w+` | 9,248 | 9,037 | 33 ms |
| clickhouse | `class\s+\w+\s*:\s*public\s+IStorage` | 165 | 22 | 2 ms |
| clickhouse | `ReadBufferFromFile\w*\(` | 1,212 | 112 | 5 ms |
| clickhouse | `return\s+nullptr;` | 2,960 | 1,288 | 13 ms |
| clickhouse | `for\s*\(\s*size_t\s+i\s*=\s*0` | 17,845 | 5,220 | 59 ms |

Verification costs about 10–17 µs per candidate (a doc-store id read, a redb row, the regex). The
candidate set is 1.0–1.3× the true count where the literals are distinctive, and up to 11× where
the pattern's only literals are common words (`for`, `size_t`, a class name with a long tail). The
trigram ghost is 59% of a clickhouse shard's index (286 of 484 MB, positions 212 MB of it): about
1.3 GB over the four shards against 901 MB of tracked text.

**As filed.**

📋 **Planned.** What searching code mostly is: `fn\s+\w+_reload\(` across a repository, with the
lines that match. A term regex cannot do it — the pattern spans punctuation and words — and running
a regex over every stored document is a scan. The design every code search engine uses:

1. **Literals.** The regex is parsed with `regex-syntax` (already in the tree, under `regex`), and
   its required literals extracted — the fragments every match must contain, as an AND of ORs
   (`fn`, `_reload(` for the example; `(foo|bar)baz` → (`foo` OR `bar`) AND `baz`).
2. **Candidates.** Each literal of three characters or more is a phrase on the field's `trigram`
   ghost (Y2), combined as the extraction says, and ANDed with the rest of the query. A regex with
   no literal of three characters is refused with `400`, unless the rest of the query narrows it
   below the candidate cap.
3. **Verification.** On each shard, the candidates' stored text is read and the real regex run on
   it — Rust's `regex`, linear in the text, so a pattern cannot blow up. A document whose text
   does not match is dropped before ranking, so `total_hits` counts real matches.
4. **Lines.** A hit carries its matching lines — number, text, and the byte ranges of each match —
   capped per hit, with the cut reported as an array cut is.

**Surface.** A `grep` on the request — field, pattern, case sensitivity (insensitive by default, as
the trigrams are) — and its inline form, on HTTP, MCP `search_index` and the SDK. The field must
have a `trigram` ghost, which the refusal names. A node cap on candidates verified per shard
(`[search] grep_max_candidates`), past which the search answers what it verified and says the
result is partial, as a short page does.

**Measured before the cut,** on this repository's code index and on a large C++ codebase: the
candidate count against the true count for a set of real patterns, the verification cost per
candidate, and the trigram column's size against the stored text.

**Tests.** Literal extraction (alternation, classes, repetition, a pattern with none); a match
across punctuation and line ends; case; the candidate cap; a hit's lines and ranges; a cluster
merge counting only verified hits.

### Y8 — A wide json field listed a part at a time

✅ **Done** 2026-11-28, in 0.3.11. Filed and built the same day, from testing the code
index with a json field holding each TOML table parsed: Cargo manifests key dependencies by crate
name, so the field held more than the 200 paths a schema read lists, in path order — every
`dependencies.*` path, and none of `package.*`, `profile.*` or `workspace.*`. With the listing cut,
`validate_query` rightly claimed nothing, so a misspelled path or sort field there passed unchecked.

**What landed.** `HybridStore::json_paths_under` lists one field's paths under one of its paths —
the path and everything beneath it, from one seek to the first key past it, capped as before —
and a listing cut on a whole field also lists the field's top-level keys (`list_json_keys`, one
seek per key). `GetConfig` carries `paths_under` (serde-defaulted, so a peer that does not send it
asks for the plain read), `GET /api/{index}/_config?paths_under=data.package` answers with that part
in place of every json field's capped listing and names it as `paths_seen_under`, and a cut
listing reports `paths_seen_top`. MCP `describe_index` takes `paths_under`. `validate_query` lists,
for each path a query or sort names in a cut listing, the part under the path itself or its
nearest parent that holds anything, else the field's top-level keys, and checks the path against
it (`FieldInfo::listing_covers`).

**Tests.** Storage: top-level keys of a cut listing, a part listed in full, an exact path, an
escaped key, a part of a key that is no path, a part itself cut. Server: the HTTP read with and
without `paths_under` and its refusal, the parents of a path, a cut listing checked once its part
is listed. **Docs:** `docs/API_REFERENCE.md`, the MCP sorting rule, guidance and `describe_index`
argument, `CHANGELOG.md`.

### Y7 — The code index loader

✅ **Done** 2026-11-29, in 0.3.11, as filed below, with three fixes the large codebase
found.

**What landed.** `tools/code-index/code_index.py` parses C and C++ with tree-sitter; a `.h` is C++
in a repository with C++ sources, else C. Namespaces, classes, structs, unions and `extern "C"`
blocks are containers with an `end` row; a template is the element it declares; a run of
`#include`, `using` and namespace aliases is an imports row whose `uses` names each header; a run
of variables or data members is one row naming them all; `#if` blocks are read through. A function
declared — a prototype, a method in its class — is a `fn` row with `is_declaration`, beside its
definition in a source file, whose qualified name (`StorageMerge::read`) gives it its `owner` and
`symbol`. `TEST` and `TEST_F` rows are tests named by the test and owned by the suite. Two new
fields: `is_declaration`, also on a Rust trait method without a body, and `bases`, a class's base
classes, also Python's superclasses. The index is named after the repository, lowercased —
`cameodb`, `clickhouse` — whether the node holds one repository or many; `--index` names it
outright. The Y2–Y4 ghosts are in the schema (`name_rev`, `name_sub`, `path_rev`,
`path_sub`, `text_sub`); Y5 needs none, and Y6's grep runs on `text_sub`.

The fixes: a file whose first element starts on its first byte keeps that element's row — it gave
way to the file row, losing its `uses`, `name` or `symbol`, in every language, so most `#include`
blocks were missing; a class defined as `Outer::Nested` outside its parent is named and owned as
a method is; an export macro (`class Foundation_API Name : Base`) is blanked before parsing, so the
class parses as one, with its members, rather than as a function.

**Measured** on a large C++ codebase, 98,576 tracked files (1.1 GB, 13.7 million lines, 3.2 million
of them C and C++ in 11,483 files): 496,867 rows loaded in 69 s, the loader peaking at 2.3 GB;
`verify` in 47 s, 91,786 files rebuilt byte for byte, 6,790 binary or above the size limit, 0
failed. The C and C++ files alone parse at 7 MB/s into 327,562 rows, 50 functions left without a
name where a macro opens a namespace or writes what the parser cannot read. The files including one
header and the direct subclasses of one class match grep exactly. Three other C and C++
codebases, 46 MB in all, rebuild byte for byte too.

**As filed.** `tools/code-index`, built with Y1 on 2026-11-28 and so far outside the tree: a
repository's git-tracked files (ignored and untracked files never), one row per element with
`unit_type`, `parent_id`, `seq`, `symbol`, `signature`, `doc`, `calls`, `refs` and `uses`, every
file rebuilt byte for byte by its rows in `seq` order (`verify`), and `sync` reloading only the
files whose content changed. Rust, Python and shell are parsed by tree-sitter; markdown by heading,
TOML by table, anything else by chunk.

**Left:** C and C++ (namespaces and classes as containers, templates, `#include` as imports, a
header's declarations beside a source file's definitions); the Y2–Y6 ghosts in its schema as they
land; the index name — `code` on a node inside a repository, the repository's name on a node
holding many; and a check against a large C++ codebase, millions of lines, for row counts, load
time and `verify`.

### Y9 — MCP search answers shaped for the agent reading them

✅ **Done** 2026-11-29, in 0.3.11, `b2760dc`. Filed from agents navigating the code
index: an answer carried every field name on every hit, a sixteen-digit score and the engine's
own timings, and `describe_index` repeated five flags on every field and the same operator caveats
under each type. Agents paid for both in context.

- **Search answers as a table.** With `fields`, `search_index` and `search_across_indexes` answer
  `columns` (the fields in the order asked, then any metadata a hit carries) and `rows`, one array
  per hit; a federated answer projected on every index leads with `_index_source`. `stats`,
  `took_ms` and `hits_returned` are left off; `_score` comes back only when named, to three
  significant digits; `_grep` lines as `[line, text]`. `total_hits`, `limit`, `offset`, `errors`,
  `grep` and `_warning` stay. The HTTP API is unchanged.
- **`describe_index` states each flag's default once.** Flags are written only where they differ
  from `field_defaults`; `query_hints` is `types` (the forms each type takes) and `caveats` (once per
  form); `fields` describes some fields only.
- **Checked against 0.3.10.** Both builds answered the same seeded index: every field's flags
  rebuilt from `field_defaults` matched, the hints and tokenizer rules kept their meaning, and hit
  values were identical; only the engine bookkeeping was gone by design.

### Y10 — Several searches in one call, and the head of each long string

✅ **Done** 2026-11-29, in 0.3.11, `87fa845`, with the `queries` schema trimmed in
`84810c1`. Filed from a two-agent comparison on a 13.7-million-line repository: the agent using the
index spent 37 turns where a shell agent spent 22, one MCP call per question and a separate file
read per element found, each round trip re-reading its whole context.

- **`queries` on `search_index`:** a query string, an object with its own `query` and arguments, or
  a list of up to 20; entries fall back to the call's arguments; a list answers as `results` in
  order, each with its `query` first and a failing search carrying `error` in its place. Every entry
  is checked before any runs; the searches run concurrently, share one answer's byte allowance and
  count against the rate limit as that many. An entry's schema reuses the call's argument shapes
  without their prose: the property fell from 4,156 characters to 1,908.
- **`chars N`** keeps the first N characters of every string in a hit at any depth, `id` and `_`
  metadata whole, the cut strings named in `_truncated_strings` with their length; off by default,
  applied by the answering node after a grep read the whole text. HTTP search and both MCP search
  tools take it; the streamed search refuses it.
- **Measured.** With both, the index agent's run fell to 8–12 turns against the shell agent's 9–12
  on the same task, reading 6.4 KB of skill rather than 11.2 KB.

## Phases 1–9 — Foundations through advanced architecture ✅ Done

**Phase 1**: Storage Durability & WAL Recovery ✅ Done
- Added Sequence ID to Schema for WAL tracking
- Implemented WAL Replay with get_last_indexed_seq/recover_index
- Integrated automatic recovery during index open
- Shortened critical section with optimized serialization

**Phase 2**: Shadow Field Replacement ✅ Done  
- Replaced shadow field scanning with O(1) HashSet lookup
- Implemented shadow field replacement logic
- Optimized move semantics for performance
- Fixed shadow field behavior in document reconstruction

**Phase 3**: Index Warmup & Recovery ✅ Done
- Added automatic index warmup on startup
- Implemented recovery procedures for index consistency
- Enhanced index management with proper error handling

**Phase 4**: Basic Actor System ✅ Done
- Built Kameo-based actor system for shard management
- Implemented MicroshardActor with message handling
- Added StorageCommand enum for thread-safe operations
- Created writer thread pattern for isolation

**Phase 5**: Cluster Coordination ✅ Done
- Implemented distributed cluster coordination with DHT
- Added consistent hashing ring for node distribution
- Created ClusterCoordinator for swarm management
- Integrated peer discovery and metadata exchange

**Phase 6**: Storage Performance Optimizations ✅ Done
- Optimized I/O patterns with batch WAL recovery
- Implemented granular thread pool architecture
- Added writer thread write coalescing
- Enhanced ACID-compliant commit optimization
- Configured Redb cache sizes (64MB read, 32MB write)
- Verified bulk memory budget scaling with comprehensive tests

**Phase 7**: Code Review Issues & Critical Fixes ✅ Done
- Fixed read runtime resource leak with Drop trait implementation
- Prevented writer thread starvation with bounded drain limit (max 64 commands)
- Corrected batch coalescing math using integer arithmetic with remainder distribution
- All critical bugs and resource leaks resolved

**Phase 8**: RouterActor & Architecture Enhancements ✅ Done
- Implemented worker pool pattern bypassing actor mailbox for hot-path operations
- Added lock-free intelligent caching (schema cache, fingerprint index, routing ring)
- Delegated routing decisions to ClusterCoordinator
- Optimized scatter-gather with streaming search

**Phase 9**: Advanced Architecture Optimizations ✅ Done
- Parallel schema evolution: staged Rayon validation followed by sequential evolution with concurrent persistence (50‑70% faster on multi-shard clusters).
- Remote connection pooling: shared `RemotePeerPool` with channel-aware caching, automatic invalidation on `PeerLost`, and full integration across RouterActor, NodeOrchestrator bulk forwarding, and ClusterCoordinator remotes.

*Note: Phases 1-9 are fully completed with all optimizations implemented and tested.*

## Phase 10 — Field Projection for Search Responses ✅ Done

**Implementation Summary:**
- **HTTP Layer**: Extended `SearchPayload` with `fields: Option<Vec<String>>` and implemented `parse_query_keywords()` to extract `limit` and `return` keywords from query strings. Both `search_handler` and `search_stream_handler` now support field projection.
- **Routing Layer**: Updated `ClientOp::Search` and `ClientOp::Stream` to carry `fields` parameter through all routing paths (local, remote, broadcast, streaming).
- **Execution Layer**: Created `apply_field_projection()` helper that filters JSON documents while preserving metadata fields (those starting with `_`). Integrated into both `engine_search()` and `orch_search()` methods.

**Query Syntax**: `<tantivy_query> [limit <n>] [return <field1,field2,...>]`  
**Example**: `title:rust return title,author,year` returns only those three fields plus metadata.

## Phase 11 — Read/Write Workflow Hot-Path Optimizations ✅ Done

**Implementation Summary:**
1. **Remove Tantivy ID roundtrip in search hits** ✅ — Direct extraction of stored `id` field values from Tantivy search results, eliminating per-hit JSON parse overhead.
2. **Tighten duplicate work inside `apply_batch()`** ✅ — Reuse schema and prepared document state; eliminate repeated shadow filtering and re-serialization.
3. **Enforce configured shard and remote concurrency limits** ✅ — Bounded concurrency in scatter-gather paths.
4. **Reduce worker-pool coordination contention** ✅ — Lower-contention queue design for hot-path workers.
5. **Improve early-termination and result-merge behavior** ✅ — Bounded top-K merging with score-aware pruning.
6. **Implement true end-to-end search streaming** ✅ — Incremental NDJSON streaming with backpressure-aware fan-in.
7. **Implement incremental write-stream ingestion** ✅ — Incremental NDJSON decoding with bounded ingestion.

## Phase 11.5 — Jemalloc Memory Management ✅ Done

**Implementation Summary:**
- **Jemalloc integration**: Integrated `tikv-jemallocator` and `tikv-jemalloc-sys` (with `stats` feature) on Linux targets for production memory management.
- **Admin HTTP endpoints**: Added `GET /_admin/memory` (stats) and `POST /_admin/memory/purge` (manual purge with optional `force` flag).
- **Admin CLI commands**: Added `admin memory stats` and `admin memory purge [--force]` to the interactive CLI and command-line client.
- **Typed response structs**: `AdminMemoryReport`, `ProcessMemoryStats`, `JemallocStats` with platform-aware field omission (null fields excluded from JSON).
- **Cross-platform stats**: Linux uses `/proc/self/status`, macOS uses `proc_pidinfo` syscall, Windows uses `wmic process` — all providing RSS, VSZ, and thread count.
- **Jemalloc purge**: Decay-based purge (respects `dirty_decay_ms`) and aggressive purge (bypasses timers). Returns `process` (before) and `process_after_purge` snapshots plus `purge_result`.
- **Systemd service tuning**: `cameodb.service` ships with production `MALLOC_CONF`: `background_thread:true,percpu_arena:percpu,oversize_threshold:0,dirty_decay_ms:2000,muzzy_decay_ms:0`.

**Default `MALLOC_CONF` rationale:**
- `dirty_decay_ms:2000` — balances throughput for 8-32 parallel writers while keeping memory pressure reasonable. Override via `systemctl edit cameodb` if RSS becomes a concern.

## Phase 12 — MCP Server Integration for AI Agents

◐ **Partial** — steps 1–6 and completion-track items 1–4 are here; what remains is in
[ROADMAP.md, section A](../ROADMAP.md#a-phase-12--mcp-server-integration--partial).

### The phase as scoped

**Objective**: Implement a Model Context Protocol (MCP) server within CameoDB to expose search capabilities as tools for AI agents, enabling efficient context retrieval from indexed datasets.

**Architecture Goals:**
- Single CameoDB binary with MCP exposed through the existing HTTP server
- HTTP/SSE network transport using a shared-port model
- New `crates/mcp` package defines its own `axum::Router` but does not start a separate server
- Main `server` crate nests the MCP router into the existing application router and shares the same `AppState`
- Expose search and metadata capabilities as MCP tools while reusing the stable search path
- Support both local and cluster-wide operations through existing `RouterActor` and `ClusterCoordinator`
- Enable session-aware JSON-RPC message handling and streaming results for large datasets

**Implementation Steps:**

1. **Workspace & Dependencies** ✅ Done
   - Create `crates/mcp` package and add it to the workspace `Cargo.toml`
   - Add required dependencies to `crates/mcp/Cargo.toml`: `axum`, `axum-extra`, `tokio`, `serde`, `serde_json`, and an MCP/JSON-RPC Rust SDK
   - Add the new `cameodb_mcp` crate as a dependency of the main `server` crate
   - Keep MCP transport inside the existing application runtime; do not start a second HTTP server

2. **MCP Router & Transport Layer** ✅ Done
   - Create `crates/mcp/src/server.rs` with a function returning `Router<AppState>`
   - Implement `GET /sse` to establish SSE transport and register client sessions
   - Implement `POST /messages` to receive JSON-RPC messages, map them to sessions, and route them to MCP handlers
   - Mount the MCP router from `crates/server/src/http_server.rs` using `.nest()` on the existing Axum app
   - Reuse the main shared `AppState` so MCP handlers can call the same routing and cluster services as HTTP APIs

3. **MCP Protocol Session Handling** ✅ Done
   - Implement MCP session registry and connection lifecycle management
   - Support initialize, ping, capabilities negotiation, tools listing, and tools invocation over JSON-RPC
   - Correct notification handling (notifications/initialized, notifications/cancelled return no response per JSON-RPC spec)
   - Define transport-safe error mapping from CameoDB failures into MCP error responses
   - Add bounded session cleanup, heartbeat handling, and backpressure-aware streaming behavior

4. **Core MCP Tools** ✅ Done (MCP naming convention: verb-first snake_case, with title/annotations)
   - **`search_index`**: Execute full-text search on a single index
     - Parameters: `index`, `query`, `limit`, `fields` (optional projection)
     - Returns: JSON array of matching documents with scores
     - Tool description includes full Tantivy query syntax quick reference and field-type operator matrix
   - **`search_across_indexes`**: Federated search across multiple indexes
     - Parameters: `indexes[]`, `query`, `limit`
     - Returns: Combined results with `_index_source` metadata and per-index field projection
   - **`describe_index`**: Retrieve schema and statistics for a single index
     - Parameters: `index`
     - Returns: Complete field definitions, types, document count, size
   - **`validate_query`**: Field-type-aware CameoDB query syntax validation, unknown field detection, structural checks (quotes/parens), fuzzy "did you mean" suggestions, and full syntax reference with agent pro tips
   - **`get_catalog_stats`**: Document, field and byte totals across the catalogue; one index's statistics come from `describe_index`
   - **`list_indexes`**: Enumerate all available indexes with schemas
     - Parameters: none
     - Returns: All index schemas with metadata (leverages existing `/_indexes` endpoint)
   - **MCP README** (`crates/mcp/README.md`): Full query syntax reference with operator examples and field-type compatibility table

5. **Advanced MCP Features** ✅ Done
   - **Field Projection**: Auto-suggest relevant fields based on partial input
   - All tools include `title`, property `description`s, and `annotations` (`readOnlyHint`, `openWorldHint`) per MCP draft spec
   - **Streaming Support**: 📋 Planned — Large result sets via MCP streaming protocol
   - **Semantic Routing**: 📋 Planned — Auto-select best index(es) for query intent

6. **MCP Resource Providers** ✅ Done
   - Expose indexes as MCP resources for exploration
   - Provide schema documentation as resources
   - Enable agents to discover available datasets dynamically

7. **Security & Access Control** ➡️ Moved to Phase 14
   - Authentication, authorization, TLS, and hardening are tracked as a dedicated
     security project — see [Phase 14](#phase-14--security-hardening).
   - MCP-specific security (rate limiting, query complexity, audit logging) is
     covered under Phase 14 Stage C once the core auth layer exists.

**Expected Benefits:**
- Enable AI agents to query structured/unstructured data efficiently
- Provide grounded context for LLM responses from real datasets
- Support RAG (Retrieval-Augmented Generation) workflows
- Unlock new use cases: semantic search, knowledge retrieval, fact-checking
- Position CameoDB as AI-native search infrastructure

**Success Metrics:**
- MCP server responds to all standard tool calls correctly
- Search latency < 100ms for typical agent queries
- Support concurrent agent sessions without degradation
- Compatible with major MCP clients (Claude Desktop, custom agents)

### The completion track — items 1–4 ✅ Done

Ordered by cost on 2026-08-15. Two of the four turned out to be engine work surfaced by the
MCP tools rather than MCP work: what an agent could see was a broken endpoint and a validator
that validates nothing, and in both cases the cause sat under the tool.

1. ~~**`PATCH /api/{index}/_schema` does not work.**~~ ✅ Landed 2026-08-15, and it was three
   defects rather than the one recorded here, each hiding the next. **(a)** The endpoint answered
   `500` for every index that had ever been written to. The cause was not `CreateConfig` as such:
   persisting *any* schema against a live index stranded its writer, because
   `store_schema_and_cache` evicts the field cache while `get_or_create_index`'s fast path
   requires the writer *and* the fields, so a live index fell through to the slow path and opened
   a second `IndexWriter` against a lockfile the first still held. `apply_write`, `apply_batch`
   and `invalidate_schema_cache` all armed the same trap; it was reachable with no HTTP involved
   at all. Fixed where it belongs — a cached writer with no cached fields now rebuilds the field
   handles from its own index, which is also what keeps the pair in step by construction.
   **(b)** The handler round-tripped the schema through the `GetConfig` response, and that shape
   carries only `fields` and `description`, so serde defaults silently reset `routing_field_name`
   to `id` — changing which shard a document routes to — along with `version`, `fingerprint`,
   `created_at` and `updated_at`. The round trip is gone: `ClientOp::UpdateSchema` edits the
   stored struct in place. **(c)** The interesting one, and the place this item's own premise was
   half wrong in both directions. A Tantivy schema is fixed at `Index::create_in_dir` from the
   fields that are `indexed` at that moment, so a field first seen in a later document has no
   column and setting its flag does not make it searchable *now*.
   **But the stored schema is a declaration, and the index is rebuilt from it** —
   `delete_index_data(delete_schema = false)` then re-ingest, which is a path that already
   exists and works (asserted end to end in `schema_promotion_test.rs`). Marking the field is
   therefore the *first step* of making it searchable, and a first attempt at this item refused
   it with `409`, which blocked the only route there. Corrected 2026-08-15: the edit is applied
   and the field reported under `pending_reindex_fields` with a note saying what completes it.
   Nothing is silently wrong in between — a query naming the field reports the clause as
   discarded and the MCP layer refuses the search outright.
   One more thing that first attempt got wrong: it required every shard to accept the edit.
   Shards normally agree, and both schema-creation paths ensure it — a declared schema is fanned
   out to every shard, and an inferred one is sampled from up to 200 documents and persisted
   everywhere before the first write lands. The exception is semi-structured input written a
   document at a time, where a field only some documents carry reaches only some shards; there
   the divergence is legitimate, since those shards genuinely cannot answer a query on it. A
   single shard's "unknown" was refusing edits the other shards could apply. A name is now refused only when *every*
   shard says it is unknown, planned across all shards before any of them writes.
   Eight engine tests and five against a real node process.
2. ~~**`validate_query` cannot actually validate a query.**~~ ✅ Landed 2026-08-15.
   `HybridStore::validate_query` parses against an index without searching it, and the tool
   reports what it found. The engine work was the point: resolving a field name needs a built
   Tantivy index, so nothing above the storage layer could answer the question. It parses through
   the *same* path a search takes — one `prepare_query_parser` now builds the normalization and
   the default field set for the search path, the count-only path and validation, which had been
   three copies of the same twenty lines. A validator that parsed differently from the search
   would be worse than none.
   Syntax errors and unmatched clauses are reported separately, because they are fixed
   differently: `parses` plus `syntax_errors` with the parser's own message and position, against
   `discarded_clauses` for what parses and can never match. `normalized_query` is returned too —
   a query is rewritten before it runs and that rewrite is where a surprising result usually comes
   from. `parses` is `null`, never `true`, when the index could not be checked, so an unchecked
   query cannot read as a passing one.
   The gap it closes, measured rather than asserted: `title:`, `title:[2020 TO`,
   `year:{2020 TO 2021` and `AND title:rust` all balance their quotes and parentheses — so the
   old structural check passed every one — and none of them parse. A test asserts each one's
   balance before asserting it fails, so the reason the case is there stays visible. Another
   asserts that what validation calls discarded is exactly what a search discards, which is the
   property that makes checking first worth a round trip. Seven engine tests
   (`crates/storage/tests/query_validation_test.rs`), four over MCP against a real node
   (`crates/server/tests/mcp_discarded_clauses.rs`).
   **Not done, deliberately:** the tool still returns the static syntax reference. Moving that to
   `instructions` and a `cameodb://syntax` resource is a change to the tool's contract rather than
   a fix to it, and the tool's own description currently tells agents to call it with no arguments
   for exactly that text — so it belongs with [A2, the documentation
   pass](#a2--the-documentation-pass), where the description, the instructions and the README
   change together
3. ~~**One structured description of an index, built once.**~~ ✅ Landed 2026-08-15. The engine
   produces one per-index shape and `GET /_indexes`, `GET /_cluster/_indexes` and
   `GET /api/{index}/_config` all return it; the bundled client, the MCP tools and the HTTP
   listing render it rather than each composing their own. Identity is `name` everywhere and
   `fields` is an ordered array whose entries all carry the same keys — the survey that preceded
   this found **seven** properties spelled differently across the callers (`field` against a map
   key, `type` against `field_type`, `shadow` against `is_shadow`, `hint` against `query_hint`,
   and three flags that were present, absent or only-when-true depending on who emitted them).
   **The round trips are gone**, which was the larger cost: `cameodb list indexes` was `1 + N`
   *sequential* requests and `list index <name>` was 2; the REPL was `1 + 2N`, because its
   completion cache re-fetched every schema the command it had just run had already read. All
   are one request now, as is MCP `list_indexes`, which was `1 + N`. MCP's listing still projects
   down to the lean catalogue entry — that was a deliberate context decision and it now costs
   nothing, since the data already arrives.
   **The server disagreed with itself, which the item did not record.** `GET /_cluster/_indexes`
   dropped `memory_*` and `warm_shards` from its rollup while keeping them one level down in
   `nodes[]`, so one response described an index two ways; the merge went through a private
   struct that lacked the fields. Sizes were summed as *already-rounded megabytes* across nodes,
   losing up to a megabyte per node — they are bytes now, rounded once at display. Two live bugs
   turned up too: `cameodb://indexes/{index}/schema` answered `null` for every index, reading a
   key `describe_index` had already removed; and `_seq` was filtered from some field lists and
   not others, so one `validate_query` response reported two different field counts.
   **`searchable` is the fact that made this worth doing in the engine.** `indexed` is what the
   schema declares; `searchable` is whether the built index has a column. They differ exactly for
   the field item 1 reports as `pending_reindex`, and nothing above the engine can see the
   difference — the MCP tools had been calling such a field queryable, so an agent querying it got
   silence. `is_queryable()` was `indexed || is_shadow`; it is `searchable || is_shadow` now, the
   shadow half kept because a shadow field names the identifier, which is answered from redb
   rather than the search index.
   Carried forward as
   [A4](#a4--what-a-schema-listing-says-about-id-for-projection-and-for-sorting) and closed there
   on 2026-08-31, the other way round: `id` stays offered, because `id:VALUE` still answers on such
   an index and withdrawing it would make `validate_query` call the working form unknown. The
   projection was made to work instead, and the `id` entry carries `returned_as` naming the field
   the hits use in its place.

4. ~~**Paging: `offset` on a search.**~~ ✅ Landed 2026-08-15. `offset` on both HTTP search routes,
   both MCP tools, the SDK, a `--offset` flag and the query grammar (`limit 10 offset 20`) — the
   last of those because the client and the REPL express a search *entirely* through that grammar,
   so a paging option that existed only as a JSON field was one they could not reach.
   **The skip is applied once, after the merge, and `and_offset` is not used.** Tantivy's own is
   the right tool for one segment and the wrong one for a scatter-gather: every hit on a page may
   come from a single source, so a source that skipped `offset` of *its own* hits drops rows that
   belong on the page. Each source is asked for `offset + limit` from the front instead. This was
   not a theoretical hazard — the federated tool shipped doing exactly that, applying the offset
   per index *and* again at the merge, so page 2 was page 3 of an order built from the wrong
   candidates. `crates/server/tests/mcp_federated.rs` now fixes it in place with an interleaved
   fixture, where a per-index skip returns different *documents* rather than a different order.
   **Both decisions the item named were made, and the second was got wrong first.** The HTTP API
   did get it at the same time — but the bound went only on the MCP tools, and that route had
   never bounded `limit` either, so `{"limit": 10, "offset": 500000000}` was a request that reads
   as ten documents and hands the node an allocation the caller sizes (Tantivy's collector
   allocates `2 × limit` up front, before matching anything). `SearchWindow::checked` is now the
   one rule, applied by every surface, over `offset + limit` — and counting the node's default
   limit when none is given, which an earlier check read as zero.
   **The third note — "restrict paging to FAST-field sorts or say so where an agent will read
   it" — was answered by removing the approximation where it can be removed and reporting it where
   it cannot.** A text field declared `fast` now builds the string fast column, so its sort is a
   true lexicographic order over every match and pages through correctly. Without one, the
   response carries `_approximate_sort` and a `_warning` saying the order is over a sample and
   does not page — in the response, not the node's log, which is where the first attempt put it.
   `sortable` joins `searchable` on every field description for the same reason `searchable`
   exists: `fast` is a declaration, and only the engine knows whether the column was built.
   **Still open:** a text field cannot be made `sortable` after its index holds data — the column
   is written at index time and `PATCH /_schema` edits `indexed` only. That is
   [D1, reindex](../ROADMAP.md#d1--reindex), and the gap is reported rather than hidden.

## Phase 13 — Thread-Per-Core & Memory Operations

◐ **Partial** — Stages 1, 2a–2e and 2f.1 are here; Stages 2f.2 and 2f.3 are in
[ROADMAP.md, section B](../ROADMAP.md#b-phase-13--stage-2f--partial).

**Objective**: Eliminate cross-core wakeups and cache thrashing on the write hot path, improve memory observability, and extract admin code into maintainable modules. Each stage is linear, flag-gated, and independently testable.

### Current Architecture Analysis

**Existing Threading Model:**
- **Tokio Async Runtimes (2 separate)**:
  - Main runtime: HTTP server (axum), kameo actors, orchestrator workers
  - Dedicated read runtime: `multi_thread` builder, threads named `cameodb-read`, threads = `config.search_threads` or `max(2, cpu_cores / 2)`

- **Orchestrator Worker Pool** (async, mailbox-bypass):
  - One `mpsc::channel::<OrchestratorJob>` per worker (not shared)
  - `worker_count = max(1, min(local_shards * 2, cpu_cores * 2))`
  - Dispatch is round-robin via `OrchestratorWorkerTx::try_send` (atomic counter, fall-through on Full)
  - Workers are tokio tasks on the main runtime — NOT pinned

- **Per-Shard Dedicated Writer Thread** (sync OS thread):
  - One OS thread per shard, named `writer-shard-<uuid>`
  - Receives `StorageCommand` over bounded `mpsc::channel` (capacity = 1024)
  - Implements write coalescing: blocks on first command, then `try_recv` drains up to 256 more
  - Strictly serializes writes per shard (required by redb single-writer semantics)

**Current Hot-Path Trace (Write):**
```
HTTP req on axum tokio worker (any core)
  → AppState::router.route_and_handle(op, ...)
  → OrchestratorWorkerTx::try_send (round-robin)      [atomic fetch_add]
  → Orchestrator worker tokio task on main rt (any core, may migrate)
  → engine.execute(op) → engine_write(...)
  → MicroshardActor.handle_write_via_channel
  → writer-shard-<uuid> OS thread (pinned in Stage 1)
  → reply via oneshot back across all the layers
```

### Stage 1 — Writer Thread Core Pinning ✅ Done

- Added `core_affinity = "0.8"` dependency to `crates/server/Cargo.toml`
- Added `writer_core_affinity: bool` to `NodeConfig`, `StorageConfig`, and `MicroshardActor`
- When enabled, each shard's writer thread pins to `core_ids[xxh3_64(shard_uuid_bytes) % num_cores]`
- Configurable via `[storage].writer_core_affinity` in `cameodb.toml` (default: true)

---

### Stage 2a — Shard-Affine Worker Dispatch ✅ Done

**Risk:** Low | **LOC:** ~80 | **Prerequisite:** None

**Goal:** Replace round-robin dispatch with shard-affine routing so that operations targeting the same shard always land on the same worker, reducing cross-core wakeups when writer pinning is enabled.

**Implementation:**
- Add `affinity_shard: Option<Uuid>` to `OrchestratorJob::Execute`
- Add `try_send_affine(&self, job, shard_id: Option<Uuid>)` to `OrchestratorWorkerTx`
  - When `shard_id` is `Some`, route to `workers[ordinal(shard_id) % worker_count]`
  - Fall through to neighboring workers on `Full` (preserve throughput)
  - When `shard_id` is `None` (broadcast/scatter), fall back to round-robin
- In `handle_client_op`, extract routing key from `ClientOp::Write` before dispatch
- Engine fast path: `engine_write` skips redundant `route_write` ring lookup when `affinity_shard` is `Some`
- Flag-gated via `shard_affine_dispatch` config, default `false` preserves round-robin behavior

**Expected Impact:**
- Eliminates 1 cross-core wakeup per write when writer pinning is enabled
- Cache locality: `Arc<HybridStore>`, `routing_ring`, `schema_cache` stay hot on same worker
- Zero impact on broadcast/scatter operations (round-robin fallback)

---

### Stage 2b — Extract Admin Memory Module ✅ Done

**Risk:** Low | **LOC:** ~200 (mostly move) | **Prerequisite:** None (independent of 2a)

**Goal:** Move memory-related types and functions out of the 6700-line `node_orchestrator.rs` into a dedicated module for maintainability and testability.

**Implementation:**
- Create `crates/server/src/admin/memory.rs` (new module)
- Move into it:
  - `ProcessMemoryStats`, `JemallocStats`, `AdminMemoryReport` structs
  - `read_process_memory_stats()` (all platform variants)
  - `read_jemalloc_stats()`, `call_memory_purge()`
  - `PurgeAdminMemory` message struct
- Add `pub mod admin;` to `main.rs` and `use` imports in `node_orchestrator.rs`
- No behavioral changes — pure refactoring

---

### Stage 2c — Per-Index Memory Stats ✅ Done

**Risk:** Low | **LOC:** ~5 | **Prerequisite:** Stage 2b

**Goal:** Add per-index memory visibility in the `/_indexes` response.

**2c.1 — Auto-Purge Timer:** ⏭️ Skipped
- Jemalloc's built-in `dirty_decay_ms` auto-release is working stably; no additional timer needed.

**2c.2 — Per-Index Memory in `/_indexes`:** ✅ Done
- Added `memory_mb` field to each index in the `list_indexes` response
- Derived from `redb_bytes + tantivy_bytes` per index (always present, not gated by `include_data_size`)
- Helps operators identify bloated indexes without hitting `/_admin/memory`

---

### Stage 2d — Co-Locate Writer Pinning with Worker Placement ✅ Done

**Risk:** Low | **LOC:** ~15 | **Prerequisite:** Stage 2a

**Goal:** Ensure the writer thread for shard X lands on the same core as the worker that handles shard X's operations.

**Implementation (delivered):**
- In `NodeOrchestrator::spawn_worker_pool`, when `shard_affine_dispatch && writer_core_affinity` are both enabled, force `worker_count = cpu_cores`.
- Worker and writer both derive from the shard's dense ordinal, so for any shard S the worker handling S dispatches into the writer pinned on the matching core.
- Tokio worker tasks aren't OS-pinned, but the scheduler keeps frequently-running tasks near their last core under sustained load — co-locating dispatch with the writer thread maximizes that locality.
- Behind a config gate: default behavior (either flag off) preserves the existing `min(local_shards * 2, cpu_cores * 2)` worker sizing.

**Superseded (2026-08-08):** originally hashed — `xxh3(shard_id) % worker_count` against
`xxh3(shard_id) % num_cores`. Both sides agreed, but the hash domain is the shard set, which
is smaller than the core count, so it collided: measured with the shipped defaults (4 shards,
8 cores), 40 affine writes reached 3 of 8 workers and two shards' writers shared a core.
Replaced by `ShardPlacement`, which assigns a dense ordinal per shard. Same guarantee, no
collisions — the same run now reaches 4 of 4 possible workers, one writer per core.

---

### Stage 2e — Per-Worker Single-Thread Runtimes ✅ Done

**Risk:** Medium | **LOC:** ~70 | **Prerequisite:** Stages 2a + 2d

**Goal:** Convert workers from `tokio::spawn` on main runtime to dedicated `current_thread` runtimes pinned per core — completing the thread-per-core model for the write hot path.

**Implementation (delivered):**
- Extracted worker body into `orchestrator_worker_loop` helper (one body, two spawn paths).
- New config flag `[storage].worker_core_affinity` (default: `false`). Requires `shard_affine_dispatch` AND `writer_core_affinity` to take effect; otherwise silently no-op.
- When all three flags are on, `spawn_worker_pool`:
  - Sizes `worker_count = num_cores` (inherited from Stage 2d alignment).
  - Spawns each worker as a dedicated `std::thread::Builder` thread named `orch-worker-N`.
  - Pins the OS thread to `CoreLayout::core_for(worker_id)` via `core_affinity::set_for_current`.
  - Runs an isolated `tokio::runtime::Builder::new_current_thread()` runtime with `max_blocking_threads(4)` (kept tiny because search delegates to the shared `read_runtime` and writes go through the pinned writer thread).
  - Falls back gracefully on macOS / when pinning fails (logged, runs unpinned on a dedicated thread).
- `NodeOrchestrator.worker_threads: Vec<std::thread::JoinHandle<()>>` stores handles; `shutdown_worker_pool` sends shutdown messages then joins them via `spawn_blocking`.

**Why minimal:**
- No new `[runtime]` config section — just one boolean. A `CoreLayout` now exists, but only as the single source of which cores this process may use (`get_core_ids()` reconciled with `available_parallelism()`, so a cgroup CPU quota cannot make worker sizing and pin targets count different cores). Splitting it into reserved / per-shard / read-pool sets is still deferred — that is Stage 2f.2's work.
- No changes to `OrchestratorJob`, `OrchestratorWorkerTx`, `OrchestratorEngine`, `RouterActor`, `MicroshardActor`, or `engine.execute()` body — they work identically across both runtimes.
- The shared `read_runtime` continues handling all heavy I/O, preserving search throughput.

**Wakeup math:**
- Default mode: router-task → mpsc → worker-task → channel → writer-thread (cross-core wakeup if worker scheduled away from writer's pinned core).
- Pinned mode: router-task → mpsc cross-runtime → worker-thread (pinned core C) → channel → writer-thread (pinned core C) — second hop becomes a same-core mpsc push (no wakeup syscall). Cache locality wins for schema cache, routing ring, and shard map.

**Edge cases handled:**
1. Broadcast/scatter — `affinity_shard = None`, falls through to round-robin send across pinned workers.
2. Dynamic shard creation — workers already cover all cores; the new shard takes the next ordinal, which determines its worker.
3. `current_thread` runtime — fine because the worker only awaits channels and delegates blocking work elsewhere.
4. Shutdown — JoinHandles ensure runtimes drop before the orchestrator returns.

---

### Pinning, verified against `/proc` ✅ Done

Shard placement was reworked 2026-08-08: dense ordinals replace `xxh3(shard_id) % n` on both
the dispatch and the writer-pinning sides, and a single `CoreLayout` reconciles
`get_core_ids()` with `available_parallelism()`. `/_admin/workers` reports the pin *outcome*
per worker and per shard, not the request.

**Verified on Linux (aarch64 container, 8 cores) 2026-08-08: 8/8 workers pinned to their
target cores and all four writer threads to cores 0–3, confirmed independently against
`Cpus_allowed_list` in `/proc/<pid>/task/*/status` — one CPU per worker thread, one per
writer, no collisions.** Pinning is a no-op on macOS, so it must be validated on Linux; the
whole suite passes there too.

That the placement is correct is not an argument that it pays: Stages 2d and 2e cost
throughput rather than gaining it, twice measured, and both flags stay `false`. See
[The affinity flags, measured](#the-affinity-flags-measured) and
[Worker concurrency, measured](#worker-concurrency-measured).

### Worker and dispatch observability, for Stage 2a ✅ Done

**Implementation Summary:**
- **Per-worker atomic counters**: Added `WorkerCounters` struct with `queue_depth` (AtomicUsize) and `jobs_completed` (AtomicU64) to track per-worker queue state and throughput.
- **Dispatch-level counters**: Added `DispatchCounters` struct tracking `affine_sends`, `affine_full_fallbacks`, `round_robin_sends`, and `actor_mailbox_fallbacks` (all AtomicU64) to measure dispatch behavior.
- **Counter wiring**: Integrated counters into `OrchestratorWorkerTx::try_send` and `try_send_affine` to increment on send, and into `orchestrator_worker_loop` to decrement queue depth and increment jobs completed on receive.
- **Snapshot API**: Added `OrchestratorWorkerTx::snapshot()` method to generate `WorkerPoolReport` with per-worker stats (id, core_id, queue_depth, queue_capacity, jobs_completed) and dispatch metrics.
- **RouterActor integration**: Added `RouterActor::admin_worker_stats()` method to expose worker pool stats via direct method call (no kameo message routing needed for this admin endpoint).
- **HTTP endpoint**: Added `GET /_admin/workers` route and handler in `http_server.rs` returning JSON `WorkerPoolReport`.
- **Client SDK**: Added `admin_worker_stats()` method in `crates/client/src/sdk.rs` with corresponding response structs (`AdminWorkersResponse`, `WorkerStatsResponse`, `DispatchStatsResponse`).
- **CLI integration**: Added `AdminCommand::Workers` variant and dispatch handling in both command-line and interactive REPL modes, with tab-completion support and help text updates.

**Usage:**
- HTTP: `GET /_admin/workers` returns JSON with worker pool state and dispatch metrics
- CLI: `cameodb admin workers` displays the same stats in formatted JSON
- REPL: `admin workers` command in interactive shell

### Stage 2f — CPU Arenas & Per-Arena Jemalloc Stats ◐ Partial

**Risk:** Medium | **LOC:** ~250 | **Prerequisite:** Stage 2e, plus a latency harness for the parts whose value is unproven

2f.1 is below; 2f.2 and 2f.3 are in [ROADMAP.md, section B](../ROADMAP.md#b-phase-13--stage-2f--partial).

#### 2f.1 — Tantivy Merge Thread Control ✅ Done

- Merge thread count is configurable via `StorageConfig.merge_num_threads` (default: **2**)
- Implemented via `tantivy::indexer::IndexWriterOptions::builder()` with explicit `num_merge_threads()`
- Replaces Tantivy's default of 4 merge threads, preventing mmap storms on memory-constrained nodes. Two rather than one is deliberate: it leaves headroom to merge in parallel under load instead of serialising compaction behind a single thread
- Note the count is **per open index**, so merge threads scale with how many indices are open, not with shard count

### Phase 13 Execution Order & Risk Matrix

| Order | Stage | Risk | LOC | Prerequisite | Gain |
|-------|-------|------|-----|-------------|------|
| **1** | 2a: Shard-affine dispatch | Low | ~50 | None | Eliminates 1 cross-core wakeup/write |
| **2** | 2b: Extract memory module | Low | ~200 | None | Maintainability, testability |
| **3** | 2c: Auto-purge + per-index memory | Low | ~70 | 2b | Operational safety, observability |
| **4** | 2d: Co-locate writer pinning | Low | ~10 | 2a | Full core co-location |
| **5** | 2e: Per-shard single-thread rt | Medium | ~150 | 2a+2d | True thread-per-core |
| **6** | 2f: CPU arenas + per-arena stats | Medium | ~250 | 2e + harness | Merge threads stop sharing the writer's core; diagnostics (2f.1 done; 2f.2 analysed, 2f.3 planned) |

**Success Metrics:**
- Write p99 latency reduced by 20-40% under high concurrent load
- Cache miss rate reduced on shard-specific data structures
- No degradation in throughput for broadcast/scatter operations
- Clean rollback path via config flags at each stage
- Memory module independently testable with unit tests
- Auto-purge prevents RSS creep under sustained writes

## Phase 14 — Security Hardening

◐ **Partial** — A1–A5, B1–B3, C1 and C2 are here; Stage C3 and the deferred complexity caps
are in [ROADMAP.md, section C](../ROADMAP.md#c-phase-14--security-hardening--partial).

**Objective**: Close the security gaps identified in the code security review (2026-07-30). The remaining critical gap is that CameoDB has **no authentication and no authorization** — every HTTP and MCP endpoint is open. TLS (B2), index-name validation (A1), and CORS wiring (A2) are done. This phase turns CameoDB from a trusted-LAN-only system into one that can be safely exposed to untrusted networks.

**Current state (verified by audit):**
- ✅ No hardcoded secrets, no command execution, no regex/ReDoS surface, no SSRF
- ✅ libp2p cluster transport already uses Noise encryption
- ⚠️ All HTTP/MCP endpoints unauthenticated (write, delete, admin included) — the one remaining critical gap. `/_admin/*` can now be removed entirely with `admin_enabled = false`, and the `external` profile refuses to start until B1 lands
- ✅ Index names validated at creation and resolved through `HybridStore::index_dir()`, which rejects any name that is not a single path component (Stage A1)
- ✅ `cors_allowed_origins` wired into the router with fail-fast validation; default is now `[]` (no cross-origin access) and `"*"` is local-only (Stage A2)
- ✅ TLS on HTTP via rustls (Stage B2), verified serving; default bind is now `127.0.0.1:9480` and a reachable bind requires a declared security profile
- ✅ Cluster join gated by an optional PSK; required by the `internal` and `external` profiles
- ✅ Wire-level body limit, per-record cap, request timeout, and concurrency shedding, all verified live by `scripts/validate/posture.sh`
- ✅ `CAMEODB_ACCEPT_INVALID_CERTS` removed entirely; replaced with per-command `--insecure` flag

### Execution Order (impact-per-effort ranked)

| Order | Stage | Effort | Impact | Risk if unfixed |
|-------|-------|--------|--------|-----------------|
| **1** | A1: Index name validation | ✅ Done | Critical | Arbitrary dir deletion (RCE-adjacent) |
| **2** | A2: CORS config wiring | ✅ Done | High | Drive-by browser attacks on local instances |
| **3** | A3: `ACCEPT_INVALID_CERTS` removal | ✅ Done | Medium | Accidental TLS bypass |
| **4** | A4: Body limits + concurrency caps | ✅ Done | High | Memory DoS / decompression bomb |
| **5** | A5: Security tooling (`cargo audit`, `cargo deny`) | ✅ Done (manual) | Medium | Silent vulnerable deps |
| **6** | B1: API key authentication + index scoping | ✅ Done | Critical | Was full unauthenticated R/W/D access |
| **7** | B2: HTTPS/TLS via rustls | ✅ Done | High | Traffic interception |
| **8** | B3: Cluster join secret (PSK) | ✅ Done | High | Rogue node data access |
| **9** | C1: MCP rate limiting + query complexity | ✅ Done (caps deferred) | Medium | Agent-driven resource exhaustion |
| **10** | C2: Audit logging | ✅ Done | Medium | No forensic trail |
| **11** | C3: Per-index role overrides | ~2 days (was ~5+), **the only stage left** | Medium | Multi-tenant isolation |

The B1 estimate is up from the original ~3–5 days for two reasons, both decided deliberately
(see B1 below): index scoping applies to **every** role rather than read-only keys, and MCP
enforcement reaches per-tool and per-index rather than stopping at the path. The second is
why C3 drops — most of what it described is B1's scoping mechanism, leaving only per-index
*overrides* on top of it.

### Stage A — Quick Wins (no protocol changes)

**A1 — Index Name Validation** ✅ Done
- Two-tier approach at the HTTP boundary (`http_server.rs`):
  1. **Index creation** (`PUT /api/{index}/_config`): `validate_index_name()` rejects `..`, path separators, empty, length > 255, non-alphanumeric first character, and anything outside `[A-Za-z0-9_.-]`. This is the only route where a new name enters the system.
  2. **Delete** (`DELETE /api/{index}`): requires the index to exist; returns 404 when absent and 500 when the lookup itself fails
- Defense-in-depth at the storage boundary: `HybridStore::index_dir()` resolves every caller-supplied name and rejects anything that is not a single normal path component. The check is **lexical**, not `canonicalize()`-based, so it also holds for indexes that do not exist yet — the case where a traversal name would otherwise reach `create_dir_all` and escape the shard. Applied to `get_or_create_index` (creates dirs), `delete_index_data` (removes dirs, validated before any mutation), and both `Index::open_in_dir` slow paths.
- Tests: 7 unit tests on `validate_index_name`, 3 on `resolve_index_dir`, plus an end-to-end test that drives the real write and delete paths with `../victim`, `..`, `../../etc`, and `a/b` and asserts nothing outside the shard is created or removed

**A2 — Wire CORS Config** ✅ Done
- ✅ Replaced hardcoded `CorsLayer::permissive()` with origins from `network.http.cors_allowed_origins`, threaded through `create_router`
- ✅ Explicit methods (`GET/POST/PUT/PATCH/DELETE`) and headers (`Content-Type`, `Authorization`) for the non-wildcard path
- ✅ Credentials are never combined with a wildcard origin (`permissive()` does not set them)
- ✅ Fail-fast validation in `CameoDbConfig::validate()`: rejects an empty list, `"*"` mixed with specific origins, origins that are not valid header values, and origins without a scheme — a typo can no longer degrade silently into deny-all
- ✅ Effective policy is logged at startup (`warn!` for wildcard, `info!` with the origin list otherwise)
- ✅ Default is now `[]` — no cross-origin browser access. CORS governs browsers only, so this costs API and MCP clients nothing while removing the drive-by surface that mattered precisely because no endpoint requires auth
- ✅ `"*"` is accepted only under the `local` profile; `internal` and `external` reject it
- ✅ `mcp-session-id` and `accept` are allowed request headers and `mcp-session-id` is exposed, so restricting origins no longer breaks browser-based MCP clients — a collision between this stage and Phase 12 that the original change introduced

**A3 — TLS Bypass Handling** ✅ Done
- Removed `CAMEODB_ACCEPT_INVALID_CERTS` environment variable entirely
- Replaced with `--insecure` flag: per-command for single operations, per-session for interactive REPL
- No global TLS bypass via environment variables; must be explicitly requested via CLI flag

**A4 — DoS Hardening** ✅ Done (re-done; first attempt did not hold)
- ✅ Lowered default `max_record_size_mb` from 512MB → 64MB; all derived limits (HTTP body, Kameo remote messaging, request timeout) scale accordingly
- ✅ Added `max_concurrent_requests` to `HttpConfig` (default: 128) with CLI/env override (`--max-concurrent-requests` / `CAMEODB_MAX_CONCURRENT_REQUESTS`); semaphore-based concurrency guard middleware rejects excess requests with HTTP 503
- ✅ `DefaultBodyLimit` after `DecompressionLayer` so compression bombs are measured expanded
- ✅ `RequestBodyLimitLayer` counts bytes on the wire. **The earlier claim that a second `DefaultBodyLimit` capped raw wire bytes was wrong**: `DefaultBodyLimit` is an extractor-level limit, so handlers taking a raw `Body` — the NDJSON streaming ingest path — were unbounded. A 150 MB single-line request under a 1 MB configured limit was accepted and drove RSS from 44 MB to 889 MB
- ✅ Per-record cap inside `write_stream_handler`: an unterminated line can no longer buffer the whole request allowance
- ✅ `TimeoutLayer` wired to `effective_request_timeout_secs()`. **`request_timeout_secs` was previously never applied to HTTP at all**, so the concurrency guard made a DoS *cheaper*: four trickle uploads at 300 B/s held every permit indefinitely and took the node offline, health check included
- ✅ `/_cluster/health` exempted from the concurrency guard; 503 responses carry `Retry-After`
- ✅ Config validation rejects `max_concurrent_requests = 0`; posture rules bound concurrency × body size jointly
- ✅ Verified by `scripts/validate/posture.sh` (413 on both limit paths, 408 at the configured timeout, health available while saturated)

**A5 — Security Tooling** ✅ Done (manual, by design)
- ✅ `cargo audit` installed (v0.22.2), runs clean — 0 vulnerabilities across 588 dependencies
- ✅ `cargo-deny` installed (v0.20.2) with `deny.toml` covering advisories, bans (wildcard deny, duplicate warn), licenses (permissive allowlist, copyleft deny), and sources (crates.io only)
- ✅ Fixed wildcard path dependencies in `server` and `client` Cargo.toml (added explicit version constraints)
- ✅ Fixed unparseable `FSL-1.1-Apache-2.0` license fields → `Apache-2.0` (valid SPDX; actual FSL license file remains in repo)
- ✅ Documented 3 transitive advisories from libp2p 0.56.0 (hickory-proto vulnerabilities + unmaintained `paste`) with ignore reasons — no upstream fix available yet
- ✅ `scripts/validate/deps.sh` runs `cargo fmt --check`, `cargo clippy -D warnings`, `cargo audit`, and `cargo deny check`
- ✅ Advisory exceptions carry `review-by` dates; the script fails once one expires, so an exception cannot quietly outlive its justification
- ✅ Added `CDLA-Permissive-2.0` to the licence allowlist (Mozilla CA bundle via `rustls-platform-verifier`), reviewed as a permissive data licence
- **No CI by decision.** Execution is manual; [RELEASE-CHECKLIST.md](../RELEASE-CHECKLIST.md) is the record

### Stage B — Core Auth & Transport Security (the "auth project")

**B1 — API Key Authentication with Capability and Index Scoping** ✅ Done · was Critical

Design agreed 2026-08-08. This replaces an earlier sketch whose route matrix did not match
the router that exists — it named `POST /api/{index}/write`, `POST /api/{index}/bulk`, and
`GET /api/{index}/search`, none of which are real paths, and omitted four routes entirely
including the streaming ingest path that Stage A4 had already had to fix once. The table
below is transcribed from `create_router` and is guarded by a test rather than by review.

*Capabilities, not roles, are what routes require.* Roles are bundles of capabilities, so
the route table stays role-agnostic and C3 can add per-index overrides without touching it.

| Capability | Covers |
|------------|--------|
| `Read` | search, streaming search, read config, list indexes |
| `Write` | document write, streaming ingest, bulk |
| `IndexAdmin` | create index, schema evolution, delete index |
| `NodeAdmin` | `/_admin/*` — memory, purge, workers, commit, evict-writer |

`admin` = all four · `writer` = Read + Write · `reader` = Read.

Renamed from the earlier `user` / `restricted`: those two were not on the same axis, and
"restricted" was described as read-only *MCP* access while the same sketch also granted it
HTTP search. Nothing has shipped with the old names.

- **Transport**: `Authorization: Bearer <key>`, header-only. A key in a query parameter is a
  non-goal — it lands in access logs and `Referer` headers.
- **Config** — entry-level `key_hash` or `key_hash_file`, the exact `psk` / `psk_file`
  analogue from B3: inline wins, the file is permission-checked, world-readable warns.
  ```toml
  [security]
  enabled = false                        # off by default; the posture rules decide if that is allowed

  [[security.api_keys]]
  key_hash = "sha256:3f9a…"              # or: key_hash_file = "/etc/cameodb/keys/ops"
  role  = "admin"
  label = "ops-team"                     # audit identity, not a secret

  [[security.api_keys]]
  key_hash_file = "/etc/cameodb/keys/team-a"
  role  = "writer"
  label = "team-a"
  allowed_indexes = ["docs", "wiki"]     # honored for every role; omitted = all indexes
  ```
- **The config never holds a usable credential.** `cameodb keygen --role <r> [--label <l>]
  [--allowed-indexes a,b]` mints a key, prints it once, and prints the stanza to paste.
- **Key format is enforced at authentication time**: a presented token must match
  `cameo_v1_<43 base64url chars>` before it is hashed. This is what makes an unsalted
  SHA-256 defensible — a hand-chosen passphrase can never authenticate even if someone
  pastes its digest into the config. Verification strips the prefix, hashes the 43-character
  body, and compares digests with `subtle::ConstantTimeEq` across all entries; `sha2`,
  `subtle`, `zeroize`, `hex`, and `rand` are already in `Cargo.lock` transitively, so
  `cargo deny` and `cargo audit` see nothing new.
  *2026-10-24:* the digest covered the whole token until this date and now covers the body
  alone, so that a future prefix change needs no re-hash. Renaming the prefix to
  `cameodb_v1_` was considered and dropped: `cameo_v1_` is unclaimed and self-descriptive, and
  keeping it leaves every issued key valid. The prefix is still checked before hashing, so the
  argument above is unchanged.
- **Secrets follow the `ClusterPsk` precedent**: redacted `Debug`, never serialized, scrubbed
  on drop. `key_id` (first 8 hex of the digest) plus `label` are the log identity; the key
  itself never reaches a log line.
- **Env overrides**: `CAMEODB_SECURITY_ENABLED`, `CAMEODB_API_KEY_HASH`, `CAMEODB_API_KEY_ROLE`
  for the single-key case. Note the earlier sketch gave the *server* `CAMEODB_API_KEY` — that
  is a plaintext key, which contradicts hash-only storage, and it collides with the name the
  *client* needs the moment both run in one compose file. `CAMEODB_API_KEY` is client-only.
- **Backward compatibility**: auth off by default. The earlier sketch also wanted a fail-fast
  when `bind = 0.0.0.0` without auth; dropped, because the posture rules already answer that
  question per profile (Warn under `internal`, Fail under `external`). Two mechanisms
  disagreeing about one condition is how this rots.

- **Route table — deny by default.** Classification lives in one table keyed by (method, path
  pattern). The middleware runs *before* routing, extracts the index segment lexically, and
  enforces capability and scope centrally, so no handler can forget to check.

  | Route | Requires | Index-scoped |
  |-------|----------|--------------|
  | `GET /_cluster/health` | public (minimal body) / `Read` (full body) | — |
  | `POST /api/{index}/search` | `Read` | yes |
  | `POST /api/{index}/search/stream` | `Read` | yes |
  | `GET /api/{index}/_config` | `Read` | yes |
  | `GET /_indexes` | `Read` | **filtered** |
  | `GET /_cluster/_indexes` | `Read` | **filtered** |
  | `PUT /api/{index}/document` | `Write` | yes |
  | `POST /api/{index}/document/stream` | `Write` | yes |
  | `POST /api/{index}/_bulk` | `Write` | yes |
  | `PUT /api/{index}/_config` | `IndexAdmin` | yes |
  | `PATCH /api/{index}/_schema` | `IndexAdmin` | yes |
  | `DELETE /api/{index}` | `IndexAdmin` | yes |
  | `GET /_admin/memory`, `POST /_admin/memory/purge`, `GET /_admin/workers` | `NodeAdmin` | — |
  | `POST /_admin/index/{index}/commit`, `POST …/evict-writer` | `NodeAdmin` | yes |
  | `POST\|GET\|DELETE /mcp/*` | `Read` + per-tool check inside | inside |
  | anything else (fallback) | **deny** | — |

  Consequences accepted deliberately: an unknown path answers **401 without a key and 404
  with one**, since auth precedes routing — which also stops path-existence probing. Named
  access to a disallowed index is **403**, while *listing* filters silently: asking by name
  deserves an honest answer, enumeration does not.

  Completeness is guarded by a test that `include_str!`s `http_server.rs`, extracts every
  `.route("…")` literal, and fails if any lacks a classification. A new route cannot ship
  unclassified, which a hand-maintained matrix could not promise.

- **Layer placement** in the existing stack:
  ```
  TraceLayer → CORS → AUTH → Timeout → ConcurrencyGuard → wire body limit
    → Decompression → extractor limit → Compression → routes
  ```
  Inside CORS, so browser preflight `OPTIONS` — which never carries `Authorization` — still
  gets its headers. Outside the concurrency guard and the body limits, so a 401 flood neither
  takes a semaphore permit nor gets its body buffered; `/_cluster/health` is exempted the way
  the guard already exempts it. Accepted cost: rejecting before the body is read means hyper
  drops the connection instead of reusing it.

- **MCP enforcement reaches the tool, not just the path.** `/mcp` is a single JSON-RPC
  endpoint, so path-level middleware cannot see which tool or index is in play.
  - New `McpAuthz` trait **in the mcp crate** (`allows_index`, `has(Capability)`, `key_id`),
    implemented by the server's auth context, so identity threads router → dispatch →
    `McpBackend` without the mcp crate learning any server types.
  - `tool_capability(name) -> Option<Capability>` with a deny default, so the day a write
    tool is added it fails closed instead of inheriting `Read`.
  - `list_indexes` filters to the caller's scope; `search_index` 403s a named disallowed
    index; `search_across_indexes` 403s rather than silently returning partial results.
  - Auth enforced on the GET (SSE) and DELETE session routes too, not only the POST. Sessions
    record the creating `key_id` and reject a request presenting a different key.

- **Client SDK + CLI**: `--api-key`, `--api-key-file`, `CAMEODB_API_KEY`; precedence inline >
  file > env, matching the server's PSK convention. `--api-key` is documented as `ps`-visible.
  The client **refuses to send a key to a plaintext non-loopback URL** unless `--insecure`,
  and in the REPL `connect <different-origin>` **drops** the key rather than forwarding it —
  the same failure the `TlsTrust` split already had to fix once.

- **Posture rules** — the stubbed `auth` check becomes evaluated:

  | Condition | Outcome |
  |-----------|---------|
  | enabled + ≥1 key | Pass — *N keys: 1 admin, 2 writer, …* |
  | `external` + disabled | **Fail** (unchanged) |
  | `internal` + disabled | Warn (unchanged wording) |
  | `local` + disabled | Pass — "unauthenticated (loopback only)", mirroring how `tls` passes plaintext for `local`. A profile that warns on every boot teaches operators to ignore warnings |
  | enabled + **0 keys** | **Fail** — every request would 401; fail loudly, not silently |
  | enabled + no key holding `Write`/`IndexAdmin` | Warn — read-only node |
  | enabled + TLS off + non-loopback bind | Warn under `internal` (tokens in the clear); `external` already fails on `tls` |
  | `admin_api` rule | "reachable off-box and unauthenticated" becomes Pass once auth and an admin key exist |

- **Trust boundary, stated so it is not assumed away**: enforcement is at the HTTP/MCP
  ingress, where identity exists. Peer-to-peer traffic is kameo-over-libp2p and is trusted by
  the B3 PSK, so **index scoping is not a defense against a rogue cluster member**. This also
  corrects the earlier C3 sketch, which proposed enforcing at the `RouterActor` boundary —
  that boundary is driven by peers as well as by HTTP, where no API key exists.

- **Non-goals, recorded so they are not re-litigated**: no lockout or throttle on failed auth
  (against a 256-bit key it buys nothing and is itself a DoS lever — count and log for C2);
  no general hot config reload — the key ring alone is hot-swappable since
  `POST /_admin/keys/reload` and SIGHUP landed; tenants, limits and audit still bind at
  startup and a reload reports changes to them as not applied.

- **Order of work**:
  1. ✅ **Landed 2026-08-08.** `[security]` config + key types + `keygen` + posture rules +
     `check-config`, with no enforcement. `crates/server/src/auth.rs` holds the whole
     credential model: `Capability` / `Role` bundles, `ApiKey` (redacted `Debug`, zeroized on
     drop, minted from `getrandom`), `KeyDigest` (constant-time `PartialEq`), and `KeyRing`
     with the shape gate in front of the hash. Two deviations from the sketch above, both
     deliberate:
     - The `auth` posture rule reports the configured keys but **still fails `external`**,
       because the middleware does not exist yet. A posture that claimed a guarantee the
       router does not make is the one failure mode this module exists to prevent, so the
       `external` Fail and the `admin_api` wording flip in step 2, not here.
     - `key_hash_file` warns when it is **writable** by group or others, not when it is
       readable. A digest is not a secret, so a readable hash file is not a leak — but a
       writable one lets anyone mint themselves a role, which is worse than the case
       `psk_file` warns about.
  2. ✅ **Landed 2026-08-08.** `crates/server/src/authz.rs`: the route table, the
     `classify` matcher, and the `authorize` middleware, mounted inside CORS and outside the
     timeout, the concurrency guard and both body limits. Deny by default — an unclassified
     path needs a key like any other. Health now answers an anonymous caller with liveness
     alone. Both posture outcomes step 1 left pending are flipped, so `external` starts for
     the first time. Beyond the sketch:
     - **Index scoping for named routes landed here too**, not in step 3. The middleware
       already had the `{index}` segment in hand, and shipping a `allowed_indexes` setting
       that parsed but did nothing would have told operators their key was scoped when it
       was not. What remains for step 3 is *list filtering*, which is a handler change.
     - **An index-scoped key is refused at `/mcp`.** MCP is one JSON-RPC path, so the scope
       cannot be enforced from outside it until step 4. Refusing beats letting a scoped key
       read every index through the side door.
     - `scripts/validate/auth.sh` (56 checks) landed with it rather than waiting for step 6:
       a middleware in the wrong place in the layer stack passes every unit test there is.
  3. ✅ **Landed 2026-08-08.** `filter_index_listing` in `authz.rs` narrows a listing to
     the caller's scope, applied by `/_indexes` and `/_cluster/_indexes`. The cluster
     response repeats every index name under each node that answered, with its own count, so
     the filter recurses and rewrites both — a top-level-only filter would have leaked the
     same names one level down. An entry whose shape it does not recognise is **dropped**:
     if the listing changes underneath it, the failure has to be a missing row, not a leak.
  4. ✅ **Landed 2026-08-08.** `McpAuthz` / `McpCapability` / `McpAuthzRef` in the mcp
     crate, implemented by the server for `Authz`, so identity reaches the dispatcher without
     the mcp crate learning a server type. `tool_capability` denies by default and is held to
     `mcp_tools()` by a completeness test. `call_tool` checks the capability *before* parsing
     arguments, then the named index; `search_across_indexes` refuses the whole call rather than
     narrowing it, because partial results that look complete are worse than an error.
     Sessions are bound to the `key_id` that created them on all three verbs. The `/mcp`
     refusal for index-scoped keys is gone, and with it the posture note that advertised it.
     Two deviations from the sketch:
     - **Backend methods take the caller only where they enumerate.** Methods that *name*
       their index are checked once in `call_tool`; `list_indexes`, `get_catalog_stats`,
       `list_resources` and `read_resource` take an `McpAuthzRef`, because only the
       implementation knows which part of its response is a list of index names.
     - **`read_resource` checks the scope itself.** A URI like
       `cameodb://indexes/payroll/schema` is a read of `payroll`, and only the host knows
       that. Not being *offered* a URI is not the same as being refused it, so both are
       tested.
  5. ✅ **Landed 2026-08-08**, taken before steps 3–4: with authentication enforced but no
     way for `cameodb client` to present a key, enabling `[security]` locked an operator out
     of their own tooling, which is the gap most likely to be hit first. `Credential` in
     `crates/client/src/sdk.rs` mirrors the server's `ApiKey` (redacted `Debug`, zeroized on
     drop, `key_id` fingerprint), and the key rides in the `http` client's default headers —
     so every existing call site carries it and none can be forgotten — while `source_http`
     is built without it, keeping the database key off requests to third-party data sources.
     Four deviations from the sketch above:
     - **Precedence is file > inline, not inline > file.** clap resolves each flag against
       its own environment variable first, so the remaining question was only which of the
       two wins. Preferring the file means a stale `CAMEODB_API_KEY` left exported in a shell
       cannot silently override the key a command names explicitly.
     - **The plaintext gate is its own flag, `--allow-plaintext-key`, not `--insecure`.**
       `--insecure` accepts a bad certificate on a connection that is still encrypted; this
       puts a bearer token on the wire in the clear. Folding them together would repeat the
       exact mistake the `TlsTrust` split was made to fix. Loopback is exempt, which is what
       keeps the single-node default usable without any flag.
     - **`HealthResponse` had to be made partial.** Step 2 shrank the anonymous health body
       to `status` alone, but the client's struct still required `node_id` and
       `active_shards` — so an anonymous 200 would have failed to *parse*. A shrunk response
       is only safe once every reader of it tolerates the shrink.
     - **A latent bug surfaced**: the SDK asked for `/_admin/index/{index}/evict_writer`
       while the route has always been `evict-writer`, so that command had never worked. With
       authentication in front of the router its 404 would have become a 401 — an unrelated
       bug wearing an auth costume. Fixed, and `auth.sh` now drives the command end to end.
  6a. ✅ **Landed 2026-08-08.** Hardening found by auditing what steps 1–5 left:
     - `keygen --key-out` / `--hash-out` write the two files the design already assumed an
       operator would create by hand — `0600`, `create_new` so neither is ever overwritten,
       and files written before anything is printed. Closes the loop between `keygen`,
       `key_hash_file` and `--api-key-file`.
     - `Authz::Anonymous` now **denies** in both places it was permissive (the `McpAuthz`
       impl and index-listing filter). Unreachable today because no MCP or listing route is
       `Public` — which is why it must not be the permissive branch, since reclassifying one
       later would silently open it.
     - The unauthenticated-refusal log is thinned to the first few, then powers of two, then
       every hundred thousand. It was one `warn!` per request, so anyone who could reach the
       port could fill the disk with a loop. A 403 still gets a line each: it needs a valid
       key first, so its volume is bounded by someone who already holds credentials.
     - `tools/list` is filtered by capability, and a tool with no row is not advertised —
       the deny default applies to the catalogue as much as to the call.
     - REPL `key file <path>` / `key <api-key>` / `key show` / `key clear`, so `connect`
       dropping a key is no longer a dead end that needs a restart.
     - The client says which credential won when both `--api-key` and `--api-key-file` are
       given, instead of silently preferring the file.
     - Fixed a stale line in `keygen`'s own guidance claiming requests were not yet checked.
  6b. ✅ **Landed 2026-08-08.** The docs tree had never mentioned authentication; only the
     README had. Added `## Security and Posture` to `docs/CONFIGURATION.md` (profiles,
     `[security]`, roles × capabilities, key minting, file modes, rotation, and the cluster
     PSK, which was also undocumented), a `### Authentication` section to
     `docs/API_REFERENCE.md` with the capability required per endpoint and what 401 vs 403
     mean, `## Securing a Deployment` to `docs/DEPLOYMENT.md`, a `## Security` section to
     `docker/README.md`, commented key material in the docker config, compose file and
     systemd unit, and the CHANGELOG entry. Two **examples that could not start** were fixed
     rather than documented around:
     - `docker/cameodb-docker.toml` declared no `profile` while binding `0.0.0.0`, so it
       failed the posture gate the previous commit added. Now `internal` — what a published
       container port actually is — with `cors_allowed_origins = []` to match.
     - The recommended production config in `docs/CONFIGURATION.md` had the same problem and
       enabled the cluster with no PSK. Rewritten as an `external` node with TLS, two keys and
       a PSK, then verified to pass `check-config` with zero warnings.
     The systemd unit gained `ExecStartPre=cameodb check-config`, so a node refuses to start
     in a posture its config does not satisfy before the port ever opens.

- **`scripts/validate/auth.sh` proves** (111 checks, in `all.sh`): 401 on every classified
  route bare · 403 per wrong role per capability class · preflight passes without a key ·
  unknown path 401 → 404 · health minimal vs full · scoped key allowed / denied, including
  against a percent-encoded index name · an unauthenticated flood does not shed
  authenticated requests (which is what proves the layer order) · no key in any log line,
  and `key_id` in place of one · `check-config` fails `external` + auth-off and passes
  `external` + auth-on + TLS · the bundled client authenticating from a flag, a file and the
  environment, refusing a malformed key before sending it, refusing to carry one to a
  non-loopback plaintext host, and explaining a 401 and a 403 differently · `/_indexes` and
  `/_cluster/_indexes` filtered to a key's scope, count included · every MCP tool that names
  an index refused off-scope, the catalog and the resource list filtered, a resource URI
  refused when read directly, an unknown tool refused rather than dispatched · an MCP session
  refused to any key but the one that opened it, on POST, GET and DELETE.

**B2 — HTTPS/TLS via rustls** ✅ Done (the first implementation never ran)
- **The original implementation panicked on every TLS startup** and was marked complete without a single HTTPS request being served. `axum-server/tls-rustls` force-enables `rustls/aws-lc-rs` while libp2p-quic enables `rustls/ring`; rustls 0.23 refuses to pick between two providers, and the panic landed *after* the startup banner, so it read as a healthy boot
- Fixed by using `axum-server/tls-rustls-no-provider` and installing `ring` explicitly at the top of `main`, on both the server and client paths
- TLS material is now loaded before storage init and before the banner, so bad certificates fail early and legibly
- Graceful shutdown under TLS via `axum_server::Handle`; previously the drain signal only reached the plaintext listener and every TLS shutdown burned the full 10 s timeout before cutting in-flight requests
- Implemented axum-server with rustls for HTTPS support; config `[network.http.tls] enabled, cert_file, key_file`
- Added TLS validation to config (cert/key file existence, required fields when enabled)
- Client-side: added `--insecure` flag for accepting invalid TLS certificates (self-signed certs in development)
- Per-command `--insecure` for remote schema/data loading operations (fine-grained control)
- Removed `CAMEODB_ACCEPT_INVALID_CERTS` environment variable (simplified to flag-only interface)
- Documentation updated with TLS configuration, Linux system certificate paths, and security best practices
- Single TLS stack across the workspace: `reqwest/rustls-no-provider` replaced native-tls, verified against `dl.cameodb.com` and other real sources. `rustls-platform-verifier` uses the OS trust store, which is what native-tls provided and what a corporate CA needs. Vendored OpenSSL is gone from every build path
- Optional mTLS for client verification later

**B3 — Cluster Join Authentication** ✅ Done
- PSK for libp2p swarm via `pnet` (XSalsa20 private network encryption)
- Config `[network.cluster] psk` (inline hex string) and `psk_file` (path to file)
- CLI overrides: `--cluster-psk`, `--cluster-psk-file`; env: `CAMEODB_CLUSTER_PSK`, `CAMEODB_CLUSTER_PSK_FILE`
- When PSK is set, TCP is wrapped with PnetConfig and QUIC is disabled (pnet only supports TCP)
- PSK fingerprint logged at startup (not the key itself) for operational verification
- Config validation: warns if cluster enabled without PSK; validates hex format (64 chars = 32 bytes)
- Covers kameo remote messaging (all libp2p protocols are gated by the pnet handshake)
- Disabled by default (backward compatible); opt-in for production clusters
- ✅ Format validation lives in `load_psk()` alone; `validate()` calls the same path, so a config that validates is one the swarm can start with
- ✅ The key is held in a `ClusterPsk` newtype that redacts its `Debug`, is never serialized, and zeroizes on drop; `psk_file` permissions are checked and a world-readable file warns
- ✅ A PSK combined with a `/quic-v1` address is rejected at config time rather than failing as a dial error, since `pnet` wraps TCP only
- Wording corrected: PSK is a **membership gate**, not a confidentiality upgrade — the transport is already encrypted by Noise
- Future: PSK rotation with primary + secondary for zero-downtime rolling upgrades

### Stage C — Defense in Depth (post-auth)

**C1 — MCP-Specific Limits** ✅ Done (rate limiting; complexity caps deferred)
- ✅ **Rate limiting landed 2026-08-10.** `[security.limits]`, a token bucket per key, off by
  default. Enforced in the `tools/call` arm *before* the capability check, so a refusal does
  not leak which tools the key could otherwise call, and the budget is shared across tools
  because what it bounds is the node's cost, not any one tool's frequency. Metered by
  `key_id` rather than by session: a session id is chosen by the caller's host, so metering
  per session would let an agent reset its own limit by reconnecting. Policy lives in the
  server crate behind a `McpBackend` hook — the `mcp` crate keeps no deployment opinions,
  the same split B1 used for authorization. Nine tests, three of them end to end
  (`crates/server/tests/mcp_rate_limit.rs`)
- 💭 **Query complexity caps — deferred, not planned.** Max boolean clauses, max
  prefix-expansion terms, and wiring the existing per-request timeout into the MCP path.
  Judged unnecessary at this stage of the auth module: rate limiting already bounds what a
  key costs the node per unit time, which is the resource-exhaustion risk C1 was written
  for, and a per-request timeout already exists on the HTTP path. A single expensive query
  is a different and much narrower problem than a loop of ordinary ones. Revisit if a
  workload appears where one query — not a stream of them — is the threat; the two
  `parse_query_lenient` call sites in `crates/storage/src/lib.rs` are where a cap would go
- Per-key index scoping is covered in B1 (`allowed_indexes`, all roles), as is the failure counting this stage would rate-limit on

**C2 — Audit Logging** ✅ Done
- `[security.audit]`, off by default. The prediction that this stage would be "a sink rather
  than a re-plumbing" held: [`decide`](../crates/server/src/authz.rs) already resolved `key_id`,
  `label`, `role` and index at one chokepoint, and nothing about that had to move
- **Detail for reads, totals for writes** — the one design decision that was *not* obvious.
  A knowledge base ingests far more than it retrieves (the working assumption is ~100k:1), so
  at the measured ~6 900 writes/s a record per write buries the handful of reads worth
  looking at. Writes fold into a per-key, per-index count flushed every `rollup_secs`; reads,
  MCP tool calls and admin actions keep a line each
- The same rule keeps the trail from being a DoS lever. A refusal of a **valid** key is
  listed — its volume is bounded by the credentials in circulation, and it is the shape of
  both a misconfiguration and a stolen key. A refusal of an *unidentified* caller is counted,
  because its volume is chosen by anyone who can reach the port. This is the same reasoning
  that already thins those `warn!` lines in `should_log_refusal`
- Off the request path entirely: a timestamp and a non-blocking hand-off to a dedicated OS
  thread — not a tokio task, so the trail keeps draining while the runtime is saturated,
  which is when it matters most. A full queue drops, counts, and writes a `gap` record naming
  the loss; silent loss would make the file lie about what it contains
- Two sinks: a bounded in-memory ring served by `GET /_admin/audit` (node-admin, and reading
  it is itself audited), and an optional rotating JSON Lines file. Also emitted on the
  `tracing` target `cameodb::audit`, so an existing log collector gets it for free
- `record_query_text` is off by default and documented as keeping *data*, not metadata: a
  search for a person's name records that name
- A redb table was considered and rejected — it would couple the trail to the storage engine
  being healthy, which is precisely when it is needed, and put a WAL fsync on the request path
- MCP needed its own hook (`McpBackend::record_tool_call`): from the HTTP layer every agent
  call is `POST /mcp`, and which tool and index are in play exist only inside the dispatcher.
  Same host-owns-the-policy split as B1 and C1 — the mcp crate keeps no deployment opinions
- 14 unit tests over the rollup, ring, rotation and drop accounting; 9 integration tests
  driving a real node with three keys (`crates/server/tests/audit_trail.rs`), including that
  no key — accepted or rejected — ever reaches the trail
- Costs nothing measurable on the write path: three repeats each way, audit off vs on with a
  file sink, and the arms overlap completely (see "What the audit trail costs, measured").
  The claim is bounded rather than absolute — that is three repeats on a laptop, and the read
  path, where a record really is serialized per request, was not measured
- 💭 **Not done, and deliberately:** no query interface beyond "most recent N", no
  retention policy beyond file rotation, no signing or tamper-evidence. The first is what a
  log collector is for; the last would need a threat model where the node itself is
  untrusted, which is not the one this stage was written against

**C3 — Per-Index Role Overrides** ✅ Done 2026-09-25 as [M5](#m5--per-index-capability-subtraction) (closed in ROADMAP.md 2026-11-09).

### TLS Inventory (verified 2026-08-07)

| Component | Current TLS | Notes |
|-----------|-------------|-------|
| HTTP server | ✅ rustls via axum-server | Implemented with `[network.http.tls]` config (enabled, cert_file, key_file) |
| Client SDK (`reqwest 0.13`) | ✅ rustls + `ring`, OS trust store via `rustls-platform-verifier` | No TLS feature flags; `--insecure` (server) and `--insecure-source` (data sources) are separate |
| musl static builds | ✅ rustls + `ring`; no vendored OpenSSL, no C toolchain | Image needs `ca-certificates`; verify per target with `scripts/validate/remote-sources.sh` |
| libp2p cluster transport | ✅ Noise (`noise::Config`) + yamux mux, optional `pnet` PSK | Noise provides confidentiality; the PSK gates membership (B3). QUIC is disabled when a PSK is set |
| kameo remote messaging | ✅ rides libp2p swarm | inherits Noise encryption and the B3 membership gate |
| Client TLS bypass | ✅ explicit flags only | `--insecure` (server connection) and `--insecure-source` (remote sources) are independent; no env-var bypass |

**Success Metrics:**
- No unauthenticated write/delete path reachable once `[security] enabled = true`
- Every route in `create_router` carries a capability classification, enforced by a test that
  reads the router's own source — an unclassified route is denied, not allowed
- The `external` profile starts: TLS on, auth on, `/_admin/*` off, verified by `check-config`
- Path-traversal regression tests pass in `scripts/validate/unit.sh`
- `cargo audit` and `cargo deny` green via `scripts/validate/deps.sh`
- TLS + auth enabled = zero plaintext credentials on the wire; no key in any log line
- Cluster rejects unknown peers without a valid PSK

(Metrics say `scripts/validate/`, not CI: there is no CI by decision — see Stage A5 and
[RELEASE-CHECKLIST.md](../RELEASE-CHECKLIST.md).)

## Phase 16 — Boot & OOM Recovery at Scale

◐ **Partial** — the analysis, the 2026-08-19 rewrite and Stage 7 are here; four items
remain in [ROADMAP.md, section E](../ROADMAP.md#e-phase-16--boot--oom-recovery-at-scale--partial).

**Objective**: Bring OOM-kill recovery time on a 30 TB dataset spread across 16 shards down
to the near-zero the underlying engines individually promise. Analysed 2026-08-18 after a
report of multi-minute recovery on exactly that shape; the analysis follows, then what was
built from it on 2026-08-19 — which is not the six-stage list the analysis proposed, and
"What shipped" explains why.

**Audience**: any deployment large enough that the WAL tail between Tantivy commits can grow
past a few thousand entries per index before the supervisor idle timeout fires. The 30 TB /
16-shard report is the case that surfaced it; the fixes are bounded by data volume rather than
shard count, so a single very large shard hits the same wall.

### Why this is a cameodb problem, not a redb or Tantivy one

The redb and Tantivy recovery models each describe a *single-engine* boot:

- **redb** uses shadow paging / copy-on-write. Uncommitted transactions are discarded by
  pointing back at the last immutable commit root, so an unclean restart takes ~0 extra
  seconds and scales with file-open latency, not transaction-log size. Verified in this
  codebase: `HybridStore::new` calls `builder.open(&kv_path)` and nothing more — there is no
  replay loop at the redb layer.

  **Corrected 2026-10-15: this was wrong, and it was the larger cost.** There is no replay loop,
  but since redb 2 an unclean open *repairs* the file unless the last commit recorded its
  allocator state — verifying checksums and walking every reachable page, up to three passes —
  so the restart scales with the data the shard holds after all. Nothing here recorded that
  state until [E6](#e6--a-crash-restart-repaired-every-shards-redb-file); measured, a 1 GB
  shard repaired in 0.4–2.5 s from the page cache, against 12–18 ms with `quick_repair`.
- **Tantivy** keeps immutable segments on disk and memory-maps them, so boot has no warm-up
  phase that parses data back into a managed heap. Uncommitted indexing queue work is lost on
  OOM, safely reverting to the last `.commit()`. Verified: `open_tantivy_index` is
  `Index::open_in_dir` plus tokenizer registration.

cameodb does not treat Tantivy's commit as the durability boundary. It writes every op into
its **own WAL** stored inside redb tables (`wal_<index>`), alongside a `data_<index>` table
holding the full document, and batches Tantivy commits behind a threshold plus a supervisor
idle timeout. The two commits — redb (WAL + data, `Durability::Immediate`) and Tantivy
(index segment + fsync) — are **not atomic**. On OOM, redb has durable WAL entries that
Tantivy never indexed, so **replay is required**, and that replay is the entire recovery
cost. Neither library documents this pattern because neither was designed to be
cross-synchronised with the other; the bridge is cameodb's.

### Hot points, in boot order

#### HP1 — `get_highest_indexed_seq` fallback: full TopDocs scan on huge indices

When `get_persisted_committed_seq` returns `None` (no `_recovery_meta` entry — first boot
after the feature shipped, or any index that has never had a successful `commit_index` since
it landed), `recover_index` falls back to `get_highest_indexed_seq`, which runs
`TopDocs::with_limit(1).order_by_u64_field("_seq", Order::Desc)` against `AllQuery`. On a
~1.9 TB-per-shard index this is a fast-field scan across every segment — O(segments × docs)
even though it returns one document. With many indices in this state, Phase 1 becomes a
sequence of full-index searches before any replay starts.

#### HP2 — Phase 1 opens a full `IndexWriter` per non-synced index, 16 shards concurrently

`recover_indices` → `get_or_create_index` for every non-synced index. Each call opens the
Tantivy index, creates an `IndexWriter` with `num_worker_threads` + `num_merge_threads` OS
threads and `memory_budget_per_thread × num_worker_threads` of arena memory, then runs
`recover_index`. For a "very large" index (>8 GB) `get_optimal_memory_budget` returns
`max_budget_bytes` (up to 512 MB). Parallelism *within* a shard is capped at
`available_parallelism()`, but **16 shards run their `recover_indices` concurrently** — each
in its own `spawn_blocking`, fired from `MicroshardActor::start` without awaiting — so the
node holds `16 × cores` IndexWriters, thread pools and arenas at once. On the same 30 TB
dataset that just OOM'd, this is a strong candidate for re-triggering OOM during recovery.

#### HP3 — Phase 2 warmup: `warm_segment` page-fault storm on every index

Phase 2 walks **every** index (synced or not), sorted smallest-first, and for each calls
`warm_segment` on every `SegmentReader`, forcing `segment_reader.inverted_index(field)` for
every indexed field — building and caching term dictionaries. For a 1.9 TB shard this faults
in a large mmap region. It runs on a single thread per shard (`warmup-shard-<id>`),
sequentially across that shard's indices, so 16 threads × sequential huge-index warming is
sustained random IO across the fleet for a long time.

#### HP4 — WAL replay segment storm → post-recovery merge storm

`recovery_commit_threshold` is `max(default_batch_size × 10, 25_000)`. Each threshold commit
during replay seals a new Tantivy segment plus an fsync. If the OOM happened during a bulk
import or high-throughput window, the WAL tail per index can be large (bounded by
`should_commit_writer`, up to ~20× `default_batch_size`). Replaying 20k ops at a 25k
threshold produces ~1 segment, but across many indices × 16 shards this yields hundreds of
small segments → a Tantivy merge thread storm after recovery → slow queries and more memory
pressure, exactly when the node is most fragile.

#### HP5 — First-request inline recovery

`MicroshardActor::start` does not await `recover_indices`, so a shard becomes routable while
its background recovery is still running. The **first write** to an index that background
recovery has not reached yet calls `get_or_create_index` → `recover_index` **synchronously
on the writer thread**, blocking it for the full replay duration. The first read to an
unwarm index opens a cold Tantivy reader via `get_reader`. "Routable" therefore does not
mean "fast" — real traffic pays the recovery cost inline, and a write to a large un-recovered
index can stall the writer thread for minutes.

#### HP6 — `is_index_fully_synced` metadata churn

For every index, `recover_indices` calls `is_index_fully_synced`, which opens two redb
tables (`_recovery_meta` and `wal_<index>`) in separate read transactions. Metadata-only,
but at scale (many indices × 16 shards) it is a long tail of small redb operations on a
single `Database` per shard. Not the dominant cost, but it contributes.
### What shipped, 2026-08-19

The six stages below the analysis were written as six independent patches to the existing
bridge. They were not taken in that form. Reading them together made it clear that four of the
six — Stage 1's backfill, Stage 2's skip-writers-for-synced-indices, Stage 5's don't-block-on-
recovery, Stage 6's batched sync check — were all working around the same root cause: **cameodb
could not cheaply answer "is this index in sync?"**, so it had to open Tantivy, or scan a fast
field, or keep a redb mirror in step, to find out. Fix that one question and four of the six
hot points stop existing rather than getting cheaper.

**The checkpoint moved into Tantivy's commit payload.** `IndexWriter::prepare_commit` takes an
arbitrary string that Tantivy writes into `meta.json` as part of the commit itself; cameodb
stamps the redb WAL sequence the commit covers into it. Because the stamp is written by the
same operation that publishes the segments, it cannot describe segments that a crash prevented
from landing — the failure mode a separately-written checkpoint always has in one direction or
the other. That removes the reason `_recovery_meta` had to be authoritative, and with it the
`_seq` fallback scan that made a first boot after the feature shipped O(segments × docs) per
index.

**An empty WAL became the boot-time proof of sync.** A commit deletes the WAL entries it
covers, so `wal_<index>` holds exactly the writes Tantivy may be missing and nothing else.
Phase 1 is now a single redb read transaction per shard asking each WAL table for its last key
— a B-tree descent, not a scan. An idle 30 TB index costs the same as an empty one, and no
Tantivy index, writer or searcher is opened for it. Recovery time became a function of what was
in flight when the process stopped, which is the property the whole phase was chasing.

| Hot point | Outcome |
|-----------|---------|
| HP1 — full `TopDocs` scan on the `None` fallback | **Gone.** The checkpoint is O(1) from `meta.json`. The scan survives as a last resort for an index whose last commit predates both the payload and `_recovery_meta`, and it now backfills its answer so it runs at most once per index, ever — Stage 1's migration, made lazy and self-healing instead of a boot-time walk or a `migrate` subcommand |
| HP2 — an `IndexWriter` per non-synced index, × 16 shards | **Gone for synced indices** (none are opened at all) and **bounded for the rest** by a process-global semaphore, so a per-shard limit can no longer multiply by the shard count |
| HP3 — warmup page-fault storm | **Bounded.** Phase 2 runs under a 60s budget, smallest-index-first, and logs what it skipped; the remainder warms on first access through the existing path. Stage 3's options 2 and 3 remain available if 60s proves wrong at 30 TB |
| HP4 — replay segment storm | **Partly.** Mid-replay commits still checkpoint, but now by stamping the payload rather than writing redb, so each one is a Tantivy commit and nothing else. The steady-state max-WAL-size trigger (Stage 4.2) is **not done** |
| HP5 — first-request inline recovery | **Gone in practice.** The inline path still exists, but it now runs the same two-number check as boot, so a write to an un-recovered index pays for its own tail rather than for a scan of the corpus |
| HP6 — `is_index_fully_synced` metadata churn | **Gone.** The function is deleted; partitioning is one read transaction for the whole shard |

**A silent data-loss bug fell out of the rewrite.** Seeding the sequence counter needs a
durable high-water mark, and the old code took it from the WAL alone. A commit truncates the
WAL, so every cleanly stopped index reopened with an empty one and restarted numbering at zero
— reissuing sequences it had already spent. The next crash then compared its tail against a
checkpoint far *above* it, concluded there was nothing to replay, and dropped those documents
from the search index while redb still held them. It self-healed after one commit, which is why
it had gone unnoticed. `writes_after_a_clean_restart_are_replayed_after_a_crash` in
`crates/storage/tests/recovery_checkpoint_test.rs` covers it; against the old seeding it fails
with 100 documents found instead of 105.

**Still open:** Stage 4.2 (a max-WAL-size commit trigger, so a bursty writer cannot accumulate
a large tail before the operation-count threshold fires — this is now the only thing that
bounds worst-case replay length), and Stage 3's hot-set and field-scoped warming if the time
budget proves too blunt.

### Stage 7 — Shrink the write path ✅ Done 2026-08-19

Two changes to what a write puts on disk, both of which the recovery rework made available.

#### The WAL stopped storing the document

A `wal_<index>` entry held the whole `WalOp` — body included — while the same redb transaction
wrote that body to `data_<index>`. Every write therefore serialised the document twice and
fsynced it twice, on the hot path, forever. Entries are now one tag byte plus the document id:
about 6 bytes where a 1 KB document previously wrote over a thousand.

The WAL's job is to name *which* documents Tantivy may be behind on, and the authoritative body
is in `data_<index>` in the same transaction, so recovery reads the id and lets the committed row
decide the operation. A row means index the document as it now stands; no row means it was
deleted. The two cases are exact, because a put always writes the row and a delete always removes
it, atomically with the WAL append being read.

The consequence worth stating on its own: replay now **converges on committed state** rather than
re-enacting a log, so each id is applied once. A tail that wrote one document twenty times costs
one Tantivy operation, not twenty; a put later deleted in the same tail costs one, not two. That
makes replay cheaper than the thing it replaced *and* shorter, which is the opposite of the usual
trade for storing less.

Entries written by earlier builds still decode — only their id is taken — so an upgrade replays a
tail left behind by the previous build with no migration.

#### `_seq` is no longer declared on new indices

`STORED | FAST` u64 on every document: 8 bytes in the row store plus a columnar entry re-merged
on every segment merge, disproportionate because the Tantivy document holds only `id` and the
indexed fields. Its one reader was the checkpoint scan the commit payload replaced.

Done the way this section previously argued it had to be — `SchemaFields::seq` is `Option<Field>`,
`load_fields_from_existing_index` tolerates the field's absence, and both write paths and the
replay path stamp it only when the index has it. An index built with the column keeps it, is
still written to, and still recovers through it, so nothing on disk changes shape and no
migration is required. Rebuilding an index drops the field. `checkpoint_seq` skips straight to 0
when there is no column to scan, which is correct: an index without one was built after commits
started carrying a payload, so the only way to reach that rung is an index that has never
committed.

Two behaviour changes fall out, both of them corrections. `normalize_after_deserialization` no
longer invents a field the caller never declared. And `_seq:>0`, which used to resolve and match
nothing meaningful, is now reported as an unknown field on any index built without it.

#### The two bugs this audit turned up, both fixed

- **`PUT /api/{index}/_config` answered with `_seq` in `field_names`** — it is the one listing
  that bypasses `describe_fields`, where every other endpoint filters the field out, and it
  normalizes the schema first, which used to insert it.
- **`sort=_seq` was accepted and silently degraded across shards** — `fast`, so every check
  passed and the shard-local order was right, but bodies come from redb, which has no `_seq` key,
  so nothing was stamped for the scatter-gather merge to order by. Now refused like any unknown
  field, matching what `sortable_fields` always advertised.

#### What is still not covered by a test

- **An index built by an older build, opened by this one.** The compatibility path is real and
  exercised in the decoder unit tests, but an end-to-end fixture is unbuildable in-repo:
  `create_schema_from_definition` no longer declares `_seq`, so there is no longer any way to
  *create* a legacy-shaped index to open. Verifying it needs a checked-in fixture index or a
  build-flag seam.
- **A legacy WAL tail replaying end to end**, for the same reason. `decode_wal_entry` is unit
  tested against both formats, and the replay body above it is format-agnostic by construction.

### Success metrics

- OOM-kill recovery time on a 30 TB / 16-shard node drops from "multi-minute" to **under
  60 seconds for a clean WAL tail**, bounded by the size of the un-replayed tail rather than
  by total corpus size.
- Recovery does not re-trigger OOM on the same dataset that just OOM'd: peak RSS during boot
  stays under the configured `total_memory_limit_mb`.
- First-write latency to any index during the recovery window is bounded by the queue depth,
  not by the replay duration of that index.
- No steady-state throughput regression: the `cameodb-bench` mixed read/write arm at c16
  matches the figures in "Mixed read/write load, measured" within run-to-run spread.

**Not yet measured on the reporting node.** The change is verified by the storage suite and by
construction; the 30 TB / 16-shard figures above are still the target, not a result.

### Non-goals, recorded so they are not re-litigated

- **Removing the cameodb WAL.** It is the correctness boundary that makes the dual-engine
  design safe: redb is the source of truth, Tantivy is a derived, eventually-consistent
  search index. The work above makes the replay bounded, lazy and memory-safe, not absent.
- **Atomic redb + Tantivy commit.** A two-phase commit across the engines would eliminate
  the WAL tail entirely but pays a per-write fsync on both engines — the opposite of the
  batching design that gives cameodb its write throughput. The WAL + checkpoint model is the
  right trade; this phase makes its worst case cheap.
- **Changing Tantivy's `ReloadPolicy::Manual`.** The manual reload is deliberate (no
  per-index meta-file watcher thread, no cache-discarding redundant reloads) and is not the
  cause of slow recovery. Phase 2 warming is the lever, not the reload policy.

## Phase 17 — Record Deletion ✅ Done

Scoped and delivered 2026-08-26/27. CameoDB could delete an *index* and never a *record*; this
phase is that gap, closed.

**The storage engine already did it.** `WalOp::Delete` exists and both write paths handle it:
`apply_write` removes the `data_<index>` row and issues `delete_term` in the transaction that
appends the WAL entry, and `apply_batch` does the same through `PreparedKind::Delete`. Recovery
needs nothing either — Stage 7 made a WAL entry the document id alone and let the committed row
decide the operation, so *no row means deleted* is already the replay rule. A delete also
survives coalescing correctly without new code: put-then-delete of one id in a single batch
resolves because Tantivy applies `delete_term` to documents added earlier in the same commit,
and the redb `insert` then `remove` leaves nothing behind.

What was missing was everything above the shard: no `ClientOp` variant, no route, no
authorization row, no SDK or CLI, no docs. That part was small. What made this a phase rather than
an item is that two defects in shipped code stood in front of it — one of them fatal to the
feature, both of them already wrong before it — and looking for the delete path is what found
them. That is the entry worth reading here: the feature is ordinary, and what it turned up is not.

The items are in the order they were done, which is cost order: the two defects first, since
delete was unshippable without them, then the guard that makes the new route's authorization row
mandatory, then the feature itself.

### I1 — The document read cache is never invalidated

✅ **Done** 2026-08-26 — found, reproduced and fixed in the same pass.

`HybridStore::read_cache` was populated by every search that hydrates a body — `get_by_key` and
`get_batch_by_keys` both insert into it — and cleared in exactly one place, `delete_index_data`.
Neither `apply_write` nor `apply_batch` touched it. So a row that changed under a cached entry was
never noticed, up to the 1024-entries-per-index FIFO churning it out.

Reproduced against the storage crate — put, read, put, read, delete, read:

```
after put v1   : {"json_blob":{"id":"d1","title":"v1"}}
after put v2   : {"json_blob":{"id":"d1","title":"v1"}}   ← stale update
after delete   : {"json_blob":{"id":"d1","title":"v1"}}   ← deleted document still served
batch after del: 1 row
```

**It was a live correctness defect for updates, not only a blocker for deletion.** An updated
document kept serving its previous body to any caller that had read it before the update. It
stayed invisible because the entry point is a search's body hydration and the eviction is a FIFO,
so the staleness had a short and unpredictable life on a busy index — and none at all on an index
nobody reads twice.

For deletion it would have been fatal rather than merely wrong. An `id:VALUE` query is answered
entirely from redb by design, so with the cache stale a deleted record comes back indefinitely and
the delete appears not to have happened.

**What landed.** The touched ids are dropped from the cache by the same code that mutates the
rows — `apply_write` for one id, `apply_batch` for the whole batch, borrowed out of `tantivy_ops`
rather than collected into a second vector. One `DashMap` entry lock and a `HashMap` remove per
id, on a path already inside a redb transaction.

Removing the entries is not sufficient on its own, and the second half is the subtle one. The
removal has to happen *after* the redb commit — invalidating first leaves a window where the row
is still the old one — and a reader that opened its transaction before that commit legitimately
still sees the pre-write row. If it caches that body after the removal, the staleness is back and
nothing will take it out again. So `IndexReadCache` now carries a generation beside its entries:
a reader reads it before opening its transaction and quotes it back to `insert_into_cache`, which
declines anything a write has superseded since. Both sides touch the struct under the same
`DashMap` entry guard, so the check and the insert cannot interleave with a bump and a removal —
whichever side gets the guard first, no stale body survives. `delete_index_data` bumps rather than
dropping the whole entry, for the same reason: a fresh entry starting from zero would re-admit a
reader mid-flight.

Two tests: `a_changed_row_is_not_served_from_the_read_cache` covers update and delete on both
write paths, and `a_body_read_before_a_write_is_refused_by_the_cache` drives the two halves of the
race in the order that produces it, since a single thread cannot interleave them.

Fixed alongside, in the same file and for the same reason: `apply_batch` invalidated the per-index
size cache only when a batch wrote or updated a row, so a batch of pure deletes left `/_indexes`
reporting the pre-delete size until `index_cache_expiry`.

### I2 — The shard-affine hint decides the shard, not just the worker

✅ **Done** 2026-08-26 — found by reading the delete routing path, fixed in the same pass. It
sat behind `shard_affine_dispatch`, which defaults `false`, so it was latent rather than active.

`engine_write` derives the effective routing key from the document —
`extract_routing_value(doc, schema.routing_field)` first — but then takes the target shard from
`affinity_shard` whenever that hint names a live local shard, and the hint was computed by the
router from `routing_key.or(id)`. On an index whose routing field is a real, non-key field those
two disagree, and the hint wins.

The consequence is a document on a shard the ring does not believe owns it. Searches still find
it, because they are scatter-gather. What breaks is the next write of the same id through a path
with no hint — the actor-mailbox fallback when a worker queue is full, for instance: that one
routes by the routing field, lands on the other shard, and the id now exists twice. Scatter-gather
returns both copies and a delete would remove one.

**What landed.** The hint chooses the worker; the ring chooses the shard. `route_write` is an
xxh3 and a `BTreeMap` range descent, which is not a saving worth a class of divergence in front of
a redb transaction. Stage 2a's stated purpose — "eliminates 1 cross-core wakeup per write" — is
dispatch, and dispatch is all it now decides: `try_send_affine` still routes by the shard's dense
ordinal onto the worker co-located with its pinned writer thread.

The divergence is now unrepresentable rather than merely unused. `affinity_shard` was removed from
`OrchestratorEngine::execute` and from `engine_write` altogether, so nothing on the execution path
holds a shard hint it could route by. It stays on `OrchestratorJob::Execute`, where dispatch reads
it, and the worker closure binds it as `_affinity_shard` to say so.

The routing rule it used to overrule was written out identically in three places — the engine fast
path and both halves of `orch_write` — so it is now one `effective_routing_key` helper with the
precedence documented as an ordered list, pinned by
`the_routing_key_comes_from_the_document_before_the_caller`. A rule that has to agree with itself
in three copies is not a rule.

Delete inherits none of this and could not have reproduced it anyway: with no document to override
the key, a delete's hint and its final routing key derive from the same value, so the hint always
names the shard the ring names.

### I3 — The route-classification guard compares paths, not methods

✅ **Done** 2026-08-26.

`every_mounted_route_is_classified` reads `http_server/routes.rs` and asserts every mounted path
has a row in `ROUTES`. It compares *paths*: `is_classified` matches `rule.pattern` and ignores
`rule.method`. So a second method on an already-classified path satisfies the guard with no row
of its own — `classify` then returns `None`, which denies, so the failure is closed rather than
open, but it is silent and it presents as every request to the new endpoint being refused
authentication.

Nothing exploited it: `/api/{index}/_config` carries `PUT` and `GET` on separate `.route()` calls
and both are classified. But nothing forced that, and I4 adds `DELETE` to a path that already has
`PUT`, which is exactly the shape the guard could not see.

**What landed.** `mounted_routes` yields (method, path) pairs, and both directions of the check
match on both halves. Three things the parser needed beyond the method name itself: each `.route(`
call is bounded by paren matching rather than by the next call, so method names cannot leak in from
whatever follows the last route in a chain; the chained `.get(…)` of a method router counts as well
as a bare `get(…)`, which is how the MCP transport's three verbs on one path are finally seen as
three routes rather than one; and the token match requires a word boundary, so a handler named
`set_budget(` does not read as a `get`. `HEALTH_PATH` is resolved in the parser instead of being
special-cased by the test.

A parser is only a guard while it parses everything, so `every_route_call_is_accounted_for` fails
on a call whose path it cannot read or whose method it cannot find. That replaces the
literal-count arithmetic it grew out of, and is stronger: it catches an unreadable path expression
rather than only a second constant-named route.

### I4 — Delete a document by id

✅ **Done** 2026-08-26.

```
DELETE /api/{index}/document?id=<id>[&routing_key=<key>]
```

Answers with what a write answers, one word apart:

```json
{"id":"book_001","result":"deleted","version":1042,"shard_id":"…"}
```

**Why the id is in the query and not in the path.** `DELETE /api/{index}/document/{id}` was the
first shape considered and is rejected twice over. `authz::match_pattern` understands one
placeholder, `{index}`, so a second segment means changing the matcher that decides every
request's authorization — a poor trade for a URL shape. And ids here are arbitrary strings:
authz classifies the raw path while the handler receives the decoded one, so an id containing
`%2F` makes the two disagree about what is being deleted. A body on `DELETE` was the second
candidate and loses to proxies that strip it. The query form has the precedent anyway —
`DELETE /api/{index}?delete_schema=true` already carries its parameters there.

**Capability: `Write`.** A key that can write can already overwrite any document with anything,
so withholding deletion from it protects nothing. `auth.rs` also reserves "something in between"
for per-index overrides (C1) rather than a fourth capability, and this is not the case to break
that with.

**The op.** A new `ClientOp::Delete { index, id, routing_key }`, routed exactly as a write is:
`route_and_handle` with `OperationType::Write` and a routing hint of `routing_key.or(id)`, then
`resolve_local`, the worker pool, `engine_delete`, the shard's `StorageCommand::Write` carrying a
`WalOp::Delete`, and the writer thread, which coalesces it alongside concurrent puts to the same
index. Three things follow from that alignment rather than from new code:

- **Remote forwarding is free.** `try_remote` sends the `ClientOp` itself over
  `cameo.orchestrator.client_op`, so a new variant crosses nodes with no transport work.
- **`engine_delete` never defers to the actor.** A delete cannot evolve a schema, so it is the
  first operation that is wholly engine-servable: no `WorkerOutcome::UseActor` arm, no
  `&mut NodeOrchestrator`, no mailbox serialization point in front of it.
- **Affinity applies unchanged**, provided `ClientOp::Delete` is added to *both* the
  `is_worker_eligible` match and the affinity-hint arm in `RouterActor::handle_client_op`. Miss
  the second and every delete lands on an arbitrary worker and cross-core-wakes the target
  shard's pinned writer thread, which is the cost Stages 2a, 2d and 2e exist to remove.

**Routing without a document.** A write reads its routing key out of the document; a delete has
only an id. The schema decides, with no I/O:

| Index shape | Route |
|---|---|
| `routing_field == "id"` — the default | key = id; unicast, exact |
| `routing_field` is a shadow field (`sha1`, `sha256`, …) | the shadow value *is* the key, so key = id; unicast, exact |
| custom non-key routing field, caller sent `routing_key` | key = `routing_key`; unicast, exact |
| custom non-key routing field, no `routing_key` | **refused, 400, naming the field to supply** |

Refusing the last case is deliberate — see the non-goals. The caller's path is the one the
engine would have to take anyway: search `id:VALUE`, read the routing field off the document,
delete with it.

**Two guards the storage path needs.** `apply_write` opens through `get_or_create_index`, which
*creates* the index when it is absent, so a delete naming an unknown index would bring one into
existence; check first, and answer without creating anything. And `apply_batch` invalidates the
per-index size cache only when a batch wrote or updated a row, so a batch of pure deletes leaves
`/_indexes` reporting the pre-delete size until `index_cache_expiry` — cosmetic, bounded, fixed
while passing.

**Visibility, to be documented rather than smoothed over.** An `id:VALUE` lookup is immediately
consistent, because that path is answered from redb and skips Tantivy entirely (once I1 is
fixed). A query-matched hit is consistent within `supervisor_timeout_secs` — 5 seconds by
default, sooner if the commit threshold arrives first, and the delete path must call
`signal_supervisor` for that timer to exist at all. In between, the hit's body is skipped but
`total_hits` still counts it, because the count comes from the Tantivy collector while bodies
come from redb. Subtracting skipped documents from the count would trade a visible artifact for
broken paging arithmetic; the artifact is the better of the two.

### I5 — Delete documents in bulk

✅ **Done** 2026-08-27.

```
POST /api/{index}/_bulk/delete
```

Body is a list of ids, or of `{"id", "routing_key"}` objects for a custom-routing index, and the
two shapes may be mixed — a list of bare ids is what almost every caller has, and making them wrap
each one in an object to say nothing extra is a worse API than accepting both. `POST` rather than
`DELETE` because a body on `DELETE` is what proxies mangle, and `_bulk` keeps the name the write
side already uses. Answers as `_bulk` does:

```json
{"items_received":2,"items_deleted":2,"errors":[],"took_ms":3}
```

Mechanically it is `orch_bulk_write` with the document work removed: route each id by I4's rule,
group by shard, hand each shard one `Vec<WalOp::Delete>` through
`handle_batch_write_via_channel`, group the remainder by owning node and forward. One redb
transaction per shard, the same coalescing, no new machinery.

**What landed as designed**, with one decision the design had not settled: an id that cannot be
routed is an error against that id rather than a failed batch. A batch may span tenants, so one id
missing its routing key says nothing about the others, and refusing the whole request would throw
away the work that was routable. An empty body is still a `400` — that is a malformed request, not
a no-op.

### I6 — Deletion in the SDK, the CLI and the documentation

✅ **Done** 2026-08-27.

- `sdk.rs`: `delete_document(index, id, routing_key)` and `delete_documents(index, ids)`, beside
  `write_document` and `bulk_index`. They landed with I4 and I5 respectively, because the
  end-to-end tests should drive the client that ships rather than a hand-rolled request.
- CLI: `delete <index> --id <ID>…`, `--ids-file <PATH>` and `--routing-key <KEY>`, in both the
  command line and the REPL, with completion and help text. `delete <index>` with no ids named
  still means the index, which is what it has always meant — and the mistake that had to be made
  impossible is the other direction, so an ids file that yields nothing is an error rather than a
  fall-through to deleting the index. One id takes the single-document route, several take the
  bulk one, and `--delete-schema` with ids named is refused as a contradiction.
- `docs/API_REFERENCE.md` § Document Operations: both endpoints, the capability table, the
  routing rule with the two-step that finds a routing key, and a **What deletion promises**
  section — idempotence, the 404 for a missing index, and the two visibility tiers as a table.
  That last one is what a caller would otherwise discover by being surprised.

### Non-goals, recorded so they are not re-litigated

- **Fanning a keyless delete out to every shard.** It is *correct* — a shard that lacks the id
  removes nothing — and it is still refused. It costs `shards × nodes` writer transactions to
  remove one row, it would vivify the index on every shard it touched, `handle_broadcast`'s
  non-search arm returns the first successful response rather than merging, and
  `route_and_handle_inner` already prohibits broadcasting a write in as many words. A caller
  who cannot supply the routing key can find it with one search.
- **Reporting whether the record existed.** Delete answers `"result": "deleted"` whether or not
  a row went away, exactly as a write answers `"result": "created"` for an overwrite.
  Distinguishing them means threading a per-operation outcome back through the writer thread's
  reply-splitting loop, which is a change to the hot path for a status word.
- **`_delete_by_query`.** The honest answer to the keyless case above, and a phase of its own:
  it needs a search-then-delete loop, a decision about what consistency it promises while
  documents are still arriving, and I1 fixed underneath it.
- **An MCP delete tool.** The server's own instructions promise that "ingestion happens
  elsewhere and no tool here writes". Deletion stays on the HTTP and SDK surface.
- **Streaming deletion (`_bulk/delete/stream`).** Ids are small; a bulk POST carries a great
  many of them. Worth revisiting only against a workload that overruns the body limit.

### What deletion gives 2f.2

B1 records that Tantivy's merge threads inherit the mask of whichever thread built the
`IndexWriter`, so an index created by writing to it — the normal path — confines
`merge_thread_*` and `segment_updater` to the same single core as the writer they contend with,
and asks that 2f.2 not be attempted "without a specific hypothesis neither measurement covers".

Deletion is that hypothesis. `delete_term` reclaims no bytes until a merge rewrites the segment,
so a delete-heavy index is precisely the workload whose throughput is gated by merge capacity —
the one case where `merge_num_threads = 2` meaning two threads timesharing one core is the
binding constraint rather than a curiosity. Shipping this phase gives 2f.2 a workload that can
falsify it.

Nothing else about deletion touches the memory work: a delete allocates an id and a WAL entry of
about six bytes, and its Tantivy side is an opstamp and a `Term` in the delete queue, with no
document buffer. It does count as one operation toward `should_commit_writer`, whose threshold is
sized in documents — which is asymmetric and correct, since a commit is what makes the delete
searchable.

## 0.3.2 hardening, 2026-08-19/20 ✅ Done

Filed 2026-08-26. Five commits landed between this file's last update and the 0.3.2 cut, none
of them recorded here at the time. None belongs to a numbered phase; each is a defect found by
looking at what the phase work above had left behind. `CHANGELOG.md` carries the operator-facing
account — this is the record that they happened, and what each says about where to look next.

**A sort the index could not answer came back as an empty result page.** A sort fails in every
shard at once or in none of them, and scatter-gather reports the first as a partial failure:
`200`, `hits: []`, `total_hits: 0`, and the reason only in per-shard `errors`. A caller reading
the hits — which is every caller — saw "nothing matched" for a query that was never run. The
sort field is now checked before the fan-out and an unusable one is a `400` naming it.

The question asked is the engine's own — *can I order by this column?* — rather than the
narrower *does a column of this name exist*, because the first check shipped asking the narrow
one and the other kind still got through: a boolean, any non-text field without a fast column,
and `_seq` on every index built before the field was retired. An index a test creates never
records `_seq`, which is why the suite could not see it.

**A sort by a shadow field did not work, and `sort=id` on an index that has one was ordered per
shard.** A shadow field is the document key under the source's own name and the query path
already maps it to `id`; the sort path did not. The same mapping was missing on the way back,
so a merge looking for `id` found no key to order by and returned each shard's block in turn —
the right documents in the wrong order, with nothing in the response saying so.

**A fully discarded clause emptied a query and answered `200`.** A dropped clause was described
everywhere as *widening* the result. It also narrows a disjunction, and empties a query that had
nothing else to run — a zero indistinguishable from "no document matches". The engine reports
that as `SearchOutcome::emptied` and the orchestrator refuses on it before the fan-out, where an
unrunnable sort is already refused for the same reason. A partial drop still answers with
`_discarded_clauses`.

**Shutdown reported file handles it never released.** The worker pool routes through a clone of
each shard actor, and a cloned actor carries its own `Arc<HybridStore>`, so index mmaps, the
tantivy writer lock and the redb database outlived every shutdown. Stores are taken first and
the engine snapshot republished without them; `HybridStore::shutdown` clears `readers` and
`writers` itself.

**`node_identity.json` was rewritten on every boot with byte-identical content** — truncate in
place, no rename, no fsync — so a crash in that window left JSON that no longer parses, and the
next boot generated a fresh keypair and came up under a UUID the persisted shard assignments no
longer name. The write now goes through a temp file and a rename, happens only when the identity
differs, and creates the file `0600` rather than at the umask's `0644`. A `node_key` posture
check reports the mode, warning rather than failing since the file may be orchestrator-managed.

**The dedicated read pool was torn down by `Drop`** after shutdown had already logged a clean
exit — the one teardown with neither a timeout nor a wait. It is now Phase 4 of 5, after the
shards and before the coordinator.

**The request-timeout validation probe was failing in the shape of the defect it exists to
detect.** `--limit-rate` cannot be combined with `--max-time`: curl sleeps for as long as the
bytes already sent require and never wakes to check the deadline. The server had answered `408`
on time throughout. The body is now fed down a pipe as a chunked upload. Three blind spots
around it were closed at the same time, and an HTTP/2 section was added — the listener serves
h2c on the same port unprompted and nothing in the suite had ever sent an h2 frame.

**Two logging corrections**: with clustering disabled the swarm is a placeholder, but the caller
announced a cluster port, a DHT and a listen address anyway, pointing anyone debugging
connectivity at a socket nothing opened; and an empty `cors_allowed_origins` logged "restricting
to configured origins" with none configured, when deny-all is the intended default.

**One posture check gained a middle verdict.** The profile ceiling bounds a flood from outside
but never asked whether the node can hold what it admits, and the defaults land exactly on the
external ceiling while allowing eight times `total_memory_limit_mb`. Off loopback that now warns
rather than fails, since reaching it takes every admitted request carrying a full body at once.

## Measurements

Every figure below is **closed-loop** — service time at a fixed concurrency, not an SLA.
See [F2](#f2--an-open-loop-load-generator) for what that costs and what it blocks.

### **The affinity flags, measured**

Recorded 2026-08-09 with `cameodb-bench` against a Linux node in a container (aarch64,
8 cores, 8 shards, `wal_sync = true`), client on the host, three repeats per arm, medians.
Every arm ran from an empty data volume.

| Arm | write ok/s @c16 | write p90 | write p99 | search ok/s @c16 | search p99 |
|---|---|---|---|---|---|
| no affinity at all | 3 339 | 6.57ms | 11.59ms | — | — |
| `writer_core_affinity` only (the default) | 3 375 | 6.63ms | 11.12ms | 5 055 | 8.3ms |
| `+ shard_affine_dispatch` | 2 797 | 10.15ms | 17.39ms | 4 850 | 8.9ms |
| `+ worker_core_affinity` | 2 815 | 9.94ms | 18.90ms | 4 320 | 16.5ms |

The write regression held at concurrency 8, 16 and 32 — 13% to 20% — so it is not an artifact
of one operating point. Pinning was confirmed to have actually taken effect in each arm via
`/_admin/workers` (8/8 workers on their target cores, writers on cores 0–7), not assumed.

**Stages 2d and 2e are a loss as built, and the reason is Stage 2's worker loop, not the
pinning.** A worker awaits `execute` inline, so it carries exactly one operation; enabling
affine dispatch forces `worker_count` from `min(shards × 2, cores × 2)` down to `cores`, which
halves the node's in-flight operations. That would be fine if workers were CPU-bound, but an
operation is mostly spent awaiting the shard writer — the node sat at ~135% CPU of 800%
available during the write runs. Affine assignment also loads workers unevenly where
round-robin does not, which is why the loss persists even at concurrency 8 where 8 workers
should be enough. Searches fail differently: they *are* CPU-heavy (~530% during search runs)
and fan out across every shard, so pinning the driving worker to one core is a plain loss.

Writer pinning itself is free — neutral against no affinity at all — and is what gives the
other two something to align to, so it stays on.

The dense-ordinal placement work was still worth doing: it is what makes the flags
measurable at all, and `xxh3`-based placement was strictly worse than what was measured here
(it left cores empty).

> **Superseded in part, 2026-08-10.** The closing prediction here — that the flags would pay
> off once a worker could carry several operations — was tested and is wrong. The diagnosis
> of *why* the flags lose was incomplete rather than the measurement: see "Worker
> concurrency, measured" below.

### **Worker concurrency, measured**

Recorded 2026-08-10 with `cameodb-bench`, same rig as above (Linux container, aarch64,
8 cores, 8 shards, `wal_sync = true`), client on the host, three repeats per point, medians,
every run from an empty data volume. The host was otherwise idle — a first attempt at this
sweep ran while the machine was compiling and produced nothing but noise.

**How wide should a worker be?** `default.toml`, single writes, concurrency 64:

| width | write ok/s | p50 | p90 | p99 |
|---|---|---|---|---|
| 1 (the old inline loop) | 4 178 | 11.32ms | 29.30ms | 81.75ms |
| 2 | 5 438 | 9.26ms | 18.61ms | 78.78ms |
| 4 | 6 826 | 7.58ms | 11.25ms | 77.08ms |
| **8 (chosen)** | **7 118** | 7.68ms | **10.45ms** | 61.53ms |
| 16 | 6 444 | 7.97ms | 11.42ms | 88.44ms |

**+70% throughput and p90 down 64%** against the pre-change baseline, and the curve turns
over rather than flattening: every width-8 repeat beat every width-16 repeat, and width 8's
worst repeat beat width 4's median. Eight is a measured peak, not the largest value tried.

The width-8 point was then re-measured on the final build — constant compiled in, sweep hook
removed, worker loop refactored to take its operation runner as a parameter — and came back
at **6 901 ok/s median over six runs** (5 690 … 7 079) against the sweep's 7 118 over three.
That is +65% rather than +70% on the same baseline. The two sets overlap and the spread is
wider than the gap, so this is not evidence of a cost in the refactor; it is the honest width
of the measurement. Quote the range, not the best number in it.

The control matters as much as the sweep. At **concurrency 16 the same widths are flat**
(4 293 / 3 906 / 4 023 / 4 156 ok/s, within run-to-run spread), and they should be: the
default pool is 16 workers, so even at width 1 the node can hold every request a closed-loop
client at c16 has outstanding. Width only buys anything once demand exceeds `worker_count`.
Read that as the scope of the win — this is a saturation fix, not a free speed-up.

**The affinity flags were re-measured at width 8, and they still lose.** This is the part
that did not go as predicted:

| Arm | write ok/s @c64 | write p99 | search ok/s @c16 | search p99 |
|---|---|---|---|---|
| default (writer pinning only) | 7 118 | 61.53ms | 6 326 | 5.75ms |
| `+ shard_affine_dispatch` | 5 393 | 141.62ms | 6 298 | 5.78ms |
| `+ worker_core_affinity` | 6 735 | 92.78ms | 5 618 | 8.62ms |

Affine dispatch costs 24% of write throughput with a worker eight operations wide, and the
separation is clean: default's *worst* repeat (6 995) beat every affinity repeat. The affine
and pinned write arms are noisier than the default one and their ranges overlap, so the
ordering *between* them is not resolved here — only that both sit below the default.

So the earlier diagnosis was half right. Halving `worker_count` did hurt, but it was never
the whole story, and the surviving cause is the constraint itself: a job for shard S may only
run on worker `S % worker_count`, so any instantaneous skew across shards leaves workers idle
while their neighbours queue. Round-robin cannot be unlucky that way. Searches confirm the
split from the other side — affine dispatch is *neutral* for them, because searches dispatch
round-robin regardless, while pinning the driving worker costs 11% and half again on p99.

Both flags stay off, now for a reason that has survived a test designed to overturn it.

### **What the audit trail costs, measured**

Recorded 2026-08-10 — and **not on the rig every other figure here comes from**. This ran
natively on the macOS development host, so the absolute numbers are not comparable to
anything else in this document; only the two arms are comparable to each other.

`--mode write --concurrency 64 --duration 20`, security off in both arms so the only variable
is the trail, three repeats each, arms alternated, host otherwise idle.

| `[security.audit]` | Repeats (ok/s) | Median | Within-arm spread |
|---|---|---|---|
| `enabled = false` | 1 803, 1 637, 1 695 | 1 695 | 10.1% |
| `enabled = true`, file sink | 1 753, 1 740, 1 610 | 1 740 | 8.9% |

**The cost is below this measurement's noise floor.** The arms overlap completely and the
median difference (+2.7%) runs the *wrong way* — the audited arm was nominally faster, which
is a statement about the spread and not about auditing. What can be claimed is bounded: on
this host, at this sample size, a difference large enough to matter would have shown, and did
not. That is not the same as "free", and this is three repeats on a laptop.

The design predicts as much. A write costs one `Instant`, one timestamp format and a
`try_send` on the emitting side; the record is then folded into a `HashMap` entry rather than
serialized, so the per-write work never includes the JSON. The 44 171 writes of one run
produced **three lines**:

```json
{"event":"write_stats","index":"bench","ops":16821,"errors":0,"window_start":"…07.212Z"}
{"event":"write_stats","index":"bench","ops":15498,"errors":0,"window_start":"…16.737Z"}
{"event":"write_stats","index":"bench","ops":11852,"errors":0,"window_start":"…26.749Z"}
```

while the `PUT /_config`, the commit, the two `/_admin/workers` polls and the `DELETE` each
kept their own. That ratio — five figures of ingest against a handful of lines — is the whole
argument for rolling writes up, and it is what the file actually contains.

Not measured, and worth knowing before trusting the above: the read path, where a record *is*
serialized per request; and the trail under a workload heavy enough to overrun the queue,
which is the case the `gap` record exists for. Both want the open-loop generator that item 4
already blocks on.

### **Mixed read/write load, measured**

Recorded 2026-08-10, same rig. **Every performance number this repository had published
until now was taken with writes alone or searches alone.** Running them together is a
different machine, and the question it answers — should reads and writes be isolated onto
separate cores? — could not have been answered by any earlier arm.

| workload | alone @c16 | in mixed @c16 | change |
|---|---|---|---|
| writes | 4 074 ok/s, p99 8.5ms | 1 776 ok/s, p99 27.0ms | **−56%, p99 3.2x** |
| searches | 5 880 ok/s, p99 6.5ms | 3 284 ok/s, p99 15.4ms | −44%, p99 2.4x |

Container CPU during the mixed runs sat at **~620% of 800% — one and a half to two cores
idle** while both workloads lost roughly half their throughput. Work is being lost, not
shared, so there is real headroom here.

**It is not a core-contention problem, and core isolation would not fix it.** Three results
say so, and the first was a hypothesis this section set out to confirm:

- **Unpinning the writers changed nothing** (1 758 vs 1 776 ok/s). The theory was that a
  pinned writer returning from fsync cannot resume until *its* core is free, even with other
  cores idle. Measured, and false.
- **Capping the read pool helps a little, consistently**: `search_threads` 16 -> 6 moved
  search p99 15.44 -> 12.49ms and write p99 27.0 -> 23.1ms, and collapsed run-to-run spread
  from 1 477-1 853 to 1 837-1 842. `= 8`, the code default, lands between the two. Bounded
  read concurrency is the mechanism this design already chose over partitioning, and it
  works — modestly.
- **The write path is waiting on disk, not CPU.** With `wal_sync = false` under the same
  mixed load, writes go 1 837 -> 3 416 ok/s (+86%), write p99 23.1 -> 12.1ms, and CPU rises
  to ~724% as searches finally start competing for cores in earnest.

Partitioning cores would take cores from searches — the one workload here that *is*
CPU-bound, drawing ~600% of 800% on its own — to give them to writers that need ~127% and
spend most of it blocked in `fsync`. That is the same trade `worker_core_affinity` already
lost by 11%.

**What actually limits mixed writes is the cost of each commit.** The shard writer already
coalesces: it drains every queued command and merges same-index writes into one redb
transaction, so one fsync serves the whole group. Measured mean group size:

| case | write ok/s | mean coalesced group | implied cost per commit |
|---|---|---|---|
| pure write @c64 | 6 669 | 4.49 | ~5.4ms |
| pure write @c16 | 4 165 | 2.40 | ~4.6ms |
| mixed @c16 | 1 597 | 2.49 | **~12.5ms** |

Coalescing does not degrade under mixed load — 2.49 against 2.40. The *commit* gets three
times more expensive, because tantivy segment reads contend with WAL fsync for IO and page
cache. And the group cannot grow to absorb it: the writer commits whatever is queued at that
instant, and at concurrency 16 across 8 shards only about two writes are ever in flight per
shard.

The obvious response is a **bounded linger before commit** — wait a short, capped interval
for more writes rather than committing the two already queued, amortising a 12.5ms fsync
over 8 writes instead of 2.5.

**It was built and measured on 2026-08-10, and it does not pay. The code was removed.**
Lingering only when the instant drain already found company (so an isolated write never
waits), swept at 200µs / 500µs / 1000µs against a 0µs control, three repeats at c16 mixed
and c16 pure, then six at c64 where it had the best chance:

| linger | mixed write ok/s @c16 | pure write ok/s @c16 | pure write ok/s @c64 (n=6) |
|---|---|---|---|
| 0 (control) | 1 851 | 4 272 | 6 435 |
| 200µs | 1 938 | 4 429 | 6 803 |
| 500µs | 1 782 | 4 299 | — |
| 1000µs | 1 718 | 4 348 | — |

Every arm has a bad repeat and the between-arm gaps are smaller than the within-arm scatter;
at c64 the two distributions overlap almost entirely and the 200µs arm owns the single worst
run of the twelve. Nothing here is resolvable.

The arithmetic says why, and it is the useful part. At c16 the node writes ~1 850/s across 8
shards — 231/s per shard, so **0.046 writes arrive at a shard during a 200µs window**; at
c64 it is still only ~0.18. Worse, the bench client is closed-loop, so it cannot issue the
next write until the current one is answered: the writer would be waiting for writes that
cannot arrive until it commits and replies. **The linger waits on itself.**

A linger can only work where many independent clients hold requests outstanding at once —
an open-loop arrival process. Do not rebuild it from the reasoning above without first
having a workload generator that can produce one; against this harness it is untestable, and
against a closed-loop client it is provably useless. **That generator now exists** —
[F2](#f2--an-open-loop-load-generator), 2026-09-15, `cameodb-bench --rate` with Poisson
arrivals — so the question is open again and is answerable. It has not been asked yet. The remaining honest levers on mixed
write cost are the fsync itself (device, `wal_sync`, WAL placement) rather than how the
writer groups.

## Settled decisions

Questions asked and answered. Two are rejections, kept so they are not rebuilt.

1. ~~**A latency harness.**~~ ✅ Landed 2026-08-09 as `cameodb-bench` (`crates/bench`): percentiles for writes and searches, the node's `took_ms` beside the client-observed figure, and the worker-pool delta over the measured window. Closed-loop, so runs are comparable at equal concurrency rather than being an SLA
2. ~~**Document and default the affinity flags.**~~ ✅ Landed 2026-08-09, and the answer was *no*: see [The affinity flags, measured](#the-affinity-flags-measured). Both stay `false`, now present and explained in `cameodb.example.toml`, `crates/server/cameodb.toml`, `docker/cameodb-docker.toml` and `docs/CONFIGURATION.md`
3. ~~**Give a worker more than one operation at a time.**~~ ✅ Landed 2026-08-10. A worker now carries up to 8 operations, bounded by a semaphore acquired *before* the receive so the channel stays the backpressure signal. Worth **+65-70% write throughput and −64% on p90** where the pool is the constraint, and nothing where it is not — see [Worker concurrency, measured](#worker-concurrency-measured). It did *not* redeem the affinity flags, which was the other reason to do it
4. ~~**A bounded linger before the writer commits.**~~ ❌ Built and rejected 2026-08-10 — no measurable gain at any concurrency tested, and the arrival arithmetic says there cannot be one against a closed-loop client. Removed; the reasoning is recorded in [Mixed read/write load, measured](#mixed-readwrite-load-measured) so it is not rebuilt. **An open-loop load generator was the prerequisite for revisiting it**, and [F2](#f2--an-open-loop-load-generator) landed it on 2026-09-15. The rejection stands on the evidence taken at the time; it is no longer unfalsifiable

---

## Z. The system store, and what it serves — delivered items

### Z1 — A web page cannot use a node without keys

✅ **Done 2026-12-23, for 0.4.0.** Filed as the `Host` check Studio needs before the node serves it. A
node without keys answered any `Host`, so a page using DNS rebinding could read it. Testing that found
a second way in with no rebinding: a browser sends a cross-site `POST` with a form's content type
without asking first, and `POST /api/{index}/document/stream`, which reads a raw body, wrote a
document sent that way with `Origin: https://evil.example`; `/_admin/memory/purge` ran. The JSON
routes and `/mcp` refused it (`415`) already.

**What was built** (`http_server/browser_guard.rs`), asked only while authentication is off, per
request, since a key reload can change that:

- A `Host` that a public DNS name could stand behind is refused, `421`. Accepted: addresses, which no
  rebinding produces; names of one label; `.localhost`, `.local`, `.internal`, `.home.arpa`;
  `bind_address`; and `[network.http] allowed_hosts`. Every host a request names is checked.
- A change carrying an `Origin` that is neither the node's own nor in `cors_allowed_origins` is
  refused, `403`. Reads are left to the browser, which withholds the answer.

**Decided:** not asked with keys on. A browser attaches no key by itself, so a page is refused by the
gate, and a node behind a public name would otherwise need its names listed for nothing. **The cost:**
a node without keys reached by a public-style DNS name has to list it after the upgrade.

### Z2 — The `_system` store and its indexes

✅ **Done 2026-12-23, for 0.4.0.** Two parts, by who has to read them.

**System indexes, in the shards there are.** `shard-<uuid>/_system/<name>/`, an index directory in the
F13 layout, named `_<name>` outside the shard, which no user's index can be. Its documents are placed,
searched and compacted as any index's, so it answers from every node and needs no routing of its own.
Declared, never created by a write. A key reaches it only by naming it: neither `*` nor a key with no
`allowed_indexes`, which reaches every other index, does. `["*", "_notes"]` is how one key reaches
both. With security off it is open, as every index is.

**The node's own settings** (`system_store.rs`): `<first data path>/_system/store.redb`, a table per
kind, only what was changed. Not an index: spread over shards, a node that is down would take some of
the texts with it, and every node needs all of them. Read whole at start and answered from memory;
the file is created by the first edit and opened per write. A damaged one is set aside.

**Changed from the plan:** edits reach every node now. The plan left distribution to
[R3](../ROADMAP.md#r3--changes-reach-every-node) and had health report nodes that differ; but the texts are edited
as an index's descriptions are, and those are the cluster's, not a node's. Smaller than R3 because no
edit is a revocation: a node behind for a moment sends an older sentence. `ClientOp::ApplyEdits`
carries an edit to the peers; `EditsNewerThan` takes what a node missed, asked when a peer connects
and on the schema sweep's timer. The higher revision stands, then the higher node id.

**Rejected:** one private shard per node for both. In a cluster its indexes would answer on one node
only, and the mirror would not cover them.

### Z3 — MCP texts edited without a build

✅ **Done 2026-12-23, for 0.4.0.** An agent's guidance was compiled in, so tuning a sentence took a
build and a restart. Every text now has a name — `instructions`, `prompt.cameodb-orchestrator`,
`tool.<tool>`, `tool.<tool>.<argument>` — and `cameodb mcp list|show|set|restore|reset`, or
`/_mcp/texts` with `node-admin`, changes it on every node from the next request on.

- *The catalogue names itself* (`crates/mcp/src/texts.rs`): the names come from a walk over the tool
  schemas, so an argument added later is editable without a line here.
- *Templates.* The compiled-in texts use the same placeholders an edit may, `{{syntax}}` and the
  node's bounds, so a copied default goes on following both.
- *Checked on save.* Refused: empty, past the kind's size, an unknown placeholder. A query form that
  does not work, a placeholder left out and long instructions are warnings: a sentence saying a
  form does *not* work names it too. The plan had the first of those refused.
- *Asked again when read*, since another version may have saved the edit: one this build cannot send
  falls back to the default, and `list` says why. One of a text this build lacks is kept.

**Decided:** no file the node reads. A release is one binary, so a text is changed through the API
or the client; the client's `--file` only carries a long text to the command.

**Checked:** a node with no edits sends `initialize`, `tools/list` and both prompt answers byte for
byte as the build before; an edit through either of two nodes is sent by both; a node that was down
for an edit and a reset has both after it starts.

**The cost:** a client reads its texts when it connects and is not told of a change
(`tools/list_changed` is not advertised), so an edit reaches it at its next session.

### Z4 — Answer shapes declared, not compiled

✅ **Done 2026-12-23, for 0.4.0.** What an index returns to an agent whose call does not say, set by
the operator with `cameodb mcp shape` or `/_mcp/shapes` (`node-admin`): `fields`, `limit`, `chars`, a
`note`, and whether `describe_index` carries its `hints`. The record `*` holds for every index; an
index's own holds only what differs; each setting is looked up apart, then the default stands.

```json
{ "limit": 10, "chars": 300, "hints": false }                                  // *
{ "fields": ["title", "author", "year"], "note": "One document per edition." } // books
```

- *Z3's store, for a second kind* (`Kind` in `crates/server/src/system_store.rs`): a shape is an edit
  whose text is JSON, in a table of its own, so revisions, history, `If-Match` and the way to the
  other nodes are the same code. `ApplyTexts` and `TextsNewerThan`, never released, became
  `ApplyEdits` and `EditsNewerThan`, which name the kind.
- *The call wins*, and the answer names what was filled in as `defaults_applied`; the values are in
  `describe_index`, once, as `answer_defaults`. Not access control.
- *Not removable:* `errors`, `total_hits`, warnings and truncation marks. The node's bounds hold. The
  HTTP API is unchanged.
- *In a call of several searches* an index says its note once.

**Settled when built:**

- **Whole documents need a way to be asked for** once an index has fields of its own, since naming
  none now means those. `fields: ["*"]`, over MCP.
- **`search_across_indexes`:** `fields`, `chars` and the note are each index's own; one answer has
  one window, so `limit` is that of `*`. The answer is a table when every index has fields, whoever
  chose them.
- **A field the index does not have** is a warning when the shape is set and when it is shown, not a
  refusal: a shape may be written before its index is. It adds nothing to an answer. Where no hit has
  any of the fields set, the search runs again for whole documents, since rows of nothing would read
  as a result.
- **An index's `note` may be empty**, which is none where `*` has one.

**Left out:** renaming and reordering keys, which saves nothing (the envelope is about 45 characters)
and parts the answer from what the tool descriptions say of it; and any template or script language.

**Checked:** with nothing set, an answer has no key it did not have, and is the same again after a
reset; a shape set through either of two nodes is applied by both; each setting gives way to the
call's own, inline or as an argument.

Measured before it was built, on this repository's code index (11,339 rows, 52 fields), four searches
of ten hits: 20,300 characters on average with no `fields`, 11,700 with texts cut at 300, 1,200 with
five fields as a table. `describe_index` returned 18,200, about 40% of it hints. The gain is for calls
that name no fields, on indexes of wide or long documents.

### Z5 — Studio served by the node

✅ **Done 2026-12-24, for 0.4.0.** In four parts.

**Served, 2026-12-23.** Compiled in from `crates/server/studio` and served at `/studio/` from the
node's own port, so no proxy and no CORS. The page is public and holds no data; the key is pasted and
kept for the tab. Scripts and requests only from and to the node, by its content policy. `[studio]
enabled`, left out, follows the profile: off under `external`, on otherwise. Browse (query, filters,
regex, the record beside the table), Schema, and Node (load, memory, storage, refreshed every 10, 30
or 60 seconds or by hand).

**The admin pages, 2026-12-24.** An Agents page over `/_mcp/texts` and `/_mcp/shapes`, for a key with
`node-admin`. Texts: checked as they are typed, compared with the default or a revision, saved against
the revision they were opened at, restored, and marked when an upgrade changed the default. Answers:
what every index answers and where each setting comes from, edited beside a search run as an agent
would run it.

**Its files changed, 2026-12-24.** With `cameodb studio` or `/_studio/files` (`node-admin`), on every
node, with no build and no restart.

- *Z2's store, for a third kind*, with one record for all files: the page and its scripts belong
  together, so a change, a restore and the way to the other nodes take all of them or none. Only the
  files that differ are in it, 512 KB at most, with the ten sets before.
- *Switched off by an upgrade that brings other files*, until an admin accepts them or puts the
  changes into the new ones: a script made for another version's page may fail without a word. The
  fingerprint of the compiled-in files is in the record, so a version with the same files changes
  nothing. `custom.css`, compiled in empty and loaded last, is not part of it: a change of looks goes
  there and stays through upgrades.
- *Switched off when keys come*, if no key made them. Whoever could reach the node without keys could
  leave a script there that is later handed every user's key.
- *Not editable:* the content policy, and `/studio-builtin/`, which serves the compiled-in files
  whatever was changed.

**A page for them, 2026-12-24.** "Studio" in the sidebar: what is changed and whether it is served,
each file compared with the node's own, the earlier sets, and accept, restore and reset.

- *`custom.css` alone is edited there.* A script is written in an editor and tried before it is sent,
  so the page gives the `pull` and `push` commands for the rest.
- *What is typed is shown in that window only*, on every page of it, until it is saved. At
  `/studio-builtin/` nothing is put on, so a style that hides the page can be mended there.
- *Read only while changed files are switched off.* Saving it would send the others along and so
  accept them without a word.
- *Shown in colour by a script of its own*, `code.js`, there and for the agents' texts: a text field
  over the same text in colour, so that undo, selection and keys stay the browser's. Only Tab, Enter
  and a closing brace do more, to indent. An editor library would be larger than all of Studio.

**Checked:** a set of the largest size with ten before it reaches a node that was down; two builds
with different files on one data directory, forth and back; a folder pulled from one version refused
by the other.

**Left out:** saved columns and filters for an index, and searches shared between users. Both would
go in this store or a system index, after 0.4.0 if they are missed.

*Since [Z8](#z8--the-console-apart-from-studio) the pages for the node, the texts, the answers and
the files are in the Console, and `/studio-builtin/` is gone.*

### Z8 — The Console, apart from Studio

✅ **Done 2026-12-27, for 0.4.0.** Studio had grown to two things: a place to search, for everybody
with a key, and the pages an admin manages the node on. The second is now a page of its own, the
Console, at `/console/`.

- **Studio** keeps search, filters, records and schema as they were. Its *Overview* takes the place
  of "Node & connect": status, cluster, documents and storage, every index with its size, and the
  commands that connect an agent or a script. It asks no admin route, so it reads the same with any
  key.
- **The Console** has *Node* (load, memory, storage, shards, workers), *Agents* (texts and answers)
  and *WebUI* (the files Studio is made of). It opens for a key with `node-admin`; another is told so, and
  stays in the tab for Studio.
- **Which of the two is of use to a key** is in the health answer it gets (`pages`), and each links
  to the other by that, at the bottom of its sidebar. A key that cannot manage the node sees no link
  to the Console, and a node without Studio shows none to it. The link is the Console's only way to
  Studio: index names there are plain text.
- **The Console is always the compiled-in one.** A changed Studio cannot take it along, so it is
  where such a Studio is mended, and `/studio-builtin/` is not needed. `custom.css` styles Studio
  alone; the Console wears it only while it is typed.
- **A switch of its own**, `[console] enabled`, read as `[studio] enabled` is: off under `external`,
  on otherwise. Without Studio, `/` leads to the Console. The posture check covers both.
- **One line between blocks**, edge to edge, in place of boxes with gaps, at every width of the
  window. What both pages share is in `crates/server/ui`.
- **The node by its label**, with the short name beside it, `label (NAME)`: `node_label` in the
  health answer. A label could be set before and was only printed at start.

Two faults found on the way, both older than the split. An answer to a key given before took away the
one given since, so a second key entered before the first was refused was lost. And in a narrow
window the node's workers had no height.

**Checked:** both pages driven in Chromium, WebKit and Firefox on a release build, with a key that may
search and one that may manage, on nodes without Studio, without the Console, and without the admin
routes and MCP; every page at four widths, dark and light; and both on a cluster of three with one
node stopped.

**Later:** pages for keys, tenants and the audit log.

## AA. Pre-0.4.0 whole-code review — delivered items

The open items are in [ROADMAP.md](../ROADMAP.md#aa-pre-040-whole-code-review--partial).

### AA1 — Nine defects in what 0.4.0 carries

✅ **Done 2026-12-25**, one commit each with a test, filed and fixed together. All nine are in 0.3.11 as
well.

- **A short query stopped a node.** The nesting limit (64 levels) was counted by a scan that took any `"`
  or `[` for the start of a phrase or a range, where the grammar does so only at the start of a value.
  After `x"` it stopped counting, and 4,000 brackets overflowed the stack and ended the process.
  `nesting.rs` counts what the grammar nests, before and after the rewrites, and `parse_lenient` is the
  only way to the grammar. *Checked:* 250,000 random texts, each beginning of each, against the open
  groups the grammar itself reports. *A smaller limit was no answer:* the count was wrong, not the
  limit.
- **A cluster's search lost its marks.** There were two merges, and the one in use by default
  (`enable_streaming_search`) left out `_discarded_clauses`, `_approximate_sort` and
  `_narrowed_default_fields`, so MCP returned the hits of a query it would have refused on one node.
  One merge now; the setting is read and changes nothing.
- **`CAMEODB_SECURITY_ENABLED=on` turned authentication off**, as did any misspelling. A switch that says
  neither on nor off now stops the node at start.
- **An HTTPS node whose port was taken kept running** and served nobody. One listener, bound first.
- **Keys could not be suspended while the node shed load**, by the very backlog a key was causing.
- **`data load --id X --recreate` rewrote the schema**: ghost fields became plain ones, and `paths`,
  `expand_dots` and `learned` were lost, after the documents were deleted.
- **The audit record of an MCP batch** named one index and no query.
- **A shell `delete books --query` with nothing after it** offered to delete the index.
- **`GET /_indexes` asked every node** and kept one answer, possibly another node's.

**Two things the fixes brought out.** With the marks kept, an answer shape (Z4) naming a field its index
lacks had every agent search of that index refused on a cluster, as it already was on one node,
though setting it says the field "adds nothing": such a note is now overlooked where the shape named
the field. And a field just learned from a document was reported missing by the nodes that had not
heard of it, for under 3 s on two nodes: a field to return is reported only when no node has it,
while a dropped clause is reported when one node dropped it, as that node's hits are the wrong ones.

### AA2 — Two queries answered with the wrong status

✅ **Done 2026-12-25.** Both were checked on a running node, and both were there before the cycle.

- **A `NOT` after an escaped bracket or space was a `500`.** `NOT \(NOT cat:` cut the text backwards and
  panicked; the panic was caught and the node went on. The rewrite reads AA3's lexer now.
- **A refused query was a `200` with no hits** on an index that only some of a node's shards hold: a shard
  with nothing of the index counted as one that had run the query. The shard says `holds_nothing`, and
  the refusal is decided among those that hold it.

### AA3 — The query text read by one lexer

✅ **Done 2026-12-25.** Seven passes found phrases, names, values and operators each by a scan of their own.
`title:'a NOT b'` became `title:'a -b'`, for a delete by query too; `5" pipe NOT steel` matched nothing;
a line break became part of a field's name. `lexer.rs`, grown from the scan AA1 wrote to count a
query's depth, answers pieces with their places in the text, and every pass reads those. *A `'` inside a
word* (`don't`) is part of the word, as the grammar has it. *Checked* by 20,000 generated texts of
quotes, escapes, brackets and operators through every pass, and by named cases against the grammar.

### AA4 — Answers that say less than the node knows

✅ **Done 2026-12-25**; the copies it named are [AA13](../ROADMAP.md#aa13--the-copies-aa4-to-aa8-left).

- **MCP described one node and searched all of them.** `list_indexes`, `describe_index` and
  `get_catalog_stats` read the cluster's listing, and say in `_warning` when a node gave no part of it.
- **`search_across_indexes` with sorts that differ** merged under the first one. It is refused, and
  `schema_divergence` is carried into the answer.
- **A misspelt option in an HTTP search was ignored.** It is a `400` that names the key. The types that also
  travel between nodes stay lenient, so nodes of two versions still understand each other.
- **`validate_query` contradicted the parser it calls**: a phrase holding a `(` was "unbalanced" beside
  `parses: true`.
- **The SDK dropped fields the node sends**, `degraded` among them, which says why health is yellow. Its
  answers keep in `about` what they have no field for.
- **A malformed JSON-RPC request** was answered with an error inside an error, without its id.

### AA5 — The cluster says what is confirmed

✅ **Done 2026-12-25.** N11, one way to reach a peer, stands.

- **A send with no answer was reported as never sent**, and a single write was sent again while the first
  might still run. It is "not confirmed", and not sent twice.
- **An index delete went to the peers met since this start.** It counts the members not met again yet, and
  names them as not having confirmed.
- **The first write to a new index lost its request's clock** while the peers were asked for a schema.
- **A node whose shards all failed ended the whole cluster's search.** One rule now says whose fault an
  error is.
- **The cluster's listing dropped what a node's has.** `node/listing.rs` merges by adding up counts and
  keeping everything else, so a key a listing gains needs no change there.
- **A shard with no known owner, or a coordinator that did not answer,** was a `500`. It is a `503`, and says
  which.
- **A job was counted after it was sent**, so one done first left the count admission reads one too high
  for good.
- **The broadcast counters** were shown nowhere; `/_admin/workers` has them.
- **A schema read on the actor's lane** did not ask the peers, as the worker's lane does.

### AA6 — A key file is validated, then written

✅ **Done 2026-12-25**; what it named as cost and structure is AA13.

- **A change was written, loaded, and put back if the loader refused it**, so a node that stopped in between
  did not start again. The loader reads the configuration with the change made in memory
  (`PlannedFile`), and only then is the file written and the ring it built put in force. There is
  nothing to undo, and the delete of a tenant takes the same way.
- **The file's shape was defined twice**, and a hand edit the loader refuses was written over without a
  word. `KeyFile::parse` is the one reader; such a file is a `409` with the loader's reason.
- **What a caller may grant, checked before the lock.** Read again, a tenant or a group widened between the
  check and the mint ends where minting first and widening after would, which is allowed. One case did
  not: a tenant deleted in between was made again with a default scope nobody had checked. The store
  checks that under its lock.
- **A scope entry no index can match** in `allowed_indexes` or `read_shares` is a warning, as files that hold
  one load today.

### AA7 — One place for what a route is and how it refuses

✅ **Done 2026-12-25** as far as a client sees it; the rest is AA13.

- **A page on a configured origin** could not send `If-Match` or `MCP-Protocol-Version`, nor read
  `Retry-After` and `ETag`.
- **A refusal is JSON wherever it is made**: at the door, and for a body that cannot be read, which is `400`
  and was `422` in part.
- **A coordinator that does not answer** is a `503` that says nothing was done, from every route that changes
  the whole cluster; it was a `500` in five of six.
- **The banner's count of tools** was written by hand, and is gone.

### AA8 — Storage: sizes, recovery and reading rows

✅ **Done 2026-12-25** for what was wrong; the copies are AA13.

- **`index_size_bytes` left out files**, the field norms and the delete files, in the listings, a merge's
  before and after, and a tenant's byte quota.
- **The WAL replay ran whole inside the damage gate**, so a panic of Tantivy's marked a sound redb file
  damaged. Only the reads are inside. *Checked* with a directory that panics.
- **A registry that cannot be read was "no such index".** It is the error it is.
- **The warm-up order** read a directory for each comparison.

### AA11 — What the documents and comments say

✅ **Done 2026-12-26.** Every document and README was read against the code: routes, defaults, environment variables
and links by script, the rest by reading. What was wrong fell into four kinds.

- **It described a design that was not built, or no longer is.** ARCHITECTURE.md and ADR 003 had storage behind
  `spawn_blocking` and shards as actors; the crate READMEs had a ring of nodes where the ring is of shards, writes
  that are broadcast, a quorum, a comparison every 30 s, and code samples that call functions that do not exist.
  The READMEs of `storage`, `server` and `cluster` are rewritten, 2,351 lines to 1,138. The sample in the storage README
  was compiled and run.
- **It would have led someone wrong.** `delete <index>` was said to ask first, which only the shell does; a TLS key
  owned by root with mode 600, which the packaged service cannot read; a restart to renew a certificate, where a
  reload does it; dates written alone as if they were periods, where each is one instant; disk and memory thresholds
  with error messages the node has never had; a sort per index in one search of several, which is refused; a last
  line of a stream that a client would take for a hit; schemas that differ for a moment, called a split that needs a
  reindex; keys for a portal set up without an admin key, on which the node refuses every key it is asked for.
- **Its remedy made things worse.** For a cluster member with a damaged `metadata.redb`, DEPLOYMENT.md and the node's own
  message advised to start it on an empty directory. Tried on three nodes: the cluster refuses such a node, and the
  documents in the directory set aside are nowhere else. Its own backup of the file works, and so does a copy from
  another member stopped cleanly; both now say so.
- **It was missing.** `metrics` and `grep` in the MCP reference, `--api-key-file` and nine environment variables,
  what `mcp`, `studio`, `keys`, `tenants` and `groups` are on the command line, the errors an MCP client sees.

Three texts an agent reads changed with it: a field learned from a document stays unsearchable until the schema marks
it indexed **and the documents are loaded again**, where they said a schema change was enough; and a sort on text is
approximate only when the field is not `sortable`.

In the code, that message and one example of `cameodb --help` changed, and two scripts: `init-cluster.sh` started its
node on the default port whatever port it was given, and `health-check.sh` expected an answer the search has not given
for long. The rest are comments: those on the wrong item moved to theirs, those that said a release build aborts on
a panic corrected, and those of removed parts removed. What the documents claimed and the code does not do is
[AA19](#aa19--settings-that-nothing-reads-and-three-commands-that-need-client); two faults of the code found
by checking them are [AA20](#aa20--a-member-without-its-metadata-serves-its-own-shards-as-if-they-were-all)
and [AA21](#aa21--a-delete-by-query-judges-its-limit-on-the-nodes-that-answered).

### AA12 — The checks before 0.4.0 is cut

✅ **Done 2026-12-25**, at `4144797`: the code with Z1–Z5, OB32–OB34 and AA1–AA8. The version still reads
0.3.11, so the release build repeats the host suites, as RELEASE-CHECKLIST says.

- **Tests:** `cargo test --workspace`, 1,834 passed, none failed. Each of the 40 commits since `ae78850`
  compiles by itself, tests included, without a warning.
- **Suites:** deps 9, posture 47, auth 118, provisioning 162, tls 9, remote-sources 5, artifact 17 with
  one skip (position independence), provisioning-linux 40 on an arm64 DEB of that code, cluster 59/59
  on an image built from it.
- **Upgrade of one node from the 0.3.11 image,** after a clean stop and after a kill during bulk writes:
  59,000 documents in three indexes — rewritten, deleted, routed by a field, with a ghost and a json
  field — read back one by one and equal; 16 queries count the same; the schemas are the same; a deleted
  index stays deleted. Of 92,440 writes acknowledged before the kill, none is missing.
- **Upgrade of a cluster, one node at a time:** three 0.3.11 nodes replaced in turn. At each step every
  node took bulk and single writes and a new index, and all three gave the same count, page, metrics
  and listing.
- **Against the 0.3.11 image,** four rounds in alternating order, medians. One node on 8 cores, the client
  outside the container:

  | Arm | 0.3.11 | this code | |
  |---|---|---|---|
  | single writes, concurrency 16 | 2,475/s | 2,412/s | −2.5% |
  | bulk of 4,000, concurrency 8 | 263,874 docs/s | 262,445 docs/s | −0.5% |
  | search over 500,000 documents, concurrency 12 | 1,292/s | 1,282/s | −0.8% |

  Three nodes, `cluster_probe.py`'s loads through every node at once, eight rounds with each image first
  as often as the other, each node on a disk of its own (6 GB on a loop device):

  | Load | File system | 0.3.11 | this code, with AA14 | |
  |---|---|---|---|---|
  | single writes | ext4 | 1,390/s | 1,409/s | +1.4% |
  | bulk of 30 | ext4 | 199/s | 200/s | +0.4% |
  | single writes | XFS | 1,315/s | 1,380/s | +4.9% |
  | bulk of 30 | XFS | 200/s | 198/s | −0.8% |
  | single writes | memory, four rounds | 5,339/s | 5,351/s | +0.2% |
  | bulk of 30 | memory, four rounds | 2,129/s | 2,127/s | −0.1% |

  No difference shows: on ext4 the rounds of the two images cover the same range, 1,359–1,439/s and
  1,380–1,435/s, and on XFS both spread by about 25%. Flushes per operation are the same (1.86 and
  8.4 on ext4). Searches, over four rounds: 3,669/s and 3,646/s, −0.6%.

  This entry first said that a cluster's writes were 5% slower and bulks 5.4%. That was four rounds on
  Docker volumes, which are btrfs on the machine used, and there every version runs at one of two
  speeds, near 1,600 or near 1,200 writes a second, for a round at a time. Four rounds of that do not
  tell versions apart. The one-node figures above come from the same kind of volume. **A write
  benchmark belongs on ext4 or XFS,** which are also what to run the database on.

Not run: Windows, an amd64 package, and `remote-sources` on musl. They belong to the release build.

### AA14 — A node its peers could not find

✅ **Done 2026-12-25**, `37a9ca1`. Found while looking for a difference AA12 had measured: in one round the
cluster refused every write to a new index with `503`, "remote orchestrator for node … not found",
and every node's health said `green`.

- **Cause:** a node dialed its seeds right after `listen_on`, which only starts the listener; the address is
  known when the swarm is first driven. With a connection up before that, identify told the peer an
  empty address list. A peer cannot route to a node without an address, so its lookup of the node's
  orchestrator found nothing until identify ran again after its five minutes. The cluster failed when
  both peers were told none; with one of them told, the other finds the node through it.
- **How often:** of clusters of three started together, 1 of 268 on this code before the change and 1 of
  1,157 on 0.3.11, which has the same fault. That one refused writes for 299.5 s.
- **Change:** the start waits for the listener's address, five seconds at most, and then dials; and
  identify pushes a change of the listen addresses to the connected peers.
- **Checked:** a test in which a peer is met before the node listens fails without the push. In
  containers, a node restarted over and over with a seed list of 61, which widens the window: 4 of 89
  introductions without an address before the change, 4 of 38 on 0.3.11, 0 of 162 after it. The cluster
  suite passes, 59 of 59.

What was seen beside it, an identity sent in the wrong field and a health that does not see such a peer, is
[AA15](#aa15--what-a-node-says-of-itself-and-health-of-its-peers).

### AA15 — What a node says of itself, and health of its peers

✅ **Done 2026-12-25**, `0d2403c`, `4eabc05`, `a0e5dfe`, `55682a1`, and `3aa0dc5` for the first half. Found with
[AA14](#aa14--a-node-its-peers-could-not-find).

- **The node's name and UUID went out in the wrong field.** `identify::Config::new` takes the protocol version
  first and was given the agent string, so the code that takes a peer's UUID from it never ran and each UUID was
  looked up in the DHT. The UUID is now derived from the peer id of the connection itself, and the agent is
  `cameodb/<version>`.
- **Health said `green` when a connected peer could not be found.** It counted connections. What
  [AA17](#aa17--one-link-per-peer-which-owes-an-exchange-until-it-is-answered)'s link knows is what health says
  now: a connected peer whose last exchange failed, or has had no answer for 5 s, is under `nodes_not_ready`
  with the reason, and the status is `yellow` until one succeeds. A request that does not find a peer's
  orchestrator owes the peer an exchange, so it is looked for, and named, until it is found.
- **Three local ticks are deadlines set by an event.** The seed check is set by the start and by the loss of the
  last peer, not every 5 s; the audit totals by the first record after a flush; the MCP session sweep by the
  first idle timeout to run out, where a session could outlive its own by up to a minute.

Two faults came out of it, both in 0.3.11 too:

- **The audit's write totals waited for a quiet moment.** The writer looked at its clock only when it found the
  queue empty, so with the queue kept full the totals were not written.
- **A node left alone did not find seeds that came back at other addresses.** The resolver kept what a name led to
  for as long as its DNS record said, ten minutes in Docker, so the redials went to where the seeds had been:
  not found in 60–90 s, now in 0.6 s and 6 s. In a cluster of two, losing the one peer is enough. Names are
  looked up at every dial.

**Two and four nodes.** The cluster suite takes `CLUSTER_SIZE`: two is where the mirror
([V](../ROADMAP.md#v-cluster-ha--replication-the-two-node-mirror-and-elasticity--partial)) will start, and four a common small cluster. It has a phase in which every
node but the last comes back at another address. One of its checks was wrong after this change and is corrected: it
took the first change in health for the loss of a frozen peer, and health now names the peer 9 s before the
connection is given up, 25 s after the freeze.

- **Checked:** the suite with two nodes (70 checks), three (71) and four (71). With the registration of one node's
  orchestrator delayed by 15 s, the other two name it until it is found; the code before said `green` on all
  three while every first write got `503`. An upgrade from 0.3.11 node by node passes its 64 checks, and one
  new node beside two of 0.3.11 is in sync.

**Not covered:** a request already waiting on a peer when it freezes waits up to 20 s for its `503`, two tries of 10 s.
Those that start once the peer is counted lost are answered at once.

### AA16 — An index created while a node's ring was partial

✅ **Done 2026-12-25**, `ce68282`. Found by freezing one of three nodes for 7 s while a new cluster exchanged its
shard maps, to see what the periodic pull still repairs.

A node pushes its map to a peer when they connect, unconfirmed, and pulls the peer's with 5 s to answer. A
peer that stalled for longer at that moment was connected and had given no map, and the node went on without
its shards: 8 of 12, and `green`, since health counted connections. Seen on this cycle's code; V1, which the
second half needs, is in 0.3.10 and 0.3.11 too, which were not run. In that state:

- **It created an index and took writes by a ring its peers did not share.** An id the whole ring gives to
  the missing peer was stored on a shard of its own; the ids it forwarded were refused by the node that got
  them, which does check. 300 ids written through it and again through a whole node counted 342–363
  documents, in every one of six clusters, and the copies stayed.
- **Then the pull that should repair the ring ended the missing node.** Up to ten seconds later the periodic
  pull brought the shards, but an index existed by then, and
  [V1](#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data) took a node whose shards it
  never knew for a newcomer. It was refused, told to stop, and stopped, exit code 1: 12 of 12 clusters.

Only a cluster being formed was exposed. A restarted node starts from the map it saved, and with an index in
the cluster no shards are added.

- **Change:** an index is created only when every node taking part has every member's map: it came from the
  member itself, which may say it holds no shards (`num_shards_init = 0`), or its shards are on the ring. The
  node creating the index, by a first write or by `PUT /_config`, checks itself, and each peer checks itself
  when it is asked; one that lacks a map answers "not now", a `503`. What the ring lacks is sent to the
  orchestrator with the ring. Health is `yellow` while a connected peer has given no map, and names it under
  `nodes_not_ready`.
- **Not a check on every write.** One was planned and left out: a write to an index that exists needs none,
  since no index can exist beside a partial ring, and it would let any node that connects to a healthy
  cluster stop its writes until it is refused.
- **Checked:** the same freeze, 116 clusters, 10 of them with a partial ring: every first write and every
  declaration was refused with `503` through the partial node and through a whole one, each ring was whole
  within 9 s, all three nodes kept running, and 300 ids counted 300. The first write after a normal start
  waits no longer (85 starts each way: a median of 6 ms against 7–9 ms before). An upgrade from 0.3.11 node by
  node, with a new index created at each step, and the cluster suite, 59 of 59, pass.

### AA17 — One link per peer, which owes an exchange until it is answered

✅ **Done 2026-12-25**, `a38c933`. What [N15](../ROADMAP.md#n15--per-index-state-and-node-state-each-with-one-owner)
asked of the shard-map sync, and what makes
[AA18](#aa18--no-periodic-pull-and-no-periodic-sweep) possible.

A peer connecting, or this node's shards registered, started one of five exchanges: a push and a pull with
five tries, a query with a push and a fallback push, a schema sweep of every peer after 2 s. Each gave up on
the first timeout, and no event asked again; the 10 s pull and the 30 s sweep were there for that. An edited
MCP text that a connected peer could not keep was reported as missed and not sent again.

- **Change:** one state per peer (`cluster_coordinator/link.rs`): connected or not, and which of three things
  it is owed — the shard map, the schema records, the edits of MCP texts, answer shapes and Studio files. An
  event only marks a debt: a peer connecting owes all three; this node's shards registered, a schema change, a
  drop or an edit that did not reach a connected peer owe one. One parked task per debt settles it with that
  peer alone, and leaves both ends the same: the peer's answer means that it has applied what it was given,
  and a drop the peer missed is finished on it, where before only the peer's own sweep did. A failed exchange
  is run again after 100 ms, doubling to 5 s, until the peer answers or is lost; a debt marked while its
  exchange runs is not settled by it; a connection that ends takes its exchange with it. It uses the messages
  0.3 answers, and still answers those it no longer sends.
- **Whose word counts.** A node's own map decides which shards it holds; another's fills in only an owner
  nothing is known of, and never a shard this node holds. A merge no longer marks its sender as connected,
  which let a map that arrived after the connection had closed bring a lost peer back.
- **A refused node was told once**
  ([V1](#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data)). Found while building this,
  and the same on 0.3.11: each member told a node it refused once, for as long as the member ran. The node
  stopped; started again on the directory it now had, it was told by nobody, reported `green` with 12 of 12
  shards, and 300 stored ids written again through it left 101 stored twice. A service that restarts a failed
  node, as the packaged Linux one does after 10 s, was enough. The refusal is now the answer to the node's shard
  map, on every connection and confirmed, and such a node is owed nothing else.
- **Checked** with both timers set to a day, so that nothing but the link was left: one of three nodes frozen
  for 7 s in the first exchange, 0 of 117 rings stayed partial, against 4 of 78 without the change, and the
  slowest was whole 0.6 s after the node was back; an edit a connected peer could not keep reached it 3.0 s
  after it could, against never; a drop and an edit made while a peer was lost were on it within 0.3 s of the
  cluster being whole; the refused node stopped on each of three starts. The cluster suite passes with the
  timers and without them, 60 of 60 each, with the refused node started twice as a new check. An upgrade from
  0.3.11 node by node passes its 64 checks, and one new node beside two of 0.3.11 settles every link at the
  first try. First writes after a normal start take a median of 4 ms, against 6 ms (87 and 93 starts).

**The half second after a start.** AA17 was filed with a note that in one start of ten a node loses a peer it
has met and meets it again 0.5 s later. That was wrong: in 161 starts no connection closed. Two nodes had not
met yet: the one that listened first dialed the other too early and was refused, the other dials only the seeds,
and the DHT introduces the two half a second later. That is so in about half of the starts of three nodes at
once (50 of 101, with this change and without it); a third node that has met both says `green` meanwhile. An
index creation in that time answers `503`, as [AA16](#aa16--an-index-created-while-a-nodes-ring-was-partial)
made it, and nothing has to be repaired. Once the last two meet, the ring is whole on every node within 6 ms, as
before.

### AA18 — No periodic pull and no periodic sweep

✅ **Done 2026-12-25**, `57f703c`; the hang-up it uncovered, `74b673a`. Every node pulled every peer's shard
map each 10 s, since [OB20](#ob20--a-fresh-cluster-can-keep-a-partial-ring-and-nothing-repairs-it) in 0.3.5,
and compared all its schema records and edits with them each 30 s. After
[AA16](#aa16--an-index-created-while-a-nodes-ring-was-partial) and
[AA17](#aa17--one-link-per-peer-which-owes-an-exchange-until-it-is-answered) all the two timers did was to mark
every peer as owed. Both are gone. What still runs on a clock is a deadline set by an event, libp2p's own
upkeep and the 10 s liveness ping, since nothing but a clock notices silence; ARCHITECTURE.md lists them.

Setting the timers to a day and looking for differences that then stay showed what only they repaired:

- **What a node cannot tell a peer itself.** With node1 and node3 cut off from each other and node2 reaching
  both, a drop and an edit made through node1 never reached node3. A node that takes in news now owes it to
  its other peers, and a node that drops an index tells those it reached which it missed. The same split: on
  node3 at once. A lost peer may have been in the middle of telling the others, so losing one makes those
  that are left compare.
- **A change whose client hung up.** It ran as part of its request and stopped between two nodes. This is a
  fault of 0.3.11 too, and there the timers did not cover it: 7 of 60 schema changes were left on some nodes
  only, for the 60 s that the change keeps its reservation, and 2 of 60 deletes that keep the schema for good.
  A change to several nodes now runs on a task of its own: 0 of 60 and 0 of 60.
- **The reconcile of learned fields gave up** after 30 tries, some 13 minutes. It now ends when the nodes agree;
  with a member away it waits for a peer to connect. It says so once, after 5 s, where it warned at each try.
- **Edits are compared both ways in one exchange**, and only what the other end lacks is sent.

Quiet connections stay open without a limit. The limit was 300 s, and libp2p's identify exchange repeats
every five minutes, so it was met by a narrow margin only; no connection was seen to close, with the limit or
without it, in 660 s.

- **The safety net is in the cluster suite**, 69 checks: a cluster formed with one node held up for 7 s, a drop and
  an edit made while a node is frozen, changes whose clients hang up, and at three points a comparison of every
  node's shard map, schemas and edits. The code before this, with its timers at a day, fails it at the changes whose
  clients hung up.
- **Checked:** the suite, 69 of 69. A node killed in the middle of 60 schema changes left one half-made; the
  nodes agreed 72 s after the kill, against 77 s on 0.3.11: the reservation runs out after 60 s, and the next
  try finds it gone. In 660 quiet seconds no connection closed, no peer was lost and every write was taken. An
  upgrade from 0.3.11 node by node passes its 64 checks, and one new node beside two of 0.3.11 is in sync at the
  first try. Idle with 1,000 indexes, a node sends 6 KB a minute, against 0.7–1.1 MB.

**Not covered:** a node that dies in the middle of a delete that keeps the schema. No record says that the documents
were to go, so nothing can finish it; its client got no answer, and has to send the delete again.

### AA19 — Settings that nothing reads, and three commands that need `client`

✅ **Done 2026-12-26**, `9d1b70f`. Found the same day with [AA11](#aa11--what-the-documents-and-comments-say), comparing
each setting in CONFIGURATION.md with what reads it.

- **Eight settings were accepted and changed nothing:** `[node] zone` with `--node-zone` and `CAMEODB_NODE_ZONE`,
  `[storage] disk_usage_threshold_percent` and `wal_segment_size_mb`, `[search] enable_streaming_search` and
  `enable_early_termination`, `[network.cluster] bootstrap_peers`, and `[network.cluster.messaging]
  max_concurrent_requests` and `connection_pool_size`. An operator who set a disk threshold believed the node
  watched the disk. They are gone. A file that sets one still starts the node, which runs as it did with it, and each is
  named with its reason on the console at startup and by `check-config`, which does not fail for it.
- **`cameodb keys`, `tenants` and `groups` answered `Unknown option`.** The server binary held a list of the client's
  commands that had not followed them; it takes the list from the client's grammar.
- **Refused at first, ignored since `61a853a`**, the same day. The config file 0.3's packages installed sets five of the
  eight, so a node that kept its edited file would not have started after the upgrade, for settings that never did
  anything. The four that moved to `[limits]` are still refused: there a value would be lost.
- **Checked:** the file 0.3's package installs starts a node unedited; three nodes of 0.3.11 with their own config upgraded
  one at a time, 65 checks.

### AA20 — A member without its metadata serves its own shards as if they were all

✅ **Done 2026-12-26**, `191e9d6`. Found the same day, checking the advice given for a damaged `metadata.redb`
([AA11](#aa11--what-the-documents-and-comments-say)), and reproduced on three nodes with an index of 30 documents:
node3 without the file took its peers' 8 shards for a stranger's, by
[V1](#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data)'s rule for a newcomer, and served its
own 4. Its health was `green` with 3 of 3 nodes, a search through it found 9 of the 30, and writing the 30 again
through it stored 21 a second time.

- **It does not start.** A clustered node whose shards hold an index and which has no `metadata.redb` refuses, and
  names the file, the index and the remedy. The same experiment now ends there, and with its own file put back the
  node finds all 30 again. Without an index in its shards it starts as before, since a member with nothing to lose is
  one the cluster can take in.
- **A refusal is seen.** A connected node whose shards this one leaves out is under `nodes_not_ready`, and the status is
  `yellow`. It covers what the first rule does not: a file that is there and knows nobody, and two clusters that each
  hold data and meet.
- **Not done: taking the map from the peers.** They do list a node's shards, but a new node lists those of everyone it
  has met just as well, so such a list does not prove that the node belongs.

### AA21 — A delete by query judges its limit on the nodes that answered

✅ **Done 2026-12-26**, `e596fd1`. Found the same day while API_REFERENCE.md was checked
([AA11](#aa11--what-the-documents-and-comments-say)), then reproduced: with the file of one shard in six damaged, a
delete by query removed the 80 documents the other five had counted, and nothing compared the missing part with
the limit.

- **A count that is not whole deletes nothing.** Without `confirm` it answers `503` with `"code":
  "delete_count_incomplete"`, naming the nodes and the number of shards, also where the rest matched nothing.
- **`confirm` deletes without the whole count**, and the answer is `"complete": false`. A `dry_run` counts what it can.
- **The price:** while a member is down, or an index's file is damaged on a shard, a delete by query needs `confirm`.
  Deletes by id do not.

### AA22 — A refused node that had gone kept the cluster from creating an index

✅ **Done 2026-12-26**, `af2a625`. Found the same day by the cluster suite, run for
[AA20](#aa20--a-member-without-its-metadata-serves-its-own-shards-as-if-they-were-all): one check of 71 failed with three
nodes. Looking into it found two faults in what follows a refusal
([V1](#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data)).

- **The members went on asking the refused node, every time.** It was kept out of the ring and the registry, not out of
  the peers a broadcast and a canvass ask. After one refusal every search named a failed node and shard, with all
  documents found, and every new index was a `503`, until each member was restarted, with health `green`. Reproduced on
  the 0.3.11 image too. The suite rewrote documents after the refusal and never created an index.
- **A newcomer that stopped before a member had its map was waited for without end.** This is what the suite met,
  once in three runs; it did not come in 60 newcomers on one machine. It stops at the first refusal, and the member that
  had not got to its map yet took it for one of a cluster being formed, for which no index is created
  ([AA16](#aa16--an-index-created-while-a-nodes-ring-was-partial)), and saved it with the members. While an index is held
  a node like that would be refused, so it is counted as refused when its connection ends.
- **In the suite now:** an index created and deleted through every member after the refusal, and every count of documents
  asks for an answer with no node or shard missing. Both fail on the code before.
- **Checked** with AA19 to AA21 in it: every test of the server, and the cluster suite with two nodes (71 checks, one
  skipped), three (72) and four (72), none failed.

**Not covered:** members that do not agree on the refusal,
[AA23](#aa23--members-do-not-always-agree-on-refusing-a-new-node).

### AA23 — Members do not always agree on refusing a new node

✅ **Done 2026-12-26**, `a4b970a`. Found the same day with
[AA22](#aa22--a-refused-node-that-had-gone-kept-the-cluster-from-creating-an-index).

A member refuses a node with shards it never knew while it holds an index
([V1](#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data)), on the ground that schemas are the same on
every member. They are not: a declared index is on all, one made by a write on those its documents went to. With one
document in the cluster, the member without it took the refused node in: after one start it counted 3 nodes and 9 shards
where there were 2 and 6, and a restart did not change it.

- **A refusal binds every member.** The one that refuses owes the others the names (`NodesRefused`), as a fourth thing a
  link settles ([AA17](#aa17--one-link-per-peer-which-owes-an-exchange-until-it-is-answered)). One that holds no index drops what it took and passes the refusal on to the node. One that
  holds an index goes by its own map, in which the node may be a member with documents.
- **A node taken in is shown to the others.** The word can come before the node does: 4 to 10 times in 50 starts, for each member.
  And a node may never reach the member that would refuse it, which 30 runs of the test did not show and the fifth start of a
  longer loop did. So who takes a node in owes the others its map, and any that refuses it says so.
- **Two members told to leave a node out do not give it back to each other:** it comes back on its own word, or on that of
  the member that refused it, as when the index is gone.
- **Checked:** 150 starts of a new node against two, three and four members, with every member whole again within 0.4 s of its
  end; the test of the server that failed before; and the cluster suite, with a phase for it, with two nodes (71 checks, two skipped),
  three (79) and four (77), none failed; with four without the phase of moved seeds, which fails half the time for
  [AA25](#aa25--two-members-that-moved-apart-find-each-other-after-five-minutes) whether this is in or not. Beside the 0.3.11 image: a member of 0.3 does as it did, with nothing tried
  again and again for it, and a cluster of 0.3.11 left with 12 shards of 8 by this was whole once both members were upgraded.

**Not covered.** For the milliseconds between the two words, the member without an index has the node on its ring. And a member
that took a node in on 0.3 and has come to hold an index since keeps it: it goes by its own map. The refusal of a
stranger with documents of its own is [AA24](#aa24--a-strangers-refusal-stops-members-that-hold-no-documents).

### AA24 — A stranger's refusal stops members that hold no documents

✅ **Done 2026-12-26**, `ae4d2da`. Found the same day with
[AA23](#aa23--members-do-not-always-agree-on-refusing-a-new-node); the rule was the same in 0.3.11.

A node that was told its shards were refused stopped when it held no documents, for then it was taken for the newcomer
([V1](#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data)). A stranger refuses too: a node with an
index of its own, started with the cluster's name and key. With one document in the cluster, the member without it
stopped; with schemas alone, all of them did.

- **A cluster has an ID.** The node that creates its first index makes it, a random UUID, saved in `metadata.redb`. A
  member that holds an index tells it, with its shard map, to the nodes it took in. So a node with an ID is no newcomer
  and goes on, and one without, which holds no documents either, stops as before. The name and the key do not serve:
  the stranger has both.
- **A node of another cluster is left out by a member that holds no index too**, which has no ground of its own to refuse
  it: the refusal it is told names the other cluster. Before, it took the stranger's shards in until another member said otherwise.
- **Upgrade.** A member that holds an index and has nothing saved of an ID makes one at its first start. Members with
  different ones end with the smallest. An ID is never a ground to refuse a member that is known by its shards, so one
  that has not settled yet turns nobody away.
- **An index costs what it did**, 87 a second on three nodes with the ID and before it. Each peer is told the ID once; told
  again with every new index, it took a tenth off that rate on four nodes.
- **Shown** as `cluster_id` in health, which no longer counts a refused node as connected.
- **What was filed was not enough:** that a newcomer never holds an index. A search or a write through it in its first moments gives
  it one, so an index held does not tell it from a member. An ID is made only where an index is created.
- **Checked:** two clusters on real nodes, up to a member started again beside the stranger with no other member there (a
  test of the server, 18 runs, and it fails without the ID); a cluster of 0.3.11 upgraded one node at a time, which ends with one
  ID; the cluster suite with two nodes (73 checks), three (81) and four (81), none failed, which compares the ID as well.
  That comparison failed once with four nodes, on a listing taken before the last drop was through; it looks again now.

**Not covered.** A node that joins while the cluster holds no index and another member is away: that one can come back with an
index dropped meanwhile, and refuse the new one, [AA26](#aa26--a-member-that-comes-back-stops-a-new-node-over-an-index-that-is-gone). A
cluster that never held an index had no ID: [AA27](#aa27--the-clusters-id-from-the-moment-it-is-formed-and-its-name-compared).

### AA25 — Two members that moved apart find each other after five minutes

✅ **Done 2026-12-26**, `ebfea2b`. Found the same day by the cluster suite with four nodes, run for
[AA23](#aa23--members-do-not-always-agree-on-refusing-a-new-node), in its phase of moved seeds.

Four nodes, two of them seeds; three come back at other addresses while the fourth stays. It finds the seeds by name, and the
third, which is no seed, half the time only after 300 s, libp2p's own refresh. Until then no index was created, through any node. Four causes, each
hidden by the one before:

- **The answer was dropped.** The seeds told it the new address within 3 ms. A lookup begins with the peers in the routing
  table, so it tried the old address first and had no use for the answer. A missing peer is taken out of the table before the others are asked.
- **Two nodes that dial each other at the same moment, from their listening ports, make one TCP connection** on which both
  are the caller, and both fail. Nothing tried again. That also kept new clusters of four from forming, 3 of 38 times on one
  machine. Every dial leaves from a port of its own.
- **A dial to a machine that is gone hangs for ten seconds**, on Linux and not on one machine alone, and nothing else is dialed to that
  peer meanwhile. An address that is news is dialed beside it.
- **The wait of the seed redial outlived the connection.** A node alone for a while, then connected, then alone again, waited
  up to 30 s. A connection ends it.

What starts a try is an event: a peer lost, a dial failed, any peer that introduces itself. What ends it is a connection.

- **Checked:** on Linux, four containers, 20 moves, none apart, all connected again within 1.6 s (before the last two causes
  were fixed 4 of 16 were apart after 12 s); on one machine 72 moves and 104 new clusters, none failed. The suite moves its
  nodes three times over.

### AA26 — A member that comes back stops a new node over an index that is gone

✅ **Done 2026-12-26**, `574e3da`. What [AA24](#aa24--a-strangers-refusal-stops-members-that-hold-no-documents) left open, there read
and not run: "the new one stops" is every time, 11 of 11 on real nodes.

A member is away while the cluster's last index is dropped and a new node joins. It comes back with the index, and judges the new
node when the shard maps are exchanged, before the records of drops are; so it refused the node on an index that the others knew was
gone, by itself or through them, and the node stopped. A tenth of a second later the drop was through. The unit of the
Linux packages has such a node started again (read, not run); a container without a restart policy stays down.

- **A refusal names the index and its version.** A new node that is refused asks the nodes it is connected to whether they have that
  drop on record (`WasDropped`), and stops only when none does. A member answers for its own cluster alone, told by the cluster ID: an index of
  that name in another cluster is another index.
- **A member that has the drop on record does not leave the node out** on the word of one that does not
  ([AA23](#aa23--members-do-not-always-agree-on-refusing-a-new-node)).
- **The one that was away takes the node in** as soon as it has finished the drop: it owes every peer its shard map again then.
- **Checked:** no new node stopped in 32 runs of the case, with two and three members, among them the index on two members of three, and
  the first member held up so that the refusal comes first; the cluster was whole within about half a second. The test of the server
  fails on the code before. Nodes that are to be refused still stop. Every test of the server; the cluster suite with two nodes (73 checks, two
  skipped), three (81) and four (82), none failed in the end; a cluster of 0.3.11 upgraded one node at a time. With four nodes two runs
  before failed on the suite's side: once an index took 5.2 s to create, with two more suites on the same disk, and once the index that
  is dropped while a member is frozen was not on the node it was dropped through, which it is now.

**Not covered.** With every member that knows of the drop down when the other returns, nobody can say so: the new node stops, and has to be
started again once one of them is back (DEPLOYMENT says so). A member still on 0.3 names no index, and its refusal stops a new node as before.

### AA27 — The cluster's ID from the moment it is formed, and its name compared

✅ **Done 2026-12-26**, `0c162da`. From [AA26](#aa26--a-member-that-comes-back-stops-a-new-node-over-an-index-that-is-gone).

Which cluster a node belongs to was known late, and what is known at its start was not used.

- **The ID came with the first index** ([AA24](#aa24--a-strangers-refusal-stops-members-that-hold-no-documents)). Before that a node of
  another cluster, with an index and the same key, was taken for the cluster that refuses new nodes. On real nodes, five runs: of
  three members that never held an index two stopped, and once all three. A node that joined after a cluster's last
  index was dropped was told no ID, and stopped each time.
- **`cluster_name` was only shown.** Two nodes named `orders` and `invoices`, with one key or none, made one `green` cluster.

What it is now:

- **The ID is made when the cluster is first whole:** as many nodes as `cluster_nodes` lists, two at least, are connected, know each
  other's shards, and have taken each other in. The one with the smallest node ID makes it. Without `cluster_nodes` it still comes
  with the first index.
- **A node that joins is told the ID by a member**, and is one itself once every member has taken it in, which each says by sending its
  shard map. Until then a refusal by its own cluster stops it, unless it is out of date (AA26); one by another cluster does not.
- **A node says its name and its ID when it is asked for its map** (`GetShardMap`), before its shards are judged. A node not known yet
  with another name, or another ID, is left out by both sides, and neither stops; health and the log say why.
- **Members that know each other stay together**, whatever their names, with a warning: an upgrade parts no cluster. Nodes of 0.3 say
  neither, and are judged by their shards alone.
- **Found on the way:** a node that lists only the others in `cluster_nodes` is whole, by the count, while it is alone. Two of them would
  each have made an ID, and stayed apart: hence two nodes at least. Two members that met with an ID each, before the one that
  knows both, would have gone on refusing each other with the same ID: a node now looks again at whom it left out when its ID changes.
- **Checked:** every test of the workspace, among them three new ones with real nodes (members that never held an index, and one that
  joined later, beside another cluster; a node with another name; two nodes that list only each other), repeated 12 times. 36 new
  clusters of two to four nodes started at once, each with one ID made. A cluster of 0.3.11 upgraded one node at a time, also with a
  different name on its nodes, with and without an index: never apart, one ID in the end. The cluster suite with two nodes
  (81 checks, two skipped), three (89) and four (89), none failed. Index creation, writes and searches on three nodes are as fast as before.

**Not covered.** A cluster that is not whole yet, and a new node, belong to none: one that meets a node of a cluster with an index first
stops, as before. Two clusters formed apart without an index, which became one when they met, stay apart now; to move a node, start
it on an empty data directory (DEPLOYMENT).

Why not earlier still. An ID made by each node at its first start, as its node ID is, does not say whether the node is the first of a
new cluster or a new one for a cluster that exists, and that is what the ID decides. One worked out of the name and the key is the
same in two clusters that were given the same, and only those can meet: nodes with different keys cannot connect.

### The review of 2026-12-26: one node and the cluster end to end

AA28 to AA54, from one pass over the code of 0.4.0: what one node and a cluster answer, asked on real nodes and compared with a model, then three
reviews of the code (schema and writes, queries and storage, membership). A finding was reproduced, on real nodes or in a test, before it was fixed, but
for what AA44 says.

**Checked on the final code (`dfbad44`):**

- Every test of the workspace: 1,930 pass, one is ignored. One failed in the first run beside the others, a test that
  allowed for no delay (corrected, `a45346f`).
- The suites: deps 9, posture 47, auth 118, provisioning 162, tls 9, remote-sources 5, artifact 17 (one known skip), provisioning-linux 40, none failed.
- The cluster suite with two (81), three (89) and four nodes (89). Run beside another one, the three-node suite failed one check: 2 of 169 index
  creations took over 5 s, while the other suite's volumes were being removed on the same disk. Alone none took 0.6 s.
- 57,238 answers of one node and of three, compared with a model: written on every path, searched, paged, sorted and measured, then
  again after a restart, a kill and a compaction. None was wrong.
- Data of 0.3.11 opened after a stop and after a kill under load: every acknowledged document there.
- Before and after on XFS. One node, 5 rounds: every arm within 1.2%, but bulks of 4,000, −2.2% there and +1.2% in ten more rounds. Three nodes, 4 rounds: bulks of
  1,000 documents 62,600 → 82,800 documents/s with one client and 131,900 → 186,400 with six, bulks of 50 with six clients 10,200 → 17,000; single writes and searches
  the same.

**Measured and not done:** a cache of the schema's fingerprint (it costs 1.4 to 10 µs), merging the nodes' pages by typed keys instead of JSON
(no gain, sorted pages 2% slower), and a shorter way for a single write that is forwarded.

**A finding that was none:** a frozen node whose connection is full of a bulk is marked lost after 37 s, as an idle one is. That is what
CONFIGURATION says of the default pings.

### AA28 — Pages of tied hits repeated some documents and missed others

✅ **Done 2026-12-26**, `806acdd`.

Among hits with the same sort value or score, the node asked put its own first. A search paged through a load balancer
repeated some documents and missed others. Hits are merged in the order of the nodes' ids now, whichever node merges them.

### AA29 — `data load` stored an empty list as null

✅ **Done 2026-12-26**, `b160775`.

A `[]` in a JSON or NDJSON source was fitted as a list of which the field refuses every element. It stays the empty list it is.

### AA30 — An index deleted under load came back

✅ **Done 2026-12-26**, `4153ba4`.

A node with no record of the drop took the schema that late writes carry for the index's own. The delete names a version now, and every
node records the drop at it, held or not. The store refuses a schema at or below its record of a drop, under the lock of the index's file.
An index is made above the highest such record of the cluster.

### AA31 — A refused first write created the index

✅ **Done 2026-12-26**, `e7d3bcf`.

A first write with no valid document left a schema with the key alone, so the fields of the corrected write were typed as additions to an
index that exists, and were not searchable. It leaves nothing now. A write that gave way to a peer making the same index
starts over once that ends, instead of waiting five seconds and answering `503`.

### AA32 — A refused search was a 200 through a node without the index

✅ **Done 2026-12-26**, `bdf1428`.

The node asked holds nothing of the index, so it had no refusal of its own and merged its peers' into an empty page. Their refusal is the answer now.

### AA33 — A declaration and a first write of one index could split it

✅ **Done 2026-12-26**, `27a608b`.

A node takes part in one of the two at a time. A schema change is told that the index is busy, and a first write waits for the end of the
change, which it hears of and does not poll for.

### AA34 — A node starts as a member or not at all

✅ **Done 2026-12-26**, `e60b3b3`.

The orchestrator heard of the cluster last of all at a start, and answered until then from its own shards as if they were all. It is given
the ring of the last run before it listens. A node whose swarm cannot start ends with the reason; it printed a line and served
alone. A system without a name server looks names up in its hosts file.

### AA35 — A short regex could stop the node

✅ **Done 2026-12-26**, `6c29837`.

`title:/((a?)?){100000}/` ran a read thread out of its stack, which ends the process: tantivy's regex builder recurses once for each step of a
chain of optional ones. What a pattern compiles to is counted before anything is built, and more than 16,384 steps are refused. Every
pattern found to build before still does. Tried on the released 0.3.11: the node ends with a stack overflow.

### AA36 — What a query quotes is what it finds

✅ **Done 2026-12-26**, `6ee5efe`.

A line break, a tab or a second space inside quotes was made one plain space, so a quoted value found another document, and a delete by query
deleted it. The query is laid out by its clauses, and what is quoted stays as it stands. A value in `field:( … )` goes through
the rewrites it has after `field:`.

### AA37 — A clause runs whole or is dropped and named

✅ **Done 2026-12-26**, `78a7909`.

The query is built from the grammar's tree one clause at a time (`query_build.rs`). A range with one bad bound ran open at that end, and a clause
on an unknown field ran as a path in a default json field, though it was reported as dropped. Exclusions are complete at any depth and inside
`field:( … )`, checked on 6,000 random arrangements against a model.

### AA38 — A range at a json path failed or compared the wrong values

✅ **Done 2026-12-26**, `ce80888`.

A path has no declared type. The bounds are read as every kind both can be, and the range is asked of the values of each: numbers exactly,
date-times, strings by their text. Two bounds of different kinds stopped the search before.

### AA39 — Clauses at the edge of what they take

✅ **Done 2026-12-26**, `c3028db`.

Among them: a prefix with a bracket or a space in it, an ip range past the last address (it found every one), a field with a dot in its
name, `id:IN[a b]`, `grep` on `İ` and a final `Σ`, a phrase in a cut array, and passes over a query that took the square of its length.

### AA40 — A failed dial ended requests a peer was running

✅ **Done 2026-12-26**, `c73acf5`.

kameo ends every request to a peer when a dial of it fails, those a connection is carrying included. The answer was read as "it did not run
there". It is not confirmed either way now, and a peer that is connected is no longer dialed.

### AA41 — A member that lost its shard map was taken for a stranger

✅ **Done 2026-12-26**, `f8c55c5`.

A node that is named, with its own shards, by a settled member of a cluster it does not know is a member that has forgotten. It takes the sender
and the nodes it names in, and the two IDs are settled as between members.

### AA42 — A test could talk to another test's node

✅ **Done 2026-12-26**, `4fe66e1`.

A port was found free and not held, so two test programs could take the same one. It is held by a UDP socket of the same number.

### AA43 — A member that was stopping could take a stranger in

✅ **Done 2026-12-26**, `f646fb8`.

The stores close before the swarm ends. In between a member found no index of its own, so it had no ground to refuse a node that brings new
shards. It decides nothing about membership now. What a member holds is read from the list of its indexes, no longer from every index's file.

### AA44 — A first step between nodes that failed was not tried again

✅ **Done 2026-12-26**, `4238295`.

A registration that failed was logged and left, and a peer whose introduction failed was not announced until the next one. The first is tried
until it succeeds; the connection of the second is closed, and the search for a missing peer makes another. A link is marked
refused only if nothing newer was decided. **Not exercised:** the first two on real nodes; the third has a test.

### AA45 — The cluster's state is worked out in one place

✅ **Done 2026-12-26**, `5d6e993`.

Active, degraded and failed were decided at three places and health at two more, by rules that had drifted. `ClusterState::of` decides. The ring is no
longer saved with each change of the topology, since nothing read it. The pool of peers has one kind of cache for both actors.

### AA46 — The terms of a text column are read together

✅ **Done 2026-12-27**, `b653658`.

Tantivy reads one term by unpacking a block of the dictionary and walking it from its beginning. A page of 1,000 hits sorted by a text field did
that for each hit (quickwit-oss/tantivy#2776). `text_column.rs` reads a term with its neighbours, or any set of terms in one walk; a sort, a sort by a
json path, the counted values and a delete by query use it.

On 300,000 documents and one node (15 cores): a page of 1,000 hits sorted by text 42 → 4 ms, the 1,000 most frequent values of a field 38 → 3 ms, a delete by
query of 200,000 documents 0.94 → 0.40 s. It takes the copy [AA13](../ROADMAP.md#aa13--the-copies-aa4-to-aa8-left) names, for the delete.

### AA47 — One path writes to an index

✅ **Done 2026-12-27**, `ecea5bd`.

A put, a delete, a batch and a batch of deletes each had a command, a queue in the writer's drain and a way of answering. There is one,
`StorageCommand::Write`, and the writes of an index in one drain are applied in the order they arrived. Single writes went ahead of batches.

### AA48 — A bulk's local and forwarded shares are written at once

✅ **Done 2026-12-27**, `614a65b`.

The node that takes a bulk asked the others only after its own shards had written. It does both at once, and the routing ring is shared, no longer
copied for each bulk with 256 tokens for every shard of the cluster.

### AA49 — The write stream reads its body in one place

✅ **Done 2026-12-27**, `ecb9fb0`.

`write_stream.rs`: one type cuts the body into lines, one gathers, writes and accounts for them. A byte is looked at once, and a line that arrived in one
chunk is not copied. The empty line of a file with CRLF line ends was reported as a bad document.

### AA50 — A small bulk is routed on the thread that has it

✅ **Done 2026-12-27**, `ebce164`.

Up to 64 documents, as they were already validated. A bulk writes one log line at `info` instead of four.

### AA51 — A search and its stream are asked in one place

✅ **Done 2026-12-27**, `c63792d`.

`asked_search` checks a request, charges it and builds what the node runs. It was some 70 lines twice.

### AA52 — The request gate classifies a request once

✅ **Done 2026-12-27**, `b3d7b3f`.

The route's rule was looked up again after the decision and twice more for a refusal, and the audit record was put together in three places. It takes the
two copies [AA13](../ROADMAP.md#aa13--the-copies-aa4-to-aa8-left) names.

### AA53 — A node listens on every address it is given

✅ **Done 2026-12-27**, `923fd7a`.

One address was picked of `bind_address` and `listen_addrs`, the first over IPv4. The node listens on them all, reads an IPv6 address with and without
brackets, and stops when one cannot be used, where it listened on every interface instead. A seed's name stands for its IPv6 address when it has no other.

Tried with three containers each: a network of IPv6 alone, `::` as the address, names from a hosts file without a name server, and a node that
reaches the others on their second network alone. The first two and the last did not form a cluster before.

### AA54 — The notes on a long query took the square of their number

✅ **Done 2026-12-27**, `dfbad44`.

Each note on a dropped clause was compared with all before it. They are made unique in one pass, and the first 100 are listed. 24 s is now 0.2 s; so is
a list of 90,000 `min(…)` fields, which took 5.5. What a long query of clauses that do run costs is
[AA55](#aa55--a-limit-on-the-clauses-of-a-query).

### AA55 — A limit on the clauses of a query

✅ **Done 2026-12-27**, `f621a96`.

A query may be as long as a request, 128 MB by default, and tantivy keeps some 2 KB for each value, field and shard while it runs, whether or not the
value is in the index: 1 MB of words over two default fields took 1.1 s and 2.7 GB on 4 shards, 1 MB of prefixes 3.0 s and 5.5 GB. `[search]
max_query_clauses` (1,024, Lucene's default; `0` is no limit) refuses a longer query with `400`.

- **What counts** is a value as the caller wrote it: a word, a phrase, a range, a regex. A group is none, and a bare word is one whatever the number of
  default fields. An `IN` list is one, but not at a path of a json field or on a `trigram` field: there it is built as a clause for each element, and 1 MB
  of it took 2.9 GB and 7.8 GB.
- **Counted on the text**, in one pass before the grammar builds a tree of it, and again on the text the grammar is given: random texts found ones that the
  lexer of the passes and the grammar cut differently, where a phrase of the one was a word a clause for the other. A query under 2 KB cannot hold 1,024 clauses
  and is not counted.
- **Measured:** 1,024 words over two default fields 16 ms, prefixes 22 ms, ranges 8 ms; 100,000 clauses are refused in 20 to 40 ms, and a set of 100,000 values takes
  76 ms. What a regex and a long phrase still cost is [AA57](#aa57--a-long-phrase-and-a-large-regex-are-several-clauses).
- **On a cluster** each node applies its own. With the limit on one of two nodes a search through the other answered from its own shards and named the refusal in `errors`,
  and a delete by query was refused whole.

### AA56 — What the grammar could not read was noted without a limit

✅ **Done 2026-12-27**, `563eb34`.

AA54 capped the notes on a query but for the grammar's own, one for each place it stumbled at, which were added behind the cap. 100 KB of empty groups, `() () …`,
sent 33,000 of them from every shard and took 4.2 s; now 67 ms.

### AA57 — A long phrase and a large regex are several clauses

✅ **Done 2026-12-27**, `508b089`.

A phrase and a regex were a clause each ([AA55](#aa55--a-limit-on-the-clauses-of-a-query)), and either can take far more than a word: one phrase of 140,000 words 2.3 GB on a
node of 4 shards, one value of a million characters on a `trigram` field 7.3 GB, and 1,024 regexes such as `/.*w12[a-z]{1,30}.*/` 2.1 GB. The aim is 1 GB for the heaviest query
the limit lets through, which is 256 KB for a clause on each shard.

- **A phrase is a clause for each 128 terms** it is looked up as, 2 KB each, in all the fields it is looked for in. The field's analyzer says how many, so a value its
  field splits and one on a `trigram` field count alike. The text the grammar is given is held to the terms that many clauses may take.
- **A regex is a clause for each 256 KB of its automaton,** and the largest allowed is 4 MB, or 16 clauses. It is built with `regex-automata`, which `regex` already brings: a few
  bytes for a state where tantivy's own takes 4 KB, and an exact size to count. Each pattern is built once and handed to the query, where it was built once for the check and
  again to run. The guard on what a pattern unrolls to is gone, since the builder does not recurse and gives up at a size.
- **Nothing that ran is refused:** of 787 patterns 400 ran before and 714 do now, those 400 among them, and 400 random patterns match what they matched. `.*error.{8}`, `.{0,60}` and
  `[^\w]{5}` were too large before. `\w` still takes in every non-ASCII character: exact, it is 90 times the size, and `\w{1,64}` would be refused.

| Query, each the largest within 1,024 clauses | Time | The node's memory at its peak, 0.08 GB at rest |
|---|---|---|
| one phrase of 131,072 words, or of 43,690 over three default fields | 3.0 s, 2.5 s | 1.09 GB, 1.08 GB |
| one value of 131,000 characters on a `trigram` field | 3.0 s | 1.07 GB |
| 68 regexes of 3.7 MB, 15 clauses each | 20 s | 1.09 GB |
| 1,024 regexes such as `/.*w12[a-z]{1,30}.*/`, which took 6.1 s and 2.1 GB | 0.23 s | 0.16 GB |

Searches without a regex are as fast as before. Those with one are 1.1 to 4 times as fast, and with `[^\w]` 150 times. What a prefix, a range and a regex take on a large
index is [AA58](../ROADMAP.md#aa58--a-prefix-a-range-and-a-regex-hold-a-bit-for-every-document).

### AA59 — An RPM upgrade replaces an edited configuration

✅ **Done 2026-12-28**, `91ca024`.

Found by `package-upgrade`, a suite that installs this build's packages over those of 0.3.11, which none did before: `provisioning-linux` installs one package twice.

The RPM marked `/etc/cameodb/cameodb.toml` as `%config`, not `%config(noreplace)`. When a release changes the shipped file, as 0.4.0 does, rpm moved the operator's aside as
`.rpmsave`, put the default in its place and restarted the node. One with `[security] enabled = true` answered a search without a key after the upgrade. The DEB kept the file.
0.3.10 and 0.3.11 ship the same file as each other, so an upgrade between those showed nothing.

- **The RPM says `config = "noreplace"`** in `[package.metadata.generate-rpm]`. The new package decides, so it holds for an upgrade from any earlier release, and the new default lies
  beside the operator's as `.rpmnew`.
- **Checked** on an RPM made from that file, numbered 0.4.0, over the released 0.3.11: all 54 checks pass, where three failed.

### AA61 — A write stream wrote 400 documents at a time

✅ **Done 2026-12-28**, `2d57469`.

Found by measuring [AA60](../ROADMAP.md#aa60--a-file-that-grows-with-every-commit). `POST /api/{index}/document/stream` read 400 documents, wrote them, and read on. A write costs two flushes on every
shard however few documents it carries, so the stream spent its time waiting for the disk and nothing was read meanwhile.

- **The end of one write starts the next,** with what arrived in between: no timer, and a client that pauses has what it sent written. One write is under way at a time, so a later line of an id
  still replaces an earlier one.
- **Bounded:** a write takes at most ten batches of `[search] stream_batch_size`, 4,000 documents by default, and past 4 MB the stream waits for the write under way before it reads on.
- **The write rate is charged batch by batch as before,** so a stream stops at the same line, and all it was charged for is written.

| Two streams of 60,000 small documents, one after the other, XFS, middle of two rounds | before | now |
|---|---|---|
| one node, the stream alone | 58,800/s | 238,800/s |
| one node, beside three writers and a reader | 45,100/s | 217,100/s |
| three nodes, alone | 44,500/s | 145,300/s |
| three nodes, beside three writers and a reader | 27,900/s | 171,500/s |

Beside the stream on one node a single write takes 11 ms instead of 6 at the median and 25 instead of 35 at the 99th percentile, a search 0.6 ms at the median as before and 2.7 instead of 1.6 at the
99th, for a fifth of the time the load took.

**Not for large documents:** 400 of 10 KB already fill the 4 MB, so a write of them stays one batch. `_bulk`, or a larger `stream_batch_size`, is the way to write those in fewer commits.

The cluster suite passed with two (81 checks, two skipped), three (89) and four nodes (89), and so did `posture` and `auth`. The first run with four nodes had seven bulk writes over the suite's five
seconds, all begun in the second the two-node suite beside it ended and deleted its volumes from the same disk; alone, none took over 1.2.

### AA62 — A very large index read its record of free pages back with every commit

✅ **Done 2026-12-28**, `086be97`.

Found by looking for what an index of 10 TB reads while batches of 64 MB replace its records. With `quick_repair` a commit replaces redb's record of the file's free pages, 128 KB for each GB of file
(see [F14](../ROADMAP.md#f14--a-write-flushed-to-a-log-its-pages-later)). redb first reads the old record, to free its pages, and builds the new one in the write buffer, which is half of the file's
cache. Measured on files of 32, 64 and 128 GB:

| The file's cache | One commit reads | and writes |
|---|---|---|
| four times the record | nothing | the record once |
| twice | some 2 MB | the record and some 2 MB |
| the record's size | the record 2 to 2.6 times | 2.4 to 3 times |
| half of it or less | 2.7 to 2.9 times | 3 times |

One file was given at most 256 MB, as in 0.3.11, and at most half of its shard's part. **Now** it is given up to four times its record, past both: past the 256 MB as the pool allows, past half of the
pool for twice the record. Smaller files are given what they were, the shares of the open files still fit in the pool, and there is no setting. An index opened with less than twice its record says so in
the log at `warn`.

One shard in a node, its file made that large with pages left as holes, and batches of 4 MB:

| The shard's file, the node's limit | before | now |
|---|---|---|
| 1.3 TB, 6,000 MB | 189 MB read, 324 written | 4 read, 178 written |
| 640 GB, 6,000 MB | 4 read, 84 written | 4 read, 84 written |
| 640 GB, 1,000 MB | 138 read, 184 written | 42 read, 111 written |
| 640 GB, 700 MB | 190 read, 219 written | 123 read, 173 written |

What is written still holds the whole record for each commit; that is F14's to change.

**Tried and not taken: the lookups of a commit without read-ahead.** A replaced document is deleted by its id, which the commit looks up in every segment, and the kernel reads 128 KB around each page
it misses. Mapped with `MADV_RANDOM`, 100 scattered ids in 4 million read 11 MB instead of 107. But the read-ahead soon has the whole dictionary in memory, and then nothing is read: a cold commit that deleted
1,000 or 8,000 ids took 1.4 and 2.4 times as long without it, and batches in too little memory ran 20% slower and read twice as much. What would save the lookups themselves is the sequence of the row that is
replaced, to pass over the segments that cannot hold it; a row does not carry it.

### AA63 — An open index kept an entry for every file it had deleted

✅ **Done 2026-12-28**, `557ced0`.

Found while working on AA62. Tantivy's memory-mapped directory keeps an entry for each file it has mapped, and drops those of closed files only where it is asked for the list, which nothing did. Measured: 320
bytes for each file deleted, so an index that makes a segment every two seconds gathers some 100 MB a day in each shard, until it is closed. The list is now asked for with every delete: 400 KB more after 100,000
files, instead of 32 MB.

### AA64 — Every commit opened every segment again

✅ **Done 2026-12-28**, `fcfe109`.

Found by recording what each thread of a node reads, for three minutes: 0.3.11, one index of 10 TB in 16 shards and 636 segments, on an array of six NVMe disks, while batches replaced its records.
The node read 8 GB a second, each disk busy 83% of the time, and wrote some 20 MB a second:

| Threads | Do | Read |
|---|---|---|
| `warmup-shard-*` | open the search index after a commit | 70% |
| `segment_updater` | look up the ids of replaced records | 26% |
| `cameodb-read` | searches and reads | 4% |
| `merge_thread_*`, `writer-shard-*` | merge segments, write records | under 0.2% |

A commit gives the index a new searcher, whose segments have no term dictionary open. The warm-up opened those of every indexed field in **every** segment, for the first query after the commit. One
opening touches some four pages, and a page that is not in memory is read with the disk's read-ahead around it. What the 16 shards read pushed the pages of the round before out of memory, so the next round
read them again: not one of the 16 threads was idle in any five seconds of the three minutes.

**Now** the warm-up remembers the segments it has opened, and opens only those added since: a commit's own, and what a merge made. A delete adds none. The first warm-up after a start opens them all, once.

One warm-up of 209 MB of term dictionaries, 20 fields, none of it in memory, by the disk's read-ahead: 4 KB, 0.9 MB read; 128 KB, 17 MB; 512 KB, 37 MB; 4 MB, all but 13 MB. On the last, with the
index's pages dropped from memory before each commit of two records:

| | before | now |
|---|---|---|
| read by the warm-up, for each commit | 154 MB | 0 |
| read by the lookups of the ids | 42 MB | 42 MB |
| first query on a field after a commit, pages in memory, median of 12 | 0.9 ms | 0.8 ms |

- **What it costs:** a query on a field whose pages have left memory reads them itself: 26 ms, once, in that run.
- **Not measured:** a node of that size with the change.
- **The lookups** still pay the read-ahead, for ids whose pages are not in memory; see [AA62](#aa62--a-very-large-index-read-its-record-of-free-pages-back-with-every-commit) for what was tried there. A
  file's read-ahead is the disk's when the file is opened, so an array set to read less ahead (`blockdev --setra`) needs a restart of the node.

### AA65 — A node was killed before it had to be done stopping

✅ **Done 2026-12-28**, `f662f09`.

A stopping node ends its requests, commits, and closes the files of its indexes; what does not end is given up after 120 s. systemd waits 90 s by default and Compose 10, then they kill it.
Nothing acknowledged is lost, but with `quick_repair = false` a file that was not closed is read whole at the next start. **Now** `cameodb.service` has `TimeoutStopSec=150` and the compose files
`stop_grace_period: 150s`, and a test fails when either is not longer than the node's own limit.

A stop takes a second or less. Measured with one shard, `quick_repair = false`, a normal stop with exit code 0, and the next start:

| Stopped while | 0.3.11 | now |
|---|---|---|
| idle | clean | clean |
| merging segments | clean | clean |
| the warm-up opens the segments of an index | repaired, 3 times of 3 | clean, twice of 2 |

In 0.3.11 the warm-up holds the shard's file while it reads, and the process ends without waiting for it; since each index has a file of its own (F13), a stop closes that file while the warm-up still reads the segments.
By [AA64](#aa64--every-commit-opened-every-segment-again), a 0.3 node with a large index under writes can be in that state all the time, so DEPLOYMENT says how to see that it is quiet before the
upgrade. A comment said a stop waits for running merges: it does not, they are abandoned and made again.
