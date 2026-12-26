//! Server Git của GitMenorah: phục vụ `git.html` (+ `review.html`, `ui/`) và các route `/api/git/*`.
//! Bản Rust của `tools/git-server.mjs`, thêm các route của trang Review (checkpoint, mốc, bản ghi
//! review, merge thử, agent worktree — xem đầu `api.rs` để biết route nào nằm ở module nào).
//!
//! Chỉ nghe trên 127.0.0.1, không đăng nhập. Hàng rào: kiểm header Host, mọi POST phải có
//! `X-Dev-Runner`, lệnh ghi đi qua dry run → xác nhận → `expect`, mỗi repo một lệnh ghi một lúc.

mod accounts;
mod advise;
mod agent;
mod api;
mod checkpoint;
mod clone;
mod conf;
mod ctx;
mod exec;
mod groups;
mod guard;
mod http;
mod marks;
mod net;
mod pick;
mod plan;
mod read;
mod repos;
mod review;
mod run;
mod settings;
mod suggest;
mod util;

pub use util::ApiError;

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Thử lần lượt; cổng rảnh đầu tiên được dùng. `0` = để hệ điều hành chọn.
    pub ports: Vec<u16>,
    /// Thư mục chứa `git.html` (+ `review.html`, `ui/`).
    pub tools_dir: PathBuf,
    /// Thư mục chứa `xterm/`, `addon-fit/`, `addon-unicode11/`, `addon-web-links/`.
    pub xterm_dir: Option<PathBuf>,
    /// Thư mục chứa `vs/loader.js`.
    pub monaco_dir: Option<PathBuf>,
    /// Đường dẫn tới `vnkey.js`.
    pub vnkey: Option<PathBuf>,
    /// `None` → `GITMENORAH_CONF` hoặc `~/.config/gitmenorah/git.json`.
    pub conf_path: Option<PathBuf>,
    /// Ghép lên đầu PATH của mọi tiến trình con (git, lsof, claude…).
    pub path_extra: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum Error {
    /// Mọi cổng trong `Options::ports` đều đang bận (hoặc danh sách rỗng).
    PortInUse(Vec<u16>),
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::PortInUse(ports) if ports.len() == 1 => write!(f, "Port {} is already in use.", ports[0]),
            Error::PortInUse(ports) => {
                let list: Vec<String> = ports.iter().map(u16::to_string).collect();
                write!(f, "No free port among: {}.", list.join(", "))
            }
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Server đang chạy. Clone rẻ (một `Arc`); server dừng khi gọi `shutdown`.
#[derive(Clone)]
pub struct Server {
    ctx: Arc<ctx::Ctx>,
}

/// Đọc cấu hình, chiếm cổng trên 127.0.0.1 rồi phục vụ trong nền. Gọi bên trong runtime tokio nhiều luồng.
pub async fn start(opts: Options) -> Result<Server, Error> {
    let home = ctx::home_dir();
    let conf_file = conf::conf_file(opts.conf_path.clone(), &home);
    let conf = conf::load(&conf_file);

    let mut listener = None;
    for &p in &opts.ports {
        match tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, p)).await {
            Ok(l) => {
                listener = Some(l);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(e) => return Err(Error::Io(e)),
        }
    }
    let Some(listener) = listener else { return Err(Error::PortInUse(opts.ports.clone())) };
    let port = listener.local_addr().map_err(Error::Io)?.port();

    let ssh_command = std::env::var("GIT_SSH_COMMAND").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ssh -o BatchMode=yes".into());
    let ctx = Arc::new(ctx::Ctx {
        tools_dir: opts.tools_dir,
        xterm_dir: opts.xterm_dir,
        monaco_dir: opts.monaco_dir,
        vnkey: opts.vnkey,
        conf_file,
        home,
        env_path: ctx::path_with(&opts.path_extra),
        ssh_command,
        port: AtomicU16::new(port),
        conf: Mutex::new(conf),
        repos: tokio::sync::Mutex::new(None),
        busy: Mutex::new(HashSet::new()),
        running: Mutex::new(HashMap::new()),
        history: Mutex::new(Vec::new()),
        git_ver: tokio::sync::OnceCell::new(),
        links: Mutex::new(Vec::new()),
        clone_jobs: Mutex::new(Vec::new()),
        suggest_busy: Mutex::new(HashSet::new()),
        http: std::sync::OnceLock::new(),
        cp_lock: tokio::sync::Mutex::new(()),
        rec_lock: Mutex::new(()),
        shutdown: tokio::sync::watch::channel(false).0,
    });
    tokio::spawn(http::serve(ctx.clone(), listener));
    Ok(Server { ctx })
}

impl Server {
    pub fn port(&self) -> u16 {
        self.ctx.port.load(Ordering::SeqCst)
    }

    /// `http://127.0.0.1:<port>`
    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port())
    }

    /// Gọi thẳng trong tiến trình, chạy đúng handler của HTTP (như thể đã có `X-Dev-Runner`).
    /// `path` gồm cả query string, ví dụ `/api/git/detail?repo=<id>`. Chỉ các route JSON
    /// (`/api/git/*`); route khác → `ApiError { status: 404 }`. Lỗi của handler → `status: 400`.
    pub async fn api(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> Result<serde_json::Value, ApiError> {
        http::call(&self.ctx, &method.to_ascii_uppercase(), path, body).await
    }

    /// Ngừng nhận kết nối; request đang chạy được trả lời xong rồi kết nối mới đóng.
    pub fn shutdown(&self) {
        self.ctx.shutdown.send_replace(true);
    }
}

/// Số phiên bản của `git` tìm thấy trên PATH (đã ghép `path_extra` lên đầu), ví dụ `"2.45.1"`.
/// `None` khi không chạy được git.
pub fn git_version(path_extra: &[PathBuf]) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("--version").stdin(std::process::Stdio::null());
    if let Some(p) = ctx::path_with(path_extra) {
        cmd.env("PATH", p);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    util::re!(r"\d+(?:\.\d+)+").find(&text).map(|m| m.as_str().to_string())
}
