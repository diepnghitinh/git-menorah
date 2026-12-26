// Pure helpers over what the git server returns for a review (docs/redesign/05-kien-truc.md §2–3):
// the change list, the review record, scopes. No DOM, no fetch — the page does the I/O.
import { isGenerated, isDependencyFile } from './tree.js';
import { normPath } from './dom.js';

const num = (v) => (Number.isFinite(+v) && +v > 0 ? Math.floor(+v) : 0);

// GET /api/git/changes → [{ path, from, st, add, del, sha, oldSha, binary, secret, generated, deps, submodule }]
// (marks.rs: { files: [{ path, status, from?, add, del, sha, oldSha, binary, secret, generated, deps, … }] }).
// Accepts a bare array too; field aliases cover the names the git page already uses.
export function normChanges(res) {
  const list = Array.isArray(res) ? res : Array.isArray(res?.files) ? res.files : [];
  const out = [];
  for (const f of list) {
    const path = typeof f?.path === 'string' ? f.path : '';
    if (!path) continue;
    const st = String(f.status ?? f.st ?? 'M').trim()[0]?.toUpperCase() || 'M';
    const from = f.from ?? f.orig ?? f.oldPath ?? f.old ?? null;
    out.push({
      path, from: typeof from === 'string' && from && from !== path ? from : null,
      st: st === '?' ? 'A' : st,
      add: num(f.add ?? f.added ?? f.adds), del: num(f.del ?? f.deleted ?? f.dels),
      sha: typeof (f.sha ?? f.blob) === 'string' ? (f.sha ?? f.blob) : '',
      oldSha: typeof f.oldSha === 'string' ? f.oldSha : '',
      binary: !!f.binary, secret: !!f.secret, submodule: !!f.submodule,
      generated: f.generated === undefined ? isGenerated(path) : !!f.generated,
      deps: f.deps === undefined ? isDependencyFile(path) : !!f.deps,
    });
  }
  return out;
}

// POST /api/git/review-advise (advise.rs) → { overview, good[], suggestions[], files, omitted[], secret[], cut, model }.
// Every field is typed here, so the page can render the answer without checks.
const strs = (v, n = 50) => (Array.isArray(v) ? v.filter((x) => typeof x === 'string' && x).slice(0, n) : []);
export function normAdvise(r) {
  const o = r && typeof r === 'object' ? r : {};
  const s = (v) => (typeof v === 'string' ? v : '');
  return {
    overview: s(o.overview),
    good: strs(o.good, 3),
    suggestions: (Array.isArray(o.suggestions) ? o.suggestions : []).filter((x) => x && typeof x === 'object' && typeof x.title === 'string' && x.title).slice(0, 6).map((x) => ({
      title: x.title, kind: s(x.kind), pattern: s(x.pattern), impact: ['high', 'medium', 'low'].includes(x.impact) ? x.impact : 'medium',
      effort: ['small', 'medium', 'large'].includes(x.effort) ? x.effort : 'medium', files: strs(x.files, 12), why: s(x.why), how: s(x.how), example: s(x.example),
    })),
    files: num(o.files), omitted: strs(o.omitted, 5000), secret: strs(o.secret, 5000), cut: !!o.cut, model: s(o.model),
  };
}

export const emptyReview = () => ({ version: 1, agentId: null, base: null, checkpoints: [], round: 1, reviewedCheckpoint: null, viewed: {}, comments: [], general: '', verdict: null, merged: null });

