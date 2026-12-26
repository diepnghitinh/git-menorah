//! Cài đặt theo từng repo (`repoSettings` trong git.json) — phần thêm của bản thiết kế lại
//! (03 mục 5, 05 mục 2). Composer "New agent" đọc mặc định ở đây, Settings › Repositories ghi vào đây.
//!
//! # `GET /api/git/settings?repo=<id>`
//! ```text
//! → { repo: "<id>", dir: "/abs/repo",
//!     global:    { linkNodeModules: bool },                 // khoá `linkNodeModules` cũ của git.json
//!     settings:  { …chỉ các khoá repo này đã lưu… },
//!     effective: { defaultBase: "develop" | null,           // đã lưu, không thì develop (repo gitflow) / nhánh của checkout chính
//!                  branchTemplate: "{kind}/{stamp}_{slug}",
//!                  copyFiles: ["…"],                        // đường dẫn tương đối; `*` khớp trong một đoạn (apps/*/.env)
//!                  linkNodeModules: bool,                   // của repo, không có thì theo `global`
//!                  setupCommand: "", waitForSetup: false, checkCommand: "",
//!                  acceptDefault: "merge" | "pr" | "commit" },
//!     suggest:   { copyFiles: ["…"],                        // tệp môi trường bị gitignore ở checkout chính
//!                  setupCommand: "pnpm install --frozen-lockfile" | "" } }   // theo lockfile ở gốc repo
//! ```
//!
//! # `POST /api/git/settings`
//! ```text
//! { repo: "<id>", settings?: { <khoá>: <giá trị> | null, … }, global?: { linkNodeModules: bool } }
//! → cùng dạng với GET
//! ```
//! Cập nhật từng phần: khoá không gửi thì giữ, gửi `null` thì xoá (về mặc định). Giá trị sai → 400.
//! Server chỉ LƯU `setupCommand`, `waitForSetup`, `checkCommand`, `acceptDefault` — app là bên chạy
//! lệnh setup/check trong terminal của agent; server này không chạy lệnh nào ngoài git.

use crate::ctx::Ctx;
use crate::exec::git;
use crate::guard::bad_part;
use crate::repos::{git_branches, git_target, Repo, Target};
use crate::util::{bail, exists, join, utf16_len, R};
use serde_json::{json, Map, Value};

pub(crate) const DEFAULT_TEMPLATE: &str = "{kind}/{stamp}_{slug}";
const KEYS: [&str; 8] = ["defaultBase", "branchTemplate", "copyFiles", "linkNodeModules", "setupCommand", "waitForSetup", "checkCommand", "acceptDefault"];

/// Mẫu đường dẫn sao chép: tương đối, không `..`, không `.git`; `*` chỉ khớp trong một đoạn.
fn valid_copy_pattern(p: &str) -> bool {
    !p.is_empty() && utf16_len(p) <= 300 && !p.starts_with('/') && !p.split('/').any(bad_part)
}

/// Soát một giá trị cài đặt; `Err` = câu báo cho người dùng.
fn check(key: &str, v: &Value) -> Result<Value, String> {
    match key {
        "defaultBase" => match v.as_str().map(str::trim) {
            Some(s) if !s.is_empty() && utf16_len(s) <= 200 && !s.starts_with('-') && !s.chars().any(|c| c.is_whitespace() || c.is_control()) => Ok(json!(s)),
            _ => Err("defaultBase must be a branch name.".into()),
        },
        "branchTemplate" => match v.as_str().map(str::trim) {
            Some(s) if s.contains("{slug}") && utf16_len(s) <= 200 && !s.starts_with('-') && !s.chars().any(|c| c.is_whitespace() || c.is_control()) => Ok(json!(s)),
            _ => Err("branchTemplate must contain {slug} — e.g. {kind}/{stamp}_{slug}.".into()),
        },
        "copyFiles" => {
            let ok = v.as_array().filter(|a| a.len() <= 50 && a.iter().all(|x| x.as_str().map(valid_copy_pattern).unwrap_or(false)));
            match ok {
                Some(a) => {
                    let mut seen = std::collections::HashSet::new();
                    Ok(Value::Array(a.iter().filter(|x| seen.insert(x.as_str().unwrap_or("").to_string())).cloned().collect()))
                }
                None => Err("copyFiles must be a list of up to 50 paths inside the repository.".into()),
            }
        }
        "linkNodeModules" | "waitForSetup" => match v {
            Value::Bool(_) => Ok(v.clone()),
            _ => Err(format!("{key} must be true or false.")),
        },
        "setupCommand" | "checkCommand" => match v.as_str().map(str::trim) {
            Some(s) if utf16_len(s) <= 2000 && !s.contains('\0') => Ok(json!(s)),
            _ => Err(format!("{key} must be text, at most 2000 characters.")),
        },
        "acceptDefault" => match v.as_str() {
            Some(s @ ("merge" | "pr" | "commit")) => Ok(json!(s)),
            _ => Err("acceptDefault must be merge, pr or commit.".into()),
        },
        _ => Err(format!("Unknown setting: {key}")),
    }
}

