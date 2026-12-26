//! Chạy `git` (và vài lệnh khác) bằng mảng tham số, không qua shell — như `execFile` của bản gốc.

use crate::ctx::Ctx;
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

pub(crate) const MAX_BUFFER: usize = 8 * 1024 * 1024;
pub(crate) const T_DEFAULT: u64 = 15000;

// Lệnh nhận đường dẫn từ trang coi đường dẫn là tên tệp thật, không phải pattern:
// `:(glob)**/.env` không lọt qua bộ lọc tệp bí mật, `*` không stage nhầm cả loạt. Chỉ bật
// cho các lệnh này — `stash -u` hay hook commit (lint-staged) dùng pathspec nội bộ như `:/`,
// gặp chế độ literal là hỏng ngầm (stash xong tệp mới vẫn nằm nguyên).
const PATH_CMDS: [&str; 5] = ["add", "restore", "clean", "diff", "show"];

// Worktree hay nối symlink vào chỗ của submodule (libs, schemas mượn từ cây chính để chạy thử).
// git từ chối: `status` và `diff` không giới hạn đường dẫn chết với "expected submodule path …
// not to be a symbolic link". Hai lệnh chỉ đọc đó chạy lại một lần với diff.ignoreSubmodules=all.
const SUBMODULE_RETRY: [&str; 2] = ["status", "diff"];

/// Kết quả một lệnh git: `code` là số, `"timeout"` (hoặc `"skip"` do `run` tự đặt).
#[derive(Debug, Clone)]
pub(crate) struct GitOut {
    pub ok: bool,
    pub code: Value,
    pub out: String,
    pub err: String,
}

pub(crate) struct RawOut {
    pub ok: bool,
    pub code: Value,
    pub out: Vec<u8>,
    pub err: String,
    /// Không chạy được vì không có chương trình (ENOENT).
    pub not_found: bool,
}

pub(crate) type OnErr<'a> = Option<&'a (dyn Fn(&str) + Send + Sync)>;

#[derive(Default)]
pub(crate) struct Extra<'a> {
    /// Tham số chèn trước lệnh con (`-c x=y`).
    pub pre: &'a [&'a str],
    /// Biến môi trường thêm (GIT_INDEX_FILE…).
    pub env: &'a [(&'a str, &'a str)],
    pub stdin: Option<Vec<u8>>,
    /// Bỏ `-C <cwd>` và các `-c` mặc định: chạy `git <pre> <args>` tại `cwd`.
    pub bare: bool,
}

/// Môi trường chung cho mọi tiến trình con: hỏi mật khẩu thì thất bại ngay, không treo.
pub(crate) fn base_env(ctx: &Ctx, cmd: &mut Command) {
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_MERGE_AUTOEDIT", "no")
        .env("GIT_PAGER", "cat")
        .env("GIT_SSH_COMMAND", &ctx.ssh_command);
    if let Some(p) = &ctx.env_path {
        cmd.env("PATH", p);
    }
    hide_window(cmd);
}

/// Windows: tiến trình con không bật cửa sổ console.
pub(crate) fn hide_window(_cmd: &mut Command) {
    #[cfg(windows)]
    _cmd.creation_flags(0x0800_0000);
}

async fn pump<S: AsyncRead + Unpin>(mut src: S, buf: &Mutex<Vec<u8>>, over: &AtomicBool, on: OnErr<'_>) {
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        match src.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Some(f) = on {
                    f(&String::from_utf8_lossy(&chunk[..n]));
                }
                let mut b = buf.lock().unwrap();
                if b.len() + n > MAX_BUFFER {
                    let room = MAX_BUFFER - b.len();
                    b.extend_from_slice(&chunk[..room]);
                    over.store(true, Ordering::SeqCst);
                    break;
                }
                b.extend_from_slice(&chunk[..n]);
            }
        }
    }
}

/// Chạy một tiến trình con tới hết hoặc quá hạn (SIGKILL). Tiến trình cháu (ssh) có thể giữ
/// pipe sau khi cha bị giết — quá hạn thêm 5s thì tự trả về để khoá repo không kẹt.
pub(crate) async fn run_child(mut cmd: Command, timeout: u64, on_err: OnErr<'_>, stdin: Option<Vec<u8>>) -> RawOut {
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return RawOut { ok: false, code: json!(1), out: vec![], err: e.to_string(), not_found: e.kind() == std::io::ErrorKind::NotFound },
    };
    if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
        tokio::spawn(async move {
            let _ = si.write_all(&data).await;
            let _ = si.shutdown().await;
        });
    }
    let (so, se) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let (out, err) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
    let over = AtomicBool::new(false);
    let io = async {
        tokio::join!(pump(so, &out, &over, None), pump(se, &err, &over, on_err));
    };
    tokio::pin!(io);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout);
    let take = |m: &Mutex<Vec<u8>>| std::mem::take(&mut *m.lock().unwrap());
    let lossy = |v: Vec<u8>| String::from_utf8_lossy(&v).into_owned();

    let io_done = tokio::select! {
        _ = &mut io => true,
        _ = tokio::time::sleep_until(deadline) => false,
    };
    if io_done {
        if over.load(Ordering::SeqCst) {
            // maxBuffer của execFile: giết tiến trình, coi như lỗi.
            let _ = child.start_kill();
            let _ = child.wait().await;
            return RawOut { ok: false, code: json!(1), out: take(&out), err: lossy(take(&err)) , not_found: false };
        }
        return match tokio::time::timeout_at(deadline, child.wait()).await {
            Ok(Ok(st)) => {
                let code = st.code().unwrap_or(1);
                RawOut { ok: st.success(), code: json!(code), out: take(&out), err: lossy(take(&err)) , not_found: false }
            }
            Ok(Err(_)) => RawOut { ok: false, code: json!(1), out: take(&out), err: lossy(take(&err)) , not_found: false },
            Err(_) => {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
                RawOut { ok: false, code: json!("timeout"), out: take(&out), err: lossy(take(&err)) , not_found: false }
            }
        };
    }
    let _ = child.start_kill();
    let closed = tokio::time::timeout(Duration::from_secs(5), &mut io).await.is_ok();
    let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
    if closed {
        RawOut { ok: false, code: json!("timeout"), out: take(&out), err: lossy(take(&err)) , not_found: false }
    } else {
        RawOut { ok: false, code: json!("timeout"), out: vec![], err: String::new() , not_found: false }
    }
}

