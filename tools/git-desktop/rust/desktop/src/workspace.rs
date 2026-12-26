//! Projects, canvases and the lists built from them (port of `workspace/backend.cjs`).
//!
//! Everything is stored under `<userData>/workspace/` — nothing is ever written into a repo. The
//! JSON files keep the exact shape the Electron build wrote, so both read each other's data.

use crate::core::{Core, CoreRef};
use crate::util::{basename, read_json, resolve, s, truncate_chars, uid, write_json};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

pub type R<T = Value> = Result<T, String>;

fn projects_file(core: &Core) -> PathBuf {
    core.paths.workspace.join("projects.json")
}

pub fn canvas_file(core: &Core, id: &str) -> PathBuf {
    let safe: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' { c } else { '_' }).collect();
    core.paths.canvas.join(format!("{safe}.json"))
}

/// `{ projects: [...], lastId }`, with every project given `canvases` + a valid `canvasId`.
/// A project from before multi-canvas keeps its single file `canvas/<projectId>.json` as "Canvas 1".
pub fn load_projects(core: &Core) -> Value {
    let mut st = match read_json(&projects_file(core)) {
        Some(v) if v.is_object() => v,
        _ => json!({ "projects": [], "lastId": null }),
    };
    if !st["projects"].is_array() {
        st["projects"] = json!([]);
    }
    for p in st["projects"].as_array_mut().unwrap() {
        if !p.is_object() {
            continue;
        }
        if !p["canvases"].as_array().is_some_and(|a| !a.is_empty()) {
            p["canvases"] = json!([{ "id": p["id"].clone(), "name": p["name"].clone() }]);
        }
        let cur = p["canvasId"].clone();
        if !p["canvases"].as_array().unwrap().iter().any(|c| c["id"] == cur) {
            p["canvasId"] = p["canvases"][0]["id"].clone();
        }
    }
    st
}

fn save_projects(core: &Core, st: &Value) -> R<()> {
    write_json(&projects_file(core), st).map_err(|e| e.to_string())
}

pub fn projects(core: &Core) -> Vec<Value> {
    load_projects(core)["projects"].as_array().cloned().unwrap_or_default()
}

fn find_project<'a>(st: &'a mut Value, id: &str) -> Option<&'a mut Value> {
    st["projects"].as_array_mut()?.iter_mut().find(|p| s(p, "id") == id)
}

/// Load, change one project, save. `f` returns `Ok(Some(v))` to answer with `v` instead of the project.
fn update_project(core: &Core, id: &str, f: impl FnOnce(&mut Value) -> R<Option<Value>>) -> R {
    let mut st = load_projects(core);
    let p = find_project(&mut st, id).ok_or("Project not found")?;
    let r = f(p)?;
    let out = r.unwrap_or_else(|| p.clone());
    save_projects(core, &st)?;
    Ok(out)
}

pub fn add_project(core: &Core, dir: &str) -> R {
    let mut st = load_projects(core);
    let cwd = resolve(dir);
    let existing = st["projects"].as_array().unwrap().iter().find(|p| s(p, "cwd") == cwd).cloned();
    let p = match existing {
        Some(p) => p,
        None => {
            let id = uid("p");
            let name = basename(&cwd);
            let p = json!({
                "id": id, "name": name, "cwd": cwd, "createdAt": crate::util::now_ms(),
                "canvases": [{ "id": id, "name": name }], "canvasId": id,
            });
            st["projects"].as_array_mut().unwrap().push(p.clone());
            p
        }
    };
    st["lastId"] = p["id"].clone();
    save_projects(core, &st)?;
    Ok(p)
}

pub fn empty_canvas() -> Value {
    json!({ "version": 1, "viewport": { "x": 80, "y": 80, "zoom": 1 }, "nodes": [], "links": [] })
}

pub fn get_canvas(core: &Core, canvas_id: &str) -> Value {
    let mut ws = core.ws.lock().unwrap();
    if let Some(c) = ws.canvases.get(canvas_id) {
        return c.clone();
    }
    let doc = match read_json(&canvas_file(core, canvas_id)) {
        Some(v) if v.is_object() => v,
        _ => empty_canvas(),
    };
    ws.canvases.insert(canvas_id.to_string(), doc.clone());
    doc
}

