// Canvas whiteboard của một project: node terminal (Claude Code / Codex / shell), ghi chú, ảnh;
// dây nối (link context) giữa các node.
//
// Toạ độ: doc lưu toạ độ "thế giới"; #world được translate + scale theo viewport. Kích thước
// terminal (cols/rows) tính bằng offsetWidth — không bị scale ảnh hưởng — nên zoom không đổi
// cỡ PTY. Toạ độ chuột của xterm được đổi về khung chưa scale (unscaleMouse), nên chọn chữ và
// bấm trong terminal đúng ô ở mọi mức zoom.
//
// Cuộn chuột: trên node đang chọn → node tự cuộn (terminal, chat, ghi chú, danh sách và khung chi
// tiết sub agent); chỗ khác → pan.
// ⌘/Ctrl + cuộn (hoặc chụm hai ngón) → zoom quanh con trỏ.
//
// Chọn nhiều node: ⇧ + kéo trên nền quét khung chọn, ⇧ + bấm tiêu đề (hoặc ảnh) thêm / bớt một node.
// Node trong vùng chọn không nhận chuột ở thân (app.css) nên nắm chỗ nào cũng kéo được cả nhóm; bấm
// mà không kéo thì về lại đúng node đó. Delete → hỏi một lần rồi đóng cả nhóm.
'use strict';

const RESUME_COMPACT_MIN = 20000;   // context nhỏ hơn chừng này token thì gửi lại cả context vẫn rẻ — khỏi /compact
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const AGENTS = {
  claude: { label: 'Claude Code', mark: 'C' },
  codex: { label: 'Codex', mark: 'X' },
  shell: { label: 'Terminal', mark: '$' },
};
const MIN = { terminal: [360, 220], note: [180, 120], image: [40, 30] };
const DEFAULT_SIZE = { terminal: [720, 460], note: [260, 200], image: [360, 260] };
// Màu giấy ghi chú: [nền, viền, chữ]. Cố định, không theo chế độ sáng / tối — note giữ đúng màu
// người dùng chọn. Note cũ chưa có n.color thì là vàng.
const NOTE_COLORS = {
  yellow: { label: 'Yellow', c: ['#fff8d6', '#ecd98a', '#3d3410'] },
  orange: { label: 'Orange', c: ['#ffead6', '#f1bf8f', '#4a2a0e'] },
  pink: { label: 'Pink', c: ['#fde4ec', '#efb2c5', '#4b1a2b'] },
  purple: { label: 'Purple', c: ['#ede7fb', '#c7b8ee', '#2f2452'] },
  blue: { label: 'Blue', c: ['#e3eefc', '#a9c7ee', '#13304f'] },
  green: { label: 'Green', c: ['#e2f3e4', '#a6d6ac', '#163a1c'] },
  gray: { label: 'Gray', c: ['#eef0f3', '#cfd4dc', '#1b2330'] },
};
const noteColor = (n) => (NOTE_COLORS[n.color] || NOTE_COLORS.yellow).c;
const XTERM_THEME = {
  background: '#11151c', foreground: '#d7dde6', cursor: '#d7dde6', cursorAccent: '#11151c', selectionBackground: '#33415a',
  black: '#1b2330', red: '#f2707a', green: '#4cc38a', yellow: '#e0a83a', blue: '#4c8dff', magenta: '#c38cf2', cyan: '#4cc3c3', white: '#d7dde6',
  brightBlack: '#6b7585', brightRed: '#ff8f97', brightGreen: '#6fdca6', brightYellow: '#f2c46a', brightBlue: '#7aabff', brightMagenta: '#d6aaf7', brightCyan: '#7adada', brightWhite: '#ffffff',
};

class Canvas {
  constructor(opts) {
    this.stage = $('#stage');
    this.world = $('#world');
    this.nodesEl = $('#nodes');
    this.svg = $('#links');
    this.info = opts.info;
    this.onChange = opts.onChange;
    this.resuming = new Set();      // node đang được mở lại (resumeSend)
    this.onStatus = opts.onStatus || (() => {});
    this.onContextMenu = opts.onContextMenu || (() => {});
    this.project = null;
    this.doc = null;
    this.views = new Map();
    this.z = 10;
    Usage.on(() => { for (const v of this.views.values()) v.syncCtx?.(); });
    this.active = null;
    this.sel = new Set();           // id các node trong vùng chọn nhiều node
    this.selLink = null;
    this.saveSoon = debounce(() => this.save(), 400);

    window.menorah.onPtyData(({ nodeId, data }) => this.views.get(nodeId)?.term?.write(data));
    window.menorah.onPtyExit(({ nodeId, code }) => this.views.get(nodeId)?.exited(code));
    window.menorah.onPtyAutoAccepted(({ nodeId, count }) => this.views.get(nodeId)?.autoAccepted?.(count));
    window.menorah.onPtySession(({ nodeId, sessionId }) => {
      const n = this.node(nodeId);
      if (n && n.sessionId !== sessionId) { n.sessionId = sessionId; this.saveSoon(); }
    });
    this.bindStage();
    this.bindMinimap();
    setInterval(() => this.pollStatus(), 1500);
    setInterval(() => this.pollSubagents(), 2000);
    // Prompt cache: hỏi mốc 10s/lần, đồng hồ trên node tự đếm từng giây giữa hai lần hỏi.
    setInterval(() => this.pollCache(), 10e3);
    setInterval(() => { for (const v of this.views.values()) v.tickCache?.(); }, 1000);
  }

  node(id) { return this.doc?.nodes.find((n) => n.id === id); }
  // Thư mục gốc của canvas đang mở: canvas gắn repo/thư mục riêng thì dùng nó, không thì thư mục project.
  rootCwd() { return this.project?.canvases?.find((c) => c.id === this.canvasId)?.cwd || this.project?.cwd; }

  // ─── Nạp / lưu ──────────────────────────────────────────────────────────
  // Đổi canvas: lưu canvas đang mở ngay (khỏi mất thay đổi còn chờ debounce), tách khỏi PTY
  // của các node cũ — phiên vẫn chạy nền, quay lại canvas thì gắn lại.
  async load(project, doc, canvasId) {
    if (this.project && this.canvasId) this.save();
    this.select([]);
    for (const v of this.views.values()) v.dispose(true);
    this.views.clear();
    this.nodesEl.innerHTML = '';
    this.project = project;
    this.canvasId = canvasId || null;
    this.doc = { version: 1, viewport: { x: 80, y: 80, zoom: 1 }, nodes: [], links: [], ...doc };
    this.applyViewport();
    const ids = this.doc.nodes.filter((n) => n.kind === 'terminal').map((n) => n.id);
    const state = ids.length ? await window.menorah.ptyState(ids) : {};
    for (const n of this.doc.nodes) this.mount(n, { running: state[n.id] && state[n.id] !== 'stopped' });
    this.drawLinks();
    this.refreshEmpty();
  }

  save() { if (this.project && this.canvasId) window.menorah.saveCanvas(this.project.id, this.canvasId, this.doc); this.onChange?.(); }
  changed() { this.saveSoon(); this.refreshEmpty(); }

  refreshEmpty() { $('#canvas-empty').hidden = !this.project || this.doc.nodes.length > 0; this.refreshResume(); this.drawMinimapSoon(); }
  refreshResume() {
    const stopped = [...this.views.values()].filter((v) => v.stopped && v.n.kind === 'terminal').length;
    $('#resume-all').hidden = !stopped;
    $('#resume-count').textContent = stopped > 1 ? `(${stopped})` : '';
  }

  // ─── Viewport ───────────────────────────────────────────────────────────
  applyViewport() {
    const { x, y, zoom } = this.doc.viewport;
    this.world.style.transform = `translate(${x}px, ${y}px) scale(${zoom})`;
    const g = 24 * zoom;
    this.stage.style.backgroundSize = `${g}px ${g}px`;
    this.stage.style.backgroundPosition = `${x}px ${y}px`;
    $('#zoom-reset').textContent = `${Math.round(zoom * 100)}%`;
    this.drawMinimapSoon();
  }

  toWorld(cx, cy) {
    const r = this.stage.getBoundingClientRect();
    const { x, y, zoom } = this.doc.viewport;
    return { x: (cx - r.left - x) / zoom, y: (cy - r.top - y) / zoom };
  }

  zoomAt(cx, cy, zoom) {
    const vp = this.doc.viewport;
    zoom = Math.min(2, Math.max(0.2, zoom));
    const r = this.stage.getBoundingClientRect();
    const px = cx - r.left; const py = cy - r.top;
    vp.x = px - ((px - vp.x) / vp.zoom) * zoom;
    vp.y = py - ((py - vp.y) / vp.zoom) * zoom;
    vp.zoom = zoom;
    this.applyViewport(); this.saveSoon();
  }

  zoomBy(f) { const r = this.stage.getBoundingClientRect(); this.zoomAt(r.left + r.width / 2, r.top + r.height / 2, this.doc.viewport.zoom * f); }

  fit() {
    const ns = this.doc?.nodes || [];
    if (!ns.length) return;
    const minX = Math.min(...ns.map((n) => n.x)); const minY = Math.min(...ns.map((n) => n.y));
    const maxX = Math.max(...ns.map((n) => n.x + n.w)); const maxY = Math.max(...ns.map((n) => n.y + n.h));
    const r = this.stage.getBoundingClientRect();
    const zoom = Math.min(1, Math.max(0.2, Math.min((r.width - 120) / (maxX - minX), (r.height - 160) / (maxY - minY))));
    this.doc.viewport = { zoom, x: (r.width - (maxX - minX) * zoom) / 2 - minX * zoom, y: (r.height - 70 - (maxY - minY) * zoom) / 2 - minY * zoom };
    this.applyViewport(); this.saveSoon();
  }

  // Giữ zoom, đưa điểm (toạ độ thế giới) vào giữa khung.
  centerOn(wx, wy) {
    const r = this.stage.getBoundingClientRect();
    const vp = this.doc.viewport;
    vp.x = r.width / 2 - wx * vp.zoom; vp.y = r.height / 2 - wy * vp.zoom;
    this.applyViewport();
  }

