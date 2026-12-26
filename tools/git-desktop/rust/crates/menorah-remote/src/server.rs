// Phần HTTP của remote.cjs: nhận kết nối, kiểm nguồn + token, tệp tĩnh, API và luồng terminal.
use std::borrow::Cow;
use std::convert::Infallible;
use std::future::poll_fn;
use std::io::Write;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use hyper::body::{Body, Bytes, Frame, SizeHint};
use hyper::header::{HeaderName, HeaderValue, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, USER_AGENT, VARY};
use hyper::{HeaderMap, Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::{watch, Notify};

use crate::{blocking, lock, net, Gate, Inner, TermEvent, BACKLOG_MAX, BODY_MAX, INPUT_MAX, MAX_STREAMS, PING_MS};

const HEADERS_TIMEOUT: Duration = Duration::from_secs(15); // chưa gửi xong header trong ngần này thì cắt
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30); // cả request (header + body)

const HEADERS: [(&str, &str); 5] = [
    ("cache-control", "no-store"),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("cross-origin-resource-policy", "same-origin"),
    ("x-frame-options", "DENY"),
];
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const JSON: &str = "application/json; charset=utf-8";
const PING: &[u8] = b"{\"t\":\"ping\"}\n";

// ── Luồng terminal ──
// Một trình duyệt đang xem một terminal. Có mặt trong `Inner::streams` từ TRƯỚC khi xin snapshot
// (sự kiện tới trong lúc chờ được giữ lại ở `Waiting`) cho tới khi kết nối đóng.
pub(crate) struct Stream {
    id: u64,
    pub(crate) node_id: String,
    pub(crate) ip: String,
    kill: Arc<Notify>,    // cắt kết nối TCP đang chở luồng này (res.destroy() của bản JS)
    backlog: AtomicUsize, // byte đã xếp hàng mà tầng HTTP chưa lấy đi
    sink: Mutex<Sink>,
}

enum Sink {
    Waiting(Vec<TermEvent>),
    Live { total: u64, tx: UnboundedSender<Bytes> },
    Closed,
}

static NEXT_STREAM: AtomicU64 = AtomicU64::new(1);

// Byte nào đã nằm trong snapshot (end ≤ total) thì bỏ đi; đoạn vắt qua mốc thì chỉ lấy phần sau mốc.
fn fresh(data: &str, end: Option<u64>, total: u64) -> Cow<'_, str> {
    let Some(end) = end else { return Cow::Borrowed(data) }; // agentd cũ chưa báo "end"
    if end <= total {
        return Cow::Borrowed("");
    }
    let keep = end - total;
    let len = data.len() as u64;
    if keep >= len {
        return Cow::Borrowed(data);
    }
    String::from_utf8_lossy(&data.as_bytes()[(len - keep) as usize..])
}

impl Stream {
    fn put(&self, sink: &mut Sink, line: Value) {
        let Sink::Live { tx, .. } = sink else { return };
        if self.backlog.load(Ordering::Relaxed) > BACKLOG_MAX {
            *sink = Sink::Closed;
            self.kill.notify_one();
            return;
        }
        let mut text = line.to_string();
        text.push('\n');
        self.backlog.fetch_add(text.len(), Ordering::Relaxed);
        let _ = tx.send(Bytes::from(text));
    }

    fn on_event(&self, sink: &mut Sink, ev: &TermEvent) {
        let Sink::Live { total, .. } = sink else { return };
        let total = *total;
        match ev {
            TermEvent::Data { data, end } => {
                let d = fresh(data, *end, total);
                if !d.is_empty() {
                    self.put(sink, json!({ "t": "data", "data": d }));
                }
            }
            TermEvent::Resize { cols, rows } => self.put(sink, json!({ "t": "resize", "cols": cols, "rows": rows })),
            TermEvent::Session { session_id } => self.put(sink, json!({ "t": "session", "sessionId": session_id })),
            TermEvent::Exit { code } => {
                self.put(sink, json!({ "t": "exit", "code": code }));
                // Thả đầu gửi: phần đã xếp hàng được gửi nốt rồi luồng kết thúc êm (res.end()).
                if matches!(sink, Sink::Live { .. }) {
                    *sink = Sink::Closed;
                }
            }
        }
    }

