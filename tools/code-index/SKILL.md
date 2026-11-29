---
name: code-index
description: Load a git repository into a CameoDB code index (one row per function, class, struct, imports block…, every file rebuildable byte for byte), keep it in sync, and use it to navigate the codebase — find a definition, its declaration, callers, references, importers, implementations, members, tests, a file's outline, the lines matching a regular expression — and read only the lines that matter. Use when asked to index, load or sync a repository into CameoDB, and whenever you work in a repository that has a code index (an index named after the repository) before grepping or reading whole files.
---

# Code index: load a repository, then navigate it surgically

`tools/code-index/code_index.py` (in the cameodb repository) reads a repository's **git-tracked**
files and writes one row per code element into a CameoDB index named after the repository
(`cameodb`, `clickhouse`). A row is a function, a class, a struct, an impl head, an imports block,
the `}` that closes a block, a markdown section, a TOML table, or a 200-line chunk of any other
text file. Each row carries its exact text, its place (`path`, `line_from`, `line_to`, `seq`), its
structure (`parent_id`, `owner`, `depth`) and its links (`calls`, `refs`, `uses`, `bases`,
`trait`). The rows of a file, in `seq` order, are the file byte for byte.

Parsed: Rust, Python, C and C++ (a `.h` is C++ in a repository with C++ sources), shell;
markdown by heading; TOML by table.

## Where things are

| Piece | Where |
|---|---|
| This tool | `$CI/code_index.py`, where `$CI` is the directory holding this file, e.g. `~/Code/cameodb/tools/code-index` |
| The CameoDB node | `http://127.0.0.1:9480` by default, MCP at `/mcp` |
| The repository | Your working directory: the tool acts on the git repository it is run inside |

Your shell has no `code-index` alias: write the command in full, `uv run --project "$CI"
"$CI/code_index.py" <command>`, run from inside the repository (any folder of it).

## Part 1 — Load and sync a repository

**The node.** CameoDB is available on its default port, `http://127.0.0.1:9480`, or at
`CAMEODB_URL` when that is set. If it does not answer there, ask the user for the host and port,
and pass it to every command as `--url http://<host>:<port>` (your shell may not keep an
`export`); the MCP server is at `<url>/mcp`.

**Load** (requires `uv`; it installs Python and the parsers itself):

```bash
cd /path/to/repo
uv run --project "$CI" "$CI/code_index.py" schema    # create the index (name: the repo folder, lowercased)
uv run --project "$CI" "$CI/code_index.py" load      # every tracked file; replaces the repo's rows
uv run --project "$CI" "$CI/code_index.py" verify    # every file rebuilt from its rows; must say 0 failed
uv run --project "$CI" "$CI/code_index.py" sync      # later: only files whose content changed, added or removed
```

- `load` deletes the repository's rows first; `sync` compares each file's git blob id with the
  one stored and reloads only the difference. Both read the **working tree**, so uncommitted
  edits to tracked files are indexed too. Untracked and ignored files never are — a new file
  needs `git add` before `sync` sees it.
- `--root DIR` acts on another repository without `cd`; `--index NAME` overrides the index name;
  `--repo NAME` sets the `repo` value (default: folder name).
- `schema` again after the loader changes its fields. If it answers 409 or that columns are not
  built, run `schema --reset` then `load`.
