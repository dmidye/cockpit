import { useRef } from 'react';
import TerminalView from './TerminalView';
import ModeToggle from './ModeToggle';
import { projectName, projectColor } from '../lib/project';
import * as engine from '../lib/engine';

// One session = a header + an embedded interactive Claude Code terminal.
export default function TerminalSession({
  pane,
  active,
  home,
  onPickFolder,
  onRestart,
  onToggleMode,
}) {
  const termRef = useRef(null);
  const shortCwd =
    home && pane.cwd && pane.cwd.startsWith(home) ? '~' + pane.cwd.slice(home.length) : pane.cwd;
  const pc = projectColor(pane.cwd);

  // Get an image path (file picker or region screenshot) and type it into the
  // live prompt at the cursor — the terminal's Claude then Reads it. Mirrors the
  // chat composer's 📎 / 📸, but delivers the path as terminal input instead of a
  // message string. Spaced paths are quoted so they stay a single token.
  async function insertImage(getPath) {
    try {
      const p = await getPath();
      if (!p) return; // cancelled / nothing captured
      const ref = /\s/.test(p) ? `'${p}'` : p;
      await engine.ptyWrite(pane.paneId, ref + ' ');
      termRef.current?.focus();
    } catch {
      /* cancelled / unavailable */
    }
  }

  return (
    <div className="session">
      <div className="session-header">
        <div className="header-left">
          <span
            className="project-tag"
            style={{ color: pc.fg, background: pc.bg, borderColor: pc.border }}
            title={pane.cwd}
          >
            {projectName(pane.cwd)}
          </span>
          <button
            className="cwd-btn"
            onClick={onPickFolder}
            title="Choose working folder (restarts the session here)"
          >
            <span className="folder-ic" aria-hidden>
              ⌗
            </span>
            <span className="cwd-text">{shortCwd || 'Choose folder…'}</span>
          </button>
        </div>
        <div className="session-meta">
          <ModeToggle mode={pane.mode} onToggle={onToggleMode} />
          {pane.sessionId && (
            <span className="sid" title={pane.sessionId}>
              {pane.sessionId.slice(0, 8)}
            </span>
          )}
          <button
            className="icon-btn sm"
            title="Screenshot a region and insert its path"
            onClick={() => insertImage(engine.captureScreenshot)}
          >
            📸
          </button>
          <button
            className="icon-btn sm"
            title="Attach an image file — inserts its path at the cursor"
            onClick={() => insertImage(engine.pickImage)}
          >
            📎
          </button>
          <button className="icon-btn sm" title="Restart Claude in this session" onClick={onRestart}>
            ⟳
          </button>
        </div>
      </div>
      {/* keying by epoch lets a restart / folder change remount the terminal */}
      <TerminalView ref={termRef} key={pane.epoch || 0} pane={pane} active={active} />
    </div>
  );
}
