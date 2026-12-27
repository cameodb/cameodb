// What Studio (/studio/) and the Console (/console/) have in common: the node they ask, the key, the
// sidebar, and a page that keeps itself current. They ask the node they come from and nothing else,
// and hold no data of their own.
//
// The script of each page brings, under these names:
//   page          { name, reset?, loaded?, refuses?, forget?, unsaved?, drop? }, as they are called below
//   route()       show what the address names
//   renderSide()  draw what the sidebar lists
'use strict';

// ======================================================================= helpers
const store = {
  get(k, d) { try { const v = localStorage.getItem('cameodb-studio:' + k); return v == null ? d : JSON.parse(v); } catch { return d; } },
  set(k, v) { try { localStorage.setItem('cameodb-studio:' + k, JSON.stringify(v)); } catch { /* private mode */ } },
  del(k) { try { localStorage.removeItem('cameodb-studio:' + k); } catch { /* private mode */ } },
};
// The page loads this in its head, so the mode is set before anything is painted.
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
const title = of => { document.title = `${of ? `${of} · ` : ''}CameoDB ${page.name}`; };
const notice = (title, body, kind = '') => `<div class="notice ${kind}"><b>${title}</b> ${body}</div>`;
// A command to copy, on one line and copied as it was written.
const commandHtml = (label, text) => `<div><div class="small">${label}</div><div class="code"><code>${esc(text.replace(/ \\\n +/g, ' '))}</code><button class="btn" data-act="copy-text" data-text="${esc(text)}">Copy</button></div></div>`;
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
  const headers = { ...more }, key = auth.key;
  if (body) headers['Content-Type'] = 'application/json';
  if (key) headers.Authorization = `Bearer ${key}`;
  let r;
  try { r = await fetch(new URL(path.slice(1), BASE), { method, headers, body: body ? toJson(body) : undefined, cache: 'no-store' }); }
  catch { return { ok: false, status: 0, data: { error: `Nothing answers at ${NODE}.` } }; }
  const text = await r.text().catch(() => '');
  let data;
  try { data = parseJson(text); } catch { data = { error: text.slice(0, 600) || `HTTP ${r.status}` }; }
  // Another key was given since, or this one forgotten: what it was answered is nobody's now.
  if (key !== auth.key) return { ok: false, status: 401, data: { error: 'Asked with a key given before.' } };
  if (r.status === 401) showLock(key ? 'The node does not accept this key.' : '');
  return { ok: r.ok, status: r.status, data };
}
const errorOf = r => r.data?.error || `HTTP ${r.status}`;

// ======================================================================= state
const S = {
  health: null, healthError: null, indexes: [], loaded: false, listError: null,
  listed: null,           // on a cluster: how many nodes the listing covers, and how many failed
  route: {}, rendered: '',
};
const idxByName = n => S.indexes.find(i => i.name === n);
const clustered = () => !!S.health?.cluster_enabled && (S.health.total_nodes || 1) > 1;
const damageOf = name => (S.health?.damaged_indexes || []).find(d => d.index === name);
// Whether the node serves the page `name`, and the key may use it.
const serves = name => (S.health?.pages || []).includes(name);
// A node goes by what its people call it, with the name it was given beside that.
const nodeName = h => (h.node_label && h.node_name ? `${h.node_label} (${h.node_name})` : h.node_label || h.node_name || 'Node');

// ======================================================================= the address, after its `#`
// Its parts, or null where they cannot be read, and what follows the `?`.
function address() {
  const [path, qs] = (location.hash.slice(1) || '/').split(/\?(.*)/s);
  let at = null;
  try { at = path.split('/').filter(Boolean).map(decodeURIComponent); } catch { /* not an address of ours */ }
  return { at, p: new URLSearchParams(qs || '') };
}
// `quiet` replaces the address instead of adding a step to go back through.
function goTo(hash, quiet) {
  if (hash !== location.hash) history[quiet ? 'replaceState' : 'pushState'](null, '', hash);
  route();
}