- Report the counts the commands print (rows, files, seconds, `verify`'s failed count). A
  `verify` failure right after editing files only means the index is stale: `sync`, then verify.
- Scale seen: 98,576 files, 13.7 M lines → 496,867 rows, load 69 s, verify 47 s, sync of an
  unchanged tree 10 s. A 400-file repository loads in a few seconds.

Other commands, from the repository too:

```bash
uv run --project "$CI" "$CI/code_index.py" rebuild src/foo.rs           # print a file from its rows (path from the repo root)
uv run --project "$CI" "$CI/code_index.py" rebuild 'DB::Storage::read'  # print an element (declaration and definition) by symbol
uv run --project "$CI" "$CI/code_index.py" dump src/foo.rs              # rows as they would be written, nothing sent
```

## Part 2 — Navigate a repository through its index

Use the index **before** grep and before reading whole files. A query answers in milliseconds
with the element, its path and its exact line range; you then read only those lines.

### Before the first query

1. `list_indexes`: is there an index named after the repository (folder name, lowercased)? If
   not, offer Part 1 rather than falling back silently.
2. Freshness: if files changed since the last load (yours or the developer's), run `sync` —
   seconds on an ordinary repository. After you edit files, line numbers in the index are stale
   until the next `sync`.
3. Skip a full `describe_index`: the recipes below cover the fields, and the whole description
   is about 4,500 tokens. For a field they do not cover, describe just it:
   `describe_index` with `fields: ["macros"]`.
4. If `search_index` does not list a `grep` argument, the MCP session predates the node's
   current build: the inline form below works regardless, and reconnecting refreshes the tools.

### The workflow

1. **Locate** with a narrow query and a projection — never fetch `text` to look around:
   `fields: ["path","unit_type","symbol","line_from","line_to","signature"]`. A projected answer
   is a table: `columns` once, then one array per hit in `rows`, in that order.
2. **Read** only the range: `Read(path, offset=line_from, limit=line_to-line_from+1)`, or ask
   for `text` on the one hit you need (`id:"path#00012"` is the fastest lookup).
3. **Expand** along links — callers, references, members — one query each, instead of opening
   files to follow them.
4. **Count** with `limit: 0` before asking for a long list; one search returns at most 10,000.

### Recipes

Add `AND repo:<name>` only if an index holds several repositories (normally it holds one).

| Question | Query (fields to project) |
|---|---|
| Where is `KeyReloader` defined? | `name:KeyReloader AND NOT unit_type:end` |
| An exact qualified element | `symbol:"server::key_watch::spawn"`; C++ `symbol:"DB::StorageMergeTree::read"` |
| Declaration vs definition (C/C++, Rust traits) | add `AND is_declaration:true` / `false` — same `symbol`, header and source file |
| Outline of a file | `path:"src/auth.rs" AND depth:1`, sort `seq` asc (`seq,unit_type,name,line_from,line_to,signature`) |
| Methods / members of a type | `owner:Db AND unit_type:fn`; the type's own row lists them in `members` |
| Who calls `spawn`? | `calls:spawn` (bare name) or `calls:"key_watch::spawn"` (path as written). A call inside a macro's arguments (`assert_eq!(spawn(…))`) is not in `calls`: add `OR text_ident:spawn` to catch those |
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
| An exact identifier anywhere in code | `text_ident:key_reloader` (whole identifier, any case) |
| Concept / purpose | `doc:reload AND unit_type:fn` (doc comments, stemmed); or bare words (default fields) |
| Docs and markdown | `unit_type:section AND text_prose:"replication"` |
| A config value | `data.package.name:serde`, `data.workspace.dependencies.tokio.version:1*` |
| Macros used | `macros:LOG_DEBUG`, `macros:info` |

### Know the fields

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

### When the index is not the tool

- A grep pattern needs a literal of three characters or more (`fn\s+\w+_reload\(` has
  `_reload(`), or a narrow query beside it; the answer's `grep.partial: true` means more
  candidates than a search verifies — narrow with `path:` or `lang:`.
- Untracked files (until `git add`), generated code, and code a macro writes are not in it.
- A result that contradicts what you just edited: the index is stale — `sync`.
- To read a whole file in order, `Read` it; `rebuild` exists to prove the index, not to replace
  the file system.

### Pitfalls

- `AND`, `OR`, `NOT`, `TO`, `IN` count only in uppercase; terms without an operator are ORed.
- Quote values holding `:`, `/`, spaces or punctuation: `symbol:"a::b"`, `path:"src/x.rs"`.
- A dropped clause fails the call and names it — fix the clause, do not resend.
- `limit` above 10,000 is refused; page with `offset` (window ≤ 10,000) or narrow the query.
