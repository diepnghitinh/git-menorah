// Cổng context (menorah-context) và cổng hook. Chỉ nghe 127.0.0.1, mọi request phải có token của
// lần chạy app. Node chỉ đọc được node nối dây với mình (và ghi chú nối với mình).
//
// Canvas do app lưu; mỗi lần mở / lưu / xoá canvas app gửi sơ đồ sang bằng op "canvas".

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;

use crate::jsutil::{is_js_space, js_trim, nd};
use crate::{logf, panic_text, Inner};

#[derive(Deserialize, Clone, Default, Debug)]
pub(crate) struct CtxNode {
    #[serde(default, deserialize_with = "nd")]
    pub id: String,
    #[serde(default, deserialize_with = "nd")]
    pub kind: String,
    #[serde(default, deserialize_with = "nd")]
    pub agent: String,
    #[serde(default, deserialize_with = "nd")]
    pub title: String,
    #[serde(default, deserialize_with = "nd")]
    pub text: String,
    #[serde(default, deserialize_with = "nd")]
    pub path: String,
    #[serde(default, deserialize_with = "nd")]
    pub cwd: String,
    #[serde(default, rename = "sessionId", deserialize_with = "nd")]
    pub session_id: String,
}

#[derive(Deserialize, Clone, Default, Debug)]
pub(crate) struct CtxLink {
    #[serde(default, deserialize_with = "nd")]
    pub from: String,
    #[serde(default, deserialize_with = "nd")]
    pub to: String,
}

#[derive(Default)]
pub(crate) struct Graphs {
    map: HashMap<String, (Vec<CtxNode>, Vec<CtxLink>)>, // canvasId → sơ đồ
    // Thứ tự canvas như app gửi lần đầu — tìm node trùng id thì lấy canvas đến trước.
    order: Vec<String>,
}

impl Inner {
    pub(crate) fn set_canvas(&self, id: &str, nodes: Vec<CtxNode>, links: Vec<CtxLink>) {
        let mut g = self.graphs.write().unwrap_or_else(|e| e.into_inner());
        if !g.map.contains_key(id) {
            g.order.push(id.to_string());
        }
        g.map.insert(id.to_string(), (nodes, links));
    }

    pub(crate) fn drop_canvas(&self, id: &str) {
        let mut g = self.graphs.write().unwrap_or_else(|e| e.into_inner());
        g.map.remove(id);
        if let Some(i) = g.order.iter().position(|x| x == id) {
            g.order.remove(i);
        }
    }

    fn linked_of(&self, self_id: &str) -> Option<(CtxNode, Vec<CtxNode>)> {
        let g = self.graphs.read().unwrap_or_else(|e| e.into_inner());
        for cid in &g.order {
            let Some((nodes, links)) = g.map.get(cid) else { continue };
            let Some(me) = nodes.iter().find(|n| n.id == self_id) else { continue };
            let mut ids = HashSet::new();
            for l in links {
                if l.from == self_id {
                    ids.insert(l.to.as_str());
                } else if l.to == self_id {
                    ids.insert(l.from.as_str());
                }
            }
            let linked = nodes.iter().filter(|n| ids.contains(n.id.as_str())).cloned().collect();
            return Some((me.clone(), linked));
        }
        None
    }

