// Xếp đường đi của một lượt /v1/messages (theo route.ts của gateway) và các hàm đọc đề bài.

use serde_json::{json, Value};

use crate::catalog::{self, RouterDef, AGENT_TOOLS, MAIN_AGENT, PROMPT_HEAD, PROMPT_TAIL};
use crate::js::{as_record, field, head_utf16, js_string, js_string_or_empty, len_utf16, tail_utf16};

/// Ba header của Claude Code mà việc xếp đường đi đọc (đã trim, lấy giá trị đầu).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnHeaders {
    /// `x-claude-code-request-class`
    pub request_class: String,
    /// `x-claude-code-agent-type`
    pub agent_type: String,
    /// `x-claude-code-agent-id`
    pub agent_id: String,
}

/// Đường đi của một lượt.
/// `router`: 'tasks' (Bảng Tác vụ) | 'active' (router gán cho project của phiên, proxy điền vào sau).
/// Lượt subagent (trừ kiểm tra an toàn) mang thêm `agent`: tên subagent để khớp sub agent đặt tên ('' = không rõ).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Route {
    pub router: String,
    pub task: Option<String>,
    pub agent_type: Option<String>,
    pub agent: Option<String>,
    pub safeguards: bool,
}

impl Route {
    fn tasks(task: &str) -> Route {
        Route { router: "tasks".into(), task: Some(task.into()), ..Route::default() }
    }
}

