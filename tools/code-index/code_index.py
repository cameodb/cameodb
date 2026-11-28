#!/usr/bin/env python3
"""Index a git repository's tracked files into CameoDB, one row per structural unit of code.

Every byte of a tracked text file belongs to exactly one row, and a file is its rows sorted by
`seq`: concatenating their `text` gives the file back byte for byte. A row is a code element —
an imports block, a function, a struct, an impl head, the `}` that closes it — with the doc
comment and attributes written above it, so search lands on the element and a rebuild needs
nothing but the rows.

    uv run python code_index.py schema                  # PUT the schema of index `code`
    uv run python code_index.py load                    # every tracked file (empties the repo's rows first)
    uv run python code_index.py sync                    # only files whose content changed, added or removed
    uv run python code_index.py verify                  # rebuild every file from its rows, compare with disk
    uv run python code_index.py rebuild crates/server/src/key_watch.rs
    uv run python code_index.py rebuild server::key_watch::spawn      # one element, by symbol
    uv run python code_index.py dump crates/server/src/key_watch.rs   # the rows, as they would be written

Only `git ls-files` is read, so ignored and untracked paths never get a row. Standard library plus
tree-sitter. The index name defaults to `code` (one repository per local node); `--index` and
`--repo` name it otherwise when one node holds many repositories.
"""
import argparse, hashlib, json, os, re, subprocess, sys, tomllib, urllib.error, urllib.request
from pathlib import Path

from tree_sitter import Language, Parser
import tree_sitter_bash, tree_sitter_python, tree_sitter_rust

BASE_URL = os.environ.get('CAMEODB_URL', 'http://127.0.0.1:9480')
MAX_TEXT_BYTES = 2_000_000          # a tracked text file above this gets a file row without its text
BATCH_BYTES = 8_000_000

PARSERS = {
    'rust': Parser(Language(tree_sitter_rust.language())),
    'python': Parser(Language(tree_sitter_python.language())),
    'bash': Parser(Language(tree_sitter_bash.language())),
}
LANG_BY_EXT = {'.rs': 'rust', '.py': 'python', '.sh': 'bash', '.bash': 'bash', '.md': 'markdown',
               '.toml': 'toml', '.lock': 'toml', '.json': 'json', '.yml': 'yaml', '.yaml': 'yaml',
               '.ps1': 'powershell', '.tsv': 'tsv', '.csv': 'csv', '.txt': 'text', '.html': 'html',
               '.js': 'javascript', '.ts': 'typescript', '.css': 'css', '.sql': 'sql'}
LANG_BY_NAME = {'Dockerfile': 'dockerfile', 'Makefile': 'make', 'LICENSE': 'text'}

# ---------------------------------------------------------------------------------------- schema

DESCRIPTION = ('Source code of git repositories, one row per structural element: file, imports, fn, '
               'struct, enum, trait, impl, mod, const, macro, end (closing brace), markdown section, '
               'toml table. A file is its rows in order: path:<path> sort seq asc, concatenated text. '
               'Find a definition by name or symbol; who calls or uses it by calls or refs.')

