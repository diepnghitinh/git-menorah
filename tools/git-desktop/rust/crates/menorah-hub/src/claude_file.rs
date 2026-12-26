// ~/.claude/settings.json: trỏ Claude Code ngoài app về proxy (có sao lưu, trả lại được) và gắn / gỡ hook SubagentStart.
// Tệp là của người dùng: ghi nguyên tử, chỉ đụng đúng khóa của Git Menorah, kiểu lạ thì không sửa.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::catalog::{is_hook_script, is_proxy_url, HOOK_MATCHERS, HOOK_PROBE, HOOK_TIMEOUT_SECONDS, OUTSIDE};
use crate::fsutil::{io_err, remove_file_force, write_atomic, write_file_mode};
use crate::hub::{lock, Inner};
use crate::js::{as_record, field, is_project_id, js_trim, now_ms, or_value, sha256_hex, to_json_pretty, truthy, Obj};
use crate::proxy::start_proxy;
use crate::store::obj_mut;

pub(crate) struct ClaudeFile {
    /// Nội dung tệp đúng từng byte; None = chưa có tệp.
    pub bytes: Option<Vec<u8>>,
    pub json: Obj,
}

fn read_opt(file: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(file) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(file, e)),
    }
}

pub(crate) fn read_claude_file(file: &Path) -> Result<ClaudeFile, String> {
    let bytes = read_opt(file)?;
    let mut json = Obj::new();
    if let Some(b) = &bytes {
        let text = String::from_utf8_lossy(b);
        if !js_trim(&text).is_empty() {
            // Notepad trên Windows hay lưu kèm BOM — JSON không nhận BOM.
            let parsed: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).map_err(|_| format!("{} is not valid JSON — fix it first", file.display()))?;
            match parsed {
                Value::Object(o) => json = o,
                _ => return Err(format!("{} is not a JSON object", file.display())),
            }
        }
    }
    Ok(ClaudeFile { bytes, json })
}

/// `${JSON.stringify(json, null, 2)}\n`.
fn settings_text(json: Obj) -> String {
    format!("{}\n", to_json_pretty(&Value::Object(json), 2))
}

fn write_settings(file: &Path, text: &str) -> Result<(), String> {
    write_atomic(file, text.as_bytes()).map_err(|e| io_err(file, e))
}

fn not_running(inner: &Inner) -> String {
    format!("The proxy is not running: {}", lock(&inner.proxy).error.as_deref().unwrap_or("null"))
}

fn save(inner: &Inner) -> Result<(), String> {
    inner.store().save()
}

// ─── ANTHROPIC_BASE_URL ────────────────────────────────────────────────────

pub(crate) async fn install_claude(inner: &Arc<Inner>) -> Result<(), String> {
    start_proxy(inner).await;
    if !inner.running() {
        return Err(not_running(inner));
    }
    let _one = inner.settings_lock.lock().await;
    let ClaudeFile { bytes, mut json } = read_claude_file(&inner.claude_file)?;
    let mut env = as_record(json.get("env")).cloned().unwrap_or_default();
    let cur = env.get("ANTHROPIC_BASE_URL").and_then(Value::as_str).unwrap_or("").to_string();
    let first = inner.store().install().is_none();
    if first {
        // Tệp đang trỏ về một proxy Git Menorah cũ (mất config?) thì không coi là bản gốc để trả lại nguyên vẹn.
        let exact = !is_proxy_url(&cur);
        if let Some(b) = &bytes {
            write_atomic(&inner.backup_file, b).map_err(|e| io_err(&inner.backup_file, e))?;
        }
        let record = json!({ "existed": bytes.is_some(), "exact": exact, "hadEnv": json.contains_key("env"), "original": if exact { cur.as_str() } else { "" } });
        inner.store().cfg.insert("install".into(), record);
    }
    env.insert("ANTHROPIC_BASE_URL".into(), json!(inner.global_url()));
    json.insert("env".into(), Value::Object(env));
    let out = settings_text(json);
    if let Err(e) = write_settings(&inner.claude_file, &out) {
        // Chưa ghi được gì vào settings.json: không để lại dấu "đã cài" hay bản sao lưu mồ côi.
        if first {
            inner.store().cfg.insert("install".into(), Value::Null);
            let _ = remove_file_force(&inner.backup_file);
        }
        return Err(e);
    }
    let mut s = inner.store();
    let record = obj_mut(&mut s.cfg, "install");
    record.insert("at".into(), json!(now_ms()));
    record.insert("written".into(), json!(sha256_hex(out.as_bytes())));
    s.save()
}

