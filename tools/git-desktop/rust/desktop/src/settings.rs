//! `settings.json` in the user data folder — the same file and keys as the Electron build
//! (`notch`, `cacheNotify`, `theme`, `limits`, `remote`, `skipVersion`, `updateCheck`), plus `zoom`.

use crate::util::{read_json, write_json};
use serde_json::{Map, Value};
use std::path::PathBuf;
use std::sync::Mutex;

pub struct Settings {
    file: PathBuf,
    data: Mutex<Map<String, Value>>,
}

impl Settings {
    pub fn load(file: PathBuf) -> Settings {
        let data = match read_json(&file) {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        Settings { file, data: Mutex::new(data) }
    }

    pub fn get(&self, key: &str) -> Value {
        self.data.lock().unwrap().get(key).cloned().unwrap_or(Value::Null)
    }

    /// `true` unless the key was saved as `false` (how the Electron build read its on-by-default switches).
    pub fn on_by_default(&self, key: &str) -> bool {
        self.get(key) != Value::Bool(false)
    }

    pub fn set(&self, key: &str, value: Value) {
        let mut d = self.data.lock().unwrap();
        d.insert(key.to_string(), value);
        if let Err(e) = write_json(&self.file, &Value::Object(d.clone())) {
            eprintln!("settings: {e}");
        }
    }
}
