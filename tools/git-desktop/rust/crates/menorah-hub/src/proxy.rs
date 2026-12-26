// Proxy cục bộ (127.0.0.1) giữa Claude Code và Anthropic / gateway: chuyển tiếp nguyên luồng,
// xếp đường đi từng lượt /v1/messages, đổi model theo task, ghi lượt vào usage.db.

use std::io;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};
use std::time::Instant;

use http_body_util::{BodyDataStream, BodyExt};
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{HeaderMap, HeaderValue, CONTENT_LENGTH, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::catalog::{self, RouterDef, ADVISOR_TASK, AGENTS, DIRECT, HOOK_MAX_BODY, HOOK_PROBE, MAIN_AGENT, MAX_BODY, OUTSIDE, SAFETY_AGENT};
use crate::claude_file;
use crate::db::Turn;
use crate::hub::{header_of, lock, resolve_path, Caught, Inner};
use crate::js::{field, head_utf16, is_project_id, js_string, js_trim, len_utf16, now_ms, number, parse_float, str_to_number, truthy};
use crate::judge::{net_error_text, verdict_for, Verdict};
use crate::pricing::claude_cost;
use crate::route::{advise_body, agent_tool, body_model, classify, last_user_prompt, task_prompt, TurnHeaders};
use crate::store::obj_mut;
use crate::usage::{Usage, UsageTap};

pub(crate) struct Running {
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}

#[derive(Default)]
pub(crate) struct ProxyState {
    pub running: Option<Running>,
    pub port: u16,
    pub error: Option<String>,
}

/// Thân câu trả lời: một khối sẵn có, hoặc luồng từ upstream đưa qua kênh (không gom lại).
pub(crate) enum ProxyBody {
    Full(Option<Bytes>),
    Stream(mpsc::Receiver<io::Result<Bytes>>),
}

impl Body for ProxyBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match self.get_mut() {
            ProxyBody::Full(b) => Poll::Ready(b.take().filter(|b| !b.is_empty()).map(|b| Ok(Frame::data(b)))),
            ProxyBody::Stream(rx) => rx.poll_recv(cx).map(|o| o.map(|r| r.map(Frame::data))),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            ProxyBody::Full(b) => b.as_ref().is_none_or(|b| b.is_empty()),
            ProxyBody::Stream(_) => false,
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            ProxyBody::Full(b) => SizeHint::with_exact(b.as_ref().map_or(0, |b| b.len() as u64)),
            ProxyBody::Stream(_) => SizeHint::default(),
        }
    }
}

type Resp = Response<ProxyBody>;

fn empty(status: StatusCode) -> Resp {
    let mut r = Response::new(ProxyBody::Full(None));
    *r.status_mut() = status;
    r
}