pub(crate) async fn git_raw<A: AsRef<str>>(
    ctx: &Ctx, cwd: &str, args: &[A], timeout: u64, on_err: OnErr<'_>, x: Extra<'_>,
) -> RawOut {
    let mut cmd = Command::new("git");
    if x.bare {
        cmd.current_dir(cwd);
    } else {
        cmd.arg("-C").arg(cwd).args(["-c", "core.quotepath=false", "-c", "color.ui=never"]);
    }
    cmd.args(x.pre);
    for a in args {
        cmd.arg(a.as_ref());
    }
    base_env(ctx, &mut cmd);
    if args.first().map(|a| PATH_CMDS.contains(&a.as_ref())).unwrap_or(false) {
        cmd.env("GIT_LITERAL_PATHSPECS", "1");
    }
    for (k, v) in x.env {
        cmd.env(k, v);
    }
    run_child(cmd, timeout, on_err, x.stdin).await
}

fn text(r: RawOut) -> GitOut {
    GitOut { ok: r.ok, code: r.code, out: String::from_utf8_lossy(&r.out).into_owned(), err: r.err }
}

/// `onErr` nhận stderr ngay khi git in ra (dòng tiến độ của --progress) — output đầy đủ vẫn trả ở cuối.
pub(crate) async fn git_on<A: AsRef<str>>(ctx: &Ctx, cwd: &str, args: &[A], timeout: u64, on_err: OnErr<'_>) -> GitOut {
    let first = args.first().map(|a| a.as_ref()).unwrap_or("");
    // Lệnh nối mạng: đăng nhập bằng tài khoản ở Settings → Accounts, kể cả remote SSH.
    if crate::net::NET_CMDS.contains(&first) {
        return text(crate::net::git_net(ctx, cwd, args, timeout, on_err).await);
    }
    let r = text(git_raw(ctx, cwd, args, timeout, on_err, Extra::default()).await);
    if r.ok || !SUBMODULE_RETRY.contains(&first) || !submodule_link_err(&r.err) {
        return r;
    }
    let x = Extra { pre: &["-c", "diff.ignoreSubmodules=all"], ..Default::default() };
    text(git_raw(ctx, cwd, args, timeout, on_err, x).await)
}

fn submodule_link_err(err: &str) -> bool {
    crate::util::re!(r"expected submodule path '.*' not to be a symbolic link").is_match(err)
}

pub(crate) async fn git<A: AsRef<str>>(ctx: &Ctx, cwd: &str, args: &[A], timeout: u64) -> GitOut {
    git_on(ctx, cwd, args, timeout, None).await
}

/// Như `git` nhưng thêm biến môi trường / stdin (checkpoint dùng GIT_INDEX_FILE tạm).
pub(crate) async fn git_x<A: AsRef<str>>(ctx: &Ctx, cwd: &str, args: &[A], timeout: u64, x: Extra<'_>) -> GitOut {
    text(git_raw(ctx, cwd, args, timeout, None, x).await)
}

pub(crate) async fn git_lines<A: AsRef<str>>(ctx: &Ctx, cwd: &str, args: &[A]) -> Vec<String> {
    let r = git(ctx, cwd, args, T_DEFAULT).await;
    if r.ok { r.out.split('\n').filter(|l| !l.is_empty()).map(str::to_string).collect() } else { vec![] }
}

/// stdout đã trim của một lệnh git; rỗng khi lỗi cũng trả phần đã in.
pub(crate) async fn git_out<A: AsRef<str>>(ctx: &Ctx, cwd: &str, args: &[A], timeout: u64) -> String {
    git(ctx, cwd, args, timeout).await.out.trim().to_string()
}

/// Chạy một lệnh thường (`sh` của bản gốc): stdout, hoặc `None` khi lỗi mà không in gì.
pub(crate) async fn sh(ctx: &Ctx, prog: &str, args: &[&str], timeout: u64) -> Option<String> {
    let mut cmd = Command::new(prog);
    cmd.args(args);
    if let Some(p) = &ctx.env_path {
        cmd.env("PATH", p);
    }
    hide_window(&mut cmd);
    let r = run_child(cmd, timeout, None, None).await;
    if !r.ok && r.out.is_empty() { None } else { Some(String::from_utf8_lossy(&r.out).into_owned()) }
}

/// Phiên bản git (đọc một lần) — vài cờ chỉ có từ một bản nhất định, như `pull --no-rebase --autostash` (2.27).
pub(crate) async fn git_at_least(ctx: &Ctx, major: u32, minor: u32) -> bool {
    let v = *ctx
        .git_ver
        .get_or_init(|| async {
            let out = git(ctx, &ctx.home, &["--version"], 5000).await.out;
            crate::util::re!(r"(\d+)\.(\d+)")
                .captures(&out)
                .map(|m| (m[1].parse().unwrap_or(0), m[2].parse().unwrap_or(0)))
                .unwrap_or((0, 0))
        })
        .await;
    v.0 > major || (v.0 == major && v.1 >= minor)
}
