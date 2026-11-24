//! Agent, skill and MCP reports, usage texts and JSON shapes.

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn render_agents_report(agents: &[AgentSummary]) -> String {
    if agents.is_empty() {
        return "No agents found.".to_string();
    }

    let total_active = agents
        .iter()
        .filter(|agent| agent.shadowed_by.is_none())
        .count();
    let mut lines = vec![
        "Agents".to_string(),
        format!("  {total_active} active agents"),
        String::new(),
    ];

    for scope in [
        DefinitionScope::Project,
        DefinitionScope::UserConfigHome,
        DefinitionScope::UserHome,
    ] {
        let group = agents
            .iter()
            .filter(|agent| agent.source.report_scope() == scope)
            .collect::<Vec<_>>();
        if group.is_empty() {
            continue;
        }

        lines.push(format!("{}:", scope.label()));
        for agent in group {
            let detail = agent_detail(agent);
            match agent.shadowed_by {
                Some(winner) => lines.push(format!("  (shadowed by {}) {detail}", winner.label())),
                None => lines.push(format!("  {detail}")),
            }
        }
        lines.push(String::new());
    }

    lines.join("\n").trim_end().to_string()
}

pub(crate) fn render_agents_report_json(cwd: &Path, collection: &AgentCollection) -> Value {
    render_agents_report_json_with_action(cwd, collection, "list")
}

pub(crate) fn render_agents_report_json_with_action(
    cwd: &Path,
    collection: &AgentCollection,
    action: &str,
) -> Value {
    let agents = &collection.agents;
    let invalid_agents = &collection.invalid_agents;
    let active = agents
        .iter()
        .filter(|agent| agent.shadowed_by.is_none())
        .count();
    let has_invalids = !invalid_agents.is_empty();
    let status = if has_invalids { "degraded" } else { "ok" };
    json!({
        "kind": "agents",
        "status": status,
        "action": action,
        "working_directory": cwd.display().to_string(),
        "count": agents.len(),
        "valid_count": agents.len(),
        "invalid_count": invalid_agents.len(),
        "summary": {
            "total": agents.len(),
            "active": active,
            "shadowed": agents.len().saturating_sub(active),
        },
        "agents": agents.iter().map(agent_summary_json).collect::<Vec<_>>(),
        "invalid_agents": invalid_agents.iter().map(|invalid| json!({
            "path": invalid.path.display().to_string(),
            "reason": &invalid.reason,
            "valid": false,
        })).collect::<Vec<_>>(),
    })
}

pub(crate) fn render_agents_missing_argument_json(action: &str, argument: &str) -> Value {
    json!({
        "kind": "agents",
        "action": action,
        "status": "error",
        "error_kind": "missing_argument",
        "argument": argument,
        "hint": "Usage: claw agents create <name>",
    })
}

pub(crate) fn render_agent_create_report(agent: &CreatedAgent) -> String {
    format!(
        "Agents\n  Result           created {}\n  Path             {}\n  Format           TOML",
        agent.name,
        agent.path.display()
    )
}

pub(crate) fn render_agent_create_report_json(agent: &CreatedAgent) -> Value {
    json!({
        "kind": "agents",
        "status": "ok",
        "action": "create",
        "result": "created",
        "name": &agent.name,
        "path": agent.path.display().to_string(),
        "format": "toml",
    })
}

pub(crate) fn render_agent_create_error_json(name: &str, error: &std::io::Error) -> Value {
    let message = error.to_string();
    let error_kind = if message.starts_with("invalid_agent_name:") {
        "invalid_agent_name"
    } else if message.starts_with("agent_already_exists:")
        || error.kind() == std::io::ErrorKind::AlreadyExists
    {
        "agent_already_exists"
    } else {
        "agent_create_failed"
    };
    json!({
        "kind": "agents",
        "status": "error",
        "action": "create",
        "error_kind": error_kind,
        "name": name,
        "message": message,
        "hint": "Use `claw agents create <name>` with a simple alphanumeric, dash, underscore, or dot name.",
    })
}

