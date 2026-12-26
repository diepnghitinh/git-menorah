//! Bản ghi review của một worktree + các route đọc/ghi nó (05-kien-truc.md mục 2, 3; 04-review.md).
//!
//! Bản ghi nằm ở `<git-common-dir>/menorah/review/<khoá>.json` — trong `.git` nên chỉ ở máy này,
//! không bao giờ vào commit. Khoá = tên thư mục của worktree `.worktrees/<slug>` (`~` cho checkout
//! chính; worktree nằm chỗ khác: `<tên thư mục>-<8 ký tự sha1 của đường dẫn>`). Ghi kiểu nguyên tử.
//!
//! # Bản ghi (`review`)
//! ```text
//! { version: 1,
//!   agentId: "n_8f2k1",                       // tên trong refs/menorah/<agentId>/<n>; server tự đặt "@<slug>" / "@main" khi app không gửi
//!   wt: ".worktrees/fix-login" | "",          // worktree của bản ghi
//!   branch: "feat/…" | null,                  // nhánh lúc chụp checkpoint gần nhất
//!   base: { branch: "develop", sha: "<40 hex>" } | null,
//!   checkpoints: [ { n: 0, sha, kind: "base", at },
//!                  { n: 1, sha, kind: "turn" | "review" | "discard", at: <ms>, summary?: "…", round?: 1 } ],
//!   round: 1,                                 // vòng review đang mở; Send back (checkpoint kind "review") tăng 1
//!   reviewedCheckpoint: 2 | null,             // checkpoint lúc Send back gần nhất
//!   viewed: { "<path>": "<blob sha lúc đánh dấu>" },
//!   comments: [ { id: "c_1", path, side: "new" | "old", line: 39, endLine: 41 | null, quote: "", body: "…",
//!                 state: "draft" | "sent" | "resolved" | "outdated", round: 1, createdAt: <ms> } ],
//!   general: "",
//!   verdict: null | "approved",
//!   merged: null | { into, sha, at } | { pushed: "origin/…" },
//!   discarded: null | { at: <ms>, branch: "feat/…" | null, head: "<sha>", wt: ".worktrees/…" },   // Discard agent, còn khôi phục được
//!   createdAt: <ms> }
//! ```
//!
//! # `GET /api/git/review?repo=<id>&wt=<rel>`   (hoặc `?repo=<id>&key=<khoá>` khi worktree không còn)
//! ```text
//! → { key: "<khoá>", exists: bool, review: { …bản ghi… } }
//! ```
//! Chưa có bản ghi: `exists: false`, `review` là bản mặc định (base tính từ cài đặt của repo, `checkpoints: []`)
//! — GET không ghi gì. Lỗi → 400 `{ error }` (`Repository not found — click Refresh.`, `Worktree <x> not found.`).
//!
//! # `POST /api/git/review`   — cập nhật từng phần; khoá không gửi thì giữ nguyên
//! ```text
//! { repo, wt,
//!   viewed?:   { "<path>": "<blob sha>" | null },          // null = bỏ đánh dấu
//!   comments?: [ { path, line, body, side?, endLine?, quote?, state?, id? }   // không có id (hoặc id chưa có) = thêm mới
//!              | { id, body?, state?, line?, endLine?, quote?, path?, side? } // id đã có = sửa các trường gửi kèm
//!              | { id, delete: true } ],
//!   general?:  "…",                                        // ≤ 8000 ký tự
//!   verdict?:  null | "approved",
//!   reviewedCheckpoint?: <n đang có> | null,
//!   round?:    <số nguyên ≥ 1>,
//!   merged?:   null | { pushed: "origin/…" } }             // `{ into, sha, at }` do `op: 'ship'` tự ghi
//! → { key, exists: true, review: { …bản ghi sau khi sửa… } }
//! ```
//! Chưa có bản ghi thì tạo (base = base mặc định của repo, checkpoint 0 = merge-base với HEAD).
//! Comment mới: server đặt `id` (`c_<n>`) nếu không gửi, `round` = vòng hiện tại, `createdAt`, `state` mặc định `draft`.
//! Giới hạn: 200 thao tác comment mỗi request, 500 comment mỗi bản ghi, body ≤ 8000, quote ≤ 2000, 5000 mục `viewed`.
//! Khoá lạ → 400 `Unknown review field: <k>`. Một giá trị sai thì không ghi gì.
//!
//! # `GET /api/git/review/list?repo=<id>`
//! ```text
//! → { items: [ { key, wt, branch, agentId, base, round, verdict, merged, discarded, createdAt,
//!                checkpoints: <số>, last: { n, sha, kind, at } | null,
//!                missing: bool } ] }          // missing = worktree của bản ghi không còn (và chưa discard)
//! ```
//! Dùng cho mục "discarded — còn khôi phục được" và trạng thái "Worktree missing".
//!
//! # `POST /api/git/review/summary`
//! ```text
//! { items: [ { repo, wt } ] }                 // tối đa 50; repo = id hoặc đường dẫn tuyệt đối của repo trong danh sách
//! → { items: [ { repo,                         // đúng giá trị request gửi
//!                repoId, wt, key, files: 3, add: 40, del: 7,
//!                state: "clean" | "unreviewed" | "sent-back" | "approved" | "merged",
//!                round: 1, drafts: 2,          // số comment state "draft"
//!                viewed: 1,                    // số tệp có dấu "đã xem" còn đúng với nội dung hiện tại
//!                verdict: "approved" | null,   // "approved" đúng khi state = approved
//!                merged: bool,                 // state = merged
//!                baseMoved: bool, baseAhead: 4, // base có commit mới mà nhánh này chưa có
//!                base: { branch, sha } | null }
//!            | { repo, wt, error: "…" } ] }    // cùng thứ tự với request
//! ```
//! `files`, `add`, `del` = thay đổi giữa mốc `base` và `work` (như `GET /api/git/changes`). Trạng thái:
//! `merged` khi bản ghi có `merged`, hoặc không còn thay đổi nào và HEAD (khác base.sha) đã nằm trong nhánh base;
//! `clean` khi không có thay đổi; `approved` khi `verdict` = approved; `sent-back` khi cây hiện tại giống hệt
//! checkpoint `reviewedCheckpoint`; còn lại `unreviewed`.
//!
//! # `GET /api/git/mergeable?repo=<id>&wt=<rel>[&into=<nhánh>]`
//! ```text
//! → { mergeable: bool, conflicts: ["<path>", …],
//!     base: "develop", baseSha: "<sha>", mergeBase: "<sha>",
//!     behind: 4, ahead: 2,                    // commit base có mà nhánh này chưa có / ngược lại
//!     dirty: bool }                           // true = ảnh chụp gồm cả thay đổi chưa commit
//! ```
//! Merge thử ảnh chụp hiện tại (kể cả tệp chưa commit) với base bằng `git merge-tree --write-tree` — không
//! đụng working tree, index hay nhánh nào. `into` bỏ trống = `base.branch` của bản ghi (không có thì base mặc định).
//! Lỗi 400: `Checking for conflicts needs git 2.40 or newer — this machine has git X.Y.`,
//! `Base branch <b> not found.`, `<b> and this branch share no history.`

