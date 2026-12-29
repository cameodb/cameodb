# CameoDB Development & Optimization Plan

Active work is in this file: what is open, partial, planned or deferred. Everything
delivered is in [docs/ROADMAP-ARCHIVE.md](docs/ROADMAP-ARCHIVE.md), kept in full. A finished item leaves a
one-line stub where it stood, linking to it, and the ID it was filed under (F7, OB8, M6, as quoted in
code comments) is a heading in this file or in the archive. The archive is not decoration: the
measurements and the rejected options are what stop a settled question being reopened, and
several entries exist precisely to say *do not build this again*.

**Last reconciled against the code: 2026-12-26, at what 0.4.0 carries (`00b4e4b`).**
The pass is recorded under [Reconciliation, 2026-12-26](#reconciliation-2026-12-26), after
[2026-12-07](#reconciliation-2026-12-07) and [2026-11-09](#reconciliation-2026-11-09): every open item was
checked against the commits since the last reconciliation, and none had been closed unrecorded.
Earlier passes stay recorded where they were made —
[2026-08-26](#reconciliation-2026-08-26), [2026-09-01](#reconciliation-2026-09-01),
[2026-10-15](#reconciliation-2026-10-15), [2026-11-02](#reconciliation-2026-11-02) and
[2026-11-04](#reconciliation-2026-11-04); the 2026-10-15 pass corrected Phase 16's premise about redb,
closed [E6](docs/ROADMAP-ARCHIVE.md#e6--a-crash-restart-repaired-every-shards-redb-file) and filed OB25 and OB26.
The reviews that filed whole groups are
[L. Post-0.3.4 review](docs/ROADMAP-ARCHIVE.md#l-post-034-review--preparing-the-next-cycle--done) (archived),
[N. Pre-0.3.6 whole-code review](#n-pre-036-whole-code-review--partial) and
[O. Post-0.3.6 review](#o-post-036-review--the-base-for-the-next-iteration--partial).
Features agreed after each release are filed as
[P. Post-0.3.7 features](docs/ROADMAP-ARCHIVE.md#p-post-037-features--done) (archived),
[Q. Post-0.3.8 features](docs/ROADMAP-ARCHIVE.md#q-post-038-features--done) (archived),
[R. Key and tenant provisioning](#r-key-and-tenant-provisioning--partial) and
[S. Delete by query](docs/ROADMAP-ARCHIVE.md#s-delete-by-query--done) (archived) and
[T. OAuth for MCP clients](docs/ROADMAP-ARCHIVE.md#t-oauth-for-mcp-clients--done) (archived); Q, S
and T, and R's R1 and R2, were released in 0.3.9 on 2026-11-05.
[U. Post-0.3.9 features](docs/ROADMAP-ARCHIVE.md#u-post-039-features--done) (archived), opened 2026-11-06 with U1 and U2, with U3 added 2026-11-09, was released in 0.3.10 on 2026-11-15.
[V. Cluster HA](#v-cluster-ha--replication-the-two-node-mirror-and-elasticity--partial), opened 2026-11-08, is the design for replication, the two-node mirror and elasticity, and the order of the cluster work; V1 and V13 are done, in 0.3.10.
[W. Mixed-workload review](docs/ROADMAP-ARCHIVE.md#w-mixed-workload-review--done) (archived), filed and closed 2026-11-13, is a review of a node taking searches, bulk and single writes and deletes by query at once: W1–W7, in 0.3.10.
[X. Stored documents, compressed](docs/ROADMAP-ARCHIVE.md#x-stored-documents-compressed--done) (archived), filed and closed 2026-11-13, stores a document row LZ4-compressed against a dictionary the index's own first documents fill: X1, in 0.3.10, and the first change to the storage format since 0.3.9; X2, 2026-11-14, adds zstd as a node's choice beside LZ4.
What 0.3.10 carried is set under [The 0.3.10 scope](#the-0310-scope-2026-11-09); it was released on 2026-11-15.
[Y. Indexing posture](docs/ROADMAP-ARCHIVE.md#y-indexing-posture--code-substrings-regex-and-json--done) (archived), opened 2026-11-28, is what makes the
engine fit source code and other structured text: Y1 (the `code` analyzers), Y2 (`trigram`, `default_fold`), Y3 (ghost functions), Y4 (leading wildcards), Y5 (term regex), Y6 (grep), Y7 (the code index loader), Y8, and Y9 and Y10 (MCP answers shaped for an agent, several searches per call) are done — the whole group, built 2026-11-28 to 30 — and with
[P5](docs/ROADMAP-ARCHIVE.md#p5--native-json-fields-paths-typed-values-ranges) were the target of 0.3.11, set under
[The 0.3.11 scope](#the-0311-scope-2026-11-28) and released on 2026-11-30.
What 0.4.0 carries was set on 2026-12-22, under
[After 0.3.11](#after-0311-2026-12-07): F13 and R4–R12, without the mirror, which follows in 0.4.x.
[Z. The system store](#z-the-system-store-and-what-it-serves--partial), opened 2026-12-23, joined it that day: editable MCP texts and answers, and Studio served by the node.
[AA. Pre-0.4.0 whole-code review](#aa-pre-040-whole-code-review--partial), taken 2026-12-24, filed twelve items: what answered wrongly (AA1–AA8) is fixed, and the suites, the upgrade and the benchmark were run again on that code (AA12). Following up the benchmark found nodes that their peers could not find, fixed too (AA14). AA15–AA18, filed 2026-12-25, made the cluster's coordination run on events, and are done. The rest is for after 0.4.0.

## How to read this file

Every phase, stage and item carries one of these markers, and only these:

| Marker | Meaning |
|---|---|
| ✅ **Done** | Shipped and present in the tree |
| ◐ **Partial** | Some of it shipped; what remains is named in the same place |
| 📋 **Planned** | Agreed and scoped, not started |
| 💭 **Deferred** | Deliberately not planned — the reason is recorded so it is not re-litigated |
| ❌ **Rejected** | Built or designed and turned down; kept so it is not rebuilt |
| ⏭️ **Skipped** | Overtaken by another change before it was needed |

A phase is ◐ if anything inside it is not ✅. A finished item moves to
[docs/ROADMAP-ARCHIVE.md](docs/ROADMAP-ARCHIVE.md) and leaves a one-line stub in its place; a group whose every
item is ✅ moves whole and is listed under [Delivered work](#delivered-work-in-the-archive). An item that is
✅ but names a remainder it did not close (OB12, OB14) stays here until that is closed or filed on its own.

Two spellings, one meaning: a marker in a heading or in a bullet is plain (`✅ Done`); an
item's opening status line is bold (`📋 **Planned.**`) because it is the sentence, not a tag
on one.

## Status at a glance

| Phase | Status | What is left |
|---|---|---|
| 1–9 — Foundations through advanced architecture | ✅ Done | — |
| 10 — Field projection | ✅ Done | — |
| 11 — Read/write hot-path optimizations | ✅ Done | — |
| 11.5 — Jemalloc memory management | ✅ Done | — |
| 12 — MCP server integration | ◐ Partial | Streaming, semantic routing, and compliance tests and benchmarks; A2 (the documentation pass) done 2026-11-30 with `cameodb://syntax`; A8 (what a field tells an agent about matching it) and A9 (one retry over a value's spellings) done 2026-11-09, in 0.3.10; A10 (a field's values counted over the matches, `metrics.values`) done 2026-11-30, in 0.3.11; A11 (a list flag) deferred, descriptions carry it |
| 13 — Thread-per-core & memory operations | ◐ Partial | Stage 2f.2 (CPU arenas) and 2f.3 (per-arena jemalloc stats) — both with the evidence against 2f.2 |
| 14 — Security hardening | ◐ Partial | Complexity caps (C2), deferred, and checked 2026-11-30 against the 0.3.11 query shapes. Stage C3, per-index role overrides, was built as M5 on 2026-09-25 and closed here on 2026-11-09. Posture items C3–C8 all closed, C8 by M3 on 2026-09-20 |
| 15 — HA: reindex, replication, migration | 📋 Planned | All three stages, designed and built as [V](#v-cluster-ha--replication-the-two-node-mirror-and-elasticity--partial): D1 is V11, D2 is V5 and V9, D3 is V10 and V12 |
| 16 — Boot & OOM recovery at scale | ◐ Partial | Stage 3's deeper warming options, and the measurement on the reporting node — now with `quick_repair` on and off; E5 (a cap on open indexes) done by M1, E6 (redb's crash repair) done 2026-10-15, E1 (Stage 4.2) overtaken by F9 |
| 17 — Record deletion | ✅ Done | — |
| 18 — Field types: Facet and JSON | ✅ Done, released in 0.3.11 on 2026-11-30 | J1 (facet writable) and OB1 (the `fast` three-state prerequisite) done 2026-08; J2 and J3 built as P5 on 2026-11-28 — a json field indexes its paths, typed, with ranges at a path, and the reference describes both json lanes |
| 19 — Field metrics: min and max | ✅ Done, released in 0.3.10 on 2026-11-15 | K1–K3 done 2026-11-09: `"metrics": {"min": [...], "max": [...]}` on a search or `min(f)`/`max(f)` clauses in the query itself, exact per column type, merged across shards and nodes, on HTTP, MCP `search_index`, the SDK and the CLI. No other aggregation, by design |
| Code health — reviewed at 0.3.1, extended 2026-09-01 | ◐ Partial | Fifteen items; CH1, CH2 (both halves, by the L11 and L12 splits), CH4–CH12 done, CH7 on 2026-12-07. Left: CH3 (cursor paging) and, planned for 0.4.x, CH13 (`chrono` replaced, being unmaintained), CH14 (tantivy 0.27) and CH15 (redb 5) |
| L — Post-0.3.4 review: the refactor cycle | ✅ Done | All twenty closed — four defects, six security remainder items, three decompositions, six simplifications, and the retrospective (L20, run 2026-09-19) |
| M — The 0.3.5 goal set: multi-tenant exposure | ✅ Done, released in 0.3.5 on 2026-09-28 | M0 closed; M1, M2, M3, M4, M5 and M7 done — the blocker is cleared, the surface is metered, and tenants are bounded and isolated per index. No feature build remains; M8 closed with the prefix floor and default-field cap, the clause cap deferred. M6 done: the open-loop arms show goodput degrading rather than collapsing on the bulk, single-write and read lanes, after fixing the two defects its arms found — [OB14](#ob14--a-timed-out-request-never-leaves-the-worker-pool-and-the-node-degrades-until-it-is-restarted) and [OB15](docs/ROADMAP-ARCHIVE.md#ob15--every-refused-request-was-an-error-line-and-under-write-overload-the-logging-cost-half-the-goodput), and its confirmation run on 2026-09-27 found OB22 costs a single node nothing measurable |
| N — Pre-0.3.6 whole-code review | ◐ Partial | N1–N10 and N10a done 2026-10-07/08, in 0.3.6: a `HEAD` authorization gap, batched writes that never learn a field, a peer's 400 answered as 503, node identity replaced silently, query rewrites by substring, three client errors, the first shard's memory budget, streaming broadcast, a storage shutdown race, flattened storage errors, a search of a missing index answering 200. Left, planned and not release blockers: N11–N17 — one way to reach a peer, dead surface, `run_change`, typed boundaries, single owners, the orchestrator split. Done of them 2026-11-09, in 0.3.10: N12's coordinator dead surface (with OB26), and N17's shutdown, snapshot, checksum, peer-task, audit, streamed-search, index-listing and two client items; 2026-11-30, in 0.3.11: N17's field listings from the cached reader and a string column read back as a string; 2026-12-07, unreleased: N12's shard, storage, client and comment items, and N17's date parsing, `default_search_limit = 0`, `TantivyFieldType::as_str`, `parse_exact_id_query` and UUID-doc items; 2026-12-13, unreleased: N15's storage half, one entry per index |
| O — Post-0.3.6 review: the next-iteration base | ◐ Partial | O1 (the `wal_sync=false` durability barrier) and O2 (deadlines on every remote ask) done 2026-10-15; O4 (the request budget on the wire) 2026-11-09. Left: O3, shard-map merges on a per-owner epoch (the prerequisite N15 does not name, and since 2026-10-18 the one [OB27](#ob27--a-replaced-node-never-leaves-the-cluster)'s `forget` needs). O5 folds Rust-surface items into N16/N17. O6 (the architecture document) done 2026-12-26 |
| P — Post-0.3.7 features | ✅ Done | P1, a cap on how many elements of each array a search hit carries — a node default, a node maximum, and `array N` per request — done 2026-10-19. P2, one declaration of an index's default fields — `searched_by_default` dropped, the `--id` reload keeps the list — done 2026-10-20. P3, a schema read is a schema write — `PUT` takes a `GET`, which now reports every property the thumbprint covers — done 2026-10-21. P4, ip fields queried the way addresses are — CIDR, bare addresses, IPv4-bounded ranges, a fast ip sort — done 2026-10-21. P6, a cut array leads with the elements the query matched — `_matched_elements`, on by default — done 2026-11-02. P5, native json fields — paths, typed values, dates and ranges at a path, `paths_seen` — done 2026-11-28, in 0.3.11. P7, a sort on a json path — numbers, then dates, then text, then booleans, `_sort_kinds` — done 2026-11-28, in 0.3.11 |
| Q — Post-0.3.8 features | ✅ Done, released in 0.3.9 on 2026-11-05 | Q1, ghost fields — a column filled from another field of the stored body, for every document or under an `in` / `not_in` condition, never stored — done 2026-10-27. Q2, the Croatian analyzers read Serbian Cyrillic — done 2026-10-27. The `pt_stem`, `it_stem` and `es`/`fr`/`pt`/`de` `_stem_fold` analyzers of the same days are in the changelog, not filed here |
| R — Key and tenant provisioning | ◐ Partial, R1 and R2 released in 0.3.9 on 2026-11-05 | R1 and R2 done 2026-11-01, single node: included key and tenant files reloaded on change, live tenant quotas and scopes, `allowed_indexes` prefixes; a provisioner minting and revoking keys through `/_keys` (no tenant) and `/_tenants`, changing a key's indexes in place with `PATCH /_keys/{key_id}`, and granting only within its own `allowed_indexes`; client, SDK and a live suite, validated on Linux under systemd and across a restart. Left: R3, every change broadcast to every node, deferred until cluster support is decided — until then a change applies on the node that received it. Agreed 2026-12-19: R4–R12. R4 and R5, two fixes (an override that matched nothing, a 32-bit `key_id` nothing kept unique), done 2026-12-19; R6, groups of indexes in the key files, named `@name` in every scope and in overrides, managed through `/_groups`, done 2026-12-19; R7, an index adopted by a tenant or released, through the schema round, done 2026-12-20; R8, the `maintainer` role, with every tenant scoped (`<tenant>-*` when it declares none), done 2026-12-20; R9, tenant administrators managing their company's keys, with `max_keys`, done 2026-12-20; R10, read shares, done 2026-12-20; R11, suspended and expiring keys and suspended tenants, done 2026-12-20; R12, rate limits per key and per tenant, with measured defaults in the packaged configurations, done 2026-12-20 |
| S — Delete by query | ✅ Done, released in 0.3.9 on 2026-11-05 | S1, `POST /api/{index}/delete` — exact clauses, refused past `max_docs` unless confirmed — done 2026-11-02 |
| T — OAuth for MCP clients | ✅ Done, released in 0.3.9 on 2026-11-05 | T1, the node as the OAuth 2.1 authorization server for `/mcp` — discovery, dynamic client registration, an approval page taking the key the user holds, PKCE, refresh; stateless, tokens read-only and ended by revoking the key — done 2026-11-03 |
| V — Cluster HA | ◐ Partial | V1–V13, opened 2026-11-08; V1 (a node bringing new shards refused) and V13 (a node moved to another machine) done 2026-11-09, with OB26, O4 and N17's cluster items, in 0.3.10. A cluster is partitioned (`replication_factor = 1`, today's behaviour, for systems that are not critical or whose HA is in the hardware) or replicated; two nodes are partitioned or a mirror. Phase 1, HA: the mirror — document versions, the change stream, the copy operation (V2–V5), with the schema round working with a peer down (OB26's bootstrap is done); no shard placement needed. Phase 2, a robust partitioned cluster: N11, then cluster metadata on a quorum of voters with a single-key compare-and-set, no Raft log, and shards owned by the cluster (V6–V8). Phase 3: move, drain, rebalance (V10) and replication with fewer copies than nodes (V9). Phase 4: online reindex and splitting (V11, V12) |
| U — Post-0.3.9 features | ✅ Done, released in 0.3.10 on 2026-11-15 | U3, `raw_fold` — a whole value matched in any case, diacritics folded — done 2026-11-09, in 0.3.10. U1, CJK analyzers — `cjk` (characters and character pairs, so Chinese, Japanese and Korean are searchable by word) and `cjk_fold` (traditional Chinese folded to simplified first, so a query in either script finds both) — done 2026-11-06. U2, Japanese and Korean folds — `cjk_ja_fold` (old-style kanji to new) and `cjk_ko_fold` (Hanja to Hangul, with the initial-sound rule) — done 2026-11-06 |
| Z — The system store, and what it serves | ◐ Partial | Z1–Z8, opened 2026-12-23. Done the same day: Z1 (a web page kept off a node without keys), Z2 (the system indexes and the node's own settings store), Z3 (MCP texts edited with `cameodb mcp`) and Z4 (answer shapes set for all indexes, and per index where one differs, with `cameodb mcp shape`). Z5 (Studio served by the node, with pages for the MCP texts and answer shapes, its files changed with `cameodb studio`) done 2026-12-24, and Z8 (what manages the node moved out of Studio, to a Console of its own) 2026-12-27. Z6 (saved queries as MCP tools) is later; Z7 (a notebook) is an experiment in its own repository first |
| AA — Pre-0.4.0 whole-code review | ◐ Partial | AA1–AA65, opened 2026-12-24. AA28–AA54 are the end-to-end review of 2026-12-26, all done, and so are AA55, a limit on the clauses of a query, AA56, the grammar's notes on one, and AA57, a long phrase and a large regex counted for the memory they take. AA58, what a prefix takes on a large index, is for after 0.4.0. The checks of 2026-12-28 on the finished code found AA59, an RPM upgrade that replaced an edited configuration, done the same day, and AA60, the growth of an index's file, for later; measuring that led to AA61, a write stream four times as fast, done the same day, and to F14, a log, first after 0.4.0. Done 2026-12-25: AA1, nine defects in what 0.4.0 carries — a short query that stopped a node, a cluster's search that lost its marks, a switch set to `on` read as off, and six more — and AA2–AA8, everything else the review found that answered wrongly: queries read by one lexer, lost answers of a peer, MCP describing one node of a cluster, key files checked before they are written, refusals in one form, damage and sizes said wrongly — AA12, the suites, the upgrade and the benchmark run again on that code, and AA14, a node that introduced itself without an address and was not found for five minutes. After 0.4.0: AA10, the large files split in commits that only move code; the shell (AA9) and the copies that are left (AA13). The documents (AA11) done 2026-12-26; what they claimed that the code did not do was AA19, eight settings that nothing read, and what checking them led to was AA20, a member that lost its metadata and reported green, and AA21, a delete by query with its limit judged on part of the count, all three done the same day; the suite run on them found AA22, a refused node that kept the cluster from creating an index, done as well, and AA23, members that did not agree on a refusal, done too; checking that one found AA24, members without documents that a stranger's refusal stopped, done with an ID for the cluster, and AA25, two members that moved apart and met after five minutes, done too. Added for 0.4.0 on 2026-12-25: an index created while a node's ring was partial (AA16, done the same day), one link per peer that owes an exchange until it is answered, with a refused node that joined on its second start (AA17, done the same day), the periodic pull and sweep removed, and what only they repaired made to repair itself (AA18, done the same day), and health of a peer that is not found or not in sync, with the last three local ticks turned into deadlines (AA15, done the same day) |
| X — Stored documents, compressed | ✅ Done, released in 0.3.10 on 2026-11-15 | X1 done 2026-11-13: a document row in a shard's `store.redb` is LZ4-compressed against a 64 KB dictionary of the index's first documents, append-only so every row stays readable as it fills. Text rows take 29–61% of their bytes, bulk ingest +20%, search and single writes unchanged; `cameodb compact --rewrite` compresses what a node wrote before. 0.3.9 cannot read what 0.3.10 then writes. X2 done 2026-11-14: `[storage] document_compression = "lz4"` (default) or `"zstd"` (level 1), per node, for writes only — rows of both kinds are always read; prose rows 45% of their bytes against LZ4's 61%; dictionary size, level, frame and trained dictionaries measured |
| Y — Indexing posture: code, substrings, regex and JSON | ✅ Done, released in 0.3.11 on 2026-11-30 | Y1, the `code`, `code_ident` and `code_stem` analyzers, done 2026-11-28. Y2, the `trigram` and `default_fold` analyzers, done 2026-11-28. Y3, ghost functions — `reverse`, `basename`, `dirname`, `extension`, `host` — done 2026-11-28. Y4, leading wildcards answered from ghosts, done 2026-11-28. Y5, term regex, and Y6, grep over stored text, done 2026-11-29. Y8, a wide json field listed a part at a time, done 2026-11-28. Y7, the code index loader with C and C++, done 2026-11-29. Y9, MCP search answers shaped for the agent, and Y10, several searches per call and `chars`, done 2026-11-29; the group archived 2026-11-30. |
| W — Mixed-workload review | ✅ Done, released in 0.3.10 on 2026-11-15 | W1–W7 done 2026-11-13: a review of one node taking searches, bulk and single writes and deletes by query together. One bug (an index lost its idle commit when its shard's writer thread was replaced), one cadence regression (the operation backstop committed ahead of the interval under bulk), a delete by query that paid a store lookup per match on any index under ingestion, unserialized reader reloads, admission at the door that let one kind of request take every permit, and a worker that stopped serving reads behind its limit of set-aside writes |

## Reconciliation, 2026-08-26

The file had not been touched since 2026-08-19 and 0.3.2 shipped on 2026-08-20. Checked
item by item against the tree; six corrections, all of them recorded in place below.

- **Phase 12's documentation pass is ◐, not 📋.** `crates/mcp/README.md` already carries
  client configuration for Claude Code, Claude Desktop, Windsurf, Cursor and the MCP
  Inspector, a six-step usage workflow, the paging rules and the full query-syntax
  reference — and `crates/mcp/src/guidance.rs` ships session `instructions` from
  `initialize` plus an orchestrator skill over `prompts/get`, neither of which this file
  ever recorded. What is actually missing is narrower than the item claimed.
- **Phase 12's testing item is ◐, not 📋.** Four MCP suites drive `tools/call` against a real
  node. Conformance against the specification and agent-query latency figures are still
  absent, which is what the item now says.
- **Phase 12 was headed 📋 Planned** while six of its nine steps were complete. Corrected.
- **The 0.3.2 fixes were not recorded at all.** Five commits between 2026-08-19 and
  2026-08-20 — sort refusal, emptied-query refusal, shard release on shutdown, node identity
  persistence, and the validation suite's timeout probe — are now archived under
  [0.3.2 hardening](docs/ROADMAP-ARCHIVE.md#032-hardening-2026-08-1920--done).
- **Two code-health files grew rather than shrank** since the 0.3.1 review:
  `node_orchestrator.rs` 9,300 → 9,683 lines, `storage/src/lib.rs` 7,600 → 8,293. Items CH1
  and CH2 carry the current figures.
- **One defect was observed on 2026-08-13 and never filed here.** `fast: false` on a numeric
  field is not honoured; it is now item OB1.

Everything else verified as the file described it: no `search_after`, no `sched_setaffinity`,
no per-arena `mallctl`, no reindex path, `should_commit_writer` still counts operations only,
`cameodb-bench` still closed-loop (it grew an open-loop mode later — see
[F2](docs/ROADMAP-ARCHIVE.md#f2--an-open-loop-load-generator), 2026-09-15), and the four code-health duplications all
still present.

## Reconciliation, 2026-09-01

A re-read of the 0.3.3 review's own fixes, against the tree rather than against the commits that
claimed them. Five corrections; the pattern in four of them is the same, and worth naming: a fix
that closes a defect on the path it was found on, while the *sibling* path — the other arm of a
match, the other framing of the same input, the second hop of the same forward — keeps the
behaviour the fix was written to remove.

- **[OB5](docs/ROADMAP-ARCHIVE.md#ob5--one-batch-can-index-the-same-id-twice) was ✅ and is only now done.** Coalescing
  the adds was right; the deletes still read "did this id exist" from each `insert` in turn, which
  a delete earlier in the same batch had already emptied. Reproduced, then fixed and pinned.
- **[OB7](docs/ROADMAP-ARCHIVE.md#ob7--the-validator-and-the-writer-disagree-about-floats-in-integer-fields) had a
  sibling.** Element-wise list typing, landed the same day, made a *nested* list read as its
  inner element type — so the disagreement OB7 closed for floats reopened one level down.
- **[OB3](docs/ROADMAP-ARCHIVE.md#ob3--a-single-write-or-delete-can-land-on-the-wrong-shard) made an unbounded pattern
  reachable from every write.** Forwarding had no hop limit before, on the bulk paths only; OB3
  extended it to single writes and deletes. Bounded now, with the bulk paths named as still open.
- **Two new items, both from reading the fixes rather than the code they fixed:**
  [OB10](docs/ROADMAP-ARCHIVE.md#ob10--the-record-limit-meant-different-things-depending-on-how-the-wire-split-the-line)
  and [OB11](docs/ROADMAP-ARCHIVE.md#ob11--reasons-and-totals-that-went-missing-on-the-way-out), plus
  [C7](docs/ROADMAP-ARCHIVE.md#c7--a-500-printed-the-nodes-internal-error-text) from the status-classification work.
- **[CH8](docs/ROADMAP-ARCHIVE.md#ch8--the-single-write-path-clones-the-whole-schema-and-document) is correct, and its
  documentation was not.** The `has_new_field` guard reads as though it disables type evolution
  for existing fields. It does not change behaviour: `validate_document` sets `needs_evolution`
  only for fields the schema has never seen, and a value an existing field cannot hold is
  *refused* rather than widened — so evolution of an existing field is reachable only from
  initial schema sampling, which is unaffected. `evolve_field` and `should_evolve_field_static`
  now say so, because the next reader will ask.

The two file sizes in [CH1](docs/ROADMAP-ARCHIVE.md#ch1--one-scatter-gather-written-twice) and
[CH2](docs/ROADMAP-ARCHIVE.md#ch2--the-merge-primitives-deserve-their-own-module) were stale by ~1,300 and ~930 lines and
are current again. Everything else verified as the file described it: CH9's two remaining pieces,
CH10, CH11's two duplicates and two hashes, OB8's dropped offset and OB9's discarded peer errors
are all still exactly as written.

**On the order of work.** The [table](#the-order-of-work) is ordered by what each item costs to
read, and this batch ignored it: everything done since 0.3.3 is an OB or CH item opened on
2026-09-01. Defects before features is the right call and not a reason to rewrite the table — but
the table describes how the *remaining* work should be sequenced, not how work is sequenced when a
review turns up something wrong.

## Reconciliation, 2026-10-15

Opened by a report from the field: a node restarted after an unclean exit is slow to start, and
the suspicion was that recovery replays more of the WAL than it needs to. Measured rather than
read, on a release build of `dc331cf`: one node with 4 shards and ~2.5 GB of redb, killed with
`SIGKILL` mid-ingest; then three clustered nodes, one of them killed the same way.

- **The WAL replay is exact, and was never the delay.** Replay starts one past the checkpoint
  stamped into the Tantivy commit and stops at the WAL's last entry; every commit path stamps it,
  and Tantivy's merges carry the payload forward. The tails measured 1,708–20,713 entries per
  shard, replayed in 22–100 ms, and no acknowledged write was lost on either topology.
- **The delay is redb's own repair, and Phase 16 said it did not exist.** Its analysis records
  that redb's unclean restart "takes ~0 extra seconds"; that has been false since redb 2. Without
  a recorded allocator state, `Database::open` on a file left open by a crash verifies and walks
  the whole file — up to three passes — before the shard can open: 389–665 ms per 1 GB shard with
  the file in the page cache, against 5–8 ms after a clean stop, and minutes per shard read from
  disk at production sizes. Corrected in the archive, and fixed by
  [E6](docs/ROADMAP-ARCHIVE.md#e6--a-crash-restart-repaired-every-shards-redb-file).
- **[E1](#e1--stage-42--a-max-wal-size-commit-trigger) was overtaken.** It was filed as the only
  bound on worst-case replay; [F9](docs/ROADMAP-ARCHIVE.md#f9--commit-on-a-clock-not-a-count)'s commit clock and its
  backstop now bound the tail by time and by count, which is what the measurement above shows.
- **A graceful stop is clean.** Every shard's file opened without repair after `SIGTERM`, so the
  `Arc<HybridStore>` clones held by the writer, warmup and monitor threads do not outlive the
  shutdown — checked because, had they, every restart would have paid for a repair.
- **Two clustered findings, filed as observed:** a node rejoining answers a search from a partial
  ring as if it were whole ([OB25](docs/ROADMAP-ARCHIVE.md#ob25--a-search-during-a-restart-answered-short-without-saying-so)),
  and a restarted node stays in bootstrap mode while any expected peer is down
  ([OB26](docs/ROADMAP-ARCHIVE.md#ob26--a-restarted-node-waits-on-every-expected-peer-before-it-leaves-bootstrap)).
  Rejoin itself is fast: the killed node was serving 0.5 s after restart and its peers saw the
  full cluster 0.56 s after it, because a killed process's sockets close at once and Identify
  reintegrates it on the new connection.

The post-0.3.6 commits — the search budget and stage timings (`a8c61f8`), the two-phase
scatter-gather (`7c794eb`), the two MCP fixes and the retention-prune ops script — had reached
[F10](#f10--fast-field-projection-the-pages-fields-answered-from-the-columns)'s background here but
not `CHANGELOG.md`; they are recorded under `[Unreleased]`.

---

## Reconciliation, 2026-11-02

Taken ahead of the 0.3.9 cut. Every open item was checked against `git log` since 2026-10-08 and
the tree, rather than against this file.

- **Nothing open was closed unrecorded.** No commit touches N11–N17, O3–O6, OB26, OB27, F11's
  automatic merge, CH3 (`search_after` appears nowhere in the code), P5, P6, J2, J3 or K1–K3; they
  stand as filed. The only changes since the last reconciliation are the two Q items, R1 and R2.
- **Corrected here:** the header's reconciliation date (it read 2026-09-01, at 0.3.3, with three
  later passes beside it); the M group, which read ◐ with "the release cut remains" though 0.3.5
  shipped on 2026-09-28; two rows for Phase 14 in the status table, now one; the R row and R's
  decisions, which lacked `PATCH /_keys` and the provisioner's own scope — both now in decisions
  14 and 15 and in the archived R2.
- **What 0.3.9 carries:** Q1, Q2, R1, R2, and the Portuguese, Italian and fold analyzers. R3 is
  not in it, so the release notes say a key change reaches only the node that took it.
- **Next, agreed the same day:** OB27's 503 (done, `888cb27`), then P6 redesigned so a cut array
  leads with its matching elements. O3 with OB27's `forget`, CH3 and P5 follow; CH3's tie-break
  cannot be resumed from as filed and needs a total order on (sort key, id).

---

## Reconciliation, 2026-11-04

Taken at the 0.3.9 prep. Checked against `git log 55fd6a7..ef4a991` and the tree.

- **Closed since 2026-11-02, all recorded:** P6 (`69be7ec`), S1 (`7170a8e`), T1 (`538dbb2`, with
  the redirect-URI, client-name and `approval_max_age_secs` follow-ups), OB31 (`9c7e9ee`). OB27
  stays open: only its 503 is done (`888cb27`); `forget` waits on O3. OB30 is built (`2a293b5`)
  and stays ◐ until its native Windows run, which belongs with the Windows build of the release; Docker Desktop on Windows is deliberately not checked.
- **What 0.3.9 carries:** Q1, Q2, R1, R2, P6, S1, T1, OB27's 503, OB30, OB31, and the
  Portuguese, Italian and fold analyzers. R3 is not in it; the release notes and the release
  checklist's known gaps say a key change reaches only the node that took it.
- **Nothing else moved:** N11–N17, O3–O6, OB26, F11's automatic merge, CH3, P5, J2, J3 and K1–K3
  stand as filed.

## Reconciliation, 2026-11-09

Taken at the 0.3.10 prep. Checked against `git log ef4a991..e192087` and the tree.

- **0.3.9 shipped on 2026-11-05** (`3e36143`), with the Windows fixes of its two native runs
  (`2377ff6`, `65a78b2`, `2de8f17`, `0e36b72`, `21a6b43`); OB30's Windows check is in its
  record. The header, the intro and the Q, R, S and T rows said they still waited for it.
- **Closed since 2026-11-04, all recorded:** U1 (`d39d17f`), U2 (`17328c1`), U3 (`77e2e44`);
  F11's automatic reclaim (`70b8d43`); K1–K3 (`39ec6a6`); E4 (`573ff51`); OB26 with N12's
  coordinator dead surface (`e15a1a1`); V1 (`f46a946`); O4 (`352432d`); V13 (`e053091`); A8
  (`64e23ac`) and A9 (`530af04` to `e192087`); C1, closed as built by M5. N17's items fixed in
  place, each marked ✅: the second signal (`6445574`), the snapshot order, the checksum and the
  peer tasks (`95b03fe`), the audit of a 429 or 403 and the streamed search's query (`498b42a`),
  the index listing (`00ff9fb`), and the client's `007` and cut sample (`c2c6de3`).
- **Fixes with no item:** the node's shard count at startup (`963bfcd`), the cached sizes a reader
  reload kept (`25a1a4e`), a cluster answering the receiving node's refusal rather than a partial
  200 (`a2244ea`), the coordinator holding the shard stores weakly (`70b1dfd`), and `sort field
  asc` searched as words (`795ea5d`); each is in the changelog.
- **Corrected in this pass:** V's heading said 📋 Planned with V1 and V13 done; it is ◐. U3's row
  had been spliced into the 0.3.10 order table's step 6; it is back in the status table, and the
  delivered list names U1–U3.
- **Nothing else moved:** N11, the rest of N12–N17, O3, O5, O6, OB27's `forget`, CH3, P5, J2,
  J3, A10, A11, R3 and V2–V12 stand as filed. O6 still waits on O3: ARCHITECTURE.md's "no
  background polling" is as filed.

## Reconciliation, 2026-12-07

Taken a week after the 0.3.11 cut, before the next scope is set. Checked against
`git log e192087..6221e97` (94 commits) and the tree.

- **0.3.10 shipped on 2026-11-15** (`6ce9097`) and **0.3.11 on 2026-11-30** (`ad60ce3`, published
  `6d923a2`); its Windows files were rebuilt 2026-12-03 with the C runtime linked in (`ced4871`).
  The header, the intro, the status table's 12, 18, 19, P, U, W, X and Y rows, and the archive's
  Y, P5, P7, J2, J3, A2 and A10 entries still said "unreleased"; each now names its release.
- **Closed since 2026-11-09, all recorded:** W1–W7, X1, X2, Y1–Y10, P5, P7, A2, A10, C2's check
  against the 0.3.11 query shapes, and N17's field listings and string read-back (`3cf89f1`).
  Filed: F12 (`afc3020`) and CH13 (`826af0c`), both for 0.4.x; F12 was deferred the same day this
  pass was taken, with milliseconds kept as the resolution.
- **Found unrecorded:** seven changes of the 0.3.10 cycle shipped in 0.3.10 with no changelog entry
  — `min(f)`/`max(f)` clauses in the query (`0d04915`), a term or match-all page pruned and
  counted from the index (`6f88a43`), a search never closing an index that holds a writer
  (`fbafd4b`), reads not held behind writes and a reload after an idle merge (`9622b20`), delete
  by query paced to the request budget (`4f7eb9d`, recorded here under S1), field completion in
  the REPL's `delete --query` (`1c100d1`), and redb 4.4.0 → 4.6.0 (`6085845`, `082d5c5`), whose
  4.5.0 reports a damaged file as `Corrupted` where 4.4.0 panicked. All seven were added to
  0.3.10's changelog entry the same day, with an upgrade note for the delete's `"complete": false`.
- **After 0.3.11, with no item:** the jemalloc purge that named an arena jemalloc 5 does not have
  (`aece33d`), snow 0.10.2 for RUSTSEC-2026-0626 (`8d2cfe7`), and the public repository's CI
  workflows (`e702c0a` to `6221e97`); the first two are in `[Unreleased]`.
- **Corrected in this pass:** [CH2](docs/ROADMAP-ARCHIVE.md#ch2--the-merge-primitives-deserve-their-own-module)
  stood here as 📋 with both its halves recorded done (L11 on 2026-09-17, L12 on 2026-09-19); it is
  archived. The order table's C3–C6 row read ◐ with "C3 and C4 done" while C5 and C6 were archived
  done; the code-health row named CH1 alone as done of CH1–CH7, and the N row read 📋 with N1–N10
  done. One link in the archive still sent Y5 to this file.
- **Nothing else moved:** N11, the rest of N12–N17, O3, O5, O6, OB27's `forget`, CH3, CH7, A1, A3,
  A5, A11, B1, B2, E2, E3, F3, F10, R3 and V2–V12 stand as filed. N12's and N17's items were
  checked in the tree and are still present as written.

## Reconciliation, 2026-12-26

Taken with the documentation of 0.4.0 ([AA11](docs/ROADMAP-ARCHIVE.md#aa11--what-the-documents-and-comments-say)).
Checked against `git log 6221e97..00b4e4b` (110 commits) and the tree.

- **Closed since 2026-12-07, all recorded:** F13, R4–R12, Z1–Z5, OB32, OB33, OB34, AA1–AA8, AA12, AA14–AA18, and
  CH7 with the code-health sweep of the same day. AA11 and O6 closed with this pass.
- **Corrected here:** the 0.3.10 scope still said that 0.4.0 carries the mirror, and V2–V5 and R3 with it, which
  the scope of 2026-12-22 moved out; O3 still described the 10 s pull of shard maps, gone with AA18, and asked
  for a rarer one in its place.
- **Filed:** [AA19](docs/ROADMAP-ARCHIVE.md#aa19--settings-that-nothing-reads-and-three-commands-that-need-client),
  [AA20](docs/ROADMAP-ARCHIVE.md#aa20--a-member-without-its-metadata-serves-its-own-shards-as-if-they-were-all) and
  [AA21](docs/ROADMAP-ARCHIVE.md#aa21--a-delete-by-query-judges-its-limit-on-the-nodes-that-answered).
- **Added while they were checked:** [AA22](docs/ROADMAP-ARCHIVE.md#aa22--a-refused-node-that-had-gone-kept-the-cluster-from-creating-an-index), and
  [AA23](docs/ROADMAP-ARCHIVE.md#aa23--members-do-not-always-agree-on-refusing-a-new-node),
  [AA24](docs/ROADMAP-ARCHIVE.md#aa24--a-strangers-refusal-stops-members-that-hold-no-documents) and
  [AA25](docs/ROADMAP-ARCHIVE.md#aa25--two-members-that-moved-apart-find-each-other-after-five-minutes) and
  [AA26](docs/ROADMAP-ARCHIVE.md#aa26--a-member-that-comes-back-stops-a-new-node-over-an-index-that-is-gone) and
  [AA27](docs/ROADMAP-ARCHIVE.md#aa27--the-clusters-id-from-the-moment-it-is-formed-and-its-name-compared), all done the same day.
- **The end-to-end review of the same day:** [AA28 to AA54](docs/ROADMAP-ARCHIVE.md#the-review-of-2026-12-26-one-node-and-the-cluster-end-to-end), done by 2026-12-27.
  It filed [AA55](docs/ROADMAP-ARCHIVE.md#aa55--a-limit-on-the-clauses-of-a-query), done the same day with
  [AA56](docs/ROADMAP-ARCHIVE.md#aa56--what-the-grammar-could-not-read-was-noted-without-a-limit); measuring it filed
  [AA57](docs/ROADMAP-ARCHIVE.md#aa57--a-long-phrase-and-a-large-regex-are-several-clauses), done that day as well, which
  left [AA58](#aa58--a-prefix-a-range-and-a-regex-hold-a-bit-for-every-document) for later.
- **Added after the review:** [Z8](docs/ROADMAP-ARCHIVE.md#z8--the-console-apart-from-studio), done 2026-12-27.
- **Found by the checks of 2026-12-28:** [AA59](docs/ROADMAP-ARCHIVE.md#aa59--an-rpm-upgrade-replaces-an-edited-configuration), done the same day.
  Measuring [AA60](#aa60--a-file-that-grows-with-every-commit) led to [AA61](docs/ROADMAP-ARCHIVE.md#aa61--a-write-stream-wrote-400-documents-at-a-time), a write stream four times as fast, done that day too,
  and to [F14](#f14--a-write-flushed-to-a-log-its-pages-later), a log for the writes: the first large item after 0.4.0.
- **0.4.0 was released on 2026-12-29** (`v0.4.0` on `50fc663`): AA19 to AA57, AA59, AA61 to AA65 and Z8 are done. Z6 and Z7 are not part of it.
- **Nothing else moved:** N11, the rest of N12–N17, O3, O5, OB27's `forget`, CH3, CH13–CH15, A1, A3, A5, A11, B1,
  B2, E2, E3, F3, F10, F12, R3, V2–V12, Z6, Z7, AA9, AA10 and AA13 stand as filed.

---

## The 0.3.10 scope, 2026-11-09

Agreed after [V. Cluster HA](#v-cluster-ha--replication-the-two-node-mirror-and-elasticity--partial) was filed: 0.3.10 carries
smaller work and the groundwork that makes 0.4.0's cluster and replication work safer, with no
change to the storage format, which X1 then made (below). V's phase 1, the mirror, was then planned for
0.4.0, its incompatibility confined to clusters ([V2](#v2--document-versions-and-delete-markers)'s
decision); on 2026-12-22 it moved to a later 0.4.x ([After 0.3.11](#after-0311-2026-12-07)).

- **Already built, in `[Unreleased]`:** U1 and U2, the CJK analyzers; the stale document count;
  the startup shard count.
- **Features:** [F11](docs/ROADMAP-ARCHIVE.md#f11--the-disk-a-delete-frees-was-never-returned)'s automatic reclaim of deleted
  documents behind a setting, and min and max ([K1](docs/ROADMAP-ARCHIVE.md#k1--min-and-max-in-the-engine)–[K3](docs/ROADMAP-ARCHIVE.md#k3--the-surface)).
- **Required:** ✅ the three libp2p advisory exceptions in `deny.toml` expired 2026-12-31 —
  renewed, or retired by a kameo release on libp2p 0.57; and the dependency updates left for after
  the 0.3.9 cut (`toml_writer`, `serde-saphyr`) (**done 2026-11-09**: kameo 0.22.2 is still the
  latest, so the exceptions are renewed to review-by 2027-03-31; `serde-saphyr` 2.0.0 → 2.1.1,
  `toml` 1.2.0 → 1.2.1 with `serde_spanned` and `toml_datetime`, `toml_writer` already at its
  latest 1.2.0).
- **Cluster groundwork, serving partitioned clusters now:**
  [V1](docs/ROADMAP-ARCHIVE.md#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data) (reproduce, then refuse),
  [OB26](docs/ROADMAP-ARCHIVE.md#ob26--a-restarted-node-waits-on-every-expected-peer-before-it-leaves-bootstrap) with
  [N12](#n12--dead-surface-and-the-comments-that-no-longer-match)'s coordinator dead surface,
  [V13](docs/ROADMAP-ARCHIVE.md#v13--a-node-whose-disks-move-to-another-machine-rejoins-as-itself), the cluster items of
  [N17](#n17--smaller-items-filed-so-they-are-not-lost) (the snapshot persisted out of order, the
  checksum's `DefaultHasher`, the peer tasks outside the cancellation token), and
  [O4](docs/ROADMAP-ARCHIVE.md#o4--the-request-budget-crosses-the-wire).
- **Small correctness and security fixes from N17:** a streamed search logs the caller's query at
  `info!` and carries no audited query; a request refused with 429 or 403 is audited as `allowed`;
  a plain index listing churns the open-index cap; the two reported client items (`007` read as a
  number, the format sniff cut inside a multibyte character), confirmed first. The second-signal
  "force" item is rechecked first: `main.rs` now exits on a second signal.
- **A safety net for 0.4.0:** [E4](docs/ROADMAP-ARCHIVE.md#e4--two-compatibility-paths-with-no-end-to-end-test) — an index
  and a WAL tail written by 0.3.x, checked in as fixtures, so 0.4.0 proves it opens them.
- **Corrected the same day:** [C1](docs/ROADMAP-ARCHIVE.md#m5--per-index-capability-subtraction), per-index role
  overrides, listed as Phase 14's open stage, was built as M5 on 2026-09-25 (`index_overrides`)
  and never closed here.
- **Added the same day, agent guidance:** [A8](docs/ROADMAP-ARCHIVE.md#a8--what-a-field-tells-an-agent-about-matching-it)
  and [U3](docs/ROADMAP-ARCHIVE.md#u3--raw_fold-a-whole-value-matched-in-any-case), `raw_fold`, the groundwork for
  better-organised indexes, and [A9](docs/ROADMAP-ARCHIVE.md#a9--a-string-value-that-finds-nothing-is-retried-in-its-other-spellings), all done. Schema changes and reindexing of existing indexes are the last resort, not part of this.
- **Added 2026-11-13, the mixed-workload review:** [W1–W7](docs/ROADMAP-ARCHIVE.md#w-mixed-workload-review--done) — a node taking searches, bulk and
  single writes and deletes by query at once, reviewed after the changes of 2026-11-11 that
  stopped reads waiting behind writes. All seven done the same day; no storage format or config
  change.
- **Added 2026-11-13, stored documents compressed:** [X1](docs/ROADMAP-ARCHIVE.md#x1--a-document-row-is-lz4-compressed-against-its-indexs-own-first-documents).
  Done the same day. This is a storage format change after all: a 0.3.9 node cannot read a row
  0.3.10 has compressed, so there is no downgrade once 0.3.10 has written to a data directory.
  There is nothing to configure, and nothing to migrate: rows written before are read as they
  are, and `cameodb compact --rewrite` compresses them.
- **Added 2026-11-14, zstd beside LZ4:** [X2](docs/ROADMAP-ARCHIVE.md#x2--zstd-as-a-nodes-choice-for-the-rows-it-writes).
  Done the same day. `[storage] document_compression`, `"lz4"` by default; no further change
  to what 0.3.9 can read, which was already nothing 0.3.10 compressed.
- **Not in 0.3.10:** N11, which opens V's phase 2, and V2–V5 and R3, planned then for 0.4.0 and since
  moved past it. CH3 and P5 stand as filed.

### The order of the remaining work

Set 2026-11-09, cheapest and most certain first. Steps 1–3 are independent of the cluster.
Steps 4–8 are validated together by a `cluster.sh` run on a freshly built image, which also gives
K2's merge and the refusal fix (`a2244ea`) their first multi-node check.

| # | Step | Why here |
|---|---|---|
| 1 ✅ | Rechecks: the second-signal "force" item; the client's `007` read as a number; the format sniff cut inside a multibyte character — all three confirmed and fixed 2026-11-09 | Each either closes or becomes a confirmed bug, which sizes step 2 |
| 2 ✅ | The audit and logging fixes: the streamed search's query at `info!` and its missing audited query; 429 and 403 audited as `allowed`; a plain index listing churning the open-index cap — all three fixed 2026-11-09 | Small, local, and the first two are security fixes |
| 3 ✅ | [E4](docs/ROADMAP-ARCHIVE.md#e4--two-compatibility-paths-with-no-end-to-end-test)'s fixtures — 0.3.0 and 0.3.9, done 2026-11-09 | Before any 0.4.0 storage work, so they are written by a real 0.3.x build |
| 4 ✅ | [N17](#n17--smaller-items-filed-so-they-are-not-lost)'s cluster bugs: the snapshot persisted out of order, the checksum's `DefaultHasher` → xxh3, the peer tasks outside the cancellation token — all three fixed 2026-11-09 | Small real bugs under everything after them |
| 5 ✅ | [OB26](docs/ROADMAP-ARCHIVE.md#ob26--a-restarted-node-waits-on-every-expected-peer-before-it-leaves-bootstrap) with [N12](#n12--dead-surface-and-the-comments-that-no-longer-match)'s coordinator dead surface — done 2026-11-09 | About a day, mostly deletion; the join path step 6 changes |
| 6 ✅ | [V1](docs/ROADMAP-ARCHIVE.md#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data): reproduce, then refuse — done 2026-11-09, reproduced on a 0.3.9 image | On the bootstrap step 5 leaves |
| 7 ✅ | [O4](docs/ROADMAP-ARCHIVE.md#o4--the-request-budget-crosses-the-wire) — done 2026-11-09 | The field is optional on the wire, so mixed versions still work |
| 8 ✅ | [V13](docs/ROADMAP-ARCHIVE.md#v13--a-node-whose-disks-move-to-another-machine-rejoins-as-itself): a `cluster.sh` phase and a DEPLOYMENT procedure — done 2026-11-09 | Exercises everything above |
| [W1](docs/ROADMAP-ARCHIVE.md#w1--an-index-lost-its-idle-commit-when-its-writer-thread-was-replaced) | An index lost its idle commit when its writer thread was replaced — the supervisor reads the live writer channel, and a write replaces a supervisor that is gone | — | 2026-11-13 | ✅ |
| [W2](docs/ROADMAP-ARCHIVE.md#w2--the-operation-backstop-committed-ahead-of-the-interval-under-bulk) | The operation backstop committed ahead of the interval under bulk — 100 × `default_batch_size`, up from 20 ×; bulk +7% | — | 2026-11-13 | ✅ |
| [W3](docs/ROADMAP-ARCHIVE.md#w3--a-delete-by-query-checked-every-match-against-the-store-under-ingestion) | A delete by query checked every match against the store under ingestion — only behind an uncommitted delete now; the count is the index's own | — | 2026-11-13 | ✅ |
| [W4](docs/ROADMAP-ARCHIVE.md#w4--reader-reloads-were-not-serialized) | Reader reloads were not serialized — one at a time per index; a commit waits, a search skips | — | 2026-11-13 | ✅ |
| [W5](docs/ROADMAP-ARCHIVE.md#w5--three-small-hardening-changes-on-the-write-path) | Three small hardening changes on the write path — unstarted jobs refused at shutdown, the coalesced batch reply split checked, one batch per bulk request | — | 2026-11-13 | ✅ |
| [W6](docs/ROADMAP-ARCHIVE.md#w6--one-kind-of-request-could-take-every-permit-at-the-door) | One kind of request could take every permit at the door — searches and writes each hold at most three quarters; a refused request's body is read before the `503` | — | 2026-11-13 | ✅ |
| [W7](docs/ROADMAP-ARCHIVE.md#w7--reads-stalled-once-a-worker-held-its-limit-of-set-aside-writes) | Reads stalled once a worker held its limit of set-aside writes — a queue per kind on every worker | — | 2026-11-13 | ✅ |
| [X1](docs/ROADMAP-ARCHIVE.md#x1--a-document-row-is-lz4-compressed-against-its-indexs-own-first-documents) | A document row is LZ4-compressed against its index's own first documents — an append-only 64 KB dictionary, text rows 29–61% of their bytes, bulk +20%; `compact --rewrite` compresses what was written before; 0.3.9 cannot read it | — | 2026-11-13 | ✅ |
| — ✅ | The `deny.toml` exceptions and the deferred dependency updates — done 2026-11-09 | Any time before 2026-12-31 |

**Validated 2026-11-09.** Two full `cluster.sh` runs on images built fresh from HEAD passed 54 of
54 checks each (a third, with the checks below added, 56 of 56), the new *peer down*, *newcomer* and *moved disks* phases among them. The first
found one regression of step 6's — the coordinator held the shard stores strongly, so every store
stayed open past shutdown — fixed in `70b1dfd` and gone from the second run's log. A 0.3.9 image
built from `3e36143` then ran the *peer down* and *newcomer* phases and failed them as filed: two
nodes with the third down held only their own 4 shards each after 8 s (OB26), and node3 started
empty was taken in, the ring grew from 8 shards to 12, and 5 rewritten documents were still found
in their old version (V1). After the runs the suite gained a min/max check merged across the nodes
(K2), which the order above expected the run to give and no phase had asked for.

---

## The 0.3.11 scope, 2026-11-28

**Released 2026-11-30.** Every item below shipped in 0.3.11 (`ad60ce3`); the record stays here, beside
[the 0.3.10 scope](#the-0310-scope-2026-11-09), as the agreement it was.

Agreed 2026-11-28, after 0.3.10 was released on 2026-11-15: 0.3.11 widens what an index can be
asked — source code and other structured text, substrings and regular expressions, and the inside
of a json value — with no change to the storage format. Every item is a new name or an opt-in
declaration, so no existing index changes until its schema asks for something new.

- **Already built, in `[Unreleased]`:** [Y1](docs/ROADMAP-ARCHIVE.md#y1--code-analyzers-identifiers-read-in-any-naming-convention),
  the `code`, `code_ident` and `code_stem` analyzers.
- **Analyzers:** ✅ [Y2](docs/ROADMAP-ARCHIVE.md#y2--trigram-and-default_fold), `trigram` and `default_fold` — **done 2026-11-28**.
- **Ghost fields:** ✅ [Y3](docs/ROADMAP-ARCHIVE.md#y3--ghost-functions-a-value-transformed-before-it-is-analysed), a short list
  of functions applied to a ghost's value before it is analysed, and ✅
  [Y4](docs/ROADMAP-ARCHIVE.md#y4--leading-wildcards-answered-from-ghosts), `*suffix` and `*infix*` answered from the
  ghosts that make them cheap — **done 2026-11-28**.
- **Regular expressions:** ✅ [Y5](docs/ROADMAP-ARCHIVE.md#y5--term-regex), `field:/pattern/` over a field's terms — **done 2026-11-29** — and
  ✅ [Y6](docs/ROADMAP-ARCHIVE.md#y6--grep-a-regex-over-stored-text), a regex over the stored text with the matching lines
  returned — the search code is mostly asked for — **done 2026-11-29**.
- **JSON:** ✅ [P5](docs/ROADMAP-ARCHIVE.md#p5--native-json-fields-paths-typed-values-ranges), as decided 2026-10-21 —
  paths, typed values, dates and ranges at a path, and the paths an index holds listed — **done
  2026-11-28**. [J2](docs/ROADMAP-ARCHIVE.md#j2--a-json-field-should-mean-subfield-addressing)
  closed with it, and [J3](docs/ROADMAP-ARCHIVE.md#j3--the-flattening-lane-and-the-reference-that-describes-neither-lane-correctly)'s
  reference rewrite was done in the same pass. ✅ [P7](docs/ROADMAP-ARCHIVE.md#p7--a-sort-on-a-json-path), a sort on a path,
  added to the scope and done the same day.
- **Tooling:** ✅ [Y7](docs/ROADMAP-ARCHIVE.md#y7--the-code-index-loader), the code index loader, with C and C++ — checked
  against a large C++ codebase, 13.7 million lines — **done 2026-11-29**.
- **Added 2026-11-29:** ✅ [Y9](docs/ROADMAP-ARCHIVE.md#y9--mcp-search-answers-shaped-for-the-agent-reading-them), MCP search
  answers as a table with flag defaults stated once, and ✅
  [Y10](docs/ROADMAP-ARCHIVE.md#y10--several-searches-in-one-call-and-the-head-of-each-long-string), `queries` and
  `chars` — both from measuring an agent navigating the code index against one using a shell —
  **done 2026-11-29**.
- **Added 2026-11-30:** ✅ [A10](docs/ROADMAP-ARCHIVE.md#a10--the-values-a-field-holds-counted-over-the-matches), a field's
  values counted over the matches — **done 2026-11-30**; with it ✅ A2's syntax resource, `cameodb://syntax`, ✅ N17's field-set
  and string read-back items, and ✅ a check of C2 against the shapes Y5, Y6 and A10 added — **all
  done 2026-11-30**. ✅ libp2p 0.56 → 0.57, with kameo from its repository at a pinned commit until
  it releases the move: eighteen advisory exceptions retired, three left — **done 2026-11-30**.

The order: Y2 first, because Y4 and Y6 build on `trigram`; then Y3 and Y4; Y5 before Y6, which
shares its query-side plumbing; P5 on its own track; Y7 alongside, as each piece lands in the
engine.

---

# Active work

## After 0.3.11, 2026-12-07

**The 0.4.0 scope, set 2026-12-22.** 0.4.0 carries what is built since 0.3.11 and what finishes
it, and not the mirror:

- [F13](docs/ROADMAP-ARCHIVE.md#f13--one-redb-file-per-index-in-the-indexs-directory), one redb file per index in each
  shard, with its cache budget measured and built: done 2026-12-22. Its upgrade is one-way, so it
  is released and used before replication is built on it.
- [R4–R12](#r-key-and-tenant-provisioning--partial), the access model: done 2026-12-20.
- The four settings that moved to `[limits]` in 0.3.3 no longer read under their old names, as
  0.3.3 announced for 0.4.0: a file that sets one is refused, naming its new place. Done
  2026-12-22, with the configs `config-manager.sh` writes, which still used them. Those now
  state a profile, and `generate-config --profile` writes what each profile requires.
- The checks, on 2026-12-22 and again on 2026-12-25 with everything added since
  ([AA12](docs/ROADMAP-ARCHIVE.md#aa12--the-checks-before-040-is-cut)): the workspace tests, every suite and the cluster suite on a build of
  the final code; data written by 0.3.11 opened with every document, after a clean stop and after
  a kill; and the benchmark against the 0.3.11 image. Over four rounds in alternating order, bulk
  loads were 1% slower and searches 2%, within the spread of the rounds; single writes took 3–8%
  longer in three rounds and 28% less in one, on btrfs volumes, which run at one of two speeds. On
  ext4 and XFS a cluster's writes are not slower than 0.3.11's. The tests found two nodes started at the same moment
  staying apart on macOS, since redials left from the cluster port: fixed.

**Added 2026-12-23:** [Z1–Z5](#z-the-system-store-and-what-it-serves--partial), the system store with
the editable MCP texts and answers and the built-in Studio on it. Z6 and Z7 are not part of it.
[Z8](docs/ROADMAP-ARCHIVE.md#z8--the-console-apart-from-studio), added and done 2026-12-27, moves what
manages the node out of Studio to a Console at `/console/`.

**Added 2026-12-25:** [AA15–AA18](#aa-pre-040-whole-code-review--partial), a cluster that coordinates on
events: an index is created only on whole rings, an exchange with a peer is retried until it is
answered, the 10 s pull and the 30 s sweep are gone, and health names a peer that is not in sync. All
done 2026-12-25.

Also for 0.4.0, [OB32](docs/ROADMAP-ARCHIVE.md#ob32--a-damaged-index-file-stops-the-recovery-of-its-neighbours):
a damaged index file affects that index only, and health names it. Done 2026-12-23. And
[OB33](docs/ROADMAP-ARCHIVE.md#ob33--a-batch-stored-in-part-answered-as-one-stored-whole): a bulk
write that did not store every document answers `207`. Done 2026-12-23. And
[OB34](docs/ROADMAP-ARCHIVE.md#ob34--a-cluster-search-did-not-count-the-shards-it-missed): a
cluster's search answer accounts for every shard it is missing. Done 2026-12-23.

**Moved out of 0.4.0:** V's phase 1, the mirror
([V2](#v2--document-versions-and-delete-markers)–[V5](#v5--the-mirror-two-nodes-every-document-on-both)),
planned for it until 2026-12-22, is for a later 0.4.x, probably 0.4.1. V2 needs no migration on a
single node, so 0.4.0's stays the one storage migration; a cluster upgrades once more, by a full
restart, when it comes. CH13 and the library upgrades,
[CH14](#ch14--tantivy-027) and [CH15](#ch15--redb-5), are planned for the 0.4.x cycle; F12 is
deferred, and times stay in milliseconds for now.

Agreed 2026-12-07, ahead of that work: a code-health sweep of the shard, storage and config code
that V2–V5 will change, so they are made in code that says each thing once. No change to the wire
or the storage format, and no behaviour change except the config refusal below.

- ✅ [CH7](docs/ROADMAP-ARCHIVE.md#ch7--the-string-fast-collector-repeats-the-macros-body), the string-fast collector folded
  into `collect_sorted!`, with the ip and json-path sorts — **done 2026-12-07**.
- ✅ [N17](#n17--smaller-items-filed-so-they-are-not-lost)'s *Small* items that stand alone:
  `TantivyFieldType::as_str` and `Display`, `parse_exact_id_query`'s constant flag, the cluster
  crate's UUID doc, and the date parsing repeated in `schema.rs` — **done 2026-12-07**.
- ✅ N17's *Config* clamp: a `default_search_limit` of 0 refused as `max_search_limit = 0` is,
  not changed to 1 — **done 2026-12-07**.
- ✅ [N12](#n12--dead-surface-and-the-comments-that-no-longer-match)'s shard, storage and client
  dead surface, and the doc comments on the wrong items — **done 2026-12-07**, with the one-phase
  shard search that only the unspawned actor reached; the storage crate's test-only methods are
  left.
- ✅ [N15](#n15--per-index-state-and-node-state-each-with-one-owner)'s storage half, the step
  before F13: what a shard holds for each index is one entry of one map, and the three per-index
  locks go once nobody holds them — **done 2026-12-13**.

Agreed 2026-12-19, with no release set: [R4–R12](#r-key-and-tenant-provisioning--partial), the
access model's next step. Tenants become companies that administer their own keys, groups of
indexes live in the key files, and `maintainer` is a new role; around them come adoption of
existing indexes, read shares, suspended and expiring keys, and rate limits per key and per tenant.
R4 and R5, small fixes that stand alone, are done (2026-12-19), R6, the groups, the same day, and
R7, adoption, R8, the `maintainer` role, R9, tenant administrators, R10, read shares, and R11,
suspended and expiring keys, and R12, rate limits per key and per tenant with measured defaults
in the packaged configurations, on 2026-12-20. R4–R12 are done.

## The order of work

Ordered by what the work costs rather than by what it is worth, agreed 2026-08-15: each item
is a prerequisite for reading the next one clearly. The *Opened* column is when the item was
first written down here, so the chronology stays visible under the cost ordering.

| # | Item | Phase | Opened | Status |
|---|---|---|---|---|
| [A1](#a1--mcp-streaming) | MCP streaming | 12 | 2026-08-15 | 📋 |
| [A2](docs/ROADMAP-ARCHIVE.md#a2--the-documentation-pass) | The documentation pass — the syntax reference's home, `cameodb://syntax`, done 2026-11-30 | 12 | 2026-08-15 | ✅ |
| [A3](#a3--protocol-compliance-tests-and-agent-query-benchmarks) | Protocol-compliance tests and agent-query benchmarks | 12 | 2026-08-15 | ◐ |
| [A4](docs/ROADMAP-ARCHIVE.md#a4--what-a-schema-listing-says-about-id-for-projection-and-for-sorting) | What a schema listing says about `id`, for projection and for sorting | 12 | 2026-08-15 | ✅ |
| [A5](#a5--semantic-routing) | Semantic routing | 12 | 2026-08-05 | 📋 |
| [A6](docs/ROADMAP-ARCHIVE.md#a6--the-syntax-reference-has-drifted-from-the-engine) | The syntax reference has drifted from the engine | 12 | 2026-08-27 | ✅ |
| [A7](docs/ROADMAP-ARCHIVE.md#a7--a-short-page-and-a-stale-count-say-nothing-about-why) | A short page and a stale count say nothing about why | 12 | 2026-08-27 | ✅ |
| [A8](docs/ROADMAP-ARCHIVE.md#a8--what-a-field-tells-an-agent-about-matching-it) | What a field tells an agent about matching it | 12 | 2026-11-09 | ✅ |
| [A9](docs/ROADMAP-ARCHIVE.md#a9--a-string-value-that-finds-nothing-is-retried-in-its-other-spellings) | A string value that finds nothing is retried in its other spellings | 12 | 2026-11-09 | ✅ |
| [A10](docs/ROADMAP-ARCHIVE.md#a10--the-values-a-field-holds-counted-over-the-matches) | The values a field holds, counted over the matches — `metrics.values`; done 2026-11-30 | 12 | 2026-11-09 | ✅ |
| [A11](#a11--a-field-declared-a-list) | A field declared a list — descriptions carry it | 12 | 2026-11-09 | 💭 |
| [B1](#b1--2f2--cpu-arenas-for-write--read--merge) | 2f.2 — CPU arenas for write / read / merge | 13 | 2026-08-08 | 📋 |
| [B2](#b2--2f3--per-arena-jemalloc-stats) | 2f.3 — per-arena jemalloc stats | 13 | 2026-08-08 | 📋 |
| [C1](docs/ROADMAP-ARCHIVE.md#m5--per-index-capability-subtraction) | Per-index role overrides — built as M5 on 2026-09-25 (`index_overrides`), closed here 2026-11-09 | 14 | 2026-07-30 | ✅ |
| [C2](#c2--query-complexity-caps) | Query complexity caps — checked 2026-11-30 against grep, term regex and values: bounded by the index, no cap added | 14 | 2026-08-10 | 💭 |
| [C3](docs/ROADMAP-ARCHIVE.md#c3--fail-closed-on-unauthenticated-internal) … [C6](docs/ROADMAP-ARCHIVE.md#c6--redact-the-cluster-psk-in-debug) | Posture hardening: four items from the 2026-09-01 review — all four done | 14 | 2026-09-01 | ✅ |
| [C7](docs/ROADMAP-ARCHIVE.md#c7--a-500-printed-the-nodes-internal-error-text) | A `500` printed the node's internal error text | 14 | 2026-09-01 | ✅ |
| [D1](#d1--reindex) | Reindex — built as V11 | 15 | 2026-08-15 | 📋 |
| [D2](#d2--replication) | Replication — built as V5 and V9 | 15 | 2026-08-15 | 📋 |
| [D3](#d3--migration) | Migration — built as V10 and V12 | 15 | 2026-08-15 | 📋 |
| [E1](#e1--stage-42--a-max-wal-size-commit-trigger) | Stage 4.2 — a max-WAL-size commit trigger — overtaken by F9's commit clock and backstop | 16 | 2026-08-19 | ⏭️ |
| [E2](#e2--stage-3s-deeper-warming-options) | Stage 3's deeper warming options | 16 | 2026-08-19 | 📋 |
| [E3](#e3--measure-recovery-on-the-reporting-node) | Measure recovery on the reporting node — with `quick_repair` on and off | 16 | 2026-08-19 | 📋 |
| [E4](docs/ROADMAP-ARCHIVE.md#e4--two-compatibility-paths-with-no-end-to-end-test) | Two compatibility paths with no end-to-end test — fixtures written by 0.3.0 and 0.3.9, opened by this build | 16 | 2026-08-19 | ✅ |
| [E6](docs/ROADMAP-ARCHIVE.md#e6--a-crash-restart-repaired-every-shards-redb-file) | **A crash restart repaired every shard's redb file** — up to three passes over each file before the shard opened; `[storage] quick_repair`, on by default, records the allocator state per commit, and a repair is now logged. 1 GB shard: 2.1–2.5 s → 12–18 ms | 16 | 2026-10-15 | ✅ |
| [F1](#f1--the-cost-of-a-durable-commit-under-read-load) | The cost of a durable commit under read load — deferred: redb has no middle durability level, and building one trades the guarantee this node keeps | — | 2026-08-10 | 💭 |
| [F2](docs/ROADMAP-ARCHIVE.md#f2--an-open-loop-load-generator) | An open-loop load generator | — | 2026-09-15 | ✅ |
| [F3](#f3--take-unkeyed-searches-off-the-coordinator) | Take unkeyed searches off the coordinator — standalone half done, clustered half turned down: the published ring lags the coordinator | — | 2026-08-10 | ◐ |
| [F4](docs/ROADMAP-ARCHIVE.md#f4--the-bulk-paths-asked-the-coordinator-before-they-knew-they-needed-to) | The bulk paths asked the coordinator before they knew they needed to | — | 2026-09-02 | ✅ |
| [F5](#f5--concurrency-sweep-measured-2026-09-02) | Concurrency sweep on the release build — the operating point, and bulk's serialization measured | — | 2026-09-02 | ✅ |
| [F6](#f6--what-fsync-actually-costs-measured-2026-09-02) | What fsync actually costs — and why turning it off is a reallocation, not a speedup | — | 2026-09-02 | ✅ |
| [F7](#f7--the-request-timeout-sheds-the-client-not-the-work) | The request timeout sheds the client, not the work — measured: goodput goes to zero, not down | — | 2026-09-15 | ✅ |
| [F8](docs/ROADMAP-ARCHIVE.md#f8--the-overload-gates-do-not-cover-the-bulk-write-path) | The overload gates do not cover the bulk write path — health fixed, both lanes gated, admission predicting against a measured spread, and bulk folded into the service estimate by `490608b`. All three items closed; the re-measurement is [M6](docs/ROADMAP-ARCHIVE.md#m6--close-and-re-measure-the-bulk-lane) | — | 2026-09-17 | ✅ |
| [CH1](docs/ROADMAP-ARCHIVE.md#ch1--one-scatter-gather-written-twice) … [CH7](docs/ROADMAP-ARCHIVE.md#ch7--the-string-fast-collector-repeats-the-macros-body) | Code health, seven items — all but CH3 done, CH7 on 2026-12-07 | — | 2026-08-16 | ◐ |
| [CH11](docs/ROADMAP-ARCHIVE.md#ch11--routing-key-derivation-is-written-four-times-with-two-algorithms) | Routing-key derivation, four spellings and two hashes — closed ahead of the split | — | 2026-09-01 | ✅ |
| [CH8](docs/ROADMAP-ARCHIVE.md#ch8--the-single-write-path-clones-the-whole-schema-and-document) … [CH12](docs/ROADMAP-ARCHIVE.md#ch12--write-path-serialization-and-round-trip-waste) | Code health, write-path efficiency, five items — all done | — | 2026-09-01 | ✅ |
| [CH14](#ch14--tantivy-027) | tantivy 0.27 — taken only if the stems stay the same | — | 2026-12-23 | 📋 |
| [CH15](#ch15--redb-5) | redb 5 — after CH14, once 5.0.2 is out | — | 2026-12-23 | 📋 |
| [OB1](docs/ROADMAP-ARCHIVE.md#ob1--fast-false-is-not-honoured-on-a-numeric-field) | `fast: false` is not honoured on a numeric field — landed ahead of [J2](docs/ROADMAP-ARCHIVE.md#j2--a-json-field-should-mean-subfield-addressing), whose override it would otherwise have eaten | 18 | 2026-08-13 | ✅ |
| [J1](docs/ROADMAP-ARCHIVE.md#j1--a-facet-field-cannot-be-written-to) | A facet field cannot be written to | 18 | 2026-08-27 | ✅ |
| [J2](docs/ROADMAP-ARCHIVE.md#j2--a-json-field-should-mean-subfield-addressing) | A json field should mean subfield addressing — built as P5, 2026-11-28 | 18 | 2026-08-27 | ✅ |
| [J3](docs/ROADMAP-ARCHIVE.md#j3--the-flattening-lane-and-the-reference-that-describes-neither-lane-correctly) | The flattening lane, and the reference that describes neither — done with P5, 2026-11-28 | 18 | 2026-08-27 | ✅ |
| [OB2](docs/ROADMAP-ARCHIVE.md#ob2--a-facet-field-cannot-be-written-to) | A `facet` field cannot be written to — the evidence behind J1 | 18 | 2026-08-27 | ✅ |
| [OB3](docs/ROADMAP-ARCHIVE.md#ob3--a-single-write-or-delete-can-land-on-the-wrong-shard) … [OB12](#ob12--the-schema-gate-deadlocked-a-fan-out-against-itself) | Correctness, ten items from the 2026-09-01 review, the re-read of its own fixes, and the 0.3.3 release check — OB3–OB12 all done | — | 2026-09-01 | ✅ |
| [OB14](#ob14--a-timed-out-request-never-leaves-the-worker-pool-and-the-node-degrades-until-it-is-restarted) | **A timed-out request never leaves the worker pool** — a `DashMap` self-deadlock in `should_commit_writer` parked every shard writer thread past a 30s TTL. Found by the first [M6](docs/ROADMAP-ARCHIVE.md#m6--close-and-re-measure-the-bulk-lane) arm, fixed and pinned the same day | — | 2026-09-25 | ✅ |
| [OB15](docs/ROADMAP-ARCHIVE.md#ob15--every-refused-request-was-an-error-line-and-under-write-overload-the-logging-cost-half-the-goodput) | **Every refused request was an `ERROR` line** — synchronous on the write path's runtime, it halved single-write goodput under overload and failed health. Refusals are now counted into one periodic summary. Found by the M6 single-write arm, fixed the same day | — | 2026-09-25 | ✅ |
| [OB16](docs/ROADMAP-ARCHIVE.md#ob16--closing-an-index-from-another-thread-lost-the-writes-in-flight-on-it) … [OB19](docs/ROADMAP-ARCHIVE.md#ob19--two-clustered-deadlocks-through-the-coordinators-mailbox) | **The pre-release concurrency audit** — eviction from another thread lost in-flight writes from search (464 of 600 in the test), schema edits and evolution overwrote each other, streaming search ran outside the concurrency limit, and two clustered mailbox deadlocks. All fixed and, where a test can force it, pinned | — | 2026-09-26 | ✅ |
| [OB20](docs/ROADMAP-ARCHIVE.md#ob20--a-fresh-cluster-can-keep-a-partial-ring-and-nothing-repairs-it) | **A fresh cluster can keep a partial ring** — 4 of 5 simultaneous starts left one node without a peer's shards (or alone), and nothing re-synced. Fixed with one connection per peer, a seed redial, and a 10 s shard-map pull; 5 of 5 now converge. Found by the new `cluster` validation suite | — | 2026-09-26 | ✅ |
| [OB21](docs/ROADMAP-ARCHIVE.md#ob21--a-peer-that-stops-answering-detected-refused-at-once-and-bounded-while-it-lasts) | **A peer that stops answering** — orchestrator forwards now share one deadline, stale peer references go on the first failure, and topology can no longer drop the newest ring. Also fixed: a kameo panic at shutdown (5.5), and a frozen peer is detected by ping within ~40 s, after which requests for it are answered at once (5.4) | — | 2026-09-26 | ✅ |
| [OB22](docs/ROADMAP-ARCHIVE.md#ob22--an-orchestrator-waited-on-peers-while-holding-its-mailbox) | **An orchestrator waited on peers while holding its mailbox** — schema canvasses and forwards ran inside it, so two nodes doing either at once waited on each other until a 5 s or 60 s timeout: bulk writes through every node all timed out, and new indexes created through every node ran at 0.1/s, most refused. Fixed; now 510 batches/s and 134 new indexes/s, none failed; several nodes minting one index at once settle it by node id, where 88 of 120 such writes were refused. Found by the cluster suite's new cross-node phase | — | 2026-09-26 | ✅ |
| [OB23](docs/ROADMAP-ARCHIVE.md#ob23--recreating-an-index-after-dropping-its-schema-lost-most-of-what-was-written) | **Recreating an index after dropping its schema lost most of what was written** — the drop's record read as a schema, the node re-minted the index from every batch, and a retyped column killed the Tantivy writer, which stayed dead until restart. 1,030 of 16,559 documents landed; now all do, a dying writer is retired and replayed, and the loader counts every failure by its file line | — | 2026-09-27 | ✅ |
| [OB24](docs/ROADMAP-ARCHIVE.md#ob24--a-and-not-b-and-a-or-not-b-parsed-cleanly-and-answered-wrongly) | **`a AND NOT b` and `a OR NOT b` parsed cleanly and answered wrongly** — a `NOT` arm under `Must`/`Should` matched nothing and nothing reported it; rewritten to `a AND -b` / `a OR (* -b)` before the parser runs | — | 2026-10-05 | ✅ |
| [OB25](docs/ROADMAP-ARCHIVE.md#ob25--a-search-during-a-restart-answered-short-without-saying-so) | **A search during a restart answered short without saying so** — a rejoining node searched 5 of 9 shards and reported `failed: 0`; on one node, HTTP serves before the replayed tail is committed. Both fixed the same day | — | 2026-10-15 | ✅ |
| [OB26](docs/ROADMAP-ARCHIVE.md#ob26--a-restarted-node-waits-on-every-expected-peer-before-it-leaves-bootstrap) | **A restarted node waits on every expected peer before it leaves bootstrap** — reproduced 2026-10-18: real, and invisible to clients, because the snapshot and any never-restarted peer carry the map. Built 2026-11-09: no bootstrap mode, the exchange runs with any peer down, and the unread DHT shard records are gone; validated by `cluster.sh` and reproduced on 0.3.9 | — | 2026-10-15 | ✅ |
| [OB27](#ob27--a-replaced-node-never-leaves-the-cluster) | **A replaced node never leaves the cluster** — a node rebuilt with an empty data directory leaves its old identity's shards on every ring for good: writes to their key ranges answer 500, and the new node cannot learn an existing schema (503). The 500 is now a 503 (`888cb27`); `forget` needs O3 | — | 2026-10-18 | ◐ |
| [OB28](docs/ROADMAP-ARCHIVE.md#ob28--two-range-shapes-were-dropped-without-a-word-or-failed-the-search) | **Two range shapes were dropped without a word or failed the search** — `field:[* TO *]` answered zero unreported, and a range on a json field was a 500; both are now reported dropped clauses, refused with 400 when nothing else is left | — | 2026-10-21 | ✅ |
| [OB29](docs/ROADMAP-ARCHIVE.md#ob29--what-verifying-ob28-over-mcp-found) | **What verifying OB28 over MCP found** — a query whose every clause was dropped ran as match-all, a json path matched nothing unreported, and `validate_query` called a path an unknown field | — | 2026-10-21 | ✅ |
| [OB30](docs/ROADMAP-ARCHIVE.md#ob30--two-processes-can-open-one-data-directory) | **Two processes can open one data directory** — redb's file locks do not cross a container bind mount, and a node opens every store before it binds its port; two writers are what explains the `metadata.redb` found damaged on 2026-11-03. A data-directory lock taken first, with an owner record that names who holds it. Built and verified on macOS with OrbStack (`cameodb unlock`, `compact` included); Windows verified between native processes by `scripts/validate/windows.ps1`, recorded with 0.3.9 | — | 2026-11-05 | ✅ |
| [OB31](docs/ROADMAP-ARCHIVE.md#ob31--a-damaged-metadataredb-panics-the-node) | **A damaged `metadata.redb` panicked the node** — inside redb, and through two `expect`s around it. Now checked at open (6–7 ms); a single node sets the file aside and rebuilds it, a cluster member refuses with the remedy | — | 2026-11-04 | ✅ |
| [OB32](docs/ROADMAP-ARCHIVE.md#ob32--a-damaged-index-file-stops-the-recovery-of-its-neighbours) | **A damaged index file stopped the recovery of its neighbours** — a panic inside redb ended it for every index on the shard, with health `green`. Now the damage is one index's: no more writes to it, `503` where it cannot answer, and `damaged_indexes` in health | — | 2026-12-23 | ✅ |
| [OB33](docs/ROADMAP-ARCHIVE.md#ob33--a-batch-stored-in-part-answered-as-one-stored-whole) | **A batch stored in part answered as one stored whole** — the reasons were given, under a `200`. Now `207` with a `status`, and `data load`, the examples and the benchmark act on it | — | 2026-12-23 | ✅ |
| [OB34](docs/ROADMAP-ARCHIVE.md#ob34--a-cluster-search-did-not-count-the-shards-it-missed) | **A cluster search did not count the shards it missed** — a shard that failed on a node that answered was dropped from the count, and a node that was down counted as one shard. Now `stats.shards` and `errors` are added up from every node's own account, and `stats.nodes.failed` names the nodes missing | — | 2026-12-23 | ✅ |
| [F9](docs/ROADMAP-ARCHIVE.md#f9--commit-on-a-clock-not-a-count) | **Commit on a clock, not a count** — bulk ingest 1.8–6.6×, a trickle searchable within 2 s, single writes unchanged | — | 2026-09-26 | ✅ |
| [K1](docs/ROADMAP-ARCHIVE.md#k1--min-and-max-in-the-engine) | min and max in the engine, refused before any shard runs — a collector over the fast column, exact in its type | 19 | 2026-08-27 | ✅ |
| [K2](docs/ROADMAP-ARCHIVE.md#k2--the-merge-across-shards-and-nodes) | The merge across shards and nodes | 19 | 2026-08-27 | ✅ |
| [K3](docs/ROADMAP-ARCHIVE.md#k3--the-surface) | The surface: a `metrics` block, the SDK, and the MCP reference | 19 | 2026-08-27 | ✅ |
| [L1](docs/ROADMAP-ARCHIVE.md#l1--size-cache-invalidation-by-substring-evicts-neighbouring-indexes) … [L20](docs/ROADMAP-ARCHIVE.md#l20--the-retrospective-and-the-sequence-into-the-next-cycle) | Post-0.3.4 review group — all twenty closed; the retrospective's output is [M](docs/ROADMAP-ARCHIVE.md#m-the-035-goal-set--multi-tenant-exposure--done) | — | 2026-09-19 | ✅ |
| [M0](docs/ROADMAP-ARCHIVE.md#m0--the-architecture-review-and-the-order-of-work) … [M8](docs/ROADMAP-ARCHIVE.md#m8--re-decide-the-query-complexity-caps) | The 0.3.5 goal set — a node exposed on the internet serving several tenants from one process; M0 closed, the M1 blocker cleared, and M2–M8 done; M6's open-loop arms found and fixed [OB14](#ob14--a-timed-out-request-never-leaves-the-worker-pool-and-the-node-degrades-until-it-is-restarted) and [OB15](docs/ROADMAP-ARCHIVE.md#ob15--every-refused-request-was-an-error-line-and-under-write-overload-the-logging-cost-half-the-goodput), and were confirmed on the cut binary 2026-09-27. Released in 0.3.5 on 2026-09-28 | — | 2026-09-27 | ✅ |
| [N1](docs/ROADMAP-ARCHIVE.md#n1--head-requests-skip-authorization) … [N17](#n17--smaller-items-filed-so-they-are-not-lost) | Pre-0.3.6 whole-code review — ten defects (N1–N10) to close before the cut, then the duplication and structure behind them: one way to reach a peer, dead surface, `run_change`, typed boundaries, single owners, the `orchestrator.rs` split | — | 2026-10-07 | ◐ |
| [F10](#f10--fast-field-projection-the-pages-fields-answered-from-the-columns) | Fast-field projection — the page's fields answered from the columns, and the fetch phase skipped when they can be; the last layer of the search-economics work opened by the TS5 outage — deferred: the gain over the two-phase search is small for today's workloads, and the design is filed so it can be picked up | — | 2026-10-09 | 💭 |
| [F11](docs/ROADMAP-ARCHIVE.md#f11--the-disk-a-delete-frees-was-never-returned) | The disk a delete frees was never returned — `cameodb compact` and `--rewrite` (redb, offline), `POST /_admin/index/{index}/merge` (Tantivy, online), and `[search] reclaim_deleted_ratio` rewriting a segment past a deleted share without asking, done 2026-11-09 | — | 2026-10-16 | ✅ |
| [F12](#f12--times-reported-to-the-microsecond) | Times reported to the microsecond — a decimal `took_ms` and stage timings — deferred 2026-12-07: milliseconds stay the resolution for now, and the design is filed | — | 2026-11-30 | 💭 |
| [F13](docs/ROADMAP-ARCHIVE.md#f13--one-redb-file-per-index-in-the-indexs-directory) | One redb file per index, in the index's directory — a per-shard `_registry.redb` for names and drop markers, a drop as a file deletion, the old layout split in place (the largest index keeps the shard file, by rename), index directories in the shard's directory with no `indices/` level; with a cache per file by the square root of its size; done 2026-12-22, for 0.4.0 | — | 2026-12-08 | ✅ |
| [F14](#f14--a-write-flushed-to-a-log-its-pages-later) | A write flushed to a log, its pages later — single writes and small bulks nearly three times as fast, and a large file's free-page record not written with each of them; first after 0.4.0 | — | 2026-12-28 | 📋 |
| [P1](docs/ROADMAP-ARCHIVE.md#p1--a-hits-arrays-are-capped-the-way-its-hits-are) | A hit's arrays are capped the way its hits are — `[search] default_array_limit`, `[security.limits] max_array_limit`, `array N` per request; found validating 0.3.7 on the threat-intel dataset, where one field carries a few hundred thousand addresses | — | 2026-10-19 | ✅ |
| [P2](docs/ROADMAP-ARCHIVE.md#p2--one-declaration-of-an-indexs-default-fields) | One declaration of an index's default fields — `default_fields` is the only list, each field's `default_search` the effective set; `searched_by_default` dropped, and `data load --id` keeps a declared list | — | 2026-10-20 | ✅ |
| [P3](docs/ROADMAP-ARCHIVE.md#p3--a-schema-read-is-a-schema-write) | A schema read is a schema write — `PUT /_config` takes a `GET /_config` as it is, and the read reports the record option, `learned` and the routing field it lacked, so a saved read restores its index and the thumbprint proves it | — | 2026-10-21 | ✅ |
| [P4](docs/ROADMAP-ARCHIVE.md#p4--ip-fields-queried-the-way-addresses-are) | Ip fields queried the way addresses are — CIDR as its range, a bare address searching the ip fields, an open IPv4 range kept among IPv4, `fast` on ip for a sort by address, write refusals naming the value | — | 2026-10-21 | ✅ |
| [P5](docs/ROADMAP-ARCHIVE.md#p5--native-json-fields-paths-typed-values-ranges) | Native json fields — a json field indexes its object beside its text: paths and typed values match, ranges at a path run from the fast column it gets by default, RFC 3339 strings are dates; existing indexes unchanged until rebuilt; done 2026-11-28 | — | 2026-10-21 | ✅ |
| [P6](docs/ROADMAP-ARCHIVE.md#p6--a-hits-matching-elements-come-first) | A hit's matching elements come first — an array the cap cuts leads with the elements the query matched, filled from the rest in stored order, `_matched_elements` naming their positions; on by default, `matches off` per request | — | 2026-10-21 | ✅ |
| [P7](docs/ROADMAP-ARCHIVE.md#p7--a-sort-on-a-json-path) | A sort on a json path — the path's columns read per segment, kinds ordered numbers, dates, text, booleans whichever way the sort goes, `_sort_kinds` on a page holding several; done 2026-11-28 | — | 2026-11-28 | ✅ |
| [Q1](docs/ROADMAP-ARCHIVE.md#q1--ghost-fields-index-columns-derived-from-another-field-under-a-condition) | Ghost fields — an index column derived from another field's value, for every document or under an `in` / `not_in` condition on a discriminator field, indexed in Tantivy and never stored in redb; one copy of the text in redb instead of one per analyzer — about 38% less disk on a multilingual sample | — | 2026-10-26 | ✅ |
| [Q2](docs/ROADMAP-ARCHIVE.md#q2--the-croatian-analyzers-read-serbian-cyrillic) | The Croatian analyzers read Serbian Cyrillic — a word in Serbian Cyrillic is mapped to Latin inside `hr_stem` and `hr_stem_fold`, per token; a field already holding Cyrillic text is reloaded | — | 2026-10-26 | ✅ |
| [R1](docs/ROADMAP-ARCHIVE.md#r1--included-key-and-tenant-files-reloaded-when-they-change) | Included key and tenant files, reloaded when they change — `include` adds keys and tenants only, a watcher reloads, tenant quotas swap live with usage kept, a tenant scopes its keys' indexes | — | 2026-11-01 | ✅ |
| [R2](docs/ROADMAP-ARCHIVE.md#r2--the-key-manage-capability-and-the-tenant-api) | The `key-manage` capability and the tenant API — a `provisioner` role, `/_keys` for keys with no tenant and `/_tenants` outside `/_admin`, the node generating keys and writing their files; client, SDK and a live suite | — | 2026-11-01 | ✅ |
| [R3](#r3--changes-reach-every-node) | Changes reach every node — whole tenant file and revision broadcast, catch-up on reconnect, the response names nodes that did not apply it — deferred until cluster support for provisioning is decided | — | 2026-11-01 | 💭 |
| [R4](docs/ROADMAP-ARCHIVE.md#r4--an-override-that-cannot-match-is-refused) | An override that cannot match is refused — `index_overrides` names checked as index names at load and at mint; a pattern there loaded and protected nothing; done 2026-12-19 | — | 2026-12-19 | ✅ |
| [R5](docs/ROADMAP-ARCHIVE.md#r5--a-key_id-names-one-key) | A `key_id` names one key — two keys sharing the 32-bit id refused at load, naming both, a collision at mint drawn again; done 2026-12-19 | — | 2026-12-19 | ✅ |
| [R6](docs/ROADMAP-ARCHIVE.md#r6--index-groups-named-in-the-key-files) | Index groups, named in the key files — `[security.groups]`, `@name` in every scope and in `index_overrides` (names, prefixes, groups; the least role wins), `/_groups`; flat index names gathered without a rename; done 2026-12-19 | — | 2026-12-19 | ✅ |
| [R7](docs/ROADMAP-ARCHIVE.md#r7--an-index-adopted-by-a-tenant) | An index adopted by a tenant — an existing index given an owner, and released, through the schema round; both ceilings and both scopes checked; done 2026-12-20 | — | 2026-12-19 | ✅ |
| [R8](docs/ROADMAP-ARCHIVE.md#r8--the-maintainer-role) | The `maintainer` role — read, write and index-admin, without node-admin or key-manage; minted with a scope only; a tenant with no scope scoped to `<tenant>-*`; done 2026-12-20 | — | 2026-12-19 | ✅ |
| [R9](docs/ROADMAP-ARCHIVE.md#r9--tenant-administrators-a-company-manages-its-own-keys) | Tenant administrators — a company mints, re-scopes and revokes its own keys; `max_keys`; usage in the tenant view; done 2026-12-20 | — | 2026-12-19 | ✅ |
| [R10](docs/ROADMAP-ARCHIVE.md#r10--read-shares-a-tenants-keys-read-what-it-does-not-own) | Read shares — a tenant's keys read indexes it does not own, read only; left out of the overlap check; done 2026-12-20 | — | 2026-12-19 | ✅ |
| [R11](docs/ROADMAP-ARCHIVE.md#r11--a-key-suspended-a-key-that-expires-and-a-tenant-suspended) | A key suspended, a key that expires, and a tenant suspended — `disabled`, `expires_at`, checked at authentication; done 2026-12-20 | — | 2026-12-19 | ✅ |
| [R12](docs/ROADMAP-ARCHIVE.md#r12--rate-limits-per-key-and-per-tenant) | Rate limits per key and per tenant — the client's 429 retry, `limits` per key and per tenant, measured defaults in the packaged configurations; done 2026-12-20 | — | 2026-12-19 | ✅ |
| [S1](docs/ROADMAP-ARCHIVE.md#s1--delete-the-documents-a-query-matches) | Delete by query — `POST /api/{index}/delete`: every shard deletes the matches it holds; exact clauses only (`text` checked against the stored value); over `max_docs` refused with the count, `confirm` to proceed. Paced since: rounds of 10k spread over the node's shards rather than 10k per shard, no commit decided per round, and a budget stop that answers `remaining` for the request that continues it — regular writes keep their writer lanes | — | 2026-11-02 | ✅ |
| [T1](docs/ROADMAP-ARCHIVE.md#t1--oauth-for-mcp-clients) | OAuth for MCP clients — browser-based and desktop MCP clients connect with the OAuth flow the MCP specification defines; the user approves once with their existing key, and the token they get is that key's authority, read only — done 2026-11-03 | — | 2026-11-03 | ✅ |
| [U1](docs/ROADMAP-ARCHIVE.md#u1--cjk-analyzers-chinese-japanese-and-korean-searchable-by-word) | CJK analyzers — `cjk` indexes each Chinese, Japanese or Korean character alone and paired with the next, at one position, so a character, a word or a clause matches exactly; `cjk_fold` folds traditional Chinese to simplified first (a 12 KB table of 2,974 pairs derived from OpenCC's character list, with reviewed overrides), so either script finds both. done 2026-11-06 | — | 2026-11-06 | ✅ |
| [U2](docs/ROADMAP-ARCHIVE.md#u2--japanese-and-korean-folds-old-style-kanji-and-hanja) | Japanese and Korean folds — `cjk_ja_fold` maps old-style kanji to the new forms (淸吉 finds 清吉; OpenCC and Unihan `kJapaneseNewVariant`, 470 pairs plus reviewed overrides), `cjk_ko_fold` reads Hanja as Hangul (家族 finds 가족; Unihan `kHangul`, the initial-sound rule on each run's first character). done 2026-11-06 | — | 2026-11-06 | ✅ |
| [U3](docs/ROADMAP-ARCHIVE.md#u3--raw_fold-a-whole-value-matched-in-any-case) | `raw_fold` — a whole value matched in any case, diacritics folded. done 2026-11-09 | — | 2026-11-09 | ✅ |
| [V1](docs/ROADMAP-ARCHIVE.md#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data) | A node that brings new shards cannot join a cluster that holds data — its tokens take key ranges and no document moves; refused until V8 — refused since 2026-11-09, reproduced on 0.3.9 first | 15 | 2026-11-08 | ✅ |
| [V2](#v2--document-versions-and-delete-markers) | Document versions and delete markers — a hybrid clock per write, newest wins; a storage format change | 15 | 2026-11-08 | 📋 |
| [V3](#v3--the-wal-kept-until-replicas-confirm-it-and-the-change-stream) | The WAL kept until replicas confirm it, and the change stream | 15 | 2026-11-08 | 📋 |
| [V4](#v4--the-copy-operation-one-index-from-one-node-to-another-with-catch-up) | The copy operation — one index from one node to another, with catch-up; serves replica fill, move, reindex and split | 15 | 2026-11-08 | 📋 |
| [V5](#v5--the-mirror-two-nodes-every-document-on-both) | The mirror — phase 1 of HA: a cluster whose `replication_factor` equals its node count, each node holding every document; either serves everything when the other is lost | 15 | 2026-11-08 | 📋 |
| [V6](#v6--metadata-records-on-a-majority-of-voters) | Metadata records on a majority of voters — its records' readiness: a quorum reachable, the first peer in a mirror, or a deadline | 15 | 2026-11-08 | 📋 |
| [V7](#v7--compare-and-set-on-one-key-and-the-voter-list) | Compare-and-set on one key, and the voter list — the topology lock, the witness, OB27's `forget` | 15 | 2026-11-08 | 📋 |
| [V8](#v8--shards-belong-to-the-cluster-placement-on-a-version-checked-at-the-replica) | Shards belong to the cluster; placement on a version, checked at the replica — absorbs O3 and N15's shard-map item | 15 | 2026-11-08 | 📋 |
| [V9](#v9--replication-with-fewer-copies-than-nodes) | Replication with fewer copies than nodes | 15 | 2026-11-08 | 📋 |
| [V10](#v10--move-drain-and-rebalance) | Move, drain and rebalance | 15 | 2026-11-08 | 📋 |
| [V11](#v11--online-reindex-and-index-aliases) | Online reindex, and index aliases | 15 | 2026-11-08 | 📋 |
| [V12](#v12--splitting-a-shard) | Splitting a shard | 15 | 2026-11-08 | 📋 |
| [V13](docs/ROADMAP-ARCHIVE.md#v13--a-node-whose-disks-move-to-another-machine-rejoins-as-itself) | A node whose disks move to another machine rejoins as itself — the recovery a partitioned cluster relies on when its HA is in the hardware — rehearsed by `cluster.sh` 2026-11-09, nothing needed fixing | 15 | 2026-11-09 | ✅ |
| [Y1](docs/ROADMAP-ARCHIVE.md#y1--code-analyzers-identifiers-read-in-any-naming-convention) | `code` analyzers — identifiers read in any naming convention: `code`, `code_ident`, `code_stem` | — | 2026-11-28 | ✅ |
| [Y2](docs/ROADMAP-ARCHIVE.md#y2--trigram-and-default_fold) | `trigram` and `default_fold` — exact substrings as phrases of trigrams, words folded without a language; done 2026-11-28 | — | 2026-11-28 | ✅ |
| [Y3](docs/ROADMAP-ARCHIVE.md#y3--ghost-functions-a-value-transformed-before-it-is-analysed) | Ghost functions — a ghost's value transformed before it is analysed: `reverse`, path parts, host; done 2026-11-28 | — | 2026-11-28 | ✅ |
| [Y4](docs/ROADMAP-ARCHIVE.md#y4--leading-wildcards-answered-from-ghosts) | Leading wildcards answered from ghosts — `*suffix` from a `reverse` ghost, `*infix*` from a `trigram` ghost; done 2026-11-28 | — | 2026-11-28 | ✅ |
| [Y5](docs/ROADMAP-ARCHIVE.md#y5--term-regex) | Term regex — `field:/pattern/` over a field's terms; done 2026-11-29 | — | 2026-11-28 | ✅ |
| [Y6](docs/ROADMAP-ARCHIVE.md#y6--grep-a-regex-over-stored-text) | Grep — a regex over stored text: trigram candidates, verified, matching lines returned; done 2026-11-29 | — | 2026-11-28 | ✅ |
| [Y7](docs/ROADMAP-ARCHIVE.md#y7--the-code-index-loader) | The code index loader — a repository's tracked files, a row per code element, rebuildable byte for byte; C and C++, checked on 13.7 million lines; done 2026-11-29 | — | 2026-11-28 | ✅ |
| [Y8](docs/ROADMAP-ARCHIVE.md#y8--a-wide-json-field-listed-a-part-at-a-time) | A wide json field listed a part at a time — `paths_seen_top` on a cut listing, `paths_under` on the schema read and `describe_index`, `validate_query` checking a path in the part it sits in; found testing the code index; done 2026-11-28 | — | 2026-11-28 | ✅ |
| [Y9](docs/ROADMAP-ARCHIVE.md#y9--mcp-search-answers-shaped-for-the-agent-reading-them) | MCP search answers shaped for the agent — `columns` + `rows`, flag defaults stated once; found navigating the code index; done 2026-11-29 | — | 2026-11-29 | ✅ |
| [Y10](docs/ROADMAP-ARCHIVE.md#y10--several-searches-in-one-call-and-the-head-of-each-long-string) | Several searches in one call, and the head of each long string — `queries`, `chars`; done 2026-11-29 | — | 2026-11-29 | ✅ |
| [Z1](docs/ROADMAP-ARCHIVE.md#z1--a-web-page-cannot-use-a-node-without-keys) | A web page cannot use a node without keys — another site's `Host` or `Origin` refused while authentication is off; done 2026-12-23 | — | 2026-12-23 | ✅ |
| [Z2](docs/ROADMAP-ARCHIVE.md#z2--the-_system-store-and-its-indexes) | The `_system` store and its indexes — `_<name>` indexes reached only by name, and the node's own settings, changes only; done 2026-12-23 | — | 2026-12-23 | ✅ |
| [Z3](docs/ROADMAP-ARCHIVE.md#z3--mcp-texts-edited-without-a-build) | MCP texts edited without a build — `cameodb mcp` and `/_mcp/texts`, applied on every node; done 2026-12-23 | — | 2026-12-23 | ✅ |
| [Z4](docs/ROADMAP-ARCHIVE.md#z4--answer-shapes-declared-not-compiled) | Answer shapes declared, not compiled — default `fields`, `limit`, `chars`, a note and hints on or off, for all indexes and per index where one differs; `cameodb mcp shape` and `/_mcp/shapes`; done 2026-12-23 | — | 2026-12-23 | ✅ |
| [Z5](docs/ROADMAP-ARCHIVE.md#z5--studio-served-by-the-node) | Studio served by the node — compiled in, with pages for the MCP texts and answer shapes, and its files changed on its own page, with `cameodb studio` and `/_studio/files`; done 2026-12-24 | — | 2026-12-23 | ✅ |
| [Z6](#z6--saved-queries-as-mcp-tools) | Saved queries as MCP tools — not in 0.4.0 | — | 2026-12-23 | 📋 |
| [Z7](#z7--a-notebook-on-the-system-store) | A notebook on the system store — an experiment first | — | 2026-12-23 | 📋 |
| [Z8](docs/ROADMAP-ARCHIVE.md#z8--the-console-apart-from-studio) | The Console, apart from Studio — what manages the node at `/console/`, always the compiled-in page, with its own switch; Studio left with search and an overview any key may read; done 2026-12-27 | — | 2026-12-27 | ✅ |
| [AA1](docs/ROADMAP-ARCHIVE.md#aa1--nine-defects-in-what-040-carries) | Nine defects in what 0.4.0 carries — found by the review, one commit each; done 2026-12-25 | — | 2026-12-24 | ✅ |
| [AA2](docs/ROADMAP-ARCHIVE.md#aa2--two-queries-answered-with-the-wrong-status) | Two queries answered with the wrong status — a `NOT` after an escaped bracket, and a refusal on an index only some shards hold; done 2026-12-25 | — | 2026-12-24 | ✅ |
| [AA3](docs/ROADMAP-ARCHIVE.md#aa3--the-query-text-read-by-one-lexer) | The query text read by one lexer; done 2026-12-25 | — | 2026-12-24 | ✅ |
| [AA4](docs/ROADMAP-ARCHIVE.md#aa4--answers-that-say-less-than-the-node-knows) | Answers that say less than the node knows — MCP, the HTTP search body, the SDK's types; done 2026-12-25 | — | 2026-12-24 | ✅ |
| [AA5](docs/ROADMAP-ARCHIVE.md#aa5--the-cluster-says-what-is-confirmed) | The cluster says what is confirmed — with N11; done 2026-12-25 | — | 2026-12-24 | ✅ |
| [AA6](docs/ROADMAP-ARCHIVE.md#aa6--a-key-file-is-validated-then-written) | A key file is validated, then written; done 2026-12-25 | — | 2026-12-24 | ✅ |
| [AA7](docs/ROADMAP-ARCHIVE.md#aa7--one-place-for-what-a-route-is-and-how-it-refuses) | One place for what a route is and how it refuses; done 2026-12-25 | — | 2026-12-24 | ✅ |
| [AA8](docs/ROADMAP-ARCHIVE.md#aa8--storage-sizes-recovery-and-reading-rows) | Storage: sizes, recovery and reading rows; done 2026-12-25 | — | 2026-12-24 | ✅ |
| [AA9](#aa9--the-shell-reads-the-command-lines-grammar) | The shell reads the command line's grammar | — | 2026-12-24 | 📋 |
| [AA10](#aa10--the-large-files-split-in-commits-that-only-move-code) | The large files, split in commits that only move code — right after the release | — | 2026-12-24 | 📋 |
| [AA11](docs/ROADMAP-ARCHIVE.md#aa11--what-the-documents-and-comments-say) | What the documents and comments say; done 2026-12-26 | — | 2026-12-24 | ✅ |
| [AA12](docs/ROADMAP-ARCHIVE.md#aa12--the-checks-before-040-is-cut) | The checks before 0.4.0 is cut; done 2026-12-25 | — | 2026-12-24 | ✅ |
| [AA13](#aa13--the-copies-aa4-to-aa8-left) | The copies AA4 to AA8 left — after the release | — | 2026-12-25 | 📋 |
| [AA14](docs/ROADMAP-ARCHIVE.md#aa14--a-node-its-peers-could-not-find) | A node its peers could not find — for five minutes after a start; done 2026-12-25 | — | 2026-12-25 | ✅ |
| [AA15](docs/ROADMAP-ARCHIVE.md#aa15--what-a-node-says-of-itself-and-health-of-its-peers) | What a node says of itself, and health of its peers; done 2026-12-25 | AA17 | 2026-12-25 | ✅ |
| [AA16](docs/ROADMAP-ARCHIVE.md#aa16--an-index-created-while-a-nodes-ring-was-partial) | An index created while a node's ring was partial — documents stored twice, a healthy node shut down; done 2026-12-25 | — | 2026-12-25 | ✅ |
| [AA17](docs/ROADMAP-ARCHIVE.md#aa17--one-link-per-peer-which-owes-an-exchange-until-it-is-answered) | One link per peer, which owes an exchange until it is answered — and a refused node that joined on its second start; done 2026-12-25 | — | 2026-12-25 | ✅ |
| [AA18](docs/ROADMAP-ARCHIVE.md#aa18--no-periodic-pull-and-no-periodic-sweep) | No periodic pull and no periodic sweep; done 2026-12-25 | AA16, AA17 | 2026-12-25 | ✅ |
| [AA19](docs/ROADMAP-ARCHIVE.md#aa19--settings-that-nothing-reads-and-three-commands-that-need-client) | Settings that nothing reads, and three commands that need `client`; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA20](docs/ROADMAP-ARCHIVE.md#aa20--a-member-without-its-metadata-serves-its-own-shards-as-if-they-were-all) | A member without its metadata serves its own shards as if they were all — `green`, searches that miss, documents stored twice; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA21](docs/ROADMAP-ARCHIVE.md#aa21--a-delete-by-query-judges-its-limit-on-the-nodes-that-answered) | A delete by query judges its limit on the nodes that answered — a slow one deletes what was never counted; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA22](docs/ROADMAP-ARCHIVE.md#aa22--a-refused-node-that-had-gone-kept-the-cluster-from-creating-an-index) | A refused node that had gone kept the cluster from creating an index — and every search partial; in 0.3.11 too; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA23](docs/ROADMAP-ARCHIVE.md#aa23--members-do-not-always-agree-on-refusing-a-new-node) | Members do not always agree on refusing a new node — one that holds no part of the index takes it in; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA24](docs/ROADMAP-ARCHIVE.md#aa24--a-strangers-refusal-stops-members-that-hold-no-documents) | A stranger's refusal stops members that hold no documents — a cluster with schemas alone, whole; in 0.3.11 too; a cluster has an ID now; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA25](docs/ROADMAP-ARCHIVE.md#aa25--two-members-that-moved-apart-find-each-other-after-five-minutes) | Two members that moved apart find each other after five minutes — with four nodes, half the time; and new clusters that did not form; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA26](docs/ROADMAP-ARCHIVE.md#aa26--a-member-that-comes-back-stops-a-new-node-over-an-index-that-is-gone) | A member that comes back stops a new node over an index that is gone — every time, when the drop was made while it was away; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA27](docs/ROADMAP-ARCHIVE.md#aa27--the-clusters-id-from-the-moment-it-is-formed-and-its-name-compared) | The cluster's ID from the moment it is formed, and its name compared — a cluster that never held an index was stopped by a node of another; two names made one cluster; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA28](docs/ROADMAP-ARCHIVE.md#aa28--pages-of-tied-hits-repeated-some-documents-and-missed-others) | Pages of tied hits repeated some documents and missed others — every node had an order of its own; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA29](docs/ROADMAP-ARCHIVE.md#aa29--data-load-stored-an-empty-list-as-null) | `data load` stored an empty list as null; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA30](docs/ROADMAP-ARCHIVE.md#aa30--an-index-deleted-under-load-came-back) | An index deleted under load came back — on the nodes that had dropped it; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA31](docs/ROADMAP-ARCHIVE.md#aa31--a-refused-first-write-created-the-index) | A refused first write created the index; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA32](docs/ROADMAP-ARCHIVE.md#aa32--a-refused-search-was-a-200-through-a-node-without-the-index) | A refused search was a 200 through a node without the index; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA33](docs/ROADMAP-ARCHIVE.md#aa33--a-declaration-and-a-first-write-of-one-index-could-split-it) | A declaration and a first write of one index could split it; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA34](docs/ROADMAP-ARCHIVE.md#aa34--a-node-starts-as-a-member-or-not-at-all) | A node starts as a member or not at all — answers from its own shards alone at the start; alone after a failed start of the swarm; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA35](docs/ROADMAP-ARCHIVE.md#aa35--a-short-regex-could-stop-the-node) | A short regex could stop the node — 25 characters, from any key that may read; in 0.3.11 too; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA36](docs/ROADMAP-ARCHIVE.md#aa36--what-a-query-quotes-is-what-it-finds) | What a query quotes is what it finds — another document was found, or deleted; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA37](docs/ROADMAP-ARCHIVE.md#aa37--a-clause-runs-whole-or-is-dropped-and-named) | A clause runs whole or is dropped and named; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA38](docs/ROADMAP-ARCHIVE.md#aa38--a-range-at-a-json-path-failed-or-compared-the-wrong-values) | A range at a json path failed or compared the wrong values; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA39](docs/ROADMAP-ARCHIVE.md#aa39--clauses-at-the-edge-of-what-they-take) | Clauses at the edge of what they take — small ones; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA40](docs/ROADMAP-ARCHIVE.md#aa40--a-failed-dial-ended-requests-a-peer-was-running) | A failed dial ended requests a peer was running — a write sent twice, or stored and reported as failed; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA41](docs/ROADMAP-ARCHIVE.md#aa41--a-member-that-lost-its-shard-map-was-taken-for-a-stranger) | A member that lost its shard map was taken for a stranger — two members with an ID each exchanged their maps without end; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA42](docs/ROADMAP-ARCHIVE.md#aa42--a-test-could-talk-to-another-tests-node) | A test could talk to another test's node — tests only; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA43](docs/ROADMAP-ARCHIVE.md#aa43--a-member-that-was-stopping-could-take-a-stranger-in) | A member that was stopping could take a stranger in; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA44](docs/ROADMAP-ARCHIVE.md#aa44--a-first-step-between-nodes-that-failed-was-not-tried-again) | A first step between nodes that failed was not tried again — until a restart, or for five minutes; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA45](docs/ROADMAP-ARCHIVE.md#aa45--the-clusters-state-is-worked-out-in-one-place) | The cluster's state is worked out in one place — 570 lines gone, 210 new; done 2026-12-26 | — | 2026-12-26 | ✅ |
| [AA46](docs/ROADMAP-ARCHIVE.md#aa46--the-terms-of-a-text-column-are-read-together) | The terms of a text column are read together — a page sorted by text ten times as fast; done 2026-12-27 | — | 2026-12-26 | ✅ |
| [AA47](docs/ROADMAP-ARCHIVE.md#aa47--one-path-writes-to-an-index) | One path writes to an index — the writer thread of N15; 350 lines gone; done 2026-12-27 | — | 2026-12-26 | ✅ |
| [AA48](docs/ROADMAP-ARCHIVE.md#aa48--a-bulks-local-and-forwarded-shares-are-written-at-once) | A bulk's local and forwarded shares are written at once — on three nodes, a third to two thirds more documents a second; done 2026-12-27 | — | 2026-12-26 | ✅ |
| [AA49](docs/ROADMAP-ARCHIVE.md#aa49--the-write-stream-reads-its-body-in-one-place) | The write stream reads its body in one place; done 2026-12-27 | — | 2026-12-26 | ✅ |
| [AA50](docs/ROADMAP-ARCHIVE.md#aa50--a-small-bulk-is-routed-on-the-thread-that-has-it) | A small bulk is routed on the thread that has it; done 2026-12-27 | — | 2026-12-26 | ✅ |
| [AA51](docs/ROADMAP-ARCHIVE.md#aa51--a-search-and-its-stream-are-asked-in-one-place) | A search and its stream are asked in one place; done 2026-12-27 | — | 2026-12-26 | ✅ |
| [AA52](docs/ROADMAP-ARCHIVE.md#aa52--the-request-gate-classifies-a-request-once) | The request gate classifies a request once; done 2026-12-27 | — | 2026-12-26 | ✅ |
| [AA53](docs/ROADMAP-ARCHIVE.md#aa53--a-node-listens-on-every-address-it-is-given) | A node listens on every address it is given — `listen_addrs` did nothing, and IPv6 alone made no cluster; done 2026-12-27 | — | 2026-12-26 | ✅ |
| [AA54](docs/ROADMAP-ARCHIVE.md#aa54--the-notes-on-a-long-query-took-the-square-of-their-number) | The notes on a long query took the square of their number — 1 MB of unknown fields held a search thread for 24 s; done 2026-12-27 | — | 2026-12-26 | ✅ |
| [AA55](docs/ROADMAP-ARCHIVE.md#aa55--a-limit-on-the-clauses-of-a-query) | A limit on the clauses of a query — 1 MB of words took 2.7 GB of memory; done 2026-12-27 | — | 2026-12-27 | ✅ |
| [AA56](docs/ROADMAP-ARCHIVE.md#aa56--what-the-grammar-could-not-read-was-noted-without-a-limit) | What the grammar could not read was noted without a limit — 100 KB of empty groups took 4 s; done 2026-12-27 | — | 2026-12-27 | ✅ |
| [AA57](docs/ROADMAP-ARCHIVE.md#aa57--a-long-phrase-and-a-large-regex-are-several-clauses) | A long phrase and a large regex are several clauses — either took over 2 GB as one; done 2026-12-27 | — | 2026-12-27 | ✅ |
| [AA58](#aa58--a-prefix-a-range-and-a-regex-hold-a-bit-for-every-document) | A prefix, a range and a regex hold a bit for every document — 1,024 of them take 1 GB on ten million documents | — | 2026-12-27 | 📋 |
| [AA59](docs/ROADMAP-ARCHIVE.md#aa59--an-rpm-upgrade-replaces-an-edited-configuration) | An RPM upgrade replaces an edited configuration — a node that asked for keys answered without them; done 2026-12-28 | — | 2026-12-28 | ✅ |
| [AA60](#aa60--a-file-that-grows-with-every-commit) | A file that grows with every commit — small batches run a third faster where the file has room; only if [F14](#f14--a-write-flushed-to-a-log-its-pages-later) is not built | — | 2026-12-28 | 📋 |
| [AA61](docs/ROADMAP-ARCHIVE.md#aa61--a-write-stream-wrote-400-documents-at-a-time) | A write stream wrote 400 documents at a time — now what arrived during the write before, four times as fast; done 2026-12-28 | — | 2026-12-28 | ✅ |
| [AA62](docs/ROADMAP-ARCHIVE.md#aa62--a-very-large-index-read-its-record-of-free-pages-back-with-every-commit) | A very large index read its record of free pages back with every commit — its cache now has room for it; done 2026-12-28 | — | 2026-12-28 | ✅ |
| [AA63](docs/ROADMAP-ARCHIVE.md#aa63--an-open-index-kept-an-entry-for-every-file-it-had-deleted) | An open index kept an entry for every file it had deleted — done 2026-12-28 | — | 2026-12-28 | ✅ |
| [AA64](docs/ROADMAP-ARCHIVE.md#aa64--every-commit-opened-every-segment-again) | Every commit opened every segment again — a large index under writes read gigabytes a second for it; done 2026-12-28 | — | 2026-12-28 | ✅ |
| [AA65](docs/ROADMAP-ARCHIVE.md#aa65--a-node-was-killed-before-it-had-to-be-done-stopping) | A node was killed before it had to be done stopping — systemd and Compose wait longer than the node; done 2026-12-28 | — | 2026-12-28 | ✅ |

---

## A. Phase 12 — MCP Server Integration ◐ Partial

Steps 1–6 of the phase and items 1–4 of the completion track are done; see
[Phase 12 — what landed](docs/ROADMAP-ARCHIVE.md#phase-12--mcp-server-integration-for-ai-agents).
What remains is below.

### A1 — MCP streaming

📋 **Planned.** Large result sets over the MCP streaming protocol. Left until after completion
track items 1–4 deliberately: streaming a result shape that is still changing means building
the transport twice. That shape has now stopped moving, so the reason to wait is spent.

Belongs beside [CH3 (cursor paging)](#ch3--cursor-paging-search_after): both answer "the result
is larger than a page", and building either changes how the other should work.

- ✅ [**A2 — The documentation pass**](docs/ROADMAP-ARCHIVE.md#a2--the-documentation-pass)

### A3 — Protocol-compliance tests and agent-query benchmarks

◐ **Partial.** Integration testing is no longer part of this item: `tools/call` is driven end
to end against a real node by `crates/server/tests/mcp_rate_limit.rs`,
`mcp_discarded_clauses.rs`, `mcp_federated.rs` and the MCP cases in `audit_trail.rs`.

Still absent: **conformance against the MCP specification** as a suite rather than as
assertions scattered through feature tests, and **latency figures for agent query patterns**.
The second wants [F2](docs/ROADMAP-ARCHIVE.md#f2--an-open-loop-load-generator), since an agent's arrival process is
not closed-loop.

Also carried from Phase 12 step 9 and not yet started: **example datasets shaped for RAG
workflows**, which is what a benchmark of agent query patterns needs to run against and what
[A2](docs/ROADMAP-ARCHIVE.md#a2--the-documentation-pass)'s index-design guidance would demonstrate.

- ✅ [**A4 — What a schema listing says about `id`, for projection and for sorting**](docs/ROADMAP-ARCHIVE.md#a4--what-a-schema-listing-says-about-id-for-projection-and-for-sorting)

### A5 — Semantic routing

📋 **Planned.** Auto-select the best index or indexes for a query's intent, so an agent that
does not know the catalogue does not have to enumerate it. Carried from Phase 12 step 5;
nothing depends on it and nothing blocks it.

- ✅ [**A6 — The syntax reference has drifted from the engine**](docs/ROADMAP-ARCHIVE.md#a6--the-syntax-reference-has-drifted-from-the-engine)
- ✅ [**A7 — A short page and a stale count say nothing about why**](docs/ROADMAP-ARCHIVE.md#a7--a-short-page-and-a-stale-count-say-nothing-about-why)
- ✅ [**A8 — What a field tells an agent about matching it**](docs/ROADMAP-ARCHIVE.md#a8--what-a-field-tells-an-agent-about-matching-it)

- ✅ [**A9 — A string value that finds nothing is retried in its other spellings**](docs/ROADMAP-ARCHIVE.md#a9--a-string-value-that-finds-nothing-is-retried-in-its-other-spellings)

- ✅ [**A10 — The values a field holds, counted over the matches**](docs/ROADMAP-ARCHIVE.md#a10--the-values-a-field-holds-counted-over-the-matches)

### A11 — A field declared a list

💭 **Deferred** 2026-11-09: schema enrichment already writes `list` into the description of every
multi-valued field, and agents are told what it means; a flag is worth building only if a writer
should be refused a scalar where a list is declared. Whether a field holds one value or a list is
said today only in descriptions ("list"). A schema flag, reported by `describe_index`, would tell an agent that `field:value`
matches any element and that hits carry an array — and lets a writer refuse a scalar where a list
is declared. Small; decide whether it is a declaration only or also checked on write.

---

## B. Phase 13 — Stage 2f ◐ Partial

Stages 1 and 2a–2e are done, and both affinity flags stay `false` on measured evidence — see
[Phase 13 — what landed](docs/ROADMAP-ARCHIVE.md#phase-13--thread-per-core--memory-operations) and the
two measurement sections in the archive. Stage 2f.1 (Tantivy merge thread control) is done.
2f.2 and 2f.3 remain, and they are no longer blocked behind the worker-width work.

**The evidence against more *pinning* got stronger, not weaker.** Two independent measurements
say it does not pay, so 2f.2 should not be attempted without a specific hypothesis neither of
them covers — the defect it fixes, below, is that hypothesis. Per-arena jemalloc stats are
worth having on their own account.

### B1 — 2f.2 — CPU arenas for write / read / merge

📋 **Planned** — analysed 2026-08-08, not implemented. Verified still absent 2026-08-26:
the server crate has a `CoreLayout` but no `sched_setaffinity` call anywhere.

Design investigation, measured on Linux (aarch64 container, 8 cores, 4 shards × 4 indexes,
all affinity flags on). The observations below come from `Cpus_allowed_list` in
`/proc/<pid>/task/*/status`, not from what the process reports about itself.

**The defect this fixes already exists, and enabling `writer_core_affinity` is what causes
it.** Linux threads inherit their creator's affinity mask, and tantivy spawns its threads
from whichever thread happens to build the `IndexWriter` or drive the commit:

| Index created by | `merge_thread_*` | `segment_updater` | `thrd-tantivy-index*` |
|---|---|---|---|
| `PUT _config` (unpinned thread) | `0-7` | `0-7` | **single core** |
| a write (pinned writer thread) | **single core** | **single core** | **single core** |

So an index created by writing to it — the normal path — gets its two merge threads confined
to the *same single core as the writer they contend with*, making `merge_num_threads = 2` two
threads timesharing one core. Indexer threads are confined in both cases, because
`prepare_commit` calls `add_indexing_worker` on every commit and that runs on our pinned
writer thread. Nothing in CameoDB asks for this; it is inheritance, unnoticed.

**Mechanism available.** Tantivy builds its merge pool via `ThreadPoolBuilder` with no
`start_handler` and exposes no hook to supply one, so those threads cannot be pinned
directly. Inheritance is the lever, and it suffices because we own both creation sites:
`IndexWriter` construction (spawns `segment_updater` + merge pool eagerly) and
`prepare_commit` (respawns indexer threads). Set the creating thread's mask, create, restore.
`core_affinity::set_for_current` takes a single core and cannot express a set, so this needs
`libc::sched_setaffinity` with `CPU_SET` — `libc` is already a direct dependency of the
server crate.

**Proposed layout.** `CoreLayout` splits into two disjoint sets, sized from config with
`0 = auto`: a **write arena** of `clamp(local_shards, 1, cores - max(1, cores/4))` cores (one
core per shard is the ceiling that matters — a shard's writes serialise on one writer
thread), and a **read/merge arena** of the remainder.

| Threads | Arena | How |
|---|---|---|
| `orch-worker-N`, `writer-shard-*` | write, single core each | as today, indexed within the arena |
| `thrd-tantivy-index*` | write arena (all its cores) | widen the writer's mask around `commit()`, restore after |
| `merge_thread_*`, `segment_updater` | read/merge arena | set mask before constructing the `IndexWriter`, restore after |
| `cameodb-read` blocking pool | read arena | tokio `on_thread_start` |
| `warmup-shard-*` | read arena | at thread start |
| global rayon | read arena | build the global pool explicitly with a `start_handler` |

**Oversubscription is the point, not a limitation.** Arenas are affinity *masks*, not
reservations, so `shards × indexes` threads share an arena's cores and the kernel timeshares
them. What an arena guarantees is the negative: nothing in it can preempt a writer core.
Note that arenas bound *where* threads run, not *how many* — thread count is
`shards × open_indexes × (1 + merge_num_threads + indexer_num_threads)`, which was 64 tantivy
threads (98 total) at 4 shards × 4 indexes. The only lever on the count is
`merge_num_threads`; tantivy has no shared merge executor across `IndexWriter`s.

**Expected impact.** Certain: removes the confinement above, restoring the meaning of
`merge_num_threads`. Likely: better write tail latency under merge pressure, since compaction
can no longer preempt a writer mid-commit. Uncertain and deliberately not predicted: whether
disjoint arenas beat free OS scheduling on aggregate throughput — reserving cores leaves some
idle at low load while others queue, which typically helps p99 and can cost p50. That
uncertainty is why the latency harness comes first.

**Bonus for 2f.3.** With `percpu_arena:percpu`, confining thread populations to disjoint core
sets also separates their jemalloc arenas, making per-arena stats attributable to write
versus read work instead of an undifferentiated total.

**The hypothesis this asked for now exists.** `delete_term` reclaims no bytes until a merge
rewrites the segment, so a delete-heavy index is the workload whose throughput is gated by merge
capacity — the one case where two merge threads timesharing the writer's own core is the binding
constraint rather than a curiosity. [Phase 17](docs/ROADMAP-ARCHIVE.md#phase-17--record-deletion--done) shipped the
operation; a delete-heavy arm in the load generator is what would falsify or confirm this.

**Risks.** Linux-only; macOS keeps the current no-op, so the platforms genuinely differ. Mask
save/restore around `IndexWriter` creation needs a drop guard. Below ~4 cores the split
degenerates and should be disabled. It depends on tantivy internals (eager pool construction,
commit-time worker respawn) that are not part of its public contract, so the `/proc` affinity
check should become a Linux validation-suite check rather than a one-off.

### B2 — 2f.3 — per-arena jemalloc stats

📋 **Planned.** Verified still absent 2026-08-26: `admin/memory.rs` calls `mallctl` only
for the two purge control names.

- `read_jemalloc_stats()` currently reads global stats only
- With `percpu_arena:percpu`, expose per-arena stats via `mallctl("arena.i.allocated", ...)` and `mallctl("arena.i.resident", ...)`
- Useful for diagnosing which shard/core is consuming the most memory
- Requires 2f.2's core sets to map arena IDs to shard/core

---

## C. Phase 14 — Security Hardening ◐ Partial

A1–A5, B1–B3, C1 and C2 are done and verified by `scripts/validate/` — see
[Phase 14 — what landed](docs/ROADMAP-ARCHIVE.md#phase-14--security-hardening). Stage C3, per-index role
overrides, was built as [M5](docs/ROADMAP-ARCHIVE.md#m5--per-index-capability-subtraction) on 2026-09-25; its entry here was
not closed then, and was on 2026-11-09. What remains is C2, deferred.

- ✅ [**C1 — Per-index role overrides**](docs/ROADMAP-ARCHIVE.md#m5--per-index-capability-subtraction) — `index_overrides` on a key stanza, built as M5

### C2 — Query complexity caps

💭 **Deferred, not planned.** Max boolean clauses, max prefix-expansion terms, and wiring the
existing per-request timeout into the MCP path.

Judged unnecessary at this stage of the auth module: rate limiting already bounds what a key
costs the node per unit time, which is the resource-exhaustion risk C1 was written for, and a
per-request timeout already exists on the HTTP path. A single expensive query is a different
and much narrower problem than a loop of ordinary ones. Revisit if a workload appears where
one query — not a stream of them — is the threat; the two `parse_query_lenient` call sites in
`crates/storage/src/lib.rs` are where a cap would go.

*Checked 2026-11-30 against the query shapes 0.3.11 added, and still deferred.* Y5, Y6 and A10 are
the first shapes whose cost one query sets:

- **Grep (Y6)** is bounded at the door: a pattern of 1,024 characters and a compiled program of
  1 MB at most, candidates from trigram phrases, and at most `grep_max_candidates` (50,000)
  verified per shard. A pattern with no literal of three characters is refused unless the rest of
  the query leaves fewer documents than that — `* grep text:/.*/` on the 13.7-million-line code
  index is a 400 in 10 ms, naming the 103,902 documents a shard would have to read.
- **Term regex (Y5)** is bounded by its field: the automaton walks the term dictionary and unions
  the postings of what it accepts, the same cost as the field's widest prefix. Measured on the dev
  node, release build: `text:/.*/` over 448,672 code rows 259 ms, `text_ident:/.*e.*e.*e.*/`
  265 ms, `serialNumber:/.*/` over 5.2 million rows 113 ms. That work is done building the scorer,
  before the walk where the deadline is checked, as a prefix's is — so it is not interrupted, but
  at these rates a 30 s budget is out of reach of any index this project has measured.
- **Values (A10)** walks a field's postings when it has no column, after the query's walk, so it
  checks the deadline itself every 4,096 terms; each segment keeps 1,000 values, so a field whose
  every value is distinct costs 170 ms over 2 million matches (90 ms from a column).

No cap was added: each shape is bounded by the index it runs on, and the one walk outside the
deadline's reach is cheap per document.

- ✅ [**C3 — Fail closed on unauthenticated `internal`**](docs/ROADMAP-ARCHIVE.md#c3--fail-closed-on-unauthenticated-internal)
- ✅ [**C4 — The admin API reachable off-box unauthenticated**](docs/ROADMAP-ARCHIVE.md#c4--the-admin-api-reachable-off-box-unauthenticated)
- ✅ [**C5 — A decompression cap on the streaming ingest path**](docs/ROADMAP-ARCHIVE.md#c5--a-decompression-cap-on-the-streaming-ingest-path)
- ✅ [**C7 — A `500` printed the node's internal error text**](docs/ROADMAP-ARCHIVE.md#c7--a-500-printed-the-nodes-internal-error-text)
- ✅ [**C6 — Redact the cluster PSK in `Debug`**](docs/ROADMAP-ARCHIVE.md#c6--redact-the-cluster-psk-in-debug)
- ✅ [**C8 — REST has no rate limit, and anonymous MCP callers share one bucket**](docs/ROADMAP-ARCHIVE.md#c8--rest-has-no-rate-limit-and-anonymous-mcp-callers-share-one-bucket)

---

## D. Phase 15 — High Availability: Reindex, Replication & Migration 📋 Planned

**Objective**: The operational features a deployment needs once data outlives the shape it was
written in. Scoped 2026-08-15 as enterprise/HA work, separate from the MCP completion track it
was briefly filed under — nothing here is surfaced by an MCP tool, and none of it blocks one.

**Audience**: enterprise and multi-tenant deployments. A single-node local deployment gains
nothing from D2 and D3, and D1 has a documented workaround — declare fields up front, or
`delete_index_data(delete_schema = false)` and re-ingest — that
[A2](docs/ROADMAP-ARCHIVE.md#a2--the-documentation-pass) is responsible for teaching.

Stages are provisional and not yet ordered beyond their dependencies.

**Designed 2026-11-08 as [V. Cluster HA](#v-cluster-ha--replication-the-two-node-mirror-and-elasticity--partial)**, which is where the order and the decisions now
live: D1 is built as V11, D2 as V5 (the two-node mirror) and V9, D3 as V10 and V12. The
dependency of D2 on D1 below no longer holds — a replica is filled by V4's copy operation, which
writes documents through the target's own write path, so no reindex is needed first.

### D1 — Reindex

📋 **Planned.** Rebuild an index so a late-discovered field can be queried.

Filed 2026-08-15 out of MCP completion track item 1, which established that this is the *only*
way to make such a field reachable and that no path for it exists —
`create_schema_from_definition` has exactly one caller, the branch that creates an index that
is not there yet. Verified still true 2026-08-26.

The shape of the work: drop the writer, rebuild the Tantivy index from the documents redb
already holds under a schema that declares the field, per shard, with the original left intact
until the replacement is complete.

**Why it is here and not in the MCP track.** It moved out of that track on 2026-08-15: it is
engine work — reindex, alongside replication and migration — rather than MCP work; the MCP
side of the gap is already honest about it (`pending_reindex`, refused searches), and the
cheap mitigation that already exists — declare the fields up front with
`PUT /api/{index}/_config`, or let the first write carry them — belongs in
[A2](docs/ROADMAP-ARCHIVE.md#a2--the-documentation-pass)'s index-design guidance.

**A second use, added 2026-10-06: a schema change on an index that holds documents.** `PUT
/_config` now compares the built columns (`rebuild_changes`) and decides once for the whole
cluster. A change the built index would act against — a retype such as `i64` to `f64`, another
tokenizer, another `id_fields` — rebuilds an empty index on every node, but on a populated one it
is refused with `409`, and the way through is to delete the documents and load the source again.
Reindex would apply it in place: rebuild each shard from the documents redb holds under the new
schema, reporting the documents whose values the new types cannot hold, driven through the same
two-phase `PrepareSchema`/`ApplySchema` round so every node rebuilds together.

Until it exists, "the index knows about this field" and "you can search on it" stay permanently
different states for anything discovered after creation. The engine already reports the gap
honestly (`pending_reindex`, discarded-clause refusals), so this stage turns an explained gap
into a closed one.

**Two other gaps close with it**, both reported rather than hidden today:

- A **text field cannot be made `sortable`** after its index holds data — the string fast
  column is written at index time and `PATCH /_schema` edits `indexed` only. Opened by
  completion track item 4.
- A **numeric field declared `fast` after its index was built** has nothing to order by, and
  only the built index knows that. Opened 2026-08-19 by the sort-refusal work.

### D2 — Replication

📋 **Planned.** Documents copied beyond their primary shard placement, so a lost node loses
availability rather than data. Depends on [D1](#d1--reindex) for catch-up: a rebuilt replica is
the same operation as a rebuilt index, from a different source. This is the durability gap the
0.3.3 stability audit records as finding 08 — today the Kademlia record puts use `Quorum::One`
(`swarm/behaviour.rs` 138, 198, 235), so a lost node loses its shards' data outright.

### D3 — Migration

📋 **Planned.** Moving shard ownership between nodes without downtime — placement change,
catch-up replication, cutover. Depends on both stages above; it is replication with an end
state.

---

## E. Phase 16 — Boot & OOM Recovery at Scale ◐ Partial

The bridge between redb and Tantivy was rebuilt on 2026-08-19 rather than patched stage by
stage, which retired four of the six hot points outright — see
[Phase 16 — what landed](docs/ROADMAP-ARCHIVE.md#phase-16--boot--oom-recovery-at-scale) for the analysis,
the outcome table and Stage 7's write-path work. What remains:

### E1 — Stage 4.2 — a max-WAL-size commit trigger

⏭️ **Skipped 2026-10-15 — overtaken by [F9](docs/ROADMAP-ARCHIVE.md#f9--commit-on-a-clock-not-a-count).** Filed so a
bursty writer could not accumulate a large tail before the operation-count threshold fired, when
that threshold was the only bound on replay. F9 added the wall-clock term this entry found
missing: an index commits once its oldest uncommitted write has waited `commit_interval_ms`
(2 s), with 20× the count as a backstop, so the tail is bounded by time and by count. Measured
2026-10-15 after a `SIGKILL` mid-ingest: 1,708–20,713 entries per shard, replayed in 22–100 ms. A
byte-size term would bound the tail for very large documents only, and nothing has asked for it.

The original finding, 2026-08-26: `should_commit_writer` decided purely on
`operations_since_commit` against a memory-budget-scaled threshold, with no byte-size term and no
wall-clock term.

### E2 — Stage 3's deeper warming options

📋 **Planned.** Hot-set and field-scoped warming, if the 60-second warmup budget proves too
blunt at 30 TB. The budget shipped; these are the options it defers, not a replacement for it.

### E3 — Measure recovery on the reporting node

📋 **Planned.** The change is verified by the storage suite and by construction; the
30 TB / 16-shard figures in the archived success metrics are still the target, not a result.
Nothing else in this phase should be called finished before this runs.

**Measured on the development machine, 2026-10-15** (M5 Pro, 4 shards, ~1 GB of redb each, file in
the page cache, `SIGKILL` mid-ingest): the WAL replay is 22–100 ms per shard; redb's repair of the
file was 389–665 ms per shard, and 2.1–2.5 s once the files had grown, against 12–18 ms with
`quick_repair` — see [E6](docs/ROADMAP-ARCHIVE.md#e6--a-crash-restart-repaired-every-shards-redb-file). Run on the
reporting node, the measurement needs both arms: a crash restart with `quick_repair = true` and
with `false`, read from disk rather than the page cache, and the single-write and bulk throughput
each setting gives — the second flush per commit is the cost that decides the default there.

- ✅ [**E4 — Two compatibility paths with no end-to-end test**](docs/ROADMAP-ARCHIVE.md#e4--two-compatibility-paths-with-no-end-to-end-test)
- ✅ [**E5 — A cap on open index writers**](docs/ROADMAP-ARCHIVE.md#e5--a-cap-on-open-index-writers)
- ✅ [**E6 — A crash restart repaired every shard's redb file**](docs/ROADMAP-ARCHIVE.md#e6--a-crash-restart-repaired-every-shards-redb-file)

---

## F. Engine and performance, not filed under a phase

### F5 — Concurrency sweep, measured 2026-09-02

`cameodb-bench` against a standalone release node on an Apple M5 Pro (5 performance + 10
efficiency cores, 24 GB), 4 shards, 8 workers, no pinning, `wal_sync` on, 5,000 seed documents,
5s warmup and 20s measured per point. **Closed-loop, and the harness shares the machine with the
node**, so the top of the sweep measures the pair and not the server alone.

**Search — saturates at 12, and 16 is worse than free.**

| conc | ok/s | p50 | p90 | p99 | max |
|---|---|---|---|---|---|
| 4 | 13,819 | 284µs | 339µs | 394µs | 1.50ms |
| 8 | 22,388 | 348µs | 423µs | 508µs | 2.07ms |
| 12 | 26,916 | 437µs | 510µs | 617µs | **15.11ms** |
| 16 | 26,920 | 586µs | 661µs | 772µs | 10.17ms |

12 → 16 adds **4 ops/s** and 34% to p50. The scaling efficiency is +62%, +20%, then 0%. Note
`search_threads` defaults to 8 and throughput still improves to 12, so the read pool is not the
only thing absorbing load — but nothing absorbs anything past it. The `max` at c=12 is the
figure to explain: 15ms against a 617µs p99.

**Bulk — throughput is invariant under concurrency, and latency scales exactly with it.**

| conc | req/s | docs/s | p50 | p99 | µs per doc |
|---|---|---|---|---|---|
| 4 | 20 | 12,580 | 151.5ms | 294.5ms | 303 |
| 8 | 20 | 12,363 | 311.5ms | 430.0ms | 623 |
| 12 | 20 | 12,456 | 466.4ms | 671.9ms | 933 |
| 16 | 21 | 12,264 | 647.4ms | 790.9ms | 1,295 |

**This is [CH12](docs/ROADMAP-ARCHIVE.md#ch12--write-path-serialization-and-round-trip-waste)'s fourth bullet, measured.**
Four times the clients moves the same documents per second and multiplies latency by 4.3 — the
signature of a hard serialization point, not of a saturated resource. A saturated resource still
shows *some* gain. The worker-pool report confirms where: `jobs per worker: [0 × 8]` and every
dispatch counter zero, because a `BulkWrite` never reaches the pool and holds the orchestrator
mailbox for its whole duration. **Concurrency is not a tuning knob for bulk on this build; 4 is
as fast as 16 and four times quicker to answer.**

**Single writes — commit-bound, which is [F1](#f1--the-cost-of-a-durable-commit-under-read-load).**

| conc | ok/s | p50 | p99 | max |
|---|---|---|---|---|
| 4 | 289 | 13.04ms | 25.90ms | 143.29ms |
| 8 | 403 | 19.08ms | 33.99ms | 179.02ms |
| 12 | 502 | 23.03ms | 64.31ms | 271.87ms |
| 16 | 640 | 24.48ms | **100.45ms** | 205.28ms |

Each write is its own durable commit across 4 shards. Throughput doubles from 4 to 16 while p99
quadruples. Serially, at concurrency 1, the same write is 4.0ms p50 — so most of what is measured
here is queueing behind other commits, and the growing `max` is commit and merge stalls.

**Batching is worth 19x.** 640 docs/s as single writes at c=16 against 12,264 docs/s in bulk.

**Mixed — 8 is the operating point; past it reads pay and writes do not gain.**

| conc (= 2N in flight) | search ok/s | search p50 | write ok/s | write p50 |
|---|---|---|---|---|
| 4 | 14,299 | 274µs | 261 | 14.90ms |
| 8 | 21,724 | 360µs | 376 | 20.04ms |
| 12 | 21,789 | 546µs | 497 | 24.06ms |
| 16 | 19,895 | 799µs | 622 | 24.96ms |

`--concurrency N` spawns N workers **per workload**, so these rows are 2N requests in flight.
Reads are barely hurt by concurrent writes at c=8 — 21,724 against 22,388 search-only, a 3% loss
— and that is the useful result: the read pool and the shard writers are not fighting at that
level. At c=12 and above search throughput stops improving and then *falls*, while search-only was
still climbing to 26,916.

**The operating point: 8.** Highest search throughput before the tail opens up, 3% read cost under
concurrent writes, and the point at which every extra client is queueing rather than working. For
bulk specifically, lower — concurrency buys nothing there at all.

**Not measured, and it matters:** every figure here is closed-loop service time at a fixed
concurrency. None of it is an arrival-rate SLA.
[F2](docs/ROADMAP-ARCHIVE.md#f2--an-open-loop-load-generator) landed on 2026-09-15 and can produce one; this sweep has
not been re-run against it, and the numbers above stay as they were taken.

**Re-measured 2026-09-06 on the unwind build, and the figures above stand.** Every number in this
sweep was taken on a `panic = "abort"` binary, three days before `232fa9d` set the release profile
to `unwind` — so as written they described a build that no longer ships. Re-running against
today's tree settles what that change cost.

Both profiles were built from the same commit and run **interleaved** — unwind, abort, unwind,
abort — so thermal drift and background load fall on both equally; 3 repeats of the four search
points plus the c=16 write point, same 4 shards, 8 search threads, `wal_sync` on and 5,000 seed
documents as above. Median of 3, with the observed range:

| search conc | unwind ok/s | abort ok/s | delta | ranges |
|---|---|---|---|---|
| 4 | 13,754 [13,562–13,781] | 13,696 [13,546–13,698] | +0.4% | overlapping |
| 8 | 21,790 [21,180–21,898] | 21,097 [20,772–21,447] | +3.3% | overlapping |
| 12 | 26,679 [23,628–27,647] | 24,867 [23,159–26,506] | +7.3% | overlapping |
| 16 | 27,843 [22,972–27,853] | 25,833 [22,019–27,160] | +7.8% | overlapping |
| write, 16 | 620, p50 24.89ms | 624, p50 24.90ms | −0.6% | overlapping |

**No comparison separates, and the direction is the reading.** Every nominal delta favours unwind,
which cannot be a real effect — unwinding tables can only cost. A genuine penalty would show as a
consistent deficit and there is none, so the honest conclusion is *no measurable cost*, not that
unwind is faster. Trust c=4 and c=8, where the spread is ±1.6%; at c=12 and c=16 it opens to ±10%
because the harness shares cores with the node, which is the same caveat this sweep opens with.

The cross-check that makes the rest of it credible: **today's abort build reproduces the
2026-09-02 sweep** — 13,696 against 13,819 at c=4, and the write point at 620–624 ops/s, 24.9ms
p50 and ~100ms p99 against 640, 24.48ms and 100.45ms. Four days and one profile change later, the
harness lands in the same place, so the numbers in this section are reproducible rather than a
single lucky afternoon.

What unwinding actually costs is **4,581,024 bytes** of binary — 24,300,288 against 19,719,264,
measured on the two binaries this comparison used.

### F6 — What fsync actually costs, measured 2026-09-02

The same sweep as [F5](#f5--concurrency-sweep-measured-2026-09-02) with `[storage] wal_sync =
false`, which sets redb's durability to `None` (the banner reports `Durability: Eventual`). Same
node, same binary, same corpus. **Search-only is the control**, because a read never fsyncs:
22,388 → 22,472 ops/s and p50 348µs → 346µs, so the write arms below are not reading machine
noise.

**A single durable write is almost entirely fsync.**

| conc | ok/s on | ok/s off | p50 on | p50 off | p99 on | p99 off |
|---|---|---|---|---|---|---|
| 4 | 289 | **13,267** | 13.0ms | **140µs** | 25.9ms | 252µs |
| 8 | 403 | 14,910 | 19.1ms | 218µs | 34.0ms | 370µs |
| 12 | 502 | 15,926 | 23.0ms | 255µs | 64.3ms | 27.8ms |
| 16 | 640 | 15,699 | 24.5ms | 277µs | 100.5ms | 38.7ms |

46x the throughput and 93x the latency at c=4. Each single write is its own commit, so this is
one APFS fsync per operation and it is essentially the whole cost. The tail does *not* go away —
p99 at c=12/16 is still 28–39ms against a 277µs p50 — and those are Tantivy commit and merge
stalls, which durability has nothing to do with.

**Bulk is only ~30% fsync. The rest is [CH12](docs/ROADMAP-ARCHIVE.md#ch12--write-path-serialization-and-round-trip-waste).**

| conc | docs/s on | docs/s off | gain | p50 on | p50 off |
|---|---|---|---|---|---|
| 4 | 12,580 | 16,106 | +28% | 151.5ms | 114.0ms |
| 8 | 12,363 | 16,236 | +31% | 311.5ms | 238.0ms |
| 12 | 12,456 | 16,041 | +29% | 466.4ms | 359.9ms |
| 16 | 12,264 | 16,086 | +31% | 647.4ms | 486.9ms |

**This is the finding worth acting on.** With the disk taken out of the picture bulk is *still*
flat across concurrency — 16,106 / 16,236 / 16,041 / 16,086 — and its latency still scales
exactly with the client count. So the ceiling on bulk ingestion is not durability; it is the
orchestrator mailbox that a `BulkWrite` holds for its whole duration. Fixing that is worth more
than 30% and costs no safety, where `wal_sync = false` buys 30% and costs the crash-recovery
guarantee.

**And it is not a free speedup — it moves the cost to readers.**

| conc | search on | search off | write on | write off |
|---|---|---|---|---|
| 4 | 14,299 | **4,680** | 261 | 12,143 |
| 8 | 21,724 | **3,872** | 376 | 14,720 |
| 12 | 21,789 | 3,599 | 497 | 15,238 |
| 16 | 19,895 | 3,478 | 622 | 15,589 |

Search throughput in a mixed workload **falls by 82%** and p50 goes 360µs → 1.7ms. Nothing about
reads got slower; the writes got 40x faster, and 14,720 writes/s of index churn is 40x the
Tantivy commits and segment merges competing with the searches. The durable configuration is not
"slow writes" — it is a rate limiter on write-side interference that readers were benefiting
from.

So the honest summary of the flag: it converts a disk cost into a CPU cost and hands the bill to
whoever is reading. For a bulk load with nothing else running, that is exactly the trade you
want, which is what `docs/CONFIGURATION.md` already says. For a node serving queries it is a
regression dressed as a tuning knob.

### F1 — The cost of a durable commit under read load

💭 **Deferred 2026-09-16, deliberately: this node stays durable.** The measurements below stand
and the lever is real; what changed is that the lever this entry names does not exist any more,
and the thing that would replace it trades away the guarantee the project has chosen to keep.

*The middle durability level cannot be selected, only built.* This entry asks for "a durability
level between every commit and none". `wal_sync` maps onto redb's `Durability`
(`storage/src/lib.rs` ~5288), and **redb 4.1 has exactly two variants, `None` and `Immediate`** —
the `Eventual` level that existed in redb 2.x is gone. So there is nothing to select.

*What building it would look like, recorded so it is not re-derived.* redb's own documentation
gives the mechanism: a commit at `None` "will not be persisted to disk unless followed by a
commit with `Durability::Immediate`". So commit `None` normally and have a ticker issue an
`Immediate` commit every N ms — group commit at the fsync layer, with a bounded loss window and
one fsync amortised over everything inside it.

*And why that is not simply `wal_sync = false` with a shorter fuse.* The hazard this project
records against turning the sync off is not lost writes, it is divergence: a crash "can leave the
search index holding documents the document store lost, which recovery cannot repair". A timed
flush narrows that window without closing it, because a tantivy commit fires on its own threshold
or its 5s idle timer and can publish a segment whose documents redb has not yet fsynced. Making
the middle level *safe* therefore means forcing an `Immediate` redb flush before every tantivy
commit, so the store is never behind the index. That ordering is the whole design; without it the
feature is a nicer-sounding way to reach the same corruption.

**Not being built.** A bounded loss window is a different product promise, and the one this node
makes — a commit that returns is on disk — is worth more than the fsync it costs. Revisit only
with a deployment that has asked for the trade by name.

What the rejected linger was meant to paper over, still the reason this entry exists: a commit costs
~12.5ms with searches running against ~4.6ms without, and `wal_sync = false` recovers +86% of
write throughput. The lever is **the fsync itself** — WAL device and placement, or a durability
level between "every commit" and "none" — not how the writer groups writes.

**The +86% is hardware-specific and understates it badly on some machines**, measured
2026-09-02 — see [F6](#f6--what-fsync-actually-costs-measured-2026-09-02). On an M5 Pro over
APFS, turning `wal_sync` off took a single write from 13.0ms to **140µs** at p50 and its
throughput from 289 to 13,267 ops/s: the fsync was ~99% of the operation, not 46% of it. The
figure to quote is the *shape* — fsync dominates a single durable write — and not the
percentage, which belongs to the disk it was taken on.

The reasoning is in [Mixed read/write load, measured](docs/ROADMAP-ARCHIVE.md#mixed-readwrite-load-measured), which
also records why the linger cannot be rebuilt from that reasoning alone.

- ✅ [**F2 — An open-loop load generator**](docs/ROADMAP-ARCHIVE.md#f2--an-open-loop-load-generator)

### F3 — Take unkeyed searches off the coordinator

◐ **The standalone half is done** 2026-09-02. **The clustered half is turned down** 2026-09-16,
on inspection rather than measurement, and the reason is worth more than the hop it would save.

*The node count is genuinely not published.* `ConsistentRing::len()` returns the number of vnode
tokens, not of nodes — each node contributes many — so nothing in the published state answers
"how many nodes are there". (It was being logged as `ring_nodes` on every topology update, which
reads as a cluster size and is not one. Corrected to `ring_tokens`.) Publishing a real count
alongside the ring is a small change.

*What stops it is that the ring lags the authority.* The coordinator owns `expected_nodes` and
publishes the ring through a `SubscribeTopology` channel and a fire-and-forget `tell`
(`main.rs` ~604), so the router's copy is behind the coordinator's own state by a channel hop and
an actor message. Asking the coordinator — what a keyless operation does today — reads the
authority; reading a published count reads a copy that is briefly stale.

For a keyed operation that is harmless: a wrong answer is a forward, and
[OB3](docs/ROADMAP-ARCHIVE.md#ob3--a-single-write-or-delete-can-land-on-the-wrong-shard) bounds it. For a **keyless**
one it is not, and keyless is the case this item exists for. A scatter-gather that believes the
cluster is one node returns only local results — no error, no partial flag, just a short answer —
for the window between a peer becoming live and the ring arriving. That is the failure shape
[OB8](docs/ROADMAP-ARCHIVE.md#ob8--a-paged-search-loses-its-page-on-the-streaming-fan-out) and
[OB9](docs/ROADMAP-ARCHIVE.md#ob9--a-bulk-delete-drops-a-peers-per-id-errors) were opened for.

The saving is one mailbox hop per keyless operation on a clustered node, and
[F3's own measurement](#f3--take-unkeyed-searches-off-the-coordinator) put that at a
single-request tail improvement and nothing at concurrency. **Not worth a window where a search
silently under-reports.** The standalone shortcut stays because `clustered = false` is static
configuration: a peer can never appear, so there is no window to be stale in. Revisit only with a
topology version the router can check cheaply enough to make the shortcut provably current.

`resolve_local` opened with `let key = routing_key?`, so every *keyless* operation asked the
coordinator. Counted on a standalone release build against a 2,000-document index — by grepping
the coordinator's own `RouteOperation` debug line, so this is asks and not inference:

| operation | coordinator asks before | after |
|---|---|---|
| search | **1 per search** | 0 |
| streaming search | **1 per search** | 0 |
| `GET /_indexes` | **1 per call** | 0 |
| single write | 0 | 0 |
| bulk write / delete | 0 route asks (but see [F4](docs/ROADMAP-ARCHIVE.md#f4--the-bulk-paths-asked-the-coordinator-before-they-knew-they-needed-to)) | 0 |

A search has no routing key to resolve, so *every* search took the ask — and the answer could
only ever be `Local`, because `decide_route` has one node in `expected_nodes`. `NodeConfig`
already grew `clustered` for a5ed2ff's schema gate, and it answers the same question statically:
a node with clustering off will never have a peer. `RouterActor` now reads it and takes the local
arm for keyed and keyless alike. Pinned by `a_lone_node_can_only_ever_be_routed_to_locally`, in
the coordinator's own tests, because the claim being relied on is `decide_route`'s and not the
router's.

**What it is worth, measured rather than assumed.** Release build, 2,000-document index,
five repeats after the change to establish the spread:

| | before | after (5 runs) | outside the spread? |
|---|---|---|---|
| search p50, c=1 | 0.358ms | 0.353–0.357ms | marginally |
| search p99, c=1 | 0.504ms | 0.402–0.476ms | **yes** |
| search p50, c=16 | 3.276ms | 3.249–3.300ms | no |
| search p99, c=16 | 5.924ms | 5.806–6.073ms | no |
| search throughput, c=16 | 4,489 ops/s | 4,439–4,519 ops/s | no |

So: a real improvement to the **single-request tail**, and nothing at concurrency, where the read
pool's eight search threads are the constraint and a removed mailbox hop disappears into
queueing. It is not a throughput change and should not be sold as one. What is unambiguous is the
work removed — 150 coordinator asks over 250 operations, down to **zero** — and that a standalone
node no longer consults a cluster it does not have, which is now structural rather than
incidental.

- ✅ [**F4 — The bulk paths asked the coordinator before they knew they needed to**](docs/ROADMAP-ARCHIVE.md#f4--the-bulk-paths-asked-the-coordinator-before-they-knew-they-needed-to)

### F7 — The request timeout sheds the client, not the work

⚠️ **Confirmed by measurement** 2026-09-15 (0.3.3 stability audit, finding 05), and worse than
it was described. The mechanism was reasoned about correctly; what the reasoning understated is
the size of the effect. **Goodput does not degrade under this failure. It goes to zero.**

The mechanism, unchanged: searches run as blocking closures dispatched with `spawn_blocking` onto
the read pool, bounded by `max_blocking_threads` (`node_orchestrator.rs` 8341). Tokio never
cancels a blocking closure — dropping its `JoinHandle` neither stops work that has started nor
dequeues work that has not — so when `TimeoutLayer` (`routes.rs` 241) fires it drops the request
future and releases the concurrency permit while the Tantivy work behind it runs to completion.
Admission is capped (`max_concurrent_requests`); the backlog behind it is not.

**Measured**, with [F2](docs/ROADMAP-ARCHIVE.md#f2--an-open-loop-load-generator)'s open-loop generator, on two machines.
Release node and release harness co-located in both, a 200,000-document index, 4 shards,
`search_threads = 2`, `max_concurrent_requests = 3000`. Harness lag p99 stayed at or below 1.1ms
on every M1 arm and 608µs on every M5 arm, and no arm dropped an arrival or returned an INVALID
verdict, so these are node measurements and not the generator. The two columns are the same node,
the same index and the same offered load; the only thing that differs is the timeout.

**Apple M1** (4+4 cores, 16 GB):

| offered | `request_timeout_secs = 1` | `request_timeout_secs = 300` |
|---|---|---|
| 1,000/s | **1 ok/s**, 14,949 × 408 | **735 ok/s**, 3,930 × 503 |
| 2,000/s | ~0 ok/s, 29,872 × 408 | 733 ok/s, 18,885 × 503 |
| 3,000/s | ~0 ok/s, 44,466 × 408 | 729 ok/s, 34,232 × 503 |
| 4,000/s | ~0 ok/s, 45,000 × 408 | 729 ok/s, 49,277 × 503 |

**Apple M5 Pro** (5 performance + 10 efficiency cores, 24 GB) — the machine
[F5](#f5--concurrency-sweep-measured-2026-09-02)'s sweep was taken on — same protocol, re-run
2026-09-15:

| offered | `request_timeout_secs = 1` | `request_timeout_secs = 300` |
|---|---|---|
| 1,000/s | **233 ok/s**, 15,304 × 408 | **995 ok/s**, 73 × 503 |
| 2,000/s | 1 ok/s, 39,990 × 408 | 993 ok/s, 20,137 × 503 |
| 3,000/s | ~0 ok/s, 59,191 × 408, 1,018 × 503 | 990 ok/s, 40,400 × 503 |
| 4,000/s | ~0 ok/s, 60,000 × 408, 20,210 × 503 | 988 ok/s, 60,452 × 503 |

Real capacity is ~730 searches/s on the M1 and ~990/s on the M5, and each control column delivers
its own capacity at every level of overload — flat, with the excess refused cleanly as 503. That
is textbook graceful degradation. The left column is the same machine doing the same work and
delivering **none of it**, because every search it completes belongs to a client the timeout
abandoned while it queued. The node is not slow and it is not idle. It is fully busy producing
answers nobody is left to receive.

**A third more capacity buys no resistance to it.** The M5 reaches the same zero, one step
later: its 1,000/s arm still clears 233 ok/s where the M1's was already at 1, and by 2,000/s the
two are indistinguishable. What the extra capacity moves is the offered rate at which the collapse
completes, not whether it completes — which follows from the regime condition below being a ratio,
not a rate.

The per-second series added for this measurement shows the crossover directly, on the M5 arm at
1,000/s offered with a 1s timeout. Successes fall as timeouts climb, at a fixed offered rate:

```
         ok/s  1045 1005 1008 1012  589    0    0    0    0    0 …
408 timeout/s     0    0    0    0  397  933 1006 1000 1031  977 …
```

**It recovers, but not promptly.** Dropping from 3,000/s to 300/s — 41% of M1 capacity — left
goodput at zero for a further **12 seconds**, with 408s continuing at the full offered rate,
before it returned:

```
ok/s       0 0 0 0 0 0 0 0 0 0 0 0 51 303 287 314 251 277 292
```

So it is not permanently metastable: the backlog drains at `capacity − offered`, and the dead
period scales with how deep admission lets the backlog get.

**The M5 shortens the dead period in the direction that reading predicts.** The same 3,000/s →
300/s drop left goodput at zero for **4 seconds**, not 12:

```
         ok/s    0    0    0    0  149  284  308  277  317  307 …
408 timeout/s  310  303  337  293  173    0    0    0    0    0 …
```

Admission caps the backlog at 3,000 requests on both machines, so the drain is
`3000 / (capacity − offered)`: 3000/(730−300) ≈ 7s against 3000/(990−300) ≈ 4.3s. The M1 took
longer than its own arithmetic predicts and the M5 landed on it, which puts the dead period in the
region the model describes without making the model exact. The operational point is unchanged
and now has a second data point: recovery time is set by admission depth, so the same knob that
creates the exposure also decides how long a node stays dark after the load relents.

**What decides whether a node is exposed.** The regime is entered when
`max_concurrent_requests / service_rate > request_timeout_secs`. At the 128 default against
~730/s that is 175ms versus an effective **60s** — three orders of magnitude of headroom, which
is why no default deployment has ever seen this and why the audit could only reason about it.

*The timeout a default node actually runs is 60s, not the 30s this document said.*
`effective_request_timeout_secs` (`config.rs` 1067) honours `request_timeout_secs` only when it
**differs** from the default of 30, and otherwise derives `max(60, max_record_size_mb / 10)`. So
the literal value 30 is indistinguishable from leaving the key unset, and both resolve to 60 for
any `max_record_size_mb` below 600 — so, in practice, always. `cameodb check-config` prints the
resolved figure and was the tell. This widens the headroom rather than narrowing it, but the condition above is written in
terms of a number the configuration file cannot currently express, which is worth knowing before
anyone tunes against it.

Both machines confirm the headroom, and the M5 widens it. The M1 with a 5,000-document index and
8 read threads (capacity ~9,300/s) produced **zero 408s across 1.7M requests** at up to 16,000/s
offered, peaking at 9,697 ok/s and still serving 8,852 ok/s under 60% overload. The M5 at the same
settings has a knee at **~26,500/s** — 16,000/s is not yet overload for it, sustained with 16
requests in flight against the admission ceiling of 128 — and produced **zero 408s across
3,658,940 requests** offered up to 50,000/s, holding 24,385 ok/s while refusing 51% as 503.

The danger is reached by *raising* `max_concurrent_requests`, which is exactly what an operator
does when they start seeing 503s.

**Fix 1 — reject at dequeue. ✅ Done 2026-09-15**, and the implementation corrected the entry
twice. Both corrections came from measurement, and both are worth keeping.

*The queue is not where this said it was.* The entry blamed `spawn_blocking`, so the first
attempt stamped a deadline in `dispatch_read_pool`. It shed **nothing** — `read_pool_abandoned`
stayed at 0 through a full collapse. The backlog forms one layer up, in the orchestrator
worker channel (`OrchestratorJob`, 512 per worker), and the read pool is downstream of an
admission gate that keeps it shallow. The check belongs at `rx.recv()` in the worker loop.

*Rejecting **at** the deadline is not enough.* Moved to the worker queue, the check fired
hard — 11,656 jobs refused — and goodput stayed at zero. A job admitted with 10ms of budget
left still needs its whole service time, so the queue simply settled onto the deadline and
every job that passed finished after its client had gone: 13,363 completed, all wasted. The
check has to reserve what the work costs, not merely what it has already spent. So the worker
keeps an EWMA of dequeue-to-answer per class of operation — a bulk write is not held to a
point search's service time — and admits only while `elapsed + 2 × estimate` fits the budget,
where `elapsed` runs from when the request *arrived*, not when it was dispatched: the body
read, decompress, parse and routing a large write already paid for are spent budget too.
Measured rather than configured: it moves with index size, shard count and load.

*The reserve has to be capped, and the cap is load-bearing.* Uncapped, an estimate above half
the budget makes the reserve exceed the budget outright — every job is refused, including one
that has waited no time at all, so nothing completes, nothing updates the estimate, and the node
refuses everything for good. That is F7's own metastable shape, reintroduced by its fix. Capped
at half the budget, a freshly arrived job is always admitted, which is what keeps the estimate
measured. The cap also turned out to be worth 44% of goodput on its own, the uncapped reserve
having been the more conservative of the two.

**Measured after, M1, same node, same 200k index, `request_timeout_secs = 1`:**

| offered | before | after |
|---|---|---|
| 300/s (under capacity) | — | 301 ok/s, p99 10.4ms, **0 shed**, 0 × 408 |
| 1,000/s | **1 ok/s**, 14,949 × 408 | **572 ok/s**, 8,516 × 503, **0 × 408** |
| 3,000/s | ~0 ok/s, 44,466 × 408 | **554 ok/s**, 44,077 × 503, 20 × 408 |

Goodput is flat under 3× overload instead of zero, essentially every refusal is a 503 a client
can act on rather than a 408 after a wasted second, and a node that keeps up is untouched — the
300/s arm sheds nothing and answers in 10ms at p99.

**It does not recover full capacity, and it is no longer perfectly clean.** The control column
delivers ~730/s where this delivers ~555/s, so the reserve still costs about a quarter of what
the node could serve; and at 3,000/s a 0.037% tail (20 of 54,071) still times out, against none
at the more conservative uncapped reserve. Both are the same dial. Whether the factor should be
tuned further, or replaced by a percentile of the service distribution rather than twice its
mean, is open and is the obvious next measurement. *That measurement was taken on the M5 and the
premise did not survive it — the reserve costs ~2% there, not a quarter; see the 2026-09-16 M5
run at the end of this entry.*

**Fix 2 — bound the backlog at admission. ✅ Done 2026-09-15**, and like fix 1 it corrected
the entry that asked for it — this time about why it was worth doing.

Admission counts requests, not the work they imply: `max_concurrent_requests` at 3,000 against
~500 searches/s is seconds of backlog against a one-second budget. `QueueLoad` turns the
accounting the pool already keeps — a single pool-wide `outstanding` counter, maintained where
jobs are handed to and leave the workers, and fix 1's service estimates — into Little's law,
and both the HTTP admission guard (`routes.rs`) and the dispatch path refuse against it before
a body is read. The door does not know the routed class, so it judges on the blended estimate;
the worker rechecks against its own. The estimate is the pool's own; nothing new is measured.

*The premise was wrong.* This entry said fix 2 was "the thing standing between ~555/s and
~730/s". It is not, and the ~730/s control it was measured against does not reproduce. Re-run
2026-09-15 on the same M1, same 200k index, same settings, the 300s-timeout control now serves
**417/s** in steady state where fix 1 alone serves **553/s** — fix 1 is *faster* than the
control, so the gap fix 2 was supposed to close is not there in the form described. What the
earlier column measured was a less-loaded machine, and the two sessions' absolute numbers are
not comparable. Only same-session comparisons below.

*And the difference it does make to throughput is below this machine's noise floor.* The same
binary run back to back at 1,000/s offered gave 533/s and 494/s in steady state — an 8% spread,
which is wider than every difference between fix 1 and fix 2 measured here. Anything at the
few-percent level on this box is not a result.

**Measured, M1, 200k index, `request_timeout_secs = 1`, `max_concurrent_requests = 3000`,
`search_threads = 2`. Steady-state ok/s, not the run mean — the mean is dominated by the
opening second, where an unbounded queue absorbs a burst it will answer far too late.**

| offered | control (300s timeout) | fix 1 | fix 2 |
|---|---|---|---|
| 300/s | — | 301 ok/s, p99 10.4ms, 0 shed | 299 ok/s, p99 14.4ms, **0 shed** |
| 1,000/s | 417/s, p50 **7,106ms** | 553/s, p50 880ms | 521/s (494–536), p50 836ms |
| 3,000/s | 410/s, p50 **7,314ms** | 425/s, p50 850ms | 410/s, p50 782ms |

So on throughput and latency fix 2 changes nothing measurable. What it changes is categorical:

- **Where the refusal happens.** Under fix 1 at 3,000/s the node refused 133,039 jobs at a
  worker and none at the door; under fix 2, 19,112 at the door against 144 at the worker. The
  dequeue check has become the backstop it was meant to be, and a refused request no longer
  pays for its body, its parse, a permit and a channel hop first. On this workload — searches
  with tiny bodies — that saving is not visible. On a write it is the body.
- **What the client is told.** `503 Overloaded: a 832ms backlog against a 1000ms request`
  instead of `read abandoned`, and every `503` this node raises now carries `Retry-After`. The
  admission guard always did; a refusal arriving through `AppError` did not, so the same
  condition advised the caller differently depending on which layer noticed it. Where the
  refusal is made on a predicted wait the header carries that wait, so a retry lands after the
  backlog rather than back inside it; where it is not, a second stands in.
- **A queue with no deadline check, closed.** A full worker queue used to divert to the actor
  mailbox: capacity 64, `ask` *waits* rather than failing, serialised through one task, and
  nothing on that path checks a budget — F7's mechanism intact in the overflow lane. It is
  refused instead. Worth knowing that it was never reached in any arm measured here, before or
  after: `actor_mailbox_fallbacks` stayed at 0 even at 4,000/s against 8,192 permits, because
  fix 1's dequeue refusal drains the worker queues faster than admission can fill them. This is
  a hole closed on the code, not on evidence of it being entered.
- **The node reports the number it is refusing on.** `queue_depth` and `predicted_wait_ms` in
  health, `dispatch.refused_at_admission` in `/_admin/workers`.

*A shallower queue is a slower one, which is why the target is the deadline and not a fixed
lookahead.* Bounding the backlog to one service round served 417/s, two rounds 443/s, and the
depth the deadline rule settles on ~521/s; the 3,000-deep control, 417/s. Throughput is not
monotonic in queue depth — too shallow starves the pool, too deep thrashes — and the deadline
rule lands near the optimum without a tuning constant. A door *weaker* than the worker was also
tried, refusing only at `predicted > budget` and leaving anything marginal to the worker: 424/s,
20% down and well outside the noise band, because letting the queue grow past what the worker
will accept only means refusing the same requests later.

**Recovery was already fixed by fix 1, not by this.** The 3,000/s → 300/s drop that once left
goodput at zero for 12 seconds now returns 310 ok/s in the first second at p50 7ms, and does so
identically with and without fix 2.

**[OB13](docs/ROADMAP-ARCHIVE.md#ob13--the-health-endpoint-fails-under-overload-but-not-for-the-reason-it-looked-like)
re-verified**: 14 of 14 probes `200` under 3,000/s, p50 52.8ms. `/_admin/*` is exempt from the
backlog gate for the same reason health is exempt from the semaphore — a node that stops
answering the endpoint that explains why it is refusing cannot be diagnosed at the one moment it
matters.

Not measured: whether the earlier refusal pays for itself on a large-body write workload, which
is the case it was built for and the one arm here does not cover. *Measured 2026-09-16 and the
answer is that it never gets the chance — the bulk lane reaches neither gate. See
[F8](docs/ROADMAP-ARCHIVE.md#f8--the-overload-gates-do-not-cover-the-bulk-write-path).*

**Fix 3 — warn on the ratio. ✅ Done 2026-09-15.** `cameodb check-config` gained an `overload`
rule, beside the `limits` rule that already weighs `max_concurrent_requests × body limit`
against the memory budget.

*The ratio could not be checked the way this entry asked for it.* It wanted admission divided
by "a plausible service rate" compared against the timeout, but the tool cannot know a node's
service rate, and any constant standing in for one is wrong for somebody — the measurements in
this entry alone span 410/s and 26,500/s on the same code. So the condition is inverted:
`max_concurrent_requests / request_timeout_secs` is the rate *at which the configuration enters
the regime*, which is arithmetic with no assumption in it, and the operator is handed that
number to check against a node they can measure.

The one judgement left is where to warn, and F7's own arms set it: 500/s, just above the ~410/s
slowest steady state measured here (M1, 200k documents, `search_threads = 2`, 3x overload). A
configuration asking the node to beat that is asking for more than this project has measured on
its slowest arm.

```
[PASS] overload    128 concurrent / 30s timeout = safe above 5 requests/s
[WARN] overload    max_concurrent_requests (3000) against a 1s request timeout admits more
                   work than the budget covers unless this node serves over 3000 requests/s...
```

A default node is three orders of magnitude clear of it, which is why the failure was only ever
reached deliberately and why the rule stays quiet by default. The warning names both knobs that
settle it, and a test pins the route an operator actually takes into the regime — raising
`max_concurrent_requests` because the node is answering 503, with nothing else changed.

**F7 is now closed.** All three fixes are in, and what each was for is worth keeping distinct:
fix 1 is the one that recovered goodput and recovery time, fix 2 moved the refusal to the door
and closed a queue that checked no deadline, and fix 3 is what tells an operator they are
walking into it. Two of the three entries were wrong about their own premise until measured.

**Verified against the pre-fix binary, 2026-09-16.** Every arm above was measured as its own
fix landed, each against the binary carrying it. This is the comparison that was missing: a node
built from `6c43c7e` — the commit before fix 1, and the one that made `request_timeout_secs`
honoured at all — run in the same session on the same M1, against the same seeded index and the
same configuration as the current binary. 200,000 documents, 4 shards, `search_threads = 2`,
`max_concurrent_requests = 3000`, `request_timeout_secs = 1`, 20s arms, harness lag p99 at or
below 2.2ms on every arm quoted.

| offered | before (`6c43c7e`) | after (`c105536`) |
|---|---|---|
| 300/s | 299 ok/s, 0 shed, p99 22.9ms | 299 ok/s, 0 shed, p99 16.7ms |
| 1,000/s | **0 ok/s**, 19,956 × 408 | **541 ok/s**, 9,138 × 503, 10 × 408 |
| 3,000/s | **0 ok/s**, 58,942 × 408, 1,267 × 503 | **500 ok/s**, 50,207 × 503, **0 × 408** |
| health under 3,000/s | 408 at 1,001ms, from the third probe on | 200 at ~130ms, 16 of 16 |
| 3,000/s → 300/s | 0 ok/s for the whole 15s step | 310 ok/s in the first second, p50 4ms |

The counters say the same thing about where the refusal is now made: 71,707
`refused_at_admission` against 1,518 `abandoned` at a worker across the three arms, with
`actor_mailbox_fallbacks` at 0 throughout. The two 300/s arms are within noise of each other, so
the gate still costs nothing to a node that keeps up.

*Read these as a before and after, not as capacity.* The absolute figures sit at the low end of
the 494–553/s band recorded above because the machine was carrying an ordinary desktop load
throughout, and every arm is a single 20s run.

The recovery arm came out worse before than the 12s recorded above: the pre-fix node served
nothing for the entire 15s it was offered 300/s after 3,000/s, where the current binary is back
to 310 ok/s within a second of the drop. That is the same relationship, not a new one — the dead
period is admission depth divided by spare capacity, and a busier machine has less to spare.

`cargo test --workspace` passes 797 tests across 43 suites at this commit and `cargo clippy
--workspace --all-targets` is clean. Fix 3 was checked against the benchmark configuration
itself, which is also what confirms the arms ran on a one-second budget: `check-config` reports
`timeout 1s (set)` rather than the derived 60s, and raises the `overload` warning on it.

A second guard remains in `dispatch_read_pool` against the full budget, for a configuration
where the read pool rather than the worker channel is the deep queue. It was kept on reasoning
rather than evidence when the fixes landed, no arm having fired it. The 2026-09-16 run did:
`read_pool_abandoned` reached 53 across the three arms, against 1,518 refused at a worker and
71,707 at the door. It is a backstop that is genuinely reached, three orders of magnitude below
the door, rather than a guard kept on argument alone.

**[OB13](docs/ROADMAP-ARCHIVE.md#ob13--the-health-endpoint-fails-under-overload-but-not-for-the-reason-it-looked-like)
is closed by this on the search path, as predicted and now measured** — and reopens on the write
path, where health queues behind a bulk write rather than behind the backlog
([F8](docs/ROADMAP-ARCHIVE.md#f8--the-overload-gates-do-not-cover-the-bulk-write-path)). Under 3,000/s against the same
node that previously answered health in 1001.8ms with every probe a 408, fourteen consecutive probes
returned **200 in ~120ms**. One fix, both entries. The 2026-09-16 run has it on both binaries at
once: the pre-fix node answered its third probe and everything after it with a 408 at 1,001ms,
the current one 200 in ~130ms on sixteen of sixteen.

**Re-measured on the M5 Pro, 2026-09-16.** The before-and-after above is an M1 result; the M5 had
only a pre-fix column, recorded the day before. This closes that gap on the second machine, and
one of its numbers contradicts the M1 reading. Release build of `525740c`, 15 cores, 24 GB,
macOS 26.6.2, same protocol throughout: 200,000 documents, 4 shards, `search_threads = 2`,
`max_concurrent_requests = 3000`, `request_timeout_secs = 1`, 20s arms after a 5s warmup, Poisson
arrivals, seed 1. Harness lag p99 stayed at or below 1.12ms on every arm, no arm dropped an
arrival and no verdict came back INVALID, so these are node measurements and not the generator.
Seeded once at the default timeout with the node restarted on the one-second budget, which
`check-config` confirmed as `timeout 1s (set)` while raising the `overload` warning on it.

| offered | before (pre-fix, 2026-09-15) | after (`525740c`) |
|---|---|---|
| 300/s | — | 300 ok/s, 0 shed, p99 5.6ms |
| 1,000/s | **233 ok/s**, 15,304 × 408 | **927 ok/s**, 1,433 × 503, **0 × 408** |
| 2,000/s | 1 ok/s, 39,990 × 408 | **923 ok/s**, 21,550 × 503, **0 × 408** |
| 3,000/s | ~0 ok/s, 59,191 × 408, 1,018 × 503 | **919 ok/s**, 41,829 × 503, **0 × 408** |
| 4,000/s | ~0 ok/s, 60,000 × 408, 20,210 × 503 | **920 ok/s**, 61,815 × 503, **0 × 408** |
| 3,000/s → 300/s | 0 ok/s for 4s after the drop | 310 ok/s in the first second, p50 1.95ms, 0 shed |

Steady-state goodput is flat at 879–917 ok/s from 1,000/s through 4,000/s offered, and **not one
408 was raised in the entire session** — every refusal was a 503 carrying `Retry-After` and a
body naming the backlog against the budget, 157,746 of them client-observed across the measured
arms. Health answered 25 of 25 probes `200` on every arm, p50 72ms at 4,000/s. `jobs_completed`
came to ~23,600 per arm whether that arm offered 1,000/s or 4,000/s: the node does a constant
amount of real work and wastes none of it on clients that have already gone.

Where the refusal is made reproduces and sharpens. Counted node-side across the whole arms
session, warmups included: 196,132 `refused_at_admission` against 745 `abandoned` at a worker —
263 to 1 — with `actor_mailbox_fallbacks` at 0 throughout. `read_pool_abandoned` stayed at **0**
here where the M1 run reached 53, so the read-pool backstop is reached on some machines and not
others, which is what a backstop should look like.

***The quarter of capacity the reserve was said to cost does not reproduce.*** A same-session
control — the same node and index restarted on `request_timeout_secs = 300`, so admission is the
only gate and no deadline logic runs — puts the cost at roughly nothing:

| at 3,000/s offered | steady goodput | p50 | peak in flight |
|---|---|---|---|
| control, 300s timeout | 897 ok/s | **3,334ms** | 3,007 |
| current, 1s timeout | 879 ok/s | **873ms** | 836 |

Two percent apart on goodput, which is inside this harness's noise, against a p50 **3.8× lower**
and a queue **3.6× shallower**. So on this machine the deadline reserve is close to free, and what
it buys is latency and a bounded queue rather than throughput — not the 555-against-730 trade the
M1 recorded. That also empties the open question raised under fix 1: there is no quarter of
capacity here to reclaim by tuning the 2× factor or replacing it with a percentile of the service
distribution. Whether the M1 figure was the machine or the older binary is not settled by this run.

*Read as a before and after on one configuration, not as the box's ceiling.* `search_threads = 2`
is deliberately small so the overload regime is reachable at a few thousand requests a second, the
harness was co-located on a machine where core pinning is a no-op, and every arm is a single 20s
run.

Not yet measured: whether a retrying client deepens it (each arm here used a fixed arrival rate
and no retries). **The write path, which has its own queue, was measured 2026-09-16 and does not
hold** — F7's gates are absent on the bulk lane and its original collapse is intact there, with
OB13 reopening on a second mechanism. Filed as
[F8](docs/ROADMAP-ARCHIVE.md#f8--the-overload-gates-do-not-cover-the-bulk-write-path).

- ✅ [**F8 — The overload gates do not cover the bulk write path**](docs/ROADMAP-ARCHIVE.md#f8--the-overload-gates-do-not-cover-the-bulk-write-path)
- ✅ [**F11 — The disk a delete frees was never returned**](docs/ROADMAP-ARCHIVE.md#f11--the-disk-a-delete-frees-was-never-returned)

### F12 — Times reported to the microsecond

💭 **Deferred** 2026-12-07: milliseconds stay the resolution for now, and the design below is
kept for when sub-millisecond figures are wanted. Planned 2026-11-30, for 0.4.x.

Every `took_ms` and every `stats.timings_ms` stage is
`Duration::as_millis()`, which drops the fraction: a search of 0.9 ms answers `0`, one of 1.9 ms
`1`. On a warm node a count, a keyed lookup or a term regex often answers in under a millisecond
— a term regex over 497k code rows reported `took_ms: 0` on 2026-11-30 — so the figure says least
where queries are fastest. A stage summed from pieces adds up what each piece dropped
(`merge_ms += …as_millis()` per assembly step), so several sub-millisecond steps report `0`
together.

**The change.** `took_ms` and each `timings_ms` stage become a decimal number of milliseconds,
rounded to the microsecond — `0.042`, `12.381`, `855.214` — everywhere `took_ms` is answered: a
search, plain and streamed, the merge across nodes, a write, a delete by query, the index
listing. One helper turns a `Duration` into that number, and a stage is summed as `Duration`s and
converted once.

- **Always a decimal, not only below 1 ms.** A field whose type depends on its value breaks a
  typed client only on its fast queries, which is the hardest failure to trace. JSON consumers
  that read a number keep working; one that reads an integer does not, so the change is in the
  upgrade notes.
- **Not a second field.** `took_us` beside `took_ms` would keep the type and say the same
  thing twice in every answer.

**Needed with it.**

- **The wire.** `storage::SearchTimings` rides `SearchKeysReply` between nodes as named
  MessagePack with `u64` fields. The fields stay, and each stage gains a microsecond field with
  `#[serde(default)]`: a reply from an older node has none, and its milliseconds are used as
  before.
- **The readers.** The router reads each node's `took_ms` for the slowest one (`router.rs`,
  `as_u64`): read as `f64`. An older router reading a newer node's decimal gets nothing and falls
  back to its own measured time, as it does for a node that sends none. The benchmark records the
  node's `took_ms` as whole milliseconds times 1,000 (`openloop.rs`, `workload.rs`), so every
  sub-millisecond search counts as 0 µs: read the decimal, so node-reported latency below 1 ms is
  real.
- **Unchanged.** MCP answers leave out `took_ms` and `stats` (Y9), so agents see nothing new; the
  SDK and the CLI do not read them.
- **Docs.** The API reference's examples, and an upgrade note in the release's changelog.

**Tests.** A search answering in under a millisecond reports a `took_ms` above 0 with at most
three decimals; a stage of several sub-millisecond steps reports their sum; a reply without the
microsecond fields, as an older node sends it, merges on its milliseconds; the router's slowest
node read from decimals.

- ✅ [**F13 — One redb file per index, in the index's directory**](docs/ROADMAP-ARCHIVE.md#f13--one-redb-file-per-index-in-the-indexs-directory)

---

## G. Code health, reviewed at 0.3.1

Reviewed 2026-08-16, after the paging and MCP work landed; re-checked 2026-08-26, when every
item was still present. Nothing here changes behaviour; each item is a place the code now says
one thing twice, or where the next feature will cost more than it should. Ordered by what each
buys, not by effort.

CH8–CH12 were added by the 2026-09-01 write/read/delete review and are the same kind of item:
write-path allocations and duplication that cost latency but are not defects.

- ✅ [**CH1 — One scatter-gather, written twice**](docs/ROADMAP-ARCHIVE.md#ch1--one-scatter-gather-written-twice)
- ✅ [**CH2 — The merge primitives deserve their own module**](docs/ROADMAP-ARCHIVE.md#ch2--the-merge-primitives-deserve-their-own-module)

### F14 — A write flushed to a log, its pages later

📋 **Planned: the first large item after 0.4.0.** Agreed 2026-12-28, from measuring [AA60](#aa60--a-file-that-grows-with-every-commit).

A write is durable once redb has committed it, and that costs far more than the write. 125 small rows touch about 125 pages of the tree, so a commit writes 590 KB for 18 KB of
documents and waits for two flushes: over 85% of a small write's time. `quick_repair` adds redb's record of free pages, whole, with every durable commit, whatever its size:

| The index's file | One small commit writes | and takes |
|---|---|---|
| 2 GB | 0.3 MB | 2.3 ms |
| 16 GB | 2.2 MB | 4.8 ms |
| 64 GB | 8.3 MB | 10.7 ms |
| 128 GB | 16.5 MB | 17.5 ms |

That is 128 KB for each GB of file, so a file of 10 TB would write 1.3 GB for each commit. Without `quick_repair` such a file is checked for hours after a crash, so it stays on.

- **Change:** each index gets an append-only log beside its redb file. A batch is appended with its sequence and a checksum and flushed once; the same batch then goes to redb with
  `Durability::None`, a path that exists for `wal_sync = false`. redb commits durably, with `quick_repair`, when the log reaches a size: an event, with no timer. Then the log is used again from
  its start, so its space is already on disk and no write waits for a file to grow. The free-page record is paid once for many writes.
- **With it, the record is also written less:** a shard of 1.3 TB writes 178 MB for a batch of 4 MB, 160 of them the record ([AA62](docs/ROADMAP-ARCHIVE.md#aa62--a-very-large-index-read-its-record-of-free-pages-back-with-every-commit)).
- **After a crash** redb opens at its last durable commit, at once, the log is replayed from there to its last whole record, and what Tantivy has not committed is replayed as today. The log's size
  bounds the first replay.
- **Measured with a prototype that recovers nothing,** on one node and XFS, medians of three rounds: single writes 3,200 to 9,100/s, bulks of 50 from 55,400 to 153,000 documents/s,
  bulks of 4,000 +8%. The ceiling, no flush at all, was 26,300 and 235,700.
- **To decide:** one log for each index or for each shard, where writes to several indexes would share a flush but a drop no longer removes one directory; how the size at which redb commits follows
  the size of the file; what holds the pages not yet written, which redb keeps in its cache; what `read_index`, `compact`, `migrate` and a backup do with a log that is not empty; and how an older
  node is kept off one, since it would not see its writes.
- **To prove:** nothing acknowledged is lost when a node is killed at any step, with a torn last record, and with a full disk; and a start after a crash is as fast as now on a large file.
- **With it:** AA60 is not needed, and the log is what [V3](#v3--the-wal-kept-until-replicas-confirm-it-and-the-change-stream) keeps for replicas.

### CH3 — Cursor paging (`search_after`)

📋 The deep-page refusal already tells callers to "sort on a field that lets you resume from the
last hit" — advice nothing implements. A `search_after` parameter on a sorted search (resume
past the last sort key, tie broken the way the merge already breaks it) makes page *N* cost what
page 1 costs, where offset paging fetches and discards *N−1* pages from every source — the cost
`SearchWindow::checked` exists to refuse. The merge already threads `_sort_key` through every
hit, which is most of the cursor.

Belongs beside [A1 (MCP streaming)](#a1--mcp-streaming): both answer "the result is larger than
a page", and building either changes how the other should work.

*Corrected 2026-11-02:* the merge's tie-break cannot be resumed from. Ties fall to the shard's id,
then the hit's place in its shard — tantivy's doc address, which a commit or merge moves — and
across nodes to the order the receiving node asked its peers. A cursor needs a total order on
(sort key, document id), which changes today's tie order; tantivy 0.26 has no `search_after`, but
its tuple sort keys put the cursor inside the collector, keeping `total_hits` whole. The key in a
cursor is typed and encoded, not a JSON round trip (dates are whole seconds, a u64 past
`i64::MAX` compares through f64). Refused on a score sort, the approximate text sort, and an index
whose `id` column is not fast.

- ✅ [**CH4 — The window bound is spelled twice**](docs/ROADMAP-ARCHIVE.md#ch4--the-window-bound-is-spelled-twice)
- ✅ [**CH5 — Sort type conversion, four times inline**](docs/ROADMAP-ARCHIVE.md#ch5--sort-type-conversion-four-times-inline)
- ✅ [**CH6 — The federated merge clones every hit**](docs/ROADMAP-ARCHIVE.md#ch6--the-federated-merge-clones-every-hit)
- ✅ [**CH7 — The string-fast collector repeats the macro's body**](docs/ROADMAP-ARCHIVE.md#ch7--the-string-fast-collector-repeats-the-macros-body)
- ✅ [**CH8 — The single-write path clones the whole schema and document**](docs/ROADMAP-ARCHIVE.md#ch8--the-single-write-path-clones-the-whole-schema-and-document)
- ✅ [**CH9 — Bulk validation clones the batch, and Tantivy docs are built inside the transaction**](docs/ROADMAP-ARCHIVE.md#ch9--bulk-validation-clones-the-batch-and-tantivy-docs-are-built-inside-the-transaction)
- ✅ [**CH10 — `engine_write` and `orch_write` are near-duplicates**](docs/ROADMAP-ARCHIVE.md#ch10--engine_write-and-orch_write-are-near-duplicates)
- ✅ [**CH11 — Routing-key derivation is written four times, with two algorithms**](docs/ROADMAP-ARCHIVE.md#ch11--routing-key-derivation-is-written-four-times-with-two-algorithms)
- ✅ [**CH12 — Write-path serialization and round-trip waste**](docs/ROADMAP-ARCHIVE.md#ch12--write-path-serialization-and-round-trip-waste)

### CH13 — `chrono` replaced

📋 **Planned** 2026-11-30, for 0.4.x. `chrono` is unmaintained (RUSTSEC-2026-0543, 2026-09-14):
no vulnerability is reported and there is no fixed upgrade, so `cargo deny` carries a dated
exception (review-by 2027-03-31) until it is replaced. It is a direct dependency of `storage` and
`server`, and nothing else in the tree pulls it in.

**Where it is used.** `storage/src/schema.rs` reads a date field's value — RFC 3339, naive date
and date-time forms, `Datelike` for the parts — and is most of it; `query.rs` and `metrics.rs`
write a date as RFC 3339 in UTC (`SecondsFormat::Secs`); `server/src/audit.rs` and `logging.rs`
stamp records with `Utc::now()`; MCP session and transport code, cluster state, tenants and a
few call sites in the node carry timestamps.

**The change.** `jiff` or `time` in its place, chosen by how each parses and prints the forms
`schema.rs` accepts today; the choice and the reason recorded here. No change in behaviour: the
same values are accepted and refused, a date indexes to the same seconds, and a date is written
back with the same spelling.

**Tests.** Every date form a field accepts today, with and without an offset, and the forms it
refuses, parsed to the same instant before and after; date-range queries and the date sort
answering the same hits on an index written by the previous build; the audit and log timestamp
format unchanged.

### CH14 — tantivy 0.27

📋 **Planned** 2026-12-23, for 0.4.x, after 0.4.0 is released. 0.27.0 is out; CameoDB is on 0.26.2.

**What it brings.** Range bounds with a fraction on an integer column answered correctly, faster
intersections, and a query parser that no longer hangs on some nested queries. Nothing here waits
on the last: every shape the reports name, nested up to 64 deep, was answered by a node on 0.26.2
in under 1 ms.

**What it risks.** The stemmers come from another crate (`frostem` for `rust-stemmers`). A word
stemmed differently is a term an existing index does not hold, so a query for it would find nothing
in documents written before. The upgrade is taken only when the stems are the same; if some differ,
either the old stemmer stays or those languages need a reindex note, decided then. The API changes
too (`set_fast` among others).

**Tests.** Every stemming analyzer over a word list per language, the same stems before and after;
an index written by the previous build opened, searched, written to and merged; the range cases on
integer columns; the full gate, and the search benchmark against the previous build.

### CH15 — redb 5

📋 **Planned** 2026-12-23, for 0.4.x, after CH14 and once 5.0.2 is out. CameoDB is on 4.6.0; 5.0.1 is
the newest release.

**What it brings.** Both reasons to take it are in 5.0.2, not yet released: uncached reads are no
longer several times slower after a commit, as in every version since 4.2, and a file is repaired
after a crash up to twice as fast, by its changelog.

**What it risks.** The API changes. The encoding of `Option` types changes as well, which no CameoDB
table uses.

**Tests.** Data written by the previous build opened after a clean stop and after a kill, with every
document; whether the previous build still opens a file the new one has written, which decides what
the upgrade note says; the damaged-file tests of
[OB32](docs/ROADMAP-ARCHIVE.md#ob32--a-damaged-index-file-stops-the-recovery-of-its-neighbours), since where redb
panics on a damaged page may move; the full gate, and the write benchmark, with flushes per second
beside it.

---

## H. Observed

Defects found outside a phase's own work. An entry keeps its evidence here even once it is
scoped — OB1 was Phase 18's first item and OB2 is what J1 fixes — because the observation and
the plan answer different questions, and splitting one across two places loses the reason it was
opened.

- ✅ [**OB1 — `fast: false` is not honoured on a numeric field**](docs/ROADMAP-ARCHIVE.md#ob1--fast-false-is-not-honoured-on-a-numeric-field)
- ✅ [**OB2 — A `facet` field cannot be written to**](docs/ROADMAP-ARCHIVE.md#ob2--a-facet-field-cannot-be-written-to)
- ✅ [**OB3 — A single write or delete can land on the wrong shard**](docs/ROADMAP-ARCHIVE.md#ob3--a-single-write-or-delete-can-land-on-the-wrong-shard)
- ✅ [**OB4 — The single-write path stages Tantivy before redb commits**](docs/ROADMAP-ARCHIVE.md#ob4--the-single-write-path-stages-tantivy-before-redb-commits)
- ✅ [**OB5 — One batch can index the same id twice**](docs/ROADMAP-ARCHIVE.md#ob5--one-batch-can-index-the-same-id-twice)
- ✅ [**OB6 — Evolving an already-indexed field's type silently unindexes its values**](docs/ROADMAP-ARCHIVE.md#ob6--evolving-an-already-indexed-fields-type-silently-unindexes-its-values)
- ✅ [**OB7 — The validator and the writer disagree about floats in integer fields**](docs/ROADMAP-ARCHIVE.md#ob7--the-validator-and-the-writer-disagree-about-floats-in-integer-fields)
- ✅ [**OB8 — A paged search loses its page on the streaming fan-out**](docs/ROADMAP-ARCHIVE.md#ob8--a-paged-search-loses-its-page-on-the-streaming-fan-out)
- ✅ [**OB9 — A bulk delete drops a peer's per-id errors**](docs/ROADMAP-ARCHIVE.md#ob9--a-bulk-delete-drops-a-peers-per-id-errors)
- ✅ [**OB10 — The record limit meant different things depending on how the wire split the line**](docs/ROADMAP-ARCHIVE.md#ob10--the-record-limit-meant-different-things-depending-on-how-the-wire-split-the-line)
- ✅ [**OB11 — Reasons and totals that went missing on the way out**](docs/ROADMAP-ARCHIVE.md#ob11--reasons-and-totals-that-went-missing-on-the-way-out)

### OB12 — The schema gate deadlocked a fan-out against itself

✅ **Done** 2026-09-02, found verifying the 0.3.3 perf work on the compose cluster rather than by
reading anything. **The most serious defect of this cycle**, and it was in unreleased code:
[c6da72a](#the-order-of-work)'s gate, which had been verified on a path that happened not to fan
out.

The gate runs inside `NodeOrchestrator`'s message handler. A bulk write holds that mailbox for its
whole duration — which is [CH12](docs/ROADMAP-ARCHIVE.md#ch12--write-path-serialization-and-round-trip-waste)'s fourth
bullet, filed as an efficiency note — and from inside it the node both forwards shares to its
peers *and* asks those peers for a schema, through the one `RemoteActorRef<NodeOrchestrator>`
mailbox now running the forwarded writes, each of which was asking back.
`ConnectionChannel::{Operations, Replication}` both resolve to that single actor, so there is no
lane a metadata read can take instead.

| Measured on the 3-node compose cluster, `green 3/3` | before | after |
|---|---|---|
| 46 documents, new index, spread across shards | **15 written, 31 refused, 5.02s** | 46 written, 0 refused, 1.72s |
| the same 46 under one `routing_key` (no fan-out) | 46 written, 0.03s | 46 written, 0.13s |
| 46 sequential single writes | 46 ok, 0.15s | 46 ok, 0.68s |
| retrying the failed batch | 18 of 46, then 18 again | n/a |

How many survived was decided by which forwards won the race — 14 to 20 of 46 over six runs —
and every run paid the full five seconds.

Exactly one `PEER_SCHEMA_LOOKUP_TIMEOUT` window, and the refusal came from the *receiving* node's
own handler: `Refusing to sample a schema … reason=node 8da172e0 timed out; node 6fa6557d timed
out`, 5.028s after that same node logged `Attempting remote call` to the first of them.

**A forwarded write now carries what it was validated against**, so the receiver neither asks nor
samples — `ClientOp::{Write, BulkWrite}::carried_schema`, defaulted so a share from an older peer
reads as "nothing carried" and takes the lookup as before. This is what the gate was arguing for:
one schema decision per index, not one per node.

**What travels is one bit, and no schema.** Three cuts, and only the third is right. The first
sent the whole `IndexSchema` on every forward: 602 bytes for three fields, 3,478 for twenty,
against a 49-byte document. The second sent a 61-byte stamp, which is nothing on a batch and more
than the payload on a single write. Neither needed to be sent, because the question was wrong: a
forwarded write is a *share of a decision another node already made*, so the receiver only needs
to know that inventing one is not its job — and can then **ask**. `ClientOp::Write` already
carried `forwarded` for OB3's hop limit, so a single write costs nothing extra; `BulkWrite` gained
it.

The receiver *answers* rather than asking, which is what keeps the deadlock closed: it cannot
canvass peers from inside a write without waiting on the mailbox those peers are using to run the
writes this fan-out just sent them. Recognised by verdict — a new `RemoteVerdict::SchemaRequired`
— rather than by reading the message text, which is what a0cf3da's classification work exists to
avoid.

The sender-side alternative was a cache of "peer P already has index I". Cheaper still, and
rejected: it is an assumption about another node's disk, which is what ADR 005's "a peer's own
report is the truth" rules out. Asking costs one round trip per node per index and cannot be
stale.

Three invariants hold it up:

- **A node that already holds a schema ignores a body it is handed**, because the adopt path is
  only reached when it holds none. So a stale carried schema cannot overwrite a current one.
- **An empty schema is never sent** (`schema_to_carry`). The receiver adopts what it is given and
  then treats the index as already existing, so every field of the arriving document would be
  recorded unsearchable rather than typed.
- **A forwarded share is never sampled.** `infer_type_from_value` reads a subset holding no
  negative values differently from the whole batch, so two nodes sampling their own shares can
  build two different tantivy indexes from one request, with no bug anywhere. One decision per
  index, made where the batch was whole.

Divergence detection is *not* on this path, deliberately. The stamp would have bought it, and the
price was 61 bytes on every forward to notice something that only shows on a node currently being
written to. Once step 5 lands it is free and better: every node compares its own thumbprint against
the cluster-agreed one, at boot and on reconcile, for no wire bytes at all.

Verified: identical `version` and `thumbprint` on all three nodes; a content query finds all 46
and a sorted page returns `[46,45,44,43,42]`, so adoption kept the fields searchable and the fast
column intact; a declaration on one node is still adopted verbatim by the other two with `n`
still `u64`; the degraded arm still answers `503` on a new index, now in 0.01s rather than after
a five-second wait, and the retry once whole writes all of it.

**The class is still open.** This closes the write path by removing the question, not by making
the answer cheap: any *other* peer metadata read issued while that peer is inside a write still
queues behind it — `FindSchemaInCluster` behind a `DELETE` is the reachable one. Taking metadata
reads off the orchestrator mailbox is the general fix, and it is not done.

- ✅ [**OB13 — The health endpoint fails under overload, but not for the reason it looked like**](docs/ROADMAP-ARCHIVE.md#ob13--the-health-endpoint-fails-under-overload-but-not-for-the-reason-it-looked-like)

---

### OB14 — A timed-out request never leaves the worker pool, and the node degrades until it is restarted

✅ **Found and fixed 2026-09-25**, by the first [M6](docs/ROADMAP-ARCHIVE.md#m6--close-and-re-measure-the-bulk-lane) arm, on the
M5 Pro against `f4a20a3`, release build, harness co-located. This is the run F8's re-measurement
was owed, and it did not get as far as an open-loop arm: the closed-loop capacity probe wedged the
node.

**The shape, in one line.** Every request the server answers `408` leaves one slot permanently
occupied in the worker pool's accounting; the slots never come back; reads stay healthy the whole
time; writes stop node-wide long before the counter reaches capacity; and the process will not
shut down on `SIGTERM`.

**Measured, three arms on one node** — 4 shards, `search_threads = 2`,
`max_concurrent_requests = 3000`, `request_timeout_secs = 1`, `wal_sync = true`, the F8 protocol:

| arm | load | goodput | `408` | pool gap after, at rest |
|---|---|---|---|---|
| A | bulk, batch 100, concurrency 1, 10s | 54 ok/s, 5,447 docs/s | 0 | **0** |
| B | bulk, batch 500, concurrency 8, 10s | 19 ok/s, 9,727 docs/s | **16** | **16** |
| probe | bulk, batch 500, concurrency 4, 200k seeded, 20s | 11 ok/s, 5,587 docs/s | **44** | **44** |

"Pool gap" is `dispatch.round_robin_sends` minus the sum of per-worker `jobs_completed` on
`/_admin/workers`, read at rest with no client connected. **It equals the `408` count exactly, in
every arm, and it never decreases.** Arm A is the control: no timeouts, gap 0, `sent == completed`.
`abandoned` and `refused_at_admission` stayed `0` throughout — no gate refused any of this.

**It is not an observability wart.** The same event that leaks the per-worker `in_flight` gauge
also skips `job_left_pool()`, and that decrements `outstanding` — the pool-wide counter
[`QueueLoad`](docs/ROADMAP-ARCHIVE.md#f8--the-overload-gates-do-not-cover-the-bulk-write-path) predicts against and the
one `/_cluster/health` publishes as `queue_depth`. A node that has answered *n* timeouts believes
it has *n* requests in flight forever, and both the front door and the dequeue check are reading
that number.

**The degradation is ordered, and the order is the surprising part.**

- **Reads never stop.** With 19 slots gone, `POST /api/armA/search` answered `200` in **4.8ms**
  with all four shards responding, `/_indexes` in 1.7ms, `/_admin/workers` in 0.5ms.
- **Writes stop node-wide well before the pool is full.** At the same 19, every write answered
  `408` after a full second — to the hammered index, and to a brand-new index name. The gap did
  *not* rise when those writes failed, so they are blocking *before* worker dispatch rather than
  being dispatched and stuck; the schema-defer path onto the actor is the suspect and this is the
  part that is inferred rather than measured.
- **At a gap of 64 — 8 workers × 8 in-flight — everything worker-eligible dies.** `GetIdentity`
  and `ListIndexes` both failed (`health actor budget exhausted or error`), and health degraded to
  `status: red` with `active_shards: 0` and `total_indexes: 0` while `/_admin/workers` still
  reported all four shards `serving: true`. The shards were fine; health could not get an answer.
  That the body degrades to fallbacks instead of hanging is [F8](docs/ROADMAP-ARCHIVE.md#f8--the-overload-gates-do-not-cover-the-bulk-write-path)
  item 2 working as designed — on a node whose real state it can no longer see.
- **`SIGTERM` does not stop the process.** The worker loop's drain reacquires the full semaphore
  width before returning, and the stuck tasks never give their permits back. The port closed, the
  process stayed, and `SIGKILL` was required. A node in this state cannot be restarted by an
  orchestrator that waits for a graceful stop.

**No panic anywhere** in 34,452 lines of debug log, and **CPU at 0.0%** while wedged — the tasks
are parked, not spinning, which is why nothing in the process noticed.

**Where the decrement lives.** `orchestrator_worker_loop` increments `in_flight` before
`tokio::spawn`, and the spawned task calls `record_service`, `job_left_pool`,
`in_flight.fetch_sub`, `jobs_completed.fetch_add` and `drop(permit)` after `run_op` returns. A
task that never reaches that tail leaks all of it together, which matches the 1:1 count. The
comment above the F7 check states the intent — *everything past this point is uncancellable* — and
the measurement says that either the task is cancelled after all, or `run_op` parks forever. Which
of the two, and where, is the open question; it is a source question rather than a harness one and
should be answered before anything is changed.

**Why this outranks the rest of the 0.3.5 list.** The trigger is a server-side timeout, which on an
internet-exposed multi-tenant node is routine traffic rather than an attack — one slow tenant's
timeouts degrade every other tenant on the process, and the only recovery is a hard restart. The
1s timeout used here makes it fast to reproduce; a 60s production timeout makes it slower, not
absent. [M4](docs/ROADMAP-ARCHIVE.md#m4--per-key-resource-quotas) and [M5](docs/ROADMAP-ARCHIVE.md#m5--per-index-capability-subtraction) bound
what a tenant may *ask for* and neither touches this.

**Narrowed 2026-09-25, same session.** Four further arms, and three things are now settled.

*The tasks park; they do not panic.* At 240 timeouts the per-worker `in_flight` gauge pins at
**64 — exactly `8 workers × 8`, the full width** — and stays there while `round_robin_sends`
keeps climbing and `jobs_completed` is frozen. New work is dispatched and never runs, so the
semaphore permits are still held. A panic would have run `permit`'s destructor and freed the
pool; there are **zero panics in any of the four node logs**, and CPU sits at 0.0%. The tasks are
alive and parked on a waker that never fires.

*The gap and the gauge measure different things once the pool is full.* `in_flight` is capped by
the width, so at 240 timeouts the other 176 are jobs sitting in per-worker channels that will
never be dequeued. Below the width the two agree, which is why the first three arms read equal.

*F7's dequeue check is unreachable exactly when it is needed.* `abandoned` stayed **0** through
every arm, including one where jobs waited many seconds against a 1s budget. The loop takes its
permit **before** `rx.recv()`, so once the width is held by parked tasks no worker ever reaches
the deadline comparison that exists to shed stale work. The protection is upstream of the thing
that breaks it.

*Still open: the await itself.* Every runtime thread is idle, and the four `writer-shard-*`
threads are parked on their own command channel rather than inside a write — so the parked tasks
are not blocked behind the writers. Thread sampling cannot see a parked future, and the release
binary carries no symbols, so naming the await needs instrumentation rather than another arm.

**Root cause: `should_commit_writer` deadlocks the shard writer thread against itself.**
Named by symbolising a sample of the wedged process — which needed an unstripped build, because
`[profile.release]` sets `strip = true` and `debug = false`, so every earlier sample resolved to
raw offsets. The stack is unambiguous:

```
spawn_writer_thread (shard.rs)
 → HybridStore::apply_batch_and_maybe_commit
   → HybridStore::maybe_commit_writer        (should_commit_writer, inlined)
     → DashMap<String, BudgetCacheEntry>::insert
       → dashmap RawRwLock::lock_exclusive_slow → pthread_cond_wait, forever
```

The budget read was written as a `match` over `DashMap::get`:

```rust
let budget = match self.budget_cache.get(index) {          // Ref = read guard on the shard
    Some(entry) if !entry.value().is_stale() => entry.value().budget,
    _ => { ...; self.budget_cache.insert(...); b }         // write lock on the SAME shard
};
```

A match scrutinee's temporary lives to the end of the match, so the `_` arm asks the shard for
its write lock while this thread still holds the shard's read lock. dashmap's `RwLock` is not
reentrant — the writer waits for a reader that is itself, on the one thread that serves every
write for that shard.

**Why it survived review, a release, and every test.** Two conditions have to coincide. The arm
is only reachable when the entry is **stale**, and `BUDGET_CACHE_TTL` is **30 seconds** — so an
index younger than that always takes the fresh arm, which is every unit test and every short
bench run. And the entry has to be **present**: a missing one makes `get` return `None`, which
holds no guard, so the insert goes through. *Present-but-stale* is the only state that hangs, and
it is the state every index older than thirty seconds is in. `get_or_create_index` inserts the
entry when the writer opens, so the clock starts there. That is why arm A (10s on a fresh index)
was clean and everything past the half-minute mark wedged.

**The fix** reads the entry through `and_then`, which consumes the `Ref` and drops it before the
decision is made, so the write lock is taken on an unlocked shard. Four lines, and the comment
records the rule rather than the symptom.

**Pinned by `a_stale_budget_entry_does_not_deadlock_the_writer`**, which ages an entry past the
TTL in place and calls `should_commit_writer` on another thread against a deadline — because the
regression is a hang, and an assertion on a return value cannot fail if the call never returns.
It fails on the old code with `Timeout` after 10s and passes on the new.

**Verified end to end.** The arm pair that wedged the node now runs clean, and faster:

| | before | after |
|---|---|---|
| arm 1 | 50 ok/s | 52 ok/s, **26,049 docs/s** |
| arm 2 | 36 ok/s, **32 × 408, gap 32** | 53 ok/s, **26,419 docs/s, 0 × 408, gap 0** |

Four further 15s arms back to back, well past the TTL and on an index grown past a million
documents: **gap 0 and `green` on every one**, 16,959–25,885 docs/s as merges come and go, zero
timeouts. `SIGTERM` stops the node cleanly again. `cargo test -p storage -p server` is green — 36
suites, no failures.

**What this fix does not cover, and why that mattered.** Three weaknesses the run exposed stand on
their own merits, because a node should survive a stuck operation rather than depend on there
never being one: the pool's accounting was not RAII, F7's dequeue check was unreachable once the
width was held, and nothing bounded a worker task. This deadlock was one way to reach all three;
it was not the only one. **All three were closed the same day** — see
[M6](docs/ROADMAP-ARCHIVE.md#m6--close-and-re-measure-the-bulk-lane) for the mechanisms, the two tests that fail against
the code they pin, and the overload run where goodput degrades to 89 ok/s instead of collapsing to
zero while health answers in 1.4ms.

**Reproduction, from a wiped volume**: start a node with the config above; run
`cameodb-bench --mode bulk --batch-size 100 --concurrency 1 --duration 10 --seed-docs 5000
--keep-index` and read the gap on `/_admin/workers` (0); run the same with
`--batch-size 500 --concurrency 8 --seed-docs 0` and read it again. It equals the `408` count and
stays there.

---

- ✅ [**OB15 — Every refused request was an `ERROR` line, and under write overload the logging cost half the goodput**](docs/ROADMAP-ARCHIVE.md#ob15--every-refused-request-was-an-error-line-and-under-write-overload-the-logging-cost-half-the-goodput)
- ✅ [**OB16 — Closing an index from another thread lost the writes in flight on it**](docs/ROADMAP-ARCHIVE.md#ob16--closing-an-index-from-another-thread-lost-the-writes-in-flight-on-it)
- ✅ [**OB17 — A schema edit and an evolving write overwrote each other**](docs/ROADMAP-ARCHIVE.md#ob17--a-schema-edit-and-an-evolving-write-overwrote-each-other)
- ✅ [**OB18 — A streaming search ran outside the concurrency limit, and waited forever on a stalled client**](docs/ROADMAP-ARCHIVE.md#ob18--a-streaming-search-ran-outside-the-concurrency-limit-and-waited-forever-on-a-stalled-client)
- ✅ [**OB19 — Two clustered deadlocks through the coordinator's mailbox**](docs/ROADMAP-ARCHIVE.md#ob19--two-clustered-deadlocks-through-the-coordinators-mailbox)
- ✅ [**OB20 — A fresh cluster can keep a partial ring, and nothing repairs it**](docs/ROADMAP-ARCHIVE.md#ob20--a-fresh-cluster-can-keep-a-partial-ring-and-nothing-repairs-it)
- ✅ [**OB21 — A peer that stops answering: detected, refused at once, and bounded while it lasts**](docs/ROADMAP-ARCHIVE.md#ob21--a-peer-that-stops-answering-detected-refused-at-once-and-bounded-while-it-lasts)
- ✅ [**OB22 — An orchestrator waited on peers while holding its mailbox**](docs/ROADMAP-ARCHIVE.md#ob22--an-orchestrator-waited-on-peers-while-holding-its-mailbox)
- ✅ [**OB23 — Recreating an index after dropping its schema lost most of what was written**](docs/ROADMAP-ARCHIVE.md#ob23--recreating-an-index-after-dropping-its-schema-lost-most-of-what-was-written)
- ✅ [**OB24 — `a AND NOT b` and `a OR NOT b` parsed cleanly and answered wrongly**](docs/ROADMAP-ARCHIVE.md#ob24--a-and-not-b-and-a-or-not-b-parsed-cleanly-and-answered-wrongly)
- ✅ [**OB25 — A search during a restart answered short without saying so**](docs/ROADMAP-ARCHIVE.md#ob25--a-search-during-a-restart-answered-short-without-saying-so)
- ✅ [**OB26 — A restarted node waits on every expected peer before it leaves bootstrap**](docs/ROADMAP-ARCHIVE.md#ob26--a-restarted-node-waits-on-every-expected-peer-before-it-leaves-bootstrap)

### OB27 — A replaced node never leaves the cluster

**Changed 2026-11-09 by [V1](docs/ROADMAP-ARCHIVE.md#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data) and [OB26](docs/ROADMAP-ARCHIVE.md#ob26--a-restarted-node-waits-on-every-expected-peer-before-it-leaves-bootstrap):** the replacement node is refused while the cluster
holds an index, and stops, so the third bullet below no longer happens and the first's
"stays in bootstrap" is gone with bootstrap. The old identity still stays on every ring with
its key ranges, and health still counts it: `forget` is still needed to rebuild a node's disk.

📋 **Planned.** Found 2026-10-18 while reproducing OB26, at `7696b4a`. node3 of three was stopped, its
data directory emptied, and started again on the same address: a new node identity, and the old
one never returns. From then on, permanently:

- **Every node's ring keeps the old identity's shards** — `cluster_total_shards` 16 for 12 real
  shards — and `total_nodes` reads 4, so health stays yellow and every node restarted afterwards stays
  in bootstrap ([OB26](docs/ROADMAP-ARCHIVE.md#ob26--a-restarted-node-waits-on-every-expected-peer-before-it-leaves-bootstrap)).
- **The old shards keep their key ranges.** A write whose id hashes there gets
  `500 Write operation cannot be broadcast - routing failed` (9 of 50 ids) — unavailable, and a 500
  where every other unreachable-owner path answers 503.
- **The new node cannot learn an existing index's schema.** The canvass counts the old identity as
  a node that must answer, so it refuses: `503 cannot establish the cluster schema for 'splitidx':
  only 3 of 4 cluster nodes are connected` (10 of 50 ids). Every write landing on the new node's
  shards fails.

The cause is one rule applied in three places — bootstrap, the schema canvass, health: *every node
ever seen must be connected*. `expected_nodes` grows from the snapshot, the configuration and every
shard map, and nothing removes an entry; there is no admin operation that forgets a node. Rebuilding
one node's disk therefore breaks the cluster until its metadata is edited by hand.

**Change:**
1. ✅ **The 500 becomes a 503** naming the unreachable owner, as for a lost peer — done 2026-11-02
   (`888cb27`): an owner with no known address routes as `Unavailable`, and a keyed write that
   still reaches a broadcast is `PeerUnreachable`.
2. **`POST /_admin/cluster/nodes/{node_id}/forget`** (and the CLI) — built on
   [V7](#v7--compare-and-set-on-one-key-and-the-voter-list)'s compare-and-set on the voter list, with a tombstone (2026-11-08): refused while the node is
   connected; removes it from `expected_nodes` and its shards from the map, persists, and
   propagates. Propagation is the hard part: a merge prunes only the *sender's* shards, so any other
   node's push or pull would bring the forgotten shards back within 10 s. It needs
   [O3](#o3--shard-maps-merge-on-a-version-not-on-recency)'s per-owner epochs plus a tombstone — an
   owner entry with a final epoch and no shards, which no older entry can overwrite.
3. **Decide what a node rebuilt on the same address means.** Either the operator forgets the old
   identity (2), or a node may keep its identity file across a rebuilt data directory. Documented in
   DEPLOYMENT either way. The data that lived on the old shards is gone in both — replication is
   [D2](#d2--replication).

- ✅ [**OB28 — Two range shapes were dropped without a word or failed the search**](docs/ROADMAP-ARCHIVE.md#ob28--two-range-shapes-were-dropped-without-a-word-or-failed-the-search)
- ✅ [**OB29 — What verifying OB28 over MCP found**](docs/ROADMAP-ARCHIVE.md#ob29--what-verifying-ob28-over-mcp-found)
- ✅ [**OB30 — Two processes can open one data directory**](docs/ROADMAP-ARCHIVE.md#ob30--two-processes-can-open-one-data-directory)
- ✅ [**OB31 — A damaged `metadata.redb` panics the node**](docs/ROADMAP-ARCHIVE.md#ob31--a-damaged-metadataredb-panics-the-node)
- ✅ [**OB32 — A damaged index file stops the recovery of its neighbours**](docs/ROADMAP-ARCHIVE.md#ob32--a-damaged-index-file-stops-the-recovery-of-its-neighbours)
- ✅ [**OB33 — A batch stored in part answered as one stored whole**](docs/ROADMAP-ARCHIVE.md#ob33--a-batch-stored-in-part-answered-as-one-stored-whole)
- ✅ [**OB34 — A cluster search did not count the shards it missed**](docs/ROADMAP-ARCHIVE.md#ob34--a-cluster-search-did-not-count-the-shards-it-missed)
- ✅ [**F9 — Commit on a clock, not a count**](docs/ROADMAP-ARCHIVE.md#f9--commit-on-a-clock-not-a-count)

---

## J. Phase 18 — Field types: Facet and JSON ✅ Done

J1, and J2 and J3 built as P5, are done; see
[J. Phase 18 — Field types: Facet and JSON](docs/ROADMAP-ARCHIVE.md#j-phase-18--field-types-facet-and-json--done).

---

## N. Pre-0.3.6 whole-code review ◐ Partial

Reviewed 2026-10-07, at `ae98807`, on the question *what is interconnected, and what in it is
not idiomatic Rust or not a coordinated design*. Five read-only passes ran in parallel — `storage`;
the server's `node/`; the coordinator, swarm, `main.rs` and config; the request-facing layers
(`http_server/`, `auth`, `authz`, `audit`, `posture`, `ratelimit`); and `client`, `mcp` and
`bench` — and the claims that would change behaviour were then re-read by hand. Where an item
says **checked**, the code was read and the described path exists as written; where it says
**reported**, it rests on a pass's reading alone and is to be confirmed before it is fixed. Nothing
was built or run for this review.

**The standard it was measured against, set 2026-10-05:** operations that are *coordinated and
correlated* — one function per thing the system does, each with a reason to exist — and not code
added to carry one scenario (a special-case branch, a side channel, a near-copy of a helper, a
flag threaded through for one caller).

**What the review found, in one paragraph.** Ten defects (seven checked by hand, three
reported), the worst in behaviour that shipped (a security gap, a schema that depends on write batching, a first-boot memory budget),
and one pattern behind most of the rest: *one operation written two or more times, the copies
having drifted*. The single and batch write paths, bulk write and bulk delete, the actor's and
the engine's `orch_*`/`engine_*` pairs, five ways to sync the shard map, four ways to reach a
peer, a REPL that re-parses the CLI grammar — each pair is where a defect sits (N2, N3, N6, N8
are all drift between copies). What is sound: no `unwrap` or `expect` that a request or the
network can reach, no lock held across an `.await`, key handling (constant-time compare,
zeroized keys, only key ids logged), `storage::count_drops` as the one primitive under drops,
the sweep and the reconcile, and a `cluster` and `mcp` crate that are cleanly layered.

**How the crates connect.** `server` depends on `storage`, on `client` (for the CLI) and on `mcp`
(behind the `McpBackend` and `McpAuthz` traits); `client` depends on `storage` for its schema
types and date rules; `bench` on `client` alone; `mcp` on no workspace crate. Inside the server,
`node` and `cluster_coordinator` hold each other's `ActorRef`s, and `schema_change.rs`, which
lives in the coordinator, mostly calls node code while the node owns the coordinator's
`SchemaReconciler`. Every HTTP route runs one stack — trace, panic catch, CORS, authz and audit,
timeout, concurrency, body limits, handler — and then reaches the backend three ways: the
router's `ClientOp`, the `admin_*` methods, or the coordinator directly (the catalogue routes).
No crate holds the wire types: the server writes its answers as `JsonValue`, and the router, the
handlers, the client and `bench` read them back by key name.

**The order, agreed here for the release and after it:**

1. **Before the 0.3.6 cut — N1–N10**, the defects, one commit each (N9 and N10 may share one).
   Done, with N10a, 2026-10-07/08.
2. **After the cut, in this order — N11, N12, N13, N14, N15, N16; N17 as each file is next touched.** N12 and N11 first because they
   delete code and remove the copies N2–N8 grew in; N16 last, because the engine as single owner
   removes most of what the split would otherwise move.

- ✅ [**N1 — `HEAD` requests skip authorization**](docs/ROADMAP-ARCHIVE.md#n1--head-requests-skip-authorization)
- ✅ [**N2 — A batched write never learns a new field**](docs/ROADMAP-ARCHIVE.md#n2--a-batched-write-never-learns-a-new-field)
- ✅ [**N3 — A peer's 400 during a schema change is answered as a 503**](docs/ROADMAP-ARCHIVE.md#n3--a-peers-400-during-a-schema-change-is-answered-as-a-503)
- ✅ [**N4 — Node identity is loaded twice, and a broken file is silently replaced**](docs/ROADMAP-ARCHIVE.md#n4--node-identity-is-loaded-twice-and-a-broken-file-is-silently-replaced)
- ✅ [**N5 — The query rewrites find a field name by substring**](docs/ROADMAP-ARCHIVE.md#n5--the-query-rewrites-find-a-field-name-by-substring)
- ✅ [**N6 — Three client errors that lose or mislabel data**](docs/ROADMAP-ARCHIVE.md#n6--three-client-errors-that-lose-or-mislabel-data)
- ✅ [**N7 — The first shard's memory budget is the whole node's**](docs/ROADMAP-ARCHIVE.md#n7--the-first-shards-memory-budget-is-the-whole-nodes)
- ✅ [**N8 — A streaming search broadcast returns local hits only**](docs/ROADMAP-ARCHIVE.md#n8--a-streaming-search-broadcast-returns-local-hits-only)
- ✅ [**N9 — Storage `shutdown` is a fourth commit path, with the race fixed elsewhere**](docs/ROADMAP-ARCHIVE.md#n9--storage-shutdown-is-a-fourth-commit-path-with-the-race-fixed-elsewhere)
- ✅ [**N10 — Storage errors are flattened, and lose their HTTP status**](docs/ROADMAP-ARCHIVE.md#n10--storage-errors-are-flattened-and-lose-their-http-status)
- ✅ [**N10a — A search of an index that does not exist answers 404**](docs/ROADMAP-ARCHIVE.md#n10a--a-search-of-an-index-that-does-not-exist-answers-404)

### N11 — One way to reach a peer

**Planned.** Peers are reached four ways, with different deadlines and different rules for a lost
peer. `Reach::ask` goes through `pool.converse` (the remote timeout, the lost-peer short circuit,
ref invalidation). `SchemaCanvass::peer_schema_for` (`orchestrator.rs:1474`) uses `get_orchestrator`
with its own 5 s timeout and skips both the lost check and the invalidation. `finish_drop_on`
(`:1557`) re-implements `Reach::ask`. `delete_index_cluster` (`coordinator.rs:1737`) uses
`get_orchestrator` with no deadline at all, plus a `RemoteActorRef::lookup` fallback. "Is the
whole cluster here" is `connected < total || any lost` in `reach_whole_cluster`
(`schema_change.rs:231`) and `connected < total` in the canvass (`orchestrator.rs:1438`). The
`SchemaRequired` resend is written in `forward_write` (`:754`) and in `forward_later` (`:5616`);
the `converse` + lookup + `remote_answer` sequence appears at five sites; and there is
`remote_answer` for a peer's failure but no `local_answer` for the local one, so the same failed
`ask` is Io/500 at `router.rs:481`, NotReady/503 at `orchestrator.rs:6775`, and something else at
`coordinator.rs:1715` and `schema_change.rs:70`.

**Change.** One `PeerReach` in `remote_peer_pool` with `ask`, `ask_all` and `require_whole_cluster`
— the deadline, the lost-peer rule and the invalidation in one place — used by the canvass, the
delete, the schema change, the sweep and the forwards, and `RemotePeerPool::ask_orchestrator(node,
&op, carry)` for the resend. `local_answer()` beside `remote_answer()`. This subsumes
`peer_addr` in the bulk fan-out, which is fetched through `GetKnownPeers` and only logged.

### N12 — Dead surface, and the comments that no longer match

**Planned; most of it done 2026-12-07.** Code that nothing reaches, and the doc comments that
moved off their items. What is left is the storage crate's test-only surface.

- **Shards.** ✅ `MicroshardActor` derived `Actor` and `RemoteActor` with six remote `Message`
  impls (`search`, `search_keys`, `fetch_docs`, `write`, `batch_write`, `get_stats`) and a local
  `ShutdownShard`, and was never spawned: shards live in a `HashMap` and are called directly
  (**deleted 2026-12-07**, the derives with them). Dead with it and gone: `RemoteError` and both
  `From` impls, `WriteReply`, `BatchWriteReply` (its `errors` always empty), `ShutdownShard`,
  `WriteRequest` with its never-read `routing_key`, "older peer" `serde(default)` and body-id
  fallback (the write lane refuses an empty id first), and `BatchWriteRequest`; also the
  one-phase `handle_search` with `SearchRequest`, `SearchReply` and `SearchHit`, which only the
  actor reached — the node searches in two phases. The shard's writes take `(index, id, doc)` and
  `(index, Vec<WalOp>)`. The `HashMap` in `handle_batch_write` had already gone.
- **Coordinator.** ✅ `RouteShard` (a deprecated stub), `TrackPushFailure`, `ResetPushFailure` and
  `push_failure_count`, `MarkBootstrapComplete`, `GetClusterSnapshot` and `ClusterSnapshot`
  (`#[allow(dead_code)]`), the empty loop in `sync_expected_nodes`, `existing_shard_ids` computed
  for one debug line, `CachedCoordinatorRef.cached_at` (**deleted 2026-11-09** with OB26, each
  confirmed to have no sender; `existing_shard_ids` went with the DHT metadata handler, and
  `CachedOrchestratorRef.cached_at` and the unused `ClusterState::is_healthy` with them). Kept:
  `decide_route`'s `operation_type`, unused today and threaded from every handler — replicated
  reads (V5, in 0.4.x) route a read and a write differently, and that is where it is decided.
- **Storage.** ✅ No callers: `commit_writer`, `apply_batch_and_maybe_commit` (one test, moved to
  `apply_batch`), `reset_operations_counter_to`, `get_index_field_names`, `IndexStats`
  (**deleted 2026-12-07**). ✅ `SchemaFields` was public only because `get_or_create_index`
  returns it and both server callers dropped the result: they call `open_index(&str) ->
  Result<()>` now (**2026-12-07**); `get_or_create_index` stays public because four of the crate's
  integration tests use it, one holding the writer it returns. ✅ `tantivy_ms` and
  `tantivy_scan_ms` were always 0 and the server summed them (**deleted 2026-12-07**): the shard
  statistics they rode in never leave the node — their one remote path was the unspawned shard
  actor's `get_stats` — so no peer reads them. Tests only, left:
  `apply_write_and_maybe_commit`, `promote_field_to_indexed`, `get_non_indexed_fields`,
  `set_routing_field`, `pending_wal_entries`, `has_open_writer`, `is_index_open`,
  `invalidate_schema_cache`, `get_by_key`, and since the shard's one-phase search went,
  `search_documents` and `search_documents_with` — the tests' and examples' way into a search.
- **Client.** ✅ `sdk.rs` `http()` handed out the client that carries the API key — the one thing
  the separate `source_http` client exists to prevent — and had no caller (**deleted
  2026-12-07**). `get_index_config` has callers in the server's tests since, and `base_url` is a
  harmless accessor on a public SDK type; both kept.
- **Comments.** ✅ Doc comments left on the wrong item, each moved to its own
  (**2026-12-07**): `WARMUP_BUDGET` on `LIVE_WRITER_ATTEMPTS` and `delete_index_data` on
  `document_count` (`store.rs`), `handle_panic` on `StreamedBody` (`routes.rs`), `worst_status`
  fused into `degrade_status` (`health.rs`), `decide_with` on a `static` (`authz.rs`),
  `read_key_hash_file` on `write_new_secret_file` (`auth.rs`), `evaluate_and_transition_state`
  on `publish_lost_peers` (`coordinator.rs`). ✅ Stale, corrected: "Stage C3 still missing"
  (`auth.rs`; per-index overrides are `index_overrides`), "O(1) via pre-computed set", the `Drop`
  that said the shards hold the read runtime's `Arc` (they hold `Handle`s), and four docs naming
  `forward_op_to_owner`, which is `forward_later`.

**Change.** Delete, shard methods taking `(index, id, doc)` and `(index, Vec<WalOp>)` directly;
move each doc comment to its item; confirm each coordinator message has no sender before it goes
(`grep` for the constructor, not the type).

### N13 — `run_change` is four functions in one

**Planned.** `run_change` is about 400 lines (`schema_change.rs:288–684`), calls `reach.release`
by hand 13 times, threads `edit: Option<&FieldEdit>` through for one caller, applies the edit
three times per round (`:414`, `:817`, `:828`), and the other caller reaches `Step::Moved` through
an `unreachable!` (`:205`). `sweep_schemas` builds a `Reach` of peers only (`:1108`), against
`Reach`'s own rule that this node comes first, and reaches `SchemaReconciler` through a
`ClientOp::ReconcileSchema` round trip to the local orchestrator that hands it back to coordinator
code. Peer schema state is read three ways: `SchemaRecords` with a thumbprint (the sweep),
`GetRawSchema` decoded to `IndexSchema` (the reconcile), and `GetRawSchema` probed as JSON for
`"state" == "dropped"` (`dropped_version`, `held_schema`, `orchestrator.rs:1289`, `:1575`).

**Change.** `prepare(reach) -> Round`, with the release on every non-apply exit in one place;
`decide_declaration` and `decide_edit` separately; `apply(round, schema) -> Step`; `run_edit`
composes prepare, `decide_edit` and apply, and `Moved` leaves `Step`. Decode drop records once
(through `records_drop`); give the sweep the `Arc<SchemaReconciler>` directly; one `schema_cluster`
module that owns the change, the reconciler and the sweep, so the coordinator and the node stop
holding each other's halves.

### N14 — Typed boundaries: the wire, the errors, the index name

**Planned.** Three places where a type is missing and a key name, a string or a copy stands in.

- **The wire.** `route_and_handle` returns `JsonValue`, and callers read `"acknowledged"`,
  `"reason"`, `"errors"`, `"items_written"`, `"total_indexes"`, `"name"` or `"index"` by key
  (`catalogue.rs`, `write.rs:287`, `health.rs:106`, `authz.rs:409`). The field description is a
  `JsonMap` built at `orchestrator.rs:3966` and read back by hand in five places (client
  `ingest.rs:1766`, `:589`, `mod.rs:393`, `shell.rs:130`, server `mcp/schema.rs:116`); the ingest
  reply is built with `json!` three times (`write.rs:528`, `:552`, `:614`) and parsed by hand at
  `ingest.rs:1850`; `SearchPayload`, `DocPayload`, the health and admin responses are defined on
  both sides, and a server-side rename already broke `admin workers` once. `mcp` keeps its own
  `SortSpec`.
- **The name.** `validate_index_name` lives in `http_server/catalogue.rs:26` and returns the
  HTTP `AppError`, which `authz.rs` imports, against the direction of dependency; storage enforces
  a second, looser rule (`store.rs:268`); the MCP tools apply neither.
- **The schema record.** `index_record_option: Option<String>` takes any string; the `id` field is
  defined three times (`schema.rs:1200`, `store.rs:1800`, `:1378`); "default", "raw" and
  "WithFreqsAndPositions" are spelled in five places.

**Change.** A serde-only module or crate without tantivy, used by `server`, `client` and `mcp`,
holding `FieldDescription`, `IngestReport`, `SearchPayload`, `DocPayload`, `IndexInfo`, `Health`,
the admin reports and `SortSpec`; the SDK returns typed reports and `search` takes a struct, not
six positional arguments. `IndexName` in storage, used by the gate, storage and MCP. A serde enum
for the record option and `FieldDef::document_key()`.

Also here, because they come from the same missing types: the router's four error body shapes
(`{error, details}`, `{error, message}`, `{error, path}`, the stream's `{status, error}`) and the
axum extractor rejections that come back as plain text, `Health` status as a `String` where an
ordered enum would replace `degrade_status` and `worst_status`, and the caller's identity carried
as two extensions (`Caller` and `Authz`) where one extractor would do.

### N15 — Per-index state, and node state, each with one owner

**Planned; the storage half done 2026-12-13.** The node, bulk, shard-map and
smaller-owner halves are left.

- ✅ **Storage — done 2026-12-13.** `HybridStore` kept 18 fields keyed by index name.
  `drop_index_caches` listed them by hand, `shutdown` cleared a different subset (it missed
  `fields_cache`, `warmed_generations`, `warmup_states` and `open_indexes`), and
  `index_init_locks`, `schema_locks` and `meta_probes` (whose probe carried the reader-reload
  lock) were never removed, so they grew with every index name ever used — and tenants choose
  index names. **Built:** `index_state.rs`, one `DashMap<String, IndexState>`, private to its
  module:
  - An entry is the index's three locks (init, schema, reload) and `Held`, everything else, as
    one value: an eviction, a drop and shutdown take `Held` out whole, and the caller drops it
    after the map's lock is released (the last reference to a writer joins its merge threads).
  - The locks are `parking_lot` mutexes taken through owned guards. An entry goes when it holds
    nothing and only the map refers to its locks: the check runs under the shard's write lock,
    and every other reference is cloned under that lock, so a lock held or waited on through a
    close is never replaced. Releasing a guard removes an entry left idle, so a name that only
    ever took a lock — a close of a name never opened, a failed open — leaves nothing.
  - No guard on the map leaves the module: each method clones out and releases. With one map
    in place of eighteen every index on a shard shares the shard locks, so holding one across a
    call is the OB14 shape on a wider scale. A first reader open now runs outside the map's
    lock, under the reload lock, rather than inside a map `entry`. That `entry` had also been
    what ordered an open against a drop or a close, and the workspace gate found the gap once
    (`writing_after_a_drop_types_the_index_afresh`: a post-commit warm cached the dropped
    index's reader, and the next index under the name was searched through its schema). The
    reload lock orders them now: a drop holds it until the directory is gone, a close tries it
    and skips a reader being opened as it skips a held writer, and a fresh open reads its field
    handles before releasing it.
  - The open count is a counter moved with the open mark under the entry's lock; the size
    cache is two slots in the entry, not a node-wide mutex.

  Pinned by `index_state_tests`: no entry left by a name that only took a lock, none after a
  close or a shutdown, a schema change waiting on a lock held through a close still waits, a
  drop waits for a reader being opened and takes the reader it cached, and a close skips it.
  [F13](docs/ROADMAP-ARCHIVE.md#f13--one-redb-file-per-index-in-the-indexs-directory) puts the index's own redb
  `Database` in `IndexState`.
- **Node.** The actor owns `shards` and `routing_ring` and republishes clones into the engine's
  `ArcSwap`s (`publish_engine_state`, `orchestrator.rs:4468`); the engine duplicates eight fields,
  is `Option` until `spawn_worker_pool`, and falls back to an empty peer pool while the actor's is
  `None` (`:4235`). That is the root of `orch_write`/`engine_write`, `orch_delete`/`engine_delete`,
  `orch_search`/`engine_search` (identical bodies), `orch_bulk_*`/`engine_bulk_*`, and the borrowed
  and owned `WriteCtx`, `BulkCtx` and `OwnedBulkView`. **Change:** `Arc<OrchestratorEngine>` built
  in `new()` as the single owner; the actor keeps `minting`, `mint_rivals`, `schema_changes` and
  the pool handles; its fast paths call the engine and take the slow path on `NeedsActor`.
- ✅ **The writer thread — done 2026-12-27** as [AA47](docs/ROADMAP-ARCHIVE.md#aa47--one-path-writes-to-an-index).
- **Bulk.** `apply_bulk_write` (`orchestrator.rs:94–371`) and `apply_bulk_delete` (`:372–591`) are
  one pipeline written twice — route, one-hop refusal, assignments, peers, fan-out, the accounting
  assert — and have drifted: delete refuses forwarded items *after* `GetShardAssignments`, write
  before; the refusal keys differ (`document N:` and `{id}:`); `forward_write` fails when
  `items_written` is missing, `forward_delete` defaults it to 0. **Change:** `partition_by_owner`
  and `forward_share`.
- **Shard map sync** — taken out 2026-12-25 for 0.4.0 as [AA17](docs/ROADMAP-ARCHIVE.md#aa17--one-link-per-peer-which-owes-an-exchange-until-it-is-answered) and
  [AA18](docs/ROADMAP-ARCHIVE.md#aa18--no-periodic-pull-and-no-periodic-sweep), without the versions, which stay with V8. Before that, absorbed by [V8](#v8--shards-belong-to-the-cluster-placement-on-a-version-checked-at-the-replica) (2026-11-08), on V6's quorum records. Five mechanisms, three since OB26 removed the DHT publish at bootstrap and the stability push
  (2026-11-09): `RegisterLocalShards` into `ExchangeShardsWithPeer` into a query
  and a push and a fallback push (`:806–857`, `:2261–2320`), the `PeerDiscovered` push and pull
  with a hand-rolled 5× backoff (`:1417–1510`), and the periodic `SyncShardMaps` pull (`:2379`).
  **Change:** one exchange, run on the events that change a shard map — a peer connecting
  (`PeerDiscovered`), this node's shards registered or moved, a topology change — each answered
  by one pull-and-push with the peer concerned, retried on that peer's own failure rather than
  on a clock. The four push paths and the 5× backoff fold into it, and every
  `RemoteActorRef::lookup` fallback goes (the pool is always set, `main.rs:458`). The periodic
  `SyncShardMaps` pull, added for OB20 because a partial ring had no event that repaired it, is
  replaced by the event that should have: a node that finds a connected peer's shards missing
  from its ring asks that peer, as the canvass already does for a schema. Kept, if at all, only
  as a rare safety net, not the mechanism. The architecture prefers event-triggered coordination
  to ticking pull or push tasks (2026-10-07); the 30 s schema sweep (`sweep_schemas_every`, N13)
  is held to the same rule.
- **Smaller owners.** The ring is built from shards twice by forging a `NodeIdentity`
  (`coordinator.rs:222`, `:883`, `orchestrator.rs:5001`): `ConsistentRing::insert(id, &tokens)`;
  the health rules are written three times: `ClusterState::from_counts`; the "settled" predicate
  (`!fields.is_empty() && state != Dropped`) has six copies and the "live" filter eight:
  `IndexSchema::is_settled()` and `is_live()`.

### N16 — The split of `orchestrator.rs`

**Planned**, last in the order, after N15's engine change. `orchestrator.rs` is 7,196 lines and
its `impl NodeOrchestrator` is one block of about 3,100 lines (`:3250–6385`) mixing lifecycle,
schema, catalogue and writes, under one section banner. The rule agreed for L11–L13 holds: few
files, grouped by feature and architectural meaning, no per-function fragmentation. The cut the
pass proposed, by responsibility:

| Module | Holds | ~Lines |
|---|---|---|
| `orchestrator.rs` | the struct, `Answer`, `Message<ClientOp>`, `OnActor`, `run_on_actor`, `handle_client_op`, `UpdateTopology` | 600 |
| `engine.rs` | `OrchestratorEngine`, `execute`, `engine_*`, `worker_eligible` | 550 |
| `worker_pool.rs` | outcomes, the job and slot types, the worker loop, spawn, shutdown, publish | 1,150 |
| `placement.rs` | `CoreLayout`, `ShardPlacement`, `WriterPin` | 250 |
| `write_path.rs` | `Placed`, the write and bulk contexts, forwarding, `orch_write`, `orch_delete`, `orch_bulk_*`, `forward_later` | 1,700, about 1,000 after N15 |
| `schema_cache.rs` | `SchemaCache`, `schema_from_*` | 150 |
| `canvass.rs` | carry and held helpers, `SchemaCanvass`, `find_schema_in_cluster`, the mint race | 900 |
| `schema_authority.rs` | staged validation and evolution, persist, prepare, apply, rebuild, reservations | 1,100 |
| `catalog.rs` | `describe_fields`, `schema_response`, get_config, `validate_query`, `list_indexes` | 700 |
| `lifecycle.rs` | `new`, setters, directories, hydrate, shard creation, registration, shutdown, `Drop` | 1,100 |

The same pass names the functions over 150 lines and where they split: `staged_schema_validation`
(264 lines, into `resolve_origin()` returning `SchemaOrigin { Existing, Adopted, Mint { dropped_at
} }`, then validate, then evolve — which also replaces the mutable `is_initial_creation`),
`handle_broadcast` (483, into `merge_search` and `merge_cluster_indexes`), `list_indexes` (210),
`spawn_worker_pool` (204), `search_documents` in storage (about 650, into `parse_and_report`,
`collect`, `resolve_ids`, `fetch_documents`, `post_sort`), `main()` (about 1,000, into
`build_node`, `start_cluster`, `serve`, `shutdown`), `posture::evaluate` (420, one function per
rule), `write_stream_handler` (290), `dispatch_interactive_command` and `complete_tokens` in the
client REPL (which N17 replaces).

### N17 — Smaller items, filed so they are not lost

**Planned.** None of these blocks a release; each is a place the next change will cost more than
it should, or a defect with a small reach.

- **Shutdown.** ✅ The second signal's "force" did nothing: `SHUTDOWN_IN_PROGRESS` was checked only
  inside the first `select!` (`main.rs:877–924`), so "Press Ctrl+C again to force" was false, and the
  emergency checks between phases could not fire, since the phase caps sum to 100 s under a 120 s
  limit. **Fixed 2026-11-09:** a watchdog started with the shutdown exits on a second signal or
  at 120 s, and the inline checks and `SHUTDOWN_IN_PROGRESS` are gone; verified on a node held in
  Phase 2 by an open request (exit 1, one second after the second SIGINT). ✅ The post-connect
  sweep, the periodic sweep, the shard-map timer and the exchange after `RegisterLocalShards` ran
  as plain `task::spawn` outside the `peer_tasks` cancellation token that `spawn_peer_task` exists
  for (**fixed 2026-11-09**: all four are peer tasks; the two timers start from a
  `StartPeriodicSync` message, so the coordinator owns them). Still open, **change:** leave the
  cluster before Phase 3.
- **Persistence.** ✅ `persist_snapshot` was an unordered `spawn_blocking` per call and set
  `last_persisted_generation` before success, so an older snapshot could commit after a newer one
  (**fixed 2026-11-09**: one writer task on a `watch` takes the latest in turn; a test of 200
  generations caught the old path leaving 199 on disk over 201). ✅ The shard checksum used
  `DefaultHasher`, whose output is not stable across Rust releases, and is compared across nodes,
  so a mixed-build cluster always saw a difference (**fixed 2026-11-09**: xxh3 over a fixed
  layout, pinned by a test). Still open: `GetStatus` mutates state and logs at `info!` on every
  call (`:1241`).
- **Swarm.** The event forwarder is a 160-line closure inside `InitSwarm` over an unbounded
  channel with one `ask` per event (`swarm/mod.rs:597`, `coordinator.rs:998–1160`): extract
  `forward_swarm_events`, use `tell`, bound or coalesce. The yamux and swarm config are copied in
  the PSK and non-PSK branches (`:446–492`).
- **Streaming search** ✅ logged the caller's query at `info!` (`search.rs:174`) where the plain search
  deliberately uses `debug!`, and attached no `AuditedQuery`, so with `record_query_text` on,
  streamed queries were missing from the audit trail (**fixed 2026-11-09**). Still open: the rate check, keyword parse and merge are
  copied between the two handlers. ✅ A request the limiter or quota refused (429, 403) was audited as
  `outcome: "allowed"` (`authz.rs:778`), against `Outcome`'s own doc (**fixed 2026-11-09**: the
  handler leaves an `AuditedRefusal` on the response, and the record is `denied`). `classify` runs up to three
  times per request and the same `AuditRecord` is built three times (`authz.rs:737–802`).
- **Storage.** ✅ `gather_index_stats(false)` opened readers through `get_reader` and
  `admit_open_index`, which can close and evict an index, so a plain `ListIndexes` churned the
  open-index cap (`search.rs:250`) (**fixed 2026-11-09**: `listed_document_count` reads a cached
  reader or, for a closed index, the redb data table). ✅ `searchable_fields` and `sortable_fields` opened each
  index from disk on every call (**fixed 2026-11-30**: one `built_schema(index)` from the cached
  reader, else one `meta.json` read — never the writer, whose lock a write may hold). ✅
  `derive_index_schema_from_tantivy` decided String against Text by `is_stored && !is_indexed`,
  which never matches the indexed, unstored column the builder makes, so a string field read back
  as text (**fixed 2026-11-30**: the raw tokenizer with basic postings is a string, pinned by a
  test). ✅ `parse_date_str_to_tantivy` repeated the clamp, `from_timestamp_secs` and the tuple six
  times (**fixed 2026-12-07**: every form goes through `epoch_seconds_to_tantivy`, and the two
  compact date-time forms are one branch).
- **Client.** Two complete JSON reading paths — the push chunk parsers (`ingest.rs:1178–1503`)
  and the serde reader (`:1512–1640`) — where a blocking `Read` over the response stream would
  serve both and remove about 400 lines. A compressed remote source is downloaded twice, once to
  sniff it (`:1893`) and again to open it; `detect_schema_from_source` loads a JSON document twice
  (`:2227`); ✅ format sniffing ran `from_utf8` on the 64 KiB prefix, so a cut inside a multibyte
  character skipped the JSONL check and the file was read as one JSON document (**fixed
  2026-11-09**: the cut character is left out of the sample);
  `SourceAnalysis` allows impossible states (format, `Option<data>`, `Option<delimiter>` vary
  independently, hence the `expect`s in `load_csv`). ✅ A column the existing index lacks was read by
  `parse_csv_cell`, which turned `007` into the number 7 while the profiler called it text, and the
  server then created an `i64` field (**fixed 2026-11-09**: a delimited column the index lacks
  loads as the scan typed it, `SourceAnalysis::shapes`). The REPL re-parses the CLI grammar and has
  drifted from it: no `--limit` or `--offset` on its `search`, `-e` only there, a literal `1..=16`
  against `MAX_PARALLEL`, and `split_whitespace` collapses spacing inside a quoted phrase. **Change:**
  parse the REPL line with `try_parse_from` on a clap enum that wraps `ClientCommand`, with one
  `execute(&client, cmd)` for `run_cli` and the REPL.
- **Config.** `config.rs` is cohesive in scope but 1,800 lines, and `validate_network` mixes HTTP,
  TLS, CORS and PSK in about 170: split into `config/{model,load,validate,psk}.rs`, as
  `overrides.rs` already is. ✅ The `default_search_limit` clamp in `apply_overrides` changed a bad
  value where `max_search_limit = 0` is refused (**fixed 2026-12-07**: 0 is refused by
  `validate`, naming the setting).
- **Small.** ✅ `TantivyFieldType::to_string` returned `&'static str` and shadowed `ToString`;
  ✅ `parse_exact_id_query` returned `(String, bool)` with the bool always `true`; ✅ the cluster
  crate's doc said the node UUID is v4 where production derives v5 from the `PeerId` (**all three
  fixed 2026-12-07**: `as_str`, `Display` and `Copy`; the id alone; the doc names both). Still
  open: `sort_by_key` reads a directory on every comparison (`store.rs:3911`,
  `sort_by_cached_key`); `budget - min_budget` can underflow and divide by zero when min equals max
  (`:2020`); `Retry-After` is built in three places; `spawn_worker_pool` uses `expect`; the
  `forwarded` flag threads through about a dozen functions where a `Hop` enum would say it; the
  swarm's `connected_peers` counts dials started.

**Exit criteria for the 0.3.6 cut.** N1–N10 each closed with a test that fails before the change
and passes after it (N1 by a reader key refused `HEAD /_admin/memory`; N2 by one schema from a
single write, a two-write batch and a `_bulk`; N3 by a 400 from a peer; N4 by a node that refuses
to start on a corrupt identity file; N7 by the first shard of *N* receiving the same budget as the
last); `scripts/validate/all.sh` and the 38-check cluster suite green on the cut binary; the
CHANGELOG entry for each that changes behaviour (N1, N2, N3, N4, N6, N7). N11–N17 are not 0.3.6
work, and the release is not held for them.

## O. Post-0.3.6 review — the base for the next iteration ◐ Partial

Reviewed 2026-10-08, at `73b8fd5` (the 0.3.6 tag), on the question *does the code hold the
architecture's stated invariants, and where does it pay for what it does not hold*. Read as a
database-systems pass — durability ordering, the convergence protocol, overload behaviour —
with N read first, so what is filed below is what N did not already file. `cargo clippy
--workspace --all-targets` is clean; 653 unit tests pass.

**What the review found, in one paragraph.** The components hold their contracts: the write
path's locking discipline, the checkpoint stamped inside the Tantivy commit, worker-pool
accounting released by `Drop`, the shed-before-permit check, writer-thread supervision, and
the `Answer::Later` pattern that keeps peer waits off the mailbox are all sound where read.
What the system lacks is a *convergence protocol* for cluster metadata: the shard map merges
on recency alone, with no versioning, which the periodic 10 s pull currently papers over and
Phase 15 (migration) will expose — O3 is the item the rest of the group's order exists to
serve. Two smaller items close out the operational hazards: remote asks that can wait
forever, and a `wal_sync = false` mode that can leave the search index durable ahead of the
store. The remainder is code shape, and it has the same cause N named: the system has grown
by accretion of fixes, each correct, and the incident history lives in the code comments.

**The order, agreed for the iteration:** O1–O2 first — small, and each closes an operational
hazard. O3 next: it is the prerequisite N15 does not name, because N15's event-driven
exchange only works once a stale map cannot win. N15 then runs as amended by O3. O4 after —
it touches the same wire types. O5 folds into N16 and N17 wherever those items are taken up.
O6 last, reconciling the architecture document after the code it describes has moved. It was done
2026-12-26, ahead of O3, with the documentation of 0.4.0; what O3 changes, it changes there too.

- ✅ [**O1 — A durability barrier makes `wal_sync = false` safe**](docs/ROADMAP-ARCHIVE.md#o1--a-durability-barrier-makes-wal_sync--false-safe)
- ✅ [**O2 — Every remote conversation runs under a deadline**](docs/ROADMAP-ARCHIVE.md#o2--every-remote-conversation-runs-under-a-deadline)
- ✅ [**O4 — The request budget crosses the wire**](docs/ROADMAP-ARCHIVE.md#o4--the-request-budget-crosses-the-wire)
- ✅ [**O6 — The architecture document says what the code does**](docs/ROADMAP-ARCHIVE.md#o6--the-architecture-document-says-what-the-code-does)

### O3 — Shard maps merge on a version, not on recency

**Planned — absorbed by [V8](#v8--shards-belong-to-the-cluster-placement-on-a-version-checked-at-the-replica)** (2026-11-08; the periodic pull goes before it,
with [AA18](docs/ROADMAP-ARCHIVE.md#aa18--no-periodic-pull-and-no-periodic-sweep)): the version moves from each owner's
shard set to each shard's placement, held on V6's quorum records rather than merged on push and
pull. The analysis below stands as the reason. Re-read 2026-10-18 against `7696b4a` and the OB26 runs; now the prerequisite of
[OB27](#ob27--a-replaced-node-never-leaves-the-cluster)'s `forget`, which makes it the next cluster item
rather than a Phase 15 one.

Three defects share one cause — the cluster's only notion of shard-map currency is "whatever
arrived last":

- `MergeRemoteShards` rewrites every entry it carries, including shards owned by third nodes
  (`coordinator.rs:2088–2116`); only the *sender's own* shards are pruned. Node A's stale view
  of node C overwrites node B's fresher one until the next tick flips it back. A node's shard set
  cannot change during its process's life — `RegisterLocalShards` is sent once, at startup — so
  this is live only when a set shrinks across a restart (a shard that fails to hydrate, a shard
  directory removed): third nodes re-add the missing shard on every pull, the owner removes it on
  its own, and the ring flips every 10 s. **Phase 15 makes it common** — a migrated shard is
  precisely two views of one owner disagreeing — and OB27 cannot remove a node without it.
- *Corrected 2026-10-18:* this bullet said the checksum (`:293–319`), which hashes
  `document_count` and `storage_bytes`, never matches under write load. Both fields are always 0 —
  `NodeOrchestrator::shard_metadata` is the only producer and hard-codes them — so the checksum is
  stable and the push's "identical, skip" does skip. Still three definitions of what changed: the
  checksum, the merge's routing-only test (`:2104`) and `PeerShardDiscovered`'s count test
  (`:1860`; gone 2026-11-09 with the DHT read side, OB26), and the first starts meaning something
  the day counts are filled in.
- The periodic pull that papered over the first was O(N²) full-map transfers every 10 s, and it
  bypassed the short-circuit: it sent checksum 0, so every pull was a full merge — observed
  2026-10-18, every node merging every peer's whole map each tick. **Gone 2026-12-25** with
  [AA18](docs/ROADMAP-ARCHIVE.md#aa18--no-periodic-pull-and-no-periodic-sweep): maps are exchanged on events.

**Change, one item:** each node owns a monotonic `epoch: u64` for *its own* shard set — bumped
on any change to its shards, persisted in the snapshot; the wire map becomes
`HashMap<NodeId, { epoch, shards }>`; a merge replaces an owner's entry only when
`incoming.epoch > known.epoch` (the per-endpoint version, ~100 lines). The checksum then
hashes the epoch vector — routing data only — in `xxh3` per N17, cached and invalidated on
generation change. **This amends
N15:** its "one exchange on events" is safe only once a stale map cannot win, so N15's
shard-map-sync item runs after this; and the residual anti-entropy N15 calls a "rare safety
net" becomes digest-first — exchange epoch vectors, pull only newer owners — and is done when a
peer connects, not at an interval.

### O5 — The Rust surface, folded into N16 and N17

**Planned.** Small idiomatic items, each cheap inside work already agreed:

- **Comments carry the incident archive.** `orchestrator.rs`, `shard.rs` and `store.rs` read
  as incident histories ("OB14 measured…", "the mistake M0-j already caught once"). The
  invariants they state are load-bearing; the archaeology is not — it is a third of
  `orchestrator.rs`'s 7,100 lines. With N16's split: each comment keeps the invariant
  ("the writer is held from sequence reservation until the document is added") and cites its
  measurement (`// OB14`), while the narrative moves to this file, which already holds the
  incidents. From here on the rule holds for new comments: the invariant lives in code, the
  evidence lives in ROADMAP.
- `exchange_shards_with_peer` returns `Box<dyn Error + Send + Sync>`; the server crate's rule
  is `anyhow`. Converted as part of O2's edit of the same function.
- `Ordering::SeqCst` on every counter — correct but unreasoned; `Relaxed`/`AcqRel` wherever
  nothing depends on ordering. One audit pass, not per-site.
- `apply_batch_attempt` recurses to retry a detached writer (`store.rs:3046`); a `loop` to
  `LIVE_WRITER_ATTEMPTS` reads as what it is.
- Peer identity is tracked three times — `PeerBook` in the swarm, `peer_meta` in the
  `InitSwarm` forwarder, `cluster.peer_nodes` — and reconciles by convention. One owner, in
  the coordinator, when N17 extracts `forward_swarm_events`.

### F10 — Fast-field projection: the page's fields answered from the columns

💭 **Deferred 2026-10-15, deliberately.** After the deadline and two-phase layers the
remaining cost of a large page is the redb read and the JSON parse behind each surviving
document, and for the workloads this node serves today that is a small share of the request;
the layer buys little and adds a second answer path whose values can differ from the stored
ones. Not planned, and the design below is the starting point if a workload changes that —
see **Reopen when**. The fourth layer of the search-economics work opened by the TS5 incident
(2026-10-08): a 310-value `IN` query matching 88M documents asked for one field at
`limit 10,000` and refused the endpoint new sessions for ~25 minutes, because `limit` bounded
the answer but never the work — every shard materialised `offset + limit` full documents and
the merge threw all but the page away.

Three of the layers are shipped. `a8c61f8` put the request's budget inside the walk —
`DeadlineQuery` rides the parsed query and a tripped check surfaces as a typed
`SearchDeadlineExceeded` (408 at the edge, refused whole by the gather) — and pushed the
caller's projection onto `SearchRequest.fields`, so hits leave the shard already trimmed.
`7c794eb` split the shard search into `search_keys` (parse, walk, resolve → `KeyHit`) and
`fetch_documents` (redb → reconstruct → project): a merge now orders keys and fetches only
the documents that survive its window. Measured on a 1.5M-doc 4-shard bench index,
`fetched_docs` for `limit 10,000` fell 40,000 → 10,000 and warm latency 2.5–7× — and `build`
(the JSON parse of each surviving blob) plus `fetch` (the redb reads behind it) are now most
of what is left.

**This item.** When a projection is *column-coverable* — every requested field is `id` or a
shadow name (the value is the document key itself, already in hand) or a schema field that is
`is_fast()` of an eligible type — `search_keys` reads the values in the same per-segment pass
that resolves ids and answers them on `KeyHit.doc`. `fetch_documents` is then asked only for
hits without one — zero when the projection is covered, so the fetch round trip disappears
for exactly the workload that caused the incident. A hit whose column a segment lacks falls
back to the fetch phase per id, as a doc-map miss already does; `fields: None` (the full
document) never qualifies. For a sorted search the sort field's value arrives free — the
collector already read it.

**What a fast projection is allowed to say** — the indexed view, not the stored one; the same
contract Elasticsearch's `fields`/`docvalue_fields` carries. `String` (keyword), `I64`, `U64`
and `F64` round-trip exactly for the values that index. A value that did not index (a `5.5`
under an `i64`) reads as absent rather than projected. A single-element array reads as its
scalar — the column cannot tell `["a"]` from `"a"`. Two decisions open:

- **Dates.** The column holds `DateTime`; the stored shape — RFC 3339 string, epoch seconds,
  RFC 2822 — is unrecoverable from it. Either emit epoch seconds (the shape `SortKey::Date`
  already reports, documented as the canonical rendering) or exclude `Date` in v1 and let a
  date in the field list take the redb path.
- **Text.** An analysed field's fast column holds raw strings — faithful for string-valued
  documents, not for the non-string values `add_json_value_to_doc` indexes as serialized
  JSON. Same choice: in with the contract stated, or out of v1.

**Schema posture, agreed:** `fast` stays a per-field opt-in — a recommendation schema
designers apply to the fields their use case projects, never a requirement; everything
uncovered falls back to the fetch phase unchanged, and `id` stays fast by default.
`describe_index`/`_config` should say which fields qualify, so an architect marking a field
`fast` knows what it buys.

**Where it hooks in** (as the code stands after `7c794eb`):

- `crates/storage/src/search.rs`, `search_keys`, resolve stage (the block that builds `keyed:
  Vec<KeyHit>`): the per-segment pass that already reads the `id` column — one
  `sorted_ords_to_term_cb` walk when a segment contributes ≥ 32 hits packed within 4× their
  count, a stored-document read otherwise. The projected columns are read for the same
  `DocAddress` list in the same loop; `opts.fields` is already on `SearchOptions` but `search_keys`
  ignores it today ("answered by the fetch phase").
- `crates/storage/src/lib.rs`: `KeyHit` gains `doc: Option<JsonValue>` (`#[serde(default,
  skip_serializing_if = "Option::is_none")]` — a mixed-version cluster must still read the old
  shape); `SearchTimings` should report how many hits were answered from columns, so the
  response can say which path a page took.
- `search_documents_with` (the one-shot composition) fetches only the hits whose `doc` is
  `None`; the string-sort candidate fetch inside `search_keys` already projects to one field and
  is the first place a column read could replace it.
- `crates/server/src/node/mod.rs` + `search.rs`: `SearchKeysRequest` has no `fields` today —
  the gather would pass the normalized projection (after `normalize_projection_fields`, so `id`
  is already the shadow name on a shadow index). `group_window_by_shard` builds the phase-two
  requests from the windowed `KeyHit`s and must skip those that carry a `doc`; the assembly step
  already stamps `_score` and `_sort_key` and applies `apply_field_projection`, so a column doc
  goes through the same last step as a fetched one and a cross-node merge sees no difference.

**Coverability is decided from the built index, not the declared schema.** `FieldDef::is_fast()`
is the declaration; the column exists only if the index was built with it, and
`SchemaFields::built_types` already records that the two can disagree (an edit waiting for its
rebuild, an index older than the declaration). So the per-segment lookup (`fast_fields().i64(..)`,
`.u64`, `.f64`, `.str`) is the test, and a segment without the column sends its hits to the fetch
phase rather than answering them empty. Never coverable: `Boolean`, `Bytes`, `Ip`, `Json`, `Facet`
(`can_be_fast` is false — the builder does not consult `fast` for them); fields added by a write
(`new_learned`, non-indexed, so no column until promoted); `_`-prefixed metadata other than what
the gather itself stamps.

**Behaviours the column path changes, to settle before building:**

- **Freshness.** The fetch phase reads redb, the source of truth at the time of the call; a
  column reads the last *committed* segment (`commit_interval_ms`, 2000 by default). A document
  deleted or updated since the commit is dropped or re-read today ("deleted between the phases")
  and would be answered from its old committed values. Either accept near-real-time and document
  it, as Elasticsearch's `docvalue_fields` does, or keep a redb existence check per hit — which
  keeps most of the cost this item exists to remove.
- **Multi-valued fields.** A list indexes as several column entries (`add_json_value_to_doc`);
  the stored array's order and any repeated values are not guaranteed to come back from the
  column. A one-element list reads as its scalar. Verify tantivy's ordering and de-duplication
  for each column type before promising a shape.
- **Shadow indexes.** The identifier replaces `id` with *every* shadow name carrying the same
  value (`reconstruct_shadow_fields_owned`); a projection naming `id` or a shadow name is
  answered from the document key with no column read, and must produce the same keys, in the
  projection's order, as `apply_field_projection` does.
- **Field order.** `apply_field_projection` emits requested fields in the caller's order and then
  the `_` metadata; the column doc is built in that order so the two paths serialise
  identically.
- **Dates** also lose the stored original at index time when clamped to tantivy's safe range
  (`Date clamped to Tantivy safe range`), so the column cannot be more faithful than the index.
- **Text** fast columns are built with `set_fast(None)`: the whole untokenized value, so a
  string-valued document round-trips; a number or object written to a text field was indexed as
  its serialized JSON and would come back as a string.

If built, the lean is to exclude both `Date` and analysed `Text` from v1 and cover `id`, shadow
names, `String`, `I64`, `U64` and `F64` — the types whose column is the value.

**Test shape.** Parity is the property: for every covered projection the column path and the
fetch path return identical documents, so the suite runs each case through both (a switch on
`SearchOptions` forces the fetch path) — scalar and list values, an absent value, a value that
did not index, a shadow index, a sorted search, a segment without the column (a field declared
fast after the data), and a document deleted after the commit. `two_phase_test.rs` and
`projection_test.rs` hold the harness for the first two phases.

**Reopen when** `stats.timings_ms` shows `fetch` + `build` dominating the request for a
workload whose projections are column-coverable — a large `limit` over a few scalar fields, the
TS5 shape — measured on a real index with the fields declared `fast`, not on a synthetic bench.
Until then `fast` stays what it is today: a sort and range column.

## P. Post-0.3.7 features ✅ Done

P1–P7 are done; see
[P. Post-0.3.7 features](docs/ROADMAP-ARCHIVE.md#p-post-037-features--done).

---

## R. Key and tenant provisioning ◐ Partial

Opened 2026-11-01. A provisioning service — a portal that signs up companies, their users and their
agents — creates tenants and keys on a running node and revokes them, without editing
`cameodb.toml` and without a restart. Scoped against the code at `192d157`.

R1 and R2 — everything a single node needs — are done and archived. R3, the same for a cluster,
is deferred until cluster support for provisioning is decided.

R4–R12, agreed 2026-12-19, are the access model's next step: tenants as companies that administer
their own keys, groups of indexes, the `maintainer` role, and the controls a node serving many
companies needs around them. They come from a review of the model against a publisher's data
loaded as flat indexes, one per language: no tenant could own them, no key short of `admin` could
maintain them, and another company's keys could not be given read on them. All nine are done and
archived.

**Decided** (2026-11-01):

1. Tenants and keys live in **included files**, by convention one per tenant, never in a rewrite of
   the operator's file. An included file adds `[[security.api_keys]]` and `[security.tenants.<name>]`
   and nothing else: no other setting can be included.
2. **The node writes those files**, through an API the provisioning service calls. The service needs
   no shell, no file access and no OS account on the node's host; Linux and Windows are the same.
3. **The node generates the key**, as `keygen` does. The plaintext is returned once in the response;
   the file holds the digest. The key format check stays in one place.
4. **A key's identity is its `key_id`.** `label` is the user's email address or the agent's name and
   may repeat — two keys for one user is a rotation.
5. **Every key names its tenant**, as an inline entry does. The file a key sits in means nothing to
   the loader, so one file for all of a service's accounts or one per company both work.
6. **A new capability, `key-manage`**, held by a new role, not by `admin`'s `node-admin`.
7. **Tenant quotas reload live**, keeping the usage accounting in place.
8. **In a cluster, a change reaches every node**, so a key works on whichever node a request lands
   on. A single node applies it locally. The cluster half is R3, deferred.
9. **`allowed_tenants` bounds a key-manage key** to the tenants it may manage, as
   `allowed_indexes` bounds a key to its indexes — so two provisioning services, or a partner's,
   share a node without reaching each other's companies.
10. **A tenant has an index scope.** Today `tenant` only meters: a tenant key with no
    `allowed_indexes` reaches every index on the node, other tenants' included, and
    `allowed_indexes` matches exact names, so each new index would mean re-issuing keys.
    `[security.tenants.<t>] allowed_indexes` bounds every key of the tenant; a key's own list
    narrows within it. A key with no tenant is scoped by its own `allowed_indexes` alone, as
    today: a deployment that does not use tenants configures and operates exactly as before.
11. **Where the node writes is configured, not inferred** (2026-11-01):
    `[security.managed_files]` — `dir`, `keys` (the file of keys with no tenant) and `tenant`
    (any file name holding `{tenant}` once). Each name absent turns its routes off; present, it
    must be read back by an `include` pattern.
12. **Keys without tenants come first** (2026-11-01). The provisioning service's first version
    uses no tenants: users and agents, their keys and `allowed_indexes`. `/_keys` mints, lists
    and revokes keys with no tenant in the one `keys` file, by the same store, lock, rollback and
    `If-Match` as a tenant's file; a key's scope is its own list, as with no tenants today.
    Tenants are added on top later and change nothing for these keys.
13. **Tenants and individuals share a node, kept apart by the provisioning service**
    (2026-11-01). A tenant's scope bounds its own keys and reserves nothing from keys with no
    tenant: an individual whose list names a tenant's index has it shared, one with no list
    reaches everything, and a tenant may be scoped over names an individual uses. The service
    lists a company's indexes in its tenant and gives every individual a list without them;
    the node enforces no separation between the two, and tests pin that so a change is a
    decision.
14. **A key's indexes change in place** (2026-11-01). `PATCH /_keys/{key_id}` replaces a no-tenant
    key's `allowed_indexes`; the list is required, so a key is never widened to every index this
    way, and its holder keeps the key.
15. **A provisioner grants only within its own scope** (2026-11-01). A `provisioner` key with
    `allowed_indexes` mints and changes keys, and scopes tenants, only within that list (`403`
    otherwise); a key with no list, which would reach every index, is refused to it.

How other databases split the same thing — operator-owned files plus a part the server writes,
alongside and included: ClickHouse's `users.xml`/`users.d` with `CREATE USER` written to
`local_directory`; PostgreSQL's `include_dir` with `ALTER SYSTEM` writing `postgresql.auto.conf`;
Redis's `aclfile` with `ACL SETUSER` and `ACL SAVE`; Elasticsearch's file realm beside API keys in a
system index.

**Decided** (2026-12-19):

16. **A tenant is a company that administers itself**: its keys, the indexes it owns, and what they
    add up to. The provisioning service creates it and sets its ceilings and its scope; the
    company's own administrator manages its keys within them
    ([R9](docs/ROADMAP-ARCHIVE.md#r9--tenant-administrators-a-company-manages-its-own-keys)).
    A publisher whose data the service hosts is a tenant like any company, so its own staff
    maintain that data, rather than a data set only the operator can touch.
17. **Groups of indexes live in the key files.** `[security.groups.<name>]` sits beside keys and
    tenants, written by hand or through `/_groups`, and `@name` stands for the group wherever a
    scope is written ([R6](docs/ROADMAP-ARCHIVE.md#r6--index-groups-named-in-the-key-files)). Flat index names are gathered
    by naming them in a group, not by renaming them: a rename is a reindex, which waits for
    [V11](#v11--online-reindex-and-index-aliases)'s aliases. Not labels on the schema: the gate
    decides from the key ring alone, and the ring is what a reload swaps.
18. **`maintainer` is a new role**: `read`, `write` and `index-admin`, without `node-admin` or
    `key-manage` ([R8](docs/ROADMAP-ARCHIVE.md#r8--the-maintainer-role)). It is the point
    between `writer` and `admin` that an override cannot reach, because an override only
    subtracts. It amends R2's cap: the API mints `maintainer` too, for a key whose scope is
    bounded.
19. **What widens a reach stays with the provisioning service; what stays within it may be
    delegated.** Creating a tenant, its ceilings, its scope, its read shares, the groups, and which
    indexes a tenant owns are the service's. Minting, re-scoping, suspending and revoking a tenant's
    keys, and dividing its rate allowance among them, may be done by the tenant's administrator. A
    tenant sees its ceilings and its usage and cannot raise them: a ceiling its holder could raise
    would be none.
20. **Existing indexes are adopted, not recreated.** An index made before its tenant existed becomes
    the tenant's by an adoption the service makes, through the cluster's schema round
    ([R7](docs/ROADMAP-ARCHIVE.md#r7--an-index-adopted-by-a-tenant)). Ownership still never
    follows the last writer (M4).
21. **A tenant's keys read past its scope only through read shares**
    ([R10](docs/ROADMAP-ARCHIVE.md#r10--read-shares-a-tenants-keys-read-what-it-does-not-own)),
    which hold `read` alone and reserve nothing. Ownership and write reach never overlap between
    tenants; reading may. Decision 13 stands for keys with no tenant.

How the pieces fit, for a publisher with flat indexes and a company reading the service's catalogue:

```toml
[security.groups.bulletin]
indexes = ["bulletin_hr", "bulletin_it"]

[security.groups.catalog]
indexes = ["@bulletin", "laws"]

[security.tenants.publisher]          # owns bulletin_hr and bulletin_it, adopted (R7)
allowed_indexes = ["@bulletin"]
max_keys = 50

[security.tenants.acme]
allowed_indexes = ["acme-*"]
read_shares = ["@catalog"]            # acme's keys read the catalogue, write only acme-*
```

The publisher's ingestion job holds a `maintainer` key in `publisher`, and its own administrator a
`provisioner` key in `publisher` that mints its staff's keys. A person with no tenant holds a
`reader` key scoped `["@catalog"]`. A new bulletin index joins `bulletin`, and every key above that
names it reaches it at the next reload, with no key changed.

- ✅ [**R1 — Included key and tenant files, reloaded when they change**](docs/ROADMAP-ARCHIVE.md#r1--included-key-and-tenant-files-reloaded-when-they-change)
- ✅ [**R2 — The `key-manage` capability and the tenant API**](docs/ROADMAP-ARCHIVE.md#r2--the-key-manage-capability-and-the-tenant-api)

### R3 — Changes reach every node

💭 **Deferred.** ~3–4 days. Needs R2. R1 and R2 serve a single node completely; this is taken up
when cluster support for provisioning is decided. Since 2026-11-08 the broadcast below is to be
built on [V6](#v6--metadata-records-on-a-majority-of-voters): a tenant file is a newest-version record on a majority of voters, which
gives the catch-up and the ordering this design spells out by hand. Filed with its design so it is not re-derived.

**Design.**

- *Broadcast.* The node that received the call applies it, then sends the tenant's **whole file and
  its revision** to every peer through `GetBroadcastPeers`, with the O2 deadline on each ask. A peer
  writes it if the revision is newer and swaps its ring. Whole files, not deltas: a peer that missed
  one change is put right by the next.
- *Catch-up.* A node that was down missed changes. On (re)connecting to a peer, the two exchange a
  manifest — tenant → revision — and each pulls what it is behind on. Event-driven, on the
  connection, not on a timer.
- *Ordering.* R2's `revision`, ties broken by its `written_by` node id, as OB22 settles concurrent index creation. Two
  changes to the same tenant through two different nodes at the same moment can lose one; the
  provisioning service sends one tenant's changes in sequence. Stated in the API reference.
- *The answer says how far it got.* The response lists the nodes that applied the change and those
  that did not answer. Revocation matters most here: until a partitioned node catches up, it still
  accepts a revoked key, and the caller has to be able to see that.
- *Scope.* Only files the API wrote (they carry `[provisioning]`) are replicated. The
  `provisioner` key itself is operator configuration, deployed to every node like the rest of it. A hand-written include is
  that node's own. *Since 2026-12-19:* R6's groups file and R9's tenant administrators, which sit
  in their tenant's file, travel the same way. R7's adoption needs nothing here: ownership is on
  the schema, which the schema round already keeps on every node.

**Tests.** Three nodes: a key created through one authenticates on all three; revoked through
another, it fails on all three. A node stopped during a create catches up on restart, before it is
asked. A response names a node that did not answer. Two nodes sending the same tenant at the same
revision settle by node id.

**Docs.** The single-node limit in `docs/API_REFERENCE.md` and `docs/DEPLOYMENT.md` replaced by
what a cluster does; a `CHANGELOG.md` entry.

- ✅ [**R4 — An override that cannot match is refused**](docs/ROADMAP-ARCHIVE.md#r4--an-override-that-cannot-match-is-refused)
- ✅ [**R5 — A `key_id` names one key**](docs/ROADMAP-ARCHIVE.md#r5--a-key_id-names-one-key)
- ✅ [**R6 — Index groups, named in the key files**](docs/ROADMAP-ARCHIVE.md#r6--index-groups-named-in-the-key-files)
- ✅ [**R7 — An index adopted by a tenant**](docs/ROADMAP-ARCHIVE.md#r7--an-index-adopted-by-a-tenant)
- ✅ [**R8 — The `maintainer` role**](docs/ROADMAP-ARCHIVE.md#r8--the-maintainer-role)
- ✅ [**R9 — Tenant administrators: a company manages its own keys**](docs/ROADMAP-ARCHIVE.md#r9--tenant-administrators-a-company-manages-its-own-keys)
- ✅ [**R10 — Read shares: a tenant's keys read what it does not own**](docs/ROADMAP-ARCHIVE.md#r10--read-shares-a-tenants-keys-read-what-it-does-not-own)
- ✅ [**R11 — A key suspended, a key that expires, and a tenant suspended**](docs/ROADMAP-ARCHIVE.md#r11--a-key-suspended-a-key-that-expires-and-a-tenant-suspended)
- ✅ [**R12 — Rate limits per key and per tenant**](docs/ROADMAP-ARCHIVE.md#r12--rate-limits-per-key-and-per-tenant)

---

## U. Post-0.3.9 features ✅ Done

U1 and U2, the CJK analyzers, and U3, `raw_fold`, are done; see
[U. Post-0.3.9 features](docs/ROADMAP-ARCHIVE.md#u-post-039-features--done).

- ✅ [**U3 — `raw_fold`: a whole value matched in any case**](docs/ROADMAP-ARCHIVE.md#u3--raw_fold-a-whole-value-matched-in-any-case)

---

## V. Cluster HA — replication, the two-node mirror and elasticity ◐ Partial

Opened 2026-11-08, scoped against the code at `25a1a4e`. A cluster is partitioned, as today, or
replicated: a replicated cluster that loses a node keeps its data and keeps serving it, and two
nodes run as a partitioned pair or as a mirror of each other. Either kind grows, shrinks and
rebalances while it serves, and a partitioned cluster becomes as robust as its hardware lets it. This group is the design for [Phase 15](#d-phase-15--high-availability-reindex-replication--migration--planned):
D1, D2 and D3 are built as the items below. It absorbs [O3](#o3--shard-maps-merge-on-a-version-not-on-recency)
and N15's shard-map item, and [OB26](docs/ROADMAP-ARCHIVE.md#ob26--a-restarted-node-waits-on-every-expected-peer-before-it-leaves-bootstrap),
[OB27](#ob27--a-replaced-node-never-leaves-the-cluster)'s `forget` and [R3](#r3--changes-reach-every-node)
are built on it. The design is meant to be iterated: each pass adds to the
[iteration log](#iteration-log) and settles or adds open questions, so a later change does not
reopen a settled one without saying why.

**Decided** (2026-11-08):

1. **Replication is logical, not a copy of files.** A replica is filled by reading documents from
   redb and writing them through the target's own write path, which builds its own Tantivy index.
   Files are not copied because one `store.redb` per shard holds every index's `data_`, `wal_`
   and schema tables together; redb has no copy of a live file; Tantivy deletes files a merge
   retires while a copy would still be reading them; and both formats belong to the build, which
   a rolling upgrade mixes. [F13](docs/ROADMAP-ARCHIVE.md#f13--one-redb-file-per-index-in-the-indexs-directory)
   (filed 2026-12-08) gives each index its own file, which removes the first of these reasons;
   the others still hold, so the decision stands.
2. **One copy operation serves four purposes**: filling a replica, moving a shard, reindexing
   under a new schema, and splitting a shard by key range ([V4](#v4--the-copy-operation-one-index-from-one-node-to-another-with-catch-up)).
   Reindex is therefore no longer a prerequisite of replication, as D2 recorded.
3. **No Raft log.** Writes never go through agreement: each document carries a version, and the
   newest version wins wherever two copies meet ([V2](#v2--document-versions-and-delete-markers)).
   Qdrant keeps its data path out of consensus the same way, and runs Raft for metadata only.
4. **Cluster metadata is held on a quorum of voters, built on our own peer layer**, not on a Raft
   log ([V6](#v6--metadata-records-on-a-majority-of-voters), [V7](#v7--compare-and-set-on-one-key-and-the-voter-list)).
   Kademlia stays for discovery and hints. Records with one natural writer keep the newest
   version on a majority; the few decisions that must be exclusive — admitting or removing a
   voter, taking the topology lock — use a compare-and-set on one key. Agreement switches on with
   the cluster: one node decides alone, three or more decide by majority.
5. **A cluster is partitioned or replicated, chosen by `replication_factor`** (third pass,
   2026-11-09). `[network.cluster] replication_factor = 1`, the default, is a **partitioned**
   cluster: each document on one node, as today. `2` or more is a **replicated** cluster: each
   document on that many nodes. A **mirror** is a replicated cluster whose factor equals its node
   count, so every node holds every document; two nodes with `replication_factor = 2` are the
   mirror. Two nodes are therefore configured as partitioned or mirrored, and three or more as
   partitioned or replicated.
6. **Partitioned stays a first-class mode, not a step towards replication.** It is the lower-risk
   choice for a system that is not critical, and for one whose HA is in the hardware: a RAID
   array survives a failed disk, and a failed machine's disks boot in a healthy one, the node
   rejoining as itself because its identity is its data directory
   ([V13](docs/ROADMAP-ARCHIVE.md#v13--a-node-whose-disks-move-to-another-machine-rejoins-as-itself)). Everything built
   for the cluster that does not need a second copy — the stability items, the metadata quorum,
   placement, move, drain and rebalance — serves it as well.
7. **"Shard" keeps its meaning; the modes are named, not the unit.** A shard is already both the
   node's data segment (`shard-<uuid>`, its own `store.redb` and `indices/`) and the cluster's unit
   of placement (its 256 tokens on the ring), as an Elasticsearch shard is. A second word —
   partition, tablet — would suggest a second level that does not exist, and renaming the unit
   would touch directories, configuration and metrics. So: *partitioned* and *replicated*
   clusters, a *mirror*, and `replication_factor`, the name Cassandra, Kafka and Qdrant use for
   the number of copies.
8. **The mirror is the first phase of HA** ([V5](#v5--the-mirror-two-nodes-every-document-on-both)).
   Every document is on both nodes; either takes reads and writes; losing one blocks nothing; a
   partition is survived by both sides writing and converging afterwards. The price is a write
   capacity of one node, twice the disk, and the network round trip on each write. It is
   configured as a cluster, but placement needs no ring: with the factor at the node count, each
   node routes a document to its own shards by its id, so the nodes need not have the same shard
   count, and V6–V8 are not needed. It does run the cluster's membership, so the parts of it that
   assume every peer is present — OB26's bootstrap and the all-node schema round — are fixed for
   it in the same phase. (The second pass had made the mirror two single nodes outside the
   cluster; the third keeps that independence from placement but configures it as a cluster.)
9. **One topology change at a time**, enforced by the topology lock (V7). With two nodes and no
    witness there is no majority, so a topology change needs both nodes, or an operator who
    declares the other one gone.
10. **The order, in phases.** *Phase 1, HA:* the mirror — V2, V3, V4 and V5, with OB26 and the
    schema round made to work with a peer down. *Phase 2, a robust partitioned cluster:* V1, V13,
    N11, N17's cluster items and O4, then the metadata quorum and shard placement (V6–V8, with
    OB27 on them). *Phase 3, elasticity:* moving, draining and rebalancing (V10), which a
    partitioned cluster needs as much as a replicated one, and replication with fewer copies
    than nodes (V9). *Phase 4:* online reindex and splitting (V11, V12).

**What the code has today** (read 2026-11-08):

- **A shard's place on the ring is its own**: 256 tokens from its UUID
  (`register_shard_for_routing`, `orchestrator.rs:5000`), so a shard can change nodes without its
  key ranges changing. But shards belong to nodes: each node creates `num_shards_init` of its own
  on first start, and a write goes to the shard that owns its key (`router.rs:340`,
  `orchestrator.rs:137`).
- **The WAL holds ids only** (`encode_wal_entry`, `store.rs:52`), and replay already reads each
  id's current row from `data_<index>` rather than re-enacting the log. That is the shape a
  catch-up stream needs. But entries are deleted as soon as Tantivy has committed them
  (`checkpoint_committed`, `store.rs:2353`).
- **Kademlia stores three record kinds** — peer to node UUID, node metadata, one record per shard
  — all with `Quorum::One` (`swarm/behaviour.rs:149`, `:213`, `:252`), in a `MemoryStore` that a
  restart empties. The snapshot in `metadata.redb` is what carries the map across restarts.
- **No document carries a version**, and a delete leaves nothing behind.

### The design

**Document versions.** The node that accepts a write stamps it with a hybrid logical clock value —
wall-clock milliseconds, a counter, and the node id as the tie-break — kept in the `data_<index>`
row. A delete writes a marker with its version to a separate `tomb_<index>` table, so scans of
`data_` never see one. A copy applies a put or a delete only if its version is newer than the one
it holds. Then two nodes writing the same id converge, a replica that missed writes converges on
catch-up, and nothing has to be promoted. A delete marker is dropped once every replica has
confirmed it. A peer whose clock is further off than `max_clock_skew_ms` is refused at join and
reported in health while connected.

**The change stream.** The WAL is kept, per index, until every replica has confirmed it, rather
than until Tantivy commits; each node keeps a cursor per peer, the sequence the peer last
confirmed. Catching a peer up is: for every id in the WAL past its cursor, send the current row
or the delete marker. Order does not matter and a resend is harmless, because the version decides.
A node sends every change past the cursor, including ones it received from that peer: the version
check makes an echo a no-op, and nothing then depends on remembering where a write came from.
Retention is bounded; a peer that falls further behind than the bound is resynced by V4.

**The copy operation** ([V4](#v4--the-copy-operation-one-index-from-one-node-to-another-with-catch-up)).
Copy one index, optionally one key range, from node A to node B: note A's highest WAL sequence S;
read `data_<index>` in batches, each in its own short read transaction, so the writer is never
held and redb is not pinned for the length of the copy; B writes each batch through its bulk path;
then catch up from S. Anything that changed during the copy has a sequence past S, so the catch-up
covers it. A resync copies into a fresh index on B and swaps it in, so documents B holds that A
deleted beyond the retained WAL do not survive.

**Writes.** The node that takes a write stamps the version and sends it to every replica of the
key's shard at once, applying it locally in parallel if it holds one. `[cluster] write_ack`:

| Setting | The client is answered when | A write survives |
|---|---|---|
| `all_available` (default) | every reachable replica has it durably; at least one | the loss of any one node, when both were up |
| `local` | the node that took it has it durably; replicas follow | a process crash; not the loss of that node's disk before it shipped |

A replica that does not answer is marked behind, not waited for: the write is answered and the
replica caught up from its cursor. A write is refused only when no replica of its shard can be
reached. The answer names how many replicas have it.

**Reads.** A search goes to one replica of each shard — the local one when there is one.
`[cluster] read_preference` chooses between `local`, which runs the whole search on the receiving
node when it holds every shard, and `spread`, which splits the shards between replicas for the
lowest latency of one search at low concurrency. A get by id reads the local copy when there is one.

**The modes**, as an operator chooses them:

| Mode | Configured as | Each document on | Survives a lost node | For |
|---|---|---|---|---|
| Single node | clustering off | the node | by its hardware: RAID, disks moved to another machine | development, small deployments |
| Partitioned cluster | `replication_factor = 1` (default) | one node | by its hardware, as above; until then its documents are unavailable, reported, not lost | capacity beyond one node, systems that are not critical |
| Replicated cluster | `replication_factor` 2 or more, below the node count | that many nodes | yes, up to the factor less one | capacity and HA |
| Mirror | `replication_factor` equal to the node count — two nodes and `2` | every node | yes; either node serves everything | HA on two machines; read capacity |

Moving, draining and rebalancing (V10) serve the partitioned and replicated modes alike; the
mirror has nothing to rebalance.

**The mirror** ([V5](#v5--the-mirror-two-nodes-every-document-on-both)): a cluster whose
replication factor equals its node count, each node holding every document. Placement needs no
decisions — each node routes a document to its own shards by its id — which is why it comes first
and needs none of V6–V8. What crosses between the two: document changes with their versions and
delete markers (the change stream), schema records as newest-version records, index creation and
drops, and the managed key and tenant files R2 writes — so a key minted on either node works on
both, which is R3 for two nodes ahead of the general broadcast. Either node fills the other by V4
when the mirror is formed or a resync is needed. Health reports the mirror's state: in sync,
behind by N changes, resyncing, peer down. When V8 exists the mirror's placement is the trivial
case of it, and a third node turns it into a replicated cluster.

On two nodes, against one node and against today's two-node cluster, where each node holds half:

| | One node | Two nodes today | Two-node mirror |
|---|---|---|---|
| A node lost | everything down | half the data unreachable, and on its disk only | nothing lost; the other node serves everything |
| Write latency | local commit | local, or one network hop to the owner | the slower of the local commit and the peer's, plus the round trip; both commit in parallel |
| Write capacity | one node | about two nodes | about one node: each node indexes every document |
| Search latency | local | the slower half plus a network hop and a merge across nodes | local, no hop and no cross-node merge; `spread` brings back the split |
| Search capacity at saturation | one node | about two nodes | about two nodes: either node answers any search |
| Disk | 1× | 1× | 2× |

The read gain is the hop and the merge removed, and reads that survive a node: the CPU a search
needs is the same, so capacity at saturation is still two nodes' worth.

**Partitions.** In a mirror both sides keep taking writes. When they reconnect each catches the
other up from its cursor, and for an id written on both sides the newer version wins. An update
made on the losing side for that id is lost, and the release notes say so. Learned fields are
added on both sides and merge as a union; a field learned on both sides with two types keeps the
newer schema version's type, and documents whose value it cannot hold are reported as they are
today. A delete by query runs where it is received, deletes the ids it matched with versions, and
sends the delete markers, so its result no longer depends on what each shard happened to hold.

**Metadata: three kinds of record** ([V6](#v6--metadata-records-on-a-majority-of-voters),
[V7](#v7--compare-and-set-on-one-key-and-the-voter-list)):

| Record | Kind | Written by |
|---|---|---|
| Node address and UUID, node health | hint, Kademlia `Quorum::One`, as today | the node itself |
| Shard placement, `{version, replicas}` | newest version, on a majority of voters | the holder of the topology lock |
| Index schema | newest version, on a majority | the schema round |
| Tenant and key files | newest version, on a majority | the node that took the change (R3) |
| The voter list, and tombstones of removed nodes | compare-and-set | any node, through the compare-and-set |
| The topology lock: the operation in progress, with an expiry | compare-and-set | the operation's initiator |

The quorum is over an **explicit list of voters**, sent directly over the peer pool with the O2
deadlines — not over Kademlia's closest peers, which shift as nodes join, so a write and a later
read could reach majorities that do not overlap. A newest-version record is written to a majority;
each voter keeps it only if its version is newer; a read takes the newest from a majority and
writes it back to the voters that were behind. The compare-and-set is a single-key Paxos with no
leader and no log (as CASPaxos describes): two rounds to a majority, the acceptor state in
`metadata.redb`. A joining node does not vote until the compare-and-set admits it, one voter at a
time. Records are kept in `metadata.redb`, so a restart does not depend on the snapshot to know them.

| Voters | Metadata changes | Data |
|---|---|---|
| 1 | decided locally, as today | unaffected |
| 2 (mirror) | schema and keys by newest version on either node; topology needs both, or an operator's force, or a witness | never blocked by the peer |
| 2 + witness | majority of three; the witness is a node with no data, voting only | never blocked by the peer |
| 3 or more | majority | served on the last known placement while a quorum is lost |

With the quorum lost, metadata changes answer `503`; reads and writes go on.

**Placement and fencing** ([V8](#v8--shards-belong-to-the-cluster-placement-on-a-version-checked-at-the-replica)).
Shards belong to the cluster, each with `{version, replicas}`; a node that joins brings no shards
and is given some. Every write carries the placement version its sender used, and a replica
refuses an older one, so a node with a stale map learns it on its next write rather than on a
timer. During a move a shard is written on its old and new replicas both, and the old one is
dropped only once the new one is Active. Replica states: Initializing, Catching up, Active, Behind,
Dead.

**Convergence check.** `GET /_admin/index/{index}/digest` — per shard, a hash over (id, version)
in key order, and over the delete markers. Two replicas with the same digest hold the same
documents. The cluster suite compares digests after every phase; an operator can too.

### Open questions

Each with the proposed answer, to be settled as the items are built:

1. **WAL retention bound.** Id-only entries are about 50 bytes; at 10,000 writes a second a day is
   about 43 GB. Proposed: a size bound (default 1 GB per shard) and an age bound, whichever comes
   first, then resync. Alternative: keep one entry per id past the oldest cursor, so retention
   costs the ids changed rather than the writes made.
2. **Clock skew.** Proposed `max_clock_skew_ms = 500`, measured on the existing ping.
3. **Schema on a partitioned mirror.** Proposed as above: learned fields merge, an explicit
   `PUT /_config` is a newest-version record, and a change that needs a rebuild waits for the peer.
   To be checked against the two-phase schema round, which asks every node today.
4. **Schema creation by majority** in clusters of three or more, rather than every node: a node
   that missed a schema fetches it before it accepts a write for that index.
5. **The witness**: a mode of the same binary (`[node] role = "witness"`), or a separate small
   process.
6. **Clients across two nodes**: a list of endpoints in the SDK and CLI, or a load balancer in front
   of the health endpoint, or both.
7. **Changing `replication_factor` on a running cluster.** Partitioned to mirror on two nodes:
   each node fills the other by V4 with the documents only it holds, then the factor applies.
   Mirror to partitioned: each node drops the documents whose key the ring gives the other. Proposed
   for the first version: the factor is changed by an operation, not by editing the file and
   restarting, and the operation reports progress; until it exists, the factor is fixed when the
   cluster is formed.
8. **The transport between the nodes.** Proposed, now that the mirror is configured as a cluster:
   the cluster's peer layer with the PSK and the O2 deadlines, one transport for every mode.
   Alternative, kept from the second pass: HTTP(S) with a key holding a new `mirror` capability,
   which passes proxies and firewalls and keeps replication independent of libp2p. The change
   stream's format is the same over either.
9. **Active-active, or active-standby too.** Proposed: active-active by default, and
   `[network.cluster] accept_writes = false` on one node of a mirror for an active-standby pair,
   which refuses writes with `503` (or forwards them to the peer), so no write is ever lost to a
   conflict; the standby still serves reads and takes over when an operator, or a load balancer,
   sends writes to it.

### Validation

`scripts/validate/cluster.sh` gains a phase per item, each ending in a digest comparison: a
mirror node killed during writes, with no acknowledged write lost; a partition with both sides
writing the same ids, converging to one digest; an outage longer than the retention bound,
resynced; a clock skewed past the bound, refused; two topology operations started at once, one
refused by the lock; a node removed while its shards have replicas, nothing lost.

### Items

Phase 1 — the mirror, V2 to V5 — needs of the cluster stability work only OB26's bootstrap and a
schema round that works with a peer down. The rest is phase 2, a robust partitioned cluster,
before V6: V13 and V1 below, and what is filed where it already is: [N11](#n11--one-way-to-reach-a-peer),
the cluster items of [N17](#n17--smaller-items-filed-so-they-are-not-lost) (the snapshot persisted
out of order, the shard checksum's `DefaultHasher`, the peer tasks outside the cancellation token,
leaving the cluster before shutdown's Phase 3) and [O4](docs/ROADMAP-ARCHIVE.md#o4--the-request-budget-crosses-the-wire).

- ✅ [**V1 — A node that brings new shards cannot join a cluster that holds data**](docs/ROADMAP-ARCHIVE.md#v1--a-node-that-brings-new-shards-cannot-join-a-cluster-that-holds-data)

### V2 — Document versions and delete markers

📋 **Planned.** The hybrid clock, the version in `data_<index>`, `tomb_<index>`, and the
newest-wins check on every apply.

**Decided 2026-11-09: versions and delete markers are written only when `replication_factor` is
above 1.** A single node and a partitioned cluster keep writing today's rows byte for byte, so
upgrading one needs no migration and costs no bytes per document. This is possible because a
`data_<index>` row is JSON (`StoredDoc`, `schema.rs:2318`) read without `deny_unknown_fields`: the
version is an optional field, a row without one reads as version 0, and an older build reading a
newer row ignores it; delete markers live in `tomb_<index>`, which an older build never opens.
When a cluster becomes replicated, its existing rows are version 0 — older than any write after
the change, which is the order they should have. This item's incompatibility is therefore confined
to clusters — the peer protocol, the cluster records in `metadata.redb` and shard ownership —
which upgrade by a full restart rather than node by node; a single node upgrades in place.
[F13](docs/ROADMAP-ARCHIVE.md#f13--one-redb-file-per-index-in-the-indexs-directory)'s one-time split of each shard's file
comes before it, in 0.4.0, and the rows inside the split files stay as this item describes. Since
2026-12-22 this item is for a later 0.4.x with V3–V5, probably 0.4.1.

### V3 — The WAL kept until replicas confirm it, and the change stream

📋 **Planned.** Needs V2. A cursor per peer, retention as open question 1 settles it, and the stream
of current rows and delete markers past a cursor.

### V4 — The copy operation: one index from one node to another, with catch-up

📋 **Planned.** Needs V3. Batched reads in short transactions, the target's bulk path, catch-up from
S, an optional key range, and copy-and-swap for a resync. The same operation is V9's replica fill,
V10's move, V11's reindex and V12's split.

### V5 — The mirror: two nodes, every document on both

📋 **Planned — phase 1 of HA**, for a later 0.4.x, probably 0.4.1 (2026-12-22). Needs V2–V4, and OB26's bootstrap and the schema round made to
work with a peer down; not V1, not V6–V8. `replication_factor` in `[network.cluster]`, with the
mirror as the first value above 1 that is accepted (a factor equal to the node count); the write
sent to the peer with `write_ack` (open question 8 for the transport); local reads; catch-up on
reconnect; partitions as above; schema records, index creation and drops, and the managed key and
tenant files kept on both; `accept_writes` for an active-standby pair; the mirror's state in
health; the digest; endpoints for clients (open question 6); and forming a mirror from today's
two-node cluster (open question 7).

### V6 — Metadata records on a majority of voters

📋 **Planned.** Records in `metadata.redb`, the voter list, newest-version writes and reads with
repair, sent over the peer pool. Kademlia keeps the hints. Its records are ready when a quorum is
reachable, or at the first peer in a mirror, or at a deadline; the shard-map exchange no longer
waits on any bootstrap (OB26, 2026-11-09).

### V7 — Compare-and-set on one key, and the voter list

📋 **Planned.** Needs V6. The single-key Paxos, admitting and removing voters one at a time, the
modes by voter count, the topology lock with its expiry, and the witness. OB27's `forget` is a
compare-and-set on the voter list with a tombstone.

### V8 — Shards belong to the cluster; placement on a version, checked at the replica

📋 **Planned.** Needs V6 and V7. Absorbs O3 and N15's shard-map item: placement records replace
the shard-map merge, the five sync mechanisms and the 10 s pull. `num_shards_init` becomes the
cluster's shard count; an existing deployment's shards are placed where they are.

### V9 — Replication with fewer copies than nodes

📋 **Planned.** Needs V5 and V8. A replication factor below the node count: replica sets per shard,
writes forwarded to the replicas of the key's shard, catch-up, and a digest exchange between
replicas as the backstop for a lost cursor. Copies in different zones go here too: each node says
which zone it is in. The name for it is `[node] zone`, which 0.3's configuration set and nothing read;
0.4.0 ignores it ([AA19](docs/ROADMAP-ARCHIVE.md#aa19--settings-that-nothing-reads-and-three-commands-that-need-client)),
so the files that still have it are ready.

### V10 — Move, drain and rebalance

📋 **Planned.** Needs V4 and V8 — not V9: a partitioned cluster needs it as much as a replicated
one. Move a shard (copy, write to both, drop the old), drain a node before removing it, and
rebalance by shard count and size after a node joins — each under the topology lock, one at a
time. In a replicated cluster a move is a replica added and one dropped.

### V11 — Online reindex, and index aliases

📋 **Planned.** Needs V4. D1 built on the copy operation: a shadow index under the new schema, filled
and caught up, then swapped in through an alias that switches atomically. Closes the `409` on a
populated index's rebuild-needing schema change, and the two gaps D1 names.

### V12 — Splitting a shard

📋 **Planned.** Needs V10. A shard's key ranges divided by V4 with a key range, so a cluster can have
more shards than it started with.

- ✅ [**V13 — A node whose disks move to another machine rejoins as itself**](docs/ROADMAP-ARCHIVE.md#v13--a-node-whose-disks-move-to-another-machine-rejoins-as-itself)

### Iteration log

- **2026-11-08 — first version.** From a comparison with Qdrant (current docs and source) and a
  reading of our storage and swarm code. Taken from Qdrant: metadata-only agreement with the data
  path outside it, explicit replica states, catch-up by the missed operations, alias swap for a
  reindex. Not taken: a Raft log; filling a replica with index files. The two-node mirror was set
  as a requirement in the same discussion.
- **2026-11-08 — second pass: the mirror is phase 1, and not a cluster.** Because replication is
  by document, a mirror needs no shared shards: two single nodes and a link. That takes the
  cluster machinery and its open items (OB26, OB27, O3, V1, V6–V8) off the path to HA, and gives
  two nodes R3 over the link. The order became four phases (decision 10); the link's transport and
  an active-standby option were added as open questions 8 and 9.
- **2026-11-09 — third pass: a cluster is partitioned or replicated.** Replication is a choice, not
  where every cluster ends up: `replication_factor = 1` keeps today's partitioned cluster as a
  first-class mode, for systems that are not critical and for HA in the hardware (RAID, disks moved
  to a healthy machine — V13). The mirror is configured as a cluster again, a factor equal to the
  node count, keeping the second pass's independence from placement; OB26 and the schema round
  move into phase 1 for it. Phase 2 became a robust partitioned cluster, and V10 no longer needs
  V9. The unit keeps the name shard; the modes are named instead (decision 7). Open question 7
  became changing the factor on a running cluster, and question 8 now proposes the peer layer.

---

## W. Mixed-workload review ✅ Done

W1–W7 are done; see [W. Mixed-workload review](docs/ROADMAP-ARCHIVE.md#w-mixed-workload-review--done). What the review measured, and why its
search latencies are those of a read pool set to half its default width, is recorded there.

---

## X. Stored documents, compressed ✅ Done

X1 and X2 are done; see [X. Stored documents, compressed](docs/ROADMAP-ARCHIVE.md#x-stored-documents-compressed--done). What it left alone —
a second dictionary for an index whose documents drift, compression in parallel across a bulk batch — is recorded there.

---

## Y. Indexing posture — code, substrings, regex and JSON ✅ Done

Y1–Y10 are done; see [Y. Indexing posture](docs/ROADMAP-ARCHIVE.md#y-indexing-posture--code-substrings-regex-and-json--done). What the code
index found the engine lacking, and the two-agent measurements behind Y9 and Y10, are recorded there.

---

## Z. The system store, and what it serves ◐ Partial

Opened 2026-12-23. What an agent reads from the node (instructions, tool descriptions, the shape of
an answer) is compiled in, so tuning it takes a build: a fresh node sends 27.8 KB for `tools/list`,
16.7 KB of it `search_index`. Studio, the browser workbench, ran beside the node behind a proxy of
its own. Both want a small store the node keeps for itself.

Two rules hold for everything here. **The store keeps only what was changed**: defaults stay in the
binary, and each edit records which default it was made from, so an upgrade brings the new defaults
and names the edits made on old ones. Edits are made through the node's interfaces, the API and the
client, never in a file the node reads. **What the node enforces stays in code**: arguments, limits,
capabilities and the marks of an incomplete answer are not editable.

- ✅ [**Z1 — A web page cannot use a node without keys**](docs/ROADMAP-ARCHIVE.md#z1--a-web-page-cannot-use-a-node-without-keys)
- ✅ [**Z2 — The `_system` store and its indexes**](docs/ROADMAP-ARCHIVE.md#z2--the-_system-store-and-its-indexes)
- ✅ [**Z3 — MCP texts edited without a build**](docs/ROADMAP-ARCHIVE.md#z3--mcp-texts-edited-without-a-build)
- ✅ [**Z4 — Answer shapes declared, not compiled**](docs/ROADMAP-ARCHIVE.md#z4--answer-shapes-declared-not-compiled)
- ✅ [**Z5 — Studio served by the node**](docs/ROADMAP-ARCHIVE.md#z5--studio-served-by-the-node)
- ✅ [**Z8 — The Console, apart from Studio**](docs/ROADMAP-ARCHIVE.md#z8--the-console-apart-from-studio)

### Z6 — Saved queries as MCP tools

📋 **Planned, after 0.4.0.** Needs Z2. A stored record (name, description, index, typed parameters, a
query, fields, a limit) listed as a tool, for keys that may read its index. Parameters go in as
quoted values and cannot change the query.

### Z7 — A notebook on the system store

💭 **An experiment first**, in its own repository, on an ordinary index; it moves onto Z2 when its use
has settled. A page of text blocks, saved as they are written, grouped by day, found by the
client and by agents. Measured 2026-12-23 on a schema for it: a block saves in 14 ms, reads back by
id at once, and is found by a search about 3 s later at the default commit interval.

---

## AA. Pre-0.4.0 whole-code review ◐ Partial

Reviewed 2026-12-24, at `ae78850`, on the question *is the code of this cycle organised as Rust
code should be, and where is one thing written twice*. Four read-only passes, over the storage
crate, the node and the cluster, the HTTP surface and access, and the client with MCP, each with N
and O read first; what would change behaviour was then read again by hand or reproduced on running
nodes. **Checked** marks what was confirmed that way, and **reported** what rests on one pass's
reading and is to be confirmed before it is fixed.

**What the review found, in one paragraph.** Nine defects, all fixed 2026-12-25 (AA1), and the pattern
N named, still at work: most of the nine sat where one operation is written twice and the copies had
drifted, two merges of a cluster's search, two binds of the port, two readings of a field's
declaration, two readings of a tool's arguments. What is sound: no `unwrap` a request can reach,
one gate for index file damage, one function for a commit, `index_state.rs` (N15's storage half),
the system store's one mechanism for three features, the route table held to the router by a test,
and the key ring as the only authority on keys at start, on reload and in `check-config`.

**N and O, read against the code on the same day.** Nothing open there was closed unrecorded. N11 is
partly closed: an index delete now has a deadline and the shared lookup, but the lookup, ask and
answer are still written at six sites, and the router and the coordinator have a way of their own
each. N13's `run_change` has grown, to 424 lines of code and 19 releases by hand; two of its exits
release nothing, which is right, as a node lets go of the index when it applies the change. N14, N15's node, writer-thread and bulk halves, N17's client items and
O6 stand as filed. The slice N15 names in the writer thread is gone. Two rules of its *Smaller
owners* have since drifted: with two or more nodes missing, one of the three health rules says
`Degraded` where the others say `Failed`.

**The order.** What answered wrongly in AA2 to AA8 is fixed, one commit each, and archived; what those
items listed as copies and structure is [AA13](#aa13--the-copies-aa4-to-aa8-left). AA12, the checks
on the code with those fixes, is done too. AA15 to AA18, filed after it, are done as well, with the cluster suite and the upgrade run again on them. AA11, the
documents, is done 2026-12-26. It found [AA19](docs/ROADMAP-ARCHIVE.md#aa19--settings-that-nothing-reads-and-three-commands-that-need-client),
[AA20](docs/ROADMAP-ARCHIVE.md#aa20--a-member-without-its-metadata-serves-its-own-shards-as-if-they-were-all) and
[AA21](docs/ROADMAP-ARCHIVE.md#aa21--a-delete-by-query-judges-its-limit-on-the-nodes-that-answered), all small and done the same day. The cluster suite run on them found [AA22](docs/ROADMAP-ARCHIVE.md#aa22--a-refused-node-that-had-gone-kept-the-cluster-from-creating-an-index), done too, and [AA23](docs/ROADMAP-ARCHIVE.md#aa23--members-do-not-always-agree-on-refusing-a-new-node), done as well. Checking that one found [AA24](docs/ROADMAP-ARCHIVE.md#aa24--a-strangers-refusal-stops-members-that-hold-no-documents) and [AA25](docs/ROADMAP-ARCHIVE.md#aa25--two-members-that-moved-apart-find-each-other-after-five-minutes), both done too, and what AA24 left open is [AA26](docs/ROADMAP-ARCHIVE.md#aa26--a-member-that-comes-back-stops-a-new-node-over-an-index-that-is-gone), done as well. That one led to [AA27](docs/ROADMAP-ARCHIVE.md#aa27--the-clusters-id-from-the-moment-it-is-formed-and-its-name-compared), done too. AA10's moves come right after the release, while nothing else is open on those files.
AA9 and AA13 follow on the smaller files, and what touches a write path (N11, N15's bulk half) before the
mirror (V2–V5), which would otherwise be written into both copies. N15's engine as the single owner of
the node's state is the one step with real risk: it gets the full cluster suite and a write
benchmark of its own.

- ✅ [**AA1 — Nine defects in what 0.4.0 carries**](docs/ROADMAP-ARCHIVE.md#aa1--nine-defects-in-what-040-carries)
- ✅ [**AA2 — Two queries answered with the wrong status**](docs/ROADMAP-ARCHIVE.md#aa2--two-queries-answered-with-the-wrong-status)
- ✅ [**AA3 — The query text read by one lexer**](docs/ROADMAP-ARCHIVE.md#aa3--the-query-text-read-by-one-lexer)
- ✅ [**AA4 — Answers that say less than the node knows**](docs/ROADMAP-ARCHIVE.md#aa4--answers-that-say-less-than-the-node-knows)
- ✅ [**AA5 — The cluster says what is confirmed**](docs/ROADMAP-ARCHIVE.md#aa5--the-cluster-says-what-is-confirmed)
- ✅ [**AA6 — A key file is validated, then written**](docs/ROADMAP-ARCHIVE.md#aa6--a-key-file-is-validated-then-written)
- ✅ [**AA7 — One place for what a route is and how it refuses**](docs/ROADMAP-ARCHIVE.md#aa7--one-place-for-what-a-route-is-and-how-it-refuses)
- ✅ [**AA8 — Storage: sizes, recovery and reading rows**](docs/ROADMAP-ARCHIVE.md#aa8--storage-sizes-recovery-and-reading-rows)
- ✅ [**AA11 — What the documents and comments say**](docs/ROADMAP-ARCHIVE.md#aa11--what-the-documents-and-comments-say)
- ✅ [**AA12 — The checks before 0.4.0 is cut**](docs/ROADMAP-ARCHIVE.md#aa12--the-checks-before-040-is-cut)
- ✅ [**AA14 — A node its peers could not find**](docs/ROADMAP-ARCHIVE.md#aa14--a-node-its-peers-could-not-find)
- ✅ [**AA15 — What a node says of itself, and health of its peers**](docs/ROADMAP-ARCHIVE.md#aa15--what-a-node-says-of-itself-and-health-of-its-peers)
- ✅ [**AA16 — An index created while a node's ring was partial**](docs/ROADMAP-ARCHIVE.md#aa16--an-index-created-while-a-nodes-ring-was-partial)
- ✅ [**AA17 — One link per peer, which owes an exchange until it is answered**](docs/ROADMAP-ARCHIVE.md#aa17--one-link-per-peer-which-owes-an-exchange-until-it-is-answered)
- ✅ [**AA18 — No periodic pull and no periodic sweep**](docs/ROADMAP-ARCHIVE.md#aa18--no-periodic-pull-and-no-periodic-sweep)
- ✅ [**AA19 — Settings that nothing reads, and three commands that need `client`**](docs/ROADMAP-ARCHIVE.md#aa19--settings-that-nothing-reads-and-three-commands-that-need-client)
- ✅ [**AA20 — A member without its metadata serves its own shards as if they were all**](docs/ROADMAP-ARCHIVE.md#aa20--a-member-without-its-metadata-serves-its-own-shards-as-if-they-were-all)
- ✅ [**AA21 — A delete by query judges its limit on the nodes that answered**](docs/ROADMAP-ARCHIVE.md#aa21--a-delete-by-query-judges-its-limit-on-the-nodes-that-answered)
- ✅ [**AA22 — A refused node that had gone kept the cluster from creating an index**](docs/ROADMAP-ARCHIVE.md#aa22--a-refused-node-that-had-gone-kept-the-cluster-from-creating-an-index)
- ✅ [**AA23 — Members do not always agree on refusing a new node**](docs/ROADMAP-ARCHIVE.md#aa23--members-do-not-always-agree-on-refusing-a-new-node)
- ✅ [**AA24 — A stranger's refusal stops members that hold no documents**](docs/ROADMAP-ARCHIVE.md#aa24--a-strangers-refusal-stops-members-that-hold-no-documents)
- ✅ [**AA25 — Two members that moved apart find each other after five minutes**](docs/ROADMAP-ARCHIVE.md#aa25--two-members-that-moved-apart-find-each-other-after-five-minutes)
- ✅ [**AA26 — A member that comes back stops a new node over an index that is gone**](docs/ROADMAP-ARCHIVE.md#aa26--a-member-that-comes-back-stops-a-new-node-over-an-index-that-is-gone)
- ✅ [**AA27 — The cluster's ID from the moment it is formed, and its name compared**](docs/ROADMAP-ARCHIVE.md#aa27--the-clusters-id-from-the-moment-it-is-formed-and-its-name-compared)
- ✅ [**AA28 — Pages of tied hits repeated some documents and missed others**](docs/ROADMAP-ARCHIVE.md#aa28--pages-of-tied-hits-repeated-some-documents-and-missed-others)
- ✅ [**AA29 — `data load` stored an empty list as null**](docs/ROADMAP-ARCHIVE.md#aa29--data-load-stored-an-empty-list-as-null)
- ✅ [**AA30 — An index deleted under load came back**](docs/ROADMAP-ARCHIVE.md#aa30--an-index-deleted-under-load-came-back)
- ✅ [**AA31 — A refused first write created the index**](docs/ROADMAP-ARCHIVE.md#aa31--a-refused-first-write-created-the-index)
- ✅ [**AA32 — A refused search was a 200 through a node without the index**](docs/ROADMAP-ARCHIVE.md#aa32--a-refused-search-was-a-200-through-a-node-without-the-index)
- ✅ [**AA33 — A declaration and a first write of one index could split it**](docs/ROADMAP-ARCHIVE.md#aa33--a-declaration-and-a-first-write-of-one-index-could-split-it)
- ✅ [**AA34 — A node starts as a member or not at all**](docs/ROADMAP-ARCHIVE.md#aa34--a-node-starts-as-a-member-or-not-at-all)
- ✅ [**AA35 — A short regex could stop the node**](docs/ROADMAP-ARCHIVE.md#aa35--a-short-regex-could-stop-the-node)
- ✅ [**AA36 — What a query quotes is what it finds**](docs/ROADMAP-ARCHIVE.md#aa36--what-a-query-quotes-is-what-it-finds)
- ✅ [**AA37 — A clause runs whole or is dropped and named**](docs/ROADMAP-ARCHIVE.md#aa37--a-clause-runs-whole-or-is-dropped-and-named)
- ✅ [**AA38 — A range at a json path failed or compared the wrong values**](docs/ROADMAP-ARCHIVE.md#aa38--a-range-at-a-json-path-failed-or-compared-the-wrong-values)
- ✅ [**AA39 — Clauses at the edge of what they take**](docs/ROADMAP-ARCHIVE.md#aa39--clauses-at-the-edge-of-what-they-take)
- ✅ [**AA40 — A failed dial ended requests a peer was running**](docs/ROADMAP-ARCHIVE.md#aa40--a-failed-dial-ended-requests-a-peer-was-running)
- ✅ [**AA41 — A member that lost its shard map was taken for a stranger**](docs/ROADMAP-ARCHIVE.md#aa41--a-member-that-lost-its-shard-map-was-taken-for-a-stranger)
- ✅ [**AA42 — A test could talk to another test's node**](docs/ROADMAP-ARCHIVE.md#aa42--a-test-could-talk-to-another-tests-node)
- ✅ [**AA43 — A member that was stopping could take a stranger in**](docs/ROADMAP-ARCHIVE.md#aa43--a-member-that-was-stopping-could-take-a-stranger-in)
- ✅ [**AA44 — A first step between nodes that failed was not tried again**](docs/ROADMAP-ARCHIVE.md#aa44--a-first-step-between-nodes-that-failed-was-not-tried-again)
- ✅ [**AA45 — The cluster's state is worked out in one place**](docs/ROADMAP-ARCHIVE.md#aa45--the-clusters-state-is-worked-out-in-one-place)
- ✅ [**AA46 — The terms of a text column are read together**](docs/ROADMAP-ARCHIVE.md#aa46--the-terms-of-a-text-column-are-read-together)
- ✅ [**AA47 — One path writes to an index**](docs/ROADMAP-ARCHIVE.md#aa47--one-path-writes-to-an-index)
- ✅ [**AA48 — A bulk's local and forwarded shares are written at once**](docs/ROADMAP-ARCHIVE.md#aa48--a-bulks-local-and-forwarded-shares-are-written-at-once)
- ✅ [**AA49 — The write stream reads its body in one place**](docs/ROADMAP-ARCHIVE.md#aa49--the-write-stream-reads-its-body-in-one-place)
- ✅ [**AA50 — A small bulk is routed on the thread that has it**](docs/ROADMAP-ARCHIVE.md#aa50--a-small-bulk-is-routed-on-the-thread-that-has-it)
- ✅ [**AA51 — A search and its stream are asked in one place**](docs/ROADMAP-ARCHIVE.md#aa51--a-search-and-its-stream-are-asked-in-one-place)
- ✅ [**AA52 — The request gate classifies a request once**](docs/ROADMAP-ARCHIVE.md#aa52--the-request-gate-classifies-a-request-once)
- ✅ [**AA53 — A node listens on every address it is given**](docs/ROADMAP-ARCHIVE.md#aa53--a-node-listens-on-every-address-it-is-given)
- ✅ [**AA54 — The notes on a long query took the square of their number**](docs/ROADMAP-ARCHIVE.md#aa54--the-notes-on-a-long-query-took-the-square-of-their-number)
- ✅ [**AA55 — A limit on the clauses of a query**](docs/ROADMAP-ARCHIVE.md#aa55--a-limit-on-the-clauses-of-a-query)
- ✅ [**AA56 — What the grammar could not read was noted without a limit**](docs/ROADMAP-ARCHIVE.md#aa56--what-the-grammar-could-not-read-was-noted-without-a-limit)
- ✅ [**AA57 — A long phrase and a large regex are several clauses**](docs/ROADMAP-ARCHIVE.md#aa57--a-long-phrase-and-a-large-regex-are-several-clauses)

### AA58 — A prefix, a range and a regex hold a bit for every document

📋 **Planned; not needed for 0.4.0.** A prefix, a text range and a regex each note the documents they match in a set of one bit for every document of the segment, and all of a query's are
held at once. So a clause grows with the index, where a word does not: on one node with 4 shards and ten million small documents, 1,024 prefixes in one query took 1 GB, and 0.18 s. A merge stops at
ten million documents in a segment, so four times that is the most, some 5 GB on 4 shards. It was so before [AA55](docs/ROADMAP-ARCHIVE.md#aa55--a-limit-on-the-clauses-of-a-query), without a limit on their number.
A query of a few prefixes does not notice.

- **To decide:** counted for what they take, as a phrase is ([AA57](docs/ROADMAP-ARCHIVE.md#aa57--a-long-phrase-and-a-large-regex-are-several-clauses)), a query that runs today is refused once
  the index has grown. Joining the ones that stand side by side in one `OR` into one set keeps the memory flat instead, and gives up that a document matching two of them ranks above one matching one.
- **With it:** each shard builds a query's patterns for itself, one after another. 68 of the largest took 20 s, and 1,024 of the slowest would take about a minute, by what a hundred of them took. Building
  each once for the node would divide the work and the memory by its shards.

- ✅ [**AA59 — An RPM upgrade replaces an edited configuration**](docs/ROADMAP-ARCHIVE.md#aa59--an-rpm-upgrade-replaces-an-edited-configuration)

### AA60 — A file that grows with every commit

📋 **Planned; not needed for 0.4.0.** An index's redb file grows as documents arrive, and a commit that makes it longer takes about a third longer than one that finds free pages in it: a
write stream (batches written one after another) of 60,000 documents ran at 64,000 documents/s into a growing file and 84,000 into one with room, on XFS.

It was so in 0.3.11 too, at 62,000 and 78,000. What changed with [F13](docs/ROADMAP-ARCHIVE.md#f13--one-redb-file-per-index-in-the-indexs-directory) is where the room is: a shard's one file lent a new index what the
others had left free, and now each index has its own. So right after a large load of other indexes 0.3.11 wrote a new one at 91,000/s in a stream and 66,600/s in bulks of 50, and this code writes it at
65,700 and 58,800; on an empty node, and into an index that keeps growing, the two are alike.

- **Measured 2026-12-28:** zeros written just ahead of redb, in steps of 256 KB to 8 MB, make a stream 32% faster, single writes 10% and bulks of 50 14%, for 7% more bytes. Space only reserved
  (`fallocate`) gives 2 to 5%. It cannot help on a copy-on-write file system (btrfs, ZFS, APFS), where each write takes new space.
- **Only if [F14](#f14--a-write-flushed-to-a-log-its-pages-later) is not built:** with a log no write waits for this file.

**The checks of 2026-12-28, at `83dcd8e`.** The cluster suite with two (81 checks, two skipped), three (89) and four nodes (89), none failed. Data of the 0.3.11 image opened after a stop, after a kill
under load (50,040 acknowledged documents, none missing), and by a cluster upgraded one node at a time. The DEB and the RPM of the 0.3.11 release upgraded to this code: 54 checks each, all passed for the DEB, and for the RPM since [AA59](docs/ROADMAP-ARCHIVE.md#aa59--an-rpm-upgrade-replaces-an-edited-configuration). Against the 0.3.11
image on XFS, four rounds in alternating order, medians:

| Load | 0.3.11 | this code | |
|---|---|---|---|
| one node, single writes | 2,610/s | 2,492/s | −4.5% |
| one node, bulk of 4,000 | 268,130 docs/s | 269,130 docs/s | +0.4% |
| one node, two words and sorted, 10 hits | 7,252/s, 7,674/s | 7,213/s, 7,808/s | −0.5%, +1.7% |
| one node, one word, 10 hits | 19,362/s | 18,506/s | −4.4% |
| one node, a count, an id | 31,486/s, 29,463/s | 29,646/s, 27,678/s | −5.8%, −6.1% |
| three nodes, bulk of 1,000, one client and six | 65,250, 133,125 docs/s | 84,875, 184,375 docs/s | +30%, +38% |
| three nodes, bulk of 50, six clients | 9,450 docs/s | 17,431 docs/s | +84% |
| three nodes, single writes | 1,254/s | 1,901/s | +52%, +22% at least in any round |
| three nodes, searches | 8,800/s, 846/s, 740/s | 8,606/s, 828/s, 734/s | −1% to −2% |

The lightest requests lost some 6%, in two steps of about 3%: the guard that keeps web pages off a node without keys ([Z1](docs/ROADMAP-ARCHIVE.md#z1--a-web-page-cannot-use-a-node-without-keys)), and between
`41e1d9f` and `1edbc38`, not looked into. It is two millionths of a second for a request, and does not show on heavier ones.

- ✅ [**AA61 — A write stream wrote 400 documents at a time**](docs/ROADMAP-ARCHIVE.md#aa61--a-write-stream-wrote-400-documents-at-a-time)
- ✅ [**AA62 — A very large index read its record of free pages back with every commit**](docs/ROADMAP-ARCHIVE.md#aa62--a-very-large-index-read-its-record-of-free-pages-back-with-every-commit)
- ✅ [**AA63 — An open index kept an entry for every file it had deleted**](docs/ROADMAP-ARCHIVE.md#aa63--an-open-index-kept-an-entry-for-every-file-it-had-deleted)
- ✅ [**AA64 — Every commit opened every segment again**](docs/ROADMAP-ARCHIVE.md#aa64--every-commit-opened-every-segment-again)
- ✅ [**AA65 — A node was killed before it had to be done stopping**](docs/ROADMAP-ARCHIVE.md#aa65--a-node-was-killed-before-it-had-to-be-done-stopping)

### AA9 — The shell reads the command line's grammar

📋 **Planned**, the client part of [N17](#n17--smaller-items-filed-so-they-are-not-lost). The shell is a second
grammar, and has fallen behind: no `keys`, `tenants`, `groups`, `mcp` or `studio`, no `--limit`,
`--min` or `--values` on `search`, unknown flags read as query text or passed over, and the spacing
inside a quoted phrase lost. AA1 closed the case that could delete an index; `delete`'s rules still stand
in both (`DeleteLine::parse` and the command line's own). **Change:** as N17 says, `try_parse_from` on
the same clap types, one `execute` for both, the completion words taken from the grammar, and the
tail of the line kept as typed for a query. About 500 lines gone.

### AA10 — The large files, split in commits that only move code

📋 **Planned**, right after the release. A commit that moves code changes nothing else, so it can be
reviewed as one, and `git blame` still finds the line. It widens
[N16](#n16--the-split-of-orchestratorrs), which was last in its order: three of its modules do not depend on
N15's engine, and can go first.

| File | Lines | Into |
|---|---|---|
| `node/orchestrator.rs` | 7,925 | `placement`, `schema_cache`, `worker_pool` now; `catalog`, beside `node/listing.rs`; `canvass` after N11; `write_path` after N15's bulk half; `engine` after its node half; then `schema_authority` and `lifecycle` |
| `auth.rs` | 4,508 | `role`, `key`, `scope`, `config`, `managed_file`, `load`, `ring`, `reload`, `keygen` |
| `store.rs` | 4,464 | `tables`, `index_file`, `open`, `write`, `commit`, `recovery`, `warmup`, `clear`, `tantivy_schema`, `schema_store` |
| `tenants.rs` | 3,198 | `key_admin/`: `types`, `store`, `file`, `policy` |
| `query.rs` | 2,828 | `rewrite`, `discard`, `prepare` |
| `sdk.rs` | 2,771 | `auth`, `transport`, `stream`, `admin`, `keys`, `types` |
| `search.rs` in storage | 2,640 | `plan`, `collect`, `resolve`, `fetch`; `reader`, `stats` and `json_paths` beside it |
| `config.rs` | 2,256 | `model`, `derived`, `load`, `validate`, `psk`, `sample` |
| `main.rs` | 1,369 | `cli` and `banner` first, as plain moves; then `shutdown`, `serve`, `startup` |

`main.rs`'s `run` is one function of about 1,070 lines of code, and two things in it are held by its order
alone: the data directory's lock has to live until it returns, and the coordinator, the shards,
their registration, the worker pool, the actor and the swarm have to start in that sequence. A
`build_node` that consumes what it is given and returns the finished node puts that in the types.

### AA13 — The copies AA4 to AA8 left

📋 **Planned, after the release.** What the review listed under those items as structure or cost: each works,
and is written twice or does more than it has to. (reported) but where marked.

*MCP and the SDK.*

- One struct for what a search asks, filled in once: the two MCP searches and the two HTTP handlers each
  fill in the retry with whole documents, the suggestions for a missing field, and "an argument wins
  over the inline clause".
- `describe_index` lists every index to find one, `get_catalog_stats` returns every field of every index
  as totals, and `validate_query` can read the schema twice.
- [N14](#n14--typed-boundaries-the-wire-the-errors-the-index-name)'s shared types gain `RateLimits`,
  `AnswerShape`, the key, tenant and group views, `MetricsSpec` and `GrepSpec`.

*Key files.*

- One change builds the key ring four times (checked): twice in a load, and again when the watcher sees
  the node's own write. Validation can return the ring it built, and the watcher skip what is loaded.
- The reads and the fsync of a change run on the async runtime (checked). `spawn_blocking`, as the system
  store's do.
- What a caller may grant is decided partly in the routes, partly in the store. One module, `policy`.
- A scope entry no index can match is a warning; refuse it once a release has said so.

*Routes.*

- What a route is, is decided in six places: the route table, the door's class, the operator's list, the
  health path, the open OAuth paths and the audit's roll-up. A column in the table, which its test
  then covers.
- A key without a list of indexes builds one to be asked about on every request (checked). The route table scanned two or three
  times and the audit record built in three places are done ([AA52](docs/ROADMAP-ARCHIVE.md#aa52--the-request-gate-classifies-a-request-once)).
- `if_match`, `audited_json` and `change_everywhere` live with one feature and serve four.

*Storage.*

- The id of a hit is found two ways: a search and a delete by query read a batch of terms at once
  ([AA46](docs/ROADMAP-ARCHIVE.md#aa46--the-terms-of-a-text-column-are-read-together)), and a grep reads the document.
- Stored rows have four readers, and grep's never grows the index's cache. One, with the deadline, the
  dictionary and the cache in it.
- Parse, note what was dropped, decide whether anything is left: written five times, and `validate_query`
  can note what the search does not. One plan, which all five read.
- A listing opens a closed index twice and registers every analyzer to read field names; a first open
  reads it up to three times.
- An unsortable field is an `io::Error`, and our own refusals print "Syntax Error". `InvalidQuery` and
  `NotSortable`.
- `apply_batch_attempt` is 531 lines, with states that cannot be: an enum for a put and a delete, the
  stages as functions, and O5's loop.
- `compact.rs` has copies of storage's table names, dictionary and row copy. They are the storage format,
  and belong there.

---

## Delivered work, in the archive

Delivered work is in [docs/ROADMAP-ARCHIVE.md](docs/ROADMAP-ARCHIVE.md), kept in full. Where an item of a group still open
was delivered, its stub stands above in its place; these groups were delivered whole:

- ✅ [**J. Phase 18 — Field types: Facet and JSON**](docs/ROADMAP-ARCHIVE.md#j-phase-18--field-types-facet-and-json--done) — J1–J3, J2 and J3 built as P5
- ✅ [**L. Post-0.3.4 review — preparing the next cycle**](docs/ROADMAP-ARCHIVE.md#l-post-034-review--preparing-the-next-cycle--done) — L1–L20
- ✅ [**M. The 0.3.5 goal set — multi-tenant exposure**](docs/ROADMAP-ARCHIVE.md#m-the-035-goal-set--multi-tenant-exposure--done) — M0–M8
- ✅ [**P. Post-0.3.7 features**](docs/ROADMAP-ARCHIVE.md#p-post-037-features--done) — P1–P7
- ✅ [**Q. Post-0.3.8 features**](docs/ROADMAP-ARCHIVE.md#q-post-038-features--done) — Q1–Q2
- ✅ [**S. Delete by query**](docs/ROADMAP-ARCHIVE.md#s-delete-by-query--done) — S1
- ✅ [**T. OAuth for MCP clients**](docs/ROADMAP-ARCHIVE.md#t-oauth-for-mcp-clients--done) — T1
- ✅ [**K. Phase 19 — Field metrics: min and max**](docs/ROADMAP-ARCHIVE.md#k-phase-19--field-metrics-min-and-max--done) — K1–K3
- ✅ [**U. Post-0.3.9 features**](docs/ROADMAP-ARCHIVE.md#u-post-039-features--done) — U1–U3
- ✅ [**W. Mixed-workload review**](docs/ROADMAP-ARCHIVE.md#w-mixed-workload-review--done) — W1–W7
- ✅ [**X. Stored documents, compressed**](docs/ROADMAP-ARCHIVE.md#x-stored-documents-compressed--done) — X1–X2
- ✅ [**Y. Indexing posture — code, substrings, regex and JSON**](docs/ROADMAP-ARCHIVE.md#y-indexing-posture--code-substrings-regex-and-json--done) — Y1–Y10

The archive also holds the original write-up of every delivered phase, the measurements, and the settled decisions:
what the affinity flags cost, what the audit trail costs, the non-goals recorded so they are not re-litigated, and the
questions asked and answered.
