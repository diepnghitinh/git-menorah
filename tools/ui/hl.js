// Small syntax tokenizer for diff lines: comments, strings, keywords, call names. One line at a time with
// a carried state, because a diff shows fragments of a file; a block comment or template string opened
// inside the visible lines is followed, one opened above the hunk is not (unknowable from the fragment).
// Same language families and keyword list as exHl in git.html. Pure: returns [class, text] pairs, the
// view builds text nodes from them.

const KW = new Set(('abstract as async await break case catch class const continue debugger def default defer del delete do elif else enum except export extends ' +
  'false final finally fn for from func function go if impl implements import in instanceof interface is lambda let match mod module mut namespace new nil None not null ' +
  'of or package pass private protected pub public raise readonly return self static struct super switch then this throw throws true True False try type typeof undefined use var void when where while with yield fi esac done local echo').split(' '));
const SQL_KW = new Set('select from where and or not null is in join left right inner outer on as group by order having limit offset insert into values update set delete create table alter add drop index primary key foreign references default unique constraint begin commit rollback case when then else end returning union all distinct exists cascade if view function returns language trigger with'.split(' '));

const LANGS = {
  c: { line: ['//'], block: ['/*', '*/'], str: '"\'`', multi: '`', kw: (w) => KW.has(w) },
  hash: { line: ['#'], str: '"\'', kw: (w) => KW.has(w), hashGuard: true },
  sql: { line: ['--'], block: ['/*', '*/'], str: '"\'', kw: (w) => SQL_KW.has(w.toLowerCase()) },
};
const EXT = {};
for (const [l, xs] of Object.entries({
  c: 'js mjs cjs jsx ts tsx mts cts java c h cpp cc hpp cs go rs swift kt kts scala dart php css scss less json jsonc json5 gradle groovy proto prisma',
  hash: 'sh bash zsh py rb yml yaml toml ini conf cfg properties dockerfile makefile mk r pl gitignore dockerignore editorconfig example env',
  sql: 'sql', xml: 'html htm xml svg vue xaml plist xsd', md: 'md markdown mdx',
})) for (const x of xs.split(' ')) EXT[x] = l;

export function langOf(path) {
  const n = String(path ?? '').slice(String(path ?? '').lastIndexOf('/') + 1).toLowerCase();
  return EXT[n.includes('.') ? n.slice(n.lastIndexOf('.') + 1) : n] || null;
}

const NUM_RE = /(?:0x[\da-fA-F]+|\d[\d_]*(?:\.\d+)?(?:[eE][+-]?\d+)?)/y;
const ID_RE = /[A-Za-z_$][\w$]*/y;
const MAX_LINE = 2000;   // minified lines: colouring them costs more than it tells

