//! What status and doctor read from the workspace

#[allow(clippy::wildcard_imports)]
use super::*;

#[derive(Debug, Clone)]
pub(crate) struct ResumeCommandOutcome {
    pub(crate) session: Session,
    pub(crate) message: Option<String>,
    pub(crate) json: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MemoryFileSummary {
    pub(crate) path: String,
    pub(crate) source: String,
    pub(crate) chars: usize,
    pub(crate) origin: String,
    pub(crate) scope_path: String,
    pub(crate) outside_project: bool,
    pub(crate) contributes: bool,
}

impl MemoryFileSummary {
    pub(crate) fn json_value(&self) -> serde_json::Value {
        json!({
            "path": self.path,
            "source": self.source,
            "chars": self.chars,
            "origin": self.origin,
            "scope_path": self.scope_path,
            "outside_project": self.outside_project,
            "contributes": self.contributes,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct McpValidationSummary {
    pub(crate) total_configured: usize,
    pub(crate) valid_count: usize,
    pub(crate) invalid_servers: Vec<McpInvalidServerConfig>,
}

impl McpValidationSummary {
    pub(crate) fn from_collection(collection: &McpConfigCollection) -> Self {
        Self {
            total_configured: collection.total_configured(),
            valid_count: collection.valid_count(),
            invalid_servers: collection.invalid_servers().to_vec(),
        }
    }

    pub(crate) fn invalid_count(&self) -> usize {
        self.invalid_servers.len()
    }

    pub(crate) fn has_invalid_servers(&self) -> bool {
        !self.invalid_servers.is_empty()
    }

    pub(crate) fn json_value(&self) -> serde_json::Value {
        json!({
            "total_configured": self.total_configured,
            "valid_count": self.valid_count,
            "invalid_count": self.invalid_count(),
            "invalid_servers": invalid_mcp_servers_json(&self.invalid_servers),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HookValidationSummary {
    pub(crate) valid_count: usize,
    pub(crate) invalid_hooks: Vec<RuntimeInvalidHookConfig>,
}

impl HookValidationSummary {
    pub(crate) fn from_config(config: &runtime::RuntimeConfig) -> Self {
        let hooks = config.hooks();
        Self {
            valid_count: hooks.pre_tool_use_entries().len()
                + hooks.post_tool_use_entries().len()
                + hooks.post_tool_use_failure_entries().len(),
            invalid_hooks: hooks.invalid_hooks().to_vec(),
        }
    }

    pub(crate) fn invalid_count(&self) -> usize {
        self.invalid_hooks.len()
    }

    pub(crate) fn has_invalid_hooks(&self) -> bool {
        !self.invalid_hooks.is_empty()
    }

    pub(crate) fn json_value(&self) -> serde_json::Value {
        json!({
            "valid_count": self.valid_count,
            "invalid_count": self.invalid_count(),
            "invalid_hooks": invalid_hooks_json(&self.invalid_hooks),
        })
    }
}

pub(crate) fn invalid_hooks_json(
    invalid_hooks: &[RuntimeInvalidHookConfig],
) -> Vec<serde_json::Value> {
    invalid_hooks
        .iter()
        .map(|hook| {
            json!({
                "event": &hook.event,
                "index": hook.index,
                "hook_index": hook.hook_index,
                "kind": &hook.kind,
                "error_field": &hook.error_field,
                "reason": &hook.reason,
                "valid": false,
            })
        })
        .collect()
}

pub(crate) fn invalid_mcp_servers_json(
    invalid_servers: &[McpInvalidServerConfig],
) -> Vec<serde_json::Value> {
    invalid_servers
        .iter()
        .map(|server| {
            json!({
                "name": &server.name,
                "scope": config_source_json_value(server.scope),
                "path": server.path.display().to_string(),
                "error_field": &server.error_field,
                "reason": &server.reason,
                "valid": false,
            })
        })
        .collect()
}

pub(crate) fn config_source_json_value(source: ConfigSource) -> serde_json::Value {
    let id = match source {
        ConfigSource::User => "user",
        ConfigSource::Project => "project",
        ConfigSource::Local => "local",
    };
    json!({"id": id, "label": id})
}

pub(crate) fn memory_file_summaries_for(
    cwd: &Path,
    project_root: Option<&Path>,
    files: &[ContextFile],
) -> Vec<MemoryFileSummary> {
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let project_root =
        project_root.map(|path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    files
        .iter()
        .map(|file| {
            let path = file
                .path
                .canonicalize()
                .unwrap_or_else(|_| file.path.clone());
            let scope_path = memory_scope_path(&path);
            let origin = memory_origin(&cwd, project_root.as_deref(), &scope_path);
            let outside_project = project_root
                .as_ref()
                .is_some_and(|root| !path.starts_with(root));
            MemoryFileSummary {
                path: file.path.display().to_string(),
                source: file.source().to_string(),
                origin: origin.to_string(),
                scope_path: scope_path.display().to_string(),
                chars: file.char_count(),
                outside_project,
                contributes: true,
            }
        })
        .collect()
}

pub(crate) fn memory_scope_path(path: &Path) -> PathBuf {
    let Some(parent) = path.parent() else {
        return PathBuf::from(".");
    };
    let parent_name = parent.file_name().and_then(|name| name.to_str());
    if matches!(parent_name, Some(".claw" | ".claude")) {
        return parent.parent().unwrap_or(parent).to_path_buf();
    }
    if matches!(parent_name, Some("rules" | "rules.local")) {
        if let Some(grandparent) = parent.parent() {
            if grandparent.file_name().and_then(|name| name.to_str()) == Some(".claw") {
                return grandparent.parent().unwrap_or(grandparent).to_path_buf();
            }
        }
    }
    parent.to_path_buf()
}

pub(crate) fn memory_origin(
    cwd: &Path,
    project_root: Option<&Path>,
    scope_path: &Path,
) -> &'static str {
    if scope_path == cwd {
        return "workspace";
    }
    if project_root.is_some_and(|root| !scope_path.starts_with(root)) {
        return "outside_project";
    }
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        let home = home.canonicalize().unwrap_or(home);
        if scope_path == home {
            return "home";
        }
    }
    if cwd.parent().is_some_and(|parent| parent == scope_path) {
        return "parent_dir";
    }
    if cwd.starts_with(scope_path) {
        return "ancestor";
    }
    "workspace"
}

pub(crate) fn memory_files_json(files: &[MemoryFileSummary]) -> Vec<serde_json::Value> {
    files.iter().map(MemoryFileSummary::json_value).collect()
}

pub(crate) fn unloaded_memory_candidates(
    cwd: &Path,
    project_root: Option<&Path>,
    files: &[MemoryFileSummary],
) -> Vec<String> {
    let mut loaded = files
        .iter()
        .map(|file| PathBuf::from(&file.path))
        .collect::<Vec<_>>();
    loaded.sort();

    let boundary = project_root.unwrap_or(cwd);
    let mut missing = Vec::new();
    let mut cursor = Some(cwd);
    while let Some(dir) = cursor {
        for name in ["CLAW.md", "AGENTS.md"] {
            let candidate = dir.join(name);
            if candidate.is_file() && !loaded.iter().any(|path| path == &candidate) {
                missing.push(candidate.display().to_string());
            }
        }
        if dir == boundary {
            break;
        }
        cursor = dir.parent();
    }
    missing.sort();
    missing.dedup();
    missing
}
#[derive(Debug, Clone)]
pub(crate) struct StatusContext {
    pub(crate) cwd: PathBuf,
    pub(crate) session_path: Option<PathBuf>,
    pub(crate) loaded_config_files: usize,
    pub(crate) discovered_config_files: usize,
    pub(crate) memory_file_count: usize,
    pub(crate) memory_files: Vec<MemoryFileSummary>,
    pub(crate) unloaded_memory_files: Vec<String>,
    pub(crate) project_root: Option<PathBuf>,
    pub(crate) git_branch: Option<String>,
    pub(crate) git_summary: GitWorkspaceSummary,
    pub(crate) branch_freshness: BranchFreshness,
    pub(crate) stale_base_state: BaseCommitState,
    pub(crate) session_lifecycle: SessionLifecycleSummary,
    pub(crate) boot_preflight: BootPreflightSnapshot,
    pub(crate) sandbox_status: runtime::SandboxStatus,
    pub(crate) binary_provenance: BinaryProvenance,
    /// #143: when `.claw.json` (or another loaded config file) fails to parse,
    /// we capture the parse error here and still populate every field that
    /// doesn't depend on runtime config (workspace, git, sandbox defaults,
    /// discovery counts). Top-level JSON output then reports
    /// `status: "degraded"` so claws can distinguish "status ran but config
    /// is broken" from "status ran cleanly".
    pub(crate) config_load_error: Option<String>,
    /// #143: machine-readable kind for the config load error, derived from
    /// `classify_error_kind`. Included in JSON output alongside the human
    /// readable string so downstream claws can switch on the kind token
    /// instead of regex-scraping the prose.
    pub(crate) config_load_error_kind: Option<&'static str>,
    pub(crate) mcp_validation: McpValidationSummary,

    pub(crate) hook_validation: HookValidationSummary,
    /// #468: duplicate global flag occurrences for provenance reporting
    pub(crate) duplicate_flags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BinaryProvenance {
    pub(crate) git_sha: Option<String>,
    pub(crate) git_sha_short: Option<String>,
    pub(crate) is_dirty: bool,
    pub(crate) branch: Option<String>,
    pub(crate) commit_date: String,
    pub(crate) commit_timestamp: i64,
    pub(crate) rustc_version: String,
    pub(crate) target: Option<String>,
    pub(crate) build_date: String,
    pub(crate) executable_path: Option<String>,
    pub(crate) workspace_git_sha: Option<String>,
    pub(crate) workspace_match: Option<bool>,
    pub(crate) hint: Option<String>,
}

impl BinaryProvenance {
    pub(crate) fn status(&self) -> &'static str {
        if self.git_sha.is_some() {
            "known"
        } else {
            "unknown"
        }
    }

    pub(crate) fn json_value(&self) -> serde_json::Value {
        json!({
            "status": self.status(),
            "git_sha": self.git_sha,
            "git_sha_short": self.git_sha_short,
            "is_dirty": self.is_dirty,
            "branch": self.branch,
            "commit_date": self.commit_date,
            "commit_timestamp": self.commit_timestamp,
            "rustc_version": self.rustc_version,
            "target": self.target,
            "build_date": self.build_date,
            "executable_path": self.executable_path,
            "workspace_git_sha": self.workspace_git_sha,
            "workspace_match": self.workspace_match,
            "hint": self.hint,
        })
    }
}

pub(crate) fn known_build_metadata(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    if value.is_empty() || value == "unknown" {
        None
    } else {
        Some(value.to_string())
    }
}

pub(crate) fn parse_build_bool(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_some_and(|value| value.eq_ignore_ascii_case("true") || value == "1")
}

pub(crate) fn parse_build_timestamp(value: Option<&str>) -> i64 {
    value
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(0)
}

pub(crate) fn binary_provenance_for(cwd: Option<&Path>) -> BinaryProvenance {
    let git_sha = known_build_metadata(GIT_SHA);
    let git_sha_short = known_build_metadata(GIT_SHA_SHORT).or_else(|| {
        git_sha
            .as_ref()
            .map(|sha| sha.chars().take(12).collect::<String>())
    });
    let target = known_build_metadata(BUILD_TARGET);
    let workspace_git_sha = cwd.and_then(|cwd| {
        run_git_capture_in(cwd, &["rev-parse", "HEAD"])
            .map(|sha| sha.trim().to_string())
            .filter(|sha| !sha.is_empty())
    });
    let workspace_match = git_sha
        .as_deref()
        .zip(workspace_git_sha.as_deref())
        .map(|(binary, workspace)| binary == workspace);
    let hint = if git_sha.is_none() {
        Some(
            "Build metadata did not include a git SHA; rebuild from a git checkout before filing provenance-sensitive dogfood reports."
                .to_string(),
        )
    } else if workspace_match == Some(false) {
        Some(
            "The running binary was built from a different commit than the current workspace HEAD; rebuild or switch binaries before attributing behavior to this checkout."
                .to_string(),
        )
    } else {
        None
    };
    BinaryProvenance {
        git_sha,
        git_sha_short,
        is_dirty: parse_build_bool(GIT_DIRTY),
        branch: known_build_metadata(GIT_BRANCH),
        commit_date: known_build_metadata(GIT_COMMIT_DATE).unwrap_or_else(|| "unknown".to_string()),
        commit_timestamp: parse_build_timestamp(GIT_COMMIT_TIMESTAMP),
        rustc_version: known_build_metadata(RUSTC_VERSION).unwrap_or_else(|| "unknown".to_string()),
        target,
        build_date: DEFAULT_DATE.to_string(),
        executable_path: env::current_exe()
            .ok()
            .map(|path| path.display().to_string()),
        workspace_git_sha,
        workspace_match,
        hint,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BranchFreshness {
    pub(crate) upstream: Option<String>,
    pub(crate) ahead: u32,
    pub(crate) behind: u32,
    pub(crate) fresh: Option<bool>,
}

impl BranchFreshness {
    pub(crate) fn from_git_status(status: Option<&str>) -> Self {
        let first_line = status
            .and_then(|status| status.lines().next())
            .unwrap_or_default();
        let upstream = first_line
            .split_once("...")
            .and_then(|(_, rest)| rest.split([' ', '[']).next())
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        let mut ahead = 0;
        let mut behind = 0;
        if let Some((_, bracketed)) = first_line.split_once('[') {
            let bracketed = bracketed.trim_end_matches(']');
            for part in bracketed.split(',').map(str::trim) {
                if let Some(value) = part.strip_prefix("ahead ") {
                    ahead = value.parse().unwrap_or(0);
                } else if let Some(value) = part.strip_prefix("behind ") {
                    behind = value.parse().unwrap_or(0);
                }
            }
        }
        let fresh = upstream.as_ref().map(|_| behind == 0);
        Self {
            upstream,
            ahead,
            behind,
            fresh,
        }
    }

    pub(crate) fn json_value(&self) -> serde_json::Value {
        json!({
            "upstream": self.upstream,
            // #727: has_upstream disambiguates fresh:null-because-no-upstream
            // from fresh:null-because-unavailable; automation should check
            // has_upstream before branching on fresh.
            "has_upstream": self.upstream.is_some(),
            "ahead": self.ahead,
            "behind": self.behind,
            "fresh": self.fresh,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BinaryPreflight {
    pub(crate) name: &'static str,
    pub(crate) available: bool,
}

impl BinaryPreflight {
    pub(crate) fn json_value(&self) -> serde_json::Value {
        json!({
            "name": self.name,
            "available": self.available,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ControlSocketPreflight {
    pub(crate) name: &'static str,
    pub(crate) configured: bool,
    pub(crate) exists: bool,
    pub(crate) path: Option<String>,
}

impl ControlSocketPreflight {
    pub(crate) fn json_value(&self) -> serde_json::Value {
        json!({
            "name": self.name,
            "configured": self.configured,
            "exists": self.exists,
            "path": self.path,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BootPreflightSnapshot {
    pub(crate) repo_exists: bool,
    pub(crate) worktree_exists: bool,
    pub(crate) git_dir_exists: bool,
    pub(crate) branch_freshness: BranchFreshness,
    pub(crate) trust_gate_allowed: Option<bool>,
    pub(crate) trusted_roots_count: usize,
    pub(crate) required_binaries: Vec<BinaryPreflight>,
    pub(crate) control_sockets: Vec<ControlSocketPreflight>,
    pub(crate) mcp_startup_eligible: bool,
    pub(crate) mcp_servers_configured: usize,
    pub(crate) plugin_startup_eligible: bool,
    pub(crate) plugins_configured: usize,
    pub(crate) last_failed_boot_reason: Option<String>,
}

impl BootPreflightSnapshot {
    pub(crate) fn json_value(&self) -> serde_json::Value {
        json!({
            "repo": {
                "exists": self.repo_exists,
                "worktree_exists": self.worktree_exists,
                "git_dir_exists": self.git_dir_exists,
            },
            "branch_freshness": self.branch_freshness.json_value(),
            "trust_gate": {
                "allowlisted": self.trust_gate_allowed,
                "trusted_roots_count": self.trusted_roots_count,
            },
            "required_binaries": self.required_binaries.iter().map(BinaryPreflight::json_value).collect::<Vec<_>>(),
            "control_sockets": self.control_sockets.iter().map(ControlSocketPreflight::json_value).collect::<Vec<_>>(),
            "mcp_startup": {
                "eligible": self.mcp_startup_eligible,
                "servers_configured": self.mcp_servers_configured,
            },
            "plugin_startup": {
                "eligible": self.plugin_startup_eligible,
                "plugins_configured": self.plugins_configured,
            },
            "last_failed_boot_reason": self.last_failed_boot_reason,
        })
    }

    pub(crate) fn summary(&self) -> String {
        let trust = self
            .trust_gate_allowed
            .map(|value| {
                if value {
                    "allowlisted"
                } else {
                    "not allowlisted"
                }
            })
            .unwrap_or("unknown");
        let freshness = self
            .branch_freshness
            .fresh
            .map(|fresh| if fresh { "fresh" } else { "behind" })
            .unwrap_or("no upstream");
        format!(
            "repo={} worktree={} branch={} trust={} mcp={} plugins={} last_failed={}",
            self.repo_exists,
            self.worktree_exists,
            freshness,
            trust,
            self.mcp_startup_eligible,
            self.plugin_startup_eligible,
            self.last_failed_boot_reason.as_deref().unwrap_or("none")
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StatusUsage {
    pub(crate) message_count: usize,
    pub(crate) turns: u32,
    pub(crate) latest: TokenUsage,
    pub(crate) cumulative: TokenUsage,
    pub(crate) estimated_tokens: usize,
}

#[allow(clippy::struct_field_names)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GitWorkspaceSummary {
    pub(crate) changed_files: usize,
    pub(crate) staged_files: usize,
    pub(crate) unstaged_files: usize,
    pub(crate) untracked_files: usize,
    pub(crate) conflicted_files: usize,
    /// #89: detected mid-operation git state (rebase, merge, cherry-pick, bisect)
    pub(crate) operation: GitOperation,
}

/// #89: mid-operation git states detected from branch header in `git status --short --branch`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum GitOperation {
    #[default]
    None,
    Rebase,
    Merge,
    CherryPick,
    Bisect,
}

impl GitOperation {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Rebase => "rebase-in-progress",
            Self::Merge => "merge-in-progress",
            Self::CherryPick => "cherry-pick-in-progress",
            Self::Bisect => "bisect-in-progress",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionLifecycleKind {
    RunningProcess,
    IdleShell,
    SavedOnly,
}

impl SessionLifecycleKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::RunningProcess => "running_process",
            Self::IdleShell => "idle_shell",
            Self::SavedOnly => "saved_only",
        }
    }

    pub(crate) fn human_label(self) -> &'static str {
        match self {
            Self::RunningProcess => "running process",
            Self::IdleShell => "idle shell",
            Self::SavedOnly => "saved only",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionLifecycleSummary {
    pub(crate) kind: SessionLifecycleKind,
    pub(crate) pane_id: Option<String>,
    pub(crate) pane_command: Option<String>,
    pub(crate) pane_path: Option<PathBuf>,
    pub(crate) workspace_dirty: bool,
    pub(crate) abandoned: bool,
    // #326: all panes matching this workspace, not just the first one
    pub(crate) all_panes: Vec<TmuxPaneSnapshot>,
}

impl SessionLifecycleSummary {
    pub(crate) fn signal(&self) -> String {
        let mut parts = vec![self.kind.human_label().to_string()];
        if self.workspace_dirty {
            parts.push("dirty worktree".to_string());
        }
        if self.abandoned {
            parts.push("abandoned?".to_string());
        }
        if let Some(command) = self.pane_command.as_deref() {
            parts.push(format!("cmd={command}"));
        }
        parts.join(" · ")
    }

    pub(crate) fn json_value(&self) -> serde_json::Value {
        json!({
            "kind": self.kind.as_str(),
            "pane_id": self.pane_id,
            "pane_command": self.pane_command,
            "pane_path": self.pane_path.as_ref().map(|path| path.display().to_string()),
            "workspace_dirty": self.workspace_dirty,
            "abandoned": self.abandoned,
            // #326: include all workspace panes in the JSON output
            "panes": self.all_panes.iter().map(|p| {
                json!({
                    "pane_id": p.pane_id,
                    "pane_command": p.current_command,
                    "pane_path": p.current_path.display().to_string(),
                })
            }).collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TmuxPaneSnapshot {
    pub(crate) pane_id: String,
    pub(crate) current_command: String,
    pub(crate) current_path: PathBuf,
}

impl GitWorkspaceSummary {
    pub(crate) fn is_clean(self) -> bool {
        self.changed_files == 0
    }

    pub(crate) fn headline(self) -> String {
        // #89: prefix with operation state when mid-operation
        let op_prefix = if self.operation != GitOperation::None {
            format!("{}, ", self.operation.as_str())
        } else {
            String::new()
        };
        if self.is_clean() {
            if self.operation != GitOperation::None {
                format!("{op_prefix}clean")
            } else {
                "clean".to_string()
            }
        } else {
            let mut details = Vec::new();
            if self.staged_files > 0 {
                details.push(format!("{} staged", self.staged_files));
            }
            if self.unstaged_files > 0 {
                details.push(format!("{} unstaged", self.unstaged_files));
            }
            if self.untracked_files > 0 {
                details.push(format!("{} untracked", self.untracked_files));
            }
            if self.conflicted_files > 0 {
                details.push(format!("{} conflicted", self.conflicted_files));
            }
            format!(
                "{op_prefix}dirty · {} files · {}",
                self.changed_files,
                details.join(", ")
            )
        }
    }
}

pub(crate) fn classify_session_lifecycle_for(workspace: &Path) -> SessionLifecycleSummary {
    classify_session_lifecycle_from_panes(workspace, discover_tmux_panes())
}

pub(crate) fn classify_session_lifecycle_from_panes(
    workspace: &Path,
    panes: Vec<TmuxPaneSnapshot>,
) -> SessionLifecycleSummary {
    let workspace_dirty = git_worktree_is_dirty(workspace);
    let mut idle_shell: Option<TmuxPaneSnapshot> = None;
    let mut all_workspace_panes: Vec<TmuxPaneSnapshot> = Vec::new();
    let mut running_pane: Option<TmuxPaneSnapshot> = None;
    for pane in panes {
        if !pane_path_matches_workspace(&pane.current_path, workspace) {
            continue;
        }
        all_workspace_panes.push(pane.clone());
        if is_idle_shell_command(&pane.current_command) {
            idle_shell.get_or_insert(pane);
        } else if running_pane.is_none() {
            running_pane = Some(pane);
        }
    }

    if let Some(pane) = running_pane {
        return SessionLifecycleSummary {
            kind: SessionLifecycleKind::RunningProcess,
            pane_id: Some(pane.pane_id),
            pane_command: Some(pane.current_command),
            pane_path: Some(pane.current_path),
            workspace_dirty,
            abandoned: false,
            all_panes: all_workspace_panes,
        };
    }

    if let Some(pane) = idle_shell {
        SessionLifecycleSummary {
            kind: SessionLifecycleKind::IdleShell,
            pane_id: Some(pane.pane_id),
            pane_command: Some(pane.current_command),
            pane_path: Some(pane.current_path),
            workspace_dirty,
            abandoned: workspace_dirty,
            all_panes: all_workspace_panes,
        }
    } else {
        SessionLifecycleSummary {
            kind: SessionLifecycleKind::SavedOnly,
            pane_id: None,
            pane_command: None,
            pane_path: None,
            workspace_dirty,
            abandoned: workspace_dirty,
            all_panes: all_workspace_panes,
        }
    }
}

pub(crate) fn discover_tmux_panes() -> Vec<TmuxPaneSnapshot> {
    let output = Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}\t#{pane_current_command}\t#{pane_current_path}",
        ])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_tmux_pane_snapshots(&stdout)
}

pub(crate) fn parse_tmux_pane_snapshots(output: &str) -> Vec<TmuxPaneSnapshot> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let pane_id = fields.next()?.trim();
            let current_command = fields.next()?.trim();
            let current_path = fields.next()?.trim();
            if pane_id.is_empty() || current_path.is_empty() {
                return None;
            }
            Some(TmuxPaneSnapshot {
                pane_id: pane_id.to_string(),
                current_command: current_command.to_string(),
                current_path: PathBuf::from(current_path),
            })
        })
        .collect()
}

pub(crate) fn pane_path_matches_workspace(pane_path: &Path, workspace: &Path) -> bool {
    if pane_path == workspace || pane_path.starts_with(workspace) {
        return true;
    }
    let pane_path = fs::canonicalize(pane_path).unwrap_or_else(|_| pane_path.to_path_buf());
    let workspace = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    pane_path == workspace || pane_path.starts_with(&workspace)
}

pub(crate) fn is_idle_shell_command(command: &str) -> bool {
    let command = command.rsplit('/').next().unwrap_or(command);
    matches!(
        command,
        "bash" | "zsh" | "sh" | "fish" | "nu" | "pwsh" | "powershell" | "cmd"
    )
}

pub(crate) fn git_worktree_is_dirty(workspace: &Path) -> bool {
    let output = Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["status", "--porcelain"])
        .output();
    output
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| !output.stdout.is_empty())
}