    pub(crate) fn context_command(&self, self_id: &str, argv: &[String]) -> String {
        let (cmd, rest) = match argv.split_first() {
            Some((c, r)) => (c.as_str(), r),
            None => ("list", &[][..]),
        };
        let (mut target, mut n) = (String::new(), 15i64);
        let mut i = 0;
        while i < rest.len() {
            if rest[i] == "--node" {
                i += 1;
                if i < rest.len() {
                    target = rest[i].clone();
                }
            } else if let Some(t) = rest[i].strip_prefix("--node=") {
                target = t.to_string();
            } else if rest[i] == "-n" {
                i += 1;
                let mut v = if i < rest.len() { js_parse_int(&rest[i]) } else { 0 };
                if v == 0 {
                    v = 15;
                }
                n = v.max(1);
            }
            i += 1;
        }
        let Some((_me, linked)) = self.linked_of(self_id) else {
            return "Not a GitMenorah session (MENORAH_NODE_ID missing, or the node was deleted).".into();
        };
        if cmd == "list" {
            if linked.is_empty() {
                return "Not linked to any node. On the canvas, drag the link dot in this node's title bar onto another node.".into();
            }
            return list_linked(&linked);
        }
        if cmd != "summary" && cmd != "transcript" && cmd != "terminal" {
            return format!("Unknown command: {cmd}. Usage: list | summary [--node X] [-n 15] | transcript [--node X] | terminal [--node X]");
        }
        let node = if !target.is_empty() {
            let t = target.to_lowercase();
            linked
                .iter()
                .find(|x| x.id == target)
                .or_else(|| linked.iter().find(|x| x.title.to_lowercase() == t))
                .or_else(|| linked.iter().find(|x| x.title.to_lowercase().contains(&t)))
        } else if linked.len() == 1 {
            linked.first()
        } else {
            None
        };
        let Some(node) = node else {
            if !linked.is_empty() {
                return format!("Specify --node (id or title). Linked to:\n{}", list_linked(&linked));
            }
            return "Not linked to any node.".into();
        };
        if node.kind == "note" {
            if node.text.is_empty() {
                return "(empty note)".into();
            }
            return node.text.clone();
        }
        if node.kind == "image" {
            return format!("Image: {}", node.path);
        }
        if cmd == "terminal" || node.agent == "shell" {
            let Some(buf) = self.session_buffer(&node.id) else {
                return "(terminal stopped)".into();
            };
            let keep = if cmd == "terminal" { n.max(200) } else { 200 };
            return last_lines(&plain_text(&buf), keep as usize);
        }
        let k = if cmd == "summary" { n as usize } else { 0 };
        let msgs = self.last_messages(&node.agent, &self.live_session_id(&node.id, &node.session_id), k);
        if msgs.is_empty() {
            return "(no conversation yet)".into();
        }
        let title = if node.title.is_empty() { &node.id } else { &node.title };
        let name = agent_name(&node.agent);
        format!("# {name} · {title} · {}\n{}", node.cwd, crate::transcript::format_messages(&msgs, name))
    }
}

// Tách tham số kiểu shell đơn giản: nháy đơn / kép, khoảng trắng.
pub(crate) fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut q: Option<char> = None;
    let mut has = false;
    for ch in s.chars() {
        if let Some(open) = q {
            if ch == open {
                q = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            q = Some(ch);
            has = true;
            continue;
        }
        if is_js_space(ch) {
            if !cur.is_empty() || has {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
            has = false;
            continue;
        }
        cur.push(ch);
    }
    if !cur.is_empty() || has {
        out.push(cur);
    }
    out
}

static OSC_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").unwrap());
static CSI_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
static ESC_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b[@-Z\\-_]").unwrap());
static CTRL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]").unwrap());

// Bỏ mã ANSI và áp \r để đọc được output terminal dạng chữ. TUI vẽ lại bằng con trỏ nên kết quả
// chỉ gần đúng — agent nên đọc `summary`/`transcript` trước.
pub(crate) fn plain_text(raw: &str) -> String {
    let s = OSC_RE.replace_all(raw, "");
    let s = CSI_RE.replace_all(&s, "");
    let s = ESC_RE.replace_all(&s, "");
    let s = CTRL_RE.replace_all(&s, "");
    let lines: Vec<&str> = s
        .split('\n')
        .map(|l| {
            let mut l = l;
            // lastIndexOf('\r', length-2): bỏ qua \r ở cuối dòng
            if l.len() >= 2 {
                if let Some(j) = l.as_bytes()[..l.len() - 1].iter().rposition(|&c| c == b'\r') {
                    l = &l[j + 1..];
                }
            }
            l.strip_suffix('\r').unwrap_or(l).trim_end_matches(is_js_space)
        })
        .collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    for (i, l) in lines.iter().enumerate() {
        if !l.is_empty() || (i > 0 && !lines[i - 1].is_empty()) {
            out.push(l);
        }
    }
    out.join("\n")
}

fn last_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

pub(crate) fn agent_name(agent: &str) -> &'static str {
    match agent {
        "claude" => "Claude",
        "codex" => "Codex",
        "shell" => "Terminal",
        _ => "",
    }
}

fn kind_label(n: &CtxNode) -> &str {
    if n.kind == "note" || n.kind == "image" {
        &n.kind
    } else {
        &n.agent
    }
}