  // ─── Bản đồ nhỏ ─────────────────────────────────────────────────────────
  // Góc dưới phải, trên thanh zoom: mọi node + khung đang nhìn. Bấm/kéo trên bản đồ → đưa chỗ đó
  // vào giữa khung. Khung nhìn góp vào bounds nên khi đang kéo phải giữ nguyên tỉ lệ cũ, không
  // thì bản đồ co giãn theo tay kéo. Bật/tắt bằng nút ở thanh zoom, nhớ qua localStorage.
  bindMinimap() {
    this.mm = $('#minimap');
    this.mmSvg = this.mm.querySelector('svg');
    this.mmOn = localStorage.getItem('menorah.minimap') !== '0';
    const btn = $('#minimap-toggle');
    btn.classList.toggle('on', this.mmOn);
    btn.addEventListener('click', () => {
      this.mmOn = !this.mmOn;
      localStorage.setItem('menorah.minimap', this.mmOn ? '1' : '0');
      btn.classList.toggle('on', this.mmOn);
      this.drawMinimap();
    });
    this.mm.addEventListener('pointerdown', (e) => {
      if (!this.doc || !this.mmMap || e.button !== 0) return;
      e.preventDefault();
      this.mm.setPointerCapture(e.pointerId);
      this.mmDrag = true;
      const { s, x0, y0 } = this.mmMap;
      const go = (ev) => { const r = this.mmSvg.getBoundingClientRect(); this.centerOn(x0 + (ev.clientX - r.left) / s, y0 + (ev.clientY - r.top) / s); };
      const up = () => { this.mm.removeEventListener('pointermove', go); this.mmDrag = false; this.drawMinimap(); this.saveSoon(); };
      go(e);
      this.mm.addEventListener('pointermove', go);
      this.mm.addEventListener('pointerup', up, { once: true });
      this.mm.addEventListener('pointercancel', up, { once: true });
    });
    window.addEventListener('resize', () => this.drawMinimapSoon());
  }

  drawMinimapSoon() { if (!this.mmRaf) this.mmRaf = requestAnimationFrame(() => { this.mmRaf = 0; this.drawMinimap(); }); }

  drawMinimap() {
    const ns = this.doc?.nodes || [];
    this.mm.hidden = !this.mmOn || !ns.length;
    if (this.mm.hidden) return;
    const W = this.mmSvg.clientWidth; const H = this.mmSvg.clientHeight; const pad = 10;
    const r = this.stage.getBoundingClientRect();
    const { x, y, zoom } = this.doc.viewport;
    const view = { x: -x / zoom, y: -y / zoom, w: r.width / zoom, h: r.height / zoom };
    if (!this.mmDrag || !this.mmMap) {
      const bs = [...ns, view];
      const minX = Math.min(...bs.map((b) => b.x)); const minY = Math.min(...bs.map((b) => b.y));
      const bw = Math.max(...bs.map((b) => b.x + b.w)) - minX; const bh = Math.max(...bs.map((b) => b.y + b.h)) - minY;
      const s = Math.min((W - 2 * pad) / bw, (H - 2 * pad) / bh);
      this.mmMap = { s, x0: minX - (W / s - bw) / 2, y0: minY - (H / s - bh) / 2 };
    }
    const { s, x0, y0 } = this.mmMap;
    const rect = (b, cls, rx) => `<rect class="${cls}" rx="${rx}" x="${((b.x - x0) * s).toFixed(1)}" y="${((b.y - y0) * s).toFixed(1)}" width="${Math.max(2, b.w * s).toFixed(1)}" height="${Math.max(2, b.h * s).toFixed(1)}"`;
    const cls = (n) => ['mm-n', n.kind === 'terminal' ? this.views.get(n.id)?.status || '' : n.kind, n.id === this.active || this.sel.has(n.id) ? 'on' : ''].join(' ');
    const paint = (n) => (n.kind === 'note' ? ` style="--mm-fill:${noteColor(n)[0]};--mm-line:${noteColor(n)[1]}"` : '');
    this.mmSvg.innerHTML = ns.map((n) => `${rect(n, cls(n), 2)}${paint(n)}><title>${esc(n.title)}</title></rect>`).join('')
      + `${rect(view, 'mm-view', 3)}/>`;
  }

  // Về 100% và đưa node vào giữa — chỗ duy nhất chọn chữ trong terminal chính xác.
  focusNode(id, { zoom = 1 } = {}) {
    const n = this.node(id);
    if (!n) return;
    const r = this.stage.getBoundingClientRect();
    this.doc.viewport = { zoom, x: r.width / 2 - (n.x + n.w / 2) * zoom, y: (r.height - 60) / 2 - (n.y + n.h / 2) * zoom };
    this.applyViewport(); this.saveSoon();
    this.activate(id, true);
  }

  // ─── Sự kiện trên nền ───────────────────────────────────────────────────
  bindStage() {
    const st = this.stage;
    st.addEventListener('wheel', (e) => {
      if (!this.doc) return;
      if (e.ctrlKey || e.metaKey) {
        e.preventDefault(); e.stopPropagation();
        this.zoomAt(e.clientX, e.clientY, this.doc.viewport.zoom * Math.exp(-e.deltaY * (e.ctrlKey && !e.metaKey ? 0.01 : 0.0025)));
        return;
      }
      const nodeEl = e.target.closest?.('.node');
      if (nodeEl && nodeEl.dataset.id === this.active && !nodeEl.classList.contains('image') && e.target.closest('.node-body, .sub-list, .sub-card')) return;   // node tự cuộn
      e.preventDefault(); e.stopPropagation();
      this.doc.viewport.x -= e.deltaX; this.doc.viewport.y -= e.deltaY;
      this.applyViewport(); this.saveSoon();
    }, { capture: true, passive: false });

    st.addEventListener('pointerdown', (e) => {
      if (e.target.closest('.node') || e.target.closest('#links g') || e.button !== 0 && e.button !== 1) return;
      this.activate(null);
      this.selectLink(null);
      if (e.shiftKey && e.button === 0) return this.dragSelect(e);
      const sx = e.clientX; const sy = e.clientY; const { x, y } = this.doc.viewport;
      let moved = false;
      st.setPointerCapture(e.pointerId); st.classList.add('panning');
      const move = (ev) => { moved ||= Math.hypot(ev.clientX - sx, ev.clientY - sy) > 3; this.doc.viewport.x = x + ev.clientX - sx; this.doc.viewport.y = y + ev.clientY - sy; this.applyViewport(); };
      // Kéo nền để đi chỗ khác thì giữ vùng chọn; chỉ bấm xuống nền mới bỏ chọn.
      const up = () => { st.removeEventListener('pointermove', move); st.classList.remove('panning'); if (!moved) this.select([]); this.saveSoon(); };
      st.addEventListener('pointermove', move);
      st.addEventListener('pointerup', up, { once: true });
      st.addEventListener('pointercancel', up, { once: true });
    });

    // Chuột phải trên nền → app mở menu tạo node tại điểm đó (toạ độ world). Trên node để mặc định.
    st.addEventListener('contextmenu', (e) => {
      if (!this.doc || e.target.closest('.node') || e.target.closest('#links g')) return;
      e.preventDefault();
      this.onContextMenu(e, this.toWorld(e.clientX, e.clientY));
    });

    // Kéo thả tệp: lên node → gửi đường dẫn; lên nền → ảnh thành node ảnh.
    let dropEl = null;
    const mark = (el) => { if (dropEl !== el) { dropEl?.classList.remove('drop'); dropEl = el; el?.classList.add('drop'); } };
    st.addEventListener('dragover', (e) => { e.preventDefault(); e.dataTransfer.dropEffect = 'copy'; mark(e.target.closest?.('.node.terminal, .node.note')); });
    st.addEventListener('dragleave', (e) => { if (!st.contains(e.relatedTarget)) mark(null); });
    st.addEventListener('drop', async (e) => {
      e.preventDefault(); mark(null);
      if (!this.doc) return;
      const nodeEl = e.target.closest?.('.node');
      let paths = [];
      try { paths = await droppedPaths(e.dataTransfer); } catch (err) { return toast(errText(err)); }
      if (!paths.length) return;
      const v = nodeEl && this.views.get(nodeEl.dataset.id);
      if (v?.acceptPaths) { v.acceptPaths(paths); this.activate(v.n.id, true); return; }
      const pos = this.toWorld(e.clientX, e.clientY);
      const imgs = paths.filter(isImage);
      imgs.forEach((p, i) => this.addImage(p, { x: e.clientX, y: e.clientY }, i));
      if (imgs.length < paths.length) toast('Drop files onto a terminal to hand their paths to the agent.');
    });

    // Dán ảnh lên nền (⌘V khi không gõ trong terminal / ô nhập): tệp ảnh đã copy (Finder) hoặc
    // ảnh trong clipboard (ảnh chụp, ảnh copy từ trình duyệt) → node ảnh tại con trỏ.
    st.addEventListener('pointermove', (e) => { this.pointer = { x: e.clientX, y: e.clientY }; });
    st.addEventListener('pointerleave', () => { this.pointer = null; });
    document.addEventListener('paste', async (e) => {
      if (!this.doc || !this.stage.offsetParent || e.defaultPrevented) return;
      const t = document.activeElement;
      if (t && (/^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || t.isContentEditable || t.closest('.node.terminal, .modal, dialog'))) return;
      e.preventDefault();
      const at = this.pointer;
      let paths = (await droppedPaths(e.clipboardData, 'clipboard')).filter(isImage);
      if (!paths.length && !e.clipboardData.types.includes('text/plain')) {
        const p = await window.menorah.clipboardImage();
        if (p) paths = [p];
      }
      if (!paths.length) { toast('The clipboard has no image to paste onto the canvas.'); return; }
      paths.forEach((p, i) => this.addImage(p, at, i));
    });

    document.addEventListener('keydown', (e) => {
      if (document.activeElement && /^(INPUT|TEXTAREA)$/.test(document.activeElement.tagName)) return;
      if (!$('#modal').hidden) return;
      if ((e.key === 'Delete' || e.key === 'Backspace') && this.selLink && this.stage.offsetParent) { this.removeLink(this.selLink); e.preventDefault(); }
      else if ((e.key === 'Delete' || e.key === 'Backspace') && this.sel.size && this.stage.offsetParent) { this.removeSelected(); e.preventDefault(); }
      else if ((e.key === 'Delete' || e.key === 'Backspace') && this.node(this.active)?.kind === 'image' && this.stage.offsetParent) { this.remove(this.active); e.preventDefault(); }
      if (e.key === 'Escape') { this.selectLink(null); this.select([]); }
    });
  }

