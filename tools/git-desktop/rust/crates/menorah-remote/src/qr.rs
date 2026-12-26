// Mã QR không phụ thuộc thư viện: chế độ byte, sửa lỗi mức M, phiên bản 1–10 (tối đa 213 byte,
// dư cho một URL LAN). Dùng cho hộp "Remote access": máy khác quét mã để mở app qua trình duyệt.
// Làm theo đặc tả ISO/IEC 18004; bảng khối sửa lỗi chỉ chép phần mức M của phiên bản 1–10.
// Port từng hàm của workspace/qr.cjs — cùng đầu vào phải ra đúng cùng chuỗi SVG (tests/qr.rs).

// Mức M, phiên bản 1..10 (chỉ số 0 để trống cho dễ đọc).
const ECC_PER_BLOCK: [usize; 11] = [0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26];
const NUM_BLOCKS: [usize; 11] = [0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5];
const FORMAT_BITS_M: u32 = 0; // 2 bit báo mức sửa lỗi: L=1 M=0 Q=3 H=2
const MAX_VERSION: usize = 10;

// Số ô dữ liệu thô (sau khi trừ các mẫu định vị, căn chỉnh, thời gian, thông tin định dạng).
fn raw_data_modules(ver: usize) -> usize {
    let mut n = (16 * ver + 128) * ver + 64;
    if ver >= 2 {
        let a = ver / 7 + 2;
        n -= (25 * a - 10) * a - 55;
        if ver >= 7 {
            n -= 36;
        }
    }
    n
}

fn data_codewords(ver: usize) -> usize {
    raw_data_modules(ver) / 8 - ECC_PER_BLOCK[ver] * NUM_BLOCKS[ver]
}

fn align_positions(ver: usize) -> Vec<usize> {
    if ver == 1 {
        return Vec::new();
    }
    let n = ver / 7 + 2;
    let step = (ver * 4 + 4).div_ceil(n * 2 - 2) * 2;
    let mut out = vec![6];
    let mut pos = ver * 4 + 10;
    while out.len() < n {
        out.insert(1, pos);
        pos -= step;
    }
    out
}

// --- Reed–Solomon trên GF(256), đa thức 0x11D ---
fn gf_mul(x: u8, y: u8) -> u8 {
    let (x, y) = (x as u32, y as u32);
    let mut z: u32 = 0;
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x11d);
        z ^= ((y >> i) & 1) * x;
    }
    z as u8
}

fn rs_divisor(degree: usize) -> Vec<u8> {
    let mut out = vec![0u8; degree];
    out[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            out[j] = gf_mul(out[j], root);
            if j + 1 < degree {
                out[j] ^= out[j + 1];
            }
        }
        root = gf_mul(root, 2);
    }
    out
}

fn rs_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; divisor.len()];
    for &b in data {
        let factor = b ^ out.remove(0);
        out.push(0);
        for (o, &c) in out.iter_mut().zip(divisor) {
            *o ^= gf_mul(c, factor);
        }
    }
    out
}

// Chia dữ liệu thành khối, thêm mã sửa lỗi cho từng khối rồi xen kẽ byte giữa các khối.
fn add_ecc(data: &[u8], ver: usize) -> Vec<u8> {
    let blocks = NUM_BLOCKS[ver];
    let ecc_len = ECC_PER_BLOCK[ver];
    let raw = raw_data_modules(ver) / 8;
    let short_blocks = blocks - (raw % blocks);
    let short_len = raw / blocks;
    let div = rs_divisor(ecc_len);
    let mut parts: Vec<Vec<u8>> = Vec::with_capacity(blocks);
    let mut k = 0;
    for i in 0..blocks {
        let len = short_len - ecc_len + usize::from(i >= short_blocks);
        let mut dat = data[k..k + len].to_vec();
        k += len;
        let ecc = rs_remainder(&dat, &div);
        if i < short_blocks {
            dat.push(0); // đệm cho khối ngắn bằng khối dài, bỏ đi lúc xen kẽ
        }
        dat.extend_from_slice(&ecc);
        parts.push(dat);
    }
    let mut out = Vec::with_capacity(raw);
    for i in 0..parts[0].len() {
        for (j, b) in parts.iter().enumerate() {
            if i != short_len - ecc_len || j >= short_blocks {
                out.push(b[i]);
            }
        }
    }
    out
}