use crate::checkpoint::snapshot_tree;
use crate::ctx::Ctx;
use crate::exec::{git, git_at_least, git_out, git_x, Extra};
use crate::guard::is_worktree_name;
use crate::marks::{changes_between, resolve_mark};
use crate::read::valid_rel_path;
use crate::repos::{count_rev, git_target, Target};
use crate::util::{bad, bail, basename, bstr, exists, join, now_ms, sha1_hex, truthy, utf16_len, write_atomic, R};
use futures_util::future::join_all;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

const COMMENTS_MAX: usize = 500;
const VIEWED_MAX: usize = 5000;
pub(crate) const DISCARD_KEEP_MS: i64 = 7 * 24 * 3600 * 1000;

/// Thư mục `.git` chung của repo (worktree nào cũng ra cùng một chỗ).
pub(crate) async fn common_dir(ctx: &Ctx, dir: &str) -> R<String> {
    let out = git_out(ctx, dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"], 3000).await;
    if out.is_empty() {
        bail!("Not a git repository.");
    }
    // git cũ hơn 2.31 không hiểu --path-format: in lại đúng cờ đó rồi mới tới đường dẫn tương đối.
    let last = out.lines().last().unwrap_or("");
    Ok(if crate::util::is_abs(last) { last.to_string() } else { join(dir, last) })
}

/// Khoá bản ghi của một worktree.
pub(crate) fn key_of_rel(rel: &str) -> String {
    if rel.is_empty() {
        return "~".into();
    }
    if let Some(slug) = rel.strip_prefix(".worktrees/") {
        if is_worktree_name(slug) {
            return slug.to_string();
        }
    }
    let name: String = basename(rel).chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '-' }).take(40).collect();
    format!("w{}-{}", name.trim_start_matches('-'), &sha1_hex(rel.as_bytes())[..8])
}

