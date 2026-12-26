// Hook báo lượt của agent (doc 05 §4).
//
// Claude Code: tệp settings riêng của phiên mang khối `hooks` trỏ về `"<menorah-agentd>" hook`,
// gộp với tệp settings người gọi đưa (AI Hub đặt env.ANTHROPIC_BASE_URL trong đó) — `--settings`
// chỉ nhận một tệp. Codex: `-c notify=["<menorah-agentd>","codex-notify"]`.
//
// `statusLine` của phiên trỏ về `"<menorah-agentd>" statusline` (status.rs).
//
// Các lệnh con `hook` / `statusline` / `codex-notify` chạy trong phiên, gửi payload về cổng `/hook` của agentd
// (127.0.0.1 + token trong môi trường phiên). Không in gì ra stdout (Claude đọc stdout của hook
// UserPromptSubmit làm ngữ cảnh), luôn thoát 0, không bao giờ làm agent chờ lâu.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::context::pct_encode;

pub(crate) const HOOK_EVENTS: [&str; 5] = ["UserPromptSubmit", "Notification", "Stop", "StopFailure", "SessionEnd"];
pub(crate) const ASK_MATCHER: &str = "permission_prompt|elicitation_dialog|agent_needs_input";
const HOOK_TIMEOUT_S: u64 = 5;
const MAX_PAYLOAD: usize = 4 * 1024 * 1024;
const STDIN_WAIT: Duration = Duration::from_secs(2);
const CONNECT_WAIT: Duration = Duration::from_secs(1);
const IO_WAIT: Duration = Duration::from_millis(1500);

// ─── Lệnh hook + settings của phiên ─────────────────────────────────────────

// `"<exe>" <hook | statusline>` — bọc đường dẫn trong nháy kép (doc 05 §9: đường dẫn có dấu cách).
pub(crate) fn hook_command(exe: &str, sub: &str, win: bool) -> String {
    if win {
        // Claude Code trên Windows chạy hook qua Git Bash hoặc cmd: `/` đi được với cả hai.
        return format!("\"{}\" {sub}", exe.replace('\\', "/"));
    }
    let mut q = String::with_capacity(exe.len() + 8);
    for c in exe.chars() {
        if matches!(c, '\\' | '"' | '$' | '`') {
            q.push('\\');
        }
        q.push(c);
    }
    format!("\"{q}\" {sub}")
}

// Giá trị cho `codex -c`: một dòng TOML, chuỗi JSON cũng là chuỗi TOML hợp lệ.
pub(crate) fn codex_notify_arg(exe: &str) -> String {
    format!("notify=[{},\"codex-notify\"]", Value::String(exe.to_string()))
}

fn hook_group(event: &str, cmd: &str) -> Value {
    let mut g = Map::new();
    if event == "Notification" {
        g.insert("matcher".into(), json!(ASK_MATCHER));
    }
    g.insert("hooks".into(), json!([{ "type": "command", "command": cmd, "timeout": HOOK_TIMEOUT_S }]));
    Value::Object(g)
}

// Thêm nhóm hook của ta vào settings có sẵn; hook người dùng tự đặt trong tệp đó thì giữ nguyên.
pub(crate) fn merge_settings(mut base: Map<String, Value>, cmd: &str) -> Map<String, Value> {
    let mut hooks = match base.remove("hooks") {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    for ev in HOOK_EVENTS {
        let mut groups = match hooks.remove(ev) {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        };
        groups.push(hook_group(ev, cmd));
        hooks.insert(ev.to_string(), Value::Array(groups));
    }
    base.insert("hooks".into(), Value::Object(hooks));
    base
}

// `settings` của pty-start: đường dẫn tệp, hoặc JSON viết thẳng (như `--settings` nhận).
fn read_base_settings(settings: &str) -> Result<Map<String, Value>, String> {
    let s = settings.trim();
    if s.is_empty() {
        return Ok(Map::new());
    }
    let raw = if s.starts_with('{') {
        s.to_string()
    } else {
        // Thiếu tệp này mà cứ chạy thì agent lặng lẽ bỏ qua ANTHROPIC_BASE_URL của AI Hub — báo lỗi.
        std::fs::read_to_string(s).map_err(|e| format!("could not read the settings file {s}: {e}"))?
    };
    match serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err("the settings file is not a JSON object".into()),
        Err(e) => Err(format!("the settings file is not valid JSON: {e}")),
    }
}

