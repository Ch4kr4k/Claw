//! /status and /sandbox reports (text and JSON).

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn render_repl_help() -> String {
    [
        "REPL".to_string(),
        "  /exit                Quit the REPL".to_string(),
        "  /quit                Quit the REPL".to_string(),
        "  Up/Down              Navigate prompt history".to_string(),
        "  Ctrl-R               Reverse-search prompt history".to_string(),
        "  Tab                  Complete commands, modes, and recent sessions".to_string(),
        "  Ctrl-C               Clear input (or exit on empty prompt)".to_string(),
        "  Shift+Enter/Ctrl+J   Insert a newline".to_string(),
        "  Auto-save            .claw/sessions/<workspace-fingerprint>/<session-id>.jsonl"
            .to_string(),
        "  Resume latest        /resume latest".to_string(),
        "  Browse sessions      /session list".to_string(),
        "  Show prompt history  /history [count]".to_string(),
        String::new(),
        render_slash_command_help_filtered(STUB_COMMANDS),
    ]
    .join(
        "
",
    )
}

pub(crate) fn print_status_snapshot(
    model: &str,
    model_flag_raw: Option<&str>,
    permission_mode: PermissionModeProvenance,
    output_format: CliOutputFormat,
    allowed_tools: Option<&AllowedToolSet>,
) -> Result<(), Box<dyn std::error::Error>> {
    let usage = StatusUsage {
        message_count: 0,
        turns: 0,
        latest: TokenUsage::default(),
        cumulative: TokenUsage::default(),
        estimated_tokens: 0,
    };
    let context = status_context(None)?;
    // #148: resolve model provenance. If user passed --model, source is
    // "flag" with the raw input preserved. Otherwise probe env -> config
    // -> default and record the winning source.
    let provenance_result = match model_flag_raw {
        Some(raw) => Ok(ModelProvenance::from_flag(raw, model)),
        None => ModelProvenance::from_env_or_config_or_default(model),
    };
    let provenance = match provenance_result {
        Ok(provenance) => provenance,
        Err(error) => match output_format {
            CliOutputFormat::Json => {
                return print_model_validation_warning_status(
                    &error,
                    usage,
                    permission_mode.mode.as_str(),
                    &context,
                    allowed_tools,
                );
            }
            CliOutputFormat::Text => return Err(error.into()),
        },
    };
    let format_selection = current_output_format_selection();
    match output_format {
        CliOutputFormat::Text => println!(
            "{}",
            format_status_report(
                &provenance.resolved,
                usage,
                permission_mode.mode.as_str(),
                &context,
                Some(&provenance),
                Some(&permission_mode),
            )
        ),
        CliOutputFormat::Json => println!(
            "{}",
            serde_json::to_string_pretty(&status_json_value(
                Some(&provenance.resolved),
                usage,
                permission_mode.mode.as_str(),
                &context,
                Some(&provenance),
                Some(&permission_mode),
                allowed_tools,
                Some(&format_selection),
            ))?
        ),
    }
    Ok(())
}

