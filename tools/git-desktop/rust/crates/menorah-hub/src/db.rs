// SQLite <dir>/usage.db — mỗi lượt (kể cả lượt chấm) một dòng; báo cáo Luồng đi đọc từ đây.
// Cùng lược đồ với bản Node: mở được tệp bản Node đã ghi và ghi tiếp vào đó.

use std::fs;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::types::ValueRef;
use rusqlite::{params, params_from_iter, Connection};
use serde_json::{json, Map, Value};

use crate::js::{now_ms, number};

const SCHEMA: &str = "
    PRAGMA journal_mode = WAL;
    CREATE TABLE IF NOT EXISTS turns (
      id INTEGER PRIMARY KEY,
      ts INTEGER NOT NULL,
      session TEXT,
      project TEXT,           -- id project (canvas) mở phiên
      router TEXT,            -- tasks | se | ai | NULL (chưa ghi đường đi)
      task TEXT,              -- main, small, explore, safety | slug SE, judge, unmatched, unclassified
      agent_type TEXT,
      model TEXT,             -- model trả lời
      provider TEXT,          -- anthropic | id nhà cung cấp
      judged TEXT,            -- lượt chấm: task model chấm chọn ('' = không chọn)
      outcome TEXT,
      status INTEGER,
      input INTEGER DEFAULT 0, output INTEGER DEFAULT 0, cache_read INTEGER DEFAULT 0, cache_write INTEGER DEFAULT 0,
      cost REAL DEFAULT 0,
      ms INTEGER
    );
    CREATE INDEX IF NOT EXISTS turns_ts ON turns(ts);
    -- Subagent bắt được qua hook SubagentStart (không phải lượt API: không token, không chi phí).
    CREATE TABLE IF NOT EXISTS subagents (
      id INTEGER PRIMARY KEY,
      ts INTEGER NOT NULL,
      session TEXT,
      project TEXT,
      agent_id TEXT,
      agent_type TEXT
    );
    CREATE INDEX IF NOT EXISTS subagents_ts ON subagents(ts);
";

/// Một dòng của bảng `turns`. Chuỗi rỗng ghi thành NULL (như `x || null` của bản Node), trừ `judged`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Turn {
    pub session: String,
    pub project: Option<String>,
    pub router: Option<String>,
    pub task: Option<String>,
    pub agent_type: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub judged: Option<String>,
    pub outcome: Option<String>,
    pub status: i64,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub cost: f64,
    pub ms: i64,
}

pub(crate) struct Db {
    conn: Mutex<Connection>,
}

fn non_empty(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|x| !x.is_empty())
}

fn row_json(row: &rusqlite::Row<'_>, names: &[String]) -> rusqlite::Result<Value> {
    let mut out = Map::new();
    for (i, name) in names.iter().enumerate() {
        let v = match row.get_ref(i)? {
            ValueRef::Null | ValueRef::Blob(_) => Value::Null,
            ValueRef::Integer(n) => json!(n),
            ValueRef::Real(f) => number(f),
            ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        };
        out.insert(name.clone(), v);
    }
    Ok(Value::Object(out))
}

fn all(conn: &Connection, sql: &str, args: &[rusqlite::types::Value]) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let rows = stmt.query_map(params_from_iter(args.iter()), |row| row_json(row, &names))?;
    rows.collect()
}

fn one(conn: &Connection, sql: &str, args: &[rusqlite::types::Value]) -> rusqlite::Result<Value> {
    Ok(all(conn, sql, args)?.into_iter().next().unwrap_or(Value::Null))
}

