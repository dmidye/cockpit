// Per-session switch: readable chat vs. full interactive terminal.
export default function ModeToggle({ mode, onToggle }) {
  const isTerm = mode === 'terminal';
  return (
    <div
      className="mode-toggle"
      title="Chat: readable, ⇧⏎ for new lines. Terminal: real Claude Code — all slash commands (/mcp, /agents…)."
    >
      <button
        className={!isTerm ? 'active' : ''}
        onClick={() => {
          if (isTerm) onToggle();
        }}
      >
        Chat
      </button>
      <button
        className={isTerm ? 'active' : ''}
        onClick={() => {
          if (!isTerm) onToggle();
        }}
      >
        Terminal
      </button>
    </div>
  );
}
