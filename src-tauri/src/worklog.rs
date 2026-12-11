// "What did I work on today" — a day-by-day record of real work.
//
// Two sources, merged at read time:
//
//  1. DERIVED from the transcripts Claude Code already writes
//     (~/.claude/projects/**/<session>.jsonl). Every session that was active on
//     a day becomes one entry: a one-line headline (the session's own title)
//     plus the detail worth expanding — what you asked for, which files were
//     changed, which commits / PRs / deploys happened, which branch, which
//     tickets. Nothing has to cooperate and nothing spends model tokens: the
//     evidence is already on disk, including for every day before this existed.
//
//  2. NOTES you (or a session) write by hand, one JSON object per line in
//     ~/.claude/cockpit/worklog/YYYY-MM-DD.jsonl. Append-only, so several
//     sessions writing at once can't corrupt a day, and it stays greppable.
//
// Scanning 600MB of transcripts on every open would be silly, so the derived
// half is cached in worklog/index.json keyed by each file's (mtime, size);
// only files that actually changed are re-read.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use walkdir::WalkDir;

use crate::sessions::{
    extract_text, is_command_artifact, mtime_ms, projects_dir, truncate, unwrap_peer_message,
};

const INDEX_VERSION: u32 = 4;
// Per session-day caps. A day's entry is a summary, not a replay — and these
// keep index.json small enough to rewrite cheaply. Prompts are never displayed;
// they are kept because they are the only signal for *how it went* — a dozen
// circling prompts with nothing committed is "churned on it, no fix yet", and
// nothing else in the record says that.
const MAX_PROMPTS: usize = 12;
const MAX_FILES: usize = 40;
const MAX_COMMANDS: usize = 25;

// ─── on-disk cache ──────────────────────────────────────────────────────────

/// What one session did on one local day.
#[derive(Serialize, Deserialize, Default, Clone)]
struct DayWork {
    start_ms: u64,
    end_ms: u64,
    turns: u32,
    prompts: Vec<String>,
    files: Vec<String>,
    commands: Vec<String>,
    branches: Vec<String>,
    tickets: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone)]
struct FileEntry {
    mtime_ms: u64,
    size: u64,
    session_id: String,
    cwd: String,
    title: Option<String>,
    /// local date ("2026-09-18") -> that day's work
    days: HashMap<String, DayWork>,
}

#[derive(Serialize, Deserialize, Default)]
struct Index {
    version: u32,
    /// transcript path -> what we derived from it
    files: HashMap<String, FileEntry>,
}

fn worklog_dir() -> Option<PathBuf> {
    let dir = dirs::home_dir()?
        .join(".claude")
        .join("cockpit")
        .join("worklog");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

fn index_path() -> Option<PathBuf> {
    Some(worklog_dir()?.join("index.json"))
}

fn day_path(date: &str) -> Option<PathBuf> {
    Some(worklog_dir()?.join(format!("{date}.jsonl")))
}

static INDEX: Mutex<Option<Index>> = Mutex::new(None);

// ─── local-day bucketing ────────────────────────────────────────────────────

/// Transcript timestamps are UTC ISO-8601 ("2026-09-18T19:11:48.138Z") but a
/// work log is about *your* days, so each one is converted to the local date.
/// The conversion only depends on the UTC date+hour, so it's memoised on that
/// 13-char prefix — at most 24 real conversions per day scanned.
struct DayResolver {
    cache: HashMap<String, Option<(String, u64)>>,
}

impl DayResolver {
    fn new() -> Self {
        Self {
            cache: HashMap::new(),
        }
    }

    /// (local date, epoch-ms) for an ISO-8601 UTC timestamp.
    fn resolve(&mut self, ts: &str) -> Option<(String, u64)> {
        if ts.len() < 20 {
            return None;
        }
        let hour_key = &ts[..13]; // "2026-09-18T19"
        let base = match self.cache.get(hour_key) {
            Some(v) => v.clone(),
            None => {
                let parsed = chrono::DateTime::parse_from_rfc3339(&format!("{hour_key}:00:00Z"))
                    .ok()
                    .map(|dt| {
                        let local = dt.with_timezone(&chrono::Local);
                        (
                            local.format("%Y-%m-%d").to_string(),
                            dt.timestamp_millis() as u64,
                        )
                    });
                self.cache.insert(hour_key.to_string(), parsed.clone());
                parsed
            }
        }?;
        // Minutes/seconds never cross the hour, so the date is the hour's date;
        // only the epoch needs the remainder added back.
        let mins: u64 = ts.get(14..16).and_then(|s| s.parse().ok()).unwrap_or(0);
        let secs: u64 = ts.get(17..19).and_then(|s| s.parse().ok()).unwrap_or(0);
        Some((base.0, base.1 + mins * 60_000 + secs * 1_000))
    }
}

pub fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

// ─── deriving a transcript ──────────────────────────────────────────────────

fn push_capped(v: &mut Vec<String>, s: String, cap: usize) {
    if s.is_empty() || v.len() >= cap || v.iter().any(|x| x == &s) {
        return;
    }
    v.push(s);
}

/// Ticket keys mentioned in prose or a commit subject ("APP-5809", "OPS-42").
pub(crate) fn scan_tickets(text: &str, out: &mut Vec<String>) {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_uppercase() {
            i += 1;
            continue;
        }
        // Not a key if it runs on from a word character.
        if i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'-' || b[i - 1] == b'_') {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < b.len() && b[j].is_ascii_uppercase() {
            j += 1;
        }
        let letters = j - i;
        if !(2..=6).contains(&letters) || j >= b.len() || b[j] != b'-' {
            i = j.max(i + 1);
            continue;
        }
        let mut k = j + 1;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        if k > j + 1 && !(k < b.len() && b[k].is_ascii_alphanumeric()) {
            push_capped(out, text[i..k].to_string(), 12);
        }
        i = k.max(i + 1);
    }
}