fn put(bits: &mut Vec<u8>, v: usize, n: usize) {
    for i in (0..n).rev() {
        bits.push(((v >> i) & 1) as u8);
    }
}

fn encode_data(bytes: &[u8]) -> Result<(usize, Vec<u8>), String> {
    let mut ver = 1;
    loop {
        if ver > MAX_VERSION {
            return Err(format!("QR: text too long ({} bytes)", bytes.len()));
        }
        if 4 + (if ver < 10 { 8 } else { 16 }) + bytes.len() * 8 <= data_codewords(ver) * 8 {
            break;
        }
        ver += 1;
    }
    let mut bits: Vec<u8> = Vec::new();
    put(&mut bits, 0x4, 4); // chế độ byte
    put(&mut bits, bytes.len(), if ver < 10 { 8 } else { 16 });
    for &b in bytes {
        put(&mut bits, b as usize, 8);
    }
    let cap = data_codewords(ver) * 8;
    let end = (cap - bits.len()).min(4);
    put(&mut bits, 0, end);
    let fill = (8 - (bits.len() % 8)) % 8;
    put(&mut bits, 0, fill);
    let mut pad = 0xec;
    while bits.len() < cap {
        put(&mut bits, pad, 8);
        pad ^= 0xec ^ 0x11;
    }
    let mut out = vec![0u8; bits.len() / 8];
    for (i, &b) in bits.iter().enumerate() {
        out[i >> 3] |= b << (7 - (i & 7));
    }
    Ok((ver, add_ecc(&out, ver)))
}

// --- Vẽ ma trận ---
struct Grid {
    size: usize,
    module: Vec<Vec<bool>>,
    func: Vec<Vec<bool>>, // ô chức năng: không chứa dữ liệu, không bị mặt nạ lật
}

impl Grid {
    fn set(&mut self, x: usize, y: usize, dark: bool) {
        self.module[y][x] = dark;
        self.func[y][x] = true;
    }

    fn finder(&mut self, cx: isize, cy: isize) {
        let size = self.size as isize;
        for dy in -4..=4isize {
            for dx in -4..=4isize {
                let (x, y) = (cx + dx, cy + dy);
                let d = dx.abs().max(dy.abs());
                if x >= 0 && x < size && y >= 0 && y < size {
                    self.set(x as usize, y as usize, d != 2 && d != 4);
                }
            }
        }
    }

    fn align(&mut self, cx: usize, cy: usize) {
        for dy in -2..=2isize {
            for dx in -2..=2isize {
                self.set((cx as isize + dx) as usize, (cy as isize + dy) as usize, dx.abs().max(dy.abs()) != 1);
            }
        }
    }

