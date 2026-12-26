// Transcript của Claude Code và Codex → tin nhắn gọn cho khung Chat, sub agent, tai thỏ.
//
// Claude: ~/.claude/projects/<cwd dạng slug>/<sessionId>.jsonl — tìm theo tên tệp ở mọi thư mục
// con, khỏi đoán quy tắc slug. Codex: $CODEX_HOME/sessions/YYYY/MM/DD/rollout-*.jsonl, dòng đầu
// là session_meta có id + cwd.
//
// Đọc tệp theo từng dòng, không nạp cả tệp: transcript 100 MB chỉ tốn vài MB RAM.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{json, Map, Value};

use crate::jsutil::{clip, collapse_space, is_false, is_zero, is_zero_i, js_stringify, js_trim, nd, now_ms, num, parse_json, parse_ts, ser_num, ser_opt_num};
use crate::{lock, sys, Inner};

pub(crate) mod places;

// ─── Tìm tệp ────────────────────────────────────────────────────────────────

// os.ReadDir của Go trả tên đã sắp xếp.
fn sorted_names(dir: &Path) -> Option<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(dir).ok()?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    Some(names)
}

pub(crate) fn mtime_ms(st: &Metadata) -> f64 {
    st.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

// filepath.Clean, đủ cho việc so cwd.
fn clean_path(p: &str) -> String {
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let p = if cfg!(windows) { p.replace('/', "\\") } else { p.to_string() };
    let (vol, rest) = if cfg!(windows) && p.as_bytes().get(1) == Some(&b':') { p.split_at(2) } else { ("", p.as_str()) };
    let rooted = rest.starts_with(sep);
    let mut out: Vec<&str> = Vec::new();
    for part in rest.split(sep) {
        match part {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|l| *l != "..") {
                    out.pop();
                } else if !rooted {
                    out.push("..");
                }
            }
            x => out.push(x),
        }
    }
    let body = out.join(&sep.to_string());
    match (rooted, body.is_empty()) {
        (true, _) => format!("{vol}{sep}{body}"),
        (false, true) => format!("{vol}."),
        (false, false) => format!("{vol}{body}"),
    }
}

#[derive(Deserialize, Default)]
struct CodexSessionMeta {
    #[serde(default, deserialize_with = "nd")]
    id: String,
    #[serde(default, deserialize_with = "nd")]
    cwd: String,
}

fn codex_meta(file: &Path) -> Option<CodexSessionMeta> {
    #[derive(Deserialize)]
    struct Head {
        #[serde(default, rename = "type", deserialize_with = "nd")]
        typ: String,
        #[serde(default)]
        payload: Option<CodexSessionMeta>,
    }
    let mut b = Vec::with_capacity(64 * 1024);
    File::open(file).ok()?.take(64 * 1024).read_to_end(&mut b).ok()?;
    let line = b.split(|c| *c == b'\n').next().unwrap_or(&[]);
    let j: Head = parse_json(line)?;
    if j.typ != "session_meta" {
        return None;
    }
    j.payload
}

impl Inner {
    pub(crate) fn claude_transcript(&self, session_id: &str) -> Option<PathBuf> {
        if session_id.is_empty() {
            return None;
        }
        // sessionId → đường dẫn đã tìm thấy (poll sub agent gọi liên tục)
        if let Some(f) = lock(&self.claude_files).get(session_id) {
            if f.exists() {
                return Some(f.clone());
            }
        }
        for d in sorted_names(&self.claude_projects)? {
            let f = self.claude_projects.join(d).join(format!("{session_id}.jsonl"));
            if f.exists() {
                lock(&self.claude_files).insert(session_id.to_string(), f.clone());
                return Some(f);
            }
        }
        None
    }

    fn codex_day_dirs(&self, days: i64) -> Vec<PathBuf> {
        (0..days)
            .map(|i| {
                let (y, m, d) = sys::local_ymd(i);
                self.codex_sessions.join(y.to_string()).join(format!("{m:02}")).join(format!("{d:02}"))
            })
            .collect()
    }

    pub(crate) fn codex_transcript(&self, session_id: &str) -> Option<PathBuf> {
        if session_id.is_empty() {
            return None;
        }
        let suffix = format!("{session_id}.jsonl");
        for dir in self.codex_day_dirs(30) {
            let Some(names) = sorted_names(&dir) else { continue };
            if let Some(n) = names.into_iter().find(|n| n.ends_with(&suffix)) {
                return Some(dir.join(n));
            }
        }
        None
    }

    // Phiên Codex mới chưa biết id: tìm rollout ghi sau lúc mở, cùng cwd, chưa node nào nhận.
    // (mtime luôn ≥ lúc tạo, nên chỉ cần xét mtime.)
    pub(crate) fn discover_codex(&self, started_at: f64, cwd: &str, claimed: &HashSet<String>) -> Option<String> {
        let want = clean_path(cwd);
        for dir in self.codex_day_dirs(2) {
            let Some(names) = sorted_names(&dir) else { continue };
            for name in names {
                if !name.starts_with("rollout-") || !name.ends_with(".jsonl") {
                    continue;
                }
                let f = dir.join(&name);
                match fs::metadata(&f) {
                    Ok(st) if mtime_ms(&st) >= started_at - 5000.0 => {}
                    _ => continue,
                }
                if let Some(m) = codex_meta(&f) {
                    if !m.id.is_empty() && !claimed.contains(&m.id) && clean_path(&m.cwd) == want {
                        return Some(m.id);
                    }
                }
            }
        }
        None
    }

    pub(crate) fn transcript_file(&self, agent: &str, session_id: &str) -> Option<PathBuf> {
        match agent {
            "claude" => self.claude_transcript(session_id),
            "codex" => self.codex_transcript(session_id),
            _ => None,
        }
    }
}

// ─── Parse ──────────────────────────────────────────────────────────────────

#[derive(Serialize, Clone, Debug, Default)]
pub(crate) struct Message {
    pub role: String, // user | assistant | tool | result | thinking | note
    pub text: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "is_zero_i")]
    pub images: i64,
    #[serde(skip_serializing_if = "is_false")]
    pub error: bool,
    #[serde(serialize_with = "ser_num")]
    pub ts: f64,
    // Cho khung Chat: id nối tool ↔ result; input = input của tool đã cắt gọn; patch = diff của
    // Edit / Write; model + tokens (cỡ context của request) ở tin cuối mỗi phản hồi.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub patch: Vec<Hunk>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "is_zero", serialize_with = "ser_num")]
    pub tokens: f64,
}

#[derive(Serialize, Clone, Debug)]
pub(crate) struct Hunk {
    #[serde(rename = "oldStart")]
    old_start: i64,
    #[serde(rename = "newStart")]
    new_start: i64,
    lines: Option<Vec<String>>, // Go in slice nil thành null
}

fn msg(role: &str, text: impl Into<String>, ts: f64) -> Message {
    Message { role: role.into(), text: text.into(), ts, ..Default::default() }
}

type Raw = Option<Box<RawValue>>;

fn raw(r: &Raw) -> &str {
    r.as_deref().map(RawValue::get).unwrap_or("")
}

#[derive(Deserialize, Default)]
struct ContentPart {
    #[serde(default, rename = "type", deserialize_with = "nd")]
    typ: String,
    #[serde(default, deserialize_with = "nd")]
    text: String,
    #[serde(default, deserialize_with = "nd")]
    thinking: String,
    #[serde(default, deserialize_with = "nd")]
    id: String,
    #[serde(default, deserialize_with = "nd")]
    tool_use_id: String,
    #[serde(default, deserialize_with = "nd")]
    name: String,
    #[serde(default)]
    input: Raw,
    #[serde(default, deserialize_with = "nd")]
    is_error: bool,
    #[serde(default)]
    content: Raw,
}

#[derive(Deserialize, Default)]
struct CacheCreation {
    #[serde(default, rename = "ephemeral_1h_input_tokens", deserialize_with = "nd")]
    h1: f64,
    #[serde(default, rename = "ephemeral_5m_input_tokens", deserialize_with = "nd")]
    m5: f64,
}

