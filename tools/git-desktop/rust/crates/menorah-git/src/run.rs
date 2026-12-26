//! Chạy một thao tác ghi: `POST /api/git/run`. Lệnh ghi phải đi qua hộp xác nhận — dry run trả
//! kế hoạch + `expect`, lần chạy thật gửi lại `expect` và server lập lại kế hoạch để so.

use crate::ctx::Ctx;
use crate::exec::{git, git_lines, git_on, git_raw, Extra, GitOut};
use crate::plan::{cmd_text, git_plan, plan_view, Plan, Post};
use crate::repos::{git_identity, git_list, git_status, git_target, Repo, Target};
use crate::util::{bail, bstr, dirname, exists, hide_cred, join, js_slice, js_string, now_ms, re, truthy, utf16_len, R};
use serde_json::{json, Value};

const GIT_QUICK_OPS: [&str; 3] = ["fetch", "stage", "unstage"]; // chạy ngay, không qua hộp xác nhận

/// Thêm `.worktrees` vào `.git/info/exclude` (chỉ ở máy này) nếu chưa có. Trả dòng ghi chú.
pub(crate) async fn ensure_worktree_exclude(ctx: &Ctx, dir: &str) -> Option<String> {
    let common = git(ctx, dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"], 3000).await.out.trim().to_string();
    if common.is_empty() {
        return None;
    }
    let f = join(&join(&common, "info"), "exclude");
    let txt = std::fs::read_to_string(&f).unwrap_or_default();
    if re!(r"(?m)^/?\.worktrees/?$").is_match(&txt) {
        return None;
    }
    let _ = std::fs::create_dir_all(dirname(&f));
    let sep = if !txt.is_empty() && !txt.ends_with('\n') { "\n" } else { "" };
    // Bản gốc ném lỗi khi không ghi được; ở đây bỏ qua ghi chú — worktree vẫn tạo được.
    std::fs::write(&f, format!("{txt}{sep}.worktrees\n")).ok()?;
    Some(format!("Add .worktrees to {f}"))
}

/// Worktree mới không có node_modules. Bật `linkNodeModules` ở git.json thì nối symlink về
/// cây chính cho mọi thư mục có package.json được theo dõi (sâu tối đa 3 tầng), để chạy được ngay.
pub(crate) async fn link_node_modules(ctx: &Ctx, repo: &Repo, wt_dir: &str) -> Vec<String> {
    if !crate::settings::link_deps_for(ctx, repo) {
        return vec![];
    }
    let apps: Vec<String> = git_lines(ctx, wt_dir, &["ls-files", "--", "package.json", "*/package.json", "*/*/package.json", "*/*/*/package.json"])
        .await
        .iter()
        .map(|f| match f.rfind('/') {
            Some(i) => f[..i].to_string(),
            None => String::new(),
        })
        .take(40)
        .collect();
    let mut done = Vec::new();
    for a in apps {
        let from = join(&join(&repo.dir, &a), "node_modules");
        let to = join(&join(wt_dir, &a), "node_modules");
        if !exists(&from) || exists(&to) || !exists(&join(&join(wt_dir, &a), "package.json")) {
            continue;
        }
        if symlink_dir(&from, &to).is_ok() {
            done.push(format!("{}/node_modules", if a.is_empty() { "." } else { &a }));
        }
    }
    exclude_links(ctx, wt_dir, &done.iter().map(|p| p.trim_start_matches("./").to_string()).collect::<Vec<_>>()).await;
    done
}

/// Ghi các link node_modules vào `.git/info/exclude`. Mẫu `node_modules/` trong .gitignore chỉ khớp thư mục,
/// không khớp symlink: thiếu dòng này thì `git add -A` commit luôn link, merge xong nó đè lên node_modules
/// thật của cây chính và cây chính "có tệp chưa commit" mãi. Trả `true` khi tệp có thêm dòng mới.
pub(crate) async fn exclude_links(ctx: &Ctx, dir: &str, paths: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let common = git(ctx, dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"], 3000).await.out.trim().to_string();
    if common.is_empty() {
        return false;
    }
    let f = join(&join(&common, "info"), "exclude");
    let mut txt = std::fs::read_to_string(&f).unwrap_or_default();
    let before = txt.len();
    for p in paths {
        let line = format!("/{p}");
        if !txt.lines().any(|l| l.trim() == line) {
            if !txt.is_empty() && !txt.ends_with('\n') {
                txt.push('\n');
            }
            txt.push_str(&line);
            txt.push('\n');
        }
    }
    if txt.len() == before {
        return false;
    }
    let _ = std::fs::create_dir_all(dirname(&f));
    std::fs::write(&f, txt).is_ok()
}

/// Tệp mới này là link node_modules do `link_node_modules` tạo (trỏ đúng về cây chính)?
pub(crate) fn is_module_link(repo_dir: &str, wt_dir: &str, path: &str) -> bool {
    (path == "node_modules" || path.ends_with("/node_modules"))
        && std::fs::read_link(join(wt_dir, path)).is_ok_and(|to| to == std::path::Path::new(&join(repo_dir, path)))
}

#[cfg(unix)]
pub(crate) fn symlink_dir(from: &str, to: &str) -> std::io::Result<()> {
    std::os::unix::fs::symlink(from, to)
}
#[cfg(windows)]
pub(crate) fn symlink_dir(from: &str, to: &str) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(from, to)
}

const PROGRESS: &str = r"^(?:remote: )?(Enumerating objects|Counting objects|Compressing objects|Writing objects|Receiving objects|Resolving deltas|Unpacking objects)\b";

/// Dòng tiến độ của git: "Writing objects:  45% (9/20), 1.20 MiB | 2.30 MiB/s", nối nhau bằng \r.
fn progress_of(chunk: &str, live: &mut Value) {
    let Some(line) = chunk.split(['\r', '\n']).map(str::trim).rfind(|l| !l.is_empty()) else { return };
    // Dòng không phải tiến độ ("Total 3 (delta 0)…", "remote: …") thì giữ giai đoạn/phần trăm trước đó.
    live["line"] = json!(js_slice(&hide_cred(line), 200));
    if let Some(m) = re!(PROGRESS).captures(line) {
        live["phase"] = json!(&m[1]);
        live["pct"] = match re!(r":\s+(\d{1,3})%").captures(line) {
            Some(p) => json!(p[1].parse::<u32>().unwrap_or(0).min(100)),
            None => Value::Null,
        };
    }
}

/// Bỏ các dòng tiến độ khỏi output lưu vào Command history — chỉ giữ thông báo thật của git/remote.
fn drop_progress(err: &str) -> String {
    err.split('\n')
        .map(|l| l.rsplit('\r').next().unwrap_or(""))
        .filter(|l| !re!(PROGRESS).is_match(l.trim()) && !re!(r"^(?:remote: )?(Delta compression using|Total \d)").is_match(l.trim()))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) async fn head_branch(ctx: &Ctx, dir: &str) -> Option<String> {
    let r = git(ctx, dir, &["symbolic-ref", "-q", "--short", "HEAD"], 3000).await;
    r.ok.then(|| r.out.trim().to_string())
}

/// Giữ khoá repo tới khi lệnh xong (kể cả khi lỗi giữa chừng).
pub(crate) struct RepoLock<'a> {
    ctx: &'a Ctx,
    key: String,
}

