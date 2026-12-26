//! Dropped / pasted files, screenshots, thumbnails and the Vietnamese-IME probe.

use crate::core::Core;
use crate::util::run_out;
use base64::Engine;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

fn stamp() -> String {
    // Local time without a date crate: ask the C library.
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (y, mo, d, h, mi, sec) = local_parts(now as i64);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{sec:02}")
}

#[cfg(unix)]
fn local_parts(t: i64) -> (i32, u32, u32, u32, u32, u32) {
    #[repr(C)]
    struct Tm {
        tm_sec: i32,
        tm_min: i32,
        tm_hour: i32,
        tm_mday: i32,
        tm_mon: i32,
        tm_year: i32,
        tm_wday: i32,
        tm_yday: i32,
        tm_isdst: i32,
        tm_gmtoff: std::os::raw::c_long,
        tm_zone: *const std::os::raw::c_char,
    }
    extern "C" {
        fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
    }
    let mut tm: Tm = unsafe { std::mem::zeroed() };
    unsafe { localtime_r(&t, &mut tm) };
    (tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32, tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32)
}

#[cfg(not(unix))]
fn local_parts(t: i64) -> (i32, u32, u32, u32, u32, u32) {
    // UTC fallback (civil-from-days); the stamp only has to be unique and sortable.
    let days = t.div_euclid(86400);
    let rem = t.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    ((y + i64::from(m <= 2)) as i32, m as u32, d as u32, (rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32)
}

/// Screenshot previews on macOS live in TemporaryItems and vanish right away; "Copy Media" files
/// sit in another app's container. Copy such files to uploads/ so the agent can still read them.
fn is_volatile(p: &str) -> bool {
    let sep = |c: char| c == '/' || c == '\\';
    let parts: Vec<&str> = p.split(sep).collect();
    // A folder whose name starts with one of these, somewhere before the file name.
    let hit = parts
        .iter()
        .take(parts.len().saturating_sub(1))
        .skip(1)
        .any(|seg| ["TemporaryItems", "NSIRD_screencaptureui", "Containers"].iter().any(|k| seg.starts_with(k)));
    hit || p.contains(&format!("{0}T{0}", std::path::MAIN_SEPARATOR))
}

/// A copy made of a volatile file: what was copied, and where to.
struct Stashed {
    src: String,
    len: u64,
    mtime: Option<SystemTime>,
    dest: PathBuf,
    at: Instant,
    /// Made while the drag only hovered over the window; removed again when no drop follows.
    hover: bool,
}

static STASHED: Mutex<Vec<Stashed>> = Mutex::new(Vec::new());

/// The path to hand on for `p`: `p` itself, or its copy in `uploads` when `p` is volatile.
/// A copy is remembered, so asking again returns the same one — also once the original is gone,
/// which is the point: a screenshot preview is copied while the drag hovers (`hover`), and macOS
/// removes it moments after the drop. `None`: a volatile file that is gone and was never copied.
pub fn stash(uploads: &Path, p: &str, hover: bool) -> Option<String> {
    if p.is_empty() {
        return None;
    }
    if !is_volatile(p) {
        return Some(p.to_string());
    }
    let meta = std::fs::metadata(p).ok();
    if meta.as_ref().is_some_and(|m| !m.is_file()) {
        return Some(p.to_string());
    }
    // Held across the copy: a drop that arrives while the hover is still copying waits for it.
    let mut memo = STASHED.lock().unwrap();
    if let Some(i) = memo.iter().position(|e| e.src == p) {
        let e = &mut memo[i];
        let same = meta.as_ref().map_or(true, |m| m.len() == e.len && m.modified().ok() == e.mtime);
        if same && e.dest.is_file() {
            e.hover &= hover;
            return Some(e.dest.to_string_lossy().into_owned());
        }
        memo.remove(i);
    }
    let meta = meta?;
    let name: String = crate::util::basename(p).split_whitespace().collect::<Vec<_>>().join("-");
    let dest = uploads.join(format!("{}-{}", stamp(), name));
    if std::fs::create_dir_all(uploads).is_err() || std::fs::copy(p, &dest).is_err() {
        return Some(p.to_string());
    }
    if memo.len() >= 64 {
        memo.remove(0);
    }
    let out = dest.to_string_lossy().into_owned();
    memo.push(Stashed { src: p.to_string(), len: meta.len(), mtime: meta.modified().ok(), dest, at: Instant::now(), hover });
    Some(out)
}

/// A drag that only passed over the window left its copy behind. Once the pasteboard names other
/// files (`now`: a new drag is hovering), remove the copies no drop has claimed.
pub fn forget_hovered(now: &[String]) {
    if now.is_empty() {
        return;
    }
    STASHED.lock().unwrap().retain(|e| {
        if !e.hover || e.at.elapsed() < Duration::from_secs(5) || now.contains(&e.src) {
            return true;
        }
        let _ = std::fs::remove_file(&e.dest);
        false
    });
}

/// `file-stash`: the page is about to use `p`. Never drops a path — a file that cannot be copied
/// is handed on as it is.
pub fn stash_path(core: &Core, p: &str) -> String {
    for e in STASHED.lock().unwrap().iter_mut().filter(|e| e.dest == Path::new(p)) {
        e.hover = false;
    }
    stash(&core.paths.uploads, p, false).unwrap_or_else(|| p.to_string())
}

/// File name pieces for uploads/: a safe extension (default `.png`) and a short safe base name.
fn upload_name(name: &str) -> (String, String) {
    let path = Path::new(name);
    let ext = path.extension().and_then(|e| e.to_str()).map(|e| format!(".{e}")).unwrap_or_else(|| ".png".into());
    let ext: String = ext.to_lowercase().chars().filter(|c| *c == '.' || c.is_ascii_alphanumeric() || *c == '_').collect();
    let stem = path.file_stem().and_then(|e| e.to_str()).unwrap_or("image");
    let mut base = String::new();
    let mut gap = false;
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' {
            base.push(c);
            gap = false;
        } else if !gap {
            base.push('-');
            gap = true;
        }
    }
    let base: String = base.chars().take(40).collect();
    (if base.is_empty() { "image".into() } else { base }, ext)
}

