// Tiện ích chữ theo đúng nghĩa JS mà backend.cjs từng dùng: độ dài tính theo UTF-16, \s gồm cả
// khoảng trắng Unicode, Date.parse cho ISO 8601. Kèm vài chỗ bù khác biệt giữa encoding/json của
// Go và serde_json (null vào trường thường, surrogate lẻ, số nguyên in không có ".0").

use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::{DeserializeOwned, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serializer};
use serde_json::Value;

pub(crate) fn now_ms_i() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub(crate) fn now_ms() -> f64 {
    now_ms_i() as f64
}

// Như /\s/ của JS.
pub(crate) fn is_js_space(r: char) -> bool {
    matches!(
        r,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    ) || ('\u{2000}'..='\u{200a}').contains(&r)
}

// s.replace(/\s+/g, ' ')
pub(crate) fn collapse_space(s: &str) -> String {
    let mut b = String::with_capacity(s.len());
    let mut inside = false;
    for r in s.chars() {
        if is_js_space(r) {
            if !inside {
                b.push(' ');
            }
            inside = true;
            continue;
        }
        inside = false;
        b.push(r);
    }
    b
}

pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

// Độ dài kiểu JS (số đơn vị UTF-16).
pub(crate) fn js_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

// clip(s, n): quá n đơn vị UTF-16 thì cắt còn n-1 rồi thêm "…". Không cắt đôi ký tự 4 byte
// (JS cắt đôi, để lại nửa cặp surrogate — ở đây bỏ hẳn ký tự đó).
pub(crate) fn clip(s: &str, n: usize) -> String {
    if js_len(s) <= n {
        return s.to_string();
    }
    let mut units = 0usize;
    for (i, r) in s.char_indices() {
        let w = r.len_utf16();
        if units + w + 1 > n {
            return format!("{}…", &s[..i]);
        }
        units += w;
    }
    s.to_string()
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn digits(b: &[u8]) -> Option<i64> {
    if b.is_empty() || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(b).ok()?.parse().ok()
}

// Date.parse cho dấu thời gian ISO trong transcript (RFC 3339, phần lẻ giây tuỳ ý); không đọc
// được thì 0.
pub(crate) fn parse_ts(s: &str) -> f64 {
    parse_rfc3339(s).unwrap_or(0) as f64
}

fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d) = (digits(&b[0..4])?, digits(&b[5..7])?, digits(&b[8..10])?);
    let (h, mi, sec) = (digits(&b[11..13])?, digits(&b[14..16])?, digits(&b[17..19])?);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = match mo {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + leap as i64,
        _ => return None,
    };
    if d < 1 || d > dim || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    let mut i = 19;
    let mut ms = 0i64;
    if b[i] == b'.' || b[i] == b',' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            // Chỉ lấy tới mili giây (UnixMilli của Go cắt bỏ phần sau).
            if i - start < 3 {
                ms = ms * 10 + (b[i] - b'0') as i64;
            }
            i += 1;
        }
        if i == start {
            return None;
        }
        for _ in (i - start)..3 {
            ms *= 10;
        }
    }
    let off = match *b.get(i)? {
        b'Z' if i + 1 == b.len() => 0,
        c @ (b'+' | b'-') if i + 6 == b.len() && b[i + 3] == b':' => {
            let (oh, om) = (digits(&b[i + 1..i + 3])?, digits(&b[i + 4..i + 6])?);
            if oh > 23 || om > 59 {
                return None;
            }
            let v = (oh * 60 + om) * 60;
            if c == b'-' {
                -v
            } else {
                v
            }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + sec - off;
    Some(secs * 1000 + ms)
}

// Bỏ phần đuôi là ký tự UTF-8 chưa đủ byte; trả độ dài phần đủ (phần dư ghép lần sau).
pub(crate) fn split_utf8(b: &[u8]) -> usize {
    let n = b.len();
    for i in 1..=3usize.min(n) {
        let c = b[n - i];
        if c < 0x80 {
            return n;
        }
        if c >= 0xc0 {
            // byte đầu của một ký tự
            let need = if c >= 0xf0 {
                4
            } else if c >= 0xe0 {
                3
            } else {
                2
            };
            return if i < need { n - i } else { n };
        }
    }
    n
}

// Cắt đầu b cho còn tối đa max byte, không bắt đầu giữa một ký tự.
pub(crate) fn keep_tail(b: &[u8], max: usize) -> &[u8] {
    if b.len() <= max {
        return b;
    }
    let mut b = &b[b.len() - max..];
    while !b.is_empty() && (b[0] & 0xc0) == 0x80 {
        b = &b[1..];
    }
    b
}

struct Walk<'a>(&'a mut String);