fn list_linked(linked: &[CtxNode]) -> String {
    linked.iter().map(|x| format!("{}\t{}\t{}", x.id, kind_label(x), x.title)).collect::<Vec<_>>().join("\n")
}

// parseInt(x, 10) của JS: lấy phần số ở đầu chuỗi; không có số → 0 (JS là NaN, rồi || 15).
pub(crate) fn js_parse_int(s: &str) -> i64 {
    let b = js_trim(s).as_bytes();
    let mut end = 0;
    if end < b.len() && (b[end] == b'-' || b[end] == b'+') {
        end += 1;
    }
    while end < b.len() && b[end].is_ascii_digit() {
        end += 1;
    }
    std::str::from_utf8(&b[..end]).ok().and_then(|x| x.parse().ok()).unwrap_or(0)
}

// ─── Cổng HTTP ──────────────────────────────────────────────────────────────

const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 4 * 1024 * 1024;

pub(crate) fn new_token() -> String {
    let mut b = [0u8; 24];
    if getrandom::fill(&mut b).is_err() {
        // Không lấy được số ngẫu nhiên thì thà không mở cổng còn hơn dùng token đoán được.
        return String::new();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn bind_gate() -> std::io::Result<(TcpListener, u16)> {
    let ln = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    let port = ln.local_addr()?.port();
    Ok((ln, port))
}

pub(crate) fn serve_gate(inner: Arc<Inner>, ln: TcpListener) {
    std::thread::Builder::new()
        .name("agentd-gate".into())
        .spawn(move || {
            for conn in ln.incoming() {
                if inner.stopped.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let inner = inner.clone();
                let _ = std::thread::Builder::new().name("agentd-gate-conn".into()).spawn(move || handle_conn(&inner, conn));
            }
        })
        .map_err(|e| logf(&format!("could not start the context port thread: {e}")))
        .ok();
}

// Đánh thức vòng accept để nó thấy cờ dừng.
pub(crate) fn wake_gate(port: u16) {
    if port != 0 {
        let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(300));
    }
}

fn send(conn: &mut TcpStream, code: u16, txt: &str) {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    };
    let body = format!("{txt}\n");
    let head = format!("HTTP/1.1 {code} {reason}\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
    let _ = conn.write_all(head.as_bytes());
    let _ = conn.write_all(body.as_bytes());
    let _ = conn.flush();
}

fn same_token(a: &str, b: &str) -> bool {
    // So không dừng sớm, khỏi lộ token qua thời gian trả lời.
    !b.is_empty() && a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

struct Request {
    path: String,
    query: Vec<(String, String)>,
    token: String,
    body: Vec<u8>,
}

fn read_request(conn: &mut TcpStream) -> Result<Request, u16> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(400);
        }
        match conn.read(&mut tmp) {
            Ok(0) | Err(_) => return Err(0),
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (_method, uri) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let (mut token, mut length, mut expect) = (String::new(), 0usize, false);
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        if k.eq_ignore_ascii_case("x-menorah-token") {
            token = v.to_string();
        } else if k.eq_ignore_ascii_case("content-length") {
            length = v.parse().map_err(|_| 400u16)?;
        } else if k.eq_ignore_ascii_case("expect") {
            expect = v.eq_ignore_ascii_case("100-continue");
        }
    }
    if length > MAX_BODY {
        return Err(413);
    }
    let mut body = buf[head_end + 4..].to_vec();
    if expect && body.len() < length {
        let _ = conn.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
    }
    while body.len() < length {
        match conn.read(&mut tmp) {
            Ok(0) | Err(_) => return Err(0),
            Ok(n) => body.extend_from_slice(&tmp[..n]),
        }
    }
    body.truncate(length);
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    Ok(Request { path: pct_decode(path, false).unwrap_or_default(), query: parse_query(query), token, body })
}

