// Agents view (GitMenorah 2.0). An agent is a record owned by the native shell
// (window.menorah.agent*). It has two state axes — what the process is doing (run) and where the
// human's review stands (review) — folded into one label. This file owns the sidebar, the agent
// header, the Review iframe (postMessage contract with review.html on the Git server), the
// Terminal tab (xterm attached to the agent's PTY), the Chat column and the New-agent composer.
// Titles, prompts, branch names and messages are untrusted text: the DOM is built with h() /
// textContent only, never innerHTML.
'use strict';

const AG_KEY = 'menorah.agents';            // selection, tab, columns, collapsed groups
const AG_PROMPTS = 'menorah.agent-prompts'; // last 20 prompts of the composer (↑ recalls them)
const AG_LAST = 'menorah.agent-new';        // last choices of the composer
const AG_GROUPS = [['needs', 'NEEDS YOU'], ['working', 'WORKING'], ['idle', 'IDLE'], ['done', 'DONE']];
const AG_TABS = [['review', 'Review'], ['files', 'Files'], ['terminal', 'Terminal']];
const AG_PERMS = [['auto', 'Auto'], ['default', 'Ask'], ['acceptEdits', 'Accept edits'], ['plan', 'Plan first']];
const AG_KIDS = 5;   // worktrees (and sub agents of one place) listed before “Show n more”
const AG_SUB = { running: ['Running', 'work blink'], done: ['Done', 'done'], stopped: ['Stalled', 'idle'] };
const AG_NOTIFY = ['review', 'input', 'failed'];
const AG_ABS = /^(\/|[A-Za-z]:[\\/])/;
const AG_ORIGIN = /^http:\/\/127\.0\.0\.1:\d+$/;
// Spellings a review state may arrive in → the five states of the review axis.
const AG_REVIEW = { clean: 'clean', unreviewed: 'unreviewed', 'sent-back': 'sent-back', 'send-back': 'sent-back', sentBack: 'sent-back', approved: 'approved', approve: 'approved', merged: 'merged' };

const agHas = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
const agLoad = (k, d) => { try { return JSON.parse(localStorage.getItem(k)) ?? d; } catch { return d; } };
const agSave = (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch {} };
const agNum = (v) => (v == null || v === '' || typeof v === 'object' || typeof v === 'boolean' || !Number.isFinite(+v) ? null : +v);
const agTs = (v) => (typeof v === 'number' ? v : Date.parse(v) || 0);
const agBase = (p) => String(p || '').split(/[\\/]/).filter(Boolean).pop() || '';
const agPosix = (p) => String(p || '').replace(/\\/g, '/').replace(/\/+$/, '');
// `p` is the folder `dir` or something inside it.
const agUnder = (p, dir) => { const a = agPosix(p), b = agPosix(dir); return !!b && (a === b || a.startsWith(`${b}/`)); };
// A picked project folder can hold many repositories. Where one sits in it ('' for the folder's own repository, or no project).
const agRel = (r) => (r.groupPath && agUnder(r.path, r.groupPath) ? agPosix(r.path).slice(agPosix(r.groupPath).length + 1) : '');
// The repositories a new agent started from folder `dir` can work in: all those in the folder, else the
// deepest one around it. Several → Claude chooses from the task (AG_AUTO). [] when `dir` has none.
const agReposAt = (repos, dir) => {
  const inDir = dir ? repos.filter((r) => agUnder(r.path, dir)) : [];
  if (inDir.length || !dir) return inDir;
  return repos.filter((r) => agUnder(dir, r.path)).sort((a, b) => b.path.length - a.path.length).slice(0, 1);
};
const AG_AUTO = 'auto';   // value of the "Auto" option; the others are absolute paths
const agClip = (s, n) => { s = String(s ?? '').replace(/\s+/g, ' ').trim(); return s.length > n ? `${s.slice(0, n - 1)}…` : s; };
const agPad = (n) => String(n).padStart(2, '0');
const agCli = (rec) => (rec?.cli === 'codex' ? 'codex' : 'claude');

// Every bridge call goes through here: a method this build does not have rejects with a
// readable message instead of throwing a TypeError somewhere in the UI.
function agCall(name, ...args) {
  const fn = window.menorah?.[name];
  if (typeof fn !== 'function') return Promise.reject(new Error(`This build of GitMenorah cannot do that yet (“${name}” is missing).`));
  try { return Promise.resolve(fn(...args)); } catch (e) { return Promise.reject(e); }
}

// Short age for the sidebar: now · 12s · 2m · 1h · 3d.
function agAge(t) {
  if (!t) return '';
  const s = Math.max(0, Math.round((Date.now() - t) / 1000));
  if (s < 5) return 'now';
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}

const agPlain = (s) => String(s || '').normalize('NFD').replace(/[\u0300-\u036f]/g, '').replace(/[đĐ]/g, 'd').toLowerCase();
// Worktree / branch slug from the prompt: no Vietnamese marks, at most 5 words and 40 characters.
function agSlug(text) {
  const s = agPlain(text).replace(/[^a-z0-9]+/g, ' ').trim().split(' ').filter(Boolean).slice(0, 5).join('-').slice(0, 40).replace(/-+$/, '');
  if (s) return s;
  const d = new Date();
  return `agent-${agPad(d.getHours())}${agPad(d.getMinutes())}`;
}
const agStamp = () => { const d = new Date(); return `${d.getFullYear()}-${agPad(d.getMonth() + 1)}-${agPad(d.getDate())}-${agPad(d.getHours())}-${agPad(d.getMinutes())}`; };

// Two axes → one label, first match wins. run: setup | working | asking | done | error | stopped;
// review: clean | unreviewed | sent-back | approved | merged, or null when nobody could tell
// (then only the run axis speaks). `cls` colours the dot, the label always carries the meaning.
function agentState(rec, review, round) {
  const mk = (key, label, cls, group) => ({ key, label, cls, group });
  if (rec.archivedAt) return rec.discardedAt ? mk('discarded', 'Discarded', 'done', 'done') : mk('archived', 'Archived', 'done', 'done');
  const run = rec.run;
  if (run === 'asking') return mk('input', 'Needs input', 'input', 'needs');
  if (run === 'error') return mk('failed', 'Failed', 'failed', 'needs');
  if (run === 'setup') return mk('setup', 'Setting up', 'work', 'working');
  if (run === 'working') return mk('working', round ? `Working · round ${round}` : 'Working', 'work blink', 'working');
  if (review === 'unreviewed' || review === 'sent-back') return mk('review', 'Needs review', 'review', 'needs');
  if (review === 'approved') return mk('ready', 'Ready to merge', 'ready', 'needs');
  if (review === 'merged') return mk('merged', 'Merged', 'done', 'done');
  if (run === 'stopped') return mk('stopped', 'Stopped', 'idle', 'idle');
  return mk('idle', 'Idle', 'idle', 'idle');
}

// Review numbers come from endpoints that are still being built: accept the shapes they may
// take (a file list, or counts) and give back { files, add, del, review, drafts, viewed } with
// null for whatever is unknown. No review state but a file count → unreviewed / clean.
function agReview(x) {
  if (Array.isArray(x)) x = { files: x };
  if (!x || typeof x !== 'object') return null;
  const list = Array.isArray(x.files) ? x.files : null;
  const total = (keys) => {
    for (const k of keys) { const v = agNum(x[k]); if (v != null) return v; }
    if (!list) return null;
    let n = 0, any = false;
    for (const f of list) for (const k of keys) { const v = agNum(f?.[k]); if (v != null) { n += v; any = true; break; } }
    return any ? n : null;
  };
  const count = (v) => agNum(Array.isArray(v) ? v.length : v);
  const files = list ? list.length : agNum(x.files ?? x.fileCount ?? x.changed);
  const nested = x.review && typeof x.review === 'object' ? x.review : null;
  const raw = nested ? nested.state ?? nested.verdict : x.verdict ?? x.review ?? x.state;
  let review = typeof raw === 'string' && agHas(AG_REVIEW, raw) ? AG_REVIEW[raw] : null;
  if (x.merged || nested?.merged) review = 'merged';
  if (!review && files != null) review = files > 0 ? 'unreviewed' : 'clean';
  return { files, add: total(['add', 'added', 'insertions', 'additions']), del: total(['del', 'deleted', 'deletions', 'removed']), review,
    drafts: count(x.drafts ?? x.draftComments ?? x.comments ?? nested?.drafts), viewed: count(x.viewed ?? nested?.viewed), round: agNum(x.round ?? nested?.round) };
}

const agPill = (st) => { const el = h('span', st.label); el.className = `ag-st ${st.cls}`; return el; };
const agMark = (rec) => h(`span.ag-mk${agCli(rec) === 'codex' ? '.codex' : ''}`, agCli(rec) === 'codex' ? 'X' : 'C');
// "+182 −40" in the diff colours; null when neither number is known.
const agPm = (rv) => (rv && (rv.add != null || rv.del != null) ? h('span.ag-pm', h('b', `+${rv.add ?? 0}`), ' ', h('s', `−${rv.del ?? 0}`)) : null);

