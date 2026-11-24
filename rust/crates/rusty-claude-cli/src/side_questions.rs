//! Side questions (/btw) during a turn, instruction-file changes and time notices.

#[allow(clippy::wildcard_imports)]
use super::*;

/// The last request a REPL turn sent to the model, and the client that sent
/// it: what a `/btw` asked during the turn is answered from.
pub(crate) static SIDE_CONTEXT: Mutex<Option<(ApiProviderClient, MessageRequest)>> =
    Mutex::new(None);

pub(crate) fn remember_for_side_questions(client: &ApiProviderClient, request: &MessageRequest) {
    *SIDE_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some((client.clone(), request.clone()));
}

/// A slash command typed while a reply runs (like Claude Code). The ones
/// that only show something or change the view run at once; the ones that
/// need the session (`/model`, `/compact`, `/cost`, …) return false and run
/// when the reply ends.
pub(crate) fn run_command_during_turn(line: &str) -> bool {
    let command = match SlashCommand::parse(line) {
        Ok(Some(command)) => command,
        Ok(None) => return false,
        Err(error) => {
            eprintln!("{error}");
            return true;
        }
    };
    let result: Result<(), Box<dyn std::error::Error>> = match command {
        SlashCommand::Help => {
            println!("{}", render_repl_help());
            Ok(())
        }
        SlashCommand::Keybindings => LiveCli::run_keybindings().map(drop),
        SlashCommand::Focus { mode } => LiveCli::run_focus(mode.as_deref()).map(drop),
        SlashCommand::DiffPanel { mode } => LiveCli::run_diff_panel(mode.as_deref()).map(drop),
        SlashCommand::Color { color } => LiveCli::run_color(color.as_deref()).map(drop),
        SlashCommand::ScrollSpeed { rows } => LiveCli::run_scroll_speed(rows.as_deref()).map(drop),
        SlashCommand::ListAgents => LiveCli::run_list_agents().map(drop),
        SlashCommand::Stop { id } => LiveCli::run_stop(id.as_deref()).map(drop),
        SlashCommand::Tasks { args } => {
            LiveCli::run_tasks(args.as_deref());
            Ok(())
        }
        // `/learn now` reviews the conversation, so it waits for the reply.
        SlashCommand::Learn { ref args }
            if args.as_deref().is_some_and(|args| args.trim() == "now") =>
        {
            return false;
        }
        SlashCommand::Learn { args } => {
            println!("{}", learning::run_command(args.as_deref(), &[]));
            Ok(())
        }
        SlashCommand::Todos => {
            println!("{}", tools::render_todo_list());
            Ok(())
        }
        SlashCommand::Theme { name } => {
            LiveCli::run_theme(name.as_deref());
            Ok(())
        }
        SlashCommand::Hooks { .. } => LiveCli::run_hooks(),
        SlashCommand::Config { section } => LiveCli::print_config(section.as_deref()),
        SlashCommand::Diff { mode } => LiveCli::print_diff(mode.as_deref()),
        SlashCommand::Version => {
            LiveCli::print_version(CliOutputFormat::Text);
            Ok(())
        }
        SlashCommand::Sandbox => {
            LiveCli::print_sandbox_status();
            Ok(())
        }
        SlashCommand::Agents { args } => {
            LiveCli::print_agents(args.as_deref(), CliOutputFormat::Text)
        }
        SlashCommand::Skills { args }
            if matches!(
                classify_skills_slash_command(args.as_deref()),
                SkillSlashDispatch::Local
            ) =>
        {
            LiveCli::print_skills(args.as_deref(), CliOutputFormat::Text)
        }
        SlashCommand::Unknown(name) => {
            eprintln!("{}", format_unknown_slash_command(&name));
            Ok(())
        }
        _ => return false,
    };
    if let Err(error) = result {
        eprintln!("error: {error}");
    }
    true
}

/// `/btw` typed while a turn runs: answered at once on its own thread from
/// the conversation as last sent to the model, without tools, while the
/// task goes on (as in Claude Code). The answer is printed as it arrives.
pub(crate) fn answer_side_question_now(question: String) {
    std::thread::spawn(move || {
        let answer = side_answer_from_last_request(&question)
            .unwrap_or_else(|error| format!("(could not answer the side question: {error})"));
        runtime::turn_keys::push_side_answer(question, answer);
    });
}

