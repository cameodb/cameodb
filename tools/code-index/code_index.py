#!/usr/bin/env python3
"""Index a git repository's tracked files into CameoDB, one row per structural unit of code.

Every byte of a tracked text file belongs to exactly one row, and a file is its rows sorted by
`seq`: concatenating their `text` gives the file back byte for byte. A row is a code element —
an imports block, a function, a struct, an impl head, the `}` that closes it — with the doc
comment and attributes written above it, so search lands on the element and a rebuild needs
nothing but the rows.

    uv run python code_index.py schema                  # PUT the schema of the repository's index
    uv run python code_index.py load                    # every tracked file (empties the repo's rows first)
    uv run python code_index.py sync                    # only files whose content changed, added or removed
    uv run python code_index.py verify                  # rebuild every file from its rows, compare with disk
    uv run python code_index.py rebuild crates/server/src/key_watch.rs
    uv run python code_index.py rebuild server::key_watch::spawn      # one element, by symbol
    uv run python code_index.py dump crates/server/src/key_watch.rs   # the rows, as they would be written

Only `git ls-files` is read, so ignored and untracked paths never get a row. Standard library plus
tree-sitter. The index is named after the repository, lowercased (`cameodb`, `clickhouse`), so one
node holds as many repositories as it is given; `--index` names it outright.

Parsed: Rust, Python, C and C++ (a `.h` is C++ in a repository with C++ sources), shell; markdown by
heading, TOML by table; any other text file in chunks of 200 lines.
"""
import argparse, hashlib, json, os, re, subprocess, sys, tomllib, urllib.error, urllib.request
from pathlib import Path

from tree_sitter import Language, Parser
import tree_sitter_bash, tree_sitter_c, tree_sitter_cpp, tree_sitter_python, tree_sitter_rust

BASE_URL = os.environ.get('CAMEODB_URL', 'http://127.0.0.1:9480')
MAX_TEXT_BYTES = 2_000_000          # a tracked text file above this gets a file row without its text
BATCH_BYTES = 8_000_000

PARSERS = {
    'rust': Parser(Language(tree_sitter_rust.language())),
    'python': Parser(Language(tree_sitter_python.language())),
    'bash': Parser(Language(tree_sitter_bash.language())),
    'c': Parser(Language(tree_sitter_c.language())),
    'cpp': Parser(Language(tree_sitter_cpp.language())),
}
CPP_EXTS = {'.cpp', '.cc', '.cxx', '.c++', '.hpp', '.hh', '.hxx', '.h++', '.inl', '.ipp', '.tpp', '.tcc', '.ixx', '.cppm'}
LANG_BY_EXT = {'.rs': 'rust', '.py': 'python', '.sh': 'bash', '.bash': 'bash', '.md': 'markdown',
               '.toml': 'toml', '.lock': 'toml', '.json': 'json', '.yml': 'yaml', '.yaml': 'yaml',
               '.ps1': 'powershell', '.tsv': 'tsv', '.csv': 'csv', '.txt': 'text', '.html': 'html',
               '.js': 'javascript', '.ts': 'typescript', '.css': 'css', '.sql': 'sql', '.c': 'c',
               '.cmake': 'cmake', **{ext: 'cpp' for ext in CPP_EXTS}}
# by file name first: CMakeLists.txt is not prose
LANG_BY_NAME = {'Dockerfile': 'dockerfile', 'Makefile': 'make', 'LICENSE': 'text', 'CMakeLists.txt': 'cmake'}

# ---------------------------------------------------------------------------------------- schema

DESCRIPTION = ('Source code of git repositories, one row per structural element: file, imports, fn, '
               'struct, enum, trait, impl, mod, const, macro, end (closing brace), markdown section, '
               'toml table; in C and C++ also namespace, class, union, var, field and extern. A file is '
               'its rows in order: path:<path> sort seq asc, concatenated text. Find a definition by '
               'name or symbol (an end row, the closing brace, repeats its block\'s: -unit_type:end); who calls or '
               'uses it by calls or refs.')