// One flat JSON builder; each argument is a separate status section.
#[allow(clippy::too_many_arguments)]
pub(crate) fn status_json_value(
    model: Option<&str>,
    usage: StatusUsage,
    permission_mode: &str,
    context: &StatusContext,
    // #148: optional provenance for `model` field. Surfaces `model_source`
    // ("flag" | "env" | "config" | "default") and `model_raw` (user input
    // before alias resolution, or null when source is "default"). Callers
    // that don't have provenance (legacy resume paths) pass None, in which
    // case both new fields are omitted.
    provenance: Option<&ModelProvenance>,
    permission_provenance: Option<&PermissionModeProvenance>,
    allowed_tools: Option<&AllowedToolSet>,
    format_selection: Option<&OutputFormatSelection>,
) -> serde_json::Value {
    // #143: top-level `status` marker so claws can distinguish
    // a clean run from a degraded run (config parse failed but other fields
    // are still populated). `config_load_error` carries the parse-error string
    // when present; it's a string rather than a typed object in Phase 1 and
    // will join the typed-error taxonomy in Phase 2 (ROADMAP §4.44).
    // `config_load_error_kind` is the machine-readable kind token derived from
    // `classify_error_kind` so downstream claws can switch on it directly.
    let degraded = context.config_load_error.is_some();
    let model_source = provenance.map(|p| p.source.as_str());
    let model_raw = provenance.and_then(|p| p.raw.clone());
    let model_alias_resolved_to = provenance.and_then(|p| p.alias_resolved_to.clone());
    let model_env_var = provenance.and_then(|p| p.env_var.clone());
    let permission_mode_source = permission_provenance.map(|p| p.source.as_str());
    let permission_mode_env_var = permission_provenance.and_then(|p| p.env_var);
    let tool_registry = GlobalToolRegistry::builtin();
    let available_tool_names = tool_registry.canonical_allowed_tool_names();
    let tool_aliases = allowed_tool_aliases_json(&tool_registry);
    let output_format_selection = format_selection.cloned().unwrap_or_default();
    // #732: always emit an array (empty when unrestricted) so callers can do
    // `.allowed_tools.entries | length > 0` without a null-check first.
    let allowed_tool_entries = allowed_tools
        .map(|tools| tools.iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    json!({
        "kind": "status",
        "action": "show",
        "status": if degraded || context.mcp_validation.has_invalid_servers() || context.hook_validation.has_invalid_hooks() { "degraded" } else { "ok" },
        "config_load_error": context.config_load_error,
        "config_load_error_kind": context.config_load_error_kind,
        "mcp_validation": context.mcp_validation.json_value(),
        "hook_validation": context.hook_validation.json_value(),
        "duplicate_flags": context.duplicate_flags,

        "model": model,
        "model_source": model_source,
        "model_raw": model_raw,
        "model_alias_resolved_to": model_alias_resolved_to,
        "model_env_var": model_env_var,
        "permission_mode": permission_mode,
        "permission_mode_source": permission_mode_source,
        "permission_mode_env_var": permission_mode_env_var,
        "allowed_tools": {
            "source": if allowed_tools.is_some() { "flag" } else { "default" },
            "restricted": allowed_tools.is_some(),
            "entries": allowed_tool_entries,
            "available": available_tool_names,
            "aliases": tool_aliases,
        },
        "format_source": output_format_selection.source.as_str(),
        "format_raw": output_format_selection.raw,
        "format_overridden": output_format_selection.overridden,
        "binary_provenance": context.binary_provenance.json_value(),
        "usage": {
            "messages": usage.message_count,
            "turns": usage.turns,
            "latest_input": usage.latest.input_tokens,
            "latest_output": usage.latest.output_tokens,
            "latest_cache_creation_input": usage.latest.cache_creation_input_tokens,
            "latest_cache_read_input": usage.latest.cache_read_input_tokens,
            "latest_total": usage.latest.total_tokens(),
            "cumulative_input": usage.cumulative.input_tokens,
            "cumulative_output": usage.cumulative.output_tokens,
            "cumulative_cache_creation_input": usage.cumulative.cache_creation_input_tokens,
            "cumulative_cache_read_input": usage.cumulative.cache_read_input_tokens,
            "cumulative_total": usage.cumulative.total_tokens(),
            "estimated_cost_usd": format_usd(usage.cumulative.estimate_cost_usd().total_cost_usd()), "estimated_cost_usd_num": usage.cumulative.estimate_cost_usd().total_cost_usd(),
            "pricing": "estimated-default",
            "estimated_tokens": usage.estimated_tokens,
        },
        "lane_board": {
            "schema": "task_registry_v1",
            "status_json_supported": true,
            "heartbeat_freshness_supported": true,
            "states": ["active", "blocked", "finished"],
            "freshness_states": ["healthy", "stalled", "transport_dead", "unknown"],
        },
        "workspace": {
            "cwd": context.cwd,
            "project_root": context.project_root,
            "git_branch": context.git_branch,
            "git_state": if context.project_root.is_some() { context.git_summary.headline() } else { "no_git_repo".to_string() },
            // #408: changed_files counts ALL non-clean files (staged + unstaged + untracked + conflicted)
            "changed_files": context.git_summary.changed_files,
            "is_clean": context.git_summary.changed_files == 0,
            "staged_files": context.git_summary.staged_files,
            // #89: mid-operation git state (rebase, merge, cherry-pick, bisect)
            "git_operation": if context.git_summary.operation != GitOperation::None {
                Some(context.git_summary.operation.as_str())
            } else {
                None::<&str>
            },

            "unstaged_files": context.git_summary.unstaged_files,
            "untracked_files": context.git_summary.untracked_files,
            "session": context.session_path.as_ref().map_or_else(|| "live-repl".to_string(), |path| path.display().to_string()),
            "session_id": context.session_path.as_ref().and_then(|path| {
                // Session files are named <session-id>.jsonl directly under
                // .claw/sessions/. Extract the stem (drop the .jsonl extension).
                path.file_stem().map(|n| n.to_string_lossy().into_owned())
            }),
            "session_lifecycle": context.session_lifecycle.json_value(),
            "branch_freshness": context.branch_freshness.json_value(),
            "boot_preflight": context.boot_preflight.json_value(),
            "loaded_config_files": context.loaded_config_files,
            "discovered_config_files": context.discovered_config_files,
            "memory_file_count": context.memory_file_count,
            "memory_files": memory_files_json(&context.memory_files),
            "unloaded_memory_files": context.unloaded_memory_files,
            "mcp_validation": context.mcp_validation.json_value(),
            "hook_validation": context.hook_validation.json_value(),
        },
        "sandbox": {
            "enabled": context.sandbox_status.enabled,
            "active": context.sandbox_status.active,
            "supported": context.sandbox_status.supported,
            "in_container": context.sandbox_status.in_container,
            "requested_namespace": context.sandbox_status.requested.namespace_restrictions,
            "active_namespace": context.sandbox_status.namespace_active,
            "requested_network": context.sandbox_status.requested.network_isolation,
            "active_network": context.sandbox_status.network_active,
            "filesystem_mode": context.sandbox_status.filesystem_mode.as_str(),
            "filesystem_active": context.sandbox_status.filesystem_active,
            "allowed_mounts": context.sandbox_status.allowed_mounts,
            "markers": context.sandbox_status.container_markers,
            "fallback_reason": context.sandbox_status.fallback_reason,
        }
    })
}

/// #421: Strip macOS `/private` symlink prefix from paths so that
/// `status`, `doctor`, and `mcp list` JSON output matches the
/// user-visible invocation cwd instead of the canonicalized path.
pub(crate) fn friendly_cwd(path: PathBuf) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(stripped) = path.strip_prefix("/private") {
            if stripped.is_absolute() {
                return stripped.to_path_buf();
            }
        }
    }
    path
}

