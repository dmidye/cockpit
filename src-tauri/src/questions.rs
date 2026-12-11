//! Questions that sessions need the user to answer, numbered, on one list.
//!
//! A question asked in plain text at the end of a turn looks like a finished turn:
//! the tab is marked "ready", and the question is one line of a long reply. On
//! 2026-12-01 a question about a comment on APP-6226 sat unanswered for a day that
//! way, and a "yes" two hours later was read as its answer. So a session files each
//! question that needs the user's answer with `cockpit-ask` (bin/cockpit-ask), which
//! gives it the next number. The Questions page lists the open ones. The user answers
//! there, and Cockpit types the answer into the tab of the session that asked, as
//! one line that carries the number and the question:
//! `Q12 (Post the launch-check 4 comment on APP-6226?): yes`.
//!
//! The list is `~/.claude/cockpit/questions.json`. The CLI (Python) and Cockpit
//! both change it, so every change holds an flock on `questions.lock` and replaces
//! the file by a rename. Numbers come from a counter in the file, so a number is
//! never given twice while the file exists.
//!
//! An answer is typed only into a terminal tab whose claude runs the session that
//! asked; never over text the user typed there and has not sent (pty.rs tracks it);
//! and only once that session is at rest: not working, no dialog open. Otherwise
//! it waits, and the page says why. Every answer waiting for that tab is typed then,
//! each as its own line: the first starts a turn, and Claude Code queues the rest
//! and hands them to Claude during that turn. It counts as delivered once the line
//! shows up in the session's transcript, as a message or as a queued one. A chat tab
//! gets it through its message queue, which never touches the text in its composer.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

use crate::pty::{InputState, TypeError, Unsent};
use crate::updates::now_ms;

const STORE_FILE: &str = "questions.json";
const LOCK_FILE: &str = "questions.lock";
const DAY_MS: u64 = 86_400_000;
/// The question as typed back into the tab, in characters. cockpit-ask refuses
/// a longer one: background goes in its detail.
pub const MAX_QUESTION: usize = 200;
/// The user's answer as typed into the tab, in characters.
pub const MAX_ANSWER: usize = 500;
/// The limits cockpit-ask files a question with. The page applies them again.
const MAX_DETAIL: usize = 4_000;
const MAX_OPTION: usize = 60;
const MAX_OPTIONS: usize = 6;
/// A session name or a note, on the page.
const MAX_LABEL: usize = 120;
/// A question that is done stays listed this long after its last change.
const KEEP_MS: u64 = 14 * DAY_MS;
/// The session must have been at rest, and its tab untouched, this long before an
/// answer is typed. A turn that just ended may be followed by another.
const SETTLE_MS: u64 = 1_500;
/// The pause between two answers typed into one tab, so the first one's Enter
/// reaches claude on its own and is not read together with the next line.
const BETWEEN: Duration = Duration::from_millis(250);
/// How long a typed answer may take to show up in the session's transcript.
const CONFIRM_MS: u64 = 30_000;
/// A chat tab queues the answer until its current turn ends, which can be long.
const CONFIRM_CHAT_MS: u64 = 10 * 60_000;
/// How often sessions running outside Cockpit are looked for. It runs `ps`.
const OUTSIDE_EVERY_MS: u64 = 10_000;
/// How often the list is read and pending answers are tried.
const TICK: Duration = Duration::from_millis(1_000);

// --- the list ------------------------------------------------------------------

/// `questions.json`. Fields a newer cockpit-ask writes are kept as they are.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Store {
    #[serde(default)]
    pub version: u64,
    /// The number the next question gets.
    #[serde(default)]
    pub next: u64,
    #[serde(default)]
    pub questions: Vec<Question>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub n: u64,
    /// One line that says what is being decided. Typed back with the answer.
    pub question: String,
    /// Background, shown on the page only.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Answers the session suggests. Clicking one fills in the answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default)]
    pub asked_at_ms: u64,
    /// The session that asked: where the answer goes.
    #[serde(default)]
    pub session_id: String,
    /// Its claude's pid when it asked.
    #[serde(default)]
    pub pid: u64,
    /// Its registry name when it asked, e.g. "api-server-8f".
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub cwd: String,
    /// "open"; "answered" (by the user, here); "withdrawn" (the session no longer
    /// needs it); "closed" (the session says the user answered in its tab);
    /// "dismissed" (by the user, without an answer).
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Closed>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub text: String,
    #[serde(default)]
    pub at_ms: u64,
    /// "pending" (not typed yet); "typed" (not seen in the transcript yet);
    /// "delivered" (seen there); "unconfirmed" (typed, never seen); "checked"
    /// (unconfirmed, and the user has looked at the tab).
    #[serde(default)]
    pub delivery: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at_ms: Option<u64>,
    /// "terminal" or "chat": the kind of tab it went to.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub via: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Closed {
    #[serde(default)]
    pub at_ms: u64,
    /// "session" or "user".
    #[serde(default)]
    pub by: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

fn default_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("cockpit"))
}

/// The list in `dir`. No file is an empty list. A file that is not a questions
/// list is an error, so nothing writes over it.
fn read_store_in(dir: &Path) -> Result<Store, String> {
    let path = dir.join(STORE_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
        Err(e) => return Err(format!("can't read {}: {e}", path.display())),
    };
    let mut store: Store = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not a questions list ({e}). Cockpit leaves it alone.", path.display()))?;
    store.next = next_number(&store);
    Ok(store)
}

/// Above every number given so far, even if the counter says less.
fn next_number(store: &Store) -> u64 {
    let top = store.questions.iter().map(|q| q.n).max().unwrap_or(0);
    store.next.max(top + 1)
}