pub fn save_bytes(core: &Core, bytes: &[u8], name: &str) -> Result<String, String> {
    std::fs::create_dir_all(&core.paths.uploads).map_err(|e| e.to_string())?;
    let (base, ext) = upload_name(name);
    let dest = core.paths.uploads.join(format!("{}-{base}{ext}", stamp()));
    std::fs::write(&dest, bytes).map_err(|e| e.to_string())?;
    Ok(dest.to_string_lossy().into_owned())
}

pub fn save_b64(core: &Core, b64: &str, name: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| e.to_string())?;
    save_bytes(core, &bytes, name)
}

/// An image on the clipboard that has no file behind it (screenshot, Copy Image) → uploads/.
pub fn clipboard_image(core: &Core) -> Option<String> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let img = cb.get_image().ok()?;
    let rgba = image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(rgba).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    save_bytes(core, &png, "clipboard.png").ok()
}

// ─── Recent screenshots ────────────────────────────────────────────────────

static SHOT_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

fn screenshot_dir() -> PathBuf {
    if let Some(d) = SHOT_DIR.lock().unwrap().clone() {
        return d;
    }
    let home = crate::paths::home();
    let dir = if cfg!(target_os = "macos") {
        let desk = home.join("Desktop");
        match run_out("defaults", &["read", "com.apple.screencapture", "location"]).filter(|o| !o.is_empty()) {
            Some(o) => {
                let d = match o.strip_prefix('~') {
                    Some(rest) => PathBuf::from(format!("{}{rest}", home.to_string_lossy())),
                    None => PathBuf::from(o),
                };
                if d.exists() { d } else { desk }
            }
            None => desk,
        }
    } else {
        [home.join("Pictures").join("Screenshots"), home.join("OneDrive").join("Pictures").join("Screenshots")]
            .into_iter()
            .find(|d| d.exists())
            .unwrap_or_else(|| home.join("Pictures"))
    };
    *SHOT_DIR.lock().unwrap() = Some(dir.clone());
    dir
}

