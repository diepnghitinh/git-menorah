// Remote access: một máy chủ HTTP nhỏ trong mạng LAN để điện thoại / máy khác xem và điều khiển
// các agent đang chạy qua trình duyệt (quét mã QR ở Settings → Remote access). MẶC ĐỊNH TẮT, và
// tắt lại mỗi lần mở app (trạng thái bật không được lưu: `Remote::new` luôn cho ra máy chủ đang tắt).
// Port của workspace/remote.cjs + workspace/qr.cjs.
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

mod net;
mod qr;
mod server;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub use net::{addresses, is_lan, Address};
pub use qr::{qr_matrix, qr_svg, try_qr_svg};

use server::Stream;

/// Cổng thử lần lượt khi bật (4991–4995 là của trang Git).
pub const PORTS: [u16; 10] = [4996, 4997, 4998, 4999, 5000, 5001, 5002, 5003, 5004, 5005];
pub const BODY_MAX: usize = 64 * 1024;
pub const INPUT_MAX: usize = 48 * 1024;
pub const MAX_STREAMS: usize = 24;
/// Máy xem nhận chậm hơn thế này thì cắt, nó tự nối lại.
pub const BACKLOG_MAX: usize = 4 * 1024 * 1024;
/// Thấy request trong khoảng này = "đang kết nối".
pub const ACTIVE_MS: u64 = 30_000;
pub const PING_MS: u64 = 20_000;

const FAIL_WINDOW: Duration = Duration::from_secs(60); // đếm lần sai trong một phút…
const FAIL_MAX: u32 = 8; //                               …đủ 8 lần thì khóa IP…
const LOCK_FOR: Duration = Duration::from_secs(60); //    …một phút
const FAILS_KEEP: usize = 500;

/// Những gì app cấp cho máy chủ — mỗi hàm ứng với một mục trong object `createRemote({...})` của
/// backend.cjs. Hàm nào cũng được phép chặn (gọi qua `spawn_blocking`), trừ `log`.
pub trait Host: Send + Sync + 'static {
    /// `agents()` — danh sách agent (cột Agents): mỗi phần tử `{nodeId, agent, sessionId, ...}`.
    fn agents(&self) -> Result<Vec<Value>, String>;
    /// `chat(q)` — chat-read của agentd; `q = {nodeId, agent, sessionId, offset}`, ba mục đầu lấy
    /// từ `agents()` ở phía máy chủ chứ không phải từ trình duyệt.
    fn chat(&self, q: Value) -> Result<Value, String>;
    /// `peek(nodeId)` → `{buffer, total, cols, rows, sessionId, agent}`. Chỉ xem, KHÔNG mở tiến
    /// trình; `Err` khi phiên không chạy.
    fn peek(&self, node_id: &str) -> Result<Value, String>;
    /// `write(nodeId, data)` — gõ vào phiên; `false` nếu phiên không chạy (không được tự mở phiên).
    fn write(&self, node_id: &str, data: &str) -> bool;
    /// `store.load()` → `{token, port}` đã lưu trong settings (`Value::Null` nếu chưa có).
    fn store_load(&self) -> Value;
    /// `store.save({token, port})`.
    fn store_save(&self, value: Value);
    /// `log(msg)` — gọi thẳng từ luồng async nên phải nhanh.
    fn log(&self, _msg: &str) {}
}

pub struct Options {
    /// Thư mục `app/` (remote.html, remote.js, remote.css, util.js, chat.js, app.css).
    pub app_dir: PathBuf,
    /// Thư mục `node_modules/@xterm` (xterm/…, addon-unicode11/…).
    pub xterm_dir: PathBuf,
    pub host: Arc<dyn Host>,
    /// Phiên bản app, trả ở /api/info.
    pub version: String,
}

/// Sự kiện PTY app đẩy vào cho trình duyệt đang xem terminal — như `tapRemote({t, nodeId, ...})`
/// của backend.cjs.
#[derive(Debug, Clone, PartialEq)]
pub enum TermEvent {
    /// `end`: số byte PTY đã phát tính đến hết đoạn này (agentd cũ chưa báo thì `None`).
    Data { data: String, end: Option<u64> },
    Resize { cols: u32, rows: u32 },
    Session { session_id: String },
    Exit { code: i64 },
}

struct Running {
    stop: watch::Sender<()>, // thả ra = dừng nhận kết nối, cắt mọi kết nối đang mở
    accept: JoinHandle<()>,
}

