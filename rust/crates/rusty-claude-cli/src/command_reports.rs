//! Config, memory, init, diff, teleport, history and other command reports.

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn render_config_report(
    section: Option<&str>,
) -> Result<String, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let loader = ConfigLoader::default_for(&cwd);
    let discovered = loader.discover();
    let runtime_config = loader.load()?;

    let mut lines = vec![
        format!(
            "Config
  Working directory {}
  Loaded files      {}
  Merged keys       {}",
            cwd.display(),
            runtime_config.loaded_entries().len(),
            runtime_config.merged().len()
        ),
        "Discovered files".to_string(),
    ];
    for entry in discovered {
        let source = match entry.source {
            ConfigSource::User => "user",
            ConfigSource::Project => "project",
            ConfigSource::Local => "local",
        };
        let status = if runtime_config
            .loaded_entries()
            .iter()
            .any(|loaded_entry| loaded_entry.path == entry.path)
        {
            "loaded"
        } else {
            "missing"
        };
        lines.push(format!(
            "  {source:<7} {status:<7} {}",
            entry.path.display()
        ));
    }

    if let Some(section) = section {
        lines.push(format!("Merged section: {section}"));
        let rendered = match section {
            "env" => runtime_config.get("env").map(|value| value.render()),
            "hooks" => runtime_config.get("hooks").map(|value| value.render()),
            "model" => runtime_config.get("model").map(|value| value.render()),
            "plugins" => runtime_config
                .get("plugins")
                .or_else(|| runtime_config.get("enabledPlugins"))
                .map(|value| value.render()),
            "mcp" | "mcp_servers" | "mcpServers" => runtime_config
                .get("mcp")
                .or_else(|| runtime_config.get("mcp_servers"))
                .or_else(|| runtime_config.get("mcpServers"))
                .map(|value| value.render()),
            "sandbox" => runtime_config.get("sandbox").map(|value| value.render()),
            "permissions" => runtime_config
                .get("permissions")
                .map(|value| value.render()),
            "skills" => runtime_config.get("skills").map(|value| value.render()),
            "agents" => runtime_config.get("agents").map(|value| value.render()),
            "settings" => Some(runtime_config.as_json().render()),
            // #344: /config help shows available sections
            "help" => {
                lines.push("Available config sections:".to_string());
                lines.push("  env          Environment variables".to_string());
                lines.push("  hooks        Hook configuration".to_string());
                lines.push("  model        Model configuration".to_string());
                lines.push("  plugins      Plugin configuration".to_string());
                lines.push("  mcp          MCP server configuration".to_string());
                lines.push("  sandbox      Sandbox configuration".to_string());
                lines.push("  permissions  Permission rules".to_string());
                lines.push("  skills       Skills configuration".to_string());
                lines.push("  agents       Agent configuration".to_string());
                lines.push("  settings     Full merged settings".to_string());
                lines.push(format!("  Loaded keys: {}", runtime_config.merged().len()));
                return Ok(lines.join("\n"));
            }
            other => {
                lines.push(format!(
                    "  Unsupported config section '{other}'. Use: env, hooks, model, plugins, mcp, sandbox, permissions, skills, agents, or settings."
                ));
                return Ok(lines.join(
                    "
",
                ));
            }
        };
        lines.push(format!(
            "  {}",
            rendered.unwrap_or_else(|| "<unset>".to_string())
        ));
        return Ok(lines.join(
            "
",
        ));
    }

    lines.push("Merged JSON".to_string());
    lines.push(format!("  {}", runtime_config.as_json().render()));
    Ok(lines.join(
        "
",
    ))
}

