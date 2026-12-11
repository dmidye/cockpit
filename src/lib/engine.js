// Thin wrappers over the Rust commands + native dialog.
import { invoke } from '@tauri-apps/api/core';
import { open, confirm } from '@tauri-apps/plugin-dialog';

export const confirmDialog = (message, opts) => confirm(message, opts);

// Tauri maps these camelCase keys to the snake_case Rust params.
export const startMessage = ({ paneId, cwd, prompt, sessionId, model, permissionMode }) =>
  invoke('start_message', {
    paneId,
    cwd: cwd || '',
    prompt,
    sessionId: sessionId || null,
    model: model || null,
    permissionMode: permissionMode || 'default',
  });

export const stopMessage = (paneId) => invoke('stop_message', { paneId });
export const openExternal = (url) => invoke('open_external', { url });
export const listSessions = () => invoke('list_sessions');
export const listSkills = (cwd) => invoke('list_skills', { cwd: cwd || null });
export const sessionTitle = (sessionId) => invoke('session_title', { sessionId: sessionId || '' });
// { fromSessionId, fromName, fromTitle } when this session was started by a
// cross-session (handover) message; null for an ordinary session.
export const sessionHandover = (sessionId) =>
  invoke('session_handover', { sessionId: sessionId || '' });
// The session id claude generated for a fresh terminal pane (from its live
// ~/.claude/sessions/<pid>.json registry). Null until claude has written it.
export const ptySessionId = (paneId) => invoke('pty_session_id', { paneId });
// Every live claude process on the machine (Cockpit's tabs and plain terminals
// alike), with status + what each one is working on. Drives the sessions board.
export const liveSessions = () => invoke('live_sessions');
export const readSession = (filePath) => invoke('read_session', { filePath });

// --- Tasks ---------------------------------------------------------------------
// Every task with a running session: the sessions handed over one to the next,
// what each does, and the PRs and branches each one works on (from transcripts).
export const listTasks = () => invoke('list_tasks');
// GitHub's state for those PRs, and the PR opened from each branch. Rust caches
// the answers, so calling this often only asks GitHub about stale ones.
// `force` asks GitHub again even about answers still cached (the refresh button).
export const prStatus = (prs, branches, force) =>
  invoke('pr_status', { prs, branches, force: !!force });
// Names set in Cockpit: an empty one goes back to the derived name.
export const setTaskTitle = (taskId, title) => invoke('set_task_title', { taskId, title });
export const setPartName = (sessionId, name) => invoke('set_part_name', { sessionId, name });
// root: the session starts a task of its own; false puts it back under its sender.
export const setTaskRoot = (sessionId, root) => invoke('set_task_root', { sessionId, root });
// Opens a handover doc (only under ~/.claude/handovers) in its default app.
export const openHandoverDoc = (path) => invoke('open_handover_doc', { path });

// ─── Work log ───────────────────────────────────────────────────────────────
// A day's work, derived from the transcripts (plus any notes written by hand).
export const worklogDay = (date) => invoke('worklog_day', { date: date || null });
// Every day the log has something for, newest first — the day picker.
export const worklogDays = (limit) => invoke('worklog_days', { limit: limit || null });
// Writes the day's one-line-per-session account with a single `claude -p` turn
// (the user's normal Claude Code login -- no API key). Cached per day, so this
// is free on a day that hasn't changed; `force` re-writes it anyway.
export const worklogSummarize = (date, force) =>
  invoke('worklog_summarize', { date: date || null, force: !!force });
// Notes always land on today, whichever day you happen to be looking at.
export const worklogAdd = ({ text, detail, kind, link, cwd }) =>
  invoke('worklog_add', {
    text,
    detail: detail || null,
    kind: kind || null,
    link: link || null,
    cwd: cwd || null,
  });
export const worklogDelete = (date, id) => invoke('worklog_delete', { date, id });

// Write raw bytes to a terminal pane's PTY.
export const ptyWrite = (paneId, data) => invoke('pty_write', { paneId, data });
// Run a full command line in a terminal pane: append a carriage return so the
// TUI submits it (used by the skill launcher to fire `/skill …` into a terminal).
export const ptyRunCommand = (paneId, cmd) => invoke('pty_write', { paneId, data: cmd + '\r' });
export const deleteSession = (filePath) => invoke('delete_session', { filePath });
export const homeDir = () => invoke('home_dir');
export const usageStats = () => invoke('usage_stats');
export const usageLimits = () => invoke('usage_limits');
export const getEffortLevel = () => invoke('get_effort_level');
export const setEffortLevel = (level) => invoke('set_effort_level', { level });
export const captureScreenshot = () => invoke('capture_screenshot');
// The tab on screen (null: a home view). Rust's updater never restarts that tab
// while Cockpit has focus, and opening a tab clears its "ready" mark.
export const setActivePane = (paneId) => invoke('set_active_pane', { paneId: paneId || null });
// Quit and reopen Cockpit; the saved tab strip comes back, each tab resuming.
export const relaunchApp = () => invoke('relaunch_app');
// Tabs waiting for you, { marks: { paneId: { why: 'done'|'needs', sinceMs } },
// busy: [paneId] }, kept by Rust (attention.rs) and pushed as `attention` events.
export const attentionState = () => invoke('attention_state');
// A closed tab's mark goes with it.
export const forgetPane = (paneId) => invoke('forget_pane', { paneId });

// --- Questions -----------------------------------------------------------------
// The questions sessions filed for you with `cockpit-ask`, by number, each with
// where an answer would go now: { questions: [...], error }. Rust pushes every
// change as a `questions` event (questions.rs).
export const listQuestions = () => invoke('list_questions');
// Records your answer; Rust types it into the asking session's tab once that tab
// is ready. Rejects with a sentence when it can't be delivered.
export const answerQuestion = (n, answer) => invoke('answer_question', { n, answer });
// Takes back an answer that has not been typed yet: the question is open again.
export const cancelAnswer = (n) => invoke('cancel_answer', { n });
// Off the list without typing anything (or: an answer that never showed up, checked).
export const dismissQuestion = (n) => invoke('dismiss_question', { n });
export const pickImage = () =>
  open({
    multiple: false,
    filters: [
      { name: 'Images', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'heic', 'tiff'] },
    ],
  });

export const pickFolder = (defaultPath) =>
  open({ directory: true, multiple: false, defaultPath: defaultPath || undefined });
