// Bảng op — cùng tên, tham số và kết quả như `handle` trong main.go.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::context::{CtxLink, CtxNode};
use crate::jsutil::{nd, now_ms};
use crate::limits::Limits;
use crate::session::StartOpts;
use crate::transcript::places::ChildrenArgs;
use crate::transcript::{read_transcript, NodeRef, Subagent};
use crate::{lock, Inner};

// Sub agent đã xong còn hiện thêm chừng này.
const SUB_KEEP_MS: f64 = 15.0 * 60e3;

// json.Unmarshal của Go: `null` để nguyên giá trị rỗng, sai kiểu thì báo lỗi.
fn dec<T: DeserializeOwned + Default>(a: Value) -> Result<T, String> {
    if a.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(a).map_err(|e| format!("json: {e}"))
}

#[derive(Deserialize, Default)]
struct InitArgs {
    #[serde(default, rename = "binDir", deserialize_with = "nd")]
    bin_dir: String,
}

#[derive(Deserialize, Default)]
struct NodeArg {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    node_id: String,
}

#[derive(Deserialize, Default)]
struct WriteArgs {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    node_id: String,
    #[serde(default, deserialize_with = "nd")]
    data: String,
}

#[derive(Deserialize, Default)]
struct AutoArgs {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    node_id: String,
    #[serde(default, deserialize_with = "nd")]
    on: bool,
}

#[derive(Deserialize, Default)]
struct ResizeArgs {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    node_id: String,
    // Bản Go không gắn tag: khớp tên trường không kể hoa thường.
    #[serde(default, alias = "Cols", deserialize_with = "nd")]
    cols: i64,
    #[serde(default, alias = "Rows", deserialize_with = "nd")]
    rows: i64,
}

#[derive(Deserialize, Default)]
struct KillArgs {
    #[serde(default, rename = "nodeIds", deserialize_with = "nd")]
    node_ids: Vec<String>,
}

#[derive(Deserialize, Default)]
struct ChatReadArgs {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    node_id: String,
    #[serde(default, deserialize_with = "nd")]
    agent: String,
    #[serde(default, rename = "sessionId", deserialize_with = "nd")]
    session_id: String,
    #[serde(default, deserialize_with = "nd")]
    offset: i64,
}

#[derive(Deserialize, Default)]
struct SubRef {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    node_id: String,
    #[serde(default, rename = "sessionId", deserialize_with = "nd")]
    session_id: String,
}

#[derive(Deserialize, Default)]
struct SubReadArgs {
    #[serde(default, rename = "nodeId", deserialize_with = "nd")]
    node_id: String,
    #[serde(default, rename = "sessionId", deserialize_with = "nd")]
    session_id: String,
    #[serde(default, rename = "agentId", deserialize_with = "nd")]
    agent_id: String,
    #[serde(default, deserialize_with = "nd")]
    offset: i64,
}

#[derive(Deserialize, Default)]
struct CanvasArgs {
    #[serde(default, rename = "canvasId", deserialize_with = "nd")]
    canvas_id: String,
    #[serde(default, deserialize_with = "nd")]
    nodes: Vec<CtxNode>,
    #[serde(default, deserialize_with = "nd")]
    links: Vec<CtxLink>,
}

fn missing(session_id: &str) -> Value {
    json!({ "messages": [], "offset": 0, "missing": true, "sessionId": session_id })
}

fn with_session(mut r: Map<String, Value>, session_id: &str) -> Value {
    r.insert("sessionId".into(), json!(session_id));
    Value::Object(r)
}

