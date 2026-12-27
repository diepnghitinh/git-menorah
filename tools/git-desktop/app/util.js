// Tiện ích dùng chung cho trang app: dựng DOM, icon, markdown gọn, toast, hộp thoại, trích
// đường dẫn tệp kéo thả.
'use strict';

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

// h('div.cls#id', { onclick, title, ... }, ...children) — đủ dùng, khỏi framework.
function h(tag, attrs, ...kids) {
  const m = tag.match(/^([a-z0-9]+)?((?:[.#][\w-]+)*)$/i);
  const el = document.createElement(m[1] || 'div');
  for (const part of m[2].match(/[.#][\w-]+/g) || []) part[0] === '.' ? el.classList.add(part.slice(1)) : (el.id = part.slice(1));
  if (attrs && (typeof attrs !== 'object' || attrs instanceof Node || Array.isArray(attrs))) { kids.unshift(attrs); attrs = null; }
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'html') el.innerHTML = v;
    else if (k === 'dataset') Object.assign(el.dataset, v);
    else if (k in el && typeof v !== 'string') el[k] = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const k of kids.flat(Infinity)) if (k != null && k !== false) el.append(k instanceof Node ? k : String(k));
  return el;
}

const ICON = {
  close: '<path d="M18 6 6 18M6 6l12 12"/>',
  play: '<path d="m6 4 14 8-14 8V4Z"/>',
  restart: '<path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5"/>',
  focus: '<path d="M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7"/>',
  send: '<path d="m5 12 14-7-4 14-3-6-7-1Z"/>',
  folder: '<path d="M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.7-.9l-.8-1.2A2 2 0 0 0 7.9 3H4a2 2 0 0 0-2 2v13c0 1.1.9 2 2 2Z"/>',
  branch: '<circle cx="6" cy="6" r="2.5"/><circle cx="6" cy="18" r="2.5"/><circle cx="18" cy="8" r="2.5"/><path d="M6 8.5v7M18 10.5c0 4-6 3-11 5.5"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  chev: '<path d="m6 9 6 6 6-6"/>',
  note: '<path d="M15.5 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V8.5L15.5 3Z"/><path d="M15 3v6h6"/>',
  check: '<path d="m5 12 5 5L20 7"/>',
  download: '<path d="M12 3v12M7 10l5 5 5-5"/><path d="M5 21h14"/>',
  user: '<circle cx="12" cy="8" r="4"/><path d="M4 21a8 8 0 0 1 16 0"/>',
  clock: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
  bolt: '<path d="M13 2 4 14h7l-1 8 9-12h-7l1-8Z"/>',
  cloud: '<path d="M17.5 19H7a5 5 0 1 1 1.6-9.7A6 6 0 0 1 20 11a4 4 0 0 1-2.5 8Z"/>',
  server: '<rect x="3" y="4" width="18" height="7" rx="2"/><rect x="3" y="13" width="18" height="7" rx="2"/><path d="M7 7.5h.01M7 16.5h.01"/>',
  pencil: '<path d="M4 20h4L19 9a2.8 2.8 0 0 0-4-4L4 16v4Z"/><path d="m13.5 6.5 4 4"/>',
  more: '<circle cx="5" cy="12" r="1"/><circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/>',
  eye: '<path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12Z"/><circle cx="12" cy="12" r="3"/>',
  route: '<path d="M12 21v-7L7 9V4M12 14l5-5V4"/><path d="m4 7 3-3 3 3M14 7l3-3 3 3"/>',
  info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 8h.01"/>',
  shield: '<path d="M12 3 5 6v5c0 4.5 3 8.3 7 9.5 4-1.2 7-5 7-9.5V6l-7-3Z"/><path d="m9 12 2 2 4-4"/>',
  external: '<path d="M14 4h6v6M20 4l-9 9"/><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/>',
  copy: '<rect x="8" y="8" width="13" height="13" rx="2"/><path d="M16 8V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h3"/>',
  keyboard: '<rect x="2" y="5" width="20" height="14" rx="2"/><path d="M6 9h.01M10 9h.01M14 9h.01M18 9h.01M6 13h.01M18 13h.01M10 13h4M7 16h10"/>',
  grid: '<rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/>',
  pulse: '<path d="M3 12h4l3-8 4 16 3-8h4"/>',
  chart: '<path d="M4 20h16"/><path d="M7 16v-5M12 16V6M17 16v-8"/>',
  plug: '<path d="M9 2v5M15 2v5"/><path d="M6 7h12v4a6 6 0 0 1-12 0V7Z"/><path d="M12 17v5"/>',
  sliders: '<path d="M4 6h9M17 6h3M4 12h3M11 12h9M4 18h11M19 18h1"/><circle cx="15" cy="6" r="2"/><circle cx="9" cy="12" r="2"/><circle cx="17" cy="18" r="2"/>',
};
const icon = (name, cls = '') => { const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); s.setAttribute('viewBox', '0 0 24 24'); s.setAttribute('class', `i ${cls}`); s.innerHTML = ICON[name]; return s; };

const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

// Markdown gọn cho tin của agent: khối code, code dòng, đậm/nghiêng, tiêu đề, danh sách, bảng.
// Thoát HTML trước rồi mới thay — không có chỗ nào chèn HTML thô từ transcript.
function md(src) {
  const blocks = [];
  // Khối code kèm thanh tên ngôn ngữ + nút Copy (khung Chat bắt click .code-copy).
  let s = esc(src).replace(/```([^\n]*)\n([\s\S]*?)(?:```|$)/g, (_, lang, code) => {
    lang = (lang.trim().match(/^[\w+#.-]{1,20}/) || [''])[0];
    blocks.push(`<div class="code"><div class="code-head"><span>${lang || 'code'}</span><button type="button" class="code-copy">Copy</button></div><pre><code>${code.replace(/\n$/, '')}</code></pre></div>`);
    return `\u0000${blocks.length - 1}\u0000`;
  });
  const inline = (t) => t
    .replace(/`([^`\n]+)`/g, '<code>$1</code>')
    .replace(/\*\*([^*\n]+)\*\*/g, '<b>$1</b>')
    .replace(/(^|[\s(])\*([^*\n]+)\*(?=[\s).,:;!?]|$)/g, '$1<i>$2</i>');
  const out = [];
  const lines = s.split('\n');
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    if (/^\u0000\d+\u0000$/.test(l.trim())) { out.push(l.trim()); continue; }
    const hd = l.match(/^(#{1,4})\s+(.*)$/);
    if (hd) { out.push(`<h${hd[1].length + 1}>${inline(hd[2])}</h${hd[1].length + 1}>`); continue; }
    if (/^\s*\|.*\|\s*$/.test(l) && /^\s*\|[\s:|-]+\|\s*$/.test(lines[i + 1] || '')) {
      const row = (r, tg) => `<tr>${r.trim().replace(/^\||\|$/g, '').split('|').map((c) => `<${tg}>${inline(c.trim())}</${tg}>`).join('')}</tr>`;
      let t = `<div class="tbl"><table><thead>${row(l, 'th')}</thead><tbody>`; i += 2;
      while (i < lines.length && /^\s*\|.*\|\s*$/.test(lines[i])) t += row(lines[i++], 'td');
      i--; out.push(`${t}</tbody></table></div>`); continue;
    }
    if (/^\s*([-*]|\d+\.)\s+/.test(l)) {
      const ordered = /^\s*\d+\./.test(l);
      let t = ordered ? '<ol>' : '<ul>';
      while (i < lines.length && /^\s*([-*]|\d+\.)\s+/.test(lines[i])) t += `<li>${inline(lines[i++].replace(/^\s*([-*]|\d+\.)\s+/, ''))}</li>`;
      i--; out.push(t + (ordered ? '</ol>' : '</ul>')); continue;
    }
    if (!l.trim()) { out.push(''); continue; }
    let p = inline(l);
    while (i + 1 < lines.length && lines[i + 1].trim() && !/^(#{1,4}\s|\s*([-*]|\d+\.)\s|\s*\||\u0000)/.test(lines[i + 1])) p += `<br>${inline(lines[++i])}`;
    out.push(`<p>${p}</p>`);
  }
  return out.join('').replace(/\u0000(\d+)\u0000/g, (_, n) => blocks[n]);
}

// Chép vào clipboard rồi báo bằng toast — what: tên thứ vừa chép ("Path", "Command"…).
async function copyText(text, what = 'Text') {
  try { await navigator.clipboard.writeText(String(text)); toast(`${what} copied`, 1600); }
  catch { toast('Could not copy to the clipboard.'); }
}

let toastT = null;
function toast(msg, ms = 2800) {
  const t = $('#toast');
  t.textContent = msg; t.hidden = false;
  clearTimeout(toastT); toastT = setTimeout(() => { t.hidden = true; }, ms);
}

// Hộp thoại nhỏ: build(dialogEl, close) dựng nội dung, trả Promise kết quả close(x).
function modal(build) {
  return new Promise((resolve) => {
    const m = $('#modal');
    const d = h('div.dialog');
    const close = (v) => { m.hidden = true; m.innerHTML = ''; document.removeEventListener('keydown', onKey, true); resolve(v); };
    const onKey = (e) => { if (e.key === 'Escape') { e.stopPropagation(); close(null); } };
    document.addEventListener('keydown', onKey, true);
    m.onclick = (e) => { if (e.target === m) close(null); };
    m.innerHTML = ''; m.append(d); m.hidden = false;
    build(d, close);
    d.querySelector('input,select,textarea,button.primary')?.focus();
  });
}

function confirmBox(title, text, okLabel = 'OK', danger = false) {
  return modal((d, close) => d.append(
    h('h3', title), h('p', text),
    h('div.actions', h('button', { onclick: () => close(false) }, 'Cancel'), h(`button.primary`, { style: danger ? 'background:var(--danger);border-color:var(--danger)' : null, onclick: () => close(true) }, okLabel)),
  ));
}

// Đường dẫn chèn vào terminal: macOS/Linux thoát bằng \ như khi kéo tệp vào Terminal.app
// (Claude Code nhận ra đường dẫn ảnh dạng này), Windows bọc nháy kép.
const quotePath = (p, win) => (win ? (/[\s&()]/.test(p) ? `"${p}"` : p) : p.replace(/([^\w@%+=:,./-])/g, '\\$1'));

const isImage = (p) => /\.(png|jpe?g|gif|webp|bmp)$/i.test(p || '');

// Tệp từ một sự kiện thả: tệp thật (có đường dẫn), ảnh kéo từ ô Ảnh vừa chụp (kiểu riêng),
// hoặc dữ liệu không có đường dẫn (ảnh kéo từ trình duyệt) → ghi vào uploads/.
//
// The Rust shell cannot map a File to its path (pathOf returns ''), so there the native side is
// asked for the paths of the drag / the clipboard (kind: 'drag' | 'clipboard'). Everything the
// event offers is read first: a DataTransfer is empty once the handler has awaited.
// realOnly (Rust shell only): never write bytes to uploads/ — for a paste that also carries text,
// where the caller pastes the text when no real file turns up.
//
// macOS removes a screenshot preview (the thumbnail in the screen corner) moments after it is
// dropped — by the time the drop has asked the native side for the path, the file can be gone.
// So the Rust shell is told while the drag still hovers over the window: it copies such files to
// uploads/ right then, and the drop gets that copy. `hovered` is what the last look returned,
// for a drop whose pasteboard no longer resolves to a file.
const hovered = { at: 0, paths: [] };
if (typeof window.menorah?.nativePaths === 'function') {
  let asked = 0;
  const look = (e) => {
    const now = Date.now();
    if (now - asked < 400 || ![...(e.dataTransfer?.types || [])].includes('Files')) return;
    asked = now;
    window.menorah.nativePaths('hover').then((p) => {
      if (Array.isArray(p) && p.length) { hovered.at = Date.now(); hovered.paths = p; }
    }).catch(() => {});
  };
  document.addEventListener('dragenter', look, true);
  document.addEventListener('dragover', look, true);
}

async function droppedPaths(dt, kind = 'drag', realOnly = false) {
  const own = dt.getData('application/x-menorah-path');
  if (own) return [own];
  const files = [...(dt.files || [])];
  const uris = (dt.getData('text/uri-list') || '').split('\n').map((l) => l.trim()).filter((l) => l.startsWith('file://'));
  const fromUri = (u) => decodeURIComponent(new URL(u).pathname);
  const save = async (f) => {
    let bytes;
    try { bytes = new Uint8Array(await f.arrayBuffer()); }
    catch { throw new Error(`Could not read ${f.name || 'the dropped file'} — it was removed before the app got to it. Drop it again.`); }
    return window.menorah.saveFile(bytes, f.name || 'dropped.png');
  };
  const out = [];
  if (typeof window.menorah.nativePaths === 'function') {
    const plain = kind === 'drag' ? dt.getData('text/plain') || '' : '';
    if (files.length || uris.length) {
      let real = [];
      try { real = await window.menorah.nativePaths(kind); } catch {}
      real = (Array.isArray(real) ? real : []).filter((p) => typeof p === 'string' && p);
      if (kind === 'drag') {
        if (!real.length && files.length && Date.now() - hovered.at < 3000) real = hovered.paths;
        hovered.at = 0;
      }
      if (real.length) return window.menorah.stash(real);
    }
    for (const u of uris) { try { out.push(fromUri(u)); } catch {} }
    // A drag whose text is nothing but absolute paths (some file managers offer only that).
    const lines = plain.split('\n').map((l) => l.trim()).filter(Boolean);
    if (!out.length && files.length && lines.length && lines.every((l) => /^(\/|[A-Za-z]:[\\/])/.test(l))) out.push(...lines);
    if (!out.length && !realOnly) for (const f of files) if (f.size) out.push(await save(f));
    return out.length ? window.menorah.stash(out) : [];
  }
  for (const f of files) {
    const p = window.menorah.pathOf(f);
    if (p) out.push(p);
    else if (f.size) out.push(await save(f));
  }
  if (!out.length && uris.length) out.push(fromUri(uris[0]));
  return out.length ? window.menorah.stash(out) : [];
}

// A paste the caller has to handle itself (files, an image) → { text, realOnly, any }; null = plain
// text, leave it to the default paste. Electron: exactly the old rule (text wins unless a real file
// is on the clipboard). Rust shell: a File has no path, so a paste with both files and text is
// taken over — real paths win (droppedPaths with realOnly), otherwise the caller inserts `text`.
function pasteIntent(dt) {
  const native = typeof window.menorah.nativePaths === 'function';
  const hasText = dt.types.includes('text/plain');
  const real = [...dt.files].some((f) => window.menorah.pathOf(f));
  if (hasText && !real && !(native && dt.files.length)) return null;
  return { text: native && hasText ? dt.getData('text/plain') : '', realOnly: native && hasText && !real, any: dt.files.length > 0 };
}

function timeAgo(ms) {
  const m = Math.round((Date.now() - ms) / 60000);
  if (m < 1) return 'just now';
  if (m < 60) return `${m} min ago`;
  const h_ = Math.round(m / 60);
  return h_ < 24 ? `${h_} h ago` : `${Math.round(h_ / 24)} d ago`;
}

// ipcRenderer.invoke errors carry an "Error invoking remote method '…': Error: " prefix — drop it.
const errText = (e) => String(e?.message || e).replace(/^Error invoking remote method '[^']+': (Error: )?/, '');

// Bấm link trang .html cục bộ trong terminal (app/termlinks.js): tệp trong repo / worktree mở bằng
// cửa sổ xem /git-view, tệp khác bằng trình duyệt của máy. Tương đối thì tính từ thư mục terminal mở ra.
function openTermLink(text, cwd) {
  if (typeof text !== 'string' || !text || text.length > 4096 || typeof cwd !== 'string') return;
  Promise.resolve(window.menorah.openLink?.(text, cwd)).catch((e) => toast(errText(e)));
}

const debounce = (fn, ms) => { let t; return (...a) => { clearTimeout(t); t = setTimeout(() => fn(...a), ms); }; };

// ─── Plugin gõ tiếng Việt (app/vnkey.js) ────────────────────────────────────
// Một cài đặt cho cả app: terminal, ô nhập, note, và trang Git (app chuyển qua postMessage).
// enabled = plugin bật (rail › Plugins); method 'telex' | 'vni'; on = công tắc VI/EN (⌃⇧);
// auto = ô nhập nhường bộ gõ của máy; modern = đặt dấu kiểu mới (hoà, thuỷ). Mặc định bật khi máy
// dùng tiếng Việt. Bản 1.0.8 tắt bằng method 'off' — đọc lại thành enabled.
// Terminal trên macOS luôn ưu tiên bộ gõ tích hợp: có GoTiengViet, OpenKey… chạy thì lúc terminal
// focus app bật Secure Keyboard Entry để bộ gõ kia không thấy phím (gõ hai lần là hỏng dấu).
// Windows / Linux không chặn được nên terminal cũng nhường như ô nhập.
const vnInput = {
  cfg: (() => {
    let s = {};
    try { s = JSON.parse(localStorage.getItem('menorah.vnkey')) || {}; } catch {}
    const vi = (navigator.languages || []).some((l) => /^vi\b/i.test(l));
    return { on: true, auto: true, modern: false, ...s,
      enabled: s.enabled ?? (s.method ? s.method !== 'off' : vi), method: s.method === 'vni' ? 'vni' : 'telex' };
  })(),
  system: null,     // bộ gõ của máy đang chạy (UniKey, OpenKey…) — tiến trình chính dò
  foreign: false,   // phím tới đã là chữ Việt: có bộ gõ khác gõ hộ (kể cả bộ gõ dò không ra)
  mac: /^Mac/.test(navigator.platform),
  focused: new Set(),   // nơi có terminal đang focus: 'app', 'git'
  secure: false,
  subs: new Set(),
  // Ô nhập ('field') nhường bộ gõ của máy theo auto; terminal ('term') trên macOS thì không.
  yielded(where = 'field') { return !(where === 'term' && this.mac) && this.cfg.auto && !!(this.system || this.foreign); },
  // Phương thức dùng thật lúc này cho VnKey.attach ('term') / attachFields ('field'; ô soạn Chat của agent là 'term').
  config(where = 'field') { const c = vnInput.cfg; return { method: c.enabled && c.on && !vnInput.yielded(where) ? c.method : 'off', modern: c.modern }; },
  set(patch) { Object.assign(this.cfg, patch); localStorage.setItem('menorah.vnkey', JSON.stringify(this.cfg)); this.emit(); },
  toggle() {
    if (!this.cfg.enabled) return;
    if (!this.mac && this.cfg.auto && this.system) return toast(`${this.system} is typing Vietnamese on this computer — the built-in typing stays off.`);
    if (!this.mac && this.cfg.auto && this.foreign) { this.foreign = false; return this.set({ on: true }); }
    this.set({ on: !this.cfg.on });
  },
  foreignSeen() { if (!this.foreign) { this.foreign = true; this.emit(); } },
  // Terminal ở `src` vừa focus / rời focus.
  termFocus(src, on) { if (on) this.focused.add(src); else this.focused.delete(src); this.guard(); },
  // Chặn bộ gõ của máy chỉ khi cần: plugin bật, terminal đang focus, và có bộ gõ khác.
  guard() {
    const want = this.mac && this.cfg.enabled && this.focused.size > 0 && !!(this.system || this.foreign);
    if (want !== this.secure) { this.secure = want; window.menorah.secureInput?.(want); }
  },
  async probe() {
    let s = null;
    try { s = await window.menorah.vnIme(); } catch {}
    if (s !== this.system) { this.system = s; this.emit(); }
  },
  emit() { this.guard(); for (const fn of this.subs) fn(); },
  listen(fn) { this.subs.add(fn); return () => this.subs.delete(fn); },
};
