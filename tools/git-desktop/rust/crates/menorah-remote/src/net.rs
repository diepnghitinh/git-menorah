// Phần không trạng thái của remote.cjs: phân loại địa chỉ, danh sách card mạng, so sánh token,
// rút gọn User-Agent.
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Một địa chỉ IPv4 riêng của máy (phần tử của `addresses` trong trạng thái gửi cho Settings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub name: String,
    pub address: String,
}

// "0x7f" hay "" mà Number() của JS còn nhận thì ở đây loại luôn: chỉ chặt hơn, không lỏng hơn.
fn octet(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 3 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok().filter(|n| *n <= 255)
}

/// Địa chỉ riêng: 10/8, 172.16/12, 192.168/16, link-local, loopback, CGNAT 100.64/10 (Tailscale),
/// IPv6 ULA fc00::/7, link-local fe80::/10, ::1. Còn lại (kể cả IP công cộng) bị từ chối.
pub fn is_lan(addr: &str) -> bool {
    let a = match addr.get(..7) {
        Some(p) if p.eq_ignore_ascii_case("::ffff:") => &addr[7..],
        _ => addr,
    }
    .to_ascii_lowercase();
    if a.contains(':') {
        let b = a.as_bytes();
        return a == "::1"
            || (b.len() >= 2 && b[0] == b'f' && matches!(b[1], b'c' | b'd'))
            || (b.len() >= 3 && b[0] == b'f' && b[1] == b'e' && matches!(b[2], b'8' | b'9' | b'a' | b'b'));
    }
    let p: Vec<Option<u32>> = a.split('.').map(octet).collect();
    if p.len() != 4 || p.iter().any(Option::is_none) {
        return false;
    }
    let (x, y) = (p[0].unwrap_or(0), p[1].unwrap_or(0));
    x == 10
        || x == 127
        || (x == 192 && y == 168)
        || (x == 172 && (16..=31).contains(&y))
        || (x == 169 && y == 254)
        || (x == 100 && (64..=127).contains(&y))
}

fn is_virtual(name: &str) -> bool {
    const PREFIX: [&str; 14] = ["docker", "veth", "br-", "vmnet", "vboxnet", "utun", "awdl", "llw", "bridge", "tun", "tap", "ppp", "virbr", "lo"];
    const INSIDE: [&str; 6] = ["vethernet", "vmware", "virtualbox", "hyper-v", "wsl", "loopback"];
    let n = name.to_lowercase();
    PREFIX.iter().any(|p| n.starts_with(p)) || INSIDE.iter().any(|p| n.contains(p))
}

// Xếp như bản JS: gom theo tên card (thứ tự xuất hiện đầu tiên, như Object.entries của
// os.networkInterfaces()), rồi sắp ổn định theo hạng: card thật 0, dải 100.x (Tailscale) 5, card ảo 9.
pub(crate) fn rank_addresses(list: &[(String, String)]) -> Vec<Address> {
    let mut names: Vec<&str> = Vec::new();
    for (name, _) in list {
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    let mut out: Vec<(u8, Address)> = Vec::new();
    for name in names {
        for (n, address) in list.iter().filter(|(n, _)| n == name) {
            if address.starts_with("169.254.") || !is_lan(address) {
                continue;
            }
            let rank = if is_virtual(n) {
                9
            } else if address.starts_with("100.") {
                5
            } else {
                0
            };
            out.push((rank, Address { name: n.clone(), address: address.clone() }));
        }
    }
    out.sort_by_key(|(rank, _)| *rank);
    out.into_iter().map(|(_, a)| a).collect()
}

/// Địa chỉ IPv4 riêng của máy, cái đáng dùng nhất (Wi-Fi / Ethernet) lên đầu; card ảo xuống cuối.
pub fn addresses() -> Vec<Address> {
    let list: Vec<(String, String)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        // Node (libuv) chỉ liệt kê card đang chạy; `internal` của Node = loopback.
        .filter(|i| i.is_oper_up() && !i.is_loopback())
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(ip) => Some((i.name, ip.to_string())),
            std::net::IpAddr::V6(_) => None,
        })
        .collect();
    rank_addresses(&list)
}

