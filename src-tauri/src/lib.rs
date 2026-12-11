mod attention;
mod engine;
mod pty;
mod questions;
mod sessions;
mod settings;
mod skills;
mod stats;
mod tasks;
mod updates;
mod worklog;

use engine::SessionManager;
use tauri::{AppHandle, Emitter, Manager};

/// Blocking: a first run reads the whole projects tree, so it's off the UI thread.
#[tauri::command]
async fn list_sessions() -> Vec<sessions::SessionMeta> {
    tokio::task::spawn_blocking(sessions::list_sessions)
        .await
        .unwrap_or_default()
}

#[tauri::command]
fn read_session(file_path: String) -> Result<Vec<serde_json::Value>, String> {
    sessions::read_session(&file_path)
}

#[tauri::command]
fn delete_session(file_path: String) -> Result<(), String> {
    // Only allow deleting Claude session transcripts.
    if !file_path.contains("/.claude/projects/") || !file_path.ends_with(".jsonl") {
        return Err("refusing to delete a non-session file".into());
    }
    std::fs::remove_file(&file_path).map_err(|e| e.to_string())
}

#[tauri::command]
fn list_skills(cwd: Option<String>) -> Vec<skills::Skill> {
    skills::list_skills(cwd)
}

/// Title of a specific session id — the frontend names a terminal tab from the
/// exact session that terminal pinned at spawn (`--session-id`).
#[tauri::command]
fn session_title(session_id: String) -> Option<String> {
    if session_id.trim().is_empty() {
        return None;
    }
    sessions::session_title(&session_id)
}

/// Where this session was handed over from, if another session started it with
/// a cross-session message. Until the Tasks board knows the session's part, the
/// frontend names the tab after the sending tab.
#[tauri::command]
fn session_handover(session_id: String) -> Option<sessions::HandoverInfo> {
    if session_id.trim().is_empty() {
        return None;
    }
    sessions::session_handover(&session_id)
}

/// Every live Claude Code session on this machine, for the sessions board, each
/// with the tab whose own process it is. A tab holding the same session id isn't
/// enough to call a session open here: that tab's process may have exited while
/// another window runs the session.
#[tauri::command]
fn live_sessions(app: AppHandle) -> Vec<sessions::LiveSession> {
    let tabs = own_tabs(&app);
    let mut rows = sessions::live_sessions();
    for row in &mut rows {
        row.pane_id = tabs.get(&row.pid).cloned();
    }
    rows
}

/// The tabs of this window by their claude's pid, for telling which tab runs a session.
fn own_tabs(app: &AppHandle) -> std::collections::HashMap<u64, String> {
    pty::pane_pids(app)
        .into_iter()
        .chain(engine::pane_pids(app))
        .collect()
}

/// Every task with a running session: the sessions handed over to one another,
/// what each one does, and the PRs and branches each one works on. Derived from
/// the transcripts, so nothing has to cooperate. Blocking: the first call reads a
/// month of transcripts, so it's off the UI thread.
#[tauri::command]
async fn list_tasks(app: AppHandle) -> Vec<tasks::Task> {
    let tabs = own_tabs(&app);
    let mut out = tokio::task::spawn_blocking(tasks::list_tasks)
        .await
        .unwrap_or_default();
    for m in out.iter_mut().flat_map(|t| t.members.iter_mut()) {
        m.pane_id = m.pid.and_then(|pid| tabs.get(&pid).cloned());
    }
    out
}

/// GitHub's state for these PRs, and the PR opened from each branch, through
/// the `gh` login. Cached, so polling it is cheap.
#[tauri::command]
async fn pr_status(
    prs: Vec<tasks::PrRef>,
    branches: Vec<tasks::BranchRef>,
    force: Option<bool>,
) -> tasks::PrStatus {
    let force = force.unwrap_or(false);
    tokio::task::spawn_blocking(move || tasks::pr_status(prs, branches, force))
        .await
        .unwrap_or_default()
}

#[tauri::command]
fn set_task_title(task_id: String, title: String) -> Result<(), String> {
    tasks::set_task_title(&task_id, &title)
}

#[tauri::command]
fn set_part_name(session_id: String, name: String) -> Result<(), String> {
    if session_id.trim().is_empty() {
        return Err("no session id".into());
    }
    tasks::set_part_name(&session_id, &name)
}

