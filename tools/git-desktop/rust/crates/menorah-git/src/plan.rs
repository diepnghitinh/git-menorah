//! Lập kế hoạch cho một thao tác ghi: các bước lệnh, cảnh báo, hay lý do chặn. Trang gọi với
//! `dryRun` để hiện đúng lệnh sẽ chạy trước khi PO bấm xác nhận; lúc chạy thật lập lại từ đầu
//! nên trạng thái đổi giữa hai lần bấm vẫn bị soát.
//!
//! # Phần thêm của bản thiết kế lại: `op: 'ship'` nhận `into`
//!
//! ```text
//! POST /api/git/run
//! { repo, wt, op: "ship", into?: "<nhánh local>", mode?: "staged"|"all", summary?, description?,
//!   ffDevelop?: bool, dryRun?: true, expect?: "<lấy từ dry run>", ack?: true }
//! ```
//! `into` = nhánh đích của merge (base của agent). Bỏ trống = `develop` như trước — mọi câu chữ,
//! `expect`, `devWt` giữ nguyên dạng cũ, chỉ thay tên nhánh. Điều kiện thêm cho `into`:
//!   • phải là nhánh local đang có (`Branch <into> not found — refresh and try again.`);
//!   • repo gitflow: main/master/staging/prod(uction) bị chặn (`<into> only accepts changes through a pull request.`);
//!   • phải đang được mở ở một worktree (merge chạy tại đó, không switch hộ).
//! Response: như mọi `run` (`{ title, steps, warn, block, expect, … , dryRun }` khi dry run / bị chặn;
//! `{ t, repo, wt, title, ok, steps, warn, branchName, newWt, removedWt, conflictWt }` khi chạy), thêm
//! `into` trong bản dry run. Chạy xong êm mà worktree có bản ghi review thì server ghi
//! `merged: { into, sha, at }` vào bản ghi đó.
//!
//! Các op mới khác: `agent-wt`, `archive-agent`, `restore-agent` (agent.rs), `discard-hunk` (marks.rs).

use crate::ctx::Ctx;
use crate::exec::{git, git_at_least, git_lines, git_out, sh, T_DEFAULT};
use crate::guard::{is_protected, is_secret, is_sha, is_shared, is_worktree_name};
use crate::repos::{count_rev, git_branches, git_identity, git_remotes, git_status, git_target, rel_to, Branches, StFile, Status, Target};
use crate::util::{bad, bail, exists, join, js_slice, js_string, q, re, sha1_hex, stamp, truthy, utf16_len, R};
use serde_json::{json, Value};

#[derive(Debug, Clone, Default)]
pub(crate) struct Step {
    pub args: Vec<String>,
    /// Bước chạy ở thư mục khác thư mục đang xem (worktree giữ develop, cây chính).
    pub cwd: Option<String>,
    /// Nhánh HEAD phải đứng khi bước có `cwd`; `None` = không soát (bước tạo/gỡ worktree).
    pub branch: Option<String>,
    pub where_: Option<String>,
    pub timeout: Option<u64>,
    pub progress: bool,
    /// Dữ liệu đưa vào stdin (patch của `discard-hunk`, danh sách ref của `update-ref --stdin`).
    pub stdin: Option<Vec<u8>>,
}

pub(crate) fn step<I, S>(args: I) -> Step
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    Step { args: args.into_iter().map(Into::into).collect(), ..Default::default() }
}

impl Step {
    pub fn timeout(mut self, ms: u64) -> Self {
        self.timeout = Some(ms);
        self
    }
    pub fn progress(mut self) -> Self {
        self.progress = true;
        self
    }
    pub fn at(mut self, cwd: &str, branch: Option<&str>, where_: &str) -> Self {
        self.cwd = Some(cwd.to_string());
        self.branch = branch.map(str::to_string);
        self.where_ = Some(where_.to_string());
        self
    }
    pub fn where_(mut self, w: &str) -> Self {
        self.where_ = Some(w.to_string());
        self
    }
}

/// Việc server làm thêm quanh các bước lệnh của một kế hoạch (phần thêm của bản thiết kế lại).
#[derive(Debug, Clone, Default)]
pub(crate) enum Post {
    #[default]
    None,
    /// `ship`: ghi `merged` vào bản ghi review của worktree nguồn.
    Ship { into: String, holder: String },
    /// `archive-agent`: xoá (hoặc đánh dấu discarded) bản ghi review.
    Archive { key: String, discard: bool, branch: Option<String>, head: String },
    /// `restore-agent`: bỏ dấu discarded của bản ghi.
    Restore { key: String },
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Plan {
    pub title: String,
    pub steps: Vec<Step>,
    pub warn: Vec<String>,
    pub block: Option<String>,
    /// `after = { kind: 'worktree', rel }` của bản gốc: đường dẫn worktree vừa tạo.
    pub after: Option<String>,
    pub expect: String,
    pub branch: Option<String>,
    pub quiet: bool,
    pub alt: Option<Value>,
    pub ack: Option<String>,
    pub branch_name: Option<String>,
    pub removed_wt: Option<String>,
    pub removed_path: Option<String>,
    pub dev_wt: Option<String>,
    pub dev_dir: Option<String>,
    pub conflict_wt: Option<String>,
    // ── phần thêm ──
    pub into: Option<String>,
    /// `discard-hunk`: patch sẽ bị đảo, để hộp xác nhận hiện đúng đoạn sẽ mất.
    pub patch: Option<String>,
    /// Chụp checkpoint trước khi chạy (tóm tắt của checkpoint) — discard hunk / discard agent.
    pub pre_checkpoint: Option<&'static str>,
    pub post: Post,
}

impl Plan {
    pub fn block(mut self, msg: impl Into<String>) -> R<Plan> {
        self.block = Some(msg.into());
        Ok(self)
    }
}

pub(crate) fn cmd_text(args: &[String]) -> String {
    format!("git {}", args.iter().map(|a| q(a)).collect::<Vec<_>>().join(" "))
}

/// Bản kế hoạch gửi cho trang: bỏ `devDir`, `removedPath`; bước chỉ còn `{ cmd, where }`.
pub(crate) fn plan_view(p: &Plan, dry_run: bool, block: Option<&str>) -> Value {
    let mut o = json!({
        "title": p.title,
        "steps": p.steps.iter().map(|x| json!({ "cmd": cmd_text(&x.args), "where": x.where_ })).collect::<Vec<_>>(),
        "warn": p.warn,
        "block": block.map(str::to_string).or_else(|| p.block.clone()),
        "after": p.after.as_ref().map(|rel| json!({ "kind": "worktree", "rel": rel })),
        "expect": p.expect,
        "branch": p.branch,
    });
    if p.quiet {
        o["quiet"] = json!(true);
    }
    if let Some(a) = &p.alt {
        o["alt"] = a.clone();
    }
    if let Some(a) = &p.ack {
        o["ack"] = json!(a);
    }
    if let Some(a) = &p.branch_name {
        o["branchName"] = json!(a);
    }
    if let Some(a) = &p.removed_wt {
        o["removedWt"] = json!(a);
    }
    if let Some(a) = &p.dev_wt {
        o["devWt"] = json!(a);
    }
    if let Some(a) = &p.conflict_wt {
        o["conflictWt"] = json!(a);
    }
    if let Some(a) = &p.into {
        o["into"] = json!(a);
    }
    if let Some(a) = &p.patch {
        o["patch"] = json!(a);
    }
    o["dryRun"] = json!(dry_run);
    o
}

pub(crate) struct Ref {
    pub name: String,
    pub short: String,
    pub remote: Option<String>,
    pub local: bool,
}

/// Nhánh nguồn/đích cho merge, rebase, switch, tạo nhánh: phải là tên đang có.
pub(crate) fn pick_ref(br: &Branches, name: Option<&Value>) -> R<Ref> {
    let name = match name.and_then(Value::as_str) {
        Some(n) if !n.is_empty() && !n.starts_with('-') => n,
        _ => bail!("No branch selected."),
    };
    if br.has_local(name) {
        return Ok(Ref { name: name.into(), short: name.into(), remote: None, local: true });
    }
    if br.remote.iter().any(|b| b.name == name) {
        // Tách theo danh sách remote thật: remote có thể tên "a/b".
        let remote = split_remote(&br.remotes, name);
        let short = remote.as_ref().map(|r| name[r.len() + 1..].to_string()).unwrap_or_default();
        if short.is_empty() || short.starts_with('-') {
            bail!("Branch name {name} cannot be used here.");
        }
        return Ok(Ref { name: name.into(), short, remote, local: false });
    }
    bail!("Branch {name} not found — fetch and try again.")
}

pub(crate) fn split_remote(remotes: &[String], name: &str) -> Option<String> {
    let mut rs: Vec<&String> = remotes.iter().collect();
    rs.sort_by_key(|r| std::cmp::Reverse(r.len()));
    rs.into_iter().find(|x| name.starts_with(&format!("{x}/"))).cloned()
}

/// Commit trong `range` đã nằm trên remote nào đó chưa. Viết lại chúng thì phải force push.
async fn pushed_in_range(ctx: &Ctx, dir: &str, range: &str) -> (Option<i64>, Option<i64>) {
    let all = count_rev(ctx, dir, &[range]).await;
    let local = count_rev(ctx, dir, &[range, "--not", "--remotes"]).await;
    let pushed = match (all, local) {
        (Some(a), Some(l)) => Some(a - l),
        _ => None,
    };
    (all, pushed)
}

/// Message commit từ trang: summary một dòng ≤ 200 ký tự, description ≤ 8000.
pub(crate) fn commit_message(body: &Value) -> Result<Vec<String>, String> {
    let summary = body.get("summary").and_then(Value::as_str).unwrap_or("").trim();
    let desc = body.get("description").and_then(Value::as_str).unwrap_or("").trim();
    if summary.is_empty() {
        return Err("Enter a commit summary.".into());
    }
    if summary.contains('\n') || utf16_len(summary) > 200 {
        return Err("The summary must be one line, at most 200 characters.".into());
    }
    if utf16_len(desc) > 8000 {
        return Err("The description is longer than 8000 characters.".into());
    }
    let mut args: Vec<String> = vec!["commit".into(), "-m".into(), summary.into()];
    if !desc.is_empty() {
        args.push("-m".into());
        args.push(desc.into());
    }
    Ok(args)
}

pub(crate) async fn commit_author(ctx: &Ctx, dir: &str) -> Result<String, String> {
    let id = git_identity(ctx, dir).await;
    let (name, email) = (id["name"].as_str().unwrap_or(""), id["email"].as_str().unwrap_or(""));
    if email.is_empty() {
        return Err("Your email for commits is not set — set it with Change… under the Commit box, then commit.".into());
    }
    Ok(format!("{} <{email}>", if name.is_empty() { "(user.name not set)" } else { name }))
}

pub(crate) fn wt_short_name(rel: &str) -> &str {
    rel.strip_prefix(".worktrees/").unwrap_or(rel)
}

pub(crate) struct Proc {
    pub pid: i64,
    pub command: String,
}

/// Tiến trình đang đứng trong thư mục `dir` (cwd) — stack dev chạy từ worktree, terminal đã cd vào.
#[cfg(not(windows))]
pub(crate) async fn procs_in(ctx: &Ctx, dir: &str) -> Option<Vec<Proc>> {
    let out = sh(ctx, "lsof", &["-nP", "-a", "-d", "cwd", "-Fpcn"], 4000).await?;
    let me = std::process::id() as i64;
    let mut hits = Vec::new();
    let (mut pid, mut command) = (0i64, String::new());
    for ln in out.split('\n') {
        if let Some(p) = ln.strip_prefix('p') {
            pid = p.parse().unwrap_or(0);
        } else if let Some(c) = ln.strip_prefix('c') {
            command = c.to_string();
        } else if let Some(n) = ln.strip_prefix('n') {
            if (n == dir || n.starts_with(&format!("{dir}/"))) && pid != me {
                hits.push(Proc { pid, command: command.clone() });
            }
        }
    }
    Some(hits)
}

/// Windows không có `lsof`: app dừng session của agent trước rồi thử xoá; thư mục còn bị khoá
/// thì `git worktree remove` tự báo lỗi (05-kien-truc.md mục 9).
#[cfg(windows)]
pub(crate) async fn procs_in(_ctx: &Ctx, _dir: &str) -> Option<Vec<Proc>> {
    let _ = sh;
    Some(Vec::new())
}

fn is_shell(command: &str) -> bool {
    re!(r"^-?(zsh|bash|sh|fish|login)$").is_match(command)
}

fn first3(list: &[&StFile]) -> String {
    format!(
        "{}{}",
        list.iter().take(3).map(|f| f.path.as_str()).collect::<Vec<_>>().join(", "),
        if list.len() > 3 { "…" } else { "" }
    )
}

pub(crate) fn hash12(lines: Vec<String>) -> String {
    sha1_hex(lines.join("\n").as_bytes())[..12].to_string()
}

pub(crate) fn short8(s: &str) -> &str {
    js_slice(s, 8)
}

/// Giá trị JS in vào chuỗi mẫu (`${x}`): chuỗi giữ nguyên, kiểu khác in dạng JSON.
fn shown(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => "undefined".into(),
    }
}

