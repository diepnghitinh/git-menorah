//! Lớp HTTP: chỉ nghe 127.0.0.1, kiểm Host và X-Dev-Runner trước mọi route, phục vụ trang,
//! gói vendor, `/git-view/` rồi chuyển phần JSON cho `api::handle`.

use crate::api;
use crate::ctx::Ctx;
use crate::guard::{is_secret, is_sha};
use crate::util::{bad, re, realpath, rel_inside, ApiError, R, SEP};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderValue, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, X_CONTENT_TYPE_OPTIONS};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

type Res = Response<Full<Bytes>>;

const VIEW_MAX: usize = 30 * 1024 * 1024;
const VIEW_CSP: &str = "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox allow-forms allow-modals allow-downloads";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";

fn respond(code: u16, headers: &[(hyper::header::HeaderName, &str)], body: impl Into<Bytes>) -> Res {
    let mut res = Response::new(Full::new(body.into()));
    *res.status_mut() = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (k, v) in headers {
        if let Ok(v) = HeaderValue::from_str(v) {
            res.headers_mut().insert(k.clone(), v);
        }
    }
    res
}

fn json_res(code: u16, body: &Value) -> Res {
    let text = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    respond(code, &[(CONTENT_TYPE, "application/json; charset=utf-8"), (CACHE_CONTROL, "no-store")], text)
}

fn fail(e: &ApiError) -> Res {
    json_res(e.status, &json!({ "error": e.message }))
}

fn view_fail(code: u16, msg: &str) -> Res {
    respond(code, &[(CONTENT_TYPE, "text/plain; charset=utf-8"), (CACHE_CONTROL, "no-store"), (CONTENT_SECURITY_POLICY, VIEW_CSP)], msg.to_string())
}

/// Câu lỗi kiểu `fs` của Node cho tệp trang bị thiếu (bản gốc ném lỗi đó ra thành 400).
fn fs_error(e: &std::io::Error, path: &Path) -> ApiError {
    match e.kind() {
        std::io::ErrorKind::NotFound => bad(format!("ENOENT: no such file or directory, open '{}'", path.display())),
        _ => bad(e.to_string()),
    }
}

fn vendor_type(ext: &str) -> &'static str {
    match ext {
        "js" => JS,
        "css" => CSS,
        _ => "font/ttf",
    }
}

async fn serve_file(file: Option<std::path::PathBuf>, ctype: &str, cache: &str, missing: &str) -> Res {
    let buf = match file {
        Some(f) if f.is_file() => tokio::fs::read(&f).await.ok(),
        _ => None,
    };
    match buf {
        Some(b) => respond(200, &[(CONTENT_TYPE, ctype), (CACHE_CONTROL, cache), (X_CONTENT_TYPE_OPTIONS, "nosniff")], b),
        None => json_res(404, &json!({ "error": missing })),
    }
}

fn view_type(path: &str) -> &'static str {
    // Tên không có dấu chấm thì cả đường dẫn được đem tra bảng (như `path.slice(lastIndexOf('.') + 1)`).
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" | "map" => "application/json",
        "txt" | "md" | "csv" => "text/plain",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        _ => "text/plain",
    }
}

/// `git cat-file blob <spec>` tới VIEW_MAX byte (bộ đệm chung 8 MB của exec.rs nhỏ hơn mức bản gốc cho phép ở đây).
async fn git_blob(ctx: &Ctx, cwd: &str, spec: &str) -> Option<Vec<u8>> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(cwd).args(["cat-file", "blob", spec]);
    crate::exec::base_env(ctx, &mut cmd);
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    let mut child = cmd.spawn().ok()?;
    let so = child.stdout.take()?;
    let read = async {
        let mut buf = Vec::new();
        so.take(VIEW_MAX as u64 + 1).read_to_end(&mut buf).await.ok()?;
        if buf.len() > VIEW_MAX {
            return None;
        }
        let st = child.wait().await.ok()?;
        st.success().then_some(buf)
    };
    // Quá hạn hoặc quá cỡ: `child` bị huỷ ở cuối hàm, kill_on_drop giết tiến trình.
    tokio::time::timeout(Duration::from_millis(15000), read).await.ok().flatten()
}

