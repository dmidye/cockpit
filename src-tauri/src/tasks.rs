// Tasks: the sessions that make up one piece of work, and the PR each one is on.
//
// A task is a handover tree. A session hands its work to a new one with
// SendMessage, and the new session's first input is that message, marked as
// coming from a peer. The text that arrives is the text that was sent, so
// matching a session's first message against every SendMessage call names the
// session that started it. That still works after both have ended and the
// session registry has forgotten them. A session marked as a task root
// (`taskRoots` in tasks.json) starts a tree of its own: new work handed over
// is still a handover, so the message text cannot tell it from a part.
//
// What each session works on comes from the commands it ran: the PR it opened
// (`gh pr create` prints the URL), the PRs it edited, merged or commented on,
// the branches it made or pushed, and the PRs it only looked at. GitHub's state
// for those (open, merged, checks, review) is read by `pr_status`, separately,
// so the list never waits on the network.
//
// Nothing has to cooperate and no session spends a token. Transcripts only
// grow, so after the first read each poll reads only the lines written since.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use walkdir::WalkDir;

use crate::sessions::{
    extract_text, is_command_artifact, live_registry_entries, mtime_ms, projects_dir, truncate,
};
use crate::worklog::{scan_tickets, segments};

const DAY_MS: u64 = 86_400_000;
/// Transcripts untouched for longer than this are not read. Claude Code deletes
/// them after 30 days by default.
const WINDOW_MS: u64 = 30 * DAY_MS;
/// A task with no live session stays listed this long after its last activity.
const ENDED_MS: u64 = 3 * DAY_MS;
/// How much of a message identifies it: its start, whitespace collapsed. A
/// launcher is long and specific, so this never repeats by accident.
const KEY_CHARS: usize = 300;
/// A transcript is read in pieces this big, so a cold read of a 100MB one does
/// not hold all of it in memory.
const CHUNK: usize = 8 * 1024 * 1024;
/// At most this many PRs a session only looked at are listed for it.
const MAX_WATCHED: usize = 4;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_ms(ts: &str) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|d| d.timestamp_millis().max(0) as u64)
}

// --- what a transcript says --------------------------------------------------

/// How a session used a PR, weakest first. A PR it created or worked on is its
/// own; one it only looked at, it was watching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewed,
    Worked,
    Created,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrRef {
    /// "owner/name"
    pub repo: String,
    pub number: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchRef {
    /// "owner/name"
    pub repo: String,
    pub branch: String,
}

#[derive(Clone, Debug)]
struct PrUse {
    pr: PrRef,
    role: Role,
    ms: u64,
}

#[derive(Clone, Debug)]
struct BranchUse {
    branch: BranchRef,
    ms: u64,
}

/// The message that started a handed-over session.
#[derive(Clone, Debug, Default)]
struct Launcher {
    /// The sender's registry name, e.g. "api-server-bc".
    from_name: String,
    /// `message_key` of the body: what the sender's SendMessage call matches.
    key: String,
    first_line: String,
    /// The handover doc named on its `READ FIRST:` line.
    doc: Option<String>,
}

/// What one transcript says, as far as it has been read.
#[derive(Clone, Debug, Default)]
struct Facts {
    cwd: String,
    started_ms: u64,
    custom_title: Option<String>,
    ai_title: Option<String>,
    first_prompt: Option<String>,
    /// True once the first real input has been read, typed or from a peer.
    first_input_seen: bool,
    handover: Option<Launcher>,
    /// `message_key` of every message this session sent with SendMessage.
    sent: Vec<String>,
    prs: Vec<PrUse>,
    branches: Vec<BranchUse>,
}

/// A transcript read so far: where to pick up, and what spans lines.
#[derive(Default)]
struct Scan {
    /// Bytes read: everything up to the end of the last complete line.
    len: u64,
    facts: Facts,
    /// Ids of `gh pr create` calls whose output has not been read yet.
    creates: HashSet<String>,
}

static SCANS: OnceLock<Mutex<HashMap<PathBuf, Scan>>> = OnceLock::new();

/// Read what was added to a transcript since the last read. A file that got
/// shorter was rewritten, so it is read again from the start.
fn scan_file(path: &Path, scan: &mut Scan) {
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len < scan.len {
        *scan = Scan::default();
    }
    if len == scan.len || file.seek(SeekFrom::Start(scan.len)).is_err() {
        return;
    }
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; CHUNK.min((len - scan.len) as usize + 1)];
    loop {
        let n = match file.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        carry.extend_from_slice(&chunk[..n]);
        // Only complete lines: a running session can be mid-write.
        let Some(end) = carry.iter().rposition(|&b| b == b'\n') else {
            continue;
        };
        let text = String::from_utf8_lossy(&carry[..end]).into_owned();
        for line in text.lines() {
            scan_line(line, scan);
        }
        scan.len += end as u64 + 1;
        carry.drain(..=end);
    }
}

