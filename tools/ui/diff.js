// Unified diff parsing (the text `git diff` prints for ONE file) and a few pure helpers on the result.
// No DOM here, so it runs under node for tests; ui/diff-view.js turns the result into nodes.

const HUNK_RE = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@ ?(.*)$/;

// → { head: [raw header lines], meta: [header lines worth showing], hunks, binary, adds, dels }
// hunk = { header, section, oldStart, oldCount, newStart, newCount, lines }
// line = { t: ' ' | '+' | '-', text, o: old line no | 0, n: new line no | 0, noEol?: true }
// Line text keeps a trailing \r (CRLF files) so a patch rebuilt from it still applies; the view strips it.
export function parseDiff(text) {
  const d = { head: [], meta: [], hunks: [], binary: false, adds: 0, dels: 0 };
  const rows = String(text ?? '').split('\n');
  if (rows[rows.length - 1] === '') rows.pop();
  let hk = null, o = 0, n = 0, left = 0, right = 0;
  for (const raw of rows) {
    // Inside a hunk every line starts with ' ', '+', '-' or '\'; the counts in the header tell where
    // it ends, so a removed line that itself reads "-- a/x" is never mistaken for a file header.
    if (hk && (left > 0 || right > 0 || raw[0] === '\\')) {
      const c = raw[0];
      if (c === '\\') { const last = hk.lines[hk.lines.length - 1]; if (last) last.noEol = true; continue; }
      if (c === '+') { hk.lines.push({ t: '+', text: raw.slice(1), o: 0, n: n++ }); right--; d.adds++; continue; }
      if (c === '-') { hk.lines.push({ t: '-', text: raw.slice(1), o: o++, n: 0 }); left--; d.dels++; continue; }
      // git may drop the single space of an empty context line when a tool trims trailing blanks
      if (c === ' ' || raw === '') { hk.lines.push({ t: ' ', text: raw.slice(1), o: o++, n: n++ }); left--; right--; continue; }
    }
    const m = HUNK_RE.exec(raw);
    if (m) {
      hk = {
        header: raw, section: m[5] || '',
        oldStart: +m[1], oldCount: m[2] === undefined ? 1 : +m[2],
        newStart: +m[3], newCount: m[4] === undefined ? 1 : +m[4], lines: [],
      };
      o = hk.oldStart; n = hk.newStart; left = hk.oldCount; right = hk.newCount;
      d.hunks.push(hk);
      continue;
    }
    hk = null;
    if (!d.hunks.length) {
      d.head.push(raw);
      if (/^Binary files |^GIT binary patch/.test(raw)) d.binary = true;
      else if (raw && !/^(diff --git |index |--- |\+\+\+ )/.test(raw)) d.meta.push(raw);
    }
  }
  return d;
}

// The patch of one hunk alone, with the file headers git printed (paths keep git's own quoting).
export function hunkPatch(d, hk) {
  const head = d.head.filter((l) => /^(diff --git |--- |\+\+\+ |new file mode |deleted file mode )/.test(l));
  const body = [];
  for (const l of hk.lines) {
    body.push(l.t + l.text);
    if (l.noEol) body.push('\\ No newline at end of file');
  }
  return [...head, hunkHeader(hk), ...body].join('\n') + '\n';
}

// One hunk as text, from its @@ line to its last line — what `op: 'discard-hunk'` takes.
export function hunkText(hk) {
  const body = [];
  for (const l of hk.lines) {
    body.push(l.t + l.text);
    if (l.noEol) body.push('\\ No newline at end of file');
  }
  return [hunkHeader(hk), ...body].join('\n') + '\n';
}

export function hunkHeader(hk) {
  const side = (s, c) => (c === 1 ? String(s) : `${s},${c}`);
  return `@@ -${side(hk.oldStart, hk.oldCount)} +${side(hk.newStart, hk.newCount)} @@${hk.section ? ' ' + hk.section : ''}`;
}

// Removed/added runs paired by position: [[index of '-', index of '+'], …]. Used for word-level marks
// and for the rows of the split view.
export function pairChanges(lines) {
  const pairs = [];
  for (let i = 0; i < lines.length;) {
    if (lines[i].t !== '-') { i++; continue; }
    let a = i;
    while (i < lines.length && lines[i].t === '-') i++;
    let b = i;
    while (i < lines.length && lines[i].t === '+') i++;
    const end = i, mid = b;
    while (a < mid && b < end) pairs.push([a++, b++]);
  }
  return pairs;
}

