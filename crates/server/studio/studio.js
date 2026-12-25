// CameoDB Studio: the page a node serves at /studio/. It asks that node and nothing else, changes
// no document, schema or key, and holds no data of its own. The Agents page is in agents.js,
// the page over these files in files.js, and the colours of a text shown as code in code.js.
'use strict';

// ======================================================================= helpers
const store = {
  get(k, d) { try { const v = localStorage.getItem('cameodb-studio:' + k); return v == null ? d : JSON.parse(v); } catch { return d; } },
  set(k, v) { try { localStorage.setItem('cameodb-studio:' + k, JSON.stringify(v)); } catch { /* private mode */ } },
  del(k) { try { localStorage.removeItem('cameodb-studio:' + k); } catch { /* private mode */ } },
};
// This script is in the head, so the mode is set before anything is painted.
const theme = () => (store.get('theme') === 'light' ? 'light' : 'dark');
document.documentElement.dataset.theme = theme();

const $ = (s, r = document) => r.querySelector(s);
const ESC = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ESC[c]);
const enc = encodeURIComponent;
const isNum = v => typeof v === 'number' || typeof v === 'bigint';
const fmtNum = n => (isNum(n) ? n : Number(n)).toLocaleString('en-US', { maximumFractionDigits: 4 });
const fmtBytes = b => { if (b == null) return '—'; const u = ['B', 'KB', 'MB', 'GB', 'TB']; let i = 0; while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; } return `${b.toFixed(b < 100 && i ? 1 : 0)} ${u[i]}`; };
const ISO = /^(\d{4}-\d{2}-\d{2})T(\d{2}:\d{2})(:\d{2}(?:\.\d+)?)?(Z|[+-]\d{2}:?\d{2})?$/;
const fmtDate = v => { const m = ISO.exec(v); if (!m) return String(v); return m[2] === '00:00' && (!m[3] || /^:00(\.0+)?$/.test(m[3])) ? m[1] : `${m[1]} ${m[2]}`; };
const fmtAge = s => (s < 2 ? 'just now' : s < 60 ? `${s} s ago` : s < 3600 ? `${Math.floor(s / 60)} min ago` : `${Math.floor(s / 3600)} h ago`);
const plural = (n, one, many = one + 's') => `${fmtNum(n)} ${n === 1 ? one : many}`;
const NUMERIC = new Set(['i64', 'u64', 'f64']);
const svg = d => `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${d}</svg>`;
const ICON = {
  copy: svg('<rect x="9" y="9" width="12" height="12" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h10"/>'),
  link: svg('<path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7"/><path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7"/>'),
  x: svg('<path d="M18 6 6 18M6 6l12 12"/>'),
  up: svg('<path d="m18 15-6-6-6 6"/>'),
  down: svg('<path d="m6 9 6 6 6-6"/>'),
  left: svg('<path d="m15 18-6-6 6-6"/>'),
  right: svg('<path d="m9 18 6-6-6-6"/>'),
  refresh: svg('<path d="M21 12a9 9 0 1 1-2.64-6.36L21 8"/><path d="M21 3v5h-5"/>'),
};
function toast(msg, ms = 1800) {
  const t = document.createElement('div'); t.className = 'toast'; t.setAttribute('role', 'status'); t.textContent = msg; document.body.appendChild(t);
  setTimeout(() => t.remove(), ms);
}
async function copy(text, what = 'Copied') {
  try { await navigator.clipboard.writeText(text); }
  catch { const ta = document.createElement('textarea'); ta.value = text; document.body.appendChild(ta); ta.select(); document.execCommand('copy'); ta.remove(); }
  toast(what);
}
// Widths that come from data, and the colours a style sheet names, each under its own name. The
// page's policy allows no style attribute, so they are set here.
function paint(root) {
  root.querySelectorAll('[data-w]').forEach(e => { e.style.width = `${e.dataset.w}%`; });
  root.querySelectorAll('.c-h').forEach(e => { e.style.textDecorationColor = e.textContent; });
}
// Replaces what an element shows only when it changed, so a refresh leaves a selection alone.
function put(el, html) { if (el && el._html !== html) { el._html = html; el.innerHTML = html; paint(el); } }

