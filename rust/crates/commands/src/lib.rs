use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use plugins::{PluginError, PluginLoadFailure, PluginManager, PluginSummary};
use runtime::{
    compact_session, CompactionConfig, ConfigLoader, ConfigSource, McpConfigCollection,
    McpInvalidServerConfig, McpOAuthConfig, McpServerConfig, RuntimeConfig, ScopedMcpServerConfig,
    Session,
};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandManifestEntry {
    pub name: String,
    pub source: CommandSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandSource {
    Builtin,
    InternalOnly,
    FeatureGated,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandRegistry {
    entries: Vec<CommandManifestEntry>,
}

impl CommandRegistry {
    #[must_use]
    pub fn new(entries: Vec<CommandManifestEntry>) -> Self {
        Self { entries }
    }

    #[must_use]
    pub fn entries(&self) -> &[CommandManifestEntry] {
        &self.entries
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub summary: &'static str,
    pub argument_hint: Option<&'static str>,
    pub resume_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillSlashDispatch {
    Local,
    Invoke(String),
}

mod specs;
#[allow(unused_imports)]
pub use specs::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Help,
    Status,
    Sandbox,
    Compact,
    Bughunter {
        scope: Option<String>,
    },
    Commit,
    Pr {
        context: Option<String>,
    },
    Issue {
        context: Option<String>,
    },
    Ultraplan {
        task: Option<String>,
    },
    Teleport {
        target: Option<String>,
    },
    Btw {
        question: Option<String>,
    },
    Fallback {
        model: Option<String>,
    },
    Recap,
    Color {
        color: Option<String>,
    },
    Advisor {
        model: Option<String>,
    },
    Fork {
        prompt: Option<String>,
    },
    /// `/bug` (`/share`) and `/feedback`: `kind` is the command's name.
    Report {
        kind: &'static str,
        text: Option<String>,
    },
    ReloadSkills,
    ReloadPlugins,
    Keybindings,
    Focus {
        mode: Option<String>,
    },
    DiffPanel {
        mode: Option<String>,
    },
    Background {
        prompt: Option<String>,
    },
    ListAgents,
    Stop {
        id: Option<String>,
    },
    SkillDoctor,
    TerminalSetup,
    Powerup,
    Goal {
        condition: Option<String>,
    },
    Loop {
        args: String,
    },
    Autocompact {
        value: Option<String>,
    },
    Cd {
        path: String,
    },
    Branch {
        name: Option<String>,
    },
    OutputStyle {
        style: Option<String>,
    },
    Tui {
        mode: Option<String>,
    },
    ScrollSpeed {
        rows: Option<String>,
    },
    /// A command that sends the model a fixed prompt (`/run`, `/verify`,
    /// `/subtask`, …); see the binary's `prompt_for_command`.
    Prompted {
        name: &'static str,
        args: Option<String>,
    },
    LocalAction {
        name: &'static str,
        args: Option<String>,
    },
    DebugToolCall,
    Model {
        model: Option<String>,
    },
    Permissions {
        mode: Option<String>,
    },
    Clear {
        confirm: bool,
    },
    Cost,
    Resume {
        session_path: Option<String>,
    },
    Config {
        section: Option<String>,
    },
    Mcp {
        action: Option<String>,
        target: Option<String>,
    },
    Memory,
    Init,
    Diff {
        /// `stat` or `name-only`; `None` for the full diff.
        mode: Option<String>,
    },
    Version,
    Export {
        path: Option<String>,
    },
    Session {
        action: Option<String>,
        target: Option<String>,
    },
    Plugins {
        action: Option<String>,
        target: Option<String>,
    },
    Agents {
        args: Option<String>,
    },
    Skills {
        args: Option<String>,
    },
    Doctor,
    Setup,
    Stats,
    Files,
    Exit,
    Summary,
    ReleaseNotes,
    SecurityReview {
        scope: Option<String>,
    },
    Undo,
    Retry,
    Paste,
    Image {
        path: Option<String>,
    },
    Plan {
        mode: Option<String>,
    },
    Review {
        scope: Option<String>,
    },
    Simplify {
        focus: Option<String>,
    },
    PrComments {
        pr: Option<String>,
    },
    Todos,
    Learn {
        args: Option<String>,
    },
    Tasks {
        args: Option<String>,
    },
    Theme {
        name: Option<String>,
    },
    Usage {
        scope: Option<String>,
    },
    Rename {
        name: Option<String>,
    },
    Copy {
        target: Option<String>,
    },
    Hooks {
        args: Option<String>,
    },
    Context {
        action: Option<String>,
    },
    Effort {
        level: Option<String>,
    },
    Rewind {
        steps: Option<String>,
    },
    AddDir {
        path: Option<String>,
    },
    History {
        count: Option<String>,
    },
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommandParseError {
    message: String,
}

impl SlashCommandParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for SlashCommandParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SlashCommandParseError {}

mod parse;
#[allow(unused_imports)]
pub use parse::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommandResult {
    pub message: String,
    pub session: Session,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginsCommandResult {
    pub message: String,
    pub reload_runtime: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DefinitionSource {
    ProjectClaw,
    ProjectCodex,
    ProjectClaude,
    UserClawConfigHome,
    UserCodexHome,
    UserClaw,
    UserCodex,
    UserClaude,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DefinitionScope {
    Project,
    UserConfigHome,
    UserHome,
}

impl DefinitionScope {
    fn label(self) -> &'static str {
        match self {
            Self::Project => "Project roots",
            Self::UserConfigHome => "User config roots",
            Self::UserHome => "User home roots",
        }
    }
}

impl DefinitionSource {
    fn report_scope(self) -> DefinitionScope {
        match self {
            Self::ProjectClaw | Self::ProjectCodex | Self::ProjectClaude => {
                DefinitionScope::Project
            }
            Self::UserClawConfigHome | Self::UserCodexHome => DefinitionScope::UserConfigHome,
            Self::UserClaw | Self::UserCodex | Self::UserClaude => DefinitionScope::UserHome,
        }
    }

    fn label(self) -> &'static str {
        self.report_scope().label()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentSummary {
    name: String,
    description: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    source: DefinitionSource,
    shadowed_by: Option<DefinitionSource>,
    // #728: on-disk path so `agents show` can surface the file path
    path: Option<PathBuf>,
}

/// An agent definition file that could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InvalidAgentConfig {
    pub(crate) path: PathBuf,
    pub(crate) reason: String,
}

/// Loaded agent definitions plus any invalid entries that were skipped.
#[derive(Debug, Clone, Default)]
pub(crate) struct AgentCollection {
    pub(crate) agents: Vec<AgentSummary>,
    pub(crate) invalid_agents: Vec<InvalidAgentConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkillSummary {
    name: String,
    description: Option<String>,
    source: DefinitionSource,
    shadowed_by: Option<DefinitionSource>,
    origin: SkillOrigin,
    // #729: on-disk path parity with AgentSummary
    path: Option<PathBuf>,
    // #445: directory name for detecting name/dir mismatch
    dir_name: Option<String>,
}

/// A skill where the frontmatter name differs from the directory name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillMetadataDrift {
    pub(crate) dir_name: String,
    pub(crate) frontmatter_name: String,
    pub(crate) path: PathBuf,
}

/// Loaded skill definitions plus any metadata drift entries.
#[derive(Debug, Clone, Default)]
pub(crate) struct SkillCollection {
    pub(crate) skills: Vec<SkillSummary>,
    pub(crate) metadata_drift: Vec<SkillMetadataDrift>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkillOrigin {
    SkillsDir,
    LegacyCommandsDir,
}

impl SkillOrigin {
    fn detail_label(self) -> Option<&'static str> {
        match self {
            Self::SkillsDir => None,
            Self::LegacyCommandsDir => Some("legacy /commands"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkillRoot {
    source: DefinitionSource,
    path: PathBuf,
    origin: SkillOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InstalledSkill {
    invocation_name: String,
    display_name: Option<String>,
    source: PathBuf,
    registry_root: PathBuf,
    installed_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UninstalledSkill {
    invocation_name: String,
    registry_root: PathBuf,
    removed_path: PathBuf,
    available_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SkillUninstallOutcome {
    Removed(UninstalledSkill),
    Missing {
        requested: String,
        registry_root: PathBuf,
        available_names: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CreatedAgent {
    name: String,
    path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SkillInstallSource {
    Directory { root: PathBuf, prompt_path: PathBuf },
    MarkdownFile { path: PathBuf },
}

mod handlers;
#[allow(unused_imports)]
pub use handlers::*;

mod mcp_plugin_reports;
#[allow(unused_imports)]
pub use mcp_plugin_reports::*;

mod discovery;
#[allow(unused_imports)]
pub use discovery::*;

mod reports;
#[allow(unused_imports)]
pub use reports::*;

#[must_use]
pub fn handle_slash_command(
    input: &str,
    session: &Session,
    compaction: CompactionConfig,
) -> Option<SlashCommandResult> {
    let command = match SlashCommand::parse(input) {
        Ok(Some(command)) => command,
        Ok(None) => return None,
        Err(error) => {
            return Some(SlashCommandResult {
                message: error.to_string(),
                session: session.clone(),
            });
        }
    };

    match command {
        SlashCommand::Compact => {
            let result = compact_session(session, compaction);
            let message = if result.removed_message_count == 0 {
                "Compaction skipped: session is below the compaction threshold.".to_string()
            } else {
                format!(
                    "Compacted {} messages into a resumable system summary.",
                    result.removed_message_count
                )
            };
            Some(SlashCommandResult {
                message,
                session: result.compacted_session,
            })
        }
        SlashCommand::Help => Some(SlashCommandResult {
            message: render_slash_command_help(),
            session: session.clone(),
        }),
        SlashCommand::Status
        | SlashCommand::Bughunter { .. }
        | SlashCommand::Commit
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
        | SlashCommand::DebugToolCall
        | SlashCommand::Sandbox
        | SlashCommand::Model { .. }
        | SlashCommand::Permissions { .. }
        | SlashCommand::Clear { .. }
        | SlashCommand::Cost
        | SlashCommand::Resume { .. }
        | SlashCommand::Config { .. }
        | SlashCommand::Mcp { .. }
        | SlashCommand::Memory
        | SlashCommand::Init
        | SlashCommand::Diff { .. }
        | SlashCommand::Version
        | SlashCommand::Export { .. }
        | SlashCommand::Session { .. }
        | SlashCommand::Plugins { .. }
        | SlashCommand::Agents { .. }
        | SlashCommand::Skills { .. }
        | SlashCommand::Doctor
        | SlashCommand::Stats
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
        | SlashCommand::Todos
        | SlashCommand::Tasks { .. }
        | SlashCommand::Learn { .. }
        | SlashCommand::Theme { .. }
        | SlashCommand::Usage { .. }
        | SlashCommand::Rename { .. }
        | SlashCommand::Copy { .. }
        | SlashCommand::Hooks { .. }
        | SlashCommand::Context { .. }
        | SlashCommand::Effort { .. }
        | SlashCommand::Rewind { .. }
        | SlashCommand::AddDir { .. }
        | SlashCommand::History { .. }
        | SlashCommand::Setup
        | SlashCommand::LocalAction { .. }
        | SlashCommand::Unknown(_) => None,
    }
}

#[cfg(test)]
mod custom_agent_tests {
    use super::{frontmatter_list, markdown_body};

    #[test]
    fn agent_files_give_their_tools_and_instructions() {
        let file = "---\nname: rust-reviewer\ndescription: Reviews Rust\ntools: Read, Grep, \"Bash\"\nmodel: sonnet\n---\n\n# Rust reviewer\nCheck ownership.\n";
        assert_eq!(
            frontmatter_list(file, "tools"),
            Some(vec![
                "Read".to_string(),
                "Grep".to_string(),
                "Bash".to_string()
            ])
        );
        assert_eq!(markdown_body(file), "# Rust reviewer\nCheck ownership.");
        let listed = "---\nname: x\ntools:\n  - Read\n  - Glob\n---\nbody";
        assert_eq!(
            frontmatter_list(listed, "tools"),
            Some(vec!["Read".to_string(), "Glob".to_string()])
        );
        assert_eq!(frontmatter_list("---\nname: x\n---\nbody", "tools"), None);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod command_action_tests {
    use super::*;
    #[test]
    fn action_commands_are_registered_and_dispatched_with_arguments() {
        for (input, expected, args) in [
            (
                "/config theme=light autoMemoryEnabled=false",
                "/config",
                "theme=light autoMemoryEnabled=false",
            ),
            ("/settings edit", "/config", "edit"),
            (
                "/permissions add deny Bash(rm *)",
                "/permissions",
                "add deny Bash(rm *)",
            ),
            (
                "/allowed-tools remove allow Bash(ls)",
                "/permissions",
                "remove allow Bash(ls)",
            ),
            ("/memory edit auto", "/memory", "edit auto"),
            ("/sandbox off", "/sandbox", "off"),
            ("/mcp disable example", "/mcp", "disable example"),
            ("/design A settings screen", "/design", "A settings screen"),
            ("/slides Quarterly review", "/slides", "Quarterly review"),
            (
                "/artifacts attach report.html",
                "/artifacts",
                "attach report.html",
            ),
            ("/vim on", "/vim", "on"),
        ] {
            let command = SlashCommand::parse(input).unwrap().unwrap();
            assert_eq!(command.slash_name(), expected);
            assert_eq!(
                command,
                SlashCommand::LocalAction {
                    name: expected,
                    args: Some(args.into())
                }
            );
            assert!(find_slash_command_spec(expected.trim_start_matches('/')).is_some());
        }
    }
    #[test]
    fn no_argument_commands_reject_unexpected_arguments() {
        for name in [
            "heapdump",
            "upgrade",
            "usage-credits",
            "privacy-settings",
            "install-github-app",
        ] {
            assert!(SlashCommand::parse(&format!("/{name}")).unwrap().is_some());
            assert!(SlashCommand::parse(&format!("/{name} unexpected")).is_err());
        }
    }
}
