// Plugins (rail › Plugins): phần thêm, mỗi cái bật / tắt riêng và có tuỳ chọn của nó ngay trên thẻ.
// Bật là có hiệu lực ngay trong cả app — terminal, ô nhập, note và trang Git.
'use strict';

const Plugins = {
  bound: false,

  show() {
    // Nghe một lần: đổi cài đặt (ở đây, bằng ⌃⇧ hay chip VI / EN) thì vẽ lại khi trang đang mở.
    if (!this.bound) { this.bound = true; vnInput.listen(() => { if (!$('#view-plugins').hidden) this.show(); }); }
    vnInput.probe();
    const page = h('div.hub-page',
      h('header.hub-head', h('h1', 'Plugins'), h('p.muted', 'Optional add-ons and small tools. Turn one on and it works everywhere in Git Menorah.')),
      this.vnCard(),
      this.b64Card(),
    );
    const old = $('#view-plugins .hub-page');
    $('#view-plugins').replaceChildren(page);
    if (old) page.scrollTop = old.scrollTop;
  },

  // Gõ tiếng Việt (app/vnkey.js): Telex / VNI cho terminal, prompt của agent, note, chat và mọi ô nhập.
  vnCard() {
    const c = vnInput.cfg, keys = app.info.platform === 'darwin' ? '⌃⇧ (Control + Shift)' : 'Ctrl + Shift';
    const sw = h('input', { type: 'checkbox', checked: c.enabled, onchange: () => {
      vnInput.set({ enabled: sw.checked, on: true });
      toast(sw.checked ? `Vietnamese typing on — press ${keys} to switch between VI and EN` : 'Vietnamese typing off');
    } });
    const other = vnInput.system || 'Another Vietnamese keyboard', mine = c.method === 'vni' ? 'VNI' : 'Telex', now = c.on ? 'VI' : 'EN';
    const status = !c.enabled ? `Off — ${vnInput.system || 'your keyboard app'} types as usual everywhere.`
      : vnInput.mac && (vnInput.system || vnInput.foreign)
        ? `${other} is running. Terminals and the agent Chat box use the built-in ${mine} (${now} now) and block ${other} while one is focused; ${c.auto ? `text boxes leave typing to ${other}.` : `text boxes use the built-in too — switch ${other} to English so tone marks are not added twice.`}`
      : vnInput.system ? `${vnInput.system} is running on this computer${c.auto ? ' — the built-in typing stays off while it runs.' : '. Turn it off (or switch it to English) so the two do not add tone marks twice.'}`
      : vnInput.yielded() ? `Another Vietnamese keyboard is typing — the built-in typing paused. Press ${keys} to take over again.`
      : `No Vietnamese keyboard app found — Git Menorah types ${mine} itself (${now} now).`;
    const method = h('select', { onchange: () => vnInput.set({ method: method.value, on: true }) },
      [['telex', 'Telex — aa â · dd đ · s f r x j tones'], ['vni', 'VNI — 6 ^ · 7 ơ ư · 8 ă · 9 đ · 1–5 tones']]
        .map(([v, label]) => h('option', { value: v, selected: c.method === v }, label)));
    const check = (key, label) => h('label.check', h('input', { type: 'checkbox', checked: c[key], onchange: (e) => vnInput.set({ [key]: e.target.checked }) }), h('span', label));
    return h('section.hub-card.plugin-card',
      h('div.plugin-row',
        h('div.plugin-ico', icon('keyboard')),
        h('div.plugin-main',
          h('h2', 'Vietnamese typing'),
          h('p.muted', `Type Vietnamese with Telex or VNI without a keyboard app — in terminals, agent prompts, chat, notes and every text box, the Git tab included. Press ${keys}, or click VI / EN on a terminal's title bar, to switch between Vietnamese and English. Words that are not Vietnamese (push, sort, class…) stay as typed.`)),
        h('label.hub-switch', { title: c.enabled ? 'Turn off' : 'Turn on' }, sw, h('span.hub-slider'))),
      c.enabled && h('div.plugin-opts',
        h('label.field', h('span', 'Typing method'), method),
        check('auto', vnInput.mac
          ? 'In text boxes, leave typing to this computer\'s Vietnamese keyboard (GoTiengViet, OpenKey, EVKey, XKey…) when one runs. Terminals and the agent Chat box always use the built-in typing.'
          : 'Turn off when this computer already has a Vietnamese keyboard (UniKey, OpenKey, EVKey, GoTiengViet, XKey…)'),
        check('modern', 'Place tone marks the new way: hoà, thuỷ (instead of hòa, thủy)')),
      h('div.plugin-status', status),
    );
  },

  // Base64: mã hoá / giải mã văn bản (UTF-8). Thẻ dựng một lần rồi dùng lại — show() vẽ lại trang
  // mỗi khi đổi cài đặt gõ tiếng Việt, dựng mới thì mất nội dung đang gõ.
  b64Card() {
    if (this.b64El) return this.b64El;
    const input = h('textarea.b64-text', { spellcheck: false, placeholder: 'Paste text to encode, or Base64 to decode…' });
    const output = h('textarea.b64-text', { spellcheck: false, readOnly: true, placeholder: 'Result' });
    const urlSafe = h('input', { type: 'checkbox' });
    const status = h('div.b64-status.muted');
    const say = (msg, bad = false) => { status.textContent = msg; status.classList.toggle('bad', bad); };
    const run = (fn) => {
      try { const r = fn(input.value); output.value = r.text; say(r.note || ''); }
      catch (e) { output.value = ''; say(errText(e), true); }
    };
    const encode = () => run((v) => ({ text: b64.encode(v, urlSafe.checked), note: `${b64.size(v)} → ${b64.size(b64.encode(v, urlSafe.checked))}` }));
    const decode = () => run((v) => b64.decode(v));
    // ⌘/Ctrl+Enter trong ô nhập: mã hoá; thêm Shift: giải mã.
    input.addEventListener('keydown', (e) => {
      if (e.key !== 'Enter' || !(e.metaKey || e.ctrlKey)) return;
      e.preventDefault(); e.shiftKey ? decode() : encode();
    });
    const btn = (label, onclick, cls = '') => h(`button${cls}`, { onclick }, label);
    this.b64El = h('section.hub-card.plugin-card',
      h('div.plugin-row',
        h('div.plugin-ico', h('span.b64-mk', 'B64')),
        h('div.plugin-main',
          h('h2', 'Base64'),
          h('p.muted', 'Encode text to Base64 or decode Base64 back to text (UTF-8). Decoding accepts the URL-safe alphabet, line breaks and missing padding. ⌘/Ctrl+Enter encodes, add Shift to decode.'))),
      h('div.b64',
        h('label.field', h('span', 'Input'), input),
        h('div.b64-actions',
          btn('Encode', encode, '.primary'),
          btn('Decode', decode, '.primary'),
          btn('Swap', () => { if (!output.value) return; input.value = output.value; output.value = ''; say(''); input.focus(); }),
          btn('Clear', () => { input.value = output.value = ''; say(''); input.focus(); }, '.ghost'),
          h('label.check', urlSafe, h('span', 'URL-safe (- _ , no padding)'))),
        h('label.field', h('span', 'Output'), output),
        h('div.b64-actions',
          btn([icon('copy'), 'Copy output'], () => output.value && copyText(output.value, 'Output')),
          status)),
    );
    return this.b64El;
  },
};