fn str_field(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn scan_line(line: &str, scan: &mut Scan) {
    if line.trim().is_empty() {
        return;
    }
    let title = line.contains("\"type\":\"ai-title\"") || line.contains("\"type\":\"custom-title\"");
    let user = line.contains("\"type\":\"user\"");
    let tool = line.contains("\"tool_use\"")
        && (line.contains("\"name\":\"SendMessage\"")
            || (line.contains("\"name\":\"Bash\"")
                && (line.contains("git ") || line.contains("gh ") || line.contains("gh-comment"))));
    let f = &scan.facts;
    let want = title
        || tool
        || f.cwd.is_empty()
        || f.started_ms == 0
        || (user && !f.first_input_seen)
        || (user && !scan.creates.is_empty() && line.contains("/pull/"));
    if !want {
        return;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    let ms = v.get("timestamp").and_then(|t| t.as_str()).and_then(parse_ms);
    {
        let f = &mut scan.facts;
        if f.cwd.is_empty() {
            if let Some(c) = str_field(&v, "cwd") {
                f.cwd = c;
            }
        }
        if f.started_ms == 0 {
            if let Some(ms) = ms {
                f.started_ms = ms;
            }
        }
    }
    let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or_default();
    match kind {
        // Claude Code writes these again and again as a session runs: the
        // newest wins.
        "ai-title" => {
            if let Some(t) = str_field(&v, "aiTitle") {
                scan.facts.ai_title = Some(t);
            }
            return;
        }
        // `/rename`, or `claude --name`.
        "custom-title" => {
            if let Some(t) = str_field(&v, "customTitle") {
                scan.facts.custom_title = Some(t);
            }
            return;
        }
        _ => {}
    }
    // Subagents talking to themselves are not the session's own work.
    if v.get("isSidechain").and_then(|b| b.as_bool()) == Some(true) {
        return;
    }
    let ms = ms.unwrap_or(scan.facts.started_ms);
    let content = v.get("message").and_then(|m| m.get("content"));
    match kind {
        "user" => user_line(&v, content, ms, scan),
        "assistant" => assistant_line(&v, content, ms, scan),
        _ => {}
    }
}

fn result_text(content: Option<&serde_json::Value>) -> String {
    match content {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn user_line(
    v: &serde_json::Value,
    content: Option<&serde_json::Value>,
    ms: u64,
    scan: &mut Scan,
) {
    let Some(content) = content else {
        return;
    };
    if let Some(blocks) = content.as_array() {
        let mut results = false;
        for b in blocks {
            if b.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
                continue;
            }
            results = true;
            // The output of a `gh pr create`: the URL of the PR it opened.
            let Some(id) = b.get("tool_use_id").and_then(|i| i.as_str()) else {
                continue;
            };
            if !scan.creates.remove(id) {
                continue;
            }
            for pr in prs_in(&result_text(b.get("content"))) {
                scan.facts.prs.push(PrUse {
                    pr,
                    role: Role::Created,
                    ms,
                });
            }
        }
        // A tool's output is never the session's first input.
        if results {
            return;
        }
    }
    if scan.facts.first_input_seen {
        return;
    }
    let text = extract_text(content).unwrap_or_default();
    if text.trim().is_empty() || is_command_artifact(&text) {
        return;
    }
    scan.facts.first_input_seen = true;
    let origin = v.get("origin");
    if origin.and_then(|o| o.get("kind")).and_then(|k| k.as_str()) == Some("peer") {
        let from = origin
            .and_then(|o| o.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or_default();
        scan.facts.handover = Some(launcher_of(peer_body(&text).unwrap_or(&text), from));
    } else {
        scan.facts.first_prompt = Some(truncate(&text, 120));
    }
}

fn assistant_line(
    v: &serde_json::Value,
    content: Option<&serde_json::Value>,
    ms: u64,
    scan: &mut Scan,
) {
    let Some(blocks) = content.and_then(|c| c.as_array()) else {
        return;
    };
    let cwd = str_field(v, "cwd").unwrap_or_else(|| scan.facts.cwd.clone());
    // The branch checked out in that cwd when the line was written.
    let branch = str_field(v, "gitBranch").filter(|b| b != "HEAD");
    for b in blocks {
        if b.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
            continue;
        }
        let input = b.get("input");
        match b.get("name").and_then(|n| n.as_str()) {
            Some("Bash") => {
                let Some(cmd) = input.and_then(|i| i.get("command")).and_then(|c| c.as_str())
                else {
                    continue;
                };
                if bash_uses(cmd, &cwd, branch.as_deref(), ms, &mut scan.facts) {
                    if let Some(id) = b.get("id").and_then(|i| i.as_str()) {
                        scan.creates.insert(id.to_string());
                    }
                }
            }
            Some("SendMessage") => {
                if let Some(m) = input.and_then(|i| i.get("message")).and_then(|m| m.as_str()) {
                    let key = message_key(m);
                    if !key.is_empty() && !scan.facts.sent.contains(&key) {
                        scan.facts.sent.push(key);
                    }
                }
            }
            _ => {}
        }
    }
}

// --- handover messages ---------------------------------------------------------

/// What identifies a message: its first KEY_CHARS characters, whitespace
/// collapsed, the way it was sent and the way it arrived alike.
fn message_key(text: &str) -> String {
    let text = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&");
    let mut out = String::new();
    let mut chars = 0;
    for word in text.split_whitespace() {
        if chars > 0 {
            out.push(' ');
            chars += 1;
        }
        for c in word.chars() {
            if chars >= KEY_CHARS {
                return out;
            }
            out.push(c);
            chars += 1;
        }
    }
    out
}

/// The body of a cross-session message as the receiver's transcript has it:
///   <cross-session-message from="..." from-name="...">BODY</cross-session-message>
fn peer_body(text: &str) -> Option<&str> {
    let start = text.find("<cross-session-message")?;
    let open_end = start + text[start..].find('>')? + 1;
    let body = &text[open_end..];
    Some(body.split("</cross-session-message>").next().unwrap_or(body))
}

fn launcher_of(body: &str, from_name: &str) -> Launcher {
    Launcher {
        from_name: from_name.to_string(),
        key: message_key(body),
        first_line: body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or_default()
            .to_string(),
        doc: read_first_path(body),
    }
}

/// The handover doc a launcher points at: `READ FIRST: <path>`.
fn read_first_path(body: &str) -> Option<String> {
    let at = body.find("READ FIRST:")? + "READ FIRST:".len();
    let raw = body[at..].split_whitespace().next()?;
    // Quotes and markup around it, and the sentence's own punctuation after it.
    let raw = raw
        .trim_start_matches(|c: char| "`\"'*([<".contains(c))
        .trim_end_matches(|c: char| "`\"'*)]>,;:.".contains(c));
    if raw.is_empty() {
        return None;
    }
    let home = dirs::home_dir().unwrap_or_default();
    Some(expand(&home, raw).to_string_lossy().into_owned())
}

/// A handover doc's first heading, without its "-- HANDOVER" tail:
/// "Search frontend (APP-6154) -- handover, 2026-11-13" -> "Search frontend (APP-6154)".
fn clean_heading(heading: &str) -> String {
    let h = heading.trim().trim_start_matches('#').trim();
    let seps = |c: char| c.is_whitespace() || "-:|,\u{2013}\u{2014}".contains(c);
    // ASCII lowercase keeps every byte offset where it was.
    let Some(at) = h.to_ascii_lowercase().rfind("handover") else {
        return h.to_string();
    };
    let before = h[..at].trim_end_matches(seps);
    if !before.is_empty() {
        return before.to_string();
    }
    // "Handover: build the X" -- the heading starts with the word.
    h[at + "handover".len()..].trim_start_matches(seps).to_string()
}

/// A launcher's first line, cut to its headline: what comes before the first
/// colon, sentence break or late comma outside brackets, with a leading
/// "Handover:" dropped.
fn headline(line: &str) -> String {
    let mut s = line.trim();
    if s.get(..9).is_some_and(|p| p.eq_ignore_ascii_case("handover:")) {
        s = s[9..].trim_start();
    }
    let b = s.as_bytes();
    let mut depth = 0i32;
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            _ => {}
        }
        if depth != 0 {
            continue;
        }
        let spaced = b.get(i + 1) == Some(&b' ');
        // Not in the first few words: "APP-6153: ..." is a prefix, not the end.
        let cut = match c {
            b':' | b'.' | b';' => spaced && i >= 16,
            b',' => spaced && i >= 40,
            b'-' => s[i..].starts_with("-- ") && i >= 16,
            _ => false,
        };
        if cut {
            return s[..i].trim_end().to_string();
        }
    }
    s.trim_end_matches('.').to_string()
}

/// First headings of handover docs, by path, with the mtime they were read at.
static DOC_TITLES: OnceLock<Mutex<HashMap<String, (u64, Option<String>)>>> = OnceLock::new();

fn doc_title(path: &str) -> Option<String> {
    let mtime = mtime_ms(Path::new(path));
    let mut cache = DOC_TITLES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((at, title)) = cache.get(path) {
        if *at == mtime {
            return title.clone();
        }
    }
    let mut head = String::new();
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(8 * 1024).read_to_string(&mut head);
    }
    let title = head
        .lines()
        .take(30)
        .find(|l| l.starts_with("# "))
        .map(clean_heading)
        .filter(|t| !t.is_empty());
    cache.insert(path.to_string(), (mtime, title.clone()));
    title
}

// --- what a command did --------------------------------------------------------

/// The words of a shell segment, with simple quoting: 'a b' and "a b" are one word.
fn words(seg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut quoted = false;
    for c in seg.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                quoted = true;
            }
            None if c.is_whitespace() => {
                if quoted || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    quoted = false;
                }
            }
            None => cur.push(c),
        }
    }
    if quoted || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The value after any of `flags`: `-b X`, `--repo X` or `--repo=X`.
