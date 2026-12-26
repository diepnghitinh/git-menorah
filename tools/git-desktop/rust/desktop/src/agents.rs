//! GitMenorah 2.0: an agent is a record of its own (`workspace/agents.json`), not a canvas node.
//!
//! The record id is the PTY node id in agentd. Only this process writes the file. The state
//! machine follows docs/redesign/05-kien-truc.md §4: turn signals come from agentd (`turn` events
//! fed by Claude Code hooks / Codex notify, with a quiet-terminal fallback) and move `run`
//! through `setup → working → asking | done | error → stopped`.

use crate::core::CoreRef;
use crate::ipc::enc;
use crate::notify::{self, Note};
use crate::util::{now_ms, read_json, s, truncate_chars, uid, write_json};
use crate::workspace::{self, R};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

pub struct Store {
    file: PathBuf,
    list: Mutex<Vec<Value>>,
    /// One creation at a time: the repo lock of the Git server refuses instead of waiting.
    creating: tokio::sync::Mutex<()>,
}

impl Store {
    pub fn load(file: PathBuf) -> Store {
        let list = read_json(&file).and_then(|v| v["agents"].as_array().cloned()).unwrap_or_default();
        Store { file, list: Mutex::new(list.into_iter().filter(|a| a.is_object() && !s(a, "id").is_empty()).collect()), creating: tokio::sync::Mutex::new(()) }
    }

    fn save(&self, list: &[Value]) {
        let _ = write_json(&self.file, &json!({ "version": 1, "agents": list }));
    }

    pub fn all(&self) -> Vec<Value> {
        self.list.lock().unwrap().clone()
    }

    pub fn get(&self, id: &str) -> Option<Value> {
        self.list.lock().unwrap().iter().find(|a| s(a, "id") == id).cloned()
    }

    pub fn insert(&self, rec: Value) {
        let mut l = self.list.lock().unwrap();
        l.push(rec);
        self.save(&l);
    }

    /// Change one record; `f` returns false to leave it untouched. Stamps `updatedAt`.
    pub fn patch(&self, id: &str, f: impl FnOnce(&mut Map<String, Value>) -> bool) -> Option<Value> {
        let mut l = self.list.lock().unwrap();
        let rec = l.iter_mut().find(|a| s(a, "id") == id)?;
        let obj = rec.as_object_mut()?;
        if f(obj) {
            obj.insert("updatedAt".into(), json!(now_ms()));
            let out = rec.clone();
            self.save(&l);
            Some(out)
        } else {
            Some(rec.clone())
        }
    }

    pub fn remove(&self, id: &str) -> bool {
        let mut l = self.list.lock().unwrap();
        let n = l.len();
        l.retain(|a| s(a, "id") != id);
        if l.len() != n {
            self.save(&l);
        }
        l.len() != n
    }
}

fn set(o: &mut Map<String, Value>, k: &str, v: Value) {
    o.insert(k.to_string(), v);
}

/// `{agents:[…]}` — each record plus `live` (a PTY is running for it).
pub fn list(core: &CoreRef) -> Value {
    let live: Vec<String> = core.ws.lock().unwrap().sessions.keys().cloned().collect();
    let agents: Vec<Value> = core
        .agents
        .all()
        .into_iter()
        .map(|mut a| {
            let on = live.iter().any(|x| x == s(&a, "id"));
            a["live"] = json!(on);
            a
        })
        .collect();
    json!({ "agents": agents })
}

/// Tell every window (and the notch) the list changed.
pub fn push(core: &CoreRef) {
    let payload = list(core);
    core.emit_app("ws:agents", &payload);
    core.emit_to(crate::core::NOTCH_LABEL, "ws:agents", &payload);
}

