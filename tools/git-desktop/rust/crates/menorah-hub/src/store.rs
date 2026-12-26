// Cấu hình AI Hub: <dir>/config.json, cùng định dạng với bản Node (đọc được tệp bản Node đã ghi).
// Giữ ở dạng JSON thô để khóa lạ — và khóa API bản Electron đã mã hóa — không bị rơi mất khi lưu lại.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::catalog::{self, ADVISOR_MODEL, DEFAULT_JUDGE_MODEL, DEFAULT_ROUTER, MAIN_MODES};
use crate::fsutil;
use crate::js::{as_record, now_ms, to_int32, to_json_pretty, truthy, Obj};

pub(crate) struct Store {
    dir: PathBuf,
    file: PathBuf,
    pub cfg: Obj,
}

/// `map[key]` ép về object (như `asRecord` rồi gán lại).
pub(crate) fn obj_mut<'a>(map: &'a mut Obj, key: &str) -> &'a mut Obj {
    let slot = map.entry(key.to_string()).or_insert_with(|| json!({}));
    if !slot.is_object() {
        *slot = json!({});
    }
    match slot {
        Value::Object(o) => o,
        _ => unreachable!("slot was just set to an object"),
    }
}

fn empty() -> &'static Obj {
    static EMPTY: std::sync::OnceLock<Obj> = std::sync::OnceLock::new();
    EMPTY.get_or_init(Obj::new)
}

pub(crate) fn default_judge() -> Value {
    json!({ "provider": "claude", "model": DEFAULT_JUDGE_MODEL })
}

impl Store {
    pub fn load(dir: &Path) -> Store {
        let file = dir.join("config.json");
        let mut cfg: Obj = fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| match v {
                Value::Object(o) => Some(o),
                _ => None,
            })
            .unwrap_or_default();

        let now = now_ms();
        for p in obj_mut(&mut cfg, "providers").values_mut() {
            // Bản cũ: có khóa = đã thêm.
            if let Value::Object(p) = p {
                if (truthy(p.get("key")) || truthy(p.get("keyRef"))) && !truthy(p.get("addedAt")) {
                    p.insert("addedAt".into(), json!(now));
                }
            }
        }

        let mut router = Obj::new();
        router.insert("enabled".into(), json!(false));
        router.insert("safety".into(), json!(false));
        router.insert("main".into(), json!("off"));
        router.insert("advisor".into(), json!(ADVISOR_MODEL));
        router.insert("upstream".into(), json!(""));
        router.insert("judge".into(), default_judge());
        router.insert("tasks".into(), json!({}));
        if let Some(stored) = as_record(cfg.get("router")) {
            for (k, v) in stored {
                router.insert(k.clone(), v.clone());
            }
        }
        // Bản thử: công tắc bật/tắt.
        if !router.get("main").and_then(Value::as_str).is_some_and(|m| MAIN_MODES.contains(&m)) {
            let judge = router.get("main") == Some(&Value::Bool(true));
            router.insert("main".into(), json!(if judge { "judge" } else { "off" }));
        }
        obj_mut(&mut router, "projects"); // projectId → id router
        // projectId → [{ name, claude }]: sub agent đặt tên, model theo tên
        let agents = obj_mut(&mut router, "agents");
        for list in agents.values_mut() {
            let kept: Vec<Value> = list
                .as_array()
                .map(|a| a.iter().filter(|x| as_record(Some(x)).is_some_and(|o| o.get("name").is_some_and(Value::is_string))).cloned().collect())
                .unwrap_or_default();
            *list = Value::Array(kept);
        }
        agents.retain(|_, list| list.as_array().is_some_and(|a| !a.is_empty()));
        // Router cho Claude Code ngoài app (null = router mặc định).
        router.entry("global".to_string()).or_insert(Value::Null);
        // Router của project chưa gán; null = không router.
        router.entry("default".to_string()).or_insert_with(|| json!(DEFAULT_ROUTER));
        router.shift_remove("active"); // bản cũ: một router chung cho mọi phiên
        // Model chấm hỏng kiểu thì về mặc định (bản Node sẽ lỗi ở lượt chấm đầu tiên).
        if !as_record(router.get("judge")).is_some_and(|j| j.get("provider").is_some_and(Value::is_string)) {
            router.insert("judge".into(), default_judge());
        }
        if !router.get("upstream").is_some_and(Value::is_string) {
            router.insert("upstream".into(), json!(""));
        }
        let tasks = obj_mut(&mut router, "tasks");
        for t in catalog::all_tasks() {
            let mut entry = Obj::new();
            entry.insert("claude".into(), json!(t.claude));
            entry.insert("target".into(), Value::Null);
            if let Some(stored) = as_record(tasks.get(t.id)) {
                for (k, v) in stored {
                    entry.insert(k.clone(), v.clone());
                }
            }
            tasks.insert(t.id.to_string(), Value::Object(entry));
        }
        cfg.insert("router".into(), Value::Object(router));