// GET /api/git/review → the record with every field present and of the right type.
export function normReview(r) {
  const e = emptyReview();
  if (!r || typeof r !== 'object') return e;
  const rec = r.review && typeof r.review === 'object' ? r.review : r;
  return {
    ...e,
    agentId: typeof rec.agentId === 'string' ? rec.agentId : null,
    base: rec.base && typeof rec.base === 'object' ? { branch: String(rec.base.branch ?? ''), sha: String(rec.base.sha ?? '') } : null,
    checkpoints: (Array.isArray(rec.checkpoints) ? rec.checkpoints : []).filter((c) => c && Number.isInteger(c.n)).sort((a, b) => a.n - b.n),
    round: Number.isInteger(rec.round) && rec.round > 0 ? rec.round : 1,
    reviewedCheckpoint: Number.isInteger(rec.reviewedCheckpoint) ? rec.reviewedCheckpoint : null,
    viewed: rec.viewed && typeof rec.viewed === 'object' ? { ...rec.viewed } : {},
    comments: (Array.isArray(rec.comments) ? rec.comments : []).filter((c) => c && typeof c.id === 'string' && typeof c.path === 'string').map((c) => ({
      id: c.id, path: c.path, side: c.side === 'old' ? 'old' : 'new',
      line: num(c.line), endLine: num(c.endLine) || num(c.line),
      quote: String(c.quote ?? ''), body: String(c.body ?? ''),
      state: ['draft', 'sent', 'resolved', 'outdated'].includes(c.state) ? c.state : 'draft',
      round: Number.isInteger(c.round) ? c.round : 1, createdAt: +c.createdAt || 0,
    })),
    general: typeof rec.general === 'string' ? rec.general : '',
    verdict: rec.verdict === 'approved' ? 'approved' : null,
    merged: rec.merged && typeof rec.merged === 'object' ? rec.merged : null,
  };
}

// The mark stored for a file: its new blob sha, or the old one for a deleted file (the same rule the
// server uses for its own `viewed` flag). A change list without shas still needs something stable — the
// status and the counts stand in, written as hex digits because the server only stores hex there.
const hex6 = (n) => n.toString(16).padStart(6, '0');
export const viewedKey = (f) => f.sha || f.oldSha || '0' + hex6(f.st.charCodeAt(0)) + hex6(f.add) + hex6(f.del);
export const isViewed = (rev, f) => !!rev.viewed[f.path] && rev.viewed[f.path] === viewedKey(f);
// Marked once, changed since: the mark no longer counts and the file gets the "changed" dot.
export const isStale = (rev, f) => !!rev.viewed[f.path] && rev.viewed[f.path] !== viewedKey(f);

export const newCommentId = () => 'c_' + Date.now().toString(36) + Math.random().toString(36).slice(2, 6);

// Drafts in the order they are numbered in the message: file order of the list, then line.
export function draftsInOrder(rev, files) {
  const pos = new Map(files.map((f, i) => [f.path, i]));
  return rev.comments.filter((c) => c.state === 'draft')
    .sort((a, b) => (pos.get(a.path) ?? 1e9) - (pos.get(b.path) ?? 1e9) || a.path.localeCompare(b.path) || a.line - b.line || a.createdAt - b.createdAt);
}

// Scopes the menu can offer, given what the server knows. Each: { id, label, sub?, from, to, group? }
//   base    All changes vs <base>     base → work     needs a base branch
//   review  Since last review         cp:<n> → work   needs reviewedCheckpoint
//   work    Uncommitted only          head → work     always
//   turn:n  Turn k                    cp:<prev> → cp:<n>
//   commit  one commit                <parent> → <sha>
export function scopes({ review, base, commits = [] }) {
  const out = [];
  if (base) out.push({ id: 'base', label: `All changes vs ${base}`, from: 'base', to: 'work' });
  if (review.reviewedCheckpoint != null && review.checkpoints.some((c) => c.n === review.reviewedCheckpoint)) {
    out.push({ id: 'review', label: 'Since last review', sub: `round ${Math.max(1, review.round - 1)} feedback → now`, from: `cp:${review.reviewedCheckpoint}`, to: 'work' });
  }
  out.push({ id: 'work', label: 'Uncommitted only', sub: 'HEAD → now', from: 'head', to: 'work' });
  const cps = review.checkpoints;
  let k = cps.filter((c) => c.kind === 'turn').length;
  for (let i = cps.length - 1; i > 0; i--) {
    if (cps[i].kind !== 'turn') continue;
    out.push({ id: `turn:${cps[i].n}`, group: 'Turns', label: `Turn ${k--}`, sub: firstLine(cps[i].summary), from: `cp:${cps[i - 1].n}`, to: `cp:${cps[i].n}` });
  }
  for (const c of commits) {
    if (!c.p?.length) continue;
    out.push({ id: `commit:${c.h}`, group: 'Commits', label: `Commit ${c.h.slice(0, 7)}`, sub: firstLine(c.s), from: c.p[0], to: c.h });
  }
  return out;
}