fn is_image_name(n: &str) -> bool {
    let l = n.to_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|e| l.ends_with(e))
}

const SHOT_PREFIXES: &[&str] = &["screenshot", "screen shot", "ảnh màn hình", "bildschirmfoto", "capture", "snip"];

/// Screenshots of the last 3 days (the OS screenshot folder + uploads/), newest first, at most 12.
pub fn recent_shots(core: &Core) -> Value {
    let mut out: Vec<(f64, Value)> = Vec::new();
    let now = SystemTime::now();
    for (dir, uploads) in [(screenshot_dir(), false), (core.paths.uploads.clone(), true)] {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !is_image_name(&name) {
                continue;
            }
            if !uploads && !SHOT_PREFIXES.iter().any(|p| name.to_lowercase().starts_with(p)) {
                continue;
            }
            let Ok(mtime) = e.metadata().and_then(|m| m.modified()) else { continue };
            if now.duration_since(mtime).unwrap_or_default() >= Duration::from_secs(3 * 86400) {
                continue;
            }
            let ms = mtime.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
            out.push((ms, json!({ "path": e.path().to_string_lossy(), "name": name, "mtime": ms })));
        }
    }
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    Value::Array(out.into_iter().take(12).map(|x| x.1).collect())
}

/// A data URL of an image, scaled down to `max` px wide (64…2400, default 640).
pub fn thumb(p: &str, max: Option<f64>) -> Option<String> {
    if !is_image_name(p) {
        return None;
    }
    let bytes = std::fs::read(p).ok()?;
    let cap = max.filter(|m| *m > 0.0).unwrap_or(640.0).clamp(64.0, 2400.0) as u32;
    let b64 = |mime: &str, data: &[u8]| format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(data));
    let fmt = image::guess_format(&bytes).ok()?;
    let (w, _) = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format().ok()?.into_dimensions().ok()?;
    if w <= cap {
        // Small enough: hand the file over as is (keeps GIF animation, costs no re-encode).
        return Some(b64(fmt.to_mime_type(), &bytes));
    }
    let img = image::load_from_memory(&bytes).ok()?;
    let h = (img.height() as f64 * cap as f64 / img.width() as f64).round().max(1.0) as u32;
    let small = img.resize_exact(cap, h, image::imageops::FilterType::Triangle);
    let mut png = Vec::new();
    small.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(b64("image/png", &png))
}

// ─── Vietnamese IME of the machine ─────────────────────────────────────────

const VN_IMES: &[(&str, &str)] = &[
    ("unikey", "UniKey"),
    ("openkey", "OpenKey"),
    ("evkey", "EVKey"),
    ("gotiengviet", "GoTiengViet"),
    ("xkey", "XKey"),
    ("labankey", "Laban Key"),
    ("laban key", "Laban Key"),
    ("vietkey", "VietKey"),
    ("phtv", "PHTV"),
    ("ibus-engine-bam", "IBus Vietnamese"),
    ("ibus-engine-uni", "IBus Vietnamese"),
    ("fcitx-bam", "Fcitx Vietnamese"),
    ("fcitx-uni", "Fcitx Vietnamese"),
    ("fcitx5-bam", "Fcitx Vietnamese"),
    ("fcitx5-uni", "Fcitx Vietnamese"),
];

pub fn match_vn_ime(process_names: &[String]) -> Option<&'static str> {
    VN_IMES.iter().find(|(pre, _)| process_names.iter().any(|n| n.to_lowercase().starts_with(pre))).map(|(_, name)| *name)
}