fn fnv1a(s: &str) -> u32 {
    s.bytes().fold(0x811c9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x01000193))
}

// Tên tệp an toàn từ id node; id có ký tự lạ thì thêm mã băm để hai id khác nhau không đè nhau.
pub(crate) fn settings_file_name(node_id: &str) -> String {
    let safe: String = node_id.chars().take(64).map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if safe == node_id {
        format!("claude-settings-{safe}.json")
    } else {
        format!("claude-settings-{safe}-{:08x}.json", fnv1a(node_id))
    }
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600); // có thể mang token của AI Hub
    }
    let mut f = o.open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

// Phần gắn thêm vào settings của phiên.
#[derive(Clone, Copy)]
pub(crate) struct Attach {
    pub hooks: bool,  // báo lượt
    pub status: bool, // model, context, hạn mức (status.rs)
}

// Ghi tệp settings đã gộp của phiên, trả đường dẫn để đưa cho `--settings`.
pub(crate) fn write_session_settings(state_dir: &Path, hook_exe: &Path, node_id: &str, settings: &str, add: Attach) -> Result<PathBuf, String> {
    let mut merged = read_base_settings(settings)?;
    let cmd = |sub: &str| hook_command(&hook_exe.to_string_lossy(), sub, cfg!(windows));
    if add.hooks {
        merged = merge_settings(merged, &cmd("hook"));
    }
    if add.status {
        merged.entry("statusLine").or_insert_with(|| json!({ "type": "command", "command": cmd("statusline") }));
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(merged)).map_err(|e| e.to_string())?;
    text.push('\n');
    create_private_dir(state_dir).map_err(|e| format!("could not create {}: {e}", state_dir.display()))?;
    let file = state_dir.join(settings_file_name(node_id));
    let tmp = state_dir.join(format!("{}.{}.tmp", settings_file_name(node_id), std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    // Ghi tệp tạm rồi đổi tên: Claude không bao giờ đọc phải tệp viết dở.
    write_private(&tmp, text.as_bytes()).and_then(|_| std::fs::rename(&tmp, &file)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not write {}: {e}", file.display())
    })?;
    Ok(file)
}

// ─── Lệnh con `hook` / `statusline` / `codex-notify` ───────────────────────────────────────

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

// Cổng của agentd luôn là http://127.0.0.1:<port> — nơi khác thì không gửi token đi.
fn gate_port(url: &str) -> Option<u16> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    rest.trim_end_matches('/').parse().ok().filter(|p| *p != 0)
}

// true = cổng nhận (200).
pub(crate) fn post_hook(url: &str, token: &str, node: &str, src: &str, body: &[u8]) -> bool {
    let Some(port) = gate_port(url) else { return false };
    if body.len() > MAX_PAYLOAD || token.contains(['\r', '\n']) {
        return false;
    }
    let Ok(mut conn) = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), CONNECT_WAIT) else { return false };
    let _ = conn.set_read_timeout(Some(IO_WAIT));
    let _ = conn.set_write_timeout(Some(IO_WAIT));
    let head = format!(
        "POST /hook?node={}&src={} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nx-menorah-token: {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        pct_encode(node),
        pct_encode(src),
        body.len()
    );
    if conn.write_all(head.as_bytes()).is_err() || conn.write_all(body).is_err() || conn.flush().is_err() {
        return false;
    }
    let mut res = [0u8; 64];
    let mut got = 0;
    while got < 12 {
        match conn.read(&mut res[got..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    res[..got].starts_with(b"HTTP/1.1 200")
}

fn send_from_env(src: &str, body: &[u8]) {
    // Chạy ngoài GitMenorah (không có MENORAH_NODE_ID): không làm gì.
    let (Some(node), Some(url), Some(token)) = (env("MENORAH_NODE_ID"), env("MENORAH_CTX_URL"), env("MENORAH_CTX_TOKEN")) else { return };
    post_hook(&url, &token, &node, src, body);
}

// Đọc stdin ở luồng riêng: stdin không bao giờ đóng thì cũng không treo hook.
fn read_stdin() -> Option<Vec<u8>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::stdin().lock().take(MAX_PAYLOAD as u64 + 1).read_to_end(&mut b);
        let _ = tx.send(b);
    });
    rx.recv_timeout(STDIN_WAIT).ok().filter(|b| b.len() <= MAX_PAYLOAD)
}

