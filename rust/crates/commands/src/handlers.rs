//! The plugins, agents, MCP and skills slash commands, and custom agents.

#[allow(clippy::wildcard_imports)]
use super::*;

#[allow(clippy::too_many_lines)]
pub fn handle_plugins_slash_command(
    action: Option<&str>,
    target: Option<&str>,
    manager: &mut PluginManager,
) -> Result<PluginsCommandResult, PluginError> {
    match action {
        None | Some("list") => {
            let report = manager.installed_plugin_registry_report()?;
            let plugins: Vec<_> = if let Some(filter) = target {
                let needle = filter.to_lowercase();
                report
                    .summaries()
                    .into_iter()
                    .filter(|p| p.metadata.id.to_lowercase().contains(&needle))
                    .collect()
            } else {
                report.summaries().into_iter().collect()
            };
            let failures = report.failures();
            Ok(PluginsCommandResult {
                message: render_plugins_report_with_failures(&plugins, failures),
                reload_runtime: false,
            })
        }
        Some("install") => {
            let Some(target) = target else {
                return Ok(PluginsCommandResult {
                    message: "Usage: /plugins install <path>".to_string(),
                    reload_runtime: false,
                });
            };
            let install = manager.install(target)?;
            let plugin = manager
                .list_installed_plugins()?
                .into_iter()
                .find(|plugin| plugin.metadata.id == install.plugin_id);
            Ok(PluginsCommandResult {
                message: render_plugin_install_report(&install.plugin_id, plugin.as_ref()),
                reload_runtime: true,
            })
        }
        Some("enable") => {
            let Some(target) = target else {
                return Ok(PluginsCommandResult {
                    message: "Usage: /plugins enable <name>".to_string(),
                    reload_runtime: false,
                });
            };
            let plugin = resolve_plugin_target(manager, target)?;
            let already_enabled = plugin.enabled;
            manager.enable(&plugin.metadata.id)?;
            Ok(PluginsCommandResult {
                message: format!(
                    "Plugins\n  Result           {}\n  Name             {}\n  Version          {}\n  Status           enabled",
                    if already_enabled { "already enabled" } else { "enabled" },
                    plugin.metadata.name, plugin.metadata.version
                ),
                reload_runtime: !already_enabled,
            })
        }
        Some("disable") => {
            let Some(target) = target else {
                return Ok(PluginsCommandResult {
                    message: "Usage: /plugins disable <name>".to_string(),
                    reload_runtime: false,
                });
            };
            let plugin = resolve_plugin_target(manager, target)?;
            let already_disabled = !plugin.enabled;
            manager.disable(&plugin.metadata.id)?;
            Ok(PluginsCommandResult {
                message: format!(
                    "Plugins\n  Result           {}\n  Name             {}\n  Version          {}\n  Status           disabled",
                    if already_disabled { "already disabled" } else { "disabled" },
                    plugin.metadata.name, plugin.metadata.version
                ),
                reload_runtime: !already_disabled,
            })
        }
        Some("remove") | Some("uninstall") => {
            let Some(target) = target else {
                return Ok(PluginsCommandResult {
                    message: "Usage: /plugins uninstall <plugin-id>".to_string(),
                    reload_runtime: false,
                });
            };
            manager.uninstall(target)?;
            Ok(PluginsCommandResult {
                message: format!("Plugins\n  Result           uninstalled {target}"),
                reload_runtime: true,
            })
        }
        Some("update") => {
            let Some(target) = target else {
                return Ok(PluginsCommandResult {
                    message: "Usage: /plugins update <plugin-id>".to_string(),
                    reload_runtime: false,
                });
            };
            let update = manager.update(target)?;
            let plugin = manager
                .list_installed_plugins()?
                .into_iter()
                .find(|plugin| plugin.metadata.id == update.plugin_id);
            Ok(PluginsCommandResult {
                message: format!(
                    "Plugins\n  Result           updated {}\n  Name             {}\n  Old version      {}\n  New version      {}\n  Status           {}",
                    update.plugin_id,
                    plugin
                        .as_ref()
                        .map_or_else(|| update.plugin_id.clone(), |plugin| plugin.metadata.name.clone()),
                    update.old_version,
                    update.new_version,
                    plugin
                        .as_ref()
                        .map_or("unknown", |plugin| if plugin.enabled { "enabled" } else { "disabled" }),
                ),
                reload_runtime: true,
            })
        }
        Some("show" | "info" | "describe") => {
            // Show a named plugin by filtering the installed registry.
            // Without a target, shows all (same as list).
            let report = manager.installed_plugin_registry_report()?;
            let plugins: Vec<_> = if let Some(name) = target {
                let needle = name.to_lowercase();
                report
                    .summaries()
                    .into_iter()
                    .filter(|p| p.metadata.id.to_lowercase() == needle)
                    .collect()
            } else {
                report.summaries().into_iter().collect()
            };
            let failures = report.failures();
            Ok(PluginsCommandResult {
                message: render_plugins_report_with_failures(&plugins, failures),
                reload_runtime: false,
            })
        }
        // #743/#420: "help" was caught by Some(other) → unknown_plugins_action error with hint:null.
        // agents/mcp/skills all return a help envelope; plugins must match that parity.
        Some("help" | "-h" | "--help") => Ok(PluginsCommandResult {
            message: "Plugins\n  Usage            /plugins [list|show <id>|install <id>|enable <id>|disable <id>|uninstall <id>|update <id>|help]\n  Subcommands      list  show  install  enable  disable  uninstall  update  help"
                .to_string(),
            reload_runtime: false,
        }),
        Some(other) => Err(PluginError::CommandFailed(format!(
            "unknown_plugins_action: '{other}' is not a supported /plugins action.\nUse: list, show, install, enable, disable, uninstall, or update."
        ))),
    }
}

