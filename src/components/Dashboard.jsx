// Home screen: plan-limit progress bars (from `claude /usage`) + light activity.
import { useState, useEffect } from 'react';
import * as engine from '../lib/engine';

const EFFORT_LEVELS = ['low', 'medium', 'high', 'xhigh', 'max'];

export default function Dashboard({ limits, stats, loading, onRefresh, onNew }) {
  const lim = limits?.limits || [];
  const notes = limits?.notes || [];
  const daily = (stats?.daily || []).slice(-14);
  const maxTurns = Math.max(1, ...daily.map((d) => d.turns));

  const [effort, setEffort] = useState(null);
  useEffect(() => {
    engine.getEffortLevel().then(setEffort).catch(() => {});
  }, []);
  function changeEffort(level) {
    setEffort(level); // optimistic
    engine.setEffortLevel(level).catch(() => {});
  }

  return (
    <div className="dashboard">
      <div className="dash-head">
        <img src="/logo.png" className="app-logo" alt="" />
        <div className="dash-title">
          <h1>Usage</h1>
          <p>Your Claude plan limits</p>
        </div>
        <div className="spacer" />
        <button className="icon-btn" title="Refresh from /usage" onClick={onRefresh}>
          {loading ? '·' : '⟳'}
        </button>
        <button className="primary" onClick={onNew}>
          + New session
        </button>
      </div>

      <section className="dash-section">
        <h2>Plan limits</h2>
        {lim.length ? (
          <div className="limit-list">
            {lim.map((l, i) => (
              <LimitBar key={i} label={l.label} percent={l.percent} resets={l.resets} />
            ))}
          </div>
        ) : (
          <div className="limit-empty">
            {loading ? (
              <>
                <span className="spinner" /> checking your limits…
              </>
            ) : (
              limits?.error || 'No limit data available.'
            )}
          </div>
        )}
      </section>

      <section className="dash-section">
        <h2>Reasoning effort</h2>
        <div className="effort-row">
          {EFFORT_LEVELS.map((l) => (
            <button
              key={l}
              className={'effort-opt' + (effort === l ? ' sel' : '')}
              onClick={() => changeEffort(l)}
            >
              {l}
            </button>
          ))}
        </div>
        <p className="effort-note">
          Every session Cockpit starts (chat and terminal) launches with <code>--effort</code> at
          this level; <code>/effort</code> still changes it mid-session. Higher = more thinking
          tokens every turn (more usage). Takes effect on newly started sessions.
        </p>
      </section>

      {notes.length > 0 && (
        <section className="dash-section">
          <h2>What's contributing</h2>
          <ul className="usage-notes">
            {notes.map((n, i) => (
              <li key={i} className={/^last /i.test(n) ? 'note-head' : 'note-item'}>
                {n}
              </li>
            ))}
          </ul>
        </section>
      )}

      {daily.length > 0 && (
        <section className="dash-section">
          <h2>Activity · last {daily.length} days</h2>
          <div className="day-bars">
            {daily.map((d) => (
              <div className="day-col" key={d.date} title={`${d.date} — ${d.turns} messages`}>
                <div className="day-bar-wrap">
                  <div
                    className="day-bar"
                    style={{ height: `${Math.max(3, (d.turns / maxTurns) * 100)}%` }}
                  />
                </div>
                <div className="day-x">{d.date.slice(8)}</div>
              </div>
            ))}
          </div>
        </section>
      )}
    </div>
  );
}

function LimitBar({ label, percent, resets }) {
  const color = percent >= 85 ? '#f85149' : percent >= 60 ? '#d29922' : '#3fb950';
  return (
    <div className="limit-row">
      <div className="limit-head">
        <span className="limit-label">{label}</span>
        <span className="limit-pct" style={{ color }}>
          {percent}%
        </span>
      </div>
      <div className="limit-track">
        <div
          className="limit-fill"
          style={{ width: `${Math.min(100, Math.max(2, percent))}%`, background: color }}
        />
      </div>
      {resets && <div className="limit-reset">resets {resets}</div>}
    </div>
  );
}
