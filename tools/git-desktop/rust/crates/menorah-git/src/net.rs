//! Lệnh git có nối mạng (fetch, pull, push, clone) dùng tài khoản ở Settings → Accounts.
//!
//! Token nằm trong credential helper, mà git chỉ hỏi helper khi đi HTTPS: remote dạng
//! `git@host:owner/repo.git` bỏ qua tài khoản và lấy khoá SSH mặc định của máy. Ở đây, remote nằm
//! trên host đã đăng nhập được đổi sang `https://<user>@host/…` bằng `-c url.<…>.insteadOf` —
//! chỉ cho đúng lần chạy đó, `.git/config` không bị sửa.
//!
//! Tài khoản không vào được repo (token thiếu quyền, đã hết hạn…) thì thử tài khoản kế tiếp trên
//! cùng host, cuối cùng chạy lại y như git tự làm (khoá SSH của máy).

use crate::clone::encode_uri_component;
use crate::ctx::Ctx;
use crate::exec::{git_raw, Extra, OnErr, RawOut, T_DEFAULT};
use crate::util::{bstr, re};
use serde_json::{json, Value};

pub(crate) const NET_CMDS: [&str; 4] = ["fetch", "pull", "push", "ls-remote"];

/// Một lần chạy: tham số `-c` chèn trước lệnh con, và tên các tài khoản được dùng.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Attempt {
    pub pre: Vec<String>,
    pub who: Vec<String>,
}

struct Remote {
    host: String,
    path: String,
    ssh: bool,
}

/// Chỉ nhận remote chưa nói rõ đăng nhập bằng ai: SSH với user `git`, hoặc HTTPS không có `user@`.
/// Alias trong ~/.ssh/config có tên host khác nên không khớp tài khoản nào — khoá riêng vẫn được dùng.
fn parse(url: &str) -> Option<Remote> {
    // `-c key=value` cắt ở dấu `=` đầu tiên, mà URL nằm trong key.
    if url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '=' | '?' | '#')) {
        return None;
    }
    let (host, path, ssh) = if let Some(m) = re!(r"^ssh://git@([A-Za-z0-9.-]+)(?::[0-9]+)?/(.+)$").captures(url) {
        (m[1].to_string(), m[2].to_string(), true)
    } else if let Some(m) = re!(r"^https://([A-Za-z0-9.-]+(?::[0-9]+)?)/(.+)$").captures(url) {
        (m[1].to_string(), m[2].to_string(), false)
    } else if let Some(m) = re!(r"^git@([A-Za-z0-9.-]+):(.+)$").captures(url) {
        (m[1].to_string(), m[2].to_string(), true)
    } else {
        return None;
    };
    let path = path.trim_start_matches('/').to_string();
    (!path.is_empty() && !path.starts_with('~')).then(|| Remote { host: host.to_lowercase(), path, ssh })
}

/// Tài khoản dùng được cho remote: trùng tên với owner của repo đứng trước, còn lại theo thứ tự đăng nhập.
fn candidates<'a>(r: &Remote, accounts: &'a [Value]) -> Vec<&'a Value> {
    let owner = r.path.split('/').next().unwrap_or("");
    let mut v: Vec<&Value> = accounts
        .iter()
        .filter(|a| {
            let h = bstr(a, "host").to_lowercase();
            // Cổng trong host của tài khoản là cổng HTTPS — SSH đi cổng khác, chỉ so tên.
            r.host == if r.ssh { h.split(':').next().unwrap_or("").to_string() } else { h.clone() }
        })
        .collect();
    v.sort_by_key(|a| !bstr(a, "username").eq_ignore_ascii_case(owner));
    v
}

/// Các lần chạy theo thứ tự. Lần cuối luôn là git mặc định, không thêm gì.
pub(crate) fn attempts(urls: &[String], accounts: &[Value]) -> Vec<Attempt> {
    let list: Vec<(&String, Remote, Vec<&Value>)> = urls
        .iter()
        .filter_map(|u| parse(u).map(|r| (u, r)))
        .map(|(u, r)| {
            let c = candidates(&r, accounts);
            (u, r, c)
        })
        .collect();
    let rounds = list.iter().map(|(_, _, c)| c.len()).max().unwrap_or(0);
    let mut out = Vec::new();
    for i in 0..rounds {
        let mut at = Attempt::default();
        for (url, r, c) in &list {
            // Remote này hết tài khoản để thử nhưng remote khác thì chưa: giữ tài khoản hợp nhất của nó.
            let Some(a) = c.get(i).or(c.first()) else { continue };
            let user = bstr(a, "username");
            let to = format!("https://{}@{}/{}", encode_uri_component(user), bstr(a, "host"), r.path);
            // pushInsteadOf: thắng cả quy tắc `pushInsteadOf = https://host/` hay gặp ở ~/.gitconfig.
            for k in ["insteadOf", "pushInsteadOf"] {
                at.pre.extend(["-c".to_string(), format!("url.{to}.{k}={url}")]);
            }
            let who = format!("{user} on {}", bstr(a, "host"));
            if !at.who.contains(&who) {
                at.who.push(who);
            }
        }
        out.push(at);
    }
    out.push(Attempt::default());
    out
}

