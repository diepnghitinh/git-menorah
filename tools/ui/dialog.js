// Modal dialog, popup menu and keyboard map. No markup strings: callers pass nodes built with h().
import { h, add, clear } from './dom.js';

const stack = [];
export const dialogOpen = () => stack.length > 0;

const FOCUSABLE = 'button:not([disabled]), [href], input:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

// openDialog({ title, body, buttons, lead, onClose, keys, canDismiss }) → { el, body, foot, close, setTitle, setButtons, busy }
//   buttons: [{ label, kbd, primary, danger, run, id }]   run(dialog) may close it itself
//   keys:    { 'mod+enter': fn } extra shortcuts while this dialog is on top
//   lead:    node shown at the left of the footer (progress text, hints)
export function openDialog(opt) {
  const prev = document.activeElement;
  const title = h('h3', { id: 'dlg-t' + stack.length }), body = h('div', { class: 'in' }), foot = h('div', { class: 'ft' });
  const dlg = h('div', { class: 'dlg', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': title.id }, title, body, foot);
  const ov = h('div', { class: 'ov' }, dlg);
  let closed = false, busy = false;
  const d = {
    el: dlg, body, foot, keys: opt.keys || {},
    get closed() { return closed; },
    close(result) {
      if (closed) return;
      closed = true;
      stack.splice(stack.indexOf(d), 1);
      ov.remove();
      if (prev && prev.isConnected) prev.focus?.();
      opt.onClose?.(result);
    },
    // Escape and a click outside go through here: a dialog with unsaved input may say no.
    dismiss() { if (!busy && (!opt.canDismiss || opt.canDismiss(d))) d.close(); },
    setTitle(t) { title.textContent = t; },
    setBody(...kids) { add(clear(body), kids); },
    setButtons(buttons, lead) {
      clear(foot);
      if (lead) foot.append(h('span', { class: 'lead faint' }, lead));
      for (const b of buttons || []) {
        if (!b) continue;
        const el = h('button', { class: b.primary ? 'primary' : b.danger ? 'danger' : null, disabled: !!b.disabled, title: b.title, on: { click: () => { if (!busy) b.run ? b.run(d) : d.close(); } } },
          b.label, b.kbd ? h('span', { class: 'kbd' }, b.kbd) : null);
        if (b.id) el.dataset.id = b.id;
        if (b.disabled) el.dataset.off = '1';
        foot.append(el);
      }
    },
    // While a command runs the dialog cannot be dismissed and its buttons do nothing.
    busy(on) { busy = on; dlg.setAttribute('aria-busy', on ? 'true' : 'false'); for (const b of foot.querySelectorAll('button')) b.disabled = on || b.dataset.off === '1'; },
    button(id) { return foot.querySelector(`button[data-id="${id}"]`); },
    get isBusy() { return busy; },
  };
  d.setTitle(opt.title || '');
  if (opt.body) d.setBody(opt.body);
  d.setButtons(opt.buttons, opt.lead);
  ov.addEventListener('mousedown', (e) => { if (e.target === ov) d.dismiss(); });
  dlg.addEventListener('keydown', (e) => {
    if (e.key !== 'Tab') return;
    const f = [...dlg.querySelectorAll(FOCUSABLE)].filter((x) => x.offsetParent !== null);
    if (!f.length) return;
    const first = f[0], last = f[f.length - 1];
    if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
    else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
  });
  document.body.append(ov);
  stack.push(d);
  (dlg.querySelector('[autofocus]') || foot.querySelector('button.primary, button.danger') || dlg.querySelector(FOCUSABLE))?.focus();
  return d;
}

// Popup menu under `anchor`. items: [{ label, sub, on, danger, run } | { head: 'Turns' } | null]
let menuEl = null;
export function closeMenu() { menuEl?.remove(); menuEl = null; }
export function openMenu(anchor, items) {
  closeMenu();
  const el = menuEl = h('div', { class: 'menu', role: 'menu' });
  for (const it of items) {
    if (!it) continue;
    if (it.head) { el.append(h('div', { class: 'mh' }, it.head)); continue; }
    el.append(h('button', { role: 'menuitem', class: (it.on ? 'on ' : '') + (it.danger ? 'danger-t' : ''), disabled: !!it.disabled, title: it.title, on: { click: () => { closeMenu(); it.run?.(); } } },
      h('span', null, it.label), it.sub ? h('span', { class: 'sub' }, it.sub) : null));
  }
  document.body.append(el);
  const r = anchor.getBoundingClientRect(), w = el.offsetWidth, hh = el.offsetHeight;
  el.style.left = Math.max(6, Math.min(r.left, innerWidth - w - 6)) + 'px';
  el.style.top = (r.bottom + hh + 6 > innerHeight && r.top - hh - 4 > 0 ? r.top - hh - 4 : r.bottom + 4) + 'px';
  el.querySelector('button:not([disabled])')?.focus();
  el.addEventListener('keydown', (e) => {
    const bs = [...el.querySelectorAll('button:not([disabled])')], i = bs.indexOf(document.activeElement);
    if (e.key === 'ArrowDown') { e.preventDefault(); bs[(i + 1) % bs.length]?.focus(); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); bs[(i - 1 + bs.length) % bs.length]?.focus(); }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeMenu(); anchor.focus?.(); }
  });
  return el;
}
document.addEventListener('mousedown', (e) => { if (menuEl && !menuEl.contains(e.target)) closeMenu(); }, true);
addEventListener('blur', closeMenu);
addEventListener('resize', closeMenu);

// 'mod+shift+enter' · 'j' · '?' · 'escape'. mod = ⌘ on macOS, Ctrl elsewhere (either is accepted).
export function keyId(e) {
  const k = e.key.toLowerCase();
  return (e.metaKey || e.ctrlKey ? 'mod+' : '') + (e.altKey ? 'alt+' : '') + (e.shiftKey && e.key.length > 1 ? 'shift+' : '') + k;
}
const typing = (t) => t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT' || t.isContentEditable);

// Page shortcuts. Single keys only fire outside inputs and with no dialog open; combos with mod fire
// anywhere. The top dialog gets Escape and its own `keys` first.
export function bindKeys(map) {
  document.addEventListener('keydown', (e) => {
    if (e.isComposing || e.defaultPrevented) return;
    const id = keyId(e), top = stack[stack.length - 1];
    if (top) {
      if (id === 'escape') { top.dismiss(); e.preventDefault(); return; }
      const fn = top.keys[id];
      if (fn && !top.isBusy) { e.preventDefault(); fn(top); }
      return;
    }
    if (menuEl) return;
    const single = !id.includes('mod+') && !id.includes('alt+');
    if (single && typing(e.target) && id !== 'escape') return;
    const fn = map[id];
    if (fn) { if (fn(e) !== false) e.preventDefault(); }
  });
}
