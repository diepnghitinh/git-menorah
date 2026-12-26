// Nơi làm việc của một agent ngoài thư mục của chính nó: worktree nó tạo ở repo A hay ở các repo con
// bên trong, và repo con nó sửa thẳng. Sidebar Agents vẽ chúng (cùng sub agent) thành dòng con.
//
// Ba dấu vết trong transcript, phiên chính lẫn sub agent:
//   - cwd của mỗi dòng (sub agent có worktree riêng, EnterWorktree);
//   - thư mục của tệp đã sửa;
//   - khoảng thời gian chạy lệnh có `worktree add`. Không phân tích lệnh: agent hay viết vòng lặp và
//     biến (`for R in …; do git -C $R worktree add $W`). Thay vào đó xem git ghi nhận worktree nào
//     đúng lúc lệnh chạy, trong repo A và các repo con của nó.
// Chỉ đọc tệp của .git, không chạy lệnh git nào: sidebar hỏi vài giây một lần cho mọi agent.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;

const MAX_DIRS: usize = 4000; // thư mục nhớ cho một transcript, và số thư mục đọc khi tìm repo con
const MAX_PLACES: usize = 40;
const REPO_DEPTH: usize = 4;
const REPO_TTL: Duration = Duration::from_secs(60);
const ADD_SLACK_MS: f64 = 2e3;
const ADD_MAX_MS: f64 = 10.0 * 60e3; // lệnh chưa có kết quả: coi như còn chạy, tối đa chừng này
const MANIFESTS: [&str; 10] =
    ["package.json", "Cargo.toml", "go.mod", "pyproject.toml", "pom.xml", "build.gradle", "build.gradle.kts", "composer.json", "Gemfile", "pubspec.yaml"];

static PATCH_FILE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\*\*\* (?:Add|Update|Delete) File: (.+)$").unwrap());

#[derive(Clone, Default)]
struct Seen {
    last: f64,
    edit: bool,
}

#[derive(Clone)]
struct Add {
    id: String,
    from: f64,
    to: f64, // 0 = chưa có kết quả
}

#[derive(Clone, Default)]
pub(crate) struct Trace {
    cwd: String,
    edit: String,  // thư mục của tệp sửa gần nhất
    brief: String, // đề bài (tin đầu tiên): thường ghi "work in <worktree>"
    dirs: HashMap<String, Seen>,
    adds: Vec<Add>,
}

impl Trace {
    fn see(&mut self, dir: &str, t: f64, edit: bool) {
        if !Path::new(dir).is_absolute() {
            return;
        }
        if let Some(s) = self.dirs.get_mut(dir) {
            s.last = s.last.max(t);
            s.edit |= edit;
        } else if self.dirs.len() < MAX_DIRS {
            self.dirs.insert(dir.to_string(), Seen { last: t, edit });
        }
        if edit && self.edit != dir {
            self.edit = dir.to_string();
        } else if !edit && self.cwd != dir {
            self.cwd = dir.to_string();
        }
    }

    fn see_file(&mut self, file: &str, t: f64) {
        let p = if Path::new(file).is_absolute() { PathBuf::from(file) } else { Path::new(&self.cwd).join(file) };
        if let Some(d) = p.parent() {
            self.see(&clean_path(&d.to_string_lossy()), t, true);
        }
    }

    fn end(&mut self, id: &str, t: f64) {
        for a in self.adds.iter_mut().filter(|a| a.to == 0.0 && a.id == id) {
            a.to = t;
        }
    }

    fn waiting(&self) -> bool {
        self.adds.iter().any(|a| a.to == 0.0)
    }

