// Giới hạn CPU / RAM chung cho mọi terminal của GitMenorah (node trên canvas + khay Terminal tab Git).
//
// macOS không có cgroups, nên không khoá cứng được cả nhóm tiến trình. Thay vào đó mỗi giây đọc
// `ps` một lần, cộng CPU (độ chênh thời gian CPU) và RSS của cả cây tiến trình dưới mỗi phiên:
//   - CPU vượt: hãm kiểu cpulimit — xen kẽ SIGSTOP / SIGCONT các cây con trong chu kỳ 100ms.
//   - RAM vượt: tắt tiến trình con ăn RAM nhiều nhất (SIGTERM, 3 giây sau SIGKILL), rồi báo.
//
// Không bao giờ đụng shell của phiên, agent (con trực tiếp của shell) và con của một shell được
// bảo vệ: shell tương tác thấy con trực tiếp của nó bị dừng sẽ in "suspended" và giành lại bàn
// phím. Cây con của build/test (vd. claude → zsh -c → tsc) thì dừng từ trên xuống, chạy lại từ
// dưới lên, nên shell -c ở giữa không kịp thấy con mình dừng.
// Windows không có SIGSTOP: chỉ đo, không hãm, không tắt.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::jsutil::{nd, now_ms, ser_num};
use crate::sys::{self, LIMITS_SUPPORTED};
use crate::{lock, Inner, Latch};

const TICK_EVERY: Duration = Duration::from_secs(1);
const DUTY_PERIOD: Duration = Duration::from_millis(100);
const MIN_DUTY: f64 = 0.05;
const KILL_COOLDOWN_MS: f64 = 5000.0;
const TOP_PROCS: usize = 5;

static SHELL_NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(ba|z|da|k|tc|c|fi|mk|)sh$").unwrap());
static PS_LINE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\t\n\f\r ]*([0-9]+)[\t\n\f\r ]+([0-9]+)[\t\n\f\r ]+([0-9]+)[\t\n\f\r ]+([^\t\n\f\r ]+)[\t\n\f\r ]+(.*)$").unwrap());

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Limits {
    #[serde(default, deserialize_with = "nd", serialize_with = "ser_num")]
    pub cpu: f64, // số nhân; 0 = không giới hạn
    #[serde(default, rename = "ramMb", deserialize_with = "nd", serialize_with = "ser_num")]
    pub ram_mb: f64, // 0 = không giới hạn
}

#[derive(Debug, Clone, Default, Serialize)]
struct UsageInfo {
    #[serde(serialize_with = "ser_num")]
    cpu: f64,
    #[serde(rename = "ramMb", serialize_with = "ser_num")]
    ram_mb: f64,
    procs: i64,
    #[serde(serialize_with = "ser_num")]
    duty: f64,
    #[serde(serialize_with = "ser_num")]
    at: f64,
    // Từng phiên PTY (màn Monitor của AI Hub). None → `null`, như slice nil của Go.
    sessions: Option<Vec<SessUsage>>,
}

// Mức dùng của cả cây tiến trình dưới một phiên, kèm vài tiến trình nặng nhất trong cây.
#[derive(Debug, Clone, Serialize)]
struct SessUsage {
    #[serde(rename = "nodeId")]
    node_id: String,
    agent: String,
    cwd: String,
    #[serde(rename = "startedAt", serialize_with = "ser_num")]
    started_at: f64,
    #[serde(serialize_with = "ser_num")]
    cpu: f64, // số nhân
    #[serde(rename = "ramMb", serialize_with = "ser_num")]
    ram_mb: f64,
    procs: i64,
    top: Vec<ProcUsage>,
}

#[derive(Debug, Clone, Serialize)]
struct ProcUsage {
    pid: i32,
    name: String,
    #[serde(serialize_with = "ser_num")]
    cpu: f64,
    #[serde(rename = "ramMb", serialize_with = "ser_num")]
    ram_mb: f64,
}