/// Các điều kiện gỡ một worktree (dùng chung cho `remove-wt` và `archive-agent`): khoá, tệp chưa
/// commit, tiến trình đang chạy trong thư mục, tệp bị ignore sẽ mất, submodule. Thêm bước
/// `git worktree remove`. `force` (Discard, Clean agent): tệp chưa commit không chặn mà chỉ cảnh báo.
/// Trả `false` khi kế hoạch đã bị chặn.
pub(crate) async fn wt_removal(ctx: &Ctx, t: &Target, s: &Status, plan: &mut Plan, force: bool) -> bool {
    let dir = t.dir.as_str();
    let name = wt_short_name(&t.wt);
    let home = t.main_path();
    let Some(w) = t.wts.extra.iter().find(|x| x.rel == t.wt) else {
        plan.block = Some(format!("Worktree {} not found.", t.wt));
        return false;
    };
    if w.locked {
        plan.block = Some(format!("{name} is locked (git worktree lock) — unlock it first."));
        return false;
    }
    let dirty = s.files_total;
    if dirty > 0 && !force {
        plan.block = Some(format!("{dirty} file(s) in {name} are not committed — commit or stash them first; removing the worktree would delete them."));
        return false;
    }
    let Some(procs) = procs_in(ctx, dir).await else {
        plan.block = Some("Could not list running processes (lsof failed) — not removing without being sure nothing runs from this folder.".into());
        return false;
    };
    let busy: Vec<&Proc> = procs.iter().filter(|p| !is_shell(&p.command)).collect();
    if !busy.is_empty() {
        plan.block = Some(format!(
            "Still running from {name}: {} — stop it first.",
            busy.iter().take(4).map(|p| format!("{} (pid {})", p.command, p.pid)).collect::<Vec<_>>().join(", ")
        ));
        return false;
    }
    if !procs.is_empty() {
        plan.warn.push(format!("{} terminal(s) are open inside {name} — they will be left in a deleted folder.", procs.len()));
    }
    if dirty > 0 {
        plan.warn.push(format!("{dirty} uncommitted file(s) in {name} are deleted with the worktree."));
    }
    // Tệp bị .gitignore (.env.local, dist/…) không hiện trong status nhưng bị xoá cùng thư mục.
    let ign: Vec<String> = git_lines(ctx, dir, &["status", "--porcelain", "--ignored=matching", "--untracked-files=normal"])
        .await
        .into_iter()
        .filter_map(|ln| ln.strip_prefix("!! ").map(str::to_string))
        .collect();
    let (mut links, mut gone) = (Vec::new(), Vec::new());
    for p in ign {
        let is_link = std::fs::symlink_metadata(join(dir, p.strip_suffix('/').unwrap_or(&p))).map(|m| m.file_type().is_symlink()).unwrap_or(false);
        if is_link { links.push(p) } else { gone.push(p) }
    }
    if !gone.is_empty() {
        let more = if gone.len() > 6 { format!(" and {} more", gone.len() - 6) } else { String::new() };
        plan.warn.push(format!("Ignored files are deleted too: {}{more}.", gone.iter().take(6).cloned().collect::<Vec<_>>().join(", ")));
    }
    if !links.is_empty() {
        plan.warn.push(format!("Symlinks removed (their targets stay): {}.", links.iter().take(4).cloned().collect::<Vec<_>>().join(", ")));
    }
    // Worktree có submodule: git đòi --force kể cả khi sạch. Status ở trên đã gồm submodule.
    let sub = exists(&join(dir, ".gitmodules"));
    let mut args = vec!["worktree".to_string(), "remove".to_string()];
    if sub || (force && dirty > 0) {
        args.push("--force".into());
    }
    args.push(t.wt.clone());
    plan.steps.push(step(args).at(&home, None, "main worktree"));
    if sub && !(force && dirty > 0) {
        plan.warn.push("The worktree has submodules — git needs --force for that; it is clean, nothing uncommitted is lost.".into());
    }
    true
}

