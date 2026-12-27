//! The two commands the pages can invoke (see bridge.js): `ws` (request → reply) and `ws_send`
//! (fire-and-forget batches, processed in order). Channel names are the Electron build's
//! without the `ws:` prefix.
//!
//! Who may call: only a window whose page is the app itself (`menorah://app/…`). The Git and
//! Review pages run in an iframe on the local HTTP origin and never reach this — Tauri injects
//! the bridge and its invoke key into the main frame only, and rejects remote origins.

use crate::core::{CoreRef, NOTCH_LABEL};
use crate::util::{arg, arg_str, s};
use crate::workspace::{self, R};
use crate::{agents, files, notch, windows};
use menorah_remote::TermEvent;
use serde_json::{json, Value};
use std::path::Path;
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

fn from_app(win: &WebviewWindow) -> bool {
    let url = win.url().map(|u| u.to_string()).unwrap_or_default();
    url.starts_with("menorah://app/") || url.starts_with("http://menorah.app/") || url.starts_with("https://menorah.app/")
}

#[tauri::command]
pub async fn ws(window: WebviewWindow, core: State<'_, CoreRef>, ch: String, args: Option<Vec<Value>>) -> Result<Value, String> {
    if !from_app(&window) {
        return Err("forbidden".into());
    }
    dispatch(&core, &window, &ch, args.unwrap_or_default()).await
}

#[tauri::command]
pub async fn ws_send(window: WebviewWindow, core: State<'_, CoreRef>, items: Vec<(String, Vec<Value>)>) -> Result<(), String> {
    if !from_app(&window) {
        return Err("forbidden".into());
    }
    for (ch, args) in items {
        let _ = dispatch(&core, &window, &ch, args).await;
    }
    Ok(())
}

