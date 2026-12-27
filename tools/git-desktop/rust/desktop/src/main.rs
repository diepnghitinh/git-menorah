//! GitMenorah — desktop shell.
//!
//! One process holds everything the Electron build spread over three: the window shell (Tauri),
//! the Git server (`menorah-git`, HTTP on 127.0.0.1 for the Git and Review pages), the PTY and
//! transcript helper (`menorah-agentd`), AI Hub (`menorah-hub`) and Remote access
//! (`menorah-remote`). Run as `gitmenorah hook …` / `gitmenorah codex-notify …` it is the small
//! command Claude Code / Codex call to report a turn — no window, exits at once.

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod agents;
mod cache_watch;
mod core;
mod files;
mod ipc;
mod links;
#[cfg(target_os = "macos")]
mod mac;
mod menu;
mod notch;
mod notify;
mod paths;
mod proto;
mod remote_host;
#[cfg(debug_assertions)]
mod selftest;
mod settings;
mod updates;
mod util;
mod windows;
mod workspace;

use crate::core::{Core, CoreRef, WsState};
use crate::util::s;
use menorah_remote::TermEvent;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Manager, RunEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

const GIT_PORTS: [u16; 5] = [4991, 4992, 4993, 4994, 4995];

/// One event from agentd (`data`, `exit`, `session`, `auto-accept`, `alert`, `turn`, `status`).
fn on_agentd_event(core: &CoreRef, ev: &str, m: &Value) {
    let node_id = s(m, "nodeId");
    match ev {
        "data" => {
            core.broadcast(node_id, "ws:pty-data", &json!({ "nodeId": node_id, "data": m["data"] }));
            core.tap_remote(node_id, TermEvent::Data { data: s(m, "data").to_string(), end: m["end"].as_u64() });
        }
        "exit" => {
            let code = m["code"].as_i64().unwrap_or(0);
            core.broadcast(node_id, "ws:pty-exit", &json!({ "nodeId": node_id, "code": code }));
            core.ws.lock().unwrap().sessions.remove(node_id);
            core.tap_remote(node_id, TermEvent::Exit { code });
            agents::on_exit(core, node_id);
        }
        "session" => {
            let sid = s(m, "sessionId");
            if let Some(sess) = core.ws.lock().unwrap().sessions.get_mut(node_id) {
                sess.session_id = sid.to_string();
            }
            core.broadcast(node_id, "ws:pty-session", &json!({ "nodeId": node_id, "sessionId": sid }));
            core.tap_remote(node_id, TermEvent::Session { session_id: sid.to_string() });
            agents::on_session(core, node_id, sid);
        }
        "auto-accept" => core.broadcast(node_id, "ws:pty-auto-accepted", &json!({ "nodeId": node_id, "count": m["count"] })),
        "alert" => core.emit_app("ws:limit-alert", &m["msg"]),
        "turn" => agents::on_turn(core, m),
        "status" => core.emit_app("ws:session-status", m),
        _ => {}
    }
}

/// agentd gone: every session went with it. Tell the windows, so nothing stays "Running".
fn on_agentd_gone(core: &CoreRef) {
    let ids: Vec<String> = core.ws.lock().unwrap().sessions.keys().cloned().collect();
    for id in ids {
        core.broadcast(&id, "ws:pty-exit", &json!({ "nodeId": id, "code": -1 }));
        core.tap_remote(&id, TermEvent::Exit { code: -1 });
        core.ws.lock().unwrap().sessions.remove(&id);
        agents::on_exit(core, &id);
    }
}

fn git_missing(app: &AppHandle) {
    let detail = if cfg!(target_os = "macos") {
        "GitMenorah runs the git on this Mac. Install it with the Xcode Command Line Tools (xcode-select --install), Homebrew (brew install git) or the installer from git-scm.com, then open GitMenorah again."
    } else if cfg!(windows) {
        "GitMenorah runs the git on this PC. Install Git for Windows from git-scm.com, then open GitMenorah again."
    } else {
        "GitMenorah runs the git on this machine. Install it with your package manager, then open GitMenorah again."
    };
    let handle = app.clone();
    app.dialog()
        .message(detail)
        .title("Git is not installed")
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::OkCancelCustom("Download Git".into(), "Quit".into()))
        .show(move |download| {
            if download {
                let _ = handle.opener().open_url("https://git-scm.com/downloads", None::<&str>);
            }
            handle.exit(0);
        });
}

