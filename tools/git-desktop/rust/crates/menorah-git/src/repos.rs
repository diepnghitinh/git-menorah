//! Repo, worktree, trạng thái: danh sách repo server tự đọc — request không mang đường dẫn.
//! Repo = repo của các nhóm project + repo người dùng tự thêm (lưu ở git.json).

use crate::ctx::Ctx;
use crate::exec::{git, git_lines, git_out, T_DEFAULT};
use crate::guard::{is_protected, is_secret};
use crate::util::{bad, basename, exists, hide_cred, join, re, realpath, truthy, R};
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub(crate) struct Repo {
    pub id: String,
    pub dir: String,
    pub label: String,
    pub group: Option<String>,
    pub extra: bool,
    pub real: String,
    pub origin: String,
    pub gitflow: bool,
    pub read_only: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Wt {
    pub path: String,
    pub branch: Option<String>,
    pub detached: bool,
    pub prunable: bool,
    pub locked: bool,
    pub rel: String,
    pub created: i64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Wts {
    pub main: Option<Wt>,
    pub extra: Vec<Wt>,
}

pub(crate) struct Target {
    pub r: Repo,
    pub dir: String,
    pub wt: String,
    pub wts: Wts,
}

impl Target {
    pub fn main_path(&self) -> String {
        self.wts.main.as_ref().map(|m| m.path.clone()).unwrap_or_else(|| self.r.real.clone())
    }
}

async fn discover_repos(ctx: &Ctx) -> Vec<Repo> {
    let mut cands: Vec<Repo> = Vec::new();
    {
        let c = ctx.conf.lock().unwrap();
        for g in &c.groups {
            for dir in &g.repos {
                cands.push(Repo { dir: dir.clone(), label: basename(dir), group: Some(g.id.clone()), ..Default::default() });
            }
        }
        for dir in &c.extra {
            cands.push(Repo { dir: dir.clone(), label: basename(dir), extra: true, ..Default::default() });
        }
    }
    let mut seen = HashSet::new();
    let mut out: Vec<Repo> = Vec::new();
    for mut c in cands {
        if !exists(&join(&c.dir, ".git")) {
            continue;
        }
        let Some(real) = realpath(&c.dir) else { continue };
        if !seen.insert(real.clone()) {
            continue;
        }
        c.real = real;
        c.origin = git_out(ctx, &c.dir, &["config", "--get", "remote.origin.url"], 3000).await;
        c.gitflow = has_develop(ctx, &c.dir).await;
        out.push(c);
    }
    // Bản clone phụ trỏ cùng origin với repo chính: push từ đó dễ đè nhánh chung. Chỉ cho xem
    // và fetch. Bản chính = bản có tên thư mục trùng tên repo trên remote; không bản nào trùng
    // thì lấy bản đứng trước trong danh sách.
    let remote_name = |u: &str| -> String {
        let t = re!(r"\.git/?$").replace(u, "");
        t.rsplit(['/', ':']).next().unwrap_or("").to_string()
    };
    for i in 0..out.len() {
        if out[i].origin.is_empty() {
            continue;
        }
        let same: Vec<usize> = (0..out.len()).filter(|&j| out[j].origin == out[i].origin).collect();
        if same.len() < 2 {
            continue;
        }
        let want = remote_name(&out[i].origin);
        let main = same.iter().copied().find(|&j| basename(&out[j].dir) == want).unwrap_or(same[0]);
        if main != i {
            let l = out[main].label.clone();
            out[i].read_only = Some(format!("Secondary clone with the same origin as {l} — view and fetch only; run write commands in {l}."));
        }
    }
    let mut ids: HashMap<String, u32> = HashMap::new();
    for r in &mut out {
        let base: String = r.label.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '-' }).collect();
        let n = ids.entry(base.clone()).or_insert(0);
        *n += 1;
        r.id = if *n > 1 { format!("{base}-{n}") } else { base };
    }
    out
}

