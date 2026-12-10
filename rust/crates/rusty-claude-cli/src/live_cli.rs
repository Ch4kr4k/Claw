//! LiveCli

#[allow(clippy::wildcard_imports)]
use super::*;

impl LiveCli {
    pub(crate) fn new(
        model: String,
        enable_tools: bool,
        allowed_tools: Option<AllowedToolSet>,
        permission_mode: PermissionMode,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        // Start the model's local server first: the prompt asks it for its
        // context size.
        runtime::model_server::ensure_for_model(&model);
        // A session in this project, for memory activity ranking.
        runtime::record_session(&env::current_dir().unwrap_or_default());
        let system_prompt = build_system_prompt(&model)?;
        let session_state = new_cli_session()?;
        let session = create_managed_session_handle(&session_state.session_id)?;
        let runtime = build_runtime(
            session_state.with_persistence_path(session.path.clone()),
            &session.id,
            model.clone(),
            true,
            allowed_tools.clone(),
            permission_mode,
        )?;
        let cli = Self {
            model,
            allowed_tools,
            permission_mode,
            system_prompt,
            runtime,
            session,
            prompt_history: Vec::new(),
            reasoning_effort: None,
            plan_mode_previous: None,
            snapshots: None,
            checkpoints_enabled: false,
            turn_failure: None,
            last_failed_prompt: None,
            pending_attachments: Vec::new(),
            last_btw: None,
            goal: None,
            last_goal_met: None,
            goal_session: String::new(),
            goal_fresh: false,
            output_style: claude_commands::saved_output_style(),
            advisor: None,
        };
        cli.persist_session()?;
        remember_workspace();
        Ok(cli)
    }

    pub(crate) fn set_reasoning_effort(&mut self, effort: Option<String>) {
        self.reasoning_effort = effort;
    }

    pub(crate) fn startup_banner(&self) -> String {
        let cwd = env::current_dir().map_or_else(
            |_| "<unknown>".to_string(),
            |path| path.display().to_string(),
        );
        let status = status_context(None).ok();
        let git_branch = status
            .as_ref()
            .and_then(|context| context.git_branch.as_deref())
            .unwrap_or("unknown");
        let workspace = status.as_ref().map_or_else(
            || "unknown".to_string(),
            |context| context.git_summary.headline(),
        );
        let session_path = self.session.path.strip_prefix(Path::new(&cwd)).map_or_else(
            |_| self.session.path.display().to_string(),
            |path| path.display().to_string(),
        );
        format!(
            "\x1b[38;5;196m\
 ██████╗██╗      █████╗ ██╗    ██╗\n\
██╔════╝██║     ██╔══██╗██║    ██║\n\
██║     ██║     ███████║██║ █╗ ██║\n\
██║     ██║     ██╔══██║██║███╗██║\n\
╚██████╗███████╗██║  ██║╚███╔███╔╝\n\
 ╚═════╝╚══════╝╚═╝  ╚═╝ ╚══╝╚══╝\x1b[0m \x1b[38;5;208mCode\x1b[0m\n\n\
  \x1b[2mModel\x1b[0m            {}\n\
  \x1b[2mPermissions\x1b[0m      {}\n\
  \x1b[2mBranch\x1b[0m           {}\n\
  \x1b[2mWorkspace\x1b[0m        {}\n\
  \x1b[2mDirectory\x1b[0m        {}\n\
  \x1b[2mSession\x1b[0m          {}\n\
  \x1b[2mAuto-save\x1b[0m        {}\n\n\
  Type \x1b[1m/help\x1b[0m for commands · \x1b[1m/status\x1b[0m for live context · \x1b[2m/resume latest\x1b[0m jumps back to the newest session · \x1b[1m/diff\x1b[0m then \x1b[1m/commit\x1b[0m to ship · \x1b[2mTab\x1b[0m for workflow completions · \x1b[2mShift+Enter\x1b[0m for newline\n\
  \x1b[1m!\x1b[0mcmd runs a shell command · \x1b[1m#\x1b[0m note saves to AGENTS.md · \x1b[1m@\x1b[0mpath attaches a file · \x1b[2mShift+Tab\x1b[0m permission mode · \x1b[2mCtrl+R\x1b[0m search history",
            self.model,
            permission_mode_title(self.permission_mode.as_str(), risky_commands_always_ask()),
            git_branch,
            workspace,
            cwd,
            self.session.id,
            session_path,
        )
    }