pub fn handle_agents_slash_command(args: Option<&str>, cwd: &Path) -> std::io::Result<String> {
    if let Some(args) = normalize_optional_args(args) {
        if let Some(help_path) = help_path_from_args(args) {
            return Ok(match help_path.as_slice() {
                [] => render_agents_usage(None),
                _ => render_agents_usage(Some(&help_path.join(" "))),
            });
        }
    }

    match normalize_optional_args(args) {
        None | Some("list") => {
            let roots = discover_definition_roots(cwd, "agents");
            let agents = load_agents_from_roots(&roots)?;
            Ok(render_agents_report(&agents))
        }
        Some(args) if args.starts_with("list ") => {
            let filter = args["list ".len()..].trim().to_lowercase();
            // #803: reject flag-shaped tokens in text mode too (JSON guard was added in #792)
            if filter.starts_with('-') {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("unknown option for `agents list`: {filter}\nUsage: claw agents list [<filter>]\nFilters are name substrings, not flags."),
                ));
            }
            let roots = discover_definition_roots(cwd, "agents");
            let agents = load_agents_from_roots(&roots)?;
            let filtered: Vec<_> = agents
                .into_iter()
                .filter(|a| a.name.to_lowercase().contains(&filter))
                .collect();
            Ok(render_agents_report(&filtered))
        }
        Some("show" | "info" | "describe") => {
            let roots = discover_definition_roots(cwd, "agents");
            let agents = load_agents_from_roots(&roots)?;
            Ok(render_agents_report(&agents))
        }
        Some(args)
            if args.starts_with("show ")
                || args.starts_with("info ")
                || args.starts_with("describe ") =>
        {
            let name_raw = args
                .split_once(' ')
                .map(|(_, name)| name)
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            // #804: detect extra positional args (parity with JSON-mode fix #796)
            if name_raw.contains(' ') {
                let extra = name_raw.split_once(' ').map(|(_, e)| e).unwrap_or("");
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("unexpected extra arguments after agent name\nUsage: claw agents show <name>\nUnexpected extra: '{extra}'"),
                ));
            }
            let roots = discover_definition_roots(cwd, "agents");
            let agents = load_agents_from_roots(&roots)?;
            let matched: Vec<_> = agents
                .into_iter()
                .filter(|a| a.name.to_lowercase() == name_raw)
                .collect();
            if matched.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("agent not found: {name_raw}"),
                ));
            }
            Ok(render_agents_report(&matched))
        }
        Some("create") => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "missing_argument: agents create requires an agent name.\nUsage: claw agents create <name>",
        )),
        Some(args) if args.starts_with("create ") => {
            let mut parts = args.split_whitespace();
            let _ = parts.next();
            let Some(name) = parts.next() else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "missing_argument: agents create requires an agent name.\nUsage: claw agents create <name>",
                ));
            };
            if let Some(extra) = parts.next() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("unexpected extra arguments after agent name\nUsage: claw agents create <name>\nUnexpected extra: '{extra}'"),
                ));
            }
            let agent = create_agent(name, cwd)?;
            Ok(render_agent_create_report(&agent))
        }
        Some(args) if is_help_arg(args) => Ok(render_agents_usage(None)),
        Some(args) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unknown agents subcommand: {args}.\nSupported: list, show, create, help"),
        )),
    }
}

