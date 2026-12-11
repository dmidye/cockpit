// Keeps every claude Cockpit runs on the installed Claude Code, and stops an
// upgrade from breaking the ones already running.
//
// Why (2026-11-04): `brew upgrade claude-code@latest` deletes the version it
// replaces. A claude still running that file then has no path on disk, and the
// macOS privacy check (TCC) cannot attribute a ~/Desktop read to a process whose
// executable path does not resolve: tccd logs `proc_pidpath_audittoken() failed
// ... No such file or directory`, and the read is denied. From then on macOS
// denies every ~/Desktop read by anything the same app runs, new tabs included,
// until that app is relaunched. It took down every Cockpit tab on 2026-11-03 and
// 2026-11-04. A claude in Terminal is exposed the same way.
//
// What this module does about it:
// - Protect. Every Homebrew claude version gets a hard link at
//   ~/.claude/cockpit/keep/<cask>/<version>/claude. After brew deletes its copy,
//   the kernel resolves a running process's executable to the surviving link,
//   so the privacy check keeps working, for Cockpit's tabs and for a claude in
//   any other app. A link is removed once brew has dropped the file and no
//   process runs it.
// - Refresh. A terminal tab on an older version than the installed one is
//   restarted with `--resume` once that cannot cost anything (`restart_blocker`).
//   A chat tab respawns on its next message (engine.rs). New tabs launch
//   /usr/local/bin/claude, which brew points at the installed version.
// - Upgrade. `brew upgrade --cask <cask>` two minutes after launch, then every
//   two hours.
// - Notice. If macOS blocks ~/Desktop for Cockpit anyway, the frontend is told
//   and offers a relaunch, the only fix.
//
// Each step is logged to ~/.claude/cockpit/updates.log.

use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Seek as _, Write as _};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

use crate::pty::{InputState, Unsent};

const TICK: Duration = Duration::from_secs(30);
/// A tab is only restarted after claude has sat idle, and nothing has been typed
/// into it, for this long.
const QUIET_MS: u64 = 10 * 60_000;
/// The tab on screen is only restarted after Cockpit has been in the background
/// this long.
const AWAY_MS: u64 = 30 * 60_000;
/// How long to give the frontend to restart a tab before asking again.
const RESTART_RETRY_MS: u64 = 2 * 60_000;
const FIRST_UPGRADE_AFTER_MS: u64 = 2 * 60_000;
const UPGRADE_EVERY_MS: u64 = 2 * 60 * 60_000;
const UPGRADE_RETRY_MS: u64 = 15 * 60_000;
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const COLLECT_EVERY_MS: u64 = 10 * 60_000;
const PROBE_EVERY_MS: u64 = 60_000;
/// Tools that leave work scheduled inside the claude process: a /loop wakeup, a
/// cron job, a monitor. A restart would drop it without a word.
const TIMER_TOOLS: [&str; 3] = ["ScheduleWakeup", "CronCreate", "Monitor"];
/// How much of the end of a transcript is searched for those tools.
const TRANSCRIPT_TAIL: u64 = 2 * 1024 * 1024;
const LOG_MAX: u64 = 512 * 1024;

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn cockpit_dir() -> Option<PathBuf> {
    let dir = dirs::home_dir()?.join(".claude").join("cockpit");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Append one timestamped line to ~/.claude/cockpit/updates.log. Past LOG_MAX the
/// file is cut to its newest half.
fn log(line: &str) {
    let Some(dir) = cockpit_dir() else { return };
    let path = dir.join("updates.log");
    if std::fs::metadata(&path).map(|m| m.len() > LOG_MAX).unwrap_or(false) {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let cut = text.len() / 2;
            let start = text[cut..].find('\n').map(|i| cut + i + 1).unwrap_or(cut);
            let _ = std::fs::write(&path, &text[start..]);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(f, "{ts} {line}");
    }
}

// --- What is installed -------------------------------------------------------

/// Where a Homebrew claude lives: `<prefix>/Caskroom/<cask>/<version>/claude`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Brew {
    prefix: PathBuf,
    cask: String,
    version: String,
}

