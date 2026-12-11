// "What did I work on today" — one sentence per session, expandable.
//
// Two layers. `worklog_day` derives the facts from the transcripts Claude Code
// already keeps — titles, commits, files, branches — so a day is complete
// whether or not a session logged anything, back through every day before this
// existed. Then `worklog_summarize` reads the whole day's record in one
// `claude -p` turn and writes the line that actually answers the question:
// "shipped the OPS-2390 hotfix", "churned on the rewind, no fix yet". Facts
// render immediately; the sentences replace the titles when they land.
//
// Expanding a row is for when the sentence isn't enough — the commits in full,
// the files changed, the branch. What *you* typed isn't the story and isn't
// shown; it is only fed to the summarizer, which needs it to tell "solved it"
// from "circled it all afternoon".
import { useEffect, useMemo, useRef, useState } from 'react';
import { projectName, projectColor } from '../lib/project';
import PageIcon from './PageIcon';

// A date is a plain "YYYY-MM-DD" string throughout: it's the local day the work
// happened on, and turning it into a Date only to format it invites the
// timezone to shift it. Build the Date at local noon so it can't.
function asDate(date) {
  const [y, m, d] = date.split('-').map(Number);
  return new Date(y, m - 1, d, 12);
}

function dayLabel(date, todayStr) {
  if (date === todayStr) return 'Today';
  const t = asDate(todayStr);
  const d = asDate(date);
  if (Math.round((t - d) / 86400000) === 1) return 'Yesterday';
  return d.toLocaleDateString(undefined, {
    weekday: 'short',
    month: 'short',
    day: 'numeric',
    year: d.getFullYear() === t.getFullYear() ? undefined : 'numeric',
  });
}

function fullDate(date) {
  return asDate(date).toLocaleDateString(undefined, {
    weekday: 'long',
    month: 'long',
    day: 'numeric',
  });
}

function clock(ms) {
  if (!ms) return '';
  return new Date(ms).toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });
}

function span(entry) {
  const a = clock(entry.startMs);
  if (!entry.endMs || entry.endMs - entry.startMs < 60000) return a;
  return `${a} - ${clock(entry.endMs)}`;
}

// The recorded commands ("commit: Fix the parser", "pushed", "deploy (--watch)")
// reduced to the outcomes worth showing on the row. Order is reading order.
const OUTCOMES = [
  [(c) => c.startsWith('commit'), 'committed'],
  [(c) => c === 'pushed', 'pushed'],
  [(c) => c.startsWith('opened PR') || c.startsWith('opened a pull'), 'PR opened'],
  [(c) => c.startsWith('merged'), 'PR merged'],
  [(c) => c.startsWith('deploy'), 'deployed'],
  [(c) => c.startsWith('release'), 'released'],
  [(c) => c.startsWith('import run'), 'import run'],
  [(c) => c.startsWith('published'), 'published'],
];

function outcomesOf(commands) {
  const out = [];
  for (const [match, label] of OUTCOMES) {
    if ((commands || []).some(match) && !out.includes(label)) out.push(label);
  }
  return out;
}