// Rows of the split view: { l: index | -1, r: index | -1 } into `lines`.
export function splitRows(lines) {
  const rows = [];
  for (let i = 0; i < lines.length;) {
    if (lines[i].t === ' ') { rows.push({ l: i, r: i }); i++; continue; }
    const a = i;
    while (i < lines.length && lines[i].t === '-') i++;
    const b = i;
    while (i < lines.length && lines[i].t === '+') i++;
    const dels = b - a, adds = i - b;
    for (let k = 0; k < Math.max(dels, adds); k++) rows.push({ l: k < dels ? a + k : -1, r: k < adds ? b + k : -1 });
  }
  return rows;
}

// Where an OLD-side line of `hunks` ends up on the new side: the new line number, or null when the
// line was removed or rewritten. Hunks must be in file order (as git prints them).
export function mapLine(hunks, line) {
  let delta = 0;
  for (const hk of hunks) {
    if (hk.oldCount === 0) {            // pure insertion AFTER oldStart
      if (line <= hk.oldStart) break;
      delta += hk.newCount;
      continue;
    }
    if (line < hk.oldStart) break;
    if (line < hk.oldStart + hk.oldCount) {
      const l = hk.lines.find((x) => x.o === line);
      return l && l.t === ' ' ? l.n : null;
    }
    delta += hk.newCount - hk.oldCount;
  }
  return line + delta;
}

// A range survives only if every line of it does and the lines stay together.
export function mapRange(hunks, from, to) {
  const a = mapLine(hunks, from), b = mapLine(hunks, to ?? from);
  if (a == null || b == null || b - a !== (to ?? from) - from) return null;
  for (let l = from + 1; l < (to ?? from); l++) if (mapLine(hunks, l) == null) return null;
  return [a, b];
}

// Unchanged lines hidden between hunk i-1 and hunk i (i = 0: above the first hunk), counted on the new side.
export function gapBefore(hunks, i) {
  const hk = hunks[i];
  const start = hk.newCount === 0 ? hk.newStart + 1 : hk.newStart;
  if (i === 0) return Math.max(0, start - 1);
  const p = hunks[i - 1];
  const pEnd = p.newCount === 0 ? p.newStart : p.newStart + p.newCount - 1;
  return Math.max(0, start - pEnd - 1);
}

// ── Expanding unchanged context ──────────────────────────────────────────────────────────────────
// `full` is the same file diffed with enough context to hold every line (one big hunk).
// → Map: new line number → { o, n, text } of every line that exists on the new side.
export function contextMap(full) {
  const m = new Map();
  for (const hk of full.hunks) for (const l of hk.lines) if (l.t !== '-') m.set(l.n, l);
  return m;
}

const lastNew = (hk) => (hk.newCount === 0 ? hk.newStart : hk.newStart + hk.newCount - 1);
const firstNew = (hk) => (hk.newCount === 0 ? hk.newStart + 1 : hk.newStart);

// A line of the full diff as a context line of a hunk (the "no newline at end of file" note travels with it).
const ctxLine = (l) => (l.noEol ? { t: ' ', text: l.text, o: l.o, n: l.n, noEol: true } : { t: ' ', text: l.text, o: l.o, n: l.n });

// Counts and start lines of a hunk recomputed from its lines (after lines were added to it).
function fixHunk(hk) {
  const olds = hk.lines.filter((l) => l.t !== '+'), news = hk.lines.filter((l) => l.t !== '-');
  if (olds.length) hk.oldStart = olds[0].o;
  if (news.length) hk.newStart = news[0].n;
  hk.oldCount = olds.length;
  hk.newCount = news.length;
  hk.section = '';
  hk.header = hunkHeader(hk);
}

// Unchanged lines below the last hunk, given the last line number of the new file.
export const gapAfter = (hunks, total) => (hunks.length ? Math.max(0, total - lastNew(hunks[hunks.length - 1])) : 0);

// Reveals `count` hidden lines next to hunk i: the ones just above it, or (i === hunks.length) the ones
// just below the last hunk. Two hunks that touch afterwards become one. Mutates d; → lines added.
export function expandGap(d, ctx, i, count) {
  const hs = d.hunks;
  if (!hs.length || count <= 0) return 0;
  const below = i >= hs.length, hk = below ? hs[hs.length - 1] : hs[i];
  const add = [];
  if (below) {
    for (let n = lastNew(hk) + 1, k = 0; k < count && ctx.has(n); n++, k++) add.push(ctx.get(n));
    hk.lines.push(...add.map(ctxLine));
  } else {
    const floor = i > 0 ? lastNew(hs[i - 1]) : 0;
    for (let n = firstNew(hk) - 1, k = 0; k < count && n > floor && ctx.has(n); n--, k++) add.unshift(ctx.get(n));
    hk.lines.unshift(...add.map(ctxLine));
  }
  if (!add.length) return 0;
  fixHunk(hk);
  if (!below && i > 0 && gapBefore(hs, i) === 0) {
    hs[i - 1].lines.push(...hk.lines);
    fixHunk(hs[i - 1]);
    hs.splice(i, 1);
  }
  return add.length;
}
