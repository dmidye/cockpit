import { autoCompactThreshold } from './config';

// Normalizes two data shapes into one flat list of display "blocks":
//   1. live stream-json events from `claude --output-format stream-json`
//   2. persisted transcript entries read back from a .jsonl file
// Both share the inner Anthropic message shape, so the block builders are reused.

let _bid = 0;
const bid = () => `b${++_bid}`;
let _pid = 0;

const sys = (text, level = 'info') => ({ id: bid(), type: 'system', text, level });

export function stringifyContent(content) {
  if (content == null) return '';
  if (typeof content === 'string') return content;
  if (Array.isArray(content)) {
    return content
      .map((b) => {
        if (typeof b === 'string') return b;
        if (b && b.type === 'text') return b.text || '';
        if (b && b.type === 'tool_result') return stringifyContent(b.content);
        if (b && typeof b.text === 'string') return b.text;
        return '';
      })
      .join('');
  }
  if (typeof content === 'object' && typeof content.text === 'string') return content.text;
  try {
    return JSON.stringify(content, null, 2);
  } catch {
    return String(content);
  }
}

function blocksFromAssistantMessage(message) {
  const out = [];
  const content = message?.content;
  if (Array.isArray(content)) {
    for (const b of content) {
      if (b.type === 'text' && b.text) out.push({ id: bid(), type: 'assistant-text', text: b.text });
      else if (b.type === 'thinking' && b.thinking)
        out.push({ id: bid(), type: 'thinking', text: b.thinking });
      else if (b.type === 'tool_use')
        out.push({ id: b.id || bid(), type: 'tool_use', name: b.name, input: b.input });
    }
  } else if (typeof content === 'string' && content) {
    out.push({ id: bid(), type: 'assistant-text', text: content });
  }
  return out;
}

function blocksFromUserMessage(message, { includeText }) {
  const out = [];
  const content = message?.content;
  if (Array.isArray(content)) {
    for (const b of content) {
      if (b.type === 'tool_result') {
        out.push({
          id: bid(),
          type: 'tool_result',
          forId: b.tool_use_id,
          text: stringifyContent(b.content),
          isError: !!b.is_error,
        });
      } else if (includeText && b.type === 'text' && b.text) {
        out.push({ id: bid(), type: 'user-text', text: b.text });
      }
    }
  } else if (includeText && typeof content === 'string' && content) {
    out.push({ id: bid(), type: 'user-text', text: content });
  }
  return out;
}

function addUsage(prev, u) {
  if (!u) return prev;
  const inTok =
    (u.input_tokens || 0) +
    (u.cache_read_input_tokens || 0) +
    (u.cache_creation_input_tokens || 0);
  return {
    input: (prev?.input || 0) + inTok,
    output: (prev?.output || 0) + (u.output_tokens || 0),
  };
}

// A UUID for pinning a fresh terminal's session id (`--session-id`). Prefers the
// native generator; falls back to an RFC4122-ish v4 so opening a session can
// never fail on a missing crypto API.
export function genSessionId() {
  try {
    if (globalThis.crypto?.randomUUID) return globalThis.crypto.randomUUID();
  } catch {
    /* fall through */
  }
  return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (c) => {
    const r = (Math.random() * 16) | 0;
    return (c === 'x' ? r : (r & 0x3) | 0x8).toString(16);
  });
}

export function newPane({
  cwd = '',
  model = '',
  permissionMode = 'default',
  sessionId = null,
  title = 'New session',
  filePath = null,
  blocks = [],
  toolNames = {},
  mode = 'chat',
  pendingCommand = null,
  autoName = false,
  launchName = null,
  launchNewTask = null,
} = {}) {
  const now = Date.now();
  return {
    paneId: `pane-${++_pid}-${Date.now().toString(36)}`,
    sessionId,
    cwd,
    title,
    titleEdited: false, // true once the user renames the tab → stop auto-naming
    autoName, // only fresh terminals self-name; never resumed/historical panes
    sessionStarted: false, // set true once claude registers the session and we learn its id
    handoverFrom: null, // { sessionId, name, title } when another session handed over to this one
    launchName, // the part name the session that opened this tab gave it (`cockpit-tab --name`)
    launchNewTask, // true: the opening session started a new task with it (`cockpit-tab --new-task`)
    createdMs: now,
    filePath,
    model,
    permissionMode,
    mode, // 'chat' | 'terminal'
    pendingCommand, // a '/skill …' line to inject once the terminal is ready
    epoch: 0, // bump to force a terminal remount/restart
    blocks,
    toolNames,
    liveText: '',
    running: false,
    error: null,
    usage: null,
    cost: 0,
    gotResult: false,
    stderr: [],
    queue: [], // pending messages to send after the current turn
    contextTokens: 0,
    contextWindow: 200000,
    compacting: false, // a /compact turn is in flight
    compactRequested: false, // auto-compact already queued; don't re-trigger
  };
}

