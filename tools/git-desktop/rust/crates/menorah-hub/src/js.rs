// Tiện ích giữ đúng ngữ nghĩa JavaScript của bản Node (truthy, String(), `| 0`, slice theo UTF-16…)
// để cùng một request / config cho ra cùng kết quả.

use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};

pub(crate) type Obj = Map<String, Value>;

/// `asRecord(v)`: chỉ object thường (không mảng) mới được coi là bản ghi.
pub(crate) fn as_record(v: Option<&Value>) -> Option<&Obj> {
    v.and_then(Value::as_object)
}

/// `asRecord(v)[key]`.
pub(crate) fn field<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    as_record(v).and_then(|o| o.get(key))
}

pub(crate) fn str_field<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a str> {
    field(v, key).and_then(Value::as_str)
}

pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `String(v)`.
pub(crate) fn js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{f:.0}"),
            _ => n.to_string(),
        },
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| if x.is_null() { String::new() } else { js_string(Some(x)) })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `String(v || '')`.
pub(crate) fn js_string_or_empty(v: Option<&Value>) -> String {
    if truthy(v) {
        js_string(v)
    } else {
        String::new()
    }
}

/// `s.trim()`: khoảng trắng Unicode và cả BOM (U+FEFF).
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// `v || fallback` cho giá trị JSON.
pub(crate) fn or_value(v: Option<&Value>, fallback: Value) -> Value {
    match v {
        Some(x) if truthy(Some(x)) => x.clone(),
        _ => fallback,
    }
}

/// `Number(v)` cho giá trị JSON; NaN khi không phải số.
pub(crate) fn to_number(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => str_to_number(s),
        Some(_) => f64::NAN,
    }
}

/// `Number(s)`: cả chuỗi phải là số; chuỗi rỗng = 0.
pub(crate) fn str_to_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    // f64::from_str nhận "inf", "nan"… mà JS thì không.
    if !t.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E')) {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `+v || 0`.
pub(crate) fn number_or_zero(v: Option<&Value>) -> f64 {
    let n = to_number(v);
    if n.is_nan() {
        0.0
    } else {
        n
    }
}

/// `parseFloat(s)`: đọc phần số ở đầu chuỗi ("85%" → 85). None = NaN.
pub(crate) fn parse_float(s: &str) -> Option<f64> {
    let t = s.trim_start();
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let digits_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i - digits_start;
    if i < b.len() && b[i] == b'.' {
        let mut j = i + 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let frac = j - i - 1;
        if digits + frac > 0 {
            digits += frac;
            i = j;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    t[..i].parse::<f64>().ok().filter(|f| f.is_finite())
}

/// `v | 0` (ToInt32).
pub(crate) fn to_int32(v: Option<&Value>) -> i64 {
    let n = to_number(v);
    if !n.is_finite() {
        return 0;
    }
    i64::from((n.trunc().rem_euclid(4_294_967_296.0) as u64) as u32 as i32)
}

/// Số JSON: nguyên thì ghi nguyên (như JSON.stringify), còn lại là số thực.
pub(crate) fn number(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 {
        Value::Number(Number::from(f as i64))
    } else {
        Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null)
    }
}

/// `s.length` (đơn vị UTF-16).
pub(crate) fn len_utf16(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `s.slice(0, n)` theo đơn vị UTF-16. Cắt giữa một cặp surrogate thì nửa lẻ thành U+FFFD.
pub(crate) fn head_utf16(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string(); // số byte UTF-8 ≥ số đơn vị UTF-16
    }
    let units: Vec<u16> = s.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

/// `s.slice(-n)` theo đơn vị UTF-16.
pub(crate) fn tail_utf16(s: &str, n: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    if units.len() <= n {
        return s.to_string();
    }
    String::from_utf16_lossy(&units[units.len() - n..])
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// `Date.now()`.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `\w` của JavaScript: chỉ chữ ASCII, số và gạch dưới.
pub(crate) fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `/^claude-[a-z0-9.-]{1,80}$/`.
pub(crate) fn is_claude_model(s: &str) -> bool {
    s.strip_prefix("claude-").is_some_and(|rest| {
        (1..=80).contains(&rest.len())
            && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    })
}

/// `/^[\w-]{1,64}$/` — id project trong đường proxy và tên tệp settings.
pub(crate) fn is_project_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.chars().all(|c| is_word(c) || c == '-')
}

/// `/^https?:\/\/[^\s/]+/`.
pub(crate) fn is_http_url(s: &str) -> bool {
    let rest = match s.strip_prefix("http://").or_else(|| s.strip_prefix("https://")) {
        Some(r) => r,
        None => return false,
    };
    rest.chars().next().is_some_and(|c| !c.is_whitespace() && c != '/')
}

/// JSON thụt lề `indent` dấu cách, như `JSON.stringify(v, null, indent)`.
pub(crate) fn to_json_pretty(v: &Value, indent: usize) -> String {
    let pad = vec![b' '; indent];
    let mut out = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(&pad);
    let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
    // Value luôn ghi được: khóa là chuỗi, số hữu hạn.
    let _ = serde::Serialize::serialize(v, &mut ser);
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn int32_follows_js() {
        assert_eq!(to_int32(Some(&json!(12.9))), 12);
        assert_eq!(to_int32(Some(&json!(-3.2))), -3);
        assert_eq!(to_int32(Some(&json!("7"))), 7);
        assert_eq!(to_int32(Some(&json!(null))), 0);
        assert_eq!(to_int32(None), 0);
        assert_eq!(to_int32(Some(&json!(4294967297u64))), 1);
        assert_eq!(to_int32(Some(&json!({}))), 0);
    }

    #[test]
    fn parse_float_reads_prefix() {
        assert_eq!(parse_float("0.42"), Some(0.42));
        assert_eq!(parse_float(" 85%"), Some(85.0));
        assert_eq!(parse_float(".5x"), Some(0.5));
        assert_eq!(parse_float("1e2"), Some(100.0));
        assert_eq!(parse_float(""), None);
        assert_eq!(parse_float("abc"), None);
        assert_eq!(parse_float("."), None);
    }

    #[test]
    fn utf16_slices() {
        assert_eq!(head_utf16("héllo", 2), "hé");
        assert_eq!(tail_utf16("héllo", 3), "llo");
        assert_eq!(len_utf16("a😀"), 3);
        assert_eq!(head_utf16("a😀b", 3), "a😀");
    }

    #[test]
    fn pretty_matches_json_stringify() {
        let v = json!({"a": 1, "b": [], "c": {"d": [1, "x"]}, "e": {}});
        assert_eq!(to_json_pretty(&v, 1), "{\n \"a\": 1,\n \"b\": [],\n \"c\": {\n  \"d\": [\n   1,\n   \"x\"\n  ]\n },\n \"e\": {}\n}");
    }

    #[test]
    fn string_and_truthy() {
        assert_eq!(js_string(Some(&json!(3.0))), "3");
        assert_eq!(js_string(Some(&json!({"a": 1}))), "[object Object]");
        assert!(!truthy(Some(&json!(""))));
        assert!(!truthy(Some(&json!(0))));
        assert!(truthy(Some(&json!([]))));
        assert!(is_claude_model("claude-opus-5-5"));
        assert!(!is_claude_model("claude-"));
        assert!(!is_claude_model("claude-Opus"));
        assert!(is_http_url("https://x"));
        assert!(!is_http_url("https:///x"));
    }
}