pub(crate) fn render_config_json(
    section: Option<&str>,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let loader = ConfigLoader::default_for(&cwd);
    // #773: keep deprecation warnings in the JSON envelope, and #407: include
    // per-file status/reason/detail for every discovered config path.
    let inspection = loader.inspect_collecting_warnings();
    if section.is_some() {
        if let Some(error) = &inspection.load_error {
            return Err(error.clone().into());
        }
    }
    let runtime_config = inspection
        .runtime_config
        .clone()
        .unwrap_or_else(runtime::RuntimeConfig::empty);
    let loaded_files = runtime_config.loaded_entries().len();
    let merged_keys = runtime_config.merged().len();
    // #415: expose actual merged key-value pairs, not just count
    let merged_json_str = serde_json::json!(runtime_config
        .merged()
        .iter()
        .map(|(k, v)| { (k.clone(), serde_json::Value::String(v.render())) })
        .collect::<serde_json::Map<String, serde_json::Value>>());
    let files: Vec<_> = inspection
        .files
        .iter()
        .map(config_file_report_json)
        .collect();

    let warnings_json: Vec<serde_json::Value> = inspection
        .warnings
        .iter()
        .map(|w| serde_json::Value::String(w.clone()))
        .collect();

    let hook_validation = HookValidationSummary::from_config(&runtime_config);
    let has_hook_issues = hook_validation.has_invalid_hooks();
    let status_value = if inspection.load_error.is_some() {
        "error"
    } else if has_hook_issues {
        "degraded"
    } else {
        "ok"
    };
    let base = serde_json::json!({
        "kind": "config",
        "action": if section.is_some() { "show" } else { "list" },
        "status": status_value,
        "cwd": cwd.display().to_string(),
        "loaded_files": loaded_files,
        "merged_keys": merged_keys,
        "merged_key_count": merged_keys,
        "merged": merged_json_str,
        "merged_keys_meaning": "count of top-level keys in the effective merged JSON object",

        "files": files,
        "warnings": warnings_json,
        "load_error": inspection.load_error.clone(),
        "hook_validation": hook_validation.json_value(),
    });

    if let Some(section) = section {
        let section_rendered: Option<String> = match section {
            "env" => runtime_config.get("env").map(|v| v.render()),
            "hooks" => runtime_config.get("hooks").map(|v| v.render()),
            "model" => runtime_config.get("model").map(|v| v.render()),
            "plugins" => runtime_config
                .get("plugins")
                .or_else(|| runtime_config.get("enabledPlugins"))
                .map(|v| v.render()),
            // These sections are structurally present in config files but may not have
            // dedicated runtime_config keys yet; return null section_value rather than error.
            "mcp" | "mcp_servers" | "mcpServers" => runtime_config
                .get("mcp")
                .or_else(|| runtime_config.get("mcp_servers"))
                .or_else(|| runtime_config.get("mcpServers"))
                .map(|v| v.render()),
            "sandbox" => runtime_config.get("sandbox").map(|v| v.render()),
            "permissions" => runtime_config.get("permissions").map(|v| v.render()),
            "skills" => runtime_config.get("skills").map(|v| v.render()),
            "agents" => runtime_config.get("agents").map(|v| v.render()),
            "settings" => Some(runtime_config.as_json().render()),
            // #344: /config help returns structured section list
            "help" => {
                return Ok(serde_json::json!({
                    "kind": "config",
                    "action": "help",
                    "status": "ok",
                    "section": "help",
                    "available_sections": ["env", "hooks", "model", "plugins", "mcp", "sandbox", "permissions", "skills", "agents", "settings"],
                    "loaded_keys": runtime_config.merged().len(),
                }));
            }
            other => {
                // #741: populate hint field for unsupported section errors so callers reading
                // .hint get actionable guidance instead of null
                let hint = if matches!(other, "list" | "show" | "info") {
                    format!(
                        "'claw config {other}' is not a subcommand. To list all config: `claw config`. To inspect a section: `claw config <section>` where section is one of: env, hooks, model, plugins, mcp, sandbox, permissions, skills, agents, settings."
                    )
                } else {
                    format!(
                        "'{other}' is not a config section. Supported: env, hooks, model, plugins, mcp, sandbox, permissions, skills, agents, settings."
                    )
                };
                return Ok(serde_json::json!({
                    "kind": "config",
                    "action": "show",
                    "status": "error",
                    "error_kind": "unsupported_config_section",
                    "section": other,
                    "ok": false,
                    "error": format!("Unsupported config section '{other}'. Use: env, hooks, model, plugins, mcp, sandbox, permissions, skills, agents, or settings."),
                    "hint": hint,
                    "supported_sections": ["env", "hooks", "model", "plugins", "mcp", "sandbox", "permissions", "skills", "agents", "settings"],
                    "cwd": cwd.display().to_string(),
                    "loaded_files": loaded_files,
                    "files": base["files"].clone(),
                }));
            }
        };
        // Parse the rendered JSON string back into serde_json::Value so that
        // section_value is a real JSON object/array in the envelope, not a quoted string.
        let section_value: serde_json::Value = section_rendered
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(serde_json::Value::Null);
        let mut obj = base;
        let map = obj.as_object_mut().expect("base is object");
        map.insert(
            "section".to_string(),
            serde_json::Value::String(section.to_string()),
        );
        map.insert("section_value".to_string(), section_value);
        return Ok(obj);
    }

    Ok(base)
}