/// Records left in a live state by a previous run have no PTY any more.
pub fn reconcile(core: &CoreRef) {
    let mut changed = false;
    for a in core.agents.all() {
        let id = s(&a, "id").to_string();
        if matches!(s(&a, "run"), "setup" | "working" | "asking") && !core.has_session(&id) && !SETTING_UP.lock().unwrap().contains(&id) {
            core.agents.patch(&id, |o| {
                set(o, "run", json!("stopped"));
                true
            });
            changed = true;
        }
    }
    // A discarded agent can be restored for 7 days (the Git server drops its checkpoints then).
    let old = now_ms().saturating_sub(7 * 24 * 3600 * 1000);
    for a in core.agents.all() {
        if a["discardedAt"].as_u64().is_some_and(|at| at < old) {
            changed |= core.agents.remove(s(&a, "id"));
        }
    }
    if changed {
        push(core);
    }
}

/// Ids between "record created" and "PTY started" — `reconcile` leaves them alone.
static SETTING_UP: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Setup(String);
impl Setup {
    fn begin(id: &str) -> Setup {
        SETTING_UP.lock().unwrap().push(id.to_string());
        Setup(id.to_string())
    }
}
impl Drop for Setup {
    fn drop(&mut self) {
        SETTING_UP.lock().unwrap().retain(|x| x != &self.0);
    }
}

fn first_line(prompt: &str) -> String {
    truncate_chars(prompt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(""), 60)
}

fn project_for(core: &CoreRef, rec: &Value) -> Option<String> {
    let pid = s(rec, "projectId");
    if !pid.is_empty() {
        return Some(pid.to_string());
    }
    let repo = s(rec, "repo");
    workspace::projects(core).iter().find(|p| s(p, "cwd") == repo).map(|p| s(p, "id").to_string())
}

/// Start (or attach to) the PTY of an agent. A missing cwd is an error — an agent must never
/// quietly run in another folder.
pub async fn start_pty(core: &CoreRef, rec: &Value, viewer: Option<&str>, prompt: &str, cols: i64, rows: i64) -> R {
    let id = s(rec, "id").to_string();
    let cli = if s(rec, "cli") == "codex" { "codex" } else { "claude" };
    let cwd = s(rec, "cwd");
    if !core.has_session(&id) && !Path::new(cwd).is_dir() {
        return Err(format!("Folder not found: {cwd}"));
    }
    let settings = if cli == "claude" { crate::ipc::claude_settings(core, project_for(core, rec)) } else { String::new() };
    let r = core
        .agentd_call(
            "pty-start",
            json!({
                "nodeId": id, "agent": cli, "cwd": cwd, "sessionId": s(rec, "sessionId"),
                "cols": cols, "rows": rows, "settings": settings, "autoAccept": false,
                "model": s(rec, "model"), "permissionMode": s(rec, "permissionMode"), "name": s(rec, "title"),
                "hooks": true, "status": true, "strictCwd": true, "prompt": prompt,
            }),
        )
        .await?;
    let sid = s(&r, "sessionId").to_string();
    core.register_session(&id, &sid, viewer);
    if cols > 0 && rows > 0 {
        core.tap_remote(&id, menorah_remote::TermEvent::Resize { cols: cols as u32, rows: rows as u32 });
    }
    if !sid.is_empty() && sid != s(rec, "sessionId") {
        core.agents.patch(&id, |o| {
            set(o, "sessionId", json!(sid));
            true
        });
    }
    Ok(json!({ "buffer": r["buffer"], "sessionId": r["sessionId"], "attached": r["attached"] }))
}

