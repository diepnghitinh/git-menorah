//! The agent island at the MacBook notch: a frameless, transparent window above the menu bar,
//! centred at the top of the screen that has the notch (the main screen otherwise). Collapsed
//! it is a black pill hugging the notch; the page (notch.html) decides mode and height, this
//! only places the window. macOS only.

use crate::core::CoreRef;
use serde_json::{json, Value};

pub const NOTCH_W: f64 = 190.0; // the notch of a 14"/16" MacBook is 185pt at the default resolution
pub const WING_W: f64 = 46.0; //   each wing: an agent logo + the running mark / session count
pub const OPEN_W: f64 = 580.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub work_height: f64,
    pub bar_h: f64,
    pub has_notch: bool,
}

impl Geo {
    pub fn json(&self) -> Value {
        json!({ "barH": self.bar_h, "hasNotch": self.has_notch, "notchW": if self.has_notch { NOTCH_W } else { 0.0 }, "wingW": WING_W, "openW": OPEN_W })
    }
}

/// Window size for a mode, as in notch.cjs.
pub fn size_for(geo: &Geo, mode: &str, h: f64) -> (f64, f64) {
    let pill_w = if geo.has_notch { NOTCH_W + 2.0 * WING_W } else { 220.0 };
    match mode {
        "pill" => (pill_w, geo.bar_h),
        "peek" => (pill_w.max(460.0), geo.bar_h + 54.0),
        _ => (OPEN_W, (geo.work_height * 0.7).round().min(geo.bar_h + h.floor().max(60.0))),
    }
}

/// Is the pointer over the island? The top edge counts: the pointer stops there at y = 0.
pub fn over(geo: &Geo, mode: &str, h: f64, p: (f64, f64)) -> bool {
    if mode == "hidden" {
        return false;
    }
    let (w, hh) = size_for(geo, mode, h);
    let x = geo.x + (geo.width - w) / 2.0;
    p.0 >= x && p.0 < x + w && p.1 >= geo.y && p.1 < geo.y + hh
}