pub(crate) fn config_file_report_json(file: &ConfigFileReport) -> serde_json::Value {
    let source = match file.entry.source {
        ConfigSource::User => "user",
        ConfigSource::Project => "project",
        ConfigSource::Local => "local",
    };
    let mut object = serde_json::Map::new();
    object.insert(
        "path".to_string(),
        serde_json::Value::String(file.entry.path.display().to_string()),
    );
    object.insert(
        "source".to_string(),
        serde_json::Value::String(source.to_string()),
    );
    object.insert("loaded".to_string(), serde_json::Value::Bool(file.loaded));
    object.insert(
        "precedence_rank".to_string(),
        serde_json::Value::Number(serde_json::Number::from(file.precedence_rank)),
    );
    object.insert(
        "wins_for_keys".to_string(),
        serde_json::Value::Array(
            file.wins_for_keys
                .iter()
                .cloned()
                .map(serde_json::Value::String)
                .collect(),
        ),
    );
    object.insert(
        "shadowed_keys".to_string(),
        serde_json::Value::Array(
            file.shadowed_keys
                .iter()
                .cloned()
                .map(serde_json::Value::String)
                .collect(),
        ),
    );
    object.insert(
        "status".to_string(),
        serde_json::Value::String(file.status.as_str().to_string()),
    );
    if let Some(reason) = &file.reason {
        object.insert(
            "reason".to_string(),
            serde_json::Value::String(reason.clone()),
        );
        object.insert(
            "skip_reason".to_string(),
            serde_json::Value::String(reason.clone()),
        );
    }
    if let Some(detail) = &file.detail {
        object.insert(
            "detail".to_string(),
            serde_json::Value::String(detail.clone()),
        );
    }
    serde_json::Value::Object(object)
}

pub(crate) fn render_memory_report() -> Result<String, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let project_context = ProjectContext::discover(&cwd, DEFAULT_DATE)?;
    let mut lines = vec![format!(
        "Memory
  Working directory {}
  Instruction files {}",
        cwd.display(),
        project_context.instruction_files.len()
    )];
    if project_context.instruction_files.is_empty() {
        lines.push("Discovered files".to_string());
        lines.push(
            "  No CLAUDE.md, CLAW.md, AGENTS.md, or scoped instruction files discovered in the current directory ancestry."
                .to_string(),
        );
    } else {
        lines.push("Discovered files".to_string());
        for (index, file) in project_context.instruction_files.iter().enumerate() {
            let preview = file.content.lines().next().unwrap_or("").trim();
            let preview = if preview.is_empty() {
                "<empty>"
            } else {
                preview
            };
            lines.push(format!("  {}. {}", index + 1, file.path.display(),));
            lines.push(format!(
                "     source={} lines={} chars={} preview={}",
                file.source(),
                file.content.lines().count(),
                file.char_count(),
                preview
            ));
        }
    }
    lines.extend(render_auto_memory_lines(&cwd));
    Ok(lines.join(
        "
",
    ))
}

/// The auto memory part of `/memory`: where the model keeps its notes and
/// what it has saved.
pub(crate) fn render_auto_memory_lines(cwd: &Path) -> Vec<String> {
    let enabled = ConfigLoader::default_for(cwd)
        .load()
        .map_or(true, |config| runtime::memory_enabled(&config));
    let dir = runtime::memory_dir(cwd);
    let mut lines = vec![
        "Auto memory".to_string(),
        format!(
            "  Status           {}",
            if enabled {
                "on"
            } else {
                "off (autoMemoryEnabled / CLAW_AUTO_MEMORY)"
            }
        ),
        format!("  Folder           {}", dir.display()),
    ];
    let memories = runtime::list_memories(&dir);
    if memories.is_empty() {
        lines.push("  No memories saved yet. Ask claw to remember something, or correct it and it will save the lesson.".to_string());
    }
    for memory in memories {
        let kind = if memory.kind.is_empty() {
            String::new()
        } else {
            format!(" [{}]", memory.kind)
        };
        lines.push(format!("  - {}{kind}  {}", memory.name, memory.description));
    }
    lines.push(
        "  Edit or delete the files to change what claw remembers; ask it to forget something to have it do so."
            .to_string(),
    );
    lines
}

pub(crate) fn render_memory_json() -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let project_context = ProjectContext::discover(&cwd, DEFAULT_DATE)?;
    let files: Vec<_> = project_context
        .instruction_files
        .iter()
        .map(|f| {
            json!({
                "path": f.path.display().to_string(),
                "lines": f.content.lines().count(),
                "preview": f.content.lines().next().unwrap_or("").trim(),
            })
        })
        .collect();
    Ok(json!({
        "kind": "memory",
        "action": "list",
        "status": "ok",
        "cwd": cwd.display().to_string(),
        "instruction_files": files.len(),
        "files": files,
        "auto_memory": {
            "enabled": ConfigLoader::default_for(&cwd)
                .load()
                .map_or(true, |config| runtime::memory_enabled(&config)),
            "dir": runtime::memory_dir(&cwd).display().to_string(),
            "memories": runtime::list_memories(&runtime::memory_dir(&cwd))
                .into_iter()
                .map(|memory| json!({
                    "name": memory.name,
                    "description": memory.description,
                    "type": memory.kind,
                    "path": memory.path.display().to_string(),
                }))
                .collect::<Vec<_>>(),
        },
    }))
}