// ======================================================================= the node's state, and its indexes
async function pollHealth() {
  const h = await api('GET', '/_cluster/health');
  if (h.status === 401) return h;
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
  if (list.status === 401 || page.refuses?.()) return;
  $('#lock').classList.add('hidden'); $('#app').classList.remove('hidden');
  S.loaded = true; S.rendered = '';
  page.reset?.();
  route();
  page.loaded?.(list);
}
const totalOf = i => i.total_size_bytes ?? (i.data_size_bytes != null ? i.data_size_bytes + (i.index_size_bytes || 0) : null);
function renderConn() {
  const h = S.health, short = h?.node_label && h.node_name ? ` (${h.node_name})` : '';
  $('#conn-dot').className = `dot ${h ? h.status : 'down'}`;
  $('#conn-t').textContent = h ? h.node_label || h.node_name || 'Node' : 'Not answering';
  // Apart, so that a long label is what gives way.
  $('#conn-w').textContent = h ? `${short} · ${h.status}` : '';
  $('#conn-s').textContent = `${BASE.host}${h?.queue_depth != null ? ` · ${fmtNum(h.queue_depth)} waiting` : ''}`;
  $('#conn').title = h ? `${nodeName(h)} ${h.node_id || ''}`.trim() : S.healthError || '';
  $('#btn-lock').classList.toggle('hidden', !auth.key);
  // Studio's way to the Console, while it is known.
  if (h) document.querySelectorAll('[data-page]').forEach(a => a.classList.toggle('hidden', !serves(a.dataset.page)));
}

// ======================================================================= key
// Asks for a key, and forgets the one there was unless it is kept for the other page.
function showLock(why, { head = 'This node asks for a key', keep = false } = {}) {
  if (!keep) { auth.key = ''; S.health = null; }
  S.loaded = false; page.forget?.();
  // Several requests may be refused at once; the first one said why.
  if (!why && !$('#lock').classList.contains('hidden')) return;
  live.leave();
  $('#app').classList.add('hidden'); $('#lock').classList.remove('hidden');
  $('#lock-h').textContent = head;
  $('#lock-bad').textContent = why; $('#lock-bad').classList.toggle('hidden', !why);
  $('#lock-to')?.classList.toggle('hidden', !keep || !serves($('#lock-to').dataset.for));
  $('#lock-key').value = ''; $('#lock-key').focus();
}

