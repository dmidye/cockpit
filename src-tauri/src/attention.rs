//! Which tabs are waiting for you.
//!
//! A tab is marked when its session finishes a turn, or stops on a question or a
//! permission dialog, while you are not looking at it: Cockpit is in the
//! background, or another tab or a page is on screen. The mark stays until you
//! open that tab, or until its session starts working again. The dock badge counts
//! the marked tabs, plus one when questions wait for you (`badge_count`), and the
//! dock bounces once for each new mark while Cockpit is in the background. Before
//! this (2026-11-19) the badge counted finished turns and nothing said which tab
//! they were in, so with three or four sessions running you clicked through the
//! tabs to find the one that was done.
//!
//! A terminal tab's state comes from its claude's registry file,
//! `~/.claude/sessions/<pid>.json`. Claude Code sets its `status` there: "busy" (a
//! turn, background agent or workflow is running), "waiting" (a dialog or question
//! is open), "shell" (the turn is over, a background command runs) or "idle". So a
//! turn counts however it started: typed, a skill Cockpit typed, a message from
//! another session (a handover's launcher) or a background task that finished. On
//! 2026-11-19, in four sessions whose turn had ended on a reply, the status changed
//! 0.05 to 0.14s after that reply was written to the transcript. A chat tab's turn
//! ends with its stream's `result` event (engine.rs).

use serde::Serialize;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

use crate::updates::{now_ms, registry, UiState};

/// How often the terminal tabs' registry files are read.
const TICK: Duration = Duration::from_millis(500);
/// How long the end of a turn must hold before it counts. A message typed while
/// claude worked starts the next turn at once; that is not the end of the work.
const SETTLE_MS: u64 = 1_000;

/// Why a tab wants you.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Why {
    /// Its turn is over: there is an answer to read.
    Done,
    /// A question or a permission dialog is open.
    Needs,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mark {
    pub why: Why,
    /// When the turn ended or the question opened.
    pub since_ms: u64,
}

/// What the frontend shows: the marked tabs by pane id, and the terminal tabs
/// whose session is working.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub marks: HashMap<String, Mark>,
    pub busy: Vec<String>,
    /// Questions waiting for an answer, and answers that never showed up in their
    /// session (questions.rs). The dock badge counts them as one.
    pub questions: usize,
    /// The tabs whose session asked one of the open questions, sorted.
    #[serde(skip)]
    pub asking: Vec<String>,
}

#[derive(Default)]
pub struct Attention(Mutex<Snapshot>);

/// What the poller remembers of one terminal tab.
#[derive(Debug, Default)]
struct Track {
    /// The claude it last read. A restarted tab has a new one.
    pid: u32,
    /// Seen working since its last turn ended, so the next end is news.
    busy: bool,
}

/// What one reading of a tab's registry file means.
#[derive(Debug, PartialEq)]
enum Step {
    /// Nothing new.
    Same,
    /// Working: a turn, a background agent or a workflow.
    Working,
    /// The work is over and it waits for you, since that time.
    Ended(Why, u64),
}

fn step(t: &mut Track, status: &str, waiting_for: &str, status_ms: u64, now: u64) -> Step {
    let needs = status == "waiting" || !waiting_for.is_empty();
    if status == "busy" && !needs {
        t.busy = true;
        return Step::Working;
    }
    // A status this doesn't know says nothing either way.
    if !needs && status != "idle" && status != "shell" {
        return Step::Same;
    }
    // A tab first seen at rest has nothing new to show, and an end that has not
    // held for a second may be the start of the next turn.
    if !t.busy || now.saturating_sub(status_ms) < SETTLE_MS {
        return Step::Same;
    }
    t.busy = false;
    Step::Ended(if needs { Why::Needs } else { Why::Done }, status_ms)
}

