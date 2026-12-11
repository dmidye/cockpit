// Chat-mode engine. Keeps ONE long-lived `claude` process per pane and feeds
// each turn over stdin via stream-json. This keeps the in-process rolling
// prompt cache warm (system prompt + tools are cache-READ each turn, not
// re-created) — the same efficiency as a normal interactive session. The old
// approach (spawning `claude -p --resume` per turn) re-cached ~12k tokens every
// turn, burning far more usage.

use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::Mutex as AsyncMutex;

struct ChatProc {
    child: tokio::process::Child,
    stdin: Arc<AsyncMutex<ChildStdin>>,
    cwd: String,
    model: String,
    /// The Claude Code version installed when this process started.
    version: Option<String>,
}

#[derive(Default)]
pub struct SessionManager {
    procs: Mutex<HashMap<String, ChatProc>>,
}

/// Which tab each running chat process belongs to: (its pid, pane id).
pub fn pane_pids(app: &AppHandle) -> Vec<(u64, String)> {
    let mgr = app.state::<SessionManager>();
    let map = mgr.procs.lock().unwrap();
    map.iter()
        .filter_map(|(pane, p)| Some((u64::from(p.child.id()?), pane.clone())))
        .collect()
}

#[derive(Clone, Serialize)]
struct StreamMsg {
    #[serde(rename = "paneId")]
    pane_id: String,
    kind: String, // "event" | "stderr" | "exit" | "spawn-error"
    data: serde_json::Value,
}

fn emit(app: &AppHandle, pane_id: &str, kind: &str, data: serde_json::Value) {
    let _ = app.emit(
        "claude-stream",
        StreamMsg {
            pane_id: pane_id.to_string(),
            kind: kind.to_string(),
            data,
        },
    );
}

/// Append one debug record to ~/.claude-cockpit/usage.jsonl. This is the
/// ground-truth, per-billed-call usage log used to diagnose why chat-mode usage
/// climbs. Every assistant message (one billed model round-trip) and every turn
/// result is recorded with its raw token counts, so the real per-turn cost can
/// be reconstructed and compared against a terminal transcript for the same task.
fn usage_log(pane_id: &str, mut entry: serde_json::Value) {
    let Some(home) = dirs::home_dir() else { return };
    let dir = home.join(".claude-cockpit");
    let _ = std::fs::create_dir_all(&dir);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    if let Some(obj) = entry.as_object_mut() {
        obj.insert("ts".into(), serde_json::json!(ts));
        obj.insert("pane".into(), serde_json::json!(pane_id));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("usage.jsonl"))
    {
        let _ = writeln!(f, "{}", entry);
    }
}

/// Pull the token fields out of a `usage` object into a compact log shape.
fn usage_fields(u: &serde_json::Value) -> serde_json::Value {
    let g = |k: &str| u.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    let inp = g("input_tokens");
    let cc = g("cache_creation_input_tokens");
    let cr = g("cache_read_input_tokens");
    let out = g("output_tokens");
    serde_json::json!({
        "in": inp, "cc": cc, "cr": cr, "out": out,
        "ctx": inp + cc + cr,        // context size read this call
        "billed": inp + cc + cr + out,
    })
}

/// Locate the `claude` binary. Bundled .app launches from Finder get a minimal
/// PATH, so we probe common install locations before falling back to PATH lookup.
pub(crate) fn resolve_claude() -> String {
    if let Ok(p) = std::env::var("CLAUDE_BIN") {
        if !p.is_empty() {
            return p;
        }
    }
    let mut candidates = vec![
        "/usr/local/bin/claude".to_string(),
        "/opt/homebrew/bin/claude".to_string(),
    ];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".claude/local/claude").to_string_lossy().to_string());
        candidates.push(home.join(".bun/bin/claude").to_string_lossy().to_string());
        candidates.push(home.join(".local/bin/claude").to_string_lossy().to_string());
    }
    for c in &candidates {
        if std::path::Path::new(c).exists() {
            return c.clone();
        }
    }
    "claude".to_string()
}

/// Build a PATH that includes the usual bin dirs so `claude` can find node etc.
pub(crate) fn augmented_path() -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Ok(existing) = std::env::var("PATH") {
        if !existing.is_empty() {
            parts.push(existing);
        }
    }
    for p in [
        "/usr/local/bin",
        "/opt/homebrew/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ] {
        parts.push(p.to_string());
    }
    if let Some(home) = dirs::home_dir() {
        for p in [".cargo/bin", ".bun/bin", ".local/bin", ".claude/local"] {
            parts.push(home.join(p).to_string_lossy().to_string());
        }
    }
    parts.join(":")
}