#[derive(Debug, Clone)]
struct Proc {
    pid: i32,
    ppid: i32,
    rss_kb: f64,
    cpu: f64,
    name: String,
}

// "1-02:03:04.56" | "02:03.45" | "3.45" → giây.
pub(crate) fn cpu_seconds(t: &str) -> f64 {
    let (d, rest) = match t.find('-') {
        Some(i) => (&t[..i], &t[i + 1..]),
        None => ("0", t),
    };
    let mut acc = 0.0;
    for x in rest.split(':') {
        acc = acc * 60.0 + x.parse::<f64>().unwrap_or(0.0);
    }
    acc + d.parse::<f64>().unwrap_or(0.0) * 86400.0
}

// filepath.Base của Go, bản đủ dùng cho tên lệnh `ps` in ra.
fn base_name(p: &str) -> &str {
    if p.is_empty() {
        return ".";
    }
    let seps: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let t = p.trim_end_matches(seps);
    if t.is_empty() {
        return "/";
    }
    match t.rfind(seps) {
        Some(i) => &t[i + 1..],
        None => t,
    }
}

fn parse_ps(out: &str) -> HashMap<i32, Proc> {
    let mut procs = HashMap::new();
    for line in out.split('\n') {
        let Some(m) = PS_LINE_RE.captures(line) else { continue };
        let pid: i32 = m[1].parse().unwrap_or(0);
        let ppid: i32 = m[2].parse().unwrap_or(0);
        let rss: f64 = m[3].parse().unwrap_or(0.0);
        let base = base_name(m[5].trim());
        let name = base.strip_prefix('-').unwrap_or(base).to_string();
        procs.insert(pid, Proc { pid, ppid, rss_kb: rss, cpu: cpu_seconds(&m[4]), name });
    }
    procs
}

fn read_ps() -> Option<HashMap<i32, Proc>> {
    let out = Command::new("ps").args(["-A", "-o", "pid=,ppid=,rss=,time=,comm="]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(parse_ps(&String::from_utf8_lossy(&out.stdout)))
}

struct LimState {
    lim: Limits,
    usage: UsageInfo,
    prev: HashMap<i32, f64>, // pid → giây CPU lần đo trước
    prev_at: f64,
    duty: f64,             // phần thời gian cây con được chạy
    groups: Vec<Vec<i32>>, // cây con bị hãm, mỗi cây từ trên xuống
    stopped: bool,         // đang ở pha dừng của chu kỳ
    last_kill: f64,
    last_warn: f64,
    watch_till: f64, // màn Settings đang mở: vẫn đo dù chưa đặt giới hạn
    running: bool,
}

impl LimState {
    fn resume_all(&mut self) {
        for g in &self.groups {
            for pid in g.iter().rev() {
                sys::signal_cont(*pid);
            }
        }
        self.stopped = false;
    }

    fn pause_all(&mut self) {
        for g in &self.groups {
            for pid in g {
                sys::signal_stop(*pid);
            }
        }
        self.stopped = true;
    }
}

pub(crate) struct Limiter {
    st: Mutex<LimState>,
    quit: Latch,
}

// Trạng thái lúc đi cây tiến trình của một lần đo.
struct Walk<'a> {
    kids: &'a HashMap<i32, Vec<&'a Proc>>,
    prev: &'a HashMap<i32, f64>,
    wall: f64,
    cpu: f64,
    rss_kb: f64,
    cpu_free: f64,
    count: i64,
    next_groups: Vec<Vec<i32>>,
    candidates: Vec<&'a Proc>, // tiến trình được phép tắt khi vượt RAM
    tree: Vec<ProcUsage>,      // tiến trình của phiên đang đi
    next_prev: HashMap<i32, f64>,
}

impl<'a> Walk<'a> {
    fn used(&self, p: &Proc) -> f64 {
        match self.prev.get(&p.pid) {
            Some(pr) if self.wall > 0.0 => (p.cpu - pr).max(0.0) / self.wall,
            _ => 0.0,
        }
    }

