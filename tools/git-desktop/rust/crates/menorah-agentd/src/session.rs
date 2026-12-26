// Phiên PTY: một phiên cho mỗi node terminal. Sống ở agentd, không ở renderer — đổi tab, tải lại
// trang hay đóng cửa sổ (macOS) không làm chết agent; mở lại thì gắn vào bộ đệm cũ.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::autoaccept::{flat_text, AutoState};
use crate::jsutil::{keep_tail, nd, now_ms, now_ms_i, split_utf8};
use crate::turn::TurnState;
use crate::{hooks, lock, logf, proc, Inner, Latch};
use crate::status::{user_has_status_line, SessStatus};

pub(crate) const BUF_MAX: usize = 512 * 1024; // bộ đệm thô mỗi phiên, để gắn lại xterm
const RUNNING_MS: i64 = 1500; // có output trong khoảng này = "Đang chạy"
// Output tới trong khoảng này sau phím gõ / focus / đổi cỡ là TUI vẽ lại, không phải đang chạy:
// Claude Code vẽ lại ngay khi focus vào ra hay đổi cỡ — tính vào thì bấm qua lại giữa các node
// cũng thành "Đang chạy" 1,5s (chấm trạng thái nháy, đồng hồ cache ẩn hiện).
pub(crate) const ECHO_MS: i64 = 400;
const FLUSH_WAIT: Duration = Duration::from_millis(8);

// Tiến trình con gắn PTY — proc_unix.rs và proc_windows.rs (ConPTY), đều qua portable-pty.
pub(crate) trait PtyProc: Send + Sync {
    fn read(&self, buf: &mut [u8]) -> io::Result<usize>;
    fn write(&self, buf: &[u8]) -> io::Result<()>;
    fn resize(&self, cols: u16, rows: u16);
    fn pid(&self) -> i32;
    fn kill(&self); // như node-pty: SIGHUP cho shell (Windows: tắt hẳn)
    fn wait(&self) -> i32; // chờ thoát, trả mã thoát
    fn close(&self); // đóng PTY sau khi tiến trình thoát
    fn kill_group(&self); // lúc tắt agentd: cả nhóm tiến trình
}

pub(crate) struct SessState {
    pub session_id: String,
    pub buf: Vec<u8>,
    pub total: i64, // tổng byte đã đọc từ PTY (buf chỉ giữ phần đuôi) — mốc để người xem từ xa nối liền
    pub cols: i64,  // cỡ PTY hiện tại
    pub rows: i64,
    pub exited: bool,
}

pub(crate) struct Session {
    pub node_id: String,
    pub agent: String,
    pub cwd: String,
    pub started_at: f64,
    pub proc: Box<dyn PtyProc>,
    pub last_out: AtomicI64,
    pub last_in: AtomicI64, // lúc ghi phím / đổi cỡ gần nhất — xem ECHO_MS
    pub st: Mutex<SessState>,
    writes: Mutex<Option<SyncSender<Vec<u8>>>>,
    pub done: Latch,
    // Chưa gửi trả lời pty-start thì chưa phát "data": người xem gắn vào khi nhận trả lời, và
    // canvas reset xterm lúc đó — dữ liệu đến trước sẽ mất.
    gate: Latch,
    // Auto-accept (autoaccept.rs)
    pub auto: Mutex<AutoState>,
    pub auto_count: AtomicI64,
    // Sự kiện lượt (turn.rs)
    pub turn: Mutex<TurnState>,
    // Model, context, hạn mức phiên tự báo (status.rs)
    pub status: Mutex<SessStatus>,
    // Tệp settings đã gộp của phiên (hooks.rs) — xoá khi phiên thoát.
    pub settings_file: Option<PathBuf>,
    // Phiên mở kèm prompt mà không có hook nào báo: tự phát turn "prompt" lúc mở cổng.
    prompt_turn: AtomicBool,
}

#[derive(Deserialize, Default)]
pub(crate) struct StartOpts {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    pub node_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub agent: String,
    #[serde(default, deserialize_with = "nd")]
    pub cwd: String,
    #[serde(default, rename = "sessionId", deserialize_with = "nd")]
    pub session_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub cols: i64,
    #[serde(default, deserialize_with = "nd")]
    pub rows: i64,
    // Tệp settings thêm cho Claude Code (--settings): AI Hub trỏ ANTHROPIC_BASE_URL về Inference
    // Router cục bộ. Cờ thắng `env` trong ~/.claude/settings.json, biến môi trường thì không.
    #[serde(default, deserialize_with = "nd")]
    pub settings: String,
    // Tự trả lời "Yes" cho hộp hỏi quyền (autoaccept.rs).
    #[serde(default, rename = "autoAccept", deserialize_with = "nd")]
    pub auto_accept: bool,
    // Chỉ Claude: --model, --permission-mode (mặc định auto), --name.
    #[serde(default, deserialize_with = "nd")]
    pub model: String,
    #[serde(default, rename = "permissionMode", deserialize_with = "nd")]
    pub permission_mode: String,
    #[serde(default, deserialize_with = "nd")]
    pub name: String,
    // Gắn hook báo lượt (Claude: settings đã gộp; Codex: notify).
    #[serde(default, deserialize_with = "nd")]
    pub hooks: bool,
    // Claude: phiên tự báo model, context, hạn mức (status.rs).
    #[serde(default, deserialize_with = "nd")]
    pub status: bool,
    // cwd thiếu / không còn thì báo lỗi chứ không rơi về $HOME (worktree của agent đã bị xoá).
    #[serde(default, rename = "strictCwd", deserialize_with = "nd")]
    pub strict_cwd: bool,
    // Prompt đầu của phiên MỚI — tham số vị trí cuối của CLI. Bỏ qua khi resume hoặc shell.
    #[serde(default, deserialize_with = "nd")]
    pub prompt: String,
}