/// Cài đặt đọc từ tệp: khoá lạ hay giá trị sai thì bỏ (tệp do người dùng sửa tay được).
pub(crate) fn sanitize(v: &Value) -> Value {
    let mut out = Map::new();
    if let Some(o) = v.as_object() {
        for k in KEYS {
            if let Some(Ok(x)) = o.get(k).map(|x| check(k, x)) {
                out.insert(k.to_string(), x);
            }
        }
    }
    Value::Object(out)
}

/// Khoá của repo trong `repoSettings`: đường dẫn repo như trong danh sách (hoặc đường dẫn thật nếu tệp đã ghi kiểu đó).
fn key_of(ctx: &Ctx, r: &Repo) -> String {
    let c = ctx.conf.lock().unwrap();
    if !c.repo_settings.contains_key(&r.dir) && c.repo_settings.contains_key(&r.real) { r.real.clone() } else { r.dir.clone() }
}

pub(crate) fn stored(ctx: &Ctx, r: &Repo) -> Map<String, Value> {
    let k = key_of(ctx, r);
    ctx.conf.lock().unwrap().repo_settings.get(&k).and_then(Value::as_object).cloned().unwrap_or_default()
}

/// Nối node_modules cho worktree mới? Cài đặt của repo, không có thì theo `linkNodeModules` chung.
pub(crate) fn link_deps_for(ctx: &Ctx, r: &Repo) -> bool {
    match stored(ctx, r).get("linkNodeModules") {
        Some(Value::Bool(b)) => *b,
        _ => ctx.conf.lock().unwrap().link_deps,
    }
}

/// Base mặc định: đã lưu (nếu nhánh còn), không thì develop ở repo gitflow, không thì nhánh của checkout chính.
pub(crate) async fn default_base(ctx: &Ctx, t: &Target) -> Option<String> {
    let br = git_branches(ctx, &t.main_path()).await;
    let has = |n: &str| br.has_local(n) || br.remote.iter().any(|b| b.name == n);
    if let Some(b) = stored(ctx, &t.r).get("defaultBase").and_then(Value::as_str) {
        if has(b) {
            return Some(b.to_string());
        }
    }
    if br.has_local("develop") {
        return Some("develop".into());
    }
    if let Some(b) = br.remote.iter().find(|b| b.name.ends_with("/develop")) {
        return Some(b.name.clone());
    }
    t.wts.main.as_ref().and_then(|m| m.branch.clone())
}

pub(crate) async fn effective(ctx: &Ctx, t: &Target) -> Value {
    let s = stored(ctx, &t.r);
    let text = |k: &str, d: &str| s.get(k).and_then(Value::as_str).unwrap_or(d).to_string();
    json!({
        "defaultBase": default_base(ctx, t).await,
        "branchTemplate": text("branchTemplate", DEFAULT_TEMPLATE),
        "copyFiles": s.get("copyFiles").cloned().unwrap_or_else(|| json!([])),
        "linkNodeModules": link_deps_for(ctx, &t.r),
        "setupCommand": text("setupCommand", ""),
        "waitForSetup": s.get("waitForSetup") == Some(&Value::Bool(true)),
        "checkCommand": text("checkCommand", ""),
        "acceptDefault": text("acceptDefault", "merge"),
    })
}

fn is_env_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    crate::util::re!(r"(?i)^\.env(\.[^/]+)?$").is_match(name) && !crate::util::re!(r"(?i)^\.env\.(example|sample|template|dist)$").is_match(name)
}

