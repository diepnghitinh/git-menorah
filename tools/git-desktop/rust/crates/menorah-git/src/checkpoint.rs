//! Checkpoint: chụp working tree thành một commit ẩn dưới `refs/menorah/<agentId>/<n>` mà không
//! đụng index thật, HEAD, nhánh hay working tree (05-kien-truc.md mục 5). Ref này không bao giờ
//! được push (không có đường nào trong server ghép ra refspec `refs/menorah/*`).
//!
//! # `POST /api/git/checkpoint`
//! ```text
//! { repo: "<id>" | "/abs/repo", wt: "<rel>" | "" | null,   // repo: id hoặc đường dẫn của repo trong danh sách
//!   path?: "/abs/repo",                        // dùng khi `repo` không khớp (app desktop gửi cả hai)
//!   agentId?: "…",                             // nhận nhưng bỏ qua: tên ref lấy từ bản ghi review của worktree
//!   kind?: "turn" | "review" | "discard",     // mặc định "turn"
//!   summary?: "…" }                            // ≤ 500 ký tự (dài hơn thì cắt)
//! → { n: 3,                                    // số của checkpoint (không đổi thì là số của cái gần nhất)
//!     sha: "<40 hex>",                         // commit ẩn; n = 0 là chính commit base
//!     changed: true,                           // false = cây giống hệt checkpoint trước, không tạo gì
//!     kind: "turn", ref: "refs/menorah/<agentId>/3", round: 1,
//!     skipped: [".env.local", …] }             // tệp chưa theo dõi bị bỏ ra ngoài ảnh chụp (bí mật, hoặc > 20 MB)
//! ```
//! - `turn`: sau mỗi lượt của agent. Có thay đổi thì `verdict` của bản ghi review về `null`.
//! - `review`: lúc Send back. `reviewedCheckpoint` = checkpoint này (cây không đổi thì dùng lại cái gần nhất
//!   và đổi `kind` của nó thành `review`), comment `draft` → `sent`, `round` tăng 1, `verdict` về `null`.
//!   `round` trong response là vòng vừa gửi đi.
//! - `discard`: server tự chụp trước `discard`-hunk / Discard agent; app không cần gọi.
//!
//! Cách chụp: chép index thật ra tệp tạm, `GIT_INDEX_FILE=<tạm> git add -u`, thêm tệp chưa theo dõi
//! (theo `.gitignore`, trừ tệp bí mật theo `isSecret`), `git write-tree`, `git commit-tree -p HEAD`,
//! `git update-ref`. Tối đa 50 checkpoint mỗi agent: quá thì bỏ các checkpoint `turn` cũ nhất
//! (không bao giờ bỏ số 0, cái mới nhất, hay cái đang là `reviewedCheckpoint`).
//! Chưa có bản ghi review thì tạo luôn (xem review.rs). Lỗi → 400 `{ error }`: `No commits yet.`,
//! `Unknown checkpoint kind: <x>`, hoặc câu của git.

use crate::ctx::Ctx;
use crate::exec::{git, git_out, git_raw, git_x, Extra, GitOut};
use crate::guard::is_secret;
use crate::repos::{git_target, Target};
use crate::review::{common_dir, ensure_record, head_sha, key_of, update_record};
use crate::util::{bail, bstr, dirname, exists, is_abs, join, js_slice, now_ms, R};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};

const CP_MAX: usize = 50;
const UNTRACKED_FILE_MAX: u64 = 20 * 1024 * 1024;
const UNTRACKED_MAX: usize = 20000;

pub(crate) struct Snap {
    pub tree: String,
    /// Tệp chưa theo dõi không vào ảnh chụp.
    pub skipped: Vec<String>,
}

pub(crate) struct Cp {
    pub n: i64,
    pub sha: String,
    pub refname: String,
    pub changed: bool,
    pub kind: String,
    pub round: i64,
    pub skipped: Vec<String>,
}