/// Remote từ chối vì đăng nhập / quyền: chưa có gì được tải hay đẩy, chạy lại bằng cách khác được.
pub(crate) fn denied(err: &str) -> bool {
    re!(r"(?i)authentication failed|could not read (username|password)|terminal prompts disabled|http basic: access denied|permission to \S+ denied|returned error: 40[134]\b|repository \S* ?not found|project you were looking for could not be found|refusing to allow a personal access token").is_match(err)
}

pub(crate) fn fell_back(who: &[String]) -> String {
    format!("The account {} (Settings → Accounts) has no access — trying the next sign-in.\n", who.join(", "))
}

async fn remote_urls(ctx: &Ctx, cwd: &str) -> Vec<String> {
    let r = git_raw(ctx, cwd, &["config", "-z", "--get-regexp", r"^remote\..*\.(push)?url$"], T_DEFAULT, None, Extra::default()).await;
    let mut urls: Vec<String> = Vec::new();
    for e in String::from_utf8_lossy(&r.out).split('\0') {
        if let Some((_, u)) = e.split_once('\n') {
            if !urls.iter().any(|x| x == u) {
                urls.push(u.to_string());
            }
        }
    }
    urls
}

/// Chạy một lệnh trong `NET_CMDS`.
pub(crate) async fn git_net<A: AsRef<str>>(ctx: &Ctx, cwd: &str, args: &[A], timeout: u64, on_err: OnErr<'_>) -> RawOut {
    let accounts = ctx.conf.lock().unwrap().accounts.clone();
    let tries = if accounts.is_empty() { vec![Attempt::default()] } else { attempts(&remote_urls(ctx, cwd).await, &accounts) };
    let last = tries.len() - 1;
    let mut before = String::new();
    for (i, at) in tries.iter().enumerate() {
        let pre: Vec<&str> = at.pre.iter().map(String::as_str).collect();
        let mut r = git_raw(ctx, cwd, args, timeout, on_err, Extra { pre: &pre, ..Default::default() }).await;
        if i < last && !r.ok && r.code != json!("timeout") && denied(&r.err) {
            before.push_str(&format!("{}\n{}", r.err.trim_end(), fell_back(&at.who)));
            continue;
        }
        r.err.insert_str(0, &before);
        return r;
    }
    unreachable!("the last attempt always returns")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acc(host: &str, user: &str) -> Value {
        json!({ "host": host, "username": user })
    }

    /// Đích của từng lần thử cho một URL ("" = git mặc định).
    fn to(url: &str, accounts: &[Value]) -> Vec<String> {
        attempts(&[url.to_string()], accounts)
            .iter()
            .map(|a| a.pre.get(1).map(|s| s.trim_start_matches("url.").split(".insteadOf=").next().unwrap().to_string()).unwrap_or_default())
            .collect()
    }

    #[test]
    fn rewrites_remotes_on_the_account_host() {
        let a = [acc("github.com", "me")];
        for u in ["git@github.com:o/r.git", "ssh://git@github.com/o/r.git", "ssh://git@github.com:22/o/r.git", "git@GitHub.com:/o/r.git", "https://github.com/o/r.git"] {
            assert_eq!(to(u, &a), ["https://me@github.com/o/r.git", ""], "{u}");
        }
        // Đã nói rõ đăng nhập bằng ai, host khác hoặc alias SSH: không đụng tới.
        for u in ["https://x-access-token:t@github.com/o/r", "https://you@github.com/o/r", "git@work-hub:o/r.git", "git@github.com.evil.io:o/r", "org-1@github.com:o/r", "/srv/r.git", "no_push", "git@github.com:o/r=x"] {
            assert_eq!(to(u, &a), [""], "{u}");
        }
        assert_eq!(to("ssh://git@git.x.vn:2222/o/r", &[acc("git.x.vn:8443", "me")]), ["https://me@git.x.vn:8443/o/r", ""]);
    }

    #[test]
    fn owner_goes_first_when_accounts_share_a_host() {
        let a = [acc("github.com", "one"), acc("github.com", "Two")];
        assert_eq!(to("git@github.com:two/r", &a), ["https://Two@github.com/two/r", "https://one@github.com/two/r", ""]);
        assert_eq!(to("git@github.com:org/r", &a), ["https://one@github.com/org/r", "https://Two@github.com/org/r", ""]);
    }

    #[test]
    fn only_access_errors_fall_back() {
        for e in [
            "fatal: Authentication failed for 'https://github.com/o/r/'",
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
            "remote: Repository not found.\nfatal: repository 'https://github.com/o/r/' not found",
            "remote: Permission to o/r.git denied to me.\nfatal: unable to access 'https://…': The requested URL returned error: 403",
            "! [remote rejected] HEAD -> x (refusing to allow a Personal Access Token to create or update workflow)",
        ] {
            assert!(denied(e), "{e}");
        }
        for e in ["! [rejected] main -> main (fetch first)", "! [remote rejected] main -> main (protected branch hook declined)", "fatal: unable to access 'https://h/': Could not resolve host: h", "fatal: Not possible to fast-forward, aborting."] {
            assert!(!denied(e), "{e}");
        }
    }
}