#[derive(Deserialize, Default)]
pub(crate) struct Usage {
    #[serde(default, rename = "input_tokens", deserialize_with = "nd")]
    input: f64,
    #[serde(default, rename = "cache_read_input_tokens", deserialize_with = "nd")]
    cache_read: f64,
    #[serde(default, rename = "cache_creation_input_tokens", deserialize_with = "nd")]
    cache_create: f64,
    #[serde(default, rename = "output_tokens", deserialize_with = "nd")]
    output: f64,
    #[serde(default, rename = "cache_creation")]
    cache_ttl: Option<CacheCreation>,
}

impl Usage {
    fn total(&self) -> f64 {
        self.input + self.cache_read + self.cache_create + self.output
    }

    // TTL (giây) của prompt cache mà request này ghi; 0 = request không ghi cache mới, chưa biết.
    fn ttl(&self) -> f64 {
        match &self.cache_ttl {
            Some(c) if c.h1 > 0.0 => 3600.0,
            Some(c) if c.m5 > 0.0 => 300.0,
            _ => 0.0,
        }
    }
}

#[derive(Deserialize, Default)]
pub(crate) struct ClaudeMsg {
    #[serde(default)]
    content: Raw,
    #[serde(default, deserialize_with = "nd")]
    pub model: String,
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default, deserialize_with = "nd")]
    pub stop_reason: String,
}

#[derive(Deserialize, Default)]
pub(crate) struct ClaudeLine {
    #[serde(default, rename = "type", deserialize_with = "nd")]
    pub typ: String,
    #[serde(default, deserialize_with = "nd")]
    subtype: String,
    #[serde(default, rename = "isSidechain", deserialize_with = "nd")]
    pub is_sidechain: bool,
    #[serde(default, rename = "isMeta", deserialize_with = "nd")]
    is_meta: bool,
    #[serde(default, rename = "isCompactSummary", deserialize_with = "nd")]
    is_compact_summary: bool,
    #[serde(default, deserialize_with = "nd")]
    timestamp: String,
    #[serde(default, deserialize_with = "nd")]
    cwd: String,
    #[serde(default, rename = "toolUseResult")]
    tool_use_result: Raw,
    // model Claude Code xin; message.model là model đã trả lời
    #[serde(default, rename = "requestedModel", deserialize_with = "nd")]
    requested_model: String,
    #[serde(default)]
    pub message: Option<ClaudeMsg>,
}

#[derive(Deserialize, Default)]
struct SummaryItem {
    #[serde(default, deserialize_with = "nd")]
    text: String,
}

#[derive(Deserialize, Default)]
struct LastUsage {
    #[serde(default)]
    total_tokens: Option<f64>,
}

#[derive(Deserialize, Default)]
struct CodexInfo {
    #[serde(default, rename = "last_token_usage")]
    last: Option<LastUsage>,
    #[serde(default, rename = "model_context_window", deserialize_with = "nd")]
    window: f64,
}

#[derive(Deserialize, Default)]
struct CodexPayload {
    #[serde(default, rename = "type", deserialize_with = "nd")]
    typ: String,
    #[serde(default, deserialize_with = "nd")]
    message: String,
    #[serde(default, deserialize_with = "nd")]
    call_id: String,
    #[serde(default)]
    output: Raw,
    #[serde(default, deserialize_with = "nd")]
    summary: Vec<SummaryItem>,
    #[serde(default, deserialize_with = "nd")]
    images: Vec<IgnoredAny>,
    #[serde(default, deserialize_with = "nd")]
    name: String,
    #[serde(default)]
    arguments: Raw,
    #[serde(default)]
    input: Raw,
    #[serde(default)]
    action: Raw,
    #[serde(default, deserialize_with = "nd")]
    model: String,
    #[serde(default, deserialize_with = "nd")]
    cwd: String, // session_meta, turn_context
    #[serde(default)]
    info: Option<CodexInfo>,
}

#[derive(Deserialize, Default)]
pub(crate) struct CodexLine {
    #[serde(default, rename = "type", deserialize_with = "nd")]
    typ: String,
    #[serde(default, deserialize_with = "nd")]
    timestamp: String,
    #[serde(default)]
    payload: Option<CodexPayload>,
}

// \s của RE2 là [\t\n\f\r ], \w và \d chỉ ASCII — viết rõ ra cho khớp bản Go.
static COMMAND_NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<command-name>([^<]+)</command-name>").unwrap());
static HIDDEN_USER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\t\n\x0c\r ]*<(local-command|command-|bash-|system-reminder|task-notification)").unwrap());
static REMINDER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\t\n\x0c\r ]*<(system-reminder|task-notification)>").unwrap());
static CODEX_EXIT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^Exit code: ([0-9]+)").unwrap());
static AGENT_FILE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^agent-.+\.jsonl$").unwrap());
static AGENT_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9A-Za-z_-]{1,80}$").unwrap());
// [1m]: Claude Code ghi kèm khi bật context 1M — vẫn là model đó.
static MODEL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^claude-([a-z]+)-([0-9]+)(?:-([0-9]{1,2}))?(?:-[0-9]{8})?(?:\[[0-9A-Za-z_]+\])?$").unwrap());

// bytes.TrimSpace cho một giá trị JSON thô.
fn json_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{85}')
}

// Giá trị JSON là chuỗi thì trả chuỗi đó.
fn raw_string(r: &str) -> Option<String> {
    if !r.starts_with('"') {
        return None;
    }
    parse_json(r.as_bytes())
}

fn is_nullish(r: &str) -> bool {
    let t = json_trim(r);
    t.is_empty() || t == "null"
}

// Tóm tắt input của một tool cho khung Chat: lệnh, tệp, mẫu tìm… (khoá đầu tiên có giá trị).
// Không phải chuỗi thì in JSON gọn.
fn tool_brief(input: &str) -> String {
    let t = json_trim(input);
    if !t.starts_with('{') && !t.starts_with('[') {
        return String::new();
    }
    if t.starts_with('{') {
        if let Some(m) = parse_json::<HashMap<String, Box<RawValue>>>(t.as_bytes()) {
            for k in ["command", "file_path", "path", "pattern", "url", "description", "prompt", "skill"] {
                let Some(v) = m.get(k) else { continue };
                if is_nullish(v.get()) {
                    continue;
                }
                if let Some(s) = raw_string(v.get()) {
                    return clip(&collapse_space(&s), 160);
                }
                break;
            }
        }
    }
    js_stringify(t).map(|o| clip(&o, 160)).unwrap_or_default()
}

// Input của tool cho khung Chat: giữ nguyên cấu trúc, cắt chuỗi dài (old_string, content…) và
// mảng dài để mỗi tin vẫn gọn.
fn tool_input(r: &str) -> Option<Value> {
    if is_nullish(r) {
        return None;
    }
    parse_json::<Value>(r.as_bytes()).map(|v| clip_value(v, 0))
}

fn clip_value(v: Value, depth: usize) -> Value {
    match v {
        Value::String(s) => Value::String(clip_mid(&s, 3000)),
        Value::Array(mut a) => {
            if depth > 4 {
                return Value::Null;
            }
            a.truncate(60);
            Value::Array(a.into_iter().map(|x| clip_value(x, depth + 1)).collect())
        }
        Value::Object(m) => {
            if depth > 4 {
                return Value::Null;
            }
            Value::Object(m.into_iter().map(|(k, x)| (k, clip_value(x, depth + 1))).collect())
        }
        // Go đọc mọi số thành float64 rồi in số nguyên không có ".0".
        Value::Number(n) if n.is_f64() => num(n.as_f64().unwrap_or(0.0)),
        other => other,
    }
}

// Cắt giữa: giữ đầu và đuôi (đuôi output thường có lỗi / kết quả cuối).
fn clip_mid(s: &str, n: usize) -> String {
    let len = s.chars().count();
    if len <= n {
        return s.to_string();
    }
    let (head, tail) = (n * 2 / 3, n / 3);
    let head_end = s.char_indices().nth(head).map(|(i, _)| i).unwrap_or(s.len());
    let tail_start = s.char_indices().nth(len - tail).map(|(i, _)| i).unwrap_or(s.len());
    format!("{}\n… {} characters cut …\n{}", &s[..head_end], len - head - tail, &s[tail_start..])
}