/// Split a shell line into the commands it actually runs. Matching on a bare
/// substring made `grep 'vercel --prod' …` look like a deploy, and a heredoc body
/// containing the words `git commit` look like a commit — only the leading
/// token of a real segment counts.
pub(crate) fn segments(line: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            ';' | '\n' => out.push(std::mem::take(&mut cur)),
            '|' => {
                if it.peek() == Some(&'|') {
                    it.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            '&' if it.peek() == Some(&'&') => {
                it.next();
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// A segment's program (path and any `sudo`/`time` prefix stripped) and its args.
fn leading(seg: &str) -> (String, String) {
    let mut words = seg.split_whitespace().peekable();
    let mut first = match words.next() {
        Some(w) => w,
        None => return (String::new(), String::new()),
    };
    while matches!(first, "sudo" | "time" | "command" | "env") {
        match words.next() {
            Some(w) => first = w,
            None => return (String::new(), String::new()),
        }
    }
    let prog = first.rsplit('/').next().unwrap_or(first).to_string();
    let args: Vec<&str> = words
        .filter(|w| !w.starts_with('>') && !w.starts_with('<') && !w.contains(">&"))
        .collect();
    (prog, args.join(" "))
}

/// The value of `flag` in a segment, quoted or bare (`-m "x"`, `--title=x`).
fn flag_value(seg: &str, flag: &str) -> Option<String> {
    if let Some(at) = seg.find(&format!("{flag}=")) {
        return Some(unquote_head(&seg[at + flag.len() + 1..]));
    }
    let pat = format!(" {flag} ");
    let at = seg.find(&pat)? + pat.len();
    Some(unquote_head(&seg[at..])).filter(|v| !v.is_empty())
}

fn unquote_head(rest: &str) -> String {
    let rest = rest.trim_start();
    let mut chars = rest.chars();
    match chars.next() {
        Some(q) if q == '"' || q == '\'' => rest[q.len_utf8()..]
            .chars()
            .take_while(|c| *c != q)
            .collect::<String>()
            .trim()
            .to_string(),
        _ => rest.split_whitespace().next().unwrap_or("").to_string(),
    }
}

/// Turn a shell command into a line worth remembering, or None for the noise
/// (reads, greps, builds). A work log wants "committed X", not "ran ls".
fn notable_command(cmd: &str) -> Option<String> {
    for seg in segments(cmd) {
        let (prog, args) = leading(&seg);
        let sub = args.split_whitespace().next().unwrap_or("");
        let note = match (prog.as_str(), sub) {
            ("git", "commit") => Some(
                flag_value(&seg, "-m")
                    .or_else(|| flag_value(&seg, "--message"))
                    .map(|m| format!("commit: {}", truncate(&m, 120)))
                    .unwrap_or_else(|| "committed".into()),
            ),
            ("git", "push") => Some("pushed".into()),
            ("git", "checkout") | ("git", "switch") => flag_value(&seg, "-b")
                .or_else(|| flag_value(&seg, "-c"))
                .map(|b| format!("branched: {b}")),
            ("gh", "pr") => match words_at(&args, 1) {
                Some("create") => Some(
                    flag_value(&seg, "--title")
                        .map(|t| format!("opened PR: {}", truncate(&t, 120)))
                        .unwrap_or_else(|| "opened a pull request".into()),
                ),
                Some("merge") => Some("merged a pull request".into()),
                _ => None,
            },
            ("vercel", _) if args.contains("--prod") => Some("deployed to production".into()),
            ("cargo", "publish") | ("npm", "publish") => Some("published a package".into()),
            _ => None,
        };
        if note.is_some() {
            return note;
        }
    }
    None
}

fn words_at(args: &str, n: usize) -> Option<&str> {
    args.split_whitespace().nth(n)
}

fn join_note(label: &str, args: &str) -> String {
    if args.trim().is_empty() {
        label.to_string()
    } else {
        format!("{label} ({})", truncate(args, 80))
    }
}

/// Shorten a touched path to something readable: relative to the session's cwd
/// when it lives there, else the last two components.
fn short_path(path: &str, cwd: &str) -> String {
    if !cwd.is_empty() {
        if let Some(rest) = path.strip_prefix(cwd) {
            return rest.trim_start_matches('/').to_string();
        }
    }
    let parts: Vec<&str> = path.rsplitn(3, '/').collect();
    match parts.len() {
        0 | 1 => path.to_string(),
        _ => {
            let tail: Vec<&str> = path.rsplit('/').take(2).collect();
            tail.into_iter().rev().collect::<Vec<_>>().join("/")
        }
    }
}

/// Read one transcript end-to-end and bucket everything it did by local day.
///
/// Most lines never get JSON-parsed: tool *results* (the bulk of the bytes) and
/// plain assistant prose are skipped by a substring prefilter, so a full sweep
/// of the projects tree stays in the low seconds even at ~600MB.
fn derive_file(path: &Path) -> Option<FileEntry> {
    let text = std::fs::read_to_string(path).ok()?;
    let session_id = path.file_stem()?.to_str()?.to_string();
    let mut cwd = String::new();
    let mut summary: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut first_prompt: Option<String> = None;
    let mut days: HashMap<String, DayWork> = HashMap::new();
    let mut res = DayResolver::new();
    // Files already seen in an earlier snapshot, so each is logged on the day it
    // was first touched rather than on every day after.
    let mut tracked: std::collections::HashSet<String> = std::collections::HashSet::new();

    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let is_user = line.contains("\"type\":\"user\"");
        let is_asst = line.contains("\"type\":\"assistant\"");
        let want = cwd.is_empty()
            || (is_user && !line.contains("\"tool_result\""))
            || (is_asst && line.contains("\"tool_use\""))
            || line.contains("\"type\":\"summary\"")
            || line.contains("\"type\":\"ai-title\"")
            // Only the snapshots that actually track something: the empty ones
            // are the majority and each is a big line to parse for nothing.
            || (line.contains("\"trackedFileBackups\"")
                && !line.contains("\"trackedFileBackups\":{}"));
        if !want {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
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
                continue;
            }
            Some("ai-title") if ai_title.is_none() => {
                if let Some(s) = v.get("aiTitle").and_then(|s| s.as_str()) {
                    if !s.trim().is_empty() {
                        ai_title = Some(s.to_string());
                    }
                }
                continue;
            }
            _ => {}
        }
        // Subagent chatter is the assistant talking to itself, not work you did.
        if v.get("isSidechain").and_then(|b| b.as_bool()) == Some(true) {
            continue;
        }
        let Some((date, ms)) = v
            .get("timestamp")
            .or_else(|| v.get("snapshot").and_then(|s| s.get("timestamp")))
            .and_then(|t| t.as_str())
            .and_then(|t| res.resolve(t))
        else {
            continue;
        };
        let day = days.entry(date).or_default();
        if day.start_ms == 0 || ms < day.start_ms {
            day.start_ms = ms;
        }
        if ms > day.end_ms {
            day.end_ms = ms;
        }
        if let Some(b) = v.get("gitBranch").and_then(|b| b.as_str()) {
            if !b.is_empty() {
                push_capped(&mut day.branches, b.to_string(), 6);
            }
        }

        // Claude Code snapshots every file it has modified so far in the session.
        // The keys added since the last snapshot are exactly what changed now —
        // a more honest list than the Edit/Write calls alone.
        if let Some(backups) = v
            .get("snapshot")
            .and_then(|s| s.get("trackedFileBackups"))
            .and_then(|b| b.as_object())
        {
            for key in backups.keys() {
                if tracked.insert(key.clone()) {
                    push_capped(&mut day.files, short_path(key, &cwd), MAX_FILES);
                }
            }
            continue;
        }

        if is_user {
            let txt = v
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(extract_text)
                .unwrap_or_default();
            if txt.trim().is_empty() || is_command_artifact(&txt) {
                continue;
            }
            let txt = unwrap_peer_message(&txt).unwrap_or(txt);
            day.turns += 1;
            scan_tickets(&txt, &mut day.tickets);
            let one_line = truncate(&txt, 220);
            if first_prompt.is_none() {
                first_prompt = Some(one_line.clone());
            }
            push_capped(&mut day.prompts, one_line, MAX_PROMPTS);
            continue;
        }

        // Assistant line with tool calls: the record of what was actually done.
        let Some(blocks) = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
        else {
            continue;
        };
        for b in blocks {
            if b.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
                continue;
            }
            let name = b.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let input = b.get("input");
            match name {
                "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
                    let p = input
                        .and_then(|i| i.get("file_path").or_else(|| i.get("notebook_path")))
                        .and_then(|p| p.as_str())
                        .unwrap_or("");
                    if !p.is_empty() {
                        push_capped(&mut day.files, short_path(p, &cwd), MAX_FILES);
                    }
                }
                "Bash" => {
                    let cmd = input
                        .and_then(|i| i.get("command"))
                        .and_then(|c| c.as_str())
                        .unwrap_or("");
                    if let Some(note) = notable_command(cmd) {
                        scan_tickets(&note, &mut day.tickets);
                        push_capped(&mut day.commands, note, MAX_COMMANDS);
                    }
                    // A heredoc'd `python3 - <<'PY' … open(p,'w')` edit never
                    // shows up as an Edit call, but the commit it leads to does,
                    // so nothing important is lost by ignoring the rest.
                }
                _ => {}
            }
        }
    }

    // Drop days that produced nothing you'd want listed (a session merely open,
    // or one that only emitted command artifacts).
    days.retain(|_, d| d.turns > 0 || !d.files.is_empty() || !d.commands.is_empty());
    if days.is_empty() {
        return None;
    }
    let title = summary.or(ai_title).or(first_prompt).map(|s| truncate(&s, 110));
    let meta = std::fs::metadata(path).ok();
    Some(FileEntry {
        mtime_ms: mtime_ms(path),
        size: meta.map(|m| m.len()).unwrap_or(0),
        session_id,
        cwd,
        title,
        days,
    })
}