pub(crate) fn key_of(t: &Target) -> String {
    key_of_rel(&t.wt)
}

pub(crate) fn valid_key(key: &str) -> bool {
    key == "~" || (is_worktree_name(key) && key.len() <= 200)
}

/// agentId do app gửi: chữ, số, `_`, `-` (thành một đoạn của tên ref).
pub(crate) fn valid_agent_id(id: &str) -> bool {
    crate::util::re!(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$").is_match(id)
}

/// agentId server tự đặt: mở đầu bằng `@` nên không bao giờ trùng id app gửi.
pub(crate) fn default_agent_id(rel: &str) -> String {
    if rel.is_empty() {
        return "@main".into();
    }
    let key = key_of_rel(rel);
    if !key.is_empty() && key.len() <= 60 && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        format!("@{key}")
    } else {
        format!("@w-{}", &sha1_hex(rel.as_bytes())[..12])
    }
}

pub(crate) fn record_dir(common: &str) -> PathBuf {
    Path::new(common).join("menorah").join("review")
}

pub(crate) fn record_path(common: &str, key: &str) -> PathBuf {
    record_dir(common).join(format!("{key}.json"))
}

pub(crate) fn read_record(common: &str, key: &str) -> Option<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(record_path(common, key)).ok()?).ok()?;
    v.is_object().then_some(v)
}

fn write_record(common: &str, key: &str, rec: &Value) -> R<()> {
    let text = serde_json::to_string_pretty(rec).unwrap_or_default() + "\n";
    write_atomic(&record_path(common, key), text.as_bytes()).map_err(|e| bad(format!("Could not write the review record: {e}")))
}

pub(crate) fn new_record(agent: &str, wt: &str, branch: Option<&str>, base_branch: Option<&str>, base_sha: &str) -> Value {
    let at = now_ms();
    json!({
        "version": 1, "agentId": agent, "wt": wt, "branch": branch,
        "base": { "branch": base_branch, "sha": base_sha },
        "checkpoints": [{ "n": 0, "sha": base_sha, "kind": "base", "at": at }],
        "round": 1, "reviewedCheckpoint": null, "viewed": {}, "comments": [], "general": "",
        "verdict": null, "merged": null, "discarded": null, "createdAt": at,
    })
}

/// Ghi bản ghi mới nếu chưa có ai ghi trước; trả bản đang nằm trên đĩa.
pub(crate) fn create_record(ctx: &Ctx, common: &str, key: &str, rec: Value) -> R<Value> {
    let _g = ctx.rec_lock.lock().unwrap();
    if let Some(cur) = read_record(common, key) {
        return Ok(cur);
    }
    write_record(common, key, &rec)?;
    Ok(rec)
}

/// Đọc–sửa–ghi dưới khoá. `f` báo lỗi thì không ghi gì.
pub(crate) fn update_record<F>(ctx: &Ctx, common: &str, key: &str, f: F) -> R<Value>
where
    F: FnOnce(&mut Value) -> R<()>,
{
    let _g = ctx.rec_lock.lock().unwrap();
    let Some(mut rec) = read_record(common, key) else { bail!("No review record for this worktree.") };
    f(&mut rec)?;
    write_record(common, key, &rec)?;
    Ok(rec)
}

pub(crate) async fn head_sha(ctx: &Ctx, dir: &str) -> R<String> {
    let h = git_out(ctx, dir, &["rev-parse", "-q", "--verify", "HEAD^{commit}"], 3000).await;
    if h.is_empty() {
        bail!("No commits yet.");
    }
    Ok(h)
}

/// Base của worktree chưa có bản ghi: nhánh base mặc định của repo + merge-base với HEAD.
async fn guess_base(ctx: &Ctx, t: &Target, head: &str) -> (Option<String>, String) {
    let branch = crate::settings::default_base(ctx, t).await;
    let mut sha = String::new();
    if let Some(b) = &branch {
        if !b.starts_with('-') {
            sha = git_out(ctx, &t.dir, &["merge-base", b, "HEAD"], 5000).await;
        }
    }
    if !crate::guard::is_sha(&sha) {
        sha = head.to_string();
    }
    (branch, sha)
}

