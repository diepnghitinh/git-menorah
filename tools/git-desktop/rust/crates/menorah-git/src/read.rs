//! Các route chỉ đọc (đồ thị commit, commit, diff, cây tệp, nội dung tệp, lịch sử tệp) và lưu tệp.

use crate::ctx::{Ctx, LinkEntry};
use crate::exec::git;
use crate::guard::{bad_part, is_secret, is_sha};
use crate::repos::{git_repos, git_status, git_target};
use crate::util::{
    bad, bail, basename, bnum, bstr, btrue, cut_at_line, dirname, exists, hide_cred, is_abs, join, js_string, now_ms, re, realpath,
    rel_inside, resolve, sha256_hex, under_dir, R, SEP,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::sync::Arc;

/// Đồ thị commit: mọi nhánh cục bộ, nhánh remote, tag và HEAD — không lấy refs/stash (commit
/// stash có hai cha lạ, vẽ ra chỉ rối). Trang tự xếp làn.
pub(crate) async fn git_graph(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    let head = bstr(body, "head") == "1";
    let want = bnum(body, "n");
    let n = (if want == 0.0 { 300.0 } else { want }).max(if head { 10.0 } else { 50.0 }).min(3000.0) as usize;
    // head=1: chỉ lịch sử của HEAD (dòng thời gian tab Review), không lấy nhánh khác.
    let mut args: Vec<String> = vec!["log".into()];
    if head {
        args.push("HEAD".into());
    } else {
        args.extend(["--branches", "--remotes", "--tags", "HEAD"].map(String::from));
    }
    args.extend(["--date-order".into(), "-n".into(), (n + 1).to_string(), "--format=%H%x1f%P%x1f%an%x1f%ct%x1f%D%x1f%s%x1e".into()]);
    let r = git(ctx, &t.dir, &args, 30000).await;
    if !r.ok {
        let quiet = re!(r"does not have any commits|unknown revision").is_match(&r.err);
        return Ok(json!({ "commits": [], "more": false, "error": if quiet { Value::Null } else { json!(hide_cred(r.err.trim())) } }));
    }
    let mut commits: Vec<Value> = r
        .out
        .split('\x1e')
        .map(|x| x.strip_prefix('\n').unwrap_or(x))
        .filter(|x| !x.is_empty())
        .map(|x| {
            let f: Vec<&str> = x.split('\x1f').collect();
            let p = f.get(1).copied().unwrap_or("");
            json!({
                "h": f.first().copied().unwrap_or(""),
                "p": if p.is_empty() { vec![] } else { p.split(' ').collect::<Vec<_>>() },
                "a": f.get(2).copied().unwrap_or(""),
                "t": f.get(3).and_then(|t| t.parse::<i64>().ok()),
                "refs": f.get(4).copied().unwrap_or(""),
                "s": f.get(5..).map(|m| m.join("\x1f")).unwrap_or_default(),
            })
        })
        .collect();
    let more = commits.len() > n;
    commits.truncate(n);
    Ok(json!({ "commits": commits, "more": more }))
}

pub(crate) struct CommitFile {
    pub st: String,
    pub from: Option<String>,
    pub path: String,
}

/// Tệp đổi trong một commit, so với cha thứ nhất (merge commit cũng vậy — giống GitKraken).
pub(crate) async fn commit_files(ctx: &Ctx, dir: &str, sha: &str) -> Vec<CommitFile> {
    let r = git(ctx, dir, &["diff-tree", "-r", "-M", "--root", "--no-commit-id", "--name-status", "-m", "--first-parent", "-z", sha], 15000).await;
    if !r.ok {
        return vec![];
    }
    let tok: Vec<&str> = r.out.split('\0').collect();
    let mut files = Vec::new();
    let mut i = 0;
    while i < tok.len() && files.len() < 2000 {
        let st = tok[i];
        i += 1;
        if st.is_empty() {
            continue;
        }
        let c = st.chars().next().unwrap().to_string();
        let mut next = || {
            let v = tok.get(i).copied().unwrap_or("").to_string();
            i += 1;
            v
        };
        if c == "R" || c == "C" {
            let from = next();
            let path = next();
            files.push(CommitFile { st: c, from: Some(from), path });
        } else {
            let path = next();
            files.push(CommitFile { st: c, from: None, path });
        }
    }
    files
}

pub(crate) async fn git_commit_info(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    let sha = bstr(body, "sha");
    if !is_sha(sha) {
        bail!("Invalid SHA.");
    }
    let show_args = ["show", "-s", "--format=%H%x1f%P%x1f%an%x1f%at%x1f%cn%x1f%ct%x1f%B", sha, "--"];
    let (show, files) = tokio::join!(
        git(ctx, &t.dir, &show_args, 15000),
        commit_files(ctx, &t.dir, sha),
    );
    if !show.ok {
        bail!("Commit not found.");
    }
    let f: Vec<&str> = show.out.split('\x1f').collect();
    let g = |i: usize| f.get(i).copied().unwrap_or("");
    let msg = f.get(6..).map(|b| b.join("\x1f")).unwrap_or_default();
    let msg = msg.trim();
    let (subject, rest) = match msg.find('\n') {
        Some(nl) => (&msg[..nl], msg[nl + 1..].trim()),
        None => (msg, ""),
    };
    Ok(json!({
        "sha": g(0), "parents": if g(1).is_empty() { vec![] } else { g(1).split(' ').collect::<Vec<_>>() },
        "author": g(2), "when": g(3).trim().parse::<i64>().ok(), "committer": g(4), "committed": g(5).trim().parse::<i64>().ok(),
        "subject": subject, "body": rest,
        "files": files.iter().map(|f| match &f.from {
            Some(from) => json!({ "st": f.st, "from": from, "path": f.path }),
            None => json!({ "st": f.st, "path": f.path }),
        }).collect::<Vec<_>>(),
    }))
}

// Diff một tệp: thay đổi đang làm (`staged` hay chưa) hoặc trong một commit. Tên tệp phải
// nằm trong danh sách server tự đọc, nên không xin được diff cả thư mục chứa `.env`.
pub(crate) const DIFF_MAX: usize = 400 * 1024;

pub(crate) async fn git_diff(ctx: &Ctx, body: &Value) -> R<Value> {
    // Phần thêm của bản thiết kế lại: diff giữa hai mốc (`from`, `to`, `ctx`) — xem marks.rs.
    if !bstr(body, "from").is_empty() || !bstr(body, "to").is_empty() {
        return crate::marks::diff_between(ctx, body).await;
    }
    let t = git_target(ctx, body).await?;
    let dir = t.dir.as_str();
    let path = js_string(body.get("path"));
    let mut args: Option<Vec<String>> = None;
    let from: Option<String>;
    let sha = bstr(body, "sha");
    if !sha.is_empty() {
        if !is_sha(sha) {
            bail!("Invalid SHA.");
        }
        let files = commit_files(ctx, dir, sha).await;
        let Some(f) = files.iter().find(|x| x.path == path) else { bail!("This commit does not contain that file.") };
        from = f.from.clone().filter(|s| !s.is_empty());
        if !is_secret(&path) && !from.as_deref().map(is_secret).unwrap_or(false) {
            let parent = crate::exec::git_out(ctx, dir, &["rev-parse", "-q", "--verify", &format!("{sha}^1")], 3000).await;
            let mut paths = Vec::new();
            if let Some(fr) = &from {
                paths.push(fr.clone());
            }
            paths.push(path.clone());
            let mut a: Vec<String> = if parent.is_empty() {
                vec!["show".into(), "--format=".into(), sha.into(), "--".into()]
            } else {
                vec!["diff".into(), "-M".into(), parent, sha.into(), "--".into()]
            };
            a.extend(paths);
            args = Some(a);
        }
    } else {
        let st = git_status(ctx, dir, "all", usize::MAX).await;
        let Some(f) = st.files.iter().find(|x| x.path == path) else { bail!("The file no longer has changes — click Refresh.") };
        from = f.orig.clone();
        if !is_secret(&path) && !from.as_deref().map(is_secret).unwrap_or(false) {
            args = Some(if f.xy == "??" {
                vec!["diff".into(), "--no-index".into(), "--".into(), "/dev/null".into(), path.clone()]
            } else if btrue(body, "staged") {
                let mut a: Vec<String> = vec!["diff".into(), "--cached".into(), "-M".into(), "--".into()];
                if let Some(fr) = &from {
                    a.push(fr.clone());
                }
                a.push(path.clone());
                a
            } else {
                vec!["diff".into(), "--".into(), path.clone()]
            });
        }
    }
    let Some(args) = args else { return Ok(json!({ "path": path, "from": from, "secret": true, "text": "", "cut": false })) };
    let r = git(ctx, dir, &args, 15000).await;
    // `diff --no-index` trả mã 1 khi hai bên khác nhau — vẫn là kết quả đúng.
    if !r.ok && !(r.code == json!(1) && !r.out.is_empty()) {
        let e = if r.err.is_empty() { "git diff failed" } else { r.err.as_str() };
        bail!("{}", e.trim());
    }
    let mut text = r.out;
    let cut = cut_at_line(&mut text, DIFF_MAX);
    Ok(json!({ "path": path, "from": from, "secret": false, "text": text, "cut": cut }))
}

// ─── Chế độ Files: cây tệp, nội dung tệp, lịch sử một tệp ───
// Cây = tệp git theo dõi + tệp mới chưa bị .gitignore (node_modules, dist không vào).
const TREE_MAX: usize = 30000;

pub(crate) async fn git_files(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    let (ls, st) = tokio::join!(
        git(ctx, &t.dir, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"], 20000),
        git_status(ctx, &t.dir, "all", 5000),
    );
    if !ls.ok {
        let e = hide_cred(ls.err.trim());
        bail!("{}", if e.is_empty() { "git ls-files failed".to_string() } else { e });
    }
    // --cached liệt kê một tệp xung đột ba lần (stage 1–3).
    let mut seen = HashSet::new();
    let all: Vec<&str> = ls.out.split('\0').filter(|x| !x.is_empty() && seen.insert(*x)).collect();
    // xy như `git status --porcelain`: trang tô màu tệp và chọn diff staged hay chưa.
    let mut xy = Map::new();
    for f in &st.files {
        xy.insert(f.path.clone(), json!(f.xy));
    }
    Ok(json!({ "files": all.iter().take(TREE_MAX).collect::<Vec<_>>(), "cut": all.len() > TREE_MAX, "xy": xy }))
}

// Nội dung tệp trên đĩa, cùng luật với /git-view: không ra khỏi repo, không vào .git, không đọc tệp bí mật.
pub(crate) const FILE_MAX: usize = 2 * 1024 * 1024;

/// Đọc tối đa `max` byte đầu của tệp.
fn read_head(path: &str, max: usize) -> std::io::Result<Vec<u8>> {
    let f = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    f.take(max as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

fn is_binary(buf: &[u8]) -> bool {
    buf[..buf.len().min(8000)].contains(&0)
}

pub(crate) fn valid_rel_path(path: &str) -> bool {
    !path.is_empty() && !path.split('/').any(bad_part)
}

pub(crate) async fn git_file(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    let path = js_string(body.get("path"));
    if !valid_rel_path(&path) {
        bail!("Invalid path.");
    }
    if is_secret(&path) {
        return Ok(json!({ "path": path, "secret": true }));
    }
    let root = realpath(&t.dir).ok_or_else(|| bad(format!("ENOENT: no such file or directory, realpath '{}'", t.dir)))?;
    let real = realpath(&join(&root, &path));
    let rel = real.as_deref().and_then(|r| rel_inside(r, &root));
    let (Some(real), Some(rel)) = (real, rel) else { return Ok(json!({ "path": path, "missing": true })) };
    if rel.split(SEP).any(|x| x == ".git") || is_secret(&rel.replace(SEP, "/")) {
        return Ok(json!({ "path": path, "secret": true }));
    }
    let st = std::fs::metadata(&real).map_err(|e| bad(e.to_string()))?;
    if !st.is_file() {
        return Ok(json!({ "path": path, "missing": true }));
    }
    let size = st.len();
    let buf = read_head(&real, FILE_MAX).map_err(|e| bad(e.to_string()))?;
    if is_binary(&buf) {
        return Ok(json!({ "path": path, "size": size, "binary": true }));
    }
    let cut = size as usize > FILE_MAX;
    Ok(json!({
        "path": path, "size": size, "text": String::from_utf8_lossy(&buf), "cut": cut,
        "hash": if cut { Value::Null } else { json!(sha256_hex(&buf)) },
    }))
}

// ─── Tệp một session agent đã sửa, theo đường dẫn tuyệt đối ───
// Agent hay sửa cả tệp ở repo khác mà worktree nối tới bằng symlink (libs/shared → ~/src/shared).
// Chỉ đọc được tệp nằm trong worktree, trong một repo đã có trên trang, hoặc trong một repo là đích
// của symlink nằm trong worktree. Tệp bí mật và .git bị chặn như gitFile.
fn scan_links(root: &str) -> HashMap<String, String> {
    let mut links = HashMap::new();
    let mut queue: VecDeque<(String, u32)> = VecDeque::from([(root.to_string(), 0)]);
    let mut visited = 0;
    while let Some((d, depth)) = queue.pop_front() {
        if visited >= 3000 {
            break;
        }
        visited += 1;
        let Ok(ents) = std::fs::read_dir(&d) else { continue };
        for e in ents.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == "node_modules" {
                continue;
            }
            let p = join(&d, &name);
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                if let Some(t) = realpath(&p) {
                    if !under_dir(&t, root) && std::fs::metadata(&t).map(|m| m.is_dir()).unwrap_or(false) {
                        links.insert(t, p[root.len() + 1..].to_string());
                    }
                }
            } else if ft.is_dir() && depth < 4 && !name.starts_with('.') && !crate::groups::SCAN_SKIP.contains(&name.as_str()) {
                queue.push_back((p, depth + 1));
            }
        }
    }
    links
}

async fn links_in(ctx: &Ctx, root: &str) -> Arc<HashMap<String, String>> {
    {
        let cache = ctx.links.lock().unwrap();
        if let Some(c) = cache.iter().find(|c| c.root == root) {
            if now_ms() - c.at < 30000 {
                return c.links.clone();
            }
        }
    }
    let r = root.to_string();
    let links = Arc::new(tokio::task::spawn_blocking(move || scan_links(&r)).await.unwrap_or_default());
    let mut cache = ctx.links.lock().unwrap();
    match cache.iter_mut().find(|c| c.root == root) {
        Some(c) => {
            c.at = now_ms();
            c.links = links.clone();
        }
        None => cache.push(LinkEntry { root: root.to_string(), at: now_ms(), links: links.clone() }),
    }
    if cache.len() > 30 {
        cache.remove(0);
    }
    links
}

/// Repo chứa một thư mục: đi ngược lên tìm `.git` (thư mục hoặc tệp — worktree, submodule).
fn repo_of(dir: &str) -> Option<String> {
    let mut d = dir.to_string();
    for _ in 0..40 {
        if exists(&join(&d, ".git")) {
            return Some(d);
        }
        let up = dirname(&d);
        if up == d {
            return None;
        }
        d = up;
    }
    None
}

/// Đường dẫn thật của một tệp; tệp đã xoá thì lấy thư mục cha thật + tên.
fn real_of(p: &str) -> Option<String> {
    realpath(p).or_else(|| realpath(&dirname(p)).map(|d| join(&d, &basename(p))))
}

#[derive(Default)]
struct Abs {
    real: Option<String>,
    missing: bool,
    secret: bool,
    outside: bool,
    repo: Option<String>,
    link: Option<String>,
    in_wt: bool,
}

async fn abs_check(ctx: &Ctx, dir: &str, p: &str) -> R<Abs> {
    if !is_abs(p) || p.contains('\0') {
        bail!("Invalid path.");
    }
    let abs = resolve(p);
    let root = realpath(dir).ok_or_else(|| bad(format!("ENOENT: no such file or directory, realpath '{dir}'")))?;
    let Some(real) = real_of(&abs) else { return Ok(Abs { missing: true, ..Default::default() }) };
    if [&abs, &real].iter().any(|x| x.split(SEP).any(|s| s == ".git") || is_secret(&x.replace(SEP, "/"))) {
        return Ok(Abs { real: Some(real), secret: true, ..Default::default() });
    }
    if under_dir(&real, &root) {
        return Ok(Abs { real: Some(real), repo: Some(root), in_wt: true, ..Default::default() });
    }
    let links = links_in(ctx, &root).await;
    let lnk = links.keys().filter(|t| under_dir(&real, t)).max_by_key(|t| t.len()).cloned();
    let repo = repo_of(&dirname(&real));
    let known = lnk.is_none() && repo.is_some() && git_repos(ctx, false).await.iter().any(|r| !r.real.is_empty() && under_dir(&real, &r.real));
    // Qua symlink trong worktree: chỉ khi đích là (một phần của) một repo git — "repo symlink".
    if (lnk.is_some() || under_dir(&abs, dir) || under_dir(&abs, &root)) && repo.is_some() {
        let link = lnk.and_then(|l| links.get(&l).cloned());
        return Ok(Abs { real: Some(real), repo, link, ..Default::default() });
    }
    if known {
        return Ok(Abs { real: Some(real), repo, ..Default::default() });
    }
    Ok(Abs { real: Some(real), outside: true, ..Default::default() })
}

pub(crate) async fn git_abs_info(ctx: &Ctx, body: &Value) -> R<Value> {
    let paths: Vec<&str> = body.get("paths").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).take(400).collect()).unwrap_or_default();
    let target = git_target(ctx, body).await;
    let mut out = Map::new();
    for p in paths {
        let c = match &target {
            Ok(t) => abs_check(ctx, &t.dir, p).await.unwrap_or_default(),
            Err(_) => Abs::default(),
        };
        let v = match (&c.repo, &c.real) {
            (Some(repo), Some(real)) => json!({
                "repo": repo, "name": basename(repo), "link": c.link, "inWt": c.in_wt,
                "rel": real.get(repo.len() + 1..).unwrap_or(""),
            }),
            _ => json!({ "outside": c.outside, "secret": c.secret, "missing": c.missing }),
        };
        out.insert(p.to_string(), v);
    }
    Ok(json!({ "info": out }))
}