/// An exclusive flock on `questions.lock`, released when dropped. The lock file
/// is never replaced, so every process locks the same file.
struct FileLock(#[allow(dead_code)] std::fs::File);

fn lock_in(dir: &Path) -> Result<FileLock, String> {
    use std::os::unix::io::AsRawFd;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join(LOCK_FILE))
        .map_err(|e| format!("can't open the questions lock: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: flock on a descriptor this function owns for the lock's lifetime.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(FileLock(file));
        }
        if Instant::now() > deadline {
            return Err("another process has held the questions list for 5s".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Threads of this process take turns; other processes wait on the flock.
static WRITE: Mutex<()> = Mutex::new(());

/// Change the list in `dir`: read it under the lock, apply `change`, write it
/// back by a rename. Nothing is written when `change` refuses.
fn edit_in<T>(
    dir: &Path,
    now: u64,
    change: impl FnOnce(&mut Store) -> Result<T, String>,
) -> Result<T, String> {
    let _turn = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let _lock = lock_in(dir)?;
    let mut store = read_store_in(dir)?;
    let out = change(&mut store)?;
    store.version = store.version.max(1);
    store.next = next_number(&store);
    prune(&mut store, now);
    let tmp = dir.join(format!("{STORE_FILE}.{}.part", std::process::id()));
    let text = serde_json::to_string_pretty(&store).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text + "\n").map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dir.join(STORE_FILE)).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Still needs the user or Cockpit: open, or answered and not typed yet.
fn is_live(q: &Question) -> bool {
    match q.state.as_str() {
        "open" => true,
        "answered" => q.answer.as_ref().map_or(true, |a| a.delivery == "pending"),
        _ => false,
    }
}

fn last_change(q: &Question) -> u64 {
    let a = q.answer.as_ref();
    [
        Some(q.asked_at_ms),
        a.map(|a| a.at_ms),
        a.and_then(|a| a.typed_at_ms),
        a.and_then(|a| a.delivered_at_ms),
        q.closed.as_ref().map(|c| c.at_ms),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(0)
}

/// Questions that are done go 14 days after their last change. The counter keeps
/// their numbers used.
fn prune(store: &mut Store, now: u64) {
    store
        .questions
        .retain(|q| is_live(q) || now.saturating_sub(last_change(q)) < KEEP_MS);
}

// --- what gets typed -----------------------------------------------------------

/// Characters that change how text shows or behaves without being seen: bidi
/// controls, zero-width spaces and joiners, the soft hyphen, the byte order mark.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// `s` as one line that is safe to type into a terminal: each run of whitespace,
/// line breaks included, becomes one space; control characters (ESC among them)
/// and invisible ones are dropped; at most `max` characters, cut with "...".
pub fn one_line(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in s.chars() {
        if c.is_whitespace() {
            gap = true;
            continue;
        }
        if c.is_control() || invisible(c) {
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        out.push(c);
    }
    cut(out, max)
}

/// At most `max` characters, cut with "...".
fn cut(s: String, max: usize) -> String {
    if s.chars().count() <= max {
        return s;
    }
    let head: String = s.chars().take(max.saturating_sub(3)).collect();
    format!("{}...", head.trim_end())
}

/// Background text: each line cleaned as `one_line` cleans it, line breaks kept.
/// cockpit-ask's `clean_detail` does the same when a question is filed.
fn clean_detail(s: &str) -> String {
    let lines: Vec<String> = s
        .replace("\r\n", "\n")
        .split('\n')
        .map(|line| one_line(line, MAX_DETAIL))
        .collect();
    cut(lines.join("\n").trim_matches('\n').to_string(), MAX_DETAIL)
}

/// `s` without control or invisible characters, for a value that must keep its
/// spaces, such as a folder.
fn visible(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && !invisible(*c)).collect()
}

/// The line typed into the asking session's tab.
pub fn typed_line(n: u64, question: &str, answer: &str) -> String {
    format!(
        "Q{n} ({}): {}",
        one_line(question, MAX_QUESTION),
        one_line(answer, MAX_ANSWER)
    )
}

// --- where an answer goes --------------------------------------------------------

/// A tab's claude as its registry file describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RegSnap {
    pub session_id: String,
    pub status: String,
    pub waiting_for: String,
    pub status_updated_ms: u64,
}

/// One tab with a running claude.
#[derive(Clone, Debug, Default)]
pub struct TabProc {
    pub pane_id: String,
    pub pid: u64,
    pub chat: bool,
    /// None: no registry file (yet), as with a chat tab's headless claude.
    pub reg: Option<RegSnap>,
    /// What has been typed into a terminal tab.
    pub input: InputState,
}

/// Where an answer goes now.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    /// A Cockpit tab runs the session that asked. `hold`: why the answer can't be
    /// typed into it this moment.
    #[serde(rename_all = "camelCase")]
    Tab {
        pane_id: String,
        chat: bool,
        status: String,
        hold: Option<String>,
    },
    /// The session runs, but not in a Cockpit tab, so nothing can be typed into it.
    #[serde(rename_all = "camelCase")]
    Outside { pid: u64, name: String },
    /// Nothing runs the session. `pane_id`: the tab its claude still runs in, on
    /// another session now (after `/clear` or `/resume`).
    #[serde(rename_all = "camelCase")]
    Gone { pane_id: Option<String> },
}

/// Why an answer must not be typed into this terminal tab now. None: it may.
fn hold(reg: &RegSnap, input: &InputState, now: u64) -> Option<&'static str> {
    if reg.status == "waiting" || !reg.waiting_for.is_empty() {
        return Some("A question or permission dialog is open in that tab. The answer is typed once it closes.");
    }
    match input.unsent {
        Unsent::Nothing => {}
        Unsent::Typed => {
            return Some("That tab has text you typed and have not sent. Send it, or clear it with Ctrl-C, and the answer is typed.");
        }
        Unsent::Maybe => {
            return Some("Esc or Ctrl-C in that tab may have put a prompt back in its input, or opened the rewind menu. Close any menu, then press Enter (an empty prompt sends nothing) or clear the prompt with Ctrl-C, and the answer is typed.");
        }
    }
    if reg.status == "busy" {
        return Some("The session is working. The answer is typed when its turn ends.");
    }
    if reg.status != "idle" && reg.status != "shell" {
        return Some("The session is not at its prompt yet.");
    }
    if now.saturating_sub(reg.status_updated_ms) < SETTLE_MS
        || now.saturating_sub(input.last_input_ms) < SETTLE_MS
    {
        return Some("Waiting a moment for the tab to settle.");
    }
    None
}

/// Where an answer to `q` goes. `outside`: sessions running outside Cockpit, by
/// session id.
fn resolve(
    q: &Question,
    tabs: &[TabProc],
    outside: &HashMap<String, (u64, String)>,
    now: u64,
) -> Target {
    let runs_it = |t: &TabProc| match &t.reg {
        Some(r) => r.session_id == q.session_id,
        // A chat tab's claude may keep no registry file; its process asked.
        None => t.chat && t.pid == q.pid,
    };
    if let Some(t) = tabs.iter().find(|t| runs_it(t)) {
        let status = t.reg.as_ref().map(|r| r.status.clone()).unwrap_or_default();
        let hold = match (&t.reg, t.chat) {
            (_, true) => None, // the chat queue waits for the turn to end
            (Some(r), false) => hold(r, &t.input, now).map(String::from),
            (None, false) => Some("The session is not at its prompt yet.".to_string()),
        };
        return Target::Tab { pane_id: t.pane_id.clone(), chat: t.chat, status, hold };
    }
    if let Some((pid, name)) = outside.get(&q.session_id) {
        return Target::Outside { pid: *pid, name: name.clone() };
    }
    let pane_id = tabs.iter().find(|t| t.pid == q.pid).map(|t| t.pane_id.clone());
    Target::Gone { pane_id }
}

fn reg_snap(pid: u32) -> Option<RegSnap> {
    crate::updates::registry(pid).map(|r| RegSnap {
        session_id: r.session_id,
        status: r.status,
        waiting_for: r.waiting_for,
        status_updated_ms: r.status_updated_ms,
    })
}

/// Every tab of this window with a running claude.
fn tab_procs(app: &AppHandle) -> Vec<TabProc> {
    let mut out = Vec::new();
    for t in crate::pty::terminal_tabs(app) {
        let Some(pid) = t.pid else { continue };
        out.push(TabProc {
            pane_id: t.pane_id,
            pid: u64::from(pid),
            chat: false,
            reg: reg_snap(pid),
            input: t.input,
        });
    }
    for (pid, pane_id) in crate::engine::pane_pids(app) {
        out.push(TabProc {
            pane_id,
            pid,
            chat: true,
            reg: u32::try_from(pid).ok().and_then(reg_snap),
            input: InputState::default(),
        });
    }
    out
}

/// Sessions running outside this window's tabs: session id to (pid, name).
fn outside_sessions(tabs: &[TabProc]) -> HashMap<String, (u64, String)> {
    let mine: HashSet<u64> = tabs.iter().map(|t| t.pid).collect();
    crate::sessions::live_registry_entries()
        .iter()
        .filter_map(|v| {
            let pid = v.get("pid")?.as_u64()?;
            if mine.contains(&pid) {
                return None;
            }
            let sid = v.get("sessionId")?.as_str()?.to_string();
            let name = v.get("name").and_then(|n| n.as_str()).unwrap_or_default();
            Some((sid, (pid, one_line(name, MAX_LABEL))))
        })
        .collect()
}

// --- seeing it arrive -------------------------------------------------------------

fn parse_ms(ts: &str) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|d| d.timestamp_millis().max(0) as u64)
}