export const firstLine = (s) => String(s ?? '').split('\n')[0].trim();

// Default scope: the first review compares with the base, later rounds show what changed since the
// feedback went out; an agent without a base (no worktree of its own) only has uncommitted changes.
export function defaultScope(list, review) {
  const has = (id) => list.find((s) => s.id === id);
  return (review.round > 1 && has('review')) || has('base') || has('work');
}

// Commits of the agent's branch: from HEAD down to (not including) the base commit, first parents only.
// `graph` = commits of GET /api/git/graph?head=1 (newest first). Empty when the base is not in sight.
export function branchCommits(graph, baseSha, max = 50) {
  if (!baseSha || !graph?.length) return [];
  const by = new Map(graph.map((c) => [c.h, c]));
  const out = [];
  for (let c = graph[0]; c && out.length < max; c = by.get(c.p?.[0])) {
    if (c.h === baseSha || c.h.startsWith(baseSha) || baseSha.startsWith(c.h)) return out;
    out.push(c);
  }
  return [];
}

// Flags of the Summary card that git alone can answer. → [{ id, label, cls, test?: (file) => bool }]
export function gitFlags(files) {
  const flags = [];
  const count = (fn) => files.filter(fn).length;
  const add = (id, n, label, cls, test) => { if (n) flags.push({ id, label, cls, test }); };
  const del = (f) => f.st === 'D', dep = (f) => f.deps ?? isDependencyFile(f.path), big = (f) => f.add + f.del > 400;
  const bin = (f) => f.binary, gen = (f) => f.generated && !f.binary, sec = (f) => f.secret;
  let n;
  add('deleted', n = count(del), `${n} file${n === 1 ? '' : 's'} deleted`, 'warn', del);
  add('deps', count(dep), 'Dependencies changed', 'warn', dep);
  add('large', n = count(big), `Large change · ${n} file${n === 1 ? '' : 's'} over 400 lines`, 'warn', big);
  add('binary', n = count(bin), `${n} binary`, '', bin);
  add('generated', n = count(gen), `${n} generated`, '', gen);
  add('secret', n = count(sec), `Secrets touched · ${n}`, 'bad', sec);
  return flags;
}

// A path the shell sends (absolute, any slashes) → path relative to the worktree, or null if outside.
export function relTo(root, p) {
  const r = normPath(root), x = normPath(p);
  if (!x) return null;
  if (!/^([A-Za-z]:)?\//.test(x)) return x.replace(/^\.\//, '');
  if (!r) return null;
  const a = /^[A-Za-z]:/.test(r) ? r.toLowerCase() : r, b = /^[A-Za-z]:/.test(x) ? x.toLowerCase() : x;
  return b.startsWith(a + '/') ? x.slice(r.length + 1) : null;
}

// Which repo of GET /api/git/repos and which worktree of GET /api/git/detail the URL points at.
// `repo` may be the server's repo id or a directory; `wt` a path relative to the repo or absolute.
export function pickRepo(repos, repo, wt) {
  const want = normPath(repo), w = normPath(wt);
  const dirOf = (r) => [normPath(r.dir), normPath(r.real)].filter(Boolean);
  return repos.find((r) => r.id === repo)
    || repos.find((r) => dirOf(r).includes(want))
    || (w && repos.filter((r) => dirOf(r).some((d) => w === d || w.startsWith(d + '/'))).sort((a, b) => normPath(b.dir).length - normPath(a.dir).length)[0])
    || null;
}
export function pickWorktree(detail, wt) {
  const w = normPath(wt);
  if (!w || w === '~' || w === normPath(detail.mainPath) || w === normPath(detail.dir)) return { rel: '', path: detail.mainPath || detail.dir };
  const list = detail.worktrees || [];
  const hit = list.find((x) => normPath(x.rel) === w || normPath(x.path) === w) || list.find((x) => x.path && w.endsWith('/' + normPath(x.rel)));
  return hit ? { rel: hit.rel, path: hit.path, branch: hit.branch } : null;
}