  // ─── Node ───────────────────────────────────────────────────────────────
  add(spec) {
    const kind = spec.kind || 'terminal';
    const [w, hgt] = DEFAULT_SIZE[kind];
    const r = this.stage.getBoundingClientRect();
    const c = this.toWorld(r.left + r.width / 2, r.top + (r.height - 60) / 2);
    let x = spec.x ?? Math.round(c.x - w / 2); let y = spec.y ?? Math.round(c.y - hgt / 2);
    while (this.doc.nodes.some((n) => Math.abs(n.x - x) < 8 && Math.abs(n.y - y) < 8)) { x += 32; y += 32; }
    const n = {
      // spec.id / spec.sessionId / spec.start: a node for an agent record of the Agents view — same id, same session.
      id: spec.id || `${kind === 'terminal' ? 'term' : kind}-${Date.now().toString(36)}-${Math.random().toString(16).slice(2, 8)}`,
      kind, x, y, w, h: hgt, title: spec.title || (kind === 'terminal' ? AGENTS[spec.agent || 'shell'].label : kind === 'note' ? 'Note' : 'Image'),
      titleAuto: !spec.title,
      ...(kind === 'terminal' && { agent: spec.agent || 'shell', cwd: spec.cwd || this.rootCwd(), sessionId: spec.sessionId ?? (spec.agent === 'claude' ? crypto.randomUUID() : null), view: 'cli' }),
      ...(kind === 'note' && { text: spec.text || '' }),
      ...(kind === 'image' && { path: spec.path }),
    };
    this.doc.nodes.push(n);
    this.mount(n, { start: kind === 'terminal' && spec.start !== false });
    this.changed();
    this.activate(n.id, true);
    return n;
  }

  // Node ảnh căn giữa tại điểm màn hình `at` (không có thì giữa khung nhìn); ImageView chỉnh lại
  // khung theo tỉ lệ ảnh khi ảnh nạp xong, vẫn giữ tâm.
  addImage(path, at, i = 0) {
    const [w, hgt] = DEFAULT_SIZE.image;
    const spec = { kind: 'image', path, title: path.split(/[\\/]/).pop() };
    if (at) { const p = this.toWorld(at.x, at.y); spec.x = Math.round(p.x - w / 2 + i * 24); spec.y = Math.round(p.y - hgt / 2 + i * 24); }
    return this.add(spec);
  }

  mount(n, opts = {}) {
    const View = n.kind === 'terminal' ? TerminalView : n.kind === 'note' ? NoteView : ImageView;
    const v = new View(this, n, opts);
    this.views.set(n.id, v);
    this.nodesEl.append(v.el);
    v.el.style.zIndex = ++this.z;
    this.place(n);
    v.mounted?.();
    return v;
  }

  place(n) {
    const v = this.views.get(n.id);
    if (!v) return;
    Object.assign(v.el.style, { left: `${n.x}px`, top: `${n.y}px`, width: `${n.w}px`, height: `${n.h}px` });
    this.drawMinimapSoon();
  }

  // ─── Chọn nhiều node ────────────────────────────────────────────────────
  select(ids) {
    const next = new Set(ids);
    if (!next.size && !this.sel.size) return;
    for (const id of this.sel) if (!next.has(id)) this.views.get(id)?.el.classList.remove('sel');
    for (const id of next) this.views.get(id)?.el.classList.add('sel');
    this.sel = next;
    if (next.size && this.selLink) this.selectLink(null);
    $('#close-sel').hidden = !next.size;
    $('#close-count').textContent = `(${next.size})`;
    this.drawMinimapSoon();
  }

  // ⇧ + bấm: thêm / bớt một node. Chưa có vùng chọn thì node đang mở vào cùng.
  toggleSelect(id) {
    const ids = new Set(this.sel.size || !this.active ? this.sel : [this.active]);
    if (this.sel.has(id)) ids.delete(id); else ids.add(id);
    this.activate(null);
    this.select(ids);
  }

  // ⇧ + kéo trên nền: node nào chạm khung thì vào vùng chọn, cộng thêm vào những node đã chọn.
  // Góc đầu giữ theo toạ độ thế giới nên cuộn / zoom giữa lúc quét không làm lệch khung.
  dragSelect(e) {
    const st = this.stage; const base = [...this.sel]; const a = this.toWorld(e.clientX, e.clientY);
    const box = h('div.marquee');
    st.append(box); st.setPointerCapture(e.pointerId);
    const move = (ev) => {
      const b = this.toWorld(ev.clientX, ev.clientY); const vp = this.doc.viewport;
      const x1 = Math.min(a.x, b.x); const x2 = Math.max(a.x, b.x); const y1 = Math.min(a.y, b.y); const y2 = Math.max(a.y, b.y);
      Object.assign(box.style, { left: `${vp.x + x1 * vp.zoom}px`, top: `${vp.y + y1 * vp.zoom}px`, width: `${(x2 - x1) * vp.zoom}px`, height: `${(y2 - y1) * vp.zoom}px` });
      this.select([...base, ...this.doc.nodes.filter((n) => n.x < x2 && n.x + n.w > x1 && n.y < y2 && n.y + n.h > y1).map((n) => n.id)]);
    };
    const up = () => {
      st.removeEventListener('pointermove', move); st.removeEventListener('pointerup', up); st.removeEventListener('pointercancel', up);
      box.remove();
    };
    st.addEventListener('pointermove', move);
    st.addEventListener('pointerup', up);
    st.addEventListener('pointercancel', up);
  }

  activate(id, focus) {
    if (id && (focus || !this.sel.has(id))) this.select([]);
    if (this.active && this.active !== id) this.views.get(this.active)?.el.classList.remove('active');
    this.active = id;
    this.drawMinimapSoon();
    const v = id && this.views.get(id);
    if (!v) { if (document.activeElement?.closest?.('.node')) document.activeElement.blur(); return; }
    v.el.classList.add('active');
    if (Number(v.el.style.zIndex) !== this.z) v.el.style.zIndex = ++this.z;
    if (focus) v.focus?.();
  }

  // keep: only take the node off the canvas — its session (an agent of the Agents view) keeps running.
  async remove(id, { keep = false } = {}) {
    const v = this.views.get(id);
    if (!v) return;
    if (!keep && v.n.kind === 'terminal' && !v.stopped) {
      const ok = await confirmBox('Close this node?', `The running ${AGENTS[v.n.agent].label} session will be stopped. Claude Code and Codex keep their history — resume with claude --resume / codex resume.`, 'Stop and close', true);
      if (!ok) return;
    }
    this.drop(v, keep);
    this.drawLinks(); this.changed();
  }

  drop(v, keep) {
    const { id } = v.n;
    v.dispose(keep);
    this.views.delete(id);
    this.doc.nodes = this.doc.nodes.filter((n) => n.id !== id);
    this.doc.links = this.doc.links.filter((l) => l.from !== id && l.to !== id);
    if (this.active === id) this.active = null;
    if (this.sel.has(id)) this.select([...this.sel].filter((x) => x !== id));
  }

  // Đóng cả vùng chọn sau một lần hỏi. Node của một agent (Agents view) chỉ rời canvas, phiên chạy
  // tiếp — như khi đóng từng node (TerminalView.close).
  async removeSelected() {
    const vs = [...this.sel].map((id) => this.views.get(id)).filter(Boolean);
    if (!vs.length) return;
    const many = (k, one) => `${k} ${one}${k > 1 ? 's' : ''}`;
    const agents = vs.filter((v) => v.agentRec?.()).length;
    const live = vs.filter((v) => v.n.kind === 'terminal' && !v.stopped && !v.agentRec()).length;
    const notes = vs.filter((v) => v.n.kind === 'note').length;
    const text = [
      live && `${many(live, 'running session')} will be stopped. Claude Code and Codex keep their history — resume with claude --resume / codex resume.`,
      agents && `${many(agents, 'agent')} will only leave the canvas and stay in the Agents view.`,
      notes && `${many(notes, 'note')} will be deleted with ${notes > 1 ? 'their' : 'its'} text.`,
    ].filter(Boolean).join(' ') || `${vs.length > 1 ? 'They' : 'It'} will be removed from the canvas.`;
    if (!(await confirmBox(`Close ${many(vs.length, 'selected node')}?`, text, live ? 'Stop and close' : 'Close', true))) return;
    for (const v of vs) if (this.views.get(v.n.id) === v) this.drop(v, !!v.agentRec?.());
    this.drawLinks(); this.changed();
  }