/// Bring the cache in line with disk: re-derive only transcripts whose
/// (mtime, size) moved, drop entries for files that are gone.
fn refresh_index() -> Index {
    let mut guard = INDEX.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let loaded = index_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str::<Index>(&t).ok())
            .filter(|i| i.version == INDEX_VERSION)
            .unwrap_or_default();
        *guard = Some(Index {
            version: INDEX_VERSION,
            files: loaded.files,
        });
    }
    let index = guard.as_mut().expect("initialised above");

    let Some(root) = projects_dir() else {
        return Index {
            version: INDEX_VERSION,
            files: index.files.clone(),
        };
    };

    let mut seen: Vec<String> = Vec::new();
    let mut changed = false;
    for entry in WalkDir::new(&root)
        .max_depth(2)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let key = path.to_string_lossy().to_string();
        seen.push(key.clone());
        let mt = mtime_ms(path);
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if let Some(cached) = index.files.get(&key) {
            if cached.mtime_ms == mt && cached.size == size {
                continue; // untouched since we last read it
            }
        }
        changed = true;
        match derive_file(path) {
            Some(fe) => {
                index.files.insert(key, fe);
            }
            None => {
                // Nothing worth logging in it (a probe session, say) — remember
                // the stat anyway so we don't re-read it every refresh.
                index.files.insert(
                    key,
                    FileEntry {
                        mtime_ms: mt,
                        size,
                        session_id: String::new(),
                        cwd: String::new(),
                        title: None,
                        days: HashMap::new(),
                    },
                );
            }
        }
    }
    let before = index.files.len();
    index.files.retain(|k, _| seen.contains(k));
    if index.files.len() != before {
        changed = true;
    }

    if changed {
        if let (Some(p), Ok(json)) = (index_path(), serde_json::to_string(&*index)) {
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }
    Index {
        version: INDEX_VERSION,
        files: index.files.clone(),
    }
}

