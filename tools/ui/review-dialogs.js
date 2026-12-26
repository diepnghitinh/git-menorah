// Dialogs of the Review page: Send back preview, Approve & merge, the small file editor, the shortcut
// sheet. `x` is the page context: { S, git, shell, save, flush, refresh, agentId(), base(), counts(),
// notePushed(res), archived(), sending(text) }.
import { h, add, clear, plural, copy, toast, debounce } from './dom.js';
import { openDialog } from './dialog.js';
import { api, qs, planView, notRun, showResult, cmdBox } from './git-client.js';
import { buildFeedback } from './feedback.js';
import { draftsInOrder } from './review-data.js';

// ── Message preview ─────────────────────────────────────────────────────────────────────────────
// Shows the exact text that goes to the agent; the user may edit it. In the app the text is handed to
// the shell (only the shell may write into the session); alone in a browser it is copied instead.
// onSent(text) runs after the message has left.
function previewMessage(x, { title, text, hint, record, onSent }) {
  const agentId = x.agentId(), viaShell = x.shell.connected && !!agentId;
  const pre = h('pre', { class: 'pre', tabindex: '0' }, text);
  const ta = h('textarea', { class: 'pre', 'aria-label': 'Message to the agent', spellcheck: 'false' });
  let editing = false;
  const body = () => (editing ? ta.value : text);
  const d = openDialog({
    title,
    keys: { 'mod+enter': () => d.button('send')?.click() },
    canDismiss: () => !editing || ta.value === text || (toast('The message has edits — press Cancel to drop them.'), false),
  });
  const send = async () => {
    const msg = body().trim();
    if (!msg) return toast('The message is empty.');
    d.busy(true);
    try {
      // Copy first: when it fails nothing has been recorded yet. In the app the record goes first, so
      // the review mark is taken before the agent can touch a file.
      if (!viaShell && !(await copy(msg))) throw new Error('Could not copy the message — select it and copy by hand.');
      const warn = record ? await record() : '';
      if (viaShell) { x.shell.send('send', { agentId, text: msg }); x.sending?.(msg); }
      d.close();
      toast((viaShell ? 'Sent to the agent.' : 'Message copied — paste it into the agent’s chat.') + (warn ? ' ' + warn : ''));
      await onSent?.(msg);
    } catch (e) {
      d.busy(false);
      toast(e.message);
    }
  };
  const draw = () => {
    d.setBody(editing ? ta : pre, h('div', { class: 'hint' }, hint,
      viaShell ? null : h('span', { class: 'faint' }, ' This page is not connected to an agent session: the message is copied to the clipboard instead of being sent.')));
    d.setButtons([
      { label: editing ? 'Preview' : 'Edit message', run: () => { if (editing) text = ta.value; else ta.value = text; editing = !editing; draw(); if (editing) ta.focus(); } },
      { label: 'Cancel' },
      { id: 'send', label: viaShell ? 'Send' : 'Copy & mark as sent', kbd: '⌘↵', primary: true, run: send },
    ]);
  };
  draw();
  return d;
}

// AI review: one suggestion goes to the agent as a task. Nothing is recorded in the review — it is a
// request to the agent, not a round of feedback on its work.
export function openAskApply(x, text) {
  return previewMessage(x, {
    title: 'Ask the agent to apply this',
    text,
    hint: 'The suggestion goes to the agent as a message. It decides how to apply it; the result comes back here as new changes to review.',
  });
}

// Send back: the drafts and the general feedback become one message; the round is recorded.
// The message is numbered with the round it opens ("round 2" after the first review); the comments keep
// the round they were written in (04-review.md, "Send back").
export function openSendBack(x) {
  const { S } = x;
  const drafts = draftsInOrder(S.rev, S.order), general = S.rev.general.trim();
  if (!drafts.length && !general) return toast('Nothing to send yet — comment on a line (C), or write general feedback.');
  const round = S.rev.round + 1;
  return previewMessage(x, {
    title: `Send back to agent · round ${round}`,
    text: buildFeedback({ round, comments: drafts, general }),
    hint: 'The agent resumes if it was stopped. Your viewed marks are kept; next time you review, only what changed is shown.',
    record: async () => {
      await x.flush();
      let warn = '';
      try {
        // One call does the bookkeeping on the server: a checkpoint of the working tree becomes the
        // "last review" mark, every draft turns sent, the next round opens, an approval is withdrawn.
        await api('/api/git/checkpoint', { repo: S.repo, wt: S.wt, kind: 'review', summary: `Review feedback, round ${round}` });
      } catch (e) {
        // No mark: the round is still recorded through the review record, so the comments do not go out twice.
        for (const c of drafts) c.state = 'sent';
        S.rev.round = round;
        S.rev.verdict = null;
        x.save('comments', 'round', 'verdict');
        warn = `No review mark was saved (${e.message}) — “Since last review” will not be offered for this round.`;
      }
      S.rev.general = '';
      x.save('general');
      await x.flush();
      return warn;
    },
    onSent: () => x.refresh(),
  });
}

