---
name: code-index
description: Load a git repository into a CameoDB code index (one row per function, class, struct, imports block…, every file rebuildable byte for byte), keep it in sync, and use it to navigate the codebase — find a definition, its declaration, callers, references, importers, implementations, members, tests, a file's outline, the lines matching a regular expression — and read only the lines that matter. Use when asked to index, load or sync a repository into CameoDB, and whenever you work in a repository that has a code index (an index named after the repository) before grepping or reading whole files.
---

# Code index: navigate a repository surgically

A repository's **git-tracked** files are in a CameoDB index named after it (`cameodb`,
`clickhouse`), one row per code element: a function, a class, a struct, an impl head, an imports
block, the `}` that closes a block, a markdown section, a TOML table, or a 200-line chunk of any
other text file. Each row carries its exact text, its place (`path`, `line_from`, `line_to`,
`seq`), its structure (`parent_id`, `owner`, `depth`) and its links (`calls`, `refs`, `uses`,
`bases`, `trait`). Parsed: Rust, Python, C and C++, shell; markdown by heading; TOML by table.

The node is at `http://127.0.0.1:9480` (MCP at `/mcp`) unless the user names another; use the
`mcp__cameodb…` tools. **To load, sync or rebuild an index, read [LOADING.md](LOADING.md)** in this
directory; this file is for using one.

Use the index **before** grep and before reading whole files. A query answers in milliseconds
with the element, its path and its exact line range; you then read only those lines.

## Before the first query

1. `list_indexes`: is there an index named after the repository (folder name, lowercased)? If
   not, offer to load it (LOADING.md) rather than falling back silently.
