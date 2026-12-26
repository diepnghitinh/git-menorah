// Các kênh `ws:hub-*` của trang AI Hub: cùng tham số, cùng kết quả JSON, cùng lời báo lỗi như bản Node.
// Khóa API không bao giờ đi về renderer — trạng thái chỉ mang `hasKey` và `keyHint`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hyper::header::{HeaderMap, USER_AGENT};
use serde_json::{json, Map, Value};

use crate::agents::agent_files;
use crate::catalog::{self, ProviderDef, AGENTS_MAX, BUILTIN_AGENTS, CLAUDE_MODELS, MAIN_AGENT, MAIN_MODES, NONE, OUTSIDE, PROVIDERS, ROUTERS, SAFETY_AGENT};
use crate::claude_file;
use crate::hub::{base_of, lock, ready, Inner};
use crate::js::{as_record, field, head_utf16, is_claude_model, is_http_url, is_project_id, js_string, js_string_or_empty, js_trim, len_utf16, now_ms, number_or_zero, or_value, tail_utf16, truthy, Obj};
use crate::judge::{net_error_text, USER_AGENT_VALUE};
use crate::proxy::start_proxy;
use crate::secrets::provider_secret_name;
use crate::store::{default_judge, obj_mut, Store};

const KEYCHAIN_UNAVAILABLE: &str = "The OS keychain is unavailable — refusing to store the key in plain text.";

// ─── Nhà cung cấp ──────────────────────────────────────────────────────────

/// GET <gốc>/models — đúng đường SDK chính thức dùng, không tốn token.
async fn list_models(http: &reqwest::Client, base: &str, key: &str) -> Result<Vec<String>, String> {
    let mut rb = http.get(format!("{base}/models")).header(USER_AGENT, USER_AGENT_VALUE).timeout(Duration::from_secs(10));
    if !key.is_empty() {
        rb = rb.header("authorization", format!("Bearer {key}"));
    }
    let r = rb.send().await.map_err(|e| format!("Cannot reach {base}: {}", net_error_text(&e)))?;
    let status = r.status();
    let json: Value = r.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    if !status.is_success() {
        let message = field(json.get("error"), "message");
        let detail = if truthy(message) { format!(": {}", head_utf16(&js_string(message), 160)) } else { String::new() };
        return Err(format!("HTTP {}{detail}", status.as_u16()));
    }
    let list = json.get("data").and_then(Value::as_array).or_else(|| json.get("models").and_then(Value::as_array));
    Ok(list
        .map(|l| {
            l.iter()
                .map(|m| {
                    let id = [field(Some(m), "id"), field(Some(m), "name")].into_iter().find(|v| truthy(*v)).map(js_string).unwrap_or_default();
                    id.strip_prefix("models/").map(str::to_string).unwrap_or(id)
                })
                .filter(|id| !id.is_empty())
                .take(500)
                .collect()
        })
        .unwrap_or_default())
}

fn clean_base(v: Option<&Value>) -> Result<String, String> {
    let s = js_string_or_empty(v);
    let u = js_trim(&s).trim_end_matches('/');
    if u.is_empty() {
        return Ok(String::new());
    }
    if !is_http_url(u) {
        return Err("Base URL must start with http:// or https://".to_string());
    }
    Ok(head_utf16(u, 300))
}

