//! App windows: the page is `menorah://app/index.html`, the bridge (bridge.js) is injected as an
//! initialization script, and navigation is fenced to the app page and the local Git server.

use crate::core::{CoreRef, APP_ORIGIN};
use crate::util::{read_json, s};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{Manager, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

const BRIDGE: &str = include_str!("bridge.js");

pub fn main_windows(core: &CoreRef) -> Vec<WebviewWindow> {
    let mut v: Vec<WebviewWindow> = core.app.webview_windows().into_iter().filter(|(l, _)| l.starts_with("main")).map(|(_, w)| w).collect();
    v.sort_by(|a, b| a.label().cmp(b.label()));
    v
}

fn bounds_file(core: &CoreRef) -> std::path::PathBuf {
    core.paths.user.join("window.json")
}

fn save_bounds(core: &CoreRef, win: &WebviewWindow) {
    if win.is_minimized().unwrap_or(false) || win.is_fullscreen().unwrap_or(false) {
        return;
    }
    let file = bounds_file(core);
    let mut b = read_json(&file).filter(Value::is_object).unwrap_or_else(|| json!({ "width": 1440, "height": 900 }));
    let maximized = win.is_maximized().unwrap_or(false);
    b["maximized"] = json!(maximized);
    // While maximized the normal bounds are unknown here: keep the last ones.
    if !maximized {
        let scale = win.scale_factor().unwrap_or(1.0);
        if let (Ok(p), Ok(sz)) = (win.outer_position(), win.inner_size()) {
            b["x"] = json!((p.x as f64 / scale).round());
            b["y"] = json!((p.y as f64 / scale).round());
            b["width"] = json!((sz.width as f64 / scale).round());
            b["height"] = json!((sz.height as f64 / scale).round());
        }
    }
    let _ = std::fs::create_dir_all(&core.paths.user);
    let _ = std::fs::write(file, b.to_string());
}

fn system_dark() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::util::run_out("defaults", &["read", "-g", "AppleInterfaceStyle"]).map(|v| v.trim() == "Dark").unwrap_or(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

fn theme_of(mode: &str) -> Option<Theme> {
    match mode {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    }
}

/// System / Light / Dark chosen in the app applies to every page (prefers-color-scheme).
/// The one way to change it, from the View menu, Settings or the Git toolbar: it is saved, the
/// menu's check marks move, and every window hears `ws:theme` to redraw its own picker.
pub fn set_theme(core: &CoreRef, mode: &str) {
    if !matches!(mode, "auto" | "light" | "dark") {
        return;
    }
    core.app.set_theme(theme_of(mode));
    if core.settings.get("theme").as_str() != Some(mode) {
        core.settings.set("theme", json!(mode));
    }
    crate::menu::sync_theme(core);
    core.emit_app("ws:theme", &json!(mode));
}

/// Secure Keyboard Entry is held only while the window that asked for it is focused.
pub fn apply_secure_input(core: &CoreRef) {
    #[cfg(target_os = "macos")]
    {
        let wants: Vec<String> = core.ws.lock().unwrap().secure_wants.iter().cloned().collect();
        let on = core.app.webview_windows().iter().any(|(l, w)| wants.contains(l) && w.is_focused().unwrap_or(false));
        let _ = core.app.run_on_main_thread(move || crate::mac::secure_input(on));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = core;
}

fn is_app_url(url: &str) -> bool {
    url.starts_with(&format!("{APP_ORIGIN}/")) || url.starts_with("http://menorah.app/")
}

fn same_origin(core: &CoreRef, url: &tauri::Url) -> bool {
    let origin = core.git_origin();
    !origin.is_empty() && format!("{}://{}:{}", url.scheme(), url.host_str().unwrap_or(""), url.port_or_known_default().unwrap_or(0)) == origin
}

fn open_external(core: &CoreRef, url: &str) {
    if url.starts_with("http://") || url.starts_with("https://") {
        let _ = core.app.opener().open_url(url, None::<&str>);
    }
}

/// Where a frame may go: the app page, the local Git server, and blank / blob documents the
/// pages create themselves. Anything else is refused; web links open in the system browser.
pub fn may_navigate(core: &CoreRef, url: &tauri::Url) -> bool {
    let text = url.as_str();
    if is_app_url(text) || same_origin(core, url) || matches!(url.scheme(), "about" | "blob") {
        return true;
    }
    open_external(core, text);
    false
}

fn git_query(query: &str) -> String {
    // Only the `git` value of the Git tab's query survives, as in the Electron build.
    tauri::Url::parse(&format!("http://x/?{query}")).ok().and_then(|u| u.query_pairs().find(|(k, _)| k == "git").map(|(_, v)| v.into_owned())).unwrap_or_default()
}

/// `query` is the Git tab's query (`git=` or `git=<repo>`); `view` the tab to open first.
pub fn create_window(core: &CoreRef, query: &str, offset: f64, view: Option<&str>) -> tauri::Result<WebviewWindow> {
    let n = core.win_seq.fetch_add(1, Ordering::SeqCst);
    let label = if n == 0 { "main".to_string() } else { format!("main-{n}") };
    let first = offset == 0.0;
    let b = read_json(&bounds_file(core)).unwrap_or_else(|| json!({ "width": 1440, "height": 900 }));
    let width = b["width"].as_f64().filter(|w| *w >= 400.0).unwrap_or(1440.0);
    let height = b["height"].as_f64().filter(|h| *h >= 300.0).unwrap_or(900.0);

    let mut url = tauri::Url::parse(&format!("{APP_ORIGIN}/index.html")).expect("app url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("git", &git_query(query));
        if let Some(v) = view {
            q.append_pair("view", v);
        }
    }
    let zoom = *core.zoom.lock().unwrap();
    let dark = match core.theme() {
        "dark" => true,
        "light" => false,
        _ => system_dark(),
    };
    let (nav, opener) = (core.clone(), core.clone());
    let mut wb = WebviewWindowBuilder::new(&core.app, &label, WebviewUrl::CustomProtocol(url))
        .title("GitMenorah")
        .inner_size(width, height)
        .min_inner_size(900.0, 560.0)
        .visible(false)
        .background_color(if dark { tauri::window::Color(0x0f, 0x13, 0x18, 255) } else { tauri::window::Color(0xf6, 0xf7, 0xf9, 255) })
        .initialization_script(format!("window.__MENORAH_ZOOM__ = {zoom};\n{BRIDGE}"))
        // Tauri's own drop handler swallows HTML5 drag-and-drop (branch drags in the Git page,
        // screenshot cards on the canvas). Paths of dropped files come from the pasteboard instead.
        .disable_drag_drop_handler()
        .devtools(true)
        .on_navigation(move |u| may_navigate(&nav, u))
        .on_new_window(move |u, _features| {
            // The pages open a tab with window.open: another repo (?git=…) becomes an app window,
            // an .html file viewed as a web page (/git-view/…) a plain one, web links the browser.
            let core = opener.clone();
            if same_origin(&core, &u) {
                tauri::async_runtime::spawn(async move {
                    if u.path().starts_with("/git-view/") {
                        let _ = create_viewer(&core, u);
                    } else {
                        let q = u.query().unwrap_or("git=").to_string();
                        let off = 28.0 * main_windows(&core).len() as f64;
                        let _ = create_window(&core, &q, off, Some("git"));
                    }
                });
            } else {
                open_external(&core, u.as_str());
            }
            NewWindowResponse::Deny
        });
    if let (Some(x), Some(y)) = (b["x"].as_f64(), b["y"].as_f64()) {
        wb = wb.position(x + offset, y + offset);
    }
    #[cfg(target_os = "macos")]
    {
        // No title bar: the traffic lights sit at the head of the left rail, which drags the window.
        wb = wb.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true).traffic_light_position(tauri::LogicalPosition::new(14.0, 16.0));
    }
    let hint = core.clone();
    wb = wb.on_page_load(move |win, payload| {
        if payload.event() != PageLoadEvent::Finished {
            return;
        }
        let _ = win.show();
        let zoom = *hint.zoom.lock().unwrap();
        if (zoom - 1.0).abs() > 0.001 {
            let _ = win.set_zoom(zoom);
        }
        if win.label() == "main" && !HINTED.swap(true, Ordering::SeqCst) {
            let (core, label) = (hint.clone(), win.label().to_string());
            tauri::async_runtime::spawn(async move { first_run_hint(&core, &label).await });
        }
    });
    let win = wb.build()?;
    if first && b["maximized"].as_bool().unwrap_or(false) {
        let _ = win.maximize();
    }

    let (core2, win2) = (core.clone(), win.clone());
    let moves = std::sync::Arc::new(AtomicU64::new(0));
    win.on_window_event(move |e| match e {
        WindowEvent::Resized(_) | WindowEvent::Moved(_) if first => {
            // Save once the window has been still for a moment, not on every pixel.
            let gen = moves.fetch_add(1, Ordering::SeqCst) + 1;
            let (core, win, moves) = (core2.clone(), win2.clone(), moves.clone());
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(400)).await;
                if moves.load(Ordering::SeqCst) == gen {
                    save_bounds(&core, &win);
                }
            });
        }
        WindowEvent::Focused(_) => apply_secure_input(&core2),
        WindowEvent::CloseRequested { api, .. } => {
            // Windows / Linux: closing the last window quits, which stops every session — ask first.
            if !cfg!(target_os = "macos") && main_windows(&core2).len() <= 1 && core2.sessions_running() > 0 && !core2.quitting.load(Ordering::SeqCst) {
                api.prevent_close();
                request_quit(&core2);
            }
        }
        WindowEvent::Destroyed => {
            let label = win2.label().to_string();
            {
                let mut ws = core2.ws.lock().unwrap();
                ws.owners.retain(|_, l| *l != label);
                ws.secure_wants.remove(&label);
                for sess in ws.sessions.values_mut() {
                    sess.viewers.remove(&label);
                }
            }
            apply_secure_input(&core2);
        }
        _ => {}
    });
    Ok(win)
}

static HINTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static VIEWERS: AtomicU64 = AtomicU64::new(0);

/// A file of the repo shown as a web page (`/git-view/…`): a plain window, no bridge, fenced to
/// the Git server's origin.
/// A plain window for a page of the Git server's `/git-view/` (an .html file viewed as a web page).
pub fn open_viewer(core: &CoreRef, url: tauri::Url) -> tauri::Result<WebviewWindow> {
    create_viewer(core, url)
}

fn create_viewer(core: &CoreRef, url: tauri::Url) -> tauri::Result<WebviewWindow> {
    let n = VIEWERS.fetch_add(1, Ordering::SeqCst);
    let nav = core.clone();
    let deny = core.clone();
    WebviewWindowBuilder::new(&core.app, format!("view-{n}"), WebviewUrl::External(url))
        .title("GitMenorah")
        .inner_size(1200.0, 860.0)
        .disable_drag_drop_handler()
        .on_navigation(move |u| {
            if same_origin(&nav, u) || matches!(u.scheme(), "about" | "blob") {
                return true;
            }
            open_external(&nav, u.as_str());
            false
        })
        .on_new_window(move |u, _| {
            open_external(&deny, u.as_str());
            NewWindowResponse::Deny
        })
        .build()
}

/// Bring the window that holds the project forward and send it a command (`focus-node`,
/// `focus-agent`). No window holds it: the nearest app window; none at all: a new one.
pub fn go(core: &CoreRef, cmd: Value) {
    let wins = main_windows(core);
    let owner = core.owner_of(s(&cmd, "projectId"));
    let win = owner.and_then(|l| wins.iter().find(|w| w.label() == l).cloned()).or_else(|| wins.first().cloned());
    let win = match win {
        Some(w) => {
            core.command(Some(w.label()), cmd);
            w
        }
        None => {
            let Ok(w) = create_window(core, "git=", 0.0, None) else { return };
            let (core, label) = (core.clone(), w.label().to_string());
            tauri::async_runtime::spawn(async move {
                // The page needs a moment to load and subscribe before it can take the command.
                tokio::time::sleep(Duration::from_millis(1500)).await;
                core.command(Some(&label), cmd);
            });
            w
        }
    };
    let _ = win.unminimize();
    let _ = win.show();
    let _ = win.set_focus();
}

