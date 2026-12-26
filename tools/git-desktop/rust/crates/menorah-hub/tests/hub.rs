// Test tích hợp: hub chạy với thư mục tạm, kho khóa trong bộ nhớ và một upstream giả trên 127.0.0.1.
// Không đụng ~/.claude thật, Keychain thật hay userData thật, và không gọi máy nào ngoài 127.0.0.1:
// mọi hub ở đây đều có `claude_dir` tạm, và hub nào có gửi lượt thì settings.json tạm trỏ ANTHROPIC_BASE_URL về upstream giả.

use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::HeaderMap;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use menorah_hub::{provider_secret_name, Hub, MemoryStore, Options, SecretStore};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Notify};

// ─── Upstream giả ──────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    target: String,
    headers: HeaderMap,
    body: Bytes,
}

impl Seen {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    fn header(&self, name: &str) -> String {
        self.headers.get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).unwrap_or_default()
    }
    fn is(&self, method: &str, path: &str) -> bool {
        self.method == method && self.target.split('?').next() == Some(path)
    }
}

enum Step {
    Chunk(&'static str),
    /// Chờ test cho đi tiếp: chứng minh phần trước đã tới Claude Code khi upstream chưa trả xong.
    Gate(Arc<Notify>),
}

enum ReplyBody {
    Full(String),
    Stream(Vec<Step>),
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: ReplyBody,
}

impl Reply {
    fn json(status: u16, body: Value) -> Reply {
        Reply { status, headers: vec![("content-type", "application/json".to_string())], body: ReplyBody::Full(body.to_string()) }
    }
    fn sse(steps: Vec<Step>) -> Reply {
        Reply { status: 200, headers: vec![("content-type", "text/event-stream; charset=utf-8".to_string())], body: ReplyBody::Stream(steps) }
    }
    fn with(mut self, name: &'static str, value: &str) -> Reply {
        self.headers.push((name, value.to_string()));
        self
    }
}

enum FakeBody {
    Full(Option<Bytes>),
    Stream(mpsc::Receiver<Bytes>),
}

impl Body for FakeBody {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.get_mut() {
            FakeBody::Full(b) => Poll::Ready(b.take().map(|b| Ok(Frame::data(b)))),
            FakeBody::Stream(rx) => rx.poll_recv(cx).map(|o| o.map(|b| Ok(Frame::data(b)))),
        }
    }
    fn size_hint(&self) -> SizeHint {
        match self {
            FakeBody::Full(b) => SizeHint::with_exact(b.as_ref().map_or(0, |b| b.len() as u64)),
            FakeBody::Stream(_) => SizeHint::default(),
        }
    }
}

fn respond(reply: Reply) -> Response<FakeBody> {
    let body = match reply.body {
        ReplyBody::Full(text) => FakeBody::Full(Some(Bytes::from(text))),
        ReplyBody::Stream(steps) => {
            let (tx, rx) = mpsc::channel(4);
            tokio::spawn(async move {
                for step in steps {
                    match step {
                        Step::Chunk(c) => {
                            if tx.send(Bytes::from_static(c.as_bytes())).await.is_err() {
                                return;
                            }
                        }
                        Step::Gate(gate) => gate.notified().await,
                    }
                }
            });
            FakeBody::Stream(rx)
        }
    };
    let mut builder = Response::builder().status(reply.status);
    for (k, v) in reply.headers {
        builder = builder.header(k, v);
    }
    builder.body(body).unwrap()
}

struct Fake {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Fake {
    async fn start(handler: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let handler = Arc::new(handler);
        let all = seen.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (all, handler) = (all.clone(), handler.clone());
                tokio::spawn(async move {
                    let service = service_fn(move |req: Request<Incoming>| {
                        let (all, handler) = (all.clone(), handler.clone());
                        async move {
                            let (parts, body) = req.into_parts();
                            let body = body.collect().await.map(|c| c.to_bytes()).unwrap_or_default();
                            let seen = Seen { method: parts.method.to_string(), target: parts.uri.to_string(), headers: parts.headers, body };
                            let reply = handler(&seen);
                            all.lock().unwrap().push(seen);
                            Ok::<_, Infallible>(respond(reply))
                        }
                    });
                    let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
                });
            }
        });
        Fake { addr, seen, task }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn hits(&self, method: &str, path: &str) -> Vec<Seen> {
        self.seen.lock().unwrap().iter().filter(|s| s.is(method, path)).cloned().collect()
    }

    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Câu trả lời thường của /v1/messages (không stream).
fn message(model: &str, input: i64, output: i64) -> Reply {
    Reply::json(200, json!({ "id": "msg_1", "type": "message", "model": model, "content": [{ "type": "text", "text": "ok" }], "usage": { "input_tokens": input, "output_tokens": output } }))
}

// ─── Hub trong thư mục tạm ─────────────────────────────────────────────────

struct Env {
    tmp: tempfile::TempDir,
    dir: PathBuf,
    claude_dir: PathBuf,
    secrets: Arc<MemoryStore>,
    logs: Arc<Mutex<Vec<String>>>,
}