fn json_response(status: StatusCode, text: String) -> Resp {
    let mut r = Response::new(ProxyBody::Full(Some(Bytes::from(text))));
    *r.status_mut() = status;
    r.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

fn bad_gateway(message: &str) -> Resp {
    let body = json!({ "type": "error", "error": { "type": "api_error", "message": format!("GitMenorah Inference Router: {message}") } });
    json_response(StatusCode::BAD_GATEWAY, body.to_string())
}

// ─── Nghe cổng ─────────────────────────────────────────────────────────────

/// Cổng cố định qua các lần mở app. Cổng cũ bị chiếm: chưa cài settings.json thì lấy cổng mới;
/// đã cài thì báo lỗi (settings.json đang ghi cổng cũ).
pub(crate) async fn start_proxy(inner: &Arc<Inner>) {
    let _one = inner.start_lock.lock().await; // hai lần gọi chồng nhau
    if inner.running() {
        return;
    }
    let (want, installed) = {
        let s = inner.store();
        (s.proxy_port(), s.install().is_some())
    };
    let mut bound = TcpListener::bind((Ipv4Addr::LOCALHOST, want)).await;
    if bound.is_err() && want != 0 && !installed {
        bound = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await; // hook đọc cổng từ script, viết lại sau khi nghe
    }
    let listener = match bound.and_then(|l| l.local_addr().map(|a| (l, a.port()))) {
        Ok(x) => x,
        Err(e) => {
            let msg = if e.kind() == io::ErrorKind::AddrInUse { format!("port {want} is in use by another program") } else { e.to_string() };
            lock(&inner.proxy).error = Some(msg);
            return;
        }
    };
    let (listener, port) = listener;
    let (tx, rx) = watch::channel(false);
    let task = tokio::spawn(accept_loop(listener, Arc::downgrade(inner), rx));
    {
        let mut p = lock(&inner.proxy);
        p.running = Some(Running { shutdown: tx, task });
        p.port = port;
        p.error = None;
    }
    let hook = {
        let mut s = inner.store();
        if s.proxy_port() != port {
            obj_mut(&mut s.cfg, "proxy").insert("port".into(), json!(port));
            if let Err(e) = s.save() {
                inner.log(&format!("ai-hub: {e}"));
            }
        }
        s.hook().is_some()
    };
    if hook {
        if let Err(e) = claude_file::write_hook_script(inner) {
            inner.log(&format!("ai-hub: {e}"));
        }
    }
}

/// `server.close()`: thôi nghe cổng; lượt đang chạy được chạy xong, kết nối rảnh thì đóng.
pub(crate) async fn stop_proxy(inner: &Inner) {
    let running = lock(&inner.proxy).running.take();
    if let Some(r) = running {
        let _ = r.shutdown.send(true);
        let _ = r.task.await;
    }
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    // Kênh đóng (Hub đã bị bỏ) cũng là dừng.
    let _ = stop.wait_for(|s| *s).await;
}

async fn accept_loop(listener: TcpListener, inner: Weak<Inner>, mut stop: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            biased;
            _ = stopped(&mut stop) => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    tokio::spawn(serve_connection(stream, inner.clone(), stop.clone()));
                }
                // Hết file descriptor…: nghỉ một nhịp rồi nghe tiếp, không xoay vòng nóng.
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
            },
        }
    }
}

async fn serve_connection(stream: TcpStream, inner: Weak<Inner>, mut stop: watch::Receiver<bool>) {
    let _ = stream.set_nodelay(true); // SSE: từng sự kiện đi ngay
    let service = service_fn(move |req: Request<Incoming>| {
        let inner = inner.clone();
        async move {
            match inner.upgrade() {
                Some(inner) => serve(inner, req).await,
                None => Ok(empty(StatusCode::SERVICE_UNAVAILABLE)),
            }
        }
    });
    let conn = http1::Builder::new().timer(TokioTimer::new()).serve_connection(TokioIo::new(stream), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => {}
        _ = stopped(&mut stop) => {
            conn.as_mut().graceful_shutdown();
            let _ = conn.await;
        }
    }
}

// ─── Một request ───────────────────────────────────────────────────────────

/// Phần sau `/t/<token>` (bắt đầu bằng `/`). So token không dừng ở byte sai đầu tiên.
fn after_token<'a>(url: &'a str, token: &str) -> Option<&'a str> {
    let rest = url.strip_prefix("/t/")?;
    let (b, t) = (rest.as_bytes(), token.as_bytes());
    if t.is_empty() || b.len() <= t.len() || b[t.len()] != b'/' {
        return None;
    }
    let diff = b[..t.len()].iter().zip(t).fold(0u8, |d, (x, y)| d | (x ^ y));
    (diff == 0).then(|| &rest[t.len()..])
}

/// `/^\/(?:p\/([\w-]{1,64})|(g))(\/.*)$/`: /p/<project>/… = phiên mở từ canvas; /g/… = Claude Code ngoài app (settings.json).
fn split_project(rest: &str) -> (Option<&str>, &str) {
    if let Some(after) = rest.strip_prefix("/p/") {
        if let Some(i) = after.find('/') {
            if is_project_id(&after[..i]) {
                return (Some(&after[..i]), &after[i..]);
            }
        }
    } else if rest.starts_with("/g/") {
        return (Some(OUTSIDE), &rest[2..]);
    }
    (None, rest)
}