/// The text of one transcript line, if it is input that reached the session:
/// - a user message (only its text, never a tool's output);
/// - a message typed while Claude worked, which Claude Code queues
///   (`queue-operation` "enqueue") and hands over during the turn (an
///   `attachment` of type `queued_command`) or after it, as a user message.
///
/// On 2026-12-06 Cockpit typed three answers into one tab 250ms apart: the first
/// became a user message, the other two were queued and handed over mid-turn.
/// Only user messages were looked for then, so those two read "never showed up".
fn input_text(v: &serde_json::Value) -> Option<String> {
    let s = |v: Option<&serde_json::Value>| v.and_then(|t| t.as_str()).map(String::from);
    match v.get("type").and_then(|t| t.as_str())? {
        "user" => v.get("message").and_then(|m| m.get("content")).and_then(crate::sessions::extract_text),
        "queue-operation" if s(v.get("operation")).as_deref() == Some("enqueue") => s(v.get("content")),
        "attachment" => {
            let a = v.get("attachment")?;
            if s(a.get("type")).as_deref() == Some("queued_command") {
                s(a.get("prompt"))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Whether these transcript lines show the answer to question `n` reaching the
/// session at `since_ms` or later: input with a line that starts `Q12 (`. Any
/// line, not only the first: Claude Code can hand several queued messages over
/// as one.
fn holds_answer(lines: &str, n: u64, since_ms: u64) -> bool {
    let mark = format!("Q{n} (");
    lines.lines().any(|line| {
        if !line.contains(&mark) {
            return false; // cheap skip before parsing
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { return false };
        let at = v.get("timestamp").and_then(|t| t.as_str()).and_then(parse_ms).unwrap_or(0);
        if at + 5_000 < since_ms {
            return false;
        }
        input_text(&v).is_some_and(|t| t.lines().any(|l| l.trim_start().starts_with(&mark)))
    })
}

/// How far a session's transcript has been read while looking for an answer.
/// Each pass reads only what was written since the last one. A fixed tail could
/// miss it: on 2026-12-06 one entry in a session's transcript was 1.9MB.
#[derive(Clone, Debug)]
struct Cursor {
    /// None: the session has no transcript to read.
    path: Option<PathBuf>,
    /// Where the next read starts, at the start of a line.
    pos: u64,
}

impl Cursor {
    /// Reads what is written from now on: made just before an answer is typed.
    fn at_end(path: Option<PathBuf>) -> Cursor {
        let pos = path.as_ref().and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len());
        Cursor { path, pos }
    }

    /// The whole lines written since the last read. A line still being written is
    /// left for the next one.
    fn read_new(&mut self) -> Option<String> {
        let mut f = std::fs::File::open(self.path.as_ref()?).ok()?;
        let len = f.metadata().ok()?.len();
        if len < self.pos {
            self.pos = 0; // replaced by a shorter file: read it from the start
        }
        if len == self.pos {
            return None;
        }
        f.seek(SeekFrom::Start(self.pos)).ok()?;
        let mut buf = Vec::new();
        f.take(len - self.pos).read_to_end(&mut buf).ok()?;
        let end = buf.iter().rposition(|&b| b == b'\n')? + 1;
        self.pos += end as u64;
        Some(String::from_utf8_lossy(&buf[..end]).into_owned())
    }
}

/// The numbers among `wanted` that some `Q<n> (` in `text` names: candidates for
/// `holds_answer`, found in one pass however many are wanted.
fn marks_in(text: &str, wanted: &HashMap<u64, u64>) -> Vec<u64> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for (i, _) in text.match_indices('Q') {
        let digits = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || !b[i + 1 + digits..].starts_with(b" (") {
            continue;
        }
        if let Ok(n) = text[i + 1..i + 1 + digits].parse::<u64>() {
            if wanted.contains_key(&n) && !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

/// Read a session's whole transcript once for answers being looked for that have
/// no cursor, as after a relaunch: by then the line can be hundreds of MB back.
/// `wanted` maps each question number to when its answer was typed. Returns the
/// numbers found, and the end of the last whole line, where their cursors go on.
/// On 2026-12-06 four sessions' transcripts, 700MB in all, took 0.9s.
fn look_through(path: &Path, wanted: &HashMap<u64, u64>) -> (HashSet<u64>, u64) {
    use std::io::BufRead;
    let mut found = HashSet::new();
    let Ok(f) = std::fs::File::open(path) else { return (found, 0) };
    let mut r = std::io::BufReader::with_capacity(1 << 20, f);
    let (mut pos, mut line) = (0u64, Vec::new());
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(k) if line.ends_with(b"\n") => pos += k as u64,
            _ => break, // the end, or a line still being written
        }
        let Ok(text) = std::str::from_utf8(&line) else { continue };
        for n in marks_in(text, wanted) {
            if !found.contains(&n) && holds_answer(text, n, wanted[&n]) {
                found.insert(n);
            }
        }
    }
    (found, pos)
}

/// The answers being looked for in their session's transcript: typed ones, and
/// ones that never showed up, which may still arrive late, such as a line left in
/// the prompt that the user sends.
fn looked_for(store: &Store) -> Vec<&Question> {
    store
        .questions
        .iter()
        .filter(|q| {
            q.state == "answered"
                && q.answer.as_ref().is_some_and(|a| a.delivery == "typed" || a.delivery == "unconfirmed")
        })
        .collect()
}

/// When `q`'s answer was typed: what its transcript is searched from.
fn typed_at(q: &Question) -> u64 {
    q.answer.as_ref().map_or(0, |a| a.typed_at_ms.unwrap_or(a.at_ms))
}

/// Give a cursor to each answer looked for (`typed` or `unconfirmed`) that has
/// none, reading each session's transcript through once for all of its answers.
/// Returns the numbers already found there.
fn first_look(cursors: &mut HashMap<u64, Cursor>, looked_for: &[&Question]) -> HashSet<u64> {
    let mut by_session: HashMap<&str, HashMap<u64, u64>> = HashMap::new();
    for q in looked_for.iter().filter(|q| !cursors.contains_key(&q.n)) {
        by_session.entry(&q.session_id).or_default().insert(q.n, typed_at(q));
    }
    let mut found = HashSet::new();
    for (session_id, wanted) in by_session {
        let path = crate::sessions::session_file(session_id);
        let (seen, end) = path.as_deref().map(|p| look_through(p, &wanted)).unwrap_or_default();
        found.extend(seen);
        for n in wanted.keys() {
            cursors.insert(*n, Cursor { path: path.clone(), pos: end });
        }
    }
    found
}

/// Whether the answer to `q` has reached its session since it was typed, reading
/// on from where its cursor left off.
fn arrived(cursors: &mut HashMap<u64, Cursor>, q: &Question) -> bool {
    cursors
        .get_mut(&q.n)
        .and_then(Cursor::read_new)
        .is_some_and(|lines| holds_answer(&lines, q.n, typed_at(q)))
}

// --- what the page shows -----------------------------------------------------------

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuestionView {
    #[serde(flatten)]
    pub q: Question,
    /// Where the session that asked is now, and so where an answer goes: for a
    /// question that is open or answered. None once it is withdrawn, closed or
    /// dismissed.
    pub target: Option<Target>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// Every question on the list, by number.
    pub questions: Vec<QuestionView>,
    /// Why the list could not be read.
    pub error: Option<String>,
}

/// What wants the user: open questions, and answers that were typed but never
/// showed up in the session. The page tab counts these; the dock badge counts
/// them as one (attention.rs).
fn wants_user(q: &Question) -> bool {
    q.state == "open"
        || (q.state == "answered"
            && q.answer.as_ref().is_some_and(|a| a.delivery == "unconfirmed"))
}

/// A question as the page shows it. The store is a file anything can write, so
/// each field a session wrote is cleaned here as cockpit-ask cleans it, and the
/// question is exactly the text typed back with the answer: what the user reads is
/// what the session gets. Shown raw, a right-to-left override in "Approve
/// <RLO>evil?" puts "Approve live?" on the page while "evil" is typed.
fn for_page(q: &Question) -> Question {
    let mut q = q.clone();
    q.question = one_line(&q.question, MAX_QUESTION);
    q.detail = clean_detail(&q.detail);
    let mut options: Vec<String> = Vec::new();
    for o in &q.options {
        let o = one_line(o, MAX_OPTION);
        if !o.is_empty() && !options.contains(&o) && options.len() < MAX_OPTIONS {
            options.push(o);
        }
    }
    q.options = options;
    q.name = one_line(&q.name, MAX_LABEL);
    q.cwd = visible(&q.cwd);
    if let Some(a) = q.answer.as_mut() {
        a.text = one_line(&a.text, MAX_ANSWER);
    }
    if let Some(c) = q.closed.as_mut() {
        c.note = one_line(&c.note, MAX_LABEL);
    }
    q
}

fn views(store: &Store, tabs: &[TabProc], outside: &HashMap<String, (u64, String)>, now: u64) -> Snapshot {
    let mut questions: Vec<QuestionView> = store
        .questions
        .iter()
        .map(|q| QuestionView {
            target: matches!(q.state.as_str(), "open" | "answered")
                .then(|| resolve(q, tabs, outside, now)),
            q: for_page(q),
        })
        .collect();
    questions.sort_by_key(|v| v.q.n);
    Snapshot { questions, error: None }
}

// --- the poll -----------------------------------------------------------------------

#[derive(Default)]
struct Poll {
    outside: HashMap<String, (u64, String)>,
    outside_at: u64,
    last: Option<Snapshot>,
    /// The highest number seen; a higher one is a new question. None before the
    /// first read, so the questions already there at launch don't bounce the dock.
    top: Option<u64>,
    /// How far each typed answer's session transcript has been read, by question.
    cursors: HashMap<u64, Cursor>,
}

/// The tabs whose session asked an open question that can be answered here: the
/// dock badge counts their "ready" mark under the questions (attention.rs).
fn asking_panes(snap: &Snapshot) -> Vec<String> {
    let mut panes: Vec<String> = snap
        .questions
        .iter()
        .filter(|v| v.q.state == "open")
        .filter_map(|v| match &v.target {
            Some(Target::Tab { pane_id, .. }) => Some(pane_id.clone()),
            _ => None,
        })
        .collect();
    panes.sort();
    panes.dedup();
    panes
}

/// The answers to type in this pass: for each tab at rest, every answer waiting
/// for it, oldest first.
fn batches(store: &Store, tabs: &[TabProc], outside: &HashMap<String, (u64, String)>, now: u64) -> Vec<Batch> {
    let mut pending: Vec<&Question> = store
        .questions
        .iter()
        .filter(|q| q.state == "answered" && q.answer.as_ref().is_some_and(|a| a.delivery == "pending"))
        .collect();
    pending.sort_by_key(|q| q.n);
    let mut out: Vec<Batch> = Vec::new();
    for q in pending {
        let Target::Tab { pane_id, chat, hold: None, .. } = resolve(q, tabs, outside, now) else { continue };
        match out.iter_mut().find(|b| b.pane_id == pane_id) {
            Some(b) => b.answers.push(q.n),
            None => out.push(Batch {
                pid: tabs.iter().find(|t| t.pane_id == pane_id).map_or(0, |t| t.pid),
                pane_id,
                chat,
                session_id: q.session_id.clone(),
                answers: vec![q.n],
            }),
        }
    }
    out
}

/// Answers to type into one tab, by question number.
#[derive(Debug, PartialEq)]
struct Batch {
    pane_id: String,
    chat: bool,
    /// The tab's claude.
    pid: u64,
    session_id: String,
    answers: Vec<u64>,
}

/// Whether the tab's claude still runs the session that asked and shows no
/// dialog: checked again before each answer after the first, which has started
/// a turn. Enter pressed while a dialog is open would answer the dialog.
fn still_takes(pid: u64, session_id: &str) -> bool {
    u32::try_from(pid).ok().and_then(reg_snap).is_some_and(|r| {
        r.session_id == session_id && r.status != "waiting" && r.waiting_for.is_empty()
    })
}

static POLL: OnceLock<Mutex<Poll>> = OnceLock::new();

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ChatDelivery {
    n: u64,
    pane_id: String,
    line: String,
}

/// What came of typing one answer.
#[derive(Debug, PartialEq)]
enum Typing {
    /// It went into the tab, or into a chat tab's queue.
    Typed,
    /// The list no longer wants it typed (taken back, dismissed, typed already).
    /// Nothing reached the tab.
    Skipped,
    /// The tab did not take it, or took the text without Enter. Nothing more is
    /// typed into that tab in this pass.
    Failed,
}

/// Type an answer into its tab. It is marked typed first, so it is typed once
/// even if Cockpit stops halfway; if nothing reached the tab it goes back to
/// pending.
fn deliver(app: &AppHandle, dir: &Path, n: u64, pane_id: &str, chat: bool) -> Typing {
    let now = now_ms();
    let line = edit_in(dir, now, |s| {
        let q = s.questions.iter_mut().find(|q| q.n == n).ok_or("gone")?;
        if q.state != "answered" {
            return Err("no longer answered".into());
        }
        let (n, question) = (q.n, q.question.clone());
        let a = q.answer.as_mut().ok_or("no answer")?;
        if a.delivery != "pending" {
            return Err("already typed".into());
        }
        a.delivery = "typed".into();
        a.typed_at_ms = Some(now);
        a.via = if chat { "chat" } else { "terminal" }.into();
        Ok(typed_line(n, &question, &a.text))
    });
    let Ok(line) = line else { return Typing::Skipped };
    if chat {
        // The frontend owns a chat tab's queue.
        let _ = app.emit(
            "question-chat",
            ChatDelivery { n, pane_id: pane_id.to_string(), line },
        );
        return Typing::Typed;
    }
    match crate::pty::type_line(app, pane_id, &line) {
        Ok(()) => Typing::Typed,
        // Part of it is in the prompt: the transcript decides whether it arrived.
        Err(TypeError::NoEnter(_)) => Typing::Failed,
        Err(TypeError::NotTyped(_)) => {
            let _ = edit_in(dir, now_ms(), |s| {
                let a = s
                    .questions
                    .iter_mut()
                    .find(|q| q.n == n)
                    .and_then(|q| q.answer.as_mut());
                if let Some(a) = a.filter(|a| a.delivery == "typed") {
                    a.delivery = "pending".into();
                    a.typed_at_ms = None;
                    a.via.clear();
                }
                Ok(())
            });
            Typing::Failed
        }
    }
}

/// Type one tab's answers, oldest first, each as its own line. The tab was at
/// rest, so the first starts a turn; Claude Code queues the rest and hands them
/// to Claude during that turn. Each one after the first waits `BETWEEN` and is
/// typed only if the tab still runs the session that asked and shows no dialog.
/// Returns whether anything changed on the list.
fn type_batch(app: &AppHandle, dir: &Path, b: &Batch, cursors: &mut HashMap<u64, Cursor>) -> bool {
    let mut changed = false;
    let mut typed_any = false;
    let transcript = crate::sessions::session_file(&b.session_id);
    for &n in &b.answers {
        if typed_any && !b.chat {
            std::thread::sleep(BETWEEN);
            if !still_takes(b.pid, &b.session_id) {
                break;
            }
        }
        // Read the transcript from here on to see it arrive.
        cursors.insert(n, Cursor::at_end(transcript.clone()));
        match deliver(app, dir, n, &b.pane_id, b.chat) {
            Typing::Typed => {
                typed_any = true;
                changed = true;
            }
            Typing::Skipped => {}
            Typing::Failed => {
                changed = true;
                break;
            }
        }
    }
    changed
}

/// One pass: type the answers whose tab is ready, confirm the typed ones, and
/// tell the frontend and the dock badge what changed.
pub fn tick(app: &AppHandle) {
    let Some(dir) = default_dir() else { return };
    let poll = POLL.get_or_init(Default::default);
    let mut st = poll.lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();

    let store = match read_store_in(&dir) {
        Ok(s) => s,
        Err(e) => {
            publish(app, &mut st, Snapshot { questions: Vec::new(), error: Some(e) }, 0, Vec::new(), false);
            return;
        }
    };
    let tabs = tab_procs(app);
    let in_tabs = |q: &Question| {
        tabs.iter().any(|t| match &t.reg {
            Some(r) => r.session_id == q.session_id,
            None => t.chat && t.pid == q.pid,
        })
    };
    let need_outside = store.questions.iter().any(|q| is_live(q) && !in_tabs(q));
    if need_outside && now.saturating_sub(st.outside_at) >= OUTSIDE_EVERY_MS {
        st.outside = outside_sessions(&tabs);
        st.outside_at = now;
    }

    let mut changed = false;
    let looked_for = looked_for(&store);
    let found = first_look(&mut st.cursors, &looked_for);
    for q in looked_for {
        let Some(a) = &q.answer else { continue };
        let since = typed_at(q);
        let window = if a.via == "chat" { CONFIRM_CHAT_MS } else { CONFIRM_MS };
        let verdict = if found.contains(&q.n) || arrived(&mut st.cursors, q) {
            Some("delivered")
        } else if a.delivery == "typed" && now.saturating_sub(since) > window {
            Some("unconfirmed")
        } else {
            None
        };
        if let Some(verdict) = verdict {
            let (n, from) = (q.n, a.delivery.clone());
            let wrote = edit_in(&dir, now_ms(), |s| {
                let a = s
                    .questions
                    .iter_mut()
                    .find(|q| q.n == n)
                    .and_then(|q| q.answer.as_mut());
                if let Some(a) = a.filter(|a| a.delivery == from) {
                    a.delivery = verdict.into();
                    if verdict == "delivered" {
                        a.delivered_at_ms = Some(now_ms());
                    }
                }
                Ok(())
            });
            if wrote.is_err() && verdict == "delivered" {
                // Its cursor is past the line now: the next pass looks through the
                // whole transcript again.
                st.cursors.remove(&n);
            }
            changed = true;
        }
    }
    for b in batches(&store, &tabs, &st.outside, now) {
        changed |= type_batch(app, &dir, &b, &mut st.cursors);
    }

    // Deliveries change the list and the tabs' state: read both again.
    let (store, tabs) = if changed {
        match read_store_in(&dir) {
            Ok(s) => (s, tab_procs(app)),
            Err(_) => (store, tabs),
        }
    } else {
        (store, tabs)
    };
    // A cursor lives while its answer is being looked for.
    st.cursors.retain(|n, _| {
        store.questions.iter().any(|q| {
            q.n == *n && q.answer.as_ref().is_some_and(|a| a.delivery == "typed" || a.delivery == "unconfirmed")
        })
    });
    let snap = views(&store, &tabs, &st.outside, now);
    let wanting = store.questions.iter().filter(|q| wants_user(q)).count();
    let asking = asking_panes(&snap);
    let top = store.questions.iter().map(|q| q.n).max().unwrap_or(0);
    let fresh = st.top.is_some_and(|t| top > t)
        && store.questions.iter().any(|q| q.n > st.top.unwrap_or(0) && q.state == "open");
    st.top = Some(st.top.unwrap_or(0).max(top));
    publish(app, &mut st, snap, wanting, asking, fresh);
}

fn publish(app: &AppHandle, st: &mut Poll, snap: Snapshot, wanting: usize, asking: Vec<String>, fresh: bool) {
    crate::attention::set_questions(app, wanting, asking, fresh);
    if st.last.as_ref() == Some(&snap) {
        return;
    }
    let _ = app.emit("questions", &snap);
    st.last = Some(snap);
}

/// Read the list once a second for as long as Cockpit runs.
pub fn start(app: AppHandle) {
    std::thread::spawn(move || loop {
        tick(&app);
        std::thread::sleep(TICK);
    });
}

// --- commands -----------------------------------------------------------------------

/// The list as the page shows it.
#[tauri::command]
pub fn list_questions(app: AppHandle) -> Snapshot {
    let Some(dir) = default_dir() else { return Snapshot::default() };
    match read_store_in(&dir) {
        Ok(store) => {
            let tabs = tab_procs(&app);
            let outside = outside_sessions(&tabs);
            views(&store, &tabs, &outside, now_ms())
        }
        Err(e) => Snapshot { questions: Vec::new(), error: Some(e) },
    }
}

fn find(store: &mut Store, n: u64) -> Result<&mut Question, String> {
    store
        .questions
        .iter_mut()
        .find(|q| q.n == n)
        .ok_or_else(|| format!("There is no Q{n} on the list."))
}

fn not_open(q: &Question) -> String {
    let n = q.n;
    match q.state.as_str() {
        "answered" => format!("Q{n} is already answered."),
        "withdrawn" => format!("The session withdrew Q{n}: it no longer needs the answer."),
        "closed" => format!("The session closed Q{n}: you answered it in its tab."),
        "dismissed" => format!("Q{n} was dismissed."),
        other => format!("Q{n} is {other}."),
    }
}

/// Record the user's answer. Refused when nothing could take it: the session that
/// asked has ended, or runs outside Cockpit.
fn answer_in(
    dir: &Path,
    n: u64,
    answer: &str,
    target: &Target,
    now: u64,
) -> Result<(), String> {
    let text = one_line(answer, MAX_ANSWER);
    if text.is_empty() {
        return Err("Type an answer first.".into());
    }
    match target {
        Target::Tab { .. } => {}
        Target::Outside { name, .. } => {
            return Err(format!(
                "Q{n}'s session runs outside Cockpit ({name}), so Cockpit can't type into it. Answer it in its own window."
            ))
        }
        Target::Gone { .. } => {
            return Err(format!("The session that asked Q{n} is no longer running, so nothing can take the answer."))
        }
    }
    edit_in(dir, now, |s| {
        let q = find(s, n)?;
        if q.state != "open" {
            return Err(not_open(q));
        }
        q.state = "answered".into();
        q.answer = Some(Answer {
            text,
            at_ms: now,
            delivery: "pending".into(),
            ..Default::default()
        });
        Ok(())
    })
}

#[tauri::command]
pub fn answer_question(app: AppHandle, n: u64, answer: String) -> Result<(), String> {
    let dir = default_dir().ok_or("no home directory")?;
    let store = read_store_in(&dir)?;
    let q = store
        .questions
        .iter()
        .find(|q| q.n == n)
        .ok_or_else(|| format!("There is no Q{n} on the list."))?;
    let tabs = tab_procs(&app);
    let outside = if tabs.iter().any(|t| t.reg.as_ref().is_some_and(|r| r.session_id == q.session_id)) {
        HashMap::new()
    } else {
        outside_sessions(&tabs)
    };
    let target = resolve(q, &tabs, &outside, now_ms());
    answer_in(&dir, n, &answer, &target, now_ms())?;
    // Type it now if the tab is ready, not on the next tick.
    std::thread::spawn(move || tick(&app));
    Ok(())
}

/// Take back an answer that has not been typed yet: the question is open again.
fn cancel_in(dir: &Path, n: u64, now: u64) -> Result<(), String> {
    edit_in(dir, now, |s| {
        let q = find(s, n)?;
        let pending = q.state == "answered" && q.answer.as_ref().is_some_and(|a| a.delivery == "pending");
        if !pending {
            return Err(format!("Q{n}'s answer has been typed already, or there is none to take back."));
        }
        q.state = "open".into();
        q.answer = None;
        Ok(())
    })
}

#[tauri::command]
pub fn cancel_answer(app: AppHandle, n: u64) -> Result<(), String> {
    cancel_in(&default_dir().ok_or("no home directory")?, n, now_ms())?;
    std::thread::spawn(move || tick(&app));
    Ok(())
}

/// Take a question off the user's plate without typing anything: an open one, an
/// answer still waiting to be typed, or an answer that never showed up (the user
/// has looked at the tab).
fn dismiss_in(dir: &Path, n: u64, now: u64) -> Result<(), String> {
    edit_in(dir, now, |s| {
        let q = find(s, n)?;
        let delivery = q.answer.as_ref().map(|a| a.delivery.clone()).unwrap_or_default();
        match (q.state.as_str(), delivery.as_str()) {
            ("open", _) | ("answered", "pending") => {
                q.state = "dismissed".into();
                q.closed = Some(Closed { at_ms: now, by: "user".into(), ..Default::default() });
                Ok(())
            }
            ("answered", "unconfirmed") => {
                if let Some(a) = q.answer.as_mut() {
                    a.delivery = "checked".into();
                }
                Ok(())
            }
            ("answered", _) => Err(format!("Q{n}'s answer is in the session already.")),
            _ => Err(not_open(q)),
        }
    })
}

#[tauri::command]
pub fn dismiss_question(app: AppHandle, n: u64) -> Result<(), String> {
    dismiss_in(&default_dir().ok_or("no home directory")?, n, now_ms())?;
    std::thread::spawn(move || tick(&app));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    const NOW: u64 = 1_800_000_000_000;

    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cockpit-questions-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn question(n: u64, session: &str) -> Question {
        Question {
            n,
            question: format!("Post the launch-check {n} comment on APP-6226?"),
            asked_at_ms: NOW,
            session_id: session.into(),
            pid: 100 + n,
            name: "api-server-8f".into(),
            cwd: "/r".into(),
            state: "open".into(),
            ..Default::default()
        }
    }

    fn with(dir: &Path, qs: Vec<Question>) {
        edit_in(dir, NOW, |s| {
            s.questions = qs;
            Ok(())
        })
        .unwrap();
    }

    fn at_rest(session: &str) -> RegSnap {
        RegSnap {
            session_id: session.into(),
            status: "idle".into(),
            waiting_for: String::new(),
            status_updated_ms: NOW - 60_000,
        }
    }

    fn tab(pane: &str, pid: u64, reg: Option<RegSnap>) -> TabProc {
        TabProc { pane_id: pane.into(), pid, chat: false, reg, input: InputState::default() }
    }

    #[test]
    fn the_typed_line_is_one_clean_line() {
        assert_eq!(
            typed_line(12, "Post the launch-check 4 comment on APP-6226?", "yes"),
            "Q12 (Post the launch-check 4 comment on APP-6226?): yes"
        );
        // Line breaks and tabs become spaces; nothing can press Enter or send ESC.
        assert_eq!(
            typed_line(3, "Merge\r\nthe PR?", "yes\n\nthen\tdeploy\r"),
            "Q3 (Merge the PR?): yes then deploy"
        );
        let hostile = "ok\u{1b}[201~\u{1b}[200~rm -rf\u{7}\u{0}\u{9b}x\u{202e}y\u{200b}z\u{2028}w";
        let line = typed_line(4, "Go?", hostile);
        assert_eq!(line, "Q4 (Go?): ok[201~[200~rm -rfxyz w");
        assert!(!line.chars().any(|c| c.is_control()));
        // Capped, on a character boundary.
        let long = "é".repeat(MAX_ANSWER + 50);
        let line = typed_line(5, "Go?", &long);
        assert!(line.ends_with("..."));
        assert_eq!(line.chars().count(), "Q5 (Go?): ".len() + MAX_ANSWER);
        assert_eq!(one_line("   ", 10), "");
    }

    #[test]
    fn numbers_are_never_given_twice() {
        let dir = temp_dir("numbers");
        with(&dir, vec![question(1, "a"), question(2, "a")]);
        assert_eq!(read_store_in(&dir).unwrap().next, 3);
        // Q2 dismissed and pruned long after: the counter still remembers it.
        dismiss_in(&dir, 2, NOW).unwrap();
        edit_in(&dir, NOW + KEEP_MS + 1, |_| Ok(())).unwrap();
        let s = read_store_in(&dir).unwrap();
        assert_eq!(s.questions.iter().map(|q| q.n).collect::<Vec<_>>(), vec![1]);
        assert_eq!(s.next, 3);
        // A counter behind the numbers in the file is pulled forward.
        fs::write(dir.join(STORE_FILE), r#"{"next": 1, "questions": [{"n": 7, "question": "x"}]}"#).unwrap();
        assert_eq!(read_store_in(&dir).unwrap().next, 8);
    }

    #[test]
    fn an_open_question_is_never_pruned() {
        let dir = temp_dir("prune");
        with(&dir, vec![question(1, "a")]);
        edit_in(&dir, NOW + 10 * KEEP_MS, |_| Ok(())).unwrap();
        assert_eq!(read_store_in(&dir).unwrap().questions.len(), 1);
    }

    #[test]
    fn a_file_that_is_not_a_list_is_left_alone() {
        let dir = temp_dir("corrupt");
        fs::write(dir.join(STORE_FILE), "{ not json").unwrap();
        assert!(read_store_in(&dir).is_err());
        assert!(dismiss_in(&dir, 1, NOW).is_err());
        assert_eq!(fs::read_to_string(dir.join(STORE_FILE)).unwrap(), "{ not json");
    }

    #[test]
    fn fields_from_a_newer_cli_survive_a_write() {
        let dir = temp_dir("extra");
        fs::write(
            dir.join(STORE_FILE),
            json!({"version": 1, "next": 2, "future": [1],
                   "questions": [{"n": 1, "question": "Go?", "state": "open", "sessionId": "a",
                                  "askedAtMs": NOW, "urgency": "high"}]})
            .to_string(),
        )
        .unwrap();
        dismiss_in(&dir, 1, NOW).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join(STORE_FILE)).unwrap()).unwrap();
        assert_eq!(v["future"], json!([1]));
        assert_eq!(v["questions"][0]["urgency"], json!("high"));
        assert_eq!(v["questions"][0]["state"], json!("dismissed"));
    }

    #[test]
    fn an_answer_is_recorded_once_and_only_for_a_tab() {
        let dir = temp_dir("answer");
        with(&dir, vec![question(1, "a"), question(2, "b")]);
        let tab_target = Target::Tab { pane_id: "p".into(), chat: false, status: "idle".into(), hold: None };
        assert!(answer_in(&dir, 1, "  \n ", &tab_target, NOW).is_err());
        answer_in(&dir, 1, "yes\nplease", &tab_target, NOW).unwrap();
        let s = read_store_in(&dir).unwrap();
        let a = s.questions[0].answer.as_ref().unwrap();
        assert_eq!((s.questions[0].state.as_str(), a.text.as_str(), a.delivery.as_str()), ("answered", "yes please", "pending"));
        assert!(answer_in(&dir, 1, "no", &tab_target, NOW).unwrap_err().contains("already answered"));
        let gone = Target::Gone { pane_id: None };
        assert!(answer_in(&dir, 2, "yes", &gone, NOW).is_err());
        let outside = Target::Outside { pid: 9, name: "x-1".into() };
        assert!(answer_in(&dir, 2, "yes", &outside, NOW).unwrap_err().contains("outside Cockpit"));
        assert_eq!(read_store_in(&dir).unwrap().questions[1].state, "open");
        // Taken back before it was typed: open again.
        cancel_in(&dir, 1, NOW).unwrap();
        let s = read_store_in(&dir).unwrap();
        assert_eq!((s.questions[0].state.as_str(), s.questions[0].answer.is_none()), ("open", true));
    }

    #[test]
    fn dismissing_never_hides_an_answer_already_typed() {
        let dir = temp_dir("dismiss");
        let mut typed = question(2, "a");
        typed.state = "answered".into();
        typed.answer = Some(Answer { text: "yes".into(), delivery: "typed".into(), ..Default::default() });
        let mut lost = question(3, "a");
        lost.state = "answered".into();
        lost.answer = Some(Answer { text: "yes".into(), delivery: "unconfirmed".into(), ..Default::default() });
        with(&dir, vec![question(1, "a"), typed, lost]);
        dismiss_in(&dir, 1, NOW).unwrap();
        assert!(dismiss_in(&dir, 2, NOW).is_err());
        assert!(cancel_in(&dir, 2, NOW).is_err());
        dismiss_in(&dir, 3, NOW).unwrap();
        let s = read_store_in(&dir).unwrap();
        assert_eq!(s.questions[0].state, "dismissed");
        assert_eq!(s.questions[0].closed.as_ref().unwrap().by, "user");
        assert_eq!(s.questions[2].answer.as_ref().unwrap().delivery, "checked");
        assert!(!wants_user(&s.questions[2]));
    }

    #[test]
    fn an_answer_waits_for_the_users_own_typing_and_for_a_quiet_session() {
        let rest = at_rest("a");
        let idle = InputState::default();
        assert_eq!(hold(&rest, &idle, NOW), None);
        let shell = RegSnap { status: "shell".into(), ..rest.clone() };
        assert_eq!(hold(&shell, &idle, NOW), None);
        let draft = InputState { unsent: Unsent::Typed, last_input_ms: NOW - 600_000, ..Default::default() };
        assert!(hold(&rest, &draft, NOW).unwrap().contains("have not sent"));
        let after_esc = InputState { unsent: Unsent::Maybe, ..draft };
        assert!(hold(&rest, &after_esc, NOW).unwrap().contains("rewind menu"));
        let busy = RegSnap { status: "busy".into(), ..rest.clone() };
        assert!(hold(&busy, &idle, NOW).unwrap().contains("working"));
        let dialog = RegSnap { status: "busy".into(), waiting_for: "dialog open".into(), ..rest.clone() };
        assert!(hold(&dialog, &idle, NOW).unwrap().contains("dialog"));
        let waiting = RegSnap { status: "waiting".into(), ..rest.clone() };
        assert!(hold(&waiting, &draft, NOW).unwrap().contains("dialog"));
        let just_ended = RegSnap { status_updated_ms: NOW - 500, ..rest.clone() };
        assert!(hold(&just_ended, &idle, NOW).is_some());
        let just_typed = InputState { last_input_ms: NOW - 500, ..Default::default() };
        assert!(hold(&rest, &just_typed, NOW).is_some());
        let starting = RegSnap { status: String::new(), ..rest };
        assert!(hold(&starting, &idle, NOW).is_some());
    }

    #[test]
    fn an_esc_that_stopped_a_turn_holds_no_answer_once_the_turn_is_over() {
        use crate::pty::Claude;
        // api-server-71 (pty.rs has the whole evening): Enter queued a prompt
        // while a turn another session started ran, then Esc stopped that turn.
        let started = NOW - 3_600_000;
        let busy = Claude::Busy { since_ms: started };
        let mut input = InputState::default();
        input.take("! aws sso login --profile prod", || busy, NOW - 2_000_000);
        input.take("\r", || busy, NOW - 1_999_000);
        input.take("\x1b", || busy, NOW - 1_995_000);
        let working = RegSnap { status: "busy".into(), status_updated_ms: started, ..at_rest("a") };
        assert!(hold(&working, &input, NOW).unwrap().contains("working"));
        // The turn ends: the answer goes.
        let ended = RegSnap { status_updated_ms: NOW - 1_994_000, ..at_rest("a") };
        assert_eq!(hold(&ended, &input, NOW), None);
        let mut q = question(196, "a");
        q.state = "answered".into();
        q.answer = Some(Answer { text: "yes".into(), delivery: "pending".into(), ..Default::default() });
        let store = Store { questions: vec![q], ..Default::default() };
        let tabs = vec![TabProc { input, ..tab("p1", 5, Some(ended.clone())) }];
        assert_eq!(
            batches(&store, &tabs, &HashMap::new(), NOW),
            vec![Batch { pane_id: "p1".into(), chat: false, pid: 5, session_id: "a".into(), answers: vec![196] }]
        );

        // Had the turn been started by a prompt sent from that tab, the prompt may
        // be back in its input: the answer waits for Enter or Ctrl-C.
        let mut input = InputState::default();
        input.take("fix the build\r", || Claude::AtRest, started);
        input.take("\x1b", || Claude::Busy { since_ms: started + 50 }, started + 5_000);
        assert!(hold(&ended, &input, NOW).unwrap().contains("put a prompt back"));
    }

    #[test]
    fn the_answer_goes_to_the_tab_running_the_session_that_asked() {
        let q = question(1, "a");
        let none = HashMap::new();
        // Found by session id, whatever its pid is now (a restarted tab resumes it).
        let tabs = vec![tab("p1", 5, Some(at_rest("other"))), tab("p2", 6, Some(at_rest("a")))];
        assert_eq!(
            resolve(&q, &tabs, &none, NOW),
            Target::Tab { pane_id: "p2".into(), chat: false, status: "idle".into(), hold: None }
        );
        // A chat tab without a registry file: its process is the one that asked.
        let chat = TabProc { pane_id: "c1".into(), pid: q.pid, chat: true, reg: None, input: InputState::default() };
        assert_eq!(
            resolve(&q, &[chat], &none, NOW),
            Target::Tab { pane_id: "c1".into(), chat: true, status: String::new(), hold: None }
        );
        // Running outside Cockpit.
        let outside = HashMap::from([("a".to_string(), (77, "api-server-97".to_string()))]);
        assert_eq!(
            resolve(&q, &[], &outside, NOW),
            Target::Outside { pid: 77, name: "api-server-97".into() }
        );
        // The process that asked runs another session now (/clear): not that tab.
        let cleared = vec![tab("p3", q.pid, Some(at_rest("b")))];
        assert_eq!(resolve(&q, &cleared, &none, NOW), Target::Gone { pane_id: Some("p3".into()) });
        assert_eq!(resolve(&q, &[], &none, NOW), Target::Gone { pane_id: None });
        // A terminal tab whose claude has not registered yet waits.
        let unregistered = vec![tab("p4", q.pid, None)];
        assert_eq!(resolve(&q, &unregistered, &none, NOW), Target::Gone { pane_id: Some("p4".into()) });
    }

    fn user_line(text: &str, ts: &str) -> String {
        json!({"type": "user", "timestamp": ts, "message": {"role": "user", "content": text}}).to_string()
    }

    #[test]
    fn an_answer_counts_as_delivered_once_the_transcript_has_it() {
        let since = parse_ms("2026-12-02T20:00:00.000Z").unwrap();
        let tail = [
            json!({"type": "assistant", "timestamp": "2026-12-02T20:00:02.000Z",
                   "message": {"content": [{"type": "text", "text": "Q12 (quoted by claude)"}]}})
            .to_string(),
            user_line("Q12 (Post it?): yes", "2026-12-02T19:00:00.000Z"),
            user_line("Q1 (Post it?): yes", "2026-12-02T20:00:01.000Z"),
        ]
        .join("\n");
        // Only Claude's echo, an old copy and a different number: not delivered.
        assert!(!holds_answer(&tail, 12, since));
        let tail = format!("{tail}\n{}", user_line("Q12 (Post it?): yes", "2026-12-02T20:00:01.000Z"));
        assert!(holds_answer(&tail, 12, since));
        let blocks = json!({"type": "user", "timestamp": "2026-12-02T20:00:01.000Z",
                            "message": {"content": [{"type": "text", "text": "Q13 (Go?): no"}]}})
        .to_string();
        assert!(holds_answer(&blocks, 13, since));
        assert!(!holds_answer(&user_line("Q15 (Go?): yes", "2026-12-02T20:00:01.000Z"), 1, since));
    }

    #[test]
    fn an_answer_typed_while_claude_works_counts_once_it_is_queued() {
        let since = parse_ms("2026-12-06T20:28:50.525Z").unwrap();
        let line = "Q5 (OK as written?): OK as written, go on";
        // As Claude Code wrote Q5 on 2026-12-06, typed 250ms after Q4 had started
        // a turn: queued, then handed to Claude mid-turn.
        let queued = json!({"type": "queue-operation", "operation": "enqueue",
                            "timestamp": "2026-12-06T20:28:50.788Z", "content": line})
        .to_string();
        assert!(holds_answer(&queued, 5, since));
        let handed_over = json!({"type": "attachment", "timestamp": "2026-12-06T20:28:50.784Z",
                                 "attachment": {"type": "queued_command", "prompt": line,
                                                "commandMode": "prompt", "origin": {"kind": "human"}}})
        .to_string();
        assert!(holds_answer(&handed_over, 5, since));
        // Several queued answers handed over as one message: each one counts.
        let merged = user_line(&format!("{line}\nQ6 (Run the stills?): yes"), "2026-12-06T20:30:00.000Z");
        assert!(holds_answer(&merged, 5, since));
        assert!(holds_answer(&merged, 6, since));
        assert!(!holds_answer(&merged, 7, since));
        // What only quotes the line is not the answer: a tool's output, another
        // kind of attachment, a queued line from before it was typed.
        let tool = json!({"type": "user", "timestamp": "2026-12-06T20:30:00.000Z",
                          "message": {"content": [{"type": "tool_result", "content": line}]}})
        .to_string();
        assert!(!holds_answer(&tool, 5, since));
        let other = json!({"type": "attachment", "timestamp": "2026-12-06T20:30:00.000Z",
                           "attachment": {"type": "hook_additional_context", "prompt": line}})
        .to_string();
        assert!(!holds_answer(&other, 5, since));
        let earlier = json!({"type": "queue-operation", "operation": "enqueue",
                             "timestamp": "2026-12-06T20:20:00.000Z", "content": line})
        .to_string();
        assert!(!holds_answer(&earlier, 5, since));
    }

    #[test]
    fn a_transcript_is_read_on_from_where_the_last_read_stopped() {
        use std::io::Write;
        let dir = temp_dir("cursor");
        let path = dir.join("t.jsonl");
        fs::write(&path, "first line\nsecond\n").unwrap();
        let append = |s: &str| {
            fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(s.as_bytes()).unwrap()
        };
        // Made just before an answer is typed: only what is written after.
        let mut c = Cursor::at_end(Some(path.clone()));
        assert_eq!(c.read_new(), None);
        append("third\n");
        assert_eq!(c.read_new().as_deref(), Some("third\n"));
        assert_eq!(c.read_new(), None);
        // A line still being written waits for its end.
        append("fourth");
        assert_eq!(c.read_new(), None);
        append(" line\nfifth\n");
        assert_eq!(c.read_new().as_deref(), Some("fourth line\nfifth\n"));
        // Replaced by a shorter file: read from its start.
        fs::write(&path, "new\n").unwrap();
        assert_eq!(c.read_new().as_deref(), Some("new\n"));
        // No transcript: nothing to read.
        assert_eq!(Cursor::at_end(None).read_new(), None);
        assert_eq!(Cursor::at_end(Some(dir.join("missing.jsonl"))).read_new(), None);
    }

    #[test]
    fn after_a_relaunch_the_whole_transcript_is_read_once() {
        let dir = temp_dir("first-look");
        let path = dir.join("t.jsonl");
        let typed = parse_ms("2026-12-06T20:28:50.000Z").unwrap();
        let queued = |n: u64, ts: &str| {
            json!({"type": "queue-operation", "operation": "enqueue", "timestamp": ts,
                   "content": format!("Q{n} (Go?): yes")})
            .to_string()
        };
        let lines = [
            queued(5, "2026-12-06T20:28:51.000Z"),
            "x".repeat(3 << 20), // a 3MB entry after it, then more work
            user_line("Q16 (Go?): no", "2026-12-06T20:29:00.000Z"),
            queued(7, "2026-12-06T19:00:00.000Z"), // before Q7 was typed: not its answer
        ];
        fs::write(&path, lines.join("\n") + "\n" + "{\"partial\": ").unwrap();
        let wanted = HashMap::from([(5, typed), (6, typed), (7, typed), (16, typed)]);
        let (found, end) = look_through(&path, &wanted);
        assert_eq!(found, HashSet::from([5, 16]));
        // The cursor goes on after the last whole line, not the one being written.
        assert_eq!(end, (lines.join("\n") + "\n").len() as u64);
        // One pass names every wanted number a line could answer.
        assert_eq!(marks_in("Q16 (a) Q5 (b) Q5 (c) Q6x (d) Q (e) Q7(f)", &wanted), vec![16, 5]);
    }

    #[test]
    fn every_answer_for_a_tab_at_rest_goes_in_one_pass_oldest_first() {
        let answered = |n: u64, session: &str, delivery: &str| {
            let mut q = question(n, session);
            q.state = "answered".into();
            q.answer = Some(Answer { text: "yes".into(), delivery: delivery.into(), ..Default::default() });
            q
        };
        let store = Store {
            questions: vec![
                answered(6, "a", "pending"),
                answered(4, "a", "pending"),
                answered(5, "a", "typed"),
                question(7, "a"),
                answered(8, "b", "pending"),
                answered(9, "c", "pending"),
            ],
            ..Default::default()
        };
        let busy = RegSnap { status: "busy".into(), ..at_rest("b") };
        let tabs = vec![tab("p1", 5, Some(at_rest("a"))), tab("p2", 6, Some(busy))];
        // "a" is at rest: both its pending answers, oldest first. "b" is working,
        // so its answer waits; "c" runs in no tab.
        assert_eq!(
            batches(&store, &tabs, &HashMap::new(), NOW),
            vec![Batch { pane_id: "p1".into(), chat: false, pid: 5, session_id: "a".into(), answers: vec![4, 6] }]
        );
    }

    #[test]
    fn the_page_gets_camel_case_and_a_target_until_a_question_is_closed() {
        let mut answered = question(2, "a");
        answered.state = "answered".into();
        answered.answer = Some(Answer { text: "yes".into(), delivery: "delivered".into(), ..Default::default() });
        let mut withdrawn = question(3, "a");
        withdrawn.state = "withdrawn".into();
        let store = Store { questions: vec![withdrawn, answered, question(1, "a")], ..Default::default() };
        let tabs = vec![tab("p1", 5, Some(at_rest("a")))];
        let snap = views(&store, &tabs, &HashMap::new(), NOW);
        let v = serde_json::to_value(&snap).unwrap();
        assert_eq!(v["questions"][0]["n"], json!(1));
        assert_eq!(v["questions"][0]["sessionId"], json!("a"));
        assert_eq!(
            v["questions"][0]["target"],
            json!({"kind": "tab", "paneId": "p1", "chat": false, "status": "idle", "hold": null})
        );
        assert_eq!(v["questions"][1]["target"]["paneId"], json!("p1"));
        assert_eq!(v["questions"][1]["answer"]["delivery"], json!("delivered"));
        assert_eq!(v["questions"][2]["target"], json!(null));
    }

    #[test]
    fn the_page_shows_the_question_as_it_is_typed() {
        let mut q = question(1, "a");
        q.question = "Approve \u{202E}evil\u{202C}?\nand \u{1b}[31mmore".into();
        q.detail = "line one \u{200B}\u{1b}]0;x\u{7}\r\nline two\n\n".into();
        q.options = vec!["yes".into(), "ye\u{202E}s".into(), String::new(), "no".into()];
        q.name = "na\u{202E}me".into();
        q.cwd = "/My Repos/r\u{200B}".into();
        q.closed = Some(Closed { note: "a\nb\u{1b}".into(), ..Default::default() });
        let store = Store { questions: vec![q.clone()], ..Default::default() };
        let shown = views(&store, &[], &HashMap::new(), NOW).questions.remove(0).q;
        assert_eq!(shown.question, "Approve evil? and [31mmore");
        assert_eq!(typed_line(1, &q.question, "yes"), format!("Q1 ({}): yes", shown.question));
        assert_eq!(shown.detail, "line one ]0;x\nline two");
        assert_eq!(shown.options, vec!["yes", "no"]);
        assert_eq!(shown.name, "name");
        assert_eq!(shown.cwd, "/My Repos/r");
        assert_eq!(shown.closed.unwrap().note, "a b");
    }

    /// The CLI and Cockpit share one file: what `cockpit-ask` writes, this reads,
    /// and what this writes, `cockpit-ask` reads. Runs the real CLI against a
    /// throwaway folder; COCKPIT_ASK_AS stands in for the session it runs in.
    #[test]
    fn the_cli_and_cockpit_read_each_others_writes() {
        let dir = temp_dir("cli");
        let cli = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bin/cockpit-ask");
        let run = |args: &[&str], who: &str| {
            std::process::Command::new("python3")
                .arg("-I")
                .arg(&cli)
                .args(args)
                .env("COCKPIT_DIR", &dir)
                .env("COCKPIT_ASK_AS", who)
                .output()
                .unwrap()
        };
        let out = run(
            &["Post the launch-check 4 comment on APP-6226?", "--option", "yes", "--option", "no",
              "--detail", "Line one.\nLine two."],
            "sess-a:4242:api-server-8f",
        );
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("Q1 "));
        let out = run(&["Second question, from another session?"], "sess-b:4343:other-1");
        assert!(out.status.success());

        let s = read_store_in(&dir).unwrap();
        assert_eq!(s.next, 3);
        let q = &s.questions[0];
        assert_eq!(
            (q.n, q.question.as_str(), q.session_id.as_str(), q.pid, q.state.as_str()),
            (1, "Post the launch-check 4 comment on APP-6226?", "sess-a", 4242, "open")
        );
        // cockpit-ask adds "I don't understand and need more info" last (see below).
        assert_eq!(q.options, vec!["yes", "no", DONT_UNDERSTAND]);
        assert_eq!(q.detail, "Line one.\nLine two.");

        // Only the session that asked may withdraw or close.
        assert!(!run(&["withdraw", "1"], "sess-b:4343:other-1").status.success());
        assert!(run(&["withdraw", "2"], "sess-b:4343:other-1").status.success());
        // The user answers Q1 here; the CLI can't close it once answered.
        let tab_target = Target::Tab { pane_id: "p".into(), chat: false, status: "idle".into(), hold: None };
        answer_in(&dir, 1, "yes", &tab_target, now_ms()).unwrap();
        let out = run(&["close", "1"], "sess-a:4242:api-server-8f");
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("answered"));
        let out = run(&["list"], "sess-a:4242:api-server-8f");
        assert!(String::from_utf8_lossy(&out.stdout).contains("Q1"));

        let s = read_store_in(&dir).unwrap();
        assert_eq!(s.questions[1].state, "withdrawn");
        assert_eq!(s.questions[1].closed.as_ref().unwrap().by, "session");
        // A question too long to type back is refused, and no number is used.
        let long = format!("{}?", "x".repeat(MAX_QUESTION + 1));
        assert!(!run(&[&long], "sess-a:4242:api-server-8f").status.success());
        assert_eq!(read_store_in(&dir).unwrap().next, 3);
    }

    const DONT_UNDERSTAND: &str = "I don't understand and need more info";

    /// Every question offers "I don't understand and need more info" last (since
    /// 2026-12-09): `cockpit-ask` adds it, once, and it takes one of the
    /// MAX_OPTIONS places, so a session gives at most five options of its own.
    #[test]
    fn every_question_offers_i_dont_understand_last() {
        let dir = temp_dir("dont-understand");
        let cli = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bin/cockpit-ask");
        let run = |args: &[&str]| {
            std::process::Command::new("python3")
                .arg("-I")
                .arg(&cli)
                .args(args)
                .env("COCKPIT_DIR", &dir)
                .env("COCKPIT_ASK_AS", "sess-a:4242:api-server-8f")
                .output()
                .unwrap()
        };
        assert!(run(&["A question with no options of its own?"]).status.success());
        let own = "i don't understand and need more info";
        assert!(run(&["A question that offers it itself?", "--option", "yes", "--option", own])
            .status
            .success());
        let mut args = vec!["A question with five options of its own?"];
        for o in ["a", "b", "c", "d", "e"] {
            args.extend(["--option", o]);
        }
        assert!(run(&args[..]).status.success());
        args[0] = "A question with six options of its own?";
        args.extend(["--option", "f"]);
        let out = run(&args[..]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("At most 5 options"));

        let s = read_store_in(&dir).unwrap();
        assert_eq!(s.questions.len(), 3);
        assert_eq!(s.questions[0].options, vec![DONT_UNDERSTAND]);
        assert_eq!(s.questions[1].options, vec!["yes", DONT_UNDERSTAND]);
        assert_eq!(s.questions[2].options, vec!["a", "b", "c", "d", "e", DONT_UNDERSTAND]);
        // The refused question used no number.
        assert_eq!(s.next, 4);
        // The page shows all six.
        assert_eq!(for_page(&s.questions[2]).options.len(), MAX_OPTIONS);
    }

    /// Real data, read-only: whether each answer being looked for has reached its
    /// session, as the first pass after a relaunch reads it, and how long that
    /// takes. `cargo test --release -- --ignored dump_arrivals --nocapture`
    #[test]
    #[ignore]
    fn dump_arrivals() {
        let store = read_store_in(&default_dir().unwrap()).unwrap();
        let wanted = looked_for(&store);
        let start = Instant::now();
        let found = first_look(&mut HashMap::new(), &wanted);
        let took = start.elapsed();
        for q in &wanted {
            let seen = if found.contains(&q.n) { "arrived" } else { "NOT SEEN" };
            println!("Q{} {} {} {}", q.n, q.answer.as_ref().unwrap().delivery, q.name, seen);
        }
        println!("{} looked for, {} arrived, read in {took:?}", wanted.len(), found.len());
    }

    /// Real data, read-only: the questions the page would show right now.
    /// `cargo test --release -- --ignored dump_questions --nocapture`
    #[test]
    #[ignore]
    fn dump_questions() {
        let dir = default_dir().unwrap();
        let store = read_store_in(&dir);
        println!("{store:#?}");
        if let Ok(store) = store {
            let snap = views(&store, &[], &HashMap::new(), now_ms());
            println!("JSON {}", serde_json::to_string(&snap).unwrap_or_default());
        }
    }
}