pub fn handle_agents_slash_command_json(args: Option<&str>, cwd: &Path) -> std::io::Result<Value> {
    if let Some(args) = normalize_optional_args(args) {
        if let Some(help_path) = help_path_from_args(args) {
            return Ok(match help_path.as_slice() {
                [] => render_agents_usage_json(None),
                _ => render_agents_usage_json(Some(&help_path.join(" "))),
            });
        }
    }

    match normalize_optional_args(args) {
        None | Some("list") => {
            let roots = discover_definition_roots(cwd, "agents");
            let collection = load_agents_from_roots_with_invalids(&roots)?;
            Ok(render_agents_report_json(cwd, &collection))
        }
        Some(args) if args.starts_with("list ") => {
            let filter = args["list ".len()..].trim().to_lowercase();
            // #792: unknown flags (--something) silently became filter strings, returning
            // empty success list instead of an error. Detect and reject flag-shaped tokens.
            if filter.starts_with('-') {
                return Ok(serde_json::json!({
                    "kind": "agents",
                    "action": "list",
                    "status": "error",
                    "error_kind": "unknown_option",
                    "unexpected": filter,
                    "hint": "Usage: claw agents list [<filter>]\nFilters are name substrings, not flags.",
                }));
            }
            let roots = discover_definition_roots(cwd, "agents");
            let collection = load_agents_from_roots_with_invalids(&roots)?;
            let filtered_agents: Vec<_> = collection
                .agents
                .into_iter()
                .filter(|a| a.name.to_lowercase().contains(&filter))
                .collect();
            let filtered_collection = AgentCollection {
                agents: filtered_agents,
                invalid_agents: collection.invalid_agents,
            };
            Ok(render_agents_report_json(cwd, &filtered_collection))
        }
        Some("show" | "info" | "describe") => {
            let roots = discover_definition_roots(cwd, "agents");
            let collection = load_agents_from_roots_with_invalids(&roots)?;
            Ok(render_agents_report_json_with_action(
                cwd,
                &collection,
                "show",
            ))
        }
        Some(args)
            if args.starts_with("show ")
                || args.starts_with("info ")
                || args.starts_with("describe ") =>
        {
            let name_raw = args
                .split_once(' ')
                .map(|(_, name)| name)
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            // #796: extra positional args after the name (e.g. `agents show foo extra`)
            // produced a confusing agent_not_found for "foo extra" instead of flagging
            // the unexpected extra argument.
            let (name, extra) = name_raw
                .split_once(' ')
                .map(|(n, e)| (n.to_string(), Some(e.to_string())))
                .unwrap_or_else(|| (name_raw.clone(), None));
            if let Some(extra_token) = extra {
                return Ok(serde_json::json!({
                    "kind": "agents",
                    "action": "show",
                    "status": "error",
                    "error_kind": "unexpected_extra_args",
                    "unexpected": extra_token,
                    "hint": format!("Usage: claw agents show <name>\nUnexpected extra: '{extra_token}'"),
                }));
            }
            let roots = discover_definition_roots(cwd, "agents");
            let collection = load_agents_from_roots_with_invalids(&roots)?;
            let matched: Vec<_> = collection
                .agents
                .into_iter()
                .filter(|a| a.name.to_lowercase() == name)
                .collect();
            if matched.is_empty() {
                return Ok(serde_json::json!({
                    "kind": "agents",
                    "action": "show",
                    "status": "error",
                    "error_kind": "agent_not_found",
                    "requested": name,
                    // #734: parity with skills show which always emits a message field
                    "message": format!("agent '{}' not found", name),
                    // #760: hint so callers know how to enumerate available agents
                    "hint": "Run `claw agents list` to see available agents.",
                }));
            }
            let matched_collection = AgentCollection {
                agents: matched,
                invalid_agents: collection.invalid_agents,
            };
            Ok(render_agents_report_json_with_action(
                cwd,
                &matched_collection,
                "show",
            ))
        }
        Some("create") => Ok(render_agents_missing_argument_json("create", "agent_name")),
        Some(args) if args.starts_with("create ") => {
            let mut parts = args.split_whitespace();
            let _ = parts.next();
            let Some(name) = parts.next() else {
                return Ok(render_agents_missing_argument_json("create", "agent_name"));
            };
            if let Some(extra) = parts.next() {
                return Ok(json!({
                    "kind": "agents",
                    "action": "create",
                    "status": "error",
                    "error_kind": "unexpected_extra_args",
                    "unexpected": extra,
                    "hint": format!("Usage: claw agents create <name>\nUnexpected extra: '{extra}'"),
                }));
            }
            match create_agent(name, cwd) {
                Ok(agent) => Ok(render_agent_create_report_json(&agent)),
                Err(error) => Ok(render_agent_create_error_json(name, &error)),
            }
        }
        Some(args) if is_help_arg(args) => Ok(render_agents_usage_json(None)),
        Some(args) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unknown agents subcommand: {args}.\nSupported: list, show, create, help"),
        )),
    }
}