// Chữ của tool_result: chuỗi, hoặc mảng [{type:text,text}].
fn result_text(c: &str) -> String {
    if let Some(t) = raw_string(c) {
        return t;
    }
    let Some(Value::Array(items)) = parse_json::<Value>(c.as_bytes()) else { return String::new() };
    let ss: Vec<&str> = items.iter().filter_map(|it| it.get("text")?.as_str()).filter(|t| !t.is_empty()).collect();
    ss.join("\n")
}

#[derive(Deserialize)]
struct ResultFile {
    #[serde(default, rename = "numLines", deserialize_with = "nd")]
    num_lines: i64,
    #[serde(default, rename = "startLine", deserialize_with = "nd")]
    start_line: i64,
    #[serde(default, rename = "totalLines", deserialize_with = "nd")]
    total_lines: i64,
}

#[derive(Deserialize)]
struct ResultHunk {
    #[serde(default, rename = "oldStart", deserialize_with = "nd")]
    old_start: i64,
    #[serde(default, rename = "newStart", deserialize_with = "nd")]
    new_start: i64,
    #[serde(default)]
    lines: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct ToolUseResult {
    #[serde(default)]
    stdout: Option<String>,
    #[serde(default, deserialize_with = "nd")]
    stderr: String,
    #[serde(default)]
    file: Option<ResultFile>,
    #[serde(default, rename = "structuredPatch")]
    patch: Option<Vec<ResultHunk>>,
    #[serde(default, rename = "type", deserialize_with = "nd")]
    typ: String,
}

// Kết quả một tool của Claude. toolUseResult (nếu có) cho dạng gọn hơn: Bash → stdout/stderr,
// Read → số dòng (khỏi gửi cả tệp), Edit / Write → structuredPatch.
fn claude_result(r: &ContentPart, extra: &str, ts: f64) -> Message {
    let mut m = Message { role: "result".into(), id: r.tool_use_id.clone(), error: r.is_error, ts, ..Default::default() };
    let mut text = result_text(raw(&r.content));
    let x = if !r.is_error && extra.starts_with('{') { parse_json::<ToolUseResult>(extra.as_bytes()) } else { None };
    if let Some(x) = x {
        if let Some(out) = &x.stdout {
            text = out.trim_end_matches('\n').to_string();
            if !x.stderr.is_empty() {
                text = format!("{text}\n{}", x.stderr).trim().to_string();
            }
        } else if let Some(f) = &x.file {
            text = format!("{} lines (from line {} of {})", f.num_lines, f.start_line.max(1), f.total_lines);
        } else if x.patch.is_some() || x.typ == "create" {
            let mut left = 400usize;
            for p in x.patch.unwrap_or_default() {
                if left == 0 {
                    break;
                }
                let lines = p.lines.map(|mut ls| {
                    ls.truncate(left);
                    ls.iter().map(|l| clip(l, 400)).collect::<Vec<_>>()
                });
                left -= lines.as_ref().map_or(0, Vec::len);
                m.patch.push(Hunk { old_start: p.old_start, new_start: p.new_start, lines });
            }
            text = clip(&collapse_space(&text), 200);
        }
    }
    m.text = clip_mid(&text, 6000);
    m
}

fn parse_claude_line(line: &[u8]) -> Vec<Message> {
    parse_json::<ClaudeLine>(line).map(|j| claude_messages(&j)).unwrap_or_default()
}

pub(crate) fn claude_messages(j: &ClaudeLine) -> Vec<Message> {
    if j.is_sidechain || j.is_meta || j.is_compact_summary {
        return Vec::new();
    }
    let ts = parse_ts(&j.timestamp);
    if j.typ == "system" && j.subtype == "compact_boundary" {
        return vec![msg("note", "Conversation compacted", ts)];
    }
    let Some(message) = &j.message else { return Vec::new() };
    if j.typ != "user" && j.typ != "assistant" {
        return Vec::new();
    }
    let c = raw(&message.content);
    if j.typ == "user" {
        if let Some(s) = raw_string(c) {
            if let Some(m) = COMMAND_NAME_RE.captures(&s) {
                return vec![msg("note", js_trim(&m[1]), ts)];
            }
            if HIDDEN_USER_RE.is_match(&s) || s.starts_with("Caveat:") {
                return Vec::new();
            }
            return vec![msg("user", s, ts)];
        }
        let Some(parts) = parse_json::<Vec<ContentPart>>(c.as_bytes()) else { return Vec::new() };
        let texts: Vec<&str> = parts.iter().filter(|x| x.typ == "text" && !REMINDER_RE.is_match(&x.text)).map(|x| x.text.as_str()).collect();
        let images = parts.iter().filter(|x| x.typ == "image").count() as i64;
        let mut out = Vec::new();
        let text = texts.join("\n");
        if !text.is_empty() || images > 0 {
            out.push(Message { images, ..msg("user", text, ts) });
        }
        out.extend(parts.iter().filter(|r| r.typ == "tool_result").map(|r| claude_result(r, raw(&j.tool_use_result), ts)));
        return out;
    }
    let Some(parts) = parse_json::<Vec<ContentPart>>(c.as_bytes()) else { return Vec::new() };
    let mut out = Vec::new();
    for x in &parts {
        if x.typ == "thinking" && !js_trim(&x.thinking).is_empty() {
            out.push(msg("thinking", clip_mid(&x.thinking, 4000), ts));
        }
        if x.typ == "text" && !js_trim(&x.text).is_empty() {
            out.push(msg("assistant", x.text.as_str(), ts));
        }
        if x.typ == "tool_use" {
            out.push(Message { name: x.name.clone(), id: x.id.clone(), input: tool_input(raw(&x.input)), ..msg("tool", tool_brief(raw(&x.input)), ts) });
        }
    }
    if let Some(last) = out.last_mut() {
        last.model = message.model.clone();
        if let Some(u) = &message.usage {
            last.tokens = u.total();
        }
    }
    out
}

fn parse_codex_line(line: &[u8]) -> Vec<Message> {
    parse_json::<CodexLine>(line).map(|j| codex_messages(&j)).unwrap_or_default()
}

fn json_valid(s: &str) -> bool {
    serde_json::from_str::<IgnoredAny>(s).is_ok()
}

pub(crate) fn codex_messages(j: &CodexLine) -> Vec<Message> {
    let Some(p) = &j.payload else { return Vec::new() };
    let ts = parse_ts(&j.timestamp);
    if j.typ == "event_msg" && p.typ == "user_message" && !p.message.is_empty() {
        return vec![Message { images: p.images.len() as i64, ..msg("user", p.message.as_str(), ts) }];
    }
    if j.typ == "event_msg" && p.typ == "agent_message" && !p.message.is_empty() {
        return vec![msg("assistant", p.message.as_str(), ts)];
    }
    if j.typ == "response_item" && matches!(p.typ.as_str(), "function_call" | "custom_tool_call" | "local_shell_call") {
        let first = [raw(&p.arguments), raw(&p.input), raw(&p.action)].into_iter().find(|r| !is_nullish(r));
        let mut input: Option<String> = first.map(str::to_string);
        let mut brief = String::new();
        if let Some(s) = input.as_deref().and_then(raw_string) {
            // arguments thường là JSON nằm trong chuỗi.
            let t = s.trim();
            if json_valid(t) {
                input = Some(t.to_string());
            } else {
                brief = clip(&s, 160);
                input = None;
            }
        }
        if let Some(inp) = &input {
            #[derive(Deserialize)]
            struct Cmd {
                #[serde(default)]
                command: Option<Vec<String>>,
            }
            if let Some(s) = raw_string(inp) {
                brief = clip(&s, 160);
            } else if let Some(cmd) = parse_json::<Cmd>(inp.as_bytes()).and_then(|c| c.command) {
                brief = clip(&cmd.join(" "), 160);
            } else {
                brief = tool_brief(inp);
            }
        }
        let name = if p.name.is_empty() { "shell" } else { p.name.as_str() };
        return vec![Message { name: name.into(), id: p.call_id.clone(), input: input.as_deref().and_then(tool_input), ..msg("tool", brief, ts) }];
    }
    if j.typ == "response_item" && matches!(p.typ.as_str(), "function_call_output" | "custom_tool_call_output") {
        let (text, failed) = codex_output(raw(&p.output));
        return vec![Message { id: p.call_id.clone(), error: failed, ..msg("result", clip_mid(&text, 6000), ts) }];
    }
    if j.typ == "response_item" && p.typ == "reasoning" {
        let ss: Vec<&str> = p.summary.iter().map(|x| js_trim(&x.text)).filter(|t| !t.is_empty()).collect();
        if !ss.is_empty() {
            return vec![msg("thinking", clip_mid(&ss.join("\n\n"), 4000), ts)];
        }
    }
    Vec::new()
}

// Output của tool Codex: chuỗi thường ("Exit code: 0\nWall time…\nOutput:\n…") hoặc JSON
// {"output": "...", "metadata": {"exit_code": n}} nằm trong chuỗi.
fn codex_output(r: &str) -> (String, bool) {
    #[derive(Deserialize, Default)]
    struct Meta {
        #[serde(default, deserialize_with = "nd")]
        exit_code: i64,
    }
    #[derive(Deserialize)]
    struct Out {
        #[serde(default)]
        output: Option<String>,
        #[serde(default, deserialize_with = "nd")]
        metadata: Meta,
    }
    let s = raw_string(r).unwrap_or_else(|| result_text(r));
    let t = s.trim();
    if t.starts_with('{') {
        if let Some(Out { output: Some(out), metadata }) = parse_json::<Out>(t.as_bytes()) {
            return (out.trim_end_matches('\n').to_string(), metadata.exit_code != 0);
        }
    }
    if let Some(m) = CODEX_EXIT_RE.captures(&s) {
        let failed = &m[1] != "0";
        if let Some(i) = s.find("\nOutput:\n") {
            return (s[i + "\nOutput:\n".len()..].trim_end_matches('\n').to_string(), failed);
        }
        return (s.clone(), failed);
    }
    (s, false)
}

// Transcript của sub agent: dòng nào cũng isSidechain (transcript chính bỏ các dòng đó) — đọc như dòng thường.
fn parse_subagent_line(line: &[u8]) -> Vec<Message> {
    let Some(mut j) = parse_json::<ClaudeLine>(line) else { return Vec::new() };
    j.is_sidechain = false;
    claude_messages(&j)
}

pub(crate) fn parser_for(agent: &str) -> fn(&[u8]) -> Vec<Message> {
    match agent {
        "codex" => parse_codex_line,
        "subagent" => parse_subagent_line,
        _ => parse_claude_line,
    }
}

// Đọc từng dòng trong [from, to) của tệp; dòng cuối không có '\n' thì bỏ (đang ghi dở).
// Trả vị trí byte ngay sau '\n' cuối cùng đã đọc. `f` nhận thêm vị trí byte đầu dòng.
pub(crate) fn each_line(file: &Path, from: u64, to: u64, mut f: impl FnMut(u64, &[u8])) -> u64 {
    let Ok(mut fh) = File::open(file) else { return from };
    if fh.seek(SeekFrom::Start(from)).is_err() {
        return from;
    }
    let mut r = BufReader::with_capacity(256 * 1024, fh.take(to.saturating_sub(from)));
    let mut pos = from;
    let mut line = Vec::new();
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(n) if n > 0 && line.ends_with(b"\n") => {
                if n > 1 {
                    f(pos, &line[..n - 1]);
                }
                pos += n as u64;
            }
            _ => return pos, // EOF: phần còn lại chưa có '\n'
        }
    }
}

