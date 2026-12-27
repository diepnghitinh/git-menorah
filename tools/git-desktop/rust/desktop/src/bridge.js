// Bridge between the app pages (menorah://app) and the Rust core. Injected by Tauri as an
// initialization script, into the main frame only — the Git / Review iframes never see it.
// It exposes the same `window.menorah` / `window.notch` API the Electron preload did, so the
// pages do not care which shell runs them.
(() => {
  if (window.top !== window || window.menorah || window.notch) return;
  if (location.protocol !== 'menorah:' && location.hostname !== 'menorah.app') return;

  const core = () => window.__TAURI_INTERNALS__;
  const fail = (e) => { throw new Error(typeof e === 'string' ? e : (e && e.message) || String(e)); };
  const call = (ch, ...args) => core().invoke('ws', { ch, args }).catch(fail);

  // Fire-and-forget messages (keystrokes, resize…) must arrive in the order they were sent:
  // one batch is in flight at a time, the rest wait their turn.
  const queue = [];
  let busy = false;
  const pump = async () => {
    busy = true;
    while (queue.length) {
      const items = queue.splice(0);
      try { await core().invoke('ws_send', { items }); } catch {}
    }
    busy = false;
  };
  const send = (ch, ...args) => { queue.push([ch, args]); if (!busy) pump(); };

  const listeners = (ch) => (fn) => {
    let off = null, dead = false;
    // Listen on this window only: a plain `event.listen` also hears what was sent to other windows.
    window.__TAURI__.webviewWindow.getCurrentWebviewWindow().listen(ch, (e) => fn(e.payload)).then((u) => { if (dead) u(); else off = u; });
    return () => { dead = true; if (off) off(); };
  };

  let zoom = Number(window.__MENORAH_ZOOM__) || 1;

  if (location.pathname === '/notch.html') {
    window.notch = {
      geo: () => call('notch:geo'),
      list: () => call('notch:list'),
      mode: (m, h) => send('notch:mode', m, h),
      go: (it) => send('notch:go', it),
      onGeo: listeners('notch:geo'),
      onWake: listeners('notch:wake'),
      onHover: listeners('notch:hover'),
      zoomFactor: () => 1,
    };
    return;
  }

  const b64 = (bytes) => {
    let s = '';
    for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    return btoa(s);
  };

  window.menorah = {
    info: () => call('info'),

    projects: () => call('projects'),
    addProject: (dir) => call('project-add', dir),
    removeProject: (id) => call('project-remove', id),
    openProject: (id) => call('project-open', id),
    openCanvas: (projectId, canvasId) => call('canvas-open', projectId, canvasId),
    addCanvas: (projectId, opts) => call('canvas-add', projectId, opts),
    repos: () => call('repos'),
    renameCanvas: (projectId, canvasId, name) => call('canvas-rename', projectId, canvasId, name),
    removeCanvas: (projectId, canvasId) => call('canvas-remove', projectId, canvasId),
    saveCanvas: (projectId, canvasId, doc) => call('canvas-save', projectId, canvasId, doc),

    ptyStart: (opts) => call('pty-start', opts),
    ptyState: (ids) => call('pty-state', ids),
    ptyWrite: (nodeId, data) => send('pty-write', nodeId, data),
    ptyResize: (nodeId, cols, rows) => send('pty-resize', nodeId, cols, rows),
    ptyKill: (nodeId) => call('pty-kill', nodeId),
    ptyDetach: (nodeId) => send('pty-detach', nodeId),
    ptyAutoAccept: (nodeId, on) => send('pty-auto', nodeId, !!on),
    onPtyAutoAccepted: listeners('ws:pty-auto-accepted'),
    onPtyData: listeners('ws:pty-data'),
    onPtyExit: listeners('ws:pty-exit'),
    onPtySession: listeners('ws:pty-session'),

    chatRead: (q) => call('chat-read', q),
    subagents: (list) => call('subagents', list),
    agentChildren: (list) => call('agent-children', list),
    subagentRead: (q) => call('subagent-read', q),
    cache: () => call('cache'),

    // The webview does not reveal the path of a dropped / pasted file. `nativePaths` asks the OS
    // pasteboard instead ('drag' right after a drop, 'clipboard' for a paste, 'hover' while a
    // file drag is over the window — files that vanish after the drop are copied at that point).
    pathOf: () => '',
    nativePaths: (kind) => call('native-paths', ['clipboard', 'hover'].includes(kind) ? kind : 'drag'),
    stash: (paths) => call('file-stash', paths),
    saveFile: (bytes, name) => call('file-save', b64(bytes), name),
    clipboardImage: () => call('clipboard-image'),
    shots: () => call('shots'),
    thumb: (p, max) => call('thumb', p, max),
    reveal: (p) => call('reveal', p),
    openLink: (text, cwd) => call('open-link', text, cwd || ''),

    agents: () => call('agents'),
    agentUsage: () => call('agent-usage'),
    sessionStatus: () => call('session-status'),
    onSessionStatus: listeners('ws:session-status'),
    canvasStats: (projectId) => call('canvas-stats', projectId),
    winDrag: (phase) => send('win-drag', phase),
    winZoom: () => send('win-zoom'),
    setTheme: (mode) => send('theme', mode),
    onTheme: listeners('ws:theme'),
    zoomFactor: () => zoom,

    vnIme: () => call('vn-ime'),
    secureInput: (on) => send('secure-input', !!on),

    limits: () => call('limits'),
    setLimits: (l) => call('limits-set', l),
    onLimitAlert: listeners('ws:limit-alert'),

    accounts: () => call('accounts'),
    accountsOp: (body) => call('accounts-op', body),
    clone: (body) => call('clone', body),
    cloneStatus: (job) => call('clone-status', job),
    pickDir: (opts) => call('pick-dir', opts),

    hub: () => call('hub-state'),
    hubProviderSave: (x) => call('hub-provider-save', x),
    hubProviderTest: (id) => call('hub-provider-test', id),
    hubProviderRemove: (id) => call('hub-provider-remove', id),
    hubRouterSave: (x) => call('hub-router-save', x),
    hubAgentNames: (project) => call('hub-agent-names', project),
    hubReport: (days, project) => call('hub-report', days, project),
    hubReportClear: () => call('hub-report-clear'),
    hubUsage: (session) => call('hub-usage', session),
    hubClaudeInstall: () => call('hub-claude-install'),
    hubClaudeRestore: () => call('hub-claude-restore'),
    hubHookInstall: () => call('hub-hook-install'),
    hubHookRemove: () => call('hub-hook-remove'),
    hubJudgeTest: (prompt, router) => call('hub-judge-test', prompt, router),

    remote: () => call('remote-state'),
    remoteSet: (x) => call('remote-set', x),
    remoteRotate: () => call('remote-rotate'),

    // GitMenorah 2.0 — agents as first-class records (workspace/agents.json), owned by the core.
    agentList: () => call('agent-list'),
    agentCreate: (opts) => call('agent-create', opts),
    agentUpdate: (id, patch) => call('agent-update', id, patch),
    agentStart: (id, size) => call('agent-start', id, size || null),
    agentStop: (id) => call('agent-stop', id),
    agentSend: (id, text) => call('agent-send', id, text),
    agentPlan: (id, opts) => call('agent-plan', id, opts || null),
    agentArchive: (id, opts) => call('agent-archive', id, opts),
    agentRestore: (id, patch) => call('agent-restore', id, patch),
    agentClean: (id, opts) => call('agent-clean', id, opts || null),
    agentRemove: (id) => call('agent-remove', id),
    onAgents: listeners('ws:agents'),
    gitApi: (path, body) => call('git-api', path, body),
    notify: (x) => send('notify', x),

    onCommand: listeners('ws:command'),
  };

  window.__TAURI__.webviewWindow.getCurrentWebviewWindow().listen('ws:zoom', (e) => {
    zoom = Number(e.payload) || 1;
    window.dispatchEvent(new Event('resize'));
  });

  // Electron honoured `-webkit-app-region: drag`; here the same regions are dragged by hand.
  // Add class `drag` (or `data-drag`) to a region, `no-drag` to opt a child out.
  const NO_DRAG = 'button,input,textarea,select,a,label,[contenteditable],.ctab,.no-drag,[data-no-drag]';
  const DRAG = '#canvas-head,.canvas-bar,#rail,.drag,[data-drag]';
  window.addEventListener('mousedown', (e) => {
    if (e.button !== 0 || e.defaultPrevented) return;
    const t = e.target;
    if (!t || !t.closest || t.closest(NO_DRAG) || !t.closest(DRAG)) return;
    if (document.querySelector('.menu:not([hidden]), #modal:not([hidden])')) return;
    if (e.detail === 2) send('win-zoom'); else send('win-drag', 'start');
  });
})();
