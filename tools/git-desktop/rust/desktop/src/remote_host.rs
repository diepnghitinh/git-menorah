//! What Remote access (the LAN page for a phone) may ask of the app. It can list agents, read
//! their chat, look at a running terminal and type into it — it can never start a process,
//! create an agent, or reach the Git server.

use crate::core::Core;
use crate::util::s;
use menorah_remote::{Host, Remote, TermEvent};
use serde_json::{json, Value};
use std::sync::{Arc, Weak};

pub struct RemoteLink(pub Remote);

impl RemoteLink {
    pub fn tap(&self, node_id: &str, ev: TermEvent) {
        if self.0.has_taps() {
            self.0.push(node_id, ev);
        }
    }
}

struct AppHost {
    core: Weak<Core>,
}

impl AppHost {
    fn core(&self) -> Result<Arc<Core>, String> {
        self.core.upgrade().ok_or_else(|| "The app is shutting down".to_string())
    }
}

impl Host for AppHost {
    fn agents(&self) -> Result<Vec<Value>, String> {
        let core = self.core()?;
        let v = tauri::async_runtime::block_on(crate::workspace::agent_list(&core))?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    fn chat(&self, q: Value) -> Result<Value, String> {
        self.core()?.agentd.call(
            "chat-read",
            json!({ "nodeId": s(&q, "nodeId"), "agent": s(&q, "agent"), "sessionId": s(&q, "sessionId"), "offset": q["offset"].as_f64().unwrap_or(0.0) as i64 }),
        )
    }

    fn peek(&self, node_id: &str) -> Result<Value, String> {
        self.core()?.agentd.call("pty-peek", json!({ "nodeId": node_id }))
    }

    fn write(&self, node_id: &str, data: &str) -> bool {
        let Ok(core) = self.core() else { return false };
        // Only into a session that is already running — never start one from here.
        if !core.has_session(node_id) {
            return false;
        }
        core.agentd.call("pty-write", json!({ "nodeId": node_id, "data": data })).is_ok()
    }

    fn store_load(&self) -> Value {
        self.core().map(|c| c.settings.get("remote")).unwrap_or(Value::Null)
    }

    fn store_save(&self, value: Value) {
        if let Ok(c) = self.core() {
            c.settings.set("remote", value);
        }
    }

    fn log(&self, msg: &str) {
        eprintln!("{msg}");
    }
}

/// Off at every start; Settings → Remote access turns it on.
pub fn create(core: &Arc<Core>) -> RemoteLink {
    RemoteLink(Remote::new(menorah_remote::Options {
        app_dir: core.paths.app_dir.clone(),
        xterm_dir: core.paths.xterm_dir.clone(),
        host: Arc::new(AppHost { core: Arc::downgrade(core) }),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }))
}
