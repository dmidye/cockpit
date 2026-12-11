import { useMemo, useState } from 'react';

// The persistent session browser — an index over ~/.claude/projects.
export default function Sidebar({
  width,
  onResize,
  collapsed,
  onToggleCollapse,
  sessions,
  loading,
  onRefresh,
  onOpen,
  activeSessionId,
  names,
  home,
  project,
  onProjectChange,
  onNewSession,
  onBrowseFolder,
  archived,
  onArchive,
  onUnarchive,
  onDelete,
}) {
  const [q, setQ] = useState('');
  const [showArchived, setShowArchived] = useState(false);

  const archivedSet = useMemo(() => new Set(archived || []), [archived]);

  // Distinct projects (non-archived), most-recently-active first.
  const projects = useMemo(() => {
    const map = new Map();
    for (const s of sessions) {
      if (archivedSet.has(s.sessionId)) continue;
      const k = s.cwd || '(unknown)';
      map.set(k, (map.get(k) || 0) + 1);
    }
    return [...map.entries()].map(([cwd, count]) => ({ cwd, count }));
  }, [sessions, archivedSet]);

  const visibleCount = useMemo(
    () => sessions.filter((s) => !archivedSet.has(s.sessionId)).length,
    [sessions, archivedSet]
  );

  const groups = useMemo(() => {
    let list = sessions.filter((s) => !archivedSet.has(s.sessionId));
    if (project !== 'all') list = list.filter((s) => (s.cwd || '(unknown)') === project);
    return groupByCwd(filterSessions(list, q, names));
  }, [sessions, project, q, archivedSet, names]);

  const archivedList = useMemo(
    () => filterSessions(sessions.filter((s) => archivedSet.has(s.sessionId)), q, names),
    [sessions, archivedSet, q, names]
  );

  const showGroupHeads = project === 'all';

  if (collapsed) {
    return (
      <aside className="sidebar collapsed">
        <button
          className="sidebar-expand"
          onClick={onToggleCollapse}
          title="Show sessions"
        >
          »
        </button>
      </aside>
    );
  }

  return (
    <aside className="sidebar" style={{ width }}>
      <div className="sidebar-head">
        <div className="row">
          <input
            className="search"
            placeholder="Search sessions…"
            value={q}
            onChange={(e) => setQ(e.target.value)}
            spellCheck={false}
          />
          <button className="icon-btn" title="Refresh" onClick={onRefresh}>
            {loading ? '·' : '⟳'}
          </button>
          <button className="icon-btn" title="Collapse sidebar" onClick={onToggleCollapse}>
            «
          </button>
        </div>
        <select
          className="ctl project-select"
          value={project}
          onChange={(e) => onProjectChange(e.target.value)}
          title="Filter by project · sets the folder for new sessions"
        >
          <option value="all">All projects ({visibleCount})</option>
          {projects.map((p) => (
            <option key={p.cwd} value={p.cwd}>
              {baseName(p.cwd)} ({p.count})
            </option>
          ))}
        </select>
        <div className="new-session-row">
          <button className="new-session-btn" onClick={onNewSession} title="Start a new session">
            + {project === 'all' ? 'New session' : `New session in ${baseName(project)}`}
          </button>
          <button
            className="new-session-browse"
            onClick={onBrowseFolder}
            title="Start a new session in any folder… (including one with no existing sessions)"
          >
            ⌗
          </button>
        </div>
      </div>

      <div className="session-list">
        {groups.length === 0 && (
          <div className="empty-hint">{loading ? 'Loading…' : 'No sessions'}</div>
        )}
        {groups.map((g) => (
          <div key={g.cwd} className="group">
            {showGroupHeads && (
              <div className="group-head" title={g.cwd}>
                {shortCwd(g.cwd, home)}
              </div>
            )}
            {g.items.map((s) => (
              <SessionItem
                key={s.sessionId}
                s={s}
                active={s.sessionId === activeSessionId}
                name={names.get(s.sessionId)}
                onOpen={onOpen}
                onArchive={onArchive}
                onDelete={onDelete}
              />
            ))}
          </div>
        ))}

        {archivedList.length > 0 && (
          <div className="archived-section">
            <button className="archived-head" onClick={() => setShowArchived((v) => !v)}>
              {showArchived ? '▾' : '▸'} Archived ({archivedList.length})
            </button>
            {showArchived &&
              archivedList.map((s) => (
                <SessionItem
                  key={s.sessionId}
                  s={s}
                  active={s.sessionId === activeSessionId}
                  archived
                  name={names.get(s.sessionId)}
                  onOpen={onOpen}
                  onUnarchive={onUnarchive}
                  onDelete={onDelete}
                />
              ))}
          </div>
        )}
      </div>

      <div className="resizer" onMouseDown={startResize(onResize)} />
    </aside>
  );
}

function SessionItem({ s, active, archived, name, onOpen, onArchive, onUnarchive, onDelete }) {
  return (
    <div className={'session-item-wrap' + (active ? ' active' : '')}>
      <button className="session-item" onClick={() => onOpen(s)} title={s.title}>
        <div className="si-title">{s.title}</div>
        <div className="si-sub">
          <span>{timeAgo(s.modifiedMs)}</span>
          <span className="dot">·</span>
          <span>{s.messageCount} msgs</span>
          {name && (
            <>
              <span className="dot">·</span>
              <span>{name}</span>
            </>
          )}
        </div>
      </button>
      <div className="si-actions">
        {archived ? (
          <button title="Unarchive" onClick={() => onUnarchive(s.sessionId)}>
            ↩
          </button>
        ) : (
          <button title="Archive" onClick={() => onArchive(s.sessionId)}>
            🗄
          </button>
        )}
        <button className="del" title="Delete permanently" onClick={() => onDelete(s)}>
          🗑
        </button>
      </div>
    </div>
  );
}

function baseName(p) {
  if (!p || p === '(unknown)') return '(unknown)';
  const parts = p.replace(/\/+$/, '').split('/');
  return parts[parts.length - 1] || p;
}

function shortCwd(cwd, home) {
  if (!cwd) return '(unknown)';
  if (home && cwd.startsWith(home)) return '~' + cwd.slice(home.length);
  return cwd;
}

function filterSessions(sessions, q, names) {
  const s = q.trim().toLowerCase();
  if (!s) return sessions;
  return sessions.filter(
    (x) =>
      (x.title || '').toLowerCase().includes(s) ||
      (x.cwd || '').toLowerCase().includes(s) ||
      (names.get(x.sessionId) || '').toLowerCase().includes(s)
  );
}

function groupByCwd(sessions) {
  const map = new Map();
  for (const s of sessions) {
    const key = s.cwd || '(unknown)';
    if (!map.has(key)) map.set(key, []);
    map.get(key).push(s);
  }
  return [...map.entries()].map(([cwd, items]) => ({ cwd, items }));
}

function timeAgo(ms) {
  if (!ms) return '';
  const diff = Date.now() - ms;
  const s = Math.floor(diff / 1000);
  if (s < 60) return 'just now';
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ago`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ago`;
  const d = Math.floor(h / 24);
  if (d < 30) return `${d}d ago`;
  return new Date(ms).toLocaleDateString();
}

function startResize(onResize) {
  return (e) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = e.currentTarget.parentElement.getBoundingClientRect().width;
    const move = (ev) => {
      const w = Math.min(460, Math.max(220, startW + (ev.clientX - startX)));
      onResize(w);
    };
    const up = () => {
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
    };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  };
}