pub fn handle_mcp_slash_command(
    args: Option<&str>,
    cwd: &Path,
) -> Result<String, runtime::ConfigError> {
    let loader = ConfigLoader::default_for(cwd);
    render_mcp_report_for(&loader, cwd, args)
}

pub fn handle_mcp_slash_command_json(
    args: Option<&str>,
    cwd: &Path,
) -> Result<Value, runtime::ConfigError> {
    let loader = ConfigLoader::default_for(cwd);
    render_mcp_report_json_for(&loader, cwd, args)
}

pub(crate) fn load_runtime_config_without_stderr_warnings(
    loader: &ConfigLoader,
) -> Result<RuntimeConfig, runtime::ConfigError> {
    loader
        .load_collecting_warnings()
        .map(|(runtime_config, _warnings)| runtime_config)
}

/// The skills available in `cwd` that are not shadowed by another with the
/// same name, as (name, description, file).
pub fn skill_inventory(cwd: &Path) -> std::io::Result<Vec<(String, String, Option<PathBuf>)>> {
    let roots = discover_skill_roots(cwd);
    Ok(load_skills_from_roots(&roots)?
        .into_iter()
        .filter(|skill| skill.shadowed_by.is_none())
        .map(|skill| {
            (
                skill.name,
                skill.description.unwrap_or_default(),
                skill.path,
            )
        })
        .collect())
}

