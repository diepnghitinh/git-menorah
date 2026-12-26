// Model, context và hạn mức của từng phiên Claude Code.
//
// Claude Code gọi lệnh `statusLine` sau mỗi phản hồi và đưa các con số chính thức vào stdin.
// Tệp settings của phiên trỏ nó về `"<menorah-agentd>" statusline` (hooks.rs): lệnh đó gửi payload
// về cổng `/hook?src=statusline` rồi thoát, không in gì, nên console không có thêm dòng nào.
// Không đọc token đăng nhập, không gọi API nào.

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::jsutil::now_ms_i;
use crate::{lock, Inner};

// Báo cáo gần nhất của một phiên.
#[derive(Default)]
pub(crate) struct SessStatus {
    info: Value,   // {model, modelId, ctxUsed, ctxMax, effort, thinking}
    limits: Value, // hạn mức phiên này báo lần trước
}

fn positive(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite() && *n > 0.0)
}

// Số token của request gần nhất — cùng cách tính với transcript. Đầu phiên và ngay sau /compact
// thì chưa có. Không dùng `used_percentage`: nó tính theo ngưỡng auto-compact, không theo cỡ context.
fn ctx_used(c: &Value) -> Option<f64> {
    let u = &c["current_usage"];
    let n: f64 = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].iter().filter_map(|k| u[*k].as_f64()).sum();
    (n > 0.0).then_some(n)
}

fn parse_info(m: &Map<String, Value>) -> Value {
    let get = |k: &str| m.get(k).unwrap_or(&Value::Null);
    let mut o = Map::new();
    for (k, v) in [("model", &get("model")["display_name"]), ("modelId", &get("model")["id"]), ("effort", &get("effort")["level"])] {
        if let Some(t) = v.as_str().filter(|t| !t.is_empty()) {
            o.insert(k.into(), json!(t));
        }
    }
    if let Some(on) = get("thinking")["enabled"].as_bool() {
        o.insert("thinking".into(), json!(on));
    }
    let c = get("context_window");
    if let Some(n) = ctx_used(c) {
        o.insert("ctxUsed".into(), json!(n as i64));
    }
    if let Some(n) = positive(&c["context_window_size"]) {
        o.insert("ctxMax".into(), json!(n as i64));
    }
    Value::Object(o)
}

// {fiveHour?, week?}: phần trăm đã dùng + lúc đặt lại (ms). Router / API key không có mục này.
fn parse_limits(m: &Map<String, Value>) -> Map<String, Value> {
    let r = m.get("rate_limits").unwrap_or(&Value::Null);
    let mut o = Map::new();
    for (k, from) in [("fiveHour", "five_hour"), ("week", "seven_day")] {
        if let (Some(pct), Some(at)) = (r[from]["used_percentage"].as_f64(), positive(&r[from]["resets_at"])) {
            o.insert(k.into(), json!({ "pct": pct.clamp(0.0, 100.0), "resetsAt": (at * 1000.0) as i64 }));
        }
    }
    o
}

// Người dùng tự đặt status line thì để nguyên của họ: `--settings` của ta sẽ đè mất nó.
pub(crate) fn user_has_status_line(config_dir: &Path, cwd: &Path) -> bool {
    let project = cwd.join(".claude");
    [config_dir.join("settings.json"), project.join("settings.json"), project.join("settings.local.json")]
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .filter_map(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
        .any(|j| j["statusLine"].is_object())
}

impl Inner {
    pub(crate) fn on_status(&self, node: &str, m: &Map<String, Value>) {
        let Some(s) = self.get_session(node) else { return };
        let (info, limits) = (parse_info(m), parse_limits(m));
        {
            let mut st = lock(&s.status);
            let next = Value::Object(limits.clone());
            // Hạn mức là của cả tài khoản, nên lấy của phiên vừa có phản hồi mới nhất. Phiên đứng yên
            // cũng gọi lại lệnh này (đổi chế độ quyền…) với số cũ của nó: số không đổi thì bỏ qua.
            let fresh = !limits.is_empty() && st.limits != next;
            if st.info == info && !fresh {
                return;
            }
            st.info = info;
            if fresh {
                st.limits = next;
                let mut all = lock(&self.account_limits);
                all.extend(limits);
                all.insert("at".into(), json!(now_ms_i()));
            }
        }
        self.emit("status", self.status_of(node));
    }

    fn status_of(&self, node: &str) -> Value {
        let info = self.get_session(node).map(|s| lock(&s.status).info.clone()).unwrap_or(Value::Null);
        json!({ "nodeId": node, "info": info, "limits": Value::Object(lock(&self.account_limits).clone()) })
    }

    // {nodes: {<nodeId>: info}, limits} — cho cửa sổ vừa mở; sau đó nghe sự kiện `status`.
    pub(crate) fn status_all(&self) -> Value {
        let list: Vec<_> = lock(&self.sessions).values().cloned().collect();
        let nodes: Map<String, Value> = list
            .iter()
            .filter_map(|s| {
                let info = lock(&s.status).info.clone();
                info.is_object().then(|| (s.node_id.clone(), info))
            })
            .collect();
        json!({ "nodes": nodes, "limits": Value::Object(lock(&self.account_limits).clone()) })
    }

    // (đã dùng, cỡ context) Claude Code tự báo — chính xác hơn số đoán từ transcript.
    pub(crate) fn reported_ctx(&self, node: &str) -> (Option<f64>, Option<f64>) {
        let Some(s) = self.get_session(node) else { return (None, None) };
        let st = lock(&s.status);
        (st.info["ctxUsed"].as_f64(), st.info["ctxMax"].as_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn payload_to_info() {
        let m = obj(json!({
            "model": { "id": "claude-opus-5-6", "display_name": "Opus 5.6" },
            "context_window": { "context_window_size": 200000, "used_percentage": 70,
                "current_usage": { "input_tokens": 9, "output_tokens": 500, "cache_creation_input_tokens": 940, "cache_read_input_tokens": 115000 } },
            "effort": { "level": "high" }, "thinking": { "enabled": false },
            "rate_limits": { "five_hour": { "used_percentage": 39, "resets_at": 1796044800 }, "seven_day": { "used_percentage": 52.4, "resets_at": 1796400000 } },
        }));
        assert_eq!(parse_info(&m), json!({ "model": "Opus 5.6", "modelId": "claude-opus-5-6", "ctxUsed": 115949, "ctxMax": 200000, "effort": "high", "thinking": false }));
        assert_eq!(
            Value::Object(parse_limits(&m)),
            json!({ "fiveHour": { "pct": 39.0, "resetsAt": 1796044800000i64 }, "week": { "pct": 52.4, "resetsAt": 1796400000000i64 } })
        );
    }

    // Đầu phiên: current_usage null, chưa có rate_limits.
    #[test]
    fn missing_fields_are_left_out() {
        let m = obj(json!({ "model": { "display_name": "Fable 5.2" }, "context_window": { "context_window_size": 200000, "current_usage": null }, "rate_limits": null }));
        assert_eq!(parse_info(&m), json!({ "model": "Fable 5.2", "ctxMax": 200000 }));
        assert!(parse_limits(&m).is_empty());
        assert_eq!(parse_info(&Map::new()), json!({}));
        assert!(parse_limits(&obj(json!({ "rate_limits": { "five_hour": { "used_percentage": 5 } } }))).is_empty(), "no reset time");
    }
}