  // Kéo tiêu đề để di chuyển, kéo cạnh/góc để đổi cỡ. Node nằm trong vùng chọn thì cả nhóm đi cùng.
  // Node ảnh thả lên terminal / ghi chú → gửi đường dẫn ảnh cho node đó, ảnh về chỗ cũ.
  dragMove(e, n) {
    const sx = e.clientX; const sy = e.clientY; const ox = n.x; const oy = n.y; const z = this.doc.viewport.zoom;
    const t = e.currentTarget; t.setPointerCapture(e.pointerId);
    const self = this.views.get(n.id)?.el;
    const group = this.sel.has(n.id) && [...this.sel].map((id) => this.node(id)).filter(Boolean).map((m) => ({ m, x: m.x, y: m.y }));
    let moved = false;
    let target = null;
    const aim = (el) => { if (target !== el) { target?.classList.remove('drop'); target = el; target?.classList.add('drop'); self?.classList.toggle('handing', !!el); } };
    const move = (ev) => {
      if (group) {
        moved ||= Math.hypot(ev.clientX - sx, ev.clientY - sy) > 3;
        if (!moved) return;
        const dx = Math.round((ev.clientX - sx) / z); const dy = Math.round((ev.clientY - sy) / z);
        for (const { m, x, y } of group) { m.x = x + dx; m.y = y + dy; this.place(m); }
        this.drawLinks();
        return;
      }
      n.x = Math.round(ox + (ev.clientX - sx) / z); n.y = Math.round(oy + (ev.clientY - sy) / z); this.place(n); this.drawLinks();
      if (n.kind === 'image') aim(document.elementsFromPoint(ev.clientX, ev.clientY).map((el) => el.closest('.node')).find((el) => el && el !== self && el.matches('.terminal, .note')) || null);
    };
    t.addEventListener('pointermove', move);
    t.addEventListener('pointerup', () => {
      t.removeEventListener('pointermove', move);
      if (group && !moved) return this.activate(n.id, true);   // bấm, không kéo → chỉ còn node này
      const v = target && this.views.get(target.dataset.id);
      aim(null);
      if (v?.acceptPaths) { n.x = ox; n.y = oy; this.place(n); this.drawLinks(); v.acceptPaths([n.path]); this.activate(v.n.id, true); return; }
      this.changed();
    }, { once: true });
  }

  dragResize(e, n, dir) {
    e.stopPropagation();
    const sx = e.clientX; const sy = e.clientY; const o = { ...n }; const z = this.doc.viewport.zoom;
    const [mw, mh] = MIN[n.kind];
    const t = e.currentTarget; t.setPointerCapture(e.pointerId);
    let raf = 0;
    const move = (ev) => {
      const dx = (ev.clientX - sx) / z; const dy = (ev.clientY - sy) / z;
      // Ảnh: giữ tỉ lệ như Figma, giữ ⇧ để kéo tự do. Kéo cạnh thì cạnh kia theo tỉ lệ.
      if (n.kind === 'image' && n.ar && !ev.shiftKey) {
        const sw = dir.includes('e') ? o.w + dx : dir.includes('w') ? o.w - dx : 0;
        const sh = dir.includes('s') ? o.h + dy : dir.includes('n') ? o.h - dy : 0;
        n.w = Math.max(mw, Math.round(Math.max(sw, sh * n.ar))); n.h = Math.max(mh, Math.round(n.w / n.ar));
        n.x = dir.includes('w') ? o.x + o.w - n.w : o.x;
        n.y = dir.includes('n') ? o.y + o.h - n.h : o.y;
        this.place(n); this.drawLinks();
        return;
      }
      if (dir.includes('e')) n.w = Math.max(mw, Math.round(o.w + dx));
      if (dir.includes('s')) n.h = Math.max(mh, Math.round(o.h + dy));
      if (dir.includes('w')) { n.w = Math.max(mw, Math.round(o.w - dx)); n.x = o.x + o.w - n.w; }
      if (dir.includes('n')) { n.h = Math.max(mh, Math.round(o.h - dy)); n.y = o.y + o.h - n.h; }
      this.place(n); this.drawLinks();
      if (!raf) raf = requestAnimationFrame(() => { raf = 0; this.views.get(n.id)?.fit?.(); });
    };
    t.addEventListener('pointermove', move);
    t.addEventListener('pointerup', () => { t.removeEventListener('pointermove', move); this.views.get(n.id)?.fit?.(); this.changed(); }, { once: true });
  }

  // ─── Dây nối ────────────────────────────────────────────────────────────
  dragLink(e, n) {
    e.stopPropagation(); e.preventDefault();
    const t = e.currentTarget; t.setPointerCapture(e.pointerId);
    const temp = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    temp.setAttribute('class', 'temp');
    this.svg.append(temp);
    let target = null;
    const from = { x: n.x + n.w, y: n.y + 17 };
    const move = (ev) => {
      const p = this.toWorld(ev.clientX, ev.clientY);
      temp.setAttribute('d', this.curve(from, p));
      const el = document.elementsFromPoint(ev.clientX, ev.clientY).map((x) => x.closest?.('.node')).find((x) => x && x.dataset.id !== n.id) || null;
      if (el !== target) { target?.classList.remove('link-target'); target = el; target?.classList.add('link-target'); }
    };
    t.addEventListener('pointermove', move);
    t.addEventListener('pointerup', () => {
      t.removeEventListener('pointermove', move); temp.remove(); target?.classList.remove('link-target');
      if (target) this.link(n.id, target.dataset.id);
    }, { once: true });
  }

  link(a, b) {
    if (a === b || this.doc.links.some((l) => (l.from === a && l.to === b) || (l.from === b && l.to === a))) return;
    this.doc.links.push({ id: `link-${Date.now().toString(36)}`, from: a, to: b });
    this.drawLinks(); this.changed();
    const A = this.node(a); const B = this.node(b);
    const agentSide = [A, B].find((x) => x.kind === 'terminal' && x.agent !== 'shell');
    const other = agentSide === A ? B : A;
    toast(agentSide ? `Linked. Tell ${AGENTS[agentSide.agent].label}: “read the context of node ${other.title}” — it uses the menorah-context command.` : 'Nodes linked.', 5200);
  }

  removeLink(id) {
    this.doc.links = this.doc.links.filter((l) => l.id !== id);
    this.selLink = null; this.drawLinks(); this.changed();
  }

  selectLink(id) { this.selLink = id; this.drawLinks(); }

  curve(a, b) {
    const dx = Math.max(40, Math.abs(b.x - a.x) / 2);
    const sa = b.x >= a.x ? 1 : -1;
    return `M${a.x},${a.y} C${a.x + dx * sa},${a.y} ${b.x - dx * sa},${b.y} ${b.x},${b.y}`;
  }

  anchors(A, B) {
    const ac = { x: A.x + A.w / 2, y: A.y + A.h / 2 }; const bc = { x: B.x + B.w / 2, y: B.y + B.h / 2 };
    if (B.x > A.x + A.w) return [{ x: A.x + A.w, y: ac.y }, { x: B.x, y: bc.y }];
    if (A.x > B.x + B.w) return [{ x: A.x, y: ac.y }, { x: B.x + B.w, y: bc.y }];
    return bc.y > ac.y ? [{ x: ac.x, y: A.y + A.h }, { x: bc.x, y: B.y }] : [{ x: ac.x, y: A.y }, { x: bc.x, y: B.y + B.h }];
  }

  drawLinks() {
    if (!this.doc) return;
    const svg = this.svg;
    svg.querySelectorAll('g').forEach((g) => g.remove());
    const linked = new Set();
    for (const l of this.doc.links) {
      const A = this.node(l.from); const B = this.node(l.to);
      if (!A || !B) continue;
      linked.add(A.id); linked.add(B.id);
      const [a, b] = this.anchors(A, B);
      const vertical = Math.abs(a.x - b.x) < Math.abs(a.y - b.y) && (a.x === A.x + A.w / 2);
      const d = vertical ? `M${a.x},${a.y} C${a.x},${(a.y + b.y) / 2} ${b.x},${(a.y + b.y) / 2} ${b.x},${b.y}` : this.curve(a, b);
      // Mũi tên chỉ vào node đọc được context: terminal nào cũng chạy được menorah-context,
      // note / ảnh thì không. Dây hai chiều — hai terminal nối nhau thì đọc được của nhau.
      const aReads = A.kind === 'terminal'; const bReads = B.kind === 'terminal';
      const mk = this.selLink === l.id ? 'url(#arrow-sel)' : 'url(#arrow)';
      const tip = [aReads && `${A.title} reads context from ${B.title}`, bReads && `${B.title} reads context from ${A.title}`].filter(Boolean).join('\n')
        || `${A.title} — ${B.title}: neither can read the other (only terminals can)`;
      const g = document.createElementNS('http://www.w3.org/2000/svg', 'g');
      g.innerHTML = `<title>${esc(tip)}</title><path class="hit" d="${d}"/><path class="rope" d="${d}"${aReads ? ` marker-start="${mk}"` : ''}${bReads ? ` marker-end="${mk}"` : ''}/>`;
      if (this.selLink === l.id) {
        g.classList.add('sel');
        const mx = (a.x + b.x) / 2; const my = (a.y + b.y) / 2;
        g.insertAdjacentHTML('beforeend', `<g class="rope-x" transform="translate(${mx},${my})"><title>Remove link</title><circle r="10"/><path d="M-4,-4 L4,4 M4,-4 L-4,4"/></g>`);
        g.querySelector('.rope-x').addEventListener('pointerdown', (e) => { e.stopPropagation(); this.removeLink(l.id); });
      }
      g.querySelector('.hit').addEventListener('pointerdown', (e) => { e.stopPropagation(); this.select([]); this.selectLink(l.id); });
      svg.append(g);
    }
    for (const v of this.views.values()) v.port?.classList.toggle('has', linked.has(v.n.id));
  }

  // ─── Trạng thái ─────────────────────────────────────────────────────────
  async pollStatus() {
    if (!this.doc) return;
    const ids = this.doc.nodes.filter((n) => n.kind === 'terminal').map((n) => n.id);
    if (!ids.length) return this.onStatus({});
    let st;
    try { st = await window.menorah.ptyState(ids); } catch { return; }
    for (const [id, s] of Object.entries(st)) this.views.get(id)?.setStatus(s);
    this.drawMinimapSoon();
    this.onStatus(st);
  }

  // Sub agent của các node Claude: chỉ hỏi cho node đã có session id.
  async pollSubagents() {
    if (!this.doc || document.hidden) return;
    const list = this.doc.nodes.filter((n) => n.kind === 'terminal' && n.agent === 'claude' && n.sessionId).map((n) => ({ nodeId: n.id, sessionId: n.sessionId }));
    if (!list.length) return;
    let r;
    try { r = await window.menorah.subagents(list); } catch { return; }
    for (const [id, subs] of Object.entries(r)) this.views.get(id)?.setSubagents?.(subs);
  }