pub(crate) fn agent_detail(agent: &AgentSummary) -> String {
    let mut parts = vec![agent.name.clone()];
    if let Some(description) = &agent.description {
        parts.push(description.clone());
    }
    if let Some(model) = &agent.model {
        parts.push(model.clone());
    }
    if let Some(reasoning) = &agent.reasoning_effort {
        parts.push(reasoning.clone());
    }
    parts.join(" · ")
}

pub(crate) fn render_skills_report(skills: &[SkillSummary]) -> String {
    if skills.is_empty() {
        return "No skills found.".to_string();
    }

    let total_active = skills
        .iter()
        .filter(|skill| skill.shadowed_by.is_none())
        .count();
    let mut lines = vec![
        "Skills".to_string(),
        format!("  {total_active} available skills"),
        String::new(),
    ];

    for scope in [
        DefinitionScope::Project,
        DefinitionScope::UserConfigHome,
        DefinitionScope::UserHome,
    ] {
        let group = skills
            .iter()
            .filter(|skill| skill.source.report_scope() == scope)
            .collect::<Vec<_>>();
        if group.is_empty() {
            continue;
        }

        lines.push(format!("{}:", scope.label()));
        for skill in group {
            let mut parts = vec![skill.name.clone()];
            if let Some(description) = &skill.description {
                parts.push(description.clone());
            }
            if let Some(detail) = skill.origin.detail_label() {
                parts.push(detail.to_string());
            }
            let detail = parts.join(" · ");
            match skill.shadowed_by {
                Some(winner) => lines.push(format!("  (shadowed by {}) {detail}", winner.label())),
                None => lines.push(format!("  {detail}")),
            }
        }
        lines.push(String::new());
    }

    lines.join("\n").trim_end().to_string()
}

pub(crate) fn render_skills_report_json_with_action(
    collection: &SkillCollection,
    action: &str,
) -> Value {
    let skills = &collection.skills;
    let metadata_drift = &collection.metadata_drift;
    let active = skills
        .iter()
        .filter(|skill| skill.shadowed_by.is_none())
        .count();
    let has_drift = !metadata_drift.is_empty();
    let status = if has_drift { "degraded" } else { "ok" };
    // #410: add `count` field for polymorphic consumption parity with agents list
    json!({
        "kind": "skills",
        "status": status,
        "action": action,
        "count": skills.len(),
        "valid_count": skills.len(),
        "metadata_drift_count": metadata_drift.len(),
        "summary": {
            "total": skills.len(),
            "active": active,
            "shadowed": skills.len().saturating_sub(active),
        },
        "skills": skills.iter().map(skill_summary_json).collect::<Vec<_>>(),
        "metadata_drift": metadata_drift.iter().map(|drift| json!({
            "dir_name": &drift.dir_name,
            "frontmatter_name": &drift.frontmatter_name,
            "path": drift.path.display().to_string(),
        })).collect::<Vec<_>>(),
    })
}

pub(crate) fn render_skill_install_report(skill: &InstalledSkill) -> String {
    let mut lines = vec![
        "Skills".to_string(),
        format!("  Result           installed {}", skill.invocation_name),
        format!("  Invoke as        ${}", skill.invocation_name),
    ];
    if let Some(display_name) = &skill.display_name {
        lines.push(format!("  Display name     {display_name}"));
    }
    lines.push(format!("  Source           {}", skill.source.display()));
    lines.push(format!(
        "  Registry         {}",
        skill.registry_root.display()
    ));
    lines.push(format!(
        "  Installed path   {}",
        skill.installed_path.display()
    ));
    lines.join("\n")
}

pub(crate) fn render_skill_install_report_json(skill: &InstalledSkill) -> Value {
    json!({
        "kind": "skills",
        "status": "ok",
        "action": "install",
        "result": "installed",
        "invocation_name": &skill.invocation_name,
        "invoke_as": format!("${}", skill.invocation_name),
        "display_name": &skill.display_name,
        "source": skill.source.display().to_string(),
        "registry_root": skill.registry_root.display().to_string(),
        "installed_path": skill.installed_path.display().to_string(),
    })
}