/// The claude a new tab would run.
#[derive(Clone, Debug)]
pub(crate) struct Installed {
    version: Option<String>,
    brew: Option<Brew>,
}

/// Split a Homebrew claude path into its parts. A version brew is replacing at
/// this moment sits in `<version>.upgrading`; its version is the part before
/// that suffix.
fn caskroom_parts(real: &Path) -> Option<Brew> {
    if real.file_name()? != "claude" {
        return None;
    }
    let version_dir = real.parent()?;
    let cask_dir = version_dir.parent()?;
    let caskroom = cask_dir.parent()?;
    if caskroom.file_name()? != "Caskroom" {
        return None;
    }
    let version = version_dir.file_name()?.to_str()?;
    let version = version.strip_suffix(".upgrading").unwrap_or(version);
    if version.is_empty() {
        return None;
    }
    Some(Brew {
        prefix: caskroom.parent()?.to_path_buf(),
        cask: cask_dir.file_name()?.to_str()?.to_string(),
        version: version.to_string(),
    })
}

/// The leading `1.2.3` of a version string, so "2.1.318", "2.1.318 (Claude
/// Code)" and a cask's "2.1.318,abc" compare equal.
fn version_core(v: &str) -> &str {
    let v = v.trim();
    let end = v
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(v.len());
    &v[..end]
}

/// What `claude --version` says, for a claude outside a Caskroom. Run once per
/// file: the cache is keyed by path, size and mtime.
fn version_of(real: &Path) -> Option<String> {
    type Key = (PathBuf, u64, i64);
    static CACHE: Mutex<Option<HashMap<Key, Option<String>>>> = Mutex::new(None);
    let m = std::fs::metadata(real).ok()?;
    let key = (real.to_path_buf(), m.len(), m.mtime());
    if let Some(hit) = CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .get(&key)
    {
        return hit.clone();
    }
    let mut child = Command::new(real)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let version = match wait_with_timeout(&mut child, Duration::from_secs(20)) {
        Some(status) if status.success() => {
            let mut out = String::new();
            let _ = child.stdout.take()?.read_to_string(&mut out);
            Some(version_core(&out).to_string()).filter(|v| !v.is_empty())
        }
        _ => None,
    };
    CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(key, version.clone());
    version
}

/// The claude a tab launched now would run. None while that can't be told, for
/// example while brew is swapping versions and the link points nowhere.
pub(crate) fn installed() -> Option<Installed> {
    let real = std::fs::canonicalize(crate::engine::resolve_claude()).ok()?;
    let brew = caskroom_parts(&real);
    let version = match &brew {
        Some(b) => Some(version_core(&b.version).to_string()),
        None => version_of(&real),
    };
    Some(Installed { version, brew })
}

/// The installed Claude Code version, e.g. "2.1.318".
pub(crate) fn installed_version() -> Option<String> {
    installed()?.version
}

/// Kill `child` if it runs longer than `timeout`. None: it was killed.
fn wait_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(200))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

// --- Protect: a link per version ---------------------------------------------

fn keep_root() -> Option<PathBuf> {
    Some(cockpit_dir()?.join("keep"))
}

/// Link every claude Homebrew holds for this cask, `.upgrading` copies included,
/// so a process running one keeps a resolvable path after brew deletes it. A
/// failure is logged once, not on every tick.
fn protect(b: &Brew) {
    static LOGGED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let Some(root) = keep_root() else { return };
    let cask_dir = b.prefix.join("Caskroom").join(&b.cask);
    let Ok(entries) = std::fs::read_dir(&cask_dir) else {
        return;
    };
    for e in entries.flatten() {
        let bin = e.path().join("claude");
        if !bin.is_file() {
            continue;
        }
        let Some(parts) = caskroom_parts(&bin) else { continue };
        match keep_link(&root, &bin, &parts) {
            Ok(Some(link)) => log(&format!(
                "protected {} {} with a link at {}",
                parts.cask,
                parts.version,
                link.display()
            )),
            Ok(None) => {}
            Err(err) => {
                let line = format!("could not protect {}: {err}", bin.display());
                if LOGGED
                    .lock()
                    .unwrap()
                    .get_or_insert_with(HashSet::new)
                    .insert(line.clone())
                {
                    log(&line);
                }
            }
        }
    }
}