impl<'a> RepoLock<'a> {
    /// Khoá repo từ lúc lập kế hoạch tới hết lệnh: hai lệnh từ trang không chen nhau giữa
    /// bước soát luật và bước chạy. Git CLI/GUI ngoài trang thì không khoá được — nên còn
    /// so HEAD với lúc PO xem hộp xác nhận, và trước từng bước.
    pub fn take(ctx: &'a Ctx, key: &str) -> R<Self> {
        if !ctx.busy.lock().unwrap().insert(key.to_string()) {
            bail!("This repository is already running another command — wait for it to finish.");
        }
        Ok(RepoLock { ctx, key: key.to_string() })
    }
}

impl Drop for RepoLock<'_> {
    fn drop(&mut self) {
        self.ctx.busy.lock().unwrap().remove(&self.key);
        self.ctx.running.lock().unwrap().remove(&self.key);
    }
}

/// Output một bước cho Command history: stdout + stderr, giấu mật khẩu trong URL.
pub(crate) fn step_out(res: &GitOut) -> String {
    let mut all = res.out.clone();
    if !res.err.is_empty() {
        if !all.is_empty() {
            all.push('\n');
        }
        all.push_str(&res.err);
    }
    let out = hide_cred(all.trim_end());
    if out.is_empty() && res.code == json!("timeout") {
        return "Timed out — check the network or your SSH key (this page cannot enter passwords).".into();
    }
    out
}

pub(crate) async fn git_run(ctx: &Ctx, body: &Value) -> R<Value> {
    let op = bstr(body, "op");
    // Tạo worktree cho agent: chỉ cộng thêm nên chạy ngay, không qua hộp xác nhận (03 mục 4).
    if op == "agent-wt" {
        return crate::agent::agent_wt(ctx, body).await;
    }
    if truthy(body.get("dryRun")) {
        return Ok(plan_view(&git_plan(ctx, body).await?, true, None));
    }
    // Lệnh ghi phải đi qua hộp xác nhận: không có `expect` (lấy từ dry-run) thì không chạy.
    if !GIT_QUICK_OPS.contains(&op) && !body.get("expect").map(Value::is_string).unwrap_or(false) {
        bail!("Missing confirmation step — call dryRun first.");
    }
    // Khôi phục agent: worktree chưa có lại nên chỉ chọn repo.
    let t = if crate::agent::repo_only(body) {
        git_target(ctx, &json!({ "repo": body.get("repo").cloned().unwrap_or(Value::Null) })).await?
    } else {
        git_target(ctx, body).await?
    };
    let _lock = RepoLock::take(ctx, &t.r.real)?;
    run_locked(ctx, body, op, &t).await
}

