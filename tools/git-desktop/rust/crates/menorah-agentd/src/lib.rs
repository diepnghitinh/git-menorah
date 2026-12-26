//! menorah-agentd — phần chạy terminal agent của GitMenorah, bản Rust của `agentd` (Go).
//!
//! Thư viện chạy ngay trong tiến trình app: [`Agentd::start`] mở cổng context / hook, bộ giới hạn
//! CPU / RAM và trả về kênh sự kiện; [`Agentd::call`] nhận đúng các op, tham số và kết quả như
//! `handle` trong main.go. Tệp chạy `menorah-agentd` (main.rs) bọc thư viện này bằng giao thức
//! JSON từng dòng qua stdin / stdout như bản Go, cộng hai lệnh con `hook` và `codex-notify`.
//!
//! Lo: phiên PTY (session.rs), giới hạn CPU / RAM (limits.rs), transcript Claude / Codex, sub
//! agent, tai thỏ (transcript.rs), cổng menorah-context và cổng hook (context.rs), tự chấp nhận
//! hộp hỏi quyền (autoaccept.rs), hook + settings của phiên (hooks.rs), sự kiện lượt (turn.rs).

mod autoaccept;
mod context;
mod dispatch;
mod hooks;
mod jsutil;
mod limits;
mod session;
mod status;
mod transcript;
mod turn;

#[cfg(unix)]
#[path = "proc_unix.rs"]
mod proc;
#[cfg(windows)]
#[path = "proc_windows.rs"]
mod proc;
#[cfg(unix)]
#[path = "sys_unix.rs"]
mod sys;
#[cfg(windows)]
#[path = "sys_windows.rs"]
mod sys;

use std::any::Any;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

pub use hooks::run_subcommand;

pub struct Options {
    /// Thư mục chứa lệnh `menorah-context` — đặt đầu PATH của mỗi phiên (op `init{binDir}` cũ).
    pub bin_dir: PathBuf,
    /// Đường dẫn tuyệt đối của tệp chạy `menorah-agentd`, dùng trong lệnh hook / notify.
    pub hook_exe: PathBuf,
    /// Nơi ghi tệp settings đã gộp của từng phiên.
    pub state_dir: PathBuf,
}

/// `data` là cả object sự kiện đúng như bản Go in ra stdout (có cả "ev").
#[derive(Debug, Clone)]
pub struct Event {
    pub ev: String,
    pub data: Value,
}