pub fn handle_skills_slash_command(args: Option<&str>, cwd: &Path) -> std::io::Result<String> {
    if let Some(args) = normalize_optional_args(args) {
        if let Some(help_path) = help_path_from_args(args) {
            return Ok(match help_path.as_slice() {
                [] => render_skills_usage(None),
                ["install", ..] => render_skills_usage(Some("install")),
                _ => render_skills_usage(Some(&help_path.join(" "))),
            });
        }
    }

    match normalize_optional_args(args) {
        None | Some("list") => {
            let roots = discover_skill_roots(cwd);
            let skills = load_skills_from_roots(&roots)?;
            Ok(render_skills_report(&skills))
        }
        Some(args) if args.starts_with("list ") => {
            let filter = args["list ".len()..].trim().to_lowercase();
            // #803: reject flag-shaped tokens in text mode too (JSON guard was added in #792)
            if filter.starts_with('-') {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("unknown option for `skills list`: {filter}\nUsage: claw skills list [<filter>]\nFilters are name substrings, not flags."),
                ));
            }
            let roots = discover_skill_roots(cwd);
            let skills = load_skills_from_roots(&roots)?;
            let filtered: Vec<_> = skills
                .into_iter()
                .filter(|s| s.name.to_lowercase().contains(&filter))
                .collect();
            Ok(render_skills_report(&filtered))
        }
        Some("show" | "info" | "describe") => {
            let roots = discover_skill_roots(cwd);
            let skills = load_skills_from_roots(&roots)?;
            Ok(render_skills_report(&skills))
        }
        Some(args)
            if args.starts_with("show ")
                || args.starts_with("info ")
                || args.starts_with("describe ") =>
        {
            let name_raw = args
                .split_once(' ')
                .map(|(_, name)| name)
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            // #804: detect extra positional args (parity with JSON-mode fix #796)
            if name_raw.contains(' ') {
                let extra = name_raw.split_once(' ').map(|(_, e)| e).unwrap_or("");
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("unexpected extra arguments after skill name\nUsage: claw skills show <name>\nUnexpected extra: '{extra}'"),
                ));
            }
            let roots = discover_skill_roots(cwd);
            let skills = load_skills_from_roots(&roots)?;
            let matched: Vec<_> = skills
                .into_iter()
                .filter(|s| s.name.to_lowercase() == name_raw)
                .collect();
            // #805: text-mode show must return an error when skill not found (parity with JSON)
            if matched.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("skill '{name_raw}' not found\nRun `claw skills list` to see available skills."),
                ));
            }
            Ok(render_skills_report(&matched))
        }
        Some("install") => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "missing_argument: skills install requires an install source.\nUsage: claw skills install <path>",
        )),
        // #95: support --project flag for project-level install
        Some(args) if args.starts_with("install ") => {
            let rest = args["install ".len()..].trim();
            let (target, project_flag) = if let Some(t) = rest.strip_prefix("--project") {
                (t.trim_start().trim_start_matches('=').trim(), true)
            } else {
                (rest, false)
            };
            if target.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "missing_argument: skills install requires an install source.\nUsage: claw skills install [--project] <path>",
                ));
            }
            let install = if project_flag {
                let project_root = cwd.join(".claw").join("skills");
                install_skill_into(target, cwd, &project_root)?
            } else {
                install_skill(target, cwd)?
            };
            Ok(render_skill_install_report(&install))
        }
        Some("uninstall" | "remove" | "delete") => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "missing_argument: skills uninstall requires a skill name.\nUsage: claw skills uninstall <name>",
        )),
        Some(args)
            if args.starts_with("uninstall ")
                || args.starts_with("remove ")
                || args.starts_with("delete ") =>
        {
            let (_, target) = args.split_once(' ').unwrap_or_default();
            let target = target.trim();
            if target.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "missing_argument: skills uninstall requires a skill name.\nUsage: claw skills uninstall <name>",
                ));
            }
            match uninstall_skill(target)? {
                SkillUninstallOutcome::Removed(skill) => Ok(render_skill_uninstall_report(&skill)),
                SkillUninstallOutcome::Missing {
                    requested,
                    available_names,
                    ..
                } => Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "skill '{requested}' not found\nAvailable skills: {}\nRun `claw skills list` to see available skills.",
                        format_optional_list(&available_names)
                    ),
                )),
            }
        }
        Some(args) if is_help_arg(args) => Ok(render_skills_usage(None)),
        Some(args) => Ok(render_skills_usage(Some(args))),
    }
}