    // protected = shell phiên, con trực tiếp của nó, và con của mọi shell được bảo vệ.
    fn walk(&mut self, p: &'a Proc, is_root: bool, is_protected: bool, group: &mut Vec<i32>) {
        let used = self.used(p);
        self.count += 1;
        self.cpu += used;
        self.rss_kb += p.rss_kb;
        self.tree.push(ProcUsage { pid: p.pid, name: p.name.clone(), cpu: used, ram_mb: p.rss_kb / 1024.0 });
        self.next_prev.insert(p.pid, p.cpu);
        if is_protected {
            self.cpu_free += used;
        } else {
            group.push(p.pid);
            self.candidates.push(p);
        }
        let kids = self.kids;
        let Some(children) = kids.get(&p.pid) else { return };
        for c in children {
            if is_protected && (is_root || SHELL_NAME_RE.is_match(&p.name)) {
                self.walk(c, false, true, &mut Vec::new());
            } else if is_protected {
                let mut g = Vec::new();
                self.walk(c, false, false, &mut g);
                self.next_groups.push(g);
            } else {
                self.walk(c, false, false, group);
            }
        }
    }
}

fn gb(mb: f64) -> String {
    format!("{:.1}", mb / 1024.0)
}

impl Limiter {
    pub(crate) fn new() -> Self {
        Limiter {
            st: Mutex::new(LimState {
                lim: Limits::default(),
                usage: UsageInfo::default(),
                prev: HashMap::new(),
                prev_at: 0.0,
                duty: 1.0,
                groups: Vec::new(),
                stopped: false,
                last_kill: 0.0,
                last_warn: 0.0,
                watch_till: 0.0,
                running: false,
            }),
            quit: Latch::new(),
        }
    }

    // Chu kỳ hãm: chạy duty×100ms, dừng phần còn lại. Không hãm thì ngủ chờ.
    fn cycle(&self) {
        loop {
            let (d, active) = {
                let mut st = lock(&self.st);
                let active = st.duty < 1.0 && !st.groups.is_empty();
                if (!active && st.stopped) || active {
                    st.resume_all();
                }
                (st.duty, active)
            };
            if !active {
                if self.quit.wait_timeout(DUTY_PERIOD) {
                    return;
                }
                continue;
            }
            if self.quit.wait_timeout(DUTY_PERIOD.mul_f64(d.clamp(0.0, 1.0))) {
                return;
            }
            let d = {
                let mut st = lock(&self.st);
                if st.duty < 1.0 {
                    st.pause_all();
                }
                st.duty
            };
            if self.quit.wait_timeout(DUTY_PERIOD.mul_f64((1.0 - d).clamp(0.0, 1.0))) {
                return;
            }
        }
    }