pub(crate) fn handle(inner: &Arc<Inner>, op: &str, a: Value) -> Result<Value, String> {
    match op {
        "init" => {
            let x: InitArgs = dec(a)?;
            *lock(&inner.bin_dir) = x.bin_dir;
            Ok(json!(true))
        }
        "pty-start" => inner.pty_start(dec::<StartOpts>(a)?),
        "pty-peek" => inner.pty_peek(&dec::<NodeArg>(a)?.node_id),
        "pty-write" => {
            if let Ok(x) = dec::<WriteArgs>(a) {
                if let Some(s) = inner.get_session(&x.node_id) {
                    s.write(&x.data);
                }
            }
            Ok(Value::Null)
        }
        "pty-auto" => {
            let x: AutoArgs = dec(a)?;
            Ok(json!(inner.set_auto_accept(&x.node_id, x.on)))
        }
        "pty-resize" => {
            if let Ok(x) = dec::<ResizeArgs>(a) {
                if x.cols > 0 && x.rows > 0 {
                    if let Some(s) = inner.get_session(&x.node_id) {
                        s.resize(x.cols, x.rows);
                    }
                }
            }
            Ok(Value::Null)
        }
        "pty-kill" => {
            let x: KillArgs = dec(a)?;
            for id in &x.node_ids {
                if let Some(s) = inner.get_session(id) {
                    s.kill();
                }
            }
            Ok(json!(true))
        }
        "status" => {
            let ids: Vec<String> = dec(a)?;
            let out: Map<String, Value> = ids.iter().map(|id| (id.clone(), json!(inner.status(id)))).collect();
            Ok(Value::Object(out))
        }
        "chat-read" => {
            let x: ChatReadArgs = dec(a)?;
            let sid = inner.live_session_id(&x.node_id, &x.session_id);
            match inner.transcript_file(&x.agent, &sid) {
                None => Ok(missing(&sid)),
                Some(f) => Ok(with_session(read_transcript(&f, &x.agent, x.offset), &sid)),
            }
        }
        "subagents" => {
            let mut list: Vec<SubRef> = dec(a)?;
            list.truncate(50);
            let cutoff = now_ms() - SUB_KEEP_MS;
            let mut out = Map::new();
            for x in &list {
                let keep: Vec<Subagent> = inner.subagents(&inner.live_session_id(&x.node_id, &x.session_id)).into_iter().filter(|s| s.state == "running" || s.last > cutoff).collect();
                out.insert(x.node_id.clone(), serde_json::to_value(keep).map_err(|e| e.to_string())?);
            }
            Ok(Value::Object(out))
        }
        // Dòng con của mỗi agent ở sidebar Agents: sub agent, worktree và repo con nó làm việc.
        "children" => {
            let mut list: Vec<ChildrenArgs> = dec(a)?;
            list.truncate(50);
            let cutoff = now_ms() - SUB_KEEP_MS;
            let mut out = Map::new();
            for mut x in list {
                x.session_id = inner.live_session_id(&x.node_id, &x.session_id);
                out.insert(x.node_id.clone(), serde_json::to_value(inner.children(&x, cutoff)).map_err(|e| e.to_string())?);
            }
            Ok(Value::Object(out))
        }
        "subagent-read" => {
            let x: SubReadArgs = dec(a)?;
            match inner.subagent_file(&inner.live_session_id(&x.node_id, &x.session_id), &x.agent_id) {
                None => Ok(missing(&x.agent_id)),
                // khung Chat đọc lại từ đầu khi id này đổi
                Some(f) => Ok(with_session(read_transcript(&f, "subagent", x.offset), &x.agent_id)),
            }
        }
        "agents" | "notch" => {
            let list: Vec<NodeRef> = dec(a)?;
            Ok(if op == "agents" { inner.agents_info(&list) } else { inner.notch_info(&list) })
        }
        "canvas" => {
            let x: CanvasArgs = dec(a)?;
            inner.set_canvas(&x.canvas_id, x.nodes, x.links);
            Ok(json!(true))
        }
        "canvas-drop" => {
            let id: String = dec(a)?;
            inner.drop_canvas(&id);
            Ok(json!(true))
        }
        "session-status" => Ok(inner.status_all()),
        "limits" => Ok(inner.limiter.get()),
        "limits-set" => {
            let l: Limits = dec(a)?;
            inner.limiter.set(l);
            Ok(inner.limiter.get())
        }
        _ => Err(format!("unknown op: {op}")),
    }
}
