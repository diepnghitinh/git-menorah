// Client of /api/git/*. The rule of the Git page holds here too: a write goes dry run → dialog with
// the exact commands the server will run → second call carrying `expect` from the dry run. This module
// never builds a git command itself; what the dialog shows is what the server planned.
import { h, plural } from './dom.js';
import { openDialog } from './dialog.js';

export async function api(path, body) {
  const res = await fetch(path, body === undefined ? { headers: { accept: 'application/json' } } : {
    method: 'POST', headers: { 'content-type': 'application/json', 'x-dev-runner': '1' }, body: JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const err = new Error(data.error || `HTTP ${res.status}`);
    err.status = res.status;
    throw err;
  }
  return data;
}

export const qs = (o) => {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(o)) if (v !== undefined && v !== null) p.set(k, v);
  return p.toString();
};

// Steps as the lines of the command box: a "# <where>" comment whenever the place changes.
export function stepLines(steps) {
  const out = [];
  let where = null;
  for (const s of steps || []) {
    if ((s.where || null) !== where) { where = s.where || null; if (where) out.push({ note: `# in ${where}` }); }
    out.push({ cmd: s.cmd, code: s.code, out: s.out });
  }
  return out;
}

// The command box of a plan (dry run) or of a finished run (with exit codes and output).
export function cmdBox(steps, { result = false } = {}) {
  const box = h('div', { class: 'cmd', role: 'group', 'aria-label': 'Commands' });
  for (const l of stepLines(steps)) {
    if (l.note) { box.append(h('div', null, h('i', null, l.note))); continue; }
    const failed = result && l.code !== 0 && l.code !== undefined;
    box.append(h('div', { class: failed ? 'bad' : null }, result ? (failed ? '✗ ' : '✓ ') : '$ ', l.cmd));
    if (result && l.out) box.append(h('div', null, h('i', null, l.out)));
  }
  if (!box.firstChild) box.append(h('div', null, h('i', null, '# no git command')));
  return box;
}

// Body of a confirmation: block reason, or commands + warnings + the ack checkbox.
// → { nodes, ack: () => boolean, runnable }
export function planView(plan, { dir = '', onAck } = {}) {
  if (plan.block) return { nodes: [h('div', { class: 'blocked' }, 'Cannot run'), h('div', null, plan.block)], ack: () => false, runnable: false };
  const nodes = [];
  if (dir && !(plan.steps || []).some((s) => s.where)) nodes.push(h('div', { class: 'faint' }, 'Runs in ', h('span', { class: 'mono' }, dir)));
  nodes.push(cmdBox(plan.steps));
  // discard-hunk: the server sends back the patch it will reverse, so the user sees what is lost.
  if (plan.patch) nodes.push(h('div', { class: 'faint' }, 'This is removed from the working tree:'), h('pre', { class: 'pre' }, plan.patch));
  if (plan.warn?.length) nodes.push(h('ul', { class: 'warns' }, plan.warn.map((w) => h('li', null, w))));
  let box = null;
  if (plan.ack) {
    box = h('input', { type: 'checkbox', on: { change: () => onAck?.(box.checked) } });
    nodes.push(h('label', { class: 'row' }, box, h('span', null, plan.ack)));
  }
  return { nodes, ack: () => !box || box.checked, runnable: true };
}

// A reply to a real call that is a plan view, not a result: the server refused to run.
export const notRun = (res) => !res || ('dryRun' in res && !('ok' in res));

const DANGER =/^(discard|discard-hunk|remove-wt|archive-agent|delete-branch|abort|reset|stash-drop)/;