pub(crate) fn init_claude_md() -> Result<String, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let report = initialize_repo(&cwd)?;
    report.trust_created_config();
    Ok(report.render())
}

/// `claw trust`: shows each project config file in the current directory
/// whose settings are being ignored, and records the user's approval of that
/// exact content. Asks on a terminal only, so a command the model runs
/// (`echo y | claw trust`) cannot approve anything; inside the sandbox the
/// trust store is hidden as well.
pub(crate) fn run_trust() -> Result<(), Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let loader = ConfigLoader::default_for(&cwd);
    let files = loader.untrusted_files();
    if files.is_empty() {
        println!(
            "Nothing to trust: every config file in {} already applies.",
            cwd.display()
        );
        return Ok(());
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(
            "claw trust asks for confirmation on a terminal; run it yourself in this directory"
                .into(),
        );
    }
    for file in files {
        show_untrusted_file(&file);
        print!("Trust this exact content? Hooks, MCP servers and sandbox or permission settings in it apply on this machine. [y/N] ");
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if matches!(answer.trim(), "y" | "Y" | "yes") {
            loader.trust(&file)?;
            println!("Trusted. Any later change to the file needs a new approval.\n");
        } else {
            println!("Left untrusted.\n");
        }
    }
    Ok(())
}

fn show_untrusted_file(file: &runtime::UntrustedConfigFile) {
    println!("── {} ──", printable(&file.path.display().to_string()));
    println!("{}", printable(file.contents.trim_end()));
    println!("──");
    println!(
        "Ignored until trusted: {}",
        printable(&file.ignored_keys.join(", "))
    );
}

/// `text` with its control characters made visible: a file must not be able
/// to hide part of itself from the user reviewing it.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            c if c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => {
                '\u{fffd}'
            }
            c => c,
        })
        .collect()
}

/// When claw opens in a terminal: asks about each project config file that is
/// being ignored, once per content. Returns whether one was trusted, so its
/// settings have to be read again. Like `claw trust`, nothing the model runs
/// can answer it.
pub(crate) fn ask_about_untrusted_files() -> Result<bool, Box<dyn std::error::Error>> {
    let loader = ConfigLoader::default_for(env::current_dir()?);
    let mut trusted = false;
    for file in loader.untrusted_files() {
        if file.ignored {
            continue;
        }
        println!("This project has settings of its own that claw is not using yet:\n");
        show_untrusted_file(&file);
        let options = [
            (
                "Keep ignoring them".to_string(),
                Some("do not ask again unless the file changes".to_string()),
            ),
            (
                "Use them".to_string(),
                Some(
                    "only if you know who wrote this: hooks, MCP servers and permissions in it apply on this machine"
                        .to_string(),
                ),
            ),
        ];
        match ask::pick("Use this project's settings?", &options, 0, false)? {
            ask::Pick::Index(1) => {
                loader.trust(&file)?;
                trusted = true;
            }
            ask::Pick::Index(_) => loader.keep_ignoring(&file)?,
            // Not now: asks again next time.
            _ => {}
        }
    }
    Ok(trusted)
}

pub(crate) fn run_init(output_format: CliOutputFormat) -> Result<(), Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let report = initialize_repo(&cwd)?;
    report.trust_created_config();
    let message = report.render();
    match output_format {
        CliOutputFormat::Text => println!("{message}"),
        CliOutputFormat::Json => println!(
            "{}",
            serde_json::to_string_pretty(&init_json_value(&report, &message))?
        ),
    }
    Ok(())
}

