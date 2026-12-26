// Test tích hợp: agentd thật (PTY thật, cổng thật trên 127.0.0.1). Không bao giờ chạy `claude`
// hay `codex`: phiên agent đi qua một shell giả chỉ ghi lại dòng lệnh rồi đứng chờ. HOME và mọi
// thư mục transcript trỏ vào thư mục tạm dưới target/ — không đụng ~/.claude, ~/.codex.
#![cfg(unix)]

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use menorah_agentd::{Agentd, Options, Overrides};
use serde_json::{json, Value};

// Shell giả: máy thật có `claude` trên PATH, nên dòng lệnh agent chỉ được ghi lại, không chạy.
const FAKE_SHELL: &str = r#"#!/bin/sh
if [ "$3" = "-c" ]; then
  printf '%s' "$4" > "$MENORAH_TEST_OUT/$MENORAH_NODE_ID.tmp"
  mv "$MENORAH_TEST_OUT/$MENORAH_NODE_ID.tmp" "$MENORAH_TEST_OUT/$MENORAH_NODE_ID.cmd"
fi
printf 'fake agent ready\r\n'
case "$MENORAH_TEST_MODE" in
  ask)
    printf 'Would you like to run the following command?\r\n  $ ls -la\r\n> 1. Yes, proceed (y)\r\n  2. No (esc)\r\n'
    IFS= read -r _answer
    sleep 1
    printf 'command finished\r\n'
    ;;
  wait)
    IFS= read -r _answer
    sleep 1
    printf 'carrying on\r\n'
    ;;
esac
exec /bin/cat
"#;

fn test_root(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for d in ["home", "work", "out"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    root
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// Hàng chờ sự kiện / dòng trả lời: cái chưa khớp thì để lại cho lần chờ sau.
struct Inbox {
    rx: Receiver<Value>,
    pending: VecDeque<Value>,
}

impl Inbox {
    fn new(rx: Receiver<Value>) -> Inbox {
        Inbox { rx, pending: VecDeque::new() }
    }

    fn take(&mut self, pred: &dyn Fn(&Value) -> bool) -> Option<Value> {
        let i = self.pending.iter().position(pred)?;
        self.pending.remove(i)
    }

    fn wait(&mut self, what: &str, secs: u64, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(v) = self.take(&pred) {
                return v;
            }
            match self.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(v) => self.pending.push_back(v),
                Err(_) => panic!("timed out waiting for {what}; unclaimed: {:#?}", self.pending),
            }
        }
    }

    // Trong `ms` mili giây không được có gì khớp (kể cả cái đang nằm chờ).
    fn quiet(&mut self, what: &str, ms: u64, pred: impl Fn(&Value) -> bool) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while let Ok(v) = self.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            self.pending.push_back(v);
        }
        if let Some(v) = self.pending.iter().find(|v| pred(v)) {
            panic!("unexpected {what}: {v}");
        }
    }
}

fn is_turn(v: &Value) -> bool {
    v["ev"] == "turn"
}

fn turn_of<'a>(node: &'a str, event: &'a str) -> impl Fn(&Value) -> bool + 'a {
    move |v| v["ev"] == "turn" && v["nodeId"] == node && v["event"] == event
}

struct Fx {
    agentd: Agentd,
    inbox: Inbox,
    root: PathBuf,
    fake: PathBuf,
    out: HashMap<String, (String, i64)>, // node → (output gộp lại, "end" gần nhất)
}

impl Drop for Fx {
    fn drop(&mut self) {
        self.agentd.shutdown();
    }
}

impl Fx {
    // mode None = /bin/sh thật; Some(mode) = shell giả.
    fn new(name: &str, mode: Option<&str>) -> Fx {
        let root = test_root(name);
        let fake = root.join("fake-sh");
        std::fs::write(&fake, FAKE_SHELL).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shell = if mode.is_some() { s(&fake) } else { "/bin/sh".to_string() };
        let ov = Overrides {
            home: Some(root.join("home")),
            claude_projects: Some(root.join("claude-projects")),
            codex_sessions: Some(root.join("codex-sessions")),
            env: vec![
                ("HOME".into(), s(&root.join("home"))),
                ("SHELL".into(), shell),
                ("MENORAH_TEST_OUT".into(), s(&root.join("out"))),
                ("MENORAH_TEST_MODE".into(), mode.unwrap_or("").to_string()),
                // Như khi app được mở từ một phiên Claude Code: biến của phiên đó không được lọt xuống.
                ("CLAUDECODE".into(), "1".into()),
                ("CLAUDE_CODE_ENTRYPOINT".into(), "cli".into()),
                ("ANTHROPIC_MODEL".into(), "kept".into()),
            ],
        };
        // Đường dẫn có dấu cách, như "Application Support".
        let opts = Options { bin_dir: root.join("bin"), hook_exe: root.join("hook dir/menorah-agentd"), state_dir: root.join("state dir") };
        let (agentd, events) = Agentd::start_with(opts, ov);
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for e in events {
                let v = if e.data["ev"] == e.ev.as_str() { e.data } else { json!({ "ev": "MISMATCH", "name": e.ev, "data": e.data }) };
                if tx.send(v).is_err() {
                    return;
                }
            }
        });
        let mut fx = Fx { agentd, inbox: Inbox::new(rx), root, fake, out: HashMap::new() };
        let ready = fx.inbox.wait("ready", 5, |v| v["ev"] == "ready");
        assert_eq!(ready["pid"], std::process::id());
        assert_eq!(ready["ctx"], fx.agentd.ready()["ctx"]);
        fx
    }

    fn call(&self, op: &str, a: Value) -> Value {
        self.agentd.call(op, a).unwrap_or_else(|e| panic!("{op} failed: {e}"))
    }

    fn err(&self, op: &str, a: Value) -> String {
        self.agentd.call(op, a).expect_err("the call should fail")
    }

    fn port(&self) -> u16 {
        let url = self.agentd.ready()["ctx"]["url"].as_str().unwrap().to_string();
        url.strip_prefix("http://127.0.0.1:").unwrap().parse().unwrap()
    }

    fn token(&self) -> String {
        self.agentd.ready()["ctx"]["token"].as_str().unwrap().to_string()
    }

    fn post(&self, target: &str, body: &str) -> (u16, String) {
        http(self.port(), target, Some(&self.token()), body)
    }

    fn hook(&self, node: &str, body: Value) -> (u16, String) {
        self.post(&format!("/hook?node={node}&src=hook"), &body.to_string())
    }

    fn write(&self, node: &str, data: &str) {
        assert_eq!(self.call("pty-write", json!({ "nodeId": node, "data": data })), Value::Null);
    }

    // Gom sự kiện data của node cho tới khi thấy `needle`; kiểm luôn "end" là tổng byte dồn lại.
    fn output_until(&mut self, node: &str, needle: &str) -> String {
        loop {
            if let Some((text, _)) = self.out.get(node) {
                if text.contains(needle) {
                    return text.clone();
                }
            }
            let ev = self.inbox.wait(&format!("output {needle:?} of {node}"), 15, |v| v["ev"] == "data" && v["nodeId"] == node);
            let entry = self.out.entry(node.to_string()).or_default();
            entry.0.push_str(ev["data"].as_str().unwrap());
            let end = ev["end"].as_i64().unwrap();
            assert!(end > entry.1, "end must grow: {end} after {}", entry.1);
            assert_eq!(end as usize, entry.0.len(), "end is the running byte count");
            entry.1 = end;
        }
    }

    // Dòng lệnh shell giả nhận được qua `-c` (kèm đuôi `; exec "<shell>" -l`).
    fn agent_cmd(&self, node: &str) -> String {
        let f = self.root.join("out").join(format!("{node}.cmd"));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(t) = std::fs::read_to_string(&f) {
                let tail = format!("; exec \"{}\" -l", s(&self.fake));
                return t.strip_suffix(&tail).unwrap_or_else(|| panic!("no shell fallback in {t:?}")).to_string();
            }
            assert!(Instant::now() < deadline, "the fake shell never recorded a command for {node}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn start(&self, a: Value) -> Value {
        let r = self.call("pty-start", a);
        assert_eq!(r["started"], true, "{r}");
        assert_eq!(r["attached"], false);
        assert_eq!(r["buffer"], "");
        r
    }

    fn work(&self) -> String {
        s(&self.root.join("work"))
    }
}