// "Ask agent to resolve": a prepared message about the conflicts with the base; no round is recorded.
export function openAskResolve(x, base, paths) {
  const text = `Merging ${base} into this branch reports conflicts in:\n${paths.map((p) => `- ${p}`).join('\n')}\n\n`
    + `Please bring ${base} into this branch, resolve the conflicts keeping the intent of both sides, run the checks, then summarize what you changed.`;
  return previewMessage(x, { title: 'Ask the agent to resolve conflicts', text, hint: 'Nothing is merged by this message; the agent does the merge in its own worktree.' });
}

// ── Approve & merge ─────────────────────────────────────────────────────────────────────────────
// Every option runs server operations only; each one is planned by a dry run, shown with its exact
// commands, and run with the `expect` of the plan the user has just read. A step that depends on the
// previous one (commit after stage, push after commit, archive after merge) is planned when its turn comes.
const PR_RE = /\/(pull\/new|merge_requests\/new|pull-requests\/new|compare)\b/;
export function prUrl(steps) {
  for (const s of steps || []) for (const m of String(s.out || '').matchAll(/https?:\/\/[^\s'"<>]+/g)) {
    try {
      const u = new URL(m[0]);
      if ((u.protocol === 'https:' || u.protocol === 'http:') && PR_RE.test(u.pathname)) return u.href;
    } catch { /* not a link */ }
  }
  return null;
}

export function openApprove(x) {
  const { S, git } = x;
  if (git.busy) return toast('Another git command is still running.');
  const files = S.detail?.status?.files || [], dirty = files.length, base = x.base();
  const needStage = files.some((f) => f.xy === '??' || f.xy === 'UU' || (f.xy || '')[1] !== '.');
  const remotes = S.detail?.remotes || [], agentId = x.agentId(), a = S.agent || {};
  const key = 'gitmenorah-review-opt:' + S.repo;
  const opts = [
    { id: 'merge', label: `Merge into ${base || 'the base branch'}`, desc: `${dirty ? 'Commit the uncommitted changes, then merge' : 'Merge'} the branch into ${base || 'its base'} on this machine.`, off: base ? '' : 'This agent has no base branch.' },
    { id: 'pr', label: 'Push & open pull request', desc: `${dirty ? 'Commit, then push' : 'Push'} the branch to the remote and open the compare page.`, off: remotes.length ? '' : 'This repository has no remote.' },
    { id: 'commit', label: 'Commit only', desc: 'Keep the branch and worktree.', off: dirty ? '' : 'Nothing uncommitted — every change is already committed.' },
    { id: 'later', label: 'Approve, merge later', desc: 'Only mark the agent Ready to merge.', off: '' },
  ];
  let saved = null;
  try { saved = localStorage.getItem(key); } catch { /* storage blocked */ }
  let cur = (opts.find((o) => o.id === saved && !o.off) || opts.find((o) => !o.off)).id;
  let archive = cur === 'merge';

  const sum = h('input', { type: 'text', maxlength: '200', 'aria-label': 'Commit summary', placeholder: 'Commit summary', style: { width: '100%' } });
  sum.value = String(a.title || a.prompt || `Changes on ${S.detail?.status?.branch || 'this branch'}`).split('\n')[0].trim().slice(0, 72);
  const desc = h('textarea', { rows: '3', 'aria-label': 'Commit description', placeholder: 'Description (optional)', style: { width: '100%' } });
  const msg = () => ({ summary: sum.value.trim(), description: desc.value.trim() });
  const commitSteps = () => [...(needStage ? [{ op: 'stage', extra: { all: true }, name: 'stage' }] : []), { op: 'commit', extra: msg(), name: 'commit' }];
  const steps = () => {
    const list = cur === 'merge' ? [{ op: 'ship', extra: { into: base, mode: 'all', ...msg() }, name: 'commit & merge' }]
      : cur === 'pr' ? [...(dirty ? commitSteps() : []), { op: 'push', extra: {}, name: 'push' }]
      : cur === 'commit' ? commitSteps() : [];
    if (archive && (cur === 'merge' || cur === 'pr')) list.push({ op: 'archive-agent', extra: {}, name: 'archive' });
    return list;
  };

  const d = openDialog({ title: `Approve & merge · ${a.title || S.detail?.status?.branch || ''}`, keys: { 'mod+enter': () => d.button('ok')?.click(), 'mod+shift+enter': () => d.button('ok')?.click() } });
  const optBox = h('div', { role: 'radiogroup', 'aria-label': 'What to do', style: { display: 'flex', flexDirection: 'column', gap: '6px' } });
  const msgBox = h('div', { style: { display: 'flex', flexDirection: 'column', gap: '6px' } }, h('div', { class: 'faint' }, 'Commit message'), sum, desc);
  const planBox = h('div', { style: { display: 'flex', flexDirection: 'column', gap: '8px' } });
  const archBox = h('input', { type: 'checkbox' });
  const archRow = h('label', { class: 'row' }, archBox, h('span', null, 'Archive agent after merging — stop session, remove worktree, delete merged branch'));
  const n = x.counts(), chips = h('div', { class: 'chips' },
    n.files - n.viewed ? h('span', { class: 'chip warn' }, `${plural(n.files - n.viewed, 'file')} not viewed`) : null,
    n.drafts ? h('span', { class: 'chip warn' }, `${plural(n.drafts, 'draft comment')} not sent`) : null,
    n.open ? h('span', { class: 'chip warn' }, `${plural(n.open, 'comment')} still open`) : null);
  d.setBody(optBox, msgBox, planBox, archRow, chips.firstChild ? chips : null);

  // The plan on screen: { sig, plan, view }. The button only runs a plan whose `sig` is the current input.
  let shown = null, seq = 0;
  const sig = () => JSON.stringify([cur, steps()[0] || null]);
  const okBtn = () => d.button('ok');
  // "Step 1 of n … Then: …" follows the Archive box without another dry run: the first step is the same.
  const lead = h('div', { class: 'faint' });
  const sync = () => {
    const b = okBtn();
    if (!b) return;
    const list = steps(), title = shown?.plan.title;
    lead.hidden = list.length < 2;
    lead.textContent = list.length < 2 ? '' : `Step 1 of ${list.length}${title ? ' · ' + title : ''}. Then: ${list.slice(1).map((t) => t.name).join(', ')} — each is shown with its commands before it runs.`;
    const ready = cur === 'later' || (shown && shown.sig === sig() && shown.view.runnable && shown.view.ack());
    b.disabled = !ready;
    b.dataset.off = ready ? '' : '1';
    clear(b);
    add(b, [cur === 'later' ? 'Approve' : list.length > 1 ? `Run step 1 of ${list.length}` : cur === 'merge' ? (dirty ? 'Commit & merge' : 'Merge') : 'Run', h('span', { class: 'kbd' }, '⇧⌘↵')]);
  };
  const replan = async () => {
    const list = steps(), mine = ++seq, s = sig();
    if (!list.length) { shown = null; clear(planBox); return sync(); }
    let plan;
    try { plan = await git.plan(list[0].op, list[0].extra); } catch (e) { plan = { block: e.message, steps: [], warn: [] }; }
    if (mine !== seq || d.closed) return;
    const view = planView(plan, { dir: S.dir, onAck: sync });
    shown = { sig: s, plan, view };
    clear(planBox);
    add(planBox, [lead, view.nodes]);
    sync();
  };
  const later = debounce(replan, 350);
  const stale = () => { sync(); later(); };
  const draw = () => {
    clear(optBox);
    for (const o of opts) {
      optBox.append(h('button', { class: 'opt' + (o.id === cur ? ' on' : ''), type: 'button', role: 'radio', 'aria-checked': o.id === cur ? 'true' : 'false', disabled: !!o.off,
        on: { click: () => { cur = o.id; archive = cur === 'merge'; draw(); } } },
        h('span', { class: 'rd' }), h('span', null, h('b', null, o.label), h('br'), h('span', { class: 'muted' }, o.desc), o.off ? [h('br'), h('span', { class: 'why-not' }, o.off)] : null)));
    }
    msgBox.hidden = !(dirty && cur !== 'later');
    archRow.hidden = !(cur === 'merge' || cur === 'pr');
    archBox.checked = archive;
    shown = null;
    clear(planBox);
    if (cur !== 'later') planBox.append(h('div', { class: 'faint' }, 'Reading what will run…'));
    sync();
    replan();
  };
  sum.addEventListener('input', stale);
  desc.addEventListener('input', stale);
  archBox.addEventListener('change', () => { archive = archBox.checked; sync(); });

  // From here the dialog only walks the frozen list of steps.
  const ran = [];
  let list = [];
  // The verdict (and where the branch was pushed) goes into the review record while the worktree is
  // still there — archiving removes it.
  let noted = false;
  const note = async () => {
    if (noted) return;
    noted = true;
    S.rev.verdict = 'approved';
    x.save('verdict');
    const push = ran.find((r) => r.op === 'push');
    if (push) x.notePushed(push.res);
    await x.flush();
  };
  const finish = async () => {
    try { localStorage.setItem(key, cur); } catch { /* storage blocked */ }
    const push = ran.find((r) => r.op === 'push'), archived = ran.some((r) => r.op === 'archive-agent');
    const link = push ? prUrl(push.res.steps) : null;
    await note();
    if (archived && agentId) x.shell.send('agent-archived', { agentId });
    d.setTitle('Approved');
    d.setBody(
      h('div', null, ran.map((r) => h('div', null, '✓ ', r.res.title || r.op))),
      ran.length ? cmdBox(ran.flatMap((r) => r.res.steps || []), { result: true }) : null,
      push ? (link
        ? h('div', { class: 'hint' }, 'The branch is pushed. Open the pull request page:',
          h('a', { href: link, target: '_blank', rel: 'noopener noreferrer', class: 'mono', style: { overflowWrap: 'anywhere' } }, link),
          h('div', { class: 'row' }, h('button', { type: 'button', on: { click: async () => toast((await copy(link)) ? 'Link copied.' : 'Could not copy the link.') } }, 'Copy link')))
        : h('div', { class: 'hint' }, 'The branch is pushed. The remote did not print a pull request link — open the repository page to create the pull request.')) : null);
    d.setButtons([{ label: 'Close', primary: true }]);
    if (archived) x.archived(); else x.refresh();
  };
  const showStep = (i, plan) => {
    const view = planView(plan, { dir: S.dir, onAck: (on) => { const b = okBtn(); if (b) { b.disabled = !on; b.dataset.off = on ? '' : '1'; } } });
    d.setTitle(list.length > 1 ? `Step ${i + 1} of ${list.length} · ${plan.title || list[i].name}` : plan.title || list[i].name);
    d.setBody(ran.length ? h('div', { class: 'faint' }, ran.map((r) => h('div', null, '✓ ', r.res.title || r.op))) : null, view.nodes);
    d.setButtons([
      { label: ran.length ? 'Stop here' : 'Cancel' },
      view.runnable ? null : { label: 'Check again', run: () => planStep(i) },
      view.runnable ? { id: 'ok', label: 'Run', kbd: '⌘↵', primary: list[i].op !== 'archive-agent', danger: list[i].op === 'archive-agent', disabled: !!plan.ack, run: () => runStep(i, plan, view.ack()) } : null,
    ]);
  };
  const planStep = async (i) => {
    d.busy(true);
    let plan;
    try { plan = await git.plan(list[i].op, list[i].extra); } catch (e) { plan = { block: e.message, steps: [], warn: [] }; }
    d.busy(false);
    showStep(i, plan);
  };
  const runStep = async (i, plan, ack) => {
    d.busy(true);
    const lead = h('span', { class: 'lead faint' }, 'Running…');
    d.foot.prepend(lead);
    let res;
    try { res = await git.run(list[i].op, list[i].extra, plan, { ack, onProgress: (t) => { lead.textContent = t; } }); } catch (e) { d.busy(false); lead.remove(); return toast(e.message); }
    d.busy(false);
    // Refused (state changed since the plan was read): show the server's reason or its new plan.
    if (notRun(res)) return showStep(i, res);
    if (!res.ok) return showResult(d, res);
    ran.push({ op: list[i].op, res });
    if (i + 1 < list.length) {
      if (list[i + 1].op === 'archive-agent') await note();
      return planStep(i + 1);
    }
    finish();
  };
  d.setButtons([{ label: 'Cancel' }, { id: 'ok', label: 'Run', primary: true, disabled: true, run: () => {
    if (cur === 'later') return finishLater();
    if (!shown || shown.sig !== sig() || !shown.view.runnable) return;
    list = steps();
    runStep(0, shown.plan, shown.view.ack());
  } }]);
  const finishLater = async () => {
    S.rev.verdict = 'approved';
    x.save('verdict');
    await x.flush();
    d.close();
    toast('Marked Ready to merge.');
    x.refresh();
  };
  draw();
  return d;
}

// ── Small editor ("Fix it myself") ──────────────────────────────────────────────────────────────
// Reads and writes the working file through the endpoints the Git page's editor uses; the save carries
// the hash of what was read, so an edit never lands on top of something the agent wrote meanwhile.
export async function openEditor(x, path, line = 0) {
  const { S } = x;
  let r;
  try { r = await api('/api/git/file?' + qs({ repo: S.repo, wt: S.wt, path })); } catch (e) { return toast(e.message); }
  if (r.secret) return toast('Secret files are never opened here.');
  if (r.missing) return toast(`${path} is not in the working tree.`);
  if (r.binary) return toast('Binary files cannot be edited here.');
  if (r.cut || typeof r.text !== 'string') return toast('The file is too large to edit here — open it in the Files tab.');
  const crlf = /\r\n/.test(r.text);       // a textarea hands back \n only; put \r\n back on save
  let orig = r.text.replace(/\r\n/g, '\n'), hash = r.hash;
  const ta = h('textarea', { class: 'editor', spellcheck: 'false', wrap: 'off', 'aria-label': `Content of ${path}` });
  ta.value = orig;
  const dirty = () => ta.value !== orig;
  const note = h('div', { class: 'faint' }, 'Saves the working file. The diff refreshes after saving.');
  const d = openDialog({
    title: `Edit ${path}`, body: [ta, note],
    keys: { 'mod+s': () => d.button('save')?.click(), 'mod+enter': () => d.button('save')?.click() },
    canDismiss: () => !dirty() || (toast('Unsaved edits — Save, or Discard edits.'), false),
  });
  d.el.style.width = 'min(1040px, 96vw)';
  const save = async () => {
    if (!dirty()) return d.close();
    d.busy(true);
    try {
      const text = crlf ? ta.value.replace(/\n/g, '\r\n') : ta.value;
      const res = await api('/api/git/save', { repo: S.repo, wt: S.wt, path, text, base: hash });
      d.busy(false);
      if (res.conflict) {
        clear(note).append('The file changed on disk while you were editing (the agent may have written it). ');
        note.className = 'blocked';
        note.append(h('button', { type: 'button', class: 'link', on: { click: () => {
          orig = String(res.text ?? '').replace(/\r\n/g, '\n'); hash = res.hash; ta.value = orig;
          note.className = 'faint'; note.textContent = 'Loaded the version on disk.';
        } } }, 'Load the version on disk (drops my edits)'));
        return;
      }
      d.close();
      toast(`Saved ${path}`);
      x.refresh();
    } catch (e) {
      d.busy(false);
      toast(e.message);
    }
  };
  d.setButtons([{ label: 'Discard edits', run: () => d.close() }, { id: 'save', label: 'Save', kbd: '⌘S', primary: true, run: save }]);
  if (line > 0) {
    let at = 0;
    for (let i = 1; i < line; i++) { const j = orig.indexOf('\n', at); if (j < 0) break; at = j + 1; }
    const end = orig.indexOf('\n', at);
    ta.focus();
    ta.setSelectionRange(at, end < 0 ? orig.length : end);
    // rough: line height of .editor is 12px × 1.6
    ta.scrollTop = Math.max(0, (line - 8) * 19.2);
  } else ta.focus();
  return d;
}

// ── Shortcut sheet ──────────────────────────────────────────────────────────────────────────────
export const KEYS = [
  ['J / K', 'Next / previous file'], ['N / P', 'Next / previous hunk'], ['V', 'Mark viewed and go to the next file'],
  ['C', 'Comment on the selected hunk'], ['E', 'Edit the file at the selected hunk'], ['X', 'Fold or unfold the file'],
  ['S', 'Unified / Split'], ['A', 'AI review: design patterns and refactorings for this scope'], ['W', 'HTML file: Code / Web'], ['Z', 'HTML file: full size'], ['F', 'Focus review (hide the file list)'], ['/', 'Filter files'],
  ['⌘↵', 'Send back'], ['⇧⌘↵', 'Approve & merge'], ['?', 'This sheet'],
];
export function openKeys() {
  return openDialog({
    title: 'Keyboard shortcuts',
    body: [h('div', { class: 'keysheet' }, KEYS.map(([k, t]) => [h('span', null, k.split(' / ').map((p, i) => [i ? ' / ' : null, h('span', { class: 'kbd' }, p)])), h('span', null, t)])),
      h('div', { class: 'faint' }, 'Single keys work when the cursor is not in a text box. On Windows and Linux, ⌘ is Ctrl.')],
    buttons: [{ label: 'Close', primary: true }],
  });
}