fn run_hook(src: &str) {
    if env("MENORAH_NODE_ID").is_none() {
        return;
    }
    if let Some(body) = read_stdin() {
        send_from_env(src, &body);
    }
}

fn run_codex_notify(args: &[String]) {
    // Codex gọi `<notify...> <payload JSON>`: payload là tham số cuối.
    let Some(payload) = args.get(2..).and_then(|a| a.last()) else { return };
    send_from_env("codex-notify", payload.as_bytes());
    chain_user_notify(payload);
}

// `-c notify=…` của ta đè `notify` người dùng đặt trong config.toml — gọi tiếp lệnh đó.
fn chain_user_notify(payload: &str) {
    let dir = match env("CODEX_HOME") {
        Some(d) => PathBuf::from(d),
        None => match env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
            Some(h) => Path::new(&h).join(".codex"),
            None => return,
        },
    };
    let Ok(toml) = std::fs::read_to_string(dir.join("config.toml")) else { return };
    let Some(cmd) = parse_notify(&toml) else { return };
    let Some((prog, rest)) = cmd.split_first() else { return };
    // Người dùng tự trỏ notify về ta thì gọi tiếp sẽ lặp vô hạn.
    let own = std::env::current_exe().ok();
    if prog.is_empty() || rest.iter().any(|a| a == "codex-notify") || own.is_some_and(|e| e == Path::new(prog)) {
        return;
    }
    let _ = Command::new(prog).args(rest).arg(payload).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// Cho tệp chạy: `Some(mã thoát)` khi argv[1] là `hook` / `statusline` / `codex-notify`, không thì `None`.
pub fn run_subcommand(args: &[String]) -> Option<i32> {
    match args.get(1).map(String::as_str) {
        Some(src @ ("hook" | "statusline")) => {
            let _ = std::panic::catch_unwind(|| run_hook(src));
            Some(0)
        }
        Some("codex-notify") => {
            let _ = std::panic::catch_unwind(|| run_codex_notify(args));
            Some(0)
        }
        _ => None,
    }
}

// ─── Đọc `notify` trong config.toml của Codex ───────────────────────────────
//
// Chỉ cần đúng một khoá ở mức trên cùng, kiểu mảng chuỗi — không đáng kéo cả thư viện TOML.

struct Toml<'a> {
    s: &'a [u8],
    i: usize,
}

