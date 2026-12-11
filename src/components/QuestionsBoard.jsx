// The questions sessions need you to answer, by number. A session files one with
// `cockpit-ask`; you answer here, and Cockpit types the answer into the asking
// session's tab as one line with the number and the question (questions.rs).
// Questions and options come from sessions, so they are only ever shown as text.
import { useEffect, useRef, useState } from 'react';
import { projectName, projectColor } from '../lib/project';
import { ago } from '../lib/tasks';
import { typedLine, isCurrent, wantsYou, leavesAt, clock } from '../lib/questions';
import PageIcon from './PageIcon';

const newestFirst = (a, b) => b.n - a.n;

export default function QuestionsBoard({
  questions,
  error,
  panes,
  focus,
  onAnswer,
  onCancel,
  onDismiss,
  onGoToTab,
  onRefresh,
}) {
  // Re-render now and then so "asked 3m ago" stays honest between changes.
  const [, setTick] = useState(0);
  useEffect(() => {
    const id = setInterval(() => setTick((t) => t + 1), 15000);
    return () => clearInterval(id);
  }, []);
  const [showDone, setShowDone] = useState(false);
  // The numbers of answered questions opened back up from their row.
  const [opened, setOpened] = useState(() => new Set());
  const toggle = (n) =>
    setOpened((s) => {
      const next = new Set(s);
      if (next.has(n)) next.delete(n);
      else next.add(n);
      return next;
    });

  const now = Date.now();
  // What wants you, as full cards, the newest on top: open questions, and
  // answers that never showed up in their session.
  const asking = questions.filter(wantsYou).sort(newestFirst);
  // Answered and on its way: a short row each, until it has landed.
  const answered = questions.filter((q) => !wantsYou(q) && isCurrent(q, now)).sort(newestFirst);
  const done = questions.filter((q) => !isCurrent(q, now)).sort(newestFirst);
  const open = asking.filter((q) => q.state === 'open');
  const unseen = asking.length - open.length;
  const stuck = open.filter((q) => q.target && q.target.kind !== 'tab').length;
  const onTheWay = answered.filter((q) => ['pending', 'typed'].includes(q.answer?.delivery)).length;
  const summary = [
    `${open.length} open`,
    unseen ? `${unseen} to check` : null,
    stuck ? `${stuck} can't be delivered` : null,
    onTheWay ? `${onTheWay} on the way` : null,
  ]
    .filter(Boolean)
    .join(' · ');

  // A delivered answer leaves the page a few seconds after it lands: draw the
  // page again then.
  const leaving = answered.filter((q) => q.answer?.delivery === 'delivered').map(leavesAt);
  const nextLeave = leaving.length ? Math.min(...leaving) : 0;
  useEffect(() => {
    if (!nextLeave) return undefined;
    const id = setTimeout(() => setTick((t) => t + 1), Math.max(0, nextLeave - Date.now()) + 50);
    return () => clearTimeout(id);
  }, [nextLeave]);

  const paneOf = (q) =>
    q.target && q.target.paneId ? panes.find((p) => p.paneId === q.target.paneId) : null;
  const cardProps = { onAnswer, onCancel, onDismiss, onGoToTab };

  return (
    <div className="dashboard boards questions">
      <div className="dash-head">
        <div className="board-glyph questions-glyph">
          <PageIcon name="questions" size={22} />
        </div>
        <div className="dash-title">
          <h1>Questions</h1>
          <p>{asking.length || onTheWay ? summary : 'Nothing waits for your answer.'}</p>
        </div>
        <div className="spacer" />
        <button className="icon-btn" title="Refresh now" onClick={onRefresh}>
          ⟳
        </button>
      </div>

      {error && <div className="tasks-warning">Could not read the questions list: {error}</div>}

      {asking.length === 0 && answered.length === 0 && (
        <div className="limit-empty">
          No open questions. A session files one with cockpit-ask; it shows up here with a
          number, and your answer is typed into that session&apos;s tab.
        </div>
      )}

      {asking.map((q) => (
        <QuestionCard
          key={q.n}
          q={q}
          pane={paneOf(q)}
          focused={!!focus && focus.n === q.n}
          focusAt={focus ? focus.at : 0}
          {...cardProps}
        />
      ))}

      {answered.length > 0 && (
        <section className="q-answered">
          <div className="q-answered-head">Answered</div>
          {answered.map((q) =>
            opened.has(q.n) ? (
              <QuestionCard key={q.n} q={q} pane={paneOf(q)} onMinimize={() => toggle(q.n)} {...cardProps} />
            ) : (
              <AnsweredRow key={q.n} q={q} onOpen={() => toggle(q.n)} {...cardProps} />
            )
          )}
        </section>
      )}

      {done.length > 0 && (
        <section className="dash-section">
          <button className="tasks-toggle" onClick={() => setShowDone((v) => !v)}>
            {showDone ? 'Hide' : 'Show'} {done.length} closed in the last 14 days
          </button>
          {showDone && (
            <div className="q-done">
              {done.map((q) => (
                <div className="q-done-row" key={q.n}>
                  <span className="q-num">Q{q.n}</span>
                  <span className="q-done-text" title={q.question}>
                    {q.question}
                  </span>
                  <span className="q-done-how">{closedHow(q)}</span>
                </div>
              ))}
            </div>
          )}
        </section>
      )}
    </div>
  );
}

