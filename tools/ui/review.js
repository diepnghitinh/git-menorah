// Review page (docs/redesign/04-review.md). One scrolling stream of file cards for everything an agent
// changed, a review record that remembers viewed files and comments, and the two ways out: Send back
// and Approve & merge.
//
// Rules this file keeps:
//   • Text from git (paths, branches, diff lines, messages) only ever becomes text nodes — see ui/dom.js.
//   • Git data comes from /api/git/* directly. A write is always: dry run → the exact commands on screen
//     → second call with `expect` (ui/git-client.js). No command is built here.
//   • The shell is another origin: messages are checked and addressed in ui/shell.js.
import { $, h, add, clear, plural, copy, toast, pool, debounce } from './dom.js';
import { parseDiff, hunkText, mapRange, contextMap, expandGap } from './diff.js';
import { renderDiff } from './diff-view.js';
import { langOf } from './hl.js';
import { treeRows } from './tree.js';
import { openDialog, openMenu, bindKeys, dialogOpen } from './dialog.js';
import { api, qs, createGit, notRun } from './git-client.js';
import { normChanges, normAdvise, normReview, emptyReview, viewedKey, isViewed, isStale, newCommentId, scopes, defaultScope, branchCommits, gitFlags, relTo, pickRepo, pickWorktree } from './review-data.js';
import { createShell } from './shell.js';
import { openSendBack, openAskResolve, openApprove, openEditor, openKeys, openAskApply } from './review-dialogs.js';

const Q = new URLSearchParams(location.search);
const str = (v) => (typeof v === 'string' ? v : '');
const el = {
  bar: $('bar'), scope: $('scope'), mode: $('mode'), filter: $('filter'), follow: $('follow'), refresh: $('refresh'), keys: $('keys'),
  vt: $('viewed-text'), prog: $('prog'), banner: $('banner'), q: $('q'), tree: $('tree'), gen: $('gen'),
  send: $('send'), approve: $('approve'), diff: $('diff'), sum: $('summary'), empty: $('empty'), ai: $('ai'), aiCard: $('ai-card'),
};

const PREF = 'gitmenorah-review';
const pref = (() => { try { return JSON.parse(localStorage.getItem(PREF)) || {}; } catch { return {}; } })();

const S = {
  // what the URL (or the shell) asks for; resolved into repo id + relative worktree by resolveTarget()
  want: { repo: Q.get('repo') || '', wt: Q.get('wt') || '', base: Q.get('base') || '', branch: Q.get('branch') || '' },
  agent: Q.get('agent') ? { id: Q.get('agent') } : null,
  repo: '', wt: '', dir: '', detail: null, ready: false,
  rev: emptyReview(), revOk: false, revErr: '', saveErr: '', unmarked: {},
  files: [], order: [], byPath: new Map(), rows: new Map(), cards: new Map(), flags: [],
  scope: null, scopeList: [], commits: [], gen: 0, listId: 0, openId: 0, error: '',
  split: !!pref.split, flat: !!pref.flat, follow: !!pref.follow,
  filter: { text: '', unviewed: false, comments: false, changed: false, flag: '' },
  cur: '', hunk: -1, compose: null, flash: null, touched: '',
  since: null, sinceCache: new Map(), fate: new Map(), baseMoved: 0, conflicts: null,
  marks: { from: '', to: '' }, truncated: false, skipped: [], gone: false,
  pending: '', unsent: null,   // message handed to the shell and not confirmed yet · message the shell could not deliver
  ai: new Map(), aiLast: null,  // AI review per pair of marks (see aiKey) · the latest answer of the current scope, shown while the tree moves on
};
const keep = () => { try { localStorage.setItem(PREF, JSON.stringify({ split: S.split, flat: S.flat, follow: S.follow })); } catch { /* storage blocked */ } };
const T = () => ({ repo: S.repo, wt: S.wt });
const tq = () => qs(T());
const agentId = () => S.agent?.id || S.rev.agentId || '';
const baseName = () => S.rev.base?.branch || S.agent?.base || S.want.base || '';

const git = createGit({ target: () => ({ repo: S.repo, wt: S.wt, dir: S.dir }), toast, onDone: (op, res) => { if (!notRun(res)) refresh({ full: true }); } });

// ── Shell ───────────────────────────────────────────────────────────────────────────────────────
const mine = (m) => { const id = str(m.agentId) || str(m.id); return !id || !agentId() || id === agentId(); };
const shell = createShell({
  agent: (m) => setAgent(m.agent && typeof m.agent === 'object' ? m.agent : m),
  turn: (m) => {
    if (!mine(m)) return;
    const run = str(m.run) || str(m.state);
    if (S.agent) {
      if (run) S.agent.run = run;
      if (typeof m.lastMessage === 'string') S.agent.lastMessage = m.lastMessage;
      if (Number.isFinite(+m.turns)) S.agent.turns = +m.turns;
    }
    renderBanner();
    refreshSoon({ full: run !== 'working' });
  },
  touched: (m) => {
    if (!mine(m)) return;
    // { path: the file just edited | null, paths: every file of the turn }
    const p = relTo(S.dir, str(m.path) || str(Array.isArray(m.paths) ? m.paths[m.paths.length - 1] : ''));
    if (!p) return;
    S.touched = p;
    refreshSoon({});
  },
  reveal: (m) => { if (mine(m)) reveal(relTo(S.dir, str(m.path)), +m.line || 0); },
  // The shell's answer to menorah:send. The round is already recorded by then (the review mark has to be
  // taken before the agent edits anything), so a failed delivery keeps the text here to send again.
  sent: (m) => {
    if (!mine(m) || !S.pending) return;
    S.unsent = m.ok === false ? { text: S.pending, error: str(m.error) } : null;
    S.pending = '';
    renderBanner();
  },
  // A click on the toolbar the shell draws in its tab row (?bar=app, see postBar).
  'bar-cmd': (m) => { if (mine(m) && !dialogOpen()) barCmd(str(m.cmd), +m.x || 0); },
  'review-cmd': (m) => { if (!mine(m) || dialogOpen()) return; if (m.cmd === 'send-back') sendBack(); else if (m.cmd === 'approve') approve(); },
});

// In the app the toolbar sits in the shell's tab row, next to Chat, so that the page starts right with
// the changes. An older shell does not ask for it and keeps the bar of the page.
const barOut = shell.embedded && Q.get('bar') === 'app';
el.bar.hidden = barOut;

function setAgent(a) {
  const base = a.base && typeof a.base === 'object' ? str(a.base.branch) : str(a.base);
  const ag = { id: str(a.id), title: str(a.title), prompt: str(a.prompt), lastMessage: str(a.lastMessage), run: str(a.run), turns: +a.turns || 0, branch: str(a.branch), base };
  const repo = str(a.repo) || str(a.repoId), wt = str(a.worktree);
  const moved = (repo && repo !== S.want.repo) || wt !== S.want.wt || (S.agent?.id && ag.id !== S.agent.id);
  S.agent = ag;
  if (moved && repo) {
    S.gone = false;
    S.want = { repo, wt, base, branch: ag.branch };
    return open();
  }
  if (S.ready) { renderSummary(); renderBanner(); postState(); }
}

