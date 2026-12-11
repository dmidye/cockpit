# Claude Cockpit

A lightweight, native-feeling macOS desktop app for driving **Claude Code** across
multiple simultaneous sessions — a homemade alternative to the Claude desktop app, at a
fraction of the weight (Tauri/WKWebView instead of Electron).

See [`DESIGN.md`](./DESIGN.md) for architecture and roadmap.

## Requirements

- **Node** ≥ 18 and **npm**
- **Rust** (`cargo`) — for the Tauri shell
- **`claude` CLI** on your `PATH` (this app shells out to it)

## Develop

```bash
npm install
npm run tauri:dev      # launches the native window with hot reload
```

## Build a distributable

```bash
npm run tauri:build    # produces a .app / .dmg in src-tauri/target/release/bundle
```

## How it works

The Rust core spawns one `claude --output-format stream-json` process per session,
streams the JSON events to the React UI over Tauri events, and reads/indexes your
existing session transcripts from `~/.claude/projects/`. Nothing is duplicated — your
sessions remain plain Claude Code sessions you can also open from the terminal.