fn fatal(app: &AppHandle, detail: String) {
    let handle = app.clone();
    app.dialog().message(detail).title("GitMenorah").kind(MessageDialogKind::Error).show(move |_| handle.exit(1));
}

/// Projects for AI Hub: id, name and folder of every project in the workspace.
fn hub_projects(core: &std::sync::Weak<Core>) -> Vec<Value> {
    core.upgrade().map(|c| workspace::projects(&c)).unwrap_or_default()
}

fn boot(app: &AppHandle, paths: paths::Paths) -> Result<(), String> {
    for d in [&paths.user, &paths.workspace, &paths.canvas, &paths.uploads, &paths.bin] {
        let _ = std::fs::create_dir_all(d);
    }
    let settings = settings::Settings::load(paths.user.join("settings.json"));
    // The colour mode chosen in the app, before any window exists.
    app.set_theme(match settings.get("theme").as_str() {
        Some("light") => Some(tauri::Theme::Light),
        Some("dark") => Some(tauri::Theme::Dark),
        _ => None,
    });

    if menorah_git::git_version(&[]).is_none() {
        git_missing(app);
        return Ok(());
    }

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let (agentd, events) = menorah_agentd::Agentd::start(menorah_agentd::Options { bin_dir: paths.bin.clone(), hook_exe: exe, state_dir: paths.workspace.join("agentd") });
    let zoom = settings.get("zoom").as_f64().filter(|z| (0.5..=3.0).contains(z)).unwrap_or(1.0);
    let core: CoreRef = Arc::new(Core {
        app: app.clone(),
        agents: agents::Store::load(paths.workspace.join("agents.json")),
        paths,
        settings,
        git: OnceLock::new(),
        agentd,
        agentd_error: Mutex::new(None),
        hub: OnceLock::new(),
        remote: OnceLock::new(),
        ws: Mutex::new(WsState::default()),
        zoom: Mutex::new(zoom),
        quitting: AtomicBool::new(false),
        win_seq: AtomicU32::new(0),
        menu: Mutex::new(None),
    });
    app.manage(core.clone());

    // The Git server: same pages and API as tools/git-server.mjs, on the first free port.
    let git = tauri::async_runtime::block_on(menorah_git::start(menorah_git::Options {
        ports: GIT_PORTS.to_vec(),
        tools_dir: core.paths.tools_dir.clone(),
        xterm_dir: Some(core.paths.xterm_dir.clone()),
        monaco_dir: Some(core.paths.monaco_dir.clone()),
        vnkey: None,
        conf_path: None,
        path_extra: vec![core.paths.bin.clone()],
    }));
    match git {
        Ok(server) => {
            let _ = core.git.set(server);
        }
        Err(e) => {
            fatal(app, format!("The Git server could not start: {e}"));
            return Ok(());
        }
    }

    // agentd events → windows, phones, agent records.
    {
        let core = core.clone();
        std::thread::Builder::new()
            .name("agentd-events".into())
            .spawn(move || {
                for ev in events {
                    on_agentd_event(&core, &ev.ev, &ev.data);
                }
                if !core.quitting.load(Ordering::SeqCst) {
                    *core.agentd_error.lock().unwrap() = Some("The terminal helper stopped".into());
                    on_agentd_gone(&core);
                }
            })
            .map_err(|e| e.to_string())?;
    }
    // In-process agentd is ready as soon as `start` returns; a hook gate that could not bind only
    // turns turn reporting off (sessions then fall back to the transcript).
    if core.agentd.ready()["ctx"]["url"].as_str().unwrap_or("").is_empty() {
        eprintln!("agentd: the local hook gate could not start — turn hooks are off");
    }
    let _ = core.agentd.call("limits-set", ipc::saved_limits(&core));
    workspace::push_all_canvases(&core);
    workspace::install_cli(&core);

    // AI Hub (providers, Inference Router, usage). The app works without it.
    {
        let weak = Arc::downgrade(&core);
        let opts = menorah_hub::Options {
            dir: core.paths.workspace.join("ai-hub"),
            secrets: Arc::new(menorah_hub::KeychainStore::new()),
            projects: Arc::new(move || hub_projects(&weak)),
            log: Arc::new(|m: &str| eprintln!("{m}")),
            // None: $CLAUDE_CONFIG_DIR, then ~/.claude.
            claude_dir: None,
        };
        match tauri::async_runtime::block_on(menorah_hub::Hub::start(opts)) {
            Ok(h) => {
                let _ = core.hub.set(h);
            }
            Err(e) => eprintln!("ai-hub: {e}"),
        }
    }
    let _ = core.remote.set(remote_host::create(&core));

    agents::reconcile(&core);
    agents::watch(&core);
    notch::set(&core, core.settings.on_by_default("notch"));
    notch::watch(&core);
    cache_watch::set(&core, core.settings.on_by_default("cacheNotify"));
    match menu::build(&core) {
        Ok(m) => {
            let _ = app.set_menu(m);
        }
        Err(e) => eprintln!("menu: {e}"),
    }
    updates::start(&core);
    let _first = windows::create_window(&core, "git=", 0.0, None).map_err(|e| e.to_string())?;
    #[cfg(debug_assertions)]
    selftest::run(&_first);
    Ok(())
}

