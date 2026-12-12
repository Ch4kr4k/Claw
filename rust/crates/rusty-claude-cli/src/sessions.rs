//! Managed sessions on disk

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn sessions_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
    Ok(current_session_store()?.sessions_dir().to_path_buf())
}

pub(crate) fn current_session_store() -> Result<runtime::SessionStore, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    runtime::SessionStore::from_cwd(&cwd).map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
}

pub(crate) fn new_cli_session() -> Result<Session, Box<dyn std::error::Error>> {
    Ok(Session::new().with_workspace_root(env::current_dir()?))
}

pub(crate) fn create_managed_session_handle(
    session_id: &str,
) -> Result<SessionHandle, Box<dyn std::error::Error>> {
    let handle = current_session_store()?.create_handle(session_id);
    Ok(SessionHandle {
        id: handle.id,
        path: handle.path,
    })
}

pub(crate) fn resolve_session_reference(
    reference: &str,
) -> Result<SessionHandle, Box<dyn std::error::Error>> {
    let handle = current_session_store()?
        .resolve_reference(reference)
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    Ok(SessionHandle {
        id: handle.id,
        path: handle.path,
    })
}

pub(crate) fn session_reference_exists(
    reference: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    Ok(current_session_store()?.session_exists(reference))
}

pub(crate) fn resolve_managed_session_path(
    session_id: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    current_session_store()?
        .resolve_managed_path(session_id)
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
}

/// How long ago `modified_ms` was, in words.
fn age_in_words(modified_ms: u128) -> String {
    let now_ms = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let age_secs = u64::try_from(now_ms.saturating_sub(modified_ms) / 1000).unwrap_or(u64::MAX);
    match age_secs {
        s if s < 3_600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3_600),
        s => format!("{} days ago", s / 86_400),
    }
}

/// Sessions this recent are offered when claw starts in their folder.
const RESUME_HINT_MAX_AGE_MS: u128 = 3 * 24 * 3_600 * 1_000;

/// A line pointing at this folder's latest earlier session when a new one
/// starts: a task restarted with "continue, check the folder" began from
/// nothing and re-derived (and got wrong) what the earlier session had
/// established. `None` when there is no recent one.
pub(crate) fn recent_session_hint(current_id: &str) -> Option<String> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let latest = list_managed_sessions()
        .ok()?
        .into_iter()
        .filter(|session| session.id != current_id && session.message_count > 0)
        .filter(|session| {
            now_ms.saturating_sub(session.modified_epoch_millis) < RESUME_HINT_MAX_AGE_MS
        })
        .max_by_key(|session| session.modified_epoch_millis)?;
    let request = session_first_request(&latest.path).unwrap_or_else(|| latest.id.clone());
    let request = if request.chars().count() > 70 {
        format!("{}…", request.chars().take(70).collect::<String>())
    } else {
        request
    };
    let cut_off = if runtime::inflight_path(&latest.path).exists() {
        ", stopped mid-turn"
    } else {
        ""
    };
    Some(format!(
        "Earlier session here ({}{cut_off}): \"{request}\"\n  /resume {} continues it with its context; /resume lists all.",
        age_in_words(latest.modified_epoch_millis),
        latest.id
    ))
}

/// `/resume` without a session: a filterable list of this folder's earlier
/// sessions, newest first, each shown by its first request with its age
/// and size. `None` when there are none or the list is dismissed.
pub(crate) fn pick_session_to_resume(
    current_id: &str,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let mut sessions = list_managed_sessions()?
        .into_iter()
        .filter(|session| session.id != current_id && session.message_count > 0)
        .collect::<Vec<_>>();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.modified_epoch_millis));
    // Rotated backups of a session carry its id too: list each session once.
    let mut seen = std::collections::BTreeSet::new();
    sessions.retain(|session| seen.insert(session.id.clone()));
    if sessions.is_empty() {
        println!("No earlier sessions in this folder.");
        return Ok(None);
    }
    let options = sessions
        .iter()
        .map(|session| {
            let age = age_in_words(session.modified_epoch_millis);
            (
                session_first_request(&session.path).unwrap_or_else(|| session.id.clone()),
                Some(format!(
                    "{age} · {} messages · {}",
                    session.message_count, session.id
                )),
            )
        })
        .collect::<Vec<_>>();
    // Labels must be unique for the picker to tell rows apart.
    let mut used = std::collections::BTreeSet::new();
    let options = options
        .into_iter()
        .map(|(label, notes)| {
            let mut unique = label.clone();
            let mut n = 2;
            while !used.insert(unique.clone()) {
                unique = format!("{label} ({n})");
                n += 1;
            }
            (unique, notes)
        })
        .collect::<Vec<_>>();
    Ok(
        match ask::pick_filtered("Resume a session (type to filter)", &options, 0)? {
            ask::Pick::Index(index) => Some(sessions[index].path.display().to_string()),
            ask::Pick::Typed(text) => Some(text),
            ask::Pick::Cancelled => None,
        },
    )
}