/// Tệp chưa ai sửa từ lúc cài: trả lại đúng bản sao lưu. Đã bị sửa: chỉ trả ANTHROPIC_BASE_URL, giữ phần còn lại.
pub(crate) async fn restore_claude(inner: &Arc<Inner>) -> Result<&'static str, String> {
    let _one = inner.settings_lock.lock().await;
    let Some(inst) = inner.store().install().cloned() else { return Err("settings.json is not installed".to_string()) };
    let bytes = read_opt(&inner.claude_file)?;
    let mut mode = "merged";
    if let Some(b) = &bytes {
        if truthy(inst.get("exact")) && inst.get("written").and_then(Value::as_str) == Some(sha256_hex(b).as_str()) {
            if !truthy(inst.get("existed")) {
                remove_file_force(&inner.claude_file).map_err(|e| io_err(&inner.claude_file, e))?;
                mode = "exact";
            } else if let Ok(backup) = fs::read(&inner.backup_file) {
                if write_atomic(&inner.claude_file, &backup).is_ok() {
                    mode = "exact";
                }
            }
        }
    }
    if mode == "merged" {
        let mut json = read_claude_file(&inner.claude_file)?.json;
        let mut env = as_record(json.get("env")).cloned().unwrap_or_default();
        if truthy(inst.get("original")) {
            env.insert("ANTHROPIC_BASE_URL".into(), inst["original"].clone());
        } else {
            env.shift_remove("ANTHROPIC_BASE_URL");
        }
        if !env.is_empty() || truthy(inst.get("hadEnv")) {
            json.insert("env".into(), Value::Object(env));
        } else {
            json.shift_remove("env");
        }
        write_settings(&inner.claude_file, &settings_text(json))?;
    }
    remove_file_force(&inner.backup_file).map_err(|e| io_err(&inner.backup_file, e))?;
    let mut s = inner.store();
    s.cfg.insert("install".into(), Value::Null);
    s.save()?;
    Ok(mode)
}

fn proxy_down(inner: &Inner, tail: &str) -> Value {
    let reason = lock(&inner.proxy).error.clone().filter(|e| !e.is_empty()).unwrap_or_else(|| "not started".to_string());
    json!(format!("The proxy is not running ({reason}) — {tail}"))
}

pub(crate) fn claude_config(inner: &Inner) -> Value {
    let inst = inner.store().install().cloned();
    let (mut current, mut error) = (String::new(), Value::Null);
    match read_claude_file(&inner.claude_file) {
        Ok(f) => current = field(f.json.get("env"), "ANTHROPIC_BASE_URL").and_then(Value::as_str).unwrap_or("").to_string(),
        Err(e) => error = json!(e),
    }
    if inst.is_some() && !inner.running() {
        error = proxy_down(inner, "Claude Code outside Git Menorah cannot reach the API.");
    }
    let of = |k: &str, fallback: Value| or_value(inst.as_ref().and_then(|i| i.get(k)), fallback);
    let (ours, foreign) = (current == inner.global_url(), inst.is_none() && is_proxy_url(&current));
    json!({
        "file": inner.claude_file.to_string_lossy(),
        "backup": inner.backup_file.to_string_lossy(),
        "installed": inst.is_some(),
        "at": of("at", json!(0)),
        "original": of("original", json!("")),
        "current": current,
        "ours": ours,
        "foreign": foreign,
        "error": error,
    })
}

// ─── Hook SubagentStart trong ~/.claude/settings.json ──────────────────────
// Script gọi proxy bằng curl; app không chạy thì im lặng thoát 0 — hook không được làm hỏng phiên Claude Code.
// Cổng và token nằm trong script: mỗi lần proxy nghe lại thì ghi lại.

pub(crate) fn hook_script_text(port: u16, token: &str) -> String {
    let url = format!("http://127.0.0.1:{port}/t/{token}/hook/subagent-start");
    format!(
        "#!/bin/sh\n\
         # Git Menorah — hook SubagentStart (Explore, general-purpose): báo subagent mới về AI Hub.\n\
         # Cài và gỡ trong Git Menorah → AI Hub → Proxy & hooks. Ghi lại mỗi khi cổng proxy đổi.\n\
         curl -sf -m 3 -X POST -H 'content-type: application/json' --data-binary @- '{url}' 2>/dev/null || true\n"
    )
}