/// Make sure `bin` has a hard link under `root`. Ok(Some(link)) when one was
/// just made, Ok(None) when it already had one. A second build under one
/// version number (a reinstall) gets its inode in the name, because an existing
/// link is never replaced: something may be running it.
fn keep_link(root: &Path, bin: &Path, b: &Brew) -> Result<Option<PathBuf>, String> {
    let m = std::fs::metadata(bin).map_err(|e| e.to_string())?;
    let id = (m.dev(), m.ino());
    for name in [b.version.clone(), format!("{}-{}", b.version, m.ino())] {
        let dir = root.join(&b.cask).join(&name);
        let link = dir.join("claude");
        if let Ok(l) = std::fs::metadata(&link) {
            if (l.dev(), l.ino()) == id {
                return Ok(None);
            }
            continue;
        }
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        return std::fs::hard_link(bin, &link)
            .map(|_| Some(link))
            .map_err(|e| e.to_string());
    }
    Err("both link names are taken by other builds".into())
}

/// (device, inode) of the executable of every running process named `claude`.
/// After brew deletes a version, proc_pidpath reports the keep/ link for the
/// processes still running it. None when the process table can't be read.
fn running_claudes() -> Option<HashSet<(u64, u64)>> {
    // SAFETY: a null buffer asks for the pid count only; the second call writes at
    // most `bytes` bytes into `pids`, which is that large.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return None;
    }
    let mut pids: Vec<libc::c_int> = vec![0; count as usize + 256];
    let bytes = (pids.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int;
    let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if got <= 0 {
        return None;
    }
    pids.truncate(got as usize);
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let mut out = HashSet::new();
    for pid in pids.into_iter().filter(|p| *p > 0) {
        // SAFETY: writes at most buf.len() bytes and returns how many it wrote.
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            continue;
        }
        let path = Path::new(std::ffi::OsStr::from_bytes(&buf[..n as usize]));
        if path.file_name().map_or(true, |f| f != "claude") {
            continue;
        }
        if let Ok(m) = std::fs::metadata(path) {
            out.insert((m.dev(), m.ino()));
        }
    }
    Some(out)
}

/// Remove the links nothing needs any more: brew has dropped the file (the link
/// is its only name left) and no process runs it.
fn collect_links() {
    let Some(root) = keep_root() else { return };
    for (link, version) in collectable(&root, running_claudes) {
        if std::fs::remove_file(&link).is_ok() {
            if let Some(dir) = link.parent() {
                let _ = std::fs::remove_dir(dir); // only if empty
            }
            log(&format!("released {version}: brew has dropped it and nothing runs it"));
        }
    }
}

/// The links under `root` that can go, with their version dir's name. `running`
/// is only called when some link is the last name of its file.
fn collectable(
    root: &Path,
    running: impl FnOnce() -> Option<HashSet<(u64, u64)>>,
) -> Vec<(PathBuf, String)> {
    let mut orphans = Vec::new();
    for cask in std::fs::read_dir(root).into_iter().flatten().flatten() {
        for v in std::fs::read_dir(cask.path()).into_iter().flatten().flatten() {
            let link = v.path().join("claude");
            let Ok(m) = std::fs::metadata(&link) else { continue };
            if m.nlink() > 1 {
                continue; // brew still has this file
            }
            let name = format!(
                "{} {}",
                cask.file_name().to_string_lossy(),
                v.file_name().to_string_lossy()
            );
            orphans.push((link, (m.dev(), m.ino()), name));
        }
    }
    if orphans.is_empty() {
        return Vec::new();
    }
    let Some(running) = running() else {
        return Vec::new(); // can't tell what's in use: keep everything
    };
    orphans
        .into_iter()
        .filter(|(_, id, _)| !running.contains(id))
        .map(|(link, _, name)| (link, name))
        .collect()
}

// --- Refresh: restart idle tabs onto the installed version -------------------