// ─── hand-written notes ─────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Default)]
struct Note {
    #[serde(default)]
    id: String,
    #[serde(default)]
    ts: u64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    session: String,
    #[serde(default)]
    link: String,
}

fn read_notes(date: &str) -> Vec<Note> {
    let Some(path) = day_path(date) else {
        return vec![];
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return vec![];
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Note>(l).ok())
        .filter(|n| !n.text.trim().is_empty())
        .collect()
}

// ─── what the UI gets ───────────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorklogEntry {
    pub id: String,
    /// "session" (derived) or "note" (written by hand).
    pub kind: String,
    /// The session's own title -- the fallback headline, and what it is called
    /// in the session list.
    pub headline: String,
    /// What actually happened, in a person's words. Written by the model over
    /// the whole day's record; None until the day has been summarized.
    pub summary: Option<String>,
    pub cwd: String,
    pub session_id: Option<String>,
    pub file_path: Option<String>,
    pub start_ms: u64,
    pub end_ms: u64,
    pub turns: u32,
    /// The expandable half.
    pub prompts: Vec<String>,
    pub files: Vec<String>,
    pub commands: Vec<String>,
    pub branches: Vec<String>,
    pub tickets: Vec<String>,
    pub detail: Option<String>,
    pub link: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorklogDay {
    pub date: String,
    pub entries: Vec<WorklogEntry>,
    pub sessions: usize,
    pub notes: usize,
    pub projects: usize,
    pub files_changed: usize,
    /// The day as a few bullets; empty until it has been summarized.
    pub day_summary: Vec<String>,
    /// False until the sentences have been written, so the UI can show the
    /// titles immediately and swap them out when the summary lands.
    pub summarized: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorklogDaySummary {
    pub date: String,
    pub sessions: usize,
    pub notes: usize,
    pub projects: usize,
}

/// One day's work: every session that ran that day plus any notes, in the order
/// things happened.
pub fn worklog_day(date: &str) -> WorklogDay {
    let index = refresh_index();
    let mut entries: Vec<WorklogEntry> = Vec::new();
    let mut projects: Vec<String> = Vec::new();
    let mut files_changed = 0usize;

    for (path, fe) in index.files.iter() {
        let Some(day) = fe.days.get(date) else {
            continue;
        };
        // Cockpit's own throwaway probes (the /usage fetch, the summarizer) are
        // deleted after each run, but an interrupted one must never be listed
        // as something you worked on.
        if fe.session_id == SUMMARY_PROBE_ID || fe.session_id == USAGE_PROBE_ID {
            continue;
        }
        if !projects.contains(&fe.cwd) {
            projects.push(fe.cwd.clone());
        }
        files_changed += day.files.len();
        // The session's own title (Claude's generated one, or the compaction
        // summary) is the readable one-liner; the day's first prompt only stands
        // in when a session never got one.
        let headline = fe
            .title
            .clone()
            .or_else(|| day.prompts.first().cloned())
            .unwrap_or_else(|| "(untitled session)".to_string());
        entries.push(WorklogEntry {
            id: format!("s:{}", fe.session_id),
            kind: "session".into(),
            headline: truncate(&headline, 140),
            summary: None,
            cwd: fe.cwd.clone(),
            session_id: Some(fe.session_id.clone()),
            file_path: Some(path.clone()),
            start_ms: day.start_ms,
            end_ms: day.end_ms,
            turns: day.turns,
            prompts: day.prompts.clone(),
            files: day.files.clone(),
            commands: day.commands.clone(),
            branches: day.branches.clone(),
            tickets: day.tickets.clone(),
            detail: None,
            link: None,
        });
    }

    let notes = read_notes(date);
    let note_count = notes.len();
    for n in notes {
        if !n.cwd.is_empty() && !projects.contains(&n.cwd) {
            projects.push(n.cwd.clone());
        }
        entries.push(WorklogEntry {
            id: if n.id.is_empty() {
                format!("n:{}", n.ts)
            } else {
                format!("n:{}", n.id)
            },
            kind: "note".into(),
            headline: n.text.clone(),
            summary: None,
            cwd: n.cwd.clone(),
            session_id: None,
            file_path: None,
            start_ms: n.ts,
            end_ms: n.ts,
            turns: 0,
            prompts: vec![],
            files: vec![],
            commands: vec![],
            branches: vec![],
            tickets: {
                let mut t = Vec::new();
                scan_tickets(&n.text, &mut t);
                scan_tickets(&n.detail, &mut t);
                t
            },
            detail: Some(n.detail).filter(|d| !d.trim().is_empty()),
            link: Some(n.link).filter(|l| !l.trim().is_empty()),
        });
    }

    entries.sort_by_key(|e| e.start_ms);
    let sessions = entries.iter().filter(|e| e.kind == "session").count();
    WorklogDay {
        date: date.to_string(),
        entries,
        sessions,
        notes: note_count,
        projects: projects.len(),
        files_changed,
        day_summary: Vec::new(),
        summarized: false,
    }
}

/// Every day that has anything in it, newest first — the day picker's list.
pub fn worklog_days(limit: usize) -> Vec<WorklogDaySummary> {
    let index = refresh_index();
    // date -> (session count, distinct cwds)
    let mut acc: HashMap<String, (usize, Vec<String>)> = HashMap::new();
    for fe in index.files.values() {
        for date in fe.days.keys() {
            let e = acc.entry(date.clone()).or_insert((0, Vec::new()));
            e.0 += 1;
            if !e.1.contains(&fe.cwd) {
                e.1.push(fe.cwd.clone());
            }
        }
    }
    let mut note_counts: HashMap<String, usize> = HashMap::new();
    if let Some(dir) = worklog_dir() {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.filter_map(|e| e.ok()) {
                let name = e.file_name().to_string_lossy().to_string();
                let Some(date) = name.strip_suffix(".jsonl") else {
                    continue;
                };
                let n = read_notes(date).len();
                if n > 0 {
                    note_counts.insert(date.to_string(), n);
                    acc.entry(date.to_string()).or_insert((0, Vec::new()));
                }
            }
        }
    }
    let mut out: Vec<WorklogDaySummary> = acc
        .into_iter()
        .map(|(date, (sessions, projects))| WorklogDaySummary {
            notes: *note_counts.get(&date).unwrap_or(&0),
            date,
            sessions,
            projects: projects.len(),
        })
        .collect();
    out.sort_by(|a, b| b.date.cmp(&a.date));
    out.truncate(limit.max(1));
    out
}