    pub(super) fn claude(&mut self, j: &ClaudeLine) {
        let t = parse_ts(&j.timestamp);
        if !j.cwd.is_empty() {
            self.see(&j.cwd, t, false);
        }
        let Some(m) = &j.message else { return };
        let c = raw(&m.content);
        if j.typ == "user" {
            if self.brief.is_empty() {
                self.brief = clip(&raw_string(c).unwrap_or_else(|| result_text(c)), 8000);
            }
            if self.waiting() {
                for p in parse_json::<Vec<ContentPart>>(c.as_bytes()).unwrap_or_default().iter().filter(|p| p.typ == "tool_result") {
                    self.end(&p.tool_use_id, t);
                }
            }
            return;
        }
        if j.typ != "assistant" || !c.contains("\"tool_use\"") {
            return;
        }
        #[derive(Deserialize, Default)]
        struct In {
            #[serde(default, deserialize_with = "nd")]
            file_path: String,
            #[serde(default, deserialize_with = "nd")]
            notebook_path: String,
            #[serde(default, deserialize_with = "nd")]
            command: String,
        }
        for p in parse_json::<Vec<ContentPart>>(c.as_bytes()).unwrap_or_default().into_iter().filter(|p| p.typ == "tool_use") {
            let edit = matches!(p.name.as_str(), "Edit" | "Write" | "MultiEdit" | "NotebookEdit");
            if !edit && !matches!(p.name.as_str(), "Bash" | "PowerShell") {
                continue;
            }
            let x: In = parse_json(raw(&p.input).as_bytes()).unwrap_or_default();
            if edit {
                let f = if x.file_path.is_empty() { &x.notebook_path } else { &x.file_path };
                if !f.is_empty() {
                    self.see_file(f, t);
                }
            } else if x.command.contains("worktree add") {
                self.adds.push(Add { id: p.id, from: t, to: 0.0 });
            }
        }
    }

    pub(super) fn codex(&mut self, j: &CodexLine) {
        let t = parse_ts(&j.timestamp);
        let Some(p) = &j.payload else { return };
        if !p.cwd.is_empty() {
            self.see(&p.cwd, t, false);
        }
        match p.typ.as_str() {
            "function_call" | "custom_tool_call" | "local_shell_call" => {
                let Some(r) = [raw(&p.arguments), raw(&p.input), raw(&p.action)].into_iter().find(|r| !is_nullish(r)) else { return };
                // arguments là JSON nằm trong chuỗi; input của apply_patch là chữ thường.
                let text = raw_string(r).unwrap_or_else(|| r.to_string());
                if text.contains("worktree add") {
                    self.adds.push(Add { id: p.call_id.clone(), from: t, to: 0.0 });
                }
                if text.contains("*** ") {
                    for f in PATCH_FILE_RE.captures_iter(&text) {
                        self.see_file(js_trim(&f[1]), t);
                    }
                }
            }
            "function_call_output" | "custom_tool_call_output" => self.end(&p.call_id, t),
            _ => {}
        }
    }

    fn added_at(&self, t: f64, now: f64) -> bool {
        self.adds.iter().any(|a| {
            let to = if a.to == 0.0 { now.min(a.from + ADD_MAX_MS) } else { a.to };
            t >= a.from - ADD_SLACK_MS && t <= to + ADD_SLACK_MS
        })
    }
}

// ─── Git, đọc thẳng từ tệp ──────────────────────────────────────────────────

struct Root {
    path: PathBuf,
    git: PathBuf,    // thư mục .git của checkout này
    common: PathBuf, // .git chung của repo
    worktree: bool,
}

fn real(p: &Path) -> Option<PathBuf> {
    let r = fs::canonicalize(p).ok()?;
    // Windows trả \\?\C:\… — bỏ tiền tố để so được với đường dẫn thường.
    match r.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(s) if !s.starts_with("UNC") => Some(PathBuf::from(s)),
        _ => Some(r),
    }
}

fn read_line(p: &Path) -> Option<String> {
    Some(fs::read_to_string(p).ok()?.lines().next()?.trim().to_string()).filter(|s| !s.is_empty())
}

// Checkout nằm đúng ở `dir` (đã canonicalize), nếu có.
fn root_at(dir: &Path) -> Option<Root> {
    let dot = dir.join(".git");
    let st = fs::metadata(&dot).ok()?;
    let git = if st.is_dir() { real(&dot)? } else { real(&dir.join(read_line(&dot)?.strip_prefix("gitdir:")?.trim()))? };
    let (common, worktree) = match read_line(&git.join("commondir")) {
        Some(c) => (real(&git.join(c))?, true),
        None => (git.clone(), false),
    };
    Some(Root { path: dir.to_path_buf(), git, common, worktree })
}

#[derive(Default)]
struct Roots(HashMap<PathBuf, Option<Rc<Root>>>);

impl Roots {
    // Checkout chứa `dir`. Thư mục không còn (worktree đã gỡ) → None, đừng nhận nhầm repo bên ngoài nó.
    fn of(&mut self, dir: &str) -> Option<Rc<Root>> {
        self.up(&real(Path::new(dir)).filter(|_| !dir.is_empty())?)
    }

