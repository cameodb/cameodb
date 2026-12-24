// The Agents page: what the cluster tells an agent over MCP, and what an index answers a call that
// does not say. Both are kept by the node (`/_mcp/texts`, `/_mcp/shapes`) and need an admin key.
'use strict';

const TEXT_KINDS = {
  instructions: 'Sent to every agent as it connects', prompt: 'A prompt an agent can ask for',
  tool: 'The description of a tool', argument: 'The description of an argument',
};
const EVERY = '*';
// Past any string an index holds: how a call asks for whole strings where a shape would cut them.
const WHOLE = 1e9;

const bytesOf = s => new TextEncoder().encode(s).length;
const wordsOf = s => s.split(/\s+/).filter(Boolean).length;
// The placeholders of a template, as the node finds them: any other double braces are text.
const holesOf = s => new Set([...s.matchAll(/\{\{\s*(\w+)\s*\}\}/g)].map(m => `{{${m[1]}}}`));
const sameJson = (a, b) => JSON.stringify(a) === JSON.stringify(b);
// In the reader's own time: it says when somebody did it, not what a document holds.
const when = v => { const d = new Date(v); return isNaN(d) ? String(v) : new Date(d - d.getTimezoneOffset() * 6e4).toISOString().slice(0, 16).replace('T', ' '); };
const signed = e => [e.edited_at && when(e.edited_at), e.edited_by && `by ${e.edited_by}`].filter(Boolean).join(' ');

// ---------- comparing two texts: by line, and by word within a line that changed
function pairUp(a, b) {
  let s = 0, e = 0;
  while (s < a.length && s < b.length && a[s] === b[s]) s++;
  while (e < a.length - s && e < b.length - s && a[a.length - 1 - e] === b[b.length - 1 - e]) e++;
  const out = a.slice(0, s).map(x => [' ', x]), x = a.slice(s, a.length - e), y = b.slice(s, b.length - e);
  if (x.length * y.length > 4e6) out.push(...x.map(t => ['-', t]), ...y.map(t => ['+', t]));
  else {
    const m = Array.from({ length: x.length + 1 }, () => new Uint16Array(y.length + 1));
    for (let i = x.length - 1; i >= 0; i--) for (let j = y.length - 1; j >= 0; j--) m[i][j] = x[i] === y[j] ? m[i + 1][j + 1] + 1 : Math.max(m[i + 1][j], m[i][j + 1]);
    let i = 0, j = 0;
    while (i < x.length || j < y.length) {
      if (i < x.length && j < y.length && x[i] === y[j]) { out.push([' ', x[i++]]); j++; }
      else if (i < x.length && (j >= y.length || m[i + 1][j] >= m[i][j + 1])) out.push(['-', x[i++]]);
      else out.push(['+', y[j++]]);
    }
  }
  return out.concat(a.slice(a.length - e).map(t => [' ', t]));
}
const linesBetween = (from, to) => pairUp(from.split('\n'), to.split('\n'));
// With `around`, that many lines on each side of a difference, and how many alike were left out. Code
// has the number of each line: its own in `to`, and in `from` for one that is only there.
function compareHtml(from, to, { around, kind, known } = {}) {
  const runs = linesBetween(from, to), out = [], was = partsOf(from, kind, known), now = partsOf(to, kind, known), numbered = kind !== 'text';
  const shown = around == null ? null : runs.map((_, i) => runs.slice(Math.max(0, i - around), i + around + 1).some(r => r[0] !== ' '));
  let a = 0, b = 0;          // the lines gone by in each
  const line = (sign, marks) => {
    const html = lineHtml(sign === '-' ? was[a] : now[b], marks);
    if (sign !== '+') a++;
    if (sign !== '-') b++;
    out.push(`<div class="dl${sign === '+' ? ' add' : sign === '-' ? ' del' : ''}">${numbered ? `<span class="dn" data-n="${sign === '-' ? a : b}"></span>` : ''}<span class="dg">${sign === '-' ? '−' : sign === '+' ? '+' : ''}</span><span class="grow">${html}</span></div>`);
  };
  for (let k = 0; k < runs.length;) {
    if (shown && !shown[k]) {
      const at = k;
      while (k < runs.length && !shown[k]) k++;
      a += k - at; b += k - at;
      out.push(`<div class="dl gap">${plural(k - at, 'line')} alike</div>`); continue;
    }
    if (runs[k][0] === ' ') { line(' '); k++; continue; }
    const del = [], add = [];
    while (k < runs.length && runs[k][0] !== ' ') (runs[k][0] === '-' ? del : add).push(runs[k++][1]);
    // Word by word only where most of the line stayed: otherwise it is another line.
    const pairs = del.map((d, n) => {
      const p = d && add[n] ? pairUp(d.split(/(\s+)/), add[n].split(/(\s+)/)) : [], same = p.reduce((s, x) => s + (x[0] === ' ' ? x[1].trim().length : 0), 0);
      return same * 2 > Math.min(d.length, add[n]?.length ?? 0) ? p : [];
    });
    const marks = (n, sign) => {
      const all = []; let at = 0;
      for (const [s, t] of pairs[n] || []) {
        if (s !== ' ' && s !== sign) continue;
        if (s === sign && t) { if (all.at(-1)?.[1] === at) all.at(-1)[1] += t.length; else all.push([at, at + t.length]); }
        at += t.length;
      }
      return all;
    };
    del.forEach((_, n) => line('-', marks(n, '-')));
    add.forEach((_, n) => line('+', marks(n, '+')));
  }
  return out.join('');
}

