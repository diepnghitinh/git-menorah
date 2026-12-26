//! The application menu. Most items send a `ws:command` to the focused app window; the page
//! (app.js) does the work. Shortcuts follow the 2.0 layout: Agents ⌘1, Git ⌘2, Canvas ⌘3,
//! New agent ⌘T.

use crate::core::CoreRef;
use crate::{cache_watch, notch, updates, windows};
use serde_json::{json, Value};
use tauri::menu::{AboutMetadata, CheckMenuItem, CheckMenuItemBuilder, Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::{Manager, Wry};
use tauri_plugin_opener::OpenerExt;

/// The checkboxes whose state the app changes or reads back.
pub struct Checks {
    pub notch: Option<CheckMenuItem<Wry>>,
    pub cache: CheckMenuItem<Wry>,
    pub updates: CheckMenuItem<Wry>,
    /// System / Light / Dark, each with its mode.
    pub theme: Vec<(&'static str, CheckMenuItem<Wry>)>,
}

/// Menu id of a colour mode → the mode.
fn theme_for(id: &str) -> Option<&'static str> {
    Some(match id {
        "theme-auto" => "auto",
        "theme-light" => "light",
        "theme-dark" => "dark",
        _ => return None,
    })
}

/// Menu id → the `ws:command` it sends to the focused window.
fn command_for(id: &str) -> Option<Value> {
    Some(match id {
        "settings" => json!({ "type": "settings" }),
        "accounts" => json!({ "type": "settings", "tab": "accounts" }),
        "remote" => json!({ "type": "settings", "tab": "remote" }),
        "new-agent" => json!({ "type": "new-agent", "cli": "claude" }),
        "new-agent-codex" => json!({ "type": "new-agent", "cli": "codex" }),
        "new-terminal" => json!({ "type": "new-node", "agent": "shell" }),
        "new-note" => json!({ "type": "new-node", "kind": "note" }),
        "add-project" => json!({ "type": "add-project" }),
        "clone" => json!({ "type": "clone" }),
        "view-agents" => json!({ "type": "view", "view": "agents" }),
        "view-git" => json!({ "type": "view", "view": "git" }),
        "view-canvas" => json!({ "type": "view", "view": "canvas" }),
        "toggle-side" => json!({ "type": "toggle-side" }),
        "toggle-chat" => json!({ "type": "toggle-chat" }),
        "fit" => json!({ "type": "fit" }),
        _ => return None,
    })
}

fn item(app: &tauri::AppHandle, id: &str, text: &str, accel: Option<&str>) -> tauri::Result<tauri::menu::MenuItem<Wry>> {
    let mut b = MenuItemBuilder::with_id(id, text);
    if let Some(a) = accel {
        b = b.accelerator(a);
    }
    b.build(app)
}

pub fn build(core: &CoreRef) -> tauri::Result<Menu<Wry>> {
    let app = &core.app;
    let mac = cfg!(target_os = "macos");

    let check_updates = item(app, "check-updates", "Check for Updates…", None)?;
    let settings = item(app, "settings", "Settings…", Some("CmdOrCtrl+,"))?;
    let accounts = item(app, "accounts", "Accounts…", None)?;
    let remote = item(app, "remote", "Remote Access…", None)?;
    let quit = item(app, "quit", if mac { "Quit GitMenorah" } else { "Quit" }, Some("CmdOrCtrl+Q"))?;

    let notch_check = if mac { Some(CheckMenuItemBuilder::with_id("notch", "Show Agents at the Notch").checked(core.settings.on_by_default("notch")).build(app)?) } else { None };
    let cache_check = CheckMenuItemBuilder::with_id("cache-notify", "Notify Before Prompt Cache Cools").checked(core.settings.on_by_default("cacheNotify")).build(app)?;
    let auto_check = CheckMenuItemBuilder::with_id("updates-auto", "Check for Updates Automatically").checked(updates::auto(core)).build(app)?;

    let mode = core.theme();
    let mut theme = Vec::new();
    let mut appearance = SubmenuBuilder::new(app, "Appearance");
    for (id, label) in [("theme-auto", "System"), ("theme-light", "Light"), ("theme-dark", "Dark")] {
        let m = theme_for(id).unwrap_or("auto");
        let it = CheckMenuItemBuilder::with_id(id, label).checked(m == mode).build(app)?;
        appearance = appearance.item(&it);
        theme.push((m, it));
    }
    let appearance = appearance.build()?;

    let mut file = SubmenuBuilder::new(app, "File")
        .item(&item(app, "new-window", "New Window", Some("CmdOrCtrl+N"))?)
        .separator()
        .item(&item(app, "new-agent", "New Agent…", Some("CmdOrCtrl+T"))?)
        .item(&item(app, "new-agent-codex", "New Codex Agent…", Some("CmdOrCtrl+Shift+T"))?)
        .item(&item(app, "new-terminal", "New Terminal", Some("CmdOrCtrl+Alt+T"))?)
        .item(&item(app, "new-note", "New Note", None)?)
        .separator()
        .item(&item(app, "add-project", "Open Folder as Project…", None)?)
        .separator()
        .item(&item(app, "clone", "Clone Repository…", Some(if mac { "Cmd+Shift+C" } else { "Ctrl+Alt+C" }))?)
        .item(&item(app, "add-repo", "Add Repository…", Some("CmdOrCtrl+O"))?)
        .item(&item(app, "add-folder", "Add Project Folder…", Some("CmdOrCtrl+Shift+O"))?)
        .separator();
    if mac {
        file = file.close_window();
    } else {
        file = file.item(&settings).item(&accounts).item(&remote).separator().item(&quit);
    }
    let file = file.build()?;

    // Without an Edit menu, Cmd+C / Cmd+V do not work in inputs on macOS.
    let edit = SubmenuBuilder::new(app, "Edit").undo().redo().separator().cut().copy().paste().select_all().build()?;

    let mut view = SubmenuBuilder::new(app, "View")
        .item(&item(app, "view-agents", "Agents", Some("CmdOrCtrl+1"))?)
        .item(&item(app, "view-git", "Git", Some("CmdOrCtrl+2"))?)
        .item(&item(app, "view-canvas", "Canvas", Some("CmdOrCtrl+3"))?)
        .separator()
        .item(&item(app, "toggle-side", "Toggle Sidebar", Some("CmdOrCtrl+B"))?)
        .item(&item(app, "toggle-chat", "Toggle Chat", Some("CmdOrCtrl+J"))?)
        .item(&item(app, "fit", "Fit Canvas", Some("CmdOrCtrl+0"))?);
    if let Some(n) = &notch_check {
        view = view.item(n);
    }
    let view = view
        .item(&cache_check)
        .separator()
        .item(&appearance)
        .separator()
        .item(&item(app, "reload", "Reload", Some("CmdOrCtrl+R"))?)
        .item(&item(app, "devtools", "Toggle Developer Tools", Some(if mac { "Alt+Cmd+I" } else { "Ctrl+Shift+I" }))?)
        .separator()
        .item(&item(app, "zoom-in", "Zoom In", Some("CmdOrCtrl+="))?)
        .item(&item(app, "zoom-out", "Zoom Out", Some("CmdOrCtrl+-"))?)
        .item(&item(app, "zoom-reset", "Actual Size", None)?)
        .separator()
        .fullscreen()
        .build()?;

    let mut window = SubmenuBuilder::new(app, "Window").minimize().maximize();
    if mac {
        window = window.separator().bring_all_to_front();
    } else {
        window = window.close_window();
    }
    let window = window.build()?;

    let mut help = SubmenuBuilder::new(app, "Help");
    if !mac {
        help = help.item(&check_updates);
    }
    let help = help.item(&auto_check).separator().item(&item(app, "release-notes", "Release Notes", None)?).build()?;

    let mut bar = MenuBuilder::new(app);
    if mac {
        let about = AboutMetadata { name: Some("GitMenorah".into()), version: Some(env!("CARGO_PKG_VERSION").into()), ..Default::default() };
        let app_menu = SubmenuBuilder::new(app, "GitMenorah")
            .about(Some(about))
            .item(&check_updates)
            .separator()
            .item(&settings)
            .item(&accounts)
            .item(&remote)
            .separator()
            .services()
            .separator()
            .hide()
            .hide_others()
            .show_all()
            .separator()
            .item(&quit)
            .build()?;
        bar = bar.item(&app_menu);
    }
    let menu = bar.item(&file).item(&edit).item(&view).item(&window).item(&help).build()?;
    *core.menu.lock().unwrap() = Some(Checks { notch: notch_check, cache: cache_check, updates: auto_check, theme });
    Ok(menu)
}

fn focused(core: &CoreRef) -> Option<tauri::WebviewWindow> {
    let wins = windows::main_windows(core);
    wins.iter().find(|w| w.is_focused().unwrap_or(false)).cloned().or_else(|| wins.first().cloned())
}

fn checked(core: &CoreRef, pick: impl Fn(&Checks) -> Option<&CheckMenuItem<Wry>>) -> bool {
    core.menu.lock().unwrap().as_ref().and_then(|c| pick(c).and_then(|i| i.is_checked().ok())).unwrap_or(false)
}

/// Put the check mark on the mode in use. A click toggles the clicked item by itself, so all three are set.
pub fn sync_theme(core: &CoreRef) {
    // The items are cloned out first: `set_checked` waits for the main thread, which may want this lock.
    let items = core.menu.lock().unwrap().as_ref().map(|c| c.theme.clone()).unwrap_or_default();
    let mode = core.theme();
    for (m, it) in items {
        let _ = it.set_checked(m == mode);
    }
}

pub fn handle(core: &CoreRef, id: &str) {
    if let Some(mode) = theme_for(id) {
        return windows::set_theme(core, mode);
    }
    if let Some(cmd) = command_for(id) {
        // To the focused app window only — a viewer window or the notch has no page to take it.
        if let Some(w) = windows::main_windows(core).iter().find(|w| w.is_focused().unwrap_or(false)) {
            core.command(Some(w.label()), cmd);
        }
        return;
    }
    match id {
        "quit" => windows::request_quit(core),
        "new-window" => {
            let n = windows::main_windows(core).len() as f64;
            let _ = windows::create_window(core, "git=", 28.0 * n, None);
        }
        "add-repo" => {
            let core = core.clone();
            tauri::async_runtime::spawn(async move { windows::add_repository(&core).await });
        }
        "add-folder" => {
            let core = core.clone();
            tauri::async_runtime::spawn(async move { windows::add_project_folder(&core).await });
        }
        "check-updates" => {
            let core = core.clone();
            tauri::async_runtime::spawn(async move { updates::check(&core, true).await });
        }
        "updates-auto" => updates::set_auto(core, checked(core, |c| Some(&c.updates))),
        "notch" => {
            let on = checked(core, |c| c.notch.as_ref());
            core.settings.set("notch", json!(on));
            notch::set(core, on);
        }
        "cache-notify" => {
            let on = checked(core, |c| Some(&c.cache));
            core.settings.set("cacheNotify", json!(on));
            cache_watch::set(core, on);
        }
        "release-notes" => {
            let _ = core.app.opener().open_url(updates::RELEASES, None::<&str>);
        }
        "reload" => {
            if let Some(w) = focused(core) {
                let _ = w.reload();
            }
        }
        "devtools" => {
            if let Some(w) = core.app.webview_windows().values().find(|w| w.is_focused().unwrap_or(false)).cloned().or_else(|| focused(core)) {
                if w.is_devtools_open() {
                    w.close_devtools();
                } else {
                    w.open_devtools();
                }
            }
        }
        "zoom-in" => windows::set_zoom(core, |z| z + 0.1),
        "zoom-out" => windows::set_zoom(core, |z| z - 0.1),
        "zoom-reset" => windows::set_zoom(core, |_| 1.0),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_commands_carry_the_expected_type() {
        assert_eq!(command_for("view-agents").unwrap()["view"], "agents");
        assert_eq!(command_for("new-agent-codex").unwrap()["cli"], "codex");
        assert_eq!(command_for("accounts").unwrap()["tab"], "accounts");
        assert!(command_for("quit").is_none());
        assert!(command_for("zoom-in").is_none());
    }

    #[test]
    fn appearance_items_carry_a_mode() {
        assert_eq!(theme_for("theme-auto"), Some("auto"));
        assert_eq!(theme_for("theme-dark"), Some("dark"));
        assert_eq!(theme_for("theme-sepia"), None);
        assert!(command_for("theme-dark").is_none());
    }
}