pub(crate) fn render_skills_missing_argument_json(
    action: &str,
    argument: &str,
    hint: &str,
) -> Value {
    json!({
        "kind": "skills",
        "action": action,
        "status": "error",
        "error_kind": "missing_argument",
        "argument": argument,
        "hint": hint,
    })
}

pub(crate) fn render_skill_install_error_json(target: &str, error: &std::io::Error) -> Value {
    let source_kind = skill_install_source_kind(target);
    json!({
        "kind": "skills",
        "action": "install",
        "status": "error",
        "error_kind": "invalid_install_source",
        "source": target,
        "source_kind": source_kind,
        "reason": io_error_reason(error),
        "message": format!("invalid install source: {error}"),
        "hint": match source_kind {
            "url" => "Remote skill install is not supported yet; pass a local directory containing SKILL.md or a markdown file.",
            "name" => "Skill install expects a local path, not a registry name. Pass a directory containing SKILL.md or a markdown file.",
            _ => "Check that the path exists and is a directory containing SKILL.md or a markdown file.",
        },
    })
}

pub(crate) fn render_skill_uninstall_report(skill: &UninstalledSkill) -> String {
    format!(
        "Skills\n  Result           uninstalled {}\n  Registry         {}\n  Removed path     {}\n  Remaining        {}",
        skill.invocation_name,
        skill.registry_root.display(),
        skill.removed_path.display(),
        format_optional_list(&skill.available_names)
    )
}

pub(crate) fn render_skill_uninstall_report_json(skill: &UninstalledSkill) -> Value {
    json!({
        "kind": "skills",
        "status": "ok",
        "action": "uninstall",
        "result": "removed",
        "removed": &skill.invocation_name,
        "skills_dir": skill.registry_root.display().to_string(),
        "removed_path": skill.removed_path.display().to_string(),
        "available_names": &skill.available_names,
    })
}

pub(crate) fn render_skill_uninstall_missing_json(
    requested: &str,
    registry_root: &Path,
    available_names: &[String],
) -> Value {
    json!({
        "kind": "skills",
        "status": "error",
        "action": "uninstall",
        "error_kind": "skill_not_found",
        "requested": requested,
        "skills_dir": registry_root.display().to_string(),
        "available_names": available_names,
        "message": format!("skill '{requested}' not found"),
        "hint": "Run `claw skills list` to see available skills.",
    })
}

pub(crate) fn skill_install_source_kind(source: &str) -> &'static str {
    let trimmed = source.trim();
    if trimmed.contains("://") {
        "url"
    } else if Path::new(trimmed).is_absolute()
        || trimmed.starts_with('.')
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        "path"
    } else {
        "name"
    }
}

pub(crate) fn io_error_reason(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::NotFound => "not_found",
        std::io::ErrorKind::AlreadyExists => "already_exists",
        std::io::ErrorKind::PermissionDenied => "permission_denied",
        std::io::ErrorKind::InvalidInput => "invalid",
        _ => "io_error",
    }
}

pub(crate) fn render_mcp_summary_report(cwd: &Path, mcp: &McpConfigCollection) -> String {
    let servers = mcp.servers();
    let mut lines = vec![
        "MCP".to_string(),
        format!("  Working directory {}", cwd.display()),
        format!("  Configured servers {}", mcp.valid_count()),
        format!("  Total entries     {}", mcp.total_configured()),
        format!("  Invalid entries   {}", mcp.invalid_count()),
    ];
    if servers.is_empty() {
        lines.push("  No valid MCP servers configured.".to_string());
    }

    if !servers.is_empty() {
        lines.push(String::new());
        for (name, server) in servers {
            lines.push(format!(
                "  {name:<16} {transport:<13} {scope:<7} {summary}",
                transport = mcp_transport_label(&server.config),
                scope = config_source_label(server.scope),
                summary = mcp_server_summary(&server.config)
            ));
        }
    }

    if !mcp.invalid_servers().is_empty() {
        lines.push(String::new());
        lines.push("  Invalid MCP servers".to_string());
        for invalid in mcp.invalid_servers() {
            lines.push(format!("    - {}: {}", invalid.name, invalid.reason));
        }
    }

    lines.join("\n")
}

