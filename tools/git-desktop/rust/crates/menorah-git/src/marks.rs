//! So sánh giữa hai "mốc" của một worktree: danh sách tệp (`changes`), diff một tệp (`diff` với
//! `from`/`to`), và `discard-hunk` (05-kien-truc.md mục 3, 04-review.md).
//!
//! # Mốc (`from`, `to`)
//! - `base`   — merge-base của `base.branch` (bản ghi review) và `HEAD`; nhánh base không còn thì `base.sha`.
//!   Worktree chưa có bản ghi: tính từ base mặc định của repo.
//! - `head`   — commit HEAD.
//! - `work`   — ảnh chụp working tree ngay lúc gọi (tree object tạm, không tạo commit hay ref; gồm cả tệp
//!   chưa theo dõi, trừ tệp bí mật chưa theo dõi).
//! - `cp:<n>` — checkpoint số n của bản ghi review.
//! - `<sha>`  — 7–40 ký tự hex của một commit.
//!
//! Mặc định `from=base`, `to=work`. Mọi so sánh là cây với cây.
//!
//! # `GET /api/git/changes?repo=<id>&wt=<rel>&from=<mốc>&to=<mốc>`
//! ```text
//! → { from: { mark: "base", sha: "<commit|tree>" }, to: { mark: "work", sha: "<tree>" },
//!     files: [ { path: "src/a.ts",
//!                status: "A" | "M" | "D" | "R" | "C" | "T",
//!                from?: "src/old.ts",              // đường dẫn cũ, chỉ có khi R / C
//!                add: 31, del: 9,                  // 0 với tệp nhị phân
//!                sha: "<blob mới>" | null,         // null khi tệp bị xoá
//!                oldSha: "<blob cũ>" | null,       // null khi tệp mới
//!                binary: bool, secret: bool,       // secret: theo isSecret — `diff` không trả nội dung
//!                generated: bool,                  // lockfile, dist/, snapshot, *.min.js|css
//!                deps: bool,                       // manifest hoặc lockfile
//!                large: bool,                      // add + del > 400
//!                viewed: bool,                     // bản ghi review đánh dấu đúng blob này
//!                submodule?: true } ],
//!     total: { files: 3, add: 40, del: 9 },        // của cả danh sách, kể cả phần bị cắt
//!     truncated: false,                            // true khi hơn 5000 tệp (chỉ trả 5000 tệp đầu)
//!     skipped: [".env.local"] }                    // tệp chưa theo dõi không vào ảnh chụp `work`
//! ```
//!
//! # `GET /api/git/diff?repo&wt&path=<tệp>&from=<mốc>&to=<mốc>&ctx=<số dòng ngữ cảnh>`
//! Có `from` hoặc `to` thì diff theo mốc (không có thì chạy như cũ với `staged`, `sha`).
//! ```text
//! → { path, from: "<đường dẫn cũ>" | null, secret: bool, text: "<unified diff>", cut: bool,
//!     marks: { from: { mark, sha }, to: { mark, sha } } }
//! ```
//! `ctx` mặc định 3 (0…100000; số lớn = cả tệp). Giới hạn như cũ: tệp bí mật → `secret: true`, `text: ""`;
//! diff quá 400 KB bị cắt ở cuối dòng, `cut: true`. Tệp không đổi giữa hai mốc → 400
//! `No changes in that file between these two points.`
//!
//! # `op: 'discard-hunk'` trên `POST /api/git/run` (dry run → xác nhận → `expect`)
//! ```text
//! { repo, wt, op: "discard-hunk",
//!   path: "src/a.ts",
//!   hunk: "@@ -10,7 +10,9 @@ …\n context\n-old\n+new\n…",   // đúng một hunk lấy từ `diff` có `to=work`
//!   dryRun?: true, expect?: "<từ dry run>" }
//! → dry run: { title: "Discard hunk in src/a.ts", steps: [{ cmd: "git apply -R --whitespace=nowarn -", where }],
//!              warn: […], block: null | "…", expect, branch, patch: "<patch sẽ bị đảo>", dryRun: true }
//! → chạy:    { t, repo, wt, title, ok, steps: [{ cmd, code, out, where }], warn, … }   // như mọi `run`
//! ```
//! Đảo hunk đó trong working tree (`git apply -R`), không đụng index. Trước khi chạy server chụp một
//! checkpoint `discard` để còn lấy lại. Chặn: tệp bí mật; hunk không còn khớp tệp
//! (`This hunk no longer matches the file — refresh the diff and try again.`).
//! Hunk của một tệp mới để lại tệp rỗng — bỏ cả tệp thì dùng `op: 'discard'` sẵn có.

