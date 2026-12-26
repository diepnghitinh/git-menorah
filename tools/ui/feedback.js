// The Send back message (docs/redesign/04-review.md §7). Plain text so it reads the same in Claude Code
// and Codex. Pure: the page shows the result in the preview, the user may still edit it before sending.

const QUOTE_MAX = 100;

export function lineRef(c) {
  if (!c.line) return c.path;
  const range = c.endLine && c.endLine !== c.line ? `${c.line}-${c.endLine}` : String(c.line);
  // Line numbers are those of the new file; a comment on a removed line says so.
  return `${c.path}:${range}${c.side === 'old' ? ' (removed)' : ''}`;
}

// First line of the quoted code; "…" when the quote was cut or had more lines.
export function quoteLine(quote) {
  const rows = String(quote ?? '').replace(/\r/g, '').split('\n').map((x) => x.trim()).filter(Boolean);
  if (!rows.length) return '';
  let q = rows[0];
  const cut = q.length > QUOTE_MAX;
  if (cut) q = q.slice(0, QUOTE_MAX).trimEnd();
  return cut || rows.length > 1 ? q + ' …' : q;
}

const indent = (text) => String(text ?? '').replace(/\r/g, '').trim().split('\n').map((l) => (l.trim() ? '   ' + l.trimEnd() : '')).join('\n');

// comments: in the order they should be numbered. general: free text, one item per line.
// round: the round the agent is about to work on (the one this feedback opens).
export function buildFeedback({ round, comments = [], general = '', extra = '' }) {
  const out = [`Review feedback, round ${round}. Please address each item, then summarize what you changed.`];
  comments.forEach((c, i) => {
    const q = quoteLine(c.quote);
    out.push('', `${i + 1}. ${lineRef(c)}`);
    if (q) out.push(`   > ${q}`);
    out.push(indent(c.body));
  });
  const items = String(general ?? '').replace(/\r/g, '').split('\n').map((l) => l.trim().replace(/^[-*•]\s+/, '')).filter(Boolean);
  if (items.length) out.push('', 'General:', ...items.map((l) => `- ${l}`));
  if (String(extra ?? '').trim()) out.push('', String(extra).trim());
  return out.join('\n');
}