pub(crate) fn status_context(
    session_path: Option<&Path>,
) -> Result<StatusContext, Box<dyn std::error::Error>> {
    let cwd = friendly_cwd(env::current_dir()?);
    let loader = ConfigLoader::default_for(&cwd);
    // #456: count only paths that exist on disk, matching check_config_health behavior.
    let discovered_config_files = loader.discover().iter().filter(|e| e.path.exists()).count();
    // #143: degrade gracefully on config parse failure rather than hard-fail.
    // `claw doctor` already does this; `claw status` now matches that contract
    // so that one malformed `mcpServers.*` entry doesn't take down the whole
    // health surface (workspace, git, model, permission, sandbox can still be
    // reported independently).
    let runtime_config = loader.load();
    let (loaded_config_files, sandbox_status, config_load_error, config_load_error_kind) =
        match runtime_config.as_ref() {
            Ok(cfg) => (
                cfg.loaded_entries().len(),
                resolve_sandbox_status(cfg.sandbox(), &cwd),
                None,
                None,
            ),
            Err(err) => {
                let err_string = err.to_string();
                let err_kind = classify_error_kind(&err_string);
                (
                    0,
                    // Fall back to defaults for sandbox resolution so claws still see
                    // a populated sandbox section instead of a missing field. Defaults
                    // produce the same output as a runtime config with no sandbox
                    // overrides, which is the right degraded-mode shape: we cannot
                    // report what the user *intended*, only what is actually in effect.
                    resolve_sandbox_status(&runtime::SandboxConfig::default(), &cwd),
                    Some(err_string),
                    Some(err_kind),
                )
            }
        };
    let project_context = ProjectContext::discover_with_git(&cwd, DEFAULT_DATE)?;
    let (project_root, git_branch) =
        parse_git_status_metadata(project_context.git_status.as_deref());
    let git_summary = parse_git_workspace_summary(project_context.git_status.as_deref());
    let branch_freshness = BranchFreshness::from_git_status(project_context.git_status.as_deref());
    let stale_base_state = stale_base_state_for(&cwd, None);
    let boot_preflight = build_boot_preflight_snapshot(
        &cwd,
        project_root.as_deref(),
        project_context.git_status.as_deref(),
        runtime_config.as_ref().ok(),
        config_load_error.as_deref(),
    );
    let memory_files = memory_file_summaries_for(
        &cwd,
        project_root.as_deref(),
        &project_context.instruction_files,
    );
    let mcp_validation = runtime_config
        .as_ref()
        .ok()
        .map(|runtime_config| McpValidationSummary::from_collection(runtime_config.mcp()))
        .unwrap_or_default();
    let hook_validation = runtime_config
        .as_ref()
        .ok()
        .map(HookValidationSummary::from_config)
        .unwrap_or_default();
    Ok(StatusContext {
        cwd: cwd.clone(),
        session_path: session_path.map(Path::to_path_buf),
        loaded_config_files,
        discovered_config_files,
        memory_file_count: project_context.instruction_files.len(),
        memory_files: memory_files.clone(),
        unloaded_memory_files: unloaded_memory_candidates(
            &cwd,
            project_root.as_deref(),
            &memory_files,
        ),
        project_root,
        git_branch,
        git_summary,
        branch_freshness,
        stale_base_state,
        session_lifecycle: classify_session_lifecycle_for(&cwd),
        boot_preflight,
        sandbox_status,
        binary_provenance: binary_provenance_for(Some(&cwd)),
        config_load_error,
        config_load_error_kind,
        mcp_validation,

        hook_validation,
        duplicate_flags: take_duplicate_flags(),
    })
}