// JSON.parse reads every number as a float, and an integer past 2^53 comes out as another integer.
// Those are carried as BigInt, through a marker no document can guess.
const BIG = `big-${Math.random().toString(36).slice(2)}:`;
const TOKEN = /"[^"\\]*(?:\\.[^"\\]*)*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g;
function parseJson(text) {
  if (!/\d{16}/.test(text)) return JSON.parse(text);
  const marked = text.replace(TOKEN, t => (/^-?\d{16,}$/.test(t) && !Number.isSafeInteger(Number(t)) ? `"${BIG}${t}"` : t));
  return JSON.parse(marked, (k, v) => (typeof v === 'string' && v.startsWith(BIG) ? BigInt(v.slice(BIG.length)) : v));
}
const BIG_OUT = new RegExp(`"${BIG}(-?\\d+)"`, 'g');
const toJson = (v, indent) => JSON.stringify(v, (k, x) => (typeof x === 'bigint' ? BIG + x : x), indent).replace(BIG_OUT, '$1');
function jsonHtml(obj) {
  return esc(toJson(obj, 2)).replace(
    /(&quot;(?:\\.|(?!&quot;).)*?&quot;)(\s*:)?|\b(true|false)\b|\bnull\b|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g,
    (m, str, colon, lit) => (str ? (colon ? `<span class="jk">${str}</span>:` : `<span class="js">${str}</span>`)
      : lit ? `<span class="jb">${m}</span>` : m === 'null' ? '<span class="jz">null</span>' : `<span class="jn">${m}</span>`));
}

// ======================================================================= the node
// Relative to where this page is served from, so a proxy may put the node under a path of its own.
const BASE = new URL('..', location.href.split('#')[0]);
const NODE = BASE.href.replace(/\/$/, '');
const auth = {
  get key() { try { return sessionStorage.getItem('cameodb-studio:key') || ''; } catch { return this.held || ''; } },
  set key(k) { this.held = k; try { if (k) sessionStorage.setItem('cameodb-studio:key', k); else sessionStorage.removeItem('cameodb-studio:key'); } catch { /* kept in memory */ } },
};
async function api(method, path, body, more) {
  const headers = { ...more };
  if (body) headers['Content-Type'] = 'application/json';
  if (auth.key) headers.Authorization = `Bearer ${auth.key}`;
  let r;
  try { r = await fetch(new URL(path.slice(1), BASE), { method, headers, body: body ? toJson(body) : undefined, cache: 'no-store' }); }
  catch { return { ok: false, status: 0, data: { error: `Nothing answers at ${NODE}.` } }; }
  const text = await r.text().catch(() => '');
  let data;
  try { data = parseJson(text); } catch { data = { error: text.slice(0, 600) || `HTTP ${r.status}` }; }
  if (r.status === 401) showLock(auth.key ? 'The node does not accept this key.' : '');
  return { ok: r.ok, status: r.status, data };
}
const errorOf = r => r.data?.error || `HTTP ${r.status}`;

// ======================================================================= state
const S = {
  health: null, healthError: null, indexes: [], loaded: false, listError: null,
  listed: null,           // on a cluster: how many nodes the listing covers, and how many failed
  configs: {},            // index -> _config (version, thumbprint, id_fields)
  ranges: {},             // index -> metrics {min, max}
  route: { page: 'home' }, rendered: '',
  res: null, req: null, searched: '', seq: 0, sel: -1, rec: null, recTab: 'fields',
  ranked: {},             // index -> field names, the most telling first
  facets: {},             // index -> {values, ranges}: the fields the filter panel lists
  facetSeq: 0,
};
const idxByName = n => S.indexes.find(i => i.name === n);
const current = () => idxByName(S.route.index);
// Listings are replaced while requests are under way, so an index is told by its name.
const shown = idx => S.route.page === 'index' && S.route.index === idx.name;
const fieldMap = idx => new Map((idx?.fields || []).map(f => [f.name, f]));
const clustered = () => !!S.health?.cluster_enabled && (S.health.total_nodes || 1) > 1;
const damageOf = name => (S.health?.damaged_indexes || []).find(d => d.index === name);

// The node answers offset + limit up to here; past it a page costs what a limit that large does.
const DEEPEST = 10000;

// ======================================================================= routing
// #/i/<index>[/schema]?q=&sort=&limit=&offset=&re=&rf=&rc=&rec=  |  #/node
// #/agents?name=<text>  |  #/agents/answers?index=<index, or * for all>  |  #/studio?file=<name>
function parseHash() {
  const [path, qs] = (location.hash.slice(1) || '/').split(/\?(.*)/s);
  const p = new URLSearchParams(qs || '');
  let seg;
  try { seg = path.split('/').filter(Boolean).map(decodeURIComponent); } catch { return { page: 'bad' }; }
  if (seg[0] === 'node') return { page: 'node' };
  if (seg[0] === 'agents') return seg[1] === 'answers' ? { page: 'agents', tab: 'answers', index: p.get('index') || '' } : { page: 'agents', tab: 'texts', name: p.get('name') || '' };
  if (seg[0] === 'studio') return { page: 'studio', file: p.get('file') || '' };
  if (seg[0] !== 'i' || !seg[1]) return { page: seg.length ? 'bad' : 'home' };
  const whole = (v, d) => { const n = Math.floor(Number(v)); return Number.isFinite(n) && n > 0 ? n : d; };
  const limit = Math.min(whole(p.get('limit'), 25), 200);
  return {
    page: 'index', index: seg[1], tab: seg[2] === 'schema' ? 'schema' : 'browse',
    q: p.get('q') ?? '', sort: p.get('sort') || '', limit, offset: Math.min(whole(p.get('offset'), 0), DEEPEST - limit),
    re: p.get('re') || '', rf: p.get('rf') || '', rc: p.get('rc') === '1', rec: p.get('rec') || '',
  };
}
function hashOf(r) {
  if (r.page === 'node') return '#/node';
  if (r.page === 'agents') return r.tab === 'answers' ? `#/agents/answers${r.index ? `?index=${enc(r.index)}` : ''}` : `#/agents${r.name ? `?name=${enc(r.name)}` : ''}`;
  if (r.page === 'studio') return `#/studio${r.file ? `?file=${enc(r.file)}` : ''}`;
  if (r.page !== 'index') return '#/';
  const base = `#/i/${enc(r.index)}`;
  if (r.tab === 'schema') return `${base}/schema`;
  const p = new URLSearchParams();
  if (r.q) p.set('q', r.q);
  if (r.sort) p.set('sort', r.sort);
  if (r.limit && r.limit !== 25) p.set('limit', r.limit);
  if (r.offset) p.set('offset', r.offset);
  if (r.re) { p.set('re', r.re); if (r.rf) p.set('rf', r.rf); if (r.rc) p.set('rc', '1'); }
  if (r.rec) p.set('rec', r.rec);
  const s = p.toString();
  return s ? `${base}?${s}` : base;
}
// `quiet` replaces the address instead of adding a step to go back through.
function go(patch, { quiet = false, again = false } = {}) {
  const h = hashOf({ ...S.route, rec: '', ...patch });
  if (again) S.searched = '';
  if (h !== location.hash) history[quiet ? 'replaceState' : 'pushState'](null, '', h);
  route();
}
const searchKey = r => JSON.stringify([r.index, r.q, r.sort, r.limit, r.offset, r.re, r.rf, r.rc]);

async function route() {
  const r = S.route = parseHash();
  if (!S.loaded) return;
  closePop();
  if (r.page !== 'node') node.leave();
  if (r.page !== 'agents') agents.leave();
  if (r.page !== 'studio') studio.leave();
  if (r.page === 'home') {
    const last = store.get('last-index');
    const target = idxByName(last) ? last : S.indexes[0]?.name;
    return go(target ? { page: 'index', index: target, tab: 'browse', q: '', sort: '', limit: 25, offset: 0, re: '' } : { page: 'node' }, { quiet: true });
  }
  renderSide();
  if (r.page === 'node') return node.show();
  if (r.page === 'agents') return agents.show();
  if (r.page === 'studio') return studio.show();
  if (r.page === 'bad') { S.rendered = ''; document.title = 'CameoDB Studio'; $('#main').innerHTML = '<div class="empty"><b>This address does not name a page</b><a href="#/">Open an index</a></div>'; return; }
  const idx = current();
  if (!idx) return renderMissing(r.index);
  store.set('last-index', idx.name);
  document.title = `${idx.name} · CameoDB Studio`;
  const key = `${idx.name}/${r.tab}`;
  if (S.rendered !== key) { S.rendered = key; S.searched = ''; S.sel = -1; S.rec = null; renderIndexPage(idx); } else syncIndexPage(idx);
  if (r.tab === 'schema') return renderSchema(idx);
  if (S.searched !== searchKey(r)) await runSearch(idx); else await syncRecord(idx);
}

// ======================================================================= connection and sidebar
async function pollHealth() {
  const h = await api('GET', '/_cluster/health');
  S.health = h.ok ? h.data : null;
  S.healthError = h.ok ? null : errorOf(h);
  renderConn();
  return h;
}
// On a cluster each index is counted over every node; a single node lists its own.
async function listIndexes(sizes) {
  const r = await api('GET', (clustered() ? '/_cluster/_indexes' : '/_indexes') + (sizes ? '?data_size=true' : ''));
  if (r.ok) {
    const before = new Map(S.indexes.map(i => [i.name, i]));
    S.indexes = (r.data.indexes || []).map(i => {
      const old = before.get(i.name);
      return !sizes && old ? { ...i, data_size_bytes: old.data_size_bytes, total_size_bytes: old.total_size_bytes } : i;
    }).sort((a, b) => a.name.localeCompare(b.name));
  }
  S.listError = r.ok ? null : errorOf(r);
  if (r.ok) S.listed = r.data.nodes_contacted == null ? null : { nodes: r.data.nodes_contacted, failed: r.data.nodes_failed || 0 };
  return r;
}
async function loadAll() {
  if ((await pollHealth()).status === 401) return;
  const list = await listIndexes(false);
  if (list.status === 401) return;
  hideLock();
  S.loaded = true; S.rendered = ''; S.configs = {}; S.ranges = {}; S.facets = {}; S.ranked = {};
  route();
  if (!auth.key) { agents.peek(); studio.peek(); }
  // Measuring the documents' files costs the node more, so the sizes come after the page is up.
  if (list.ok && (await listIndexes(true)).ok) {
    renderSide();
    const idx = current();
    if (idx) put($('#storage'), storageHtml(idx));
  }
}
const totalOf = i => i.total_size_bytes ?? (i.data_size_bytes != null ? i.data_size_bytes + (i.index_size_bytes || 0) : null);
function sizeTitle(i) {
  if (i.data_size_bytes == null) return `Index ${fmtBytes(i.index_size_bytes)}`;
  return `Data ${fmtBytes(i.data_size_bytes)} + index ${fmtBytes(i.index_size_bytes)} = ${fmtBytes(totalOf(i))}`;
}
function storageHtml(i) {
  const d = i.data_size_bytes, x = i.index_size_bytes || 0;
  if (d == null) return `<div class="l">Storage</div><div class="v">${fmtBytes(x)} <small>index</small></div>`;
  return `<div class="l">Storage</div><div class="v">${fmtBytes(totalOf(i))} <small>${fmtBytes(d)} data · ${fmtBytes(x)} index</small></div>
    <div class="split" aria-hidden="true"><span class="sd" data-w="${(d / (totalOf(i) || 1)) * 100}"></span><span class="sx"></span></div>`;
}
function renderConn() {
  const h = S.health;
  $('#conn-dot').className = `dot ${h ? h.status : 'down'}`;
  $('#conn-t').textContent = h ? `${h.node_name || 'Node'} · ${h.status}` : 'Not answering';
  $('#conn-s').textContent = `${BASE.host}${h?.queue_depth != null ? ` · ${fmtNum(h.queue_depth)} waiting` : ''}`;
  $('#conn').title = h ? `${h.node_name || ''} ${h.node_id || ''}`.trim() : S.healthError || '';
  $('#btn-lock').classList.toggle('hidden', !auth.key);
}
function renderSide() {
  const r = S.route, f = $('#idx-filter').value.toLowerCase();
  $('#idx-count').textContent = S.indexes.length ? `· ${S.indexes.length}` : '';
  $('#idx-filter-wrap').classList.toggle('hidden', S.indexes.length < 8);
  const items = S.indexes.filter(i => !f || i.name.toLowerCase().includes(f));
  put($('#idx-list'), items.map(i => {
    const on = r.page === 'index' && r.index === i.name;
    return `<a class="idx ${on ? 'on' : ''}" ${on ? 'aria-current="page"' : ''} href="#/i/${enc(i.name)}" title="${esc(`${i.name}\n${sizeTitle(i)}`)}"><div class="n">${esc(i.name)}</div>
      <div class="m">${damageOf(i.name) ? '<span class="bad">damaged</span> · ' : ''}${plural(i.document_count ?? 0, 'doc')} · ${fmtBytes(totalOf(i) ?? i.index_size_bytes)}</div></a>`;
  }).join('') || `<div class="side-empty">${esc(S.listError ? `The indexes could not be listed: ${S.listError}` : S.indexes.length ? 'No index matches.' : 'No indexes yet.')}</div>`);
  $('#nav-node').classList.toggle('on', r.page === 'node');
  $('#nav-agents').classList.toggle('on', r.page === 'agents');
  $('#nav-studio').classList.toggle('on', r.page === 'studio');
}

// ======================================================================= key
function showLock(why) {
  auth.key = ''; S.loaded = false; agents.forget(); studio.forget();
  // Several requests may be refused at once; the first one said why.
  if (!why && !$('#lock').classList.contains('hidden')) return;
  node.leave();
  $('#app').classList.add('hidden'); $('#lock').classList.remove('hidden');
  $('#lock-bad').textContent = why; $('#lock-bad').classList.toggle('hidden', !why);
  $('#lock-key').value = ''; $('#lock-key').focus();
}
function hideLock() { $('#lock').classList.add('hidden'); $('#app').classList.remove('hidden'); }

// ======================================================================= index page
function renderMissing(name) {
  S.rendered = '';
  document.title = 'CameoDB Studio';
  $('#main').innerHTML = S.health && !S.listError
    ? `<div class="empty"><b>No index named <span class="mono">${esc(name)}</span></b>Pick one from the list.</div>`
    : `<div class="empty"><b>The indexes could not be read</b><p>${esc(S.listError || S.healthError)}</p><p><button class="link-btn" data-act="reload">Try again</button></p></div>`;
}
async function ensureConfig(idx) {
  if (S.configs[idx.name]) return S.configs[idx.name];
  const r = await api('GET', `/api/${enc(idx.name)}/_config`);
  if (r.ok) S.configs[idx.name] = r.data;
  return r.ok ? r.data : null;
}
function renderIndexPage(idx) {
  const r = S.route, schema = r.tab === 'schema', sortable = (idx.fields || []).filter(f => f.sortable);
  $('#main').innerHTML = `<div class="page">
    <header class="ih">
      <div class="grow"><h1>${esc(idx.name)}</h1>
        ${idx.description ? `<div class="desc" id="desc"><div class="txt">${esc(idx.description)}</div><button class="link-btn hidden" data-act="desc">Show more</button></div>` : ''}</div>
      <div class="stat"><div class="l">Documents</div><div class="v">${fmtNum(idx.document_count ?? 0)}</div></div>
      <div class="stat" id="storage"></div>
      <div class="stat opt"><div class="l">Shards</div><div class="v">${idx.warm_shards ?? '?'} <small>/ ${idx.shard_count ?? '?'} warm</small></div></div>
      <div class="stat opt"><div class="l">Schema</div><div class="v" id="schema-ver">—</div></div>
    </header>
    <div class="bar">
      <nav class="tabs" aria-label="Views"><a href="#/i/${enc(idx.name)}" class="${schema ? '' : 'on'}">Browse</a><a href="#/i/${enc(idx.name)}/schema" class="${schema ? 'on' : ''}">Schema <small>${(idx.fields || []).length}</small></a></nav>
      ${schema ? '<input class="field" id="sfilter" placeholder="Filter fields" aria-label="Filter fields"><span class="small" id="scount"></span>' : `
      <form class="qform" id="qform" autocomplete="off">
        <div class="qwrap"><input class="field mono" id="q" spellcheck="false" placeholder="words, field:value, field:[a TO b], &quot;a phrase&quot;, id:KEY" aria-label="Query">
          <div class="suggest hidden" id="suggest"></div></div>
        <div class="sel"><label for="sort-f">Sort</label><select id="sort-f"><option value="">relevance</option>${sortable.map(f => `<option>${esc(f.name)}</option>`).join('')}</select>
          <button type="button" class="dir" id="sort-d" aria-label="Sort direction"></button></div>
        <div class="sel"><select id="limit" aria-label="Rows per page"></select></div>
        <button class="btn primary tall" type="submit">Search</button>
      </form>`}
    </div>
    ${schema ? '<div class="kvline" id="skeys"></div><div class="tcard"><div class="tbox" id="sbox"></div></div>' : `
    <div class="meta"><button class="btn" id="btn-filters" data-act="filters" aria-expanded="false">Filters</button><span class="sum" id="sum"></span>
      <button class="btn" data-act="cols" id="btn-cols">Columns</button>
      ${grepFields(idx).length ? '<button class="btn" data-act="regex" id="btn-regex" aria-expanded="false">Regex</button>' : ''}
      <button class="btn" data-act="curl" title="Copy this search as a curl command">curl</button><button class="btn" data-act="copy-res" title="Copy the node's answer">JSON</button></div>
    <form class="bar hidden" id="reform" autocomplete="off">
      <div class="sel"><label for="re-f">Regex in</label><select id="re-f">${grepFields(idx).map(f => `<option>${esc(f)}</option>`).join('')}</select></div>
      <input class="field mono grow" id="re" spellcheck="false" placeholder="fn \\w+_handler" aria-label="Regular expression">
      <label class="muted"><input type="checkbox" id="re-c"> Match case</label>
      <button class="btn tall" type="submit">Apply</button><button class="btn tall" type="button" data-act="regex-off">Clear</button></form>
    <div id="notices"></div>
    <div class="work" id="work">
      <section class="filters hidden" id="filters" aria-label="Filters"></section>
      <section class="results" aria-label="Results"><div class="tcard" id="tcard"><div class="tbox" id="gbox"></div></div><div class="pager" id="pager"></div></section>
      <section class="record hidden" id="record" aria-label="Record"></section></div>`}
  </div>`;
  put($('#storage'), storageHtml(idx));
  const d = $('#desc .txt');
  if (d && d.scrollHeight > d.clientHeight + 2) $('#desc .link-btn').classList.remove('hidden');
  ensureConfig(idx).then(c => {
    if (c && shown(idx)) put($('#schema-ver'), `v${esc(c.version)} <small class="mono">${esc(String(c.thumbprint || '').slice(0, 8))}</small>`);
  });
  if (schema) return;
  bindQuery(idx);
  $('#gbox').addEventListener('scroll', edge, { passive: true });
  gridWatch.disconnect(); gridWatch.observe($('#gbox'));
  showFilters(store.get('filters', false));
  syncIndexPage(idx);
}
function syncIndexPage(idx) {
  const r = S.route;
  if (r.tab !== 'browse') return;
  const q = $('#q');
  if (document.activeElement !== q || !q.dataset.typed) q.value = r.q;
  const [f, o] = r.sort.split(':');
  $('#sort-f').value = f && fieldMap(idx).get(f)?.sortable ? f : '';
  $('#sort-d').disabled = !$('#sort-f').value;
  $('#sort-d').textContent = !$('#sort-f').value ? '↕' : o === 'asc' ? '↑ asc' : '↓ desc';
  $('#limit').innerHTML = [...new Set([10, 25, 50, 100, 200, r.limit])].sort((a, b) => a - b).map(n => `<option value="${n}">${n} rows</option>`).join('');
  $('#limit').value = String(r.limit);
  if (r.re) { showRegex(true); $('#re').value = r.re; $('#re-c').checked = r.rc; if (r.rf) $('#re-f').value = r.rf; }
  $('#btn-regex')?.classList.toggle('on', !!r.re);
  const n = filterClauses(idx).length, b = $('#btn-filters');
  b.textContent = n ? `Filters · ${n}` : 'Filters';
  b.classList.toggle('on', n > 0 || b.getAttribute('aria-expanded') === 'true');
}

// ---------- a query as a chain of ANDed clauses
// Its top-level clauses, or null when it is anything but `a AND b AND NOT c`. Two bare words are an
// OR, and an AND written after them takes the last one alone, so such a query has to be wrapped
// before a clause is added: `(dragon wizard) AND author:"…"`.
function andClauses(q) {
  const out = [], n = q.length;
  let i = 0, want = true, not = false;
  for (;;) {
    while (i < n && /\s/.test(q[i])) i++;
    if (i >= n) break;
    const start = i;
    let depth = 0;
    while (i < n && (depth || !/\s/.test(q[i]))) {
      const c = q[i];
      if (c === '\\') i++;
      else if (c === '"') { i++; while (i < n && q[i] !== '"') i += q[i] === '\\' ? 2 : 1; if (i >= n) return null; }
      else if ('([{'.includes(c)) depth++;
      else if (')]}'.includes(c) && --depth < 0) return null;
      i++;
    }
    if (depth) return null;
    const t = q.slice(start, i);
    if (t === 'OR' || t.endsWith(':')) return null;
    if (t === 'AND') { if (want) return null; want = true; }
    else if (!want) return null;
    else if (t === 'NOT') { if (not) return null; not = true; }
    else { out.push(not ? `NOT ${t}` : t); want = not = false; }
  }
  return out.length && !want ? out : null;
}
function withClause(q, clause) {
  if (!q || q === '*') return clause;
  const cs = andClauses(q);
  return !cs ? `(${q}) AND ${clause}` : cs.includes(clause) ? q : `${q} AND ${clause}`;
}
function withoutClauses(q, drop) {
  const left = (andClauses(q) || [q]).filter(c => !drop(c));
  // What was wrapped to take a filter is given back as it was typed.
  if (left.length === 1 && left[0].startsWith('(') && left[0].endsWith(')') && !/[()"\\]/.test(left[0].slice(1, -1))) return left[0].slice(1, -1);
  return left.join(' AND ');
}
function filterClauses(idx) {
  const fm = fieldMap(idx);
  return (andClauses(S.route.q.trim()) || []).filter(c => fm.has(/^(?:NOT )?([^\s:"([{]+):/.exec(c)?.[1]));
}
function clauseOf(f, v) {
  return `${f.name}:${isNum(v) || typeof v === 'boolean' ? v : `"${String(v).replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`}`;
}
function canFilter(f, v) {
  return !!f && f.searchable !== false && f.type !== 'json' && f.type !== 'bytes' && v != null && typeof v !== 'object' && String(v).length <= 160;
}
function addFilter(name, v, neg) {
  go({ q: withClause(S.route.q.trim(), (neg ? 'NOT ' : '') + clauseOf(fieldMap(current()).get(name), v)), offset: 0 });
  toast(neg ? `Excluded ${name}` : `Filtered on ${name}`);
}

// ---------- search
function requestBody(r) {
  const body = { query: r.q.trim() || '*', limit: r.limit, offset: r.offset };
  if (r.sort) { const [f, o] = r.sort.split(':'); body.sort = { field: f, order: o === 'asc' ? 'asc' : 'desc' }; }
  if (r.re) body.grep = { field: r.rf || grepFields(current())[0], pattern: r.re, case_sensitive: r.rc };
  return body;
}
async function runSearch(idx) {
  const r = S.route, seq = ++S.seq, body = requestBody(r);
  S.searched = searchKey(r);
  S.req = { index: idx.name, body };
  S.sel = -1; S.rec = null; renderRecord(idx);
  $('#suggest').classList.add('hidden');
  $('#gbox').classList.add('busy');
  if (filtersOpen()) loadFacets(idx);
  const t0 = performance.now();
  const [res] = await Promise.all([api('POST', `/api/${enc(idx.name)}/search`, body), ensureConfig(idx)]);
  if (seq !== S.seq || !$('#gbox')) return;
  $('#gbox').classList.remove('busy');
  S.res = { ...res, index: idx.name, rtt: Math.round(performance.now() - t0) };
  if (res.ok && r.q.trim()) remember(idx.name, r.q.trim());
  renderResults(idx);
  await syncRecord(idx);
}
const notice = (title, body, kind = '') => `<div class="notice ${kind}"><b>${title}</b> ${body}</div>`;
function noticesOf(idx, d) {
  const out = [], sh = d.stats?.shards, hurt = damageOf(idx.name);
  if (hurt) out.push(notice(`This index has a damaged file on ${plural(hurt.shards, 'shard')}.`, 'Documents kept there may be missing below, and writes to them are refused. <a href="#/node">What to do</a>'));
  if (d._discarded_clauses?.length) out.push(notice('Part of the query was dropped, so these results are not what you asked for.', `<ul>${d._discarded_clauses.map(c => `<li>${esc(c)}</li>`).join('')}</ul>`));
  if (d._approximate_sort) out.push(notice(`The order by <code>${esc(d._approximate_sort)}</code> is approximate.`, 'The field has no fast column, so only the best matches were ordered.'));
  if (d._narrowed_default_fields) { const n = d._narrowed_default_fields; out.push(notice('Bare words searched some of the default fields only:', `${n.searched.map(f => `<code>${esc(f)}</code>`).join(', ')} of ${n.available}. Name a field to search it.`)); }
  if (d.grep?.partial) out.push(notice('The regex was run on part of the matches.', `${fmtNum(d.grep.verified)} of ${fmtNum(d.grep.candidates)} candidates were read. Narrow the query to cover them all.`));
  const lost = d.stats?.nodes?.failed?.length || 0;
  // The damaged file is said above, for this node's own; a cluster's answer may be missing another node's.
  if (sh?.failed > 0 && (lost || sh.failed > (hurt?.shards || 0))) out.push(notice(lost ? `${plural(lost, 'node')} did not answer, and ${sh.failed} of ${sh.total} shards are missing.` : `${sh.failed} of ${sh.total} shards did not answer.`, `These results are partial. ${esc((d.errors || []).join('; ').slice(0, 300))}`, 'bad'));
  if (d.schema_divergence) out.push(notice('Nodes answered under different schemas.', esc(d.schema_divergence.note || '')));
  return out.join('');
}
function renderResults(idx) {
  const { ok, status, data, rtt } = S.res, box = $('#gbox'), r = S.route;
  box._html = null; box.scrollTop = 0;
  if (!ok) {
    $('#sum').innerHTML = '';
    put($('#notices'), notice(status === 0 ? 'The node did not answer.' : status === 503 || status === 429 ? 'The node is busy.' : 'The search was refused.', esc(errorOf(S.res)), 'bad'));
    box.innerHTML = ''; $('#pager').innerHTML = ''; $('#tcard').classList.remove('more');
    if (status === 0) pollHealth();
    return;
  }
  const hits = data.hits || [], total = data.total_hits ?? hits.length, off = data.offset ?? r.offset, sh = data.stats?.shards, nodes = data.stats?.nodes;
  const asked = !sh ? '' : ` · ${sh.responded}/${sh.total} shards${nodes ? ` on ${plural(nodes.contacted - (nodes.failed?.length || 0), 'node')}` : ''}`;
  $('#sum').innerHTML = `<b>${fmtNum(total)} ${total === 1 ? 'match' : 'matches'}</b> <span class="small">${data.took_ms ?? '?'} ms on the node · ${rtt} ms in all${asked}</span>`;
  put($('#notices'), noticesOf(idx, data));
  if (hits.length) drawGrid(idx);
  else {
    $('#tcard').classList.remove('more');
    box.innerHTML = !idx.document_count && !total ? '<div class="empty"><b>This index has no documents yet</b>What is written to it shows here.</div>'
      : total && off ? `<div class="empty"><b>No more results</b>This page starts past the last of ${fmtNum(total)} matches.</div>`
        : '<div class="empty"><b>No matches</b>Nothing in this index matches the query.</div>';
  }
  const end = off + hits.length, more = end < total, deep = more && off + 2 * r.limit > DEEPEST;
  $('#pager').innerHTML = `<span class="num">${hits.length ? `${fmtNum(off + 1)}–${fmtNum(end)} of ${fmtNum(total)}` : ''}${deep ? ` <span class="small">The node pages through the first ${fmtNum(DEEPEST)}. Narrow the query, or sort the other way, to see the rest.</span>` : ''}</span>
    <button class="btn" data-act="page" data-d="-1" ${off <= 0 ? 'disabled' : ''}>Previous</button><button class="btn" data-act="page" data-d="1" ${!more || deep ? 'disabled' : ''}>Next</button>`;
}

// ---------- the table: as many columns as fit, the most telling first
const textOf = v => (v == null ? '' : typeof v === 'string' ? (ISO.test(v) ? fmtDate(v) : v) : isNum(v) ? fmtNum(v) : Array.isArray(v) ? v.slice(0, 3).map(x => (typeof x === 'object' ? toJson(x) : String(x))).join('   ') : typeof v === 'object' ? toJson(v) : String(v));
function keyField(idx, h) {
  const ids = S.configs[idx.name]?.id_fields || [];
  return ids.find(n => h[n] != null) || (h.id != null ? 'id' : (idx.fields || []).find(f => f.shadow && h[f.name] != null)?.name);
}
// A document's id: the values of its key fields, joined as the node joins them.
function keyOf(idx, h) {
  const ids = S.configs[idx.name]?.id_fields || [];
  if (h.id != null) return String(h.id);
  if (ids.length && ids.every(n => h[n] != null)) return ids.map(n => h[n]).join('|');
  const f = keyField(idx, h);
  return f && ids.length < 2 ? String(h[f]) : '';
}
function rankFields(idx, hits) {
  const present = new Set(hits.flatMap(Object.keys)), first = [];
  const key = keyField(idx, hits[0]);
  if (key) first.push(key);
  const fields = (idx.fields || []).filter(f => present.has(f.name) && !first.includes(f.name));
  for (const t of ['title', 'name', 'heading', 'headline', 'label', 'subject']) {
    const f = fields.find(x => x.name.toLowerCase() === t);
    if (f) { first.push(f.name); break; }
  }
  // A column that is short, filled and varies tells more than a long, empty or constant one.
  const rest = fields.map((f, i) => {
    if (first.includes(f.name) || f.type === 'json' || f.type === 'bytes') return null;
    const vals = hits.map(h => textOf(h[f.name])).filter(Boolean);
    if (!vals.length || vals.reduce((s, v) => s + v.length, 0) / vals.length > 48) return null;
    const digest = vals.every(v => /^[0-9a-f]{16,}$/i.test(v));
    return { name: f.name, i, score: (vals.length / hits.length) * (new Set(vals).size > 1 || hits.length < 3 ? 1 : 0.35) * (digest ? 0.1 : 1) };
  }).filter(Boolean).sort((a, b) => b.score - a.score || a.i - b.i);
  const out = [...first, ...rest.map(x => x.name)];
  return out.length ? out : [...present].filter(k => !k.startsWith('_')).slice(0, 6);
}
function widthOf(name, hits, f, sorted, key) {
  const lens = hits.map(h => textOf(h[name]).length).sort((a, b) => a - b), longest = lens[lens.length - 1];
  const head = name.length * 7.3 + 18 + (sorted ? 14 : 0), px = n => n * (key ? 7.6 : 6.9) + 18;
  const lists = hits.some(h => Array.isArray(h[name])) ? 24 : 0;
  // A key, a number or a date cut short is another one, so those get their whole width.
  const whole = key || (f && (NUMERIC.has(f.type) || f.type === 'date'));
  const min = Math.min(Math.max(head, Math.min(px(whole ? longest : lens[Math.floor(lens.length * 0.8)]) + lists, whole ? 190 : 150)), 230);
  return { name, min, want: Math.max(min, Math.min(px(longest) + lists, 440)) };
}
function planGrid(idx, hits, avail) {
  const fm = fieldMap(idx), sorted = S.route.sort.split(':')[0], chosen = store.get(`cols:${idx.name}`);
  const known = n => fm.has(n) || hits.some(h => n in h);
  const size = n => widthOf(n, hits, fm.get(n), n === sorted, n === keyField(idx, hits[0]));
  const extra = [];
  if (S.route.re) extra.push({ name: '_grep', min: Math.min(300, avail * 0.5), want: 900 });
  const scores = hits.map(h => h._score).filter(s => s != null);
  if (!S.route.sort && scores.length && Math.max(...scores) - Math.min(...scores) > 1e-6) extra.push({ name: '_score', min: 62, want: 62 });
  let left = avail - extra.reduce((s, c) => s + c.min, 0), cols;
  if (chosen?.some(known)) {
    cols = chosen.filter(known).map(size);
    if (sorted && known(sorted) && !cols.some(c => c.name === sorted)) cols.push(size(sorted));
  } else {
    const ranked = S.ranked[idx.name] ||= rankFields(idx, hits);
    const taken = new Set();
    // The field the results are ordered by is always shown, then the rest while there is room.
    for (const n of [...new Set([ranked[0], ...(sorted && known(sorted) ? [sorted] : []), ...ranked])]) {
      const c = size(n);
      if (taken.size >= 2 && (c.min > left || taken.size >= 14)) continue;
      taken.add(n); left -= c.min;
    }
    const at = n => (n === ranked[0] ? -2 : n === ranked[1] ? -1 : (idx.fields || []).findIndex(f => f.name === n));
    cols = [...taken].sort((a, b) => at(a) - at(b)).map(size);
  }
  cols.push(...extra);
  const min = cols.reduce((s, c) => s + c.min, 0), room = cols.reduce((s, c) => s + c.want - c.min, 0);
  const grow = Math.max(0, Math.min(avail - min, room)), rest = Math.max(0, avail - min - grow);
  cols.forEach(c => { c.w = c.min + (room ? ((c.want - c.min) / room) * grow : 0); c.w += (c.w / (min + grow)) * rest; });
  return { cols, width: Math.max(avail, min) };
}
function drawGrid(idx) {
  const box = $('#gbox'), hits = S.res?.data?.hits || [];
  if (!box || !hits.length || S.res.index !== idx.name) return;
  const { cols, width } = planGrid(idx, hits, box.clientWidth), fm = fieldMap(idx), [sf, so] = S.route.sort.split(':');
  const top = box.scrollTop, left = box.scrollLeft, focused = document.activeElement?.closest?.('#grid tbody tr')?.dataset.i;
  const head = c => {
    if (c.name === '_grep') return '<th scope="col">match</th>';
    if (c.name === '_score') return '<th scope="col" class="r">score</th>';
    const f = fm.get(c.name), key = keyField(idx, hits[0]) === c.name, on = sf === c.name;
    const under = `<small>${esc(f?.type || 'not in the schema')}${key ? ' · key' : ''}</small>`, tip = esc([f?.type, f?.description].filter(Boolean).join('\n'));
    return `<th scope="col" class="${f && NUMERIC.has(f.type) ? 'r' : ''}" title="${tip}" ${on ? `aria-sort="${so === 'asc' ? 'ascending' : 'descending'}"` : ''}>${f?.sortable ? `<button class="th-btn" data-act="sort" data-f="${esc(c.name)}">${esc(c.name)}${on ? ` <i>${so === 'asc' ? '↑' : '↓'}</i>` : ''}</button>` : esc(c.name)}${under}</th>`;
  };
  box.innerHTML = `<table id="grid"><colgroup>${cols.map(() => '<col>').join('')}</colgroup><thead><tr>${cols.map(head).join('')}</tr></thead>
    <tbody>${hits.map((h, i) => `<tr data-act="open" data-i="${i}" tabindex="${i === Math.max(0, S.sel) ? 0 : -1}" class="${i === S.sel ? 'cur' : ''}" aria-selected="${i === S.sel}">${cols.map((c, j) => cellHtml(c.name, h, fm.get(c.name), j === 0)).join('')}</tr>`).join('')}</tbody></table>`;
  $('#grid').style.width = `${width}px`;
  box.querySelectorAll('col').forEach((el, i) => { el.style.width = `${cols[i].w}px`; });
  box.scrollTop = top; box.scrollLeft = left;
  if (focused != null) rowAt(+focused)?.focus({ preventScroll: true });
  edge();
}
const rowAt = i => $(`#grid tbody tr[data-i="${i}"]`);
// More columns than fit are the reader's own choice; the fade says there is something to the right.
function edge() { const b = $('#gbox'); if (b) $('#tcard').classList.toggle('more', b.scrollWidth - b.clientWidth - b.scrollLeft > 2); }
let gridWidth = 0;
const gridWatch = new ResizeObserver(() => {
  const w = $('#gbox')?.clientWidth || 0;
  if (!w || Math.abs(w - gridWidth) < 2) return;
  gridWidth = w;
  requestAnimationFrame(() => { const idx = current(); if (idx && S.route.tab === 'browse') drawGrid(idx); });
});
// A matched line, its matches marked. The node gives byte ranges.
function markLine(l) {
  const bytes = new TextEncoder().encode(l.text), dec = new TextDecoder();
  let at = 0, out = '';
  for (const [a, b] of l.ranges || []) { if (a < at) continue; out += `${esc(dec.decode(bytes.slice(at, a)))}<mark>${esc(dec.decode(bytes.slice(a, b)))}</mark>`; at = b; }
  return out + esc(dec.decode(bytes.slice(at)));
}
function cellHtml(name, h, f, first) {
  if (name === '_score') return `<td class="r k faint">${h._score != null ? Number(h._score).toFixed(3) : ''}</td>`;
  if (name === '_grep') { const l = h._grep?.lines?.[0]; return `<td class="k">${l ? `<span class="faint">${fmtNum(l.line)}</span> ${markLine({ ...l, text: l.text })}` : ''}</td>`; }
  const v = h[name], num = f && NUMERIC.has(f.type), cls = `${first ? 'k' : ''} ${num ? 'r' : ''}`;
  if (v == null || v === '') return `<td class="${cls}"><span class="nil">—</span></td>`;
  if (Array.isArray(v)) return `<td class="${cls}" title="${esc(v.slice(0, 40).map(x => (typeof x === 'object' ? toJson(x) : x)).join(', '))}">${v.slice(0, 3).map(x => `<span class="chip">${esc(typeof x === 'object' ? toJson(x) : x)}</span>`).join('')}${v.length > 3 ? `<span class="small">+${v.length - 3}</span>` : ''}</td>`;
  const s = textOf(v);
  return `<td class="${cls}" title="${esc(s.length > 24 ? s.slice(0, 600) : typeof v === 'string' && s !== v ? v : '')}">${esc(s.length > 300 ? `${s.slice(0, 300)}…` : s)}</td>`;
}

// ---------- query input: field completion and recent queries
function remember(index, q) {
  const k = `recent:${index}`, list = store.get(k, []).filter(x => x !== q);
  store.set(k, [q, ...list].slice(0, 15));
}
function bindQuery(idx) {
  const input = $('#q'), box = $('#suggest');
  let items = [], active = -1, moved = false;
  const close = () => { box.classList.add('hidden'); items = []; active = -1; moved = false; };
  const tokenAt = () => {
    const pos = input.selectionStart ?? input.value.length, m = /[A-Za-z_][\w.-]*$/.exec(input.value.slice(0, pos));
    if (!m || /["\w:]$/.test(input.value.slice(0, m.index)) || (input.value.slice(0, m.index).match(/"/g) || []).length % 2) return null;
    return { text: m[0], start: m.index, end: pos };
  };
  const mark = () => box.querySelectorAll('.sg').forEach((el, i) => el.classList.toggle('on', i === active));
  const show = () => {
    const v = input.value;
    if (!v.trim()) {
      items = store.get(`recent:${idx.name}`, []).map(q => ({ q }));
      box.innerHTML = `<div class="hd">Recent</div>${items.map((it, i) => `<div class="sg recent" data-i="${i}"><span class="f">${esc(it.q)}</span></div>`).join('')}`;
    } else {
      const t = tokenAt();
      if (!t || ['AND', 'OR', 'NOT', 'TO', 'IN'].includes(t.text)) return close();
      const lt = t.text.toLowerCase(), starts = f => f.name.toLowerCase().startsWith(lt);
      const fs = (idx.fields || []).filter(f => f.searchable !== false && f.name !== t.text && f.name.toLowerCase().includes(lt))
        .sort((a, b) => starts(b) - starts(a) || a.name.localeCompare(b.name)).slice(0, 8);
      items = fs.map(f => ({ f, t }));
      box.innerHTML = `<div class="hd">Fields</div>${fs.map((f, i) => `<div class="sg" data-i="${i}"><span class="f">${esc(f.name)}</span><span class="t">${esc(f.type)}</span><span class="d">${esc(f.description || '')}</span></div>`).join('')}`;
    }
    active = items.length && v.trim() ? 0 : -1; moved = false;
    mark();
    box.classList.toggle('hidden', !items.length);
  };
  const submit = () => { delete input.dataset.typed; go({ q: input.value.trim(), offset: 0 }, { again: true }); };
  const accept = i => {
    const it = items[i];
    if (!it) return;
    if (it.q != null) { input.value = it.q; close(); submit(); return; }
    const v = input.value, ins = `${it.f.name}:`, p = it.t.start + ins.length;
    input.value = v.slice(0, it.t.start) + ins + v.slice(it.t.end); input.dataset.typed = '1';
    input.setSelectionRange(p, p); close(); input.focus();
  };
  input.addEventListener('input', () => { input.dataset.typed = '1'; show(); });
  input.addEventListener('focus', () => { if (!input.value.trim()) show(); });
  input.addEventListener('blur', () => setTimeout(close, 120));
  input.addEventListener('keydown', e => {
    const open = !box.classList.contains('hidden') && items.length;
    if (open && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) { e.preventDefault(); active = (active + (e.key === 'ArrowDown' ? 1 : items.length - (active < 0 ? 0 : 1))) % items.length; moved = true; mark(); }
    else if (open && active >= 0 && (e.key === 'Tab' ? !e.shiftKey : e.key === 'Enter' && moved)) { e.preventDefault(); accept(active); }
    else if (e.key === 'Escape') { e.stopPropagation(); if (open) close(); else input.blur(); }
  });
  box.addEventListener('mousedown', e => { const el = e.target.closest('.sg'); if (el) { e.preventDefault(); accept(+el.dataset.i); } });
  $('#qform').addEventListener('submit', e => { e.preventDefault(); close(); submit(); });
  $('#sort-f').addEventListener('change', e => go({ sort: e.target.value ? `${e.target.value}:desc` : '', offset: 0 }));
  $('#sort-d').addEventListener('click', () => { const [f, o] = S.route.sort.split(':'); go({ sort: `${f}:${o === 'asc' ? 'desc' : 'asc'}`, offset: 0 }); });
  $('#limit').addEventListener('change', e => go({ limit: +e.target.value, offset: 0 }));
  $('#reform').addEventListener('submit', e => { e.preventDefault(); go({ re: $('#re').value, rf: $('#re-f').value, rc: $('#re-c').checked, offset: 0 }, { again: true }); });
}

// ---------- regular expressions, on the fields that have a trigram column
function grepFields(idx) {
  const out = (idx?.fields || []).filter(f => f.tokenizer === 'trigram' && !f.ghost?.fn && !f.ghost?.when).map(f => f.ghost?.source || f.name);
  // The long text first: that is where a pattern finds what words do not.
  const fm = fieldMap(idx), long = n => fm.get(n)?.type === 'text';
  return [...new Set(out)].sort((a, b) => long(b) - long(a));
}
function showRegex(open) { $('#reform')?.classList.toggle('hidden', !open); $('#btn-regex')?.setAttribute('aria-expanded', String(open)); }

// ---------- filters: the values that repeat, and the ranges, among what the query matches
const filtersOpen = () => $('#btn-filters')?.getAttribute('aria-expanded') === 'true';
function showFilters(open) {
  $('#btn-filters').setAttribute('aria-expanded', String(open));
  $('#filters').classList.toggle('hidden', !open);
}
async function loadFacets(idx) {
  const known = S.facets[idx.name], seq = ++S.facetSeq, usable = f => f.searchable !== false && !f.shadow && !f.ghost && f.name !== 'id';
  // Which fields are worth listing is found once, by counting them all: those of few values.
  const countable = known?.values || (idx.fields || []).filter(f => usable(f) && (f.type === 'string' || f.type === 'boolean' || f.type === 'bool' || (f.type === 'text' && /^raw/.test(f.tokenizer || ''))))
    .sort((a, b) => !!b.fast - !!a.fast).slice(0, 16).map(f => f.name);
  const ranged = known?.ranges || (idx.fields || []).filter(f => usable(f) && f.sortable && (NUMERIC.has(f.type) || f.type === 'date')).slice(0, 8).map(f => f.name);
  const el = $('#filters');
  if (!countable.length && !ranged.length) { put(el, '<p class="small">No field of this index holds a value to filter by.</p>'); return; }
  const { sort, limit, offset, ...body } = requestBody(S.route);
  const r = await api('POST', `/api/${enc(idx.name)}/search`, { ...body, limit: 0, metrics: { ...(countable.length && { values: countable, top: 6 }), ...(ranged.length && { min: ranged, max: ranged }) } });
  if (seq !== S.facetSeq || !$('#filters')) return;
  if (!r.ok) { put(el, `<p class="small">${esc(errorOf(r))}</p>`); return; }
  const m = r.data.metrics || {}, fm = fieldMap(idx), on = new Set(filterClauses(idx));
  let values = countable;
  if (!known) {
    values = countable.filter(n => {
      const c = m.values?.[n]?.counts || [], sum = c.reduce((s, x) => s + x.count, 0);
      return c.length > 1 && c[0].count > 1 && sum >= 0.25 * (sum + (m.values[n].other || 0));
    }).slice(0, 6);
    if (r.data.total_hits >= 50) S.facets[idx.name] = { values, ranges: ranged.filter(n => String(m.min?.[n]) !== String(m.max?.[n])).slice(0, 6) };
  }
  const rangeOn = n => [...on].map(c => /^([^:]+):\[(\S+) TO (\S+)\]$/.exec(c)).find(x => x?.[1] === n);
  const show = (f, v) => (v == null ? '' : f.type === 'date' ? String(v).slice(0, 10) : String(v));
  const lists = values.filter(n => m.values?.[n]?.counts?.length).map(n => {
    const { counts, other } = m.values[n], top = counts[0].count, f = fm.get(n);
    return `<div><h2>${esc(n)}</h2>${counts.map(c => { const cl = clauseOf(f, c.value), sel = on.delete(cl); return `<button class="fv-btn ${sel ? 'on' : ''}" aria-pressed="${sel}" data-act="facet" data-c="${esc(cl)}" title="${esc(c.value)}"><span><span class="nm">${esc(c.value)}</span><span class="num">${fmtNum(c.count)}</span></span><span class="track"><span data-w="${(c.count / top) * 100}"></span></span></button>`; }).join('')}
      ${other ? `<div class="small">${fmtNum(other)} in other values</div>` : ''}</div>`;
  }).join('');
  // A range in use stays when nothing matches it, or there would be no way to take it off here.
  const forms = (S.facets[idx.name]?.ranges || ranged).map(n => {
    const f = fm.get(n), cur = rangeOn(n), val = x => (cur && cur[x] !== '*' ? cur[x].replace(/T.*/, '') : '');
    if (!cur && m.min?.[n] == null) return '';
    if (cur) on.delete(cur[0]);
    return `<form data-range="${esc(n)}"><h2>${esc(n)}</h2><div class="rng"><input class="field" aria-label="${esc(n)} from" placeholder="${esc(show(f, m.min?.[n]))}" value="${esc(val(2))}"><input class="field" aria-label="${esc(n)} to" placeholder="${esc(show(f, m.max?.[n]))}" value="${esc(val(3))}"></div></form>`;
  }).join('');
  // The filters in the query that neither lists: a value past the first few, an excluded one.
  const rest = [...on].map(c => `<button class="fv-btn on" aria-pressed="true" data-act="facet" data-c="${esc(c)}" title="Remove ${esc(c)}"><span><span class="nm">${esc(c)}</span><span aria-hidden="true">✕</span></span></button>`).join('');
  put(el, (rest && `<div><h2>Also applied</h2>${rest}</div>`) + lists + forms || '<p class="small">Nothing to filter these matches by.</p>');
}
function applyRange(form) {
  const name = form.dataset.range, f = fieldMap(current()).get(name), [from, to] = [...form.querySelectorAll('input')].map(i => i.value.trim().replace(/,/g, ''));
  const good = v => !v || (f.type === 'date' ? /^\d{4}-\d{2}-\d{2}(T\S+)?$/.test(v) : /^-?\d+(\.\d+)?$/.test(v));
  if (!good(from) || !good(to)) { toast(f.type === 'date' ? 'Write a date as 2024-03-05' : 'Write a number'); return; }
  // A bare date is its midnight, which would leave the last day out.
  const end = f.type === 'date' && /^\d{4}-\d{2}-\d{2}$/.test(to) ? `${to}T23:59:59Z` : to;
  const q = S.route.q.trim(), had = (andClauses(q) || []).some(c => c.startsWith(`${name}:[`));
  const rest = had ? withoutClauses(q, c => c.startsWith(`${name}:[`)) : q;
  const next = from || to ? withClause(rest, `${name}:[${from || '*'} TO ${end || '*'}]`) : rest;
  if (next !== q) go({ q: next, offset: 0 });
}

// ---------- columns
function openCols() {
  if (closePop() === 'cols') return;
  const idx = current(), hits = S.res?.data?.hits || [], fm = fieldMap(idx);
  const cur = [...document.querySelectorAll('#grid thead th')].length ? planGrid(idx, hits, $('#gbox').clientWidth).cols.map(c => c.name).filter(n => !n.startsWith('_')) : [];
  const present = new Set(hits.flatMap(Object.keys));
  const names = [...(idx.fields || []).map(f => f.name).filter(n => present.has(n)), ...[...present].filter(k => !k.startsWith('_') && k !== 'shard_id' && !fm.has(k))];
  if (!names.length) { toast('There are no rows to choose columns for'); return; }
  const pop = document.createElement('div');
  pop.className = 'pop'; pop.id = 'pop'; pop.dataset.kind = 'cols';
  pop.innerHTML = `<div class="ph">Columns <button class="link-btn" data-act="cols-reset">Reset</button></div>
    <div class="pl">${names.map(n => `<label><input type="checkbox" value="${esc(n)}" ${cur.includes(n) ? 'checked' : ''}>${esc(n)}<span class="t">${esc(fm.get(n)?.type || '')}</span></label>`).join('')}</div>`;
  $('.meta').appendChild(pop);
  // A table with no columns shows nothing, so the last one left cannot be taken away.
  const guard = () => { const on = pop.querySelectorAll('input:checked'); pop.querySelectorAll('input').forEach(i => { i.disabled = on.length === 1 && i.checked; }); };
  guard();
  pop.addEventListener('change', () => {
    const chosen = [...pop.querySelectorAll('input:checked')].map(i => i.value), was = store.get(`cols:${idx.name}`) || cur;
    store.set(`cols:${idx.name}`, [...was.filter(c => chosen.includes(c)), ...chosen.filter(c => !was.includes(c))]);
    guard(); drawGrid(idx);
  });
  $('input', pop).focus();
}
function closePop() { const p = $('#pop'), kind = p?.dataset.kind; p?.remove(); return kind; }

// ======================================================================= the record, beside the table
function select(i, { quiet = true } = {}) {
  const idx = current(), hits = S.res?.data?.hits || [];
  if (!hits[i]) return;
  const open = !!S.rec, key = keyOf(idx, hits[i]);
  S.sel = i; S.rec = { hit: hits[i], i };
  markRow(i); renderRecord(idx);
  const h = hashOf({ ...S.route, rec: key });
  // Opening is a step to go back from; moving to the next record is not.
  if (h !== location.hash) history[open || quiet === true ? 'replaceState' : 'pushState'](null, '', h);
  S.route.rec = key;
}
function markRow(i) {
  document.querySelectorAll('#grid tbody tr').forEach((tr, j) => { tr.classList.toggle('cur', j === i); tr.setAttribute('aria-selected', String(j === i)); tr.tabIndex = j === Math.max(0, i) ? 0 : -1; });
  const box = $('#gbox'), tr = rowAt(i);
  if (!tr) return;
  // Not scrollIntoView: the header is fixed over the first rows.
  const head = 40, y = tr.offsetTop;
  if (y - box.scrollTop < head) box.scrollTop = y - head; else if (y + tr.offsetHeight > box.scrollTop + box.clientHeight) box.scrollTop = y + tr.offsetHeight - box.clientHeight;
}
function closeRecord() {
  if (!S.rec) return;
  const i = S.sel;
  S.rec = null; S.sel = -1; markRow(-1); renderRecord(current());
  history.replaceState(null, '', hashOf({ ...S.route, rec: '' })); S.route.rec = '';
  (rowAt(i) || $('#q'))?.focus({ preventScroll: true });
}
// Follow the address: a link to a record, or going back to one.
async function syncRecord(idx) {
  const want = S.route.rec;
  if (!want) { if (S.rec) { S.rec = null; S.sel = -1; markRow(-1); renderRecord(idx); } return; }
  const hits = S.res?.data?.hits || [];
  if (S.rec && keyOf(idx, S.rec.hit) === want) return;
  const i = hits.findIndex(h => keyOf(idx, h) === want);
  if (i >= 0) { S.sel = i; S.rec = { hit: hits[i], i }; markRow(i); renderRecord(idx); return; }
  const r = await api('POST', `/api/${enc(idx.name)}/search`, { query: clauseOf({ name: 'id' }, want), limit: 1 });
  if (S.route.rec !== want || !shown(idx) || S.route.tab !== 'browse') return;
  const hit = r.ok && r.data.hits?.[0];
  if (hit) { S.sel = -1; S.rec = { hit, i: -1 }; markRow(-1); renderRecord(idx); } else toast(`No record ${want} in this index`);
}
function renderRecord(idx) {
  const el = $('#record');
  if (!el) return;
  el.classList.toggle('hidden', !S.rec);
  $('#work').classList.toggle('has-record', !!S.rec);
  if (!S.rec) { el.innerHTML = ''; return; }
  const { hit: h, i } = S.rec, hits = S.res?.data?.hits || [], off = S.res?.data?.offset ?? 0, total = S.res?.data?.total_hits ?? hits.length;
  const key = keyOf(idx, h), fm = fieldMap(idx), tab = S.recTab, cut = h._truncated_arrays || {};
  const row = (k, v, meta) => {
    const f = fm.get(k), filt = !meta && canFilter(f, v);
    let val;
    if (v == null || v === '') val = '<span class="nil">no value</span>';
    else if (Array.isArray(v)) {
      val = v.slice(0, 200).map((x, j) => (x && typeof x === 'object' ? `<pre class="json">${jsonHtml(x)}</pre>`
        : canFilter(f, x) ? `<button class="chip" data-act="filter-el" data-f="${esc(k)}" data-j="${j}" title="Filter on this value">${esc(x)}</button>` : `<span class="chip">${esc(x)}</span>`)).join('')
        + (v.length > 200 ? `<span class="small"> +${fmtNum(v.length - 200)} more</span>` : '')
        + (cut[k] ? `<div class="small">${fmtNum(v.length)} of ${fmtNum(cut[k])} values</div>` : '');
    } else if (typeof v === 'object') val = `<pre class="json">${jsonHtml(v)}</pre>`;
    else if (typeof v === 'string' && /^https?:\/\/\S+$/.test(v)) val = `<a href="${esc(v)}" target="_blank" rel="noopener noreferrer">${esc(v)}</a>`;
    else if (typeof v === 'string' && v.length > 420) val = `<div class="clamp">${esc(v)}</div><button class="link-btn" data-act="unclamp">Show all ${fmtNum(v.length)} characters</button>`;
    else val = esc(isNum(v) ? fmtNum(v) : v);
    const mono = f && (NUMERIC.has(f.type) || /^raw/.test(f.tokenizer || ''));
    return `<div class="fr"><div class="fn" title="${esc([f?.type, f?.description].filter(Boolean).join('\n'))}">${esc(k)}</div><div class="fv ${mono ? 'k' : ''}">${val}</div>
      ${meta ? '' : `<div class="acts">${filt ? `<button data-act="filter" data-f="${esc(k)}">Filter</button><button data-act="exclude" data-f="${esc(k)}">Exclude</button>` : ''}<button data-act="copy-val" data-f="${esc(k)}">Copy</button></div>`}</div>`;
  };
  const inSchema = (idx.fields || []).map(f => f.name).filter(n => n in h), others = Object.keys(h).filter(k => !fm.has(k));
  const extra = others.filter(k => !k.startsWith('_') && k !== 'shard_id'), meta = others.filter(k => (k.startsWith('_') && k !== '_grep') || k === 'shard_id');
  const g = h._grep, scroll = el._key === key ? $('.rb', el)?.scrollTop || 0 : 0;
  el._key = key;
  el.innerHTML = `<div class="rh"><span class="id" title="${esc(key)}">${esc(key || 'Record')}</span><span class="pos">${i >= 0 ? `${fmtNum(off + i + 1)} of ${fmtNum(total)}` : 'not on this page'}</span>
      <button class="icon-btn" data-act="prev" title="Previous (k)" aria-label="Previous record" ${i <= 0 ? 'disabled' : ''}>${ICON.up}</button>
      <button class="icon-btn" data-act="next" title="Next (j)" aria-label="Next record" ${i < 0 || i >= hits.length - 1 ? 'disabled' : ''}>${ICON.down}</button>
      ${key ? `<button class="icon-btn" data-act="permalink" title="Copy a link to this record" aria-label="Copy a link to this record">${ICON.link}</button>` : ''}
      <button class="icon-btn" data-act="copy-doc" title="Copy the record as JSON" aria-label="Copy the record as JSON">${ICON.copy}</button>
      <button class="icon-btn" data-act="close" title="Close (Esc)" aria-label="Close the record">${ICON.x}</button></div>
    <nav class="tabs rt" aria-label="Record views"><a href="#" data-act="rtab" data-t="fields" class="${tab === 'fields' ? 'on' : ''}">Fields</a><a href="#" data-act="rtab" data-t="json" class="${tab === 'json' ? 'on' : ''}">JSON</a></nav>
    <div class="rb" tabindex="-1">${tab === 'json' ? `<pre class="json">${jsonHtml(h)}</pre>`
      : (g ? `<div class="fr"><div class="fn">regex in ${esc(g.field)}</div><div class="fv lines">${g.lines.map(l => `<div><span>${fmtNum(l.line)}</span>${markLine(l)}</div>`).join('')}${g.lines_total ? `<div class="small">${fmtNum(g.lines.length)} of ${fmtNum(g.lines_total)} lines</div>` : ''}</div></div>` : '')
      + inSchema.map(k => row(k, h[k])).join('') + (extra.length ? `<div class="fsec">Not in the schema</div>${extra.map(k => row(k, h[k])).join('')}` : '')
      + (meta.length ? `<div class="fsec">About the match</div>${meta.map(k => row(k, h[k], true)).join('')}` : '')}</div>`;
  $('.rb', el).scrollTop = scroll;
}

// ======================================================================= schema
async function renderSchema(idx) {
  const cfg = (await ensureConfig(idx)) || {};
  if (!shown(idx) || !$('#sbox')) return;
  const fields = cfg.fields?.length ? cfg.fields : idx.fields || [], names = list => list.map(f => `<code>${esc(f)}</code>`).join(' ');
  const declared = cfg.default_fields || idx.default_fields || [], searched = fields.filter(f => f.default_search).map(f => f.name);
  const rangeable = fields.filter(f => f.sortable && (NUMERIC.has(f.type) || f.type === 'date')).map(f => f.name);
  put($('#skeys'), `${cfg.id_fields?.length ? `<span>Key ${names(cfg.id_fields)}</span>` : ''}
    <span>${declared.length ? `Default fields ${names(declared)}` : searched.length ? `Bare words search ${names(searched)} <span class="faint">(no default fields declared)</span>` : 'Bare words search no field'}</span>
    <span class="faint">${fields.filter(f => f.sortable).length} sortable · ${fields.filter(f => f.searchable === false).length} not searchable</span>`);
  const draw = () => {
    const q = $('#sfilter').value.toLowerCase(), rg = S.ranges[idx.name];
    const rows = fields.filter(f => !q || [f.name, f.description, f.type, f.tokenizer].some(x => (x || '').toLowerCase().includes(q)));
    $('#scount').textContent = q ? `${rows.length} of ${fields.length} fields` : plural(fields.length, 'field');
    const range = f => {
      if (!rangeable.includes(f.name) || !rg) return '';
      const show = v => esc(f.type === 'date' ? fmtDate(v) : fmtNum(v)), lo = rg.min?.[f.name];
      return lo == null ? '<span class="nil">no values</span>' : `${show(lo)} → ${show(rg.max[f.name])}`;
    };
    put($('#sbox'), `<table class="schema"><thead><tr><th>Field</th><th>Type</th><th>Analyzer</th><th>Capabilities</th>${rangeable.length ? '<th>Range</th>' : ''}<th>Description</th></tr></thead><tbody>${rows.map(f => `<tr>
      <td class="k nw">${f.searchable === false ? esc(f.name) : `<a href="#" data-act="use-field" data-f="${esc(f.name)}" title="Search on this field">${esc(f.name)}</a>`}</td>
      <td class="k nw">${esc(f.type)}</td><td class="k nw">${esc(f.tokenizer || '—')}</td>
      <td>${f.searchable === false ? '<span class="flag">not searchable</span>' : ''}${f.sortable ? '<span class="flag">sortable</span>' : ''}${f.default_search ? '<span class="flag acc">default</span>' : ''}${f.shadow ? '<span class="flag acc">key</span>' : ''}${f.ghost ? `<span class="flag">from ${esc(f.ghost.source)}</span>` : ''}</td>
      ${rangeable.length ? `<td class="k nw">${range(f)}</td>` : ''}<td class="d">${esc(f.description || '')}</td></tr>`).join('') || '<tr><td colspan="6" class="empty">No field matches.</td></tr>'}</tbody></table>`);
  };
  $('#sfilter').addEventListener('input', draw);
  draw();
  if (rangeable.length && !S.ranges[idx.name] && idx.document_count) {
    const r = await api('POST', `/api/${enc(idx.name)}/search`, { query: '*', limit: 0, metrics: { min: rangeable, max: rangeable } });
    S.ranges[idx.name] = r.ok ? r.data.metrics || {} : {};
    if (shown(idx) && $('#sbox')) draw();
  }
}

// ======================================================================= the node
const PERIODS = [[0, 'None'], [10, '10s'], [30, '30s'], [60, '60s']];
const node = {
  on: false, busy: false, at: 0, tried: 0, failed: false, sizesAt: 0, sizesMs: 0, mem: null, wk: null, seq: 0,
  get every() { const v = store.get('refresh', 10); return PERIODS.some(p => p[0] === v) ? v : 10; },
  leave() { this.on = false; this.seq++; this.busy = false; },
  show() {
    document.title = 'Node · CameoDB Studio';
    if (S.rendered === 'node' && this.on) return;
    this.leave();
    S.rendered = 'node'; this.on = true; this.at = 0; this.sizesAt = 0; this.mem = this.wk = null;
    const key = auth.key ? ' \\\n  --header "Authorization: Bearer $CAMEODB_API_KEY"' : '', head = auth.key ? ' -H "Authorization: Bearer $CAMEODB_API_KEY"' : '';
    const code = (label, text) => `<div><div class="small">${label}</div><div class="code"><code>${esc(text.replace(/ \\\n +/g, ' '))}</code><button class="btn" data-act="copy-text" data-text="${esc(text)}">Copy</button></div></div>`;
    $('#main').innerHTML = `<div class="page"><header class="nh"><h1 id="n-name"></h1><span class="small mono id" id="n-id"></span><span class="small num" id="n-age" role="status"></span>
        <div class="split-btn" id="n-refresh"><button class="btn" data-act="refresh" title="Refresh now"></button><button class="btn arrow" data-act="periods" aria-label="How often to refresh" aria-haspopup="menu" aria-expanded="false">${ICON.down}</button></div></header>
      <div id="n-alert"></div><div class="cards" id="n-cards"><div class="empty grow">Loading…</div></div>
      <div class="nrow"><section class="card tpanel fill"><h2><span>Storage <span class="small" id="n-of"></span></span><span class="small key" id="n-key"></span></h2><div class="tbox"><table><thead><tr><th>Index</th><th class="r">Documents</th><th class="r">Data</th><th class="r">Index</th><th class="r">Total</th><th class="r">Per document</th><th class="r">Warm shards</th><th>Size, to scale</th></tr></thead><tbody id="n-rows"></tbody><tfoot id="n-sum"></tfoot></table></div></section>
        <div class="nside" id="n-side"></div></div>
      <section class="card connect">${code('Connect an agent (MCP)', `claude mcp add --transport http cameodb ${NODE}/mcp${key}`)}
        ${code('Search over HTTP', `curl -s ${NODE}/api/${S.indexes[0]?.name || 'INDEX'}/search${head} -H 'Content-Type: application/json' -d '{"query":"*","limit":5}'`)}</section></div>`;
    this.control(); this.refresh();
  },
  control() {
    const b = $('#n-refresh .btn');
    if (!b) return;
    put(b, `<span class="${this.busy ? 'turn' : ''}">${ICON.refresh}</span>${this.every ? PERIODS.find(p => p[0] === this.every)[1] : 'Refresh'}`);
    const age = Math.max(0, Math.round((Date.now() - this.at) / 1000)), el = $('#n-age');
    el.classList.toggle('late', this.failed);
    const text = this.failed ? `No answer${this.at ? ` for ${age} s` : ''}` : this.at ? `Updated ${fmtAge(age)}` : '';
    if (el.textContent !== text) el.textContent = text;
  },
  // Once a second while the page is in view: the age moves, and a refresh starts when one is due.
  tick() {
    if (!this.on || document.hidden) return;
    if (this.every && !this.busy && Date.now() - this.tried >= this.every * 1000) this.refresh(); else this.control();
  },
  async refresh(byHand) {
    if (this.busy) return;
    const seq = ++this.seq;
    this.busy = true; this.tried = Date.now(); this.control();
    // Health on its own, so what it says is running is not this page's own requests.
    const h = await pollHealth();
    let list = null;
    if (h.ok) {
      const slow = this.sizesMs > 500 && !byHand && Date.now() - this.sizesAt < 60000, t0 = performance.now();
      const admin = p => (this[p]?.status === 404 || this[p]?.status === 403 ? this[p] : api('GET', p === 'mem' ? '/_admin/memory' : '/_admin/workers'));
      // A node of many indexes takes long to measure them: then once a minute is enough.
      const sizes = slow ? null : listIndexes(true).then(r => { this.sizesMs = performance.now() - t0; return r; });
      const [mem, wk, l] = await Promise.all([admin('mem'), admin('wk'), sizes]);
      if (seq !== this.seq || !this.on) return;
      this.mem = mem; this.wk = wk; list = l;
      if (mem?.ok) { agents.peek(); studio.peek(); }
      if (l?.ok) this.sizesAt = Date.now();
    }
    if (seq !== this.seq || !this.on) return;
    this.busy = false; this.failed = !h.ok; this.tried = Date.now();
    if (h.ok) { this.at = Date.now(); this.draw(h.data, list); renderSide(); } else if (!this.at) put($('#n-cards'), `<div class="empty grow"><b>The node is not answering</b>${esc(errorOf(h))}</div>`);
    this.control();
  },
  draw(d, list) {
    const kv = rows => `<dl class="kv">${rows.filter(Boolean).map(([k, v, of]) => `<dt>${k}</dt><dd>${v}</dd>${of ? `<div class="meter" aria-hidden="true"><span data-w="${Math.min(100, (of[0] / (of[1] || 1)) * 100)}"></span></div>` : ''}`).join('')}</dl>`;
    const card = (t, body) => `<section class="card"><h2>${t}</h2>${body}</section>`, wait = (n, ms) => `${fmtNum(n ?? 0)} · ${fmtNum(ms ?? 0)} ms`;
    const mem = this.mem?.ok ? this.mem.data : null, wk = this.wk?.ok ? this.wk.data : null, ds = wk?.dispatch || {};
    const why = r => (r?.status === 404 ? 'The admin routes are off on this node.' : r?.status === 403 ? 'Shown to a key with the admin role.' : esc(errorOf(r || {})));
    const serving = wk?.shards ? `${wk.shards.filter(s => s.serving).length} of ${wk.shards.length}` : fmtNum(d.active_shards ?? 0), data = S.indexes.filter(i => i.document_count).length;
    put($('#n-name'), esc(d.node_name || 'Node')); put($('#n-id'), `${esc((d.node_id || '').slice(0, 8))} · ${esc(NODE)}`);
    put($('#n-cards'), card('Health', kv([['Status', `<span class="st-${esc(d.status)}">${esc(d.status)}</span>`],
      ['Cluster', d.cluster_enabled ? `${fmtNum(d.connected_nodes ?? 0)} of ${plural(d.total_nodes ?? 0, 'node')}` : 'single node'], ['Shards serving', serving], ['Indexes', `${fmtNum(S.indexes.length)}, ${fmtNum(data)} with data`]]))
      + card('Load now', kv([['Reads running', `${fmtNum(d.read_pool_in_flight ?? 0)} of ${fmtNum(d.read_pool_capacity ?? 0)}`, [d.read_pool_in_flight || 0, d.read_pool_capacity]],
        ['Searches waiting', wait(d.queue_depth, d.predicted_wait_ms)], ['Writes waiting', wait(d.mailbox_depth, d.mailbox_predicted_wait_ms)]]))
      + card('Memory', mem ? kv([['Resident', fmtBytes((mem.process?.vm_rss_kb || 0) * 1024)], ['Threads', fmtNum(mem.process?.threads ?? 0)],
        mem.indexes && ['Open indexes, all shards', `${fmtNum(mem.indexes.open)} of ${fmtNum(mem.indexes.cap)}`, [mem.indexes.open, mem.indexes.cap]]]) : `<p class="muted">${why(this.mem)}</p>`)
      + card('Refused or lost since start', kv([wk && ['Refused at the door', fmtNum(ds.refused_at_admission ?? 0)], ['Reads given up', fmtNum(d.read_pool_abandoned ?? 0)], wk && ['Jobs dropped', fmtNum(ds.jobs_dropped ?? 0)],
        ['Peer connection failures', fmtNum((d.dial_failures || 0) + (d.ping_failures || 0))]])));
    const hurt = d.damaged_indexes || [], open = $('#n-help') && !$('#n-help').classList.contains('hidden');
    put($('#n-alert'), (d.degraded?.length ? `<div class="notice">The node is slow to answer: ${esc(d.degraded.join(', '))} could not be read in time.</div>` : '')
      + (d.nodes_not_ready?.length ? `<div class="notice">Waiting for ${d.nodes_not_ready.map(n => `node ${esc(n.node_name || n.node_id.slice(0, 8))}: ${esc(n.reason)}`).join('. ')}.</div>` : '') + (hurt.length ? `<section class="alert"><div class="grow">
      <b>${hurt.length === 1 ? `${esc(hurt[0].index)} has a damaged file on ${plural(hurt[0].shards, 'shard')} of this node` : `${hurt.length} indexes have damaged files: ${hurt.map(x => `${esc(x.index)} (${plural(x.shards, 'shard')})`).join(', ')}`}</b>
      <div>Searches answer from the other shards and say what is missing. Writes that belong on a damaged shard are refused. Other indexes are not affected.</div>
      <ul id="n-help" class="${open ? '' : 'hidden'}"><li>Restore it: stop the node, put back the index's whole directory in that shard from one backup taken while the node was stopped, and start it. The node's log names the file.</li>
        <li>Or load it again: save the schema, delete the index with <span class="mono">?delete_schema=true</span>, create it with the saved schema, and load its documents.</li>
        <li>Look for the cause first: a failing disk, a copy taken from a running node, or two processes on one data directory.</li></ul></div>
      ${hurt.length === 1 ? `<a class="btn" href="#/i/${enc(hurt[0].index)}">Show ${esc(hurt[0].index)}</a>` : ''}<button class="btn" data-act="help">What to do</button></section>` : ''));
    if (list) this.drawStorage(list);
    if (this.sizesAt) put($('#n-key'), `${Date.now() - this.sizesAt > 5000 ? `measured ${fmtAge(Math.round((Date.now() - this.sizesAt) / 1000))} ` : ''}<i class="sd"></i>Data<i class="sx"></i>Index`);
    const sh = new Map((mem?.indexes?.per_shard || []).map(p => [p.shard_id, p]));
    const panel = (t, side, head, rows, fill) => `<section class="card tpanel ${fill ? 'fill' : ''}"><h2>${t}<span class="small">${side}</span></h2><div class="tbox"><table><thead><tr>${head.map((x, i) => `<th class="${i ? 'r' : ''}">${x}</th>`).join('')}</tr></thead><tbody>${rows}</tbody></table></div></section>`;
    const tops = [...document.querySelectorAll('#n-side .tbox')].map(b => b.scrollTop);
    put($('#n-side'), wk ? panel('Shards', '', ['Shard', 'State', 'Open indexes'], (wk.shards || []).map(s => `<tr><td class="k" title="${esc(s.shard_id)}">${esc(String(s.shard_id).slice(0, 8))}</td><td class="r">${s.serving ? 'serving' : '<span class="st-red">stopped</span>'}</td><td class="r">${sh.has(s.shard_id) ? `${fmtNum(sh.get(s.shard_id).open)} of ${fmtNum(sh.get(s.shard_id).cap)}` : '—'}</td></tr>`).join(''))
      + panel('Workers', `${fmtNum((wk.workers || []).reduce((s, w) => s + w.jobs_completed, 0))} jobs done`, ['Worker', 'Waiting', 'Running', 'Done'], (wk.workers || []).map(w => `<tr><td class="k">#${esc(w.id)}</td><td class="r">${fmtNum(w.queue_depth)}</td><td class="r">${fmtNum(w.in_flight)} of ${fmtNum(w.in_flight_capacity)}</td><td class="r">${fmtNum(w.jobs_completed)}</td></tr>`).join(''), true) : '');
    document.querySelectorAll('#n-side .tbox').forEach((b, i) => { b.scrollTop = tops[i] || 0; });
    $('#n-side').classList.toggle('hidden', !wk);
  },
  drawStorage(list) {
    if (!list.ok) { put($('#n-rows'), `<tr><td colspan="8">${esc(errorOf(list))}</td></tr>`); return; }
    put($('#n-of'), !S.listed ? '' : S.listed.failed ? `<span class="st-yellow">${plural(S.listed.failed, 'node')} did not answer, so these are not all of it</span>` : `on ${plural(S.listed.nodes, 'node')}`);
    const all = S.indexes.slice().sort((a, b) => (totalOf(b) || 0) - (totalOf(a) || 0) || a.name.localeCompare(b.name)), sum = k => all.reduce((s, i) => s + (i[k] || 0), 0);
    const max = Math.max(1, ...all.map(i => totalOf(i) || 0)), focused = document.activeElement?.closest?.('#n-rows a')?.getAttribute('href');
    put($('#n-rows'), all.map(i => {
      const t = totalOf(i) || 0, n = i.document_count || 0;
      return `<tr><td class="k"><a href="#/i/${enc(i.name)}">${esc(i.name)}</a>${damageOf(i.name) ? '<span class="tag">damaged</span>' : ''}</td><td class="r">${fmtNum(n)}</td><td class="r">${fmtBytes(i.data_size_bytes)}</td><td class="r">${fmtBytes(i.index_size_bytes)}</td><td class="r">${fmtBytes(t)}</td>
        <td class="r">${n ? fmtBytes(t / n) : '—'}</td><td class="r">${i.warm_shards ?? '?'} of ${i.shard_count ?? '?'}</td><td class="sz"><div class="size" data-w="${(t / max) * 100}"><span class="sd" data-w="${t ? ((i.data_size_bytes || 0) / t) * 100 : 0}"></span><span class="sx"></span></div></td></tr>`;
    }).join('') || '<tr><td colspan="8">No indexes yet.</td></tr>');
    put($('#n-sum'), all.length > 1 ? `<tr><td>All ${fmtNum(all.length)} indexes</td><td class="r">${fmtNum(sum('document_count'))}</td><td class="r">${fmtBytes(sum('data_size_bytes'))}</td><td class="r">${fmtBytes(sum('index_size_bytes'))}</td><td class="r">${fmtBytes(sum('data_size_bytes') + sum('index_size_bytes'))}</td><td></td><td></td><td></td></tr>` : '');
    if (focused) [...document.querySelectorAll('#n-rows a')].find(a => a.getAttribute('href') === focused)?.focus({ preventScroll: true });
  },
  menu(open = !$('#n-menu')) {
    $('#n-menu')?.remove();
    const arrow = $('#n-refresh .arrow');
    if (!arrow) return;
    arrow.setAttribute('aria-expanded', String(open));
    if (!open) return;
    const m = document.createElement('div');
    m.className = 'menu'; m.id = 'n-menu'; m.setAttribute('role', 'menu');
    m.innerHTML = PERIODS.map(([v, t]) => `<button role="menuitemradio" aria-checked="${v === this.every}" data-act="period" data-v="${v}"><span>${t}</span><span aria-hidden="true">${v === this.every ? '✓' : ''}</span></button>`).join('');
    $('#n-refresh').appendChild(m);
    $('[aria-checked="true"]', m).focus();
  },
  period(v) { store.set('refresh', v); this.menu(false); $('#n-refresh .arrow').focus(); if (v) this.refresh(true); this.control(); },
};

// ======================================================================= events
const ACTS = {
  open: el => select(+el.dataset.i, { quiet: false }),
  close: closeRecord, prev: () => select(S.sel - 1), next: () => select(S.sel + 1),
  rtab: el => { S.recTab = el.dataset.t; renderRecord(current()); },
  filter: el => addFilter(el.dataset.f, S.rec.hit[el.dataset.f], false),
  exclude: el => addFilter(el.dataset.f, S.rec.hit[el.dataset.f], true),
  'filter-el': el => addFilter(el.dataset.f, S.rec.hit[el.dataset.f][+el.dataset.j], false),
  'copy-val': el => { const v = S.rec.hit[el.dataset.f]; copy(v && typeof v === 'object' ? toJson(v, 2) : String(v ?? ''), `Copied ${el.dataset.f}`); },
  'copy-doc': () => copy(toJson(S.rec.hit, 2), 'Copied the record'),
  permalink: () => { const k = keyOf(current(), S.rec.hit); copy(location.href.split('#')[0] + hashOf({ page: 'index', index: S.route.index, tab: 'browse', q: clauseOf({ name: 'id' }, k), rec: k }), 'Copied a link to the record'); },
  unclamp: el => { el.previousElementSibling.classList.remove('clamp'); el.remove(); },
  sort: el => { const f = el.dataset.f, [cf, co] = S.route.sort.split(':'); go({ sort: `${f}:${cf === f && co !== 'asc' ? 'asc' : 'desc'}`, offset: 0 }); },
  page: el => go({ offset: Math.max(0, S.route.offset + Number(el.dataset.d) * S.route.limit) }),
  filters: () => { const open = !filtersOpen(); store.set('filters', open); showFilters(open); syncIndexPage(current()); if (open) loadFacets(current()); },
  facet: el => { const c = el.dataset.c, q = S.route.q.trim(); go({ q: el.classList.contains('on') ? withoutClauses(q, x => x === c) : withClause(q, c), offset: 0 }); },
  cols: openCols,
  'cols-reset': () => { const idx = current(); store.del(`cols:${idx.name}`); delete S.ranked[idx.name]; closePop(); drawGrid(idx); $('#btn-cols').focus(); },
  regex: () => { const open = $('#reform').classList.contains('hidden'); showRegex(open); if (open) $('#re').focus(); },
  'regex-off': () => { $('#re').value = ''; showRegex(false); if (S.route.re) go({ re: '', offset: 0 }); },
  curl: () => { if (S.req) copy(`curl -s ${NODE}/api/${enc(S.req.index)}/search${auth.key ? ' -H "Authorization: Bearer $CAMEODB_API_KEY"' : ''} -H 'Content-Type: application/json' -d '${toJson(S.req.body).replace(/'/g, "'\\''")}'`, 'Copied the curl command'); },
  'copy-res': () => { if (S.res) copy(toJson(S.res.data, 2), 'Copied the answer'); },
  'copy-text': el => copy(el.dataset.text),
  desc: el => { el.textContent = $('#desc').classList.toggle('open') ? 'Show less' : 'Show more'; },
  'use-field': el => { const q = S.route.q?.trim(), f = `${el.dataset.f}:`; go({ tab: 'browse', q: '', offset: 0 }); const i = $('#q'); i.value = q ? withClause(q, f) : f; i.dataset.typed = '1'; i.focus(); i.setSelectionRange(i.value.length, i.value.length); },
  reload: () => loadAll(), refresh: () => node.refresh(true), periods: () => node.menu(), period: el => node.period(+el.dataset.v),
  help: () => $('#n-help').classList.toggle('hidden'),
};
function move(d) {
  const n = S.res?.data?.hits?.length || 0, on = document.activeElement?.closest?.('#grid tbody tr');
  if (!n || !$('#grid')) return;
  if (S.rec) { if (S.sel >= 0) select(Math.min(n - 1, Math.max(0, S.sel + d))); if (on) rowAt(S.sel)?.focus({ preventScroll: true }); return; }
  const i = on ? Math.min(n - 1, Math.max(0, +on.dataset.i + d)) : 0;
  markRow(-1); document.querySelectorAll('#grid tbody tr').forEach((tr, j) => { tr.tabIndex = j === i ? 0 : -1; }); rowAt(i).focus();
}
function setCollapsed(c) {
  $('#app').classList.toggle('collapsed', c);
  $('#btn-collapse').title = c ? 'Expand the sidebar ([)' : 'Collapse the sidebar ([)';
  store.set('collapsed', c);
}
function setTheme(t) {
  document.documentElement.dataset.theme = t;
  $('#theme-t').textContent = t === 'dark' ? 'Light mode' : 'Dark mode';
  $('#btn-theme').title = t === 'dark' ? 'Switch to light mode' : 'Switch to dark mode';
}
function start() {
  document.addEventListener('click', e => {
    const el = e.target.closest('[data-act]');
    if (!e.target.closest('#pop, #btn-cols')) closePop();
    if (!e.target.closest('#n-refresh') && $('#n-menu')) node.menu(false);
    if (!el || el.disabled) return;
    if (el.tagName === 'A') e.preventDefault();
    // A click that ends a selection of text in a row is not a request to open it.
    if (el.dataset.act === 'open' && String(getSelection()).length) return;
    ACTS[el.dataset.act]?.(el);
  });
  document.addEventListener('submit', e => { const f = e.target.closest('[data-range]'); if (f) { e.preventDefault(); applyRange(f); } });
  document.addEventListener('focusout', e => { const f = e.target.closest?.('[data-range]'); if (f && !f.contains(e.relatedTarget)) applyRange(f); });
  document.addEventListener('keydown', e => {
    if (e.key === 'Enter' && e.target.closest?.('[data-range]')) { e.preventDefault(); applyRange(e.target.closest('[data-range]')); return; }
    if (e.key === 'Escape') { if ($('#n-menu')) { node.menu(false); $('#n-refresh .arrow').focus(); } else if (closePop()) $('#btn-cols').focus(); else closeRecord(); return; }
    if ($('#n-menu') && /^Arrow(Up|Down)$/.test(e.key)) { e.preventDefault(); const b = [...$('#n-menu').children], at = b.indexOf(document.activeElement); b[(at + (e.key === 'ArrowDown' ? 1 : b.length - 1)) % b.length].focus(); return; }
    if (e.metaKey || e.ctrlKey || e.altKey || !S.loaded || /^(INPUT|TEXTAREA|SELECT)$/.test(e.target.tagName)) return;
    const row = e.target.closest?.('#grid tbody tr');
    if (e.key === '[') setCollapsed(!$('#app').classList.contains('collapsed'));
    else if (e.key === '/' && $('#q')) { e.preventDefault(); $('#q').focus(); $('#q').select(); }
    else if (row && (e.key === 'Enter' || e.key === ' ')) { e.preventDefault(); select(+row.dataset.i, { quiet: false }); }
    else if (e.key === 'j' || (e.key === 'ArrowDown' && row)) { e.preventDefault(); move(1); }
    else if (e.key === 'k' || (e.key === 'ArrowUp' && row)) { e.preventDefault(); move(-1); }
  });
  $('#btn-reload').addEventListener('click', () => loadAll().then(() => S.loaded && !S.listError && toast('Indexes reloaded')));
  $('#idx-filter').addEventListener('input', renderSide);
  $('#btn-collapse').addEventListener('click', () => setCollapsed(!$('#app').classList.contains('collapsed')));
  $('#btn-theme').addEventListener('click', () => { const t = theme() === 'dark' ? 'light' : 'dark'; store.set('theme', t); setTheme(t); });
  $('#btn-lock').addEventListener('click', () => { const n = agents.unsaved() + studio.unsaved(); if (!n || confirm(`Forget the key, and ${plural(n, 'change')} you have not saved?`)) { agents.drop(); studio.drop(); showLock(''); } });
  $('#lock-form').addEventListener('submit', e => { e.preventDefault(); const k = $('#lock-key').value.trim(); if (k) { auth.key = k; loadAll(); } });
  window.addEventListener('hashchange', route);
  setTheme(theme()); setCollapsed(store.get('collapsed', false));
  setInterval(() => node.tick(), 1000);
  // The node page asks for health itself.
  setInterval(() => { if (S.loaded && !node.on && !document.hidden) pollHealth(); }, 15000);
  loadAll();
}
document.addEventListener('DOMContentLoaded', start);
