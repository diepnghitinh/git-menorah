// Messages between a page in the app's iframe and the shell (docs/redesign/05-kien-truc.md §6).
// The shell lives on another origin, so both directions are checked:
//   in:  only from window.parent, only with an origin of the allow-list;
//   out: only to an origin of the allow-list, named explicitly — never '*'. Until that origin is
//        known (ancestorOrigins, or the first valid message) outgoing messages wait in a queue.
const ALLOWED = ['menorah://app', 'http://menorah.app', 'https://menorah.app'];

// createShell({ agent(m), turn(m), … }) → { embedded, connected, send(name, fields) }
// Handlers are keyed by the message name without the 'menorah:' prefix.
export function createShell(handlers = {}, page = 'review') {
  const embedded = window.parent !== window;
  let origin = null;
  const queue = [];
  try {
    const a = location.ancestorOrigins && location.ancestorOrigins[0];
    if (a && ALLOWED.includes(a)) origin = a;
  } catch { /* not supported: wait for the first message */ }

  const post = (msg, to) => {
    try { window.parent.postMessage(msg, to); return true; } catch { return false; }
  };

  if (embedded) {
    addEventListener('message', (e) => {
      if (e.source !== window.parent || !ALLOWED.includes(e.origin)) return;
      const m = e.data;
      if (!m || typeof m !== 'object' || typeof m.type !== 'string' || !m.type.startsWith('menorah:')) return;
      if (!origin) origin = e.origin;
      while (queue.length) post(queue.shift(), origin);
      const fn = handlers[m.type.slice(8)];
      if (fn) fn(m);
    });
    // Tells the shell the page can take messages now. It carries nothing about the repository, so it
    // may go to every origin of the allow-list when the parent's origin is not known yet.
    for (const o of origin ? [origin] : ALLOWED) post({ type: 'menorah:ready', page }, o);
  }

  return {
    embedded,
    get connected() { return embedded && !!origin; },
    // → true when the message left (or waits for the shell's first message), false outside the app.
    send(name, fields = {}) {
      if (!embedded) return false;
      const msg = { type: 'menorah:' + name, ...fields };
      if (origin) return post(msg, origin);
      // Keep the latest of each kind only: a queue of stale review-state messages helps nobody.
      const i = queue.findIndex((q) => q.type === msg.type && name !== 'send');
      if (i >= 0) queue.splice(i, 1);
      queue.push(msg);
      if (queue.length > 20) queue.shift();
      return true;
    },
  };
}
