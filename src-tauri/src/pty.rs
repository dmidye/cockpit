// Runs real interactive `claude` in a pseudo-terminal per pane, so the full
// Claude Code TUI works (every slash command, permission prompts, etc.).
// Output bytes are base64-framed to the frontend; xterm.js renders them.

use base64::Engine;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, PtySize};
use serde::Serialize;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

struct PtyHandle {
    master: Box<dyn portable_pty::MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    /// Signals the claude. The child itself belongs to its waiter thread.
    killer: Box<dyn ChildKiller + Send + Sync>,
    exited: Arc<Exited>,
    pid: Option<u32>, // the claude child's pid → keys ~/.claude/sessions/<pid>.json
    input: InputState,
}

/// Set once a tab's claude has exited and been reaped.
#[derive(Default)]
struct Exited {
    done: Mutex<bool>,
    cv: Condvar,
}

impl Exited {
    /// Whether the claude exited within `timeout`.
    fn wait(&self, timeout: Duration) -> bool {
        let done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        let (done, _) = self
            .cv
            .wait_timeout_while(done, timeout, |d| !*d)
            .unwrap_or_else(|e| e.into_inner());
        *done
    }
}

/// Wait on a tab's claude in a thread of its own, so the process is reaped the
/// moment it exits, then run `on_exit`. Until 2026-12-02 nothing waited: a claude
/// that exited by itself, or outlasted the kill's grace period, stayed a zombie
/// under Cockpit (55 under the one running that day, the oldest from 11-19), and
/// its pid kept answering `ps -p` as if the session still ran.
fn reap_on_exit(
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    on_exit: impl FnOnce() + Send + 'static,
) -> (Box<dyn ChildKiller + Send + Sync>, Arc<Exited>) {
    let killer = child.clone_killer();
    let exited = Arc::new(Exited::default());
    let flag = exited.clone();
    std::thread::spawn(move || {
        let _ = child.wait();
        *flag.done.lock().unwrap_or_else(|e| e.into_inner()) = true;
        flag.cv.notify_all();
        on_exit();
    });
    (killer, exited)
}

/// How long a claude gets to exit after SIGHUP before it is killed: what
/// portable-pty's own kill allowed, which a restart relies on (see `stop`).
const HUP_GRACE: Duration = Duration::from_millis(200);

/// End a tab's claude: SIGHUP, then SIGKILL if it has not exited after
/// `HUP_GRACE`. Returns once its waiter has reaped it (a second at most after the
/// SIGKILL), so a tab restarted next resumes a session no process holds any more.
fn stop(mut h: PtyHandle) {
    let _ = h.killer.kill(); // SIGHUP
    if h.exited.wait(HUP_GRACE) {
        return;
    }
    if let Some(pid) = h.pid {
        // Not once the waiter has reaped it and set `done`: the pid may then
        // belong to another process. Between the reap and `done` is a moment in
        // which macOS, handing out pids in order, does not reuse it in practice.
        let done = h.exited.done.lock().unwrap_or_else(|e| e.into_inner());
        if !*done {
            // SAFETY: a plain signal to the pid of a child that has not been reaped.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    }
    let _ = h.exited.wait(Duration::from_secs(1));
}

/// Drop the pane's handle if it still holds the claude `pid`: that claude has
/// exited. After a restart the pane holds a new claude, which stays.
fn forget_if_current(app: &AppHandle, pane_id: &str, pid: Option<u32>) {
    let mgr = app.state::<PtyManager>();
    let mut map = mgr.sessions.lock().unwrap();
    if map.get(pane_id).is_some_and(|h| h.pid == pid) {
        map.remove(pane_id);
    }
}

/// What has been typed into a terminal tab. While its prompt may hold something
/// that has not been sent, no answer is typed into it (questions.rs) and the
/// updater does not restart it (updates.rs).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputState {
    /// What the prompt may hold that has not been sent.
    pub unsent: Unsent,
    /// When anything was last typed, in ms since the epoch. 0: never.
    pub last_input_ms: u64,
    /// When Esc was last pressed on its own. 0: never.
    pub last_esc_ms: u64,
    /// When Enter last sent a prompt from this tab, which starts a turn: Enter
    /// at claude's prompt (or when its state was unknown), or an answer typed
    /// by Cockpit. 0: never.
    pub prompt_sent_ms: u64,
}

/// What a terminal tab's prompt may hold that has not been sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unsent {
    /// Nothing: the last Enter or Ctrl-C emptied it, and no key since could have
    /// put anything there.
    #[default]
    Nothing,
    /// Text typed, pasted or inserted since the last Enter or Ctrl-C.
    Typed,
    /// Maybe a prompt that Claude Code put back in the input, or the rewind
    /// menu, after Esc or Ctrl-C (see `InputState::take`).
    Maybe,
}

