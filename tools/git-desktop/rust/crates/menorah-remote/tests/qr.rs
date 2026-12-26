// So với bản gốc workspace/qr.cjs: các tệp trong tests/fixtures do tests/fixtures/gen-qr.cjs sinh ra
// bằng Node lúc viết test; ở đây chỉ đọc lại, không cần Node.
use menorah_remote::{qr_matrix, qr_svg, try_qr_svg};
use sha2::{Digest, Sha256};

#[test]
fn svg_is_identical_to_the_node_output() {
    let cases: [(&str, usize, &str); 6] = [
        ("http://192.168.1.23:4996/#t=0123456789abcdef0123456789abcdef", 4, include_str!("fixtures/qr_url.svg")),
        ("A", 4, include_str!("fixtures/qr_a.svg")),
        ("", 0, include_str!("fixtures/qr_empty_border0.svg")),
        ("Xin chào — GitMenorah ✓ 🕎", 2, include_str!("fixtures/qr_utf8_border2.svg")),
        (
            &("http://100.101.102.103:5005/#t=ffffffffffffffffffffffffffffffff".to_string() + &"&x=0123456789".repeat(6)),
            4,
            include_str!("fixtures/qr_v7.svg"),
        ),
        (&"z".repeat(213), 4, include_str!("fixtures/qr_v10_max.svg")),
    ];
    for (text, border, want) in cases {
        assert_eq!(qr_svg(text, border), want, "text {text:?} border {border}");
    }
}

// Mọi độ dài 0…213 byte (phiên bản 1–10): so sha256 của SVG với bản Node.
#[test]
fn every_length_matches_the_node_output() {
    let mut n = 0;
    for line in include_str!("fixtures/qr_sweep.txt").lines() {
        let mut it = line.split(' ');
        let (hex, border, want) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let bytes: Vec<u8> = if hex == "-" {
            Vec::new()
        } else {
            (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect()
        };
        let text = String::from_utf8(bytes).unwrap();
        let svg = qr_svg(&text, border.parse().unwrap());
        let got: String = Sha256::digest(svg.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(got, want, "length {}", text.len());
        n += 1;
    }
    assert_eq!(n, 214);
}

#[test]
fn too_long_is_an_error_with_the_same_message() {
    let text = "z".repeat(214);
    assert_eq!(try_qr_svg(&text, 4).unwrap_err(), "QR: text too long (214 bytes)");
    assert_eq!(qr_matrix(&text).unwrap_err(), "QR: text too long (214 bytes)");
    assert!(std::panic::catch_unwind(|| qr_svg(&"z".repeat(214), 4)).is_err());
}