// What a change that was made came to. One that could not reach every node is not finished; the
// same request again finishes it.
function saidOf(r, flash) {
  const missed = r.data.missed || [], n = r.data.nodes;
  flash.textContent = missed.length ? '' : n > 1 ? `Saved on ${n} of ${n} nodes` : 'Saved';
  return [...missed.map(m => [`Node ${m.node} did not take it:`, `${m.reason}. It takes what it missed when it connects again.`]), ...(r.data.warnings || []).map(w => ['Look at this again:', w])]
    .map(([t, d]) => notice(esc(t), esc(d))).join('');
}
// Changed by someone else since it was read: what was typed stays, over what is there now.
const notSaved = r => (r.status === 412 ? notice('This was changed since you opened it.', 'What you typed is kept here. Compare it with what is there now, then save again.') : notice('It was not saved.', esc(errorOf(r)), 'bad'));

const agents = {
  seq: 0, busy: false, off: false, refused: null,
  texts: null, placeholders: {}, shapes: new Map(), defaults: { limit: 10, hints: true },
  text: null, mode: 'edit', against: 'default', filter: '', editedOnly: false, open: new Set(), drafts: new Map(),
  shape: null, shapeDrafts: new Map(), query: '*', trySeq: 0, tryTimer: 0,
  said: null,              // what the last change came to: {of, html} or {of, error}

  // ---------- reading
  async load() {
    const [texts, shapes] = await Promise.all([api('GET', '/_mcp/texts'), api('GET', '/_mcp/shapes')]);
    this.off = texts.status === 404;
    this.refused = texts.ok && shapes.ok ? null : texts.ok ? shapes : texts;
    if (texts.ok) { this.texts = new Map(texts.data.texts.map(t => [t.name, t])); this.placeholders = texts.data.placeholders || {}; }
    if (shapes.ok) { this.shapes = new Map(shapes.data.shapes.map(s => [s.index, s])); this.defaults = shapes.data.defaults || this.defaults; }
    this.count();
    return !this.refused;
  },
  // With no key to be refused, or one that has just been let into an admin route.
  peek() { if (!this.texts && !this.off && !this.refused) this.load(); },
  // A key the node stopped accepting takes what it read with it, not what was typed.
  forget() {
    this.leave(); this.texts = this.text = this.shape = this.refused = this.said = null; this.off = false;
    this.shapes = new Map(); this.count();
  },
  drop() { this.drafts.clear(); this.shapeDrafts.clear(); this.count(); },
  leave() { this.seq++; this.trySeq++; clearTimeout(this.tryTimer); },
  unsaved() { return this.drafts.size + this.shapeDrafts.size; },
  // The edits an upgrade left behind: those the node cannot send any more, and those over another default.
  toCheck() { const all = [...(this.texts?.values() || [])]; return [all.filter(t => t.problem), all.filter(t => t.default_changed && !t.problem)]; },
  count() {
    const n = this.unsaved(), old = this.toCheck().flat().length;
    $('#agents-n').textContent = n ? `${fmtNum(n)} unsaved` : old ? `${fmtNum(old)} to check` : '';
  },

  // ---------- the page
  async show() {
    document.title = 'Agents · CameoDB Studio';
    const fresh = S.rendered !== 'agents';
    if (fresh) {
      this.leave(); S.rendered = 'agents'; this.said = null;
      $('#main').innerHTML = `<div class="page"><header class="nh"><h1>Agents</h1><span class="small id">What ${clustered() ? 'this cluster' : 'this node'} tells an agent over MCP, and what an index answers a call that does not say</span><span class="small num" id="a-flash" role="status"></span></header>
        <div class="bar"><nav class="tabs" aria-label="Views"><a id="a-tab-texts">Texts <small id="a-n-texts"></small></a><a id="a-tab-answers">Answers <small id="a-n-answers"></small></a></nav></div>
        <div id="a-alert"></div><div class="work" id="a-body"><div class="empty grow">Loading…</div></div></div>`;
      const seq = ++this.seq;
      this.text = this.shape = null;
      const ok = await this.load();
      if (seq !== this.seq) return;
      if (!ok) return this.explain();
    }
    if (this.refused || !this.texts) return;
    if (S.route.tab === 'answers') this.showAnswers(); else this.showTexts();
  },
  explain() {
    const r = this.refused, [title, say] = r.status === 404 ? ['MCP is off on this node', 'It is turned on by <span class="mono">[mcp] enabled = true</span> in its configuration.']
      : r.status === 403 ? ['This page needs an admin key', 'The key you gave may not change what agents are told.'] : ['The node did not answer', esc(errorOf(r))];
    $('#a-body').innerHTML = `<div class="empty grow"><b>${title}</b>${say}</div>`;
  },
  heads() {
    const answers = S.route.tab === 'answers', edited = [...this.texts.values()].filter(t => t.edited).length, [lost, old] = this.toCheck();
    const set = [...this.shapes.values()].filter(s => Object.keys(s.shape).length).length;
    $('#a-tab-texts').className = answers ? '' : 'on'; $('#a-tab-answers').className = answers ? 'on' : '';
    $('#a-tab-texts').href = hashOf({ page: 'agents', tab: 'texts', name: this.text?.name || '' });
    $('#a-tab-answers').href = hashOf({ page: 'agents', tab: 'answers', index: this.shape?.index || '' });
    $('#a-n-texts').textContent = edited ? `${fmtNum(edited)} edited` : fmtNum(this.texts.size);
    $('#a-n-answers').textContent = set ? `${fmtNum(set)} set` : '';
    const alert = (list, act, verb, say) => (list.length ? `<div class="alert"><div class="grow">${say}</div>${list.slice(0, 3).map(t => `<button class="btn" data-act="${act}" data-name="${esc(t.name)}">${verb} ${esc(t.name.replace(/^(tool|prompt)\./, ''))}</button>`).join('')}</div>` : '');
    put($('#a-alert'), answers ? '' : alert(lost, 'a-pick', 'Correct', `<b>${plural(lost.length, 'edited text')} ${lost.length === 1 ? 'is' : 'are'} not sent.</b> This version of the node does not accept ${lost.length === 1 ? 'it' : 'them'}, and agents get the default.`)
      + alert(old, 'a-compare', 'Compare', `<b>The default changed under ${plural(old.length, 'text')} you edited.</b> Yours ${old.length === 1 ? 'is' : 'are'} still what agents get. Compare the two, then keep yours or take the new default.`));
    this.count();
  },

  // ---------- texts
  async showTexts() {
    if (!$('#a-text')) {
      $('#a-body').innerHTML = `<section class="card tlist" aria-label="Texts"><div class="top"><input class="field" id="a-filter" aria-label="Filter texts" placeholder="Filter ${this.texts.size} texts"><button class="btn" id="a-edited" data-act="a-edited">Edited</button></div><div class="tl" id="a-list"></div></section>
        <section class="edit"><div class="eh"><h2 id="a-name"></h2><span class="small" id="a-kind"></span><button class="btn" id="a-reset" data-act="a-reset">Reset to default</button><button class="btn" id="a-discard" data-act="a-discard">Discard</button><button class="btn" id="a-save" data-act="a-save"></button></div>
          <div class="et"><button id="a-m-edit" data-act="a-mode" data-m="edit">Edit</button><button id="a-m-diff" data-act="a-mode" data-m="diff">Compare</button><label class="small" id="a-with" for="a-against">with</label><select class="small" id="a-against"></select><span class="small num" id="a-lines"></span></div>
          <div class="src" id="a-src"><pre class="hl" id="a-code" aria-hidden="true"></pre><textarea class="ta" id="a-text" spellcheck="false" disabled></textarea></div><div class="df hidden" id="a-diff" tabindex="0" aria-label="Comparison"></div><div class="said" id="a-checks"></div>
          <div class="ef"><span class="small num grow" id="a-size"></span><span class="small">Filled in when sent:</span>${Object.entries(this.placeholders).map(([p, d]) => `<button class="ph" data-act="a-put" data-p="${esc(p)}" title="${esc(d)}">${esc(p.replace(/[{}]/g, ''))}</button>`).join('')}</div></section>
        <div class="hist"><section class="card grown"><h2>History</h2><div id="a-hist"></div></section><section class="card"><h2>What an agent holds</h2><dl class="kv" id="a-held"></dl><p class="small">Before the placeholders are filled in. An agent reads these as it connects, so reconnect it to give it a change.</p></section></div>`;
      $('#a-filter').value = this.filter;
      $('#a-filter').addEventListener('input', e => { this.filter = e.target.value; this.drawList(); });
      $('#a-text').addEventListener('input', () => this.typed());
      editorKeys($('#a-text'), false);
      $('#a-against').addEventListener('change', e => { this.against = e.target.value; this.sync(); });
      this.text = null;
    }
    const name = this.texts.has(S.route.name) ? S.route.name : this.texts.keys().next().value;
    if (this.text?.name === name) { this.heads(); this.drawList(); return; }
    this.said = null; $('#a-flash').textContent = ''; this.against = 'default';
    const at = name.split('.');
    if (at.length > 2) this.open.add(at.slice(0, 2).join('.'));
    await this.read(name);
  },
  async read(name) {
    const seq = ++this.seq, r = await api('GET', `/_mcp/texts/${enc(name)}`);
    if (seq !== this.seq || !$('#a-text')) return;
    if (!r.ok) { put($('#a-checks'), notice('The text could not be read.', esc(errorOf(r)), 'bad')); return; }
    this.text = r.data; this.texts.set(name, { ...this.texts.get(name), ...view(r.data) });
    // What was typed and is now what is sent is no longer a change.
    if (this.drafts.get(name) === this.saved()) this.drafts.delete(name);
    $('#a-name').textContent = name; $('#a-kind').textContent = TEXT_KINDS[r.data.kind] || '';
    const ta = $('#a-text'); ta.disabled = false; ta.setAttribute('aria-label', name); ta.value = this.draft(); $('#a-src').scrollTop = 0;
    this.sync(); this.drawList(); this.heads();
  },
  // What is kept for this text: an edit the node cannot send is shown to be corrected.
  saved() { return this.text.unsent ?? this.text.text; },
  draft() { return this.drafts.get(this.text.name) ?? this.saved(); },
  typed() {
    const v = $('#a-text').value, t = this.text, was = this.drafts.has(t.name);
    if (v === this.saved()) this.drafts.delete(t.name); else this.drafts.set(t.name, v);
    this.said = null; $('#a-flash').textContent = ''; this.sync();
    if (was !== this.drafts.has(t.name)) { this.drawList(); this.count(); }
  },
  // What the node would refuse, and what it would warn of, as it is typed.
  checks(text) {
    const t = this.text, used = holesOf(text), refuse = [], warn = [];
    const bad = [...used].filter(h => !this.placeholders[h]), gone = [...holesOf(t.default ?? t.text)].filter(h => !used.has(h));
    if (!text.trim()) refuse.push(['An empty text cannot be saved.', 'Reset it to the default instead.']);
    else if (gone.length) warn.push([`${gone.join(', ')} of the default is left out.`, 'Agents no longer get what it stands for.']);
    if (bad.length) refuse.push([`${bad.join(', ')} is not a placeholder.`, 'The ones below are.']);
    if (bytesOf(text) > t.max_bytes) refuse.push([`This is ${fmtBytes(bytesOf(text))}, and the text may take ${fmtBytes(t.max_bytes)}.`, '']);
    return { refuse, warn };
  },
  // Everything around the text, leaving the text and the cursor in it alone.
  sync() {
    const t = this.text;
    if (!t || !$('#a-text')) return;
    const text = this.draft(), def = t.default ?? t.text, dirty = this.drafts.has(t.name), { refuse, warn } = this.checks(text), keep = t.default_changed && !t.problem && !dirty;
    const off = (id, no, title = '') => { $(id).disabled = no; $(id).title = title; };
    const wait = dirty ? 'Save or discard what you typed first' : '';
    off('#a-reset', this.busy || dirty || !(t.edited || t.problem), wait); off('#a-discard', this.busy || !dirty); off('#a-save', this.busy || refuse.length > 0 || !(dirty || keep));
    $('#a-save').textContent = keep ? 'Keep mine' : 'Save'; $('#a-save').title = keep ? 'Keep what is sent now, beside the new default' : '';
    $('#a-save').classList.toggle('primary', !$('#a-save').disabled);
    $('#a-text').readOnly = this.busy;
    const past = t.history.filter(h => h.text != null), bases = [['default', 'the default', def], ...(dirty && !t.problem ? [['sent', 'what is sent now', t.text]] : []), ...past.map(h => [`r${h.revision}`, `revision ${h.revision}`, h.text])];
    const base = bases.find(b => b[0] === this.against) || bases[0], diff = this.mode === 'diff';
    put($('#a-against'), bases.map(b => `<option value="${b[0]}">${b[1]}</option>`).join('')); $('#a-against').value = base[0];
    const runs = linesBetween(base[2], text), n = s => runs.filter(x => x[0] === s).length;
    $('#a-lines').textContent = base[2] === text ? 'the same' : `−${n('-')} +${n('+')} lines`;
    for (const [id, on] of [['#a-m-edit', !diff], ['#a-m-diff', diff]]) { $(id).classList.toggle('on', on); $(id).setAttribute('aria-pressed', on); }
    showCode($('#a-code'), text, 'text', this.placeholders);
    $('#a-src').classList.toggle('hidden', diff); $('#a-diff').classList.toggle('hidden', !diff);
    if (diff) put($('#a-diff'), compareHtml(base[2], text, { kind: 'text', known: this.placeholders }));
    const said = this.said?.of === t.name ? this.said : null;
    put($('#a-checks'), (t.problem ? notice('This edit is not sent, and agents get the default.', `${esc(t.problem)}. Correct it and save it, or reset it.`, 'bad') : '') + (said?.error || '') + (said?.html || '')
      + (t.problem && !dirty ? [] : refuse).map(([a, b]) => notice(esc(a), esc(b), 'bad')).join('') + (said?.html ? '' : warn.map(([a, b]) => notice(esc(a), esc(b))).join('')));
    $('#a-size').textContent = `${plural(wordsOf(text), 'word')} · ${fmtBytes(bytesOf(text))} of ${fmtBytes(t.max_bytes)}`;
    const row = (title, sub, rev) => `<div class="hr"><div class="grow"><b>${title}</b><div class="small">${sub}</div></div>${rev == null ? '' : `<button class="btn" data-act="a-restore" data-r="${rev}" ${this.busy || dirty ? 'disabled' : ''} title="${wait}">Restore</button>`}</div>`;
    const isDef = e => (e.text == null ? `${signed(e) ? ' · ' : ''}the default` : '');
    put($('#a-hist'), (t.revision ? row(`Revision ${t.revision}, ${t.problem ? 'not sent' : 'sent now'}`, esc(signed(t)) + (t.edited || t.problem ? '' : `${signed(t) ? ' · ' : ''}the default`)) : row('The default, sent now', 'Never edited'))
      + t.history.map(h => row(h.revision ? `Revision ${h.revision}` : 'Before the first edit', esc(signed(h)) + isDef(h), h.revision)).join('')
      + (t.history.length ? '<p class="small">The last ten are kept. Restoring one adds a revision.</p>' : ''));
    const sum = f => [...this.texts.values()].filter(f).reduce((s, x) => s + x.bytes, 0);
    put($('#a-held'), [['Instructions', x => x.kind === 'instructions'], ['Tools and arguments', x => x.kind === 'tool' || x.kind === 'argument'], ['Prompt, when asked for', x => x.kind === 'prompt']].map(([l, f]) => `<dt>${l}</dt><dd>${fmtBytes(sum(f))}</dd>`).join(''));
  },
  drawList() {
    if (!$('#a-list')) return;
    const f = this.filter.trim().toLowerCase(), all = [...this.texts.values()], narrow = !!f || this.editedOnly, cur = S.route.name || this.text?.name;
    const keep = t => (!f || t.name.toLowerCase().includes(f)) && (!this.editedOnly || t.edited || t.problem || this.drafts.has(t.name));
    const order = { instructions: 0, prompt: 1 }, rows = [];
    all.sort((a, b) => (order[a.kind] ?? 2) - (order[b.kind] ?? 2) || (a.name < b.name ? -1 : 1));
    for (const t of all) {
      const at = t.name.split('.'), tool = at.slice(0, 2).join('.'), arg = t.kind === 'argument', kids = t.kind === 'tool' ? all.filter(x => x.name.startsWith(`${t.name}.`)) : [];
      if (narrow ? !keep(t) && !kids.some(keep) : arg && !this.open.has(tool)) continue;
      const wide = narrow || this.open.has(t.name), within = wide ? 0 : kids.filter(x => x.edited).length;
      const [mark, warn] = this.drafts.has(t.name) ? ['unsaved', 1] : t.problem ? ['not sent', 1] : t.default_changed ? ['default changed', 1] : t.edited ? ['edited', 0] : within ? [`${within} edited`, 0] : [];
      rows.push(`<button class="tx d${arg ? Math.min(at.length - 2, 3) : 0}${t.name === cur ? ' cur' : ''}" data-act="a-pick" data-name="${esc(t.name)}" title="${esc(t.name)}" ${t.name === cur ? 'aria-current="true"' : ''} ${kids.length ? `aria-expanded="${wide}"` : ''}><span class="cv">${kids.length ? (wide ? ICON.down : ICON.right) : ''}</span><span class="nm">${esc(arg ? at.slice(2).join('.') : at.slice(1).join('.') || t.name)}</span>${t.kind === 'prompt' ? '<span class="small">prompt</span>' : ''}${mark ? `<span class="ed${warn ? ' w' : ''}">${mark}</span>` : ''}<span class="small num">${fmtBytes(t.bytes)}</span></button>`);
    }
    const had = document.activeElement?.closest?.('#a-list .tx')?.dataset.name;
    put($('#a-list'), rows.join('') || '<div class="side-empty">No text matches.</div>');
    if (had) [...document.querySelectorAll('#a-list .tx')].find(e => e.dataset.name === had)?.focus({ preventScroll: true });
    $('#a-edited').classList.toggle('on', this.editedOnly); $('#a-edited').setAttribute('aria-pressed', this.editedOnly);
  },
  pick(name) {
    const kids = [...this.texts.keys()].some(n => n.startsWith(`${name}.`)), here = this.text?.name === name;
    if (kids) { if (here && this.open.has(name)) this.open.delete(name); else this.open.add(name); }
    if (here) this.drawList(); else { this.mode = 'edit'; go({ page: 'agents', tab: 'texts', name }); }
  },
  async change(method, body) {
    const { name, revision } = this.text;
    if (this.busy) return;
    this.busy = true; this.sync();
    const r = await api(method, `/_mcp/texts/${enc(name)}`, body, { 'If-Match': String(revision) });
    this.busy = false;
    if (r.ok) this.drafts.delete(name);
    if (!$('#a-text') || this.text?.name !== name) { if (r.ok) this.texts.set(name, { ...this.texts.get(name), ...view(r.data) }); this.count(); return; }
    this.said = r.ok ? { of: name, html: saidOf(r, $('#a-flash')) } : { of: name, error: notSaved(r) };
    if (r.ok || r.status === 412) await this.read(name); else this.sync();
  },

  // ---------- answers
  // What is set here, as edited; else what is set for all indexes; else the node's default.
  own(n) { return this.shapeDrafts.get(n) ?? this.shapes.get(n)?.shape ?? {}; },
  of(n, k) {
    const own = this.own(n)[k], all = n === EVERY || k === 'fields' ? undefined : this.own(EVERY)[k];
    return own !== undefined ? [own, 'here'] : all !== undefined ? [all, 'all'] : [this.defaults[k] ?? (k === 'note' ? '' : null), 'default'];
  },
  async showAnswers() {
    if (!$('#s-rows')) {
      $('#a-body').innerHTML = `<div class="results"><section class="card tpanel answers"><h2><span>What an index answers when the call does not say</span><span class="small"><span class="own">set here</span> · from all indexes, or the default</span></h2><div class="tbox"><table class="at"><thead><tr><th>Index</th><th>Fields of a hit</th><th class="r">Hits</th><th class="r">Characters</th><th>Note</th><th>Hints</th></tr></thead><tbody id="s-rows"></tbody></table></div></section>
        <section class="card pv"><h2><span id="t-title"></span><span class="small" id="t-state"></span></h2><form class="tryq" id="t-form" autocomplete="off"><input class="field mono grow" id="t-q" spellcheck="false" aria-label="Query to try"><button class="btn" type="submit">Run</button></form><div class="cmp" id="t-cmp"></div><div class="tbox" id="t-out"></div></section></div>
        <section class="apanel" id="s-panel" aria-label="Settings"></section>`;
      $('#t-form').addEventListener('submit', e => { e.preventDefault(); this.query = $('#t-q').value.trim() || '*'; this.tryIt(); });
      $('#t-q').value = this.query;
      this.shape = null;
    }
    const names = [EVERY, ...S.indexes.map(i => i.name)], n = names.includes(S.route.index) || this.shapes.has(S.route.index) ? S.route.index : EVERY;
    if (this.shape?.index === n) { this.heads(); this.drawRows(); return; }
    this.said = null; $('#a-flash').textContent = '';
    await this.readShape(n);
  },
  async readShape(n) {
    const seq = ++this.seq, r = await api('GET', `/_mcp/shapes/${enc(n)}`);
    if (seq !== this.seq || !$('#s-panel')) return;
    if (!r.ok) { $('#s-panel').innerHTML = notice('The settings could not be read.', esc(errorOf(r)), 'bad'); return; }
    this.shape = r.data; this.shapes.set(n, r.data);
    if (sameJson(this.shapeDrafts.get(n), r.data.shape)) this.shapeDrafts.delete(n);
    this.drawPanel(); this.drawRows(); this.heads(); this.tryIt();
  },
  drawRows() {
    if (!$('#s-rows')) return;
    const known = new Set(S.indexes.map(i => i.name)), extra = [...this.shapes.values()].filter(s => s.index !== EVERY && !known.has(s.index) && Object.keys(s.shape).length).map(s => s.index);
    const had = document.activeElement?.closest?.('#s-rows') && document.activeElement.dataset.n;
    put($('#s-rows'), [EVERY, ...known, ...extra].map(n => {
      const cell = (k, say, r = '') => { const [v, from] = this.of(n, k), t = say(v); return `<td class="${r}${from === 'here' ? '' : ' inh'}" title="${esc(t)}">${esc(t)}</td>`; };
      const mark = this.shapeDrafts.has(n) ? '<span class="ed w">unsaved</span>' : extra.includes(n) ? '<span class="ed w">no such index</span>' : '';
      return `<tr class="${n === this.shape?.index ? 'cur' : ''}" data-act="s-pick" data-n="${esc(n)}"><td><button class="rowbtn" data-act="s-pick" data-n="${esc(n)}" title="${n === EVERY ? '' : esc(n)}">${n === EVERY ? 'All indexes' : esc(n)}</button>${mark}</td>${n === EVERY ? '<td class="inh">set on each index</td>' : cell('fields', v => (v ? v.join(', ') : 'whole documents'))}${cell('limit', fmtNum, 'r')}${cell('chars', v => (v == null ? 'all' : fmtNum(v)), 'r')}${cell('note', v => v || 'none')}${cell('hints', v => (v ? 'sent' : 'left out'))}</tr>`;
    }).join(''));
    if (had) [...document.querySelectorAll('#s-rows .rowbtn')].find(e => e.dataset.n === had)?.focus({ preventScroll: true });
  },
  drawPanel() {
    const n = this.shape.index, all = n === EVERY;
    const head = (label, k, id) => `<div class="lh">${id ? `<label for="${id}">${label}</label>` : `<b>${label}</b>`}<span class="small" id="s-from-${k}"></span><button class="link-btn" id="s-un-${k}" data-act="s-unset" data-k="${k}">${k === 'fields' ? 'Whole documents' : all ? 'Use the default' : 'Use the one for all'}</button></div>`;
    $('#s-panel').innerHTML = `<div class="eh"><h2>${all ? 'All indexes' : esc(n)}</h2><span class="small" id="s-rev"></span><button class="btn" id="s-discard" data-act="s-discard">Discard</button><button class="btn" id="s-save" data-act="s-save">Save</button></div>
      <div class="ab"><div class="said" id="s-said"></div>
      <div class="sr">${head('Fields of a hit', 'fields')}${all ? '<p class="muted">Set on an index: each has fields of its own.</p>' : '<div class="fchips" id="s-chips"></div><select class="field" id="s-add" aria-label="Add a field"></select>'}</div>
      <div class="sr">${head('Hits', 'limit', 's-limit')}<input class="field" id="s-limit" inputmode="numeric"></div>
      <div class="sr">${head('Characters kept of a long string', 'chars', 's-chars')}<input class="field" id="s-chars" inputmode="numeric"></div>
      <div class="sr">${head('Note sent with the answers', 'note', 's-note')}<textarea class="field" id="s-note"></textarea></div>
      <div class="sr">${head('Operator and tokenizer hints', 'hints')}<div class="seg" id="s-hints"></div></div>
      <p class="small">A call that names its own fields, hits or characters is answered as it asks. This is not access control.</p>
      <div class="lh"><b class="grow">History</b><button class="btn" id="s-reset" data-act="s-reset">Set nothing here</button></div><div id="s-hist"></div></div>`;
    for (const k of ['limit', 'chars']) $(`#s-${k}`).addEventListener('input', e => { const v = e.target.value.replace(/\D/g, ''); if (v !== e.target.value) e.target.value = v; this.set(k, v ? Number(v) : undefined); });
    $('#s-note').addEventListener('input', e => this.set('note', e.target.value));
    $('#s-add')?.addEventListener('change', e => { if (e.target.value) this.set('fields', [...(this.own(n).fields || []), e.target.value]); });
    this.fill(); this.syncShape();
  },
  fill() { const s = this.own(this.shape.index); for (const k of ['limit', 'chars', 'note']) $(`#s-${k}`).value = s[k] ?? ''; },
  set(k, v) {
    const n = this.shape.index, s = { ...this.own(n) };
    if (v === undefined) delete s[k]; else s[k] = v;
    // In the order the node writes them, so the same settings compare equal.
    const next = Object.fromEntries(['fields', 'limit', 'chars', 'note', 'hints'].filter(x => s[x] !== undefined).map(x => [x, s[x]]));
    if (sameJson(next, this.shape.shape)) this.shapeDrafts.delete(n); else this.shapeDrafts.set(n, next);
    this.said = null; $('#a-flash').textContent = '';
    this.syncShape(); this.drawRows(); this.count();
    clearTimeout(this.tryTimer); this.tryTimer = setTimeout(() => this.tryIt(), 400);
  },
  syncShape() {
    const n = this.shape.index, all = n === EVERY, s = this.own(n), dirty = this.shapeDrafts.has(n), t = this.shape, set = Object.keys(t.shape).length > 0;
    const src = { here: 'set here', all: 'from all indexes', default: 'the default' }, say = { limit: fmtNum, chars: v => (v == null ? 'all of it' : fmtNum(v)), note: v => v || 'none' };
    for (const k of ['fields', 'limit', 'chars', 'note', 'hints']) {
      const [v, from] = this.of(n, k);
      $(`#s-from-${k}`).textContent = all && k === 'fields' ? '' : src[from];
      $(`#s-un-${k}`).classList.toggle('hidden', s[k] === undefined || k === 'hints');
      if (say[k]) {
        const under = all || this.own(EVERY)[k] === undefined ? [this.defaults[k] ?? (k === 'note' ? '' : null), 'the default'] : [this.own(EVERY)[k], 'from all indexes'];
        $(`#s-${k}`).placeholder = from === 'here' && k === 'note' && !v ? 'no note here' : `${say[k](under[0])}, ${under[1]}`;
      }
    }
    if (!all) {
      const fields = s.fields || [], had = document.activeElement?.closest?.('#s-chips button')?.dataset;
      put($('#s-chips'), fields.map((f, i) => `<span class="fc">${esc(f)}<button data-act="s-left" data-i="${i}" title="Move left" aria-label="Move ${esc(f)} left" ${i ? '' : 'disabled'}>${ICON.left}</button><button data-act="s-drop" data-i="${i}" title="Remove" aria-label="Remove ${esc(f)}">${ICON.x}</button></span>`).join(''));
      if (had) ($(`#s-chips [data-act="${had.act}"][data-i="${Math.max(0, had.act === 's-left' ? had.i - 1 : Math.min(had.i, fields.length - 1))}"]:not(:disabled)`) || $('#s-chips button:not(:disabled)') || $('#s-add')).focus();
      const rest = (idxByName(n)?.fields || []).filter(f => !f.ghost && !f.returned_as && !fields.includes(f.name));
      put($('#s-add'), `<option value="">${fields.length ? 'Add a field, as the last column…' : 'Add a field…'}</option>${rest.map(f => `<option>${esc(f.name)}</option>`).join('')}`); $('#s-add').value = '';
    }
    put($('#s-hints'), [[undefined, all ? 'The default' : 'As for all'], [true, 'Send'], [false, 'Leave out']].map(([v, l], i) => `<button data-act="s-hint" data-i="${i}" class="${s.hints === v ? 'on' : ''}" aria-pressed="${s.hints === v}">${l}</button>`).join(''));
    const off = (id, no) => { $(id).disabled = no; };
    off('#s-save', this.busy || !dirty); off('#s-discard', this.busy || !dirty); off('#s-reset', this.busy || dirty || !(set || t.problem));
    $('#s-save').classList.toggle('primary', dirty && !this.busy);
    $('#s-rev').textContent = dirty ? 'unsaved' : t.revision ? `revision ${t.revision}` : 'nothing set';
    const said = this.said?.of === n ? this.said : null;
    put($('#s-said'), (t.problem ? notice('This is not in effect.', esc(t.problem), 'bad') : '') + (said?.error || '') + (said?.html || (dirty ? '' : (t.warnings || []).map(w => notice('Look at this again:', esc(w))).join(''))));
    const row = (title, sub, rev) => `<div class="hr"><div class="grow"><b>${title}</b><div class="small">${sub}</div></div>${rev == null ? '' : `<button class="btn" data-act="s-restore" data-r="${rev}" ${this.busy || dirty ? 'disabled' : ''}>Restore</button>`}</div>`;
    const what = x => Object.keys(x).join(', ') || 'nothing set';
    put($('#s-hist'), row(t.revision ? `Revision ${t.revision}, in effect` : 'Nothing set here', [esc(signed(t)), t.revision ? what(t.shape) : ''].filter(Boolean).join(' · '))
      + t.history.map(h => row(h.revision ? `Revision ${h.revision}` : 'Before the first', [esc(signed(h)), what(h.shape || {})].filter(Boolean).join(' · '), h.revision)).join(''));
  },
  async changeShape(method, body) {
    const { index: n, revision } = this.shape;
    if (this.busy) return;
    this.busy = true; this.syncShape();
    const r = await api(method, `/_mcp/shapes/${enc(n)}`, body, { 'If-Match': String(revision) });
    this.busy = false;
    if (r.ok) this.shapeDrafts.delete(n);
    if (!$('#s-panel') || this.shape?.index !== n) { if (r.ok) this.shapes.set(n, r.data); this.count(); return; }
    this.said = r.ok ? { of: n, html: saidOf(r, $('#a-flash')) } : { of: n, error: notSaved(r) };
    if (r.ok || r.status === 412) await this.readShape(n); else this.syncShape();
  },

  // ---------- the example: the search tool itself, called as an agent would
  async call(args) {
    const r = await api('POST', '/mcp', { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'search_index', arguments: args } }, { Accept: 'application/json, text/event-stream', 'MCP-Protocol-Version': '2025-06-18' });
    const text = r.data?.result?.content?.[0]?.text;
    if (!r.ok || text == null) return { error: r.data?.error?.message || errorOf(r) };
    if (r.data.result.isError) return { error: text };
    try { return { bytes: bytesOf(text), data: parseJson(text) }; } catch { return { error: 'The answer could not be read.' }; }
  },
  example() {
    if (this.shape.index !== EVERY) return this.shape.index;
    const free = S.indexes.filter(i => i.document_count);
    return (free.find(i => !Object.keys(this.own(i.name)).length) || free[0])?.name;
  },
  async tryIt() {
    if (!$('#t-out') || !this.shape) return;
    const seq = ++this.trySeq, n = this.example(), dirty = this.shapeDrafts.has(n) || this.shapeDrafts.has(EVERY);
    clearTimeout(this.tryTimer);
    if (!n || !idxByName(n)) { $('#t-title').textContent = 'What an agent gets'; $('#t-state').textContent = ''; put($('#t-cmp'), ''); put($('#t-out'), `<div class="empty">${n ? 'There is no such index to try it on.' : 'There is no document to try it on.'}</div>`); return; }
    const eff = k => this.of(n, k)[0], bare = { index: n, query: this.query };
    $('#t-title').textContent = `What an agent gets from ${n}`;
    $('#t-state').textContent = [this.shape.index === EVERY && !Object.keys(this.own(n)).length ? 'which has nothing of its own' : '', dirty ? 'with your unsaved changes' : 'as it is now'].filter(Boolean).join(' · ');
    $('#t-out').classList.add('busy');
    // Saved settings are left to the node to apply; edited ones are asked for by name.
    const [whole, set] = await Promise.all([this.call({ ...bare, fields: ['*'], limit: this.defaults.limit, chars: WHOLE }),
      this.call(dirty ? { ...bare, fields: eff('fields') || ['*'], limit: eff('limit'), chars: eff('chars') ?? WHOLE } : bare)]);
    if (seq !== this.trySeq || !$('#t-out')) return;
    $('#t-out').classList.remove('busy');
    if (set.error || whole.error) { put($('#t-cmp'), ''); put($('#t-out'), notice('The search was refused.', esc(set.error || whole.error), 'bad')); return; }
    const hits = x => plural((x.data.rows || x.data.hits || []).length, 'hit'), top = Math.max(whole.bytes, set.bytes), note = dirty ? eff('note') : set.data.note;
    const line = (l, x, c) => `<span>${l}</span><div><span class="bx ${c}" data-w="${(x.bytes / top) * 100}"></span></div><span class="num r">${fmtBytes(x.bytes)} · ${hits(x)}</span>`;
    put($('#t-cmp'), line('Whole documents', whole, 'sd') + line('With these settings', set, 'sx') + (note ? `<span class="small">note</span><span class="small two">${esc(note)}</span>` : ''));
    const { columns, rows } = set.data, show = v => (v == null ? '<span class="nil">—</span>' : esc(Array.isArray(v) ? v.join(', ') : typeof v === 'object' ? toJson(v) : String(v)));
    put($('#t-out'), columns ? `<table><thead><tr>${columns.map(c => `<th>${esc(c)}</th>`).join('')}</tr></thead><tbody>${rows.map(r => `<tr>${r.map(v => `<td>${show(v)}</td>`).join('')}</tr>`).join('')}</tbody></table>${rows.length ? '' : '<div class="empty">No document matches this query.</div>'}`
      : `<pre class="json">${jsonHtml({ ...set.data, hits: (set.data.hits || []).slice(0, 5) })}</pre>${(set.data.hits || []).length > 5 ? `<p class="small more">The first 5 of ${hits(set)} are shown.</p>` : ''}`);
  },
};
// The part of a text's or a change's answer that the listing holds.
function view(d) { const { name, kind, edited, revision, bytes, max_bytes, default_changed, edited_at, edited_by, problem } = d; return { name, kind, edited, revision, bytes, max_bytes, default_changed, edited_at, edited_by, problem }; }

