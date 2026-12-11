// Enumerates the user-invocable slash commands + skills on disk so the UI can
// offer one-click "run this skill" buttons.
//   personal commands: ~/.claude/commands/*.md            → /<name>
//   personal skills:   ~/.claude/skills/<name>/SKILL.md   → /<name>
//   project (per-cwd): <cwd>/.claude/{commands,skills}/…
// A skill "takes args" when it declares an `argument-hint` in frontmatter or its
// body references `$ARGUMENTS` / `$1` — the frontend uses that to decide whether
// to pop an input dialog before running, or run immediately.

use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub argument_hint: Option<String>,
    pub takes_args: bool,
    pub source: String, // "command" | "skill"
    pub scope: String,  // "personal" | "project"
    pub file_path: String,
}

/// Split leading `---`-delimited frontmatter into (key→value, body). Only
/// single-line scalar values are parsed (enough for description / name /
/// argument-hint). No frontmatter → empty map + whole content as body.
fn parse_frontmatter(content: &str) -> (HashMap<String, String>, String) {
    let mut map = HashMap::new();
    let stripped = content.strip_prefix('\u{feff}').unwrap_or(content);
    let all: Vec<&str> = stripped.lines().collect();
    if all.first().map(|l| l.trim_end()) != Some("---") {
        return (map, content.to_string());
    }
    let mut body_start = None;
    let mut i = 1;
    while i < all.len() {
        if all[i].trim_end() == "---" {
            body_start = Some(i + 1);
            break;
        }
        if let Some(idx) = all[i].find(':') {
            let key = all[i][..idx].trim().to_lowercase();
            let mut val = all[i][idx + 1..].trim().to_string();
            if val.len() >= 2
                && ((val.starts_with('"') && val.ends_with('"'))
                    || (val.starts_with('\'') && val.ends_with('\'')))
            {
                val = val[1..val.len() - 1].to_string();
            }
            if !key.is_empty() && !val.is_empty() {
                map.entry(key).or_insert(val);
            }
        }
        i += 1;
    }
    let body = match body_start {
        Some(s) => all[s..].join("\n"),
        None => content.to_string(),
    };
    (map, body)
}

fn body_takes_args(body: &str) -> bool {
    body.contains("$ARGUMENTS") || body.contains("$1")
}

fn collect_commands(dir: &Path, scope: &str, out: &mut Vec<Skill>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.filter_map(|e| e.ok()) {
        let path = e.path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let (fm, body) = parse_frontmatter(&content);
        let argument_hint = fm.get("argument-hint").cloned();
        let takes_args = argument_hint.is_some() || body_takes_args(&body);
        out.push(Skill {
            name: name.to_string(),
            description: fm.get("description").cloned().unwrap_or_default(),
            argument_hint,
            takes_args,
            source: "command".into(),
            scope: scope.into(),
            file_path: path.to_string_lossy().to_string(),
        });
    }
}

fn collect_skills(dir: &Path, scope: &str, out: &mut Vec<Skill>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.filter_map(|e| e.ok()) {
        let path = e.path();
        if !path.is_dir() {
            continue;
        }
        let skill_md = path.join("SKILL.md");
        let Ok(content) = std::fs::read_to_string(&skill_md) else {
            continue;
        };
        let (fm, body) = parse_frontmatter(&content);
        let dir_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let name = fm.get("name").cloned().unwrap_or(dir_name);
        if name.is_empty() {
            continue;
        }
        let argument_hint = fm.get("argument-hint").cloned();
        let takes_args = argument_hint.is_some() || body_takes_args(&body);
        out.push(Skill {
            name,
            description: fm.get("description").cloned().unwrap_or_default(),
            argument_hint,
            takes_args,
            source: "skill".into(),
            scope: scope.into(),
            file_path: skill_md.to_string_lossy().to_string(),
        });
    }
}

pub fn list_skills(cwd: Option<String>) -> Vec<Skill> {
    let mut collected: Vec<Skill> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        collect_commands(&home.join(".claude/commands"), "personal", &mut collected);
        collect_skills(&home.join(".claude/skills"), "personal", &mut collected);
    }
    if let Some(cwd) = cwd.filter(|c| !c.trim().is_empty()) {
        let base = Path::new(&cwd).join(".claude");
        collect_commands(&base.join("commands"), "project", &mut collected);
        collect_skills(&base.join("skills"), "project", &mut collected);
    }

    // Dedupe by name — a project-scoped skill overrides a personal one of the
    // same name (Claude Code's own precedence).
    let mut by_name: HashMap<String, Skill> = HashMap::new();
    for s in collected {
        match by_name.get(&s.name) {
            Some(existing) if existing.scope == "project" && s.scope != "project" => {}
            _ => {
                by_name.insert(s.name.clone(), s);
            }
        }
    }
    let mut result: Vec<Skill> = by_name.into_values().collect();
    result.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    result
}