// ======================================================================= a page that keeps itself current
const PERIODS = [[0, 'None'], [10, '10s'], [30, '30s'], [60, '60s']];
// Studio's overview and the Console's node are drawn by this. Each is
//   { key, title, body(), read?(), draw(health), table: { title, head, cell(i), link(name) } }
// where `body` holds `#n-cards` and the table (`live.tableHtml`), and `read` asks for what is its own.
const live = {
  now: null, busy: false, at: 0, tried: 0, failed: false, sizesAt: 0, sizesMs: 0, seq: 0,
  get every() { const v = store.get('refresh', 10); return PERIODS.some(p => p[0] === v) ? v : 10; },
  leave() { this.now = null; this.seq++; this.busy = false; },
  show(what) {
    title(what.title);
    if (S.rendered === what.key && this.now) return;
    this.leave();
    S.rendered = what.key; this.now = what; this.at = 0; this.sizesAt = 0;
    $('#main').innerHTML = `<div class="page"><header class="nh"><h1 id="n-name">${what.title}</h1><span class="small id" id="n-id"></span><span class="small num" id="n-age" role="status"></span>
        <div class="split-btn" id="n-refresh"><button class="btn" data-act="refresh" title="Refresh now"></button><button class="btn arrow" data-act="periods" aria-label="How often to refresh" aria-haspopup="menu" aria-expanded="false">${ICON.down}</button></div></header>
      <div id="n-alert"></div>${what.body()}</div>`;
    this.control(); this.refresh();
  },
  tableHtml: t => `<section class="tpanel fill"><h2><span>${t.title} <span class="small" id="n-of"></span></span><span class="small key" id="n-key"></span></h2><div class="tbox"><table><thead><tr><th>Index</th><th class="r">Documents</th><th class="r">Data</th><th class="r">Index</th><th class="r">Total</th><th class="r">Per document</th><th class="r">${t.head}</th><th>Size, to scale</th></tr></thead><tbody id="n-rows"></tbody><tfoot id="n-sum"></tfoot></table></div></section>`,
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
    if (!this.now || document.hidden) return;
    if (this.every && !this.busy && Date.now() - this.tried >= this.every * 1000) this.refresh(); else this.control();
  },
  async refresh(byHand) {
    if (this.busy || !this.now) return;
    const seq = ++this.seq, what = this.now;
    this.busy = true; this.tried = Date.now(); this.control();
    // Health on its own, so what it says is running is not this page's own requests.
    const h = await pollHealth();
    let list = null;
    if (h.ok && seq === this.seq) {
      const slow = this.sizesMs > 500 && !byHand && Date.now() - this.sizesAt < 60000, t0 = performance.now();
      // A node of many indexes takes long to measure them: then once a minute is enough.
      const sizes = slow ? null : listIndexes(true).then(r => { this.sizesMs = performance.now() - t0; return r; });
      [list] = await Promise.all([sizes, what.read?.()]);
      if (list?.ok && seq === this.seq) this.sizesAt = Date.now();
    }
    if (seq !== this.seq) return;
    this.busy = false; this.failed = !h.ok; this.tried = Date.now();
    if (h.ok) {
      this.at = Date.now();
      what.draw(h.data);
      this.drawAlert(h.data);
      if (list) this.drawTable(what.table, list);
      if (this.sizesAt) put($('#n-key'), `${Date.now() - this.sizesAt > 5000 ? `measured ${fmtAge(Math.round((Date.now() - this.sizesAt) / 1000))} ` : ''}<i class="sd"></i>Data<i class="sx"></i>Index`);
      renderSide();
    } else if (!this.at) put($('#n-cards'), `<div class="empty grow"><b>The node is not answering</b>${esc(errorOf(h))}</div>`);
    this.control();
  },
  drawAlert(d) {
    const hurt = d.damaged_indexes || [], open = $('#n-help') && !$('#n-help').classList.contains('hidden'), link = hurt.length === 1 && this.now.table.link(hurt[0].index);
    put($('#n-alert'), (d.degraded?.length ? `<div class="notice">The node is slow to answer: ${esc(d.degraded.join(', '))} could not be read in time.</div>` : '')
      + (d.nodes_not_ready?.length ? `<div class="notice">Not ready: ${d.nodes_not_ready.map(n => `node ${esc(n.node_name || n.node_id.slice(0, 8))}: ${esc(n.reason)}`).join('. ')}.</div>` : '') + (hurt.length ? `<section class="alert"><div class="grow">
      <b>${hurt.length === 1 ? `${esc(hurt[0].index)} has a damaged file on ${plural(hurt[0].shards, 'shard')} of this node` : `${hurt.length} indexes have damaged files: ${hurt.map(x => `${esc(x.index)} (${plural(x.shards, 'shard')})`).join(', ')}`}</b>
      <div>Searches answer from the other shards and say what is missing. Writes that belong on a damaged shard are refused. Other indexes are not affected.</div>
      <ul id="n-help" class="${open ? '' : 'hidden'}"><li>Restore it: stop the node, put back the index's whole directory in that shard from one backup taken while the node was stopped, and start it. The node's log names the file.</li>
        <li>Or load it again: save the schema, delete the index with <span class="mono">?delete_schema=true</span>, create it with the saved schema, and load its documents.</li>
        <li>Look for the cause first: a failing disk, a copy taken from a running node, or two processes on one data directory.</li></ul></div>
      ${link ? `<a class="btn" href="${link}">Show ${esc(hurt[0].index)}</a>` : ''}<button class="btn" data-act="help">What to do</button></section>` : ''));
  },
  drawTable({ cell, link }, list) {
    if (!list.ok) { put($('#n-rows'), `<tr><td colspan="8">${esc(errorOf(list))}</td></tr>`); return; }
    put($('#n-of'), !S.listed ? '' : S.listed.failed ? `<span class="st-yellow">${plural(S.listed.failed, 'node')} did not answer, so these are not all of it</span>` : `on ${plural(S.listed.nodes, 'node')}`);
    const all = S.indexes.slice().sort((a, b) => (totalOf(b) || 0) - (totalOf(a) || 0) || a.name.localeCompare(b.name));
    const max = Math.max(1, ...all.map(i => totalOf(i) || 0)), focused = document.activeElement?.closest?.('#n-rows a')?.getAttribute('href');
    put($('#n-rows'), all.map(i => {
      const t = totalOf(i) || 0, n = i.document_count || 0, to = link(i.name);
      return `<tr><td class="k">${to ? `<a href="${to}">${esc(i.name)}</a>` : esc(i.name)}${damageOf(i.name) ? '<span class="tag">damaged</span>' : ''}</td><td class="r">${fmtNum(n)}</td><td class="r">${fmtBytes(i.data_size_bytes)}</td><td class="r">${fmtBytes(i.index_size_bytes)}</td><td class="r">${fmtBytes(t)}</td>
        <td class="r">${n ? fmtBytes(t / n) : '—'}</td><td class="r">${cell(i)}</td><td class="sz"><div class="size" data-w="${(t / max) * 100}"><span class="sd" data-w="${t ? ((i.data_size_bytes || 0) / t) * 100 : 0}"></span><span class="sx"></span></div></td></tr>`;
    }).join('') || '<tr><td colspan="8">No indexes yet.</td></tr>');
    put($('#n-sum'), all.length > 1 ? `<tr><td>All ${fmtNum(all.length)} indexes</td><td class="r">${fmtNum(sumOf('document_count'))}</td><td class="r">${fmtBytes(sumOf('data_size_bytes'))}</td><td class="r">${fmtBytes(sumOf('index_size_bytes'))}</td><td class="r">${fmtBytes(sumOf('data_size_bytes') + sumOf('index_size_bytes'))}</td><td></td><td></td><td></td></tr>` : '');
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
const sumOf = k => S.indexes.reduce((n, i) => n + (i[k] || 0), 0);

// ======================================================================= events
// What an element with `data-act` does when it is clicked. Each script adds its own.
const ACTS = {
  'copy-text': el => copy(el.dataset.text),
  reload: () => loadAll(), refresh: () => live.refresh(true), periods: () => live.menu(), period: el => live.period(+el.dataset.v),
  help: () => $('#n-help').classList.toggle('hidden'),
};
const inField = e => /^(INPUT|TEXTAREA|SELECT)$/.test(e.target.tagName);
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
document.addEventListener('DOMContentLoaded', () => {
  document.addEventListener('click', e => {
    const el = e.target.closest('[data-act]');
    if (!e.target.closest('#n-refresh') && $('#n-menu')) live.menu(false);
    if (!el || el.disabled) return;
    if (el.tagName === 'A') e.preventDefault();
    ACTS[el.dataset.act]?.(el);
  });
  document.addEventListener('keydown', e => {
    const m = $('#n-menu');
    if (m && e.key === 'Escape') { live.menu(false); $('#n-refresh .arrow').focus(); }
    else if (m && /^Arrow(Up|Down)$/.test(e.key)) { e.preventDefault(); const b = [...m.children], at = b.indexOf(document.activeElement); b[(at + (e.key === 'ArrowDown' ? 1 : b.length - 1)) % b.length].focus(); }
    else if (e.key === '[' && S.loaded && !inField(e) && !e.metaKey && !e.ctrlKey && !e.altKey) setCollapsed(!$('#app').classList.contains('collapsed'));
  });
  $('#btn-collapse').addEventListener('click', () => setCollapsed(!$('#app').classList.contains('collapsed')));
  $('#btn-theme').addEventListener('click', () => { const t = theme() === 'dark' ? 'light' : 'dark'; store.set('theme', t); setTheme(t); });
  $('#btn-lock').addEventListener('click', () => { const n = page.unsaved?.() || 0; if (!n || confirm(`Forget the key, and ${plural(n, 'change')} you have not saved?`)) { page.drop?.(); showLock(''); } });
  $('#lock-form').addEventListener('submit', e => { e.preventDefault(); const k = $('#lock-key').value.trim(); if (k) { auth.key = k; loadAll(); } });
  window.addEventListener('hashchange', route);
  setTheme(theme()); setCollapsed(store.get('collapsed', false));
  setInterval(() => live.tick(), 1000);
  // A page that keeps itself current asks for health itself.
  setInterval(() => { if (S.loaded && !live.now && !document.hidden) pollHealth(); }, 15000);
  loadAll();
});
