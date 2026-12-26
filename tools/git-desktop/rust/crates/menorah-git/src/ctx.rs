//! Trạng thái chung của một server: tuỳ chọn, cấu hình trong bộ nhớ, khoá repo, lịch sử lệnh.

use crate::conf::Conf;
use crate::repos::Repo;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicU16;
use std::sync::{Arc, Mutex};

pub(crate) const GIT_HISTORY_MAX: usize = 40;

/// Một lượt dò symlink trong worktree (xem `files::links_in`).
pub(crate) struct LinkEntry {
    pub root: String,
    pub at: i64,
    pub links: Arc<HashMap<String, String>>,
}

pub(crate) struct Ctx {
    pub tools_dir: PathBuf,
    pub xterm_dir: Option<PathBuf>,
    pub monaco_dir: Option<PathBuf>,
    pub vnkey: Option<PathBuf>,
    pub conf_file: PathBuf,
    pub home: String,
    /// PATH đã ghép `path_extra` lên đầu — dùng cho mọi tiến trình con.
    pub env_path: Option<OsString>,
    pub ssh_command: String,
    pub port: AtomicU16,

    pub conf: Mutex<Conf>,
    /// Danh sách repo đã dò (`gitReposP` của bản gốc); `None` = phải dò lại.
    pub repos: tokio::sync::Mutex<Option<Arc<Vec<Repo>>>>,
    /// Thư mục repo đang chạy lệnh ghi.
    pub busy: Mutex<HashSet<String>>,
    /// Thư mục repo → { cmd, step, of, phase, pct, line } của lệnh đang chạy.
    pub running: Mutex<HashMap<String, Value>>,
    /// { t, repo, wt, title, ok, steps: [{ cmd, code, out }] }
    pub history: Mutex<Vec<Value>>,
    pub git_ver: tokio::sync::OnceCell<(u32, u32)>,
    pub links: Mutex<Vec<LinkEntry>>,
    /// id → { id, dir, cmd, done, ok, progress, error }
    pub clone_jobs: Mutex<Vec<Value>>,
    /// Thư mục đang chờ Claude viết commit message.
    pub suggest_busy: Mutex<HashSet<String>>,
    pub http: std::sync::OnceLock<reqwest::Client>,
    /// Một lượt chụp checkpoint tại một thời điểm (đánh số `n` không trùng).
    pub cp_lock: tokio::sync::Mutex<()>,
    /// Đọc–sửa–ghi bản ghi review không chen nhau.
    pub rec_lock: Mutex<()>,
    pub shutdown: tokio::sync::watch::Sender<bool>,
}

impl Ctx {
    pub fn push_history(&self, entry: Value) {
        let mut h = self.history.lock().unwrap();
        h.insert(0, entry);
        h.truncate(GIT_HISTORY_MAX);
    }

    /// Bỏ danh sách repo đã dò (`gitReposP = null`).
    pub async fn drop_repos(&self) {
        *self.repos.lock().await = None;
    }
}

/// Thư mục nhà (`os.homedir()`).
pub(crate) fn home_dir() -> String {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(key).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| {
        if cfg!(windows) { "C:\\".into() } else { "/".into() }
    })
}

/// PATH có `extra` đứng trước; `None` khi không có gì để ghép.
pub(crate) fn path_with(extra: &[PathBuf]) -> Option<OsString> {
    if extra.is_empty() {
        return None;
    }
    let cur = std::env::var_os("PATH").unwrap_or_default();
    let mut all: Vec<PathBuf> = extra.to_vec();
    all.extend(std::env::split_paths(&cur));
    std::env::join_paths(all).ok()
}