#[tauri::command]
pub async fn start_message(
    app: AppHandle,
    pane_id: String,
    cwd: String,
    prompt: String,
    session_id: Option<String>,
    model: Option<String>,
    permission_mode: Option<String>,
) -> Result<(), String> {
    let _ = &permission_mode; // sessions always run --dangerously-skip-permissions
    let cwd_final = if cwd.trim().is_empty() {
        dirs::home_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| ".".to_string())
    } else {
        cwd.clone()
    };
    let model_norm = model.clone().unwrap_or_default();

    // (Re)spawn the persistent process only if there isn't one, the working dir /
    // model changed (those can't be altered in a live process), or a newer Claude
    // Code has been installed since it started. A message is only sent to an idle
    // pane, so that respawn interrupts nothing (see updates.rs for terminal tabs).
    // Off the async runtime: outside Homebrew this runs `claude --version` once.
    let installed = tokio::task::spawn_blocking(crate::updates::installed_version)
        .await
        .ok()
        .flatten();
    let need_spawn = {
        let mgr = app.state::<SessionManager>();
        let map = mgr.procs.lock().unwrap();
        match map.get(&pane_id) {
            None => true,
            Some(p) => {
                p.cwd != cwd_final
                    || p.model != model_norm
                    || matches!((&p.version, &installed), (Some(a), Some(b)) if a != b)
            }
        }
    };

    if need_spawn {
        let old = {
            let mgr = app.state::<SessionManager>();
            let mut map = mgr.procs.lock().unwrap();
            map.remove(&pane_id)
        };
        if let Some(mut p) = old {
            let _ = p.child.start_kill();
        }

        // Same rule as a terminal tab's spawn: never a second copy of a session
        // something else is running. Asked after the kill above, so this pane's own
        // old process doesn't count.
        if let Some(refusal) = session_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(crate::sessions::resume_refusal)
        {
            emit(&app, &pane_id, "spawn-error", serde_json::json!({ "message": refusal }));
            return Err(refusal);
        }

        let mut args: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--dangerously-skip-permissions",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if let Some(sid) = &session_id {
            if !sid.is_empty() {
                args.push("--resume".to_string());
                args.push(sid.clone());
            }
        }
        if !model_norm.is_empty() {
            args.push("--model".to_string());
            args.push(model_norm.clone());
        }
        args.push("--effort".to_string());
        args.push(crate::settings::get_effort_level());

        // Record every (re)spawn — a respawn means the next turn re-resumes the
        // whole transcript, so spawn frequency is a key thing to watch.
        usage_log(
            &pane_id,
            serde_json::json!({
                "event": "spawn",
                "resume": session_id.clone().unwrap_or_default(),
                "model": model_norm,
                "cwd": cwd_final,
                "args": args,
            }),
        );

        let claude = resolve_claude();
        let mut command = Command::new(&claude);
        command
            .args(&args)
            .current_dir(&cwd_final)
            .env("PATH", augmented_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("Failed to launch `{}`: {}", claude, e);
                emit(&app, &pane_id, "spawn-error", serde_json::json!({ "message": msg }));
                return Err(msg);
            }
        };
        let stdin = child.stdin.take().expect("stdin piped");
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");

        {
            let mgr = app.state::<SessionManager>();
            mgr.procs.lock().unwrap().insert(
                pane_id.clone(),
                ChatProc {
                    child,
                    stdin: Arc::new(AsyncMutex::new(stdin)),
                    cwd: cwd_final.clone(),
                    model: model_norm.clone(),
                    version: installed.clone(),
                },
            );
        }

        // stderr → UI
        {
            let app = app.clone();
            let pane_id = pane_id.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if !line.trim().is_empty() {
                        emit(&app, &pane_id, "stderr", serde_json::Value::String(line));
                    }
                }
            });
        }

        // stdout (stream-json) → UI — runs for the whole life of the process,
        // emitting events for every turn until it exits.
        {
            let app = app.clone();
            let pane_id = pane_id.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                // Dedupe assistant messages by id: with --include-partial-messages
                // the same message streams in repeatedly; we keep one record per id
                // (the final snapshot — see the assistant arm below).
                let mut seen_ids: HashSet<String> = HashSet::new();
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let data = serde_json::from_str::<serde_json::Value>(&line)
                        .unwrap_or_else(|_| serde_json::json!({ "type": "raw", "text": line }));

                    // --- usage logging (ground truth for the burn investigation) ---
                    match data.get("type").and_then(|t| t.as_str()) {
                        Some("assistant") => {
                            if let Some(msg) = data.get("message") {
                                // With --include-partial-messages the same message
                                // streams in repeatedly. Early (message_start)
                                // snapshots carry stop_reason: null and
                                // output_tokens: 0; only the FINAL snapshot has a
                                // real stop_reason and the complete output count.
                                // Logging the first sighting captured a partial and
                                // undercounted output to ~0 — log the final snapshot
                                // (non-null stop_reason) instead, deduped by id.
                                let stop = msg
                                    .get("stop_reason")
                                    .cloned()
                                    .unwrap_or(serde_json::Value::Null);
                                let id = msg
                                    .get("id")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                if !stop.is_null() && (id.is_empty() || seen_ids.insert(id.clone())) {
                                    if let Some(u) = msg.get("usage") {
                                        let mut rec = usage_fields(u);
                                        if let Some(o) = rec.as_object_mut() {
                                            o.insert("event".into(), serde_json::json!("assistant"));
                                            o.insert("id".into(), serde_json::json!(id));
                                            o.insert("stop".into(), stop);
                                        }
                                        usage_log(&pane_id, rec);
                                    }
                                }
                            }
                        }
                        Some("result") => {
                            let mut rec = data
                                .get("usage")
                                .map(usage_fields)
                                .unwrap_or_else(|| serde_json::json!({}));
                            if let Some(o) = rec.as_object_mut() {
                                o.insert("event".into(), serde_json::json!("result"));
                                o.insert(
                                    "cost_usd".into(),
                                    data.get("total_cost_usd").cloned().unwrap_or(serde_json::Value::Null),
                                );
                                o.insert(
                                    "subtype".into(),
                                    data.get("subtype").cloned().unwrap_or(serde_json::Value::Null),
                                );
                            }
                            usage_log(&pane_id, rec);
                            // The turn is over: mark the tab unless you are on it.
                            crate::attention::turn_ended(&app, &pane_id);
                        }
                        Some("system") => {
                            if data.get("subtype").and_then(|s| s.as_str()) == Some("compact_boundary") {
                                usage_log(&pane_id, serde_json::json!({ "event": "compact_boundary" }));
                            }
                        }
                        _ => {}
                    }

                    emit(&app, &pane_id, "event", data);
                }
                {
                    let mgr = app.state::<SessionManager>();
                    mgr.procs.lock().unwrap().remove(&pane_id);
                }
                emit(&app, &pane_id, "exit", serde_json::json!({ "code": 0 }));
            });
        }
    }

    // Feed this turn to the live process over stdin.
    let stdin_arc = {
        let mgr = app.state::<SessionManager>();
        let map = mgr.procs.lock().unwrap();
        map.get(&pane_id).map(|p| p.stdin.clone())
    };
    match stdin_arc {
        Some(arc) => {
            let line = format!(
                "{}\n",
                serde_json::json!({
                    "type": "user",
                    "message": { "role": "user", "content": prompt }
                })
            );
            let mut w = arc.lock().await;
            w.write_all(line.as_bytes()).await.map_err(|e| e.to_string())?;
            w.flush().await.map_err(|e| e.to_string())?;
            // Working again: a "ready" mark on this tab is out of date.
            crate::attention::turn_started(&app, &pane_id);
            Ok(())
        }
        None => Err("chat process not available".to_string()),
    }
}

// Stop = end the persistent process (interrupts the current turn). The next
// message respawns it with --resume to continue the same conversation.
#[tauri::command]
pub async fn stop_message(app: AppHandle, pane_id: String) -> Result<(), String> {
    let removed = {
        let mgr = app.state::<SessionManager>();
        let mut map = mgr.procs.lock().unwrap();
        map.remove(&pane_id)
    };
    if let Some(mut p) = removed {
        let _ = p.child.start_kill();
        emit(&app, &pane_id, "exit", serde_json::json!({ "code": -1, "stopped": true }));
    }
    Ok(())
}