fn fail(what: &str, r: &GitOut) -> crate::util::ApiError {
    let e = crate::util::hide_cred(if r.err.trim().is_empty() { r.out.trim() } else { r.err.trim() });
    crate::util::bad(if e.is_empty() { format!("{what} failed") } else { e })
}

/// Xoá tệp index tạm (và tệp `.lock` git để lại nếu bị giết giữa chừng) khi ra khỏi hàm.
struct TmpIndex(String);
impl Drop for TmpIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{}.lock", self.0));
    }
}

/// Ảnh chụp working tree thành một tree object. Chỉ ghi object mới và một tệp index tạm trong
/// thư mục git của worktree — index thật, HEAD, working tree giữ nguyên.
pub(crate) async fn snapshot_tree(ctx: &Ctx, dir: &str) -> R<Snap> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let out = git_out(ctx, dir, &["rev-parse", "--path-format=absolute", "--git-path", "index"], 3000).await;
    let last = out.lines().last().unwrap_or("");
    if last.is_empty() {
        bail!("Not a git repository.");
    }
    let index = if is_abs(last) { last.to_string() } else { join(dir, last) };
    let tmp = TmpIndex(join(&dirname(&index), &format!("menorah-index.{}.{}", std::process::id(), SEQ.fetch_add(1, Ordering::SeqCst))));
    if exists(&index) {
        // Giữ stat đã lưu của index thật: `add -u` chỉ băm lại tệp đã đổi.
        std::fs::copy(&index, &tmp.0).map_err(|e| crate::util::bad(format!("Could not copy the index: {e}")))?;
    }
    let env = [("GIT_INDEX_FILE", tmp.0.as_str())];
    let x = || Extra { env: &env, ..Default::default() };
    let r = git_x(ctx, dir, &["add", "-u"], 60000, x()).await;
    if !r.ok {
        return Err(fail("git add", &r));
    }
    // Tên tệp đi nguyên byte từ `ls-files` sang `update-index` (tên không phải UTF-8 vẫn đúng).
    let ls = git_raw(ctx, dir, &["ls-files", "--others", "--exclude-standard", "-z"], 30000, None, x()).await;
    if !ls.ok {
        bail!("{}", if ls.err.trim().is_empty() { "git ls-files failed" } else { ls.err.trim() });
    }
    let mut stdin: Vec<u8> = Vec::new();
    let mut added = 0usize;
    let mut skipped: Vec<String> = Vec::new();
    let mut more = 0usize;
    for raw in ls.out.split(|b| *b == 0) {
        // Thư mục kết thúc bằng `/` là một repo git lồng bên trong — không chụp.
        if raw.is_empty() || raw.ends_with(b"/") {
            continue;
        }
        let p = String::from_utf8_lossy(raw);
        let big = || std::fs::symlink_metadata(join(dir, &p)).map(|m| m.is_file() && m.len() > UNTRACKED_FILE_MAX).unwrap_or(false);
        if is_secret(&p) || added >= UNTRACKED_MAX || big() {
            if skipped.len() < 50 { skipped.push(p.into_owned()) } else { more += 1 }
            continue;
        }
        stdin.extend_from_slice(raw);
        stdin.push(0);
        added += 1;
    }
    if more > 0 {
        skipped.push(format!("… and {more} more"));
    }
    if added > 0 {
        let r = git_x(ctx, dir, &["update-index", "--add", "-z", "--stdin"], 120000, Extra { env: &env, stdin: Some(stdin), ..Default::default() }).await;
        if !r.ok {
            return Err(fail("git update-index", &r));
        }
    }
    let r = git_x(ctx, dir, &["write-tree"], 30000, x()).await;
    let tree = r.out.trim().to_string();
    if !r.ok || !crate::guard::is_sha(&tree) {
        return Err(fail("git write-tree", &r));
    }
    Ok(Snap { tree, skipped })
}

