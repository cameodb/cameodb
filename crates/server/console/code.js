// Text shown and edited as code: its parts coloured, line by line. By colour alone, since anything
// that moved a letter would part the coloured text from the one the cursor is in.
'use strict';

const CODE = { css: 'css', js: 'js', html: 'html', svg: 'html' };
const kindOf = name => CODE[name.split('.').pop()] || '';
// Longer than this, a text is shown in one colour: it is painted again at every key.
const MOST_PAINTED = 2e5;

const words = s => new Set(s.split(' '));
const KEYWORDS = words('async await break case catch class const continue debugger default delete do else export extends finally for function if import in instanceof let new of return static super switch this throw try typeof var void while with yield');
const LITERALS = words('true false null undefined NaN Infinity');

const CSS_PART = /(\/\*[^]*?(?:\*\/|$))|("(?:\\[^]|[^"\\\n])*"?|'(?:\\[^]|[^'\\\n])*'?|url\(\s*[^\s"')][^)]*\)?)|(@[\w-]+)|(#[\da-f]{3,8}(?![\w-])|(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch)\([^()]*\))|([+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:e[+-]?\d+)?(?:%|[a-z]+)?)|(!\s*important)|(--[\w-]+|-?[a-z_\u0080-\uffff][\w\u0080-\uffff-]*)|([{};:])|\s+|[^]/giy;
const CSS_STOP = /\/\*[^]*?\*\/|"(?:\\[^]|[^"\\\n])*"|'(?:\\[^]|[^'\\\n])*'|[{};]/g;
const JS_PART = /(\/\/[^\n]*|\/\*[^]*?(?:\*\/|$))|("(?:\\[^]|[^"\\\n])*"?|'(?:\\[^]|[^'\\\n])*'?)|((?:0[xob][\da-f_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:e[+-]?\d+)?|\.\d+)n?)|([a-z_$\u0080-\uffff][\w$\u0080-\uffff]*)|(\s+)|\.{3}|\?\.(?!\d)|[^]/giy;
const JS_REGEX = /^\/(?![*/])(?:\\.|\[(?:\\.|[^\]\\\n])*\]|[^/\\[\n])+\/[a-z]*/;
const JS_TEMPLATE = /(?:\\[^]|\$(?!\{)|[^`\\$])*/y;
const HTML_TEXT = /(<!--[^]*?(?:-->|$)|<![^>]*>?)|(<\/?[a-z][\w:.-]*)|(&#?\w+;)|[^<&]+|[^]/giy;
const HTML_TAG = /(\/?>)|("[^"]*"?|'[^']*'?)|([^\s"'=<>/]+)|\s+|[^]/gy;
const TEXT_PART = /(\{\{\s*\w+\s*\}\})|(`[^`\n]+`)|^(#{1,6} [^\n]*)/gm;

const exec = (re, s, at) => { re.lastIndex = at; return re.exec(s); };
// What ends the statement at `at`: a brace that opens a rule, or the end of a declaration.
const cssStop = (s, at) => { let m = exec(CSS_STOP, s, at); while (m && m[0].length > 1) m = CSS_STOP.exec(s); return m?.[0]; };

// Each gives its text to `add`, whole and in order, with the class of each part: c comment, s string,
// n number, k keyword, l literal, p property, f function, selector or tag, h colour, v placeholder,
// x one there is not.
const LANGS = {
  css(s, add) {
    let where = '';
    for (let at = 0, m; at < s.length; at += m[0].length) {
      m = exec(CSS_PART, s, at);
      const [t, comment, str, rule, colour, num, important, name, mark] = m;
      if (comment) { add('c', t); continue; }
      if (!where && t.trim()) where = rule ? 'at' : cssStop(s, at) === '{' ? 'selector' : 'name';
      if (mark && mark !== ':') { add('', t); where = ''; }
      else if (where === 'selector') add(str ? 's' : num ? 'n' : name || colour || /[.#:*&]/.test(t) ? 'f' : '', t);
      else if (where === 'name') { add(name ? 'p' : '', t); if (mark) where = 'value'; }
      else add(str ? 's' : colour ? 'h' : num ? 'n' : rule || important ? 'k' : name?.startsWith('--') ? 'p' : name && s[at + t.length] === '(' ? 'f' : '', t);
    }
  },
  js(s, add) {
    const open = [];         // the braces open within each `${`
    let last = '', kind = ''; // the part before, blanks and comments aside
    const template = at => {
      const t = exec(JS_TEMPLATE, s, at)[0], end = at + t.length;
      if (s[end] === '$') { add('s', t); add('', '${'); open.push(0); last = '{'; kind = ''; return end + 2; }
      add('s', t + (s[end] ?? '')); last = '`'; kind = 's'; return end + 1;
    };
    for (let at = 0; at < s.length;) {
      const [t, comment, str, num, name, blank] = exec(JS_PART, s, at);
      if (comment || blank) { add(comment ? 'c' : '', t); at += t.length; continue; }
      if (t === '`') { add('s', t); at = template(at + 1); continue; }
      if (t === '}' && open.at(-1) === 0) { open.pop(); add('', t); at = template(at + 1); continue; }
      if (open.length && (t === '{' || t === '}')) open[open.length - 1] += t === '{' ? 1 : -1;
      // A slash divides what stands before it; where nothing does, it opens an expression.
      const re = t === '/' && (kind === 'k' ? !/^(this|super)$/.test(last) : !kind && !/[)\]]/.test(last)) && JS_REGEX.exec(s.slice(at, at + 500));
      const next = name && /^\s*([(:])/.exec(s.slice(at + t.length, at + t.length + 40))?.[1];
      const cls = re ? 'l' : str ? 's' : num ? 'n' : !name ? ''
        : last === '.' || last === '?.' ? (next === '(' ? 'f' : 'i')
          : next === ':' && /^[{,]$/.test(last) ? 'p' : KEYWORDS.has(t) ? 'k' : LITERALS.has(t) ? 'l' : next === '(' ? 'f' : 'i';
      const part = re ? re[0] : t;
      add(cls === 'i' ? '' : cls, part); last = part; kind = cls; at += part.length;
    }
  },
  html(s, add) {
    for (let at = 0; at < s.length;) {
      const [t, comment, tag, entity] = exec(HTML_TEXT, s, at);
      add(comment ? 'c' : tag ? 'f' : entity ? 'l' : '', t); at += t.length;
      if (!tag) continue;
      for (let end = ''; at < s.length && !end;) {
        const [p, close, str, name] = exec(HTML_TAG, s, at);
        add(close ? 'f' : str ? 's' : name ? 'p' : '', p); at += p.length; end = close;
        const of = tag.slice(1).toLowerCase(), within = close === '>' && { script: 'js', style: 'css' }[of];
        if (within) { const to = s.toLowerCase().indexOf(`</${of}`, at), inner = s.slice(at, to < 0 ? undefined : to); LANGS[within](inner, add); at += inner.length; }
      }
    }
  },
  // What an agent is told: prose with names in backquotes, and placeholders.
  text(s, add, known) {
    let at = 0;
    for (const m of s.matchAll(TEXT_PART)) {
      add('', s.slice(at, m.index));
      add(m[1] ? (known?.[`{{${m[1].slice(2, -2).trim()}}}`] ? 'v' : 'x') : m[2] ? 'p' : 'k', m[0]);
      at = m.index + m[0].length;
    }
    add('', s.slice(at));
  },
};

// The lines of `text`, each as its parts: [class, text].
function partsOf(text, kind, known) {
  const lines = [[]];
  const add = (cls, str) => str.split('\n').forEach((t, n) => {
    if (n) lines.push([]);
    const line = lines[lines.length - 1], end = line[line.length - 1];
    if (!t) return;
    if (end?.[0] === cls) end[1] += t; else line.push([cls, t]);
  });
  if (LANGS[kind] && text.length <= MOST_PAINTED) LANGS[kind](text, add, known); else add('', text);
  return lines;
}
// One line. `marks` are the stretches of it that differ, as [from, to].
function lineHtml(parts, marks = []) {
  let out = '', at = 0, k = 0;
  for (const [cls, text] of parts) {
    for (let i = 0; i < text.length;) {
      const m = marks[k], within = m && m[0] <= at, end = Math.min(text.length, i + (m ? (within ? m[1] : m[0]) - at : Infinity));
      const t = esc(text.slice(i, end));
      out += `${m && m[0] === at ? '<mark>' : ''}${cls ? `<span class="c-${cls}">${t}</span>` : t}`;
      at += end - i; i = end;
      if (within && at === m[1]) { out += '</mark>'; k++; }
    }
  }
  return out;
}

// Shows `text` in `el`, a `.hl`, replacing only the lines that changed.
function showCode(el, text, kind, known) {
  if (el._html === null && el._code === text && el._kind === kind) return;
  const next = partsOf(text, kind, known).map(p => `<div>${lineHtml(p) || '<br>'}</div>`), was = el._html === null && el._kind === kind ? el._lines : [];
  let s = 0, e = 0;
  while (s < was.length && s < next.length && was[s] === next[s]) s++;
  while (e < was.length - s && e < next.length - s && was[was.length - 1 - e] === next[next.length - 1 - e]) e++;
  if (!was.length) el.textContent = '';
  const after = el.children[was.length - e] ?? null, fresh = document.createElement('template');
  for (let k = was.length - e - 1; k >= s; k--) el.children[k].remove();
  fresh.innerHTML = next.slice(s, next.length - e).join('');
  paint(fresh.content);
  el.insertBefore(fresh.content, after);
  // `_html` is what `put` left there: nothing, as this did not come from it.
  el._html = null; el._code = text; el._kind = kind; el._lines = next;
}

// ---------- the keys of an editor
// Where the cursor of `ta` is on the screen, as the same place in the text in colour under it.
function cursorBox(ta) {
  const before = ta.value.slice(0, ta.selectionDirection === 'backward' ? ta.selectionStart : ta.selectionEnd).split('\n');
  const row = ta.previousElementSibling.children[before.length - 1], walk = document.createTreeWalker(row, NodeFilter.SHOW_TEXT), one = document.createRange();
  let n = before[before.length - 1].length, last = null;
  for (let t; (t = walk.nextNode());) {
    last = t;
    if (n < t.length) { one.setStart(t, n); one.setEnd(t, n + 1); return one.getBoundingClientRect(); }
    n -= t.length;
  }
  if (!last) return row.getBoundingClientRect();
  one.setStart(last, last.length - 1); one.setEnd(last, last.length);
  return one.getBoundingClientRect();
}
// What scrolls is around the field, and not every browser moves that after the cursor.
function follow(ta) {
  const box = ta.parentElement, view = box.getBoundingClientRect(), at = cursorBox(ta), room = 12;
  if (at.top < view.top) box.scrollTop -= view.top - at.top + room;
  else if (at.bottom > view.bottom) box.scrollTop += at.bottom - view.bottom + room;
}
// As if typed, so that the browser can undo it: setting the value would empty what it remembers.
// `at` is where the cursor goes.
let typing = false;
function typeOver(ta, from, to, text, at) {
  ta.setSelectionRange(from, to);
  typing = true;
  if (!document.execCommand(text ? 'insertText' : 'delete', false, text)) { ta.setRangeText(text, from, to, 'end'); ta.dispatchEvent(new Event('input')); }
  typing = false;
  if (at == null) return;
  ta.setSelectionRange(at, at);
  follow(ta);
}
const indentAt = (v, at) => /^[ \t]*/.exec(v.slice(v.lastIndexOf('\n', at) + 1))[0];
// Tab and Shift+Tab move the chosen lines in and out, and Enter keeps the indent. With `braces`, one
// that opens gives the next line a step more, and one that closes stands under the line that opened
// it. Esc lets the next Tab leave the field, as it does elsewhere.
const MAC = /^Mac/.test(navigator.platform);
let toldTab = false;
function editorKeys(ta, braces) {
  let leave = false;
  // Once the browser did its part: the cursor in view, or, for a key that moves the view and not the
  // cursor, a page further where nothing moved.
  const moved = key => {
    const box = ta.parentElement, was = [ta.selectionStart, ta.selectionEnd], top = box.scrollTop;
    const same = () => ta.selectionStart === was[0] && ta.selectionEnd === was[1];
    requestAnimationFrame(() => { if (!same()) follow(ta); });
    const by = { PageDown: box.clientHeight - 32, PageUp: 32 - box.clientHeight, ...(MAC && { Home: -box.scrollHeight, End: box.scrollHeight }) }[key];
    if (by) setTimeout(() => { if (same() && box.scrollTop === top) box.scrollTop += by; }, 100);
  };
  ta.setAttribute('aria-description', 'Tab indents. Escape, then Tab, leaves the text.');
  ta.addEventListener('blur', () => { leave = false; });
  ta.addEventListener('keydown', e => {
    const out = leave;
    leave = e.key === 'Escape' || (out && e.key === 'Shift');
    if (/^(Arrow|Page|Home$|End$)/.test(e.key)) moved(e.key);
    // 229 is a key that ends a composition.
    if (ta.readOnly || e.isComposing || e.keyCode === 229 || e.ctrlKey || e.metaKey || e.altKey) return;
    const v = ta.value, a = ta.selectionStart, b = ta.selectionEnd, line = v.slice(0, a).lastIndexOf('\n') + 1, step = /^\t/m.test(v) ? '\t' : '  ';
    if (e.key === 'Tab' && !out) {
      e.preventDefault();
      if (!toldTab) { toldTab = true; toast('Tab indents. Esc, then Tab, leaves the text.', 5000); }
      if (a === b && !e.shiftKey) { const text = step === '\t' ? step : ' '.repeat(2 - (a - line) % 2); typeOver(ta, a, b, text, a + text.length); return; }
      // A selection that ends where a line begins has none of that line.
      const last = v.indexOf('\n', b > a && v[b - 1] === '\n' ? b - 1 : b), end = last < 0 ? v.length : last, was = v.slice(line, end).split('\n');
      const now = was.map(l => (e.shiftKey ? l.replace(/^(?:\t| {1,2})/, '') : l && step + l)), text = now.join('\n');
      if (text === was.join('\n')) return;
      const box = ta.parentElement, top = box.scrollTop;
      typeOver(ta, line, end, text);
      const from = a === line ? a : Math.max(line, a + now[0].length - was[0].length);
      ta.setSelectionRange(from, a === b ? from : Math.max(line + text.lastIndexOf('\n') + 1, b + text.length - (end - line)));
      box.scrollTop = top;
    } else if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      const before = v.slice(line, a), indent = /^[ \t]*/.exec(before)[0], opens = braces && /\{[ \t]*$/.test(before);
      const gap = opens ? /^[ \t]*(?=\})/.exec(v.slice(b)) : null, text = `\n${indent}${opens ? step : ''}`;
      // A line of blanks alone is left empty.
      const from = indent === before ? line : a;
      typeOver(ta, from, b + (gap?.[0].length ?? 0), gap ? `${text}\n${indent}` : text, from + text.length);
    }
  });
  ta.addEventListener('input', e => { if (/^history/.test(e.inputType)) follow(ta); });
  // Told by what was typed and not by the key, which differs between keyboards.
  if (braces) ta.addEventListener('input', e => {
    if (typing || e.data !== '}' || e.isComposing) return;
    const v = ta.value, at = ta.selectionStart - 1, line = v.slice(0, at).lastIndexOf('\n') + 1, open = [];
    if (v.slice(line, at).trim()) return;
    CSS_STOP.lastIndex = 0;  // where `matchAll` begins
    for (const m of v.slice(0, at).matchAll(CSS_STOP)) if (m[0] === '{') open.push(m.index); else if (m[0] === '}') open.pop();
    if (!open.length) return;
    const indent = indentAt(v, open[open.length - 1]);
    if (indent === v.slice(line, at)) return;
    typeOver(ta, line, at, indent, line + indent.length + 1);
  });
}
