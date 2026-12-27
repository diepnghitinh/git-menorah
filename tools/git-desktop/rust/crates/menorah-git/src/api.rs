//! Bảng route JSON của trang Git (`gitRoute` của bản gốc) — một hàm xử lý dùng chung cho HTTP
//! và `Server::api`. Các route trả tệp (trang, vendor, `/git-view/`) nằm ở http.rs.
//!
//! Route thêm của bản thiết kế lại (dạng JSON ghi ở đầu module tương ứng):
//!   GET  /api/git/settings?repo            POST /api/git/settings            → settings.rs
//!   POST /api/git/pick-repo                                                   → suggest.rs
//!   POST /api/git/checkpoint                                                  → checkpoint.rs
//!   GET  /api/git/changes?repo&wt&from&to  GET  /api/git/diff …&from&to&ctx   → marks.rs
//!   GET  /api/git/review?repo&wt           POST /api/git/review               → review.rs
//!   GET  /api/git/review/list?repo         POST /api/git/review/summary       → review.rs
//!   GET  /api/git/mergeable?repo&wt[&into]                                    → review.rs
//!   POST /api/git/review-advise                                                → advise.rs
//!   GET  /api/git/locate?path                                                  → repos.rs
//!   POST /api/git/run với op agent-wt | archive-agent | restore-agent (agent.rs), discard-hunk (marks.rs),
//!        ship + into (plan.rs)

use crate::ctx::Ctx;
use crate::read::FILE_MAX;
use crate::util::{bstr, truthy, ApiError, R};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const GET_ROUTES: [&str; 21] = [
    "repos", "detail", "history", "progress", "graph", "commit", "diff", "files", "file", "file-log", "groups", "overview", "accounts", "clone",
    // phần thêm
    "settings", "changes", "review", "review/list", "mergeable", "version", "locate",
];
const POST_ROUTES: [&str; 18] = [
    "run", "save", "identity", "suggest-message", "pick-repo", "extra", "abs-info", "abs-file", "groups/scan", "groups", "accounts", "clone", "pick",
    // phần thêm
    "settings", "checkpoint", "review", "review/summary", "review-advise",
];

fn route_of(path: &str) -> Option<&str> {
    path.strip_prefix("/api/git/")
}

/// Route có thật không (để lớp HTTP trả 404 trước khi đọc body).
pub(crate) fn known(method: &str, path: &str) -> bool {
    match (method, route_of(path)) {
        ("GET", Some(r)) => GET_ROUTES.contains(&r),
        ("POST", Some(r)) => POST_ROUTES.contains(&r),
        _ => false,
    }
}

/// Giới hạn body của một route POST (`readBody` của bản gốc: 200000, riêng `save` là 3 lần FILE_MAX).
pub(crate) fn body_limit(path: &str) -> usize {
    if path == "/api/git/save" { FILE_MAX * 3 } else { 200_000 }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Giải mã `%XX` (và `+` → dấu cách khi `plus`). `None` khi chuỗi `%` hỏng và `strict`.
pub(crate) fn percent_decode(s: &str, plus: bool, strict: bool) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => match (b.get(i + 1).copied().and_then(hex_val), b.get(i + 2).copied().and_then(hex_val)) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                _ if strict => return None,
                _ => out.push(b'%'),
            },
            b'+' if plus => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(s) => Some(s),
        Err(_) if strict => None,
        Err(e) => Some(String::from_utf8_lossy(e.as_bytes()).into_owned()),
    }
}

/// `Object.fromEntries(url.searchParams)`: mọi giá trị là chuỗi, khoá lặp thì lấy cái sau.
pub(crate) fn parse_query(query: &str) -> Value {
    let mut o = Map::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let k = percent_decode(k, true, false).unwrap_or_default();
        let v = percent_decode(v, true, false).unwrap_or_default();
        o.insert(k, Value::String(v));
    }
    Value::Object(o)
}

fn no_route() -> ApiError {
    ApiError { status: 404, message: "No such route.".into() }
}