/// Commit không nhánh nào trỏ tới, tác giả cố định (máy chưa đặt user.email vẫn chụp được).
pub(crate) async fn commit_tree(ctx: &Ctx, dir: &str, tree: &str, parent: &str, msg: &str) -> R<String> {
    let env = [
        ("GIT_AUTHOR_NAME", "GitMenorah"), ("GIT_AUTHOR_EMAIL", "menorah@localhost"),
        ("GIT_COMMITTER_NAME", "GitMenorah"), ("GIT_COMMITTER_EMAIL", "menorah@localhost"),
    ];
    let r = git_x(ctx, dir, &["commit-tree", tree, "-p", parent, "-m", msg], 15000, Extra { env: &env, pre: &["-c", "commit.gpgsign=false"], ..Default::default() }).await;
    let sha = r.out.trim().to_string();
    if !r.ok || !crate::guard::is_sha(&sha) {
        return Err(fail("git commit-tree", &r));
    }
    Ok(sha)
}

async fn tree_of(ctx: &Ctx, dir: &str, rev: &str) -> String {
    git_out(ctx, dir, &["rev-parse", "-q", "--verify", &format!("{rev}^{{tree}}")], 3000).await
}

/// Chụp một checkpoint cho worktree `t`. Cây không đổi so với checkpoint trước thì không tạo gì.
pub(crate) async fn take(ctx: &Ctx, t: &Target, kind: &str, summary: &str) -> R<Cp> {
    if !matches!(kind, "turn" | "review" | "discard") {
        bail!("Unknown checkpoint kind: {kind}");
    }
    let dir = t.dir.as_str();
    let _g = ctx.cp_lock.lock().await;
    let common = common_dir(ctx, dir).await?;
    let key = key_of(t);
    let rec = ensure_record(ctx, t, &common, &key).await?;
    let head = head_sha(ctx, dir).await?;
    let agent = rec["agentId"].as_str().unwrap_or("").to_string();
    if agent.is_empty() || agent.contains('/') {
        bail!("The review record of this worktree has no agent id.");
    }
    let snap = snapshot_tree(ctx, dir).await?;
    let cps = rec["checkpoints"].as_array().cloned().unwrap_or_default();
    let last = cps.last().cloned().unwrap_or(Value::Null);
    let last_n = last["n"].as_i64().unwrap_or(-1);
    let last_sha = last["sha"].as_str().unwrap_or("").to_string();
    let mut same = !last_sha.is_empty() && tree_of(ctx, dir, &last_sha).await == snap.tree;
    // Trước khi bỏ nhánh: checkpoint cuối phải giữ được cả commit HEAD (cha của nó), không chỉ cây.
    if same && kind == "discard" {
        let parent = if last_n == 0 { last_sha.clone() } else { git_out(ctx, dir, &["rev-parse", "-q", "--verify", &format!("{last_sha}^1")], 3000).await };
        same = parent == head;
    }
    let max_n = cps.iter().filter_map(|c| c["n"].as_i64()).max().unwrap_or(-1);
    let (n, sha) = if same {
        (last_n, last_sha)
    } else {
        let n = max_n + 1;
        let sha = commit_tree(ctx, dir, &snap.tree, &head, &format!("menorah checkpoint {n}")).await?;
        let r = git(ctx, dir, &["update-ref", &format!("refs/menorah/{agent}/{n}"), &sha], 5000).await;
        if !r.ok {
            return Err(fail("git update-ref", &r));
        }
        (n, sha)
    };
    let branch = crate::run::head_branch(ctx, dir).await;
    let summary = js_slice(summary.trim(), 500).to_string();
    let mut round = 0;
    let mut dropped: Vec<i64> = Vec::new();
    update_record(ctx, &common, &key, |rec| {
        if !rec["checkpoints"].is_array() {
            rec["checkpoints"] = json!([]);
        }
        round = rec["round"].as_i64().unwrap_or(1);
        if !same {
            let mut e = json!({ "n": n, "sha": sha, "kind": kind, "at": now_ms() });
            if !summary.is_empty() {
                e["summary"] = json!(summary);
            }
            if kind == "review" {
                e["round"] = json!(round);
            }
            rec["checkpoints"].as_array_mut().unwrap().push(e);
        }
        rec["branch"] = json!(branch);
        if kind == "turn" && !same {
            // Agent đổi mã sau khi đã Approve: phải xem lại.
            rec["verdict"] = Value::Null;
        }
        if kind == "review" {
            if same {
                if let Some(e) = rec["checkpoints"].as_array_mut().unwrap().iter_mut().find(|c| c["n"].as_i64() == Some(n)) {
                    if e["kind"].as_str() == Some("turn") {
                        e["kind"] = json!("review");
                        e["round"] = json!(round);
                    }
                }
            }
            rec["reviewedCheckpoint"] = json!(n);
            if let Some(list) = rec["comments"].as_array_mut() {
                for c in list.iter_mut().filter(|c| c["state"].as_str() == Some("draft")) {
                    c["state"] = json!("sent");
                }
            }
            rec["round"] = json!(round + 1);
            rec["verdict"] = Value::Null;
        }
        dropped = prune(rec, n);
        Ok(())
    })?;
    for d in dropped {
        git(ctx, dir, &["update-ref", "-d", &format!("refs/menorah/{agent}/{d}")], 5000).await;
    }
    Ok(Cp { n, sha, refname: format!("refs/menorah/{agent}/{n}"), changed: !same, kind: kind.to_string(), round, skipped: snap.skipped })
}