// Đọc nối tiếp từ offset (byte). Dòng cuối chưa đủ thì để lần sau.
pub(crate) fn read_transcript(file: &Path, agent: &str, offset: i64) -> Map<String, Value> {
    let (msgs, end, missing) = read_messages(file, agent, offset);
    let mut m = Map::new();
    m.insert("messages".into(), serde_json::to_value(msgs).unwrap_or_else(|_| json!([])));
    m.insert("offset".into(), json!(end));
    if missing {
        m.insert("missing".into(), json!(true));
    }
    m
}

fn read_messages(file: &Path, agent: &str, offset: i64) -> (Vec<Message>, i64, bool) {
    let Ok(st) = fs::metadata(file) else { return (Vec::new(), 0, true) };
    let size = st.len() as i64;
    let offset = if size < offset { 0 } else { offset }; // tệp bị viết lại
    let mut msgs = Vec::new();
    if size == offset {
        return (msgs, offset, false);
    }
    let parse = parser_for(agent);
    let end = each_line(file, offset.max(0) as u64, size as u64, |_, l| msgs.extend(parse(l)));
    (msgs, end as i64, false)
}

impl Inner {
    pub(crate) fn last_messages(&self, agent: &str, session_id: &str, n: usize) -> Vec<Message> {
        let Some(f) = self.transcript_file(agent, session_id) else { return Vec::new() };
        let (mut msgs, _, _) = read_messages(&f, agent, 0);
        if n > 0 && msgs.len() > n {
            msgs.drain(..msgs.len() - n);
        }
        msgs
    }
}

pub(crate) fn format_messages(msgs: &[Message], agent_name: &str) -> String {
    let lines: Vec<String> = msgs
        .iter()
        .filter_map(|m| match m.role.as_str() {
            "user" => {
                let img = if m.images > 0 { format!(" [{} image(s)]", m.images) } else { String::new() };
                Some(format!("User: {}{img}", m.text))
            }
            "assistant" => Some(format!("{agent_name}: {}", m.text)),
            "tool" => Some(format!("  [{}] {}", m.name, m.text)),
            "result" => m.error.then(|| format!("  [Error] {}", clip(&collapse_space(&m.text), 200))),
            "thinking" => None,
            _ => Some(format!("  ({})", m.text)),
        })
        .collect();
    lines.join("\n")
}

// Đọc khúc cuối tệp (tối đa win byte), bỏ dòng đầu nếu bị cắt giữa chừng. Trả các dòng đủ (kèm vị
// trí byte đầu dòng), vị trí bắt đầu đọc và vị trí ngay sau '\n' cuối.
pub(crate) fn tail_lines(file: &Path, size: u64, win: u64) -> (Vec<(u64, Vec<u8>)>, u64, u64) {
    let from = size.saturating_sub(win);
    let mut lines = Vec::new();
    let end = each_line(file, from, size, |at, l| lines.push((at, l.to_vec())));
    if from > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    (lines, from, end)
}

fn read_at(file: &Path, from: u64, len: u64) -> Option<Vec<u8>> {
    let mut fh = File::open(file).ok()?;
    fh.seek(SeekFrom::Start(from)).ok()?;
    let mut b = Vec::with_capacity(len as usize);
    let _ = fh.take(len).read_to_end(&mut b);
    Some(b)
}

impl Inner {
    // Tin cuối của agent (hoặc của người dùng) cho danh sách Agents.
    fn last_assistant_text(&self, agent: &str, session_id: &str) -> String {
        let Some(f) = self.transcript_file(agent, session_id) else { return String::new() };
        let Ok(st) = fs::metadata(&f) else { return String::new() };
        // Cả dòng cuối chưa có '\n' cũng tính (JS đọc tới hết tệp): đọc thẳng khúc cuối.
        let from = st.len().saturating_sub(256 * 1024);
        let Some(b) = read_at(&f, from, st.len() - from) else { return String::new() };
        let mut lines: Vec<&[u8]> = b.split(|c| *c == b'\n').collect();
        if from > 0 && !lines.is_empty() {
            lines.remove(0);
        }
        let parse = parser_for(agent);
        for l in lines.iter().rev() {
            if let Some(last) = parse(l).into_iter().rfind(|m| m.role == "assistant" || m.role == "user") {
                let prefix = if last.role == "user" { "You: " } else { "" };
                return format!("{prefix}{}", clip(&collapse_space(&last.text), 180));
            }
        }
        String::new()
    }
}

// ─── Sub agent ──────────────────────────────────────────────────────────────
// Claude ghi mỗi sub agent ở <thư mục phiên>/<sessionId>/subagents/agent-<id>.jsonl, kèm
// agent-<id>.meta.json (agentType, description). Đọc nối tiếp theo offset, nhớ theo tệp.

#[derive(Clone, Default)]
pub(crate) struct SubState {
    offset: u64,
    steps: i64,
    start: f64,
    last: f64,
    tool: String,
    done: bool,
    tokens: f64,
    model: String, // model của lượt gần nhất
    asked: String, // model Claude Code xin cho lượt đó
    trace: places::Trace,
    rest: Vec<u8>,
}