fn http(port: u16, target: &str, token: Option<&str>, body: &str) -> (u16, String) {
    let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut head = format!("POST {target} HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\ncontent-length: {}\r\n", body.len());
    if let Some(t) = token {
        head.push_str(&format!("x-menorah-token: {t}\r\n"));
    }
    head.push_str("connection: close\r\n\r\n");
    c.write_all(head.as_bytes()).unwrap();
    c.write_all(body.as_bytes()).unwrap();
    let mut res = String::new();
    c.read_to_string(&mut res).unwrap();
    let code = res.get(9..12).and_then(|x| x.parse().ok()).unwrap_or_else(|| panic!("bad response {res:?}"));
    (code, res.split_once("\r\n\r\n").map(|(_, b)| b.trim_end().to_string()).unwrap_or_default())
}

// Cho sh tách lại dòng lệnh thành argv — kiểm việc bọc nháy đúng như shell sẽ hiểu.
fn sh_argv(cmd: &str, program: &str) -> Vec<String> {
    let rest = cmd.strip_prefix(program).unwrap_or_else(|| panic!("{cmd:?} does not start with {program}"));
    let script = format!("dump() {{ for a in \"$@\"; do printf '%s\\0' \"$a\"; done; }}; dump{rest}");
    let out = Command::new("/bin/sh").arg("-c").arg(script).env_clear().output().unwrap();
    assert!(out.status.success(), "sh could not parse {cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
    let mut v: Vec<String> = out.stdout.split(|b| *b == 0).map(|b| String::from_utf8(b.to_vec()).unwrap()).collect();
    assert_eq!(v.pop().as_deref(), Some(""));
    v
}

fn strs(list: &[&str]) -> Vec<String> {
    list.iter().map(|x| x.to_string()).collect()
}

fn is_uuid(x: &str) -> bool {
    x.len() == 36 && x.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

const USER_LINE: &str = r#"{"type":"user","message":{"role":"user","content":"hi"},"timestamp":"2026-01-01T00:00:00Z"}"#;
const DONE_LINE: &str = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"All done."}]},"timestamp":"2026-01-01T00:00:02Z"}"#;

fn write_claude_transcript(fx: &Fx, sid: &str) {
    let dir = fx.root.join("claude-projects/-work");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{sid}.jsonl")), format!("{USER_LINE}\n{DONE_LINE}\n")).unwrap();
}

// ─── PTY thật ───────────────────────────────────────────────────────────────

#[test]
fn shell_round_trip() {
    let mut fx = Fx::new("shell", None);
    let r = fx.start(json!({ "nodeId": "n1", "agent": "shell", "cwd": fx.work(), "cols": 80, "rows": 24, "strictCwd": true }));
    assert_eq!(r["sessionId"], "");

    fx.write("n1", "printf 'hello-%s\\n' menorah\r");
    fx.output_until("n1", "hello-menorah");
    assert_ne!(fx.call("status", json!(["n1", "nope"])), json!({ "n1": "stopped", "nope": "stopped" }));
    assert_eq!(fx.call("status", json!(["nope"])), json!({ "nope": "stopped" }));

    let peek = fx.call("pty-peek", json!({ "nodeId": "n1" }));
    assert!(peek["buffer"].as_str().unwrap().contains("hello-menorah"), "{peek}");
    assert!(peek["total"].as_i64().unwrap() >= fx.out["n1"].1);
    assert_eq!((&peek["cols"], &peek["rows"], &peek["agent"], &peek["autoAccept"], &peek["sessionId"]), (&json!(80), &json!(24), &json!("shell"), &json!(false), &json!("")));

    // Mở lại cùng node: gắn vào phiên đang chạy, không mở tiến trình mới.
    let again = fx.call("pty-start", json!({ "nodeId": "n1", "agent": "shell", "cwd": fx.work() }));
    assert_eq!((&again["started"], &again["attached"]), (&json!(false), &json!(true)));
    assert!(again["buffer"].as_str().unwrap().contains("hello-menorah"));

    assert_eq!(fx.call("pty-resize", json!({ "nodeId": "n1", "cols": 120, "rows": 40 })), Value::Null);
    assert_eq!(fx.call("pty-peek", json!({ "nodeId": "n1" }))["cols"], 120);
    fx.write("n1", "stty size\r");
    fx.output_until("n1", "40 120");

    // menorah-context qua cổng: node nối với terminal đọc được output của nó.
    assert_eq!(
        fx.call(
            "canvas",
            json!({ "canvasId": "c1", "nodes": [
                { "id": "viewer", "kind": "terminal", "agent": "claude", "title": "Viewer" },
                { "id": "n1", "kind": "terminal", "agent": "shell", "title": "Sh" },
                { "id": "note", "kind": "note", "title": "Note", "text": "remember" },
            ], "links": [{ "from": "viewer", "to": "n1" }, { "from": "note", "to": "viewer" }] })
        ),
        json!(true)
    );
    assert_eq!(fx.post("/ctx?self=viewer&args=list", ""), (200, "n1\tshell\tSh\nnote\tnote\tNote".to_string()));
    let (code, text) = fx.post("/ctx?self=viewer&args=terminal%20--node%20n1", "");
    assert!(code == 200 && text.contains("hello-menorah"), "{code} {text}");
    assert_eq!(fx.post("/ctx?self=viewer&args=summary+--node+Note", ""), (200, "remember".to_string()));
    assert_eq!(fx.call("canvas-drop", json!("c1")), json!(true));
    assert_eq!(fx.post("/ctx?self=viewer&args=list", "").1, "Not a GitMenorah session (MENORAH_NODE_ID missing, or the node was deleted).");

    // Môi trường của phiên: biến MENORAH_*, TERM, PATH có bin_dir ở đầu; biến của phiên Claude cha bị bỏ.
    fx.write("n1", "echo \"[$MENORAH_NODE_ID|$TERM|$TERM_PROGRAM|$MENORAH_CTX_URL|$MENORAH_CTX_TOKEN|${CLAUDECODE:-none}|${CLAUDE_CODE_ENTRYPOINT:-none}|$ANTHROPIC_MODEL]\"\r");
    let want = format!("[n1|xterm-256color|GitMenorah|http://127.0.0.1:{}|{}|none|none|kept]", fx.port(), fx.token());
    fx.output_until("n1", &want);
    // (shell đăng nhập của macOS xếp lại PATH bằng path_helper, nên chỉ kiểm là có.)
    fx.write("n1", &format!("case \":$PATH:\" in *\":{}:\"*) echo \"bin-dir-$((40+2))\";; esac\r", s(&fx.root.join("bin"))));
    fx.output_until("n1", "bin-dir-42");

    fx.write("n1", "exit 7\r");
    let exit = fx.inbox.wait("exit", 15, |v| v["ev"] == "exit");
    assert_eq!(exit, json!({ "ev": "exit", "nodeId": "n1", "code": 7 }));
    assert_eq!(fx.err("pty-peek", json!({ "nodeId": "n1" })), "not running");
    assert_eq!(fx.call("status", json!(["n1"])), json!({ "n1": "stopped" }));
}