// How a question left the page, in a few words.
function closedHow(q) {
  const when = (ms) => (ms ? ` ${ago(ms)} ago` : '');
  const c = q.closed || {};
  if (q.state === 'withdrawn') return `withdrawn by the session${when(c.atMs)}${c.note ? `: ${c.note}` : ''}`;
  if (q.state === 'closed') return `answered in its tab${when(c.atMs)}${c.note ? `: ${c.note}` : ''}`;
  if (q.state === 'dismissed') return `dismissed${when(c.atMs)}`;
  if (q.state === 'answered' && q.answer) {
    const a = q.answer;
    const how = a.delivery === 'checked' ? 'typed, not seen arrive' : 'delivered';
    return `${a.text} (${how}${when(a.deliveredAtMs || a.typedAtMs || a.atMs)})`;
  }
  return q.state;
}

// Runs one of the page's actions: busy while it runs, and its error to show.
function useAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);
  async function act(fn) {
    setBusy(true);
    setError(null);
    try {
      await fn();
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    } finally {
      setBusy(false);
    }
  }
  return { busy, error, act };
}

// An answered question, minimized: its number and question, your answer, and
// where the answer is. A click on the question opens the whole card again.
function AnsweredRow({ q, onOpen, onCancel, onDismiss, onGoToTab }) {
  const { busy, error, act } = useAction();
  const toTab = q.target && q.target.kind === 'tab';
  const { cls, text, actions } = deliveryState(q, toTab, { busy, act, onCancel, onDismiss, onGoToTab });
  return (
    <div className={'q-mini ' + cls}>
      <div className="q-mini-top">
        <span className="q-num">Q{q.n}</span>
        <button className="q-mini-q" title="Show the whole question" onClick={onOpen}>
          {q.question}
        </button>
        {actions}
      </div>
      <div className="q-mini-bottom">
        <b className="q-mini-answer" title={q.answer.text}>
          {q.answer.text}
        </b>
        <span className="q-mini-status">{text}</span>
      </div>
      {error && <div className="q-error">{error}</div>}
    </div>
  );
}