/// One tick's news applied to the marks: a working tab's mark goes, and a tab
/// whose work ended gets one unless it is the tab you are looking at. Returns
/// whether the marks changed and whether a new one appeared.
fn update(
    marks: &mut HashMap<String, Mark>,
    working: &[String],
    ended: Vec<(String, Why, u64)>,
    looking: Option<&str>,
) -> (bool, bool) {
    let mut changed = false;
    let mut fresh = false;
    for pane in working {
        changed |= marks.remove(pane).is_some();
    }
    for (pane, why, since_ms) in ended {
        if looking == Some(pane.as_str()) {
            continue;
        }
        let mark = Mark { why, since_ms };
        if marks.get(&pane) != Some(&mark) {
            marks.insert(pane, mark);
            changed = true;
            fresh = true;
        }
    }
    (changed, fresh)
}

/// What the dock badge shows: one for each marked tab, and one for the questions
/// however many there are. A tab whose session asked one of them counts under the
/// questions only: filing a question ends a turn, which marks the tab "ready", and
/// the tab row shows the question in place of that mark (SessionTabs.jsx). Until
/// 2026-12-06 every question counted, on top of its tab's mark.
fn badge_count(s: &Snapshot) -> usize {
    let marks = s
        .marks
        .iter()
        .filter(|(pane, m)| !(m.why == Why::Done && s.asking.iter().any(|p| p == *pane)))
        .count();
    marks + usize::from(s.questions > 0)
}

/// The dock badge counts what waits for you (`badge_count`), and the frontend
/// redraws the marks.
fn publish(app: &AppHandle, snap: Snapshot) {
    if let Some(win) = app.get_webview_window("main") {
        let n = badge_count(&snap) as i64;
        let _ = win.set_badge_count(if n > 0 { Some(n) } else { None });
    }
    let _ = app.emit("attention", snap);
}

/// One bounce of the dock icon, only while Cockpit is in the background.
fn bounce(app: &AppHandle) {
    if app.state::<UiState>().is_focused() {
        return;
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.request_user_attention(Some(tauri::UserAttentionType::Informational));
    }
}

fn apply(app: &AppHandle, working: &[String], ended: Vec<(String, Why, u64)>, busy: Option<Vec<String>>) {
    let looking = app.state::<UiState>().looking_at();
    let state = app.state::<Attention>();
    let (snap, fresh) = {
        let mut s = state.0.lock().unwrap();
        let (mut changed, fresh) = update(&mut s.marks, working, ended, looking.as_deref());
        if let Some(busy) = busy {
            if s.busy != busy {
                s.busy = busy;
                changed = true;
            }
        }
        if !changed {
            return;
        }
        (s.clone(), fresh)
    };
    publish(app, snap);
    if fresh {
        bounce(app);
    }
}

/// You are now looking at a tab (it came on screen, or Cockpit got focus): its
/// mark goes.
pub fn seen(app: &AppHandle) {
    let Some(pane) = app.state::<UiState>().looking_at() else { return };
    let state = app.state::<Attention>();
    let snap = {
        let mut s = state.0.lock().unwrap();
        if s.marks.remove(&pane).is_none() {
            return;
        }
        s.clone()
    };
    publish(app, snap);
}

/// How many questions wait for you now, and the tabs whose session asked an open
/// one (sorted). `fresh`: a session has just asked a new one, which bounces the
/// dock while Cockpit is in the background.
pub fn set_questions(app: &AppHandle, count: usize, asking: Vec<String>, fresh: bool) {
    let state = app.state::<Attention>();
    let snap = {
        let mut s = state.0.lock().unwrap();
        if s.questions == count && s.asking == asking {
            None
        } else {
            s.questions = count;
            s.asking = asking;
            Some(s.clone())
        }
    };
    if let Some(snap) = snap {
        publish(app, snap);
    }
    if fresh {
        bounce(app);
    }
}

/// A chat tab was given a turn.
pub fn turn_started(app: &AppHandle, pane_id: &str) {
    apply(app, &[pane_id.to_string()], Vec::new(), None);
}