pub(crate) fn new_uuid() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // Không có nguồn ngẫu nhiên: vẫn phải khác nhau giữa các phiên.
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        b = (t ^ ((std::process::id() as u128) << 96)).to_le_bytes();
    }
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex = |r: &[u8]| r.iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!("{}-{}-{}-{}-{}", hex(&b[0..4]), hex(&b[4..6]), hex(&b[6..8]), hex(&b[8..10]), hex(&b[10..]))
}

// ─── Dòng lệnh của agent ────────────────────────────────────────────────────

pub(crate) struct CmdSpec<'a> {
    pub agent: &'a str,
    pub session_id: &'a str,
    pub resume: bool,
    pub settings: &'a str, // tệp (hoặc JSON) cho --settings; có hook thì là tệp đã gộp
    pub model: &'a str,
    pub permission_mode: &'a str,
    pub name: &'a str,
    pub prompt: &'a str,
    pub codex_notify: Option<&'a str>, // đường dẫn menorah-agentd khi bật hook cho Codex
    pub win: bool,
    pub legacy_ps: bool, // Windows PowerShell 5.1 (powershell.exe), không phải pwsh
}

// Nháy đơn cho sh và PowerShell: đường dẫn userData có dấu cách ("Application Support").
pub(crate) fn quote_arg(s: &str, win: bool) -> String {
    if win {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

// Windows PowerShell 5.1 không tự thoát dấu " khi chuyển tham số cho chương trình ngoài: phải
// viết sẵn \" (và nhân đôi \ đứng trước ", hoặc ở cuối khi tham số có dấu cách).
fn ps_native_escape(s: &str) -> String {
    let wrapped = s.chars().any(char::is_whitespace);
    let mut out = String::with_capacity(s.len() + 8);
    let mut slashes = 0;
    for c in s.chars() {
        match c {
            '\\' => {
                slashes += 1;
                out.push(c);
            }
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push_str("\\\"");
                slashes = 0;
            }
            _ => {
                slashes = 0;
                out.push(c);
            }
        }
    }
    if wrapped {
        out.extend(std::iter::repeat_n('\\', slashes));
    }
    out
}

fn quote_free(s: &str, c: &CmdSpec) -> String {
    if c.win && c.legacy_ps {
        quote_arg(&ps_native_escape(s), true)
    } else {
        quote_arg(s, c.win)
    }
}

// Giá trị chỉ gồm chữ, số, _ . - thì viết trần (như bản Go viết session id); còn lại bọc nháy.
fn word(s: &str, c: &CmdSpec) -> String {
    let bare = !s.is_empty() && !s.starts_with('-') && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    if bare {
        s.to_string()
    } else {
        quote_free(s, c)
    }
}

fn push_prompt(cmd: &mut String, c: &CmdSpec) {
    if c.prompt.is_empty() {
        return;
    }
    cmd.push(' ');
    // Prompt mở đầu bằng "-" sẽ bị đọc thành cờ.
    if c.prompt.starts_with('-') {
        cmd.push_str("-- ");
    }
    cmd.push_str(&quote_free(c.prompt, c));
}

pub(crate) fn agent_command(c: &CmdSpec) -> String {
    match c.agent {
        "claude" => {
            let mode = if c.permission_mode.is_empty() { "auto" } else { c.permission_mode };
            let mut cmd = format!("claude --permission-mode {}", word(mode, c));
            if !c.model.is_empty() {
                cmd.push_str(&format!(" --model {}", word(c.model, c)));
            }
            if !c.name.is_empty() {
                cmd.push_str(&format!(" --name {}", word(c.name, c)));
            }
            if !c.settings.is_empty() {
                cmd.push_str(&format!(" --settings {}", quote_arg(c.settings, c.win)));
            }
            // Phiên gắn với node bằng session id cố định: tắt máy mở lại vẫn --resume đúng phiên.
            if c.resume {
                cmd.push_str(&format!(" --resume {}", word(c.session_id, c)));
            } else {
                cmd.push_str(&format!(" --session-id {}", word(c.session_id, c)));
                push_prompt(&mut cmd, c);
            }
            cmd
        }
        "codex" => {
            let mut cmd = String::from("codex");
            if let Some(exe) = c.codex_notify {
                cmd.push_str(&format!(" -c {}", quote_free(&hooks::codex_notify_arg(exe), c)));
            }
            if c.resume {
                cmd.push_str(&format!(" resume {}", word(c.session_id, c)));
            } else {
                push_prompt(&mut cmd, c);
            }
            cmd
        }
        _ => String::new(),
    }
}

// App mở từ một phiên agent (lúc chạy thử từ mã nguồn) thì đừng để biến của phiên đó lọt vào
// agent con: Claude Code coi là phiên con và tắt ghi transcript (khung Chat trống), lệnh canvas
// của nodeterm trỏ nhầm node. Biến cấu hình của người dùng (ANTHROPIC_*, EFFORT…) giữ.
static DROP_ENV_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(CLAUDECODE$|CLAUDE_PID$|CLAUDE_CODE_(ENTRYPOINT|SSE_PORT|SESSION_ID|CHILD_SESSION|SESSION_ATTENDED|MESSAGING_[0-9A-Za-z_]+|EXECPATH)$|NODETERM_|ELECTRON_RUN_AS_NODE$|CODEX_THREAD_ID$)").unwrap()
});