Object.assign(ACTS, {
  'a-pick': el => agents.pick(el.dataset.name),
  'a-edited': () => { agents.editedOnly = !agents.editedOnly; agents.drawList(); },
  'a-mode': el => { agents.mode = el.dataset.m; agents.sync(); },
  'a-compare': el => { agents.mode = 'diff'; agents.against = 'default'; if (agents.text?.name === el.dataset.name) agents.sync(); else go({ page: 'agents', tab: 'texts', name: el.dataset.name }); },
  'a-put': el => { if (!agents.text || agents.busy) return; agents.mode = 'edit'; agents.sync(); const t = $('#a-text'); t.focus(); t.setRangeText(el.dataset.p, t.selectionStart, t.selectionEnd, 'end'); agents.typed(); },
  'a-save': () => agents.change('PUT', { text: agents.draft() }),
  'a-discard': () => { agents.drafts.delete(agents.text.name); agents.said = null; $('#a-text').value = agents.saved(); agents.sync(); agents.drawList(); agents.count(); },
  'a-reset': () => agents.change('DELETE'),
  'a-restore': el => agents.change('PUT', { restore: Number(el.dataset.r) }),
  's-pick': el => go({ page: 'agents', tab: 'answers', index: el.dataset.n }),
  's-unset': el => { agents.set(el.dataset.k, undefined); agents.fill(); $(`#s-${el.dataset.k === 'fields' ? 'add' : el.dataset.k}`).focus(); },
  's-left': el => { const i = +el.dataset.i, f = [...agents.own(agents.shape.index).fields]; [f[i - 1], f[i]] = [f[i], f[i - 1]]; agents.set('fields', f); },
  's-drop': el => { const f = agents.own(agents.shape.index).fields.filter((x, i) => i !== +el.dataset.i); agents.set('fields', f.length ? f : undefined); },
  's-hint': el => { const i = +el.dataset.i; agents.set('hints', [undefined, true, false][i]); $(`#s-hints [data-i="${i}"]`).focus(); },
  's-save': () => agents.changeShape('PUT', { shape: agents.own(agents.shape.index) }),
  's-discard': () => { agents.shapeDrafts.delete(agents.shape.index); agents.said = null; agents.fill(); agents.syncShape(); agents.drawRows(); agents.count(); agents.tryIt(); },
  's-reset': () => agents.changeShape('DELETE'),
  's-restore': el => agents.changeShape('PUT', { restore: Number(el.dataset.r) }),
});
document.addEventListener('keydown', e => {
  if (!(e.metaKey || e.ctrlKey) || e.key !== 's' || S.route.page !== 'agents') return;
  e.preventDefault();
  $(S.route.tab === 'answers' ? '#s-save' : '#a-save')?.click();
});
// Leaving the page takes what was typed and not saved with it, so the browser asks first.
window.addEventListener('beforeunload', e => { if (agents.unsaved()) e.preventDefault(); });