/// Settings file that points Claude Code at the local Inference Router, when the project has one.
pub fn claude_settings(core: &CoreRef, project_id: Option<String>) -> String {
    let (Some(hub), Some(pid)) = (core.hub.get(), project_id) else { return String::new() };
    hub.claude_settings(&pid).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

async fn pick_folder(core: &CoreRef, win: &WebviewWindow, title: &str, from: Option<String>) -> Option<String> {
    let app = core.app.clone();
    let win = win.clone();
    let title = title.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        let mut d = app.dialog().file().set_title(title).set_can_create_directories(true).set_parent(&win);
        if let Some(dir) = from.filter(|p| Path::new(p).is_dir()) {
            d = d.set_directory(dir);
        }
        d.blocking_pick_folder().and_then(|p| p.into_path().ok()).map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .ok()
    .flatten()
}

async fn start_session(core: &CoreRef, opts: &Value, label: &str) -> R {
    let node_id = s(opts, "nodeId");
    if node_id.is_empty() {
        return Err("nodeId is required".into());
    }
    let cols = opts["cols"].as_f64().unwrap_or(0.0) as i64;
    let rows = opts["rows"].as_f64().unwrap_or(0.0) as i64;
    // An agent of GitMenorah 2.0: folder, CLI and session come from its record, not the page.
    if let Some(rec) = core.agents.get(node_id) {
        if !core.has_session(node_id) && opts["attachOnly"].as_bool().unwrap_or(false) {
            return Ok(json!({ "stopped": true, "sessionId": s(&rec, "sessionId") }));
        }
        return agents::start(core, node_id, label, cols, rows).await;
    }
    let agent = match s(opts, "agent") {
        "" => "shell",
        a => a,
    };
    let settings = if agent == "claude" { claude_settings(core, workspace::project_of(core, node_id, label)) } else { String::new() };
    // Answer permission prompts with "Yes". A caller that does not know the flag (the IDE's Chat
    // pane) gets the one saved on the node.
    let auto = agent != "shell"
        && match opts["autoAccept"].as_bool() {
            Some(b) => b,
            None => workspace::all_nodes(core).iter().find(|x| s(&x.node, "id") == node_id).map(|x| x.node["autoAccept"].as_bool().unwrap_or(false)).unwrap_or(false),
        };
    let r = core
        .agentd_call(
            "pty-start",
            json!({
                "nodeId": node_id, "agent": agent, "cwd": s(opts, "cwd"), "sessionId": s(opts, "sessionId"),
                "cols": cols, "rows": rows, "settings": settings, "autoAccept": auto, "status": true,
            }),
        )
        .await?;
    core.register_session(node_id, s(&r, "sessionId"), Some(label));
    if cols > 0 && rows > 0 {
        core.tap_remote(node_id, TermEvent::Resize { cols: cols as u32, rows: rows as u32 });
    }
    Ok(json!({ "buffer": r["buffer"], "sessionId": r["sessionId"], "attached": r["attached"] }))
}

fn clean_limits(x: &Value) -> Value {
    json!({ "cpu": x["cpu"].as_f64().unwrap_or(0.0).max(0.0), "ramMb": x["ramMb"].as_f64().unwrap_or(0.0).max(0.0) })
}

pub fn saved_limits(core: &CoreRef) -> Value {
    clean_limits(&core.settings.get("limits"))
}

fn obj(v: Value) -> Value {
    if v.is_object() { v } else { json!({}) }
}

pub(crate) fn enc(v: &str) -> String {
    let mut out = String::new();
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// What the shell itself may ask the Git server for the page: reads, plus the review summary and
/// the choice of a repository for a task (POSTs only because of what they carry). Everything that writes goes through the Git page's
/// own dry run → confirm flow, not through here.
fn git_api_allowed(path: &str, has_body: bool) -> bool {
    let route = path.split('?').next().unwrap_or("");
    if !route.starts_with("/api/git/") || path.contains("..") || path.contains('\\') {
        return false;
    }
    if has_body {
        return matches!(route, "/api/git/review/summary" | "/api/git/pick-repo");
    }
    true
}

async fn dispatch(core: &CoreRef, win: &WebviewWindow, ch: &str, a: Vec<Value>) -> R {
    let label = win.label().to_string();
    let is_notch = label == NOTCH_LABEL;
    if ch.starts_with("notch:") != is_notch {
        return Err("forbidden".into());
    }
    let a0 = || arg_str(&a, 0);
    let a1 = || arg_str(&a, 1);
    let a2 = || arg_str(&a, 2);

    #[cfg(debug_assertions)]
    if ch == "selftest" {
        crate::selftest::report(&arg(&a, 0));
        return Ok(Value::Null);
    }
    Ok(match ch {
        // ─── Notch ─────────────────────────────────────────────────────────
        "notch:geo" => notch::geo_json(core),
        "notch:list" => json!({ "items": workspace::notch_list(core).await?, "appFocused": core.app_focused() }),
        "notch:mode" => {
            notch::place(core, &a0(), a.get(1).and_then(Value::as_f64).unwrap_or(0.0));
            Value::Null
        }
        "notch:go" => {
            let it = arg(&a, 0);
            if !s(&it, "nodeId").is_empty() {
                let mut cmd = json!({ "type": "focus-node", "projectId": s(&it, "projectId"), "nodeId": s(&it, "nodeId") });
                if !s(&it, "canvasId").is_empty() {
                    cmd["canvasId"] = json!(s(&it, "canvasId"));
                }
                if core.agents.get(s(&it, "nodeId")).is_some() {
                    cmd = json!({ "type": "focus-agent", "id": s(&it, "nodeId"), "projectId": s(&it, "projectId") });
                }
                windows::go(core, cmd);
            }
            Value::Null
        }

        "info" => core.info(),

        // ─── Projects and canvases ─────────────────────────────────────────
        "projects" => workspace::load_projects(core),
        "project-add" => {
            let mut dir = a0();
            if dir.is_empty() {
                match pick_folder(core, win, "Choose a project folder", None).await {
                    Some(d) => dir = d,
                    None => return Ok(Value::Null),
                }
            }
            workspace::add_project(core, &dir)?
        }
        "project-remove" => workspace::project_remove(core, &a0())?,
        "project-open" => workspace::project_open(core, &a0(), &label)?,
        "canvas-open" => workspace::canvas_open(core, &a0(), &a1(), &label)?,
        "canvas-add" => {
            let opts = match arg(&a, 1) {
                Value::String(name) => json!({ "name": name }),
                v => obj(v),
            };
            let mut cwd = Some(s(&opts, "cwd").to_string()).filter(|c| !c.is_empty());
            if opts["pick"].as_bool().unwrap_or(false) {
                let from = workspace::projects(core).iter().find(|p| s(p, "id") == a0()).map(|p| s(p, "cwd").to_string());
                match pick_folder(core, win, "Choose a folder for the new tab", from).await {
                    Some(d) => cwd = Some(d),
                    None => return Ok(Value::Null),
                }
            }
            workspace::canvas_add(core, &a0(), s(&opts, "name"), cwd, &label)?
        }
        "canvas-rename" => workspace::canvas_rename(core, &a0(), &a1(), &a2(), &label)?,
        "canvas-remove" => workspace::canvas_remove(core, &a0(), &a1(), &label)?,
        "canvas-save" => json!(workspace::canvas_save(core, &a0(), &a1(), arg(&a, 2), &label)),
        "repos" => workspace::repos(core).await,
        "canvas-stats" => workspace::canvas_stats(core, &a0()).await?,

        // ─── PTY ───────────────────────────────────────────────────────────
        "pty-start" => start_session(core, &obj(arg(&a, 0)), &label).await?,
        "pty-state" => {
            let ids = arg(&a, 0).as_array().map(|l| l.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
            workspace::status_of(core, ids).await
        }
        "pty-write" => {
            if let (true, Some(data)) = (core.has_session(&a0()), a.get(1).and_then(Value::as_str)) {
                // Awaited (not fire-and-forget) so keystrokes reach agentd in the order typed.
                let _ = core.agentd_call("pty-write", json!({ "nodeId": a0(), "data": data })).await;
            }
            Value::Null
        }
        "pty-resize" => {
            let cols = a.get(1).and_then(Value::as_f64).unwrap_or(0.0) as i64;
            let rows = a.get(2).and_then(Value::as_f64).unwrap_or(0.0) as i64;
            if core.has_session(&a0()) && cols > 0 && rows > 0 {
                let _ = core.agentd_call("pty-resize", json!({ "nodeId": a0(), "cols": cols, "rows": rows })).await;
                core.tap_remote(&a0(), TermEvent::Resize { cols: cols as u32, rows: rows as u32 });
            }
            Value::Null
        }
        "pty-kill" => {
            workspace::kill_nodes(core, vec![a0()]);
            json!(true)
        }
        "pty-auto" => {
            if core.has_session(&a0()) {
                core.agentd_send("pty-auto", json!({ "nodeId": a0(), "on": arg(&a, 1).as_bool().unwrap_or(false) }));
            }
            Value::Null
        }
        "pty-detach" => {
            if let Some(sess) = core.ws.lock().unwrap().sessions.get_mut(&a0()) {
                sess.viewers.remove(&label);
            }
            Value::Null
        }
        "subagents" => {
            let list: Vec<Value> = arg(&a, 0)
                .as_array()
                .map(|l| l.iter().map(|x| json!({ "nodeId": s(x, "nodeId"), "sessionId": s(x, "sessionId") })).collect())
                .unwrap_or_default();
            core.agentd_call("subagents", json!(list)).await?
        }
        "agent-children" => {
            let list: Vec<Value> = arg(&a, 0)
                .as_array()
                .map(|l| {
                    l.iter()
                        .map(|x| json!({ "nodeId": s(x, "nodeId"), "sessionId": s(x, "sessionId"), "agent": s(x, "agent"), "cwd": s(x, "cwd"), "repo": s(x, "repo") }))
                        .collect()
                })
                .unwrap_or_default();
            core.agentd_call("children", json!(list)).await?
        }
        "subagent-read" => {
            let x = arg(&a, 0);
            let agent_id = match &x["agentId"] {
                Value::String(v) => v.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            core.agentd_call("subagent-read", json!({ "nodeId": s(&x, "nodeId"), "sessionId": s(&x, "sessionId"), "agentId": agent_id, "offset": x["offset"].as_f64().unwrap_or(0.0) as i64 })).await?
        }
        "chat-read" => {
            let x = arg(&a, 0);
            core.agentd_call("chat-read", json!({ "nodeId": s(&x, "nodeId"), "agent": s(&x, "agent"), "sessionId": s(&x, "sessionId"), "offset": x["offset"].as_f64().unwrap_or(0.0) as i64 })).await?
        }

        // ─── Window ────────────────────────────────────────────────────────
        "win-drag" => {
            if a0() == "start" && !win.is_fullscreen().unwrap_or(false) && (cfg!(target_os = "macos") || !win.is_maximized().unwrap_or(false)) {
                let _ = win.start_dragging();
            }
            Value::Null
        }
        "win-zoom" => {
            if !win.is_fullscreen().unwrap_or(false) {
                #[cfg(target_os = "macos")]
                let act = tauri::async_runtime::spawn_blocking(crate::mac::double_click_action).await.unwrap_or_default();
                #[cfg(not(target_os = "macos"))]
                let act = String::new();
                match act.as_str() {
                    "Minimize" => drop(win.minimize()),
                    "None" => {}
                    _ if win.is_maximized().unwrap_or(false) => drop(win.unmaximize()),
                    _ => drop(win.maximize()),
                }
            }
            Value::Null
        }
        "theme" => {
            windows::set_theme(core, &a0());
            Value::Null
        }

        // ─── Files ─────────────────────────────────────────────────────────
        "native-paths" => {
            #[cfg(target_os = "macos")]
            {
                // 'hover': a file drag is over the window, not dropped yet. Volatile files are
                // copied right here, in this round trip — macOS removes a screenshot preview
                // moments after the drop, before the page could ask for a copy.
                let kind = a0();
                let (drag, hover) = (kind != "clipboard", kind == "hover");
                let raw = core.on_main(move || crate::mac::pasteboard_paths(drag)).await.unwrap_or_default();
                if hover {
                    files::forget_hovered(&raw);
                }
                json!(raw.iter().filter_map(|p| files::stash(&core.paths.uploads, p, hover)).collect::<Vec<_>>())
            }
            #[cfg(not(target_os = "macos"))]
            json!([])
        }
        "file-stash" => json!(arg(&a, 0).as_array().map(|l| l.iter().map(|p| files::stash_path(core, p.as_str().unwrap_or(""))).collect::<Vec<_>>()).unwrap_or_default()),
        "file-save" => json!(files::save_b64(core, &a0(), &a1())?),
        "clipboard-image" => {
            let c = core.clone();
            json!(tauri::async_runtime::spawn_blocking(move || files::clipboard_image(&c)).await.ok().flatten())
        }
        "shots" => {
            let c = core.clone();
            tauri::async_runtime::spawn_blocking(move || files::recent_shots(&c)).await.map_err(|e| e.to_string())?
        }
        // A local .html link clicked in a terminal: [text, folder the terminal started in].
        "open-link" => crate::links::open(core, &a0(), &a1()).await?,
        "reveal" => {
            let p = a0();
            if Path::new(&p).is_absolute() && Path::new(&p).exists() {
                use tauri_plugin_opener::OpenerExt;
                let _ = core.app.opener().reveal_item_in_dir(&p);
            }
            Value::Null
        }
        "thumb" => {
            let (p, max) = (a0(), a.get(1).and_then(Value::as_f64));
            json!(tauri::async_runtime::spawn_blocking(move || files::thumb(&p, max)).await.ok().flatten())
        }

        // ─── Agents (canvas terminals) ─────────────────────────────────────
        "agents" => workspace::agent_list(core).await?,
        "agent-usage" => workspace::agent_usage(core).await?,
        "session-status" => core.agentd_call("session-status", Value::Null).await?,
        "cache" => json!(workspace::notch_list(core).await?),

        // ─── Git server relays ─────────────────────────────────────────────
        // Tokens go one way — the server never sends them back.
        "accounts" => core.git_api("GET", "/api/git/accounts", None).await?,
        "accounts-op" => core.git_api("POST", "/api/git/accounts", Some(obj(arg(&a, 0)))).await?,
        "clone" => core.git_api("POST", "/api/git/clone", Some(obj(arg(&a, 0)))).await?,
        "clone-status" => core.git_api("GET", &format!("/api/git/clone?job={}", enc(&a0())), None).await?,
        "git-api" => {
            let path = a0();
            let body = a.get(1).filter(|v| !v.is_null()).cloned();
            if !git_api_allowed(&path, body.is_some()) {
                return Err("forbidden".into());
            }
            core.git_api(if body.is_some() { "POST" } else { "GET" }, &path, body).await?
        }
        "pick-dir" => {
            let x = arg(&a, 0);
            let title = if s(&x, "title").is_empty() { "Choose a folder" } else { s(&x, "title") };
            let from = Some(s(&x, "from").to_string()).filter(|p| Path::new(p).is_dir()).unwrap_or_else(|| crate::paths::home().to_string_lossy().into_owned());
            json!(pick_folder(core, win, title, Some(from)).await)
        }

        "vn-ime" => json!(tauri::async_runtime::spawn_blocking(files::system_vn_ime).await.ok().flatten()),
        "secure-input" => {
            let want = arg(&a, 0).as_bool().unwrap_or(false);
            {
                let mut ws = core.ws.lock().unwrap();
                if want {
                    ws.secure_wants.insert(label.clone());
                } else {
                    ws.secure_wants.remove(&label);
                }
            }
            windows::apply_secure_input(core);
            Value::Null
        }

        // ─── CPU / RAM limits (agentd) ─────────────────────────────────────
        "limits" => core.agentd_call("limits", Value::Null).await?,
        "limits-set" => {
            let r = core.agentd_call("limits-set", clean_limits(&arg(&a, 0))).await?;
            core.settings.set("limits", r["limits"].clone());
            r
        }

        // ─── Remote access ─────────────────────────────────────────────────
        "remote-state" => core.remote.get().ok_or("Remote access is not available")?.0.state().await,
        "remote-set" => core.remote.get().ok_or("Remote access is not available")?.0.set(arg(&a, 0)).await?,
        "remote-rotate" => core.remote.get().ok_or("Remote access is not available")?.0.rotate().await?,

        // ─── Agents 2.0 ────────────────────────────────────────────────────
        "agent-list" => agents::list(core),
        "agent-create" => agents::create(core, &obj(arg(&a, 0)), &label).await?,
        "agent-update" => agents::update(core, &a0(), &obj(arg(&a, 1)))?,
        "agent-start" => {
            let size = arg(&a, 1);
            let dim = |k: &str, d: i64| size[k].as_i64().filter(|n| (2..=1000).contains(n)).unwrap_or(d);
            agents::start(core, &a0(), &label, dim("cols", 120), dim("rows", 36)).await?
        }
        "agent-stop" => agents::stop(core, &a0())?,
        "agent-send" => agents::send(core, &a0(), &a1(), &label).await?,
        "agent-plan" => agents::plan(core, &a0(), &obj(arg(&a, 1))).await?,
        "agent-archive" => agents::archive(core, &a0(), &obj(arg(&a, 1))).await?,
        "agent-restore" => agents::restore(core, &a0(), &obj(arg(&a, 1))).await?,
        "agent-clean" => agents::clean(core, &a0(), &obj(arg(&a, 1))).await?,
        "agent-remove" => agents::remove(core, &a0())?,
        "notify" => {
            let x = arg(&a, 0);
            if !s(&x, "title").is_empty() && !core.app_focused() {
                let click = Some(x["click"].clone()).filter(|c| matches!(s(c, "type"), "focus-agent" | "focus-node" | "view"));
                crate::notify::show(
                    core,
                    crate::notify::Note {
                        title: crate::util::truncate_chars(s(&x, "title"), 120),
                        subtitle: crate::util::truncate_chars(s(&x, "subtitle"), 120),
                        body: crate::util::truncate_chars(s(&x, "body"), 400),
                        click,
                    },
                );
            }
            Value::Null
        }

        // ─── AI Hub ────────────────────────────────────────────────────────
        c if c.starts_with("hub-") => core.hub.get().ok_or("AI Hub is not available")?.handle(c, a).await?,

        _ => return Err(format!("unknown channel: {ch}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_only_relays_reads_to_the_git_server() {
        assert!(git_api_allowed("/api/git/changes?repo=a&wt=b", false));
        assert!(git_api_allowed("/api/git/review/summary", true));
        assert!(git_api_allowed("/api/git/pick-repo", true));
        assert!(!git_api_allowed("/api/git/run", true));
        assert!(!git_api_allowed("/api/git/checkpoint", true));
        assert!(!git_api_allowed("/api/other", false));
        assert!(!git_api_allowed("/api/git/../x", false));
        assert!(!git_api_allowed("http://evil/api/git/x", false));
    }

    #[test]
    fn limits_are_clamped() {
        assert_eq!(clean_limits(&json!({ "cpu": -5, "ramMb": "x" })), json!({ "cpu": 0.0, "ramMb": 0.0 }));
        assert_eq!(clean_limits(&json!({ "cpu": 200, "ramMb": 4096 })), json!({ "cpu": 200.0, "ramMb": 4096.0 }));
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(enc("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
    }
}