fn is_messages(path_and_query: &str) -> bool {
    path_and_query == "/v1/messages" || path_and_query.starts_with("/v1/messages?")
}

/// Đọc cả thân request; quá `cap` thì lỗi (kết nối bị cắt như `req.destroy()`).
async fn read_body(mut body: Incoming, cap: usize) -> io::Result<Bytes> {
    let mut buf: Vec<u8> = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(io::Error::other)?;
        if let Ok(data) = frame.into_data() {
            if buf.len() + data.len() > cap {
                return Err(io::Error::other("request body too large"));
            }
            buf.extend_from_slice(&data);
        }
    }
    Ok(Bytes::from(buf))
}

async fn serve(inner: Arc<Inner>, req: Request<Incoming>) -> io::Result<Resp> {
    let url = req.uri().to_string();
    let Some(rest) = after_token(&url, &inner.token) else { return Ok(empty(StatusCode::FORBIDDEN)) };
    if rest == "/hook/subagent-start" {
        if req.method() != Method::POST {
            return Ok(empty(StatusCode::METHOD_NOT_ALLOWED));
        }
        let raw = read_body(req.into_body(), HOOK_MAX_BODY).await?;
        return Ok(on_subagent_start(&inner, &raw));
    }
    let (project, path_and_query) = split_project(rest);
    let project = project.map(str::to_string);
    let router = inner.router_of(project.as_deref());
    let messages = req.method() == Method::POST && is_messages(path_and_query);
    let (parts, body) = req.into_parts();
    let fwd = Forward { method: parts.method, headers: parts.headers, path_and_query: path_and_query.to_string() };
    if !messages {
        return Ok(forward(&inner, fwd, Outgoing::Stream(body), None, None).await);
    }
    let raw = read_body(body, MAX_BODY).await?;
    Ok(on_messages(&inner, fwd, raw, project, router).await)
}

// ─── Chuyển tiếp ───────────────────────────────────────────────────────────

struct Forward {
    method: Method,
    headers: HeaderMap,
    path_and_query: String,
}

enum Outgoing {
    Stream(Incoming),
    Bytes(Bytes),
}

/// Gửi lại đúng request Claude Code gửi khi model đã đổi bị từ chối.
struct Retry {
    raw: Bytes,
    outcome: &'static str,
}

/// Ghi lượt đúng một lần. Bị bỏ trước khi có câu trả lời (Claude Code đóng kết nối) thì ghi 502, không usage.
struct Done {
    inner: Arc<Inner>,
    row: Turn,
    started: Instant,
    body_model: Option<String>,
    fired: bool,
}

impl Done {
    fn finish(mut self, status: u16, usage: Option<Usage>) {
        self.fire(status, usage);
    }

    fn fire(&mut self, status: u16, usage: Option<Usage>) {
        if self.fired {
            return;
        }
        self.fired = true;
        let u = usage.unwrap_or_default();
        let model = if u.model.is_empty() { self.body_model.clone().unwrap_or_default() } else { u.model.clone() };
        // Gateway gốc (vd. developer-portal) có thể tự chuyển lượt sang model hãng khác: tính theo model đã trả lời.
        let claude = model.as_bytes().get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"claude-"));
        let mut row = self.row.clone();
        row.provider = Some(if claude { "anthropic" } else { "gateway" }.to_string());
        row.status = i64::from(status);
        row.input = u.input;
        row.output = u.output;
        row.cache_read = u.cache_read;
        row.cache_write = u.cache_write;
        row.cost = claude_cost(&model, &u);
        row.model = Some(model);
        row.ms = self.started.elapsed().as_millis() as i64;
        self.inner.record(&row);
    }
}

impl Drop for Done {
    fn drop(&mut self) {
        self.fire(502, None);
    }
}