fn handle_conn(inner: &Arc<Inner>, mut conn: TcpStream) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = conn.set_write_timeout(Some(Duration::from_secs(5)));
    let req = match read_request(&mut conn) {
        Ok(r) => r,
        Err(0) => return,
        Err(code) => return send(&mut conn, code, "Bad request."),
    };
    if !same_token(&req.token, &inner.ctx_token) {
        return send(&mut conn, 403, "Bad token.");
    }
    let get = |k: &str| req.query.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str()).unwrap_or("");
    let res = match req.path.as_str() {
        "/ctx" => catch_unwind(AssertUnwindSafe(|| (200, inner.context_command(get("self"), &split_args(get("args")))))),
        "/hook" => catch_unwind(AssertUnwindSafe(|| match inner.on_hook(get("node"), get("src"), &req.body) {
            true => (200, "ok".to_string()),
            false => (400, "Bad hook payload.".to_string()),
        })),
        _ => return send(&mut conn, 404, "Not found."),
    };
    match res {
        Ok((code, txt)) => send(&mut conn, code, &txt),
        Err(p) => send(&mut conn, 500, &format!("Error: {}", panic_text(&p))),
    }
}

fn pct_decode(s: &str, plus_space: bool) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(h, 16).ok()?);
                i += 3;
            }
            b'+' if plus_space => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|kv| !kv.is_empty())
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            Some((pct_decode(k, true)?, pct_decode(v, true)?))
        })
        .collect()
}

pub(crate) fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~') {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_args_like_shell() {
        let cases: [(&str, &[&str]); 5] = [
            ("", &[]),
            ("list", &["list"]),
            ("summary --node 'Nhà gà 1' -n 5", &["summary", "--node", "Nhà gà 1", "-n", "5"]),
            (r#"terminal --node="a b""#, &["terminal", "--node=a b"]),
            (r#"x "" y"#, &["x", "", "y"]),
        ];
        for (input, want) in cases {
            assert_eq!(split_args(input), want, "split_args({input:?})");
        }
    }

    #[test]
    fn plain_text_strips_ansi() {
        // node: plainText('\x1b[31mđỏ\x1b[0m\r\nab\rxy\n\n\n\x1b]0;title\x07z  ')
        let got = plain_text("\x1b[31mđỏ\x1b[0m\r\nab\rxy\n\n\n\x1b]0;title\x07z  ");
        assert_eq!(got, "đỏ\nxy\n\nz");
        // \r ngay sau ký tự nhiều byte không được cắt giữa ký tự.
        assert_eq!(plain_text("gà\rcon"), "con");
    }

    #[test]
    fn js_parse_int_like_js() {
        for (input, want) in [("15", 15), (" 7x", 7), ("abc", 0), ("-3", -3)] {
            assert_eq!(js_parse_int(input), want, "js_parse_int({input:?})");
        }
    }

    #[test]
    fn query_decoding() {
        assert_eq!(parse_query("self=n1&args=summary+--node+%27Nh%C3%A0%20g%C3%A0%27"), vec![("self".to_string(), "n1".to_string()), ("args".to_string(), "summary --node 'Nhà gà'".to_string())]);
        assert_eq!(pct_encode("a b/é"), "a%20b%2F%C3%A9");
        assert!(same_token("abc", "abc") && !same_token("abc", "abd") && !same_token("", ""));
    }

    // TestContextGraph của bản Go.
    #[test]
    fn context_graph() {
        let (agentd, _rx, _root) = crate::testutil::start("context-graph");
        let inner = &agentd.inner;
        let node = |id: &str, kind: &str, agent: &str, title: &str, text: &str| CtxNode { id: id.into(), kind: kind.into(), agent: agent.into(), title: title.into(), text: text.into(), ..Default::default() };
        inner.set_canvas(
            "c1",
            vec![node("n1", "terminal", "claude", "Agent A", ""), node("n2", "note", "", "Ghi chú", "nội dung"), node("n3", "terminal", "shell", "Shell", "")],
            vec![CtxLink { from: "n1".into(), to: "n2".into() }],
        );
        assert_eq!(inner.context_command("n1", &split_args("list")), "n2\tnote\tGhi chú");
        assert_eq!(inner.context_command("n1", &split_args("summary --node ghi")), "nội dung");
        let got = inner.context_command("n3", &[]);
        assert!(got.starts_with("Not linked"), "list rỗng = {got:?}");
        let got = inner.context_command("x", &[]);
        assert!(got.starts_with("Not a GitMenorah"), "node lạ = {got:?}");
        inner.drop_canvas("c1");
        let got = inner.context_command("n1", &[]);
        assert!(got.starts_with("Not a GitMenorah"), "sau khi bỏ canvas = {got:?}");
        agentd.shutdown();
    }
}