#[derive(Clone)]
struct Client {
    ip: String,
    ua: String,
    first: u64,
    seen: u64,
}

#[derive(Clone, Copy)]
struct Fail {
    n: u32,
    first: Instant,
    until: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct State {
    running: Option<Running>,
    port: u16,
    address: String, // địa chỉ người dùng chọn cho mã QR ('' = tự chọn)
    error: String,
    token: String,
    epoch: u64,                   // tăng mỗi lần đổi token / tắt: luồng xin trước đó không được mở nữa
    clients: Vec<Client>,         // theo thứ tự xuất hiện
    fails: HashMap<String, Fail>, // ip → số lần sai
}

pub(crate) enum Gate {
    Pass(u64),
    Locked,
    Denied,
}

impl State {
    // ── Xác thực + khóa IP khi đoán sai ──
    fn locked(&self, ip: &str, now: Instant) -> bool {
        self.fails.get(ip).and_then(|f| f.until).is_some_and(|until| until > now)
    }

    fn bad(&mut self, ip: &str, now: Instant) {
        let mut f = match self.fails.get(ip) {
            Some(f) if now.duration_since(f.first) <= FAIL_WINDOW => *f,
            _ => Fail { n: 0, first: now, until: None },
        };
        f.n += 1;
        if f.n >= FAIL_MAX {
            f.until = Some(now + LOCK_FOR);
        }
        self.fails.insert(ip.to_string(), f);
        if self.fails.len() > FAILS_KEEP {
            self.fails.retain(|_, v| !(v.until.is_none_or(|u| u < now) && now.duration_since(v.first) > FAIL_WINDOW));
        }
    }

    fn touch(&mut self, ip: &str, ua: &str) {
        let now = now_ms();
        let ua = net::short_ua(ua);
        match self.clients.iter_mut().find(|c| c.ip == ip) {
            Some(c) => {
                c.seen = now;
                c.ua = ua;
            }
            None => self.clients.push(Client { ip: ip.to_string(), ua, first: now, seen: now }),
        }
    }

    // Thứ tự y như bản gốc: đang khóa → 429 (kể cả token đúng); token sai → tính một lần; đúng → ghi nhận máy.
    pub(crate) fn gate(&mut self, ip: &str, authorization: &str, ua: &str, now: Instant) -> Gate {
        if self.locked(ip, now) {
            return Gate::Locked;
        }
        let ok = !self.token.is_empty() && net::bearer(authorization).is_some_and(|t| net::same_secret(t, &self.token));
        if !ok {
            self.bad(ip, now);
            return Gate::Denied;
        }
        self.touch(ip, ua);
        Gate::Pass(self.epoch)
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }
}

pub(crate) struct AgentsEntry {
    at: Instant,
    cell: tokio::sync::OnceCell<Result<Arc<Vec<Value>>, String>>,
}

pub(crate) struct Inner {
    pub(crate) host: Arc<dyn Host>,
    pub(crate) version: String,
    pub(crate) files: Vec<(&'static str, PathBuf, &'static str)>,
    life: tokio::sync::Mutex<()>, // bật / tắt lần lượt
    store: Mutex<()>,             // đọc–sửa–ghi settings lần lượt
    pub(crate) st: Mutex<State>,
    pub(crate) streams: Mutex<Vec<Arc<Stream>>>,
    agents: Mutex<Option<Arc<AgentsEntry>>>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(e.to_string()))
}

