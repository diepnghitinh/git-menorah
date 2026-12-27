// Link tới trang web cục bộ trong terminal: /abs/report.html, ~/x.html, ./out/x.html, out/x.html,
// file:///…/x.html, và đường dẫn trong dấu nháy (có dấu cách). Link http(s) để addon-web-links lo.
// Bấm vào thì `open(text, cwd)`: app tìm tệp (tương đối thì theo thư mục terminal mở ra), tệp trong
// repo / worktree mở bằng cửa sổ xem /git-view, tệp khác mở bằng trình duyệt của máy.
// Dùng chung cho canvas, tab Agents (app/index.html) và khay Terminal của tab Git (git.html, nạp
// qua /vendor/vnkey/termlinks.js) — không phụ thuộc gì ngoài xterm.
(() => {
  const STOP = '\\s\'"`<>()\\[\\]{}|,;';
  // Đoạn chữ không có ký tự dừng, kết thúc bằng .html / .htm, theo sau là hết dòng, ký tự dừng,
  // `:` (report.html:12), `!` `?` hay dấu chấm cuối câu.
  const BARE = new RegExp(`(?:file:\\/\\/)?[^${STOP}]*?\\.html?(?=$|[${STOP}:!?]|\\.(?:\\s|$))`, 'gi');
  const QUOTED = /(['"`])((?:file:\/\/)?[^'"`\n]*?\.html?)\1/gi;
  const MAX_ROWS = 24;   // dòng logic dài hơn (dòng gói lại) thì thôi, không quét

  // Có scheme (http://, vscode://…) mà không phải file:// → không phải tệp cục bộ.
  const foreign = (s) => s.includes('://') && !/^file:\/\//i.test(s);

  // Dòng logic chứa hàng `y` (0-based): ghép các hàng gói lại, nhớ ô của từng ký tự để đổi chỉ số
  // chuỗi → toạ độ ô (chữ rộng 2 ô, ký tự ghép nhiều code unit vẫn đúng).
  function logical(buf, y) {
    let top = y, bottom = y;
    while (top > 0 && buf.getLine(top)?.isWrapped) top--;
    while (buf.getLine(bottom + 1)?.isWrapped) bottom++;
    if (bottom - top >= MAX_ROWS) return null;
    const cell = buf.getNullCell();
    let text = '';
    const at = [];
    for (let row = top; row <= bottom; row++) {
      const line = buf.getLine(row);
      if (!line) break;
      for (let x = 0; x < line.length; x++) {
        line.getCell(x, cell);
        const w = cell.getWidth();
        if (!w) continue;   // nửa sau của chữ rộng
        const ch = cell.getChars() || ' ';
        for (let k = 0; k < ch.length; k++) at.push([x, row, w]);
        text += ch;
      }
    }
    return { text, at };
  }

  // Các đoạn [đầu, cuối) trong chuỗi là link tệp .html. Đoạn trong nháy trước, đoạn trần không chồng lên.
  function find(text) {
    const out = [];
    for (const m of text.matchAll(QUOTED)) {
      const s = m.index + 1, t = m[2].trim();
      if (t && !foreign(t)) out.push({ start: s, end: s + m[2].length, text: m[2] });
    }
    for (const m of text.matchAll(BARE)) {
      const start = m.index, end = start + m[0].length;
      if (/^\.html?$/i.test(m[0]) || foreign(m[0]) || out.some((o) => start < o.end && end > o.start)) continue;
      out.push({ start, end, text: m[0] });
    }
    return out;
  }

  function attach(term, { cwd = () => '', open }) {
    return term.registerLinkProvider({
      provideLinks(lineNo, done) {
        const y = lineNo - 1, buf = term.buffer.active;
        const ln = logical(buf, y);
        if (!ln || !/\.html?/i.test(ln.text)) return done(undefined);
        const links = [];
        for (const f of find(ln.text)) {
          const a = ln.at[f.start], b = ln.at[f.end - 1];
          if (!a || !b || b[1] < y || a[1] > y) continue;
          links.push({
            text: f.text,
            range: { start: { x: a[0] + 1, y: a[1] + 1 }, end: { x: b[0] + b[2], y: b[1] + 1 } },
            decorations: { underline: true, pointerCursor: true },
            activate: (e, text) => { if (e?.button === 0 || e?.button === undefined) open(text, cwd() || ''); },
          });
        }
        done(links.length ? links : undefined);
      },
    });
  }

  const api = { attach, find };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else window.TermLinks = api;
})();
