// Reads and indexes Claude Code's on-disk session transcripts.
// Source of truth: ~/.claude/projects/<encoded-cwd>/<session_id>.jsonl

use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use walkdir::WalkDir;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub session_id: String,
    pub cwd: String,
    pub project_dir: String,
    pub title: String,
    pub message_count: usize,
    pub modified_ms: u64,
    pub file_path: String,
}

pub(crate) fn projects_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("projects"))
}

pub(crate) fn mtime_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Pull the first text out of a message `content` field (string or block array).
pub(crate) fn extract_text(content: &serde_json::Value) -> Option<String> {
    match content {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(arr) => arr.iter().find_map(|block| {
            if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                block.get("text").and_then(|t| t.as_str()).map(String::from)
            } else {
                None
            }
        }),
        _ => None,
    }
}

pub(crate) fn truncate(s: &str, n: usize) -> String {
    let s = s.trim().replace('\n', " ");
    if s.chars().count() <= n {
        s
    } else {
        let head: String = s.chars().take(n).collect();
        format!("{head}…")
    }
}

/// True for the synthetic first-message wrappers Claude Code writes when a
/// session is opened via a slash command (`/clear`, `/usage`, …). These aren't
/// real user prose — a `/clear`-started session leads with the caveat + the
/// command, then the actual prompt — so they must never be used as a title.
pub(crate) fn is_command_artifact(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<local-command-caveat>")
        || t.starts_with("<command-name>")
        || t.starts_with("<command-message>")
        // The command's own output ("Set effort level to max…", "Login
        // successful"). A session opened with `/model` or `/effort` leads with
        // it, and it made tabs read "<local-command-stdout>Set effort level…".
        || t.starts_with("<local-command-stdout>")
        || t.starts_with("<local-command-stderr>")
}

/// A cross-session message arrives wrapped:
///   Another Claude session sent a message:
///   <cross-session-message from="uds:…" from-name="…">BODY</cross-session-message>
/// A handed-over session's first input is one of these, and the raw wrapper is
/// useless as a title. The body's first line is the sender's own one-line
/// summary of the work, which is exactly what we want instead.
pub(crate) fn unwrap_peer_message(text: &str) -> Option<String> {
    let start = text.find("<cross-session-message")?;
    let body_at = start + text[start..].find('>')? + 1;
    let body = &text[body_at..];
    let body = body.split("</cross-session-message>").next().unwrap_or(body);
    body.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(String::from)
}

/// The title in one transcript line, if that line is an `ai-title` record. Cheap
/// enough for every line: the marker can't match a record quoted inside a message,
/// where the quotes are escaped, and only a line that has it gets parsed. A record
/// nested in another has no top-level `aiTitle`.
fn ai_title_of(line: &str) -> Option<String> {
    if !line.contains("\"type\":\"ai-title\"") {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let title = v.get("aiTitle")?.as_str()?;
    (!title.trim().is_empty()).then(|| title.to_string())
}

/// The name in one transcript line, if that line is a `custom-title` record: what
/// `/rename` or `claude --name` set. It wins over Claude's generated title, as it
/// does in Claude Code's own `/resume` picker.
fn custom_title_of(line: &str) -> Option<String> {
    if !line.contains("\"type\":\"custom-title\"") {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let title = v.get("customTitle")?.as_str()?;
    (!title.trim().is_empty()).then(|| title.to_string())
}

/// How much of a transcript's end to read for its title, smallest first. Claude
/// Code appends the `ai-title` record again and again as a session runs. Measured
/// on 90 transcripts (859MB, 2026-10-30): the last one sat at most 33KB from the
/// end of the file, and two in a row at most 7MB apart.
const TITLE_WINDOWS: [u64; 2] = [256 * 1024, 16 * 1024 * 1024];

/// The newest title in a transcript, reading only its end: a `custom-title` if the
/// session was named, else the newest `ai-title`. Claude Code writes the two
/// together each time, so the window that holds one holds the other. The first
/// `ai-title` can be hundreds of lines in, past any head-only read: a handed-over
/// session stayed titled with its launcher's first line for its whole life.
fn newest_title(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    for window in TITLE_WINDOWS {
        let start = len.saturating_sub(window);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut tail = Vec::new();
        file.by_ref().take(window).read_to_end(&mut tail).ok()?;
        // Lossy: a window can start in the middle of a character.
        let tail = String::from_utf8_lossy(&tail);
        let mut ai = None;
        for line in tail.lines().rev() {
            if let Some(name) = custom_title_of(line) {
                return Some(name);
            }
            if ai.is_none() {
                ai = ai_title_of(line);
            }
        }
        if ai.is_some() {
            return ai;
        }
        if start == 0 {
            break;
        }
    }
    None
}

/// What each transcript last read as (None: a throwaway the list hides), with the
/// (mtime, size) it read at. A re-list reads only the transcripts that changed,
/// which is what lets the sidebar reload on its own: 1.2s cold over 859MB, 5ms warm.
type ListedTranscripts = HashMap<PathBuf, ((u64, u64), Option<SessionMeta>)>;
static LISTED: OnceLock<Mutex<ListedTranscripts>> = OnceLock::new();

pub fn list_sessions() -> Vec<SessionMeta> {
    let Some(root) = projects_dir() else {
        return vec![];
    };
    let mut listed = LISTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    list_sessions_under(&root, &mut listed)
}

fn list_sessions_under(root: &Path, listed: &mut ListedTranscripts) -> Vec<SessionMeta> {
    let mut current = ListedTranscripts::new();
    let mut out = Vec::new();

    for entry in WalkDir::new(root)
        .max_depth(2)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let session_id = match path.file_stem().and_then(|s| s.to_str()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => continue,
        };
        let project_dir = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();

        let stamp = (
            mtime_ms(path),
            std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        );
        let meta = match listed.remove(path) {
            Some((read_at, meta)) if read_at == stamp => meta,
            _ => read_session_meta(path, session_id, project_dir),
        };
        out.extend(meta.clone());
        current.insert(path.to_path_buf(), (stamp, meta));
    }
    *listed = current;

    out.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms));
    out
}

