// Nơi giữ khóa API của nhà cung cấp. Bản Electron mã hóa bằng safeStorage rồi để trong config;
// bản Rust để khóa trong Keychain / Credential Manager của hệ điều hành, config chỉ giữ tên mục.

use std::collections::HashMap;
use std::sync::Mutex;

/// Tên dịch vụ của mọi mục Git Menorah trong kho khóa của hệ điều hành.
pub const KEYCHAIN_SERVICE: &str = "GitMenorah";

pub trait SecretStore: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
    fn set(&self, name: &str, value: &str) -> Result<(), String>;
    fn remove(&self, name: &str) -> Result<(), String>;
    /// Kho khóa dùng được không (thay `safeStorage.isEncryptionAvailable()`): false thì trang không cho lưu khóa.
    fn available(&self) -> bool {
        true
    }
}

/// Tên mục giữ khóa API của một nhà cung cấp.
pub fn provider_secret_name(provider_id: &str) -> String {
    format!("ai-hub.provider.{provider_id}")
}

/// Keychain (macOS) / Credential Manager (Windows) qua crate `keyring`, dịch vụ "GitMenorah".
#[derive(Debug, Clone)]
pub struct KeychainStore {
    service: String,
}

impl KeychainStore {
    pub fn new() -> KeychainStore {
        KeychainStore { service: KEYCHAIN_SERVICE.to_string() }
    }
    fn entry(&self, name: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(&self.service, name).map_err(|e| e.to_string())
    }
}

impl Default for KeychainStore {
    fn default() -> Self {
        KeychainStore::new()
    }
}

impl SecretStore for KeychainStore {
    fn get(&self, name: &str) -> Option<String> {
        self.entry(name).ok()?.get_password().ok()
    }
    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        self.entry(name)?.set_password(value).map_err(|e| e.to_string())
    }
    fn remove(&self, name: &str) -> Result<(), String> {
        match self.entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
    fn available(&self) -> bool {
        keyring::Entry::store_status().is_ok()
    }
}

/// Kho khóa trong bộ nhớ — cho test, không đụng Keychain thật.
#[derive(Debug, Default)]
pub struct MemoryStore {
    items: Mutex<HashMap<String, String>>,
}

impl MemoryStore {
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }
    fn items(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, name: &str) -> Option<String> {
        self.items().get(name).cloned()
    }
    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        self.items().insert(name.to_string(), value.to_string());
        Ok(())
    }
    fn remove(&self, name: &str) -> Result<(), String> {
        self.items().remove(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_roundtrip() {
        let s = MemoryStore::new();
        assert!(s.available());
        assert_eq!(s.get("a"), None);
        s.set("a", "1").unwrap();
        assert_eq!(s.get("a").as_deref(), Some("1"));
        s.remove("a").unwrap();
        s.remove("a").unwrap();
        assert_eq!(s.get("a"), None);
        assert_eq!(provider_secret_name("openai"), "ai-hub.provider.openai");
    }
}
