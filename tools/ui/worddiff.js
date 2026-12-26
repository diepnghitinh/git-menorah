// Word-level diff of one removed line against the added line that replaced it.
// → { a: [[start, end), …], b: [[start, end), …] } character ranges to mark, or null when the two lines
// have too little in common for marks to help (the whole line is already coloured).

const WORD_RE = /[\p{L}\p{N}_$]+|\s+|[^\p{L}\p{N}_$\s]/gu;
const MAX_CELLS = 60000;   // LCS table size; beyond it only the common prefix/suffix is used

function words(s) {
  const out = [];
  let m;
  WORD_RE.lastIndex = 0;
  while ((m = WORD_RE.exec(s))) out.push({ t: m[0], i: m.index });
  return out;
}

export function wordDiff(a, b) {
  if (a === b || !a || !b) return null;
  if (a.length > 2000 || b.length > 2000) return null;
  const A = words(a), B = words(b);
  let pre = 0;
  while (pre < A.length && pre < B.length && A[pre].t === B[pre].t) pre++;
  let suf = 0;
  while (suf < A.length - pre && suf < B.length - pre && A[A.length - 1 - suf].t === B[B.length - 1 - suf].t) suf++;
  const n = A.length - pre - suf, m = B.length - pre - suf;
  const keepA = new Uint8Array(A.length), keepB = new Uint8Array(B.length);
  for (let i = 0; i < pre; i++) keepA[i] = keepB[i] = 1;
  for (let i = 0; i < suf; i++) keepA[A.length - 1 - i] = keepB[B.length - 1 - i] = 1;
  if (n && m && n * m <= MAX_CELLS) {
    // classic LCS over the middle part
    const w = m + 1, t = new Uint16Array((n + 1) * w);
    for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) {
      t[i * w + j] = A[pre + i].t === B[pre + j].t ? t[(i + 1) * w + j + 1] + 1 : Math.max(t[(i + 1) * w + j], t[i * w + j + 1]);
    }
    for (let i = 0, j = 0; i < n && j < m;) {
      if (A[pre + i].t === B[pre + j].t) { keepA[pre + i] = keepB[pre + j] = 1; i++; j++; }
      else if (t[(i + 1) * w + j] >= t[i * w + j + 1]) i++;
      else j++;
    }
  }
  // Too little in common (ignoring blanks) → no marks.
  const solid = (W, keep) => { let all = 0, same = 0; W.forEach((x, i) => { if (/\S/.test(x.t)) { all += x.t.length; if (keep[i]) same += x.t.length; } }); return all ? same / all : 1; };
  if (Math.min(solid(A, keepA), solid(B, keepB)) < 0.3) return null;
  const ranges = (W, keep) => {
    const out = [];
    for (let i = 0; i < W.length; i++) {
      if (keep[i]) continue;
      const s = W[i].i, e = s + W[i].t.length, last = out[out.length - 1];
      if (last && last[1] === s) last[1] = e; else out.push([s, e]);
    }
    // A kept blank between two changed words reads better as one mark.
    for (let i = out.length - 1; i > 0; i--) {
      const gap = W === A ? a.slice(out[i - 1][1], out[i][0]) : b.slice(out[i - 1][1], out[i][0]);
      if (/^\s+$/.test(gap)) { out[i - 1][1] = out[i][1]; out.splice(i, 1); }
    }
    return out;
  };
  const ra = ranges(A, keepA), rb = ranges(B, keepB);
  return ra.length || rb.length ? { a: ra, b: rb } : null;
}
