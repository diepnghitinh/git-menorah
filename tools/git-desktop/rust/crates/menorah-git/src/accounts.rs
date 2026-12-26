//! Git cloud accounts.
//! Like Sourcetree's Accounts: sign in to GitHub, GitLab or Bitbucket with a personal access
//! token. The token is handed to git's own credential helper (`git credential approve`), so
//! fetch/push here, in the Terminal tray and in agents' terminals all use it. git.json only keeps
//! who is signed in where. The provider API is called to check the token and to list
//! repositories for the Clone dialog; the token is read back from the helper each time.

use crate::ctx::Ctx;
use crate::exec::{git, git_raw, Extra, T_DEFAULT};
use crate::groups::base36;
use crate::util::{bad, bail, bstr, js_slice, js_string, now_ms, re, utf16_len, R};
use serde_json::{json, Value};
use std::time::Duration;

const REPO_PAGES: usize = 3;

fn service_label(s: &str) -> Option<&'static str> {
    Some(match s {
        "github" => "GitHub",
        "gitlab" => "GitLab",
        "bitbucket" => "Bitbucket",
        "other" => "Other host",
        _ => return None,
    })
}

fn service_host(s: &str) -> &'static str {
    match s {
        "github" => "github.com",
        "gitlab" => "gitlab.com",
        "bitbucket" => "bitbucket.org",
        _ => "",
    }
}

fn service_api(service: &str, host: &str) -> String {
    match service {
        "github" if host == "github.com" => "https://api.github.com".into(),
        "github" => format!("https://{host}/api/v3"),
        "gitlab" => format!("https://{host}/api/v4"),
        _ => "https://api.bitbucket.org/2.0".into(),
    }
}

/// `\s` của JS.
pub(crate) fn is_js_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `HOST_RE`: nhãn DNS nối bằng dấu chấm, tuỳ chọn `:port`; phần host dài tối đa 253.
pub(crate) fn is_host(h: &str) -> bool {
    let host_len = h.find(':').unwrap_or(h.len());
    (1..=253).contains(&host_len)
        && re!(r"^[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?)*(:[0-9]{1,5})?$").is_match(h)
        && !h.ends_with('\n')
}

/// `USER_RE = /^[^\s:/\\@\0]{1,100}$/`
pub(crate) fn is_user(u: &str) -> bool {
    (1..=100).contains(&utf16_len(u)) && !u.chars().any(|c| is_js_space(c) || matches!(c, ':' | '/' | '\\' | '@' | '\0'))
}

/// `EMAIL_RE = /^[^\s@\0]+@[^\s@\0]+$/`
fn is_email(e: &str) -> bool {
    let mut parts = e.split('@');
    let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) else { return false };
    !a.is_empty() && !b.is_empty() && !e.chars().any(|c| is_js_space(c) || c == '\0')
}

/// Tài khoản đọc từ git.json: dịch vụ đã biết, host và username hợp lệ.
pub(crate) fn valid_account(a: &Value) -> bool {
    a.is_object()
        && a.get("service").and_then(Value::as_str).and_then(service_label).is_some()
        && a.get("host").and_then(Value::as_str).map(is_host).unwrap_or(false)
        && a.get("username").and_then(Value::as_str).map(is_user).unwrap_or(false)
}

struct CredOut {
    ok: bool,
    out: String,
    err: String,
}

// The credential protocol is key=value lines: refuse anything that could add a line.
async fn git_cred(ctx: &Ctx, op: &str, fields: &[(&str, &str)]) -> CredOut {
    if fields.iter().any(|(_, v)| v.contains(['\n', '\r', '\0'])) {
        return CredOut { ok: false, out: String::new(), err: "invalid credential field".into() };
    }
    let input = fields.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n") + "\n\n";
    let x = Extra {
        bare: true,
        pre: &["-c", "credential.interactive=never"],
        env: &[("GIT_ASKPASS", ""), ("SSH_ASKPASS", ""), ("GCM_INTERACTIVE", "never")],
        stdin: Some(input.into_bytes()),
    };
    let r = git_raw(ctx, &ctx.home, &["credential", op], 20000, None, x).await;
    CredOut { ok: r.ok, out: String::from_utf8_lossy(&r.out).into_owned(), err: r.err.trim().to_string() }
}