    pub(crate) fn repl_completion_candidates(
        &self,
    ) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        Ok(slash_command_completion_candidates_with_sessions(
            &self.model,
            Some(&self.session.id),
            list_managed_sessions()?
                .into_iter()
                .map(|session| session.id)
                .collect(),
        ))
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn handle_repl_command(
        &mut self,
        command: SlashCommand,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let Some(command) = self.ask_for_argument(command)? else {
            return Ok(false);
        };
        Ok(match command {
            SlashCommand::LocalAction { name, args } => {
                self.run_local_action(name, args.as_deref())?
            }
            SlashCommand::Help => {
                println!("{}", render_repl_help());
                false
            }
            SlashCommand::Status => {
                self.print_status();
                false
            }
            SlashCommand::Bughunter { scope } => {
                self.run_bughunter(scope.as_deref())?;
                false
            }
            SlashCommand::Commit => {
                self.run_commit(None)?;
                false
            }
            SlashCommand::Pr { context } => {
                self.run_pr(context.as_deref())?;
                false
            }
            SlashCommand::Issue { context } => {
                self.run_issue(context.as_deref())?;
                false
            }
            SlashCommand::Ultraplan { task } => self.run_ultraplan(task.as_deref())?,
            SlashCommand::Teleport { target } => {
                Self::run_teleport(target.as_deref())?;
                false
            }
            SlashCommand::Btw { question } => self.run_btw(question.as_deref())?,
            SlashCommand::Fallback { model } => self.set_fallback(model)?,
            SlashCommand::Recap => self.run_recap()?,
            SlashCommand::Color { color } => Self::run_color(color.as_deref())?,
            SlashCommand::Advisor { model } => self.run_advisor(model.as_deref())?,
            SlashCommand::Fork { prompt } => self.run_fork(prompt.as_deref())?,
            SlashCommand::Report { kind, text } => self.run_report(kind, text.as_deref())?,
            SlashCommand::ReloadSkills => Self::run_reload_skills()?,
            SlashCommand::Keybindings => Self::run_keybindings()?,
            SlashCommand::Focus { mode } => Self::run_focus(mode.as_deref())?,
            SlashCommand::DiffPanel { mode } => Self::run_diff_panel(mode.as_deref())?,
            SlashCommand::Background { prompt } => self.run_background(prompt.as_deref())?,
            SlashCommand::ListAgents => Self::run_list_agents()?,
            SlashCommand::Stop { id } => Self::run_stop(id.as_deref())?,
            SlashCommand::ReloadPlugins => self.run_reload_plugins()?,
            SlashCommand::SkillDoctor => Self::run_skill_doctor()?,
            SlashCommand::TerminalSetup => self.run_local_action("/terminal-setup", None)?,
            SlashCommand::Powerup => Self::run_powerup()?,
            SlashCommand::Goal { condition } => self.run_goal(condition.as_deref())?,
            SlashCommand::Loop { args } => self.run_loop(&args)?,
            SlashCommand::Autocompact { value } => self.run_autocompact(value.as_deref())?,
            SlashCommand::Cd { path } => self.run_cd(&path)?,
            SlashCommand::Branch { name } => self.run_branch(name.as_deref())?,
            SlashCommand::OutputStyle { style } => self.run_output_style(style.as_deref())?,
            SlashCommand::Tui { mode } => Self::run_tui(mode.as_deref())?,
            SlashCommand::ScrollSpeed { rows } => Self::run_scroll_speed(rows.as_deref())?,
            SlashCommand::Prompted { name, args } => self.run_prompted(name, args.as_deref())?,
            SlashCommand::DebugToolCall => {
                self.run_debug_tool_call(None)?;
                false
            }
            SlashCommand::Sandbox => {
                Self::print_sandbox_status();
                false
            }
            SlashCommand::Compact => {
                self.compact()?;
                false
            }
            SlashCommand::Model { model } => self.set_model(model)?,
            SlashCommand::Permissions { mode } => self.set_permissions(mode)?,
            SlashCommand::Clear { confirm } => self.clear_session(confirm)?,
            SlashCommand::Cost => {
                self.print_cost();
                false
            }
            SlashCommand::Resume { session_path } => self.resume_session(session_path)?,
            SlashCommand::Config { section } => {
                Self::print_config(section.as_deref())?;
                false
            }
            SlashCommand::Mcp { action, target } => {
                let args = match (action.as_deref(), target.as_deref()) {
                    (None, None) => None,
                    (Some(action), None) => Some(action.to_string()),
                    (Some(action), Some(target)) => Some(format!("{action} {target}")),
                    (None, Some(target)) => Some(target.to_string()),
                };
                Self::print_mcp(args.as_deref(), CliOutputFormat::Text)?;
                false
            }
            SlashCommand::Memory => {
                self.run_local_action("/memory", None)?;
                false
            }
            SlashCommand::Init => {
                run_init(CliOutputFormat::Text)?;
                false
            }
            SlashCommand::Diff { mode } => {
                Self::print_diff(mode.as_deref())?;
                false
            }
            SlashCommand::Version => {
                Self::print_version(CliOutputFormat::Text);
                false
            }
            SlashCommand::Export { path } => {
                self.export_session(path.as_deref())?;
                false
            }
            SlashCommand::Session { action, target } => {
                self.handle_session_command(action.as_deref(), target.as_deref())?
            }
            SlashCommand::Plugins { action, target } => {
                self.handle_plugins_command(action.as_deref(), target.as_deref())?
            }
            SlashCommand::Agents { args } => {
                if let Err(error) = Self::print_agents(args.as_deref(), CliOutputFormat::Text) {
                    eprintln!("{error}");
                }
                false
            }
            SlashCommand::Skills { args } => {
                match classify_skills_slash_command(args.as_deref()) {
                    SkillSlashDispatch::Invoke(prompt) => self.run_turn(&prompt)?,
                    SkillSlashDispatch::Local => {
                        if let Err(error) =
                            Self::print_skills(args.as_deref(), CliOutputFormat::Text)
                        {
                            eprintln!("{error}");
                        }
                    }
                }
                false
            }
            SlashCommand::Doctor => {
                println!(
                    "{}",
                    render_doctor_report(
                        ConfigWarningMode::EmitStderr,
                        permission_mode_provenance_for_current_dir(),
                    )?
                    .render()
                );
                false
            }
            SlashCommand::Setup => {
                if let Err(e) = self.log_in() {
                    eprintln!("Setup wizard failed: {e}");
                }
                false
            }
            SlashCommand::History { count } => {
                self.print_prompt_history(count.as_deref());
                false
            }
            SlashCommand::Stats => {
                let usage = UsageTracker::from_session(self.runtime.session()).cumulative_usage();
                println!(
                    "{}\n\n{}",
                    format_cost_report(Some(&self.model), usage),
                    step_stats::report()
                );
                false
            }
            SlashCommand::Exit => false,
            SlashCommand::Undo => self.run_undo()?,
            SlashCommand::Rewind { steps } => self.run_rewind(steps.as_deref())?,
            SlashCommand::Plan { mode } => self.run_plan(mode.as_deref())?,
            SlashCommand::Effort { level } => {
                self.run_effort(level.as_deref());
                false
            }
            SlashCommand::Theme { name } => {
                Self::run_theme(name.as_deref());
                false
            }
            SlashCommand::Usage { .. } => {
                self.run_usage();
                false
            }
            SlashCommand::Context { action } => self.run_context(action.as_deref())?,
            SlashCommand::Hooks { .. } => {
                Self::run_hooks()?;
                false
            }
            SlashCommand::Tasks { args } => {
                Self::run_tasks(args.as_deref());
                false
            }
            SlashCommand::Files => {
                self.run_files();
                false
            }
            SlashCommand::Copy { target } => {
                self.run_copy(target.as_deref());
                false
            }
            SlashCommand::Rename { name } => self.run_rename(name.as_deref())?,
            SlashCommand::AddDir { path } => {
                Self::run_add_dir(path.as_deref());
                false
            }
            SlashCommand::Retry => {
                report_repl_turn_error(self.run_retry());
                false
            }
            SlashCommand::Paste => {
                report_repl_turn_error(self.run_paste());
                false
            }
            SlashCommand::Image { path } => {
                self.run_image(path.as_deref());
                false
            }
            SlashCommand::Simplify { ref focus } => {
                let prompt = repl_commands::prompt_for_command("simplify", focus.as_deref())
                    .unwrap_or_default();
                report_repl_turn_error(self.run_turn(&prompt));
                false
            }
            SlashCommand::PrComments { ref pr } => {
                let prompt = repl_commands::prompt_for_command("pr-comments", pr.as_deref())
                    .unwrap_or_default();
                report_repl_turn_error(self.run_turn(&prompt));
                false
            }
            SlashCommand::Learn { args } => {
                println!(
                    "{}",
                    learning::run_command(args.as_deref(), &self.runtime.session().messages)
                );
                false
            }
            SlashCommand::Todos => {
                println!("{}", tools::render_todo_list());
                false
            }
            SlashCommand::Review { ref scope } | SlashCommand::SecurityReview { ref scope } => {
                let name = command.slash_name().trim_start_matches('/').to_string();
                let prompt =
                    repl_commands::prompt_for_command(&name, scope.as_deref()).unwrap_or_default();
                report_repl_turn_error(self.run_turn(&prompt));
                false
            }
            SlashCommand::ReleaseNotes => self.run_local_action("/release-notes", None)?,
            SlashCommand::Summary => {
                let name = command.slash_name().trim_start_matches('/').to_string();
                let prompt = repl_commands::prompt_for_command(&name, None).unwrap_or_default();
                report_repl_turn_error(self.run_turn(&prompt));
                false
            }
            SlashCommand::Unknown(name) => {
                eprintln!("{}", format_unknown_slash_command(&name));
                false
            }
        })
    }