impl Db {
    pub fn open(dir: &Path) -> Result<Db, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let conn = Connection::open(dir.join("usage.db")).map_err(|e| e.to_string())?;
        conn.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        // Bản cũ chưa có cột project.
        let mut stmt = conn.prepare("PRAGMA table_info(turns)").map_err(|e| e.to_string())?;
        let has_project = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .any(|n| n == "project");
        drop(stmt);
        if !has_project {
            conn.execute_batch("ALTER TABLE turns ADD COLUMN project TEXT").map_err(|e| e.to_string())?;
        }
        Ok(Db { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn record_subagent(&self, session: &str, project: &str, agent_id: &str, agent_type: &str) {
        let opt = |s: &str| if s.is_empty() { None } else { Some(s.to_string()) };
        let _ = self.conn().prepare_cached("INSERT INTO subagents (ts, session, project, agent_id, agent_type) VALUES (?, ?, ?, ?, ?)").and_then(|mut st| {
            st.execute(params![now_ms(), opt(session), opt(project), opt(agent_id), opt(agent_type)])
        });
    }

    /// Project của phiên theo lượt gần nhất đã ghi — hook không biết phiên mở từ canvas nào.
    pub fn project_of_session(&self, session: &str) -> Option<String> {
        self.conn()
            .prepare_cached("SELECT project FROM turns WHERE session = ? AND project IS NOT NULL ORDER BY ts DESC LIMIT 1")
            .and_then(|mut st| st.query_row(params![session], |r| r.get::<_, Option<String>>(0)))
            .ok()
            .flatten()
            .filter(|p| !p.is_empty())
    }

    /// Tên subagent đã gặp trong project (hook SubagentStart + lượt đã ghi) — gợi ý khi đặt tên sub agent.
    pub fn agent_types(&self, project: &str, since: i64) -> Vec<String> {
        let conn = self.conn();
        let run = || -> rusqlite::Result<Vec<String>> {
            let mut st = conn.prepare_cached(
                "SELECT agent_type AS name FROM subagents WHERE project = ? AND ts >= ? AND agent_type IS NOT NULL
                 UNION SELECT agent_type FROM turns WHERE project = ? AND ts >= ? AND agent_type IS NOT NULL",
            )?;
            let rows = st.query_map(params![project, since, project, since], |r| r.get::<_, String>(0))?;
            rows.collect()
        };
        run().unwrap_or_default()
    }

    pub fn record(&self, r: &Turn) {
        let _ = self
            .conn()
            .prepare_cached(
                "INSERT INTO turns (ts, session, project, router, task, agent_type, model, provider, judged, outcome, status, input, output, cache_read, cache_write, cost, ms)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .and_then(|mut st| {
                st.execute(params![
                    now_ms(),
                    if r.session.is_empty() { None } else { Some(r.session.as_str()) },
                    non_empty(&r.project),
                    non_empty(&r.router),
                    non_empty(&r.task),
                    non_empty(&r.agent_type),
                    non_empty(&r.model),
                    non_empty(&r.provider).unwrap_or("anthropic"),
                    r.judged.as_deref(),
                    non_empty(&r.outcome),
                    r.status,
                    r.input,
                    r.output,
                    r.cache_read,
                    r.cache_write,
                    if r.cost.is_finite() { r.cost } else { 0.0 },
                    r.ms,
                ])
            });
    }

    /// project: '' = mọi project, '-' = lượt chưa ghi project (bản cũ), còn lại = id project.
    pub fn report(&self, days: f64, project: &str) -> Result<Value, String> {
        use rusqlite::types::Value as Sql;
        let since = if days > 0.0 { (now_ms() as f64 - days * 86400e3) as i64 } else { 0 };
        let filter = if project.is_empty() {
            "ts >= ?"
        } else if project == "-" {
            "ts >= ? AND project IS NULL"
        } else {
            "ts >= ? AND project = ?"
        };
        let mut args = vec![Sql::Integer(since)];
        if !project.is_empty() && project != "-" {
            args.push(Sql::Text(project.to_string()));
        }
        let conn = self.conn();
        let run = || -> rusqlite::Result<Value> {
            let flows = all(
                &conn,
                &format!(
                    "SELECT router, task, model, provider, judged, COUNT(*) AS n,
                       SUM(input + output + cache_read + cache_write) AS tokens, SUM(cost) AS cost
                     FROM turns WHERE {filter} GROUP BY router, task, model, provider, judged"
                ),
                &args,
            )?;
            let total = one(
                &conn,
                &format!(
                    "SELECT COUNT(*) AS n, SUM(input) AS input, SUM(output) AS output, SUM(cache_read) AS cacheRead,
                       SUM(cache_write) AS cacheWrite, SUM(cost) AS cost, MIN(ts) AS first FROM turns WHERE {filter}"
                ),
                &args,
            )?;
            let projects = all(&conn, "SELECT project, COUNT(*) AS n FROM turns WHERE ts >= ? GROUP BY project ORDER BY n DESC", &args[..1])?;
            let subagents = all(&conn, &format!("SELECT agent_type, COUNT(*) AS n FROM subagents WHERE {filter} GROUP BY agent_type ORDER BY n DESC"), &args)?;
            Ok(json!({ "flows": flows, "total": total, "projects": projects, "subagents": subagents }))
        };
        run().map_err(|e| e.to_string())
    }

    /// Dùng của một phiên Claude Code (cả đời phiên) và của mọi phiên từ since — cho khung chat IDE.
    pub fn usage(&self, session: &str, since: i64) -> Result<(Value, Value), String> {
        use rusqlite::types::Value as Sql;
        const SUM: &str = "COUNT(*) AS n, SUM(input + output + cache_read + cache_write) AS tokens, SUM(cost) AS cost";
        let conn = self.conn();
        let run = || -> rusqlite::Result<(Value, Value)> {
            let session_row = if session.is_empty() {
                Value::Null
            } else {
                one(&conn, &format!("SELECT {SUM} FROM turns WHERE session = ?"), &[Sql::Text(session.to_string())])?
            };
            let today = one(&conn, &format!("SELECT {SUM} FROM turns WHERE ts >= ?"), &[Sql::Integer(since)])?;
            Ok((session_row, today))
        };
        run().map_err(|e| e.to_string())
    }

    pub fn clear(&self) -> Result<(), String> {
        self.conn().execute_batch("DELETE FROM turns; DELETE FROM subagents").map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(session: &str, project: &str, task: &str, input: i64, cost: f64) -> Turn {
        Turn {
            session: session.into(),
            project: Some(project.into()),
            router: Some("se".into()),
            task: Some(task.into()),
            model: Some("claude-sonnet-5-5".into()),
            status: 200,
            input,
            output: 10,
            cost,
            ..Turn::default()
        }
    }

    #[test]
    fn records_and_reports() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path()).unwrap();
        let empty = db.report(7.0, "").unwrap();
        assert_eq!(empty["total"]["n"], 0);
        assert_eq!(empty["total"]["input"], Value::Null);
        assert_eq!(empty["flows"], json!([]));

        db.record(&turn("s1", "p1", "main", 100, 0.5));
        db.record(&turn("s1", "p1", "main", 50, 0.25));
        db.record(&turn("s2", "p2", "bug_fixing", 5, 0.0));
        db.record(&Turn { judged: Some(String::new()), task: Some("judge".into()), ..Turn::default() });
        db.record_subagent("s1", "p1", "a1", "Explore");

        let rep = db.report(0.0, "").unwrap();
        assert_eq!(rep["total"]["n"], 4);
        assert_eq!(rep["total"]["input"], 155);
        assert_eq!(rep["total"]["cost"], 0.75);
        assert_eq!(rep["projects"][0], json!({ "project": "p1", "n": 2 }));
        assert_eq!(rep["subagents"], json!([{ "agent_type": "Explore", "n": 1 }]));
        let main = rep["flows"].as_array().unwrap().iter().find(|f| f["task"] == "main").unwrap();
        assert_eq!(main["n"], 2);
        assert_eq!(main["tokens"], 170);
        assert_eq!(main["provider"], "anthropic");
        assert_eq!(main["judged"], Value::Null);
        let judge = rep["flows"].as_array().unwrap().iter().find(|f| f["task"] == "judge").unwrap();
        assert_eq!(judge["judged"], "");
        assert_eq!(judge["router"], Value::Null);

        assert_eq!(db.report(7.0, "p2").unwrap()["total"]["n"], 1);
        assert_eq!(db.report(7.0, "-").unwrap()["total"]["n"], 1);
        assert_eq!(db.project_of_session("s1").as_deref(), Some("p1"));
        assert_eq!(db.project_of_session("nope"), None);
        assert_eq!(db.agent_types("p1", 0), vec!["Explore".to_string()]);

        let (session, today) = db.usage("s1", 0).unwrap();
        assert_eq!(session, json!({ "n": 2, "tokens": 170, "cost": 0.75 }));
        assert_eq!(today["n"], 4);
        let (session, _) = db.usage("", 0).unwrap();
        assert_eq!(session, Value::Null);

        db.clear().unwrap();
        assert_eq!(db.report(0.0, "").unwrap()["total"]["n"], 0);
    }