pub(crate) struct EnvSpec<'a> {
    pub node_id: &'a str,
    pub bin_dir: &'a str,
    pub home: &'a str,
    pub ctx_url: &'a str,
    pub ctx_token: &'a str,
    pub win: bool,
}

pub(crate) fn pty_env(base: &[(String, String)], e: &EnvSpec) -> Vec<(String, String)> {
    let set: [(&str, &str); 6] = [
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "GitMenorah"),
        ("MENORAH_NODE_ID", e.node_id),
        ("MENORAH_CTX_URL", e.ctx_url),
        ("MENORAH_CTX_TOKEN", e.ctx_token),
    ];
    let local_bin = Path::new(e.home).join(".local/bin").to_string_lossy().into_owned();
    let (sep, extra): (&str, Vec<&str>) = if e.win { (";", vec![e.bin_dir]) } else { (":", vec![e.bin_dir, "/opt/homebrew/bin", "/usr/local/bin", &local_bin]) };
    let mut env: Vec<(String, String)> = Vec::with_capacity(base.len() + 8);
    let (mut path_key, mut path_val) = ("PATH".to_string(), String::new());
    for (k, v) in base {
        if k.is_empty() || DROP_ENV_RE.is_match(k) {
            continue;
        }
        if k.eq_ignore_ascii_case("PATH") {
            (path_key, path_val) = (k.clone(), v.clone());
            continue;
        }
        if set.iter().any(|(key, _)| key == k) {
            continue;
        }
        env.push((k.clone(), v.clone()));
    }
    // App mở từ Finder/Dock không có LANG: pbcopy (Claude Code gọi khi copy) đọc byte UTF-8
    // thành Mac Roman → "có" thành "c√≥". Terminal.app luôn đặt LANG; ta cũng vậy.
    if !e.win && !has_locale(&env) {
        env.push(("LANG".into(), "en_US.UTF-8".into()));
    }
    let parts: Vec<&str> = extra.into_iter().chain([path_val.as_str()]).filter(|p| !p.is_empty()).collect();
    env.push((path_key, parts.join(sep)));
    env.extend(set.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    env
}

pub(crate) fn has_locale(env: &[(String, String)]) -> bool {
    env.iter().any(|(k, v)| !v.is_empty() && (k == "LANG" || k == "LC_ALL" || k == "LC_CTYPE"))
}

// ─── Phiên ──────────────────────────────────────────────────────────────────

impl Inner {
    pub(crate) fn get_session(&self, id: &str) -> Option<Arc<Session>> {
        lock(&self.sessions).get(id).cloned()
    }

    pub(crate) fn live_sessions(&self) -> Vec<Arc<Session>> {
        lock(&self.sessions).values().cloned().collect()
    }

