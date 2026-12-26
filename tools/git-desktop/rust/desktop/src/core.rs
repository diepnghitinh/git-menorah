//! Shared state of the desktop process: one `Core` behind an `Arc`, managed by Tauri.

use crate::paths::Paths;
use crate::settings::Settings;
use menorah_agentd::Agentd;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter, Manager};

pub const APP_ORIGIN: &str = "menorah://app";
pub const NOTCH_LABEL: &str = "notch";

/// A PTY session alive in agentd, and the windows currently showing it.
#[derive(Default)]
pub struct Session {
    pub viewers: HashSet<String>,
    pub session_id: String,
}

#[derive(Default)]
pub struct WsState {
    /// nodeId → live session
    pub sessions: HashMap<String, Session>,
    /// canvasId → latest canvas document the renderer sent
    pub canvases: HashMap<String, Value>,
    /// projectId → label of the window that has it open
    pub owners: HashMap<String, String>,
    /// window label → wants Secure Keyboard Entry (macOS)
    pub secure_wants: HashSet<String>,
}

pub struct Core {
    pub app: AppHandle,
    pub paths: Paths,
    pub settings: Settings,
    pub git: OnceLock<menorah_git::Server>,
    pub agentd: Agentd,
    pub agentd_error: Mutex<Option<String>>,
    pub hub: OnceLock<menorah_hub::Hub>,
    pub remote: OnceLock<crate::remote_host::RemoteLink>,
    pub ws: Mutex<WsState>,
    pub agents: crate::agents::Store,
    pub zoom: Mutex<f64>,
    pub quitting: std::sync::atomic::AtomicBool,
    pub win_seq: std::sync::atomic::AtomicU32,
    pub menu: Mutex<Option<crate::menu::Checks>>,
}

pub type CoreRef = Arc<Core>;

impl Core {
    pub fn git_origin(&self) -> String {
        self.git.get().map(|g| g.origin()).unwrap_or_default()
    }

    /// Call the in-process Git server like the Electron main process did over HTTP.
    pub async fn git_api(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
        let git = self.git.get().ok_or("The Git server is not running")?;
        git.api(method, path, body).await.map_err(|e| e.message)
    }

    /// Blocking agentd call, off the async runtime's worker threads.
    pub async fn agentd_call(self: &Arc<Self>, op: &'static str, args: Value) -> Result<Value, String> {
        let me = self.clone();
        tauri::async_runtime::spawn_blocking(move || me.agentd.call(op, args)).await.map_err(|e| e.to_string())?
    }

    /// Fire-and-forget agentd call (the Electron build's `agentd.send`).
    pub fn agentd_send(self: &Arc<Self>, op: &'static str, args: Value) {
        let me = self.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let _ = me.agentd.call(op, args);
        });
    }

    pub fn emit_to(&self, label: &str, event: &str, payload: &Value) {
        let _ = self.app.emit_to(tauri::EventTarget::webview_window(label), event, payload);
    }

    /// Send to every app window (not the notch), e.g. `ws:limit-alert`, `ws:agents`.
    pub fn emit_app(&self, event: &str, payload: &Value) {
        for (label, _) in self.app.webview_windows() {
            if label.starts_with("main") {
                self.emit_to(&label, event, payload);
            }
        }
    }

    /// Windows showing a session receive its PTY events.
    pub fn broadcast(&self, node_id: &str, event: &str, payload: &Value) {
        let viewers: Vec<String> = match self.ws.lock().unwrap().sessions.get(node_id) {
            Some(s) => s.viewers.iter().cloned().collect(),
            None => return,
        };
        for label in viewers {
            if self.app.get_webview_window(&label).is_some() {
                self.emit_to(&label, event, payload);
            } else if let Some(s) = self.ws.lock().unwrap().sessions.get_mut(node_id) {
                s.viewers.remove(&label);
            }
        }
    }

    /// Remember a live session and the window that shows it.
    pub fn register_session(&self, node_id: &str, session_id: &str, viewer: Option<&str>) {
        let mut ws = self.ws.lock().unwrap();
        let s = ws.sessions.entry(node_id.to_string()).or_insert_with(|| Session { viewers: HashSet::new(), session_id: session_id.to_string() });
        if let Some(v) = viewer {
            s.viewers.insert(v.to_string());
        }
    }

    /// Terminal events also go to phones watching through Remote access.
    pub fn tap_remote(&self, node_id: &str, ev: menorah_remote::TermEvent) {
        if let Some(r) = self.remote.get() {
            r.tap(node_id, ev);
        }
    }

    /// Run `f` on the main thread (AppKit calls) and hand back its result.
    pub async fn on_main<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.app
            .run_on_main_thread(move || {
                let _ = tx.send(f());
            })
            .ok()?;
        rx.await.ok()
    }

    pub fn app_focused(&self) -> bool {
        self.app.webview_windows().iter().any(|(l, w)| l.starts_with("main") && w.is_focused().unwrap_or(false))
    }

    pub fn sessions_running(&self) -> usize {
        self.ws.lock().unwrap().sessions.len()
    }

    pub fn has_session(&self, node_id: &str) -> bool {
        self.ws.lock().unwrap().sessions.contains_key(node_id)
    }

    pub fn owner_of(&self, project_id: &str) -> Option<String> {
        self.ws.lock().unwrap().owners.get(project_id).cloned()
    }

    /// `ws:command` to one app window (or the focused / first one).
    pub fn command(&self, label: Option<&str>, cmd: Value) {
        let wins = self.app.webview_windows();
        let target = label
            .map(str::to_string)
            .filter(|l| wins.contains_key(l))
            .or_else(|| wins.iter().find(|(l, w)| l.starts_with("main") && w.is_focused().unwrap_or(false)).map(|(l, _)| l.clone()))
            .or_else(|| {
                let mut ls: Vec<&String> = wins.keys().filter(|l| l.starts_with("main")).collect();
                ls.sort();
                ls.first().map(|l| l.to_string())
            });
        if let Some(l) = target {
            self.emit_to(&l, "ws:command", &cmd);
        }
    }

    /// The saved colour mode: `auto` (follow the system), `light` or `dark`.
    pub fn theme(&self) -> &'static str {
        match self.settings.get("theme").as_str() {
            Some("light") => "light",
            Some("dark") => "dark",
            _ => "auto",
        }
    }

    pub fn info(&self) -> Value {
        let platform = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            o => o,
        };
        json!({
            "gitOrigin": self.git_origin(),
            "platform": platform,
            "home": crate::paths::home().to_string_lossy(),
            "ptyError": *self.agentd_error.lock().unwrap(),
            "agents": { "claude": true, "codex": true },
            "shell": "rust",
            "theme": self.theme(),
            "version": env!("CARGO_PKG_VERSION"),
        })
    }
}