/// Append a hand-written note. Lands on the note's own local day, so a line
/// written at 00:30 doesn't quietly fall into yesterday.
pub fn worklog_add(
    text: &str,
    detail: Option<String>,
    kind: Option<String>,
    link: Option<String>,
    cwd: Option<String>,
) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("a note needs some text".into());
    }
    let now = chrono::Local::now();
    let date = now.format("%Y-%m-%d").to_string();
    let ts = now.timestamp_millis().max(0) as u64;
    let note = Note {
        id: format!("n{}-{}", ts, std::process::id()),
        ts,
        kind: kind.unwrap_or_else(|| "note".into()),
        text: text.to_string(),
        detail: detail.unwrap_or_default(),
        cwd: cwd.unwrap_or_default(),
        session: String::new(),
        link: link.unwrap_or_default(),
    };
    let path = day_path(&date).ok_or("no home directory")?;
    let line = serde_json::to_string(&note).map_err(|e| e.to_string())?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| e.to_string())?;
    writeln!(f, "{line}").map_err(|e| e.to_string())?;
    Ok(date)
}

/// Remove a note by id. Only notes can be deleted — a derived session entry is
/// a fact about the transcript, not a row we own.
pub fn worklog_delete(date: &str, id: &str) -> Result<(), String> {
    let id = id.strip_prefix("n:").unwrap_or(id);
    let path = day_path(date).ok_or("no home directory")?;
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter(|l| {
            serde_json::from_str::<Note>(l)
                .map(|n| n.id != id && format!("{}", n.ts) != id)
                .unwrap_or(true)
        })
        .collect();
    let mut body = kept.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    std::fs::write(&path, body).map_err(|e| e.to_string())
}

