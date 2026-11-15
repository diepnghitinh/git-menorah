// AI Hub: Inference Router, nhà cung cấp AI và báo cáo Luồng đi, chia theo menu trái (HUB_NAV). Trạng
// thái nằm ở tiến trình chính (workspace/ai-hub.cjs); trang này chỉ vẽ và gửi thay đổi. Khóa API đi
// một chiều: gõ vào → main mã hóa bằng Keychain, trang chỉ thấy "đã lưu …abcd".
'use strict';

const HUB_TASK_LABEL = {
  main: 'Main loop', advisor: 'Advisor (advise mode)', small: 'Side request', explore: 'Explore (read many files)', safety: 'Safety check',
  judge: 'Router judging', unmatched: 'No task matched', unclassified: 'Unclassified', subagent: 'Subagent',
};
const HUB_ROUTER_LABEL = { tasks: 'Task table', se: 'Software Engineering', ai: 'AI Engineer', direct: 'No router', agents: 'Sub agents' };
const NOT_RECORDED = 'Route not recorded';
const OUTSIDE = 'outside';   // project của lượt từ Claude Code ngoài app (qua ~/.claude/settings.json)
const HUB_NO_ROUTER = 'none';   // project chọn "không router": chuyển sang cấu hình sub agent
const fmtInt = (n) => Math.round(n || 0).toLocaleString('en-US');
const fmtPct = (x) => `${(x * 100).toLocaleString('en-US', { maximumFractionDigits: 1 })}%`;
const fmtUsd = (x) => `$${(x || 0).toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: x && x < 1 ? 4 : 2 })}`;
const fmtTok = (n) => (n >= 1e6 ? `${(n / 1e6).toLocaleString('en-US', { maximumFractionDigits: 1 })}M` : n >= 1e4 ? `${(n / 1e3).toLocaleString('en-US', { maximumFractionDigits: 0 })}K` : fmtInt(n));

// Menu trái: Overview, rồi các mục theo hành trình — dựng (Set up), xem số liệu (Usage), tinh chỉnh (Advanced).
const HUB_NAV = [
  [null, [['overview', 'Overview', 'grid']]],
  ['Set up', [['projects', 'Projects', 'folder'], ['agents', 'Sub agents', 'user'], ['routers', 'Routers', 'route'], ['providers', 'Providers', 'cloud']]],
  ['Usage', [['stats', 'Statistics', 'chart'], ['monitor', 'Monitor', 'pulse']]],
  ['Advanced', [['behavior', 'Main loop & safety', 'sliders'], ['proxy', 'Proxy & hooks', 'plug']]],
];
const HUB_SECTIONS = new Set(HUB_NAV.flatMap(([, items]) => items.map(([id]) => id)));
const HUB_MAIN_LABEL = { off: 'Claude Code\'s model', judge: 'Judge each message', advise: 'Advise' };

