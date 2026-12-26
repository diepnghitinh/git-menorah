// DOM helpers. Everything that comes from git (paths, branch names, diff lines, messages) is untrusted:
// pages build nodes with h() / textContent. esc() is the one audited escape for the rare string template.

export const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

export const $ = (id) => document.getElementById(id);

// h('div', { class: 'x', title: t, dataset: { path }, on: { click: fn } }, 'text', node, [nodes…])
// Strings become text nodes, never markup. Event handlers only through `on` (no on* attributes).
export function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  if (attrs) for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'dataset') Object.assign(el.dataset, v);
    else if (k === 'on') for (const [ev, fn] of Object.entries(v)) el.addEventListener(ev, fn);
    else if (k === 'style') Object.assign(el.style, v);
    else if (k === 'text') el.textContent = v;
    else if (k === 'value') el.value = v;
    else if (/^on/i.test(k)) throw new Error('h(): use { on: { … } } for handlers');
    else if (k in el && typeof v !== 'string') el[k] = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  add(el, kids);
  return el;
}

export function add(el, kids) {
  for (const k of kids) {
    if (k == null || k === false) continue;
    if (Array.isArray(k)) add(el, k);
    else el.append(k.nodeType ? k : document.createTextNode(String(k)));
  }
  return el;
}

export function clear(el) { el.replaceChildren(); return el; }

export const normPath = (p) => String(p ?? '').replace(/\\/g, '/').replace(/\/+$/, '');

export const plural = (n, one, many = one + 's') => `${n} ${n === 1 ? one : many}`;

export async function copy(text) {
  try { await navigator.clipboard.writeText(text); return true; } catch { /* iframe without clipboard permission */ }
  const ta = h('textarea', { style: { position: 'fixed', opacity: '0' } });
  ta.value = text;
  document.body.append(ta);
  ta.select();
  let ok = false;
  try { ok = document.execCommand('copy'); } catch { /* nothing else to try */ }
  ta.remove();
  return ok;
}

// toast('Saved') · toast('Hunk discarded', { action: 'Undo', run: fn, ms: 8000 })
export function toast(msg, opt = {}) {
  let box = $('toasts');
  if (!box) document.body.append(box = h('div', { id: 'toasts', role: 'status', 'aria-live': 'polite' }));
  const el = h('div', { class: 'toast' }, h('span', null, msg));
  const done = () => el.remove();
  if (opt.action) el.append(h('button', { on: { click: () => { done(); opt.run?.(); } } }, opt.action));
  box.append(el);
  setTimeout(done, opt.ms || (opt.action ? 8000 : 3500));
  return done;
}

// Runs jobs with at most `n` in flight; newest request first when `lifo` (the card just scrolled into
// view matters more than the ones the user already passed).
export function pool(n, lifo = false) {
  const q = [];
  let live = 0;
  const pump = () => {
    while (live < n && q.length) {
      const j = lifo ? q.pop() : q.shift();
      live++;
      Promise.resolve().then(j.fn).then(j.ok, j.no).finally(() => { live--; pump(); });
    }
  };
  return (fn) => new Promise((ok, no) => { q.push({ fn, ok, no }); pump(); });
}

export const debounce = (fn, ms) => {
  let t;
  return (...a) => { clearTimeout(t); t = setTimeout(() => fn(...a), ms); };
};