/// Cho test: không đụng `~/.claude`, `~/.codex` và môi trường thật.
#[doc(hidden)]
#[derive(Default, Clone)]
pub struct Overrides {
    pub home: Option<PathBuf>,
    pub claude_projects: Option<PathBuf>,
    pub codex_sessions: Option<PathBuf>,
    /// Ghi đè biến môi trường của tiến trình khi dựng môi trường cho phiên (vd. SHELL).
    pub env: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct Agentd {
    inner: Arc<Inner>,
    // Bản sao cuối cùng bị bỏ = shutdown (luồng nền giữ Inner chứ không giữ cái này).
    _guard: Arc<Guard>,
}

struct Guard(Arc<Inner>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

pub(crate) struct Inner {
    pub(crate) opts: Options,
    pub(crate) bin_dir: Mutex<String>,
    events: Mutex<Sender<Event>>,
    pub(crate) ctx_url: String,
    pub(crate) ctx_token: String,
    ctx_port: u16,
    pub(crate) home: String,
    pub(crate) claude_projects: PathBuf,
    pub(crate) codex_sessions: PathBuf,
    env_overlay: Vec<(String, String)>,
    pub(crate) sessions: Mutex<HashMap<String, Arc<session::Session>>>,
    pub(crate) start_lock: Mutex<()>,
    pub(crate) graphs: RwLock<context::Graphs>,
    pub(crate) limiter: limits::Limiter,
    /// Hạn mức của tài khoản (5 giờ, tuần), phiên Claude nào báo sau cùng thì lấy số đó.
    pub(crate) account_limits: Mutex<Map<String, Value>>,
    pub(crate) claude_files: Mutex<HashMap<String, PathBuf>>,
    pub(crate) sub_cache: Mutex<HashMap<PathBuf, transcript::SubState>>,
    pub(crate) trace_cache: Mutex<HashMap<PathBuf, (u64, transcript::places::Trace)>>,
    pub(crate) repo_cache: Mutex<transcript::places::RepoCache>,
    pub(crate) tail_cache: Mutex<HashMap<PathBuf, (u64, transcript::TailInfo)>>,
    pub(crate) stopped: AtomicBool,
    pub(crate) quit: Latch,
}

// Cờ một chiều có chờ được — thay cho `chan struct{}` đóng một lần của Go.
pub(crate) struct Latch {
    open: Mutex<bool>,
    cond: Condvar,
}

impl Latch {
    pub(crate) fn new() -> Self {
        Latch { open: Mutex::new(false), cond: Condvar::new() }
    }

    pub(crate) fn open(&self) {
        *lock(&self.open) = true;
        self.cond.notify_all();
    }

    pub(crate) fn is_open(&self) -> bool {
        *lock(&self.open)
    }

    pub(crate) fn wait(&self) {
        let mut g = lock(&self.open);
        while !*g {
            g = self.cond.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    // true = đã mở (trước hoặc trong lúc chờ).
    pub(crate) fn wait_timeout(&self, d: Duration) -> bool {
        let deadline = Instant::now() + d;
        let mut g = lock(&self.open);
        while !*g {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            g = self.cond.wait_timeout(g, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }
}

// Một luồng panic lúc giữ khoá không được kéo sập cả agentd.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn logf(msg: &str) {
    eprintln!("agentd: {msg}");
}

pub(crate) fn panic_text(p: &Box<dyn Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

fn env_os(k: &str) -> Option<String> {
    std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()).filter(|v| !v.is_empty())
}

fn home_dir() -> String {
    env_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default()
}

impl Agentd {
    pub fn start(opts: Options) -> (Agentd, Receiver<Event>) {
        Self::start_with(opts, Overrides::default())
    }

    #[doc(hidden)]
    pub fn start_with(opts: Options, ov: Overrides) -> (Agentd, Receiver<Event>) {
        let (tx, rx) = channel();
        let fixed_home = ov.home.is_some();
        let home_path = ov.home.unwrap_or_else(|| PathBuf::from(home_dir()));
        // Đã đổi home (test) thì không nghe CLAUDE_CONFIG_DIR / CODEX_HOME của máy thật.
        let dir_of = |var: &str, sub: &str| match env_os(var) {
            Some(v) if !fixed_home => PathBuf::from(v),
            _ => home_path.join(sub),
        };
        let claude_projects = ov.claude_projects.unwrap_or_else(|| dir_of("CLAUDE_CONFIG_DIR", ".claude").join("projects"));
        let codex_sessions = ov.codex_sessions.unwrap_or_else(|| dir_of("CODEX_HOME", ".codex").join("sessions"));

        let token = context::new_token();
        let gate = if token.is_empty() {
            logf("could not open the context port: no random source");
            None
        } else {
            context::bind_gate().map_err(|e| logf(&format!("could not open the context port: {e}"))).ok()
        };
        let (ctx_url, ctx_token, ctx_port) = match &gate {
            Some((_, port)) => (format!("http://127.0.0.1:{port}"), token, *port),
            None => (String::new(), String::new(), 0),
        };
        let inner = Arc::new(Inner {
            bin_dir: Mutex::new(opts.bin_dir.to_string_lossy().into_owned()),
            opts,
            events: Mutex::new(tx),
            ctx_url,
            ctx_token,
            ctx_port,
            home: home_path.to_string_lossy().into_owned(),
            claude_projects,
            codex_sessions,
            env_overlay: ov.env,
            sessions: Mutex::new(HashMap::new()),
            start_lock: Mutex::new(()),
            graphs: RwLock::new(context::Graphs::default()),
            limiter: limits::Limiter::new(),
            account_limits: Mutex::new(Map::new()),
            claude_files: Mutex::new(HashMap::new()),
            sub_cache: Mutex::new(HashMap::new()),
            trace_cache: Mutex::new(HashMap::new()),
            repo_cache: Mutex::new(HashMap::new()),
            tail_cache: Mutex::new(HashMap::new()),
            stopped: AtomicBool::new(false),
            quit: Latch::new(),
        });
        if let Some((ln, _)) = gate {
            context::serve_gate(inner.clone(), ln);
        }
        limits::start(&inner);
        turn::start_monitor(&inner);
        inner.emit("ready", inner.ready());
        (Agentd { inner: inner.clone(), _guard: Arc::new(Guard(inner)) }, rx)
    }

    /// Cùng op, tham số và kết quả như `handle` trong main.go. Chặn tới khi xong; gọi được từ
    /// luồng nào cũng được.
    pub fn call(&self, op: &str, args: Value) -> Result<Value, String> {
        let res = self.call_gated(op, args);
        if op == "pty-start" {
            self.open_gates();
        }
        res
    }

    /// Như [`call`](Self::call) nhưng sau `pty-start` chưa phát `data` của phiên mới: người gọi
    /// chuyển trả lời đi trước rồi mới gọi [`open_gates`](Self::open_gates) (bản Go làm vậy để
    /// người xem kịp gắn vào trước khi dữ liệu tới).
    pub fn call_gated(&self, op: &str, args: Value) -> Result<Value, String> {
        if self.inner.stopped.load(Ordering::SeqCst) {
            return Err("agentd has shut down".into());
        }
        match catch_unwind(AssertUnwindSafe(|| dispatch::handle(&self.inner, op, args))) {
            Ok(r) => r,
            Err(p) => {
                let msg = panic_text(&p);
                logf(&format!("panic in {op}: {msg}"));
                Err(msg)
            }
        }
    }

    pub fn open_gates(&self) {
        self.inner.open_gates();
    }

    /// `{pid, ctx: {url, token}, limitsSupported}` — cũng là sự kiện đầu tiên trên kênh.
    pub fn ready(&self) -> Value {
        self.inner.ready()
    }

    /// Tắt mọi phiên, dừng cổng và bộ giới hạn. Gọi lại nhiều lần không sao.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

impl Inner {
    pub(crate) fn emit(&self, ev: &str, fields: Value) {
        let mut m = match fields {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        m.insert("ev".into(), Value::String(ev.into()));
        let _ = lock(&self.events).send(Event { ev: ev.into(), data: Value::Object(m) });
    }

    fn ready(&self) -> Value {
        json!({
            "pid": std::process::id(),
            "ctx": { "url": self.ctx_url, "token": self.ctx_token },
            "limitsSupported": sys::LIMITS_SUPPORTED,
        })
    }

    // Biến môi trường của tiến trình, đã áp phần ghi đè (test).
    pub(crate) fn environ(&self) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
        for (k, v) in &self.env_overlay {
            env.retain(|(key, _)| key != k);
            env.push((k.clone(), v.clone()));
        }
        env
    }

    pub(crate) fn env_var(&self, k: &str) -> Option<String> {
        if let Some((_, v)) = self.env_overlay.iter().rev().find(|(key, _)| key == k) {
            return Some(v.clone()).filter(|v| !v.is_empty());
        }
        env_os(k)
    }

    fn shutdown(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.quit.open();
        self.limiter.stop();
        // Phiên vừa mở mà chưa ai mở cổng thì vòng run kẹt ở flush — mở hết trước khi tắt.
        self.open_gates();
        let files: Vec<PathBuf> = self.live_sessions().iter().filter_map(|s| s.settings_file.clone()).collect();
        self.kill_all();
        for f in files {
            let _ = std::fs::remove_file(f);
        }
        context::wake_gate(self.ctx_port);
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    // Một agentd riêng cho mỗi test, mọi thư mục nằm dưới target/tmp — không đụng ~/.claude, ~/.codex.
    pub(crate) fn start(name: &str) -> (Agentd, Receiver<Event>, PathBuf) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp").join(format!("unit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        let ov = Overrides {
            home: Some(root.join("home")),
            claude_projects: Some(root.join("claude-projects")),
            codex_sessions: Some(root.join("codex-sessions")),
            env: vec![("HOME".into(), root.join("home").to_string_lossy().into_owned()), ("SHELL".into(), "/bin/sh".into())],
        };
        let opts = Options { bin_dir: root.join("bin"), hook_exe: root.join("menorah-agentd"), state_dir: root.join("state") };
        let (agentd, rx) = Agentd::start_with(opts, ov);
        (agentd, rx, root)
    }
}