/// `new URL(base.pathname.replace(/\/$/, '') + pathAndQuery, base)`.
fn upstream_url(upstream: &str, path_and_query: &str) -> Result<reqwest::Url, String> {
    let base = reqwest::Url::parse(upstream).map_err(|_| "Invalid URL".to_string())?;
    if !matches!(base.scheme(), "http" | "https") {
        return Err(format!("Protocol \"{}:\" not supported. Expected \"https:\"", base.scheme()));
    }
    let prefix = base.path().strip_suffix('/').unwrap_or(base.path()).to_string();
    let mut origin = base;
    origin.set_query(None);
    origin.set_fragment(None);
    origin.set_path("");
    let full = format!("{}{prefix}{path_and_query}", origin.as_str().trim_end_matches('/'));
    reqwest::Url::parse(&full).map_err(|_| "Invalid URL".to_string())
}

async fn send_upstream(inner: &Inner, fwd: &Forward, body: Outgoing) -> Result<reqwest::Response, String> {
    let url = upstream_url(&inner.upstream(), &fwd.path_and_query)?;
    let buffered = matches!(body, Outgoing::Bytes(_));
    let mut headers = HeaderMap::with_capacity(fwd.headers.len());
    for (k, v) in &fwd.headers {
        let name = k.as_str();
        // transfer-encoding: thân được đóng khung lại ở lượt gửi đi. content-length của thân đã gom: tính lại.
        if matches!(name, "host" | "accept-encoding" | "connection" | "transfer-encoding") || (buffered && k == CONTENT_LENGTH) {
            continue;
        }
        headers.append(k.clone(), v.clone());
    }
    let mut rb = inner.http.request(fwd.method.clone(), url).headers(headers);
    match body {
        Outgoing::Bytes(b) => rb = rb.body(b),
        Outgoing::Stream(incoming) => {
            if !incoming.is_end_stream() {
                rb = rb.body(reqwest::Body::wrap_stream(BodyDataStream::new(incoming)));
            }
        }
    }
    rb.send().await.map_err(|e| net_error_text(&e))
}

async fn forward(inner: &Arc<Inner>, fwd: Forward, body: Outgoing, mut done: Option<Done>, retry: Option<Retry>) -> Resp {
    let mut sent = send_upstream(inner, &fwd, body).await;
    // Model riêng của task bị từ chối: bỏ câu trả lời này, gửi lại đúng request Claude Code gửi.
    if let (Some(retry), Ok(resp)) = (retry, &sent) {
        if matches!(resp.status().as_u16(), 400 | 404) {
            if let Some(d) = done.as_mut() {
                d.row.outcome = Some(retry.outcome.to_string());
            }
            sent = send_upstream(inner, &fwd, Outgoing::Bytes(retry.raw)).await;
        }
    }
    let mut upstream = match sent {
        Ok(r) => r,
        Err(message) => {
            if let Some(d) = done {
                d.finish(502, None);
            }
            return bad_gateway(&message);
        }
    };

    inner.capture_limits(upstream.headers());
    let status = upstream.status();
    let content_type = upstream.headers().get(CONTENT_TYPE).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).unwrap_or_default();
    let mut tap = UsageTap::new(&content_type);
    // Số byte thân còn phải chuyển (None = không biết trước: chunked / tới khi đóng kết nối).
    let expected = upstream.content_length();

    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(8);
    let mut resp = Response::new(if expected == Some(0) { ProxyBody::Full(None) } else { ProxyBody::Stream(rx) });
    *resp.status_mut() = status;
    for (k, v) in upstream.headers() {
        // Khung truyền là việc của từng chặng: hyper tự đặt lại cho chặng về Claude Code.
        if matches!(k.as_str(), "transfer-encoding" | "connection" | "keep-alive") {
            continue;
        }
        resp.headers_mut().append(k.clone(), v.clone());
    }
    if expected == Some(0) {
        if let Some(d) = done {
            d.finish(status.as_u16(), Some(tap.result()));
        }
        return resp;
    }

    tokio::spawn(async move {
        let mut passed: u64 = 0;
        let outcome = loop {
            tokio::select! {
                biased;
                chunk = upstream.chunk() => match chunk {
                    Ok(Some(c)) => {
                        tap.push(&c);
                        passed += c.len() as u64;
                        if tx.send(Ok(c)).await.is_err() {
                            break 499;
                        }
                        // Thân có content-length: hyper thôi đọc kênh sau byte cuối, đừng tưởng đó là Claude Code bỏ lượt.
                        if expected.is_some_and(|n| passed >= n) {
                            break status.as_u16();
                        }
                    }
                    Ok(None) => break status.as_u16(),
                    Err(e) => {
                        let _ = tx.send(Err(io::Error::other(e))).await;
                        break 499;
                    }
                },
                // Claude Code bấm Esc / đóng kết nối thì hủy lượt ở upstream.
                _ = tx.closed() => break 499,
            }
        };
        drop(upstream);
        if let Some(d) = done {
            d.finish(outcome, Some(tap.result()));
        }
    });
    resp
}

