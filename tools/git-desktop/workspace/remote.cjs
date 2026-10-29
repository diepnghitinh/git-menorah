'use strict';
// Remote access: một máy chủ HTTP nhỏ trong mạng LAN để điện thoại / máy khác xem và điều khiển
// các agent đang chạy qua trình duyệt (quét mã QR ở Settings → Remote access). MẶC ĐỊNH TẮT, và
// tắt lại mỗi lần mở app.
//
// Cổng này thực chất cho phép gõ vào terminal = chạy lệnh trên máy, nên ranh giới an toàn là:
//   · chỉ nhận kết nối từ địa chỉ riêng (LAN, loopback, Tailscale), nguồn khác bị từ chối;
//   · mọi /api/* cần "Authorization: Bearer <token>" 128 bit, so sánh hằng thời gian; sai nhiều
//     lần thì khóa IP một phút;
//   · token nằm ở #fragment của URL trong mã QR — trình duyệt không gửi fragment lên máy chủ nên
//     nó không vào log, không vào Referer; trang cất vào localStorage rồi xóa khỏi thanh địa chỉ;
//   · không mở được tiến trình mới: chỉ xem / gõ vào phiên ĐANG chạy. Transcript tra theo nodeId
//     ở phía máy chủ, không nhận đường dẫn hay session id từ trình duyệt;
//   · tệp tĩnh theo danh sách trắng cố định; CSP chặt, không CORS;
//   · HTTP trần, không TLS: chỉ nên bật trên mạng tin cậy (giao diện nói rõ điều này).
//
// Giao thức (JSON, trừ /api/term là NDJSON streaming):
//   GET  /api/info                     → { name, platform, version }
//   GET  /api/agents                   → { agents: [...] }  (cùng dữ liệu cột Agents)
//   GET  /api/chat?nodeId=&offset=     → kết quả chat-read của agentd
//   POST /api/input {nodeId, data}     → gõ vào phiên đang chạy
//   GET  /api/term?nodeId=             → dòng "init" (buffer + cỡ PTY) rồi "data" / "resize" /
//                                        "session" / "exit" / "ping"

const http = require('node:http');
const os = require('node:os');
const fs = require('node:fs');
const path = require('node:path');
const zlib = require('node:zlib');
const crypto = require('node:crypto');
const { qrSvg } = require('./qr.cjs');

const APP_DIR = path.join(__dirname, '..', 'app');
const XTERM_DIR = path.join(__dirname, '..', 'node_modules', '@xterm');
const PORTS = [4996, 4997, 4998, 4999, 5000, 5001, 5002, 5003, 5004, 5005];   // 4991–4995 là của trang Git
const BODY_MAX = 64 * 1024;
const INPUT_MAX = 48 * 1024;
const MAX_STREAMS = 24;
const BACKLOG_MAX = 4 * 1024 * 1024;       // máy xem nhận chậm hơn thế này thì cắt, nó tự nối lại
const ACTIVE_MS = 30_000;                  // thấy request trong khoảng này = "đang kết nối"
const PING_MS = 20_000;

const JS = 'text/javascript; charset=utf-8';
const CSS = 'text/css; charset=utf-8';
const FILES = new Map([
  ['/', [path.join(APP_DIR, 'remote.html'), 'text/html; charset=utf-8']],
  ['/remote.js', [path.join(APP_DIR, 'remote.js'), JS]],
  ['/remote.css', [path.join(APP_DIR, 'remote.css'), CSS]],
  ['/util.js', [path.join(APP_DIR, 'util.js'), JS]],
  ['/chat.js', [path.join(APP_DIR, 'chat.js'), JS]],
  ['/app.css', [path.join(APP_DIR, 'app.css'), CSS]],
  ['/vendor/xterm/css/xterm.css', [path.join(XTERM_DIR, 'xterm', 'css', 'xterm.css'), CSS]],
  ['/vendor/xterm/lib/xterm.js', [path.join(XTERM_DIR, 'xterm', 'lib', 'xterm.js'), JS]],
  ['/vendor/addon-unicode11/lib/addon-unicode11.js', [path.join(XTERM_DIR, 'addon-unicode11', 'lib', 'addon-unicode11.js'), JS]],
]);