# name: (type, tokenizer, description, extra)
FIELDS = {
    'repo': ('string', None, 'Repository the row belongs to, e.g. cameodb'),
    'path': ('string', None, 'File path from the repository root, e.g. crates/server/src/auth.rs; path:crates/server/* for a subtree'),
    'path_text': ('text', 'default', 'The path split into words: path_text:auth finds crates/server/src/auth.rs', {'ghost': {'source': 'path'}}),
    'path_rev': ('text', 'raw', 'The path reversed, for a suffix: path:*.rs or path:*/tests/mod.rs runs on it, in case as written', {'ghost': {'source': 'path', 'fn': 'reverse'}}),
    'path_sub': ('text', 'trigram', 'Any piece of the path, three characters or more, in any case: path:*/tests/* runs on it', {'ghost': {'source': 'path'}}),
    'path_ext': ('text', 'raw_fold', 'Extension of the file, any case: path_ext:rs, path_ext:hpp', {'ghost': {'source': 'path', 'fn': 'extension'}}),
    'dir': ('string', None, 'Directory of the file, e.g. crates/server/src'),
    'file_name': ('string', None, 'File name, e.g. auth.rs'),
    'lang': ('string', None, 'Language of the file: rust, python, bash, markdown, toml, json, yaml, text …'),
    'crate': ('string', None, 'Rust crate (package name) the file belongs to, e.g. server, storage'),
    'seq': ('u64', None, 'Order of the row within its file, from 0 (the file row). A file is its rows sorted by seq', {'fast': True}),
    'unit_type': ('string', None, 'Kind of element: file, imports, fn, struct, enum, union, trait, impl, mod, const, static, type, macro, macro_call, end, section, table, script, chunk, item'),
    'parent_id': ('string', None, 'id of the enclosing element: the impl, trait or mod a fn sits in, else the file row'),
    'depth': ('i64', None, 'Nesting depth: 0 file, 1 top-level element, 2 inside an impl, trait or mod …; heading level for markdown'),
    'owner': ('string', None, 'Type, trait or module the element sits in: the impl type for a method'),
    'name': ('string', None, 'Name of the element as written: KeyReloader, spawn, tests'),
    'name_text': ('text', 'code_ident', 'The name whole, in any case: name_text:key_reloader finds KEY_RELOADER, not KeyReloader', {'ghost': {'source': 'name'}}),
    'name_parts': ('text', 'code_stem', 'The words of the name, stemmed: name_parts:reload finds KeyReloader, reload_keys, reloading', {'ghost': {'source': 'name'}}),
    'name_sub': ('text', 'trigram', 'Any piece of the name, three characters or more, in any case: name_sub:eload finds KeyReloader; name:*eload* runs on it', {'ghost': {'source': 'name'}}),
    'name_rev': ('text', 'raw_fold', 'The name reversed, for a suffix in any case: name:*Reloader runs on it and finds KeyReloader', {'ghost': {'source': 'name', 'fn': 'reverse'}}),
    'symbol': ('string', None, 'Qualified name: crate::module::Type::method in Rust, module.Class.method in Python'),
    'signature': ('text', 'code', 'Declaration up to the body, whitespace collapsed, identifiers read as words: signature:"key reloader" finds Arc<KeyReloader>'),
    'doc': ('text', 'en_stem', 'Doc comments (///, //!, docstrings) without the comment markers, stemmed: what the element is for'),
    'text': ('text', 'default', 'Exact source text of the row, comments, attributes and trailing blank lines included; rows of a file concatenated in seq order are the file'),
    'text_words': ('text', 'code', 'The text of a code or config file with identifiers read as words: text_words:KeyReloader finds key_reloader and "key reloader" in a comment',
                   {'ghost': {'source': 'text', 'when': {'field': 'lang', 'not_in': ['markdown', 'text', 'tsv', 'csv']}}}),
    'text_ident': ('text', 'code_ident', 'The text of a code or config file, identifiers whole: text_ident:key_reloader finds that identifier only, in any case',
                   {'ghost': {'source': 'text', 'when': {'field': 'lang', 'not_in': ['markdown', 'text', 'tsv', 'csv']}}}),
    'text_prose': ('text', 'en_stem', 'The text of markdown and plain-text files, English stemmed',
                   {'ghost': {'source': 'text', 'when': {'field': 'lang', 'in': ['markdown', 'text']}}}),
    'text_sub': ('text', 'trigram', 'Any piece of the source text, three characters or more, in any case, across spaces and punctuation: '
                 'text_sub:"fn spawn(" or text_sub:"Arc<Key". Quote a value holding a space or punctuation',
                 {'ghost': {'source': 'text'}}),
    'data': ('json', None, 'Parsed content of a TOML table row or of a JSON file loaded as one row, by path and type: '
             'data.workspace.dependencies.tokio.version:1*, data.package.name:serde, data.package.edition:2024'),
    'attrs': ('string', None, 'Attributes as written inside #[…]: test, tokio::test, cfg(test), derive(Debug, Clone)'),
    'derives': ('string', None, 'Traits derived: Debug, Clone, Serialize'),
    'visibility': ('string', None, 'pub, pub(crate), pub(super) or private'),
    'trait': ('string', None, 'Trait an impl implements: impl Display for X has trait Display'),
    'is_async': ('boolean', None, 'An async fn'),
    'is_test': ('boolean', None, 'A test function (#[test], #[tokio::test], test_* in Python)'),
    'test_code': ('boolean', None, 'The row is test code: a test, inside #[cfg(test)], or under a tests/ directory'),
    'members': ('string', None, 'Names declared inside the element: fields and variants of a struct or enum, items of an impl, trait or mod'),
    'calls': ('string', None, 'Functions and methods the element calls: bare names (spawn, reload) and paths as written (Arc::new)'),
    'refs': ('string', None, 'Identifiers and type names the element mentions in code, comments and strings left out'),
    'macros': ('string', None, 'Macros the element invokes: info, warn, format, json'),
    'uses': ('string', None, 'Imported paths of an imports row, expanded: std::sync::Arc, crate::auth::KeyReloader'),
    'line_from': ('i64', None, 'First line of the row in its file, from 1'),
    'line_to': ('i64', None, 'Last line of the row in its file'),
    'lines': ('i64', None, 'Lines of the row; on the file row, of the whole file'),
    'bytes': ('u64', None, 'Bytes of the row; on the file row, of the whole file'),
    'hash': ('string', None, 'SHA-1 of the row text, to compare rows across loads'),
    'blob': ('string', None, 'File row only: git blob id of the content loaded (git hash-object); sync reloads a file when it differs'),
    'commit': ('string', None, 'HEAD commit when the file was loaded'),
    'content': ('string', None, 'File row only: text (rows hold the text), binary or omitted (text file above the size limit)'),
}
DEFAULT_FIELDS = ['name_parts', 'signature', 'doc', 'text_words', 'text_prose', 'path_text']


HISTORY = Path(__file__).resolve().parent / 'history'


def save_live(db):
    """The live schema, unedited, as history/<index>.v<version>.<thumbprint>.json: a PUT replaces
    the whole schema and the node keeps no history, so every apply records what it replaced."""
    status, r = call('GET', f'{db.url}/api/{db.index}/_config')
    if status != 200:
        return None
    HISTORY.mkdir(exist_ok=True)
    path = HISTORY / f"{db.index}.v{r.get('version')}.{r.get('thumbprint')}.json"
    path.write_text(json.dumps(r, ensure_ascii=False, indent=2) + '\n')
    print(f'saved {path.relative_to(HISTORY.parent)}')
    return path


def schema_body():
    fields = {}
    for name, spec in FIELDS.items():
        ftype, tok, desc = spec[:3]
        f = {'name': name, 'field_type': ftype, 'indexed': True, 'description': desc}
        if tok:
            f['tokenizer'] = tok
        f.update(spec[3] if len(spec) > 3 else {})
        fields[name] = f
    return {'description': DESCRIPTION, 'default_fields': DEFAULT_FIELDS, 'fields': fields}

# ------------------------------------------------------------------------------------------- http


