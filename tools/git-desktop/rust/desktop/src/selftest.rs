//! Debug builds only — not compiled into a release.
//!
//! `MENORAH_SELFTEST=<script.js>` evaluates the script in the first window some seconds after it
//! opens (`MENORAH_SELFTEST_DELAY`, default 4), and again whenever the file changes. The script reports with
//! `__TAURI__.core.invoke('ws', {ch: 'selftest', args: [value]})`; each report is one
//! `SELFTEST <json>` line on stderr. Used to check a build end to end without a person watching.

use serde_json::Value;
use std::time::Duration;
use tauri::WebviewWindow;

fn stamp(path: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Evaluates the script once after the delay, then again every time the file changes — so a
/// running build can be probed step by step without restarting it.
pub fn run(win: &WebviewWindow) {
    let Some(path) = std::env::var_os("MENORAH_SELFTEST").map(std::path::PathBuf::from) else { return };
    let delay = std::env::var("MENORAH_SELFTEST_DELAY").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(4);
    let win = win.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(delay));
        let mut seen = None;
        loop {
            let now = stamp(&path);
            if now.is_some() && now != seen {
                seen = now;
                if let Ok(js) = std::fs::read_to_string(&path) {
                    if let Err(e) = win.eval(js) {
                        eprintln!("SELFTEST {}", serde_json::json!({ "evalError": e.to_string() }));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(400));
        }
    });
}

pub fn report(v: &Value) {
    if std::env::var_os("MENORAH_SELFTEST").is_some() {
        eprintln!("SELFTEST {v}");
    }
}