/// `agent-create`. Steps 1–5 of docs/redesign/03 §4 are one Git server operation (`agent-wt`);
/// if it fails nothing was created and the error goes back to the composer.
pub async fn create(core: &CoreRef, opts: &Value, viewer: &str) -> R {
    let repo = crate::util::resolve(s(opts, "repo"));
    if s(opts, "repo").is_empty() || !Path::new(&repo).is_dir() {
        return Err("Choose a repository for the agent".into());
    }
    let cli = if s(opts, "cli") == "codex" { "codex" } else { "claude" };
    let kind = if s(opts, "kind") == "hotfix" { "hotfix" } else { "feat" };
    let prompt = s(opts, "prompt").trim().to_string();
    let title = {
        let t = truncate_chars(s(opts, "title").trim(), 60);
        if !t.is_empty() {
            t
        } else if !prompt.is_empty() {
            first_line(&prompt)
        } else {
            "New agent".to_string()
        }
    };
    let want_wt = opts["worktree"].as_bool().unwrap_or(true);
    let id = uid("agent");
    let now = now_ms();
    let own_cwd = {
        let c = s(opts, "cwd");
        if !want_wt && !c.is_empty() { crate::util::resolve(c) } else { repo.clone() }
    };
    let rec = json!({
        "id": id, "title": title, "cli": cli, "sessionId": "",
        "model": s(opts, "model"), "permissionMode": s(opts, "permissionMode"),
        "projectId": s(opts, "projectId"), "repoId": s(opts, "repoId"),
        // Why this repository, when the user left the choice to Claude; '' when they chose it.
        "repoWhy": truncate_chars(s(opts, "repoWhy").trim(), 400),
        "repo": repo, "worktree": Value::Null, "cwd": own_cwd, "branch": "",
        "base": { "branch": s(opts, "base"), "sha": "" },
        "prompt": prompt, "run": "setup", "review": "clean", "round": 1, "turns": 0, "lastMessage": "", "setup": [],
        "createdAt": now, "updatedAt": now, "archivedAt": Value::Null, "discardedAt": Value::Null,
    });
    let _mark = Setup::begin(&id);
    core.agents.insert(rec);
    push(core);

    if want_wt {
        let made = {
            let _one = core.agents.creating.lock().await;
            core.git_api(
                "POST",
                "/api/git/run",
                Some(json!({
                    "op": "agent-wt", "repo": repo, "path": repo, "base": s(opts, "base"), "kind": kind, "slug": s(opts, "slug"),
                    "prompt": prompt, "agentId": id,
                })),
            )
            .await
        };
        match made {
            Ok(r) => {
                core.agents.patch(&id, |o| {
                    set(o, "worktree", r["wt"].clone());
                    set(o, "cwd", r["cwd"].clone());
                    set(o, "branch", r["branch"].clone());
                    if r["base"].is_object() {
                        set(o, "base", r["base"].clone());
                    }
                    set(o, "setup", if r["setup"].is_array() { r["setup"].clone() } else { json!([]) });
                    true
                });
            }
            Err(e) => {
                core.agents.remove(&id);
                push(core);
                return Err(e);
            }
        }
    }

    let rec = core.agents.get(&id).ok_or("The agent was removed")?;
    let cols = opts["cols"].as_i64().filter(|n| *n > 0).unwrap_or(120);
    let rows = opts["rows"].as_i64().filter(|n| *n > 0).unwrap_or(36);
    let started = start_pty(core, &rec, Some(viewer), &prompt, cols, rows).await;
    let out = core.agents.patch(&id, |o| {
        match &started {
            Ok(_) => {
                set(o, "run", json!(if prompt.is_empty() { "done" } else { "working" }));
                o.remove("error");
            }
            Err(e) => {
                set(o, "run", json!("error"));
                set(o, "error", json!(e));
            }
        }
        true
    });
    push(core);
    out.ok_or_else(|| "The agent was removed".to_string())
}

const PATCHABLE: &[&str] = &["title", "model", "permissionMode", "projectId", "pinned", "lastSeenAt"];
/// The review axis (docs/redesign/02 §3).
const REVIEW: &[&str] = &["clean", "unreviewed", "sent-back", "approved", "merged"];

