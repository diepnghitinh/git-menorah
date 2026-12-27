//! Links to local web pages in a terminal: `/abs/report.html`, `~/x.html`, `./out/x.html`,
//! `file:///…/x.html`. The page finds the text (app/termlinks.js) and sends it here with the
//! terminal's folder. A file inside a repository or worktree the Git server knows opens in a
//! viewer window through `/git-view/` (sandboxed, like the Web view of the Review tab); any other
//! page opens in the system browser. Only .html / .htm files — this is not a general launcher.

use crate::core::CoreRef;
use crate::ipc::enc;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tauri_plugin_opener::OpenerExt;

fn is_page(p: &Path) -> bool {
    matches!(p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("html" | "htm"))
}

/// The file a link names, or `None` when it is not an existing .html / .htm file. Relative
/// links resolve against `cwd` (the folder the terminal started in), `~` against `home`.
pub fn resolve(raw: &str, cwd: &str, home: &Path) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains('\0') || raw.len() > 4096 {
        return None;
    }
    let text = match raw.get(..7).filter(|p| p.eq_ignore_ascii_case("file://")) {
        Some(_) => {
            // file://localhost/x and file:///x; the query and fragment are not part of the file.
            let rest = &raw[7..];
            let rest = rest.strip_prefix("localhost").unwrap_or(rest);
            let rest = rest.split(['?', '#']).next().unwrap_or("");
            let path = crate::proto::percent_decode(rest)?;
            // file:///C:/x on Windows.
            if cfg!(windows) && path.len() > 2 && path.as_bytes()[2] == b':' {
                path[1..].to_string()
            } else {
                path
            }
        }
        None => raw.to_string(),
    };
    let path = if text == "~" {
        home.to_path_buf()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(&text).is_absolute() {
        PathBuf::from(&text)
    } else if Path::new(cwd).is_absolute() {
        Path::new(cwd).join(&text)
    } else {
        return None;
    };
    let real = std::fs::canonicalize(path).ok()?;
    (real.is_file() && is_page(&real)).then_some(real)
}

/// `/git-view/<repo>/<wt|~>/work/<path>` for a `locate` answer, or `None` when the file is in no
/// known repository.
fn view_path(loc: &Value) -> Option<String> {
    let (repo, path) = (loc["repo"].as_str()?, loc["path"].as_str()?);
    let wt = loc["wt"].as_str().filter(|w| !w.is_empty()).unwrap_or("~");
    let path = path.split('/').map(enc).collect::<Vec<_>>().join("/");
    Some(format!("/git-view/{}/{}/work/{path}", enc(repo), enc(wt)))
}

/// `open-link` (raw text, terminal folder) → `{ opened: "view" | "browser" }`.
pub async fn open(core: &CoreRef, raw: &str, cwd: &str) -> Result<Value, String> {
    let file = resolve(raw, cwd, &crate::paths::home()).ok_or_else(|| format!("No such page: {raw}"))?;
    let p = file.to_string_lossy().into_owned();
    let loc = core.git_api("GET", &format!("/api/git/locate?path={}", enc(&p)), None).await.unwrap_or(Value::Null);
    let origin = core.git_origin();
    if let (Some(view), false) = (view_path(&loc), origin.is_empty()) {
        let url = tauri::Url::parse(&format!("{origin}{view}")).map_err(|e| e.to_string())?;
        crate::windows::open_viewer(core, url).map_err(|e| e.to_string())?;
        return Ok(json!({ "opened": "view" }));
    }
    core.app.opener().open_path(p, None::<&str>).map_err(|e| e.to_string())?;
    Ok(json!({ "opened": "browser" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_pages_only() {
        let tmp = std::env::temp_dir().join(format!("menorah-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let root = std::fs::canonicalize(&tmp).unwrap();
        std::fs::create_dir_all(root.join("out")).unwrap();
        std::fs::write(root.join("out/report.html"), "<p>r</p>").unwrap();
        std::fs::write(root.join("out/Page.HTM"), "<p>p</p>").unwrap();
        std::fs::write(root.join("out/notes.txt"), "n").unwrap();
        std::fs::write(root.join("a b.html"), "x").unwrap();
        let cwd = root.to_string_lossy().into_owned();
        let home = root.join("out");
        let want = Some(root.join("out/report.html"));
        let abs = root.join("out/report.html").to_string_lossy().into_owned();

        assert_eq!(resolve(&abs, "", &home), want);
        assert_eq!(resolve("out/report.html", &cwd, &home), want);
        assert_eq!(resolve("./out/../out/report.html", &cwd, &home), want);
        assert_eq!(resolve("~/report.html", "", &home), want);
        assert_eq!(resolve(&format!("file://{abs}"), "", &home), want);
        assert_eq!(resolve(&format!("file://localhost{abs}#top"), "", &home), want);
        assert_eq!(resolve(&format!("FILE://{}", root.join("a%20b.html").to_string_lossy()), "", &home), Some(root.join("a b.html")));
        assert_eq!(resolve("out/Page.HTM", &cwd, &home), Some(root.join("out/Page.HTM")));

        // Not a page, missing, a folder, relative with no folder to resolve against.
        assert_eq!(resolve("out/notes.txt", &cwd, &home), None);
        assert_eq!(resolve("out/missing.html", &cwd, &home), None);
        assert_eq!(resolve("out", &cwd, &home), None);
        assert_eq!(resolve("out/report.html", "", &home), None);
        assert_eq!(resolve("out/report.html", "relative/dir", &home), None);
        assert_eq!(resolve("", &cwd, &home), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn view_paths() {
        assert_eq!(view_path(&json!({ "repo": "api", "wt": "", "path": "docs/a b.html" })).as_deref(), Some("/git-view/api/~/work/docs/a%20b.html"));
        assert_eq!(
            view_path(&json!({ "repo": "api-2", "wt": ".worktrees/feat", "path": "out/r.html" })).as_deref(),
            Some("/git-view/api-2/.worktrees%2Ffeat/work/out/r.html")
        );
        assert_eq!(view_path(&json!({})), None);
        assert_eq!(view_path(&Value::Null), None);
    }
}
