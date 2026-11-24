//! Resuming a saved session from the command line.

#[allow(clippy::wildcard_imports)]
use super::*;

#[allow(clippy::too_many_lines)]
pub(crate) fn resume_session(
    session_path: &Path,
    commands: &[String],
    output_format: CliOutputFormat,
) {
    let session_reference = session_path.display().to_string();
    let (handle, session) = match load_session_reference(&session_reference) {
        Ok(loaded) => loaded,
        Err(error) => {
            if output_format == CliOutputFormat::Json {
                // #77: classify session load errors for downstream consumers
                let full_message = format!("failed to restore session: {error}");
                let kind = classify_error_kind(&full_message);
                let (short_reason, inline_hint) = split_error_hint(&full_message);
                // #787: fall back to kind-derived hint when message has no \n delimiter
                let hint =
                    inline_hint.or_else(|| fallback_hint_for_error_kind(kind).map(String::from));
                let sessions_dir = sessions_dir().ok().map(|path| path.display().to_string());
                // #819: JSON mode resume errors go to stdout for parity with other
                // non-interactive command guards.
                println!(
                    "{}",
                    serde_json::json!({
                        "kind": kind,
                        "action": "restore",
                        "status": "error",
                        "error_kind": kind,
                        "error": short_reason,
                        "exit_code": 1,
                        "hint": hint,
                        "sessions_dir": sessions_dir,
                    })
                );
            } else {
                eprintln!("failed to restore session: {error}");
            }
            std::process::exit(1);
        }
    };
    let resolved_path = handle.path.clone();

    if commands.is_empty() {
        if output_format == CliOutputFormat::Json {
            println!(
                "{}",
                serde_json::json!({
                    "kind": "restored",
                    "action": "restore",
                    "status": "ok",
                    "session_id": session.session_id,
                    "path": handle.path.display().to_string(),
                    "message_count": session.messages.len(),
                })
            );
        } else {
            println!(
                "Restored session from {} ({} messages).",
                handle.path.display(),
                session.messages.len()
            );
        }
        return;
    }

    let mut session = session;
    for raw_command in commands {
        // Intercept spec commands that have no parse arm before calling
        // SlashCommand::parse — they return Err(SlashCommandParseError) which
        // formats as the confusing circular "Did you mean /X?" message.
        // STUB_COMMANDS covers both completions-filtered stubs and parse-less
        // spec entries; treat both as unsupported in resume mode.
        {
            let cmd_root = raw_command
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("");
            if STUB_COMMANDS.contains(&cmd_root) {
                if output_format == CliOutputFormat::Json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "kind": "unsupported_command",
                            "action": "resume",
                            "status": "error",
                            "error_kind": "unsupported_command",
                            "error": format!("/{cmd_root} is not yet implemented in this build"),
                            "hint": "This command is not available in the current build. Update claw or use a different command.",
                            "exit_code": 2,
                            "command": raw_command,
                        })
                    );
                } else {
                    eprintln!("/{cmd_root} is not yet implemented in this build");
                }
                std::process::exit(2);
            }
        }
        let command = match SlashCommand::parse(raw_command) {
            Ok(Some(command)) => command,
            Ok(None) => {
                if output_format == CliOutputFormat::Json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "kind": "unsupported_resumed_command",
                            "action": "resume",
                            "status": "error",
                            "error_kind": "unsupported_resumed_command",
                            "error": format!("unsupported resumed command: {raw_command}"),
                            "hint": "This command cannot be used with --resume. Use it in an interactive REPL session instead.",
                            "exit_code": 2,
                            "command": raw_command,
                        })
                    );
                } else {
                    eprintln!("unsupported resumed command: {raw_command}");
                }
                std::process::exit(2);
            }
            Err(error) => {
                if output_format == CliOutputFormat::Json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "kind": "cli_parse",
                            "action": "resume",
                            "status": "error",
                            "error_kind": "cli_parse",
                            "error": error.to_string(),
                            "hint": "Run `claw --help` for usage.",
                            "exit_code": 2,
                            "command": raw_command,
                        })
                    );
                } else {
                    eprintln!("{error}");
                }
                std::process::exit(2);
            }
        };
        match run_resume_command(&resolved_path, &session, &command) {
            Ok(ResumeCommandOutcome {
                session: next_session,
                message,
                json,
            }) => {
                session = next_session;
                if output_format == CliOutputFormat::Json {
                    if let Some(value) = json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value)
                                .expect("resume command json output")
                        );
                    } else if let Some(message) = message {
                        println!("{message}");
                    }
                } else if let Some(message) = message {
                    println!("{message}");
                }
            }
            Err(error) => {
                if output_format == CliOutputFormat::Json {
                    // #776: classify + split so wrappers get typed fields instead of
                    // hardcoded "resume_command_error" + prose in the error field
                    let full_error = error.to_string();
                    let error_kind = classify_error_kind(&full_error);
                    let (short_reason, inline_hint) = split_error_hint(&full_error);
                    // #787: fall back to kind-derived hint when error has no \n delimiter
                    let hint = inline_hint
                        .or_else(|| fallback_hint_for_error_kind(error_kind).map(String::from));
                    println!(
                        "{}",
                        serde_json::json!({
                            "kind": error_kind,
                            "action": "resume",
                            "status": "error",
                            "error_kind": error_kind,
                            "error": short_reason,
                            "hint": hint,
                            "exit_code": 2,
                            "command": raw_command,
                        })
                    );
                } else {
                    eprintln!("{error}");
                }
                std::process::exit(2);
            }
        }
    }
}
