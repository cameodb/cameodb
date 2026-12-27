// The WebUI page: the files Studio is made of, and those an admin changed (`/_studio/files`).
// `custom.css` is edited here; the others are pulled into a folder and pushed, with `cameodb studio`.
// None of them is loaded by the Console, so what is changed badly is mended here.
'use strict';

const CUSTOM = 'custom.css';
const PICTURE = /\.(png|ico)$/;
// Of a file that is not text, `content` is an object.
const isText = f => typeof f?.content === 'string';
const noLastBreak = s => s.replace(/\n$/, '');

const files = {
  seq: 0, busy: false, refused: null, data: null, own: null, name: '', mode: 'edit',
  draft: null,             // `custom.css` as typed and not saved
  said: null, sheet: null,

  // ---------- reading
  async load() {
    const r = await api('GET', '/_studio/files?content=changed');
    this.refused = r.ok ? null : r;
    if (!r.ok) return false;
    this.data = r.data;
    // What a changed file is compared with. The others came as they are.
    if (r.data.files.some(f => f.changed && f.built_in) && this.own?.fingerprint !== r.data.fingerprint) {
      const own = await api('GET', '/_studio/files?content=built_in');
      this.own = own.ok ? { fingerprint: own.data.fingerprint, files: new Map(own.data.files.map(f => [f.name, f])) } : null;
    }
    if (this.draft === this.saved()) this.draft = null;
    this.preview();
    this.count();
    return true;
  },
  // For the sidebar, before the page is opened.
  async peek() {
    if (this.data || this.refused) return;
    const r = await api('GET', '/_studio/files');
    if (!this.data) { if (r.ok) this.data = r.data; else this.refused = r; this.count(); }
  },
  forget() { this.leave(); this.data = this.refused = this.said = null; this.count(); },
  drop() { this.draft = null; this.preview(); this.count(); },
  leave() { this.seq++; this.preview(); },
  unsaved() { return this.draft == null ? 0 : 1; },
  count() {
    const n = this.data?.files.filter(f => f.changed).length || 0, off = this.data?.served === false;
    $('#webui-n').textContent = this.draft != null ? 'unsaved' : off ? 'not served' : n ? `${fmtNum(n)} changed` : '';
    $('#webui-n').classList.toggle('w', off);
  },
  file(name) { return this.data.files.find(f => f.name === name); },
  saved() { return this.file(CUSTOM)?.content ?? ''; },
  editing() { return this.name === CUSTOM && this.data.served !== false; },

  // ---------- the page
  async show() {
    title('WebUI');
    if (S.rendered !== 'webui') {
      this.leave(); S.rendered = 'webui'; this.said = null; this.name = '';
      $('#main').innerHTML = `<div class="page"><header class="nh"><h1>Studio's web interface</h1><span class="small id">The files Studio is made of. ${clustered() ? 'Every' : 'The'} node serves a changed one in place of the one it came with</span><span class="small num" id="f-flash" role="status"></span></header>
        <div id="f-state"><div class="empty">Loading…</div></div></div>`;
      const seq = ++this.seq, ok = await this.load();
      if (seq !== this.seq) return;
      if (!ok) return this.explain();
      $('#f-state').insertAdjacentHTML('afterend', `<div class="work"><div class="lcol"><section class="card flist"><h2><span>Files</span><span class="small num" id="f-n"></span></h2><div id="f-list"></div></section>
          <section class="card fhist"><h2>History</h2><div class="in" id="f-hist"></div></section></div>
        <section class="edit"><div class="eh"><h2 id="f-name"></h2><span class="small" id="f-kind"></span><button class="btn" id="f-discard" data-act="f-discard">Discard</button><button class="btn" id="f-save" data-act="f-save">Save</button></div>
          <div class="et"><button id="f-m-edit" data-act="f-mode" data-m="edit"></button><button id="f-m-diff" data-act="f-mode" data-m="diff"></button><span class="small num" id="f-lines"></span></div>
          <div class="onote" id="f-note"></div>
          <div class="src nums" id="f-src"><pre class="hl" id="f-code" aria-hidden="true"></pre><textarea class="ta" id="f-text" spellcheck="false" aria-label="${CUSTOM}"></textarea></div><pre class="whole hl" id="f-whole" tabindex="0"></pre><div class="df" id="f-diff" tabindex="0" aria-label="Comparison"></div>
          <div class="said" id="f-said"></div><div class="ef" id="f-foot"><span class="small num grow" id="f-size"></span><span class="small">Shown in this window as you type, and in everyone's Studio once saved</span></div></section></div>
        <div class="card connect" id="f-cmds"></div>`);
      $('#f-text').addEventListener('input', () => this.typed());
      editorKeys($('#f-text'), true);
    }
    if (this.refused || !$('#f-list')) return;
    const name = this.file(S.route.file) ? S.route.file : this.file(CUSTOM) ? CUSTOM : this.data.files[0].name;
    if (name !== this.name) { this.name = name; this.mode = this.file(name).changed && name !== CUSTOM ? 'diff' : 'edit'; if (this.said?.error) this.said = null; $('#f-text').value = this.draft ?? this.saved(); }
    this.sync();
    for (const id of ['#f-src', '#f-whole', '#f-diff']) $(id).scrollTop = 0;
  },
  explain() {
    const r = this.refused, [title, say] = r.status === 404 ? ['Studio is off on this node', 'It is turned on by <span class="mono">[studio] enabled = true</span> in its configuration.'] : ['The node did not answer', esc(errorOf(r))];
    $('#f-state').innerHTML = `<div class="empty"><b>${title}</b>${say}</div>`;
  },

  // ---------- `custom.css`, typed
  typed() {
    const v = $('#f-text').value;
    this.draft = v === this.saved() ? null : v;
    this.said = null; $('#f-flash').textContent = '';
    this.preview(); this.sync();
  },
  // What is typed is put on in this window while the page is open: the two share their colours and
  // most of their shapes. What is saved is Studio's alone.
  preview() {
    if (this.draft == null || S.route.page !== 'webui') { document.adoptedStyleSheets = []; return; }
    this.sheet ??= new CSSStyleSheet({ baseURL: new URL('studio/', BASE).href });
    this.sheet.replaceSync(this.draft);
    document.adoptedStyleSheets = [this.sheet];
  },
  // All the changed files with `custom.css` as typed. Without a rule in it, it is the node's own.
  asTyped() {
    const files = Object.fromEntries(this.data.files.filter(f => f.changed && f.name !== CUSTOM).map(f => [f.name, f.content]));
    if (this.draft.trim()) files[CUSTOM] = this.draft;
    return { files, fingerprint: this.data.fingerprint };
  },
  async change(method, body, saves = false) {
    if (this.busy) return;
    this.busy = true; this.sync();
    const r = await api(method, '/_studio/files', body, { 'If-Match': String(this.data.revision) });
    this.busy = false;
    if (r.ok && saves) this.draft = null;
    // Read again for what the files hold; also where somebody else, or an upgrade, was first.
    if ((r.ok || r.status === 412 || r.status === 409) && this.data) await this.load();
    this.count();
    if (!$('#f-list') || !this.data) return;
    if (this.refused) { this.refused = null; $('#f-flash').textContent = ''; this.said = { error: notice('What is served now could not be read.', 'Reload this page.', 'bad') }; }
    else this.said = r.ok ? { html: saidOf(r, $('#f-flash')) } : { error: r.status === 409 ? notice('It was not saved: the node was upgraded since you opened this.', 'Look at the files again, then save.') : r.status === 412 && this.draft == null ? notice('This was changed since you opened it.', 'These are the files as they are now.') : notSaved(r) };
    if (!this.file(this.name)) return go({ page: 'webui', file: '' }, { quiet: true });
    if (r.ok && this.name !== CUSTOM) this.mode = this.file(this.name).changed ? 'diff' : 'edit';
    if (this.draft == null) $('#f-text').value = this.saved();
    this.sync();
  },

  // ---------- drawing
  sync() {
    if (!$('#f-list') || !this.data) return;
    const d = this.data, changed = d.files.filter(f => f.changed), n = changed.length, off = d.served === false, dirty = this.draft != null;
    const wait = dirty ? 'Save or discard what you typed first' : '', stop = this.busy || dirty ? 'disabled' : '';
    this.drawState(changed, off, stop, wait);
    $('#f-n').textContent = fmtNum(d.files.length);
    const had = document.activeElement?.closest?.('#f-list .tx')?.dataset.name;
    put($('#f-list'), [...d.files].sort((a, b) => b.changed - a.changed || (a.name < b.name ? -1 : 1)).map(f => {
      const mark = f.name === CUSTOM && dirty ? 'unsaved' : f.changed ? (f.built_in ? 'changed' : 'added') : '';
      return `<button class="tx${f.name === this.name ? ' cur' : ''}" data-act="f-pick" data-name="${esc(f.name)}" ${f.name === this.name ? 'aria-current="true"' : ''}><span class="nm">${esc(f.name)}</span>${mark ? `<span class="ed${off || mark === 'unsaved' ? ' w' : ''}">${mark}</span>` : ''}<span class="small num">${fmtBytes(f.bytes)}</span></button>`;
    }).join(''));
    if (had) [...document.querySelectorAll('#f-list .tx')].find(e => e.dataset.name === had)?.focus({ preventScroll: true });
    const row = (title, e, names, rev) => `<div class="hr"><div class="grow"><b>${title}</b><div class="small">${esc(signed(e))}</div><div class="fs">${esc(names)}</div></div>${rev == null ? '' : `<button class="btn" data-act="f-restore" data-r="${rev}" ${stop} title="${wait}">Restore</button>`}</div>`;
    const list = names => names.join(', ') || 'the node\'s own files';
    put($('#f-hist'), (d.revision ? row(`Revision ${d.revision}, ${off ? 'kept, not served' : 'served now'}`, d, list(changed.map(f => f.name))) : '<div class="hr"><div class="grow"><b>The node\'s own files</b><div class="small">Never changed</div></div></div>')
      + d.history.map(h => row(`Revision ${h.revision}`, h, list(h.files), h.revision)).join('') + (d.history.length ? '<p class="small">The last ten are kept. Restoring one adds a revision.</p>' : ''));
    this.drawFile(off, dirty);
    // The client takes a path of the node's own for a folder only with its last slash.
    const to = BASE.pathname === '/' ? NODE : BASE.href;
    const key = auth.key ? ', with an admin key in CAMEODB_API_KEY' : '', upgraded = d.why_not === 'upgraded';
    put($('#f-cmds'), commandHtml(upgraded ? `Take this version's files${key}` : `Take the files into a folder, and change them there${key}`, `cameodb studio pull ${upgraded ? 'new --built-in' : 'look'} -c ${to}`)
      + commandHtml(upgraded ? 'Put your changes into them, then send them' : `Send the folder back${clustered() ? ', to every node' : ''}`, `cameodb studio push ${upgraded ? 'new' : 'look'} -c ${to}`));
    this.count();
  },
  drawState(changed, off, stop, wait) {
    const d = this.data, n = changed.length, are = n === 1 ? 'is' : 'are', them = n === 1 ? 'it' : 'them';
    // As the node counts them: what is not text is kept in base64.
    const size = changed.reduce((s, f) => s + (isText(f) ? f.bytes : Math.ceil(f.bytes / 3) * 4), 0);
    const meta = [`Revision ${d.revision}`, signed(d), n && `${fmtBytes(size)} of ${fmtBytes(d.max_bytes)}`].filter(Boolean).map(esc).join(' · ');
    const reset = `<button class="btn" data-act="f-reset" ${stop} title="${wait}">Reset to built-in</button>`;
    const accept = `<button class="btn" data-act="f-accept" ${stop} title="${wait}">Serve ${them} as ${n === 1 ? 'it is' : 'they are'}</button>`;
    const kept = `${plural(n, 'changed file')} ${are} kept and not served`;
    const why = {
      upgraded: [`${kept}: the upgrade brought other Studio files.`, `${n === 1 ? 'It was' : 'They were'} made for the ones before. Put your changes into this version's files with the commands below, or serve ${them} as ${n === 1 ? 'it is' : 'they are'}.`],
      made_without_key: [`${kept}: ${n === 1 ? 'it was' : 'they were'} made without a key.`, `This node asks for keys now, and a script in ${them} would run with the key of everyone who opens Studio. Look at ${them}, and serve ${them} if ${n === 1 ? 'it is' : 'they are'} yours.`],
      problem: [`${kept}: this version of the node cannot serve ${them}.`, esc(d.problem || '')],
    }[d.why_not];
    put($('#f-state'), (off ? `<div class="alert"><div class="grow"><b>${why?.[0] ?? `${kept}.`}</b> ${why?.[1] ?? esc(d.problem || '')}<div class="small num">${meta}</div></div>${d.why_not === 'problem' ? '' : accept}${reset}</div>`
      : n ? `<div class="card state"><span class="dot green"></span><b>${plural(n, 'changed file')} ${are} served</b><span class="small num grow">${meta}</span>${reset}</div>`
        : `<div class="card state"><span class="dot"></span><b>Nothing is changed</b><span class="small grow">A change of looks goes in ${CUSTOM}, which is loaded last and stays through upgrades.</span></div>`));
  },
  drawFile(off, dirty) {
    const f = this.file(this.name), edits = this.editing(), custom = this.name === CUSTOM, own = this.own?.files.get(f.name), mine = edits && dirty;
    // What was typed is set against what is saved; a saved change against the node's own.
    const base = mine ? this.saved() : f.changed && isText(own) ? own.content : null, text = mine ? this.draft : f.content, can = base != null && isText(f), diff = can && this.mode === 'diff';
    $('#f-name').textContent = f.name;
    $('#f-kind').textContent = !f.changed ? 'As the node came with it' : f.built_in ? (off ? 'Kept, and not served' : 'Served in place of the node\'s own') : off ? 'Added, and not served' : 'Added to the node\'s own';
    for (const id of ['#f-discard', '#f-save']) $(id).classList.toggle('hidden', !edits);
    const past = edits && dirty && this.sizeAsTyped() > this.data.max_bytes;
    $('#f-discard').disabled = this.busy || !dirty; $('#f-save').disabled = this.busy || !dirty || past;
    $('#f-save').classList.toggle('primary', !$('#f-save').disabled);
    $('#f-m-edit').textContent = edits ? 'Edit' : 'File';
    $('#f-m-diff').textContent = `Compare with ${mine ? 'what is saved' : off ? 'this version\'s' : 'the node\'s own'}`;
    $('#f-m-diff').classList.toggle('hidden', !can);
    for (const [id, on] of [['#f-m-edit', !diff], ['#f-m-diff', diff]]) { $(id).classList.toggle('on', on); $(id).setAttribute('aria-pressed', on); }
    if (can) { const runs = linesBetween(noLastBreak(base), noLastBreak(text)), c = s => runs.filter(x => x[0] === s).length; $('#f-lines').textContent = `−${c('-')} +${c('+')} lines`; } else $('#f-lines').textContent = '';
    const note = custom && off ? 'It can be edited here once the kept files are served or reset.' : diff && this.data.why_not === 'upgraded' ? 'Lines marked − are in this version only, lines marked + in yours only. What the upgrade changed shows here beside your own changes.' : '';
    $('#f-note').textContent = note; $('#f-note').classList.toggle('hidden', !note);
    if (edits) showCode($('#f-code'), mine ? this.draft : f.content, kindOf(CUSTOM));
    $('#f-src').classList.toggle('hidden', !edits || diff); $('#f-text').readOnly = this.busy;
    $('#f-whole').classList.toggle('hidden', edits || diff); $('#f-diff').classList.toggle('hidden', !diff);
    if (diff) put($('#f-diff'), compareHtml(noLastBreak(base), noLastBreak(text), { around: 3, kind: kindOf(f.name) }));
    if (!edits && !diff) {
      $('#f-whole').classList.toggle('nums', isText(f));
      if (isText(f)) showCode($('#f-whole'), noLastBreak(f.content), kindOf(f.name));
      else put($('#f-whole'), PICTURE.test(f.name) && !(f.changed && off) ? `<img alt="${esc(f.name)}" src="${esc(new URL(`studio/${enc(f.name)}?${this.data.revision}`, BASE).href)}">` : '<span class="small">Not text, so it is not shown here.</span>');
    }
    $('#f-foot').classList.toggle('hidden', !edits);
    if (edits) $('#f-size').textContent = fmtBytes(bytesOf(mine ? this.draft : f.content));
    put($('#f-said'), (past ? notice(`The changed files would take ${fmtBytes(this.sizeAsTyped())}, and may take ${fmtBytes(this.data.max_bytes)}.`, '', 'bad') : '') + (this.said?.error || '') + (this.said?.html || ''));
  },
  sizeAsTyped() { return this.data.files.filter(f => f.changed && f.name !== CUSTOM).reduce((s, f) => s + (isText(f) ? f.bytes : Math.ceil(f.bytes / 3) * 4), bytesOf(this.draft)); },
};

Object.assign(ACTS, {
  'f-pick': el => go({ page: 'webui', file: el.dataset.name }),
  'f-mode': el => { files.mode = el.dataset.m; files.sync(); },
  'f-save': () => files.change('PUT', files.asTyped(), true),
  'f-discard': () => { files.draft = null; files.said = null; $('#f-text').value = files.saved(); files.preview(); files.sync(); },
  'f-restore': el => files.change('PUT', { restore: Number(el.dataset.r) }),
  'f-accept': () => files.change('PUT', { accept: true }),
  'f-reset': () => files.change('DELETE'),
});
document.addEventListener('keydown', e => {
  if (!(e.metaKey || e.ctrlKey) || e.key !== 's' || S.route.page !== 'webui') return;
  e.preventDefault();
  $('#f-save')?.click();
});
window.addEventListener('beforeunload', e => { if (files.unsaved()) e.preventDefault(); });