export default function Worklog({
  day,
  days,
  date,
  onPickDate,
  loading,
  writing,
  onRefresh,
  onAddNote,
  onDeleteNote,
  onOpenSession,
  panes,
  home,
  today,
}) {
  const [expanded, setExpanded] = useState({});
  const [noting, setNoting] = useState(false);
  const [draft, setDraft] = useState('');
  const [detail, setDetail] = useState('');
  const [adding, setAdding] = useState(false);
  const noteRef = useRef(null);

  // A different day is a different set of entries — don't carry expansions over.
  useEffect(() => {
    setExpanded({});
  }, [date]);

  const entries = day?.entries || [];

  const olderDay = useMemo(() => {
    const older = (days || []).filter((d) => d.date < date);
    return older.length ? older[0].date : null;
  }, [days, date]);
  const newerDay = useMemo(() => {
    const newer = (days || []).filter((d) => d.date > date);
    return newer.length ? newer[newer.length - 1].date : date < today ? today : null;
  }, [days, date, today]);

  // Group by project: a day across four repos reads as four short blocks rather
  // than one interleaved stream. Projects come in the order you first touched
  // them that day.
  const groups = useMemo(() => {
    const out = [];
    for (const e of entries) {
      const g = out.find((x) => x.cwd === e.cwd);
      if (g) g.entries.push(e);
      else out.push({ cwd: e.cwd, entries: [e] });
    }
    return out;
  }, [entries]);

  // What landed across the whole day, for the one line under the date.
  const dayOutcomes = useMemo(() => {
    const all = [];
    for (const e of entries) all.push(...(e.commands || []));
    return outcomesOf(all);
  }, [entries]);

  const tickets = useMemo(() => {
    const all = [];
    for (const e of entries) for (const t of e.tickets || []) if (!all.includes(t)) all.push(t);
    return all;
  }, [entries]);

  async function submitNote(e) {
    e.preventDefault();
    const text = draft.trim();
    if (!text || adding) return;
    setAdding(true);
    try {
      await onAddNote(text, detail.trim());
      setDraft('');
      setDetail('');
      setNoting(false);
    } finally {
      setAdding(false);
    }
  }

  const paneFor = (sid) => panes.find((p) => p.sessionId && p.sessionId === sid) || null;

  return (
    <div className="dashboard worklog">
      <div className="dash-head">
        <div className="board-glyph log-glyph">
          <PageIcon name="worklog" size={22} />
        </div>
        <div className="dash-title">
          <h1>{dayLabel(date, today)}</h1>
          <p>{fullDate(date)}</p>
        </div>
        <div className="spacer" />
        <button
          className="log-note-btn"
          onClick={() => {
            setNoting((v) => !v);
            setTimeout(() => noteRef.current?.focus(), 0);
          }}
          title="Add something the transcripts can't know"
        >
          + note
        </button>
        <div className="log-nav">
          <button
            className="icon-btn"
            disabled={!olderDay}
            title={olderDay ? `Back to ${olderDay}` : 'No earlier day'}
            onClick={() => olderDay && onPickDate(olderDay)}
          >
            ‹
          </button>
          <select
            className="ctl log-date"
            value={date}
            onChange={(e) => onPickDate(e.target.value)}
            title="Jump to a day"
          >
            {/* The current day is always selectable, even when it has nothing in
                it yet and so isn't in the index. */}
            {!(days || []).some((d) => d.date === date) && (
              <option value={date}>{dayLabel(date, today)}</option>
            )}
            {(days || []).map((d) => (
              <option key={d.date} value={d.date}>
                {dayLabel(d.date, today)} — {d.sessions} session{d.sessions === 1 ? '' : 's'}
              </option>
            ))}
          </select>
          <button
            className="icon-btn"
            disabled={!newerDay}
            title={newerDay ? `Forward to ${newerDay}` : 'This is the latest day'}
            onClick={() => newerDay && onPickDate(newerDay)}
          >
            ›
          </button>
        </div>
        <button
          className="icon-btn"
          title="Re-read the transcripts and write the day up again"
          onClick={onRefresh}
          disabled={writing}
        >
          <span className={'icon-glyph' + (writing ? ' spinning' : '')}>⟳</span>
        </button>
      </div>

      {/* The day in one sentence, given the room to actually be read. The
          counts and tickets sit under it, quiet, because they are reference
          rather than the answer. */}
      {entries.length > 0 && (
        <div className="log-summary-card">
          {(day.daySummary || []).length > 0 ? (
            <ul className="log-summary">
              {day.daySummary.map((b, i) => (
                <li key={i}>{b}</li>
              ))}
            </ul>
          ) : (
            <p className="log-summary pending">
              {writing ? 'Writing the day up…' : 'No summary for this day yet.'}
            </p>
          )}
          <div className="log-summary-meta">
            <span>
              {entries.length} session{entries.length === 1 ? '' : 's'}
            </span>
            <span className="log-sep">·</span>
            <span>
              {day.projects} project{day.projects === 1 ? '' : 's'}
            </span>
            {dayOutcomes.length > 0 && (
              <>
                <span className="log-sep">·</span>
                <span>{dayOutcomes.join(', ')}</span>
              </>
            )}
            {tickets.length > 0 && (
              <span className="log-tickets">
                {tickets.slice(0, 8).map((t) => (
                  <span className="log-ticket" key={t}>
                    {t}
                  </span>
                ))}
              </span>
            )}
          </div>
        </div>
      )}

      {loading && entries.length === 0 && (
        <div className="limit-empty">reading the transcripts…</div>
      )}

      {/* Tucked away until asked for: the day tells itself, and a note is for
          the exception — a decision or an outcome no transcript records. */}
      {noting && (
        <form className="log-add" onSubmit={submitNote}>
          <input
            ref={noteRef}
            className="log-add-text"
            placeholder="Something that happened that a transcript would not show"
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
          />
          {draft.trim() && (
            <textarea
              className="log-add-detail"
              placeholder="More, if it needs it"
              rows={2}
              value={detail}
              onChange={(e) => setDetail(e.target.value)}
            />
          )}
          <button className="primary" type="submit" disabled={!draft.trim() || adding}>
            {adding ? 'Adding…' : 'Add'}
          </button>
        </form>
      )}

      {!loading && entries.length === 0 && (
        <div className="limit-empty">
          No Claude sessions ran on this day, and nothing was logged by hand.
        </div>
      )}

      {groups.map((g) => (
        <section className="dash-section" key={g.cwd || 'none'}>
          <h2 className="board-project">
            <span className="board-dot" style={{ background: projectColor(g.cwd).dot }} />
            {g.cwd ? projectName(g.cwd) : 'No project'}
            <span className="board-cwd" title={g.cwd}>
              {home && g.cwd.startsWith(home) ? '~' + g.cwd.slice(home.length) : g.cwd}
            </span>
          </h2>
          <div className="log-list">
            {g.entries.map((e) => (
              <LogEntry
                key={e.id}
                e={e}
                open={!!expanded[e.id]}
                onToggle={() => setExpanded((x) => ({ ...x, [e.id]: !x[e.id] }))}
                onOpenSession={onOpenSession}
                onDeleteNote={onDeleteNote}
                openInTab={!!(e.sessionId && paneFor(e.sessionId))}
              />
            ))}
          </div>
        </section>
      ))}
    </div>
  );
}