/// The first real request in a session file (a greeting such as "hello"
/// is skipped when something longer follows), on one line.
pub(crate) fn session_first_request(path: &Path) -> Option<String> {
    let mut first = None;
    let file = fs::File::open(path).ok()?;
    for line in io::BufRead::lines(io::BufReader::new(file)).take(400) {
        let Ok(line) = line else { continue };
        let Ok(record) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let text = match record["type"].as_str() {
            Some("prompt_history") => record["text"].as_str(),
            Some("message") if record["message"]["role"] == "user" => {
                record["message"]["blocks"][0]["text"].as_str()
            }
            _ => None,
        };
        if let Some(text) = text.filter(|text| !text.trim().is_empty() && !text.starts_with('<')) {
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let line: String = line.chars().take(90).collect();
            if line.split_whitespace().count() >= 3 {
                return Some(line);
            }
            first.get_or_insert(line);
        }
    }
    first
}

pub(crate) fn list_managed_sessions(
) -> Result<Vec<ManagedSessionSummary>, Box<dyn std::error::Error>> {
    let store = current_session_store()?;
    let lifecycle = classify_session_lifecycle_for(store.workspace_root());
    Ok(store
        .list_sessions()
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?
        .into_iter()
        .map(|session| ManagedSessionSummary {
            id: session.id,
            path: session.path,
            created_at_ms: session.created_at_ms,
            updated_at_ms: session.updated_at_ms,
            modified_epoch_millis: session.modified_epoch_millis,
            message_count: session.message_count,
            parent_session_id: session.parent_session_id,
            branch_name: session.branch_name,
            lifecycle: lifecycle.clone(),
        })
        .collect())
}

pub(crate) fn latest_managed_session() -> Result<ManagedSessionSummary, Box<dyn std::error::Error>>
{
    let store = current_session_store()?;
    let lifecycle = classify_session_lifecycle_for(store.workspace_root());
    let session = store
        .latest_session()
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    Ok(ManagedSessionSummary {
        id: session.id,
        path: session.path,
        created_at_ms: session.created_at_ms,
        updated_at_ms: session.updated_at_ms,
        modified_epoch_millis: session.modified_epoch_millis,
        message_count: session.message_count,
        parent_session_id: session.parent_session_id,
        branch_name: session.branch_name,
        lifecycle,
    })
}

pub(crate) fn load_session_reference(
    reference: &str,
) -> Result<(SessionHandle, Session), Box<dyn std::error::Error>> {
    load_session_reference_excluding(reference, None)
}

pub(crate) fn load_session_reference_excluding(
    reference: &str,
    exclude_id: Option<&str>,
) -> Result<(SessionHandle, Session), Box<dyn std::error::Error>> {
    let store = current_session_store()?;
    let loaded = store
        .load_session_excluding(reference, exclude_id)
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?;
    Ok((
        SessionHandle {
            id: loaded.handle.id,
            path: loaded.handle.path,
        },
        loaded.session,
    ))
}

pub(crate) fn delete_managed_session(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !path.exists() {
        return Err(format!("session file does not exist: {}", path.display()).into());
    }
    fs::remove_file(path)?;
    // Its full transcript and a running turn's steps go with it.
    let _ = fs::remove_file(runtime::transcript_path(path));
    let _ = fs::remove_file(runtime::inflight_path(path));
    Ok(())
}

