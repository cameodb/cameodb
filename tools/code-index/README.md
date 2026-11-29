# code-index

Index a git repository into CameoDB, one row per code element, and search it by structure:
where a function is defined and declared, who calls it, who imports a header, what a class
derives from, which tests touch it, which lines match a regular expression — in milliseconds,
with exact line ranges. Built for AI agents navigating a codebase, and just as usable from a
terminal.

```
~/Code/ClickHouse$ code-index load
deleted 0 rows of ClickHouse
loaded 496867 rows from 98576 files          # 13.7 M lines, 69 s
~/Code/ClickHouse$ code-index verify
98576 files: 91786 rebuilt byte for byte, 6790 without text (binary or large), 0 failed
```

No CameoDB experience is needed. You start one CameoDB process with no configuration, point
this tool at your repository, and search.

## How the pieces fit

| Piece | What it is | Where it lives |
|---|---|---|
| CameoDB node | The database: one program, `cameodb`, serving `http://127.0.0.1:9480` | A downloaded binary, a Docker container, or your own build — see step 1 |
| Node data | Everything the node stores, every repository you index | `./data/cameodb` under the directory you **start the node from** (with Docker: the directory you mount) |
| code-index | This tool: reads your repository and writes it into the node | `<cameodb>/tools/code-index/code_index.py`, run with `uv` |
| Your repository | Any git repository | Wherever it is; you run the tool from inside it |

Below, `<cameodb>` is where you cloned the cameodb repository, e.g. `~/Code/cameodb`.

## 1. Get the tools

You always need:

- **The cameodb repository**, cloned anywhere — it holds this tool:
  `git clone <cameodb repository URL> ~/Code/cameodb`.
