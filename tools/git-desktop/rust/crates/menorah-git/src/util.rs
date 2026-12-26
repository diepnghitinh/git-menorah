//! Hàm dùng chung: lỗi, đường dẫn (theo nghĩa của `node:path`), băm, chuỗi, đọc tham số request.

use serde_json::Value;
use sha1::Digest as _;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Lỗi của một lời gọi API: mã HTTP + câu báo cho người dùng.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}
impl std::error::Error for ApiError {}

pub(crate) type R<T> = Result<T, ApiError>;

/// `throw new Error(msg)` của bản gốc: route trả 400 `{ error: msg }`.
pub(crate) fn bad(msg: impl Into<String>) -> ApiError {
    ApiError { status: 400, message: msg.into() }
}

macro_rules! bail {
    ($($t:tt)*) => { return Err($crate::util::bad(format!($($t)*))) };
}
pub(crate) use bail;

pub(crate) const SEP: char = std::path::MAIN_SEPARATOR;

pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// `path.isAbsolute` của Node: trên Windows, `/x` và `\x` cũng tính là tuyệt đối.
pub(crate) fn is_abs(s: &str) -> bool {
    if cfg!(windows) {
        Path::new(s).is_absolute() || s.starts_with('/') || s.starts_with('\\')
    } else {
        s.starts_with('/')
    }
}

/// `path.resolve` cho đường dẫn đã tuyệt đối: gộp `.`/`..`, bỏ dấu `/` cuối — không đụng đĩa.
pub(crate) fn resolve(s: &str) -> String {
    let mut out = PathBuf::new();
    for c in Path::new(s).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

pub(crate) fn join(a: &str, b: &str) -> String {
    Path::new(a).join(b).to_string_lossy().into_owned()
}

pub(crate) fn basename(p: &str) -> String {
    let t = p.trim_end_matches(['/', SEP]);
    t.rsplit(['/', SEP]).next().unwrap_or("").to_string()
}

pub(crate) fn dirname(p: &str) -> String {
    match Path::new(p).parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_string_lossy().into_owned(),
        _ => p.to_string(),
    }
}

pub(crate) fn exists(p: &str) -> bool {
    std::fs::metadata(p).is_ok()
}

/// `fs.realpath`. Windows: `canonicalize` trả dạng `\\?\C:\…` — bỏ tiền tố để khớp đường dẫn thường.
pub(crate) fn realpath(p: &str) -> Option<String> {
    let r = std::fs::canonicalize(p).ok()?;
    let s = r.to_string_lossy().into_owned();
    if cfg!(windows) {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return Some(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return Some(rest.to_string());
        }
    }
    Some(s)
}

/// `p === r || p.startsWith(r + sep)`
pub(crate) fn under_dir(p: &str, r: &str) -> bool {
    p == r || (p.starts_with(r) && p[r.len()..].starts_with(SEP))
}