fn provider_json(store: &Store, p: &ProviderDef) -> Value {
    let c = store.provider(p.id);
    let get = |k: &str| c.and_then(|c| c.get(k));
    let has_key = store.has_key(p.id);
    let mut o = Map::new();
    o.insert("id".into(), json!(p.id));
    o.insert("label".into(), json!(p.label));
    if let Some(v) = p.vendor {
        o.insert("vendor".into(), json!(v));
    }
    o.insert("base".into(), json!(base_of(store, p.id)));
    o.insert("model".into(), or_value(get("model"), json!(p.model)));
    if let Some(t) = p.token_field {
        o.insert("tokenField".into(), json!(t));
    }
    if p.server {
        o.insert("server".into(), json!(true));
    }
    if p.judge_only {
        o.insert("judgeOnly".into(), json!(true));
    }
    o.insert("blurb".into(), json!(p.blurb));
    if let Some(u) = p.key_url {
        o.insert("keyUrl".into(), json!(u));
    }
    o.insert("name".into(), or_value(get("name"), json!("")));
    o.insert("added".into(), json!(truthy(get("addedAt"))));
    o.insert("addedAt".into(), or_value(get("addedAt"), json!(0)));
    o.insert("ready".into(), json!(ready(store, p.id)));
    o.insert("hasKey".into(), json!(has_key));
    // Khóa bản Electron (safeStorage) không đọc được: báo "chưa có khóa", gợi ý cũ cũng không còn nghĩa.
    o.insert("keyHint".into(), if has_key { or_value(get("hint"), json!("")) } else { json!("") });
    o.insert("keyLegacy".into(), json!(store.has_legacy_key(p.id)));
    o.insert("models".into(), get("models").filter(|m| m.is_array()).cloned().unwrap_or_else(|| json!([])));
    o.insert("checkedAt".into(), or_value(get("checkedAt"), json!(0)));
    o.insert("lastError".into(), or_value(get("lastError"), json!("")));
    Value::Object(o)
}

// ─── Trạng thái cho renderer ───────────────────────────────────────────────

pub(crate) fn state(inner: &Inner) -> Value {
    let (providers, router) = {
        let s = inner.store();
        let r = s.router();
        let get = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
        let providers: Vec<Value> = PROVIDERS.iter().map(|p| provider_json(&s, p)).collect();
        let router = json!({
            "enabled": truthy(r.get("enabled")),
            "safety": truthy(r.get("safety")),
            "main": get("main"),
            "advisor": get("advisor"),
            "upstream": get("upstream"),
            "judge": get("judge"),
            "tasks": get("tasks"),
            "projects": get("projects"),
            "agents": get("agents"),
            "global": get("global"),
            "default": get("default"),
        });
        (providers, router)
    };
    let proxy = {
        let p = lock(&inner.proxy);
        json!({ "running": p.running.is_some(), "port": p.port, "error": p.error })
    };
    json!({
        "providers": providers,
        "routers": ROUTERS,
        "claudeModels": CLAUDE_MODELS,
        "router": router,
        "claudeConfig": claude_file::claude_config(inner),
        "hookConfig": claude_file::hook_config(inner),
        "projects": inner.project_list(),
        "upstream": inner.upstream(),
        "proxy": proxy,
        "db": { "ok": inner.db.is_some(), "error": inner.db_error },
        "encryption": inner.secrets.available(),
    })
}

// ─── Các kênh ──────────────────────────────────────────────────────────────

pub(crate) async fn handle(inner: &Arc<Inner>, channel: &str, args: Vec<Value>) -> Result<Value, String> {
    let arg = |i: usize| args.get(i).filter(|v| !v.is_null());
    match channel {
        "hub-state" => Ok(state(inner)),
        "hub-provider-save" => provider_save(inner, arg(0)).await,
        "hub-provider-remove" => provider_remove(inner, arg(0)).await,
        "hub-provider-test" => provider_test(inner, arg(0)).await,
        "hub-router-save" => router_save(inner, arg(0)).await,
        "hub-agent-names" => Ok(agent_names(inner, arg(0))),
        "hub-report" => {
            let Some(db) = &inner.db else { return Err(format!("Cannot open SQLite: {}", inner.db_error.as_deref().unwrap_or("null"))) };
            db.report(number_or_zero(arg(0)), &arg(1).and_then(Value::as_str).map(|p| head_utf16(p, 64)).unwrap_or_default())
        }
        "hub-claude-install" => {
            claude_file::install_claude(inner).await?;
            Ok(state(inner))
        }
        "hub-claude-restore" => {
            let mode = claude_file::restore_claude(inner).await?;
            Ok(json!({ "mode": mode, "state": state(inner) }))
        }
        "hub-hook-install" => {
            claude_file::install_hook(inner).await?;
            Ok(state(inner))
        }
        "hub-hook-remove" => {
            claude_file::remove_hook(inner).await?;
            Ok(state(inner))
        }
        "hub-usage" => {
            let (session, today) = match &inner.db {
                Some(db) => db.usage(&arg(0).and_then(Value::as_str).map(|s| head_utf16(s, 64)).unwrap_or_default(), local_midnight_ms())?,
                None => (Value::Null, Value::Null),
            };
            let limits = lock(&inner.limits).clone().unwrap_or(Value::Null);
            Ok(json!({ "proxy": inner.running(), "limits": limits, "session": session, "today": today }))
        }
        "hub-report-clear" => {
            if let Some(db) = &inner.db {
                db.clear()?;
            }
            Ok(json!(true))
        }
        "hub-judge-test" => judge_test(inner, arg(0), arg(1)).await,
        _ => Err(format!("No handler registered for 'ws:{channel}'")),
    }
}

