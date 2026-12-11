// The task coordinator: every piece of work with a running session, the sessions
// that are its parts (each handed over by the one before), and the PR each part
// is on, with GitHub's state for it. Derived from the transcripts and GitHub by
// `list_tasks` and `pr_status`, so no session has to report anything.
import { useEffect, useState } from 'react';
import { projectName, projectColor } from '../lib/project';
import { workOf, prKey, shortRepo, prStateOf, ago } from '../lib/tasks';
import PageIcon from './PageIcon';

const STATUS = {
  busy: { label: 'Working', cls: 'busy' },
  waiting: { label: 'Needs you', cls: 'shell' },
  shell: { label: 'In a shell', cls: 'shell' },
  idle: { label: 'Idle', cls: 'idle' },
};
function statusOf(m) {
  if (!m.status) return { label: 'Ended', cls: 'ended' };
  return STATUS[m.status] || { label: m.status, cls: 'unknown' };
}

export default function TasksBoard({
  tasks,
  prInfo,
  loading,
  home,
  onRefresh,
  onOpen,
  onOpenUrl,
  onOpenDoc,
  onRenameTask,
  onSetTaskRoot,
}) {
  // Re-render now and then so "active 3m ago" stays honest between polls.
  const [, setTick] = useState(0);
  useEffect(() => {
    const id = setInterval(() => setTick((t) => t + 1), 15000);
    return () => clearInterval(id);
  }, []);
  const [showEnded, setShowEnded] = useState(false);

  const running = tasks.filter((t) => t.live > 0);
  const handedOver = running.filter((t) => t.members.length > 1);
  const single = running.filter((t) => t.members.length === 1);
  const ended = tasks.filter((t) => t.live === 0);

  let working = 0;
  const openPrs = new Set();
  for (const t of running) {
    for (const m of t.members) {
      if (m.status === 'busy') working += 1;
      const w = workOf(m, prInfo);
      if (m.status && w.pr && w.pr.info && w.pr.info.state === 'open') openPrs.add(prKey(w.pr));
    }
  }
  const rowProps = { prInfo, home, onOpen, onOpenUrl, onOpenDoc, onSetTaskRoot };

  return (
    <div className="dashboard boards tasks">
      <div className="dash-head">
        <div className="board-glyph tasks-glyph">
          <PageIcon name="tasks" size={22} />
        </div>
        <div className="dash-title">
          <h1>Tasks</h1>
          <p>
            {loading
              ? 'reading the transcripts…'
              : `${running.length} running · ${working} working · ${openPrs.size} open PR${
                  openPrs.size === 1 ? '' : 's'
                }`}
          </p>
        </div>
        <div className="spacer" />
        <button className="icon-btn" title="Refresh now" onClick={onRefresh}>
          ⟳
        </button>
      </div>

      {prInfo.error && (
        <div className="tasks-warning">
          Could not read PR states from GitHub ({prInfo.error}). What shows may be out of date.
        </div>
      )}
      {!loading && running.length === 0 && (
        <div className="limit-empty">No running sessions right now.</div>
      )}

      {handedOver.map((t) => (
        <TaskCard key={t.id} task={t} onRenameTask={onRenameTask} {...rowProps} />
      ))}

      {single.length > 0 && (
        <section className="dash-section">
          <h2>Single sessions</h2>
          <div className="task-card">
            <div className="task-rows">
              {single.map((t) => (
                <MemberRow key={t.id} m={t.members[0]} {...rowProps} />
              ))}
            </div>
          </div>
        </section>
      )}

      {ended.length > 0 && (
        <section className="dash-section">
          <button className="tasks-toggle" onClick={() => setShowEnded((v) => !v)}>
            {showEnded ? 'Hide' : 'Show'} {ended.length} task{ended.length === 1 ? '' : 's'} that
            ended in the last 3 days
          </button>
          {showEnded &&
            ended.map((t) => (
              <TaskCard key={t.id} task={t} onRenameTask={onRenameTask} {...rowProps} />
            ))}
        </section>
      )}
    </div>
  );
}

function TaskCard({ task, prInfo, home, onOpen, onOpenUrl, onOpenDoc, onRenameTask, onSetTaskRoot }) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(task.title);
  const [showEarlier, setShowEarlier] = useState(false);

  // While it runs, the running sessions lead and the ended ones fold away. Once
  // nothing runs, the whole history is what there is to see.
  const rows = task.live > 0 ? task.members.filter((m) => m.status) : task.members;
  const earlier = task.live > 0 ? task.members.filter((m) => !m.status) : [];

  // Every PR the task's sessions opened or worked on, once each, newest work first.
  const prs = [];
  const seen = new Set();
  for (const m of [...task.members].reverse()) {
    const w = workOf(m, prInfo);
    for (const p of [w.pr, ...w.more]) {
      if (p && !seen.has(prKey(p))) {
        seen.add(prKey(p));
        prs.push(p);
      }
    }
  }

  function commit() {
    const t = draft.trim();
    setEditing(false);
    if (t && t !== task.title) onRenameTask(task.id, t);
  }
  const rowProps = { prInfo, home, onOpen, onOpenUrl, onOpenDoc, onSetTaskRoot };

  return (
    <section className="task-card">
      <div className="task-head">
        {editing ? (
          <input
            className="task-title-edit"
            value={draft}
            autoFocus
            onChange={(e) => setDraft(e.target.value)}
            onBlur={commit}
            onKeyDown={(e) => {
              if (e.key === 'Enter') commit();
              if (e.key === 'Escape') setEditing(false);
            }}
          />
        ) : (
          <h2
            className="task-title"
            title="Double-click to rename"
            onDoubleClick={() => {
              setDraft(task.title);
              setEditing(true);
            }}
          >
            {task.title}
          </h2>
        )}
        <div className="task-tickets">
          {task.tickets.map((t) => (
            <span className="ticket" key={t}>
              {t}
            </span>
          ))}
        </div>
        <div className="spacer" />
        <span className="task-meta">
          {task.members.length} sessions · {task.live} running · started {ago(task.startedMs)} ago
        </span>
      </div>

      {prs.length > 0 && (
        <div className="task-prs">
          {prs.map((p) => (
            <PrChip key={prKey(p)} pr={p} onOpenUrl={onOpenUrl} withTitle />
          ))}
        </div>
      )}

      <div className="task-rows">
        {rows.map((m) => (
          <MemberRow key={m.sessionId} m={m} {...rowProps} />
        ))}
      </div>

      {earlier.length > 0 && (
        <>
          <button className="tasks-toggle" onClick={() => setShowEarlier((v) => !v)}>
            {showEarlier ? 'Hide' : 'Show'} the {earlier.length} earlier session
            {earlier.length === 1 ? '' : 's'}
          </button>
          {showEarlier && (
            <div className="task-rows">
              {earlier.map((m) => (
                <MemberRow key={m.sessionId} m={m} {...rowProps} />
              ))}
            </div>
          )}
        </>
      )}
    </section>
  );
}

