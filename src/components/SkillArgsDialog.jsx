import { useState, useEffect, useRef } from 'react';

// Prompt for a skill's arguments before running it. Shown when a skill declares
// an argument-hint (or references $ARGUMENTS). Enter runs, Escape cancels.
export default function SkillArgsDialog({ skill, onRun, onCancel }) {
  const [value, setValue] = useState('');
  const inputRef = useRef(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  useEffect(() => {
    const onKey = (e) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onCancel();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onCancel]);

  if (!skill) return null;

  function submit(e) {
    e.preventDefault();
    onRun(value);
  }

  return (
    <div className="modal-overlay" onMouseDown={onCancel}>
      <form className="modal skill-dialog" onMouseDown={(e) => e.stopPropagation()} onSubmit={submit}>
        <div className="skill-dialog-title">
          Run <code>/{skill.name}</code>
        </div>
        {skill.description && <div className="skill-dialog-desc">{skill.description}</div>}
        <input
          ref={inputRef}
          className="skill-dialog-input"
          value={value}
          onChange={(e) => setValue(e.target.value)}
          placeholder={skill.argumentHint || 'Arguments…'}
          spellCheck={false}
        />
        {skill.argumentHint && (
          <div className="skill-dialog-hint">
            Expected: <code>{skill.argumentHint}</code>
          </div>
        )}
        <div className="skill-dialog-actions">
          <button type="button" className="btn-secondary" onClick={onCancel}>
            Cancel
          </button>
          <button type="submit" className="btn-primary">
            Run ⏎
          </button>
        </div>
      </form>
    </div>
  );
}