impl<'de> DeserializeSeed<'de> for Walk<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Walk<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_bool<E>(self, v: bool) -> Result<(), E> {
        self.0.push_str(if v { "true" } else { "false" });
        Ok(())
    }
    fn visit_i64<E>(self, v: i64) -> Result<(), E> {
        self.0.push_str(&js_number(v as f64));
        Ok(())
    }
    fn visit_u64<E>(self, v: u64) -> Result<(), E> {
        self.0.push_str(&js_number(v as f64));
        Ok(())
    }
    fn visit_f64<E>(self, v: f64) -> Result<(), E> {
        self.0.push_str(&js_number(v));
        Ok(())
    }
    fn visit_str<E>(self, v: &str) -> Result<(), E> {
        js_quote_into(self.0, v);
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        self.0.push_str("null");
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        self.0.push('[');
        let mut first = true;
        loop {
            let mark = self.0.len();
            if !first {
                self.0.push(',');
            }
            if seq.next_element_seed(Walk(&mut *self.0))?.is_none() {
                self.0.truncate(mark);
                break;
            }
            first = false;
        }
        self.0.push(']');
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        self.0.push('{');
        let mut first = true;
        while let Some(k) = map.next_key::<String>()? {
            if !first {
                self.0.push(',');
            }
            first = false;
            js_quote_into(self.0, &k);
            self.0.push(':');
            map.next_value_seed(Walk(&mut *self.0))?;
        }
        self.0.push('}');
        Ok(())
    }
}

// JSON.stringify(JSON.parse(raw)): gọn, giữ thứ tự khoá, chuỗi viết lại theo kiểu JS (chữ có dấu
// in thẳng, không \u00e9).
pub(crate) fn js_stringify(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut de = serde_json::Deserializer::from_str(raw);
    Walk(&mut out).deserialize(&mut de).ok()?;
    Some(out)
}

// Số theo cách JS in: 1.50 → 1.5, 1e2 → 100, 1e-7 → 1e-7, 1e21 → 1e+21.
pub(crate) fn js_number(f: f64) -> String {
    if f == 0.0 {
        return "0".into(); // -0 cũng in "0"
    }
    let a = f.abs();
    if (1e-6..1e21).contains(&a) {
        return format!("{f}");
    }
    let s = format!("{f:e}");
    match s.find('e') {
        Some(i) if !s[i + 1..].starts_with('-') => format!("{}e+{}", &s[..i], &s[i + 1..]),
        _ => s,
    }
}

fn js_quote_into(b: &mut String, s: &str) {
    b.push('"');
    for r in s.chars() {
        match r {
            '"' => b.push_str("\\\""),
            '\\' => b.push_str("\\\\"),
            '\n' => b.push_str("\\n"),
            '\r' => b.push_str("\\r"),
            '\t' => b.push_str("\\t"),
            '\u{8}' => b.push_str("\\b"),
            '\u{c}' => b.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(b, "\\u{:04x}", c as u32);
            }
            c => b.push(c),
        }
    }
    b.push('"');
}

// ─── Bù khác biệt Go ↔ serde ────────────────────────────────────────────────

// encoding/json bỏ qua null gán vào trường thường (giữ giá trị không); serde thì báo lỗi.
pub(crate) fn nd<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

// Go in float64 nguyên không có ".0"; giữ vậy để bên nhận đọc bằng as_i64 / as_u64 được.
pub(crate) fn num(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 {
        Value::from(f as i64)
    } else {
        serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null)
    }
}

pub(crate) fn ser_num<S: Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.0e15 {
        s.serialize_i64(*v as i64)
    } else {
        s.serialize_f64(*v)
    }
}

pub(crate) fn ser_opt_num<S: Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(x) => ser_num(x, s),
        None => s.serialize_none(),
    }
}

pub(crate) fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

pub(crate) fn is_zero_i(v: &i64) -> bool {
    *v == 0
}

pub(crate) fn is_false(v: &bool) -> bool {
    !*v
}

// \uD83D đứng lẻ (JS cắt chuỗi giữa cặp surrogate): Go đổi thành U+FFFD, serde_json báo lỗi.
fn fix_surrogates(s: &str) -> String {
    let b = s.as_bytes();
    let hex4 = |i: usize| -> Option<u32> {
        let h = b.get(i..i + 4)?;
        u32::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()
    };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut last = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            i += 1;
            continue;
        }
        if b.get(i + 1) != Some(&b'u') {
            i += 2;
            continue;
        }
        let Some(u) = hex4(i + 2) else {
            i += 2;
            continue;
        };
        if (0xd800..0xdc00).contains(&u) {
            let paired = b.get(i + 6) == Some(&b'\\') && b.get(i + 7) == Some(&b'u') && hex4(i + 8).is_some_and(|l| (0xdc00..0xe000).contains(&l));
            if paired {
                i += 12;
                continue;
            }
        } else if !(0xdc00..0xe000).contains(&u) {
            i += 6;
            continue;
        }
        out.push_str(&s[last..i]);
        out.push_str("\\ufffd");
        i += 6;
        last = i;
    }
    out.push_str(&s[last..]);
    out
}