fn nodes_of(doc: &Value) -> &[Value] {
    doc["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[])
}

pub struct NodeRef {
    pub project: Value,
    pub canvas: Value,
    pub node: Value,
}

pub fn all_nodes(core: &Core) -> Vec<NodeRef> {
    let mut out = Vec::new();
    for p in projects(core) {
        for c in p["canvases"].as_array().cloned().unwrap_or_default() {
            for n in nodes_of(&get_canvas(core, s(&c, "id"))) {
                out.push(NodeRef { project: p.clone(), canvas: c.clone(), node: n.clone() });
            }
        }
    }
    // GitMenorah 2.0 agents are not canvas nodes; list them beside the canvas terminals so the
    // notch, the monitor, cache alerts and Remote access see them too.
    let projects = projects(core);
    for a in core.agents.all() {
        if !a["archivedAt"].is_null() || out.iter().any(|x| s(&x.node, "id") == s(&a, "id")) {
            continue;
        }
        let repo = s(&a, "repo");
        let project = projects
            .iter()
            .find(|p| s(p, "id") == s(&a, "projectId") && !s(&a, "projectId").is_empty())
            .or_else(|| projects.iter().find(|p| s(p, "cwd") == repo))
            .cloned()
            .unwrap_or_else(|| json!({ "id": "", "name": crate::util::basename(repo), "cwd": repo }));
        out.push(NodeRef {
            project,
            canvas: json!({ "id": "", "name": "Agents" }),
            node: json!({
                "id": s(&a, "id"), "kind": "terminal", "agent": s(&a, "cli"), "title": s(&a, "title"),
                "cwd": s(&a, "cwd"), "sessionId": s(&a, "sessionId"), "agentRecord": true,
            }),
        });
    }
    out
}

/// The project a session belongs to: the one the calling window has open (a new node may not be
/// saved yet), else the saved canvas that holds the node.
pub fn project_of(core: &Core, node_id: &str, label: &str) -> Option<String> {
    if let Some(pid) = core.ws.lock().unwrap().owners.iter().find(|(_, l)| l.as_str() == label).map(|(p, _)| p.clone()) {
        return Some(pid);
    }
    all_nodes(core).into_iter().find(|x| s(&x.node, "id") == node_id).map(|x| s(&x.project, "id").to_string())
}

pub async fn status_of(core: &CoreRef, ids: Vec<String>) -> Value {
    if ids.is_empty() {
        return json!({});
    }
    match core.agentd_call("status", json!(ids)).await {
        Ok(v) => v,
        Err(_) => Value::Object(ids.into_iter().map(|id| (id, json!("stopped"))).collect()),
    }
}

pub fn kill_nodes(core: &CoreRef, ids: Vec<String>) {
    if !ids.is_empty() {
        core.agentd_send("pty-kill", json!({ "nodeIds": ids }));
    }
}

fn node_ids(doc: &Value) -> Vec<String> {
    nodes_of(doc).iter().map(|n| s(n, "id").to_string()).collect()
}

// ─── Project / canvas handlers ─────────────────────────────────────────────

pub fn project_remove(core: &CoreRef, id: &str) -> R {
    let mut st = load_projects(core);
    if let Some(p) = st["projects"].as_array().unwrap().iter().find(|p| s(p, "id") == id).cloned() {
        for c in p["canvases"].as_array().cloned().unwrap_or_default() {
            let cid = s(&c, "id").to_string();
            kill_nodes(core, node_ids(&get_canvas(core, &cid)));
            core.agentd_send("canvas-drop", json!(cid));
        }
    }
    st["projects"].as_array_mut().unwrap().retain(|p| s(p, "id") != id);
    if s(&st, "lastId") == id {
        st["lastId"] = st["projects"].get(0).map(|p| p["id"].clone()).unwrap_or(Value::Null);
    }
    save_projects(core, &st)?;
    Ok(st)
}

/// One project is open in one window only: two windows saving the same canvas overwrite each other.
pub fn project_open(core: &CoreRef, id: &str, label: &str) -> R {
    use tauri::Manager;
    let other = core.owner_of(id);
    if let Some(o) = other.filter(|o| o != label) {
        if let Some(w) = core.app.get_webview_window(&o) {
            let _ = w.set_focus();
            return Ok(json!({ "elsewhere": true }));
        }
    }
    {
        let mut ws = core.ws.lock().unwrap();
        ws.owners.retain(|_, l| l != label);
        ws.owners.insert(id.to_string(), label.to_string());
    }
    let mut st = load_projects(core);
    st["lastId"] = json!(id);
    save_projects(core, &st)?;
    let p = find_project(&mut st, id).ok_or("Project not found")?.clone();
    let canvas = get_canvas(core, s(&p, "canvasId"));
    Ok(json!({ "project": p, "canvas": canvas }))
}

fn own(core: &Core, project_id: &str, label: &str) -> R<()> {
    if core.owner_of(project_id).as_deref() != Some(label) {
        return Err("The project is open in another window".into());
    }
    Ok(())
}

pub fn canvas_open(core: &CoreRef, project_id: &str, canvas_id: &str, label: &str) -> R {
    own(core, project_id, label)?;
    let p = update_project(core, project_id, |x| {
        if x["canvases"].as_array().unwrap().iter().any(|c| s(c, "id") == canvas_id) {
            x["canvasId"] = json!(canvas_id);
        }
        Ok(None)
    })?;
    let canvas = get_canvas(core, s(&p, "canvasId"));
    Ok(json!({ "project": p, "canvas": canvas }))
}

/// A new canvas can have its own folder (a repo of the Git tab, or a picked folder): agents on it
/// run there. `cwd` is already resolved by the caller (folder dialog included).
pub fn canvas_add(core: &CoreRef, project_id: &str, name: &str, cwd: Option<String>, label: &str) -> R {
    own(core, project_id, label)?;
    let mut cwd = cwd.map(|c| resolve(&c));
    if let Some(c) = &cwd {
        if !std::path::Path::new(c).is_dir() {
            return Err(format!("Folder not found: {c}"));
        }
    }
    update_project(core, project_id, |x| {
        if cwd.as_deref() == Some(s(x, "cwd")) {
            cwd = None;
        }
        let n = x["canvases"].as_array().unwrap().len();
        let mut name = truncate_chars(name.trim(), 60);
        if name.is_empty() {
            name = cwd.as_deref().map(basename).unwrap_or_else(|| format!("Canvas {}", n + 1));
        }
        let id = uid("c");
        let mut c = Map::new();
        c.insert("id".into(), json!(id));
        c.insert("name".into(), json!(name));
        if let Some(cwd) = &cwd {
            c.insert("cwd".into(), json!(cwd));
        }
        x["canvases"].as_array_mut().unwrap().push(Value::Object(c));
        x["canvasId"] = json!(id);
        Ok(None)
    })
}

pub fn canvas_rename(core: &CoreRef, project_id: &str, canvas_id: &str, name: &str, label: &str) -> R {
    own(core, project_id, label)?;
    let name = truncate_chars(name.trim(), 60);
    update_project(core, project_id, |x| {
        if let Some(c) = x["canvases"].as_array_mut().unwrap().iter_mut().find(|c| s(c, "id") == canvas_id) {
            if !name.is_empty() {
                c["name"] = json!(name);
            }
        }
        Ok(None)
    })
}

/// Removing a canvas stops the sessions of its nodes and deletes its file. The last one stays.
pub fn canvas_remove(core: &CoreRef, project_id: &str, canvas_id: &str, label: &str) -> R {
    own(core, project_id, label)?;
    update_project(core, project_id, |x| {
        if x["canvases"].as_array().unwrap().len() < 2 {
            return Err("A project needs at least one canvas".into());
        }
        kill_nodes(core, node_ids(&get_canvas(core, canvas_id)));
        core.agentd_send("canvas-drop", json!(canvas_id));
        x["canvases"].as_array_mut().unwrap().retain(|c| s(c, "id") != canvas_id);
        if s(x, "canvasId") == canvas_id {
            x["canvasId"] = x["canvases"][0]["id"].clone();
        }
        core.ws.lock().unwrap().canvases.remove(canvas_id);
        let _ = std::fs::remove_file(canvas_file(core, canvas_id));
        Ok(None)
    })
}

pub fn canvas_save(core: &CoreRef, project_id: &str, canvas_id: &str, doc: Value, label: &str) -> bool {
    if core.owner_of(project_id).as_deref() != Some(label) || !doc["nodes"].is_array() {
        return false;
    }
    let known = projects(core)
        .iter()
        .find(|p| s(p, "id") == project_id)
        .is_some_and(|p| p["canvases"].as_array().is_some_and(|a| a.iter().any(|c| s(c, "id") == canvas_id)));
    if !known {
        return false;
    }
    core.ws.lock().unwrap().canvases.insert(canvas_id.to_string(), doc.clone());
    if let Err(e) = write_json(&canvas_file(core, canvas_id), &doc) {
        eprintln!("canvas-save: {e}");
        return false;
    }
    push_canvas(core, canvas_id);
    true
}

/// The wiring diagram for the `menorah-context` gateway in agentd: which node links to which.
pub fn push_canvas(core: &CoreRef, canvas_id: &str) {
    let doc = get_canvas(core, canvas_id);
    let nodes: Vec<Value> = nodes_of(&doc)
        .iter()
        .map(|n| {
            json!({
                "id": s(n, "id"), "kind": s(n, "kind"), "agent": s(n, "agent"), "title": s(n, "title"),
                "text": s(n, "text"), "path": s(n, "path"), "cwd": s(n, "cwd"), "sessionId": s(n, "sessionId"),
            })
        })
        .collect();
    let links: Vec<Value> =
        doc["links"].as_array().map(|a| a.iter().map(|l| json!({ "from": l["from"], "to": l["to"] })).collect()).unwrap_or_default();
    core.agentd_send("canvas", json!({ "canvasId": canvas_id, "nodes": nodes, "links": links }));
}

pub fn push_all_canvases(core: &CoreRef) {
    for p in projects(core) {
        for c in p["canvases"].as_array().cloned().unwrap_or_default() {
            push_canvas(core, s(&c, "id"));
        }
    }
}

// ─── Lists ─────────────────────────────────────────────────────────────────

fn is_terminal(n: &Value) -> bool {
    s(n, "kind") == "terminal"
}

fn node_query(n: &Value) -> Value {
    json!({ "nodeId": s(n, "id"), "agent": s(n, "agent"), "sessionId": s(n, "sessionId") })
}

/// Flat list of canvas terminals with their live status — no git involved.
pub async fn agent_list(core: &CoreRef) -> R {
    let list: Vec<NodeRef> = all_nodes(core).into_iter().filter(|x| is_terminal(&x.node)).collect();
    let q: Vec<Value> = list.iter().map(|x| node_query(&x.node)).collect();
    let info = core.agentd_call("agents", json!(q)).await?;
    Ok(Value::Array(
        list.iter()
            .map(|x| {
                let id = s(&x.node, "id");
                let i = &info[id];
                let cwd = if s(&x.node, "cwd").is_empty() { s(&x.project, "cwd") } else { s(&x.node, "cwd") };
                json!({
                    "nodeId": id, "projectId": x.project["id"], "projectName": x.project["name"],
                    "canvasId": x.canvas["id"], "canvasName": x.canvas["name"],
                    "title": x.node["title"], "agent": x.node["agent"], "sessionId": s(&x.node, "sessionId"),
                    "cwd": resolve(cwd),
                    "status": i["status"].as_str().unwrap_or("stopped"),
                    "last": i["last"].as_str().unwrap_or(""),
                    "subs": i["subs"].as_i64().unwrap_or(0),
                })
            })
            .collect(),
    ))
}

/// CPU / RAM per session for AI Hub › Monitor. Asking also keeps agentd measuring for a while.
pub async fn agent_usage(core: &CoreRef) -> R {
    let st = core.agentd_call("limits", Value::Null).await?;
    let nodes = all_nodes(core);
    let u = &st["usage"];
    let sessions: Vec<Value> = u["sessions"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|sess| {
                    let x = nodes.iter().find(|x| s(&x.node, "id") == s(sess, "nodeId"));
                    let mut o = sess.as_object().cloned().unwrap_or_default();
                    if !o.get("top").is_some_and(Value::is_array) {
                        o.insert("top".into(), json!([]));
                    }
                    let get = |v: Option<&Value>, k: &str| v.map(|v| s(v, k).to_string()).unwrap_or_default();
                    o.insert("title".into(), json!(get(x.map(|x| &x.node), "title")));
                    o.insert("projectId".into(), json!(get(x.map(|x| &x.project), "id")));
                    o.insert("projectName".into(), json!(get(x.map(|x| &x.project), "name")));
                    o.insert("canvasId".into(), json!(get(x.map(|x| &x.canvas), "id")));
                    o.insert("canvasName".into(), json!(get(x.map(|x| &x.canvas), "name")));
                    o.insert("tray".into(), json!(x.is_none()));
                    Value::Object(o)
                })
                .collect()
        })
        .unwrap_or_default();
    let num = |v: &Value| v.as_f64().unwrap_or(0.0);
    Ok(json!({
        "at": num(&u["at"]), "cpu": num(&u["cpu"]), "ramMb": num(&u["ramMb"]), "procs": num(&u["procs"]),
        "duty": u["duty"].as_f64().unwrap_or(1.0),
        "cores": st["cores"], "totalMb": st["totalMb"], "measured": !cfg!(windows), "sessions": sessions,
    }))
}