/// 0 giờ hôm nay theo giờ máy (`new Date().setHours(0, 0, 0, 0)`).
fn local_midnight_ms() -> i64 {
    use chrono::{Local, NaiveTime, TimeZone};
    let now = Local::now();
    Local.from_local_datetime(&now.date_naive().and_time(NaiveTime::MIN)).earliest().map(|d| d.timestamp_millis()).unwrap_or_else(|| now.timestamp_millis() - now_ms().rem_euclid(86_400_000))
}

fn known_provider(v: Option<&Value>) -> Result<(String, &'static ProviderDef), String> {
    let id = js_string_or_empty(v);
    match catalog::provider_def(&id) {
        Some(def) => Ok((id, def)),
        None => Err("Unknown provider".to_string()),
    }
}

/// Thêm / sửa: gọi thử bằng khóa và gốc API mới trước, lỗi thì không lưu gì.
async fn provider_save(inner: &Arc<Inner>, x: Option<&Value>) -> Result<Value, String> {
    let (id, def) = known_provider(field(x, "id"))?;
    let new_key = field(x, "key").and_then(Value::as_str).map(js_trim).unwrap_or("").to_string();
    let clear = truthy(field(x, "clearKey"));
    let key = if !new_key.is_empty() {
        new_key.clone()
    } else if clear {
        String::new()
    } else {
        inner.key_of(&id).await
    };
    let base = if def.server {
        let stored = inner.store().provider(&id).and_then(|p| p.get("base")).cloned();
        match field(x, "base").filter(|b| b.is_string()) {
            Some(b) => clean_base(Some(b))?,
            None => clean_base(Some(&or_value(stored.as_ref(), json!(def.base))))?,
        }
    } else {
        def.base.to_string()
    };
    if base.is_empty() {
        return Err("Enter the server's base URL".to_string());
    }
    if key.is_empty() && !def.server {
        return Err("Enter an API key".to_string());
    }
    if !new_key.is_empty() && !inner.secrets.available() {
        return Err(KEYCHAIN_UNAVAILABLE.to_string());
    }
    let models = list_models(&inner.http, &base, &key).await?;

    // Khóa vào kho khóa trước; không cất được thì config không đổi gì.
    let name = provider_secret_name(&id);
    if !new_key.is_empty() {
        let (secrets, n, k) = (inner.secrets.clone(), name.clone(), new_key.clone());
        let stored = tokio::task::spawn_blocking(move || secrets.set(&n, &k)).await.map_err(|e| e.to_string()).and_then(|r| r);
        stored.map_err(|e| format!("Could not store the key in the OS keychain: {e}"))?;
    } else if clear && inner.store().has_key(&id) {
        forget_key(inner, name.clone()).await;
    }

    let now = now_ms();
    {
        let mut s = inner.store();
        let p = s.provider_mut(&id);
        if !new_key.is_empty() {
            p.insert("keyRef".into(), json!(name));
            p.insert("hint".into(), json!(if len_utf16(&new_key) > 8 { format!("…{}", tail_utf16(&new_key, 4)) } else { "…".to_string() }));
        } else if clear {
            p.shift_remove("keyRef");
            p.shift_remove("key");
            p.shift_remove("hint");
        }
        if def.server {
            p.insert("base".into(), json!(base));
        }
        if let Some(m) = field(x, "model").and_then(Value::as_str) {
            p.insert("model".into(), json!(head_utf16(js_trim(m), 120)));
        }
        if let Some(n) = field(x, "name").and_then(Value::as_str) {
            p.insert("name".into(), json!(head_utf16(js_trim(n), 60)));
        }
        let added = or_value(p.get("addedAt"), json!(now));
        p.insert("addedAt".into(), added);
        p.insert("models".into(), json!(models));
        p.insert("checkedAt".into(), json!(now));
        p.insert("lastError".into(), json!(""));
        s.save()?;
    }
    Ok(json!({ "count": models.len(), "state": state(inner) }))
}