fn has_bytes(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

// json.Unmarshal của Go: byte UTF-8 hỏng và surrogate lẻ thành U+FFFD chứ không phải lỗi.
pub(crate) fn parse_json<T: DeserializeOwned>(raw: &[u8]) -> Option<T> {
    if let Ok(v) = serde_json::from_slice(raw) {
        return Some(v);
    }
    if std::str::from_utf8(raw).is_ok() && !has_bytes(raw, b"\\ud") && !has_bytes(raw, b"\\uD") {
        return None;
    }
    serde_json::from_str(&fix_surrogates(&String::from_utf8_lossy(raw))).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_like_js() {
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("gà con", 10), "gà con");
        // "😀" là 2 đơn vị UTF-16: không cắt đôi.
        assert_eq!(clip("ab😀cd", 4), "ab…");
    }

    #[test]
    fn js_stringify_like_js() {
        for (input, want) in [
            (r#"{ "b": 1, "a": [true, null, 1.50] }"#, r#"{"b":1,"a":[true,null,1.5]}"#),
            (r#"{"s":"gà é \"x\" \n"}"#, r#"{"s":"gà é \"x\" \n"}"#),
            (r#""<tag>&""#, r#""<tag>&""#),
            ("[1e2, 1e-7, 1e21, 0.000001, -0, 12345678901234567890]", "[100,1e-7,1e+21,0.000001,0,12345678901234567000]"),
            ("[]", "[]"),
            ("[[],{}]", "[[],{}]"),
        ] {
            assert_eq!(js_stringify(input).as_deref(), Some(want), "js_stringify({input})");
        }
        assert!(js_stringify(r#"{"a":"#).is_none(), "js_stringify nhận JSON hỏng");
    }

    #[test]
    fn split_utf8_keep_tail() {
        let b = "gà".as_bytes();
        let cut = &b[..b.len() - 1];
        let n = split_utf8(cut);
        assert_eq!(&cut[..n], b"g");
        assert_eq!(cut.len() - n, 1);
        assert_eq!(split_utf8("gà".as_bytes()), 3);
        assert_eq!(split_utf8(b""), 0);
        let got = keep_tail("xàyz".as_bytes(), 4);
        assert_eq!(got, "àyz".as_bytes());
        assert_eq!(keep_tail("xàyz".as_bytes(), 3), b"yz");
    }

    #[test]
    fn parse_ts_iso() {
        assert_eq!(parse_ts("1970-01-01T00:00:00Z"), 0.0);
        assert_eq!(parse_ts("2026-10-22T10:00:00Z"), 1_792_663_200_000.0);
        assert_eq!(parse_ts("2026-10-22T10:00:00.123456Z"), 1_792_663_200_123.0);
        assert_eq!(parse_ts("2026-10-22T10:00:00.5Z"), 1_792_663_200_500.0);
        assert_eq!(parse_ts("2026-10-22T17:00:00+07:00"), 1_792_663_200_000.0);
        assert_eq!(parse_ts("2024-02-29T00:00:00Z"), 1_709_164_800_000.0);
        for bad in ["", "abc", "2026-10-22", "2026-13-01T00:00:00Z", "2026-02-30T00:00:00Z", "2026-10-22T10:00:00", "2026-10-22 10:00:00Z"] {
            assert_eq!(parse_ts(bad), 0.0, "{bad}");
        }
    }

    #[test]
    fn null_and_lone_surrogates_are_tolerated() {
        #[derive(Deserialize, Default)]
        struct X {
            #[serde(default, deserialize_with = "nd")]
            a: String,
            #[serde(default, deserialize_with = "nd")]
            n: f64,
        }
        let x: X = parse_json(br#"{"a":null,"n":null}"#).unwrap();
        assert_eq!((x.a.as_str(), x.n), ("", 0.0));
        let x: X = parse_json(br#"{"a":"x\ud83dy"}"#).unwrap();
        assert_eq!(x.a, "x\u{fffd}y");
        let x: X = parse_json(br#"{"a":"\ud83d\ude00 \\ud83d \udc00"}"#).unwrap();
        assert_eq!(x.a, "😀 \\ud83d \u{fffd}");
        let x: X = parse_json(b"{\"a\":\"g\xc3\"}").unwrap();
        assert_eq!(x.a, "g\u{fffd}");
        assert!(parse_json::<X>(br#"{"a":5}"#).is_none());
    }

    #[test]
    fn integral_floats_print_as_integers() {
        assert_eq!(num(3.0).to_string(), "3");
        assert_eq!(num(1.5).to_string(), "1.5");
        assert_eq!(num(1_792_663_200_000.0).to_string(), "1792663200000");
    }
}