use crate::checkpoint::{snapshot_tree, Snap};
use crate::ctx::Ctx;
use crate::exec::{git, git_out, git_raw, Extra};
use crate::guard::{is_secret, is_sha};
use crate::plan::{hash12, short8, step, Plan};
use crate::read::{valid_rel_path, DIFF_MAX};
use crate::repos::{git_target, Status, Target};
use crate::review::{common_dir, key_of, read_record};
use crate::util::{bail, bstr, cut_at_line, js_string, re, utf16_len, R};
use serde_json::{json, Value};

const FILES_MAX: usize = 5000;

pub(crate) struct Mark {
    pub mark: String,
    /// Commit, hoặc tree với mốc `work`.
    pub sha: String,
}

impl Mark {
    fn to_json(&self) -> Value {
        json!({ "mark": self.mark, "sha": self.sha })
    }
}

async fn commit_of(ctx: &Ctx, dir: &str, rev: &str) -> String {
    git_out(ctx, dir, &["rev-parse", "-q", "--verify", &format!("{rev}^{{commit}}")], 3000).await
}

/// Đổi một mốc thành SHA. `snap` giữ ảnh chụp `work` để hai mốc cùng request dùng chung.
pub(crate) async fn resolve_mark(ctx: &Ctx, t: &Target, rec: Option<&Value>, mark: &str, snap: &mut Option<Snap>) -> R<Mark> {
    let dir = t.dir.as_str();
    let done = |sha: String| Ok(Mark { mark: mark.to_string(), sha });
    match mark {
        "base" => {
            let (branch, fallback) = match rec.filter(|r| r["base"].is_object()) {
                Some(r) => (r["base"]["branch"].as_str().map(str::to_string), r["base"]["sha"].as_str().unwrap_or("").to_string()),
                None => (crate::settings::default_base(ctx, t).await, String::new()),
            };
            if let Some(b) = branch.filter(|b| !b.is_empty() && !b.starts_with('-')) {
                let mb = git_out(ctx, dir, &["merge-base", &b, "HEAD"], 5000).await;
                if is_sha(&mb) {
                    return done(mb);
                }
            }
            if is_sha(&fallback) && !commit_of(ctx, dir, &fallback).await.is_empty() {
                return done(fallback);
            }
            bail!("No base recorded for this worktree.")
        }
        "head" => {
            let h = commit_of(ctx, dir, "HEAD").await;
            if h.is_empty() {
                bail!("No commits yet.");
            }
            done(h)
        }
        "work" => {
            if snap.is_none() {
                *snap = Some(snapshot_tree(ctx, dir).await?);
            }
            done(snap.as_ref().unwrap().tree.clone())
        }
        _ => {
            if let Some(n) = mark.strip_prefix("cp:") {
                let want = n.parse::<i64>().ok().filter(|_| n.bytes().all(|b| b.is_ascii_digit()));
                let sha = want.and_then(|n| {
                    rec?["checkpoints"].as_array()?.iter().find(|c| c["n"].as_i64() == Some(n))?.get("sha")?.as_str().map(str::to_string)
                });
                return match sha.filter(|s| is_sha(s)) {
                    Some(s) => done(s),
                    None => bail!("Checkpoint {n} not found."),
                };
            }
            if is_sha(mark) {
                let full = commit_of(ctx, dir, mark).await;
                if full.is_empty() {
                    bail!("Commit {} not found.", short8(mark));
                }
                return done(full);
            }
            bail!("Unknown mark: {mark}")
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ChFile {
    pub path: String,
    pub status: String,
    pub from: Option<String>,
    pub add: i64,
    pub del: i64,
    pub sha: Option<String>,
    pub old_sha: Option<String>,
    pub binary: bool,
    pub submodule: bool,
}

pub(crate) struct Changes {
    pub files: Vec<ChFile>,
    pub add: i64,
    pub del: i64,
}

fn blob(sha: &str) -> Option<String> {
    (!sha.bytes().all(|b| b == b'0')).then(|| sha.to_string())
}

/// Đọc output của `git diff --raw --numstat -z`: mọi dòng raw đứng trước, rồi tới numstat.
fn parse_raw_numstat(out: &str) -> Vec<ChFile> {
    let mut files: Vec<ChFile> = Vec::new();
    let mut tok = out.split('\0');
    let mut stat_i = 0usize;
    while let Some(t) = tok.next() {
        if t.is_empty() {
            continue;
        }
        if let Some(head) = t.strip_prefix(':') {
            // `<mode cũ> <mode mới> <sha cũ> <sha mới> <trạng thái>[điểm]`
            let f: Vec<&str> = head.split(' ').collect();
            if f.len() < 5 {
                continue;
            }
            let status = f[4].chars().next().unwrap_or('M');
            let first = tok.next().unwrap_or("").to_string();
            let (path, from) = if matches!(status, 'R' | 'C') { (tok.next().unwrap_or("").to_string(), Some(first)) } else { (first, None) };
            files.push(ChFile {
                path, status: status.to_string(), from,
                sha: blob(f[3]), old_sha: blob(f[2]),
                submodule: f[0] == "160000" || f[1] == "160000",
                ..Default::default()
            });
            continue;
        }
        // numstat: `<thêm>\t<bớt>\t<path>`; đổi tên thì path rỗng và hai mục sau là cũ, mới.
        let mut p = t.splitn(3, '\t');
        let (a, d, path) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
        let path = if path.is_empty() {
            tok.next();
            tok.next().unwrap_or("").to_string()
        } else {
            path.to_string()
        };
        // Cùng thứ tự với phần raw; lệch thì tìm theo đường dẫn.
        let i = if files.get(stat_i).map(|f| f.path == path).unwrap_or(false) { Some(stat_i) } else { files.iter().position(|f| f.path == path) };
        stat_i += 1;
        if let Some(f) = i.and_then(|i| files.get_mut(i)) {
            f.binary = a == "-" && d == "-";
            f.add = a.parse().unwrap_or(0);
            f.del = d.parse().unwrap_or(0);
        }
    }
    files
}

/// Danh sách tệp khác nhau giữa hai cây/commit.
pub(crate) async fn changes_between(ctx: &Ctx, dir: &str, from: &str, to: &str, _cap: usize) -> R<Changes> {
    let r = git(ctx, dir, &["diff", "-M", "--raw", "--numstat", "-z", "--no-abbrev", from, to], 30000).await;
    if !r.ok {
        let e = crate::util::hide_cred(r.err.trim());
        bail!("{}", if e.is_empty() { "git diff failed".to_string() } else { e });
    }
    let files = parse_raw_numstat(&r.out);
    let (add, del) = files.iter().fold((0, 0), |(a, d), f| (a + f.add, d + f.del));
    Ok(Changes { files, add, del })
}

const LOCKFILES: [&str; 14] = [
    "package-lock.json", "npm-shrinkwrap.json", "pnpm-lock.yaml", "yarn.lock", "bun.lockb", "bun.lock", "Cargo.lock", "go.sum",
    "composer.lock", "Gemfile.lock", "poetry.lock", "uv.lock", "Pipfile.lock", "flake.lock",
];
const MANIFESTS: [&str; 10] = [
    "package.json", "Cargo.toml", "go.mod", "requirements.txt", "pyproject.toml", "Pipfile", "Gemfile", "composer.json", "pom.xml", "build.gradle",
];

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Tệp sinh tự động (gập sẵn ở trang Review): lockfile, `dist/`, snapshot, bản đã nén.
pub(crate) fn is_generated(path: &str) -> bool {
    let name = file_name(path);
    LOCKFILES.contains(&name)
        || path.split('/').rev().skip(1).any(|seg| seg == "dist" || seg == "__snapshots__")
        || name.ends_with(".snap")
        || name.ends_with(".min.js")
        || name.ends_with(".min.css")
}

/// Manifest hoặc lockfile đổi → "Dependencies changed".
pub(crate) fn is_deps(path: &str) -> bool {
    let name = file_name(path);
    LOCKFILES.contains(&name) || MANIFESTS.contains(&name)
}

pub(crate) async fn changes(ctx: &Ctx, q: &Value) -> R<Value> {
    let t = git_target(ctx, q).await?;
    let dir = t.dir.as_str();
    let common = common_dir(ctx, dir).await?;
    let rec = read_record(&common, &key_of(&t));
    let mut snap = None;
    let from = resolve_mark(ctx, &t, rec.as_ref(), or(bstr(q, "from"), "base"), &mut snap).await?;
    let to = resolve_mark(ctx, &t, rec.as_ref(), or(bstr(q, "to"), "work"), &mut snap).await?;
    let ch = changes_between(ctx, dir, &from.sha, &to.sha, FILES_MAX).await?;
    let viewed = rec.as_ref().and_then(|r| r["viewed"].as_object());
    let rows: Vec<Value> = ch
        .files
        .iter()
        .take(FILES_MAX)
        .map(|f| {
            let secret = is_secret(&f.path) || f.from.as_deref().map(is_secret).unwrap_or(false);
            let mark = f.sha.as_deref().or(f.old_sha.as_deref());
            let mut o = json!({ "path": f.path, "status": f.status });
            if let Some(fr) = &f.from {
                o["from"] = json!(fr);
            }
            o["add"] = json!(f.add);
            o["del"] = json!(f.del);
            o["sha"] = json!(f.sha);
            o["oldSha"] = json!(f.old_sha);
            o["binary"] = json!(f.binary);
            o["secret"] = json!(secret);
            o["generated"] = json!(is_generated(&f.path));
            o["deps"] = json!(is_deps(&f.path));
            o["large"] = json!(f.add + f.del > 400);
            o["viewed"] = json!(mark.is_some() && viewed.and_then(|v| v.get(&f.path)).and_then(Value::as_str) == mark);
            if f.submodule {
                o["submodule"] = json!(true);
            }
            o
        })
        .collect();
    Ok(json!({
        "from": from.to_json(), "to": to.to_json(), "files": rows,
        "total": { "files": ch.files.len(), "add": ch.add, "del": ch.del },
        "truncated": ch.files.len() > FILES_MAX,
        "skipped": snap.map(|s| s.skipped).unwrap_or_default(),
    }))
}

fn or<'a>(s: &'a str, d: &'a str) -> &'a str {
    if s.is_empty() { d } else { s }
}

/// `GET /api/git/diff` có `from` / `to`: diff một tệp giữa hai mốc.
pub(crate) async fn diff_between(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    let dir = t.dir.as_str();
    let path = js_string(body.get("path"));
    if !valid_rel_path(&path) {
        bail!("Invalid path.");
    }
    let ctx_lines = match body.get("ctx") {
        None | Some(Value::Null) => 3,
        Some(Value::String(s)) if s.is_empty() => 3,
        Some(v) => {
            let n = v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()));
            match n {
                Some(n) if (0..=100_000).contains(&n) => n,
                _ => bail!("ctx must be a number of context lines (0–100000)."),
            }
        }
    };
    let common = common_dir(ctx, dir).await?;
    let rec = read_record(&common, &key_of(&t));
    let mut snap = None;
    let from = resolve_mark(ctx, &t, rec.as_ref(), or(bstr(body, "from"), "base"), &mut snap).await?;
    let to = resolve_mark(ctx, &t, rec.as_ref(), or(bstr(body, "to"), "work"), &mut snap).await?;
    // Tệp phải nằm trong danh sách thay đổi của đúng hai mốc này (và lấy đường dẫn cũ nếu đổi tên).
    let ch = changes_between(ctx, dir, &from.sha, &to.sha, usize::MAX).await?;
    let Some(f) = ch.files.iter().find(|x| x.path == path) else { bail!("No changes in that file between these two points.") };
    let old = f.from.clone().filter(|s| !s.is_empty());
    let marks = json!({ "from": from.to_json(), "to": to.to_json() });
    if is_secret(&path) || old.as_deref().map(is_secret).unwrap_or(false) {
        return Ok(json!({ "path": path, "from": old, "secret": true, "text": "", "cut": false, "marks": marks }));
    }
    let mut args: Vec<String> = vec!["diff".into(), "-M".into(), format!("-U{ctx_lines}"), from.sha.clone(), to.sha.clone(), "--".into()];
    if let Some(o) = &old {
        args.push(o.clone());
    }
    args.push(path.clone());
    let r = git(ctx, dir, &args, 15000).await;
    if !r.ok {
        let e = if r.err.is_empty() { "git diff failed" } else { r.err.as_str() };
        bail!("{}", e.trim());
    }
    let mut text = r.out;
    let cut = cut_at_line(&mut text, DIFF_MAX);
    Ok(json!({ "path": path, "from": old, "secret": false, "text": text, "cut": cut, "marks": marks }))
}

/// Soát một hunk và dựng patch một tệp quanh nó. `Err` = câu báo cho người dùng.
fn hunk_patch(path: &str, hunk: &str) -> Result<String, String> {
    const BAD: &str = "Send exactly one hunk, starting with its @@ line.";
    if hunk.is_empty() || utf16_len(hunk) > DIFF_MAX || hunk.contains('\0') {
        return Err(BAD.into());
    }
    let body = hunk.strip_suffix('\n').unwrap_or(hunk);
    let mut lines = body.split('\n');
    let head = lines.next().unwrap_or("");
    let Some(m) = re!(r"^@@ -(\d{1,9})(?:,(\d{1,9}))? \+(\d{1,9})(?:,(\d{1,9}))? @@").captures(head) else { return Err(BAD.into()) };
    let num = |i: usize| m.get(i).map(|x| x.as_str().parse::<u64>().unwrap_or(0)).unwrap_or(1);
    let (want_old, want_new) = (num(2), num(4));
    let (mut old, mut new) = (0u64, 0u64);
    let mut out = format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n{head}\n");
    for ln in lines {
        match ln.as_bytes().first() {
            // Dòng ngữ cảnh rỗng bị trình soạn cắt mất dấu cách đầu: coi như ngữ cảnh.
            None => {
                old += 1;
                new += 1;
                out.push_str(" \n");
                continue;
            }
            Some(b' ') => {
                old += 1;
                new += 1;
            }
            Some(b'-') => old += 1,
            Some(b'+') => new += 1,
            Some(b'\\') => {}
            _ => return Err(BAD.into()),
        }
        out.push_str(ln);
        out.push('\n');
    }
    if old != want_old || new != want_new || old + new == 0 {
        return Err(BAD.into());
    }
    Ok(out)
}

pub(crate) async fn plan_discard_hunk(ctx: &Ctx, t: &Target, _s: &Status, mut plan: Plan, body: &Value) -> R<Plan> {
    let path = js_string(body.get("path"));
    // Tên tệp đi vào dòng đầu của patch: ký tự điều khiển, nháy kép, dấu cách ở hai đầu sẽ làm git hiểu sai tên.
    if !valid_rel_path(&path) || utf16_len(&path) > 1000 || path.chars().any(|c| c.is_control() || c == '"') || path != path.trim() {
        bail!("Invalid path.");
    }
    if is_secret(&path) {
        return plan.block(format!("{path} is a secret file — this page will not change it."));
    }
    let patch = match hunk_patch(&path, body.get("hunk").and_then(Value::as_str).unwrap_or("")) {
        Ok(p) => p,
        Err(e) => bail!("{e}"),
    };
    plan.title = format!("Discard hunk in {path}");
    plan.expect.push_str(&format!("#{}", hash12(vec![path.clone(), patch.clone()])));
    // Thử trước, không ghi gì: hunk phải còn khớp đúng nội dung tệp trên đĩa.
    let chk = git_raw(ctx, &t.dir, &["apply", "-R", "--check", "--whitespace=nowarn", "-"], 15000, None, Extra { stdin: Some(patch.clone().into_bytes()), ..Default::default() }).await;
    if !chk.ok {
        return plan.block("This hunk no longer matches the file — refresh the diff and try again.");
    }
    let mut st = step(["apply", "-R", "--whitespace=nowarn", "-"]);
    st.stdin = Some(patch.clone().into_bytes());
    if !t.wt.is_empty() {
        st.where_ = Some(crate::plan::wt_short_name(&t.wt).to_string());
    }
    plan.steps.push(st);
    plan.warn.push("The lines of this hunk go back to what they were. A checkpoint is saved first, so the change can still be recovered.".into());
    plan.patch = Some(patch);
    plan.pre_checkpoint = Some("Before discarding a hunk");
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_numstat() {
        let z = "0".repeat(40);
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let out = format!(
            ":100644 000000 {a} {z} D\0gone.txt\0:100644 100644 {a} {a} R100\0keep.txt\0kept.txt\0:100644 100644 {a} {b} M\0my file.txt\0:000000 100644 {z} {b} A\0new.bin\0\
             0\t1\tgone.txt\x000\t0\t\0keep.txt\0kept.txt\x002\t1\tmy file.txt\0-\t-\tnew.bin\0"
        );
        let f = parse_raw_numstat(&out);
        assert_eq!(f.len(), 4);
        assert_eq!((f[0].status.as_str(), f[0].del, f[0].sha.clone()), ("D", 1, None));
        assert_eq!((f[1].status.as_str(), f[1].path.as_str(), f[1].from.as_deref()), ("R", "kept.txt", Some("keep.txt")));
        assert_eq!((f[2].add, f[2].del), (2, 1));
        assert!(f[3].binary && f[3].old_sha.is_none());
    }

    #[test]
    fn hunks() {
        let p = hunk_patch("a b.txt", "@@ -1,2 +1,3 @@ fn x\n one\n-two\n+2\n+3\n").unwrap();
        assert!(p.starts_with("diff --git a/a b.txt b/a b.txt\n--- a/a b.txt\n+++ b/a b.txt\n@@ -1,2 +1,3 @@ fn x\n"));
        assert!(p.ends_with("+3\n"));
        assert!(hunk_patch("a", "@@ -1,2 +1,3 @@\n one\n").is_err());
        assert!(hunk_patch("a", "@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@\n-c\n+d\n").is_err());
        assert!(hunk_patch("a", "diff --git a/x b/x\n").is_err());
    }

    #[test]
    fn flags() {
        assert!(is_generated("pnpm-lock.yaml") && is_generated("apps/web/dist/a.js") && is_generated("x/__snapshots__/a.snap"));
        assert!(!is_generated("src/dist.ts") && !is_generated("dist"));
        assert!(is_deps("apps/api/package.json") && is_deps("Cargo.lock") && !is_deps("src/package.ts"));
    }
}