    pub(crate) fn push(&self, ev: &TermEvent) {
        let mut sink = lock(&self.sink);
        if let Sink::Waiting(w) = &mut *sink {
            w.push(ev.clone());
            return;
        }
        self.on_event(&mut sink, ev);
    }

    fn ping(&self) {
        if let Sink::Live { tx, .. } = &*lock(&self.sink) {
            self.backlog.fetch_add(PING.len(), Ordering::Relaxed);
            let _ = tx.send(Bytes::from_static(PING));
        }
    }

    // Cắt ngay, không gửi nốt phần đang xếp hàng.
    pub(crate) fn destroy(&self) {
        *lock(&self.sink) = Sink::Closed;
        self.kill.notify_one();
    }
}

// Gỡ luồng khỏi danh sách khi kết nối đóng, dù đóng kiểu gì ('close' của bản JS).
struct StreamGuard {
    inner: Arc<Inner>,
    id: u64,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        lock(&self.inner.streams).retain(|s| s.id != self.id);
    }
}

pub(crate) struct TermBody {
    rx: UnboundedReceiver<Bytes>,
    stream: Arc<Stream>,
    _guard: StreamGuard,
}

pub(crate) enum RBody {
    Full(Option<Bytes>),
    Term(TermBody),
}

impl Body for RBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.get_mut() {
            RBody::Full(b) => Poll::Ready(b.take().filter(|b| !b.is_empty()).map(|b| Ok(Frame::data(b)))),
            RBody::Term(t) => match t.rx.poll_recv(cx) {
                Poll::Ready(Some(b)) => {
                    t.stream.backlog.fetch_sub(b.len(), Ordering::Relaxed);
                    Poll::Ready(Some(Ok(Frame::data(b))))
                }
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            RBody::Full(b) => b.as_ref().is_none_or(|b| b.is_empty()),
            RBody::Term(_) => false,
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            RBody::Full(b) => SizeHint::with_exact(b.as_ref().map_or(0, |b| b.len() as u64)),
            RBody::Term(_) => SizeHint::default(),
        }
    }
}

// ── Trả lời ──
type Res = Response<RBody>;

fn head(code: StatusCode, body: RBody) -> Res {
    let mut res = Response::new(body);
    *res.status_mut() = code;
    for (k, v) in HEADERS {
        res.headers_mut().insert(HeaderName::from_static(k), HeaderValue::from_static(v));
    }
    res
}

// Trả lời không qua reply(): chỉ mã trạng thái + header chung (+ vài chữ).
fn bare(code: StatusCode, text: &'static str) -> Res {
    head(code, RBody::Full(Some(Bytes::from_static(text.as_bytes()))))
}

fn gzip(buf: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut z = flate2::write::GzEncoder::new(Vec::with_capacity(buf.len() / 3), flate2::Compression::default());
    z.write_all(buf)?;
    z.finish()
}

async fn reply(gz: bool, code: StatusCode, kind: &'static str, body: Vec<u8>, csp: bool) -> Res {
    let (body, zipped) = if gz && body.len() > 2048 {
        match tokio::task::spawn_blocking(move || gzip(&body).map_err(|_| body)).await {
            Ok(Ok(z)) => (z, true),
            Ok(Err(plain)) => (plain, false),
            Err(_) => (Vec::new(), false),
        }
    } else {
        (body, false)
    };
    let len = body.len();
    let mut res = head(code, RBody::Full(Some(Bytes::from(body))));
    let h = res.headers_mut();
    h.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    if csp {
        h.insert(HeaderName::from_static("content-security-policy"), HeaderValue::from_static(CSP));
    }
    if zipped {
        h.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        h.insert(VARY, HeaderValue::from_static("accept-encoding"));
    }
    h.insert(CONTENT_LENGTH, HeaderValue::from(len));
    res
}

async fn send_json(gz: bool, code: StatusCode, obj: &Value) -> Res {
    reply(gz, code, JSON, obj.to_string().into_bytes(), false).await
}

