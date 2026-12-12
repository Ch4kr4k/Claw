//! The interactive REPL loop, @-mentions and turn error hints.

#[allow(clippy::wildcard_imports)]
use super::*;

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_repl(
    model: String,
    allowed_tools: Option<AllowedToolSet>,
    permission_mode: PermissionMode,
    base_commit: Option<String>,
    reasoning_effort: Option<String>,
    allow_broad_cwd: bool,
    resume: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    enforce_broad_cwd_policy(allow_broad_cwd, CliOutputFormat::Text)?;
    run_stale_base_preflight(base_commit.as_deref());
    let resolved_model = resolve_repl_model(model)?;
    repl_commands::apply_configured_theme();
    let mut cli = LiveCli::new(resolved_model, true, allowed_tools, permission_mode)?;
    cli.set_reasoning_effort(reasoning_effort);
    cli.checkpoints_enabled = true;
    // Fetch the providers' model lists now, so `/model` opens at once.
    std::thread::spawn(cached_available_models);
    // Count the session for the learning loop's curator, which archives
    // learned skills that have gone unused for many sessions.
    runtime::learning::record_session_start();
    watch_instruction_files();
    ignore_ctrl_c_in_repl();
    // Lets the footer shown during a turn follow terminal resizes.
    runtime::turn_keys::set_terminal_size_probe(|| {
        crossterm::terminal::size()
            .ok()
            .map(|(cols, rows)| (rows, cols))
    });
    // Full-screen mode (like Claude Code's): the conversation scrolls inside
    // claw and the input box stays at the bottom. CLAW_FULLSCREEN=0 keeps
    // the inline view. The guard gives the window back on the way out.
    claude_commands::apply_saved_settings();
    let fullscreen = claude_commands::Fullscreen::start();
    if runtime::read_user_setting("viewMode").as_deref() == Some("focus") {
        runtime::turn_keys::screen::set_focus(true);
    }
    runtime::turn_keys::screen::set_copy_handler(repl_commands::copy_selection);
    tools::local_tools::set_mcp_waiter(mcp_wait_report);
    tools::local_tools::set_background_sessions_provider(background_session_rows);
    runtime::turn_keys::set_side_question_handler(answer_side_question_now);
    runtime::turn_keys::set_command_handler(run_command_during_turn);
    let mut editor =
        input::LineEditor::new("❯ ", cli.repl_completion_candidates().unwrap_or_default());
    println!("{}", cli.startup_banner());
    println!("{}", format_connected_line(&cli.model));
    if let Some(session) = resume {
        cli.resume_session(Some(session))?;
    } else if let Some(hint) = sessions::recent_session_hint(&cli.session.id) {
        println!("{hint}");
    }
    // Commands run without a terminal; ssh asks for key passphrases here.
    runtime::askpass::set_prompter(ask::ask_secret);

    loop {
        // The agent ended the session (EndConversation).
        if let Some(reason) = tools::local_tools::take_end_conversation() {
            println!(
                "  {TOOL_DIM_STYLE}⎿ the assistant ended the conversation: {reason}{STYLE_RESET}"
            );
            cli.persist_session()?;
            break;
        }
        editor.set_completions(cli.repl_completion_candidates().unwrap_or_default());
        claude_commands::announce_finished_background();
        learning::print_notices();
        // A goal saved with this session (after a restart or `/resume`).
        cli.sync_goal_with_session();
        // `/btw` asked during the last turn: wait (briefly) for answers still
        // on their way, then show them. Full-screen mode prints them
        // whenever they arrive, so the prompt need not wait.
        if !runtime::turn_keys::screen::active() {
            runtime::turn_keys::wait_for_side_answers(Duration::from_secs(60));
        }
        runtime::turn_keys::print_side_answers();
        cli.refresh_footer_status();
        // Prompts queued with Enter while the last reply ran go first.
        let outcome = match runtime::turn_keys::take_queued() {
            Some(queued) => {
                editor.echo_queued(&queued)?;
                input::ReadOutcome::Submit(queued)
            }
            None => editor.read_line()?,
        };
        // Shift+Tab pressed at the prompt: the status line already shows the
        // new mode; switch to it before the input runs.
        if let Err(error) = cli.cycle_permission_mode_by(runtime::turn_keys::take_mode_presses()) {
            eprintln!("error: {error}");
        }
        match outcome {
            input::ReadOutcome::Submit(input) => {
                let trimmed = input.trim().to_string();
                if trimmed.is_empty() {
                    continue;
                }
                if matches!(trimmed.as_str(), "/exit" | "/quit") {
                    cli.reflect_before_exit();
                    cli.persist_session()?;
                    break;
                }
                match SlashCommand::parse(&trimmed) {
                    Ok(Some(SlashCommand::Exit)) => {
                        cli.reflect_before_exit();
                        cli.persist_session()?;
                        break;
                    }
                    Ok(Some(command)) => {
                        // A failed command is no reason to end the session.
                        match cli.handle_repl_command(command) {
                            Ok(true) => cli.persist_session()?,
                            Ok(false) => {}
                            Err(error) => eprintln!("error: {error}"),
                        }
                        continue;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        eprintln!("{error}");
                        continue;
                    }
                }
                // `# note` saves a one-line note to AGENTS.md. Only a single
                // line, so pasted markdown with `#` headings is still a prompt.
                if let Some(note) = trimmed.strip_prefix('#') {
                    if !trimmed.contains('\n') && !note.starts_with('#') {
                        editor.push_history(input);
                        if let Err(error) = cli.add_memory_note(note.trim()) {
                            eprintln!("error: {error}");
                        }
                        continue;
                    }
                }
                // `!cmd` runs a shell command right away, like Claude Code's
                // bash mode; its output becomes context for the next prompt.
                if let Some(command) = trimmed.strip_prefix('!') {
                    editor.push_history(input);
                    cli.record_prompt_history(&trimmed);
                    if let Err(error) = cli.run_shell_escape(command.trim()) {
                        eprintln!("error: {error}");
                    }
                    continue;
                }
                // Bare-word skill dispatch: if the first token of the input
                // matches a known skill name, invoke it as `/skills <input>`
                // rather than forwarding raw text to the LLM (ROADMAP #36).
                let cwd = std::env::current_dir().unwrap_or_default();
                if let Some(prompt) = try_resolve_bare_skill_prompt(&cwd, &trimmed) {
                    editor.push_history(input);
                    cli.record_prompt_history(&trimmed);
                    report_repl_turn_error(cli.run_turn(&prompt));
                    continue;
                }
                editor.push_history(input);
                cli.record_prompt_history(&trimmed);
                let prompt = expand_at_mentions(&trimmed, &cwd);
                cli.sync_goal_with_session();
                report_repl_turn_error(cli.run_turn(&prompt));
                // An active `/goal` keeps the work going after the reply.
                if cli.goal.is_some() {
                    cli.pursue_goal();
                }
            }
            input::ReadOutcome::Cancel => {}
            input::ReadOutcome::Wake => {
                // A scheduled prompt came due (CronCreate, a self-paced
                // /loop's ScheduleWakeup): run it as a turn.
                let due = runtime::scheduler::global_scheduler().take_due();
                for prompt in &due {
                    let label = if prompt.source == "wakeup" {
                        "loop wake-up".to_string()
                    } else {
                        format!("scheduled task {}", prompt.source)
                    };
                    println!(
                        "  {TOOL_DIM_STYLE}⎿ {label}: {}{STYLE_RESET}",
                        prompt.prompt.lines().next().unwrap_or("")
                    );
                    let text = if prompt.source == "wakeup" {
                        claude_commands::self_paced_loop_prompt(&prompt.prompt)
                    } else {
                        prompt.prompt.clone()
                    };
                    report_repl_turn_error(cli.run_turn(&text));
                }
                // A background shell, agent or monitor reported while the
                // prompt was idle: resume the agent with it, like Claude Code.
                if due.is_empty() || runtime::global_background_jobs().has_notices() {
                    println!("  {TOOL_DIM_STYLE}⎿ background task reported, resuming{STYLE_RESET}");
                    report_repl_turn_error(cli.run_turn(BACKGROUND_WAKE_PROMPT));
                }
            }
            input::ReadOutcome::Exit => {
                cli.reflect_before_exit();
                cli.persist_session()?;
                break;
            }
        }
    }

    runtime::global_background_jobs().kill_all();
    runtime::askpass::cleanup();
    // Back on the normal screen first, or the line vanishes with claw's.
    drop(fullscreen);
    println!(
        "{TOOL_DIM_STYLE}Resume this session with: claw --resume {}{STYLE_RESET}",
        cli.session.id
    );
    Ok(())
}