fn value_after(args: &[String], flags: &[&str]) -> Option<String> {
    for (i, a) in args.iter().enumerate() {
        if flags.contains(&a.as_str()) {
            return args.get(i + 1).cloned();
        }
        for f in flags.iter().filter(|f| f.starts_with("--")) {
            if let Some(v) = a.strip_prefix(&format!("{f}=")) {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn expand(base: &Path, t: &str) -> PathBuf {
    let home = dirs::home_dir().unwrap_or_default();
    if t == "~" {
        return home;
    }
    if let Some(rest) = t.strip_prefix("~/") {
        return home.join(rest);
    }
    let p = Path::new(t);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Record what one Bash command did to PRs and branches. True when it opened a
/// PR, whose URL comes in the command's output.
fn bash_uses(cmd: &str, cwd: &str, cwd_branch: Option<&str>, ms: u64, f: &mut Facts) -> bool {
    let start = PathBuf::from(cwd);
    let mut dir = start.clone();
    let mut creates = false;
    for seg in segments(cmd) {
        let w = words(&seg);
        // Skip `FOO=bar` assignments and the wrappers in front of a program.
        let mut i = 0;
        while i < w.len() {
            let word = w[i].as_str();
            let assignment = word
                .split_once('=')
                .is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            if assignment || matches!(word, "sudo" | "time" | "command" | "env" | "exec" | "nohup") {
                i += 1;
            } else {
                break;
            }
        }
        let Some(prog) = w.get(i).map(String::as_str) else { continue };
        let prog = prog.rsplit('/').next().unwrap_or(prog);
        let args = &w[i + 1..];
        match prog {
            "cd" => {
                if let Some(t) = args.first().filter(|t| t.as_str() != "-") {
                    dir = expand(&dir, t);
                }
            }
            "git" => {
                let branch_here = if dir == start { cwd_branch } else { None };
                git_use(args, &dir, branch_here, ms, f);
            }
            "gh" => creates |= gh_use(args, &dir, ms, f),
            "gh-comment" => gh_comment_use(args, &dir, ms, f),
            _ => {}
        }
    }
    creates
}

fn git_use(args: &[String], dir: &Path, dir_branch: Option<&str>, ms: u64, f: &mut Facts) {
    let mut d = dir.to_path_buf();
    let mut branch_known = dir_branch.map(String::from);
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        match args[i].as_str() {
            "-C" => {
                if let Some(p) = args.get(i + 1) {
                    d = expand(&d, p);
                    branch_known = None;
                }
                i += 2;
            }
            "-c" | "--git-dir" | "--work-tree" | "--namespace" => i += 2,
            _ => i += 1,
        }
    }
    let Some(sub) = args.get(i) else { return };
    let rest = &args[i + 1..];
    let made = match sub.as_str() {
        "checkout" | "switch" => value_after(rest, &["-b", "-B", "-c", "-C"]),
        "worktree" if rest.first().map(String::as_str) == Some("add") => {
            value_after(&rest[1..], &["-b", "-B"])
        }
        "push" => {
            if rest
                .iter()
                .any(|a| matches!(a.as_str(), "--delete" | "-d" | "--tags" | "--mirror" | "--all"))
            {
                return;
            }
            // git push [<remote> [<refspec>]]: a refspec's destination is the branch.
            let positional: Vec<&String> = rest.iter().filter(|a| !a.starts_with('-')).collect();
            let named = positional.get(1).map(|spec| {
                let spec = spec.trim_start_matches('+');
                let dst = spec.rsplit(':').next().unwrap_or(spec);
                dst.strip_prefix("refs/heads/").unwrap_or(dst).to_string()
            });
            match named.filter(|b| !b.is_empty() && b != "HEAD") {
                Some(b) => Some(b),
                None => branch_known.or_else(|| head_branch(&d)),
            }
        }
        _ => None,
    };
    let Some(branch) = made.filter(|b| valid_branch(b)) else {
        return;
    };
    let Some(repo) = repo_of(&d) else { return };
    f.branches.push(BranchUse {
        branch: BranchRef { repo, branch },
        ms,
    });
}

/// `gh pr ...` and `gh api repos/O/N/pulls/N`. True for `gh pr create`.
fn gh_use(args: &[String], dir: &Path, ms: u64, f: &mut Facts) -> bool {
    let repo_flag = value_after(args, &["--repo", "-R"]).filter(|r| valid_repo(r));
    let mut push = |pr: PrRef, role: Role| f.prs.push(PrUse { pr, role, ms });
    match args.first().map(String::as_str) {
        Some("pr") => {
            let role = match args.get(1).map(String::as_str) {
                Some("create") => return true,
                Some("edit" | "ready" | "merge" | "comment" | "review" | "close" | "reopen" | "checkout") => {
                    Role::Worked
                }
                Some("view" | "diff" | "checks") => Role::Viewed,
                _ => return false,
            };
            // The PR: a number, #number or URL after the verb. With none, gh means
            // the current branch's PR, which the branch lookup finds instead.
            for a in args.iter().skip(2).filter(|a| !a.starts_with('-')) {
                if let Some(pr) = pr_from_url(a) {
                    push(pr, role);
                    return false;
                }
                if let Ok(number) = a.trim_start_matches('#').parse::<u64>() {
                    if let Some(repo) = repo_flag.clone().or_else(|| repo_of(dir)) {
                        push(PrRef { repo, number }, role);
                    }
                    return false;
                }
            }
            false
        }
        Some("api") => {
            let Some(path) = args.iter().skip(1).find(|a| !a.starts_with('-')) else {
                return false;
            };
            let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
            if parts.len() < 5 || parts[0] != "repos" || parts[3] != "pulls" {
                return false;
            }
            let Ok(number) = parts[4].split('?').next().unwrap_or("").parse::<u64>() else {
                return false;
            };
            let repo = if parts[1].starts_with('{') || parts[2].starts_with('{') {
                repo_of(dir)
            } else {
                Some(format!("{}/{}", parts[1], parts[2])).filter(|r| valid_repo(r))
            };
            let Some(repo) = repo else { return false };
            // A method other than GET, or fields without one (gh then POSTs), writes.
            let fields = args.iter().any(|a| {
                matches!(a.as_str(), "-f" | "-F" | "--field" | "--raw-field" | "--input")
            });
            let writes = match value_after(args, &["-X", "--method"]) {
                Some(m) => !m.eq_ignore_ascii_case("GET"),
                None => fields,
            };
            push(PrRef { repo, number }, if writes { Role::Worked } else { Role::Viewed });
            false
        }
        _ => false,
    }
}

/// `gh-comment reply <pr> ...` works on a PR; `list` and `mine` look at one.
fn gh_comment_use(args: &[String], dir: &Path, ms: u64, f: &mut Facts) {
    let role = match args.first().map(String::as_str) {
        Some("reply") => Role::Worked,
        Some("list" | "mine") => Role::Viewed,
        _ => return,
    };
    let Some(number) = args.get(1).and_then(|n| n.trim_start_matches('#').parse::<u64>().ok())
    else {
        return;
    };
    if let Some(repo) = repo_of(dir) {
        f.prs.push(PrUse {
            pr: PrRef { repo, number },
            role,
            ms,
        });
    }
}

fn valid_repo(r: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    matches!(r.split_once('/'), Some((o, n)) if ok(o) && ok(n))
}

fn valid_branch(b: &str) -> bool {
    !b.is_empty()
        && !b.starts_with('-')
        && b.len() <= 200
        && b.chars().all(|c| !c.is_whitespace() && !c.is_control())
}

/// The PR in a github.com URL: .../OWNER/NAME/pull/N[/files...].
fn pr_from_url(s: &str) -> Option<PrRef> {
    let at = s.find("github.com/")? + "github.com/".len();
    let mut parts = s[at..].splitn(4, '/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if parts.next()? != "pull" {
        return None;
    }
    let digits: String = parts.next()?.chars().take_while(|c| c.is_ascii_digit()).collect();
    let repo = format!("{owner}/{name}");
    if !valid_repo(&repo) {
        return None;
    }
    Some(PrRef {
        repo,
        number: digits.parse().ok()?,
    })
}

/// Every PR URL in a text, once each.
fn prs_in(text: &str) -> Vec<PrRef> {
    let mut out: Vec<PrRef> = Vec::new();
    let mut at = 0;
    while let Some(i) = text[at..].find("github.com/") {
        let start = at + i;
        if let Some(pr) = pr_from_url(&text[start..]) {
            if !out.contains(&pr) {
                out.push(pr);
            }
        }
        at = start + "github.com/".len();
    }
    out
}

// --- git, read from its files --------------------------------------------------

/// The git dir for a directory: `.git` itself, or where a worktree's `.git`
/// file points.
fn git_dir(dir: &Path) -> Option<PathBuf> {
    for a in dir.ancestors() {
        let dot = a.join(".git");
        if dot.is_dir() {
            return Some(dot);
        }
        if dot.is_file() {
            let text = std::fs::read_to_string(&dot).ok()?;
            let target = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
            return Some(expand(a, target));
        }
    }
    None
}

/// "owner/name" of the GitHub repo a directory is in, from its origin remote.
/// Read from git's own files rather than by running git: it runs per command.
fn repo_of(dir: &Path) -> Option<String> {
    static REPOS: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    let mut cache = REPOS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(r) = cache.get(dir) {
        return Some(r.clone());
    }
    let git = git_dir(dir)?;
    // A worktree keeps its config in the main repository's git dir.
    let common = std::fs::read_to_string(git.join("commondir"))
        .ok()
        .map(|c| expand(&git, c.trim()))
        .unwrap_or(git);
    let repo = origin_repo(&std::fs::read_to_string(common.join("config")).ok()?)?;
    // Only an answer is kept: a folder that has none now may get one later.
    cache.insert(dir.to_path_buf(), repo.clone());
    Some(repo)
}

/// The origin remote's GitHub repo in a git config file's text.
fn origin_repo(config: &str) -> Option<String> {
    let mut in_origin = false;
    for line in config.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_origin = l.replace(' ', "") == "[remote\"origin\"]";
            continue;
        }
        if !in_origin {
            continue;
        }
        if let Some(url) = l.strip_prefix("url").map(str::trim_start).and_then(|r| r.strip_prefix('=')) {
            let url = url.trim();
            let path = ["https://github.com/", "http://github.com/", "ssh://git@github.com/", "git@github.com:"]
                .iter()
                .find_map(|p| url.strip_prefix(p))?;
            let path = path.trim_end_matches('/');
            let path = path.strip_suffix(".git").unwrap_or(path);
            return Some(path.to_string()).filter(|r| valid_repo(r));
        }
    }
    None
}

/// The branch checked out in a directory right now.
fn head_branch(dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git_dir(dir)?.join("HEAD")).ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .map(String::from)
        .filter(|b| valid_branch(b))
}

// --- names the user gave -------------------------------------------------------

/// Names set in Cockpit: a task's title, a session's part. Rename a tab, or a
/// task on the board, and it lands here. `cockpit-tab --name` too.
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Names {
    #[serde(default)]
    task_titles: HashMap<String, String>,
    #[serde(default)]
    part_names: HashMap<String, String>,
    /// Sessions that start a task of their own although another session handed
    /// over to them: `cockpit-tab --new-task`, or "new task" on the board. A
    /// handover is how one session starts another, so the launcher alone cannot
    /// say whether the new session works on the same thing.
    #[serde(default)]
    task_roots: std::collections::BTreeSet<String>,
}

fn names_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("cockpit").join("tasks.json"))
}