/// #142: emit first-class structured fields alongside the legacy `message`
/// string so claws can detect per-artifact state without substring matching.
pub(crate) fn init_json_value(
    report: &crate::init::InitReport,
    message: &str,
) -> serde_json::Value {
    use crate::init::InitStatus;
    // Derive top-level status: "ok" when all artifacts succeeded (created or
    // skipped = idempotent); no failure path exists today so always "ok".
    let status = "ok";
    // #783/#436: already_initialized lets orchestrators detect the idempotent
    // case without checking every status bucket; deferred session storage does
    // not make the workspace uninitialized because it is created on first save.
    let already_initialized = report.artifacts_with_status(InitStatus::Created).is_empty()
        && report.artifacts_with_status(InitStatus::Updated).is_empty()
        && report.artifacts_with_status(InitStatus::Partial).is_empty();
    let hint = if already_initialized {
        "Workspace already initialised. Run `claw doctor` to verify health, or edit CLAUDE.md to customise guidance."
    } else {
        "Review and tailor CLAUDE.md to your project, then run `claw doctor` to verify the workspace."
    };
    json!({
        "kind": "init",
        "action": "init",
        "status": status,
        "already_initialized": already_initialized,
        "project_path": report.project_root.display().to_string(),
        "created": report.artifacts_with_status(InitStatus::Created),
        "updated": report.artifacts_with_status(InitStatus::Updated),
        "skipped": report.artifacts_with_status(InitStatus::Skipped),
        "partial": report.artifacts_with_status(InitStatus::Partial),
        "deferred": report.artifacts_with_status(InitStatus::Deferred),
        "artifacts": report.artifact_json_entries(),
        "hint": hint,
        "next_step": crate::init::InitReport::NEXT_STEP,
        "message": message,
    })
}

pub(crate) fn normalize_permission_mode(mode: &str) -> Option<&'static str> {
    match mode.trim() {
        "default" | "plan" | "read-only" => Some("read-only"),
        "acceptEdits" | "auto" | "workspace-write" => Some("workspace-write"),
        "dontAsk" | "bypass" | "bypassPermissions" | "dangerFullAccess" | "danger-full-access" => {
            Some("danger-full-access")
        }
        _ => None,
    }
}

pub(crate) fn render_diff_report() -> Result<String, Box<dyn std::error::Error>> {
    render_diff_report_for(&env::current_dir()?)
}

pub(crate) fn render_diff_report_for(cwd: &Path) -> Result<String, Box<dyn std::error::Error>> {
    // Verify we are inside a git repository before calling `git diff`.
    // Running `git diff --cached` outside a git tree produces a misleading
    // "unknown option `cached`" error because git falls back to --no-index mode.
    let in_git_repo = std::process::Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(cwd)
        .output()
        .is_ok_and(|o| o.status.success());
    if !in_git_repo {
        return Ok(format!(
            "Diff\n  Result           no git repository\n  Detail           {} is not inside a git project",
            cwd.display()
        ));
    }
    let staged = run_git_diff_command_in(cwd, &["diff", "--cached"])?;
    let unstaged = run_git_diff_command_in(cwd, &["diff"])?;
    if staged.trim().is_empty() && unstaged.trim().is_empty() {
        return Ok(
            "Diff\n  Result           clean working tree\n  Detail           no current changes"
                .to_string(),
        );
    }

    let mut sections = Vec::new();
    if !staged.trim().is_empty() {
        sections.push(format!("Staged changes:\n{}", staged.trim_end()));
    }
    if !unstaged.trim().is_empty() {
        sections.push(format!("Unstaged changes:\n{}", unstaged.trim_end()));
    }

    Ok(format!("Diff\n\n{}", sections.join("\n\n")))
}

pub(crate) fn render_diff_json_for(
    cwd: &Path,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let in_git_repo = std::process::Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(cwd)
        .output()
        .is_ok_and(|o| o.status.success());
    if !in_git_repo {
        // #801: add error_kind, hint, message fields for envelope parity with other error paths
        return Ok(serde_json::json!({
            "kind": "diff",
            "action": "diff",
            "status": "error",
            "error_kind": "no_git_repo",
            "result": "no_git_repo",
            "message": format!("{} is not inside a git project", cwd.display()),
            "hint": "Run `git init` to create a repository, or change to a directory that is inside a git project.",
            "working_directory": cwd.display().to_string(),
            "detail": format!("{} is not inside a git project", cwd.display()),
        }));
    }
    let staged = run_git_diff_command_in(cwd, &["diff", "--cached"])?;
    let unstaged = run_git_diff_command_in(cwd, &["diff"])?;
    // #733: add changed_file_count so callers don't have to count diff hunks
    let staged_files =
        run_git_diff_command_in(cwd, &["diff", "--cached", "--name-only"]).unwrap_or_default();
    let unstaged_files = run_git_diff_command_in(cwd, &["diff", "--name-only"]).unwrap_or_default();
    let mut changed: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for line in staged_files.lines().chain(unstaged_files.lines()) {
        let t = line.trim();
        if !t.is_empty() {
            changed.insert(t);
        }
    }
    let changed_file_count = changed.len();
    Ok(serde_json::json!({
        "kind": "diff",
        "action": "diff",
        "status": "ok",
        "working_directory": cwd.display().to_string(),
        "result": if staged.trim().is_empty() && unstaged.trim().is_empty() { "clean" } else { "changes" },
        "changed_file_count": changed_file_count,
        "staged": staged.trim(),
        "unstaged": unstaged.trim(),
    }))
}

