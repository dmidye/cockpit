// Shared by the Tasks board and the tab strip: what a task's session works on,
// how to say a PR's state in a few words, and which tabs share a task's tab.

export const prKey = (p) => `${p.repo}#${p.number}`;
export const branchKey = (b) => `${b.repo}@${b.branch}`;
export const shortRepo = (repo) => (repo || '').split('/').pop();

// What a session works on: its newest own PR (one it created or worked on);
// else the PR opened from the branch it made or pushed; else that branch. Plus
// the PRs it only looked at. `prInfo` is GitHub's side: { prs, branches } maps.
export function workOf(member, prInfo) {
  const withInfo = (p) => ({ ...p, info: prInfo.prs[prKey(p)] || null });
  const own = member.prs.filter((p) => p.role !== 'viewed').map(withInfo);
  let watched = member.prs.filter((p) => p.role === 'viewed');
  if (own.length) {
    return { pr: own[0], more: own.slice(1), watched };
  }
  if (member.branch) {
    const info = prInfo.branches[branchKey(member.branch)];
    if (info) {
      watched = watched.filter((w) => prKey(w) !== prKey(info));
      const pr = { repo: info.repo, number: info.number, url: info.url, role: 'branch', info };
      return { pr, branch: member.branch, more: [], watched };
    }
    return { branch: member.branch, more: [], watched };
  }
  return { more: [], watched };
}

// A PR's state in a few words, and the class that colors it. `attention`: open,
// but a review asked for changes or its checks fail.
export function prStateOf(info) {
  if (!info) return { cls: 'unknown', text: 'state unknown' };
  if (info.state === 'merged') return { cls: 'merged', text: 'merged' };
  if (info.state === 'closed') return { cls: 'closed', text: 'closed' };
  const bits = [info.draft ? 'draft' : 'open'];
  if (info.review === 'approved') bits.push('approved');
  else if (info.review === 'changes_requested') bits.push('changes requested');
  if (info.checks === 'failure' || info.checks === 'error') bits.push('checks failing');
  else if (info.checks === 'pending' || info.checks === 'expected') bits.push('checks running');
  else if (info.checks === 'success') bits.push('checks pass');
  const attention =
    info.review === 'changes_requested' || info.checks === 'failure' || info.checks === 'error';
  return { cls: attention ? 'attention' : info.draft ? 'draft' : 'open', text: bits.join(', ') };
}

// The session tab row's items. A task with two or more open tabs is one item: a
// tab that opens a list of them, in the order they started (a tab the Tasks board
// does not know yet goes last). Every other tab is an item of its own, so a task
// with one open session is a plain tab. A task sits where its first tab is.
// `taskOf`: pane id -> { id, title, rank }, rank being the session's place in its
// task. An item's `ids` are its pane ids in tab order, for moving it.
export function tabItems(panes, taskOf) {
  const byTask = new Map();
  for (const p of panes) {
    const t = taskOf[p.paneId];
    if (!t) continue;
    if (!byTask.has(t.id)) byTask.set(t.id, []);
    byTask.get(t.id).push(p);
  }
  const items = [];
  const placed = new Set();
  for (const p of panes) {
    const t = taskOf[p.paneId];
    const mine = t ? byTask.get(t.id) : null;
    if (!mine || mine.length < 2) {
      items.push({ key: p.paneId, pane: p, ids: [p.paneId] });
      continue;
    }
    if (placed.has(t.id)) continue;
    placed.add(t.id);
    const rank = (x) => taskOf[x.paneId].rank;
    const ordered = mine
      .map((x, i) => [x, i])
      // Infinity - Infinity is NaN, which falls through to tab order.
      .sort((a, b) => rank(a[0]) - rank(b[0]) || a[1] - b[1])
      .map(([x]) => x);
    items.push({ key: 'task:' + t.id, task: t, panes: ordered, ids: mine.map((x) => x.paneId) });
  }
  return items;
}

export function ago(ms) {
  if (!ms) return '';
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ${m % 60}m`;
  return `${Math.floor(h / 24)}d ${h % 24}h`;
}