pub(crate) fn confirm_session_deletion(session_id: &str) -> bool {
    print!("Delete session '{session_id}'? This cannot be undone. [y/N]: ");
    io::stdout().flush().unwrap_or(());
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim(), "y" | "Y" | "yes" | "Yes" | "YES")
}

pub(crate) fn session_details_json(sessions: &[ManagedSessionSummary]) -> Vec<serde_json::Value> {
    sessions
        .iter()
        .map(|session| {
            serde_json::json!({
                "id": session.id,
                "path": session.path.display().to_string(),
                "message_count": session.message_count,
                "created_at_ms": session.created_at_ms,
                "updated_at_ms": session.updated_at_ms,
                "modified_epoch_millis": session.modified_epoch_millis,
                "parent_session_id": session.parent_session_id,
                "branch_name": session.branch_name,
                "lifecycle": session.lifecycle.json_value(),
            })
        })
        .collect()
}

pub(crate) fn session_exists_json(
    target: &str,
    active_session_id: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let handle = create_managed_session_handle(target)?;
    let resolved = resolve_session_reference(target).ok();
    let exists = resolved.is_some();
    let resolved_id = resolved
        .as_ref()
        .map_or(target, |handle| handle.id.as_str());
    Ok(serde_json::json!({
        "kind": "session_exists",
        "action": "exists",
        "status": "ok",
        "session_id": resolved_id,
        "session": target,
        "requested": target,
        "exists": exists,
        "active": resolved_id == active_session_id,
        "path": resolved
            .as_ref()
            .map(|handle| handle.path.display().to_string()),
        "candidate_path": handle.path.display().to_string(),
    }))
}

pub(crate) fn run_resumed_session_command(
    session_path: &Path,
    session: &Session,
    action: Option<&str>,
    target: Option<&str>,
) -> Result<ResumeCommandOutcome, Box<dyn std::error::Error>> {
    match action {
        None | Some("list") => {
            let sessions = list_managed_sessions().unwrap_or_default();
            let session_ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
            let active_id = session.session_id.clone();
            let text = render_session_list(&active_id).unwrap_or_else(|e| format!("error: {e}"));
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(text),
                json: Some(serde_json::json!({
                    "kind": "sessions",
                    "status": "ok",
                    "action": "list",
                    "sessions": session_ids,
                    "session_details": session_details_json(&sessions),
                    "active": active_id,
                })),
            })
        }
        Some("exists") => {
            let Some(target) = target else {
                return Err("/session exists requires a session id.\nUsage: claw --resume <session> /session exists <session-id>".into());
            };
            let value = session_exists_json(target, &session.session_id)?;
            let exists = value
                .get("exists")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format!(
                    "Session exists\n  Session          {}\n  Exists           {}",
                    target,
                    if exists { "yes" } else { "no" }
                )),
                json: Some(value),
            })
        }
        Some("delete") => {
            let Some(target) = target else {
                return Err("/session delete requires a session id.\nUsage: claw --resume <session> /session delete <session-id> --force".into());
            };
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format!(
                    "delete: confirmation required; rerun with /session delete {target} --force"
                )),
                json: Some(serde_json::json!({
                    "kind": "error",
                    "error": "confirmation required",
                    "hint": format!("rerun with /session delete {target} --force"),
                    "session_id": target,
                })),
            })
        }
        Some("delete-force") => {
            let Some(target) = target else {
                return Err("/session delete requires a session id.\nUsage: claw --resume <session> /session delete <session-id> --force".into());
            };
            let handle = resolve_session_reference(target)?;
            if handle.id == session.session_id || handle.path == session_path {
                return Err(format!(
                    "delete: refusing to delete the active session '{}'. Resume or switch to another session first.",
                    handle.id
                )
                .into());
            }
            delete_managed_session(&handle.path)?;
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format!(
                    "Session deleted\n  Deleted session  {}\n  File             {}",
                    handle.id,
                    handle.path.display(),
                )),
                json: Some(serde_json::json!({
                    "kind": "session_delete",
                    "action": "delete",
                    "status": "ok",
                    "deleted": true,
                    "session_id": handle.id,
                    "path": handle.path.display().to_string(),
                })),
            })
        }
        // #113: /session switch and /session fork require an interactive REPL —
        // return structured JSON instead of a raw error so resume callers can
        // detect the limitation programmatically.
        Some(switch_or_fork @ ("switch" | "fork")) => Ok(ResumeCommandOutcome {
            session: session.clone(),
            message: Some(format!(
                "/session {switch_or_fork} requires an interactive REPL.\nUsage: claw (then /session {switch_or_fork} <id>)"
            )),
            json: Some(serde_json::json!({
                "kind": "error",
                "error_kind": "unsupported_resumed_command",
                "status": "error",
                "action": switch_or_fork,
                "error": format!("/session {switch_or_fork} requires an interactive REPL"),
                "hint": format!("Start a new claw session and use /session {switch_or_fork} <id> interactively"),
            })),
        }),
        Some(other) => Err(format!("unsupported_resumed_command: /session {other} is not supported in resume mode.\nSupported: list, exists, delete").into()),
    }
}