pub(crate) async fn git_abs_file(ctx: &Ctx, body: &Value) -> R<Value> {
    let p = js_string(body.get("path"));
    if !is_abs(&p) || p.contains('\0') {
        bail!("Invalid path.");
    }
    let t = git_target(ctx, body).await?;
    let c = abs_check(ctx, &t.dir, &p).await?;
    if c.secret {
        return Ok(json!({ "path": p, "secret": true }));
    }
    if c.missing {
        return Ok(json!({ "path": p, "missing": true }));
    }
    if c.outside {
        return Ok(json!({ "path": p, "outside": true }));
    }
    let real = c.real.unwrap_or_default();
    let st = std::fs::metadata(&real).ok().filter(|m| m.is_file());
    let Some(st) = st else { return Ok(json!({ "path": p, "missing": true })) };
    let buf = read_head(&real, FILE_MAX).map_err(|e| bad(e.to_string()))?;
    if is_binary(&buf) {
        return Ok(json!({ "path": p, "size": st.len(), "binary": true }));
    }
    Ok(json!({ "path": p, "size": st.len(), "text": String::from_utf8_lossy(&buf), "cut": st.len() as usize > FILE_MAX, "real": real }))
}

/// Lưu một tệp đang có từ trình soạn của IDE. base = hash lúc đọc: tệp trên đĩa đã đổi từ đó (agent vừa
/// sửa) thì không ghi, trả conflict cùng nội dung mới — trừ khi force. Chỉ tệp văn bản thường trong
/// worktree; tệp bí mật, .git, symlink ra ngoài, clone phụ (readOnly) bị chặn như khi đọc.
pub(crate) async fn git_save(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    if let Some(ro) = &t.r.read_only {
        bail!("{ro}");
    }
    let path = js_string(body.get("path"));
    let Some(text) = body.get("text").and_then(Value::as_str) else { bail!("Nothing to save.") };
    if !valid_rel_path(&path) {
        bail!("Invalid path.");
    }
    if is_secret(&path) {
        bail!("Secret files cannot be edited here.");
    }
    let out = text.as_bytes();
    if out.len() > FILE_MAX {
        bail!("The file is too large to save here (over 2 MB).");
    }
    let root = realpath(&t.dir).ok_or_else(|| bad(format!("ENOENT: no such file or directory, realpath '{}'", t.dir)))?;
    let real = realpath(&join(&root, &path));
    let rel = real.as_deref().and_then(|r| rel_inside(r, &root));
    let (Some(real), Some(rel)) = (real, rel) else { bail!("{path} no longer exists.") };
    if rel.split(SEP).any(|x| x == ".git") || is_secret(&rel.replace(SEP, "/")) {
        bail!("Secret files cannot be edited here.");
    }
    let st = std::fs::metadata(&real).map_err(|e| bad(e.to_string()))?;
    if !st.is_file() {
        bail!("{path} is not a file.");
    }
    if st.len() as usize > FILE_MAX {
        bail!("The file is too large to edit here (over 2 MB).");
    }
    let cur = std::fs::read(&real).map_err(|e| bad(e.to_string()))?;
    if is_binary(&cur) {
        bail!("Binary files cannot be edited here.");
    }
    let hash = sha256_hex(&cur);
    if !btrue(body, "force") && body.get("base").and_then(Value::as_str) != Some(hash.as_str()) {
        return Ok(json!({ "conflict": true, "text": String::from_utf8_lossy(&cur), "hash": hash }));
    }
    let new_hash = sha256_hex(out);
    if hash != new_hash {
        std::fs::write(&real, out).map_err(|e| bad(e.to_string()))?;
    }
    Ok(json!({ "ok": true, "hash": new_hash, "size": out.len() }))
}