#[test]
fn missing_cwd_falls_back_to_home_and_kill() {
    let mut fx = Fx::new("kill", None);
    fx.start(json!({ "nodeId": "k1", "agent": "shell", "cwd": s(&fx.root.join("gone")) }));
    fx.write("k1", "echo \"cwd=$(pwd -P)\"\r");
    let home = std::fs::canonicalize(fx.root.join("home")).unwrap();
    fx.output_until("k1", &format!("cwd={}", s(&home)));

    // Bộ giới hạn thấy phiên này trong lần đo kế.
    fx.call("limits", Value::Null);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let l = fx.call("limits", Value::Null);
        if l["usage"]["sessions"].as_array().is_some_and(|a| a.iter().any(|x| x["nodeId"] == "k1")) {
            break;
        }
        assert!(Instant::now() < deadline, "limits never listed the session: {l}");
        std::thread::sleep(Duration::from_millis(200));
    }

    assert_eq!(fx.call("pty-kill", json!({ "nodeIds": ["k1", "nope"] })), json!(true));
    let exit = fx.inbox.wait("exit", 15, |v| v["ev"] == "exit" && v["nodeId"] == "k1");
    assert!(exit["code"].is_i64(), "{exit}");
    assert_eq!(fx.call("status", json!(["k1"])), json!({ "k1": "stopped" }));
}

#[test]
fn strict_cwd_is_an_error() {
    let mut fx = Fx::new("strict", None);
    assert_eq!(fx.err("pty-start", json!({ "nodeId": "s1", "agent": "shell", "strictCwd": true })), "cwd missing");
    let gone = s(&fx.root.join("gone"));
    assert_eq!(fx.err("pty-start", json!({ "nodeId": "s1", "agent": "claude", "cwd": gone, "strictCwd": true, "hooks": true })), format!("cwd does not exist: {gone}"));
    // Một tệp không phải thư mục làm việc.
    let file = fx.root.join("file");
    std::fs::write(&file, "x").unwrap();
    assert_eq!(fx.err("pty-start", json!({ "nodeId": "s1", "agent": "shell", "cwd": s(&file), "strictCwd": true })), format!("cwd does not exist: {}", s(&file)));
    assert_eq!(fx.err("pty-start", json!({ "agent": "shell" })), "nodeId missing");
    assert_eq!(fx.call("status", json!(["s1"])), json!({ "s1": "stopped" }));
    assert_eq!(fx.err("pty-peek", json!({ "nodeId": "s1" })), "not running");
    // Không phiên nào được mở, không tệp settings nào bị bỏ lại.
    assert!(!fx.root.join("state dir").join("claude-settings-s1.json").exists());
    fx.inbox.quiet("event after failed starts", 300, |v| v["ev"] != "ready");
}

// ─── Dòng lệnh agent + settings đã gộp ──────────────────────────────────────