#[derive(Serialize)]
pub(crate) struct Subagent {
    id: String,
    #[serde(rename = "type")]
    typ: String,
    description: String,
    background: bool,
    pub state: String,
    steps: i64,
    tool: String,
    #[serde(serialize_with = "ser_num")]
    tokens: f64,
    #[serde(serialize_with = "ser_num")]
    start: f64,
    #[serde(serialize_with = "ser_num")]
    pub last: f64,
    // Model đã trả lời lượt gần nhất (Opus 5.5…); asked = model Claude Code xin, chỉ có khi khác
    // model — Inference Router của AI Hub đã chuyển lượt sang model khác.
    #[serde(skip_serializing_if = "String::is_empty")]
    model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    asked: String,
}

const SUB_STALE_MS: f64 = 3.0 * 60e3;

// String(v) của JS cho giá trị JSON thường gặp (chuỗi, số, mảng chuỗi); rỗng/false/null → "".
fn js_string(r: &str) -> String {
    if let Some(s) = raw_string(r) {
        return s;
    }
    let t = json_trim(r);
    if t.is_empty() || t == "null" || t == "false" || t == "0" {
        return String::new();
    }
    if t.starts_with('[') {
        if let Some(arr) = parse_json::<Vec<Box<RawValue>>>(t.as_bytes()) {
            return arr.iter().map(|x| js_string(x.get())).collect::<Vec<_>>().join(",");
        }
    }
    if t.starts_with('{') {
        return "[object Object]".into();
    }
    t.to_string()
}

impl Inner {
    // Tóm tắt input của tool ở dải Sub agent: mô tả trước, rồi lệnh, tệp… Thay thư mục nhà bằng ~.
    fn sub_tool_brief(&self, input: &str) -> String {
        let Some(m) = parse_json::<HashMap<String, Box<RawValue>>>(input.as_bytes()) else { return String::new() };
        let v = ["description", "command", "file_path", "pattern", "path", "url", "query", "prompt"]
            .iter()
            .map(|k| m.get(*k).map(|v| js_string(v.get())).unwrap_or_default())
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        collapse_space(&v).replacen(&self.home, "~", 1)
    }

    fn read_subagent(&self, file: &Path) -> SubState {
        let mut cache = lock(&self.sub_cache);
        let c = cache.entry(file.to_path_buf()).or_default();
        let Ok(st) = fs::metadata(file) else { return c.clone() };
        let size = st.len();
        if size < c.offset {
            *c = SubState::default();
        }
        if size > c.offset {
            let Some(b) = read_at(file, c.offset, size - c.offset) else { return c.clone() };
            c.offset = size;
            let mut data = std::mem::take(&mut c.rest);
            data.extend_from_slice(&b);
            let mut lines: Vec<&[u8]> = data.split(|x| *x == b'\n').collect();
            c.rest = lines.pop().unwrap_or(&[]).to_vec();
            for l in lines {
                let Some(j) = parse_json::<ClaudeLine>(l) else { continue };
                let t = parse_ts(&j.timestamp);
                if t != 0.0 {
                    if c.start == 0.0 {
                        c.start = t;
                    }
                    c.last = t;
                }
                c.trace.claude(&j);
                let Some(m) = &j.message else { continue };
                if j.typ != "assistant" {
                    continue;
                }
                if let Some(u) = &m.usage {
                    c.tokens = u.total();
                }
                // "<synthetic>": tin Claude Code tự ghi (lỗi API, bị ngắt), không phải lượt của model nào.
                if !m.model.is_empty() && !m.model.starts_with('<') {
                    (c.model, c.asked) = (m.model.clone(), j.requested_model.clone());
                }
                let parts = parse_json::<Vec<ContentPart>>(raw(&m.content).as_bytes()).unwrap_or_default();
                for part in parts.iter().filter(|p| p.typ == "tool_use") {
                    if part.name == "SubagentHandback" {
                        c.done = true;
                        continue;
                    }
                    c.steps += 1;
                    c.tool = js_trim(&format!("{} {}", part.name, clip(&self.sub_tool_brief(raw(&part.input)), 80))).to_string();
                }
                match m.stop_reason.as_str() {
                    "end_turn" => c.done = true,
                    "tool_use" => c.done = false,
                    _ => {}
                }
            }
        }
        c.clone()
    }

    // Thư mục sub agent của một phiên Claude; None = phiên chưa có transcript.
    fn subagent_dir(&self, session_id: &str) -> Option<PathBuf> {
        let main = self.claude_transcript(session_id)?;
        let s = main.to_string_lossy();
        Some(PathBuf::from(s.strip_suffix(".jsonl").unwrap_or(&s)).join("subagents"))
    }

    // Transcript của một sub agent (khung chi tiết trên canvas). id lấy từ renderer — chỉ nhận chữ,
    // số, _ và -, khỏi đọc ra ngoài thư mục subagents.
    pub(crate) fn subagent_file(&self, session_id: &str, id: &str) -> Option<PathBuf> {
        let dir = self.subagent_dir(session_id)?;
        if !AGENT_ID_RE.is_match(id) {
            return None;
        }
        Some(dir.join(format!("agent-{id}.jsonl"))).filter(|f| f.exists())
    }

    pub(crate) fn subagents(&self, session_id: &str) -> Vec<Subagent> {
        self.subagents_traced(session_id).into_iter().map(|(s, _)| s).collect()
    }