impl Toml<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn starts(&self, pat: &[u8]) -> bool {
        self.s[self.i..].starts_with(pat)
    }

    // Bỏ khoảng trắng, (xuống dòng) và chú thích.
    fn skip_blank(&mut self, newlines: bool) {
        while let Some(c) = self.peek() {
            match c {
                b' ' | b'\t' => self.i += 1,
                b'\r' | b'\n' if newlines => self.i += 1,
                b'#' => {
                    while self.peek().is_some_and(|c| c != b'\n') {
                        self.i += 1;
                    }
                }
                _ => break,
            }
        }
    }

    fn hex(&mut self, n: usize) -> Option<char> {
        let h = std::str::from_utf8(self.s.get(self.i..self.i + n)?).ok()?;
        self.i += n;
        char::from_u32(u32::from_str_radix(h, 16).ok()?)
    }

    // Chuỗi TOML: "…", '…', """…""", '''…'''. Con trỏ đang ở dấu nháy mở.
    fn string(&mut self) -> Option<String> {
        let q = self.peek()?;
        let multi = self.starts(&[q, q, q]);
        self.i += if multi { 3 } else { 1 };
        if multi {
            if self.starts(b"\r\n") {
                self.i += 2;
            } else if self.starts(b"\n") {
                self.i += 1;
            }
        }
        let mut out: Vec<u8> = Vec::new();
        loop {
            let c = self.peek()?;
            if c == q && (!multi || self.starts(&[q, q, q])) {
                self.i += if multi { 3 } else { 1 };
                return String::from_utf8(out).ok();
            }
            self.i += 1;
            if c == b'\n' && !multi {
                return None;
            }
            if c != b'\\' || q == b'\'' {
                out.push(c);
                continue;
            }
            let e = self.peek()?;
            self.i += 1;
            let ch = match e {
                b'b' => '\u{8}',
                b't' => '\t',
                b'n' => '\n',
                b'f' => '\u{c}',
                b'r' => '\r',
                b'"' => '"',
                b'\\' => '\\',
                b'u' => self.hex(4)?,
                b'U' => self.hex(8)?,
                b'\n' | b'\r' | b' ' | b'\t' if multi => {
                    // "\" cuối dòng: nối dòng, bỏ khoảng trắng tới ký tự kế.
                    while self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
                        self.i += 1;
                    }
                    continue;
                }
                _ => return None,
            };
            let mut b = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
        }
    }

    // Bỏ qua một giá trị bất kỳ, tới hết dòng của nó.
    fn skip_value(&mut self) -> Option<()> {
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            match c {
                b'"' | b'\'' => {
                    self.string()?;
                }
                b'#' => self.skip_blank(false),
                b'[' | b'{' => {
                    depth += 1;
                    self.i += 1;
                }
                b']' | b'}' => {
                    depth = depth.saturating_sub(1);
                    self.i += 1;
                }
                b'\n' if depth == 0 => return Some(()),
                _ => self.i += 1,
            }
        }
        Some(())
    }

    fn string_array(&mut self) -> Option<Vec<String>> {
        if self.peek()? != b'[' {
            return None;
        }
        self.i += 1;
        let mut out = Vec::new();
        loop {
            self.skip_blank(true);
            match self.peek()? {
                b']' => return Some(out),
                b'"' | b'\'' => out.push(self.string()?),
                _ => return None,
            }
            self.skip_blank(true);
            match self.peek()? {
                b',' => self.i += 1,
                b']' => return Some(out),
                _ => return None,
            }
        }
    }
}