  // Mốc prompt cache của các phiên Claude đang mở (agentd đọc transcript, như tai thỏ).
  async pollCache() {
    if (!this.doc || document.hidden || !this.doc.nodes.some((n) => n.kind === 'terminal' && n.agent === 'claude')) return;
    let list;
    try { list = await window.menorah.cache(); } catch { return; }
    const by = new Map(list.map((x) => [x.nodeId, x]));
    for (const v of this.views.values()) v.setCache?.(by.get(v.n.id));
  }

  resumeAll() { for (const v of this.views.values()) if (v.stopped && v.n.kind === 'terminal') v.start(); }

  // Mở lại một phiên agent đã dừng rồi gửi tiếp `prompt` (null = chỉ mở lại). Đợi TUI dựng xong;
  // Claude có prompt cache đã nguội (quá TTL kể từ request cuối) và context đủ lớn thì /compact
  // trước: prompt kế tiếp khỏi ghi lại cả context cũ, các lượt sau đi từ bản tóm tắt.
  // `n` = { id, agent, cwd, sessionId }; node không ở canvas đang mở (khung Chat của IDE) thì mở
  // PTY thẳng, canvas của nó gắn vào sau.
  async resumeSend(n, prompt, chat) {
    if (this.resuming.has(n.id)) return toast('Still resuming this session — one moment.');
    this.resuming.add(n.id);
    const paste = (t) => { window.menorah.ptyWrite(n.id, `\x1b[200~${t}\x1b[201~`); return sleep(80).then(() => window.menorah.ptyWrite(n.id, '\r')); };
    try {
      chat?.setNote('Resuming…');
      const v = this.views.get(n.id);
      if (v) {
        if (v.stopped) await v.start();
        if (v.stopped) throw new Error('start failed');
      } else await window.menorah.ptyStart({ nodeId: n.id, agent: n.agent, cwd: n.cwd, sessionId: n.sessionId || '', cols: 120, rows: 36, ...(typeof n.autoAccept === 'boolean' && { autoAccept: n.autoAccept }) });
      await this.settle(n.id);
      const c = n.agent === 'claude' ? (await window.menorah.cache()).find((x) => x.nodeId === n.id) : null;
      if (c?.cacheAt && !c.compacted && Date.now() > c.cacheAt + (c.cacheTtl || 3600) * 1e3 && (c.ctxUsed || 0) >= RESUME_COMPACT_MIN) {
        chat?.setNote('Compacting…');
        toast(prompt ? 'Prompt cache is cold — compacting first, then sending your message.' : 'Prompt cache is cold — compacting the conversation.');
        await paste('/compact');
        await this.compacted(n.id);
      }
      if (prompt) await paste(prompt);
      chat?.setState('idle');
    } catch {
      toast('Could not resume the session.');
      if (prompt && chat && !chat.input.value) { chat.input.value = prompt; chat.autosize(); }
    } finally {
      this.resuming.delete(n.id);
      chat?.setNote('');
    }
  }

  // Đợi TUI vừa mở im (không ra output 1,5 giây = idle) — sớm hơn thì phím gõ có thể lạc.
  async settle(id) {
    const t0 = Date.now();
    await sleep(1000);
    while (Date.now() - t0 < 20e3) {
      const s = (await window.menorah.ptyState([id]))[id];
      if (s === 'stopped') throw new Error('stopped');
      if (s === 'idle' && Date.now() - t0 > 2500) return;
      await sleep(400);
    }
  }

  // /compact xong = transcript có mốc compact sau phản hồi cuối và phiên đã im. Compact hỏng
  // (không có mốc) thì thôi đợi khi phiên đã chạy rồi im 5 giây; tối đa 5 phút.
  async compacted(id) {
    const t0 = Date.now();
    let ran = 0;
    while (Date.now() - t0 < 300e3) {
      await sleep(1000);
      const c = (await window.menorah.cache()).find((x) => x.nodeId === id);
      if (!c) throw new Error('stopped');
      if (c.status === 'running') ran = Date.now();
      else if (c.compacted || ran && Date.now() - ran > 5000) return;
    }
  }
}

// ─── Khung chung của một node ───────────────────────────────────────────────
class NodeView {
  constructor(canvas, n) {
    this.c = canvas; this.n = n;
    this.titleEl = h('div.node-title', { title: 'Double-click to rename' }, n.title);
    this.head = h('div.node-head');
    this.body = h('div.node-body');
    this.el = h(`div.node.${n.kind}`, { dataset: { id: n.id } }, this.head, this.body,
      ...['n', 's', 'e', 'w', 'ne', 'nw', 'se', 'sw'].map((d) => h(`div.resize.${d}`, { onpointerdown: (e) => this.c.dragResize(e, this.n, d) })));
    this.el.addEventListener('pointerdown', (e) => {
      const sel = this.c.sel.has(this.n.id);
      if (e.shiftKey && e.button === 0 && (sel || n.kind === 'image' || e.target.closest('.node-head')) && !e.target.closest('button, input, .port, .mode, .resize, .subagents, .sub-card')) {
        e.stopPropagation();
        return this.c.toggleSelect(this.n.id);
      }
      this.c.activate(this.n.id, false);
    }, true);
    // Đang trong vùng chọn: thân node không nhận chuột, bấm vào đó rơi xuống chính this.el.
    this.el.addEventListener('pointerdown', (e) => { if (e.button === 0 && e.target === this.el && this.c.sel.has(this.n.id)) this.c.dragMove(e, this.n); });
    this.head.addEventListener('pointerdown', (e) => {
      if (e.button !== 0 || e.target.closest('button, input, .port, .mode')) return;
      this.c.dragMove(e, this.n);
    });
    this.head.addEventListener('dblclick', (e) => {
      if (e.target.closest('button, input, .port, .mode')) return;
      if (this.onTitleText(e)) this.rename(); else this.c.focusNode(this.n.id);
    });
    this.port = h('span.port', { title: 'Drag onto another node to link context', onpointerdown: (e) => this.c.dragLink(e, this.n) });
  }

  headButtons() {
    return [
      this.port,
      h('button.node-btn', { title: 'Zoom to 100% and center (or double-click an empty spot of the title bar)', onclick: () => this.c.focusNode(this.n.id) }, icon('focus')),
      this.closeBtn = h('button.node-btn.close', { title: 'Close node', onclick: (e) => this.close(e) }, icon('close')),
    ];
  }

  close() { this.c.remove(this.n.id); }

  // Header bắt chuột khi bấm xuống (để kéo node) nên dblclick luôn trỏ vào header, không phải
  // tiêu đề; đo theo toạ độ. Tiêu đề giãn hết chỗ trống, nên chỉ tính phần có chữ.
  onTitleText(e) {
    if (this.titleEl.querySelector('input')) return false;
    const r = document.createRange();
    r.selectNodeContents(this.titleEl);
    const t = r.getBoundingClientRect(), box = this.titleEl.getBoundingClientRect();
    return e.clientX >= box.left && e.clientX <= Math.min(box.right, t.right + 8) && e.clientY >= box.top && e.clientY <= box.bottom;
  }

  rename() {
    const inp = h('input', { type: 'text', value: this.n.title, maxlength: 80 });
    this.titleEl.replaceChildren(inp);
    inp.focus(); inp.select();
    let closed = false;
    const done = (ok) => {
      if (closed) return;
      closed = true; // Gỡ ô nhập làm blur chạy lại done: Esc phải giữ nguyên tên cũ.
      const v = inp.value.trim();
      if (ok && v && v !== this.n.title) { this.n.title = v; this.n.titleAuto = false; this.c.changed(); }
      this.titleEl.textContent = this.n.title;
    };
    inp.addEventListener('keydown', (e) => { e.stopPropagation(); if (e.key === 'Enter') done(true); if (e.key === 'Escape') done(false); });
    inp.addEventListener('blur', () => done(true), { once: true });
  }

  setStatus() {}
  dispose() { this.el.remove(); }
}

