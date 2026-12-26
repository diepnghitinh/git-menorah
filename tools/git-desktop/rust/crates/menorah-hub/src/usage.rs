// Đọc usage trong luồng trả lời (SSE: message_start + message_delta; JSON: usage ở gốc) mà không giữ cả luồng.

use serde_json::Value;

use crate::js::{field, to_int32, truthy};

/// Token của một lượt, theo model đã trả lời.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    pub model: String,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

const JSON_MAX: usize = 4 << 20;

pub struct UsageTap {
    sse: bool,
    u: Usage,
    rest: Vec<u8>,
    json: Vec<u8>,
    too_big: bool,
}

impl UsageTap {
    pub fn new(content_type: &str) -> UsageTap {
        UsageTap { sse: content_type.contains("event-stream"), u: Usage::default(), rest: Vec::new(), json: Vec::new(), too_big: false }
    }

    fn take(&mut self, m: Option<&Value>) {
        if let Some(model) = field(m, "model").filter(|v| truthy(Some(v))).and_then(Value::as_str) {
            self.u.model = model.to_string();
        }
        let usage = field(m, "usage");
        let read = |key: &str, slot: &mut i64| {
            if let Some(v) = field(usage, key).filter(|v| !v.is_null()) {
                *slot = to_int32(Some(v));
            }
        };
        read("input_tokens", &mut self.u.input);
        read("output_tokens", &mut self.u.output);
        read("cache_read_input_tokens", &mut self.u.cache_read);
        read("cache_creation_input_tokens", &mut self.u.cache_write);
    }

    fn line(&mut self, l: &[u8]) {
        if !l.starts_with(b"data:") || !(contains(l, b"\"message_start\"") || contains(l, b"\"message_delta\"")) {
            return;
        }
        let Ok(ev) = serde_json::from_slice::<Value>(&l[5..]) else { return };
        match ev.get("type").and_then(Value::as_str) {
            Some("message_start") => self.take(ev.get("message")),
            Some("message_delta") => self.take(Some(&ev)),
            _ => {}
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        if !self.sse {
            if !self.too_big {
                self.json.extend_from_slice(chunk);
                if self.json.len() > JSON_MAX {
                    self.too_big = true;
                    self.json = Vec::new();
                }
            }
            return;
        }
        let mut start = 0;
        while let Some(i) = chunk[start..].iter().position(|b| *b == b'\n') {
            let end = start + i;
            if self.rest.is_empty() {
                self.line(&chunk[start..end]);
            } else {
                let mut l = std::mem::take(&mut self.rest);
                l.extend_from_slice(&chunk[start..end]);
                self.line(&l);
            }
            start = end + 1;
        }
        self.rest.extend_from_slice(&chunk[start..]);
    }

    pub fn result(&mut self) -> Usage {
        if !self.sse && !self.too_big {
            if let Ok(v) = serde_json::from_slice::<Value>(&self.json) {
                self.take(Some(&v));
            }
            self.json = Vec::new();
        }
        self.u.clone()
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSE: &str = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-5-5\",\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":7,\"output_tokens\":1}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"\\\"message_delta\\\" hi\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42}}\r\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    #[test]
    fn sse_whole_and_split() {
        let want = Usage { model: "claude-sonnet-5-5".into(), input: 12, output: 42, cache_read: 100, cache_write: 7 };
        let mut tap = UsageTap::new("text/event-stream; charset=utf-8");
        tap.push(SSE.as_bytes());
        assert_eq!(tap.result(), want);
        // Cắt ở mọi vị trí: kết quả không đổi.
        for cut in 1..SSE.len() {
            let mut tap = UsageTap::new("text/event-stream");
            tap.push(&SSE.as_bytes()[..cut]);
            tap.push(&SSE.as_bytes()[cut..]);
            assert_eq!(tap.result(), want, "cut at {cut}");
        }
    }

    #[test]
    fn json_body() {
        let mut tap = UsageTap::new("application/json");
        tap.push(br#"{"model":"claude-haiku-4-5","usage":{"input_tokens":3,"#);
        tap.push(br#""output_tokens":4,"cache_read_input_tokens":null}}"#);
        assert_eq!(tap.result(), Usage { model: "claude-haiku-4-5".into(), input: 3, output: 4, cache_read: 0, cache_write: 0 });
    }

    #[test]
    fn garbage_is_zero() {
        let mut tap = UsageTap::new("");
        tap.push(b"<html>");
        assert_eq!(tap.result(), Usage::default());
        let mut tap = UsageTap::new("application/json");
        tap.push(br#"{"type":"error","error":{"type":"x"}}"#);
        assert_eq!(tap.result(), Usage::default());
    }
}
