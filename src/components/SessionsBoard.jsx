// Board of every live Claude Code session on this machine — Cockpit's own tabs
// and sessions started from a plain terminal alike. Reads claude's own session
// registry (~/.claude/sessions/<pid>.json) via `live_sessions`, so it sees work
// this app never started.
import { useEffect, useState } from 'react';
import { projectName, projectColor } from '../lib/project';
import PageIcon from './PageIcon';

// busy → it's mid-turn; shell → it's waiting on a command it ran; idle → the
// turn is finished and it's waiting on you.
const STATUS = {
  busy: { label: 'Working', cls: 'busy' },
  shell: { label: 'In a shell', cls: 'shell' },
  idle: { label: 'Done · idle', cls: 'idle' },
};
function statusOf(s) {
  return STATUS[s.status] || { label: s.status || 'unknown', cls: 'unknown' };
}

function ago(ms) {
  if (!ms) return '';
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ${m % 60}m`;
  return `${Math.floor(h / 24)}d ${h % 24}h`;
}

export default function SessionsBoard({ rows, loading, onRefresh, panes, onOpen, onNew, home }) {
  // Re-render on a timer so the relative times ("for 3m") stay honest between
  // the polls App runs.
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 5000);
    return () => clearInterval(id);
  }, []);

  const working = rows.filter((r) => r.status === 'busy').length;
  const shells = rows.filter((r) => r.status === 'shell').length;
  const idle = rows.length - working - shells;

  // A live session is "mine" when one of this window's tabs is running its process.
  // A tab holding the same session id isn't enough: that tab's claude may have
  // exited while another window runs the session.
  const paneFor = (r) => panes.find((p) => p.paneId === r.paneId) || null;

  // Group by project so several sessions on one repo read as one block.
  const groups = [];
  for (const r of rows) {
    const g = groups.find((x) => x.cwd === r.cwd);
    if (g) g.rows.push(r);
    else groups.push({ cwd: r.cwd, rows: [r] });
  }

  return (
    <div className="dashboard boards">
      <div className="dash-head">
        <div className="board-glyph">
          <PageIcon name="sessions" size={22} />
        </div>
        <div className="dash-title">
          <h1>Sessions</h1>
          <p>
            {loading
              ? 'reading the session registry…'
              : `${rows.length} live · ${working} working · ${shells} in a shell · ${idle} idle`}
          </p>
        </div>
        <div className="spacer" />
        <button className="icon-btn" title="Refresh now" onClick={onRefresh}>
          ⟳
        </button>
        <button className="primary" onClick={onNew}>
          + New session
        </button>
      </div>

      {!loading && rows.length === 0 && (
        <div className="limit-empty">No live Claude sessions right now.</div>
      )}

      {groups.map((g) => {
        const pc = projectColor(g.cwd);
        const short = home && g.cwd.startsWith(home) ? '~' + g.cwd.slice(home.length) : g.cwd;
        return (
          <section className="dash-section" key={g.cwd || 'none'}>
            <h2 className="board-project">
              <span className="board-dot" style={{ background: pc.dot }} />
              {projectName(g.cwd)}
              <span className="board-cwd" title={g.cwd}>
                {short}
              </span>
            </h2>
            <div className="board-grid">
              {g.rows.map((r) => (
                <SessionCard
                  key={r.sessionId}
                  s={r}
                  now={now}
                  pane={paneFor(r)}
                  onOpen={onOpen}
                />
              ))}
            </div>
          </section>
        );
      })}
    </div>
  );
}

function SessionCard({ s, now, pane, onOpen }) {
  const st = statusOf(s);
  const pc = projectColor(s.cwd);
  const openHere = !!pane; // its process belongs to a tab in this window
  // How long it has held this status: "working for 3m" answers "is it done?"
  // better than a bare badge does.
  const held = ago(s.statusUpdatedMs || s.updatedMs);
  return (
    <div
      className={'board-card' + (openHere ? ' mine' : '') + ' st-' + st.cls}
      style={{ borderLeftColor: pc.dot }}
      onClick={() => onOpen(s)}
      title={
        openHere
          ? `Go to this session's tab · ${s.name} · pid ${s.pid}`
          : `Running outside Cockpit · ${s.name} · pid ${s.pid} · opens its transcript here`
      }
      data-now={now}
    >
      <div className="board-card-head">
        <span className={'board-status ' + st.cls}>
          <span className="board-pip" />
          {st.label}
        </span>
        <span className="board-held">{held ? `for ${held}` : ''}</span>
        <div className="spacer" />
        {openHere ? (
          <span className="board-mine">open in a tab</span>
        ) : (
          <span className="board-outside">outside Cockpit</span>
        )}
      </div>
      <div className="board-what" title={s.title || ''}>
        {s.title || 'No prompt yet'}
      </div>
      <div className="board-meta">
        <span className="board-name">{s.name || s.sessionId.slice(0, 8)}</span>
        <span className="board-sep">·</span>
        <span>last activity {ago(s.lastActivityMs) || '—'} ago</span>
        <span className="board-sep">·</span>
        <span>up {ago(s.startedMs)}</span>
      </div>
    </div>
  );
}