pub(crate) async fn git_plan(ctx: &Ctx, body: &Value) -> R<Plan> {
    let op = body.get("op").and_then(Value::as_str).unwrap_or("");
    // Khôi phục agent đã bỏ: worktree không còn nên luôn lập kế hoạch tại cây chính.
    let t = if crate::agent::repo_only(body) {
        git_target(ctx, &json!({ "repo": body.get("repo").cloned().unwrap_or(Value::Null) })).await?
    } else {
        git_target(ctx, body).await?
    };
    let (r, dir) = (&t.r, t.dir.as_str());
    let all_files = matches!(op, "stage" | "unstage" | "discard" | "ship" | "archive-agent");
    let untracked = if all_files { "all" } else { "normal" };
    let mut s = git_status(ctx, dir, untracked, usize::MAX).await;
    if let Some(e) = &s.error {
        bail!("{e}");
    }
    // Worktree tạo trước khi có `exclude_links`: link node_modules còn hiện là tệp mới — loại nó rồi đọc lại.
    if !t.wt.is_empty() {
        let links: Vec<String> = s.files.iter().filter(|f| f.xy == "??" && crate::run::is_module_link(&r.dir, dir, &f.path)).map(|f| f.path.clone()).collect();
        if crate::run::exclude_links(ctx, dir, &links).await {
            s = git_status(ctx, dir, untracked, usize::MAX).await;
            if let Some(e) = &s.error {
                bail!("{e}");
            }
        }
    }
    let oid = s.oid.clone().unwrap_or_default();
    let sbranch = s.branch.clone().unwrap_or_default();
    // `expect` = nhánh + commit HEAD lúc lập kế hoạch. Chạy thật mà khác thì dừng.
    let mut plan = Plan {
        expect: format!("{}@{}", if sbranch.is_empty() { "(detached)" } else { &sbranch }, oid),
        branch: s.branch.clone(),
        ..Default::default()
    };
    macro_rules! block {
        ($($a:tt)*) => { return plan.block(format!($($a)*)) };
    }
    let write = op != "fetch";
    if write {
        if let Some(ro) = &r.read_only {
            block!("{ro}");
        }
    }
    // Đang merge/rebase dở vẫn stage được: đó là cách đánh dấu đã sửa xong xung đột.
    // Bỏ thay đổi cũng được: tệp xung đột bị loại khỏi discard, tệp khác không dính tới merge.
    if write && !matches!(op, "abort" | "continue" | "stage" | "unstage" | "discard") {
        if let Some(o) = s.op {
            block!("A {o} is in progress — Continue or Abort it first.");
        }
    }
    let need_clean = |what: &str| -> Option<String> {
        (s.tracked != 0).then(|| format!("{} tracked file(s) have uncommitted changes — commit or stash before you {what}. \"merge --abort\" cannot restore changes that were there before.", s.tracked))
    };
    let br = if matches!(op, "merge" | "rebase" | "switch" | "create" | "pull" | "push" | "delete-branch" | "delete-remote" | "ship") {
        git_branches(ctx, dir).await
    } else {
        Branches::default()
    };
    // Commit làm trên HEAD tách rời mà chưa nhánh nào giữ: rời đi (switch / checkout) là chỉ còn tìm lại qua reflog.
    let warn_leave_detached = |plan: &mut Plan, lost: i64| {
        if lost != 0 {
            plan.warn.push(format!("{lost} commit(s) on the current detached HEAD are on no branch — after leaving, only the reflog finds them. To keep them, cancel and use New branch… first (or later: git branch <name> {}).", short8(&oid)));
        }
    };
    let lost_detached = || async {
        if !s.detached {
            return 0;
        }
        git_out(ctx, dir, &["rev-list", "--count", "HEAD", "--not", "--branches", "--remotes", "--tags"], 5000).await.parse::<i64>().unwrap_or(0)
    };
    let here_name = if t.wt.is_empty() { "the main worktree".to_string() } else { wt_short_name(&t.wt).to_string() };

    if op == "fetch" {
        plan.title = "Fetch".into();
        plan.steps.push(step(["fetch", "--all", "--prune", "--no-recurse-submodules"]).timeout(120000));
        return Ok(plan);
    }

    if op == "pull" {
        if s.branch.is_none() {
            block!("Detached HEAD — switch to a branch first.");
        }
        let Some(upstream) = s.upstream.clone() else { block!("Branch {sbranch} has no upstream — push with -u first, or switch branches.") };
        let mode = body.get("mode").and_then(Value::as_str).filter(|m| matches!(*m, "ff" | "merge" | "rebase")).unwrap_or("ff");
        let ur = split_remote(&br.remotes, &upstream);
        let up_short = ur.as_ref().map(|u| &upstream[u.len() + 1..]).unwrap_or(&upstream);
        if up_short == "develop" && is_protected(&sbranch) {
            block!("{sbranch} tracks {upstream} — pulling would merge develop into {sbranch}, which gitflow forbids. Fix the upstream with git branch -u.");
        }
        if mode != "ff" && r.gitflow && is_protected(&sbranch) {
            block!("{sbranch} only accepts changes through a pull request — fast-forward pull only.");
        }
        plan.title = format!("Pull {upstream}");
        let merge_ok = !(r.gitflow && is_protected(&sbranch));
        // Rebase chỉ khi mọi commit sẽ bị viết lại còn nằm riêng ở máy này. Trả lý do chặn, hay None.
        let rebase_block = || async {
            // Nhánh dùng chung hay chứa merge commit của nhánh feature — rebase làm phẳng mất chúng.
            if is_shared(&sbranch) {
                return Some(format!("{sbranch} is a shared branch — pull with merge or fast-forward, never rebase."));
            }
            if !merge_ok {
                return Some(format!("{sbranch} only accepts changes through a pull request — fast-forward pull only."));
            }
            let (_, pushed) = pushed_in_range(ctx, dir, &format!("{upstream}..HEAD")).await;
            match pushed {
                None => Some("Could not count commits already on the remote (git failed or timed out) — not rebasing without being sure.".to_string()),
                Some(p) if p != 0 => Some(format!("{p} commit(s) that would be rewritten are already on the remote — rebasing would need a force push, which this project forbids. Pull with merge instead.")),
                _ => None,
            }
        };
        // Thay đổi chưa commit: --autostash cất đi trước khi pull và trả lại sau (merge/rebase
        // --abort hay Continue cũng trả lại). Pull merge cần git 2.27+; git cũ hơn thì vẫn bắt commit/stash.
        let autostash_warn = format!("{} file(s) with uncommitted changes are stashed before the pull and put back after (--autostash). If they clash with the pulled changes, git leaves conflict markers and keeps them in the stash list.", s.tracked);
        if mode == "ff" {
            plan.steps.push(step(["pull", "--ff-only", "--no-recurse-submodules"]).timeout(120000));
            if s.ahead != 0 && s.behind != 0 {
                // Đã rẽ nhánh: fast-forward chắc chắn hỏng — hộp xác nhận đưa luôn cách pull chạy được.
                if rebase_block().await.is_none() {
                    plan.alt = Some(json!({ "mode": "rebase", "label": "Pull with rebase", "why": format!("Your {} local commit(s) are not on the remote yet — rebase puts them on top of {upstream}, with no merge commit.", s.ahead) }));
                } else if merge_ok {
                    plan.alt = Some(json!({ "mode": "merge", "label": "Pull with merge", "why": format!("Merge {upstream} into {sbranch} with a merge commit.") }));
                }
                plan.warn.push(format!(
                    "The branch has diverged (↑{} ↓{}) — fast-forward will fail{}.",
                    s.ahead, s.behind,
                    if plan.alt.is_some() { "" } else { "; commit history has to be reconciled outside this page" }
                ));
            }
        } else if mode == "merge" {
            let mut a: Vec<String> = vec!["pull".into(), "--no-rebase".into(), "--no-edit".into()];
            if s.tracked != 0 {
                if !git_at_least(ctx, 2, 27).await {
                    plan.block = need_clean("pull");
                    return Ok(plan);
                }
                plan.warn.push(autostash_warn);
                a.push("--autostash".into());
            }
            a.push("--no-recurse-submodules".into());
            plan.steps.push(step(a).timeout(120000));
        } else {
            if let Some(why) = rebase_block().await {
                block!("{why}");
            }
            let mut a: Vec<String> = vec!["pull".into(), "--rebase".into()];
            if s.tracked != 0 {
                plan.warn.push(autostash_warn);
                a.push("--autostash".into());
            }
            a.push("--no-recurse-submodules".into());
            plan.steps.push(step(a).timeout(120000));
        }
        return Ok(plan);
    }

    if op == "push" {
        // `branch`: đẩy một nhánh cục bộ khác (menu chuột phải ở danh sách nhánh) — không cần switch.
        let bb = body.get("branch");
        let differs = truthy(bb) && bb.and_then(Value::as_str) != s.branch.as_deref().filter(|_| bb.map(Value::is_string).unwrap_or(false));
        let other = if differs { bb.and_then(Value::as_str).and_then(|n| br.local(n)) } else { None };
        if differs && other.is_none() {
            bail!("Branch {} not found — refresh and try again.", shown(bb));
        }
        let head = other.map(|o| o.name.clone()).or_else(|| s.branch.clone());
        let Some(head) = head else { block!("Detached HEAD — no branch to push.") };
        let upstream = match other {
            Some(o) => Some(o.upstream.clone()).filter(|u| !u.is_empty()),
            None => s.upstream.clone(),
        };
        let gone = other.map(|o| o.track == "[gone]").unwrap_or(false);
        let num = |pat: &regex::Regex, t: &str| pat.captures(t).and_then(|m| m[1].parse::<i64>().ok()).unwrap_or(0);
        let ahead = other.map(|o| num(re!(r"ahead (\d+)"), &o.track)).unwrap_or(s.ahead);
        let behind = other.map(|o| num(re!(r"behind (\d+)"), &o.track)).unwrap_or(s.behind);
        let remotes = git_remotes(ctx, dir).await;
        let (remote, dest, set_up);
        if let Some(up) = &upstream {
            let Some(rm) = split_remote(&remotes, up) else { block!("Could not get the remote from upstream {up}.") };
            dest = up[rm.len() + 1..].to_string();
            remote = rm;
            set_up = false;
        } else {
            remote = if truthy(body.get("remote")) {
                shown(body.get("remote"))
            } else if remotes.iter().any(|x| x == "origin") {
                "origin".to_string()
            } else {
                remotes.first().cloned().unwrap_or_else(|| "undefined".into())
            };
            dest = head.clone();
            set_up = true;
        }
        if !remotes.contains(&remote) {
            block!("Remote {remote} does not exist.");
        }
        if r.gitflow && is_protected(&dest) {
            block!("{dest} only accepts changes through a pull request — push a feature branch and open one.");
        }
        if behind != 0 {
            plan.warn.push(format!("The remote has {behind} commit(s) you don't have — the push will be rejected. Pull first."));
        }
        if gone {
            plan.warn.push(format!("{} was deleted on the remote — this push creates it again.", upstream.clone().unwrap_or_default()));
        } else if !set_up && ahead == 0 {
            plan.warn.push("No new commits to push.".into());
        }
        if dest == "develop" {
            plan.warn.push("Pushing develop: Jenkins dev will build this version.".into());
        }
        plan.title = format!("Push {head} → {remote}/{dest}");
        let mut a: Vec<String> = vec!["push".into()];
        if set_up {
            a.push("-u".into());
        }
        a.push(remote);
        a.push(format!("{}:refs/heads/{dest}", if other.is_some() { format!("refs/heads/{head}") } else { "HEAD".to_string() }));
        plan.steps.push(step(a).timeout(120000).progress());
        if other.is_some() {
            plan.expect.push_str(&format!("#{head}"));
        }
        return Ok(plan);
    }

    if op == "switch" {
        let rf = pick_ref(&br, body.get("branch"))?;
        if rf.local && Some(&rf.name) == s.branch.as_ref() {
            block!("Already on {sbranch}.");
        }
        if rf.local {
            let holder = br.local(&rf.name).map(|b| b.wt_path.clone()).unwrap_or_default();
            if !holder.is_empty() && holder != dir {
                block!("{} is checked out in worktree {} — pick that worktree in the list.", rf.name, rel_to(&r.real, &holder));
            }
            plan.steps.push(step(["switch", rf.name.as_str()]));
        } else {
            if br.has_local(&rf.short) {
                block!("Local branch {} already exists — pick it instead of {}.", rf.short, rf.name);
            }
            plan.steps.push(step(["switch", "--track", rf.name.as_str()]));
        }
        if s.tracked != 0 {
            plan.warn.push(format!("{} uncommitted file(s) will carry over to the new branch (git refuses if they clash).", s.tracked));
        }
        let lost = lost_detached().await;
        warn_leave_detached(&mut plan, lost);
        plan.title = format!("Switch to {}", if rf.local { &rf.name } else { &rf.short });
        return Ok(plan);
    }

    if op == "create" {
        let kind = if body.get("kind").and_then(Value::as_str) == Some("hotfix") { "hotfix" } else { "feat" };
        let slug = js_string(body.get("slug")).trim().to_string();
        if !is_worktree_name(&slug) {
            block!("Short name may only contain letters, digits, . _ - and must not start with . or -.");
        }
        let name = format!("{kind}/{}_{slug}", stamp());
        if git(ctx, dir, &["check-ref-format", "--branch", &name], 3000).await.code != json!(0) {
            block!("Invalid branch name: {name}");
        }
        let (base_name, base_short, base_remote);
        let by_sha = truthy(body.get("sha"));
        if by_sha {
            // "Tạo nhánh ở đây" từ một commit trên đồ thị.
            let sha = js_string(body.get("sha"));
            if !is_sha(&sha) {
                block!("Invalid SHA.");
            }
            let full = git_out(ctx, dir, &["rev-parse", "-q", "--verify", &format!("{sha}^{{commit}}")], 3000).await;
            if full.is_empty() {
                block!("Commit not found.");
            }
            base_short = short8(&full).to_string();
            base_name = full;
            base_remote = None;
            plan.warn.push(format!("Branching from commit {base_short} — gitflow usually branches from the tip of staging."));
        } else {
            let b = pick_ref(&br, body.get("base"))?;
            if !matches!(b.short.as_str(), "staging" | "develop" | "main" | "master") {
                plan.warn.push(format!("Gitflow branches from staging — you picked {}.", b.name));
            }
            (base_name, base_short, base_remote) = (b.name, b.short, b.remote);
        }
        if let Some(rm) = &base_remote {
            plan.steps.push(step(["fetch", rm.as_str(), base_short.as_str(), "--no-recurse-submodules"]).timeout(120000));
        }
        if truthy(body.get("worktree")) {
            let rel = format!(".worktrees/{slug}");
            if exists(&join(&r.dir, &rel)) {
                block!("{rel} already exists.");
            }
            let mut st = step(["worktree", "add", rel.as_str(), "-b", name.as_str(), "--no-track", base_name.as_str()]);
            st.cwd = Some(r.dir.clone());
            plan.steps.push(st);
            plan.after = Some(rel);
            plan.warn.push(".worktrees will be added to .git/info/exclude (this machine only) if missing.".into());
        } else {
            if s.tracked != 0 {
                plan.warn.push(format!("{} uncommitted file(s) will carry over to the new branch.", s.tracked));
            }
            plan.steps.push(step(["switch", "-c", name.as_str(), "--no-track", base_name.as_str()]));
        }
        plan.title = format!("Create {name} from {}", if by_sha { &base_short } else { &base_name });
        plan.expect.push_str(&format!("#{name}")); // qua phút mới giữa hai lần bấm thì tên đổi — bắt xem lại
        plan.branch_name = Some(name);
        return Ok(plan);
    }

    // Kéo nhánh thả lên nhánh khác: `into` (merge) / `from` (rebase) là nhánh phải đứng ở HEAD.
    // Trang đã gửi sang worktree đang giữ nhánh đó (`away` = không phải worktree đang xem); nhánh
    // chưa worktree nào giữ thì switch worktree này sang nó trước.
    if op == "merge" || op == "rebase" {
        let merge = op == "merge";
        let want = body.get(if merge { "into" } else { "from" });
        let mut sw: Option<String> = None;
        if truthy(want) && want.and_then(Value::as_str) != s.branch.as_deref().filter(|_| want.map(Value::is_string).unwrap_or(false)) {
            let name = shown(want);
            let Some(b) = want.and_then(Value::as_str).and_then(|n| br.local(n)) else { bail!("Branch {name} not found — refresh and try again.") };
            if !b.wt_path.is_empty() {
                bail!("{name} is checked out in another worktree — refresh and try again.");
            }
            if s.tracked != 0 {
                block!("{} tracked file(s) have uncommitted changes here — commit or stash before switching to {name} to {}.", s.tracked, if merge { "merge" } else { "rebase it" });
            }
            plan.warn.push(format!(
                "Switches {here_name} from {} to {name} first — {name} is not checked out anywhere.",
                if sbranch.is_empty() { "detached HEAD" } else { &sbranch }
            ));
            sw = Some(name);
        }
        let head = sw.clone().or_else(|| s.branch.clone());
        let away_note = |plan: &mut Plan, head: &str| {
            if truthy(body.get("away")) {
                plan.warn.push(format!("Runs in {here_name}, where {head} is checked out."));
            }
        };
        if merge {
            let Some(head) = head else { block!("Detached HEAD — switch to the target branch first.") };
            let rf = pick_ref(&br, body.get("branch"))?;
            if rf.local && rf.name == head {
                block!("Cannot merge a branch into itself.");
            }
            if rf.short == "develop" && is_protected(&head) {
                block!("Never merge develop into {head} (gitflow). Feature branches reach {head} through a pull request.");
            }
            if r.gitflow && is_protected(&head) {
                block!("{head} only accepts changes through a pull request.");
            }
            if let Some(m) = need_clean("merge") {
                block!("{m}");
            }
            let n = count_rev(ctx, dir, &[&format!("{}..{}", sw.as_deref().unwrap_or("HEAD"), rf.name)]).await;
            if n == Some(0) {
                block!("{head} already contains every commit of {}.", rf.name);
            }
            if rf.remote.is_some() && rf.short == head {
                plan.warn.push("Merging this branch's own remote copy — same as pull with merge.".into());
            }
            plan.title = format!("Merge {} into {head}", rf.name);
            let merge_args = ["merge", if truthy(body.get("ff")) { "--ff" } else { "--no-ff" }, "--no-edit", rf.name.as_str()];
            if let Some(sw) = &sw {
                plan.steps.push(step(["switch", sw.as_str()]));
                // Sau switch HEAD đã là nhánh đích: bước merge soát theo nhánh đó.
                let mut st = step(merge_args);
                st.cwd = Some(dir.to_string());
                st.branch = Some(sw.clone());
                plan.steps.push(st);
                plan.expect.push_str(&format!("#{sw}"));
            } else {
                plan.steps.push(step(merge_args));
            }
            if let Some(n) = n {
                plan.warn.insert(0, format!("Brings {n} commit(s) from {} into {head}.", rf.name));
            }
            away_note(&mut plan, &head);
            return Ok(plan);
        }
        let Some(head) = head else { block!("Detached HEAD.") };
        if is_shared(&head) {
            block!("{head} is a shared branch — never rebase it. Use merge.");
        }
        let rf = pick_ref(&br, body.get("branch"))?;
        if rf.local && rf.name == head {
            block!("Cannot rebase a branch onto itself.");
        }
        if let Some(m) = need_clean("rebase") {
            block!("{m}");
        }
        let (all, pushed) = pushed_in_range(ctx, dir, &format!("{}..{}", rf.name, sw.as_deref().unwrap_or("HEAD"))).await;
        let Some(pushed) = pushed else { block!("Could not count commits already on the remote (git failed or timed out) — not rebasing without being sure.") };
        let all = all.unwrap_or(0);
        if pushed != 0 {
            block!("{pushed}/{all} commit(s) that would be rewritten are already on the remote — rebasing would need a force push, which this project forbids. Use merge.");
        }
        if all == 0 {
            plan.warn.push("The branch has no commits of its own — rebase only moves it to the tip of the other branch.".into());
        }
        plan.title = format!("Rebase {head} onto {}", rf.name);
        // `git rebase <base> <branch>` tự switch sang <branch> trước.
        match &sw {
            Some(sw) => {
                plan.steps.push(step(["rebase", rf.name.as_str(), sw.as_str()]));
                plan.expect.push_str(&format!("#{sw}"));
            }
            None => plan.steps.push(step(["rebase", rf.name.as_str()])),
        }
        away_note(&mut plan, &head);
        return Ok(plan);
    }

    if op == "abort" {
        let Some(o) = s.op else { block!("No merge or rebase in progress.") };
        plan.title = format!("Abort {o}");
        plan.warn.push("The working tree returns to its state before the operation — any conflict fixes are lost.".into());
        plan.steps.push(step([o, "--abort"]));
        return Ok(plan);
    }

    if op == "continue" {
        let Some(o) = s.op else { block!("No merge or rebase in progress.") };
        if s.conflicts != 0 {
            block!("{} file(s) still conflicted — fix them in your editor and mark them resolved (git add) first.", s.conflicts);
        }
        // Merge dở có thể bắt đầu từ CLI/GUI — vẫn giữ luật như nút Merge.
        if o == "merge" && s.branch.is_some() && is_protected(&sbranch) {
            if r.gitflow {
                block!("{sbranch} only accepts changes through a pull request — abort this merge.");
            }
            let mh = git_out(ctx, dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"], 3000).await;
            let dev = git_lines(ctx, dir, &["for-each-ref", "--format=%(objectname)", "refs/heads/develop", "refs/remotes/*/develop"]).await;
            if !mh.is_empty() && dev.contains(&mh) {
                block!("This merges develop into {sbranch} — gitflow forbids it. Abort this merge.");
            }
        }
        plan.title = format!("Continue {o}");
        plan.steps.push(if o == "merge" { step(["commit", "--no-edit"]) } else { step([o, "--continue"]) });
        return Ok(plan);
    }

    if op == "stage" || op == "unstage" || op == "discard" {
        let all = body.get("all") == Some(&Value::Bool(true));
        let want: &[Value] = body.get("paths").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        if !all && (want.is_empty() || want.iter().any(|p| !p.is_string())) {
            block!("No files selected.");
        }
        let pick: Vec<&StFile> = if all {
            s.files.iter().collect()
        } else {
            let mut v = Vec::new();
            for p in want {
                // Map của bản gốc: đường dẫn trùng thì mục sau cùng thắng.
                match s.files.iter().rev().find(|f| Some(f.path.as_str()) == p.as_str()) {
                    Some(f) => v.push(f),
                    None => block!("Some files no longer have changes — click Refresh."),
                }
            }
            v
        };
        let x1 = |f: &StFile| f.xy.as_bytes().get(1).copied();
        let x0 = |f: &StFile| f.xy.as_bytes().first().copied();

        if op == "stage" {
            plan.quiet = true; // việc vặt, đảo lại được — không ghi vào Lệnh đã chạy nếu chạy êm
            let mut todo: Vec<&StFile> = pick.iter().copied().filter(|f| f.xy == "??" || f.xy == "UU" || x1(f) != Some(b'.')).collect();
            // Tệp bí mật chưa theo dõi (.env.local, khoá…) không bao giờ được stage từ trang:
            // chọn đích danh thì chặn, "Stage tất cả" thì bỏ qua và báo lại.
            let secret: Vec<&StFile> = todo.iter().copied().filter(|f| f.xy == "??" && is_secret(&f.path)).collect();
            if !secret.is_empty() && !all {
                block!("{} is a secret file — add it to .gitignore; this page will not stage it.", secret[0].path);
            }
            if !secret.is_empty() {
                todo.retain(|f| !(f.xy == "??" && is_secret(&f.path)));
                plan.warn.push(format!("Skipping {} untracked secret file(s): {} — add them to .gitignore.", secret.len(), first3(&secret)));
            }
            if todo.is_empty() {
                block!("{}", if secret.is_empty() { "Nothing left to stage." } else { "Only untracked secret files remain — this page will not stage them." });
            }
            // Stage tệp xung đột = báo git đã sửa xong. Còn dấu <<<<<<< thì chưa xong thật.
            for f in todo.iter().filter(|x| x.xy == "UU") {
                let txt = std::fs::read(join(dir, &f.path)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                if re!(r"(?m)^(<{7}|>{7})( |\r|$)").is_match(&txt) {
                    block!("{} still has conflict markers <<<<<<< / >>>>>>> — fix them before staging.", f.path);
                }
            }
            plan.title = if all { "Stage all changes".into() } else if todo.len() == 1 { format!("Stage {}", todo[0].path) } else { format!("Stage {} files", todo.len()) };
            // Luôn ghi đích danh từ cùng một lần đọc trạng thái — tệp (bí mật) sinh ra sau lúc
            // xem hộp không lọt vào.
            let mut a: Vec<String> = vec!["add".into(), "-A".into(), "--".into()];
            a.extend(todo.iter().map(|f| f.path.clone()));
            plan.steps.push(step(a));
            return Ok(plan);
        }
        if op == "unstage" {
            plan.quiet = true;
            // Tệp xung đột không bỏ stage được (git báo "unmerged") — bỏ qua chúng.
            let todo: Vec<&StFile> = pick.iter().copied().filter(|f| f.xy != "??" && f.xy != "UU" && x0(f) != Some(b'.')).collect();
            if todo.is_empty() {
                block!("No files are staged.");
            }
            plan.title = if all { "Unstage all files".into() } else if todo.len() == 1 { format!("Unstage {}", todo[0].path) } else { format!("Unstage {} files", todo.len()) };
            let mut a: Vec<String> = vec!["restore".into(), "--staged".into(), "--".into()];
            for f in &todo {
                a.push(f.path.clone());
                if let Some(o) = &f.orig {
                    a.push(o.clone());
                }
            }
            plan.steps.push(step(a));
            return Ok(plan);
        }

        // Bỏ thay đổi chưa stage (khung Unstaged): tệp đã theo dõi lấy lại bản trong index
        // (`restore --worktree`, phần đã stage giữ nguyên), tệp chưa theo dõi bị xoá (`clean -f`).
        // Mất là mất hẳn nên luôn qua hộp xác nhận. Tệp bí mật chưa theo dõi không bao giờ xoá từ
        // trang; tệp xung đột thì sửa hoặc Abort chứ không discard.
        let conflict = pick.iter().copied().find(|f| f.xy == "UU");
        if let Some(c) = conflict {
            if pick.len() == 1 {
                block!("{} is conflicted — fix it and Mark resolved, or Abort the {}.", c.path, s.op.unwrap_or("merge"));
            }
        }
        let mut todo: Vec<&StFile> = pick.iter().copied().filter(|f| f.xy == "??" || (f.xy != "UU" && x1(f) != Some(b'.'))).collect();
        let secret: Vec<&StFile> = todo.iter().copied().filter(|f| f.xy == "??" && is_secret(&f.path)).collect();
        if !secret.is_empty() && !all {
            block!("{} is an untracked secret file — this page will not delete it.", secret[0].path);
        }
        if !secret.is_empty() {
            todo.retain(|f| !(f.xy == "??" && is_secret(&f.path)));
            plan.warn.push(format!("Keeping {} untracked secret file(s): {}.", secret.len(), first3(&secret)));
        }
        if todo.is_empty() {
            block!("Nothing to discard.");
        }
        let tracked: Vec<&StFile> = todo.iter().copied().filter(|f| f.xy != "??").collect();
        let untracked: Vec<&StFile> = todo.iter().copied().filter(|f| f.xy == "??").collect();
        plan.title = if all { "Discard all unstaged changes".into() } else if todo.len() == 1 { format!("Discard changes in {}", todo[0].path) } else { format!("Discard changes in {} files", todo.len()) };
        if !tracked.is_empty() {
            let mut a: Vec<String> = vec!["restore".into(), "--worktree".into(), "--".into()];
            a.extend(tracked.iter().map(|f| f.path.clone()));
            plan.steps.push(step(a));
        }
        if !untracked.is_empty() {
            let mut a: Vec<String> = vec!["clean".into(), "-f".into(), "--".into()];
            a.extend(untracked.iter().map(|f| f.path.clone()));
            plan.steps.push(step(a));
        }
        plan.warn.push("Discarded changes cannot be recovered — git keeps no copy of them.".into());
        if !untracked.is_empty() {
            plan.warn.push(format!("{} untracked file(s) will be deleted from disk.", untracked.len()));
        }
        if tracked.iter().any(|f| x0(f) != Some(b'.')) {
            plan.warn.push("Staged changes in these files are kept — only the unstaged part is discarded.".into());
        }
        if conflict.is_some() {
            plan.warn.push("Conflicted files are left as they are.".into());
        }
        // Danh sách tệp đổi sau khi xem hộp xác nhận → không bỏ thứ PO chưa thấy.
        plan.expect.push_str(&format!("#{}", hash12(todo.iter().map(|f| format!("{}{}", f.xy, f.path)).collect())));
        return Ok(plan);
    }

    // Gỡ worktree (chuột phải ở thanh trái), tuỳ chọn xoá luôn nhánh local của nó. Chỉ gỡ cây
    // sạch: tệp chưa commit mất là mất hẳn. Nhánh còn commit không nằm ở remote hay nhánh
    // khác thì bắt tick ô xác nhận, và in SHA để lấy lại.
    if op == "remove-wt" {
        if t.wt.is_empty() {
            block!("The main worktree cannot be removed.");
        }
        let name = wt_short_name(&t.wt).to_string();
        let home = t.main_path();
        if !wt_removal(ctx, &t, &s, &mut plan, false).await {
            return Ok(plan);
        }
        plan.title = format!("Remove worktree {name}");
        let delete_branch = truthy(body.get("deleteBranch"));
        if delete_branch {
            let w = t.wts.extra.iter().find(|x| x.rel == t.wt);
            let Some(b) = w.and_then(|w| w.branch.clone()) else { block!("{name} is on a detached HEAD — there is no branch to delete.") };
            if is_shared(&b) {
                block!("{b} is a shared branch — it is never deleted from here.");
            }
            // Commit chỉ có ở nhánh này: không nằm trên remote nào, không nằm trên nhánh local khác.
            let only = count_rev(ctx, dir, &[&b, "--not", "--remotes", &format!("--exclude={b}"), "--branches"]).await;
            let Some(only) = only else { block!("Could not check whether {b} has commits found nowhere else — not deleting it.") };
            if only != 0 {
                plan.warn.push(format!("{only} commit(s) exist only on {b}. To get them back later (until git gc): git branch {b} {oid}"));
                plan.ack = Some(format!("I understand the {only} commit(s) found only on {b} will no longer be on any branch."));
            } else {
                plan.warn.push(format!("Every commit of {b} is already on a remote or another branch — nothing is lost."));
            }
            if let Some(up) = &s.upstream {
                plan.warn.push(format!("The remote branch {up} is not deleted."));
            }
            plan.steps.push(step(["branch", "-D", b.as_str()]).at(&home, None, "main worktree"));
            plan.title.push_str(&format!(" and branch {b}"));
        }
        plan.removed_wt = Some(t.wt.clone());
        plan.removed_path = Some(dir.to_string());
        plan.expect.push_str(&format!("#rm:{}", if delete_branch { 1 } else { 0 }));
        return Ok(plan);
    }

    // Xoá nhánh (chuột phải ở thanh trái). Nhánh local: không phải nhánh đang mở ở worktree nào.
    // Nhánh remote: git push --delete. Commit chỉ có ở nhánh bị xoá (không nằm trên nhánh local
    // hay remote nào khác) thì bắt tick ô xác nhận và in SHA để lấy lại. `expect` kèm SHA của
    // nhánh: nhánh đổi giữa lúc xem hộp và lúc bấm thì dừng.
    if op == "delete-branch" || op == "delete-remote" {
        let local = op == "delete-branch";
        let rf = pick_ref(&br, body.get("branch"))?;
        if rf.local != local {
            bail!("Branch {} not found — refresh and try again.", shown(body.get("branch")));
        }
        if is_shared(&rf.short) {
            block!("{} is a shared branch — it is never deleted from here.", rf.short);
        }
        let full = format!("refs/{}/{}", if local { "heads" } else { "remotes" }, rf.name);
        let boid = git_out(ctx, dir, &["rev-parse", "--verify", "--quiet", &full], T_DEFAULT).await;
        if boid.is_empty() {
            bail!("Branch {} not found — refresh and try again.", rf.name);
        }
        let lb = br.local(&rf.name);
        if local {
            if Some(&rf.name) == s.branch.as_ref() {
                block!("{} is the current branch — switch to another branch first.", rf.name);
            }
            if let Some(b) = lb.filter(|b| !b.wt_path.is_empty()) {
                block!("{} is checked out in {} — switch that worktree to another branch or remove it first.", rf.name, b.wt_path);
            }
        }
        let ex = format!("--exclude={}", rf.name);
        let only = if local {
            count_rev(ctx, dir, &[&full, "--not", "--remotes", &ex, "--branches"]).await
        } else {
            count_rev(ctx, dir, &[&full, "--not", "--branches", &ex, "--remotes"]).await
        };
        let Some(only) = only else { block!("Could not check whether {} has commits found nowhere else — not deleting it.", rf.name) };
        if only != 0 {
            plan.warn.push(format!("{only} commit(s) exist only on {}. To get them back later (until git gc): git branch {} {boid}", rf.name, rf.short));
            plan.ack = Some(format!("I understand the {only} commit(s) found only on {} will no longer be on any branch.", rf.name));
        } else {
            plan.warn.push(format!("Every commit of {} is already on another branch — nothing is lost.", rf.name));
        }
        if local {
            if let Some(b) = lb {
                if !b.upstream.is_empty() && b.track != "[gone]" {
                    plan.warn.push(format!("The remote branch {} is not deleted.", b.upstream));
                }
            }
            plan.steps.push(step(["branch", "-D", rf.name.as_str()]));
            plan.title = format!("Delete branch {}", rf.name);
        } else {
            let remote = rf.remote.clone().unwrap_or_default();
            plan.warn.push(format!("This deletes {} on {remote} for everyone — an open pull request from it gets closed. Checked against your last fetch.", rf.short));
            let by: Vec<&str> = br.local.iter().filter(|x| x.upstream == rf.name).map(|x| x.name.as_str()).collect();
            if !by.is_empty() {
                plan.warn.push(format!("Local branch {} tracks it — the local branch is kept.", by.join(", ")));
            }
            plan.steps.push(step(["push", remote.as_str(), "--delete", &format!("refs/heads/{}", rf.short)]).timeout(120000).progress());
            plan.title = format!("Delete {} from {remote}", rf.short);
        }
        plan.expect.push_str(&format!("#del:{}@{boid}", rf.name));
        return Ok(plan);
    }

    // Commit (nếu còn thay đổi) rồi merge nhánh của worktree này vào develop — bước "xong việc
    // → merge về develop" của gitflow. Merge chạy ở worktree đang giữ develop, luôn --no-ff,
    // không push. Xung đột thì để nguyên ở worktree develop để sửa tại đó: không bao giờ merge
    // develop ngược vào nhánh feat (PR feat → staging sẽ kéo theo cả develop).
    // Bản thiết kế lại: `into` đổi đích merge sang base của agent; mọi kiểm tra giữ nguyên.
    if op == "ship" {
        let into: String = match body.get("into") {
            None | Some(Value::Null) => "develop".into(),
            Some(Value::String(x)) if x.is_empty() => "develop".into(),
            Some(Value::String(x)) => {
                if x.starts_with('-') || !br.has_local(x) {
                    bail!("Branch {x} not found — refresh and try again.");
                }
                x.clone()
            }
            Some(v) => bail!("Branch {v} not found — refresh and try again."),
        };
        let custom = body.get("into").map(|v| truthy(Some(v))).unwrap_or(false);
        if s.branch.is_none() {
            block!("Detached HEAD — switch to a branch first.");
        }
        if is_shared(&sbranch) {
            block!("{sbranch} is a shared branch — only feature branches are merged into {into}.");
        }
        if custom {
            if sbranch == into {
                block!("Cannot merge a branch into itself.");
            }
            // Luật của nút Merge: repo gitflow không merge vào main/staging/prod từ trang.
            if r.gitflow && is_protected(&into) {
                block!("{into} only accepts changes through a pull request.");
            }
        }
        if s.conflicts != 0 {
            block!("{} file(s) still conflicted.", s.conflicts);
        }
        let wts = &t.wts;
        let main_holds = wts.main.as_ref().map(|w| w.branch.as_deref() == Some(into.as_str())).unwrap_or(false);
        let holder = if main_holds { wts.main.as_ref() } else { wts.extra.iter().find(|w| w.branch.as_deref() == Some(into.as_str())) };
        let Some(holder) = holder else { block!("{into} is not checked out in any worktree — switch the main worktree to {into}, then try again.") };
        let dev_wt = if main_holds { String::new() } else { holder.rel.clone() };
        let dev_at = if dev_wt.is_empty() { "main worktree".to_string() } else { wt_short_name(&dev_wt).to_string() };
        let here = if t.wt.is_empty() { "main worktree".to_string() } else { wt_short_name(&t.wt).to_string() };
        let d2 = git_status(ctx, &holder.path, "no", usize::MAX).await;
        if let Some(e) = &d2.error {
            bail!("{e}");
        }
        if let Some(o) = d2.op {
            block!("A {o} is in progress in {dev_at} ({into}) — finish or abort it there first.");
        }
        // git không merge khi index của nhánh đích khác HEAD.
        let staged: Vec<&StFile> = d2.files.iter().filter(|f| !f.xy.starts_with('.')).collect();
        if !staged.is_empty() {
            block!("{dev_at} ({into}) has {} staged file(s): {} — commit or unstage them there first; git does not merge on top of them.", staged.len(), first3(&staged));
        }

        // Phần commit: "staged" = như nút Commit; "all" = stage mọi thay đổi trước (bỏ tệp bí mật chưa theo dõi).
        let mode = if body.get("mode").and_then(Value::as_str) == Some("all") { "all" } else { "staged" };
        let x1 = |f: &StFile| f.xy.as_bytes().get(1).copied();
        let x0 = |f: &StFile| f.xy.as_bytes().first().copied();
        let mut todo: Vec<&StFile> = Vec::new();
        if mode == "all" {
            todo = s.files.iter().filter(|f| f.xy == "??" || x1(f) != Some(b'.')).collect();
            let secret: Vec<&StFile> = todo.iter().copied().filter(|f| f.xy == "??" && is_secret(&f.path)).collect();
            if !secret.is_empty() {
                todo.retain(|f| !(f.xy == "??" && is_secret(&f.path)));
                plan.warn.push(format!("Skipping {} untracked secret file(s): {} — add them to .gitignore.", secret.len(), first3(&secret)));
            }
        }
        let in_commit: Vec<&StFile> = s.files.iter().filter(|f| (f.xy != "??" && x0(f) != Some(b'.')) || todo.iter().any(|x| std::ptr::eq(*x, *f))).collect();
        if !in_commit.is_empty() {
            let msg = match commit_message(body) {
                Ok(a) => a,
                Err(e) => block!("{e}"),
            };
            let who = match commit_author(ctx, dir).await {
                Ok(w) => w,
                Err(e) => block!("{e}"),
            };
            if !todo.is_empty() {
                let mut a: Vec<String> = vec!["add".into(), "-A".into(), "--".into()];
                a.extend(todo.iter().map(|f| f.path.clone()));
                plan.steps.push(step(a).where_(&here));
            }
            plan.steps.push(step(msg).timeout(120000).where_(&here));
            plan.warn.push(format!("{} file(s) in the commit on {sbranch} · author {who}", in_commit.len()));
            let secret: Vec<&StFile> = in_commit.iter().copied().filter(|f| is_secret(&f.path)).collect();
            if !secret.is_empty() {
                plan.warn.push(format!("Secret files in this commit: {}. Once in history they are very hard to remove.", first3(&secret)));
                plan.ack = Some("I have opened these files and I am sure they contain no passwords, tokens or keys.".into());
            }
        }
        let left = s.files.len() - in_commit.len();
        if left != 0 {
            plan.warn.push(format!("{left} file(s) stay uncommitted in {here} — they are not merged."));
        }

        // Tệp sửa dở ở nhánh đích mà merge không đụng tới thì git giữ nguyên, kể cả khi xung đột rồi --abort.
        // Chỉ chặn khi merge sẽ ghi đè lên đúng những tệp đó.
        if !d2.files.is_empty() {
            let mut touched: Vec<String> = Vec::new();
            let mut ranges = vec![format!("{into}...{sbranch}")];
            if let (true, true, Some(up)) = (d2.behind != 0, truthy(body.get("ffDevelop")), &d2.upstream) {
                ranges.push(format!("{into}...{up}"));
            }
            for range in &ranges {
                let g = git(ctx, dir, &["diff", "--name-only", "--no-renames", range, "--"], 10000).await;
                if !g.ok {
                    block!("Could not read which files the merge changes — {dev_at} ({into}) has {} uncommitted file(s), so not merging without being sure.", d2.files.len());
                }
                touched.extend(g.out.lines().filter(|l| !l.is_empty()).map(str::to_string));
            }
            for f in &in_commit {
                touched.push(f.path.clone());
                touched.extend(f.orig.clone());
            }
            let hits = |a: &str, b: &str| a == b || a.strip_prefix(b).is_some_and(|x| x.starts_with('/')) || b.strip_prefix(a).is_some_and(|x| x.starts_with('/'));
            let clash: Vec<&StFile> = d2.files.iter().filter(|f| touched.iter().any(|p| hits(p, &f.path))).collect();
            if !clash.is_empty() {
                let link = clash.iter().find(|f| f.path == "node_modules" || f.path.ends_with("/node_modules"));
                let hint = link.map(|f| format!(" {} was committed as a link by mistake: run \"git rm --cached {}\" there and commit.", f.path, f.path)).unwrap_or_default();
                block!("{dev_at} ({into}) has uncommitted changes in {} file(s) this merge also changes: {} — commit or stash them there first.{hint}", clash.len(), first3(&clash));
            }
            let kept: Vec<&StFile> = d2.files.iter().collect();
            plan.warn.push(format!("{} uncommitted file(s) in {dev_at} ({into}) stay as they are: {}. This merge does not touch them.", kept.len(), first3(&kept)));
        }

        let n = count_rev(ctx, dir, &[&format!("{into}..{sbranch}")]).await;
        if in_commit.is_empty() && n == Some(0) {
            block!("{into} already contains every commit of {sbranch} — nothing to commit or merge.");
        }
        let d2up = d2.upstream.clone().unwrap_or_else(|| "null".into());
        if d2.behind != 0 && truthy(body.get("ffDevelop")) {
            if d2.ahead != 0 {
                block!("{into} has diverged from {d2up} (↑{} ↓{}) — pull {into} with merge first.", d2.ahead, d2.behind);
            }
            plan.steps.push(step(["merge", "--ff-only", d2up.as_str()]).at(&holder.path, Some(&into), &dev_at));
        } else if d2.behind != 0 {
            plan.warn.push(format!("Local {into} is {} commit(s) behind {d2up} — pull {into} before you push it.", d2.behind));
        }
        plan.steps.push(step(["merge", "--no-ff", "--no-edit", sbranch.as_str()]).at(&holder.path, Some(&into), &dev_at));
        if let Some(n) = n {
            plan.warn.insert(0, format!("Brings {} commit(s) from {sbranch} into {into}.", n + if in_commit.is_empty() { 0 } else { 1 }));
        }
        plan.warn.push(format!("Nothing is pushed — push {into} when you are ready."));
        plan.title = if in_commit.is_empty() { format!("Merge {sbranch} into {into}") } else { format!("Commit & merge {sbranch} into {into}") };
        plan.dev_wt = Some(dev_wt);
        plan.dev_dir = Some(holder.path.clone());
        // Tệp sẽ commit, cách chọn, hay develop đổi sau lúc xem hộp → bắt xem lại.
        let mut lines = vec![mode.to_string(), if truthy(body.get("ffDevelop")) { "ff".to_string() } else { String::new() }];
        lines.extend(in_commit.iter().map(|f| format!("{}{}", f.xy, f.path)));
        plan.expect.push_str(&format!("|{into}@{}#{}", d2.oid.clone().unwrap_or_default(), hash12(lines)));
        if custom {
            plan.into = Some(into.clone());
        }
        plan.post = Post::Ship { into, holder: holder.path.clone() };
        return Ok(plan);
    }

    if op == "commit" {
        if s.branch.is_none() {
            block!("Detached HEAD — create or switch to a branch before committing.");
        }
        if r.gitflow && is_protected(&sbranch) {
            block!("{sbranch} only accepts changes through a pull request — create a feat branch and commit there.");
        }
        if s.conflicts != 0 {
            block!("{} file(s) still conflicted.", s.conflicts);
        }
        if s.staged == 0 {
            block!("Nothing staged — move files to Staged first.");
        }
        let msg = match commit_message(body) {
            Ok(a) => a,
            Err(e) => block!("{e}"),
        };
        let who = match commit_author(ctx, dir).await {
            Ok(w) => w,
            Err(e) => block!("{e}"),
        };
        let staged: Vec<&StFile> = s.files.iter().filter(|f| f.xy != "??" && !f.xy.starts_with('.')).collect();
        plan.warn.push(format!("{} file(s) in this commit · author {who}", staged.len()));
        let secret: Vec<&StFile> = staged.iter().copied().filter(|f| is_secret(&f.path)).collect();
        if !secret.is_empty() {
            plan.warn.push(format!("Secret files in this commit: {}. Once in history they are very hard to remove.", first3(&secret)));
            plan.ack = Some("I have opened these files and I am sure they contain no passwords, tokens or keys.".into());
        }
        if s.unstaged != 0 || s.untracked != 0 {
            plan.warn.push("Unstaged files are not part of this commit — they stay in the working tree.".into());
        }
        if sbranch == "develop" {
            plan.warn.push("Committing straight to develop — usually you work on a feat branch and merge it in.".into());
        }
        plan.title = format!("Commit to {sbranch}");
        plan.steps.push(step(msg).timeout(120000)); // hook (lint…) có thể chạy lâu
        // Danh sách tệp stage đổi sau khi xem hộp xác nhận → không commit thứ PO chưa thấy.
        plan.expect.push_str(&format!("#{}", hash12(staged.iter().map(|f| format!("{}{}", &f.xy[..1], f.path)).collect())));
        return Ok(plan);
    }

    // Checkout một commit = HEAD tách rời ở đó (switch --detach): xem, build, chạy thử bản cũ. Không nhánh nào bị đổi.
    if op == "checkout" {
        let sha = body.get("sha").and_then(Value::as_str).filter(|x| is_sha(x)).unwrap_or("");
        if sha.is_empty() {
            block!("No commit selected.");
        }
        let full = git_out(ctx, dir, &["rev-parse", "-q", "--verify", &format!("{sha}^{{commit}}")], 3000).await;
        if full.is_empty() {
            block!("Commit {} not found — click Refresh.", short8(sha));
        }
        let f8 = short8(&full).to_string();
        if full == oid {
            block!("{}", if s.branch.is_some() { format!("{sbranch} is already at {f8} — nothing to check out.") } else { format!("HEAD is already at {f8}.") });
        }
        let lost = lost_detached().await;
        warn_leave_detached(&mut plan, lost);
        let at: Vec<String> = git(ctx, dir, &["for-each-ref", "--points-at", &full, "--format=%(refname:short)", "refs/heads"], 3000)
            .await
            .out
            .split('\n')
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect();
        plan.title = format!("Checkout {f8} (detached HEAD)");
        plan.steps.push(step(["switch", "--detach", full.as_str()]).timeout(60000));
        plan.warn.push(format!("HEAD will point at commit {f8}, not at a branch — fine for reading, building or testing an old version. New commits here belong to no branch: use New branch… to keep them. Switch to a branch in the sidebar to go back."));
        if !at.is_empty() {
            plan.warn.push(format!(
                "{} point{} at this commit — switch to {} instead if you want to commit.",
                at.join(", "),
                if at.len() == 1 { "s" } else { "" },
                if at.len() == 1 { "that branch" } else { "one of them" }
            ));
        }
        if s.tracked != 0 {
            plan.warn.push(format!("{} uncommitted file(s) will carry over (git refuses if they clash with the files of that commit).", s.tracked));
        }
        return Ok(plan);
    }

    // Revert = thêm một commit đảo ngược commit cũ; lịch sử giữ nguyên nên an toàn cả khi đã push.
    if op == "revert" {
        if s.branch.is_none() {
            block!("Detached HEAD — switch to a branch before reverting.");
        }
        if r.gitflow && is_protected(&sbranch) {
            block!("{sbranch} only accepts changes through a pull request — revert on a feat branch and merge it in.");
        }
        if let Some(m) = need_clean("revert") {
            block!("{m}");
        }
        let sha = body.get("sha").and_then(Value::as_str).filter(|x| re!(r"^[0-9a-fA-F]{7,40}$").is_match(x)).unwrap_or("");
        if sha.is_empty() {
            block!("No commit selected.");
        }
        let full = git_out(ctx, dir, &["rev-parse", "-q", "--verify", &format!("{sha}^{{commit}}")], 3000).await;
        if full.is_empty() {
            block!("Commit {} not found — click Refresh.", short8(sha));
        }
        let f8 = short8(&full).to_string();
        if !git(ctx, dir, &["merge-base", "--is-ancestor", &full, "HEAD"], 5000).await.ok {
            block!("{f8} is not part of {sbranch} — only commits already on the current branch can be reverted.");
        }
        let info = git_out(ctx, dir, &["log", "-1", "--format=%P%x00%s", &full], 3000).await;
        let mut it = info.split('\0');
        let (parents, subj) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
        let n_par = if parents.is_empty() { 0 } else { parents.split(' ').count() };
        if n_par == 0 {
            block!("Reverting the first commit of the repository is not supported — it would delete the files the project started with.");
        }
        let who = match commit_author(ctx, dir).await {
            Ok(w) => w,
            Err(e) => block!("{e}"),
        };
        plan.title = format!("Revert {f8} on {sbranch}");
        let mut a: Vec<String> = vec!["revert".into(), "--no-edit".into()];
        if n_par > 1 {
            a.extend(["-m".to_string(), "1".to_string()]);
        }
        a.push(full.clone());
        plan.steps.push(step(a).timeout(120000));
        plan.warn.push(format!("Adds a new commit \"Revert \"{subj}\"\" on top of {sbranch} · author {who}. Nothing is rewritten — safe even if the commit is already pushed."));
        if n_par > 1 {
            plan.warn.push("This is a merge commit — it is reverted against its first parent (-m 1), undoing everything the merge brought in. Merging that branch again later will NOT bring those changes back; you would have to revert this revert.".into());
        }
        plan.warn.push("If later commits changed the same lines, the revert stops with conflicts — fix them, then Continue or Abort.".into());
        plan.expect.push_str(&format!("#{full}"));
        return Ok(plan);
    }

    if op == "stash" {
        if s.files.is_empty() {
            block!("Working tree is clean — nothing to stash.");
        }
        let msg = body
            .get("message")
            .and_then(Value::as_str)
            .map(|m| js_slice(&re!(r"\s+").replace_all(m.trim(), " "), 200).to_string())
            .unwrap_or_default();
        plan.title = format!("Stash changes on {}", if sbranch.is_empty() { "detached HEAD" } else { &sbranch });
        let mut what = Vec::new();
        if s.tracked != 0 {
            what.push(format!("{} tracked file(s)", s.tracked));
        }
        if s.untracked != 0 {
            what.push(format!("{} untracked file(s)/folder(s)", s.untracked));
        }
        plan.warn.push(format!("Stashes {} — the working tree becomes clean; restore with Pop.", what.join(" and ")));
        plan.warn.push("The stash list is shared by every worktree of this repository.".into());
        let secret: Vec<&StFile> = s.files.iter().filter(|f| f.xy == "??" && is_secret(&f.path)).collect();
        if !secret.is_empty() {
            plan.warn.push(format!("The stash also takes untracked secret files: {} — apps reading them will miss their config until you Pop.", first3(&secret)));
            plan.ack = Some("I understand these files leave the working tree until I Pop.".into());
        }
        let mut a: Vec<String> = vec!["stash".into(), "push".into(), "--include-untracked".into()];
        if !msg.is_empty() {
            a.extend(["-m".to_string(), msg]);
        }
        plan.steps.push(step(a));
        // Tệp sinh ra sau lúc xem hộp cũng bị cất — đổi danh sách thì bắt bấm lại.
        plan.expect.push_str(&format!("#{}", hash12(s.files.iter().map(|f| format!("{}{}", f.xy, f.path)).collect())));
        return Ok(plan);
    }

    if op == "pop" {
        struct Item {
            hash: String,
            rf: String,
            subject: String,
        }
        let items: Vec<Item> = git_lines(ctx, dir, &["stash", "list", "--format=%H%x09%gd%x09%gs"])
            .await
            .iter()
            .map(|ln| {
                let mut f = ln.split('\t');
                Item { hash: f.next().unwrap_or("").into(), rf: f.next().unwrap_or("").into(), subject: f.collect::<Vec<_>>().join("\t") }
            })
            .collect();
        if items.is_empty() {
            block!("No stashes.");
        }
        // Chọn theo hash chứ không theo stash@{n}: có stash mới chen vào thì số thứ tự trôi.
        let it = if truthy(body.get("hash")) { items.iter().find(|x| Some(x.hash.as_str()) == body["hash"].as_str()) } else { items.first() };
        let Some(it) = it else { block!("This stash no longer exists — click Refresh.") };
        if s.conflicts != 0 {
            block!("{} file(s) still conflicted.", s.conflicts);
        }
        plan.title = format!("Pop {}", it.rf);
        plan.warn.push(format!("Restores: {}", it.subject));
        if let Some(m) = re!(r"^(?:WIP on|On) ([^:]+):").captures(&it.subject) {
            let from = &m[1];
            if Some(from) != s.branch.as_deref() {
                plan.warn.push(format!("This stash was made on {from}; you are on {}.", if sbranch.is_empty() { "detached HEAD" } else { &sbranch }));
            }
        }
        if s.tracked != 0 {
            plan.warn.push(format!("{} uncommitted file(s) — pop may conflict; if so, git keeps the stash.", s.tracked));
        }
        plan.warn.push("A clean pop removes the stash from the list.".into());
        plan.steps.push(step(["stash", "pop", it.rf.as_str()]));
        return Ok(plan);
    }

    // ── Phần thêm của bản thiết kế lại ──
    if op == "discard-hunk" {
        return crate::marks::plan_discard_hunk(ctx, &t, &s, plan, body).await;
    }
    if op == "archive-agent" {
        return crate::agent::plan_archive(ctx, &t, &s, plan, body).await;
    }
    if op == "restore-agent" {
        return crate::agent::plan_restore(ctx, &t, &s, plan, body).await;
    }

    Err(bad(format!("Unknown operation: {}", shown(body.get("op")))))
}