async fn token_of(ctx: &Ctx, a: &Value) -> R<String> {
    let (host, user) = (bstr(a, "host"), bstr(a, "username"));
    let r = git_cred(ctx, "fill", &[("protocol", "https"), ("host", host), ("username", user)]).await;
    let pw = if r.ok { r.out.lines().find_map(|l| l.strip_prefix("password=")).unwrap_or("") } else { "" };
    if pw.is_empty() {
        bail!("The token for {user} on {host} is no longer in git's credential helper — remove the account and add it again.");
    }
    Ok(pw.to_string())
}

/// Last credential.helper git would use (an empty value resets the list), or None.
async fn cred_helper(ctx: &Ctx) -> Option<String> {
    let r = git(ctx, &ctx.home, &["config", "--get-all", "credential.helper"], T_DEFAULT).await;
    let out = r.out.strip_suffix('\n').unwrap_or(&r.out);
    let list: Vec<&str> = out.split('\n').collect();
    let from = list.iter().rposition(|l| l.is_empty()).map(|i| i + 1).unwrap_or(0);
    list[from..].last().filter(|s| !s.is_empty()).map(|s| s.to_string())
}

fn suggest_helper() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("osxkeychain")
    } else if cfg!(windows) {
        Some("manager")
    } else {
        None
    }
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

async fn cloud_api(ctx: &Ctx, a: &Value, token: &str, path: &str) -> R<Value> {
    let (service, host) = (bstr(a, "service"), bstr(a, "host"));
    // No redirects: a custom header such as PRIVATE-TOKEN would follow them to another host.
    let client = ctx.http.get_or_init(|| {
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_millis(15000)).build().unwrap_or_default()
    });
    let mut req = client.get(service_api(service, host) + path).header("accept", "application/json").header("user-agent", "GitMenorah");
    req = match service {
        "github" => req.header("authorization", format!("Bearer {token}")),
        "gitlab" => req.header("private-token", token),
        _ => req.header("authorization", format!("Basic {}", base64(format!("{}:{token}", bstr(a, "email")).as_bytes()))),
    };
    let res = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            // e.cause?.message || e.message
            let mut src: &dyn std::error::Error = &e;
            while let Some(s) = src.source() {
                src = s;
            }
            bail!("Could not reach {host}: {src}");
        }
    };
    let st = res.status().as_u16();
    if (300..400).contains(&st) {
        bail!("Could not reach {host}: unexpected redirect");
    }
    if st == 401 || st == 403 {
        bail!("{host} rejected the token (HTTP {st}). Check that it is valid and has the scopes listed.");
    }
    if !res.status().is_success() {
        bail!("{host} answered HTTP {st}.");
    }
    let body = res.bytes().await.map_err(|e| bad(format!("Could not reach {host}: {e}")))?;
    serde_json::from_slice(&body).map_err(|e| bad(e.to_string()))
}

fn account_view(a: &Value) -> Value {
    let mut v = a.clone();
    v["label"] = json!(service_label(bstr(a, "service")).unwrap_or(""));
    v
}

pub(crate) async fn accounts_view(ctx: &Ctx) -> Value {
    let helper = cred_helper(ctx).await;
    let c = ctx.conf.lock().unwrap();
    json!({ "accounts": c.accounts.iter().map(account_view).collect::<Vec<_>>(), "helper": helper, "suggestHelper": suggest_helper(), "cloneDir": c.clone_dir })
}

/// `String(a || b || '')` cho giá trị JSON.
fn first_truthy(vals: &[Option<&Value>]) -> String {
    vals.iter().find(|v| crate::util::truthy(**v)).map(|v| js_string(*v)).unwrap_or_default()
}