pub(crate) fn parse_notify(toml: &str) -> Option<Vec<String>> {
    let mut t = Toml { s: toml.as_bytes(), i: 0 };
    loop {
        t.skip_blank(true);
        // Bảng đầu tiên là hết phần khoá mức trên cùng.
        if matches!(t.peek()?, b'[') {
            return None;
        }
        let key = match t.peek()? {
            b'"' | b'\'' => t.string()?,
            _ => {
                let from = t.i;
                while t.peek().is_some_and(|c| !matches!(c, b'=' | b' ' | b'\t' | b'\n' | b'\r')) {
                    t.i += 1;
                }
                String::from_utf8_lossy(&t.s[from..t.i]).into_owned()
            }
        };
        t.skip_blank(false);
        if t.peek()? != b'=' {
            // Khoá có chấm kiểu `a . b = 1` hay dòng hỏng: bỏ cả dòng.
            t.skip_value()?;
            continue;
        }
        t.i += 1;
        t.skip_blank(false);
        if key == "notify" {
            return t.string_array().filter(|a| !a.is_empty());
        }
        t.skip_value()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_command_is_quoted() {
        assert_eq!(hook_command("/Applications/Git Menorah.app/Contents/MacOS/menorah-agentd", "hook", false), "\"/Applications/Git Menorah.app/Contents/MacOS/menorah-agentd\" hook");
        assert_eq!(hook_command("/tmp/a\"b$c`d\\e", "hook", false), "\"/tmp/a\\\"b\\$c\\`d\\\\e\" hook");
        assert_eq!(hook_command("C:\\Program Files\\GitMenorah\\menorah-agentd.exe", "hook", true), "\"C:/Program Files/GitMenorah/menorah-agentd.exe\" hook");
    }

    #[test]
    fn codex_notify_arg_is_toml() {
        assert_eq!(codex_notify_arg("/opt/agentd"), "notify=[\"/opt/agentd\",\"codex-notify\"]");
        assert_eq!(codex_notify_arg("C:\\Program Files\\a.exe"), "notify=[\"C:\\\\Program Files\\\\a.exe\",\"codex-notify\"]");
        // Chính bộ đọc TOML của ta đọc lại được.
        assert_eq!(parse_notify(&codex_notify_arg("C:\\Program Files\\a.exe")).unwrap(), ["C:\\Program Files\\a.exe", "codex-notify"]);
    }

    #[test]
    fn merge_adds_all_hook_events() {
        let m = merge_settings(Map::new(), "\"/x/agentd\" hook");
        let hooks = m["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), 5);
        for ev in ["UserPromptSubmit", "Stop", "StopFailure", "SessionEnd"] {
            assert_eq!(hooks[ev], json!([{ "hooks": [{ "type": "command", "command": "\"/x/agentd\" hook", "timeout": 5 }] }]), "{ev}");
        }
        assert_eq!(
            hooks["Notification"],
            json!([{ "matcher": "permission_prompt|elicitation_dialog|agent_needs_input", "hooks": [{ "type": "command", "command": "\"/x/agentd\" hook", "timeout": 5 }] }])
        );
    }

    #[test]
    fn merge_keeps_what_the_caller_had() {
        let base = json!({
            "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:4141" },
            "permissions": { "allow": ["Bash(ls:*)"] },
            "hooks": {
                "Stop": [{ "hooks": [{ "type": "command", "command": "say done" }] }],
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "true" }] }],
                "SessionEnd": "rubbish"
            }
        });
        let m = merge_settings(base.as_object().unwrap().clone(), "H");
        assert_eq!(m["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:4141");
        assert_eq!(m["permissions"]["allow"][0], "Bash(ls:*)");
        let stop = m["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2);
        assert_eq!(stop[0]["hooks"][0]["command"], "say done");
        assert_eq!(stop[1]["hooks"][0]["command"], "H");
        assert_eq!(m["hooks"]["PreToolUse"][0]["matcher"], "Bash");
        assert_eq!(m["hooks"]["SessionEnd"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn settings_file_names_are_safe() {
        assert_eq!(settings_file_name("n-1_a"), "claude-settings-n-1_a.json");
        let a = settings_file_name("../../etc/passwd");
        let b = settings_file_name(".._.._etc_passwd");
        assert!(a.starts_with("claude-settings-______etc_passwd-"), "{a}");
        assert!(!a.contains('/') && !a.contains(".."));
        assert_ne!(a, b);
    }

    #[test]
    fn base_settings_inline_file_and_errors() {
        assert!(read_base_settings("").unwrap().is_empty());
        assert_eq!(read_base_settings(" {\"env\":{\"A\":\"1\"}} ").unwrap()["env"]["A"], "1");
        assert!(read_base_settings("/nonexistent/menorah/settings.json").unwrap_err().starts_with("could not read the settings file"));
        assert_eq!(read_base_settings("{\"a\":").unwrap_err().split(':').next().unwrap(), "the settings file is not valid JSON");
    }

    #[test]
    fn gate_must_be_loopback() {
        assert_eq!(gate_port("http://127.0.0.1:4312"), Some(4312));
        assert_eq!(gate_port("http://127.0.0.1:4312/"), Some(4312));
        assert_eq!(gate_port("http://example.com:80"), None);
        assert_eq!(gate_port("http://127.0.0.1:80@evil.test"), None);
        assert_eq!(gate_port("https://127.0.0.1:1"), None);
        assert!(!post_hook("http://10.0.0.1:80", "t", "n", "hook", b"{}"));
    }

    #[test]
    fn notify_from_codex_config() {
        assert_eq!(parse_notify("notify = [\"python3\", \"/Users/me/notify.py\"]\n").unwrap(), ["python3", "/Users/me/notify.py"]);
        let cfg = "# cấu hình\nmodel = \"gpt-5\" # ghi chú\nsandbox = { mode = \"x\", list = [1, 2] }\ninstructions = \"\"\"\nnotify = [\"fake\"]\n\"\"\"\nnotify = [\n  'C:\\bin\\n.exe', # literal\n  \"a\\tb\\u00e9\",\n]\n\n[tui]\nnotify = [\"not-this\"]\n";
        assert_eq!(parse_notify(cfg).unwrap(), ["C:\\bin\\n.exe", "a\tbé"]);
        assert_eq!(parse_notify("model = \"x\"\n[profiles.a]\nnotify = [\"x\"]\n"), None);
        assert_eq!(parse_notify("notify = \"just a string\"\n"), None);
        assert_eq!(parse_notify("notify = []\n"), None);
        assert_eq!(parse_notify("notify = [\"a\", 1]\n"), None);
        assert_eq!(parse_notify(""), None);
    }
}