def call(method, url, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(url, data=data, method=method, headers={'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(req, timeout=600) as r:
            return r.status, json.loads(r.read() or b'null')
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode(errors='replace')


class Db:
    def __init__(self, url, index):
        self.url, self.index = url.rstrip('/'), index

    def search(self, query, fields=None, limit=10000, sort=None):
        body = {'query': query, 'limit': limit, 'array': 100000}
        if fields:
            body['fields'] = fields
        if sort:
            body['sort'] = {'field': sort, 'order': 'asc'}
        status, r = call('POST', f'{self.url}/api/{self.index}/search', body)
        if status != 200:
            raise SystemExit(f'search {query!r}: HTTP {status} {r}')
        if r.get('_discarded_clauses'):
            raise SystemExit(f'search {query!r}: dropped {r["_discarded_clauses"]}')
        return r

    def write(self, rows):
        batch, size = [], 0
        for row in rows:
            item = {'id': row.pop('id'), 'doc': row}
            n = len(json.dumps(item))
            if batch and size + n > BATCH_BYTES:
                self._bulk(batch)
                batch, size = [], 0
            batch.append(item)
            size += n
        if batch:
            self._bulk(batch)

    def _bulk(self, batch):
        status, r = call('POST', f'{self.url}/api/{self.index}/_bulk', batch)
        if status != 200 or r.get('errors'):
            raise SystemExit(f'bulk: HTTP {status} {str(r)[:2000]}')

    def delete(self, query):
        status, r = call('POST', f'{self.url}/api/{self.index}/delete', {'query': query, 'confirm': True})
        if status != 200:
            raise SystemExit(f'delete {query!r}: HTTP {status} {r}')
        return r.get('deleted', 0)

    def commit(self):
        call('POST', f'{self.url}/_admin/index/{self.index}/commit')

# ------------------------------------------------------------------------------------------- repo


def git(root, *args):
    return subprocess.run(['git', '-C', str(root), *args], check=True, capture_output=True).stdout


def blob_id(data):
    return hashlib.sha1(b'blob %d\0' % len(data) + data).hexdigest()


def rust_crates(root, files):
    """Directory of each Cargo package -> its package name."""
    crates = {}
    for f in files:
        if f.endswith('Cargo.toml'):
            m = re.search(r'^\[package\][^\[]*?^name\s*=\s*"([^"]+)"', (root / f).read_text(errors='replace'), re.M | re.S)
            if m:
                crates[str(Path(f).parent)] = m.group(1)
    return crates


def module_path(path, crates):
    """crates/server/src/node/tests.rs -> ('server', ['node', 'tests'])."""
    p = Path(path)
    for d in sorted(crates, key=len, reverse=True):
        if d == '.' or path.startswith(d + '/'):
            rel = p.relative_to(d) if d != '.' else p
            parts = list(rel.with_suffix('').parts)
            if parts and parts[0] == 'src':
                parts = parts[1:]
            if parts and parts[-1] in ('lib', 'main', 'mod'):
                parts = parts[:-1]
            return crates[d], parts
    return None, list(p.with_suffix('').parts)

# ------------------------------------------------------------------------------------- partition


class Unit:
    """One row: it starts at `start` and runs to the next unit's start."""
    __slots__ = ('start', 'meta', 'depth', 'parent')

    def __init__(self, start, meta, depth, parent):
        self.start, self.meta, self.depth, self.parent = start, meta, depth, parent


def line_start(src, pos):
    return src.rfind(b'\n', 0, pos) + 1


def collapse(s, cap=400):
    s = re.sub(r'\s+', ' ', s).strip()
    return s if len(s) <= cap else s[:cap] + ' …'


def doc_text(comments):
    out = []
    for c in comments:
        t = c.decode(errors='replace')
        for line in t.splitlines():
            line = re.sub(r'^\s*(///?!?|/\*[*!]?|\*/|\*|#)\s?', '', line)
            out.append(line.rstrip(' */'))
    return '\n'.join(out).strip()


def expand_use(text):
    """`pub use a::{b, c::{d as e, *}};` -> [a::b, a::c::d, a::c::*]."""
    t = re.sub(r'^\s*(pub(\([^)]*\))?\s+)?use\s+', '', text.decode(errors='replace')).rstrip().rstrip(';')
    # `x as y` loses its alias before whitespace is dropped, so `as` cannot be read inside a name
    t = re.sub(r'\s+as\s+\w+', '', t)
    t = re.sub(r'\s+', '', t)
    aliases = {}

    def walk(prefix, s):
        if s.startswith('{') and s.endswith('}'):
            out, depth, cur = [], 0, ''
            for ch in s[1:-1]:
                if ch == ',' and depth == 0:
                    out += walk(prefix, cur); cur = ''
                    continue
                depth += (ch == '{') - (ch == '}')
                cur += ch
            return out + (walk(prefix, cur) if cur else [])
        i = s.find('::{')
        if i >= 0:
            return walk(prefix + s[:i] + '::', s[i + 2:])
        full = prefix + s
        alias = aliases.get(full)
        if alias:
            full = alias
        return [full[:-6] if full.endswith('::self') else full]
    return [u for u in walk('', t) if u]

# ------------------------------------------------------------------------------------------- rust

RUST_ITEMS = {'function_item': 'fn', 'function_signature_item': 'fn', 'struct_item': 'struct', 'enum_item': 'enum',
              'union_item': 'union', 'trait_item': 'trait', 'impl_item': 'impl', 'mod_item': 'mod',
              'const_item': 'const', 'static_item': 'static', 'type_item': 'type', 'associated_type': 'type',
              'macro_definition': 'macro', 'macro_invocation': 'macro_call', 'use_declaration': 'imports',
              'extern_crate_declaration': 'imports', 'foreign_mod_item': 'extern', 'expression_statement': 'macro_call'}
RUST_CONTAINERS = {'impl_item', 'trait_item', 'mod_item'}
TEST_ATTRS = re.compile(r'^(test|tokio::test|rstest|test_case.*|[\w:]+::test(\(.*\))?|tokio::test\(.*\))$', re.S)


class RustFile:
    def __init__(self, path, src, crate, mods):
        self.path, self.src, self.crate, self.mods = path, src, crate, mods
        self.units = []
        self.in_tests = '/tests/' in '/' + path or path.startswith('tests/') or '/benches/' in '/' + path

    def t(self, n):
        return self.src[n.start_byte:n.end_byte]

    def parse(self):
        root = PARSERS['rust'].parse(self.src).root_node
        children = root.named_children
        head = []           # inner docs and attributes of the file
        i = 0
        while i < len(children) and (self._inner(children[i])):
            head.append(children[i]); i += 1
        file_unit = Unit(0, {'unit_type': 'file', 'doc': doc_text([self.t(c) for c in head if 'comment' in c.type])}, 0, None)
        self.units.append(file_unit)
        self.walk(children[i:], 1, file_unit, self.mods, None, self.in_tests,
                  head_end=head[-1].end_byte if head else 0)
        return self.units

    def _inner(self, n):
        return (n.type in ('line_comment', 'block_comment') and self.t(n)[:3] in (b'//!', b'/*!')) or n.type == 'inner_attribute_item'

    def walk(self, nodes, depth, parent, mods, owner, in_test, head_end):
        prev_end = head_end
        pending = []        # comments and attributes waiting for the item they sit above
        k = 0
        while k < len(nodes):
            n = nodes[k]
            if n.type in ('line_comment', 'block_comment', 'attribute_item') or (n.type == 'inner_attribute_item'):
                pending.append(n); k += 1
                continue
            if n.type in ('{', '}') or not n.is_named:
                k += 1
                continue
            first = pending[0] if pending else n
            start = max(line_start(self.src, first.start_byte), prev_end)
            if n.type in ('use_declaration', 'extern_crate_declaration'):
                group = [n]
                while k + 1 < len(nodes) and nodes[k + 1].type in ('use_declaration', 'extern_crate_declaration'):
                    k += 1; group.append(nodes[k])
                uses = [u for g in group if g.type == 'use_declaration' for u in expand_use(self.t(g))]
                meta = {'unit_type': 'imports', 'uses': uses, 'doc': doc_text([self.t(c) for c in pending if 'comment' in c.type])}
                if in_test:
                    meta['test_code'] = True
                self.units.append(Unit(start, meta, depth, parent))
                prev_end = group[-1].end_byte
            else:
                unit = Unit(start, self.meta(n, pending, mods, owner, in_test), depth, parent)
                self.units.append(unit)
                prev_end = n.end_byte
                if n.type in RUST_CONTAINERS:
                    body = n.child_by_field_name('body')
                    if body is not None:
                        inner = body.named_children
                        opener = body.children[0]
                        sub_mods, sub_owner = mods, owner
                        if n.type == 'mod_item':
                            sub_mods, sub_owner = mods + [unit.meta['name']], None
                        else:
                            sub_owner = unit.meta['name']
                        self.walk(inner, depth + 1, unit, sub_mods, sub_owner,
                                  unit.meta.get('test_code', False), head_end=opener.end_byte)
                        closer = body.children[-1]
                        end_start = max(line_start(self.src, closer.start_byte), self.units[-1].start + 1, opener.end_byte)
                        # trailing comments inside the body stay with the last element
                        self.units.append(Unit(end_start, {'unit_type': 'end', 'name': unit.meta.get('name'),
                                                           'owner': unit.meta.get('owner'), 'symbol': unit.meta.get('symbol'),
                                                           'test_code': unit.meta.get('test_code', False)}, depth, unit))
            pending = []
            k += 1

    def meta(self, n, pending, mods, owner, in_test):
        ut = RUST_ITEMS.get(n.type, 'item')
        attrs = []
        for a in pending:
            if a.type == 'attribute_item':
                attrs.append(collapse(self.t(a).decode(errors='replace')[2:-1], 300))
        docs = [self.t(c) for c in pending if 'comment' in c.type and self.t(c)[:3] in (b'///', b'/**')]
        m = {'unit_type': ut, 'attrs': attrs, 'doc': doc_text(docs)}
        derives = [d.strip() for a in attrs if a.startswith('derive(') for d in a[7:-1].split(',') if d.strip()]
        if derives:
            m['derives'] = derives
        name = n.child_by_field_name('name')
        if n.type == 'impl_item':
            ty, tr = n.child_by_field_name('type'), n.child_by_field_name('trait')
            base = re.split(r'[<\s]', self.t(ty).decode(errors='replace'))[0] if ty else '?'
            m['name'] = base.split('::')[-1]
            if tr is not None:
                m['trait'] = re.split(r'<', self.t(tr).decode(errors='replace'))[0].split('::')[-1]
        elif n.type in ('macro_invocation', 'expression_statement'):
            mac = n if n.type == 'macro_invocation' else next((c for c in n.named_children if c.type == 'macro_invocation'), None)
            if mac is not None and mac.child_by_field_name('macro') is not None:
                m['name'] = self.t(mac.child_by_field_name('macro')).decode(errors='replace')
        elif name is not None:
            m['name'] = self.t(name).decode(errors='replace')
        if owner:
            m['owner'] = owner
        if m.get('name'):
            sep_parts = [p for p in [self.crate] + mods + ([owner] if owner else []) if p]
            if n.type == 'impl_item':
                tr = m.get('trait')
                m['symbol'] = '::'.join(sep_parts + [f"<{m['name']} as {tr}>" if tr else m['name']])
            else:
                m['symbol'] = '::'.join(sep_parts + [m['name']])
        for c in n.children:
            if c.type == 'visibility_modifier':
                m['visibility'] = self.t(c).decode(errors='replace')
            if c.type == 'function_modifiers' and b'async' in self.t(c):
                m['is_async'] = True
        if ut in ('fn', 'struct', 'enum', 'trait', 'mod', 'const', 'static', 'type', 'union') and 'visibility' not in m:
            m['visibility'] = 'private'
        body = n.child_by_field_name('body')
        sig_end = body.start_byte if body is not None else n.end_byte
        if n.type in ('const_item', 'static_item', 'type_item'):
            value = n.child_by_field_name('value') or n.child_by_field_name('type')
            sig_end = n.end_byte if n.type == 'type_item' else (value.start_byte if value is not None else n.end_byte)
        m['signature'] = collapse(self.src[n.start_byte:sig_end].decode(errors='replace').rstrip(' ={'))
        is_test = any(TEST_ATTRS.match(a) for a in attrs)
        if is_test:
            m['is_test'] = True
        if in_test or is_test or any(a.replace(' ', '') == 'cfg(test)' for a in attrs):
            m['test_code'] = True
        # members
        if body is not None:
            mem = []
            for c in body.named_children:
                nm = c.child_by_field_name('name')
                if nm is not None:
                    mem.append(self.t(nm).decode(errors='replace'))
            if mem:
                m['members'] = mem
        calls, refs, macros = set(), set(), set()
        if n.type in RUST_CONTAINERS:      # the head only: each element inside is its own row
            for c in n.children:
                if c != body:
                    self.scan(c, calls, refs, macros)
        else:
            self.scan(n, calls, refs, macros)
        m['calls'], m['refs'], m['macros'] = sorted(calls), sorted(refs), sorted(macros)
        return {k: v for k, v in m.items() if v not in ('', [], None)}

    def scan(self, n, calls, refs, macros):
        stack = [n]
        while stack:
            x = stack.pop()
            ty = x.type
            if ty in ('line_comment', 'block_comment', 'string_literal', 'raw_string_literal', 'char_literal', 'attribute_item'):
                continue
            if ty in ('identifier', 'type_identifier', 'field_identifier'):
                refs.add(self.t(x).decode(errors='replace'))
            elif ty == 'call_expression':
                f = x.child_by_field_name('function')
                if f is not None:
                    if f.type == 'field_expression':
                        fld = f.child_by_field_name('field')
                        if fld is not None:
                            calls.add(self.t(fld).decode(errors='replace'))
                    elif f.type in ('identifier', 'scoped_identifier'):
                        full = re.sub(r'\s+', '', self.t(f).decode(errors='replace'))
                        calls.add(full)
                        calls.add(full.split('::')[-1])
                    elif f.type == 'generic_function':
                        inner = f.child_by_field_name('function')
                        if inner is not None:
                            full = re.sub(r'\s+', '', self.t(inner).decode(errors='replace'))
                            calls.add(full); calls.add(full.split('::')[-1].split('.')[-1])
            elif ty == 'macro_invocation':
                mac = x.child_by_field_name('macro')
                if mac is not None:
                    macros.add(self.t(mac).decode(errors='replace').split('::')[-1])
            elif ty == 'token_tree':
                # macro arguments: identifiers only, and `name(` as a call
                for c in x.named_children:
                    if c.type == 'identifier':
                        refs.add(self.t(c).decode(errors='replace'))
            stack.extend(x.children)

# ----------------------------------------------------------------------------------------- python


class PyFile:
    ITEMS = {'function_definition': 'fn', 'class_definition': 'class', 'decorated_definition': None,
             'import_statement': 'imports', 'import_from_statement': 'imports', 'future_import_statement': 'imports'}

    def __init__(self, path, src, mods):
        self.path, self.src, self.mods = path, src, mods
        self.units = []
        self.in_tests = Path(path).name.startswith('test_') or '/tests/' in '/' + path

    def t(self, n):
        return self.src[n.start_byte:n.end_byte]

    def parse(self):
        root = PARSERS['python'].parse(self.src).root_node
        ch = root.named_children
        i, head_end, doc = 0, 0, ''
        while i < len(ch) and ch[i].type == 'comment' and (i + 1 >= len(ch) or b'\n\n' in self.src[ch[i].end_byte:ch[i + 1].start_byte] or ch[i + 1].type in ('comment', 'expression_statement')):
            head_end = ch[i].end_byte; i += 1
        if i < len(ch) and ch[i].type == 'expression_statement' and ch[i].named_children and ch[i].named_children[0].type == 'string':
            doc = self.docstring(ch[i].named_children[0]); head_end = ch[i].end_byte; i += 1
        fu = Unit(0, {'unit_type': 'file', 'doc': doc}, 0, None)
        self.units.append(fu)
        self.walk(ch[i:], 1, fu, None, head_end)
        return self.units

    def docstring(self, s):
        return self.t(s).decode(errors='replace').strip('rbuRBU').strip('"\'').strip()

    def walk(self, nodes, depth, parent, owner, head_end):
        prev_end, pending, k = head_end, [], 0
        while k < len(nodes):
            n = nodes[k]
            if n.type == 'comment':
                pending.append(n); k += 1
                continue
            first = pending[0] if pending else n
            start = max(line_start(self.src, first.start_byte), prev_end)
            defn = n.child_by_field_name('definition') if n.type == 'decorated_definition' else n
            ut = self.ITEMS.get(defn.type if defn is not None else n.type)
            group = [n]
            if ut is None:      # module-level statements: one script row for a run of them
                ut = 'script'
                while k + 1 < len(nodes) and nodes[k + 1].type not in self.ITEMS and nodes[k + 1].type != 'comment':
                    k += 1; group.append(nodes[k])
            elif ut == 'imports':
                while k + 1 < len(nodes) and self.ITEMS.get(nodes[k + 1].type) == 'imports':
                    k += 1; group.append(nodes[k])
            m = {'unit_type': ut}
            if ut == 'imports':
                m['uses'] = [collapse(self.t(g).decode(errors='replace'), 200) for g in group]
            elif ut in ('fn', 'class'):
                name = self.t(defn.child_by_field_name('name')).decode(errors='replace')
                m['name'] = name
                if owner:
                    m['owner'] = owner
                m['symbol'] = '.'.join([p for p in self.mods + ([owner] if owner else []) if p] + [name])
                body = defn.child_by_field_name('body')
                m['signature'] = collapse(self.src[defn.start_byte:body.start_byte].decode(errors='replace').rstrip(' :'))
                if n.type == 'decorated_definition':
                    m['attrs'] = [collapse(self.t(d).decode(errors='replace')[1:], 200) for d in n.named_children if d.type == 'decorator']
                if body.named_children and body.named_children[0].type == 'expression_statement' and body.named_children[0].named_children and body.named_children[0].named_children[0].type == 'string':
                    m['doc'] = self.docstring(body.named_children[0].named_children[0])
                if b'async' in self.src[defn.start_byte:defn.start_byte + 6]:
                    m['is_async'] = True
                if ut == 'fn' and name.startswith('test_'):
                    m['is_test'] = True
                m['members'] = [self.t(c.child_by_field_name('name') or c).decode(errors='replace') for c in body.named_children
                                if c.type in ('function_definition', 'class_definition')] if ut == 'class' else []
            if pending:
                m['doc'] = (doc_text([self.t(c) for c in pending]) + '\n' + m.get('doc', '')).strip()
            if self.in_tests or m.get('is_test'):
                m['test_code'] = True
            calls, refs = set(), set()
            for g in group:
                self.scan(g, calls, refs)
            m['calls'], m['refs'] = sorted(calls), sorted(refs)
            unit = Unit(start, {k2: v for k2, v in m.items() if v not in ('', [], None)}, depth, parent)
            self.units.append(unit)
            prev_end = group[-1].end_byte
            if ut == 'class':
                body = defn.child_by_field_name('body')
                self.walk(body.named_children, depth + 1, unit, m['name'], body.start_byte)
                prev_end = max(prev_end, self.units[-1].start)
            pending = []
            k += 1

    def scan(self, n, calls, refs):
        stack = [n]
        while stack:
            x = stack.pop()
            if x.type in ('comment', 'string'):
                continue
            if x.type == 'identifier':
                refs.add(self.t(x).decode(errors='replace'))
            elif x.type == 'call':
                f = x.child_by_field_name('function')
                if f is not None:
                    full = self.t(f).decode(errors='replace')
                    calls.add(full.split('.')[-1])
                    if '.' in full and len(full) < 80:
                        calls.add(full)
            stack.extend(x.children)

# ------------------------------------------------------------------------------------------- bash


def bash_units(src):
    root = PARSERS['bash'].parse(src).root_node
    ch = root.named_children
    units, i, head_end = [], 0, 0
    # the leading comment block (shebang, purpose) up to the first blank line is the file's
    while i < len(ch) and ch[i].type == 'comment' and (i + 1 >= len(ch) or b'\n\n' not in src[head_end:ch[i].start_byte]):
        head_end = ch[i].end_byte; i += 1
    units.append(Unit(0, {'unit_type': 'file', 'doc': doc_text([src[c.start_byte:c.end_byte] for c in ch[:i]])}, 0, None))
    fu, prev_end, pending, k = units[0], head_end, [], i
    while k < len(ch):
        n = ch[k]
        if n.type == 'comment':
            pending.append(n); k += 1
            continue
        first = pending[0] if pending else n
        start = max(line_start(src, first.start_byte), prev_end)
        group = [n]
        if n.type == 'function_definition':
            name = src[n.child_by_field_name('name').start_byte:n.child_by_field_name('name').end_byte].decode(errors='replace')
            body = n.child_by_field_name('body')
            m = {'unit_type': 'fn', 'name': name, 'symbol': name,
                 'signature': collapse(src[n.start_byte:body.start_byte].decode(errors='replace'))}
        else:
            while k + 1 < len(ch) and ch[k + 1].type not in ('function_definition', 'comment'):
                k += 1; group.append(ch[k])
            m = {'unit_type': 'script'}
        doc = doc_text([src[c.start_byte:c.end_byte] for c in pending])
        if doc:
            m['doc'] = doc
        cmds = set()
        stack = list(group)
        while stack:
            x = stack.pop()
            if x.type == 'command_name':
                cmds.add(src[x.start_byte:x.end_byte].decode(errors='replace'))
            stack.extend(x.children)
        m['calls'] = sorted(cmds)
        units.append(Unit(start, {k2: v for k2, v in m.items() if v not in ('', [], None)}, 1, fu))
        prev_end, pending = group[-1].end_byte, []
        k += 1
    return units

# ------------------------------------------------------------------------------- markdown, toml, other


def line_units(src, pattern, unit_type, level_of):
    """Rows at lines matching `pattern` (outside ``` fences): markdown headings, toml tables."""
    units = [Unit(0, {'unit_type': 'file'}, 0, None)]
    stack = [(0, units[0])]
    pos, fence = 0, False
    for line in src.splitlines(keepends=True):
        if line.lstrip().startswith(b'```'):
            fence = not fence
        m = None if fence else pattern.match(line)
        if m and pos > 0 or (m and pos == 0):
            level = level_of(m)
            while len(stack) > 1 and stack[-1][0] >= level:
                stack.pop()
            name = m.group('name').decode(errors='replace').strip()
            u = Unit(pos, {'unit_type': unit_type, 'name': name}, level, stack[-1][1])
            if pos == 0:        # a heading on the first line still leaves the file row first
                units[0].start = 0
                u.start = 0
                units[0].meta['name'] = name
                units[0].meta['doc'] = name
                pos += len(line)
                continue
            units.append(u)
            stack.append((level, u))
        pos += len(line)
    return units


MD_HEADING = re.compile(rb'^(?P<hashes>#{1,6})\s+(?P<name>.+?)\s*#*\s*$')
TOML_TABLE = re.compile(rb'^\s*\[(?P<dbl>\[)?(?P<name>[^\]]+)\]\]?\s*(#.*)?$')


def chunk_units(src, size=200):
    units = [Unit(0, {'unit_type': 'file'}, 0, None)]
    lines = src.splitlines(keepends=True)
    if len(lines) <= size:
        return units
    pos = sum(len(x) for x in lines[:size])
    for i in range(size, len(lines), size):
        units.append(Unit(pos, {'unit_type': 'chunk', 'name': f'lines {i + 1}-{min(i + size, len(lines))}'}, 1, units[0]))
        pos += sum(len(x) for x in lines[i:i + size])
    return units

# ----------------------------------------------------------------------------------------- rows


def file_rows(root, path, data, repo, commit, crates):
    p = Path(path)
    lang = LANG_BY_EXT.get(p.suffix, LANG_BY_NAME.get(p.name, p.suffix.lstrip('.') or 'text'))
    base = {'repo': repo, 'path': path, 'dir': str(p.parent) if str(p.parent) != '.' else '', 'file_name': p.name, 'lang': lang}
    crate, mods = module_path(path, crates)
    if crate:
        base['crate'] = crate
    file_meta = {'blob': blob_id(data), 'commit': commit, 'bytes': len(data), 'lines': data.count(b'\n') + (0 if data.endswith(b'\n') or not data else 1)}
    binary = b'\0' in data[:8192]
    if not binary:
        try:
            data.decode('utf-8')
        except UnicodeDecodeError:
            binary = True
    if binary or len(data) > MAX_TEXT_BYTES:
        row = {**base, **file_meta, 'id': f'{path}#00000', 'seq': 0, 'unit_type': 'file', 'depth': 0,
               'content': 'binary' if binary else 'omitted', 'name': p.name}
        return [row]
    try:
        if lang == 'rust':
            units = RustFile(path, data, crate, mods).parse()
        elif lang == 'python':
            units = PyFile(path, data, [x for x in mods if x]).parse()
        elif lang == 'bash':
            units = bash_units(data)
        elif lang == 'markdown':
            units = line_units(data, MD_HEADING, 'section', lambda m: len(m.group('hashes')))
        elif lang == 'toml':
            units = line_units(data, TOML_TABLE, 'table', lambda m: 1)
        else:
            units = chunk_units(data)
    except Exception as e:      # a parser failure must not lose the file: keep it whole
        print(f'  {path}: {type(e).__name__}: {e}; loaded as one row', file=sys.stderr)
        units = [Unit(0, {'unit_type': 'file'}, 0, None)]
    # starts must rise strictly; a unit that starts where another does gives way
    units.sort(key=lambda u: u.start)
    kept = [units[0]]
    for u in units[1:]:
        if u.start > kept[-1].start:
            kept.append(u)
    units = kept
    ids = {}
    rows = []
    for seq, u in enumerate(units):
        end = units[seq + 1].start if seq + 1 < len(units) else len(data)
        text = data[u.start:end]
        rid = f'{path}#{seq:05d}'
        ids[id(u)] = rid
        line_from = data.count(b'\n', 0, u.start) + 1
        row = {**base, 'id': rid, 'seq': seq, 'depth': u.depth, **u.meta,
               'text': text.decode('utf-8'), 'line_from': line_from,
               'line_to': line_from + max(text.count(b'\n') - (1 if text.endswith(b'\n') else 0), 0),
               'bytes': len(text), 'hash': hashlib.sha1(text).hexdigest()}
        row['lines'] = row['line_to'] - line_from + 1 if text else 0
        if u.parent is not None:
            row['parent_id'] = ids.get(id(u.parent))
        # a boolean is written either way, so `test_code:false` finds production code
        row['test_code'] = bool(row.get('test_code'))
        row['is_test'] = bool(row.get('is_test'))
        if row['unit_type'] == 'fn':
            row['is_async'] = bool(row.get('is_async'))
        if seq == 0:
            row.update(file_meta)
            row['content'] = 'text'
            row.setdefault('name', p.name)
        rows.append({k: v for k, v in row.items() if v is not None and v != '' and v != []})
    for row in rows:
        parsed = parsed_data(lang, row.get('text'), single=len(rows) == 1)
        if parsed:
            row['data'] = parsed
    return rows


def plain(value):
    """A parsed value as JSON holds it: TOML dates and times as RFC 3339 text."""
    if isinstance(value, dict):
        return {k: plain(v) for k, v in value.items()}
    if isinstance(value, list):
        return [plain(v) for v in value]
    if hasattr(value, 'isoformat'):
        return value.isoformat()
    return value


def parsed_data(lang, text, single):
    """The structured content of a row, for the `data` json field: a TOML table row parsed on its own
    (its header nests it, so `[workspace.dependencies]` reads as data.workspace.dependencies), or a
    JSON file that is one row. An object, or a list of objects; anything else is left out."""
    if not text:
        return None
    try:
        if lang == 'toml':
            value = tomllib.loads(text)
        elif lang == 'json' and single:
            value = json.loads(text)
        else:
            return None
    except (ValueError, tomllib.TOMLDecodeError):
        return None
    value = plain(value)
    if isinstance(value, dict) and value:
        return value
    if isinstance(value, list) and value and all(isinstance(v, dict) for v in value):
        return value
    return None


def repo_files(root):
    return [f for f in git(root, 'ls-files', '-z').decode().split('\0') if f and (root / f).is_file()]


def all_rows(root, repo, files):
    commit = git(root, 'rev-parse', '--short=12', 'HEAD').decode().strip()
    crates = rust_crates(root, files)
    for f in files:
        yield from file_rows(root, f, (root / f).read_bytes(), repo, commit, crates)

# ---------------------------------------------------------------------------------------- commands


def quote(v):
    return '"' + v.replace('\\', '\\\\').replace('"', '\\"') + '"'


def fetch_file(db, repo, path):
    r = db.search(f'repo:{quote(repo)} AND path:{quote(path)}', fields=['seq', 'text', 'unit_type', 'content'], sort='seq')
    return r.get('hits', [])


def cmd_verify(db, root, repo, files):
    bad = skipped = 0
    for f in files:
        hits = fetch_file(db, repo, f)
        data = (root / f).read_bytes()
        if not hits:
            print(f'MISSING {f}'); bad += 1
            continue
        if hits[0].get('content') in ('binary', 'omitted'):
            skipped += 1
            continue
        seqs = [h['seq'] for h in hits]
        rebuilt = ''.join(h.get('text', '') for h in hits).encode()
        if seqs != list(range(len(hits))) or rebuilt != data:
            bad += 1
            print(f'DIFFERS {f}: {len(hits)} rows, seq gaps={seqs != list(range(len(hits)))}, {len(rebuilt)} vs {len(data)} bytes')
    print(f'{len(files)} files: {len(files) - bad - skipped} rebuilt byte for byte, {skipped} without text (binary or large), {bad} failed')
    return bad == 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('command', choices=['schema', 'load', 'sync', 'verify', 'rebuild', 'dump'])
    ap.add_argument('target', nargs='?')
    ap.add_argument('--root', default='.', help='repository (default: the current directory)')
    ap.add_argument('--index', default='code')
    ap.add_argument('--repo', help='repository name (default: the root folder name)')
    ap.add_argument('--url', default=BASE_URL)
    ap.add_argument('--reset', action='store_true', help='schema: delete the documents when the change needs an empty index')
    a = ap.parse_args()
    root = Path(git(Path(a.root), 'rev-parse', '--show-toplevel').decode().strip())
    repo = a.repo or root.name
    db = Db(a.url, a.index)

    if a.command == 'schema':
        save_live(db)
        status, r = call('PUT', f'{db.url}/api/{a.index}/_config', schema_body())
        if status == 409 and a.reset:
            # a change to built columns needs the index empty: drop the documents, keep the schema
            print('409: the change needs the index empty; deleting its documents, then load again')
            call('DELETE', f'{db.url}/api/{a.index}')
            status, r = call('PUT', f'{db.url}/api/{a.index}/_config', schema_body())
        print(status, json.dumps(r)[:1000])
        pending = r.get('pending_reindex_fields') if status == 200 and isinstance(r, dict) else None
        if status == 200 and a.reset:
            # declared but not built: a populated index gains a column only when it is rebuilt, and
            # dropping the documents (the schema stays) rebuilds it on the next load. Done whenever
            # --reset is asked: a schema applied before reads back unchanged, and nothing reports
            # the columns it left unbuilt.
            print(f'deleting the documents so every column is built on the next load'
                  + (f' (not built: {", ".join(pending)})' if pending else ''))
            call('DELETE', f'{db.url}/api/{a.index}')
        elif pending:
            print(f'columns declared but not built until the index is rebuilt: {", ".join(pending)}; '
                  'run `schema --reset`, then `load`')
        if status == 409:
            print('the index holds documents this change acts against: run `schema --reset`, then `load`')
        if status == 200:
            save_live(db)
        sys.exit(status != 200)

    if a.command == 'dump':
        crates = rust_crates(root, repo_files(root))
        for row in file_rows(root, a.target, (root / a.target).read_bytes(), repo, 'HEAD', crates):
            t = row.pop('text', '')
            print(json.dumps({k: v for k, v in row.items() if k not in ('refs',)}, ensure_ascii=False))
            print('    | ' + t.replace('\n', '\n    | ')[:600])
        return

    if a.command == 'rebuild':
        tgt = a.target
        if (root / tgt).is_file() or not re.search(r'::|\.', tgt) or '/' in tgt:
            hits = fetch_file(db, repo, tgt)
            sys.stdout.write(''.join(h.get('text', '') for h in hits))
            return
        r = db.search(f'repo:{quote(repo)} AND symbol:{quote(tgt)}', fields=['id', 'path', 'seq', 'unit_type', 'text'])
        for h in r['hits']:
            print(f"// {h['path']} seq {h['seq']} ({h['unit_type']})")
            text = h.get('text', '')
            if h['unit_type'] in ('impl', 'trait', 'mod'):     # a container: its rows up to its end
                rows = fetch_file(db, repo, h['path'])
                ids = {h['id']}
                for row in rows[h['seq'] + 1:]:
                    text += row.get('text', '')
                    if row['unit_type'] == 'end' and row.get('symbol') == tgt:
                        break
            sys.stdout.write(text)
        return

    files = repo_files(root)
    if a.command == 'verify':
        sys.exit(0 if cmd_verify(db, root, repo, files) else 1)

    if a.command == 'load':
        n = db.delete(f'repo:{quote(repo)}')
        print(f'deleted {n} rows of {repo}')
        rows = list(all_rows(root, repo, files))
        db.write(rows)
        db.commit()
        print(f'loaded {len(rows)} rows from {len(files)} files')
        return

    if a.command == 'sync':
        r = db.search(f'repo:{quote(repo)} AND unit_type:file', fields=['path', 'blob'])
        held = {h['path']: h.get('blob') for h in r['hits']}
        crates = rust_crates(root, files)
        commit = git(root, 'rev-parse', '--short=12', 'HEAD').decode().strip()
        changed, rows = [], []
        for f in files:
            data = (root / f).read_bytes()
            if held.get(f) != blob_id(data):
                changed.append(f)
                rows += file_rows(root, f, data, repo, commit, crates)
        gone = sorted(set(held) - set(files))
        for f in changed + gone:
            if f in held:
                db.delete(f'repo:{quote(repo)} AND path:{quote(f)}')
        db.write(rows)
        db.commit()
        print(f'{len(changed)} files (re)loaded as {len(rows)} rows, {len(gone)} removed')
        for f in changed + gone:
            print('  ', 'removed' if f in gone else 'loaded', f)


if __name__ == '__main__':
    main()