// ─── the one-line account of each session ───────────────────────────────────
//
// The derived record says what happened mechanically; it cannot say whether the
// day went well. "Churned on the cache rebuild, no fix yet but
// narrowing it down" is a judgment, and only a model can make it — so a single
// `claude -p` call reads the whole day's record at once and writes one sentence
// per session plus one for the day.
//
// One call per day viewed, cached by a hash of the record, so re-opening a
// finished day is free and a day that is still being worked on re-summarizes
// only when something actually changed (and at most once a minute).

/// Bumped whenever the shape of a written summary changes, so stale ones are
/// re-written rather than rendered wrong.
const SUMMARIES_VERSION: u32 = 2;

/// Throwaway session id for the summarizer, so its own transcript can be found
/// and deleted rather than showing up in the log as a session you "worked on".
const SUMMARY_PROBE_ID: &str = "c0c1c0c1-0000-4000-8000-000000000002";
/// The dashboard's `/usage` probe (see stats.rs), excluded for the same reason.
const USAGE_PROBE_ID: &str = "c0c1c0c1-0000-4000-8000-000000000001";

const SUMMARY_SYSTEM: &str = r#"You write a private daily work log for one developer. You will be given a machine-derived record of the Claude Code sessions they ran on one day: the session's own title, the prompts they sent, what landed (commits, pushes, PRs, deploys), files changed, branch and ticket keys.

For each session write ONE short sentence, past tense, plain language, in the register a person uses when someone asks what they worked on. Examples of the register:
  "solved the silent 502s on the orders endpoint and shipped a hotfix"
  "added a work-log panel to Cockpit"
  "sped up the report rebuild"
  "churned on the cache rebuild, no fix yet but narrowing it down"
  "reviewed and answered the comments on the APP-5902 PR"

Rules:
- Name the thing concretely: the ticket, the feature, the endpoint, the area of code.
- Say how it went. If commits, pushes, PRs or deploys are present, it landed -- say so. If there were many prompts and nothing landed, say it did not land and, only if the prompts show it, that it is getting closer.
- Start with a verb. No "the user", no "this session", no "worked on" as the only verb.
- Aim for under 90 characters. Never exceed 130.
- Use only what is in the record. Invent nothing. If a session did almost nothing, say that plainly.
- Plain ASCII only.

Also summarise the whole day as 2 to 5 bullets. A bullet is one THEME -- a ticket, a feature, an
area of the code -- not one session: merge every session that worked on the same thing into a single
bullet. Order them most significant first. Each bullet starts with a verb, says whether it landed,
stays under 100 characters, and has no trailing period.

Return ONLY a JSON object, no prose and no code fence:
{"day": ["...", "..."], "sessions": {"<the id in brackets>": "...", ...}}"#;

#[derive(Serialize, Deserialize, Default, Clone)]
struct DaySummary {
    /// Hash of the record the summary was written from; a different record
    /// means the day moved on and the sentences are stale.
    hash: u64,
    /// When it was written, so a day still being worked on isn't re-summarized
    /// on every refresh.
    at_ms: u64,
    /// The day as a handful of bullets, most significant first.
    day: Vec<String>,
    /// full session id -> its sentence
    sessions: HashMap<String, String>,
}

