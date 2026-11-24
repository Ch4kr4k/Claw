//! MCP and plugin reports (text and JSON).

#[allow(clippy::wildcard_imports)]
use super::*;

#[allow(clippy::unnecessary_wraps)]
pub(crate) fn render_mcp_report_for(
    loader: &ConfigLoader,
    cwd: &Path,
    args: Option<&str>,
) -> Result<String, runtime::ConfigError> {
    if let Some(args) = normalize_optional_args(args) {
        if let Some(help_path) = help_path_from_args(args) {
            return Ok(match help_path.as_slice() {
                [] => render_mcp_usage(None),
                ["show", ..] => render_mcp_usage(Some("show")),
                _ => render_mcp_usage(Some(&help_path.join(" "))),
            });
        }
    }

    match normalize_optional_args(args) {
        None | Some("list") => match loader.load() {
            Ok(runtime_config) => Ok(render_mcp_summary_report(cwd, runtime_config.mcp())),
            Err(err) => {
                let empty = McpConfigCollection::default();
                Ok(format!(
                    "Config load error\n  Status           fail\n  Summary          runtime config failed to load; reporting partial MCP view\n  Details          {err}\n  Hint             `claw doctor` classifies config parse errors; fix the listed field and rerun\n\n{}",
                    render_mcp_summary_report(cwd, &empty)
                ))
            }
        },
        Some(args) if is_help_arg(args) => Ok(render_mcp_usage(None)),
        Some("show") => Ok(render_mcp_missing_argument_text("show")),
        Some(args) if args.split_whitespace().next() == Some("show") => {
            let mut parts = args.split_whitespace();
            let _ = parts.next();
            let Some(server_name) = parts.next() else {
                return Ok(render_mcp_missing_argument_text("show"));
            };
            if parts.next().is_some() {
                return Ok(render_mcp_usage(Some(args)));
            }
            // #144: same degradation for `mcp show`; if config won't parse,
            // the specific server lookup can't succeed, so report the parse
            // error with context.
            match loader.load() {
                Ok(runtime_config) => Ok(render_mcp_server_report(
                    cwd,
                    server_name,
                    runtime_config.mcp(),
                )),
                Err(err) => Ok(format!(
                    "Config load error\n  Status           fail\n  Summary          runtime config failed to load; cannot resolve `{server_name}`\n  Details          {err}\n  Hint             `claw doctor` classifies config parse errors; fix the listed field and rerun"
                )),
            }
        }
        Some(args) if args.split_whitespace().next() == Some("list") && args.contains(' ') => {
            // `mcp list <filter>` — list does not accept arguments; treat as unsupported action.
            Ok(render_mcp_unsupported_action_text(
                args,
                "list accepts no filter argument; use `claw mcp list`",
            ))
        }
        Some(args) if matches!(args.split_whitespace().next(), Some("info" | "describe")) => {
            Ok(render_mcp_unsupported_action_text(
                args,
                "use `claw mcp show <server>` to inspect a server",
            ))
        }
        Some(args) => Ok(render_mcp_usage(Some(args))),
    }
}

pub(crate) fn render_mcp_unsupported_action_text(action: &str, hint: &str) -> String {
    format!(
        "MCP\n  Error            unsupported action '{action}'\n  Hint             {hint}\n  Usage            /mcp [list|show <server>|help]"
    )
}

pub(crate) fn render_mcp_unsupported_action_json(action: &str, hint: &str) -> Value {
    json!({
        "kind": "mcp",
        "action": "error",
        "ok": false,
        "error_kind": "unsupported_action",
        "requested_action": action,
        "hint": hint,
        "usage": {
            "slash_command": "/mcp [list|show <server>|help]",
            "direct_cli": "claw mcp [list|show <server>|help]",
        },
    })
}