/// Two Escs this close together may be Claude Code's double Esc, which opens
/// the rewind menu, or clears the prompt. Its docs give 800ms for the second
/// press of Ctrl+D and no figure for Esc; this leaves room.
const DOUBLE_ESC_MS: u64 = 2_000;
/// How far apart Enter and the start of the turn it sends can be in the
/// registry (`statusUpdatedAt`). Milliseconds (on 2026-12-09 a session's
/// registry said busy 11ms after a message reached its queue), unless something
/// runs in between, such as a UserPromptSubmit hook. More only holds answers
/// longer.
const TURN_START_MS: u64 = 30_000;
/// For this long after Enter, Esc or Ctrl-C counts as stopping the turn that
/// Enter sent, whatever the registry says: it may not show that turn yet.
const REGISTRY_LAG_MS: u64 = 2_000;

impl InputState {
    /// Take one chunk of input typed into the tab at `now`. `claude` says what
    /// the tab's claude was doing; it is read only for Enter, Ctrl-C and Esc.
    ///
    /// Esc and Ctrl-C leave no text or menu in the prompt, except in two cases.
    /// Stopping a turn before Claude has answered puts the prompt that started
    /// it back in the input (Claude Code's changelog), and Cockpit cannot see
    /// whether Claude had answered: so a stop counts when that prompt was sent
    /// from this tab. And two Escs in a row open the rewind menu. Until
    /// 2026-12-09 every Esc counted as typing, and a tab whose last key was an
    /// Esc held its answers until the next Enter: api-server-71 held 14 for
    /// about 17 hours after an Esc that stopped a turn which a message from
    /// another session had started.
    pub(crate) fn take(&mut self, data: &str, claude: impl FnOnce() -> Claude, now: u64) {
        match classify_input(data) {
            Input::Report => return,
            Input::Edit => self.unsent = Unsent::Typed,
            Input::Submit => {
                // At its prompt, Enter sends a prompt and starts a turn. While
                // claude works it queues one, and in a dialog it answers that.
                if matches!(claude(), Claude::AtRest | Claude::Unknown) {
                    self.prompt_sent_ms = now;
                }
                self.unsent = Unsent::Nothing;
            }
            Input::Clear => {
                self.unsent = if self.stops_own_turn(claude(), now) {
                    Unsent::Maybe
                } else {
                    Unsent::Nothing
                };
            }
            Input::Esc => {
                let claude = claude();
                let twice = self.last_esc_ms > 0 && now.saturating_sub(self.last_esc_ms) < DOUBLE_ESC_MS;
                // Text typed stays typed. Unknown: Esc may have done anything,
                // such as take back a prompt sent while startup hooks ran.
                if self.unsent == Unsent::Nothing
                    && (twice || claude == Claude::Unknown || self.stops_own_turn(claude, now))
                {
                    self.unsent = Unsent::Maybe;
                }
                self.last_esc_ms = now;
            }
        }
        self.last_input_ms = now;
    }

    /// Whether Esc or Ctrl-C now stops a turn that a prompt sent from this tab
    /// started. A turn started otherwise (a message from another session, a
    /// background task) has no prompt of this tab's to put back, and the
    /// messages queued in the tab are sent at once, not put back.
    fn stops_own_turn(&self, claude: Claude, now: u64) -> bool {
        if self.prompt_sent_ms == 0 {
            return false;
        }
        match claude {
            Claude::Busy { since_ms } => since_ms.abs_diff(self.prompt_sent_ms) <= TURN_START_MS,
            _ => now.saturating_sub(self.prompt_sent_ms) < REGISTRY_LAG_MS,
        }
    }
}

/// What a tab's claude was doing when a key reached it, from its registry file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Claude {
    /// At its prompt: "idle", or "shell" (a background command runs).
    AtRest,
    /// A question or permission dialog is open: "waiting", or `waitingFor` set.
    Dialog,
    /// "busy" (a turn, a background agent or a workflow) since `since_ms`, the
    /// registry's `statusUpdatedAt`, which moves only when the status changes.
    Busy { since_ms: u64 },
    /// No registry file yet, or a status this doesn't know.
    Unknown,
}

