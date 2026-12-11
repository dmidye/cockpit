# Claude Cockpit — Design Doc

A lightweight, native-feeling macOS desktop app for driving **Claude Code** across
multiple simultaneous sessions. It's a homemade alternative to the Claude desktop
app — same capabilities, a fraction of the weight.

> Working name: **Claude Cockpit**. Easy to rename: change `productName`/`identifier`
> in `src-tauri/tauri.conf.json`, the window title, and the `name` in `package.json`.

---

## 1. Motivation

| Option today | Problem |
|---|---|
| Claude **desktop app** | Electron — ships a full Chromium + GPU/helper processes per window. Heavy enough to make the machine unusable. |
| **Terminal** (`claude`) | Light, but no session browser, no multi-session UI, no point-and-click ergonomics. |

**The insight:** the cost of the Claude desktop app is the *Electron UI shell*, not the
`claude` engine itself — running `claude` in a terminal is perfectly acceptable. So we
keep the engine (one `claude` process per session, same cost as the terminal) and
replace the *shell* with **Tauri**, which uses macOS's built-in WebView (WKWebView)
instead of bundling Chromium. UI overhead drops from "hundreds of MB / multiple
processes" to "a thin native window."

---

## 2. Goals / Non-goals

**Goals**
- Native macOS look & feel (overlay traffic-light title bar, system fonts, dark theme).
- **Impeccable session management** — browse, resume, fork, search every past session.
- **Multiple concurrent sessions** running at once, as tabs.
- Feature parity with the desktop app: streaming chat, tool-use display, plan mode,
  model selection, MCP, cost/token tracking, attachments, file mentions.
- Light enough to leave open all day.

**Non-goals (for now)**
- Computer use, mobile dispatch, cloud-scheduled routines (desktop/cloud-tied, not
  exposed to a local GUI).
- Windows/Linux builds (macOS-first; Tauri makes this portable later).

---

## 3. Architecture

```
┌──────────────────────────────────────────────────────────────┐
│  Tauri window (WKWebView)                                      │
│  ┌────────────────────────────────────────────────────────┐   │
│  │  React frontend (src/)                                  │   │
│  │   • TitleBar, SessionTabs  • Sidebar (session browser)  │   │
│  │   • SessionView (transcript)  • Composer (input)        │   │
│  │   • useClaudeSession hook: listen to per-pane events    │   │
│  └───────────────▲───────────────────────┬────────────────┘   │
│        Tauri events │                     │ invoke()           │
│  ┌──────────────────┴─────────────────────▼────────────────┐  │
│  │  Rust core (src-tauri/)                                  │  │
│  │   • start_message / stop_message                         │  │
│  │   • list_sessions / read_session                         │  │
│  │   • pick_directory                                       │  │
│  │   • SessionManager state (pane_id -> child process)      │  │
│  └───────────────┬──────────────────────────────────────────┘ │
└──────────────────┼─────────────────────────────────────────────┘
                   │ spawn (tokio::process), one per session
        ┌──────────▼──────────┐        reads/writes
        │  claude CLI          │  ───────────────────►  ~/.claude/projects/
        │  --output-format       │                        <cwd>/<session_id>.jsonl
        │  stream-json           │
        └──────────────────────┘
```

**Self-contained:** the frontend is bundled (`frontendDist`), and all subprocess work
lives in **Rust commands**, not in a dev server. The app runs with nothing else open.

### 3.1 Engine integration — decision

Two ways to drive Claude Code (see also the analysis that preceded this):

- **(A) Raw `claude` CLI with `--output-format stream-json`** ← *chosen for v1*
  Spawn one process per turn/session from Rust, parse the newline-delimited JSON event
  stream, forward events to the UI. Lightest possible; language-clean from Rust;
  session persistence is free (the CLI writes the JSONL transcripts).
- **(B) Node sidecar running the Agent SDK** ← *planned for permission UX (Phase 3)*
  The SDK gives a clean `canUseTool` callback for interactive tool-approval dialogs.
  We migrate the permission layer here once the core is solid.

We start with (A) because it de-risks the whole architecture in an afternoon and needs
no extra runtime. The one thing (A) doesn't hand us for free is **interactive
per-tool approval** (see §6).

### 3.2 Turn model

Each user message spawns a fresh `claude` invocation:

- **First message** (new session): `claude -p "<prompt>" --output-format stream-json --verbose [--model …] [--permission-mode …]`. We capture the `session_id` from the `system/init` event.
- **Subsequent messages**: `claude --resume <session_id> -p "<prompt>" --output-format stream-json --verbose …`

Spawn-per-turn (vs. one long-lived process fed over stdin) is simpler and very robust:
every turn is isolated, continuity comes from `--resume`, and a crash never corrupts a
live process. Later we can switch to a persistent process with
`--input-format stream-json` if respawn latency matters.

---

## 4. Session management (the headline feature)

The **source of truth already lives on disk**: every Claude Code session is a JSONL
transcript at `~/.claude/projects/<encoded-cwd>/<session_id>.jsonl`. Our app is a
*reader/indexer* over that directory plus a *subprocess orchestrator* — we never own the
data, so nothing is lost if the app or a process dies.

- **Index/browse** — `list_sessions` walks `~/.claude/projects/**`, parses each
  transcript's first user message (title), timestamps, message count, and the decoded
  working directory. Returned sorted by recency, grouped by project in the sidebar.
- **Resume correctly** — resume is **scoped to the working directory** the session was
  created in. We persist each session's `cwd` and always relaunch from it; otherwise
  `--resume` fails with "no conversation found." This is the crux of reliability.