    fn subagents_traced(&self, session_id: &str) -> Vec<(Subagent, places::Trace)> {
        #[derive(Deserialize, Default)]
        struct Meta {
            #[serde(default, rename = "agentType", deserialize_with = "nd")]
            agent_type: String,
            #[serde(default, deserialize_with = "nd")]
            description: String,
            #[serde(default, rename = "requestShape", deserialize_with = "nd")]
            request_shape: String,
        }
        let mut out = Vec::new();
        let Some(dir) = self.subagent_dir(session_id) else { return out };
        let Some(names) = sorted_names(&dir) else { return out };
        let now = now_ms();
        for n in names {
            if !AGENT_FILE_RE.is_match(&n) {
                continue;
            }
            let f = dir.join(&n);
            let stem = &n[..n.len() - ".jsonl".len()];
            let meta: Meta = fs::read(dir.join(format!("{stem}.meta.json"))).ok().and_then(|b| parse_json(&b)).unwrap_or_default();
            let c = self.read_subagent(&f);
            let mtime = fs::metadata(&f).map(|st| mtime_ms(&st)).unwrap_or(c.last);
            let state = if c.done {
                "done"
            } else if now - mtime < SUB_STALE_MS {
                "running"
            } else {
                "stopped"
            };
            // So tên đã gọn: claude-fable-5-1[1m] xin, claude-fable-5-1 trả lời là cùng một model.
            let (model, mut asked) = (pretty_model(&c.model), pretty_model(&c.asked));
            if asked == model {
                asked.clear();
            }
            let sub = Subagent {
                id: stem["agent-".len()..].to_string(),
                typ: if meta.agent_type.is_empty() { "agent".into() } else { meta.agent_type },
                description: meta.description,
                background: meta.request_shape == "background",
                state: state.into(),
                steps: c.steps,
                tool: c.tool,
                tokens: c.tokens,
                start: c.start,
                last: if c.last == 0.0 { mtime } else { c.last },
                model,
                asked,
            };
            out.push((sub, c.trace));
        }
        out.sort_by(|(a, _), (b, _)| b.start.partial_cmp(&a.start).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    fn running_subs(&self, session_id: &str) -> usize {
        self.subagents(session_id).iter().filter(|s| s.state == "running").count()
    }
}

// ─── Tai thỏ (notch) ────────────────────────────────────────────────────────
// Mỗi phiên agent đang mở: tin gần nhất của người dùng, model, % context. Lần đầu đọc 512 KB
// cuối transcript (thiếu thì 4 MB); các lần poll sau chỉ đọc phần mới ghi thêm.

#[derive(Serialize, Clone, Default, Debug)]
pub(crate) struct TailInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    you: Option<String>,
    #[serde(rename = "turnAt", skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_num")]
    turn_at: Option<f64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    model: String,
    #[serde(rename = "ctxUsed", skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_num")]
    ctx_used: Option<f64>,
    #[serde(rename = "ctxMax", skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_num")]
    ctx_max: Option<f64>,
    #[serde(rename = "lastAt", skip_serializing_if = "is_zero", serialize_with = "ser_num")]
    last_at: f64,
    // Prompt cache (chỉ Claude): request cuối gửi lúc cacheAt, cache sống cacheTtl giây kể từ đó.
    // compacted = đã /compact sau request cuối — cache cũ không còn dùng tới, khỏi đếm.
    #[serde(rename = "cacheAt", skip_serializing_if = "Option::is_none", serialize_with = "ser_opt_num")]
    cache_at: Option<f64>,
    #[serde(rename = "cacheTtl", skip_serializing_if = "is_zero", serialize_with = "ser_num")]
    cache_ttl: f64,
    #[serde(skip_serializing_if = "is_false")]
    compacted: bool,
    #[serde(skip)]
    user_at: f64, // dòng user mới nhất đã đọc — cho lần đọc nối sau
}

// ─── Prompt cache ───────────────────────────────────────────────────────────
// Cache được làm mới khi request tới API, tức ngay sau dòng user (prompt / tool_result) đứng
// trước phản hồi. Lấy giờ dòng user đó chứ không lấy giờ phản hồi: phản hồi dài viết xong sau
// vài phút, tính theo nó thì báo trễ.

#[derive(Default)]
struct CacheScan {
    user_at: f64,
    assist_at: f64,
    req_at: f64,
    ttl: f64,
    compacted: bool,
}

fn scan_cache<L: AsRef<[u8]>>(lines: &[L]) -> CacheScan {
    let mut c = CacheScan::default();
    for l in lines.iter().rev() {
        let Some(j) = parse_json::<ClaudeLine>(l.as_ref()) else { continue };
        if j.is_sidechain {
            continue;
        }
        let ts = parse_ts(&j.timestamp);
        let real_reply = j.typ == "assistant" && j.message.as_ref().is_some_and(|m| m.usage.is_some() && m.model != "<synthetic>");
        if c.assist_at == 0.0 && (j.is_compact_summary || j.typ == "system" && j.subtype == "compact_boundary") {
            c.compacted = true;
        } else if real_reply {
            if c.assist_at == 0.0 {
                c.assist_at = ts;
            }
            if c.ttl == 0.0 {
                c.ttl = j.message.as_ref().and_then(|m| m.usage.as_ref()).map_or(0.0, Usage::ttl);
            }
        } else if j.typ == "user" {
            if c.user_at == 0.0 {
                c.user_at = ts;
            }
            if c.assist_at != 0.0 && c.req_at == 0.0 {
                c.req_at = ts;
            }
        }
        if c.compacted || c.req_at != 0.0 && c.ttl != 0.0 {
            break;
        }
    }
    c
}

// Ghép kết quả quét vào info. `prev_user` = dòng user mới nhất của lần đọc trước (đoạn mới có
// thể chỉ chứa phản hồi, còn prompt nằm ở đoạn cũ).
fn apply_cache(info: &mut TailInfo, c: &CacheScan, prev_user: f64) {
    if c.user_at != 0.0 {
        info.user_at = c.user_at;
    }
    if c.ttl != 0.0 {
        info.cache_ttl = c.ttl;
    }
    if c.compacted {
        (info.compacted, info.cache_at) = (true, None);
        return;
    }
    if c.assist_at == 0.0 {
        return;
    }
    let mut at = c.req_at;
    if at == 0.0 {
        at = c.assist_at;
        if prev_user != 0.0 && prev_user <= c.assist_at {
            at = prev_user;
        }
    }
    (info.compacted, info.cache_at) = (false, Some(at));
}

pub(crate) fn pretty_model(m: &str) -> String {
    let Some(x) = MODEL_RE.captures(m) else { return m.to_string() };
    let mut s = format!("{}{} {}", x[1][..1].to_uppercase(), &x[1][1..], &x[2]);
    if let Some(minor) = x.get(3) {
        s.push('.');
        s.push_str(minor.as_str());
    }
    s
}

// Duyệt từ dòng mới nhất ngược lên, chỉ điền trường còn thiếu.
fn scan_tail<L: AsRef<[u8]>>(agent: &str, lines: &[L]) -> TailInfo {
    let mut info = TailInfo::default();
    for l in lines.iter().rev() {
        if info.you.is_some() && !info.model.is_empty() && info.ctx_used.is_some() {
            break;
        }
        let msgs = if agent == "claude" {
            let Some(j) = parse_json::<ClaudeLine>(l.as_ref()) else { continue };
            if j.is_sidechain {
                continue;
            }
            if let Some(m) = j.message.as_ref().filter(|m| j.typ == "assistant" && !m.model.is_empty() && m.model != "<synthetic>") {
                if info.model.is_empty() {
                    info.model = pretty_model(&m.model);
                }
                if let (Some(u), None) = (&m.usage, info.ctx_used) {
                    info.ctx_used = Some(u.total());
                }
            }
            if info.you.is_some() {
                continue;
            }
            claude_messages(&j)
        } else {
            let Some(j) = parse_json::<CodexLine>(l.as_ref()) else { continue };
            if let Some(p) = &j.payload {
                if j.typ == "turn_context" && !p.model.is_empty() && info.model.is_empty() {
                    info.model = p.model.clone();
                }
                if let (true, Some(i), None) = (j.typ == "event_msg" && p.typ == "token_count", &p.info, info.ctx_used) {
                    info.ctx_used = Some(i.last.as_ref().and_then(|l| l.total_tokens).unwrap_or(0.0));
                    info.ctx_max = Some(i.window).filter(|w| *w != 0.0);
                }
            }
            if info.you.is_some() {
                continue;
            }
            codex_messages(&j)
        };
        if let Some(u) = msgs.iter().find(|u| u.role == "user") {
            let t = collapse_space(&u.text);
            let t = js_trim(&t);
            let t = if t.is_empty() { format!("[{} image(s)]", u.images) } else { t.to_string() };
            (info.you, info.turn_at) = (Some(clip(&t, 160)), Some(u.ts));
        }
    }
    info
}

impl Inner {
    fn transcript_tail(&self, agent: &str, session_id: &str) -> TailInfo {
        let Some(f) = self.transcript_file(agent, session_id) else { return TailInfo::default() };
        let Ok(st) = fs::metadata(&f) else { return TailInfo::default() };
        let mtime = mtime_ms(&st);
        let hit = lock(&self.tail_cache).get(&f).cloned();
        if let Some((size, info)) = &hit {
            if *size == st.len() {
                return TailInfo { last_at: mtime, ..info.clone() };
            }
        }
        let mut info;
        let size;
        match hit {
            Some((hit_size, hit_info)) if st.len() > hit_size => {
                // Chỉ phần mới; dòng cuối có thể đang ghi dở nên dừng ở '\n' cuối cùng.
                let mut lines: Vec<Vec<u8>> = Vec::new();
                size = each_line(&f, hit_size, st.len(), |_, l| lines.push(l.to_vec()));
                let fresh = scan_tail(agent, &lines);
                let prev_user = hit_info.user_at;
                info = hit_info;
                if agent == "claude" {
                    apply_cache(&mut info, &scan_cache(&lines), prev_user);
                }
                if fresh.you.is_some() {
                    (info.you, info.turn_at) = (fresh.you, fresh.turn_at);
                }
                if !fresh.model.is_empty() {
                    info.model = fresh.model;
                }
                if fresh.ctx_used.is_some() {
                    info.ctx_used = fresh.ctx_used;
                    if agent == "claude" {
                        info.ctx_max = None;
                    } else if fresh.ctx_max.is_some() {
                        info.ctx_max = fresh.ctx_max;
                    }
                }
            }
            _ => {
                let mut found = (TailInfo::default(), 0);
                for win in [512 * 1024, 4 * 1024 * 1024] {
                    let (lines, from, end) = tail_lines(&f, st.len(), win);
                    let lines: Vec<Vec<u8>> = lines.into_iter().map(|(_, l)| l).collect();
                    let mut i = scan_tail(agent, &lines);
                    if agent == "claude" {
                        apply_cache(&mut i, &scan_cache(&lines), 0.0);
                    }
                    let stop = i.you.is_some() || from == 0;
                    found = (i, end);
                    if stop {
                        break;
                    }
                }
                (info, size) = found;
            }
        }
        // Claude không ghi cỡ context vào transcript: 200k, vượt thì là bản 1M.
        if let (Some(used), None) = (info.ctx_used, info.ctx_max) {
            info.ctx_max = Some(if used > 200e3 { 1e6 } else { 200e3 });
        }
        info.last_at = 0.0;
        lock(&self.tail_cache).insert(f, (size, info.clone()));
        info.last_at = mtime;
        info
    }
}

// ─── Danh sách Agents / tai thỏ ─────────────────────────────────────────────
// Bên gọi gửi các node terminal (đã ghép tên project / canvas), agentd điền phần trạng thái và
// transcript.

#[derive(Deserialize, Default)]
pub(crate) struct NodeRef {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    pub node_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub agent: String,
    #[serde(default, rename = "sessionId", deserialize_with = "nd")]
    pub session_id: String,
}

impl Inner {
    pub(crate) fn agents_info(&self, list: &[NodeRef]) -> Value {
        let mut out = Map::new();
        for n in list {
            let sid = self.live_session_id(&n.node_id, &n.session_id);
            let last = if n.agent != "shell" { self.last_assistant_text(&n.agent, &sid) } else { String::new() };
            let subs = if n.agent == "claude" { self.running_subs(&sid) } else { 0 };
            out.insert(n.node_id.clone(), json!({ "status": self.status(&n.node_id), "last": last, "subs": subs }));
        }
        Value::Object(out)
    }