- **[uv](https://docs.astral.sh/uv/)**, to run the tool. It installs the Python version and the
  tree-sitter parsers the tool needs on first run — you install nothing else.
- **git**, which your repository already has.

And the CameoDB node, one of three ways. The code index needs CameoDB 0.3.11 or later (its
analyzers, ghost fields and regex search are newer than 0.3.10); if the download or image is
older, build it yourself.

**A. Download** a binary or a distribution package for your system from
[cameodb.com/downloads](https://cameodb.com/downloads). Put the `cameodb` program anywhere —
`~/bin/cameodb`, `/usr/local/bin/cameodb` — or install the package, which puts it on your `PATH`.

**B. Docker**, the latest image: `cameodb/cameodb:latest`. Nothing to install but Docker; how to
run it is in step 2.

**C. Build from source**, with [Rust](https://rustup.rs) (the repository pins its toolchain, so
`cargo` picks the right version itself). A few minutes, and again after you pull new cameodb
changes:

```bash
cd ~/Code/cameodb
cargo build --release
# the program is now ~/Code/cameodb/target/release/cameodb
```

## 2. Start CameoDB

Run it with **no parameters**. The defaults are a private, single-machine node that suits code
indexes as they are: it listens on `127.0.0.1:9480` (this machine only), has no authentication,
and needs no config file. The examples use the self-built path; with a download, run `cameodb`
(or its full path) instead of `./target/release/cameodb`.

Pick one directory to start it from and always use the same one — the node keeps its data in
`./data/cameodb` relative to where it starts. Started from another directory, it starts empty
there, and your indexes look gone (they are not; they are under the first directory).

**In the foreground**, in a terminal you keep open (stop it with Ctrl+C):

```bash
cd ~/Code/cameodb                     # data goes to ~/Code/cameodb/data/cameodb (git-ignored)
./target/release/cameodb
```

**In the background**, with its output in a log file:

```bash
cd ~/Code/cameodb
nohup ./target/release/cameodb > cameodb.log 2>&1 &
```

Stop a background node with `pkill -x cameodb` (it shuts down cleanly on that signal).

Check it is up:

```bash
curl -s http://127.0.0.1:9480/_cluster/health      # {"status":"green", ...}
curl -s http://127.0.0.1:9480/_indexes             # the indexes it holds
```

The node does not need to run from the cameodb directory — any fixed directory works, e.g.
`mkdir ~/cameodb-data && cd ~/cameodb-data && cameodb`. If a `cameodb.toml` exists in the
directory you start from, the node reads it; with none, the defaults above apply.

**With Docker**, the data lives in the directory you mount, so the container can be removed and
started again without losing it. Publishing the port on `127.0.0.1` keeps the node reachable from
this machine only, as the plain binary is:

```bash
mkdir -p ~/cameodb-data && sudo chown -R 65532:65532 ~/cameodb-data   # the image runs as uid 65532
docker run -d --name cameodb \
  -p 127.0.0.1:9480:9480 \
  -v ~/cameodb-data:/data/cameodb \
  cameodb/cameodb:latest
```

Stop it with `docker stop cameodb`, start it again with `docker start cameodb`; `docker logs
cameodb` shows its output. The health check above is the same.

## 3. Set up the command

The tool is a Python script run through `uv`. `--project` tells uv where the tool's
dependencies are declared; the directory you run it **from** is your repository. Put these two
lines in your shell profile (`~/.zshrc`, `~/.bashrc`):

```bash
export CI=~/Code/cameodb/tools/code-index          # where this README is
alias code-index='uv run --project "$CI" "$CI/code_index.py"'
```

Every example below uses `code-index`; without the alias, write
`uv run --project ~/Code/cameodb/tools/code-index ~/Code/cameodb/tools/code-index/code_index.py`
in its place.

## 4. Index a repository

Run from **inside the repository** — its root or any folder in it; the tool finds the root
with git:

```bash
cd ~/Code/my-repo
code-index schema      # once: create the index `my-repo` and its fields
code-index load        # read every tracked file and write its rows
code-index verify      # rebuild every file from its rows and compare: must say 0 failed
```

- The index is named after the repository's folder, lowercased: `~/Code/ClickHouse` →
  `clickhouse`. One node holds as many repositories as you index.
- Only **git-tracked** files are read (`git ls-files`), from the working tree: uncommitted edits
  to tracked files are included; new files are included once you `git add` them; ignored files
  never are.
- A 400-file repository loads in a few seconds; 98,576 files take about a minute.

To index a repository without `cd`-ing into it: `code-index load --root ~/Code/my-repo`.

## 5. Keep it in sync

```bash
cd ~/Code/my-repo
code-index sync        # reindex only files whose content changed; add new ones; drop deleted ones
```

`sync` compares each file's git blob id with the one stored, so on an unchanged tree it costs a
hash of every file: under a second for a few hundred files, 10 s for 98,576. Run it after you
pull, switch branches or edit — or let git run it. Git runs hooks from the repository root, so
the hook needs only the tool's path:

```bash
# save as .git/hooks/post-commit, post-merge and post-checkout in your repository; chmod +x each
#!/bin/sh
CI="$HOME/Code/cameodb/tools/code-index"     # hooks do not see your shell's variables or aliases
uv run --project "$CI" "$CI/code_index.py" sync >/dev/null 2>&1 &
```

## Commands

All commands run from inside the repository they act on (or name it with `--root`).

| Command | Does | When |
|---|---|---|
| `code-index schema` | Create the index, or update its fields and descriptions | First time; after updating cameodb if the tool's fields changed |
| `code-index schema --reset` | The same, emptying the index when a field change needs it | When `schema` says to; then `load` |
| `code-index load` | Delete the repository's rows and index every tracked file | First time; after `schema --reset`; when `sync` cannot fix `verify` |
| `code-index sync` | Reindex changed files, add new ones, remove deleted ones | After any change |
| `code-index verify` | Rebuild every file from its rows and compare with disk | After `load`; any time you doubt the index |
| `code-index rebuild PATH` | Print a file as the index holds it (`PATH` from the repository root) | Checking one file |
| `code-index rebuild SYMBOL` | Print an element by qualified name: a C++ method's declaration and definition, a class or impl to its end | `code-index rebuild 'DB::StorageMergeTree::read'` |
| `code-index dump PATH` | Print the rows a file would get, writing nothing | Seeing how a file is cut |

Options, for every command:

| Option | Default | Meaning |
|---|---|---|
| `--root DIR` | the current directory | The repository (any folder in it) |
| `--index NAME` | the repository's folder name, lowercased | The index to write |
| `--repo NAME` | the repository's folder name | The `repo` value on every row |
| `--url URL` | `$CAMEODB_URL`, else `http://127.0.0.1:9480` | The node |

## What gets indexed

- **One row per element**: a function, a class or struct, an impl head, an imports block, a
  namespace, the `}` that closes a block (an `end` row), a markdown section, a TOML table. Other
  text files are cut into chunks of 200 lines. A file's rows in `seq` order are the file byte
  for byte, which `verify` checks.
- **Parsed with tree-sitter**: Rust, Python, C, C++ (a `.h` is C++ in a repository with C++
  sources), shell. Binary files and text files above 2 MB get a file row without text.
- Each row carries its text, place (`path`, `line_from`, `line_to`), structure (`symbol`,
  `owner`, `parent_id`, `depth`, `members`), links (`calls`, `refs`, `uses`, `bases`, `trait`)
  and flags (`is_test`, `test_code`, `is_declaration`, `visibility`). Every field is described in
  the index itself: `curl -s http://127.0.0.1:9480/api/my-repo/_config`, or MCP `describe_index`.

## Searching

From a terminal, with the HTTP API:

```bash
# who calls `spawn`, outside tests
curl -s http://127.0.0.1:9480/api/my-repo/search -H 'content-type: application/json' \
  -d '{"query": "calls:spawn AND test_code:false", "fields": ["path","symbol","line_from"], "limit": 20}'

# a regular expression over the source, with the matching lines
curl -s http://127.0.0.1:9480/api/my-repo/search -H 'content-type: application/json' \
  -d '{"query": "lang:rust", "fields": ["path","line_from"], "limit": 20,
       "grep": {"field": "text", "pattern": "fn\\s+\\w+_reload\\("}}'
```

A grep hit carries `_grep.lines`: each matching line's number within the row, its text and the
byte ranges of the matches. The line in the file is `line_from + line - 1`.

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
| By a word of a name | `name_parts:reload` |
| Names by pattern | `name:/.*[Rr]eload.*/` (a whole name; anchored at both ends) |
| A literal in source | `text_sub:"fn spawn("` |
| A pattern in source | `grep` as above, or inline: `lang:rust grep text:/fn\s+\w+_reload\(/` |

[SKILL.md](SKILL.md) has the recipes and the navigation workflow; each field is described in the index itself (`describe_index`).

## Using it from AI tools

Agents reach the node through its MCP server at `http://127.0.0.1:9480/mcp` (tools
`list_indexes`, `describe_index`, `search_index`, …), and learn how to use the index from
[SKILL.md](SKILL.md), an agent skill (front matter `name: code-index`). The skill is about
navigating; loading and syncing are in [LOADING.md](LOADING.md) beside it, which the skill sends an
agent to only when it has to load or sync. It leaves out what CameoDB already tells an agent — the
query syntax in the tool descriptions, each field in the index's own descriptions — so a navigating
agent reads 6 KB.

**Claude Code**, from your repository:

```bash
cd ~/Code/my-repo
claude mcp add --transport http cameodb http://127.0.0.1:9480/mcp   # the node's tools
mkdir -p .claude/skills && ln -s "$CI" .claude/skills/code-index      # the skill, this repository
# or for every project: mkdir -p ~/.claude/skills && ln -s "$CI" ~/.claude/skills/code-index
```

**Other agents**: configure the same MCP URL, and add to the project's agent instructions
(`AGENTS.md`, `CLAUDE.md`, rules files): "To navigate this codebase use the CameoDB code index;
see `~/Code/cameodb/tools/code-index/SKILL.md`." Without MCP, an agent can use the HTTP API
with `curl` as above.

After you rebuild and restart the node, reconnect the agent's MCP session: clients keep the tool
list they read at connect time.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `Connection refused` | The node is not running: start it (step 2), or `docker start cameodb`. On another port or machine: `--url` or `CAMEODB_URL`. |
| The index is empty or missing after a restart | The node was started from a different directory, so it opened a different `./data/cameodb` (with Docker: a different mounted directory). Stop it and start it from the directory you used before. |
| A field or the `grep` option is refused as unknown | The node is older than 0.3.11: download a newer one, pull `cameodb/cameodb:latest`, or build from source (step 1). |
| `schema` answers 409, or says columns are not built | The tool's fields changed in a way the existing rows cannot take: `code-index schema --reset`, then `code-index load`. |
| `verify` reports failed files | Files changed since the last load or sync: `code-index sync`, then `verify`. Still failing: `load`. |
| A file is not found | It is untracked: `git add` it, then `sync`. |
| `uv: command not found` | Install uv: [docs.astral.sh/uv](https://docs.astral.sh/uv/). |

## Limits

- One search returns at most 10,000 hits; count with `"limit": 0`, narrow the query, or page with
  `offset`. The tool itself pages past it.
- A grep pattern needs a literal of three characters or more (`fn\s+\w+_reload\(` has
  `_reload(`) unless the rest of the query is narrow. The node verifies at most 50,000 candidates
  per shard (`[search] grep_max_candidates`); past it the answer says `"partial": true`.
- Code a macro writes, and constructs the C/C++ parser cannot read without the preprocessor (a
  macro opening a namespace), get coarser rows — they still rebuild byte for byte.
- The index reflects the last `load` or `sync`.