#[test]
fn claude_command_with_hooks_and_merged_settings() {
    let mut fx = Fx::new("claude-hooks", Some("cat"));
    let hub = fx.root.join("ai hub");
    std::fs::create_dir_all(&hub).unwrap();
    let base = hub.join("settings.json");
    std::fs::write(
        &base,
        json!({ "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:9/router" }, "model": "kept", "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "true" }] }] } }).to_string(),
    )
    .unwrap();
    let prompt = "Fix the \"login\" bug:\n- don't break `it's`\n- $HOME stays literal";
    let r = fx.start(json!({
        "nodeId": "n1", "agent": "claude", "cwd": fx.work(), "strictCwd": true, "settings": s(&base),
        "model": "claude-opus-4-8[1m]", "permissionMode": "plan", "name": "Fix it's bug", "hooks": true, "prompt": prompt,
    }));
    let sid = r["sessionId"].as_str().unwrap().to_string();
    assert!(is_uuid(&sid), "{sid}");

    let merged = fx.root.join("state dir/claude-settings-n1.json");
    let cmd = fx.agent_cmd("n1");
    assert_eq!(
        cmd,
        format!(
            "claude --permission-mode plan --model 'claude-opus-4-8[1m]' --name 'Fix it'\\''s bug' --settings '{}' --session-id {sid} '{}'",
            s(&merged),
            prompt.replace('\'', "'\\''")
        )
    );
    assert_eq!(
        sh_argv(&cmd, "claude"),
        strs(&["--permission-mode", "plan", "--model", "claude-opus-4-8[1m]", "--name", "Fix it's bug", "--settings", &s(&merged), "--session-id", &sid, prompt])
    );

    // Tệp settings của phiên: của người gọi giữ nguyên, thêm 5 hook trỏ về `"<hook_exe>" hook`.
    assert_eq!(std::fs::metadata(&merged).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(merged.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    let j: Value = serde_json::from_str(&std::fs::read_to_string(&merged).unwrap()).unwrap();
    assert_eq!(j["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:9/router");
    assert_eq!(j["model"], "kept");
    let ours = json!({ "type": "command", "command": format!("\"{}\" hook", s(&fx.root.join("hook dir/menorah-agentd"))), "timeout": 5 });
    assert_eq!(j["hooks"].as_object().unwrap().len(), 5);
    for ev in ["UserPromptSubmit", "Stop", "StopFailure", "SessionEnd"] {
        let groups = j["hooks"][ev].as_array().unwrap();
        assert_eq!(groups.last().unwrap(), &json!({ "hooks": [ours] }), "{ev}");
    }
    assert_eq!(j["hooks"]["Notification"], json!([{ "matcher": "permission_prompt|elicitation_dialog|agent_needs_input", "hooks": [ours] }]));
    assert_eq!(j["hooks"]["Stop"][0], json!({ "hooks": [{ "type": "command", "command": "true" }] }));
    assert_eq!(j["hooks"]["Stop"].as_array().unwrap().len(), 2);
    // Tệp của người gọi không bị sửa.
    assert!(!std::fs::read_to_string(&base).unwrap().contains("UserPromptSubmit"));

    // Có hook thì hook UserPromptSubmit báo prompt — agentd không tự phát.
    fx.inbox.quiet("turn event", 500, is_turn);

    fx.call("pty-kill", json!({ "nodeIds": ["n1"] }));
    fx.inbox.wait("exit", 15, |v| v["ev"] == "exit" && v["nodeId"] == "n1");
    assert!(!merged.exists(), "the per-session settings file is removed when the session ends");
}

#[test]
fn claude_without_hooks_resume_and_prompt() {
    let mut fx = Fx::new("claude-plain", Some("cat"));

    // Người gọi cũ: không tham số mới → đúng dòng lệnh của bản Go.
    let r = fx.start(json!({ "nodeId": "old", "agent": "claude", "cwd": fx.work() }));
    let sid = r["sessionId"].as_str().unwrap().to_string();
    assert_eq!(fx.agent_cmd("old"), format!("claude --permission-mode auto --session-id {sid}"));

    // Đã có transcript: --resume, bỏ prompt, không tự phát turn.
    let old_sid = "11111111-2222-4333-8444-555555555555";
    write_claude_transcript(&fx, old_sid);
    let settings = s(&fx.root.join("ai hub settings.json"));
    let r = fx.start(json!({ "nodeId": "res", "agent": "claude", "cwd": fx.work(), "sessionId": old_sid, "settings": settings, "model": "opus", "prompt": "ignored when resuming" }));
    assert_eq!(r["sessionId"], old_sid);
    assert_eq!(fx.agent_cmd("res"), format!("claude --permission-mode auto --model opus --settings '{settings}' --resume {old_sid}"));
    // Không bật hook: settings của người gọi đi thẳng, không ghi tệp gộp nào.
    assert!(!fx.root.join("state dir").exists());
    fx.inbox.quiet("turn event", 300, is_turn);

    // Session id cho sẵn nhưng chưa có transcript: phiên mới với id đó + prompt; không có hook
    // nên agentd tự báo prompt.
    let new_sid = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    fx.start(json!({ "nodeId": "new", "agent": "claude", "cwd": fx.work(), "sessionId": new_sid, "permissionMode": "acceptEdits", "prompt": "-v is not a flag here" }));
    let cmd = fx.agent_cmd("new");
    assert_eq!(cmd, format!("claude --permission-mode acceptEdits --session-id {new_sid} -- '-v is not a flag here'"));
    assert_eq!(sh_argv(&cmd, "claude"), strs(&["--permission-mode", "acceptEdits", "--session-id", new_sid, "--", "-v is not a flag here"]));
    let t = fx.inbox.wait("own prompt turn", 5, turn_of("new", "prompt"));
    assert!(t["at"].as_i64().unwrap() > 1_600_000_000_000, "{t}");
    assert_eq!(t.as_object().unwrap().len(), 4, "ev, nodeId, event, at: {t}");

    // Shell: mọi tham số của agent bị bỏ qua.
    fx.start(json!({ "nodeId": "sh", "agent": "shell", "cwd": fx.work(), "prompt": "nope", "model": "opus", "hooks": true }));
    fx.output_until("sh", "fake agent ready");
    assert!(!fx.root.join("out/sh.cmd").exists(), "a shell node has no agent command");
    fx.inbox.quiet("turn event", 300, is_turn);
}

#[test]
fn codex_command_notify_and_prompt() {
    let mut fx = Fx::new("codex", Some("cat"));
    let exe = s(&fx.root.join("hook dir/menorah-agentd"));
    let notify = format!("notify=[\"{exe}\",\"codex-notify\"]");
    let prompt = "say \"hi\"\nthen it's done";

    let r = fx.start(json!({ "nodeId": "c1", "agent": "codex", "cwd": fx.work(), "hooks": true, "prompt": prompt, "model": "ignored", "permissionMode": "plan", "name": "ignored" }));
    assert_eq!(r["sessionId"], "");
    let cmd = fx.agent_cmd("c1");
    assert_eq!(cmd, format!("codex -c '{notify}' '{}'", prompt.replace('\'', "'\\''")));
    assert_eq!(sh_argv(&cmd, "codex"), strs(&["-c", &notify, prompt]));
    // Codex không có hook UserPromptSubmit: agentd tự báo prompt đầu.
    fx.inbox.wait("own prompt turn", 5, turn_of("c1", "prompt"));

    fx.start(json!({ "nodeId": "c2", "agent": "codex", "cwd": fx.work(), "prompt": "plain" }));
    assert_eq!(fx.agent_cmd("c2"), "codex 'plain'");
    fx.inbox.wait("own prompt turn", 5, turn_of("c2", "prompt"));

    let sid = "019a0000-1111-7222-8333-444444444444";
    let r = fx.start(json!({ "nodeId": "c3", "agent": "codex", "cwd": fx.work(), "sessionId": sid, "hooks": true, "prompt": "ignored when resuming" }));
    assert_eq!(r["sessionId"], sid);
    assert_eq!(fx.agent_cmd("c3"), format!("codex -c '{notify}' resume {sid}"));

    fx.start(json!({ "nodeId": "c4", "agent": "codex", "cwd": fx.work() }));
    assert_eq!(fx.agent_cmd("c4"), "codex");
    fx.inbox.quiet("turn event", 300, is_turn);
    // Codex không dùng --settings: không có tệp gộp.
    assert!(!fx.root.join("state dir").exists());
}

#[test]
fn bad_base_settings_fail_the_start() {
    let fx = Fx::new("bad-settings", Some("cat"));
    let missing = s(&fx.root.join("nope.json"));
    let e = fx.err("pty-start", json!({ "nodeId": "n1", "agent": "claude", "cwd": fx.work(), "hooks": true, "settings": missing }));
    assert!(e.starts_with(&format!("could not read the settings file {missing}: ")), "{e}");
    let e = fx.err("pty-start", json!({ "nodeId": "n1", "agent": "claude", "cwd": fx.work(), "hooks": true, "settings": "{ not json" }));
    assert!(e.starts_with("the settings file is not valid JSON: "), "{e}");
    assert_eq!(fx.call("status", json!(["n1"])), json!({ "n1": "stopped" }));
    // JSON viết thẳng (như --settings nhận) cũng gộp được.
    fx.start(json!({ "nodeId": "n1", "agent": "claude", "cwd": fx.work(), "hooks": true, "settings": "{\"env\":{\"A\":\"1\"}}" }));
    let j: Value = serde_json::from_str(&std::fs::read_to_string(fx.root.join("state dir/claude-settings-n1.json")).unwrap()).unwrap();
    assert_eq!(j["env"], json!({ "A": "1" }));
    assert_eq!(j["hooks"].as_object().unwrap().len(), 5);
}

// ─── /hook → turn ───────────────────────────────────────────────────────────

#[test]
fn hook_endpoint_needs_the_token_and_emits_turns() {
    let mut fx = Fx::new("hook-gate", None);
    let port = fx.port();
    let stop = json!({ "hook_event_name": "Stop", "session_id": "s-1", "last_assistant_message": "All done." }).to_string();

    assert_eq!(http(port, "/hook?node=n1&src=hook", None, &stop), (403, "Bad token.".to_string()));
    assert_eq!(http(port, "/hook?node=n1&src=hook", Some("0000"), &stop), (403, "Bad token.".to_string()));
    let near = format!("{}x", &fx.token()[1..]);
    assert_eq!(http(port, "/hook?node=n1&src=hook", Some(&near), &stop), (403, "Bad token.".to_string()));
    assert_eq!(http(port, "/ctx?self=n1&args=list", None, ""), (403, "Bad token.".to_string()));
    assert_eq!(fx.post("/nope", ""), (404, "Not found.".to_string()));
    assert_eq!(fx.post("/hook?node=n1&src=hook", "not json"), (400, "Bad hook payload.".to_string()));
    assert_eq!(fx.post("/hook?node=n1&src=hook", "[1]"), (400, "Bad hook payload.".to_string()));
    assert_eq!(fx.post("/hook?src=hook", &stop), (400, "Bad hook payload.".to_string()));
    // Sự kiện không quan tâm: nhận nhưng không phát gì.
    assert_eq!(fx.hook("n1", json!({ "hook_event_name": "PreToolUse" })), (200, "ok".to_string()));
    assert_eq!(fx.hook("n1", json!({ "hook_event_name": "Notification", "notification_type": "idle_prompt" })), (200, "ok".to_string()));
    assert_eq!(fx.post("/hook?node=n1&src=codex-notify", &json!({ "type": "something-else" }).to_string()).0, 200);
    fx.inbox.quiet("turn event", 200, is_turn);

    let before = fx.inbox.pending.len();
    assert_eq!(fx.hook("n1", json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s-1", "prompt": "do it" })), (200, "ok".to_string()));
    assert_eq!(fx.hook("n1", json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt", "message": "Claude needs your permission" })).0, 200);
    assert_eq!(fx.post("/hook?node=n1&src=hook", &stop).0, 200);
    assert_eq!(fx.hook("n1", json!({ "hook_event_name": "StopFailure", "last_assistant_message": "API error" })).0, 200);
    assert_eq!(fx.hook("n1", json!({ "hook_event_name": "SessionEnd", "reason": "exit" })).0, 200);
    let notify = json!({ "type": "agent-turn-complete", "last-assistant-message": "Codex is done", "input-messages": ["hi"] });
    assert_eq!(fx.post("/hook?node=node%20two&src=codex-notify", &notify.to_string()).0, 200);

    let mut got = Vec::new();
    for _ in 0..6 {
        let mut t = fx.inbox.wait("turn", 5, is_turn);
        assert!(t["at"].as_i64().unwrap() > 1_600_000_000_000, "{t}");
        t.as_object_mut().unwrap().remove("at");
        got.push(t);
    }
    assert_eq!(
        got,
        vec![
            json!({ "ev": "turn", "nodeId": "n1", "event": "prompt", "sessionId": "s-1" }),
            json!({ "ev": "turn", "nodeId": "n1", "event": "asking" }),
            json!({ "ev": "turn", "nodeId": "n1", "event": "done", "sessionId": "s-1", "lastMessage": "All done." }),
            json!({ "ev": "turn", "nodeId": "n1", "event": "error", "lastMessage": "API error" }),
            json!({ "ev": "turn", "nodeId": "n1", "event": "end" }),
            json!({ "ev": "turn", "nodeId": "node two", "event": "done", "lastMessage": "Codex is done" }),
        ]
    );
    assert_eq!(fx.inbox.pending.len(), before, "nothing but the six turn events");
}

#[test]
fn asking_from_a_hook_then_resumed() {
    let mut fx = Fx::new("ask-hook", Some("wait"));
    fx.start(json!({ "nodeId": "a1", "agent": "claude", "cwd": fx.work(), "hooks": true }));
    fx.output_until("a1", "fake agent ready");

    let ask = json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt" });
    assert_eq!(fx.hook("a1", ask.clone()).0, 200);
    fx.inbox.wait("asking", 5, turn_of("a1", "asking"));
    // Hộp hỏi vẽ lại / hook bắn lần nữa: vẫn là một lần hỏi.
    assert_eq!(fx.hook("a1", ask).0, 200);
    // Mũi tên, focus vào ra không phải câu trả lời.
    fx.write("a1", "\x1b[I");
    fx.inbox.quiet("turn event before the answer", 700, is_turn);

    fx.write("a1", "y\r");
    fx.output_until("a1", "carrying on");
    let t = fx.inbox.wait("resumed", 5, turn_of("a1", "resumed"));
    assert_eq!(t.as_object().unwrap().len(), 4, "{t}");

    assert_eq!(fx.hook("a1", json!({ "hook_event_name": "Stop", "last_assistant_message": "ok" })).0, 200);
    assert_eq!(fx.inbox.wait("done", 5, turn_of("a1", "done"))["lastMessage"], "ok");
    fx.inbox.quiet("more turn events", 300, is_turn);
}

#[test]
fn codex_asking_from_the_pty_then_resumed() {
    let mut fx = Fx::new("ask-pty", Some("ask"));
    fx.start(json!({ "nodeId": "c1", "agent": "codex", "cwd": fx.work(), "sessionId": "019a0000-aaaa-7bbb-8ccc-dddddddddddd" }));
    fx.inbox.wait("asking", 10, turn_of("c1", "asking"));
    fx.write("c1", "y\r");
    fx.output_until("c1", "command finished");
    fx.inbox.wait("resumed", 5, turn_of("c1", "resumed"));
    fx.inbox.quiet("more turn events", 300, is_turn);
}

#[test]
fn auto_accept_answers_instead_of_asking() {
    let mut fx = Fx::new("auto", Some("ask"));
    fx.start(json!({ "nodeId": "c1", "agent": "codex", "cwd": fx.work(), "sessionId": "019a0000-aaaa-7bbb-8ccc-eeeeeeeeeeee", "autoAccept": true }));
    assert_eq!(fx.inbox.wait("auto-accept", 10, |v| v["ev"] == "auto-accept"), json!({ "ev": "auto-accept", "nodeId": "c1", "count": 1 }));
    assert_eq!(fx.call("pty-peek", json!({ "nodeId": "c1" }))["autoAccept"], true);
    fx.output_until("c1", "command finished");
    fx.inbox.quiet("turn event", 300, is_turn);
    assert_eq!(fx.call("pty-auto", json!({ "nodeId": "c1", "on": false })), json!(true));
    assert_eq!(fx.call("pty-peek", json!({ "nodeId": "c1" }))["autoAccept"], false);
    assert_eq!(fx.call("pty-auto", json!({ "nodeId": "nope", "on": true })), json!(false));
}

#[test]
fn fallback_done_when_no_hook_reports() {
    let mut fx = Fx::new("fallback", Some("cat"));
    let r = fx.start(json!({ "nodeId": "f1", "agent": "claude", "cwd": fx.work() }));
    let sid = r["sessionId"].as_str().unwrap().to_string();
    fx.output_until("f1", "fake agent ready");
    write_claude_transcript(&fx, &sid);
    let t = fx.inbox.wait("fallback done", 20, turn_of("f1", "done"));
    assert_eq!((&t["fallback"], &t["sessionId"], &t["lastMessage"]), (&json!(true), &json!(sid), &json!("All done.")));

    let read = fx.call("chat-read", json!({ "nodeId": "f1", "agent": "claude", "sessionId": "", "offset": 0 }));
    assert_eq!(read["sessionId"], sid.as_str());
    assert_eq!(read["messages"].as_array().unwrap().len(), 2, "{read}");
    // Cùng bản ghi đó không báo lần hai.
    fx.inbox.quiet("second done", 2500, is_turn);
}

// ─── Lệnh con của tệp chạy ──────────────────────────────────────────────────

const BIN: &str = env!("CARGO_BIN_EXE_menorah-agentd");

// (mã thoát, stdout, thời gian chạy). stdin None = để ngỏ, không đóng.
fn run_bin(home: &Path, args: &[&str], envs: &[(&str, &str)], stdin: Option<&str>) -> (i32, String, Duration) {
    let started = Instant::now();
    let mut child = Command::new(BIN).args(args).env_clear().env("HOME", home).envs(envs.iter().copied()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut pipe = child.stdin.take().unwrap();
    let held = match stdin {
        Some(text) => {
            pipe.write_all(text.as_bytes()).unwrap();
            drop(pipe);
            None
        }
        None => Some(pipe),
    };
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    let code = child.wait().unwrap().code().unwrap_or(-1);
    drop(held);
    (code, out, started.elapsed())
}

#[test]
fn hook_subcommand_posts_to_the_gate() {
    let mut fx = Fx::new("hook-cmd", None);
    let (url, token) = (format!("http://127.0.0.1:{}", fx.port()), fx.token());
    let home = fx.root.join("home");
    let stop = json!({ "hook_event_name": "Stop", "session_id": "s-9", "last_assistant_message": "Xong rồi — đã sửa." }).to_string();
    let env = |node: &'static str, token: &str, url: &str| -> Vec<(&'static str, String)> { vec![("MENORAH_NODE_ID", node.to_string()), ("MENORAH_CTX_TOKEN", token.to_string()), ("MENORAH_CTX_URL", url.to_string())] };
    let run = |e: &[(&'static str, String)], stdin: Option<&str>| {
        let e: Vec<(&str, &str)> = e.iter().map(|(k, v)| (*k, v.as_str())).collect();
        run_bin(&home, &["hook"], &e, stdin)
    };

    // Không ở trong phiên GitMenorah: không làm gì, kể cả khi stdin không bao giờ đóng.
    let (code, out, took) = run(&env("n1", &token, &url)[1..], None);
    assert_eq!((code, out.as_str()), (0, ""));
    assert!(took < Duration::from_secs(2), "no stdin read without MENORAH_NODE_ID ({took:?})");
    // Token sai, cổng chết, cổng không phải 127.0.0.1, payload hỏng: vẫn thoát 0, không in gì.
    let dead = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    for e in [env("n1", "wrong", &url), env("n1", &token, &format!("http://127.0.0.1:{dead}")), env("n1", &token, "http://192.0.2.1:80"), env("n1", &token, "")] {
        let (code, out, took) = run(&e, Some(&stop));
        assert_eq!((code, out.as_str()), (0, ""), "{e:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
    assert_eq!(run(&env("n1", &token, &url), Some("not json")).0, 0);
    // stdin để ngỏ: bỏ cuộc sau hạn chờ, không treo Claude.
    let (code, out, took) = run(&env("n1", &token, &url), None);
    assert_eq!((code, out.as_str()), (0, ""));
    assert!(took < Duration::from_secs(8), "{took:?}");
    fx.inbox.quiet("turn event", 200, is_turn);

    let (code, out, _) = run(&env("node one", &token, &url), Some(&stop));
    assert_eq!((code, out.as_str()), (0, ""));
    let mut t = fx.inbox.wait("turn from the hook subcommand", 5, is_turn);
    t.as_object_mut().unwrap().remove("at");
    assert_eq!(t, json!({ "ev": "turn", "nodeId": "node one", "event": "done", "sessionId": "s-9", "lastMessage": "Xong rồi — đã sửa." }));
    fx.inbox.quiet("another turn event", 200, is_turn);
}

#[test]
fn codex_notify_subcommand_posts_and_chains() {
    let mut fx = Fx::new("notify-cmd", None);
    let (url, token) = (format!("http://127.0.0.1:{}", fx.port()), fx.token());
    let home = fx.root.join("home");
    let codex_home = fx.root.join("codex home");
    std::fs::create_dir_all(&codex_home).unwrap();
    let (chain, chained) = (fx.root.join("chain.sh"), fx.root.join("chained.json"));
    // Người dùng đã có notify riêng: lệnh của ta đè nó bằng -c nên phải gọi tiếp.
    std::fs::write(
        codex_home.join("config.toml"),
        format!("# codex\nmodel = \"gpt-5\"\nnotify = [\"/bin/sh\", '{}', \"--\"]\n\n[profiles.x]\nnotify = [\"/usr/bin/false\"]\n", s(&chain)),
    )
    .unwrap();
    // Chạy thành `sh chain.sh -- <payload>`: payload là $2.
    std::fs::write(&chain, format!("printf '%s' \"$2\" > '{0}.tmp' && mv '{0}.tmp' '{0}'\n", s(&chained))).unwrap();

    let payload = json!({ "type": "agent-turn-complete", "thread-id": "t1", "last-assistant-message": "it's \"done\"\nline 2" }).to_string();
    let envs = [("MENORAH_NODE_ID", "c1"), ("MENORAH_CTX_TOKEN", token.as_str()), ("MENORAH_CTX_URL", url.as_str()), ("CODEX_HOME", codex_home.to_str().unwrap())];
    let (code, out, _) = run_bin(&home, &["codex-notify", &payload], &envs, Some(""));
    assert_eq!((code, out.as_str()), (0, ""));
    let mut t = fx.inbox.wait("turn from codex-notify", 5, is_turn);
    t.as_object_mut().unwrap().remove("at");
    assert_eq!(t, json!({ "ev": "turn", "nodeId": "c1", "event": "done", "lastMessage": "it's \"done\"\nline 2" }));

    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_to_string(&chained).ok().as_deref() != Some(payload.as_str()) {
        assert!(Instant::now() < deadline, "the user's own notify command was not chained");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Ngoài GitMenorah (không có MENORAH_NODE_ID) vẫn gọi tiếp notify của người dùng, không gửi gì.
    std::fs::remove_file(&chained).unwrap();
    let (code, out, _) = run_bin(&home, &["codex-notify", "{\"type\":\"agent-turn-complete\"}"], &envs[3..], Some(""));
    assert_eq!((code, out.as_str()), (0, ""));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !chained.exists() {
        assert!(Instant::now() < deadline, "chain without MENORAH_NODE_ID");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Thiếu payload: không làm gì.
    assert_eq!(run_bin(&home, &["codex-notify"], &envs, Some("")).0, 0);
    fx.inbox.quiet("turn event", 300, is_turn);
}

// ─── Tệp chạy nói giao thức của bản Go ──────────────────────────────────────

struct Bin {
    child: Child,
    stdin: Option<ChildStdin>,
    inbox: Inbox,
}

impl Bin {
    fn spawn(root: &Path) -> Bin {
        let mut child = Command::new(BIN)
            .env_clear()
            .env("HOME", root.join("home"))
            .env("SHELL", "/bin/sh")
            .env("PATH", "/usr/bin:/bin")
            .env("MENORAH_AGENTD_STATE_DIR", root.join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                let v = serde_json::from_str(&line).unwrap_or_else(|_| json!({ "ev": "UNPARSEABLE", "line": line }));
                if tx.send(v).is_err() {
                    return;
                }
            }
        });
        Bin { stdin: child.stdin.take(), child, inbox: Inbox::new(rx) }
    }

    fn send(&mut self, line: &str) {
        let pipe = self.stdin.as_mut().unwrap();
        pipe.write_all(line.as_bytes()).unwrap();
        pipe.write_all(b"\n").unwrap();
        pipe.flush().unwrap();
    }

    fn reply(&mut self, id: i64) -> Value {
        self.inbox.wait(&format!("reply {id}"), 15, |v| v["id"] == id)
    }

    // Đóng stdin → agentd tắt mọi phiên rồi thoát 0.
    fn close(mut self) -> i32 {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st.code().unwrap_or(-1);
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("the binary did not exit after stdin closed");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn binary_speaks_the_json_lines_protocol() {
    let root = test_root("bin");
    let mut bin = Bin::spawn(&root);

    let ready = bin.inbox.wait("ready", 10, |_| true);
    assert_eq!(ready["ev"], "ready", "ready is the first line: {ready}");
    assert_eq!(ready["pid"], bin.child.id());
    assert_eq!(ready["limitsSupported"], true);
    let url = ready["ctx"]["url"].as_str().unwrap();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert_eq!(ready["ctx"]["token"].as_str().unwrap().len(), 48);

    bin.send(r#"{"id":1,"op":"status","a":["x"]}"#);
    assert_eq!(bin.reply(1), json!({ "id": 1, "result": { "x": "stopped" } }));
    bin.send(r#"{"id":2,"op":"nope","a":{}}"#);
    assert_eq!(bin.reply(2), json!({ "id": 2, "error": "unknown op: nope" }));
    bin.send(r#"{"id":3,"op":"init","a":{"binDir":"/tmp/menorah bin"}}"#);
    assert_eq!(bin.reply(3), json!({ "id": 3, "result": true }));
    // Dòng hỏng và op không có id: không có trả lời nào.
    bin.send("this is not json");
    bin.send(r#"{"op":"pty-write","a":{"nodeId":"x","data":"y"}}"#);
    bin.send(r#"{"op":"status","a":["x"]}"#);
    bin.send(r#"{"id":4,"op":"pty-peek","a":{"nodeId":"x"}}"#);
    assert_eq!(bin.reply(4), json!({ "id": 4, "error": "not running" }));
    bin.send(r#"{"id":5,"op":"chat-read","a":{"nodeId":"x","agent":"claude","sessionId":"s","offset":0}}"#);
    assert_eq!(bin.reply(5), json!({ "id": 5, "result": { "messages": [], "offset": 0, "missing": true, "sessionId": "s" } }));
    bin.send(r#"{"id":6,"op":"limits","a":null}"#);
    let limits = bin.reply(6);
    assert_eq!(limits["result"]["limits"], json!({ "cpu": 0, "ramMb": 0 }));
    assert_eq!(limits["result"]["supported"], true);
    assert!(limits["result"]["cores"].as_i64().unwrap() >= 1 && limits["result"]["totalMb"].as_f64().unwrap() > 0.0, "{limits}");
    assert!(bin.inbox.pending.is_empty(), "no stray lines: {:?}", bin.inbox.pending);

    let cwd = s(&root.join("work"));
    bin.send(&json!({ "id": 7, "op": "pty-start", "a": { "nodeId": "n1", "agent": "shell", "cwd": cwd, "cols": 80, "rows": 24 } }).to_string());
    assert_eq!(bin.reply(7), json!({ "id": 7, "result": { "buffer": "", "sessionId": "", "attached": false, "started": true } }));
    // Trả lời pty-start luôn đi trước dữ liệu của phiên mới.
    assert!(bin.inbox.pending.is_empty(), "lines before the pty-start reply: {:?}", bin.inbox.pending);

    bin.send(&json!({ "op": "pty-write", "a": { "nodeId": "n1", "data": "printf 'bin-%s\\n' ok; exit 3\r" } }).to_string());
    let mut text = String::new();
    while !text.contains("bin-ok") {
        let d = bin.inbox.wait("data", 15, |v| v["ev"] == "data");
        assert_eq!(d["nodeId"], "n1");
        text.push_str(d["data"].as_str().unwrap());
        assert_eq!(d["end"].as_i64().unwrap() as usize, text.len());
    }
    assert_eq!(bin.inbox.wait("exit", 15, |v| v["ev"] == "exit"), json!({ "ev": "exit", "nodeId": "n1", "code": 3 }));

    // Phiên còn sống lúc stdin đóng: bị tắt, tiến trình thoát 0.
    bin.send(&json!({ "id": 8, "op": "pty-start", "a": { "nodeId": "n2", "agent": "shell", "cwd": cwd } }).to_string());
    assert_eq!(bin.reply(8)["result"]["started"], true);
    bin.send(r#"{"op":"pty-write","a":{"nodeId":"n2","data":"echo $$ > shell.pid\r"}}"#);
    let pid_file = root.join("work/shell.pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    let pid: i32 = loop {
        if let Some(p) = std::fs::read_to_string(&pid_file).ok().and_then(|t| t.trim().parse().ok()) {
            break p;
        }
        assert!(Instant::now() < deadline, "the shell never wrote its pid");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(bin.close(), 0);
    // Shell của phiên không bị bỏ lại mồ côi.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().unwrap().success() {
        assert!(Instant::now() < deadline, "the session's shell (pid {pid}) outlived the binary");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ─── Op lặt vặt ─────────────────────────────────────────────────────────────

#[test]
fn limits_and_small_ops() {
    let fx = Fx::new("ops", None);
    assert_eq!(fx.agentd.ready()["limitsSupported"], true);
    assert_eq!(fx.token().len(), 48);

    let l = fx.call("limits", Value::Null);
    let keys: Vec<&str> = l.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["cores", "limits", "supported", "totalMb", "usage"]);
    assert_eq!(l["limits"], json!({ "cpu": 0, "ramMb": 0 }));
    let set = fx.call("limits-set", json!({ "cpu": 1.5, "ramMb": 2048 }));
    assert_eq!(set["limits"], json!({ "cpu": 1.5, "ramMb": 2048 }));
    assert_eq!(fx.call("limits-set", json!({ "cpu": -1, "ramMb": null }))["limits"], json!({ "cpu": 0, "ramMb": 0 }));

    assert_eq!(fx.call("init", json!({ "binDir": "/somewhere/bin" })), json!(true));
    assert_eq!(fx.call("pty-kill", json!({ "nodeIds": [] })), json!(true));
    assert_eq!(fx.call("pty-write", json!({ "nodeId": "nope", "data": "x" })), Value::Null);
    assert_eq!(fx.call("pty-resize", json!({ "nodeId": "nope", "Cols": 10, "Rows": 10 })), Value::Null);
    assert_eq!(fx.call("chat-read", json!({ "nodeId": "n", "agent": "codex", "sessionId": "s" })), json!({ "messages": [], "offset": 0, "missing": true, "sessionId": "s" }));
    assert_eq!(fx.call("subagent-read", json!({ "nodeId": "n", "sessionId": "s", "agentId": "a1" })), json!({ "messages": [], "offset": 0, "missing": true, "sessionId": "a1" }));
    assert_eq!(fx.err("nope", Value::Null), "unknown op: nope");
    assert!(fx.err("status", json!({ "not": "a list" })).starts_with("json: "));

    // Gọi được từ nhiều luồng cùng lúc.
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let a = fx.agentd.clone();
            std::thread::spawn(move || a.call("status", json!([format!("t{i}")])).unwrap())
        })
        .collect();
    for (i, h) in handles.into_iter().enumerate() {
        assert_eq!(h.join().unwrap(), json!({ format!("t{i}"): "stopped" }));
    }

    fx.agentd.shutdown();
    fx.agentd.shutdown();
    assert_eq!(fx.err("status", json!(["x"])), "agentd has shut down");
    // Cổng đã dừng: không còn nhận kết nối (hoặc đóng ngay).
    let gone = TcpStream::connect(("127.0.0.1", fx.port())).map(|mut c| {
        let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = c.write_all(b"POST /ctx HTTP/1.1\r\ncontent-length: 0\r\n\r\n");
        let mut b = String::new();
        let _ = c.read_to_string(&mut b);
        b.is_empty()
    });
    assert!(gone.unwrap_or(true), "the gate still answers after shutdown");
}

// ─── Status line: model, context, hạn mức ───────────────────────────────────

fn session_settings(fx: &Fx, node: &str) -> PathBuf {
    fx.root.join(format!("state dir/claude-settings-{node}.json"))
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
}

#[test]
fn status_line_feed_is_added_unless_there_is_one() {
    let mut fx = Fx::new("status-settings", Some("cat"));
    let ours = json!({ "type": "command", "command": format!("\"{}\" statusline", s(&fx.root.join("hook dir/menorah-agentd"))) });

    // Chỉ status: tệp có mỗi statusLine, prompt vẫn do agentd tự báo.
    fx.start(json!({ "nodeId": "a", "agent": "claude", "cwd": fx.work(), "status": true, "prompt": "go" }));
    assert_eq!(read_json(&session_settings(&fx, "a")), json!({ "statusLine": ours }));
    fx.inbox.wait("prompt turn", 5, turn_of("a", "prompt"));

    fx.start(json!({ "nodeId": "b", "agent": "claude", "cwd": fx.work(), "status": true, "hooks": true }));
    let j = read_json(&session_settings(&fx, "b"));
    assert_eq!(j["statusLine"], ours);
    assert_eq!(j["hooks"].as_object().unwrap().len(), 5);

    // Người gọi có sẵn status line thì giữ của họ.
    let own = json!({ "type": "command", "command": "mine" });
    let base = fx.root.join("base.json");
    std::fs::write(&base, json!({ "statusLine": own }).to_string()).unwrap();
    fx.start(json!({ "nodeId": "c", "agent": "claude", "cwd": fx.work(), "status": true, "hooks": true, "settings": s(&base) }));
    assert_eq!(read_json(&session_settings(&fx, "c"))["statusLine"], own);

    // Codex và shell không có status line.
    fx.start(json!({ "nodeId": "d", "agent": "codex", "cwd": fx.work(), "status": true }));
    assert!(!session_settings(&fx, "d").exists());

    // Người dùng tự đặt, ở dự án hay ở máy: `--settings` không được đè.
    let project = fx.root.join("work/.claude");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("settings.local.json"), json!({ "statusLine": own }).to_string()).unwrap();
    fx.start(json!({ "nodeId": "e", "agent": "claude", "cwd": fx.work(), "status": true, "hooks": true }));
    assert!(read_json(&session_settings(&fx, "e")).get("statusLine").is_none());
    std::fs::remove_dir_all(&project).unwrap();
    let user = fx.root.join("home/.claude");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(user.join("settings.json"), json!({ "statusLine": own }).to_string()).unwrap();
    fx.start(json!({ "nodeId": "f", "agent": "claude", "cwd": fx.work(), "status": true, "hooks": true }));
    assert!(read_json(&session_settings(&fx, "f")).get("statusLine").is_none());
}

#[test]
fn status_reports_become_events() {
    let mut fx = Fx::new("status-events", Some("cat"));
    for n in ["x", "y"] {
        fx.start(json!({ "nodeId": n, "agent": "claude", "cwd": fx.work(), "status": true }));
    }
    assert_eq!(fx.call("session-status", Value::Null), json!({ "nodes": {}, "limits": {} }));
    let body = |used: i64, five: f64| {
        json!({
            "model": { "id": "claude-opus-5-6", "display_name": "Opus 5.6" }, "thinking": { "enabled": false },
            "context_window": { "context_window_size": 200000, "current_usage": { "input_tokens": used } },
            "rate_limits": { "five_hour": { "used_percentage": five, "resets_at": 1796044800 }, "seven_day": { "used_percentage": 52, "resets_at": 1796400000 } },
        })
        .to_string()
    };
    let is_status = |v: &Value| v["ev"] == "status";
    assert_eq!(fx.post("/hook?node=x&src=statusline", &body(100, 30.0)).0, 200);
    let e = fx.inbox.wait("status", 5, is_status);
    assert_eq!(e["nodeId"], "x");
    assert_eq!(e["info"], json!({ "model": "Opus 5.6", "modelId": "claude-opus-5-6", "thinking": false, "ctxUsed": 100, "ctxMax": 200000 }));
    assert_eq!(e["limits"]["fiveHour"], json!({ "pct": 30.0, "resetsAt": 1796044800000i64 }));
    assert!(e["limits"]["at"].as_i64().unwrap() > 0);

    // Cùng số liệu, hay node không có phiên: không phát gì.
    fx.post("/hook?node=x&src=statusline", &body(100, 30.0));
    fx.post("/hook?node=ghost&src=statusline", &body(1, 99.0));
    fx.inbox.quiet("status", 400, is_status);

    // y trả lời sau; x vẽ lại với hạn mức cũ của nó: số của y còn nguyên.
    fx.post("/hook?node=y&src=statusline", &body(7, 39.0));
    fx.inbox.wait("status of y", 5, is_status);
    fx.post("/hook?node=x&src=statusline", &body(200, 30.0));
    assert_eq!(fx.inbox.wait("status of x", 5, is_status)["limits"]["fiveHour"]["pct"], 39.0);

    let all = fx.call("session-status", Value::Null);
    assert_eq!((&all["nodes"]["x"]["ctxUsed"], &all["nodes"]["y"]["ctxUsed"]), (&json!(200), &json!(7)));
    assert_eq!(all["limits"]["fiveHour"]["pct"], 39.0);
    // Không phải hook: không có sự kiện lượt nào.
    fx.inbox.quiet("turn event", 200, is_turn);
}

// Lệnh Claude Code gọi: gửi payload về cổng và không in gì (in ra là thành một dòng trong console).
#[test]
fn statusline_subcommand_is_silent() {
    let mut fx = Fx::new("status-cmd", Some("cat"));
    fx.start(json!({ "nodeId": "x", "agent": "claude", "cwd": fx.work(), "status": true }));
    let (url, token, home) = (format!("http://127.0.0.1:{}", fx.port()), fx.token(), fx.root.join("home"));
    let envs = [("MENORAH_NODE_ID", "x"), ("MENORAH_CTX_TOKEN", token.as_str()), ("MENORAH_CTX_URL", url.as_str())];
    let body = json!({ "model": { "display_name": "Opus 5.6" }, "context_window": { "context_window_size": 200000 } }).to_string();
    let (code, out, _) = run_bin(&home, &["statusline"], &envs, Some(&body));
    assert_eq!((code, out.as_str()), (0, ""));
    let e = fx.inbox.wait("status", 5, |v| v["ev"] == "status");
    assert_eq!(e["info"], json!({ "model": "Opus 5.6", "ctxMax": 200000 }));
    // Ngoài GitMenorah: im lặng, không lỗi.
    let (code, out, _) = run_bin(&home, &["statusline"], &[], Some(&body));
    assert_eq!((code, out.as_str()), (0, ""));
}