/// Xử lý một request JSON. `target` = đường dẫn kèm query string. Lỗi "ném" của bản gốc → 400.
pub(crate) async fn handle(ctx: &Arc<Ctx>, method: &str, target: &str, body: Option<Value>) -> R<Value> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = path.split('#').next().unwrap_or(path);
    if !known(method, path) {
        return Err(no_route());
    }
    let route = route_of(path).unwrap_or("");
    let qp = parse_query(query);
    let c: &Ctx = ctx;
    if method == "GET" {
        return match route {
            "repos" => Ok(crate::repos::git_list(c, qp.get("refresh").is_some()).await),
            "detail" => crate::repos::git_detail(c, &json!({ "repo": qp.get("repo").cloned().unwrap_or(Value::Null), "wt": bstr(&qp, "wt") })).await,
            "history" => Ok(Value::Array(c.history.lock().unwrap().clone())),
            "progress" => {
                let repos = crate::repos::git_repos(c, false).await;
                let r = crate::repos::find_repo(&repos, qp.get("repo"));
                let running = r.and_then(|r| c.running.lock().unwrap().get(&r.real).cloned()).filter(|v| truthy(Some(v)));
                Ok(json!({ "running": running }))
            }
            "graph" => crate::read::git_graph(c, &qp).await,
            "commit" => crate::read::git_commit_info(c, &qp).await,
            "diff" => {
                let mut b = qp.clone();
                b["staged"] = json!(bstr(&qp, "staged") == "1");
                crate::read::git_diff(c, &b).await
            }
            "files" => crate::read::git_files(c, &qp).await,
            "file" => crate::read::git_file(c, &qp).await,
            "file-log" => crate::read::git_file_log(c, &qp).await,
            "groups" => Ok(crate::groups::groups_view(c)),
            "overview" => Ok(crate::repos::git_overview(c).await),
            "accounts" => Ok(crate::accounts::accounts_view(c).await),
            "clone" => crate::clone::clone_job(c, bstr(&qp, "job")),
            "settings" => crate::settings::settings_get(c, &qp).await,
            "changes" => crate::marks::changes(c, &qp).await,
            "review" => crate::review::review_get(c, &qp).await,
            "review/list" => crate::review::review_list(c, &qp).await,
            "mergeable" => crate::review::mergeable(c, &qp).await,
            "locate" => crate::repos::git_locate(c, &qp).await,
            "version" => {
                // Trang Review hỏi trước: git cũ hơn 2.40 thì không có "merge thử".
                let ok = crate::exec::git_at_least(c, 2, 40).await;
                let v = c.git_ver.get().copied().unwrap_or((0, 0));
                Ok(json!({ "git": format!("{}.{}", v.0, v.1), "mergeTree": ok }))
            }
            _ => Err(no_route()),
        };
    }
    let mut body = body.unwrap_or_else(|| json!({}));
    // `POST /api/git/review?repo=&wt=`: đích nằm ở query như GET; body có sẵn thì body thắng.
    if route == "review" {
        if !body.is_object() {
            body = json!({});
        }
        for k in ["repo", "wt"] {
            if body.get(k).is_none() {
                if let Some(v) = qp.get(k) {
                    body[k] = v.clone();
                }
            }
        }
    }
    match route {
        "run" => crate::run::git_run(c, &body).await,
        "save" => crate::read::git_save(c, &body).await,
        "identity" => crate::run::git_set_identity(c, &body).await,
        "suggest-message" => crate::suggest::git_suggest_message(c, &body).await,
        "pick-repo" => crate::suggest::git_pick_repo(c, &body).await,
        "extra" => crate::run::git_add_extra(c, &body).await,
        "abs-info" => crate::read::git_abs_info(c, &body).await,
        "abs-file" => crate::read::git_abs_file(c, &body).await,
        "groups/scan" => crate::groups::git_group_scan(c, &body).await,
        "groups" => crate::groups::git_group_op(c, &body).await,
        "accounts" => crate::accounts::git_account_op(c, &body).await,
        "clone" => crate::clone::git_clone(ctx, &body).await,
        "pick" => {
            let prompt = if truthy(body.get("repo")) { "Choose a git repository" } else { "Choose a folder that contains git repositories" };
            crate::pick::pick_folder(c, prompt).await
        }
        "settings" => crate::settings::settings_post(c, &body).await,
        "checkpoint" => crate::checkpoint::checkpoint_post(c, &body).await,
        "review" => crate::review::review_post(c, &body).await,
        "review/summary" => crate::review::review_summary(c, &body).await,
        "review-advise" => crate::advise::review_advise(c, &body).await,
        _ => Err(no_route()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query() {
        let q = parse_query("repo=a%20b&wt=.worktrees%2Fx&a=1&a=2&flag&p=a+b%zz");
        assert_eq!(q, json!({ "repo": "a b", "wt": ".worktrees/x", "a": "2", "flag": "", "p": "a b%zz" }));
        assert_eq!(percent_decode("%E0%A4%A", false, true), None);
        assert_eq!(percent_decode("a%2Fb", false, true).as_deref(), Some("a/b"));
    }

    #[test]
    fn routes() {
        assert!(known("GET", "/api/git/repos") && known("POST", "/api/git/run") && known("POST", "/api/git/review/summary"));
        assert!(!known("POST", "/api/git/repos") && !known("GET", "/api/git/run") && !known("DELETE", "/api/git/repos") && !known("GET", "/api/other"));
        assert_eq!(body_limit("/api/git/save"), FILE_MAX * 3);
        assert_eq!(body_limit("/api/git/run"), 200_000);
    }
}
