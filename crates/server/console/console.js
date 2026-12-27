// The CameoDB Console, at /console/: where the node is managed. Its pages are the node itself, in this
// file, what agents are told (agents.js), and the files Studio is made of (files.js); code.js colours
// what those two show as code, and what the Console shares with Studio is in ui.js. It is of use to a
// key that may manage the node, and these files are always the ones the node came with.
'use strict';

const page = {
  name: 'Console',
  // A key that may only search is told so, and kept for Studio. A node that does not answer refused none.
  refuses() {
    if (!S.health || serves('console')) return false;
    showLock('The key in this tab may search, and not manage this node.', { head: 'The Console needs an admin key', keep: true });
    return true;
  },
  // What the sidebar counts, unless the page shown has just asked for it.
  loaded() { if (S.route.page !== 'agents') agents.peek(); if (S.route.page !== 'studio') files.peek(); },
  forget() { agents.forget(); files.forget(); },
  unsaved: () => agents.unsaved() + files.unsaved(),
  drop() { agents.drop(); files.drop(); },
};

// ======================================================================= routing
// #/node  |  #/agents?name=<text>  |  #/agents/answers?index=<index, or * for all>  |  #/studio?file=<name>
function parseHash() {
  const { at, p } = address();
  if (!at) return { page: 'bad' };
  if (at[0] === 'node') return { page: 'node' };
  if (at[0] === 'agents') return at[1] === 'answers' ? { page: 'agents', tab: 'answers', index: p.get('index') || '' } : { page: 'agents', tab: 'texts', name: p.get('name') || '' };
  if (at[0] === 'studio') return { page: 'studio', file: p.get('file') || '' };
  return { page: at.length ? 'bad' : 'home' };
}
function hashOf(r) {
  if (r.page === 'agents') return r.tab === 'answers' ? `#/agents/answers${r.index ? `?index=${enc(r.index)}` : ''}` : `#/agents${r.name ? `?name=${enc(r.name)}` : ''}`;
  if (r.page === 'studio') return `#/studio${r.file ? `?file=${enc(r.file)}` : ''}`;
  return '#/node';
}
const go = (r, { quiet = false } = {}) => goTo(hashOf(r), quiet);

async function route() {
  const r = S.route = parseHash();
  if (!S.loaded) return;
  if (r.page !== 'node') live.leave();
  if (r.page !== 'agents') agents.leave();
  if (r.page !== 'studio') files.leave();
  if (r.page === 'home') return go({ page: 'node' }, { quiet: true });
  renderSide();
  if (r.page === 'node') return live.show(node);
  if (r.page === 'agents') return agents.show();
  if (r.page === 'studio') return files.show();
  S.rendered = ''; title();
  $('#main').innerHTML = '<div class="empty"><b>This address does not name a page</b><a href="#/node">Open the node</a></div>';
}
function renderSide() {
  for (const name of ['node', 'agents', 'studio']) {
    const on = S.route.page === name, a = $(`#nav-${name}`);
    a.classList.toggle('on', on);
    if (on) a.setAttribute('aria-current', 'page'); else a.removeAttribute('aria-current');
  }
}