    fn up(&mut self, dir: &Path) -> Option<Rc<Root>> {
        if let Some(r) = self.0.get(dir) {
            return r.clone();
        }
        let r = match root_at(dir) {
            Some(r) => Some(Rc::new(r)),
            None => dir.parent().and_then(|p| self.up(p)),
        };
        self.0.insert(dir.to_path_buf(), r.clone());
        r
    }
}

impl Root {
    fn branch(&self) -> String {
        match read_line(&self.git.join("HEAD")) {
            Some(h) => match h.strip_prefix("ref:") {
                Some(r) => r.trim().trim_start_matches("refs/heads/").to_string(),
                None => h.chars().take(7).collect(),
            },
            None => String::new(),
        }
    }

    // Checkout chính của repo (chính nó nếu không phải worktree).
    fn main(&self) -> PathBuf {
        if !self.worktree {
            return self.path.clone();
        }
        match (self.common.file_name(), self.common.parent()) {
            (Some(n), Some(p)) if n == ".git" => p.to_path_buf(),
            _ => self.common.clone(),
        }
    }

    // Sub project (thư mục có package.json, Cargo.toml…) gần `dir` nhất trong checkout; "" = ở gốc.
    fn project(&self, dir: &str) -> String {
        let Some(dir) = real(Path::new(dir)) else { return String::new() };
        dir.ancestors()
            .take_while(|d| *d != self.path && d.starts_with(&self.path))
            .find(|d| MANIFESTS.iter().any(|m| d.join(m).is_file()))
            .and_then(|d| d.strip_prefix(&self.path).ok())
            .map(|d| d.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default()
    }
}

// .git chung của `root` và của các repo con bên trong (theo cả symlink tới repo khác).
fn repos_in(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut todo = VecDeque::from([(root.to_path_buf(), 0)]);
    while let Some((dir, depth)) = todo.pop_front() {
        let Some(dir) = real(&dir) else { continue };
        if seen.len() >= MAX_DIRS || !seen.insert(dir.clone()) {
            continue;
        }
        if let Some(r) = root_at(&dir) {
            out.push(r.common);
            if depth > 0 {
                continue;
            }
        }
        if depth == REPO_DEPTH {
            continue;
        }
        for e in fs::read_dir(&dir).into_iter().flatten().filter_map(|e| e.ok()) {
            let n = e.file_name();
            let n = n.to_string_lossy();
            let skip = n.starts_with('.') || matches!(&*n, "node_modules" | "target" | "dist" | "build" | "vendor" | "bin" | "obj" | "venv");
            if !skip && e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink()) && e.path().is_dir() {
                todo.push_back((e.path(), depth + 1));
            }
        }
    }
    out
}

// Worktree git đang ghi nhận của một repo: thư mục và lúc tạo. `commondir` chỉ được ghi một lần, lúc
// `git worktree add`.
fn registered(common: &Path) -> Vec<(PathBuf, f64)> {
    fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let d = e.ok()?.path();
            let at = mtime_ms(&fs::metadata(d.join("commondir")).ok()?);
            let dot = d.join(read_line(&d.join("gitdir"))?);
            Some((real(dot.parent()?)?, at))
        })
        .collect()
}

// ─── Op `children` ──────────────────────────────────────────────────────────

#[derive(Serialize)]
pub(crate) struct Place {
    path: String,
    repo: String, // checkout chính của repo
    branch: String,
    worktree: bool,
    projects: Vec<String>, // sub project đã sửa trong đó
    #[serde(serialize_with = "ser_num")]
    last: f64,
}

#[derive(Serialize)]
pub(crate) struct ChildAgent {
    #[serde(flatten)]
    sub: Subagent,
    place: String, // path của Place nó làm việc; "" = ở thư mục của agent chính
    project: String,
}

#[derive(Serialize)]
pub(crate) struct Children {
    subs: Vec<ChildAgent>,
    places: Vec<Place>,
}

#[derive(Deserialize, Default)]
pub(crate) struct ChildrenArgs {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    pub node_id: String,
    #[serde(default, rename = "sessionId", deserialize_with = "nd")]
    pub session_id: String,
    #[serde(default, deserialize_with = "nd")]
    pub agent: String,
    #[serde(default, deserialize_with = "nd")]
    pub cwd: String,
    #[serde(default, deserialize_with = "nd")]
    pub repo: String,
}

pub(crate) type RepoCache = HashMap<PathBuf, (Instant, Arc<Vec<PathBuf>>)>;