pub(crate) fn side_answer_from_last_request(question: &str) -> Result<String, String> {
    let (client, mut request) = SIDE_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .ok_or("nothing has been sent to the model yet")?;
    request.tools = None;
    request.tool_choice = None;
    request.stream = false;
    request.max_tokens = request.max_tokens.min(8_192);
    // The question goes in a message of its own, after a note that the task
    // is under way: appended to the task's last message, local models
    // carried on with the task (writing its tool call out as text).
    if request
        .messages
        .last()
        .is_some_and(|last| last.role == "user")
    {
        request.messages.push(InputMessage {
            role: "assistant".to_string(),
            content: vec![InputContentBlock::Text {
                text: "(Working on the task above; it is still running.)".to_string(),
            }],
        });
    }
    request.messages.push(InputMessage {
        role: "user".to_string(),
        content: vec![InputContentBlock::Text {
            text: claude_commands::btw_prompt(question),
        }],
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let model = request.model.clone();
    let answer = side_task_text(&runtime, request, Some((&model, &client)))?;
    let answer = without_tool_call_markup(&answer);
    if answer.is_empty() {
        return Err("the model did not answer it (it went on with the task instead)".to_string());
    }
    Ok(answer)
}

/// The instruction files as the system prompt has them, to report edits.
pub(crate) static INSTRUCTION_WATCH: Mutex<Option<runtime::InstructionWatch>> = Mutex::new(None);

/// Starts watching the instruction files (at REPL start, when the system
/// prompt is built).
pub(crate) fn watch_instruction_files() {
    if let Ok(cwd) = env::current_dir() {
        *INSTRUCTION_WATCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(runtime::InstructionWatch::new(&cwd));
    }
}

/// A reminder about instruction files edited since the last turn.
pub(crate) fn instruction_changes() -> Option<String> {
    let cwd = env::current_dir().ok()?;
    INSTRUCTION_WATCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()?
        .changes(&cwd)
}

/// When the last user message was sent, and when the time was last told.
pub(crate) static TIME_TOLD: Mutex<(Option<SystemTime>, Option<SystemTime>)> =
    Mutex::new((None, None));

/// The time reminder for this user message, when the time was not told in
/// the last [`runtime::TIME_REMINDER_EVERY`].
pub(crate) fn time_notice() -> Option<String> {
    let mut told = TIME_TOLD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = SystemTime::now();
    let (last_message, last_told) = *told;
    told.0 = Some(now);
    let due = last_told
        .and_then(|at| at.elapsed().ok())
        .is_none_or(|since| since >= runtime::TIME_REMINDER_EVERY);
    if !due {
        return None;
    }
    told.1 = Some(now);
    Some(runtime::time_reminder(last_message))
}

/// Which subdirectories' instruction files this session has loaded (see
/// [`runtime::context_hints`]); kept across turns, which each get a new
/// runtime.
pub(crate) fn session_context_hints() -> Arc<Mutex<runtime::context_hints::ContextHints>> {
    static HINTS: OnceLock<Arc<Mutex<runtime::context_hints::ContextHints>>> = OnceLock::new();
    HINTS
        .get_or_init(|| {
            let cwd = env::current_dir().unwrap_or_default();
            Arc::new(Mutex::new(runtime::context_hints::ContextHints::new(&cwd)))
        })
        .clone()
}

/// Setting `verifyOnStop` (default on; `CLAW_VERIFY_ON_STOP=0` turns it
/// off): a turn that edited code is reminded once to check it before it
/// ends.
pub(crate) fn verify_on_stop_enabled() -> bool {
    if let Ok(value) = env::var("CLAW_VERIFY_ON_STOP") {
        return !matches!(value.trim(), "0" | "false" | "off" | "no");
    }
    runtime::read_user_setting_value("verifyOnStop")
        .and_then(|value| value.as_bool())
        .unwrap_or(true)
}

/// `text` without the tool calls a local model writes out as text
/// (`<tool_call>…</tool_call>`, `<function=…>…</function>`), trimmed.
pub(crate) fn without_tool_call_markup(text: &str) -> String {
    let mut out = text.to_string();
    for (open, close) in [
        ("<tool_call>", "</tool_call>"),
        ("<function=", "</function>"),
    ] {
        while let Some(start) = out.find(open) {
            let end = out[start..]
                .find(close)
                .map_or(out.len(), |end| start + end + close.len());
            out.replace_range(start..end, "");
        }
    }
    out.trim().to_string()
}