async fn run_locked(ctx: &Ctx, body: &Value, op: &str, t: &Target) -> R<Value> {
    let (r, dir, wt) = (&t.r, t.dir.as_str(), t.wt.as_str());
    let mut steps: Vec<Value> = Vec::new();
    let mut ok = true;
    let mut plan: Plan = git_plan(ctx, body).await?;
    if plan.block.is_some() {
        return Ok(plan_view(&plan, false, None));
    }
    if plan.ack.is_some() && body.get("ack") != Some(&Value::Bool(true)) {
        return Ok(plan_view(&plan, false, Some("Tick the confirmation box in the dialog before running.")));
    }
    if truthy(body.get("expect")) && body.get("expect").and_then(Value::as_str) != Some(plan.expect.as_str()) {
        return Ok(plan_view(&plan, false, Some("The repository changed branch or commit after you opened the confirmation — try again to review the new commands.")));
    }
    // Trước khi bỏ thứ gì: chụp checkpoint để còn lấy lại được (05 mục 5).
    if let Some(summary) = plan.pre_checkpoint {
        match crate::checkpoint::take(ctx, t, "discard", summary).await {
            Ok(cp) => {
                if cp.changed {
                    steps.push(json!({ "cmd": format!("Save checkpoint {}", cp.n), "code": 0, "out": cp.refname }));
                }
            }
            Err(e) => {
                let why = format!("Could not save a checkpoint first — nothing was changed: {}", e.message);
                return Ok(plan_view(&plan, false, Some(&why)));
            }
        }
    }
    if plan.after.is_some() {
        if let Some(note) = ensure_worktree_exclude(ctx, &r.dir).await {
            steps.push(json!({ "cmd": note, "code": 0, "out": "" }));
        }
    }
    let of = plan.steps.len();
    for (i, st) in plan.steps.iter().enumerate() {
        let cwd = st.cwd.as_deref().unwrap_or(dir);
        // Bước chạy ở worktree khác (merge vào develop) mang nhánh riêng để soát; bước tạo worktree thì không.
        let want: Option<Option<&str>> = if st.cwd.is_some() { st.branch.as_deref().map(Some) } else { Some(plan.branch.as_deref()) };
        if let Some(want) = want {
            if op != "fetch" && head_branch(ctx, cwd).await.as_deref() != want {
                steps.push(json!({
                    "cmd": cmd_text(&st.args), "where": st.where_, "code": "skip",
                    "out": format!("Stopped: HEAD is no longer on {} (a git command outside this page got in between).", want.filter(|w| !w.is_empty()).unwrap_or("detached")),
                }));
                ok = false;
                break;
            }
        }
        let live = json!({ "cmd": cmd_text(&st.args), "step": i + 1, "of": of, "phase": "", "pct": null, "line": "" });
        ctx.running.lock().unwrap().insert(r.real.clone(), live);
        // Không có TTY thì git không in tiến độ — `--progress` bật lại; chỉ thêm lúc chạy để hộp
        // xác nhận và Command history vẫn hiện đúng lệnh PO đã duyệt.
        let mut args = st.args.clone();
        if st.progress {
            args.insert(1, "--progress".into());
        }
        let timeout = st.timeout.unwrap_or(30000);
        let mut res = if let Some(data) = &st.stdin {
            let raw = git_raw(ctx, cwd, &args, timeout, None, Extra { stdin: Some(data.clone()), ..Default::default() }).await;
            GitOut { ok: raw.ok, code: raw.code, out: String::from_utf8_lossy(&raw.out).into_owned(), err: raw.err }
        } else if st.progress {
            let on = |chunk: &str| {
                if let Some(live) = ctx.running.lock().unwrap().get_mut(&r.real) {
                    progress_of(chunk, live);
                }
            };
            git_on(ctx, cwd, &args, timeout, Some(&on)).await
        } else {
            git(ctx, cwd, &args, timeout).await
        };
        if st.progress {
            res.err = drop_progress(&res.err);
        }
        steps.push(json!({ "cmd": cmd_text(&st.args), "code": res.code, "out": step_out(&res), "where": st.where_ }));
        if !res.ok {
            ok = false;
            break;
        }
    }
    if ok {
        if let Some(rel) = &plan.after {
            let linked = link_node_modules(ctx, r, &join(&r.dir, rel)).await;
            if !linked.is_empty() {
                steps.push(json!({ "cmd": format!("Symlink {} to the main worktree", linked.join(", ")), "code": 0, "out": "" }));
            }
        }
        // Bản ghi review đi theo kết quả (phần thêm của bản thiết kế lại).
        match &plan.post {
            Post::None => {}
            Post::Ship { into, holder } => crate::review::mark_merged(ctx, t, into, holder).await,
            Post::Archive { key, discard, branch, head } => crate::agent::after_archive(ctx, t, key, *discard, branch.as_deref(), head).await,
            Post::Restore { key } => crate::agent::after_restore(ctx, t, key).await,
        }
    }
    // Merge vào develop vướng xung đột: báo trang worktree develop để mở ra sửa (hoặc Abort).
    if !ok && plan.dev_dir.is_some() && git_status(ctx, plan.dev_dir.as_deref().unwrap(), "no", 0).await.op == Some("merge") {
        plan.conflict_wt = plan.dev_wt.clone();
    }
    // Kéo thả merge / rebase ở worktree khác vướng xung đột: cũng mở worktree đó.
    else if !ok && truthy(body.get("away")) && git_status(ctx, dir, "no", 0).await.op.is_some() {
        plan.conflict_wt = Some(wt.to_string());
    }
    let entry = json!({ "t": now_ms(), "repo": r.label, "wt": wt, "title": plan.title, "ok": ok, "steps": steps });
    if !(plan.quiet && ok) {
        ctx.push_history(entry.clone());
    }
    let mut out = entry;
    out["warn"] = json!(plan.warn);
    out["branchName"] = json!(plan.branch_name);
    out["newWt"] = json!(if ok { plan.after.clone() } else { None });
    let removed = match (&plan.removed_wt, &plan.removed_path) {
        (Some(w), Some(p)) if !exists(p) => Some(w.clone()),
        _ => None,
    };
    out["removedWt"] = json!(removed);
    out["conflictWt"] = json!(plan.conflict_wt);
    Ok(out)
}

