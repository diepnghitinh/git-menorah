//! A warning before the prompt cache of a Claude session cools.
//!
//! The cache lives `cacheTtl` (usually one hour) after the last request. Past that, the next
//! prompt rewrites the system prompt, CLAUDE.md, tools and the whole chat — tokens. With a few
//! minutes left a notification goes out; clicking it opens the node to prompt again or run
//! /compact (compacting while the cache is warm is cheap).
//!
//! Data comes from `workspace::notch_list` (agentd reads the transcripts): live sessions only,
//! scanned every 30 s. A running session keeps refreshing its cache and a just-compacted one
//! has nothing worth keeping — both are skipped.

use crate::core::CoreRef;
use crate::notify::{self, Note};
use crate::util::{now_ms, s};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const EVERY: Duration = Duration::from_secs(30);
const DEFAULT_TTL: f64 = 3600.0; // the transcript has not said yet (no request wrote the cache)

static ON: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
/// nodeId → cacheAt of the request the shown notification was about
static SHOWN: Mutex<Option<HashMap<String, f64>>> = Mutex::new(None);

/// How long ahead to warn: 5 minutes; 1 minute for a 5-minute cache.
fn lead_ms(ttl_s: f64) -> f64 {
    (5.0 * 60e3_f64).min(ttl_s * 1e3 / 5.0)
}

fn num(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

fn ttl(it: &Value) -> f64 {
    let t = num(it, "cacheTtl");
    if t > 0.0 {
        t
    } else {
        DEFAULT_TTL
    }
}

fn cache_end(it: &Value) -> f64 {
    let at = num(it, "cacheAt");
    if at > 0.0 {
        at + ttl(it) * 1e3
    } else {
        0.0
    }
}

/// The notification to post for one notch item at `now`, given what was shown before.
/// Returns `(forget_previous, note)`.
fn decide(it: &Value, now: f64, shown: Option<f64>) -> (bool, Option<Note>) {
    let cache_at = num(it, "cacheAt");
    let compacted = it.get("compacted").and_then(Value::as_bool).unwrap_or(false);
    let running = s(it, "status") == "running";
    // A newer request, or a compact: the old warning is no longer true.
    let forget = shown.is_some_and(|prev| prev != cache_at || compacted || running);
    let end = cache_end(it);
    if end == 0.0 || compacted || running || (shown.is_some() && !forget) {
        return (forget, None);
    }
    let left = end - now;
    if left <= 0.0 || left > lead_ms(ttl(it)) {
        return (forget, None);
    }
    let mins = (left / 60e3).round().max(1.0) as i64;
    let place: Vec<&str> = [s(it, "projectName"), s(it, "canvasName")].into_iter().filter(|x| !x.is_empty()).collect();
    let place = place.join(" / ");
    let title = s(it, "title");
    let note = Note {
        title: format!("Prompt cache cools in {mins} min"),
        subtitle: if title.is_empty() { "Claude".into() } else { title.to_string() },
        body: format!("{}click to open the session, then prompt or run /compact.", if place.is_empty() { String::new() } else { format!("{place} — ") }),
        click: Some(json!({ "type": "focus-node", "projectId": s(it, "projectId"), "nodeId": s(it, "nodeId"), "canvasId": s(it, "canvasId") })),
    };
    (forget, Some(note))
}

async fn tick(core: &CoreRef) {
    let Ok(items) = crate::workspace::notch_list(core).await else { return };
    let now = now_ms() as f64;
    let mut live = HashSet::new();
    let mut notes = Vec::new();
    {
        let mut guard = SHOWN.lock().unwrap();
        let shown = guard.get_or_insert_with(HashMap::new);
        for it in &items {
            if s(it, "agent") != "claude" {
                continue;
            }
            let id = s(it, "nodeId").to_string();
            live.insert(id.clone());
            let (forget, note) = decide(it, now, shown.get(&id).copied());
            if forget {
                shown.remove(&id);
            }
            if let Some(n) = note {
                shown.insert(id, num(it, "cacheAt"));
                notes.push(n);
            }
        }
        shown.retain(|id, _| live.contains(id));
    }
    for n in notes {
        notify::show(core, n);
    }
}

/// View → Notify Before Prompt Cache Cools. One loop for the life of the process; it idles
/// while the switch is off.
pub fn set(core: &CoreRef, on: bool) {
    ON.store(on, Ordering::SeqCst);
    if !on {
        *SHOWN.lock().unwrap() = None;
        return;
    }
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let core = core.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            if ON.load(Ordering::SeqCst) {
                tick(&core).await;
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(cache_at: f64, ttl: f64, status: &str, compacted: bool) -> Value {
        json!({ "agent": "claude", "nodeId": "n1", "cacheAt": cache_at, "cacheTtl": ttl, "status": status, "compacted": compacted,
                "projectName": "web", "canvasName": "Main", "title": "Fix login", "projectId": "p1", "canvasId": "c1" })
    }

    #[test]
    fn warns_only_inside_the_lead_window() {
        let at = 1_000_000.0;
        // one hour cache: lead is 5 minutes
        assert!(decide(&item(at, 3600.0, "idle", false), at + 3600e3 - 6.0 * 60e3, None).1.is_none());
        let n = decide(&item(at, 3600.0, "idle", false), at + 3600e3 - 4.0 * 60e3, None).1.unwrap();
        assert_eq!(n.title, "Prompt cache cools in 4 min");
        assert_eq!(n.subtitle, "Fix login");
        assert!(n.body.starts_with("web / Main — "));
        assert_eq!(n.click.unwrap()["nodeId"], "n1");
        // already cold
        assert!(decide(&item(at, 3600.0, "idle", false), at + 3600e3 + 1.0, None).1.is_none());
        // five-minute cache: lead is one minute
        assert!(decide(&item(at, 300.0, "idle", false), at + 300e3 - 90e3, None).1.is_none());
        assert!(decide(&item(at, 300.0, "idle", false), at + 300e3 - 30e3, None).1.is_some());
    }

    #[test]
    fn running_compacted_and_already_shown_are_skipped() {
        let at = 1_000_000.0;
        let now = at + 3600e3 - 60e3;
        assert!(decide(&item(at, 3600.0, "running", false), now, None).1.is_none());
        assert!(decide(&item(at, 3600.0, "idle", true), now, None).1.is_none());
        assert_eq!(decide(&item(at, 3600.0, "idle", false), now, Some(at)).0, false);
        assert!(decide(&item(at, 3600.0, "idle", false), now, Some(at)).1.is_none());
        // a newer request drops the old warning and may warn again later
        let (forget, note) = decide(&item(at + 5.0, 3600.0, "idle", false), now, Some(at));
        assert!(forget);
        assert!(note.is_some());
        // no cache information at all
        assert!(decide(&item(0.0, 0.0, "idle", false), now, None).1.is_none());
    }
}
