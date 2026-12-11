// Shared by the Questions page, the tab strip and the title bar: which questions
// still want you, and the line an answer is typed as (built for real in Rust,
// questions.rs; this copy is only the page's preview of it).

// How long a delivered answer shows as delivered before it leaves the page for
// the history: once it is in the session, nothing is left for you to do.
export const DELIVERED_MS = 5 * 1000;
export const MAX_QUESTION = 200;
export const MAX_ANSWER = 500;

const INVISIBLE = /[­​-‏‪-‮⁠-⁤⁦-⁩﻿]/g;

// One line: line breaks and other whitespace runs become one space, control and
// invisible characters go, at most `max` characters.
export function oneLine(s, max) {
  const t = String(s || '')
    // eslint-disable-next-line no-control-regex
    .replace(/[\u0000-\u001F\u007F-\u009F]/g, (c) => (/\s/.test(c) ? ' ' : ''))
    .replace(INVISIBLE, '')
    .replace(/\s+/g, ' ')
    .trim();
  return t.length <= max ? t : t.slice(0, max - 3).trimEnd() + '...';
}

export function typedLine(n, question, answer) {
  return `Q${n} (${oneLine(question, MAX_QUESTION)}): ${oneLine(answer, MAX_ANSWER)}`;
}

// Wants you: open, or answered but the typed line never showed up in the session.
// The page tab counts these; the dock badge (Rust, attention.rs) counts them as one.
export function wantsYou(q) {
  return q.state === 'open' || (q.state === 'answered' && q.answer?.delivery === 'unconfirmed');
}

// When a delivered answer leaves the page.
export function leavesAt(q) {
  return (q.answer?.deliveredAtMs || q.answer?.atMs || 0) + DELIVERED_MS;
}

// Still on the page rather than in its history.
export function isCurrent(q, now = Date.now()) {
  if (q.state === 'open') return true;
  if (q.state !== 'answered' || !q.answer) return false;
  const d = q.answer.delivery;
  if (d === 'pending' || d === 'typed' || d === 'unconfirmed') return true;
  if (d === 'delivered') return now < leavesAt(q);
  return false;
}

// The open questions whose answer would go to a tab, by that tab's pane id.
export function asksByPane(questions) {
  const out = {};
  for (const q of questions) {
    if (q.state !== 'open' || !q.target || q.target.kind !== 'tab') continue;
    (out[q.target.paneId] = out[q.target.paneId] || []).push({ n: q.n, question: q.question });
  }
  return out;
}

export function clock(ms) {
  if (!ms) return '';
  return new Date(ms).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
}
