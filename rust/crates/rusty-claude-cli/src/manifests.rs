//! dump-manifests, the bootstrap plan, the system prompt and version output.

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn resume_command_can_absorb_token(current_command: &str, token: &str) -> bool {
    matches!(
        SlashCommand::parse(current_command),
        Ok(Some(SlashCommand::Export { path: None }))
    ) && !looks_like_slash_command_token(token)
}

pub(crate) fn looks_like_slash_command_token(token: &str) -> bool {
    let trimmed = token.trim_start();
    let Some(name) = trimmed.strip_prefix('/').and_then(|value| {
        value
            .split_whitespace()
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }) else {
        return false;
    };

    slash_command_specs()
        .iter()
        .any(|spec| spec.name == name || spec.aliases.contains(&name))
}

pub(crate) fn dump_manifests(
    manifests_dir: Option<&Path>,
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let workspace_dir = env::current_dir()?;
    dump_manifests_at_path(&workspace_dir, manifests_dir, output_format)
}

pub(crate) const DUMP_MANIFESTS_USAGE_HINT: &str =
    "Usage: claw dump-manifests [--manifests-dir <path>] [--output-format json]";

// Internal function for testing that accepts a workspace directory path.
pub(crate) fn dump_manifests_at_path(
    workspace_dir: &std::path::Path,
    manifests_dir: Option<&Path>,
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let discovery_root = manifests_dir.unwrap_or(workspace_dir);
    let resolved_root = discovery_root
        .canonicalize()
        .unwrap_or_else(|_| discovery_root.to_path_buf());

    if !resolved_root.exists() {
        return Err(format!(
            "missing_manifests: manifest discovery directory does not exist.\n  looked in: {}\n  {DUMP_MANIFESTS_USAGE_HINT}",
            resolved_root.display(),
        )
        .into());
    }
    if !resolved_root.is_dir() {
        return Err(format!(
            "missing_manifests: manifest discovery path is not a directory.\n  looked in: {}\n  {DUMP_MANIFESTS_USAGE_HINT}",
            resolved_root.display(),
        )
        .into());
    }

    let manifest = build_rust_resolver_manifest(&resolved_root)?;
    match output_format {
        CliOutputFormat::Text => {
            println!("Manifest Dump");
            println!("  Source           rust-resolver");
            println!("  Workspace        {}", resolved_root.display());
            println!("  Commands         {}", manifest["commands"]);
            println!("  Tools            {}", manifest["tools"]);
            println!("  Agents           {}", manifest["agents"]);
            println!("  Skills           {}", manifest["skills"]);
            println!("  Bootstrap phases {}", manifest["bootstrap_phases"]);
        }
        CliOutputFormat::Json => println!("{}", serde_json::to_string_pretty(&manifest)?),
    }
    Ok(())
}

pub(crate) fn build_rust_resolver_manifest(
    workspace_dir: &Path,
) -> Result<Value, Box<dyn std::error::Error>> {
    let command_entries = slash_command_specs()
        .iter()
        .map(|spec| {
            json!({
                "name": spec.name,
                "aliases": spec.aliases,
                "summary": spec.summary,
                "argument_hint": spec.argument_hint,
                "resume_supported": spec.resume_supported,
                "implemented": !STUB_COMMANDS.contains(&spec.name),
            })
        })
        .collect::<Vec<_>>();

    let tool_entries = mvp_tool_specs()
        .into_iter()
        .map(|spec| {
            json!({
                "name": spec.name,
                "description": spec.description,
                "required_permission": spec.required_permission.as_str(),
                "input_schema": spec.input_schema,
            })
        })
        .collect::<Vec<_>>();

    let agent_report = handle_agents_slash_command_json(None, workspace_dir)?;
    let skill_report = handle_skills_slash_command_json(None, workspace_dir)?;
    let agents = agent_report
        .get("agents")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let skills = skill_report
        .get("skills")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let bootstrap = runtime::BootstrapPlan::claude_code_default()
        .phases()
        .iter()
        .map(|phase| format!("{phase:?}"))
        .collect::<Vec<_>>();

    Ok(json!({
        "kind": "dump-manifests",
        "action": "dump",
        "status": "ok",
        "source": "rust-resolver",
        "workspace": workspace_dir.display().to_string(),
        "commands": command_entries.len(),
        "tools": tool_entries.len(),
        "agents": agents.len(),
        "skills": skills.len(),
        "bootstrap_phases": bootstrap.len(),
        "command_manifests": command_entries,
        "tool_manifests": tool_entries,
        "agent_manifests": agents,
        "skill_manifests": skills,
        "bootstrap_manifest": bootstrap,
    }))
}

