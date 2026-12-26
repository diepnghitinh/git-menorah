// Sự kiện lượt của agent (doc 05 §4): `turn {nodeId, event, at, lastMessage?, sessionId?, fallback?}`.
//
//   prompt   người dùng gửi prompt (hook UserPromptSubmit; hoặc prompt đầu lúc mở phiên)
//   asking   agent chờ người dùng trả lời (hook Notification; Codex: hộp hỏi nhận ra trên PTY)
//   resumed  người dùng đã trả lời, PTY chạy tiếp (asking → working)
//   done     xong lượt (hook Stop / Codex agent-turn-complete; hoặc dự phòng, kèm fallback: true)
//   error    lượt hỏng (hook StopFailure)
//   end      phiên Claude kết thúc (hook SessionEnd)
//
// Dự phòng khi phiên chưa từng thấy hook nào (settings không nạp hook, Codex không gọi notify):
// bản ghi cuối của transcript là lời assistant, không có tool đang chờ, và PTY im ≥ 3 giây.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::autoaccept::{pending_prompt, trim_tail};
use crate::jsutil::{clip, now_ms_i, parse_json};
use crate::session::Session;
use crate::transcript::{claude_messages, parser_for, tail_lines, ClaudeLine, Message};
use crate::{lock, Inner};

const QUIET_MS: i64 = 3000; // PTY im chừng này mới xét dự phòng
const LOOKUP_EVERY_MS: i64 = 5000; // chưa thấy transcript: dò lại thưa thôi (quét thư mục)
const AUTO_GRACE_MS: i64 = 5000; // auto-accept vừa trả lời: hook "asking" tới muộn thì bỏ
const TAIL_WINDOW: u64 = 256 * 1024;
const LAST_MESSAGE_MAX: usize = 8000;

// Chuỗi điều khiển terminal gửi lên (mũi tên, focus vào / ra, chuột, trả lời truy vấn) không
// phải câu trả lời của người dùng.
static CONTROL_SEQ_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1bO[ -~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1bP[^\x1b]*\x1b\\").unwrap());

pub(crate) struct TurnState {
    hooks_seen: bool,       // đã nhận hook / notify của phiên này → thôi dự phòng
    asking: bool,           // đang chờ người dùng trả lời
    answered: bool,         // đã có phím trả lời từ lúc asking
    tail: String,           // đuôi output đã bỏ ANSI, để nhận ra hộp hỏi
    done_sig: u64,          // bản ghi transcript đã báo done (vị trí dòng + 1)
    base: u64,              // cỡ transcript lúc mở phiên — bản ghi trước mốc này là của lần chạy trước
    file: Option<PathBuf>,  // transcript của phiên, tìm thấy rồi thì nhớ
    checked_size: u64,      // cỡ transcript lần xét gần nhất
    last_lookup: i64,
    auto_at: i64, // lúc auto-accept trả lời gần nhất
}

impl TurnState {
    pub(crate) fn new(base: u64) -> Self {
        TurnState { hooks_seen: false, asking: false, answered: false, tail: String::new(), done_sig: 0, base, file: None, checked_size: 0, last_lookup: 0, auto_at: 0 }
    }
}

fn str_field<'a>(m: &'a Map<String, Value>, k: &str) -> &'a str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
}

// Payload hook → tên sự kiện lượt (None = không quan tâm).
fn hook_event(src: &str, m: &Map<String, Value>) -> Option<&'static str> {
    if src == "codex-notify" {
        return (str_field(m, "type") == "agent-turn-complete").then_some("done");
    }
    match str_field(m, "hook_event_name") {
        "UserPromptSubmit" => Some("prompt"),
        "Notification" => {
            // Matcher trong settings đã lọc; có notification_type thì lọc lại cho chắc.
            let t = str_field(m, "notification_type");
            (t.is_empty() || crate::hooks::ASK_MATCHER.split('|').any(|x| x == t)).then_some("asking")
        }
        "Stop" => Some("done"),
        "StopFailure" => Some("error"),
        "SessionEnd" => Some("end"),
        _ => None,
    }
}

