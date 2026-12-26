//! OS notifications. On macOS a click brings the app forward and runs `click` (a `ws:command`
//! for the window that owns the project); elsewhere the notification is shown without a click
//! action.

use crate::core::CoreRef;
use serde_json::Value;

pub struct Note {
    pub title: String,
    pub subtitle: String,
    pub body: String,
    /// `ws:command` to send when the notification is clicked, e.g. `{type:'focus-node', …}`.
    pub click: Option<Value>,
}

pub fn show(core: &CoreRef, note: Note) {
    let core = core.clone();
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            use mac_notification_sys::{Notification, NotificationResponse};
            // Outside a .app bundle (cargo run) the identifier is unknown to the system; the
            // library then posts on behalf of a default app.
            let bundled = std::env::current_exe().map(|p| p.to_string_lossy().contains(".app/Contents/MacOS")).unwrap_or(false);
            if bundled {
                let _ = mac_notification_sys::set_application(&core.app.config().identifier);
            }
            let mut n = Notification::new();
            n.title(&note.title).message(&note.body);
            if !note.subtitle.is_empty() {
                n.subtitle(&note.subtitle);
            }
            if note.click.is_some() {
                n.wait_for_click(true);
            }
            if let Ok(NotificationResponse::Click) = n.send() {
                if let Some(cmd) = note.click {
                    crate::windows::go(&core, cmd);
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &core;
            let body = if note.subtitle.is_empty() { note.body.clone() } else { format!("{}\n{}", note.subtitle, note.body) };
            let _ = notify_rust::Notification::new().appname("GitMenorah").summary(&note.title).body(&body).show();
        }
    });
}