/// Which tab is on screen and whether Cockpit has focus. Kept current by the
/// `set_active_pane` command and the window's focus events.
#[derive(Default)]
pub struct UiState {
    active_pane: Mutex<Option<String>>,
    focused: AtomicBool,
    focus_changed_ms: AtomicU64,
}

impl UiState {
    pub fn set_focused(&self, focused: bool) {
        self.focused.store(focused, Ordering::SeqCst);
        self.focus_changed_ms.store(now_ms(), Ordering::SeqCst);
    }

    pub fn set_active_pane(&self, pane_id: Option<String>) {
        *self.active_pane.lock().unwrap() = pane_id;
    }

    pub fn is_focused(&self) -> bool {
        self.focused.load(Ordering::SeqCst)
    }

    /// The tab you are looking at: the one on screen while Cockpit has focus.
    pub fn looking_at(&self) -> Option<String> {
        if !self.is_focused() {
            return None;
        }
        self.active_pane.lock().unwrap().clone()
    }
}

/// A claude's entry in ~/.claude/sessions/<pid>.json, the fields this needs.
#[derive(Debug, Default)]
pub(crate) struct Registry {
    pub(crate) session_id: String,
    version: String,
    /// "busy" (a turn, or a background agent or workflow, is running), "waiting"
    /// (a dialog or question is open), "shell" (otherwise idle, but a background
    /// command is running) or "idle" (at its prompt, nothing running).
    pub(crate) status: String,
    /// What a "waiting" session waits on, e.g. "dialog open".
    pub(crate) waiting_for: String,
    pub(crate) status_updated_ms: u64,
}

pub(crate) fn registry(pid: u32) -> Option<Registry> {
    let path = dirs::home_dir()?
        .join(".claude")
        .join("sessions")
        .join(format!("{pid}.json"));
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    if v.get("pid").and_then(|p| p.as_u64()) != Some(u64::from(pid)) {
        return None;
    }
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    Some(Registry {
        session_id: text("sessionId"),
        version: text("version"),
        status: text("status"),
        waiting_for: text("waitingFor"),
        status_updated_ms: v.get("statusUpdatedAt").and_then(|x| x.as_u64()).unwrap_or(0),
    })
}

/// Why a tab must not be restarted onto the new version yet. None when a restart
/// costs nothing: claude is idle at its prompt with nothing open, it has been
/// quiet and untouched for a while, the tab isn't on screen, and (asked last,
/// since it reads the transcript) `last` finds no reason either.
pub(crate) fn restart_blocker(
    reg: &Registry,
    input: &InputState,
    on_screen: bool,
    now: u64,
    last: impl FnOnce() -> Option<&'static str>,
) -> Option<&'static str> {
    if reg.session_id.is_empty() {
        return Some("no session id");
    }
    if reg.status == "waiting" || !reg.waiting_for.is_empty() {
        return Some("waiting on you");
    }
    if reg.status != "idle" {
        return Some("working, or running a background command");
    }
    if now.saturating_sub(reg.status_updated_ms) < QUIET_MS {
        return Some("recently active");
    }
    // Typed, or maybe put back by Claude Code after Esc or Ctrl-C (pty.rs).
    if input.unsent != Unsent::Nothing {
        return Some("unsent input in its prompt");
    }
    if now.saturating_sub(input.last_input_ms) < QUIET_MS {
        return Some("recently typed in");
    }
    if on_screen {
        return Some("on screen");
    }
    last()
}

/// The checks that read the transcript: `--resume` needs one, and a process
/// holding scheduled work must keep running. The tail is read again only when
/// the transcript has changed, since a blocked tab is asked about every tick.
fn transcript_blocker(session_id: &str) -> Option<&'static str> {
    type Seen = HashMap<PathBuf, (u64, u64, bool)>;
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let Some(path) = crate::sessions::session_file(session_id) else {
        return Some("no transcript to resume");
    };
    let stamp = std::fs::metadata(&path)
        .map(|m| (m.len(), m.mtime() as u64))
        .unwrap_or((0, 0));
    let cached = SEEN
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .get(&path)
        .filter(|(len, mtime, _)| (*len, *mtime) == stamp)
        .map(|(_, _, timers)| *timers);
    let timers = cached.unwrap_or_else(|| {
        let timers = tail_mentions_timer(&path);
        SEEN.lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert(path.clone(), (stamp.0, stamp.1, timers));
        timers
    });
    timers.then_some("holds a scheduled wakeup, cron job or monitor")
}

