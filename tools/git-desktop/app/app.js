// Khung app: menu cấp 1 (Project → Git, Canvas), thanh trên (project, dải tab canvas), nạp
// project, nhận lệnh từ menu, nói chuyện với iframe Git (tab Agents ở cột trái của nó).
'use strict';

const GIT_TERM_ID = /^gk-term:[\w-]{1,40}$/;   // phiên shell ở khay Terminal của tab Git

const app = {
  info: null,
  project: null,
  projects: [],
  view: 'canvas',
  canvas: null,
  gitLoaded: false,
  gitReady: false,
  stats: {},

  async init() {
    this.info = await window.menorah.info();
    document.body.classList.toggle('win', this.info.platform === 'win32');
    // ⌘+ / ⌘− phóng cả trang, nhưng ba nút đèn do hệ điều hành vẽ thì không: rail co theo sẽ hẹp
    // hơn ba nút và đè lên header. Đổi mức zoom làm trang đổi cỡ (sự kiện resize), nên đo lại ở đó.
    const railZoom = () => document.documentElement.style.setProperty('--rail-z', String(1 / (window.menorah.zoomFactor() || 1)));
    railZoom();
    window.addEventListener('resize', railZoom);
    if (this.info.ptyError) toast(`Could not start menorah-agentd: ${this.info.ptyError}`, 8000);

    this.canvas = new Canvas({ info: this.info, onStatus: () => {}, onContextMenu: (e, at) => this.openNodeMenu(e, at) });

    $$('.rail-btn[data-view]').forEach((t) => t.addEventListener('click', () => this.setView(t.dataset.view)));
    $('#rail-settings').addEventListener('click', () => this.openSettings());
    $$('[data-new]').forEach((b) => b.addEventListener('click', () => this.newNode(b.dataset.new)));
    document.addEventListener('click', (e) => {
      if (!e.target.closest('#project-menu')) $('#project-menu').hidden = true;
      if (!e.target.closest('#canvas-menu')) $('#canvas-menu').hidden = true;
      if (!e.target.closest('#node-menu')) $('#node-menu').hidden = true;
    });
    $('#zoom-in').addEventListener('click', () => this.canvas.zoomBy(1.2));
    $('#zoom-out').addEventListener('click', () => this.canvas.zoomBy(1 / 1.2));
    $('#zoom-reset').addEventListener('click', () => { const r = $('#stage').getBoundingClientRect(); this.canvas.zoomAt(r.left + r.width / 2, r.top + r.height / 2, 1); });
    $('#zoom-fit').addEventListener('click', () => this.canvas.fit());
    $('#resume-all').addEventListener('click', () => this.canvas.resumeAll());
    $('#close-sel').addEventListener('click', () => this.canvas.removeSelected());
    this.bindShots();
    this.bindGitFrame();
    AgentDock.init(this);
    Usage.init();
    // Agents view (agents.js). A failure there must not take the rest of the app down.
    try { Agents.init(this); } catch (e) { console.error(e); toast(`The Agents view could not start: ${e.message}`, 8000); }
    // Bộ gõ của máy có thể vừa bật / tắt khi người dùng ở app khác: dò lại mỗi lần quay về.
    vnInput.probe();
    window.addEventListener('focus', () => vnInput.probe());
    vnInput.listen(() => this.postGit({ type: 'menorah:vnkey', ...vnInput.config(), term: vnInput.config('term') }));
    // Plugin gõ tiếng Việt cho mọi ô nhập của app (note, chat, đổi tên…); terminal gắn riêng.
    // Ô soạn của khung Chat là prompt của agent: theo luật của terminal (macOS luôn dùng bộ gõ tích hợp).
    const isPrompt = (t) => t?.tagName === 'TEXTAREA' && !!t.closest('.chat .composer');
    VnKey.attachFields(document, { config: (t) => vnInput.config(isPrompt(t) ? 'term' : 'field'), onToggle: () => vnInput.toggle(), onForeign: () => vnInput.foreignSeen() });
    // Terminal canvas / ô soạn Chat đang focus → vnInput chặn bộ gõ của máy khi cần (khay của tab Git báo qua postMessage).
    const isTerm = (t) => !!t?.classList?.contains('xterm-helper-textarea') || isPrompt(t);
    document.addEventListener('focusin', (e) => vnInput.termFocus('app', isTerm(e.target)));
    document.addEventListener('focusout', (e) => { if (!e.relatedTarget) vnInput.termFocus('app', false); });
    setInterval(() => this.pollStats(), 2000);
    setInterval(() => this.pushAgents(), 3000);

    window.menorah.onCommand((cmd) => this.command(cmd));
    window.menorah.onTheme?.((mode) => this.themeChanged(mode));
    window.menorah.onLimitAlert((msg) => toast(msg, 8000));

    const q = new URLSearchParams(location.search);
    this.gitQuery = q.get('git') || '';
    const st = await window.menorah.projects();
    this.projects = st.projects;
    const start = this.projects.find((p) => p.id === st.lastId) || this.projects[0];
    if (start) await this.openProject(start.id);
    else this.showNoProject();
    this.setView(q.get('view') || (Agents.available ? 'agents' : 'canvas'));
  },

  // ─── Menu cấp 1 ────────────────────────────────────────────────────────
  // 'agents' = the Agents view (agents.js). A shell without agent records (the old Electron one)
  // keeps the old meaning: the Git page with its Agents tab open in the left column.
  setView(view) {
    const legacy = view === 'agents' && !Agents.available;
    // Bản cũ: Statistics và Settings (nhà cung cấp AI) là mục riêng trên rail — giờ là mục của AI Hub.
    if (view === 'stats' || view === 'settings') { AIHub.section = view === 'stats' ? 'stats' : 'providers'; view = 'hub'; }
    if (legacy) view = 'git';
    else if (!['agents', 'canvas', 'git', 'hub', 'plugins'].includes(view)) view = 'canvas';
    this.view = view;
    $$('.rail-btn').forEach((t) => t.classList.toggle('on', t.dataset.view === view));
    for (const v of ['agents', 'canvas', 'git', 'hub', 'plugins']) $(`#view-${v}`).hidden = v !== view;
    if (view === 'hub') AIHub.show();
    if (view === 'plugins') Plugins.show();
    if (view === 'git' && !this.gitLoaded) {
      $('#git-frame').src = `${this.info.gitOrigin}/git.html?git=${encodeURIComponent(this.gitQuery)}`;
      this.gitLoaded = true;
    }
    if (legacy) { this.wantAgentsTab = true; this.postGit({ type: 'menorah:side', tab: 'agents' }); }
    if (view === 'git') this.pushAgents();
    AgentDock.sync();
    Agents.sync();
    // syncSize: a node that shows an agent record takes its PTY back from the Agents view's Terminal tab.
    if (view === 'canvas') requestAnimationFrame(() => { for (const v of this.canvas.views.values()) { v.fit?.(); v.syncSize?.(); } });
  },

  // Badge: số phiên đang chạy trên từng canvas của project (dải tab) và tổng (icon Canvas).
  async pollStats() {
    if (!this.project || document.hidden) return;
    try { this.stats = await window.menorah.canvasStats(this.project.id); } catch { return; }
    const run = Object.values(this.stats).reduce((n, x) => n + x.running, 0);
    const el = $('#rail-running');
    el.hidden = !run; el.textContent = run;
    el.parentElement.title = run ? `Canvas (⌘3) · ${run} session${run > 1 ? 's' : ''} running` : 'Canvas (⌘3)';
    for (const t of $$('.ctab')) {
      const st = this.stats[t.dataset.id];
      const n = t.querySelector('.ctab-n');
      n.textContent = st?.total ? (st.running ? `${st.running}/${st.total}` : st.total) : '';
      n.classList.toggle('run', !!st?.running);
      n.title = st?.total ? `${st.total} terminal${st.total > 1 ? 's' : ''} · ${st.running} running` : '';
    }
  },

  // ─── Canvas trong project ───────────────────────────────────────────────
  // Breadcrumb của canvas: [project ▾] / tab 1 · tab 2 … Chưa có project thì chỉ còn nút chọn thư mục.
  renderCanvasTabs() {
    const bar = $('#canvas-tabs'), crumb = $('#canvas-crumb');
    const pick = (e) => { e.stopPropagation(); this.toggleProjectMenu(e.currentTarget); };
    if (!this.project) {
      crumb.replaceChildren(h('button.cproj.empty', { title: 'Open a project folder or repository', onclick: pick }, icon('folder'), h('span', 'Select Folder Project')));
      bar.replaceChildren();
      return;
    }
    crumb.replaceChildren(
      h('button.cproj', { title: `${this.project.name}\n${this.project.cwd}\nClick to switch project`, onclick: pick },
        icon('folder'), h('span.cproj-name', this.project.name), icon('chev', 'chev')),
      h('span.crumb-sep', '/'));
    const many = this.project.canvases.length > 1;
    bar.replaceChildren(...this.project.canvases.map((c) => {
      const tab = h(`div.ctab${c.id === this.project.canvasId ? '.on' : ''}`, { role: 'tab', dataset: { id: c.id }, title: `${c.cwd || this.project.cwd}\nDouble-click to rename`,
        onclick: () => this.openCanvas(c.id), ondblclick: () => this.renameCanvas(c, tab) },
        h('span.ctab-name', c.name), h('span.ctab-n'),
        many ? h('span.ctab-x', { title: 'Close tab', onclick: (e) => { e.stopPropagation(); this.removeCanvas(c); } }, icon('close')) : null);
      return tab;
    }), h('button.ctab-add', { title: 'New tab', onclick: (e) => { e.stopPropagation(); this.toggleCanvasMenu(e.currentTarget); } }, icon('plus')));
    bar.querySelector('.ctab.on')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    this.pollStats();
  },

  setProject(p) {
    this.project = p;
    const i = this.projects.findIndex((x) => x.id === p.id);
    if (i >= 0) this.projects[i] = p; else this.projects.push(p);
  },

  async openCanvas(canvasId) {
    if (!this.project || canvasId === this.project.canvasId) return;
    const r = await window.menorah.openCanvas(this.project.id, canvasId);
    this.setProject(r.project);
    await this.canvas.load(r.project, r.canvas, r.project.canvasId);
    if (!r.canvas.nodes?.length) this.canvas.applyViewport();
    this.renderCanvasTabs();
    this.setView('canvas');
  },

  // + in the tab strip: a new tab on a folder picked by hand, on a fresh clone, or on a repository
  // already listed in the Git tab. Agents opened in that tab run in its folder.
  async toggleCanvasMenu(btn) {
    $('#project-menu').hidden = true;
    const { cwd } = this.project, home = this.info.home;
    const act = (r) => this.addCanvas({ cwd: r.path, name: r.name });
    const inside = (r) => r.path === cwd || r.path.startsWith(`${cwd}/`);
    const loading = [{ title: 'Repositories', rows: [], note: 'Loading repositories…' }];
    const menu = openPicker($('#canvas-menu'), btn, {
      label: 'New tab', placeholder: 'Open a repository in a new tab…', sections: loading,
      actions: [
        { icon: 'folder', label: 'Open Folder…', act: () => this.addCanvas({ pick: true }) },
        { icon: 'download', label: 'Clone from URL…', act: () => this.cloneRepo({ tab: true }) },
      ],
    });
    if (!menu) return;
    const repos = await window.menorah.repos().catch(() => []);
    menu.update([
      { title: 'In this project', rows: repos.filter(inside).map((r) => ({ id: r.path, icon: 'branch', name: r.name, title: r.path, act: () => act(r),
        hint: r.path === cwd ? 'project folder' : r.path.slice(cwd.length + 1).split('/').slice(0, -1).join('/') })) },
      { title: 'Other repositories', rows: repoRows(repos.filter((r) => !inside(r)), home, act) },
    ]);
  },

  async addCanvas(opts = {}) {
    let p;
    try { p = await window.menorah.addCanvas(this.project.id, opts); }
    catch (e) { return toast(errText(e)); }
    if (!p) return;
    this.setProject({ ...p, canvasId: this.project.canvasId });
    await this.openCanvas(p.canvasId);
  },

  renameCanvas(c, tab) {
    const name = tab.querySelector('.ctab-name');
    const input = h('input', { type: 'text', value: c.name, spellcheck: false });
    let done = false;
    const finish = async (save) => {
      if (done) return; done = true;
      const v = input.value.trim();
      if (save && v && v !== c.name) this.setProject(await window.menorah.renameCanvas(this.project.id, c.id, v));
      this.renderCanvasTabs();
    };
    input.addEventListener('keydown', (e) => { e.stopPropagation(); if (e.key === 'Enter') finish(true); if (e.key === 'Escape') finish(false); });
    input.addEventListener('blur', () => finish(true));
    input.addEventListener('click', (e) => e.stopPropagation());
    name.replaceWith(input);
    input.focus(); input.select();
  },

  async removeCanvas(c) {
    const live = this.stats[c.id]?.live || 0;
    const ok = await confirmBox(`Close ${c.name}?`, live
      ? `${live} running session${live > 1 ? 's' : ''} in this tab will be stopped. Claude Code and Codex keep their history — resume with claude --resume / codex resume.`
      : 'The nodes in this tab will be removed. Your folders and repositories are not touched.', 'Close tab', true);
    if (!ok) return;
    const wasOpen = c.id === this.project.canvasId;
    const p = await window.menorah.removeCanvas(this.project.id, c.id);
    if (wasOpen) {
      // Canvas đang mở vừa bị xoá: bỏ doc cũ (đừng lưu đè), nạp canvas còn lại.
      this.canvas.canvasId = null;
      const r = await window.menorah.openCanvas(this.project.id, p.canvasId);
      this.setProject(r.project);
      await this.canvas.load(r.project, r.canvas, r.project.canvasId);
    } else this.setProject(p);
    this.renderCanvasTabs();
  },

  // ─── Project ────────────────────────────────────────────────────────────
  async openProject(id) {
    if (this.project?.id === id) return true;
    const r = await window.menorah.openProject(id);
    if (r.elsewhere) { toast('This project is open in another window.'); return false; }
    this.setProject(r.project);
    document.title = `${this.project.name} · GitMenorah`;
    await this.canvas.load(this.project, r.canvas, this.project.canvasId);
    if (!r.canvas.nodes?.length) this.canvas.applyViewport();
    this.renderCanvasTabs();
    return true;
  },

  showNoProject() {
    this.project = null;
    $('#canvas-empty').hidden = true;
    $('#rail-running').hidden = true;
    this.renderCanvasTabs();
  },

  async addProject(dir) {
    const p = await window.menorah.addProject(dir);
    if (!p) return;
    if (!this.projects.some((x) => x.id === p.id)) this.projects.push(p);
    await this.openProject(p.id);
    this.setView('canvas');
  },

  async removeProject(p) {
    const ok = await confirmBox(`Remove project ${p.name}?`, 'Its canvases and every session running on them will be closed. Your folders and repositories are not touched.', 'Remove project', true);
    if (!ok) return;
    const st = await window.menorah.removeProject(p.id);
    this.projects = st.projects;
    if (this.project?.id === p.id) {
      this.project = null;
      const next = this.projects.find((x) => x.id === st.lastId);
      if (next) await this.openProject(next.id);
      else { await this.canvas.load(null, {}); this.showNoProject(); }
    }
  },

  // Switch project, or start one: from a folder picked by hand, or a repository of the Git tab that is not a project yet.
  async toggleProjectMenu(btn) {
    $('#canvas-menu').hidden = true;
    const home = this.info.home, opened = new Set(this.projects.map((p) => p.cwd));
    const projects = { title: 'Projects', rows: this.projects.map((p) => ({ id: p.id, icon: 'folder', name: p.name, hint: parentHint(p.cwd, home), title: p.cwd,
      on: p.id === this.project?.id, act: () => this.openProject(p.id), remove: () => this.removeProject(p) })) };
    const title = 'Open a repository as a project';
    const menu = openPicker($('#project-menu'), btn, {
      label: 'Switch project', placeholder: 'Search projects and repositories…', sections: [projects, { title, rows: [], note: 'Loading repositories…' }],
      actions: [{ icon: 'plus', label: 'Open Folder…', act: () => this.addProject() }],
    });
    if (!menu) return;
    const repos = await window.menorah.repos().catch(() => []);
    menu.update([projects, { title, rows: repoRows(repos.filter((r) => !opened.has(r.path)), home, (r) => this.addProject(r.path)) }]);
  },

  // Chuột phải trên nền canvas: tạo agent/terminal/ghi chú, góc trên trái node nằm ngay điểm bấm.
  // Đóng khi bấm ra ngoài, Esc, cuộn/zoom canvas hoặc chuột phải chỗ khác.
  openNodeMenu(e, at) {
    const m = $('#node-menu');
    const pos = { x: Math.round(at.x), y: Math.round(at.y) };
    const item = (mark, label, kbd, kind) => h('button.menu-item', { role: 'menuitem', onclick: () => { m.hidden = true; this.newNode(kind, undefined, pos); } },
      mark, h('span.grow', label), kbd ? h('span.menu-kbd', kbd) : null);
    const mk = (k, c) => h(`span.agent-mark.${k}`, c);
    m.replaceChildren(
      h('div.menu-hd', 'Add here'),
      item(mk('claude', 'C'), 'Claude Code', '', 'claude'),
      item(mk('codex', 'X'), 'Codex', '', 'codex'),
      item(mk('shell', '$'), 'Terminal', '⌥⌘T', 'shell'),
      h('div.menu-sep'),
      item(icon('note'), 'Note', '', 'note'));
    $('#project-menu').hidden = true; $('#canvas-menu').hidden = true;
    m.hidden = false;
    m.style.left = `${Math.max(8, Math.min(e.clientX, innerWidth - m.offsetWidth - 8))}px`;
    m.style.top = `${Math.max(8, Math.min(e.clientY, innerHeight - m.offsetHeight - 8))}px`;
    m.querySelector('.menu-item').focus();
    if (this.nodeMenuBound) return;
    this.nodeMenuBound = true;
    const close = () => { m.hidden = true; };
    m.addEventListener('keydown', (ev) => {
      const items = [...m.querySelectorAll('.menu-item')], i = items.indexOf(document.activeElement);
      if (ev.key === 'Escape') { close(); $('#stage').focus(); }
      else if (ev.key === 'ArrowDown' || ev.key === 'ArrowUp') items[(i + (ev.key === 'ArrowDown' ? 1 : items.length - 1)) % items.length].focus();
      else return;
      ev.preventDefault(); ev.stopPropagation();
    });
    $('#stage').addEventListener('wheel', close, { capture: true, passive: true });
    document.addEventListener('contextmenu', (ev) => { if (!ev.target.closest('#stage')) close(); });
    window.addEventListener('blur', close);
  },

  // ─── Node ───────────────────────────────────────────────────────────────
  // cwd: thư mục làm việc (worktree). Thuộc project khác thì chuyển sang project chứa nó.
  // at: toạ độ world đặt góc trên trái node (menu chuột phải); bỏ trống thì đặt giữa khung nhìn.
  async newNode(kind, cwd, at) {
    if (!this.project) return this.addProject();
    if (cwd) {
      const inside = (p) => cwd === p.cwd || cwd.startsWith(p.cwd + '/');
      const owner = inside(this.project) ? this.project : this.projects.filter(inside).sort((a, b) => b.cwd.length - a.cwd.length)[0];
      if (owner && owner.id !== this.project.id && !(await this.openProject(owner.id))) return;
    }
    this.setView('canvas');
    if (kind === 'note') this.canvas.add({ kind: 'note', ...at });
    else this.canvas.add({ kind: 'terminal', agent: kind, ...at, cwd: cwd || this.canvas.rootCwd(), title: cwd && cwd !== this.canvas.rootCwd() ? `${AGENTS[kind].label} · ${cwd.split(/[\\/]/).pop()}` : undefined });
  },

  // Nhảy tới một node: chuyển project, rồi canvas chứa node đó (không biết canvas thì hỏi backend).
  async goNode(projectId, nodeId, canvasId) {
    if (projectId !== this.project?.id && !(await this.openProject(projectId))) return;
    if (!canvasId) canvasId = (await window.menorah.agents()).find((a) => a.nodeId === nodeId)?.canvasId;
    if (canvasId && canvasId !== this.project.canvasId) await this.openCanvas(canvasId);
    this.setView('canvas');
    requestAnimationFrame(() => this.canvas.focusNode(nodeId));
  },

  command(cmd) {
    switch (cmd.type) {
      case 'new-node': return this.newNode(cmd.kind === 'note' ? 'note' : cmd.agent);
      case 'view': return this.setView(cmd.view);
      // ⌘T / ⇧⌘T: the New-agent composer. A shell without agent records gets a canvas node, as before.
      case 'new-agent': return Agents.available ? Agents.newAgent({ cli: cmd.cli }) : this.newNode(cmd.cli === 'codex' ? 'codex' : 'claude');
      case 'focus-agent': return typeof cmd.id === 'string' ? Agents.focus(cmd.id) : undefined;
      case 'toggle-side': return Agents.toggleSide();
      case 'toggle-chat': return Agents.toggleChat();
      case 'fit': this.setView('canvas'); return this.canvas.fit();
      case 'add-project': return this.addProject();
      case 'git-reload': if (this.gitLoaded) $('#git-frame').contentWindow.location.reload(); return;
      case 'focus-node': return this.goNode(cmd.projectId, cmd.nodeId, cmd.canvasId);
      case 'settings': return this.openSettings(cmd.tab);
      case 'clone': return this.cloneRepo({ tab: this.view === 'canvas' });
    }
  },

  // ─── Color mode ─────────────────────────────────────────────────────────
  // 'auto' (follows the system) | 'light' | 'dark', saved by the shell, which switches
  // prefers-color-scheme for every page and frame. Here it is only needed to show the choice:
  // in Settings, and in the Git toolbar, which hears it by postMessage.
  setTheme(mode) {
    this.themeChanged(mode);
    window.menorah.setTheme(mode);
  },
  themeChanged(mode) {
    if (!['auto', 'light', 'dark'].includes(mode)) return;
    this.info.theme = mode;
    this.postGit({ type: 'menorah:theme', mode });
    for (const r of document.querySelectorAll('input[name=theme]')) r.checked = r.value === mode;
  },
  appearancePane(body, close) {
    const opt = (mode, label, note) => h('label.theme-opt',
      h('input', { type: 'radio', name: 'theme', value: mode, checked: (this.info.theme || 'auto') === mode, onchange: () => this.setTheme(mode) }),
      h('span', h('b', label), h('span.sub', note)));
    body.append(
      h('div.theme-opts', { role: 'radiogroup', 'aria-label': 'Color theme' },
        opt('auto', 'System', 'Follows the setting of your computer, and changes with it.'),
        opt('light', 'Light', 'Always light.'),
        opt('dark', 'Dark', 'Always dark.')),
      h('p.help', 'Applies to every window at once, Git, Review and the code editor included. Agent terminals are dark in both.'),
      h('div.actions', h('button.primary', { onclick: () => close(true) }, 'Done')));
  },

  // ─── Settings: Accounts · Appearance · Terminal limits · Remote access · AI providers ─
  // One dialog with a tab per section. A pane renders into `body` and returns its cleanup.
  async openSettings(tab = 'accounts') {
    if (!$('#modal').hidden) return;
    let cleanup = null;
    await modal((d, close) => {
      d.classList.add('settings');
      const panes = {
        accounts: ['Accounts', (b) => this.accountsPane(b, close)],
        appearance: ['Appearance', (b) => this.appearancePane(b, close)],
        limits: ['Terminal limits', (b) => this.limitsPane(b, close)],
        remote: ['Remote access', (b) => this.remotePane(b, close)],
        ai: ['AI providers', (b) => this.aiPane(b, close)],
      };
      const tabs = h('div.set-tabs', { role: 'tablist' });
      const body = h('div.set-body');
      const show = async (k) => {
        cleanup?.(); cleanup = null;
        for (const b of tabs.children) b.classList.toggle('on', b.dataset.k === k);
        body.replaceChildren();
        cleanup = await panes[k][1](body);
      };
      tabs.append(...Object.entries(panes).map(([k, [label]]) => h('button', { role: 'tab', dataset: { k }, onclick: () => show(k) }, label)));
      d.append(h('h3', 'Settings'), tabs, body);
      show(panes[tab] ? tab : 'accounts');
    });
    cleanup?.();
  },

  // Git cloud accounts, like Sourcetree's: a personal access token per account. The Git server
  // checks it with the provider and hands it to git's credential helper (Keychain…), so fetch,
  // push and clone use it — here and in every terminal. GitMenorah keeps no copy.
  async accountsPane(body, close) {
    const SVC = {
      github: { label: 'GitHub', host: 'github.com', mark: 'GH',
        token: (host) => `https://${host}/settings/tokens/new?description=GitMenorah&scopes=repo,read:org,workflow`,
        help: 'A classic token with the repo and read:org scopes (add workflow to push GitHub Actions files), or a fine-grained token with Contents read and write.' },
      gitlab: { label: 'GitLab', host: 'gitlab.com', mark: 'GL',
        token: (host) => `https://${host}/-/user_settings/personal_access_tokens?name=GitMenorah&scopes=read_api,read_repository,write_repository`,
        help: 'A personal access token with the read_api, read_repository and write_repository scopes.' },
      bitbucket: { label: 'Bitbucket', host: 'bitbucket.org', mark: 'BB',
        token: () => 'https://id.atlassian.com/manage-profile/security/api-tokens',
        help: 'An Atlassian API token with scopes for Bitbucket: read:user, read:workspace, read:repository and write:repository.' },
      other: { label: 'Other host', host: '', mark: '··', help: 'The username and password or token that host expects for git over HTTPS.' },
    };
    let st;
    const load = async () => { st = await window.menorah.accounts(); };
    const err = h('div.err');
    const fail = (e) => { err.textContent = errText(e); };
    const done = h('div.actions', h('button.primary', { onclick: () => close(true) }, 'Done'));

    const list = () => {
      const helperBox = st.helper
        ? h('p.help', `Tokens are stored by git's credential helper (${st.helper}), the same place git reads them from. GitMenorah also uses the account for SSH remotes (git@host:…); in a terminal those still use your SSH key.`)
        : h('div.notice', h('b', 'Git has no credential helper'),
          h('span', 'Without one git cannot remember a token, so signing in would not last.'),
          st.suggestHelper ? h('button', { onclick: async () => {
            try { st = await window.menorah.accountsOp({ op: 'use-helper' }); list(); } catch (e) { fail(e); }
          } }, st.suggestHelper === 'osxkeychain' ? 'Use the macOS Keychain' : 'Use Git Credential Manager')
            : h('span.mono', 'git config --global credential.helper <helper>'));
      const row = (a) => {
        let armed = false;
        const rm = h('button', { onclick: async () => {
          if (!armed) { armed = true; rm.textContent = 'Sign out?'; rm.classList.add('danger'); return; }
          try { st = await window.menorah.accountsOp({ op: 'remove', id: a.id }); toast(`Signed out of ${a.label} (${a.username}).`); list(); } catch (e) { fail(e); }
        } }, 'Sign out');
        return h('div.acct', h(`span.acct-mark.${a.service}`, SVC[a.service]?.mark || '··'),
          h('div.grow', h('b', a.name || a.username), h('span.sub', `${a.name ? `${a.username} · ` : ''}${a.host} · used for every ${a.host} repository`)), rm);
      };
      body.replaceChildren(
        h('p', 'Sign in to GitHub, GitLab or Bitbucket to clone, fetch and push over HTTPS without typing passwords, and to pick repositories when cloning.'),
        helperBox,
        st.accounts.length ? h('div.acct-list', ...st.accounts.map(row)) : h('div.acct-empty', 'No accounts yet.'),
        h('button', { onclick: form, disabled: !st.helper }, icon('plus'), ' Add account…'),
        err, done);
    };

    const form = () => {
      err.textContent = '';
      const service = h('select', ...Object.entries(SVC).map(([k, s]) => h('option', { value: k }, s.label)));
      const host = h('input', { type: 'text', spellcheck: false, placeholder: 'git.example.com', dataset: { novn: '' } });
      const email = h('input', { type: 'text', spellcheck: false, placeholder: 'you@example.com', dataset: { novn: '' } });
      const user = h('input', { type: 'text', spellcheck: false });
      const token = h('input', { type: 'password', spellcheck: false, autocomplete: 'off' });
      const proto = h('select', h('option', { value: 'https' }, 'HTTPS'), h('option', { value: 'ssh' }, 'SSH'));
      const link = h('a', { target: '_blank' });
      const help = h('div.help');
      const f = (label, input, note) => h('label.field', h('span', label), input, note || null);
      const hostF = f('Host', host, h('div.help', 'For GitHub Enterprise or a self-hosted GitLab, enter its address.'));
      const emailF = f('Atlassian account email', email);
      const userF = f('Username', user);
      const tokenF = f('Token', token, h('div', help, link));
      const sync = () => {
        const s = SVC[service.value];
        if (!host.dataset.edited) host.value = s.host;
        hostF.hidden = service.value === 'bitbucket';
        emailF.hidden = service.value !== 'bitbucket';
        userF.hidden = service.value !== 'other';
        tokenF.querySelector('span').textContent = service.value === 'other' ? 'Password or token' : 'Personal access token';
        help.textContent = s.help;
        const h_ = host.value.trim() || s.host;
        link.hidden = !s.token || !h_;
        if (s.token) { link.href = s.token(h_); link.textContent = `Create a token on ${service.value === 'bitbucket' ? 'Atlassian' : h_} ↗`; }
      };
      host.addEventListener('input', () => { host.dataset.edited = '1'; sync(); });
      service.addEventListener('change', () => { delete host.dataset.edited; sync(); });
      const save = h('button.primary', { onclick: async () => {
        err.textContent = '';
        save.disabled = true; save.textContent = 'Checking…';
        try {
          st = await window.menorah.accountsOp({ op: 'add', service: service.value, host: host.value, email: email.value, username: user.value, token: token.value, protocol: proto.value });
          toast(`Signed in to ${st.added.label} as ${st.added.username}.`);
          list();
        } catch (e) { fail(e); save.disabled = false; save.textContent = 'Sign in'; }
      } }, 'Sign in');
      body.replaceChildren(
        h('p', 'The token is checked with the provider, then stored by git\'s credential helper.'),
        f('Service', service), hostF, emailF, userF, tokenF, f('Clone URL', proto, h('div.help', 'The address written to the repository. In GitMenorah, fetch, pull and push use this account either way; your SSH key is only tried when the account has no access.')),
        err,
        h('div.actions', h('button', { onclick: list }, 'Back'), save));
      body.onkeydown = (e) => { if (e.key === 'Enter' && e.target.tagName === 'INPUT') { e.preventDefault(); save.click(); } };
      sync();
      service.focus();
    };

    try { await load(); list(); } catch (e) { body.replaceChildren(h('p.err', errText(e)), done); }
    return () => { body.onkeydown = null; };
  },

  // CPU / RAM caps for every terminal. Saved in userData/settings.json (key `limits`); the
  // backend measures every second and throttles or stops child processes.
  async limitsPane(body, close) {
    let st = await window.menorah.limits();
    const num = (n, d = 1) => n.toLocaleString('en-US', { maximumFractionDigits: d });
    const field = (label, value, max, help) => {
      // Text, not type=number: Chrome's number box drops a value typed as "2,5".
      const input = h('input', { type: 'text', inputmode: 'decimal', placeholder: 'No limit', value: value ? num(value) : '', disabled: !st.supported });
      return [input, h('label.field', h('span', label), input, h('div.help', help))];
    };
    const totalGb = st.totalMb / 1024;
    const [cpuIn, cpuField] = field('Max CPU (cores)', st.limits.cpu, st.cores, `This machine has ${st.cores} cores. Leave empty for no limit.`);
    const [ramIn, ramField] = field('Max RAM (GB)', st.limits.ramMb ? +(st.limits.ramMb / 1024).toFixed(1) : 0, Math.floor(totalGb), `This machine has ${num(totalGb, 0)} GB. Leave empty for no limit.`);
    const now = h('div.limit-now');
    const err = h('div.err');
    const paint = () => {
      const u = st.usage;
      now.textContent = u.at
        ? `Terminals are using ${num(u.cpu)} cores · ${num(u.ramMb / 1024)} GB · ${u.procs} processes${u.duty < 1 ? ` · throttled, child processes run ${Math.round(u.duty * 100)}% of the time` : ''}`
        : 'Measuring usage…';
    };
    paint();
    const poll = setInterval(async () => { try { st = { ...st, usage: (await window.menorah.limits()).usage }; paint(); } catch {} }, 1500);
    const read = (input, max, what) => {
      const raw = input.value.trim();
      if (!raw) return 0;
      const v = /^\d+([.,]\d+)?$/.test(raw) ? Number(raw.replace(',', '.')) : NaN;
      if (!(v >= 0.5 && v <= max)) throw new Error(`${what} must be between 0.5 and ${num(max)}, or empty.`);
      return v;
    };
    const save = async () => {
      try {
        const cpu = read(cpuIn, st.cores, 'CPU');
        const ram = read(ramIn, Math.floor(totalGb), 'RAM');
        await window.menorah.setLimits({ cpu, ramMb: Math.round(ram * 1024) });
        close(true);
        toast(cpu || ram ? 'Terminal limits saved.' : 'Terminal limits removed.');
      } catch (e) { err.textContent = e.message; }
    };
    body.replaceChildren(
      h('p', 'Shared by every terminal: agents on the canvas and the Terminal tray of the Git tab. Over the CPU limit, child processes (builds, tests…) are throttled. Over the RAM limit, the largest child process is stopped. Shells and agents themselves are never throttled or stopped.'),
      ...(st.supported ? [] : [h('p.err', 'Windows cannot throttle or stop processes yet — usage is shown only.')]),
      cpuField, ramField, now, err,
      h('div.actions',
        h('button', { onclick: () => close(false) }, 'Cancel'),
        h('button.primary', { disabled: !st.supported, onclick: save }, 'Save')),
    );
    body.onkeydown = (e) => { if (e.key === 'Enter' && st.supported) { e.preventDefault(); save(); } };
    cpuIn.focus();
    return () => { clearInterval(poll); body.onkeydown = null; };
  },

  // AI providers live in AI Hub › Providers, next to the Inference Router that uses them. Older
  // versions kept them behind the rail's Settings button, so this tab points the way.
  aiPane(body, close) {
    body.replaceChildren(
      h('p', 'AI providers (OpenRouter, OpenAI, Gemini, DeepSeek or your own server) are set up in AI Hub › Providers, next to the Inference Router that uses them.'),
      h('div.actions',
        h('button', { onclick: () => close(false) }, 'Close'),
        h('button.primary', { onclick: () => { close(false); AIHub.section = 'providers'; this.setView('hub'); } }, 'Open AI Hub › Providers')));
  },

  // A phone or another computer on the same network opens a web page served by the backend
  // (workspace/remote.cjs): the agent list, each agent's Chat and terminal, typing into them.
  // Off by default and off again at every launch. The QR code carries the link with a secret
  // key; New link replaces the key, which disconnects every device using the old one.
  async remotePane(body, close) {
    let st = await window.menorah.remote();
    let shown = '', listed = '', devices = [];
    const card = h('div.acct-list');
    const rest = h('div');
    const apply = async (x) => {
      try { st = await window.menorah.remoteSet(x); } catch (e) { toast(errText(e)); }
      shown = '';
      paint();
    };
    const renew = async () => {
      try { st = await window.menorah.remoteRotate(); toast('New link ready. Devices using the old one were disconnected.'); } catch (e) { toast(errText(e)); }
      paint();
    };
    const link = () => {
      const pick = st.addresses.length > 1 && h('label.field', h('span', 'Network'),
        h('select', { onchange: (e) => apply({ address: e.target.value }) },
          st.addresses.map((a) => h('option', { value: a.address, selected: a.address === st.address }, `${a.address} (${a.name})`))));
      return h('div.acct',
        h('img', { src: st.qr, width: 148, height: 148, alt: 'QR code of the link' }),
        h('div.grow',
          h('b', "Scan with your phone's camera"),
          h('div.help', "It opens your agents in the phone's browser. For another computer, use Copy link."),
          h('div.help.mono', st.url.replace(/#.*$/, '')),
          pick));
    };
    const paint = () => {
      const live = st.on && !!st.url;
      const sig = JSON.stringify([st.on, st.url, st.error, st.addresses]);
      if (sig !== shown) {
        shown = sig;
        listed = '';
        devices = [];
        card.replaceChildren(...[
          h('div.acct',
            h('div.grow', h('b', 'Remote access'), h('span.sub', st.on ? `On, port ${st.port} · turns off when GitMenorah quits` : 'Off')),
            h(`button${st.on ? '' : '.primary'}`, { onclick: (e) => { e.currentTarget.disabled = true; apply({ on: !st.on }); } }, st.on ? 'Turn off' : 'Turn on')),
          live && link(),
        ].filter(Boolean));
        rest.replaceChildren(...[
          st.on && !st.url && h('div.err', "This computer isn't on a local network. Connect it to Wi-Fi or Ethernet."),
          st.error && h('div.err', st.error),
          h('div.help', st.on
            ? "Anyone with the link can read your agents and type into them, so keep it to your own devices. The connection isn't encrypted (plain HTTP): use it on networks you trust, not public Wi-Fi."
            : 'The phone or computer must be on the same Wi-Fi or office network as this one. Nothing to install: it works in the web browser.'),
          h('div.actions',
            live ? [h('button', { onclick: renew }, 'New link'), h('button', { onclick: () => copyText(st.url, 'Link') }, 'Copy link')] : null,
            h('button.primary', { onclick: () => close(true) }, 'Done')),
        ].filter(Boolean));
      }
      // Devices change every few seconds: swap only their rows, so an open Network menu stays open.
      const now = live ? st.clients.map((c) => [c.ua || 'Device', `${c.ip} · connected ${timeAgo(c.since)}`]) : [];
      const sig2 = JSON.stringify([live, now]);
      if (sig2 === listed) return;
      listed = sig2;
      for (const r of devices) r.remove();
      devices = !live ? [] : now.length
        ? now.map(([ua, sub]) => h('div.acct', h('div.grow', h('span', ua), h('span.sub', sub))))
        : [h('div.acct', h('div.grow', h('span.sub', 'No devices connected yet.')))];
      card.append(...devices);
    };
    body.replaceChildren(
      h('p', 'Use your agents from a phone or another computer on the same network: read the Chat, watch the terminal and type into it.'),
      card, rest);
    paint();
    const poll = setInterval(async () => { try { st = await window.menorah.remote(); paint(); } catch {} }, 2000);
    return () => clearInterval(poll);
  },

  // ─── Clone from URL ─────────────────────────────────────────────────────
  // Paste a URL or pick a repository from a signed-in account. The Git server runs `git clone`
  // in the background and adds the result to the Git tab; `tab` also opens a canvas tab on it.
  async cloneRepo({ tab = false } = {}) {
    if (!$('#modal').hidden) return;
    let st;
    try { st = await window.menorah.accounts(); } catch (e) { return toast(errText(e)); }
    const nameOf = (u) => (u.replace(/[?#].*$/, '').replace(/\/+$/, '').split(/[/:]/).pop() || '').replace(/\.git$/i, '');
    const hostOf = (u) => (u.match(/^[a-z+]+:\/\/(?:[^@/]*@)?([^/:]+)/i) || u.match(/^[^@/\s]+@([^:/\s]+):/) || [])[1]?.toLowerCase() || '';
    const job = await modal((d, close) => {
      d.classList.add('clone');
      const url = h('input', { type: 'text', spellcheck: false, placeholder: 'https://github.com/owner/repo.git  or  git@github.com:owner/repo.git', dataset: { novn: '' } });
      const parent = h('input', { type: 'text', spellcheck: false, dataset: { novn: '' }, value: (st.cloneDir || this.project?.cwd || this.info.home).replace(this.info.home, '~') });
      const name = h('input', { type: 'text', spellcheck: false, placeholder: 'repo' });
      const as = h('select');
      const asF = h('label.field', h('span', 'Sign in as'), as);
      const cmd = h('div.cmd.mono');
      const err = h('div.err');
      const go = h('button.primary', 'Clone');

      // Repositories of the signed-in accounts: pick one to fill the URL.
      const acctSel = h('select', ...st.accounts.filter((a) => a.service !== 'other').map((a) => h('option', { value: a.id }, `${a.label} · ${a.username}`)));
      const q = h('input', { type: 'text', spellcheck: false, placeholder: 'Filter…' });
      const repoList = h('div.repo-list');
      let repos = [];
      const paintRepos = () => {
        const s = q.value.trim().toLowerCase();
        const hits = repos.filter((r) => !s || r.name.toLowerCase().includes(s)).slice(0, 200);
        repoList.replaceChildren(...(hits.length ? hits.map((r) => h('button.repo', { title: r.description || r.name, onclick: (e) => {
          const a = st.accounts.find((x) => x.id === acctSel.value);
          url.value = (a?.protocol === 'ssh' && r.ssh) || r.https;
          name.dataset.edited = ''; sync(); as.value = a?.protocol === 'ssh' ? '' : a?.id || '';
          for (const b of repoList.children) b.classList.toggle('on', b === e.currentTarget);
        } }, h('span.grow', r.name), r.private ? h('span.tag', 'private') : null)) : [h('div.muted', repos.length ? 'No match.' : 'No repositories.')]));
      };
      const loadRepos = async () => {
        repoList.replaceChildren(h('div.muted', 'Loading…'));
        try { repos = (await window.menorah.accountsOp({ op: 'repos', id: acctSel.value })).repos; paintRepos(); }
        catch (e) { repoList.replaceChildren(h('div.err', errText(e))); }
      };
      acctSel.addEventListener('change', loadRepos);
      q.addEventListener('input', paintRepos);
      q.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); repoList.querySelector('button.repo')?.click(); } });
      const browse = acctSel.options.length ? h('div.browse', h('div.browse-head', acctSel, q), repoList) : null;

      const target = () => `${parent.value.trim().replace(/^~(?=\/|$)/, this.info.home).replace(/\/+$/, '')}/${name.value.trim()}`;
      const sync = () => {
        const u = url.value.trim();
        if (!name.dataset.edited) name.value = nameOf(u);
        // An account on the URL's host signs the clone in (HTTPS only; for an SSH URL the server picks the account).
        const host = hostOf(u);
        const mine = /^https:/i.test(u) ? st.accounts.filter((a) => a.host === host) : [];
        const keep = as.value;
        as.replaceChildren(...mine.map((a) => h('option', { value: a.id }, `${a.username} (${a.label})`)), h('option', { value: '' }, 'No account — use git\'s own credentials'));
        as.value = mine.some((a) => a.id === keep) ? keep : mine[0]?.id || '';
        asF.hidden = !mine.length;
        cmd.textContent = u ? `git clone ${u} ${target().replace(this.info.home, '~')}` : '';
        cmd.hidden = !u;
      };
      url.addEventListener('input', sync);
      name.addEventListener('input', () => { name.dataset.edited = name.value ? '1' : ''; sync(); });
      parent.addEventListener('input', sync);
      const pick = h('button', { onclick: async () => {
        const p = await window.menorah.pickDir({ title: 'Clone into this folder', from: parent.value.replace(/^~(?=\/|$)/, this.info.home) });
        if (p) { parent.value = p.replace(this.info.home, '~'); sync(); }
      } }, 'Choose…');

      const start = async () => {
        err.textContent = '';
        go.disabled = true; go.textContent = 'Starting…';
        try { close(await window.menorah.clone({ url: url.value, parent: parent.value, name: name.value, account: asF.hidden ? '' : as.value })); }
        catch (e) { err.textContent = errText(e); go.disabled = false; go.textContent = 'Clone'; }
      };
      go.addEventListener('click', start);
      d.append(
        h('h3', 'Clone repository'),
        h('label.field', h('span', 'Repository URL'), url),
        browse ? h('div.field', h('span', 'Or pick from your accounts')) : h('p.help', 'Sign in under Settings → Accounts to pick from your GitHub, GitLab or Bitbucket repositories.'),
        browse,
        asF,
        h('div.row2', h('label.field.grow', h('span', 'Clone into'), h('div.row', parent, pick)), h('label.field', h('span', 'Folder name'), name)),
        cmd, err,
        h('div.actions', h('button', { onclick: () => close(null) }, 'Cancel'), go));
      d.addEventListener('keydown', (e) => { if (e.key === 'Enter' && e.target.tagName === 'INPUT' && e.target !== q) { e.preventDefault(); start(); } });
      sync();
      if (browse) loadRepos();
      url.focus();
    });
    if (!job) return;
    toast(`Cloning into ${job.dir.replace(this.info.home, '~')}…`, 4000);
    const label = job.dir.split(/[\\/]/).pop();
    for (;;) {
      await new Promise((r) => setTimeout(r, 700));
      let s;
      try { s = await window.menorah.cloneStatus(job.id); } catch (e) { return toast(`Clone of ${label}: ${errText(e)}`, 8000); }
      if (!s.done) continue;
      if (!s.ok) return this.cloneFailed(label, s.error, job.cmd);
      toast(`Cloned ${label}.`);
      this.postGit({ type: 'menorah:repos-changed', dir: s.dir });
      if (!this.project) return this.addProject(s.dir);
      if (tab) return this.addCanvas({ cwd: s.dir, name: label });
      return;
    }
  },

  cloneFailed(label, error, cmd) {
    if (!$('#modal').hidden) return toast(`Clone of ${label} failed: ${error}`, 10000);
    modal((d, close) => d.append(h('h3', `Could not clone ${label}`), h('div.cmd.mono', cmd), h('pre.cmd-out', error),
      h('div.actions', h('button.primary', { onclick: () => close(true) }, 'OK'))));
  },

  // ─── iframe Git ─────────────────────────────────────────────────────────
  // git.html chạy ở server git (http://127.0.0.1:<cổng>), không có window.menorah. Nó báo
  // 'menorah:ready' khi nạp xong; app gửi danh sách agent định kỳ, nó gửi lại yêu cầu mở node
  // hoặc mở agent mới ở một worktree. Chỉ nhận tin từ đúng iframe đó và đúng origin.
  bindGitFrame() {
    const frame = $('#git-frame');
    window.addEventListener('message', (e) => {
      if (e.source !== frame.contentWindow || e.origin !== this.info.gitOrigin) return;
      const m = e.data || {};
      if (m.type === 'menorah:ready') {
        this.gitReady = true;
        frame.classList.remove('full');
        this.postGit({ type: 'menorah:theme', mode: this.info.theme || 'auto' });
        AgentDock.mode(false);   // trang vừa tải lại: chờ nó báo chế độ
        this.postGit({ type: 'menorah:vnkey', ...vnInput.config(), term: vnInput.config('term') });
        if (this.wantAgentsTab) this.postGit({ type: 'menorah:side', tab: 'agents' });
        AgentDock.post();
        this.pushAgents();
        if (this.pendingDiff) { this.postGit(this.pendingDiff); this.pendingDiff = null; }
      } else if (m.type === 'menorah:full') {
        frame.classList.toggle('full', m.on === true);
      } else if (m.type === 'menorah:open-node' && typeof m.nodeId === 'string') {
        this.goNode(String(m.projectId), m.nodeId, m.canvasId);
      } else if (m.type === 'menorah:chat-agent' && typeof m.nodeId === 'string') {
        AgentDock.open(m.nodeId);
      } else if (m.type === 'menorah:chat-prefill' && typeof m.text === 'string') {
        AgentDock.prefill(typeof m.nodeId === 'string' ? m.nodeId : null, m.text.slice(0, 20000));
      } else if (m.type === 'menorah:timeline-req' && Array.isArray(m.nodes)) {
        const nodes = m.nodes.filter((x) => typeof x === 'string').slice(0, 50);
        Timeline.collect(nodes).then((turns) => this.postGit({ type: 'menorah:timeline', id: m.id, turns }));
      } else if (m.type === 'menorah:mode') {
        AgentDock.mode(m.ide === true, Array.isArray(m.roots) ? m.roots.filter((x) => typeof x === 'string').slice(0, 200) : null);
      } else if (m.type === 'menorah:new-agent' && ['claude', 'codex', 'shell'].includes(m.agent) && typeof m.cwd === 'string' && /^(\/|[A-Za-z]:[\\/])/.test(m.cwd)) {
        this.newNode(m.agent, m.cwd);
      } else if (m.type === 'menorah:reveal' && typeof m.path === 'string' && /^(\/|[A-Za-z]:[\\/])/.test(m.path)) {
        window.menorah.reveal(m.path);
      } else if (m.type === 'menorah:open-link') {
        openTermLink(m.text, typeof m.cwd === 'string' ? m.cwd : '');
      } else if (m.type === 'menorah:clone') {
        this.cloneRepo({});
      } else if (m.type === 'menorah:bar-h' && Number.isFinite(m.h) && m.h >= 30 && m.h <= 120) {
        $('#git-dock').style.setProperty('--dock-head-h', `${m.h}px`);
      } else if (m.type === 'menorah:side-tab') {
        this.wantAgentsTab = m.tab === 'agents';
      } else if (m.type === 'menorah:win-drag' && ['start', 'move', 'end'].includes(m.phase)) {
        window.menorah.winDrag(m.phase);
      } else if (m.type === 'menorah:win-zoom') {
        window.menorah.winZoom();
      } else if (m.type === 'menorah:theme' && ['auto', 'light', 'dark'].includes(m.mode)) {
        this.setTheme(m.mode);
      } else if (m.type === 'menorah:vnkey-toggle') {
        vnInput.toggle();
      } else if (m.type === 'menorah:vnkey-foreign') {
        vnInput.foreignSeen();
      } else if (m.type === 'menorah:vnkey-term-focus') {
        vnInput.termFocus('git', !!m.on);
      } else if (typeof m.type === 'string' && m.type.startsWith('menorah:term-')) {
        this.gitTerm(m);
      }
    });
    // Khay Terminal của tab Git: PTY vẫn ở tiến trình chính như node canvas, chỉ khác id
    // (gk-term:…) — iframe vẽ xterm, app chuyển chữ hai chiều. Canvas bỏ qua id lạ.
    window.menorah.onPtyData(({ nodeId, data }) => { if (GIT_TERM_ID.test(nodeId)) this.postGit({ type: 'menorah:term-data', id: nodeId, data }); });
    window.menorah.onPtyExit(({ nodeId, code }) => { if (GIT_TERM_ID.test(nodeId)) this.postGit({ type: 'menorah:term-exit', id: nodeId, code }); });
  },

  // Chỉ nhận id gk-term:… — iframe không ghi được vào phiên agent trên canvas.
  async gitTerm(m) {
    // Nạp lại trang: chỉ hỏi shell nào còn sống để nối lại, không mở shell mới.
    if (m.type === 'menorah:term-alive') {
      const ids = (Array.isArray(m.ids) ? m.ids : []).filter((id) => typeof id === 'string' && GIT_TERM_ID.test(id)).slice(0, 50);
      const st = ids.length ? await window.menorah.ptyState(ids) : {};
      return this.postGit({ type: 'menorah:term-alive', alive: ids.filter((id) => st[id] && st[id] !== 'stopped') });
    }
    if (!GIT_TERM_ID.test(m.id)) return;
    // cwd rỗng (đang ở màn Projects, chưa chọn repo) thì mở ở thư mục project.
    const cwd = m.cwd || this.project?.cwd;
    if (m.type === 'menorah:term-start' && typeof cwd === 'string' && /^(\/|[A-Za-z]:[\\/])/.test(cwd)) {
      try {
        const r = await window.menorah.ptyStart({ nodeId: m.id, agent: 'shell', cwd, cols: m.cols, rows: m.rows });
        this.postGit({ type: 'menorah:term-started', id: m.id, cwd, buffer: r.buffer });
      } catch (e) { this.postGit({ type: 'menorah:term-started', id: m.id, error: e.message }); }
    } else if (m.type === 'menorah:term-write' && typeof m.data === 'string') window.menorah.ptyWrite(m.id, m.data);
    else if (m.type === 'menorah:term-resize') window.menorah.ptyResize(m.id, m.cols | 0, m.rows | 0);
    else if (m.type === 'menorah:term-kill') window.menorah.ptyKill(m.id);
  },

  postGit(msg) {
    if (this.gitReady) $('#git-frame').contentWindow.postMessage(msg, this.info.gitOrigin);
  },

  // Point the Git view at one repository and worktree (the Agents view's Files tab).
  openGit(repo, wt) {
    if (!repo || !this.info?.gitOrigin) return;
    this.gitReady = false;
    $('#git-frame').classList.remove('full');
    $('#git-frame').src = `${this.info.gitOrigin}/git.html?git=${encodeURIComponent(repo)}${wt ? `&wt=${encodeURIComponent(wt)}` : ''}`;
    this.gitLoaded = true;
    this.setView('git');
  },

  // Mở diff WIP của một tệp (đường dẫn tuyệt đối) ở chế độ IDE của tab Project — từ khung tệp đã
  // sửa của Chat; nodeId: agent đã sửa nó, mở luôn ở khung Chat cạnh đó. path = null: tab Review
  // ở session của agent nodeId (mọi tệp nó đã sửa, kể cả ở repo nối bằng symlink) — không có nodeId
  // thì mọi thay đổi của worktree chứa cwd. follow: khung Chat của IDE tự gửi khi agent vừa sửa tệp — không đổi màn hình.
  reviewFile(path, { follow = false, nodeId = null, cwd = '' } = {}) {
    const msg = path ? { type: 'menorah:open-diff', path, follow, nodeId, cwd } : { type: 'menorah:open-review', cwd, nodeId };
    if (follow) return this.postGit(msg);
    // From the Chat column of the Agents view: the agent's own Review tab, at that file.
    if (this.view === 'agents' && nodeId && Agents.get(nodeId)) return Agents.reveal(nodeId, path);
    this.setView('git');
    if (nodeId && AgentDock.a?.nodeId !== nodeId) AgentDock.open(nodeId, { focus: false });
    if (this.gitReady) this.postGit(msg); else this.pendingDiff = msg;
  },

  async pushAgents() {
    if (!this.gitReady || this.view !== 'git' || document.hidden) return;
    let agents;
    try { agents = await window.menorah.agents(); } catch { return; }
    this.postGit({ type: 'menorah:agents', agents, project: this.project?.id || null });
    AgentDock.update(agents);
  },

  // ─── Ảnh vừa chụp ───────────────────────────────────────────────────────
  bindShots() {
    const pop = $('#shots');
    $('#shots-btn').addEventListener('click', async (e) => {
      e.stopPropagation();
      if (!pop.hidden) { pop.hidden = true; return; }
      const list = $('#shots-list');
      list.replaceChildren(h('p.muted', 'Searching…'));
      pop.hidden = false;
      const shots = await window.menorah.shots();
      if (!shots.length) { list.replaceChildren(h('p.muted', 'No screenshots in the last 3 days.')); return; }
      list.replaceChildren(...shots.map((s) => {
        const img = h('img', { alt: s.name, draggable: true });
        window.menorah.thumb(s.path).then((u) => { if (u) img.src = u; });
        const card = h('div.shot', { title: `${s.name}\nDrag into a terminal, or click to place it on the canvas`, draggable: true }, img, h('span', timeAgo(s.mtime)));
        card.addEventListener('dragstart', (ev) => { ev.dataTransfer.setData('application/x-menorah-path', s.path); ev.dataTransfer.effectAllowed = 'copy'; setTimeout(() => { pop.hidden = true; }, 0); });
        card.addEventListener('click', () => { pop.hidden = true; this.canvas.add({ kind: 'image', path: s.path, title: s.name }); });
        return card;
      }));
    });
    document.addEventListener('pointerdown', (e) => { if (!pop.hidden && !e.target.closest('#shots, #shots-btn')) pop.hidden = true; });
  },
};

app.init().catch((e) => { console.error(e); toast(`Startup failed: ${e.message}`, 10000); });