impl Inner {
    fn read_trace(&self, file: &Path, agent: &str) -> Trace {
        let mut cache = lock(&self.trace_cache);
        let (offset, trace) = cache.entry(file.to_path_buf()).or_default();
        let Ok(st) = fs::metadata(file) else { return trace.clone() };
        if st.len() < *offset {
            (*offset, *trace) = Default::default();
        }
        if st.len() > *offset {
            *offset = each_line(file, *offset, st.len(), |_, l| {
                if agent == "codex" {
                    if let Some(j) = parse_json::<CodexLine>(l) {
                        trace.codex(&j);
                    }
                } else if let Some(j) = parse_json::<ClaudeLine>(l) {
                    trace.claude(&j);
                }
            });
        }
        trace.clone()
    }

    fn repos_under(&self, root: &Path) -> Arc<Vec<PathBuf>> {
        if let Some((at, l)) = lock(&self.repo_cache).get(root) {
            if at.elapsed() < REPO_TTL {
                return l.clone();
            }
        }
        let l = Arc::new(repos_in(root));
        lock(&self.repo_cache).insert(root.to_path_buf(), (Instant::now(), l.clone()));
        l
    }

    pub(crate) fn children(&self, x: &ChildrenArgs, sub_cutoff: f64) -> Children {
        let now = now_ms();
        let mut subs = if x.agent == "codex" { Vec::new() } else { self.subagents_traced(&x.session_id) };
        let main = self.transcript_file(&x.agent, &x.session_id).map(|f| self.read_trace(&f, &x.agent)).unwrap_or_default();

        let mut roots = Roots::default();
        let own = roots.of(&x.cwd);
        let is_own = |r: &Root| own.as_ref().is_some_and(|o| o.path == r.path);
        // Chỉ repo con nằm trong repo / thư mục của agent mới tính khi nó không phải worktree: sửa
        // ~/.claude hay một bản clone trong /tmp không phải việc của sub project nào.
        let homes: Vec<PathBuf> = [&x.repo, &x.cwd].into_iter().filter(|p| !p.is_empty()).filter_map(|p| real(Path::new(p))).collect();

        let mut found: HashMap<PathBuf, (Rc<Root>, f64, BTreeSet<String>)> = HashMap::new();
        let mut commons: BTreeSet<PathBuf> = BTreeSet::new();
        for tr in std::iter::once(&main).chain(subs.iter().map(|(_, t)| t)) {
            for (dir, s) in &tr.dirs {
                let Some(r) = roots.of(dir) else { continue };
                commons.insert(r.common.clone());
                if is_own(&r) || !(r.worktree || (s.edit && homes.iter().any(|h| r.path.starts_with(h)))) {
                    continue;
                }
                let project = if s.edit { r.project(dir) } else { String::new() };
                let e = found.entry(r.path.clone()).or_insert_with(|| (r.clone(), 0.0, BTreeSet::new()));
                e.1 = e.1.max(s.last);
                if !project.is_empty() {
                    e.2.insert(project);
                }
            }
        }
        let traces: Vec<&Trace> = std::iter::once(&main).chain(subs.iter().map(|(_, t)| t)).filter(|t| !t.adds.is_empty()).collect();
        if !traces.is_empty() {
            for h in &homes {
                commons.extend(self.repos_under(h).iter().cloned());
            }
            for (path, at) in commons.iter().flat_map(|c| registered(c)) {
                if found.contains_key(&path) || !traces.iter().any(|t| t.added_at(at, now)) {
                    continue;
                }
                if let Some(r) = roots.up(&path).filter(|r| r.path == path && !is_own(r)) {
                    found.insert(path, (r, at, BTreeSet::new()));
                }
            }
        }

        let mut places: Vec<Place> = found
            .into_values()
            .map(|(r, last, projects)| Place {
                path: r.path.to_string_lossy().into_owned(),
                repo: r.main().to_string_lossy().into_owned(),
                branch: r.branch(),
                worktree: r.worktree,
                projects: projects.into_iter().collect(),
                last,
            })
            .collect();
        // Quá nhiều thì giữ nơi mới đụng tới; thứ tự trả về cố định để dòng con không nhảy chỗ.
        places.sort_by(|a, b| b.last.total_cmp(&a.last));
        places.truncate(MAX_PLACES);
        places.sort_by(|a, b| (&a.repo, &a.path).cmp(&(&b.repo, &b.path)));

        subs.retain(|(s, _)| s.state == "running" || s.last > sub_cutoff);
        let subs = subs
            .into_iter()
            .map(|(sub, t)| {
                let (cwd, edit) = (roots.of(&t.cwd), roots.of(&t.edit));
                let listed = |r: &Option<Rc<Root>>| r.as_ref().map(|r| r.path.to_string_lossy().into_owned()).filter(|p| places.iter().any(|x| x.path == *p));
                let place = listed(&cwd)
                    .or_else(|| listed(&edit))
                    .or_else(|| places.iter().filter(|p| mentions(&t.brief, &p.path)).max_by_key(|p| p.path.len()).map(|p| p.path.clone()))
                    .unwrap_or_default();
                let project = [(&edit, &t.edit), (&cwd, &t.cwd)]
                    .into_iter()
                    .filter_map(|(r, d)| r.as_ref().filter(|r| if place.is_empty() { is_own(r) } else { r.path == Path::new(&place) }).map(|r| r.project(d)))
                    .find(|p| !p.is_empty())
                    .unwrap_or_default();
                ChildAgent { sub, place, project }
            })
            .collect();
        Children { subs, places }
    }
}