#[derive(Serialize, Deserialize, Default)]
struct Summaries {
    version: u32,
    days: HashMap<String, DaySummary>,
}

fn summaries_path() -> Option<PathBuf> {
    Some(worklog_dir()?.join("summaries.json"))
}

fn read_summaries() -> Summaries {
    summaries_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<Summaries>(&t).ok())
        .filter(|s| s.version == SUMMARIES_VERSION)
        .unwrap_or(Summaries {
            version: SUMMARIES_VERSION,
            days: HashMap::new(),
        })
}

fn write_summaries(s: &Summaries) {
    if let (Some(p), Ok(json)) = (summaries_path(), serde_json::to_string(s)) {
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

fn hash_of(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The day, written out for the model. Sessions are keyed by the first 8 chars
/// of their id — short enough that the model copies it back reliably, long
/// enough to be unique across a day's handful of sessions.
fn day_record(day: &WorklogDay) -> (String, HashMap<String, String>) {
    let mut out = String::new();
    let mut keys: HashMap<String, String> = HashMap::new();
    for e in &day.entries {
        let Some(sid) = e.session_id.as_deref() else {
            continue; // a hand-written note already says what it means
        };
        let short: String = sid.chars().take(8).collect();
        keys.insert(short.clone(), sid.to_string());
        let project = e.cwd.rsplit('/').next().unwrap_or("");
        out.push_str(&format!(
            "[{short}] project={project} title=\"{}\" turns={}\n",
            e.headline, e.turns
        ));
        for p in &e.prompts {
            out.push_str(&format!("  asked: {p}\n"));
        }
        for c in &e.commands {
            out.push_str(&format!("  landed: {c}\n"));
        }
        if !e.files.is_empty() {
            let files: Vec<&str> = e.files.iter().take(12).map(|s| s.as_str()).collect();
            out.push_str(&format!("  changed: {}\n", files.join(", ")));
        }
        if !e.branches.is_empty() {
            out.push_str(&format!("  branch: {}\n", e.branches.join(", ")));
        }
        if !e.tickets.is_empty() {
            out.push_str(&format!("  tickets: {}\n", e.tickets.join(", ")));
        }
        out.push('\n');
    }
    (out, keys)
}

/// Pull the JSON object out of the model's reply. It is asked for bare JSON,
/// but a stray code fence or lead-in shouldn't lose the whole day.
fn extract_json(text: &str) -> Option<serde_json::Value> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str(&text[start..=end]).ok()
}

/// Write the day's sentences, or reuse the cached ones. Blocking: it runs a
/// `claude -p` turn (~10s), so call it off the UI thread.
pub fn summarize_day(date: &str, force: bool) -> WorklogDay {
    let mut day = worklog_day(date);
    let (record, keys) = day_record(&day);
    if record.trim().is_empty() {
        return day;
    }
    let hash = hash_of(&record);

    let mut store = read_summaries();
    if let Some(cached) = store.days.get(date) {
        let fresh = cached.hash == hash;
        // A day still being worked on changes constantly; don't spend a turn on
        // every refresh just because a session wrote another line.
        let recent = now_ms().saturating_sub(cached.at_ms) < 60_000;
        if !force && (fresh || recent) {
            apply_summary(&mut day, cached);
            return day;
        }
    }

    let claude = crate::engine::resolve_claude();
    // Clear any leftover probe transcript first: reusing a live --session-id
    // errors, and a stale one would otherwise be listed as a session you ran.
    let projects_root = projects_dir();
    if let Some(root) = &projects_root {
        remove_probe(root);
    }
    let out = std::process::Command::new(&claude)
        .args([
            "-p",
            &record,
            "--system-prompt",
            SUMMARY_SYSTEM,
            "--model",
            "claude-opus-5",
            // A short judgment over a record that is already in the prompt --
            // there is nothing to reason hard about, and the panel is waiting.
            "--effort",
            "low",
            // It has everything it needs in the prompt; nothing here should be
            // reading the disk or the network.
            "--restricted",
            "--disallowedTools",
            "Read Glob Grep WebFetch WebSearch Task Agent Write Edit",
            "--output-format",
            "text",
            "--session-id",
            SUMMARY_PROBE_ID,
        ])
        .env("PATH", crate::engine::augmented_path())
        .stdin(std::process::Stdio::null())
        .output();
    if let Some(root) = &projects_root {
        remove_probe(root);
    }

    let Ok(out) = out else { return day };
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let Some(v) = extract_json(&text) else {
        return day; // model didn't answer in shape; the titles still stand
    };

    let mut fresh = DaySummary {
        hash,
        at_ms: now_ms(),
        day: match v.get("day") {
            // Asked for an array; accept a lone sentence rather than lose the day.
            Some(serde_json::Value::Array(a)) => a
                .iter()
                .filter_map(|x| x.as_str())
                .map(|x| x.trim().trim_end_matches('.').to_string())
                .filter(|x| !x.is_empty())
                .collect(),
            Some(serde_json::Value::String(t)) if !t.trim().is_empty() => {
                vec![t.trim().to_string()]
            }
            _ => Vec::new(),
        },
        sessions: HashMap::new(),
    };
    if let Some(map) = v.get("sessions").and_then(|s| s.as_object()) {
        for (short, line) in map {
            let Some(full) = keys.get(short.as_str()) else {
                continue; // a key we didn't hand it
            };
            if let Some(line) = line.as_str() {
                if !line.trim().is_empty() {
                    fresh.sessions.insert(full.clone(), line.trim().to_string());
                }
            }
        }
    }
    apply_summary(&mut day, &fresh);
    store.days.insert(date.to_string(), fresh);
    // A year of days is a few hundred KB; keep the most recent 400.
    if store.days.len() > 400 {
        let mut dates: Vec<String> = store.days.keys().cloned().collect();
        dates.sort();
        for d in dates.iter().take(store.days.len() - 400) {
            store.days.remove(d);
        }
    }
    write_summaries(&store);
    day
}

fn apply_summary(day: &mut WorklogDay, s: &DaySummary) {
    day.day_summary = s.day.clone();
    for e in day.entries.iter_mut() {
        if let Some(sid) = e.session_id.as_deref() {
            if let Some(line) = s.sessions.get(sid) {
                e.summary = Some(line.clone());
            }
        }
    }
    day.summarized = true;
}

/// Delete the summarizer's own transcript wherever claude wrote it. Matches the
/// fixed synthetic filename ONLY — never content — so it can never reach
/// another session.
fn remove_probe(root: &Path) {
    let fname = format!("{SUMMARY_PROBE_ID}.jsonl");
    for entry in WalkDir::new(root).max_depth(2).into_iter().filter_map(|e| e.ok()) {
        if entry.file_type().is_file() && entry.file_name().to_str() == Some(fname.as_str()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tickets_are_only_real_keys() {
        let mut t = Vec::new();
        scan_tickets("fix APP-5809 and OPS-42, not ABCDEFG-1 nor X-9 nor a-APP-1", &mut t);
        assert_eq!(t, vec!["APP-5809", "OPS-42"]);
    }

    #[test]
    fn commands_keep_only_what_is_worth_logging() {
        assert_eq!(
            notable_command("git commit -m \"Fix the parser\" --no-verify"),
            Some("commit: Fix the parser".into())
        );
        assert_eq!(
            notable_command("gh pr create --title 'Add worklog' --body x"),
            Some("opened PR: Add worklog".into())
        );
        assert_eq!(notable_command("ls -la && grep foo bar"), None);
    }

    #[test]
    fn paths_shorten_against_the_session_cwd() {
        assert_eq!(short_path("/a/b/src/x.rs", "/a/b"), "src/x.rs");
        assert_eq!(short_path("/q/r/s/t.rs", "/a/b"), "s/t.rs");
    }

    /// Not a test — writes a real day's sentences through the real CLI.
    /// `cargo test --release -- --ignored dump_summary --nocapture`
    #[test]
    #[ignore]
    fn dump_summary() {
        let t0 = std::time::Instant::now();
        let day = summarize_day(&today(), true);
        eprintln!("== {} ({:?})", day.date, t0.elapsed());
        for b in &day.day_summary {
            eprintln!("  - {b}");
        }
        eprintln!();
        for e in &day.entries {
            eprintln!("  {:<12} {}", e.cwd.rsplit('/').next().unwrap_or(""),
                e.summary.clone().unwrap_or_else(|| format!("[no summary] {}", e.headline)));
        }
    }

    /// Not a test — a way to eyeball a real day. `cargo test -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn dump_today() {
        let t0 = std::time::Instant::now();
        let day = worklog_day(&today());
        eprintln!(
            "== {} : {} sessions, {} notes, {} projects, {} file touches (indexed in {:?})",
            day.date,
            day.sessions,
            day.notes,
            day.projects,
            day.files_changed,
            t0.elapsed()
        );
        for e in &day.entries {
            eprintln!("\n[{}] {}", e.kind, e.headline);
            eprintln!("    cwd={} turns={} files={} cmds={} branches={:?} tickets={:?}",
                e.cwd, e.turns, e.files.len(), e.commands.len(), e.branches, e.tickets);
            for c in e.commands.iter().take(4) {
                eprintln!("    * {c}");
            }
        }
        let t1 = std::time::Instant::now();
        let days = worklog_days(10);
        eprintln!("\n== recent days (warm index in {:?})", t1.elapsed());
        for d in days {
            eprintln!("   {}  {} sessions  {} projects  {} notes", d.date, d.sessions, d.projects, d.notes);
        }
    }
}
