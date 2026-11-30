---
name: code-index
description: Load a git repository into a CameoDB code index (one row per function, class, struct, imports block…, every file rebuildable byte for byte), keep it in sync, and use it to navigate the codebase — find a definition, its declaration, callers, references, importers, implementations, members, tests, a file's outline, the lines matching a regular expression — and read only the lines that matter. Use when asked to index, load or sync a repository into CameoDB, and whenever you work in a repository that has a code index (an index named after the repository) before grepping or reading whole files.
---

# Code index: navigate a repository surgically

A repository's git-tracked files are in a CameoDB index named after it (`cameodb`, `clickhouse`),
one row per code element, each with its exact text, its place and its links. Use it **before**
grep and before reading whole files. To load, sync or rebuild an index, read
[LOADING.md](LOADING.md); this file is for using one, and you need read it only once.

**What this file does not repeat.** The CameoDB tools describe themselves: the `search_index`
description carries the query syntax, its traps and the arguments (`queries`, `fields`,
`chars`, `grep`, `limit 0`). The index describes itself: its description in `list_indexes`, and
what every field holds, with examples, from `describe_index` with `fields: [...]` — ask for the
few fields a question needs, not the whole description (~4,500 tokens). This file adds only how
to navigate code with them.

## Before the first query

1. `list_indexes`: is there an index named after the repository (folder name, lowercased)? If
   not, offer to load it (LOADING.md) rather than falling back silently.
2. If files changed since the last load, `sync` (LOADING.md). After you edit files, line numbers
   in the index are stale until the next `sync`.

## The workflow

1. **One call per step, not per question.** Every call re-reads your whole context. Put what you
   already know to ask into one `queries` call.
2. **Locate lean:** `fields: ["path","name","line_from","line_to"]` and `limit: 5` for a survey;
   add `unit_type`, `symbol`, `signature`, `refs` or `bases` only when the question needs them.
   Count with `limit: 0` rather than listing to see how many.
3. **Read in the same call:** add `text` with `chars: 3000`. A short element comes back whole; a
   long one comes back cut — then `Read` only the part you need, its first line being
   `line_from`.
4. **Expand** along links — callers, references, members, bases — batched, instead of opening
   files to follow them.

```json
{"index": "clickhouse", "fields": ["path","name","line_from","line_to"], "limit": 5, "queries": [
  "name_parts:hash AND path:src/Functions/* AND NOT unit_type:end",
  {"query": "path:\"src/Functions/FunctionsHashingMurmur.cpp\" AND name:REGISTER_FUNCTION", "fields": ["path","line_from","text"], "chars": 3000},
  {"query": "path:tests/queries/0_stateless/* AND path_text:hash", "fields": ["path"], "limit": 20}
]}
```

## Before writing something new

**Look for what already does nearly the same.** A new function, type or option usually has a
relative that is the better template, and may make it unnecessary. Search the area it will live
in by the words of what it does, without a `unit_type` filter (in C++ a relative is often a class
or struct): `name_parts:<word> AND path:<area>/*`, then `text_words:<word> AND
text_words:<other> AND path:<area>/*`, which also reads in-code documentation strings (`doc`
holds doc comments only). Then the tests of what you find.

**Then ask what each relative builds on.** The simplest template is often not the closest
relative but a sibling that plugs into a shared helper. A relative file's outline with links
(`path:"<file>" AND depth:[1 TO 3] AND NOT unit_type:end`, fields `name,unit_type,line_from,
refs,bases`) shows its `bases`, and on a `type` row (`using X = Helper<…>`) the helper in `refs`.
Count each helper's users (`refs:<Helper> AND path:<area>/*`, `limit: 0`) against direct
implementations (`bases:<Interface>`): a widely used helper with a small `Impl` needs the least
new code. Compare at least two relatives and say which you chose and why.

## Recipes: which field answers which question

| Question | Query |
|---|---|
| Where is `X` defined? | `name:X AND NOT unit_type:end` (an `end` row repeats its block's name) |
| An exact qualified element | `symbol:"DB::StorageMergeTree::read"`, `symbol:"server::key_watch::spawn"` |
| Declaration vs definition | add `AND is_declaration:true` / `false` |
| Outline of a file | `path:"src/auth.rs" AND depth:1`, sort `seq` asc |
| Members of a type | `owner:Db AND unit_type:fn`; the type's own row lists them in `members` |
| Several names at once | `name: IN [KeyReloader Db spawn]` |
| Who calls `spawn`? | `calls:spawn` or `calls:"key_watch::spawn"`; a call through a variable is under the method name only |
| The exact call lines | `calls:spawn` with `grep` `spawn\(` on `text` — a function row can span hundreds of lines |
| Who mentions it in code? | `refs:KeyReloader` |
| Where it is used most, by directory | `refs:KeyReloader limit 0 values(dir)` — counts, not rows |
| Who imports it? | `uses:"crate::auth::KeyReloader"`, `uses:"Interpreters/Context.h"` |
| Implementations / subclasses | `trait:Display` (Rust impls); `bases:IStorage AND is_declaration:false` |
| Tests touching something | `test_code:true AND calls:reload` (`is_test` is only the test functions themselves) |
| A name by its words, suffix or piece | `name_parts:reload`, `name:*Reloader`, `name_sub:eload` |
| Files by path | `path:crates/server/*`, `path:*/tests/*`, `path_ext:hpp`, `path_text:auth` |
| A literal / an identifier / a pattern in source | `text_sub:"fn spawn("` / `text_ident:key_reloader` / `grep` on `text` |
| Concept or purpose | `doc:reload`, `text_words:reload`, or bare words |
| Docs and markdown | `unit_type:section AND text_prose:replication` |
| A config value | `data.package.name:serde` |
| Macros used | `macros:LOG_DEBUG` |

Add `AND repo:<name>` only if an index holds several repositories.

## When the index is not the tool

- Untracked files (until `git add`), generated code and code a macro writes are not in it.
- A result that contradicts what you just edited means the index is stale: `sync`.
- A row's `line_from`–`line_to` is the whole element; for a long one, report the line a grep
  gives, not the range.