fn read_names() -> Names {
    names_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

static NAMES_WRITE: Mutex<()> = Mutex::new(());

fn edit_names(change: impl FnOnce(&mut Names)) -> Result<(), String> {
    let _guard = NAMES_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let path = names_path().ok_or("no home directory")?;
    let mut names = read_names();
    change(&mut names);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.part");
    let text = serde_json::to_string_pretty(&names).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

fn set_or_clear(map: &mut HashMap<String, String>, key: &str, value: &str) {
    let v = value.trim();
    if v.is_empty() {
        map.remove(key);
    } else {
        map.insert(key.to_string(), v.to_string());
    }
}

/// An empty title goes back to the one derived from the root session.
pub fn set_task_title(task_id: &str, title: &str) -> Result<(), String> {
    edit_names(|n| set_or_clear(&mut n.task_titles, task_id, title))
}

/// An empty name goes back to the one derived from the session.
pub fn set_part_name(session_id: &str, name: &str) -> Result<(), String> {
    edit_names(|n| set_or_clear(&mut n.part_names, session_id, name))
}

/// `true`: the session and the ones it handed over to become a task of their
/// own. `false`: it goes back into the task of the session that handed over to it.
pub fn set_task_root(session_id: &str, root: bool) -> Result<(), String> {
    edit_names(|n| {
        if root {
            n.task_roots.insert(session_id.to_string());
        } else {
            n.task_roots.remove(session_id);
        }
    })
}

// --- tasks ---------------------------------------------------------------------

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MemberPr {
    pub repo: String,
    pub number: u64,
    pub role: Role,
    pub url: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub session_id: String,
    /// The session that handed over to this one. None: the task's root.
    pub parent_id: Option<String>,
    /// The session that handed over to this one, when this one was made the
    /// root of a task of its own instead. The board offers to put it back.
    pub split_from: Option<String>,
    /// What this session does in the task.
    pub part: String,
    pub cwd: String,
    pub file_path: String,
    /// The handover doc its launcher pointed at.
    pub doc: Option<String>,
    /// The sender's registry name when it handed over, e.g. "api-server-bc".
    pub from_name: Option<String>,
    pub started_ms: u64,
    pub last_activity_ms: u64,
    /// The registry's status while it runs ("busy", "idle", ...). None: ended.
    pub status: Option<String>,
    pub name: Option<String>,
    pub pid: Option<u64>,
    /// The Cockpit tab running it, set by the command that knows the tabs.
    pub pane_id: Option<String>,
    /// Its own PRs first, newest first, then the ones it only looked at.
    pub prs: Vec<MemberPr>,
    /// The newest branch it made or pushed: its PR, if it has none of its own.
    pub branch: Option<BranchRef>,
    pub tickets: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    /// The root session's id.
    pub id: String,
    pub title: String,
    pub started_ms: u64,
    pub last_activity_ms: u64,
    /// How many of its sessions are running.
    pub live: usize,
    pub tickets: Vec<String>,
    /// In the order they started.
    pub members: Vec<Member>,
}

struct LiveInfo {
    pid: u64,
    name: String,
    status: String,
}

/// One transcript, as `build_tasks` takes it.
struct Transcript<'a> {
    session_id: &'a str,
    path: &'a Path,
    facts: &'a Facts,
    mtime_ms: u64,
}

/// Every task with a running session, and the ones that ended in the last few
/// days. Blocking: the first call reads a month of transcripts.
pub fn list_tasks() -> Vec<Task> {
    let Some(root) = projects_dir() else {
        return vec![];
    };
    let now = now_ms();
    let mut live: HashMap<String, LiveInfo> = HashMap::new();
    for v in live_registry_entries() {
        let (Some(sid), Some(pid)) = (
            v.get("sessionId").and_then(|s| s.as_str()),
            v.get("pid").and_then(|p| p.as_u64()),
        ) else {
            continue;
        };
        let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
        live.insert(sid.to_string(), LiveInfo { pid, name: text("name"), status: text("status") });
    }

    let mut files: Vec<(String, PathBuf, u64)> = Vec::new();
    for entry in WalkDir::new(&root).min_depth(2).max_depth(2).into_iter().flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(sid) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let mtime = mtime_ms(path);
        if now.saturating_sub(mtime) <= WINDOW_MS || live.contains_key(sid) {
            files.push((sid.to_string(), path.to_path_buf(), mtime));
        }
    }

    let mut scans = SCANS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let keep: HashSet<&PathBuf> = files.iter().map(|(_, p, _)| p).collect();
    scans.retain(|p, _| keep.contains(p));
    for (_, path, _) in &files {
        scan_file(path, scans.entry(path.clone()).or_default());
    }
    let reads: Vec<Transcript> = files
        .iter()
        .filter_map(|(sid, path, mtime)| {
            Some(Transcript {
                session_id: sid,
                path,
                facts: &scans.get(path)?.facts,
                mtime_ms: *mtime,
            })
        })
        .collect();
    build_tasks(&reads, &live, &read_names(), now, doc_title)
}

fn build_tasks(
    reads: &[Transcript],
    live: &HashMap<String, LiveInfo>,
    names: &Names,
    now: u64,
    doc_title: impl Fn(&str) -> Option<String>,
) -> Vec<Task> {
    // Who sent each message, then who started each handed-over session.
    let mut sender: HashMap<&str, &str> = HashMap::new();
    for r in reads {
        for key in &r.facts.sent {
            sender.entry(key.as_str()).or_insert(r.session_id);
        }
    }
    // A session marked as a task root keeps its sender only as `split_from`.
    let mut parent: HashMap<&str, &str> = HashMap::new();
    let mut split_from: HashMap<&str, &str> = HashMap::new();
    for r in reads {
        if let Some(l) = &r.facts.handover {
            if let Some(p) = sender.get(l.key.as_str()).filter(|p| **p != r.session_id) {
                if names.task_roots.contains(r.session_id) {
                    split_from.insert(r.session_id, p);
                } else {
                    parent.insert(r.session_id, p);
                }
            }
        }
    }
    let root_of = |sid: &str| -> String {
        let mut cur = sid;
        let mut seen = HashSet::new();
        while let Some(p) = parent.get(cur) {
            if !seen.insert(cur) {
                break; // a loop can't happen, but must not hang if it does
            }
            cur = p;
        }
        cur.to_string()
    };
    let by_id: HashMap<&str, &Transcript> = reads.iter().map(|r| (r.session_id, r)).collect();
    let mut groups: HashMap<String, Vec<&Transcript>> = HashMap::new();
    for r in reads {
        groups.entry(root_of(r.session_id)).or_default().push(r);
    }

    let mut tasks: Vec<Task> = groups
        .into_iter()
        .filter_map(|(root_id, mut group)| {
            group.sort_by_key(|r| (r.facts.started_ms, r.session_id));
            // A doc that several sessions were handed is the task's, not any one
            // part's: its heading would give them all the same name.
            let mut doc_uses: HashMap<&str, usize> = HashMap::new();
            for r in &group {
                if let Some(d) = r.facts.handover.as_ref().and_then(|l| l.doc.as_deref()) {
                    *doc_uses.entry(d).or_default() += 1;
                }
            }
            let shared: HashSet<&str> =
                doc_uses.into_iter().filter(|(_, n)| *n > 1).map(|(d, _)| d).collect();
            let members: Vec<Member> = group
                .iter()
                .map(|r| {
                    let from = parent.get(r.session_id).copied();
                    let mut m = member_of(r, from, live, names, &shared, &doc_title);
                    m.split_from = split_from.get(r.session_id).map(|s| s.to_string());
                    m
                })
                .collect();
            let live_count = members.iter().filter(|m| m.status.is_some()).count();
            let last = members.iter().map(|m| m.last_activity_ms).max().unwrap_or(0);
            let keep = live_count > 0 || (members.len() > 1 && now.saturating_sub(last) <= ENDED_MS);
            if !keep {
                return None;
            }
            let root = by_id.get(root_id.as_str())?;
            let title = names
                .task_titles
                .get(&root_id)
                .cloned()
                .or_else(|| root.facts.custom_title.clone())
                .or_else(|| root.facts.ai_title.clone())
                .or_else(|| root.facts.first_prompt.clone())
                .map(|t| truncate(&t, 90))
                .unwrap_or_else(|| members[0].part.clone());
            let mut tickets: Vec<String> = Vec::new();
            for m in &members {
                for t in &m.tickets {
                    if !tickets.contains(t) && tickets.len() < 10 {
                        tickets.push(t.clone());
                    }
                }
            }
            Some(Task {
                started_ms: members.iter().map(|m| m.started_ms).filter(|&s| s > 0).min().unwrap_or(0),
                id: root_id,
                title,
                last_activity_ms: last,
                live: live_count,
                tickets,
                members,
            })
        })
        .collect();
    // Running tasks first, then by when each began. Not by recency: a task would
    // jump around the board every time one of its sessions wrote a line.
    tasks.sort_by(|a, b| {
        (a.live == 0)
            .cmp(&(b.live == 0))
            .then(a.started_ms.cmp(&b.started_ms))
            .then(a.id.cmp(&b.id))
    });
    tasks
}