pub(crate) fn render_mcp_summary_report_json(cwd: &Path, mcp: &McpConfigCollection) -> Value {
    json!({
        "kind": "mcp",
        "action": "list",
        "count": mcp.valid_count(),
        "working_directory": cwd.display().to_string(),
        "configured_servers": mcp.valid_count(),
        "total_configured": mcp.total_configured(),
        "valid_count": mcp.valid_count(),
        "invalid_count": mcp.invalid_count(),
        "invalid_servers": invalid_mcp_servers_json(mcp.invalid_servers()),
        "servers": mcp
            .servers()
            .iter()
            .map(|(name, server)| mcp_server_json(name, server))
            .collect::<Vec<_>>(),
    })
}

pub(crate) fn invalid_mcp_servers_json(invalid_servers: &[McpInvalidServerConfig]) -> Value {
    Value::Array(
        invalid_servers
            .iter()
            .map(|server| {
                json!({
                    "name": &server.name,
                    "scope": config_source_json(server.scope),
                    "path": server.path.display().to_string(),
                    "error_field": &server.error_field,
                    "reason": &server.reason,
                    "valid": false,
                })
            })
            .collect::<Vec<_>>(),
    )
}

pub(crate) fn render_mcp_server_report(
    cwd: &Path,
    server_name: &str,
    mcp: &McpConfigCollection,
) -> String {
    let Some(server) = mcp.get(server_name) else {
        return format!(
            "MCP\n  Working directory {}\n  Result            server `{server_name}` is not configured",
            cwd.display()
        );
    };

    let mut lines = vec![
        "MCP".to_string(),
        format!("  Working directory {}", cwd.display()),
        format!("  Name              {server_name}"),
        format!("  Scope             {}", config_source_label(server.scope)),
        format!("  Required          {}", server.required),
        format!(
            "  Transport         {}",
            mcp_transport_label(&server.config)
        ),
    ];

    match &server.config {
        McpServerConfig::Stdio(config) => {
            lines.push(format!("  Command           {}", config.command));
            lines.push(format!(
                "  Args              {}",
                format_optional_list(&config.args)
            ));
            lines.push(format!(
                "  Env keys          {}",
                format_optional_keys(config.env.keys().cloned().collect())
            ));
            lines.push(format!(
                "  Tool timeout      {}",
                config
                    .tool_call_timeout_ms
                    .map_or_else(|| "<default>".to_string(), |value| format!("{value} ms"))
            ));
        }
        McpServerConfig::Sse(config) | McpServerConfig::Http(config) => {
            lines.push(format!("  URL               {}", config.url));
            lines.push(format!(
                "  Header keys       {}",
                format_optional_keys(config.headers.keys().cloned().collect())
            ));
            lines.push(format!(
                "  Header helper     {}",
                config.headers_helper.as_deref().unwrap_or("<none>")
            ));
            lines.push(format!(
                "  OAuth             {}",
                format_mcp_oauth(config.oauth.as_ref())
            ));
        }
        McpServerConfig::Ws(config) => {
            lines.push(format!("  URL               {}", config.url));
            lines.push(format!(
                "  Header keys       {}",
                format_optional_keys(config.headers.keys().cloned().collect())
            ));
            lines.push(format!(
                "  Header helper     {}",
                config.headers_helper.as_deref().unwrap_or("<none>")
            ));
        }
        McpServerConfig::Sdk(config) => {
            lines.push(format!("  SDK name          {}", config.name));
        }
        McpServerConfig::ManagedProxy(config) => {
            lines.push(format!("  URL               {}", config.url));
            lines.push(format!("  Proxy id          {}", config.id));
        }
    }

    lines.join("\n")
}