/// `/git-view/<repo>/<wt|~>/<work|index|sha>/<đường dẫn>` — mọi phản hồi mang CSP sandbox.
async fn git_view(ctx: &Ctx, rest: &str) -> R<Res> {
    let mut seg = Vec::new();
    for x in rest.split('/') {
        seg.push(api::percent_decode(x, false, true).ok_or_else(|| bad("URI malformed"))?);
    }
    if seg.len() < 4 {
        return Ok(view_fail(404, "Not found."));
    }
    let (repo, wt, rev) = (seg[0].clone(), seg[1].clone(), seg[2].clone());
    let mut parts: Vec<String> = seg[3..].to_vec();
    if let Some(last) = parts.last_mut() {
        if last.is_empty() {
            *last = "index.html".into();
        }
    }
    if parts.iter().any(|x| x.is_empty() || x == "." || x == ".." || x == ".git" || x.contains('\0') || x.contains('\\')) {
        return Ok(view_fail(400, "Invalid path."));
    }
    let path = parts.join("/");
    if is_secret(&path) {
        return Ok(view_fail(403, "Secret file (.env, key, certificate…) — not shown here."));
    }
    let t = crate::repos::git_target(ctx, &json!({ "repo": repo, "wt": if wt == "~" { "" } else { wt.as_str() } })).await?;
    let mut buf: Option<Vec<u8>> = None;
    if rev == "work" {
        // Tệp trên đĩa. Symlink trỏ ra ngoài repo, vào .git hay vào tệp bí mật thì không đọc.
        let root = realpath(&t.dir).ok_or_else(|| bad(format!("ENOENT: no such file or directory, realpath '{}'", t.dir)))?;
        let real = realpath(&crate::util::join(&root, &path));
        let rel = real.as_deref().and_then(|r| rel_inside(r, &root));
        if let (Some(real), Some(rel)) = (real.as_deref(), rel) {
            // `isSecret` của bản gốc nhận đường dẫn theo dấu của hệ điều hành; ở đây đổi về `/` trước (Windows: chặt hơn).
            if !rel.split(SEP).any(|s| s == ".git") && !is_secret(&rel.replace(SEP, "/")) {
                if let Ok(st) = tokio::fs::metadata(real).await {
                    if st.is_file() && st.len() <= VIEW_MAX as u64 {
                        buf = tokio::fs::read(real).await.ok();
                    }
                }
            }
        }
    } else if rev == "index" || is_sha(&rev) {
        let spec = format!("{}:{}", if rev == "index" { "" } else { rev.as_str() }, path);
        buf = git_blob(ctx, &t.dir, &spec).await;
    } else {
        return Ok(view_fail(400, "Unknown version."));
    }
    // `if (!buf)` của bản gốc: Buffer rỗng vẫn là "có" — tệp rỗng trả 200.
    let Some(buf) = buf else {
        return Ok(view_fail(404, &format!("{path} — not found in this version.")));
    };
    let ctype = view_type(&path);
    let text = ctype.starts_with("text/") || ctype.contains("json") || ctype.contains("svg");
    let full = if text { format!("{ctype}; charset=utf-8") } else { ctype.to_string() };
    Ok(respond(
        200,
        &[(CONTENT_TYPE, full.as_str()), (CACHE_CONTROL, "no-store"), (CONTENT_SECURITY_POLICY, VIEW_CSP), (X_CONTENT_TYPE_OPTIONS, "nosniff")],
        buf,
    ))
}

/// Đọc body JSON tới `max` byte (`readBody`): rỗng → `{}`.
async fn read_body(body: Incoming, max: usize) -> R<Value> {
    let mut body = body;
    let mut buf: Vec<u8> = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| bad(e.to_string()))?;
        if let Ok(data) = frame.into_data() {
            if buf.len() + data.len() > max {
                return Err(bad("Request body too large."));
            }
            buf.extend_from_slice(&data);
        }
    }
    if buf.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&buf).map_err(|e| bad(e.to_string()))
}

/// Các route trả tệp. `None` = không phải route tệp.
async fn file_route(ctx: &Ctx, p: &str) -> Option<R<Res>> {
    if p == "/" || p == "/git.html" {
        let page = ctx.tools_dir.join("git.html");
        return Some(match tokio::fs::read(&page).await {
            Ok(html) => Ok(respond(200, &[(CONTENT_TYPE, "text/html; charset=utf-8"), (CACHE_CONTROL, "no-store")], html)),
            Err(e) => Err(fs_error(&e, &page)),
        });
    }
    // Trang Review và các module dùng chung của nó: cùng kỷ luật header với git.html; chưa có tệp → 404.
    if p == "/review.html" {
        let page = ctx.tools_dir.join("review.html");
        return Some(Ok(match tokio::fs::read(&page).await {
            Ok(html) => respond(200, &[(CONTENT_TYPE, "text/html; charset=utf-8"), (CACHE_CONTROL, "no-store")], html),
            Err(_) => json_res(404, &json!({ "error": "No such route." })),
        }));
    }
    if let Some(m) = re!(r"^/ui/([A-Za-z0-9_-][A-Za-z0-9_.-]*\.(js|css))$").captures(p) {
        let file = ctx.tools_dir.join("ui").join(&m[1]);
        return Some(Ok(serve_file(Some(file), vendor_type(&m[2]), "no-store", "No such route.").await));
    }
    if let Some(m) = re!(r"^/vendor/(xterm|addon-fit|addon-unicode11|addon-web-links|vnkey)/((?:lib|css)/[A-Za-z0-9_.-]+\.(js|css)|vnkey\.js|termlinks\.js)$").captures(p) {
        // vnkey/ = các tệp của app/ (cùng chỗ với vnkey.js): bộ gõ và link trang cục bộ của terminal.
        let file = if &m[1] == "vnkey" {
            match &m[2] {
                "vnkey.js" => ctx.vnkey.clone(),
                "termlinks.js" => ctx.vnkey.as_ref().and_then(|v| v.parent()).map(|d| d.join("termlinks.js")),
                _ => None,
            }
        } else {
            ctx.xterm_dir.as_ref().map(|d| d.join(&m[1]).join(&m[2]))
        };
        // Bản gốc để content-type của vnkey.js là `undefined`; ở đây trả đúng kiểu JavaScript.
        let ctype = vendor_type(m.get(3).map(|x| x.as_str()).unwrap_or("js"));
        return Some(Ok(serve_file(file, ctype, "max-age=3600", "xterm package not found.").await));
    }
    if let Some(m) = re!(r"^/vendor/monaco/(vs(?:/[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*)+\.(js|css|ttf))$").captures(p) {
        let file = ctx.monaco_dir.as_ref().map(|d| d.join(&m[1]));
        return Some(Ok(serve_file(file, vendor_type(&m[2]), "max-age=86400", "monaco-editor package not found.").await));
    }
    if let Some(rest) = p.strip_prefix("/git-view/") {
        return Some(git_view(ctx, rest).await);
    }
    None
}