pub(crate) fn format_status_report(
    model: &str,
    usage: StatusUsage,
    permission_mode: &str,
    context: &StatusContext,
    // #148: optional model provenance to surface in a `Model source` line.
    // Callers without provenance (legacy resume paths) pass None and the
    // source line is omitted for backward compat.
    provenance: Option<&ModelProvenance>,
    permission_provenance: Option<&PermissionModeProvenance>,
) -> String {
    // #143: if config failed to parse, surface a degraded banner at the top
    // of the text report so humans see the parse error before the body, while
    // the body below still reports everything that could be resolved without
    // config (workspace, git, sandbox defaults, etc.).
    let status_line = if context.config_load_error.is_some() {
        "Status (degraded)"
    } else {
        "Status"
    };
    let mut blocks: Vec<String> = Vec::new();
    if let Some(err) = context.config_load_error.as_deref() {
        blocks.push(format!(
            "Config load error\n  Status           fail\n  Summary          runtime config failed to load; reporting partial status\n  Details          {err}\n  Hint             `claw doctor` classifies config parse errors; fix the listed field and rerun"
        ));
    }
    // #148: render Model source line after Model, showing where the string
    // came from (flag / env / config / default) and the raw input if any.
    let model_source_line = provenance
        .map(|p| match &p.raw {
            Some(raw) if raw != model => {
                let env_suffix = p
                    .env_var
                    .as_deref()
                    .map_or(String::new(), |name| format!(" via {name}"));
                format!(
                    "\n  Model source     {}{env_suffix} (raw: {raw}, alias: {model})",
                    p.source.as_str()
                )
            }
            Some(_) => {
                let env_suffix = p
                    .env_var
                    .as_deref()
                    .map_or(String::new(), |name| format!(" via {name}"));
                format!("\n  Model source     {}{env_suffix}", p.source.as_str())
            }
            None => format!("\n  Model source     {}", p.source.as_str()),
        })
        .unwrap_or_default();
    let permission_source_line = permission_provenance
        .map(|p| {
            let env_suffix = p
                .env_var
                .map_or(String::new(), |name| format!(" via {name}"));
            format!("\n  Permission source {}{env_suffix}", p.source.as_str())
        })
        .unwrap_or_default();
    blocks.extend([
        format!(
            "{status_line}
  Model            {model}{model_source_line}
  Permission mode  {permission_mode}{permission_source_line}
  Messages         {}
  Turns            {}
  Estimated tokens {}",
            usage.message_count, usage.turns, usage.estimated_tokens,
        ),
        format!(
            "Usage
  Latest total     {}
  Cumulative input {}
  Cumulative output {}
  Cache create     {}
  Cache read       {}
  Cumulative total {}
  Estimated cost   {}",
            usage.latest.total_tokens(),
            usage.cumulative.input_tokens,
            usage.cumulative.output_tokens,
            usage.cumulative.cache_creation_input_tokens,
            usage.cumulative.cache_read_input_tokens,
            usage.cumulative.total_tokens(),
            format_usd(usage.cumulative.estimate_cost_usd().total_cost_usd()),
        ),
        format!(
            "Workspace
  Cwd              {}
  Project root     {}
  Git branch       {}
  Git state        {}
  Changed files    {}
  Staged           {}
  Unstaged         {}
  Untracked        {}
  Session          {}
  Lifecycle        {}
  Branch fresh     {}
  Boot preflight   {}
  Config files     loaded {}/{}
  Memory files     {}
  Loaded memory    {}
  Suggested flow   /status → /diff → /commit",
            context.cwd.display(),
            context
                .project_root
                .as_ref()
                .map_or_else(|| "unknown".to_string(), |path| path.display().to_string()),
            context.git_branch.as_deref().unwrap_or("unknown"),
            if context.project_root.is_some() {
                context.git_summary.headline()
            } else {
                "no_git_repo".to_string()
            },
            context.git_summary.changed_files,
            context.git_summary.staged_files,
            context.git_summary.unstaged_files,
            context.git_summary.untracked_files,
            context.session_path.as_ref().map_or_else(
                || "live-repl".to_string(),
                |path| path.display().to_string()
            ),
            context.session_lifecycle.signal(),
            context
                .branch_freshness
                .fresh
                .map(|fresh| if fresh { "yes" } else { "behind" })
                .unwrap_or("no upstream"),
            context.boot_preflight.summary(),
            context.loaded_config_files,
            context.discovered_config_files,
            context.memory_file_count,
            if context.memory_files.is_empty() {
                "<none>".to_string()
            } else {
                context
                    .memory_files
                    .iter()
                    .map(|file| format!("{}:{}", file.source, file.path))
                    .collect::<Vec<_>>()
                    .join(", ")
            },
        ),
        format_sandbox_report(&context.sandbox_status),
    ]);
    blocks.join("\n\n")
}