/// `/diff --stat` (lines added and removed per file) or `/diff --name-only`:
/// staged and unstaged changes against `HEAD` together, plus untracked
/// files, short enough to triage a large change before reading it.
pub(crate) fn render_diff_summary_for(
    cwd: &Path,
    mode: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let in_git_repo = std::process::Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(cwd)
        .output()
        .is_ok_and(|o| o.status.success());
    if !in_git_repo {
        return Ok(format!(
            "Diff\n  Result           no git repository\n  Detail           {} is not inside a git project",
            cwd.display()
        ));
    }
    let has_head = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .current_dir(cwd)
        .output()
        .is_ok_and(|o| o.status.success());
    // Before the first commit only the index has anything to compare.
    let base: &[&str] = if has_head { &["HEAD"] } else { &["--cached"] };
    let flag = if mode == "stat" {
        "--stat"
    } else {
        "--name-only"
    };
    let mut args = vec!["diff", "--no-color", flag];
    args.extend_from_slice(base);
    let tracked = run_git_diff_command_in(cwd, &args)?;
    let untracked = run_git_diff_command_in(cwd, &["ls-files", "--others", "--exclude-standard"])?;
    if tracked.trim().is_empty() && untracked.trim().is_empty() {
        return Ok(
            "Diff\n  Result           clean working tree\n  Detail           no current changes"
                .to_string(),
        );
    }
    let mut sections = Vec::new();
    if !tracked.trim().is_empty() {
        sections.push(format!("Changed files:\n{}", tracked.trim_end()));
    }
    if !untracked.trim().is_empty() {
        sections.push(format!("Untracked files:\n{}", untracked.trim_end()));
    }
    Ok(format!("Diff\n\n{}", sections.join("\n\n")))
}

pub(crate) fn run_git_diff_command_in(
    cwd: &Path,
    args: &[&str],
) -> Result<String, Box<dyn std::error::Error>> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git {} failed: {stderr}", args.join(" ")).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

pub(crate) fn render_teleport_report(target: &str) -> Result<String, Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;

    let file_list = Command::new("rg")
        .args(["--files"])
        .current_dir(&cwd)
        .output()?;
    let file_matches = if file_list.status.success() {
        String::from_utf8(file_list.stdout)?
            .lines()
            .filter(|line| line.contains(target))
            .take(10)
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    let content_output = Command::new("rg")
        .args(["-n", "-S", "--color", "never", target, "."])
        .current_dir(&cwd)
        .output()?;

    let mut lines = vec![
        "Teleport".to_string(),
        format!("  Target           {target}"),
        "  Action           search workspace files and content for the target".to_string(),
    ];
    if !file_matches.is_empty() {
        lines.push(String::new());
        lines.push("File matches".to_string());
        lines.extend(file_matches.into_iter().map(|path| format!("  {path}")));
    }

    if content_output.status.success() {
        let matches = String::from_utf8(content_output.stdout)?;
        if !matches.trim().is_empty() {
            lines.push(String::new());
            lines.push("Content matches".to_string());
            lines.push(truncate_for_prompt(&matches, 4_000));
        }
    }

    if lines.len() == 1 {
        lines.push("  Result           no matches found".to_string());
    }

    Ok(lines.join("\n"))
}

pub(crate) fn render_last_tool_debug_report(
    session: &Session,
) -> Result<String, Box<dyn std::error::Error>> {
    let last_tool_use = session
        .messages
        .iter()
        .rev()
        .find_map(|message| {
            message.blocks.iter().rev().find_map(|block| match block {
                ContentBlock::ToolUse { id, name, input } => {
                    Some((id.clone(), name.clone(), input.clone()))
                }
                _ => None,
            })
        })
        .ok_or_else(|| "no prior tool call found in session".to_string())?;

    let tool_result = session.messages.iter().rev().find_map(|message| {
        message.blocks.iter().rev().find_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                tool_name,
                output,
                is_error,
            } if tool_use_id == &last_tool_use.0 => {
                Some((tool_name.clone(), output.clone(), *is_error))
            }
            _ => None,
        })
    });

    let mut lines = vec![
        "Debug tool call".to_string(),
        "  Action           inspect the last recorded tool call and its result".to_string(),
        format!("  Tool id          {}", last_tool_use.0),
        format!("  Tool name        {}", last_tool_use.1),
        "  Input".to_string(),
        indent_block(&last_tool_use.2, 4),
    ];

    match tool_result {
        Some((tool_name, output, is_error)) => {
            lines.push("  Result".to_string());
            lines.push(format!("    name           {tool_name}"));
            lines.push(format!(
                "    status         {}",
                if is_error { "error" } else { "ok" }
            ));
            lines.push(indent_block(&output, 4));
        }
        None => lines.push("  Result           missing tool result".to_string()),
    }

    Ok(lines.join("\n"))
}