async fn forget_key(inner: &Arc<Inner>, name: String) {
    let secrets = inner.secrets.clone();
    let removed = tokio::task::spawn_blocking(move || secrets.remove(&name)).await.map_err(|e| e.to_string()).and_then(|r| r);
    if let Err(e) = removed {
        inner.log(&format!("ai-hub: could not remove the key from the OS keychain: {e}"));
    }
}

/// Bỏ nhà cung cấp: xóa khóa + cấu hình; model chấm và đích task đang trỏ vào nó trở về mặc định.
async fn provider_remove(inner: &Arc<Inner>, id: Option<&Value>) -> Result<Value, String> {
    let (id, _) = known_provider(id)?;
    if inner.store().has_key(&id) {
        forget_key(inner, provider_secret_name(&id)).await;
    }
    {
        let mut s = inner.store();
        s.remove_provider(&id);
        let judge_changed = {
            let r = s.router_mut();
            let judge_here = field(r.get("judge"), "provider").and_then(Value::as_str) == Some(id.as_str());
            if judge_here {
                r.insert("judge".into(), default_judge());
            }
            for t in obj_mut(r, "tasks").values_mut() {
                if field(field(Some(t), "target"), "provider").and_then(Value::as_str) == Some(id.as_str()) {
                    t["target"] = Value::Null;
                }
            }
            judge_here
        };
        if judge_changed {
            lock(&inner.verdicts).clear(); // kết quả chấm của model chấm cũ
        }
        s.save()?;
    }
    Ok(state(inner))
}

async fn provider_test(inner: &Arc<Inner>, id: Option<&Value>) -> Result<Value, String> {
    let (id, _) = known_provider(id)?;
    let base = {
        let s = inner.store();
        if !ready(&s, &id) {
            return Err("This provider is not set up".to_string());
        }
        base_of(&s, &id)
    };
    let key = inner.key_of(&id).await;
    let result = list_models(&inner.http, &base, &key).await;
    let saved = {
        let mut s = inner.store();
        let p = s.provider_mut(&id);
        match &result {
            Ok(models) => {
                p.insert("models".into(), json!(models));
                p.insert("checkedAt".into(), json!(now_ms()));
                p.insert("lastError".into(), json!(""));
            }
            Err(e) => {
                p.insert("checkedAt".into(), json!(now_ms()));
                p.insert("lastError".into(), json!(e));
            }
        }
        s.save()
    };
    let models = result?;
    saved?;
    Ok(json!({ "count": models.len(), "state": state(inner) }))
}

// ─── Router ────────────────────────────────────────────────────────────────

fn claude_or_null(v: Option<&Value>) -> Value {
    match v.and_then(Value::as_str) {
        Some(m) if is_claude_model(m) => json!(m),
        _ => Value::Null,
    }
}

fn is_router_id(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|id| catalog::find_router(id).is_some())
}