    pub(crate) fn status(&self, id: &str) -> &'static str {
        match self.get_session(id) {
            None => "stopped",
            Some(s) if now_ms_i() - s.last_out.load(Ordering::SeqCst) < RUNNING_MS => "running",
            Some(_) => "idle",
        }
    }

    // Session id của phiên đang chạy (Codex tìm ra sau khi mở), không có thì dùng id node đang lưu.
    pub(crate) fn live_session_id(&self, node_id: &str, fallback: &str) -> String {
        if let Some(s) = self.get_session(node_id) {
            let id = lock(&s.st).session_id.clone();
            if !id.is_empty() {
                return id;
            }
        }
        fallback.to_string()
    }

    // Gọi sau khi đã chuyển trả lời pty-start cho người gọi.
    pub(crate) fn open_gates(&self) {
        for s in self.live_sessions() {
            s.gate.open();
            if s.prompt_turn.swap(false, Ordering::SeqCst) {
                self.emit_turn(&s.node_id, "prompt", json!({}));
            }
        }
    }

    pub(crate) fn pty_start(self: &Arc<Self>, o: StartOpts) -> Result<Value, String> {
        if o.node_id.is_empty() {
            return Err("nodeId missing".into());
        }
        // Bản Go xử lý pty-start tuần tự trên vòng đọc stdin; ở đây nhiều luồng gọi được.
        let _one = lock(&self.start_lock);
        if let Some(s) = self.get_session(&o.node_id) {
            if o.cols > 0 && o.rows > 0 {
                s.resize(o.cols, o.rows);
            }
            if s.auto_accept_on() != o.auto_accept {
                s.set_auto_accept(self, o.auto_accept);
            }
            let st = lock(&s.st);
            return Ok(json!({ "buffer": String::from_utf8_lossy(&st.buf), "sessionId": st.session_id, "attached": !st.buf.is_empty(), "started": false }));
        }

        let cwd = if !o.cwd.is_empty() && Path::new(&o.cwd).is_dir() {
            o.cwd.clone()
        } else if o.strict_cwd {
            return Err(if o.cwd.is_empty() { "cwd missing".to_string() } else { format!("cwd does not exist: {}", o.cwd) });
        } else {
            self.home.clone()
        };
        let mut sid = o.session_id.clone();
        if sid.is_empty() && o.agent == "claude" {
            sid = new_uuid();
        }
        let cols = if o.cols <= 0 { 100 } else { o.cols }.clamp(20, u16::MAX as i64);
        let rows = if o.rows <= 0 { 30 } else { o.rows }.clamp(5, u16::MAX as i64);

        let is_agent = o.agent == "claude" || o.agent == "codex";
        let transcript = match o.agent.as_str() {
            "claude" => self.claude_transcript(&sid),
            "codex" => self.codex_transcript(&sid),
            _ => None,
        };
        let resume = match o.agent.as_str() {
            "claude" => transcript.is_some(),
            "codex" => !sid.is_empty(),
            _ => false,
        };
        // Cổng không mở được thì hook không có chỗ gửi về — khỏi gắn.
        let hooks_on = o.hooks && is_agent && !self.ctx_url.is_empty();
        let mut settings = o.settings.clone();
        let mut settings_file = None;
        let claude_dir = self.env_var("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| Path::new(&self.home).join(".claude"));
        let status_on = o.status && o.agent == "claude" && !self.ctx_url.is_empty() && !user_has_status_line(&claude_dir, Path::new(&cwd));
        if o.agent == "claude" && (hooks_on || status_on) {
            let add = hooks::Attach { hooks: hooks_on, status: status_on };
            let f = hooks::write_session_settings(&self.opts.state_dir, &self.opts.hook_exe, &o.node_id, &o.settings, add)?;
            settings = f.to_string_lossy().into_owned();
            settings_file = Some(f);
        }
        let sh = proc::shell_path(&|k| self.env_var(k));
        let hook_exe = self.opts.hook_exe.to_string_lossy();
        let cmd = agent_command(&CmdSpec {
            agent: &o.agent,
            session_id: &sid,
            resume,
            settings: &settings,
            model: &o.model,
            permission_mode: &o.permission_mode,
            name: &o.name,
            prompt: &o.prompt,
            codex_notify: (hooks_on && o.agent == "codex").then_some(&*hook_exe),
            win: cfg!(windows),
            legacy_ps: proc::legacy_ps(&sh),
        });
        let env = pty_env(
            &self.environ(),
            &EnvSpec { node_id: &o.node_id, bin_dir: &lock(&self.bin_dir), home: &self.home, ctx_url: &self.ctx_url, ctx_token: &self.ctx_token, win: cfg!(windows) },
        );
        let proc = match proc::spawn_pty(&sh, &cmd, &cwd, &env, cols as u16, rows as u16) {
            Ok(p) => p,
            Err(e) => {
                if let Some(f) = &settings_file {
                    let _ = std::fs::remove_file(f);
                }
                return Err(e);
            }
        };
        // Resume: bản ghi có sẵn trong transcript không phải lượt của lần chạy này.
        let base = transcript.as_ref().and_then(|f| std::fs::metadata(f).ok()).map(|m| m.len()).unwrap_or(0);
        // Prompt đầu: Codex không có hook UserPromptSubmit; Claude có hook thì để hook báo.
        let own_prompt_turn = is_agent && !resume && !o.prompt.is_empty() && (o.agent == "codex" || !hooks_on);
        let (wtx, wrx) = sync_channel::<Vec<u8>>(1024);
        let s = Arc::new(Session {
            node_id: o.node_id.clone(),
            agent: o.agent.clone(),
            cwd,
            started_at: now_ms(),
            proc,
            last_out: AtomicI64::new(0),
            last_in: AtomicI64::new(0),
            st: Mutex::new(SessState { session_id: sid.clone(), buf: Vec::new(), total: 0, cols, rows, exited: false }),
            writes: Mutex::new(Some(wtx)),
            done: Latch::new(),
            gate: Latch::new(),
            auto: Mutex::new(AutoState { on: o.auto_accept, tail: String::new(), last: None }),
            auto_count: AtomicI64::new(0),
            turn: Mutex::new(TurnState::new(base)),
            status: Mutex::new(SessStatus::default()),
            settings_file,
            prompt_turn: AtomicBool::new(own_prompt_turn),
        });
        lock(&self.sessions).insert(o.node_id.clone(), s.clone());
        spawn_named("agentd-write", {
            let s = s.clone();
            move || s.write_loop(wrx)
        });
        spawn_named("agentd-run", {
            let (s, inner) = (s.clone(), self.clone());
            move || s.run(inner)
        });
        if o.agent == "codex" && sid.is_empty() {
            spawn_named("agentd-discover", {
                let (s, inner) = (s.clone(), self.clone());
                move || s.discover(inner)
            });
        }
        Ok(json!({ "buffer": "", "sessionId": sid, "attached": false, "started": true }))
    }

    // Chỉ xem: bộ đệm hiện có + cỡ PTY, không bao giờ mở tiến trình (khác pty-start). Dành cho người
    // xem từ xa (trình duyệt trong mạng LAN) — họ không được khởi chạy gì. "total" là số byte đã đọc
    // từ đầu phiên: sự kiện data có "end" ≤ total thì đã nằm trong buffer, bỏ đi để khỏi lặp.
    pub(crate) fn pty_peek(&self, node_id: &str) -> Result<Value, String> {
        let Some(s) = self.get_session(node_id) else { return Err("not running".into()) };
        let auto = s.auto_accept_on();
        let st = lock(&s.st);
        Ok(json!({
            "buffer": String::from_utf8_lossy(&st.buf), "total": st.total, "cols": st.cols, "rows": st.rows,
            "sessionId": st.session_id, "agent": s.agent, "autoAccept": auto,
        }))
    }

    // Bộ đệm thô của phiên (cho menorah-context terminal).
    pub(crate) fn session_buffer(&self, id: &str) -> Option<String> {
        let s = self.get_session(id)?;
        let st = lock(&s.st);
        Some(String::from_utf8_lossy(&st.buf).into_owned())
    }

    // agentd sắp thoát: tắt mọi phiên, chờ tối đa 1 giây cho chúng thoát hẳn.
    pub(crate) fn kill_all(&self) {
        let list = self.live_sessions();
        for s in &list {
            s.proc.kill_group();
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        for s in &list {
            if !s.done.wait_timeout(deadline.saturating_duration_since(Instant::now())) {
                return;
            }
        }
    }
}

fn spawn_named(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        logf(&format!("could not start thread {name}: {e}"));
    }
}