async fn account_add(ctx: &Ctx, b: &Value) -> R<Value> {
    let Some(service) = b.get("service").and_then(Value::as_str).filter(|s| service_label(s).is_some()) else {
        bail!("Pick GitHub, GitLab, Bitbucket or another host.")
    };
    let host = if service == "bitbucket" {
        "bitbucket.org".to_string()
    } else {
        let raw = first_truthy(&[b.get("host")]);
        let raw = if raw.is_empty() { service_host(service).to_string() } else { raw };
        let h = raw.trim().to_lowercase();
        let h = h.strip_prefix("https://").or_else(|| h.strip_prefix("http://")).unwrap_or(&h);
        h.trim_end_matches('/').to_string()
    };
    if !is_host(&host) {
        bail!("Enter a host name, e.g. github.com or gitlab.example.com.");
    }
    let token = js_string(b.get("token")).trim().to_string();
    if token.is_empty() {
        bail!("Paste a personal access token.");
    }
    if token.chars().any(|c| is_js_space(c) || c.is_whitespace() || c.is_control()) {
        bail!("The token has spaces or line breaks in it — copy it again.");
    }
    let now = now_ms();
    let mut id = format!("a{}", base36(now));
    let (mut email, mut name) = (String::new(), String::new());
    let username;
    let protocol = if b.get("protocol").and_then(Value::as_str) == Some("ssh") { "ssh" } else { "https" };
    if service == "bitbucket" {
        email = js_string(b.get("email")).trim().to_string();
        if !is_email(&email) {
            bail!("Enter the email of your Atlassian account — Bitbucket checks API tokens against it.");
        }
    }
    if service == "other" {
        username = js_string(b.get("username")).trim().to_string();
        if !is_user(&username) {
            bail!("Enter the username for this host.");
        }
    } else {
        let probe = json!({ "service": service, "host": host, "email": email });
        let u = cloud_api(ctx, &probe, &token, "/user").await?;
        username = first_truthy(&[u.get("login"), u.get("username")]);
        name = js_slice(&first_truthy(&[u.get("name"), u.get("display_name")]), 100).to_string();
        if !is_user(&username) {
            bail!("{host} did not return a usable username.");
        }
    }
    let Some(helper) = cred_helper(ctx).await else {
        bail!("Git has no credential helper, so it cannot remember the token. Turn one on first.")
    };
    let r = git_cred(ctx, "approve", &[("protocol", "https"), ("host", &host), ("username", &username), ("password", &token)]).await;
    if !r.ok {
        bail!("git credential approve failed: {}", if r.err.is_empty() { "no output" } else { &r.err });
    }
    let probe = json!({ "host": host, "username": username });
    if token_of(ctx, &probe).await.ok().as_deref() != Some(token.as_str()) {
        bail!("The credential helper \"{helper}\" did not keep the token, so git could not use it.");
    }
    // Signing in again as the same user replaces the token but keeps the account's id.
    let a = {
        let mut c = ctx.conf.lock().unwrap();
        let old = c.accounts.iter().position(|x| bstr(x, "host") == host && bstr(x, "username") == username);
        if let Some(i) = old {
            id = bstr(&c.accounts[i], "id").to_string();
            c.accounts.remove(i);
        }
        let a = json!({ "id": id, "service": service, "host": host, "username": username, "email": email, "name": name, "protocol": protocol, "addedAt": now });
        c.accounts.push(a.clone());
        a
    };
    crate::conf::save(ctx);
    let mut out = accounts_view(ctx).await;
    out["added"] = account_view(&a);
    Ok(out)
}

