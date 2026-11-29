# Code index: load and sync a repository

The part of the code-index skill for putting a repository into CameoDB and keeping it current.
Navigating an index that exists is in [SKILL.md](SKILL.md).

## Where things are

| Piece | Where |
|---|---|
| This tool | `$CI/code_index.py`, where `$CI` is the directory holding this file, e.g. `~/Code/cameodb/tools/code-index` |
| The CameoDB node | `http://127.0.0.1:9480` by default, MCP at `/mcp` |
| The repository | Your working directory: the tool acts on the git repository it is run inside |

Your shell has no `code-index` alias: write the command in full, `uv run --project "$CI"
"$CI/code_index.py" <command>`, run from inside the repository (any folder of it).

**The node.** CameoDB is available on its default port, `http://127.0.0.1:9480`, or at
`CAMEODB_URL` when that is set. If it does not answer there, ask the user for the host and port,
and pass it to every command as `--url http://<host>:<port>` (your shell may not keep an
`export`); the MCP server is at `<url>/mcp`.

## Load and sync

Requires `uv`; it installs Python and the parsers itself.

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
- After the loader itself changes, `sync` is not enough — unchanged files keep their old rows:
  `load` again.
- `--root DIR` acts on another repository without `cd`; `--index NAME` overrides the index name;
  `--repo NAME` sets the `repo` value (default: folder name).
- `schema` again after the loader changes its fields. If it answers 409 or that columns are not
  built, run `schema --reset` then `load`.
- Report the counts the commands print (rows, files, seconds, `verify`'s failed count). A
  `verify` failure right after editing files only means the index is stale: `sync`, then verify.
- Scale seen: 98,576 files, 13.7 M lines → 496,867 rows, load 72 s, verify 49 s, sync of an
  unchanged tree 10 s. A 400-file repository loads in a few seconds.

## Other commands

From the repository too:

```bash
uv run --project "$CI" "$CI/code_index.py" rebuild src/foo.rs           # print a file from its rows (path from the repo root)
uv run --project "$CI" "$CI/code_index.py" rebuild 'DB::Storage::read'  # print an element (declaration and definition) by symbol
uv run --project "$CI" "$CI/code_index.py" dump src/foo.rs              # rows as they would be written, nothing sent
```

`rebuild` exists to prove the index, not to replace the file system: to read a file, `Read` it.
