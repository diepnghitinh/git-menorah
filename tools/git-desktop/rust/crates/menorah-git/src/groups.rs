//! Nhóm project.
//! PO thêm một thư mục: server quét mọi repo bên trong, PO đặt tên nhóm. Danh sách repo chụp
//! lúc thêm (PO bấm Rescan khi clone thêm) — không quét lại mỗi lần tải danh sách. Chỉ đọc
//! thư mục, không chạy lệnh ghi nào; fetch do trang gọi op `fetch` từng repo như Fetch all.

use crate::conf::{kind_of, norm_path, Group};
use crate::ctx::Ctx;
use crate::exec::git_raw;
use crate::repos::{git_list, git_repos};
use crate::util::{bad, bail, basename, exists, join, js_string, now_ms, realpath, truthy, utf16_len, R};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};

const SCAN_DEPTH: usize = 4;
const SCAN_MAX_DIRS: usize = 4000;
const SCAN_MAX_REPOS: usize = 200;
pub(crate) const SCAN_SKIP: [&str; 9] = ["node_modules", "dist", "build", "out", "coverage", "vendor", "target", "Pods", "tmp"];

/// Gần với `localeCompare`: không phân biệt hoa thường trước, rồi mới tới thứ tự mã.
pub(crate) fn locale_cmp(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

/// `Date.now().toString(36)`
pub(crate) fn base36(mut n: i64) -> String {
    if n <= 0 {
        return "0".into();
    }
    let mut s = Vec::new();
    while n > 0 {
        s.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
        n /= 36;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

/// Nhánh đang đứng của một thư mục repo (`gitBranch`), 3 giây.
pub(crate) async fn git_branch(ctx: &Ctx, dir: &str) -> Option<String> {
    let x = crate::exec::Extra { bare: true, pre: &["-C", dir], ..Default::default() };
    let r = git_raw(ctx, &ctx.home, &["rev-parse", "--abbrev-ref", "HEAD"], 3000, None, x).await;
    if !r.ok {
        return None;
    }
    Some(String::from_utf8_lossy(&r.out).trim().to_string())
}

// Repo = thư mục có `.git` là thư mục. `.git` là tệp thì là worktree hoặc submodule — thuộc
// repo cha, không tính riêng. Vẫn đi vào trong repo: repo con có thể nằm ở thư mục bị
// .gitignore. Theo symlink nhưng mỗi thư mục thật chỉ đi một lần, nên vòng symlink không treo.
fn scan_sync(p: &str) -> (Vec<String>, bool) {
    let mut found: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::from([(p.to_string(), 0)]);
    let (mut visited, mut truncated) = (0usize, false);
    while let Some((dir, depth)) = queue.pop_front() {
        let Some(real) = realpath(&dir) else { continue };
        if !seen.insert(real) {
            continue;
        }
        visited += 1;
        if visited > SCAN_MAX_DIRS {
            truncated = true;
            break;
        }
        if std::fs::metadata(join(&dir, ".git")).map(|m| m.is_dir()).unwrap_or(false) {
            found.push(dir.clone());
            if found.len() >= SCAN_MAX_REPOS {
                truncated = true;
                break;
            }
        }
        if depth >= SCAN_DEPTH {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut ents: Vec<(String, std::fs::FileType)> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| Some((e.file_name().to_str()?.to_string(), e.file_type().ok()?)))
            .collect();
        ents.sort_by(|a, b| locale_cmp(&a.0, &b.0));
        for (name, ft) in ents {
            if name.starts_with('.') || SCAN_SKIP.contains(&name.as_str()) {
                continue;
            }
            let c = join(&dir, &name);
            if ft.is_dir() || (ft.is_symlink() && kind_of(&c) == "dir") {
                queue.push_back((c, depth + 1));
            }
        }
    }
    found.sort_by(|a, b| locale_cmp(a, b));
    (found, truncated)
}

pub(crate) async fn scan_repos(p: &str) -> (Vec<String>, bool) {
    let p = p.to_string();
    tokio::task::spawn_blocking(move || scan_sync(&p)).await.unwrap_or_default()
}

fn group_path(ctx: &Ctx, raw: Option<&Value>) -> R<String> {
    // String(raw ?? '').trim()
    let blank = match raw {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    };
    if blank {
        bail!("Enter a folder path.");
    }
    let mut p = norm_path(ctx, raw).map_err(|_| bad("Use an absolute path — start with / or ~/."))?;
    if p.len() > 1 {
        p = p.trim_end_matches('/').to_string();
    }
    if p == "/" {
        bail!("Pick a folder below / — scanning the whole disk is not useful.");
    }
    if kind_of(&p) != "dir" {
        bail!("Folder not found: {p}");
    }
    Ok(p)
}

pub(crate) fn groups_view(ctx: &Ctx) -> Value {
    let c = ctx.conf.lock().unwrap();
    let groups: Vec<Value> = c
        .groups
        .iter()
        .map(|g| {
            let dropped: Vec<&String> = g.dropped.iter().filter(|d| exists(&join(d, ".git"))).collect();
            json!({ "id": g.id, "name": g.name, "path": g.path, "addedAt": g.added_at, "repos": g.repos.len(), "missing": !exists(&g.path), "dropped": dropped })
        })
        .collect();
    json!({ "groups": groups })
}

/// Xem trước: repo tìm thấy + repo nào đã có trong danh sách (không thêm lần nữa).
pub(crate) async fn git_group_scan(ctx: &Ctx, body: &Value) -> R<Value> {
    let p = group_path(ctx, body.get("path"))?;
    let (repos, truncated) = scan_repos(&p).await;
    let mut listed: HashMap<String, String> = HashMap::new();
    let all = git_repos(ctx, false).await;
    {
        let c = ctx.conf.lock().unwrap();
        for r in all.iter() {
            let g = r.group.as_ref().and_then(|id| c.groups.iter().find(|x| &x.id == id));
            listed.insert(r.real.clone(), g.map(|g| g.name.clone()).unwrap_or_else(|| "Other repositories".into()));
        }
    }
    let mut out: Vec<(String, Value)> = Vec::with_capacity(repos.len());
    let mut futs = Vec::with_capacity(repos.len());
    for dir in &repos {
        futs.push(git_branch(ctx, dir));
    }
    let branches = futures_util::future::join_all(futs).await;
    let rows = repos.iter().zip(branches).map(|(dir, branch)| {
        let real = realpath(dir).unwrap_or_else(|| dir.clone());
        let rel = if *dir == p { ".".to_string() } else { dir.get(p.len() + 1..).unwrap_or("").to_string() };
        let row = json!({ "dir": dir, "rel": rel, "label": basename(dir), "branch": branch, "listed": listed.get(&real) });
        (rel, row)
    });
    out.extend(rows);
    out.sort_by(|a, b| locale_cmp(&a.0, &b.0));
    let already = ctx.conf.lock().unwrap().groups.iter().find(|g| g.path == p).map(|g| g.name.clone());
    Ok(json!({
        "path": p, "name": basename(&p), "repos": out.into_iter().map(|x| x.1).collect::<Vec<_>>(), "truncated": truncated,
        "limit": { "depth": SCAN_DEPTH, "repos": SCAN_MAX_REPOS }, "already": already,
    }))
}

fn group_name(ctx: &Ctx, v: Option<&Value>, id: Option<&str>) -> R<String> {
    let raw = match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(o) => o.to_string(),
    };
    let n = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if n.is_empty() {
        bail!("Enter a project name.");
    }
    if utf16_len(&n) > 60 {
        bail!("The project name is too long (60 characters max).");
    }
    let c = ctx.conf.lock().unwrap();
    if let Some(twin) = c.groups.iter().find(|g| Some(g.id.as_str()) != id && g.name.to_lowercase() == n.to_lowercase()) {
        bail!("A project named “{}” already exists.", twin.name);
    }
    Ok(n)
}

// Thêm (path + name), đổi tên (id + name), quét lại (id + rescan), gỡ khỏi danh sách (id +
// remove), gỡ một repo khỏi project (id + drop: thư mục repo; quét lại vẫn bỏ qua nó), thêm
// lại repo đã gỡ (id + restore: thư mục repo).
// Không xoá gì trên đĩa.
pub(crate) async fn git_group_op(ctx: &Ctx, body: &Value) -> R<Value> {
    let gid: String;
    if truthy(body.get("id")) {
        let id = js_string(body.get("id"));
        let find = |c: &crate::conf::Conf| c.groups.iter().position(|x| x.id == id);
        let Some(g) = ({
            let c = ctx.conf.lock().unwrap();
            find(&c).map(|i| c.groups[i].clone())
        }) else {
            bail!("This project is no longer in the list — refresh the page.")
        };
        gid = g.id.clone();
        if truthy(body.get("remove")) {
            ctx.conf.lock().unwrap().groups.retain(|x| x.id != id);
        } else if truthy(body.get("drop")) {
            let d = js_string(body.get("drop"));
            let mut c = ctx.conf.lock().unwrap();
            let Some(i) = find(&c) else { bail!("This project is no longer in the list — refresh the page.") };
            let g = &mut c.groups[i];
            if !g.repos.contains(&d) {
                bail!("This repository is no longer in the project — refresh the page.");
            }
            g.repos.retain(|x| *x != d);
            if !g.dropped.contains(&d) {
                g.dropped.push(d);
            }
        } else if truthy(body.get("restore")) {
            let d = js_string(body.get("restore"));
            if !g.dropped.contains(&d) {
                bail!("This repository was not removed from the project — refresh the page.");
            }
            if !exists(&join(&d, ".git")) {
                bail!("{d} is no longer a git repository.");
            }
            let mut c = ctx.conf.lock().unwrap();
            let Some(i) = find(&c) else { bail!("This project is no longer in the list — refresh the page.") };
            let g = &mut c.groups[i];
            g.dropped.retain(|x| *x != d);
            if !g.repos.contains(&d) {
                g.repos.push(d);
                g.repos.sort_by(|a, b| locale_cmp(a, b));
            }
        } else if truthy(body.get("rescan")) {
            if kind_of(&g.path) != "dir" {
                bail!("Folder not found: {}", g.path);
            }
            let (repos, _) = scan_repos(&g.path).await;
            let mut c = ctx.conf.lock().unwrap();
            if let Some(i) = find(&c) {
                let g = &mut c.groups[i];
                g.repos = repos.into_iter().filter(|d| !g.dropped.contains(d)).collect();
            }
        } else {
            let name = group_name(ctx, body.get("name"), Some(&g.id))?;
            let mut c = ctx.conf.lock().unwrap();
            if let Some(i) = find(&c) {
                c.groups[i].name = name;
            }
        }
    } else {
        let p = group_path(ctx, body.get("path"))?;
        if let Some(dup) = ctx.conf.lock().unwrap().groups.iter().find(|x| x.path == p) {
            bail!("This folder is already in the list as “{}”.", dup.name);
        }
        let name = group_name(ctx, body.get("name"), None)?;
        let (repos, _) = scan_repos(&p).await;
        if repos.is_empty() {
            bail!("No git repositories found in this folder.");
        }
        let now = now_ms();
        gid = format!("p{}", base36(now));
        ctx.conf.lock().unwrap().groups.push(Group { id: gid.clone(), name, path: p, repos, dropped: vec![], added_at: json!(now) });
    }
    crate::conf::save(ctx);
    let list = git_list(ctx, true).await;
    let mut out = groups_view(ctx);
    out["list"] = list;
    out["id"] = if truthy(body.get("remove")) { Value::Null } else { json!(gid) };
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base36_matches_js() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
        assert_eq!(base36(1_700_000_000_000), "loyw3v28");
    }
}