pub(crate) fn render_session_list(
    active_session_id: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let sessions = list_managed_sessions()?;
    let mut lines = vec![
        "Sessions".to_string(),
        format!("  Directory         {}", sessions_dir()?.display()),
    ];
    if sessions.is_empty() {
        lines.push("  No managed sessions saved yet.".to_string());
        return Ok(lines.join("\n"));
    }
    for session in sessions {
        let marker = if session.id == active_session_id {
            "● current"
        } else {
            "○ saved"
        };
        let lineage = match (
            session.branch_name.as_deref(),
            session.parent_session_id.as_deref(),
        ) {
            (Some(branch_name), Some(parent_session_id)) => {
                format!(" branch={branch_name} from={parent_session_id}")
            }
            (None, Some(parent_session_id)) => format!(" from={parent_session_id}"),
            (Some(branch_name), None) => format!(" branch={branch_name}"),
            (None, None) => String::new(),
        };
        lines.push(format!(
            "  {id:<20} {marker:<10} lifecycle={lifecycle} msgs={msgs:<4} modified={modified}{lineage} path={path}",
            id = session.id,
            lifecycle = session.lifecycle.signal(),
            msgs = session.message_count,
            modified = format_session_modified_age(session.modified_epoch_millis),
            lineage = lineage,
            path = session.path.display(),
        ));
    }
    Ok(lines.join("\n"))
}

/// #449: credentials-free session list that works without API keys.
/// `claw session list --output-format json` should work in CI/offline.
pub(crate) fn run_session_list(
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let sessions = list_managed_sessions().unwrap_or_default();
    let session_ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
    let session_details = session_details_json(&sessions);
    match output_format {
        CliOutputFormat::Text => {
            let text = render_session_list("").unwrap_or_else(|e| format!("error: {e}"));
            println!("{text}");
        }
        CliOutputFormat::Json => {
            println!(
                "{}",
                serde_json::json!({
                    "kind": "sessions",
                    "status": "ok",
                    "action": "list",
                    "sessions": session_ids,
                    "session_details": session_details,
                    "active": serde_json::Value::Null,
                })
            );
        }
    }
    Ok(())
}

pub(crate) fn format_session_modified_age(modified_epoch_millis: u128) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map_or(modified_epoch_millis, |duration| duration.as_millis());
    let delta_seconds = now
        .saturating_sub(modified_epoch_millis)
        .checked_div(1_000)
        .unwrap_or_default();
    match delta_seconds {
        0..=4 => "just-now".to_string(),
        5..=59 => format!("{delta_seconds}s-ago"),
        60..=3_599 => format!("{}m-ago", delta_seconds / 60),
        3_600..=86_399 => format!("{}h-ago", delta_seconds / 3_600),
        _ => format!("{}d-ago", delta_seconds / 86_400),
    }
}

pub(crate) fn write_session_clear_backup(
    session: &Session,
    session_path: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let backup_path = session_clear_backup_path(session_path);
    session.save_to_path(&backup_path)?;
    Ok(backup_path)
}

pub(crate) fn session_clear_backup_path(session_path: &Path) -> PathBuf {
    let timestamp = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map_or(0, |duration| duration.as_millis());
    let file_name = session_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("session.jsonl");
    session_path.with_file_name(format!("{file_name}.before-clear-{timestamp}.bak"))
}