    fn measure(&self, inner: &Inner) {
        {
            let mut st = lock(&self.st);
            let idle = st.lim.cpu == 0.0 && st.lim.ram_mb == 0.0 && now_ms() > st.watch_till;
            if idle {
                st.prev = HashMap::new();
                st.prev_at = 0.0;
                return;
            }
        }
        let sessions = inner.live_sessions();
        let roots: Vec<i32> = sessions.iter().map(|s| s.proc.pid()).collect();
        let procs = if roots.is_empty() {
            HashMap::new()
        } else {
            match read_ps() {
                Some(p) => p,
                None => return,
            }
        };

        let mut guard = lock(&self.st);
        let st = &mut *guard;
        let now = now_ms();
        let wall = if st.prev_at > 0.0 { (now - st.prev_at) / 1000.0 } else { 0.0 };
        let mut kids: HashMap<i32, Vec<&Proc>> = HashMap::new();
        for p in procs.values() {
            kids.entry(p.ppid).or_default().push(p);
        }
        for k in kids.values_mut() {
            // ps đã theo thứ tự pid; map thì không — xếp lại cho ổn định
            k.sort_by_key(|p| p.pid);
        }

        let prev = std::mem::take(&mut st.prev);
        let mut w = Walk {
            kids: &kids,
            prev: &prev,
            wall,
            cpu: 0.0,
            rss_kb: 0.0,
            cpu_free: 0.0,
            count: 0,
            next_groups: Vec::new(),
            candidates: Vec::new(),
            tree: Vec::new(),
            next_prev: HashMap::new(),
        };
        let mut per_sess: Option<Vec<SessUsage>> = None;
        for (i, pid) in roots.iter().enumerate() {
            let Some(p) = procs.get(pid) else { continue };
            let (c0, r0, n0) = (w.cpu, w.rss_kb, w.count);
            w.tree.clear();
            w.walk(p, true, true, &mut Vec::new());
            // Nặng nhất trước: CPU, rồi RAM.
            w.tree.sort_by(|a, b| {
                if a.cpu != b.cpu {
                    return b.cpu.partial_cmp(&a.cpu).unwrap_or(std::cmp::Ordering::Equal);
                }
                b.ram_mb.partial_cmp(&a.ram_mb).unwrap_or(std::cmp::Ordering::Equal)
            });
            let top: Vec<ProcUsage> = w.tree.iter().take(TOP_PROCS).cloned().collect();
            let s = &sessions[i];
            per_sess.get_or_insert_with(Vec::new).push(SessUsage {
                node_id: s.node_id.clone(),
                agent: s.agent.clone(),
                cwd: s.cwd.clone(),
                started_at: s.started_at,
                cpu: w.cpu - c0,
                ram_mb: (w.rss_kb - r0) / 1024.0,
                procs: w.count - n0,
                top,
            });
        }
        let Walk { cpu, rss_kb, cpu_free, count, next_groups, mut candidates, next_prev, .. } = w;
        st.prev = next_prev;
        st.prev_at = now;

        // CPU: nhu cầu thật của cây con = mức đo được / phần thời gian nó được chạy.
        if LIMITS_SUPPORTED && st.lim.cpu > 0.0 && wall > 0.0 {
            let throttled = cpu - cpu_free;
            let demand = throttled / st.duty.max(MIN_DUTY);
            let room = (st.lim.cpu - cpu_free).max(0.0);
            let want = if demand > room { MIN_DUTY.max(room / demand) } else { 1.0 };
            st.duty = (st.duty * 0.5 + want * 0.5).min(1.0);
            if want == 1.0 && st.duty > 0.95 {
                st.duty = 1.0;
            }
        } else {
            st.duty = 1.0;
        }

        // Nhóm cũ không còn trong danh sách mới thì cho chạy lại trước khi thay.
        if st.stopped {
            st.resume_all();
        }
        st.groups = next_groups.into_iter().filter(|g| !g.is_empty()).collect();

        st.usage = UsageInfo { cpu, ram_mb: rss_kb / 1024.0, procs: count, duty: st.duty, at: now, sessions: per_sess };

        // RAM: tắt tiến trình con lớn nhất, chờ RSS giảm rồi mới xét tiếp.
        if LIMITS_SUPPORTED && st.lim.ram_mb > 0.0 && st.usage.ram_mb > st.lim.ram_mb && now - st.last_kill > KILL_COOLDOWN_MS {
            candidates.sort_by(|a, b| b.rss_kb.partial_cmp(&a.rss_kb).unwrap_or(std::cmp::Ordering::Equal));
            if let Some(big) = candidates.first() {
                st.last_kill = now;
                let pid = big.pid;
                sys::signal_term(pid);
                sys::signal_cont(pid);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    sys::signal_kill(pid);
                });
                alert(
                    inner,
                    format!(
                        "Terminals use {} GB of RAM, over the {} GB limit — stopped {} (pid {}, {} GB).",
                        gb(st.usage.ram_mb),
                        gb(st.lim.ram_mb),
                        big.name,
                        big.pid,
                        gb(big.rss_kb / 1024.0)
                    ),
                );
            } else if now - st.last_warn > 60e3 {
                st.last_warn = now;
                alert(
                    inner,
                    format!(
                        "Terminals use {} GB of RAM, over the {} GB limit. Only shells and agents are running, so nothing was stopped.",
                        gb(st.usage.ram_mb),
                        gb(st.lim.ram_mb)
                    ),
                );
            }
        }
    }

    pub(crate) fn set(&self, next: Limits) -> Limits {
        let mut st = lock(&self.st);
        st.lim = Limits { cpu: next.cpu.max(0.0), ram_mb: next.ram_mb.max(0.0) };
        if st.lim.cpu == 0.0 {
            st.duty = 1.0;
            if st.stopped {
                st.resume_all();
            }
        }
        st.lim
    }

    pub(crate) fn get(&self) -> Value {
        let mut st = lock(&self.st);
        st.watch_till = now_ms() + 5000.0;
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        json!({
            "limits": st.lim,
            "usage": st.usage,
            "supported": LIMITS_SUPPORTED,
            "cores": cores,
            "totalMb": crate::jsutil::num(sys::total_mem_mb()),
        })
    }

    // Thoát khi cây con đang ở pha dừng thì chúng dừng mãi — cho chạy lại trước khi tắt.
    pub(crate) fn stop(&self) {
        let mut st = lock(&self.st);
        if st.running {
            self.quit.open();
            st.running = false;
        }
        st.duty = 1.0;
        st.resume_all();
    }
}