// ======================================================================= the node
const node = {
  key: 'node', title: 'Node', mem: null, wk: null,
  table: { title: 'Storage', head: 'Warm shards', cell: i => `${i.warm_shards ?? '?'} of ${i.shard_count ?? '?'}`, link: name => (serves('studio') ? `../studio/#/i/${enc(name)}` : '') },
  body() {
    this.mem = this.wk = null;
    return `<div class="tiles" id="n-cards"><div class="empty grow">Loading…</div></div>
      <div class="nrow">${live.tableHtml(this.table)}<div class="nside hidden" id="n-side"></div></div>`;
  },
  // Not asked again where the admin routes are off.
  async read() {
    const ask = (was, path) => (was?.status === 404 ? was : api('GET', path));
    [this.mem, this.wk] = await Promise.all([ask(this.mem, '/_admin/memory'), ask(this.wk, '/_admin/workers')]);
  },
  draw(d) {
    const kv = rows => `<dl class="kv">${rows.filter(Boolean).map(([k, v, of]) => `<dt>${k}</dt><dd>${v}</dd>${of ? `<div class="meter" aria-hidden="true"><span data-w="${Math.min(100, (of[0] / (of[1] || 1)) * 100)}"></span></div>` : ''}`).join('')}</dl>`;
    const card = (t, body) => `<section class="card"><h2>${t}</h2>${body}</section>`, wait = (n, ms) => `${fmtNum(n ?? 0)} · ${fmtNum(ms ?? 0)} ms`;
    const mem = this.mem?.ok ? this.mem.data : null, wk = this.wk?.ok ? this.wk.data : null, ds = wk?.dispatch || {};
    const why = r => (r?.status === 404 ? 'The admin routes are off on this node.' : esc(errorOf(r || {})));
    const serving = wk?.shards ? `${wk.shards.filter(s => s.serving).length} of ${wk.shards.length}` : fmtNum(d.active_shards ?? 0), data = S.indexes.filter(i => i.document_count).length;
    put($('#n-name'), esc(nodeName(d))); put($('#n-id'), `<span class="mono">${esc((d.node_id || '').slice(0, 8))} · ${esc(NODE)}</span>`);
    put($('#n-cards'), card('Health', kv([['Status', `<span class="st-${esc(d.status)}">${esc(d.status)}</span>`],
      ['Cluster', d.cluster_enabled ? `${fmtNum(d.connected_nodes ?? 0)} of ${plural(d.total_nodes ?? 0, 'node')}` : 'single node'], ['Shards serving', serving], ['Indexes', `${fmtNum(S.indexes.length)}, ${fmtNum(data)} with data`]]))
      + card('Load now', kv([['Reads running', `${fmtNum(d.read_pool_in_flight ?? 0)} of ${fmtNum(d.read_pool_capacity ?? 0)}`, [d.read_pool_in_flight || 0, d.read_pool_capacity]],
        ['Searches waiting', wait(d.queue_depth, d.predicted_wait_ms)], ['Writes waiting', wait(d.mailbox_depth, d.mailbox_predicted_wait_ms)]]))
      + card('Memory', mem ? kv([['Resident', fmtBytes((mem.process?.vm_rss_kb || 0) * 1024)], ['Threads', fmtNum(mem.process?.threads ?? 0)],
        mem.indexes && ['Open indexes, all shards', `${fmtNum(mem.indexes.open)} of ${fmtNum(mem.indexes.cap)}`, [mem.indexes.open, mem.indexes.cap]]]) : `<p class="muted">${why(this.mem)}</p>`)
      + card('Refused or lost since start', kv([wk && ['Refused at the door', fmtNum(ds.refused_at_admission ?? 0)], ['Reads given up', fmtNum(d.read_pool_abandoned ?? 0)], wk && ['Jobs dropped', fmtNum(ds.jobs_dropped ?? 0)],
        ['Peer connection failures', fmtNum((d.dial_failures || 0) + (d.ping_failures || 0))]])));
    const sh = new Map((mem?.indexes?.per_shard || []).map(p => [p.shard_id, p]));
    const panel = (t, side, head, rows, fill) => `<section class="tpanel ${fill ? 'fill' : ''}"><h2>${t}<span class="small">${side}</span></h2><div class="tbox"><table><thead><tr>${head.map((x, i) => `<th class="${i ? 'r' : ''}">${x}</th>`).join('')}</tr></thead><tbody>${rows}</tbody></table></div></section>`;
    const tops = [...document.querySelectorAll('#n-side .tbox')].map(b => b.scrollTop);
    put($('#n-side'), wk ? panel('Shards', '', ['Shard', 'State', 'Open indexes'], (wk.shards || []).map(s => `<tr><td class="k" title="${esc(s.shard_id)}">${esc(String(s.shard_id).slice(0, 8))}</td><td class="r">${s.serving ? 'serving' : '<span class="st-red">stopped</span>'}</td><td class="r">${sh.has(s.shard_id) ? `${fmtNum(sh.get(s.shard_id).open)} of ${fmtNum(sh.get(s.shard_id).cap)}` : '—'}</td></tr>`).join(''))
      + panel('Workers', `${fmtNum((wk.workers || []).reduce((s, w) => s + w.jobs_completed, 0))} jobs done`, ['Worker', 'Waiting', 'Running', 'Done'], (wk.workers || []).map(w => `<tr><td class="k">#${esc(w.id)}</td><td class="r">${fmtNum(w.queue_depth)}</td><td class="r">${fmtNum(w.in_flight)} of ${fmtNum(w.in_flight_capacity)}</td><td class="r">${fmtNum(w.jobs_completed)}</td></tr>`).join(''), true) : '');
    document.querySelectorAll('#n-side .tbox').forEach((b, i) => { b.scrollTop = tops[i] || 0; });
    $('#n-side').classList.toggle('hidden', !wk);
  },
};