// ─── Terminal / agent ───────────────────────────────────────────────────────
class TerminalView extends NodeView {
  constructor(canvas, n, opts) {
    super(canvas, n);
    this.stopped = true;
    this.status = 'stopped';
    this.dot = h('span.status-dot');
    const isAgent = n.agent !== 'shell';
    this.modeBtns = isAgent ? ['cli', 'chat'].map((m) => h('button', { onclick: () => this.setView(m) }, m === 'cli' ? 'CLI' : 'Chat')) : [];
    const rel = this.relCwd();
    this.head.append(...[
      h(`span.agent-mark.${n.agent}`, AGENTS[n.agent].mark), this.dot, this.titleEl,
      this.agSt = h('span.ag-st', { hidden: true }),
      rel ? h('span.node-cwd', { title: n.cwd }, rel) : null,
      n.agent === 'claude' ? (this.cacheEl = h('button.cache-chip', { hidden: true, onclick: () => this.compact() }, icon('clock'), this.cacheTxt = h('span'))) : null,
      n.agent === 'claude' ? (this.ctxEl = h('span.ctx-chip', { hidden: true })) : null,
      this.vnEl = h('button.vn-chip', { hidden: true, onclick: () => { vnInput.toggle(); this.focus(); } }),
      isAgent ? (this.autoEl = h('button.auto-chip', { onclick: () => this.toggleAuto() }, icon('bolt'), h('span', 'Auto'))) : null,
      isAgent ? h('div.mode', this.modeBtns) : null,
      this.agBtn = h('button.node-btn.ag-review', { hidden: true, title: 'Review this agent’s changes in the Agents view', onclick: () => Agents.focus(n.id, 'review') }, 'Review'),
      ...this.headButtons(),
    ].filter(Boolean));
    this.syncAgent();
    this.syncCtx();
    this.host = h('div.term-host');
    this.overlay = h('div.overlay', { hidden: true });
    this.body.append(this.host, this.overlay);
    this.subEl = h('div.subagents', { hidden: true });
    this.body.after(this.subEl);
    // Thân node đổi cỡ (kéo góc, dải sub agent hiện/ẩn/mở) → xterm tính lại số cột/dòng, dây tới
    // khung chi tiết sub agent chạy theo dòng của nó.
    let raf = 0;
    this.ro = new ResizeObserver(() => { cancelAnimationFrame(raf); raf = requestAnimationFrame(() => { this.fit(); this.placeSub(); }); });
    this.ro.observe(this.body);

    this.term = new Terminal({
      fontFamily: 'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, monospace', fontSize: 13, lineHeight: 1.15,
      cursorBlink: true, allowProposedApi: true, scrollback: 10000, theme: XTERM_THEME, macOptionIsMeta: false,
      macOptionClickForcesSelection: true, rightClickSelectsWord: false, drawBoldTextInBrightColors: true,
    });
    this.fitAddon = new FitAddon.FitAddon();
    this.term.loadAddon(this.fitAddon);
    try { this.term.loadAddon(new Unicode11Addon.Unicode11Addon()); this.term.unicode.activeVersion = '11'; } catch {}
    try { this.term.loadAddon(new WebLinksAddon.WebLinksAddon((e, url) => window.open(url))); } catch {}
    // Đường dẫn tới trang .html cục bộ (in ra bởi agent / lệnh build) cũng bấm được.
    try { TermLinks.attach(this.term, { cwd: () => this.n.cwd, open: openTermLink }); } catch {}
    this.term.onData((d) => { if (!this.stopped) window.menorah.ptyWrite(n.id, d); });
    this.term.onResize(({ cols, rows }) => { if (!this.stopped) window.menorah.ptyResize(n.id, cols, rows); });
    // Gõ tiếng Việt (Telex / VNI) ngay trong xterm; nhường bộ gõ của máy nếu có.
    VnKey.attach(this.term, { el: this.host, config: () => vnInput.config('term'), onToggle: () => vnInput.toggle(), onForeign: () => vnInput.foreignSeen() });
    this.offVn = vnInput.listen(() => this.syncVn());
    this.syncVn();
    this.syncAuto();

    // Dán tệp / ảnh: tệp đã copy (Finder, "Copy Media" của Telegram…) → đường dẫn của nó; ảnh
    // không có tệp (ảnh chụp, Copy Image) → lưu vào uploads/ rồi gửi đường dẫn. Clipboard có chữ
    // mà không có tệp thật (Word kèm ảnh xem trước…) thì để xterm dán chữ như thường.
    this.body.addEventListener('paste', async (e) => {
      const dt = e.clipboardData, it = pasteIntent(dt);
      if (!it) return;
      const field = e.target.closest?.('textarea, input');
      e.preventDefault(); e.stopPropagation();
      let paths = await droppedPaths(dt, 'clipboard', it.realOnly);
      // Rust shell: text next to data that is no file on disk → paste the text where it was going.
      if (!paths.length && it.text) {
        if (field) { field.setRangeText(it.text, field.selectionStart, field.selectionEnd, 'end'); field.dispatchEvent(new Event('input')); }
        else this.term.paste(it.text);
        return;
      }
      if (!paths.length) { const p = await window.menorah.clipboardImage(); if (p) paths = [p]; }
      if (paths.length) this.acceptPaths(paths); else toast('The clipboard has no image or text.');
    }, true);

    this.wantStart = opts.start || opts.running;
    if (isAgent && n.view === 'chat') this.pendingView = 'chat';
  }

  relCwd() {
    const root = this.c.rootCwd();
    if (!this.n.cwd || this.n.cwd === root) return '';
    return this.n.cwd.startsWith(root) ? this.n.cwd.slice(root.length + 1) : this.n.cwd.split(/[\\/]/).slice(-2).join('/');
  }

  mounted() {
    this.term.open(this.host);
    this.unscaleMouse();
    this.fit();
    if (this.wantStart) this.start();
    else this.showStopped();
    this.setView(this.pendingView || 'cli', true);
  }

  // xterm đổi chuột ra ô bằng (clientX − rect.left) / cỡ ô: khoảng cách đo trên màn hình (đã
  // scale theo zoom canvas) chia cỡ ô chưa scale → zoom ≠ 100% thì chọn chữ, hover và bấm
  // (Claude Code bật mouse tracking) lệch dòng. Đưa toạ độ về khung chưa scale trước khi xterm
  // tính. Tỉ lệ đo thẳng từ phần tử nên đúng cả khi node đang phóng to toàn khung.
  unscaleMouse() {
    const ms = this.term._core?._mouseService;
    if (!ms) return;
    const fix = (e, el) => {
      const r = el.getBoundingClientRect(), s = el.offsetWidth ? r.width / el.offsetWidth : 1;
      return Math.abs(s - 1) < 1e-3 ? e : { clientX: r.left + (e.clientX - r.left) / s, clientY: r.top + (e.clientY - r.top) / s };
    };
    const coords = ms.getCoords.bind(ms), report = ms.getMouseReportCoords.bind(ms);
    ms.getCoords = (e, el, ...rest) => coords(fix(e, el), el, ...rest);
    ms.getMouseReportCoords = (e, el) => report(fix(e, el), el);
  }

  fit() {
    if (!this.host.offsetWidth || this.n.view === 'chat' && !this.term.element?.offsetParent) return;
    try { this.fitAddon.fit(); } catch {}
  }

  async start() {
    this.overlay.hidden = true;
    this.fit();
    let r;
    const { cols, rows } = this.term;
    try {
      r = await window.menorah.ptyStart({ nodeId: this.n.id, agent: this.n.agent, cwd: this.n.cwd, sessionId: this.n.sessionId, cols, rows, autoAccept: !!this.n.autoAccept });
    } catch (e) {
      this.overlay.hidden = false;
      this.overlay.replaceChildren(h('div', h('p', `Could not open the terminal: ${e.message}`)));
      return;
    }
    this.stopped = false;
    // Khung đổi cỡ trong lúc chờ — onResize lúc đó bị bỏ qua.
    if (this.term.cols !== cols || this.term.rows !== rows) window.menorah.ptyResize(this.n.id, this.term.cols, this.term.rows);
    this.term.reset();
    if (r.buffer) this.term.write(r.buffer);
    if (r.sessionId && r.sessionId !== this.n.sessionId) { this.n.sessionId = r.sessionId; this.c.saveSoon(); }
    this.setStatus('idle');
    this.c.refreshResume();
    if (this.c.active === this.n.id) this.focus();
  }

  showStopped(code) {
    this.stopped = true;
    this.setStatus(code == null ? 'stopped' : 'exited');
    const resumable = this.n.agent === 'claude' || (this.n.agent === 'codex' && this.n.sessionId);
    this.overlay.replaceChildren(h('div',
      h('p', code == null ? (resumable ? 'Session stopped. Resume to continue the same conversation.' : 'Terminal stopped.') : `Session ended (exit code ${code}).`),
      h('button.primary', { onclick: () => (this.n.agent === 'shell' ? this.start() : this.c.resumeSend(this.n, null, this.chat)) }, icon('play'), resumable ? 'Resume session' : 'Restart')));
    this.overlay.hidden = false;
    this.c.refreshResume();
  }

  exited(code) { this.showStopped(code); }

  setStatus(s) {
    if (this.stopped && s !== 'stopped' && s !== 'exited') s = 'stopped';
    this.status = s;
    this.dot.className = `status-dot ${s === 'stopped' ? '' : s}`;
    this.dot.title = { running: 'Running', idle: 'Waiting', stopped: 'Stopped', exited: 'Exited' }[s] || '';
    this.chat?.setState(s);
    this.tickCache();
  }

  // ─── Prompt cache (chỉ Claude) ──────────────────────────────────────────
  // Cache sống cacheTtl giây kể từ request cuối; qua mốc đó prompt kế tiếp ghi lại cả context.
  setCache(x) {
    this.cache = x && x.cacheAt && !x.compacted ? { end: x.cacheAt + (x.cacheTtl || 3600) * 1e3, ttl: x.cacheTtl || 3600 } : null;
    this.tickCache();
  }

  // Context đã dùng, theo số Claude Code tự báo (usage.js).
  syncCtx() {
    const el = this.ctxEl, c = el && Usage.ctx(this.n.id);
    if (!el) return;
    el.hidden = !c;
    if (!c) return;
    el.className = `ctx-chip ${Usage.level(c.pct)}`;
    el.textContent = `${c.pct}%`;
    el.title = Usage.tip(this.n.id);
  }

  tickCache() {
    const el = this.cacheEl;
    if (!el) return;
    // Đang chạy thì cache liên tục được làm mới — đếm ngược lúc đó vô nghĩa.
    if (!this.cache || this.status !== 'idle') { el.hidden = true; return; }
    const left = this.cache.end - Date.now(), lead = Math.min(5 * 60e3, this.cache.ttl * 1e3 / 5);
    const st = left <= 0 ? 'cold' : left <= lead ? 'soon' : 'warm';
    const sec = Math.max(0, Math.ceil(left / 1000));
    el.hidden = false;
    el.className = `cache-chip ${st}`;
    this.cacheTxt.textContent = st === 'cold' ? 'cold' : `${Math.floor(sec / 60)}:${String(sec % 60).padStart(2, '0')}`;
    el.title = st === 'cold'
      ? 'Prompt cache expired — the next prompt re-sends the whole context.\nClick to run /compact so later prompts start from a short summary.'
      : `Prompt cache stays warm for ${Math.ceil(sec / 60)} more min.\nClick to run /compact now — cheapest while the cache is warm, and you can pick up later from the summary.`;
  }

  compact() {
    if (this.stopped) return toast('The session is stopped — click Resume session first.');
    if (this.status !== 'idle') return toast('Claude is busy — wait for it to finish, then compact.');
    window.menorah.ptyWrite(this.n.id, '\x1b[200~/compact\x1b[201~');
    setTimeout(() => window.menorah.ptyWrite(this.n.id, '\r'), 80);
    this.cache = null;
    this.tickCache();
    this.focus();
  }

