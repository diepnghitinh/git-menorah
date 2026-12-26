//! Tells the user about a newer release on GitHub (diepnghitinh/git-menorah).
//!
//! It only tells, never installs: the builds are unsigned .dmg / .zip files. A newer release
//! shows its notes and a Download button that opens the file for this machine
//! (GitMenorah-<ver>-macosx-arm64.dmg…), or the release page when there is none.
//!
//! Checked 15 s after start, then every 6 hours. Each version is asked about once per run;
//! "Skip This Version" drops it for good. A network error during an automatic check is silent —
//! only Check for Updates… reports it.

use crate::core::CoreRef;
use crate::util::s;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult};
use tauri_plugin_opener::OpenerExt;

const LATEST: &str = "https://api.github.com/repos/diepnghitinh/git-menorah/releases/latest"; // skips drafts and prereleases
pub const RELEASES: &str = "https://github.com/diepnghitinh/git-menorah/releases";
const FIRST: Duration = Duration::from_secs(15);
const EVERY: Duration = Duration::from_secs(6 * 3600);

static BUSY: AtomicBool = AtomicBool::new(false);
/// Bumped whenever the automatic check is switched; a timer loop from an older switch stops.
static EPOCH: AtomicU64 = AtomicU64::new(0);
static ASKED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// '1.0.10' > '1.0.9'; a tag may start with 'v'. Anything that is not a number (-beta…) counts as 0.
fn parts(v: &str) -> [u64; 3] {
    let v = v.trim();
    let v = v.strip_prefix(['v', 'V']).unwrap_or(v);
    let mut out = [0u64; 3];
    for (i, p) in v.split(['.', '+', '-']).take(3).enumerate() {
        let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
        out[i] = digits.parse().unwrap_or(0);
    }
    out
}

pub fn newer(a: &str, b: &str) -> bool {
    parts(a) > parts(b)
}

/// The download for this machine: `…-macosx-arm64.dmg`, `…-windows-x64.zip`.
pub fn asset_for(rel: &Value, os: &str, arch: &str) -> Option<String> {
    let (plat, ext) = match os {
        "macos" => ("macosx", ".dmg"),
        "windows" => ("windows", ".zip"),
        _ => return None,
    };
    let arch = match arch {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        a => a,
    };
    let want = |arch: &str| {
        let suffix = format!("-{plat}-{arch}{ext}");
        rel["assets"].as_array()?.iter().find(|a| s(a, "name").ends_with(&suffix)).map(|a| s(a, "browser_download_url").to_string()).filter(|u| !u.is_empty())
    };
    // No arm64 build for Windows yet: the x64 one runs there (emulated).
    want(arch).or_else(|| if plat == "windows" { want("x64") } else { None })
}

/// Release notes from GitHub (Markdown, \r\n) → plain text for the dialog.
pub fn notes(body: &str) -> String {
    let mut out = String::new();
    for line in body.replace("\r\n", "\n").lines() {
        let line = if line.starts_with('#') { line.trim_start_matches('#').trim_start() } else { line };
        out.push_str(&line.replace("**", ""));
        out.push('\n');
    }
    let text = out.trim().to_string();
    if text.chars().count() <= 1800 {
        return text;
    }
    let cut: String = text.chars().take(1800).collect();
    let cut = match cut.rfind('\n') {
        Some(i) => &cut[..i],
        None => &cut,
    };
    format!("{cut}\n…")
}

async fn fetch_latest() -> Result<Value, String> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
    let r = client
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", format!("GitMenorah/{}", env!("CARGO_PKG_VERSION")))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = r.status();
    if !status.is_success() {
        return Err(if status.as_u16() == 404 { "No release has been published yet.".into() } else { format!("GitHub answered {}.", status.as_u16()) });
    }
    r.json().await.map_err(|e| e.to_string())
}

fn info(core: &CoreRef, kind: MessageDialogKind, title: &str, detail: String) {
    core.app.dialog().message(detail).title(title.to_string()).kind(kind).show(|_| {});
}

pub async fn check(core: &CoreRef, manual: bool) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    run(core, manual).await;
    BUSY.store(false, Ordering::SeqCst);
}