impl Inner {
    /// Gói Pro/Max (đăng nhập claude.ai) trả hạn mức 5 giờ / 7 ngày theo từng lượt. Khóa API / gateway thì không có.
    pub(crate) fn capture_limits(&self, headers: &HeaderMap) {
        let g = |k: &str| headers.get(format!("anthropic-ratelimit-unified-{k}")).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).unwrap_or_default();
        if g("status").is_empty() && g("5h-utilization").is_empty() && g("7d-utilization").is_empty() {
            return;
        }
        let num = |s: String| {
            let n = str_to_number(&s);
            number(if n.is_nan() { 0.0 } else { n })
        };
        let win = |w: &str| match parse_float(&g(&format!("{w}-utilization"))).filter(|u| u.is_finite()) {
            Some(u) => json!({ "util": number(if u > 1.5 { u / 100.0 } else { u }), "reset": num(g(&format!("{w}-reset"))), "status": g(&format!("{w}-status")) }),
            None => Value::Null,
        };
        let limits = json!({
            "at": now_ms(),
            "status": g("status"),
            "reset": num(g("reset")),
            "claim": g("representative-claim"),
            "h5": win("5h"),
            "d7": win("7d"),
            "overage": g("overage-status"),
        });
        *lock(&self.limits) = Some(limits);
    }

    /// Project của subagent vừa bắt: theo phiên đã thấy qua proxy, không thì theo thư mục làm việc.
    fn project_of_hook(&self, ev: &Value) -> String {
        if let Some(session) = ev.get("session_id").and_then(Value::as_str) {
            if let Some(p) = self.db.as_ref().and_then(|db| db.project_of_session(session)).filter(|p| !p.is_empty()) {
                return p;
            }
        }
        let Some(cwd) = ev.get("cwd").and_then(Value::as_str).map(resolve_path) else { return OUTSIDE.to_string() };
        let mut hits: Vec<Value> = self
            .project_list()
            .into_iter()
            .filter(|p| p.get("cwd").and_then(Value::as_str).is_some_and(|c| !c.is_empty() && cwd.starts_with(resolve_path(c))))
            .collect();
        // Project lồng nhau: thư mục sâu nhất thắng.
        hits.sort_by_key(|p| std::cmp::Reverse(p.get("cwd").and_then(Value::as_str).map_or(0, len_utf16)));
        match hits.first().map(|p| p.get("id")) {
            Some(id) if truthy(id) => js_string(id),
            _ => OUTSIDE.to_string(),
        }
    }
}

// ─── Hook SubagentStart ────────────────────────────────────────────────────
// Input của Claude Code: { session_id, cwd, hook_event_name, agent_id, agent_type }. Trả lời là stdout của hook.

fn subagent_context(agent_type: &str, router: Option<&RouterDef>) -> Option<String> {
    let router = router?; // có router thì sub agent đặt tên không áp dụng
    if agent_type.to_lowercase() != "general-purpose" {
        return None;
    }
    Some(format!(
        "Git Menorah Inference Router ({}) runs this subagent: a judge reads the task you were given and picks the Claude model for that kind of task. Stay on that one task. If the work turns into a different kind of task, finish what you have and report back, so the parent can start a new subagent for it.",
        router.name
    ))
}

