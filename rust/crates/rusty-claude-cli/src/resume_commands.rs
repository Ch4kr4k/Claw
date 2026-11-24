//! Slash commands run against a resumed session (claw --resume ... /cmd).

#[allow(clippy::wildcard_imports)]
use super::*;

#[allow(clippy::too_many_lines)]
pub(crate) fn run_resume_command(
    session_path: &Path,
    session: &Session,
    command: &SlashCommand,
) -> Result<ResumeCommandOutcome, Box<dyn std::error::Error>> {
    let session_list_outcome = || -> Result<ResumeCommandOutcome, Box<dyn std::error::Error>> {
        let sessions = list_managed_sessions().unwrap_or_default();
        let session_ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
        let session_details = session_details_json(&sessions);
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
                "session_details": session_details,
                "active": active_id,
            })),
        })
    };

    match command {
        SlashCommand::Help => Ok(ResumeCommandOutcome {
            session: session.clone(),
            message: Some(render_repl_help()),
            json: Some(
                serde_json::json!({ "kind": "help", "action": "help", "status": "ok", "message": render_repl_help() }),
            ),
        }),
        SlashCommand::Compact => {
            let result = runtime::trident::trident_compact_session(
                session,
                CompactionConfig {
                    max_estimated_tokens: 0,
                    ..CompactionConfig::default()
                },
                &runtime::trident::TridentConfig::default(),
            );
            let removed = result.removed_message_count;
            let kept = result.compacted_session.messages.len();
            let skipped = removed == 0;
            result.compacted_session.save_to_path(session_path)?;
            Ok(ResumeCommandOutcome {
                session: result.compacted_session,
                message: Some(format_compact_report(removed, kept, skipped)),
                json: Some(serde_json::json!({
                    "kind": "compact",
                    "skipped": skipped,
                    "removed_messages": removed,
                    "kept_messages": kept,
                })),
            })
        }
        SlashCommand::Clear { confirm } => {
            if !confirm {
                return Ok(ResumeCommandOutcome {
                    session: session.clone(),
                    message: Some(
                        "clear: confirmation required; rerun with /clear --confirm".to_string(),
                    ),
                    json: Some(serde_json::json!({
                        "kind": "error",
                        "error": "confirmation required",
                        "hint": "rerun with /clear --confirm",
                    })),
                });
            }
            let backup_path = write_session_clear_backup(session, session_path)?;
            // #114: preserve the session_id from the file to avoid filename/meta-header
            // divergence. /clear is "empty this session," not "fork to a new session."
            let previous_session_id = session.session_id.clone();
            let mut cleared = new_cli_session()?;
            cleared.session_id = previous_session_id.clone();
            cleared.save_to_path(session_path)?;
            Ok(ResumeCommandOutcome {
                session: cleared,
                message: Some(format!(
                    "Session cleared\n  Mode             resumed session reset\n  Previous session {previous_session_id}\n  Backup           {}\n  Resume previous  claw --resume {}\n  Session file     {}",
                    backup_path.display(),
                    backup_path.display(),
                    session_path.display()
                )),
                json: Some(serde_json::json!({
                    "kind": "clear",
                    "previous_session_id": previous_session_id,
                    "new_session_id": previous_session_id,
                    "backup": backup_path.display().to_string(),
                    "session_file": session_path.display().to_string(),
                })),
            })
        }
        SlashCommand::Status => {
            let tracker = UsageTracker::from_session(session);
            let usage = tracker.cumulative_usage();
            let context = status_context(Some(session_path))?;
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format_status_report(
                    session.model.as_deref().unwrap_or("restored-session"),
                    StatusUsage {
                        message_count: session.messages.len(),
                        turns: tracker.turns(),
                        latest: tracker.current_turn_usage(),
                        cumulative: usage,
                        estimated_tokens: 0,
                    },
                    default_permission_mode().as_str(),
                    &context,
                    None, // #148: resumed sessions don't have flag provenance
                    None,
                )),
                json: Some(status_json_value(
                    session.model.as_deref(),
                    StatusUsage {
                        message_count: session.messages.len(),
                        turns: tracker.turns(),
                        latest: tracker.current_turn_usage(),
                        cumulative: usage,
                        estimated_tokens: 0,
                    },
                    default_permission_mode().as_str(),
                    &context,
                    None, // #148: resumed sessions don't have flag provenance
                    None,
                    None,
                    None,
                )),
            })
        }
        SlashCommand::Sandbox => {
            let cwd = env::current_dir()?;
            let loader = ConfigLoader::default_for(&cwd);
            let runtime_config = loader.load()?;
            let status = resolve_sandbox_status(runtime_config.sandbox(), &cwd);
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format_sandbox_report(&status)),
                json: Some(sandbox_json_value(&status)),
            })
        }
        SlashCommand::Cost => {
            let usage = UsageTracker::from_session(session).cumulative_usage();
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format_cost_report(usage)),
                json: Some(serde_json::json!({
                    "kind": "cost",
                    "action": "show",
                    "status": "ok",
                    "input_tokens": usage.input_tokens,
                    "output_tokens": usage.output_tokens,
                    "cache_creation_input_tokens": usage.cache_creation_input_tokens,
                    "cache_read_input_tokens": usage.cache_read_input_tokens,
                    "total_tokens": usage.total_tokens(),
                    "estimated_cost_usd": format_usd(usage.estimate_cost_usd().total_cost_usd()), "estimated_cost_usd_num": usage.estimate_cost_usd().total_cost_usd(),
                    "pricing": "estimated-default",
                })),
            })
        }
        SlashCommand::Config { section } => {
            let message = render_config_report(section.as_deref())?;
            let json = render_config_json(section.as_deref())?;
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(message),
                json: Some(json),
            })
        }
        SlashCommand::Mcp { action, target } => {
            let cwd = env::current_dir()?;
            let args = match (action.as_deref(), target.as_deref()) {
                (None, None) => None,
                (Some(action), None) => Some(action.to_string()),
                (Some(action), Some(target)) => Some(format!("{action} {target}")),
                (None, Some(target)) => Some(target.to_string()),
            };
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(handle_mcp_slash_command(args.as_deref(), &cwd)?),
                json: Some(handle_mcp_slash_command_json(args.as_deref(), &cwd)?),
            })
        }
        SlashCommand::Memory => Ok(ResumeCommandOutcome {
            session: session.clone(),
            message: Some(render_memory_report()?),
            json: Some(render_memory_json()?),
        }),
        SlashCommand::Learn { args } => {
            let text = learning::run_command(args.as_deref(), &session.messages);
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                json: Some(json!({ "kind": "learn", "text": text })),
                message: Some(text),
            })
        }
        SlashCommand::Todos => {
            let text = tools::render_todo_list();
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                json: Some(json!({ "kind": "todos", "text": text })),
                message: Some(text),
            })
        }
        SlashCommand::Init => {
            // #142: run the init once, then render both text + structured JSON
            // from the same InitReport so both surfaces stay in sync.
            let cwd = env::current_dir()?;
            let report = crate::init::initialize_repo(&cwd)?;
            report.trust_created_config();
            let message = report.render();
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(message.clone()),
                json: Some(init_json_value(&report, &message)),
            })
        }
        SlashCommand::Diff { mode } => {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let message = match mode.as_deref() {
                Some(mode) => render_diff_summary_for(&cwd, mode)?,
                None => render_diff_report_for(&cwd)?,
            };
            let json = render_diff_json_for(&cwd)?;
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(message),
                json: Some(json),
            })
        }
        SlashCommand::Version => Ok(ResumeCommandOutcome {
            session: session.clone(),
            message: Some(render_version_report()),
            json: Some(version_json_value()),
        }),
        SlashCommand::Export { path } => {
            let export_path = resolve_export_path(path.as_deref(), session)?;
            fs::write(&export_path, render_export_text(session))?;
            let msg_count = session.messages.len();
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format!(
                    "Export\n  Result           wrote transcript\n  File             {}\n  Messages         {}",
                    export_path.display(),
                    msg_count,
                )),
                json: Some(serde_json::json!({
                    "kind": "export",
                    "action": "export",
                    "status": "ok",
                    "file": export_path.display().to_string(),
                    "message_count": msg_count,
                })),
            })
        }
        SlashCommand::Agents { args } => {
            let cwd = env::current_dir()?;
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(handle_agents_slash_command(args.as_deref(), &cwd)?),
                json: Some(
                    serde_json::to_value(handle_agents_slash_command_json(args.as_deref(), &cwd)?)
                        .unwrap_or(Value::Null),
                ),
            })
        }
        SlashCommand::Skills { args } => {
            if let SkillSlashDispatch::Invoke(_) = classify_skills_slash_command(args.as_deref()) {
                // #779: use interactive_only: prefix + \n hint so #776 classify/split emits
                // error_kind:interactive_only + non-null hint instead of unknown+null.
                let skill_name = args.as_deref().unwrap_or("<skill>");
                return Err(format!(
                    "interactive_only: /skills {skill_name} invocation requires a live session.\nStart `claw` and run `/skills {skill_name}` inside the REPL, or use `claw -p <prompt>` with skill context."
                ).into());
            }
            let cwd = env::current_dir()?;
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(handle_skills_slash_command(args.as_deref(), &cwd)?),
                json: Some(handle_skills_slash_command_json(args.as_deref(), &cwd)?),
            })
        }
        SlashCommand::Plugins { action, target } => {
            // Only list is supported in resume mode (no runtime to reload)
            if let Some(action @ ("install" | "uninstall" | "enable" | "disable" | "update")) = action.as_deref() {
                // #777: use interactive_only: prefix + \n hint so #776's classify/split
                // emits error_kind:interactive_only + non-null hint instead of unknown+null.
                // Orchestrators can now detect this and switch to a live REPL instead of retrying.
                return Err(format!(
                    "interactive_only: /plugins {action} requires a live session to reload the plugin runtime.\nStart `claw` and run `/plugins {action}` inside the REPL, or use `claw plugins {action}` as a direct CLI command."
                ).into());
            }
            let cwd = env::current_dir()?;
            let payload = plugins_command_payload_for(
                &cwd,
                action.as_deref(),
                target.as_deref(),
                ConfigWarningMode::EmitStderr,
            )?;
            let action_str = action.as_deref().unwrap_or("list");
            let enabled_count = payload
                .plugins
                .iter()
                .filter(|p| p.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false))
                .count();
            let disabled_count = payload.plugins.len().saturating_sub(enabled_count);
            let mut json = serde_json::json!({
                "kind": "plugin",
                "action": action_str,
                "status": payload.status,
                "summary": {
                    "total": payload.plugins.len(),
                    "enabled": enabled_count,
                    "disabled": disabled_count,
                    "load_failures": payload.load_failures.len(),
                },
                "config_load_error": payload.config_load_error,
                "mcp_validation": payload.mcp_validation.json_value(),
                "plugins": payload.plugins,
                "load_failures": payload.load_failures,
            });
            if action_str != "list" {
                json["target"] = serde_json::json!(target);
                json["reload_runtime"] = serde_json::json!(payload.reload_runtime);
                json["message"] = serde_json::json!(&payload.message);
            }
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(payload.message),
                json: Some(json),
            })
        }
        SlashCommand::Doctor => {
            let report = render_doctor_report(
                ConfigWarningMode::EmitStderr,
                permission_mode_provenance_for_current_dir(),
            )?;
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(report.render()),
                json: Some(report.json_value()),
            })
        }
        SlashCommand::Stats => {
            let usage = UsageTracker::from_session(session).cumulative_usage();
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format_cost_report(usage)),
                json: Some(serde_json::json!({
                    "kind": "stats",
                    "action": "show",
                    "status": "ok",
                    "input_tokens": usage.input_tokens,
                    "output_tokens": usage.output_tokens,
                    "cache_creation_input_tokens": usage.cache_creation_input_tokens,
                    "cache_read_input_tokens": usage.cache_read_input_tokens,
                    "total_tokens": usage.total_tokens(),
                    "estimated_cost_usd": format_usd(usage.estimate_cost_usd().total_cost_usd()), "estimated_cost_usd_num": usage.estimate_cost_usd().total_cost_usd(),
                    "pricing": "estimated-default",
                })),
            })
        }
        SlashCommand::History { count } => {
            let limit = parse_history_count(count.as_deref())
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            let entries = collect_session_prompt_history(session);
            let shown: Vec<_> = entries.iter().rev().take(limit).rev().collect();
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(render_prompt_history_report(&entries, limit)),
                json: Some(serde_json::json!({
                    "kind": "history",
                    "action": "list",
                    "status": "ok",
                    "total": entries.len(),
                    "showing": shown.len(),
                    "entries": shown.iter().map(|e| serde_json::json!({
                        "timestamp_ms": e.timestamp_ms,
                        "text": e.text,
                    })).collect::<Vec<_>>(),
                })),
            })
        }
        SlashCommand::Unknown(name) => Err(format_unknown_slash_command(name).into()),
        // /session list/exists/delete can be served from the managed sessions directory
        // in resume mode without starting an interactive REPL. Mutating delete remains
        // opt-in through /session delete <id> --force so JSON callers never hang on a prompt.
        SlashCommand::Session { action, target } => {
            run_resumed_session_command(session_path, session, action.as_deref(), target.as_deref())
        }
        // #341: /tasks is resume-supported — return a no-op with structured JSON
        SlashCommand::Tasks { args } => {
            let args_str = args.as_deref().unwrap_or_default();
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format!(
                    "Tasks\n  Note           Background tasks are only available in the interactive REPL.\n  Command        /tasks {args_str}"
                )),
                json: Some(serde_json::json!({
                    "kind": "tasks",
                    "action": "list",
                    "status": "ok",
                    "note": "Background tasks are only available in the interactive REPL.",
                    "args": args_str,
                })),
            })
        }
        // #343: /model is resume-safe — returns model configuration
        SlashCommand::Model { model } => {
            let configured_model = config_model_for_current_dir();
            let resolved_config_model = configured_model
                .as_deref()
                .map(resolve_model_alias_with_config);
            Ok(ResumeCommandOutcome {
                session: session.clone(),
                message: Some(format!(
                    "Models\n  Default          {}\n  Config model     {}",
                    DEFAULT_MODEL,
                    configured_model.as_deref().unwrap_or("<unset>")
                )),
                json: Some(serde_json::json!({
                    "kind": "models",
                    "action": "list",
                    "status": "ok",
                    "default_model": DEFAULT_MODEL,
                    "configured_model": configured_model,
                    "resolved_model": resolved_config_model,
                    "requested_model": model,
                })),
            })
        }
        SlashCommand::LocalAction { .. }
        | SlashCommand::Bughunter { .. }
        | SlashCommand::Commit { .. }
        | SlashCommand::Pr { .. }
        | SlashCommand::Issue { .. }
        | SlashCommand::Ultraplan { .. }
        | SlashCommand::Teleport { .. }
        | SlashCommand::Btw { .. }
        | SlashCommand::Fallback { .. }
        | SlashCommand::Recap
        | SlashCommand::Color { .. }
        | SlashCommand::Advisor { .. }
        | SlashCommand::Fork { .. }
        | SlashCommand::Report { .. }
        | SlashCommand::ReloadSkills
        | SlashCommand::ReloadPlugins
        | SlashCommand::Keybindings
        | SlashCommand::Focus { .. }
        | SlashCommand::DiffPanel { .. }
        | SlashCommand::Background { .. }
        | SlashCommand::ListAgents
        | SlashCommand::Stop { .. }
        | SlashCommand::SkillDoctor
        | SlashCommand::TerminalSetup
        | SlashCommand::Powerup
        | SlashCommand::Goal { .. }
        | SlashCommand::Loop { .. }
        | SlashCommand::Autocompact { .. }
        | SlashCommand::Cd { .. }
        | SlashCommand::Branch { .. }
        | SlashCommand::OutputStyle { .. }
        | SlashCommand::Tui { .. }
        | SlashCommand::ScrollSpeed { .. }
        | SlashCommand::Prompted { .. }
        | SlashCommand::DebugToolCall { .. }
        | SlashCommand::Resume { .. }
        | SlashCommand::Permissions { .. }
        | SlashCommand::Files
        | SlashCommand::Exit
        | SlashCommand::Summary
        | SlashCommand::ReleaseNotes
        | SlashCommand::SecurityReview { .. }
        | SlashCommand::Undo
        | SlashCommand::Retry
        | SlashCommand::Paste
        | SlashCommand::Image { .. }
        | SlashCommand::Plan { .. }
        | SlashCommand::Review { .. }
        | SlashCommand::Simplify { .. }
        | SlashCommand::PrComments { .. }
        | SlashCommand::Theme { .. }
        | SlashCommand::Usage { .. }
        | SlashCommand::Rename { .. }
        | SlashCommand::Copy { .. }
        | SlashCommand::Hooks { .. }
        | SlashCommand::Context { .. }
        | SlashCommand::Effort { .. }
        | SlashCommand::Rewind { .. }
        | SlashCommand::AddDir { .. }
        | SlashCommand::Setup => Err(
            "interactive_only: this slash command works only in a live session.\nOpen the session with `claw --resume <session>` (no command after it) and run it there."
                .into(),
        ),
    }
}