function QuestionCard({ q, pane, focused, focusAt, onAnswer, onCancel, onDismiss, onGoToTab, onMinimize }) {
  const [draft, setDraft] = useState('');
  const { busy, error, act } = useAction();
  const cardRef = useRef(null);
  const inputRef = useRef(null);

  // Opened from a tab's question badge: bring this card into view, ready to type.
  useEffect(() => {
    if (!focused) return;
    cardRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    inputRef.current?.focus();
  }, [focused, focusAt]);

  const t = q.target;
  const toTab = t && t.kind === 'tab';
  const pc = projectColor(q.cwd);
  const tabName = pane ? pane.title : 'a Cockpit tab';

  async function send(e) {
    e.preventDefault();
    if (!draft.trim() || busy) return;
    if (await act(() => onAnswer(q.n, draft))) setDraft('');
  }

  return (
    <section
      ref={cardRef}
      className={'q-card' + (focused ? ' focused' : '') + (q.state === 'open' ? ' open' : '')}
    >
      <div className="q-head">
        <span className="q-num">Q{q.n}</span>
        <h2 className="q-text">{q.question}</h2>
        <span className="q-when" title={new Date(q.askedAtMs || 0).toLocaleString()}>
          asked {ago(q.askedAtMs) ? `${ago(q.askedAtMs)} ago` : 'just now'}
        </span>
        {onMinimize && (
          <button className="task-act" title="Back to one line" onClick={onMinimize}>
            minimize
          </button>
        )}
      </div>

      <div className="q-to">
        <span
          className="project-tag"
          style={{ color: pc.fg, background: pc.bg, borderColor: pc.border }}
          title={q.cwd}
        >
          {projectName(q.cwd)}
        </span>
        {toTab ? (
          <>
            <span>
              The answer goes to the <b className="q-tab">{tabName}</b> {t.chat ? 'chat ' : ''}tab
            </span>
            <span className="board-sep">·</span>
            <span className="board-name">{q.name || q.sessionId.slice(0, 8)}</span>
            <button className="task-act" onClick={() => onGoToTab(t.paneId)}>
              go to tab
            </button>
          </>
        ) : (
          <>
            <span>
              Asked by <span className="board-name">{q.name || q.sessionId.slice(0, 8)}</span>
            </span>
          </>
        )}
      </div>

      {q.detail && <div className="q-detail">{q.detail}</div>}

      {q.state === 'open' && !toTab && (
        <div className="q-stuck">
          {t && t.kind === 'outside'
            ? `This session runs outside Cockpit (${t.name}), so Cockpit can't type into it. Answer it in its own window, then dismiss this.`
            : t && t.paneId
              ? 'The tab that asked now runs another session (/clear or /resume), so the session that asked is not running. Nothing can take the answer.'
              : 'The session that asked has ended, so nothing can take the answer.'}
          <button className="task-act" disabled={busy} onClick={() => act(() => onDismiss(q.n))}>
            dismiss
          </button>
        </div>
      )}

      {q.state === 'open' && toTab && (
        <>
          {q.options && q.options.length > 0 && (
            <div className="q-options">
              {q.options.map((o) => (
                <button
                  key={o}
                  className={'q-option' + (draft === o ? ' picked' : '')}
                  title="Fill this in as your answer"
                  onClick={() => {
                    setDraft(o);
                    inputRef.current?.focus();
                  }}
                >
                  {o}
                </button>
              ))}
            </div>
          )}
          <form className="q-answer" onSubmit={send}>
            <input
              ref={inputRef}
              className="q-input"
              value={draft}
              maxLength={500}
              placeholder={`Your answer to Q${q.n}`}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Escape') setDraft('');
              }}
            />
            <button type="submit" className="q-send" disabled={!draft.trim() || busy}>
              Send
            </button>
            <button
              type="button"
              className="task-act"
              title="Take it off the list without answering. Nothing is typed into the tab."
              disabled={busy}
              onClick={() => act(() => onDismiss(q.n))}
            >
              dismiss
            </button>
          </form>
          <div className="q-preview">
            <span>Types into &ldquo;{tabName}&rdquo;:</span>
            <code>{typedLine(q.n, q.question, draft || '...')}</code>
          </div>
          {t.hold && <div className="q-note">Right now: {t.hold}</div>}
        </>
      )}

      {q.state === 'answered' && q.answer && (
        <Delivery q={q} toTab={toTab} busy={busy} act={act} onCancel={onCancel} onDismiss={onDismiss} onGoToTab={onGoToTab} />
      )}

      {error && <div className="q-error">{error}</div>}
    </section>
  );
}

// Where your answer is, in a card.
function Delivery({ q, toTab, ...how }) {
  const { cls, text, actions } = deliveryState(q, toTab, how);
  return (
    <div className={'q-delivery ' + cls}>
      <div className="q-given">
        Your answer: <b>{q.answer.text}</b>
      </div>
      <div className="q-status">
        <span>{text}</span>
        {actions}
      </div>
    </div>
  );
}

// Where your answer is: waiting for the tab, typed, delivered, or lost. `cls`
// colors it, `actions` are what you can do about it.
function deliveryState(q, toTab, { busy, act, onCancel, onDismiss, onGoToTab }) {
  const a = q.answer;
  const t = q.target;
  const paneId = (t && t.paneId) || null;
  let cls = 'wait';
  let text;
  let actions = null;
  if (a.delivery === 'pending') {
    if (toTab) {
      text = t.hold || 'Typing it into the tab now.';
      actions = (
        <>
          {paneId && (
            <button className="task-act" onClick={() => onGoToTab(paneId)}>
              go to tab
            </button>
          )}
          <button
            className="task-act"
            title="Take your answer back before it is typed. The question opens again."
            disabled={busy}
            onClick={() => act(() => onCancel(q.n))}
          >
            take back
          </button>
        </>
      );
    } else {
      cls = 'bad';
      text = "It can't be typed: the session that asked is no longer running in a Cockpit tab.";
      actions = (
        <button className="task-act" disabled={busy} onClick={() => act(() => onDismiss(q.n))}>
          dismiss
        </button>
      );
    }
  } else if (a.delivery === 'typed') {
    text = `Typed into the tab at ${clock(a.typedAtMs)}. Waiting to see it arrive in the session.`;
  } else if (a.delivery === 'delivered') {
    cls = 'ok';
    text = `Delivered at ${clock(a.deliveredAtMs)}.`;
  } else if (a.delivery === 'unconfirmed') {
    cls = 'bad';
    text = `Typed at ${clock(a.typedAtMs)}, but it has not shown up in the session. Open the tab and check: it may sit unsent in the prompt.`;
    actions = (
      <>
        {paneId && (
          <button className="task-act" onClick={() => onGoToTab(paneId)}>
            go to tab
          </button>
        )}
        <button
          className="task-act"
          title="You have looked at the tab: take this off the list."
          disabled={busy}
          onClick={() => act(() => onDismiss(q.n))}
        >
          checked
        </button>
      </>
    );
  } else {
    text = a.delivery;
  }
  return { cls, text, actions };
}