    // Chỉ node có phiên đang sống; node khác không có trong kết quả.
    pub(crate) fn notch_info(&self, list: &[NodeRef]) -> Value {
        let mut out = Map::new();
        for n in list {
            let Some(s) = self.get_session(&n.node_id) else { continue };
            if n.agent == "shell" {
                continue;
            }
            let sid = self.live_session_id(&n.node_id, &n.session_id);
            let mut tail = self.transcript_tail(&n.agent, &sid);
            let (used, max) = self.reported_ctx(&n.node_id);
            tail.ctx_used = used.or(tail.ctx_used);
            if tail.ctx_used.is_some() {
                tail.ctx_max = max.or(tail.ctx_max);
            }
            let subs = if n.agent == "claude" { self.running_subs(&sid) } else { 0 };
            out.insert(n.node_id.clone(), json!({ "status": self.status(&n.node_id), "startedAt": num(s.started_at), "tail": tail, "subs": subs }));
        }
        Value::Object(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_model_cases() {
        for (input, want) in [
            ("claude-opus-4-5-20251101", "Opus 4.5"),
            ("claude-sonnet-4-20250514", "Sonnet 4"),
            ("claude-fable-5-1", "Fable 5.1"),
            ("claude-fable-5-1[1m]", "Fable 5.1"),
            ("gpt-5-codex", "gpt-5-codex"),
        ] {
            assert_eq!(pretty_model(input), want, "prettyModel({input})");
        }
    }

    fn ms(iso: &str) -> f64 {
        let v = parse_ts(iso);
        assert!(v != 0.0, "bad timestamp {iso}");
        v
    }

    // Giờ của cache là giờ request (dòng user đứng trước phản hồi), không phải giờ phản hồi.
    #[test]
    fn scan_cache_cases() {
        let user = |ts: &str| format!(r#"{{"type":"user","timestamp":"{ts}","message":{{"content":"hi"}}}}"#).into_bytes();
        let asst = |ts: &str, cc: &str| format!(r#"{{"type":"assistant","timestamp":"{ts}","message":{{"model":"claude-opus-5-5","usage":{{"input_tokens":1,"cache_creation":{cc}}}}}}}"#).into_bytes();
        let h1 = r#"{"ephemeral_1h_input_tokens":10,"ephemeral_5m_input_tokens":0}"#;
        let m5 = r#"{"ephemeral_1h_input_tokens":0,"ephemeral_5m_input_tokens":7}"#;
        let none = "{}";

        // Quét cả đoạn: nhiều dòng assistant của cùng một request (thinking, text, tool_use).
        let mut info = TailInfo::default();
        apply_cache(
            &mut info,
            &scan_cache(&[
                user("2026-10-22T10:00:00Z"),
                asst("2026-10-22T10:00:05Z", m5),
                user("2026-10-22T10:01:00Z"),
                asst("2026-10-22T10:03:00Z", none),
                asst("2026-10-22T10:03:10Z", none),
            ]),
            0.0,
        );
        assert_eq!(info.cache_at, Some(ms("2026-10-22T10:01:00Z")), "cacheAt should be the request time");
        assert_eq!(info.cache_ttl, 300.0, "ttl should come from the last request that wrote cache");
        assert!(!info.compacted);

        // Đọc nối: prompt ở đoạn trước, phản hồi ở đoạn sau; request mới ghi cache 1 giờ.
        let prev = info.user_at;
        apply_cache(&mut info, &scan_cache(&[user("2026-10-22T11:00:00Z")]), prev);
        let prev = info.user_at;
        apply_cache(&mut info, &scan_cache(&[asst("2026-10-22T11:02:00Z", h1)]), prev);
        assert_eq!(info.cache_at, Some(ms("2026-10-22T11:00:00Z")), "incremental: cacheAt should be the prompt from the previous read");
        assert_eq!(info.cache_ttl, 3600.0);

        // /compact: cache cũ bỏ, tới khi có request mới.
        let prev = info.user_at;
        apply_cache(
            &mut info,
            &scan_cache(&[
                br#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-10-22T11:10:00Z"}"#.to_vec(),
                br#"{"type":"user","isCompactSummary":true,"timestamp":"2026-10-22T11:10:01Z","message":{"content":"sum"}}"#.to_vec(),
                user("2026-10-22T11:10:02Z"),
            ]),
            prev,
        );
        assert!(info.compacted && info.cache_at.is_none(), "after compact: got {info:?}");
        let prev = info.user_at;
        apply_cache(&mut info, &scan_cache(&[user("2026-10-22T11:20:00Z"), asst("2026-10-22T11:20:09Z", h1)]), prev);
        assert!(!info.compacted, "a request after compact should clear the flag");
        assert_eq!(info.cache_at, Some(ms("2026-10-22T11:20:00Z")));

        // Dòng sub agent và tin tự ghi (<synthetic>) không tính.
        let c = scan_cache(&[
            user("2026-10-22T12:00:00Z"),
            asst("2026-10-22T12:00:03Z", h1),
            br#"{"type":"assistant","isSidechain":true,"timestamp":"2026-10-22T12:30:00Z","message":{"model":"claude-haiku-5-5","usage":{"input_tokens":1}}}"#.to_vec(),
            br#"{"type":"assistant","timestamp":"2026-10-22T12:31:00Z","message":{"model":"<synthetic>","usage":{"input_tokens":0}}}"#.to_vec(),
        ]);
        assert_eq!(c.req_at, ms("2026-10-22T12:00:00Z"), "sidechain / synthetic lines must be ignored");
    }

    #[test]
    fn clip_mid_and_clean_path() {
        assert_eq!(clip_mid("abcdefghij", 6), "abcd\n… 4 characters cut …\nij");
        assert_eq!(clip_mid("ngắn", 6), "ngắn");
        if !cfg!(windows) {
            assert_eq!(clean_path("/a/b/../c//d/"), "/a/c/d");
            assert_eq!(clean_path("a/./b"), "a/b");
            assert_eq!(clean_path(""), ".");
            assert_eq!(clean_path("/.."), "/");
        }
    }

    #[test]
    fn claude_lines_to_messages() {
        let m = parse_claude_line(br#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"content":"<command-name> /compact </command-name>"}}"#);
        assert_eq!((m[0].role.as_str(), m[0].text.as_str()), ("note", "/compact"));
        assert!(parse_claude_line(br#"{"type":"user","message":{"content":"  <system-reminder>x"}}"#).is_empty());
        assert!(parse_claude_line(br#"{"type":"user","isMeta":true,"message":{"content":"x"}}"#).is_empty());
        assert!(parse_claude_line(br#"{"type":"user","message":null}"#).is_empty());

        let m = parse_claude_line(
            br#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.5Z","message":{"model":"claude-opus-5-5","usage":{"input_tokens":3,"cache_read_input_tokens":10,"output_tokens":2},"content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Xong"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls   -la","timeout":5.0}}]}}"#,
        );
        assert_eq!(m.iter().map(|x| x.role.as_str()).collect::<Vec<_>>(), ["thinking", "assistant", "tool"]);
        assert_eq!(m[2].text, "ls -la");
        let v = serde_json::to_value(&m[2]).unwrap();
        assert_eq!(v, json!({ "role": "tool", "text": "ls -la", "name": "Bash", "ts": 1767225601500i64, "id": "t1", "input": { "command": "ls   -la", "timeout": 5 }, "model": "claude-opus-5-5", "tokens": 15 }));

        let m = parse_claude_line(
            br#"{"type":"user","toolUseResult":{"stdout":"a\nb\n\n","stderr":"warn"},"message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"raw"}]}]}}"#,
        );
        assert_eq!((m[0].role.as_str(), m[0].id.as_str(), m[0].text.as_str()), ("result", "t1", "a\nb\nwarn"));
        let m = parse_claude_line(
            br#"{"type":"user","toolUseResult":{"type":"update","structuredPatch":[{"oldStart":1,"newStart":2,"lines":[" a","-b","+c"]}]},"message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"The file   was updated"}]}}"#,
        );
        assert_eq!(serde_json::to_value(&m[0].patch).unwrap(), json!([{ "oldStart": 1, "newStart": 2, "lines": [" a", "-b", "+c"] }]));
        assert_eq!(m[0].text, "The file was updated");
        let m = parse_claude_line(br#"{"type":"user","toolUseResult":{"file":{"numLines":10,"startLine":0,"totalLines":40}},"message":{"content":[{"type":"tool_result","tool_use_id":"t3","content":"..."}]}}"#);
        assert_eq!(m[0].text, "10 lines (from line 1 of 40)");
    }

    #[test]
    fn codex_lines_to_messages() {
        let m = parse_codex_line(br#"{"type":"event_msg","timestamp":"2026-01-01T00:00:00Z","payload":{"type":"user_message","message":"hi","images":["a","b"]}}"#);
        assert_eq!((m[0].role.as_str(), m[0].images), ("user", 2));
        let m = parse_codex_line(br#"{"type":"response_item","payload":{"type":"function_call","call_id":"c1","arguments":"{\"command\":[\"bash\",\"-lc\",\"ls\"]}"}}"#);
        assert_eq!((m[0].name.as_str(), m[0].text.as_str(), m[0].id.as_str()), ("shell", "bash -lc ls", "c1"));
        assert_eq!(m[0].input, Some(json!({ "command": ["bash", "-lc", "ls"] })));
        let m = parse_codex_line(br#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"apply_patch","call_id":"c2","input":"*** Begin Patch"}}"#);
        assert_eq!((m[0].name.as_str(), m[0].text.as_str(), m[0].input.clone()), ("apply_patch", "*** Begin Patch", None));
        let m = parse_codex_line(br#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"{\"output\":\"boom\\n\",\"metadata\":{\"exit_code\":2}}"}}"#);
        assert_eq!((m[0].text.as_str(), m[0].error), ("boom", true));
        let m = parse_codex_line(br#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"Exit code: 0\nWall time: 1s\nOutput:\nok\n"}}"#);
        assert_eq!((m[0].text.as_str(), m[0].error), ("ok", false));
        let m = parse_codex_line(br#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"text":" a "},{"text":""},{"text":"b"}]}}"#);
        assert_eq!((m[0].role.as_str(), m[0].text.as_str()), ("thinking", "a\n\nb"));
    }

    #[test]
    fn format_messages_like_go() {
        let msgs = vec![
            Message { images: 2, ..msg("user", "xem ảnh", 0.0) },
            msg("thinking", "…", 0.0),
            msg("assistant", "ok", 0.0),
            Message { name: "Bash".into(), ..msg("tool", "ls", 0.0) },
            msg("result", "fine", 0.0),
            Message { error: true, ..msg("result", "no such\nfile", 0.0) },
            msg("note", "Conversation compacted", 0.0),
        ];
        assert_eq!(format_messages(&msgs, "Claude"), "User: xem ảnh [2 image(s)]\nClaude: ok\n  [Bash] ls\n  [Error] no such file\n  (Conversation compacted)");
    }

    #[test]
    fn js_string_cases() {
        assert_eq!(js_string(r#""a""#), "a");
        assert_eq!(js_string("null"), "");
        assert_eq!(js_string("0"), "");
        assert_eq!(js_string("12"), "12");
        assert_eq!(js_string(r#"["a",1,null]"#), "a,1,");
        assert_eq!(js_string("{}"), "[object Object]");
    }

    // TestSubagentModelAndRead của bản Go. Sub agent: model lấy từ lượt gần nhất (bỏ <synthetic>),
    // asked chỉ có khi Inference Router đổi model; transcript của nó (dòng nào cũng isSidechain)
    // đọc ra đủ đề bài, bước và câu trả lời.
    #[test]
    fn subagent_model_and_read() {
        let (agentd, _rx, root) = crate::testutil::start("subagents");
        let inner = &agentd.inner;
        let sid = "sess-sub-test";
        let proj = root.join("claude-projects").join("-x");
        let dir = proj.join(sid).join("subagents");
        fs::create_dir_all(&dir).unwrap();
        fs::write(proj.join(format!("{sid}.jsonl")), "{}\n").unwrap();
        fs::write(dir.join("agent-a1.meta.json"), r#"{"agentType":"code-reviewer","description":"Review web port"}"#).unwrap();
        let a1 = [
            r#"{"type":"user","isSidechain":true,"timestamp":"2026-10-29T10:00:00Z","message":{"role":"user","content":"Review the web port"}}"#,
            r#"{"type":"assistant","isSidechain":true,"requestedModel":"claude-opus-5-5","timestamp":"2026-10-29T10:00:05Z","message":{"model":"claude-sonnet-5-5","stop_reason":"tool_use","usage":{"input_tokens":100},"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/tmp/a.go"}}]}}"#,
            r#"{"type":"user","isSidechain":true,"timestamp":"2026-10-29T10:00:06Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"package a"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"timestamp":"2026-10-29T10:00:07Z","message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"requestedModel":"claude-opus-5-5","timestamp":"2026-10-29T10:00:09Z","message":{"model":"claude-sonnet-5-5","stop_reason":"end_turn","usage":{"input_tokens":120},"content":[{"type":"text","text":"Looks good."}]}}"#,
        ];
        fs::write(dir.join("agent-a1.jsonl"), a1.join("\n") + "\n").unwrap();
        fs::write(
            dir.join("agent-b2.jsonl"),
            r#"{"type":"assistant","isSidechain":true,"requestedModel":"claude-fable-5-1[1m]","timestamp":"2026-10-29T10:01:00Z","message":{"model":"claude-fable-5-1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"ls"}}]}}"#.to_string() + "\n",
        )
        .unwrap();

        let got: HashMap<String, Subagent> = inner.subagents(sid).into_iter().map(|s| (s.id.clone(), s)).collect();
        let a = &got["a1"];
        assert_eq!((a.model.as_str(), a.asked.as_str(), a.state.as_str(), a.steps), ("Sonnet 5.5", "Opus 5.5", "done", 1), "a1: muốn Sonnet 5.5 (xin Opus 5.5), done, 1 bước");
        assert_eq!((a.typ.as_str(), a.description.as_str()), ("code-reviewer", "Review web port"));
        let b = &got["b2"];
        assert_eq!((b.model.as_str(), b.asked.as_str(), b.state.as_str()), ("Fable 5.1", "", "running"), "b2: muốn Fable 5.1 đang chạy, không có asked ([1m] vẫn là model đó)");

        for bad in ["", "../a1", "a1/../../x", "a1.jsonl"] {
            assert_eq!(inner.subagent_file(sid, bad), None, "subagent_file({bad:?})");
        }
        let (msgs, _, missing) = read_messages(&inner.subagent_file(sid, "a1").unwrap(), "subagent", 0);
        assert!(!missing);
        let roles: Vec<&str> = msgs.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "tool", "result", "assistant", "assistant"]);
        assert_eq!(msgs[0].text, "Review the web port");
        assert_eq!(msgs[1].name, "Read");
        assert_eq!(msgs[4].model, "claude-sonnet-5-5");
        agentd.shutdown();
    }
}