/// Bản ghi của worktree; chưa có thì tạo (worktree làm ngoài app, hoặc checkout chính).
pub(crate) async fn ensure_record(ctx: &Ctx, t: &Target, common: &str, key: &str) -> R<Value> {
    if let Some(rec) = read_record(common, key) {
        return Ok(rec);
    }
    let head = head_sha(ctx, &t.dir).await?;
    let (base_branch, base_sha) = guess_base(ctx, t, &head).await;
    let agent = default_agent_id(&t.wt);
    let branch = crate::run::head_branch(ctx, &t.dir).await;
    let r = git(ctx, &t.dir, &["update-ref", &format!("refs/menorah/{agent}/0"), &base_sha], 5000).await;
    if !r.ok {
        bail!("Could not record the base checkpoint: {}", r.err.trim());
    }
    create_record(ctx, common, key, new_record(&agent, &t.wt, branch.as_deref(), base_branch.as_deref(), &base_sha))
}

/// Bản mặc định cho GET khi chưa có bản ghi — không ghi gì.
async fn blank_record(ctx: &Ctx, t: &Target) -> Value {
    let head = head_sha(ctx, &t.dir).await.unwrap_or_default();
    let (base_branch, base_sha) = guess_base(ctx, t, &head).await;
    let mut rec = new_record(&default_agent_id(&t.wt), &t.wt, crate::run::head_branch(ctx, &t.dir).await.as_deref(), base_branch.as_deref(), &base_sha);
    rec["checkpoints"] = json!([]);
    rec["createdAt"] = Value::Null;
    if base_sha.is_empty() {
        rec["base"] = Value::Null;
    }
    rec
}

pub(crate) async fn review_get(ctx: &Ctx, q: &Value) -> R<Value> {
    let key = bstr(q, "key");
    if !key.is_empty() && bstr(q, "wt").is_empty() {
        // Worktree không còn (đã discard, hay bị xoá ngoài app): đọc thẳng theo khoá.
        if !valid_key(key) {
            bail!("Invalid review key.");
        }
        let t = git_target(ctx, &json!({ "repo": q.get("repo").cloned().unwrap_or(Value::Null) })).await?;
        let common = common_dir(ctx, &t.dir).await?;
        return Ok(match read_record(&common, key) {
            Some(rec) => json!({ "key": key, "exists": true, "review": rec }),
            None => json!({ "key": key, "exists": false, "review": null }),
        });
    }
    let t = git_target(ctx, q).await?;
    let common = common_dir(ctx, &t.dir).await?;
    let key = key_of(&t);
    Ok(match read_record(&common, &key) {
        Some(rec) => json!({ "key": key, "exists": true, "review": rec }),
        None => json!({ "key": key, "exists": false, "review": blank_record(ctx, &t).await }),
    })
}

fn text_field(v: &Value, name: &str, max: usize) -> R<String> {
    match v.as_str() {
        Some(s) if utf16_len(s) <= max && !s.contains('\0') => Ok(s.to_string()),
        _ => bail!("{name} must be text, at most {max} characters."),
    }
}

fn line_field(v: &Value, name: &str) -> R<i64> {
    match v.as_i64() {
        Some(n) if (0..=10_000_000).contains(&n) => Ok(n),
        _ => bail!("{name} must be a line number."),
    }
}

fn path_field(v: &Value) -> R<String> {
    match v.as_str() {
        Some(p) if valid_rel_path(p) && utf16_len(p) <= 1000 => Ok(p.to_string()),
        _ => bail!("Invalid path."),
    }
}