/// Các commit chạm vào một tệp, theo cả tên cũ khi đổi tên (--follow). `path` ở mỗi dòng là tên
/// tệp trong commit đó, để /api/git/diff lấy đúng diff.
pub(crate) async fn git_file_log(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    let path = js_string(body.get("path"));
    if path.is_empty() || path.starts_with('-') || path.contains('\0') {
        bail!("Invalid path.");
    }
    let want = bnum(body, "n");
    let n = (if want == 0.0 { 100.0 } else { want }).clamp(10.0, 1000.0) as usize;
    let r = git(ctx, &t.dir, &["log", "--follow", "-M", "-n", &(n + 1).to_string(), "--name-status",
        "--format=%x1e%H%x1f%an%x1f%at%x1f%s", "--", &format!(":(literal){path}")], 20000).await;
    if !r.ok {
        let quiet = r.err.contains("does not have any commits");
        return Ok(json!({ "commits": [], "more": false, "error": if quiet { Value::Null } else { json!(hide_cred(r.err.trim())) } }));
    }
    let mut commits = Vec::new();
    for rec in r.out.split('\x1e') {
        if rec.trim().is_empty() {
            continue;
        }
        let (head, rest) = match rec.find('\n') {
            Some(nl) => (&rec[..nl], &rec[nl + 1..]),
            None => (rec, ""),
        };
        let f: Vec<&str> = head.split('\x1f').collect();
        // Dòng name-status: "M\tpath" hay "R087\tcũ\tmới". Commit merge không có dòng nào → bỏ.
        let Some(ln) = rest.split('\n').find(|x| re!(r"^[A-Z]\d*\t").is_match(x)) else { continue };
        let c: Vec<&str> = ln.split('\t').collect();
        commits.push(json!({
            "h": f.first().copied().unwrap_or(""), "a": f.get(1).copied().unwrap_or(""),
            "t": f.get(2).and_then(|t| t.parse::<i64>().ok()), "s": f.get(3).copied().unwrap_or(""),
            "st": &c[0][..1], "path": c[c.len() - 1], "from": if c.len() > 2 { json!(c[1]) } else { Value::Null },
        }));
    }
    let more = commits.len() > n;
    commits.truncate(n);
    Ok(json!({ "commits": commits, "more": more }))
}
