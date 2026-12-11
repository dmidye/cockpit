// Aggregates usage stats fresh from the transcripts. Only token-bearing
// assistant lines are JSON-parsed (cheap `contains` prefilter), so a full
// sweep stays fast even across hundreds of sessions.

use serde::Serialize;
use std::collections::HashMap;
use walkdir::WalkDir;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    pub label: String,
    pub percent: u32,
    pub resets: String,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimits {
    pub limits: Vec<Limit>,
    pub notes: Vec<String>,
    pub ok: bool,
    pub error: String,
}

/// Delete any transcript named `<probe_id>.jsonl` under the projects tree.
/// Matches by exact (fixed, synthetic) filename ONLY — never by content — so it
/// can only ever touch our own throwaway usage-probe session, wherever claude
/// wrote it, and can never escalate to another session or a directory.
fn remove_probe_sessions(projects_root: &std::path::Path, probe_id: &str) {
    let fname = format!("{probe_id}.jsonl");
    for entry in WalkDir::new(projects_root)
        .max_depth(2)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if entry.file_type().is_file() && entry.file_name().to_str() == Some(fname.as_str()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

// Runs `claude -p /usage` and parses the plan-limit lines, e.g.
//   "Current session: 29% used · resets Jun 24 at 10:49pm (America/Chicago)"
pub fn usage_limits() -> UsageLimits {
    let claude = crate::engine::resolve_claude();

    // Pin the probe to a fixed throwaway session id in a real folder (home) and
    // delete its transcript around the run. Without this, every dashboard
    // refresh spawned a fresh `claude -p /usage` session in `/` (no cwd set),
    // piling up hundreds of 6-line junk sessions under ~/.claude/projects/-/
    // that polluted the global resume state. Reusing a live --session-id errors,
    // so we must clear the file before each run; we clear it after too, so zero
    // residue is left behind.
    const PROBE_ID: &str = "c0c1c0c1-0000-4000-8000-000000000001";
    let projects_root = dirs::home_dir().map(|h| h.join(".claude").join("projects"));
    if let Some(root) = &projects_root {
        remove_probe_sessions(root, PROBE_ID);
    }

    let mut command = std::process::Command::new(&claude);
    command
        .args(["-p", "/usage", "--session-id", PROBE_ID])
        .env("PATH", crate::engine::augmented_path());
    if let Some(home) = dirs::home_dir() {
        command.current_dir(home);
    }
    let out = command.output();

    // The process has exited (output() blocks), so its transcript is fully
    // written — remove it now, before any early return below can skip cleanup.
    if let Some(root) = &projects_root {
        remove_probe_sessions(root, PROBE_ID);
    }

    let mut res = UsageLimits::default();
    let output = match out {
        Ok(o) => o,
        Err(e) => {
            res.error = format!("Couldn't run `{}`: {}", claude, e);
            return res;
        }
    };

    let text = String::from_utf8_lossy(&output.stdout);
    let mut in_contrib = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(pos) = line.find("% used") {
            if let Some(colon) = line.find(':') {
                let label = line[..colon].trim().to_string();
                let digits: String = line[..pos]
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                let percent = digits.chars().rev().collect::<String>().parse().unwrap_or(0);
                let resets = line
                    .find("resets ")
                    .map(|r| line[r + 7..].trim().to_string())
                    .unwrap_or_default();
                res.limits.push(Limit { label, percent, resets });
                continue;
            }
        }
        if line.starts_with("What's contributing") {
            in_contrib = true;
            continue;
        }
        if in_contrib {
            res.notes.push(line.to_string());
        }
    }

    res.ok = !res.limits.is_empty();
    if !res.ok && res.error.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        res.error = if !stderr.trim().is_empty() {
            stderr.trim().chars().take(240).collect()
        } else {
            text.trim().chars().take(240).collect()
        };
    }
    res
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
    pub total: u64,
    pub turns: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayStat {
    pub date: String,
    pub tokens: u64,
    pub turns: u64,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UsageStats {
    pub total_sessions: u64,
    pub total_turns: u64,
    pub total_tool_calls: u64,
    pub total_tokens: u64,
    pub total_output: u64,
    pub first_date: String,
    pub last_date: String,
    pub models: Vec<ModelUsage>,
    pub daily: Vec<DayStat>,
    pub hours: Vec<u64>,
}

pub fn usage_stats() -> UsageStats {
    let root = match dirs::home_dir() {
        Some(h) => h.join(".claude").join("projects"),
        None => return UsageStats::default(),
    };

    let mut models: HashMap<String, ModelUsage> = HashMap::new();
    let mut daily: HashMap<String, (u64, u64)> = HashMap::new();
    let mut hours = vec![0u64; 24];
    let mut total_sessions = 0u64;
    let mut total_turns = 0u64;
    let mut total_tool_calls = 0u64;
    let mut total_tokens = 0u64;
    let mut total_output = 0u64;
    let mut first_date = String::new();
    let mut last_date = String::new();

    for entry in WalkDir::new(&root)
        .max_depth(2)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let p = entry.path();
        if !p.is_file() || p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        total_sessions += 1;
        let content = match std::fs::read_to_string(p) {
            Ok(c) => c,
            Err(_) => continue,
        };
        for line in content.lines() {
            if !line.contains("\"output_tokens\"") {
                continue;
            }
            let v: serde_json::Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if v.get("type").and_then(|t| t.as_str()) != Some("assistant") {
                continue;
            }
            let msg = match v.get("message") {
                Some(m) => m,
                None => continue,
            };
            let u = match msg.get("usage") {
                Some(u) => u,
                None => continue,
            };
            let model = msg
                .get("model")
                .and_then(|m| m.as_str())
                .unwrap_or("unknown")
                .to_string();
            let get = |k: &str| u.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
            let inp = get("input_tokens");
            let out = get("output_tokens");
            let cr = get("cache_read_input_tokens");
            let cc = get("cache_creation_input_tokens");
            let tot = inp + out + cr + cc;

            total_turns += 1;
            total_tokens += tot;
            total_output += out;

            if let Some(content) = msg.get("content").and_then(|c| c.as_array()) {
                for b in content {
                    if b.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                        total_tool_calls += 1;
                    }
                }
            }

            let e = models
                .entry(model.clone())
                .or_insert_with(|| ModelUsage {
                    model: model.clone(),
                    ..Default::default()
                });
            e.input += inp;
            e.output += out;
            e.cache_read += cr;
            e.cache_creation += cc;
            e.total += tot;
            e.turns += 1;

            if let Some(ts) = v.get("timestamp").and_then(|t| t.as_str()) {
                if ts.len() >= 10 {
                    let date = &ts[0..10];
                    let d = daily.entry(date.to_string()).or_insert((0, 0));
                    d.0 += tot;
                    d.1 += 1;
                    if first_date.is_empty() || date < first_date.as_str() {
                        first_date = date.to_string();
                    }
                    if date > last_date.as_str() {
                        last_date = date.to_string();
                    }
                    if ts.len() >= 13 {
                        if let Ok(h) = ts[11..13].parse::<usize>() {
                            if h < 24 {
                                hours[h] += tot;
                            }
                        }
                    }
                }
            }
        }
    }

    let mut models_v: Vec<ModelUsage> = models.into_values().collect();
    models_v.sort_by(|a, b| b.total.cmp(&a.total));
    let mut daily_v: Vec<DayStat> = daily
        .into_iter()
        .map(|(date, (tokens, turns))| DayStat { date, tokens, turns })
        .collect();
    daily_v.sort_by(|a, b| a.date.cmp(&b.date));

    UsageStats {
        total_sessions,
        total_turns,
        total_tool_calls,
        total_tokens,
        total_output,
        first_date,
        last_date,
        models: models_v,
        daily: daily_v,
        hours,
    }
}