pub fn handle_skills_slash_command_json(args: Option<&str>, cwd: &Path) -> std::io::Result<Value> {
    if let Some(args) = normalize_optional_args(args) {
        if let Some(help_path) = help_path_from_args(args) {
            return Ok(match help_path.as_slice() {
                [] => render_skills_usage_json(None),
                ["install", ..] => render_skills_usage_json(Some("install")),
                _ => render_skills_usage_json(Some(&help_path.join(" "))),
            });
        }
    }

    match normalize_optional_args(args) {
        None | Some("list") => {
            let roots = discover_skill_roots(cwd);
            let collection = load_skills_from_roots_with_drift(&roots)?;
            Ok(render_skills_report_json_with_action(&collection, "list"))
        }
        Some(args) if args.starts_with("list ") => {
            let filter = args["list ".len()..].trim().to_lowercase();
            // #792: flag-shaped tokens silently became filter strings, returning
            // empty success list instead of an error. Detect and reject them.
            if filter.starts_with('-') {
                return Ok(serde_json::json!({
                    "kind": "skills",
                    "action": "list",
                    "status": "error",
                    "error_kind": "unknown_option",
                    "unexpected": filter,
                    "hint": "Usage: claw skills list [<filter>]\nFilters are name substrings, not flags.",
                }));
            }
            let roots = discover_skill_roots(cwd);
            let collection = load_skills_from_roots_with_drift(&roots)?;
            let filtered_skills: Vec<_> = collection
                .skills
                .into_iter()
                .filter(|s| s.name.to_lowercase().contains(&filter))
                .collect();
            let filtered_collection = SkillCollection {
                skills: filtered_skills,
                metadata_drift: collection.metadata_drift,
            };
            Ok(render_skills_report_json_with_action(
                &filtered_collection,
                "list",
            ))
        }
        Some("show" | "info" | "describe") => {
            let roots = discover_skill_roots(cwd);
            let collection = load_skills_from_roots_with_drift(&roots)?;
            Ok(render_skills_report_json_with_action(&collection, "show"))
        }
        Some(args)
            if args.starts_with("show ")
                || args.starts_with("info ")
                || args.starts_with("describe ") =>
        {
            let name_raw = args
                .split_once(' ')
                .map(|(_, name)| name)
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            // #796: extra positional args after the name (e.g. `skills show foo extra`)
            // produced a confusing skill_not_found for "foo extra" instead of flagging
            // the unexpected extra argument.
            let (name, extra) = name_raw
                .split_once(' ')
                .map(|(n, e)| (n.to_string(), Some(e.to_string())))
                .unwrap_or_else(|| (name_raw.clone(), None));
            if let Some(extra_token) = extra {
                return Ok(json!({
                    "kind": "skills",
                    "action": "show",
                    "status": "error",
                    "error_kind": "unexpected_extra_args",
                    "unexpected": extra_token,
                    "hint": format!("Usage: claw skills show <name>\nUnexpected extra: '{extra_token}'"),
                }));
            }
            let roots = discover_skill_roots(cwd);
            let collection = load_skills_from_roots_with_drift(&roots)?;
            let matched: Vec<_> = collection
                .skills
                .into_iter()
                .filter(|s| s.name.to_lowercase() == name)
                .collect();
            // #706: return typed error when named skill is not found instead of silent empty list
            if matched.is_empty() {
                return Ok(json!({
                    "kind": "skills",
                    "action": "show",
                    "status": "error",
                    "error_kind": "skill_not_found",
                    "message": format!("skill '{}' not found", name),
                    "requested": name,
                    // #761: hint so callers know how to enumerate available skills
                    "hint": "Run `claw skills list` to see available skills.",
                }));
            }
            let matched_collection = SkillCollection {
                skills: matched,
                metadata_drift: collection.metadata_drift,
            };
            Ok(render_skills_report_json_with_action(
                &matched_collection,
                "show",
            ))
        }
        Some("install") => Ok(render_skills_missing_argument_json(
            "install",
            "install_source",
            "Usage: claw skills install <path>",
        )),
        // #95: support --project flag for project-level install
        Some(args) if args.starts_with("install ") => {
            let rest = args["install ".len()..].trim();
            let (target, project_flag) = if let Some(t) = rest.strip_prefix("--project") {
                (t.trim_start().trim_start_matches('=').trim(), true)
            } else {
                (rest, false)
            };
            if target.is_empty() {
                return Ok(render_skills_missing_argument_json(
                    "install",
                    "install_source",
                    "Usage: claw skills install [--project] <path>",
                ));
            }
            let result = if project_flag {
                let project_root = cwd.join(".claw").join("skills");
                install_skill_into(target, cwd, &project_root)
            } else {
                install_skill(target, cwd)
            };
            match result {
                Ok(install) => Ok(render_skill_install_report_json(&install)),
                Err(error) => Ok(render_skill_install_error_json(target, &error)),
            }
        }
        Some("uninstall" | "remove" | "delete") => Ok(render_skills_missing_argument_json(
            "uninstall",
            "skill_name",
            "Usage: claw skills uninstall <name>",
        )),
        Some(args)
            if args.starts_with("uninstall ")
                || args.starts_with("remove ")
                || args.starts_with("delete ") =>
        {
            let (_, target) = args.split_once(' ').unwrap_or_default();
            let target = target.trim();
            if target.is_empty() {
                return Ok(render_skills_missing_argument_json(
                    "uninstall",
                    "skill_name",
                    "Usage: claw skills uninstall <name>",
                ));
            }
            match uninstall_skill(target)? {
                SkillUninstallOutcome::Removed(skill) => {
                    Ok(render_skill_uninstall_report_json(&skill))
                }
                SkillUninstallOutcome::Missing {
                    requested,
                    registry_root,
                    available_names,
                } => Ok(render_skill_uninstall_missing_json(
                    &requested,
                    &registry_root,
                    &available_names,
                )),
            }
        }
        Some(args) if is_help_arg(args) => Ok(render_skills_usage_json(None)),
        Some(args) => Ok(render_skills_usage_json(Some(args))),
    }
}