2. Freshness: if files changed since the last load (yours or the developer's), `sync` it
   (LOADING.md) — seconds on an ordinary repository. After you edit files, line numbers in the
   index are stale until the next `sync`.
3. Skip a full `describe_index`: the recipes below cover the fields, and the whole description
   is about 4,500 tokens. For a field they do not cover, describe just it:
   `describe_index` with `fields: ["macros"]`.

## The workflow

1. **Batch** what you already know to ask: `queries` takes up to 20 searches in one call — query
   strings, or objects with their own `limit`, `fields`, `index` — sharing the call's other
   arguments, and answers `results`, one per search in order, each with its `query`. One call per
   survey step, not one per question: every call re-reads your whole context.
2. **Locate** with a narrow query and a projection:
   `fields: ["path","unit_type","symbol","line_from","line_to","signature"]`. A projected answer
   is a table: `columns` once, then one array per hit in `rows`, in that order.
3. **Read** in the same call: add `text` to the fields with `chars: 3000`. A short element comes
   back whole; a long one comes back cut and names its length in `_truncated_strings` — then
   `Read(path, offset=line_from, limit=…)` only the part you need. The text has no line numbers:
   its first line is `line_from`. Use `chars` with a small `limit`: never fetch whole `text` to
   look around.
4. **Expand** along links — callers, references, members — batched in one `queries` call,
   instead of opening files to follow them.
5. **Count** with `limit: 0` before asking for a long list; one search returns at most 10,000.

```json
{"index": "clickhouse", "fields": ["path","name","line_from","line_to"], "queries": [
  "name_parts:reverse AND path:src/Functions/* AND NOT unit_type:end",
  {"query": "symbol:\"DB::FunctionReverseBySeparator\"", "fields": ["path","line_from","text"], "chars": 3000},
  {"query": "path:tests/queries/0_stateless/* AND path_text:reverse", "fields": ["path"], "limit": 20}
]}
```

**Before writing something new, look for what already does nearly the same.** A new function,
type or option usually has a relative that is the better template and may make it unnecessary.
Search the area it will live in by the words of what it does, without a `unit_type` filter (in
C++ the relative is often a class or struct, not a fn):
`name_parts:reverse AND path:src/Functions/* AND NOT unit_type:end` for every name with
*reverse* in it, then `text_words:reverse AND text_words:separator AND path:src/Functions/*` for
code and in-code documentation strings that say it — `doc:` covers doc comments only. Then the
tests of what you find (`path:*/tests/* AND path_text:reverse`).

## Recipes

Add `AND repo:<name>` only if an index holds several repositories (normally it holds one).

| Question | Query (fields to project) |
|---|---|
| Where is `KeyReloader` defined? | `name:KeyReloader AND NOT unit_type:end` |
| An exact qualified element | `symbol:"server::key_watch::spawn"`; C++ `symbol:"DB::StorageMergeTree::read"` |
| Declaration vs definition (C/C++, Rust traits) | add `AND is_declaration:true` / `false` — same `symbol`, header and source file |
| Outline of a file | `path:"src/auth.rs" AND depth:1`, sort `seq` asc (`seq,unit_type,name,line_from,line_to,signature`) |
| Methods / members of a type | `owner:Db AND unit_type:fn`; the type's own row lists them in `members` |
| Several names at once | `name: IN [KeyReloader Db spawn]` — the colon before `IN` is required |
| Who calls `spawn`? | `calls:spawn` (bare name) or `calls:"key_watch::spawn"` (path as written), calls inside a macro's arguments (`assert_eq!(spawn(…))`) included |
| The exact call lines | `calls:spawn` with `grep: {"field": "text", "pattern": "spawn\\("}`: a function row can span hundreds of lines, and the grep gives the lines themselves |
| Who mentions a type or identifier in code? | `refs:KeyReloader` (comments and strings excluded) |
| Who imports it? | `uses:"crate::auth::KeyReloader"`; C/C++ `uses:"Interpreters/Context.h"` |
| Implementations of a trait | `trait:Display` (Rust impl rows) |
| Subclasses | `bases:IStorage AND is_declaration:false` (C++ and Python) |
| Tests touching something | `test_code:true AND calls:reload` — `test_code` covers helpers inside `mod tests` too, `is_test` only `#[test]` functions; production code only: `test_code:false` |
| Name by its words, any convention | `name_parts:reload` → `KeyReloader`, `reload_keys`, `reloading` |
| Name by suffix / any piece | `name:*Reloader`, `name_sub:eload` (3+ chars, any case) |
| Files by path | `path:crates/server/*`, `path:*.rs`, `path:*/tests/*`, `path_ext:hpp`, `path_text:auth` |
| A literal in source (grep) | `text_sub:"fn spawn("` — any case, 3+ chars, across punctuation; quote it |
| A pattern in source (regex) | `search_index` with `grep: {"field": "text", "pattern": "fn\\s+\\w+_reload\\("}`, or inline `* grep text:/fn\s+\w+_reload\(/` (no spaces: `\s`); each hit's `_grep` is `[[line, text], …]` with `line` within the row — project `line_from`, and the file line is `line_from + line - 1` |
| Names by pattern | `name:/.*[Rr]eload.*/`, `symbol:/storage::query::screen_.*/` — a regex over the whole value, case included, anchored at both ends; `path` alike |
| An element's code with its place | add `text` to the fields with `chars: 3000` — whole if short, the head and `_truncated_strings` if long |
| An exact identifier anywhere in code | `text_ident:key_reloader` (whole identifier, any case) |
| Concept / purpose | `doc:reload AND unit_type:fn` (doc comments, stemmed); or bare words (default fields) |
| Docs and markdown | `unit_type:section AND text_prose:"replication"` |
| A config value | `data.package.name:serde`, `data.workspace.dependencies.tokio.version:1*` |
| Macros used | `macros:LOG_DEBUG`, `macros:info` |

## Know the fields

- **String fields match the whole value, case included**: `name`, `symbol`, `owner`, `path`,
  `unit_type`, `calls`, `refs`, `uses`, `bases`, `trait`, `lang`. Copy values from a hit. For any
  case or a part, use the ghosts: `name_text` (whole, any case), `name_parts` (words, stemmed),
  `name_sub` (piece), `name:*suffix`; `path_sub`, `path_text`, `path_ext`.
- **`end` rows** repeat their block's `name` and `symbol` — exclude them (`NOT unit_type:end`)
  when looking for definitions.
- **`symbol`** is `crate::module::Type::method` (Rust), `module.Class.method` (Python),
  `namespace::Class::method` (C++, for a method defined in its class or out of line).
- **`owner`** is the impl type, class, or a C++ test's suite; **`parent_id`** is the id of the
  enclosing row; **`depth`** 1 is top level.
- **`calls`** holds bare names and paths as written (`spawn`, `Arc::new`, `std::make_shared`),
  template arguments dropped — a call through a variable is under the method name only.
- **`unit_type`** values: file, imports, fn, struct, enum, union, class, namespace, trait, impl,
  mod, const, static, var, field, type, macro, macro_call, extern, end, section, table, script,
  chunk, item.
- **A file row** (`seq` 0, `unit_type:file`) carries `lang`, `lines`, `bytes`, `blob`, `commit`
  and `content` (`text`, or `binary` / `omitted` above 2 MB: no text rows).

## When the index is not the tool

- A grep pattern needs a literal of three characters or more (`fn\s+\w+_reload\(` has
  `_reload(`), or a narrow query beside it; the answer's `grep.partial: true` means more
  candidates than a search verifies — narrow with `path:` or `lang:`.
- Untracked files (until `git add`), generated code, and code a macro writes are not in it.
- A result that contradicts what you just edited: the index is stale — `sync`.
- A row's `line_from`–`line_to` is the whole element; for a long one (a 1,000-line function),
  report the line a grep gives, not the range.

## Pitfalls

- `AND`, `OR`, `NOT`, `TO`, `IN` count only in uppercase; terms without an operator are ORed.
- A set takes its field with a colon: `name: IN [a b]`, not `name IN [a b]`.
- Quote values holding `:`, `/`, spaces or punctuation: `symbol:"a::b"`, `path:"src/x.rs"`.
- A dropped clause fails the call and names it — fix the clause, do not resend.
- `limit` above 10,000 is refused; page with `offset` (window ≤ 10,000) or narrow the query.
