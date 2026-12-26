// Máy chủ thật trên 127.0.0.1 với một Host giả: kiểm đúng ranh giới an toàn ghi ở đầu src/lib.rs.
// Không dùng mạng ngoài. (Nguồn không phải địa chỉ riêng không giả lập được qua socket thật — phần
// đó kiểm ở unit test của src/net.rs và src/server.rs.)
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::poll_fn;
use std::io::Read;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::{HeaderMap, Request};
use hyper_util::rt::TokioIo;
use menorah_remote::{qr_svg, Host, Options, Remote, TermEvent, BACKLOG_MAX, BODY_MAX, INPUT_MAX, MAX_STREAMS, PORTS};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

// ── Host giả ──
#[derive(Default)]
struct Fake {
    store: Mutex<Value>,
    saves: AtomicUsize,
    agents: Mutex<Vec<Value>>,
    agents_calls: AtomicUsize,
    agents_fail: AtomicBool,
    running: Mutex<HashMap<String, Value>>, // nodeId → snapshot mà peek trả; không có = phiên không chạy
    peek_calls: AtomicUsize,
    hold_peek: Mutex<Option<std::sync::mpsc::Receiver<()>>>, // có thì peek đứng chờ tới khi test nhả
    in_peek: AtomicBool,
    written: Mutex<Vec<(String, String)>>,
    chats: Mutex<Vec<Value>>,
    logs: Mutex<Vec<String>>,
}

impl Host for Fake {
    fn agents(&self) -> Result<Vec<Value>, String> {
        self.agents_calls.fetch_add(1, Ordering::SeqCst);
        if self.agents_fail.load(Ordering::SeqCst) {
            return Err("agentd is down".into());
        }
        Ok(self.agents.lock().unwrap().clone())
    }
    fn chat(&self, q: Value) -> Result<Value, String> {
        self.chats.lock().unwrap().push(q.clone());
        if q["nodeId"] == "boom" {
            return Err("transcript unreadable".into());
        }
        Ok(json!({ "items": [{ "role": "user", "text": "hello" }], "offset": 42, "q": q }))
    }
    fn peek(&self, node_id: &str) -> Result<Value, String> {
        self.peek_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(rx) = self.hold_peek.lock().unwrap().take() {
            self.in_peek.store(true, Ordering::SeqCst);
            let _ = rx.recv();
        }
        self.running.lock().unwrap().get(node_id).cloned().ok_or_else(|| "no session".to_string())
    }
    fn write(&self, node_id: &str, data: &str) -> bool {
        if !self.running.lock().unwrap().contains_key(node_id) {
            return false;
        }
        self.written.lock().unwrap().push((node_id.to_string(), data.to_string()));
        true
    }
    fn store_load(&self) -> Value {
        self.store.lock().unwrap().clone()
    }
    fn store_save(&self, value: Value) {
        self.saves.fetch_add(1, Ordering::SeqCst);
        *self.store.lock().unwrap() = value;
    }
    fn log(&self, msg: &str) {
        self.logs.lock().unwrap().push(msg.to_string());
    }
}

fn site() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("site")
}

async fn free_port() -> u16 {
    tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port()
}

fn fake() -> Arc<Fake> {
    let f = Fake::default();
    *f.agents.lock().unwrap() = vec![
        json!({ "nodeId": "n1", "projectId": "p1", "projectName": "Demo", "canvasId": "c1", "canvasName": "Main", "title": "Fix the bug", "agent": "claude",
                "sessionId": "sess-1", "cwd": "/work/demo", "status": "running", "last": "done", "subs": 0 }),
        json!({ "nodeId": "n2", "projectId": "p1", "projectName": "Demo", "canvasId": "c1", "canvasName": "Main", "title": "Shell", "agent": "shell",
                "sessionId": "", "cwd": "/work/demo", "status": "stopped", "last": "", "subs": 0 }),
        json!({ "nodeId": "boom", "agent": "codex", "sessionId": "sess-9", "status": "idle" }),
    ];
    f.running.lock().unwrap().insert(
        "n1".into(),
        json!({ "buffer": "0123456789", "total": 10, "cols": 100, "rows": 30, "sessionId": "sess-1", "agent": "claude" }),
    );
    Arc::new(f)
}

fn remote_for(host: &Arc<Fake>) -> Remote {
    Remote::new(Options { app_dir: site().join("app"), xterm_dir: site().join("xterm"), host: host.clone(), version: "9.8.7".into() })
}

// Máy chủ đang bật trên một cổng trống + token của nó.
async fn boot() -> (Remote, Arc<Fake>, u16, String) {
    let host = fake();
    *host.store.lock().unwrap() = json!({ "port": free_port().await });
    let remote = remote_for(&host);
    let st = remote.set(json!({ "on": true })).await.unwrap();
    assert_eq!(st["on"], true, "could not start: {st}");
    let token = host.store.lock().unwrap()["token"].as_str().unwrap().to_string();
    (remote, host, st["port"].as_u64().unwrap() as u16, token)
}

// ── Máy khách HTTP tối thiểu ──
struct Once(Option<Bytes>);

impl Body for Once {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(self.0.take().map(|b| Ok(Frame::data(b))))
    }
    fn is_end_stream(&self) -> bool {
        self.0.is_none()
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.0.as_ref().map_or(0, |b| b.len() as u64))
    }
}

struct Reply {
    status: u16,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {:?}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map(|v| v.to_str().unwrap()).unwrap_or("")
    }
}

fn request(method: &str, path: &str, token: Option<&str>) -> hyper::http::request::Builder {
    let mut b = Request::builder().method(method).uri(path).header("host", "127.0.0.1");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b
}