impl Inner {
    pub(crate) fn emit_turn(&self, node_id: &str, event: &str, extra: Value) {
        let mut m = match extra {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        m.insert("nodeId".into(), json!(node_id));
        m.insert("event".into(), json!(event));
        m.insert("at".into(), json!(now_ms_i()));
        self.emit("turn", Value::Object(m));
    }

    // Cổng `/hook`. false = payload không đọc được (400).
    pub(crate) fn on_hook(&self, node: &str, src: &str, body: &[u8]) -> bool {
        let Some(Value::Object(m)) = parse_json::<Value>(body) else { return false };
        if node.is_empty() {
            return false;
        }
        if src == "statusline" {
            self.on_status(node, &m);
            return true;
        }
        let Some(event) = hook_event(src, &m) else { return true };
        let mut extra = Map::new();
        let last = str_field(&m, if src == "codex-notify" { "last-assistant-message" } else { "last_assistant_message" });
        if !last.is_empty() && matches!(event, "done" | "error") {
            extra.insert("lastMessage".into(), json!(clip(last, LAST_MESSAGE_MAX)));
        }
        let sid = str_field(&m, "session_id");
        if !sid.is_empty() {
            extra.insert("sessionId".into(), json!(sid));
        }
        // Phiên đã thoát (SessionEnd tới sau exit) thì vẫn báo, chỉ không còn trạng thái để giữ.
        if let Some(s) = self.get_session(node).filter(|s| s.is_agent()) {
            let auto_on = s.auto_accept_on();
            let mut t = lock(&s.turn);
            t.hooks_seen = true;
            match event {
                "asking" => {
                    // Auto-accept đang tự trả lời hộp này: không làm phiền người dùng.
                    if auto_on && (pending_prompt(&t.tail) || now_ms_i() - t.auto_at < AUTO_GRACE_MS) {
                        return true;
                    }
                    if t.asking && !t.answered {
                        return true;
                    }
                    (t.asking, t.answered) = (true, false);
                }
                _ => (t.asking, t.answered) = (false, false),
            }
        }
        self.emit_turn(node, event, Value::Object(extra));
        true
    }

    // Dự phòng "done" cho phiên chưa thấy hook nào. Gọi mỗi giây.
    fn fallback_tick(&self) {
        for s in self.live_sessions() {
            if !s.is_agent() {
                continue;
            }
            let now = now_ms_i();
            let last_out = s.last_out.load(Ordering::SeqCst);
            if last_out == 0 || now - last_out < QUIET_MS {
                continue;
            }
            let sid = lock(&s.st).session_id.clone();
            if sid.is_empty() {
                continue;
            }
            let (file, base, done_sig) = {
                let mut t = lock(&s.turn);
                if t.hooks_seen || t.asking {
                    continue;
                }
                if t.file.is_none() {
                    if now - t.last_lookup < LOOKUP_EVERY_MS {
                        continue;
                    }
                    t.last_lookup = now;
                    t.file = self.transcript_file(&s.agent, &sid);
                }
                let Some(file) = t.file.clone() else { continue };
                let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
                if size == t.checked_size {
                    continue;
                }
                t.checked_size = size;
                (file, t.base, t.done_sig)
            };
            let Some((sig, text)) = finished_turn(&file, &s.agent, base) else { continue };
            if sig == done_sig {
                continue;
            }
            {
                let mut t = lock(&s.turn);
                // Hook tới trong lúc đọc tệp thì hook đã báo rồi.
                if t.hooks_seen {
                    continue;
                }
                t.done_sig = sig;
            }
            let mut extra = Map::new();
            extra.insert("fallback".into(), json!(true));
            extra.insert("sessionId".into(), json!(sid));
            if !text.is_empty() {
                extra.insert("lastMessage".into(), json!(clip(&text, LAST_MESSAGE_MAX)));
            }
            self.emit_turn(&s.node_id, "done", Value::Object(extra));
        }
    }
}

// Bản ghi cuối có nội dung của transcript là lời assistant và không có tool đang chờ →
// (chữ ký bản ghi, lời đó).
fn finished_turn(file: &std::path::Path, agent: &str, base: u64) -> Option<(u64, String)> {
    let size = std::fs::metadata(file).ok()?.len();
    let (lines, _, _) = tail_lines(file, size, TAIL_WINDOW);
    for (at, line) in lines.iter().rev() {
        let (msgs, open_tool): (Vec<Message>, bool) = if agent == "codex" {
            (parser_for("codex")(line), false)
        } else {
            let Some(j) = parse_json::<ClaudeLine>(line) else { continue };
            if j.is_sidechain {
                continue;
            }
            let pending = j.typ != "assistant" || j.message.as_ref().is_some_and(|m| m.stop_reason == "tool_use");
            (claude_messages(&j), pending)
        };
        let Some(last) = msgs.last() else { continue };
        if open_tool || last.role != "assistant" || msgs.iter().any(|m| m.role == "tool") || *at < base {
            return None;
        }
        return Some((*at + 1, last.text.clone()));
    }
    None
}

impl Session {
    // Phím người dùng gõ vào phiên.
    pub(crate) fn turn_input(&self, data: &str) {
        if !self.is_agent() || CONTROL_SEQ_RE.replace_all(data, "").is_empty() {
            return;
        }
        let mut t = lock(&self.turn);
        if t.asking {
            t.answered = true;
        }
        // Hộp hỏi cũ còn trong đuôi sẽ bị nhận lại là hộp mới.
        t.tail.clear();
    }

    // Auto-accept vừa bấm Enter thay người dùng.
    pub(crate) fn turn_auto_answered(&self, now: i64) {
        let mut t = lock(&self.turn);
        t.auto_at = now;
        if t.asking {
            t.answered = true;
        }
        t.tail.clear();
    }