function MemberRow({ m, prInfo, home, onOpen, onOpenUrl, onOpenDoc, onSetTaskRoot }) {
  const st = statusOf(m);
  const pc = projectColor(m.cwd);
  const w = workOf(m, prInfo);
  const when = ago(m.lastActivityMs);
  const activity = m.status
    ? when
      ? `active ${when} ago`
      : 'active now'
    : when
      ? `ended ${when} ago`
      : 'ended';
  const where = home && m.cwd.startsWith(home) ? '~' + m.cwd.slice(home.length) : m.cwd;
  return (
    <div
      className={'task-row st-' + st.cls + (m.paneId ? ' mine' : '')}
      style={{ borderLeftColor: pc.dot }}
      onClick={() => onOpen(m)}
      title={
        m.paneId
          ? `Go to this session's tab · ${m.name || m.sessionId}`
          : m.status
            ? `Running outside Cockpit · ${m.name || m.sessionId} · opens its transcript here`
            : 'Ended · opens its transcript here'
      }
    >
      <span className={'board-status ' + st.cls}>
        <span className="board-pip" />
        {st.label}
      </span>
      <div className="task-row-main">
        <div className="task-part" title={m.part}>
          {m.part}
        </div>
        <div className="task-row-meta">
          <span className="task-folder" title={where}>
            <span className="board-dot" style={{ background: pc.dot }} />
            {projectName(m.cwd)}
          </span>
          <span className="board-sep">·</span>
          <span>{activity}</span>
          {m.name && (
            <>
              <span className="board-sep">·</span>
              <span className="board-name">{m.name}</span>
            </>
          )}
        </div>
      </div>
      <div className="task-work">
        {w.pr ? (
          <PrChip pr={w.pr} onOpenUrl={onOpenUrl} />
        ) : w.branch ? (
          <span className="task-branch" title={w.branch.repo}>
            {w.branch.branch} · {m.status ? 'no PR yet' : 'no PR'}
          </span>
        ) : (
          <span className="task-nopr">no PR</span>
        )}
        {w.watched.length > 0 && (
          <span className="task-watch">
            watching
            {w.watched.map((p) => (
              <a
                key={prKey(p)}
                title={p.url}
                onClick={(e) => {
                  e.stopPropagation();
                  onOpenUrl(p.url);
                }}
              >
                {shortRepo(p.repo)} #{p.number}
              </a>
            ))}
          </span>
        )}
      </div>
      <div className="task-actions">
        {/* A handover always joins the sender's task; new work handed over is split off here. */}
        {m.splitFrom ? (
          <button
            className="task-act"
            title="Put this session back in the task of the session that handed over to it"
            onClick={(e) => {
              e.stopPropagation();
              onSetTaskRoot(m.sessionId, false);
            }}
          >
            rejoin
          </button>
        ) : m.parentId ? (
          <button
            className="task-act task-act-split"
            title="Make this session, and the sessions it handed over to, a task of their own"
            onClick={(e) => {
              e.stopPropagation();
              onSetTaskRoot(m.sessionId, true);
            }}
          >
            new task
          </button>
        ) : null}
        {m.doc && (
          <button
            className="task-doc"
            title={`Open the handover doc\n${m.doc}`}
            onClick={(e) => {
              e.stopPropagation();
              onOpenDoc(m.doc);
            }}
          >
            doc
          </button>
        )}
      </div>
    </div>
  );
}

function PrChip({ pr, onOpenUrl, withTitle }) {
  const st = prStateOf(pr.info);
  const url = pr.url || (pr.info && pr.info.url);
  const title = [
    `${pr.repo} #${pr.number}`,
    pr.info && pr.info.title,
    st.text,
    pr.role === 'branch' ? 'Found from the branch this session pushed.' : null,
  ]
    .filter(Boolean)
    .join('\n');
  return (
    <button
      className={'pr-chip ' + st.cls}
      title={title}
      onClick={(e) => {
        e.stopPropagation();
        if (url) onOpenUrl(url);
      }}
    >
      <span className="pr-chip-num">
        {shortRepo(pr.repo)} #{pr.number}
      </span>
      <span className="pr-chip-state">{st.text}</span>
      {withTitle && pr.info && pr.info.title && (
        <span className="pr-chip-title">{pr.info.title}</span>
      )}
    </button>
  );
}