fn member_of(
    r: &Transcript,
    parent: Option<&str>,
    live: &HashMap<String, LiveInfo>,
    names: &Names,
    shared_docs: &HashSet<&str>,
    doc_title: &impl Fn(&str) -> Option<String>,
) -> Member {
    let f = r.facts;
    let l = f.handover.as_ref();
    let part = names
        .part_names
        .get(r.session_id)
        .cloned()
        .or_else(|| f.custom_title.clone())
        .or_else(|| {
            l.and_then(|l| l.doc.as_deref())
                .filter(|d| !shared_docs.contains(d))
                .and_then(doc_title)
        })
        .or_else(|| l.map(|l| headline(&l.first_line)).filter(|h| !h.is_empty()))
        .or_else(|| f.ai_title.clone())
        .or_else(|| f.first_prompt.clone())
        .map(|t| truncate(&t, 80))
        .unwrap_or_else(|| "(untitled session)".to_string());

    // Each PR once, at its strongest use and its latest time.
    let mut uses: Vec<(PrRef, Role, u64)> = Vec::new();
    for u in &f.prs {
        match uses.iter_mut().find(|(p, _, _)| *p == u.pr) {
            Some(e) => {
                e.1 = e.1.max(u.role);
                e.2 = e.2.max(u.ms);
            }
            None => uses.push((u.pr.clone(), u.role, u.ms)),
        }
    }
    // Its own PRs, newest first: the one it is on now leads. Then what it watched.
    uses.sort_by(|a, b| {
        (b.1 != Role::Viewed)
            .cmp(&(a.1 != Role::Viewed))
            .then(b.2.cmp(&a.2))
    });
    let mut watched = 0;
    let prs = uses
        .into_iter()
        .filter(|(_, role, _)| {
            if *role == Role::Viewed {
                watched += 1;
                watched <= MAX_WATCHED
            } else {
                true
            }
        })
        .map(|(p, role, _)| MemberPr {
            url: format!("https://github.com/{}/pull/{}", p.repo, p.number),
            repo: p.repo,
            number: p.number,
            role,
        })
        .collect();
    let branch = f.branches.iter().max_by_key(|b| b.ms).map(|b| b.branch.clone());

    let mut tickets = Vec::new();
    if let Some(l) = l {
        scan_tickets(&l.first_line, &mut tickets);
    }
    if let Some(p) = &f.first_prompt {
        scan_tickets(p, &mut tickets);
    }
    scan_tickets(&part, &mut tickets);
    for b in &f.branches {
        scan_tickets(&b.branch.branch, &mut tickets);
    }

    let running = live.get(r.session_id);
    Member {
        session_id: r.session_id.to_string(),
        parent_id: parent.map(String::from),
        split_from: None,
        part,
        cwd: f.cwd.clone(),
        file_path: r.path.to_string_lossy().into_owned(),
        doc: l.and_then(|l| l.doc.clone()),
        from_name: l.map(|l| l.from_name.clone()).filter(|n| !n.is_empty()),
        started_ms: f.started_ms,
        last_activity_ms: r.mtime_ms,
        status: running.map(|x| x.status.clone()),
        name: running.map(|x| x.name.clone()),
        pid: running.map(|x| x.pid),
        pane_id: None,
        prs,
        branch,
        tickets,
    }
}

// --- GitHub's side -------------------------------------------------------------

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PrInfo {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    /// "open", "merged" or "closed".
    pub state: String,
    pub draft: bool,
    /// "approved", "changes_requested", "review_required", or None.
    pub review: Option<String>,
    /// The head commit's checks: "success", "failure", "pending", "error", or None.
    pub checks: Option<String>,
    pub head: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BranchPr {
    pub repo: String,
    pub branch: String,
    /// The newest PR from that branch, if one was ever opened.
    pub pr: Option<PrInfo>,
}

#[derive(Serialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PrStatus {
    pub prs: Vec<PrInfo>,
    pub branches: Vec<BranchPr>,
    /// Why the last fetch failed, when it did. What was cached still comes back.
    pub error: Option<String>,
}

fn pr_key(p: &PrRef) -> String {
    format!("{}#{}", p.repo, p.number)
}

fn branch_key(b: &BranchRef) -> String {
    format!("{}@{}", b.repo, b.branch)
}

/// GitHub's answers, by key, with when they were fetched.
static GH_CACHE: OnceLock<Mutex<HashMap<String, (u64, Option<PrInfo>)>>> = OnceLock::new();

/// How long an answer stands: an open PR changes by the minute, a merged one not
/// at all, and a branch with no PR may get one.
fn ttl_ms(info: &Option<PrInfo>) -> u64 {
    match info {
        Some(p) if p.state == "open" => 90_000,
        Some(_) => 30 * 60_000,
        None => 3 * 60_000,
    }
}

/// GitHub's state for these PRs, and the PR opened from each branch. One
/// GraphQL request covers everything not cached (everything, with `force`),
/// through the `gh` login.
pub fn pr_status(prs: Vec<PrRef>, branches: Vec<BranchRef>, force: bool) -> PrStatus {
    let prs: Vec<PrRef> = prs.into_iter().filter(|p| valid_repo(&p.repo)).collect();
    let branches: Vec<BranchRef> = branches
        .into_iter()
        .filter(|b| valid_repo(&b.repo) && valid_branch(&b.branch))
        .collect();
    let now = now_ms();
    let mut cache = GH_CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let stale = |key: &str| {
        force
            || cache
                .get(key)
                .is_none_or(|(at, info)| now.saturating_sub(*at) >= ttl_ms(info))
    };
    let want_prs: Vec<PrRef> = prs.iter().filter(|p| stale(&pr_key(p))).take(40).cloned().collect();
    let want_branches: Vec<BranchRef> = branches
        .iter()
        .filter(|b| stale(&branch_key(b)))
        .take(20)
        .cloned()
        .collect();

    let mut error = None;
    if !want_prs.is_empty() || !want_branches.is_empty() {
        let (query, vars) = graphql_request(&want_prs, &want_branches);
        match run_gh_graphql(&query, &vars) {
            Ok(data) => {
                let found = read_graphql(&data, &want_prs, &want_branches);
                for (key, info) in found {
                    cache.insert(key, (now, info));
                }
            }
            Err(e) => error = Some(e),
        }
    }
    PrStatus {
        prs: prs
            .iter()
            .filter_map(|p| cache.get(&pr_key(p)).and_then(|(_, i)| i.clone()))
            .collect(),
        branches: branches
            .iter()
            .filter(|b| cache.contains_key(&branch_key(b)))
            .map(|b| BranchPr {
                repo: b.repo.clone(),
                branch: b.branch.clone(),
                pr: cache.get(&branch_key(b)).and_then(|(_, i)| i.clone()),
            })
            .collect(),
        error,
    }
}

const PR_FIELDS: &str = "fragment F on PullRequest { number title url state isDraft \
    reviewDecision headRefName commits(last: 1) { nodes { commit { statusCheckRollup { state } } } } }";

/// One query, every value a variable: names from transcripts never become query
/// text. Returns the query and gh's `-f` / `-F` arguments.
fn graphql_request(prs: &[PrRef], branches: &[BranchRef]) -> (String, Vec<String>) {
    let mut decl: Vec<String> = Vec::new();
    let mut body = String::new();
    let mut vars: Vec<String> = Vec::new();
    for (i, p) in prs.iter().enumerate() {
        let (owner, name) = p.repo.split_once('/').unwrap_or_default();
        decl.push(format!("$o{i}: String!, $n{i}: String!, $x{i}: Int!"));
        body.push_str(&format!(
            "  p{i}: repository(owner: $o{i}, name: $n{i}) {{ pullRequest(number: $x{i}) {{ ...F }} }}\n"
        ));
        vars.extend([
            "-f".into(),
            format!("o{i}={owner}"),
            "-f".into(),
            format!("n{i}={name}"),
            "-F".into(),
            format!("x{i}={}", p.number),
        ]);
    }
    for (i, b) in branches.iter().enumerate() {
        let (owner, name) = b.repo.split_once('/').unwrap_or_default();
        decl.push(format!("$bo{i}: String!, $bn{i}: String!, $bh{i}: String!"));
        body.push_str(&format!(
            "  b{i}: repository(owner: $bo{i}, name: $bn{i}) {{ pullRequests(headRefName: $bh{i}, first: 1, \
             orderBy: {{field: CREATED_AT, direction: DESC}}) {{ nodes {{ ...F }} }} }}\n"
        ));
        vars.extend([
            "-f".into(),
            format!("bo{i}={owner}"),
            "-f".into(),
            format!("bn{i}={name}"),
            "-f".into(),
            format!("bh{i}={}", b.branch),
        ]);
    }
    let query = format!("query({}) {{\n{body}}}\n{PR_FIELDS}", decl.join(", "));
    (query, vars)
}

fn gh_binary() -> PathBuf {
    ["/usr/local/bin/gh", "/opt/homebrew/bin/gh"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("gh"))
}