/// Áp `x` lên bản sao của cấu hình router; lỗi giữa chừng thì bản đang dùng không đổi gì.
/// Trả true khi model chấm được đặt lại.
fn apply_router(store: &Store, r: &mut Obj, x: Option<&Value>, projects: &[Value]) -> Result<bool, String> {
    let has = |k: &str| as_record(x).is_some_and(|o| o.contains_key(k));
    if let Some(b) = field(x, "enabled").and_then(Value::as_bool) {
        r.insert("enabled".into(), json!(b));
    }
    if let Some(b) = field(x, "safety").and_then(Value::as_bool) {
        r.insert("safety".into(), json!(b));
    }
    if let Some(m) = field(x, "main").and_then(Value::as_str).filter(|m| MAIN_MODES.contains(m)) {
        r.insert("main".into(), json!(m));
    }
    if has("advisor") {
        r.insert("advisor".into(), claude_or_null(field(x, "advisor")));
    }
    for (pid, rid) in as_record(field(x, "projects")).into_iter().flatten() {
        if !is_project_id(pid) || pid == OUTSIDE {
            continue;
        }
        if rid.as_str() == Some(NONE) || is_router_id(Some(rid)) {
            obj_mut(r, "projects").insert(pid.clone(), rid.clone());
        } else {
            obj_mut(r, "projects").shift_remove(pid); // bỏ gán: dùng router mặc định
        }
    }
    // Sub agent đặt tên: mỗi lần lưu thay cả danh sách của một project (cả 'outside' = Claude Code ngoài app).
    // Tên trùng (không phân biệt hoa thường) bị từ chối.
    for (pid, list) in as_record(field(x, "agents")).into_iter().flatten() {
        if pid != OUTSIDE && !projects.iter().any(|p| p.get("id").and_then(Value::as_str) == Some(pid.as_str())) {
            continue;
        }
        let list = list.as_array().map(Vec::as_slice).unwrap_or(&[]);
        if list.len() > AGENTS_MAX {
            return Err(format!("A project can have up to {AGENTS_MAX} sub agents"));
        }
        let mut out: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for a in list {
            let raw = js_string_or_empty(field(Some(a), "name"));
            let name = js_trim(&raw);
            if !catalog::is_agent_name(name) {
                return Err(format!("\"{}\" can't be a sub agent name: use letters, digits and - _ . : only, up to 64 characters", head_utf16(name, 40)));
            }
            if !seen.insert(name.to_lowercase()) {
                return Err(format!("This project already has a sub agent named {name}"));
            }
            out.push(json!({ "name": name, "claude": claude_or_null(field(Some(a), "claude")) }));
        }
        if out.is_empty() {
            obj_mut(r, "agents").shift_remove(pid);
        } else {
            obj_mut(r, "agents").insert(pid.clone(), Value::Array(out));
        }
    }
    if has("global") {
        let g = field(x, "global");
        let keep = g.and_then(Value::as_str) == Some(NONE) || is_router_id(g);
        r.insert("global".into(), if keep { g.cloned().unwrap_or(Value::Null) } else { Value::Null });
    }
    if has("default") {
        let d = field(x, "default");
        r.insert("default".into(), if is_router_id(d) { d.cloned().unwrap_or(Value::Null) } else { Value::Null });
    }
    if let Some(u) = field(x, "upstream").and_then(Value::as_str) {
        let u = js_trim(u);
        if !u.is_empty() && !is_http_url(u) {
            return Err("The upstream URL must start with http(s)://".to_string());
        }
        r.insert("upstream".into(), json!(u.trim_end_matches('/')));
    }
    let judge = field(x, "judge").filter(|j| truthy(Some(j)));
    if let Some(j) = judge {
        let provider = js_string_or_empty(field(Some(j), "provider"));
        if provider != "claude" && !ready(store, &provider) {
            return Err("Add this provider under AI Hub › Providers first".to_string());
        }
        let asked = js_string_or_empty(field(Some(j), "model"));
        let mut model = head_utf16(js_trim(&asked), 120);
        if model.is_empty() {
            model = if provider == "claude" {
                catalog::DEFAULT_JUDGE_MODEL.to_string()
            } else {
                let own = store.provider(&provider).and_then(|p| p.get("model")).filter(|m| truthy(Some(m)));
                own.map(|m| js_string(Some(m))).or_else(|| catalog::provider_def(&provider).map(|d| d.model.to_string())).unwrap_or_default()
            };
        }
        r.insert("judge".into(), json!({ "provider": provider, "model": model }));
    }
    for (id, t) in as_record(field(x, "tasks")).into_iter().flatten() {
        let Some(t) = t.as_object().filter(|_| catalog::is_task_id(id)) else { continue };
        let cur = obj_mut(obj_mut(r, "tasks"), id);
        if t.contains_key("claude") {
            cur.insert("claude".into(), claude_or_null(t.get("claude")));
        }
        if t.contains_key("target") {
            let tg = t.get("target");
            let provider = field(tg, "provider").and_then(Value::as_str).filter(|p| catalog::provider_def(p).is_some_and(|d| !d.judge_only));
            let target = match (provider, field(tg, "model").filter(|m| truthy(Some(m)))) {
                (Some(p), Some(m)) => json!({ "provider": p, "model": head_utf16(&js_string(Some(m)), 120) }),
                _ => Value::Null,
            };
            cur.insert("target".into(), target);
        }
    }
    Ok(judge.is_some())
}

