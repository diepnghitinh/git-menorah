'use strict';
// Sinh fixture cho tests/qr.rs từ bản gốc workspace/qr.cjs (chỉ chạy lúc viết test, không cần lúc chạy test):
//   node tests/fixtures/gen-qr.cjs
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { qrSvg } = require(path.join(__dirname, '..', '..', '..', '..', '..', 'workspace', 'qr.cjs'));

const out = (name, text, opts) => fs.writeFileSync(path.join(__dirname, name), qrSvg(text, opts));
out('qr_url.svg', 'http://192.168.1.23:4996/#t=0123456789abcdef0123456789abcdef');
out('qr_a.svg', 'A');
out('qr_empty_border0.svg', '', { border: 0 });
out('qr_utf8_border2.svg', 'Xin chào — GitMenorah ✓ 🕎', { border: 2 });
out('qr_v7.svg', 'http://100.101.102.103:5005/#t=ffffffffffffffffffffffffffffffff' + '&x=0123456789'.repeat(6));
out('qr_v10_max.svg', 'z'.repeat(213));

// Quét mọi độ dài 0…213 byte (phiên bản 1–10, đủ 8 mặt nạ): chỉ lưu sha256 của SVG.
// Mỗi dòng: <hex của chuỗi vào> <border> <sha256 SVG>
let seed = 0x9e3779b9;
const rnd = () => { seed ^= seed << 13; seed >>>= 0; seed ^= seed >>> 17; seed ^= seed << 5; seed >>>= 0; return seed; };
const lines = [];
for (let n = 0; n <= 213; n++) {
  const bytes = Buffer.alloc(n);
  for (let i = 0; i < n; i++) bytes[i] = 0x20 + (rnd() % 95);   // ASCII in được: 1 byte = 1 ký tự
  const border = n % 5;
  const svg = qrSvg(bytes.toString('latin1'), { border });
  lines.push(`${bytes.toString('hex') || '-'} ${border} ${crypto.createHash('sha256').update(svg).digest('hex')}`);
}
fs.writeFileSync(path.join(__dirname, 'qr_sweep.txt'), lines.join('\n') + '\n');

let threw = '';
try { qrSvg('z'.repeat(214)); } catch (e) { threw = e.message; }
console.log('too long →', threw);
