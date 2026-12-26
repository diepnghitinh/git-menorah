// PTY trên Windows: ConPTY qua portable-pty. Không có nhóm tiến trình kiểu Unix — kill_group = kill.

use std::io::{self, Read, Write};
use std::sync::Mutex;

use portable_pty::{native_pty_system, Child, ChildKiller, CommandBuilder, MasterPty, PtySize};

use crate::lock;
use crate::session::PtyProc;

pub(crate) fn shell_path(env: &dyn Fn(&str) -> Option<String>) -> String {
    // COMSPEC thường là cmd.exe; lệnh agent viết theo cú pháp PowerShell.
    if let Some(c) = env("COMSPEC") {
        let l = c.to_ascii_lowercase();
        if l.contains("powershell") || l.contains("pwsh") {
            return c;
        }
    }
    "powershell.exe".into()
}

// Windows PowerShell 5.1 (powershell.exe) không tự thoát dấu " khi gọi chương trình ngoài; pwsh 7.3+ thì có.
pub(crate) fn legacy_ps(shell: &str) -> bool {
    !shell.to_ascii_lowercase().contains("pwsh")
}

struct WinProc {
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    reader: Mutex<Box<dyn Read + Send>>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    pid: i32,
}

pub(crate) fn spawn_pty(sh: &str, agent_cmd: &str, cwd: &str, env: &[(String, String)], cols: u16, rows: u16) -> Result<Box<dyn PtyProc>, String> {
    let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(|e| e.to_string())?;
    let mut cmd = CommandBuilder::new(sh);
    if !agent_cmd.is_empty() {
        cmd.args(["-NoLogo", "-NoExit", "-Command", agent_cmd]);
    }
    cmd.env_clear();
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.cwd(cwd);
    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let killer = child.clone_killer();
    let pid = child.process_id().map(|p| p as i32).unwrap_or(0);
    drop(pair.slave);
    Ok(Box::new(WinProc {
        master: Mutex::new(Some(pair.master)),
        reader: Mutex::new(reader),
        writer: Mutex::new(Some(writer)),
        child: Mutex::new(Some(child)),
        killer: Mutex::new(killer),
        pid,
    }))
}

impl PtyProc for WinProc {
    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        lock(&self.reader).read(buf)
    }

    fn write(&self, buf: &[u8]) -> io::Result<()> {
        match lock(&self.writer).as_mut() {
            Some(w) => {
                w.write_all(buf)?;
                w.flush()
            }
            None => Err(io::Error::new(io::ErrorKind::BrokenPipe, "pty closed")),
        }
    }

    fn resize(&self, cols: u16, rows: u16) {
        if let Some(m) = lock(&self.master).as_ref() {
            let _ = m.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        }
    }

    fn pid(&self) -> i32 {
        self.pid
    }

    fn kill(&self) {
        let _ = lock(&self.killer).kill();
    }

    fn kill_group(&self) {
        self.kill();
    }

    fn wait(&self) -> i32 {
        let child = lock(&self.child).take();
        match child {
            Some(mut c) => c.wait().map(|st| st.exit_code() as i32).unwrap_or(-1),
            None => -1,
        }
    }

    // Đóng ConPTY: đầu đọc thấy hết dữ liệu.
    fn close(&self) {
        lock(&self.writer).take();
        lock(&self.master).take();
    }
}