async fn router_save(inner: &Arc<Inner>, x: Option<&Value>) -> Result<Value, String> {
    let projects = inner.project_list();
    let enabled = {
        let mut s = inner.store();
        let mut r = s.router().clone();
        let judge_set = apply_router(&s, &mut r, x, &projects)?;
        let enabled = truthy(r.get("enabled"));
        *s.router_mut() = r;
        if judge_set {
            lock(&inner.verdicts).clear();
        }
        s.save()?;
        enabled
    };
    if enabled {
        start_proxy(inner).await;
    }
    Ok(state(inner))
}

// ─── Gợi ý tên sub agent ───────────────────────────────────────────────────

/// Tên gợi ý khi đặt tên sub agent cho project: agent tự viết (.claude/agents của project, rồi của người dùng),
/// tên Claude Code đã dùng trong project 30 ngày qua, rồi subagent có sẵn. Mỗi tên một lần, không phân biệt hoa thường.
fn agent_names(inner: &Inner, project: Option<&Value>) -> Value {
    let Some(project) = project.and_then(Value::as_str) else { return json!([]) };
    let (id, cwd) = if project == OUTSIDE {
        (OUTSIDE.to_string(), String::new())
    } else {
        match inner.project_list().into_iter().find(|p| p.get("id").and_then(Value::as_str) == Some(project)) {
            Some(p) => (project.to_string(), p.get("cwd").and_then(Value::as_str).unwrap_or("").to_string()),
            None => return json!([]),
        }
    };
    let seen = inner.db.as_ref().map(|db| db.agent_types(&id, now_ms() - 30 * 86_400_000)).unwrap_or_default();
    let mut out: Vec<Value> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    let mut add = |names: Vec<String>, source: &str| {
        for name in names {
            if catalog::is_agent_name(&name) && taken.insert(name.to_lowercase()) {
                out.push(json!({ "name": name, "source": source }));
            }
        }
    };
    if !cwd.is_empty() {
        add(agent_files(&Path::new(&cwd).join(".claude").join("agents")), "project");
    }
    if let Some(claude_dir) = inner.claude_file.parent() {
        add(agent_files(&claude_dir.join("agents")), "user");
    }
    add(seen.into_iter().filter(|n| n != MAIN_AGENT && n != SAFETY_AGENT).collect(), "seen");
    add(BUILTIN_AGENTS.iter().map(|s| s.to_string()).collect(), "builtin");
    Value::Array(out)
}

