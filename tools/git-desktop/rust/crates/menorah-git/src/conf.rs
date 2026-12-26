//! Cấu hình: `~/.config/gitmenorah/git.json` (đổi chỗ bằng `GITMENORAH_CONF=<file>`).
//!
//! ```text
//! { extra: [repo dir], groups: [{ id, name, path, repos, dropped, addedAt }], linkNodeModules,
//!   accounts: [{ id, service, host, username, email, name, protocol, addedAt }], cloneDir,
//!   repoSettings: { "<repo dir>": { defaultBase, branchTemplate, copyFiles, linkNodeModules,
//!                                   setupCommand, waitForSetup, checkCommand, acceptDefault } } }
//! ```
//! `linkNodeModules`: worktree mới được nối symlink tới node_modules của cây chính (mọi thư mục
//! có package.json đã theo dõi). Mặc định tắt — npm install trong worktree sẽ ghi vào gói của cây chính.
//! `repoSettings` (phần thêm của bản thiết kế lại) — xem `settings.rs`.

use crate::ctx::Ctx;
use crate::util::{bad, is_abs, resolve, R};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub(crate) struct Group {
    pub id: String,
    pub name: String,
    pub path: String,
    pub repos: Vec<String>,
    pub dropped: Vec<String>,
    pub added_at: Value,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Conf {
    pub extra: Vec<String>,
    pub groups: Vec<Group>,
    pub link_deps: bool,
    pub accounts: Vec<Value>,
    /// Thư mục clone gần nhất.
    pub clone_dir: Option<String>,
    pub repo_settings: Map<String, Value>,
}

fn abs_dirs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).filter(|d| is_abs(d)).map(str::to_string).collect())
        .unwrap_or_default()
}

/// `Number(v) || 0`, giữ số nguyên khi có thể.
fn num_or_zero(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Number(n)) => Value::Number(n.clone()),
        Some(Value::String(s)) => match s.trim().parse::<f64>() {
            Ok(f) if f.is_finite() && f != 0.0 => {
                if f.fract() == 0.0 { json!(f as i64) } else { json!(f) }
            }
            _ => json!(0),
        },
        _ => json!(0),
    }
}

pub(crate) fn conf_file(opt: Option<PathBuf>, home: &str) -> PathBuf {
    if let Some(p) = opt {
        return p;
    }
    match std::env::var("GITMENORAH_CONF") {
        Ok(p) if !p.is_empty() => PathBuf::from(p),
        _ => PathBuf::from(home).join(".config").join("gitmenorah").join("git.json"),
    }
}

/// Đọc tệp cấu hình; tệp thiếu hoặc hỏng → cấu hình rỗng (như bản gốc).
pub(crate) fn load(path: &std::path::Path) -> Conf {
    let mut conf = Conf::default();
    let Ok(text) = std::fs::read_to_string(path) else { return conf };
    let Ok(c) = serde_json::from_str::<Value>(&text) else { return conf };
    if !c.is_object() {
        return conf;
    }
    conf.extra = abs_dirs(c.get("extra"));
    if let Some(gs) = c.get("groups").and_then(Value::as_array) {
        for g in gs {
            let (Some(id), Some(name), Some(path)) = (
                g.get("id").and_then(Value::as_str),
                g.get("name").and_then(Value::as_str),
                g.get("path").and_then(Value::as_str),
            ) else { continue };
            if !is_abs(path) {
                continue;
            }
            conf.groups.push(Group {
                id: id.into(),
                name: name.into(),
                path: path.into(),
                added_at: num_or_zero(g.get("addedAt")),
                repos: abs_dirs(g.get("repos")),
                dropped: abs_dirs(g.get("dropped")),
            });
        }
    }
    conf.link_deps = c.get("linkNodeModules") == Some(&Value::Bool(true));
    if let Some(acc) = c.get("accounts").and_then(Value::as_array) {
        conf.accounts = acc.iter().filter(|a| crate::accounts::valid_account(a)).cloned().collect();
    }
    if let Some(d) = c.get("cloneDir").and_then(Value::as_str) {
        if is_abs(d) {
            conf.clone_dir = Some(d.to_string());
        }
    }
    if let Some(rs) = c.get("repoSettings").and_then(Value::as_object) {
        for (k, v) in rs {
            if is_abs(k) && v.is_object() {
                conf.repo_settings.insert(k.clone(), crate::settings::sanitize(v));
            }
        }
    }
    conf
}

impl Conf {
    pub fn groups_json(&self) -> Vec<Value> {
        self.groups
            .iter()
            .map(|g| json!({ "id": g.id, "name": g.name, "path": g.path, "addedAt": g.added_at, "repos": g.repos, "dropped": g.dropped }))
            .collect()
    }

    fn to_json(&self) -> Value {
        let mut o = json!({
            "extra": self.extra,
            "groups": self.groups_json(),
            "linkNodeModules": self.link_deps,
            "accounts": self.accounts,
            "cloneDir": self.clone_dir,
        });
        // Chỉ ghi khi có — tệp của người chưa dùng phần mới giữ nguyên dạng cũ.
        if !self.repo_settings.is_empty() {
            o["repoSettings"] = Value::Object(self.repo_settings.clone());
        }
        o
    }
}

/// Ghi cấu hình ra đĩa. Lỗi ghi chỉ in ra stderr, không ném (như bản gốc).
pub(crate) fn save(ctx: &Ctx) {
    let text = {
        let c = ctx.conf.lock().unwrap();
        serde_json::to_string_pretty(&c.to_json()).unwrap_or_default() + "\n"
    };
    if let Err(e) = crate::util::write_atomic(&ctx.conf_file, text.as_bytes()) {
        eprintln!("Could not write {}: {}", ctx.conf_file.display(), e);
    }
}

/// Đường dẫn người dùng gõ: bỏ nháy bao quanh, mở `~`, bắt buộc tuyệt đối.
pub(crate) fn norm_path(ctx: &Ctx, p: Option<&Value>) -> R<String> {
    let raw = match p {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(v) => v.to_string(),
    };
    let mut s = raw.trim().to_string();
    // /^(['"])(.*)\1$/ — cùng một loại nháy ở hai đầu, bên trong không xuống dòng.
    if s.len() >= 2 {
        let first = s.chars().next().unwrap();
        if (first == '\'' || first == '"') && s.ends_with(first) && !s[1..s.len() - 1].contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
            s = s[1..s.len() - 1].to_string();
        }
    }
    if s == "~" || s.starts_with("~/") {
        s = format!("{}{}", ctx.home, &s[1..]);
    }
    if s.is_empty() {
        return Err(bad("Enter a path."));
    }
    if !is_abs(&s) {
        return Err(bad("Use an absolute path — start with / or ~/."));
    }
    Ok(resolve(&s))
}

/// 'dir' | 'file' | 'broken' (symlink trỏ vào chỗ không còn) | 'missing'
pub(crate) fn kind_of(p: &str) -> &'static str {
    match std::fs::symlink_metadata(p) {
        Ok(l) if !l.file_type().is_symlink() => if l.is_dir() { "dir" } else { "file" },
        Ok(_) => match std::fs::metadata(p) {
            Ok(m) => if m.is_dir() { "dir" } else { "file" },
            Err(_) => "broken",
        },
        Err(_) => "missing",
    }
}