pub(crate) fn render_mcp_server_report_json(
    cwd: &Path,
    server_name: &str,
    mcp: &McpConfigCollection,
) -> Value {
    match mcp.get(server_name) {
        Some(server) => json!({
            "kind": "mcp",
            "action": "show",
            "status": "ok",
            "working_directory": cwd.display().to_string(),
            "found": true,
            "server": mcp_server_json(server_name, server),
            "total_configured": mcp.total_configured(),
            "valid_count": mcp.valid_count(),
            "invalid_count": mcp.invalid_count(),
            "invalid_servers": invalid_mcp_servers_json(mcp.invalid_servers()),
        }),
        None => json!({
            "kind": "mcp",
            "action": "show",
            "status": "error",
            "error_kind": "server_not_found",
            "working_directory": cwd.display().to_string(),
            "found": false,
            "server_name": server_name,
            "message": format!("server `{server_name}` is not configured"),
            // #761: hint so callers know how to enumerate configured MCP servers
            "hint": "Run `claw mcp list` to see configured servers.",
            "total_configured": mcp.total_configured(),
            "valid_count": mcp.valid_count(),
            "invalid_count": mcp.invalid_count(),
            "invalid_servers": invalid_mcp_servers_json(mcp.invalid_servers()),
        }),
    }
}

pub(crate) fn normalize_optional_args(args: Option<&str>) -> Option<&str> {
    args.map(str::trim).filter(|value| !value.is_empty())
}

pub(crate) fn is_help_arg(arg: &str) -> bool {
    matches!(arg, "help" | "-h" | "--help")
}

pub(crate) fn help_path_from_args(args: &str) -> Option<Vec<&str>> {
    let parts = args.split_whitespace().collect::<Vec<_>>();
    let help_index = parts.iter().position(|part| is_help_arg(part))?;
    Some(parts[..help_index].to_vec())
}

pub(crate) fn render_agents_usage(unexpected: Option<&str>) -> String {
    let mut lines = vec![
        "Agents".to_string(),
        "  Usage            /agents [list|show <name>|create <name>|help]".to_string(),
        "  Direct CLI       claw agents [list|show <name>|create <name>|help]".to_string(),
        "  Format           TOML files (.toml); create scaffolds .claw/agents/<name>.toml"
            .to_string(),
        "  Sources          .claw/agents, ~/.claw/agents, $CLAW_CONFIG_HOME/agents".to_string(),
    ];
    if let Some(args) = unexpected {
        lines.push(format!("  Unexpected       {args}"));
    }
    lines.join("\n")
}

pub(crate) fn render_agents_usage_json(unexpected: Option<&str>) -> Value {
    json!({
        "kind": "agents",
        "action": "help",
        "ok": unexpected.is_none(),
        "status": if unexpected.is_some() { "error" } else { "ok" },
        "usage": {
            "slash_command": "/agents [list|show <name>|create <name>|help]",
            "direct_cli": "claw agents [list|show <name>|create <name>|help]",
            "format": "toml",
            "create": "claw agents create <name>",
            "sources": [".claw/agents", "~/.claw/agents", "~/.codex/agents", "$CLAW_CONFIG_HOME/agents"],
        },
        "unexpected": unexpected,
    })
}

pub(crate) fn render_skills_usage(unexpected: Option<&str>) -> String {
    let mut lines = vec![
        "Skills".to_string(),
        "  Usage            /skills [list|show <name>|install [--project] <path>|uninstall <name>|help|<skill> [args]]".to_string(),
        "  Alias            /skill".to_string(),
        "  Direct CLI       claw skills [list|show <name>|install [--project] <path>|uninstall <name>|help|<skill> [args]]".to_string(),
        "  Lifecycle        install <path>, uninstall <name>".to_string(),
        "  Invoke           /skills help overview -> $help overview".to_string(),
        "  Install root     $CLAW_CONFIG_HOME/skills or ~/.claw/skills (use --project for .claw/skills)".to_string(),
        "  Sources          .claw/skills, .omc/skills, .agents/skills, .codex/skills, .claude/skills, ~/.claw/skills, ~/.omc/skills, ~/.claude/skills/omc-learned, ~/.codex/skills, ~/.claude/skills, legacy /commands".to_string(),
    ];
    if let Some(args) = unexpected {
        lines.push(format!("  Unexpected       {args}"));
    }
    lines.join("\n")
}