const Agents = {
  app: null, available: false, loaded: false, error: '',
  list: [], byId: new Map(), rv: new Map(), keys: null,
  sel: null, tab: 'review', bar: null, filter: '', ui: null, repos: null,
  frameAgent: null, frameLoaded: false, frameReady: false, queue: [], agentSig: null, agentRun: null, touchSig: '',
  term: null, termId: null, termLive: false, termSeq: 0,
  chat: null, chatNode: null, chatOn: false, drafts: new Map(),
  kids: new Map(), kidsBusy: false, kidsMore: new Set(), sub: null, pressed: false, listStale: false,
  draft: '', dlg: null, listSig: '', actSig: '', rvBusy: false, rvOff: 0, sumOff: 0,

  // ─── Start ──────────────────────────────────────────────────────────────
  init(app) {
    this.app = app;
    this.root = $('#view-agents');
    this.badge = $('#rail-agents');
    this.ui = { side: true, chat: true, chatW: 340, done: false, repo: '', sel: null, tab: 'review', ...agLoad(AG_KEY, {}) };
    this.tab = AG_TABS.some(([k]) => k === this.ui.tab) ? this.ui.tab : 'review';
    this.sel = typeof this.ui.sel === 'string' ? this.ui.sel : null;
    this.available = typeof window.menorah?.agentList === 'function';
    this.build();
    const on = (name, fn) => { if (typeof window.menorah?.[name] === 'function') window.menorah[name](fn); };
    on('onAgents', (m) => this.setList(m?.agents));
    Usage.on(() => { if (this.visible()) this.renderHead(); });
    on('onPtyData', ({ nodeId, data }) => { if (nodeId === this.termId && this.termLive) this.term?.write(data); });
    on('onPtyExit', ({ nodeId, code }) => { if (nodeId === this.termId) this.termStopped(`Session ended${code == null ? '' : ` (exit code ${code})`}.`); });
    window.addEventListener('message', (e) => this.onMessage(e));
    document.addEventListener('keydown', (e) => this.onKey(e));
    setInterval(() => { if (this.visible()) this.render(); }, 10e3);
    setInterval(() => { if (this.visible() && !document.hidden) this.loadReview(); }, 15e3);
    setInterval(() => this.loadKids(), 3e3);
    this.loadKidsSoon = debounce(() => this.loadKids(), 300);
    this.loadReviewSoon = debounce(() => this.loadReview(), 600);
    this.refresh();
    // Repository names for the sidebar; without them a row shows the folder name.
    if (this.available) agCall('repos').then((l) => { if (Array.isArray(l)) { this.repos = l.filter((r) => r && typeof r.path === 'string'); this.listSig = ''; this.render(); } }).catch(() => {});
  },

  visible() { return this.app?.view === 'agents'; },
  get(id) { return this.byId.get(id) || null; },
  cur() { return this.byId.get(this.sel) || null; },
  isWin() { return this.app?.info?.platform === 'win32'; },
  saveUi() { agSave(AG_KEY, { ...this.ui, sel: this.sel, tab: this.tab }); },

  stateOf(rec) {
    const rv = this.rv.get(rec.id);
    const own = typeof rec.review === 'string' && agHas(AG_REVIEW, rec.review) ? AG_REVIEW[rec.review] : null;
    // What the open Review page says wins; then the record; then numbers read in the background.
    return agentState(rec, rv?.src === 'page' ? rv.review : own ?? rv?.review ?? null, agNum(rec.round) ?? (rv?.round > 1 ? rv.round : null));
  },

  repoName(rec) {
    // By path; ids follow folder names and can come to mean a repository of another project.
    const known = this.repos || [], r = known.find((x) => (rec.repo ? x.path === rec.repo : rec.repoId && x.id === rec.repoId));
    const path = r?.path || rec.repo, name = r?.name || agBase(path);
    if (!name) return 'no repository';
    // Two projects with a repository of the same name: put the parent folder in front.
    const twin = [...known.map((x) => x.path), ...this.list.map((a) => a.repo)].some((p) => p && p !== path && agBase(p) === agBase(path));
    const parent = twin ? agPosix(path).split('/').at(-2) : '';
    return parent ? `${parent}/${name}` : name;
  },

  async refresh() {
    if (!this.available) { this.error = ''; this.loaded = true; return this.render(); }
    try { const r = await agCall('agentList'); this.error = ''; this.setList(r?.agents || []); }
    catch (e) { this.error = errText(e); this.loaded = true; this.render(); }
  },

  // The whole list, from agentList() or a ws:agents push.
  setList(list) {
    if (!Array.isArray(list)) return;
    this.list = list.filter((a) => a && typeof a.id === 'string');
    this.byId = new Map(this.list.map((a) => [a.id, a]));
    this.loaded = true; this.error = '';
    if (this.sel && !this.byId.has(this.sel)) this.sel = null;
    if (!this.sel) this.sel = this.ordered().find((a) => !a.discardedAt)?.id || null;
    this.track();
    this.render();
    this.sync(false);
    this.syncCanvas();
    this.loadReviewSoon();
    this.loadKidsSoon();
  },

  // Sidebar order: groups top to bottom, newest first inside a group. Discarded agents stay at
  // the end of Done for the 7 days they can be restored.
  ordered() {
    const rank = (a) => AG_GROUPS.findIndex(([k]) => k === this.stateOf(a).group) * 2 + (a.discardedAt ? 1 : 0);
    return [...this.list].sort((a, b) => rank(a) - rank(b) || agTs(b.createdAt) - agTs(a.createdAt));
  },

  // ─── Notifications ──────────────────────────────────────────────────────
  // Rail badge always; a clickable toast when an agent starts needing the human while another
  // agent or another view is showing. OS notifications are the native side's job. `quiet` =
  // agents whose review numbers were read for the first time just now (not a real transition).
  track(quiet) {
    const next = new Map();
    for (const a of this.list) {
      if (a.discardedAt) continue;
      const st = this.stateOf(a);
      next.set(a.id, st.key);
      if (!this.keys || quiet?.has(a.id) || this.keys.get(a.id) === st.key || !AG_NOTIFY.includes(st.key)) continue;
      if (this.visible() && this.sel === a.id) continue;
      this.notify(a, st);
    }
    this.keys = next;
    const n = this.list.filter((a) => !a.discardedAt && this.stateOf(a).group === 'needs').length;
    if (this.badge) { this.badge.hidden = !n; this.badge.textContent = n > 99 ? '99+' : String(n); this.badge.title = `${n} agent${n > 1 ? 's' : ''} need${n > 1 ? '' : 's'} you`; }
  },

  notify(rec, st) {
    this.toasts ||= document.body.appendChild(h('div.ag-toasts'));
    for (const old of [...this.toasts.children]) if (old.dataset.id === rec.id) old.remove();
    while (this.toasts.children.length >= 3) this.toasts.firstChild.remove();
    const el = h('button.ag-toast', { type: 'button', dataset: { id: rec.id }, title: 'Open this agent', onclick: () => { el.remove(); this.focus(rec.id); } },
      agMark(rec), h('b', rec.title || 'Untitled agent'), agPill(st));
    this.toasts.append(el);
    setTimeout(() => el.remove(), 9000);
  },

  // ─── DOM ────────────────────────────────────────────────────────────────
  build() {
    this.repoLb = h('span', 'All repositories');
    this.filterEl = h('input', { type: 'text', placeholder: 'Filter agents', spellcheck: 'false',
      oninput: () => { this.filter = this.filterEl.value.trim().toLowerCase(); this.renderList(); },
      onkeydown: (e) => { if (e.key === 'Escape') { this.filterEl.value = ''; this.filter = ''; this.renderList(); this.filterEl.blur(); } } });
    this.listEl = h('div.ag-list');
    // Rows under a working agent change every few seconds. Between press and release the list stays
    // as it is, or the click would land on a row that is gone.
    this.listEl.addEventListener('pointerdown', (e) => { if (e.button === 0) this.pressed = true; });
    const release = () => { if (this.pressed) setTimeout(() => { this.pressed = false; if (this.listStale) this.renderList(); }); };
    for (const ev of ['pointerup', 'pointercancel', 'blur']) window.addEventListener(ev, release);
    const side = h('aside.ag-side',
      h('div.ag-side-head', { dataset: { drag: '' } },
        h('h1', 'Agents', h('button.ag-repo-btn.no-drag', { type: 'button', title: 'Show the agents of one repository', onclick: (e) => this.repoMenu(e.currentTarget) }, this.repoLb, icon('chev'))),
        h('button.primary.ag-new', { type: 'button', title: 'New agent (⌘T)', onclick: () => this.newAgent() }, icon('plus'), 'New agent', h('span.ag-kbd', '⌘T')),
        h('div.ag-filter-wrap', this.filterEl, h('span.ag-kbd', '/'))),
      this.listEl, Usage.sideBlock());

    this.titleEl = h('h2.ag-title.no-drag', { title: 'Double-click to rename', ondblclick: () => this.rename() });
    this.branchEl = h('span.ag-branch.no-drag');
    this.stEl = h('span.ag-st');
    this.actsEl = h('div.ag-acts');
    this.factsEl = h('div.ag-h2');
    this.countEl = h('em', { hidden: true });
    this.tabBtns = AG_TABS.map(([k, label]) => h('button.ag-tab', { type: 'button', onclick: () => this.setTab(k) }, label, k === 'review' ? this.countEl : null));
    this.chatBtn = h('button.ghost.ag-chat-btn', { type: 'button', title: 'Show or hide the Chat column (⌘J)', onclick: () => this.toggleChat() }, 'Chat');
    const head = h('header.ag-head', { dataset: { drag: '' } },
      h('div.ag-h1', this.titleEl, this.branchEl, this.stEl, h('span.ag-sp'), this.actsEl),
      this.factsEl,
      h('div.ag-tabs', this.tabBtns, h('span.ag-sp'), this.buildTools(), this.chatBtn));

    this.frame = h('iframe', { title: 'Review', allow: 'clipboard-write' });
    this.frame.addEventListener('load', () => this.frameLoad());
    this.reviewNote = h('div.ag-placeholder', { hidden: true });
    this.filesEl = h('div.ag-placeholder');
    this.termHost = h('div.ag-term-host');
    this.termOver = h('div.ag-overlay', { hidden: true });
    this.panes = {
      review: h('div.ag-pane.review', this.frame, this.reviewNote),
      files: h('div.ag-pane.files', this.filesEl),
      terminal: h('div.ag-pane.terminal', this.termHost, this.termOver),
    };
    this.bindTermFiles();

    this.chatHost = h('div.ag-chat-host');
    this.chatEl = h('aside.ag-chat', this.chatHead = h('div.ag-ch', 'Chat', h('span', '⌘J')), this.subHead = h('div.ag-ch.sub', { hidden: true }), this.chatHost);
    this.chatRz = h('div.ag-chat-rz', { title: 'Drag to resize · double-click to reset' });
    this.bindChatResize();

    this.blank = h('div.ag-blank');
    this.detail = h('div.ag-detail', { hidden: true }, head, h('div.ag-body', h('div.ag-panes', Object.values(this.panes)), this.chatRz, this.chatEl));
    this.root.replaceChildren(side, h('section.ag-main', this.blank, this.detail));
    this.applyUi();
  },

  // The toolbar of the Review page, drawn here so that it takes no row of its own. The page says what
  // it shows (menorah:bar) and does the work (menorah:bar-cmd); its menus open under the button.
  buildTools() {
    const b = (cls, cmd, title, ...kids) => h(`button.${cls}`, { type: 'button', title, onclick: (e) => this.barCmd(cmd, e.currentTarget) }, kids);
    const t = this.tool = {
      scope: h('b'), filterN: h('span'), viewed: h('span'), viewedW: h('span.w', ' viewed'), prog: h('i'),
      unified: b('ghost', 'unified', 'Unified diff (S)', 'Unified'), split: b('ghost', 'split', 'Side by side (S)', 'Split'),
    };
    t.scopeBtn = b('ghost.ag-scope', 'scope', 'Which changes to show', t.scope, icon('chev'));
    t.filter = b('ghost', 'filter', 'Filter the files', t.filterN, icon('chev'));
    t.follow = b('ghost', 'follow', 'Scroll to the file the agent has just edited', 'Follow');
    t.ai = b('ghost.opt', 'ai', 'Ask Claude to read these changes and suggest design patterns and refactorings (A)', 'AI review');
    t.count = h('span.ag-viewed', t.viewed, t.viewedW, h('span.use-bar', t.prog));
    return this.toolsEl = h('div.ag-tools.no-drag', { role: 'toolbar', 'aria-label': 'Review', hidden: true },
      t.count, t.scopeBtn, h('span.ag-seg', { role: 'group', 'aria-label': 'Diff layout' }, t.unified, t.split), t.filter, t.follow, t.ai,
      b('ghost.sq.opt', 'refresh', 'Read the changes again', icon('restart')),
      b('ghost.sq.opt', 'keys', 'Keyboard shortcuts (?) · J / K file · V viewed · C comment', '?'));
  },

  renderTools() {
    const m = this.bar, t = this.tool;
    this.toolsEl.hidden = !m || this.tab !== 'review' || this.frameAgent !== this.sel || !this.reviewNote.hidden;
    if (this.toolsEl.hidden) return;
    const files = agNum(m.files) || 0, viewed = agNum(m.viewed) || 0, n = agNum(m.filter) || 0;
    const on = (el, v) => { el.classList.toggle('on', v); el.setAttribute('aria-pressed', String(v)); };
    t.scope.textContent = agClip(m.scope || '—', 80);
    t.scopeBtn.title = `Which changes to show: ${t.scope.textContent}`;
    on(t.unified, !m.split); on(t.split, !!m.split); on(t.follow, !!m.follow);
    t.filterN.textContent = n ? `Filter · ${n}` : 'Filter';
    // The page says where its AI review stands: running (button waits), shown (lit), or none.
    t.ai.textContent = m.ai === 'busy' ? 'Reviewing…' : 'AI review';
    t.ai.disabled = m.ai === 'busy';
    t.ai.classList.toggle('on', m.ai === 'done');
    t.filter.classList.toggle('on', n > 0);
    t.count.hidden = !files;
    t.count.title = `${viewed} of ${files} files viewed`;
    t.viewed.textContent = `${viewed}/${files}`;
    t.prog.style.width = `${files ? Math.round((viewed / files) * 100) : 0}%`;
  },

  barCmd(cmd, btn) {
    this.frame.focus();   // the menu's arrow keys, and J / K / V after any of these buttons
    this.post({ type: 'menorah:bar-cmd', agentId: this.frameAgent, cmd, x: Math.round(btn.getBoundingClientRect().left - this.frame.getBoundingClientRect().left) });
  },

  applyUi() {
    this.root.classList.toggle('no-side', !this.ui.side);
    this.root.classList.toggle('no-chat', !this.ui.chat);
    this.chatEl.style.width = `${Math.max(260, Math.min(+this.ui.chatW || 340, 900))}px`;
    this.chatBtn.classList.toggle('on', !!this.ui.chat);
  },

  bindChatResize() {
    const rz = this.chatRz;
    rz.addEventListener('pointerdown', (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      const x0 = e.clientX, from = this.chatEl.offsetWidth, max = Math.max(260, this.detail.clientWidth - 320);
      document.body.classList.add('ag-resizing');
      const move = (ev) => { this.ui.chatW = Math.round(Math.max(260, Math.min(max, from + x0 - ev.clientX))); this.chatEl.style.width = `${this.ui.chatW}px`; };
      const up = () => {
        removeEventListener('pointermove', move); removeEventListener('pointerup', up); removeEventListener('pointercancel', up);
        document.body.classList.remove('ag-resizing');
        this.saveUi();
      };
      addEventListener('pointermove', move); addEventListener('pointerup', up); addEventListener('pointercancel', up);
    });
    rz.addEventListener('dblclick', () => { this.ui.chatW = 340; this.applyUi(); this.saveUi(); });
  },

  // ─── Render ─────────────────────────────────────────────────────────────
  render() { this.renderList(); this.renderHead(); },

  // Latest thing worth a line under the title: the setup step, the error, the question, the
  // size of the change. The record carries no "current tool step" yet, so Working shows one
  // only if the native side starts sending it.
  stepOf(rec, st, rv) {
    const text = (v) => (typeof v === 'string' ? v : v && typeof v === 'object' ? v.label ?? v.text ?? v.step ?? v.cmd ?? v.name : null);
    if (st.key === 'setup') { const s = Array.isArray(rec.setup) ? text(rec.setup[rec.setup.length - 1]) : null; return s ? agClip(s, 80) : null; }
    if (st.key === 'working') { const s = text(rec.step ?? rec.lastStep ?? rec.activity); return s ? agClip(s, 80) : null; }
    if (st.key === 'failed') return rec.error ? agClip(rec.error, 80) : null;
    if (st.key === 'input') return rec.lastMessage ? agClip(rec.lastMessage, 80) : null;
    if (st.key === 'idle' && rv?.files === 0) return 'no changes';
    if (st.key === 'discarded') { const d = Math.ceil((agTs(rec.discardedAt) + 7 * 864e5 - Date.now()) / 864e5); return d > 0 ? `restore within ${d} day${d > 1 ? 's' : ''}` : null; }
    return null;
  },

  renderList() {
    const q = this.filter, repo = this.ui.repo;
    const hay = (a) => agPlain(`${a.title || ''} ${a.branch || ''} ${this.repoName(a)} ${a.prompt || ''} ${this.kidsText(a.id)}`);
    const rows = this.ordered().filter((a) => (!repo || a.repo === repo) && (!q || hay(a).includes(agPlain(q)))).map((a) => {
      const st = this.stateOf(a), rv = this.rv.get(a.id);
      return { a, st, rv, age: agAge(agTs(a.updatedAt) || agTs(a.createdAt)), repo: this.repoName(a), step: this.stepOf(a, st, rv), kids: this.kidsOf(a) };
    });
    const repoRec = repo && this.list.find((a) => a.repo === repo);
    this.repoLb.textContent = repo ? (repoRec ? this.repoName(repoRec) : agBase(repo)) : 'All repositories';
    // Rebuild only when something visible changed: a rebuild between mousedown and mouseup eats the click.
    const sig = JSON.stringify([this.available, this.loaded, this.error, this.ui.done, q, repo, this.sel,
      rows.map((r) => [r.a.id, r.a.title, agCli(r.a), r.st.label, r.st.cls, r.st.group, r.age, r.repo, r.step, r.rv?.add, r.rv?.del, r.kids])]);
    if (sig === this.listSig) { this.listStale = false; return; }
    if (this.pressed) { this.listStale = true; return; }
    this.listStale = false;
    this.listSig = sig;
    const out = [];
    if (!this.available) out.push(h('div.ag-note', 'Agents need the new GitMenorah shell. This build has no agent records, so the Canvas keeps working as before.'));
    else if (this.error) out.push(h('div.ag-note.err', `Could not load the agents: ${this.error}`, h('div', h('button', { type: 'button', onclick: () => this.refresh() }, 'Try again'))));
    else if (!this.loaded) out.push(h('div.ag-note', 'Loading…'));
    else if (!rows.length) out.push(h('div.ag-note', q || repo ? 'No agent matches.' : 'No agents yet. Start one with “New agent”.'));
    for (const [key, label] of AG_GROUPS) {
      const items = rows.filter((r) => r.st.group === key);
      if (!items.length) continue;
      const fold = key === 'done', open = !fold || this.ui.done || !!q;
      out.push(h(`div.ag-grp${fold ? '.fold' : ''}`, fold ? { title: open ? 'Collapse' : 'Expand', onclick: () => { this.ui.done = !this.ui.done; this.saveUi(); this.renderList(); } } : null,
        h('span', fold ? `${open ? '▾' : '▸'} ${label}` : label), h('span', String(items.length))));
      if (open) for (const r of items) { out.push(this.row(r)); if (r.kids) out.push(this.kidsEl(r.a, r.kids)); }
    }
    const at = this.listEl.contains(document.activeElement) ? document.activeElement.dataset.k : null;
    this.listEl.replaceChildren(...out);
    if (at) [...this.listEl.querySelectorAll('[data-k]')].find((el) => el.dataset.k === at)?.focus({ preventScroll: true });
  },

  // ─── Children of an agent ───────────────────────────────────────────────
  // One agent can make several worktrees in several sub projects of its repository, and start sub
  // agents. The native side reads them from its transcript; they are listed under its row.
  async loadKids() {
    if (this.kidsBusy || !this.visible() || document.hidden || typeof window.menorah?.agentChildren !== 'function') return;
    const list = this.list.filter((a) => !a.archivedAt && a.sessionId).slice(0, 50)
      .map((a) => ({ nodeId: a.id, sessionId: a.sessionId, agent: agCli(a), cwd: a.cwd || a.repo || '', repo: a.repo || '' }));
    this.kidsBusy = true;
    try {
      const r = list.length ? await agCall('agentChildren', list) : {};
      const arr = (v) => (Array.isArray(v) ? v.filter((x) => x && typeof x === 'object') : []);
      this.kids = new Map(Object.entries(r || {}).map(([id, k]) => [id, { subs: arr(k?.subs), places: arr(k?.places) }]));
    } catch { return; } finally { this.kidsBusy = false; }   // keep the last answer
    this.renderList();
    this.renderSub();
  },

  kidsText(id) {
    const k = this.kids.get(id);
    return k ? [...k.places.map((p) => `${agBase(p.repo)} ${p.branch} ${Array.isArray(p.projects) ? p.projects.join(' ') : ''}`), ...k.subs.map((x) => `${x.type} ${x.description}`)].join(' ') : '';
  },

  subState(rec, x) { return x.state === 'running' && !rec?.live ? 'stopped' : agHas(AG_SUB, x.state) ? x.state : 'stopped'; },

  // What the list shows under one agent; plain data, so that it can be part of the list's signature.
  // null = nothing to show.
  kidsOf(rec) {
    const k = rec.archivedAt ? null : this.kids.get(rec.id);
    if (!k || !(k.places.length + k.subs.length)) return null;
    const subs = k.subs.map((x) => {
      const state = this.subState(rec, x);
      return { id: x.id, text: agClip(x.description || x.type || 'Sub agent', 120), type: x.type || '', state, place: x.place || '', project: x.project || '', last: x.last,
        tool: state === 'running' && x.tool ? agClip(x.tool, 80) : '', age: agAge(state === 'running' ? x.start : x.last), on: this.sub?.id === x.id && this.sub.agent === rec.id };
    });
    const busy = (path) => subs.some((x) => x.place === path && x.state === 'running');
    const n = { trees: k.places.filter((p) => p.worktree).length, repos: k.places.filter((p) => !p.worktree).length, subs: subs.length, running: subs.filter((x) => x.state === 'running').length };
    if (this.ui.kids?.[rec.id] === false) return { open: false, n };
    // The busy ones and the latest ones; the order never changes, so rows do not jump around.
    const more = this.kidsMore.has(rec.id);
    let hidden = 0;
    const few = (list, hot) => {
      if (more || list.length <= AG_KIDS) return list;
      const top = [...list].sort((a, b) => hot(b) - hot(a) || b.last - a.last);
      const keep = new Set(top.slice(0, Math.max(AG_KIDS, top.filter(hot).length)));
      hidden += list.length - keep.size;
      return list.filter((x) => keep.has(x));
    };
    const at = (path) => few(subs.filter((x) => x.place === path), (x) => x.state === 'running' || x.on).map(({ last, ...x }) => x);
    const places = few(k.places, (p) => busy(p.path) || subs.some((x) => x.on && x.place === p.path)).map((p) => {
      const projects = Array.isArray(p.projects) ? p.projects.map(String) : [], own = agPosix(p.repo) === agPosix(rec.repo);
      // Another repository goes by its name. In the agent's own one that says nothing: the sub projects, else the worktree's folder.
      const name = !own ? agBase(p.repo) : projects.length ? projects.map(agBase).join(', ') : agBase(p.path);
      const s = Date.now() - agTs(p.last);
      return { path: p.path, repo: p.repo, tree: !!p.worktree, branch: p.branch || '', name, in: own ? '' : projects.join(', '), projects, age: s < 60e3 ? 'now' : agAge(agTs(p.last)), subs: at(p.path) };
    });
    return { open: true, n, more, hidden, subs: at(''), places };
  },

  kidsEl(rec, k) {
    const { n } = k, many = (c, one, all = `${one}s`) => (c ? `${c} ${c === 1 ? one : all}` : null);
    const text = [n.running ? `${n.running} running` : null, many(n.trees, 'worktree'), many(n.repos, 'repo'), n.running ? null : many(n.subs, 'sub agent')].filter(Boolean).join(' · ');
    const press = (fn) => ({ role: 'button', tabindex: 0, onclick: fn, onkeydown: (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); fn(); } } });
    const sub = (x) => h(`div.ag-kid${x.on ? '.on' : ''}`, { ...press(() => this.openSub(rec.id, x.id)), dataset: { k: `sub:${rec.id}:${x.id}` },
      title: `${x.type ? `${x.type}: ` : ''}${x.text}\nShow what this sub agent is doing` },
      h('span.ag-kt', x.text), h('span.ag-tm', x.age),
      h('span.ag-kd', agPill({ label: AG_SUB[x.state][0], cls: AG_SUB[x.state][1] }), [x.project, x.tool].filter(Boolean).length ? h('span.ag-step', `· ${[x.project, x.tool].filter(Boolean).join(' · ')}`) : null));
    const place = (p) => h('div.ag-place',
      h('div.ag-kid.pl', { ...press(() => this.openPlace(p)), dataset: { k: `place:${rec.id}:${p.path}` },
        title: [p.path, p.branch && `${p.tree ? 'Worktree' : 'Repository'} on ${p.branch}`, p.projects.length && `Works in ${p.projects.join(', ')}`, this.placeRepo(p) ? 'Open in the Git view' : 'Reveal in Finder'].filter(Boolean).join('\n'),
        oncontextmenu: (e) => { e.preventDefault(); this.placeMenu(p, e.clientX, e.clientY); } },
        icon(p.tree ? 'branch' : 'folder'), h('span.ag-kt', p.name, p.in ? h('span.ag-in', ` › ${p.in}`) : null), h('span.ag-tm', p.age),
        p.branch ? h('span.ag-kd.mono', p.branch.length > 27 ? `${p.branch.slice(0, 9)}…${p.branch.slice(-17)}` : p.branch) : null),   // branch names differ at the end
      p.subs.length ? h('div.ag-kids', p.subs.map(sub)) : null);
    return h('div.ag-kids',
      h('button.ag-kh', { type: 'button', 'aria-expanded': String(k.open), dataset: { k: `kids:${rec.id}` }, title: k.open ? 'Collapse' : 'Show what this agent works on', onclick: () => this.foldKids(rec.id, !k.open) },
        icon('chev', k.open ? '' : 'shut'), h('span', text)),
      k.open ? [k.subs.map(sub), k.places.map(place)] : null,
      k.hidden || k.more ? h('button.ag-kh.more', { type: 'button', dataset: { k: `more:${rec.id}` }, onclick: () => { this.kidsMore[k.more ? 'delete' : 'add'](rec.id); this.renderList(); } }, k.more ? 'Show less' : `Show ${k.hidden} more`) : null);
  },

  foldKids(id, open) {
    // Only the collapsed ones are kept, and only for agents that still exist.
    this.ui.kids = Object.fromEntries(Object.keys({ ...this.ui.kids, [id]: false }).filter((x) => this.byId.has(x) && (x !== id || !open)).map((x) => [x, false]));
    this.saveUi();
    this.renderList();
  },

  // The repository of a place as the Git server knows it (null: it is in no open project).
  placeRepo(p) { return (this.repos || []).find((r) => agPosix(r.path) === agPosix(p.repo)) || null; },
  openPlace(p) {
    const r = this.placeRepo(p);
    if (!r) return this.revealPath(p.path);
    this.app.openGit(r.path, !p.tree ? '' : agUnder(p.path, p.repo) ? agPosix(p.path).slice(agPosix(p.repo).length + 1) : p.path);
  },
  placeMenu(p, x, y) {
    this.popup(x, y, [
      this.placeRepo(p) ? this.item('Open in Git view', () => this.openPlace(p)) : null,
      this.item('Reveal in Finder', () => this.revealPath(p.path)),
      this.item('Copy path', () => copyText(p.path, 'Path')),
      p.branch ? this.item('Copy branch name', () => copyText(p.branch, 'Branch name')) : null,
    ].filter(Boolean));
  },

  // The Chat column shows the transcript of one sub agent, read-only, until the user goes back.
  openSub(agent, id) {
    if (typeof ChatView === 'undefined') return;
    if (this.sub?.id === id && this.sub.agent === agent) { this.closeSub(); return; }
    this.dropSub();
    this.select(agent);
    const rec = this.byId.get(agent);
    if (!rec) return;
    const node = { id: agent, agent: agCli(rec), sessionId: rec.sessionId || null };
    this.sub = { id, agent, on: false, info: null, chat: new ChatView(node, { source: (offset) => window.menorah.subagentRead({ nodeId: agent, sessionId: this.byId.get(agent)?.sessionId || node.sessionId, agentId: id, offset }) }) };
    this.chatHost.append(this.sub.chat.el);
    this.renderSub();
    this.setChat(true);
    this.renderList();
  },

  dropSub() {
    if (!this.sub) return;
    this.sub.chat.stop();
    this.sub.chat.el.remove();
    this.sub = null;
    this.renderSub();
  },
  closeSub() { if (this.sub) { this.dropSub(); this.syncChat(); this.renderList(); } },

  // Header of the Chat column while it shows a sub agent. A finished one leaves the list after a
  // while; what was known about it stays here.
  renderSub() {
    const s = this.sub;
    this.chatHead.hidden = !!s; this.subHead.hidden = !s;
    if (this.chat) this.chat.el.hidden = !!s;
    if (!s) return;
    const x = s.info = this.kids.get(s.agent)?.subs.find((v) => v.id === s.id) || s.info || {};
    const state = this.subState(this.byId.get(s.agent), x), [label, cls] = AG_SUB[state];
    const facts = [x.type, x.model, agNum(x.steps) != null ? `${x.steps} step${x.steps === 1 ? '' : 's'}` : null, x.project].filter(Boolean).join(' · ');
    const sig = JSON.stringify([s.id, x.description, label, facts]);
    if (sig !== s.sig) {
      s.sig = sig;
      this.subHead.replaceChildren(
        h('button.ghost', { type: 'button', title: 'Back to the chat with the agent', onclick: () => this.closeSub() }, icon('chev', 'back'), 'Chat'),
        h('div.ag-subt', h('b', { title: x.description || '' }, x.description || x.type || 'Sub agent'), h('span.ag-kd', agPill({ label, cls }), facts ? h('span.ag-step', { title: facts }, `· ${facts}`) : null)));
    }
    s.chat.setState(state === 'running' ? 'running' : 'idle');
  },

  row({ a, st, rv, age, repo, step }) {
    const pm = st.key === 'review' || st.key === 'ready' ? agPm(rv) : null;
    // The row is a button itself: neither the click nor Enter / Space may select it as well.
    const clean = st.group === 'done' ? h('button.ag-clean', { type: 'button', dataset: { k: `clean:${a.id}` }, title: 'Remove the worktree and delete this agent from the list for good',
      onclick: (e) => { e.stopPropagation(); this.clean(a.id); }, onkeydown: (e) => { if (e.key === 'Enter' || e.key === ' ') e.stopPropagation(); } }, 'Clean') : null;
    return h(`div.ag-row${a.id === this.sel ? '.on' : ''}`, { role: 'button', tabindex: 0, title: a.title || '', dataset: { k: `agent:${a.id}` },
      onclick: () => this.select(a.id),
      onkeydown: (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); this.select(a.id); } },
      oncontextmenu: (e) => { e.preventDefault(); this.select(a.id); this.menu(a.id, e.clientX, e.clientY); } },
      agMark(a), h('span.ag-t', a.title || 'Untitled agent'), h('span.ag-tm', age),
      h('span.ag-sub', agPill(st), h('span', repo), step ? h('span.ag-step', `· ${step}`) : null, pm, clean));
  },

  renderHead() {
    const rec = this.cur();
    this.blank.hidden = !!rec; this.detail.hidden = !rec;
    if (!rec) {
      this.actSig = '';
      const none = !this.list.some((a) => !a.discardedAt), sig = `${this.available}|${none}|${this.error}`;
      if (sig === this.blankSig) return;
      this.blankSig = sig;
      this.blank.replaceChildren(h('div',
        h('h2', !this.available ? 'Agents are not available in this build' : none ? 'No agents yet' : 'Select an agent'),
        h('p', !this.available ? 'The Canvas, Git, AI Hub and Plugins pages work as before.'
          : this.error ? `Could not load the agents: ${this.error}`
          : none ? 'Describe a task, pick a repository and a base branch — the agent works in its own worktree and comes back for review.' : 'Pick one from the list on the left.'),
        this.available ? h('button.primary', { type: 'button', onclick: () => this.newAgent() }, icon('plus'), 'New agent', h('span.ag-kbd', '⌘T')) : null));
      return;
    }
    const st = this.stateOf(rec), rv = this.rv.get(rec.id) || {};
    if (!this.titleEl.querySelector('input')) this.titleEl.textContent = rec.title || 'Untitled agent';
    const base = rec.base?.branch || '';
    this.branchEl.hidden = !rec.branch && !base;
    this.branchEl.textContent = `⎇ ${rec.branch || '(current branch)'}${base ? ` → ${base}` : ''}`;
    this.branchEl.title = `${rec.branch ? `Branch ${rec.branch}` : 'Works on the current branch'}${base ? ` · based on ${base}` : ''}${rec.cwd ? `\n${rec.cwd}` : ''}`;
    this.stEl.className = `ag-st ${st.cls}`;
    this.stEl.textContent = st.label;

    // Buttons: rebuilt only when their inputs change (see renderList).
    const sig = JSON.stringify([rec.id, st.key, !!rec.live, rv.drafts ?? null, !!rec.archivedAt]);
    if (sig !== this.actSig) {
      this.actSig = sig;
      this.actsEl.replaceChildren(...this.actions(rec, st, rv),
        h('button.ghost', { type: 'button', title: 'More actions', onclick: (e) => { const r = e.currentTarget.getBoundingClientRect(); this.menu(rec.id, r.left, r.bottom + 4); } }, icon('more')));
    }

    this.renderTools();
    const facts = [];
    if (rv.files != null) facts.push(h('span', `${rv.files} file${rv.files === 1 ? '' : 's'}`), agPm(rv));
    if (rv.viewed != null && rv.files && this.toolsEl.hidden) facts.push(h('span', `${rv.viewed}/${rv.files} viewed`));
    if (agNum(rec.turns)) facts.push(h('span', `${rec.turns} turn${+rec.turns === 1 ? '' : 's'}`));
    if (rec.createdAt) facts.push(h('span', `started ${timeAgo(agTs(rec.createdAt))}`));
    const models = (typeof CHAT_MODELS !== 'undefined' && CHAT_MODELS[agCli(rec)]) || [];
    const model = rec.model && rec.model !== 'default' ? models.find(([id]) => id === rec.model)?.[1] || rec.model : '';
    // What the session itself reports wins over the model picked when it was made.
    const use = Usage.of(rec.id), ctx = Usage.ctx(rec.id);
    facts.push(h('span', { title: Usage.tip(rec.id) || null }, `${agCli(rec) === 'codex' ? 'Codex' : 'Claude'}${use?.model || model ? ` ${use?.model || model}` : ''}`));
    if (Usage.thinking(use)) facts.push(h('span', { title: Usage.tip(rec.id) }, Usage.thinking(use)));
    if (ctx) facts.push(h('span.ag-use', { title: Usage.tip(rec.id) }, Usage.bar(ctx.pct), `${Usage.tok(ctx.used)} / ${Usage.tok(ctx.max)} · ${ctx.pct}% used · ${100 - ctx.pct}% left`));
    // The agent chose its repository itself: say why until the first turn is over, then on hover.
    const why = typeof rec.repoWhy === 'string' ? rec.repoWhy : '';
    facts.push(h('span', { title: why ? `Chosen from the task: ${why}` : rec.repo || null }, this.repoName(rec)));
    if (why && !agNum(rec.turns)) facts.push(h('span', { title: why }, `chosen from the task: ${agClip(why, 160)}`));
    if (rec.error) facts.push(h('span.err', { title: String(rec.error) }, agClip(rec.error, 160)));
    const line = [];
    for (const f of facts.filter(Boolean)) { if (line.length && !f.classList.contains('ag-pm')) line.push(h('span', '·')); line.push(f); }
    this.factsEl.replaceChildren(...line);

    this.countEl.hidden = !rv.files;
    this.countEl.textContent = rv.files ? String(rv.files) : '';
    this.tabBtns.forEach((b, i) => b.classList.toggle('on', AG_TABS[i][0] === this.tab));
  },

  // Primary actions of the header, by state.
  actions(rec, st, rv) {
    const b = (label, fn, primary, title) => h(`button${primary ? '.primary' : ''}`, { type: 'button', title, onclick: () => fn() }, label);
    switch (st.key) {
      case 'setup': case 'working': return [b('Stop', () => this.stop(rec.id), false, 'Stop the agent — its session can be resumed later')];
      case 'input': return [b('Answer', () => this.answer(rec.id), true, 'Open the chat to answer the agent')];
      case 'review': return [
        b(rv.drafts ? `Send back (${rv.drafts})` : 'Send back', () => this.reviewCmd('send-back'), false, 'Send your review comments back to the agent'),
        b('Approve & merge', () => this.reviewCmd('approve'), true, 'Approve the change — the Review page asks before it merges')];
      case 'ready': return [b('Merge', () => this.reviewCmd('approve'), true, 'Merge the approved change — the Review page asks first')];
      case 'merged': return [b('Archive', () => this.archive(rec.id), true)];
      case 'failed': case 'stopped': return [b('Resume', () => this.resume(rec.id), true, 'Start the session again, in the same conversation')];
      case 'archived': case 'discarded': return [b('Restore', () => this.restore(rec.id))];
      default: return rec.live ? [] : [b('Resume', () => this.resume(rec.id), false, 'Start the session again, in the same conversation')];
    }
  },

  rename() {
    const rec = this.cur();
    if (!rec || this.titleEl.querySelector('input')) return;
    const inp = h('input', { type: 'text', maxlength: 120 });
    inp.value = rec.title || '';
    this.titleEl.replaceChildren(inp);
    inp.focus(); inp.select();
    let closed = false;
    const done = async (ok) => {
      if (closed) return;
      closed = true;   // removing the input fires blur, which would run done again
      const v = inp.value.trim(), id = rec.id;
      this.titleEl.textContent = rec.title || 'Untitled agent';
      if (!ok || !v || v === rec.title) return;
      try {
        const r = await agCall('agentUpdate', id, { title: v });
        const live = this.byId.get(id);
        if (live) live.title = (r && typeof r.title === 'string' && r.title) || v;
        this.render(); this.syncCanvas();
      } catch (e) { toast(`Could not rename the agent: ${errText(e)}`, 5000); }
    };
    inp.addEventListener('keydown', (e) => { e.stopPropagation(); if (e.key === 'Enter') done(true); if (e.key === 'Escape') done(false); });
    inp.addEventListener('blur', () => done(true), { once: true });
  },

  // ─── Selection, tabs, columns ───────────────────────────────────────────
  select(id) {
    if (this.sub) this.closeSub();   // a click on the agent itself goes back to its own chat
    if (!this.byId.has(id) || id === this.sel) return;
    this.sel = id;
    this.saveUi();
    this.render();
    this.sync(true);
  },

  setTab(tab) {
    if (!AG_TABS.some(([k]) => k === tab)) return;
    const changed = tab !== this.tab;
    this.tab = tab;
    this.saveUi();
    this.renderHead();
    this.sync(changed);
    if (tab === 'terminal') requestAnimationFrame(() => this.term?.focus());
  },

  toggleSide() { if (!this.visible()) return; this.ui.side = !this.ui.side; this.applyUi(); this.saveUi(); },
  toggleChat() { if (this.visible()) this.setChat(!this.ui.chat); },
  setChat(on) {
    this.ui.chat = !!on;
    this.applyUi(); this.saveUi();
    this.syncChat();
  },

  // Switch to the Agents view and show one agent: the chat when it asks something, else Review.
  focus(id, what) {
    this.app.setView('agents');
    const go = () => {
      const rec = this.byId.get(id);
      if (!rec) return false;
      if (this.ui.repo && rec.repo !== this.ui.repo) { this.ui.repo = ''; this.listSig = ''; }
      this.select(id);
      if (what === 'chat' || (!what && this.stateOf(rec).key === 'input')) this.answer(id);
      else this.setTab(what === 'terminal' ? 'terminal' : 'review');
      this.renderList();
      return true;
    };
    if (!go()) this.refresh().then(() => { if (!go()) toast('That agent is no longer in the list.'); });
  },

  answer(id) {
    this.select(id);
    this.setChat(true);
    requestAnimationFrame(() => this.chat?.input.focus());
  },

  // Called by app.setView on every view change (force), by select / setTab, and after each list
  // update (not forced: the terminal is left alone unless the session came back to life).
  sync(force = true) {
    if (!this.panes) return;   // init did not get through
    const rec = this.cur();
    for (const [k, el] of Object.entries(this.panes)) el.hidden = k !== this.tab;
    if (force && this.visible()) { this.listSig = ''; this.render(); this.loadReviewSoon(); }
    this.syncFrame();
    if (rec) this.renderHead();   // the frame may show another agent now, or none
    this.syncFiles(rec);
    this.syncTerm(force);
    this.syncChat();
    this.postAgent(false);
  },

  // ─── Sidebar menus ──────────────────────────────────────────────────────
  popup(x, y, items) {
    this.popupOff?.();
    const m = h('div.menu', { role: 'menu', style: 'position:fixed;min-width:220px' }, items);
    document.body.append(m);
    m.style.left = `${Math.max(8, Math.min(x, innerWidth - m.offsetWidth - 8))}px`;
    m.style.top = `${Math.max(8, Math.min(y, innerHeight - m.offsetHeight - 8))}px`;
    const off = () => { m.remove(); removeEventListener('mousedown', down, true); removeEventListener('keydown', key, true); removeEventListener('blur', off); this.popupOff = null; };
    const down = (e) => { if (!m.contains(e.target)) off(); };
    const key = (e) => {
      const list = [...m.querySelectorAll('.menu-item:not(:disabled)')], i = list.indexOf(document.activeElement);
      if (e.key === 'Escape') off();
      else if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && list.length) list[(i + (e.key === 'ArrowDown' ? 1 : list.length - 1) + (i < 0 && e.key === 'ArrowUp' ? 1 : 0)) % list.length].focus();
      else return;
      e.preventDefault(); e.stopPropagation();
    };
    addEventListener('mousedown', down, true); addEventListener('keydown', key, true); addEventListener('blur', off);
    this.popupOff = off;
    m.querySelector('.menu-item')?.focus();
  },

  item(label, fn, { danger = false, on = false } = {}) {
    return h(`button.menu-item${on ? '.on' : ''}`, { type: 'button', role: 'menuitem', style: danger ? 'color:var(--danger)' : null, onclick: () => { this.popupOff?.(); fn(); } }, h('span.grow', label));
  },

  menu(id, x, y) {
    const rec = this.byId.get(id);
    if (!rec) return;
    const st = this.stateOf(rec), busy = ['setup', 'working', 'asking'].includes(rec.run);
    this.popup(x, y, [
      this.item('Open review', () => this.focus(id, 'review')),
      this.item('Show on canvas', () => this.showOnCanvas(id)),
      rec.cwd ? this.item('Reveal worktree in Finder', () => this.revealPath(rec.cwd)) : null,
      h('div.menu-sep'),
      !rec.archivedAt && (rec.live || busy) ? this.item('Stop', () => this.stop(id)) : null,
      !rec.archivedAt && !rec.live ? this.item('Resume', () => this.resume(id)) : null,
      rec.archivedAt ? this.item('Restore', () => this.restore(id)) : this.item('Archive', () => this.archive(id)),
      st.key === 'discarded' ? null : this.item('Discard agent', () => this.discard(id), { danger: true }),
      st.group === 'done' ? this.item('Clean', () => this.clean(id), { danger: true }) : null,
    ].filter(Boolean));
  },

  repoMenu(btn) {
    const seen = new Map();
    for (const a of this.list) if (!a.discardedAt && a.repo && !seen.has(a.repo)) seen.set(a.repo, this.repoName(a));
    const pick = (repo) => { this.ui.repo = repo; this.saveUi(); this.renderList(); };
    const r = btn.getBoundingClientRect();
    this.popup(r.left, r.bottom + 4, [
      this.item('All repositories', () => pick(''), { on: !this.ui.repo }),
      seen.size ? h('div.menu-sep') : null,
      ...[...seen].sort((a, b) => a[1].localeCompare(b[1])).map(([path, name]) => this.item(name, () => pick(path), { on: this.ui.repo === path })),
    ].filter(Boolean));
  },

  // ─── Actions on a record ────────────────────────────────────────────────
  async run(what, name, ...args) {
    try { return [true, await agCall(name, ...args)]; }
    catch (e) { toast(`${what}: ${errText(e)}`, 6000); return [false, null]; }
  },

  async stop(id) { await this.run('Could not stop the agent', 'agentStop', id); },

  async resume(id) {
    const [ok, r] = await this.run('Could not resume the agent', 'agentStart', id);
    if (ok && id === this.termId && this.visible() && this.tab === 'terminal') this.termAttached(r);
    return ok;
  },

  // The worktree cannot be removed while the CLI runs inside it. → false when the user says no.
  async stopFirst(rec, then) {
    if (!rec.live) return true;
    if (!(await confirmBox('Stop this agent first?', `“${agClip(rec.title, 80)}” is still running. Its session is stopped before the worktree can be ${then}.`, 'Stop session', true))) return false;
    if (!(await this.run('Could not stop the agent', 'agentStop', rec.id))[0]) return false;
    await new Promise((r) => setTimeout(r, 900));
    return true;
  },

  // Archive keeps the record (Done group). The agent's own worktree goes, and its branch if it is
  // merged — the Git server shows the commands and what would be lost before anything runs.
  async archive(id) {
    const rec = this.byId.get(id);
    if (!rec) return false;
    let ok = null;
    if (rec.worktree) {
      if (!(await this.stopFirst(rec, 'removed'))) return false;
      ok = await this.viaPlan(id, 'Could not archive the agent', {}, 'Archive agent', false,
        (expect, ack) => ['agentArchive', id, { expect, ack }]);
    } else if (rec.live && !(await confirmBox('Archive this agent?', `“${agClip(rec.title, 80)}” is still running. Archiving stops its session.`, 'Stop and archive', true))) return false;
    if (ok === null) [ok] = await this.run('Could not archive the agent', 'agentArchive', id, {});
    if (ok) this.refresh();
    return !!ok;
  },

  // The Git server's dry run, shown before anything runs: the commands, its warnings, and either
  // why it cannot run (block) or the box to tick first (ack). → { ack } on confirm, else null.
  planBox(plan, okLabel, danger) {
    return modal((d, close) => {
      d.classList.add('ag-plan');
      let box = null;
      const ok = h('button.primary', { type: 'button', disabled: !!plan.ack, style: danger ? 'background:var(--danger);border-color:var(--danger)' : null,
        onclick: () => close({ ack: !!box?.checked }) }, okLabel);
      if (plan.ack) box = h('input', { type: 'checkbox', onchange: () => { ok.disabled = !box.checked; } });
      d.append(...[h('h3', plan.title || okLabel),
        plan.block ? h('p.err', plan.block) : null,
        plan.steps?.length ? h('pre.ag-cmds', plan.steps.map((x) => `$ ${x.cmd}`).join('\n')) : null,
        plan.warn?.length ? h('ul.ag-warns', plan.warn.map((w) => h('li', w))) : null,
        box ? h('label.check', box, h('span', plan.ack)) : null,
        h('div.actions', h('button', { type: 'button', onclick: () => close(null) }, plan.block ? 'Close' : 'Cancel'), plan.block ? null : ok)].filter(Boolean));
    });
  },

  // Dry run → confirm → run with the plan's `expect`. The server answers with a plan again when
  // things changed in between; that one is shown for another confirmation.
  // → true (done), false (cancelled / failed), null (nothing to do on the Git side).
  async viaPlan(id, what, planOpts, okLabel, danger, run) {
    let [ok, plan] = await this.run(what, 'agentPlan', id, planOpts);
    if (!ok) return false;
    if (!plan) return null;
    for (let i = 0; i < 4 && plan; i++) {
      const go = await this.planBox(plan, okLabel, danger);
      if (!go || plan.block || typeof plan.expect !== 'string') return false;
      const [done, r] = await this.run(what, ...run(plan.expect, go.ack));
      if (!done) return false;
      plan = r?.plan || null;
    }
    return !plan;
  },

  // Discard: the agent's own worktree and branch are removed by the Git server, which saves a
  // checkpoint first — so it can be restored for 7 days. Without a worktree only the record goes.
  async discard(id) {
    const rec = this.byId.get(id);
    if (!rec) return false;
    const name = `“${agClip(rec.title, 80)}”`;
    let ok = null;
    if (rec.worktree) {
      if (!(await this.stopFirst(rec, 'discarded'))) return false;
      ok = await this.viaPlan(id, 'Could not discard the agent', { discard: true }, 'Discard agent', true,
        (expect, ack) => ['agentArchive', id, { discard: true, expect, ack }]);
    }
    if (ok === null) {
      if (!(await confirmBox('Discard this agent?', `${name} is stopped and leaves the list. It can be restored for 7 days.`, 'Discard agent', true))) return false;
      [ok] = await this.run('Could not discard the agent', 'agentArchive', id, { discard: true });
    }
    if (ok) this.refresh();
    return !!ok;
  },

  // Clean (Done group only): the worktree if it is still there, the checkpoints and the record all
  // go, with no Restore. When Git has nothing left of the agent only the item is deleted.
  async clean(id) {
    const rec = this.byId.get(id);
    if (!rec || this.cleaning) return false;
    this.cleaning = true;   // the plan takes a moment: a second click must not open a second dialog
    try {
      if (rec.worktree && !(await this.stopFirst(rec, 'removed'))) return false;
      let ok = await this.viaPlan(id, 'Could not clean the agent', { clean: true }, 'Clean', true, (expect, ack) => ['agentClean', id, { expect, ack }]);
      if (ok === null) {
        if (!(await confirmBox('Clean this agent?', `“${agClip(rec.title, 80)}” is deleted from the list for good. It has no worktree of its own left to remove.`, 'Clean', true))) return false;
        [ok] = await this.run('Could not clean the agent', 'agentClean', id, {});
      }
      if (ok) this.refresh();
      return !!ok;
    } finally { this.cleaning = false; }
  },

  async restore(id) {
    let ok = await this.viaPlan(id, 'Could not restore the agent', { restore: true }, 'Restore agent', false,
      (expect) => ['agentRestore', id, { expect }]);
    if (ok === null) [ok] = await this.run('Could not restore the agent', 'agentRestore', id, {});
    if (ok) this.refresh();
  },

  // A canvas node whose id is the record id shows the same session. Already on some canvas → go
  // there; otherwise add it to the canvas that is open.
  async showOnCanvas(id) {
    const rec = this.byId.get(id), app = this.app;
    if (!rec) return;
    if (app.canvas?.views.has(id)) { app.setView('canvas'); return requestAnimationFrame(() => app.canvas.focusNode(id)); }
    try {
      // A record that is on no canvas is listed too, with an empty canvasId — that is not a node.
      const at = (await agCall('agents')).find((a) => a.nodeId === id && a.canvasId);
      if (at) return void (await app.goNode(at.projectId, id, at.canvasId));
    } catch {}
    if (!app.project || !app.canvas?.doc) return toast('Open a project on the Canvas first, then choose “Show on canvas” again.');
    app.setView('canvas');
    app.canvas.add({ kind: 'terminal', id, agent: agCli(rec), cwd: rec.cwd || undefined, sessionId: rec.sessionId || null, title: rec.title || undefined, start: !!rec.live });
  },

  // Canvas nodes that show an agent record repaint their status pill.
  syncCanvas() { for (const v of this.app?.canvas?.views.values() || []) v.syncAgent?.(); },

  // ─── Review numbers (background) ────────────────────────────────────────
  // One batched summary for every agent; servers without it get one /changes call per agent.
  // Any failure leaves the review axis unknown — labels then speak for the run axis only.
  async loadReview() {
    if (this.rvBusy || typeof window.menorah?.gitApi !== 'function' || Date.now() < this.rvOff) return;
    const targets = this.list.filter((a) => !a.archivedAt && a.run !== 'setup' && (a.repoId || a.repo));
    if (!targets.length) return;
    this.rvBusy = true;
    const repoOf = (a) => String(a.repo || a.repoId), fresh = new Set();
    const put = (a, data) => {
      const x = agReview(data), cur = this.rv.get(a.id);
      if (!x || (cur?.src === 'page' && a.id === this.frameAgent)) return;
      if (!cur) fresh.add(a.id);
      this.rv.set(a.id, { ...x, src: 'api' });
    };
    try {
      let rest = targets;
      if (Date.now() >= this.sumOff) {
        try {
          const r = await agCall('gitApi', '/api/git/review/summary', { items: targets.map((a) => ({ repo: repoOf(a), wt: a.worktree || '' })) });
          const items = Array.isArray(r) ? r : Array.isArray(r?.items) ? r.items : null;
          if (!items) throw new Error('unexpected reply');
          rest = [];
          targets.forEach((a, i) => {
            const it = items.find((x) => x && String(x.repo) === repoOf(a) && (x.wt || '') === (a.worktree || '')) ?? items[i];
            if (it && !it.error) put(a, it); else rest.push(a);
          });
        } catch { this.sumOff = Date.now() + 5 * 60e3; }
      }
      let failed = 0;
      for (const a of rest.slice(0, 24)) {
        try { put(a, await agCall('gitApi', `/api/git/changes?${new URLSearchParams({ repo: repoOf(a), wt: a.worktree || '', from: 'base', to: 'work' })}`)); }
        catch { failed++; }
      }
      // Nothing answers (old Git server): stop asking for a while.
      if (rest.length && failed === Math.min(rest.length, 24)) this.rvOff = Date.now() + 2 * 60e3;
    } finally { this.rvBusy = false; }
    this.track(fresh);
    this.render();
    this.postAgent(false);
    this.syncCanvas();
  },

  // ─── Review tab: iframe + postMessage ───────────────────────────────────
  // URL: <gitOrigin>/review.html?repo=<repo path, else its id>&wt=<worktree rel path or ''>
  //      &agent=<record id>&base=<base branch>&branch=<agent branch>&bar=app (toolbar in our tab row)
  frameUrl(rec) {
    const q = new URLSearchParams({ repo: String(rec.repo || rec.repoId || ''), wt: rec.worktree || '', agent: rec.id, base: rec.base?.branch || '', branch: rec.branch || '', bar: 'app' });
    return `${this.app.info.gitOrigin}/review.html?${q}`;
  },

  // The frame follows the selected agent, but only while the Review tab is showing; it keeps
  // its last agent otherwise (messages are always matched against frameAgent, not the selection).
  syncFrame() {
    const rec = this.cur();
    if (!rec || this.tab !== 'review' || !this.visible()) return;
    const origin = this.app.info?.gitOrigin;
    const why = !AG_ORIGIN.test(origin || '') ? 'The Git server is not running, so Review is not available.'
      : rec.repoId == null && !rec.repo ? 'This agent has no repository to review.'
      : rec.discardedAt && rec.worktree ? 'This agent was discarded — its worktree and branch are gone. Restore it to see the changes again.' : '';
    if (!why && this.frameErr === rec.id) return;   // the "did not load" note is showing
    this.reviewNote.hidden = !why; this.frame.hidden = !!why;
    this.reviewNote.replaceChildren(why ? h('p', why) : '');
    // The worktree is only known once setup is over; a frame opened before that is opened again.
    const url = why || rec.run === 'setup' ? '' : this.frameUrl(rec);
    if (!url || (this.frameAgent === rec.id && this.frameSrc === url)) return;
    const old = this.frameAgent === rec.id ? null : this.rv.get(this.frameAgent);
    if (old) old.src = 'api';
    clearTimeout(this.readyT);
    this.frameAgent = rec.id; this.frameLoaded = false; this.frameReady = false;
    this.agentSig = null; this.agentRun = null; this.touchSig = ''; this.bar = null;
    this.queue = this.queue.filter((x) => x.id === rec.id);
    this.frame.classList.remove('full');
    this.frame.src = this.frameSrc = url;
    // No load event at all (Git server gone): say so instead of leaving an empty pane.
    const id = rec.id;
    this.frameErr = null;
    clearTimeout(this.loadT);
    this.loadT = setTimeout(() => {
      if (this.frameAgent !== id || this.frameLoaded) return;
      this.frameErr = id;
      this.frame.hidden = true; this.reviewNote.hidden = false;
      this.reviewNote.replaceChildren(h('div', h('p', 'The Review page did not load from the Git server.'),
        h('button', { type: 'button', onclick: () => { this.frameErr = null; this.frameAgent = null; this.syncFrame(); } }, 'Try again')));
    }, 12e3);
  },

  // Always to the Git origin, never '*'.
  post(msg) {
    const w = this.frame.contentWindow, origin = this.app.info?.gitOrigin;
    if (!w || !this.frameAgent || !this.frameLoaded || !AG_ORIGIN.test(origin || '')) return false;
    try { w.postMessage(msg, origin); return true; } catch { return false; }
  },

  frameLoad() {
    const id = this.frameAgent;
    if (!id) return;
    this.frameLoaded = true;
    this.postAgent(true);
    // A page that never says menorah:ready still gets the queued commands, a little later.
    clearTimeout(this.readyT);
    this.readyT = setTimeout(() => { if (this.frameAgent === id && !this.frameReady) { this.frameReady = true; this.flush(); } }, 1500);
  },

  flush() {
    const list = this.queue;
    this.queue = [];
    for (const x of list) if (x.id === this.frameAgent) this.post(x.msg);
  },

  // menorah:agent = the record the page is reviewing; sent on load, on menorah:ready and whenever
  // something in it changes. A change of run / turn count is also announced as menorah:turn.
  postAgent(force) {
    const rec = this.byId.get(this.frameAgent);
    if (!rec || !this.frameLoaded) return;
    const st = this.stateOf(rec), rv = this.rv.get(rec.id) || {};
    const msg = { type: 'menorah:agent', id: rec.id, title: rec.title || '', cli: agCli(rec), repo: rec.repo || '', repoId: rec.repoId ? String(rec.repoId) : '',
      worktree: rec.worktree || '', cwd: rec.cwd || '', branch: rec.branch || '', base: { branch: rec.base?.branch || '', sha: rec.base?.sha || '' },
      state: st.key, label: st.label, run: rec.run || '', review: rv.review ?? null, round: agNum(rec.round), turns: agNum(rec.turns) || 0,
      sessionId: rec.sessionId || null, live: !!rec.live, archived: !!rec.archivedAt,
      prompt: String(rec.prompt || '').slice(0, 4000), lastMessage: String(rec.lastMessage || '').slice(0, 4000) };
    const sig = JSON.stringify(msg), run = `${msg.run}|${msg.turns}`, was = this.agentRun;
    if (!force && sig === this.agentSig) return;
    this.agentSig = sig; this.agentRun = run;
    this.post(msg);
    if (!force && was && was !== run) this.post({ type: 'menorah:turn', agentId: rec.id, run: msg.run, turns: msg.turns, state: st.key, lastMessage: msg.lastMessage });
  },

  // Header buttons do not act themselves: the Review page owns the message preview and the
  // merge confirmation. The click is forwarded once the page is there.
  reviewCmd(cmd) {
    const rec = this.cur();
    if (!rec) return;
    this.setTab('review');
    this.queue.push({ id: rec.id, msg: { type: 'menorah:review-cmd', cmd, agentId: rec.id } });
    if (this.frameReady) this.flush();
  },

  // Open Review at one file (a file link in the chat). path = null: just show Review.
  reveal(id, path) {
    if (!this.byId.has(id)) return;
    if (id !== this.sel) this.select(id);
    this.setTab('review');
    if (typeof path !== 'string' || !path) return;
    this.queue.push({ id, msg: { type: 'menorah:reveal', agentId: id, path } });
    if (this.frameReady) this.flush();
  },
  revealPath(path) { if (typeof path === 'string' && AG_ABS.test(path)) this.run('Could not reveal the folder', 'reveal', path); },

  // Files the agent just edited (from the chat transcript), for the page's Follow mode.
  touched(id, f) {
    const str = (l) => (Array.isArray(l) ? l.filter((p) => typeof p === 'string').slice(0, 500) : []);
    const sig = `${f?.last?.id || ''}|${str(f?.latest).length}`;
    if (id !== this.frameAgent || sig === this.touchSig) return;
    this.touchSig = sig;
    this.post({ type: 'menorah:touched', agentId: id, paths: str(f?.latest), path: typeof f?.last?.path === 'string' ? f.last.path : null });
  },

  // Messages from the Review page. Anything not from our frame at the Git origin is ignored.
  onMessage(e) {
    const origin = this.app.info?.gitOrigin;
    if (!origin || e.origin !== origin || e.source !== this.frame.contentWindow) return;
    const m = e.data, id = this.frameAgent;
    if (!id || !m || typeof m !== 'object' || typeof m.type !== 'string') return;
    // Until the new page has loaded, whatever arrives is the previous agent's page talking.
    if (!this.frameLoaded && m.type !== 'menorah:ready') return;
    switch (m.type) {
      case 'menorah:ready': this.frame.classList.remove('full'); this.frameLoaded = true; this.frameReady = true; this.postAgent(true); this.flush(); break;
      case 'menorah:full': this.frame.classList.toggle('full', m.on === true); break;
      case 'menorah:bar': if (!m.agentId || m.agentId === id) { this.bar = m; if (this.cur()) this.renderHead(); } break;
      case 'menorah:send': this.frameSend(id, m); break;
      case 'menorah:review-state': this.frameState(id, m); break;
      case 'menorah:agent-archived': this.frameArchived(id, m); break;
      case 'menorah:chat-at': if (this.visible() && id === this.sel) { this.closeSub(); this.setChat(true); } break;
      case 'menorah:win-drag': if (['start', 'move', 'end'].includes(m.phase)) window.menorah.winDrag?.(m.phase); break;
      case 'menorah:win-zoom': window.menorah.winZoom?.(); break;
    }
  },

  // Send back: the page composed the message, the shell delivers it through the agent's chat
  // channel and tells the page how it went (menorah:sent).
  async frameSend(id, m) {
    const text = typeof m.text === 'string' ? m.text : '';
    const reply = (ok, error) => { if (this.frameAgent === id) this.post({ type: 'menorah:sent', agentId: id, ok, error: error || null }); };
    if (m.agentId !== id) return reply(false, 'This Review page is showing another agent.');
    if (!text.trim()) return reply(false, 'Nothing to send');
    if (text.length > 200000) return reply(false, 'The message is too long.');
    try { await agCall('agentSend', id, text); reply(true); }
    catch (e) { const msg = errText(e); toast(`Could not send to the agent: ${msg}`, 6000); reply(false, msg); }
  },

  frameState(id, m) {
    if (m.agentId != null && m.agentId !== id) return;
    const cur = this.rv.get(id) || {}, fresh = new Set(this.rv.has(id) ? [] : [id]);
    const count = (v, was) => { const n = agNum(Array.isArray(v) ? v.length : v); return n == null ? was ?? null : n; };
    const next = { ...cur, src: 'page', files: count(m.files, cur.files), viewed: count(m.viewed, cur.viewed), drafts: count(m.drafts ?? m.comments, cur.drafts),
      add: count(m.add, cur.add), del: count(m.del, cur.del), open: count(m.open, cur.open), round: count(m.round, cur.round) };
    const v = m.verdict ?? m.review;
    next.review = m.merged && m.merged !== 'false' ? 'merged' : typeof v === 'string' && agHas(AG_REVIEW, v) ? AG_REVIEW[v]
      : next.files == null ? cur.review ?? null : next.files > 0 ? (next.open > 0 ? 'sent-back' : 'unreviewed') : 'clean';
    this.rv.set(id, next);
    // An explicit verdict (Approve, Merge) is kept on the record, so the sidebar stays right
    // after the Review page closes. Counts derived from the file list are not written back.
    const explicit = next.review === 'merged' && m.merged ? 'merged' : next.review === 'approved' ? 'approved' : null;
    const rec = this.list.find((a) => a.id === id);
    if (explicit && rec && rec.review !== explicit) agCall('agentUpdate', id, { review: explicit }).catch(() => {});
    this.track(fresh);
    this.render();
    this.syncCanvas();
  },

  // The page removed the worktree / branch on the Git server; the record follows.
  async frameArchived(id, m) {
    if (m.agentId != null && m.agentId !== id) return;
    await this.run('Could not archive the agent', 'agentArchive', id, { discard: !!m.discard });
    this.refresh();
  },

  // ─── Files tab ──────────────────────────────────────────────────────────
  // The Git page keeps its view mode for every frame of its origin, so it is not embedded here in
  // Files mode; phase 1 shows where the files are and opens the Git view on the agent's worktree.
  syncFiles(rec) {
    const gone = !!rec?.discardedAt, sig = `${rec?.id}|${rec?.cwd}|${rec?.worktree}|${gone}`;
    if (!rec || this.tab !== 'files' || this.filesSig === sig) return;
    this.filesSig = sig;
    const repo = rec.repo || rec.repoId;
    this.filesEl.replaceChildren(h('div', ...[
      h('p', gone ? 'This agent was discarded — its worktree is gone. Restore it to see the files again.'
        : 'Browsing the agent’s files here comes in a later step. Until then, open the worktree in the Git view, or its folder.'),
      rec.cwd && !gone ? h('span.mono', rec.cwd) : null,
      repo && !gone ? h('button', { type: 'button', onclick: () => this.app.openGit(repo, rec.worktree || '') }, icon('branch'), 'Open in Git view') : null,
      rec.cwd && !gone ? h('button', { type: 'button', onclick: () => this.revealPath(rec.cwd) }, icon('folder'), 'Reveal in Finder') : null,
    ].filter(Boolean)));
  },

  // ─── Terminal tab ───────────────────────────────────────────────────────
  // One xterm, attached to the PTY of the selected agent while the tab shows. Attaching makes
  // this window a viewer of the session; the canvas detaches viewers when it lets go of a node,
  // so the tab attaches again every time it comes back into view.
  ensureTerm() {
    if (this.term) return true;
    if (typeof Terminal === 'undefined' || !this.termHost.offsetWidth) return false;
    const t = this.term = new Terminal({
      fontFamily: 'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, monospace', fontSize: 13, lineHeight: 1.15,
      cursorBlink: true, allowProposedApi: true, scrollback: 10000, theme: typeof XTERM_THEME === 'undefined' ? undefined : XTERM_THEME, macOptionIsMeta: false,
      macOptionClickForcesSelection: true, rightClickSelectsWord: false, drawBoldTextInBrightColors: true,
    });
    try { this.termFit = new FitAddon.FitAddon(); t.loadAddon(this.termFit); } catch {}
    try { t.loadAddon(new Unicode11Addon.Unicode11Addon()); t.unicode.activeVersion = '11'; } catch {}
    try { t.loadAddon(new WebLinksAddon.WebLinksAddon((e, url) => window.open(url))); } catch {}
    try { TermLinks.attach(t, { cwd: () => this.cur()?.cwd || '', open: openTermLink }); } catch {}
    t.onData((d) => { if (this.termLive && this.termId) window.menorah.ptyWrite?.(this.termId, d); });
    t.onResize(({ cols, rows }) => { if (this.termLive && this.termId) window.menorah.ptyResize?.(this.termId, cols, rows); });
    try { VnKey.attach(t, { el: this.termHost, config: () => vnInput.config('term'), onToggle: () => vnInput.toggle(), onForeign: () => vnInput.foreignSeen() }); } catch {}
    t.open(this.termHost);
    let raf = 0;
    new ResizeObserver(() => { cancelAnimationFrame(raf); raf = requestAnimationFrame(() => this.fitTerm()); }).observe(this.panes.terminal);
    return true;
  },

  fitTerm() { if (this.term && this.termHost.offsetWidth) { try { this.termFit?.fit(); } catch {} } },

  termNote(text, rec) {
    this.termOver.replaceChildren(h('div', h('p', text),
      rec && !rec.archivedAt ? h('button.primary', { type: 'button', onclick: () => this.resume(rec.id) }, icon('play'), 'Resume') : null));
    this.termOver.hidden = false;
  },

  termStopped(text) {
    this.termLive = false;
    this.termNote(text, this.byId.get(this.termId));
  },

  termAttached(r) {
    this.termLive = true;
    this.termOver.hidden = true;
    this.term.reset();
    if (r?.buffer) this.term.write(r.buffer);
    // The session may have been started at another size (the canvas node, or 120x36 on resume).
    this.fitTerm();
    window.menorah.ptyResize?.(this.termId, this.term.cols, this.term.rows);
    this.term.focus();
  },

  async syncTerm(force) {
    const rec = this.cur();
    if (!rec || this.tab !== 'terminal' || !this.visible()) return this.leaveTerm();
    if (this.termId && this.termId !== rec.id) this.leaveTerm();
    // Not forced (a list update): attach only when the session just came to life, or was never tried.
    if (!force && this.termId === rec.id && (this.termLive || !rec.live)) {
      if (this.termLive && !rec.live) this.termStopped('Session stopped. Resume to continue the same conversation.');
      return;
    }
    if (!this.ensureTerm()) {
      // Not laid out yet (the view was just shown): try once more on the next frame.
      const again = typeof Terminal !== 'undefined' && !this.termRetry;
      this.termRetry = again;
      if (again) requestAnimationFrame(() => this.syncTerm(true));
      return this.termNote(typeof Terminal === 'undefined' ? 'The terminal component did not load.' : 'Opening the terminal…');
    }
    this.termRetry = false;
    this.fitTerm();
    const id = this.termId = rec.id, seq = ++this.termSeq;
    this.termLive = false;
    let r;
    try { r = await agCall('ptyStart', { nodeId: id, agent: agCli(rec), cwd: rec.cwd || '', sessionId: rec.sessionId || '', cols: this.term.cols, rows: this.term.rows, attachOnly: true }); }
    catch (e) { if (seq === this.termSeq) this.termNote(`Could not open the terminal: ${errText(e)}`, rec); return; }
    if (seq !== this.termSeq || this.termId !== id) return;
    if (!r || r.stopped) { this.term.reset(); return this.termStopped(rec.archivedAt ? 'This agent is archived. Restore it to continue.' : 'Session stopped. Resume to continue the same conversation.'); }
    this.termAttached(r);
  },

  // Stop viewing — unless the canvas shows the same session in a node of its own.
  leaveTerm() {
    const id = this.termId;
    if (!id) return;
    this.termId = null; this.termLive = false; this.termSeq++;
    if (!this.app.canvas?.views.has(id)) window.menorah.ptyDetach?.(id);
  },

  // Files dropped on / pasted into the terminal are typed as paths, like on the canvas.
  termPaths(paths) {
    if (!this.termLive || !this.termId) return toast('The session is stopped — click Resume first.');
    const text = paths.map((p) => quotePath(p, this.isWin())).join(' ');
    window.menorah.ptyWrite?.(this.termId, `\x1b[200~${text} \x1b[201~`);
    this.term.focus();
  },

  bindTermFiles() {
    const pane = this.panes.terminal;
    pane.addEventListener('dragover', (e) => { e.preventDefault(); e.dataTransfer.dropEffect = 'copy'; });
    pane.addEventListener('drop', async (e) => {
      e.preventDefault();
      let paths = [];
      try { paths = await droppedPaths(e.dataTransfer); } catch (err) { return toast(errText(err)); }
      if (paths.length) this.termPaths(paths);
    });
    pane.addEventListener('paste', async (e) => {
      const it = pasteIntent(e.clipboardData);
      if (!it) return;
      e.preventDefault(); e.stopPropagation();
      try {
        let paths = await droppedPaths(e.clipboardData, 'clipboard', it.realOnly);
        if (!paths.length && it.text) return void this.term?.paste(it.text);
        if (!paths.length) { const p = await agCall('clipboardImage'); if (p) paths = [p]; }
        if (paths.length) this.termPaths(paths); else toast('The clipboard has no image or text.');
      } catch (err) { toast(errText(err)); }
    }, true);
  },

  // ─── Chat column ────────────────────────────────────────────────────────
  chatState(rec) { return !rec.live ? 'stopped' : rec.run === 'setup' || rec.run === 'working' ? 'running' : 'idle'; },

  dropChat() {
    if (!this.chat) return;
    this.drafts.set(this.chatNode.id, this.chat.input?.value || '');
    this.chat.stop();
    this.chat.el.remove();
    this.chat = null; this.chatNode = null; this.chatOn = false;
  },

  // Same ChatView as the canvas and the dock: it reads the transcript of the agent's own
  // session and types into its PTY. It polls only while the column is on screen.
  syncChat() {
    const rec = this.cur();
    if (this.chat && (!rec || this.chatNode.id !== rec.id)) this.dropChat();
    if (this.sub && this.sub.agent !== rec?.id) this.dropSub();
    const s = this.sub, shown = !!rec && this.ui.chat && this.visible();
    if (!shown || s) { this.chat?.stop(); this.chatOn = false; }
    if (s && shown !== s.on) { s.on = shown; if (shown) s.chat.start(false); else s.chat.stop(); }
    if (!shown || s) return;
    if (!this.chat) {
      if (typeof ChatView === 'undefined') { this.chatHost.replaceChildren(h('div.ag-note', 'The chat component did not load.')); return; }
      const node = this.chatNode = { id: rec.id, agent: agCli(rec), sessionId: rec.sessionId || null, cwd: rec.cwd || '' };
      const chat = this.chat = new ChatView(node, {
        write: (d) => { if (!this.byId.get(node.id)?.live) return toast('The session is stopped — send a message or click Resume.'); window.menorah.ptyWrite?.(node.id, d); },
        // A stopped session: sending a message resumes it (agentSend does both); no text = just resume.
        resume: async (text) => {
          chat.setNote?.('Resuming…');
          try { await (text ? agCall('agentSend', node.id, text) : agCall('agentStart', node.id)); }
          catch (e) {
            toast(`Could not resume the session: ${errText(e)}`, 6000);
            if (text && !chat.input.value) { chat.input.value = text; chat.autosize(); }
          } finally { chat.setNote?.(''); }
        },
        onFocus: () => {}, isWin: this.isWin(), onFiles: (f) => this.touched(node.id, f), sizeKey: 'agents', drop: true,
      });
      this.chatHost.replaceChildren(chat.el);
      const d = this.drafts.get(rec.id);
      if (d && chat.input) { chat.input.value = d; chat.autosize(); }
    }
    if (rec.sessionId) this.chatNode.sessionId = rec.sessionId;
    this.chat.setState(this.chatState(rec));
    if (!this.chatOn) { this.chat.start(false); this.chatOn = true; }
  },

  // ─── Keys ───────────────────────────────────────────────────────────────
  // ⌘1/2/3, ⌘T, ⌘B, ⌘J belong to the native menu (ws:command) — handling them here too would
  // run them twice. Only "/" lives in the page.
  onKey(e) {
    if (e.key !== '/' || e.metaKey || e.ctrlKey || e.altKey || !this.visible() || !$('#modal').hidden) return;
    const t = document.activeElement;
    if (t && (/^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || t.isContentEditable)) return;
    e.preventDefault();
    if (!this.ui.side) { this.ui.side = true; this.applyUi(); this.saveUi(); }
    this.filterEl.focus(); this.filterEl.select();
  },

  // ─── New agent ──────────────────────────────────────────────────────────
  // ⌘T anywhere, the sidebar button, or ws:command { type: 'new-agent', cli }.
  async newAgent({ cli } = {}) {
    if (this.dlg) { if (cli) this.dlg.setCli(cli); return this.dlg.focus(); }
    if (!$('#modal').hidden) return;   // another dialog is open — leave it alone
    const rec = await modal((d, close) => this.composer(d, close, cli));
    this.dlg = null;
    if (rec && typeof rec.id === 'string') this.created(rec);
  },

  created(rec) {
    if (!this.byId.has(rec.id)) { this.list = [rec, ...this.list]; this.byId.set(rec.id, rec); }
    if (this.ui.repo && rec.repo !== this.ui.repo) this.ui.repo = '';
    this.listSig = '';
    this.app.setView('agents');
    this.select(rec.id);
    this.refresh();
  },

  // The folder the user is working in: the open canvas tab's own, else the project's.
  hereDir() {
    const p = this.app.project;
    return p?.canvases?.find((c) => c.id === p.canvasId)?.cwd || p?.cwd || '';
  },

  // Where the composer starts: { from, value }. `from` = the repositories Auto chooses among, `value` =
  // the option that is on: AG_AUTO, a path, or '' when the user has to choose.
  defaultRepo(repos, last) {
    const can = (l) => l.filter((r) => !r.readOnly), at = (path) => path && repos.find((r) => r.path === path);
    const filter = this.visible() && at(this.ui.repo), cur = this.visible() && at(this.cur()?.repo);
    // In the Agents view the project is the one of the selected agent, not the canvas behind it.
    let near = agReposAt(repos, cur ? cur.groupPath || cur.path : this.hereDir());
    if (!near.length) near = at(last.repo) ? [at(last.repo)] : repos;
    const from = can(near);
    const value = filter && !filter.readOnly ? filter.path : from.length > 1 ? AG_AUTO : from[0]?.path || '';
    return { from: from.length > 1 ? from : can(repos), value };
  },

  // <optgroup> per project folder, repositories by their place in it.
  repoOptions(repos) {
    const groups = new Map();
    for (const r of repos) {
      const k = r.group || '';
      if (!groups.has(k)) groups.set(k, []);
      groups.get(k).push(r);
    }
    const names = [...groups.values()].map((l) => l[0].groupName);
    return [...groups].sort((a, b) => !a[0] - !b[0]).map(([k, list]) => {
      const { groupName, groupPath } = list[0], twin = names.filter((n) => n === groupName).length > 1;
      return h('optgroup', { label: !k ? 'Other repositories' : !groupName ? agBase(groupPath) || k : twin ? `${groupName} — ${groupPath}` : groupName },
        list.map((r) => {
          const name = r.name || agBase(r.path);
          const label = agRel(r) || (k && list.length > 1 ? `${name} (project root)`
            : !k && list.some((x) => x !== r && (x.name || agBase(x.path)) === name) ? `${name} — ${r.path}` : name);
          return h('option', { value: r.path, disabled: !!r.readOnly, title: r.readOnly ? String(r.readOnly) : r.path }, r.readOnly ? `${label} (read-only clone)` : label);
        }));
    });
  },

  composer(d, close, cliWanted) {
    d.classList.add('ag-dlg');
    const last = agLoad(AG_LAST, {}) || {}, isWin = this.isWin();
    let repos = [], from = [], busy = false, slugAuto = true, brSeq = 0, typed = '';
    let hist = agLoad(AG_PROMPTS, []);
    if (!Array.isArray(hist)) hist = [];
    hist = hist.filter((x) => typeof x === 'string' && x);
    let hi = hist.length;
    const opt = (value, label) => h('option', { value }, label);

    const ta = h('textarea', { rows: 4, spellcheck: 'false', placeholder: 'What should the agent do? Leave it empty to open an idle session.' });
    ta.value = this.draft || '';
    const repoSel = h('select.ag-repo', { title: 'Repository the agent works in' });
    const baseSel = h('select', { title: 'Base branch — the agent’s branch starts from it and is compared against it' });
    const cliSel = h('select', { title: 'Which CLI runs the agent' }, opt('claude', 'Claude'), opt('codex', 'Codex'));
    const modelSel = h('select', { title: 'Model' });
    const permSel = h('select', { title: 'Permission mode' }, AG_PERMS.map(([v, l]) => opt(v, l)));
    const kindSel = h('select', { title: 'Branch prefix' }, opt('feat', 'feat/'), opt('hotfix', 'hotfix/'));
    const wt = h('input', { type: 'checkbox' });
    const slugEl = h('input.ag-slug', { type: 'text', maxlength: 40, spellcheck: 'false', dataset: { novn: '' }, title: 'Name of the worktree folder (.worktrees/<name>) and the end of the branch name' });
    const prevEl = h('span.ag-prev');
    const noteEl = h('p.ag-pick', { hidden: true });
    const moreRow = h('div.ag-rowx', { hidden: true }, h('label', 'Branch kind', kindSel));
    const errEl = h('p.err', { hidden: true });
    const startLb = h('span', 'Start');
    const startBtn = h('button.primary', { type: 'button', onclick: () => start() }, startLb, h('span.ag-kbd', '⌘↵'));
    const fail = (msg) => { errEl.textContent = msg || ''; errEl.hidden = !msg; };

    cliSel.value = cliWanted === 'codex' || (!cliWanted && last.cli === 'codex') ? 'codex' : 'claude';
    permSel.value = AG_PERMS.some(([v]) => v === last.perm) ? last.perm : 'auto';
    kindSel.value = last.kind === 'hotfix' ? 'hotfix' : 'feat';
    wt.checked = last.worktree !== false;

    const fillModels = () => {
      const list = (typeof CHAT_MODELS !== 'undefined' && CHAT_MODELS[cliSel.value]) || [];
      modelSel.replaceChildren(...list.map(([v, l]) => opt(v, l)));
      modelSel.hidden = !list.length;
      const want = last.model?.[cliSel.value];
      if (want && list.some(([v]) => v === want)) modelSel.value = want;
      permSel.hidden = cliSel.value !== 'claude';   // permission modes are Claude Code's
    };
    const slugNow = () => (slugEl.value.replace(/-+$/, '') || agSlug(ta.value));
    const preview = () => {
      if (slugAuto) slugEl.value = agSlug(ta.value);
      slugEl.disabled = !wt.checked;
      const auto = repoSel.value === AG_AUTO, repo = repos.find((r) => r.path === repoSel.value), dir = wt.checked ? `/.worktrees/${slugNow()}` : '';
      const where = repo ? agRel(repo) || repo.name || agBase(repo.path) : '…';
      prevEl.textContent = wt.checked ? `${where}${dir} · ${kindSel.value}/${agStamp()}_${slugNow()}` : `No worktree: the agent works in ${repo ? where : 'the repository folder'} itself`;
      baseSel.hidden = auto;   // branches belong to a repository; the chosen one starts from its default base
      prevEl.title = repo ? `${repo.path}${dir}` : '';
      const nested = repo && wt.checked ? repos.filter((r) => r !== repo && agUnder(r.path, repo.path)).length : 0;
      noteEl.textContent = nested ? `${nested === 1 ? 'One repository' : `${nested} repositories`} inside this folder will not be in the worktree — to work on one of them, choose it instead.`
        : auto ? `Claude reads your task, chooses one of ${from.length} repositories and tells you which one and why.` : '';
      noteEl.hidden = !noteEl.textContent;
    };
    const onInput = () => { this.draft = ta.value; preview(); };

    const loadBranches = async () => {
      const repo = repos.find((r) => r.path === repoSel.value), seq = ++brSeq;
      baseSel.replaceChildren(opt('', 'from …'));
      baseSel.disabled = true;
      if (!repo) return;
      let names = [], cur = '', def = '', note = '';
      try {
        const x = await agCall('gitApi', `/api/git/detail?${new URLSearchParams({ repo: repo.path, wt: '' })}`);
        const pick = (l) => (Array.isArray(l) ? l.map((b) => (typeof b === 'string' ? b : b?.name)).filter((n) => typeof n === 'string' && n) : []);
        names = [...new Set([...pick(x?.branches?.local), ...pick(x?.branches?.remote)])].slice(0, 400);
        cur = typeof x?.status?.branch === 'string' ? x.status.branch : '';
        def = [x?.defaultBase, x?.settings?.defaultBase].find((v) => typeof v === 'string' && v) || '';
      } catch (e) { note = errText(e); }
      if (seq !== brSeq || !d.isConnected) return;
      baseSel.disabled = false;
      if (!names.length) {
        baseSel.replaceChildren(opt('', 'from the default branch'));
        if (note) fail(`Could not list the branches (${note}). The agent will start from the repository’s default branch.`);
        return;
      }
      baseSel.replaceChildren(...names.map((n) => opt(n, `from ${n}`)));
      baseSel.value = [last.base?.[repo.path], def, 'develop', 'main', 'master', cur, names[0]].find((n) => n && names.includes(n));
    };

    (async () => {
      let list = [];
      try { list = await agCall('repos'); } catch (e) { fail(`Could not list the repositories: ${errText(e)}`); }
      if (!d.isConnected) return;
      repos = (Array.isArray(list) ? list : []).filter((r) => r && typeof r.path === 'string' && r.path);
      this.repos = repos;
      if (!repos.length) { if (errEl.hidden) fail('No repository yet — add a project that has a Git repository first.'); return; }
      const def = this.defaultRepo(repos, last);
      from = def.from;
      repoSel.replaceChildren(...[
        h('option', { value: '', disabled: true, hidden: true }, 'Choose a repository…'),
        from.length > 1 ? opt(AG_AUTO, 'Auto — from the task') : null,
        ...this.repoOptions(repos)].filter(Boolean));
      repoSel.value = def.value;
      preview();
      loadBranches();
    })();

    // ↑ on the first line / ↓ on the last: walk through earlier prompts, like a shell.
    const recall = (dir) => {
      const v = ta.value;
      if (!hist.length || (dir < 0 ? v.slice(0, ta.selectionStart).includes('\n') : v.slice(ta.selectionEnd).includes('\n'))) return false;
      if (hi === hist.length) typed = v; else if (v !== hist[hi]) { hi = hist.length; typed = v; }
      const i = hi + dir;
      if (i < 0) return true;
      if (i > hist.length) return false;
      hi = i;
      ta.value = i === hist.length ? typed : hist[i];
      const at = dir < 0 ? 0 : ta.value.length;
      ta.setSelectionRange(at, at);
      onInput();
      return true;
    };

    const addPaths = (paths) => {
      const add = paths.map((p) => quotePath(p, isWin)).join(' ');
      ta.value = ta.value.trim() ? `${ta.value.replace(/\s+$/, '')}\n${add}` : add;
      onInput(); ta.focus();
    };
    const hasFiles = (e) => [...e.dataTransfer.types].some((t) => t === 'Files' || t === 'application/x-menorah-path' || t === 'text/uri-list');
    d.addEventListener('dragover', (e) => { if (!hasFiles(e)) return; e.preventDefault(); e.dataTransfer.dropEffect = 'copy'; ta.classList.add('drop'); });
    d.addEventListener('dragleave', (e) => { if (!d.contains(e.relatedTarget)) ta.classList.remove('drop'); });
    d.addEventListener('drop', async (e) => {
      if (!hasFiles(e)) return;
      e.preventDefault(); ta.classList.remove('drop');
      try { const paths = await droppedPaths(e.dataTransfer); if (paths.length) addPaths(paths); else toast('Nothing to attach — drop image files or files from Finder.'); }
      catch (err) { fail(errText(err)); }
    });
    ta.addEventListener('paste', async (e) => {
      const it = pasteIntent(e.clipboardData);
      if (!it) return;
      e.preventDefault();
      try {
        let paths = it.any ? await droppedPaths(e.clipboardData, 'clipboard', it.realOnly) : [];
        if (!paths.length && it.text) { ta.setRangeText(it.text, ta.selectionStart, ta.selectionEnd, 'end'); return onInput(); }
        if (!paths.length) { const p = await agCall('clipboardImage'); if (p) paths = [p]; }
        if (paths.length) addPaths(paths);
      } catch (err) { fail(errText(err)); }
    });

    const start = async () => {
      if (busy) return;
      const prompt = ta.value.trim();
      const idle = () => { busy = false; startBtn.disabled = repoSel.disabled = false; startLb.textContent = 'Start'; };
      let why = '';
      if (repoSel.value === AG_AUTO) {
        if (!prompt) { ta.focus(); return fail('Describe the task so the repository can be chosen from it, or choose a repository yourself.'); }
        busy = true; startBtn.disabled = repoSel.disabled = true; startLb.textContent = 'Choosing repository…'; fail('');
        let r = null, err = '';
        try { r = await agCall('gitApi', '/api/git/pick-repo', { prompt, repos: from.map((x) => x.path) }); } catch (e) { err = errText(e); }
        if (!d.isConnected) return;   // cancelled: nothing has been created yet, and the task is kept as the draft
        const hit = r && from.find((x) => x.path === r.path);
        if (!hit) {
          idle(); repoSel.value = ''; preview(); repoSel.focus();
          return fail(err ? `Could not choose a repository: ${err}\nChoose it yourself.` : `Not sure which repository this task is for${r?.reason ? ` — ${r.reason}` : ''}\nChoose it yourself, or say more in the task.`);
        }
        why = r.reason || 'Chosen from the task.';
        repoSel.value = hit.path;
        preview();
        await loadBranches();
        if (!d.isConnected) return;
      }
      const repo = repos.find((r) => r.path === repoSel.value);
      if (!repo) { repoSel.focus(); return fail('Choose a repository for the agent.'); }
      const cli = cliSel.value, model = modelSel.hidden ? '' : modelSel.value;
      const opts = { repo: repo.path, repoId: repo.id ?? null, cli, kind: kindSel.value, prompt, worktree: wt.checked, cols: 120, rows: 36 };
      if (why) opts.repoWhy = why;
      if (baseSel.value) opts.base = baseSel.value;
      if (wt.checked) opts.slug = slugNow();
      if (model && model !== 'default') opts.model = model;
      if (cli === 'claude') opts.permissionMode = permSel.value;
      const inProj = (p) => p && typeof p.cwd === 'string' && (repo.path === p.cwd || repo.path.startsWith(`${p.cwd}/`));
      const proj = inProj(this.app.project) ? this.app.project : (this.app.projects || []).find(inProj) || this.app.project;
      if (proj?.id != null) opts.projectId = proj.id;
      busy = true; startBtn.disabled = true; startLb.textContent = 'Starting…'; fail('');
      let rec;
      try { rec = await agCall('agentCreate', opts); }
      catch (e) {
        idle();
        // The dialog stays open with the error; closed meanwhile (Esc) → say it where it can be seen.
        if (d.isConnected) fail(errText(e)); else toast(`Could not start the agent: ${errText(e)}`, 8000);
        return;
      }
      if (prompt) agSave(AG_PROMPTS, [...hist.filter((x) => x !== prompt), prompt].slice(-20));
      agSave(AG_LAST, { repo: repo.path, cli, perm: permSel.value, kind: kindSel.value, worktree: wt.checked,
        model: { ...last.model, [cli]: model || 'default' }, base: { ...last.base, ...(baseSel.value && { [repo.path]: baseSel.value }) } });
      this.draft = '';
      if (why) toast(`Agent works in ${agRel(repo) || repo.name || agBase(repo.path)} — ${why}`, 9000);
      if (d.isConnected) close(rec); else if (rec && typeof rec.id === 'string') this.created(rec);
    };

    ta.addEventListener('input', onInput);
    ta.addEventListener('keydown', (e) => {
      if ((e.key === 'ArrowUp' || e.key === 'ArrowDown') && !e.shiftKey && !e.altKey && !e.metaKey && !e.ctrlKey && !e.isComposing && recall(e.key === 'ArrowUp' ? -1 : 1)) e.preventDefault();
    });
    d.addEventListener('keydown', (e) => { if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.isComposing) { e.preventDefault(); e.stopPropagation(); start(); } });
    repoSel.addEventListener('change', () => { fail(''); preview(); loadBranches(); });
    cliSel.addEventListener('change', fillModels);
    kindSel.addEventListener('change', preview);
    wt.addEventListener('change', preview);
    slugEl.addEventListener('input', () => { slugAuto = false; slugEl.value = agPlain(slugEl.value).replace(/[^a-z0-9-]+/g, '-').replace(/-{2,}/g, '-').replace(/^-/, '').slice(0, 40); preview(); });
    slugEl.addEventListener('blur', () => { if (!slugEl.value) { slugAuto = true; preview(); } });

    d.append(
      h('h3', 'New agent'),
      h('div.ag-in',
        ta,
        h('div.ag-rowx', repoSel, baseSel, cliSel, modelSel, permSel,
          h('button.ghost.ag-more', { type: 'button', title: 'More options', onclick: () => { moreRow.hidden = !moreRow.hidden; } }, '⋯ More')),
        moreRow,
        h('div.ag-rowx', h('label', wt, 'New worktree'), slugEl, prevEl),
        noteEl,
        errEl),
      h('div.ag-ft', h('span.ag-hint', 'Drop images or files to attach · ↑ for earlier prompts'),
        h('button', { type: 'button', onclick: () => close(null) }, 'Cancel'), startBtn));
    fillModels();
    preview();
    this.dlg = { focus: () => ta.focus(), setCli: (c) => { cliSel.value = c === 'codex' ? 'codex' : 'claude'; fillModels(); } };
  },
};