#[allow(clippy::unnecessary_wraps)]
pub(crate) fn render_mcp_report_json_for(
    loader: &ConfigLoader,
    cwd: &Path,
    args: Option<&str>,
) -> Result<Value, runtime::ConfigError> {
    if let Some(args) = normalize_optional_args(args) {
        if let Some(help_path) = help_path_from_args(args) {
            return Ok(match help_path.as_slice() {
                [] => render_mcp_usage_json(None),
                ["show", ..] => render_mcp_usage_json(Some("show")),
                _ => render_mcp_usage_json(Some(&help_path.join(" "))),
            });
        }
    }

    match normalize_optional_args(args) {
        None | Some("list") => match load_runtime_config_without_stderr_warnings(loader) {
            Ok(runtime_config) => {
                let mut value = render_mcp_summary_report_json(cwd, runtime_config.mcp());
                if let Some(map) = value.as_object_mut() {
                    map.insert(
                        "status".to_string(),
                        Value::String(
                            if runtime_config.mcp().has_invalid_servers() {
                                "degraded"
                            } else {
                                "ok"
                            }
                            .to_string(),
                        ),
                    );
                    map.insert("config_load_error".to_string(), Value::Null);
                }
                Ok(value)
            }
            Err(err) => {
                let empty = McpConfigCollection::default();
                let mut value = render_mcp_summary_report_json(cwd, &empty);
                if let Some(map) = value.as_object_mut() {
                    map.insert("status".to_string(), Value::String("degraded".to_string()));
                    map.insert(
                        "config_load_error".to_string(),
                        Value::String(err.to_string()),
                    );
                }
                Ok(value)
            }
        },
        Some(args) if is_help_arg(args) => Ok(render_mcp_usage_json(None)),
        Some("show") => Ok(render_mcp_missing_argument_json("show")),
        Some(args) if args.split_whitespace().next() == Some("show") => {
            let mut parts = args.split_whitespace();
            let _ = parts.next();
            let Some(server_name) = parts.next() else {
                return Ok(render_mcp_missing_argument_json("show"));
            };
            if parts.next().is_some() {
                return Ok(render_mcp_usage_json(Some(args)));
            }
            // #144: same degradation pattern for show action.
            match load_runtime_config_without_stderr_warnings(loader) {
                Ok(runtime_config) => {
                    let mut value =
                        render_mcp_server_report_json(cwd, server_name, runtime_config.mcp());
                    if let Some(map) = value.as_object_mut() {
                        if map.get("found") == Some(&Value::Bool(true)) {
                            map.insert(
                                "status".to_string(),
                                Value::String(
                                    if runtime_config.mcp().has_invalid_servers() {
                                        "degraded"
                                    } else {
                                        "ok"
                                    }
                                    .to_string(),
                                ),
                            );
                        }
                        map.insert("config_load_error".to_string(), Value::Null);
                    }
                    Ok(value)
                }
                Err(err) => Ok(serde_json::json!({
                    "kind": "mcp",
                    "action": "show",
                    "server": server_name,
                    "status": "degraded",
                    "config_load_error": err.to_string(),
                    "working_directory": cwd.display().to_string(),
                })),
            }
        }
        Some(args) if args.split_whitespace().next() == Some("list") && args.contains(' ') => {
            Ok(render_mcp_unsupported_action_json(
                args,
                "list accepts no filter argument; use `claw mcp list`",
            ))
        }
        Some(args) if matches!(args.split_whitespace().next(), Some("info" | "describe")) => {
            Ok(render_mcp_unsupported_action_json(
                args,
                "use `claw mcp show <server>` to inspect a server",
            ))
        }
        Some(args) => {
            // #681: unsupported mutation verbs (add, remove, delete, enable, disable)
            // and other unknown sub-actions return a typed error instead of help with exit 0.
            let verb = args.split_whitespace().next().unwrap_or(args);
            Ok(render_mcp_unsupported_action_json(
                args,
                &format!("`{verb}` is not a supported MCP sub-action; supported actions: list, show, help"),
            ))
        }
    }
}

#[must_use]
pub fn render_plugins_report(plugins: &[PluginSummary]) -> String {
    let mut lines = vec!["Plugins".to_string()];
    if plugins.is_empty() {
        lines.push("  No plugins installed.".to_string());
        return lines.join("\n");
    }
    for plugin in plugins {
        let enabled = if plugin.enabled {
            "enabled"
        } else {
            "disabled"
        };
        lines.push(format!(
            "  {name:<20} v{version:<10} {enabled}",
            name = plugin.metadata.name,
            version = plugin.metadata.version,
        ));
    }
    lines.join("\n")
}

#[must_use]
pub fn render_plugins_report_with_failures(
    plugins: &[PluginSummary],
    failures: &[PluginLoadFailure],
) -> String {
    let mut lines = vec!["Plugins".to_string()];

    // Show successfully loaded plugins
    if plugins.is_empty() {
        lines.push("  No plugins installed.".to_string());
    } else {
        for plugin in plugins {
            let enabled = if plugin.enabled {
                "enabled"
            } else {
                "disabled"
            };
            lines.push(format!(
                "  {name:<20} v{version:<10} {enabled}",
                name = plugin.metadata.name,
                version = plugin.metadata.version,
            ));
        }
    }

    // Show warnings for broken plugins
    if !failures.is_empty() {
        lines.push(String::new());
        lines.push("Warnings:".to_string());
        for failure in failures {
            lines.push(format!(
                "  ⚠️  Failed to load {} plugin from `{}`",
                failure.kind,
                failure.plugin_root.display()
            ));
            lines.push(format!("      Error: {}", failure.error()));
        }
    }

    lines.join("\n")
}

pub(crate) fn render_plugin_install_report(
    plugin_id: &str,
    plugin: Option<&PluginSummary>,
) -> String {
    let name = plugin.map_or(plugin_id, |plugin| plugin.metadata.name.as_str());
    let version = plugin.map_or("unknown", |plugin| plugin.metadata.version.as_str());
    let enabled = plugin.is_some_and(|plugin| plugin.enabled);
    format!(
        "Plugins\n  Result           installed {plugin_id}\n  Name             {name}\n  Version          {version}\n  Status           {}",
        if enabled { "enabled" } else { "disabled" }
    )
}

pub(crate) fn resolve_plugin_target(
    manager: &PluginManager,
    target: &str,
) -> Result<PluginSummary, PluginError> {
    let mut matches = manager
        .list_installed_plugins()?
        .into_iter()
        .filter(|plugin| plugin.metadata.id == target || plugin.metadata.name == target)
        .collect::<Vec<_>>();
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => Err(PluginError::NotFound(format!(
            "plugin `{target}` is not installed or discoverable"
        ))),
        _ => Err(PluginError::InvalidManifest(format!(
            "plugin name `{target}` is ambiguous; use the full plugin id"
        ))),
    }
}