#[must_use]
pub fn classify_skills_slash_command(args: Option<&str>) -> SkillSlashDispatch {
    match normalize_optional_args(args) {
        None
        | Some(
            "list" | "help" | "-h" | "--help" | "show" | "info" | "describe" | "install"
            | "uninstall" | "remove" | "delete",
        ) => SkillSlashDispatch::Local,
        Some(args)
            if args
                .split_whitespace()
                .any(|part| matches!(part, "-h" | "--help")) =>
        {
            SkillSlashDispatch::Local
        }
        Some(args)
            if args.starts_with("install ")
                || args.starts_with("uninstall ")
                || args.starts_with("remove ")
                || args.starts_with("delete ") =>
        {
            SkillSlashDispatch::Local
        }
        Some(args)
            if args.starts_with("list ")
                || args.starts_with("show ")
                || args.starts_with("info ")
                || args.starts_with("describe ") =>
        {
            SkillSlashDispatch::Local
        }
        Some(args) => SkillSlashDispatch::Invoke(format!("${}", args.trim_start_matches('/'))),
    }
}

/// Resolve a skill invocation by validating the skill exists on disk before
/// returning the dispatch.  When the skill is not found, returns `Err` with a
/// human-readable message that lists nearby skill names.
pub fn resolve_skill_invocation(
    cwd: &Path,
    args: Option<&str>,
) -> Result<SkillSlashDispatch, String> {
    let dispatch = classify_skills_slash_command(args);
    if let SkillSlashDispatch::Invoke(ref prompt) = dispatch {
        // Extract the skill name from the "$skill [args]" prompt.
        let skill_token = prompt
            .trim_start_matches('$')
            .split_whitespace()
            .next()
            .unwrap_or_default();
        if !skill_token.is_empty() {
            if let Err(error) = resolve_skill_path(cwd, skill_token) {
                let mut message = format!("Unknown skill: {skill_token} ({error})");
                let roots = discover_skill_roots(cwd);
                if let Ok(available) = load_skills_from_roots(&roots) {
                    let names: Vec<String> = available
                        .iter()
                        .filter(|s| s.shadowed_by.is_none())
                        .map(|s| s.name.clone())
                        .collect();
                    if !names.is_empty() {
                        message.push_str("\n  Available skills: ");
                        message.push_str(&names.join(", "));
                    }
                }
                message.push_str("\n  Usage: /skills [list|show <name>|install <path>|uninstall <name>|help|<skill> [args]]");
                return Err(message);
            }
        }
    }
    Ok(dispatch)
}

/// A custom agent definition (`.claw/agents/`, `.claude/agents/`,
/// `~/.claude/agents/`, … as `/agents` lists them) the Agent tool runs
/// when its `subagent_type` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomAgent {
    pub name: String,
    pub description: Option<String>,
    pub model: Option<String>,
    /// The tools it may use, as written (Claude Code names such as `Read`
    /// or `Bash`); `None` for all of a general-purpose agent's.
    pub tools: Option<Vec<String>>,
    /// Its instructions: the file's body (Markdown) or
    /// `developer_instructions` (Codex TOML).
    pub prompt: String,
    pub path: PathBuf,
}