async fn fail(gz: bool, code: StatusCode, msg: &str) -> Res {
    send_json(gz, code, &json!({ "error": msg })).await
}

// Như req.headers[name] của Node: lấy giá trị đầu, ghép nhiều dòng bằng ", " nếu `join`.
fn header(h: &HeaderMap, name: HeaderName, join: bool) -> String {
    let mut all = h.get_all(name).iter().map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    if join {
        all.collect::<Vec<_>>().join(", ")
    } else {
        all.next().unwrap_or_default()
    }
}

// Kết nối bị cắt mà không trả lời (request quá hạn).
#[derive(Debug)]
pub(crate) struct Abort;

impl std::fmt::Display for Abort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("request timed out")
    }
}

impl std::error::Error for Abort {}

async fn read_body<B: Body<Data = Bytes> + Unpin>(mut body: B) -> Result<Vec<u8>, StatusCode> {
    let mut out = Vec::new();
    loop {
        match poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
            None => return Ok(out),
            Some(Err(_)) => return Err(StatusCode::BAD_REQUEST),
            Some(Ok(frame)) => {
                if let Ok(chunk) = frame.into_data() {
                    if out.len() + chunk.len() > BODY_MAX {
                        return Err(StatusCode::PAYLOAD_TOO_LARGE);
                    }
                    out.extend_from_slice(&chunk);
                }
            }
        }
    }
}

// ── Tệp tĩnh (danh sách trắng) ──
async fn serve_file(inner: &Inner, gz: bool, url_path: &str) -> Res {
    let Some((_, file, kind)) = inner.files.iter().find(|(p, _, _)| *p == url_path) else {
        return fail(gz, StatusCode::NOT_FOUND, "Not found").await;
    };
    let file = file.clone();
    match blocking(move || std::fs::read(file).map_err(|e| e.to_string())).await {
        Ok(buf) => reply(gz, StatusCode::OK, kind, buf, url_path == "/").await,
        Err(_) => fail(gz, StatusCode::NOT_FOUND, "Not found").await,
    }
}

// ── API ──
enum ApiError {
    Host(String), // app báo lỗi → 500
    Abort,
}

