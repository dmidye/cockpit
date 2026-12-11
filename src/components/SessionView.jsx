import { useEffect, useRef, useState } from 'react';
import Message from './Message';
import Composer from './Composer';
import ModeToggle from './ModeToggle';
import { projectName, projectColor } from '../lib/project';
import { autoCompactThreshold } from '../lib/config';

export default function SessionView({
  pane,
  home,
  models,
  onSend,
  onStop,
  onEditQueued,
  onRemoveQueued,
  onPatch,
  onPickFolder,
  onToggleMode,
  autoCompact,
  onToggleAutoCompact,
}) {
  const scrollRef = useRef(null);
  // Whether the user is "following" the bottom. Only a real user scroll flips
  // this — so a big multi-line chunk of streamed output can't break autoscroll.
  const stick = useRef(true);
  const [atBottom, setAtBottom] = useState(true);

  function onScroll() {
    const el = scrollRef.current;
    if (!el) return;
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
    stick.current = nearBottom;
    setAtBottom(nearBottom);
  }

  function jumpToLastPrompt() {
    const el = scrollRef.current;
    if (!el) return;
    const users = el.querySelectorAll('.msg-user:not(.queued)');
    const last = users[users.length - 1];
    if (last) last.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  useEffect(() => {
    const el = scrollRef.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [pane.blocks, pane.liveText, pane.running, pane.queue]);

  const shortCwd =
    home && pane.cwd && pane.cwd.startsWith(home) ? '~' + pane.cwd.slice(home.length) : pane.cwd;

  const empty = pane.blocks.length === 0 && !pane.liveText;
  const pcolor = projectColor(pane.cwd);

  return (
    <div className="session">
      <div className="session-header">
        <div className="header-left">
          <span
            className="project-tag"
            style={{ color: pcolor.fg, background: pcolor.bg, borderColor: pcolor.border }}
            title={pane.cwd}
          >
            {projectName(pane.cwd)}
          </span>
          <button className="cwd-btn" onClick={onPickFolder} title="Choose working folder">
            <span className="folder-ic" aria-hidden>
              ⌗
            </span>
            <span className="cwd-text">{shortCwd || 'Choose folder…'}</span>
          </button>
        </div>
        <div className="session-meta">
          <ModeToggle mode={pane.mode} onToggle={onToggleMode} />
          {pane.contextTokens > 0 && (
            <ContextBar
              tokens={pane.contextTokens}
              ctxWindow={pane.contextWindow || 200000}
              compactAt={autoCompact ? autoCompactThreshold(pane.contextWindow) : null}
            />
          )}
          <button
            onClick={onToggleAutoCompact}
            title={
              autoCompact
                ? `Auto-compact ON — context is compacted near ${Math.round(
                    autoCompactThreshold(pane.contextWindow) / 1000
                  )}k tokens to keep usage bounded (like the terminal). Click to disable.`
                : 'Auto-compact OFF — context grows unbounded toward the model ceiling (much higher usage). Click to enable.'
            }
            style={{
              font: 'inherit',
              fontSize: 11,
              color: autoCompact ? '#3fb950' : '#8b949e',
              background: 'transparent',
              border: '1px solid #30363d',
              borderRadius: 6,
              padding: '1px 6px',
              cursor: 'pointer',
              lineHeight: 1.4,
            }}
          >
            ⟳ {autoCompact ? 'on' : 'off'}
          </button>
          {pane.sessionId && (
            <span className="sid" title={pane.sessionId}>
              {pane.sessionId.slice(0, 8)}
            </span>
          )}
        </div>
      </div>

      <div className="transcript-wrap">
        <div className="transcript" ref={scrollRef} onScroll={onScroll}>
        {empty && (
          <div className="transcript-empty">
            <img src="/logo.png" className="app-logo" alt="" />
            <h2>{pane.sessionId ? 'Session loaded' : 'New session'}</h2>
            <p>{shortCwd ? `Working in ${shortCwd}` : 'Pick a working folder, then send a message.'}</p>
          </div>
        )}

        {pane.blocks.map((b) => (
          <Message key={b.id} block={b} toolNames={pane.toolNames} onAnswer={onSend} />
        ))}

        {pane.liveText && (
          <Message
            block={{ id: 'live', type: 'assistant-text', text: pane.liveText, streaming: true }}
            toolNames={pane.toolNames}
          />
        )}

        {pane.running && !pane.liveText && (
          <div className="working-row">
            <span className="spinner" />
            <span>working…</span>
          </div>
        )}

        {(pane.queue || []).map((q, i) => (
          <QueuedMessage
            key={`q-${i}`}
            text={q}
            onEdit={(t) => onEditQueued(i, t)}
            onRemove={() => onRemoveQueued(i)}
          />
        ))}
        </div>
        {!atBottom && pane.blocks.some((b) => b.type === 'user-text') && (
          <button className="jump-btn" onClick={jumpToLastPrompt} title="Scroll to your last prompt">
            ↥ last prompt
          </button>
        )}
      </div>

      <Composer pane={pane} models={models} onSend={onSend} onStop={onStop} onPatch={onPatch} />
    </div>
  );
}

function fmt(n) {
  n = n || 0;
  return n >= 1000 ? (n / 1000).toFixed(1) + 'k' : String(n);
}

function fmtTok(n) {
  n = n || 0;
  if (n >= 1e6) return (n / 1e6).toFixed(1) + 'M';
  if (n >= 1e3) return Math.round(n / 1e3) + 'k';
  return String(n);
}

function ContextBar({ tokens, ctxWindow, compactAt }) {
  // Fill against the auto-compact threshold (when on) rather than the raw
  // window — on a 1M-context model a window-relative bar stays green while
  // you burn through huge context, which is exactly what hid the problem.
  const cap = compactAt || ctxWindow || 200000;
  const pct = Math.min(100, (tokens / cap) * 100);
  const color = pct >= 90 ? '#f85149' : pct >= 65 ? '#d29922' : '#3fb950';
  const title = compactAt
    ? `Context: ${fmtTok(tokens)} tokens · auto-compacts near ${fmtTok(compactAt)}`
    : `Context: ${fmtTok(tokens)} of ${fmtTok(ctxWindow || 200000)} window (auto-compact off)`;
  return (
    <span className="ctx-bar" title={title}>
      <span className="ctx-track">
        <span className="ctx-fill" style={{ width: `${pct}%`, background: color }} />
      </span>
      <span className="ctx-pct">{fmtTok(tokens)}</span>
    </span>
  );
}

function QueuedMessage({ text, onEdit, onRemove }) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(text);

  function startEdit() {
    setDraft(text);
    setEditing(true);
  }
  function commit() {
    setEditing(false);
    if (draft.trim() !== text.trim()) onEdit(draft);
  }
  function onKey(e) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      commit();
    } else if (e.key === 'Escape') {
      e.preventDefault();
      setEditing(false);
    }
  }

  if (editing) {
    return (
      <div className="msg msg-user queued">
        <textarea
          className="queued-edit"
          value={draft}
          autoFocus
          rows={Math.min(6, Math.max(2, draft.split('\n').length))}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={onKey}
          onBlur={commit}
        />
      </div>
    );
  }

  return (
    <div className="msg msg-user queued">
      <div className="bubble" onDoubleClick={startEdit} title="Double-click to edit">
        <span className="queued-text">{text}</span>
        <span className="queued-tag">queued</span>
        <span className="queued-actions">
          <button title="Edit" onClick={startEdit}>
            ✎
          </button>
          <button title="Remove from queue" onClick={onRemove}>
            ×
          </button>
        </span>
      </div>
    </div>
  );
}