impl Inner {
    fn saved(&self) -> Map<String, Value> {
        match self.host.store_load() {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    // Chặn (gọi store): chỉ dùng trong spawn_blocking.
    fn ensure_token(&self) -> Result<String, String> {
        let _g = lock(&self.store);
        let have = lock(&self.st).token.clone();
        if !have.is_empty() {
            return Ok(have);
        }
        let mut saved = self.saved();
        let token = match saved.get("token").and_then(Value::as_str) {
            Some(t) if net::is_token(t) => t.to_string(),
            _ => {
                let t = net::new_token()?;
                saved.insert("token".into(), Value::String(t.clone()));
                self.host.store_save(Value::Object(saved));
                t
            }
        };
        lock(&self.st).token = token.clone();
        Ok(token)
    }

    // ── Danh sách agent: gộp nhiều máy cùng hỏi trong 1 giây thành một lần gọi agentd ──
    pub(crate) async fn agents_now(&self) -> Result<Arc<Vec<Value>>, String> {
        let entry = {
            let mut cache = lock(&self.agents);
            match &*cache {
                Some(e) if e.at.elapsed() <= Duration::from_millis(1000) => e.clone(),
                _ => {
                    let e = Arc::new(AgentsEntry { at: Instant::now(), cell: tokio::sync::OnceCell::new() });
                    *cache = Some(e.clone());
                    e
                }
            }
        };
        let host = self.host.clone();
        let r = entry.cell.get_or_init(|| async move { blocking(move || host.agents().map(Arc::new)).await }).await.clone();
        if r.is_err() {
            let mut cache = lock(&self.agents);
            if cache.as_ref().is_some_and(|e| Arc::ptr_eq(e, &entry)) {
                *cache = None;
            }
        }
        r
    }

    fn cut_streams(&self) {
        let all: Vec<Arc<Stream>> = std::mem::take(&mut *lock(&self.streams));
        for s in all {
            s.destroy();
        }
    }

    fn state(&self) -> Value {
        let addrs = addresses();
        let streams: Vec<String> = lock(&self.streams).iter().map(|s| s.ip.clone()).collect();
        let st = lock(&self.st);
        let addr = addrs.iter().find(|a| a.address == st.address).or(addrs.first()).map(|a| a.address.clone()).unwrap_or_default();
        let on = st.running.is_some();
        // Token luôn có sẵn khi máy chủ đang bật (start() lo trước khi nghe).
        let url = if on && !addr.is_empty() && !st.token.is_empty() { format!("http://{addr}:{}/#t={}", st.port, st.token) } else { String::new() };
        let qr = match url.is_empty() {
            true => String::new(),
            false => try_qr_svg(&url, 4).map(|svg| format!("data:image/svg+xml;base64,{}", net::base64(svg.as_bytes()))).unwrap_or_default(),
        };
        let now = now_ms();
        let mut clients: Vec<&Client> = st.clients.iter().filter(|c| now.saturating_sub(c.seen) < ACTIVE_MS || streams.contains(&c.ip)).collect();
        clients.sort_by_key(|c| std::cmp::Reverse(c.seen));
        json!({
            "on": on,
            "port": st.port,
            "error": st.error,
            "addresses": addrs.iter().map(|a| json!({ "name": a.name, "address": a.address })).collect::<Vec<_>>(),
            "address": addr,
            "url": url,
            "qr": qr,
            "clients": clients.iter().map(|c| json!({ "ip": c.ip, "ua": c.ua, "since": c.first, "seen": c.seen })).collect::<Vec<_>>(),
        })
    }
}

/// Máy chủ Remote access. Tạo ra là đang tắt; chỉ `set({on:true})` / `start()` mới mở cổng.
#[derive(Clone)]
pub struct Remote {
    inner: Arc<Inner>,
}

impl Remote {
    pub fn new(opts: Options) -> Remote {
        const JS: &str = "text/javascript; charset=utf-8";
        const CSS: &str = "text/css; charset=utf-8";
        let (app, xterm) = (&opts.app_dir, &opts.xterm_dir);
        // Danh sách trắng cố định: ngoài mấy đường dẫn này không phục vụ tệp nào khác.
        let files = vec![
            ("/", app.join("remote.html"), "text/html; charset=utf-8"),
            ("/remote.js", app.join("remote.js"), JS),
            ("/remote.css", app.join("remote.css"), CSS),
            ("/util.js", app.join("util.js"), JS),
            ("/chat.js", app.join("chat.js"), JS),
            ("/app.css", app.join("app.css"), CSS),
            ("/vendor/xterm/css/xterm.css", xterm.join("xterm").join("css").join("xterm.css"), CSS),
            ("/vendor/xterm/lib/xterm.js", xterm.join("xterm").join("lib").join("xterm.js"), JS),
            ("/vendor/addon-unicode11/lib/addon-unicode11.js", xterm.join("addon-unicode11").join("lib").join("addon-unicode11.js"), JS),
        ];
        Remote {
            inner: Arc::new(Inner {
                host: opts.host,
                version: opts.version,
                files,
                life: tokio::sync::Mutex::new(()),
                store: Mutex::new(()),
                st: Mutex::new(State::default()),
                streams: Mutex::new(Vec::new()),
                agents: Mutex::new(None),
            }),
        }
    }

    /// `ws:remote-state` → `{on, port, error, addresses:[{name,address}], address, url, qr, clients:[{ip,ua,since,seen}]}`.
    pub async fn state(&self) -> Value {
        self.inner.state()
    }

    /// `ws:remote-set`: `x = {address?: string, on?: bool}` như renderer gửi; trả trạng thái mới.
    pub async fn set(&self, x: Value) -> Result<Value, String> {
        if let Some(a) = x.get("address").and_then(Value::as_str) {
            self.set_address(a);
        }
        match x.get("on") {
            Some(Value::Bool(true)) => self.start().await,
            Some(Value::Bool(false)) => self.stop().await,
            _ => {}
        }
        Ok(self.inner.state())
    }

    /// `ws:remote-rotate`. Token mới: máy đã quét mất quyền ngay (luồng đang mở bị cắt, request
    /// sau trả 401).
    pub async fn rotate(&self) -> Result<Value, String> {
        let token = net::new_token()?;
        {
            let mut st = lock(&self.inner.st);
            st.token = token.clone();
            st.epoch += 1;
            st.clients.clear();
            st.fails.clear();
        }
        self.inner.cut_streams();
        let inner = self.inner.clone();
        blocking(move || {
            let _g = lock(&inner.store);
            let mut saved = inner.saved();
            saved.insert("token".into(), Value::String(token));
            inner.host.store_save(Value::Object(saved));
            Ok(())
        })
        .await?;
        Ok(self.inner.state())
    }

    /// Mở cổng (không làm gì nếu đang bật). Lỗi không ném ra mà nằm ở `state().error`, như bản JS.
    pub async fn start(&self) {
        let inner = &self.inner;
        let _life = inner.life.lock().await;
        {
            let mut st = lock(&inner.st);
            if st.running.is_some() {
                return;
            }
            st.error.clear();
        }
        let fail = |error: String| {
            inner.host.log(&format!("remote: {error}"));
            lock(&inner.st).error = error;
        };
        let i = inner.clone();
        let saved = match blocking(move || i.ensure_token().map(|_| i.saved())).await {
            Ok(saved) => saved,
            Err(e) => return fail(e),
        };
        // Cổng lần trước lên đầu để liên kết đã lưu trên điện thoại còn dùng được.
        let last = saved.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).unwrap_or(0);
        let mut ports: Vec<u16> = Vec::new();
        for p in std::iter::once(last).chain(PORTS) {
            if p != 0 && !ports.contains(&p) {
                ports.push(p);
            }
        }
        let mut found = None;
        let mut error = String::new();
        for p in ports {
            match TcpListener::bind(("0.0.0.0", p)).await {
                Ok(l) => {
                    found = Some((l, p));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {}
                Err(e) => {
                    error = e.to_string();
                    break;
                }
            }
        }
        let Some((listener, port)) = found else {
            return fail(if error.is_empty() { "No free port (4996–5005)".to_string() } else { error });
        };
        if saved.get("port").and_then(Value::as_u64) != Some(u64::from(port)) {
            let i = inner.clone();
            let _ = blocking(move || {
                let _g = lock(&i.store);
                let mut saved = i.saved();
                saved.insert("port".into(), json!(port));
                i.host.store_save(Value::Object(saved));
                Ok(())
            })
            .await;
        }
        let (stop, stopped) = watch::channel(());
        tokio::spawn(server::pinger(inner.clone(), stopped.clone()));
        let accept = tokio::spawn(server::serve(inner.clone(), listener, stopped));
        {
            let mut st = lock(&inner.st);
            st.port = port;
            st.running = Some(Running { stop, accept });
        }
        inner.host.log(&format!("remote: listening on :{port}"));
    }

    /// Đóng cổng, cắt mọi kết nối và luồng terminal. Trả về khi cổng đã thật sự được nhả.
    pub async fn stop(&self) {
        let inner = &self.inner;
        let _life = inner.life.lock().await;
        let running = {
            let mut st = lock(&inner.st);
            let Some(r) = st.running.take() else { return };
            st.epoch += 1;
            st.clients.clear();
            r
        };
        drop(running.stop);
        inner.cut_streams();
        let _ = running.accept.await;
        inner.host.log("remote: stopped");
    }

    /// Gọi lúc thoát app (thay cho `remote.stop()` ở `will-quit`).
    pub async fn shutdown(&self) {
        self.stop().await;
    }

    /// Địa chỉ dùng cho mã QR khi máy có nhiều card mạng ('' = tự chọn).
    pub fn set_address(&self, address: &str) {
        lock(&self.inner.st).address = address.to_string();
    }

    pub fn is_on(&self) -> bool {
        lock(&self.inner.st).running.is_some()
    }

    /// Có trình duyệt nào đang xem terminal không (như `remoteTaps.size` ở backend.cjs) — không có
    /// thì app khỏi phải dựng sự kiện.
    pub fn has_taps(&self) -> bool {
        !lock(&self.inner.streams).is_empty()
    }

    /// Đẩy một sự kiện PTY của `node_id` cho các trình duyệt đang xem terminal đó. Không chặn,
    /// gọi được từ luồng bất kỳ; không ai xem thì bỏ qua.
    pub fn push(&self, node_id: &str, ev: TermEvent) {
        let hit: Vec<Arc<Stream>> = lock(&self.inner.streams).iter().filter(|s| s.node_id == node_id).cloned().collect();
        for s in hit {
            s.push(&ev);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_wrong_tokens_lock_the_ip_for_a_minute() {
        let mut st = State { token: "0123456789abcdef0123456789abcdef".into(), ..State::default() };
        let good = "Bearer 0123456789abcdef0123456789abcdef";
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);

        for i in 0..7 {
            assert!(matches!(st.gate("10.0.0.9", "Bearer nope", "", at(i)), Gate::Denied));
        }
        // Chưa đủ 8 lần: token đúng vẫn vào, và không xóa số lần sai đã đếm.
        assert!(matches!(st.gate("10.0.0.9", good, "", at(7)), Gate::Pass(_)));
        assert!(matches!(st.gate("10.0.0.9", "", "", at(8)), Gate::Denied));
        // Lần sai thứ 8 khóa IP: token đúng cũng bị từ chối trong một phút kể từ lúc đó.
        assert!(matches!(st.gate("10.0.0.9", good, "", at(9)), Gate::Locked));
        assert!(matches!(st.gate("10.0.0.9", good, "", at(67)), Gate::Locked));
        // IP khác không bị ảnh hưởng.
        assert!(matches!(st.gate("10.0.0.10", good, "", at(9)), Gate::Pass(_)));
        // Hết một phút thì mở lại, đếm lại từ đầu.
        assert!(matches!(st.gate("10.0.0.9", good, "", at(69)), Gate::Pass(_)));
        for i in 0..7 {
            assert!(matches!(st.gate("10.0.0.9", "Bearer nope", "", at(70 + i)), Gate::Denied));
        }
        assert!(matches!(st.gate("10.0.0.9", good, "", at(78)), Gate::Pass(_)));
    }

    #[test]
    fn slow_guessing_is_counted_per_minute() {
        let mut st = State { token: "0123456789abcdef0123456789abcdef".into(), ..State::default() };
        let t0 = Instant::now();
        // 7 lần sai trong một phút rồi nghỉ: cửa sổ mới, không cộng dồn.
        for i in 0..7 {
            assert!(matches!(st.gate("10.0.0.9", "Bearer x", "", t0 + Duration::from_secs(i)), Gate::Denied));
        }
        for i in 0..7 {
            assert!(matches!(st.gate("10.0.0.9", "Bearer x", "", t0 + Duration::from_secs(61 + i)), Gate::Denied));
        }
        assert!(!st.locked("10.0.0.9", t0 + Duration::from_secs(70)));
    }

    #[test]
    fn an_empty_token_never_matches() {
        let mut st = State::default();
        assert!(matches!(st.gate("10.0.0.9", "Bearer ", "", Instant::now()), Gate::Denied));
        assert!(matches!(st.gate("10.0.0.9", "", "", Instant::now()), Gate::Denied));
    }

    #[test]
    fn the_fail_table_is_trimmed() {
        let mut st = State { token: "t".into(), ..State::default() };
        let t0 = Instant::now();
        for i in 0..FAILS_KEEP {
            st.bad(&format!("10.0.{}.{}", i / 250, i % 250), t0);
        }
        assert_eq!(st.fails.len(), FAILS_KEEP);
        // Quá 500 mục: bỏ những mục đã hết hạn (cũ hơn một phút và không còn khóa).
        st.bad("10.9.9.9", t0 + Duration::from_secs(61));
        assert_eq!(st.fails.len(), 1);
    }
}
