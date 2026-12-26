//! Clone.
//! Runs in the background: POST starts it, GET ?job= reports progress. The clone joins the
//! project group whose folder holds it, otherwise the list of other repositories.

use crate::accounts::is_js_space;
use crate::conf::{kind_of, norm_path};
use crate::ctx::Ctx;
use crate::exec::base_env;
use crate::groups::base36;
use crate::net::{attempts, denied, fell_back};
use crate::plan::cmd_text;
use crate::util::{bail, bstr, hide_cred, join, js_string, now_ms, re, truthy, utf16_len, R, SEP};
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;

/// `/^((https?|ssh|git):\/\/[^\s/]+\/\S+|[\w.-]+@[\w.-]+:(?!\/\/)\S+)$/`
fn is_clone_url(url: &str) -> bool {
    if url.is_empty() || url.chars().any(is_js_space) {
        return false;
    }
    for scheme in ["https://", "http://", "ssh://", "git://"] {
        if let Some(rest) = url.strip_prefix(scheme) {
            // [^\s/]+ rồi `/` rồi \S+
            if let Some(i) = rest.find('/') {
                if i > 0 && i + 1 < rest.len() {
                    return true;
                }
            }
        }
    }
    match re!(r"^[A-Za-z0-9_.-]+@[A-Za-z0-9_.-]+:(.+)$").captures(url) {
        Some(m) => !m[1].starts_with("//"),
        None => false,
    }
}

/// `encodeURIComponent`
pub(crate) fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// https://host/a/b.git signed in as `user` → https://user@host/a/b.git, so the credential
// helper picks that account's token when several accounts share a host.
fn with_user(url: &str, a: &Value) -> String {
    if let Some(m) = re!(r"^https://([^/@]+)(/.*)$").captures(url) {
        if m[1].to_lowercase() == bstr(a, "host") {
            return format!("https://{}@{}{}", encode_uri_component(bstr(a, "username")), &m[1], &m[2]);
        }
    }
    url.to_string()
}

fn repo_name_of(url: &str) -> String {
    let cut = url.find(['?', '#']).map(|i| &url[..i]).unwrap_or(url);
    let last = cut.trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or("");
    let n = last.len();
    if n >= 4 && last.is_char_boundary(n - 4) && last[n - 4..].eq_ignore_ascii_case(".git") { last[..n - 4].to_string() } else { last.to_string() }
}

/// `/^(?![.-])[^/\\:\0]{1,120}$/`
fn is_folder_name(name: &str) -> bool {
    (1..=120).contains(&utf16_len(name)) && !name.starts_with(['.', '-']) && !name.contains(['/', '\\', ':', '\0'])
}

fn set_job(ctx: &Ctx, id: &str, f: impl FnOnce(&mut Value)) {
    if let Some(j) = ctx.clone_jobs.lock().unwrap().iter_mut().find(|j| bstr(j, "id") == id) {
        f(j);
    }
}

pub(crate) fn clone_job(ctx: &Ctx, id: &str) -> R<Value> {
    match ctx.clone_jobs.lock().unwrap().iter().find(|j| bstr(j, "id") == id) {
        Some(j) => Ok(j.clone()),
        None => bail!("No such clone."),
    }
}

/// Một lần `git clone`; stderr nối vào `log`. Trả (thành công, lỗi không chạy được git).
async fn clone_once(ctx: &Ctx, id: &str, pre: &[String], args: &[String], parent: &str, log: &mut String) -> (bool, Option<String>) {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["-c", "core.quotepath=false"]).args(pre).args(args).current_dir(parent);
    base_env(ctx, &mut cmd);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (false, Some(e.to_string())),
    };
    let mut se = child.stderr.take();
    let run = async {
        let mut buf = vec![0u8; 8192];
        if let Some(se) = se.as_mut() {
            loop {
                match se.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        log.push_str(&String::from_utf8_lossy(&buf[..n]));
                        // log.slice(-8000)
                        let over = log.chars().count().saturating_sub(8000);
                        if over > 0 {
                            let at = log.char_indices().nth(over).map(|(i, _)| i).unwrap_or(0);
                            log.drain(..at);
                        }
                        if let Some(last) = log.split(['\r', '\n']).rfind(|l| !l.is_empty()) {
                            let p = hide_cred(last);
                            set_job(ctx, id, |j| j["progress"] = json!(p));
                        }
                    }
                }
            }
        }
        child.wait().await.map(|s| s.success()).unwrap_or(false)
    };
    match tokio::time::timeout(Duration::from_secs(60 * 60), run).await {
        Ok(ok) => (ok, None),
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            (false, None)
        }
    }
}