pub(crate) fn render_skills_usage_json(unexpected: Option<&str>) -> Value {
    json!({
        "kind": "skills",
        "action": "help",
        "ok": unexpected.is_none(),
        "status": if unexpected.is_some() { "error" } else { "ok" },
        "usage": {
            "slash_command": "/skills [list|show <name>|install <path>|uninstall <name>|help|<skill> [args]]",
            "aliases": ["/skill"],
            "direct_cli": "claw skills [list|show <name>|install <path>|uninstall <name>|help|<skill> [args]]",
            "lifecycle": ["install <path>", "uninstall <name>"],
            "invoke": "/skills help overview -> $help overview",
            "install_root": "$CLAW_CONFIG_HOME/skills or ~/.claw/skills",
            "sources": [
                ".claw/skills",
                ".omc/skills",
                ".agents/skills",
                ".codex/skills",
                ".claude/skills",
                "~/.claw/skills",
                "~/.omc/skills",
                "~/.claude/skills/omc-learned",
                "~/.codex/skills",
                "~/.claude/skills",
                "legacy /commands",
                "legacy fallback dirs still load automatically"
            ],
        },
        "unexpected": unexpected,
    })
}

pub(crate) fn render_mcp_usage(unexpected: Option<&str>) -> String {
    let mut lines = vec![
        "MCP".to_string(),
        "  Usage            /mcp [list|show <server>|help]".to_string(),
        "  Direct CLI       claw mcp [list|show <server>|help]".to_string(),
        "  Sources          .claw/settings.json, .claw/settings.local.json".to_string(),
    ];
    if let Some(args) = unexpected {
        lines.push(format!("  Unexpected       {args}"));
    }
    lines.join("\n")
}

pub(crate) fn render_mcp_missing_argument_text(action: &str) -> String {
    let hint = match action {
        "show" => "use `claw mcp show <server>` to inspect a server",
        _ => "provide the required argument for this MCP action",
    };
    format!(
        "MCP\n  Error            missing argument for '{action}'\n  Hint             {hint}\n  Usage            /mcp [list|show <server>|help]"
    )
}

pub(crate) fn render_mcp_missing_argument_json(action: &str) -> Value {
    let (message, hint) = match action {
        "show" => (
            "mcp show requires a server name",
            "Usage: claw mcp show <server>",
        ),
        _ => (
            "mcp action requires an argument",
            "Usage: claw mcp [list|show <server>|help]",
        ),
    };
    json!({
        "kind": "mcp",
        "action": action,
        "ok": false,
        "status": "error",
        "error_kind": "missing_argument",
        "message": message,
        "hint": hint,
        "usage": {
            "slash_command": "/mcp [list|show <server>|help]",
            "direct_cli": "claw mcp [list|show <server>|help]",
            "sources": [".claw/settings.json", ".claw/settings.local.json"],
        },
        "unexpected": Value::Null,
    })
}

pub(crate) fn render_mcp_usage_json(unexpected: Option<&str>) -> Value {
    // #748: add error_kind when unexpected is set, matching agents/plugins unknown-subcommand shape.
    let error_kind: Value = if unexpected.is_some() {
        json!("unknown_mcp_action")
    } else {
        Value::Null
    };
    // #774: add hint field so unknown_mcp_action errors have non-null hint parity
    // with agents/plugins unknown-subcommand envelopes.
    let hint: Value = if unexpected.is_some() {
        json!("Use: list, show <server>, or help")
    } else {
        Value::Null
    };
    json!({
        "kind": "mcp",
        "action": "help",
        "ok": unexpected.is_none(),
        "status": if unexpected.is_some() { "error" } else { "ok" },
        "error_kind": error_kind,
        "hint": hint,
        "usage": {
            "slash_command": "/mcp [list|show <server>|help]",
            "direct_cli": "claw mcp [list|show <server>|help]",
            "sources": [".claw.json", ".claw/settings.json", ".claw/settings.local.json"],
        },
        "unexpected": unexpected,
    })
}