// Pure: (pane, {kind, data}) -> next pane
export function reducePane(pane, msg) {
  const { kind, data } = msg;

  if (kind === 'stderr') {
    return { ...pane, stderr: [...pane.stderr, data].slice(-50) };
  }
  if (kind === 'spawn-error') {
    const m = data?.message || 'Failed to launch claude';
    return { ...pane, running: false, error: m, blocks: [...pane.blocks, sys(m, 'error')] };
  }
  if (kind === 'exit') {
    let p = { ...pane, running: false, liveText: '' };
    if (data && data.code && data.code !== 0 && !data.stopped && !pane.gotResult) {
      const tail = pane.stderr.slice(-8).join('\n').trim();
      const m = tail || `claude exited with code ${data.code}`;
      p = { ...p, error: m, blocks: [...pane.blocks, sys(m, 'error')] };
    }
    return p;
  }

  // kind === 'event'
  const ev = data || {};
  switch (ev.type) {
    case 'system':
      if (ev.subtype === 'init') {
        return {
          ...pane,
          sessionId: pane.sessionId || ev.session_id || null,
          model: pane.model || ev.model || '',
        };
      }
      if (ev.subtype === 'status') {
        // Compaction lifecycle — we drive it by injecting `/compact`.
        if (ev.status === 'compacting') {
          if (pane.compacting) return pane;
          return {
            ...pane,
            compacting: true,
            blocks: [...pane.blocks, sys('⟳ Compacting context to reduce usage…')],
          };
        }
        if (ev.compact_result != null) {
          if (ev.compact_result !== 'failed') {
            return {
              ...pane,
              compacting: false,
              compactRequested: false,
              // Optimistic drop so the meter reflects the reset right away; the
              // next real turn reports the exact post-compaction size.
              contextTokens: Math.min(pane.contextTokens, 20000),
              blocks: [...pane.blocks, sys('✓ Context compacted — usage reset.')],
            };
          }
          // Failure only happens on tiny sessions ("not enough messages").
          return {
            ...pane,
            compacting: false,
            blocks: [...pane.blocks, sys(`Compaction skipped: ${ev.compact_error || 'unknown'}`)],
          };
        }
        return pane;
      }
      return pane;

    case 'stream_event': {
      const e = ev.event;
      if (e && e.type === 'content_block_delta' && e.delta && e.delta.type === 'text_delta') {
        return { ...pane, liveText: pane.liveText + (e.delta.text || '') };
      }
      return pane;
    }

    case 'assistant': {
      const blocks = blocksFromAssistantMessage(ev.message);
      const toolNames = { ...pane.toolNames };
      for (const b of blocks) if (b.type === 'tool_use') toolNames[b.id] = b.name;
      const u = ev.message?.usage;
      const ctx = u
        ? (u.input_tokens || 0) +
          (u.cache_read_input_tokens || 0) +
          (u.cache_creation_input_tokens || 0)
        : pane.contextTokens;
      // Keep the pane's own model (the user's explicit pick). The stream strips
      // the `[1m]` suffix from assistant messages, so trusting ev.message.model
      // here would silently drop a 1M session back to 200k on the next turn
      // (and respawn the process). Only fall back to the event model if the pane
      // has none yet.
      const model = pane.model || ev.message?.model;
      const win = /\[1m\]/.test(model || '') ? 1000000 : 200000;
      return {
        ...pane,
        blocks: [...pane.blocks, ...blocks],
        liveText: '', // the streamed text is now represented by a real block
        toolNames,
        model,
        contextTokens: ctx,
        contextWindow: win,
        // A real turn back under the threshold re-arms auto-compaction.
        compactRequested: ctx < autoCompactThreshold(win) ? false : pane.compactRequested,
        sessionId: pane.sessionId || ev.session_id || null,
      };
    }

    case 'user': {
      const blocks = blocksFromUserMessage(ev.message, { includeText: false });
      if (!blocks.length) return pane;
      return { ...pane, blocks: [...pane.blocks, ...blocks] };
    }

    case 'result': {
      const usage = addUsage(pane.usage, ev.usage);
      const cost =
        typeof ev.total_cost_usd === 'number' ? pane.cost + ev.total_cost_usd : pane.cost;
      let p = {
        ...pane,
        running: false,
        gotResult: true,
        liveText: '',
        usage,
        cost,
        sessionId: pane.sessionId || ev.session_id || null,
      };
      if (ev.is_error || (ev.subtype && ev.subtype !== 'success')) {
        const t = typeof ev.result === 'string' ? ev.result : 'The turn ended with an error.';
        p = { ...p, error: t, blocks: [...pane.blocks, sys(t, 'error')] };
      }
      return p;
    }

    default:
      return pane;
  }
}

export function transcriptToBlocks(entries) {
  const blocks = [];
  const toolNames = {};
  let sessionId = null;
  let cwd = '';
  let model = '';
  for (const v of entries) {
    if (v.sessionId && !sessionId) sessionId = v.sessionId;
    if (v.cwd && !cwd) cwd = v.cwd;
    if (v.type === 'assistant') {
      const bs = blocksFromAssistantMessage(v.message);
      for (const b of bs) if (b.type === 'tool_use') toolNames[b.id] = b.name;
      if (v.message?.model) model = v.message.model;
      blocks.push(...bs);
    } else if (v.type === 'user') {
      blocks.push(...blocksFromUserMessage(v.message, { includeText: true }));
    }
    // summary / file-history-snapshot / system entries are ignored for display
  }
  return { blocks, toolNames, sessionId, cwd, model };
}

// A handed-over tab's name until the Tasks board knows its part (App renames it
// then): the tab it came from, marked as a handover.
// "Fix the importer" -> "HO1: Fix the importer" -> "HO2: Fix the importer" when
// that session hands over in turn.
export function handoverTitle(fromTitle) {
  const base = (fromTitle || '').trim().replace(/\s+/g, ' ');
  if (!base) return null;
  const chained = /^HO(\d+):\s*(.+)$/.exec(base);
  if (chained) return `HO${Number(chained[1]) + 1}: ${chained[2]}`;
  return `HO1: ${base}`;
}

export function deriveTitle(prompt) {
  const t = (prompt || '').trim().replace(/\s+/g, ' ');
  return t.length > 42 ? t.slice(0, 42) + '…' : t || 'New session';
}
