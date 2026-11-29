# code-index

Index a git repository into CameoDB, one row per code element, and search it by structure:
where a function is defined and declared, who calls it, who imports a header, what a class
derives from, which tests touch it — in milliseconds, with exact line ranges.

```
$ uv run --project $CI $CI/code_index.py load
deleted 0 rows of ClickHouse
loaded 496867 rows from 98576 files          # 13.7 M lines, 69 s
$ uv run --project $CI $CI/code_index.py verify
98576 files: 91786 rebuilt byte for byte, 6790 without text (binary or large), 0 failed
```

## What gets indexed

- Only **git-tracked** files (`git ls-files`), read from the working tree, so uncommitted edits
  are included and ignored or untracked files never are.
- **One row per element**: a function, a class or struct, an impl head, an imports block, a
  namespace, the `}` that closes a block (an `end` row), a markdown section, a TOML table. Other
  text files are cut into chunks of 200 lines. A file is its rows in `seq` order — concatenated,
  they are the file byte for byte, which `verify` checks.
- **Parsed with tree-sitter**: Rust, Python, C, C++ (a `.h` is C++ in a repository with C++
  sources), shell. Binary files and text files above 2 MB get a file row without text.
- Each row carries its text, place (`path`, `line_from`, `line_to`), structure (`symbol`,
  `owner`, `parent_id`, `depth`, `members`), links (`calls`, `refs`, `uses`, `bases`, `trait`)
  and flags (`is_test`, `test_code`, `is_declaration`, `visibility`). Every field is described in
  the index itself: `GET /api/<index>/_config` or MCP `describe_index`.

The index is named after the repository folder, lowercased: `~/Code/ClickHouse` → `clickhouse`.
One node holds as many repositories as you load.

## Requirements

- A running CameoDB node. Default `http://127.0.0.1:9480`; set `CAMEODB_URL` or pass `--url`.
- [uv](https://docs.astral.sh/uv/). Python and the tree-sitter grammars are installed by uv on
  first run from `pyproject.toml` / `uv.lock`.

## Quick start

```bash
export CI=~/Code/cameodb/tools/code-index      # wherever this directory is
alias code-index='uv run --project $CI $CI/code_index.py'

cd ~/Code/my-repo
code-index schema      # create the index `my-repo`
code-index load        # index every tracked file
code-index verify      # prove every file rebuilds from its rows: 0 failed
```

## Keeping it in sync

```bash
code-index sync        # reload only files whose content changed; drop files that are gone
```

`sync` compares each file's git blob id with the one stored on its file row, so an unchanged
tree costs a hash of every file and one listing (10 s for 98,576 files; well under a second for
a few hundred). Run it after you pull, switch branches or edit — or let git do it:

```bash
# .git/hooks/post-commit, post-merge and post-checkout (chmod +x each)
#!/bin/sh
CI="$HOME/Code/cameodb/tools/code-index"     # hooks do not see your shell's variables
uv run --project "$CI" "$CI/code_index.py" sync >/dev/null 2>&1 &
```

`load` replaces all of the repository's rows; use it after changing the loader's schema or when
`verify` reports failures that `sync` does not fix.

## Commands

| Command | Does |
|---|---|
| `schema` | Create or update the index's schema (fields and descriptions). `--reset` empties the index when a change needs it; then `load`. |
| `load` | Delete the repository's rows and index every tracked file. |
| `sync` | Reindex files whose content changed, add new ones, remove deleted ones. |
| `verify` | Rebuild every file from its rows and compare with disk. |
| `rebuild PATH` | Print a file from its rows. |
| `rebuild SYMBOL` | Print an element by symbol — a C++ method's declaration and definition, a whole class or impl up to its end. |
| `dump PATH` | Print the rows a file would get, without writing. |

Options: `--root DIR` (repository; default the current directory), `--index NAME` (default the
repository name, lowercased), `--repo NAME` (the `repo` value; default the folder name),
`--url URL`.

## Searching

From the HTTP API:

```bash
curl -s localhost:9480/api/my-repo/search -H 'content-type: application/json' \
  -d '{"query": "calls:spawn AND test_code:false", "fields": ["path","symbol","line_from"], "limit": 20}'
```

From an AI agent, through CameoDB's MCP server (`http://localhost:9480/mcp`): `search_index`
with `index`, `query`, `fields`. A few queries:

| Find | Query |
|---|---|
| A definition | `name:KeyReloader AND NOT unit_type:end` |
| An element by qualified name | `symbol:"DB::StorageMergeTree::read"` |
| A file's outline | `path:"src/auth.rs" AND depth:1`, sorted by `seq` |
| Callers | `calls:spawn` |
| Importers of a header | `uses:"Interpreters/Context.h"` |
| Subclasses | `bases:IStorage AND is_declaration:false` |
| Methods of a type | `owner:Db AND unit_type:fn` |
| Tests touching a function | `is_test:true AND calls:reload` |
| A literal in source | `text_sub:"fn spawn("` |
| By a word of a name | `name_parts:reload` |

[SKILL.md](SKILL.md) is the full guide for agents: the navigation workflow, every recipe and the
pitfalls.

## Using it from AI tools

`SKILL.md` is an agent skill (front matter `name: code-index`). Point a tool at this directory:

- **Claude Code**: link it as a skill — per repository
  `ln -s $CI .claude/skills/code-index`, or for every project `ln -s $CI ~/.claude/skills/code-index`.
- **Other agents**: reference `SKILL.md` from the project's agent instructions (`AGENTS.md`,
  `CLAUDE.md`, rules files): "To navigate this codebase use the CameoDB code index; see
  `<path>/tools/code-index/SKILL.md`."

Agents also need the CameoDB MCP server configured (`http://localhost:9480/mcp`, or the
node's URL), or they can use the HTTP API with `curl`.

## Limits

- One search returns at most 10,000 hits (`[security.limits] max_search_limit`); count with
  `limit 0`, narrow, or page. The loader itself pages past it.
- No regular expressions over text yet; `text_sub` matches literals of three characters or more.
- Code a macro writes, and constructs the C/C++ parser cannot read without the preprocessor (a
  macro opening a namespace), get coarser rows — they still rebuild byte for byte.
- The index reflects the last `load` or `sync`.
