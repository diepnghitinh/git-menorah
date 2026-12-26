//! Vòng đời worktree của một agent: tạo (`agent-wt`), cất (`archive-agent`), khôi phục
//! (`restore-agent`) — 03-tao-agent-va-worktree.md mục 4–6, 05-kien-truc.md mục 3, 5.
//! Cả ba là `op` của `POST /api/git/run`.
//!
//! # `op: 'agent-wt'` — chạy ngay, không qua dry run (chỉ cộng thêm), có ghi Command history, giữ khoá repo
//! ```text
//! { repo: "<id>" | "/abs/repo",         // id trong `GET /api/git/repos`, hoặc đường dẫn của chính repo đó
//!   path?: "/abs/repo",                  // có thì quyết định repo thay cho `repo` (id trùng tên đổi được); repo phải có trong danh sách
//!   op: "agent-wt",
//!   slug?:  "fix-login",                 // tên thư mục; bỏ trống thì server tự rút từ title / prompt
//!   title?: "…", prompt?: "…",           // chỉ để đặt slug (dòng đầu, bỏ dấu tiếng Việt, ≤ 40 ký tự)
//!   kind?:  "feat" | "hotfix",           // mặc định feat
//!   base?:  "develop" | "origin/develop",// bỏ trống = defaultBase của repo
//!   agentId?: "n_8f2k1" }                // [A-Za-z0-9][A-Za-z0-9_-]{0,63}; bỏ trống = "@<slug>"
//! → { wt: ".worktrees/fix-login", cwd: "/abs/repo/.worktrees/fix-login",
//!     branch: "feat/2026-07-15-09-41_fix-login",
//!     base: { branch: "develop", sha: "<40 hex>" },
//!     setup: [ "Created worktree .worktrees/fix-login from develop @ 4c1e9a2",
//!              "Copied .env.local, apps/api/.env",
//!              "Linked node_modules (3 packages)" ],          // dòng hệ thống cho đầu Chat
//!     warn:  [ "…" ],                                         // việc setup không làm được — không chặn
//!     slug: "fix-login", key: "fix-login", agentId: "@fix-login",
//!     steps: [ { cmd: "git worktree add …", code: 0, out: "" } ],
//!     setupCommand: "", waitForSetup: false, checkCommand: "" }   // app là bên chạy các lệnh này
//! ```
//! Slug đã có (thư mục, worktree, bản ghi review, hoặc nhánh trùng tên) thì thêm `-2`, `-3`… Tên nhánh theo
//! `branchTemplate` của repo (`{kind}`, `{stamp}` = yyyy-mm-dd-hh-mm, `{slug}`). Base là nhánh remote thì fetch
//! trước; fetch lỗi không chặn (cảnh báo trong `warn`). Lỗi 400 `{ error }`, chưa tạo gì: repo chỉ đọc, đang
//! merge/rebase dở (`A <op> is in progress — Continue or Abort it first.`), base không có
//! (`Branch <x> not found — fetch and try again.`), slug sai, agentId đã dùng, hoặc câu báo của `git worktree add`.
//! Sau khi tạo: thêm `.worktrees` vào `.git/info/exclude`, ghi bản ghi review (`base.sha` = HEAD của worktree mới,
//! checkpoint 0 = `refs/menorah/<agentId>/0`), sao chép `copyFiles` (chỉ tệp đang bị gitignore, không ghi đè),
//! nối `node_modules` nếu repo bật.
//!
//! # `op: 'archive-agent'` — dry run → xác nhận → `expect`
//! ```text
//! { repo, wt: ".worktrees/fix-login", op: "archive-agent",
//!   discard?: true,                      // Discard agent: bỏ cả thay đổi chưa commit và nhánh; khôi phục được 7 ngày
//!   clean?: true,                        // Clean agent: như Archive nhưng bỏ cả thay đổi chưa commit, KHÔNG khôi phục được
//!   dryRun?: true, expect?: "…", ack?: true }
//! { repo, key: "fix-login", op: "archive-agent", … }   // worktree không còn ("Worktree missing"), hoặc xoá hẳn agent đã Discard
//! → như mọi `run`: dry run `{ title, steps:[{cmd, where}], warn, block, expect, ack?, removedWt?, dryRun }`,
//!   chạy `{ t, repo, wt, title, ok, steps:[{cmd, code, out, where}], warn, removedWt, … }`
//! ```
//! Archive (mặc định): mọi điều kiện của `remove-wt` (tệp chưa commit thì chặn, tiến trình còn chạy trong thư mục
//! thì chặn…); xoá nhánh khi nó không phải nhánh dùng chung và mọi commit của nó đã nằm trên remote hay nhánh khác
//! (không thì giữ nhánh, có dòng cảnh báo); xoá ref checkpoint và bản ghi review.
//! Discard (`discard: true`): chụp checkpoint `discard` trước, `git worktree remove --force`, `git branch -D`
//! (commit chỉ có ở nhánh đó → phải tick `ack`); ref checkpoint và bản ghi được giữ, bản ghi mang
//! `discarded: { at, branch, head, wt }`. Quá 7 ngày server tự dọn.
//! Clean (`clean: true`): như Archive, nhưng tệp chưa commit không chặn mà phải tick `ack` (không chụp
//! checkpoint nên mất hẳn). Nhánh còn commit chỉ có ở nó vẫn được giữ.
//!
//! # `op: 'restore-agent'` — dry run → xác nhận → `expect`
//! ```text
//! { repo, key: "fix-login", op: "restore-agent", dryRun?: true, expect?: "…" }     // hoặc wt: ".worktrees/fix-login"
//! → như mọi `run`; chạy xong có `newWt: ".worktrees/fix-login"`, `branchName`
//! ```
//! Tạo lại `.worktrees/<key>` trên nhánh cũ tại commit cũ, rồi đưa working tree về đúng checkpoint cuối
//! (`git restore --source=<checkpoint> --worktree`). Chặn: không có bản ghi discarded
//! (`Nothing to restore for <key>.`), thư mục đã có lại, nhánh cũ đã có lại, checkpoint đã bị dọn.
//! Danh sách agent đã Discard: `GET /api/git/review/list?repo=<id>` (mục có `discarded`).

