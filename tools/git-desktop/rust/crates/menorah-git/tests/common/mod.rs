//! Đồ dùng chung cho test tích hợp: mỗi test một repo tạm + một server riêng (cổng do hệ điều
//! hành chọn). HOME và cấu hình git trỏ vào thư mục tạm — không đọc, không ghi gì của máy thật.
#![allow(dead_code)]

use menorah_git::{start, ApiError, Options, Server};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

static ENV: Once = Once::new();

/// Đặt một lần cho cả tiến trình test, trước khi server hay lệnh git nào chạy.
pub fn isolate() {
    ENV.call_once(|| {
        let home = tempfile::tempdir().unwrap().keep();
        let cfg = home.join("gitconfig");
        std::fs::write(
            &cfg,
            "[user]\n\tname = Test User\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n[core]\n\tautocrlf = false\n[protocol \"file\"]\n\tallow = always\n",
        )
        .unwrap();
        std::env::set_var("HOME", &home);
        std::env::set_var("USERPROFILE", &home);
        std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
        std::env::set_var("GIT_CONFIG_GLOBAL", &cfg);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("GITMENORAH_CONF", home.join("unused-git.json"));
        for k in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_SSH_COMMAND", "GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"] {
            std::env::remove_var(k);
        }
    });
}

/// Chạy git đồng bộ để dựng dữ liệu test; lỗi thì dừng test.
pub fn git(dir: &str, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git must be installed");
    assert!(out.status.success(), "git {:?} failed in {dir}: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// Như `git` nhưng trả cả khi lỗi: `(thành công, stdout)`.
pub fn git_try(dir: &str, args: &[&str]) -> (bool, String) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git must be installed");
    (out.status.success(), String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

pub fn write(dir: &str, rel: &str, text: &str) {
    let p = Path::new(dir).join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

pub fn read(dir: &str, rel: &str) -> String {
    std::fs::read_to_string(Path::new(dir).join(rel)).unwrap()
}

pub fn exists(dir: &str, rel: &str) -> bool {
    Path::new(dir).join(rel).exists()
}

pub struct Fx {
    pub tmp: tempfile::TempDir,
    pub root: PathBuf,
    /// Đường dẫn thật của repo.
    pub dir: String,
    pub id: String,
    pub conf: PathBuf,
    pub srv: Server,
}

impl Drop for Fx {
    fn drop(&mut self) {
        self.srv.shutdown();
    }
}

pub const A_TXT: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\neleven\ntwelve\nthirteen\nfourteen\nfifteen\nsixteen\nseventeen\neighteen\nnineteen\ntwenty\n";

/// Repo tạm có một commit trên `main`; `develop = true` thì thêm nhánh develop (repo gitflow) và
/// checkout chính đứng ở develop.
pub async fn fx(develop: bool) -> Fx {
    isolate();
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir_p = root.join("proj");
    std::fs::create_dir_all(&dir_p).unwrap();
    let dir = dir_p.to_string_lossy().to_string();
    git(&dir, &["init", "-q", "-b", "main"]);
    write(&dir, "README.md", "# proj\n");
    write(&dir, "src/a.txt", A_TXT);
    write(&dir, ".gitignore", ".env*\nnode_modules/\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "first commit"]);
    if develop {
        git(&dir, &["switch", "-q", "-c", "develop"]);
    }
    let conf = root.join("conf").join("git.json");
    std::fs::create_dir_all(conf.parent().unwrap()).unwrap();
    std::fs::write(&conf, serde_json::to_string(&json!({ "extra": [dir] })).unwrap()).unwrap();
    let tools = root.join("tools");
    std::fs::create_dir_all(tools.join("ui")).unwrap();
    std::fs::write(tools.join("git.html"), "<!doctype html><title>git</title>").unwrap();
    std::fs::write(tools.join("review.html"), "<!doctype html><title>review</title>").unwrap();
    std::fs::write(tools.join("ui").join("app.js"), "export const x = 1;\n").unwrap();
    std::fs::write(tools.join("ui").join("app.css"), "body{}\n").unwrap();
    std::fs::write(tools.join("secret.txt"), "not served\n").unwrap();
    let srv = start(Options { ports: vec![0], tools_dir: tools, conf_path: Some(conf.clone()), ..Default::default() }).await.expect("server starts");
    let repos = srv.api("GET", "/api/git/repos?refresh=1", None).await.unwrap();
    let id = repos[0]["id"].as_str().expect("the temp repo is listed").to_string();
    Fx { tmp, root, dir, id, conf, srv }
}

impl Fx {
    pub async fn get(&self, path: &str) -> Value {
        match self.srv.api("GET", path, None).await {
            Ok(v) => v,
            Err(e) => panic!("GET {path} → {} {}", e.status, e.message),
        }
    }

    pub async fn post(&self, path: &str, body: Value) -> Value {
        match self.srv.api("POST", path, Some(body.clone())).await {
            Ok(v) => v,
            Err(e) => panic!("POST {path} {body} → {} {}", e.status, e.message),
        }
    }

    pub async fn post_err(&self, path: &str, body: Value) -> ApiError {
        match self.srv.api("POST", path, Some(body.clone())).await {
            Ok(v) => panic!("POST {path} {body} should fail, got {v}"),
            Err(e) => e,
        }
    }

    pub async fn get_err(&self, path: &str) -> ApiError {
        match self.srv.api("GET", path, None).await {
            Ok(v) => panic!("GET {path} should fail, got {v}"),
            Err(e) => e,
        }
    }

    /// `?repo=<id>&wt=<wt>` đã mã hoá.
    pub fn q(&self, wt: &str) -> String {
        format!("repo={}&wt={}", enc(&self.id), enc(wt))
    }

    fn body(&self, wt: &str, op: &str, extra: &Value) -> Value {
        let mut b = json!({ "repo": self.id, "wt": wt, "op": op });
        for (k, v) in extra.as_object().into_iter().flatten() {
            b[k] = v.clone();
        }
        b
    }

    /// Dry run: trả bản kế hoạch (có thể mang `block`).
    pub async fn plan(&self, wt: &str, op: &str, extra: Value) -> Value {
        let mut b = self.body(wt, op, &extra);
        b["dryRun"] = json!(true);
        self.post("/api/git/run", b).await
    }

    /// Dry run → xác nhận → chạy với `expect` (và `ack` khi kế hoạch đòi).
    pub async fn run(&self, wt: &str, op: &str, extra: Value) -> Value {
        let plan = self.plan(wt, op, extra.clone()).await;
        assert!(plan["block"].is_null(), "{op} is blocked: {plan}");
        assert_eq!(plan["dryRun"], json!(true), "{plan}");
        let mut b = self.body(wt, op, &extra);
        b["expect"] = plan["expect"].clone();
        if plan.get("ack").map(|a| !a.is_null()).unwrap_or(false) {
            b["ack"] = json!(true);
        }
        self.post("/api/git/run", b).await
    }

    /// Tạo worktree agent từ `base`; trả response của `agent-wt`.
    pub async fn agent(&self, slug: &str, base: &str, agent_id: Option<&str>) -> Value {
        let mut b = json!({ "op": "agent-wt", "repo": self.id, "base": base, "kind": "feat", "slug": slug, "prompt": "do the thing" });
        if let Some(a) = agent_id {
            b["agentId"] = json!(a);
        }
        self.post("/api/git/run", b).await
    }

    pub fn port(&self) -> u16 {
        self.srv.port()
    }
}

pub fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub struct Http {
    pub status: u16,
    pub head: String,
    pub body: Vec<u8>,
}

impl Http {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|_| panic!("not JSON: {}", self.text()))
    }

    /// Giá trị của một header (tên không phân biệt hoa thường).
    pub fn header(&self, name: &str) -> Option<String> {
        self.head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    }
}

/// Một request HTTP/1.1 thô tới 127.0.0.1 — tự đặt header để thử các lớp chặn.
pub async fn http(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Http {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    if let Some(b) = body {
        // Server có thể trả lời rồi đóng trước khi đọc hết body (quá cỡ) — lỗi ghi lúc đó không sao.
        let _ = s.write_all(b).await;
    }
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf).await;
    let cut = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or_else(|| panic!("no HTTP response: {}", String::from_utf8_lossy(&buf)));
    let head = String::from_utf8_lossy(&buf[..cut]).to_string();
    let status: u16 = head.split(' ').nth(1).and_then(|x| x.parse().ok()).unwrap_or(0);
    Http { status, head, body: buf[cut + 4..].to_vec() }
}