/// Giữ tối đa `CP_MAX` checkpoint (không tính số 0): bỏ `turn` cũ nhất trước, rồi tới loại khác.
/// Không bỏ cái mới nhất (`latest`) và cái đang là `reviewedCheckpoint`. Trả các số đã bỏ.
fn prune(rec: &mut Value, latest: i64) -> Vec<i64> {
    let keep = rec["reviewedCheckpoint"].as_i64();
    let Some(list) = rec["checkpoints"].as_array_mut() else { return vec![] };
    let mut gone = Vec::new();
    for only_turn in [true, false] {
        loop {
            let live = list.iter().filter(|c| c["n"].as_i64() != Some(0)).count();
            if live <= CP_MAX {
                return gone;
            }
            let pos = list.iter().position(|c| {
                let n = c["n"].as_i64();
                n != Some(0) && n != Some(latest) && n != keep && (!only_turn || c["kind"].as_str() == Some("turn"))
            });
            match pos {
                Some(i) => {
                    if let Some(n) = list.remove(i)["n"].as_i64() {
                        gone.push(n);
                    }
                }
                None => break,
            }
        }
    }
    gone
}

pub(crate) async fn checkpoint_post(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, &json!({ "repo": crate::repos::repo_key(body), "wt": body.get("wt").cloned().unwrap_or(Value::Null) })).await?;
    let kind = match body.get("kind") {
        None | Some(Value::Null) => "turn".to_string(),
        Some(Value::String(s)) if s.is_empty() => "turn".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => bail!("Unknown checkpoint kind: {v}"),
    };
    let cp = take(ctx, &t, &kind, bstr(body, "summary")).await?;
    Ok(json!({ "n": cp.n, "sha": cp.sha, "changed": cp.changed, "kind": cp.kind, "ref": cp.refname, "round": cp.round, "skipped": cp.skipped }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_drops_oldest_turns_first() {
        let mut cps = vec![json!({ "n": 0, "kind": "base" })];
        for n in 1..=60 {
            cps.push(json!({ "n": n, "kind": if n == 2 { "review" } else { "turn" } }));
        }
        let mut rec = json!({ "checkpoints": cps, "reviewedCheckpoint": 3 });
        let gone = prune(&mut rec, 60);
        assert_eq!(gone.len(), 10);
        assert!(!gone.contains(&0) && !gone.contains(&2) && !gone.contains(&3) && !gone.contains(&60));
        assert_eq!(gone[0], 1);
        assert_eq!(rec["checkpoints"].as_array().unwrap().len(), 51);
    }
}