// ── Review record ───────────────────────────────────────────────────────────────────────────────
// POST /api/git/review is a partial update (review.rs): only the keys that changed are sent. `viewed`
// is a map with null for a mark taken off; `comments` is a list of changes by id ({ id, …fields } to
// add or edit, { id, delete: true } to remove), so `known` remembers what the server has. The server
// owns `round` and `createdAt` of a comment — sending them is refused.
const dirty = new Set();
let saving = Promise.resolve(), saveTimer = 0, known = new Map();
const HEX = /^[0-9a-f]{1,64}$/i;
const wire = (c) => ({ id: c.id, path: c.path, side: c.side, line: c.line, endLine: c.endLine, quote: c.quote.slice(0, 2000), body: c.body.slice(0, 8000), state: c.state });
function commentOps() {
  const ops = [], now = new Set();
  for (const c of S.rev.comments) { now.add(c.id); const w = wire(c); if (known.get(c.id) !== JSON.stringify(w)) ops.push(w); }
  for (const id of known.keys()) if (!now.has(id)) ops.push({ id, delete: true });
  return ops.slice(0, 200);                                  // the server takes 200 changes a request; the rest goes next
}
function saveBody(keys) {
  const body = T();
  for (const k of keys) {
    if (k === 'viewed') body.viewed = { ...S.unmarked, ...Object.fromEntries(Object.entries(S.rev.viewed).filter(([, v]) => HEX.test(v))) };
    else if (k === 'comments') body.comments = commentOps();
    else if (k === 'general') body.general = S.rev.general.slice(0, 8000);
    else body[k] = S.rev[k];
  }
  return body;
}
const sentOps = (ops) => { for (const o of ops || []) { if (o.delete) known.delete(o.id); else known.set(o.id, JSON.stringify(o)); } };
function save(...keys) {
  for (const k of keys) dirty.add(k);
  postState();
  clearTimeout(saveTimer);
  saveTimer = setTimeout(flush, 400);
}
function flush() {
  clearTimeout(saveTimer);
  saving = saving.then(async () => {
    if (!S.revOk) return void dirty.clear();
    for (let i = 0; dirty.size && i < 5; i++) {
      const keys = [...dirty], body = saveBody(keys);
      dirty.clear();
      try {
        await api('/api/git/review?' + tq(), body);
        sentOps(body.comments);
        for (const k in body.viewed || {}) if (body.viewed[k] === null && !(k in S.rev.viewed)) delete S.unmarked[k];
        if (body.comments?.length === 200) dirty.add('comments');
        if (S.saveErr) { S.saveErr = ''; renderBanner(); }
      } catch (e) {
        // Kept for the next save (the next edit, a refresh, or "Save again").
        for (const k of keys) dirty.add(k);
        S.saveErr = e.message;
        renderBanner();
        return;
      }
    }
  });
  return saving;
}
addEventListener('pagehide', () => {
  if (!dirty.size || !S.revOk) return;
  const body = saveBody([...dirty]);
  try { fetch('/api/git/review?' + tq(), { method: 'POST', keepalive: true, headers: { 'content-type': 'application/json', 'x-dev-runner': '1' }, body: JSON.stringify(body) }); } catch { /* leaving anyway */ }
  sentOps(body.comments);
  dirty.clear();
});
async function loadReview() {
  // Edits that did not reach the server yet stay on screen; reading now would drop them.
  if (dirty.size && S.revOk) return;
  try {
    S.rev = normReview(await api('/api/git/review?' + tq()));
    S.revOk = true;
    S.revErr = '';
    known = new Map(S.rev.comments.map((c) => [c.id, JSON.stringify(wire(c))]));
    S.unmarked = {};
  } catch (e) {
    // A server without the review endpoints: the page still shows changes, marks live in memory.
    if (!S.revOk) { S.rev = emptyReview(); known = new Map(); }
    S.revOk = false;
    S.revErr = e.message;
  }
}
// `merged: { pushed }` after Push & open pull request ({ into, sha, at } is written by the server's `ship`).
function notePushed(res) {
  const m = /\bpush\b(?:\s+-u)?\s+(\S+)\s+\S*:refs\/heads\/(\S+)/.exec((res.steps || []).map((s) => s.cmd).join('\n'));
  const to = (m ? `${m[1]}/${m[2]}`.replace(/['"]/g, '') : str(S.detail?.status?.upstream)).slice(0, 300);
  if (!to) return;
  S.rev.merged = { pushed: to };
  save('merged');
}

// ── Loading ─────────────────────────────────────────────────────────────────────────────────────
class Fatal extends Error { constructor(title, text) { super(text); this.title = title; } }

async function resolveTarget() {
  const w = S.want;
  if (!w.repo && !w.wt) throw new Fatal('No repository', 'Open this page from an agent, or add ?repo=…&wt=… to the address.');
  const detailOf = (repo, wt) => api('/api/git/detail?' + qs({ repo, wt }));
  // `repo` is usually the server's id; a directory (or only a worktree path) is looked up in the list.
  let main = w.repo ? await detailOf(w.repo, '').catch(() => null) : null;
  if (!main) {
    const list = await api('/api/git/repos');
    const r = pickRepo(Array.isArray(list) ? list : list.repos || [], w.repo, w.wt);
    if (!r) throw new Fatal('Repository not found', 'This repository is not in the Git view’s list.');
    main = await detailOf(r.id, '');
  }
  const hit = pickWorktree(main, w.wt);
  if (!hit) throw new Fatal('Worktree missing', 'The worktree was removed outside the app. The chat is still there; archive the agent from the sidebar.');
  S.repo = main.id;
  S.wt = hit.rel || '';
  S.dir = hit.path || '';
  S.detail = S.wt ? await detailOf(S.repo, S.wt) : main;
}

function buildScopes(keepId) {
  const before = S.scope ? S.scope.from + '\n' + S.scope.to : '';
  S.scopeList = scopes({ review: S.rev, base: S.rev.base?.branch || '', commits: S.commits });
  S.scope = (keepId && S.scopeList.find((s) => s.id === keepId)) || defaultScope(S.scopeList, S.rev);
  if (before && before !== S.scope.from + '\n' + S.scope.to) S.gen++;   // other endpoints: every card is stale
}

async function open() {
  const id = ++S.openId;
  S.ready = false;
  S.error = '';
  S.pending = '';
  S.unsent = null;
  S.scope = null;
  S.commits = [];
  S.files = [];
  for (const c of S.cards.values()) dropCard(c);
  fatal('Loading…', '');
  try {
    await resolveTarget();
    if (id !== S.openId) return;
    await loadReview();
    if (id !== S.openId) return;
  } catch (e) {
    if (id !== S.openId) return;
    return fatal(e.title || 'Could not open the review', e.message, e.title ? null : open);
  }
  buildScopes();
  S.ready = true;
  el.empty.hidden = true;
  el.sum.hidden = false;
  await loadChanges();
  if (id === S.openId) loadExtras(true);
}

async function loadChanges() {
  const sc = S.scope, id = ++S.listId;
  let res;
  try {
    res = await api('/api/git/changes?' + qs({ ...T(), from: sc.from, to: sc.to }));
  } catch (e) {
    if (id !== S.listId) return;
    S.error = `Could not read the changes (${sc.label}): ${e.message}`;
    S.files = [];
    return render();
  }
  if (id !== S.listId) return;
  S.error = '';
  S.files = normChanges(res);
  S.marks = { from: str(res?.from?.sha), to: str(res?.to?.sha) };
  S.truncated = !!res?.truncated;
  S.skipped = Array.isArray(res?.skipped) ? res.skipped.filter((x) => typeof x === 'string') : [];
  S.sinceCache = new Map();
  render();
  if (S.follow && S.touched && S.byPath.has(S.touched)) reveal(S.touched, 0, true);
  S.touched = '';
}

// Paths that differ between checkpoint n and the working tree (both names of a rename).
function changedSince(n) {
  if (!S.sinceCache.has(n)) {
    S.sinceCache.set(n, api('/api/git/changes?' + qs({ ...T(), from: `cp:${n}`, to: 'work' })).then((r) => {
      const set = new Set();
      for (const f of normChanges(r)) { set.add(f.path); if (f.from) set.add(f.from); }
      return set;
    }));
  }
  return S.sinceCache.get(n);
}

// What happened to the comments already sent: still on the same code (→ where it is now) or the code
// they pointed at has changed (→ outdated). Line numbers of a sent comment are those of the checkpoint
// taken when it was sent.
async function loadFates() {
  const fate = new Map(), diffs = new Map();
  let changed = false;
  for (const cm of S.rev.comments.filter((c) => c.state === 'sent')) {
    const same = { line: cm.line, endLine: cm.endLine };
    const cp = [...S.rev.checkpoints].reverse().find((c) => c.kind === 'review' && c.round === cm.round)?.n ?? S.rev.reviewedCheckpoint;
    if (cp == null) { fate.set(cm.id, same); continue; }
    try {
      if (!(await changedSince(cp)).has(cm.path)) { fate.set(cm.id, same); continue; }
      let r = null;
      if (cm.side === 'new' && cm.line) {
        const k = cp + '\n' + cm.path;
        if (!diffs.has(k)) diffs.set(k, api('/api/git/diff?' + qs({ ...T(), path: cm.path, from: `cp:${cp}`, to: 'work', ctx: 0 })).then((d) => (d.secret || d.cut ? null : parseDiff(d.text || '').hunks)));
        const hunks = await diffs.get(k);
        r = hunks && mapRange(hunks, cm.line, cm.endLine);
      }
      if (r) fate.set(cm.id, { line: r[0], endLine: r[1] });
      else { cm.state = 'outdated'; changed = true; }
    } catch { fate.set(cm.id, same); }
  }
  S.fate = fate;
  if (changed) save('comments');
}

// POST /api/git/review/summary → { items: [{ baseMoved, baseAhead, … } | { error }] }; -1: moved, count unknown
const readMoved = (r) => {
  const it = r?.items?.[0] || {};
  return +it.baseAhead > 0 ? +it.baseAhead : it.baseMoved === true ? -1 : 0;
};
// GET /api/git/mergeable → { mergeable, conflicts: [path], behind, ahead, dirty }
const readConflicts = (r) => (Array.isArray(r?.conflicts) ? r.conflicts.filter((x) => typeof x === 'string' && x) : null);

// Data the first paint does not wait for. `heavy`: also the calls that cost a merge try or a log walk.
async function loadExtras(heavy) {
  const id = S.listId, live = () => id === S.listId, jobs = [];
  const cp = S.rev.reviewedCheckpoint;
  if (cp != null && S.rev.checkpoints.some((c) => c.n === cp)) jobs.push(changedSince(cp).then((set) => { if (live()) S.since = set; }, () => { if (live()) S.since = null; }));
  else S.since = null;
  if (heavy && S.rev.base?.sha) {
    jobs.push(api('/api/git/graph?' + qs({ ...T(), head: 1, n: 300 })).then((g) => {
      if (!live()) return;
      S.commits = branchCommits(g.commits || [], S.rev.base.sha, 50);
      S.scopeList = scopes({ review: S.rev, base: S.rev.base?.branch || '', commits: S.commits });
    }, () => {}));
  }
  if (heavy && S.rev.base?.branch) {
    jobs.push(api('/api/git/review/summary', { items: [T()] }).then((r) => { if (live()) S.baseMoved = readMoved(r); }, () => { if (live()) S.baseMoved = 0; }));
    jobs.push(api('/api/git/mergeable?' + tq()).then((r) => { if (live()) S.conflicts = readConflicts(r); }, () => { if (live()) S.conflicts = null; }));
  }
  await Promise.all(jobs);
  if (!live()) return;
  await loadFates();
  if (!live()) return;
  renderTree();
  renderSummary();
  for (const c of S.cards.values()) { drawHead(c); placeThreads(c); }
  applyFilter();
  postState();
}

let refreshing = null, again = null;
function refresh(opt = {}) {
  if (!S.ready) return Promise.resolve();
  if (refreshing) { again = { full: opt.full || again?.full }; return refreshing; }
  refreshing = (async () => {
    try {
      await flush();
      if (opt.full) {
        try { S.detail = await api('/api/git/detail?' + tq()); } catch { refreshing = null; return S.gone ? undefined : open(); }   // worktree gone, repo removed…
      }
      await loadReview();
      buildScopes(S.scope?.id);
      await loadChanges();
      await loadExtras(!!opt.full);
    } finally {
      refreshing = null;
      if (again) { const a = again; again = null; refresh(a); }
    }
  })();
  return refreshing;
}
const refreshSoon = debounce((o) => refresh(o), 300);
// While the agent works the list follows the working tree; a push from the shell (menorah:touched) is
// faster, this is the safety net.
setInterval(() => {
  if (S.ready && S.agent?.run === 'working' && document.visibilityState === 'visible' && !dialogOpen() && !git.busy) refresh({});
}, 5000);

// ── Derived ─────────────────────────────────────────────────────────────────────────────────────
const commentsOf = (path) => S.rev.comments.filter((c) => c.path === path && (c.state === 'draft' || c.state === 'sent'));
const isChanged = (f) => isStale(S.rev, f) || (!!S.since?.has(f.path) && !isViewed(S.rev, f));
const folded = (c) => (c.fold != null ? c.fold : isViewed(S.rev, c.f));
const statusOf = (path) => (S.detail?.status?.files || []).find((x) => x.path === path);
const editable = (f) => f.st !== 'D' && !f.secret && !f.binary;
function counts() {
  let add = 0, del = 0, viewed = 0;
  for (const f of S.files) { add += f.add; del += f.del; if (isViewed(S.rev, f)) viewed++; }
  return { files: S.files.length, viewed, add, del, drafts: S.rev.comments.filter((c) => c.state === 'draft').length, open: S.rev.comments.filter((c) => c.state === 'sent').length };
}
function visible(f) {
  const q = S.filter;
  if (q.text && !f.path.toLowerCase().includes(q.text) && !(f.from || '').toLowerCase().includes(q.text)) return false;
  if (q.unviewed && isViewed(S.rev, f)) return false;
  if (q.comments && !commentsOf(f.path).length) return false;
  if (q.changed && !isChanged(f)) return false;
  if (q.flag) { const fl = S.flags.find((x) => x.id === q.flag); if (fl?.test && !fl.test(f)) return false; }
  return true;
}
const shownFiles = () => S.order.filter(visible);

const postState = debounce(() => {
  if (!S.ready || !shell.embedded) return;
  const n = counts();
  shell.send('review-state', { agentId: agentId(), files: n.files, viewed: n.viewed, drafts: n.drafts, open: n.open, add: n.add, del: n.del, round: S.rev.round, verdict: S.rev.verdict, merged: !!S.rev.merged, general: !!S.rev.general.trim() });
}, 120);

// After "Archive agent": the worktree is gone, there is nothing left to review on this page.
function archived() {
  S.gone = true;
  S.openId++;
  S.listId++;
  dirty.clear();
  for (const c of [...S.cards.values()]) dropCard(c);
  fatal('Agent archived', 'The worktree was removed. The chat stays in Archived.');
}

// ── Render: frame ───────────────────────────────────────────────────────────────────────────────
function fatal(title, text, retry) {
  S.ready = false;
  clear(el.tree);
  clear(el.banner);
  el.sum.hidden = true;
  el.aiCard.hidden = true;
  el.empty.hidden = false;
  clear(el.empty);
  add(el.empty, [h('b', null, title), text ? h('span', null, text) : null, retry ? h('button', { type: 'button', on: { click: () => retry() } }, 'Try again') : null]);
}

function render() {
  S.byPath = new Map(S.files.map((f) => [f.path, f]));
  S.flags = gitFlags(S.files);
  if (S.conflicts?.length) { const set = new Set(S.conflicts); S.flags.push({ id: 'conflicts', label: `Conflicts with ${baseName() || 'base'} · ${plural(set.size, 'file')}`, cls: 'bad', test: (f) => set.has(f.path) }); }
  if (S.filter.flag && !S.flags.some((x) => x.id === S.filter.flag)) S.filter.flag = '';
  S.order = treeRows(S.files, { flat: S.flat }).filter((r) => r.file).map((r) => r.file);
  if (S.cur && !S.byPath.has(S.cur)) { S.cur = ''; S.hunk = -1; }
  renderBar();
  renderTree();
  renderCards();
  renderSummary();
  renderAi();
  renderBanner();
  renderEmpty();
  postState();
}

function renderBar() {
  clear(el.scope).append('Scope: ', h('b', null, S.scope?.label || '—'), ' ▾');
  for (const b of el.mode.querySelectorAll('button')) {
    const on = (b.dataset.mode === 'split') === S.split;
    b.classList.toggle('on', on);
    b.setAttribute('aria-pressed', on ? 'true' : 'false');
  }
  const q = S.filter, n = +q.unviewed + +q.comments + +q.changed + (q.flag ? 1 : 0);
  el.filter.textContent = n ? `Filter · ${n} ▾` : 'Filter ▾';
  el.filter.classList.toggle('on', n > 0);
  el.follow.hidden = !shell.embedded;
  el.follow.classList.toggle('on', S.follow);
  el.follow.setAttribute('aria-pressed', S.follow ? 'true' : 'false');
  renderProgress();
}
function renderProgress() {
  const n = counts();
  postBar(n);
  el.vt.textContent = n.files ? `${n.viewed} / ${n.files} viewed` : '';
  el.prog.style.width = n.files ? Math.round((n.viewed / n.files) * 100) + '%' : '0';
  el.send.textContent = n.drafts ? `Send back (${n.drafts})` : 'Send back';
  if (document.activeElement !== el.gen && el.gen.value !== S.rev.general) el.gen.value = S.rev.general;
}

let barSig = '';
function postBar(n) {
  if (!barOut) return;
  const q = S.filter;
  const m = { agentId: agentId(), scope: S.scope?.label || '', split: S.split, filter: +q.unviewed + +q.comments + +q.changed + (q.flag ? 1 : 0), follow: S.follow, files: n.files, viewed: n.viewed, ai: aiState() };
  const sig = JSON.stringify(m);
  if (sig !== barSig) { barSig = sig; shell.send('bar', m); }
}

function renderBanner() {
  clear(el.banner);
  const bn = (cls, ...kids) => el.banner.append(h('div', { class: 'bn ' + cls, role: cls === 'bad' ? 'alert' : 'status' }, kids));
  const btn = (label, fn) => h('button', { type: 'button', on: { click: fn } }, label);
  if (S.agent?.run === 'working') bn('', 'Agent is working · showing live changes');
  if (S.error) bn('bad', S.error, btn('Try again', () => refresh({ full: true })), S.scope && S.scope.id !== 'work' ? btn('Show uncommitted only', () => setScope(S.scopeList.find((s) => s.id === 'work'))) : null);
  if (S.ready && !S.revOk) bn('warn', `Review progress is not saved (${S.revErr}). Viewed marks and comments last until this page closes.`);
  if (S.unsent) {
    const { text, error } = S.unsent;
    bn('bad', `The feedback did not reach the agent${error ? ` (${error})` : ''}. It is already recorded as sent on this page.`,
      btn('Send again', () => { S.unsent = null; S.pending = text; if (!shell.send('send', { agentId: agentId(), text })) S.unsent = { text, error: 'not connected to the app' }; renderBanner(); }),
      btn('Copy message', async () => toast((await copy(text)) ? 'Message copied.' : 'Could not copy the message.')));
  }
  if (S.saveErr) bn('warn', `Could not save review progress: ${S.saveErr}`, btn('Save again', () => flush()));
  const m = S.rev.merged;
  if (m) bn('', m.into ? `Merged into ${m.into}.` : typeof m.pushed === 'string' ? `Pushed to ${m.pushed}.` : 'Pushed.');
  else if (S.rev.verdict === 'approved') bn('', 'Approved — ready to merge.', btn('Withdraw approval', () => { S.rev.verdict = null; save('verdict'); renderBanner(); }));
}

function renderEmpty() {
  const none = S.ready && !S.files.length && !S.error;
  el.empty.hidden = !none;
  if (!none) return;
  clear(el.empty);
  const id = S.scope?.id || '';
  const commits = S.commits.length;
  add(el.empty, [
    h('b', null, id === 'review' ? 'Nothing changed since your last review.' : id === 'work' ? 'Nothing uncommitted.' : id === 'base' ? 'No changes.' : 'No changes in this scope.'),
    id === 'base' ? h('span', null, 'The agent answered without editing files.') : null,
    id === 'work' && commits ? h('span', null, `${plural(commits, 'commit')} on the branch — choose “All changes” in Scope to review them.`) : null,
  ]);
}

// ── Render: file list ───────────────────────────────────────────────────────────────────────────
const pm = (f) => h('span', { class: 'pm' }, f.add ? h('b', null, '+' + f.add) : null, f.add && f.del ? ' ' : null, f.del ? h('s', null, '−' + f.del) : null);

function fileRow(r) {
  const f = r.file, v = isViewed(S.rev, f), n = commentsOf(f.path).length;
  return h('div', { class: 'f' + (v ? ' v' : '') + (S.cur === f.path ? ' on' : ''), dataset: { path: f.path }, title: f.from ? `${f.from} → ${f.path}` : f.path, style: { paddingLeft: 14 + r.depth * 10 + 'px' } },
    h('button', { class: 'cb' + (v ? ' y' : ''), type: 'button', role: 'checkbox', 'aria-checked': v ? 'true' : 'false', 'aria-label': `Viewed: ${f.path}` }),
    h('span', { class: 'sx ' + f.st, title: { A: 'Added', M: 'Modified', D: 'Deleted', R: 'Renamed', C: 'Copied', T: 'Type changed' }[f.st] }, f.st),
    h('button', { class: 'n', type: 'button' }, isChanged(f) ? h('span', { class: 'dot', title: 'Changed since last review' }) : null, r.name, n ? h('span', { class: 'cc' }, ` · ${plural(n, 'comment')}`) : null),
    pm(f));
}
function renderTree() {
  const files = S.files.filter(visible);
  clear(el.tree);
  S.rows = new Map();
  if (!files.length) return void el.tree.append(h('div', { class: 'none' }, S.files.length ? 'No file matches the filter.' : S.ready ? 'No changed files.' : ''));
  for (const r of treeRows(files, { flat: S.flat })) {
    if (r.group) el.tree.append(h('div', { class: 'dir' }, `Generated and lock files · ${r.count} (folded)`));
    else if (r.dir) el.tree.append(h('div', { class: 'dir', title: r.path, style: { paddingLeft: 6 + r.depth * 10 + 'px' } }, r.dir + '/'));
    else { const row = fileRow(r); S.rows.set(r.file.path, { el: row, r }); el.tree.append(row); }
  }
}
function updateRow(f) {
  const x = S.rows.get(f.path);
  if (!x) return;
  const row = fileRow({ ...x.r, file: f });
  x.el.replaceWith(row);
  x.el = row;
}

// ── Render: cards ───────────────────────────────────────────────────────────────────────────────
const load = pool(6, true);
const io = new IntersectionObserver((es) => {
  for (const e of es) {
    const c = S.cards.get(e.target.dataset.path);
    if (!c) continue;
    c.near = e.isIntersecting;
    if (c.near) want(c);
  }
}, { root: el.diff, rootMargin: '700px 0px' });

function newCard(f) {
  const head = h('div', { class: 'fh' }), tz = h('div', { class: 'tz' }), body = h('div', { class: 'cbody' });
  const box = h('section', { class: 'card', dataset: { path: f.path }, 'aria-label': f.path }, head, tz, body);
  io.observe(box);
  return { el: box, head, tz, body, f, key: '', state: 'idle', near: false, web: false, fold: null, force: false, d: null, view: null, cut: false, ctx: null, total: null, noExpand: false };
}
function dropCard(c) {
  io.unobserve(c.el);
  c.el.remove();
  S.cards.delete(c.f.path);
}
function renderCards() {
  const seen = new Set();
  let prev = el.sum;
  for (const f of S.order) {
    const key = [S.gen, f.sha, f.st, f.add, f.del, f.from || ''].join('|');
    let c = S.cards.get(f.path);
    if (!c) S.cards.set(f.path, c = newCard(f));
    c.f = f;
    if (c.key !== key) { c.key = key; resetCard(c); } else drawHead(c);
    if (prev.nextElementSibling !== c.el) prev.after(c.el);
    prev = c.el;
    c.el.classList.toggle('hide', !visible(f));
    c.el.classList.toggle('cur', S.cur === f.path);
    seen.add(f.path);
  }
  for (const c of [...S.cards.values()]) if (!seen.has(c.f.path)) dropCard(c);
}
function applyFilter() {
  renderBar();
  renderTree();
  for (const c of S.cards.values()) c.el.classList.toggle('hide', !visible(c.f));
}

function drawHead(c) {
  const f = c.f, fold = folded(c), n = commentsOf(f.path).length;
  clear(c.head);
  add(c.head, [
    h('button', { class: 'ghost', type: 'button', dataset: { act: 'fold' }, 'aria-expanded': fold ? 'false' : 'true', 'aria-label': fold ? 'Unfold file' : 'Fold file', title: 'Fold or unfold (X)' }, fold ? '▸' : '▾'),
    h('label', null, h('input', { type: 'checkbox', checked: isViewed(S.rev, f), dataset: { act: 'viewed' } }), 'Viewed'),
    h('span', { class: 'p', title: f.path, dataset: { act: 'fold' } }, f.from ? h('span', { class: 'old' }, f.from + ' → ') : null, f.path),
    h('span', { class: 'sx ' + f.st }, f.st),
    pm(f),
    isChanged(f) ? h('span', { class: 'tag sent', title: 'Changed since last review' }, 'changed') : null,
    n ? h('span', { class: 'muted' }, plural(n, 'comment')) : null,
    h('span', { class: 'sp' }),
    asWeb(f) ? h('span', { class: 'seg', role: 'group', 'aria-label': 'Show the file as' },
      [['code', 'Code', 'The changed lines (W)'], ['web', 'Web', 'Render the file as a web page (W)']].map(([id, label, title]) =>
        h('button', { type: 'button', title, dataset: { act: 'as-' + id }, class: (id === 'web') === c.web ? 'on' : null, 'aria-pressed': (id === 'web') === c.web ? 'true' : 'false' }, label))) : null,
    asWeb(f) && webSrc(f) ? h('button', { class: 'ghost', type: 'button', title: 'Show the web page in the whole window (Z)', dataset: { act: 'web-full' } }, '⤢ Full size') : null,
    h('button', { class: 'ghost', type: 'button', dataset: { act: 'menu' }, 'aria-haspopup': 'menu', 'aria-label': `Actions for ${f.path}` }, '⋯'),
  ]);
  c.el.classList.toggle('folded', fold);
  c.body.hidden = fold;
  c.tz.hidden = fold;
}

const note = (text, ...kids) => h('div', { class: 'fold' }, text, kids.length ? ' ' : null, kids);
const composerHasFocus = (c) => !!document.activeElement?.matches?.('.thread[data-composer] textarea') && c.el.contains(document.activeElement);

function resetCard(c) {
  const focus = composerHasFocus(c);
  Object.assign(c, { state: 'idle', force: false, d: null, view: null, cut: false, ctx: null, total: null, noExpand: false });
  clear(c.body);
  c.body.className = 'cbody ph';
  // roughly the height the diff will take, so the scrollbar does not jump as cards fill in
  c.body.style.minHeight = Math.min(900, 30 + (c.f.add + c.f.del + 6) * 19) + 'px';
  drawHead(c);
  placeThreads(c, focus);
  want(c);
}
// Fills the body with something that is not a diff; the card waits there until forced or reset.
function hold(c, ...kids) {
  c.state = 'held';
  c.body.className = 'cbody';
  c.body.style.minHeight = '';
  add(clear(c.body), kids);
}
// An .html file can be shown as the page it is, next to its diff (Code | Web in the card's header).
const asWeb = (f) => /\.html?$/i.test(f.path) && !f.secret && !f.binary;
function setWeb(c, on) {
  if (c.web === on || !asWeb(c.f)) return;
  c.web = on;
  c.view = null;
  c.near = true;
  if (folded(c)) c.fold = false;
  drawHead(c);
  if (!on && c.d) { c.state = 'done'; return paint(c); }
  c.state = 'idle';
  placeThreads(c, false);   // no lines to hang on in Web: the threads move to the top of the card
  want(c);
}
const IMG_RE = /\.(png|jpe?g|gif|webp|ico)$/i;
function want(c) {
  if (c.state !== 'idle' || !c.near || folded(c) || c.el.classList.contains('hide')) return;
  const f = c.f, big = f.add + f.del;
  const loadBtn = h('button', { type: 'button', dataset: { act: 'force' } }, 'Load diff');
  if (f.secret) return hold(c, note('Secret file changed. Its content is never shown here.'));
  if (f.binary) return hold(c, IMG_RE.test(f.path) ? images(f) : note('Binary file changed.'));
  if (c.web && asWeb(f)) return hold(c, webPage(f));
  if (!c.force) {
    if (f.generated) return hold(c, note(`Generated file · ${big} changed ${big === 1 ? 'line' : 'lines'}, folded.`, loadBtn));
    if (big > 2000) return hold(c, note(`Large diff · ${big} changed lines.`, loadBtn));
    if (f.st === 'R' && !big) return hold(c, note('Renamed without changes.'));
  }
  c.state = 'loading';
  const key = c.key, sc = S.scope;
  load(() => (c.key === key ? api('/api/git/diff?' + qs({ ...T(), path: f.path, from: sc.from, to: sc.to, ctx: 3 })) : null)).then((r) => {
    if (c.key !== key || !r) return;
    if (r.secret) return hold(c, note('Secret file changed. Its content is never shown here.'));
    c.d = parseDiff(r.text || '');
    c.cut = !!r.cut;
    c.state = 'done';
    paint(c);
  }, (e) => {
    if (c.key !== key || c.web) return;
    hold(c, h('div', { class: 'fold err' }, `Could not load the diff: ${e.message} `, h('button', { type: 'button', dataset: { act: 'force' } }, 'Try again')));
  });
}

// Before and after of an image, read through /git-view (the server refuses secret files there too).
// The change list names the commit behind each side; the working tree is read as "work".
const viewRev = (m) => { const x = m === 'work' ? m : m === S.scope.from ? S.marks.from : S.marks.to; return x === 'work' || /^[0-9a-f]{7,64}$/i.test(x) ? x : ''; };
const viewUrl = (r, p) => `/git-view/${encodeURIComponent(S.repo)}/${encodeURIComponent(S.wt || '~')}/${encodeURIComponent(r)}/${p.split('/').map(encodeURIComponent).join('/')}`;
// The page as it is after the change (before it, for a deleted file). An agent wrote it, so it runs without
// this origin: the frame's sandbox and the CSP of /git-view both leave out allow-same-origin.
function webSrc(f) {
  const gone = f.st === 'D', r = viewRev(gone ? S.scope.from : S.scope.to);
  return r && viewUrl(r, gone ? f.from || f.path : f.path);
}
const webFrame = (f, src) => h('iframe', { class: 'web', title: `Web page: ${f.path}`, src, sandbox: 'allow-scripts allow-popups allow-popups-to-escape-sandbox allow-forms allow-modals allow-downloads' });
function webPage(f) {
  const src = webSrc(f);
  if (!src) return note('This version cannot be shown as a web page.');
  return [f.st === 'D' ? note('The file is deleted. This is the page before the change.') : null, webFrame(f, src)];
}
// The page over the whole window: the shell stretches this frame over its sidebar and the Chat column
// (menorah:full). Zoom scales the frame, so at 50% the page is laid out twice as wide.
const ZOOMS = [25, 33, 50, 67, 75, 90, 100, 110, 125, 150, 175, 200, 250, 300];
function openWebFull(f) {
  const src = webSrc(f);
  if (!src) return toast('This version cannot be shown as a web page.');
  const frame = webFrame(f, src);
  let z = 100;
  const zoom = (to) => {
    z = to;
    const size = `${10000 / z}%`;
    Object.assign(frame.style, { width: size, height: size, transform: z === 100 ? '' : `scale(${z / 100})` });
    d.button('zoom').textContent = `${z}%`;
  };
  const by = (n) => zoom(ZOOMS[Math.max(0, Math.min(ZOOMS.length - 1, ZOOMS.indexOf(z) + n))]);
  const more = () => by(1), less = () => by(-1), reset = () => zoom(100);
  const d = openDialog({
    title: f.st === 'D' ? `${f.path} (before the change)` : f.path,
    body: frame,
    buttons: [
      { label: '−', title: 'Zoom out (−)', run: less }, { label: '100%', id: 'zoom', title: 'Back to 100% (0)', run: reset }, { label: '+', title: 'Zoom in (+)', run: more },
      { label: 'Reload', title: 'Load the page again (R)', run: () => { frame.src = src; } },
      { label: 'Close', kbd: 'Esc', primary: true },
    ],
    keys: { '+': more, '=': more, '-': less, 0: reset, r: () => { frame.src = src; }, z: () => d.close() },
    onClose: () => shell.send('full', { on: false }),
  });
  d.el.classList.add('webfull');
  shell.send('full', { on: true });
}
function images(f) {
  const sc = S.scope, rev = viewRev, url = viewUrl;
  const fig = (label, r, p) => {
    const cap = h('figcaption', null, label);
    if (!r) return h('figure', null, cap, h('div', { class: 'faint' }, 'No preview for this side.'));
    const img = h('img', { alt: `${label}: ${p}`, loading: 'lazy' });
    img.addEventListener('error', () => img.replaceWith(h('div', { class: 'faint' }, 'Preview not available.')));
    img.src = url(r, p);
    return h('figure', null, img, cap);
  };
  return h('div', { class: 'imgs' },
    f.st === 'A' ? h('figure', null, h('figcaption', null, 'Before: no file')) : fig(sc.from === 'base' ? 'Before (base when the agent started)' : 'Before', rev(sc.from), f.from || f.path),
    f.st === 'D' ? h('figure', null, h('figcaption', null, 'After: deleted')) : fig('After', rev(sc.to), f.path));
}

function hunkActs(c) {
  const b = (label, act, title) => h('button', { type: 'button', class: 'ghost', dataset: { act }, title }, label);
  return [
    b('Comment', 'h-comment', 'Comment on this hunk (C)'),
    editable(c.f) ? b('Edit', 'h-edit', 'Edit the file at this hunk (E)') : null,
    S.scope.to === 'work' && !c.cut && S.detail && !S.detail.readOnly ? b('Discard hunk', 'h-discard', 'Take this hunk out of the working tree') : null,
  ];
}

function paint(c) {
  if (c.web) return;   // the diff arrived while the page is shown; Code paints it
  const d = c.d, f = c.f;
  c.body.className = 'cbody';
  c.body.style.minHeight = '';
  clear(c.body);
  if (d.binary && !d.hunks.length) return void add(c.body, [IMG_RE.test(f.path) ? images(f) : note('Binary file changed.')]) || placeThreads(c);
  const modes = d.meta.filter((l) => /^(old mode|new mode)/.test(l));
  c.view = renderDiff(d, { lang: langOf(f.path), split: S.split, expand: f.st !== 'A' && f.st !== 'D' && !c.noExpand && !c.cut, total: c.total, acts: () => hunkActs(c) });
  add(c.body, [
    modes.length ? h('div', { class: 'metas' }, modes.join('\n')) : null,
    c.cut ? note('The diff is over 400 KB — only the first part is shown.') : null,
    d.hunks.length ? null : note(f.st === 'A' ? 'Empty file added.' : f.st === 'D' ? 'Empty file deleted.' : modes.length ? 'Only the file mode changed.' : 'No text changes.'),
    c.view.nodes,
  ]);
  placeThreads(c, false);
  if (S.cur === f.path) markHunk(false);
  if (S.flash?.path === f.path) flash(c);
}

// "↕ Show more": the hidden lines come from the same diff asked with the whole file as context.
async function expand(c, gap, n) {
  if (!c.d) return;
  if (!c.ctx) {
    const key = c.key, sc = S.scope;
    try {
      const r = await api('/api/git/diff?' + qs({ ...T(), path: c.f.path, from: sc.from, to: sc.to, ctx: 100000 }));   // the server's maximum = the whole file
      if (c.key !== key) return;
      if (r.cut || r.secret) { c.noExpand = true; paint(c); return toast('The file is too large to show more lines here.'); }
      c.ctx = contextMap(parseDiff(r.text || ''));
      c.total = c.ctx.size ? Math.max(...c.ctx.keys()) : 0;
    } catch (e) { return toast(e.message); }
  }
  const got = expandGap(c.d, c.ctx, gap, n === 'all' ? 1e9 : +n || 20);
  if (!got && gap < c.d.hunks.length) toast('No more lines there.');
  paint(c);
}

// ── Comments ────────────────────────────────────────────────────────────────────────────────────
const lineLabel = (side, line, endLine) => (!line ? 'whole file' : `line${endLine > line ? 's' : ''} ${line}${endLine > line ? '–' + endLine : ''}${side === 'old' ? ' (removed)' : ''}`);

function threadEl(cm, line, endLine) {
  const draft = cm.state === 'draft';
  const b = (label, act) => h('button', { type: 'button', class: 'link', dataset: { act, id: cm.id } }, label);
  return h('div', { class: 'thread', dataset: { id: cm.id } },
    h('div', { class: 'th' }, h('b', null, 'You'), h('span', { class: 'tag' + (draft ? '' : ' sent') }, draft ? 'draft' : `sent · round ${cm.round}`),
      h('span', { class: 'faint' }, lineLabel(cm.side, line, endLine)), h('span', { class: 'sp' }),
      draft ? [b('Edit', 'c-edit'), b('Fix it myself', 'c-fix'), b('Delete', 'c-del')] : [b('Resolve', 'c-resolve'), b('Send again', 'c-again')]),
    h('div', { class: 'tb' }, cm.body));
}
function composerEl() {
  const k = S.compose;
  const ta = h('textarea', { 'aria-label': 'Comment for the agent', placeholder: 'What should the agent change here?', maxlength: '8000' });
  ta.value = k.text;
  ta.addEventListener('input', () => { k.text = ta.value; });
  ta.addEventListener('keydown', (e) => {
    // ⌘↵ here saves the draft; the page-wide ⌘↵ (Send back) must not fire as well.
    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); saveCompose(); }
    else if (e.key === 'Escape') { e.preventDefault(); cancelCompose(); }
  });
  return h('div', { class: 'thread', dataset: { composer: '1' } },
    h('div', { class: 'th' }, h('b', null, 'You'), h('span', { class: 'tag' }, 'draft'), h('span', { class: 'faint' }, lineLabel(k.side, k.line, k.endLine)), h('span', { class: 'sp' }),
      k.line ? h('span', { class: 'faint' }, 'Shift-click another line for a range') : null),
    ta,
    h('div', { class: 'tf' }, h('button', { type: 'button', dataset: { act: 'k-cancel' } }, 'Cancel'), h('button', { type: 'button', class: 'primary', dataset: { act: 'k-save' } }, 'Save draft', h('span', { class: 'kbd' }, '⌘↵'))));
}

// Hangs every thread of the card under its line; a line that is not on screen (other scope, folded
// context, diff not loaded) sends the thread to the top of the card.
function placeThreads(c, focus = composerHasFocus(c)) {
  for (const t of c.el.querySelectorAll('.thread')) t.remove();
  for (const r of c.el.querySelectorAll('.ln.pick')) r.classList.remove('pick');
  const path = c.f.path;
  const hang = (side, line, endLine, node) => {
    let row = c.view && line ? c.view.rows[side].get(endLine) || c.view.rows[side].get(line) : null;
    if (!row || !row.isConnected) { node.classList.add('file'); c.tz.append(node); return; }
    while (row.nextElementSibling?.classList.contains('thread')) row = row.nextElementSibling;
    row.after(node);
  };
  for (const cm of S.rev.comments) {
    if (cm.path !== path || (cm.state !== 'draft' && cm.state !== 'sent') || S.compose?.id === cm.id) continue;
    const at = cm.state === 'sent' ? S.fate.get(cm.id) : null;
    const line = at?.line || cm.line, endLine = at?.line ? at.endLine : cm.endLine;
    hang(cm.side, line, endLine, threadEl(cm, line, endLine));
  }
  const k = S.compose;
  if (k && k.path === path) {
    if (c.view && k.line) for (const [no, row] of c.view.rows[k.side]) if (no >= k.line && no <= k.endLine) row.classList.add('pick');
    const node = composerEl();
    hang(k.side, k.line, k.endLine, node);
    if (focus) node.querySelector('textarea').focus();
  }
}

function quoteOf(c, side, line, endLine) {
  if (!c.d || !line) return '';
  const out = [];
  for (const hk of c.d.hunks) for (const l of hk.lines) {
    const no = side === 'old' ? (l.t === '-' ? l.o : 0) : l.t !== '-' ? l.n : 0;
    if (no >= line && no <= endLine && out.length < 20) out.push(l.text.replace(/\r$/, ''));
  }
  return out.join('\n').slice(0, 2000);
}
function compose(c, side, line, endLine, cm) {
  const old = S.compose && S.compose.path !== c.f.path ? S.cards.get(S.compose.path) : null;
  S.compose = { path: c.f.path, side, line, endLine, quote: cm ? cm.quote : quoteOf(c, side, line, endLine), id: cm?.id || null, text: cm?.body || (S.compose?.path === c.f.path && !S.compose.id ? S.compose.text : '') };
  if (old) placeThreads(old, false);
  if (folded(c)) { c.fold = false; drawHead(c); want(c); }
  placeThreads(c, true);
}
function afterComments(path) {
  const c = S.cards.get(path), f = S.byPath.get(path);
  if (c) { drawHead(c); placeThreads(c, false); }
  if (f) updateRow(f);
  renderProgress();
  renderSummary();
  if (S.filter.comments) applyFilter();
}
function saveCompose() {
  const k = S.compose;
  if (!k) return;
  const body = k.text.trim();
  if (!body) return cancelCompose();
  const cm = k.id && S.rev.comments.find((x) => x.id === k.id);
  if (cm) cm.body = body;
  else S.rev.comments.push({ id: newCommentId(), path: k.path, side: k.side, line: k.line, endLine: k.endLine, quote: k.quote, body, state: 'draft', round: S.rev.round, createdAt: Date.now() });
  S.compose = null;
  save('comments');
  afterComments(k.path);
}
function cancelCompose() {
  const k = S.compose;
  if (!k) return;
  S.compose = null;
  afterComments(k.path);
}
function commentAct(act, cm, c) {
  const list = S.rev.comments, at = S.fate.get(cm.id);
  if (act === 'c-edit') return compose(c, cm.side, cm.line, cm.endLine, cm);
  if (act === 'c-fix') return openEditor(X, cm.path, cm.side === 'new' ? cm.line : 0);
  if (act === 'c-del') {
    const i = list.indexOf(cm);
    list.splice(i, 1);
    toast('Comment deleted.', { action: 'Undo', run: () => { list.splice(Math.min(i, list.length), 0, cm); save('comments'); afterComments(cm.path); } });
  } else if (act === 'c-resolve') cm.state = 'resolved';
  else if (act === 'c-again') {
    // The same remark goes into the next message; the old entry is closed so it is not counted twice.
    list.push({ ...cm, id: newCommentId(), state: 'draft', line: at?.line || cm.line, endLine: at?.line ? at.endLine : cm.endLine, round: S.rev.round, createdAt: Date.now() });
    cm.state = 'resolved';
  } else return;
  save('comments');
  afterComments(cm.path);
}

// Gutter: press on a line, drag over more lines, release → composer for the range. Shift-click
// stretches the range of the composer that is open.
let drag = null;
const cardOf = (node) => { const x = node.closest('.card[data-path]'); return x ? S.cards.get(x.dataset.path) : null; };
const gutterLine = (c, g) => {
  const l = c.d?.hunks[+g.closest('.ln').dataset.h]?.lines[+g.dataset.i];
  return l ? { side: g.dataset.side, no: g.dataset.side === 'old' ? l.o : l.n } : null;
};
function showPick(c, side, a, b) {
  for (const r of c.el.querySelectorAll('.ln.pick')) r.classList.remove('pick');
  for (const [no, row] of c.view.rows[side]) if (no >= Math.min(a, b) && no <= Math.max(a, b)) row.classList.add('pick');
}
el.diff.addEventListener('mousedown', (e) => {
  const g = e.target.closest('button.g');
  if (!g || e.button) return;
  const c = cardOf(g), ln = c && c.view && gutterLine(c, g);
  if (!ln) return;
  e.preventDefault();
  const k = S.compose;
  if (e.shiftKey && k && k.path === c.f.path && k.side === ln.side && k.line) {
    const a = Math.min(k.line, ln.no), b = Math.max(k.endLine, ln.no);
    Object.assign(k, { line: a, endLine: b, quote: k.id ? k.quote : quoteOf(c, k.side, a, b) });
    return placeThreads(c, true);
  }
  drag = { c, side: ln.side, a: ln.no, b: ln.no };
  showPick(c, ln.side, ln.no, ln.no);
});
el.diff.addEventListener('mouseover', (e) => {
  if (!drag) return;
  const row = e.target.closest('.ln');
  const g = row && cardOf(row) === drag.c ? row.querySelector(`.g[data-side="${drag.side}"]`) : null;
  const ln = g && gutterLine(drag.c, g);
  if (!ln) return;
  drag.b = ln.no;
  showPick(drag.c, drag.side, drag.a, drag.b);
});
addEventListener('mouseup', () => {
  if (!drag) return;
  const d = drag;
  drag = null;
  if (d.c.view) compose(d.c, d.side, Math.min(d.a, d.b), Math.max(d.a, d.b));
});

// ── Viewed ──────────────────────────────────────────────────────────────────────────────────────
function setViewed(f, on) {
  if (on) { S.rev.viewed[f.path] = viewedKey(f); delete S.unmarked[f.path]; }
  else { delete S.rev.viewed[f.path]; S.unmarked[f.path] = null; }
  save('viewed');
  const c = S.cards.get(f.path);
  if (c) { c.fold = null; drawHead(c); want(c); }
  updateRow(f);
  renderProgress();
  if (S.filter.unviewed || S.filter.changed) applyFilter();
}

// ── Card actions ────────────────────────────────────────────────────────────────────────────────
const savedCheckpoint = (res) => (res.steps || []).map((s) => /^Save checkpoint (\d+)/.exec(s.cmd || '')).find(Boolean)?.[1];
async function discardHunk(c, hi) {
  const hk = c.d?.hunks[hi];
  if (!hk) return;
  // The server builds the patch around this one hunk, checks that it still matches the file, and shows
  // it back in the dry run (plan.patch); it saves a checkpoint before reversing anything.
  const res = await git.act('discard-hunk', { path: c.f.path, hunk: hunkText(hk) }, { okLabel: 'Discard hunk', danger: true });
  if (res?.ok) { const n = savedCheckpoint(res); toast(n ? `Hunk discarded. Checkpoint ${n} keeps the state before it.` : 'Hunk discarded.'); }
}
async function discardFile(f) {
  const res = await git.act('discard', { paths: [f.path] }, { okLabel: 'Discard', danger: true });
  if (res?.ok) { const n = savedCheckpoint(res); toast(n ? `Uncommitted changes discarded. Checkpoint ${n} keeps the state before it.` : 'Uncommitted changes discarded.'); }
}
function cardMenu(c, anchor) {
  const f = c.f, st = statusOf(f.path);
  openMenu(anchor, [
    editable(f) ? { label: 'Edit file', sub: 'E', run: () => openEditor(X, f.path, 0) } : null,
    { label: 'Comment on file', run: () => compose(c, 'new', 0, 0) },
    { label: 'Copy path', run: async () => toast((await copy(f.path)) ? 'Path copied.' : 'Could not copy the path.') },
    st && S.scope.to === 'work' && (st.xy === '??' || (st.xy || '')[1] !== '.') ? { label: 'Discard uncommitted changes…', danger: true, run: () => discardFile(f) } : null,
  ]);
}

el.diff.addEventListener('click', (e) => {
  const c = cardOf(e.target), t = e.target.closest('[data-act], [data-exp]');
  if (!c || !t || !c.el.contains(t)) return;
  if (t.dataset.exp) return void expand(c, +t.dataset.gap, t.dataset.exp);
  const act = t.dataset.act, hi = +(t.closest('.hunk')?.dataset.h ?? -1);
  if (act.startsWith('c-')) { const cm = S.rev.comments.find((x) => x.id === t.dataset.id); return cm ? void commentAct(act, cm, c) : undefined; }
  if (act === 'k-save') return saveCompose();
  if (act === 'k-cancel') return cancelCompose();
  if (act === 'viewed') return setViewed(c.f, t.checked);
  if (act === 'fold') { c.fold = !folded(c); drawHead(c); return want(c); }
  if (act === 'as-web' || act === 'as-code') { setWeb(c, act === 'as-web'); c.head.querySelector('.seg .on')?.focus(); return; }
  if (act === 'web-full') return openWebFull(c.f);
  if (act === 'menu') return cardMenu(c, t);
  if (act === 'force') { c.force = true; c.state = 'idle'; c.near = true; return want(c); }
  if (hi < 0) return;
  setCur(c.f.path);
  S.hunk = hi;
  markHunk(false);
  if (act === 'h-comment') commentOnHunk(c, hi);
  else if (act === 'h-edit') openEditor(X, c.f.path, c.d.hunks[hi]?.newStart || 0);
  else if (act === 'h-discard') discardHunk(c, hi);
});
function commentOnHunk(c, hi) {
  const hk = c.d?.hunks[hi];
  if (!hk) return;
  const l = hk.lines.find((x) => x.t === '+') || hk.lines.find((x) => x.t === '-') || hk.lines[0];
  if (l) compose(c, l.t === '-' ? 'old' : 'new', l.t === '-' ? l.o : l.n, l.t === '-' ? l.o : l.n);
}

// ── Summary card ────────────────────────────────────────────────────────────────────────────────
function clamp(text, lines) {
  const dd = h('dd', { class: 'clamp' + lines }, h('div', { class: 'tx' }, text));
  if (text.length > lines * 90 || text.split('\n').length > lines) {
    const b = h('button', { type: 'button', class: 'link', 'aria-expanded': 'false', on: { click: () => { const on = dd.classList.toggle('open'); b.textContent = on ? 'Show less' : 'Show more'; b.setAttribute('aria-expanded', on ? 'true' : 'false'); } } }, 'Show more');
    dd.append(b);
  }
  return dd;
}
function reveal(path, line = 0, quiet = false) {
  const f = path && S.byPath.get(path);
  if (!f) { if (path && !quiet) toast(`${path} is not among the changes of this scope.`); return; }
  if (!visible(f)) { Object.assign(S.filter, { text: '', unviewed: false, comments: false, changed: false, flag: '' }); el.q.value = ''; applyFilter(); }
  goFile(path, !!line);
  if (line > 0) { S.flash = { path, line }; const c = S.cards.get(path); if (c?.web) setWeb(c, false); else if (c?.view) flash(c); }
}
function flash(c) {
  const row = c.view?.rows.new.get(S.flash.line);
  S.flash = null;
  if (!row) return;
  row.classList.add('flash');
  row.scrollIntoView({ block: 'center' });
  setTimeout(() => row.classList.remove('flash'), 2500);
}

function feedbackBlock() {
  const items = S.rev.comments.filter((c) => c.state === 'sent' || c.state === 'outdated');
  const resolved = S.rev.comments.filter((c) => c.state === 'resolved').length;
  if (!items.length) return null;
  const rounds = [...new Set(items.map((c) => c.round))].sort((a, b) => b - a);
  return rounds.map((r) => h('div', { class: 'fb' },
    h('h4', null, `Round ${r} feedback`, r === rounds[0] && resolved ? h('span', { class: 'faint', style: { fontWeight: '400' } }, ` · ${resolved} resolved`) : null),
    items.filter((c) => c.round === r).map((cm) => {
      const open = cm.state === 'sent', at = S.fate.get(cm.id), line = open && at?.line ? at.line : cm.line, endLine = open && at?.line ? at.endLine : cm.endLine;
      const b = (label, act) => h('button', { type: 'button', class: 'link', on: { click: () => commentAct(act, cm, S.cards.get(cm.path)) } }, label);
      return h('div', { class: 'it' + (open ? ' open' : '') },
        h('span', { class: 'tag' + (open ? '' : ' off') }, open ? 'still open' : 'outdated'),
        h('button', { type: 'button', class: 'link mono', title: open ? 'Go to the line' : 'The code this pointed at has changed — go to the file', on: { click: () => reveal(cm.path, open && cm.side === 'new' ? line : 0) } },
          `${cm.path}${line ? ':' + line + (endLine > line ? '-' + endLine : '') : ''}`),
        h('span', { class: 'a' }, b('Resolve', 'c-resolve'), b('Send again', 'c-again')),
        h('span', { class: 'q' }, cm.body));
    })));
}

function renderSummary() {
  const a = S.agent || {}, n = counts(), base = baseName();
  const dirtyN = (S.detail?.status?.files || []).length, commits = S.commits.length;
  const turns = a.turns || S.rev.checkpoints.filter((c) => c.kind === 'turn').length;
  const dl = h('dl', { class: 'sum' });
  const row = (dt, dd) => dl.append(h('dt', null, dt), dd);
  if (a.prompt) row('Asked', clamp(a.prompt, 2));
  if (a.lastMessage) {
    const dd = clamp(a.lastMessage, 6);
    if (shell.embedded && agentId()) dd.append(' ', h('button', { type: 'button', class: 'link', on: { click: () => shell.send('chat-at', { agentId: agentId(), at: 'last' }) } }, 'Show in chat'));
    row('Agent', dd);
  }
  row('Changes', h('dd', null,
    h('span', null, plural(n.files, 'file'), ' ', h('span', { class: 'pm' }, h('b', null, '+' + n.add), ' ', h('s', null, '−' + n.del)),
      turns ? ` · ${plural(turns, 'turn')}` : '', S.rev.round > 1 ? ` · round ${S.rev.round}` : ''),
    h('div', { class: 'sub' }, S.scope?.label || '', S.scope?.sub ? ` · ${S.scope.sub}` : '',
      commits ? ` · ${plural(commits, 'commit')}, ${dirtyN ? plural(dirtyN, 'uncommitted file') : 'nothing uncommitted'}` : ''),
    n.files > 300 ? h('div', { class: 'sub' }, 'More than 300 files changed — type a folder in “Filter files” to review it in parts.') : null,
    S.truncated ? h('div', { class: 'sub' }, `Only the first ${n.files} files are listed.`) : null,
    S.skipped.length ? h('div', { class: 'sub', title: S.skipped.join('\n') }, `${plural(S.skipped.length, 'untracked file')} left out (secret or over 20 MB): ${S.skipped.slice(0, 3).join(', ')}${S.skipped.length > 3 ? '…' : ''}`) : null));
  const chips = S.flags.map((fl) => h('button', { type: 'button', class: 'chip ' + (fl.cls || '') + (S.filter.flag === fl.id ? ' on' : ''), 'aria-pressed': S.filter.flag === fl.id ? 'true' : 'false', title: 'Show only these files',
    on: { click: () => { S.filter.flag = S.filter.flag === fl.id ? '' : fl.id; applyFilter(); renderSummary(); } } }, fl.label));
  const extra = [];
  if (S.baseMoved && base) {
    extra.push(h('span', { class: 'chip warn' }, S.baseMoved > 0 ? `Base moved · ${base} +${plural(S.baseMoved, 'commit')}` : `Base moved · ${base} has new commits`),
      h('button', { type: 'button', class: 'link', on: { click: () => git.act('merge', { branch: base, ff: true }, { okLabel: 'Update' }) } }, `Update from ${base}`));
  }
  if (S.conflicts?.length && base) extra.push(h('button', { type: 'button', class: 'link', on: { click: () => openAskResolve(X, base, S.conflicts) } }, 'Ask agent to resolve'));
  if (chips.length || extra.length) row('Flags', h('dd', null, h('div', { class: 'chips', style: { alignItems: 'center' } }, chips, extra)));
  clear(el.sum);
  add(el.sum, [dl, feedbackBlock()]);
}

// ── AI review ───────────────────────────────────────────────────────────────────────────────────
// Claude reads the diff of the current scope (advise.rs) and names the techniques that would make the
// code easier to maintain and extend: design patterns, refactorings, principles, testing seams. The
// answer is kept per pair of marks, so it stays while you switch scopes and is told apart from a
// working tree that moved on. Nothing here changes a file: "Ask agent" sends the suggestion to the
// agent through the shell, like Send back.
const AI_KIND = { 'design-pattern': 'Design pattern', refactor: 'Refactoring', maintainability: 'Maintainability', extensibility: 'Extensibility', smell: 'Code smell', testing: 'Testing' };
const aiKey = () => `${S.repo}|${S.wt}|${S.marks.from}|${S.marks.to}`;
// → { e, stale } · the answer for exactly these marks, or the last one of this scope (stale) · null
function aiEntry() {
  if (!S.ready || !S.scope) return null;
  const e = S.ai.get(aiKey());
  if (e) return { e, stale: false };
  const l = S.aiLast;
  return l && l.scopeId === S.scope.id && l.repo === S.repo && l.wt === S.wt && l.e.state === 'done' ? { e: l.e, stale: true } : null;
}
const aiState = () => { const x = aiEntry(); return !x ? '' : x.e.state === 'busy' ? 'busy' : x.e.state === 'done' ? 'done' : ''; };

async function aiReview() {
  if (!S.ready || !S.scope) return;
  if (!S.files.length) return toast('No changes to review in this scope.');
  const key = aiKey(), cur = S.ai.get(key);
  if (cur?.state === 'busy') return toast('Claude is still reading this change.');
  const e = { state: 'busy', res: null, err: '', hidden: new Set(), open: new Set(), scope: S.scope.label, files: S.files.length };
  S.ai.set(key, e);
  for (const k of S.ai.keys()) { if (S.ai.size <= 12) break; if (S.ai.get(k).state !== 'busy') S.ai.delete(k); }
  renderAi();
  renderProgress();
  try {
    e.res = normAdvise(await api('/api/git/review-advise', { ...T(), from: S.scope.from, to: S.scope.to, note: S.agent?.prompt || '' }));
    e.state = 'done';
    S.aiLast = { scopeId: S.scope.id, repo: S.repo, wt: S.wt, e };
    const r = e.res;
    if (r.omitted.length) toast(`The change was large — Claude read ${r.files} of ${r.files + r.omitted.length} files.`);
    else if (r.cut) toast('The diff was long — Claude only read the first part.');
  } catch (err) {
    e.state = 'error';
    e.err = err.message;
  }
  renderAi();
  renderProgress();
  if (!el.aiCard.hidden && S.ai.get(aiKey()) === e) el.aiCard.scrollIntoView({ block: 'start' });
}

// The suggestion as a task for the agent (and as the text of Copy).
function aiText(sg) {
  const L = [`Apply this design suggestion from code review: ${sg.title}`];
  const kind = AI_KIND[sg.kind] || sg.kind;
  if (sg.pattern || kind) L.push(`Technique: ${[sg.pattern, kind].filter(Boolean).join(' · ')} (${sg.impact} impact, ${sg.effort} effort)`);
  if (sg.files.length) L.push(`Files: ${sg.files.join(', ')}`);
  L.push('', `Why: ${sg.why}`);
  if (sg.how) L.push('', `How: ${sg.how}`);
  if (sg.example) L.push('', 'Sketch of the shape after the change:', sg.example);
  L.push('', 'Keep the behaviour the same and the existing tests passing. Say what you changed, and what you decided not to change and why.');
  return L.join('\n');
}

function renderAi() {
  const hit = aiEntry();
  el.aiCard.hidden = !hit;
  clear(el.aiCard);
  if (!hit) return;
  const { e, stale } = hit;
  const btn = (label, fn, cls = 'ghost', title) => h('button', { type: 'button', class: cls, title, on: { click: fn } }, label);
  const close = () => { for (const [k, v] of S.ai) if (v === e) S.ai.delete(k); if (S.aiLast?.e === e) S.aiLast = null; renderAi(); renderProgress(); };
  const sub = e.state === 'busy' ? 'Claude is reading the changes…' : e.state === 'error' ? 'Could not review' : `${e.res.model || 'Claude'} · ${e.scope}`;
  el.aiCard.append(h('div', { class: 'aih' }, h('b', null, 'AI review'), h('span', { class: 'muted' }, sub), h('span', { class: 'sp' }),
    e.state === 'busy' ? null : btn(stale ? 'Review again' : 'Run again', aiReview, 'ghost', 'Read the changes again and ask Claude anew'),
    e.state === 'busy' ? null : btn('Close', close, 'ghost', 'Hide this card — AI review in the toolbar brings it back')));
  if (e.state === 'busy') return el.aiCard.append(h('div', { class: 'aib muted', role: 'status' }, `Reading the diff of ${plural(e.files, 'file')} and asking Claude which design patterns and refactorings would help. This usually takes 30–90 seconds.`));
  if (e.state === 'error') return el.aiCard.append(h('div', { class: 'aib err', role: 'alert' }, e.err));
  const r = e.res;
  if (stale) el.aiCard.append(h('div', { class: 'aib note' }, 'The changes moved on since this review — some of it may be out of date.'));
  if (r.overview) el.aiCard.append(h('p', { class: 'aib aiov' }, r.overview));
  if (r.good.length) el.aiCard.append(h('div', { class: 'ail' }, 'Done well'), h('ul', { class: 'good' }, r.good.map((g) => h('li', null, g))));
  const shown = r.suggestions.map((sg, i) => [sg, i]).filter(([, i]) => !e.hidden.has(i));
  el.aiCard.append(h('div', { class: 'ail' }, r.suggestions.length ? `${plural(r.suggestions.length, 'suggestion')} to make it easier to maintain and extend` : 'Suggestions'));
  if (!r.suggestions.length) el.aiCard.append(h('div', { class: 'aib muted' }, 'Nothing to suggest — for a change this size the design is fine as it is.'));
  for (const [sg, i] of shown) {
    const open = e.open.has(i), more = !!(sg.how || sg.example);
    el.aiCard.append(h('div', { class: 'sg ' + sg.impact },
      h('div', { class: 'sgh' },
        h('span', { class: 'tag' + (sg.impact === 'high' ? '' : sg.impact === 'medium' ? ' sent' : ' off') }, `${sg.impact} impact`),
        h('b', null, sg.title),
        sg.pattern ? h('span', { class: 'chip' }, sg.pattern) : null,
        AI_KIND[sg.kind] ? h('span', { class: 'chip' }, AI_KIND[sg.kind]) : null,
        h('span', { class: 'chip' }, `${sg.effort} effort`),
        h('span', { class: 'sp' }),
        more ? btn(open ? 'Less' : 'How', () => { if (open) e.open.delete(i); else e.open.add(i); renderAi(); }, 'link', open ? 'Hide the steps' : 'Show the steps and the code sketch') : null),
      sg.files.length ? h('div', { class: 'sgf' }, sg.files.map((p) => btn(p, () => reveal(p), 'link', 'Go to the file'))) : null,
      sg.why ? h('p', { class: 'sgw' }, sg.why) : null,
      open && sg.how ? [h('div', { class: 'sgl' }, 'How'), h('p', { class: 'sgw' }, sg.how)] : null,
      open && sg.example ? [h('div', { class: 'sgl' }, 'Sketch'), h('pre', { class: 'pre', tabindex: '0' }, sg.example)] : null,
      h('div', { class: 'sga' },
        shell.embedded && agentId() ? btn('Ask agent', () => openAskApply(X, aiText(sg)), 'link', 'Send this suggestion to the agent as a task') : null,
        btn('Copy', async () => toast((await copy(aiText(sg))) ? 'Suggestion copied.' : 'Could not copy the suggestion.'), 'link'),
        btn('Hide', () => { e.hidden.add(i); renderAi(); }, 'link', 'Hide this suggestion'))));
  }
  if (e.hidden.size) el.aiCard.append(h('div', { class: 'aib muted' }, `${plural(e.hidden.size, 'suggestion')} hidden. `, btn('Show all', () => { e.hidden.clear(); renderAi(); }, 'link')));
  const ft = [];
  if (r.files) ft.push(`Claude read ${plural(r.files, 'file')}`);
  if (r.omitted.length) ft.push(`${plural(r.omitted.length, 'file')} left out because the change is too large: ${r.omitted.slice(0, 3).join(', ')}${r.omitted.length > 3 ? '…' : ''}`);
  if (r.secret.length) ft.push(`${plural(r.secret.length, 'secret file')} sent by name only`);
  if (r.cut) ft.push('the diff was cut at the size limit');
  ft.push('suggestions, not verdicts — the code is unchanged until you or the agent act');
  el.aiCard.append(h('div', { class: 'aift' }, ft.join(' · ') + '.'));
}

// ── Navigation ──────────────────────────────────────────────────────────────────────────────────
function setCur(path) {
  if (S.cur === path) return;
  const old = S.cur;
  S.cur = path;
  S.hunk = -1;
  for (const p of [old, path]) {
    if (!p) continue;
    S.cards.get(p)?.el.classList.toggle('cur', p === path);
    S.rows.get(p)?.el.classList.toggle('on', p === path);
  }
  S.rows.get(path)?.el.scrollIntoView({ block: 'nearest' });
  for (const x of el.diff.querySelectorAll('.hunk.sel')) x.classList.remove('sel');
}
function goFile(path, unfold = false) {
  const c = S.cards.get(path);
  if (!c) return;
  if (unfold && folded(c)) { c.fold = false; drawHead(c); }
  c.el.scrollIntoView({ block: 'start' });
  c.near = true;
  want(c);
  setCur(path);
}
function markHunk(scroll) {
  for (const x of el.diff.querySelectorAll('.hunk.sel')) x.classList.remove('sel');
  const c = S.cards.get(S.cur), hd = c?.view?.heads[S.hunk];
  if (!hd || folded(c)) return;
  hd.classList.add('sel');
  if (scroll) hd.scrollIntoView({ block: 'center' });
}
function step(dir) {
  const list = shownFiles();
  if (!list.length) return;
  const i = list.findIndex((f) => f.path === S.cur);
  goFile(list[Math.max(0, Math.min(list.length - 1, i < 0 ? 0 : i + dir))].path);
}
function hunkStep(dir) {
  const list = shownFiles();
  if (!list.length) return;
  let i = list.findIndex((f) => f.path === S.cur);
  if (i < 0) { i = 0; goFile(list[0].path); S.hunk = -1; }
  const heads = (f) => { const c = S.cards.get(f.path); return c?.view && !folded(c) ? c.view.heads.length : 0; };
  let hk = S.hunk + dir;
  if (hk < 0 || hk >= heads(list[i])) {
    if (S.hunk < 0 && dir > 0 && heads(list[i])) hk = 0;
    else {
      const j = i + dir;
      if (j < 0 || j >= list.length) return;
      goFile(list[j].path);
      hk = dir > 0 ? 0 : Math.max(0, heads(list[j]) - 1);
    }
  }
  S.hunk = hk;
  markHunk(true);
}
let ticking = false;
el.diff.addEventListener('scroll', () => {
  if (ticking) return;
  ticking = true;
  requestAnimationFrame(() => {
    ticking = false;
    const top = el.diff.getBoundingClientRect().top + 60;
    for (const f of S.order) {
      const c = S.cards.get(f.path);
      if (!c || c.el.classList.contains('hide')) continue;
      if (c.el.getBoundingClientRect().bottom > top) { if (S.cur !== f.path) setCur(f.path); return; }
    }
  });
}, { passive: true });

function setScope(s) {
  if (!s || s === S.scope) return;
  S.scope = s;
  S.gen++;
  S.cur = '';
  S.hunk = -1;
  el.diff.scrollTop = 0;
  renderBar();
  loadChanges();
}
function setSplit(on) {
  S.split = on;
  keep();
  renderBar();
  for (const c of S.cards.values()) if (c.d && c.state === 'done') paint(c);
}

// ── Commands ────────────────────────────────────────────────────────────────────────────────────
const X = { S, git, shell, save, flush, refresh: () => refresh({ full: true }), agentId, base: baseName, counts, notePushed, archived, sending: (text) => { S.pending = text; } };
function sendBack() { if (S.ready && !dialogOpen()) { if (S.compose) saveCompose(); openSendBack(X); } }
function approve() { if (S.ready && !dialogOpen()) openApprove(X); }

function scopeMenu(anchor) {
  if (!S.ready) return;
  const items = [];
  let group = '';
  for (const s of S.scopeList) {
    if ((s.group || '') !== group) { group = s.group || ''; if (group) items.push({ head: group }); }
    items.push({ label: s.label, sub: s.sub, on: s.id === S.scope.id, run: () => setScope(s) });
  }
  openMenu(anchor, items);
}
el.mode.addEventListener('click', (e) => { const b = e.target.closest('button[data-mode]'); if (b) setSplit(b.dataset.mode === 'split'); });
function filterMenu(anchor) {
  const q = S.filter, flip = (k) => () => { q[k] = !q[k]; applyFilter(); };
  openMenu(anchor, [
    { label: 'Unviewed', on: q.unviewed, run: flip('unviewed') },
    S.since || S.files.some((f) => isStale(S.rev, f)) ? { label: 'Changed since last review', on: q.changed, run: flip('changed') } : null,
    { label: 'Has comments', on: q.comments, run: flip('comments') },
    q.flag ? { label: `Flag: ${S.flags.find((x) => x.id === q.flag)?.label || q.flag}`, on: true, run: () => { q.flag = ''; applyFilter(); renderSummary(); } } : null,
    { head: 'File list' },
    { label: 'Tree', on: !S.flat, run: () => { S.flat = false; keep(); render(); } },
    { label: 'Flat', on: S.flat, run: () => { S.flat = true; keep(); render(); } },
  ]);
}
function flipFollow() { S.follow = !S.follow; keep(); renderBar(); }
function reload() { if (S.ready) refresh({ full: true }); else if (!S.gone) open(); }
// x = where the shell's button is over this page: its menu opens at the top edge, right under the button.
function barCmd(cmd, x) {
  const at = { getBoundingClientRect: () => ({ left: x, top: 0, bottom: 0 }), focus: () => el.diff.focus() };
  switch (cmd) {
    case 'scope': return scopeMenu(at);
    case 'filter': return filterMenu(at);
    case 'unified': case 'split': return setSplit(cmd === 'split');
    case 'follow': return flipFollow();
    case 'refresh': return reload();
    case 'ai': return aiReview();
    case 'keys': return openKeys();
  }
}
el.scope.addEventListener('click', () => scopeMenu(el.scope));
el.filter.addEventListener('click', () => filterMenu(el.filter));
el.follow.addEventListener('click', flipFollow);
el.refresh.addEventListener('click', reload);
el.ai.addEventListener('click', aiReview);
el.keys.addEventListener('click', () => openKeys());
el.q.addEventListener('input', debounce(() => { S.filter.text = el.q.value.trim().toLowerCase(); applyFilter(); }, 120));
el.q.addEventListener('keydown', (e) => { if (e.key === 'Escape') { e.preventDefault(); el.q.value = ''; S.filter.text = ''; applyFilter(); el.diff.focus(); } });
el.gen.addEventListener('input', () => { S.rev.general = el.gen.value; save('general'); });
el.send.addEventListener('click', sendBack);
el.approve.addEventListener('click', approve);
el.tree.addEventListener('click', (e) => {
  const row = e.target.closest('.f'), f = row && S.byPath.get(row.dataset.path);
  if (!f) return;
  if (e.target.closest('.cb')) setViewed(f, !isViewed(S.rev, f));
  else goFile(f.path);
});

const curCard = () => S.cards.get(S.cur) || null;
bindKeys({
  j: () => step(1), k: () => step(-1), n: () => hunkStep(1), p: () => hunkStep(-1),
  v: () => { const f = S.byPath.get(S.cur) || shownFiles()[0]; if (!f) return; setViewed(f, true); if (!S.cur) setCur(f.path); step(1); },
  c: () => { const c = curCard(); if (c?.web && !folded(c)) return compose(c, 'new', 0, 0); if (!c?.view || folded(c)) return toast('Open a file first (J / K), then C comments on the selected hunk.'); commentOnHunk(c, Math.max(0, S.hunk)); },
  e: () => { const c = curCard(); if (!c) return; if (!editable(c.f)) return toast('This file cannot be edited here.'); openEditor(X, c.f.path, c.d?.hunks[Math.max(0, S.hunk)]?.newStart || 0); },
  x: () => { const c = curCard(); if (!c) return; c.fold = !folded(c); drawHead(c); want(c); },
  s: () => setSplit(!S.split),
  a: () => aiReview(),
  w: () => { const c = curCard(); if (!c || !asWeb(c.f)) return toast('Only an HTML file can be shown as a web page.'); setWeb(c, !c.web); },
  z: () => { const c = curCard(); if (!c || !asWeb(c.f)) return toast('Only an HTML file can be shown as a web page.'); openWebFull(c.f); },
  f: () => document.body.classList.toggle('focus'),
  '/': () => { document.body.classList.remove('focus'); el.q.focus(); el.q.select(); },
  '?': () => openKeys(),
  'mod+enter': sendBack,
  'mod+shift+enter': approve,
});

open();