fn on_subagent_start(inner: &Inner, raw: &[u8]) -> Resp {
    let Ok(parsed) = serde_json::from_str::<Value>(&String::from_utf8_lossy(raw)) else { return empty(StatusCode::BAD_REQUEST) };
    let ev = if parsed.is_object() { parsed } else { json!({}) };
    // String(ev.agent_type ?? ev.subagent_type ?? '').trim().replace(/[^\w.:-]/g, '').slice(0, 64)
    let named = [ev.get("agent_type"), ev.get("subagent_type")].into_iter().flatten().find(|v| !v.is_null());
    let agent_type: String = named.map(|v| js_string(Some(v))).unwrap_or_default();
    let agent_type: String = js_trim(&agent_type).chars().filter(|c| catalog::is_agent_char(*c)).take(64).collect();
    let agent_id = if truthy(ev.get("agent_id")) { head_utf16(&js_string(ev.get("agent_id")), 64) } else { String::new() };
    if agent_id == HOOK_PROBE {
        return json_response(StatusCode::OK, "{\"probe\":\"ok\"}".to_string());
    }
    let project = inner.project_of_hook(&ev);
    if !agent_id.is_empty() && !agent_type.is_empty() {
        lock(&inner.caught).set(agent_id.clone(), Caught { agent_type: agent_type.clone(), project: project.clone() });
    }
    if let Some(db) = &inner.db {
        let session = ev.get("session_id").and_then(Value::as_str).map(|s| head_utf16(s, 64)).unwrap_or_default();
        db.record_subagent(&session, &project, &agent_id, &agent_type);
    }
    match subagent_context(&agent_type, inner.router_of(Some(&project))) {
        None => empty(StatusCode::NO_CONTENT),
        Some(context) => json_response(StatusCode::OK, json!({ "hookSpecificOutput": { "hookEventName": "SubagentStart", "additionalContext": context } }).to_string()),
    }
}

// ─── /v1/messages ──────────────────────────────────────────────────────────