pub(crate) fn config_source_label(source: ConfigSource) -> &'static str {
    match source {
        ConfigSource::User => "user",
        ConfigSource::Project => "project",
        ConfigSource::Local => "local",
    }
}

pub(crate) fn mcp_transport_label(config: &McpServerConfig) -> &'static str {
    match config {
        McpServerConfig::Stdio(_) => "stdio",
        McpServerConfig::Sse(_) => "sse",
        McpServerConfig::Http(_) => "http",
        McpServerConfig::Ws(_) => "ws",
        McpServerConfig::Sdk(_) => "sdk",
        McpServerConfig::ManagedProxy(_) => "managed-proxy",
    }
}

pub(crate) fn mcp_server_summary(config: &McpServerConfig) -> String {
    match config {
        McpServerConfig::Stdio(config) => {
            if config.args.is_empty() {
                config.command.clone()
            } else {
                format!("{} {}", config.command, config.args.join(" "))
            }
        }
        McpServerConfig::Sse(config) | McpServerConfig::Http(config) => config.url.clone(),
        McpServerConfig::Ws(config) => config.url.clone(),
        McpServerConfig::Sdk(config) => config.name.clone(),
        McpServerConfig::ManagedProxy(config) => format!("{} ({})", config.id, config.url),
    }
}

pub(crate) fn format_optional_list(values: &[String]) -> String {
    if values.is_empty() {
        "<none>".to_string()
    } else {
        values.join(" ")
    }
}

pub(crate) fn format_optional_keys(mut keys: Vec<String>) -> String {
    if keys.is_empty() {
        return "<none>".to_string();
    }
    keys.sort();
    keys.join(", ")
}

pub(crate) fn format_mcp_oauth(oauth: Option<&McpOAuthConfig>) -> String {
    let Some(oauth) = oauth else {
        return "<none>".to_string();
    };

    let mut parts = Vec::new();
    if let Some(client_id) = &oauth.client_id {
        parts.push(format!("client_id={client_id}"));
    }
    if let Some(port) = oauth.callback_port {
        parts.push(format!("callback_port={port}"));
    }
    if let Some(url) = &oauth.auth_server_metadata_url {
        parts.push(format!("metadata_url={url}"));
    }
    if let Some(xaa) = oauth.xaa {
        parts.push(format!("xaa={xaa}"));
    }
    if parts.is_empty() {
        "enabled".to_string()
    } else {
        parts.join(", ")
    }
}

pub(crate) fn definition_source_id(source: DefinitionSource) -> &'static str {
    match source {
        DefinitionSource::ProjectClaw
        | DefinitionSource::ProjectCodex
        | DefinitionSource::ProjectClaude => "project_claw",
        DefinitionSource::UserClawConfigHome | DefinitionSource::UserCodexHome => {
            "user_claw_config_home"
        }
        DefinitionSource::UserClaw | DefinitionSource::UserCodex | DefinitionSource::UserClaude => {
            "user_claw"
        }
    }
}

pub(crate) fn definition_source_json(source: DefinitionSource) -> Value {
    definition_source_json_with_detail(source, None)
}

pub(crate) fn definition_source_json_with_detail(
    source: DefinitionSource,
    detail_label: Option<&'static str>,
) -> Value {
    json!({
        "id": definition_source_id(source),
        "label": source.label(),
        "detail_label": detail_label,
    })
}

pub(crate) fn agent_summary_json(agent: &AgentSummary) -> Value {
    json!({
        "name": &agent.name,
        "description": &agent.description,
        "model": &agent.model,
        "reasoning_effort": &agent.reasoning_effort,
        "source": definition_source_json(agent.source),
        "active": agent.shadowed_by.is_none(),
        "shadowed_by": agent.shadowed_by.map(definition_source_json),
        // #728: expose on-disk path so callers can inspect the agent file directly
        "path": agent.path.as_ref().map(|p| p.display().to_string()),
    })
}