/// Tệp bị gitignore ở checkout chính (thư mục bị ignore gộp một dòng, kết thúc bằng `/`).
pub(crate) async fn ignored_files(ctx: &Ctx, dir: &str) -> Vec<String> {
    let r = git(ctx, dir, &["status", "--porcelain", "-z", "--ignored=matching", "--untracked-files=all"], 20000).await;
    if !r.ok {
        return vec![];
    }
    r.out.split('\0').filter_map(|e| e.strip_prefix("!! ")).filter(|p| !p.ends_with('/')).map(str::to_string).collect()
}

async fn suggest(ctx: &Ctx, t: &Target) -> Value {
    let main = t.main_path();
    let copy: Vec<String> = ignored_files(ctx, &main).await.into_iter().filter(|p| is_env_file(p)).take(20).collect();
    let has = |f: &str| exists(&join(&main, f));
    let setup = if has("pnpm-lock.yaml") {
        "pnpm install --frozen-lockfile"
    } else if has("yarn.lock") {
        "yarn install --frozen-lockfile"
    } else if has("bun.lockb") || has("bun.lock") {
        "bun install --frozen-lockfile"
    } else if has("package-lock.json") {
        "npm ci"
    } else {
        ""
    };
    json!({ "copyFiles": copy, "setupCommand": setup })
}

async fn view(ctx: &Ctx, t: &Target) -> Value {
    json!({
        "repo": t.r.id, "dir": t.r.dir,
        "global": { "linkNodeModules": ctx.conf.lock().unwrap().link_deps },
        "settings": stored(ctx, &t.r),
        "effective": effective(ctx, t).await,
        "suggest": suggest(ctx, t).await,
    })
}

pub(crate) async fn settings_get(ctx: &Ctx, q: &Value) -> R<Value> {
    let t = git_target(ctx, &json!({ "repo": q.get("repo").cloned().unwrap_or(Value::Null) })).await?;
    Ok(view(ctx, &t).await)
}

pub(crate) async fn settings_post(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, &json!({ "repo": body.get("repo").cloned().unwrap_or(Value::Null) })).await?;
    // Soát hết trước khi ghi: một giá trị sai thì không đổi gì.
    let mut set: Vec<(String, Option<Value>)> = Vec::new();
    match body.get("settings") {
        None | Some(Value::Null) => {}
        Some(Value::Object(o)) => {
            for (k, v) in o {
                if !KEYS.contains(&k.as_str()) {
                    bail!("Unknown setting: {k}");
                }
                set.push((k.clone(), if v.is_null() { None } else { Some(check(k, v).map_err(crate::util::bad)?) }));
            }
        }
        Some(_) => bail!("settings must be an object."),
    }
    let global = match body.get("global").and_then(|g| g.get("linkNodeModules")) {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => bail!("linkNodeModules must be true or false."),
    };
    let key = key_of(ctx, &t.r);
    {
        let mut c = ctx.conf.lock().unwrap();
        if let Some(g) = global {
            c.link_deps = g;
        }
        if !set.is_empty() {
            let mut cur = c.repo_settings.get(&key).and_then(Value::as_object).cloned().unwrap_or_default();
            for (k, v) in set {
                match v {
                    Some(v) => {
                        cur.insert(k, v);
                    }
                    None => {
                        cur.remove(&k);
                    }
                }
            }
            if cur.is_empty() {
                c.repo_settings.remove(&key);
            } else {
                c.repo_settings.insert(key, Value::Object(cur));
            }
        }
    }
    crate::conf::save(ctx);
    Ok(view(ctx, &t).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_drops_bad_values() {
        let v = sanitize(&json!({
            "defaultBase": "develop", "branchTemplate": "no-slug", "copyFiles": [".env", "../x"],
            "linkNodeModules": "yes", "acceptDefault": "pr", "other": 1,
        }));
        assert_eq!(v, json!({ "defaultBase": "develop", "acceptDefault": "pr" }));
    }

    #[test]
    fn copy_patterns() {
        assert!(valid_copy_pattern("apps/*/.env"));
        assert!(!valid_copy_pattern("/etc/passwd"));
        assert!(!valid_copy_pattern("a/../b"));
        assert!(!valid_copy_pattern(".git/config"));
        assert!(is_env_file("apps/api/.env.local"));
        assert!(!is_env_file(".env.example"));
    }
}