// Repo theo gitflow (có nhánh develop ở máy hoặc trên remote): main/master/staging/prod chỉ
// nhận thay đổi qua pull request. Repo không có develop (trunk-based) commit thẳng được.
pub(crate) async fn has_develop(ctx: &Ctx, dir: &str) -> bool {
    !git_out(ctx, dir, &["for-each-ref", "--count=1", "--format=%(refname)", "refs/heads/develop", "refs/remotes/*/develop"], 3000)
        .await
        .is_empty()
}

pub(crate) async fn git_repos(ctx: &Ctx, refresh: bool) -> Arc<Vec<Repo>> {
    let mut slot = ctx.repos.lock().await;
    if refresh || slot.is_none() {
        *slot = Some(Arc::new(discover_repos(ctx).await));
    }
    slot.as_ref().unwrap().clone()
}

fn created_ms(paths: [&str; 2]) -> i64 {
    let sts: Vec<Option<std::fs::Metadata>> = paths.iter().map(|p| std::fs::metadata(p).ok()).collect();
    let ms = |t: std::io::Result<std::time::SystemTime>| -> Option<f64> {
        t.ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs_f64() * 1000.0).filter(|v| *v > 0.0)
    };
    let birth = sts.iter().find_map(|s| s.as_ref().and_then(|m| ms(m.created())));
    let ctime = || -> Option<f64> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            sts.iter().find_map(|s| s.as_ref().map(|m| m.ctime() as f64 * 1000.0 + m.ctime_nsec() as f64 / 1e6).filter(|v| *v > 0.0))
        }
        #[cfg(not(unix))]
        {
            sts.iter().find_map(|s| s.as_ref().and_then(|m| ms(m.modified())))
        }
    };
    birth.or_else(ctime).unwrap_or(0.0).round() as i64
}

