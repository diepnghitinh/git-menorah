// Picker menu of the canvas bar (project switcher, + new tab): one search box on top, a list that
// scrolls inside the window, and actions pinned at the bottom.
'use strict';

// Folder holding `path`, short enough to tell two rows apart: its last two parts (full path in the title).
function parentHint(path, home) {
  const dir = path.replace(home, '~').split(/[\\/]/).slice(0, -1);
  return dir.slice(-2).filter(Boolean).join('/');
}

// Repositories → picker rows: a group holding several becomes one folded row, a single one stays a plain row.
function repoRows(repos, home, act) {
  const groups = new Map();
  for (const r of repos) {
    const k = r.group || r.path;
    if (!groups.has(k)) groups.set(k, []);
    groups.get(k).push(r);
  }
  const row = (r, hint) => ({ id: r.path, icon: 'branch', name: r.name, hint, title: r.path, q: `${r.groupName || ''} ${r.path}`, act: () => act(r) });
  return [...groups].map(([k, l]) => (l.length === 1
    ? row(l[0], parentHint(l[0].path, home))
    : { id: `group:${k}`, name: l[0].groupName || k, title: l[0].groupPath, rows: l.map((r) => row(r, l[0].groupName)) }));
}

// Opens `m` under `btn`; a second call while it is open closes it (returns null).
// sections: [{ title, rows, note }] · row: { id, icon, name, hint, title, q, on, act, remove } or a group { id, name, rows }.
// actions: [{ icon, label, act }]. Returns { update(sections) } for lists that arrive later.
function openPicker(m, btn, { label, placeholder, sections, actions }) {
  if (!m.hidden) { m.hidden = true; return null; }
  const token = m.pickerToken = {};
  const open = new Set();
  let shown = [], cur = 0;

  const input = h('input', { type: 'text', placeholder, spellcheck: 'false', autocomplete: 'off', dataset: { novn: '' },
    role: 'combobox', 'aria-label': label, 'aria-expanded': 'true', 'aria-controls': `${m.id}-list` });
  const list = h('div.pick-list', { id: `${m.id}-list`, role: 'listbox', 'aria-label': label });
  const run = (fn) => { m.hidden = true; fn(); };

  const mark = (i, scroll = true) => {
    shown[cur]?.el.classList.remove('cur');
    cur = Math.max(0, Math.min(i, shown.length - 1));
    const el = shown[cur]?.el;
    if (!el) return input.removeAttribute('aria-activedescendant');
    el.classList.add('cur');
    input.setAttribute('aria-activedescendant', el.id);
    if (scroll) el.scrollIntoView({ block: 'nearest' });
  };
  const toggle = (g, want = !open.has(g.id)) => { want ? open.add(g.id) : open.delete(g.id); render(g.id); };
  const pick = (r) => (r.rows ? toggle(r) : run(r.act));

  const rowEl = (r, { nested = false } = {}) => {
    const i = shown.length;
    const el = h(`div.pick-row${r.on ? '.on' : ''}${nested ? '.nested' : ''}`, { id: `${m.id}-r${i}`, role: 'option', title: r.title,
      'aria-selected': String(!!r.on), 'aria-expanded': r.rows ? String(open.has(r.id)) : null,
      // stopPropagation: unfolding redraws the list, and app.js closes a menu when the clicked element is no longer in it.
      onclick: (e) => { e.stopPropagation(); pick(r); }, onmousemove: () => { if (cur !== i) mark(i, false); } },
      r.rows ? icon('chev', open.has(r.id) ? 'pick-chev open' : 'pick-chev') : icon(r.on ? 'check' : r.icon),
      h('span.pick-name', r.name),
      nested ? null : h('span.pick-hint', r.rows ? `${r.rows.length} repositories` : r.hint),
      r.remove ? h('button.pick-x', { type: 'button', tabindex: '-1', title: 'Remove from list', 'aria-label': `Remove ${r.name} from list`,
        onclick: (e) => { e.stopPropagation(); run(r.remove); } }, icon('close')) : null);
    shown.push({ r, el });
    return el;
  };

  // keep: id of the row that stays highlighted; otherwise the best match, or the open project.
  function render(keep) {
    const words = input.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const rank = (r) => {
      const n = r.name.toLowerCase(), all = `${n} ${(r.q || r.title || '').toLowerCase()}`;
      if (!words.every((w) => all.includes(w))) return -1;
      return n.startsWith(words[0]) ? 0 : words.every((w) => n.includes(w)) ? 1 : 2;
    };
    shown = []; cur = 0;
    const out = [];
    for (const s of sections) {
      let els;
      if (words.length) {
        els = s.rows.flatMap((r) => r.rows || [r]).map((r) => [rank(r), r]).filter(([k]) => k >= 0)
          .sort((a, b) => a[0] - b[0]).map(([, r]) => rowEl(r));
      } else {
        els = s.rows.flatMap((r) => [rowEl(r), ...(r.rows && open.has(r.id) ? r.rows.map((x) => rowEl(x, { nested: true })) : [])]);
        if (s.note) els.push(h('div.pick-note', s.note));
      }
      if (els.length) out.push(h('div', { role: 'group', 'aria-label': s.title }, h('div.menu-hd', s.title), els));
    }
    if (!out.length) out.push(h('div.pick-note', words.length ? `No match for “${input.value.trim()}”` : 'Nothing here yet'));
    const top = list.scrollTop;
    list.replaceChildren(...out);
    list.scrollTop = keep || !words.length ? top : 0;
    const at = keep ? shown.findIndex((x) => x.r.id === keep) : words.length ? 0 : shown.findIndex((x) => x.r.on);
    mark(Math.max(0, at));
  }

  input.addEventListener('input', () => { list.scrollTop = 0; render(); });
  m.onkeydown = (e) => {
    if (e.isComposing) return;
    if (e.key === 'Escape') { m.hidden = true; btn.focus(); }
    else if (e.target !== input) return;   // Tab moved on to the actions: they are plain buttons
    else if (e.key === 'ArrowDown') mark((cur + 1) % (shown.length || 1));
    else if (e.key === 'ArrowUp') mark((cur + shown.length - 1) % (shown.length || 1));
    else if (e.key === 'Enter') { if (shown[cur]) pick(shown[cur].r); }
    else if (e.key === 'ArrowRight' && !input.value && shown[cur]?.r.rows) toggle(shown[cur].r, true);
    else if (e.key === 'ArrowLeft' && !input.value && shown[cur]?.r.rows) toggle(shown[cur].r, false);
    else return;
    e.preventDefault(); e.stopPropagation();
  };

  m.classList.add('picker');
  m.replaceChildren(h('div.pick-search', input), list,
    h('div.pick-foot', actions.map((a) => h('button.menu-item', { type: 'button', onclick: () => run(a.act) }, icon(a.icon), h('span.grow', a.label)))));
  const r = btn.getBoundingClientRect();
  m.hidden = false;
  m.style.setProperty('--pick-top', `${r.bottom + 6}px`);
  m.style.left = `${Math.max(8, Math.min(r.left, innerWidth - m.offsetWidth - 8))}px`;
  render();
  input.focus();
  return { update(next) { if (m.hidden || m.pickerToken !== token) return; sections = next; render(shown[cur]?.r.id); } };
}