pub(crate) fn print_bootstrap_plan(
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let phases = runtime::BootstrapPlan::claude_code_default();
    match output_format {
        CliOutputFormat::Text => {
            for phase in phases.phases() {
                println!("- {phase:?}");
            }
        }
        CliOutputFormat::Json => {
            // #412: emit structured phase objects with label and description
            let phase_objects: Vec<serde_json::Value> = phases
                .phases()
                .iter()
                .enumerate()
                .map(|(i, phase)| {
                    let (label, description) = bootstrap_phase_metadata(phase);
                    json!({
                        "id": format!("{phase:?}"),
                        "label": label,
                        "description": description,
                        "order": i,
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "kind": "bootstrap-plan",
                    "action": "show",
                    "status": "ok",
                    "total_phases": phases.phases().len(),
                    "phases": phase_objects,
                }))?
            );
        }
    }
    Ok(())
}

pub(crate) fn bootstrap_phase_metadata(
    phase: &runtime::BootstrapPhase,
) -> (&'static str, &'static str) {
    use runtime::BootstrapPhase::*;
    match phase {
        CliEntry => (
            "CLI Entry",
            "Command-line argument parsing and global flag resolution",
        ),
        FastPathVersion => (
            "Fast-Path Version",
            "Short-circuit version/help requests before full startup",
        ),
        StartupProfiler => (
            "Startup Profiler",
            "Instrument startup timing for diagnostics",
        ),
        SystemPromptFastPath => (
            "System Prompt Fast-Path",
            "Serve system-prompt requests without provider init",
        ),
        ChromeMcpFastPath => (
            "Chrome MCP Fast-Path",
            "Serve Chrome MCP requests without full runtime",
        ),
        DaemonWorkerFastPath => (
            "Daemon Worker Fast-Path",
            "Handle daemon worker requests without full init",
        ),
        BridgeFastPath => (
            "Bridge Fast-Path",
            "Bridge/sibling process communication without full init",
        ),
        DaemonFastPath => (
            "Daemon Fast-Path",
            "Daemon lifecycle management without full runtime",
        ),
        BackgroundSessionFastPath => (
            "Background Session Fast-Path",
            "Resume/list background sessions without full init",
        ),
        TemplateFastPath => (
            "Template Fast-Path",
            "Template rendering without full runtime",
        ),
        EnvironmentRunnerFastPath => (
            "Environment Runner Fast-Path",
            "Environment/runner dispatch without full init",
        ),
        MainRuntime => (
            "Main Runtime",
            "Full interactive REPL or one-shot prompt execution",
        ),
    }
}

pub(crate) fn print_system_prompt(
    cwd: PathBuf,
    date: String,
    model: &str,
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let (sections, project_context) = load_system_prompt_with_context(
        cwd,
        date,
        env::consts::OS,
        "unknown",
        model_family_identity_for(model),
    )?;
    let (project_root, _) =
        parse_git_status_metadata_for(&project_context.cwd, project_context.git_status.as_deref());
    let memory_files = memory_file_summaries_for(
        &project_context.cwd,
        project_root.as_deref(),
        &project_context.instruction_files,
    );
    let message = sections.join(
        "

",
    );
    // #418: filter out the internal boundary sentinel from the sections array
    // and expose the boundary index as a structured field.
    let filtered_sections: Vec<&str> = sections
        .iter()
        .filter(|s| !s.contains("__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__"))
        .map(|s| s.as_str())
        .collect();
    let boundary_index = sections
        .iter()
        .position(|s| s.contains("__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__"));
    match output_format {
        CliOutputFormat::Text => println!("{message}"),
        CliOutputFormat::Json => println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "kind": "system-prompt",
                "action": "show",
                "status": "ok",
                "message": message,
                "sections": filtered_sections,
                "boundary_index": boundary_index,
                "memory_file_count": memory_files.len(),
                "memory_files": memory_files_json(&memory_files),
            }))?
        ),
    }
    Ok(())
}

pub(crate) fn print_version(
    output_format: CliOutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    match output_format {
        CliOutputFormat::Text => println!("{}", render_version_report()),
        CliOutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&version_json_value())?);
        }
    }
    Ok(())
}

pub(crate) fn version_json_value() -> serde_json::Value {
    let cwd = env::current_dir().ok();
    let binary_provenance = binary_provenance_for(cwd.as_deref());
    json!({
        "kind": "version",
        "action": "show",
        "status": "ok",
        "human_readable": render_version_report(),
        "version": VERSION,
        "git_sha": binary_provenance.git_sha,
        "git_sha_short": binary_provenance.git_sha_short,
        "is_dirty": binary_provenance.is_dirty,
        "branch": binary_provenance.branch,
        "commit_date": binary_provenance.commit_date,
        "commit_timestamp": binary_provenance.commit_timestamp,
        "rustc_version": binary_provenance.rustc_version,
        "target": binary_provenance.target,
        "build_date": binary_provenance.build_date,
        "executable_path": binary_provenance.executable_path,
        "binary_provenance": binary_provenance.json_value(),
    })
}