/// Áp một thao tác comment lên danh sách.
fn apply_comment(list: &mut Vec<Value>, op: &Value, round: i64) -> R<()> {
    let Some(o) = op.as_object() else { bail!("Each comment must be an object.") };
    let id = match o.get("id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if crate::util::re!(r"^[A-Za-z0-9_-]{1,40}$").is_match(s) => Some(s.clone()),
        Some(_) => bail!("Invalid comment id."),
    };
    let at = id.as_ref().and_then(|id| list.iter().position(|c| c["id"].as_str() == Some(id.as_str())));
    if truthy(o.get("delete")) {
        if let Some(i) = at {
            list.remove(i);
        }
        return Ok(());
    }
    // Soát từng trường gửi kèm trước khi đụng vào danh sách.
    let mut set: Map<String, Value> = Map::new();
    for (k, v) in o {
        match k.as_str() {
            "id" | "delete" => {}
            "path" => {
                set.insert(k.clone(), json!(path_field(v)?));
            }
            "side" => match v.as_str() {
                Some(s @ ("new" | "old")) => {
                    set.insert(k.clone(), json!(s));
                }
                _ => bail!("side must be new or old."),
            },
            "line" => {
                set.insert(k.clone(), json!(line_field(v, "line")?));
            }
            "endLine" => {
                set.insert(k.clone(), if v.is_null() { Value::Null } else { json!(line_field(v, "endLine")?) });
            }
            "quote" => {
                set.insert(k.clone(), json!(text_field(v, "quote", 2000)?));
            }
            "body" => {
                set.insert(k.clone(), json!(text_field(v, "body", 8000)?));
            }
            "state" => match v.as_str() {
                Some(s @ ("draft" | "sent" | "resolved" | "outdated")) => {
                    set.insert(k.clone(), json!(s));
                }
                _ => bail!("state must be draft, sent, resolved or outdated."),
            },
            _ => bail!("Unknown comment field: {k}"),
        }
    }
    if let Some(i) = at {
        for (k, v) in set {
            list[i][k] = v;
        }
        return Ok(());
    }
    if !set.contains_key("path") || !set.contains_key("line") || set.get("body").and_then(Value::as_str).map(|b| b.trim().is_empty()).unwrap_or(true) {
        bail!("A new comment needs path, line and body.");
    }
    if list.len() >= COMMENTS_MAX {
        bail!("This review already has {COMMENTS_MAX} comments.");
    }
    let id = id.unwrap_or_else(|| {
        let max = list.iter().filter_map(|c| c["id"].as_str()?.strip_prefix("c_")?.parse::<u64>().ok()).max().unwrap_or(0);
        format!("c_{}", max + 1)
    });
    let g = |k: &str, d: Value| set.get(k).cloned().unwrap_or(d);
    list.push(json!({
        "id": id, "path": g("path", Value::Null), "side": g("side", json!("new")), "line": g("line", json!(0)),
        "endLine": g("endLine", Value::Null), "quote": g("quote", json!("")), "body": g("body", json!("")),
        "state": g("state", json!("draft")), "round": round, "createdAt": now_ms(),
    }));
    Ok(())
}

/// Áp phần cập nhật của `POST /api/git/review` lên bản ghi.
fn apply_update(rec: &mut Value, body: &Value) -> R<()> {
    let Some(o) = body.as_object() else { bail!("Request body must be an object.") };
    for (k, v) in o {
        match k.as_str() {
            "repo" | "wt" => {}
            "viewed" => {
                let Some(m) = v.as_object() else { bail!("viewed must be an object of path → blob sha.") };
                if !rec["viewed"].is_object() {
                    rec["viewed"] = json!({});
                }
                let cur = rec["viewed"].as_object_mut().unwrap();
                for (p, sha) in m {
                    if !valid_rel_path(p) || utf16_len(p) > 1000 {
                        bail!("Invalid path.");
                    }
                    match sha {
                        Value::Null => {
                            cur.remove(p);
                        }
                        Value::String(s) if s.len() <= 64 && !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()) => {
                            cur.insert(p.clone(), json!(s));
                        }
                        _ => bail!("viewed values must be a blob sha or null."),
                    }
                }
                if cur.len() > VIEWED_MAX {
                    bail!("Too many viewed files (max {VIEWED_MAX}).");
                }
            }
            "comments" => {
                let Some(ops) = v.as_array().filter(|a| a.len() <= 200) else { bail!("comments must be a list of at most 200 changes.") };
                let round = rec["round"].as_i64().unwrap_or(1);
                let mut list = rec["comments"].as_array().cloned().unwrap_or_default();
                for op in ops {
                    apply_comment(&mut list, op, round)?;
                }
                rec["comments"] = Value::Array(list);
            }
            "general" => rec["general"] = json!(text_field(v, "general", 8000)?),
            "verdict" => match v {
                Value::Null => rec["verdict"] = Value::Null,
                Value::String(s) if s == "approved" => rec["verdict"] = json!("approved"),
                _ => bail!("verdict must be null or \"approved\"."),
            },
            "reviewedCheckpoint" => match v {
                Value::Null => rec["reviewedCheckpoint"] = Value::Null,
                _ => {
                    let has = v.as_i64().map(|n| rec["checkpoints"].as_array().map(|a| a.iter().any(|c| c["n"].as_i64() == Some(n))).unwrap_or(false));
                    if has != Some(true) {
                        bail!("Checkpoint {v} not found.");
                    }
                    rec["reviewedCheckpoint"] = v.clone();
                }
            },
            "round" => match v.as_i64() {
                Some(n) if (1..=100_000).contains(&n) => rec["round"] = json!(n),
                _ => bail!("round must be a positive whole number."),
            },
            "merged" => match v {
                Value::Null => rec["merged"] = Value::Null,
                Value::Object(m) if m.len() == 1 && m.get("pushed").map(Value::is_string).unwrap_or(false) => {
                    rec["merged"] = json!({ "pushed": text_field(&m["pushed"], "pushed", 300)? });
                }
                _ => bail!("merged must be null or {{ pushed: \"<remote>/<branch>\" }}."),
            },
            _ => bail!("Unknown review field: {k}"),
        }
    }
    Ok(())
}