pub(crate) fn write_hook_script(inner: &Inner) -> Result<(), String> {
    let text = hook_script_text(lock(&inner.proxy).port, &inner.token);
    let file = &inner.hook_file;
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    if fs::read(file).ok().as_deref() != Some(text.as_bytes()) {
        write_file_mode(file, text.as_bytes(), 0o700).map_err(|e| io_err(file, e))?;
    }
    Ok(())
}

/// Nháy đơn như hook nodeterm: đường userData có dấu cách ("Application Support").
pub(crate) fn hook_command(hook_file: &Path) -> String {
    format!("sh '{}'", hook_file.to_string_lossy().replace('\'', "'\\''"))
}

fn is_our_hook(hook: &Value) -> bool {
    field(Some(hook), "command").and_then(Value::as_str).is_some_and(is_hook_script)
}

const HOOKS_NOT_OBJECT: &str = "\"hooks\" in settings.json is not an object — not editing it automatically.";
const GROUPS_NOT_ARRAY: &str = "\"hooks.SubagentStart\" in settings.json is not an array — not editing it automatically.";

/// Mảng hooks.SubagentStart của settings.json (chưa có = rỗng). Kiểu lạ thì không dám sửa.
pub(crate) fn subagent_groups(json: &Obj) -> Result<&[Value], String> {
    let Some(hooks) = json.get("hooks") else { return Ok(&[]) };
    let Value::Object(hooks) = hooks else { return Err(HOOKS_NOT_OBJECT.to_string()) };
    match hooks.get("SubagentStart") {
        None => Ok(&[]),
        Some(Value::Array(groups)) => Ok(groups),
        Some(_) => Err(GROUPS_NOT_ARRAY.to_string()),
    }
}

/// Như trên nhưng tạo `hooks` / `hooks.SubagentStart` khi chưa có.
pub(crate) fn subagent_groups_mut(json: &mut Obj) -> Result<&mut Vec<Value>, String> {
    let hooks = json.entry("hooks").or_insert_with(|| json!({}));
    let Value::Object(hooks) = hooks else { return Err(HOOKS_NOT_OBJECT.to_string()) };
    match hooks.entry("SubagentStart").or_insert_with(|| json!([])) {
        Value::Array(groups) => Ok(groups),
        _ => Err(GROUPS_NOT_ARRAY.to_string()),
    }
}

/// Bỏ hook của Git Menorah khỏi mọi nhóm; nhóm chỉ còn trống thì bỏ luôn. Trả số hook đã bỏ.
/// Không bỏ được hook nào thì tệp không đổi một chữ.
pub(crate) fn drop_our_hooks(json: &mut Obj) -> Result<usize, String> {
    let mut removed = 0;
    let mut groups: Vec<Value> = Vec::new();
    for g in subagent_groups(json)? {
        let Some(hooks) = field(Some(g), "hooks").and_then(Value::as_array) else {
            groups.push(g.clone());
            continue;
        };
        let keep: Vec<Value> = hooks.iter().filter(|x| !is_our_hook(x)).cloned().collect();
        removed += hooks.len() - keep.len();
        if !keep.is_empty() {
            let mut g = g.clone();
            g["hooks"] = Value::Array(keep);
            groups.push(g);
        }
    }
    if removed == 0 {
        return Ok(0);
    }
    if let Some(Value::Object(hooks)) = json.get_mut("hooks") {
        if groups.is_empty() {
            hooks.shift_remove("SubagentStart");
        } else {
            hooks.insert("SubagentStart".into(), Value::Array(groups));
        }
        if hooks.is_empty() {
            json.shift_remove("hooks");
        }
    }
    Ok(removed)
}

