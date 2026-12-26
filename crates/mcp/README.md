# CameoDB MCP Server

Model Context Protocol (MCP) server implementation for CameoDB, enabling AI agents to efficiently search and explore indexed datasets.

## Overview

The `cameodb_mcp` crate provides a standards-compliant MCP server that exposes CameoDB's search capabilities as tools for AI agents. It implements the [Model Context Protocol](https://modelcontextprotocol.io) specification, negotiating `2025-06-18` by default and accepting `2025-03-26` and `2024-11-05` from clients that ask for them, over Streamable HTTP and the legacy HTTP+SSE transport.

This is the caller-facing reference — the tools, the paging rules and the query syntax an agent composes. For the operator's side — enabling and securing the endpoint, and shaping an index for agent use — see [docs/MCP.md](../../docs/MCP.md).

### Architecture

- **Shared-Port Design**: MCP endpoints are nested under `/mcp` in the main CameoDB HTTP server
- **No Separate Process**: Runs in the same binary as CameoDB, sharing the same `AppState` and actor system
- **Transport**: Streamable HTTP (2025-03-26+) on `/mcp`, plus legacy HTTP+SSE (2024-11-05) for already-configured clients
- **Protocol**: JSON-RPC 2.0, negotiated at `initialize` — `2025-06-18`, `2025-03-26`, or `2024-11-05`
- **Session Management**: Automatic session registry; idle timeout, cap and keep-alive are set under `[mcp]` (defaults: 30 minutes, 1024 sessions, 15 seconds)
- **Processing**: `POST /mcp` answers on its own response; the legacy transport answers `202` and sends the result over its SSE stream

### Key Features

- ✅ **6 MCP Tools** for search, metadata, and query validation
- ✅ **1 MCP Prompt** (`cameodb-orchestrator`) — universal data retrieval & orchestration skill injected into agent context
- ✅ **5 Resource URIs**: the query syntax, the index catalogue, and one index, its schema or its statistics
- ✅ **Field-Type-Aware Query Validation** with syntax reference
- ✅ **Federated Search** across multiple indexes
- ✅ **Per-Index Field Projection** for efficient data retrieval
- ✅ **Read-Only Operations** (all tools are annotated as `readOnlyHint: true`)
- ✅ **MCP Spec Compliant** (2025-06-18, negotiable down to 2024-11-05) with proper SSE event handling
- ✅ **Automatic Session Cleanup**, idle timeout configurable under `[mcp]` (default 30 minutes)
- ✅ **Self-Contained Schema Discovery** — `describe_index` says what each field type and tokenizer can do

### Self-Contained Discovery

CameoDB is designed as a self-contained document store where indexed fields, schemas, and data types drive automatic agent adaptation. When new indexes are created or fields evolve, the MCP tools **automatically reflect the changes** — no configuration or manual updates needed.

**Optimized Schema Responses:**
Schema and field structures are optimized to return only relevant information for AI clients to build effective queries. The schema is delivered once, by the discovery tools; the operational tools (`validate_query`, `search_index`) describe only the fields a query names. Responses focus on:
- `field_names` (from `list_indexes`): Every field name, for choosing an index
- `fields` (from `describe_index`): Per-field type, tokenizer, and what a query can do with it
- `field_defaults` (from `describe_index`): The value each per-field flag takes unless a field says otherwise; a field carries a flag only where it differs
- `query_hints` (from `describe_index`): `types`, per field type present the operators it supports, and `caveats`, per operator what changes its result, once
- `tokenizer_hints` (from `describe_index`): One entry per tokenizer present, saying how it matches a value — case, stemming, diacritics
- Essential statistics and metadata (for context)

**Agent workflow (no prior knowledge required):**

1. **`list_indexes`** → Discover all indexes: name, description, document count and field names
2. **`describe_index`** → Deep-dive into a specific index: field definitions, types, stats, `fields` array, and the `query_hints` and `tokenizer_hints` sections
3. **`search_index`** → Construct queries using the field names and operators learned from the schema
4. **`validate_query`** *(optional)* → Parse a query with the same parser a search uses: whether it parses, where it fails, the form the engine will actually run, and which clauses can never match. Also "did you mean?" corrections for unknown fields, and the full syntax reference when called with no arguments

Each `fields` entry from `describe_index` carries the `searchable`, `sortable`, `returned`, `default_search` and `shadow` flags that decide whether a field can be queried, sorted and projected — written only where they differ from `field_defaults`, since on a wide index the same five values on every field were a fifth of the description — `query_hints` names the operators each type supports, and `tokenizer_hints` says how each tokenizer matches. `describe_index` with `fields` describes only the ones named, with the hints their types need. The hints are rendered from [`src/syntax.rs`](src/syntax.rs), so they cannot disagree with the reference.

This means an agent goes from knowing nothing to a well-formed query in three calls: `list_indexes` to choose, `describe_index` to learn its fields and their operators, `search_index` to ask.

## MCP Tools

All tools follow MCP naming conventions (verb-first `snake_case`) and include a display name in both places a client looks for one — the top-level `title` and `annotations.title` — plus property descriptions and annotations.

Every tool is annotated `readOnlyHint: true` and `openWorldHint: false`. The closed world is deliberate: these tools reach nothing but the indexes of the node's cluster, and documents arriving in them from external ingestion does not change what the tool interacts with. `destructiveHint` and `idempotentHint` are absent because the spec reads them only on tools whose `readOnlyHint` is false; a test requires them the moment a tool is added that is not a read.

Every tool takes the arguments listed below and no others. Each `inputSchema` says `additionalProperties: false`, and a call carrying an argument its tool does not take is refused by name rather than run without it — a misspelled `limit` would otherwise return the default ten hits and read as the whole answer. Tools whose arguments are all optional may be called with `arguments` omitted entirely.

Bounds are advertised where they are enforced: the search tools carry a `maximum` on `limit` and `minItems`/`maxItems` on `indexes`, taken from the node's own configuration. Read them from `tools/list` rather than from this page — an operator may have set the ceiling lower than the default.

### How a tool result arrives

A successful call returns its result as the serialized JSON of a single text block in `content`:

```json
{
  "result": {
    "content": [
      {
        "type": "text",
        "text": "{\"total_hits\":3,\"limit\":2,\"offset\":0,\"columns\":[\"title\",\"year\"],\"rows\":[[\"…\",2021],[\"…\",2019]]}"
      }
    ],
    "isError": false
  }
}
```

**One shape, for every client.** The negotiated protocol revision does not change it, and neither
does the `MCP-Protocol-Version` header: `2025-06-18`, `2025-03-26`, `2024-11-05` and the legacy
HTTP+SSE transport all receive the response above.

CameoDB does not use `structuredContent`, and advertises no `outputSchema`. Structured content is
an optional feature, and opting into it is not free: the spec asks a tool that returns structured
content to *also* serialize it into a text block, so a result would travel twice in every message —
measured at 1038 bytes against 520 for a two-hit search — and an agent's context is the scarce
resource.

Sending *only* `structuredContent` is not an option either, which earlier versions learned the hard
way. A client's revision states which spec it speaks, not which part of a result it reads, and
several hosts negotiate `2025-06-18` while rendering `content` alone. Those clients received an
empty array and reported that nothing matched — indistinguishable from a query that genuinely
matched nothing. No header or capability distinguishes them (MCP's client capabilities are `roots`,
`sampling`, `elicitation` and `experimental`), so the only channel that is always read is the one
always populated.

`outputSchema` is absent for the same reason and not separately: advertising one obliges the server
to return conforming structured results, so a schema without them would be a promise to any client
that validates it that could not be kept. `inputSchema` is unaffected and still enforced on every
call.

**A failure travels the same way**, with `isError` set and prose in place of the serialized result,
because a failure is a message rather than data:

```json
{
  "result": {
    "content": [{"type": "text", "text": "limit 20000 is above the maximum of 10000; ..."}],
    "isError": true
  }
}
```

So: read `content[0].text` either way, and let `isError` decide whether to parse it as the result
or read it as an explanation.

### 1. `search_index`