enum Msg {
    Chunk(Vec<u8>),
    ReadEnd,
    Exit(i32),
}

impl Session {
    pub(crate) fn is_agent(&self) -> bool {
        self.agent == "claude" || self.agent == "codex"
    }

    // Ghi phím gõ ở luồng riêng: tiến trình con đang bị hãm (SIGSTOP) không đọc PTY, ghi sẽ
    // nghẽn — không được để nghẽn luồng của người gọi.
    fn write_loop(&self, rx: Receiver<Vec<u8>>) {
        for b in rx {
            // Đặt mốc cả trước khi ghi: echo của PTY có thể về trước khi lệnh ghi trả về.
            self.last_in.store(now_ms_i(), Ordering::SeqCst);
            let res = self.proc.write(&b);
            self.last_in.store(now_ms_i(), Ordering::SeqCst);
            if res.is_err() {
                return;
            }
        }
    }

    // false = không ghi được (hàng đợi đầy hoặc phiên đã thoát).
    pub(crate) fn try_write(&self, data: Vec<u8>) -> bool {
        match lock(&self.writes).as_ref() {
            Some(tx) => tx.try_send(data).is_ok(),
            None => false,
        }
    }

    pub(crate) fn write(&self, data: &str) {
        if data.is_empty() {
            return;
        }
        self.turn_input(data);
        let w = lock(&self.writes);
        let Some(tx) = w.as_ref() else { return };
        if let Err(TrySendError::Full(_)) = tx.try_send(data.as_bytes().to_vec()) {
            logf(&format!("{}: write queue full, dropped {} bytes", self.node_id, data.len()));
        }
    }

    pub(crate) fn resize(&self, cols: i64, rows: i64) {
        self.proc.resize(cols.clamp(1, u16::MAX as i64) as u16, rows.clamp(1, u16::MAX as i64) as u16);
        {
            let mut st = lock(&self.st);
            (st.cols, st.rows) = (cols, rows);
        }
        self.last_in.store(now_ms_i(), Ordering::SeqCst);
    }

    pub(crate) fn kill(&self) {
        self.proc.kill();
    }