/// The permission mode Shift+Tab switches to: read-only -> workspace-write
/// -> danger-full-access -> read-only.
pub(crate) fn next_permission_mode(mode: &str) -> &'static str {
    match mode {
        "read-only" => "workspace-write",
        "workspace-write" => "danger-full-access",
        _ => "read-only",
    }
}

/// The status line's mode indicator and its colour, like Claude Code's.
pub(crate) fn permission_mode_indicator(mode: &str) -> (&'static str, &'static str) {
    match mode {
        "read-only" => ("⏸ plan mode on", "\x1b[36m"),
        "workspace-write" => ("⏵⏵ auto mode on", "\x1b[33m"),
        _ => ("⏵⏵ bypass permissions on", "\x1b[31m"),
    }
}

/// Section of AGENTS.md that `# note` lines are added under.
pub(crate) const MEMORY_NOTES_HEADING: &str = "## Notes added with #";

/// Largest file attached with `@path`; beyond it the model is told to read
/// the rest with `read_file`.
pub(crate) const AT_MENTION_MAX_CHARS: usize = 12_000;

/// `@path` in a prompt attaches that file (or a directory listing), like
/// Claude Code. Tokens that are not existing paths (`@someone`, emails)
/// stay plain text. Prints one dim line per attachment.
pub(crate) fn expand_at_mentions(prompt: &str, cwd: &Path) -> String {
    let mut attachments = Vec::new();
    let mut seen = BTreeSet::new();
    for token in prompt.split_whitespace() {
        let Some(raw) = token.strip_prefix('@') else {
            continue;
        };
        let raw = raw.trim_end_matches([',', '.', ';', ':', ')', '!', '?']);
        if raw.is_empty() {
            continue;
        }
        let expanded = match raw.strip_prefix("~/") {
            Some(rest) => env::var_os("HOME")
                .map_or_else(|| PathBuf::from(raw), |home| PathBuf::from(home).join(rest)),
            None => PathBuf::from(raw),
        };
        let path = if expanded.is_absolute() {
            expanded
        } else {
            cwd.join(expanded)
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let (body, summary) = if path.is_dir() {
            let mut names = match fs::read_dir(&path) {
                Ok(entries) => entries
                    .filter_map(Result::ok)
                    .map(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if entry.path().is_dir() {
                            format!("{name}/")
                        } else {
                            name
                        }
                    })
                    .collect::<Vec<_>>(),
                Err(_) => continue,
            };
            names.sort();
            let summary = format!("{} entries", names.len());
            (names.join("\n"), summary)
        } else if path.is_file() {
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if bytes.contains(&0) {
                (
                    "(binary file, not attached)".to_string(),
                    "binary".to_string(),
                )
            } else {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let lines = text.lines().count();
                if text.len() > AT_MENTION_MAX_CHARS {
                    let mut end = AT_MENTION_MAX_CHARS;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    (
                        format!(
                            "{}\n[truncated at {end} of {} characters; read the rest with read_file]",
                            &text[..end],
                            text.len()
                        ),
                        format!("{lines} lines, truncated"),
                    )
                } else {
                    (text, format!("{lines} lines"))
                }
            }
        } else {
            continue;
        };
        println!(
            "  {TOOL_DIM_STYLE}attached:{STYLE_RESET} {} {TOOL_DIM_STYLE}({summary}){STYLE_RESET}",
            path.display()
        );
        attachments.push(format!(
            "Contents of {} (attached with @):\n```\n{}\n```",
            path.display(),
            body.trim_end()
        ));
    }
    if attachments.is_empty() {
        return prompt.to_string();
    }
    format!("{prompt}\n\n{}", attachments.join("\n\n"))
}