/// Chấm thử: hỏi model chấm đúng câu sẽ hỏi cho subagent, không ghi vào phiên nào.
async fn judge_test(inner: &Arc<Inner>, prompt: Option<&Value>, router_id: Option<&Value>) -> Result<Value, String> {
    let raw = js_string_or_empty(prompt);
    let p = js_trim(&raw);
    if p.is_empty() {
        return Err("Enter a sample task to judge".to_string());
    }
    if inner.store().judge().0 == "claude" {
        return Err("The Claude judge uses the Claude Code session's sign-in — trying the judge needs a judge model at a provider.".to_string());
    }
    let router = catalog::router_def(router_id.and_then(Value::as_str).unwrap_or(""));
    Ok(inner.evaluate(router, "general-purpose", p, &HeaderMap::new(), None).await.to_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls() {
        assert_eq!(clean_base(Some(&json!(" http://box:11434/v1// "))).unwrap(), "http://box:11434/v1");
        assert_eq!(clean_base(Some(&json!(""))).unwrap(), "");
        assert_eq!(clean_base(None).unwrap(), "");
        assert_eq!(clean_base(Some(&json!("box:11434"))).unwrap_err(), "Base URL must start with http:// or https://");
        assert_eq!(clean_base(Some(&json!(format!("https://x/{}", "a".repeat(400))))).unwrap().len(), 300);
    }

    fn fresh() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path());
        (dir, store)
    }

    #[test]
    fn router_save_validates_and_normalizes() {
        let (_dir, store) = fresh();
        let projects = vec![json!({ "id": "p1", "name": "One", "cwd": "/w/one" })];
        let mut r = store.router().clone();
        let x = json!({
            "enabled": true, "safety": "yes", "main": "advise", "advisor": "gpt-5",
            "projects": { "p1": "ai", "p2": "none", "outside": "se", "bad id": "se" },
            "agents": { "p1": [{ "name": " Plan ", "claude": "claude-opus-5-5" }, { "name": "reviewer", "claude": "nope" }], "ghost": [{ "name": "x" }], "outside": [{ "name": "Explore" }] },
            "global": "none", "default": "nope",
            "upstream": " https://gw.example/anthropic// ",
            "tasks": { "bug_fixing": { "claude": "claude-haiku-4-5", "target": { "provider": "openai", "model": "gpt-5" } }, "testing": { "claude": "bad" }, "unknown": { "claude": "claude-x" } }
        });
        assert_eq!(apply_router(&store, &mut r, Some(&x), &projects), Ok(false));
        assert_eq!(r["enabled"], true);
        assert_eq!(r["safety"], false);
        assert_eq!(r["main"], "advise");
        assert_eq!(r["advisor"], Value::Null);
        assert_eq!(r["projects"], json!({ "p1": "ai", "p2": "none" }));
        assert_eq!(r["agents"], json!({ "p1": [{ "name": "Plan", "claude": "claude-opus-5-5" }, { "name": "reviewer", "claude": null }], "outside": [{ "name": "Explore", "claude": null }] }));
        assert_eq!(r["global"], "none");
        assert_eq!(r["default"], Value::Null);
        assert_eq!(r["upstream"], "https://gw.example/anthropic");
        assert_eq!(r["tasks"]["bug_fixing"], json!({ "claude": "claude-haiku-4-5", "target": { "provider": "openai", "model": "gpt-5" } }));
        assert_eq!(r["tasks"]["testing"]["claude"], Value::Null);
        assert!(r["tasks"].get("unknown").is_none());

        // Bỏ gán project, bỏ danh sách sub agent.
        let x = json!({ "projects": { "p1": null }, "agents": { "p1": [] } });
        assert_eq!(apply_router(&store, &mut r, Some(&x), &projects), Ok(false));
        assert_eq!(r["projects"], json!({ "p2": "none" }));
        assert_eq!(r["agents"], json!({ "outside": [{ "name": "Explore", "claude": null }] }));
        // Không có gì để lưu cũng không sao.
        assert_eq!(apply_router(&store, &mut r, None, &projects), Ok(false));
    }

    #[test]
    fn router_save_errors_use_the_node_messages() {
        let (_dir, store) = fresh();
        let projects = vec![json!({ "id": "p1" })];
        let run = |x: Value| apply_router(&store, &mut store.router().clone(), Some(&x), &projects);
        let many: Vec<Value> = (0..51).map(|i| json!({ "name": format!("a{i}") })).collect();
        assert_eq!(run(json!({ "agents": { "p1": many } })).unwrap_err(), "A project can have up to 50 sub agents");
        assert_eq!(
            run(json!({ "agents": { "p1": [{ "name": "has space" }] } })).unwrap_err(),
            "\"has space\" can't be a sub agent name: use letters, digits and - _ . : only, up to 64 characters"
        );
        assert_eq!(run(json!({ "agents": { "p1": [{ "name": "Plan" }, { "name": "plan" }] } })).unwrap_err(), "This project already has a sub agent named plan");
        assert_eq!(run(json!({ "upstream": "gw.example" })).unwrap_err(), "The upstream URL must start with http(s)://");
        assert_eq!(run(json!({ "judge": { "provider": "openai", "model": "gpt-5" } })).unwrap_err(), "Add this provider under AI Hub › Providers first");
        assert_eq!(run(json!({ "judge": { "provider": "claude", "model": "  " } })), Ok(true));
    }

    #[test]
    fn midnight_is_today() {
        let m = local_midnight_ms();
        let now = now_ms();
        assert!(m <= now && now - m < 25 * 3_600_000);
    }
}
