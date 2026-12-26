// A parsed diff (ui/diff.js) as DOM: hunk headers, numbered lines with a comment gutter, syntax colours,
// word-level marks, rows that reveal hidden context. Unified or split. Every piece of diff text goes in
// through text nodes; nothing here parses markup.
//
// Clicks are not bound here — the page delegates on its container using these hooks:
//   .ln[data-h][data-i]                 unified row: hunk index, line index in the hunk
//   .ln.sp2[data-h]                     split row
//   button.g[data-side][data-i]         gutter: 'old' | 'new', line index
//   button[data-exp][data-gap]          reveal context: data-exp = how many ('all'), data-gap = hunk index
import { h } from './dom.js';
import { pairChanges, splitRows, gapBefore, gapAfter } from './diff.js';
import { tokenizeLine, withMarks } from './hl.js';
import { wordDiff } from './worddiff.js';

const strip = (t) => (t.endsWith('\r') ? t.slice(0, -1) : t);
const STEP = 20;

// Nodes of every line of a hunk: tokens coloured, changed words wrapped in <mark>.
// The old and the new side keep separate tokenizer states (a block comment may open on one side only).
function paint(hk, lang) {
  const marks = new Map();
  for (const [a, b] of pairChanges(hk.lines)) {
    const w = wordDiff(strip(hk.lines[a].text), strip(hk.lines[b].text));
    if (w) { marks.set(a, w.a); marks.set(b, w.b); }
  }
  let so = null, sn = null;
  return hk.lines.map((l, i) => {
    let r;
    if (l.t === '-') { r = tokenizeLine(strip(l.text), lang, so); so = r.st; }
    else { r = tokenizeLine(strip(l.text), lang, sn); sn = r.st; if (l.t === ' ') so = sn; }
    const nodes = withMarks(r.toks, marks.get(i)).map(([cls, tx, m]) => (m ? h('mark', { class: cls || null }, tx) : cls ? h('span', { class: cls }, tx) : tx));
    if (l.noEol) nodes.push(h('span', { class: 'noeol' }, '  (no newline at end of file)'));
    return nodes;
  });
}

const gutter = (side, i, no, sign) => h('button', { class: 'g', type: 'button', tabindex: '-1', dataset: { side, i }, 'aria-label': `Comment on line ${no}` }, h('span', null, sign));

function gapRow(i, count, known) {
  const btn = (n, label) => h('button', { class: 'link', type: 'button', dataset: { exp: n, gap: i } }, label);
  if (!known) return h('div', { class: 'hunk gap' }, btn(STEP, '↕ Show more lines'), btn('all', 'Show the rest of the file'));
  return h('div', { class: 'hunk gap' },
    count > STEP ? btn(STEP, `↕ Show ${STEP} more lines`) : null,
    btn('all', count > STEP ? `Show all ${count}` : `↕ Show ${count} unchanged line${count === 1 ? '' : 's'}`));
}

// renderDiff(d, { lang, split, acts(hk, i) → nodes, expand, total }) → { nodes, rows: { old, new }, heads }
//   expand: offer the rows that reveal context · total: last line number of the new file, when known
//   rows.old / rows.new: Map line number → row element (where a comment thread is hung)
export function renderDiff(d, o = {}) {
  const nodes = [], rows = { old: new Map(), new: new Map() }, heads = [];
  d.hunks.forEach((hk, hi) => {
    const gap = gapBefore(d.hunks, hi);
    if (o.expand && gap > 0) nodes.push(gapRow(hi, gap, true));
    const head = h('div', { class: 'hunk', dataset: { h: hi } }, h('span', { class: 'hx' }, hk.header), h('span', { class: 'sp' }),
      o.acts ? h('span', { class: 'acts' }, o.acts(hk, hi)) : null);
    heads.push(head);
    nodes.push(head);
    const code = paint(hk, o.lang);
    if (o.split) {
      for (const { l, r } of splitRows(hk.lines)) {
        const L = l >= 0 ? hk.lines[l] : null, R = r >= 0 ? hk.lines[r] : null;
        const lc = !L ? 'e' : L.t === '-' ? 'd' : null, rc = !R ? 'e' : R.t === '+' ? 'a' : null;
        const row = h('div', { class: 'ln sp2', dataset: { h: hi } },
          h('span', { class: 'no' + (lc ? ' ' + lc : '') }, L ? L.o : ''),
          // comments on the old side are for removed lines only; an unchanged line is commented on the right
          L && L.t === '-' ? gutter('old', l, L.o, '−') : h('span', { class: L ? null : 'e' }),
          h('span', { class: lc }, L ? code[l] : null),
          h('span', { class: 'no' + (rc ? ' ' + rc : '') }, R ? R.n : ''),
          R ? gutter('new', r, R.n, R.t === '+' ? '+' : ' ') : h('span', { class: 'e' }),
          // an unchanged line is painted once: the right cell gets a copy of the left one's nodes
          h('span', { class: rc }, R ? (l === r ? code[r].map((x) => (x.nodeType ? x.cloneNode(true) : x)) : code[r]) : null));
        if (L) rows.old.set(L.o, row);
        if (R) rows.new.set(R.n, row);
        nodes.push(row);
      }
    } else {
      hk.lines.forEach((l, i) => {
        const row = h('div', { class: 'ln' + (l.t === '+' ? ' a' : l.t === '-' ? ' d' : ''), dataset: { h: hi, i } },
          h('span', { class: 'no' }, l.o || ''), h('span', { class: 'no' }, l.n || ''),
          gutter(l.t === '-' ? 'old' : 'new', i, l.t === '-' ? l.o : l.n, l.t === '+' ? '+' : l.t === '-' ? '−' : ' '),
          h('span', null, code[i]));
        if (l.t !== '+') rows.old.set(l.o, row);
        if (l.t !== '-') rows.new.set(l.n, row);
        nodes.push(row);
      });
    }
  });
  if (o.expand && d.hunks.length) {
    const rest = o.total == null ? -1 : gapAfter(d.hunks, o.total);
    if (rest !== 0) nodes.push(gapRow(d.hunks.length, rest, rest > 0));
  }
  return { nodes, rows, heads };
}