const AIHub = {
  st: null,
  metric: 'n',
  section: 'overview',  // mục đang mở ở menu trái (HUB_NAV)
  routerOpen: null,     // router đang mở trang chi tiết trong mục Routers (null = danh sách)
  mon: { timer: 0, data: null, open: new Set(), sort: 'cpu' },   // Monitor: lần đo gần nhất, dòng đang mở, cột sắp xếp
  agentsProject: null,  // project đang xem ở mục Sub agents ('outside' = Claude Code ngoài app)
  days: 7,
  project: '',          // lọc Luồng đi: '' = mọi project, '-' = lượt chưa ghi project, 'outside' = Claude Code ngoài app
  report: null,
  reportSeq: 0,         // lần tải báo cáo mới nhất: bấm lọc liên tục thì kết quả cũ về sau bị bỏ
  glance: null,         // số liệu 7 ngày cho Overview; ever = usage.db đã từng có lượt nào
  scroll: {},           // vị trí cuộn theo trang (overview / routers:se / stats…): view bị ẩn (display:none) thì mất scrollTop
  trial: { router: null, text: '', out: '' },   // ô "Try the judge" giữ nguyên qua các lần vẽ lại

  async show() {
    // Trang cũ hiện lại ngay ở chỗ đang đọc, trong lúc chờ trạng thái mới để vẽ lại.
    const old = $('#view-hub .hub-page');
    if (old) old.scrollTop = this.scroll[this.scrollKey()] || 0;
    try { this.st = await window.menorah.hub(); } catch (e) { toast(errText(e)); return; }
    if (this.section === 'overview') await this.loadGlance();
    this.render();
  },
  scrollKey() {
    return this.section === 'routers' && this.routerOpen ? `routers:${this.routerOpen}` : this.section;
  },

  // Mở một mục của menu trái (Routers về danh sách). Overview tải số liệu trước khi vẽ, để thẻ
  // "Get started" không hiện lên rồi biến mất.
  async go(section) {
    this.section = HUB_SECTIONS.has(section) ? section : 'overview';
    if (this.section === 'routers') this.routerOpen = null;
    if (this.section === 'overview') await this.loadGlance();
    this.render();
  },
  // Mở trang chi tiết một router (null = về danh sách).
  openRouter(id) {
    this.routerOpen = id;
    this.render();
  },

  async save(fn) {
    try { this.st = await fn(); return true; } catch (e) { toast(errText(e)); return false; }
  },

  // Vẽ lại menu trái + trang của mục đang mở. Statistics tải lại báo cáo mỗi lần vẽ.
  render() {
    const open = this.section === 'routers' && this.st.routers.find((x) => x.id === this.routerOpen);
    if (!open) this.routerOpen = null;
    const stats = this.section === 'stats';
    const pages = {
      overview: () => this.overviewPage(),
      projects: () => this.projectsPage(),
      agents: () => this.agentsPage(),
      routers: () => (open ? this.routerDetail(open) : this.routersPage()),
      providers: () => this.providersPage(),
      stats: () => this.statsPage(),
      monitor: () => this.monitorPage(),
      behavior: () => this.behaviorPage(),
      proxy: () => this.proxyPage(),
    };
    this.mount(h('div.hub-page', pages[this.section]()), () => { if (stats && this.report) this.drawFlow(); });
    if (stats) this.loadReport();
  },

  // Gắn khung (menu trái + trang) vào view và trả lại vị trí cuộn đã nhớ. `fill` vẽ phần cần đo (biểu đồ)
  // trước khi cuộn, nếu không trang còn ngắn và scrollTop bị kẹp về gần đầu.
  mount(page, fill) {
    const key = this.scrollKey();
    page.addEventListener('scroll', () => { this.scroll[key] = page.scrollTop; });
    $('#view-hub').replaceChildren(h('div.hub-shell', this.nav(), page));
    fill?.();
    page.scrollTop = this.scroll[key] || 0;
  },

  // Đổi tab tại chỗ: chỉ chuyển nút đang chọn, không vẽ lại trang.
  pickTab(btn) {
    for (const b of btn.parentElement.children) b.classList.toggle('on', b === btn);
  },

  // ─── Menu trái ─────────────────────────────────────────────────────────
  // Đầu menu là công tắc tổng của Inference Router: ở mục nào cũng thấy và bật / tắt được.
  nav() {
    const meta = this.navMeta();
    return h('nav.hub-nav', { 'aria-label': 'AI Hub' },
      h('div.hub-nav-title', 'AI Hub'),
      this.powerSwitch(),
      HUB_NAV.map(([group, items]) => h('div.hub-nav-group',
        group && h('div.hub-nav-label', group),
        items.map(([id, label, ico]) => h(id === this.section ? 'button.hub-nav-item.on' : 'button.hub-nav-item',
          { 'aria-current': id === this.section ? 'page' : null, onclick: () => this.go(id) },
          icon(ico), h('span', label), meta[id] && h('small', meta[id]))))));
  },

  // Chữ nhỏ bên phải mục menu: số project đã có router / tổng, số sub agent đã đặt tên, số nhà cung cấp đã thêm.
  navMeta() {
    const added = this.st.providers.filter((p) => p.added).length;
    const named = this.agentCount();
    return {
      projects: this.st.projects.length ? `${this.routedProjects().length}/${this.st.projects.length}` : '',
      agents: named ? String(named) : '',
      providers: added ? String(added) : 'Optional',
    };
  },

  powerSwitch() {
    const r = this.st.router, px = this.st.proxy;
    const sw = h('input', { type: 'checkbox', checked: r.enabled, onchange: () => this.setEnabled(sw.checked, sw) });
    const status = !r.enabled ? h('span.hub-power-st', h('i'), 'Off')
      : px.running ? h('span.hub-power-st.ok', h('i'), `Running on port ${px.port}`)
      : h('span.hub-power-st.bad', { title: px.error || 'not started' }, h('i'), 'Proxy not running');
    return h('label.hub-switch.hub-power', { title: r.enabled ? 'Turn the Inference Router off' : 'Turn the Inference Router on' },
      h('b', 'Inference Router'), status, sw, h('span.hub-slider'));
  },

  async setEnabled(on, sw) {
    if (await this.save(() => window.menorah.hubRouterSave({ enabled: on }))) {
      toast(on ? 'Router on — Claude Code sessions opened (or reopened) from now on go through it' : 'Router off — every session calls the API directly');
      this.render();
    } else if (sw) sw.checked = !on;
  },

  // Đầu trang: tiêu đề + một câu nói trang để làm gì; `extra` (nút) nằm bên phải.
  pageHead(title, desc, extra) {
    return h(extra ? 'header.hub-head.row' : 'header.hub-head', h('div', h('h1', title), h('p.muted', desc)), extra);
  },

  // Router đang tắt: nhắc ở đầu trang, kèm nút bật.
  offNote(text) {
    if (this.st.router.enabled) return null;
    return h('div.hub-note', icon('info'), h('span', text), h('button', { onclick: () => this.setEnabled(true) }, 'Turn on'));
  },

  // Router thật sự áp dụng cho project (cả OUTSIDE): gán riêng, 'none' = không router (dùng sub agent),
  // chưa gán = router mặc định. Trả về router hoặc null.
  routerFor(pid) {
    const r = this.st.router;
    const pick = pid === OUTSIDE ? r.global : r.projects?.[pid];
    const id = pick === HUB_NO_ROUTER ? null : pick || r.default;
    return this.st.routers.find((x) => x.id === id) || null;
  },
  defaultRouterName() { return this.st.routers.find((x) => x.id === this.st.router.default)?.name || null; },

  // Project đang dùng một router (gán riêng hoặc theo mặc định).
  routedProjects() {
    return this.st.projects.filter((p) => this.routerFor(p.id));
  },

  // ─── Overview ──────────────────────────────────────────────────────────
  // Trang đầu: các bước dựng còn thiếu (ẩn khi đủ cả ba), số liệu 7 ngày, rồi các phần tùy chọn kèm trạng thái.
  overviewPage() {
    const steps = this.setupSteps();
    return [
      this.pageHead('Overview', 'Inference Router for Claude Code: it sends each subagent task to the right model, and shows where turns, tokens and cost go. Codex, Gemini CLI, shells and other agents are never routed.'),
      steps.some((s) => !s.done) && this.startCard(steps),
      this.glanceSection(),
      this.moreCard(),
    ];
  },

  // Ba bước tới lượt đầu tiên đi qua router. Bước 3 xong khi usage.db đã có lượt nào đó.
  setupSteps() {
    const r = this.st.router, px = this.st.proxy;
    const routed = this.routedProjects();
    const outside = !!r.global && this.st.claudeConfig.installed;
    const first = routed[0];
    return [
      {
        done: r.enabled && px.running, bad: r.enabled && !px.running,
        title: 'Turn on the Inference Router',
        text: r.enabled && !px.running ? `The local proxy is not running: ${px.error || 'not started'}.`
          : 'Claude Code sessions of your projects then call the API through a local proxy. Every project uses the default router unless you pick another one.',
        act: !r.enabled && ['Turn on', () => this.setEnabled(true)],
      },
      {
        done: routed.length > 0 || outside,
        title: 'Pick a router',
        text: routed.length ? `${routed.map((p) => p.name).join(', ')} ${routed.length > 1 ? 'use' : 'uses'} a router.`
          : outside ? 'Claude Code outside Git Menorah uses a router.'
          : 'No project uses a router. Pick a default router under Projects; projects without one use their sub agents.',
        act: ['Projects', () => this.go('projects')],
      },
      {
        done: !!this.glance?.ever,
        title: 'Open a Claude Code session in that project',
        text: 'Sessions opened before the first assignment must be reopened. Turns show up here once they go through the router.',
        act: first && ['Open canvas', () => this.openCanvas(first), `Open the canvas of ${first.name}`],
      },
    ];
  },

  startCard(steps) {
    const next = steps.findIndex((s) => !s.done);
    const done = steps.filter((s) => s.done).length;
    return h('section.hub-card.start-card',
      h('div.hub-card-head.row',
        h('div', h('h2', 'Get started'), h('p.muted', 'Three steps until the first Claude Code turn goes through the router.')),
        h('div.start-progress', h('span', `${done} of ${steps.length} done`),
          h('span.start-meter', { role: 'progressbar', 'aria-valuemin': '0', 'aria-valuemax': String(steps.length), 'aria-valuenow': String(done) },
            h('i', { style: `width:${(done / steps.length) * 100}%` })))),
      h('ol.start-steps', steps.map((s, i) => h(`li.start-step${s.done ? '.done' : i === next ? '.next' : ''}${s.bad ? '.bad' : ''}`,
        h('span.start-mark', s.done ? icon('check') : String(i + 1)),
        h('div.start-body', h('b', s.title), h('p.muted', s.text)),
        !s.done && s.act && h(i === next ? 'button.primary' : 'button', { title: s.act[2] || null, onclick: s.act[1] }, s.act[0])))),
    );
  },

  // Mở canvas của project để bắt đầu một phiên Claude Code.
  async openCanvas(p) {
    if (await app.openProject(p.id)) app.setView('canvas');
  },

  // Số liệu cho Overview: 7 ngày gần nhất; 7 ngày trống thì hỏi thêm toàn bộ để biết bước 3 xong chưa.
  async loadGlance() {
    try {
      const g = await window.menorah.hubReport(7, '');
      g.ever = g.total?.n > 0 || (await window.menorah.hubReport(0, '')).total?.n > 0;
      this.glance = g;
    } catch (e) { this.glance = { error: errText(e) }; }
  },

  // 7 ngày gần nhất: ẩn khi chưa từng có lượt nào — thẻ Get started đã nói cần làm gì.
  glanceSection() {
    const g = this.glance;
    if (g?.error) return h('div.hub-warn', `Usage data is unavailable: ${g.error}`);
    if (!g?.ever) return null;
    return h('section.ov-glance',
      h('div.ov-title', h('h2', 'Last 7 days'),
        h('button.ghost.ov-link', { onclick: () => { this.days = 7; this.project = ''; this.go('stats'); } }, 'Open Statistics', h('span.rt-chev', icon('chev')))),
      g.total?.n ? [this.kpis(g), this.byModel(g.flows)]
        : h('div.hub-card.ov-empty.muted', 'No turns in the last 7 days. Open a Claude Code session in a project with a router to record more.'),
    );
  },

  // Ô số liệu: lượt, token, chi phí ước tính; Statistics thêm số subagent bắt được qua hook.
  kpis(rep, subs) {
    const t = rep.total || {};
    const tokens = (t.input || 0) + (t.output || 0) + (t.cacheRead || 0) + (t.cacheWrite || 0);
    const caught = (rep.subagents || []).reduce((a, x) => a + x.n, 0);
    const types = (rep.subagents || []).map((x) => `${x.agent_type || 'unknown'} ${fmtInt(x.n)}`).join(' · ');
    const tile = (label, value, sub) => h('div.kpi', h('span', label), h('b', value), sub && h('small', { title: sub }, sub));
    return h('div.hub-kpis',
      tile('Turns', fmtInt(t.n)),
      tile('Tokens', fmtTok(tokens), tokens ? `${fmtPct((t.cacheRead || 0) / tokens)} read from cache` : null),
      tile('Estimated cost', fmtUsd(t.cost)),
      subs && caught > 0 && tile('Subagents caught', fmtInt(caught), types));
  },

  // Lượt theo model trả lời: thanh ngang một màu, số ở đầu thanh, chi phí ở cột phải. Màu theo bên trả
  // lời giống Luồng đi (Claude xanh, nhà cung cấp khác cam); quá 6 model thì gộp phần đuôi thành một dòng xám.
  byModel(flows) {
    const m = new Map();
    for (const f of flows || []) {
      const kind = f.provider && f.provider !== 'anthropic' ? 'prov' : 'claude';
      const k = `${f.model || 'unknown model'}\u0000${kind}`;
      let x = m.get(k);
      if (!x) m.set(k, x = { name: f.model || 'unknown model', kind, n: 0, cost: 0 });
      x.n += f.n; x.cost += f.cost || 0;
    }
    let rows = [...m.values()].sort((a, b) => b.n - a.n);
    if (rows.length > 6) {
      const rest = rows.slice(5);
      rows = [...rows.slice(0, 5), { name: `${rest.length} other models`, kind: 'none', n: rest.reduce((a, x) => a + x.n, 0), cost: rest.reduce((a, x) => a + x.cost, 0) }];
    }
    const max = Math.max(1, ...rows.map((x) => x.n)), total = rows.reduce((a, x) => a + x.n, 0) || 1;
    const cell = (tag, ...kids) => h(tag, { role: 'cell' }, ...kids);
    return h('section.hub-card.ov-models',
      h('div.hub-card-head', h('h2', 'Turns by answering model')),
      h('div.bar-list', { role: 'table', 'aria-label': 'Turns by answering model' },
        h('div.bar-row.bar-th', { role: 'row' }, h('span', { role: 'columnheader' }, 'Model'), h('span', { role: 'columnheader' }, 'Turns'), h('span', { role: 'columnheader' }, 'Est. cost')),
        rows.map((x) => h('div.bar-row', { role: 'row', title: `${x.name}: ${fmtInt(x.n)} turns · ${fmtPct(x.n / total)} · ${fmtUsd(x.cost)}` },
          cell('span.bar-name.mono', x.name),
          cell('span.bar-track', h(`i.bar.${x.kind}`, { style: `--w:${x.n / max}` }), h('b', fmtInt(x.n))),
          cell('span.bar-cost', fmtUsd(x.cost))))),
      rows.some((x) => x.kind === 'prov') && h('div.flow-legend',
        h('span', h('i.sw.claude'), 'Answered by Claude'), h('span', h('i.sw.prov'), 'Answered by another provider')),
    );
  },

  // Phần tùy chọn: mỗi dòng một chỗ chỉnh kèm trạng thái hiện tại; bấm để tới mục đó.
  moreCard() {
    const r = this.st.router, c = this.st.claudeConfig, k = this.st.hookConfig;
    const added = this.st.providers.filter((p) => p.added).length, named = this.agentCount();
    const pill = (on, text) => h(on ? 'span.pv-pill.ok' : 'span.pv-pill', h('i'), text);
    const row = (section, ico, title, text, state) => h('button.more-row', { onclick: () => this.go(section) },
      h('span.pv-ico', icon(ico)),
      h('span.more-body', h('b', title), h('span.muted', text)),
      h('span.more-state', state),
      h('span.rt-chev', icon('chev')));
    return h('section.ov-more',
      h('div.ov-title', h('h2', 'Go further'), h('span.muted', 'Optional. The defaults work without any of these.')),
      h('div.more-list',
        row('routers', 'route', 'Task models', 'Pick the Claude model each task of a router runs on, and the judge model', h('span.muted', 'Judge ', h('code', r.judge.model))),
        row('agents', 'user', 'Sub agents', 'Name a subagent and pick its Claude model, per project. Used when the project has no router', pill(named > 0, named ? `${named} named` : 'None named')),
        row('providers', 'cloud', 'Providers', 'OpenRouter, OpenAI, Gemini, DeepSeek or your own server as judge or task target', pill(added > 0, added ? `${added} added` : 'None added')),
        row('behavior', 'sliders', 'Main loop', 'What the conversation you type into runs on', pill(r.main !== 'off', HUB_MAIN_LABEL[r.main] || r.main)),
        row('behavior', 'shield', 'Safety checks', 'Let the router judge the safety checks of auto mode', pill(r.safety, r.safety ? 'On' : 'Off')),
        row('projects', 'external', 'Claude Code outside Git Menorah', 'Route Claude Code started from your own terminal or IDE', pill(c.installed, c.installed ? 'Installed' : 'Not installed')),
        row('proxy', 'plug', 'Catch subagents', 'A SubagentStart hook records Explore and general-purpose subagents', pill(k.installed, k.installed ? 'Installed' : 'Not installed')),
      ));
  },

  // ─── Set up ────────────────────────────────────────────────────────────
  projectsPage() {
    return [
      this.pageHead('Projects', 'Every project uses the default router; you only pick one when a project needs a different router. Priority: 1. the router, 2. sub agents — a project with no router runs its sub agents.'),
      this.offNote('The Inference Router is off. Choices are saved and apply once you turn it on.'),
      h('section.hub-card',
        h('div.hub-card-head.row', h('div', h('h2', 'Projects in Git Menorah'),
          h('p.muted', 'Running sessions follow a change from their next turn; sessions opened before the router was turned on must be reopened.')),
          this.defaultRouterSelect()),
        this.projectMap()),
      this.claudeConfigBox(),
    ];
  },

  // ─── Sub agents ────────────────────────────────────────────────────────
  // Sub agent đặt tên theo project: subagent Claude Code mở dưới tên đó (không phân biệt hoa thường) chạy trên
  // model đã chọn và bỏ qua model chấm, kể cả ở project chưa gán router. Mỗi lần lưu gửi cả danh sách của project.
  agentPlaces() {
    return [...this.st.projects.map((p) => ({ id: p.id, name: p.name, cwd: p.cwd })), { id: OUTSIDE, name: 'Outside Git Menorah', cwd: '' }];
  },
  agentCount() {
    const all = this.st.router.agents || {};
    return this.agentPlaces().reduce((n, p) => n + (all[p.id]?.length || 0), 0);
  },

  agentsPage() {
    const all = this.st.router.agents || {};
    const places = this.agentPlaces();
    const place = places.find((p) => p.id === this.agentsProject) || places[0];
    this.agentsProject = place.id;
    const list = all[place.id] || [];
    const pick = h('select', { 'aria-label': 'Project' }, places.map((p) => h('option', { value: p.id, selected: p.id === place.id },
      all[p.id]?.length ? `${p.name} · ${all[p.id].length}` : p.name)));
    pick.addEventListener('change', () => { this.agentsProject = pick.value; this.render(); });
    const placeRouter = this.routerFor(place.id);
    const unrouted = place.id === OUTSIDE && !this.st.claudeConfig.installed
      ? h('div.hub-note', icon('info'), h('span', 'Claude Code outside Git Menorah does not go through the proxy yet, so these sub agents do not apply to it.'),
        h('button', { onclick: () => this.go('projects') }, 'Set it up'))
      : placeRouter && list.length > 0 && h('div.hub-note', icon('info'),
        h('span', `${place.name} uses the ${placeRouter.name} router, which comes first. These sub agents apply once the project is set to No router.`),
        h('button', { onclick: () => this.go('projects') }, 'Projects'));
    return [
      this.pageHead('Sub agents', 'Name a subagent and pick the Claude model it runs on, per project. The router comes first: in a project with no router, a subagent Claude Code starts under that name runs on that model.'),
      this.offNote('The Inference Router is off. Sub agents are saved and apply once you turn it on.'),
      unrouted,
      h('section.hub-card',
        h('div.hub-card-head.row',
          h('div', h('h2', `Sub agents · ${list.length}`), h('p.muted', place.id === OUTSIDE ? 'Claude Code started from your own terminal or IDE.' : place.cwd)),
          h('div.sa-tools', pick, h('button.primary', { onclick: () => this.agentModal(place) }, icon('plus'), 'Add sub agent'))),
        h(this.st.router.enabled ? 'div.proj-map' : 'div.proj-map.off',
          list.length ? list.map((a) => this.agentRow(place, a))
            : h('div.muted.proj-empty', placeRouter ? `No sub agents named for ${place.name}. Its subagents go through the ${placeRouter.name} router.`
              : `No sub agents named for ${place.name} yet. Without a router, its subagents keep the model Claude Code picks.`)),
        h('p.hub-foot', 'ⓘ A name matches the subagent_type Claude Code starts: Explore, Plan, general-purpose, your agents in .claude/agents, or plugin:agent. Case does not matter. A change applies from the subagent\'s next turn. If Anthropic rejects the model, the turn is resent with the model Claude Code picked.')),
    ];
  },

  // Một dòng sub agent: đổi model là lưu ngay (lỗi thì trả lại lựa chọn cũ); bút chì sửa tên và model, dấu × bỏ.
  agentRow(place, a) {
    const sel = this.agentModelSelect(a.claude);
    sel.addEventListener('change', async () => {
      if (await this.saveAgents(place.id, (l) => l.map((b) => (b.name === a.name ? { ...b, claude: sel.value || null } : b)))) {
        toast(`${a.name} now runs on ${sel.value || 'the model Claude Code picks'}`);
        this.render();
      } else sel.value = a.claude || '';
    });
    return h('div.proj-row.sa-row',
      h('div.proj-info', h('div.proj-name.mono', a.name)),
      sel,
      h('button.ghost.icon-btn', { title: `Edit ${a.name}`, onclick: () => this.agentModal(place, a) }, icon('pencil')),
      h('button.ghost.icon-btn', { title: `Remove ${a.name}`, onclick: () => this.removeAgent(place, a) }, icon('close')));
  },

  // Ô chọn model Claude của sub agent: '' = giữ model Claude Code chọn (chỉ bỏ qua model chấm).
  agentModelSelect(cur) {
    return h('select', { 'aria-label': 'Claude model' }, h('option', { value: '' }, 'Keep the model Claude Code picks'),
      [...new Set([...this.st.claudeModels, cur].filter(Boolean))].map((m) => h('option', { value: m, selected: m === cur }, m)));
  },

  // Lưu cả danh sách sub agent của một project: `edit` nhận danh sách hiện tại, trả danh sách mới.
  saveAgents(pid, edit) {
    return this.save(() => window.menorah.hubRouterSave({ agents: { [pid]: edit(this.st.router.agents?.[pid] || []) } }));
  },

  async removeAgent(place, a) {
    const router = this.routerFor(place.id);
    if (await this.saveAgents(place.id, (l) => l.filter((b) => b.name !== a.name))) {
      toast(`Removed ${a.name}: its subagents go back to ${router ? router.name : 'the model Claude Code picks'}`);
      this.render();
    }
  },

  // Thêm / sửa một sub agent. Gợi ý tên lấy từ main: agent trong .claude/agents, tên đã gặp ở project, subagent có sẵn.
  agentModal(place, edit = null) {
    const SOURCE = { project: 'In this project\'s .claude/agents', user: 'In ~/.claude/agents', seen: 'Used here in the last 30 days', builtin: 'Built into Claude Code' };
    const others = () => (this.st.router.agents?.[place.id] || []).filter((b) => b.name !== edit?.name);
    return modal((d, close) => {
      const name = h('input.mono', { type: 'text', value: edit?.name || '', list: 'hub-agent-names', spellcheck: 'false', autocomplete: 'off', placeholder: 'code-reviewer' });
      const names = h('datalist#hub-agent-names');
      const hint = h('div.help');
      const start = edit ? edit.claude : 'claude-sonnet-5-5';
      const sel = this.agentModelSelect(start);
      let known = [], picked = !!edit;   // picked: người dùng đã tự chọn model → thôi đoán theo tên
      sel.addEventListener('change', () => { picked = true; });
      // Trả lỗi của tên ('' = dùng được) và viết dòng gợi ý dưới ô tên.
      const check = (submitting) => {
        const v = name.value.trim(), low = v.toLowerCase();
        const hit = known.find((k) => k.name.toLowerCase() === low);
        const bad = !v ? (submitting ? 'Type the subagent name.' : '')
          : !/^[\w.:-]{1,64}$/.test(v) ? 'Use letters, digits and - _ . : only, up to 64 characters.'
          : others().some((b) => b.name.toLowerCase() === low) ? `${place.name} already has a sub agent named ${v}.` : '';
        hint.textContent = bad || (!v ? 'The subagent_type Claude Code starts, for example Explore or code-reviewer.'
          : hit ? SOURCE[hit.source] : 'Not seen here yet: it applies once Claude Code starts a subagent with this name.');
        hint.classList.toggle('bad', !!bad);
        // Chưa tự chọn model: tên có họ model (opus, sonnet, haiku, fable) thì chọn sẵn model mới nhất của họ đó,
        // không thì về model ban đầu.
        if (!picked) {
          const fam = /opus|sonnet|haiku|fable/i.exec(v)?.[0].toLowerCase();
          sel.value = (fam && this.st.claudeModels.find((x) => x.includes(fam))) || start;
        }
        return bad;
      };
      const submit = async () => {
        if (check(true)) { name.focus(); return; }
        const next = { name: name.value.trim(), claude: sel.value || null };
        if (await this.saveAgents(place.id, (l) => (edit ? l.map((b) => (b.name === edit.name ? next : b)) : [...l, next]))) {
          close();
          toast(`${next.name} runs on ${next.claude || 'the model Claude Code picks'} in ${place.name}, without the judge`);
          this.render();
        }
      };
      name.addEventListener('input', () => check());
      name.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); submit(); } });
      window.menorah.hubAgentNames(place.id).then((list) => {
        known = Array.isArray(list) ? list : [];
        const taken = new Set(others().map((b) => b.name.toLowerCase()));
        names.replaceChildren(...known.filter((k) => !taken.has(k.name.toLowerCase())).map((k) => h('option', { value: k.name }, SOURCE[k.source] || '')));
        check();
      }).catch(() => {});
      d.append(h('h3', edit ? `Edit sub agent · ${edit.name}` : `Add sub agent · ${place.name}`),
        h('p', 'When Claude Code starts a subagent with this name here, its turns run on the model below and the judge is skipped.'),
        h('label', 'Subagent name'), name, names, hint,
        h('label', 'Claude model'), sel,
        h('div.actions', h('button', { onclick: () => close() }, 'Cancel'), h('button.primary', { onclick: submit }, edit ? 'Save' : 'Add')));
      check();
    });
  },

  routersPage() {
    return [
      this.pageHead('Routers', 'A router sorts each subagent into one of its tasks, and each task runs on the Claude model you pick. Open a router to change those models.'),
      h('div.rt-list', this.st.routers.map((x) => this.routerItem(x))),
      h('div.rt-note', icon('info'), h('div',
        h('b', 'Preset routers'),
        h('p', 'A preset router comes with a ready-made task list for one kind of work, so you never name or describe tasks yourself: Git Menorah writes the task list and the judge\'s instructions. Each task starts on a suggested Claude model; the judge model and the model of every task are yours to change.'))),
      this.judgeCard(),
    ];
  },

  // Model chấm dùng chung cho mọi router.
  judgeCard() {
    const r = this.st.router;
    const judges = [{ id: 'claude', label: 'Claude (Claude Code sign-in)', model: 'claude-haiku-4-5', ok: true },
      ...this.st.providers.filter((p) => p.ready || p.id === r.judge.provider).map((p) => ({ id: p.id, label: this.providerName(p), model: p.model, ok: p.ready }))];
    const jp = h('select', judges.map((j) => h('option', { value: j.id, selected: j.id === r.judge.provider, disabled: !j.ok }, j.ok ? j.label : `${j.label} — no key`)));
    const jm = h('input.mono', { type: 'text', value: r.judge.model, spellcheck: false, list: 'hub-judge-models' });
    const jmList = h('datalist#hub-judge-models', (r.judge.provider === 'claude' ? this.st.claudeModels : this.st.providers.find((p) => p.id === r.judge.provider)?.models || []).map((m) => h('option', { value: m })));
    const saveJudge = (provider, model) => this.save(() => window.menorah.hubRouterSave({ judge: { provider, model } })).then(() => this.render());
    jp.addEventListener('change', () => saveJudge(jp.value, judges.find((j) => j.id === jp.value).model));
    jm.addEventListener('change', () => saveJudge(jp.value, jm.value));
    return h('section.hub-card',
      h('div.hub-card-head', h('h2', 'Judge model'),
        h('p.muted', 'Shared by every router. It reads a subagent\'s task and sorts it into one task of the project\'s router. The verdict sticks to the subagent: judged once. With Main loop on Judge each message, it also judges each message you send.')),
      h('div.hub-grid.narrow',
        h('label', h('span', 'Model'), h('div.hub-inline', jp, jm, jmList),
          h('small.muted', 'Claude uses the Claude Code session\'s own sign-in. To judge with another provider\'s model, add it under Providers first.'))),
    );
  },

  // ─── Nhà cung cấp ─────────────────────────────────────────────────────
  // Lưới thẻ cho nhà cung cấp đã thêm; "Add provider" mở hộp chọn loại. Mỗi loại thêm được một lần.
  providersPage() {
    const added = this.st.providers.filter((p) => p.added);
    const canAdd = this.st.providers.some((p) => !p.added);
    const addBtn = h('button.primary', { disabled: !canAdd || !this.st.encryption, onclick: () => this.providerModal() }, icon('plus'), 'Add provider');
    return [
      this.pageHead('Providers', 'Optional. By default the judge and every task run on Claude through Claude Code\'s own sign-in. Add a provider to judge with one of its models, or to save it as a task target.', addBtn),
      !this.st.encryption && h('div.hub-warn', 'The OS keychain is unavailable — API keys cannot be saved.'),
      added.length
        ? h('div.pv-grid', added.map((p) => this.providerCard(p)))
        : h('div.pv-empty', h('div.pv-ico', icon('cloud')), h('b', 'No providers yet'),
          h('p.muted', 'Add OpenRouter, OpenAI, Gemini, DeepSeek, your own server, or TypeSafe as the router judge.'), canAdd && h('button', { onclick: () => this.providerModal() }, icon('plus'), 'Add provider')),
      h('p.hub-foot', 'API keys are encrypted with the OS keychain and only used by the main process — this page can never read them back.'),
    ];
  },

  providerName(p) { return p.name || p.label; },
  host(url) { return String(url || '').replace(/^https?:\/\//, ''); },

  // Chỗ đang dùng nhà cung cấp: model chấm của router, đích của task.
  providerUses(p) {
    const r = this.st.router, uses = [];
    if (r.judge.provider === p.id) uses.push('Inference Router judge');
    for (const [id, t] of Object.entries(r.tasks)) if (t.target?.provider === p.id) uses.push(this.taskName(id));
    return uses;
  },

  providerCard(p) {
    const status = p.lastError ? h('span.pv-pill.bad', { title: p.lastError }, h('i'), 'Error')
      : p.checkedAt ? h('span.pv-pill.ok', h('i'), 'Connected') : h('span.pv-pill', h('i'), 'Not checked');
    const uses = this.providerUses(p);
    const fact = (label, value) => h('div.pv-fact', h('span', label), value);
    const testBtn = h('button.pv-test', { onclick: async () => {
      testBtn.disabled = true; testBtn.lastChild.textContent = 'Checking…';
      try { const r = await window.menorah.hubProviderTest(p.id); this.st = r.state; toast(`${this.providerName(p)}: connected · ${r.count} models`); } catch (e) {
        toast(`${this.providerName(p)}: ${errText(e)}`);
        try { this.st = await window.menorah.hub(); } catch {}
      }
      this.render();
    } }, icon('restart'), h('span', 'Test connection'));
    const more = h('button.ghost.icon-btn.pv-more', { title: 'More', onclick: (e) => { e.stopPropagation(); this.providerMenu(p, more); } }, icon('more'));
    return h('article.pv-card',
      h('div.pv-top',
        h('div.pv-ico', icon(p.server ? 'server' : 'cloud')),
        h('div.pv-title',
          h('div.pv-name', this.providerName(p), p.judgeOnly && h('span.hub-badge', 'judge only')),
          h('div.pv-sub', p.name && p.name !== p.label ? `${p.label} · ` : '', h('span.mono', this.host(p.base)))),
        status, more),
      h('div.pv-facts',
        fact('API key', p.hasKey ? h('span.mono.pv-key', `••••  ••••${p.keyHint.replace('…', '')}`) : h('span.muted', 'None')),
        fact('Used by', uses.length ? h('span', uses.join(', ')) : h('span.muted', 'Not used yet')),
        fact('Last checked', p.lastError ? h('span.pv-err', { title: p.lastError }, `${timeAgo(p.checkedAt)} · failed`)
          : p.checkedAt ? h('span', `${timeAgo(p.checkedAt)}`, h('span.muted', ` · ${p.models.length} models`)) : h('span.muted', 'Never')),
        fact('Default model', p.model ? h('span.mono', p.model) : h('span.muted', 'Not set')),
      ),
      h('div.pv-foot',
        p.addedAt ? h('span.muted.pv-added', `Added ${timeAgo(p.addedAt)}`) : h('span'),
        h('button.ghost', { onclick: () => this.providerModal(p) }, icon('pencil'), 'Edit'),
        testBtn),
    );
  },

  // Menu ⋯ của thẻ: hiện nay chỉ có "Remove provider".
  providerMenu(p, anchor) {
    document.querySelector('.pv-menu')?.remove();
    const r = anchor.getBoundingClientRect();
    const menu = h('div.pv-menu', { style: `top:${r.bottom + 4}px;right:${window.innerWidth - r.right}px` },
      h('button', { onclick: () => { this.providerModal(p); } }, icon('pencil'), 'Edit'),
      h('button.danger', { onclick: async () => {
        const uses = this.providerUses(p);
        const name = this.providerName(p);
        if (!(await confirmBox(`Remove ${name}?`, `The saved key and settings are deleted.${uses.length ? ` Switched back to Claude: ${uses.join(', ')}.` : ''}`, 'Remove', true))) return;
        if (await this.save(() => window.menorah.hubProviderRemove(p.id))) { toast(`Removed ${name}`); this.render(); }
      } }, icon('close'), 'Remove provider'));
    const off = (e) => { if (!menu.contains(e.target)) { menu.remove(); document.removeEventListener('mousedown', off, true); } };
    menu.addEventListener('click', () => { menu.remove(); document.removeEventListener('mousedown', off, true); });
    document.addEventListener('mousedown', off, true);
    document.body.append(menu);
  },

  // Thêm (edit = null) hoặc sửa một nhà cung cấp. Main gọi thử <gốc>/models bằng khóa mới trước khi lưu.
  providerModal(edit = null) {
    const types = this.st.providers;
    let pick = edit || types.find((p) => !p.added);
    return modal((d, close) => {
      d.classList.add('pv-dialog');
      const typeGrid = !edit && h('div.pv-types', types.map((p) => h(`button.pv-type${p.added ? '.taken' : ''}`, {
        type: 'button', disabled: p.added, 'aria-pressed': String(p === pick), title: p.added ? 'Already added' : '',
        onclick: () => { pick = p; sync(); },
      }, h('div.pv-ico', icon(p.server ? 'server' : 'cloud')), h('div', h('b', p.label, p.added && h('span.hub-badge', 'Added')), h('span', p.blurb)))));
      const key = h('input', { type: 'password', autocomplete: 'off', spellcheck: false });
      const eye = h('button.ghost.icon-btn.pv-eye', { type: 'button', title: 'Show key', onclick: () => { key.type = key.type === 'password' ? 'text' : 'password'; } }, icon('eye'));
      const keyLabel = h('span');
      const keyLink = h('a', { target: '_blank', rel: 'noreferrer' });
      const keyHelp = h('div.help');
      const base = h('input.mono', { type: 'text', spellcheck: false });
      const baseRow = h('div', h('label', 'Base URL', h('span.req', ' *')), base, h('div.help', 'The OpenAI-style API root, e.g. http://localhost:11434/v1 — Git Menorah calls <base>/models and <base>/chat/completions.'));
      const model = h('input.mono', { type: 'text', spellcheck: false, list: 'pv-models' });
      const models = h('datalist#pv-models');
      const name = h('input', { type: 'text', maxlength: 60 });
      const nameHelp = h('div.help');
      const err = h('div.err');
      const ok = h('button.primary', { onclick: () => submit() });
      const sync = () => {
        typeGrid && typeGrid.querySelectorAll('.pv-type').forEach((b, i) => b.setAttribute('aria-pressed', String(types[i] === pick)));
        const p = pick;
        keyLabel.replaceChildren('API key', p.server ? h('span.opt', ' (optional)') : h('span.req', ' *'));
        keyLink.hidden = !p.keyUrl;
        if (p.keyUrl) { keyLink.href = p.keyUrl; keyLink.replaceChildren(`Get a key at ${p.label}`, icon('external')); }
        key.placeholder = edit?.hasKey ? `Saved ${edit.keyHint} — leave empty to keep` : p.server ? 'Only if the server asks for one' : '';
        keyHelp.textContent = 'Encrypted when saved and never shown again.';
        baseRow.hidden = !p.server;
        base.value = edit ? p.base : p.base || '';
        base.placeholder = p.id === 'ollama' ? 'http://localhost:11434/v1' : 'https://llm.example.com/v1';
        model.value = edit ? p.model : p.model || '';
        model.placeholder = p.model || 'Model id';
        models.replaceChildren(...(p.models || []).map((m) => h('option', { value: m })));
        name.value = edit ? p.name : '';
        name.placeholder = p.label;
        nameHelp.textContent = `Leave empty to use “${p.label}”.`;
        ok.textContent = edit ? 'Save' : 'Add provider';
        err.textContent = '';
      };
      const submit = async () => {
        ok.disabled = true; ok.textContent = 'Checking…'; err.textContent = '';
        try {
          const r = await window.menorah.hubProviderSave({ id: pick.id, key: key.value, base: base.value, model: model.value, name: name.value });
          this.st = r.state;
          close();
          toast(`${name.value.trim() || pick.label}: connected · ${r.count} models`);
          this.render();
        } catch (e) {
          err.textContent = errText(e);
          ok.disabled = false; ok.textContent = edit ? 'Save' : 'Add provider';
        }
      };
      d.append(
        h('div.pv-dhead',
          h('div', h('h3', edit ? `Edit ${this.providerName(edit)}` : 'Add AI provider'), h('p', 'Git Menorah calls the provider with this key before saving.')),
          h('button.ghost.icon-btn', { title: 'Close', onclick: () => close() }, icon('close'))),
        h('div.pv-dbody',
          typeGrid && h('label', 'Type'), typeGrid,
          baseRow,
          h('div.pv-keyhead', h('label', keyLabel), keyLink),
          h('div.pv-keybox', key, eye), keyHelp,
          h('label', 'Default model'), model, models,
          h('label', 'Display name', h('span.opt', ' (optional)')), name, nameHelp,
          err),
        h('div.actions', h('button', { onclick: () => close() }, 'Cancel'), ok),
      );
      for (const el of [key, base, model, name]) el.addEventListener('keydown', (e) => { if (e.key === 'Enter' && !ok.disabled) submit(); });
      sync();
    });
  },

  // ─── Advanced ──────────────────────────────────────────────────────────
  behaviorPage() {
    return [
      this.pageHead('Main loop & safety', 'Two kinds of turns pass through untouched by default: the conversation you type into, and the safety checks Claude Code runs on its own. Choose whether the router handles them too.'),
      this.offNote('The Inference Router is off. These settings are saved and apply once you turn it on.'),
      this.mainCard(),
      this.safetyCard(),
    ];
  },

  proxyPage() {
    return [
      this.pageHead('Proxy & hooks', 'How Claude Code reaches the router: the local proxy its sessions call, and a hook that reports new subagents.'),
      this.proxyCard(),
      this.hookBox(),
    ];
  },

  // Proxy cục bộ: trạng thái và upstream URL (nơi proxy chuyển tiếp mọi request).
  proxyCard() {
    const r = this.st.router, px = this.st.proxy;
    const upstream = h('input.mono', { type: 'text', value: r.upstream, placeholder: 'https://gateway.example.com', spellcheck: false });
    upstream.addEventListener('change', () => this.save(() => window.menorah.hubRouterSave({ upstream: upstream.value })).then(() => this.render()));
    const status = !r.enabled ? h('span.muted', 'Off — turn on the Inference Router to start it')
      : px.running ? h('span.hub-ok', `Running on 127.0.0.1:${px.port}`)
      : h('span.hub-bad', `Not running: ${px.error || 'not started'}`);
    return h('section.hub-card',
      h('div.hub-card-head', h('h2', 'Local proxy'),
        h('p.muted', 'Claude Code sessions of a project with a router call the API through this proxy, which forwards every request untouched (keys and sign-in included) to the upstream URL. Projects without a router call the API directly.')),
      h('div.cc-facts.proxy-facts', h('span', 'Status'), status),
      h('div.hub-grid.narrow',
        h('label', h('span', 'Upstream URL'), upstream, h('small.muted', 'Empty = the original ANTHROPIC_BASE_URL from ~/.claude/settings.json, the environment, or api.anthropic.com.'))),
    );
  },

  // Lượt kiểm tra an toàn (bộ phân loại quyền của auto mode, soi lệnh Bash): mặc định đi thẳng Claude, bật thì router chấm.
  safetyCard() {
    const on = this.st.router.safety;
    const sw = h('input', { type: 'checkbox', checked: on, onchange: async () => {
      if (await this.save(() => window.menorah.hubRouterSave({ safety: sw.checked }))) {
        toast(sw.checked ? 'The router now judges safety checks too' : 'Safety checks run on Claude again');
        this.render();
      } else sw.checked = !sw.checked;
    } });
    return h('section.hub-card.safety-card',
      h('div.hub-card-head.safety-head', icon('shield'), h('div',
        h('h2', 'Safety checks'),
        h('p.muted', 'Before running a command on its own, Claude Code sends a separate turn asking whether that command is safe (the auto mode permission classifier, Bash command checks). By default these turns run on Claude and show as "Safety check" in Statistics.'))),
      h('div.safety-row',
        h('div', h('b', 'Let the router judge safety checks'),
          h('small.muted', on
            ? 'On: the router judges safety checks too, and they run on the model set for the task they are sorted into. Turns carrying Anthropic safeguards still run on Claude.'
            : 'Off: safety checks pass through unchanged on Claude. Turning this on costs one judge call per safety check.')),
        h('label.hub-switch', sw, h('span.hub-slider'))),
    );
  },

  // Main loop: mặc định giữ model Claude Code chọn; "judge" chấm lời người dùng mới nhất như một subagent "main";
  // "advise" cho main loop làm advisor — lập kế hoạch, giao từng task cho subagent, kiểm tra kết quả.
  mainCard() {
    const r = this.st.router;
    const modes = [
      ['off', 'Claude Code\'s model', 'Turns pass through unchanged. Only subagents are judged.'],
      ['judge', 'Judge each message', 'Each message you send is judged once; the turns after it run on the model set for its task.'],
      ['advise', 'Advise', 'One agent plans and coordinates; subagents do the work, each on the model set for its task.'],
    ];
    const toasts = {
      off: 'The main loop runs on the model Claude Code picked again',
      judge: 'The router now judges each message you send',
      advise: 'Advise mode on — the main loop plans and hands the work to subagents',
    };
    const pick = async (mode) => {
      if (mode !== r.main && await this.save(() => window.menorah.hubRouterSave({ main: mode }))) { toast(toasts[mode]); this.render(); }
    };
    const note = {
      off: 'Main loop turns run on the model Claude Code picked (/model) and show as "Main loop" in Statistics.',
      judge: 'Costs one judge call per message you send. Switching models mid-session resends the conversation without prompt cache, so long sessions can cost more.',
      advise: 'Every main loop turn runs on the advisor model with one extra instruction: plan the work, split it along the router\'s tasks, hand each task to a subagent with the Agent tool and check what comes back, instead of doing the work itself. Subagents are judged as usual. Statistics shows the main loop as "Advisor". The instruction stays the same from turn to turn, so prompt cache keeps working; only the first turn after switching is sent without it. Sessions without the Agent tool pass through unchanged.',
    }[r.main];
    const advisor = h('select', h('option', { value: '' }, 'Keep the model Claude Code picks'),
      [...new Set([...this.st.claudeModels, r.advisor].filter(Boolean))].map((m) => h('option', { value: m, selected: m === r.advisor }, m)));
    advisor.addEventListener('change', () => this.save(() => window.menorah.hubRouterSave({ advisor: advisor.value || null })).then(() => this.render()));
    return h('section.hub-card.main-card',
      h('div.hub-card-head.safety-head', icon('route'), h('div',
        h('h2', 'Main loop'),
        h('p.muted', 'The main loop is the Claude Code conversation you type into. Pick what it runs on in sessions of projects with a router.'))),
      h('div.pv-types.main-modes', { role: 'group', 'aria-label': 'Main loop mode' }, modes.map(([id, label, blurb]) =>
        h('button.pv-type', { type: 'button', 'aria-pressed': String(id === r.main), onclick: () => pick(id) }, h('div', h('b', label), h('span', blurb))))),
      h('small.muted.main-note', note),
      r.main === 'advise' && h('div.hub-grid.main-advise',
        h('label', h('span', 'Advisor model'), advisor,
          h('small.muted', 'Plans, delegates and checks on every main loop turn, so this is where a strong model pays off. If Anthropic rejects it, the turn is resent as Claude Code sent it.'))),
    );
  },

  // Ai đang dùng router: tên project + "Outside Git Menorah" khi settings.json dùng nó.
  routerUsers(id) {
    const outside = this.st.claudeConfig.installed && this.routerFor(OUTSIDE)?.id === id;
    return this.projectsOf(id).map((p) => p.name).concat(outside ? ['Outside Git Menorah'] : []);
  },
  usedByText(users) { return users.length === 1 ? users[0] : `${users.length} projects`; },

  // Trạng thái router: chưa ai dùng / đã gán nhưng router đang tắt / đang chạy.
  routerPill(users) {
    if (!users.length) return h('span.pv-pill', h('i'), 'Not used');
    if (!this.st.router.enabled) return h('span.pv-pill.wait', h('i'), 'Router off');
    return h('span.pv-pill.ok', h('i'), 'Active');
  },

  // Tóm tắt model theo từng task: "3 Opus · 4 Sonnet · 2 Haiku".
  modelMix(router) {
    const fam = new Map();
    for (const t of router.tasks) {
      const m = this.st.router.tasks[t.id]?.claude || '';
      const f = m.match(/opus|sonnet|haiku|fable/)?.[0];
      const k = f ? f[0].toUpperCase() + f.slice(1) : 'Claude Code default';
      fam.set(k, (fam.get(k) || 0) + 1);
    }
    return [...fam].map(([k, n]) => `${n} ${k}`).join(' · ');
  },

  routerItem(x) {
    const users = this.routerUsers(x.id);
    const targets = x.tasks.filter((t) => this.st.router.tasks[t.id]?.target).length;
    const go = () => this.openRouter(x.id);
    return h('div.rt-item', { role: 'button', tabindex: '0', 'aria-label': `Open ${x.name}`, onclick: go,
      onkeydown: (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); go(); } } },
      h('div.pv-ico', icon('route')),
      h('div.rt-body',
        h('div.rt-name', x.name, h('span.rt-tag', 'Preset'), this.routerPill(users)),
        h('div.rt-desc', x.desc),
        h('div.rt-meta',
          h('span', 'Judge ', h('code', this.st.router.judge.model)),
          h('span', `${x.tasks.length} tasks · ${this.modelMix(x)}`),
          h('span', targets ? `${targets} target${targets > 1 ? 's' : ''} saved` : 'All tasks stay on Claude'),
          h('span', users.length ? { title: users.join('\n') } : {}, users.length ? `Used by ${this.usedByText(users)}` : 'No project uses this router'))),
      h('span.rt-chev', icon('chev')));
  },

  // Trang chi tiết một router: thông tin, thử model chấm, bảng task.
  routerDetail(x) {
    const users = this.routerUsers(x.id);
    const trial = this.trial;
    if (trial.router !== x.id) Object.assign(trial, { router: x.id, out: '' });
    const tryBox = h('input', { type: 'text', value: trial.text, placeholder: 'Sample task, e.g. "Write unit tests for parser.js"', oninput: () => { trial.text = tryBox.value; } });
    const tryOut = h('span.muted', trial.out);
    const say = (s) => { trial.out = s; if (tryOut.isConnected) tryOut.textContent = s; };
    const tryBtn = h('button', { onclick: async () => {
      tryBtn.disabled = true; say('Judging…');
      try {
        const v = await window.menorah.hubJudgeTest(tryBox.value, x.id);
        say(v.task ? `→ ${this.taskName(v.task)}` : v.outcome === 'no_match' ? '→ No task picked' : `→ error (${v.outcome})`);
      } catch (e) { say(errText(e)); }
      tryBtn.disabled = false;
    } }, 'Try');
    return [
      h('nav.rt-crumb', h('button.ghost', { onclick: () => this.openRouter(null) }, h('span.rt-back', icon('chev')), 'Routers'), h('span.muted', '/'), h('span', x.name)),
      h('section.hub-card.rt-detail',
        h('div.rt-dhead',
          h('div.pv-ico', icon('route')),
          h('div.rt-body',
            h('div.rt-name.big', x.name, h('span.rt-tag', 'Preset'), this.routerPill(users)),
            h('div.rt-desc', x.desc),
            h('div.rt-meta',
              h('span', 'Judge ', h('code', this.st.router.judge.model)),
              h('span', `${x.tasks.length} tasks · ${this.modelMix(x)}`),
              users.length ? h('span', `Used by ${users.join(', ')}`)
                : h('span', 'No project uses this router yet — ', h('button.link', { onclick: () => this.go('projects') }, 'pick it under Projects'))))),
        h('div.hub-grid',
          h('label.wide', h('span', 'Try the judge'), h('div.hub-inline', tryBox, tryBtn), tryOut,
            h('small.muted', 'Sends the sample to the judge model with this router\'s task list and shows the task it picks.'))),
      ),
      this.tasksCard(x),
    ];
  },

  // Ô chọn router: '' = theo router mặc định, HUB_NO_ROUTER = không router (dùng sub agent), còn lại = router.
  routerSelect(cur, label) {
    const def = this.defaultRouterName();
    return h('select', { 'aria-label': label },
      h('option', { value: '' }, def ? `Default (${def})` : 'Default (no router)'),
      this.st.routers.map((x) => h('option', { value: x.id, selected: cur === x.id }, x.name)),
      h('option', { value: HUB_NO_ROUTER, selected: cur === HUB_NO_ROUTER }, 'No router — use sub agents'));
  },
  // Toast sau khi đổi router của một chỗ: nói rõ chỗ đó giờ đi router nào, hay sang sub agent.
  routerToast(pid, name) {
    const x = this.routerFor(pid);
    const named = this.st.router.agents?.[pid]?.length || 0;
    toast(x ? `${name} → ${x.name}. Claude Code sessions opened (or reopened) here go through the router.`
      : named ? `${name} has no router — its ${named} sub agent${named > 1 ? 's' : ''} apply.` : `${name} has no router — it calls the API directly. Name sub agents to pick their models.`);
  },

  // Router mặc định: cho mọi project chưa chọn router riêng (và Claude Code ngoài app khi đã cài).
  defaultRouterSelect() {
    const r = this.st.router;
    const sel = h('select', { 'aria-label': 'Default router' },
      this.st.routers.map((x) => h('option', { value: x.id, selected: r.default === x.id }, x.name)),
      h('option', { value: '', selected: !r.default }, 'No router — use sub agents'));
    sel.addEventListener('change', async () => {
      if (await this.save(() => window.menorah.hubRouterSave({ default: sel.value || null }))) {
        const x = this.st.routers.find((y) => y.id === sel.value);
        toast(x ? `Default router: ${x.name}` : 'No default router — projects without their own router use their sub agents');
        this.render();
      } else sel.value = r.default || '';
    });
    return h('label.proj-default', h('span', 'Default router'), sel);
  },

  // Bảng router của project. Router tắt thì bảng mờ đi nhưng vẫn sửa được (lưu sẵn để bật sau).
  // Mỗi dòng có nút mở canvas của project để bắt đầu phiên Claude Code ngay.
  projectMap() {
    const map = this.st.router.projects || {};
    const rows = this.st.projects.map((p) => {
      const sel = this.routerSelect(map[p.id], `Router of ${p.name}`);
      sel.addEventListener('change', async () => {
        if (await this.save(() => window.menorah.hubRouterSave({ projects: { [p.id]: sel.value || null } }))) {
          this.routerToast(p.id, p.name);
          this.render();
        } else sel.value = map[p.id] || '';
      });
      const routed = !!this.routerFor(p.id);
      const open = routed && h('button.ghost.proj-open', { title: `Open the canvas of ${p.name}`, onclick: () => this.openCanvas(p) }, 'Open canvas');
      return h(routed ? 'div.proj-row.on' : 'div.proj-row',
        h('div.proj-info', h('div.proj-name', p.name), h('div.mono.muted', p.cwd)), open, sel);
    });
    return h(this.st.router.enabled ? 'div.proj-map' : 'div.proj-map.off',
      rows.length ? rows : h('div.muted.proj-empty', 'No projects yet. Add one from the Canvas tab.'));
  },

  // ~/.claude/settings.json → proxy của Git Menorah, cho Claude Code chạy ngoài app (terminal riêng, IDE).
  // Main sao lưu tệp gốc trước khi sửa; Restore trả lại đúng tệp đó.
  claudeConfigBox() {
    const c = this.st.claudeConfig;
    const r = this.st.router;
    const routerSel = this.routerSelect(r.global, 'Router outside Git Menorah');
    routerSel.addEventListener('change', async () => {
      if (await this.save(() => window.menorah.hubRouterSave({ global: routerSel.value || null }))) {
        if (c.installed) this.routerToast(OUTSIDE, 'Claude Code outside Git Menorah');
        this.render();
      } else routerSel.value = r.global || '';
    });
    const install = h('button.primary', { onclick: async () => {
      const ok = await confirmBox(c.installed ? 'Reinstall into settings.json?' : 'Point Claude Code at Git Menorah?',
        `This sets env.ANTHROPIC_BASE_URL in ${c.file} to Git Menorah's local proxy. The current file is backed up first and Restore puts it back. While installed, Claude Code only works while Git Menorah is running.`,
        c.installed ? 'Reinstall' : 'Install');
      if (!ok) return;
      try { this.st = await window.menorah.hubClaudeInstall(); toast('settings.json now points at Git Menorah — start (or restart) Claude Code to use it'); this.render(); } catch (e) { toast(errText(e)); }
    } }, c.installed ? 'Reinstall' : 'Install into settings.json');
    const restore = c.installed && h('button', { onclick: async () => {
      if (!(await confirmBox('Restore the original settings.json?', `Claude Code outside Git Menorah will call ${c.original || 'api.anthropic.com'} directly again. Running Claude Code sessions keep the proxy until restarted.`, 'Restore'))) return;
      try {
        const x = await window.menorah.hubClaudeRestore();
        this.st = x.state;
        toast(x.mode === 'exact' ? 'Original settings.json restored' : 'ANTHROPIC_BASE_URL restored — other changes made to settings.json since install were kept');
        this.render();
      } catch (e) { toast(errText(e)); }
    } }, 'Restore original');
    const current = c.current ? h('code', c.current.replace(/\/t\/[0-9a-f]+/, '/t/…')) : h('span', 'not set (api.anthropic.com)');
    return h('section.hub-card',
      h('div.hub-card-head.row',
        h('div', h('h2', 'Claude Code outside Git Menorah'),
          h('p.muted', 'Optional. Install points ~/.claude/settings.json at Git Menorah\'s proxy, so Claude Code started anywhere — your own terminal, an IDE — goes through the router too. Canvas sessions keep their per-project router.')),
        c.installed ? h('span.hub-badge.on', `Installed ${timeAgo(c.at)}`) : h('span.hub-badge', 'Not installed')),
      h('div.cc-body',
        c.error && h('div.hub-warn', c.error),
        c.installed && !c.ours && h('div.hub-warn', 'settings.json was changed after install: ANTHROPIC_BASE_URL no longer points at Git Menorah. Reinstall, or Restore to go back to the original.'),
        !c.installed && c.foreign && h('div.hub-warn', 'settings.json already points at a local Git Menorah proxy that this install does not own (backup lost?). Install again to take it over, then Restore to your original URL by hand if needed.'),
        c.installed && h('div.hub-warn', 'While installed, Claude Code depends on Git Menorah: if the app is closed, Claude Code cannot reach the API. Restore before quitting for good or uninstalling Git Menorah.'),
        h('div.cc-facts',
          h('span', 'File'), h('code', c.file),
          h('span', 'ANTHROPIC_BASE_URL'), current,
          c.installed && h('span', 'Original'), c.installed && (c.original ? h('code', c.original) : h('span', 'not set (api.anthropic.com)')),
          c.installed && h('span', 'Backup'), c.installed && h('code', c.backup),
        ),
        h('div.cc-actions', h('label', h('span', 'Router'), routerSel), h('div.grow'), restore, install),
        !r.enabled && c.installed && h('small.muted', 'The router is off — turns pass straight through until you turn it on.'),
      ));
  },

  // Hook SubagentStart (Explore, general-purpose) trong ~/.claude/settings.json: báo subagent mới về AI Hub.
  // Chỉ thêm / bỏ hook của Git Menorah; hook khác trong SubagentStart giữ nguyên.
  hookBox() {
    const c = this.st.hookConfig;
    const install = h('button.primary', { onclick: async () => {
      const ok = await confirmBox(c.installed ? 'Reinstall the SubagentStart hook?' : 'Catch subagents with a SubagentStart hook?',
        `This adds a SubagentStart hook for ${c.wanted.join(' and ')} to ${c.file}. It runs a small script that tells Git Menorah a subagent started; when Git Menorah is closed it does nothing. Other hooks are left alone, and Remove takes only this one out.`,
        c.installed ? 'Reinstall' : 'Install');
      if (!ok) return;
      try { this.st = await window.menorah.hubHookInstall(); toast('SubagentStart hook installed — new Claude Code sessions pick it up'); this.render(); } catch (e) { toast(errText(e)); }
    } }, c.installed ? 'Reinstall' : 'Install hook');
    const remove = (c.installed || c.matchers.length > 0) && h('button', { onclick: async () => {
      if (!(await confirmBox('Remove the SubagentStart hook?', `Takes Git Menorah's hook out of ${c.file}. Other hooks stay.`, 'Remove'))) return;
      try { this.st = await window.menorah.hubHookRemove(); toast('SubagentStart hook removed'); this.render(); } catch (e) { toast(errText(e)); }
    } }, 'Remove');
    return h('section.hub-card',
      h('div.hub-card-head.row',
        h('div', h('h2', 'Catch subagents (SubagentStart hook)'),
          h('p.muted', 'Claude Code runs this hook when it starts an Explore or general-purpose subagent, in the app or outside it. Git Menorah records the subagent in Statistics, uses it to tell the router the agent type when a turn lacks that header, and gives general-purpose subagents of a project with a router one line on staying on their task.')),
        c.installed ? h('span.hub-badge.on', `Installed ${timeAgo(c.at)}`) : h('span.hub-badge', 'Not installed')),
      h('div.cc-body',
        c.error && h('div.hub-warn', c.error),
        c.installed && c.missing.length > 0 && h('div.hub-warn', `settings.json no longer has the hook for ${c.missing.join(', ')}. Reinstall to add it back.`),
        !c.installed && c.matchers.length > 0 && h('div.hub-warn', 'settings.json has a Git Menorah SubagentStart hook this install does not own. Remove it, or Install to take it over.'),
        h('div.cc-facts',
          h('span', 'File'), h('code', c.file),
          h('span', 'Subagents'), h('span', c.wanted.join(', ')),
          h('span', 'Script'), h('code', c.script),
          c.others > 0 && h('span', 'Other hooks'), c.others > 0 && h('span', `${c.others} other SubagentStart hook${c.others > 1 ? 's' : ''} in this file — left as they are`),
        ),
        h('div.cc-actions', h('div.grow'), remove, install),
      ));
  },

  // Project đang dùng một router (gán riêng hoặc theo mặc định).
  projectsOf(routerId) { return this.st.projects.filter((p) => this.routerFor(p.id)?.id === routerId); },
  projectName(id) {
    if (id === '-' || id == null) return 'No project recorded';
    if (id === OUTSIDE) return 'Outside Git Menorah';
    return this.st.projects.find((p) => p.id === id)?.name || 'Deleted project';
  },
  taskName(id) { return this.st.routers.flatMap((x) => x.tasks).find((t) => t.id === id)?.name || HUB_TASK_LABEL[id] || id; },
  providerLabel(id) { return this.st.providers.find((p) => p.id === id)?.label || id; },

  tasksCard(router) {
    const conf = this.st.router.tasks;
    const rows = router.tasks.map((t) => {
      const c = conf[t.id] || {};
      const dest = c.target
        ? h('div.dest', h('span.dest-who', this.providerLabel(c.target.provider)), h('span.mono', c.target.model),
          h('span.hub-badge.wait', { title: 'No Anthropic ↔ OpenAI protocol translation yet: turns still run on Claude' }, 'saved · runs on Claude'),
          h('button.ghost.icon-btn', { title: 'Remove target', onclick: () => this.setTask(t.id, { target: null }) }, icon('close')))
        : h('div.dest', h('span.dest-who', 'Keep on Claude'), h('span.mono.muted', c.claude || 'model Claude Code picks'));
      return h('div.task-row',
        h('div.task-info',
          h('div.task-name', t.name, h('span.hub-badge', t.risky && h('i.dot'), t.access)),
          h('div.muted', t.desc),
        ),
        dest,
        h('div.task-act',
          h('button', { onclick: () => this.assignTarget(t) }, icon('plus'), c.target ? 'Change target' : 'Set target'),
          h('button.ghost.icon-btn', { title: 'Claude model for this task', onclick: () => this.pickClaude(t) }, h('span', { html: '<svg class="i" viewBox="0 0 24 24"><rect x="6" y="6" width="12" height="12" rx="2"/><path d="M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4"/></svg>' })),
        ),
      );
    });
    return h('section.hub-card',
      h('div.hub-card-head',
        h('h2', `Tasks · ${router.tasks.length}`),
        h('p.muted', 'The judge model sorts each subagent into one task. The default target is Keep on Claude: only set a target for tasks you have seen judged correctly.')),
      h('div.task-table', h('div.task-row.task-th', h('div', 'Task'), h('div', 'Target'), h('div')), rows),
      h('p.hub-foot', 'ⓘ If the target model fails, or the subagent conversation is too long, the turn runs on Claude. Targets at other providers are only saved for now — turns keep running on Claude until protocol translation lands.'),
    );
  },

  async setTask(id, patch) {
    if (await this.save(() => window.menorah.hubRouterSave({ tasks: { [id]: patch } }))) this.render();
  },

  pickClaude(t) {
    const cur = this.st.router.tasks[t.id]?.claude || '';
    return modal((d, close) => {
      const sel = h('select', h('option', { value: '' }, 'Keep the model Claude Code picks'),
        [...new Set([...this.st.claudeModels, cur].filter(Boolean))].map((m) => h('option', { value: m, selected: m === cur }, m)));
      d.append(h('h3', `Claude model · ${t.name}`),
        h('p', 'Turns of subagents judged into this task are sent with this model. If Anthropic rejects it, the turn is resent with the model Claude Code picked.'),
        h('label', 'Model'), sel,
        h('div.actions', h('button', { onclick: () => close() }, 'Cancel'), h('button.primary', { onclick: () => { close(); this.setTask(t.id, { claude: sel.value || null }); } }, 'Save')));
    });
  },

  assignTarget(t) {
    const provs = this.st.providers.filter((p) => !p.judgeOnly && p.ready);
    const cur = this.st.router.tasks[t.id]?.target;
    if (!provs.length) {
      return confirmBox('No provider yet', 'Add a provider (OpenRouter, OpenAI, Gemini, DeepSeek or your own server) under Providers first.', 'Open Providers')
        .then((ok) => ok && this.go('providers'));
    }
    return modal((d, close) => {
      const sel = h('select', provs.map((p) => h('option', { value: p.id, selected: cur?.provider === p.id }, this.providerName(p))));
      const model = h('input.mono', { type: 'text', list: 'hub-target-models', spellcheck: false });
      const list = h('datalist#hub-target-models');
      const sync = (keep) => {
        const p = provs.find((x) => x.id === sel.value);
        if (!keep) model.value = p.model;
        list.replaceChildren(...p.models.map((m) => h('option', { value: m })));
      };
      model.value = cur?.model || '';
      sel.addEventListener('change', () => sync(false));
      sync(!!cur);
      d.append(h('h3', `Set target · ${t.name}`),
        h('p', 'Save the provider and target model for this task. This version does not translate the Anthropic ↔ OpenAI protocol yet, so turns still run on Claude; the Flow chart in Statistics shows how tasks are judged so you can decide.'),
        h('label', 'Provider'), sel, h('label', 'Model'), model, list,
        h('div.actions', h('button', { onclick: () => close() }, 'Cancel'),
          h('button.primary', { onclick: () => { if (!model.value.trim()) return; close(); this.setTask(t.id, { target: { provider: sel.value, model: model.value.trim() } }); } }, 'Set')));
    });
  },

  // ─── Usage: Statistics (Luồng đi) ─────────────────────────────────────
  // Bộ lọc một hàng ở trên cùng, áp cho cả ô số liệu lẫn biểu đồ Luồng đi bên dưới.
  statsPage() {
    const tabs = [['n', 'Turns'], ['tokens', 'Tokens'], ['cost', 'Cost']];
    const periods = [[1, 'Today'], [7, '7 days'], [30, '30 days'], [0, 'All']];
    return [
      this.pageHead('Statistics', 'Where Claude Code turns, tokens and estimated cost went. Turns are recorded when they go through the router\'s proxy.'),
      h('div.stat-filters',
        h('div.hub-tabs', { role: 'group', 'aria-label': 'Period' }, periods.map(([d, l]) => h('button', { class: d === this.days ? 'on' : null, onclick: (e) => { this.days = d; this.pickTab(e.currentTarget); this.loadReport(); } }, l))),
        h('select#flow-project', { title: 'Filter by project', onchange: (e) => { this.project = e.target.value; this.loadReport(); } }),
        h('div.stat-actions',
          h('button.ghost', { onclick: () => this.loadReport() }, icon('restart'), 'Reload'),
          h('button.ghost', { onclick: async () => {
            if (!(await confirmBox('Delete usage data?', 'Deletes every turn recorded in usage.db on this machine.', 'Delete', true))) return;
            await window.menorah.hubReportClear(); this.loadReport();
          } }, 'Delete data')),
      ),
      h('div#stat-body',
        h('div#stat-kpis'),
        h('section.hub-card',
          h('div.hub-card-head.row',
            h('div', h('h2', 'Flow'),
              h('p.muted', 'Every Claude Code turn flows through a router (or the task table), into a task, then to the model that answered. Thicker bands mean more. Judge turns get one extra column: the task the judge picked. The router is recorded with each turn, so reassigning a project does not change past numbers.')),
            h('div.hub-tabs', { role: 'group', 'aria-label': 'Measure' }, tabs.map(([k, l]) => h('button', { class: k === this.metric ? 'on' : null, onclick: (e) => { this.metric = k; this.pickTab(e.currentTarget); this.drawFlow(); } }, l))),
          ),
          h('div#flow-chart.flow-chart'),
          h('div.flow-legend',
            h('span', h('i.sw.claude'), 'Answered by Claude'), h('span', h('i.sw.prov'), 'Answered by another provider'), h('span', h('i.sw.none'), NOT_RECORDED)),
        ),
      ),
    ];
  },

  // Tải lại báo cáo theo bộ lọc. Trong lúc chờ, số liệu cũ mờ đi chứ không bị xóa (không nhảy layout);
  // lần tải cũ về sau lần mới thì bỏ.
  async loadReport() {
    const seq = ++this.reportSeq;
    $('#stat-body')?.classList.add('busy');
    let rep;
    try { rep = await window.menorah.hubReport(this.days, this.project); } catch (e) { rep = { error: errText(e) }; }
    if (seq !== this.reportSeq) return;
    this.report = rep;
    $('#stat-body')?.classList.remove('busy');
    this.drawFlow();
  },

  // Bộ lọc project: mọi project của workspace, cộng project đã xóa / lượt cũ chưa ghi project nếu có số liệu.
  fillProjectFilter() {
    const sel = $('#flow-project');
    if (!sel) return;
    const counts = new Map((this.report.projects || []).map((x) => [x.project ?? '-', x.n]));
    const ids = [...new Set([...this.st.projects.map((p) => p.id), ...counts.keys(), ...(this.project ? [this.project] : [])])];
    const all = [...counts.values()].reduce((a, b) => a + b, 0);
    sel.replaceChildren(h('option', { value: '' }, `All projects · ${fmtInt(all)}`),
      ...ids.map((id) => h('option', { value: id, selected: id === this.project }, `${this.projectName(id)} · ${fmtInt(counts.get(id) || 0)}`)));
  },

  // Mỗi lượt là một đường qua các cột; cùng cặp nút kề nhau + cùng loại trả lời thì gộp thành một dòng.
  flowPaths() {
    const out = [];
    for (const f of this.report.flows || []) {
      const v = this.metric === 'n' ? f.n : this.metric === 'tokens' ? f.tokens || 0 : f.cost || 0;
      if (!(v > 0)) continue;
      const kind = !f.router ? 'none' : f.provider === 'anthropic' ? 'claude' : 'prov';
      // Lượt của sub agent đặt tên: cột task là tên người dùng đặt, không tra bảng task, không có cột chấm.
      const named = f.router === 'agents';
      const nodes = ['Claude Code', HUB_ROUTER_LABEL[f.router] || NOT_RECORDED,
        !f.router ? NOT_RECORDED : named ? f.task || 'Unnamed sub agent' : this.taskName(f.task), f.model || 'unknown model'];
      if (f.task === 'judge' && !named) nodes.push(f.judged ? this.taskName(f.judged) : 'No task picked');
      out.push({ nodes, kind, v });
    }
    return out;
  },

  drawFlow() {
    const host = $('#flow-chart');
    if (!host || !this.report) return;
    host.innerHTML = '';
    this.fillProjectFilter();
    const kpis = $('#stat-kpis');
    if (this.report.error) { kpis?.replaceChildren(); host.append(h('div.flow-empty', this.report.error)); return; }
    kpis?.replaceChildren(this.kpis(this.report, true));
    const paths = this.flowPaths();
    if (!paths.length) {
      host.append(h('div.flow-empty', this.st.router.enabled ? 'No turns in this period. Open (or reopen) a Claude Code session on the canvas of a project with a router to start recording.' : 'No data yet. Turn on the Inference Router, then open a Claude Code session on a project\'s canvas. Projects use the default router unless you pick another under Projects.'));
      return;
    }
    const fmt = this.metric === 'n' ? fmtInt : this.metric === 'tokens' ? fmtTok : fmtUsd;

    // Nút theo cột, giá trị nút = tổng dòng đi qua.
    const cols = [[], [], [], [], []];
    const nodeMap = new Map();
    const links = new Map();
    for (const p of paths) {
      p.nodes.forEach((name, c) => {
        const id = `${c}\u0000${name}`;
        let n = nodeMap.get(id);
        if (!n) { n = { id, name, c, v: 0, kinds: {}, out: [], in: [] }; nodeMap.set(id, n); cols[c].push(n); }
        n.v += p.v;
        n.kinds[p.kind] = (n.kinds[p.kind] || 0) + p.v;
        if (c > 0) {
          const lid = `${p.nodes[c - 1]}\u0000${c}\u0000${name}\u0000${p.kind}`;
          let l = links.get(lid);
          if (!l) { l = { s: nodeMap.get(`${c - 1}\u0000${p.nodes[c - 1]}`), t: n, kind: p.kind, v: 0 }; links.set(lid, l); l.s.out.push(l); n.in.push(l); }
          l.v += p.v;
        }
      });
    }
    const used = cols.filter((c) => c.length);
    const total = used[0].reduce((a, n) => a + n.v, 0);
    for (const c of used) c.sort((a, b) => b.v - a.v);

    // Độ dày theo giá trị; mỗi nút chừa ít nhất một ô cho hai dòng nhãn. Cột sau đặt nút gần trọng
    // tâm các dòng vào rồi đẩy xuống cho khỏi chồng — ít bắt chéo, cột nhỏ (lượt chấm) nằm cạnh nguồn.
    const W = Math.max(720, host.clientWidth || 900);
    const pad = 8, nodeW = 10, labelW = 160, top = 26, slot = 30;
    const k = 380 / total;
    const colX = (i) => 4 + i * ((W - labelW - nodeW - 8) / Math.max(1, used.length - 1));
    let bottom = 0;
    used.forEach((c, i) => {
      for (const n of c) {
        n.h = Math.max(2, n.v * k);
        const w = n.in.reduce((a, l) => a + l.v, 0);
        n.ideal = i === 0 ? 0 : n.in.reduce((a, l) => a + l.v * (l.s.y + l.s.h / 2), 0) / w - n.h / 2;
      }
      if (i > 0) c.sort((a, b) => a.ideal - b.ideal || b.v - a.v);
      let y = top;
      for (const n of c) { n.x = colX(i); n.y = Math.max(y, i === 0 ? top : n.ideal); y = n.y + Math.max(n.h, slot) + pad; }
      bottom = Math.max(bottom, y);
    });
    const H = bottom - top;
    // Dòng xếp theo vị trí nút ở đầu kia để ít bắt chéo.
    for (const n of nodeMap.values()) {
      n.out.sort((a, b) => a.t.y - b.t.y || (a.kind < b.kind ? -1 : 1));
      n.in.sort((a, b) => a.s.y - b.s.y || (a.kind < b.kind ? -1 : 1));
      let o = n.y; for (const l of n.out) { l.sy = o + (l.v * k) / 2; o += l.v * k; }
      let q = n.y; for (const l of n.in) { l.ty = q + (l.v * k) / 2; q += l.v * k; }
    }

    const NS = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(NS, 'svg');
    svg.setAttribute('class', 'flow-svg');
    svg.setAttribute('width', W); svg.setAttribute('height', H + top + 10);
    svg.setAttribute('role', 'img');
    svg.setAttribute('aria-label', `Flow: ${fmt(total)} from Claude Code`);
    const el = (tag, attrs, text) => { const e = document.createElementNS(NS, tag); for (const [a, b] of Object.entries(attrs)) e.setAttribute(a, b); if (text != null) e.textContent = text; return e; };
    const tip = $('#flow-tip') || document.body.appendChild(h('div#flow-tip.flow-tip', { hidden: true }));
    const showTip = (ev, text) => { tip.textContent = text; tip.hidden = false; tip.style.left = `${ev.clientX + 12}px`; tip.style.top = `${ev.clientY + 12}px`; };
    const hideTip = () => { tip.hidden = true; };

    ['Source', 'Router', 'Task', 'Answering model', 'Task the judge picked'].slice(0, used.length).forEach((t, i) => {
      svg.append(el('text', { x: colX(i), y: 12, class: 'flow-col' }, t));
    });
    const gl = el('g', {});
    for (const l of links.values()) {
      const x0 = l.s.x + nodeW, x1 = l.t.x, mx = (x0 + x1) / 2;
      const p = el('path', { d: `M${x0},${l.sy} C${mx},${l.sy} ${mx},${l.ty} ${x1},${l.ty}`, class: `flow-link ${l.kind}`, 'stroke-width': Math.max(1, l.v * k) });
      p.addEventListener('mousemove', (ev) => showTip(ev, `${l.s.name} → ${l.t.name}: ${fmt(l.v)} · ${fmtPct(l.v / total)}`));
      p.addEventListener('mouseleave', hideTip);
      gl.append(p);
    }
    svg.append(gl);
    for (const n of nodeMap.values()) {
      const main = Object.entries(n.kinds).sort((a, b) => b[1] - a[1])[0][0];
      const r = el('rect', { x: n.x, y: n.y, width: nodeW, height: n.h, rx: 2, class: `flow-node ${n.c === 0 ? 'src' : main}` });
      r.addEventListener('mousemove', (ev) => showTip(ev, `${n.name}: ${fmt(n.v)} · ${fmtPct(n.v / total)}`));
      r.addEventListener('mouseleave', hideTip);
      svg.append(r);
      const tx = n.x + nodeW + 6, cy = n.y + n.h / 2;
      const label = el('text', { x: tx, y: cy - 2, class: 'flow-lbl' }, n.name.length > 26 ? `${n.name.slice(0, 24)}…` : n.name);
      const sub = el('text', { x: tx, y: cy + 11, class: 'flow-sub' }, `${fmt(n.v)} · ${fmtPct(n.v / total)}`);
      svg.append(label, sub);
    }
    host.append(svg);
  },

  // ─── Monitor ───────────────────────────────────────────────────────────
  // CPU / RAM từng agent đang chạy (cả cây tiến trình: agent, build, test, server…). Hỏi lại mỗi
  // 1,5 giây khi trang đang hiện; rời trang hay chuyển view thì tự dừng. Chỉ vẽ lại phần thân,
  // không vẽ lại cả AI Hub, để giữ chỗ cuộn và các dòng đang mở.
  monitorPage() {
    const body = h('div.mon-body', h('div.hub-card.muted', 'Measuring…'));
    const paint = () => body.replaceChildren(...this.monBody(this.mon.data, paint));
    const tick = async () => {
      if (this.section !== 'monitor' || $('#view-hub').hidden || !body.isConnected) { clearInterval(this.mon.timer); this.mon.timer = 0; return; }
      try { this.mon.data = await window.menorah.agentUsage(); }
      catch (e) { body.replaceChildren(h('div.hub-warn', `Usage is unavailable: ${errText(e)}`)); return; }
      if (body.isConnected) paint();
    };
    clearInterval(this.mon.timer);
    this.mon.timer = setInterval(tick, 1500);
    if (this.mon.data) paint();
    queueMicrotask(tick);   // sau khi trang đã gắn vào view (isConnected)
    return [
      h('header.hub-head', h('h1', 'Monitor'),
        h('p.muted', 'CPU and RAM used by each running agent and terminal, counting everything it started — builds, tests, dev servers. Updated every 1.5 seconds. 100% CPU = one full core.')),
      body,
    ];
  },

  monBody(d, repaint) {
    const num = (n, dg = 1) => n.toLocaleString('en-US', { maximumFractionDigits: dg });
    const cpuTxt = (c) => `${num(c * 100, c < 0.1 ? 1 : 0)}%`;
    const ramTxt = (mb) => (mb >= 1024 ? `${num(mb / 1024)} GB` : `${num(mb, 0)} MB`);
    const ago = (ms) => {
      const s = Math.max(0, (Date.now() - ms) / 1000);
      return s < 60 ? `${Math.floor(s)}s` : s < 3600 ? `${Math.floor(s / 60)}m`
        : s < 86400 ? `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m` : `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
    };
    const tile = (label, value, sub) => h('div.kpi', h('span', label), h('b', value), sub && h('small', { title: sub }, sub));
    if (!d.measured) return [h('div.hub-warn', 'Per-agent CPU and RAM are not measured on Windows yet.')];
    const list = [...d.sessions].sort((a, b) => (this.mon.sort === 'ram' ? b.ramMb - a.ramMb : b.cpu - a.cpu || b.ramMb - a.ramMb));
    const totalGb = d.totalMb / 1024;
    const out = [h('div.hub-kpis',
      tile('Running', fmtInt(list.length), `${fmtInt(d.procs)} processes`),
      tile('CPU', cpuTxt(d.cpu), `${num(d.cpu)} of ${d.cores} cores${d.duty < 1 ? ` · throttled to ${Math.round(d.duty * 100)}%` : ''}`),
      tile('RAM', ramTxt(d.ramMb), totalGb ? `${fmtPct(d.ramMb / d.totalMb)} of ${num(totalGb, 0)} GB` : null))];
    if (!list.length) return [...out, h('div.hub-card.ov-empty.muted', 'No agent or terminal is running. Start one on the canvas and it shows up here.')];

    // Thanh: CPU theo tổng số nhân, RAM theo RAM máy — cùng thước cho mọi dòng. Cam = nặng (≥ 1 nhân, ≥ 15% RAM).
    const bar = (v, max, txt, hot) => h('span.mon-meter', h('b', txt), h(hot ? 'i.mon-bar.hot' : 'i.mon-bar', { style: `--w:${Math.min(1, max ? v / max : 0)}` }));
    const sortBtn = (key, label) => h(this.mon.sort === key ? 'button.mon-sort.on' : 'button.mon-sort',
      { onclick: () => { this.mon.sort = key; repaint(); } }, label);
    const rows = list.map((s) => {
      const open = this.mon.open.has(s.nodeId);
      const name = s.title || (s.tray ? 'Git terminal' : AGENTS[s.agent]?.label || 'Terminal');
      const where = s.tray ? s.cwd : [s.projectName, s.canvasName].filter(Boolean).join(' › ');
      const toggle = () => { if (open) this.mon.open.delete(s.nodeId); else this.mon.open.add(s.nodeId); repaint(); };
      const row = h('div.mon-row', { role: 'row', onclick: toggle, title: open ? 'Hide processes' : 'Show the heaviest processes' },
        h('span.mon-name', { role: 'cell' },
          h(open ? 'span.rt-chev.open' : 'span.rt-chev', icon('chev')),
          h(`span.agent-mark.${s.agent in AGENTS ? s.agent : 'shell'}`, AGENTS[s.agent]?.mark || '$'),
          h('span.mon-title', h('b', name), h('small.muted', { title: s.cwd }, where || s.cwd))),
        h('span', { role: 'cell' }, bar(s.cpu, d.cores, cpuTxt(s.cpu), s.cpu >= 1)),
        h('span', { role: 'cell' }, bar(s.ramMb, d.totalMb, ramTxt(s.ramMb), d.totalMb > 0 && s.ramMb / d.totalMb >= 0.15)),
        h('span.mon-num', { role: 'cell' }, fmtInt(s.procs)),
        h('span.mon-num', { role: 'cell' }, ago(s.startedAt)),
        h('span.mon-go', { role: 'cell' }, s.canvasId && h('button.ghost', {
          title: 'Open on the canvas', onclick: (e) => { e.stopPropagation(); app.goNode(s.projectId, s.nodeId, s.canvasId); },
        }, icon('external'))));
      if (!open) return row;
      return [row, h('div.mon-procs',
        h('div.mon-proc.mon-th', h('span', 'Process'), h('span', 'PID'), h('span', 'CPU'), h('span', 'RAM')),
        s.top.map((p) => h('div.mon-proc',
          h('span.mono', { title: p.name }, p.name), h('span.mono.muted', String(p.pid)), h('span', cpuTxt(p.cpu)), h('span', ramTxt(p.ramMb)))),
        s.procs > s.top.length && h('div.mon-more.muted', `+ ${fmtInt(s.procs - s.top.length)} lighter processes`))];
    });
    return [...out, h('section.hub-card.mon-card',
      h('div.mon-list', { role: 'table', 'aria-label': 'CPU and RAM by agent' },
        h('div.mon-row.mon-th', { role: 'row' },
          h('span', { role: 'columnheader' }, 'Agent'),
          h('span', { role: 'columnheader' }, sortBtn('cpu', 'CPU')),
          h('span', { role: 'columnheader' }, sortBtn('ram', 'RAM')),
          h('span.mon-num', { role: 'columnheader' }, 'Processes'),
          h('span.mon-num', { role: 'columnheader' }, 'Uptime'),
          h('span', { role: 'columnheader' })),
        rows))];
  },
};

window.addEventListener('resize', debounce(() => { if (!$('#view-hub')?.hidden && AIHub.section === 'stats') AIHub.drawFlow(); }, 150));