// Địa chỉ riêng: 10/8, 172.16/12, 192.168/16, link-local, loopback, CGNAT 100.64/10 (Tailscale),
// IPv6 ULA fc00::/7, link-local fe80::/10, ::1. Còn lại (kể cả IP công cộng) bị từ chối.
function isLan(addr) {
  const a = String(addr || '').replace(/^::ffff:/i, '').toLowerCase();
  if (a.includes(':')) return a === '::1' || /^f[cd]/.test(a) || /^fe[89ab]/.test(a);
  const p = a.split('.').map(Number);
  if (p.length !== 4 || p.some((n) => !Number.isInteger(n) || n < 0 || n > 255)) return false;
  const [x, y] = p;
  return x === 10 || x === 127 || (x === 192 && y === 168) || (x === 172 && y >= 16 && y <= 31) || (x === 169 && y === 254) || (x === 100 && y >= 64 && y <= 127);
}

// Địa chỉ IPv4 riêng của máy, cái đáng dùng nhất (Wi-Fi / Ethernet) lên đầu; card ảo xuống cuối.
function addresses() {
  const virtual = /^(docker|veth|br-|vmnet|vboxnet|utun|awdl|llw|bridge|tun|tap|ppp|virbr|lo)/i;
  const virtual2 = /vethernet|vmware|virtualbox|hyper-v|wsl|loopback/i;
  const out = [];
  for (const [name, list] of Object.entries(os.networkInterfaces())) {
    for (const i of list || []) {
      if (i.family !== 'IPv4' || i.internal || i.address.startsWith('169.254.') || !isLan(i.address)) continue;
      out.push({ name, address: i.address, rank: virtual.test(name) || virtual2.test(name) ? 9 : i.address.startsWith('100.') ? 5 : 0 });
    }
  }
  return out.sort((a, b) => a.rank - b.rank).map(({ name, address }) => ({ name, address }));
}

function sameSecret(a, b) {
  const h = (s) => crypto.createHash('sha256').update(String(s)).digest();
  return crypto.timingSafeEqual(h(a), h(b));
}

function shortUa(ua = '') {
  const dev = /iPhone/.test(ua) ? 'iPhone' : /iPad/.test(ua) ? 'iPad' : /Android/.test(ua) ? 'Android' : /Mac OS X/.test(ua) ? 'Mac' : /Windows/.test(ua) ? 'Windows' : /Linux/.test(ua) ? 'Linux' : 'Device';
  const br = /Edg\//.test(ua) ? 'Edge' : /Firefox\/|FxiOS/.test(ua) ? 'Firefox' : /CriOS|Chrome\//.test(ua) ? 'Chrome' : /Safari\//.test(ua) ? 'Safari' : '';
  return br ? `${dev} · ${br}` : dev;
}

const HEADERS = {
  'cache-control': 'no-store',
  'x-content-type-options': 'nosniff',
  'referrer-policy': 'no-referrer',
  'cross-origin-resource-policy': 'same-origin',
  'x-frame-options': 'DENY',
};
const CSP = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