fn shutdown(app: &AppHandle) {
    let Some(core) = app.try_state::<CoreRef>().map(|c| c.inner().clone()) else { return };
    core.quitting.store(true, Ordering::SeqCst);
    core.agentd.shutdown();
    tauri::async_runtime::block_on(async {
        if let Some(r) = core.remote.get() {
            r.0.shutdown().await;
        }
        if let Some(h) = core.hub.get() {
            h.shutdown().await;
        }
    });
    if let Some(g) = core.git.get() {
        g.shutdown();
    }
}

fn main() {
    // `gitmenorah hook …` — called by Claude Code / Codex from a session GitMenorah opened.
    // The whole argv: `run_subcommand` looks at argv[1]. Miss it and every hook / status line starts
    // a second app, which the single-instance plugin turns into "bring the window to the front".
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = menorah_agentd::run_subcommand(&args) {
        std::process::exit(code);
    }

    let paths = paths::Paths::resolve();
    let served = paths.clone();
    let app = tauri::Builder::default()
        // One instance: two Git servers writing the same repository cannot see each other's lock.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(core) = app.try_state::<CoreRef>() {
                match windows::main_windows(&core).first() {
                    Some(w) => {
                        let _ = w.unminimize();
                        let _ = w.show();
                        let _ = w.set_focus();
                    }
                    None => {
                        let _ = windows::create_window(&core, "git=", 0.0, None);
                    }
                }
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .register_uri_scheme_protocol("menorah", move |_ctx, req| proto::handle(&served, &req))
        .invoke_handler(tauri::generate_handler![ipc::ws, ipc::ws_send])
        .on_menu_event(|app, event| {
            if let Some(core) = app.try_state::<CoreRef>() {
                menu::handle(&core, event.id().as_ref());
            }
        })
        .setup(move |app| {
            if let Err(e) = boot(app.handle(), paths) {
                fatal(app.handle(), e);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("GitMenorah could not start");

    app.run(|app, event| match event {
        // macOS keeps the app (and its terminals) alive with no window; Quit goes through the menu.
        RunEvent::ExitRequested { code: None, api, .. } => {
            let quitting = app.try_state::<CoreRef>().map(|c| c.quitting.load(Ordering::SeqCst)).unwrap_or(true);
            if cfg!(target_os = "macos") && !quitting {
                api.prevent_exit();
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { has_visible_windows, .. } => {
            if !has_visible_windows {
                if let Some(core) = app.try_state::<CoreRef>() {
                    if windows::main_windows(&core).is_empty() {
                        let _ = windows::create_window(&core, "git=", 0.0, None);
                    }
                }
            }
        }
        RunEvent::Exit => shutdown(app),
        _ => {}
    });
}