// Băm trước rồi mới so: hai chuỗi dài khác nhau vẫn so được trong thời gian không phụ thuộc nội dung.
pub(crate) fn same_secret(a: &str, b: &str) -> bool {
    let (x, y) = (Sha256::digest(a.as_bytes()), Sha256::digest(b.as_bytes()));
    x.as_slice().ct_eq(y.as_slice()).into()
}

// /^Bearer ([\w.~+/=-]{1,200})$/
pub(crate) fn bearer(header: &str) -> Option<&str> {
    let t = header.strip_prefix("Bearer ")?;
    let ok = (1..=200).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.~+/=-".contains(&b));
    ok.then_some(t)
}

pub(crate) fn is_token(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn new_token() -> Result<String, String> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|e| format!("random: {e}"))?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) fn short_ua(ua: &str) -> String {
    let dev = if ua.contains("iPhone") {
        "iPhone"
    } else if ua.contains("iPad") {
        "iPad"
    } else if ua.contains("Android") {
        "Android"
    } else if ua.contains("Mac OS X") {
        "Mac"
    } else if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("Linux") {
        "Linux"
    } else {
        "Device"
    };
    let br = if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("Firefox/") || ua.contains("FxiOS") {
        "Firefox"
    } else if ua.contains("CriOS") || ua.contains("Chrome/") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        ""
    };
    if br.is_empty() {
        dev.to_string()
    } else {
        format!("{dev} · {br}")
    }
}

// /\bgzip\b/ trên Accept-Encoding.
pub(crate) fn wants_gzip(accept: &str) -> bool {
    let b = accept.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    accept.match_indices("gzip").any(|(i, _)| (i == 0 || !word(b[i - 1])) && (i + 4 == b.len() || !word(b[i + 4])))
}

