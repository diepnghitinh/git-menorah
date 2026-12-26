// PTY trên macOS / Linux. portable-pty chỉ lo mở PTY và spawn (setsid, gắn tty điều khiển); đọc,
// ghi, đổi cỡ và chờ thoát làm thẳng trên fd: cần đóng được PTY từ luồng khác trong lúc đang đọc
// (con cháu chạy nền còn giữ PTY) mà không kẹt.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

use portable_pty::{native_pty_system, CommandBuilder, PtySize};

use crate::session::PtyProc;
use crate::sys;

const POLL_MS: i32 = 100;

pub(crate) fn shell_path(env: &dyn Fn(&str) -> Option<String>) -> String {
    if let Some(sh) = env("SHELL") {
        return sh;
    }
    if Path::new("/bin/zsh").exists() {
        return "/bin/zsh".into();
    }
    "/bin/bash".into()
}

pub(crate) fn legacy_ps(_shell: &str) -> bool {
    false
}

struct UnixProc {
    fd: RwLock<Option<OwnedFd>>,
    closing: AtomicBool,
    pid: i32,
    reaped: AtomicBool, // đã waitpid xong: pid có thể đã về tay tiến trình khác, đừng gửi tín hiệu nữa
}

// Shell đăng nhập để PATH giống terminal thật (.zprofile, .zshrc). Có lệnh agent thì chạy nó,
// agent thoát thì rơi về shell — node không chết theo.
pub(crate) fn spawn_pty(sh: &str, agent_cmd: &str, cwd: &str, env: &[(String, String)], cols: u16, rows: u16) -> Result<Box<dyn PtyProc>, String> {
    let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(|e| e.to_string())?;
    let mut cmd = CommandBuilder::new(sh);
    if agent_cmd.is_empty() {
        cmd.arg("-l");
    } else {
        cmd.args(["-l", "-i", "-c", &format!("{agent_cmd}; exec \"{sh}\" -l")]);
    }
    cmd.env_clear();
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.cwd(cwd);
    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    let pid = child.process_id().map(|p| p as i32).unwrap_or(0);
    let raw = pair.master.as_raw_fd().ok_or("pty has no file descriptor")?;
    // SAFETY: raw là fd đang mở của master; F_DUPFD_CLOEXEC trả fd mới thuộc về ta.
    let dup = unsafe { libc::fcntl(raw, libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        let e = io::Error::last_os_error().to_string();
        sys::signal_hup(pid);
        return Err(e);
    }
    // SAFETY: dup vừa tạo, chưa ai giữ.
    let fd = unsafe { OwnedFd::from_raw_fd(dup) };
    // SAFETY: fd hợp lệ; chỉ bật O_NONBLOCK.
    unsafe {
        let fl = libc::fcntl(dup, libc::F_GETFL);
        libc::fcntl(dup, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    // Bỏ slave ở tiến trình này (không thì đọc không bao giờ thấy hết) và Child của std — tự waitpid.
    drop(child);
    drop(pair);
    Ok(Box::new(UnixProc { fd: RwLock::new(Some(fd)), closing: AtomicBool::new(false), pid, reaped: AtomicBool::new(false) }))
}

impl UnixProc {
    // Chờ fd sẵn sàng rồi gọi f; None = PTY đã đóng.
    fn with_ready<T>(&self, events: libc::c_short, mut f: impl FnMut(RawFd) -> io::Result<Option<T>>) -> io::Result<Option<T>> {
        loop {
            if self.closing.load(Ordering::SeqCst) {
                return Ok(None);
            }
            // Giữ khoá đọc tối đa một nhịp poll: close() chen vào được giữa hai nhịp.
            let g = self.fd.read().unwrap_or_else(|e| e.into_inner());
            let Some(fd) = g.as_ref().map(|f| f.as_raw_fd()) else { return Ok(None) };
            let mut p = libc::pollfd { fd, events, revents: 0 };
            // SAFETY: p là một pollfd hợp lệ, fd còn mở vì đang giữ khoá đọc.
            let r = unsafe { libc::poll(&mut p, 1, POLL_MS) };
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if r == 0 {
                continue;
            }
            match f(fd) {
                Ok(Some(v)) => return Ok(Some(v)),
                Ok(None) => continue,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl PtyProc for UnixProc {
    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let got = self.with_ready(libc::POLLIN, |fd| {
            // SAFETY: buf là vùng nhớ ghi được dài buf.len().
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n >= 0 {
                return Ok(Some(n as usize));
            }
            let e = io::Error::last_os_error();
            // Linux báo EIO khi phía slave đóng hết — là hết dữ liệu, không phải lỗi.
            if e.raw_os_error() == Some(libc::EIO) {
                return Ok(Some(0));
            }
            Err(e)
        })?;
        Ok(got.unwrap_or(0))
    }

    fn write(&self, mut buf: &[u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let n = self.with_ready(libc::POLLOUT, |fd| {
                // SAFETY: buf là vùng nhớ đọc được dài buf.len().
                let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
                if n >= 0 {
                    Ok(Some(n as usize))
                } else {
                    Err(io::Error::last_os_error())
                }
            })?;
            match n {
                Some(n) => buf = &buf[n..],
                None => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pty closed")),
            }
        }
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) {
        let g = self.fd.read().unwrap_or_else(|e| e.into_inner());
        if let Some(fd) = g.as_ref() {
            let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
            // SAFETY: fd còn mở (đang giữ khoá đọc), ws là winsize hợp lệ.
            unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
        }
    }

    fn pid(&self) -> i32 {
        self.pid
    }

    fn kill(&self) {
        if self.pid > 0 && !self.reaped.load(Ordering::SeqCst) {
            sys::signal_hup(self.pid);
        }
    }

    fn kill_group(&self) {
        if self.pid > 0 && !self.reaped.load(Ordering::SeqCst) {
            sys::signal_hup(-self.pid);
            sys::signal_hup(self.pid);
        }
    }

    fn wait(&self) -> i32 {
        if self.pid <= 0 {
            return -1;
        }
        let mut status: libc::c_int = 0;
        loop {
            // SAFETY: status là biến hợp lệ; pid là con của tiến trình này.
            let r = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            if r == self.pid {
                break;
            }
            if r < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            self.reaped.store(true, Ordering::SeqCst);
            return -1;
        }
        self.reaped.store(true, Ordering::SeqCst);
        if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else if libc::WIFSIGNALED(status) {
            128 + libc::WTERMSIG(status)
        } else {
            -1
        }
    }

    fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.fd.write().unwrap_or_else(|e| e.into_inner()).take();
    }
}