pub(crate) fn skill_origin_id(origin: SkillOrigin) -> &'static str {
    match origin {
        SkillOrigin::SkillsDir => "skills_dir",
        SkillOrigin::LegacyCommandsDir => "legacy_commands_dir",
    }
}

pub(crate) fn skill_origin_json(origin: SkillOrigin) -> Value {
    json!({
        "id": skill_origin_id(origin),
        "detail_label": origin.detail_label(),
    })
}

pub(crate) fn skill_summary_json(skill: &SkillSummary) -> Value {
    json!({
        "name": &skill.name,
        "description": &skill.description,
        "source": definition_source_json_with_detail(skill.source, skill.origin.detail_label()),
        "origin": skill_origin_json(skill.origin),
        "active": skill.shadowed_by.is_none(),
        "shadowed_by": skill.shadowed_by.map(definition_source_json),
        // #729: path parity with agent_summary_json
        "path": skill.path.as_ref().map(|p| p.display().to_string()),
    })
}

pub(crate) fn config_source_id(source: ConfigSource) -> &'static str {
    match source {
        ConfigSource::User => "user",
        ConfigSource::Project => "project",
        ConfigSource::Local => "local",
    }
}

pub(crate) fn config_source_json(source: ConfigSource) -> Value {
    json!({
        "id": config_source_id(source),
        "label": config_source_label(source),
    })
}

pub(crate) fn mcp_transport_json(config: &McpServerConfig) -> Value {
    let label = mcp_transport_label(config);
    json!({
        "id": label,
        "label": label,
    })
}

pub(crate) fn mcp_oauth_json(oauth: Option<&McpOAuthConfig>) -> Value {
    let Some(oauth) = oauth else {
        return Value::Null;
    };
    json!({
        "client_id": &oauth.client_id,
        "callback_port": oauth.callback_port,
        "auth_server_metadata_url": &oauth.auth_server_metadata_url,
        "xaa": oauth.xaa,
    })
}

pub(crate) fn mcp_server_details_json(config: &McpServerConfig) -> Value {
    // #90: redact sensitive fields — args/url/headers_helper can contain
    // credentials. Show structure without leaking secrets.
    match config {
        McpServerConfig::Stdio(config) => json!({
            "command": &config.command,
            "args_count": config.args.len(),
            "env_keys": config.env.keys().cloned().collect::<Vec<_>>(),
            "tool_call_timeout_ms": config.tool_call_timeout_ms,
        }),
        McpServerConfig::Sse(config) | McpServerConfig::Http(config) => {
            let redacted_url = redact_url(&config.url);
            json!({
                "url": redacted_url,
                "header_keys": config.headers.keys().cloned().collect::<Vec<_>>(),
                "headers_helper_configured": config.headers_helper.is_some(),
                "oauth": mcp_oauth_json(config.oauth.as_ref()),
            })
        }
        McpServerConfig::Ws(config) => {
            let redacted_url = redact_url(&config.url);
            json!({
                "url": redacted_url,
                "header_keys": config.headers.keys().cloned().collect::<Vec<_>>(),
                "headers_helper_configured": config.headers_helper.is_some(),
            })
        }
        McpServerConfig::Sdk(config) => json!({
            "name": &config.name,
        }),
        McpServerConfig::ManagedProxy(config) => json!({
            "url": redact_url(&config.url),
            "id": &config.id,
        }),
    }
}

pub(crate) fn redact_url(url: &str) -> String {
    // #90: strip query params which may contain tokens, keep scheme+host+path
    if let Some(query_start) = url.find('?') {
        format!("{}?...", &url[..query_start])
    } else {
        url.to_string()
    }
}

pub(crate) fn mcp_server_json(name: &str, server: &ScopedMcpServerConfig) -> Value {
    json!({
        "name": name,
        "valid": true,
        "required": server.required,
        "scope": config_source_json(server.scope),
        "transport": mcp_transport_json(&server.config),
        "summary": mcp_server_summary(&server.config),
        "details": mcp_server_details_json(&server.config),
    })
}