use crate::ctx::Ctx;
use crate::exec::{git, git_lines, git_out, git_raw, Extra};
use crate::guard::{is_shared, is_worktree_name};
use crate::plan::{cmd_text, hash12, pick_ref, step, wt_removal, wt_short_name, Plan, Post};
use crate::repos::{count_rev, git_branches, git_status, git_target, worktrees_of, Status, Target};
use crate::review::{agent_refs, common_dir, create_record, default_agent_id, key_of, new_record, purge_discarded, read_record, record_path, remove_record, update_record, valid_agent_id};
use crate::run::{ensure_worktree_exclude, link_node_modules, step_out, RepoLock};
use crate::util::{bad, bail, bstr, dirname, exists, join, js_string, now_ms, realpath, rel_inside, stamp, truthy, R};
use serde_json::{json, Value};
use std::collections::HashSet;

const COPY_FILE_MAX: u64 = 5 * 1024 * 1024;
const COPY_MAX: usize = 200;

/// Op chỉ chọn repo, không chọn worktree: worktree của agent không (còn) tồn tại.
pub(crate) fn repo_only(body: &Value) -> bool {
    match bstr(body, "op") {
        "restore-agent" => true,
        "archive-agent" => !truthy(body.get("wt")),
        _ => false,
    }
}

fn fold(c: char) -> char {
    match c {
        'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'â' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ' | 'ă' | 'ằ' | 'ắ' | 'ặ' | 'ẳ' | 'ẵ' => 'a',
        'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ê' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ' => 'e',
        'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ' => 'i',
        'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ô' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ' | 'ơ' | 'ờ' | 'ớ' | 'ợ' | 'ở' | 'ỡ' => 'o',
        'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ư' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ' => 'u',
        'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ' => 'y',
        'đ' => 'd',
        _ => c,
    }
}