/// Chạy handler trong task riêng: client ngắt kết nối giữa chừng thì lệnh git vẫn chạy hết và nhả khoá repo.
pub(crate) async fn call(ctx: &Arc<Ctx>, method: &str, target: &str, body: Option<Value>) -> R<Value> {
    let (c, m, t) = (ctx.clone(), method.to_string(), target.to_string());
    match tokio::spawn(async move { api::handle(&c, &m, &t, body).await }).await {
        Ok(r) => r,
        Err(_) => Err(ApiError { status: 500, message: "Internal error.".into() }),
    }
}

async fn on_request(ctx: Arc<Ctx>, req: Request<Incoming>) -> Result<Res, Infallible> {
    let port = ctx.port.load(Ordering::SeqCst);
    // Chống DNS rebinding: Host phải đúng là địa chỉ loopback của server này.
    let mut hosts = req.headers().get_all(HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(h), None) => h.to_str().unwrap_or(""),
        _ => "",
    };
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return Ok(json_res(403, &json!({ "error": "Host not allowed." })));
    }
    let (get, post) = (req.method() == Method::GET, req.method() == Method::POST);
    // Trang khác (và tệp xem qua /git-view/) không đặt được header riêng nếu không qua preflight — mọi POST phải có nó.
    let runner = req.headers().get("x-dev-runner").map(|v| !v.as_bytes().is_empty()).unwrap_or(false);
    if post && !runner {
        return Ok(json_res(403, &json!({ "error": "Missing X-Dev-Runner header." })));
    }
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    if get {
        if let Some(r) = file_route(&ctx, &path).await {
            return Ok(r.unwrap_or_else(|e| fail(&e)));
        }
    }
    let method = if get { "GET" } else if post { "POST" } else { "" };
    if !api::known(method, &path) {
        return Ok(json_res(404, &json!({ "error": "No such route." })));
    }
    let body = if post {
        match read_body(req.into_body(), api::body_limit(&path)).await {
            Ok(b) => Some(b),
            Err(e) => return Ok(fail(&e)),
        }
    } else {
        None
    };
    let target = if query.is_empty() { path } else { format!("{path}?{query}") };
    Ok(match call(&ctx, method, &target, body).await {
        Ok(v) => json_res(200, &v),
        Err(e) => fail(&e),
    })
}

/// Vòng nhận kết nối; dừng khi `ctx.shutdown` báo.
pub(crate) async fn serve(ctx: Arc<Ctx>, listener: TcpListener) {
    let mut stop = ctx.shutdown.subscribe();
    loop {
        let stream = tokio::select! {
            r = listener.accept() => match r {
                Ok((s, _)) => s,
                Err(_) => {
                    // Hết file descriptor…: nghỉ một nhịp rồi nhận tiếp, không quay vòng nóng.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            _ = stop.changed() => break,
        };
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let mut stop = ctx.shutdown.subscribe();
            if *stop.borrow() {
                return;
            }
            let c = ctx.clone();
            let svc = hyper::service::service_fn(move |req| on_request(c.clone(), req));
            let mut http = hyper::server::conn::http1::Builder::new();
            http.timer(TokioTimer::new());
            let conn = http.serve_connection(TokioIo::new(stream), svc);
            tokio::pin!(conn);
            tokio::select! {
                _ = conn.as_mut() => {}
                _ = stop.changed() => {
                    conn.as_mut().graceful_shutdown();
                    let _ = conn.await;
                }
            }
        });
    }
}