impl Env {
    /// `upstream`: ghi vào settings.json tạm đúng chỗ Claude Code đặt gốc API (env.ANTHROPIC_BASE_URL).
    fn new(upstream: Option<&str>) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("userData").join("ai-hub");
        let claude_dir = tmp.path().join("claude");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(tmp.path().join("work").join("one")).unwrap();
        if let Some(u) = upstream {
            fs::write(claude_dir.join("settings.json"), format!("{{\n  \"env\": {{ \"ANTHROPIC_BASE_URL\": \"{u}\" }}\n}}\n")).unwrap();
        }
        Env { tmp, dir, claude_dir, secrets: Arc::new(MemoryStore::new()), logs: Arc::default() }
    }

    fn work(&self) -> PathBuf {
        self.tmp.path().join("work").join("one")
    }

    fn settings(&self) -> PathBuf {
        self.claude_dir.join("settings.json")
    }

    fn backup(&self) -> PathBuf {
        self.claude_dir.join("settings.json.git-menorah-backup")
    }

    async fn hub(&self) -> Hub {
        let cwd = self.work().to_string_lossy().into_owned();
        let logs = self.logs.clone();
        Hub::start(Options {
            dir: self.dir.clone(),
            secrets: self.secrets.clone(),
            projects: Arc::new(move || vec![json!({ "id": "p1", "name": "One", "cwd": cwd, "repos": ["not for the hub"] }), json!({ "id": "p2", "name": "Two", "cwd": "" })]),
            log: Arc::new(move |m| logs.lock().unwrap().push(m.to_string())),
            claude_dir: Some(self.claude_dir.clone()),
        })
        .await
        .unwrap()
    }

    fn config_text(&self) -> String {
        fs::read_to_string(self.dir.join("config.json")).unwrap()
    }

    fn config(&self) -> Value {
        serde_json::from_str(&self.config_text()).unwrap()
    }

    /// Các dòng bảng turns, đọc thẳng từ usage.db.
    fn turns(&self) -> Vec<Value> {
        let conn = rusqlite::Connection::open_with_flags(self.dir.join("usage.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut st = conn.prepare("SELECT session, project, router, task, agent_type, model, provider, judged, outcome, status, input, output, cache_read, cache_write, cost FROM turns ORDER BY id").unwrap();
        let rows = st
            .query_map([], |r| {
                Ok(json!({
                    "session": r.get::<_, Option<String>>(0)?, "project": r.get::<_, Option<String>>(1)?, "router": r.get::<_, Option<String>>(2)?,
                    "task": r.get::<_, Option<String>>(3)?, "agent_type": r.get::<_, Option<String>>(4)?, "model": r.get::<_, Option<String>>(5)?,
                    "provider": r.get::<_, Option<String>>(6)?, "judged": r.get::<_, Option<String>>(7)?, "outcome": r.get::<_, Option<String>>(8)?,
                    "status": r.get::<_, i64>(9)?, "input": r.get::<_, i64>(10)?, "output": r.get::<_, i64>(11)?,
                    "cache_read": r.get::<_, i64>(12)?, "cache_write": r.get::<_, i64>(13)?, "cost": r.get::<_, f64>(14)?,
                }))
            })
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// Lượt được ghi sau khi câu trả lời đã về hết: chờ tới khi đủ `n` dòng.
    async fn wait_turns(&self, n: usize) -> Vec<Value> {
        for _ in 0..250 {
            let rows = self.turns();
            if rows.len() >= n {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("expected {n} turn rows, found {:?}", self.turns());
    }
}

async fn call(hub: &Hub, channel: &str, args: Value) -> Value {
    hub.handle(channel, args.as_array().cloned().unwrap()).await.unwrap_or_else(|e| panic!("{channel} failed: {e}"))
}

async fn call_err(hub: &Hub, channel: &str, args: Value) -> String {
    hub.handle(channel, args.as_array().cloned().unwrap()).await.expect_err(channel)
}

/// Gốc proxy của project, đọc từ tệp settings mà app đưa cho Claude Code.
fn project_base(hub: &Hub, project: &str) -> String {
    let file = hub.claude_settings(project).expect("the proxy is running");
    let json: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    json["env"]["ANTHROPIC_BASE_URL"].as_str().unwrap().to_string()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn main_turn() -> Value {
    json!({ "model": "claude-sonnet-5-5", "max_tokens": 1024, "stream": true, "system": "You are Claude Code.", "messages": [{ "role": "user", "content": "hello" }] })
}

fn subagent_turn(prompt: &str) -> Value {
    json!({
        "model": "claude-sonnet-5-5", "max_tokens": 1024, "system": "You are an agent for Claude Code.",
        "messages": [{ "role": "user", "content": prompt }],
        "tools": [{ "name": "Bash", "description": "run", "input_schema": { "type": "object" } }]
    })
}

async fn post_turn(base: &str, body: &Value, headers: &[(&str, &str)]) -> reqwest::Response {
    let mut rb = client().post(format!("{base}/v1/messages?beta=true")).header("content-type", "application/json").header("x-api-key", "sk-ant-test").header("anthropic-version", "2023-06-01");
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    rb.body(body.to_string()).send().await.unwrap()
}

const SSE_HEAD: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-5-5\",\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":5,\"cache_creation_input_tokens\":2,\"output_tokens\":1}}}\n\n";
const SSE_TAIL: &str = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

// ─── Proxy ─────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn wrong_token_and_tokenless_paths_are_rejected() {
    let fake = Fake::start(|_| message("claude-sonnet-5-5", 1, 1)).await;
    let env = Env::new(Some(&fake.url()));
    let hub = env.hub().await;
    // Router tắt, chưa cài gì: proxy chưa chạy.
    assert_eq!(hub.claude_settings("p1"), None);
    let state = call(&hub, "hub-state", json!([])).await;
    assert_eq!(state["proxy"], json!({ "running": false, "port": 0, "error": null }));

    let state = call(&hub, "hub-router-save", json!([{ "enabled": true }])).await;
    assert_eq!(state["proxy"]["running"], true);
    let base = project_base(&hub, "p1");
    let port = state["proxy"]["port"].as_u64().unwrap();
    let token = base.split("/t/").nth(1).unwrap().split('/').next().unwrap().to_string();
    assert!(token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert_eq!(base, format!("http://127.0.0.1:{port}/t/{token}/p/p1"));

    let mut wrong = token.clone().into_bytes();
    wrong[31] = if wrong[31] == b'0' { b'1' } else { b'0' };
    let wrong = String::from_utf8(wrong).unwrap();
    let c = client();
    for path in [
        format!("/t/{wrong}/p/p1/v1/messages"),
        format!("/t/{wrong}/g/v1/messages"),
        format!("/t/{wrong}/hook/subagent-start"),
        format!("/t/{token}"),
        format!("/t/{token}x/v1/messages"),
        "/v1/messages".to_string(),
        "/".to_string(),
    ] {
        let r = c.post(format!("http://127.0.0.1:{port}{path}")).body(main_turn().to_string()).send().await.unwrap();
        assert_eq!(r.status(), 403, "{path}");
        assert_eq!(r.bytes().await.unwrap().len(), 0);
    }
    assert_eq!(fake.count(), 0, "a rejected request must not reach the upstream");
    assert!(env.turns().is_empty());

    // Đúng token thì qua.
    let r = post_turn(&base, &main_turn(), &[]).await;
    assert_eq!(r.status(), 200);
    assert_eq!(fake.count(), 1);
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn project_settings_file_points_at_the_proxy_and_is_private() {
    let env = Env::new(None);
    let hub = env.hub().await;
    call(&hub, "hub-router-save", json!([{ "enabled": true }])).await;
    let file = hub.claude_settings("p1").unwrap();
    assert_eq!(file, env.dir.join("claude-settings-p1.json"));
    let text = fs::read_to_string(&file).unwrap();
    let cfg = env.config();
    let (port, token) = (cfg["proxy"]["port"].as_u64().unwrap(), cfg["proxy"]["token"].as_str().unwrap());
    // JSON.stringify(…, null, 1) của bản Node, không xuống dòng cuối.
    assert_eq!(text, format!("{{\n \"env\": {{\n  \"ANTHROPIC_BASE_URL\": \"http://127.0.0.1:{port}/t/{token}/p/p1\"\n }}\n}}"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        // Tệp có sẵn với quyền rộng hơn: siết lại.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(hub.claude_settings("p1").unwrap(), file);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(env.dir.join("config.json")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // Project chưa biết vẫn nhận tệp (đi thẳng, có ghi); id lạ và 'outside' thì không.
    assert!(hub.claude_settings("anything_else-1").is_some());
    for bad in ["outside", "", "a/b", "../x", "a b", &"x".repeat(65)] {
        assert_eq!(hub.claude_settings(bad), None, "{bad:?}");
    }
    hub.shutdown().await;
    assert_eq!(hub.claude_settings("p1"), None, "no settings file once the proxy is stopped");
}

#[tokio::test(flavor = "multi_thread")]
async fn sse_is_passed_through_as_it_arrives_and_the_turn_is_recorded() {
    let gate = Arc::new(Notify::new());
    let open = gate.clone();
    let fake = Fake::start(move |_| {
        Reply::sse(vec![Step::Chunk(SSE_HEAD), Step::Gate(open.clone()), Step::Chunk(SSE_TAIL)])
            .with("request-id", "req_123")
            .with("anthropic-ratelimit-unified-status", "allowed")
            .with("anthropic-ratelimit-unified-5h-utilization", "0.25")
            .with("anthropic-ratelimit-unified-5h-reset", "1767200000")
            .with("anthropic-ratelimit-unified-7d-utilization", "40")
            .with("anthropic-ratelimit-unified-representative-claim", "five_hour")
    })
    .await;
    let env = Env::new(Some(&fake.url()));
    let hub = env.hub().await;
    call(&hub, "hub-router-save", json!([{ "enabled": true }])).await;
    let base = project_base(&hub, "p1");

    let body = main_turn();
    let mut r = post_turn(&base, &body, &[("x-claude-code-session-id", "sess-1"), ("accept-encoding", "gzip"), ("x-stainless-lang", "js")]).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "text/event-stream; charset=utf-8");
    assert_eq!(r.headers()["request-id"], "req_123");

    // Sự kiện đầu phải tới trong khi upstream còn đang giữ phần sau.
    let first = tokio::time::timeout(Duration::from_secs(10), r.chunk()).await.expect("the first SSE event was buffered instead of passed through").unwrap().unwrap();
    assert_eq!(first, SSE_HEAD.as_bytes());
    assert!(env.turns().is_empty(), "the turn is recorded when the response ends");
    gate.notify_one();
    let mut rest = Vec::new();
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(10), r.chunk()).await.unwrap().unwrap() {
        rest.extend_from_slice(&chunk);
    }
    assert_eq!(String::from_utf8(rest).unwrap(), SSE_TAIL);

    // Upstream nhận đúng request của Claude Code.
    let hits = fake.hits("POST", "/v1/messages");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].target, "/v1/messages?beta=true");
    assert_eq!(hits[0].body, body.to_string().as_bytes());
    assert_eq!(hits[0].header("x-api-key"), "sk-ant-test");
    assert_eq!(hits[0].header("anthropic-version"), "2023-06-01");
    assert_eq!(hits[0].header("x-stainless-lang"), "js");
    assert_eq!(hits[0].header("x-claude-code-session-id"), "sess-1");
    assert_eq!(hits[0].header("host"), fake.addr.to_string());
    assert_eq!(hits[0].header("accept-encoding"), "", "the proxy reads the stream, so it must not ask for a compressed one");
    assert_eq!(hits[0].header("content-length"), body.to_string().len().to_string());

    let rows = env.wait_turns(1).await;
    assert_eq!(
        rows[0],
        json!({
            "session": "sess-1", "project": "p1", "router": "tasks", "task": "main", "agent_type": null, "model": "claude-sonnet-5-5",
            "provider": "anthropic", "judged": null, "outcome": null, "status": 200, "input": 10, "output": 7, "cache_read": 5, "cache_write": 2,
            "cost": rows[0]["cost"],
        })
    );
    let cost = (10.0 * 2.0 + 7.0 * 10.0 + 5.0 * 0.2 + 2.0 * 2.0 * 1.25) / 1e6;
    assert!((rows[0]["cost"].as_f64().unwrap() - cost).abs() < 1e-12);

    let usage = call(&hub, "hub-usage", json!(["sess-1"])).await;
    assert_eq!(usage["proxy"], true);
    assert_eq!(usage["session"]["n"], 1);
    assert_eq!(usage["session"]["tokens"], 24);
    assert_eq!(usage["today"]["n"], 1);
    assert_eq!(usage["limits"]["status"], "allowed");
    assert_eq!(usage["limits"]["claim"], "five_hour");
    assert_eq!(usage["limits"]["h5"], json!({ "util": 0.25, "reset": 1767200000, "status": "" }));
    assert_eq!(usage["limits"]["d7"]["util"], 0.4);
    assert_eq!(call(&hub, "hub-usage", json!([])).await["session"], Value::Null);

    let report = call(&hub, "hub-report", json!([1, "p1"])).await;
    assert_eq!(report["total"]["n"], 1);
    assert_eq!(report["total"]["input"], 10);
    assert_eq!(report["total"]["cacheRead"], 5);
    assert_eq!(report["flows"][0]["task"], "main");
    assert_eq!(report["flows"][0]["tokens"], 24);
    assert_eq!(report["projects"], json!([{ "project": "p1", "n": 1 }]));
    assert_eq!(call(&hub, "hub-report", json!([1, "p2"])).await["total"]["n"], 0);

    assert_eq!(call(&hub, "hub-report-clear", json!([])).await, true);
    assert_eq!(call(&hub, "hub-report", json!([0])).await["total"]["n"], 0);
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn other_paths_go_through_untouched_and_a_dead_upstream_is_a_502() {
    let fake = Fake::start(|seen| {
        if seen.is("GET", "/gw/v1/models") {
            Reply::json(200, json!({ "data": [{ "id": "claude-sonnet-5-5" }] })).with("x-upstream", "yes")
        } else if seen.is("POST", "/gw/v1/messages/count_tokens") {
            Reply::json(200, json!({ "input_tokens": 9 }))
        } else {
            Reply::json(404, json!({ "type": "error", "error": { "type": "not_found_error", "message": "nope" } }))
        }
    })
    .await;
    // Gốc là một gateway có tiền tố đường dẫn.
    let env = Env::new(Some(&format!("{}/gw/", fake.url())));
    let hub = env.hub().await;
    let state = call(&hub, "hub-router-save", json!([{ "enabled": true }])).await;
    assert_eq!(state["upstream"], format!("{}/gw/", fake.url()));
    let base = project_base(&hub, "p1");
    let c = client();

    let r = c.get(format!("{base}/v1/models?limit=5")).header("authorization", "Bearer oauth").send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-upstream"], "yes");
    assert_eq!(r.json::<Value>().await.unwrap(), json!({ "data": [{ "id": "claude-sonnet-5-5" }] }));
    let hit = &fake.hits("GET", "/gw/v1/models")[0];
    assert_eq!(hit.target, "/gw/v1/models?limit=5");
    assert_eq!(hit.header("authorization"), "Bearer oauth");

    // Thân của đường khác /v1/messages được chuyển theo luồng, không đọc, không ghi lượt.
    let r = c.post(format!("{base}/v1/messages/count_tokens")).body("{\"messages\":[]}").send().await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap(), json!({ "input_tokens": 9 }));
    assert_eq!(fake.hits("POST", "/gw/v1/messages/count_tokens")[0].body, "{\"messages\":[]}".as_bytes());

    // Mã lỗi của upstream về nguyên vẹn, lượt vẫn được ghi.
    let r = post_turn(&base.replace("/p/p1", "/g"), &main_turn(), &[]).await;
    assert_eq!(r.status(), 404);
    assert_eq!(r.json::<Value>().await.unwrap()["error"]["message"], "nope");
    // Thân không phải JSON: chuyển nguyên, không ghi.
    let r = c.post(format!("{base}/v1/messages")).body("not json").send().await.unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(fake.hits("POST", "/gw/v1/messages").last().unwrap().body, "not json".as_bytes());
    let rows = env.wait_turns(1).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0]["status"].clone(), rows[0]["project"].clone(), rows[0]["router"].clone()), (json!(404), json!("outside"), json!("tasks")));

    // Upstream chết: 502 có lời của router, lượt ghi 502.
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    call(&hub, "hub-router-save", json!([{ "upstream": format!("http://127.0.0.1:{dead}/") }])).await;
    assert_eq!(call(&hub, "hub-state", json!([])).await["upstream"], format!("http://127.0.0.1:{dead}"));
    let r = post_turn(&base, &main_turn(), &[]).await;
    assert_eq!(r.status(), 502);
    assert_eq!(r.headers()["content-type"], "application/json");
    let err = r.json::<Value>().await.unwrap();
    assert_eq!(err["type"], "error");
    assert_eq!(err["error"]["type"], "api_error");
    assert_eq!(err["error"]["message"], "GitMenorah Inference Router: ECONNREFUSED");
    let rows = env.wait_turns(2).await;
    assert_eq!((rows[1]["status"].clone(), rows[1]["model"].clone()), (json!(502), json!("claude-sonnet-5-5")));
    hub.shutdown().await;
}

// ─── Router: chấm, đổi model, gửi lại ──────────────────────────────────────

/// Upstream giả kiêm nhà cung cấp kiểu OpenAI (model chấm) dưới /v1.
async fn routed(reject_haiku: Arc<AtomicBool>) -> Fake {
    Fake::start(move |seen| {
        if seen.is("GET", "/v1/models") {
            Reply::json(200, json!({ "data": [{ "id": "judge-m" }, { "id": "models/other" }, { "name": "third" }, {}] }))
        } else if seen.is("POST", "/v1/chat/completions") {
            let asked = seen.json()["messages"][1]["content"].as_str().unwrap_or("").to_string();
            let answer = if asked.contains("crash") { "{\"task\": \"bug_fixing\"}" } else { "none" };
            Reply::json(200, json!({ "model": "judge-m-001", "choices": [{ "message": { "role": "assistant", "content": answer } }], "usage": { "prompt_tokens": 50, "completion_tokens": 3, "cost": 0.0001 } }))
        } else if seen.is("POST", "/v1/messages") {
            let model = seen.json()["model"].as_str().unwrap_or("").to_string();
            if model == "claude-haiku-4-5" && reject_haiku.load(Ordering::SeqCst) {
                Reply::json(400, json!({ "type": "error", "error": { "type": "invalid_request_error", "message": "model: not available" } }))
            } else {
                message(&model, 3, 4)
            }
        } else {
            Reply::json(404, json!({}))
        }
    })
    .await
}

const AGENT: [(&str, &str); 3] = [("x-claude-code-agent-type", "general-purpose"), ("x-claude-code-agent-id", "agent-1"), ("x-claude-code-session-id", "sess-9")];

#[tokio::test(flavor = "multi_thread")]
async fn a_judged_subagent_turn_runs_the_task_model_and_falls_back_when_rejected() {
    let reject = Arc::new(AtomicBool::new(true));
    let fake = routed(reject.clone()).await;
    let env = Env::new(Some(&fake.url()));
    let hub = env.hub().await;

    // Model chấm ở một máy chủ kiểu OpenAI (upstream giả).
    let saved = call(&hub, "hub-provider-save", json!([{ "id": "compatible", "base": format!("{}/v1/", fake.url()), "key": " sk-judge-secret-9876 ", "model": " judge-m ", "name": "Lab box" }])).await;
    assert_eq!(saved["count"], 3);
    assert_eq!(call_err(&hub, "hub-router-save", json!([{ "judge": { "provider": "ollama" } }])).await, "Add this provider under AI Hub › Providers first");
    let state = call(&hub, "hub-router-save", json!([{ "enabled": true, "judge": { "provider": "compatible", "model": "" }, "tasks": { "bug_fixing": { "claude": "claude-haiku-4-5" } } }])).await;
    assert_eq!(state["router"]["judge"], json!({ "provider": "compatible", "model": "judge-m" }));
    assert_eq!(state["router"]["tasks"]["bug_fixing"]["claude"], "claude-haiku-4-5");
    let base = project_base(&hub, "p1");

    // 1. Task chấm được, model của task bị Anthropic từ chối: gửi lại đúng request gốc.
    let turn = subagent_turn("Fix the crash in parser.rs");
    let r = post_turn(&base, &turn, &AGENT).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap()["model"], "claude-sonnet-5-5");
    let judge = fake.hits("POST", "/v1/chat/completions");
    assert_eq!(judge.len(), 1);
    assert_eq!(judge[0].header("authorization"), "Bearer sk-judge-secret-9876");
    assert_eq!(judge[0].header("x-api-key"), "", "Claude Code's credentials do not go to the judge provider");
    let asked = judge[0].json();
    assert_eq!(asked["model"], "judge-m");
    assert_eq!(asked["messages"][1]["content"], "Agent type: general-purpose\n\nTask given to the sub-agent:\nFix the crash in parser.rs");
    let sent = fake.hits("POST", "/v1/messages");
    assert_eq!(sent.len(), 2);
    let mut rewritten = turn.clone();
    rewritten["model"] = json!("claude-haiku-4-5");
    assert_eq!(sent[0].json(), rewritten);
    assert_eq!(sent[0].body, rewritten.to_string().as_bytes(), "only the model changes, key order stays");
    assert_eq!(sent[1].body, turn.to_string().as_bytes());
    assert_eq!(sent[1].header("x-api-key"), "sk-ant-test");

    let rows = env.wait_turns(2).await;
    assert_eq!(
        rows[0],
        json!({
            "session": "sess-9", "project": "p1", "router": "se", "task": "judge", "agent_type": "general-purpose", "model": "judge-m-001", "provider": "compatible",
            "judged": "bug_fixing", "outcome": "routed", "status": 200, "input": 50, "output": 3, "cache_read": 0, "cache_write": 0, "cost": 0.0001,
        })
    );
    assert_eq!(rows[1]["task"], "bug_fixing");
    assert_eq!(rows[1]["outcome"], "claude_fallback");
    assert_eq!(rows[1]["model"], "claude-sonnet-5-5");
    assert_eq!((rows[1]["input"].clone(), rows[1]["output"].clone(), rows[1]["status"].clone()), (json!(3), json!(4), json!(200)));

    // 2. Cùng đề bài: không chấm lại; lần này model của task được nhận.
    reject.store(false, Ordering::SeqCst);
    let r = post_turn(&base, &turn, &AGENT).await;
    assert_eq!(r.json::<Value>().await.unwrap()["model"], "claude-haiku-4-5");
    assert_eq!(fake.hits("POST", "/v1/chat/completions").len(), 1, "the verdict comes from the cache");
    assert_eq!(fake.hits("POST", "/v1/messages").len(), 3);
    let rows = env.wait_turns(3).await;
    assert_eq!((rows[2]["task"].clone(), rows[2]["outcome"].clone(), rows[2]["model"].clone()), (json!("bug_fixing"), json!("claude_model"), json!("claude-haiku-4-5")));

    // 3. Model chấm không chọn task nào: giữ model Claude Code chọn, thân đi nguyên vẹn.
    let other = subagent_turn("Tidy things up a bit");
    post_turn(&base, &other, &AGENT).await;
    assert_eq!(fake.hits("POST", "/v1/messages").last().unwrap().body, other.to_string().as_bytes());
    let rows = env.wait_turns(5).await;
    assert_eq!((rows[3]["task"].clone(), rows[3]["outcome"].clone(), rows[3]["judged"].clone()), (json!("judge"), json!("no_match"), json!("")));
    assert_eq!((rows[4]["task"].clone(), rows[4]["outcome"].clone()), (json!("unmatched"), json!("no_match")));

    // 4. Lượt main loop không chấm (main = off); project "không router" đi thẳng.
    post_turn(&base, &main_turn(), &[]).await;
    call(&hub, "hub-router-save", json!([{ "projects": { "p1": "none" } }])).await;
    post_turn(&base, &turn, &AGENT).await;
    assert_eq!(fake.hits("POST", "/v1/messages").last().unwrap().body, turn.to_string().as_bytes());
    let rows = env.wait_turns(7).await;
    assert_eq!((rows[5]["router"].clone(), rows[5]["task"].clone()), (json!("tasks"), json!("main")));
    assert_eq!((rows[6]["router"].clone(), rows[6]["task"].clone(), rows[6]["agent_type"].clone()), (json!("direct"), json!("subagent"), json!("general-purpose")));
    assert_eq!(fake.hits("POST", "/v1/chat/completions").len(), 2);

    // Chấm thử từ trang AI Hub: hỏi đúng model chấm, không qua bộ nhớ đệm.
    let tried = call(&hub, "hub-judge-test", json!(["  The app has a crash on start  ", "se"])).await;
    assert_eq!(tried, json!({ "task": "bug_fixing", "outcome": "routed" }));
    assert_eq!(call_err(&hub, "hub-judge-test", json!(["   "])).await, "Enter a sample task to judge");
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn named_sub_agents_and_advise_mode_rewrite_the_turn() {
    let fake = routed(Arc::new(AtomicBool::new(false))).await;
    let env = Env::new(Some(&fake.url()));
    let hub = env.hub().await;
    call(&hub, "hub-router-save", json!([{ "enabled": true, "projects": { "p1": "none" }, "agents": { "p1": [{ "name": "Reviewer", "claude": "claude-haiku-4-5" }] } }])).await;
    let base = project_base(&hub, "p1");

    // Project không router: subagent trùng tên (không phân biệt hoa thường) chạy model theo tên, không chấm.
    let turn = subagent_turn("Review the diff");
    let r = post_turn(&base, &turn, &[("x-claude-code-agent-type", "reviewer"), ("x-claude-code-agent-id", "a2")]).await;
    assert_eq!(r.json::<Value>().await.unwrap()["model"], "claude-haiku-4-5");
    let rows = env.wait_turns(1).await;
    assert_eq!((rows[0]["router"].clone(), rows[0]["task"].clone(), rows[0]["outcome"].clone(), rows[0]["agent_type"].clone()), (json!("agents"), json!("Reviewer"), json!("claude_model"), json!("reviewer")));
    assert_eq!(fake.hits("POST", "/v1/chat/completions").len(), 0);

    // Chế độ advise: lượt main loop có công cụ mở subagent chạy model advisor với khối chỉ dẫn ở cuối system.
    call(&hub, "hub-router-save", json!([{ "projects": { "p1": "se" }, "main": "advise", "advisor": "claude-opus-5-5" }])).await;
    let mut main = main_turn();
    main["tools"] = json!([{ "name": "Agent", "input_schema": { "type": "object" } }]);
    post_turn(&base, &main, &[]).await;
    let sent = fake.hits("POST", "/v1/messages").last().unwrap().json();
    assert_eq!(sent["model"], "claude-opus-5-5");
    let system = sent["system"].as_str().unwrap();
    assert!(system.starts_with("You are Claude Code.\n\n") && system.len() > 200 && system.contains("Agent"));
    assert_eq!(sent["messages"], main["messages"]);
    let rows = env.wait_turns(2).await;
    assert_eq!((rows[1]["router"].clone(), rows[1]["task"].clone(), rows[1]["outcome"].clone()), (json!("se"), json!("advisor"), json!("advise")));

    // Phiên không có công cụ mở subagent: đi thẳng như thường.
    post_turn(&base, &main_turn(), &[]).await;
    assert_eq!(fake.hits("POST", "/v1/messages").last().unwrap().body, main_turn().to_string().as_bytes());
    hub.shutdown().await;
}

// ─── Nhà cung cấp và khóa ──────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn provider_keys_live_in_the_secret_store_and_never_reach_the_renderer() {
    let fake = routed(Arc::new(AtomicBool::new(false))).await;
    let env = Env::new(Some(&fake.url()));
    let hub = env.hub().await;
    let key = "sk-judge-secret-9876";
    let name = provider_secret_name("compatible");
    assert_eq!(name, "ai-hub.provider.compatible");

    // Lỗi trước khi gọi mạng.
    assert_eq!(call_err(&hub, "hub-provider-save", json!([{ "id": "nope" }])).await, "Unknown provider");
    assert_eq!(call_err(&hub, "hub-provider-save", json!([])).await, "Unknown provider");
    assert_eq!(call_err(&hub, "hub-provider-save", json!([{ "id": "openai" }])).await, "Enter an API key");
    assert_eq!(call_err(&hub, "hub-provider-save", json!([{ "id": "compatible" }])).await, "Enter the server's base URL");
    assert_eq!(call_err(&hub, "hub-provider-save", json!([{ "id": "compatible", "base": "box:1234" }])).await, "Base URL must start with http:// or https://");
    assert_eq!(call_err(&hub, "hub-provider-test", json!(["compatible"])).await, "This provider is not set up");
    assert_eq!(fake.count(), 0);

    // Máy chủ không trả lời được thì không lưu gì.
    let err = call_err(&hub, "hub-provider-save", json!([{ "id": "compatible", "base": format!("{}/missing", fake.url()), "key": key }])).await;
    assert_eq!(err, "HTTP 404");
    assert_eq!(env.secrets.get(&name), None);
    assert_eq!(call(&hub, "hub-state", json!([])).await["providers"][5]["added"], false);

    let saved = call(&hub, "hub-provider-save", json!([{ "id": "compatible", "base": format!("{}/v1", fake.url()), "key": key, "model": "judge-m" }])).await;
    assert_eq!(saved["count"], 3);
    assert_eq!(fake.hits("GET", "/v1/models").last().unwrap().header("authorization"), format!("Bearer {key}"));
    assert_eq!(env.secrets.get(&name).as_deref(), Some(key));
    let p = &saved["state"]["providers"][5];
    assert_eq!(p["id"], "compatible");
    assert_eq!((p["hasKey"].clone(), p["keyHint"].clone(), p["ready"].clone(), p["added"].clone(), p["keyLegacy"].clone()), (json!(true), json!("…9876"), json!(true), json!(true), json!(false)));
    assert_eq!(p["models"], json!(["judge-m", "other", "third"]));
    assert_eq!((p["base"].clone(), p["model"].clone(), p["server"].clone()), (json!(format!("{}/v1", fake.url())), json!("judge-m"), json!(true)));
    assert_eq!(saved["state"]["encryption"], true);
    // Khóa không có trong bất cứ thứ gì trả về renderer, cũng không nằm trong config.json.
    assert!(!saved.to_string().contains(key));
    assert!(!call(&hub, "hub-state", json!([])).await.to_string().contains("secret"));
    assert!(!env.config_text().contains(key));
    assert_eq!(env.config()["providers"]["compatible"]["keyRef"], name);
    assert!(env.config()["providers"]["compatible"].get("key").is_none());

    // Sửa mà không nhập lại khóa: dùng khóa đang cất.
    let saved = call(&hub, "hub-provider-save", json!([{ "id": "compatible", "name": "Lab box" }])).await;
    assert_eq!(saved["state"]["providers"][5]["name"], "Lab box");
    assert_eq!(fake.hits("GET", "/v1/models").last().unwrap().header("authorization"), format!("Bearer {key}"));
    let tested = call(&hub, "hub-provider-test", json!(["compatible"])).await;
    assert_eq!(tested["count"], 3);

    // Bỏ khóa (máy chủ tự dựng không bắt buộc khóa).
    let saved = call(&hub, "hub-provider-save", json!([{ "id": "compatible", "clearKey": true }])).await;
    assert_eq!(env.secrets.get(&name), None);
    assert_eq!(fake.hits("GET", "/v1/models").last().unwrap().header("authorization"), "");
    let p = &saved["state"]["providers"][5];
    assert_eq!((p["hasKey"].clone(), p["keyHint"].clone(), p["ready"].clone()), (json!(false), json!(""), json!(true)));

    // Bỏ nhà cung cấp: khóa và cấu hình đi hết, model chấm đang trỏ vào nó về mặc định.
    call(&hub, "hub-provider-save", json!([{ "id": "compatible", "key": "short" }])).await;
    assert_eq!(call(&hub, "hub-state", json!([])).await["providers"][5]["keyHint"], "…");
    call(&hub, "hub-router-save", json!([{ "judge": { "provider": "compatible", "model": "judge-m" }, "tasks": { "bug_fixing": { "target": { "provider": "compatible", "model": "judge-m" } } } }])).await;
    let state = call(&hub, "hub-provider-remove", json!(["compatible"])).await;
    assert_eq!(env.secrets.get(&name), None);
    assert_eq!(state["providers"][5]["added"], false);
    assert_eq!(state["router"]["judge"], json!({ "provider": "claude", "model": "claude-haiku-4-5" }));
    assert_eq!(state["router"]["tasks"]["bug_fixing"]["target"], Value::Null);
    assert!(env.config()["providers"].get("compatible").is_none());
    assert_eq!(
        call_err(&hub, "hub-judge-test", json!(["Fix the crash"])).await,
        "The Claude judge uses the Claude Code session's sign-in — trying the judge needs a judge model at a provider."
    );
    assert_eq!(call_err(&hub, "hub-nope", json!([])).await, "No handler registered for 'ws:hub-nope'");
    hub.shutdown().await;
}