/// Tên thư mục rút từ tiêu đề / prompt: chữ thường không dấu, nối bằng `-`, tối đa 40 ký tự.
pub(crate) fn slugify(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut out = String::new();
    for c in line.to_lowercase().chars() {
        // Dấu rời (chuỗi dạng NFD) bỏ đi, chữ còn lại giữ.
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        let c = fold(c);
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    if out.len() > 40 {
        // Cắt ở ranh giới từ nếu được.
        let cut = out[..40].rfind('-').filter(|i| *i >= 12).unwrap_or(40);
        out.truncate(cut);
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() { "agent".into() } else { out }
}

/// Mọi worktree git đang ghi nhận, kể cả mục `prunable`: `(đường dẫn, prunable)`.
async fn raw_worktrees(ctx: &Ctx, dir: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for ln in git_lines(ctx, dir, &["worktree", "list", "--porcelain"]).await {
        if let Some(p) = ln.strip_prefix("worktree ") {
            out.push((p.to_string(), false));
        } else if ln.starts_with("prunable") {
            if let Some(last) = out.last_mut() {
                last.1 = true;
            }
        }
    }
    out
}

fn registered(raw: &[(String, bool)], rel: &str) -> Option<bool> {
    let tail = format!("/{rel}");
    raw.iter().find(|(p, _)| p.replace('\\', "/").ends_with(&tail)).map(|(_, prunable)| *prunable)
}

pub(crate) async fn agent_wt(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, &json!({ "repo": crate::repos::repo_key(body) })).await?;
    let r = &t.r;
    // Cờ chặn giữ nguyên từ `op: 'create'`: repo chỉ đọc, đang có thao tác git dở, base không tồn tại.
    if let Some(ro) = &r.read_only {
        bail!("{ro}");
    }
    let _lock = RepoLock::take(ctx, &r.real)?;
    let home = t.main_path();
    let s = git_status(ctx, &home, "no", 0).await;
    if let Some(e) = &s.error {
        bail!("{e}");
    }
    if let Some(o) = s.op {
        bail!("A {o} is in progress — Continue or Abort it first.");
    }
    let kind = if bstr(body, "kind") == "hotfix" { "hotfix" } else { "feat" };
    let slug = if truthy(body.get("slug")) {
        let s = js_string(body.get("slug")).trim().to_string();
        if !is_worktree_name(&s) {
            bail!("Short name may only contain letters, digits, . _ - and must not start with . or -.");
        }
        s
    } else {
        let text = if truthy(body.get("title")) { bstr(body, "title") } else { bstr(body, "prompt") };
        slugify(text)
    };
    let common = common_dir(ctx, &home).await?;
    purge_discarded(ctx, &common, &home).await;

    let br = git_branches(ctx, &home).await;
    let base_v = match body.get("base") {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => json!(crate::settings::default_base(ctx, &t).await),
    };
    let b = pick_ref(&br, Some(&base_v))?;

    let client_agent = match body.get("agentId") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if valid_agent_id(id) => {
            if !agent_refs(ctx, &home, id).await.is_empty() {
                bail!("Agent id {id} is already in use in this repository.");
            }
            Some(id.clone())
        }
        Some(_) => bail!("Invalid agent id."),
    };

    // Bước 1: đặt chỗ slug và nhánh (đang giữ khoá repo nên không ai chen).
    let template = crate::settings::stored(ctx, r).get("branchTemplate").and_then(Value::as_str).unwrap_or(crate::settings::DEFAULT_TEMPLATE).to_string();
    let raw = raw_worktrees(ctx, &home).await;
    let at = stamp();
    let mut pick = None;
    for i in 1..=99 {
        let cand = if i == 1 { slug.clone() } else { format!("{slug}-{i}") };
        let rel = format!(".worktrees/{cand}");
        let name = template.replace("{kind}", kind).replace("{stamp}", &at).replace("{slug}", &cand);
        if exists(&join(&r.dir, &rel)) || registered(&raw, &rel).is_some() || record_path(&common, &cand).exists() || br.has_local(&name) {
            continue;
        }
        let agent = match &client_agent {
            Some(id) => id.clone(),
            None => {
                let id = default_agent_id(&rel);
                // Ref checkpoint cũ còn sót dưới tên này: coi như slug đã có chủ.
                if !agent_refs(ctx, &home, &id).await.is_empty() {
                    continue;
                }
                id
            }
        };
        pick = Some((cand, rel, name, agent));
        break;
    }
    let Some((slug, rel, name, agent)) = pick else { bail!("Could not find a free name for {slug} — pick another short name.") };
    if git(ctx, &home, &["check-ref-format", "--branch", &name], 3000).await.code != json!(0) {
        bail!("Invalid branch name: {name}");
    }
    if git(ctx, &home, &["check-ref-format", &format!("refs/menorah/{agent}/0")], 3000).await.code != json!(0) {
        bail!("Invalid agent id.");
    }

    let title = format!("Create agent worktree {slug}");
    let mut steps: Vec<Value> = Vec::new();
    let mut warn: Vec<String> = Vec::new();
    let mut setup: Vec<String> = Vec::new();
    let live = |cmd: &str, n: usize, of: usize| {
        ctx.running.lock().unwrap().insert(r.real.clone(), json!({ "cmd": cmd, "step": n, "of": of, "phase": "", "pct": null, "line": "" }));
    };
    let of = if b.remote.is_some() { 2 } else { 1 };

    // Bước 2: fetch base (chỉ khi là nhánh remote; lỗi mạng không chặn).
    if let Some(rm) = &b.remote {
        let args: Vec<String> = vec!["fetch".into(), rm.clone(), b.short.clone(), "--no-recurse-submodules".into()];
        live(&cmd_text(&args), 1, of);
        let res = git(ctx, &home, &args, 120000).await;
        steps.push(json!({ "cmd": cmd_text(&args), "code": res.code, "out": step_out(&res) }));
        if !res.ok {
            warn.push(format!("Could not fetch {} — using the local copy of it.", b.name));
        }
    }

    // Bước 3: tạo worktree + nhánh. Lỗi ở đây: chưa có gì được tạo, trả câu báo của git.
    let args: Vec<String> = vec!["worktree".into(), "add".into(), rel.clone(), "-b".into(), name.clone(), "--no-track".into(), b.name.clone()];
    live(&cmd_text(&args), of, of);
    let res = git(ctx, &r.dir, &args, 30000).await;
    steps.push(json!({ "cmd": cmd_text(&args), "code": res.code, "out": step_out(&res) }));
    if !res.ok {
        let why = step_out(&res);
        ctx.push_history(json!({ "t": now_ms(), "repo": r.label, "wt": "", "title": title, "ok": false, "steps": steps }));
        return Err(bad(if why.is_empty() { "git worktree add failed".to_string() } else { why }));
    }

    // Bước 4: `.worktrees` không hiện thành tệp lạ ở checkout chính.
    if let Some(note) = ensure_worktree_exclude(ctx, &r.dir).await {
        steps.push(json!({ "cmd": note, "code": 0, "out": "" }));
    }
    let wts = worktrees_of(ctx, &r.dir).await;
    let cwd = wts.extra.iter().find(|w| w.rel == rel).map(|w| w.path.clone()).unwrap_or_else(|| join(&home, &rel));

    // Bước 5: ghi base.sha, tạo checkpoint 0.
    let sha = git_out(ctx, &cwd, &["rev-parse", "-q", "--verify", "HEAD^{commit}"], 3000).await;
    if sha.is_empty() {
        warn.push("Could not read the base commit of the new worktree — the review record was not created.".into());
    } else {
        let up = git(ctx, &home, &["update-ref", &format!("refs/menorah/{agent}/0"), &sha], 5000).await;
        let made = if up.ok { create_record(ctx, &common, &slug, new_record(&agent, &rel, Some(&name), Some(&b.name), &sha)).map(|_| ()) } else { Err(bad(up.err.trim().to_string())) };
        if let Err(e) = made {
            warn.push(format!("Could not create the review record: {}", e.message));
        }
    }
    setup.push(format!("Created worktree {rel} from {} @ {}", b.name, sha.get(..7).unwrap_or(&sha)));

    // Bước 6: setup môi trường — lỗi chỉ thành cảnh báo, worktree vẫn dùng được.
    let eff = crate::settings::effective(ctx, &t).await;
    let patterns: Vec<String> = eff["copyFiles"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let (copied, copy_warn) = copy_files(ctx, &home, &cwd, &patterns).await;
    if !copied.is_empty() {
        setup.push(format!("Copied {}", copied.join(", ")));
        steps.push(json!({ "cmd": format!("Copy {} from the main worktree", copied.join(", ")), "code": 0, "out": "" }));
    }
    warn.extend(copy_warn);
    let linked = link_node_modules(ctx, r, &cwd).await;
    if !linked.is_empty() {
        setup.push(format!("Linked node_modules ({} package{})", linked.len(), if linked.len() == 1 { "" } else { "s" }));
        steps.push(json!({ "cmd": format!("Symlink {} to the main worktree", linked.join(", ")), "code": 0, "out": "" }));
    }

    ctx.push_history(json!({ "t": now_ms(), "repo": r.label, "wt": "", "title": title, "ok": true, "steps": steps }));
    Ok(json!({
        "wt": rel, "cwd": cwd, "branch": name,
        "base": { "branch": b.name, "sha": sha },
        "setup": setup, "warn": warn,
        "slug": slug, "key": slug, "agentId": agent, "steps": steps,
        "setupCommand": eff["setupCommand"], "waitForSetup": eff["waitForSetup"], "checkCommand": eff["checkCommand"],
    }))
}

/// `*` khớp mọi chuỗi trong một đoạn đường dẫn (không qua `/`).
fn seg_match(pat: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    let (mut pi, mut ni, mut star, mut mark) = (0usize, 0usize, None::<usize>, 0usize);
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if pi < p.len() && p[pi] == n[ni] {
            pi += 1;
            ni += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Mở một mẫu `copyFiles` thành các đường dẫn tương đối đang có ở `root`.
fn expand(root: &str, pattern: &str, out: &mut Vec<String>) {
    let mut cur: Vec<String> = vec![String::new()];
    for seg in pattern.split('/') {
        let mut next = Vec::new();
        for pre in &cur {
            let at = |name: &str| if pre.is_empty() { name.to_string() } else { format!("{pre}/{name}") };
            if seg.contains('*') {
                let Ok(rd) = std::fs::read_dir(if pre.is_empty() { root.to_string() } else { join(root, pre) }) else { continue };
                let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n != ".git" && seg_match(seg, n)).collect();
                names.sort();
                next.extend(names.iter().map(|n| at(n)));
            } else {
                next.push(at(seg));
            }
            if next.len() > 2000 {
                break;
            }
        }
        cur = next;
    }
    out.extend(cur);
}

/// Sao chép tệp bị gitignore từ checkout chính sang worktree mới, giữ đường dẫn tương đối
/// (03 mục 5). Trả `(tệp đã chép, cảnh báo)`. Không ghi đè, không chép ra ngoài worktree, không
/// chép tệp mà git ở worktree mới không ignore (kẻo lọt vào commit).
pub(crate) async fn copy_files(ctx: &Ctx, main: &str, wt_dir: &str, patterns: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut copied, mut warn) = (Vec::new(), Vec::new());
    if patterns.is_empty() {
        return (copied, warn);
    }
    let (Some(root), Some(dest_root)) = (realpath(main), realpath(wt_dir)) else { return (copied, warn) };
    let mut rels: Vec<String> = Vec::new();
    for p in patterns {
        if p.is_empty() || p.starts_with('/') || p.split('/').any(crate::guard::bad_part) {
            continue;
        }
        expand(main, p, &mut rels);
    }
    let mut seen = HashSet::new();
    rels.retain(|r| seen.insert(r.clone()));
    let mut cands: Vec<String> = Vec::new();
    for rel in rels {
        if cands.len() >= COPY_MAX {
            warn.push(format!("Copy files: more than {COPY_MAX} files match — the rest were not copied."));
            break;
        }
        let src = join(main, &rel);
        let Ok(meta) = std::fs::symlink_metadata(&src) else { continue };
        if meta.is_dir() {
            warn.push(format!("{rel} is a folder — only files are copied."));
            continue;
        }
        if !meta.is_file() {
            warn.push(format!("{rel} is not a regular file — not copied."));
            continue;
        }
        if meta.len() > COPY_FILE_MAX {
            warn.push(format!("{rel} is larger than 5 MB — not copied."));
            continue;
        }
        // Thư mục cha là symlink trỏ ra ngoài repo thì không đọc theo.
        if realpath(&src).and_then(|real| rel_inside(&real, &root)).is_none() {
            warn.push(format!("{rel} is outside the repository — not copied."));
            continue;
        }
        cands.push(rel);
    }
    if cands.is_empty() {
        return (copied, warn);
    }
    // check-ignore không nhận GIT_LITERAL_PATHSPECS ("pathspec magic not supported"); thêm `./` để
    // tên bắt đầu bằng `:` không bị đọc thành pathspec magic. Git in lại đúng chuỗi đã nhận.
    let mut stdin = Vec::new();
    for c in &cands {
        stdin.extend_from_slice(b"./");
        stdin.extend_from_slice(c.as_bytes());
        stdin.push(0);
    }
    let chk = git_raw(ctx, wt_dir, &["check-ignore", "-z", "--stdin"], 15000, None, Extra { stdin: Some(stdin), ..Default::default() }).await;
    let ignored: HashSet<String> = String::from_utf8_lossy(&chk.out).split('\0').filter(|x| !x.is_empty()).map(|x| x.strip_prefix("./").unwrap_or(x).to_string()).collect();
    for rel in cands {
        if !ignored.contains(&rel) {
            warn.push(format!("{rel} is not ignored by git in the new worktree — not copied."));
            continue;
        }
        let dst = join(wt_dir, &rel);
        if std::fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        // Thư mục đã có gần nhất phía trên đích phải nằm trong worktree (symlink được theo dõi có thể trỏ ra ngoài).
        let mut up = dirname(&dst);
        while !exists(&up) && up.len() > wt_dir.len() {
            up = dirname(&up);
        }
        let inside = realpath(&up).map(|real| real == dest_root || rel_inside(&real, &dest_root).is_some()).unwrap_or(false);
        if !inside {
            warn.push(format!("{rel} would land outside the worktree — not copied."));
            continue;
        }
        match copy_new(&join(main, &rel), &dst) {
            Ok(()) => copied.push(rel),
            Err(e) => warn.push(format!("Could not copy {rel}: {e}")),
        }
    }
    (copied, warn)
}

fn copy_new(src: &str, dst: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dirname(dst))?;
    let mut from = std::fs::File::open(src)?;
    // `create_new`: đích vừa xuất hiện thì thôi, không ghi đè.
    let mut to = std::fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
    std::io::copy(&mut from, &mut to)?;
    if let Ok(meta) = from.metadata() {
        let _ = to.set_permissions(meta.permissions());
    }
    Ok(())
}