fn alert(inner: &Inner, msg: String) {
    inner.emit("alert", json!({ "msg": msg }));
}

pub(crate) fn start(inner: &Arc<Inner>) {
    {
        let mut st = lock(&inner.limiter.st);
        if st.running {
            return;
        }
        st.running = true;
    }
    let a = inner.clone();
    std::thread::spawn(move || loop {
        a.limiter.measure(&a);
        if a.limiter.quit.wait_timeout(TICK_EVERY) {
            return;
        }
    });
    let b = inner.clone();
    std::thread::spawn(move || b.limiter.cycle());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_seconds_cases() {
        for (input, want) in [("3.45", 3.45), ("02:03.45", 123.45), ("1:02:03.5", 3723.5), ("1-02:03:04.56", 86400.0 + 7384.56)] {
            let got = cpu_seconds(input);
            assert!((got - want).abs() <= 1e-9, "cpu_seconds({input:?}) = {got}, muốn {want}");
        }
    }

    #[test]
    fn ps_lines_are_parsed() {
        let procs = parse_ps("    1     0   1234   0:01.50 /sbin/launchd\n  77     1    512 1-00:00:02.00 -zsh\nrubbish\n   9    77      8   0:00.00 /Applications/My App.app/Contents/MacOS/My App\n");
        assert_eq!(procs.len(), 3);
        assert_eq!(procs[&1].name, "launchd");
        assert_eq!(procs[&1].rss_kb, 1234.0);
        assert_eq!(procs[&77].name, "zsh");
        assert_eq!(procs[&77].ppid, 1);
        assert!((procs[&77].cpu - 86402.0).abs() < 1e-9);
        assert_eq!(procs[&9].name, "My App");
    }

    #[test]
    fn shells_are_recognised() {
        for s in ["sh", "bash", "zsh", "dash", "fish", "tcsh", "mksh"] {
            assert!(SHELL_NAME_RE.is_match(s), "{s}");
        }
        assert!(!SHELL_NAME_RE.is_match("node"));
    }

    #[test]
    fn limits_json_matches_go() {
        let l = Limiter::new();
        assert_eq!(l.set(Limits { cpu: -1.0, ram_mb: 2048.0 }), Limits { cpu: 0.0, ram_mb: 2048.0 });
        let v = l.get();
        assert_eq!(serde_json::to_string(&v["limits"]).unwrap(), r#"{"cpu":0,"ramMb":2048}"#);
        assert_eq!(serde_json::to_string(&v["usage"]).unwrap(), r#"{"at":0,"cpu":0,"duty":0,"procs":0,"ramMb":0,"sessions":null}"#);
        assert_eq!(v["supported"], LIMITS_SUPPORTED);
    }
}
