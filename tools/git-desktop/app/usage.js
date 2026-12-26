// Model, context and plan limits of the Claude Code sessions.
//
// Claude Code reports these numbers itself after each reply (menorah-agentd, status.rs). This file keeps
// the latest ones and draws the limits at the bottom of the Agents sidebar; the Agents header, the chat bar and the canvas nodes
// read a session's numbers with Usage.of(id). Nothing here calls an API.

const USAGE_KEY = 'gitmenorah-usage-limits';
const USAGE_WARN = 80, USAGE_FULL = 95;
const USAGE_WINDOWS = [['fiveHour', '5h', 'Current 5-hour window'], ['week', 'Week', 'This week']];

const Usage = {
  nodes: new Map(),   // node id → {model, modelId, effort, thinking, ctxUsed, ctxMax}
  limits: {},         // {fiveHour?, week?: {pct, resetsAt}, at}
  rev: 0,             // grows with every report: a view that polls knows when to draw again
  subs: new Set(),
  side: null,         // the limits at the bottom of the Agents sidebar

  async init() {
    // Shown again after a restart: the next report only comes with the next reply.
    try { this.limits = JSON.parse(localStorage.getItem(USAGE_KEY)) || {}; } catch { this.limits = {}; }
    this.draw();
    setInterval(() => this.draw(), 30e3);   // a window ends without any event
    window.menorah.onSessionStatus?.((m) => this.take(m?.nodeId ? { [m.nodeId]: m.info } : {}, m?.limits));
    try { const all = await window.menorah.sessionStatus?.(); if (all) this.take(all.nodes, all.limits); } catch { /* an older core */ }
  },

  // Block for the Agents sidebar: one line per window. Hidden until there is a number.
  sideBlock() {
    this.side = h('div.ag-quota', { role: 'group', 'aria-label': 'Claude plan usage', hidden: true });
    this.draw();
    return this.side;
  },

  on(fn) { this.subs.add(fn); },
  of(id) { return this.nodes.get(id) || null; },

  take(nodes, limits) {
    for (const [id, info] of Object.entries(nodes || {})) if (info) this.nodes.set(id, info);
    if (limits && (limits.at || 0) > (this.limits.at || 0)) {
      this.limits = { ...this.limits, ...limits };
      try { localStorage.setItem(USAGE_KEY, JSON.stringify(this.limits)); } catch { /* storage full or off */ }
    }
    this.rev++;
    this.draw();
    for (const fn of this.subs) fn();
  },

  // Context of a session: {used, max, left, pct}, or null while either number is unknown.
  ctx(id) {
    const { ctxUsed: used, ctxMax: max } = this.of(id) || {};
    if (!(used > 0 && max > 0)) return null;
    const pct = Math.min(100, Math.round((used / max) * 100));
    return { used, max, left: Math.max(0, max - used), pct };
  },

  // 115949 → 116k, 1000000 → 1M
  tok(n) { return n >= 1e6 ? `${+(n / 1e6).toFixed(2)}M` : n >= 1000 ? `${Math.round(n / 1000)}k` : String(n); },
  level(pct) { return pct >= USAGE_FULL ? 'full' : pct >= USAGE_WARN ? 'high' : ''; },
  bar(pct) { return h(`span.use-bar${this.level(pct) ? `.${this.level(pct)}` : ''}`, { 'aria-hidden': 'true' }, h('i', { style: `width:${pct}%` })); },

  thinking(x) { return typeof x?.thinking === 'boolean' ? `thinking ${x.thinking ? 'on' : 'off'}` : ''; },

  // Every number of a session, one per line.
  tip(id) {
    const x = this.of(id), c = this.ctx(id), n = (v) => v.toLocaleString('en-US');
    if (!x) return '';
    return [x.model && `Model: ${x.model}`,
      c && `Context: ${n(c.used)} of ${n(c.max)} tokens`, c && `Used ${c.pct}% · ${100 - c.pct}% left (${n(c.left)})`,
      this.thinking(x) && `Thinking: ${x.thinking ? 'on' : 'off'}`, x.effort && `Effort: ${x.effort}`].filter(Boolean).join('\n');
  },

  draw() {
    const el = this.side;
    if (!el) return;
    const now = Date.now(), time = (d) => d.toLocaleTimeString('en-US', { hour: 'numeric', minute: '2-digit' }).replace(/\s/g, '').toLowerCase();   // 1:20pm
    const day = (d) => d.toLocaleDateString('en-US', { month: 'short', day: 'numeric' });
    const rows = USAGE_WINDOWS.map(([k, label, long]) => ({ label, long, ...this.limits[k] })).filter((w) => w.resetsAt > now && w.pct >= 0);
    const parts = (w) => {
      const pct = Math.round(w.pct), at = new Date(w.resetsAt), today = at.toDateString() === new Date(now).toDateString();
      return { label: h('span', w.label), num: h(`b${this.level(pct) ? `.${this.level(pct)}` : ''}`, `${pct}%`), bar: this.bar(pct), at: h('span.use-at', `↻ ${today ? time(at) : day(at)}`) };
    };
    const title = ['Claude plan usage', ...rows.map((w) => { const d = new Date(w.resetsAt); return `${w.long}: ${Math.round(w.pct)}% used · resets ${day(d)}, ${time(d)}`; }),
      this.limits.at ? `Reported by Claude Code ${timeAgo(this.limits.at)}` : ''].filter(Boolean).join('\n');
    el.hidden = !rows.length;
    el.title = title;
    el.replaceChildren(h('div.ag-quota-h', 'Claude usage'), ...rows.map((w) => { const p = parts(w); return h('div.ag-quota-row', p.label, p.bar, p.num, p.at); }));
  },
};