/// Whether the end of a transcript calls one of TIMER_TOOLS. Matches the
/// `tool_use` record's compact `"name":"<tool>"`, not the escaped text of a
/// tool list a message happens to quote. Unreadable counts as yes.
pub(crate) fn tail_mentions_timer(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else {
        return true;
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if f
        .seek(std::io::SeekFrom::Start(len.saturating_sub(TRANSCRIPT_TAIL)))
        .is_err()
    {
        return true;
    }
    let mut buf = Vec::new();
    if f.take(TRANSCRIPT_TAIL).read_to_end(&mut buf).is_err() {
        return true;
    }
    let text = String::from_utf8_lossy(&buf);
    TIMER_TOOLS
        .iter()
        .any(|t| text.contains(&format!("\"name\":\"{t}\"")))
}

/// Ask the frontend to restart one outdated terminal tab, if any is safe to
/// restart. One per tick, so a batch of idle tabs restarts gradually.
fn refresh_tabs(app: &AppHandle, latest: &str, asked: &mut HashMap<String, u64>, now: u64) {
    let ui = app.state::<UiState>();
    let active = ui.active_pane.lock().unwrap().clone();
    let away = !ui.focused.load(Ordering::SeqCst)
        && now.saturating_sub(ui.focus_changed_ms.load(Ordering::SeqCst)) >= AWAY_MS;
    let tabs = crate::pty::terminal_tabs(app);
    asked.retain(|pane, _| tabs.iter().any(|t| &t.pane_id == pane));
    for tab in tabs {
        let Some(reg) = tab.pid.and_then(registry) else { continue };
        if reg.version.is_empty() || version_core(&reg.version) == latest {
            asked.remove(&tab.pane_id);
            continue;
        }
        if asked
            .get(&tab.pane_id)
            .is_some_and(|t| now.saturating_sub(*t) < RESTART_RETRY_MS)
        {
            continue;
        }
        let on_screen = active.as_deref() == Some(tab.pane_id.as_str()) && !away;
        if restart_blocker(&reg, &tab.input, on_screen, now, || {
            transcript_blocker(&reg.session_id)
        })
        .is_some()
        {
            continue;
        }
        log(&format!(
            "restarting tab {} (session {}) on {} -> {}",
            tab.pane_id, reg.session_id, reg.version, latest
        ));
        let _ = app.emit(
            "cockpit-update-restart",
            serde_json::json!({ "paneId": tab.pane_id, "sessionId": reg.session_id }),
        );
        asked.insert(tab.pane_id.clone(), now);
        return;
    }
}

// --- Upgrade -----------------------------------------------------------------

/// `brew upgrade --cask <cask>`. Brew refreshes its index first when that is
/// more than half an hour old, so a release from this morning is seen. Brew's
/// output goes to ~/.claude/cockpit/brew-upgrade.log, a one-line result to
/// updates.log. True when brew exited cleanly, upgraded or not.
fn upgrade(b: &Brew) -> bool {
    let brew = b.prefix.join("bin").join("brew");
    if !brew.is_file() {
        log(&format!("no brew at {}; not upgrading", brew.display()));
        return false;
    }
    let Some(dir) = cockpit_dir() else { return false };
    let out_path = dir.join("brew-upgrade.log");
    // stderr gets a clone of the same handle, so both streams share one offset
    // and neither overwrites the other.
    let Some((out, err)) = std::fs::File::create(&out_path)
        .ok()
        .and_then(|out| Some((out.try_clone().ok()?, out)))
        .map(|(err, out)| (out, err))
    else {
        return false;
    };
    let started = Instant::now();
    let spawned = Command::new(&brew)
        .args(["upgrade", "--cask", &b.cask])
        .current_dir(dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")))
        .env("PATH", crate::engine::augmented_path())
        .env("HOMEBREW_NO_ENV_HINTS", "1")
        .env("HOMEBREW_AUTO_UPDATE_SECS", "1800")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            log(&format!("brew upgrade --cask {}: could not start brew: {e}", b.cask));
            return false;
        }
    };
    let status = wait_with_timeout(&mut child, UPGRADE_TIMEOUT);
    let secs = started.elapsed().as_secs();
    let last_line = std::fs::read_to_string(&out_path)
        .ok()
        .and_then(|t| t.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_string))
        .unwrap_or_default();
    match status {
        Some(s) if s.success() => {
            let now = installed_version().unwrap_or_else(|| "unknown".into());
            log(&format!(
                "brew upgrade --cask {}: done in {secs}s, installed {now}: {last_line}",
                b.cask
            ));
            true
        }
        Some(s) => {
            log(&format!(
                "brew upgrade --cask {}: failed ({s}) in {secs}s: {last_line}",
                b.cask
            ));
            false
        }
        None => {
            log(&format!(
                "brew upgrade --cask {}: still running after {}s, killed",
                b.cask,
                UPGRADE_TIMEOUT.as_secs()
            ));
            false
        }
    }
}