/// Run `gh api graphql`, giving up after 25s. Returns the response's JSON.
fn run_gh_graphql(query: &str, vars: &[String]) -> Result<serde_json::Value, String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(gh_binary())
        .arg("api")
        .arg("graphql")
        .arg("-f")
        .arg(format!("query={query}"))
        .args(vars)
        .env("PATH", crate::engine::augmented_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run gh: {e}"))?;
    // Read both pipes on threads, so a big answer can't fill one and stall gh.
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let read_out = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_string(&mut s);
        }
        s
    });
    let read_err = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("gh took longer than 25s".into());
            }
        }
    };
    let stdout = read_out.join().unwrap_or_default();
    let stderr = read_err.join().unwrap_or_default();
    // With some PRs not found gh exits non-zero but still prints what it found.
    match serde_json::from_str::<serde_json::Value>(&stdout) {
        Ok(v) if v.get("data").is_some_and(|d| !d.is_null()) => Ok(v),
        _ if !status.success() => Err(truncate(stderr.trim(), 200)),
        _ => Err("gh returned no data".into()),
    }
}

fn pr_info(repo: &str, v: &serde_json::Value) -> Option<PrInfo> {
    let lower = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(|s| s.to_ascii_lowercase())
    };
    Some(PrInfo {
        repo: repo.to_string(),
        number: v.get("number")?.as_u64()?,
        title: v.get("title").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
        url: v.get("url").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
        state: lower("state")?,
        draft: v.get("isDraft").and_then(|d| d.as_bool()).unwrap_or(false),
        review: lower("reviewDecision"),
        checks: v
            .pointer("/commits/nodes/0/commit/statusCheckRollup/state")
            .and_then(|s| s.as_str())
            .map(|s| s.to_ascii_lowercase()),
        head: v.get("headRefName").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
    })
}