// tokenizeLine(text, lang, state) → { toks: [[cls, text], …], st }
// cls: 'k' keyword · 's' string · 'fn' call name · 'cm' comment · '' plain. `st` goes into the next line.
export function tokenizeLine(text, lang, st = null) {
  if (lang === 'xml' && text.length <= MAX_LINE) return xmlLine(text, st);
  if (lang === 'md' && text.length <= MAX_LINE) return mdLine(text, st);
  const L = LANGS[lang], toks = [];
  // `lang` is a family from langOf(); anything else (no family, a raw extension) is shown as plain text.
  if (!L || text.length > MAX_LINE) return { toks: text ? [['', text]] : [], st: null };
  let plain = '', i = 0;
  const push = (c, t) => {
    if (!t) return;
    if (!c) { plain += t; return; }
    if (plain) { toks.push(['', plain]); plain = ''; }
    toks.push([c, t]);
  };
  const done = (s) => { if (plain) toks.push(['', plain]); return { toks, st: s }; };
  if (st) {
    const j = text.indexOf(st.end);
    if (j < 0) { push(st.cls, text); return done(st); }
    push(st.cls, text.slice(0, j + st.end.length));
    i = j + st.end.length;
  }
  while (i < text.length) {
    const ch = text[i];
    if (L.line.some((p) => text.startsWith(p, i)) && !(L.hashGuard && i > 0 && /[\w${'"]/.test(text[i - 1]))) {
      push('cm', text.slice(i));
      return done(null);
    }
    if (L.block && text.startsWith(L.block[0], i)) {
      const j = text.indexOf(L.block[1], i + L.block[0].length);
      if (j < 0) { push('cm', text.slice(i)); return done({ end: L.block[1], cls: 'cm' }); }
      push('cm', text.slice(i, j + L.block[1].length));
      i = j + L.block[1].length;
      continue;
    }
    if (L.str.includes(ch)) {
      let j = i + 1;
      while (j < text.length && text[j] !== ch) j += text[j] === '\\' ? 2 : 1;
      if (j >= text.length) {
        // No closing quote on this line: only a template string really continues; an apostrophe in
        // prose (it's) must not turn the rest of the file green.
        if (ch === L.multi) { push('s', text.slice(i)); return done({ end: ch, cls: 's' }); }
        if (ch === "'") { push('', ch); i++; continue; }
        push('s', text.slice(i));
        return done(null);
      }
      push('s', text.slice(i, j + 1));
      i = j + 1;
      continue;
    }
    const prevWord = i > 0 && /[\w$]/.test(text[i - 1]);
    if (!prevWord && ch >= '0' && ch <= '9') {
      NUM_RE.lastIndex = i;
      const m = NUM_RE.exec(text);
      if (m) { push('', m[0]); i += m[0].length; continue; }
    }
    if (!prevWord && /[A-Za-z_$]/.test(ch)) {
      ID_RE.lastIndex = i;
      const w = ID_RE.exec(text)[0];
      let j = i + w.length;
      const kw = L.kw(w);
      push(kw ? 'k' : text[j] === '(' ? 'fn' : '', w);
      i = j;
      continue;
    }
    plain += ch;
    i++;
  }
  return done(null);
}

function xmlLine(text, st) {
  const toks = [];
  let i = 0;
  if (st) {
    const j = text.indexOf(st.end);
    if (j < 0) return { toks: [[st.cls, text]], st };
    toks.push([st.cls, text.slice(0, j + st.end.length)]);
    i = j + st.end.length;
  }
  const re = /(<!--)|("[^"\n]*"|'[^'\n]*')|(<\/?[\w:.-]+|\/?>)/g;
  re.lastIndex = i;
  let m;
  while ((m = re.exec(text))) {
    if (m.index > i) toks.push(['', text.slice(i, m.index)]);
    if (m[1]) {
      const j = text.indexOf('-->', m.index + 4);
      if (j < 0) { toks.push(['cm', text.slice(m.index)]); return { toks, st: { end: '-->', cls: 'cm' } }; }
      toks.push(['cm', text.slice(m.index, j + 3)]);
      i = re.lastIndex = j + 3;
      continue;
    }
    toks.push([m[2] ? 's' : 'k', m[0]]);
    i = re.lastIndex;
  }
  if (i < text.length) toks.push(['', text.slice(i)]);
  return { toks, st: null };
}

function mdLine(text, st) {
  if (/^\s*(```|~~~)/.test(text)) return { toks: [['s', text]], st: st ? null : { end: '\u0000fence', cls: 's' } };
  if (st) return { toks: text ? [['s', text]] : [], st };
  if (/^#{1,6} /.test(text)) return { toks: [['k', text]], st: null };
  const toks = [];
  let i = 0, m;
  const re = /`[^`\n]+`/g;
  while ((m = re.exec(text))) {
    if (m.index > i) toks.push(['', text.slice(i, m.index)]);
    toks.push(['s', m[0]]);
    i = re.lastIndex;
  }
  if (i < text.length) toks.push(['', text.slice(i)]);
  return { toks, st: null };
}

// Splits tokens at the mark ranges of a word diff. → [[cls, text, marked], …]
export function withMarks(toks, ranges) {
  if (!ranges || !ranges.length) return toks.map(([c, t]) => [c, t, false]);
  const out = [];
  let pos = 0, r = 0;
  for (const [c, t] of toks) {
    let a = pos;
    const end = pos + t.length;
    while (a < end) {
      while (r < ranges.length && ranges[r][1] <= a) r++;
      const cur = ranges[r];
      if (!cur || cur[0] >= end) { out.push([c, t.slice(a - pos), false]); a = end; break; }
      if (cur[0] > a) { out.push([c, t.slice(a - pos, cur[0] - pos), false]); a = cur[0]; }
      const b = Math.min(end, cur[1]);
      out.push([c, t.slice(a - pos, b - pos), true]);
      a = b;
    }
    pos = end;
  }
  return out;
}