# name: (type, tokenizer, description, extra)
FIELDS = {
    'id': ('text', 'raw', 'Row key, the path and seq in five digits: id:"crates/server/src/auth.rs#00000" is that file\'s row, answered from the key-value store; parent_id holds one',
           {'fast': True}),
    'repo': ('string', None, 'Repository the row belongs to, e.g. cameodb'),
    'path': ('string', None, 'File path from the repository root, e.g. crates/server/src/auth.rs; path:crates/server/* for a subtree'),
    'path_text': ('text', 'default', 'The path split into words: path_text:auth finds crates/server/src/auth.rs', {'ghost': {'source': 'path'}}),
    'path_rev': ('text', 'raw', 'The path reversed, for a suffix: path:*.rs or path:*/tests/mod.rs runs on it, in case as written', {'ghost': {'source': 'path', 'fn': 'reverse'}}),
    'path_sub': ('text', 'trigram', 'Any piece of the path, three characters or more, in any case: path:*/tests/* runs on it', {'ghost': {'source': 'path'}}),
    'path_ext': ('text', 'raw_fold', 'Extension of the file, any case: path_ext:rs, path_ext:hpp', {'ghost': {'source': 'path', 'fn': 'extension'}}),
    'dir': ('string', None, 'Directory of the file, e.g. crates/server/src'),
    'file_name': ('string', None, 'File name, e.g. auth.rs'),
    'lang': ('string', None, 'Language of the file: rust, python, c, cpp, bash, markdown, toml, json, yaml, cmake, text …; a .h is cpp in a repository with C++ sources, else c'),
    'crate': ('string', None, 'Rust crate (package name) the file belongs to, e.g. server, storage; for other languages search a directory with path:src/Storages/*'),
    'seq': ('u64', None, 'Order of the row within its file, from 0 (the file row). A file is its rows sorted by seq', {'fast': True}),
    'unit_type': ('string', None, 'Kind of element: file, imports, fn, struct, enum, union, class, namespace, trait, impl, mod, const, static, var, field, type, macro, macro_call, extern, end, section, table, script, chunk, item'),
    'parent_id': ('string', None, 'id of the enclosing element: the impl, trait, mod, namespace or class a fn sits in, else the file row'),
    'depth': ('i64', None, 'Nesting depth: 0 file, 1 top-level element, 2 inside an impl, trait, mod, namespace or class …; heading level for markdown'),
    'owner': ('string', None, 'Type, trait or module the element sits in: the impl type of a method; in C++ the class, for a method defined out of line too (StorageMerge::read), and the suite of TEST(Suite, Name)'),
    'name': ('string', None, 'Name of the element as written: KeyReloader, spawn, tests, ~StorageMerge, operator==; a row of several C/C++ variables or data members lists each'),
    'name_text': ('text', 'code_ident', 'The name whole, in any case: name_text:key_reloader finds KEY_RELOADER, not KeyReloader', {'ghost': {'source': 'name'}}),
    'name_parts': ('text', 'code_stem', 'The words of the name, stemmed: name_parts:reload finds KeyReloader, reload_keys, reloading', {'ghost': {'source': 'name'}}),
    'name_sub': ('text', 'trigram', 'Any piece of the name, three characters or more, in any case: name_sub:eload finds KeyReloader; name:*eload* runs on it', {'ghost': {'source': 'name'}}),
    'name_rev': ('text', 'raw_fold', 'The name reversed, for a suffix in any case: name:*Reloader runs on it and finds KeyReloader', {'ghost': {'source': 'name', 'fn': 'reverse'}}),
    'symbol': ('string', None, 'Qualified name: crate::module::Type::method in Rust, module.Class.method in Python, namespace::Class::method in C++ (DB::StorageMerge::read, whether defined in the class or out of line)'),
    'signature': ('text', 'code', 'Declaration up to the body, whitespace collapsed, identifiers read as words: signature:"key reloader" finds Arc<KeyReloader>'),
    'doc': ('text', 'en_stem', 'Doc comments (///, //!, docstrings; in C and C++ every comment right above the element) without the comment markers, stemmed: what the element is for'),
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
    'attrs': ('string', None, 'Attributes as written inside #[…]: test, tokio::test, cfg(test), derive(Debug, Clone); Python decorators; the macro of a C++ test (TEST, TEST_F)'),
    'derives': ('string', None, 'Traits derived: Debug, Clone, Serialize'),
    'visibility': ('string', None, 'pub, pub(crate), pub(super) or private in Rust; public, protected or private for a C++ class member'),
    'trait': ('string', None, 'Trait an impl implements: impl Display for X has trait Display'),
    'bases': ('string', None, 'Base classes of a C++ class or struct, without template arguments, qualified as written and by last name (DB::IStorage and IStorage); superclasses of a Python class'),
    'is_async': ('boolean', None, 'An async fn'),
    'is_declaration': ('boolean', None, 'Declared without its body: a C/C++ prototype, a method declared in its class, a class declared ahead, a Rust trait method; the definition is another row with the same symbol'),
    'is_test': ('boolean', None, 'A test function (#[test], #[tokio::test], test_* in Python, TEST(…) and TEST_F(…) in C++)'),
    'test_code': ('boolean', None, 'The row is test code: a test, inside #[cfg(test)], under a tests/ or test/ directory, or in a gtest_*, test_* or *_test file'),
    'members': ('string', None, 'Names declared inside the element: fields and variants of a struct or enum, items of an impl, trait or mod, members of a C++ class, names a namespace declares'),
    'calls': ('string', None, 'Functions and methods the element calls: bare names (spawn, reload) and paths as written (Arc::new, std::make_shared), template arguments left out'),
    'refs': ('string', None, 'Identifiers and type names the element mentions in code, comments and strings left out'),
    'macros': ('string', None, 'Macros the element invokes: info, warn, format, json; in C and C++ the calls written in capitals (LOG_DEBUG, ASSERT_EQ)'),
    'uses': ('string', None, 'Imported paths of an imports row, expanded: std::sync::Arc, crate::auth::KeyReloader; a C/C++ #include as its path (Common/Exception.h, vector) and a using as its name (std::string)'),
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

    def scan(self, query, fields, page=10000):
        """Every hit of a query, in id order, a page at a time: a search answers at most
        max_search_limit hits, so each page starts past the last id of the one before."""
        last = None
        while True:
            q = query if last is None else f'({query}) AND id:{{{quote(last)} TO *]'
            hits = self.search(q, fields=['id', *fields], limit=page, sort='id')['hits']
            yield from hits
            if len(hits) < page:
                return
            last = hits[-1]['id']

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
        if n.type == 'function_signature_item':
            m['is_declaration'] = True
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
                # Macro arguments are tokens, not a parsed expression: `assert_eq!(lits(p), v)` holds
                # the identifier `lits` and then a token tree opening with `(`. Each identifier is a
                # ref, and one directly followed by `(…)` is a call, recorded as the parsed path
                # records one: `a::b(` as `a::b` and `b`, `x.b(` as `b`. A macro inside, `vec![…]`
                # or `format!(…)`, has its `!` between, so it is not taken for a call.
                kids = x.children
                for i, c in enumerate(kids):
                    if c.type != 'identifier':
                        continue
                    name = self.t(c).decode(errors='replace')
                    refs.add(name)
                    nxt = kids[i + 1] if i + 1 < len(kids) else None
                    if nxt is None or nxt.type != 'token_tree' or not nxt.children or nxt.children[0].type != '(':
                        continue
                    calls.add(name)
                    path, j = [name], i
                    while j >= 2 and kids[j - 1].type == '::' and kids[j - 2].type in ('identifier', 'self', 'super', 'crate'):
                        path.insert(0, self.t(kids[j - 2]).decode(errors='replace'))
                        j -= 2
                    if len(path) > 1:
                        calls.add('::'.join(path))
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
                supers = defn.child_by_field_name('superclasses')
                if ut == 'class' and supers is not None:
                    m['bases'] = [self.t(c).decode(errors='replace') for c in supers.named_children
                                  if c.type in ('identifier', 'attribute')]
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

# ----------------------------------------------------------------------------------------- c, c++

C_TYPES = {'class_specifier': 'class', 'struct_specifier': 'struct', 'union_specifier': 'union', 'enum_specifier': 'enum'}
C_CONTAINERS = {'namespace', 'class', 'struct', 'union', 'extern'}
C_IMPORTS = {'preproc_include', 'using_declaration', 'namespace_alias_definition'}
# conditional compilation and a parse error are walked through: what they hold are elements
C_TRANSPARENT = {'preproc_if', 'preproc_ifdef', 'preproc_else', 'preproc_elif', 'preproc_elifdef', 'ERROR'}
# a line that belongs to the element after it: `#pragma once`, `#undef X`, `public:`
C_DIRECTIVES = {'preproc_call', 'access_specifier'}
C_GROUPED = {'imports', 'var', 'field', 'item', 'macro_call'}    # a run of these is one row
C_WRAPPERS = {'pointer_declarator', 'reference_declarator', 'array_declarator', 'init_declarator',
              'parenthesized_declarator', 'attributed_declarator', 'function_declarator'}
C_NO_SCAN = {'comment', 'string_literal', 'raw_string_literal', 'char_literal', 'system_lib_string', 'concatenated_string'}
C_IDENTIFIERS = {'identifier', 'type_identifier', 'field_identifier', 'namespace_identifier'}
C_KEYWORDS = {'if', 'while', 'for', 'switch', 'return', 'sizeof', 'alignof', 'decltype', 'defined', 'do',
              'catch', 'static_assert', 'typeof', 'noexcept', 'throw', '__attribute__', '__declspec'}
GTEST = re.compile(r'^(TEST|TEST_F|TEST_P|TYPED_TEST|TYPED_TEST_P)$')
ALL_CAPS = re.compile(r'^[A-Z][A-Z0-9_]+$')


OPERATOR = re.compile(r'(?:^|(?<=::))\s*operator(?!\w)')


def split_operator(s):
    """`A::operator<<` -> ('A::', 'operator<<'); `operator` only as a name of its own, not in `is_operator`."""
    m = OPERATOR.search(s)
    return (s[:m.start()], s[m.start():].strip()) if m else (s, '')


def strip_template_args(s):
    """`Cache<Key, Value>::get` -> `Cache::get`; an operator's own `<` is kept."""
    head, op = split_operator(s)
    while True:
        cut = re.sub(r'<[^<>]*>', '', head)
        if cut == head:
            return head + op
        head = cut


def scope_parts(written):
    """`DB::StorageMerge::~StorageMerge` -> ['DB', 'StorageMerge', '~StorageMerge'];
    `A::operator new[]` -> ['A', 'operator new[]']."""
    head, op = split_operator(collapse(written, cap=10**6))
    parts = [p for p in strip_template_args(re.sub(r'\s+', '', head)).split('::') if p]
    if op:
        tail = re.sub(r'\s*([^\w\s])\s*', r'\1', op[len('operator'):]).strip()
        parts.append('operator' + (' ' + tail if re.match(r'\w', tail) else tail))
    return parts


EXPORT_MACRO = re.compile(rb'\b(?:class|struct|union)\s+([A-Za-z_]\w*)\s+(?!final\b)[A-Za-z_]\w*(?:\s+final)?\s*'
                          rb'(?:/[/*][^\n]*\n\s*)*(?::(?!:)|\{)')


def mask_export_macros(src):
    """`class Foundation_API Name : Base {`: the export macro, which the parser cannot expand and
    reads as the class's name, turned into spaces, so the class parses as one; offsets do not move."""
    spans = [m.span(1) for m in EXPORT_MACRO.finditer(src)]
    if not spans:
        return src
    out = bytearray(src)
    for a, b in spans:
        out[a:b] = b' ' * (b - a)
    return bytes(out)


class CFile:
    """C and C++. Namespaces, classes, structs, unions and `extern "C" { … }` blocks are containers
    with an `end` row; a template is the element it declares, its `template <…>` in the signature;
    a run of `#include` and `using` lines is an imports row; a run of variables or data members is
    one row naming them all. A function declared (a prototype, a method in its class) is a `fn` row
    with is_declaration, beside the definition in a source file, whose qualified name
    (`StorageMerge::read`) gives its owner and symbol."""

    def __init__(self, path, src, lang):
        self.path, self.src, self.lang = path, src, lang
        self.units = []
        self.guards = set()     # node ids of an include guard's `#define`
        name = Path(path).name
        self.in_tests = (any(f'/{d}/' in '/' + path for d in ('tests', 'test', 'gtest'))
                         or re.match(r'(gtest_|test_)|.*_test\.\w+$', name) is not None)

    def t(self, n):
        return self.src[n.start_byte:n.end_byte]

    def s(self, n):
        return self.t(n).decode(errors='replace')

    def expand(self, n):
        """What a conditional block or a parse error holds, its condition left out."""
        out = [c for i, c in enumerate(n.children)
               if c.is_named and n.field_name_for_child(i) not in ('condition', 'name')]
        if n.type == 'preproc_ifdef' and self.t(n)[:7] == b'#ifndef':
            guard = n.child_by_field_name('name')
            first = next((c for c in out if c.type != 'comment'), None)
            if (guard is not None and first is not None and first.type == 'preproc_def'
                    and first.child_by_field_name('value') is None
                    and self.t(first.child_by_field_name('name')) == self.t(guard)):
                self.guards.add(first.id)
        return out

    def parse(self):
        root = PARSERS[self.lang].parse(mask_export_macros(self.src)).root_node
        nodes, i = list(root.named_children), 0
        # the file's head: its leading comments, `#pragma once`, an include guard
        while i < len(nodes):
            n = nodes[i]
            if n.type in C_TRANSPARENT and n.type != 'ERROR':
                nodes[i:i + 1] = self.expand(n)
            elif n.type in ('comment', 'preproc_call') or n.id in self.guards:
                i += 1
            else:
                break
        # a comment right above the first element, no blank line between, is that element's
        while (i > 0 and nodes[i - 1].type == 'comment' and i < len(nodes) and nodes[i].type not in C_IMPORTS
               and b'\n\n' not in self.src[nodes[i - 1].end_byte:nodes[i].start_byte]):
            i -= 1
        head = nodes[:i]
        fu = Unit(0, {'unit_type': 'file', 'doc': doc_text([self.t(c) for c in head if c.type == 'comment'])}, 0, None)
        self.units.append(fu)
        self.walk(nodes[i:], 1, fu, [], None, self.in_tests, head[-1].end_byte if head else 0, None)
        return self.units

    def unwrap(self, n):
        """The element a template, or an `extern "C"` without braces, declares."""
        while True:
            if n.type == 'template_declaration':
                inner = [c for c in n.named_children if c.type not in ('template_parameter_list', 'requires_clause', 'comment')]
                if not inner:
                    return n
                n = inner[-1]
            elif n.type == 'linkage_specification':
                body = n.child_by_field_name('body')
                if body is None or body.type == 'declaration_list':
                    return n
                n = body
            elif n.type == 'friend_declaration':
                inner = next((c for c in n.named_children if c.type in ('declaration', 'function_definition')), None)
                if inner is None:
                    return n
                n = inner
            else:
                return n

    def function_declarator(self, e):
        d = e.child_by_field_name('declarator')
        while d is not None:
            if d.type == 'function_declarator':
                inner = d.child_by_field_name('declarator')
                if inner is None or inner.type != 'parenthesized_declarator':
                    return d
                # `void (*f(void))(int)` is a function returning a function pointer, its own
                # declarator inside the parentheses; `int (*callback)(int)` is a variable
                d = inner
                while d is not None and d.type in C_WRAPPERS and d.type != 'function_declarator':
                    d = self.inner_declarator(d)
                if d is None or d.type != 'function_declarator':
                    return None
                continue
            if d.type not in C_WRAPPERS:
                return None
            d = self.inner_declarator(d)
        return None

    def inner_declarator(self, d):
        """The declarator a wrapper holds: `&f()` holds `f()` with no field name."""
        inner = d.child_by_field_name('declarator')
        if inner is None:
            inner = next((c for c in d.named_children if c.type not in ('attribute_declaration', 'type_qualifier', 'ms_pointer_modifier')), None)
        return inner

    def declarator_name(self, d):
        while d is not None and d.type in C_WRAPPERS:
            d = self.inner_declarator(d)
        return d

    def classify(self, n):
        """(unit_type, the node that declares it)."""
        e = self.unwrap(n)
        ty = e.type
        if ty == 'function_definition':
            return 'fn', e
        if ty in ('declaration', 'field_declaration'):
            d = e.child_by_field_name('declarator')
            while d is not None and d.type == 'qualified_identifier':
                d = d.child_by_field_name('name')
            if self.function_declarator(e) is not None or (d is not None and d.type == 'operator_cast'):
                return 'fn', e
            spec = e.child_by_field_name('type')
            if spec is not None and spec.type in C_TYPES and e.child_by_field_name('declarator') is None:
                return C_TYPES[spec.type], spec
            return ('field' if ty == 'field_declaration' else 'var'), e
        if ty in C_TYPES:
            return C_TYPES[ty], e
        if ty == 'namespace_definition':
            return 'namespace', e
        if ty == 'linkage_specification':
            return 'extern', e
        if ty in C_IMPORTS:
            return 'imports', e
        if ty in ('preproc_def', 'preproc_function_def'):
            return 'macro', e
        if ty in ('alias_declaration', 'type_definition', 'concept_definition'):
            return 'type', e
        if ty == 'expression_statement':
            return 'macro_call', e
        return 'item', e

    def names_of(self, n):
        """Names one node declares, for `name` and a container's `members`."""
        ut, e = self.classify(n)
        if ut == 'fn':
            # `StorageMerge::read` defined in a namespace is a member of its class, and
            # `TEST(…)` a macro's, not the namespace's
            name = self.declarator_name(self.function_declarator(e) or e.child_by_field_name('declarator'))
            parts = scope_parts(self.s(name)) if name is not None else []
            if len(parts) != 1 or (e.child_by_field_name('type') is None and ALL_CAPS.match(parts[0])):
                return []
            return parts
        if ut in ('var', 'field') or (ut == 'type' and e.type == 'type_definition'):
            out = []
            for d in e.children_by_field_name('declarator'):
                name = self.declarator_name(d)
                if name is not None and name.type in C_IDENTIFIERS | {'qualified_identifier'}:
                    out += scope_parts(self.s(name))[-1:]
            return out
        if ut == 'macro_call':
            call = next((c for c in e.named_children if c.type == 'call_expression'), None)
            f = call.child_by_field_name('function') if call is not None else None
            return [strip_template_args(self.s(f))] if f is not None and f.type in ('identifier', 'qualified_identifier') else []
        name = e.child_by_field_name('name')
        return scope_parts(self.s(name))[-1:] if name is not None and ut != 'item' else []

    def body_names(self, body):
        """Names a body declares, those inside `#if` blocks included: a container's `members`."""
        out, stack = [], list(reversed(body.named_children))
        while stack:
            c = stack.pop()
            if c.type in C_TRANSPARENT:
                stack.extend(reversed(self.expand(c)))
            elif c.type == 'enumerator':
                name = c.child_by_field_name('name')
                out += [self.s(name)] if name is not None else []
            else:
                out += self.names_of(c)
        return out

    def walk(self, nodes, depth, parent, quals, owner, in_test, prev_end, access):
        """Rows for `nodes`, one level of a file or a container's body; returns where the last ends."""
        nodes, pending, k = list(nodes), [], 0
        while k < len(nodes):
            n = nodes[k]
            if n.type in C_TRANSPARENT:
                nodes[k:k + 1] = self.expand(n)
                continue
            if n.type == 'comment':
                if not pending and self.src[line_start(self.src, n.start_byte):n.start_byte].strip():
                    # `}  // namespace DB`, `#endif // X`: a comment ending a line stays with it
                    prev_end = max(prev_end, n.end_byte)
                else:
                    pending.append(n)
                k += 1
                continue
            if n.type in C_DIRECTIVES or n.id in self.guards:
                if n.type == 'access_specifier':
                    access = self.s(n).strip()
                pending.append(n)
                k += 1
                continue
            ut, e = self.classify(n)
            group = [n]
            if ut in C_GROUPED:
                # what the parser could not read, and macro calls, run together: one row
                same = {'item', 'macro_call'} if ut in ('item', 'macro_call') else {ut}
                while (k + 1 < len(nodes) and nodes[k + 1].type not in C_TRANSPARENT | C_DIRECTIVES | {'comment'}
                       and nodes[k + 1].id not in self.guards and self.classify(nodes[k + 1])[0] in same):
                    k += 1
                    group.append(nodes[k])
            first = pending[0] if pending else n
            if line_start(self.src, first.start_byte) < prev_end:
                # it starts on the line the previous row ends on: a row starts at a line, so it is
                # part of that row (`int a; int b;`, the pieces of a line the parser could not read)
                prev_end = max(prev_end, group[-1].end_byte)
                pending = []
                k += 1
                continue
            start = line_start(self.src, first.start_byte)
            meta = self.meta(ut, n, e, group, pending, quals, owner, in_test, access)
            unit = Unit(start, meta, depth, parent)
            self.units.append(unit)
            prev_end = group[-1].end_byte
            body = e.child_by_field_name('body')
            if (ut in C_CONTAINERS and body is not None and body.type in ('field_declaration_list', 'declaration_list')
                    and body.children and body.children[-1].type == '}' and not body.children[-1].is_missing
                    and b'\n' in self.t(body)):
                name = meta.get('name')
                if ut == 'namespace':
                    sub_quals, sub_owner = quals + (scope_parts(name) if name else []), None
                elif ut == 'extern':
                    sub_quals, sub_owner = quals, owner
                else:
                    sym = meta.get('symbol')
                    sub_quals = scope_parts(sym) if isinstance(sym, str) else quals + ([name] if name else [])
                    sub_owner = name
                sub_access = {'class': 'private', 'struct': 'public', 'union': 'public'}.get(ut)
                opener, closer = body.children[0], body.children[-1]
                inner_end = self.walk(body.named_children, depth + 1, unit, sub_quals, sub_owner,
                                      meta.get('test_code', False), opener.end_byte, sub_access)
                self.units.append(Unit(max(line_start(self.src, closer.start_byte), inner_end),
                                       {'unit_type': 'end', **{f: meta[f] for f in ('name', 'owner', 'symbol', 'test_code') if f in meta}},
                                       depth, unit))
            pending = []
            k += 1
        return prev_end

    def meta(self, ut, n, e, group, pending, quals, owner, in_test, access):
        m = {'unit_type': ut}
        docs = [self.t(c) for c in pending if c.type == 'comment']
        if docs:
            m['doc'] = doc_text(docs)
        body = e.child_by_field_name('body')
        names, extra, is_test = [], [], False
        head_end = n.end_byte
        if ut == 'imports':
            uses = []
            for g in group:
                if g.type == 'preproc_include':
                    path = g.child_by_field_name('path')
                    uses.append(self.s(path).strip('"<>') if path is not None else collapse(self.s(g)))
                else:
                    uses.append(collapse(re.sub(r'^(using\s+(namespace\s+)?|namespace\s+\w+\s*=\s*)|;$', '', self.s(g).strip())))
            m['uses'] = uses
        elif ut == 'fn':
            fd = self.function_declarator(e)
            name_node = self.declarator_name(fd) if fd is not None else None
            parts = scope_parts(self.s(name_node)) if name_node is not None else []
            outer = e.child_by_field_name('declarator')
            cast = outer
            while cast is not None and cast.type == 'qualified_identifier':
                cast = cast.child_by_field_name('name')
            if fd is None and cast is not None and cast.type == 'operator_cast':
                # `operator bool() const`, `X::operator String()`: a conversion
                target = cast.child_by_field_name('type')
                prefix = scope_parts(self.s(outer)[:cast.start_byte - outer.start_byte]) if cast is not outer else []
                parts = prefix + scope_parts('operator ' + (self.s(target) if target is not None else '?'))
            if parts:
                names, extra = parts[-1:], parts[:-1]
            if e.child_by_field_name('type') is None and parts and ALL_CAPS.match(parts[-1]) and fd is not None:
                # TEST(Suite, Name), REGISTER_FUNCTION(Name): a definition a macro writes
                macro = parts[-1]
                m['macros'] = [macro]
                args = re.findall(r'\w+', self.s(fd.child_by_field_name('parameters') or fd))
                if GTEST.match(macro) and len(args) >= 2:
                    names, extra, is_test = [args[1]], [args[0]], True
                    m['attrs'] = [macro]
            head_end = outer.end_byte if outer is not None else (body.start_byte if body is not None else n.end_byte)
            m['is_declaration'] = e.type != 'function_definition'
            if access:
                m['visibility'] = access
        elif ut in ('class', 'struct', 'union', 'enum'):
            name_node = e.child_by_field_name('name')
            parts = scope_parts(self.s(name_node)) if name_node is not None else []
            names, extra = parts[-1:], parts[:-1]      # `class Outer::Nested { … }`, defined outside Outer
            head_end = body.start_byte if body is not None else n.end_byte
            m['is_declaration'] = body is None
            bases = []
            for c in e.named_children:
                if c.type == 'base_class_clause':
                    for b in c.named_children:
                        if b.type in ('type_identifier', 'qualified_identifier', 'template_type'):
                            full = strip_template_args(re.sub(r'\s+', '', self.s(b)))
                            bases += [full] + ([full.split('::')[-1]] if '::' in full else [])
            if bases:
                m['bases'] = bases
            if access:
                m['visibility'] = access
            if body is not None:
                m['members'] = self.body_names(body)
        elif ut == 'namespace':
            name_node = e.child_by_field_name('name')
            names = [re.sub(r'\s+', '', self.s(name_node))] if name_node is not None else []
            head_end = body.start_byte if body is not None else n.end_byte
            if body is not None:
                m['members'] = self.body_names(body)
        elif ut == 'extern':
            head_end = body.start_byte if body is not None else n.end_byte
        elif ut == 'macro':
            names = [self.s(e.child_by_field_name('name'))]
            quals = []          # the preprocessor knows no namespace
            value = e.child_by_field_name('value')
            head_end = value.start_byte if value is not None else e.end_byte
        else:
            names = [x for g in group for x in self.names_of(g)]
            if ut in ('var', 'field') and access:
                m['visibility'] = access
        if extra and quals and extra[0] in quals:       # `DB::f` written inside namespace DB
            quals = quals[:quals.index(extra[0])]
        fn_owner = extra[-1] if extra else owner
        if fn_owner:
            m['owner'] = fn_owner
        if names:
            m['name'] = names[0] if len(names) == 1 else names
            symbols = ['::'.join(quals + extra + [x]) for x in names]
            m['symbol'] = symbols[0] if len(symbols) == 1 else symbols
        if ut not in C_GROUPED:
            m['signature'] = collapse(self.src[n.start_byte:max(head_end, n.start_byte)].decode(errors='replace').rstrip(' ;{'))
        if is_test:
            m['is_test'] = True
        if in_test or is_test:
            m['test_code'] = True
        calls, refs, macros = set(), set(), set(m.get('macros', []))
        for g in group:
            self.scan(g, calls, refs, macros, skip=body if ut in C_CONTAINERS else None)
        m['calls'], m['refs'], m['macros'] = sorted(calls), sorted(refs), sorted(macros)
        return {k: v for k, v in m.items() if v not in ('', [], None)}

    def scan(self, n, calls, refs, macros, skip=None):
        stack = [n]
        while stack:
            x = stack.pop()
            if (skip is not None and x.id == skip.id) or x.type in C_NO_SCAN:
                continue
            ty = x.type
            if ty in C_IDENTIFIERS:
                refs.add(self.s(x))
            elif ty == 'call_expression':
                f = x.child_by_field_name('function')
                if f is not None:
                    self.add_call(f, calls, macros)
            elif ty == 'preproc_arg':      # a macro's body is text: its words, and `name(` as a call
                text = re.sub(r'"(\\.|[^"\\])*"', '', self.s(x))
                refs.update(re.findall(r'[A-Za-z_]\w*', text))
                for c in re.findall(r'([A-Za-z_][\w:]*)\s*\(', text):
                    if c not in C_KEYWORDS:
                        calls.update({c, c.split('::')[-1]})
            stack.extend(x.children)

    def add_call(self, f, calls, macros):
        if f.type == 'template_function':
            f = f.child_by_field_name('name') or f
        if f.type == 'field_expression':
            f = f.child_by_field_name('field') or f
            if f.type == 'template_method':
                f = f.child_by_field_name('name') or f
        if f.type in ('identifier', 'field_identifier', 'qualified_identifier', 'destructor_name'):
            full = strip_template_args(re.sub(r'\s+', '', self.s(f)))
            if len(full) > 120:
                return
            last = full.split('::')[-1]
            calls.update({full, last})
            if ALL_CAPS.match(last):
                macros.add(last)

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


def header_lang(files):
    """A `.h` is C++ in a repository with C++ sources, else C."""
    return 'cpp' if any(Path(f).suffix in CPP_EXTS for f in files) else 'c'


def file_rows(root, path, data, repo, commit, crates, h_lang='cpp'):
    p = Path(path)
    lang = (h_lang if p.suffix == '.h' else
            LANG_BY_NAME.get(p.name) or LANG_BY_EXT.get(p.suffix) or p.suffix.lstrip('.') or 'text')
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
        elif lang in ('c', 'cpp'):
            units = CFile(path, data, lang).parse()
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
    # starts must rise strictly; a unit that starts where another does gives way, except the
    # file row, which is left empty when the first element starts the file
    units.sort(key=lambda u: u.start)
    kept = [units[0]]
    for u in units[1:]:
        if u.start > kept[-1].start or len(kept) == 1:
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
        if row['unit_type'] in ('fn', 'class', 'struct', 'union', 'enum'):
            row['is_declaration'] = bool(row.get('is_declaration'))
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
    crates, h_lang = rust_crates(root, files), header_lang(files)
    for f in files:
        yield from file_rows(root, f, (root / f).read_bytes(), repo, commit, crates, h_lang)

# ---------------------------------------------------------------------------------------- commands


def quote(v):
    return '"' + v.replace('\\', '\\\\').replace('"', '\\"') + '"'


def fetch_file(db, repo, path):
    # ids are path#seq in five digits, so id order is seq order
    return list(db.scan(f'repo:{quote(repo)} AND path:{quote(path)}', ['seq', 'text', 'unit_type', 'content']))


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
    ap.add_argument('--index', help='index name (default: the repository\'s name, lowercased)')
    ap.add_argument('--repo', help='repository name (default: the root folder name)')
    ap.add_argument('--url', default=BASE_URL)
    ap.add_argument('--reset', action='store_true', help='schema: delete the documents when the change needs an empty index')
    a = ap.parse_args()
    root = Path(git(Path(a.root), 'rev-parse', '--show-toplevel').decode().strip())
    repo = a.repo or root.name
    a.index = a.index or re.sub(r'[^a-z0-9_-]+', '-', repo.lower()).strip('-_') or 'code'
    db = Db(a.url, a.index)

    if a.command == 'schema':
        # the schema is FIELDS and DESCRIPTION above, its versions in git: no snapshots are kept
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
        sys.exit(status != 200)

    if a.command == 'dump':
        listed = repo_files(root)
        for row in file_rows(root, a.target, (root / a.target).read_bytes(), repo, 'HEAD',
                             rust_crates(root, listed), header_lang(listed)):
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
            if h['unit_type'] in ('impl', 'trait', 'mod', *C_CONTAINERS):     # a container: its rows up to its end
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
        held = {h['path']: h.get('blob') for h in db.scan(f'repo:{quote(repo)} AND unit_type:file', ['path', 'blob'])}
        crates, h_lang = rust_crates(root, files), header_lang(files)
        commit = git(root, 'rev-parse', '--short=12', 'HEAD').decode().strip()
        changed, rows = [], []
        for f in files:
            data = (root / f).read_bytes()
            if held.get(f) != blob_id(data):
                changed.append(f)
                rows += file_rows(root, f, data, repo, commit, crates, h_lang)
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
