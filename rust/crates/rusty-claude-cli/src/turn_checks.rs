//! Checks around a turn

#[allow(clippy::wildcard_imports)]
use super::*;

/// Detect if the current working directory is "broad" (home directory or
/// filesystem root). Returns the cwd path if broad, None otherwise.
pub(crate) fn detect_broad_cwd() -> Option<PathBuf> {
    let Ok(cwd) = env::current_dir() else {
        return None;
    };
    let is_home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .is_some_and(|h| Path::new(&h) == cwd);
    let is_root = cwd.parent().is_none();
    if is_home || is_root {
        Some(cwd)
    } else {
        None
    }
}

/// Enforce the broad-CWD policy: when running from home or root, either
/// require the --allow-broad-cwd flag, or prompt for confirmation (interactive),
/// or exit with an error (non-interactive).
pub(crate) fn enforce_broad_cwd_policy(
    allow_broad_cwd: bool,
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    if allow_broad_cwd {
        return Ok(());
    }
    let Some(cwd) = detect_broad_cwd() else {
        return Ok(());
    };

    let is_interactive = io::stdin().is_terminal();

    if is_interactive {
        // Interactive mode: print warning and ask for confirmation
        eprintln!(
            "Warning: claw is running from a very broad directory ({}).\n\
             The agent can read and search everything under this path.\n\
             Consider running from inside your project: cd /path/to/project && claw",
            cwd.display()
        );
        eprint!("Continue anyway? [y/N]: ");
        io::stderr().flush()?;

        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let trimmed = input.trim().to_lowercase();
        if trimmed != "y" && trimmed != "yes" {
            eprintln!("Aborted.");
            std::process::exit(0);
        }
        Ok(())
    } else {
        // Non-interactive mode: exit with error (JSON or text)
        let message = format!(
            "claw is running from a very broad directory ({}). \
             The agent can read and search everything under this path. \
             Use --allow-broad-cwd to proceed anyway, \
             or run from inside your project: cd /path/to/project && claw",
            cwd.display()
        );
        match output_format {
            CliOutputFormat::Json => {
                println!(
                    "{}",
                    serde_json::json!({
                        "kind": "broad_cwd",
                        "action": "abort",
                        "status": "error",
                        "error_kind": "broad_cwd",
                        "error": message,
                        "hint": "Change to a more specific project directory, or use --cwd to set the workspace root.",
                        "exit_code": 1,
                    })
                );
            }
            CliOutputFormat::Text => {
                eprintln!("error: {message}");
            }
        }
        std::process::exit(1);
    }
}

pub(crate) fn stale_base_state_for(cwd: &Path, flag_value: Option<&str>) -> BaseCommitState {
    let source = resolve_expected_base(flag_value, cwd);
    check_base_commit(cwd, source.as_ref())
}

pub(crate) fn stale_base_json_value(state: &BaseCommitState) -> serde_json::Value {
    match state {
        BaseCommitState::Matches => json!({"status": "matches", "fresh": true}),
        BaseCommitState::Diverged { expected, actual } => json!({
            "status": "diverged",
            "fresh": false,
            "expected": expected,
            "actual": actual,
        }),
        BaseCommitState::NoExpectedBase => json!({"status": "no_expected_base", "fresh": null}),
        BaseCommitState::NotAGitRepo => json!({"status": "not_git_repo", "fresh": null}),
    }
}

pub(crate) fn run_stale_base_preflight(flag_value: Option<&str>) {
    let Ok(cwd) = env::current_dir() else {
        return;
    };
    let state = stale_base_state_for(&cwd, flag_value);
    if let Some(warning) = format_stale_base_warning(&state) {
        eprintln!("{warning}");
    }
}

/// The prompt for a turn started because a background job finished; the
/// notices themselves are prepended by `with_job_notices`.
/// How many times LeanGate sends type errors back before letting a turn end.
pub(crate) const LEAN_GATE_ROUNDS: usize = 2;

/// Most images in one reply that are checked.
pub(crate) const MAX_CHECKED_IMAGES: usize = 8;