/// `agent-update`: display / launch fields, plus the review verdict the Review page reports.
/// Branch, folder and run state are not the page's to set.
pub fn update(core: &CoreRef, id: &str, patch: &Value) -> R {
    let out = core.agents.patch(id, |o| {
        let mut hit = false;
        if let Some(v) = patch.get("review").and_then(Value::as_str).filter(|v| REVIEW.contains(v)) {
            if o.get("review").and_then(Value::as_str) != Some(v) {
                o.insert("review".into(), json!(v));
                hit = true;
            }
        }
        for k in PATCHABLE {
            if let Some(v) = patch.get(*k) {
                let v = if *k == "title" { json!(truncate_chars(v.as_str().unwrap_or("").trim(), 120)) } else { v.clone() };
                if *k == "title" && v.as_str() == Some("") {
                    continue;
                }
                o.insert(k.to_string(), v);
                hit = true;
            }
        }
        hit
    });
    push(core);
    out.ok_or_else(|| "Agent not found".to_string())
}

/// `agent-start`: resume a stopped agent (same session id, same folder).
pub async fn start(core: &CoreRef, id: &str, viewer: &str, cols: i64, rows: i64) -> R {
    let rec = core.agents.get(id).ok_or("Agent not found")?;
    if !rec["archivedAt"].is_null() {
        return Err("This agent is archived — restore it first".into());
    }
    let was_live = core.has_session(id);
    match start_pty(core, &rec, Some(viewer), "", cols, rows).await {
        Ok(r) => {
            if !was_live {
                core.agents.patch(id, |o| {
                    if matches!(s(&Value::Object(o.clone()), "run"), "stopped" | "error" | "setup") {
                        set(o, "run", json!("done"));
                    }
                    o.remove("error");
                    true
                });
                push(core);
            }
            Ok(r)
        }
        Err(e) => {
            core.agents.patch(id, |o| {
                set(o, "run", json!("error"));
                set(o, "error", json!(e));
                true
            });
            push(core);
            Err(e)
        }
    }
}

pub fn stop(core: &CoreRef, id: &str) -> R {
    core.agents.get(id).ok_or("Agent not found")?;
    workspace::kill_nodes(core, vec![id.to_string()]);
    Ok(json!(true))
}

