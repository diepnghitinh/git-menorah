// Auto-accept: node bật "Auto" thì agentd tự trả lời "Yes" cho hộp hỏi quyền của Claude Code /
// Codex ("Do you want to proceed?", "Would you like to run the following command?"…). Chạy ở
// agentd nên đóng cửa sổ, đổi tab vẫn tự chấp nhận.
//
// Cách nhận ra: bỏ mã ANSI khỏi đuôi output, tìm câu hỏi rồi "1. Yes" ở gần cuối màn hình. Lựa
// chọn 1 luôn được tô sẵn khi hộp hỏi vừa hiện, nên gửi Enter là chọn Yes — dùng chung cho cả
// hai CLI, khỏi phụ thuộc phím số.

use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::json;

use crate::jsutil::{keep_tail, now_ms_i};
use crate::session::Session;
use crate::{lock, logf, Inner};

const AUTO_TAIL_MAX: usize = 4096; // byte (đã bỏ ANSI) giữ lại để dò
const AUTO_NEAR_END: usize = 700; // "1. Yes" phải nằm trong đoạn cuối này — hộp hỏi cũ đã trôi qua thì thôi
const AUTO_DELAY: Duration = Duration::from_millis(250); // đợi TUI gắn xong bộ bắt phím
const AUTO_COOLDOWN: Duration = Duration::from_millis(1500); // một hộp hỏi vẽ lại nhiều lần chỉ trả lời một lần

// \s của RE2 là [\t\n\f\r ] (không có \v), \b theo ASCII — viết rõ ra cho khớp bản Go.
static ANSI_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[P^_][^\x1b]*\x1b\\|\x1b[@-Z\\-_]").unwrap());
static SPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\x00-\x20\x7f]+").unwrap());
static ASK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:Do you want to|Would you like to)[^?]{1,400}\?").unwrap());
static YES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:[❯›>▶][\t\n\x0c\r ]?)?1\.[\t\n\x0c\r ]?Yes(?-u:\b)").unwrap());

// Văn bản thuần của một đoạn output: mã ANSI (kể cả di chuyển con trỏ) thành dấu cách, gộp khoảng trắng.
pub(crate) fn flat_text(b: &[u8]) -> String {
    let s = String::from_utf8_lossy(b);
    let s = ANSI_RE.replace_all(&s, " ");
    SPACE_RE.replace_all(&s, " ").into_owned()
}

// Đuôi văn bản đang có một hộp hỏi quyền chờ trả lời không.
pub(crate) fn pending_prompt(tail: &str) -> bool {
    let Some(ask) = ASK_RE.find_iter(tail).last() else { return false };
    let Some(y) = YES_RE.find(&tail[ask.end()..]) else { return false };
    let end = ask.end() + y.end();
    tail.len() - end <= AUTO_NEAR_END && y.start() <= 2000
}

pub(crate) fn trim_tail(t: String) -> String {
    if t.len() <= AUTO_TAIL_MAX {
        return t;
    }
    // Đừng cắt giữa ký tự UTF-8.
    let mut i = t.len() - AUTO_TAIL_MAX;
    while !t.is_char_boundary(i) {
        i += 1;
    }
    t[i..].to_string()
}

pub(crate) struct AutoState {
    pub on: bool,
    pub tail: String,
    pub last: Option<Instant>,
}

impl Session {
    pub(crate) fn set_auto_accept(self: &Arc<Self>, inner: &Arc<Inner>, on: bool) {
        {
            let mut a = lock(&self.auto);
            a.on = on;
            a.tail.clear();
            if on {
                // Bật lúc hộp hỏi đang hiện: dò ngay trên đuôi bộ đệm.
                let flat = flat_text(keep_tail(&lock(&self.st).buf, 16 * 1024));
                a.tail = trim_tail(flat);
            }
        }
        if on {
            self.auto_check(inner, None);
        }
    }

    // Gọi với mỗi đoạn output mới từ PTY, đã bỏ ANSI (None = chỉ dò lại đuôi đang có).
    pub(crate) fn auto_check(self: &Arc<Self>, inner: &Arc<Inner>, flat: Option<&str>) {
        let mut a = lock(&self.auto);
        if !a.on {
            return;
        }
        if let Some(flat) = flat {
            let mut t = std::mem::take(&mut a.tail);
            t.push_str(flat);
            a.tail = trim_tail(t);
        }
        if a.last.is_some_and(|t| t.elapsed() < AUTO_COOLDOWN) || !pending_prompt(&a.tail) {
            return;
        }
        a.last = Some(Instant::now());
        a.tail.clear();
        drop(a);
        let (s, inner) = (self.clone(), inner.clone());
        let _ = std::thread::Builder::new().name("agentd-auto".into()).spawn(move || {
            if s.done.wait_timeout(AUTO_DELAY) || !lock(&s.auto).on {
                return;
            }
            if s.try_write(b"\r".to_vec()) {
                let count = s.auto_count.fetch_add(1, Ordering::SeqCst) + 1;
                s.turn_auto_answered(now_ms_i());
                logf(&format!("{}: auto-accepted a permission prompt", s.node_id));
                inner.emit("auto-accept", json!({ "nodeId": s.node_id, "count": count }));
            }
        });
    }

    pub(crate) fn auto_accept_on(&self) -> bool {
        lock(&self.auto).on
    }
}

impl Inner {
    // Cờ auto-accept trước khi phiên mở (node đang lưu cờ) hoặc trong lúc chạy.
    pub(crate) fn set_auto_accept(self: &Arc<Self>, node_id: &str, on: bool) -> bool {
        match self.get_session(node_id) {
            Some(s) => {
                s.set_auto_accept(self, on);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_prompt_cases() {
        let claude = "\x1b[2K\x1b[1G╭───╮\r\n│ Bash command\x1b[0m\r\n│   npm test\r\n│ Do you want to proceed?\r\n│ \x1b[36m❯\x1b[39m \x1b[36m1. Yes\x1b[39m\r\n│   2. Yes, and don't ask again for npm test commands\r\n│   3. No, and tell Claude what to do differently (esc)\r\n╰───╯";
        let codex = "Would you like to run the following command?\r\n  $ ls -la\r\n› 1. Yes, proceed (y)\r\n  2. Yes, and don't ask again for this command (p)\r\n  3. No, and tell Codex what to do differently (esc)";
        let scrolled = format!("{claude}\r\n{}", "⏺ Running tests… all good\r\n".repeat(60));
        let cases: [(&str, &str, bool); 6] = [
            ("claude bash", claude, true),
            ("claude edit", "Do you want to make this edit to \x1b[1mmain.go\x1b[22m?\r\n ❯ 1. Yes\r\n   2. Yes, allow all edits during this session (shift+tab)\r\n   3. No", true),
            ("codex", codex, true),
            ("plain chat", "Here is the plan. 1. Yes we can do it. Do you want me to continue", false),
            ("question without yes", "Do you want to proceed?\r\n ❯ 1. Option A\r\n 2. Option B", false),
            ("old prompt scrolled away", &scrolled, false),
        ];
        for (name, out, want) in cases {
            let flat = flat_text(out.as_bytes());
            assert_eq!(pending_prompt(&flat), want, "{name} (text {flat:?})");
        }
    }

    #[test]
    fn trim_tail_keeps_whole_chars() {
        let s = format!("{}à", "x".repeat(AUTO_TAIL_MAX));
        let t = trim_tail(format!("à{s}"));
        assert!(t.len() <= AUTO_TAIL_MAX && t.ends_with('à'));
        assert_eq!(flat_text(b"a\x1b[31m\x00 \tb"), "a b");
    }
}