/// `root`: the session starts a task of its own, though another handed over to it.
#[tauri::command]
fn set_task_root(session_id: String, root: bool) -> Result<(), String> {
    if session_id.trim().is_empty() {
        return Err("no session id".into());
    }
    tasks::set_task_root(&session_id, root)
}

/// Open a handover doc in its default app. Only docs under ~/.claude/handovers.
#[tauri::command]
fn open_handover_doc(path: String) -> Result<(), String> {
    let dir = dirs::home_dir()
        .ok_or("no home directory")?
        .join(".claude")
        .join("handovers");
    let file = std::path::Path::new(&path)
        .canonicalize()
        .map_err(|e| format!("can't open {path}: {e}"))?;
    let dir = dir.canonicalize().map_err(|e| e.to_string())?;
    if !file.starts_with(&dir) || file.extension().and_then(|e| e.to_str()) != Some("md") {
        return Err(format!("refusing to open {path}: not a handover doc"));
    }
    let mut open = std::process::Command::new("open");
    open.arg(&file);
    spawn_reaped(open)
        .map(|_| ())
        .map_err(|e| format!("failed to open {path}: {e}"))
}

/// Start `cmd` without waiting for it, and reap it on a thread of its own when it
/// exits. A child nobody waits on stays a zombie under Cockpit until Cockpit
/// quits: on 2026-12-02 the running Cockpit had 6 `open`s from link clicks, beside
/// 55 claudes from its tabs (pty.rs). Returns the child's pid.
fn spawn_reaped(mut cmd: std::process::Command) -> std::io::Result<u32> {
    let mut child = cmd.spawn()?;
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// One day of the work log: every session that ran that day (derived from the
/// transcripts, so nothing has to cooperate) plus any notes written by hand.
/// Blocking: a first run reads the whole projects tree, so it's off the UI thread.
#[tauri::command]
async fn worklog_day(date: Option<String>) -> worklog::WorklogDay {
    tokio::task::spawn_blocking(move || {
        let date = date.unwrap_or_else(worklog::today);
        worklog::worklog_day(&date)
    })
    .await
    .unwrap_or_else(|_| worklog::worklog_day(&worklog::today()))
}

/// Every day the log has something for, newest first — the day picker.
#[tauri::command]
async fn worklog_days(limit: Option<usize>) -> Vec<worklog::WorklogDaySummary> {
    tokio::task::spawn_blocking(move || worklog::worklog_days(limit.unwrap_or(120)))
        .await
        .unwrap_or_default()
}

/// Write the day's one-line-per-session account. Runs a single `claude -p` turn
/// through the user's normal Claude Code login -- no API key, no balance -- and
/// caches the result, so re-opening a finished day costs nothing.
#[tauri::command]
async fn worklog_summarize(date: Option<String>, force: Option<bool>) -> worklog::WorklogDay {
    tokio::task::spawn_blocking(move || {
        let date = date.unwrap_or_else(worklog::today);
        worklog::summarize_day(&date, force.unwrap_or(false))
    })
    .await
    .unwrap_or_else(|_| worklog::worklog_day(&worklog::today()))
}

/// Add a note to today. Same file the `worklog` CLI appends to, so a note typed
/// here and one written by a session are the same kind of thing.
#[tauri::command]
fn worklog_add(
    text: String,
    detail: Option<String>,
    kind: Option<String>,
    link: Option<String>,
    cwd: Option<String>,
) -> Result<String, String> {
    worklog::worklog_add(&text, detail, kind, link, cwd)
}

#[tauri::command]
fn worklog_delete(date: String, id: String) -> Result<(), String> {
    worklog::worklog_delete(&date, &id)
}

#[tauri::command]
fn home_dir() -> String {
    dirs::home_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Open an http(s) URL in the user's default browser. Links in chat (Confluence,
/// Jira, etc.) would otherwise navigate — and hijack — the app's own webview,
/// turning Cockpit into a browser. The frontend intercepts link clicks and
/// routes them here instead. Only http(s) is allowed so this can't be coerced
/// into launching arbitrary files or apps.
#[tauri::command]
fn open_external(url: String) -> Result<(), String> {
    let u = url.trim();
    if !(u.starts_with("http://") || u.starts_with("https://")) {
        return Err(format!("refusing to open non-http(s) url: {u}"));
    }
    let mut open = std::process::Command::new("open");
    open.arg(u);
    spawn_reaped(open)
        .map(|_| ())
        .map_err(|e| format!("failed to open {u}: {e}"))
}

#[tauri::command]
async fn usage_stats() -> stats::UsageStats {
    tokio::task::spawn_blocking(stats::usage_stats)
        .await
        .unwrap_or_default()
}

#[tauri::command]
async fn usage_limits() -> stats::UsageLimits {
    tokio::task::spawn_blocking(stats::usage_limits)
        .await
        .unwrap_or_default()
}

/// The tab on screen (None: a home view). The updater never restarts it while
/// Cockpit has focus, and opening it clears its "ready" mark (attention.rs).
#[tauri::command]
fn set_active_pane(app: AppHandle, pane_id: Option<String>) {
    app.state::<updates::UiState>().set_active_pane(pane_id);
    attention::seen(&app);
}

/// Quit and reopen Cockpit. The tab strip is saved on every change, so the tabs
/// come back, each resuming its session. Offered when macOS has blocked
/// ~/Desktop for Cockpit, which nothing short of a relaunch clears.
#[tauri::command]
fn relaunch_app(app: AppHandle) {
    app.restart();
}

#[tauri::command]
fn get_effort_level() -> String {
    settings::get_effort_level()
}

#[tauri::command]
fn set_effort_level(level: String) -> Result<(), String> {
    settings::set_effort_level(&level)
}

/// Interactive macOS region screenshot. Hides the Cockpit window during the
/// capture so it isn't in the shot (lets you grab whatever is behind it), then
/// restores + refocuses it. Returns the saved PNG path, or None if the user
/// cancelled (Esc → `screencapture` writes no file).
#[tauri::command]
async fn capture_screenshot(window: tauri::WebviewWindow) -> Result<Option<String>, String> {
    // Get Cockpit out of the way before the crosshair overlay appears.
    let _ = window.hide();

    let joined = tokio::task::spawn_blocking(|| {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("cockpit-shot-{ts}.png"));
        let status = std::process::Command::new("screencapture")
            .arg("-i")
            .arg(&path)
            .status()
            .map_err(|e| format!("screencapture failed: {e}"))?;
        if status.success() && path.exists() {
            Ok::<Option<String>, String>(Some(path.to_string_lossy().to_string()))
        } else {
            Ok(None)
        }
    })
    .await;

    // Always bring Cockpit back, focused — even if the capture errored.
    let _ = window.show();
    let _ = window.set_focus();

    match joined {
        Ok(inner) => inner,
        Err(e) => Err(e.to_string()),
    }
}

/// Where a claude session drops a request for Cockpit: one JSON file per
/// request in ~/.claude/cockpit/inbox. A file, rather than a socket or a port,
/// because it needs no new dependency, survives Cockpit not running yet (the
/// request is picked up on launch), and is trivial to write from a shell script.
fn inbox_dir() -> Option<std::path::PathBuf> {
    let dir = dirs::home_dir()?.join(".claude").join("cockpit").join("inbox");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Poll the inbox and forward each request to the frontend as a
/// `cockpit-command` event, then delete it. Polling (not a filesystem watcher)
/// keeps this dependency-free; 400ms is imperceptible for a "open me a tab".
fn watch_inbox(app: AppHandle) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(400));
            let Some(dir) = inbox_dir() else { continue };
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut files: Vec<std::path::PathBuf> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
                .collect();
            files.sort(); // names are timestamped, so this is arrival order
            for path in files {
                // A request written while Cockpit was down is honoured on launch,
                // but only briefly — nobody wants yesterday's tab popping open.
                let stale = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .map(|t| t.elapsed().map(|e| e.as_secs() > 300).unwrap_or(false))
                    .unwrap_or(false);
                if stale {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                let payload = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
                let _ = std::fs::remove_file(&path); // once only, even if it fails below
                let Some(payload) = payload else { continue };
                let _ = app.emit("cockpit-command", payload);
                // A request means someone wants to see the result.
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.unminimize();
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Cockpit may itself be launched from inside a Claude Code session (e.g. via
    // `tauri dev`, or `open` from a claude terminal). That leaks Claude's session
    // env — CLAUDECODE / CLAUDE_CODE_CHILD_SESSION / CLAUDE_CODE_SESSION_ID / … —
    // into every claude we later spawn, so those claudes run as *nested child*
    // sessions: they do NOT persist a transcript nor register in
    // ~/.claude/sessions/<pid>.json. That silently breaks terminal-tab naming
    // (pty_session_id finds no registry to learn the id from) and makes the
    // sessions unsaved/unresumable — but only when Cockpit happened to inherit
    // that env, which is exactly why it "worked sometimes". Scrub it once at
    // startup so every spawned claude (PTY terminal or headless chat) is a clean,
    // top-level session. Safe: cockpit only ever reads CLAUDE_BIN, left intact.
    let leaked: Vec<String> = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| {
            k == "CLAUDECODE"
                || k == "AI_AGENT"
                || k == "CLAUDE_EFFORT"
                || k.starts_with("CLAUDE_CODE_")
        })
        .collect();
    for key in leaked {
        std::env::remove_var(&key);
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(SessionManager::default())
        .manage(pty::PtyManager::default())
        .manage(attention::Attention::default())
        .manage(updates::UiState::default())
        .setup(|app| {
            // Watch the request inbox so a running claude session can ask Cockpit
            // to open a tab for it (see `watch_inbox`).
            watch_inbox(app.handle().clone());
            // Keep every claude current, and protect the running ones from the
            // upgrade that replaces them (see updates.rs).
            updates::start(app.handle().clone());
            // Mark the tabs whose session finished, or asks you something, while
            // you looked elsewhere; the dock badge counts them (attention.rs).
            attention::start(app.handle().clone());
            // The questions sessions filed for you: type each answer into its
            // tab once that tab is ready (questions.rs).
            questions::start(app.handle().clone());
            // Build the work log's transcript index off the main thread. A cold
            // build reads the whole projects tree (a few seconds); doing it now
            // means the panel is instant whenever it's first opened, and every
            // later refresh only re-reads the transcripts that changed.
            std::thread::spawn(|| {
                let _ = worklog::worklog_days(1);
            });
            // Same for the tasks board: a cold read covers a month of transcripts.
            std::thread::spawn(|| {
                let _ = tasks::list_tasks();
            });
            // Track whether Cockpit is in front, for the updater and for the
            // "ready" marks: coming back clears the mark of the tab on screen.
            if let Some(win) = app.get_webview_window("main") {
                app.state::<updates::UiState>()
                    .set_focused(win.is_focused().unwrap_or(true));
                let handle = app.handle().clone();
                win.on_window_event(move |event| {
                    if let tauri::WindowEvent::Focused(focused) = event {
                        handle.state::<updates::UiState>().set_focused(*focused);
                        if *focused {
                            attention::seen(&handle);
                        }
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            engine::start_message,
            engine::stop_message,
            list_sessions,
            read_session,
            delete_session,
            list_skills,
            session_title,
            session_handover,
            live_sessions,
            list_tasks,
            pr_status,
            set_task_title,
            set_part_name,
            set_task_root,
            open_handover_doc,
            home_dir,
            open_external,
            usage_stats,
            worklog_day,
            worklog_summarize,
            worklog_days,
            worklog_add,
            worklog_delete,
            usage_limits,
            get_effort_level,
            set_effort_level,
            set_active_pane,
            relaunch_app,
            capture_screenshot,
            attention::attention_state,
            attention::forget_pane,
            questions::list_questions,
            questions::answer_question,
            questions::cancel_answer,
            questions::dismiss_question,
            pty::pty_spawn,
            pty::pty_session_id,
            pty::pty_write,
            pty::pty_resize,
            pty::pty_kill,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_started_in_the_background_is_reaped() {
        let pid = spawn_reaped(std::process::Command::new("/usr/bin/true")).unwrap();
        // kill(pid, 0) succeeds for a zombie too: only a reaped pid is gone.
        let gone = (0..40).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            (unsafe { libc::kill(pid as i32, 0) }) != 0
        });
        assert!(gone, "pid {pid} is still a process");
    }
}