/// A TUI that just opened drops keystrokes: wait until it has been quiet (agentd reports
/// `idle`) and at least 2.5 s have passed. Same rule as the canvas' `settle`.
async fn settle(core: &CoreRef, id: &str) -> Result<(), String> {
    let t0 = now_ms();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    while now_ms() - t0 < 20_000 {
        let st = workspace::status_of(core, vec![id.to_string()]).await;
        match s(&st, id) {
            "stopped" => return Err("The session stopped".into()),
            "idle" if now_ms() - t0 > 2500 => return Ok(()),
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    Ok(())
}

/// `agent-send`: type a prompt into the agent — resuming it first if it is stopped. The text is
/// pasted (bracketed paste) and then Enter is sent, so it never passes through a command line.
pub async fn send(core: &CoreRef, id: &str, text: &str, viewer: &str) -> R {
    let rec = core.agents.get(id).ok_or("Agent not found")?;
    if !rec["archivedAt"].is_null() {
        return Err("This agent is archived — restore it first".into());
    }
    let text = text.replace("\x1b[201~", "");
    if text.trim().is_empty() {
        return Err("Nothing to send".into());
    }
    if !core.has_session(id) {
        start(core, id, viewer, 120, 36).await?;
        settle(core, id).await?;
    }
    core.agentd_call("pty-write", json!({ "nodeId": id, "data": format!("\x1b[200~{text}\x1b[201~") })).await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    core.agentd_call("pty-write", json!({ "nodeId": id, "data": "\r" })).await?;
    core.agents.patch(id, |o| {
        set(o, "run", json!("working"));
        // A message after a finished turn opens the next round; unreviewed work goes "sent back".
        if o.get("turns").and_then(Value::as_i64).unwrap_or(0) > 0 {
            let round = o.get("round").and_then(Value::as_i64).unwrap_or(1).max(1) + 1;
            set(o, "round", json!(round));
        }
        if matches!(o.get("review").and_then(Value::as_str), Some("unreviewed") | Some("approved")) {
            set(o, "review", json!("sent-back"));
        }
        true
    });
    push(core);
    Ok(json!(true))
}

/// How the Git server is told which repository an agent belongs to: by path. Its ids come from
/// folder names (`api`, `api-2`…) and move when the list changes, so with several projects that
/// hold a repository of the same name a stored id can end up naming another project's one.
fn repo_ref(rec: &Value) -> &str {
    if s(rec, "repo").is_empty() { s(rec, "repoId") } else { s(rec, "repo") }
}

/// Body of a Git-server `run` call on the agent's own worktree.
fn git_body(rec: &Value, op: &str) -> Value {
    json!({ "op": op, "repo": repo_ref(rec), "wt": s(rec, "worktree") })
}

fn wt_dir(rec: &Value) -> Option<std::path::PathBuf> {
    let (repo, wt) = (s(rec, "repo"), s(rec, "worktree"));
    (!repo.is_empty() && !wt.is_empty()).then(|| Path::new(repo).join(wt))
}

/// A real `run` reply that is a plan again (the plan changed since the dry run) is handed back
/// for another confirmation; a failed step becomes the error.
fn ran(r: Value) -> Result<Result<Value, Value>, String> {
    if r.get("ok").is_none() {
        return Ok(Err(r));
    }
    if r["ok"].as_bool() == Some(true) {
        return Ok(Ok(r));
    }
    let out = r["steps"]
        .as_array()
        .and_then(|a| a.iter().rev().find(|x| x["code"].as_i64().unwrap_or(0) != 0))
        .map(|x| s(x, "out").trim().to_string())
        .filter(|o| !o.is_empty())
        .unwrap_or_else(|| "The git command failed".to_string());
    Err(out)
}

/// What Clean has to remove on the Git side: the agent's worktree if it is still there, else what
/// the Git server keeps of it (checkpoints and review record of a discarded agent, by key).
/// `None` = only the record is left. The folder name of an archived agent is free again, so a
/// worktree or review record found under it counts only when it carries this agent's id.
async fn clean_body(core: &CoreRef, rec: &Value) -> Option<Value> {
    let there = wt_dir(rec)?.exists();
    let wt = s(rec, "worktree");
    let mut body = if there {
        git_body(rec, "archive-agent")
    } else {
        json!({ "op": "archive-agent", "repo": repo_ref(rec), "key": wt.strip_prefix(".worktrees/")? })
    };
    body["clean"] = json!(true);
    if there && rec["archivedAt"].is_null() {
        return Some(body);
    }
    let at = if there { format!("wt={}", enc(wt)) } else { format!("key={}", enc(s(&body, "key"))) };
    let r = core.git_api("GET", &format!("/api/git/review?repo={}&{at}", enc(repo_ref(rec))), None).await.ok()?;
    owns(rec, &r).then_some(body)
}

/// Is this `/api/git/review` answer a stored record of this agent?
fn owns(rec: &Value, review: &Value) -> bool {
    review["exists"].as_bool() == Some(true) && !s(rec, "id").is_empty() && s(&review["review"], "agentId") == s(rec, "id")
}

/// `agent-clean`: the agent is gone for good — worktree, checkpoints and its record. Needs the
/// confirmed dry run (`agent-plan` with `clean`) as `opts.expect` when there is a Git side. The
/// record goes only after Git succeeded. Returns `{plan}` when the server asks to confirm again.
pub async fn clean(core: &CoreRef, id: &str, opts: &Value) -> R {
    let rec = core.agents.get(id).ok_or("Agent not found")?;
    if let Some(mut body) = clean_body(core, &rec).await {
        let expect = opts["expect"].as_str().ok_or("The agent changed in the meantime — try again")?;
        workspace::kill_nodes(core, vec![id.to_string()]);
        wait_exit(core, id).await;
        body["expect"] = json!(expect);
        body["ack"] = json!(opts["ack"].as_bool().unwrap_or(false));
        if let Err(plan) = ran(core.git_api("POST", "/api/git/run", Some(body)).await?)? {
            return Ok(json!({ "plan": plan }));
        }
    }
    remove(core, id)
}

/// A worktree cannot go while the CLI still runs inside it: give a killed session up to 3 s.
async fn wait_exit(core: &CoreRef, id: &str) {
    for _ in 0..30 {
        if !core.has_session(id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `agent-plan`: the dry run behind Archive (`archive-agent`), Discard (`archive-agent` with
/// `discard`), Clean (with `clean`, see `clean_body`) or, with `opts.restore`, behind restoring a discarded agent (`restore-agent`).
/// `null` when there is no Git side: the agent has no worktree of its own, or the folder is
/// already gone / still there.
pub async fn plan(core: &CoreRef, id: &str, opts: &Value) -> R {
    let rec = core.agents.get(id).ok_or("Agent not found")?;
    if opts["clean"].as_bool().unwrap_or(false) {
        let Some(mut body) = clean_body(core, &rec).await else { return Ok(Value::Null) };
        body["dryRun"] = json!(true);
        return core.git_api("POST", "/api/git/run", Some(body)).await;
    }
    let Some(dir) = wt_dir(&rec) else { return Ok(Value::Null) };
    let restore = opts["restore"].as_bool().unwrap_or(false);
    if restore == dir.exists() || (restore && rec["discardedAt"].is_null()) {
        return Ok(Value::Null);
    }
    let mut body = git_body(&rec, if restore { "restore-agent" } else { "archive-agent" });
    if !restore && opts["discard"].as_bool().unwrap_or(false) {
        body["discard"] = json!(true);
    }
    body["dryRun"] = json!(true);
    core.git_api("POST", "/api/git/run", Some(body)).await
}

/// `agent-archive`: the agent leaves the active groups; its session is stopped. `opts.discard`
/// marks it discarded (restorable for 7 days). With `opts.expect` — the dry run from `agent-plan`
/// the user has just confirmed — the Git server first removes the worktree and branch (Discard
/// saves a checkpoint before that); without it only the record changes (no worktree of its own,
/// or the Review page did the Git side itself). Returns `{plan}` instead when the server asks to
/// confirm again.
pub async fn archive(core: &CoreRef, id: &str, opts: &Value) -> R {
    let discard = opts["discard"].as_bool().unwrap_or(false);
    let rec = core.agents.get(id).ok_or("Agent not found")?;
    workspace::kill_nodes(core, vec![id.to_string()]);
    if let Some(expect) = opts["expect"].as_str() {
        wait_exit(core, id).await;
        let mut body = git_body(&rec, "archive-agent");
        if discard {
            body["discard"] = json!(true);
        }
        body["expect"] = json!(expect);
        if let Some(ack) = opts["ack"].as_bool() {
            body["ack"] = json!(ack);
        }
        if let Err(plan) = ran(core.git_api("POST", "/api/git/run", Some(body)).await?)? {
            return Ok(json!({ "plan": plan }));
        }
    }
    let out = core.agents.patch(id, |o| {
        let now = json!(now_ms());
        set(o, "archivedAt", now.clone());
        set(o, "discardedAt", if discard { now } else { Value::Null });
        if s(&Value::Object(o.clone()), "run") != "error" {
            set(o, "run", json!("stopped"));
        }
        true
    });
    push(core);
    out.ok_or_else(|| "Agent not found".to_string())
}

/// `agent-restore`: back to the active groups. With `patch.expect` (the confirmed dry run from
/// `agent-plan`) the Git server first puts the discarded worktree and branch back; `patch` may
/// otherwise carry the folder the Review page restored it to (`worktree`, `cwd`, `branch`).
pub async fn restore(core: &CoreRef, id: &str, patch: &Value) -> R {
    let rec = core.agents.get(id).ok_or("Agent not found")?;
    let mut patch = patch.clone();
    if let Some(expect) = patch["expect"].as_str() {
        let mut body = git_body(&rec, "restore-agent");
        body["expect"] = json!(expect);
        let r = match ran(core.git_api("POST", "/api/git/run", Some(body)).await?)? {
            Ok(r) => r,
            Err(plan) => return Ok(json!({ "plan": plan })),
        };
        let wt = if s(&r, "newWt").is_empty() { s(&rec, "worktree").to_string() } else { s(&r, "newWt").to_string() };
        patch = json!({ "worktree": wt, "cwd": Path::new(s(&rec, "repo")).join(&wt).to_string_lossy() });
        if !s(&r, "branchName").is_empty() {
            patch["branch"] = r["branchName"].clone();
        }
    }
    let out = core.agents.patch(id, |o| {
        set(o, "archivedAt", Value::Null);
        set(o, "discardedAt", Value::Null);
        for k in ["worktree", "cwd", "branch"] {
            if let Some(v) = patch.get(k).filter(|v| v.is_string() || v.is_null()) {
                if k == "cwd" && !v.as_str().map(|p| Path::new(p).is_absolute()).unwrap_or(false) {
                    continue;
                }
                o.insert(k.to_string(), v.clone());
            }
        }
        true
    });
    push(core);
    out.ok_or_else(|| "Agent not found".to_string())
}

pub fn remove(core: &CoreRef, id: &str) -> R {
    workspace::kill_nodes(core, vec![id.to_string()]);
    let hit = core.agents.remove(id);
    push(core);
    Ok(json!(hit))
}

fn alert(core: &CoreRef, rec: &Value, title: &str, body: &str) {
    // The rail badge already shows it while the app is in front.
    if core.app_focused() {
        return;
    }
    notify::show(
        core,
        Note {
            title: title.to_string(),
            subtitle: s(rec, "title").to_string(),
            body: body.to_string(),
            click: Some(json!({ "type": "focus-agent", "id": s(rec, "id"), "projectId": s(rec, "projectId") })),
        },
    );
}

/// A `turn` event from agentd: `{nodeId, event: prompt|asking|done|error|end|resumed, at,
/// lastMessage?, fallback?}`.
pub fn on_turn(core: &CoreRef, ev: &Value) {
    let id = s(ev, "nodeId").to_string();
    let Some(before) = core.agents.get(&id) else { return };
    if !before["archivedAt"].is_null() {
        return;
    }
    let event = s(ev, "event").to_string();
    let fallback = ev["fallback"].as_bool().unwrap_or(false);
    let last = truncate_chars(s(ev, "lastMessage"), 4000);
    let was = s(&before, "run").to_string();
    let after = core.agents.patch(&id, |o| match event.as_str() {
        "prompt" => {
            set(o, "run", json!("working"));
            o.remove("error");
            true
        }
        "resumed" if was == "asking" => {
            set(o, "run", json!("working"));
            true
        }
        "asking" => {
            set(o, "run", json!("asking"));
            true
        }
        "done" => {
            set(o, "run", json!("done"));
            let turns = o.get("turns").and_then(Value::as_i64).unwrap_or(0) + 1;
            set(o, "turns", json!(turns));
            if !last.is_empty() {
                set(o, "lastMessage", json!(last));
            }
            true
        }
        "error" => {
            set(o, "run", json!("error"));
            if !last.is_empty() {
                set(o, "error", json!(last));
            }
            true
        }
        "end" => {
            set(o, "run", json!("stopped"));
            true
        }
        _ => false,
    });
    let Some(rec) = after else { return };
    push(core);
    match event.as_str() {
        "asking" if was != "asking" && !fallback => alert(core, &rec, "Needs input", "The agent is waiting for your answer."),
        "error" if !fallback => alert(core, &rec, "Failed", if last.is_empty() { "The agent stopped with an error." } else { &last }),
        "done" => {
            let core = core.clone();
            tauri::async_runtime::spawn(async move {
                let changed = checkpoint(&core, &rec, "turn").await;
                if changed {
                    core.agents.patch(s(&rec, "id"), |o| {
                        if o.get("review").and_then(Value::as_str) == Some("merged") {
                            return false;
                        }
                        set(o, "review", json!("unreviewed"));
                        true
                    });
                }
                push(&core);
                if changed && !fallback {
                    alert(&core, &rec, "Needs review", "The agent finished a turn and changed files.");
                }
            });
        }
        _ => {}
    }
}

/// Snapshot the agent's folder as a hidden commit (`refs/menorah/<agentId>/<n>`). Returns
/// whether the turn changed anything. Checkpoints are local only — never pushed.
async fn checkpoint(core: &CoreRef, rec: &Value, kind: &str) -> bool {
    let body = json!({
        "repo": repo_ref(rec), "path": s(rec, "repo"), "wt": rec["worktree"], "agentId": s(rec, "id"), "kind": kind,
        "summary": truncate_chars(s(rec, "lastMessage"), 200),
    });
    match core.git_api("POST", "/api/git/checkpoint", Some(body)).await {
        Ok(r) => r["changed"].as_bool().unwrap_or(false),
        Err(_) => false,
    }
}

/// The PTY of an agent exited.
pub fn on_exit(core: &CoreRef, node_id: &str) {
    if core.agents.get(node_id).is_none() {
        return;
    }
    core.agents.patch(node_id, |o| {
        if s(&Value::Object(o.clone()), "run") == "error" {
            return false;
        }
        set(o, "run", json!("stopped"));
        true
    });
    push(core);
}

/// agentd learned the CLI's session id (Codex names it after start).
pub fn on_session(core: &CoreRef, node_id: &str, session_id: &str) {
    if session_id.is_empty() || core.agents.get(node_id).is_none() {
        return;
    }
    core.agents.patch(node_id, |o| {
        set(o, "sessionId", json!(session_id));
        true
    });
    push(core);
}

/// Slow safety net beside the events (docs/redesign/05 §4): every 30 s, records that claim to
/// be live without a PTY become `stopped`.
pub fn watch(core: &CoreRef) {
    let core = core.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            reconcile(&core);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_round_trips_and_patches() {
        let dir = std::env::temp_dir().join(format!("menorah-agents-{}", crate::util::rand64()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("agents.json");
        let st = Store::load(file.clone());
        assert!(st.all().is_empty());
        st.insert(json!({ "id": "agent-1", "title": "a", "run": "setup" }));
        st.patch("agent-1", |o| {
            set(o, "run", json!("working"));
            true
        });
        let again = Store::load(file);
        assert_eq!(s(&again.get("agent-1").unwrap(), "run"), "working");
        assert!(again.get("agent-1").unwrap()["updatedAt"].is_number());
        assert!(again.remove("agent-1"));
        assert!(!again.remove("agent-1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_agent_names_its_repository_by_path() {
        let rec = json!({ "repo": "/w/shop/api", "repoId": "api-2", "worktree": ".worktrees/x" });
        assert_eq!(git_body(&rec, "archive-agent"), json!({ "op": "archive-agent", "repo": "/w/shop/api", "wt": ".worktrees/x" }));
        assert_eq!(repo_ref(&json!({ "repo": "", "repoId": "api" })), "api");
    }

    #[test]
    fn clean_touches_only_what_carries_the_agents_id() {
        let rec = json!({ "id": "agent-1" });
        assert!(owns(&rec, &json!({ "exists": true, "review": { "agentId": "agent-1" } })));
        assert!(!owns(&rec, &json!({ "exists": true, "review": { "agentId": "agent-2" } })));
        assert!(!owns(&rec, &json!({ "exists": false, "review": Value::Null })));
        assert!(!owns(&json!({}), &json!({ "exists": true, "review": {} })));
    }

    #[test]
    fn title_is_the_first_line_of_the_prompt() {
        assert_eq!(first_line("\n  Fix the login redirect  \nmore"), "Fix the login redirect");
        assert_eq!(first_line(&"x".repeat(100)).chars().count(), 60);
    }
}
