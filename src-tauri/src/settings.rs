// The reasoning-effort level every claude that Cockpit starts launches with,
// passed as `--effort <level>` (see engine.rs and pty.rs). Stored in Cockpit's
// own file, ~/.claude/cockpit/effort, and defaults to "max".
//
// Not ~/.claude/settings.json: `env.CLAUDE_CODE_EFFORT_LEVEL` there is removed
// at every session start by ~/.claude/bin/strip-effort-env (while set, it
// overrides /effort for the whole session), and the top-level `effortLevel`
// setting does not accept "max". `--effort` sets the starting level and still
// lets /effort change it mid-session.

use std::path::PathBuf;

const ALLOWED: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const DEFAULT: &str = "max";

fn effort_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("cockpit").join("effort"))
}

pub fn get_effort_level() -> String {
    effort_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| ALLOWED.contains(&s.as_str()))
        .unwrap_or_else(|| DEFAULT.to_string())
}

pub fn set_effort_level(level: &str) -> Result<(), String> {
    if !ALLOWED.contains(&level) {
        return Err(format!("invalid effort level: {level}"));
    }
    let path = effort_path().ok_or("no home directory")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, format!("{level}\n")).map_err(|e| e.to_string())
}