// `text` nhắc tới đúng thư mục `path`: /a/b không khớp /a/bc, /a/b-2, /a/b.git; dấu chấm hết câu thì được.
fn mentions(text: &str, path: &str) -> bool {
    text.match_indices(path).any(|(i, _)| {
        let mut rest = text[i + path.len()..].chars();
        match rest.next() {
            Some('.') => !rest.next().is_some_and(char::is_alphanumeric),
            Some(c) => !(c.is_alphanumeric() || c == '-' || c == '_'),
            None => true,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let o = Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    fn repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["commit", "-q", "--allow-empty", "-m", "x"]);
    }

    fn iso(ms: f64) -> String {
        // parse_ts đọc ISO; dựng từ epoch bằng cách tính ngày (thuật toán civil).
        let s = (ms / 1000.0) as i64;
        let (days, rem) = (s.div_euclid(86400), s.rem_euclid(86400));
        let z = days + 719468;
        let era = z.div_euclid(146097);
        let doe = z.rem_euclid(146097);
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
        let y = yoe + era * 400 + i64::from(m <= 2);
        format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
    }

    // Repo A có hai repo con; agent chạy ở worktree riêng của A, tạo worktree ở cả hai repo con bằng
    // một vòng lặp có biến, sửa thẳng repo con thứ ba, và giao việc cho sub agent.
    #[test]
    fn worktrees_and_sub_agents_of_an_agent() {
        let (agentd, _rx, root) = crate::testutil::start("children");
        let inner = &agentd.inner;
        let root = real(&root).unwrap();
        let a = root.join("A");
        repo(&a);
        for s in ["backend/api", "frontend/web", "shared"] {
            repo(&a.join(s));
        }
        git(&a, &["worktree", "add", "-q", ".worktrees/own", "-b", "feat/own"]);
        // Có từ trước, không phải của agent này.
        git(&a.join("backend/api"), &["worktree", "add", "-q", ".worktrees/old", "-b", "feat/old"]);
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        fs::File::options().write(true).open(a.join("backend/api/.git/worktrees/old/commondir")).unwrap().set_modified(long_ago).unwrap();
        let start = now_ms();
        for s in ["backend/api", "frontend/web"] {
            git(&a.join(s), &["worktree", "add", "-q", ".worktrees/login", "-b", "feat/login"]);
        }
        let (own, api, web) = (a.join(".worktrees/own"), a.join("backend/api/.worktrees/login"), a.join("frontend/web/.worktrees/login"));
        for d in ["packages/ui/src", "packages/core"] {
            fs::create_dir_all(web.join(d)).unwrap();
        }
        fs::write(web.join("packages/ui/package.json"), "{}").unwrap();

        let sid = "sess-children";
        let proj = root.join("claude-projects").join("-x");
        let dir = proj.join(sid).join("subagents");
        fs::create_dir_all(&dir).unwrap();
        let line = |typ: &str, cwd: &Path, at: f64, content: Value| json!({ "type": typ, "cwd": cwd, "timestamp": iso(at), "message": { "role": typ, "content": content } }).to_string() + "\n";
        let tool = |id: &str, name: &str, input: Value| json!([{ "type": "tool_use", "id": id, "name": name, "input": input }]);
        fs::write(
            proj.join(format!("{sid}.jsonl")),
            line("user", &own, start - 9e3, json!("Do it"))
                + &line("assistant", &own, start, tool("t1", "Bash", json!({ "command": "for R in $P/api $Q/web; do git -C $R worktree add .worktrees/$N; done" })))
                + &line("user", &own, now_ms() + 1e3, json!([{ "type": "tool_result", "tool_use_id": "t1", "content": "ok" }]))
                + &line("assistant", &own, now_ms(), tool("t2", "Edit", json!({ "file_path": a.join("shared/x.ts") })))
                + &line("assistant", &own, now_ms(), tool("t3", "Edit", json!({ "file_path": own.join("y.ts") }))),
        )
        .unwrap();
        // s1 sửa tệp trong worktree web; s2 chỉ được dặn thư mục; s3 làm ở chỗ của agent chính.
        fs::write(dir.join("agent-s1.jsonl"), line("assistant", &own, now_ms(), tool("u1", "Write", json!({ "file_path": web.join("packages/ui/src/a.ts") })))).unwrap();
        fs::write(dir.join("agent-s2.jsonl"), line("user", &own, now_ms(), json!(format!("Work in {}.", api.display())))).unwrap();
        fs::write(dir.join("agent-s3.jsonl"), line("user", &own, now_ms(), json!("Look around"))).unwrap();

        let args = ChildrenArgs { session_id: sid.into(), agent: "claude".into(), cwd: own.to_string_lossy().into(), repo: a.to_string_lossy().into(), ..Default::default() };
        let got = inner.children(&args, 0.0);
        let places: Vec<(&str, &str, bool)> = got.places.iter().map(|p| (p.path.as_str(), p.branch.as_str(), p.worktree)).collect();
        let shared = a.join("shared");
        assert_eq!(places, [(api.to_str().unwrap(), "feat/login", true), (web.to_str().unwrap(), "feat/login", true), (shared.to_str().unwrap(), "main", false)]);
        assert_eq!(got.places[0].repo, a.join("backend/api").to_string_lossy());
        assert_eq!(got.places[1].projects, ["packages/ui"]);
        let of = |id: &str| got.subs.iter().find(|s| s.sub.id == id).map(|s| (s.place.as_str(), s.project.as_str())).unwrap();
        assert_eq!(of("s1"), (web.to_str().unwrap(), "packages/ui"));
        assert_eq!(of("s2"), (api.to_str().unwrap(), ""));
        assert_eq!(of("s3"), ("", ""));

        // Gỡ worktree thì dòng của nó biến mất, không thành repo chứa nó.
        git(&a.join("frontend/web"), &["worktree", "remove", "--force", ".worktrees/login"]);
        let got = inner.children(&args, 0.0);
        assert!(got.places.iter().all(|p| !p.path.contains("frontend")), "{:?}", got.places.iter().map(|p| &p.path).collect::<Vec<_>>());
        agentd.shutdown();
    }

    #[test]
    fn codex_trace() {
        let mut t = Trace::default();
        for l in [
            json!({ "type": "turn_context", "timestamp": "2026-10-29T10:00:00Z", "payload": { "cwd": "/r/a" } }),
            json!({ "type": "response_item", "timestamp": "2026-10-29T10:00:01Z", "payload": { "type": "function_call", "name": "exec_command", "call_id": "c1", "arguments": "{\"cmd\":\"git worktree add ../b\"}" } }),
            json!({ "type": "response_item", "timestamp": "2026-10-29T10:00:05Z", "payload": { "type": "function_call_output", "call_id": "c1", "output": "ok" } }),
            json!({ "type": "response_item", "timestamp": "2026-10-29T10:00:09Z", "payload": { "type": "custom_tool_call", "name": "apply_patch", "call_id": "c2", "input": "*** Begin Patch\n*** Update File: ../b/src/x.rs\n@@\n*** End Patch" } }),
        ] {
            t.codex(&parse_json::<CodexLine>(l.to_string().as_bytes()).unwrap());
        }
        assert_eq!((t.cwd.as_str(), t.edit.as_str()), ("/r/a", "/r/b/src"));
        let at = parse_ts("2026-10-29T10:00:03Z");
        assert!(t.added_at(at, at + 1e9) && !t.added_at(at + 60e3, at + 1e9));
    }

    #[test]
    fn mentions_whole_folder() {
        for (text, want) in [("in /a/b.", true), ("in /a/b", true), ("cd /a/b/src", true), ("`/a/b`", true), ("in /a/bc", false), ("/a/b-2", false), ("/a/b.git", false), ("ở /a/b. Rồi", true)] {
            assert_eq!(mentions(text, "/a/b"), want, "{text}");
        }
    }
}