/// Repo lẻ, không thuộc nhóm project nào — người dùng thêm bằng đường dẫn tuyệt đối.
pub(crate) async fn git_add_extra(ctx: &Ctx, body: &Value) -> R<Value> {
    if truthy(body.get("remove")) {
        let rm = body.get("remove").and_then(Value::as_str).unwrap_or("").to_string();
        ctx.conf.lock().unwrap().extra.retain(|p| *p != rm);
    } else {
        let p = crate::conf::norm_path(ctx, body.get("path"))?;
        if !exists(&join(&p, ".git")) {
            bail!("{p} is not the root of a git repository (no .git).");
        }
        let mut c = ctx.conf.lock().unwrap();
        if !c.extra.contains(&p) {
            c.extra.push(p);
        }
    }
    crate::conf::save(ctx);
    Ok(git_list(ctx, true).await)
}

/// Đặt user.name / user.email cho repo (`local`) hay cho cả máy (`global`).
pub(crate) async fn git_set_identity(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    let dir = t.dir.as_str();
    let val = |k: &str| if truthy(body.get(k)) { js_string(body.get(k)).trim().to_string() } else { String::new() };
    let (name, email) = (val("name"), val("email"));
    if name.is_empty() || utf16_len(&name) > 100 || name.chars().any(|c| c <= '\u{1f}' || c == '<' || c == '>') {
        bail!("Enter your name — up to 100 characters, no < or >.");
    }
    if !re!(r"^[^\s@\x00]+@[^\s@\x00]+$").is_match(&email) || utf16_len(&email) > 200 || email.contains(['<', '>']) {
        bail!("Enter a valid email, e.g. you@example.com.");
    }
    let scope = if body.get("scope").and_then(Value::as_str) == Some("global") { "global" } else { "local" };
    for (k, v) in [("user.name", &name), ("user.email", &email)] {
        let r = git(ctx, dir, &["config", &format!("--{scope}"), k, v], 5000).await;
        if !r.ok {
            let why = if r.err.is_empty() { r.out.trim().to_string() } else { r.err.trim().to_string() };
            bail!("git config {k} failed: {}", if why.is_empty() { r.code.to_string() } else { why });
        }
    }
    // Đặt cho cả máy thì bỏ giá trị riêng của repo — nếu không nó vẫn che giá trị vừa đặt.
    if scope == "global" {
        for k in ["user.name", "user.email"] {
            git(ctx, dir, &["config", "--local", "--unset-all", k], 5000).await;
        }
    }
    Ok(git_identity(ctx, dir).await)
}