        obj_mut(&mut cfg, "proxy"); // { port, token } cố định
        cfg.entry("install".to_string()).or_insert(Value::Null); // đã ghi ~/.claude/settings.json
        cfg.entry("hook".to_string()).or_insert(Value::Null); // đã gắn hook SubagentStart vào ~/.claude/settings.json
        Store { dir: dir.to_path_buf(), file, cfg }
    }

    pub fn save(&self) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| fsutil::io_err(&self.dir, e))?;
        let mut tmp = self.file.as_os_str().to_owned();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp);
        let text = to_json_pretty(&Value::Object(self.cfg.clone()), 1);
        fsutil::write_file_mode(&tmp, text.as_bytes(), 0o600).map_err(|e| fsutil::io_err(&tmp, e))?;
        fs::rename(&tmp, &self.file).map_err(|e| fsutil::io_err(&self.file, e))
    }

    pub fn router(&self) -> &Obj {
        as_record(self.cfg.get("router")).unwrap_or_else(|| empty())
    }
    pub fn router_mut(&mut self) -> &mut Obj {
        obj_mut(&mut self.cfg, "router")
    }
    pub fn router_flag(&self, key: &str) -> bool {
        truthy(self.router().get(key))
    }
    pub fn router_str(&self, key: &str) -> &str {
        self.router().get(key).and_then(Value::as_str).unwrap_or("")
    }
    /// (provider, model) của model chấm.
    pub fn judge(&self) -> (String, String) {
        let j = self.router().get("judge");
        let get = |k: &str| crate::js::str_field(j, k).unwrap_or("").to_string();
        (get("provider"), get("model"))
    }

    pub fn provider(&self, id: &str) -> Option<&Obj> {
        as_record(as_record(self.cfg.get("providers")).and_then(|p| p.get(id)))
    }
    pub fn provider_mut(&mut self, id: &str) -> &mut Obj {
        obj_mut(obj_mut(&mut self.cfg, "providers"), id)
    }
    pub fn remove_provider(&mut self, id: &str) {
        obj_mut(&mut self.cfg, "providers").shift_remove(id);
    }

    /// Tên mục trong kho khóa giữ khóa API của nhà cung cấp ('' = chưa có khóa bản Rust đọc được).
    pub fn key_ref(&self, id: &str) -> &str {
        self.provider(id).and_then(|p| p.get("keyRef")).and_then(Value::as_str).unwrap_or("")
    }
    pub fn has_key(&self, id: &str) -> bool {
        !self.key_ref(id).is_empty()
    }
    /// Khóa bản Electron mã hóa bằng safeStorage: không giải mã được ở đây, để nguyên trong config.
    pub fn has_legacy_key(&self, id: &str) -> bool {
        !self.has_key(id) && truthy(self.provider(id).and_then(|p| p.get("key")))
    }

    pub fn install(&self) -> Option<&Obj> {
        as_record(self.cfg.get("install"))
    }
    pub fn hook(&self) -> Option<&Obj> {
        as_record(self.cfg.get("hook"))
    }
    pub fn proxy_port(&self) -> u16 {
        u16::try_from(to_int32(crate::js::field(self.cfg.get("proxy"), "port"))).unwrap_or(0)
    }
    pub fn proxy_token(&self) -> &str {
        crate::js::str_field(self.cfg.get("proxy"), "token").unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_config_has_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::load(dir.path());
        let r = s.router();
        assert_eq!(r["enabled"], false);
        assert_eq!(r["main"], "off");
        assert_eq!(r["advisor"], "claude-opus-5-5");
        assert_eq!(r["judge"], json!({ "provider": "claude", "model": "claude-haiku-4-5" }));
        assert_eq!(r["default"], "se");
        assert_eq!(r["global"], Value::Null);
        assert_eq!(r["tasks"].as_object().unwrap().len(), 18);
        assert_eq!(r["tasks"]["bug_fixing"], json!({ "claude": "claude-sonnet-5-5", "target": null }));
        assert_eq!(s.cfg["install"], Value::Null);
        assert_eq!(s.cfg["hook"], Value::Null);
        assert_eq!(s.proxy_port(), 0);
    }

    #[test]
    fn node_config_is_upgraded_and_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let node = json!({
            "providers": {
                "openrouter": { "key": "djEwAAAAsafeStorageBlob==", "hint": "…abcd", "model": "x/y", "models": ["x/y"], "checkedAt": 5, "lastError": "" },
                "ollama": { "addedAt": 7, "base": "http://box:11434/v1" }
            },
            "router": {
                "enabled": true, "main": true, "active": "ai", "default": null, "extra": { "keep": 1 },
                "judge": { "provider": "openrouter", "model": "x/y" },
                "tasks": { "bug_fixing": { "claude": null, "target": { "provider": "openai", "model": "gpt" } }, "gone": { "claude": "z" } },
                "projects": { "p1": "ai" },
                "agents": { "p1": [{ "name": "Plan", "claude": null }, { "claude": "x" }, 3], "p2": [], "p3": "bad" }
            },
            "proxy": { "port": 51234, "token": "0123456789abcdef0123456789abcdef" },
            "install": { "existed": true, "exact": true, "hadEnv": false, "original": "", "at": 1, "written": "ff" },
            "future": [1, 2]
        });
        fs::write(dir.path().join("config.json"), serde_json::to_vec(&node).unwrap()).unwrap();
        let s = Store::load(dir.path());
        let r = s.router();
        assert_eq!(r["main"], "judge");
        assert!(r.get("active").is_none());
        assert_eq!(r["default"], Value::Null);
        assert_eq!(r["extra"], json!({ "keep": 1 }));
        assert_eq!(r["tasks"]["bug_fixing"], json!({ "claude": null, "target": { "provider": "openai", "model": "gpt" } }));
        assert_eq!(r["tasks"]["gone"], json!({ "claude": "z" }));
        assert_eq!(r["agents"], json!({ "p1": [{ "name": "Plan", "claude": null }] }));
        assert_eq!(s.proxy_port(), 51234);
        assert!(s.install().is_some());
        // Khóa safeStorage: coi như thiếu khóa nhưng vẫn nằm nguyên trong config.
        assert!(!s.has_key("openrouter"));
        assert!(s.has_legacy_key("openrouter"));
        assert!(s.provider("openrouter").unwrap()["addedAt"].as_i64().unwrap() > 0);

        s.save().unwrap();
        let text = fs::read_to_string(dir.path().join("config.json")).unwrap();
        assert!(text.starts_with("{\n \"providers\": {\n  \"openrouter\": {\n   \"key\": \"djEwAAAAsafeStorageBlob==\","));
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["providers"]["openrouter"]["key"], "djEwAAAAsafeStorageBlob==");
        assert_eq!(back["providers"]["openrouter"]["hint"], "…abcd");
        assert_eq!(back["future"], json!([1, 2]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(dir.path().join("config.json")).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn broken_config_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("config.json"), "{ not json").unwrap();
        let s = Store::load(dir.path());
        assert_eq!(s.router()["enabled"], false);
        fs::write(dir.path().join("config.json"), r#"{"router":{"judge":"x","tasks":null,"upstream":5}}"#).unwrap();
        let s = Store::load(dir.path());
        assert_eq!(s.judge(), ("claude".to_string(), "claude-haiku-4-5".to_string()));
        assert_eq!(s.router_str("upstream"), "");
        assert_eq!(s.router()["tasks"].as_object().unwrap().len(), 18);
    }
}