/// What the claude `pid` is doing, from its registry file.
fn claude_state(pid: Option<u32>) -> Claude {
    let Some(r) = pid.and_then(crate::updates::registry) else {
        return Claude::Unknown;
    };
    if r.status == "waiting" || !r.waiting_for.is_empty() {
        return Claude::Dialog;
    }
    match r.status.as_str() {
        "idle" | "shell" => Claude::AtRest,
        "busy" => Claude::Busy { since_ms: r.status_updated_ms },
        _ => Claude::Unknown,
    }
}

#[derive(Debug, PartialEq)]
enum Input {
    /// Enter, or a whole command line ending in Enter (the skill launcher's).
    Submit,
    /// Ctrl-C, which empties the prompt, or stops claude's turn.
    Clear,
    /// Esc on its own: it stops claude's turn or closes a dialog, and twice in
    /// a row it opens the rewind menu.
    Esc,
    /// Typing, a paste, an inserted path, a key that moves or recalls text.
    Edit,
    /// Something the terminal sent by itself: mouse and focus events, replies to
    /// the TUI's queries. Not typing.
    Report,
}

/// Sort a chunk of terminal input. When unsure it says Edit, which only delays
/// an update: a tab with a draft waits for its next Enter.
fn classify_input(data: &str) -> Input {
    if data.is_empty() || is_terminal_report(data.as_bytes()) {
        return Input::Report;
    }
    if data == "\x03" {
        return Input::Clear;
    }
    if data == "\x1b" {
        return Input::Esc;
    }
    // Not a bracketed paste or Option+Enter: both contain ESC and put a newline
    // into the prompt without sending it.
    if data.ends_with('\r') && !data.contains('\x1b') {
        return Input::Submit;
    }
    Input::Edit
}

/// Whether `b` consists only of reports the terminal generates itself.
fn is_terminal_report(b: &[u8]) -> bool {
    let mut i = 0;
    while i < b.len() {
        match report_len(&b[i..]) {
            Some(n) => i += n,
            None => return false,
        }
    }
    !b.is_empty()
}