  setView(mode, initial) {
    if (this.n.agent === 'shell') mode = 'cli';
    this.modeBtns.forEach((b, i) => b.classList.toggle('on', (i === 0) === (mode === 'cli')));
    if (mode === 'chat') {
      if (!this.chat) {
        this.chat = new ChatView(this.n, { write: (d) => { if (this.stopped) toast('The session is stopped — send a message or click Resume session.'); else window.menorah.ptyWrite(this.n.id, d); },
          resume: (p) => this.c.resumeSend(this.n, p, this.chat), onFocus: () => this.c.activate(this.n.id), isWin: this.c.info.platform === 'win32' });
        this.body.append(this.chat.el);
      }
      this.chat.el.hidden = false;
      this.chat.setState(this.status);
      this.chat.start();
    } else {
      if (this.chat) { this.chat.stop(); this.chat.el.hidden = true; }
      requestAnimationFrame(() => { this.fit(); if (!initial) this.focus(); });
    }
    if (this.n.view !== mode) { this.n.view = mode; if (!initial) this.c.saveSoon(); }
  }

  focus() { if (this.n.view === 'chat' && this.chat) this.chat.input.focus(); else this.term.focus(); }

  // Nút VI / EN trên header: ẩn khi tắt plugin gõ tiếng Việt hoặc đang nhường bộ gõ của máy.
  // Auto-accept: agentd tự chọn "Yes" ở hộp hỏi quyền của agent (lệnh Bash, sửa tệp…). Lưu theo node.
  toggleAuto() {
    this.n.autoAccept = !this.n.autoAccept;
    this.c.changed();
    if (!this.stopped) window.menorah.ptyAutoAccept(this.n.id, this.n.autoAccept);
    this.syncAuto();
    toast(this.n.autoAccept ? 'Auto-accept on — permission prompts are answered “Yes” automatically.' : 'Auto-accept off — the agent will ask again.');
  }

  syncAuto(count) {
    if (!this.autoEl) return;
    const on = !!this.n.autoAccept;
    this.autoEl.classList.toggle('on', on);
    this.autoEl.title = on
      ? `Auto-accept is on: permission prompts are answered “Yes” automatically${count ? ` (${count} so far this session)` : ''} — click to turn off`
      : 'Auto-accept: answer “Yes” to permission prompts automatically';
  }

  autoAccepted(count) {
    this.syncAuto(count);
    this.autoEl?.classList.remove('flash');
    void this.autoEl?.offsetWidth; // chạy lại hiệu ứng
    this.autoEl?.classList.add('flash');
  }

  syncVn() {
    const c = vnInput.cfg, keys = this.c.info.platform === 'darwin' ? '⌃⇧' : 'Ctrl+Shift';
    this.vnEl.hidden = !c.enabled || vnInput.yielded('term');
    this.vnEl.textContent = c.on ? 'VI' : 'EN';
    this.vnEl.classList.toggle('on', c.on);
    this.vnEl.title = `${c.on ? 'Vietnamese' : 'English'} typing (${c.method === 'vni' ? 'VNI' : 'Telex'}) — click or press ${keys} to switch`;
  }

  // Dải sub agent dưới thân node: thu gọn là một dòng đếm, mở ra là danh sách từng sub agent
  // (loại, model, mô tả, bước gần nhất, số bước · thời gian · token). Bấm một dòng → khung chi tiết.
  setSubagents(subs) {
    const key = JSON.stringify(subs.map((a) => [a.id, a.state, a.steps, a.tool, a.model, a.asked]));
    this.subs = subs;
    this.el.classList.toggle('has-subs', subs.length > 0);
    if (this.subCard && !subs.some((a) => a.id === this.subCard.id)) this.closeSub();   // agentd đã bỏ sub agent đó
    if (!subs.length) { this.subEl.hidden = true; this.subKey = key; return; }
    this.subEl.hidden = false;
    if (key === this.subKey && !subs.some((a) => a.state === 'running')) return;
    this.subKey = key;
    const running = subs.filter((a) => a.state === 'running').length;
    const done = subs.filter((a) => a.state === 'done').length;
    const stalled = subs.length - running - done;
    const open = !!this.n.subOpen;
    const summary = [running && `${running} running`, done && `${done} done`, stalled && `${stalled} stalled`].filter(Boolean).join(' · ');
    const head = h('button.sub-head', { title: open ? 'Collapse' : 'Show each sub agent', onclick: () => { this.n.subOpen = !open; this.c.saveSoon(); this.subKey = null; this.setSubagents(this.subs); } },
      h(`span.chev${open ? '.open' : ''}`, '›'), h(`span.status-dot${running ? '.running' : ''}`), h('b', 'Sub agent'), h('span.muted', summary));
    // Có sub agent chạy thì 2 giây vẽ lại một lần — giữ chỗ đang cuộn của danh sách.
    const top = this.subEl.querySelector('.sub-list')?.scrollTop || 0;
    const list = open && h('div.sub-list', { onscroll: () => this.placeSub() }, subs.map((a) => this.subRow(a)));
    // replaceChildren gốc đổi null thành chữ "null" — chỉ truyền nút có thật.
    this.subEl.replaceChildren(...[head, list].filter(Boolean));
    if (list) list.scrollTop = top;
    this.renderSubCard();
    this.placeSub();
  }

  // Bấm khi nhấn xuống chứ không đợi click: danh sách vẽ lại giữa lúc nhấn và thả thì click mất.
  subRow(a) {
    return h(`div.sub-row.${a.state}${this.subCard?.id === a.id ? '.picked' : ''}`, {
      dataset: { id: a.id }, title: 'Show what this sub agent is doing (click again to hide)',
      onpointerdown: (e) => { if (e.button === 0) this.pickSub(a.id); } },
      this.subDot(a),
      h('span.sub-tags', h('span.sub-type', a.type), this.subModel(a)),
      h('span.sub-desc', { title: a.description }, a.description || '—'),
      h('span.sub-tool', { title: a.tool }, a.state === 'done' ? '' : a.tool),
      h('span.sub-meta', this.subStats(a)));
  }

  subDot(a) {
    return h(`span.status-dot${a.state === 'running' ? '.running' : a.state === 'done' ? '.done' : ''}`,
      { title: { running: 'Running', done: 'Done', stopped: 'No longer active' }[a.state] });
  }

  // Model trả lời lượt gần nhất; khác model Claude Code xin (Inference Router của AI Hub, model dự
  // phòng) thì tô màu, khung chi tiết ghi cả hai.
  subModel(a, both) {
    if (!a.model) return null;
    return h(`span.sub-model${a.asked ? '.routed' : ''}`, {
      title: a.asked ? `Claude Code asked for ${a.asked}, but ${a.model} answered the latest turn (rerouted by the Inference Router or a fallback model)` : `Latest turn ran on ${a.model}` },
      a.asked && both ? `${a.asked} → ${a.model}` : a.model);
  }

  subStats(a) {
    const ms = (a.state === 'running' ? Date.now() : a.last) - a.start;
    const dur = !a.start ? '' : ms < 60e3 ? `${Math.max(1, Math.round(ms / 1000))}s` : `${Math.round(ms / 60e3)} min`;
    const tok = a.tokens ? `${a.tokens >= 1000 ? `${(a.tokens / 1000).toFixed(1)}k` : a.tokens} token` : '';
    return [`${a.steps} steps`, dur, tok].filter(Boolean).join(' · ');
  }

  // Khung chi tiết cạnh node: transcript của sub agent (đọc 1 giây/lần như khung Chat, chỉ xem), dây
  // nối về dòng của nó. Đặt bên trái nếu màn hình còn chỗ, không thì bên rộng hơn; đầu khung thấp hơn
  // dòng một chút rồi kéo cho gọn trong màn hình. Khung đứng yên tới khi đóng — chỉ dây chạy theo dòng.
  pickSub(id) {
    const same = this.subCard?.id === id;
    this.closeSub();
    if (same || !this.subs?.some((a) => a.id === id)) return;
    const chat = new ChatView(this.n, { source: (offset) => window.menorah.subagentRead({ nodeId: this.n.id, sessionId: this.n.sessionId, agentId: id, offset }) });
    const head = h('div.sub-card-head'), info = h('div.sub-card-info');
    const el = h('div.sub-card.left', { style: 'visibility:hidden' }, head, info, h('div.sub-card-body', chat.el));
    const wire = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    wire.classList.add('sub-wire');
    wire.innerHTML = '<path/><circle r="3"/><circle r="3"/>';
    this.subCard = { id, el, head, info, chat, wire };
    this.subEl.querySelectorAll('.sub-row').forEach((r) => r.classList.toggle('picked', r.dataset.id === id));
    this.renderSubCard();
    this.el.append(wire, el);

    const st = this.c.stage.getBoundingClientRect(), r = this.el.getBoundingClientRect(), o = wire.getBoundingClientRect();
    if (el.getBoundingClientRect().left < st.left && st.right - r.right > r.left - st.left) el.classList.replace('left', 'right');
    const s = r.width / this.el.offsetWidth || 1;   // zoom canvas: đo trên màn hình, đặt theo toạ độ node
    const want = (this.subAnchorY() - o.top) / s + 28 - head.offsetHeight / 2;
    const maxTop = (st.bottom - 60 - o.top) / s - el.offsetHeight, minTop = (st.top + 12 - o.top) / s;
    el.style.top = `${Math.round(Math.max(minTop, Math.min(maxTop, want)))}px`;
    el.style.visibility = '';
    this.placeSub();
    chat.start(false);
  }

  closeSub() {
    const c = this.subCard;
    if (!c) return;
    this.subCard = null;
    c.chat.stop(); c.el.remove(); c.wire.remove();
    this.subEl.querySelector('.sub-row.picked')?.classList.remove('picked');
  }