pub(crate) fn format_sandbox_report(status: &runtime::SandboxStatus) -> String {
    format!(
        "Sandbox
  Enabled           {}
  Active            {}
  Supported         {}
  In container      {}
  Requested ns      {}
  Active ns         {}
  Requested net     {}
  Active net        {}
  Filesystem mode   {}
  Filesystem active {}
  Allowed mounts    {}
  Markers           {}
  Fallback reason   {}",
        status.enabled,
        status.active,
        status.supported,
        status.in_container,
        status.requested.namespace_restrictions,
        status.namespace_active,
        status.requested.network_isolation,
        status.network_active,
        status.filesystem_mode.as_str(),
        status.filesystem_active,
        if status.allowed_mounts.is_empty() {
            "<none>".to_string()
        } else {
            status.allowed_mounts.join(", ")
        },
        if status.container_markers.is_empty() {
            "<none>".to_string()
        } else {
            status.container_markers.join(", ")
        },
        status
            .fallback_reason
            .clone()
            .unwrap_or_else(|| "<none>".to_string()),
    )
}

pub(crate) fn format_commit_preflight_report(
    branch: Option<&str>,
    summary: GitWorkspaceSummary,
) -> String {
    format!(
        "Commit
  Result           ready
  Branch           {}
  Workspace        {}
  Changed files    {}
  Action           create a git commit from the current workspace changes",
        branch.unwrap_or("unknown"),
        summary.headline(),
        summary.changed_files,
    )
}