async fn api<B: Body<Data = Bytes> + Unpin>(inner: &Arc<Inner>, gz: bool, ip: &str, req: Request<B>, url: &url::Url, kill: &Arc<Notify>) -> Result<Res, Abort> {
    let gate = lock(&inner.st).gate(ip, &header(req.headers(), AUTHORIZATION, false), &header(req.headers(), USER_AGENT, false), Instant::now());
    let epoch = match gate {
        Gate::Locked => return Ok(fail(gz, StatusCode::TOO_MANY_REQUESTS, "Too many attempts — try again in a minute").await),
        Gate::Denied => return Ok(fail(gz, StatusCode::UNAUTHORIZED, "Unauthorized").await),
        Gate::Pass(epoch) => epoch,
    };
    let key = format!("{} {}", req.method(), url.path());
    match route(inner, gz, ip, req, url, kill, &key, epoch).await {
        Ok(res) => Ok(res),
        Err(ApiError::Abort) => Err(Abort),
        Err(ApiError::Host(e)) => {
            inner.host.log(&format!("remote: {key} failed: {e}"));
            Ok(fail(gz, StatusCode::INTERNAL_SERVER_ERROR, "Server error").await)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn route<B: Body<Data = Bytes> + Unpin>(inner: &Arc<Inner>, gz: bool, ip: &str, req: Request<B>, url: &url::Url, kill: &Arc<Notify>, key: &str, epoch: u64) -> Result<Res, ApiError> {
    let query = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    let node_id = query("nodeId").unwrap_or_default();
    match key {
        "GET /api/info" => Ok(send_json(
            gz,
            StatusCode::OK,
            &json!({ "name": gethostname::gethostname().to_string_lossy(), "platform": platform(), "version": inner.version }),
        )
        .await),

        "GET /api/agents" => {
            let agents = inner.agents_now().await.map_err(ApiError::Host)?;
            Ok(send_json(gz, StatusCode::OK, &json!({ "agents": *agents })).await)
        }

        "GET /api/chat" => {
            let agents = inner.agents_now().await.map_err(ApiError::Host)?;
            // Trình duyệt chỉ đưa nodeId; agent và session id lấy từ danh sách của app.
            let Some(a) = agents.iter().find(|x| x.get("nodeId").and_then(Value::as_str) == Some(node_id.as_str())) else {
                return Ok(fail(gz, StatusCode::NOT_FOUND, "Unknown agent").await);
            };
            let mut q = Map::new();
            for k in ["nodeId", "agent", "sessionId"] {
                if let Some(v) = a.get(k) {
                    q.insert(k.to_string(), v.clone());
                }
            }
            q.insert("offset".into(), offset(query("offset").as_deref()));
            let host = inner.host.clone();
            let r = blocking(move || host.chat(Value::Object(q))).await.map_err(ApiError::Host)?;
            Ok(send_json(gz, StatusCode::OK, &r).await)
        }

        "POST /api/input" => {
            let raw = match tokio::time::timeout(REQUEST_TIMEOUT, read_body(req.into_body())).await {
                Err(_) => return Err(ApiError::Abort),
                Ok(Err(code)) if code == StatusCode::PAYLOAD_TOO_LARGE => return Ok(fail(gz, code, "Request too large").await),
                Ok(Err(code)) => return Ok(fail(gz, code, "Bad request").await),
                Ok(Ok(raw)) => raw,
            };
            let body: Value = match serde_json::from_str(&String::from_utf8_lossy(&raw)) {
                Ok(v) => v,
                Err(_) => return Ok(fail(gz, StatusCode::BAD_REQUEST, "Bad request").await),
            };
            let (Some(node), Some(data)) = (body.get("nodeId").and_then(Value::as_str), body.get("data").and_then(Value::as_str)) else {
                return Ok(fail(gz, StatusCode::BAD_REQUEST, "Bad request").await);
            };
            // Độ dài tính theo đơn vị UTF-16 như String.length của JS.
            if data.is_empty() || data.encode_utf16().count() > INPUT_MAX {
                return Ok(fail(gz, StatusCode::BAD_REQUEST, "Bad request").await);
            }
            let (host, node, data) = (inner.host.clone(), node.to_string(), data.to_string());
            if blocking(move || Ok(host.write(&node, &data))).await.map_err(ApiError::Host)? {
                Ok(send_json(gz, StatusCode::OK, &json!({ "ok": true })).await)
            } else {
                Ok(fail(gz, StatusCode::CONFLICT, "Not running").await)
            }
        }

        "GET /api/term" => Ok(open_term(inner, gz, ip, node_id, kill, epoch).await),

        _ => Ok(fail(gz, StatusCode::NOT_FOUND, "Not found").await),
    }
}

// `+offset || 0` của JS: không phải số hữu hạn thì 0.
fn offset(raw: Option<&str>) -> Value {
    match raw.and_then(|s| s.trim().parse::<f64>().ok()).filter(|n| n.is_finite() && *n != 0.0) {
        Some(n) if n.fract() == 0.0 && n.abs() < 9e15 => json!(n as i64),
        Some(n) => json!(n),
        None => json!(0),
    }
}

// process.platform của Node: trang điện thoại so với 'win32'.
fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    }
}

// Luồng terminal: "init" (buffer + cỡ PTY) rồi sự kiện trực tiếp. Đăng ký nghe TRƯỚC khi xin
// snapshot để không rơi mất byte nào; byte nào đã nằm trong snapshot (end ≤ total) thì bỏ đi.
async fn open_term(inner: &Arc<Inner>, gz: bool, ip: &str, node_id: String, kill: &Arc<Notify>, epoch: u64) -> Res {
    let stream = Arc::new(Stream {
        id: NEXT_STREAM.fetch_add(1, Ordering::Relaxed),
        node_id: node_id.clone(),
        ip: ip.to_string(),
        kill: kill.clone(),
        backlog: AtomicUsize::new(0),
        sink: Mutex::new(Sink::Waiting(Vec::new())),
    });
    // Giữ chỗ ngay từ đây: nhiều máy cùng mở một lúc cũng không vượt MAX_STREAMS, và token vừa
    // bị đổi / máy chủ vừa tắt sau lúc kiểm thì không mở luồng nữa.
    let refused = {
        let mut streams = lock(&inner.streams);
        if lock(&inner.st).epoch() != epoch {
            Some((StatusCode::UNAUTHORIZED, "Unauthorized"))
        } else if streams.len() >= MAX_STREAMS {
            Some((StatusCode::SERVICE_UNAVAILABLE, "Too many open terminals"))
        } else {
            streams.push(stream.clone());
            None
        }
    };
    if let Some((code, msg)) = refused {
        return fail(gz, code, msg).await;
    }
    let guard = StreamGuard { inner: inner.clone(), id: stream.id };

    let host = inner.host.clone();
    let snap = match blocking(move || host.peek(&node_id)).await {
        Ok(Value::Object(snap)) => snap,
        _ => return fail(gz, StatusCode::CONFLICT, "Not running").await,
    };

    let (tx, rx) = unbounded_channel();
    {
        let mut sink = lock(&stream.sink);
        // Đã bị cắt trong lúc chờ snapshot (đổi token / tắt máy chủ): kết nối cũng đang bị đóng.
        if let Sink::Waiting(waiting) = std::mem::replace(&mut *sink, Sink::Closed) {
            let total = snap.get("total").and_then(Value::as_f64).filter(|n| n.is_finite() && *n > 0.0).unwrap_or(0.0) as u64;
            *sink = Sink::Live { total, tx };
            let mut init = Map::new();
            init.insert("t".into(), json!("init"));
            for k in ["buffer", "cols", "rows", "sessionId", "agent"] {
                if let Some(v) = snap.get(k) {
                    init.insert(k.to_string(), v.clone());
                }
            }
            stream.put(&mut sink, Value::Object(init));
            for ev in &waiting {
                stream.on_event(&mut sink, ev);
            }
        }
    }
    let mut res = head(StatusCode::OK, RBody::Term(TermBody { rx, stream, _guard: guard }));
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/x-ndjson; charset=utf-8"));
    res
}

// ── Máy chủ ──
pub(crate) async fn handle<B: Body<Data = Bytes> + Unpin>(inner: Arc<Inner>, ip: String, req: Request<B>, kill: Arc<Notify>) -> Result<Res, Abort> {
    if !net::is_lan(&ip) {
        return Ok(bare(StatusCode::FORBIDDEN, "LAN only"));
    }
    let method = req.method().clone();
    if method != Method::GET && method != Method::HEAD && method != Method::POST {
        return Ok(bare(StatusCode::METHOD_NOT_ALLOWED, ""));
    }
    // Như `new URL(req.url, 'http://x')`: đường dẫn được chuẩn hoá ("/a/../b" → "/b") trước khi tra.
    let Ok(url) = url::Url::parse("http://x").and_then(|base| base.join(&req.uri().to_string())) else {
        return Ok(bare(StatusCode::BAD_REQUEST, ""));
    };
    let gz = net::wants_gzip(&header(req.headers(), ACCEPT_ENCODING, true));
    if url.path().starts_with("/api/") {
        return api(&inner, gz, &ip, req, &url, &kill).await;
    }
    if method == Method::POST {
        return Ok(bare(StatusCode::METHOD_NOT_ALLOWED, ""));
    }
    Ok(serve_file(&inner, gz, url.path()).await)
}

pub(crate) async fn serve(inner: Arc<Inner>, listener: TcpListener, mut stopped: watch::Receiver<()>) {
    loop {
        let accepted = tokio::select! {
            _ = stopped.changed() => break,
            r = listener.accept() => r,
        };
        let (sock, peer) = match accepted {
            Ok(x) => x,
            Err(e) => {
                inner.host.log(&format!("remote: {e}"));
                tokio::time::sleep(Duration::from_millis(50)).await; // hết file descriptor: đừng quay vòng nóng
                continue;
            }
        };
        let _ = sock.set_nodelay(true);
        let (inner, mut stopped) = (inner.clone(), stopped.clone());
        tokio::spawn(async move {
            let ip = peer.ip().to_string();
            let kill = Arc::new(Notify::new());
            let service = {
                let kill = kill.clone();
                hyper::service::service_fn(move |req| handle(inner.clone(), ip.clone(), req, kill.clone()))
            };
            let conn = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADERS_TIMEOUT)
                .serve_connection(TokioIo::new(sock), service);
            // Thả `conn` = đóng socket ngay: khi máy chủ tắt, hoặc khi luồng terminal trên kết nối này bị cắt.
            tokio::select! {
                _ = conn => {}
                _ = kill.notified() => {}
                _ = stopped.changed() => {}
            }
        });
    }
}