- **Live vs. historical** — same JSONL either way. A live session has a running child;
  reopening a closed one is just `--resume`. The UI unifies them.
- **Read transcript** — `read_session` returns the full parsed JSONL so the UI can
  render history when you open a past session.
- **Persisted UI state** — open tabs, last cwd, model, permission mode, sidebar width
  (localStorage now; small SQLite index later for fast cross-session search).
- **Fork/branch, rename, delete, full-text search** — roadmap; all are cheap operations
  over the on-disk transcripts.

---

## 5. Multiple concurrent sessions

Each session = one tab = one `claude` subprocess with its own `session_id`, `cwd`, and
event channel (`claude://event/<pane_id>`). They don't share in-memory state. The Rust
`SessionManager` holds `pane_id -> child` so any tab can be stopped independently. No
locking needed — the CLI handles concurrent writes to `~/.claude/projects`.

---

## 6. Permissions strategy

In headless (`-p`) mode there's no interactive approval prompt. v1 exposes a
**permission-mode selector** in the composer:

- `default` — standard rules from your settings
- `acceptEdits` — auto-approve edits + common FS ops (good default for flow)
- `plan` — read-only; propose changes without applying
- `bypassPermissions` — "YOLO", no checks (use deliberately)

**Caveat (documented honestly):** true *interactive per-tool approval dialogs* —
"Claude wants to run `rm -rf …`, Allow/Deny?" — require either the stream-json **control
protocol** (bidirectional) or the **Agent SDK's `canUseTool`** callback. That's Phase 3
(§3.1 option B). Until then, you choose a mode up front, exactly like
`claude -p --permission-mode …` in a script.

---

## 7. Native macOS feel

- `titleBarStyle: "Overlay"` + `hiddenTitle: true` — traffic-light buttons float over our
  own header bar (the Linear/VS Code look), with a `-webkit-app-region: drag` region.
- System font stack (`-apple-system, BlinkMacSystemFont, …`) and a GitHub-dark palette.
- Native scrollbars, 13px base, antialiased text.
- **Enhancement (fast follow):** window **vibrancy** (frosted-glass sidebar) via the
  `window-vibrancy` crate + `transparent: true`. Left out of the first build to keep it
  low-risk; it's a small, isolated addition.

---

## 8. Tech stack

| Layer | Choice | Notes |
|---|---|---|
| Shell | **Tauri 2** | WKWebView, tiny footprint |
| Backend | **Rust** + `tokio` | async subprocess streaming |
| Frontend | **React 18 + Vite 6** | |
| Markdown | `react-markdown` + `remark-gfm` | assistant message rendering |
| Dialog | `tauri-plugin-dialog` | native folder picker |
| State | `localStorage` (→ SQLite later) | open tabs, prefs |

---

## 9. Roadmap

- **Phase 0 — Spike** ✅ *(this scaffold)*: spawn one `claude` stream-json session, render
  streaming output, capture & resume `session_id`.
- **Phase 1 — MVP**: single-session chat (markdown + tool-use cards), cwd picker,
  send/stop, model + permission-mode selectors, recent-session resume.
- **Phase 2 — Session mgmt**: full `~/.claude/projects` browser + search, multi-session
  tabs, persisted layout, correct cwd-scoped resume.
- **Phase 3 — Parity**: interactive permission-approval dialogs (SDK sidecar),
  attachments + `@`-file mentions, plan-mode review UI, MCP config, cost/token tracking,
  todo/subagent + diff rendering.
- **Phase 4 — Polish**: vibrancy, shortcuts, notifications, code-signing + auto-update.

This scaffold targets **Phase 0 → most of Phase 1/2**: streaming chat, tool-use
rendering, the session browser, multi-tab concurrency, and resume.

---

## 10. Known risks

1. **Interactive tool approval** — #1 reason for the eventual SDK sidecar.
2. **Resume cwd-scoping** — easy to get subtly wrong; central to "impeccable."
3. **Stream parsing under concurrency** — partial lines, backpressure, N interleaved tabs.
4. **CLI version drift** — `stream-json` is fairly stable but evolves; we pin/track the
   `claude` version.
5. **Auth** — subprocesses inherit `~/.claude` login, so this is mostly free; we just
   launch with the right env.

---

## 11. File map

```
claude-cockpit/
  DESIGN.md                  ← this file
  package.json               ← frontend + tauri scripts
  vite.config.js             ← Tauri-style Vite (port 1420)
  index.html
  src/
    main.jsx
    App.jsx                  ← tabs + composition root
    components/
      TitleBar.jsx           ← draggable, page tabs, skills menu, traffic-light inset (session tabs: SessionTabs.jsx)
      Sidebar.jsx            ← session browser (list_sessions)
      SessionView.jsx        ← one session's transcript
      Message.jsx            ← user/assistant/tool rendering
      Composer.jsx           ← input, model + permission selectors, send/stop
    hooks/
      useClaudeSession.js    ← per-session engine state machine
      useLocalStorage.js
    lib/
      events.js              ← stream-json event helpers
    styles/app.css           ← native-macOS dark theme
  src-tauri/
    Cargo.toml
    tauri.conf.json          ← Overlay title bar, bundled frontendDist
    build.rs
    capabilities/default.json
    src/
      main.rs
      lib.rs                 ← invoke handler, SessionManager state
      engine.rs              ← spawn/stream claude
      sessions.rs            ← scan/read ~/.claude/projects
```