Execute full-text search on a single CameoDB index.

> **CRITICAL ANTI-HALLUCINATION RULE FOR AGENTS:**
> When answering questions based on CameoDB results, you MUST use ONLY the exact data returned by this tool. Do NOT combine database results with your own prior knowledge. If the index returns partial or incomplete information, state exactly what was found and nothing more. NEVER invent or hallucinate fields or values not explicitly present in the query results.

**Error Handling:**
- A query whose clause was dropped fails, naming the clause — results that would answer a different question are never returned
- An error naming a missing field carries up to ten field names that resemble it, with their types, or points at `describe_index` when none do
- Zero results carry a `_warning` naming what narrowed the query — a phrase, an `AND`, a required `+clause` or an exclusion — or a value that a whole-value field (`string`, or `text` under `raw`) does not hold as written, with spellings to try. A query of bare terms gets none, since they are ORed and were never narrowed

**Parameters:**
- `index` (string, required): Name of the CameoDB index to search
- `query` (string, required unless `queries` is given): Search query string. See [CameoDB Query Syntax Reference](#cameodb-query-syntax-reference); the tool's own description carries a summary, and `validate_query` returns the full reference.

  **Default search fields**: a query with no `field:` prefix searches only `text`, `string` and `json` fields. Numeric, date, boolean, ip and facet fields must be named explicitly.

  **Dropped clauses**: a clause the engine cannot interpret is dropped and whatever is left runs, which widens a conjunction, narrows a disjunction, disables a negation, and matches nothing at all when the dropped clause was the only one. This tool fails rather than returning those results, naming the clause it could not use.
- `limit` (integer, optional): Maximum number of results to return, up to the node's configured ceiling (`[security.limits] max_search_limit`, 10000 by default). The tool's own `inputSchema` carries that number as its `maximum`, so read it there rather than assuming the default. Pass `0` for count-only mode (returns `total_hits` without document data). If omitted, what the operator set for the index applies, else the node's `[search] default_search_limit`, 10 unless changed. A larger value is refused, whether it arrives as this argument or as an inline `limit` modifier in the query.
- `offset` (integer, optional): How many hits to skip before the first one returned. With `limit` as the page size, page N is `offset = N * limit`; there are more results when `offset` plus the hits returned is below `total_hits`. Defaults to 0. **The ceiling applies to `offset + limit`**, not to either alone: the engine fetches the whole window from the front of every shard and takes the page after merging them, so a deep page costs what a large limit costs and is refused the same way. An offset at or past `total_hits` is answered with an empty page and a `_warning` saying so, rather than an error — see [Paging](#paging).
- `fields` (array of strings, optional): Field names to include in results (field projection), which makes the answer a table — see **Returns**. Name `_score` to get the relevance score. `["*"]` asks for whole documents where the operator set fields for the index.
- `array` (integer, optional): Most elements kept of each array in a hit — the first ones, in stored order, at any depth, unless `matches` leads a cut array with the elements the query matched. If omitted, the node's `[search] default_array_limit` applies (1000 by default); a value past `[security.limits] max_array_limit` (100000 by default, advertised as the schema's `maximum`) is refused, as this argument or as an inline `array` modifier. A hit that lost elements carries `_truncated_arrays`, naming each shortened array by its path with the length it had. `0` returns the lengths without the elements.
- `matches` (boolean, optional): Whether an array that `array` cuts leads with the elements the query matched — those first, in stored order, then the rest of the cap from the others. The hit then carries `_matched_elements`, naming each such array by its path with the stored positions of the elements that lead it; with `array` 0, the positions alone. An array that is not cut keeps its stored order. If omitted, the node's `[search] match_elements_first` applies, which is on by default; `false`, or an inline `matches off`, keeps every array's head.
- `chars` (integer, optional): Most characters kept of each string in a hit — the first ones, at any depth; `id` and the `_`-prefixed metadata stay whole. A hit that lost characters carries `_truncated_strings`, naming each shortened string by its path with the length it had, as `_truncated_arrays` names arrays. Also inline as `chars N`. If omitted, strings are returned whole. With `fields` naming a long text field, `chars` returns short values whole and the head of long ones — on a code index, a function's text in the same call that finds it.
- `queries` (string, object, or array of them; optional): Several searches in one call, at most 20, run concurrently. An entry is a query string, or an object with its own `query` and any of `index`, `limit`, `offset`, `fields`, `sort`, `array`, `chars`, `matches`, `metrics`, `grep`; what it leaves out is taken from the call's own arguments, so shared `fields` are written once. A list is answered as `results`, one answer per search in the order given, each as a single search would answer it with its `query` first; a search that fails has `{"query", "error"}` in its place and the others still answer. A single string or object, without a list, is answered as one search. The searches share the byte allowance of one answer, and each counts against a rate limit as one search. Give `query` or `queries`, not both.
- `sort` (object, optional): Sort results by a field — the same object `search_across_indexes` takes per index. Takes precedence over an inline `sort` clause in the query.
  - `field` (string, required): Field name to sort by (u64, i64, f64, date, or text/string for alphabetic sort)
  - `order` (string, optional): `asc` or `desc` (defaults to `asc`)

- `metrics` (object, optional): figures over every match, not the page. `min` and `max` list numeric or date fields whose lowest and highest value to answer; `values` lists string, boolean, numeric or date fields whose most frequent values to answer, each with its count, `top` of them (1 to 1000, 10 by default)
- `grep` (object, optional): keep only the matches whose stored text a regular expression finds, and answer the matching lines as `_grep`. The index needs a `trigram` column of the field to find candidates; without one the call is refused, saying what to declare. `field` and `pattern` are required; `case_sensitive` is off by default. A node verifies a bounded number of candidates per shard and says `partial` when it stopped there

**Returns:** `total_hits`, the count of everything that matched, and the hits in rank order. With `fields` they come as a table — `columns` naming the fields in the order asked, then any metadata a hit carries (`_grep`, `_truncated_arrays`, `_truncated_strings`, `_matched_elements`), and `rows`, one array per hit in that order, `null` where a hit lacks a column:

```json
{"total_hits": 5, "limit": 10, "offset": 0,
 "columns": ["path", "symbol", "line_from"],
 "rows": [["crates/storage/src/search.rs", "storage::search::HybridStore::walk_keys", 870],
          ["crates/server/src/node/shard.rs", "server::node::shard::MicroshardActor::handle_fetch_docs", 2141]]}
```

Without `fields`, `hits` holds the whole documents, which differ in the fields they hold. `limit` and `offset` are the window as it was honoured — an inline clause or the node's default where no argument was given. `defaults_applied` names the arguments the call left out and the operator set for this index — `["fields", "chars"]` — and yours replaces any of them; `note` is the operator's line on the index, said once in a call of several searches. See [Setting what an index answers](../../docs/MCP.md#setting-what-an-index-answers). `grep`, `metrics`, `errors` (shards that could not be read) and `_warning` appear when they apply. `_score` is returned only when named in `fields`, rounded to three significant digits: the order already ranks the hits. A grep's matching lines come as `_grep: [[line, text], …]`.

This is the agent's shape of the HTTP answer, cut to what an agent acts on: the names of the fields once rather than on every hit, and none of the engine's own account — per-stage timings, the schema thumbprint, shard counts, `took_ms`, `hits_returned` — which `POST /api/{index}/search` still returns in full. On code-search answers the table and the cut together are 57% of the size of the same answer with every key on every hit.

A hit can be large on its own: one field of a threat-intelligence record may hold hundreds of thousands of addresses. Each array is capped at `array` elements before the hit leaves the shard, so `_truncated_arrays` — `{"string_ipv4": 312455}` — is the signal that a field is longer than what came back. A cut array leads with the elements the query matched, and `_matched_elements` — `{"string_ipv4": [250000]}` — gives their stored positions, so the evidence for a hit is in the hit however long the field. Ask again with a larger `array` for more, or project the field away with `fields` if it is not needed.

A response larger than the largest single message the node is configured to carry — its HTTP body size, 128 MB by default, overridable as `[limits] max_response_bytes` — is trimmed to fit and carries `_truncated: true`, `_omitted_hits: N` and a `_warning` naming the figure it hit. The hits returned are the highest ranked, in order; `total_hits` still reports everything that matched. Treat the flag as instruction to narrow the query rather than reading the trimmed set as the whole result.

**Example:**
```json
{
  "name": "search_index",
  "arguments": {
    "index": "papers",
    "query": "machine learning AND year:[2020 TO 2024]",
    "limit": 10,
    "fields": ["title", "author", "year"]
  }
}
```

Several searches in one call, sharing a projection and showing up to 2,000 characters of each element's text:
```json
{
  "name": "search_index",
  "arguments": {
    "index": "clickhouse",
    "fields": ["path", "name", "line_from", "text"],
    "chars": 2000,
    "queries": [
      "name_parts:reverse AND path:src/Functions/* AND NOT unit_type:end",
      {"query": "path:tests/queries/0_stateless/* AND path_text:reverse", "fields": ["path"], "limit": 20}
    ]
  }
}
```
answers `{"results": [{"query": "name_parts:reverse …", "total_hits": 9, "columns": […], "rows": […]}, {"query": "path:tests/…", …}]}`.

### 2. `search_across_indexes`

Execute federated search across multiple CameoDB indexes with optional per-index field projection. Searches execute **concurrently** across all specified indexes, and results are merged into a single ranked list.

> **CRITICAL ANTI-HALLUCINATION RULE FOR AGENTS:**
> When answering questions based on CameoDB results, you MUST use ONLY the exact data returned by this tool. Do NOT combine database results with your own prior knowledge. If the index returns partial or incomplete information, state exactly what was found and nothing more. NEVER invent or hallucinate fields or values not explicitly present in the query results.

**Error Handling:**
- One query string is applied to every index, so a dropped clause affects the whole merge; the call fails rather than returning partial results
- An error naming a missing field names those of that index that resemble it
- An index that fails for another reason is named in `errors` while the others answer; the call fails when none answered

**Parameters:**
- `indexes` (array, required): The indexes to search, at least one and at most 20. Naming the same index twice is refused rather than searched twice — each mention would be counted separately, reporting more documents than the index holds. An entry is **either a bare index name** (`"papers"`) or an object naming one, and the two mix freely; use the bare form unless the index needs a projection of its own. The object form takes:
  - `index` (string, required): Name of the CameoDB index
  - `fields` (array of strings, optional): Fields to include from this index
  - `sort` (object, optional): The order of the answer. The answer is one list, so every index must be given the same `sort`; different ones are refused. It is shorter written once in the query (`sort year:asc`). For an order of each index's own, call `search_index` with `queries`
    - `field` (string, required): Field name to sort by (u64, i64, f64, date, or text/string for alphabetic sort)
    - `order` (string, optional): `asc` or `desc` (defaults to `asc`)
- `query` (string, required): Search query applied to all specified indexes
- `limit` (integer, optional): Maximum total results across all indexes, up to the node's configured ceiling — see `search_index` above. Pass `0` for count-only mode (returns `total_hits` without document data). If omitted, the node's default, 10 unless changed.
- `offset` (integer, optional): How many hits to skip, applied **once, to the merged order** — so page N of a federated search is page N of the combined result, not page N of each index. Each index is asked for `offset + limit` hits from the front and the skip happens after the merge; the same ceiling bounds the sum. Defaults to 0.
- `array` (integer, optional): Most elements kept of each array in a hit, the same for every index — see `search_index` above.
- `chars` (integer, optional): Most characters kept of each string in a hit, the same for every index — see `search_index` above.
- `matches` (boolean, optional): Whether a cut array leads with the elements the query matched, the same for every index — see `search_index` above.

**Returns:** Combined results merged by relevance score (or by the sort field if specified). Each hit includes an `_index_source` field indicating its origin index. When every index named has `fields` (its own, or an inline `return`), the answer is one table as on `search_index`, `_index_source` its first column; otherwise the merged `hits` are whole documents. Fields the operator set for an index count as its own. `defaults_applied` is by index here, `*` naming the one `limit`, and the operator's notes come as `notes` by index, or as `note` where all have the same. Per-index results are not duplicated, keeping token usage proportional to the limit.

**Example:**
```json
{
  "name": "search_across_indexes",
  "arguments": {
    "indexes": [
      {"index": "papers", "fields": ["title", "author"]},
      "books"
    ],
    "query": "rust programming sort year:asc",
    "limit": 20
  }
}
```

### 3. `describe_index`

Retrieve schema and statistics for a single CameoDB index.

**Parameters:**
- `index` (string, required): Name of the CameoDB index
- `paths_under` (string, optional): A json field, or a path inside one, whose paths to list in full
- `fields` (array of strings, optional): Describe only these fields, with the hints their types and tokenizers need. A name the index does not have is refused with the names it resembles. On a wide index this is a fraction of the whole description — four fields of the 52 in a code index are about 2 KB against 18 KB.

**Returns:** Complete field definitions, types, document count, size, metadata, and a `fields` array with per-field details, plus a `query_hints` section showing which operators work with each field type and a `tokenizer_hints` section saying how each tokenizer present matches a value.

Where the operator set them, `answer_defaults` gives the `fields`, `limit` and `chars` a search of this index uses when its call names none, and `note` their line on the index. `"hints": false` there means `query_hints` and `tokenizer_hints` are left out.

`description` appears on the index and on a field only when an operator wrote one. It is the one part of a schema that says what the data is rather than how it is shaped, so prefer it over anything a field name suggests; most indexes carry none, and its absence says nothing about them. See [Create/Update Index Schema](../../docs/API_REFERENCE.md#createupdate-index-schema) for how they are set. They are at most 512 and 200 characters unless `[mcp] max_index_description_chars` and `max_field_description_chars` say otherwise.

Each field is described by what a query can do with it, not by what its schema declares.
`searchable` is whether the built index can reach the field — a field declared after the index was
built is not, and matches nothing. `sortable` is whether the built index carries the column a sort
orders on: a numeric sort on a field that is not `sortable` fails, and a text sort on one returns
an approximate order. `returned` is whether a hit carries the field: every hit is read from the
document store, so every field is returned except a ghost, which is a search column only. The
schema's own declarations — `indexed`, `stored`, `fast`, `index_record_option` — are left out:
`stored: false` read as "hits do not carry this field" when they do, and the other two are what
`searchable` and `sortable` answer. `GET /api/{index}/_config` still reports them, since that is
the shape a schema is written back in. A flag is written on a field only where it differs from
`field_defaults` — `searchable: true`, `sortable: false`, `returned: true`, `default_search: false`,
`shadow: false` — so a missing flag is still an answer: the default.

`query_hints` has two parts. `types` gives, per field type present, what it is and the forms it
supports. `caveats` gives, per form, what changes its result — once, rather than under every type
that supports the form; a caveat true of only some of those types starts by naming them (`On text:
…`).

`tokenizer` names the field's analyzer (a `string` field reports `raw`), and `tokenizer_hints`
carries each one's rule once: whether case counts, whether a word finds its other forms, whether an
unaccented word finds an accented one. `raw`'s rule is the one most worth reading — a `string`
field matches its whole value in the case it was written, so a value in another case or a part of
one finds nothing.

A field marked `shadow` is the document identifier under the name the source data gave it. The value lives only in `id` and is not stored or indexed again under that name, so the field is a name in the schema rather than data in the index — and the name is applied to `id` in both directions. It is queryable despite being unindexed (`shadow_field:VALUE` on its own is the same key-value lookup as `id:VALUE`, and inside a larger query the reference is rewritten to `id` and runs against the search index), and every hit returns the identifier under the shadow name with no `id` field, so `searchable` alone answers neither what may be queried nor what may be projected.

**Example:**
```json
{
  "name": "describe_index",
  "arguments": {
    "index": "papers"
  }
}
```

**Response includes `fields`, `query_hints` and `tokenizer_hints`:**
```json
{
  "description": "Peer-reviewed papers, one document per paper.",
  "field_defaults": {
    "searchable": true,
    "sortable": false,
    "returned": true,
    "default_search": false,
    "shadow": false
  },
  "fields": [
    {
      "name": "id",
      "type": "text",
      "tokenizer": "raw"
    },
    {
      "name": "venue",
      "type": "string",
      "tokenizer": "raw",
      "description": "Venue as printed: NeurIPS, ICML, ACL ..."
    },
    {
      "name": "year",
      "type": "i64",
      "description": "Year of publication, not of submission.",
      "sortable": true
    }
  ],
  "query_hints": {
    "types": {
      "i64": {
        "about": "Signed 64-bit integer.",
        "supports": ["field:value", "field:value^N", "field:[low TO high]", "..."]
      },
      "string": {
        "about": "The whole value is one term, matched exactly: case, spaces and punctuation count ...",
        "supports": ["field:value", "field:/regex/", "field:pre*", "..."]
      }
    },
    "caveats": {
      "field:value^N": "Affects ranking only, never which documents match.",
      "field:/regex/": "Anchored at both ends, as in Lucene ..."
    }
  },
  "tokenizer_hints": [
    {
      "tokenizer": "raw",
      "matching": "The whole value is one term, matched exactly: case, spaces and punctuation count ..."
    }
  ]
}
```

### 4. `list_indexes`

List every CameoDB index this key can see, with enough about each to choose between them. **A new index appears here automatically** — no configuration needed.

On a cluster this, `describe_index` and `get_catalog_stats` describe what a search reaches: every node's part of an index, whichever node is asked. When a node does not answer, `_warning` says the answer is without its part.

**Parameters:** None

**Returns:** `indexes`, `total_indexes`, and the node that answered. One entry per index carrying `index`, its `description` where an operator wrote one, `document_count`, `field_count` and `field_names`. Enough to choose which index holds the answer; the field types, the `searchable`/`sortable`/`shadow` flags and the per-type `query_hints` come from `describe_index` on the one you pick. A listing that repeated `describe_index` for every index would spend most of an agent's context before it had chosen an index — on five indexes of fourteen fields it was 13.5 KB against 1.3 KB.

**Example:**
```json
{
  "name": "list_indexes",
  "arguments": {}
}
```

### 5. `validate_query`

Validate a CameoDB search query before running it, and get the full syntax reference — the
document the `cameodb://syntax` resource serves, for a client that does not read resources.

**Parameters:**
- `index` (string, optional): Index name for schema-aware field validation
- `partial_field` (string, optional): Partial field name for autocomplete suggestions
- `query` (string, optional): Query string to validate and analyze

**Usage patterns for agents:**
1. **No arguments**: Returns complete query syntax reference with operator-by-field-type compatibility matrix — the same document as the `cameodb://syntax` resource
2. **Index + query**: Runs the real parser. This is the only combination that can tell you whether the query parses — a query on its own gets a structural check that passes things like `title:` and `title:[2020 TO`, neither of which parse
3. **Index + partial_field**: Returns autocomplete suggestions matching available fields

An index alone returns a pointer to `describe_index`, which is where the field list lives. The
schema is read for validation and never echoed: on a wide index (hundreds of fields) a copy of it
is most of an agent's context.

**Returns:**
- `syntax_reference`: Full query syntax documentation — only on a call with no arguments
- `field_suggestions`: Autocomplete matches for partial field names
- `query_analysis`: The parser's verdict plus the structural pass — see below

**Example:**
```json
{
  "name": "validate_query",
  "arguments": {
    "index": "papers",
    "query": "titel:rust AND author:doe"
  }
}
```

**`query_analysis` fields** (present when `query` is given; `parses`, `syntax_errors`, `normalized_query` and `discarded_clauses` need `index` too):

| Field | Meaning |
|---|---|
| `parses` | `true` if the query is well-formed. `false` if not — `syntax_errors` says where. **`null` means it could not be checked**, not that it passed |
| `syntax_errors` | The parser's own messages, each with the position it reached |
| `normalized_query` | What the engine actually runs, after date, facet and prefix rewriting |
| `discarded_clauses` | Clauses that parse but can never match — unknown fields, non-indexed fields, unsupported constructs. Exactly what a search would drop |
| `warnings` | Structural findings, plus a line per syntax error. An unknown field with nothing similar gets one line pointing at `describe_index` and at the identifier lookup (`id`, or the shadow field) |
| `suggestions` | Field corrections, up to ten per unknown field, each with its type: `Unknown field 'titel'. Did you mean: title (text)?` |
| `field_hints` | `{field, type, hint}` per referenced field, where `hint` is a key into `hints`, and `matching`, how the field's tokenizer matches |
| `hints` | Each hint's text once — the operators a type supports, or the shadow rule |

Corrections are scored by the stronger of two similarities: word overlap (F1 over the
snake/dot/camelCase tokens, so `compile_date` finds `date_binary_compiled_on`) and
character-trigram Dice (so `titel` finds `title` and `riskscore` finds `sandbox_risk_score`).
Candidates below 0.25 are not offered. The same corrections are appended to a `search_index`
error naming a missing field.

A clause in `discarded_clauses` is the dangerous case: the search runs, returns results, and
answers a narrower question than the one asked. `search_index` refuses such a query outright;
validating first is how to find out why.

### 6. `get_catalog_stats`

Return totals over every index the key can see, and each of those indexes as `describe_index`
describes it. For one index, call `describe_index`: it carries the same figures.

**Parameters:** None

**Returns:** `total_indexes`, `total_documents`, `total_size_bytes`, `total_fields`, and `indexes`.
`_warning` says when a node of the cluster did not answer and its part is missing.

**Example:**
```json
{
  "name": "get_catalog_stats",
  "arguments": {}
}
```

## Paging

`limit` is the page size and `offset` is where the page starts, so page N is `offset = N * limit`.
Both search tools take them, and both are also writable inline — `title:rust limit 10 offset 20` —
which is how the bundled client and the REPL express them. An argument wins over the inline form.

Every response says what it ran with. There are more results while `offset` plus the number of
`rows` (or `hits`) that came back is below `total_hits`, which is the test to walk a result to its
end; `total_hits` counts what matched and is unaffected by either number.

Three things worth knowing before paging through a large result:

**The ceiling applies to `offset + limit`.** A page is served by asking every shard and every index
for the whole window from the front and taking the slice after merging them — the skip cannot be
pushed down, because all of a page may come from one source. So the node fetches `offset + limit`
hits however small the page is, a deep page costs exactly what a large limit costs, and
`[security.limits] max_search_limit` bounds the sum. `offset: 9990` with no `limit` is refused on a
node whose ceiling is 10000, because the default limit of 10 is counted too.

**A page needs an order to be a page of.** With a `sort` on a `sortable` field the order is total
and pages are consecutive slices of it. Without one the order is by relevance, which is stable for
one query against unchanged data but says nothing across writes — a document written between two
requests can shift everything after it. Neither is a snapshot: paging is not a cursor.

**Do not page through an approximate sort.** A sort on a text field with no fast column orders the
top `2 × limit` scoring candidates rather than everything that matched, and each page collects a
*different* set of candidates — so the pages are not slices of one order and cannot be assembled.
Such a response says so: `_approximate_sort` names the field, and `_warning` explains it.
`describe_index` reports `sortable: false` for the field beforehand.

Paging past the end is not an error. It returns empty `rows` (or `hits`) with `total_hits` intact and a
`_warning` naming the last offset that holds a document, so an empty page is never mistaken for a
query that stopped matching.

## MCP Resources

CameoDB exposes the query syntax reference and its indexes as MCP resources, via
`resources/list` and `resources/read`.

### Resource URIs

- `cameodb://syntax` — The full query syntax reference, the home of what the tool descriptions
  abridge; any key may read it, since it names no index
- `cameodb://indexes` — Every index: name, description, document count and field names, as
  `list_indexes` answers
- `cameodb://indexes/{index}` — One index, as `describe_index` answers
- `cameodb://indexes/{index}/schema` — Its fields, what a query can do with each, and the query
  hints; no counts and no tokenizer hints
- `cameodb://indexes/{index}/stats` — Its document count, size and field names, with the whole
  description under `stats`

**Example:**
```json
{
  "method": "resources/read",
  "params": {
    "uri": "cameodb://indexes/papers/schema"
  }
}
```

## CameoDB Query Syntax Reference

The syntax is defined in exactly one place: the tables in [`src/syntax.rs`](src/syntax.rs). Every
surface that tells a caller what a query may contain renders from them — the `search_index` tool
description, the reference the `cameodb://syntax` resource and `validate_query` return, the per-field hints `describe_index` attaches to a
schema, and the table below, which is generated and checked against the tables by
`the_readme_syntax_table_matches_the_table`. Regenerate it with
`UPDATE_DOCS=1 cargo test -p cameodb_mcp readme` rather than editing it by hand.

<!-- BEGIN GENERATED SYNTAX -->

| Syntax | Meaning | Field types |
|---|---|---|
| `term` | Match a term; several terms are ORed, so a document matching any one of them is returned. | any |
| `*` | Match every document. | any |
| `field:value` | Match a value in one field. | text, string, i64, u64, f64, date, boolean, ip, json, facet |
| `field:"a b"` | Exact phrase, terms in order. Text fields only. | text |
| `field:"a b"~N` | Phrase allowing N extra words between terms. | text |
| `"a b pre"*` | Phrase whose last term is a prefix. Two or more terms. | text |
| `field:/regex/` | A regular expression over the field's terms. A term is a whole thing on a `string` field (its value), on `raw` and on `code_ident` (an identifier); on any other text field it is one analysed term, lowercased and perhaps stemmed. | text, string |
| `field:pre*` | Match every term starting with `pre`. One term, and the field is required. | text, string |
| `field:*suffix` | Match values ending with `suffix`, from a `reverse` ghost of the field. | text, string |
| `field:*infix*` | Match values containing `infix`, from a `trigram` ghost of the field. | text, string |
| `AND / OR / NOT` | Combine clauses. Uppercase only. | any |
| `+term / -term` | Require or exclude a clause. | any |
| `(...)` | Group clauses to control precedence. | any |
| `field:value^N` | Weight a clause's score contribution. | text, string, i64, u64, f64, date, boolean, ip, json, facet |
| `field:[low TO high]` | Range, bounds inclusive. | text, string, i64, u64, f64, date, ip |
| `field:{low TO high}` | Range, bounds exclusive. | text, string, i64, u64, f64, date, ip |
| `field:[low TO *]` | Range with one side unbounded. | text, string, i64, u64, f64, date, ip |
| `field:>value` | Comparison: `>` `<` `>=` `<=`. | text, string, i64, u64, f64, date |
| `field: IN [a b c]` | Match any of several values. | text, string, i64, u64, f64, date, boolean |
| `field:/path/to/value` | Match a facet path. | facet |
| `field.path:value` | Match a value at a path inside a json field. | json |
| `id:value` | Look up one document by id. Fastest retrieval path. | any |

**Not supported**

- `field:*` — Field-presence tests are not supported for any field type. The clause is dropped and reported. Use a bounded range, or match an explicit value.
- `field:[* TO *]` — A range open at both ends is the same presence test, dropped and reported. Bound it on one side from a value no document is below — `year:[0 TO *]`, `tag:["" TO *]`.
- `json_field:[a TO b]` — A json field's whole value has nothing to compare, so a range or comparison on the field itself is dropped and reported. Where the field indexes its paths, range on a path: `json_field.amount:[1 TO 6]`.
- `pre*` — A prefix with no field name searches the default fields, unless the node has turned `expand_unqualified_prefix` off; then the `*` is dropped, `pre` is matched as a whole term, and reported. Naming the field always works.
- `field:pre*fix` — An inner wildcard is not supported. The `*` is dropped, the rest is matched as written, and reported. A trailing `*` is a prefix, and a leading one a suffix or an infix where the index declares the ghost for it.
- `field.subfield:value` — On a json field whose `paths` is false — declared so, or stored before paths existed — the field is indexed as the words of its value alone, so a clause on a path is dropped and reported. `field:value` matches any key or value inside it.

**Inline modifiers**, in one run at the end of the query

| Syntax | Meaning | Example |
|---|---|---|
| `return f1,f2` | Return only these fields, in this order. | `title:rust return title,author` |
| `limit N` | Cap the number of results. `limit 0` is count-only: `total_hits` and no hits, skipping the key-value store, which is the cheapest way to ask how many documents match. | `title:rust limit 5` |
| `offset K` | Skip the first K results — the page, where `limit` is the page size. `offset + limit` is bounded by the same maximum `limit` is. | `title:rust limit 10 offset 20` |
| `sort field:desc` | Order by a field; `sort field desc` is the same. See the sorting rules. | `title:rust sort year:desc` |
| `array N` | Keep at most N elements of each array in a hit, the first ones in stored order, at any depth — a cut array leads with the elements the query matched unless `matches off`. A hit that lost elements carries `_truncated_arrays`, naming each shortened array by its path with the length it had; `array 0` is the lengths without the elements. Without it the node's default applies, and N is bounded by a maximum the way `limit` is. | `string_ipv4:10.0.0.1 array 50` |
| `matches off` | Keep each cut array's head. By default an array that `array` cuts leads with the elements the query matched, in stored order, then the rest of the cap, and the hit names their stored positions in `_matched_elements`; an array that is not cut keeps its order. `matches on` asks for it where the node's default is off. | `string_ipv4:10.0.0.1 array 5 matches off` |
| `chars N` | Keep at most N characters of each string in a hit, the first ones, at any depth; `id` and metadata stay whole. A hit that lost characters carries `_truncated_strings`, naming each shortened string by its path with the length it had. Without it strings are whole. With `return` naming a long text field, it returns short values whole and the head of long ones. | `name:spawn return path,text chars 2000` |
| `min(f) max(f)` | The lowest and highest value of a field over every document the query matches — see the min and max rules. Repeatable and comma-listing: `min(a, b)`. | `title:rust min(price) max(year)` |
| `values(f) top N` | The most frequent values of a field over every document the query matches, with counts — see the min and max rules. Comma-listing like `min`; `top` sets how many, 10 by default. | `refs:Context limit 0 values(path_dir) top 20` |
| `grep field:/regex/` | A regular expression over the field's stored text, matched anywhere in it: the hits are the query's documents whose text matches, each with its matching lines under `_grep` — `{field, lines: [{line, text, ranges}]}`, `ranges` byte ranges within `text`. One token, so the pattern holds no space: `\s` stands for one. Case is ignored unless it opens with `(?-i)`. The field needs a trigram column, and the pattern a literal of three characters or more unless the rest of the query is narrow. The answer's `grep` says what was verified, and `partial: true` that more candidates were found than a search verifies. `search_index` takes it as the `grep` argument too. | `path:src* grep text:/fn\s+\w+_reload\(/` |

- A modifier counts only where it opens an unbroken run of clauses reaching the end of the query, with query text left in front of it. Anything else is searched for, so `find tax return forms` is four terms and `* limit 10` is how to ask for a bare limit.
- A field list needs a comma between names, a limit, an array, chars or top needs a number, `matches` needs `on` or `off`, and a sort order must be exactly `asc` or `desc`, after a colon or a space. A clause that does not parse stays in the query rather than being applied in part.
- A modifier naming a field the index does not have is reported as a dropped clause, since a projection would otherwise return documents with no fields.

**Rules**

- A field name containing a dot is written as it is, unescaped: `k8s.node:worker-1`. Escaping the dot makes the lookup miss.
- A field that is not `searchable` cannot be queried, unless it is marked `shadow`. Fields discovered from a document are added unindexed, and stay that way until the schema marks them indexed and the documents are loaded again, so check the `searchable` flag before naming a field. Whether a hit carries a field is a separate question: every field is `returned` but a ghost.
- Values are read from the data, not guessed from the question. A `string` field matches only its whole value as written, so a value in another case, or a part of one, finds nothing — and an empty result there more often means the value is written differently than that the data is absent. To see how a field's values are written, search for rows that hold it with `limit 5` and the field in `fields`, then copy the value; a prefix in the right case (`field:Ab*`) finds values from their start. A field's `description`, where it has one, often lists its values, and the case its examples are written in is the case to try first (`ZAKON`, `Hrvatski sabor`). When a string value written from the question finds nothing, retry once with its spellings in one set — as given, lowercase, first letter capitalised, each word capitalised, uppercase: `label: IN ["austen, jane" "Austen, jane" "Austen, Jane" "AUSTEN, JANE"]` — one request rather than one per spelling. A description saying `list` means the field holds several values: a clause matches when any one of them does, and hits carry an array. `metrics` with `limit 0` gives a string field's values as written, most frequent first with counts (`values`), and a numeric or date field's lowest and highest value (`min`, `max`), over the matches.
- A field marked `shadow` is the name the source data used for its identifier. The value lives only in `id`, the key in both the key-value store and the search index, and is never stored or indexed again under the descriptive name — the schema carries the name and nothing carries a second copy of the data, which is what makes the field a shadow. Querying it is therefore querying `id`: `shadowfield:VALUE` on its own is the fastest retrieval CameoDB has, answered from the key-value store without the search index, and named inside a larger query the reference is rewritten to `id` and runs against the search index like any other clause. A trailing `*` is a prefix over the identifiers, which a short one pays for in the term dictionary the way any prefix query does. Results come back the same way round: every hit carries the identifier under the shadow name and has no `id` field, so name the shadow field in `fields` or `return` — asking for `id` there is rewritten to the shadow name and returns the identifier all the same. `describe_index` says which name that is: on such an index the `id` field carries `returned_as`, naming the shadow field the hits use in its place, and it is the only thing relating the two. Sorting by a shadow field works and orders by the identifier, which is the one thing an unindexed field can be used for beyond the key lookup: the order is approximate, as it is for any text field with no fast column, and `_approximate_sort` names the field the hits carry that order under — the shadow name, whichever of the two names you sorted by.
- A field with a `ghost` property is a search column filled from another field, its `source`, rather than from a value of its own: from every document, or from those whose `when.field` is (`in`) or is not (`not_in`) one of the listed values — one stemmed column per language beside a text stored once, for instance. Query it like any text field; it is analysed by its own tokenizer. It is never stored, so hits do not carry it: project, sort and pivot on the source, which holds the text. A query naming an unindexed source says which ghosts search its text instead.
- A text field whose `tokenizer` starts with `cjk` holds Chinese, Japanese or Korean. Write a word as its characters, with no spaces: `text_zh:孔子` matches only where 孔 and 子 stand together, and a single character matches wherever it stands. Spaces between the characters make each a separate clause that matches anywhere in the text. Under `cjk_fold` traditional and simplified Chinese find each other (`學習` finds `学习`), under `cjk_ja_fold` old and new kanji (`清吉` finds `淸吉`), under `cjk_ko_fold` Hanja and Hangul (`가족` finds `家族`); under `cjk` none do.
- A term with no field in front of it searches the index's default fields, which may be fewer than all of its text fields: an index can declare them, and a node caps how many are searched. Each field's `default_search` flag says whether a bare term reaches it, and a search the cap narrowed carries `_narrowed_default_fields` naming the fields it reached — name the field to search one that it does not.
- Every date literal form works wherever a date value goes: alone, in a range, after a comparison, and in an `IN` set. But a date matched *alone* is an exact instant, so `created:2024-06-15` means midnight precisely and matches nothing unless a document sits on that second. A day, a month or a year is a range: `created:[2024-06-15 TO 2024-06-16}`, `created:[2024 TO 2025}`.
- A date literal containing a space must be quoted — `created:"2024-06-15 12:00:00"` — because an unquoted value ends at the first space, and the remainder is read as a new clause: `created:2024-06-15 12:00:00` reports `12` as an unknown field. Writing the `T` avoids the question: `created:2024-06-15T12:00:00`.
- A date outside the range Tantivy represents is clamped to the nearest bound rather than refused, on the way in and in a query: before 1677-09-21 becomes that instant, after 2262-04-11 becomes that one. So a far-future sentinel compares as though it were 2262-04-11, and `created:>9999-01-01` matches nothing rather than erroring.

**Tokenizers**, how a text field's values are matched

| Tokenizer | Matching |
|---|---|
| `raw` | The whole value is one term, matched exactly: case, spaces and punctuation count, and a word or a part of the value matches nothing. Quote a value holding a space. |
| `raw_fold` | The whole value is one term, matched in any case and with or without diacritics: `rjesenje` finds `RJEŠENJE`, `"hrvatski sabor"` finds `Hrvatski sabor`. Spaces and punctuation still count, and a word or a part of the value matches nothing. Quote a value holding a space. |
| `whitespace` | Split at spaces only; case and punctuation are kept, so `Word,` and `word` are different terms. |
| `default` | Words, in any case; punctuation splits them. No stemming, and diacritics are kept: `run` does not find `running`, `cafe` does not find `café`. |
| `default_fold` | Words, in any case and with or without diacritics: `zupanija` finds `Županija`, `cafe` finds `café`. No stemming and no language. |
| `trigram` | Substrings: a value of three characters or more is found wherever those characters stand together, in any case — inside a word, across spaces and punctuation: `field:reload` finds `KeyReloader`. Quote a value holding a space or punctuation, `field:"fn spawn("`. One or two characters, a `*` or a range is dropped and reported; `field:IN [a b]` is each value as a substring. A bare term does not search this field unless the index's `default_fields` names it. |
| `en_stem` | Words in any case, English stemmed: `running` finds `runs`. |
| `de_stem` | Words in any case, German stemmed; `Groesse` does not find `Größe`. |
| `de_stem_fold` | Words in any case, German stemmed, umlauts folded: `Groesse` and `Grosse` find `Größe`. |
| `es_stem` | Words in any case, Spanish stemmed; accents kept, so an unaccented word misses an accented one. |
| `es_stem_fold` | Words in any case, Spanish stemmed, accents folded: `informacion` finds `información`. |
| `fr_stem` | Words in any case, French stemmed; accents kept, so an unaccented word misses an accented one. |
| `fr_stem_fold` | Words in any case, French stemmed, accents folded: `situee` finds `située`. |
| `it_stem` | Words in any case, Italian stemmed; accents kept, so an unaccented word misses an accented one. |
| `it_stem_fold` | Words in any case, Italian stemmed, accents folded: `citta` finds `città`. |
| `pt_stem` | Words in any case, Portuguese stemmed, plurals to the singular; accents kept, so an unaccented word misses an accented one. |
| `pt_stem_fold` | Words in any case, Portuguese stemmed, plurals to the singular, accents folded: `decisoes` finds `decisão`. |
| `hr_stem` | Words in any case, Croatian stemmed, Serbian Cyrillic read as Latin; diacritics kept, so `zupanija` misses `županija`. |
| `hr_stem_fold` | Words in any case, Croatian stemmed, Serbian Cyrillic read as Latin, diacritics folded: `zupanija` finds `županije`. |
| `cjk` | Chinese, Japanese or Korean: each character alone and paired with the next. Write a word as its characters with no spaces; no script folding. |
| `cjk_fold` | Chinese: each character alone and paired with the next, traditional folded to simplified, so `學習` finds `学习`. Write a word with no spaces. |
| `cjk_ja_fold` | Japanese: each character alone and paired with the next, old kanji folded to new, so `清吉` finds `淸吉`. Write a word with no spaces. |
| `cjk_ko_fold` | Korean: each character alone and paired with the next, Hanja read as Hangul, so `가족` finds `家族`. Write a word with no spaces. |
| `code` | Source code: each identifier cut into its words at `_` and at changes of case, in any case, so `KeyReloader` finds `key_reloader`, `KEY_RELOADER` and `key reloader` in a comment. Digits stay with their letters (`sha256`, `u64`). |
| `code_ident` | Source code: each identifier whole, `_` kept, in any case, so `key_reloader` finds `KEY_RELOADER` but not `KeyReloader` or the words `key reloader`. |
| `code_stem` | Source code: as `code`, each word English stemmed, so `reload` finds `KeyReloader` and `reloading_keys`. |

**Sorting**

- Sorting is exact on a field with a fast column, and `describe_index` reports which those are as `sortable`. A text or string field without one is sorted approximately rather than refused; every other type without one is refused.
- A sort the index cannot answer is a refusal, not a degraded result: the request fails with `cannot sort by 'FIELD'` and the reason — the index has no column of that name, or the type needs a fast column it does not have. It is decided before any shard runs, so no partial answer comes back with it. Boolean, bytes, facet and whole json fields are the ones this catches in practice. Retry on a different field rather than re-sending.
- A json field is never `sortable` itself, but a path inside it sorts exactly when `describe_index` reports the field `paths_sortable`: `sort cells.amount:desc`, and a key holding a dot escaped, `sort cells.k8s\.node`. `paths_seen` lists the paths and what they hold; a listing cut at 200 names the field's top-level keys in `paths_seen_top`, and `describe_index` with `paths_under` lists one of them in full. A path may hold values of several kinds; they come kind by kind, in this order whichever way the sort goes — numbers, then dates, then text, then booleans — each kind in the order asked, and hits with no value at the path last. A page holding several kinds carries `_sort_kinds` naming them. A path no document holds sorts every hit as missing, so check it against `paths_seen`.
- An approximate sort collects the top `2 × limit` matches by relevance and orders those alphabetically, so the result is not the alphabetically first documents in the index and paging through it re-orders a different sample on each page. The response says so: it carries `_approximate_sort` naming the field, and a `_warning`.
- A field's fast column is written when the index is built, so `sortable` cannot be turned on for an index that already has data. Declare the field `fast` before writing to it — which works for text, string, ip, json with paths and the numeric and date types. It does nothing on a boolean, bytes or facet field: no column is built for those, so `fast` on one reads back as `false`.
- Under a numeric or date sort `_score` is 1.0 on every hit, because no relevance score is computed. Do not read it as a ranking.
- Ascending unless `desc` is given.

**Min and max**

- `metrics: {"min": [fields], "max": [fields]}` on `search_index`, or `min(field)` and `max(field)` clauses in the query itself, answers the lowest and highest value of each field over every document the query matches — not just the page — as `metrics` beside `total_hits`. With `limit: 0` it is the count and the range alone. Both may be given; the argument wins over the clauses.
- It applies to i64, u64, f64 and date fields with a fast column: the numeric and date fields `describe_index` reports `sortable`. Any other field, text and string included, is refused with `cannot take the min or max of 'FIELD'` and the reason, before any shard runs.
- An integer comes back exact at any size, and a date as RFC 3339 in UTC. An array field counts every element. A field no matching document holds is `null`, which is not 0.
- `metrics: {"values": [fields], "top": N}`, or `values(field)` and `top N` in the query, answers the most frequent values of each field over every match, each with how many matching documents hold it: `values: {field: {"counts": [{"value", "count"}], "other": N}}`, most frequent first, `top` of them (10 by default, at most 1000), `other` summing the counts not listed. A list counts each distinct element once per document.
- Values apply to string and boolean fields, to text fields whose tokenizer keeps the whole value (`raw`, `raw_fold`, as ghosts are declared — a `dirname` ghost counted is a count by directory), and to i64, u64, f64 and date fields with a fast column. A text field that splits words holds words, not values, and is refused with `cannot count the values of 'FIELD'`, as is `id`. `exact: false` on a field means a source held more distinct values among its matches than it sends, so a listed count may be low.
- `search_across_indexes` does not take it, as an argument or as a clause: its rows come from different indexes.

In a value outside quotes these are escaped with a backslash to be matched literally: ^ ` : { } " ' [ ] ( ) \ and space. A value holding `*`, or starting with `+` or `-`, is written in double quotes, where only `"` and `\` are escaped.

<!-- END GENERATED SYNTAX -->

To read the same reference at runtime, with examples and per-type detail:

```bash
# The full reference: operators with examples, per-type support, sorting rules, unsupported forms
curl -s localhost:9480/mcp -H 'content-type: application/json' -d '{
  "jsonrpc":"2.0","id":1,"method":"tools/call",
  "params":{"name":"validate_query","arguments":{}}
}' | jq -r '.result.content[0].text'

# What one index's fields support, per field
curl -s localhost:9480/mcp -H 'content-type: application/json' -d '{
  "jsonrpc":"2.0","id":1,"method":"tools/call",
  "params":{"name":"describe_index","arguments":{"index":"my_index"}}
}' | jq -r '.result.content[0].text'
```

Three behaviours are worth knowing before reading either, because they change results rather than
merely constraining syntax:

- **A clause the engine cannot interpret is dropped, not rejected.** The rest of the query then
  runs, which widens a conjunction, narrows a disjunction, disables a negation, and matches
  nothing at all when the dropped clause was the only one. Every dropped clause is reported: the
  HTTP API attaches `_discarded_clauses` to the response — or refuses with 400 when no clause
  survived at all — and an MCP tool call fails naming the
  clause. Results are never returned as though the query had been understood.
- **Only indexed fields are queryable.** A field discovered from a document is added unindexed, and
  stays so until the schema marks it indexed and the documents are loaded again
  (`cameodb client data load … --recreate`). `describe_index` reports the flag per field.
- **Sorting a text or string field is approximate unless it is `sortable`.** One declared `fast`
  before its data was loaded sorts exactly. For any other, the top `2 × limit` matches by relevance
  are collected and then ordered alphabetically, so the result is not the alphabetically first
  documents in the index. Numeric and date sorts are exact but require the field's `fast` flag.
  A sort sets every `_score` to 1.0.

## Client Configuration

The address is `http://<node>:9480/mcp`, Streamable HTTP, which current clients use. The port is
`[network.http] port`, or `--http-port` and `CAMEODB_HTTP_PORT`. A client that knows only the older
SSE transport connects to `/mcp/sse` instead, unless `[mcp] legacy_sse_enabled` is off.

On a node with keys, a client sends one as `Authorization: Bearer <key>`.

### Claude Code

```bash
claude mcp add --transport http cameodb http://localhost:9480/mcp

# With a key
claude mcp add --transport http cameodb http://localhost:9480/mcp \
  --header "Authorization: Bearer $CAMEODB_API_KEY"

# Verify connection
claude mcp get cameodb
claude mcp list
```

Inside Claude Code, type `/mcp` to check server status and available tools.

**Project-level config** (`.mcp.json` in repo root, shareable with team; put no key in it):
```json
{
  "mcpServers": {
    "cameodb": {
      "type": "http",
      "url": "http://localhost:9480/mcp"
    }
  }
}
```

### Connecting by URL, with OAuth (ChatGPT, claude.ai, Claude Desktop)

On a node with `[security.oauth]` on (see `docs/CONFIGURATION.md`), a client that connects to a
remote MCP server by URL needs nothing else: add a custom connector with the URL
`https://<host>/mcp` and no header. The client registers itself, opens the node's approval page in
a browser, and the user pastes their `cameo_v1_…` key there once. The client then holds a token
that reads what the key reads and ends when the key is revoked; it refreshes it on its own.

### Other clients

Windsurf, Cursor and others take the same two facts, the URL and, on a node with keys, the header, in
their own configuration file. The names of the fields differ and change; see the client's
documentation. The usual form is:

```json
{
  "mcpServers": {
    "cameodb": {
      "url": "http://localhost:9480/mcp",
      "headers": { "Authorization": "Bearer <key>" }
    }
  }
}
```

A client that connects by URL and cannot set a header signs in with OAuth, as above.

### MCP Inspector (Testing)

For testing and debugging, use the [MCP Inspector](https://github.com/modelcontextprotocol/inspector), and give it the
transport and the URL on its page:

```bash
npx @modelcontextprotocol/inspector
```

## Implementation Details

### Transport Layer

The MCP server supports multiple HTTP transport modes for maximum client compatibility:

- **Streamable HTTP** (2025-03-26+): `POST /mcp` — Processes a JSON-RPC message and returns the response inline; `initialize` also returns an `MCP-Session-Id` header. `GET /mcp` — Opens the server-to-client SSE stream (keep-alive only; CameoDB initiates no server-side requests). `DELETE /mcp` — Terminates the session named by `MCP-Session-Id`
- **SSE Endpoint** (legacy, 2024-11-05): `GET /mcp/sse` — Establishes SSE connection and emits `endpoint` event
- **Message Endpoint** (legacy): `POST /mcp/messages?session_id={id}` — Receives JSON-RPC messages for SSE sessions (returns `202 Accepted`)
- **Compatibility Endpoint**: `POST /mcp/sse` — Accepts direct JSON-RPC requests for clients that are hard-coded to post to the SSE path

### MCP Specification Compliance

The implementation follows the official MCP Streamable HTTP transport specification (2025-03-26 onwards) and keeps the older HTTP+SSE transport (2024-11-05) for clients already configured against it.

The protocol version is negotiated on `initialize`: the server echoes the client's requested version when it is one of `2025-06-18`, `2025-03-26` or `2024-11-05`, and otherwise answers with `2025-06-18`. On the Streamable HTTP endpoint, a `POST` with an `MCP-Protocol-Version` header outside that set is rejected with `400 Bad Request`.

#### SSE Handshake
1. Client connects to `/mcp/sse`
2. Server emits `endpoint` event with POST endpoint URL: `event: endpoint\ndata: /mcp/messages?session_id=xxx`
3. Client uses this URL for message posting

#### Asynchronous Message Processing
1. Client POSTs JSON-RPC message to `/mcp/messages?session_id=xxx`
2. Server immediately returns `202 Accepted` (non-blocking)
3. Server processes message in background task
4. Server sends response as `message` event: `event: message\ndata: {json-rpc-response}`

#### Streamable HTTP
1. Client POSTs a JSON-RPC request to `/mcp`
2. Server processes the request immediately
3. Server returns the JSON-RPC response in the HTTP response body — for `initialize`, with an `MCP-Session-Id` header the client replays on later requests
4. Messages that produce no reply (notifications, responses) return `202 Accepted`
5. `GET /mcp` opens the listening SSE stream; `DELETE /mcp` ends the session

`POST /mcp/sse` answers a JSON-RPC message too, for clients hard-coded to that path. It opens no
session and checks no protocol version; use `POST /mcp`.

### Session Management

- Session IDs are cryptographically random UUIDs on both transports, so an id cannot be guessed even when authorization is off and sessions are bound to nobody
- A request naming a session the server no longer holds is answered `404 Not Found`, per the Streamable HTTP spec — the signal telling the client to start over with `initialize` (an `initialize` carrying a stale id already is that fresh start, so it proceeds)
- A session created by an identified key can only be continued or terminated by that key; another key is refused with `403 Forbidden`
- The registry holds at most `max_sessions` sessions (default 1024); at the cap the longest-idle one is evicted rather than the new one refused
- Server emits structured `Event` objects (not raw strings) for proper MCP compliance
- A session is never idle while the server is holding a connection open for it — a legacy SSE stream whose push channel is live, or a Streamable HTTP `GET /mcp` listening stream. A connection the server is writing keep-alives to says more about whether the client is there than the time since its last POST does
- Once no connection is open, a session is swept after `session_idle_timeout_secs` of inactivity (default 1800 — thirty minutes). Closing a listening stream returns the session to that ordinary timeout rather than ending it, so a client whose stream was cut can still resume on its next POST. A legacy SSE session ends with its stream
- One session may have `max_in_flight_per_session` requests in progress on the legacy transport (default 32); one more is answered `429` with `Retry-After`
- Keepalives are written every `sse_keepalive_secs` (default 15) on both transports
- All of these are set under `[mcp]` — see [docs/CONFIGURATION.md](../../docs/CONFIGURATION.md#the-mcp-endpoint-mcp). There is no sweep interval to configure: the sweep is due when the first idle session's timeout runs out, so a session is removed within a second of its own

### JSON-RPC Methods

The server implements these JSON-RPC methods:

- `initialize` — Capability negotiation (advertises `tools`, `resources`, `prompts`)
- `ping` — Health check
- `notifications/initialized` — Client initialization complete (no response)
- `notifications/cancelled` — Task cancellation (no response). Honoured on the legacy HTTP+SSE
  transport, where a request is processed after its POST has been answered `202`: the named
  `requestId` is looked up and its work stopped. Accepted on Streamable HTTP too, though a
  request there is answered inline on its own POST, so the connection already bounds it
- `tools/list` — List available tools
- `tools/call` — Invoke a tool
- `resources/list` — List available resources
- `resources/read` — Read a resource
- `prompts/list` — List available prompts (`cameodb-orchestrator`)
- `prompts/get` — Retrieve the orchestration skill prompt

### Error Handling

What a client sees depends on where a call fails:

- **A tool that could not answer** — wrong arguments, an index the key may not read, a query with a
  dropped clause, a rate limit, a fault in the node — is a normal result with `isError: true` and the
  reason as text. A fault of the node's own says only `Internal server error`; the log has the rest.
- **A message the protocol cannot place** is a JSON-RPC error: `-32600` for one that is not JSON-RPC
  2.0 (its `id` is echoed when it had one), `-32601` for an unknown method, `-32602` for malformed
  parameters or an unknown prompt, `-32603` for a resource that could not be read.
- **A session or a transport refused** is a plain HTTP status: `400`, `403` for another key's session,
  `404` for a session the node no longer holds, `429` for too many requests at once.

### The backend

`McpBackend` (`src/backend.rs`) is what the protocol layer asks for data: one method per tool, two for
resources, and others with defaults for limits, texts, rate checks and the audit. Its `ToolError` says
whether the caller or the node is at fault. The server implements it on `AppState`, in
`crates/server/src/mcp/`.

## Usage Example

Here's a complete workflow using the MCP tools:

1. **Discover available indexes:**
   ```json
   {"name": "list_indexes", "arguments": {}}
   ```

2. **Inspect a specific index schema:**
   ```json
   {"name": "describe_index", "arguments": {"index": "papers"}}
   ```

3. **Validate a query before executing:**
   ```json
   {
     "name": "validate_query",
     "arguments": {
       "index": "papers",
       "query": "titel:rust AND author:doe"
     }
   }
   ```
   Response will report unknown field `titel` and suggest `title (text)`.

4. **Execute corrected search:**
   ```json
   {
     "name": "search_index",
     "arguments": {
       "index": "papers",
       "query": "title:rust AND author:doe",
       "limit": 10,
       "fields": ["title", "author", "year", "abstract"]
     }
   }
   ```

5. **Search across multiple indexes:**
   ```json
   {
     "name": "search_across_indexes",
     "arguments": {
       "indexes": [
         {"index": "papers", "fields": ["title", "author"]},
         {"index": "books", "fields": ["title", "isbn"]}
       ],
       "query": "rust programming",
       "limit": 20
     }
   }
   ```

## Development

### Running Tests

```bash
cargo test -p cameodb_mcp
```

### Linting

```bash
cargo clippy -p cameodb_mcp -- -D warnings
```

### Integration with Main Server

`mcp_router(config)` returns the routes and a handle that ends its sessions at shutdown. The server
nests the routes under `/mcp` in `crates/server/src/http_server/routes.rs`, unless `[mcp] enabled` is
off.

## License

Apache-2.0, per this crate's manifest. CameoDB as a whole is multi-licensed — the server
crate is FSL-1.1-ALv2 (the Functional Source License 1.1 with the Apache-2.0 future grant),
the client SDK is MIT; see the root `LICENSE` file.

## References

- [Model Context Protocol Specification](https://modelcontextprotocol.io/specification)
- [MCP TypeScript SDK](https://github.com/modelcontextprotocol/typescript-sdk)
- [CameoDB Documentation](../../README.md)