// createGit({ target, toast, onDone }) → { busy, plan, run, act }
//   target(): { repo, wt, dir? } of the worktree under review
export function createGit({ target, toast = () => {}, onDone = () => {} }) {
  let busy = false;
  const g = {
    get busy() { return busy; },

    // Dry run only. Throws on a request error; a blocked plan comes back as { block }.
    plan(op, extra = {}) {
      const t = target();
      return api('/api/git/run', { repo: t.repo, wt: t.wt || '', op, ...extra, dryRun: true });
    },

    // The real call. `plan` must be the dry run the user has just confirmed.
    // onProgress(text) gets the live step while the server works.
    async run(op, extra, plan, { ack = false, onProgress } = {}) {
      if (busy) throw new Error('Another git command is still running.');
      if (!plan || typeof plan.expect !== 'string' || plan.block) throw new Error('Missing confirmation step.');
      const t = target();
      const body = { repo: t.repo, wt: t.wt || '', op, ...extra, expect: plan.expect };
      if (plan.ack) body.ack = !!ack;
      busy = true;
      const timer = onProgress && setInterval(async () => {
        try {
          const p = (await api('/api/git/progress?' + qs({ repo: t.repo }))).running;
          if (p) onProgress(`${p.of > 1 ? `Step ${p.step}/${p.of} · ` : ''}${p.phase || p.cmd || 'Running'}${p.pct != null ? ` ${p.pct}%` : ''}`);
        } catch { /* progress is best effort */ }
      }, 500);
      try {
        const res = await api('/api/git/run', body);
        onDone(op, res);
        return res;
      } finally {
        clearInterval(timer);
        busy = false;
      }
    },

    // plan → confirmation dialog → run. Resolves with the run result, or null when the user cancelled
    // or the plan was blocked. opt: { title, okLabel, note (node shown above the commands), danger }
    async act(op, extra = {}, opt = {}) {
      if (busy) { toast('Another git command is still running.'); return null; }
      let plan;
      try { plan = await g.plan(op, extra); } catch (e) { toast(e.message); return null; }
      return new Promise((done) => {
        let result = null;
        const d = openDialog({ title: opt.title || plan.title || op, onClose: () => done(result), keys: { 'mod+enter': () => d.button('ok')?.click() } });
        const show = (p) => {
          const v = planView(p, { dir: target().dir, onAck: (on) => { const b = d.button('ok'); if (b) { b.disabled = !on; b.dataset.off = on ? '' : '1'; } } });
          d.setTitle(opt.title || p.title || op);
          d.setBody(opt.note || null, v.nodes);
          if (!v.runnable) return d.setButtons([{ label: 'Close', primary: true }]);
          const danger = opt.danger ?? DANGER.test(op);
          d.setButtons([
            { label: 'Cancel' },
            { id: 'ok', label: opt.okLabel || 'Run', kbd: '⌘↵', primary: !danger, danger, disabled: !!p.ack, run: async () => {
              d.busy(true);
              const lead = h('span', { class: 'lead faint' }, 'Running…');
              d.foot.prepend(lead);
              try {
                const res = await g.run(op, extra, p, { ack: v.ack(), onProgress: (t) => { lead.textContent = t; } });
                // Nothing ran (state changed between the two calls, ack missing…): the server answers
                // with a plan view carrying the reason in `block` instead of a result.
                if (notRun(res)) { d.busy(false); return show(res); }
                result = res;
                if (res.ok) return d.close();
                d.busy(false);
                showResult(d, res);
              } catch (e) {
                d.busy(false);
                lead.remove();
                toast(e.message);
              }
            } },
          ]);
        };
        show(plan);
      });
    },
  };
  return g;
}

// A run that failed: keep the dialog and show what each command printed.
export function showResult(d, res, extra = []) {
  d.setTitle(`${res.title || 'Command'} — ${res.ok ? 'done' : 'failed'}`);
  d.setBody(cmdBox(res.steps, { result: true }),
    res.conflictWt != null ? h('div', { class: 'blocked' }, `The merge stopped with conflicts in ${res.conflictWt || 'the main worktree'}. Open that worktree in the Git view to resolve them, then Continue or Abort there.`) : null,
    res.ok ? null : h('div', { class: 'faint' }, plural((res.steps || []).length, 'step'), ' ran. The full output is in Command history (Git view).'),
    extra);
  d.setButtons([{ label: 'Close', primary: true }]);
}