    fn format_bits(&mut self, mask: u32) {
        let size = self.size;
        let data = (FORMAT_BITS_M << 3) | mask;
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * 0x537);
        }
        let bits = ((data << 10) | rem) ^ 0x5412;
        let bit = |i: usize| (bits >> i) & 1 != 0;
        for i in 0..=5 {
            self.set(8, i, bit(i));
        }
        self.set(8, 7, bit(6));
        self.set(8, 8, bit(7));
        self.set(7, 8, bit(8));
        for i in 9..15 {
            self.set(14 - i, 8, bit(i));
        }
        for i in 0..8 {
            self.set(size - 1 - i, 8, bit(i));
        }
        for i in 8..15 {
            self.set(8, size - 15 + i, bit(i));
        }
        self.set(8, size - 8, true); // ô tối cố định
    }

    fn apply_mask(&mut self, m: u32) {
        for y in 0..self.size {
            for x in 0..self.size {
                let flip = match m {
                    0 => (x + y) % 2 == 0,
                    1 => y % 2 == 0,
                    2 => x % 3 == 0,
                    3 => (x + y) % 3 == 0,
                    4 => (x / 3 + y / 2) % 2 == 0,
                    5 => (x * y) % 2 + (x * y) % 3 == 0,
                    6 => ((x * y) % 2 + (x * y) % 3) % 2 == 0,
                    _ => ((x + y) % 2 + (x * y) % 3) % 2 == 0,
                };
                if !self.func[y][x] && flip {
                    self.module[y][x] = !self.module[y][x];
                }
            }
        }
    }

    // Chấm điểm phạt theo đặc tả: chuỗi cùng màu, ô vuông 2×2, mẫu giống định vị, lệch tỉ lệ tối/sáng.
    fn penalty(&self) -> i64 {
        let size = self.size;
        let mut score: i64 = 0;
        for y in 0..size {
            score += self.line_penalty(|x| self.module[y][x]);
        }
        for x in 0..size {
            score += self.line_penalty(|y| self.module[y][x]);
        }
        for y in 0..size - 1 {
            for x in 0..size - 1 {
                let c = self.module[y][x];
                if c == self.module[y][x + 1] && c == self.module[y + 1][x] && c == self.module[y + 1][x + 1] {
                    score += 3;
                }
            }
        }
        let dark = self.module.iter().flatten().filter(|&&c| c).count() as i64;
        let total = (size * size) as i64;
        let off = (dark * 20 - total * 10).abs();
        // Math.ceil(off / total) - 1; đúng 50% tối thì ra -1 (trừ 10 điểm) y như bản gốc.
        score += ((off + total - 1) / total - 1) * 10;
        score
    }

    fn line_penalty(&self, get: impl Fn(usize) -> bool) -> i64 {
        let size = self.size;
        let mut score: i64 = 0;
        let mut h = [0usize; 7];
        let history = |run: usize, h: &mut [usize; 7]| {
            let run = if h[0] == 0 { run + size } else { run };
            h.copy_within(0..6, 1);
            h[0] = run;
        };
        let patterns = |h: &[usize; 7]| -> i64 {
            let n = h[1];
            let core = n > 0 && h[2] == n && h[3] == n * 3 && h[4] == n && h[5] == n;
            i64::from(core && h[0] >= n * 4 && h[6] >= n) + i64::from(core && h[6] >= n * 4 && h[0] >= n)
        };
        let mut color = false;
        let mut run = 0usize;
        for i in 0..size {
            if get(i) == color {
                run += 1;
                if run == 5 {
                    score += 3;
                } else if run > 5 {
                    score += 1;
                }
            } else {
                history(run, &mut h);
                if !color {
                    score += patterns(&h) * 40;
                }
                color = get(i);
                run = 1;
            }
        }
        if color {
            history(run, &mut h);
            run = 0;
        }
        run += size;
        history(run, &mut h);
        score + patterns(&h) * 40
    }
}