async fn run(core: &CoreRef, manual: bool) {
    let cur = env!("CARGO_PKG_VERSION");
    let rel = match fetch_latest().await {
        Ok(r) => r,
        Err(e) => {
            if manual {
                info(core, MessageDialogKind::Warning, "Could not check for updates", e);
            }
            return;
        }
    };
    let tag = if s(&rel, "tag_name").is_empty() { s(&rel, "name") } else { s(&rel, "tag_name") };
    let ver = tag.strip_prefix(['v', 'V']).unwrap_or(tag).to_string();
    if ver.is_empty() || !newer(&ver, cur) {
        if manual {
            info(core, MessageDialogKind::Info, "GitMenorah is up to date", format!("You have {cur}, the latest release."));
        }
        return;
    }
    {
        let mut g = ASKED.lock().unwrap();
        let asked = g.get_or_insert_with(HashSet::new);
        if !manual && (asked.contains(&ver) || core.settings.get("skipVersion").as_str() == Some(ver.as_str())) {
            return;
        }
        asked.insert(ver.clone());
    }
    let asset = asset_for(&rel, std::env::consts::OS, std::env::consts::ARCH);
    let body = s(&rel, "body");
    let detail = format!("You have {cur}.{}", if body.is_empty() { String::new() } else { format!("\n\n{}", notes(body)) });
    let first = if asset.is_some() { "Download" } else { "Open Release Page" };
    let app = core.app.clone();
    let title = format!("GitMenorah {ver} is available");
    let pick = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .message(detail)
            .title(title)
            .kind(MessageDialogKind::Info)
            .buttons(MessageDialogButtons::YesNoCancelCustom(first.into(), "Skip This Version".into(), "Later".into()))
            .blocking_show_with_result()
    })
    .await;
    let open = |core: &CoreRef| {
        let url = asset.clone().unwrap_or_else(|| {
            let page = s(&rel, "html_url");
            if page.starts_with("https://") { page.to_string() } else { RELEASES.to_string() }
        });
        if url.starts_with("https://") {
            let _ = core.app.opener().open_url(url, None::<&str>);
        }
    };
    match pick {
        Ok(MessageDialogResult::Yes) => open(core),
        Ok(MessageDialogResult::Custom(b)) if b == first => open(core),
        Ok(MessageDialogResult::No) => core.settings.set("skipVersion", json!(ver)),
        Ok(MessageDialogResult::Custom(b)) if b.starts_with("Skip") => core.settings.set("skipVersion", json!(ver)),
        _ => {}
    }
}

pub fn auto(core: &CoreRef) -> bool {
    core.settings.on_by_default("updateCheck")
}

/// Help → Check for Updates Automatically.
pub fn set_auto(core: &CoreRef, on: bool) {
    core.settings.set("updateCheck", json!(on));
    EPOCH.fetch_add(1, Ordering::SeqCst);
    if on {
        start(core);
    }
}

pub fn start(core: &CoreRef) {
    if !auto(core) {
        return;
    }
    let epoch = EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    let core = core.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST).await;
        while EPOCH.load(Ordering::SeqCst) == epoch {
            check(&core, false).await;
            tokio::time::sleep(EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(newer("1.0.10", "1.0.9"));
        assert!(newer("v2.0.0", "1.9.9"));
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(!newer("1.0.0-beta", "1.0.0"));
        assert!(!newer("0.9", "1.0.0"));
        assert!(newer("2.1", "2.0.5"));
    }

    #[test]
    fn asset_matches_platform_and_arch() {
        let rel = json!({ "assets": [
            { "name": "GitMenorah-2.0.0-macosx-arm64.dmg", "browser_download_url": "https://x/mac-arm" },
            { "name": "GitMenorah-2.0.0-macosx-x64.dmg", "browser_download_url": "https://x/mac-x64" },
            { "name": "GitMenorah-2.0.0-windows-x64.zip", "browser_download_url": "https://x/win-x64" },
        ] });
        assert_eq!(asset_for(&rel, "macos", "aarch64").as_deref(), Some("https://x/mac-arm"));
        assert_eq!(asset_for(&rel, "macos", "x86_64").as_deref(), Some("https://x/mac-x64"));
        assert_eq!(asset_for(&rel, "windows", "aarch64").as_deref(), Some("https://x/win-x64"));
        assert_eq!(asset_for(&rel, "linux", "x86_64"), None);
        assert_eq!(asset_for(&json!({}), "macos", "aarch64"), None);
    }

    #[test]
    fn notes_are_plain_text() {
        assert_eq!(notes("## New\r\n- **Agents** view\r\n\r\n### Fixes\r\n- one"), "New\n- Agents view\n\nFixes\n- one");
        let long = "line\n".repeat(600);
        let n = notes(&long);
        assert!(n.ends_with("\n…"));
        assert!(n.chars().count() <= 1802);
    }
}