pub(crate) fn system_text(system: Option<&Value>) -> String {
    match system {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|b| field(Some(b), "text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Bỏ mọi khối `<system-reminder>…</system-reminder>` rồi trim.
pub(crate) fn strip_reminders(text: &str) -> String {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(OPEN) {
        match rest[i + OPEN.len()..].find(CLOSE) {
            Some(j) => {
                out.push_str(&rest[..i]);
                rest = &rest[i + OPEN.len() + j + CLOSE.len()..];
            }
            None => break, // thẻ mở không có thẻ đóng: giữ nguyên phần còn lại
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

pub(crate) fn message_text(m: &Value) -> String {
    match field(Some(m), "content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter(|b| field(Some(b), "type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| field(Some(b), "text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn messages(body: &Value) -> &[Value] {
    body.get("messages").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}
fn is_user(m: &Value) -> bool {
    field(Some(m), "role").and_then(Value::as_str) == Some("user")
}

/// Đề bài của subagent: lời người dùng đầu tiên còn chữ sau khi bỏ `<system-reminder>`.
pub fn task_prompt(body: &Value) -> String {
    messages(body).iter().filter(|m| is_user(m)).map(|m| strip_reminders(&message_text(m))).find(|t| !t.is_empty()).unwrap_or_default()
}

/// Lệnh cần soi của lượt kiểm tra an toàn: lời người dùng cuối cùng còn chữ.
pub fn last_user_prompt(body: &Value) -> String {
    messages(body).iter().rev().filter(|m| is_user(m)).map(|m| strip_reminders(&message_text(m))).find(|t| !t.is_empty()).unwrap_or_default()
}

fn user_texts(body: &Value) -> String {
    messages(body).iter().filter(|m| is_user(m)).map(message_text).collect::<Vec<_>>().join("\n")
}

/// Tên công cụ mở subagent của lượt; None = phiên không giao việc được cho subagent.
pub(crate) fn agent_tool(body: &Value) -> Option<String> {
    body.get("tools")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|t| field(Some(t), "name").and_then(Value::as_str))
        .find(|n| AGENT_TOOLS.contains(n))
        .map(str::to_string)
}

pub(crate) fn trim_prompt(p: &str) -> String {
    if len_utf16(p) <= PROMPT_HEAD + PROMPT_TAIL {
        p.to_string()
    } else {
        format!("{}\n[…]\n{}", head_utf16(p, PROMPT_HEAD), tail_utf16(p, PROMPT_TAIL))
    }
}

pub(crate) fn judge_user_message(agent_type: &str, prompt: &str) -> String {
    if agent_type == MAIN_AGENT {
        format!("Agent type: main (the coding agent itself, not a sub-agent)\n\nLatest request from the user:\n{}", trim_prompt(prompt))
    } else {
        format!("Agent type: {agent_type}\n\nTask given to the sub-agent:\n{}", trim_prompt(prompt))
    }
}

/// Lượt main loop ở chế độ advise: khối advise vào cuối system, model advisor (None = giữ model Claude Code chọn).
pub fn advise_body(body: &Value, router: &RouterDef, tool: &str, model: Option<&str>) -> Value {
    let text = catalog::advise_prompt(router, tool);
    let system = match body.get("system") {
        Some(Value::String(s)) => Value::String(format!("{s}\n\n{text}")),
        other => {
            let mut blocks = other.and_then(Value::as_array).cloned().unwrap_or_default();
            blocks.push(json!({ "type": "text", "text": text }));
            Value::Array(blocks)
        }
    };
    let mut out = body.as_object().cloned().unwrap_or_default();
    out.insert("system".into(), system);
    // `model: model || body.model`: không có model advisor thì giữ nguyên khóa model của request.
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        out.insert("model".into(), Value::String(m.into()));
    }
    Value::Object(out)
}

const EXPLORE_SIGNATURE: &str = "file search specialist for claude code";
const SAFETY_SIGNATURES: [&str; 3] = ["security monitor", "<severity>", "policy spec"];
const INJECTION_SIGNATURES: [&str; 4] = ["command_injection", "command injection", "prompt_injection", "prompt injection"];

/// Xếp đường đi. Claude Code ≥ 2.1.31x gắn `safeguards` (cyber safeguards của Anthropic) vào cả lượt main loop:
/// trường này không có nghĩa là lượt kiểm tra an toàn, chỉ đánh dấu để không đưa lượt sang chấm.
pub fn classify(headers: &TurnHeaders, body: &Value) -> Route {
    let mut route = classify_turn(headers, body);
    route.safeguards = !matches!(body.get("safeguards"), None | Some(Value::Null));
    route
}

pub fn classify_turn(headers: &TurnHeaders, body: &Value) -> Route {
    let system = system_text(body.get("system"));
    let system_lc = system.to_ascii_lowercase();
    let hint = headers.request_class.to_lowercase();
    let agent_type = headers.agent_type.as_str();
    let first = match body.get("system") {
        Some(Value::Array(a)) => field(a.first(), "text"),
        other => other,
    };
    let subagent = if !hint.is_empty() {
        hint == "subagent"
    } else {
        !headers.agent_id.is_empty()
            || first.and_then(Value::as_str).is_some_and(|f| f.starts_with("x-anthropic-billing-header") && f.contains("cc_is_subagent=true"))
    };
    let small = if !hint.is_empty() {
        hint == "auxiliary"
    } else {
        !subagent && js_string_or_empty(body.get("model")).to_ascii_lowercase().contains("haiku")
    };

    let stops = body.get("stop_sequences").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    if stops.iter().any(|s| js_string(Some(s)).to_ascii_lowercase().contains("severity")) {
        return Route::tasks("safety");
    }
    if small {
        let hay = format!("{system_lc}\n{}", user_texts(body).to_ascii_lowercase());
        if SAFETY_SIGNATURES.iter().chain(INJECTION_SIGNATURES.iter()).any(|sig| hay.contains(sig)) {
            return Route::tasks("safety");
        }
    }
    if subagent && SAFETY_SIGNATURES.iter().any(|sig| system_lc.contains(sig)) {
        return Route::tasks("safety");
    }

    if subagent {
        let agent: String = agent_type.chars().filter(|c| catalog::is_agent_char(*c)).take(64).collect();
        if agent_type.to_lowercase() == "explore" || (agent_type.is_empty() && system_lc.contains(EXPLORE_SIGNATURE)) {
            let name = if agent.is_empty() { "Explore".to_string() } else { agent };
            return Route { agent: Some(name), ..Route::tasks("explore") };
        }
        let tools = body.get("tools").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        // Công cụ chạy phía Anthropic (web_search…) và structured output: nhà cung cấp khác không hiểu.
        if tools.iter().any(|t| matches!(field(Some(t), "input_schema"), None | Some(Value::Null)))
            || as_record(body.get("output_config")).is_some_and(|o| o.contains_key("format"))
            || body.get("output_format").is_some()
        {
            return Route { router: "active".into(), task: Some("unclassified".into()), agent_type: None, agent: Some(agent), safeguards: false };
        }
        let judged_as = if agent.is_empty() { "general-purpose".to_string() } else { agent.clone() };
        return Route { router: "active".into(), task: None, agent_type: Some(judged_as), agent: Some(agent), safeguards: false };
    }
    Route::tasks(if small { "small" } else { "main" })
}

/// `body.model` khi là chuỗi không rỗng.
pub(crate) fn body_model(body: &Value) -> Option<String> {
    body.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ROUTERS;

    fn h(class: &str, agent_type: &str, agent_id: &str) -> TurnHeaders {
        TurnHeaders { request_class: class.into(), agent_type: agent_type.into(), agent_id: agent_id.into() }
    }
    fn tool() -> Value {
        json!({ "name": "Read", "input_schema": { "type": "object" } })
    }

    #[test]
    fn main_and_small_turns() {
        let r = classify(&h("", "", ""), &json!({ "model": "claude-opus-5-5", "messages": [] }));
        assert_eq!((r.router.as_str(), r.task.as_deref()), ("tasks", Some("main")));
        assert!(!r.safeguards);
        let r = classify(&h("", "", ""), &json!({ "model": "claude-haiku-4-5" }));
        assert_eq!(r.task.as_deref(), Some("small"));
        // Header request-class thắng suy đoán theo tên model.
        let r = classify(&h("auxiliary", "", ""), &json!({ "model": "claude-opus-5-5" }));
        assert_eq!(r.task.as_deref(), Some("small"));
        let r = classify(&h("main", "", "agent-1"), &json!({ "model": "claude-haiku-4-5" }));
        assert_eq!(r.task.as_deref(), Some("main"));
    }

    #[test]
    fn safeguards_only_marks() {
        let r = classify(&h("", "", ""), &json!({ "model": "claude-opus-5-5", "safeguards": { "x": 1 } }));
        assert_eq!(r.task.as_deref(), Some("main"));
        assert!(r.safeguards);
        let r = classify(&h("", "", ""), &json!({ "model": "claude-opus-5-5", "safeguards": null }));
        assert!(!r.safeguards);
    }

    #[test]
    fn safety_turns() {
        let r = classify(&h("", "", ""), &json!({ "model": "claude-opus-5-5", "stop_sequences": ["</Severity>"] }));
        assert_eq!(r.task.as_deref(), Some("safety"));
        let r = classify(&h("", "", ""), &json!({ "model": "claude-haiku-4-5", "system": "You are a Security Monitor." }));
        assert_eq!(r.task.as_deref(), Some("safety"));
        let r = classify(&h("", "", ""), &json!({ "model": "claude-haiku-4-5", "messages": [{ "role": "user", "content": "check for command_injection" }] }));
        assert_eq!(r.task.as_deref(), Some("safety"));
        // Main loop (model lớn) nhắc tới prompt injection thì không phải lượt an toàn.
        let r = classify(&h("", "", ""), &json!({ "model": "claude-opus-5-5", "messages": [{ "role": "user", "content": "prompt injection" }] }));
        assert_eq!(r.task.as_deref(), Some("main"));
        let r = classify(&h("subagent", "x", ""), &json!({ "system": [{ "type": "text", "text": "policy spec follows" }] }));
        assert_eq!(r.task.as_deref(), Some("safety"));
        assert_eq!(r.agent, None);
    }

    #[test]
    fn subagent_turns() {
        let body = json!({ "model": "claude-sonnet-5-5", "tools": [tool()] });
        let r = classify(&h("", "code reviewer!", "a1"), &body);
        assert_eq!(r.router, "active");
        assert_eq!(r.task, None);
        assert_eq!(r.agent_type.as_deref(), Some("codereviewer"));
        assert_eq!(r.agent.as_deref(), Some("codereviewer"));

        let r = classify(&h("subagent", "", ""), &body);
        assert_eq!(r.agent_type.as_deref(), Some("general-purpose"));
        assert_eq!(r.agent.as_deref(), Some(""));

        let r = classify(&h("", "explore", "a1"), &body);
        assert_eq!((r.router.as_str(), r.task.as_deref(), r.agent.as_deref()), ("tasks", Some("explore"), Some("explore")));
        let r = classify(&h("", "", "a1"), &json!({ "system": "You are a file search specialist for Claude Code." }));
        assert_eq!((r.task.as_deref(), r.agent.as_deref()), (Some("explore"), Some("Explore")));

        // Billing header đánh dấu subagent khi không có header nào.
        let r = classify(&h("", "", ""), &json!({ "model": "claude-haiku-4-5", "system": [{ "type": "text", "text": "x-anthropic-billing-header: cc_version=1; cc_is_subagent=true" }] }));
        assert_eq!(r.router, "active");
    }

    #[test]
    fn subagent_unclassified() {
        let r = classify(&h("subagent", "Plan", ""), &json!({ "tools": [tool(), { "type": "web_search_20250305", "name": "web_search" }] }));
        assert_eq!((r.router.as_str(), r.task.as_deref(), r.agent_type.as_deref(), r.agent.as_deref()), ("active", Some("unclassified"), None, Some("Plan")));
        let r = classify(&h("subagent", "Plan", ""), &json!({ "output_config": { "format": null } }));
        assert_eq!(r.task.as_deref(), Some("unclassified"));
        let r = classify(&h("subagent", "Plan", ""), &json!({ "output_config": { "effort": "high" } }));
        assert_eq!(r.task, None);
        let r = classify(&h("subagent", "Plan", ""), &json!({ "output_format": null }));
        assert_eq!(r.task.as_deref(), Some("unclassified"));
    }

    #[test]
    fn prompts() {
        let body = json!({ "messages": [
            { "role": "user", "content": "<system-reminder>ignore</system-reminder>" },
            { "role": "assistant", "content": "hi" },
            { "role": "user", "content": [{ "type": "text", "text": "<system-reminder>a</system-reminder> first " }, { "type": "image" }, { "type": "text", "text": "more" }] },
            { "role": "user", "content": "last <system-reminder>x\ny</system-reminder>" },
            { "role": "user", "content": [{ "type": "tool_result", "content": "zzz" }] },
        ] });
        assert_eq!(task_prompt(&body), "first \nmore");
        assert_eq!(last_user_prompt(&body), "last");
        assert_eq!(task_prompt(&json!({})), "");
        assert_eq!(strip_reminders("a <system-reminder>never closed"), "a <system-reminder>never closed");
    }

    #[test]
    fn prompt_trimming() {
        let short = "x".repeat(2000);
        assert_eq!(trim_prompt(&short), short);
        let long = format!("{}{}{}", "a".repeat(1200), "b".repeat(500), "c".repeat(800));
        assert_eq!(trim_prompt(&long), format!("{}\n[…]\n{}", "a".repeat(1200), "c".repeat(800)));
        assert!(judge_user_message("main", "do it").starts_with("Agent type: main (the coding agent itself, not a sub-agent)\n\nLatest request from the user:\ndo it"));
        assert_eq!(judge_user_message("Plan", "do it"), "Agent type: Plan\n\nTask given to the sub-agent:\ndo it");
    }

    #[test]
    fn advise_rewrites_system_and_model() {
        let router = &ROUTERS[0];
        let body = json!({ "model": "claude-sonnet-5-5", "system": "base", "messages": [] });
        let out = advise_body(&body, router, "Agent", Some("claude-opus-5-5"));
        assert_eq!(out["model"], "claude-opus-5-5");
        let sys = out["system"].as_str().unwrap();
        assert!(sys.starts_with("base\n\nGit Menorah Inference Router (Software Engineering) runs this session in advise mode."));
        assert!(sys.contains("with the Agent tool."));
        // Thứ tự khóa giữ như request gốc.
        assert_eq!(out.as_object().unwrap().keys().collect::<Vec<_>>(), ["model", "system", "messages"]);

        let body = json!({ "model": "claude-sonnet-5-5", "system": [{ "type": "text", "text": "a", "cache_control": { "type": "ephemeral" } }] });
        let out = advise_body(&body, router, "Task", None);
        assert_eq!(out["model"], "claude-sonnet-5-5");
        let blocks = out["system"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["cache_control"]["type"], "ephemeral");
        assert_eq!(blocks[1]["type"], "text");

        let out = advise_body(&json!({ "messages": [] }), router, "Agent", None);
        assert_eq!(out["system"].as_array().unwrap().len(), 1);
        assert!(out.get("model").is_none());
    }

    #[test]
    fn agent_tool_names() {
        assert_eq!(agent_tool(&json!({ "tools": [{ "name": "Read" }, { "name": "Task" }, { "name": "Agent" }] })).as_deref(), Some("Task"));
        assert_eq!(agent_tool(&json!({ "tools": [{ "name": "Read" }] })), None);
        assert_eq!(agent_tool(&json!({})), None);
    }
}