// Base64 ⇄ UTF-8. btoa/atob chỉ nhận chuỗi byte, nên đi qua TextEncoder / TextDecoder.
const b64 = {
  size: (s) => { const n = new TextEncoder().encode(s).length; return n < 1024 ? `${n} B` : `${(n / 1024).toFixed(1)} KB`; },
  encode(text, urlSafe = false) {
    const bytes = new TextEncoder().encode(text);
    let bin = '';
    for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    const out = btoa(bin);
    return urlSafe ? out.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '') : out;
  },
  // → { text, note }: note báo khi kết quả không phải UTF-8 hợp lệ (dữ liệu nhị phân).
  decode(src) {
    let s = src.replace(/\s+/g, '').replace(/-/g, '+').replace(/_/g, '/');
    if (!s) return { text: '' };
    if (!/^[A-Za-z0-9+/]*={0,2}$/.test(s) || s.length % 4 === 1) throw new Error('Not valid Base64 — check for stray characters.');
    s = s.replace(/=+$/, '');
    s += '='.repeat((4 - (s.length % 4)) % 4);
    const bin = atob(s), bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0)), n = `${bytes.length} byte${bytes.length === 1 ? "" : "s"}`;
    try { return { text: new TextDecoder('utf-8', { fatal: true }).decode(bytes), note: `${n} decoded` }; }
    catch { return { text: new TextDecoder().decode(bytes), note: `${n} decoded — not UTF-8 text (binary data); unreadable bytes show as �.` }; }
  },
};