struct NoKeychain;
impl SecretStore for NoKeychain {
    fn get(&self, _: &str) -> Option<String> {
        None
    }
    fn set(&self, _: &str, _: &str) -> Result<(), String> {
        Err("locked".to_string())
    }
    fn remove(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn available(&self) -> bool {
        false
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_is_refused_when_the_keychain_is_unavailable() {
    let fake = routed(Arc::new(AtomicBool::new(false))).await;
    let env = Env::new(None);
    let hub = Hub::start(Options { dir: env.dir.clone(), secrets: Arc::new(NoKeychain), projects: Arc::new(Vec::new), log: Arc::new(|_| {}), claude_dir: Some(env.claude_dir.clone()) }).await.unwrap();
    let err = call_err(&hub, "hub-provider-save", json!([{ "id": "compatible", "base": format!("{}/v1", fake.url()), "key": "sk-plain-text-1234" }])).await;
    assert_eq!(err, "The OS keychain is unavailable — refusing to store the key in plain text.");
    assert_eq!(fake.count(), 0);
    let state = call(&hub, "hub-state", json!([])).await;
    assert_eq!(state["encryption"], false);
    assert_eq!(state["providers"][5]["added"], false);
    assert!(!env.dir.join("config.json").exists() || !env.config_text().contains("sk-plain-text-1234"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_stored_by_the_electron_build_is_reported_missing_and_left_in_place() {
    let fake = routed(Arc::new(AtomicBool::new(false))).await;
    let env = Env::new(Some(&fake.url()));
    fs::create_dir_all(&env.dir).unwrap();
    // config.json của bản Electron: khóa là blob safeStorage (base64), bản Rust không giải mã được.
    let node = json!({
        "providers": {
            "openai": { "key": "djEwAAECAwQFBgcICQ==", "hint": "…abcd", "model": "gpt-5", "addedAt": 1700000000000i64, "models": ["gpt-5"], "checkedAt": 1700000000001i64, "lastError": "" },
            "compatible": { "key": "djEwEBESExQVFhcYGQ==", "hint": "…wxyz", "base": format!("{}/v1", fake.url()), "addedAt": 1700000000002i64 }
        },
        "router": { "enabled": false, "judge": { "provider": "openai", "model": "gpt-5" } },
        "proxy": { "port": 0, "token": "0123456789abcdef0123456789abcdef" },
        "install": null, "hook": null
    });
    fs::write(env.dir.join("config.json"), serde_json::to_string_pretty(&node).unwrap()).unwrap();
    let hub = env.hub().await;

    let state = call(&hub, "hub-state", json!([])).await;
    let openai = &state["providers"][1];
    assert_eq!(openai["id"], "openai");
    assert_eq!((openai["added"].clone(), openai["hasKey"].clone(), openai["keyHint"].clone(), openai["ready"].clone(), openai["keyLegacy"].clone()), (json!(true), json!(false), json!(""), json!(false), json!(true)));
    assert_eq!((openai["model"].clone(), openai["models"].clone()), (json!("gpt-5"), json!(["gpt-5"])));
    // Máy chủ tự dựng không bắt buộc khóa: vẫn dùng được, chỉ là gọi không kèm khóa.
    let compatible = &state["providers"][5];
    assert_eq!((compatible["hasKey"].clone(), compatible["ready"].clone(), compatible["keyLegacy"].clone()), (json!(false), json!(true), json!(true)));
    assert!(!state.to_string().contains("djEw"));
    assert_eq!(call_err(&hub, "hub-provider-test", json!(["openai"])).await, "This provider is not set up");
    assert_eq!(call(&hub, "hub-provider-test", json!(["compatible"])).await["count"], 3);
    assert_eq!(fake.hits("GET", "/v1/models")[0].header("authorization"), "");

    // Lưu config vì việc khác: blob vẫn nguyên, token vẫn nguyên.
    call(&hub, "hub-router-save", json!([{ "safety": true }])).await;
    let cfg = env.config();
    assert_eq!(cfg["providers"]["openai"]["key"], "djEwAAECAwQFBgcICQ==");
    assert_eq!(cfg["providers"]["openai"]["hint"], "…abcd");
    assert_eq!(cfg["providers"]["compatible"]["key"], "djEwEBESExQVFhcYGQ==");
    assert_eq!(cfg["proxy"]["token"], "0123456789abcdef0123456789abcdef");
    assert_eq!(cfg["router"]["judge"], json!({ "provider": "openai", "model": "gpt-5" }));

    // Nhập khóa mới: khóa vào kho khóa, blob cũ vẫn nằm đó cho bản Electron.
    call(&hub, "hub-provider-save", json!([{ "id": "compatible", "key": "sk-new-key-0001" }])).await;
    let cfg = env.config();
    assert_eq!(cfg["providers"]["compatible"]["key"], "djEwEBESExQVFhcYGQ==");
    assert_eq!(cfg["providers"]["compatible"]["keyRef"], "ai-hub.provider.compatible");
    assert_eq!(env.secrets.get("ai-hub.provider.compatible").as_deref(), Some("sk-new-key-0001"));
    let p = &call(&hub, "hub-state", json!([])).await["providers"][5];
    // keyLegacy = "còn khóa cũ chưa nhập lại": có khóa mới rồi thì thôi báo.
    assert_eq!((p["hasKey"].clone(), p["keyHint"].clone(), p["keyLegacy"].clone()), (json!(true), json!("…0001"), json!(false)));
    hub.shutdown().await;
}

// ─── ~/.claude/settings.json ───────────────────────────────────────────────

const ORIGINAL: &str = "{\n    \"model\": \"opus\",\n\t\"env\": {\"ANTHROPIC_BASE_URL\": \"UPSTREAM\", \"FOO\": \"1\"},\n    \"permissions\": {\"allow\": [\"Bash(ls:*)\"]}\n}";

#[tokio::test(flavor = "multi_thread")]
async fn install_points_claude_code_at_the_proxy_and_restore_puts_the_exact_file_back() {
    let fake = Fake::start(|_| message("claude-sonnet-5-5", 1, 2)).await;
    let env = Env::new(None);
    let original = ORIGINAL.replace("UPSTREAM", &fake.url());
    fs::write(env.settings(), &original).unwrap();
    let hub = env.hub().await;
    assert_eq!(call_err(&hub, "hub-claude-restore", json!([])).await, "settings.json is not installed");

    let state = call(&hub, "hub-claude-install", json!([])).await;
    let (port, token) = (state["proxy"]["port"].as_u64().unwrap(), env.config()["proxy"]["token"].as_str().unwrap().to_string());
    let url = format!("http://127.0.0.1:{port}/t/{token}/g");
    let written = fs::read_to_string(env.settings()).unwrap();
    assert_eq!(
        written,
        format!("{{\n  \"model\": \"opus\",\n  \"env\": {{\n    \"ANTHROPIC_BASE_URL\": \"{url}\",\n    \"FOO\": \"1\"\n  }},\n  \"permissions\": {{\n    \"allow\": [\n      \"Bash(ls:*)\"\n    ]\n  }}\n}}\n")
    );
    assert_eq!(fs::read_to_string(env.backup()).unwrap(), original, "the backup sits next to the file, byte for byte");
    let cc = &state["claudeConfig"];
    assert_eq!(cc["file"], env.settings().to_string_lossy().as_ref());
    assert_eq!(cc["backup"], env.backup().to_string_lossy().as_ref());
    assert_eq!((cc["installed"].clone(), cc["ours"].clone(), cc["foreign"].clone(), cc["error"].clone()), (json!(true), json!(true), json!(false), Value::Null));
    assert_eq!((cc["original"].clone(), cc["current"].clone()), (json!(fake.url()), json!(url)));
    // Gốc thật giờ lấy từ bản ghi lúc cài (tệp đang trỏ về chính proxy).
    assert_eq!(state["upstream"], fake.url());
    let install = &env.config()["install"];
    assert_eq!((install["existed"].clone(), install["exact"].clone(), install["hadEnv"].clone(), install["original"].clone()), (json!(true), json!(true), json!(true), json!(fake.url())));

    // Claude Code ngoài app đi qua /g và tới đúng upstream.
    let r = post_turn(&url, &main_turn(), &[]).await;
    assert_eq!(r.status(), 200);
    assert_eq!(fake.hits("POST", "/v1/messages").len(), 1);
    assert_eq!(env.wait_turns(1).await[0]["project"], "outside");

    // Cài lần nữa: không ghi đè bản sao lưu bằng tệp đã trỏ về proxy.
    call(&hub, "hub-claude-install", json!([])).await;
    assert_eq!(fs::read_to_string(env.backup()).unwrap(), original);
    assert_eq!(fs::read_to_string(env.settings()).unwrap(), written);

    // Mở lại app: proxy tự chạy lại (đã cài), cùng token.
    hub.shutdown().await;
    let hub = env.hub().await;
    let state = call(&hub, "hub-state", json!([])).await;
    assert_eq!(state["proxy"]["running"], true);
    assert_eq!(env.config()["proxy"]["token"], token.as_str());

    let restored = call(&hub, "hub-claude-restore", json!([])).await;
    assert_eq!(restored["mode"], "exact");
    assert_eq!(fs::read_to_string(env.settings()).unwrap(), original);
    assert!(!env.backup().exists());
    assert_eq!(restored["state"]["claudeConfig"]["installed"], false);
    assert_eq!(env.config()["install"], Value::Null);
    let leftovers: Vec<String> = fs::read_dir(&env.claude_dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(leftovers, vec!["settings.json".to_string()]);
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_after_someone_edited_the_file_only_takes_the_url_back() {
    let env = Env::new(None);
    let original = ORIGINAL.replace("UPSTREAM", "http://127.0.0.1:9/gw");
    fs::write(env.settings(), &original).unwrap();
    let hub = env.hub().await;
    call(&hub, "hub-claude-install", json!([])).await;

    // Người dùng (hoặc Claude Code) sửa tệp sau khi cài.
    let mut edited: Value = serde_json::from_str(&fs::read_to_string(env.settings()).unwrap()).unwrap();
    edited["theme"] = json!("dark");
    fs::write(env.settings(), serde_json::to_string(&edited).unwrap()).unwrap();

    let restored = call(&hub, "hub-claude-restore", json!([])).await;
    assert_eq!(restored["mode"], "merged");
    let now: Value = serde_json::from_str(&fs::read_to_string(env.settings()).unwrap()).unwrap();
    assert_eq!(now, json!({ "model": "opus", "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:9/gw", "FOO": "1" }, "permissions": { "allow": ["Bash(ls:*)"] }, "theme": "dark" }));
    assert!(!env.backup().exists());
    assert_eq!(restored["state"]["claudeConfig"]["current"], "http://127.0.0.1:9/gw");
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn install_without_a_settings_file_creates_one_and_restore_removes_it() {
    let env = Env::new(None);
    let hub = env.hub().await;
    let state = call(&hub, "hub-claude-install", json!([])).await;
    let url = state["claudeConfig"]["current"].as_str().unwrap().to_string();
    assert_eq!(fs::read_to_string(env.settings()).unwrap(), format!("{{\n  \"env\": {{\n    \"ANTHROPIC_BASE_URL\": \"{url}\"\n  }}\n}}\n"));
    assert!(!env.backup().exists(), "nothing to back up");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(env.settings()).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let restored = call(&hub, "hub-claude-restore", json!([])).await;
    assert_eq!(restored["mode"], "exact");
    assert!(!env.settings().exists());

    // Tệp hỏng: không cài, không đụng tệp.
    fs::write(env.settings(), "{ not json").unwrap();
    let err = call_err(&hub, "hub-claude-install", json!([])).await;
    assert_eq!(err, format!("{} is not valid JSON — fix it first", env.settings().display()));
    assert_eq!(fs::read_to_string(env.settings()).unwrap(), "{ not json");
    assert!(!env.backup().exists());
    let state = call(&hub, "hub-state", json!([])).await;
    assert_eq!(state["claudeConfig"]["installed"], false);
    assert_eq!(state["claudeConfig"]["error"], err.as_str());
    hub.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn hook_install_keeps_other_hooks_and_remove_takes_only_ours() {
    let has_curl = std::process::Command::new("curl").arg("--version").output().is_ok_and(|o| o.status.success());
    if !has_curl {
        eprintln!("skipped: the hook script needs curl");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new(None);
    let theirs = json!({
        "hooks": {
            "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo pre" }] }],
            "SubagentStart": [{ "matcher": "Explore", "hooks": [{ "type": "command", "command": "echo theirs" }] }]
        }
    });
    fs::write(env.settings(), serde_json::to_string_pretty(&theirs).unwrap()).unwrap();
    let hub = env.hub().await;

    let state = call(&hub, "hub-hook-install", json!([])).await;
    let script = env.dir.join("hooks").join("subagent-start.sh");
    assert_eq!(fs::metadata(&script).unwrap().permissions().mode() & 0o777, 0o700);
    let text = fs::read_to_string(&script).unwrap();
    let port = state["proxy"]["port"].as_u64().unwrap();
    assert!(text.starts_with("#!/bin/sh\n") && text.contains(&format!("'http://127.0.0.1:{port}/t/{}/hook/subagent-start'", env.config()["proxy"]["token"].as_str().unwrap())));
    let command = format!("sh '{}'", script.display());
    let ours = |matcher: &str| json!({ "matcher": matcher, "hooks": [{ "type": "command", "command": command, "timeout": 10 }] });
    let now: Value = serde_json::from_str(&fs::read_to_string(env.settings()).unwrap()).unwrap();
    assert_eq!(now["hooks"]["PreToolUse"], theirs["hooks"]["PreToolUse"]);
    assert_eq!(now["hooks"]["SubagentStart"], json!([theirs["hooks"]["SubagentStart"][0], ours("Explore"), ours("general-purpose")]));
    let hc = &state["hookConfig"];
    assert_eq!((hc["installed"].clone(), hc["matchers"].clone(), hc["missing"].clone(), hc["others"].clone(), hc["error"].clone()), (json!(true), json!(["Explore", "general-purpose"]), json!([]), json!(1), Value::Null));
    assert_eq!(hc["script"], script.to_string_lossy().as_ref());
    assert!(env.turns().is_empty(), "the install probe is not recorded");

    // Cài lại không nhân đôi hook.
    call(&hub, "hub-hook-install", json!([])).await;
    let again: Value = serde_json::from_str(&fs::read_to_string(env.settings()).unwrap()).unwrap();
    assert_eq!(again, now);

    let state = call(&hub, "hub-hook-remove", json!([])).await;
    let after: Value = serde_json::from_str(&fs::read_to_string(env.settings()).unwrap()).unwrap();
    assert_eq!(after, theirs);
    assert!(!script.exists());
    assert_eq!((state["hookConfig"]["installed"].clone(), state["hookConfig"]["matchers"].clone(), state["hookConfig"]["others"].clone()), (json!(false), json!([]), json!(1)));
    assert_eq!(env.config()["hook"], Value::Null);

    // "hooks" kiểu lạ: không tự sửa.
    fs::write(env.settings(), "{\"hooks\": []}").unwrap();
    assert_eq!(call_err(&hub, "hub-hook-install", json!([])).await, "\"hooks\" in settings.json is not an object — not editing it automatically.");
    assert_eq!(fs::read_to_string(env.settings()).unwrap(), "{\"hooks\": []}");
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_subagent_start_hook_is_recorded_and_feeds_the_name_suggestions() {
    let fake = Fake::start(|seen| message(seen.json()["model"].as_str().unwrap_or(""), 1, 1)).await;
    let env = Env::new(Some(&fake.url()));
    let agents = env.work().join(".claude").join("agents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(agents.join("db.md"), "---\nname: db-migrator\ndescription: x\n---\nbody").unwrap();
    fs::create_dir_all(env.claude_dir.join("agents")).unwrap();
    fs::write(env.claude_dir.join("agents").join("mine.md"), "---\nname: \"Explore\"\n---\n").unwrap();
    fs::write(env.claude_dir.join("agents").join("notes.md"), "---\nname: my notes\n---\n").unwrap();
    let hub = env.hub().await;
    call(&hub, "hub-router-save", json!([{ "enabled": true }])).await;
    let base = project_base(&hub, "p1");
    let hook = format!("{}/hook/subagent-start", base.trim_end_matches("/p/p1"));
    let c = client();

    assert_eq!(c.get(&hook).send().await.unwrap().status(), 405);
    assert_eq!(c.post(&hook).body("nope").send().await.unwrap().status(), 400);
    let probe = c.post(&hook).body(json!({ "hook_event_name": "SubagentStart", "agent_type": "Explore", "agent_id": "git-menorah-probe" }).to_string()).send().await.unwrap();
    assert_eq!(probe.text().await.unwrap(), "{\"probe\":\"ok\"}");

    // Subagent thường trong project (theo cwd): ghi lại, không nhét chỉ dẫn.
    let cwd = env.work().join("src").to_string_lossy().into_owned();
    let r = c.post(&hook).body(json!({ "session_id": "s1", "cwd": cwd, "agent_id": "a7", "agent_type": "data wrangler!" }).to_string()).send().await.unwrap();
    assert_eq!(r.status(), 204);
    // general-purpose dưới một router: nhận lời dặn.
    let r = c.post(&hook).body(json!({ "session_id": "s1", "cwd": cwd, "agent_id": "a8", "agent_type": "general-purpose" }).to_string()).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let out = r.json::<Value>().await.unwrap();
    assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SubagentStart");
    assert!(out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().starts_with("Git Menorah Inference Router (Software Engineering) runs this subagent"));

    // Lượt của subagent đã bắt mà không mang x-claude-code-agent-type: tên lấy từ hook.
    call(&hub, "hub-router-save", json!([{ "projects": { "p1": "none" } }])).await;
    post_turn(&base, &subagent_turn("Wrangle"), &[("x-claude-code-agent-id", "a7")]).await;
    let rows = env.wait_turns(1).await;
    assert_eq!((rows[0]["router"].clone(), rows[0]["agent_type"].clone()), (json!("direct"), json!("datawrangler")));

    let names = call(&hub, "hub-agent-names", json!(["p1"])).await;
    assert_eq!(
        names,
        json!([
            { "name": "db-migrator", "source": "project" },
            { "name": "Explore", "source": "user" },
            { "name": "datawrangler", "source": "seen" },
            { "name": "general-purpose", "source": "seen" },
            { "name": "Plan", "source": "builtin" },
            { "name": "claude-code-guide", "source": "builtin" },
            { "name": "statusline-setup", "source": "builtin" },
        ])
    );
    let outside = call(&hub, "hub-agent-names", json!(["outside"])).await;
    assert_eq!(outside[0], json!({ "name": "Explore", "source": "user" }));
    assert_eq!(outside.as_array().unwrap().len(), 5);
    assert_eq!(call(&hub, "hub-agent-names", json!(["ghost"])).await, json!([]));
    let report = call(&hub, "hub-report", json!([1, "p1"])).await;
    assert_eq!(report["subagents"].as_array().unwrap().len(), 2);
    hub.shutdown().await;
}

// ─── Trạng thái và vòng đời ────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn state_has_the_shape_the_renderer_reads_and_shutdown_stops_the_proxy() {
    let env = Env::new(None);
    let hub = env.hub().await;
    let state = call(&hub, "hub-state", json!([])).await;
    let keys: Vec<&str> = state.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["providers", "routers", "claudeModels", "router", "claudeConfig", "hookConfig", "projects", "upstream", "proxy", "db", "encryption"]);
    let router_keys: Vec<&str> = state["router"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(router_keys, ["enabled", "safety", "main", "advisor", "upstream", "judge", "tasks", "projects", "agents", "global", "default"]);
    assert_eq!(state["router"]["main"], "off");
    assert_eq!(state["router"]["default"], "se");
    assert_eq!(state["router"]["global"], Value::Null);
    assert_eq!(state["providers"].as_array().unwrap().len(), 7);
    assert_eq!(state["providers"][0]["id"], "openrouter");
    assert_eq!(state["providers"][0]["tokenField"], "max_completion_tokens");
    assert_eq!(state["providers"][6]["judgeOnly"], true);
    assert!(state["providers"][0].get("server").is_none());
    assert_eq!(state["routers"][0]["id"], "se");
    assert_eq!(state["routers"][0]["tasks"][0]["id"], "bug_fixing");
    assert!(state["routers"][0]["tasks"][0].get("risky").is_none());
    assert_eq!(state["db"], json!({ "ok": true, "error": null }));
    // Chỉ { id, name, cwd } của project đi tới renderer.
    assert_eq!(state["projects"], json!([{ "id": "p1", "name": "One", "cwd": env.work().to_string_lossy() }, { "id": "p2", "name": "Two", "cwd": "" }]));
    assert_eq!(state["hookConfig"]["wanted"], json!(["Explore", "general-purpose"]));
    assert_eq!(env.config()["proxy"]["token"].as_str().unwrap().len(), 32);

    // Lỗi của hub-router-save không để lại nửa thay đổi nào.
    let err = call_err(&hub, "hub-router-save", json!([{ "enabled": true, "main": "judge", "upstream": "gw.example" }])).await;
    assert_eq!(err, "The upstream URL must start with http(s)://");
    let state = call(&hub, "hub-state", json!([])).await;
    assert_eq!((state["router"]["enabled"].clone(), state["router"]["main"].clone(), state["proxy"]["running"].clone()), (json!(false), json!("off"), json!(false)));

    let state = call(&hub, "hub-router-save", json!([{ "enabled": true, "global": "ai" }])).await;
    let port = state["proxy"]["port"].as_u64().unwrap();
    assert!(port > 0);
    assert_eq!(env.config()["proxy"]["port"], port);
    assert_eq!(env.config()["router"]["global"], "ai");
    hub.shutdown().await;
    assert_eq!(call(&hub, "hub-state", json!([])).await["proxy"]["running"], false);
    assert_eq!(call(&hub, "hub-usage", json!([])).await["proxy"], false);
    assert!(client().get(format!("http://127.0.0.1:{port}/")).send().await.is_err(), "nothing listens after shutdown");
}

/// Lệnh async của Tauri cần future `Send`.
#[test]
fn hub_futures_are_send() {
    fn assert_send<T: Send>(_: T) {}
    fn check(hub: Hub, opts: Options) {
        assert_send(hub.handle("hub-state", Vec::new()));
        assert_send(hub.shutdown());
        assert_send(Hub::start(opts));
        assert_send(hub);
    }
    let _ = check;
}