/// After a turn: the reply's Markdown images that do not load (a web
/// address that fails or is not an image, a missing file), as a request to
/// the model to replace them; `None` when they all load. Models guessed
/// image addresses (a Wikimedia path with the wrong hash directory), and
/// the app showed nothing where the picture should be.
pub(crate) fn image_check(session: &runtime::Session) -> Option<String> {
    let reply = session
        .messages
        .iter()
        .rev()
        .find(|message| message.role == runtime::MessageRole::Assistant)?
        .blocks
        .iter()
        .filter_map(|block| match block {
            runtime::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let targets = reply_image_targets(&reply)
        .into_iter()
        .take(MAX_CHECKED_IMAGES)
        .collect::<Vec<_>>();
    // All at once: one at a time took up to 15s per image.
    let problems = std::thread::scope(|scope| {
        targets
            .iter()
            .map(|target| scope.spawn(move || image_problem(target)))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|check| check.join().ok().flatten())
            .collect::<Vec<_>>()
    });
    let broken = targets
        .iter()
        .zip(problems)
        .filter_map(|(target, problem)| problem.map(|problem| format!("- {target}: {problem}")))
        .collect::<Vec<_>>();
    if broken.is_empty() {
        return None;
    }
    Some(format!(
        "<system-reminder>\nThese images in your last reply do not load, so the user sees \
         nothing there:\n{}\nDo not guess image addresses. Use an image URL that appears in a \
         page you fetched (WebFetch, or Browser `read`/`eval`), or save the image with Download \
         and show its local path. Then give the reply again with images that load; leave out \
         any you cannot find.\n</system-reminder>",
        broken.join("\n")
    ))
}

/// The targets of the Markdown images (`![alt](target)`) in `text`.
pub(crate) fn reply_image_targets(text: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("![") {
        rest = &rest[start + 2..];
        let Some(close) = rest.find("](") else {
            break;
        };
        rest = &rest[close + 2..];
        // Addresses may hold balanced parentheses (Wikimedia's
        // `ZHAO_LUSI_(…)_P2.jpg`), as Markdown allows.
        let mut depth = 0_usize;
        let Some(end) = rest.char_indices().find_map(|(at, ch)| match ch {
            '(' => {
                depth += 1;
                None
            }
            ')' if depth == 0 => Some(at),
            ')' => {
                depth -= 1;
                None
            }
            _ => None,
        }) else {
            break;
        };
        // `![alt](url "title")`: the address is the first word.
        let target = rest[..end]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['<', '>']);
        if !target.is_empty() && !targets.iter().any(|known| known == target) {
            targets.push(target.to_string());
        }
        rest = &rest[end..];
    }
    targets
}

/// Web images that loaded when checked, so a reply showing them again is
/// not fetched again.
pub(crate) static LOADED_IMAGES: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Why the image at `target` would not show, or `None` when it loads or
/// cannot be told: the same address and agent the app uses, headers only
/// (HEAD, else a one-byte GET). Only a definite failure counts: a missing
/// page (400/403/404/410) or content that is not an image. A rate limit
/// (429), a server error or a timeout says nothing about the address:
/// Wikimedia answered 429 right after the app loaded five good images, and
/// the model was sent to "fix" a picture the user could see.
pub(crate) fn image_problem(target: &str) -> Option<String> {
    if target.starts_with("http://") || target.starts_with("https://") {
        if LOADED_IMAGES
            .lock()
            .is_ok_and(|loaded| loaded.contains(target))
        {
            return None;
        }
        let client = reqwest::blocking::Client::builder()
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) claw-desktop")
            .timeout(Duration::from_secs(15))
            .build()
            .ok()?;
        let mut response = client.head(target).send().ok()?;
        if matches!(response.status().as_u16(), 405 | 501) {
            response = client
                .get(target)
                .header(reqwest::header::RANGE, "bytes=0-0")
                .send()
                .ok()?;
        }
        let status = response.status().as_u16();
        if matches!(status, 400 | 403 | 404 | 410) {
            return Some(format!("HTTP {status}"));
        }
        if !response.status().is_success() {
            return None;
        }
        let kind = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !kind.is_empty() && !kind.starts_with("image/") {
            return Some(format!("not an image (the address returns {kind})"));
        }
        if let Ok(mut loaded) = LOADED_IMAGES.lock() {
            loaded.insert(target.to_string());
        }
        return None;
    }
    if target.starts_with("data:") {
        return None;
    }
    let path = crate::repl_commands::expand_home(target.strip_prefix("file://").unwrap_or(target));
    let Ok(bytes) = std::fs::read(&path) else {
        return Some("no such file".to_string());
    };
    let head = &bytes[..bytes.len().min(512)];
    let image = head.starts_with(b"\x89PNG")
        || head.starts_with(&[0xFF, 0xD8, 0xFF])
        || head.starts_with(b"GIF8")
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP"))
        || String::from_utf8_lossy(head).contains("<svg");
    (!image).then(|| "the file is not an image".to_string())
}

/// Sessions shorter than this many turns are not reflected on at exit.
pub(crate) const REFLECT_MIN_TURNS: u32 = 5;

pub(crate) const BACKGROUND_WAKE_PROMPT: &str =
    "A background task you started has finished (see the \
reminder above). Continue the work it was part of; if nothing is left to do, briefly report \
the result.";