    /// `!command`: runs it in the user's own shell (not the tool sandbox:
    /// the user typed it), shows the output like a tool call, and adds both
    /// to the session so the next prompt can refer to them.
    pub(crate) fn run_shell_escape(
        &mut self,
        command: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if command.is_empty() {
            println!("  usage: !<shell command>   (runs it and adds the output to the context)");
            return Ok(());
        }
        let call = serde_json::json!({ "command": command }).to_string();
        render::print_with_margins(&format_tool_call_start("bash", &call));
        // stdin stays the terminal, so `sudo` can still ask for a password.
        let output = Command::new("bash")
            .arg("-c")
            .arg(command)
            .stdin(std::process::Stdio::inherit())
            .output()?;
        let result = serde_json::json!({
            "stdout": String::from_utf8_lossy(&output.stdout),
            "stderr": String::from_utf8_lossy(&output.stderr),
            "interrupted": output.status.code().is_none(),
            "returnCodeInterpretation": output
                .status
                .code()
                .filter(|code| *code != 0)
                .map(|code| format!("exit_code:{code}")),
        })
        .to_string();
        render::print_with_margins(&format_tool_result("bash", &result, false));
        let for_model = cap_tool_result_for_model(tool_result_for_model("bash", result));
        self.runtime.session_mut().push_user_text(format!(
            "I ran this shell command myself; use its output as context.\n$ {command}\n{for_model}"
        ))?;
        self.persist_session()
    }
}