/// Every open agent session: last user message, model, % context (agentd reads the transcript).
/// Feeds the notch, the prompt-cache countdown and the cache watcher.
pub async fn notch_list(core: &CoreRef) -> R<Vec<Value>> {
    let list: Vec<NodeRef> =
        all_nodes(core).into_iter().filter(|x| is_terminal(&x.node) && s(&x.node, "agent") != "shell" && core.has_session(s(&x.node, "id"))).collect();
    if list.is_empty() {
        return Ok(vec![]);
    }
    let q: Vec<Value> = list.iter().map(|x| node_query(&x.node)).collect();
    let info = core.agentd_call("notch", json!(q)).await?;
    let mut out = Vec::new();
    for x in &list {
        let id = s(&x.node, "id");
        let i = &info[id];
        if !i.is_object() {
            continue;
        }
        let mut o = Map::new();
        o.insert("nodeId".into(), json!(id));
        o.insert("projectId".into(), x.project["id"].clone());
        o.insert("projectName".into(), x.project["name"].clone());
        o.insert("canvasId".into(), x.canvas["id"].clone());
        o.insert("canvasName".into(), x.canvas["name"].clone());
        o.insert("title".into(), x.node["title"].clone());
        o.insert("agent".into(), x.node["agent"].clone());
        o.insert("status".into(), i["status"].clone());
        o.insert("startedAt".into(), i["startedAt"].clone());
        if let Some(tail) = i["tail"].as_object() {
            for (k, v) in tail {
                o.insert(k.clone(), v.clone());
            }
        }
        o.insert("subs".into(), i["subs"].clone());
        out.push(Value::Object(o));
    }
    let rank = |a: &Value| if s(a, "status") == "running" { 0 } else { 1 };
    let when = |a: &Value| a["lastAt"].as_f64().filter(|v| *v > 0.0).or(a["startedAt"].as_f64()).unwrap_or(0.0);
    out.sort_by(|a, b| rank(a).cmp(&rank(b)).then(when(b).partial_cmp(&when(a)).unwrap_or(std::cmp::Ordering::Equal)));
    Ok(out)
}