async fn branch_exists(ctx: &Ctx, dir: &str, b: &str) -> bool {
    !b.is_empty() && !b.starts_with('-') && git(ctx, dir, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{b}")], 3000).await.ok
}

/// Bước xoá mọi ref checkpoint của agent trong bản ghi (hiện trong hộp xác nhận như mọi lệnh khác).
async fn drop_refs_step(ctx: &Ctx, home: &str, rec: Option<&Value>, plan: &mut Plan) {
    let Some(agent) = rec.and_then(|r| r["agentId"].as_str()) else { return };
    let refs = agent_refs(ctx, home, agent).await;
    if refs.is_empty() {
        return;
    }
    let mut st = step(["update-ref", "--stdin"]).at(home, None, "main worktree");
    st.stdin = Some(refs.iter().map(|r| format!("delete {r}\n")).collect::<String>().into_bytes());
    plan.steps.push(st);
    plan.warn.push(format!("{} checkpoint(s) of this agent are deleted (refs/menorah/{agent}/…).", refs.len()));
}

pub(crate) async fn plan_archive(ctx: &Ctx, t: &Target, s: &Status, mut plan: Plan, body: &Value) -> R<Plan> {
    let home = t.main_path();
    let common = common_dir(ctx, &home).await?;
    let clean = truthy(body.get("clean"));
    let verb = if clean { "Clean" } else { "Archive" };

    // Theo khoá: worktree không còn (bị xoá ngoài app), hoặc dọn hẳn một agent đã Discard.
    if t.wt.is_empty() {
        let key = bstr(body, "key");
        if key.is_empty() {
            return plan.block("The main worktree cannot be removed.");
        }
        if !is_worktree_name(key) {
            bail!("Invalid agent key.");
        }
        let Some(rec) = read_record(&common, key) else { return plan.block(format!("Nothing to archive for {key}.")) };
        let rel = rec["wt"].as_str().filter(|w| !w.is_empty()).map(str::to_string).unwrap_or_else(|| format!(".worktrees/{key}"));
        if t.wts.extra.iter().any(|w| w.rel == rel) {
            return plan.block(format!("Worktree {rel} still exists — archive it from its own row."));
        }
        plan.title = format!("{verb} agent {key}");
        plan.expect.push_str(&format!("#archive-key:{key}"));
        let branch = rec["branch"].as_str().unwrap_or("").to_string();
        if branch_exists(ctx, &home, &branch).await {
            let only = count_rev(ctx, &home, &[&branch, "--not", "--remotes", &format!("--exclude={branch}"), "--branches"]).await;
            if !is_shared(&branch) && only == Some(0) {
                // Mục worktree cũ còn ghi nhận thì git coi nhánh đang được mở: dọn mục đó trước.
                if registered(&raw_worktrees(ctx, &home).await, &rel) == Some(true) {
                    plan.steps.push(step(["worktree", "prune"]));
                }
                plan.steps.push(step(["branch", "-D", branch.as_str()]));
                plan.warn.push(format!("Every commit of {branch} is already on a remote or another branch — nothing is lost."));
            } else if is_shared(&branch) {
                plan.warn.push(format!("{branch} is a shared branch — it is never deleted from here."));
            } else {
                plan.warn.push(match only {
                    Some(n) => format!("Branch {branch} is kept — {n} commit(s) exist only on it."),
                    None => format!("Branch {branch} is kept — could not check whether its commits exist anywhere else."),
                });
            }
        }
        drop_refs_step(ctx, &home, Some(&rec), &mut plan).await;
        if rec["discarded"].is_object() {
            plan.warn.push(format!("{key} can no longer be restored after this."));
        }
        plan.post = Post::Archive { key: key.to_string(), discard: false, branch: None, head: String::new() };
        return Ok(plan);
    }

    let discard = !clean && truthy(body.get("discard"));
    let key = key_of(t);
    let rec = read_record(&common, &key);
    let name = wt_short_name(&t.wt).to_string();
    let dir = t.dir.as_str();
    let oid = s.oid.clone().unwrap_or_default();
    if !wt_removal(ctx, t, s, &mut plan, discard || clean).await {
        return Ok(plan);
    }
    plan.title = format!("{} agent {name}", if discard { "Discard" } else { verb });
    let branch = t.wts.extra.iter().find(|x| x.rel == t.wt).and_then(|w| w.branch.clone());
    let mut delete_branch = false;
    if let Some(b) = &branch {
        // Commit chỉ có ở nhánh này: không nằm trên remote nào, không nằm trên nhánh local khác.
        let only = count_rev(ctx, dir, &[b, "--not", "--remotes", &format!("--exclude={b}"), "--branches"]).await;
        if discard {
            if is_shared(b) {
                return plan.block(format!("{b} is a shared branch — it is never deleted from here."));
            }
            let Some(only) = only else { return plan.block(format!("Could not check whether {b} has commits found nowhere else — not deleting it.")) };
            if only != 0 {
                plan.warn.push(format!("{only} commit(s) exist only on {b}. To get them back later (until git gc): git branch {b} {oid}"));
                plan.ack = Some(format!("I understand the {only} commit(s) found only on {b} will no longer be on any branch."));
            } else {
                plan.warn.push(format!("Every commit of {b} is already on a remote or another branch — nothing is lost."));
            }
            delete_branch = true;
        } else if is_shared(b) {
            plan.warn.push(format!("{b} is a shared branch — it is never deleted from here."));
        } else if only == Some(0) {
            plan.warn.push(format!("Every commit of {b} is already on a remote or another branch — nothing is lost."));
            delete_branch = true;
        } else {
            plan.warn.push(match only {
                Some(n) => format!("Branch {b} is kept — {n} commit(s) exist only on it."),
                None => format!("Branch {b} is kept — could not check whether its commits exist anywhere else."),
            });
        }
        if delete_branch {
            if let Some(up) = &s.upstream {
                plan.warn.push(format!("The remote branch {up} is not deleted."));
            }
            plan.steps.push(step(["branch", "-D", b.as_str()]).at(&home, None, "main worktree"));
            plan.title.push_str(&format!(" and branch {b}"));
        }
    }
    let files = || hash12(s.files.iter().map(|f| format!("{} {}", f.xy, f.path)).collect());
    if discard {
        // Checkpoint và bản ghi ở lại để Restore; quá 7 ngày thì server dọn.
        plan.pre_checkpoint = Some("Before discarding the agent");
        plan.warn.push("A checkpoint of everything in this worktree is saved first — Restore brings it back for 7 days.".into());
        plan.expect.push_str(&format!("#discard:{}", files()));
    } else {
        drop_refs_step(ctx, &home, rec.as_ref(), &mut plan).await;
        plan.expect.push_str(&format!("#archive:{}", if delete_branch { 1 } else { 0 }));
        if clean {
            plan.warn.push("This cannot be undone: a cleaned agent has no Restore.".into());
            plan.expect.push_str(&format!("#clean:{}", files()));
            if s.files_total > 0 {
                plan.ack = Some(format!("I understand the {} uncommitted file(s) in {name} are lost for good.", s.files_total));
            }
        }
    }
    plan.removed_wt = Some(t.wt.clone());
    plan.removed_path = Some(dir.to_string());
    plan.post = Post::Archive { key, discard, branch, head: oid };
    Ok(plan)
}

/// Sau khi các bước của `archive-agent` chạy êm: Archive bỏ bản ghi, Discard đánh dấu để còn khôi phục.
pub(crate) async fn after_archive(ctx: &Ctx, t: &Target, key: &str, discard: bool, branch: Option<&str>, head: &str) {
    let home = t.main_path();
    let Ok(common) = common_dir(ctx, &home).await else { return };
    if discard {
        let (wt, at) = (t.wt.clone(), now_ms());
        let _ = update_record(ctx, &common, key, |rec| {
            rec["discarded"] = json!({ "at": at, "branch": branch, "head": head, "wt": wt });
            Ok(())
        });
    } else {
        remove_record(ctx, &common, key);
    }
    purge_discarded(ctx, &common, &home).await;
}

pub(crate) async fn plan_restore(ctx: &Ctx, t: &Target, _s: &Status, mut plan: Plan, body: &Value) -> R<Plan> {
    let r = &t.r;
    let home = t.main_path();
    let key = match bstr(body, "key") {
        "" => bstr(body, "wt").strip_prefix(".worktrees/").unwrap_or(""),
        k => k,
    };
    if !is_worktree_name(key) {
        bail!("Invalid agent key.");
    }
    let common = common_dir(ctx, &home).await?;
    let rec = read_record(&common, key).filter(|r| r["discarded"].is_object());
    let Some(rec) = rec else { return plan.block(format!("Nothing to restore for {key}.")) };
    let rel = format!(".worktrees/{key}");
    if exists(&join(&r.dir, &rel)) {
        return plan.block(format!("{rel} already exists."));
    }
    let home_dir = home.as_str();
    let verify = |rev: String| async move { git_out(ctx, home_dir, &["rev-parse", "-q", "--verify", &rev], 3000).await };
    let last = rec["checkpoints"].as_array().and_then(|a| a.last()).and_then(|c| c["sha"].as_str()).unwrap_or("");
    let cp = if crate::guard::is_sha(last) { verify(format!("{last}^{{commit}}")).await } else { String::new() };
    if cp.is_empty() {
        return plan.block(format!("The checkpoints of {key} are gone — nothing to restore."));
    }
    let branch = rec["discarded"]["branch"].as_str().filter(|b| !b.is_empty() && !b.starts_with('-')).map(str::to_string);
    if let Some(b) = &branch {
        if git_branches(ctx, &home).await.has_local(b) {
            return plan.block(format!("Branch {b} exists again — delete or rename it first."));
        }
    }
    // Nhánh quay về commit nó đứng lúc Discard; phần chưa commit lấy từ checkpoint cuối.
    let mut head = match rec["discarded"]["head"].as_str().filter(|h| crate::guard::is_sha(h)) {
        Some(h) => verify(format!("{h}^{{commit}}")).await,
        None => String::new(),
    };
    if head.is_empty() {
        head = verify(format!("{cp}^1")).await;
    }
    if head.is_empty() {
        head = cp.clone();
    }
    let mut add = match &branch {
        Some(b) => step(["worktree", "add", rel.as_str(), "-b", b.as_str(), "--no-track", head.as_str()]),
        None => step(["worktree", "add", "--detach", rel.as_str(), head.as_str()]),
    };
    add.cwd = Some(r.dir.clone());
    plan.steps.push(add);
    if verify(format!("{cp}^{{tree}}")).await != verify(format!("{head}^{{tree}}")).await {
        plan.steps.push(step(["restore", &format!("--source={cp}"), "--worktree", "--", "."]).at(&join(&r.dir, &rel), branch.as_deref(), key));
    }
    plan.title = format!("Restore agent {key}");
    plan.after = Some(rel);
    plan.warn.push(".worktrees will be added to .git/info/exclude (this machine only) if missing.".into());
    plan.expect.push_str(&format!("#restore:{key}@{cp}"));
    plan.branch_name = branch;
    plan.post = Post::Restore { key: key.to_string() };
    Ok(plan)
}

/// Sau khi `restore-agent` chạy êm: bản ghi hết là discarded; chép lại các tệp môi trường của repo.
pub(crate) async fn after_restore(ctx: &Ctx, t: &Target, key: &str) {
    let home = t.main_path();
    let Ok(common) = common_dir(ctx, &home).await else { return };
    let rel = format!(".worktrees/{key}");
    let _ = update_record(ctx, &common, key, |rec| {
        rec["discarded"] = Value::Null;
        rec["wt"] = json!(rel);
        Ok(())
    });
    let eff = crate::settings::effective(ctx, t).await;
    let patterns: Vec<String> = eff["copyFiles"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let _ = copy_files(ctx, &home, &join(&t.r.dir, &rel), &patterns).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slugify("Fix login redirect!"), "fix-login-redirect");
        assert_eq!(slugify("  Sửa lỗi đăng nhập\nchi tiết…"), "sua-loi-dang-nhap");
        assert_eq!(slugify("???"), "agent");
        let long = slugify("refactor the whole authentication pipeline and the session store please");
        assert!(long.len() <= 40 && !long.ends_with('-') && is_worktree_name(&long), "{long}");
    }

    #[test]
    fn globs() {
        assert!(seg_match("*", "api"));
        assert!(seg_match(".env*", ".env.local"));
        assert!(seg_match("*.env", "prod.env"));
        assert!(seg_match("a*b*c", "aXXbYYc"));
        assert!(!seg_match(".env", ".env.local"));
        assert!(!seg_match("a*b", "ac"));
    }
}