/// Length of the terminal-generated report at the start of `b`, if it starts
/// with one: SGR or X10 mouse, focus in/out, cursor position, device attributes,
/// a mode or color-scheme report, keyboard-protocol flags, or an OSC/DCS reply.
fn report_len(b: &[u8]) -> Option<usize> {
    if b.len() < 3 || b[0] != 0x1b {
        return None;
    }
    match b[1] {
        b'[' => {
            if b[2] == b'M' {
                return (b.len() >= 6).then_some(6);
            }
            if b[2] == b'I' || b[2] == b'O' {
                return Some(3);
            }
            let mut j = 2;
            while j < b.len() && (b[j].is_ascii_digit() || matches!(b[j], b';' | b'<' | b'?' | b'>' | b'$')) {
                j += 1;
            }
            let fin = *b.get(j)?;
            let params = &b[2..j];
            let report = match fin {
                b'M' | b'm' => params.first() == Some(&b'<'),
                b'R' => !params.is_empty() && params.iter().all(|c| c.is_ascii_digit() || *c == b';'),
                b'c' => matches!(params.first(), Some(b'?') | Some(b'>')),
                b'y' => params.ends_with(b"$"),
                b'n' | b'u' => params.first() == Some(&b'?'),
                _ => false,
            };
            report.then_some(j + 1)
        }
        b']' | b'P' => (2..b.len()).find_map(|j| {
            if b[j] == 0x07 {
                Some(j + 1)
            } else if b[j] == 0x1b && b.get(j + 1) == Some(&b'\\') {
                Some(j + 2)
            } else {
                None
            }
        }),
        _ => None,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A running terminal tab, as the updater sees it.
pub struct TerminalTab {
    pub pane_id: String,
    pub pid: Option<u32>,
    pub input: InputState,
}

pub fn terminal_tabs(app: &AppHandle) -> Vec<TerminalTab> {
    let mgr = app.state::<PtyManager>();
    let map = mgr.sessions.lock().unwrap();
    map.iter()
        .map(|(pane, h)| TerminalTab {
            pane_id: pane.clone(),
            pid: h.pid,
            input: h.input,
        })
        .collect()
}

#[derive(Default)]
pub struct PtyManager {
    sessions: Mutex<HashMap<String, PtyHandle>>,
}

#[derive(Clone, Serialize)]
struct PtyOut {
    #[serde(rename = "paneId")]
    pane_id: String,
    data: String,
}

#[tauri::command]
pub fn pty_spawn(
    app: AppHandle,
    pane_id: String,
    cwd: String,
    session_id: Option<String>,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    // Replace any existing terminal for this pane.
    let old = app.state::<PtyManager>().sessions.lock().unwrap().remove(&pane_id);
    if let Some(old) = old {
        stop(old);
    }

    // A tab that knows its session id resumes it on every mount, so this is what a
    // restart, a relaunch and a restored tab all pass through. Asked after the kill
    // above, so this pane's own old process doesn't count.
    if let Some(refusal) = session_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(crate::sessions::resume_refusal)
    {
        return Err(refusal);
    }

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: rows.max(1),
            cols: cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;

    let claude = crate::engine::resolve_claude();
    let mut cmd = CommandBuilder::new(&claude);
    if !cwd.trim().is_empty() {
        cmd.cwd(&cwd);
    }
    // Fresh terminals run with NO id so claude generates, persists, and registers
    // its own session. Interactive `--session-id` sessions do NOT persist their
    // transcript in Claude Code 2.1.201 (verified) — they'd be un-resumable and
    // un-nameable. The app instead discovers the generated id from
    // ~/.claude/sessions/<pid>.json (see `pty_session_id`). A session we already
    // know the id for (restart / resume from the sidebar) is resumed via `--resume`.
    if let Some(sid) = session_id.as_deref().filter(|s| !s.is_empty()) {
        cmd.arg("--resume");
        cmd.arg(sid);
    }
    cmd.arg("--dangerously-skip-permissions");
    cmd.arg("--effort");
    cmd.arg(crate::settings::get_effort_level());
    cmd.env("PATH", crate::engine::augmented_path());
    cmd.env("TERM", "xterm-256color");

    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    let pid = child.process_id();
    drop(pair.slave);
    // Reaped as soon as it exits. Then the tab's handle goes (`forget_if_current`),
    // so `pty_kill` and the questions list (questions.rs) see no claude in the tab.
    let (killer, exited) = {
        let app = app.clone();
        let pane_id = pane_id.clone();
        reap_on_exit(child, move || forget_if_current(&app, &pane_id, pid))
    };

    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;

    // Reader thread: stream PTY output to the frontend.
    {
        let app = app.clone();
        let pane_id = pane_id.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let data = base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
                        let _ = app.emit(
                            "pty-output",
                            PtyOut {
                                pane_id: pane_id.clone(),
                                data,
                            },
                        );
                    }
                }
            }
            let _ = app.emit(
                "pty-exit",
                PtyOut {
                    pane_id: pane_id.clone(),
                    data: String::new(),
                },
            );
            // Only this reader's own claude: a restarted pane holds a new one,
            // which the old reader used to remove too if it got here late.
            forget_if_current(&app, &pane_id, pid);
        });
    }

    app.state::<PtyManager>().sessions.lock().unwrap().insert(
        pane_id,
        PtyHandle {
            master: pair.master,
            writer,
            killer,
            exited,
            pid,
            input: InputState::default(),
        },
    );

    Ok(())
}

/// Which tab each running terminal belongs to: (the claude child's pid, pane id).
pub fn pane_pids(app: &AppHandle) -> Vec<(u64, String)> {
    let mgr = app.state::<PtyManager>();
    let map = mgr.sessions.lock().unwrap();
    map.iter()
        .filter_map(|(pane, h)| Some((u64::from(h.pid?), pane.clone())))
        .collect()
}

/// The session id claude generated for this pane's terminal, read from its live
/// registry file `~/.claude/sessions/<pid>.json` (keyed by the PTY child's pid).
/// Returns None until claude has written that file. The frontend polls this after
/// spawning a fresh terminal, then uses the id to name the tab (via the
/// transcript's title) and to resume the session later.
#[tauri::command]
pub fn pty_session_id(app: AppHandle, pane_id: String) -> Option<String> {
    let pid = {
        let mgr = app.state::<PtyManager>();
        let map = mgr.sessions.lock().unwrap();
        map.get(&pane_id).and_then(|h| h.pid)
    }?;
    let path = dirs::home_dir()?
        .join(".claude")
        .join("sessions")
        .join(format!("{pid}.json"));
    let content = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&content).ok()?;
    v.get("sessionId")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
}