    // Mỗi đoạn output mới của PTY, đã bỏ ANSI. `counted` = không phải TUI vẽ lại sau phím gõ.
    pub(crate) fn turn_output(self: &Arc<Self>, inner: &Arc<Inner>, flat: &str, counted: bool) {
        if !self.is_agent() {
            return;
        }
        let auto_on = self.auto_accept_on();
        let event = {
            let mut t = lock(&self.turn);
            let mut tail = std::mem::take(&mut t.tail);
            tail.push_str(flat);
            t.tail = trim_tail(tail);
            if pending_prompt(&t.tail) {
                if t.asking {
                    // Trả lời xong lại hiện hộp hỏi kế: vẫn đang chờ, khỏi báo lại.
                    t.answered = false;
                    return;
                }
                // Claude có hook thì hook Notification báo; auto-accept thì tự trả lời.
                if auto_on || (self.agent != "codex" && t.hooks_seen) {
                    return;
                }
                (t.asking, t.answered) = (true, false);
                "asking"
            } else if t.asking && t.answered && counted {
                (t.asking, t.answered) = (false, false);
                "resumed"
            } else {
                return;
            }
        };
        inner.emit_turn(&self.node_id, event, json!({}));
    }
}

pub(crate) fn start_monitor(inner: &Arc<Inner>) {
    let inner = inner.clone();
    let _ = std::thread::Builder::new().name("agentd-turn".into()).spawn(move || {
        while !inner.quit.wait_timeout(Duration::from_secs(1)) {
            inner.fallback_tick();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn hook_payloads_map_to_turn_events() {
        let ev = |name: &str| hook_event("hook", &obj(json!({ "hook_event_name": name })));
        assert_eq!(ev("UserPromptSubmit"), Some("prompt"));
        assert_eq!(ev("Notification"), Some("asking"));
        assert_eq!(ev("Stop"), Some("done"));
        assert_eq!(ev("StopFailure"), Some("error"));
        assert_eq!(ev("SessionEnd"), Some("end"));
        assert_eq!(ev("PreToolUse"), None);
        assert_eq!(ev(""), None);
        let note = |t: &str| hook_event("hook", &obj(json!({ "hook_event_name": "Notification", "notification_type": t })));
        assert_eq!(note("permission_prompt"), Some("asking"));
        assert_eq!(note("elicitation_dialog"), Some("asking"));
        assert_eq!(note("agent_needs_input"), Some("asking"));
        assert_eq!(note("idle_prompt"), None);
        assert_eq!(hook_event("codex-notify", &obj(json!({ "type": "agent-turn-complete" }))), Some("done"));
        assert_eq!(hook_event("codex-notify", &obj(json!({ "type": "other" }))), None);
        // Payload Claude gửi nhầm qua cửa codex-notify thì không tính.
        assert_eq!(hook_event("codex-notify", &obj(json!({ "hook_event_name": "Stop" }))), None);
    }

    #[test]
    fn control_sequences_are_not_answers() {
        for s in ["\x1b[A", "\x1b[B\x1b[B", "\x1b[I", "\x1b[O", "\x1b[<0;12;5M", "\x1bOA", "\x1b]11;rgb:0000/0000/0000\x07", "\x1b[?1;2c", "\x1bP1$r0m\x1b\\"] {
            assert!(CONTROL_SEQ_RE.replace_all(s, "").is_empty(), "{s:?}");
        }
        for s in ["\r", "y", "1", "\x1b", "\x1b[200~yes\x1b[201~", " "] {
            assert!(!CONTROL_SEQ_RE.replace_all(s, "").is_empty(), "{s:?}");
        }
    }

    fn write_lines(name: &str, lines: &[&str]) -> PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp").join(format!("turn-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.jsonl");
        std::fs::write(&f, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        f
    }

    #[test]
    fn finished_turn_claude() {
        let user = r#"{"type":"user","message":{"role":"user","content":"hi"},"timestamp":"2026-01-01T00:00:00Z"}"#;
        let tool = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/a"}}]},"timestamp":"2026-01-01T00:00:01Z"}"#;
        let said = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"All done."}]},"timestamp":"2026-01-01T00:00:02Z"}"#;
        let side = r#"{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":[{"type":"text","text":"sub"}]}}"#;
        let meta = r#"{"type":"file-history-snapshot","snapshot":{}}"#;

        let f = write_lines("c1", &[user, tool, said, side, meta]);
        let at = (user.len() + 1 + tool.len() + 1) as u64;
        assert_eq!(finished_turn(&f, "claude", 0), Some((at + 1, "All done.".to_string())));
        // Bản ghi nằm trước mốc lúc mở phiên (resume): không phải lượt của lần chạy này.
        assert_eq!(finished_turn(&f, "claude", at + 1), None);

        assert_eq!(finished_turn(&write_lines("c2", &[user, tool]), "claude", 0), None);
        assert_eq!(finished_turn(&write_lines("c3", &[user, said, user]), "claude", 0), None);
        assert_eq!(finished_turn(&write_lines("c4", &[meta]), "claude", 0), None);
        assert_eq!(finished_turn(std::path::Path::new("/nonexistent/menorah/t.jsonl"), "claude", 0), None);
    }
}
