//! Where things live on disk.
//!
//! User data stays in the folder the Electron build used (`…/GitMenorah`), so projects, canvases
//! and settings carry over. Static files (the app shell, the Git pages, xterm, Monaco) come from
//! the bundle's `Resources` folder, or straight from the source tree in a dev build.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Paths {
    /// `~/Library/Application Support/GitMenorah` · `%APPDATA%\GitMenorah`
    pub user: PathBuf,
    pub workspace: PathBuf,
    pub canvas: PathBuf,
    pub uploads: PathBuf,
    pub bin: PathBuf,
    /// The shell pages served at `menorah://app/`.
    pub app_dir: PathBuf,
    /// `git.html`, `review.html`, `ui/` — served by the Git server.
    pub tools_dir: PathBuf,
    /// Folder holding `xterm`, `addon-fit`, `addon-unicode11`, `addon-web-links`.
    pub xterm_dir: PathBuf,
    /// `monaco-editor/min`.
    pub monaco_dir: PathBuf,
}

pub fn home() -> PathBuf {
    #[cfg(windows)]
    let h = std::env::var_os("USERPROFILE");
    #[cfg(not(windows))]
    let h = std::env::var_os("HOME");
    h.map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn user_data() -> PathBuf {
    if let Some(d) = std::env::var_os("MENORAH_USER_DATA") {
        return PathBuf::from(d);
    }
    #[cfg(target_os = "macos")]
    {
        home().join("Library").join("Application Support").join("GitMenorah")
    }
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home().join("AppData").join("Roaming")).join("GitMenorah")
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join("GitMenorah")
    }
}

/// Resource root: has `app/`, `tools/` and `node_modules/`.
fn resource_root() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("MENORAH_RESOURCES") {
        return Some(PathBuf::from(d));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    // GitMenorah.app/Contents/MacOS/gitmenorah → Contents/Resources; Windows: next to the exe.
    for cand in [dir.join("../Resources"), dir.join("resources"), dir.to_path_buf()] {
        if cand.join("app").join("index.html").is_file() {
            return Some(cand.canonicalize().unwrap_or(cand));
        }
    }
    None
}

impl Paths {
    pub fn resolve() -> Paths {
        let user = user_data();
        let workspace = user.join("workspace");
        let (app_dir, tools_dir, modules) = match resource_root() {
            Some(r) => (r.join("app"), r.join("tools"), r.join("node_modules")),
            None => {
                // Dev build: tools/git-desktop/rust/desktop → tools/git-desktop.
                let desk = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
                let desk = desk.canonicalize().unwrap_or(desk);
                (desk.join("app"), desk.parent().map(Path::to_path_buf).unwrap_or_else(|| desk.clone()), desk.join("node_modules"))
            }
        };
        Paths {
            canvas: workspace.join("canvas"),
            uploads: workspace.join("uploads"),
            bin: user.join("bin"),
            workspace,
            user,
            app_dir,
            tools_dir,
            xterm_dir: modules.join("@xterm"),
            monaco_dir: modules.join("monaco-editor").join("min"),
        }
    }
}