fn to_repo(name: Option<&Value>, https: Option<&Value>, ssh: Option<&Value>, private: bool, desc: Option<&Value>, at: Option<&Value>) -> Value {
    // Date.parse(at) || 0
    let updated = at
        .and_then(Value::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or(0);
    let or_null = |v: Option<&Value>| v.cloned().unwrap_or(Value::Null);
    json!({
        "name": or_null(name), "https": or_null(https), "ssh": or_null(ssh), "private": private,
        "description": js_slice(&js_string(desc), 200), "updatedAt": updated,
    })
}

async fn account_repos(ctx: &Ctx, a: &Value) -> R<Value> {
    let token = token_of(ctx, a).await?;
    let service = bstr(a, "service");
    let mut out: Vec<Value> = Vec::new();
    let not_list = || bad(format!("{} did not return a list of repositories.", bstr(a, "host")));
    for page in 1..=REPO_PAGES {
        let got: Vec<Value> = if service == "github" {
            let j = cloud_api(ctx, a, &token, &format!("/user/repos?per_page=100&sort=pushed&page={page}")).await?;
            j.as_array()
                .ok_or_else(not_list)?
                .iter()
                .map(|x| to_repo(x.get("full_name"), x.get("clone_url"), x.get("ssh_url"), crate::util::truthy(x.get("private")), x.get("description"), x.get("pushed_at")))
                .collect()
        } else if service == "gitlab" {
            let j = cloud_api(ctx, a, &token, &format!("/projects?membership=true&simple=true&order_by=last_activity_at&per_page=100&page={page}")).await?;
            j.as_array()
                .ok_or_else(not_list)?
                .iter()
                .map(|x| {
                    let private = x.get("visibility").and_then(Value::as_str) != Some("public");
                    to_repo(x.get("path_with_namespace"), x.get("http_url_to_repo"), x.get("ssh_url_to_repo"), private, x.get("description"), x.get("last_activity_at"))
                })
                .collect()
        } else {
            let j = cloud_api(ctx, a, &token, &format!("/repositories?role=member&sort=-updated_on&pagelen=100&page={page}")).await?;
            let link = |x: &Value, k: &str| -> Value {
                let href = x
                    .get("links")
                    .and_then(|l| l.get("clone"))
                    .and_then(Value::as_array)
                    .and_then(|c| c.iter().find(|c| c.get("name").and_then(Value::as_str) == Some(k)))
                    .and_then(|c| c.get("href"))
                    .filter(|h| crate::util::truthy(Some(h)))
                    .cloned();
                href.unwrap_or_else(|| json!(""))
            };
            j.get("values")
                .and_then(Value::as_array)
                .map(|v| {
                    v.iter()
                        .map(|x| to_repo(x.get("full_name"), Some(&link(x, "https")), Some(&link(x, "ssh")), crate::util::truthy(x.get("is_private")), x.get("description"), x.get("updated_on")))
                        .collect()
                })
                .unwrap_or_default()
        };
        let n = got.len();
        out.extend(got);
        if n < 100 {
            break;
        }
    }
    Ok(json!({ "repos": out }))
}

pub(crate) async fn git_account_op(ctx: &Ctx, b: &Value) -> R<Value> {
    let op = bstr(b, "op");
    if op == "add" {
        return account_add(ctx, b).await;
    }
    if op == "use-helper" {
        let Some(h) = suggest_helper() else { bail!("Set credential.helper yourself — see git help credential.") };
        if cred_helper(ctx).await.is_none() {
            let r = git(ctx, &ctx.home, &["config", "--global", "credential.helper", h], T_DEFAULT).await;
            if !r.ok {
                let e = r.err.trim();
                bail!("{}", if e.is_empty() { "git config failed." } else { e });
            }
        }
        return Ok(accounts_view(ctx).await);
    }
    let id = b.get("id").and_then(Value::as_str);
    let a = {
        let c = ctx.conf.lock().unwrap();
        id.and_then(|id| c.accounts.iter().find(|x| bstr(x, "id") == id).cloned())
    };
    let Some(a) = a else { bail!("No such account.") };
    if op == "repos" {
        if bstr(&a, "service") == "other" {
            bail!("GitMenorah cannot list repositories on {} — paste the URL.", bstr(&a, "host"));
        }
        return account_repos(ctx, &a).await;
    }
    if op == "remove" {
        git_cred(ctx, "reject", &[("protocol", "https"), ("host", bstr(&a, "host")), ("username", bstr(&a, "username"))]).await;
        ctx.conf.lock().unwrap().accounts.retain(|x| bstr(x, "id") != bstr(&a, "id"));
        crate::conf::save(ctx);
        return Ok(accounts_view(ctx).await);
    }
    bail!("Unknown account action.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_users() {
        for h in ["github.com", "gitlab.example.com:8443", "a", "A-b.C"] {
            assert!(is_host(h), "{h}");
        }
        for h in ["", "-a.com", "a..b", "a.com/", "a.com:", "a.com:123456", "a b", "a.com\n", "ſ.com"] {
            assert!(!is_host(h), "{h:?}");
        }
        assert!(!is_host(&"a".repeat(254)));
        assert!(is_user("octo-cat"));
        for u in ["", "a b", "a:b", "a/b", "a@b", "a\\b", "a\n"] {
            assert!(!is_user(u), "{u:?}");
        }
        assert!(is_email("a@b.c"));
        assert!(!is_email("a@b@c"));
        assert!(!is_email("@b"));
        assert_eq!(base64(b"user:tok"), "dXNlcjp0b2s=");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
    }
}