/// Each asked-for key with what GitHub said: None for a PR it doesn't know, or
/// a branch nobody opened a PR from. A key whose repository errored is left out,
/// so it is asked again next time.
fn read_graphql(
    response: &serde_json::Value,
    prs: &[PrRef],
    branches: &[BranchRef],
) -> Vec<(String, Option<PrInfo>)> {
    let data = &response["data"];
    let mut out = Vec::new();
    for (i, p) in prs.iter().enumerate() {
        let repo = &data[format!("p{i}")];
        if repo.is_null() {
            continue;
        }
        out.push((pr_key(p), pr_info(&p.repo, &repo["pullRequest"])));
    }
    for (i, b) in branches.iter().enumerate() {
        let repo = &data[format!("b{i}")];
        if repo.is_null() {
            continue;
        }
        out.push((branch_key(b), pr_info(&b.repo, &repo["pullRequests"]["nodes"][0])));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cockpit-tasks-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A git repo whose origin is `repo`, at `dir`.
    fn fake_repo(dir: &Path, repo: &str) {
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join(".git/config"),
            format!("[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://github.com/{repo}.git\n"),
        )
        .unwrap();
        fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    fn facts_of(lines: &[serde_json::Value]) -> Facts {
        let mut scan = Scan::default();
        for l in lines {
            scan_line(&l.to_string(), &mut scan);
        }
        scan.facts
    }

    fn bash(id: &str, cwd: &str, cmd: &str) -> serde_json::Value {
        json!({"type": "assistant", "cwd": cwd, "timestamp": "2026-11-14T16:26:00.000Z",
               "message": {"content": [{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": cmd}}]}})
    }

    fn result(id: &str, text: &str) -> serde_json::Value {
        json!({"type": "user", "timestamp": "2026-11-14T16:26:05.000Z",
               "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": text}]}})
    }

    fn typed(text: &str) -> serde_json::Value {
        json!({"type": "user", "cwd": "/r", "timestamp": "2026-11-14T10:00:00.000Z", "message": {"content": text}})
    }

    fn peer(from: &str, body: &str) -> serde_json::Value {
        let text = format!(
            "Another Claude session sent a message:\n<cross-session-message from=\"uds:/x\" from-name=\"{from}\">{body}</cross-session-message>"
        );
        json!({"type": "user", "cwd": "/r", "timestamp": "2026-11-14T11:00:00.000Z",
               "origin": {"kind": "peer", "name": from}, "message": {"content": text}})
    }

    fn send(to: &str, body: &str) -> serde_json::Value {
        json!({"type": "assistant", "timestamp": "2026-11-14T10:30:00.000Z",
               "message": {"content": [{"type": "tool_use", "id": "s1", "name": "SendMessage",
                                        "input": {"to": to, "message": body}}]}})
    }

    #[test]
    fn a_launcher_finds_the_session_that_sent_it() {
        let body = "Run Search's smoke test on staging (APP-6153): load the sample data.\nREAD FIRST: ~/.claude/handovers/api-server/search-smoke-HANDOVER.md\n\nDo it.";
        let sender = facts_of(&[typed("Fix the importer"), send("api-server-4b", body)]);
        let receiver = facts_of(&[peer("api-server-bc", body)]);
        let other = facts_of(&[typed("Something else entirely")]);
        let reads = [
            Transcript { session_id: "a", path: Path::new("/p/a.jsonl"), facts: &sender, mtime_ms: 1 },
            Transcript { session_id: "b", path: Path::new("/p/b.jsonl"), facts: &receiver, mtime_ms: 2 },
            Transcript { session_id: "c", path: Path::new("/p/c.jsonl"), facts: &other, mtime_ms: 3 },
        ];
        let live: HashMap<String, LiveInfo> = [(
            "b".to_string(),
            LiveInfo { pid: 7, name: "api-server-4b".into(), status: "idle".into() },
        )]
        .into();
        let tasks = build_tasks(&reads, &live, &Names::default(), 10, |_| {
            Some("Search smoke test on staging (APP-6153)".to_string())
        });
        assert_eq!(tasks.len(), 1, "c ended and stood alone, so it is not listed");
        let t = &tasks[0];
        assert_eq!(t.id, "a");
        assert_eq!(t.title, "Fix the importer");
        assert_eq!(t.live, 1);
        let ids: Vec<&str> = t.members.iter().map(|m| m.session_id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        let b = &t.members[1];
        assert_eq!(b.parent_id.as_deref(), Some("a"));
        assert_eq!(b.part, "Search smoke test on staging (APP-6153)");
        assert_eq!(b.from_name.as_deref(), Some("api-server-bc"));
        assert_eq!(b.status.as_deref(), Some("idle"));
        assert!(b.doc.as_deref().unwrap().ends_with("/.claude/handovers/api-server/search-smoke-HANDOVER.md"));
        assert!(t.tickets.contains(&"APP-6153".to_string()));
    }

    #[test]
    fn a_doc_handed_to_several_sessions_names_none_of_them() {
        let doc = "READ FIRST: /h/base-mvp-HANDOVER.md";
        let (one, two) = (format!("Take over the data-service PR (APP-6152): rebase it.\n{doc}"),
                          format!("Plan the Search MVP on the merged code: plan only.\n{doc}"));
        let root = facts_of(&[typed("Search in the API"), send("x-1", &one), send("x-2", &two)]);
        let (a, b) = (facts_of(&[peer("r-1", &one)]), facts_of(&[peer("r-1", &two)]));
        let reads = [
            Transcript { session_id: "r", path: Path::new("/p/r.jsonl"), facts: &root, mtime_ms: 1 },
            Transcript { session_id: "a", path: Path::new("/p/a.jsonl"), facts: &a, mtime_ms: 2 },
            Transcript { session_id: "b", path: Path::new("/p/b.jsonl"), facts: &b, mtime_ms: 3 },
        ];
        let live: HashMap<String, LiveInfo> =
            [("a".to_string(), LiveInfo { pid: 1, name: "x-1".into(), status: "busy".into() })].into();
        let tasks = build_tasks(&reads, &live, &Names::default(), 10, |_| Some("Search MVP".into()));
        let parts: Vec<&str> = tasks[0].members.iter().map(|m| m.part.as_str()).collect();
        assert_eq!(parts, ["Search in the API", "Take over the data-service PR (APP-6152)", "Plan the Search MVP on the merged code"]);
    }

    #[test]
    fn a_peer_message_after_typing_is_not_a_handover() {
        let f = facts_of(&[typed("Start the work"), peer("x-1", "Status: PR is up")]);
        assert!(f.handover.is_none());
        assert_eq!(f.first_prompt.as_deref(), Some("Start the work"));
    }

    #[test]
    fn names_set_in_cockpit_win() {
        let body = "Build the frontend (APP-6154): start in a new worktree.";
        let sender = facts_of(&[typed("Search in the API"), send("fe-1", body)]);
        let receiver = facts_of(&[peer("core-1", body)]);
        let reads = [
            Transcript { session_id: "a", path: Path::new("/p/a.jsonl"), facts: &sender, mtime_ms: 1 },
            Transcript { session_id: "b", path: Path::new("/p/b.jsonl"), facts: &receiver, mtime_ms: 2 },
        ];
        let live: HashMap<String, LiveInfo> =
            [("b".to_string(), LiveInfo { pid: 1, name: "fe-1".into(), status: "busy".into() })].into();
        let mut names = Names::default();
        let tasks = build_tasks(&reads, &live, &names, 10, |_| None);
        assert_eq!(tasks[0].members[1].part, "Build the frontend (APP-6154)", "the launcher's headline");
        names.part_names.insert("b".into(), "frontend".into());
        names.task_titles.insert("a".into(), "Search".into());
        let tasks = build_tasks(&reads, &live, &names, 10, |_| None);
        assert_eq!(tasks[0].members[1].part, "frontend");
        assert_eq!(tasks[0].title, "Search");
    }

    #[test]
    fn a_session_marked_as_a_task_root_starts_its_own_task() {
        // A coordinator hands a fix to one session and new work (CSV import) to
        // another, which hands its data-service build on in turn.
        let to_fix = "Fix the export job (APP-6228): answer the review.";
        let to_csv = "Plan CSV import as an API source (APP-6206). Red-team the plan.";
        let to_ds = "Build CSV import in the data service (APP-6206): start in a new worktree.";
        let coord = facts_of(&[typed("Full regression test on staging"), send("fix-1", to_fix), send("csv-1", to_csv)]);
        let fix = facts_of(&[peer("coord-1", to_fix)]);
        let csv = facts_of(&[peer("coord-1", to_csv), send("ds-1", to_ds)]);
        let ds = facts_of(&[peer("csv-1", to_ds)]);
        let reads = [
            Transcript { session_id: "c", path: Path::new("/p/c.jsonl"), facts: &coord, mtime_ms: 1 },
            Transcript { session_id: "f", path: Path::new("/p/f.jsonl"), facts: &fix, mtime_ms: 2 },
            Transcript { session_id: "b", path: Path::new("/p/b.jsonl"), facts: &csv, mtime_ms: 3 },
            Transcript { session_id: "d", path: Path::new("/p/d.jsonl"), facts: &ds, mtime_ms: 4 },
        ];
        let live: HashMap<String, LiveInfo> = ["c", "f", "b", "d"]
            .iter()
            .map(|s| (s.to_string(), LiveInfo { pid: 1, name: format!("{s}-1"), status: "idle".into() }))
            .collect();
        let ids = |t: &Task| t.members.iter().map(|m| m.session_id.clone()).collect::<Vec<_>>();
        let mut names = Names::default();
        let tasks = build_tasks(&reads, &live, &names, 10, |_| None);
        assert_eq!(tasks.len(), 1, "every handover joins the sender's task");
        let mut all = ids(&tasks[0]);
        all.sort(); // the fixtures' launchers share one timestamp
        assert_eq!(all, ["b", "c", "d", "f"]);

        names.task_roots.insert("b".into());
        let tasks = build_tasks(&reads, &live, &names, 10, |_| None);
        assert_eq!(tasks.len(), 2);
        let regression = tasks.iter().find(|t| t.id == "c").unwrap();
        let csv = tasks.iter().find(|t| t.id == "b").unwrap();
        assert_eq!(ids(regression), ["c", "f"]);
        assert_eq!(ids(csv), ["b", "d"], "the sessions it handed over to go with it");
        assert_eq!(csv.title, "Plan CSV import as an API source (APP-6206)", "named for its part");
        assert_eq!(csv.members[0].parent_id, None);
        assert_eq!(csv.members[0].split_from.as_deref(), Some("c"), "the board can put it back");
        assert_eq!(csv.members[1].parent_id.as_deref(), Some("b"));
        assert_eq!(csv.members[1].split_from, None);
        assert!(regression.members.iter().all(|m| m.split_from.is_none()));

        names.task_roots.remove("b");
        let tasks = build_tasks(&reads, &live, &names, 10, |_| None);
        assert_eq!(tasks.len(), 1, "put back, it rejoins the task it was handed over from");
    }

    #[test]
    fn a_names_file_from_before_task_roots_still_reads() {
        // tasks.json written before task roots existed reads with none.
        let old: Names = serde_json::from_str(r#"{"taskTitles":{},"partNames":{"b":"frontend"}}"#).unwrap();
        assert!(old.task_roots.is_empty());
        let mut n = old;
        n.task_roots.insert("b".into());
        let text = serde_json::to_string(&n).unwrap();
        assert!(text.contains(r#""taskRoots":["b"]"#), "{text}");
        let back: Names = serde_json::from_str(&text).unwrap();
        assert!(back.task_roots.contains("b"));
        assert_eq!(back.part_names.get("b").map(String::as_str), Some("frontend"));
    }

    #[test]
    fn the_pr_a_session_opened_is_read_from_gh_output() {
        let f = facts_of(&[
            bash("t1", "/nowhere", "cd /nowhere && gh pr create --title 'APP-6153: one alert per code' --body-file /tmp/b.md"),
            result("t1", "Creating pull request for APP-6153-x into development\n\nhttps://github.com/acme/api-server/pull/1534\n"),
            // Output of another command that happens to mention a PR is not an opening.
            bash("t2", "/nowhere", "git log -1"),
            result("t2", "see https://github.com/acme/api-server/pull/1531"),
        ]);
        assert_eq!(f.prs.len(), 1);
        assert_eq!(f.prs[0].pr, PrRef { repo: "acme/api-server".into(), number: 1534 });
        assert_eq!(f.prs[0].role, Role::Created);
    }

    #[test]
    fn pr_commands_resolve_their_repo() {
        let dir = temp_dir("pr-commands");
        fake_repo(&dir, "acme/web-app");
        let cwd = dir.to_string_lossy().to_string();
        let f = facts_of(&[
            bash("a", &cwd, "gh pr view 645 --json title"),
            bash("b", &cwd, "gh pr view 1531 --repo acme/api-server"),
            bash("c", &cwd, "gh pr comment 650 --body 'Fixed in 1a2b3c'"),
            bash("d", &cwd, "gh api repos/{owner}/{repo}/pulls/650/comments -F in_reply_to=9 -f body=x"),
            bash("e", &cwd, "gh api repos/acme/api-server/pulls/1534/files --paginate"),
            bash("f", &cwd, "gh pr checks https://github.com/acme/data-service/pull/1443 --watch"),
            bash("g", &cwd, "gh pr merge --squash"), // the current branch's: no number to read
            bash("h", &cwd, "gh-comment reply 651 12345 /tmp/body.md"),
        ]);
        let got: Vec<(String, u64, Role)> =
            f.prs.iter().map(|u| (u.pr.repo.clone(), u.pr.number, u.role)).collect();
        assert_eq!(
            got,
            vec![
                ("acme/web-app".into(), 645, Role::Viewed),
                ("acme/api-server".into(), 1531, Role::Viewed),
                ("acme/web-app".into(), 650, Role::Worked),
                ("acme/web-app".into(), 650, Role::Worked),
                ("acme/api-server".into(), 1534, Role::Viewed),
                ("acme/data-service".into(), 1443, Role::Viewed),
                ("acme/web-app".into(), 651, Role::Worked),
            ]
        );
    }

    #[test]
    fn branches_made_and_pushed_are_found_in_worktrees_too() {
        let main = temp_dir("branches-main");
        fake_repo(&main, "acme/web-app");
        // A worktree: its .git is a file pointing into the main repo's git dir.
        let wt_git = main.join(".git/worktrees/fe");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        fs::write(wt_git.join("HEAD"), "ref: refs/heads/APP-6154-search-frontend\n").unwrap();
        let wt = temp_dir("branches-wt");
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();

        let (m, w) = (main.to_string_lossy().to_string(), wt.to_string_lossy().to_string());
        let f = facts_of(&[
            bash("a", &m, &format!("git -C {m} worktree add -b APP-6154-search-frontend {w} origin/development")),
            bash("b", &m, &format!("cd {w} && git commit -m 'x' && git push -u origin HEAD")),
            bash("c", &m, "git checkout -b APP-6200-next"),
            bash("d", &m, "git push origin +fix:refs/heads/APP-6201-fix"),
            bash("e", &m, "git push origin --delete old-branch"),
        ]);
        let got: Vec<(String, String)> =
            f.branches.iter().map(|b| (b.branch.repo.clone(), b.branch.branch.clone())).collect();
        let repo = "acme/web-app".to_string();
        assert_eq!(
            got,
            vec![
                (repo.clone(), "APP-6154-search-frontend".into()),
                (repo.clone(), "APP-6154-search-frontend".into()), // pushed from the worktree's HEAD
                (repo.clone(), "APP-6200-next".into()),
                (repo.clone(), "APP-6201-fix".into()),
            ]
        );
    }

    #[test]
    fn a_push_in_the_session_folder_uses_the_branch_claude_recorded() {
        let dir = temp_dir("push-branch");
        fake_repo(&dir, "acme/api-server");
        let cwd = dir.to_string_lossy().to_string();
        let mut line = bash("a", &cwd, "git push");
        line["gitBranch"] = json!("APP-6153-warning-alert-per-code");
        let f = facts_of(&[line]);
        assert_eq!(f.branches[0].branch.branch, "APP-6153-warning-alert-per-code");
    }

    #[test]
    fn a_members_own_prs_lead_newest_first_then_watched() {
        let pr = |n| PrRef { repo: "o/r".into(), number: n };
        let f = Facts {
            prs: vec![
                PrUse { pr: pr(1), role: Role::Created, ms: 10 },
                PrUse { pr: pr(2), role: Role::Viewed, ms: 50 },
                PrUse { pr: pr(3), role: Role::Worked, ms: 30 },
                PrUse { pr: pr(1), role: Role::Viewed, ms: 60 },
            ],
            ..Default::default()
        };
        let read = Transcript { session_id: "s", path: Path::new("/p/s.jsonl"), facts: &f, mtime_ms: 1 };
        let m = member_of(&read, None, &HashMap::new(), &Names::default(), &HashSet::new(), &|_: &str| None);
        let got: Vec<(u64, Role)> = m.prs.iter().map(|p| (p.number, p.role)).collect();
        // #1: created, then viewed later -> its latest use is the newest own one.
        assert_eq!(got, vec![(1, Role::Created), (3, Role::Worked), (2, Role::Viewed)]);
    }

    #[test]
    fn titles_and_headlines_are_cut_to_the_work() {
        assert_eq!(clean_heading("# Search smoke test on staging (APP-6153, launch check 4) -- HANDOVER"),
                   "Search smoke test on staging (APP-6153, launch check 4)");
        assert_eq!(clean_heading("# Search frontend (APP-6154) -- handover, 2026-11-13"), "Search frontend (APP-6154)");
        assert_eq!(clean_heading("# Handover: build the shared fixes"), "build the shared fixes");
        assert_eq!(clean_heading("# Search results exclude archived items"), "Search results exclude archived items");
        assert_eq!(
            headline("Run Search's smoke test on staging (APP-6153, launch check 4): load the five reference datasets."),
            "Run Search's smoke test on staging (APP-6153, launch check 4)"
        );
        assert_eq!(headline("Handover: build the api-server shared-fixes PR for Search (APP-6153). Then stop."),
                   "build the api-server shared-fixes PR for Search (APP-6153)");
        assert_eq!(headline("APP-6153: raise one alert per warning code"), "APP-6153: raise one alert per warning code");
        // A comma inside brackets is not the end; the one after them is.
        assert_eq!(
            headline("build the shared-fixes PR for Search (APP-6153, plan section 7.3), starting from the doc below."),
            "build the shared-fixes PR for Search (APP-6153, plan section 7.3)"
        );
    }

    #[test]
    fn a_message_key_ignores_spacing_and_escapes() {
        assert_eq!(message_key("a  b\n\n c &lt;d&gt;"), "a b c <d>");
        assert_eq!(message_key(&"x".repeat(500)).len(), KEY_CHARS);
        assert_eq!(peer_body("pre <cross-session-message from=\"u\">BODY\nmore</cross-session-message>"), Some("BODY\nmore"));
        assert_eq!(
            read_first_path("Do it.\nREAD FIRST: `/h/x-HANDOVER.md`.\n").as_deref(),
            Some("/h/x-HANDOVER.md")
        );
    }

    #[test]
    fn a_transcript_is_read_on_from_where_it_stopped() {
        let dir = temp_dir("incremental");
        let path = dir.join("s.jsonl");
        fs::write(&path, format!("{}\n", typed("First prompt"))).unwrap();
        let mut scan = Scan::default();
        scan_file(&path, &mut scan);
        assert_eq!(scan.facts.first_prompt.as_deref(), Some("First prompt"));
        let read_to = scan.len;
        // A half-written line is left for the next read.
        let title = json!({"type": "ai-title", "aiTitle": "Named"}).to_string();
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        use std::io::Write;
        write!(f, "{}", &title[..10]).unwrap();
        scan_file(&path, &mut scan);
        assert_eq!(scan.len, read_to);
        writeln!(f, "{}", &title[10..]).unwrap();
        scan_file(&path, &mut scan);
        assert_eq!(scan.facts.ai_title.as_deref(), Some("Named"));
        assert_eq!(scan.facts.first_prompt.as_deref(), Some("First prompt"), "kept, not re-read");
        // Shorter means rewritten: read again from the top.
        fs::write(&path, format!("{}\n", typed("Again"))).unwrap();
        scan_file(&path, &mut scan);
        assert_eq!(scan.facts.first_prompt.as_deref(), Some("Again"));
        assert_eq!(scan.facts.ai_title, None);
    }

    #[test]
    fn origin_urls_of_every_shape_give_the_repo() {
        for url in [
            "https://github.com/acme/api-server.git",
            "https://github.com/acme/api-server",
            "git@github.com:acme/api-server.git",
            "ssh://git@github.com/acme/api-server.git",
        ] {
            let config = format!("[remote \"upstream\"]\n\turl = https://github.com/other/x\n[remote \"origin\"]\n\turl = {url}\n");
            assert_eq!(origin_repo(&config).as_deref(), Some("acme/api-server"), "{url}");
        }
        assert_eq!(origin_repo("[remote \"origin\"]\n\turl = https://gitlab.com/a/b\n"), None);
    }

    #[test]
    fn the_graphql_request_carries_names_only_as_variables() {
        let (query, vars) = graphql_request(
            &[PrRef { repo: "acme/api-server".into(), number: 1534 }],
            &[BranchRef { repo: "acme/web-app".into(), branch: "APP-6154-search\"}x".into() }],
        );
        assert!(!query.contains("api-server"), "no value is spliced into the query");
        assert!(query.contains("p0: repository(owner: $o0, name: $n0)"));
        assert!(query.contains("b0: repository(owner: $bo0, name: $bn0)"));
        assert_eq!(vars[..6], ["-f", "o0=acme", "-f", "n0=api-server", "-F", "x0=1534"]);
        assert!(vars.contains(&"bh0=APP-6154-search\"}x".to_string()));

        let response = json!({"data": {
            "p0": {"pullRequest": {"number": 1534, "title": "APP-6153: one alert", "url": "u", "state": "OPEN",
                    "isDraft": false, "reviewDecision": "REVIEW_REQUIRED", "headRefName": "APP-6153-x",
                    "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "SUCCESS"}}}]}}},
            "b0": {"pullRequests": {"nodes": []}}
        }});
        let got = read_graphql(
            &response,
            &[PrRef { repo: "acme/api-server".into(), number: 1534 }],
            &[BranchRef { repo: "acme/web-app".into(), branch: "b".into() }],
        );
        let pr = got[0].1.as_ref().unwrap();
        assert_eq!((pr.state.as_str(), pr.checks.as_deref(), pr.review.as_deref()),
                   ("open", Some("success"), Some("review_required")));
        assert_eq!(got[1], ("acme/web-app@b".to_string(), None));
    }

    /// Real data, read-only: the tasks the board would show right now.
    /// `cargo test --release -- --ignored dump_tasks --nocapture`
    #[test]
    #[ignore]
    fn dump_tasks() {
        let started = std::time::Instant::now();
        let tasks = list_tasks();
        println!("cold: {} tasks in {:?}", tasks.len(), started.elapsed());
        let started = std::time::Instant::now();
        let tasks = list_tasks();
        println!("warm: {} tasks in {:?}", tasks.len(), started.elapsed());
        for t in &tasks {
            println!("\n== {} ({} live, {} sessions) {:?}", t.title, t.live, t.members.len(), t.tickets);
            for m in &t.members {
                let prs: Vec<String> =
                    m.prs.iter().map(|p| format!("{}#{} {:?}", p.repo, p.number, p.role)).collect();
                println!(
                    "  {} {:<8} {:<60} {:?} branch={:?}",
                    &m.session_id[..8],
                    m.status.as_deref().unwrap_or("ended"),
                    m.part,
                    prs,
                    m.branch.as_ref().map(|b| &b.branch)
                );
            }
        }
        println!("JSON {}", serde_json::to_string(&tasks).unwrap_or_default());
    }

    /// Real GitHub, read-only: `cargo test --release -- --ignored dump_pr_status --nocapture`
    #[test]
    #[ignore]
    fn dump_pr_status() {
        let tasks = list_tasks();
        // Each once, as the app sends them.
        let mut prs: Vec<PrRef> = Vec::new();
        let mut branches: Vec<BranchRef> = Vec::new();
        for m in tasks.iter().flat_map(|t| &t.members) {
            for p in &m.prs {
                let pr = PrRef { repo: p.repo.clone(), number: p.number };
                if !prs.contains(&pr) {
                    prs.push(pr);
                }
            }
            if let Some(b) = m.branch.clone().filter(|b| !branches.contains(b)) {
                branches.push(b);
            }
        }
        println!("asking for {} PRs and {} branches", prs.len(), branches.len());
        let started = std::time::Instant::now();
        let status = pr_status(prs, branches, true);
        println!("{:?} in {:?}", status.error, started.elapsed());
        for p in &status.prs {
            println!("{}#{} {} draft={} review={:?} checks={:?} {}", p.repo, p.number, p.state, p.draft, p.review, p.checks, p.title);
        }
        for b in &status.branches {
            println!("{}@{} -> {:?}", b.repo, b.branch, b.pr.as_ref().map(|p| p.number));
        }
        println!("JSON {}", serde_json::to_string(&status).unwrap_or_default());
    }
}