pub(crate) fn indent_block(value: &str, spaces: usize) -> String {
    let indent = " ".repeat(spaces);
    value
        .lines()
        .map(|line| format!("{indent}{line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn validate_no_args(
    command_name: &str,
    args: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(args) = args.map(str::trim).filter(|value| !value.is_empty()) {
        return Err(format!(
            "{command_name} does not accept arguments. Received: {args}\nUsage: {command_name}"
        )
        .into());
    }
    Ok(())
}

pub(crate) fn format_bughunter_report(scope: Option<&str>) -> String {
    format!(
        "Bughunter
  Scope            {}
  Action           inspect the selected code for likely bugs and correctness issues
  Output           findings should include file paths, severity, and suggested fixes",
        scope.unwrap_or("the current repository")
    )
}

/// The planning turn `/ultraplan` runs.
pub(crate) fn ultraplan_prompt(task: &str) -> String {
    let slug: String = task
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join("-");
    format!(
        "Plan this task in depth before any code is written: {task}\n\n\
         Do not modify source files in this turn; only read, research and write the plan file.\n\
         1. Restate the goal and its constraints in a few lines.\n\
         2. Explore in parallel: start 2-4 sub-agents with the Agent tool (run_in_background: true), each on one area the task touches (the code paths involved, their tests, related configuration and docs, prior art in the repository). Ask each for file paths, how the code works today, and risks.\n\
         3. When they report, check the key claims yourself and resolve contradictions.\n\
         4. Write the plan to .claw/plans/{slug}.md: goal; approach (and the alternatives rejected, with why); numbered, independently verifiable steps naming the files each touches; risks and how each is mitigated; how to verify (commands and expected results); rollback.\n\
         5. Reply with a short summary of the plan and its path, and ask whether to carry it out."
    )
}

pub(crate) fn format_ultraplan_report(task: Option<&str>) -> String {
    format!(
        "Ultraplan
  Task             {}
  Action           break work into a multi-step execution plan
  Output           plan should cover goals, risks, sequencing, verification, and rollback",
        task.unwrap_or("the current repo work")
    )
}

pub(crate) fn format_pr_report(branch: &str, context: Option<&str>) -> String {
    format!(
        "PR
  Branch           {branch}
  Context          {}
  Action           draft or create a pull request for the current branch
  Output           title and markdown body suitable for GitHub",
        context.unwrap_or("none")
    )
}

pub(crate) fn format_issue_report(context: Option<&str>) -> String {
    format!(
        "Issue
  Context          {}
  Action           draft or create a GitHub issue from the current context
  Output           title and markdown body suitable for GitHub",
        context.unwrap_or("none")
    )
}

pub(crate) fn git_output(args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let output = Command::new("git")
        .args(args)
        .current_dir(env::current_dir()?)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git {} failed: {stderr}", args.join(" ")).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

pub(crate) fn git_status_ok(args: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new("git")
        .args(args)
        .current_dir(env::current_dir()?)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git {} failed: {stderr}", args.join(" ")).into());
    }
    Ok(())
}

pub(crate) fn command_exists(name: &str) -> bool {
    Command::new("which")
        .arg(name)
        .output()
        .is_ok_and(|output| output.status.success())
}

pub(crate) fn write_temp_text_file(
    filename: &str,
    contents: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let path = env::temp_dir().join(filename);
    fs::write(&path, contents)?;
    Ok(path)
}

pub(crate) const DEFAULT_HISTORY_LIMIT: usize = 20;

pub(crate) fn parse_history_count(raw: Option<&str>) -> Result<usize, String> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_HISTORY_LIMIT);
    };
    // #776: use \n-delimited format so split_error_hint extracts hint into JSON envelopes
    let parsed: usize = raw
        .parse()
        .map_err(|_| format!("invalid_history_count: '{raw}' is not a positive integer.\nUsage: /history [count] (default: {DEFAULT_HISTORY_LIMIT})"))?;
    if parsed == 0 {
        return Err(format!("invalid_history_count: count must be greater than 0.\nUsage: /history [count] (default: {DEFAULT_HISTORY_LIMIT})"));
    }
    Ok(parsed)
}

