// Trạng thái chung của AI Hub (thay cho các biến trong closure `createHub` của bản Node)
// và các hàm nhỏ mà proxy, model chấm và các handler cùng dùng.

use std::collections::{HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use hyper::header::HeaderMap;
use serde_json::Value;
use tokio::sync::watch;

use crate::catalog::{self, RouterDef, ANTHROPIC, CAUGHT_MAX, NONE, OUTSIDE, VERDICT_CACHE};
use crate::db::{Db, Turn};
use crate::fsutil;
use crate::js::{as_record, field, js_string, js_string_or_empty, truthy, Obj};
use crate::judge::Verdict;
use crate::proxy::ProxyState;
use crate::secrets::{provider_secret_name, SecretStore};
use crate::store::Store;

pub(crate) type ProjectsFn = Arc<dyn Fn() -> Vec<Value> + Send + Sync>;
pub(crate) type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

/// `Map` của JavaScript dùng làm bộ nhớ đệm: giữ thứ tự chèn, đầy thì bỏ mục cũ nhất.
pub(crate) struct Fifo<V> {
    map: HashMap<String, V>,
    order: VecDeque<String>,
    cap: usize,
}

impl<V: Clone> Fifo<V> {
    pub fn new(cap: usize) -> Fifo<V> {
        Fifo { map: HashMap::new(), order: VecDeque::new(), cap }
    }
    pub fn get(&self, key: &str) -> Option<V> {
        self.map.get(key).cloned()
    }
    pub fn set(&mut self, key: String, value: V) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
        }
        if self.map.len() > self.cap {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

/// Subagent bắt qua hook SubagentStart.
#[derive(Debug, Clone)]
pub(crate) struct Caught {
    pub agent_type: String,
    /// Bản Node cũng chỉ ghi, chưa đọc lại.
    #[allow(dead_code)]
    pub project: String,
}

pub(crate) struct Inner {
    pub dir: PathBuf,
    pub secrets: Arc<dyn SecretStore>,
    pub projects: ProjectsFn,
    pub log: LogFn,
    pub claude_file: PathBuf,
    pub backup_file: PathBuf,
    pub hook_file: PathBuf,
    pub token: String,
    pub store: Mutex<Store>,
    pub db: Option<Db>,
    pub db_error: Option<String>,
    pub proxy: Mutex<ProxyState>,
    /// Hai lần gọi start_proxy chồng nhau: lần sau chờ lần trước xong.
    pub start_lock: tokio::sync::Mutex<()>,
    /// Mỗi lúc chỉ một thao tác đọc-sửa-ghi ~/.claude/settings.json (bản Node một luồng nên tự nhiên đã vậy).
    pub settings_lock: tokio::sync::Mutex<()>,
    /// Hạn mức gói Claude (header anthropic-ratelimit-unified-*) của lượt gần nhất.
    pub limits: Mutex<Option<Value>>,
    /// khóa → kết quả chấm
    pub verdicts: Mutex<Fifo<Verdict>>,
    pub inflight: Mutex<HashMap<String, watch::Receiver<Option<Verdict>>>>,
    /// agent_id → subagent bắt qua hook SubagentStart
    pub caught: Mutex<Fifo<Caught>>,
    pub http: reqwest::Client,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `headerOf`: giá trị đầu của header, đã trim.
pub(crate) fn header_of(headers: &HeaderMap, name: &str) -> String {
    headers.get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).trim().to_string()).unwrap_or_default()
}

/// `path.resolve`: tuyệt đối hóa theo thư mục hiện tại, gỡ `.` và `..`, không đọc symlink.
pub(crate) fn resolve_path(p: &str) -> PathBuf {
    let path = Path::new(p);
    let joined = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

impl Inner {
    pub fn new_caches() -> (Mutex<Fifo<Verdict>>, Mutex<Fifo<Caught>>) {
        (Mutex::new(Fifo::new(VERDICT_CACHE)), Mutex::new(Fifo::new(CAUGHT_MAX)))
    }

    pub fn store(&self) -> MutexGuard<'_, Store> {
        lock(&self.store)
    }

    pub fn log(&self, msg: &str) {
        (self.log)(msg);
    }

    pub fn record(&self, turn: &Turn) {
        if let Some(db) = &self.db {
            db.record(turn);
        }
    }

    pub fn running(&self) -> bool {
        lock(&self.proxy).running.is_some()
    }

    /// Danh sách project của workspace, mỗi project chỉ còn { id, name, cwd }.
    pub fn project_list(&self) -> Vec<Value> {
        let projects = self.projects.clone();
        let list = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| projects())).unwrap_or_default();
        list.iter()
            .map(|p| {
                let mut o = Obj::new();
                for k in ["id", "name", "cwd"] {
                    if let Some(v) = field(Some(p), k) {
                        o.insert(k.to_string(), v.clone());
                    }
                }
                Value::Object(o)
            })
            .collect()
    }

    /// Gốc thật mà proxy chuyển tiếp tới. Không bao giờ là chính proxy (tránh vòng lặp).
    /// Đã cài vào settings.json thì giá trị gốc nằm trong config (tệp lúc này trỏ về chính proxy).
    fn detect_upstream(&self) -> String {
        let installed = {
            let s = self.store();
            s.install().map(|i| js_string_or_empty(i.get("original")))
        };
        let from_settings = match installed {
            Some(original) => original,
            None => fsutil::read_text_opt(&self.claude_file)
                .ok()
                .flatten()
                .and_then(|t| serde_json::from_str::<Value>(t.strip_prefix('\u{feff}').unwrap_or(&t)).ok())
                .map(|json| js_string_or_empty(field(json.get("env"), "ANTHROPIC_BASE_URL")))
                .unwrap_or_default(),
        };
        if !from_settings.is_empty() {
            return from_settings;
        }
        std::env::var("ANTHROPIC_BASE_URL").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| ANTHROPIC.to_string())
    }

    pub fn upstream(&self) -> String {
        let configured = self.store().router_str("upstream").to_string();
        let u = if configured.is_empty() { self.detect_upstream() } else { configured };
        if catalog::is_proxy_url(&u) {
            ANTHROPIC.to_string()
        } else {
            u
        }
    }

    /// Địa chỉ ghi vào ~/.claude/settings.json: Claude Code ngoài app đi qua `/g`.
    pub fn global_url(&self) -> String {
        let port = lock(&self.proxy).port;
        let port = if port != 0 { port.to_string() } else { js_string(field(self.store().cfg.get("proxy"), "port")) };
        format!("http://127.0.0.1:{port}/t/{}/g", self.token)
    }

    /// Khóa API của nhà cung cấp, đọc từ kho khóa ('' = chưa có, hoặc là khóa bản Electron không giải mã được).
    pub async fn key_of(&self, id: &str) -> String {
        if !self.store().has_key(id) {
            return String::new();
        }
        let secrets = self.secrets.clone();
        let name = provider_secret_name(id);
        // Keychain có thể chờ người dùng bấm cho phép: không giữ luồng của runtime.
        tokio::task::spawn_blocking(move || secrets.get(&name)).await.ok().flatten().unwrap_or_default()
    }

    /// Router của project, đọc theo từng lượt: tắt router hoặc chọn "không router" thì phiên đang chạy đi thẳng ngay lượt sau.
    /// Project chưa gán dùng router mặc định; NONE = không router (chuyển sang cấu hình sub agent).
    pub fn router_of(&self, project: Option<&str>) -> Option<&'static RouterDef> {
        let project = project.filter(|p| !p.is_empty())?;
        let s = self.store();
        let r = s.router();
        if !truthy(r.get("enabled")) {
            return None;
        }
        let pick = if project == OUTSIDE { r.get("global") } else { field(r.get("projects"), project) };
        if pick.and_then(Value::as_str) == Some(NONE) {
            return None;
        }
        let id = if truthy(pick) { pick } else { r.get("default") };
        catalog::find_router(id.and_then(Value::as_str)?)
    }

    /// Sub agent đặt tên trong project trùng tên subagent của lượt (không phân biệt hoa thường). Router tắt thì không khớp.
    pub fn named_agent(&self, project: Option<&str>, name: Option<&str>) -> Option<NamedAgent> {
        let project = project.filter(|p| !p.is_empty())?;
        let name = name.filter(|n| !n.is_empty())?.to_lowercase();
        let s = self.store();
        let r = s.router();
        if !truthy(r.get("enabled")) {
            return None;
        }
        let list = field(r.get("agents"), project)?.as_array()?;
        list.iter().find_map(|a| {
            let n = as_record(Some(a))?.get("name")?.as_str()?;
            (n.to_lowercase() == name).then(|| NamedAgent {
                name: n.to_string(),
                claude: a.get("claude").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_string),
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NamedAgent {
    pub name: String,
    pub claude: Option<String>,
}

/// `baseOf`: gốc API của nhà cung cấp (máy chủ tự dựng thì theo gốc người dùng đặt).
pub(crate) fn base_of(store: &Store, id: &str) -> String {
    let Some(def) = catalog::provider_def(id) else { return String::new() };
    if def.server {
        let stored = store.provider(id).and_then(|p| p.get("base"));
        if truthy(stored) {
            return js_string(stored);
        }
    }
    def.base.to_string()
}

/// Dùng được: đã thêm, có gốc API, có khóa (máy chủ tự dựng thì khóa tùy chọn).
/// Khóa bản Electron mã hóa (safeStorage) không đọc được ở đây nên không tính là có khóa.
pub(crate) fn ready(store: &Store, id: &str) -> bool {
    let Some(def) = catalog::provider_def(id) else { return false };
    let added = truthy(store.provider(id).and_then(|p| p.get("addedAt")));
    added && !base_of(store, id).is_empty() && (store.has_key(id) || def.server)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_keeps_insertion_order_like_a_js_map() {
        let mut f: Fifo<u32> = Fifo::new(2);
        f.set("a".into(), 1);
        f.set("b".into(), 2);
        f.set("a".into(), 3); // đã có: giữ chỗ cũ, chỉ đổi giá trị
        assert_eq!(f.get("a"), Some(3));
        f.set("c".into(), 4); // đầy: bỏ mục chèn sớm nhất
        assert_eq!(f.get("a"), None);
        assert_eq!(f.get("b"), Some(2));
        assert_eq!(f.len(), 2);
        f.clear();
        assert_eq!(f.get("b"), None);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_is_lexical() {
        assert_eq!(resolve_path("/a/b/../c/./d/"), PathBuf::from("/a/c/d"));
        assert!(resolve_path("x").is_absolute());
    }
}