#[tauri::command]
pub fn pty_write(app: AppHandle, pane_id: String, data: String) -> Result<(), String> {
    let mgr = app.state::<PtyManager>();
    let mut map = mgr.sessions.lock().unwrap();
    if let Some(h) = map.get_mut(&pane_id) {
        // Every keystroke, paste, inserted path and injected skill passes here.
        // Read before the key is written: what claude was doing when it came.
        let pid = h.pid;
        h.input.take(&data, || claude_state(pid), now_ms());
        h.writer.write_all(data.as_bytes()).map_err(|e| e.to_string())?;
        h.writer.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn pty_resize(app: AppHandle, pane_id: String, rows: u16, cols: u16) -> Result<(), String> {
    let mgr = app.state::<PtyManager>();
    let map = mgr.sessions.lock().unwrap();
    if let Some(h) = map.get(&pane_id) {
        h.master
            .resize(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn pty_kill(app: AppHandle, pane_id: String) {
    // Out of the map first: the other tabs' readers need the lock while it stops.
    let h = app.state::<PtyManager>().sessions.lock().unwrap().remove(&pane_id);
    if let Some(h) = h {
        stop(h);
    }
}

/// Why an answer could not be typed into a tab (questions.rs).
#[derive(Debug, PartialEq)]
pub enum TypeError {
    /// Nothing reached the tab.
    NotTyped(String),
    /// The text is in the tab's prompt, but Enter was not pressed.
    NoEnter(String),
}

/// How long after the text Enter is pressed. Read together with the text, Enter
/// could be taken as part of a paste, which puts a line break in the prompt
/// instead of sending it.
const ENTER_AFTER: Duration = Duration::from_millis(250);

/// Type `line` into a terminal tab's prompt, then press Enter. Refused while the
/// prompt may hold something that has not been sent (`InputState::unsent`).
/// Enter is not pressed if anything is typed into the tab in between, or its
/// claude is restarted.
pub fn type_line(app: &AppHandle, pane_id: &str, line: &str) -> Result<(), TypeError> {
    let (pid, stamp) = {
        let mgr = app.state::<PtyManager>();
        let mut map = mgr.sessions.lock().unwrap();
        let h = map
            .get_mut(pane_id)
            .ok_or_else(|| TypeError::NotTyped("the tab has no running claude".into()))?;
        let stamp = put_text(&mut h.input, h.writer.as_mut(), line, now_ms())?;
        (h.pid, stamp)
    };
    std::thread::sleep(ENTER_AFTER);
    let mgr = app.state::<PtyManager>();
    let mut map = mgr.sessions.lock().unwrap();
    let h = map
        .get_mut(pane_id)
        .filter(|h| h.pid == pid)
        .ok_or_else(|| TypeError::NoEnter("the tab's claude exited or restarted before Enter".into()))?;
    press_enter(&mut h.input, h.writer.as_mut(), stamp, now_ms())
}

/// Write `text` unless the prompt may hold something that has not been sent.
/// Returns the input stamp it set.
fn put_text(input: &mut InputState, w: &mut dyn Write, text: &str, now: u64) -> Result<u64, TypeError> {
    if input.unsent != Unsent::Nothing {
        return Err(TypeError::NotTyped("the tab's prompt may hold something not sent".into()));
    }
    w.write_all(text.as_bytes())
        .and_then(|_| w.flush())
        .map_err(|e| TypeError::NotTyped(e.to_string()))?;
    // As typing does: the updater leaves the tab alone until Enter.
    input.unsent = Unsent::Typed;
    input.last_input_ms = now;
    Ok(now)
}

/// Press Enter, unless something else was typed since `put_text` (its stamp moved).
fn press_enter(input: &mut InputState, w: &mut dyn Write, stamp: u64, now: u64) -> Result<(), TypeError> {
    if input.last_input_ms != stamp {
        return Err(TypeError::NoEnter("something was typed into the tab before Enter".into()));
    }
    w.write_all(b"\r")
        .and_then(|_| w.flush())
        .map_err(|e| TypeError::NoEnter(e.to_string()))?;
    input.unsent = Unsent::Nothing;
    input.last_input_ms = now;
    // The answer is a prompt sent from this tab, as one typed there is.
    input.prompt_sent_ms = now;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_is_a_draft_until_enter_or_ctrl_c() {
        assert_eq!(classify_input("\r"), Input::Submit);
        assert_eq!(classify_input("/ship bug the thing\r"), Input::Submit);
        assert_eq!(classify_input("\x03"), Input::Clear);
        assert_eq!(classify_input("a"), Input::Edit);
        assert_eq!(classify_input("\x7f"), Input::Edit); // backspace
        assert_eq!(classify_input("/tmp/shot.png "), Input::Edit); // an inserted path
        assert_eq!(classify_input("\x1b[A"), Input::Edit); // up: recalls a prompt
        assert_eq!(classify_input("\x1b\r"), Input::Edit); // Option+Enter: a newline
        assert_eq!(classify_input("\x1b[200~line one\rline two\x1b[201~"), Input::Edit);
        assert_eq!(classify_input("\x1b\x1b"), Input::Edit); // Option+Esc
        // Esc on its own: see the esc_ tests.
        assert_eq!(classify_input("\x1b"), Input::Esc);

        assert_eq!(after(&[("a", REST, 10)]).unsent, Unsent::Typed);
        assert_eq!(after(&[("a", REST, 10), ("\r", REST, 20)]).unsent, Unsent::Nothing);
        assert_eq!(after(&[("a", REST, 10), ("\x03", REST, 20)]).unsent, Unsent::Nothing);
        let reported = after(&[("a", REST, 10), ("\x1b[I", REST, 20)]);
        assert_eq!((reported.unsent, reported.last_input_ms), (Unsent::Typed, 10));
    }

    /// The input state after `keys`: each a chunk, what claude was doing when it
    /// came, and when, in ms.
    fn after(keys: &[(&str, Claude, u64)]) -> InputState {
        let mut input = InputState::default();
        for &(data, claude, at) in keys {
            input.take(data, || claude, at);
        }
        input
    }

    const REST: Claude = Claude::AtRest;

    fn busy(since_ms: u64) -> Claude {
        Claude::Busy { since_ms }
    }

    #[test]
    fn esc_on_its_own_puts_nothing_in_the_prompt() {
        // At the prompt, and in a dialog, which it closes.
        assert_eq!(after(&[("\x1b", REST, 10_000)]).unsent, Unsent::Nothing);
        assert_eq!(after(&[("\x1b", Claude::Dialog, 10_000)]).unsent, Unsent::Nothing);
        // Stopping a turn that a message from another session started, and one
        // that started long after this tab's last prompt.
        assert_eq!(after(&[("\x1b", busy(5_000), 10_000)]).unsent, Unsent::Nothing);
        let long_after = [("go\r", REST, 1_000), ("\x1b", busy(100_000), 110_000)];
        assert_eq!(after(&long_after).unsent, Unsent::Nothing);
        // A prompt queued while claude works is sent when Esc stops the turn.
        let queued = [("next\r", busy(5_000), 10_000), ("\x1b", busy(5_000), 12_000)];
        assert_eq!(after(&queued).unsent, Unsent::Nothing);
        // Two Escs far enough apart are two single ones.
        let apart = [("\x1b", REST, 10_000), ("\x1b", REST, 10_000 + DOUBLE_ESC_MS)];
        assert_eq!(after(&apart).unsent, Unsent::Nothing);
        // Text typed before it is still there.
        assert_eq!(after(&[("a", REST, 10_000), ("\x1b", REST, 20_000)]).unsent, Unsent::Typed);
        // It is still a key: the tab must settle after it, and the updater waits.
        assert_eq!(after(&[("\x1b", REST, 10_000)]).last_input_ms, 10_000);
    }

    #[test]
    fn esc_twice_may_open_the_rewind_menu() {
        let twice = after(&[("\x1b", REST, 10_000), ("\x1b", REST, 10_300)]);
        assert_eq!(twice.unsent, Unsent::Maybe);
        // Whether a third Esc closed the menu is not known; Enter or Ctrl-C ends it.
        let mut input = twice;
        input.take("\x1b", || REST, 20_000);
        assert_eq!(input.unsent, Unsent::Maybe);
        input.take("\r", || REST, 30_000);
        assert_eq!(input.unsent, Unsent::Nothing);
        let mut input = twice;
        input.take("\x03", || REST, 30_000);
        assert_eq!(input.unsent, Unsent::Nothing);
        // An Esc when claude's state is unknown, as while it starts, may have done
        // anything.
        assert_eq!(after(&[("\x1b", Claude::Unknown, 10_000)]).unsent, Unsent::Maybe);
    }

    #[test]
    fn esc_or_ctrl_c_that_stops_a_prompt_sent_here_may_put_it_back() {
        let sent = ("fix the build\r", REST, 10_000);
        // The registry shows the turn that the prompt started.
        assert_eq!(after(&[sent, ("\x1b", busy(10_050), 15_000)]).unsent, Unsent::Maybe);
        assert_eq!(after(&[sent, ("\x03", busy(10_050), 15_000)]).unsent, Unsent::Maybe);
        // It does not show it yet.
        assert_eq!(after(&[sent, ("\x1b", REST, 10_500)]).unsent, Unsent::Maybe);
        // An answer Cockpit typed is a prompt sent from the tab too.
        let mut input = InputState::default();
        let mut out = Vec::new();
        let stamp = put_text(&mut input, &mut out, "Q1 (Go?): yes", 10_000).unwrap();
        press_enter(&mut input, &mut out, stamp, 10_250).unwrap();
        input.take("\x1b", || busy(10_300), 14_000);
        assert_eq!(input.unsent, Unsent::Maybe);
        // Enter, or Ctrl-C at the prompt, ends it. Another Esc does not.
        let stopped = after(&[sent, ("\x1b", busy(10_050), 15_000)]);
        let mut input = stopped;
        input.take("\x1b", || REST, 20_000);
        assert_eq!(input.unsent, Unsent::Maybe);
        input.take("\x03", || REST, 25_000);
        assert_eq!(input.unsent, Unsent::Nothing);
        let mut input = stopped;
        input.take("\r", || REST, 25_000);
        assert_eq!(input.unsent, Unsent::Nothing);
    }

    #[test]
    fn an_esc_that_stopped_another_sessions_turn_lets_answers_in() {
        // api-server-71 on 2026-12-08. A message from another session started
        // its turn at 8:53:26 pm (second 0 here). The user's two Enters were queued
        // while it worked, and the user's Esc at 9:19:43 pm stopped it. Every answer
        // waited for an Enter from then on, 14 of them by the next afternoon.
        let at = |s: u64| 1_000_000 + s * 1_000;
        let turn = busy(at(0));
        let input = after(&[
            ("!", turn, at(1_360)),
            ("aws sso login --profile prod", turn, at(1_370)),
            ("\r", turn, at(1_372)), // 9:16:18 pm: queued
            ("\x1b[A", turn, at(1_571)), // 9:19:37 pm: Up takes it back to edit
            ("\r", turn, at(1_573)), // 9:19:39 pm: queued again
            ("\x1b", turn, at(1_577)), // 9:19:43 pm: Esc stops the turn
        ]);
        assert_eq!(input.unsent, Unsent::Nothing);
        assert_eq!(input.last_input_ms, at(1_577));

        // Once its turns have ended, the answer is typed, then Enter.
        let mut input = input;
        let mut out = Vec::new();
        let stamp = put_text(&mut input, &mut out, "Q196 (Which key?): the staging one", at(4_000)).unwrap();
        press_enter(&mut input, &mut out, stamp, at(4_000) + 250).unwrap();
        assert_eq!(out, b"Q196 (Which key?): the staging one\r");
        assert_eq!(input.unsent, Unsent::Nothing);
    }

    #[test]
    fn what_the_terminal_sends_by_itself_is_not_typing() {
        assert_eq!(classify_input("\x1b[<64;40;12M"), Input::Report); // wheel
        assert_eq!(classify_input("\x1b[<0;10;5M\x1b[<0;10;5m"), Input::Report); // click
        assert_eq!(classify_input("\x1b[I"), Input::Report); // focus in
        assert_eq!(classify_input("\x1b[O"), Input::Report); // focus out
        assert_eq!(classify_input("\x1b[12;40R"), Input::Report); // cursor position
        assert_eq!(classify_input("\x1b[?62;22c"), Input::Report); // device attributes
        assert_eq!(classify_input("\x1b[?2026;2$y"), Input::Report); // mode report
        assert_eq!(classify_input("\x1b[?997;1n"), Input::Report); // color scheme
        assert_eq!(classify_input("\x1b[?0u"), Input::Report); // keyboard flags
        assert_eq!(classify_input("\x1b]11;rgb:0d0d/1111/1717\x1b\\"), Input::Report);
        assert_eq!(classify_input("\x1b]10;rgb:e6e6/eded/f3f3\x07"), Input::Report);
        // A report followed by a keystroke is typing.
        assert_eq!(classify_input("\x1b[I" ), Input::Report);
        assert_eq!(classify_input("\x1b[Ix"), Input::Edit);
    }

    #[test]
    fn an_answer_is_never_typed_over_a_draft() {
        let mut out = Vec::new();
        for unsent in [Unsent::Typed, Unsent::Maybe] {
            let mut input = InputState { unsent, last_input_ms: 5, ..Default::default() };
            assert!(matches!(put_text(&mut input, &mut out, "Q1 (Go?): yes", 10), Err(TypeError::NotTyped(_))));
            assert!(out.is_empty());
            assert_eq!(input.last_input_ms, 5);
        }

        // An empty prompt: the text, then Enter on its own.
        let mut input = InputState::default();
        let stamp = put_text(&mut input, &mut out, "Q1 (Go?): yes", 10).unwrap();
        assert_eq!(out, b"Q1 (Go?): yes");
        assert_eq!(input.unsent, Unsent::Typed, "a half-typed answer holds off updates like typing does");
        press_enter(&mut input, &mut out, stamp, 260).unwrap();
        assert_eq!(out, b"Q1 (Go?): yes\r");
        assert_eq!(input, InputState { last_input_ms: 260, prompt_sent_ms: 260, ..Default::default() });

        // Typed into in between: no Enter, and the prompt counts as a draft.
        let mut out = Vec::new();
        let mut input = InputState::default();
        let stamp = put_text(&mut input, &mut out, "Q2 (Go?): no", 10).unwrap();
        input.take("x", || REST, 120);
        assert!(matches!(press_enter(&mut input, &mut out, stamp, 260), Err(TypeError::NoEnter(_))));
        assert_eq!(out, b"Q2 (Go?): no");
        assert_eq!(input.unsent, Unsent::Typed);
    }

    /// A shell `script` running in a real pty, as pty_spawn runs claude.
    fn in_pty(script: &str) -> (Box<dyn portable_pty::MasterPty + Send>, Box<dyn portable_pty::Child + Send + Sync>) {
        let pair = native_pty_system()
            .openpty(PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 })
            .unwrap();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(script);
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        (pair.master, child)
    }

    /// A tab running `script`, once the script has printed "ready".
    fn tab_handle(script: &str) -> (PtyHandle, u32) {
        let (master, child) = in_pty(script);
        let pid = child.process_id();
        let mut reader = master.try_clone_reader().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut buf = [0u8; 256];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..n]);
                if String::from_utf8_lossy(&seen).contains("ready") {
                    let _ = tx.send(());
                    break;
                }
            }
        });
        rx.recv_timeout(Duration::from_secs(5)).expect("the script started");
        let writer = master.take_writer().unwrap();
        let (killer, exited) = reap_on_exit(child, || {});
        let h = PtyHandle { master, writer, killer, exited, pid, input: InputState::default() };
        (h, pid.unwrap())
    }

    /// Whether `pid` is a process at all. A zombie is.
    fn exists(pid: u32) -> bool {
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    #[test]
    fn a_claude_that_exits_by_itself_is_reaped_and_leaves_its_tab() {
        let (_master, child) = in_pty("exit 0");
        let pid = child.process_id().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (_killer, exited) = reap_on_exit(child, move || tx.send(()).unwrap());
        assert!(exited.wait(Duration::from_secs(5)));
        rx.recv_timeout(Duration::from_secs(1)).expect("on_exit ran");
        assert!(!exists(pid), "pid {pid} is still a process: a zombie");
    }

    #[test]
    fn closing_a_tab_ends_and_reaps_its_claude() {
        let (h, pid) = tab_handle("echo ready; exec /bin/sleep 30");
        let exited = h.exited.clone();
        let started = std::time::Instant::now();
        stop(h);
        assert!(started.elapsed() < HUP_GRACE, "SIGHUP ends it");
        assert!(*exited.done.lock().unwrap());
        assert!(!exists(pid), "pid {pid} is still a process");
    }

    #[test]
    fn a_claude_that_ignores_sighup_is_killed_and_reaped() {
        // The trap is set before "ready" prints, so the SIGHUP finds it.
        let (h, pid) = tab_handle("trap '' HUP; echo ready; exec /bin/sleep 30");
        let exited = h.exited.clone();
        let started = std::time::Instant::now();
        stop(h);
        assert!(started.elapsed() >= HUP_GRACE);
        assert!(*exited.done.lock().unwrap());
        assert!(!exists(pid), "pid {pid} is still a process");
    }
}