/// Zoom of every app page (View → Zoom In / Out / Actual Size), remembered across runs.
pub fn set_zoom(core: &CoreRef, f: impl Fn(f64) -> f64) {
    let z = {
        let mut z = core.zoom.lock().unwrap();
        *z = (f(*z) * 100.0).round() / 100.0;
        *z = z.clamp(0.5, 3.0);
        *z
    };
    core.settings.set("zoom", json!(z));
    for w in main_windows(core) {
        let _ = w.set_zoom(z);
    }
    core.emit_app("ws:zoom", &json!(z));
}

pub async fn pick_dir(core: &CoreRef, title: &'static str) -> Option<String> {
    let app = core.app.clone();
    tauri::async_runtime::spawn_blocking(move || app.dialog().file().set_title(title).blocking_pick_folder().and_then(|p| p.into_path().ok()).map(|p| p.to_string_lossy().into_owned()))
        .await
        .ok()
        .flatten()
}

pub fn error_box(core: &CoreRef, title: &str, detail: &str) {
    core.app.dialog().message(detail.to_string()).title(title.to_string()).kind(MessageDialogKind::Error).show(|_| {});
}

fn reload_git(core: &CoreRef) {
    // Only the Git iframe reloads — reloading the page would redraw the canvas.
    for w in main_windows(core) {
        core.command(Some(w.label()), json!({ "type": "git-reload" }));
    }
}