/// Gắn hook của Git Menorah cho từng matcher (sau khi đã gỡ bản cũ của chính nó).
pub(crate) fn add_our_hooks(json: &mut Obj, command: &str) -> Result<(), String> {
    drop_our_hooks(json)?;
    let groups = subagent_groups_mut(json)?;
    for matcher in HOOK_MATCHERS {
        groups.push(json!({ "matcher": matcher, "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECONDS }] }));
    }
    Ok(())
}

/// Chạy đúng script sẽ gắn, với input giống Claude Code: proxy phải trả lời lượt thăm dò.
async fn probe_hook(inner: &Inner) -> Result<(), String> {
    if cfg!(windows) {
        return Ok(()); // Claude Code chạy hook bằng Git Bash, app không có sẵn sh
    }
    let failed = |detail: String| format!("The hook script did not run: {detail}");
    let mut child = tokio::process::Command::new("sh")
        .arg(&inner.hook_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| failed(format!("spawn sh: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        let input = json!({ "hook_event_name": "SubagentStart", "agent_type": "Explore", "agent_id": HOOK_PROBE }).to_string();
        let _ = stdin.write_all(input.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let command = format!("Command failed: sh {}", inner.hook_file.display());
    let out = match tokio::time::timeout(Duration::from_secs(8), child.wait_with_output()).await {
        Err(_) => return Err(failed(command)), // quá 8 giây: child bị kill khi bỏ (kill_on_drop)
        Ok(Err(e)) => return Err(failed(e.to_string())),
        Ok(Ok(out)) => out,
    };
    if !out.status.success() {
        return Err(failed(format!("{command}\n{}", String::from_utf8_lossy(&out.stderr))));
    }
    let reached = serde_json::from_slice::<Value>(&out.stdout).is_ok_and(|v| v.get("probe").and_then(Value::as_str) == Some("ok"));
    if reached {
        Ok(())
    } else {
        Err("The hook script ran but did not reach Git Menorah (is curl installed?)".to_string())
    }
}

pub(crate) async fn install_hook(inner: &Arc<Inner>) -> Result<(), String> {
    start_proxy(inner).await;
    if !inner.running() {
        return Err(not_running(inner));
    }
    write_hook_script(inner)?;
    probe_hook(inner).await?;
    let _one = inner.settings_lock.lock().await;
    let mut json = read_claude_file(&inner.claude_file)?.json;
    add_our_hooks(&mut json, &hook_command(&inner.hook_file))?;
    write_settings(&inner.claude_file, &settings_text(json))?;
    inner.store().cfg.insert("hook".into(), json!({ "at": now_ms() }));
    save(inner)
}

pub(crate) async fn remove_hook(inner: &Arc<Inner>) -> Result<(), String> {
    let _one = inner.settings_lock.lock().await;
    let ClaudeFile { bytes, mut json } = read_claude_file(&inner.claude_file)?;
    if bytes.is_some() && drop_our_hooks(&mut json)? > 0 {
        write_settings(&inner.claude_file, &settings_text(json))?;
    }
    remove_file_force(&inner.hook_file).map_err(|e| io_err(&inner.hook_file, e))?;
    inner.store().cfg.insert("hook".into(), Value::Null);
    save(inner)
}

pub(crate) fn hook_config(inner: &Inner) -> Value {
    let inst = inner.store().hook().cloned();
    let (mut matchers, mut others, mut error): (Vec<String>, usize, Value) = (Vec::new(), 0, Value::Null);
    let scan = read_claude_file(&inner.claude_file).and_then(|f| {
        for g in subagent_groups(&f.json)? {
            let hooks = field(Some(g), "hooks").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            if hooks.iter().any(is_our_hook) {
                matchers.push(g.get("matcher").and_then(Value::as_str).unwrap_or("").to_string());
            }
            others += hooks.iter().filter(|x| !is_our_hook(x)).count();
        }
        Ok(())
    });
    if let Err(e) = scan {
        error = json!(e);
    }
    if inst.is_some() && !inner.running() {
        error = proxy_down(inner, "subagents are not caught.");
    }
    let missing: Vec<&str> = if inst.is_some() { HOOK_MATCHERS.iter().copied().filter(|m| !matchers.iter().any(|x| x == m)).collect() } else { Vec::new() };
    json!({
        "file": inner.claude_file.to_string_lossy(),
        "script": inner.hook_file.to_string_lossy(),
        "installed": inst.is_some(),
        "at": or_value(inst.as_ref().and_then(|i| i.get("at")), json!(0)),
        "wanted": HOOK_MATCHERS,
        "matchers": matchers,
        "missing": missing,
        "others": others,
        "error": error,
    })
}

// ─── Tệp settings của từng project ─────────────────────────────────────────

/// Mỗi project một tệp settings: đường proxy mang id project để lượt biết đi router nào.
/// Project không có router cũng nhận tệp: đi thẳng qua proxy và vẫn được ghi (router 'direct') —
/// không có tệp thì phiên ăn theo settings.json (router của Claude Code ngoài app) hoặc không hiện trong báo cáo.
pub(crate) fn settings_for(inner: &Inner, project: &str) -> Option<PathBuf> {
    let port = {
        let p = lock(&inner.proxy);
        p.running.as_ref()?;
        p.port
    };
    if !is_project_id(project) || project == OUTSIDE {
        return None;
    }
    let file = inner.dir.join(format!("claude-settings-{project}.json"));
    let url = format!("http://127.0.0.1:{port}/t/{}/p/{project}", inner.token);
    let text = to_json_pretty(&json!({ "env": { "ANTHROPIC_BASE_URL": url } }), 1);
    let write = || -> io::Result<()> {
        fs::create_dir_all(&inner.dir)?;
        write_file_mode(&file, text.as_bytes(), 0o600)?;
        // Tệp mang token của proxy: có sẵn từ trước với quyền rộng hơn thì siết lại.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    };
    match write() {
        Ok(()) => Some(file),
        Err(e) => {
            inner.log(&format!("ai-hub: {}", io_err(&file, e)));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Obj {
        v.as_object().cloned().unwrap()
    }

    const OURS: &str = "sh '/Users/x/Library/Application Support/GitMenorah/ai-hub/hooks/subagent-start.sh'";

    #[test]
    fn hook_script_is_the_node_script() {
        let text = hook_script_text(51234, "0123456789abcdef0123456789abcdef");
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "#!/bin/sh");
        assert_eq!(lines[1], "# Git Menorah — hook SubagentStart (Explore, general-purpose): báo subagent mới về AI Hub.");
        assert_eq!(lines[2], "# Cài và gỡ trong Git Menorah → AI Hub → Proxy & hooks. Ghi lại mỗi khi cổng proxy đổi.");
        assert_eq!(
            lines[3],
            "curl -sf -m 3 -X POST -H 'content-type: application/json' --data-binary @- 'http://127.0.0.1:51234/t/0123456789abcdef0123456789abcdef/hook/subagent-start' 2>/dev/null || true"
        );
        assert_eq!(lines[4], "");
    }

    #[test]
    fn hook_command_quotes_the_path() {
        assert_eq!(hook_command(Path::new("/a b/ai-hub/hooks/subagent-start.sh")), "sh '/a b/ai-hub/hooks/subagent-start.sh'");
        assert_eq!(hook_command(Path::new("/it's/x.sh")), "sh '/it'\\''s/x.sh'");
        assert!(is_our_hook(&json!({ "type": "command", "command": OURS })));
        assert!(is_our_hook(&json!({ "command": "sh 'C:\\Users\\x\\ai-hub\\hooks\\subagent-start.sh'" })));
        assert!(!is_our_hook(&json!({ "command": "sh ~/hooks/subagent-start.sh" })));
        assert!(!is_our_hook(&json!({ "command": 5 })));
        assert!(!is_our_hook(&json!("ai-hub/hooks/subagent-start.sh")));
    }

    #[test]
    fn add_creates_groups_and_keeps_everything_else() {
        let mut json = obj(json!({
            "model": "opus",
            "hooks": {
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo pre" }] }],
                "SubagentStart": [{ "matcher": "Explore", "hooks": [{ "type": "command", "command": "echo mine" }] }]
            }
        }));
        add_our_hooks(&mut json, OURS).unwrap();
        assert_eq!(json["model"], "opus");
        assert_eq!(json["hooks"]["PreToolUse"], json!([{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo pre" }] }]));
        let groups = json["hooks"]["SubagentStart"].as_array().unwrap();
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0], json!({ "matcher": "Explore", "hooks": [{ "type": "command", "command": "echo mine" }] }));
        assert_eq!(groups[1], json!({ "matcher": "Explore", "hooks": [{ "type": "command", "command": OURS, "timeout": 10 }] }));
        assert_eq!(groups[2], json!({ "matcher": "general-purpose", "hooks": [{ "type": "command", "command": OURS, "timeout": 10 }] }));

        // Cài lại không nhân đôi.
        add_our_hooks(&mut json, OURS).unwrap();
        assert_eq!(json["hooks"]["SubagentStart"].as_array().unwrap().len(), 3);

        // Gỡ: chỉ hook của Git Menorah đi, tệp về đúng như trước khi cài.
        assert_eq!(drop_our_hooks(&mut json).unwrap(), 2);
        assert_eq!(
            Value::Object(json),
            json!({
                "model": "opus",
                "hooks": {
                    "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo pre" }] }],
                    "SubagentStart": [{ "matcher": "Explore", "hooks": [{ "type": "command", "command": "echo mine" }] }]
                }
            })
        );
    }

    #[test]
    fn add_then_drop_on_an_empty_file_leaves_no_trace() {
        let mut json = Obj::new();
        add_our_hooks(&mut json, OURS).unwrap();
        assert_eq!(json["hooks"]["SubagentStart"].as_array().unwrap().len(), 2);
        assert_eq!(drop_our_hooks(&mut json).unwrap(), 2);
        assert!(json.is_empty());
    }

    #[test]
    fn drop_takes_only_our_hook_out_of_a_shared_group() {
        let mut json = obj(json!({ "hooks": { "SubagentStart": [
            { "matcher": "Explore", "hooks": [{ "type": "command", "command": "echo a" }, { "type": "command", "command": OURS }] },
            { "matcher": "weird", "hooks": "not-an-array" },
            "not-a-group",
            { "matcher": "general-purpose", "hooks": [{ "type": "command", "command": OURS }] }
        ] } }));
        assert_eq!(drop_our_hooks(&mut json).unwrap(), 2);
        assert_eq!(
            json["hooks"]["SubagentStart"],
            json!([{ "matcher": "Explore", "hooks": [{ "type": "command", "command": "echo a" }] }, { "matcher": "weird", "hooks": "not-an-array" }, "not-a-group"])
        );
    }

    #[test]
    fn nothing_of_ours_means_nothing_changes() {
        let before = json!({ "hooks": { "SubagentStart": [{ "matcher": "x", "hooks": [] }, { "hooks": [{ "command": "echo a" }] }], "Stop": [] } });
        let mut json = obj(before.clone());
        assert_eq!(drop_our_hooks(&mut json).unwrap(), 0);
        assert_eq!(Value::Object(json), before);
        let mut none = obj(json!({ "env": {} }));
        assert_eq!(drop_our_hooks(&mut none).unwrap(), 0);
        assert_eq!(Value::Object(none), json!({ "env": {} }));
    }

    #[test]
    fn odd_shapes_are_refused() {
        for hooks in [json!(null), json!([]), json!("x"), json!(3)] {
            let mut json = obj(json!({ "hooks": hooks }));
            assert_eq!(subagent_groups(&json).unwrap_err(), HOOKS_NOT_OBJECT);
            assert_eq!(drop_our_hooks(&mut json).unwrap_err(), HOOKS_NOT_OBJECT);
            assert_eq!(add_our_hooks(&mut json, OURS).unwrap_err(), HOOKS_NOT_OBJECT);
            assert_eq!(json["hooks"], hooks);
        }
        for groups in [json!(null), json!({}), json!("x")] {
            let mut json = obj(json!({ "hooks": { "SubagentStart": groups } }));
            assert_eq!(subagent_groups(&json).unwrap_err(), GROUPS_NOT_ARRAY);
            assert_eq!(add_our_hooks(&mut json, OURS).unwrap_err(), GROUPS_NOT_ARRAY);
            assert_eq!(json["hooks"]["SubagentStart"], groups);
        }
    }

    #[test]
    fn reads_settings_with_bom_and_rejects_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let f = read_claude_file(&file).unwrap();
        assert!(f.bytes.is_none() && f.json.is_empty());
        fs::write(&file, "  \n").unwrap();
        let f = read_claude_file(&file).unwrap();
        assert!(f.bytes.is_some() && f.json.is_empty());
        fs::write(&file, "\u{feff}{\"env\":{\"A\":\"1\"}}").unwrap();
        assert_eq!(read_claude_file(&file).unwrap().json["env"]["A"], "1");
        fs::write(&file, "{ nope").unwrap();
        assert_eq!(read_claude_file(&file).err().unwrap(), format!("{} is not valid JSON — fix it first", file.display()));
        fs::write(&file, "[1]").unwrap();
        assert_eq!(read_claude_file(&file).err().unwrap(), format!("{} is not a JSON object", file.display()));
        assert_eq!(settings_text(obj(json!({ "a": { "b": 1 } }))), "{\n  \"a\": {\n    \"b\": 1\n  }\n}\n");
    }
}