// deps: {
//   agents()           → Promise<[{nodeId, agent, sessionId, ...}]>  danh sách agent (cột Agents)
//   chat(q)            → Promise  chat-read của agentd
//   peek(nodeId)       → Promise<{buffer, total, cols, rows, sessionId}>  chỉ xem, không mở tiến trình
//   write(nodeId, s)   → boolean  false nếu phiên không chạy
//   taps               → Set<fn>  backend đẩy sự kiện PTY vào đây: {t:'data'|'exit'|'session'|'resize', nodeId, ...}
//   store              → { load(): {token, port}, save({token, port}) }
//   version, log
// }
function createRemote({ agents, chat, peek, write, taps, store, version, log = () => {} }) {
  let server = null;
  let port = 0;
  let address = '';               // địa chỉ người dùng chọn cho mã QR ('' = tự chọn)
  let error = '';
  let token = '';
  let pinger = null;
  const streams = new Set();      // { res, nodeId, ip }
  const clients = new Map();      // ip → { ip, ua, first, seen }
  const fails = new Map();        // ip → { n, first, until }

  const saved = () => store.load() || {};
  const ensureToken = () => {
    if (token) return token;
    token = /^[0-9a-f]{32}$/.test(saved().token || '') ? saved().token : '';
    if (!token) { token = crypto.randomBytes(16).toString('hex'); store.save({ ...saved(), token }); }
    return token;
  };

  // ── Danh sách agent: gộp nhiều máy cùng hỏi trong 1 giây thành một lần gọi agentd ──
  let cache = { at: 0, p: null };
  function agentsNow() {
    if (!cache.p || Date.now() - cache.at > 1000) {
      const mine = { at: Date.now(), p: Promise.resolve().then(agents) };
      mine.p.catch(() => { if (cache === mine) cache = { at: 0, p: null }; });
      cache = mine;
    }
    return cache.p;
  }

  // ── Trả lời ──
  function reply(req, res, code, type, body, extra = {}) {
    const buf = Buffer.isBuffer(body) ? body : Buffer.from(body);
    const head = { ...HEADERS, 'content-type': type, ...extra };
    if (buf.length > 2048 && /\bgzip\b/.test(req.headers['accept-encoding'] || '')) {
      zlib.gzip(buf, (err, z) => {
        if (res.destroyed) return;
        if (err) { res.writeHead(code, { ...head, 'content-length': buf.length }); res.end(buf); return; }
        res.writeHead(code, { ...head, 'content-encoding': 'gzip', vary: 'accept-encoding', 'content-length': z.length });
        res.end(z);
      });
      return;
    }
    res.writeHead(code, { ...head, 'content-length': buf.length });
    res.end(buf);
  }
  const json = (req, res, code, obj) => reply(req, res, code, 'application/json; charset=utf-8', JSON.stringify(obj));
  const fail = (req, res, code, msg) => json(req, res, code, { error: msg });

  function readBody(req) {
    return new Promise((resolve, reject) => {
      const parts = [];
      let n = 0;
      req.on('data', (c) => {
        n += c.length;
        if (n > BODY_MAX) { reject(Object.assign(new Error('Request too large'), { status: 413 })); req.destroy(); } else parts.push(c);
      });
      req.on('end', () => resolve(Buffer.concat(parts).toString('utf8')));
      req.on('error', reject);
    });
  }

  // ── Xác thực + khóa IP khi đoán sai ──
  function locked(ip) { const f = fails.get(ip); return !!f && f.until > Date.now(); }
  function bad(ip) {
    const now = Date.now();
    let f = fails.get(ip);
    if (!f || now - f.first > 60_000) f = { n: 0, first: now, until: 0 };
    if (++f.n >= 8) f.until = now + 60_000;
    fails.set(ip, f);
    if (fails.size > 500) for (const [k, v] of fails) if (v.until < now && now - v.first > 60_000) fails.delete(k);
  }
  function authed(req) {
    const m = /^Bearer ([\w.~+/=-]{1,200})$/.exec(req.headers.authorization || '');
    return !!m && sameSecret(m[1], ensureToken());
  }
  function touch(req, ip) {
    const c = clients.get(ip) || { ip, first: Date.now(), ua: '', seen: 0 };
    c.seen = Date.now();
    c.ua = shortUa(String(req.headers['user-agent'] || ''));
    clients.set(ip, c);
  }

  // ── Tệp tĩnh (danh sách trắng) ──
  function serveFile(req, res, urlPath) {
    const hit = FILES.get(urlPath);
    if (!hit) return fail(req, res, 404, 'Not found');
    fs.readFile(hit[0], (err, buf) => {
      if (err) return fail(req, res, 404, 'Not found');
      reply(req, res, 200, hit[1], buf, urlPath === '/' ? { 'content-security-policy': CSP } : {});
    });
  }

  // ── API ──
  async function api(req, res, url, ip) {
    if (locked(ip)) return fail(req, res, 429, 'Too many attempts — try again in a minute');
    if (!authed(req)) { bad(ip); return fail(req, res, 401, 'Unauthorized'); }
    touch(req, ip);
    const key = `${req.method} ${url.pathname}`;
    const nodeId = String(url.searchParams.get('nodeId') || '');
    try {
      if (key === 'GET /api/info') return json(req, res, 200, { name: os.hostname(), platform: process.platform, version });

      if (key === 'GET /api/agents') return json(req, res, 200, { agents: await agentsNow() });

      if (key === 'GET /api/chat') {
        const a = (await agentsNow()).find((x) => x.nodeId === nodeId);
        if (!a) return fail(req, res, 404, 'Unknown agent');
        const r = await chat({ nodeId: a.nodeId, agent: a.agent, sessionId: a.sessionId, offset: +url.searchParams.get('offset') || 0 });
        return json(req, res, 200, r);
      }

      if (key === 'POST /api/input') {
        let body;
        try { body = JSON.parse(await readBody(req)); } catch (e) { return fail(req, res, e.status || 400, e.status ? e.message : 'Bad request'); }
        if (typeof body?.nodeId !== 'string' || typeof body?.data !== 'string' || !body.data || body.data.length > INPUT_MAX) return fail(req, res, 400, 'Bad request');
        return write(body.nodeId, body.data) ? json(req, res, 200, { ok: true }) : fail(req, res, 409, 'Not running');
      }

      if (key === 'GET /api/term') return await openTerm(req, res, nodeId, ip);

      return fail(req, res, 404, 'Not found');
    } catch (e) {
      log(`remote: ${key} failed: ${e?.message || e}`);
      if (!res.headersSent) fail(req, res, 500, 'Server error');
    }
  }

  // Luồng terminal: "init" (buffer + cỡ PTY) rồi sự kiện trực tiếp. Đăng ký nghe TRƯỚC khi xin
  // snapshot để không rơi mất byte nào; byte nào đã nằm trong snapshot (end ≤ total) thì bỏ đi.
  async function openTerm(req, res, nodeId, ip) {
    if (streams.size >= MAX_STREAMS) return fail(req, res, 503, 'Too many open terminals');
    const waiting = [];
    let live = null;
    const tap = (ev) => { if (ev.nodeId !== nodeId) return; if (live) live(ev); else waiting.push(ev); };
    taps.add(tap);
    let snap;
    try { snap = await peek(nodeId); } catch { taps.delete(tap); return fail(req, res, 409, 'Not running'); }
    if (res.destroyed) { taps.delete(tap); return; }

    const stream = { res, nodeId, ip };
    streams.add(stream);
    res.on('close', () => { taps.delete(tap); streams.delete(stream); });
    req.socket.setNoDelay(true);
    res.writeHead(200, { ...HEADERS, 'content-type': 'application/x-ndjson; charset=utf-8' });
    const put = (o) => {
      if (res.destroyed || res.writableEnded) return;
      if (res.writableLength > BACKLOG_MAX) { res.destroy(); return; }
      res.write(JSON.stringify(o) + '\n');
    };
    const total = +snap.total || 0;
    put({ t: 'init', buffer: snap.buffer, cols: snap.cols, rows: snap.rows, sessionId: snap.sessionId, agent: snap.agent });

    const fresh = (ev) => {
      if (typeof ev.end !== 'number') return ev.data;                      // agentd cũ chưa báo "end"
      const start = ev.end - Buffer.byteLength(ev.data);
      if (ev.end <= total) return '';
      if (start >= total) return ev.data;
      return Buffer.from(ev.data, 'utf8').subarray(total - start).toString('utf8');
    };
    const onEvent = (ev) => {
      if (ev.t === 'data') { const d = fresh(ev); if (d) put({ t: 'data', data: d }); }
      else if (ev.t === 'resize') put({ t: 'resize', cols: ev.cols, rows: ev.rows });
      else if (ev.t === 'session') put({ t: 'session', sessionId: ev.sessionId });
      else if (ev.t === 'exit') { put({ t: 'exit', code: ev.code }); res.end(); }
    };
    for (const ev of waiting) onEvent(ev);
    live = onEvent;
  }

  // ── Máy chủ ──
  function handler(req, res) {
    const ip = req.socket.remoteAddress || '';
    if (!isLan(ip)) { res.writeHead(403, HEADERS); res.end('LAN only'); return; }
    if (req.method !== 'GET' && req.method !== 'HEAD' && req.method !== 'POST') { res.writeHead(405, HEADERS); res.end(); return; }
    let url;
    try { url = new URL(req.url, 'http://x'); } catch { res.writeHead(400, HEADERS); res.end(); return; }
    if (url.pathname.startsWith('/api/')) { api(req, res, url, ip); return; }
    if (req.method === 'POST') { res.writeHead(405, HEADERS); res.end(); return; }
    serveFile(req, res, url.pathname);
  }

  function listen(p) {
    return new Promise((resolve, reject) => {
      const s = http.createServer(handler);
      s.headersTimeout = 15_000;
      s.requestTimeout = 30_000;
      s.on('clientError', (e, sock) => sock.destroy());
      s.once('error', reject);
      s.listen(p, '0.0.0.0', () => { s.removeListener('error', reject); s.on('error', (e) => log(`remote: ${e.message}`)); resolve(s); });
    });
  }

  async function start() {
    if (server) return;
    error = '';
    ensureToken();
    for (const p of [...new Set([+saved().port || 0, ...PORTS].filter(Boolean))]) {
      try { server = await listen(p); port = p; break; } catch (e) { if (e.code !== 'EADDRINUSE') { error = e.message; break; } }
    }
    if (!server) { error = error || 'No free port (4996–5005)'; log(`remote: ${error}`); return; }
    if (saved().port !== port) store.save({ ...saved(), port });
    pinger = setInterval(() => { for (const s of streams) if (!s.res.destroyed) s.res.write('{"t":"ping"}\n'); }, PING_MS);
    pinger.unref?.();
    log(`remote: listening on :${port}`);
  }

  function stop() {
    if (!server) return;
    clearInterval(pinger);
    pinger = null;
    const s = server;
    server = null;
    for (const st of streams) st.res.destroy();
    streams.clear();
    clients.clear();
    s.close();
    s.closeAllConnections?.();
    log('remote: stopped');
  }

  // Token mới: máy đã quét mất quyền ngay (luồng đang mở bị cắt, request sau trả 401).
  function rotate() {
    token = crypto.randomBytes(16).toString('hex');
    store.save({ ...saved(), token });
    for (const st of streams) st.res.destroy();
    clients.clear();
    fails.clear();
  }

  function state() {
    const addrs = addresses();
    const addr = addrs.find((a) => a.address === address)?.address || addrs[0]?.address || '';
    const url = server && addr ? `http://${addr}:${port}/#t=${ensureToken()}` : '';
    const now = Date.now();
    return {
      on: !!server, port, error, addresses: addrs, address: addr, url,
      qr: url ? 'data:image/svg+xml;base64,' + Buffer.from(qrSvg(url)).toString('base64') : '',
      clients: [...clients.values()].filter((c) => now - c.seen < ACTIVE_MS || [...streams].some((s) => s.ip === c.ip))
        .sort((a, b) => b.seen - a.seen).map((c) => ({ ip: c.ip, ua: c.ua, since: c.first, seen: c.seen })),
    };
  }

  return {
    state,
    start,
    stop,
    rotate,
    setAddress: (a) => { address = String(a || ''); },
    get on() { return !!server; },
  };
}

module.exports = { createRemote, isLan, addresses };