/// A chat tab's turn is over.
pub fn turn_ended(app: &AppHandle, pane_id: &str) {
    apply(app, &[], vec![(pane_id.to_string(), Why::Done, now_ms())], None);
}

/// The marks as they are now, for a frontend that has just loaded.
#[tauri::command]
pub fn attention_state(app: AppHandle) -> Snapshot {
    app.state::<Attention>().0.lock().unwrap().clone()
}

/// A tab was closed: its mark goes with it. Not done when a terminal's claude is
/// restarted (pty_kill), so a tab restarted onto a new Claude Code version keeps
/// the answer you have not read yet.
#[tauri::command]
pub fn forget_pane(app: AppHandle, pane_id: String) {
    let state = app.state::<Attention>();
    let snap = {
        let mut s = state.0.lock().unwrap();
        let had = s.marks.remove(&pane_id).is_some();
        let len = s.busy.len();
        s.busy.retain(|p| p != &pane_id);
        if !had && s.busy.len() == len {
            return;
        }
        s.clone()
    };
    publish(&app, snap);
}

/// Read every terminal tab's registry file twice a second, for as long as
/// Cockpit runs.
pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        let mut tracks: HashMap<String, Track> = HashMap::new();
        loop {
            std::thread::sleep(TICK);
            let now = now_ms();
            let tabs = crate::pty::terminal_tabs(&app);
            tracks.retain(|pane, _| tabs.iter().any(|t| &t.pane_id == pane));
            let mut working = Vec::new();
            let mut ended = Vec::new();
            for tab in &tabs {
                let Some(pid) = tab.pid else { continue };
                let Some(reg) = registry(pid) else { continue };
                let t = tracks.entry(tab.pane_id.clone()).or_default();
                if t.pid != pid {
                    *t = Track { pid, busy: false };
                }
                match step(t, &reg.status, &reg.waiting_for, reg.status_updated_ms, now) {
                    Step::Working => working.push(tab.pane_id.clone()),
                    Step::Ended(why, since) => ended.push((tab.pane_id.clone(), why, since)),
                    Step::Same => {}
                }
            }
            working.sort();
            let busy = working.clone();
            apply(&app, &working, ended, Some(busy));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn track() -> Track {
        Track { pid: 1, busy: false }
    }

    #[test]
    fn a_turn_that_ends_is_news_once() {
        let mut t = track();
        assert_eq!(step(&mut t, "busy", "", NOW - 9_000, NOW), Step::Working);
        // Ended 0.3s ago: may be the start of the next turn, so wait.
        assert_eq!(step(&mut t, "idle", "", NOW - 300, NOW), Step::Same);
        assert_eq!(
            step(&mut t, "idle", "", NOW - 300, NOW + 900),
            Step::Ended(Why::Done, NOW - 300)
        );
        assert_eq!(step(&mut t, "idle", "", NOW - 300, NOW + 1_400), Step::Same);
    }

    #[test]
    fn a_turn_that_ends_with_a_background_command_running_is_done_too() {
        let mut t = track();
        step(&mut t, "busy", "", NOW - 9_000, NOW);
        assert_eq!(
            step(&mut t, "shell", "", NOW - 2_000, NOW),
            Step::Ended(Why::Done, NOW - 2_000)
        );
    }

    #[test]
    fn a_question_or_dialog_needs_you() {
        let mut t = track();
        step(&mut t, "busy", "", NOW - 9_000, NOW);
        assert_eq!(
            step(&mut t, "waiting", "", NOW - 2_000, NOW),
            Step::Ended(Why::Needs, NOW - 2_000)
        );
        // Answered: working again, then done.
        assert_eq!(step(&mut t, "busy", "", NOW, NOW + 500), Step::Working);
        assert_eq!(
            step(&mut t, "idle", "", NOW + 1_000, NOW + 2_500),
            Step::Ended(Why::Done, NOW + 1_000)
        );
        // An open dialog counts whatever the status says.
        let mut t = track();
        step(&mut t, "busy", "", NOW - 9_000, NOW);
        assert_eq!(
            step(&mut t, "busy", "dialog open", NOW - 9_000, NOW),
            Step::Ended(Why::Needs, NOW - 9_000)
        );
    }

    #[test]
    fn a_tab_first_seen_at_rest_is_not_news() {
        let mut t = track();
        assert_eq!(step(&mut t, "idle", "", NOW - 60_000, NOW), Step::Same);
        assert_eq!(step(&mut t, "waiting", "", NOW - 60_000, NOW), Step::Same);
        assert_eq!(step(&mut t, "shell", "", NOW - 60_000, NOW), Step::Same);
    }

    #[test]
    fn a_status_it_does_not_know_changes_nothing() {
        let mut t = track();
        step(&mut t, "busy", "", NOW - 9_000, NOW);
        assert_eq!(step(&mut t, "compacting", "", NOW - 5_000, NOW), Step::Same);
        assert!(t.busy);
        assert_eq!(step(&mut t, "", "", NOW - 5_000, NOW), Step::Same);
        assert!(t.busy);
    }

    fn ended(pane: &str, why: Why) -> (String, Why, u64) {
        (pane.to_string(), why, NOW)
    }

    #[test]
    fn the_tab_you_are_looking_at_is_not_marked() {
        let mut marks = HashMap::new();
        let news = vec![ended("a", Why::Done), ended("b", Why::Needs)];
        assert_eq!(update(&mut marks, &[], news, Some("a")), (true, true));
        assert_eq!(marks.len(), 1);
        assert_eq!(marks["b"].why, Why::Needs);
    }

    #[test]
    fn a_mark_stays_until_the_session_works_again() {
        let mut marks = HashMap::new();
        update(&mut marks, &[], vec![ended("a", Why::Done)], None);
        // Nothing new: no change, no second bounce.
        assert_eq!(update(&mut marks, &[], vec![], None), (false, false));
        assert_eq!(update(&mut marks, &[], vec![ended("a", Why::Done)], None), (false, false));
        assert_eq!(update(&mut marks, &["a".to_string()], vec![], None), (true, false));
        assert!(marks.is_empty());
    }

    #[test]
    fn a_mark_a_new_end_replaces_is_news_again() {
        let mut marks = HashMap::new();
        update(&mut marks, &[], vec![ended("a", Why::Needs)], None);
        let later = vec![("a".to_string(), Why::Done, NOW + 60_000)];
        assert_eq!(update(&mut marks, &[], later, None), (true, true));
        assert_eq!(marks["a"], Mark { why: Why::Done, since_ms: NOW + 60_000 });
    }

    #[test]
    fn the_badge_counts_questions_as_one() {
        let mut s = Snapshot::default();
        assert_eq!(badge_count(&s), 0);
        s.questions = 7;
        assert_eq!(badge_count(&s), 1);
        // Two tabs ready, one of them because its session asked: that one counts
        // under the questions.
        s.marks.insert("a".into(), Mark { why: Why::Done, since_ms: NOW });
        s.marks.insert("b".into(), Mark { why: Why::Done, since_ms: NOW });
        s.asking = vec!["a".into()];
        assert_eq!(badge_count(&s), 2);
        // A dialog open in the asking tab still counts: it is answered in the tab.
        s.marks.insert("a".into(), Mark { why: Why::Needs, since_ms: NOW });
        assert_eq!(badge_count(&s), 3);
        // Everything answered: only the marks.
        s.questions = 0;
        s.asking.clear();
        assert_eq!(badge_count(&s), 2);
    }

    #[test]
    fn the_frontend_gets_camel_case() {
        let mut snap = Snapshot::default();
        snap.marks.insert("p1".into(), Mark { why: Why::Needs, since_ms: 5 });
        snap.busy.push("p2".into());
        assert_eq!(
            serde_json::to_value(&snap).unwrap(),
            serde_json::json!({ "marks": { "p1": { "why": "needs", "sinceMs": 5 } }, "busy": ["p2"], "questions": 0 })
        );
    }
}