pub fn bar_height(bar: f64, has_notch: bool) -> f64 {
    if bar > 0.0 {
        bar
    } else if has_notch {
        38.0
    } else {
        25.0
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use crate::core::{APP_ORIGIN, NOTCH_LABEL};
    use std::sync::Mutex;
    use tauri::utils::config::BackgroundThrottlingPolicy;
    use tauri::webview::NewWindowResponse;
    use tauri::{LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindowBuilder};

    struct St {
        geo: Geo,
        mode: String,
        last_h: f64,
    }
    static ST: Mutex<Option<St>> = Mutex::new(None);
    const BRIDGE: &str = include_str!("bridge.js");

    fn measure() -> Option<Geo> {
        let s = crate::mac::notch_screen()?;
        Some(Geo { x: s.x, y: s.y, width: s.width, work_height: s.work_height, bar_h: bar_height(s.bar, s.has_notch), has_notch: s.has_notch })
    }

    pub fn geo_json(_core: &CoreRef) -> Value {
        ST.lock().unwrap().as_ref().map(|s| s.geo.json()).unwrap_or(Value::Null)
    }

    pub fn place(core: &CoreRef, mode: &str, h: f64) {
        if !matches!(mode, "hidden" | "pill" | "peek" | "open") {
            return;
        }
        let Some(win) = core.app.get_webview_window(NOTCH_LABEL) else { return };
        let geo = {
            let mut g = ST.lock().unwrap();
            let Some(st) = g.as_mut() else { return };
            st.mode = mode.to_string();
            st.last_h = h;
            st.geo
        };
        if mode == "hidden" {
            let _ = win.hide();
            return;
        }
        let (w, hh) = size_for(&geo, mode, h);
        let _ = win.set_size(LogicalSize::new(w, hh));
        let _ = win.set_position(LogicalPosition::new((geo.x + (geo.width - w) / 2.0).round(), geo.y));
        if !win.is_visible().unwrap_or(false) {
            let _ = win.show();
        }
    }

    /// Screens changed (lid closed, display plugged in): measure again and tell the page.
    fn refresh(core: &CoreRef) {
        let c = core.clone();
        let _ = core.app.run_on_main_thread(move || {
            let Some(geo) = measure() else { return };
            let (changed, mode, h) = {
                let mut g = ST.lock().unwrap();
                let Some(st) = g.as_mut() else { return };
                let changed = st.geo != geo;
                st.geo = geo;
                (changed, st.mode.clone(), st.last_h)
            };
            if changed {
                c.emit_to(NOTCH_LABEL, "notch:geo", &geo.json());
                if mode != "hidden" {
                    place(&c, &mode, h);
                }
            }
        });
    }

    pub fn set(core: &CoreRef, on: bool) {
        let existing = core.app.get_webview_window(NOTCH_LABEL);
        if !on {
            if let Some(w) = existing {
                let _ = w.destroy();
            }
            *ST.lock().unwrap() = None;
            return;
        }
        if existing.is_some() {
            return;
        }
        let c = core.clone();
        let _ = core.app.run_on_main_thread(move || {
            let Some(geo) = measure() else { return };
            *ST.lock().unwrap() = Some(St { geo, mode: "hidden".into(), last_h: 0.0 });
            let url = tauri::Url::parse(&format!("{APP_ORIGIN}/notch.html")).expect("notch url");
            let built = WebviewWindowBuilder::new(&c.app, NOTCH_LABEL, WebviewUrl::CustomProtocol(url))
                .title("GitMenorah")
                .inner_size(260.0, 40.0)
                .decorations(false)
                .transparent(true)
                .shadow(false)
                .resizable(false)
                .minimizable(false)
                .maximizable(false)
                .closable(false)
                .skip_taskbar(true)
                .focusable(false)
                .focused(false)
                .accept_first_mouse(true)
                .always_on_top(true)
                .visible_on_all_workspaces(true)
                .visible(false)
                .background_throttling(BackgroundThrottlingPolicy::Disabled)
                .initialization_script(BRIDGE)
                .disable_drag_drop_handler()
                .on_navigation(|u| u.as_str().starts_with(&format!("{APP_ORIGIN}/notch.html")))
                .on_new_window(|_, _| NewWindowResponse::Deny)
                .build();
            if let Ok(win) = built {
                if let Ok(ptr) = win.ns_window() {
                    // Above the menu bar and full-screen apps, on every Space.
                    unsafe { crate::mac::make_overlay(ptr) };
                }
            } else {
                *ST.lock().unwrap() = None;
            }
        });
    }

    fn hidden() -> bool {
        ST.lock().unwrap().as_ref().is_some_and(|s| s.mode == "hidden")
    }

    fn shown() -> bool {
        ST.lock().unwrap().as_ref().is_some_and(|s| s.mode != "hidden")
    }

    /// Bring the island back when an agent session opens. WebKit freezes the timers of a page in
    /// a hidden window (within seconds, even with throttling off), so the page cannot notice by
    /// itself: show the pill from here, which thaws it, then have it poll and take over.
    async fn wake(core: &CoreRef) {
        if !hidden() || !core.app.webview_windows().contains_key(NOTCH_LABEL) {
            return;
        }
        let some = crate::workspace::notch_list(core).await.is_ok_and(|l| !l.is_empty());
        if some && hidden() {
            place(core, "pill", 0.0);
            core.emit_to(NOTCH_LABEL, "notch:wake", &Value::Null);
        }
    }

    /// Tell the page when the pointer enters or leaves the island. WebKit only follows the pointer
    /// in the key window when scroll bars are the overlay kind (a trackpad), and the island is
    /// never key, so its own mouseenter / mouseleave cannot be relied on.
    fn watch_pointer(core: &CoreRef) {
        let core = core.clone();
        tauri::async_runtime::spawn(async move {
            let mut was = false;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(if shown() { 100 } else { 500 })).await;
                let st = ST.lock().unwrap().as_ref().map(|s| (s.geo, s.mode.clone(), s.last_h));
                let now = match st {
                    Some((geo, mode, h)) if mode != "hidden" => crate::mac::pointer().is_some_and(|p| over(&geo, &mode, h, p)),
                    _ => false,
                };
                if now != was {
                    was = now;
                    core.emit_to(NOTCH_LABEL, "notch:hover", &json!(now));
                }
            }
        });
    }

    /// While the island exists: wake it for a new session, and look at the screens again every
    /// few seconds (their changes have no event here).
    pub fn watch(core: &CoreRef) {
        watch_pointer(core);
        let core = core.clone();
        tauri::async_runtime::spawn(async move {
            for tick in 1u64.. {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                if ST.lock().unwrap().is_none() {
                    continue;
                }
                wake(&core).await;
                if tick % 3 == 0 {
                    refresh(&core);
                }
            }
        });
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::*;
    pub fn geo_json(_core: &CoreRef) -> Value {
        Value::Null
    }
    pub fn place(_core: &CoreRef, _mode: &str, _h: f64) {}
    pub fn set(_core: &CoreRef, _on: bool) {}
    pub fn watch(_core: &CoreRef) {}
}

pub use imp::{geo_json, place, set, watch};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_follow_the_mode() {
        let g = Geo { x: 0.0, y: 0.0, width: 1512.0, work_height: 900.0, bar_h: 38.0, has_notch: true };
        assert_eq!(size_for(&g, "pill", 0.0), (282.0, 38.0));
        assert_eq!(size_for(&g, "peek", 0.0), (460.0, 92.0));
        assert_eq!(size_for(&g, "open", 300.0), (580.0, 338.0));
        assert_eq!(size_for(&g, "open", 5000.0), (580.0, 630.0));
        assert_eq!(size_for(&g, "open", 10.0), (580.0, 98.0));
        let flat = Geo { has_notch: false, bar_h: 25.0, ..g };
        assert_eq!(size_for(&flat, "pill", 0.0), (220.0, 25.0));
    }

    #[test]
    fn pointer_over_the_island() {
        let g = Geo { x: 0.0, y: 0.0, width: 1728.0, work_height: 1004.0, bar_h: 38.0, has_notch: true };
        assert!(over(&g, "pill", 0.0, (864.0, 0.0)));
        assert!(over(&g, "pill", 0.0, (723.0, 37.0)));
        assert!(!over(&g, "pill", 0.0, (722.0, 10.0)));
        assert!(!over(&g, "pill", 0.0, (864.0, 38.0)));
        assert!(over(&g, "open", 300.0, (600.0, 200.0)));
        assert!(!over(&g, "hidden", 0.0, (864.0, 0.0)));
        // Another display right above this one.
        assert!(!over(&g, "pill", 0.0, (864.0, -1.0)));
    }

    #[test]
    fn bar_height_has_fallbacks() {
        assert_eq!(bar_height(37.0, true), 37.0);
        assert_eq!(bar_height(0.0, true), 38.0);
        assert_eq!(bar_height(0.0, false), 25.0);
    }
}