pub(crate) fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses_are_accepted() {
        for a in [
            "10.0.0.1", "10.255.255.255", "127.0.0.1", "127.9.9.9", "192.168.0.1", "192.168.255.254", "172.16.0.1", "172.31.255.255",
            "169.254.10.20", "100.64.0.1", "100.127.255.255", "100.101.102.103", "::1", "fc00::1", "fd12:3456:789a::1", "fe80::1",
            "fe80::aede:48ff:fe00:1122%en0", "febf::1", "FE80::1", "::ffff:192.168.1.5", "::FFFF:10.1.2.3",
        ] {
            assert!(is_lan(a), "{a} should be private");
        }
    }

    #[test]
    fn everything_else_is_refused() {
        for a in [
            "", "8.8.8.8", "1.1.1.1", "172.15.255.255", "172.32.0.1", "192.167.1.1", "192.169.1.1", "100.63.255.255", "100.128.0.1",
            "11.0.0.1", "126.255.255.255", "128.0.0.1", "169.253.1.1", "203.0.113.7", "::ffff:8.8.8.8", "::ffff:203.0.113.7",
            "2001:4860:4860::8888", "2606:4700::1111", "::", "::2", "fec0::1", "ff02::1", "e80::1",
            // Dạng không phải IPv4 chuẩn: từ chối thay vì đoán.
            "10.0.0", "10.0.0.1.2", "10.0.0.256", "10.0.0.-1", "10..0.1", "10.0.0.1 ", " 10.0.0.1", "0x0a.0.0.1", "10.0.0.1e0", "localhost",
            "192.168.1.5:80",
        ] {
            assert!(!is_lan(a), "{a} should be refused");
        }
    }

    #[test]
    fn addresses_put_real_cards_first() {
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        let list = [
            s("utun4", "100.90.1.2"),
            s("bridge100", "192.168.64.1"),
            s("en0", "192.168.1.23"),
            s("tailscale0", "100.101.102.103"),
            s("en5", "169.254.7.7"),
            s("en7", "203.0.113.9"),
            s("vEthernet (WSL)", "172.20.0.1"),
            s("Wi-Fi", "10.0.0.8"),
            s("en0", "192.168.1.24"),
        ];
        let got: Vec<(String, String)> = rank_addresses(&list).into_iter().map(|a| (a.name, a.address)).collect();
        assert_eq!(
            got,
            vec![
                s("en0", "192.168.1.23"),
                s("en0", "192.168.1.24"),
                s("Wi-Fi", "10.0.0.8"),
                s("tailscale0", "100.101.102.103"),
                s("utun4", "100.90.1.2"),
                s("bridge100", "192.168.64.1"),
                s("vEthernet (WSL)", "172.20.0.1"),
            ]
        );
        // Chạy thật trên máy này: chỉ được ra IPv4 riêng, không loopback, không link-local.
        for a in addresses() {
            assert!(is_lan(&a.address) && !a.address.starts_with("127.") && !a.address.starts_with("169.254."), "{a:?}");
        }
    }

    #[test]
    fn bearer_follows_the_original_pattern() {
        assert_eq!(bearer("Bearer abc"), Some("abc"));
        assert_eq!(bearer("Bearer a_b.c~d+e/f=g-h"), Some("a_b.c~d+e/f=g-h"));
        assert_eq!(bearer(&format!("Bearer {}", "a".repeat(200))).map(str::len), Some(200));
        for bad in ["", "Bearer ", "bearer abc", "Bearer  abc", "Bearer abc ", "Bearer a b", "Bearer abc\n", "Basic abc", "Bearer é", "abc"] {
            assert_eq!(bearer(bad), None, "{bad:?}");
        }
        assert_eq!(bearer(&format!("Bearer {}", "a".repeat(201))), None);
    }

    #[test]
    fn secrets_compare_by_value() {
        assert!(same_secret("0123456789abcdef0123456789abcdef", "0123456789abcdef0123456789abcdef"));
        assert!(!same_secret("0123456789abcdef0123456789abcdef", "0123456789abcdef0123456789abcdee"));
        assert!(!same_secret("a", "aa"));
        assert!(!same_secret("", "a"));
    }

    #[test]
    fn tokens_are_128_bit_hex() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert!(is_token(&a) && is_token(&b));
        assert_ne!(a, b);
        assert!(!is_token("0123456789ABCDEF0123456789abcdef"));
        assert!(!is_token("0123456789abcdef0123456789abcde"));
        assert!(!is_token("0123456789abcdef0123456789abcdef0"));
    }

    #[test]
    fn user_agents_are_shortened() {
        assert_eq!(short_ua("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1"), "iPhone · Safari");
        assert_eq!(short_ua("Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Mobile Safari/537.36"), "Android · Chrome");
        assert_eq!(short_ua("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/126.0 Safari/537.36 Edg/126.0"), "Windows · Edge");
        assert_eq!(short_ua("Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:127.0) Gecko/20100101 Firefox/127.0"), "Mac · Firefox");
        assert_eq!(short_ua("curl/8.7.1"), "Device");
        assert_eq!(short_ua(""), "Device");
    }

    #[test]
    fn gzip_is_matched_as_a_word() {
        assert!(wants_gzip("gzip"));
        assert!(wants_gzip("br, gzip;q=0.8, deflate"));
        assert!(wants_gzip("x-gzip"));
        assert!(!wants_gzip("gzipped"));
        assert!(!wants_gzip("xgzip"));
        assert!(!wants_gzip("GZIP"));
        assert!(!wants_gzip("br"));
        assert!(!wants_gzip(""));
    }

    #[test]
    fn base64_matches_rfc_4648() {
        for (raw, want) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(raw.as_bytes()), want);
        }
    }
}