fn build_matrix(ver: usize, codewords: &[u8]) -> Vec<Vec<bool>> {
    let size = ver * 4 + 17;
    let mut g = Grid { size, module: vec![vec![false; size]; size], func: vec![vec![false; size]; size] };

    for i in 0..size {
        g.set(6, i, i % 2 == 0);
        g.set(i, 6, i % 2 == 0);
    }
    let far = size as isize - 4;
    g.finder(3, 3);
    g.finder(far, 3);
    g.finder(3, far);
    let pos = align_positions(ver);
    for (i, &px) in pos.iter().enumerate() {
        for (j, &py) in pos.iter().enumerate() {
            let corner = (i == 0 && j == 0) || (i == 0 && j == pos.len() - 1) || (i == pos.len() - 1 && j == 0);
            if !corner {
                g.align(px, py);
            }
        }
    }
    g.format_bits(0); // tạm, ghi đè sau khi chọn mặt nạ
    if ver >= 7 {
        let mut rem = ver as u32;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1f25);
        }
        let bits = ((ver as u32) << 12) | rem;
        for i in 0..18 {
            let dark = (bits >> i) & 1 != 0;
            let (a, b) = (size - 11 + (i % 3), i / 3);
            g.set(a, b, dark);
            g.set(b, a, dark);
        }
    }

    // Rải từng bit dữ liệu theo đường zigzag, hai cột một lượt, từ phải sang trái.
    let mut k = 0usize;
    let mut right = size as isize - 1;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for vert in 0..size {
            for j in 0..2 {
                let x = (right - j) as usize;
                let y = if (right + 1) & 2 == 0 { size - 1 - vert } else { vert };
                if !g.func[y][x] && k < codewords.len() * 8 {
                    g.module[y][x] = (codewords[k >> 3] >> (7 - (k & 7))) & 1 != 0;
                    k += 1;
                }
            }
        }
        right -= 2;
    }

    let (mut best, mut best_score) = (0u32, i64::MAX);
    for m in 0..8 {
        g.apply_mask(m);
        g.format_bits(m);
        let p = g.penalty();
        if p < best_score {
            best = m;
            best_score = p;
        }
        g.apply_mask(m); // XOR lần nữa = gỡ mặt nạ
    }
    g.apply_mask(best);
    g.format_bits(best);
    g.module
}

/// Ma trận ô (true = tối) của một chuỗi. Lỗi khi chuỗi dài hơn 213 byte UTF-8 — cùng câu
/// `QR: text too long (N bytes)` mà bản JS ném ra.
pub fn qr_matrix(text: &str) -> Result<Vec<Vec<bool>>, String> {
    let (ver, codewords) = encode_data(text.as_bytes())?;
    Ok(build_matrix(ver, &codewords))
}

/// SVG một đường duy nhất: nền trắng + vùng yên tĩnh `border` ô (mặc định của bản JS là 4) để máy
/// quét nhận ra cả khi app đang ở chế độ tối.
pub fn try_qr_svg(text: &str, border: usize) -> Result<String, String> {
    use std::fmt::Write;
    let m = qr_matrix(text)?;
    let n = m.len() + border * 2;
    let mut d = String::new();
    for (y, row) in m.iter().enumerate() {
        for (x, &dark) in row.iter().enumerate() {
            if dark {
                let _ = write!(d, "M{},{}h1v1h-1z", x + border, y + border);
            }
        }
    }
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {n} {n}" shape-rendering="crispEdges"><rect width="{n}" height="{n}" fill="#fff"/><path d="{d}" fill="#000"/></svg>"##
    ))
}

/// Như `qrSvg(text, { border })` của bản JS, kể cả chỗ ném lỗi: chuỗi dài hơn 213 byte thì panic.
/// Chuỗi không kiểm soát được độ dài thì gọi [`try_qr_svg`].
pub fn qr_svg(text: &str, border: usize) -> String {
    match try_qr_svg(text, border) {
        Ok(svg) => svg,
        Err(e) => panic!("{e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_table_matches_the_spec() {
        // Số codeword dữ liệu mức M của phiên bản 1–10 theo ISO/IEC 18004.
        let want = [16, 28, 44, 64, 86, 108, 124, 154, 182, 216];
        for (i, &w) in want.iter().enumerate() {
            assert_eq!(data_codewords(i + 1), w, "version {}", i + 1);
        }
        assert_eq!(align_positions(1), Vec::<usize>::new());
        assert_eq!(align_positions(2), vec![6, 18]);
        assert_eq!(align_positions(7), vec![6, 22, 38]);
        assert_eq!(align_positions(10), vec![6, 28, 50]);
    }

    #[test]
    fn size_follows_the_version() {
        assert_eq!(qr_matrix("A").unwrap().len(), 21);
        assert_eq!(qr_matrix(&"z".repeat(213)).unwrap().len(), 57);
        assert_eq!(qr_matrix(&"z".repeat(214)).unwrap_err(), "QR: text too long (214 bytes)");
    }
}
