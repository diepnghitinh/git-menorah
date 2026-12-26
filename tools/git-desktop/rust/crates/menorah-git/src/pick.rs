//! Hộp chọn thư mục của hệ điều hành. macOS: đường dẫn mặc định đi qua argv, không ghép vào
//! chuỗi AppleScript — khỏi lo dấu nháy trong tên thư mục.

use crate::ctx::Ctx;
use crate::util::R;
use serde_json::Value;

const PICK_TIMEOUT: u64 = 5 * 60 * 1000;

// Windows: FolderBrowserDialog qua PowerShell. Đường dẫn và lời nhắc đi qua biến môi trường,
// không ghép vào mã PowerShell. Form TopMost làm chủ để hộp không chìm sau cửa sổ app; stdout
// đặt UTF-8 để tên thư mục có dấu (tiếng Việt, CJK) không vỡ. Bấm Huỷ → không in gì.
#[cfg(windows)]
const PICK_PS: &str = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = $env:MENORAH_PICK_PROMPT; $d.SelectedPath = $env:MENORAH_PICK_FROM; $d.ShowNewFolderButton = $true; $o = New-Object System.Windows.Forms.Form -Property @{ TopMost = $true }; if ($d.ShowDialog($o) -eq [System.Windows.Forms.DialogResult]::OK) { [Console]::Out.Write($d.SelectedPath) }";

#[cfg(windows)]
pub(crate) async fn pick_folder(ctx: &Ctx, prompt: &str) -> R<Value> {
    use crate::exec::{hide_window, run_child};
    use serde_json::json;
    let mut cmd = tokio::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-STA", "-ExecutionPolicy", "Bypass", "-Command", PICK_PS])
        .env("MENORAH_PICK_FROM", &ctx.home)
        .env("MENORAH_PICK_PROMPT", prompt);
    hide_window(&mut cmd);
    let r = run_child(cmd, PICK_TIMEOUT, None, None).await;
    if !r.ok {
        let why = if r.err.trim().is_empty() { "powershell.exe failed".to_string() } else { r.err.trim().to_string() };
        crate::util::bail!("Could not open the folder picker: {why}");
    }
    let path = String::from_utf8_lossy(&r.out).trim().to_string();
    Ok(if path.is_empty() { json!({ "cancelled": true }) } else { json!({ "path": path }) })
}

#[cfg(target_os = "macos")]
pub(crate) async fn pick_folder(ctx: &Ctx, prompt: &str) -> R<Value> {
    use crate::exec::run_child;
    use serde_json::json;
    let mut cmd = tokio::process::Command::new("osascript");
    cmd.args([
        "-e", "on run argv",
        "-e", "activate",
        "-e", "return POSIX path of (choose folder with prompt (item 2 of argv) default location (POSIX file (item 1 of argv)))",
        "-e", "end run",
        ctx.home.as_str(), prompt,
    ]);
    let r = run_child(cmd, PICK_TIMEOUT, None, None).await;
    if r.ok {
        let out = String::from_utf8_lossy(&r.out).trim().to_string();
        return Ok(json!({ "path": out.strip_suffix('/').unwrap_or(&out) }));
    }
    if r.err.contains("-128") {
        return Ok(json!({ "cancelled": true })); // bấm Huỷ
    }
    let why = if r.err.trim().is_empty() { "osascript failed".to_string() } else { r.err.trim().to_string() };
    crate::util::bail!("Could not open the folder picker: {why}")
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) async fn pick_folder(_ctx: &Ctx, _prompt: &str) -> R<Value> {
    crate::util::bail!("The folder picker is not available on this system — paste the path instead.")
}