/// Phần của `real` nằm trong `root` (`real.startsWith(root + sep)`), không tính chính `root`.
pub(crate) fn rel_inside(real: &str, root: &str) -> Option<String> {
    if real.len() > root.len() + 1 && real.starts_with(root) && real[root.len()..].starts_with(SEP) {
        Some(real[root.len() + 1..].to_string())
    } else {
        None
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub(crate) fn sha256_hex(buf: &[u8]) -> String {
    hex(&sha2::Sha256::digest(buf))
}

pub(crate) fn sha1_hex(buf: &[u8]) -> String {
    hex(&sha1::Sha1::digest(buf))
}

/// Bọc đường dẫn cho lệnh shell in ra trang — đường dẫn có dấu cách, dấu nháy vẫn dán chạy được.
pub(crate) fn q(s: &str) -> String {
    let safe = !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./~-".contains(c));
    if safe { s.to_string() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

/// URL remote dạng https://user:token@host lọt vào output của git — che trước khi lưu/hiện.
pub(crate) fn hide_cred(t: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"([A-Za-z0-9_]+://)[^\s/@]+@").unwrap())
        .replace_all(t, "${1}***@")
        .into_owned()
}

/// Dựng regex một lần cho mỗi chỗ gọi.
macro_rules! re {
    ($pat:expr) => {{
        static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        RE.get_or_init(|| $crate::util::compile($pat))
    }};
}
pub(crate) use re;

/// Biên dịch một regex cố định trong mã nguồn (macro `re!` chỉ gọi một lần cho mỗi chỗ dùng).
pub(crate) fn compile(pat: &str) -> regex::Regex {
    regex::Regex::new(pat).unwrap()
}

/// Độ dài kiểu JS (`string.length`, đơn vị UTF-16) — các giới hạn kích thước của bản gốc đo theo đó.
pub(crate) fn utf16_len(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { s.encode_utf16().count() }
}

/// Vị trí byte ứng với chỉ số UTF-16 `n` (kẹp về cuối chuỗi).
pub(crate) fn utf16_to_byte(s: &str, n: usize) -> usize {
    let mut u = 0;
    for (i, c) in s.char_indices() {
        if u >= n {
            return i;
        }
        u += c.len_utf16();
    }
    s.len()
}

/// `s.slice(0, n)` theo đơn vị UTF-16.
pub(crate) fn js_slice(s: &str, n: usize) -> &str {
    &s[..utf16_to_byte(s, n)]
}

/// Cắt `text` về `max` đơn vị: `text.slice(0, text.lastIndexOf('\n', max))`. Trả `true` khi đã cắt.
pub(crate) fn cut_at_line(text: &mut String, max: usize) -> bool {
    if text.len() <= max || utf16_len(text) <= max {
        return false;
    }
    let lim = utf16_to_byte(text, max);
    let upto = (lim + 1).min(text.len());
    match text.as_bytes()[..upto].iter().rposition(|b| *b == b'\n') {
        Some(i) => text.truncate(i),
        None => {
            // JS: slice(0, -1) — bỏ ký tự cuối.
            let last = text.char_indices().next_back().map(|(i, _)| i).unwrap_or(0);
            text.truncate(last);
        }
    }
    true
}

// ─── Đọc tham số request (body JSON hoặc query string đã thành object) ───

/// Chuỗi tại `key`; không có hoặc không phải chuỗi → "".
pub(crate) fn bstr<'a>(body: &'a Value, key: &str) -> &'a str {
    body.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `String(v || '')` của JS cho các kiểu JSON.
pub(crate) fn js_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => {
            if n.as_f64() == Some(0.0) { String::new() } else { n.to_string() }
        }
        Some(Value::Bool(true)) => "true".into(),
        Some(v @ (Value::Array(_) | Value::Object(_))) => v.to_string(),
        _ => String::new(),
    }
}

/// Giá trị "truthy" kiểu JS.
pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

pub(crate) fn btrue(body: &Value, key: &str) -> bool {
    truthy(body.get(key))
}

/// `Number(v) || 0`
pub(crate) fn bnum(body: &Value, key: &str) -> f64 {
    let n = match body.get(key) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() { 0.0 } else { t.parse::<f64>().unwrap_or(0.0) }
        }
        Some(Value::Bool(true)) => 1.0,
        _ => 0.0,
    };
    if n.is_finite() { n } else { 0.0 }
}

/// Giờ máy `yyyy-mm-dd-hh-mm` cho tên nhánh.
pub(crate) fn stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d-%H-%M").to_string()
}

/// Ghi tệp kiểu nguyên tử: ghi ra tệp tạm cùng thư mục rồi đổi tên.
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), now_ms()));
    std::fs::write(&tmp, data)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_and_quote() {
        #[cfg(unix)]
        {
            assert_eq!(resolve("/a/b/../c/./d/"), "/a/c/d");
            assert_eq!(resolve("/../a"), "/a");
            assert_eq!(basename("/a/b/"), "b");
            assert_eq!(dirname("/a/b"), "/a");
            assert_eq!(dirname("/"), "/");
        }
        assert_eq!(q("a/b-c.txt"), "a/b-c.txt");
        assert_eq!(q("a b's"), "'a b'\\''s'");
        assert_eq!(hide_cred("https://u:tok@host/x.git"), "https://***@host/x.git");
    }

    #[test]
    fn cut_line() {
        let mut t = "aaa\nbbb\nccc".to_string();
        assert!(cut_at_line(&mut t, 5));
        assert_eq!(t, "aaa");
        let mut t = "aaa\nbbb".to_string();
        assert!(!cut_at_line(&mut t, 50));
    }
}
