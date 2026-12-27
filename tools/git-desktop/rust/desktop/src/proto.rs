//! `menorah://app/…` — the shell pages, read straight from disk (no caching, ⌘R shows edits).
//!
//! Only the host `app` is served. `vendor/<xterm|addon-*>/…` maps to the xterm packages; everything
//! else maps into the `app/` folder. A path that resolves outside its base is a 404.

use crate::paths::Paths;
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};
use tauri::http::{Request, Response, StatusCode};

const VENDOR: &[&str] = &["xterm", "addon-fit", "addon-unicode11", "addon-web-links"];

fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

pub(crate) fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Join `rel` under `base`, refusing anything that is not a plain downward path.
fn safe_join(base: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    let mut depth = 0;
    for c in Path::new(rel).components() {
        match c {
            Component::Normal(p) => {
                out.push(p);
                depth += 1;
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    (depth > 0).then_some(out)
}

/// The file a `menorah://` URL path points at, or `None` (→ 404).
pub fn resolve(paths: &Paths, host: &str, url_path: &str) -> Option<PathBuf> {
    if host != "app" {
        return None;
    }
    let rel = percent_decode(url_path.trim_start_matches('/'))?;
    if rel.contains('\\') || rel.contains('\0') {
        return None;
    }
    let rel = if rel.is_empty() { "index.html".to_string() } else { rel };
    let file = match rel.strip_prefix("vendor/") {
        Some(rest) => {
            let (name, tail) = rest.split_once('/')?;
            if !VENDOR.contains(&name) {
                return None;
            }
            safe_join(&paths.xterm_dir.join(name), tail)?
        }
        None => safe_join(&paths.app_dir, &rel)?,
    };
    file.is_file().then_some(file)
}

fn not_found() -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header("content-type", "text/plain; charset=utf-8")
        .header("cache-control", "no-store")
        .body(Cow::Borrowed(&b"not found"[..]))
        .unwrap()
}

pub fn handle(paths: &Paths, req: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let uri = req.uri();
    // macOS: menorah://app/x · Windows (WebView2): http://menorah.app/x
    let host = uri.host().unwrap_or("");
    let host = if host == "menorah.app" { "app" } else { host };
    let Some(file) = resolve(paths, host, uri.path()) else { return not_found() };
    match std::fs::read(&file) {
        Ok(body) => Response::builder()
            .status(StatusCode::OK)
            .header("content-type", mime(&file))
            .header("cache-control", "no-store")
            .body(Cow::Owned(body))
            .unwrap(),
        Err(_) => not_found(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (PathBuf, Paths) {
        let root = std::env::temp_dir().join(format!("menorah-proto-{}", crate::util::rand64()));
        let app = root.join("app");
        let xterm = root.join("nm").join("@xterm");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(xterm.join("xterm").join("lib")).unwrap();
        std::fs::write(app.join("index.html"), "<html>").unwrap();
        std::fs::write(xterm.join("xterm").join("lib").join("xterm.js"), "x").unwrap();
        std::fs::write(root.join("secret.txt"), "s").unwrap();
        let mut p = Paths::resolve();
        p.app_dir = app;
        p.xterm_dir = xterm;
        (root, p)
    }

    #[test]
    fn serves_app_and_vendor_only() {
        let (root, p) = fixture();
        assert!(resolve(&p, "app", "/index.html").is_some());
        assert!(resolve(&p, "app", "/").is_some());
        assert!(resolve(&p, "app", "/vendor/xterm/lib/xterm.js").is_some());
        assert!(resolve(&p, "app", "/vendor/other/lib/xterm.js").is_none());
        assert!(resolve(&p, "evil", "/index.html").is_none());
        assert!(resolve(&p, "app", "/missing.js").is_none());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn refuses_traversal() {
        let (root, p) = fixture();
        assert!(resolve(&p, "app", "/../secret.txt").is_none());
        assert!(resolve(&p, "app", "/%2e%2e/secret.txt").is_none());
        assert!(resolve(&p, "app", "/vendor/xterm/../../../secret.txt").is_none());
        assert!(resolve(&p, "app", "/..%5csecret.txt").is_none());
        assert!(resolve(&p, "app", "//etc/passwd").is_none());
        std::fs::remove_dir_all(root).ok();
    }
}