// --- Notice: macOS has blocked ~/Desktop for Cockpit -------------------------

/// Whether Cockpit can read ~/Desktop. Emitted on every probe, so a frontend
/// that started listening late still hears it.
fn probe_desktop(app: &AppHandle, last: &mut Option<bool>) {
    let Some(desktop) = dirs::desktop_dir() else { return };
    let blocked = matches!(
        std::fs::read_dir(&desktop),
        Err(e) if e.raw_os_error() == Some(libc::EPERM)
    );
    if *last != Some(blocked) {
        if blocked {
            log("macOS is blocking ~/Desktop for Cockpit (EPERM); only a relaunch clears it");
        } else if last.is_some() {
            log("~/Desktop is readable again");
        }
        *last = Some(blocked);
    }
    let _ = app.emit(
        "cockpit-desktop-blocked",
        serde_json::json!({ "blocked": blocked }),
    );
}

// --- The loop ----------------------------------------------------------------

pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        let started = now_ms();
        let mut next_upgrade = started + FIRST_UPGRADE_AFTER_MS;
        let mut next_collect = started;
        let mut next_probe = started + 5_000;
        let mut asked: HashMap<String, u64> = HashMap::new();
        let mut seen: Option<String> = None;
        let mut desktop_blocked: Option<bool> = None;
        loop {
            let now = now_ms();
            let inst = installed();
            if let Some(i) = &inst {
                if let Some(b) = &i.brew {
                    protect(b);
                }
                if i.version.is_some() && i.version != seen {
                    log(&format!(
                        "installed Claude Code: {}",
                        i.version.as_deref().unwrap_or("unknown")
                    ));
                    seen = i.version.clone();
                }
                if let Some(latest) = &i.version {
                    refresh_tabs(&app, latest, &mut asked, now);
                }
            }
            if now >= next_collect {
                collect_links();
                next_collect = now + COLLECT_EVERY_MS;
            }
            if now >= next_probe {
                probe_desktop(&app, &mut desktop_blocked);
                next_probe = now + PROBE_EVERY_MS;
            }
            if now >= next_upgrade {
                next_upgrade = match inst {
                    // Protected above, so whatever brew deletes keeps its link.
                    Some(Installed { brew: Some(b), .. }) if upgrade(&b) => {
                        now_ms() + UPGRADE_EVERY_MS
                    }
                    Some(Installed { brew: Some(_), .. }) => now_ms() + UPGRADE_RETRY_MS,
                    // Not a Homebrew install: it updates itself.
                    Some(_) => now_ms() + UPGRADE_EVERY_MS,
                    // Couldn't tell what is installed just now.
                    None => now_ms() + UPGRADE_RETRY_MS,
                };
                continue; // look at what brew installed right away
            }
            std::thread::sleep(TICK);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(test: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cockpit-updates-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn caskroom_paths_split_into_prefix_cask_and_version() {
        let b = caskroom_parts(Path::new(
            "/usr/local/Caskroom/claude-code@latest/2.1.318/claude",
        ))
        .unwrap();
        assert_eq!(b.prefix, PathBuf::from("/usr/local"));
        assert_eq!(b.cask, "claude-code@latest");
        assert_eq!(b.version, "2.1.318");
        let up = caskroom_parts(Path::new(
            "/opt/homebrew/Caskroom/claude-code/2.1.317.upgrading/claude",
        ))
        .unwrap();
        assert_eq!(up.version, "2.1.317");
        assert!(caskroom_parts(Path::new("/Users/x/.local/share/claude/versions/2.1.318")).is_none());
        assert!(caskroom_parts(Path::new("/usr/local/Caskroom/claude-code/2.1.318/other")).is_none());
    }

    #[test]
    fn versions_compare_on_their_numbers() {
        assert_eq!(version_core("2.1.318 (Claude Code)\n"), "2.1.318");
        assert_eq!(version_core("2.1.318,abc"), "2.1.318");
        assert_eq!(version_core("2.1.318"), "2.1.318");
    }

    fn reg(status: &str, quiet_for: u64, now: u64) -> Registry {
        Registry {
            session_id: "s1".into(),
            version: "2.1.317".into(),
            status: status.into(),
            waiting_for: String::new(),
            status_updated_ms: now - quiet_for,
        }
    }

    #[test]
    fn only_a_quiet_idle_untouched_offscreen_tab_restarts() {
        let now = 10 * QUIET_MS;
        let calm = InputState { last_input_ms: now - QUIET_MS, ..Default::default() };
        let none = || None;
        assert_eq!(restart_blocker(&reg("idle", QUIET_MS, now), &calm, false, now, none), None);
        assert!(restart_blocker(&reg("busy", QUIET_MS, now), &calm, false, now, none).is_some());
        assert!(restart_blocker(&reg("shell", QUIET_MS, now), &calm, false, now, none).is_some());
        assert!(restart_blocker(&reg("waiting", QUIET_MS, now), &calm, false, now, none).is_some());
        assert!(restart_blocker(&reg("idle", QUIET_MS - 1, now), &calm, false, now, none).is_some());
        let mut waiting = reg("idle", QUIET_MS, now);
        waiting.waiting_for = "dialog open".into();
        assert!(restart_blocker(&waiting, &calm, false, now, none).is_some());
        let draft = InputState { unsent: Unsent::Typed, ..calm };
        assert!(restart_blocker(&reg("idle", QUIET_MS, now), &draft, false, now, none).is_some());
        let after_esc = InputState { unsent: Unsent::Maybe, ..calm };
        assert!(restart_blocker(&reg("idle", QUIET_MS, now), &after_esc, false, now, none).is_some());
        let typing = InputState { last_input_ms: now - 1, ..Default::default() };
        assert!(restart_blocker(&reg("idle", QUIET_MS, now), &typing, false, now, none).is_some());
        assert!(restart_blocker(&reg("idle", QUIET_MS, now), &calm, true, now, none).is_some());
        let timers = || Some("holds a scheduled wakeup, cron job or monitor");
        assert!(restart_blocker(&reg("idle", QUIET_MS, now), &calm, false, now, timers).is_some());
        let mut no_id = reg("idle", QUIET_MS, now);
        no_id.session_id.clear();
        assert!(restart_blocker(&no_id, &calm, false, now, none).is_some());
    }

    #[test]
    fn a_transcript_that_scheduled_work_blocks_a_restart() {
        let dir = temp_dir("timers");
        let path = dir.join("s.jsonl");
        let quiet = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#;
        std::fs::write(&path, format!("{quiet}\n")).unwrap();
        assert!(!tail_mentions_timer(&path));
        // A tool list quoted inside a message is escaped JSON, not a call.
        let quoted = r#"{"type":"user","message":{"content":"{\"name\": \"CronCreate\"}"}}"#;
        std::fs::write(&path, format!("{quiet}\n{quoted}\n")).unwrap();
        assert!(!tail_mentions_timer(&path));
        let wakeup = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"ScheduleWakeup","input":{"delaySeconds":1200}}]}}"#;
        std::fs::write(&path, format!("{quiet}\n{wakeup}\n")).unwrap();
        assert!(tail_mentions_timer(&path));
        assert!(tail_mentions_timer(&dir.join("missing.jsonl")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_link_outlives_the_brew_copy_until_nothing_runs_it() {
        let dir = temp_dir("links");
        let cask_dir = dir.join("prefix/Caskroom/claude-code@latest/2.1.318");
        std::fs::create_dir_all(&cask_dir).unwrap();
        let bin = cask_dir.join("claude");
        std::fs::write(&bin, b"binary").unwrap();
        let parts = caskroom_parts(&bin).unwrap();
        let root = dir.join("keep");

        let link = keep_link(&root, &bin, &parts).unwrap().expect("a new link");
        assert_eq!(link, root.join("claude-code@latest/2.1.318/claude"));
        let id = {
            let m = std::fs::metadata(&bin).unwrap();
            (m.dev(), m.ino())
        };
        let l = std::fs::metadata(&link).unwrap();
        assert_eq!((l.dev(), l.ino()), id, "same file");
        assert_eq!(keep_link(&root, &bin, &parts).unwrap(), None, "already linked");

        // Brew still has it: never collected, and the process table isn't read.
        assert!(collectable(&root, || panic!("not needed")).is_empty());

        // Brew deletes its copy the way it does: rename, then remove.
        let upgrading = cask_dir.with_file_name("2.1.318.upgrading");
        std::fs::rename(&cask_dir, &upgrading).unwrap();
        std::fs::remove_dir_all(&upgrading).unwrap();
        assert!(link.is_file(), "the link keeps the file");

        let running: HashSet<(u64, u64)> = [id].into_iter().collect();
        assert!(collectable(&root, || Some(running)).is_empty(), "still running");
        assert!(collectable(&root, || None).is_empty(), "unknown: keep");
        let gone = collectable(&root, || Some(HashSet::new()));
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].0, link);

        // A different build under the same version number gets its own name.
        let other_dir = dir.join("prefix/Caskroom/claude-code@latest/2.1.318");
        std::fs::create_dir_all(&other_dir).unwrap();
        let other = other_dir.join("claude");
        std::fs::write(&other, b"rebuilt").unwrap();
        let second = keep_link(&root, &other, &parts).unwrap().expect("a second link");
        assert_ne!(second, link);
        assert!(link.is_file(), "the first link is never replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The premise, end to end: a process whose executable brew deleted still has
    /// a path, through the link, and running_claudes finds it. Compiles a tiny
    /// program, so it needs `cc`:
    /// `cargo test --release -- --ignored link_keeps_a_running_binary_resolvable`
    #[test]
    #[ignore]
    fn link_keeps_a_running_binary_resolvable() {
        let dir = temp_dir("premise");
        let src = dir.join("p.c");
        std::fs::write(&src, "#include <unistd.h>\nint main(void){sleep(30);return 0;}\n").unwrap();
        let ver = dir.join("prefix/Caskroom/claude-code@latest/9.9.9");
        std::fs::create_dir_all(&ver).unwrap();
        let bin = ver.join("claude");
        assert!(Command::new("cc").arg("-o").arg(&bin).arg(&src).status().unwrap().success());
        let parts = caskroom_parts(&bin).unwrap();
        let root = dir.join("keep");
        let link = keep_link(&root, &bin, &parts).unwrap().unwrap();
        let id = {
            let m = std::fs::metadata(&link).unwrap();
            (m.dev(), m.ino())
        };
        let mut child = Command::new(&bin).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::remove_dir_all(&ver).unwrap();

        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let n = unsafe {
            libc::proc_pidpath(child.id() as i32, buf.as_mut_ptr().cast(), buf.len() as u32)
        };
        assert!(n > 0, "path resolves after brew's copy is gone");
        let path = std::str::from_utf8(&buf[..n as usize]).unwrap().to_string();
        assert!(path.ends_with("keep/claude-code@latest/9.9.9/claude"), "{path}");
        assert!(running_claudes().unwrap().contains(&id));

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