static VN_IME: Mutex<Option<(Instant, Option<&'static str>)>> = Mutex::new(None);

/// UniKey, OpenKey, EVKey… run as their own process and rewrite keys before they reach the app.
/// When one is running the terminal's built-in typing steps aside. Cached for 15 s.
pub fn system_vn_ime() -> Option<&'static str> {
    if let Some((at, name)) = *VN_IME.lock().unwrap() {
        if at.elapsed() < Duration::from_secs(15) {
            return name;
        }
    }
    let out = if cfg!(windows) {
        run_out("tasklist", &["/fo", "csv", "/nh"])
    } else if cfg!(target_os = "macos") {
        run_out("ps", &["-axco", "comm="])
    } else {
        run_out("ps", &["-eo", "comm="])
    }
    .unwrap_or_default();
    let names: Vec<String> = out
        .lines()
        .map(|l| {
            let l = l.trim();
            // tasklist CSV: "name.exe","pid",… → name.exe
            match l.strip_prefix('"').and_then(|r| r.split_once('"')) {
                Some((first, _)) => first.to_string(),
                None => l.to_string(),
            }
        })
        .collect();
    let hit = match_vn_ime(&names);
    *VN_IME.lock().unwrap() = Some((Instant::now(), hit));
    hit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volatile_paths() {
        assert!(is_volatile("/var/folders/ab/T/TemporaryItems/NSIRD_screencaptureui_x/Shot.png"));
        assert!(is_volatile("/Users/me/Library/Containers/org.telegram/Data/tmp/a.jpg"));
        assert!(!is_volatile("/Users/me/Desktop/Screenshot.png"));
        assert!(!is_volatile("/Users/me/src/Containers.png"));
    }

    #[test]
    fn stash_outlives_the_original() {
        let root = std::env::temp_dir().join(format!("menorah-stash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (src_dir, uploads) = (root.join("TemporaryItems").join("NSIRD_screencaptureui_ab"), root.join("uploads"));
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("Screenshot 2026 at 10.00.00.png");
        std::fs::write(&src, b"png").unwrap();
        let src = src.to_string_lossy().into_owned();

        // Copied while the drag hovers; the drop gets the same copy although the preview is gone.
        let copy = stash(&uploads, &src, true).unwrap();
        assert!(copy.starts_with(&*uploads.to_string_lossy()) && copy.ends_with("-Screenshot-2026-at-10.00.00.png"));
        std::fs::remove_file(&src).unwrap();
        assert_eq!(stash(&uploads, &src, false).as_deref(), Some(copy.as_str()));
        assert_eq!(std::fs::read(&copy).unwrap(), b"png");

        // Gone and never copied: nothing to hand on. Not volatile: handed on untouched.
        let lost = src_dir.join("lost.png").to_string_lossy().into_owned();
        assert_eq!(stash(&uploads, &lost, false), None);
        assert_eq!(stash(&uploads, "/Users/me/Desktop/a.png", false).as_deref(), Some("/Users/me/Desktop/a.png"));

        // A hover nobody dropped is cleaned up by the next drag — a claimed copy never is.
        let other = src_dir.join("other.png");
        std::fs::write(&other, b"x").unwrap();
        let other = other.to_string_lossy().into_owned();
        let hovered = stash(&uploads, &other, true).unwrap();
        STASHED.lock().unwrap().iter_mut().for_each(|e| e.at -= Duration::from_secs(6));
        forget_hovered(&["/somewhere/else.png".to_string()]);
        assert!(!Path::new(&hovered).exists() && Path::new(&copy).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn upload_names_are_safe() {
        assert_eq!(upload_name("My Photo (1).PNG"), ("My-Photo-1-".to_string(), ".png".to_string()));
        assert_eq!(upload_name(""), ("image".to_string(), ".png".to_string()));
        assert_eq!(upload_name("../../etc/passwd"), ("passwd".to_string(), ".png".to_string()));
        let (b, e) = upload_name("a.sh;rm -rf");
        assert!(!b.contains('/') && !e.contains(';') && !e.contains(' '));
    }

    #[test]
    fn vn_ime_detection() {
        assert_eq!(match_vn_ime(&["Finder".into(), "OpenKey".into()]), Some("OpenKey"));
        assert_eq!(match_vn_ime(&["UniKeyNT.exe".into()]), Some("UniKey"));
        assert_eq!(match_vn_ime(&["zsh".into()]), None);
    }

    #[test]
    fn thumb_rejects_non_images() {
        assert!(thumb("/etc/passwd", None).is_none());
        assert!(thumb("/no/such/file.png", None).is_none());
    }
}