pub async fn add_repository(core: &CoreRef) {
    let Some(dir) = pick_dir(core, "Add a git repository").await else { return };
    match core.git_api("POST", "/api/git/extra", Some(json!({ "path": dir }))).await {
        Ok(_) => reload_git(core),
        Err(e) => error_box(core, "Could not add repository", &e),
    }
}

/// A folder holding several repos becomes one project group (named after the folder).
pub async fn add_project_folder(core: &CoreRef) {
    let Some(dir) = pick_dir(core, "Add a folder that contains git repositories").await else { return };
    let name = crate::util::basename(&dir);
    match core.git_api("POST", "/api/git/groups", Some(json!({ "path": dir, "name": name }))).await {
        Ok(_) => reload_git(core),
        Err(e) => error_box(core, "Could not add project folder", &e),
    }
}

async fn first_run_hint(core: &CoreRef, label: &str) {
    let Ok(repos) = core.git_api("GET", "/api/git/repos", None).await else { return };
    if repos.as_array().map(|l| !l.is_empty()).unwrap_or(true) {
        return;
    }
    let app = core.app.clone();
    // Native message boxes carry three buttons at most; "Add Project Folder…" stays in the File menu.
    let pick = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .message("Clone one from a URL, add a git repository on this machine, or a folder that holds several of them (File → Add Project Folder…).")
            .title("No repositories yet")
            .kind(MessageDialogKind::Info)
            .buttons(MessageDialogButtons::YesNoCancelCustom("Clone from URL…".into(), "Add Repository…".into(), "Later".into()))
            .blocking_show_with_result()
    })
    .await;
    use tauri_plugin_dialog::MessageDialogResult as Res;
    match pick {
        Ok(Res::Yes) => core.command(Some(label), json!({ "type": "clone" })),
        Ok(Res::No) => add_repository(core).await,
        Ok(Res::Custom(b)) if b.starts_with("Clone") => core.command(Some(label), json!({ "type": "clone" })),
        Ok(Res::Custom(b)) if b.starts_with("Add") => add_repository(core).await,
        _ => {}
    }
}

/// Quit, asking first when terminals / agents are still running — quitting stops them.
pub fn request_quit(core: &CoreRef) {
    let n = core.sessions_running();
    if n == 0 || core.quitting.load(Ordering::SeqCst) {
        return quit(core);
    }
    let core = core.clone();
    core.app
        .clone()
        .dialog()
        .message("Quitting GitMenorah stops them. Claude Code and Codex sessions can be resumed from the canvas next time.")
        .title(format!("{n} terminal / agent is still running"))
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom("Quit".into(), "Cancel".into()))
        .show(move |ok| {
            if ok {
                quit(&core);
            }
        });
}

fn quit(core: &CoreRef) {
    core.quitting.store(true, Ordering::SeqCst);
    core.app.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_git_value_of_a_query_is_kept() {
        assert_eq!(git_query("git=web-app&x=1"), "web-app");
        assert_eq!(git_query("git="), "");
        assert_eq!(git_query("view=canvas"), "");
        assert_eq!(git_query("git=a%2Fb"), "a/b");
    }

    #[test]
    fn app_urls_are_recognised_by_prefix() {
        assert!(is_app_url("menorah://app/index.html?git="));
        assert!(!is_app_url("menorah://apple/index.html"));
        assert!(!is_app_url("http://127.0.0.1:4991/"));
    }
}
