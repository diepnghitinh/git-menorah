// AI Hub: nhà cung cấp AI + Inference Router — proxy cục bộ cho Claude Code (bản Rust của workspace/ai-hub.cjs).
//
// Claude Code trong app được trỏ ANTHROPIC_BASE_URL về proxy này (127.0.0.1, cổng ngẫu nhiên, đường dẫn có token).
// Proxy chuyển tiếp nguyên vẹn tới gốc thật, chỉ đổi model theo task của từng lượt, và ghi mỗi lượt vào usage.db.

mod agents;
mod catalog;
mod claude_file;
mod db;
mod fsutil;
mod handlers;
mod hub;
mod js;
mod judge;
mod pricing;
mod proxy;
mod route;
mod secrets;
mod store;
mod usage;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

pub use catalog::{RouterDef, TaskDef, ROUTERS};
pub use judge::parse_verdict;
pub use pricing::claude_cost;
pub use route::{advise_body, classify, classify_turn, last_user_prompt, task_prompt, Route, TurnHeaders};
pub use secrets::{provider_secret_name, KeychainStore, MemoryStore, SecretStore, KEYCHAIN_SERVICE};
pub use usage::{Usage, UsageTap};

use hub::Inner;

pub struct Options {
    /// `<userData>/ai-hub`: config.json, usage.db, hooks/, claude-settings-*.json — cùng bố cục với bản Node.
    pub dir: PathBuf,
    pub secrets: Arc<dyn SecretStore>,
    /// Cùng dữ liệu mà callback `projects()` của bản JS trả về.
    pub projects: Arc<dyn Fn() -> Vec<Value> + Send + Sync>,
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
    /// None → `$CLAUDE_CONFIG_DIR` hoặc `~/.claude`; test đưa thư mục tạm.
    pub claude_dir: Option<PathBuf>,
}

#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
}

fn home_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_default()
}

fn is_token(t: &str) -> bool {
    t.len() == 32 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Hub {
    /// = `createHub`: nạp config, mở usage.db, và chạy proxy nếu router đang bật hoặc đã cài vào Claude Code.
    /// Gọi trong runtime tokio nhiều luồng.
    pub async fn start(opts: Options) -> Result<Hub, String> {
        let mut store = store::Store::load(&opts.dir);
        if !is_token(store.proxy_token()) {
            let mut raw = [0u8; 16];
            getrandom::fill(&mut raw).map_err(|e| format!("Cannot generate the proxy token: {e}"))?;
            store::obj_mut(&mut store.cfg, "proxy").insert("token".into(), json!(js::hex(&raw)));
            store.save()?;
        }
        let token = store.proxy_token().to_string();
        let (db, db_error) = match db::Db::open(&opts.dir) {
            Ok(db) => (Some(db), None),
            Err(e) => (None, Some(e)),
        };
        let claude_dir = opts
            .claude_dir
            .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).map(PathBuf::from))
            .unwrap_or_else(|| home_dir().join(".claude"));
        let claude_file = claude_dir.join("settings.json");
        let mut backup_file = claude_file.clone().into_os_string();
        backup_file.push(".git-menorah-backup");
        // Proxy chuyển nguyên vẹn: không tự theo chuyển hướng, không qua proxy hệ thống, không hạn giờ chung
        // (một lượt Claude Code có thể stream rất lâu).
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| format!("Cannot create the HTTP client: {e}"))?;
        let autostart = store.router_flag("enabled") || store.install().is_some() || store.hook().is_some();
        let (verdicts, caught) = Inner::new_caches();
        let inner = Arc::new(Inner {
            hook_file: opts.dir.join("hooks").join("subagent-start.sh"),
            dir: opts.dir,
            secrets: opts.secrets,
            projects: opts.projects,
            log: opts.log,
            claude_file,
            backup_file: PathBuf::from(backup_file),
            token,
            store: Mutex::new(store),
            db,
            db_error,
            proxy: Mutex::new(proxy::ProxyState::default()),
            start_lock: tokio::sync::Mutex::new(()),
            settings_lock: tokio::sync::Mutex::new(()),
            limits: Mutex::new(None),
            verdicts,
            inflight: Mutex::new(Default::default()),
            caught,
            http,
        });
        if autostart {
            proxy::start_proxy(&inner).await;
        }
        Ok(Hub { inner })
    }

    /// Mọi kênh `ws:hub-*`: `channel` là tên bỏ tiền tố `ws:` (vd "hub-state"), `args` là các tham số renderer truyền.
    pub async fn handle(&self, channel: &str, args: Vec<Value>) -> Result<Value, String> {
        handlers::handle(&self.inner, channel, args).await
    }

    /// = `hub.claudeSettings(projectId)`: tệp settings riêng của project, trỏ Claude Code về proxy.
    /// None khi router tắt, proxy chưa chạy hoặc project không hợp lệ.
    pub fn claude_settings(&self, project_id: &str) -> Option<PathBuf> {
        claude_file::settings_for(&self.inner, project_id)
    }

    /// = `hub.stop()`: dừng proxy.
    pub async fn shutdown(&self) {
        proxy::stop_proxy(&self.inner).await;
    }
}