async fn on_messages(inner: &Arc<Inner>, fwd: Forward, raw: Bytes, project: Option<String>, router: Option<&'static RouterDef>) -> Resp {
    let started = Instant::now();
    let parsed: Option<Value> = serde_json::from_slice(&raw).ok().or_else(|| serde_json::from_str(&String::from_utf8_lossy(&raw)).ok());
    let mut body = match parsed {
        Some(b) if b.is_object() || b.is_array() => b,
        _ => return forward(inner, fwd, Outgoing::Bytes(raw), None, None).await,
    };

    // Lượt của subagent mà hook SubagentStart đã bắt nhưng không mang x-claude-code-agent-type: bù từ hook.
    let mut th = TurnHeaders {
        request_class: header_of(&fwd.headers, "x-claude-code-request-class"),
        agent_type: header_of(&fwd.headers, "x-claude-code-agent-type"),
        agent_id: header_of(&fwd.headers, "x-claude-code-agent-id"),
    };
    if th.agent_type.is_empty() {
        if let Some(c) = lock(&inner.caught).get(&th.agent_id) {
            th.agent_type = c.agent_type;
        }
    }
    let mut route = classify(&th, &body);
    let (r_safety, r_main, r_advisor) = {
        let s = inner.store();
        let r = s.router();
        (truthy(r.get("safety")), r.get("main").and_then(Value::as_str).unwrap_or("").to_string(), r.get("advisor").and_then(Value::as_str).map(str::to_string))
    };
    let task_is = |route: &crate::route::Route, t: &str| route.task.as_deref() == Some(t);
    // Bật "chấm lượt kiểm tra an toàn": chấm như một subagent; lượt có safeguards của Anthropic vẫn để Claude.
    let safety = router.is_some() && task_is(&route, "safety") && !route.safeguards && r_safety;
    if safety {
        route.router = "active".into();
        route.agent_type = Some(SAFETY_AGENT.into());
    }
    // Main loop "judge": chấm theo lời người dùng mới nhất — mỗi lời chấm một lần, các lượt
    // tool loop sau đó trúng cache. `safeguards` có mặt ở mọi lượt main nên không loại theo nó.
    let main = router.is_some() && task_is(&route, "main") && r_main == "judge";
    if main {
        route.router = "active".into();
        route.agent_type = Some(MAIN_AGENT.into());
    }
    // Main loop "advise": không chấm — lượt chạy model advisor, lập kế hoạch và giao việc cho subagent
    // (subagent vẫn đi chấm). Phiên không có công cụ mở subagent thì không giao được: đi thẳng như thường.
    let advise_tool = if router.is_some() && task_is(&route, "main") && r_main == "advise" { agent_tool(&body) } else { None };
    if advise_tool.is_some() {
        route.router = "active".into();
        route.task = Some(ADVISOR_TASK.into());
    }
    // Ưu tiên: 1. router của project, 2. sub agent đặt tên. Project không có router: subagent trùng tên
    // một sub agent đặt trong project chạy model theo tên, không chấm — cả Explore.
    let named = if router.is_none() { inner.named_agent(project.as_deref(), route.agent.as_deref()) } else { None };
    if let Some(n) = &named {
        route.router = AGENTS.into();
        route.task = Some(n.name.clone());
        route.agent_type = None;
    }
    // Không router, không sub agent khớp: đi thẳng, không chấm, vẫn ghi để báo cáo thấy lượt.
    if router.is_none() && named.is_none() {
        route.router = DIRECT.into();
        route.task = Some(route.task.take().filter(|t| !t.is_empty()).unwrap_or_else(|| "subagent".into()));
    }
    if let (true, Some(r)) = (route.router == "active", router) {
        route.router = r.id.into();
    }
    let non_empty = |s: &Option<String>| s.clone().filter(|x| !x.is_empty());
    let mut row = Turn {
        project: project.clone(),
        router: Some(route.router.clone()),
        task: route.task.clone(),
        agent_type: non_empty(&route.agent_type).or_else(|| route.agent.clone()),
        session: header_of(&fwd.headers, "x-claude-code-session-id"),
        ..Turn::default()
    };
    let asked_model = body_model(&body);
    let (mut send, mut retry, mut claude): (Option<Bytes>, Option<&'static str>, Option<String>) = (None, None, None);
    if let (Some(tool), Some(router)) = (&advise_tool, router) {
        send = serde_json::to_vec(&advise_body(&body, router, tool, r_advisor.as_deref())).ok().map(Bytes::from);
        row.outcome = Some("advise".into());
        // Anthropic từ chối (model advisor không nhận tham số của lượt…): gửi lại đúng request Claude Code gửi.
        retry = Some("advise_fallback");
    }
    if let Some(n) = &named {
        row.outcome = Some("named".into());
        claude = n.claude.clone();
    }
    if let (Some(router), Some(agent_type)) = (router, non_empty(&route.agent_type)) {
        let prompt = if safety || main { last_user_prompt(&body) } else { task_prompt(&body) };
        let v = if prompt.is_empty() { Verdict::no_match() } else { verdict_for(inner, router, &agent_type, &prompt, &fwd.headers, project.as_deref()).await };
        row.task = Some(v.task.clone().unwrap_or_else(|| "unmatched".into()));
        row.outcome = Some(v.outcome.into());
        claude = v.task.and_then(|t| {
            let s = inner.store();
            field(field(s.cfg.get("router"), "tasks").and_then(|tasks| tasks.get(&t)), "claude").and_then(Value::as_str).map(str::to_string)
        });
    }
    // Model Claude riêng (của sub agent đặt tên, hoặc của task chấm được). Anthropic từ chối thì gửi lại model Claude Code chọn.
    if let Some(claude) = claude.filter(|c| !c.is_empty()) {
        if body.get("model").and_then(Value::as_str) != Some(claude.as_str()) {
            if let Value::Object(o) = &mut body {
                o.insert("model".into(), Value::String(claude));
                send = serde_json::to_vec(&body).ok().map(Bytes::from);
                row.outcome = Some("claude_model".into());
                retry = Some("claude_fallback");
            }
        }
    }
    drop(body);
    let done = Done { inner: inner.clone(), row, started, body_model: asked_model, fired: false };
    let retry = match (&send, retry) {
        (Some(_), Some(outcome)) => Some(Retry { raw: raw.clone(), outcome }),
        _ => None,
    };
    forward(inner, fwd, Outgoing::Bytes(send.unwrap_or(raw)), Some(done), retry).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_prefix() {
        let t = "0123456789abcdef0123456789abcdef";
        assert_eq!(after_token(&format!("/t/{t}/v1/messages"), t), Some("/v1/messages"));
        assert_eq!(after_token(&format!("/t/{t}/"), t), Some("/"));
        assert_eq!(after_token(&format!("/t/{t}"), t), None);
        assert_eq!(after_token(&format!("/t/{t}x/v1"), t), None);
        assert_eq!(after_token("/t/0123456789abcdef0123456789abcdee/v1", t), None);
        assert_eq!(after_token("/v1/messages", t), None);
        assert_eq!(after_token("/t//v1", ""), None);
    }

    #[test]
    fn project_paths() {
        assert_eq!(split_project("/p/proj-1/v1/messages"), (Some("proj-1"), "/v1/messages"));
        assert_eq!(split_project("/p/a_b/"), (Some("a_b"), "/"));
        assert_eq!(split_project("/g/v1/messages?beta=true"), (Some(OUTSIDE), "/v1/messages?beta=true"));
        // Không khớp mẫu: không có project, đường dẫn giữ nguyên.
        assert_eq!(split_project("/p/proj"), (None, "/p/proj"));
        assert_eq!(split_project("/p//v1"), (None, "/p//v1"));
        assert_eq!(split_project("/p/a.b/v1"), (None, "/p/a.b/v1"));
        assert_eq!(split_project(&format!("/p/{}/v1", "a".repeat(65))), (None, format!("/p/{}/v1", "a".repeat(65)).as_str()));
        assert_eq!(split_project("/g"), (None, "/g"));
        assert_eq!(split_project("/v1/messages"), (None, "/v1/messages"));
        assert!(is_messages("/v1/messages"));
        assert!(is_messages("/v1/messages?beta=true"));
        assert!(!is_messages("/v1/messages/count_tokens"));
        assert!(!is_messages("/v1/models"));
    }

    #[test]
    fn upstream_urls() {
        let u = |base: &str, p: &str| upstream_url(base, p).map(|u| u.to_string());
        assert_eq!(u("https://api.anthropic.com", "/v1/messages?beta=true").as_deref(), Ok("https://api.anthropic.com/v1/messages?beta=true"));
        assert_eq!(u("https://gw.example/anthropic/", "/v1/messages").as_deref(), Ok("https://gw.example/anthropic/v1/messages"));
        assert_eq!(u("http://127.0.0.1:8080/base?x=1#f", "/v1/models").as_deref(), Ok("http://127.0.0.1:8080/base/v1/models"));
        assert_eq!(u("ftp://x", "/v1").unwrap_err(), "Protocol \"ftp:\" not supported. Expected \"https:\"");
        assert_eq!(u("not a url", "/v1").unwrap_err(), "Invalid URL");
    }

    #[test]
    fn subagent_context_only_for_general_purpose_under_a_router() {
        let r = catalog::router_def("se");
        assert!(subagent_context("General-Purpose", Some(r)).is_some_and(|t| t.starts_with(&format!("Git Menorah Inference Router ({}) runs this subagent", r.name))));
        assert!(subagent_context("Explore", Some(r)).is_none());
        assert!(subagent_context("general-purpose", None).is_none());
    }
}
