---
name: code-index
description: Load a git repository into a CameoDB code index (one row per function, class, struct, imports block…, every file rebuildable byte for byte), keep it in sync, and use it to navigate the codebase — find a definition, its declaration, callers, references, importers, implementations, members, tests, a file's outline — and read only the lines that matter. Use when asked to index, load or sync a repository into CameoDB, and whenever you work in a repository that has a code index (an index named after the repository) before grepping or reading whole files.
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

`$CI` below is the directory holding this file, e.g. `~/Code/cameodb/tools/code-index`.

## Part 1 — Load and sync a repository

Requirements: a CameoDB node (default `http://127.0.0.1:9480`; `--url` or `CAMEODB_URL` for
another) and `uv`. Run from inside the repository; `--root` points elsewhere.

```bash
cd /path/to/repo
uv run --project $CI $CI/code_index.py schema    # create the index (name: the repo folder, lowercased)
uv run --project $CI $CI/code_index.py load      # every tracked file; replaces the repo's rows
uv run --project $CI $CI/code_index.py verify    # every file rebuilt from its rows; must say 0 failed
uv run --project $CI $CI/code_index.py sync      # later: only files whose content changed, added or removed
```

- `load` deletes the repository's rows first; `sync` compares each file's git blob id with the
  one stored and reloads only the difference. Both read the **working tree**, so uncommitted
  edits are indexed too. Untracked and ignored files never are.
- `--index NAME` overrides the name; `--repo NAME` sets the `repo` value (default: folder name).
- `schema` again after the loader changes its fields. If it answers that columns are not built,
  run `schema --reset` then `load`.
- Report the counts the commands print (rows, files, seconds, `verify`'s failed count). A
  `verify` failure right after editing files only means the index is stale: `sync`, then verify.
- Scale seen: 98,576 files, 13.7 M lines → 496,867 rows, load 69 s, verify 47 s, sync of an
  unchanged tree 10 s. A 400-file repository loads in a few seconds.

Other commands:

```bash
uv run --project $CI $CI/code_index.py rebuild src/foo.rs           # print a file from its rows
uv run --project $CI $CI/code_index.py rebuild 'DB::Storage::read'  # print an element (declaration and definition) by symbol
uv run --project $CI $CI/code_index.py dump src/foo.rs              # rows as they would be written, nothing sent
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
3. The fields below are described in the index itself; `describe_index` shows them.

### The workflow

1. **Locate** with a narrow query and a projection — never fetch `text` to look around:
   `fields: ["path","unit_type","symbol","line_from","line_to","signature"]`.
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
| Who calls `spawn`? | `calls:spawn` (bare name) or `calls:"key_watch::spawn"` (path as written) |
| Who mentions a type or identifier in code? | `refs:KeyReloader` (comments and strings excluded) |
| Who imports it? | `uses:"crate::auth::KeyReloader"`; C/C++ `uses:"Interpreters/Context.h"` |
| Implementations of a trait | `trait:Display` (Rust impl rows) |
| Subclasses | `bases:IStorage AND is_declaration:false` (C++ and Python) |
| Tests touching something | `is_test:true AND calls:reload`; production code only: `test_code:false` |
| Name by its words, any convention | `name_parts:reload` → `KeyReloader`, `reload_keys`, `reloading` |
| Name by suffix / any piece | `name:*Reloader`, `name_sub:eload` (3+ chars, any case) |
| Files by path | `path:crates/server/*`, `path:*.rs`, `path:*/tests/*`, `path_ext:hpp`, `path_text:auth` |
| A literal in source (grep) | `text_sub:"fn spawn("` — any case, 3+ chars, across punctuation; quote it |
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

- Regular expressions over text: not yet (planned); use grep for a pattern, `text_sub` for a
  literal.
- Untracked files, generated code, and code a macro writes are not in it.
- A result that contradicts what you just edited: the index is stale — `sync`.
- To read a whole file in order, `Read` it; `rebuild` exists to prove the index, not to replace
  the file system.

### Pitfalls

- `AND`, `OR`, `NOT`, `TO`, `IN` count only in uppercase; terms without an operator are ORed.
- Quote values holding `:`, `/`, spaces or punctuation: `symbol:"a::b"`, `path:"src/x.rs"`.
- A dropped clause fails the call and names it — fix the clause, do not resend.
- `limit` above 10,000 is refused; page with `offset` (window ≤ 10,000) or narrow the query.