/// One transcript's row in the list. None: a throwaway the list hides.
fn read_session_meta(path: &Path, session_id: String, project_dir: String) -> Option<SessionMeta> {
    let mut cwd = String::new();
    let mut summary: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut custom_title: Option<String> = None;
    let mut first_user: Option<String> = None;
    let mut first_user_was_artifact = false;
    let mut seen_user = false;
    let mut count = 0usize;
    let mut has_assistant = false;

    // Lossy: a running session can be mid-write, and that must not blank its row.
    if let Ok(bytes) = std::fs::read(path) {
        let content = String::from_utf8_lossy(&bytes);
        for (idx, line) in content.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            count += 1;
            if !has_assistant && line.contains("\"type\":\"assistant\"") {
                has_assistant = true;
            }
            // The title Claude generates after the first prompt — what the real TUI
            // shows for the session. The newest wins, wherever it sits.
            if let Some(title) = ai_title_of(line) {
                ai_title = Some(title);
            }
            if let Some(name) = custom_title_of(line) {
                custom_title = Some(name);
            }
            // The other title sources (summary / first user prose) sit near the
            // top; JSON-parse only the head, and stop once we have a definitive
            // Claude-authored title (summary or aiTitle).
            let want_title =
                cwd.is_empty() || (summary.is_none() && ai_title.is_none() && idx < 80);
            if want_title {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                    if cwd.is_empty() {
                        if let Some(c) = v.get("cwd").and_then(|c| c.as_str()) {
                            cwd = c.to_string();
                        }
                    }
                    match v.get("type").and_then(|t| t.as_str()) {
                        Some("summary") => {
                            if let Some(s) = v.get("summary").and_then(|s| s.as_str()) {
                                summary = Some(s.to_string());
                            }
                        }
                        Some("user") if first_user.is_none() => {
                            if let Some(c) = v.get("message").and_then(|m| m.get("content")) {
                                if let Some(txt) = extract_text(c) {
                                    if !txt.trim().is_empty() {
                                        // Note whether the *first* user message
                                        // was a slash-command wrapper (drives the
                                        // hide filter below), but only title from
                                        // real prose — skip the caveat/command
                                        // lines that lead a `/clear`-started
                                        // session so its fallback title is the
                                        // real prompt, not "<local-command-caveat>…".
                                        if !seen_user {
                                            seen_user = true;
                                            first_user_was_artifact = is_command_artifact(&txt);
                                        }
                                        if !is_command_artifact(&txt) {
                                            first_user =
                                                Some(unwrap_peer_message(&txt).unwrap_or(txt));
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // Hide throwaway slash-command sessions (e.g. Cockpit's own `claude -p
    // /usage` dashboard fetches): the first message is the local-command
    // caveat/command, there's no real user prose after it, and the model
    // never responded. They cost nothing but clutter the list. A real
    // command-started session has a title (summary/aiTitle), genuine prose
    // (first_user), or an assistant turn, so it survives.
    if summary.is_none()
        && ai_title.is_none()
        && first_user_was_artifact
        && first_user.is_none()
        && !has_assistant
    {
        return None;
    }

    // Prefer the name the session was given, then Claude's generated title, then
    // the compaction summary, then the first real user prompt — matching what
    // the tab shows for the same id.
    let title = custom_title
        .or(ai_title)
        .or(summary)
        .or(first_user)
        .map(|s| truncate(&s, 90))
        .unwrap_or_else(|| "(untitled session)".to_string());

    if cwd.is_empty() {
        cwd = project_dir.clone();
    }

    Some(SessionMeta {
        session_id,
        cwd,
        project_dir,
        title,
        message_count: count,
        modified_ms: mtime_ms(path),
        file_path: path.to_string_lossy().to_string(),
    })
}

/// Read only the head of a transcript: return (cwd, Option<title>). `session_title`
/// falls back to this when the tail has no `ai-title`. The title prefers the
/// AI-generated title Claude writes after the first prompt (`ai-title`), then a
/// compaction summary, then the first *real* user message (command artifacts like
/// the /clear caveat are skipped). We keep scanning past the first user message so
/// a fresh session's tab upgrades from the raw prompt to Claude's generated title
/// once it's written (a few seconds after turn one); we stop the moment a definitive
/// title (summary/aiTitle) appears, so big transcripts aren't read in full.
fn peek_cwd_title(path: &Path) -> Option<(String, Option<String>)> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);
    let mut cwd = String::new();
    let mut summary: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut first_user: Option<String> = None;
    for (i, line) in reader.lines().enumerate() {
        if i > 400 {
            break;
        }
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
            if cwd.is_empty() {
                if let Some(c) = v.get("cwd").and_then(|c| c.as_str()) {
                    cwd = c.to_string();
                }
            }
            match v.get("type").and_then(|t| t.as_str()) {
                Some("summary") => {
                    if let Some(s) = v.get("summary").and_then(|s| s.as_str()) {
                        summary = Some(s.to_string());
                    }
                }
                Some("ai-title") if ai_title.is_none() => {
                    if let Some(s) = v.get("aiTitle").and_then(|s| s.as_str()) {
                        if !s.trim().is_empty() {
                            ai_title = Some(s.to_string());
                        }
                    }
                }
                Some("user") if first_user.is_none() => {
                    if let Some(c) = v.get("message").and_then(|m| m.get("content")) {
                        if let Some(txt) = extract_text(c) {
                            if !txt.trim().is_empty() && !is_command_artifact(&txt) {
                                first_user = Some(unwrap_peer_message(&txt).unwrap_or(txt));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !cwd.is_empty() && (summary.is_some() || ai_title.is_some()) {
            break;
        }
    }
    if cwd.is_empty() {
        return None;
    }
    let title = ai_title.or(summary).or(first_user).map(|s| truncate(&s, 90));
    Some((cwd, title))
}

/// Title of a specific session by id — used to name a terminal tab from the
/// exact session that terminal is running (its id is pinned at spawn via
/// `--session-id`), so it never collides with the user's other concurrent
/// sessions in the same folder, and to say on the board what a session is working
/// on. Returns None until the session has a genuine (non-command-artifact) message
/// to title it. Cheap: locates `<id>.jsonl` directly and reads its tail, then its
/// head only if the tail has no title.
pub fn session_title(session_id: &str) -> Option<String> {
    let path = session_file(session_id)?;
    newest_title(&path)
        .map(|title| truncate(&title, 90))
        .or_else(|| peek_cwd_title(&path).and_then(|(_, title)| title))
}

/// Where a session was handed over FROM, when it was started by another
/// session rather than by the user typing.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoverInfo {
    /// The sending session's id, resolved through the live session registry.
    /// None if that session has exited and its registry file is gone.
    pub from_session_id: Option<String>,
    /// The sender's registry name, e.g. "api-server-2f".
    pub from_name: String,
    /// Title of the sending session's transcript, when its id resolved.
    pub from_title: Option<String>,
}

fn sessions_registry_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("sessions"))
}

/// Locate `<session_id>.jsonl` under any project dir.
pub(crate) fn session_file(session_id: &str) -> Option<PathBuf> {
    let root = projects_dir()?;
    let fname = format!("{session_id}.jsonl");
    for d in std::fs::read_dir(&root).ok()?.filter_map(|e| e.ok()) {
        let path = d.path().join(&fname);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// Session id of the live session named `name` / running as `pid`. The registry
/// file is keyed by pid, so the name is checked too — pids get reused.
fn registry_session_id(pid: Option<u64>, name: &str) -> Option<String> {
    let dir = sessions_registry_dir()?;
    let read_id = |path: &Path| -> Option<String> {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        if v.get("name").and_then(|n| n.as_str()) != Some(name) {
            return None;
        }
        v.get("sessionId")
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    if let Some(pid) = pid {
        if let Some(id) = read_id(&dir.join(format!("{pid}.json"))) {
            return Some(id);
        }
    }
    // Pid gone or reused — fall back to matching the name across the registry.
    for e in std::fs::read_dir(&dir).ok()?.filter_map(|e| e.ok()) {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) == Some("json") {
            if let Some(id) = read_id(&path) {
                return Some(id);
            }
        }
    }
    None
}

/// Was this session started BY another session — i.e. handed over to?
///
/// A cross-session message lands in the transcript as a `user` entry whose
/// `origin.kind` is `"peer"`, carrying the sender's registry name and pid. It
/// counts as a handover only when it is the session's FIRST real input: a peer
/// message arriving mid-conversation is ordinary session-to-session chatter and
/// must not rename the tab. Returns None for an ordinary session.
pub fn session_handover(session_id: &str) -> Option<HandoverInfo> {
    use std::io::BufRead;
    let path = session_file(session_id)?;
    let reader = std::io::BufReader::new(std::fs::File::open(&path).ok()?);
    for (i, line) in reader.lines().enumerate() {
        if i > 400 {
            break;
        }
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if v.get("type").and_then(|t| t.as_str()) != Some("user")
            || v.get("isSidechain").and_then(|b| b.as_bool()) == Some(true)
        {
            continue;
        }
        let origin = v.get("origin");
        if origin.and_then(|o| o.get("kind")).and_then(|k| k.as_str()) == Some("peer") {
            let origin = origin?;
            let from_name = origin
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or_default()
                .to_string();
            if from_name.is_empty() {
                return None;
            }
            let pid = origin.get("verifiedPeerPid").and_then(|p| p.as_u64());
            let from_session_id = registry_session_id(pid, &from_name);
            let from_title = from_session_id.as_deref().and_then(session_title);
            return Some(HandoverInfo {
                from_session_id,
                from_name,
                from_title,
            });
        }
        // Anything the user actually typed first means this session stands on
        // its own, whatever arrives from a peer later.
        let typed = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(extract_text)
            .map(|t| !t.trim().is_empty() && !is_command_artifact(&t))
            .unwrap_or(false);
        if typed {
            return None;
        }
    }
    None
}

pub fn read_session(file_path: &str) -> Result<Vec<serde_json::Value>, String> {
    let content = std::fs::read_to_string(file_path).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            entries.push(v);
        }
    }
    Ok(entries)
}

/// One live `claude` process, as the session registry sees it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSession {
    pub pid: u64,
    pub session_id: String,
    pub name: String,
    pub cwd: String,
    /// "busy" (working, background agents included), "waiting" (a dialog or
    /// question is open), "shell" (a background command is running), "idle" (at
    /// its prompt).
    pub status: String,
    pub kind: String,
    pub started_ms: u64,
    pub status_updated_ms: u64,
    pub updated_ms: u64,
    /// What it's working on — the transcript's summary / ai-title / first prompt.
    pub title: Option<String>,
    /// mtime of the transcript: when the session last wrote anything.
    pub last_activity_ms: u64,
    /// The transcript on disk, so the board can open the session in a tab.
    pub file_path: String,
    /// The Cockpit tab whose own process this is (set by the `live_sessions`
    /// command, which knows the tabs). None: it runs outside Cockpit, even if a tab
    /// holds the same session id. That tab's process has exited.
    pub pane_id: Option<String>,
}

/// Pids from `pids` that are actually running and not zombies. One `ps` call —
/// the registry keeps a file per session and deletes it on a clean exit, but a
/// crashed or `kill -9`'d session leaves a stale one behind.
fn live_pids(pids: &[u64]) -> std::collections::HashSet<u64> {
    let mut alive = std::collections::HashSet::new();
    if pids.is_empty() {
        return alive;
    }
    let list = pids
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let Ok(out) = std::process::Command::new("/bin/ps")
        .args(["-o", "pid=,state=", "-p", &list])
        .output()
    else {
        return alive;
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut f = line.split_whitespace();
        let (Some(pid), Some(state)) = (f.next(), f.next()) else {
            continue;
        };
        if state.starts_with('Z') {
            continue; // defunct — the session is gone, the process hasn't been reaped
        }
        if let Ok(pid) = pid.parse::<u64>() {
            alive.insert(pid);
        }
    }
    alive
}

/// The registry entries (~/.claude/sessions/<pid>.json) whose process is running.
pub(crate) fn live_registry_entries() -> Vec<serde_json::Value> {
    let Some(dir) = sessions_registry_dir() else {
        return vec![];
    };
    let mut raw: Vec<serde_json::Value> = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return vec![];
    };
    for e in entries.filter_map(|e| e.ok()) {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                raw.push(v);
            }
        }
    }

    let pids: Vec<u64> = raw
        .iter()
        .filter_map(|v| v.get("pid").and_then(|p| p.as_u64()))
        .collect();
    let alive = live_pids(&pids);
    raw.retain(|v| {
        v.get("pid")
            .and_then(|p| p.as_u64())
            .is_some_and(|pid| alive.contains(&pid))
    });
    raw
}

/// Who among these registry entries is running `session_id`: (pid, name).
fn holder_of(session_id: &str, entries: &[serde_json::Value]) -> Option<(u64, String)> {
    entries.iter().find_map(|v| {
        if v.get("sessionId").and_then(|s| s.as_str()) != Some(session_id) {
            return None;
        }
        let pid = v.get("pid").and_then(|p| p.as_u64())?;
        let name = v.get("name").and_then(|n| n.as_str()).unwrap_or_default();
        Some((pid, name.to_string()))
    })
}

/// Why `session_id` can't be resumed right now: a live process is already running
/// it, and a second copy would write to the same transcript. Everything that passes
/// `--resume` asks first: a terminal tab's spawn (restarts and tabs restored at
/// launch included) and a chat tab's first send. None: nothing is running it.
pub fn resume_refusal(session_id: &str) -> Option<String> {
    let (pid, name) = holder_of(session_id, &live_registry_entries())?;
    Some(format!(
        "This session is already running elsewhere ({name}, pid {pid}). Not resuming it here: \
         two copies would write to the same transcript. Stop that copy, then try again."
    ))
}

/// Every live Claude Code session on this machine — Cockpit's own tabs and any
/// session started from a plain terminal alike. Read from the registry claude
/// keeps at ~/.claude/sessions/<pid>.json, enriched with each transcript's
/// title so the board can say what a session is working on.
pub fn live_sessions() -> Vec<LiveSession> {
    let num = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    let text = |v: &serde_json::Value, k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string()
    };

    let mut out: Vec<LiveSession> = live_registry_entries()
        .iter()
        .filter_map(|v| {
            let pid = v.get("pid").and_then(|p| p.as_u64())?;
            let session_id = text(v, "sessionId");
            if session_id.is_empty() {
                return None;
            }
            let file = session_file(&session_id);
            let last_activity_ms = file.as_deref().map(mtime_ms).unwrap_or(0);
            let file_path = file
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            Some(LiveSession {
                pid,
                title: session_title(&session_id),
                session_id,
                name: text(v, "name"),
                cwd: text(v, "cwd"),
                status: text(v, "status"),
                kind: text(v, "kind"),
                started_ms: num(v, "startedAt"),
                status_updated_ms: num(v, "statusUpdatedAt"),
                updated_ms: num(v, "updatedAt"),
                last_activity_ms,
                file_path,
                pane_id: None,
            })
        })
        .collect();

    // Deliberately NOT sorted by status or recency: those change every few
    // seconds, so the board reshuffled itself under the cursor and you could
    // never learn where a session lived. Project, then the order the sessions
    // started, never changes while a session is alive — a card stays put and
    // only its badge moves.
    out.sort_by(|a, b| {
        a.cwd
            .cmp(&b.cwd)
            .then(a.started_ms.cmp(&b.started_ms))
            .then(a.session_id.cmp(&b.session_id))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs::{self, File};
    use std::time::{Duration, SystemTime};

    /// A fresh directory of its own for one test.
    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cockpit-sessions-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_lines(path: &Path, lines: &[String]) {
        fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    fn title_line(title: &str) -> String {
        json!({"type": "ai-title", "sessionId": "s", "aiTitle": title}).to_string()
    }

    fn prompt_line(text: &str) -> String {
        json!({"type": "user", "cwd": "/repo", "message": {"content": text}}).to_string()
    }

    /// Lines that are nothing but size, multi-byte so a window can start mid-character.
    fn filler(lines: usize, bytes_each: usize) -> Vec<String> {
        let line = json!({"type": "assistant", "text": "é".repeat(bytes_each / 2)}).to_string();
        vec![line; lines]
    }

    fn meta_of(path: &Path) -> Option<SessionMeta> {
        read_session_meta(path, "s".to_string(), "proj".to_string())
    }

    #[test]
    fn a_title_past_the_head_is_read_and_the_newest_wins() {
        let dir = temp_dir("past-head");
        let path = dir.join("s.jsonl");
        // The shape that hid a session: a launcher as its first message, and its
        // first title 500 lines in, past both head-only reads.
        let mut lines = vec![prompt_line("Start the old ticket: research")];
        lines.extend(filler(500, 100));
        lines.push(title_line("First title"));
        lines.extend(filler(10, 100));
        lines.push(title_line("Newest title"));
        lines.extend(filler(10, 100));
        write_lines(&path, &lines);

        assert_eq!(newest_title(&path).as_deref(), Some("Newest title"));
        assert_eq!(meta_of(&path).unwrap().title, "Newest title");
    }

    #[test]
    fn a_title_further_back_than_the_first_window_is_still_found() {
        let dir = temp_dir("second-window");
        let path = dir.join("s.jsonl");
        let mut lines = vec![title_line("Far back")];
        lines.extend(filler(50, 20 * 1024)); // ~1MB, well past the first window
        write_lines(&path, &lines);
        assert!(fs::metadata(&path).unwrap().len() > TITLE_WINDOWS[0]);

        assert_eq!(newest_title(&path).as_deref(), Some("Far back"));
    }

    #[test]
    fn a_name_given_with_rename_wins_over_the_generated_title() {
        let dir = temp_dir("custom-title");
        let path = dir.join("s.jsonl");
        let named = json!({"type": "custom-title", "sessionId": "s", "customTitle": "smoke test"});
        write_lines(
            &path,
            &[
                prompt_line("Run the smoke test"),
                title_line("Generated"),
                named.to_string(),
                title_line("Generated again"),
            ],
        );
        assert_eq!(newest_title(&path).as_deref(), Some("smoke test"));
        assert_eq!(meta_of(&path).unwrap().title, "smoke test");
    }

    #[test]
    fn with_no_title_it_falls_back_to_the_first_prompt() {
        let dir = temp_dir("no-title");
        let path = dir.join("s.jsonl");
        write_lines(&path, &[prompt_line("Fix the importer"), filler(1, 100).remove(0)]);

        assert_eq!(newest_title(&path), None);
        assert_eq!(meta_of(&path).unwrap().title, "Fix the importer");
        assert_eq!(peek_cwd_title(&path).unwrap().1.as_deref(), Some("Fix the importer"));
    }

    #[test]
    fn a_title_quoted_in_a_message_is_not_a_title() {
        // Escaped inside a string, the way a tool result or a prompt carries one.
        assert_eq!(ai_title_of(&prompt_line(&title_line("Quoted"))), None);
        // Unescaped but nested: only a top-level record counts.
        let nested = json!({"type": "attachment", "item": {"type": "ai-title", "aiTitle": "Nested"}});
        assert_eq!(ai_title_of(&nested.to_string()), None);
        assert_eq!(ai_title_of(&title_line("  ")), None);
        assert_eq!(ai_title_of(&title_line("Real")).as_deref(), Some("Real"));
    }

    #[test]
    fn a_stray_byte_does_not_blank_a_row() {
        let dir = temp_dir("stray-byte");
        let path = dir.join("s.jsonl");
        let mut bytes = (title_line("Still titled") + "\n").into_bytes();
        bytes.extend_from_slice(&[0xC3]); // half a character, as a mid-write read can see
        fs::write(&path, bytes).unwrap();

        let meta = meta_of(&path).unwrap();
        assert_eq!(meta.title, "Still titled");
        assert_eq!(newest_title(&path).as_deref(), Some("Still titled"));
    }

    #[test]
    fn a_throwaway_slash_command_session_stays_hidden() {
        let dir = temp_dir("throwaway");
        let path = dir.join("s.jsonl");
        write_lines(&path, &[prompt_line("<command-name>/usage</command-name>")]);
        assert!(meta_of(&path).is_none());

        let mut listed = ListedTranscripts::new();
        fs::create_dir_all(dir.join("proj")).unwrap();
        fs::rename(&path, dir.join("proj/s.jsonl")).unwrap();
        assert!(list_sessions_under(&dir, &mut listed).is_empty());
    }

    #[test]
    fn a_relist_reads_only_what_changed() {
        let dir = temp_dir("relist");
        let project = dir.join("proj");
        fs::create_dir_all(&project).unwrap();
        let (kept, gone) = (project.join("kept.jsonl"), project.join("gone.jsonl"));
        write_lines(&kept, &[title_line("Aaaa")]);
        write_lines(&gone, &[title_line("Gone")]);

        let mut listed = ListedTranscripts::new();
        let titles = |listed: &mut ListedTranscripts| {
            let mut t: Vec<String> =
                list_sessions_under(&dir, listed).into_iter().map(|m| m.title).collect();
            t.sort();
            t
        };
        assert_eq!(titles(&mut listed), ["Aaaa", "Gone"]);

        // Same size and same mtime reads as unchanged, so the old row stands. That
        // it stands proves the file wasn't read again.
        let mtime = fs::metadata(&kept).unwrap().modified().unwrap();
        write_lines(&kept, &[title_line("Bbbb")]);
        File::options().write(true).open(&kept).unwrap().set_modified(mtime).unwrap();
        assert_eq!(titles(&mut listed), ["Aaaa", "Gone"]);

        // A changed mtime is a change, and a removed file leaves the list.
        File::options()
            .write(true)
            .open(&kept)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        fs::remove_file(&gone).unwrap();
        assert_eq!(titles(&mut listed), ["Bbbb"]);
        assert_eq!(listed.len(), 1);

        // Growth is a change too, whatever the mtime says.
        let mtime = fs::metadata(&kept).unwrap().modified().unwrap();
        write_lines(&kept, &[title_line("Bbbb"), title_line("Cccc")]);
        File::options().write(true).open(&kept).unwrap().set_modified(mtime).unwrap();
        assert_eq!(titles(&mut listed), ["Cccc"]);
    }

    #[test]
    fn the_holder_of_a_session_is_found_by_its_id() {
        let entries = [
            json!({"pid": 11, "sessionId": "a", "name": "one"}),
            json!({"pid": 22, "sessionId": "b", "name": "desktop-cf"}),
            json!({"pid": 33, "sessionId": "c"}),
        ];
        assert_eq!(holder_of("b", &entries), Some((22, "desktop-cf".to_string())));
        assert_eq!(holder_of("c", &entries), Some((33, String::new())));
        assert_eq!(holder_of("missing", &entries), None);
    }

    /// Real data, read-only. What the app would show right now:
    /// `cargo test --release -- --ignored dump_sessions --nocapture`
    #[test]
    #[ignore]
    fn dump_sessions() {
        let root = projects_dir().unwrap();
        let mut listed = ListedTranscripts::new();
        let started = std::time::Instant::now();
        let rows = list_sessions_under(&root, &mut listed);
        println!("cold list: {} rows in {:?}", rows.len(), started.elapsed());
        let started = std::time::Instant::now();
        let rows = list_sessions_under(&root, &mut listed);
        println!("warm list: {} rows in {:?}", rows.len(), started.elapsed());
        let live = live_sessions();
        for s in &live {
            println!(
                "{} pid {} in {} | {} | refused: {}",
                s.name,
                s.pid,
                s.cwd,
                s.title.as_deref().unwrap_or("(no title)"),
                resume_refusal(&s.session_id).is_some(),
            );
        }
        let ended: Vec<&SessionMeta> = rows
            .iter()
            .filter(|m| live.iter().all(|s| s.session_id != m.session_id))
            .collect();
        let refused = ended.iter().filter(|m| resume_refusal(&m.session_id).is_some());
        println!("not running: {}, refused: {}", ended.len(), refused.count());
        println!("JSON {}", json!({"list": rows, "live": live}));
    }
}