/// The custom agents for `cwd`, each name once (the first root wins, as in
/// `/agents`).
#[must_use]
pub fn custom_agents(cwd: &Path) -> Vec<CustomAgent> {
    let roots = discover_definition_roots(cwd, "agents");
    let Ok(agents) = load_agents_from_roots(&roots) else {
        return Vec::new();
    };
    agents
        .into_iter()
        .filter(|agent| agent.shadowed_by.is_none())
        .filter_map(|agent| {
            let path = agent.path?;
            let contents = fs::read_to_string(&path).ok()?;
            let (prompt, tools) = if path.extension().is_some_and(|ext| ext == "toml") {
                (
                    parse_toml_string(&contents, "developer_instructions")
                        .or_else(|| parse_toml_string(&contents, "instructions"))
                        .unwrap_or_default(),
                    None,
                )
            } else {
                (
                    markdown_body(&contents),
                    frontmatter_list(&contents, "tools"),
                )
            };
            Some(CustomAgent {
                name: agent.name,
                description: agent.description,
                model: agent.model,
                tools,
                prompt,
                path,
            })
        })
        .collect()
}

/// The custom agent called `name` (case-insensitive).
#[must_use]
pub fn find_custom_agent(cwd: &Path, name: &str) -> Option<CustomAgent> {
    custom_agents(cwd)
        .into_iter()
        .find(|agent| agent.name.eq_ignore_ascii_case(name.trim()))
}

/// What follows a Markdown file's frontmatter.
pub(crate) fn markdown_body(contents: &str) -> String {
    let Some(rest) = contents.strip_prefix("---") else {
        return contents.trim().to_string();
    };
    rest.find("\n---")
        .map_or(contents, |end| &rest[end + 4..])
        .trim()
        .to_string()
}

/// A frontmatter list: `key: a, b` or `key:` followed by `- a` lines.
pub(crate) fn frontmatter_list(contents: &str, key: &str) -> Option<Vec<String>> {
    let mut lines = contents.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut found: Option<Vec<String>> = None;
    for line in lines.take_while(|line| line.trim() != "---") {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix(&format!("{key}:")) {
            let value = value.trim().trim_start_matches('[').trim_end_matches(']');
            found = Some(
                value
                    .split(',')
                    .map(|item| unquote_frontmatter_value(item.trim()))
                    .filter(|item| !item.is_empty())
                    .collect(),
            );
        } else if let (Some(list), Some(item)) = (found.as_mut(), trimmed.strip_prefix("- ")) {
            list.push(unquote_frontmatter_value(item.trim()));
        } else if found
            .as_ref()
            .is_some_and(|list| !list.is_empty() || !trimmed.is_empty())
            && !line.starts_with(' ')
        {
            break;
        }
    }
    found.filter(|list| !list.is_empty())
}

pub fn resolve_skill_path(cwd: &Path, skill: &str) -> std::io::Result<PathBuf> {
    let requested = skill.trim().trim_start_matches('/').trim_start_matches('$');
    if requested.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "skill must not be empty",
        ));
    }

    let roots = discover_skill_roots(cwd);
    for root in &roots {
        let mut entries = Vec::new();
        for entry in fs::read_dir(&root.path)? {
            let entry = entry?;
            match root.origin {
                SkillOrigin::SkillsDir => {
                    if !entry.path().is_dir() {
                        continue;
                    }
                    let skill_path = entry.path().join("SKILL.md");
                    if !skill_path.is_file() {
                        continue;
                    }
                    let contents = fs::read_to_string(&skill_path)?;
                    let (name, _) = parse_skill_frontmatter(&contents);
                    entries.push((
                        name.unwrap_or_else(|| entry.file_name().to_string_lossy().to_string()),
                        skill_path,
                    ));
                }
                SkillOrigin::LegacyCommandsDir => {
                    let path = entry.path();
                    let markdown_path = if path.is_dir() {
                        let skill_path = path.join("SKILL.md");
                        if !skill_path.is_file() {
                            continue;
                        }
                        skill_path
                    } else if path
                        .extension()
                        .is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("md"))
                    {
                        path
                    } else {
                        continue;
                    };

                    let contents = fs::read_to_string(&markdown_path)?;
                    let fallback_name = markdown_path.file_stem().map_or_else(
                        || entry.file_name().to_string_lossy().to_string(),
                        |stem| stem.to_string_lossy().to_string(),
                    );
                    let (name, _) = parse_skill_frontmatter(&contents);
                    entries.push((name.unwrap_or(fallback_name), markdown_path));
                }
            }
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        if let Some((_, path)) = entries
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(requested))
        {
            return Ok(path);
        }
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("unknown skill: {requested}"),
    ))
}