pub(crate) fn format_commit_skipped_report() -> String {
    "Commit
  Result           skipped
  Reason           no workspace changes
  Action           create a git commit from the current workspace changes
  Next             /status to inspect context · /diff to inspect repo changes"
        .to_string()
}

pub(crate) fn print_sandbox_status_snapshot(
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let loader = ConfigLoader::default_for(&cwd);
    let runtime_config = loader
        .load()
        .unwrap_or_else(|_| runtime::RuntimeConfig::empty());
    let status = resolve_sandbox_status(runtime_config.sandbox(), &cwd);
    match output_format {
        CliOutputFormat::Text => println!("{}", format_sandbox_report(&status)),
        CliOutputFormat::Json => println!(
            "{}",
            serde_json::to_string_pretty(&sandbox_json_value(&status))?
        ),
    }
    Ok(())
}

pub(crate) fn sandbox_json_value(status: &runtime::SandboxStatus) -> serde_json::Value {
    // Derive top-level status so automation can do a single field check
    // instead of combining enabled/active/supported booleans.
    // ok   = not enabled (not requested), OR enabled and active
    // warn = enabled and supported but not yet active (degraded),
    //        OR enabled but unsupported on this platform AND filesystem sandbox is active
    //        (#731: "not supported on macOS" is a degraded state, not a hard error;
    //         filesystem_active:true means partial containment is working)
    // error = enabled but unsupported AND no filesystem sandbox either (nothing active)
    let top_status = if !status.enabled || status.active {
        "ok"
    } else if status.supported {
        "warn"
    } else if status.filesystem_active {
        // Platform doesn't support namespace isolation but filesystem sandbox is active:
        // this is a degraded/partial state, not a hard error.
        "warn"
    } else {
        "error"
    };
    json!({
        "kind": "sandbox",
        "action": "status",
        "status": top_status,
        "enabled": status.enabled,
        "requested": status.enabled,
        "active": status.active,
        "supported": status.supported,
        "in_container": status.in_container,
        "requested_namespace": status.requested.namespace_restrictions,
        "active_namespace": status.namespace_active,
        "requested_network": status.requested.network_isolation,
        "active_network": status.network_active,
        "filesystem_mode": status.filesystem_mode.as_str(),
        "filesystem_active": status.filesystem_active,
        "allowed_mounts": status.allowed_mounts,
        "markers": status.container_markers,
        "fallback_reason": status.fallback_reason,
        "active_components": {
            "namespace": status.namespace_active,
            "network": status.network_active,
            "filesystem": status.filesystem_active,
        },
    })
}