/// Terminal nodes and running sessions per canvas of one project (the badge on the tab strip).
pub async fn canvas_stats(core: &CoreRef, project_id: &str) -> R {
    let p = projects(core).into_iter().find(|p| s(p, "id") == project_id);
    let by_canvas: Vec<(String, Vec<String>)> = p
        .and_then(|p| p["canvases"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|c| {
            let id = s(c, "id").to_string();
            let ids = nodes_of(&get_canvas(core, &id)).iter().filter(|n| is_terminal(n)).map(|n| s(n, "id").to_string()).collect();
            (id, ids)
        })
        .collect();
    let st = status_of(core, by_canvas.iter().flat_map(|(_, ids)| ids.clone()).collect()).await;
    let mut out = Map::new();
    for (id, ids) in by_canvas {
        let running = ids.iter().filter(|x| st[x.as_str()] == "running").count();
        let live = ids.iter().filter(|x| core.has_session(x)).count();
        out.insert(id, json!({ "total": ids.len(), "running": running, "live": live }));
    }
    Ok(Value::Object(out))
}

/// Repos shown in the Git tab (to pick a folder for a new canvas). Empty when the server is not up.
pub async fn repos(core: &CoreRef) -> Value {
    let Ok(v) = core.git_api("GET", "/api/git/repos", None).await else { return json!([]) };
    Value::Array(
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter(|r| !s(r, "dir").is_empty())
                    .map(|r| {
                        let name = if s(r, "label").is_empty() { r["id"].clone() } else { r["label"].clone() };
                        json!({
                            "id": r["id"], "name": name, "path": r["dir"], "branch": s(&r["status"], "branch"),
                            "group": r["group"], "groupName": r["groupName"], "groupPath": r["groupPath"], "readOnly": r["readOnly"],
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

// ─── menorah-context CLI + skill ───────────────────────────────────────────

fn write_if_changed(file: &std::path::Path, content: &str, exec: bool) {
    if std::fs::read_to_string(file).is_ok_and(|c| c == content) {
        return;
    }
    if let Some(d) = file.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if std::fs::write(file, content).is_ok() && exec {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755));
        }
    }
}

const CTX_SH: &str = r#"#!/bin/sh
# menorah-context — read the context of nodes linked on the GitMenorah canvas.
#   menorah-context list | summary [--node X] [-n 15] | transcript [--node X] | terminal [--node X]
if [ -z "$MENORAH_CTX_URL" ] || [ -z "$MENORAH_NODE_ID" ]; then
  echo "Not a GitMenorah session (MENORAH_CTX_URL / MENORAH_NODE_ID missing)." >&2; exit 2
fi
exec curl -sS -G -H "x-menorah-token: $MENORAH_CTX_TOKEN" \
  --data-urlencode "self=$MENORAH_NODE_ID" --data-urlencode "args=$*" "$MENORAH_CTX_URL/ctx"
"#;

const CTX_CMD: &str = "@echo off\r\nrem menorah-context — read the context of nodes linked on the GitMenorah canvas.\r\nif \"%MENORAH_CTX_URL%\"==\"\" ( echo Not a GitMenorah session. 1>&2 & exit /b 2 )\r\ncurl.exe -sS -G -H \"x-menorah-token: %MENORAH_CTX_TOKEN%\" --data-urlencode \"self=%MENORAH_NODE_ID%\" --data-urlencode \"args=%*\" \"%MENORAH_CTX_URL%/ctx\"\r\n";

const SKILL: &str = r#"---
name: menorah-linked-context
description: Read the conversation, a recent summary, or the terminal output of another agent node (Claude, Codex, terminal) or a sticky note that this session is linked to on the GitMenorah canvas. Use when the user says "read the context of node …", "what is the other node doing" (in any language), asks you to continue / hand off / review another node's work, or refers to a linked note. Only works when the environment has MENORAH_NODE_ID.
---

# Linked context on the GitMenorah canvas

This terminal runs inside GitMenorah. The user can link nodes on the canvas with a rope; a linked
node's context is NOT pushed to you — pull it on demand with:

```sh
menorah-context list                          # nodes linked to you: id, kind, title
menorah-context summary [--node X] [-n 15]    # last N messages of a linked agent
menorah-context transcript [--node X]         # its full conversation (user / agent / tool lines)
menorah-context terminal [--node X]           # recent terminal output, ANSI stripped (approximate for TUIs)
```

If `menorah-context` is not on PATH, run it by absolute path: `@BIN@`.

- Start with `list`. `--node` takes an id or a title (exact, then substring); it is optional when exactly one node is linked.
- Linked sticky notes appear as kind `note`; `summary` on a note prints its current text.
- Prefer `summary` first, then `transcript` only if you need detail — transcripts can be long.
- "Not a GitMenorah session" or "Not linked to any node" means there is nothing to read — do not retry.
- Codex sandbox: the command calls 127.0.0.1 with curl. If the sandbox blocks network, ask for an escalated run of the same command.
"#;

/// The `menorah-context` command in `<userData>/bin` (already on the terminals' PATH) and the
/// skill that tells Claude Code / Codex about it. Rewritten at start only when the text changed;
/// the skill goes only where a `~/.claude` / `~/.codex` folder already exists.
pub fn install_cli(core: &Core) {
    let bin = &core.paths.bin;
    write_if_changed(&bin.join("menorah-context"), CTX_SH, true);
    write_if_changed(&bin.join("menorah-context.cmd"), CTX_CMD, false);
    let skill = SKILL.replace("@BIN@", &bin.join("menorah-context").to_string_lossy());
    let home = crate::paths::home();
    let codex = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".codex"));
    for base in [home.join(".claude"), codex] {
        if base.is_dir() {
            write_if_changed(&base.join("skills").join("menorah-linked-context").join("SKILL.md"), &skill, false);
        }
    }
}