pub(crate) async fn git_clone(ctx: &Arc<Ctx>, b: &Value) -> R<Value> {
    let mut url = js_string(b.get("url")).trim().to_string();
    if !is_clone_url(&url) {
        bail!("Enter a repository URL — https://…, ssh://… or git@host:owner/repo.git.");
    }
    if truthy(b.get("account")) {
        let id = b.get("account").and_then(Value::as_str).unwrap_or("");
        let a = ctx.conf.lock().unwrap().accounts.iter().find(|x| bstr(x, "id") == id).cloned();
        let Some(a) = a else { bail!("That account is no longer signed in.") };
        url = with_user(&url, &a);
    }
    let parent = norm_path(ctx, b.get("parent"))?;
    if kind_of(&parent) != "dir" {
        bail!("Folder not found: {parent}");
    }
    let mut name = js_string(b.get("name")).trim().to_string();
    if name.is_empty() {
        name = repo_name_of(&url);
    }
    if !is_folder_name(&name) {
        bail!("Enter a folder name — no slashes, not starting with . or -.");
    }
    let dir = join(&parent, &name);
    let k = kind_of(&dir);
    if k != "missing" && (k != "dir" || std::fs::read_dir(&dir).map(|mut d| d.next().is_some()).unwrap_or(true)) {
        bail!("{dir} already exists and is not empty.");
    }
    let args: Vec<String> = ["clone", "--progress", "--", url.as_str(), dir.as_str()].iter().map(|s| s.to_string()).collect();
    let job = json!({ "id": format!("k{}", base36(now_ms())), "dir": dir, "cmd": hide_cred(&cmd_text(&args)), "done": false, "ok": false, "progress": "Starting…", "error": "" });
    {
        let mut jobs = ctx.clone_jobs.lock().unwrap();
        if jobs.iter().any(|j| j["done"] != json!(true) && bstr(j, "dir") == dir) {
            bail!("Already cloning into {dir}.");
        }
        jobs.push(job.clone());
    }
    ctx.conf.lock().unwrap().clone_dir = Some(parent.clone());
    crate::conf::save(ctx);

    let id = bstr(&job, "id").to_string();
    let cmd_shown = bstr(&job, "cmd").to_string();
    let ctx2 = ctx.clone();
    tokio::spawn(async move {
        let ctx = ctx2;
        // Clone URL SSH bằng tài khoản đã đăng nhập (xem net.rs). URL HTTPS thì theo lựa chọn ở hộp Clone.
        let accounts = if url.starts_with("https://") { vec![] } else { ctx.conf.lock().unwrap().accounts.clone() };
        let tries = attempts(std::slice::from_ref(&url), &accounts);
        let mut log = String::new();
        let (mut ok, mut why) = (false, None);
        for (i, at) in tries.iter().enumerate() {
            let from = log.len();
            (ok, why) = clone_once(&ctx, &id, &at.pre, &args, &parent, &mut log).await;
            // `log` có thể đã bị cắt đầu — khi đó phần của lần này là cả chuỗi còn lại.
            if ok || i + 1 == tries.len() || !denied(log.get(from..).unwrap_or(&log)) {
                break;
            }
            log.push_str(&format!("\n{}", fell_back(&at.who)));
        }
        let mut error = String::new();
        if ok {
            {
                let mut c = ctx.conf.lock().unwrap();
                let c = &mut *c;
                match c.groups.iter_mut().find(|x| dir.starts_with(&format!("{}{}", x.path, SEP))) {
                    Some(g) => {
                        if !g.repos.contains(&dir) {
                            g.repos.push(dir.clone());
                        }
                        g.dropped.retain(|d| *d != dir);
                    }
                    None => {
                        if !c.extra.contains(&dir) {
                            c.extra.push(dir.clone());
                        }
                    }
                }
            }
            crate::conf::save(&ctx);
            ctx.drop_repos().await;
        } else {
            let noise = re!(r"^(Cloning into|remote: (Counting|Compressing|Enumerating|Total)|Receiving|Resolving)");
            let text = why.unwrap_or_else(|| log.split(['\r', '\n']).filter(|l| !l.is_empty() && !noise.is_match(l)).collect::<Vec<_>>().join("\n").trim().to_string());
            let mut err = hide_cred(&text);
            if err.is_empty() {
                err = "git clone failed.".into();
            }
            if err.contains("Host key verification failed") {
                let host = re!(r"@([A-Za-z0-9_.-]+)").captures(&url).map(|m| m[1].to_string()).unwrap_or_else(|| "host".into());
                err.push_str(&format!("\nConnect once from a terminal (ssh -T {host}) to trust the host, then try again."));
            } else if re!(r"(?i)terminal prompts disabled|Authentication failed|could not read Username").is_match(&err) {
                err.push_str("\nSign in to this host under Settings → Accounts, or use an SSH URL.");
            }
            error = err;
        }
        ctx.push_history(json!({
            "t": now_ms(), "repo": name, "wt": "", "title": "Clone", "ok": ok,
            "steps": [{ "cmd": cmd_shown, "code": if ok { 0 } else { 1 }, "out": if ok { "" } else { error.as_str() } }],
        }));
        set_job(&ctx, &id, |j| {
            if !ok {
                j["error"] = json!(error);
            }
            j["ok"] = json!(ok);
            j["done"] = json!(true);
            if ok {
                j["progress"] = json!("Done");
            }
        });
        tokio::time::sleep(Duration::from_secs(10 * 60)).await;
        ctx.clone_jobs.lock().unwrap().retain(|j| bstr(j, "id") != id);
    });
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        for u in ["https://github.com/a/b.git", "http://h/x", "ssh://git@h:22/a/b", "git://h/a", "git@github.com:a/b.git"] {
            assert!(is_clone_url(u), "{u}");
        }
        for u in ["", "https://h", "https://h/", "https:///x", "file:///x", "/local/path", "git@h://x", "a b@h:x", "-u@h:x y", "ext::sh -c x"] {
            assert!(!is_clone_url(u), "{u:?}");
        }
        assert_eq!(repo_name_of("https://h/a/b.git?x#y"), "b");
        assert_eq!(repo_name_of("git@h:a/Repo.GIT/"), "Repo");
        assert_eq!(repo_name_of("git@h:repo"), "repo");
        let a = json!({ "host": "github.com", "username": "me@x" });
        assert_eq!(with_user("https://GitHub.com/a/b.git", &a), "https://me%40x@GitHub.com/a/b.git");
        assert_eq!(with_user("https://other.com/a/b.git", &a), "https://other.com/a/b.git");
        assert!(is_folder_name("repo"));
        for n in ["", ".x", "-x", "a/b", "a:b", "a\\b"] {
            assert!(!is_folder_name(n), "{n:?}");
        }
    }
}
