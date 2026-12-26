// Giá Claude ($ / 1M token) — tính chi phí cục bộ.

use crate::usage::Usage;

/// [vào, ra, đọc cache] theo tên model. Ghi cache 5 phút = 1,25 × giá vào. Mẫu cụ thể đứng trước.
fn price(model: &str) -> Option<(f64, f64, f64)> {
    let has = |s: &str| model.contains(s);
    // `opus-(5|4-[5-9])`
    let opus_new = || {
        model.match_indices("opus-").any(|(i, m)| {
            let rest = &model.as_bytes()[i + m.len()..];
            match rest {
                [b'5', ..] => true,
                [b'4', b'-', d, ..] => (b'5'..=b'9').contains(d),
                _ => false,
            }
        })
    };
    Some(if has("fable-5-1") || has("mythos-5-1") {
        (10.0, 50.0, 0.25)
    } else if has("fable") || has("mythos") {
        (10.0, 50.0, 1.0)
    } else if has("opus-5-5") {
        (4.0, 20.0, 0.2)
    } else if opus_new() {
        (5.0, 25.0, 0.5)
    } else if has("opus") {
        (15.0, 75.0, 1.5)
    } else if has("sonnet-5") {
        (2.0, 10.0, 0.2)
    } else if has("sonnet") {
        (3.0, 15.0, 0.3)
    } else if has("haiku-5-5") {
        (0.1, 0.5, 0.01)
    } else if has("haiku-4") {
        (1.0, 5.0, 0.1)
    } else if has("haiku") {
        (0.8, 4.0, 0.08)
    } else {
        return None;
    })
}

/// Chi phí một lượt theo giá API. Model không phải `claude-…` (hoặc không có trong bảng) = 0.
pub fn claude_cost(model: &str, u: &Usage) -> f64 {
    // Tiền tố không phân biệt hoa thường, mẫu giá thì có (như bản Node).
    if !model.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("claude-")) {
        return 0.0;
    }
    match price(model) {
        Some((inp, out, read)) => {
            (u.input as f64 * inp + u.output as f64 * out + u.cache_read as f64 * read + u.cache_write as f64 * inp * 1.25) / 1e6
        }
        None => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(input: i64, output: i64, cache_read: i64, cache_write: i64) -> Usage {
        Usage { model: String::new(), input, output, cache_read, cache_write }
    }
    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn price_table_order() {
        let m = u(1_000_000, 0, 0, 0);
        assert!(close(claude_cost("claude-fable-5-1", &m), 10.0));
        assert!(close(claude_cost("claude-opus-5-5", &m), 4.0));
        assert!(close(claude_cost("claude-opus-5", &m), 5.0));
        assert!(close(claude_cost("claude-opus-4-7", &m), 5.0));
        assert!(close(claude_cost("claude-opus-4-1", &m), 15.0));
        assert!(close(claude_cost("claude-sonnet-5-5", &m), 2.0));
        assert!(close(claude_cost("claude-sonnet-4-5", &m), 3.0));
        assert!(close(claude_cost("claude-haiku-5-5", &m), 0.1));
        assert!(close(claude_cost("claude-haiku-4-5", &m), 1.0));
        assert!(close(claude_cost("claude-3-haiku", &m), 0.8));
    }

    #[test]
    fn cost_formula() {
        // 1000 vào, 2000 ra, 3000 đọc cache, 4000 ghi cache trên sonnet-5: (1000*2 + 2000*10 + 3000*0.2 + 4000*2*1.25) / 1e6
        assert!(close(claude_cost("claude-sonnet-5-5", &u(1000, 2000, 3000, 4000)), 0.0326));
        assert!(close(claude_cost("claude-fable-5-1", &u(0, 0, 1_000_000, 0)), 0.25));
        assert!(close(claude_cost("claude-mythos-5", &u(0, 0, 1_000_000, 0)), 1.0));
    }

    #[test]
    fn unknown_models_cost_nothing() {
        let m = u(1_000_000, 1_000_000, 0, 0);
        assert_eq!(claude_cost("gpt-5-mini", &m), 0.0);
        assert_eq!(claude_cost("", &m), 0.0);
        assert_eq!(claude_cost("claude-instant", &m), 0.0);
        assert_eq!(claude_cost("opus", &m), 0.0);
        assert!(close(claude_cost("Claude-opus-5-5", &m), 24.0));
    }
}