function LogEntry({ e, open, onToggle, onOpenSession, onDeleteNote, openInTab }) {
  const isNote = e.kind === 'note';
  // The model's sentence when it has landed; the session's own title until then
  // (and always, for a note -- you already said what it was).
  const line = e.summary || e.headline;
  const outcomes = outcomesOf(e.commands);
  // A row with nothing behind it shouldn't pretend it expands.
  const hasDetail =
    !!e.detail ||
    (!!e.summary && !isNote) ||
    (e.files || []).length > 0 ||
    (e.commands || []).length > 0 ||
    (e.branches || []).length > 0;

  return (
    <div className={'log-entry' + (isNote ? ' note' : '') + (open ? ' open' : '')}>
      <div className="log-row" onClick={() => hasDetail && onToggle()}>
        <span className={'log-caret' + (hasDetail ? '' : ' empty')}>{open ? '▾' : '▸'}</span>
        <span className="log-time">{span(e)}</span>
        <span className="log-headline" title={e.summary ? e.headline : ''}>
          {isNote && <span className="log-badge">note</span>}
          {(e.tickets || []).slice(0, 1).map((t) =>
            line.toUpperCase().includes(t) ? null : (
              <span className="log-key" key={t}>
                {t}
              </span>
            )
          )}
          {line}
        </span>
        <span className="spacer" />
        {outcomes.map((o) => (
          <span className="log-outcome" key={o}>
            {o}
          </span>
        ))}
        {(e.files || []).length > 0 && (
          <span className="log-chip" title="Files changed">
            {e.files.length} files
          </span>
        )}
        {e.sessionId && (
          <button
            className="log-open"
            title={openInTab ? "Go to this session's tab" : 'Open this session in a tab'}
            onClick={(ev) => {
              ev.stopPropagation();
              onOpenSession(e);
            }}
          >
            open
          </button>
        )}
        {isNote && (
          <button
            className="log-open danger"
            title="Delete this note"
            onClick={(ev) => {
              ev.stopPropagation();
              onDeleteNote(e);
            }}
          >
            ×
          </button>
        )}
      </div>

      {open && (
        <div className="log-detail">
          {e.summary && !isNote && (
            <div className="log-detail-block inline">
              <div className="log-detail-label">Session</div>
              <ul>
                <li>{e.headline}</li>
              </ul>
            </div>
          )}
          {e.detail && <p className="log-note-detail">{e.detail}</p>}
          {e.link && (
            <p>
              <a href={e.link}>{e.link}</a>
            </p>
          )}
          {(e.commands || []).length > 0 && <DetailList label="Landed" items={e.commands} mono />}
          {(e.files || []).length > 0 && <DetailList label="Changed" items={e.files} mono />}
          {(e.branches || []).length > 0 && (
            <DetailList label="Branch" items={e.branches} mono inline />
          )}
          {(e.tickets || []).length > 1 && (
            <DetailList label="Tickets" items={e.tickets} mono inline />
          )}
        </div>
      )}
    </div>
  );
}

function DetailList({ label, items, mono, inline }) {
  return (
    <div className={'log-detail-block' + (inline ? ' inline' : '')}>
      <div className="log-detail-label">{label}</div>
      <ul className={mono ? 'mono' : ''}>
        {items.map((it, i) => (
          <li key={i}>{it}</li>
        ))}
      </ul>
    </div>
  );
}
