import { useEffect, useRef, forwardRef, useImperativeHandle } from 'react';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { listen } from '@tauri-apps/api/event';
import { invoke } from '@tauri-apps/api/core';
import '@xterm/xterm/css/xterm.css';

const THEME = {
  background: '#0d1117',
  foreground: '#e6edf3',
  cursor: '#58a6ff',
  cursorAccent: '#0d1117',
  selectionBackground: 'rgba(88,166,255,0.30)',
  black: '#484f58',
  red: '#ff7b72',
  green: '#3fb950',
  yellow: '#d29922',
  blue: '#58a6ff',
  magenta: '#bc8cff',
  cyan: '#39c5cf',
  white: '#b1bac4',
  brightBlack: '#6e7681',
  brightRed: '#ffa198',
  brightGreen: '#56d364',
  brightYellow: '#e3b341',
  brightBlue: '#79c0ff',
  brightMagenta: '#d2a8ff',
  brightCyan: '#56d4dd',
  brightWhite: '#f0f6fc',
};

function b64ToBytes(b64) {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

// Embeds an interactive `claude` process (real Claude Code TUI) for one pane.
const TerminalView = forwardRef(function TerminalView({ pane, active }, ref) {
  const hostRef = useRef(null);
  const termRef = useRef(null);
  const fitRef = useRef(null);

  // Let the session header (📎 / 📸 buttons) refocus the live terminal.
  useImperativeHandle(
    ref,
    () => ({
      focus: () => {
        try {
          termRef.current?.focus();
        } catch {
          /* not ready */
        }
      },
    }),
    []
  );

  useEffect(() => {
    const term = new Terminal({
      fontFamily: "'SF Mono','JetBrains Mono','Fira Code',Menlo,Consolas,monospace",
      fontSize: 12.5,
      lineHeight: 1.2,
      theme: THEME,
      cursorBlink: true,
      allowProposedApi: true,
      scrollback: 10000,
      macOptionIsMeta: true,
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(hostRef.current);
    try {
      fit.fit();
    } catch {
      /* not visible yet */
    }
    termRef.current = term;
    fitRef.current = fit;

    let sawOutput = false;
    const unlisten = listen('pty-output', (e) => {
      if (e.payload.paneId !== pane.paneId) return;
      term.write(b64ToBytes(e.payload.data));
      // If this terminal was opened to run a skill, inject it once the claude
      // TUI has started rendering (first output) + a beat to finish booting.
      if (!sawOutput) {
        sawOutput = true;
        if (pane.pendingCommand) {
          const cmd = pane.pendingCommand;
          setTimeout(() => {
            invoke('pty_write', { paneId: pane.paneId, data: cmd + '\r' }).catch(() => {});
          }, 900);
        }
      }
    });

    const onData = term.onData((d) => {
      invoke('pty_write', { paneId: pane.paneId, data: d }).catch(() => {});
    });

    // Fresh terminals spawn with no id, so claude generates + persists + registers
    // its own session (interactive `--session-id` sessions don't persist). A pane
    // we already know the id for (restart / resume) is resumed via that id, unless
    // another process is running it, which Rust refuses and the catch below shows.
    // The app discovers a fresh session's generated id from its registry file (see
    // App's tab-naming loop calling engine.ptySessionId).
    invoke('pty_spawn', {
      paneId: pane.paneId,
      cwd: pane.cwd || '',
      sessionId: pane.sessionId || null,
      cols: term.cols || 80,
      rows: term.rows || 24,
    }).catch((err) => term.write(`\r\n\x1b[31mFailed to start claude: ${err}\x1b[0m\r\n`));

    const doFit = () => {
      try {
        fit.fit();
        invoke('pty_resize', {
          paneId: pane.paneId,
          rows: term.rows,
          cols: term.cols,
        }).catch(() => {});
      } catch {
        /* hidden */
      }
    };
    const ro = new ResizeObserver(doFit);
    if (hostRef.current) ro.observe(hostRef.current);

    return () => {
      ro.disconnect();
      onData.dispose();
      unlisten.then((f) => f()).catch(() => {});
      invoke('pty_kill', { paneId: pane.paneId }).catch(() => {});
      term.dispose();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pane.paneId]);

  // xterm can't measure inside a hidden (display:none) container, so refit + focus
  // whenever this pane becomes the active one.
  useEffect(() => {
    if (!active || !termRef.current || !fitRef.current) return;
    const t = setTimeout(() => {
      try {
        fitRef.current.fit();
        invoke('pty_resize', {
          paneId: pane.paneId,
          rows: termRef.current.rows,
          cols: termRef.current.cols,
        }).catch(() => {});
        termRef.current.focus();
      } catch {
        /* noop */
      }
    }, 30);
    return () => clearTimeout(t);
  }, [active, pane.paneId]);

  return <div className="terminal-host" ref={hostRef} onMouseDown={() => termRef.current?.focus()} />;
});

export default TerminalView;
