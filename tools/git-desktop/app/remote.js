// Trang web cho điện thoại / máy khác trong LAN: xem các agent đang chạy trên máy chạy GitMenorah, đọc Chat,
// xem terminal và gõ vào. Chạy trong trình duyệt thường (không có Electron): dùng lại util.js và chat.js của
// app; mọi thứ cần tiến trình chính đi qua API của workspace/remote.cjs (giao thức mô tả ở đầu file đó).
// Cố ý KHÔNG khai báo biến toàn cục `app`: chat.js dựa vào đó để biết nó nằm ngoài app (nút Review chỉ chép đường dẫn).
'use strict';

(() => {
  const TOKEN_KEY = 'menorah-remote-token';
  const FONT = 'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, monospace';
  const XTERM_THEME = {
    background: '#11151c', foreground: '#d7dde6', cursor: '#d7dde6', cursorAccent: '#11151c', selectionBackground: '#33415a',
    black: '#1b2330', red: '#f2707a', green: '#4cc38a', yellow: '#e0a83a', blue: '#4c8dff', magenta: '#c38cf2', cyan: '#4cc3c3', white: '#d7dde6',
    brightBlack: '#6b7585', brightRed: '#ff8f97', brightGreen: '#6fdca6', brightYellow: '#f2c46a', brightBlue: '#7aabff', brightMagenta: '#d6aaf7', brightCyan: '#7adada', brightWhite: '#ffffff',
  };
  const AGENT = { claude: ['C', 'Claude Code'], codex: ['X', 'Codex'], shell: ['$', 'Terminal'] };
  const STATUS = { running: 'Running', idle: 'Waiting', stopped: 'Stopped' };
  const RANK = { running: 0, idle: 1, stopped: 2 };
  const POLL_MS = 2000;       // làm tươi danh sách agent
  const SILENT_MS = 45000;    // luồng terminal im quá lâu (server ping mỗi 20 giây) = đứt
  const SEND_CHUNK = 8000;    // server nhận tối đa 48K ký tự mỗi lần; JSON escape có thể phình ×6
  const HAS_TERM = typeof Terminal === 'function';
  const COARSE = matchMedia('(pointer: coarse)').matches;

  const agentOf = (a) => AGENT[a] || AGENT.shell;
  const statusOf = (s) => (STATUS[s] ? s : 'stopped');
  const leaf = (p) => String(p || '').replace(/[\\/]+$/, '').split(/[\\/]/).pop();
  const pause = (ms, signal) => new Promise((done) => {
    const t = setTimeout(done, ms);
    signal?.addEventListener('abort', () => { clearTimeout(t); done(); }, { once: true });
  });

  // ── Mã liên kết ──
  // Mã QR mở trang này với #t=<mã>. Cất vào localStorage rồi xoá khỏi thanh địa chỉ để khỏi lộ khi chụp màn hình.
  const stored = {
    get() { try { return localStorage.getItem(TOKEN_KEY) || ''; } catch { return ''; } },
    set(v) { try { if (v) localStorage.setItem(TOKEN_KEY, v); else localStorage.removeItem(TOKEN_KEY); } catch {} },
  };
  function takeLink() {
    const m = /[#&]t=([0-9a-f]{32})(?![0-9a-f])/.exec(location.hash);
    if (location.hash) history.replaceState(history.state, '', location.pathname + location.search);
    return m ? m[1] : '';
  }
  let token = stored.get();
  { const t = takeLink(); if (t) { token = t; stored.set(t); } }

  // ── Thay cho những gì Electron cung cấp ──
  // chat.js gọi window.menorah.*: chỉ việc đọc transcript đi qua API; tệp đính kèm thì trang này không có.
  window.menorah = {
    chatRead: (q) => api(`/api/chat?nodeId=${encodeURIComponent(q.nodeId)}&offset=${+q.offset || 0}`),
    pathOf: () => '',
    thumb: async () => null,
    clipboardImage: async () => null,
    saveFile: async () => { toast('Attaching files only works in the desktop app.'); return ''; },
    stash: async () => [],
  };

  // navigator.clipboard chỉ có trên HTTPS / localhost, còn trang này chạy HTTP thường trong LAN → chép bằng execCommand.
  window.copyText = async (text, what = 'Text') => {
    const s = String(text);
    let ok = false;
    if (window.isSecureContext && navigator.clipboard?.writeText) {
      try { await navigator.clipboard.writeText(s); ok = true; } catch {}
    }
    if (!ok) {
      const t = document.createElement('textarea');
      t.value = s; t.style.cssText = 'position:fixed;top:0;left:0;width:1px;height:1px;opacity:0;font-size:16px';
      document.body.append(t);
      t.focus(); t.select(); t.setSelectionRange(0, s.length);
      try { ok = document.execCommand('copy'); } catch {}
      t.remove();
    }
    if (ok) toast(`${what} copied`, 1600); else toast('Could not copy — select the text and copy it by hand.');
  };

  // ── Gọi API ──
  class ApiError extends Error { constructor(status, message) { super(message); this.status = status; } }
  const bearer = () => ({ authorization: `Bearer ${token}` });
  const apiError = async (res) => new ApiError(res.status, (await res.json().catch(() => ({}))).error || `Error ${res.status}`);

  const banner = h('div.rm-banner', { hidden: true }, icon('cloud'), "Can't reach your computer — retrying…");
  const screen = h('div.rm-screen');
  $('#rm-root').append(banner, screen);
  const online = (v) => { banner.hidden = v; };

  async function api(path, { method = 'GET', body } = {}) {
    if (!token) throw new ApiError(401, 'Unauthorized');   // đừng gửi mã rỗng: server tính là một lần thử sai
    const sent = token;
    let res;
    try {
      res = await fetch(path, { method, cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer',
        headers: body ? { ...bearer(), 'content-type': 'application/json' } : bearer(), body: body && JSON.stringify(body) });
    } catch (e) { online(false); throw e; }
    online(true);
    if (res.status === 401) { unlink(sent); throw new ApiError(401, 'Unauthorized'); }
    if (!res.ok) {
      const e = await apiError(res);
      if (res.status === 429) toast(e.message);
      throw e;
    }
    return res.json();
  }

  // Luồng NDJSON của một terminal: gọi on(msg) cho từng dòng, trả khi server đóng luồng. Ném lỗi khi đứt.
  async function readTerm(nodeId, signal, on) {
    if (!token) throw new ApiError(401, 'Unauthorized');
    const sent = token;
    let dog = 0, reader;
    try {
      const res = await fetch(`/api/term?nodeId=${encodeURIComponent(nodeId)}`, { headers: bearer(), signal, cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer' });
      online(true);
      if (res.status === 401) { unlink(sent); throw new ApiError(401, 'Unauthorized'); }
      if (!res.ok) throw await apiError(res);
      reader = res.body.getReader();
      const dec = new TextDecoder();
      let buf = '';
      const arm = () => { clearTimeout(dog); dog = setTimeout(() => reader.cancel().catch(() => {}), SILENT_MS); };
      arm();
      for (;;) {
        const { done, value } = await reader.read();
        if (done) return;
        arm();
        buf += dec.decode(value, { stream: true });
        for (let i; (i = buf.indexOf('\n')) >= 0;) {
          const line = buf.slice(0, i);
          buf = buf.slice(i + 1);
          if (!line) continue;
          let m;
          try { m = JSON.parse(line); } catch { continue; }
          on(m);
        }
      }
    } catch (e) {
      if (e.name !== 'AbortError' && !(e instanceof ApiError)) online(false);
      throw e;
    } finally { clearTimeout(dog); reader?.cancel().catch(() => {}); }
  }

  // Gõ vào agent: tuần tự (thứ tự phím là thứ tự đến PTY) và cắt nhỏ để không vượt giới hạn của server.
  let sendChain = Promise.resolve();
  function send(nodeId, data) {
    const parts = [];
    for (let i = 0; i < data.length;) {
      let j = Math.min(data.length, i + SEND_CHUNK);
      if (j < data.length && /[\udc00-\udfff]/.test(data[j])) j--;   // đừng cắt giữa cặp surrogate
      parts.push(data.slice(i, j));
      i = j;
    }
    let ok = true;
    for (const p of parts) sendChain = sendChain.then(async () => { if (ok) ok = await post(nodeId, p); });
    return sendChain;
  }

  async function post(nodeId, data) {
    try { await api('/api/input', { method: 'POST', body: { nodeId, data } }); return true; }
    catch (e) {
      if (e.status !== 401 && e.status !== 429) toast(e.status === 409 ? "This agent isn't running — start it on your computer." : "Couldn't send — check the connection to your computer.");
      return false;
    }
  }

  // ── Terminal ──
  // Hiện đúng cỡ PTY của máy chủ (trang này không đổi cỡ PTY — máy tính vẫn là chủ); chữ co theo bề ngang màn hình,
  // nhỏ nhất 9px, rộng hơn nữa thì cuộn ngang. Gõ trực tiếp vào terminal, hoặc dùng dải phím và ô lệnh bên dưới.
  class TermPane {
    constructor(nodeId) {
      this.nodeId = nodeId;
      this.size = { cols: 80, rows: 24 };
      this.opened = false;
      this.term = new Terminal({ fontFamily: FONT, fontSize: 12, lineHeight: 1.15, scrollback: 5000, allowProposedApi: true, theme: XTERM_THEME });
      try { this.term.loadAddon(new Unicode11Addon.Unicode11Addon()); this.term.unicode.activeVersion = '11'; } catch {}
      this.term.onData((d) => send(nodeId, d));
      this.host = h('div.rm-term-host');
      this.scroller = h('div.rm-term', this.host);
      this.note = h('div.rm-term-note', { hidden: true });
      this.input = h('input', { type: 'text', placeholder: 'Type a command', title: 'Send with nothing typed presses Enter', enterkeyhint: 'send',
        autocapitalize: 'off', autocomplete: 'off', autocorrect: 'off', spellcheck: 'false', 'aria-label': 'Command' });
      this.el = h('div.rm-termpane', this.note, this.scroller, this.keys(), this.command());
      this.ro = new ResizeObserver(() => { this.fit(); this.scroller.scrollTop = this.scroller.scrollHeight; });
      this.ro.observe(this.scroller);
    }

    keys() {
      const hold = (e) => e.preventDefault();   // bấm nút không cướp focus của ô gõ → bàn phím không đóng lại
      const key = (label, data, title) => h('button.rm-key', { type: 'button', title, onmousedown: hold, onclick: () => send(this.nodeId, data) }, label);
      const arrow = (label, c, title) => h('button.rm-key', { type: 'button', title, onmousedown: hold,
        onclick: () => send(this.nodeId, (this.term.modes.applicationCursorKeysMode ? '\x1bO' : '\x1b[') + c) }, label);
      return h('div.rm-keys', key('Esc', '\x1b', 'Escape'), key('Tab', '\t', 'Tab'), key('⇧Tab', '\x1b[Z', 'Shift+Tab'), key('^C', '\x03', 'Ctrl+C'),
        arrow('↑', 'A', 'Up'), arrow('↓', 'B', 'Down'), arrow('←', 'D', 'Left'), arrow('→', 'C', 'Right'), key('Enter', '\r', 'Enter'));
    }

    command() {
      return h('form.rm-cmd', { onsubmit: (e) => {
        e.preventDefault();
        const text = this.input.value;
        this.input.value = '';
        if (text) send(this.nodeId, text);
        setTimeout(() => send(this.nodeId, '\r'), text ? 80 : 0);   // chữ vào trước, Enter sau — như người gõ
      } }, this.input, h('button.primary', { type: 'submit' }, 'Send'));
    }

    // Tab Terminal hiện ra: xterm chỉ đo được chữ khi khung đang hiện, nên mở ở đây chứ không phải lúc dựng.
    show() {
      if (!this.opened) { this.term.open(this.host); this.opened = true; }
      this.fit();
      this.start();
    }

    hide() { this.stop(); }

    fit() {
      if (!this.opened || !this.scroller.clientWidth) return;
      const { cols, rows } = this.size;
      const fs = Math.max(9, Math.min(13, Math.floor(((this.scroller.clientWidth - 6) / (cols * 0.61)) * 2) / 2));
      if (this.term.options.fontSize !== fs) this.term.options.fontSize = fs;
      if (this.term.cols !== cols || this.term.rows !== rows) this.term.resize(cols, rows);
    }

    say(text) { this.note.textContent = text; this.note.hidden = !text; }

    on(m) {
      if (m.t === 'init') {
        this.size = { cols: m.cols > 0 ? m.cols : 80, rows: m.rows > 0 ? m.rows : 24 };
        this.say('');
        this.term.reset();
        this.fit();
        this.term.write(m.buffer || '', () => { this.scroller.scrollTop = this.scroller.scrollHeight; });
      } else if (m.t === 'data') this.term.write(m.data);
      else if (m.t === 'resize') {
        if (m.cols > 0 && m.rows > 0) { this.size = { cols: m.cols, rows: m.rows }; this.fit(); }
      } else if (m.t === 'exit') this.say(m.code < 0 ? 'Connection to the agent was lost.' : `Session ended${m.code ? ` (exit ${m.code})` : ''}.`);
    }

    // Một luồng cho tới khi tab ẩn / trang ẩn; đứt thì nối lại (1, 2, 4 … 10 giây). Mỗi lần nối server gửi lại
    // "init" kèm buffer nên không rơi và không thừa byte nào.
    start() {
      if (this.ctl) return;
      const ctl = (this.ctl = new AbortController());
      (async () => {
        let wait = 1000;
        while (!ctl.signal.aborted) {
          let got = false;
          try { await readTerm(this.nodeId, ctl.signal, (m) => { got = true; this.on(m); }); }
          catch (e) {
            if (ctl.signal.aborted || e.status === 401) return;
            if (e.status === 409) this.say('Not running — start this agent on your computer.');
          }
          if (ctl.signal.aborted) return;
          wait = got ? 1000 : Math.min(wait * 2, 10000);
          await pause(wait, ctl.signal);
        }
      })();
    }

    stop() { this.ctl?.abort(); this.ctl = null; }

    destroy() { this.stop(); this.ro.disconnect(); this.term.dispose(); }
  }

  // ── Màn hình một agent: Chat + Terminal ──
  class AgentView {
    constructor(a) {
      const [mark, label] = agentOf(a.agent);
      this.label = label;
      this.shell = a.agent === 'shell';
      this.tab = this.shell && HAS_TERM ? 'term' : 'chat';
      this.dot = h('span.status-dot');
      this.stateText = h('span');
      this.titleEl = h('b');
      this.chatEl = h('div.rm-pane', { hidden: true });
      this.termEl = h('div.rm-pane', { hidden: true });
      this.tabs = {};
      const tab = (key, text) => (this.tabs[key] = h('button.rm-tab', { type: 'button', onclick: () => this.setTab(key) }, text));
      this.el = h('div.rm-agent',
        h('header.rm-bar',
          h('button.rm-back.ghost', { type: 'button', title: 'Back to the list', 'aria-label': 'Back', onclick: back }, icon('chev')),
          h(`span.agent-mark.${a.agent in AGENT ? a.agent : 'shell'}`, mark),
          h('div.rm-title', this.titleEl, h('span.rm-st', this.dot, this.stateText))),
        this.shell || !HAS_TERM ? null : h('nav.rm-tabs', tab('chat', 'Chat'), tab('term', 'Terminal')),
        h('div.rm-body', this.chatEl, this.termEl));
      this.a = a;
    }

    // Gọi sau khi this.el đã nằm trong trang (xterm cần khung hiện ra mới đo được).
    mount() {
      const a = this.a;
      if (!this.shell) {
        this.chat = new ChatView({ id: a.nodeId, agent: a.agent, sessionId: a.sessionId, cwd: a.cwd, title: a.title },
          { write: (d) => send(a.nodeId, d), resume: null, onFocus: null, isWin: st.info?.platform === 'win32', onFiles: null, sizeKey: null, drop: false });
        // Điện thoại không có Shift+Enter: Enter xuống dòng, gửi bằng nút ➤ (chặn ở pha capture của khung soạn).
        if (COARSE) this.chat.composer.addEventListener('keydown', (e) => { if (e.key === 'Enter' && !e.isComposing) e.stopPropagation(); }, true);
        this.chatEl.append(this.chat.el);
      }
      if (HAS_TERM) { this.term = new TermPane(a.nodeId); this.termEl.append(this.term.el); }
      this.update(a);
      this.setTab(this.tab);
    }

    update(a) {
      this.a = a;
      this.titleEl.textContent = a.title || this.label;
      this.dot.className = `status-dot ${statusOf(a.status)}`;
      this.stateText.textContent = STATUS[a.status] || '';
      if (this.chat) { this.chat.setState(a.status); this.chat.input.placeholder = 'Message the agent'; }
    }

    setTab(tab) {
      this.tab = tab;
      for (const [k, b] of Object.entries(this.tabs)) b.classList.toggle('on', k === tab);
      this.chatEl.hidden = tab !== 'chat';
      this.termEl.hidden = tab !== 'term';
      this.sync(!document.hidden);
    }

    // Chạy đúng phần đang nhìn thấy: Chat poll mỗi giây, Terminal giữ một luồng; tab ẩn hay trang ẩn thì dừng cả hai.
    sync(visible) {
      if (this.chat) { if (visible && this.tab === 'chat') this.chat.start(false); else this.chat.stop(); }
      if (this.term) { if (visible && this.tab === 'term') this.term.show(); else this.term.hide(); }
    }

    destroy() { this.chat?.stop(); this.term?.destroy(); }
  }

  // ── Điều hướng + danh sách ──
  const st = { info: null, agents: null, timer: 0, busy: false, painted: '', list: null, count: null, host: null, restored: false };
  let view = null;

  function showPair(msg) {
    stopPoll();
    view?.destroy(); view = null;
    screen.replaceChildren(h('div.rm-pair',
      h('div.rm-pair-icon', icon('server')),
      h('h1', 'Connect to GitMenorah'),
      h('p', msg || 'This page needs a link from your computer.'),
      h('ol', h('li', 'Open GitMenorah on your computer.'), h('li', 'Go to Settings → Remote access and turn it on.'), h('li', "Scan the QR code with this device's camera."))));
  }

  // Server không nhận mã này nữa (đã tạo liên kết mới / đặt lại): quên nó, dừng mọi yêu cầu.
  // `sent` là mã của yêu cầu bị từ chối; nếu giữa chừng đã vào bằng mã khác (dán liên kết mới) thì bỏ qua.
  function unlink(sent) {
    if (!token || (sent && sent !== token)) return;
    token = '';
    stored.set('');
    showPair('This link no longer works — a new one was probably created. Scan the QR code in GitMenorah again.');
  }

  function showList() {
    view?.destroy(); view = null;
    st.painted = '';
    st.list = h('div.rm-list');
    st.count = h('span.rm-pill', { hidden: true });
    st.host = h('span', st.info?.name || '');
    screen.replaceChildren(h('header.rm-bar', h('div.rm-title', h('b', 'GitMenorah'), st.host), st.count), st.list);
    paintList();
  }

  function row(a) {
    const [mark, label] = agentOf(a.agent);
    return h('button.rm-row', { type: 'button', onclick: () => openAgent(a.nodeId) },
      h(`span.agent-mark.${a.agent in AGENT ? a.agent : 'shell'}`, mark),
      h('span.rm-main', h('span.rm-name', a.title || label), h('span.rm-sub', leaf(a.cwd)), a.last ? h('span.rm-last', a.last) : null),
      h('span.rm-st', h(`span.status-dot.${statusOf(a.status)}`), STATUS[a.status] || ''));
  }

  // Nhóm theo project / canvas; nhóm và agent đang chạy lên trước. Dựng lại chỉ khi dữ liệu đổi (khỏi nháy mỗi 2 giây).
  function paintList() {
    if (!st.list) return;
    const agents = st.agents;
    if (!agents) { st.painted = ''; st.list.replaceChildren(h('div.rm-empty', 'Connecting…')); return; }
    const sig = JSON.stringify(agents);
    if (sig === st.painted) return;
    st.painted = sig;
    const groups = new Map();
    for (const a of agents) {
      const key = `${a.projectId}/${a.canvasId}`;
      if (!groups.has(key)) groups.set(key, { project: a.projectName, canvas: a.canvasName, items: [] });
      groups.get(key).items.push(a);
    }
    const rank = (a) => RANK[a.status] ?? 2;
    const list = [...groups.values()];
    for (const g of list) { g.items.sort((x, y) => rank(x) - rank(y)); g.best = rank(g.items[0]); }
    list.sort((x, y) => x.best - y.best);
    const live = agents.filter((a) => a.status !== 'stopped').length;
    st.count.hidden = !live;
    st.count.textContent = `${live} active`;
    st.list.replaceChildren(...(list.length
      ? list.map((g) => h('section.rm-group', h('h2', g.project, g.canvas ? h('span', ` · ${g.canvas}`) : null), ...g.items.map(row)))
      : [h('div.rm-empty', 'No agents yet. Add a Claude Code, Codex or Terminal node on the canvas in GitMenorah and it shows up here.')]));
  }

  function openAgent(nodeId, push = true) {
    const a = st.agents?.find((x) => x.nodeId === nodeId);
    if (!a) return;
    if (push) history.pushState({ agent: nodeId }, '');
    view?.destroy();
    st.list = null;
    view = new AgentView(a);
    screen.replaceChildren(view.el);
    view.mount();
  }

  const back = () => { if (history.state?.agent) history.back(); else showList(); };
  addEventListener('popstate', (e) => { if (!token) return; if (e.state?.agent) openAgent(e.state.agent, false); else showList(); });

  async function refresh() {
    if (!token || document.hidden || st.busy) return;
    st.busy = true;
    try { st.agents = (await api('/api/agents')).agents; }
    catch { return; }
    finally { st.busy = false; }
    if (!st.restored) {
      st.restored = true;   // tải lại trang đang ở một agent thì mở lại đúng agent đó
      if (history.state?.agent) return openAgent(history.state.agent, false);
    }
    if (!view) return paintList();
    const a = st.agents.find((x) => x.nodeId === view.a.nodeId);
    if (a) view.update(a);
    else { toast('This agent was removed on your computer.'); back(); }
  }

  function startPoll() { stopPoll(); refresh(); st.timer = setInterval(refresh, POLL_MS); }
  function stopPoll() { clearInterval(st.timer); st.timer = 0; }

  document.addEventListener('visibilitychange', () => {
    if (document.hidden) { stopPoll(); view?.sync(false); }
    else if (token) { startPoll(); view?.sync(true); }
  });

  // Bàn phím ảo thu nhỏ vùng nhìn thấy (iOS không co layout theo bàn phím): bám theo visualViewport để ô soạn không bị che.
  const vv = window.visualViewport;
  if (vv) {
    const fit = () => {
      document.documentElement.style.setProperty('--vvh', `${Math.round(vv.height)}px`);
      document.documentElement.style.setProperty('--vvt', `${Math.round(vv.offsetTop)}px`);
    };
    vv.addEventListener('resize', fit); vv.addEventListener('scroll', fit); fit();
  }

  // Vào trang với mã đang có: dựng danh sách, bắt đầu hỏi server, lấy tên máy.
  let entry = 0;
  async function enter() {
    const me = ++entry;
    if (!token) return showPair('Scan the QR code shown in GitMenorah to connect this device.');
    st.info = null; st.agents = null; st.restored = false;
    showList();
    startPoll();
    while (token && me === entry && !st.info) {
      try {
        const info = await api('/api/info');
        if (me !== entry) return;
        st.info = info;
        st.host.textContent = info.name || '';
      } catch { await pause(3000); }
    }
  }

  // Dán liên kết mới vào chính tab đang mở trang này chỉ đổi phần #…, trang không tải lại: tự vào bằng mã mới.
  addEventListener('hashchange', () => {
    const t = takeLink();
    if (!t || t === token) return;
    token = t; stored.set(t);
    enter();
  });

  enter();
})();