pub(crate) async fn pinger(inner: Arc<Inner>, mut stopped: watch::Receiver<()>) {
    let every = Duration::from_millis(PING_MS);
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = stopped.changed() => break,
            _ = tick.tick() => {
                let all: Vec<Arc<Stream>> = lock(&inner.streams).clone();
                for s in all {
                    s.ping();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Host, Options, Remote};

    struct Nobody;
    impl Host for Nobody {
        fn agents(&self) -> Result<Vec<Value>, String> {
            Ok(Vec::new())
        }
        fn chat(&self, _q: Value) -> Result<Value, String> {
            Err("no".into())
        }
        fn peek(&self, _node_id: &str) -> Result<Value, String> {
            Err("no".into())
        }
        fn write(&self, _node_id: &str, _data: &str) -> bool {
            false
        }
        fn store_load(&self) -> Value {
            Value::Null
        }
        fn store_save(&self, _value: Value) {}
    }

    struct Empty;
    impl Body for Empty {
        type Data = Bytes;
        type Error = Infallible;
        fn poll_frame(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            Poll::Ready(None)
        }
    }

    async fn text(res: Res) -> String {
        let mut body = res.into_body();
        let mut out = Vec::new();
        while let Some(Ok(frame)) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
            if let Ok(d) = frame.into_data() {
                out.extend_from_slice(&d);
            }
        }
        String::from_utf8(out).unwrap()
    }

    fn get(path: &str) -> Request<Empty> {
        Request::builder().uri(path).body(Empty).unwrap()
    }

    async fn call(remote: &Remote, ip: &str, req: Request<Empty>) -> Res {
        handle(remote.inner.clone(), ip.to_string(), req, Arc::new(Notify::new())).await.unwrap()
    }

    fn remote() -> Remote {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("site");
        Remote::new(Options { app_dir: dir.join("app"), xterm_dir: dir.join("xterm"), host: Arc::new(Nobody), version: "1.2.3".into() })
    }

    // Kiểm nguồn đứng trước mọi thứ khác: máy ngoài LAN không chạm được cả trang lẫn API, có token cũng vậy.
    #[tokio::test]
    async fn a_public_peer_is_refused_before_anything_else() {
        let r = remote();
        lock(&r.inner.st).token = "0123456789abcdef0123456789abcdef".into();
        for ip in ["8.8.8.8", "203.0.113.7", "172.32.0.1", "100.128.0.1", "2001:4860:4860::8888", "::ffff:8.8.8.8", ""] {
            for path in ["/", "/remote.js", "/api/info", "/api/agents", "/api/term?nodeId=n1"] {
                let mut req = get(path);
                req.headers_mut().insert(AUTHORIZATION, HeaderValue::from_static("Bearer 0123456789abcdef0123456789abcdef"));
                let res = call(&r, ip, req).await;
                assert_eq!(res.status(), StatusCode::FORBIDDEN, "{ip} {path}");
                assert_eq!(res.headers()["cache-control"], "no-store");
                assert!(res.headers().get("access-control-allow-origin").is_none());
                assert_eq!(text(res).await, "LAN only");
            }
        }
        // Cùng những request đó từ địa chỉ riêng thì qua được bước kiểm nguồn.
        let mut req = get("/api/info");
        req.headers_mut().insert(AUTHORIZATION, HeaderValue::from_static("Bearer 0123456789abcdef0123456789abcdef"));
        assert_eq!(call(&r, "192.168.1.50", req).await.status(), StatusCode::OK);
        assert_eq!(call(&r, "100.101.102.103", get("/")).await.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn only_get_head_post_are_allowed() {
        let r = remote();
        for m in ["PUT", "DELETE", "PATCH", "OPTIONS", "TRACE"] {
            let req = Request::builder().method(m).uri("/api/info").body(Empty).unwrap();
            let res = call(&r, "127.0.0.1", req).await;
            assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED, "{m}");
            assert!(res.headers().get("access-control-allow-origin").is_none());
            assert!(res.headers().get("allow").is_none());
        }
        let req = Request::builder().method("POST").uri("/remote.js").body(Empty).unwrap();
        assert_eq!(call(&r, "127.0.0.1", req).await.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    // Cứ 20 giây một dòng "ping" cho mỗi luồng đang mở (để trang biết kết nối còn sống).
    #[tokio::test(start_paused = true)]
    async fn open_terminals_get_a_ping_every_20_seconds() {
        let r = remote();
        let (tx, mut rx) = unbounded_channel();
        let stream = Arc::new(Stream {
            id: 0,
            node_id: "n1".into(),
            ip: "127.0.0.1".into(),
            kill: Arc::new(Notify::new()),
            backlog: AtomicUsize::new(0),
            sink: Mutex::new(Sink::Live { total: 0, tx }),
        });
        lock(&r.inner.streams).push(stream.clone());
        let (stop, stopped) = watch::channel(());
        let task = tokio::spawn(pinger(r.inner.clone(), stopped));

        tokio::time::sleep(Duration::from_millis(PING_MS - 1)).await;
        assert!(rx.try_recv().is_err(), "nothing before 20 s");
        tokio::time::sleep(Duration::from_millis(2)).await;
        assert_eq!(rx.try_recv().unwrap(), "{\"t\":\"ping\"}\n");
        assert!(rx.try_recv().is_err());
        tokio::time::sleep(Duration::from_millis(PING_MS)).await;
        assert_eq!(rx.try_recv().unwrap(), PING);
        // Luồng đã đóng thì thôi; máy chủ tắt thì bộ hẹn giờ cũng dừng.
        stream.destroy();
        tokio::time::sleep(Duration::from_millis(PING_MS)).await;
        assert!(rx.try_recv().is_err());
        drop(stop);
        task.await.unwrap();
    }

    #[test]
    fn data_already_in_the_snapshot_is_dropped() {
        assert_eq!(fresh("abc", None, 100), "abc"); // agentd cũ: không biết, gửi cả
        assert_eq!(fresh("abc", Some(100), 100), ""); // nằm trọn trong snapshot
        assert_eq!(fresh("abc", Some(99), 100), "");
        assert_eq!(fresh("abc", Some(103), 100), "abc"); // nằm trọn sau snapshot
        assert_eq!(fresh("abc", Some(200), 100), "abc");
        assert_eq!(fresh("abcdef", Some(102), 100), "ef"); // vắt qua mốc: chỉ lấy phần sau
        assert_eq!(fresh("abcdef", Some(105), 100), "bcdef");
        // Mốc rơi giữa một ký tự nhiều byte: phần dở thành U+FFFD như Buffer.toString của Node.
        assert_eq!(fresh("aé", Some(101), 100), "\u{fffd}");
        assert_eq!(fresh("a🕎b", Some(103), 100), "\u{fffd}\u{fffd}b");
    }

    #[test]
    fn offsets_parse_like_the_original() {
        assert_eq!(offset(None), json!(0));
        assert_eq!(offset(Some("")), json!(0));
        assert_eq!(offset(Some("abc")), json!(0));
        assert_eq!(offset(Some("NaN")), json!(0));
        assert_eq!(offset(Some("inf")), json!(0));
        assert_eq!(offset(Some("120")), json!(120));
        assert_eq!(offset(Some(" 7 ")), json!(7));
        assert_eq!(offset(Some("-3")), json!(-3));
        assert_eq!(offset(Some("1.5")), json!(1.5));
    }
}