pub(crate) async fn review_post(ctx: &Ctx, body: &Value) -> R<Value> {
    let t = git_target(ctx, body).await?;
    let common = common_dir(ctx, &t.dir).await?;
    let key = key_of(&t);
    ensure_record(ctx, &t, &common, &key).await?;
    let rec = update_record(ctx, &common, &key, |rec| apply_update(rec, body))?;
    Ok(json!({ "key": key, "exists": true, "review": rec }))
}

/// Mọi bản ghi review của repo: `(khoá, bản ghi)`.
pub(crate) fn all_records(common: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(record_dir(common)) else { return out };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(key) = name.strip_suffix(".json") else { continue };
        if !valid_key(key) {
            continue;
        }
        if let Some(rec) = read_record(common, key) {
            out.push((key.to_string(), rec));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub(crate) async fn review_list(ctx: &Ctx, q: &Value) -> R<Value> {
    let t = git_target(ctx, &json!({ "repo": q.get("repo").cloned().unwrap_or(Value::Null) })).await?;
    let common = common_dir(ctx, &t.dir).await?;
    let items: Vec<Value> = all_records(&common)
        .into_iter()
        .map(|(key, rec)| {
            let wt = rec["wt"].as_str().unwrap_or("").to_string();
            let cps = rec["checkpoints"].as_array().cloned().unwrap_or_default();
            let missing = rec["discarded"].is_null() && !wt.is_empty() && !t.wts.extra.iter().any(|w| w.rel == wt);
            json!({
                "key": key, "wt": wt, "branch": rec["branch"], "agentId": rec["agentId"], "base": rec["base"],
                "round": rec["round"], "verdict": rec["verdict"], "merged": rec["merged"], "discarded": rec["discarded"],
                "createdAt": rec["createdAt"], "checkpoints": cps.len(),
                "last": cps.last().map(|c| json!({ "n": c["n"], "sha": c["sha"], "kind": c["kind"], "at": c["at"] })),
                "missing": missing,
            })
        })
        .collect();
    Ok(json!({ "items": items }))
}

async fn summary_one(ctx: &Ctx, item: &Value) -> R<Value> {
    let t = git_target(ctx, item).await?;
    let dir = t.dir.as_str();
    let common = common_dir(ctx, dir).await?;
    let key = key_of(&t);
    let rec = read_record(&common, &key);
    let mut snap = None;
    let from = resolve_mark(ctx, &t, rec.as_ref(), "base", &mut snap).await?;
    let to = resolve_mark(ctx, &t, rec.as_ref(), "work", &mut snap).await?;
    let ch = changes_between(ctx, dir, &from.sha, &to.sha, usize::MAX).await?;
    let (files, add, del) = (ch.files.len(), ch.add, ch.del);
    let blank;
    let r = match &rec {
        Some(r) => r,
        None => {
            blank = Value::Null;
            &blank
        }
    };
    let base_branch = r["base"]["branch"].as_str().map(str::to_string).or(crate::settings::default_base(ctx, &t).await);
    let head = head_sha(ctx, dir).await.unwrap_or_default();
    // Base có commit mới mà nhánh này chưa có → "base moved".
    let base_ahead = match &base_branch {
        Some(b) if !b.starts_with('-') => count_rev(ctx, dir, &[&format!("HEAD..{b}")]).await.unwrap_or(0),
        _ => 0,
    };
    let state = if truthy(r.get("merged")) {
        "merged"
    } else if files == 0 {
        // Không còn gì khác base: đã merge xong (HEAD nằm trong base, khác điểm xuất phát), hay chưa làm gì.
        let started = r["base"]["sha"].as_str().unwrap_or("");
        let inside = match &base_branch {
            Some(b) if rec.is_some() && !head.is_empty() && head != started && !b.starts_with('-') => {
                git(ctx, dir, &["merge-base", "--is-ancestor", "HEAD", b], 5000).await.ok
            }
            _ => false,
        };
        if inside { "merged" } else { "clean" }
    } else if r["verdict"].as_str() == Some("approved") {
        "approved"
    } else {
        let reviewed = r["reviewedCheckpoint"].as_i64().and_then(|n| {
            r["checkpoints"].as_array()?.iter().find(|c| c["n"].as_i64() == Some(n))?.get("sha")?.as_str().map(str::to_string)
        });
        let same = match reviewed {
            Some(sha) if crate::guard::is_sha(&sha) => git_out(ctx, dir, &["rev-parse", "-q", "--verify", &format!("{sha}^{{tree}}")], 3000).await == to.sha,
            _ => false,
        };
        if same { "sent-back" } else { "unreviewed" }
    };
    let drafts = r["comments"].as_array().map(|a| a.iter().filter(|c| c["state"].as_str() == Some("draft")).count()).unwrap_or(0);
    // Đã xem = dấu còn đúng với blob hiện tại của tệp (tệp đổi sau khi đánh dấu thì không tính).
    let marks = r["viewed"].as_object();
    let viewed = ch
        .files
        .iter()
        .filter(|f| {
            let mark = f.sha.as_deref().or(f.old_sha.as_deref());
            mark.is_some() && marks.and_then(|m| m.get(&f.path)).and_then(Value::as_str) == mark
        })
        .count();
    Ok(json!({
        // `repo` trả lại đúng giá trị request gửi (id hoặc đường dẫn) để bên gọi ghép dòng.
        "repo": item.get("repo").cloned().unwrap_or(Value::Null), "repoId": t.r.id, "wt": t.wt, "key": key,
        "files": files, "add": add, "del": del, "state": state,
        "round": r["round"].as_i64().unwrap_or(1), "drafts": drafts, "viewed": viewed,
        "verdict": if state == "approved" { json!("approved") } else { Value::Null }, "merged": state == "merged",
        "baseMoved": base_ahead > 0, "baseAhead": base_ahead,
        "base": if r["base"].is_object() { r["base"].clone() } else { json!(base_branch.map(|b| json!({ "branch": b, "sha": from.sha }))) },
    }))
}

async fn summary_row(ctx: &Ctx, it: &Value) -> Value {
    match summary_one(ctx, it).await {
        Ok(v) => v,
        Err(e) => json!({ "repo": it.get("repo").cloned().unwrap_or(Value::Null), "wt": it.get("wt").cloned().unwrap_or(json!("")), "error": e.message }),
    }
}

pub(crate) async fn review_summary(ctx: &Ctx, body: &Value) -> R<Value> {
    let Some(items) = body.get("items").and_then(Value::as_array).filter(|a| a.len() <= 50) else { bail!("items must be a list of at most 50 {{ repo, wt }}.") };
    let mut out = Vec::with_capacity(items.len());
    // Mỗi mục chạy vài lệnh git: làm từng lô nhỏ để không bung quá nhiều tiến trình cùng lúc.
    for chunk in items.chunks(6) {
        let mut futs = Vec::with_capacity(chunk.len());
        for it in chunk {
            futs.push(summary_row(ctx, it));
        }
        let rows = join_all(futs).await;
        out.extend(rows);
    }
    Ok(json!({ "items": out }))
}

pub(crate) async fn mergeable(ctx: &Ctx, q: &Value) -> R<Value> {
    let t = git_target(ctx, q).await?;
    let dir = t.dir.as_str();
    if !git_at_least(ctx, 2, 40).await {
        let v = ctx.git_ver.get().copied().unwrap_or((0, 0));
        bail!("Checking for conflicts needs git 2.40 or newer — this machine has git {}.{}.", v.0, v.1);
    }
    let common = common_dir(ctx, dir).await?;
    let rec = read_record(&common, &key_of(&t));
    let into = bstr(q, "into");
    let base = if !into.is_empty() {
        Some(into.to_string())
    } else {
        match rec.as_ref().and_then(|r| r["base"]["branch"].as_str()) {
            Some(b) => Some(b.to_string()),
            None => crate::settings::default_base(ctx, &t).await,
        }
    };
    let Some(base) = base.filter(|b| !b.is_empty() && !b.starts_with('-')) else { bail!("No base recorded for this worktree.") };
    let base_sha = git_out(ctx, dir, &["rev-parse", "-q", "--verify", &format!("{base}^{{commit}}")], 3000).await;
    if base_sha.is_empty() {
        bail!("Base branch {base} not found.");
    }
    let head = head_sha(ctx, dir).await?;
    let mb = git_out(ctx, dir, &["merge-base", &base_sha, &head], 5000).await;
    if mb.is_empty() {
        bail!("{base} and this branch share no history.");
    }
    // Ảnh chụp gồm cả tệp chưa commit; cây giống HEAD thì dùng luôn HEAD.
    let snap = snapshot_tree(ctx, dir).await?;
    let head_tree = git_out(ctx, dir, &["rev-parse", "-q", "--verify", "HEAD^{tree}"], 3000).await;
    let dirty = snap.tree != head_tree;
    let ours = if dirty { crate::checkpoint::commit_tree(ctx, dir, &snap.tree, &head, "menorah trial merge").await? } else { head.clone() };
    let args = ["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z", &format!("--merge-base={mb}"), &base_sha, &ours];
    let r = git_x(ctx, dir, &args, 30000, Extra::default()).await;
    let conflicts: Vec<String> = if r.ok {
        vec![]
    } else if r.code == json!(1) {
        // `<cây>\0<tệp>\0…\0` — dừng ở mục rỗng (hết phần tên tệp).
        r.out.split('\0').skip(1).take_while(|x| !x.is_empty()).map(str::to_string).collect()
    } else {
        let e = r.err.trim();
        bail!("{}", if e.is_empty() { "git merge-tree failed" } else { e });
    };
    let behind = count_rev(ctx, dir, &[&format!("{head}..{base_sha}")]).await.unwrap_or(0);
    let ahead = count_rev(ctx, dir, &[&format!("{base_sha}..{head}")]).await.unwrap_or(0);
    Ok(json!({
        "mergeable": r.ok, "conflicts": conflicts, "base": base, "baseSha": base_sha, "mergeBase": mb,
        "behind": behind, "ahead": ahead, "dirty": dirty,
    }))
}

/// `ship` chạy xong êm: ghi `merged` vào bản ghi của worktree nguồn (nếu có bản ghi).
pub(crate) async fn mark_merged(ctx: &Ctx, t: &Target, into: &str, holder: &str) {
    let Ok(common) = common_dir(ctx, &t.main_path()).await else { return };
    let key = key_of(t);
    if read_record(&common, &key).is_none() {
        return;
    }
    let sha = git_out(ctx, holder, &["rev-parse", "-q", "--verify", "HEAD^{commit}"], 3000).await;
    let _ = update_record(ctx, &common, &key, |rec| {
        rec["merged"] = json!({ "into": into, "sha": sha, "at": now_ms() });
        Ok(())
    });
}

/// Xoá mọi ref checkpoint của một agent (không qua kế hoạch — dùng khi dọn bản ghi đã quá hạn).
pub(crate) async fn delete_refs(ctx: &Ctx, dir: &str, agent: &str) {
    let refs = agent_refs(ctx, dir, agent).await;
    if refs.is_empty() {
        return;
    }
    let stdin: String = refs.iter().map(|r| format!("delete {r}\n")).collect();
    let _ = git_x(ctx, dir, &["update-ref", "--stdin"], 15000, Extra { stdin: Some(stdin.into_bytes()), ..Default::default() }).await;
}

pub(crate) async fn agent_refs(ctx: &Ctx, dir: &str, agent: &str) -> Vec<String> {
    if agent.is_empty() || agent.contains(['/', '*', '?', '[', ' ']) {
        return vec![];
    }
    let pre = format!("refs/menorah/{agent}/");
    crate::exec::git_lines(ctx, dir, &["for-each-ref", "--format=%(refname)", &pre]).await.into_iter().filter(|r| r.starts_with(&pre)).collect()
}

/// Agent đã Discard quá 7 ngày: xoá ref checkpoint và bản ghi (05 mục 5).
pub(crate) async fn purge_discarded(ctx: &Ctx, common: &str, dir: &str) {
    let now = now_ms();
    for (key, rec) in all_records(common) {
        let Some(at) = rec["discarded"]["at"].as_i64() else { continue };
        if now - at < DISCARD_KEEP_MS {
            continue;
        }
        if let Some(agent) = rec["agentId"].as_str() {
            delete_refs(ctx, dir, agent).await;
        }
        let _g = ctx.rec_lock.lock().unwrap();
        let _ = std::fs::remove_file(record_path(common, &key));
    }
}

pub(crate) fn remove_record(ctx: &Ctx, common: &str, key: &str) {
    let _g = ctx.rec_lock.lock().unwrap();
    let p = record_path(common, key);
    if exists(&p.to_string_lossy()) {
        let _ = std::fs::remove_file(p);
    }
}