pub(crate) fn format_history_timestamp(timestamp_ms: u64) -> String {
    let secs = timestamp_ms / 1_000;
    let subsec_ms = timestamp_ms % 1_000;
    let days_since_epoch = secs / 86_400;
    let seconds_of_day = secs % 86_400;
    let hours = seconds_of_day / 3_600;
    let minutes = (seconds_of_day % 3_600) / 60;
    let seconds = seconds_of_day % 60;

    let (year, month, day) = civil_from_days(i64::try_from(days_since_epoch).unwrap_or(0));
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{subsec_ms:03}Z")
}

// Computes civil (Gregorian) year/month/day from days since the Unix epoch
// (1970-01-01) using Howard Hinnant's `civil_from_days` algorithm.
#[allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation
)]
pub(crate) fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 {
        z / 146_097
    } else {
        (z - 146_096) / 146_097
    };
    let doe = (z - era * 146_097) as u64; // [0, 146_096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = y + i64::from(m <= 2);
    (y as i32, m as u32, d as u32)
}

pub(crate) fn render_prompt_history_report(entries: &[PromptHistoryEntry], limit: usize) -> String {
    if entries.is_empty() {
        return "Prompt history\n  Result           no prompts recorded yet".to_string();
    }

    let total = entries.len();
    let start = total.saturating_sub(limit);
    let shown = &entries[start..];
    let mut lines = vec![
        "Prompt history".to_string(),
        format!("  Total            {total}"),
        format!("  Showing          {} most recent", shown.len()),
        "  Reverse search   Ctrl-R in the REPL".to_string(),
        String::new(),
    ];
    for (offset, entry) in shown.iter().enumerate() {
        let absolute_index = start + offset + 1;
        let timestamp = format_history_timestamp(entry.timestamp_ms);
        let first_line = entry.text.lines().next().unwrap_or("").trim();
        let display = if first_line.chars().count() > 80 {
            let truncated: String = first_line.chars().take(77).collect();
            format!("{truncated}...")
        } else {
            first_line.to_string()
        };
        lines.push(format!("  {absolute_index:>3}. [{timestamp}] {display}"));
    }
    lines.join("\n")
}

pub(crate) fn collect_session_prompt_history(session: &Session) -> Vec<PromptHistoryEntry> {
    if !session.prompt_history.is_empty() {
        return session
            .prompt_history
            .iter()
            .map(|entry| PromptHistoryEntry {
                timestamp_ms: entry.timestamp_ms,
                text: entry.text.clone(),
            })
            .collect();
    }
    let timestamp_ms = session.updated_at_ms;
    session
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .filter_map(|message| {
            message.blocks.iter().find_map(|block| match block {
                ContentBlock::Text { text } => Some(PromptHistoryEntry {
                    timestamp_ms,
                    text: text.clone(),
                }),
                _ => None,
            })
        })
        .collect()
}

pub(crate) fn recent_user_context(session: &Session, limit: usize) -> String {
    let requests = session
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .filter_map(|message| {
            message.blocks.iter().find_map(|block| match block {
                ContentBlock::Text { text } => Some(text.trim().to_string()),
                _ => None,
            })
        })
        .rev()
        .take(limit)
        .collect::<Vec<_>>();

    if requests.is_empty() {
        "<no prior user messages>".to_string()
    } else {
        requests
            .into_iter()
            .rev()
            .enumerate()
            .map(|(index, text)| format!("{}. {}", index + 1, text))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub(crate) fn truncate_for_prompt(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        value.trim().to_string()
    } else {
        let truncated = value.chars().take(limit).collect::<String>();
        format!("{}\n…[truncated]", truncated.trim_end())
    }
}

pub(crate) fn sanitize_generated_message(value: &str) -> String {
    value.trim().trim_matches('`').trim().replace("\r\n", "\n")
}

pub(crate) fn parse_titled_body(value: &str) -> Option<(String, String)> {
    let normalized = sanitize_generated_message(value);
    let title = normalized
        .lines()
        .find_map(|line| line.strip_prefix("TITLE:").map(str::trim))?;
    let body_start = normalized.find("BODY:")?;
    let body = normalized[body_start + "BODY:".len()..].trim();
    Some((title.to_string(), body.to_string()))
}

pub(crate) fn render_version_report() -> String {
    let git_sha = GIT_SHA_SHORT.or(GIT_SHA).unwrap_or("unknown");
    let target = BUILD_TARGET.unwrap_or("unknown");
    let branch = GIT_BRANCH.unwrap_or("unknown");
    let dirty = GIT_DIRTY.unwrap_or("unknown");
    format!(
        "Claw Code\n  Version          {VERSION}\n  Git SHA          {git_sha}\n  Branch           {branch}\n  Dirty            {dirty}\n  Target           {target}\n  Build date       {DEFAULT_DATE}"
    )
}