  renderSubCard() {
    const c = this.subCard, a = c && this.subs.find((x) => x.id === c.id);
    if (!a) return;
    c.head.replaceChildren(this.subDot(a), h('b', { title: a.description }, a.description || a.type),
      h('button.node-btn', { title: 'Close', onclick: () => this.closeSub() }, icon('close')));
    c.info.replaceChildren(...[h('span.sub-type', a.type), this.subModel(a, true),
      h('span.sub-meta', { title: a.tool }, [this.subStats(a), a.state === 'running' && a.tool].filter(Boolean).join(' · '))].filter(Boolean));
    c.chat.setState(a.state === 'running' ? 'running' : 'idle');
  }

  // Đầu dây phía node: giữa dòng đang chọn (cuộn khuất thì mép danh sách), dải thu gọn thì đầu dải.
  subAnchorY() {
    const list = this.subEl.querySelector('.sub-list'), row = list?.querySelector('.sub-row.picked');
    const b = (row || this.subEl.querySelector('.sub-head') || this.subEl).getBoundingClientRect();
    if (!row) return b.top + b.height / 2;
    const l = list.getBoundingClientRect();
    return Math.max(l.top + 6, Math.min(l.bottom - 6, b.top + b.height / 2));
  }

  // Dây vẽ như dây nối giữa các node, toạ độ trong node (chưa scale) — từ mép node tới đầu khung.
  placeSub() {
    const c = this.subCard;
    if (!c) return;
    const r = this.el.getBoundingClientRect(), o = c.wire.getBoundingClientRect(), k = c.el.getBoundingClientRect(), hd = c.head.getBoundingClientRect();
    const s = r.width / this.el.offsetWidth || 1, left = c.el.classList.contains('left');
    const at = (x, y) => ({ x: Math.round((x - o.left) / s * 10) / 10, y: Math.round((y - o.top) / s * 10) / 10 });
    const a = at(left ? r.left : r.right, this.subAnchorY()), b = at(left ? k.right : k.left, hd.top + hd.height / 2);
    c.wire.querySelector('path').setAttribute('d', this.c.curve(a, b));
    c.wire.querySelectorAll('circle').forEach((dot, i) => { const p = i ? b : a; dot.setAttribute('cx', p.x); dot.setAttribute('cy', p.y); });
  }

  // Tệp kéo/dán vào: chế độ Chat thì thành tệp đính kèm, CLI thì dán đường dẫn vào terminal.
  acceptPaths(paths) {
    if (this.n.view === 'chat' && this.chat) return this.chat.attach(paths);
    if (this.stopped) return toast('The session is stopped — click Resume session first.');
    const text = paths.map((p) => quotePath(p, this.c.info.platform === 'win32')).join(' ');
    window.menorah.ptyWrite(this.n.id, `\x1b[200~${text} \x1b[201~`);
    this.term.focus();
  }

  // ─── Node of an agent record (Agents view) ──────────────────────────────
  // Same id as the record: the node is one more window onto the agent's session, it does not own it.
  agentRec() { return typeof Agents !== 'undefined' && Agents.get ? Agents.get(this.n.id) : null; }

  // Status pill + Review button; Agents calls this after every change of its list.
  syncAgent() {
    const rec = this.agentRec();
    this.agSt.hidden = this.agBtn.hidden = !rec;
    if (this.closeBtn) this.closeBtn.title = rec ? 'Remove from canvas, or archive the agent' : 'Close node';
    if (!rec) return;
    const st = Agents.stateOf(rec);
    this.agSt.className = `ag-st ${st.cls}`;
    this.agSt.textContent = st.label;
  }

  // The canvas is showing again: the agent may have been resumed, or its PTY resized, from the Agents view.
  syncSize() {
    const rec = this.agentRec();
    if (!rec) return;
    if (!this.stopped) { if (this.host.offsetWidth) window.menorah.ptyResize(this.n.id, this.term.cols, this.term.rows); return; }
    if (!rec.live || this.attaching) return;
    this.attaching = true;
    this.start().finally(() => { this.attaching = false; });
  }

  // Closing never stops an agent: the node leaves the canvas, or the user archives the agent.
  close(e) {
    const rec = this.agentRec();
    if (!rec) return super.close();
    const r = (e?.currentTarget || this.closeBtn).getBoundingClientRect(), id = this.n.id;
    Agents.popup(r.left, r.bottom + 4, [
      Agents.item('Remove from canvas', () => this.c.remove(id, { keep: true })),
      rec.archivedAt ? null : Agents.item('Archive agent', async () => { if (await Agents.archive(id)) this.c.remove(id, { keep: true }); }),
    ].filter(Boolean));
  }

  dispose(keepSession) {
    this.ro.disconnect();
    this.offVn();
    this.chat?.stop();
    this.closeSub();
    if (keepSession) window.menorah.ptyDetach(this.n.id); else window.menorah.ptyKill(this.n.id);
    this.term.dispose();
    super.dispose();
  }
}

// ─── Ghi chú ────────────────────────────────────────────────────────────────
class NoteView extends NodeView {
  constructor(canvas, n) {
    super(canvas, n);
    this.dot = h('span.note-dot');
    this.colorBtn = h('button.node-btn', { title: 'Note color', onclick: () => this.toggleColors() }, this.dot);
    this.head.append(this.titleEl, this.colorBtn, ...this.headButtons());
    this.colors = h('div.note-colors', { hidden: true, role: 'menu' }, Object.entries(NOTE_COLORS).map(([k, { label, c }]) =>
      h('button.note-sw', { role: 'menuitemradio', title: label, dataset: { color: k }, style: `--sw-bg:${c[0]};--sw-line:${c[1]}`, onclick: () => this.setColor(k) })));
    this.colors.addEventListener('keydown', (e) => { e.stopPropagation(); if (e.key === 'Escape') this.toggleColors(false); });
    this.el.append(this.colors);
    this.paint();
    this.ta = h('textarea', { placeholder: 'Note… Link it to an agent so the agent can read it.' });
    this.ta.value = n.text || '';
    this.ta.addEventListener('input', () => { n.text = this.ta.value; this.c.saveSoon(); });
    this.ta.addEventListener('keydown', (e) => e.stopPropagation());
    this.body.append(this.ta);
  }
  // Màu đặt bằng biến CSS ngay trên node; app.css dựng lại bộ token sáng của note từ ba biến này.
  paint() {
    const [bg, line, ink] = noteColor(this.n);
    this.el.style.setProperty('--note-bg', bg);
    this.el.style.setProperty('--note-line', line);
    this.el.style.setProperty('--note-ink', ink);
    this.dot.style.cssText = `background:${line};border-color:${ink}`;
    const cur = NOTE_COLORS[this.n.color] ? this.n.color : 'yellow';
    for (const b of this.colors.children) b.classList.toggle('on', b.dataset.color === cur);
  }

  setColor(k) {
    this.toggleColors(false);
    if (k === (this.n.color || 'yellow')) return;
    this.n.color = k;
    this.paint();
    this.c.changed();
  }

  // Bảng màu đóng khi chọn, Esc, hoặc bấm ra ngoài bảng.
  toggleColors(open = this.colors.hidden) {
    this.colors.hidden = !open;
    document.removeEventListener('pointerdown', this.outside, true);
    if (!open) return;
    this.outside = (e) => { if (!this.colors.contains(e.target) && !this.colorBtn.contains(e.target)) this.toggleColors(false); };
    document.addEventListener('pointerdown', this.outside, true);
    this.colors.querySelector('.on')?.focus();
  }

  dispose() { this.toggleColors(false); super.dispose(); }
  focus() { this.ta.focus(); }
  acceptPaths(paths) { this.ta.value += (this.ta.value && !this.ta.value.endsWith('\n') ? '\n' : '') + paths.join('\n'); this.n.text = this.ta.value; this.c.saveSoon(); }
}

// ─── Ảnh ────────────────────────────────────────────────────────────────────
// Như Figma: kéo ảnh để di chuyển, kéo góc / cạnh để đổi cỡ giữ tỉ lệ (⇧ tự do), nhấp đúp ảnh
// để về đúng tỉ lệ, Delete để xoá. Tên và nút nằm phía trên ảnh, hiện khi rê chuột / chọn.
// Thả ảnh lên terminal hoặc ghi chú để gửi đường dẫn (Canvas.dragMove).
class ImageView extends NodeView {
  constructor(canvas, n) {
    super(canvas, n);
    this.head.append(this.titleEl, h('button.node-btn', { title: /^Win/.test(navigator.platform) ? 'Show in File Explorer' : /^Mac/.test(navigator.platform) ? 'Show in Finder' : 'Open containing folder', onclick: () => window.menorah.reveal(n.path) }, icon('folder')), ...this.headButtons());
    const img = h('img', { draggable: false, alt: n.title, title: `${n.path}\nDrag onto a terminal to hand it to the agent · ⇧ while resizing to ignore the aspect ratio` });
    img.addEventListener('load', () => {
      const ar = img.naturalWidth / img.naturalHeight;
      if (!ar || n.ar) return;
      // Lần đầu: khung theo tỉ lệ ảnh, ngang tối đa 560, giữ tâm chỗ đã đặt.
      const cx = n.x + n.w / 2, cy = n.y + n.h / 2;
      n.ar = ar; n.w = Math.max(MIN.image[0], Math.min(560, img.naturalWidth)); n.h = Math.round(n.w / ar);
      n.x = Math.round(cx - n.w / 2); n.y = Math.round(cy - n.h / 2);
      this.c.place(n); this.c.drawLinks(); this.c.changed();
    });
    window.menorah.thumb(n.path, 1600).then((u) => { if (u) img.src = u; else this.body.replaceChildren(h('p.muted', 'Could not read the image (deleted?)')); });
    this.body.addEventListener('pointerdown', (e) => { if (e.button === 0) this.c.dragMove(e, this.n); });
    this.body.addEventListener('dblclick', () => {
      if (!n.ar) return;
      n.h = Math.max(MIN.image[1], Math.round(n.w / n.ar)); this.c.place(n); this.c.drawLinks(); this.c.changed();
    });
    this.body.append(img);
  }
}