    #[test]
    fn opens_database_written_by_the_node_build() {
        let dir = tempfile::tempdir().unwrap();
        {
            // Lược đồ của bản Node đời đầu: chưa có cột project, chưa có bảng subagents.
            let conn = Connection::open(dir.path().join("usage.db")).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE turns (id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, session TEXT, router TEXT, task TEXT, agent_type TEXT, model TEXT,
                   provider TEXT, judged TEXT, outcome TEXT, status INTEGER, input INTEGER DEFAULT 0, output INTEGER DEFAULT 0,
                   cache_read INTEGER DEFAULT 0, cache_write INTEGER DEFAULT 0, cost REAL DEFAULT 0, ms INTEGER);
                 CREATE INDEX turns_ts ON turns(ts);
                 INSERT INTO turns (ts, session, router, task, model, provider, status, input, output, cost, ms)
                   VALUES (1700000000000, 'old', 'tasks', 'main', 'claude-opus-5', 'anthropic', 200, 7, 3, 0.01, 900);",
            )
            .unwrap();
        }
        let db = Db::open(dir.path()).unwrap();
        db.record(&turn("new", "p1", "main", 1, 0.0));
        let rep = db.report(0.0, "").unwrap();
        assert_eq!(rep["total"]["n"], 2);
        assert_eq!(rep["total"]["first"], 1_700_000_000_000i64);
        assert_eq!(db.report(0.0, "-").unwrap()["total"]["n"], 1);
        assert_eq!(db.report(0.0, "p1").unwrap()["total"]["n"], 1);
    }
}