    fn read_loop(self: &Arc<Self>, inner: &Arc<Inner>, tx: &SyncSender<Msg>) {
        let mut b = vec![0u8; 32 * 1024];
        let mut rest: Vec<u8> = Vec::new();
        loop {
            let n = match self.proc.read(&mut b) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            rest.extend_from_slice(&b[..n]);
            let whole = split_utf8(&rest);
            if whole == 0 {
                continue;
            }
            let c: Vec<u8> = rest.drain(..whole).collect();
            {
                let mut st = lock(&self.st);
                st.buf.extend_from_slice(&c);
                st.total += c.len() as i64;
                if st.buf.len() > BUF_MAX {
                    st.buf = keep_tail(&st.buf, BUF_MAX * 3 / 4).to_vec();
                }
            }
            let now = now_ms_i();
            let counted = now - self.last_in.load(Ordering::SeqCst) > ECHO_MS;
            if counted {
                self.last_out.store(now, Ordering::SeqCst);
            }
            if self.is_agent() || self.auto_accept_on() {
                let flat = flat_text(&c);
                self.auto_check(inner, Some(&flat));
                self.turn_output(inner, &flat, counted);
            }
            if tx.send(Msg::Chunk(c)).is_err() {
                return;
            }
        }
    }

    // Đọc PTY → bộ đệm + gom 8ms rồi phát "data"; tiến trình thoát → phát nốt rồi "exit".
    fn run(self: Arc<Self>, inner: Arc<Inner>) {
        let (tx, rx) = sync_channel::<Msg>(256);
        spawn_named("agentd-read", {
            let (s, inner, tx) = (self.clone(), inner.clone(), tx.clone());
            move || {
                s.read_loop(&inner, &tx);
                let _ = tx.send(Msg::ReadEnd);
            }
        });
        spawn_named("agentd-wait", {
            let s = self.clone();
            move || {
                let _ = tx.send(Msg::Exit(s.proc.wait()));
            }
        });

        let mut pending: Vec<u8> = Vec::new();
        let mut seen: i64 = 0; // byte đã nhận từ PTY tính đến hết đợt đang gom — "end" của sự kiện data
        let flush = |pending: &mut Vec<u8>, seen: i64| {
            self.gate.wait();
            if !pending.is_empty() {
                inner.emit("data", json!({ "nodeId": self.node_id, "data": String::from_utf8_lossy(pending), "end": seen }));
                pending.clear();
            }
        };
        let (mut code, mut exited) = (0, false);
        let (mut flush_at, mut drain_at): (Option<Instant>, Option<Instant>) = (None, None);
        loop {
            let now = Instant::now();
            if flush_at.is_some_and(|t| now >= t) {
                flush(&mut pending, seen);
                flush_at = None;
            }
            if drain_at.is_some_and(|t| now >= t) {
                self.proc.close();
                drain_at = None;
            }
            let next = match (flush_at, drain_at) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let msg = match next {
                Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match msg {
                Ok(Msg::Chunk(c)) => {
                    seen += c.len() as i64;
                    pending.extend_from_slice(&c);
                    if flush_at.is_none() {
                        flush_at = Some(Instant::now() + FLUSH_WAIT);
                    }
                }
                Ok(Msg::Exit(c)) => {
                    // Tiến trình đã thoát nhưng con cháu chạy nền có thể còn giữ PTY — đọc nốt một chút
                    // rồi đóng, khỏi chờ mãi.
                    (code, exited) = (c, true);
                    drain_at = Some(Instant::now() + Duration::from_millis(300));
                }
                Ok(Msg::ReadEnd) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        flush(&mut pending, seen);
        while !exited {
            match rx.recv() {
                Ok(Msg::Exit(c)) => (code, exited) = (c, true),
                Ok(_) => {}
                Err(_) => (code, exited) = (-1, true),
            }
        }
        self.proc.close();
        lock(&self.st).exited = true;
        *lock(&self.writes) = None;
        self.done.open();
        {
            let mut map = lock(&inner.sessions);
            if map.get(&self.node_id).is_some_and(|cur| Arc::ptr_eq(cur, &self)) {
                map.remove(&self.node_id);
            }
        }
        if let Some(f) = &self.settings_file {
            let _ = std::fs::remove_file(f);
        }
        inner.emit("exit", json!({ "nodeId": self.node_id, "code": code }));
    }

    // Codex mới chưa biết session id: 3 giây dò một lần, tối đa 15 phút.
    fn discover(self: Arc<Self>, inner: Arc<Inner>) {
        loop {
            if self.done.wait_timeout(Duration::from_secs(3)) || inner.quit.is_open() {
                return;
            }
            let claimed: HashSet<String> = inner.live_sessions().iter().map(|x| lock(&x.st).session_id.clone()).filter(|id| !id.is_empty()).collect();
            if let Some(id) = inner.discover_codex(self.started_at, &self.cwd, &claimed) {
                lock(&self.st).session_id = id.clone();
                inner.emit("session", json!({ "nodeId": self.node_id, "sessionId": id }));
                return;
            }
            if now_ms() - self.started_at > 15.0 * 60e3 {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn spec<'a>(agent: &'a str, sid: &'a str) -> CmdSpec<'a> {
        CmdSpec { agent, session_id: sid, resume: false, settings: "", model: "", permission_mode: "", name: "", prompt: "", codex_notify: None, win: false, legacy_ps: false }
    }

    #[test]
    fn has_locale_cases() {
        assert!(!has_locale(&kv(&[("HOME", "/x"), ("LANG", "")])), "empty LANG counts as no locale");
        for (k, v) in [("LANG", "vi_VN.UTF-8"), ("LC_ALL", "en_US.UTF-8"), ("LC_CTYPE", "UTF-8")] {
            assert!(has_locale(&kv(&[("HOME", "/x"), (k, v)])), "{k}={v} should count as a locale");
        }
    }

    // Người gọi cũ (không có tham số mới) phải ra đúng dòng lệnh của bản Go.
    #[test]
    fn command_matches_go_for_existing_callers() {
        let sid = "0b0e7a52-1c1f-4c55-9d6a-0d6a3b1f7f10";
        assert_eq!(agent_command(&spec("claude", sid)), format!("claude --permission-mode auto --session-id {sid}"));
        assert_eq!(agent_command(&CmdSpec { resume: true, ..spec("claude", sid) }), format!("claude --permission-mode auto --resume {sid}"));
        assert_eq!(
            agent_command(&CmdSpec { settings: "/Users/x/Library/Application Support/it's.json", ..spec("claude", sid) }),
            format!("claude --permission-mode auto --settings '/Users/x/Library/Application Support/it'\\''s.json' --session-id {sid}")
        );
        assert_eq!(agent_command(&spec("codex", "")), "codex");
        assert_eq!(agent_command(&CmdSpec { resume: true, ..spec("codex", sid) }), format!("codex resume {sid}"));
        assert_eq!(agent_command(&spec("shell", "")), "");
        assert_eq!(agent_command(&CmdSpec { prompt: "ignored", ..spec("shell", "") }), "");
    }

    #[test]
    fn command_with_model_mode_name_hooks() {
        let c = CmdSpec { model: "claude-fable-5-1[1m]", permission_mode: "plan", name: "Fix it's bug", settings: "/state/claude-settings-n1.json", ..spec("claude", "sid-1") };
        assert_eq!(agent_command(&c), "claude --permission-mode plan --model 'claude-fable-5-1[1m]' --name 'Fix it'\\''s bug' --settings '/state/claude-settings-n1.json' --session-id sid-1");
        let c = CmdSpec { model: "opus", permission_mode: "acceptEdits", resume: true, prompt: "bỏ qua khi resume", ..spec("claude", "sid-1") };
        assert_eq!(agent_command(&c), "claude --permission-mode acceptEdits --model opus --resume sid-1");
        // Codex: model / permissionMode / name theo cấu hình Codex, chỉ thêm notify.
        let c = CmdSpec { model: "x", permission_mode: "plan", name: "y", codex_notify: Some("/Applications/Git Menorah.app/Contents/MacOS/menorah-agentd"), ..spec("codex", "") };
        assert_eq!(agent_command(&c), r#"codex -c 'notify=["/Applications/Git Menorah.app/Contents/MacOS/menorah-agentd","codex-notify"]'"#);
        let c = CmdSpec { codex_notify: Some("/opt/agentd"), resume: true, prompt: "bỏ qua", ..spec("codex", "abc") };
        assert_eq!(agent_command(&c), r#"codex -c 'notify=["/opt/agentd","codex-notify"]' resume abc"#);
        // Session id lạ không được chui ra thành lệnh shell.
        assert_eq!(agent_command(&CmdSpec { resume: true, ..spec("codex", "a; rm -rf ~") }), "codex resume 'a; rm -rf ~'");
    }

    #[test]
    fn command_with_prompt_quotes_and_newlines() {
        let prompt = "Sửa lỗi \"đăng nhập\"\nit's in `auth.rs` — $HOME & more\n\tdone";
        let c = CmdSpec { prompt, ..spec("claude", "sid-1") };
        assert_eq!(agent_command(&c), "claude --permission-mode auto --session-id sid-1 'Sửa lỗi \"đăng nhập\"\nit'\\''s in `auth.rs` — $HOME & more\n\tdone'");
        let c = CmdSpec { prompt, codex_notify: Some("/opt/agentd"), ..spec("codex", "") };
        assert_eq!(agent_command(&c), "codex -c 'notify=[\"/opt/agentd\",\"codex-notify\"]' 'Sửa lỗi \"đăng nhập\"\nit'\\''s in `auth.rs` — $HOME & more\n\tdone'");
        assert_eq!(agent_command(&CmdSpec { prompt: "--help me", ..spec("codex", "") }), "codex -- '--help me'");
        assert_eq!(agent_command(&CmdSpec { prompt: "-x", ..spec("claude", "s") }), "claude --permission-mode auto --session-id s -- '-x'");

        // PowerShell: nháy đơn nhân đôi; bản 5.1 còn phải thoát sẵn dấu " cho chương trình ngoài.
        let c = CmdSpec { prompt: "say \"hi\"\nit's C:\\dir\\", win: true, ..spec("claude", "s") };
        assert_eq!(agent_command(&c), "claude --permission-mode auto --session-id s 'say \"hi\"\nit''s C:\\dir\\'");
        let c = CmdSpec { legacy_ps: true, ..c };
        assert_eq!(agent_command(&c), "claude --permission-mode auto --session-id s 'say \\\"hi\\\"\nit''s C:\\dir\\\\'");
        let c = CmdSpec { codex_notify: Some("C:\\Program Files\\GitMenorah\\menorah-agentd.exe"), win: true, legacy_ps: true, ..spec("codex", "") };
        assert_eq!(agent_command(&c), r#"codex -c 'notify=[\"C:\\Program Files\\GitMenorah\\menorah-agentd.exe\",\"codex-notify\"]'"#);
    }

    // Chạy lại lệnh qua sh thật: tham số đến nơi nguyên vẹn (nháy, xuống dòng, $, `).
    #[cfg(unix)]
    #[test]
    fn prompt_survives_a_real_shell() {
        let prompt = "Sửa lỗi \"đăng nhập\"\nit's in `auth.rs` — $HOME & more\n\tdone";
        let cmd = agent_command(&CmdSpec { prompt, name: "a 'b' \"c\"", ..spec("claude", "sid-1") });
        let script = cmd.replacen("claude", "printf '%s\\0'", 1);
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(&script).output().unwrap();
        let args: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().split_terminator('\0').collect();
        assert_eq!(args, ["--permission-mode", "auto", "--name", "a 'b' \"c\"", "--session-id", "sid-1", prompt]);
    }

    #[test]
    fn env_is_scrubbed_and_path_extended() {
        let base = kv(&[
            ("HOME", "/Users/x"),
            ("Path", "/usr/bin:/bin"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            ("CLAUDE_CODE_MESSAGING_SOCKET", "x"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("NODETERM_NODE", "n"),
            ("ELECTRON_RUN_AS_NODE", "1"),
            ("CODEX_THREAD_ID", "t"),
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:1"),
            ("TERM", "dumb"),
            ("MENORAH_NODE_ID", "old"),
            ("", "x"),
        ]);
        let e = EnvSpec { node_id: "n1", bin_dir: "/app/bin", home: "/Users/x", ctx_url: "http://127.0.0.1:9", ctx_token: "tok", win: false };
        let env = pty_env(&base, &e);
        let get = |k: &str| env.iter().filter(|(key, _)| key == k).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
        for gone in ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_MESSAGING_SOCKET", "NODETERM_NODE", "ELECTRON_RUN_AS_NODE", "CODEX_THREAD_ID", "", "PATH"] {
            assert!(get(gone).is_empty(), "{gone} phải bị bỏ");
        }
        assert_eq!(get("CLAUDE_CODE_USE_BEDROCK"), ["1"]);
        assert_eq!(get("ANTHROPIC_BASE_URL"), ["http://127.0.0.1:1"]);
        assert_eq!(get("Path"), ["/app/bin:/opt/homebrew/bin:/usr/local/bin:/Users/x/.local/bin:/usr/bin:/bin"]);
        assert_eq!(get("LANG"), ["en_US.UTF-8"]);
        assert_eq!(get("TERM"), ["xterm-256color"]);
        assert_eq!(get("MENORAH_NODE_ID"), ["n1"]);
        assert_eq!(get("MENORAH_CTX_URL"), ["http://127.0.0.1:9"]);
        assert_eq!(get("MENORAH_CTX_TOKEN"), ["tok"]);
        assert_eq!(get("TERM_PROGRAM"), ["GitMenorah"]);

        let win = pty_env(&kv(&[("Path", "C:\\Windows"), ("LC_ALL", "C")]), &EnvSpec { win: true, bin_dir: "", ..e });
        assert!(win.contains(&("Path".to_string(), "C:\\Windows".to_string())));
        assert!(!win.iter().any(|(k, _)| k == "LANG"));
    }

    #[test]
    fn uuid_is_v4() {
        let (a, b) = (new_uuid(), new_uuid());
        assert_ne!(a, b);
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.iter().map(|p| p.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
        assert!(parts[2].starts_with('4') && matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
    }

    // TestPtyPeekNeverSpawns của bản Go.
    #[test]
    fn pty_peek_never_spawns() {
        let (agentd, _rx, _root) = crate::testutil::start("pty-peek");
        assert!(agentd.inner.pty_peek("no-such-node").is_err(), "pty_peek trên node chưa chạy phải báo lỗi");
        assert!(agentd.inner.get_session("no-such-node").is_none(), "pty_peek không được tạo phiên");
        agentd.shutdown();
    }
}