/// A failed request must not end the REPL; report it and keep the prompt
/// available for `/retry`.
pub(crate) fn report_repl_turn_error(result: Result<(), Box<dyn std::error::Error>>) {
    if let Err(error) = result {
        eprintln!("error: {error}");
        if let Some(hint) = timeout_hint(&error.to_string()) {
            eprintln!("{hint}");
        }
        if let Some(hint) = credits_hint(&error.to_string()) {
            eprintln!("{hint}");
        }
        eprintln!("The request failed. /retry sends it again.");
    }
}

/// Explains a timed-out model request: the server sent nothing for longer
/// than `CLAW_API_REQUEST_TIMEOUT`, which slow local models hit while writing
/// a large tool call (Ollama sends a tool call only once it is complete).
pub(crate) fn timeout_hint(error: &str) -> Option<&'static str> {
    error.contains("timed out").then_some(
        "The model sent nothing for longer than the API timeout. Local models do this \
         while generating a long tool call, such as writing a big file. Raise \
         CLAW_API_REQUEST_TIMEOUT (seconds), or ask for the file in smaller parts.",
    )
}

/// A 402 from the provider: the model costs money and the account cannot pay
/// for the request (OpenRouter with no credits bought, or a spent limit).
pub(crate) fn credits_hint(error: &str) -> Option<&'static str> {
    (error.contains("402") && (error.contains("credits") || error.contains("Payment"))).then_some(
        "This model is paid and the provider account has no credits left for it. \
         Pick a free model with /model (the list marks them; OpenRouter's end in \
         :free), or add credits at the provider.",
    )
}