pub(crate) async fn worktrees_of(ctx: &Ctx, dir: &str) -> Wts {
    let mut list: Vec<Wt> = Vec::new();
    for ln in git_lines(ctx, dir, &["worktree", "list", "--porcelain"]).await {
        if let Some(p) = ln.strip_prefix("worktree ") {
            list.push(Wt { path: p.to_string(), ..Default::default() });
        } else if let Some(cur) = list.last_mut() {
            if let Some(b) = ln.strip_prefix("branch ") {
                cur.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if ln == "detached" {
                cur.detached = true;
            } else if ln.starts_with("prunable") {
                cur.prunable = true;
            } else if ln.starts_with("locked") {
                cur.locked = true;
            }
        }
    }
    // Mục đầu là cây chính. Còn lại đặt tên theo đường dẫn tương đối (`.worktrees/<tên>`).
    let mut main = if list.is_empty() { None } else { Some(list.remove(0)) };
    let base = main.as_ref().map(|m| m.path.clone()).unwrap_or_else(|| dir.to_string());
    let mut extra: Vec<Wt> = list.into_iter().filter(|w| !w.prunable).collect();
    // Lúc tạo = lúc `git worktree add` ghi tệp .git của worktree; cây chính = lúc clone (thư mục .git).
    // Không đọc được .git thì lấy lúc tạo thư mục worktree. FS không có birthtime thì lùi về ctime.
    for w in main.iter_mut().chain(extra.iter_mut()) {
        w.created = created_ms([&join(&w.path, ".git"), &w.path]);
    }
    for w in &mut extra {
        w.rel = rel_to(&base, &w.path);
    }
    Wts { main: main.take(), extra }
}

pub(crate) fn rel_to(base: &str, p: &str) -> String {
    match p.strip_prefix(base) {
        Some(rest) if rest.starts_with('/') => rest[1..].to_string(),
        _ => p.to_string(),
    }
}

/// Tìm repo trong danh sách server tự đọc: theo id, hoặc theo đường dẫn tuyệt đối của chính
/// repo đó (app desktop chưa có id thì gửi đường dẫn). Đường dẫn ngoài danh sách không bao giờ
/// khớp — request vẫn không chỉ được thư mục tuỳ ý. Id chỉ gồm chữ, số, `_.-` nên không lẫn.
pub(crate) fn find_repo(repos: &[Repo], key: Option<&Value>) -> Option<Repo> {
    let key = key.and_then(Value::as_str).filter(|s| !s.is_empty())?;
    if let Some(r) = repos.iter().find(|x| x.id == key) {
        return Some(r.clone());
    }
    if !std::path::Path::new(key).is_absolute() {
        return None;
    }
    let trimmed = key.trim_end_matches(['/', '\\']);
    if let Some(r) = repos.iter().find(|x| x.dir == key || x.real == key || x.dir == trimmed || x.real == trimmed) {
        return Some(r.clone());
    }
    let real = realpath(key)?;
    repos.iter().find(|x| x.real == real).cloned()
}

/// `agent-wt` và `checkpoint`: app desktop gửi kèm `path` (đường dẫn repo) bên cạnh `repo`.
/// Có `path` thì `path` quyết định, kể cả khi `repo` cũng khớp: id đặt theo tên thư mục
/// (`api`, `api-2`…) nên hai project có repo con trùng tên sẽ đổi id cho nhau khi danh sách đổi,
/// và một id cũ trỏ sang repo của project khác. `path` không có trong danh sách thì báo lỗi ở
/// `git_target`, không lùi về id.
pub(crate) fn repo_key(body: &Value) -> Value {
    match body.get("path") {
        Some(Value::String(p)) if !p.is_empty() => json!(p),
        _ => body.get("repo").cloned().unwrap_or(Value::Null),
    }
}

/// Chọn repo + worktree từ request. `wt` là đường dẫn tương đối lấy từ `worktree list`.
pub(crate) async fn git_target(ctx: &Ctx, body: &Value) -> R<Target> {
    let repos = git_repos(ctx, false).await;
    let r = find_repo(&repos, body.get("repo")).ok_or_else(|| bad("Repository not found — click Refresh."))?;
    let wts = worktrees_of(ctx, &r.dir).await;
    // Đường dẫn thật (git in đường dẫn thật trong `worktree list`, `%(worktreepath)`).
    let mut dir = wts.main.as_ref().map(|m| m.path.clone()).unwrap_or_else(|| r.real.clone());
    let mut wt = String::new();
    if truthy(body.get("wt")) {
        let want = body.get("wt").and_then(Value::as_str);
        let w = want.and_then(|s| wts.extra.iter().find(|x| x.rel == s));
        match w {
            Some(w) => {
                dir = w.path.clone();
                wt = w.rel.clone();
            }
            None => {
                let shown = want.map(str::to_string).unwrap_or_else(|| body["wt"].to_string());
                return Err(bad(format!("Worktree {shown} not found.")));
            }
        }
    }
    Ok(Target { r, dir, wt, wts })
}

/// Thư mục gốc của repo và các worktree của nó (đường dẫn thật), kèm `wt` dùng trong request.
async fn roots_of(ctx: &Ctx, r: &Repo) -> (String, Vec<(String, String)>) {
    let wts = worktrees_of(ctx, &r.dir).await;
    let main = wts.main.as_ref().map(|m| m.path.clone()).unwrap_or_else(|| r.real.clone());
    let mut roots = vec![(main, String::new())];
    roots.extend(wts.extra.into_iter().map(|w| (w.path, w.rel)));
    (r.id.clone(), roots.into_iter().filter_map(|(p, wt)| realpath(&p).map(|p| (p, wt))).collect())
}

/// `GET /api/git/locate?path=<đường dẫn tuyệt đối>`: tệp nằm ở repo / worktree nào trong danh sách
/// server tự đọc → `{ repo, wt, path }` (`wt` rỗng = cây chính, `path` tương đối, dấu `/`), để trang
/// mở nó qua `/git-view/`. Ngoài mọi repo, trong `.git`, tệp bí mật hay không có thì trả `{}` — người
/// gọi tự mở theo cách khác. Nhiều gốc cùng chứa (worktree nằm trong `.worktrees/` của cây chính):
/// gốc dài nhất thắng.
pub(crate) async fn git_locate(ctx: &Ctx, q: &Value) -> R<Value> {
    let p = q.get("path").and_then(Value::as_str).unwrap_or("");
    if !std::path::Path::new(p).is_absolute() || p.contains('\0') {
        return Err(bad("Invalid path."));
    }
    let Some(real) = realpath(p).filter(|r| std::path::Path::new(r).is_file()) else { return Ok(json!({})) };
    let repos = git_repos(ctx, false).await;
    let mut futs = Vec::with_capacity(repos.len());
    for r in repos.iter() {
        futs.push(roots_of(ctx, r));
    }
    let mut best: Option<(usize, String, String, String)> = None;
    for (id, roots) in join_all(futs).await {
        for (root, wt) in roots {
            let Some(rel) = crate::util::rel_inside(&real, &root) else { continue };
            if best.as_ref().map_or(true, |b| root.len() > b.0) {
                best = Some((root.len(), id.clone(), wt, rel));
            }
        }
    }
    let Some((_, repo, wt, rel)) = best else { return Ok(json!({})) };
    let rel = rel.replace(crate::util::SEP, "/");
    if rel.split('/').any(|s| s == ".git") || is_secret(&rel) {
        return Ok(json!({}));
    }
    Ok(json!({ "repo": repo, "wt": wt, "path": rel }))
}

#[derive(Debug, Clone, Default)]
pub(crate) struct StFile {
    pub xy: String,
    pub path: String,
    pub orig: Option<String>,
    pub secret: bool,
}

impl StFile {
    pub fn to_json(&self) -> Value {
        let mut o = json!({ "xy": self.xy, "path": self.path });
        if let Some(orig) = &self.orig {
            o["orig"] = json!(orig);
        }
        if self.secret {
            o["secret"] = json!(true);
        }
        o
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Status {
    pub error: Option<String>,
    pub branch: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: i64,
    pub behind: i64,
    pub files: Vec<StFile>,
    pub staged: i64,
    pub unstaged: i64,
    pub untracked: i64,
    pub conflicts: i64,
    pub oid: Option<String>,
    pub tracked: i64,
    pub op: Option<&'static str>,
    pub files_total: usize,
}

impl Status {
    pub fn to_json(&self) -> Value {
        if let Some(e) = &self.error {
            return json!({ "error": e });
        }
        let mut o = json!({
            "branch": self.branch, "detached": self.detached, "upstream": self.upstream,
            "ahead": self.ahead, "behind": self.behind,
            "files": self.files.iter().map(StFile::to_json).collect::<Vec<_>>(),
            "staged": self.staged, "unstaged": self.unstaged, "untracked": self.untracked, "conflicts": self.conflicts,
        });
        if let Some(oid) = &self.oid {
            o["oid"] = json!(oid);
        }
        o["tracked"] = json!(self.tracked);
        o["op"] = json!(self.op);
        o["filesTotal"] = json!(self.files_total);
        o
    }

    /// Bản gọn cho trang tổng quan.
    pub fn slim(&self) -> Value {
        if let Some(e) = &self.error {
            return json!({ "error": e });
        }
        json!({
            "branch": self.branch, "detached": self.detached, "upstream": self.upstream, "ahead": self.ahead, "behind": self.behind,
            "tracked": self.tracked, "untracked": self.untracked, "conflicts": self.conflicts, "op": self.op, "files": self.files_total,
        })
    }
}

/// Thao tác đang dở trong thư mục git `gd` (rebase, merge, cherry-pick, revert).
pub(crate) fn op_in(gd: &str) -> Option<&'static str> {
    if gd.is_empty() {
        None
    } else if exists(&join(gd, "rebase-merge")) || exists(&join(gd, "rebase-apply")) {
        Some("rebase")
    } else if exists(&join(gd, "MERGE_HEAD")) {
        Some("merge")
    } else if exists(&join(gd, "CHERRY_PICK_HEAD")) {
        Some("cherry-pick")
    } else if exists(&join(gd, "REVERT_HEAD")) {
        Some("revert")
    } else {
        None
    }
}

/// `untracked`: 'normal' gom thư mục mới thành một dòng (đủ cho danh sách repo); 'all' liệt
/// kê từng tệp để stage và xem diff từng tệp.
pub(crate) async fn git_status(ctx: &Ctx, dir: &str, untracked: &str, cap: usize) -> Status {
    let st = git(ctx, dir, &["status", "--porcelain=v2", "--branch", &format!("--untracked-files={untracked}")], 10000).await;
    if !st.ok {
        let msg = hide_cred((if st.err.is_empty() { &st.out } else { &st.err }).trim());
        return Status { error: Some(if msg.is_empty() { "git status failed".into() } else { msg }), ..Default::default() };
    }
    let mut s = Status::default();
    for ln in st.out.split('\n') {
        if ln.is_empty() {
            continue;
        }
        if let Some(h) = ln.strip_prefix("# branch.head ") {
            s.detached = h == "(detached)";
            s.branch = if s.detached { None } else { Some(h.to_string()) };
        } else if let Some(o) = ln.strip_prefix("# branch.oid ") {
            s.oid = Some(o.to_string());
        } else if let Some(u) = ln.strip_prefix("# branch.upstream ") {
            s.upstream = Some(u.to_string());
        } else if ln.starts_with("# branch.ab ") {
            if let Some(m) = re!(r"\+(\d+) -(\d+)").captures(ln) {
                s.ahead = m[1].parse().unwrap_or(0);
                s.behind = m[2].parse().unwrap_or(0);
            }
        } else if ln.starts_with('1') || ln.starts_with('2') {
            let f: Vec<&str> = ln.split(' ').collect();
            let xy = f.get(1).copied().unwrap_or("..").to_string();
            // Dạng 2 (đổi tên): "<đường dẫn>\t<đường dẫn cũ>" nằm sau 9 trường.
            let skip = if ln.starts_with('1') { 8 } else { 9 };
            let rest = f.iter().skip(skip).copied().collect::<Vec<_>>().join(" ");
            let mut it = rest.split('\t');
            let path = it.next().unwrap_or("").to_string();
            let orig = it.next().filter(|o| !o.is_empty()).map(str::to_string);
            let b = xy.as_bytes();
            if b.first() != Some(&b'.') {
                s.staged += 1;
            }
            if b.get(1) != Some(&b'.') {
                s.unstaged += 1;
            }
            s.files.push(StFile { xy, path, orig, secret: false });
        } else if ln.starts_with('u') {
            s.conflicts += 1;
            let path = ln.split(' ').skip(10).collect::<Vec<_>>().join(" ");
            s.files.push(StFile { xy: "UU".into(), path, orig: None, secret: false });
        } else if ln.starts_with('?') {
            s.untracked += 1;
            s.files.push(StFile { xy: "??".into(), path: ln.get(2..).unwrap_or("").to_string(), orig: None, secret: false });
        }
    }
    s.tracked = s.staged + s.unstaged + s.conflicts;
    let gd = git_out(ctx, dir, &["rev-parse", "--absolute-git-dir"], 3000).await;
    s.op = op_in(&gd);
    s.files_total = s.files.len();
    s.files.truncate(cap);
    s
}

pub(crate) async fn fetched_at(ctx: &Ctx, dir: &str) -> Value {
    let common = git_out(ctx, dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"], 3000).await;
    // fetch hỏng git vẫn ghi lại FETCH_HEAD rỗng — không tính là đã fetch
    match std::fs::metadata(join(&common, "FETCH_HEAD")) {
        Ok(st) if st.len() > 0 => st
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| json!(d.as_secs_f64() * 1000.0))
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

async fn list_row(ctx: &Ctx, r: &Repo) -> Value {
    // Tên và thư mục project chứa repo: một project có nhiều repo con, tên thư mục không đủ để phân biệt.
    let (group_name, group_path) = r
        .group
        .as_ref()
        .and_then(|id| ctx.conf.lock().unwrap().groups.iter().find(|g| &g.id == id).map(|g| (g.name.clone(), g.path.clone())))
        .unzip();
    let (s, wts, fetched) = tokio::join!(git_status(ctx, &r.dir, "normal", 300), worktrees_of(ctx, &r.dir), fetched_at(ctx, &r.dir));
    json!({
        "id": r.id, "label": r.label, "dir": r.dir, "real": r.real, "gitflow": r.gitflow, "readOnly": r.read_only,
        "extra": r.extra, "group": r.group, "groupName": group_name, "groupPath": group_path,
        "status": s.to_json(), "fetchedAt": fetched,
        "worktrees": wts.extra.iter().map(|w| json!({ "rel": w.rel, "branch": w.branch, "detached": w.detached })).collect::<Vec<_>>(),
    })
}

pub(crate) async fn git_list(ctx: &Ctx, refresh: bool) -> Value {
    let repos = git_repos(ctx, refresh).await;
    // Vòng lặp thường thay cho closure trả future: closure nhận tham chiếu làm trình biên dịch
    // không chứng minh được future là Send khi handler chạy trong tokio::spawn.
    let mut futs = Vec::with_capacity(repos.len());
    for r in repos.iter() {
        futs.push(list_row(ctx, r));
    }
    Value::Array(join_all(futs).await)
}

pub(crate) async fn git_remotes(ctx: &Ctx, dir: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    git_lines(ctx, dir, &["remote"]).await.into_iter().filter(|r| seen.insert(r.clone())).collect()
}

#[derive(Debug, Clone, Default)]
pub(crate) struct LocalBranch {
    pub name: String,
    pub upstream: String,
    pub track: String,
    pub when: String,
    pub wt_path: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RemoteBranch {
    pub name: String,
    pub when: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Branches {
    pub local: Vec<LocalBranch>,
    pub remote: Vec<RemoteBranch>,
    pub remotes: Vec<String>,
}

impl Branches {
    pub fn to_json(&self) -> Value {
        json!({
            "local": self.local.iter().map(|b| json!({ "name": b.name, "upstream": b.upstream, "track": b.track, "when": b.when, "wtPath": b.wt_path })).collect::<Vec<_>>(),
            "remote": self.remote.iter().map(|b| json!({ "name": b.name, "when": b.when, "sym": "" })).collect::<Vec<_>>(),
            "remotes": self.remotes,
        })
    }
    pub fn has_local(&self, name: &str) -> bool {
        self.local.iter().any(|b| b.name == name)
    }
    pub fn local(&self, name: &str) -> Option<&LocalBranch> {
        self.local.iter().find(|b| b.name == name)
    }
}

pub(crate) async fn git_branches(ctx: &Ctx, dir: &str) -> Branches {
    let local = git_lines(ctx, dir, &["for-each-ref", "refs/heads", "--sort=-committerdate",
        "--format=%(refname:short)%09%(upstream:short)%09%(upstream:track)%09%(committerdate:unix)%09%(worktreepath)"])
        .await
        .iter()
        .map(|ln| {
            let mut f = ln.split('\t').map(str::to_string);
            LocalBranch {
                name: f.next().unwrap_or_default(),
                upstream: f.next().unwrap_or_default(),
                track: f.next().unwrap_or_default(),
                when: f.next().unwrap_or_default(),
                wt_path: f.next().unwrap_or_default(),
            }
        })
        .collect();
    let remote = git_lines(ctx, dir, &["for-each-ref", "refs/remotes", "--sort=-committerdate", "--count=400",
        "--format=%(refname:short)%09%(committerdate:unix)%09%(symref)"])
        .await
        .iter()
        .filter_map(|ln| {
            let f: Vec<&str> = ln.split('\t').collect();
            let (name, when, sym) = (f.first().copied().unwrap_or(""), f.get(1).copied().unwrap_or(""), f.get(2).copied().unwrap_or(""));
            (sym.is_empty() && !name.ends_with("/HEAD") && name.contains('/')).then(|| RemoteBranch { name: name.into(), when: when.into() })
        })
        .collect();
    Branches { local, remote, remotes: git_remotes(ctx, dir).await }
}

async fn git_submodules(ctx: &Ctx, dir: &str) -> Vec<Value> {
    if !exists(&join(dir, ".gitmodules")) {
        return vec![];
    }
    git_lines(ctx, dir, &["submodule", "status"])
        .await
        .iter()
        .filter_map(|ln| {
            let m = re!(r"^([ +\-U])([0-9a-f]+) (\S+)(?: \((.*)\))?$").captures(ln)?;
            let state = match &m[1] { " " => "ok", "+" => "moved", "-" => "uninit", _ => "conflict" };
            let sha: String = m[2].chars().take(8).collect();
            Some(json!({ "state": state, "sha": sha, "path": &m[3], "desc": m.get(4).map(|x| x.as_str()).unwrap_or("") }))
        })
        .collect()
}

// Tên + email ghi vào commit. Một lệnh đọc mọi tầng (global, local…): giá trị cuối cùng là giá trị
// git dùng; `local` = repo có cấu hình riêng (đè global), `global` để hộp sửa điền sẵn.
pub(crate) async fn git_identity(ctx: &Ctx, dir: &str) -> Value {
    let r = git(ctx, dir, &["config", "--show-scope", "--get-regexp", r"^user\.(name|email)$"], 3000).await;
    // git < 2.26 không có --show-scope (exit 129; exit 1 = chưa đặt gì): chỉ đọc giá trị đang dùng.
    if !r.ok && r.code != json!(1) {
        let (n, e) = tokio::join!(git(ctx, dir, &["config", "user.name"], 3000), git(ctx, dir, &["config", "user.email"], 3000));
        return json!({ "name": n.out.trim(), "email": e.out.trim(), "local": false, "global": { "name": "", "email": "" } });
    }
    let (mut name, mut email, mut local) = (String::new(), String::new(), false);
    let (mut gname, mut gemail) = (String::new(), String::new());
    for ln in r.out.split('\n') {
        let Some(m) = re!(r"^([A-Za-z0-9_]+)\tuser\.(name|email)(?: (.*))?$").captures(ln) else { continue };
        let v = m.get(3).map(|x| x.as_str()).unwrap_or("").trim().to_string();
        let is_name = &m[2] == "name";
        if &m[1] == "global" {
            if is_name { gname = v.clone() } else { gemail = v.clone() }
        }
        if &m[1] == "local" || &m[1] == "worktree" {
            local = true;
        }
        if is_name { name = v } else { email = v }
    }
    json!({ "name": name, "email": email, "local": local, "global": { "name": gname, "email": gemail } })
}

pub(crate) async fn git_detail(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    let dir = t.dir.as_str();
    let (mut status, br, stash, subs, fetched, identity, wt_stat) = tokio::join!(
        git_status(ctx, dir, "all", 1000),
        git_branches(ctx, dir),
        git_lines(ctx, dir, &["stash", "list", "--format=%H%x09%gd%x09%ct%x09%gs"]),
        git_submodules(ctx, dir),
        fetched_at(ctx, dir),
        git_identity(ctx, dir),
        // ↑↓ của từng worktree cho thanh trái — bỏ tệp mới để đọc nhanh.
        wt_statuses(ctx, &t.wts.extra),
    );
    // Đánh dấu tệp bí mật chưa theo dõi để trang ẩn nút Stage (server vẫn chặn ở op stage).
    for f in &mut status.files {
        if f.xy == "??" && is_secret(&f.path) {
            f.secret = true;
        }
    }
    let main = t.wts.main.as_ref();
    let default_base = crate::settings::default_base(ctx, &t).await;
    Ok(json!({
        "id": t.r.id, "label": t.r.label, "dir": dir, "wt": t.wt, "gitflow": t.r.gitflow, "readOnly": t.r.read_only,
        "mainPath": t.main_path(), "mainCreated": main.map(|m| m.created).unwrap_or(0),
        "worktrees": t.wts.extra.iter().zip(wt_stat.iter()).map(|(w, x)| json!({
            "rel": w.rel, "path": w.path, "branch": w.branch, "created": w.created,
            "ahead": x.ahead, "behind": x.behind, "upstream": x.upstream, "tracked": x.tracked,
        })).collect::<Vec<_>>(),
        "status": status.to_json(), "branches": br.to_json(), "remotes": br.remotes, "fetchedAt": fetched, "submodules": subs,
        "stash": stash.iter().map(|ln| {
            let mut f = ln.split('\t');
            let (hash, rf, when) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
            json!({ "hash": hash, "ref": rf, "when": when, "subject": f.collect::<Vec<_>>().join("\t") })
        }).collect::<Vec<_>>(),
        "identity": identity,
        "canPush": t.r.read_only.is_none(),
        // Phần thêm: base mặc định cho khung tạo agent (đỡ một lượt gọi /api/git/settings).
        "defaultBase": default_base,
        "protectedBranch": t.r.gitflow && is_protected(status.branch.as_deref().unwrap_or("")),
    }))
}

// ─── Tổng quan các project (dashboard) ───
// Một lần đọc cho cả trang tổng quan: trạng thái từng repo, commit gần nhất, lần fetch gần
// nhất và từng worktree. Chỉ đọc. Giới hạn số lệnh git chạy cùng lúc: dự án thật có cả trăm worktree.
async fn last_commit(ctx: &Ctx, dir: &str) -> Value {
    let r = git(ctx, dir, &["log", "-1", "--format=%ct%x09%an%x09%s"], 5000).await;
    let t = r.out.trim();
    if !r.ok || t.is_empty() {
        return Value::Null;
    }
    let mut f = t.split('\t');
    let when: f64 = f.next().unwrap_or("").parse().unwrap_or(0.0);
    let author = f.next().unwrap_or("");
    json!({ "when": when as i64, "author": author, "subject": f.collect::<Vec<_>>().join("\t") })
}

async fn wt_statuses(ctx: &Ctx, wts: &[Wt]) -> Vec<Status> {
    let mut futs = Vec::with_capacity(wts.len());
    for w in wts {
        futs.push(git_status(ctx, &w.path, "no", 0));
    }
    join_all(futs).await
}

async fn overview_wt(ctx: &Ctx, w: &Wt) -> Value {
    let (ws, wl) = tokio::join!(git_status(ctx, &w.path, "normal", 0), last_commit(ctx, &w.path));
    json!({ "rel": w.rel, "branch": w.branch, "detached": w.detached, "locked": w.locked, "created": w.created, "status": ws.slim(), "last": wl })
}

async fn overview_row(ctx: &Ctx, r: &Repo) -> Value {
    use futures_util::stream::{self, StreamExt};
    let (s, wts, fetched, remotes, last) = tokio::join!(
        git_status(ctx, &r.dir, "normal", 0), worktrees_of(ctx, &r.dir), fetched_at(ctx, &r.dir),
        git_remotes(ctx, &r.dir), last_commit(ctx, &r.dir));
    let mut futs = Vec::with_capacity(wts.extra.len());
    for w in &wts.extra {
        futs.push(overview_wt(ctx, w));
    }
    let wt_rows: Vec<Value> = stream::iter(futs).buffered(4).collect().await;
    json!({
        "id": r.id, "label": r.label, "dir": r.dir, "group": r.group, "extra": r.extra, "readOnly": r.read_only,
        "status": s.slim(), "fetchedAt": fetched, "remotes": remotes.len(), "last": last,
        "created": wts.main.as_ref().map(|m| m.created).unwrap_or(0), "worktrees": wt_rows,
    })
}

pub(crate) async fn git_overview(ctx: &Ctx) -> Value {
    use futures_util::stream::{self, StreamExt};
    let repos = git_repos(ctx, false).await;
    let mut futs = Vec::with_capacity(repos.len());
    for r in repos.iter() {
        futs.push(overview_row(ctx, r));
    }
    let rows: Vec<Value> = stream::iter(futs).buffered(6).collect().await;
    let mut o = json!({ "at": crate::util::now_ms() });
    o["groups"] = crate::groups::groups_view(ctx)["groups"].take();
    o["repos"] = Value::Array(rows);
    o
}

pub(crate) async fn count_rev(ctx: &Ctx, dir: &str, args: &[&str]) -> Option<i64> {
    let mut a = vec!["rev-list", "--count"];
    a.extend_from_slice(args);
    let r = git(ctx, dir, &a, T_DEFAULT).await;
    if r.ok { r.out.trim().parse().ok() } else { None }
}
