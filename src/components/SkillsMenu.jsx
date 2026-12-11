import { useEffect, useMemo, useRef, useState } from 'react';

// Every skill and slash command, in one dropdown at the right of the title bar. It
// replaced a row of pills that wrapped onto several lines. Type to filter, the
// arrow keys to move, Enter to run. A skill runs in the tab on screen, or in a new
// session when a page is showing; one that takes arguments asks for them first.
export default function SkillsMenu({ skills, target, onRun }) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [index, setIndex] = useState(0);
  const rootRef = useRef(null);
  const listRef = useRef(null);
  // What had focus before the menu opened (a terminal, usually), to give it back.
  const returnFocus = useRef(null);

  function show() {
    returnFocus.current = document.activeElement;
    setQuery('');
    setIndex(0);
    setOpen(true);
  }
  function hide() {
    setOpen(false);
    const el = returnFocus.current;
    returnFocus.current = null;
    if (el && typeof el.focus === 'function') setTimeout(() => el.focus(), 0);
  }

  // A click outside closes it, and so does leaving the window.
  useEffect(() => {
    if (!open) return;
    const onDown = (e) => {
      if (rootRef.current && !rootRef.current.contains(e.target)) setOpen(false);
    };
    const onBlur = () => setOpen(false);
    document.addEventListener('mousedown', onDown);
    window.addEventListener('blur', onBlur);
    return () => {
      document.removeEventListener('mousedown', onDown);
      window.removeEventListener('blur', onBlur);
    };
  }, [open]);

  // Names that start with what you typed lead, then names that contain it, then
  // descriptions that do.
  const shown = useMemo(() => {
    const q = query.trim().toLowerCase().replace(/^\//, '');
    if (!q) return skills;
    const rank = (s) => {
      const name = s.name.toLowerCase();
      if (name.startsWith(q)) return 0;
      if (name.includes(q)) return 1;
      if ((s.description || '').toLowerCase().includes(q)) return 2;
      return -1;
    };
    return skills
      .map((s) => [rank(s), s])
      .filter(([r]) => r >= 0)
      .sort((a, b) => a[0] - b[0])
      .map(([, s]) => s);
  }, [skills, query]);

  useEffect(() => setIndex(0), [query]);
  useEffect(() => {
    const el = listRef.current && listRef.current.querySelector('.skills-menu-item.on');
    if (el) el.scrollIntoView({ block: 'nearest' });
  }, [index, open]);

  function run(s) {
    hide();
    onRun(s);
  }

  function onKey(e) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setIndex((i) => Math.min(i + 1, shown.length - 1));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setIndex((i) => Math.max(i - 1, 0));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (shown[index]) run(shown[index]);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      hide();
    }
  }

  if (!skills || skills.length === 0) return null;

  return (
    <div className="skills-menu" ref={rootRef}>
      <button
        className={'skills-menu-btn' + (open ? ' open' : '')}
        // A click must not move focus to the button, or the terminal it came
        // from would not get it back.
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => (open ? hide() : show())}
        title="Run one of your Claude Code skills or slash commands"
      >
        <span className="skills-menu-slash">/</span>
        Skills
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <path d="M2 3.5l3 3 3-3" fill="none" stroke="currentColor" strokeWidth="1.4" />
        </svg>
      </button>
      {open && (
        <div className="skills-menu-pop" role="menu">
          <input
            className="skills-menu-filter"
            autoFocus
            placeholder={`Filter ${skills.length} skills`}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={onKey}
          />
          <div className="skills-menu-list" ref={listRef}>
            {shown.map((s, i) => (
              <button
                key={`${s.scope}:${s.source}:${s.name}`}
                className={'skills-menu-item' + (i === index ? ' on' : '')}
                role="menuitem"
                onMouseEnter={() => setIndex(i)}
                onClick={() => run(s)}
                title={s.description || `/${s.name}`}
              >
                <span className="skills-menu-name">
                  /{s.name}
                  {s.takesArgs && (
                    <span className="skills-menu-args"> {s.argumentHint || '...'}</span>
                  )}
                </span>
                {s.scope === 'project' && <span className="skills-menu-scope">project</span>}
                {s.description && <span className="skills-menu-desc">{s.description}</span>}
              </button>
            ))}
            {shown.length === 0 && (
              <div className="skills-menu-empty">No skill matches "{query}".</div>
            )}
          </div>
          <div className="skills-menu-foot">Runs in {target}</div>
        </div>
      )}
    </div>
  );
}