async fn open(port: u16, req: Request<Once>) -> (hyper::Response<Incoming>, JoinHandle<()>) {
    let sock = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(sock)).await.unwrap();
    let conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    (tx.send_request(req).await.unwrap(), conn)
}

async fn send(port: u16, req: Request<Once>) -> Reply {
    let (res, _conn) = open(port, req).await;
    let (status, headers) = (res.status().as_u16(), res.headers().clone());
    let mut body = res.into_body();
    let mut out = Vec::new();
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        if let Ok(d) = frame.unwrap().into_data() {
            out.extend_from_slice(&d);
        }
    }
    Reply { status, headers, body: out }
}

async fn get(port: u16, path: &str, token: Option<&str>) -> Reply {
    send(port, request("GET", path, token).body(Once(None)).unwrap()).await
}

async fn post(port: u16, path: &str, token: Option<&str>, body: impl Into<Bytes>) -> Reply {
    send(port, request("POST", path, token).header("content-type", "application/json").body(Once(Some(body.into()))).unwrap()).await
}

// Gửi nguyên văn một request (đường dẫn mà http::Uri của máy khách không cho viết).
async fn raw(port: u16, head: &str) -> String {
    let mut sock = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    sock.write_all(format!("{head}\r\nhost: 127.0.0.1\r\nconnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), sock.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

// Luồng NDJSON của /api/term, đọc từng dòng.
struct Term {
    status: u16,
    headers: HeaderMap,
    body: Incoming,
    buf: Vec<u8>,
    conn: JoinHandle<()>,
}

impl Term {
    async fn open(port: u16, node: &str, token: &str) -> Term {
        let (res, conn) = open(port, request("GET", &format!("/api/term?nodeId={node}"), Some(token)).body(Once(None)).unwrap()).await;
        Term { status: res.status().as_u16(), headers: res.headers().clone(), body: res.into_body(), buf: Vec::new(), conn }
    }

    // Dòng kế tiếp; None khi máy chủ đóng luồng (êm hay bị cắt).
    async fn line(&mut self) -> Option<Value> {
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                return Some(serde_json::from_slice(&line).unwrap());
            }
            let frame = tokio::time::timeout(Duration::from_secs(10), poll_fn(|cx| Pin::new(&mut self.body).poll_frame(cx))).await.expect("term stream stalled");
            match frame {
                Some(Ok(f)) => {
                    if let Ok(d) = f.into_data() {
                        self.buf.extend_from_slice(&d);
                    }
                }
                _ => return None,
            }
        }
    }

    async fn close(self) {
        self.conn.abort();
        let _ = self.conn.await;
    }
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..500 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn unbase64(s: &str) -> Vec<u8> {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|c| *c != b'=') {
        acc = (acc << 6) | T.iter().position(|t| *t == c).unwrap() as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

const SECURITY_HEADERS: [(&str, &str); 5] = [
    ("cache-control", "no-store"),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("cross-origin-resource-policy", "same-origin"),
    ("x-frame-options", "DENY"),
];

fn assert_headers(r: &Reply, what: &str) {
    for (k, v) in SECURITY_HEADERS {
        assert_eq!(r.header(k), v, "{what}: header {k}");
    }
    for k in r.headers.keys() {
        assert!(!k.as_str().starts_with("access-control-"), "{what}: CORS header {k}");
    }
}

// ── Trạng thái: mặc định tắt, đúng hình dạng mà Settings đọc ──
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn off_by_default_and_state_keeps_its_shape() {
    let host = fake();
    let port = free_port().await;
    *host.store.lock().unwrap() = json!({ "port": port, "theme": "dark" });
    let remote = remote_for(&host);

    let st = remote.state().await;
    assert_eq!(st, json!({ "on": false, "port": 0, "error": "", "addresses": st["addresses"], "address": st["address"], "url": "", "qr": "", "clients": [] }));
    assert!(!remote.is_on());
    assert_eq!(host.saves.load(Ordering::SeqCst), 0, "nothing is written while it stays off");
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err(), "no socket is open while it is off");
    for a in st["addresses"].as_array().unwrap() {
        assert!(a["name"].is_string() && menorah_remote::is_lan(a["address"].as_str().unwrap()), "{a}");
    }

    // Chỉ đổi địa chỉ: không bật.
    let st = remote.set(json!({ "address": "10.250.250.250" })).await.unwrap();
    assert_eq!(st["on"], false);
    assert_eq!(remote.set(Value::Null).await.unwrap()["on"], false);

    let st = remote.set(json!({ "on": true })).await.unwrap();
    assert_eq!(st["on"], true);
    assert_eq!(st["port"], port);
    assert_eq!(st["error"], "");
    assert!(remote.is_on());
    let saved = host.store.lock().unwrap().clone();
    let token = saved["token"].as_str().unwrap().to_string();
    assert!(token.len() == 32 && token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "128-bit hex token, got {token}");
    assert_eq!(saved["port"], port);
    assert_eq!(saved["theme"], "dark", "the rest of the saved object is kept");
    assert_eq!(st.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>().len(), 8);

    // Địa chỉ đã chọn không có trên máy → tự lấy cái đầu. Token chỉ nằm ở #fragment.
    if let Some(first) = st["addresses"].as_array().unwrap().first() {
        assert_eq!(st["address"], first["address"]);
        let url = st["url"].as_str().unwrap();
        assert_eq!(url, format!("http://{}:{port}/#t={token}", first["address"].as_str().unwrap()));
        assert_eq!(url.matches(&token).count(), 1);
        assert!(!url.split('#').next().unwrap().contains(&token));
        let qr = st["qr"].as_str().unwrap().strip_prefix("data:image/svg+xml;base64,").expect("qr is a data URL");
        assert_eq!(String::from_utf8(unbase64(qr)).unwrap(), qr_svg(url, 4));
    } else {
        assert_eq!((st["address"].as_str(), st["url"].as_str(), st["qr"].as_str()), (Some(""), Some(""), Some("")));
    }

    assert_eq!(get(port, "/api/info", Some(&token)).await.status, 200);
    // Bật lần nữa không làm gì.
    assert_eq!(remote.set(json!({ "on": true })).await.unwrap()["port"], port);

    let st = remote.set(json!({ "on": false })).await.unwrap();
    assert_eq!((st["on"].as_bool(), st["url"].as_str(), st["qr"].as_str()), (Some(false), Some(""), Some("")));
    assert_eq!(st["clients"], json!([]));
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err(), "the port is closed once it is off");

    // Bật lại: cùng cổng, cùng token (liên kết đã quét vẫn dùng được).
    let st = remote.set(json!({ "on": true })).await.unwrap();
    assert_eq!(st["port"], port);
    assert_eq!(host.store.lock().unwrap()["token"], token.as_str());
    assert_eq!(get(port, "/api/info", Some(&token)).await.status, 200);
    remote.shutdown().await;
    assert!(!remote.is_on());
    let logs = host.logs.lock().unwrap().clone();
    assert!(logs.contains(&format!("remote: listening on :{port}")) && logs.contains(&"remote: stopped".to_string()), "{logs:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_token_is_reused_and_a_bad_one_replaced() {
    let host = fake();
    *host.store.lock().unwrap() = json!({ "port": free_port().await, "token": "00112233445566778899aabbccddeeff" });
    let remote = remote_for(&host);
    let st = remote.set(json!({ "on": true })).await.unwrap();
    assert_eq!(host.store.lock().unwrap()["token"], "00112233445566778899aabbccddeeff");
    assert_eq!(get(st["port"].as_u64().unwrap() as u16, "/api/info", Some("00112233445566778899aabbccddeeff")).await.status, 200);
    remote.shutdown().await;

    let host = fake();
    *host.store.lock().unwrap() = json!({ "port": free_port().await, "token": "password" });
    let remote = remote_for(&host);
    let st = remote.set(json!({ "on": true })).await.unwrap();
    let token = host.store.lock().unwrap()["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 32);
    assert_eq!(get(st["port"].as_u64().unwrap() as u16, "/api/info", Some("password")).await.status, 401);
    remote.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_saved_port_falls_back_to_the_list() {
    let busy = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let taken = busy.local_addr().unwrap().port();
    let host = fake();
    *host.store.lock().unwrap() = json!({ "port": taken });
    let remote = remote_for(&host);
    let st = remote.set(json!({ "on": true })).await.unwrap();
    if st["on"] == true {
        let port = st["port"].as_u64().unwrap() as u16;
        assert!(PORTS.contains(&port), "fell back to {port}");
        assert_eq!(host.store.lock().unwrap()["port"], port, "the port that worked is remembered");
    } else {
        // Cả 4996–5005 đang bận trên máy chạy test.
        assert_eq!(st["error"], "No free port (4996–5005)");
        assert_eq!(st["url"], "");
    }
    remote.shutdown().await;
}

// ── Token ──
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_needs_the_token_and_guessing_locks_the_ip() {
    let (remote, host, port, token) = boot().await;

    let r = get(port, "/api/info", None).await;
    assert_eq!((r.status, r.json()), (401, json!({ "error": "Unauthorized" })));
    assert_headers(&r, "401");
    let almost = format!("{}{}", &token[..31], if token.ends_with('0') { "1" } else { "0" });
    for (path, auth) in [
        ("/api/agents", "Bearer 00000000000000000000000000000000".to_string()),
        ("/api/agents", format!("Bearer {almost}")),
        ("/api/chat?nodeId=n1", format!("bearer {token}")),
        ("/api/term?nodeId=n1", format!("Basic {token}")),
        ("/api/info", token.clone()),
        ("/api/nope", format!("Bearer  {token}")),
    ] {
        let r = send(port, Request::builder().uri(path).header("host", "x").header("authorization", &auth).body(Once(None)).unwrap()).await;
        assert_eq!((r.status, r.json()), (401, json!({ "error": "Unauthorized" })), "{path} with {auth:?}");
    }
    // Token không được nhận qua query hay cookie.
    let r = send(port, request("GET", &format!("/api/info?t={token}&token={token}"), None).header("cookie", format!("t={token}")).body(Once(None)).unwrap()).await;
    assert_eq!(r.status, 401);
    // Tới đây là 8 lần sai → IP bị khóa: kể cả token đúng cũng 429, và không chạm tới app.
    let calls = host.agents_calls.load(Ordering::SeqCst);
    for path in ["/api/info", "/api/agents", "/api/term?nodeId=n1"] {
        let r = get(port, path, Some(&token)).await;
        assert_eq!((r.status, r.json()), (429, json!({ "error": "Too many attempts — try again in a minute" })), "{path}");
        assert_headers(&r, "429");
    }
    let r = post(port, "/api/input", Some(&token), r#"{"nodeId":"n1","data":"x"}"#).await;
    assert_eq!(r.status, 429);
    assert_eq!(host.agents_calls.load(Ordering::SeqCst), calls);
    assert_eq!(host.peek_calls.load(Ordering::SeqCst), 0);
    assert!(host.written.lock().unwrap().is_empty());
    assert_eq!(remote.state().await["clients"], json!([]), "a device that never authenticated is not listed");
    // Trang tĩnh (không chứa bí mật) vẫn mở được để hiện hướng dẫn quét lại.
    assert_eq!(get(port, "/", None).await.status, 200);

    // Tạo liên kết mới xóa khóa; token mới vào được.
    remote.rotate().await.unwrap();
    let fresh = host.store.lock().unwrap()["token"].as_str().unwrap().to_string();
    assert_eq!(get(port, "/api/info", Some(&fresh)).await.status, 200);
    remote.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seven_wrong_tries_do_not_lock() {
    let (remote, _host, port, token) = boot().await;
    for _ in 0..7 {
        assert_eq!(get(port, "/api/info", Some("wrong")).await.status, 401);
    }
    assert_eq!(get(port, "/api/info", Some(&token)).await.status, 200);
    assert_eq!(get(port, "/api/info", Some("wrong")).await.status, 401);
    assert_eq!(get(port, "/api/info", Some(&token)).await.status, 429);
    remote.shutdown().await;
}

// ── API với token đúng ──
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn info_agents_and_chat_work_with_the_token() {
    let (remote, host, port, token) = boot().await;

    let r = get(port, "/api/info", Some(&token)).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), "application/json; charset=utf-8");
    assert_headers(&r, "info");
    let info = r.json();
    assert_eq!(info["version"], "9.8.7");
    assert_eq!(info["platform"], if cfg!(target_os = "macos") { "darwin" } else if cfg!(windows) { "win32" } else { std::env::consts::OS });
    assert!(!info["name"].as_str().unwrap().is_empty());
    assert_eq!(info.as_object().unwrap().len(), 3);

    let r = get(port, "/api/agents", Some(&token)).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json(), json!({ "agents": *host.agents.lock().unwrap() }));
    // Nhiều máy cùng hỏi trong 1 giây: một lần gọi app.
    for _ in 0..5 {
        assert_eq!(get(port, "/api/agents", Some(&token)).await.status, 200);
    }
    assert_eq!(host.agents_calls.load(Ordering::SeqCst), 1);

    // Chat: trình duyệt chỉ chọn được nodeId; agent và session id do máy chủ tra ra.
    let r = get(port, "/api/chat?nodeId=n1&offset=120&sessionId=../../etc/passwd&agent=evil&path=/etc/passwd", Some(&token)).await;
    assert_eq!(r.status, 200);
    let q = json!({ "nodeId": "n1", "agent": "claude", "sessionId": "sess-1", "offset": 120 });
    assert_eq!(r.json(), json!({ "items": [{ "role": "user", "text": "hello" }], "offset": 42, "q": q }));
    assert_eq!(*host.chats.lock().unwrap(), vec![q]);
    let r = get(port, "/api/chat?nodeId=n2&offset=abc", Some(&token)).await;
    assert_eq!(r.json()["q"], json!({ "nodeId": "n2", "agent": "shell", "sessionId": "", "offset": 0 }));

    for path in ["/api/chat?nodeId=nope", "/api/chat", "/api/chat?nodeId=../n1", "/api/chat?nodeId=sess-1"] {
        let r = get(port, path, Some(&token)).await;
        assert_eq!((r.status, r.json()), (404, json!({ "error": "Unknown agent" })), "{path}");
    }
    assert_eq!(host.chats.lock().unwrap().len(), 2);

    // App báo lỗi: 500 chung chung, chi tiết chỉ vào log.
    let r = get(port, "/api/chat?nodeId=boom", Some(&token)).await;
    assert_eq!((r.status, r.json()), (500, json!({ "error": "Server error" })));
    assert!(host.logs.lock().unwrap().contains(&"remote: GET /api/chat failed: transcript unreadable".to_string()));

    for (method, path) in [("GET", "/api/nope"), ("GET", "/api/"), ("POST", "/api/agents"), ("GET", "/api/input"), ("POST", "/api/term?nodeId=n1"), ("HEAD", "/api/info")] {
        let r = send(port, request(method, path, Some(&token)).body(Once(None)).unwrap()).await;
        assert_eq!(r.status, 404, "{method} {path}");
    }

    // Máy vừa gọi hiện trong danh sách thiết bị của Settings.
    let ua = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
    send(port, request("GET", "/api/info", Some(&token)).header("user-agent", ua).body(Once(None)).unwrap()).await;
    let st = remote.state().await;
    let c = &st["clients"];
    assert_eq!(c.as_array().unwrap().len(), 1);
    assert_eq!((c[0]["ip"].as_str(), c[0]["ua"].as_str()), (Some("127.0.0.1"), Some("iPhone · Safari")));
    assert!(c[0]["since"].as_u64().unwrap() > 1_600_000_000_000 && c[0]["seen"].as_u64().unwrap() >= c[0]["since"].as_u64().unwrap());
    assert_eq!(c[0].as_object().unwrap().len(), 4);
    remote.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_agent_list_is_not_cached() {
    let (remote, host, port, token) = boot().await;
    host.agents_fail.store(true, Ordering::SeqCst);
    let r = get(port, "/api/agents", Some(&token)).await;
    assert_eq!((r.status, r.json()), (500, json!({ "error": "Server error" })));
    host.agents_fail.store(false, Ordering::SeqCst);
    assert_eq!(get(port, "/api/agents", Some(&token)).await.status, 200);
    assert_eq!(host.agents_calls.load(Ordering::SeqCst), 2);
    remote.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_reaches_only_running_sessions() {
    let (remote, host, port, token) = boot().await;

    let r = post(port, "/api/input", Some(&token), json!({ "nodeId": "n1", "data": "ls -la\r" }).to_string()).await;
    assert_eq!((r.status, r.json()), (200, json!({ "ok": true })));
    let r = post(port, "/api/input", Some(&token), json!({ "nodeId": "n1", "data": "\u{1b}[A🕎" }).to_string()).await;
    assert_eq!(r.status, 200);
    assert_eq!(*host.written.lock().unwrap(), vec![("n1".to_string(), "ls -la\r".to_string()), ("n1".to_string(), "\u{1b}[A🕎".to_string())]);

    // Phiên không chạy (hoặc node lạ): từ chối, không gõ gì, không mở phiên.
    for node in ["n2", "nope", ""] {
        let r = post(port, "/api/input", Some(&token), json!({ "nodeId": node, "data": "rm -rf /\r" }).to_string()).await;
        assert_eq!((r.status, r.json()), (409, json!({ "error": "Not running" })), "node {node:?}");
    }
    assert_eq!(host.written.lock().unwrap().len(), 2);
    assert_eq!(host.peek_calls.load(Ordering::SeqCst), 0);

    for bad in [
        "".to_string(),
        "not json".to_string(),
        "null".to_string(),
        "[]".to_string(),
        r#"{"nodeId":"n1"}"#.to_string(),
        r#"{"data":"x"}"#.to_string(),
        r#"{"nodeId":"n1","data":""}"#.to_string(),
        r#"{"nodeId":"n1","data":7}"#.to_string(),
        r#"{"nodeId":1,"data":"x"}"#.to_string(),
        r#"{"nodeId":"n1","data":["x"]}"#.to_string(),
        json!({ "nodeId": "n1", "data": "x".repeat(INPUT_MAX + 1) }).to_string(),
    ] {
        let r = post(port, "/api/input", Some(&token), bad.clone()).await;
        assert_eq!((r.status, r.json()), (400, json!({ "error": "Bad request" })), "body {:?}", bad.chars().take(40).collect::<String>());
    }
    // Đúng bằng giới hạn thì nhận.
    let r = post(port, "/api/input", Some(&token), json!({ "nodeId": "n1", "data": "y".repeat(INPUT_MAX) }).to_string()).await;
    assert_eq!(r.status, 200);
    // Giới hạn tính như String.length của bản gốc (đơn vị UTF-16), không phải số byte: 30000 chữ "é" = 60000 byte vẫn nhận.
    let r = post(port, "/api/input", Some(&token), json!({ "nodeId": "n1", "data": "é".repeat(30_000) }).to_string()).await;
    assert_eq!(r.status, 200);
    host.written.lock().unwrap().pop();
    assert_eq!(host.written.lock().unwrap().len(), 3);

    // Thân request quá 64 KiB: từ chối trước khi đọc JSON.
    let r = post(port, "/api/input", Some(&token), format!(r#"{{"nodeId":"n1","data":"x","pad":"{}"}}"#, "p".repeat(BODY_MAX))).await;
    assert_eq!((r.status, r.json()), (413, json!({ "error": "Request too large" })));
    assert_eq!(host.written.lock().unwrap().len(), 3);

    // Không có token thì thân request không được đọc tới.
    let r = post(port, "/api/input", None, json!({ "nodeId": "n1", "data": "x" }).to_string()).await;
    assert_eq!(r.status, 401);
    assert_eq!(host.written.lock().unwrap().len(), 3);
    remote.shutdown().await;
}

// ── Luồng terminal ──
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn term_stream_sends_init_then_live_events() {
    let (remote, host, port, token) = boot().await;
    assert!(!remote.has_taps());

    let mut term = Term::open(port, "n1", &token).await;
    assert_eq!(term.status, 200);
    assert_eq!(term.headers["content-type"], "application/x-ndjson; charset=utf-8");
    for (k, v) in SECURITY_HEADERS {
        assert_eq!(term.headers[k], v);
    }
    assert_eq!(term.line().await.unwrap(), json!({ "t": "init", "buffer": "0123456789", "cols": 100, "rows": 30, "sessionId": "sess-1", "agent": "claude" }));
    assert!(remote.has_taps());

    remote.push("n1", TermEvent::Data { data: "hello".into(), end: Some(15) });
    assert_eq!(term.line().await.unwrap(), json!({ "t": "data", "data": "hello" }));
    remote.push("n1", TermEvent::Data { data: "old".into(), end: Some(10) }); // đã nằm trong snapshot → bỏ
    remote.push("other", TermEvent::Data { data: "not mine".into(), end: Some(99) }); // terminal khác → bỏ
    remote.push("n1", TermEvent::Data { data: "no end".into(), end: None });
    assert_eq!(term.line().await.unwrap(), json!({ "t": "data", "data": "no end" }));
    remote.push("n1", TermEvent::Resize { cols: 120, rows: 40 });
    assert_eq!(term.line().await.unwrap(), json!({ "t": "resize", "cols": 120, "rows": 40 }));
    remote.push("n1", TermEvent::Session { session_id: "sess-2".into() });
    assert_eq!(term.line().await.unwrap(), json!({ "t": "session", "sessionId": "sess-2" }));

    // Đang xem terminal thì máy vẫn hiện trong danh sách thiết bị.
    assert_eq!(remote.state().await["clients"][0]["ip"], "127.0.0.1");

    // Phiên thoát: dòng "exit" rồi máy chủ đóng luồng êm.
    remote.push("n1", TermEvent::Exit { code: 0 });
    assert_eq!(term.line().await.unwrap(), json!({ "t": "exit", "code": 0 }));
    assert_eq!(term.line().await, None);
    until("the stream is forgotten", || !remote.has_taps()).await;
    remote.push("n1", TermEvent::Data { data: "nobody listens".into(), end: None });

    // Chỉ xem phiên đang chạy: peek thất bại → 409, không có gì được mở.
    let term = Term::open(port, "n2", &token).await;
    assert_eq!(term.status, 409);
    term.close().await;
    let r = get(port, "/api/term?nodeId=n2", Some(&token)).await;
    assert_eq!((r.status, r.json()), (409, json!({ "error": "Not running" })));
    let r = get(port, "/api/term", Some(&token)).await;
    assert_eq!(r.status, 409);
    assert_eq!(get(port, "/api/term?nodeId=n1", Some("wrong")).await.status, 401);
    assert_eq!(get(port, "/api/term?nodeId=n1", None).await.status, 401);
    until("refused streams leave nothing behind", || !remote.has_taps()).await;
    assert!(host.written.lock().unwrap().is_empty());
    remote.shutdown().await;
}

// Sự kiện tới trong lúc chờ snapshot được giữ lại; byte đã nằm trong snapshot không gửi lần hai.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_during_the_snapshot_are_neither_lost_nor_repeated() {
    let (remote, host, port, token) = boot().await;
    let (release, hold) = std::sync::mpsc::channel();
    *host.hold_peek.lock().unwrap() = Some(hold);

    let opening = tokio::spawn({
        let token = token.clone();
        async move { Term::open(port, "n1", &token).await }
    });
    until("peek is in flight", || host.in_peek.load(Ordering::SeqCst)).await;
    assert!(remote.has_taps(), "the stream listens before the snapshot is taken");
    remote.push("n1", TermEvent::Data { data: "567".into(), end: Some(8) }); // trọn trong snapshot (total = 10)
    remote.push("n1", TermEvent::Data { data: "89AB".into(), end: Some(12) }); // vắt qua mốc → "AB"
    remote.push("n1", TermEvent::Resize { cols: 90, rows: 20 });
    remote.push("n1", TermEvent::Data { data: "CDE".into(), end: Some(15) });
    release.send(()).unwrap();

    let mut term = opening.await.unwrap();
    assert_eq!(term.line().await.unwrap()["t"], "init");
    assert_eq!(term.line().await.unwrap(), json!({ "t": "data", "data": "AB" }));
    assert_eq!(term.line().await.unwrap(), json!({ "t": "resize", "cols": 90, "rows": 20 }));
    assert_eq!(term.line().await.unwrap(), json!({ "t": "data", "data": "CDE" }));
    remote.push("n1", TermEvent::Data { data: "F".into(), end: Some(16) });
    assert_eq!(term.line().await.unwrap(), json!({ "t": "data", "data": "F" }));

    // Máy xem tự ngắt: máy chủ gỡ luồng.
    term.close().await;
    until("the closed stream is forgotten", || !remote.has_taps()).await;
    remote.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_most_24_terminals_are_open_at_once() {
    let (remote, _host, port, token) = boot().await;
    let mut open = Vec::new();
    for i in 0..MAX_STREAMS {
        let mut t = Term::open(port, "n1", &token).await;
        assert_eq!(t.status, 200, "stream {i}");
        assert_eq!(t.line().await.unwrap()["t"], "init");
        open.push(t);
    }
    let r = get(port, "/api/term?nodeId=n1", Some(&token)).await;
    assert_eq!((r.status, r.json()), (503, json!({ "error": "Too many open terminals" })));

    // Mỗi luồng đều nhận sự kiện.
    remote.push("n1", TermEvent::Data { data: "all".into(), end: Some(13) });
    for t in &mut open {
        assert_eq!(t.line().await.unwrap(), json!({ "t": "data", "data": "all" }));
    }

    // Một máy rời đi thì có chỗ cho máy khác.
    open.pop().unwrap().close().await;
    let mut again = None;
    for _ in 0..200 {
        let t = Term::open(port, "n1", &token).await;
        if t.status == 200 {
            again = Some(t);
            break;
        }
        t.close().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(again.expect("a slot frees up").line().await.unwrap()["t"], "init");
    remote.shutdown().await;
}

// Máy xem không đọc kịp: quá 4 MB tồn thì máy chủ cắt kết nối thay vì giữ mãi trong bộ nhớ.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewer_that_stops_reading_is_cut_off() {
    let (remote, _host, port, token) = boot().await;
    let mut term = Term::open(port, "n1", &token).await;
    assert_eq!(term.line().await.unwrap()["t"], "init");

    let chunk = "x".repeat(64 * 1024);
    let mut sent = 0usize;
    let mut end = 10u64;
    // Không đọc gì từ `term` trong lúc đẩy.
    while remote.has_taps() && sent < 64 * BACKLOG_MAX {
        end += chunk.len() as u64;
        remote.push("n1", TermEvent::Data { data: chunk.clone(), end: Some(end) });
        sent += chunk.len();
        tokio::task::yield_now().await;
    }
    until("the stalled stream is dropped", || !remote.has_taps()).await;
    assert!(sent > BACKLOG_MAX, "cut after {sent} bytes");

    // Phía máy xem: luồng đứt giữa chừng, không nhận đủ những gì đã đẩy.
    let mut got = 0usize;
    while let Some(line) = term.line().await {
        got += line["data"].as_str().map_or(0, str::len);
    }
    assert!(got < sent, "viewer got {got} of {sent} bytes");
    remote.shutdown().await;
}

// ── Tệp tĩnh ──
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_files_come_from_the_whitelist_only() {
    let (remote, _host, port, token) = boot().await;
    let app = site().join("app");
    let xterm = site().join("xterm");
    let js = "text/javascript; charset=utf-8";
    let css = "text/css; charset=utf-8";
    let listed = [
        ("/", app.join("remote.html"), "text/html; charset=utf-8"),
        ("/remote.js", app.join("remote.js"), js),
        ("/remote.css", app.join("remote.css"), css),
        ("/util.js", app.join("util.js"), js),
        ("/chat.js", app.join("chat.js"), js),
        ("/app.css", app.join("app.css"), css),
        ("/vendor/xterm/css/xterm.css", xterm.join("xterm/css/xterm.css"), css),
        ("/vendor/xterm/lib/xterm.js", xterm.join("xterm/lib/xterm.js"), js),
        ("/vendor/addon-unicode11/lib/addon-unicode11.js", xterm.join("addon-unicode11/lib/addon-unicode11.js"), js),
    ];
    let csp = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
    for (path, file, kind) in &listed {
        let want = std::fs::read(file).unwrap();
        // Trang không cần token (token nằm ở #fragment, trang tự gửi kèm khi gọi API).
        let r = get(port, path, None).await;
        assert_eq!(r.status, 200, "{path}");
        assert_eq!(r.body, want, "{path}");
        assert_eq!(r.header("content-type"), *kind, "{path}");
        assert_eq!(r.header("content-length"), want.len().to_string(), "{path}");
        assert_eq!(r.header("content-encoding"), "", "{path}: no gzip unless asked");
        assert_headers(&r, path);
        assert_eq!(r.header("content-security-policy"), if *path == "/" { csp } else { "" }, "{path}");
    }
    // Chuỗi truy vấn không đổi tệp được chọn.
    assert_eq!(get(port, "/remote.js?v=2&file=secret.txt", None).await.body, std::fs::read(app.join("remote.js")).unwrap());

    // gzip: chỉ khi máy khách nhận và tệp lớn hơn 2048 byte.
    let big = std::fs::read(xterm.join("xterm/lib/xterm.js")).unwrap();
    assert!(big.len() > 2048);
    let r = send(port, request("GET", "/vendor/xterm/lib/xterm.js", None).header("accept-encoding", "gzip, deflate, br").body(Once(None)).unwrap()).await;
    assert_eq!((r.status, r.header("content-encoding"), r.header("vary")), (200, "gzip", "accept-encoding"));
    assert_eq!(r.header("content-length"), r.body.len().to_string());
    assert!(r.body.len() < big.len());
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(&r.body[..]).read_to_end(&mut plain).unwrap();
    assert_eq!(plain, big);
    let r = send(port, request("GET", "/remote.js", None).header("accept-encoding", "gzip").body(Once(None)).unwrap()).await;
    assert_eq!(r.header("content-encoding"), "", "small files are sent as they are");

    // HEAD: cùng header, không có thân.
    let r = send(port, request("HEAD", "/", None).body(Once(None)).unwrap()).await;
    assert_eq!((r.status, r.body.len(), r.header("content-security-policy")), (200, 0, csp));

    // Ngoài danh sách: 404, kể cả tệp có thật nằm ngay cạnh, kể cả khi có token.
    for path in [
        "/secret.txt",
        "/remote.html",
        "/index.html",
        "/app/remote.html",
        "/remote.js/",
        "/Remote.js",
        "/remote.js%00",
        "/vendor/xterm/lib/",
        "/vendor/xterm/lib/xterm.js.map",
        "/vendor/xterm/package.json",
        "/favicon.ico",
        // Leo thư mục: đường dẫn chỉ là khoá tra bảng, không bao giờ ghép vào đường dẫn tệp.
        "/../secret.txt",
        "/../../secret.txt",
        "/%2e%2e/secret.txt",
        "/%2E%2E/%2E%2E/secret.txt",
        "/..%2fsecret.txt",
        "/..%5csecret.txt",
        "/vendor/../secret.txt",
        "/vendor/xterm/lib/../../../../secret.txt",
        "/vendor/xterm/lib/..%2f..%2f..%2f..%2fsecret.txt",
        "/remote.js/../secret.txt",
        "/./secret.txt",
        "/.//../app/secret.txt",
        "/../site/secret.txt",
        "/etc/passwd",
        "/../../../../../../../../etc/passwd",
        "/%2e%2e/%2e%2e/%2e%2e/%2e%2e/%2e%2e/%2e%2e/etc/passwd",
    ] {
        for t in [None, Some(token.as_str())] {
            let r = get(port, path, t).await;
            assert_eq!((r.status, r.text()), (404, r#"{"error":"Not found"}"#.to_string()), "{path}");
            assert_headers(&r, path);
        }
    }
    // "//secret.txt": theo `new URL` thì secret.txt là tên máy, đường dẫn còn lại "/" → trang chính, như bản gốc.
    let r = get(port, "//secret.txt", None).await;
    assert_eq!((r.status, r.body), (200, std::fs::read(app.join("remote.html")).unwrap()));
    // Dạng mà máy khách tử tế không gửi: dù trả lời thế nào cũng không được lộ tệp.
    for head in [
        "GET /..\\secret.txt HTTP/1.1",
        "GET \\..\\secret.txt HTTP/1.1",
        "GET http://evil.example/secret.txt HTTP/1.1",
        "GET http://evil.example/../secret.txt HTTP/1.1",
        "GET //evil.example/secret.txt HTTP/1.1",
        "GET /vendor/xterm/lib/..\\..\\..\\..\\secret.txt HTTP/1.1",
        "GET secret.txt HTTP/1.1",
        "GET /secret.txt\t HTTP/1.1",
    ] {
        let res = raw(port, head).await;
        assert!(!res.contains("KHONG-DUOC-LO"), "{head} leaked a file: {res}");
        assert!(!res.starts_with("HTTP/1.1 200"), "{head}: {res}");
    }
    // Đường dẫn chuẩn hoá về /api/ vẫn phải có token.
    let res = raw(port, "GET //evil.example/api/agents HTTP/1.1").await;
    assert!(res.starts_with("HTTP/1.1 401"), "{res}");
    let res = raw(port, "GET /vendor/../api/agents HTTP/1.1").await;
    assert!(res.starts_with("HTTP/1.1 401"), "{res}");

    // Chỉ GET / HEAD cho tệp; không có phương thức nào khác, không CORS.
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        for path in ["/", "/remote.js", "/api/info"] {
            if method == "POST" && path == "/api/info" {
                continue;
            }
            let r = send(
                port,
                request(method, path, Some(&token)).header("origin", "http://evil.example").header("access-control-request-method", "POST").body(Once(None)).unwrap(),
            )
            .await;
            assert_eq!((r.status, r.body.len()), (405, 0), "{method} {path}");
            assert_headers(&r, "405");
        }
    }
    let r = send(port, request("GET", "/api/info", Some(&token)).header("origin", "http://evil.example").body(Once(None)).unwrap()).await;
    assert_headers(&r, "cross-origin GET");
    remote.shutdown().await;
}

// ── Đổi token / tắt ──
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rotate_invalidates_the_old_token_at_once() {
    let (remote, host, port, token) = boot().await;
    assert_eq!(get(port, "/api/agents", Some(&token)).await.status, 200);
    let mut term = Term::open(port, "n1", &token).await;
    assert_eq!(term.line().await.unwrap()["t"], "init");
    assert_eq!(remote.state().await["clients"].as_array().unwrap().len(), 1);

    let st = remote.rotate().await.unwrap();
    let fresh = host.store.lock().unwrap()["token"].as_str().unwrap().to_string();
    assert_ne!(fresh, token);
    assert_eq!(fresh.len(), 32);
    assert_eq!(host.store.lock().unwrap()["port"], port, "the saved port is kept");
    assert_eq!((st["on"].as_bool(), st["port"].as_u64()), (Some(true), Some(u64::from(port))));
    assert_eq!(st["clients"], json!([]), "paired devices are forgotten");
    if let Some(url) = st["url"].as_str().filter(|u| !u.is_empty()) {
        assert!(url.ends_with(&format!("/#t={fresh}")) && !url.contains(&token), "{url}");
        assert_eq!(String::from_utf8(unbase64(st["qr"].as_str().unwrap().strip_prefix("data:image/svg+xml;base64,").unwrap())).unwrap(), qr_svg(url, 4));
    }

    // Luồng đang mở bị cắt ngay; sự kiện sau đó không tới máy cũ.
    until("the old stream is dropped", || !remote.has_taps()).await;
    remote.push("n1", TermEvent::Data { data: "secret output".into(), end: Some(99) });
    assert_eq!(term.line().await, None);

    for path in ["/api/info", "/api/agents", "/api/chat?nodeId=n1", "/api/term?nodeId=n1"] {
        let r = get(port, path, Some(&token)).await;
        assert_eq!((r.status, r.json()), (401, json!({ "error": "Unauthorized" })), "{path} with the old token");
    }
    let r = post(port, "/api/input", Some(&token), json!({ "nodeId": "n1", "data": "x" }).to_string()).await;
    assert_eq!(r.status, 401);
    assert!(host.written.lock().unwrap().is_empty());

    assert_eq!(get(port, "/api/agents", Some(&fresh)).await.status, 200);
    let mut term = Term::open(port, "n1", &fresh).await;
    assert_eq!(term.line().await.unwrap()["t"], "init");

    // Đổi token khi đang tắt cũng được (liên kết cũ chết kể cả cho lần bật sau).
    remote.set(json!({ "on": false })).await.unwrap();
    assert_eq!(term.line().await, None, "turning it off cuts open streams");
    let st = remote.rotate().await.unwrap();
    assert_eq!((st["on"].as_bool(), st["url"].as_str()), (Some(false), Some("")));
    let third = host.store.lock().unwrap()["token"].as_str().unwrap().to_string();
    assert!(third != fresh && third != token);
    let st = remote.set(json!({ "on": true })).await.unwrap();
    let port = st["port"].as_u64().unwrap() as u16;
    assert_eq!(get(port, "/api/info", Some(&fresh)).await.status, 401);
    assert_eq!(get(port, "/api/info", Some(&third)).await.status, 200);
    remote.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_closes_idle_connections_too() {
    let (remote, _host, port, token) = boot().await;
    // Một kết nối keep-alive đang rảnh và một kết nối chưa gửi gì.
    let mut idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut kept = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    kept.write_all(format!("GET /api/info HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {token}\r\n\r\n").as_bytes()).await.unwrap();
    let mut buf = [0u8; 4096];
    let n = kept.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200"));

    remote.shutdown().await;
    for sock in [&mut idle, &mut kept] {
        let r = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await.expect("the connection is closed");
        assert!(matches!(r, Ok(0) | Err(_)), "{r:?}");
    }
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}
