#![recursion_limit = "256"]
#![allow(
    dead_code,
    unused_imports,
    unused_variables,
    clippy::doc_markdown,
    clippy::len_zero,
    clippy::manual_string_new,
    clippy::match_same_arms,
    clippy::result_large_err,
    clippy::too_many_lines,
    clippy::uninlined_format_args,
    clippy::unneeded_struct_pattern,
    clippy::unnecessary_wraps,
    clippy::unused_self
)]
mod approval;
mod ask;
mod background;
mod claude_commands;
mod cli_args;
mod command_actions;
mod cost;
mod desktop_agent;
mod diff_panel;
mod diff_view;
mod init;
mod input;
mod keybindings;
mod learning;
mod live_engine;
mod live_reports;
mod live_session;
mod live_turn;
mod menus;
mod permission_prompt;
mod provider_client;
mod provider_recovery;
mod tool_executor;

use cli_args::{parse_args, CliAction};
use permission_prompt::CliPermissionPrompter;
use provider_client::AnthropicRuntimeClient;
use tool_executor::CliToolExecutor;
mod mermaid;
mod render;
mod repl_commands;
mod setup_wizard;
mod step_stats;
mod term_image;
mod usage_graph;
mod usage_log;

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use log::debug;

use api::{
    detect_provider_kind, model_family_identity_for, resolve_startup_auth_source, AnthropicClient,
    AuthSource, ImageSource, InputContentBlock, InputMessage, MessageRequest, OutputContentBlock,
    PromptCache, ProviderClient as ApiProviderClient, ProviderKind, ToolDefinition,
    ToolResultContentBlock,
};

use commands::{
    classify_skills_slash_command, handle_agents_slash_command, handle_agents_slash_command_json,
    handle_mcp_slash_command, handle_mcp_slash_command_json, handle_plugins_slash_command,
    handle_skills_slash_command, handle_skills_slash_command_json,
    render_slash_command_help_filtered, resolve_skill_invocation, resume_supported_slash_commands,
    slash_command_specs, PluginsCommandResult, SkillSlashDispatch, SlashCommand,
};
use init::initialize_repo;
use plugins::{PluginHooks, PluginManager, PluginManagerConfig, PluginRegistry};
use render::{MarkdownStreamState, Spinner, StopThinkingOnWrite, TerminalRenderer};
use runtime::{
    check_base_commit, format_stale_base_warning, format_usd, load_oauth_credentials,
    load_system_prompt, load_system_prompt_with_context, pricing_for_model, resolve_expected_base,
    resolve_sandbox_status, ApiClient, BaseCommitState, CompactionConfig, ConfigFileReport,
    ConfigLoader, ConfigSource, ContentBlock, ContextFile, ConversationMessage,
    ConversationRuntime, McpConfigCollection, McpInvalidServerConfig, McpServer, McpServerManager,
    McpServerSpec, McpTool, MessageRole, PermissionMode, PermissionPolicy, ProjectContext,
    ResolvedPermissionMode, RuntimeInvalidHookConfig, Session, TokenUsage, ToolError, ToolExecutor,
    UsageTracker,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tools::{
    canonical_allowed_tool_name, execute_tool, mvp_tool_specs, GlobalToolRegistry,
    RuntimeToolDefinition,
};

const DEFAULT_MODEL: &str = "anthropic/claude-opus-4-7";

/// #148: Model provenance for `claw status` JSON/text output. Records where
/// the resolved model string came from so claws don't have to re-read argv
/// to audit whether their `--model` flag was honored vs falling back to env
/// or config or default.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ModelSource {
    /// Explicit `--model` / `--model=` CLI flag.
    Flag,
    /// Runtime model environment variable (when no flag was passed).
    Env,
    /// `model` key in `.claw.json` / `.claw/settings.json` (when neither
    /// flag nor env set it).
    Config,
    /// Compiled-in `DEFAULT_MODEL` fallback.
    Default,
}

impl ModelSource {
    fn as_str(&self) -> &'static str {
        match self {
            ModelSource::Flag => "flag",
            ModelSource::Env => "env",
            ModelSource::Config => "config",
            ModelSource::Default => "default",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelProvenance {
    /// Resolved model string (after alias expansion).
    resolved: String,
    /// Raw user input before alias resolution. None when source is Default.
    raw: Option<String>,
    /// Where the resolved model string originated.
    source: ModelSource,
    /// Alias-expanded target when `raw` differs from `resolved`.
    alias_resolved_to: Option<String>,
    /// Environment variable that supplied the model, when source is Env.
    env_var: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PermissionModeSource {
    Flag,
    Env,
    Config,
    Default,
}

impl PermissionModeSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Env => "env",
            Self::Config => "config",
            Self::Default => "default",
        }
    }

    fn is_explicit(self) -> bool {
        !matches!(self, Self::Default)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PermissionModeProvenance {
    mode: PermissionMode,
    source: PermissionModeSource,
    env_var: Option<&'static str>,
}

impl PermissionModeProvenance {
    fn from_flag(mode: PermissionMode) -> Self {
        Self {
            mode,
            source: PermissionModeSource::Flag,
            env_var: None,
        }
    }

    fn default_fallback() -> Self {
        Self {
            mode: PermissionMode::WorkspaceWrite,
            source: PermissionModeSource::Default,
            env_var: None,
        }
    }
}

struct EnvModel {
    name: &'static str,
    value: String,
}

impl ModelProvenance {
    fn default_fallback() -> Self {
        Self {
            resolved: DEFAULT_MODEL.to_string(),
            raw: None,
            source: ModelSource::Default,
            alias_resolved_to: None,
            env_var: None,
        }
    }

    fn from_flag(raw: &str, resolved: &str) -> Self {
        Self::from_resolved(raw, resolved, ModelSource::Flag, None)
    }

    fn from_raw(raw: &str, source: ModelSource, env_var: Option<&str>) -> Self {
        let resolved = resolve_model_alias_with_config(raw);
        Self::from_resolved(raw, &resolved, source, env_var)
    }

    fn from_resolved(
        raw: &str,
        resolved: &str,
        source: ModelSource,
        env_var: Option<&str>,
    ) -> Self {
        let raw_trimmed = raw.trim();
        let alias_resolved_to = (raw_trimmed != resolved).then(|| resolved.to_string());
        Self {
            resolved: resolved.to_string(),
            raw: Some(raw.to_string()),
            source,
            alias_resolved_to,
            env_var: env_var.map(str::to_string),
        }
    }

    fn from_env_or_config_or_default(cli_model: &str) -> Result<Self, String> {
        // Only called when no --model flag was passed. Probe env first,
        // then config, else fall back to default. Mirrors the logic in
        // resolve_repl_model() but captures the source.
        if cli_model != DEFAULT_MODEL {
            let provenance = Self::from_resolved(cli_model, cli_model, ModelSource::Flag, None);
            provenance.validate()?;
            return Ok(provenance);
        }
        if let Some(env_model) = env_model_for_runtime() {
            let provenance =
                Self::from_raw(&env_model.value, ModelSource::Env, Some(env_model.name));
            provenance.validate()?;
            return Ok(provenance);
        }
        if let Some(config_model) = config_model_for_current_dir() {
            let provenance = Self::from_raw(&config_model, ModelSource::Config, None);
            provenance.validate()?;
            return Ok(provenance);
        }
        Ok(Self::default_fallback())
    }

    fn validate(&self) -> Result<(), String> {
        validate_model_syntax(&self.resolved).map_err(|error| {
            let source = match self.source {
                ModelSource::Flag => "--model",
                ModelSource::Env => self.env_var.as_deref().unwrap_or("environment"),
                ModelSource::Config => "config model",
                ModelSource::Default => "default model",
            };
            if let Some(raw) = &self.raw {
                format!(
                    "invalid_model: {source} model `{raw}` is invalid after alias resolution to `{}`.\n{error}",
                    self.resolved
                )
            } else {
                error
            }
        })
    }
}

fn env_model_for_runtime() -> Option<EnvModel> {
    ["CLAW_MODEL", "ANTHROPIC_MODEL", "ANTHROPIC_DEFAULT_MODEL"]
        .into_iter()
        .find_map(|name| {
            env::var(name)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .map(|value| EnvModel { name, value })
        })
}

fn max_tokens_for_model(model: &str) -> u32 {
    api::max_tokens_for_model(model)
}

/// The auto-compaction threshold for a model whose window is known (a
/// local server's `-c`, a hosted model's catalog entry), unless the user set
/// one (`/autocompact`, the environment). The fixed default (100k) is far
/// past a local server's window, so sessions ran until the server refused a
/// request, and it compacted a 1M-token model at a tenth of its window.
fn window_auto_compaction_threshold(model: &str) -> Option<u32> {
    if runtime::configured_auto_compaction_threshold().is_some() {
        return None;
    }
    known_context_window(model)
        .map(|window| auto_compaction_threshold_for_window(window, max_tokens_for_model(model)))
}

/// What is left of the window once the reply budget (at most a quarter of
/// it) and a small margin are set aside. A flat 3/5 left a 32k window with
/// ~6k tokens of history after a ~13k system prompt, so it compacted nearly
/// every step.
fn auto_compaction_threshold_for_window(window: u32, reply_budget: u32) -> u32 {
    window
        .saturating_sub(reply_budget.min(api::local_max_output_tokens_for_window(window)))
        .saturating_sub(window / 16)
}

/// The threshold turns use from now on, as `/autocompact` reports it.
fn effective_auto_compaction_threshold(model: &str) -> u32 {
    window_auto_compaction_threshold(model)
        .unwrap_or_else(runtime::auto_compaction_threshold_from_env)
}
// Build-time constants injected by build.rs (fall back to static values when
// build.rs hasn't run, e.g. in doc-test or unusual toolchain environments).
const DEFAULT_DATE: &str = match option_env!("BUILD_DATE") {
    Some(d) => d,
    None => "unknown",
};
const DEFAULT_OAUTH_CALLBACK_PORT: u16 = 4545;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const BUILD_TARGET: Option<&str> = option_env!("TARGET");
const GIT_SHA: Option<&str> = option_env!("GIT_SHA");
const GIT_SHA_SHORT: Option<&str> = option_env!("GIT_SHA_SHORT");
const GIT_DIRTY: Option<&str> = option_env!("GIT_DIRTY");
const GIT_BRANCH: Option<&str> = option_env!("GIT_BRANCH");
const GIT_COMMIT_DATE: Option<&str> = option_env!("GIT_COMMIT_DATE");
const GIT_COMMIT_TIMESTAMP: Option<&str> = option_env!("GIT_COMMIT_TIMESTAMP");
const RUSTC_VERSION: Option<&str> = option_env!("RUSTC_VERSION");
const INTERNAL_PROGRESS_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(3);
/// Error text for a reply stopped with Esc or Ctrl+C.
const INTERRUPTED_BY_USER: &str = "reply stopped by user";
const PRIMARY_SESSION_EXTENSION: &str = "jsonl";
const LEGACY_SESSION_EXTENSION: &str = "json";
const OFFICIAL_REPO_URL: &str = "https://github.com/ultraworkers/claw-code";
const OFFICIAL_REPO_SLUG: &str = "ultraworkers/claw-code";
const DEPRECATED_INSTALL_COMMAND: &str = "cargo install claw-code";
const LATEST_SESSION_REFERENCE: &str = "latest";
const SESSION_REFERENCE_ALIASES: &[&str] = &[LATEST_SESSION_REFERENCE, "last", "recent"];
const CLI_OPTION_SUGGESTIONS: &[&str] = &[
    "--help",
    "-h",
    "--version",
    "-V",
    "--model",
    "--output-format",
    "--permission-mode",
    "--cwd",
    "--directory",
    "-C",
    "--skip-permissions",
    "--dangerously-skip-permissions",
    "--plan",
    "--dry-run",
    "--allowedTools",
    "--allowed-tools",
    "--resume",
    "--acp",
    "-acp",
    "--print",
    "--compact",
    "--base-commit",
    "-p",
];

fn is_registered_cli_flag_token(value: &str) -> bool {
    let flag = value.split_once('=').map_or(value, |(flag, _)| flag);
    CLI_OPTION_SUGGESTIONS.contains(&flag)
}

fn should_reject_unknown_option_like(value: &str) -> bool {
    is_registered_cli_flag_token(value)
        || (value.starts_with("--")
            && suggest_closest_term(value, CLI_OPTION_SUGGESTIONS).is_some())
}

type AllowedToolSet = BTreeSet<String>;
type RuntimePluginStateBuildOutput = (
    Option<Arc<Mutex<RuntimeMcpState>>>,
    Vec<RuntimeToolDefinition>,
);

/// Shows how far a local server has read the prompt: on the REPL's
/// activity row, the one-shot spinner, and in the desktop app.
fn show_prompt_progress(done: u64, total: u64) {
    runtime::turn_keys::note_prompt_progress(done, total);
    render::note_prompt_progress(done, total);
    desktop_agent::emit_prompt_progress(done, total);
}

fn main() {
    // `ssh` runs `claw __askpass PROMPT` (via SSH_ASKPASS) when a command
    // claw started needs a key passphrase; see `runtime::askpass`.
    let argv: Vec<String> = std::env::args().collect();
    if argv.get(1).map(String::as_str) == Some(runtime::askpass::ASKPASS_ARG) {
        std::process::exit(runtime::askpass::run_helper(&argv[2..]));
    }
    api::set_prompt_progress_hook(show_prompt_progress);
    usage_log::start();
    // Stops a model server claw started once no claw uses it.
    if argv.get(1).map(String::as_str) == Some(runtime::model_server::WATCH_ARG) {
        let provider = argv.get(2).map_or("local", String::as_str);
        std::process::exit(runtime::model_server::run_watcher(provider));
    }
    // claw desktop's model list: the same rows as `/model`, one JSON object
    // per line. Anywhere in argv, since the launcher adds its own flags.
    if argv.iter().any(|arg| arg == LIST_MODELS_ARG) {
        print_model_list();
        std::process::exit(0);
    }
    // Memory anchors are fingerprinted with the tools crate's symbol parser.
    runtime::set_anchor_hasher(tools::memory_anchor_hash);
    let result = run();
    // Drop this process's model-server leases (stopping servers nobody else
    // uses) on every way out.
    runtime::model_server::release_all();
    // A worktree the session made with EnterWorktree and left unchanged.
    if let Some(note) = tools::local_tools::release_entered_worktree() {
        eprintln!("{note}");
    }
    if let Err(error) = result {
        let message = error.to_string();
        // When --output-format json is active, emit errors as JSON so downstream
        // tools can parse failures the same way they parse successes (ROADMAP #42).
        let argv: Vec<String> = std::env::args().collect();
        let json_output = raw_args_request_json_output(&argv[1..]);
        if json_output {
            // #77/#696: classify error by prefix so downstream claws can route
            // without regex-scraping prose. Keep the legacy `type`/`kind`
            // fields and add the stable status/error_kind/action contract used
            // by non-interactive command guards.
            let kind = classify_error_kind(&message);
            let (short_reason, inline_hint) = split_error_hint(&message);
            // #781: fall back to a kind-derived hint when the message has no \n-delimited hint
            let hint = inline_hint.or_else(|| fallback_hint_for_error_kind(kind).map(String::from));
            let mut error_json = serde_json::json!({
                "type": "error",
                "kind": kind,
                "status": "error",
                "error_kind": kind,
                "error": short_reason,
                "message": short_reason,
                "action": "abort",
                "hint": hint,
                "exit_code": 1,
            });
            if kind == "invalid_cwd" {
                if let Some(error) = error.downcast_ref::<InvalidCwdError>() {
                    if let Some(object) = error_json.as_object_mut() {
                        object.insert("path".to_string(), serde_json::json!(&error.path));
                        object.insert(
                            "reason".to_string(),
                            serde_json::json!(error.reason.as_str()),
                        );
                    }
                }
            } else if kind == "invalid_output_path" {
                if let Some(error) = error.downcast_ref::<InvalidOutputPathError>() {
                    if let Some(object) = error_json.as_object_mut() {
                        object.insert("path".to_string(), serde_json::json!(&error.path));
                        object.insert(
                            "reason".to_string(),
                            serde_json::json!(error.reason.as_str()),
                        );
                    }
                }
            } else if kind == "invalid_output_format" {
                if let Some(object) = error_json.as_object_mut() {
                    object.insert(
                        "value".to_string(),
                        serde_json::json!(invalid_output_format_value(&message)),
                    );
                    object.insert("expected".to_string(), serde_json::json!(["text", "json"]));
                }
            } else if kind == "invalid_tool_name" {
                let (tool_name, available, aliases) = invalid_tool_name_details(&message);
                if let Some(object) = error_json.as_object_mut() {
                    if let Some(tool_name) = tool_name {
                        object.insert("tool_name".to_string(), serde_json::json!(tool_name));
                    }
                    object.insert("available".to_string(), serde_json::json!(available));
                    object.insert("tool_aliases".to_string(), aliases);
                }
            } else if kind == "missing_argument" {
                if let Some(object) = error_json.as_object_mut() {
                    if message.contains("--allowedTools") {
                        object.insert("argument".to_string(), serde_json::json!("--allowedTools"));
                    } else if message.contains("prompt or subcommand") {
                        object.insert(
                            "argument".to_string(),
                            serde_json::json!("prompt or subcommand"),
                        );
                    }
                }
            }
            // #819/#820/#823: JSON mode error envelopes must go to stdout so machine
            // consumers can parse failures from stdout byte 0 (parity with all
            // non-interactive command guards that already use println! / to_stdout).
            println!("{}", error_json);
        } else {
            // #156: Add machine-readable error kind to text output so stderr observers
            // don't need to regex-scrape the prose.
            let kind = classify_error_kind(&message);
            if message.contains("`claw --help`") {
                eprintln!(
                    "[error-kind: {kind}]
error: {message}"
                );
            } else {
                eprintln!(
                    "[error-kind: {kind}]
error: {message}

Run `claw --help` for usage."
                );
            }
        }
        std::process::exit(1);
    }
}

/// #77: Classify a stringified error message into a machine-readable kind.
///
/// Returns a `snake_case` token that downstream consumers can switch on instead
/// of regex-scraping the prose. The classification is best-effort prefix/keyword
/// matching against the error messages produced throughout the CLI surface.
fn classify_error_kind(message: &str) -> &'static str {
    // Check specific patterns first (more specific before generic)
    if message.starts_with("unknown_slash_command:") {
        "unknown_slash_command"
    } else if message.starts_with("command_not_found:") {
        "command_not_found"
    } else if message.contains("missing Anthropic credentials") {
        "missing_credentials"
    } else if message.contains("Manifest source files are missing")
        || message.starts_with("missing_manifests:")
    {
        "missing_manifests"
    } else if message.contains("no worker state file found") {
        "missing_worker_state"
    } else if message.contains("session not found") {
        "session_not_found"
    } else if message.contains("no managed sessions found") {
        "no_managed_sessions"
    } else if message.contains("legacy session is missing workspace binding") {
        // #780: must precede the generic "failed to restore session" arm — the full
        // error message is "failed to restore session: legacy session is missing workspace
        // binding: ...", so the specific arm must be checked first.
        "legacy_session_no_workspace_binding"
    } else if message.contains("Is a directory") || message.contains("os error 21") {
        // #787: --resume given a directory path instead of a .jsonl file
        "session_path_is_directory"
    } else if message.contains("failed to restore session") {
        "session_load_failed"
    } else if message.contains("unsupported ACP invocation") {
        "unsupported_acp_invocation"
    } else if message.starts_with("missing_argument:") {
        "missing_argument"
    } else if message.contains("unsupported skills action") {
        "unsupported_skills_action"
    } else if message.starts_with("invalid_install_source:") {
        "invalid_install_source"
    } else if message.starts_with("invalid_cwd:") {
        "invalid_cwd"
    } else if message.starts_with("invalid_output_path:") {
        "invalid_output_path"
    } else if message.starts_with("invalid_output_format:") {
        "invalid_output_format"
    } else if message.starts_with("invalid_tool_name:") {
        "invalid_tool_name"
    } else if message.contains("unrecognized argument") || message.contains("unknown option") {
        "cli_parse"
    } else if message.starts_with("missing_flag_value:") {
        "missing_flag_value"
    } else if message.starts_with("invalid_permission_mode:") {
        "invalid_permission_mode"
    } else if message.starts_with("invalid_flag_value:") {
        "invalid_flag_value"
    } else if message.starts_with("invalid_model:") {
        "invalid_model"
    } else if message.contains("invalid model syntax") {
        "invalid_model_syntax"
    } else if message.contains("is not yet implemented") {
        "unsupported_command"
    } else if message.contains("unsupported resumed command") {
        "unsupported_resumed_command"
    } else if message.contains("confirmation required") {
        "confirmation_required"
    } else if (message.contains("api failed") || message.contains("api returned"))
        && (message.contains("401")
            || message.contains("Unauthorized")
            || message.contains("authentication_error"))
    {
        // #781: sub-classify auth failures so wrappers can distinguish from rate-limit / server errors
        "api_auth_error"
    } else if (message.contains("api failed") || message.contains("api returned"))
        && (message.contains("429")
            || message.contains("rate_limit")
            || message.contains("rate limit"))
    {
        // #781: sub-classify rate-limit failures
        "api_rate_limit_error"
    } else if message.contains("api failed") || message.contains("api returned") {
        "api_http_error"
    } else if message.contains("mcpServers") {
        "malformed_mcp_config"
    } else if message.contains(".claw/settings.json") || message.contains(".claw.json") {
        // #763: config file JSON parse / validation errors (e.g. unterminated string, type mismatch)
        "config_parse_error"
    } else if message.starts_with("empty prompt") {
        "empty_prompt"
    } else if message.starts_with("interactive_only:") || message.contains("stdin is not a TTY") {
        "interactive_only"
    } else if message.starts_with("unknown agents subcommand:") {
        "unknown_agents_subcommand"
    } else if message.starts_with("agent not found:") {
        "agent_not_found"
    } else if message.contains("is not installed") || message.starts_with("plugin_not_found:") {
        "plugin_not_found"
    } else if message.contains("plugin source") && message.contains("was not found") {
        // #794: `plugins install /nonexistent/path` → "plugin source ... was not found"
        "plugin_source_not_found"
    } else if (message.contains("skill source") && message.contains("not found"))
        || message.starts_with("skill '")
    {
        "skill_not_found"
    } else if message.contains("Unsupported config section") {
        "unsupported_config_section"
    } else if message.contains("unknown_plugins_action") {
        "unknown_plugins_action"
    } else if message.starts_with("invalid_history_count:") || message.contains("invalid count") {
        "invalid_history_count"
    } else if message.starts_with("missing_prompt:") {
        "missing_prompt"
    } else if message.contains("has been removed.") {
        // #765: removed subcommands (login, logout) — hint contains migration guidance
        "removed_subcommand"
    } else if message.starts_with("unknown subcommand:") {
        // #785/#825: typo/unknown top-level subcommand (e.g. `claw dump` → did you mean dump-manifests?)
        // Unified under command_not_found in #825.
        "command_not_found"
    } else if message.starts_with("unexpected extra arguments")
        || message.starts_with("unexpected_extra_args:")
    {
        // #766: extra positionals after commands that take no arguments (e.g. claw diff)
        // #784: export extra-positional errors use the typed prefix form
        "unexpected_extra_args"
    } else if message.starts_with("invalid_resume_argument:") {
        // #768: --resume trailing arg is not a slash command
        "invalid_resume_argument"
    } else if message.starts_with("unknown_option:") {
        "unknown_option"
    } else if message.contains("is a slash command")
        || message.starts_with("interactive_only:")
        // #735: "slash command /X is interactive-only" emitted by interactive-only guard
        || (message.starts_with("slash command") && message.contains("interactive-only"))
    {
        "interactive_only"
    } else {
        "unknown"
    }
}

/// #77: Split a multi-line error message into (`short_reason`, `optional_hint`).
///
/// The `short_reason` is the first line (up to the first newline), and the hint
/// is the remaining text or `None` if there's no newline. This prevents the
/// runbook prose from being stuffed into the `error` field that downstream
/// parsers expect to be the short reason alone.
fn split_error_hint(message: &str) -> (String, Option<String>) {
    match message.split_once('\n') {
        Some((short, hint)) => (short.to_string(), Some(hint.trim().to_string())),
        None => (message.to_string(), None),
    }
}

fn invalid_tool_name_details(message: &str) -> (Option<String>, Vec<String>, Value) {
    let tool_name = message
        .strip_prefix("invalid_tool_name: unsupported tool in --allowedTools:")
        .and_then(|rest| rest.lines().next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let available = message
        .lines()
        .find_map(|line| line.strip_prefix("Available:"))
        .map(|line| {
            line.split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let aliases = message
        .lines()
        .find_map(|line| line.strip_prefix("Aliases:"))
        .map(|line| {
            line.split(',')
                .filter_map(|entry| entry.trim().split_once('='))
                .map(|(alias, canonical)| {
                    (
                        alias.trim().to_string(),
                        Value::String(canonical.trim().to_string()),
                    )
                })
                .collect::<Map<_, _>>()
        })
        .unwrap_or_default();
    (tool_name, available, Value::Object(aliases))
}

fn invalid_output_format_value(message: &str) -> Option<String> {
    message
        .strip_prefix("invalid_output_format: unsupported value for --output-format:")
        .and_then(|rest| rest.lines().next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// #781: derive a stable fallback hint from a classified error kind when the error
/// message itself has no `\n`-delimited hint. Returns `None` for kinds where the
/// message is self-explanatory or no canonical remediation exists.
fn fallback_hint_for_error_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "api_auth_error" => {
            Some("Check that ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN is set and valid.")
        }
        "api_rate_limit_error" => {
            Some("You have hit the API rate limit. Wait and retry, or reduce request frequency.")
        }
        "missing_credentials" => {
            Some("Set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN before running claw.")
        }
        "config_parse_error" => Some(
            "Fix the JSON syntax or schema in the referenced .claw/settings.json or .claw.json file, then rerun the command.",
        ),
        // #787: session load failures have no \n-delimited hint from the OS error path
        "session_load_failed" => Some(
            "Pass a path to a .jsonl session file, not a directory. Managed sessions live in .claw/sessions/.",
        ),
        "session_path_is_directory" => Some(
            "--resume expects a .jsonl session file path, not a directory. Run `claw --output-format json /session list` to list managed sessions.",
        ),
        // #793: plugins uninstall/enable/disable of non-existing plugin propagates through
        // the ? operator with no \n delimiter, so split_error_hint returns None.
        "plugin_not_found" => Some("Run `claw plugins list` to see installed plugins."),
        // #794: plugins install with a path that doesn't exist
        "plugin_source_not_found" => Some(
            "Check that the path or URL is correct. Use a local directory or a valid registry id.",
        ),
        // #795: skills install/show of a non-existing skill path or name
        "skill_not_found" => Some(
            "Run `claw skills list` to see available skills, or `claw skills install <path>` to install a new one.",
        ),
        // #795/#431: unsupported/invalid skills lifecycle input should include actionable local guidance.
        "unsupported_skills_action" => Some(
            "Supported: list, show <name>, install <path>, uninstall <name>, help. Run `claw skills help` for details.",
        ),
        "invalid_install_source" => Some(
            "Pass a local skill directory containing SKILL.md or a standalone markdown file.",
        ),
        "invalid_tool_name" => Some(
            "Use canonical snake_case tool names from `available` or documented aliases from `tool_aliases`.",
        ),
        "invalid_output_format" => Some("Use --output-format text or --output-format json."),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InvalidCwdReason {
    Empty,
    NotFound,
    NotADirectory,
}

impl InvalidCwdReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::NotFound => "not_found",
            Self::NotADirectory => "not_a_directory",
        }
    }
}

#[derive(Debug)]
struct InvalidCwdError {
    path: String,
    reason: InvalidCwdReason,
}

impl InvalidCwdError {
    fn new(path: impl Into<String>, reason: InvalidCwdReason) -> Self {
        Self {
            path: path.into(),
            reason,
        }
    }
}

impl std::fmt::Display for InvalidCwdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid_cwd: {}: `{}`\nUsage: --cwd <path>, -C <path>, or --directory <path>",
            self.reason.as_str(),
            self.path
        )
    }
}

impl std::error::Error for InvalidCwdError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InvalidOutputPathReason {
    Empty,
    ParentNotFound,
    ParentNotADirectory,
    PathIsDirectory,
}

impl InvalidOutputPathReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::ParentNotFound => "parent_not_found",
            Self::ParentNotADirectory => "parent_not_a_directory",
            Self::PathIsDirectory => "path_is_directory",
        }
    }
}

#[derive(Debug)]
struct InvalidOutputPathError {
    path: String,
    reason: InvalidOutputPathReason,
}

impl InvalidOutputPathError {
    fn new(path: impl Into<String>, reason: InvalidOutputPathReason) -> Self {
        Self {
            path: path.into(),
            reason,
        }
    }
}

impl std::fmt::Display for InvalidOutputPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid_output_path: {}: `{}`\nUsage: claw export [PATH] [--session SESSION] [--output PATH]",
            self.reason.as_str(),
            self.path
        )
    }
}

impl std::error::Error for InvalidOutputPathError {}

fn split_global_cwd_args(
    args: &[String],
) -> Result<(Vec<String>, Option<PathBuf>), Box<dyn std::error::Error>> {
    let mut filtered = Vec::with_capacity(args.len());
    let mut cwd = None;
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "--cwd" | "-C" | "--directory" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "missing_flag_value: missing value for --cwd.\nUsage: --cwd <path>, -C <path>, or --directory <path>",
                    )
                })?;
                cwd = Some(validate_global_cwd(value)?);
                index += 2;
            }
            flag if flag.starts_with("--cwd=") => {
                let value = &flag[6..];
                cwd = Some(validate_global_cwd(value)?);
                index += 1;
            }
            flag if flag.starts_with("--directory=") => {
                let value = &flag[12..];
                cwd = Some(validate_global_cwd(value)?);
                index += 1;
            }
            flag if global_flag_takes_value(flag) => {
                filtered.push(arg.clone());
                if let Some(value) = args.get(index + 1) {
                    filtered.push(value.clone());
                    index += 2;
                } else {
                    index += 1;
                }
            }
            flag if global_flag_is_value_inline(flag) => {
                filtered.push(arg.clone());
                index += 1;
            }
            flag if global_flag_without_value(flag) => {
                filtered.push(arg.clone());
                index += 1;
            }
            "--" => {
                filtered.extend(args[index..].iter().cloned());
                break;
            }
            other if other.starts_with('-') => {
                filtered.push(arg.clone());
                index += 1;
            }
            _ => {
                filtered.extend(args[index..].iter().cloned());
                break;
            }
        }
    }

    Ok((filtered, cwd))
}

fn global_flag_takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--model"
            | "--output-format"
            | "--permission-mode"
            | "--base-commit"
            | "--reasoning-effort"
            | "--allowedTools"
            | "--allowed-tools"
    )
}

fn global_flag_is_value_inline(flag: &str) -> bool {
    flag.starts_with("--model=")
        || flag.starts_with("--output-format=")
        || flag.starts_with("--permission-mode=")
        || flag.starts_with("--base-commit=")
        || flag.starts_with("--reasoning-effort=")
        || flag.starts_with("--allowedTools=")
        || flag.starts_with("--allowed-tools=")
}

fn global_flag_without_value(flag: &str) -> bool {
    matches!(
        flag,
        "--help"
            | "-h"
            | "--version"
            | "-V"
            | "--dangerously-skip-permissions"
            | "--skip-permissions"
            | "--plan"
            | "--dry-run"
            | "--compact"
            | "--allow-broad-cwd"
            | "--print"
            | "--acp"
            | "-acp"
    )
}

fn validate_global_cwd(value: &str) -> Result<PathBuf, InvalidCwdError> {
    if value.trim().is_empty() {
        return Err(InvalidCwdError::new(value, InvalidCwdReason::Empty));
    }
    let path = PathBuf::from(value);
    match fs::metadata(&path) {
        Ok(metadata) if metadata.is_dir() => Ok(path),
        Ok(_) => Err(InvalidCwdError::new(value, InvalidCwdReason::NotADirectory)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(InvalidCwdError::new(value, InvalidCwdReason::NotFound))
        }
        Err(_) => Err(InvalidCwdError::new(value, InvalidCwdReason::NotFound)),
    }
}

fn apply_global_cwd(cwd: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(cwd) = cwd {
        env::set_current_dir(cwd)?;
    }
    Ok(())
}

/// Read piped stdin content when stdin is not a terminal.
///
/// Returns `None` when stdin is attached to a terminal (interactive REPL use),
/// when reading fails, or when the piped content is empty after trimming.
/// Returns `Some(raw_content)` when a pipe delivered non-empty content.
fn read_piped_stdin() -> Option<String> {
    // Tests never read the real stdin: under a runner that leaves it open
    // (a CI job, an agent's background shell) the read never ends.
    if cfg!(test) || io::stdin().is_terminal() {
        return None;
    }
    let mut buffer = String::new();
    if io::stdin().read_to_string(&mut buffer).is_err() {
        return None;
    }
    if buffer.trim().is_empty() {
        return None;
    }
    Some(buffer)
}

/// Merge a piped stdin payload into a prompt argument.
///
/// When `stdin_content` is `None` or empty after trimming, the prompt is
/// returned unchanged. Otherwise the trimmed stdin content is appended to the
/// prompt separated by a blank line so the model sees the prompt first and the
/// piped context immediately after it.
fn merge_prompt_with_stdin(prompt: &str, stdin_content: Option<&str>) -> String {
    let Some(raw) = stdin_content else {
        return prompt.to_string();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return prompt.to_string();
    }
    if prompt.is_empty() {
        return trimmed.to_string();
    }
    format!("{prompt}\n\n{trimmed}")
}

fn plugin_command_json(
    action: &str,
    target: Option<&str>,
    result: &commands::PluginsCommandResult,
    report: &plugins::PluginRegistryReport,
) -> Value {
    let failures = report.failures();
    json!({
        "kind": "plugin",
        "action": action,
        "target": target,
        "status": if failures.is_empty() { "ok" } else { "degraded" },
        "message": result.message,
        "reload_runtime": result.reload_runtime,
        "plugins": report.summaries().iter().map(plugin_summary_json).collect::<Vec<_>>(),
        "load_failures": failures.iter().map(plugin_load_failure_json).collect::<Vec<_>>(),
    })
}

fn plugin_summary_json(plugin: &plugins::PluginSummary) -> Value {
    json!({
        "id": &plugin.metadata.id,
        "name": &plugin.metadata.name,
        "version": &plugin.metadata.version,
        "description": &plugin.metadata.description,
        "kind": plugin.metadata.kind.to_string(),
        "source": &plugin.metadata.source,
        // #730: path parity with agents (#728) and skills (#729)
        "path": plugin.metadata.root.as_ref().map(|p| p.display().to_string()),
        "enabled": plugin.enabled,
        "lifecycle_state": plugin.lifecycle_state(),
        "lifecycle": {
            "configured": !plugin.lifecycle.is_empty(),
            "init": {
                "configured": !plugin.lifecycle.init.is_empty(),
                "command_count": plugin.lifecycle.init.len(),
            },
            "shutdown": {
                "configured": !plugin.lifecycle.shutdown.is_empty(),
                "command_count": plugin.lifecycle.shutdown.len(),
            },
        },
    })
}

fn plugin_load_failure_json(failure: &plugins::PluginLoadFailure) -> Value {
    json!({
        "plugin_root": failure.plugin_root.display().to_string(),
        "kind": failure.kind.to_string(),
        "source": &failure.source,
        "lifecycle_state": "load_failed",
        "error": failure.error().to_string(),
    })
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    // #824: suppress config deprecation prose warnings to stderr when JSON
    // output mode is active.  Scan the raw argv before parse_args so the
    // suppression is in place before any settings file is loaded.
    let json_mode = raw_args_request_json_output(&args);
    if json_mode {
        runtime::suppress_config_warnings_for_json_mode();
    }
    let (args, cwd) = split_global_cwd_args(&args)?;
    apply_global_cwd(cwd)?;
    let terminal = !json_mode && io::stdin().is_terminal() && io::stdout().is_terminal();
    if terminal {
        runtime::hold_untrusted_warnings();
    }
    apply_saved_provider_credentials();
    // `Agent` sub-agents run on the engine, with this session's provider
    // setup (thinking budget, fallbacks).
    tools::set_subagent_runner(Some(claw_engine::subagent::runner(
        Arc::new(|model: &str, agent_id: &str| {
            live_engine::engine_provider(model, agent_id).map_err(|error| error.to_string())
        }),
        // A sub-agent compacts its session where the main turn does.
        Arc::new(|model: &str| Some(u64::from(effective_auto_compaction_threshold(model)))),
    )));
    let parsed = parse_args(&args);
    let opens_repl = terminal && matches!(parsed, Ok(CliAction::Repl { .. }));
    runtime::release_untrusted_warnings(!opens_repl);
    let action = if opens_repl && ask_about_untrusted_files()? {
        // The project's settings count from here on, for the model as well.
        apply_saved_provider_credentials();
        parse_args(&args)?
    } else {
        parsed?
    };
    match action {
        CliAction::DumpManifests {
            output_format,
            manifests_dir,
        } => dump_manifests(manifests_dir.as_deref(), output_format)?,
        CliAction::BootstrapPlan { output_format } => print_bootstrap_plan(output_format)?,
        CliAction::Agents {
            args,
            output_format,
        } => LiveCli::print_agents(args.as_deref(), output_format)?,
        CliAction::Mcp {
            args,
            output_format,
        } => LiveCli::print_mcp(args.as_deref(), output_format)?,
        CliAction::Skills {
            args,
            output_format,
        } => LiveCli::print_skills(args.as_deref(), output_format)?,
        CliAction::Plugins {
            action,
            target,
            output_format,
        } => LiveCli::print_plugins(action.as_deref(), target.as_deref(), output_format)?,
        CliAction::PrintSystemPrompt {
            cwd,
            date,
            model,
            output_format,
        } => print_system_prompt(cwd, date, &model, output_format)?,
        CliAction::Version { output_format } => print_version(output_format)?,
        CliAction::ResumeSession {
            session_path,
            commands,
            output_format,
            allow_broad_cwd,
        } => {
            enforce_broad_cwd_policy(allow_broad_cwd, output_format)?;
            resume_session(&session_path, &commands, output_format)
        }
        CliAction::Status {
            model,
            model_flag_raw,
            permission_mode,
            output_format,
            allowed_tools,
        } => print_status_snapshot(
            &model,
            model_flag_raw.as_deref(),
            permission_mode,
            output_format,
            allowed_tools.as_ref(),
        )?,
        CliAction::Sandbox { output_format } => print_sandbox_status_snapshot(output_format)?,
        CliAction::Prompt {
            prompt,
            model,
            output_format,
            allowed_tools,
            permission_mode,
            compact,
            base_commit,
            reasoning_effort,
            allow_broad_cwd,
        } => {
            enforce_broad_cwd_policy(allow_broad_cwd, output_format)?;
            run_stale_base_preflight(base_commit.as_deref());
            // Only consume piped stdin as prompt context when the permission
            // mode is fully unattended. In modes where the permission
            // prompter may invoke CliPermissionPrompter::decide(), stdin
            // must remain available for interactive approval; otherwise the
            // prompter's read_line() would hit EOF and deny every request.
            let stdin_context = if matches!(permission_mode, PermissionMode::DangerFullAccess) {
                read_piped_stdin()
            } else {
                None
            };
            let effective_prompt = merge_prompt_with_stdin(&prompt, stdin_context.as_deref());
            let resolved_model = resolve_repl_model(model)?;
            let mut cli = LiveCli::new(resolved_model, true, allowed_tools, permission_mode)?;
            cli.set_reasoning_effort(reasoning_effort);
            // A background session (`/background`) continues a saved one.
            if let Ok(session) = env::var(background::SESSION_ENV) {
                cli.resume_session(Some(session))?;
            }
            let result = cli.run_turn_with_output(&effective_prompt, output_format, compact);
            let result = result.and_then(|()| match cli.turn_failure.take() {
                Some(error) => Err(error.into()),
                None => Ok(()),
            });
            background::report_finished(result.is_ok());
            result?;
        }
        CliAction::Doctor {
            output_format,
            permission_mode,
        } => run_doctor(output_format, permission_mode)?,
        CliAction::Acp { output_format } => print_acp_status(output_format)?,
        CliAction::AcpServe {
            model,
            allowed_tools,
            permission_mode,
        } => desktop_agent::run_acp(model, allowed_tools, permission_mode)?,
        CliAction::DesktopAgent {
            model,
            allowed_tools,
            permission_mode,
            resume,
            incognito,
            allow_broad_cwd,
        } => {
            enforce_broad_cwd_policy(allow_broad_cwd, CliOutputFormat::Json)?;
            desktop_agent::run(model, allowed_tools, permission_mode, resume, incognito)?;
        }
        CliAction::Desktop => launch_desktop_app()?,
        CliAction::SessionList { output_format } => run_session_list(output_format)?,
        CliAction::State { output_format } => run_worker_state(output_format)?,
        CliAction::Init { output_format } => run_init(output_format)?,
        CliAction::Trust => run_trust()?,
        CliAction::Setup { output_format: _ } => run_setup()?,
        // #146: dispatch pure-local introspection. Text mode uses existing
        // render_config_report/render_diff_report; JSON mode uses the
        // corresponding _json helpers already exposed for resume sessions.
        CliAction::Config {
            section,
            output_format,
        } => match output_format {
            CliOutputFormat::Text => {
                println!("{}", render_config_report(section.as_deref())?);
            }
            CliOutputFormat::Json => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&render_config_json(section.as_deref())?)?
                );
            }
        },
        CliAction::Models {
            action,
            output_format,
        } => print_models(action.as_deref(), output_format)?,
        CliAction::Diff { output_format } => match output_format {
            CliOutputFormat::Text => {
                println!("{}", render_diff_report()?);
            }
            CliOutputFormat::Json => {
                let cwd = friendly_cwd(env::current_dir()?);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&render_diff_json_for(&cwd)?)?
                );
            }
        },
        CliAction::Export {
            session_reference,
            output_path,
            output_format,
        } => run_export(&session_reference, output_path.as_deref(), output_format)?,
        CliAction::Repl {
            model,
            allowed_tools,
            permission_mode,
            base_commit,
            reasoning_effort,
            allow_broad_cwd,
            resume,
        } => run_repl(
            model,
            allowed_tools,
            permission_mode,
            base_commit,
            reasoning_effort,
            allow_broad_cwd,
            resume,
        )?,
        CliAction::HelpTopic {
            topic,
            output_format,
        } => print_help_topic(topic, output_format)?,
        CliAction::Help { output_format } => print_help(output_format)?,
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalHelpTopic {
    Status,
    Sandbox,
    Doctor,
    Acp,
    // #141: extend the local-help pattern to every subcommand so
    // `claw <subcommand> --help` has one consistent contract.
    Init,
    State,
    Resume,
    Session,
    Compact,
    Export,
    Version,
    SystemPrompt,
    DumpManifests,
    BootstrapPlan,
    // #720: subsystem help topics so `claw help agents` etc. route to usage JSON
    Agents,
    Skills,
    Plugins,
    Mcp,
    Config,
    Model,
    Settings,
    Diff,
    Setup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliOutputFormat {
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormatSource {
    Default,
    Env,
    Flag,
}

impl OutputFormatSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Env => "env",
            Self::Flag => "flag",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutputFormatSelection {
    format: CliOutputFormat,
    source: OutputFormatSource,
    raw: Option<String>,
    overridden: Vec<String>,
}

impl Default for OutputFormatSelection {
    fn default() -> Self {
        Self {
            format: CliOutputFormat::Text,
            source: OutputFormatSource::Default,
            raw: None,
            overridden: Vec::new(),
        }
    }
}

static OUTPUT_FORMAT_SELECTION: OnceLock<Mutex<OutputFormatSelection>> = OnceLock::new();
// #468: duplicate global flag occurrences for provenance reporting
static DUPLICATE_FLAGS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn output_format_selection_cell() -> &'static Mutex<OutputFormatSelection> {
    OUTPUT_FORMAT_SELECTION.get_or_init(|| Mutex::new(OutputFormatSelection::default()))
}

fn duplicate_flags_cell() -> &'static Mutex<Vec<String>> {
    DUPLICATE_FLAGS.get_or_init(|| Mutex::new(Vec::new()))
}

fn push_duplicate_flag(flag: &str) {
    if let Ok(mut flags) = duplicate_flags_cell().lock() {
        flags.push(flag.to_string());
    }
}

fn take_duplicate_flags() -> Vec<String> {
    duplicate_flags_cell()
        .lock()
        .map(|mut flags| std::mem::take(&mut *flags))
        .unwrap_or_default()
}

fn set_current_output_format_selection(selection: &OutputFormatSelection) {
    *output_format_selection_cell()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = selection.clone();
}

fn current_output_format_selection() -> OutputFormatSelection {
    output_format_selection_cell()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn cli_has_output_format_flag(args: &[String]) -> bool {
    args.iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == "--output-format" || arg.starts_with("--output-format="))
}

fn raw_args_request_json_output(args: &[String]) -> bool {
    let mut values = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            break;
        }
        if arg == "--output-format" {
            if let Some(value) = args.get(index + 1) {
                values.push(value.as_str());
            }
            index += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--output-format=") {
            values.push(value);
        }
        index += 1;
    }
    if let Some(value) = values.last() {
        let value = value.trim();
        return !value.eq_ignore_ascii_case("text");
    }
    env::var("CLAW_OUTPUT_FORMAT").ok().is_some_and(|value| {
        let value = value.trim();
        !value.is_empty() && !value.eq_ignore_ascii_case("text")
    })
}

fn output_format_selection_from_env() -> Result<OutputFormatSelection, String> {
    match env::var("CLAW_OUTPUT_FORMAT") {
        Ok(raw) if !raw.trim().is_empty() => Ok(OutputFormatSelection {
            format: CliOutputFormat::parse(&raw)?,
            source: OutputFormatSource::Env,
            raw: Some(raw),
            overridden: Vec::new(),
        }),
        _ => Ok(OutputFormatSelection::default()),
    }
}

fn apply_output_format_flag(
    selection: &mut OutputFormatSelection,
    value: &str,
) -> Result<CliOutputFormat, String> {
    let parsed = CliOutputFormat::parse(value)?;
    if selection.source == OutputFormatSource::Flag {
        let previous = selection
            .raw
            .clone()
            .unwrap_or_else(|| selection.format.as_str().to_string());
        eprintln!("warning: --output-format specified multiple times; using last value '{value}'");
        selection.overridden.push(previous);
    }
    selection.format = parsed;
    selection.source = OutputFormatSource::Flag;
    selection.raw = Some(value.to_string());
    set_current_output_format_selection(selection);
    Ok(parsed)
}
impl CliOutputFormat {
    fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            value if value.eq_ignore_ascii_case("text") => Ok(Self::Text),
            value if value.eq_ignore_ascii_case("json") => Ok(Self::Json),
            other => Err(format!(
                "invalid_output_format: unsupported value for --output-format: {other}\nExpected: text, json\nHint: Use --output-format text or --output-format json."
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Json => "json",
        }
    }
}

fn parse_local_help_action(
    rest: &[String],
    output_format: CliOutputFormat,
) -> Option<Result<CliAction, String>> {
    if rest.is_empty() {
        return None;
    }
    if !rest.iter().any(|a| is_help_flag(a)) {
        return None;
    }

    let topic = match rest[0].as_str() {
        "status" => LocalHelpTopic::Status,
        "sandbox" => LocalHelpTopic::Sandbox,
        "doctor" => LocalHelpTopic::Doctor,
        "acp" => LocalHelpTopic::Acp,
        "init" => LocalHelpTopic::Init,
        "setup" => LocalHelpTopic::Setup,
        "state" => LocalHelpTopic::State,
        "export" => LocalHelpTopic::Export,
        "version" => LocalHelpTopic::Version,
        "system-prompt" => LocalHelpTopic::SystemPrompt,
        "dump-manifests" => LocalHelpTopic::DumpManifests,
        "bootstrap-plan" => LocalHelpTopic::BootstrapPlan,
        "resume" | "--resume" => LocalHelpTopic::Resume,
        "session" => LocalHelpTopic::Session,
        "compact" => LocalHelpTopic::Compact,
        "model" | "models" => LocalHelpTopic::Model,
        "settings" => LocalHelpTopic::Settings,
        _ => return None,
    };
    let has_non_help = rest[1..].iter().any(|a| !is_help_flag(a));
    if has_non_help {
        return None;
    }
    Some(Ok(CliAction::HelpTopic {
        topic,
        output_format,
    }))
}

fn is_help_flag(value: &str) -> bool {
    matches!(value, "--help" | "-h")
}

fn parse_single_word_command_alias(
    rest: &[String],
    model: &str,
    // #148: raw --model flag input for status provenance. None = no flag.
    model_flag_raw: Option<&str>,
    permission_mode_override: Option<PermissionMode>,
    output_format: CliOutputFormat,
    allowed_tools: Option<AllowedToolSet>,
) -> Option<Result<CliAction, String>> {
    if rest.is_empty() {
        return None;
    }

    // Diagnostic verbs (help, version, status, sandbox, doctor, state) accept only the verb itself
    // or --help / -h as a suffix. Any other suffix args are unrecognized.
    let verb = &rest[0];
    let is_diagnostic = matches!(
        verb.as_str(),
        "help" | "version" | "status" | "sandbox" | "doctor" | "setup" | "state"
    );

    if is_diagnostic && rest.len() > 1 {
        // Diagnostic verb with trailing args: reject unrecognized suffix
        let all_extra_are_help = rest[1..].iter().all(|a| is_help_flag(a));
        if all_extra_are_help {
            // "doctor --help -h" is valid, routed to parse_local_help_action() instead
            return None;
        }
        // #720: `claw help <topic>` — when the verb is "help" and exactly one
        // non-flag argument follows, try to route to the topic's handler.
        if verb == "help" && rest.len() == 2 {
            let topic_name = rest[1].as_str();
            let topic = match topic_name {
                "status" => Some(LocalHelpTopic::Status),
                "sandbox" => Some(LocalHelpTopic::Sandbox),
                "doctor" => Some(LocalHelpTopic::Doctor),
                "acp" => Some(LocalHelpTopic::Acp),
                "init" => Some(LocalHelpTopic::Init),
                "setup" => Some(LocalHelpTopic::Setup),
                "state" => Some(LocalHelpTopic::State),
                "export" => Some(LocalHelpTopic::Export),
                "version" => Some(LocalHelpTopic::Version),
                "system-prompt" => Some(LocalHelpTopic::SystemPrompt),
                "dump-manifests" => Some(LocalHelpTopic::DumpManifests),
                "bootstrap-plan" => Some(LocalHelpTopic::BootstrapPlan),
                "resume" => Some(LocalHelpTopic::Resume),
                "session" => Some(LocalHelpTopic::Session),
                "compact" => Some(LocalHelpTopic::Compact),
                "agents" | "agent" => Some(LocalHelpTopic::Agents),
                "skills" | "skill" => Some(LocalHelpTopic::Skills),
                "plugins" | "plugin" | "marketplace" => Some(LocalHelpTopic::Plugins),
                "mcp" => Some(LocalHelpTopic::Mcp),
                "config" => Some(LocalHelpTopic::Config),
                "model" | "models" => Some(LocalHelpTopic::Model),
                "settings" => Some(LocalHelpTopic::Settings),
                "diff" => Some(LocalHelpTopic::Diff),
                _ => None,
            };
            if let Some(t) = topic {
                return Some(Ok(CliAction::HelpTopic {
                    topic: t,
                    output_format,
                }));
            }
            // Unknown topic: fall through to generic help.
            return Some(Ok(CliAction::Help { output_format }));
        }
        // Unrecognized suffix like "--json"
        let mut msg = format!(
            "unrecognized argument `{}` for subcommand `{}`",
            rest[1], verb
        );
        // #152: common mistake — users type `--json` expecting JSON output.
        // Hint at the correct flag so they don't have to re-read --help.
        if rest[1] == "--json" {
            msg.push_str("\nDid you mean `--output-format json`?");
        } else {
            // #752: generic fallback hint so cli_parse errors always have non-null hint
            msg.push_str(&format!("\nRun `claw {} --help` for usage.", verb));
        }
        return Some(Err(msg));
    }

    // #720: `claw help <topic>` — when `help` is the verb and a topic follows,
    // try to route to the topic's help handler instead of erroring.
    if rest.len() == 2 && rest[0] == "help" {
        let topic_name = rest[1].as_str();
        let topic = match topic_name {
            "status" => Some(LocalHelpTopic::Status),
            "sandbox" => Some(LocalHelpTopic::Sandbox),
            "doctor" => Some(LocalHelpTopic::Doctor),
            "acp" => Some(LocalHelpTopic::Acp),
            "init" => Some(LocalHelpTopic::Init),
            "setup" => Some(LocalHelpTopic::Setup),
            "state" => Some(LocalHelpTopic::State),
            "export" => Some(LocalHelpTopic::Export),
            "version" => Some(LocalHelpTopic::Version),
            "system-prompt" => Some(LocalHelpTopic::SystemPrompt),
            "dump-manifests" => Some(LocalHelpTopic::DumpManifests),
            "bootstrap-plan" => Some(LocalHelpTopic::BootstrapPlan),
            "resume" => Some(LocalHelpTopic::Resume),
            "session" => Some(LocalHelpTopic::Session),
            "compact" => Some(LocalHelpTopic::Compact),
            "agents" | "agent" => Some(LocalHelpTopic::Agents),
            "skills" | "skill" => Some(LocalHelpTopic::Skills),
            "plugins" | "plugin" | "marketplace" => Some(LocalHelpTopic::Plugins),
            "mcp" => Some(LocalHelpTopic::Mcp),
            "config" => Some(LocalHelpTopic::Config),
            "model" | "models" => Some(LocalHelpTopic::Model),
            "settings" => Some(LocalHelpTopic::Settings),
            "diff" => Some(LocalHelpTopic::Diff),
            _ => None,
        };
        if let Some(t) = topic {
            return Some(Ok(CliAction::HelpTopic {
                topic: t,
                output_format,
            }));
        }
        // Unknown topic falls through to the generic help action.
        return Some(Ok(CliAction::Help { output_format }));
    }

    // #453: fire guard for multi-word CLI subcommands too (claw cost list, claw model list, etc.)
    // For slash commands that are commonly used as prompts (explain, cost, tokens, etc.),
    // only fire the guard when there's exactly one token.
    if rest.is_empty() {
        return None;
    }
    // Known CLI subcommands that don't accept additional arguments
    const CLI_SUBCOMMANDS: &[&str] = &[
        "help", "version", "status", "sandbox", "doctor", "state", "config", "diff",
    ];
    if rest.len() > 1 && !CLI_SUBCOMMANDS.contains(&rest[0].as_str()) {
        return None;
    }

    match rest[0].as_str() {
        "help" => Some(Ok(CliAction::Help { output_format })),
        "version" => Some(Ok(CliAction::Version { output_format })),
        "status" => Some(Ok(CliAction::Status {
            model: model.to_string(),
            model_flag_raw: model_flag_raw.map(str::to_string), // #148
            permission_mode: permission_mode_override
                .map(PermissionModeProvenance::from_flag)
                .unwrap_or_else(permission_mode_provenance_for_current_dir),
            output_format,
            allowed_tools,
        })),
        "sandbox" => Some(Ok(CliAction::Sandbox { output_format })),
        "doctor" => Some(Ok(CliAction::Doctor {
            output_format,
            permission_mode: permission_mode_override
                .map(PermissionModeProvenance::from_flag)
                .unwrap_or_else(permission_mode_provenance_for_current_dir),
        })),
        "setup" => Some(Ok(CliAction::Setup { output_format })),
        "state" => Some(Ok(CliAction::State { output_format })),
        // #146/#808: let `config`, `settings` and `diff` fall through to
        // parse_subcommand where they are wired as pure-local introspection,
        // instead of producing the "is a slash command" guidance (`/settings`
        // is also a REPL alias of `/config`). Zero-arg cases reach
        // parse_subcommand too via this None.
        "config" | "settings" | "diff" => None,
        other => bare_slash_command_guidance(other).map(Err),
    }
}

fn bare_slash_command_guidance(command_name: &str) -> Option<String> {
    if matches!(
        command_name,
        "dump-manifests"
            | "bootstrap-plan"
            | "agents"
            | "mcp"
            | "plugin"
            | "plugins"
            | "marketplace"
            | "skills"
            | "system-prompt"
            | "init"
            | "prompt"
            | "export"
    ) {
        return None;
    }
    let slash_command = slash_command_specs()
        .iter()
        // #772: check both spec.name and spec.aliases for command-line invocations
        .find(|spec| spec.name == command_name || spec.aliases.contains(&command_name))?;
    let canonical_name = slash_command.name;
    // #745: newline before remediation text so split_error_hint populates hint field
    let guidance = if slash_command.resume_supported {
        format!(
            "`claw {command_name}` is a slash command.\nUse `claw --resume SESSION.jsonl /{canonical_name}` or start `claw` and run `/{canonical_name}`."
        )
    } else {
        format!(
            "`claw {command_name}` is a slash command.\nStart `claw` and run `/{canonical_name}` inside the REPL."
        )
    };
    // #772: help text still mentions the alias, but the remediation shows canonical form
    Some(guidance)
}

fn compact_interactive_only_error() -> String {
    // #749: newline before remediation so split_error_hint populates hint field
    "interactive_only: `claw compact` is an interactive/session command.\nStart `claw` and run `/compact`, or use `claw --resume SESSION.jsonl /compact` to compact an existing session."
        .to_string()
}

fn removed_auth_surface_error(command_name: &str) -> String {
    // #765: two-line format so split_error_hint() extracts hint into JSON envelope
    format!(
        "`claw {command_name}` has been removed.\nSet ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN instead."
    )
}

fn unexpected_diff_args_error(extra: &[String]) -> String {
    format!(
        "unexpected extra arguments after `claw diff`: {}\nUsage: claw diff",
        extra.join(" ")
    )
}

fn parse_acp_args(args: &[String], output_format: CliOutputFormat) -> Result<CliAction, String> {
    match args {
        [] => Ok(CliAction::Acp { output_format }),
        _ => Err(String::from(
            "unsupported_acp_invocation: unsupported ACP invocation.\nUse `claw acp` for its status or `claw acp serve` to run the agent for an editor; other ACP subcommands are unsupported.",
        )),
    }
}

fn try_resolve_bare_skill_prompt(cwd: &Path, trimmed: &str) -> Option<String> {
    let bare_first_token = trimmed.split_whitespace().next().unwrap_or_default();
    let looks_like_skill_name = !bare_first_token.is_empty()
        && !bare_first_token.starts_with('/')
        && bare_first_token
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_');
    if !looks_like_skill_name {
        return None;
    }
    match resolve_skill_invocation(cwd, Some(trimmed)) {
        Ok(SkillSlashDispatch::Invoke(prompt)) => Some(prompt),
        _ => None,
    }
}

fn join_optional_args(args: &[String]) -> Option<String> {
    let joined = args.join(" ");
    let trimmed = joined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
fn parse_direct_slash_cli_action(
    rest: &[String],
    model: String,
    output_format: CliOutputFormat,
    allowed_tools: Option<AllowedToolSet>,
    permission_mode: PermissionModeProvenance,
    compact: bool,
    base_commit: Option<String>,
    reasoning_effort: Option<String>,
    allow_broad_cwd: bool,
) -> Result<CliAction, String> {
    let raw = rest.join(" ");
    match SlashCommand::parse(&raw) {
        Ok(Some(SlashCommand::Help)) => Ok(CliAction::Help { output_format }),
        Ok(Some(SlashCommand::Status)) => Ok(CliAction::Status {
            model,
            model_flag_raw: None,
            permission_mode,
            output_format,
            allowed_tools,
        }),
        Ok(Some(SlashCommand::Sandbox)) => Ok(CliAction::Sandbox { output_format }),
        Ok(Some(SlashCommand::Diff { .. })) => Ok(CliAction::Diff { output_format }),
        Ok(Some(SlashCommand::Version)) => Ok(CliAction::Version { output_format }),
        Ok(Some(SlashCommand::Doctor)) => Ok(CliAction::Doctor {
            output_format,
            permission_mode,
        }),
        Ok(Some(SlashCommand::Agents { args })) => Ok(CliAction::Agents {
            args,
            output_format,
        }),
        Ok(Some(SlashCommand::Mcp { action, target })) => Ok(CliAction::Mcp {
            args: match (action, target) {
                (None, None) => None,
                (Some(action), None) => Some(action),
                (Some(action), Some(target)) => Some(format!("{action} {target}")),
                (None, Some(target)) => Some(target),
            },
            output_format,
        }),
        Ok(Some(SlashCommand::Skills { args })) => {
            match classify_skills_slash_command(args.as_deref()) {
                SkillSlashDispatch::Invoke(prompt) => Ok(CliAction::Prompt {
                    prompt,
                    model,
                    output_format,
                    allowed_tools,
                    permission_mode: permission_mode.mode,
                    compact,
                    base_commit,
                    reasoning_effort: reasoning_effort.clone(),
                    allow_broad_cwd,
                }),
                SkillSlashDispatch::Local => Ok(CliAction::Skills {
                    args,
                    output_format,
                }),
            }
        }
        Ok(Some(SlashCommand::Unknown(name))) => {
            // #828: /approve and /deny are valid REPL-only slash commands that
            // are not SlashCommand enum variants (they require an active tool
            // call in the REPL to be meaningful). Emit interactive_only so
            // machine consumers see the correct error_kind instead of
            // unknown_slash_command.
            if matches!(name.as_str(), "approve" | "yes" | "y" | "deny" | "no" | "n") {
                Err(format!(
                    "interactive_only: /{name} requires an active tool call in the REPL.\nStart `claw` and use /{name} to approve or deny a pending tool execution."
                ))
            } else {
                Err(format_unknown_direct_slash_command(&name))
            }
        }
        Ok(Some(command)) => Err({
            let _ = command;
            let command_name = &rest[0];
            // #829: only suggest --resume when the command is actually
            // resume-safe. Non-resume-safe commands (e.g. /commit, /pr)
            // previously suggested --resume, which just re-triggered
            // interactive_only on a second invocation.
            let bare_name = command_name.trim_start_matches('/');
            let is_resume_safe = commands::resume_supported_slash_commands()
                .iter()
                .any(|spec| spec.name == bare_name);
            if is_resume_safe {
                format!(
                    // #738: newline before remediation so split_error_hint populates hint field
                    "interactive_only: slash command {command_name} requires a live session.\nStart `claw` and run it there, or use `claw --resume SESSION.jsonl {command_name}` / `claw --resume {latest} {command_name}`.",
                    latest = LATEST_SESSION_REFERENCE,
                )
            } else {
                format!(
                    "interactive_only: slash command {command_name} requires a live REPL session.\nStart `claw` and run it there."
                )
            }
        }),
        Ok(None) => Err(format!("unknown subcommand: {}", rest[0])),
        Err(error) => Err(error.to_string()),
    }
}

fn format_unknown_option(option: &str) -> String {
    if option == "--" {
        return "end_of_flags: `--` terminates flag parsing. Pass literal prompt text after it, for example `claw -- \"-literal prompt\"`.\nRun `claw --help` for usage.".to_string();
    }
    let mut message = format!("unknown option: {option}");
    if let Some(suggestion) = suggest_closest_term(option, CLI_OPTION_SUGGESTIONS) {
        message.push_str("\nDid you mean ");
        message.push_str(suggestion);
        message.push('?');
    }
    message.push_str("\nRun `claw --help` for usage.");
    message
}

fn format_unknown_direct_slash_command(name: &str) -> String {
    // #827: prefix with classifier-friendly token so classify_error_kind
    // returns "unknown_slash_command" instead of the opaque fallback.
    let mut message =
        format!("unknown_slash_command: unknown slash command outside the REPL: /{name}");
    if let Some(suggestions) = render_suggestion_line("Did you mean", &suggest_slash_commands(name))
    {
        message.push('\n');
        message.push_str(&suggestions);
    }
    if let Some(note) = omc_compatibility_note_for_unknown_slash_command(name) {
        message.push('\n');
        message.push_str(note);
    }
    message.push_str("\nRun `claw --help` for CLI usage, or start `claw` and use /help.");
    message
}

fn format_unknown_slash_command(name: &str) -> String {
    // #827: prefix with classifier-friendly token so classify_error_kind
    // can return "unknown_slash_command" instead of the opaque fallback.
    let mut message = format!("unknown_slash_command: Unknown slash command: /{name}");
    if let Some(suggestions) = render_suggestion_line("Did you mean", &suggest_slash_commands(name))
    {
        message.push('\n');
        message.push_str(&suggestions);
    }
    if let Some(note) = omc_compatibility_note_for_unknown_slash_command(name) {
        message.push('\n');
        message.push_str(note);
    }
    message.push_str("\n  Help             /help lists available slash commands");
    message
}

fn omc_compatibility_note_for_unknown_slash_command(name: &str) -> Option<&'static str> {
    name.starts_with("oh-my-claudecode:")
        .then_some(
            "Compatibility note: `/oh-my-claudecode:*` is a Claude Code/OMC plugin command. `claw` does not yet load plugin slash commands, Claude statusline stdin, or OMC session hooks.",
        )
}

fn render_suggestion_line(label: &str, suggestions: &[String]) -> Option<String> {
    (!suggestions.is_empty()).then(|| format!("  {label:<16} {}", suggestions.join(", "),))
}

fn suggest_slash_commands(input: &str) -> Vec<String> {
    let mut candidates = slash_command_specs()
        .iter()
        .flat_map(|spec| {
            std::iter::once(spec.name)
                .chain(spec.aliases.iter().copied())
                .map(|name| format!("/{name}"))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    candidates.sort();
    candidates.dedup();
    let candidate_refs = candidates.iter().map(String::as_str).collect::<Vec<_>>();
    ranked_suggestions(input.trim_start_matches('/'), &candidate_refs)
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn suggest_closest_term<'a>(input: &str, candidates: &'a [&'a str]) -> Option<&'a str> {
    ranked_suggestions(input, candidates).into_iter().next()
}

fn suggest_similar_subcommand(input: &str) -> Option<Vec<String>> {
    const KNOWN_SUBCOMMANDS: &[&str] = &[
        "help",
        "version",
        "status",
        "sandbox",
        "doctor",
        "setup",
        "state",
        "dump-manifests",
        "bootstrap-plan",
        "agents",
        "mcp",
        "skills",
        "system-prompt",
        "acp",
        "init",
        "export",
        "prompt",
        "list",
    ];

    let normalized_input = input.to_ascii_lowercase();
    let mut ranked = KNOWN_SUBCOMMANDS
        .iter()
        .filter_map(|candidate| {
            let normalized_candidate = candidate.to_ascii_lowercase();
            let distance = levenshtein_distance(&normalized_input, &normalized_candidate);
            let prefix_match = common_prefix_len(&normalized_input, &normalized_candidate) >= 4;
            let substring_match = normalized_candidate.contains(&normalized_input)
                || normalized_input.contains(&normalized_candidate);
            ((distance <= 2) || prefix_match || substring_match).then_some((distance, *candidate))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| left.cmp(right).then_with(|| left.1.cmp(right.1)));
    ranked.dedup_by(|left, right| left.1 == right.1);
    let suggestions = ranked
        .into_iter()
        .map(|(_, candidate)| candidate.to_string())
        .take(3)
        .collect::<Vec<_>>();
    (!suggestions.is_empty()).then_some(suggestions)
}

fn is_known_top_level_subcommand(value: &str) -> bool {
    matches!(
        value,
        "help"
            | "version"
            | "status"
            | "sandbox"
            | "doctor"
            | "state"
            | "dump-manifests"
            | "bootstrap-plan"
            | "agents"
            | "agent"
            | "mcp"
            | "skills"
            | "skill"
            | "plugins"
            | "plugin"
            | "marketplace"
            | "system-prompt"
            | "acp"
            | "init"
            | "export"
            | "prompt"
            | "resume"
            | "session"
            | "compact"
            | "config"
            | "model"
            | "models"
            | "settings"
            | "diff"
    )
}

fn common_prefix_len(left: &str, right: &str) -> usize {
    left.chars()
        .zip(right.chars())
        .take_while(|(l, r)| l == r)
        .count()
}

fn looks_like_subcommand_typo(input: &str) -> bool {
    !input.is_empty()
        && input
            .chars()
            .all(|ch| ch.is_ascii_alphabetic() || ch == '-')
}

fn ranked_suggestions<'a>(input: &str, candidates: &'a [&'a str]) -> Vec<&'a str> {
    let normalized_input = input.trim_start_matches('/').to_ascii_lowercase();
    let mut ranked = candidates
        .iter()
        .filter_map(|candidate| {
            let normalized_candidate = candidate.trim_start_matches('/').to_ascii_lowercase();
            let distance = levenshtein_distance(&normalized_input, &normalized_candidate);
            let prefix_bonus = usize::from(
                !(normalized_candidate.starts_with(&normalized_input)
                    || normalized_input.starts_with(&normalized_candidate)),
            );
            let score = distance + prefix_bonus;
            (score <= 4).then_some((score, *candidate))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| left.cmp(right).then_with(|| left.1.cmp(right.1)));
    ranked
        .into_iter()
        .map(|(_, candidate)| candidate)
        .take(3)
        .collect()
}

fn levenshtein_distance(left: &str, right: &str) -> usize {
    if left.is_empty() {
        return right.chars().count();
    }
    if right.is_empty() {
        return left.chars().count();
    }

    let right_chars = right.chars().collect::<Vec<_>>();
    let mut previous = (0..=right_chars.len()).collect::<Vec<_>>();
    let mut current = vec![0; right_chars.len() + 1];

    for (left_index, left_char) in left.chars().enumerate() {
        current[0] = left_index + 1;
        for (right_index, right_char) in right_chars.iter().enumerate() {
            let substitution_cost = usize::from(left_char != *right_char);
            current[right_index + 1] = (previous[right_index + 1] + 1)
                .min(current[right_index] + 1)
                .min(previous[right_index] + substitution_cost);
        }
        previous.clone_from(&current);
    }

    previous[right_chars.len()]
}

fn resolve_model_alias(model: &str) -> &str {
    match model {
        "opus" => "anthropic/claude-opus-4-7",
        "sonnet" => "anthropic/claude-sonnet-4-6",
        "haiku" => "anthropic/claude-haiku-4-5-20251213",
        _ => model,
    }
}

/// Resolve a model name through user-defined config aliases first, then fall
/// back to the built-in alias table. This is the entry point used wherever a
/// user-supplied model string is about to be dispatched to a provider.
fn resolve_model_alias_with_config(model: &str) -> String {
    let trimmed = model.trim();
    if let Some(resolved) = config_alias_for_current_dir(trimmed) {
        return resolve_model_alias(&resolved).to_string();
    }
    resolve_model_alias(trimmed).to_string()
}

/// Validate model syntax at parse time.
/// Accepts: known aliases (opus, sonnet, haiku) or provider/model pattern.
/// Rejects: empty, whitespace-only, strings with spaces, or invalid chars.
fn validate_model_syntax(model: &str) -> Result<(), String> {
    let trimmed = model.trim();
    // Ollama models use names like "qwen3:8b" that don't match provider/model
    // syntax. Skip strict validation when OLLAMA_HOST is configured.
    if std::env::var_os("OLLAMA_HOST").is_some() {
        if trimmed.is_empty() {
            return Err("invalid model syntax: model string cannot be empty.\nUsage: --model <model-name>  e.g. --model qwen3:8b".to_string());
        }
        return Ok(());
    }
    if trimmed.is_empty() {
        return Err("invalid model syntax: model string cannot be empty.\nUsage: --model <provider/model>  e.g. --model anthropic/claude-opus-4-7".to_string());
    }
    // Check for spaces (malformed)
    if trimmed.contains(' ') {
        return Err(format!(
            "invalid model syntax: '{}' contains spaces.\nUse provider/model format (e.g., anthropic/claude-opus-4-7) or a known alias.",
            trimmed
        ));
    }
    if is_bare_provider_model(trimmed) {
        return Ok(());
    }
    if is_local_openai_model_syntax(trimmed) {
        return Ok(());
    }
    // Check provider/model format: provider_id/model_id
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        // #154: hint if the model looks like it belongs to a different provider
        let mut err_msg = format!(
            "invalid model syntax: '{}'.\nExpected provider/model (e.g., anthropic/claude-opus-4-7)",
            trimmed
        );
        if trimmed.starts_with("gpt-") || trimmed.starts_with("gpt_") {
            err_msg.push_str("\nDid you mean `openai/");
            err_msg.push_str(trimmed);
            err_msg.push_str("`? (Requires OPENAI_API_KEY env var)");
        } else if trimmed.starts_with("qwen") && trimmed.contains(':') {
            err_msg.push_str("\nFor a local Ollama model, set `OPENAI_BASE_URL=http://127.0.0.1:11434/v1` before using tagged names like `");
            err_msg.push_str(trimmed);
            err_msg.push_str("`.");
        } else if trimmed.starts_with("qwen") {
            err_msg.push_str("\nDid you mean `qwen/");
            err_msg.push_str(trimmed);
            err_msg.push_str("`? (Requires DASHSCOPE_API_KEY env var)");
        } else if trimmed.starts_with("grok") {
            err_msg.push_str("\nDid you mean `xai/");
            err_msg.push_str(trimmed);
            err_msg.push_str("`? (Requires XAI_API_KEY env var)");
        }
        return Err(err_msg);
    }
    Ok(())
}

fn is_bare_provider_model(model: &str) -> bool {
    model.starts_with("claude-")
        || model.starts_with("gpt-")
        // `zai/glm-4.6`, `openrouter/vendor/model`, or a bare `glm-4.6`
        // while ZAI_API_KEY is set.
        || api::hosted_openai_provider_for_model(model).is_some()
}

/// Where `/login`'s local server choice points by default: llama.cpp's
/// `llama-server`.
pub(crate) const DEFAULT_LOCAL_BASE_URL: &str = "http://127.0.0.1:8080/v1";

fn is_local_openai_model_syntax(model: &str) -> bool {
    if let Some(rest) = model.strip_prefix("local/") {
        return !rest.is_empty() && rest.split('/').all(|segment| !segment.is_empty());
    }
    std::env::var_os("OPENAI_BASE_URL").is_some() && (model.contains(':') || model.contains('.'))
}

fn config_alias_for_current_dir(alias: &str) -> Option<String> {
    if alias.is_empty() {
        return None;
    }
    let cwd = env::current_dir().ok()?;
    let loader = ConfigLoader::default_for(&cwd);
    let config = loader.load().ok()?;
    config.aliases().get(alias).cloned()
}

fn normalize_allowed_tools(values: &[String]) -> Result<Option<AllowedToolSet>, String> {
    if values.is_empty() {
        return Ok(None);
    }
    current_tool_registry()?.normalize_allowed_tools(values)
}

fn allowed_tools_missing_error() -> String {
    "missing_argument: --allowedTools requires a tool list before subcommands or flags.\nUsage: --allowedTools <tool-name>[,<tool-name>...]  e.g. --allowedTools read,glob".to_string()
}

fn compact_missing_argument_error() -> String {
    "missing_argument: --compact requires prompt text, piped stdin, or a subcommand. argument: prompt or subcommand\nUsage: claw --compact <prompt>  or  echo '<prompt>' | claw --compact"
        .to_string()
}

fn allowed_tool_aliases_json(registry: &GlobalToolRegistry) -> Value {
    Value::Object(
        registry
            .allowed_tool_aliases()
            .into_iter()
            .map(|(alias, canonical)| (alias, Value::String(canonical)))
            .collect(),
    )
}

fn current_tool_registry() -> Result<GlobalToolRegistry, String> {
    let cwd = env::current_dir().map_err(|error| error.to_string())?;
    let loader = ConfigLoader::default_for(&cwd);
    let runtime_config = loader.load().map_err(|error| error.to_string())?;
    let state = build_runtime_plugin_state_with_loader(&cwd, &loader, &runtime_config)
        .map_err(|error| error.to_string())?;
    let registry = state.tool_registry.clone();
    if let Some(mcp_state) = state.mcp_state {
        mcp_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shutdown()
            .map_err(|error| error.to_string())?;
    }
    Ok(registry)
}

fn parse_permission_mode_arg(value: &str) -> Result<PermissionMode, String> {
    normalize_permission_mode(value)
        .ok_or_else(|| {
            format!(
                "invalid_permission_mode: unsupported permission mode '{value}'.\nUsage: --permission-mode read-only|workspace-write|danger-full-access"
            )
        })
        .map(permission_mode_from_label)
}

/// Claude Code's name for a permission mode, with what it does:
/// plan (read-only), auto (the default: asks only before destructive
/// actions), bypass (never asks, unless `bashApproval` keeps some questions:
/// `still_asks`).
fn permission_mode_title(label: &str, still_asks: bool) -> &'static str {
    match label {
        "read-only" => "plan - read-only, tools cannot change anything",
        "workspace-write" => "auto - asks only before destructive actions",
        "danger-full-access" if still_asks => "bypass - asks only before destructive commands",
        "danger-full-access" => "bypass - never asks",
        _ => "unknown",
    }
}

/// Whether `permissions.bashApproval` has risky commands ask in every mode.
fn risky_commands_always_ask() -> bool {
    env::current_dir()
        .ok()
        .and_then(|cwd| ConfigLoader::default_for(&cwd).load().ok())
        .is_some_and(|config| config.permission_rules().risky_bash_asks_in_every_mode())
}

fn permission_mode_from_label(mode: &str) -> PermissionMode {
    match mode {
        "read-only" => PermissionMode::ReadOnly,
        "workspace-write" => PermissionMode::WorkspaceWrite,
        "danger-full-access" => PermissionMode::DangerFullAccess,
        other => panic!("unsupported permission mode label: {other}"),
    }
}

fn permission_mode_from_resolved(mode: ResolvedPermissionMode) -> PermissionMode {
    match mode {
        ResolvedPermissionMode::ReadOnly => PermissionMode::ReadOnly,
        ResolvedPermissionMode::WorkspaceWrite => PermissionMode::WorkspaceWrite,
        ResolvedPermissionMode::DangerFullAccess => PermissionMode::DangerFullAccess,
    }
}

fn default_permission_mode() -> PermissionMode {
    permission_mode_provenance_for_current_dir().mode
}

fn permission_mode_provenance_for_current_dir() -> PermissionModeProvenance {
    if let Some(mode) = env::var("RUSTY_CLAUDE_PERMISSION_MODE")
        .ok()
        .as_deref()
        .and_then(normalize_permission_mode)
        .map(permission_mode_from_label)
    {
        return PermissionModeProvenance {
            mode,
            source: PermissionModeSource::Env,
            env_var: Some("RUSTY_CLAUDE_PERMISSION_MODE"),
        };
    }

    if let Some(mode) = config_permission_mode_for_current_dir() {
        return PermissionModeProvenance {
            mode,
            source: PermissionModeSource::Config,
            env_var: None,
        };
    }

    PermissionModeProvenance::default_fallback()
}

fn config_permission_mode_for_current_dir() -> Option<PermissionMode> {
    let cwd = env::current_dir().ok()?;
    let loader = ConfigLoader::default_for(&cwd);
    loader
        .load()
        .ok()?
        .permission_mode()
        .map(permission_mode_from_resolved)
}

fn config_model_for_current_dir() -> Option<String> {
    let cwd = env::current_dir().ok()?;
    let loader = ConfigLoader::default_for(&cwd);
    loader.load().ok()?.model().map(ToOwned::to_owned)
}

fn resolve_repl_model(cli_model: String) -> Result<String, String> {
    Ok(ModelProvenance::from_env_or_config_or_default(&cli_model)?.resolved)
}

fn print_model_validation_warning_status(
    error: &str,
    usage: StatusUsage,
    permission_mode: &str,
    context: &StatusContext,
    allowed_tools: Option<&AllowedToolSet>,
) -> Result<(), Box<dyn std::error::Error>> {
    let kind = classify_error_kind(error);
    let (short_reason, inline_hint) = split_error_hint(error);
    let hint = inline_hint.or_else(|| fallback_hint_for_error_kind(kind).map(String::from));
    let format_selection = current_output_format_selection();
    let mut value = status_json_value(
        None,
        usage,
        permission_mode,
        context,
        None,
        None,
        allowed_tools,
        Some(&format_selection),
    );
    let object = value
        .as_object_mut()
        .expect("status_json_value should render an object");
    object.insert("status".to_string(), serde_json::json!("warn"));
    object.insert("error_kind".to_string(), serde_json::json!(kind));
    object.insert(
        "model_validation_error".to_string(),
        serde_json::json!(short_reason),
    );
    object.insert(
        "model_validation_error_kind".to_string(),
        serde_json::json!(kind),
    );
    object.insert("model_validation_hint".to_string(), serde_json::json!(hint));
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

fn provider_label(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Xai => "xai",
        ProviderKind::OpenAi => "openai",
    }
}

fn format_connected_line(model: &str) -> String {
    let provider = provider_label(detect_provider_kind(model));
    format!("Connected: {model} via {provider}")
}

fn filter_tool_specs(
    tool_registry: &GlobalToolRegistry,
    allowed_tools: Option<&AllowedToolSet>,
) -> Vec<ToolDefinition> {
    let mut definitions = tool_registry.definitions(allowed_tools);
    // Tools turned off with `permissions.deniedTools` are refused anyway;
    // hiding them keeps the model from trying.
    let denied = config_denied_tools_for_current_dir();
    if !denied.is_empty() {
        definitions.retain(|tool| {
            !denied
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&tool.name))
        });
    }
    definitions
}

fn config_denied_tools_for_current_dir() -> Vec<String> {
    let Ok(cwd) = env::current_dir() else {
        return Vec::new();
    };
    ConfigLoader::default_for(&cwd)
        .load()
        .map(|config| config.permission_rules().denied_tools().to_vec())
        .unwrap_or_default()
}

fn parse_system_prompt_args(
    args: &[String],
    model: String,
    output_format: CliOutputFormat,
) -> Result<CliAction, String> {
    let mut cwd = env::current_dir().map_err(|error| error.to_string())?;
    let mut date = DEFAULT_DATE.to_string();
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--cwd" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    "missing_flag_value: missing value for --cwd.\nUsage: --cwd <path>".to_string()
                })?;
                cwd = PathBuf::from(value);
                // #99: validate --cwd path exists and is a directory
                if !cwd.exists() {
                    return Err(format!(
                        "invalid_cwd: path '{value}' does not exist.\nUsage: claw system-prompt --cwd <existing-directory>"
                    ));
                }
                if !cwd.is_dir() {
                    return Err(format!(
                        "invalid_cwd: path '{value}' is not a directory.\nUsage: claw system-prompt --cwd <existing-directory>"
                    ));
                }
                index += 2;
            }
            "--date" => {
                let value = args.get(index + 1).ok_or_else(|| {
                    "missing_flag_value: missing value for --date.\nUsage: --date <YYYY-MM-DD>"
                        .to_string()
                })?;
                // #99: validate --date is a plausible date string (no newlines, reasonable length)
                if value.contains('\n') || value.contains('\r') {
                    return Err("invalid_flag_value: --date value contains invalid characters.\nUsage: --date <YYYY-MM-DD>".to_string());
                }
                if value.len() > 20 {
                    return Err(format!(
                        "invalid_flag_value: --date value is too long ({len} chars, expected YYYY-MM-DD).\nUsage: --date <YYYY-MM-DD>",
                        len = value.len()
                    ));
                }
                date.clone_from(value);
                index += 2;
            }

            other => {
                // #152: hint `--output-format json` when user types `--json`.
                // #790: use unknown_option: prefix + \n hint so classify_error_kind returns
                // unknown_option and split_error_hint extracts the remediation text.
                let hint = if other == "--json" {
                    "Did you mean `--output-format json`? Usage: claw system-prompt [--cwd <dir>] [--date <YYYY-MM-DD>] [--output-format text|json]".to_string()
                } else {
                    "Usage: claw system-prompt [--cwd <dir>] [--date <YYYY-MM-DD>] [--output-format text|json]".to_string()
                };
                return Err(format!(
                    "unknown_option: unknown system-prompt option: {other}.\n{hint}"
                ));
            }
        }
    }

    Ok(CliAction::PrintSystemPrompt {
        cwd,
        date,
        model,
        output_format,
    })
}

fn parse_export_args(args: &[String], output_format: CliOutputFormat) -> Result<CliAction, String> {
    let mut session_reference = LATEST_SESSION_REFERENCE.to_string();
    let mut output_path: Option<PathBuf> = None;
    let mut index = 0;

    while index < args.len() {
        match args[index].as_str() {
            "--session" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "missing_flag_value: missing value for --session.\nUsage: --session <session-id>".to_string())?;
                session_reference.clone_from(value);
                index += 2;
            }
            flag if flag.starts_with("--session=") => {
                session_reference = flag[10..].to_string();
                index += 1;
            }
            "--output" | "-o" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing_flag_value: missing value for {}.\nUsage: claw export [PATH] [--session SESSION] [--output PATH]", args[index]))?;
                output_path = Some(PathBuf::from(value));
                index += 2;
            }
            flag if flag.starts_with("--output=") => {
                output_path = Some(PathBuf::from(&flag[9..]));
                index += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown_option: unknown export option: {other}.\nRun `claw export --help` for usage."));
            }
            other if output_path.is_none() => {
                output_path = Some(PathBuf::from(other));
                index += 1;
            }
            other => {
                // #784: use typed prefix so classify_error_kind returns unexpected_extra_args
                return Err(format!("unexpected_extra_args: unexpected export argument: {other}.\nUsage: claw export [PATH] [--session SESSION] [--output PATH]"));
            }
        }
    }

    Ok(CliAction::Export {
        session_reference,
        output_path,
        output_format,
    })
}

fn parse_dump_manifests_args(
    args: &[String],
    output_format: CliOutputFormat,
) -> Result<CliAction, String> {
    let mut manifests_dir: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--manifests-dir" {
            let value = args
                .get(index + 1)
                .ok_or_else(|| String::from("missing_flag_value: --manifests-dir requires a path.\nUsage: claw dump-manifests --manifests-dir <path> [--output-format json]"))?;
            manifests_dir = Some(PathBuf::from(value));
            index += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--manifests-dir=") {
            if value.is_empty() {
                // #786: empty --manifests-dir= is also a missing value
                return Err(String::from("missing_flag_value: --manifests-dir requires a path.\nUsage: claw dump-manifests --manifests-dir <path> [--output-format json]"));
            }
            manifests_dir = Some(PathBuf::from(value));
            index += 1;
            continue;
        }
        return Err(format!("unknown_option: unknown dump-manifests option: {arg}.\nRun `claw dump-manifests --help` for usage."));
    }

    Ok(CliAction::DumpManifests {
        output_format,
        manifests_dir,
    })
}

/// Whether a bare `claw --resume` opens the REPL: only with a terminal to
/// type in. Parse tests (often run from a terminal) keep the one-shot form.
fn resume_opens_repl() -> bool {
    !cfg!(test) && io::stdin().is_terminal() && io::stdout().is_terminal()
}

fn parse_resume_args(
    args: &[String],
    output_format: CliOutputFormat,
    allow_broad_cwd: bool,
) -> Result<CliAction, String> {
    let (session_path, command_tokens): (PathBuf, &[String]) = match args.first() {
        None => (PathBuf::from(LATEST_SESSION_REFERENCE), &[]),
        Some(first) if looks_like_slash_command_token(first) => {
            (PathBuf::from(LATEST_SESSION_REFERENCE), args)
        }
        Some(first) => (PathBuf::from(first), &args[1..]),
    };
    let mut commands = Vec::new();
    let mut current_command = String::new();

    for token in command_tokens {
        if token.trim_start().starts_with('/') {
            if resume_command_can_absorb_token(&current_command, token) {
                current_command.push(' ');
                current_command.push_str(token);
                continue;
            }
            if !current_command.is_empty() {
                commands.push(current_command);
            }
            current_command = String::from(token.as_str());
            continue;
        }

        if current_command.is_empty() {
            // #768: typed prefix + \n hint so split_error_hint() extracts hint into JSON envelope
            return Err(format!(
                "invalid_resume_argument: `{token}` is not a slash command.\nUsage: claw --resume <session-id|latest> /<slash-command>  (e.g. /compact, /status)"
            ));
        }

        current_command.push(' ');
        current_command.push_str(token);
    }

    if !current_command.is_empty() {
        commands.push(current_command);
    }

    Ok(CliAction::ResumeSession {
        session_path,
        commands,
        output_format,
        allow_broad_cwd,
    })
}

mod doctor;
#[allow(unused_imports)]
pub use doctor::*;

mod manifests;
#[allow(unused_imports)]
pub use manifests::*;

mod resume;
#[allow(unused_imports)]
pub use resume::*;

mod workspace_status;
#[allow(unused_imports)]
pub use workspace_status::*;

#[cfg(test)]
fn format_unknown_slash_command_message(name: &str) -> String {
    let suggestions = suggest_slash_commands(name);
    let mut message = format!("unknown slash command: /{name}.");
    if !suggestions.is_empty() {
        message.push_str(" Did you mean ");
        message.push_str(&suggestions.join(", "));
        message.push('?');
    }
    if let Some(note) = omc_compatibility_note_for_unknown_slash_command(name) {
        message.push(' ');
        message.push_str(note);
    }
    message.push_str(" Use /help to list available commands.");
    message
}

mod side_questions;
#[allow(unused_imports)]
pub use side_questions::*;

mod model_reports;
#[allow(unused_imports)]
pub use model_reports::*;

mod preflight;
#[allow(unused_imports)]
pub use preflight::*;

mod resume_commands;
#[allow(unused_imports)]
pub use resume_commands::*;

mod turn_checks;
#[allow(unused_imports)]
pub use turn_checks::*;

mod repl;
#[allow(unused_imports)]
pub use repl::*;

#[derive(Debug, Clone)]
struct SessionHandle {
    id: String,
    path: PathBuf,
}

#[derive(Debug, Clone)]
struct ManagedSessionSummary {
    id: String,
    path: PathBuf,
    created_at_ms: u64,
    updated_at_ms: u64,
    modified_epoch_millis: u128,
    message_count: usize,
    parent_session_id: Option<String>,
    branch_name: Option<String>,
    lifecycle: SessionLifecycleSummary,
}

struct LiveCli {
    model: String,
    allowed_tools: Option<AllowedToolSet>,
    permission_mode: PermissionMode,
    system_prompt: Vec<String>,
    runtime: BuiltRuntime,
    session: SessionHandle,
    prompt_history: Vec<PromptHistoryEntry>,
    /// Reasoning effort applied to every turn's runtime (`/effort`).
    reasoning_effort: Option<String>,
    /// Permission mode to restore when leaving plan mode; `Some` while in it.
    plan_mode_previous: Option<PermissionMode>,
    /// Shadow-git snapshots for `/undo` and `/rewind` (opened lazily).
    snapshots: Option<runtime::GitSnapshots>,
    /// Checkpoints are taken only in the interactive REPL.
    checkpoints_enabled: bool,
    /// Why the last turn ended without an answer, when a request failed.
    turn_failure: Option<String>,
    /// Prompt of the last request that failed, for `/retry`.
    last_failed_prompt: Option<String>,
    /// Images queued by `/image`, sent with the next successful request.
    pending_attachments: Vec<ContentBlock>,
    /// The last `/btw` question and its answer.
    last_btw: Option<(String, String)>,
    /// The `/goal` claw keeps working toward, and the last one met.
    goal: Option<String>,
    last_goal_met: Option<String>,
    /// The session whose saved goal `goal` reflects (see
    /// `LiveCli::sync_goal_with_session`).
    goal_session: String,
    /// The goal runs in fresh-context rounds (`/goal --fresh`).
    goal_fresh: bool,
    /// The `/output-style` in use (none for the default).
    output_style: Option<claude_commands::OutputStyle>,
    /// The model `/advisor` set for the model to consult.
    advisor: Option<String>,
}

#[derive(Debug, Clone)]
struct PromptHistoryEntry {
    timestamp_ms: u64,
    text: String,
}

struct RuntimePluginState {
    feature_config: runtime::RuntimeFeatureConfig,
    tool_registry: GlobalToolRegistry,
    plugin_registry: PluginRegistry,
    mcp_state: Option<Arc<Mutex<RuntimeMcpState>>>,
}

mod mcp_state;
#[allow(unused_imports)]
pub use mcp_state::*;

mod live_cli;
#[allow(unused_imports)]
pub use live_cli::*;

mod sessions;
#[allow(unused_imports)]
pub use sessions::*;

mod status;
#[allow(unused_imports)]
pub use status::*;

mod help;
#[allow(unused_imports)]
pub use help::*;

mod command_reports;
#[allow(unused_imports)]
pub use command_reports::*;

mod export;
#[allow(unused_imports)]
pub use export::*;

mod runtime_build;
#[allow(unused_imports)]
pub use runtime_build::*;

mod model_routing;
#[allow(unused_imports)]
pub use model_routing::*;

mod tool_display;
#[allow(unused_imports)]
pub use tool_display::*;

mod tool_results;
#[allow(unused_imports)]
pub use tool_results::*;

fn permission_policy(
    mode: PermissionMode,
    feature_config: &runtime::RuntimeFeatureConfig,
    tool_registry: &GlobalToolRegistry,
) -> Result<PermissionPolicy, String> {
    Ok(tool_registry.permission_specs(None)?.into_iter().fold(
        PermissionPolicy::new(mode)
            .with_permission_rules(feature_config.permission_rules())
            .with_sandbox_enabled(
                feature_config
                    .sandbox()
                    .resolve_request(None, None, None, None, None)
                    .enabled,
            ),
        |policy, (name, required_permission)| {
            policy.with_tool_requirement(name, required_permission)
        },
    ))
}

fn convert_messages(messages: &[ConversationMessage]) -> Vec<InputMessage> {
    messages
        .iter()
        .filter_map(|message| {
            let role = match message.role {
                MessageRole::System | MessageRole::User | MessageRole::Tool => "user",
                MessageRole::Assistant => "assistant",
            };
            let content = message
                .blocks
                .iter()
                .map(|block| match block {
                    ContentBlock::Text { text } => InputContentBlock::Text { text: text.clone() },
                    ContentBlock::Thinking {
                        thinking,
                        signature,
                    } => {
                        // 保留 Thinking 块：OpenAI 兼容协议会把它转成 reasoning_content 字段
                        // 回传给 DeepSeek V4（避免 400 "reasoning_content must be passed back" 错误）
                        InputContentBlock::Thinking {
                            thinking: thinking.clone(),
                            signature: signature.clone(),
                        }
                    }
                    ContentBlock::ToolUse { id, name, input } => InputContentBlock::ToolUse {
                        id: id.clone(),
                        name: name.clone(),
                        input: serde_json::from_str(input)
                            .unwrap_or_else(|_| serde_json::json!({ "raw": input })),
                    },
                    ContentBlock::ToolResult {
                        tool_use_id,
                        output,
                        is_error,
                        ..
                    } => InputContentBlock::ToolResult {
                        tool_use_id: tool_use_id.clone(),
                        content: vec![ToolResultContentBlock::Text {
                            text: output.clone(),
                        }],
                        is_error: *is_error,
                    },
                    ContentBlock::Image {
                        media_type, data, ..
                    } => InputContentBlock::Image {
                        source: ImageSource::base64(media_type.clone(), data.clone()),
                    },
                })
                .collect::<Vec<_>>();
            (!content.is_empty()).then(|| InputMessage {
                role: role.to_string(),
                content,
            })
        })
        .collect()
}

#[allow(clippy::too_many_lines)]
fn print_help_to(out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "claw v{VERSION}")?;
    writeln!(out)?;
    writeln!(out, "Usage:")?;
    writeln!(
        out,
        "  claw [--model MODEL] [--allowedTools TOOL[,TOOL...]]"
    )?;
    writeln!(out, "      Start the interactive REPL")?;
    writeln!(
        out,
        "  claw [--model MODEL] [--output-format text|json] prompt [--stdin] [TEXT]"
    )?;
    writeln!(
        out,
        "      Send one prompt and exit; reads stdin when TEXT is omitted"
    )?;
    writeln!(
        out,
        "  claw [--model MODEL] [--output-format text|json] TEXT"
    )?;
    writeln!(out, "      Shorthand non-interactive prompt mode")?;
    writeln!(
        out,
        "      Use `--` before TEXT when the prompt itself starts with '-' or '--'"
    )?;
    writeln!(
        out,
        "  claw --resume [SESSION.jsonl|session-id|latest] [/status] [/compact] [...]"
    )?;
    writeln!(
        out,
        "      Inspect or maintain a saved session without entering the REPL"
    )?;
    writeln!(out, "  claw help")?;
    writeln!(out, "      Alias for --help")?;
    writeln!(out, "  claw version")?;
    writeln!(out, "      Alias for --version")?;
    writeln!(out, "  claw status")?;
    writeln!(
        out,
        "      Show the current local workspace status snapshot"
    )?;
    writeln!(out, "  claw sandbox")?;
    writeln!(out, "      Show the current sandbox isolation snapshot")?;
    writeln!(out, "  claw trust")?;
    writeln!(
        out,
        "      Review and approve this directory's project config files"
    )?;
    writeln!(out, "  claw doctor")?;
    writeln!(
        out,
        "      Diagnose local auth, config, workspace, and sandbox health"
    )?;
    writeln!(out, "  claw acp [serve]")?;
    writeln!(
        out,
        "      Show ACP/Zed editor integration status (currently unsupported; aliases: --acp, -acp)"
    )?;
    writeln!(out, "      Source of truth: {OFFICIAL_REPO_SLUG}")?;
    writeln!(
        out,
        "      Warning: do not `{DEPRECATED_INSTALL_COMMAND}` (deprecated stub)"
    )?;
    writeln!(out, "  claw dump-manifests [--manifests-dir PATH]")?;
    writeln!(out, "  claw bootstrap-plan")?;
    writeln!(out, "  claw agents")?;
    writeln!(out, "  claw mcp")?;
    writeln!(out, "  claw skills")?;
    writeln!(out, "  claw system-prompt [--cwd PATH] [--date YYYY-MM-DD]")?;
    writeln!(out, "  claw init")?;
    writeln!(
        out,
        "  claw export [PATH] [--session SESSION] [--output PATH]"
    )?;
    writeln!(
        out,
        "      Dump the latest (or named) session as markdown; writes to PATH or stdout"
    )?;
    writeln!(out)?;
    writeln!(out, "Flags:")?;
    writeln!(
        out,
        "  --model MODEL              Override the active model"
    )?;
    writeln!(
        out,
        "  --output-format FORMAT     Non-interactive output format: text or json (case-insensitive)"
    )?;
    writeln!(
        out,
        "                              CLAW_OUTPUT_FORMAT sets the default; flags override env"
    )?;
    writeln!(
        out,
        "                              Log env vars: CLAW_LOG or RUST_LOG"
    )?;
    writeln!(
        out,
        "  --cwd PATH, -C PATH, --directory PATH  Run as if launched from PATH"
    )?;
    writeln!(
        out,
        "  --compact                  Strip tool call details; print only the final assistant text (text mode only; useful for piping)"
    )?;
    writeln!(
        out,
        "  --permission-mode MODE     Set read-only, workspace-write, or danger-full-access"
    )?;
    writeln!(
        out,
        "  --dangerously-skip-permissions, --skip-permissions  Skip all permission checks"
    )?;
    writeln!(
        out,
        "  --plan, --dry-run          Read-only dry run: the model replies with the exact commands and edits it would make"
    )?;
    writeln!(
        out,
        "  --allowedTools TOOLS       Restrict enabled tools by canonical snake_case name or alias"
    )?;
    writeln!(out, "                              Examples: read, glob, web_fetch, WebFetch; status JSON exposes aliases")?;
    writeln!(
        out,
        "  --version, -V              Print version and build information locally"
    )?;
    writeln!(out)?;
    writeln!(out, "Interactive slash commands:")?;
    writeln!(out, "{}", render_slash_command_help_filtered(STUB_COMMANDS))?;
    writeln!(out)?;
    let resume_commands = resume_supported_slash_commands()
        .into_iter()
        .filter(|spec| !STUB_COMMANDS.contains(&spec.name))
        .map(|spec| match spec.argument_hint {
            Some(argument_hint) => format!("/{} {}", spec.name, argument_hint),
            None => format!("/{}", spec.name),
        })
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(out, "Resume-safe commands: {resume_commands}")?;
    writeln!(out)?;
    writeln!(out, "Session shortcuts:")?;
    writeln!(
        out,
        "  REPL turns auto-save to .claw/sessions/<session-id>.{PRIMARY_SESSION_EXTENSION}"
    )?;
    writeln!(
        out,
        "  Use `{LATEST_SESSION_REFERENCE}` with --resume, /resume, or /session switch to target the newest saved session"
    )?;
    writeln!(
        out,
        "  Use /session list in the REPL to browse managed sessions"
    )?;
    writeln!(out, "Examples:")?;
    writeln!(out, "  claw --model claude-opus \"summarize this repo\"")?;
    writeln!(
        out,
        "  claw --output-format json prompt \"explain src/main.rs\""
    )?;
    writeln!(out, "  claw --compact \"summarize Cargo.toml\" | wc -l")?;
    writeln!(
        out,
        "  claw --allowedTools read,glob \"summarize Cargo.toml\""
    )?;
    writeln!(out, "  claw --resume {LATEST_SESSION_REFERENCE}")?;
    writeln!(
        out,
        "  claw --resume {LATEST_SESSION_REFERENCE} /status /diff /export notes.txt"
    )?;
    writeln!(out, "  claw agents")?;
    writeln!(out, "  claw mcp show my-server")?;
    writeln!(out, "  claw /skills")?;
    writeln!(out, "  claw doctor")?;
    writeln!(out, "  source of truth: {OFFICIAL_REPO_URL}")?;
    writeln!(
        out,
        "  do not run `{DEPRECATED_INSTALL_COMMAND}` — it installs a deprecated stub"
    )?;
    writeln!(out, "  claw init")?;
    writeln!(out, "  claw export")?;
    writeln!(out, "  claw export conversation.md")?;
    Ok(())
}

fn print_help(output_format: CliOutputFormat) -> Result<(), Box<dyn std::error::Error>> {
    let mut buffer = Vec::new();
    print_help_to(&mut buffer)?;
    let message = String::from_utf8(buffer)?;
    match output_format {
        CliOutputFormat::Text => print!("{message}"),
        CliOutputFormat::Json => {
            // #325: include structured command list in top-level help JSON
            let commands: Vec<serde_json::Value> = commands::slash_command_specs()
                .iter()
                .map(|spec| {
                    serde_json::json!({
                        "name": spec.name,
                        "summary": spec.summary,
                        "resume_supported": spec.resume_supported,
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "kind": "help",
                    "action": "help",
                    "status": "ok",
                    "message": message,
                    "commands": commands,
                    "total_commands": commands.len(),
                }))?
            );
        }
    }
    Ok(())
}

/// One lock for tests that change process-wide state (environment
/// variables, the current directory). It is re-entrant: a test holding it
/// can call helpers that take it again. Separate locks for the environment
/// and the current directory let such tests interleave, so a parser test
/// could read another test's temporary project.
#[cfg(test)]
pub(crate) mod test_lock {
    use std::sync::{Condvar, Mutex, PoisonError};
    use std::thread::ThreadId;

    /// The owning thread and how many guards it holds.
    static STATE: Mutex<(Option<ThreadId>, usize)> = Mutex::new((None, 0));
    static FREED: Condvar = Condvar::new();

    pub(crate) struct Guard(());

    pub(crate) fn lock() -> Guard {
        let me = std::thread::current().id();
        let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        while state.0.is_some_and(|owner| owner != me) {
            state = FREED.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        state.0 = Some(me);
        state.1 += 1;
        Guard(())
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            state.1 -= 1;
            if state.1 == 0 {
                state.0 = None;
                FREED.notify_all();
            }
        }
    }
}

#[cfg(test)]
mod tests;

fn write_mcp_server_fixture(script_path: &Path) {
    let script = [
            "#!/usr/bin/env python3",
            "import json, sys",
            "",
            "def read_message():",
            "    line = sys.stdin.buffer.readline()",
            "    if not line:",
            "        return None",
            "    return json.loads(line.decode())",
            "",
            "def send_message(message):",
            "    payload = json.dumps(message).encode()",
            r"    sys.stdout.buffer.write(f'Content-Length: {len(payload)}\r\n\r\n'.encode() + payload)",
            "    sys.stdout.buffer.flush()",
            "",
            "while True:",
            "    request = read_message()",
            "    if request is None:",
            "        break",
            "    method = request['method']",
            "    if method == 'initialize':",
            "        send_message({",
            "            'jsonrpc': '2.0',",
            "            'id': request['id'],",
            "            'result': {",
            "                'protocolVersion': request['params']['protocolVersion'],",
            "                'capabilities': {'tools': {}, 'resources': {}},",
            "                'serverInfo': {'name': 'fixture', 'version': '1.0.0'}",
            "            }",
            "        })",
            "    elif method == 'tools/list':",
            "        send_message({",
            "            'jsonrpc': '2.0',",
            "            'id': request['id'],",
            "            'result': {",
            "                'tools': [",
            "                    {",
            "                        'name': 'echo',",
            "                        'description': 'Echo from MCP fixture',",
            "                        'inputSchema': {",
            "                            'type': 'object',",
            "                            'properties': {'text': {'type': 'string'}},",
            "                            'required': ['text'],",
            "                            'additionalProperties': False",
            "                        },",
            "                        'annotations': {'readOnlyHint': True}",
            "                    }",
            "                ]",
            "            }",
            "        })",
            "    elif method == 'tools/call':",
            "        args = request['params'].get('arguments') or {}",
            "        send_message({",
            "            'jsonrpc': '2.0',",
            "            'id': request['id'],",
            "            'result': {",
            "                'content': [{'type': 'text', 'text': f\"echo:{args.get('text', '')}\"}],",
            "                'structuredContent': {'echoed': args.get('text', '')},",
            "                'isError': False",
            "            }",
            "        })",
            "    elif method == 'resources/list':",
            "        send_message({",
            "            'jsonrpc': '2.0',",
            "            'id': request['id'],",
            "            'result': {",
            "                'resources': [{'uri': 'file://guide.txt', 'name': 'guide', 'mimeType': 'text/plain'}]",
            "            }",
            "        })",
            "    elif method == 'resources/read':",
            "        uri = request['params']['uri']",
            "        send_message({",
            "            'jsonrpc': '2.0',",
            "            'id': request['id'],",
            "            'result': {",
            "                'contents': [{'uri': uri, 'mimeType': 'text/plain', 'text': f'contents for {uri}'}]",
            "            }",
            "        })",
            "    else:",
            "        send_message({",
            "            'jsonrpc': '2.0',",
            "            'id': request['id'],",
            "            'error': {'code': -32601, 'message': method}",
            "        })",
            "",
        ]
        .join("\n");
    fs::write(script_path, script).expect("mcp fixture script should write");
}

#[cfg(test)]
mod sandbox_report_tests {
    use super::format_sandbox_report;

    #[test]
    fn sandbox_report_renders_expected_fields() {
        let report = format_sandbox_report(&runtime::SandboxStatus::default());
        assert!(report.contains("Sandbox"));
        assert!(report.contains("Enabled"));
        assert!(report.contains("Filesystem mode"));
        assert!(report.contains("Fallback reason"));
    }
}

#[cfg(test)]
mod dump_manifests_tests {
    use super::{build_rust_resolver_manifest, dump_manifests_at_path, CliOutputFormat};
    use std::fs;

    #[test]
    fn dump_manifests_defaults_to_rust_resolver_inventory() {
        let root =
            std::env::temp_dir().join(format!("claw_test_rust_manifests_{}", std::process::id()));
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).expect("workspace should exist");

        let manifest = build_rust_resolver_manifest(&workspace).expect("manifest should build");
        assert_eq!(manifest["kind"], "dump-manifests");
        assert_eq!(manifest["source"], "rust-resolver");
        assert!(manifest["commands"].as_u64().expect("commands count") > 0);
        assert!(manifest["tools"].as_u64().expect("tools count") > 0);
        assert!(manifest["command_manifests"]
            .as_array()
            .expect("command manifests")
            .iter()
            .any(|entry| entry["name"] == "status"));
        assert!(manifest["tool_manifests"]
            .as_array()
            .expect("tool manifests")
            .iter()
            .any(|entry| entry["name"] == "read_file"));
        assert!(dump_manifests_at_path(&workspace, None, CliOutputFormat::Text).is_ok());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dump_manifests_scopes_explicit_manifest_dir_without_upstream_ts() {
        let root = std::env::temp_dir().join(format!(
            "claw_test_explicit_manifest_dir_{}",
            std::process::id()
        ));
        let workspace = root.join("workspace");
        let manifest_dir = root.join("manifest-source");
        fs::create_dir_all(&workspace).expect("workspace should exist");
        fs::create_dir_all(&manifest_dir).expect("manifest dir should exist");

        let result = dump_manifests_at_path(&workspace, Some(&manifest_dir), CliOutputFormat::Text);
        assert!(
            result.is_ok(),
            "explicit manifest dir should not require upstream TS files: {result:?}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dump_manifests_missing_explicit_dir_has_typed_kind() {
        let root = std::env::temp_dir().join(format!(
            "claw_test_missing_manifest_dir_{}",
            std::process::id()
        ));
        let workspace = root.join("workspace");
        let missing = root.join("missing");
        fs::create_dir_all(&workspace).expect("workspace should exist");

        let result = dump_manifests_at_path(&workspace, Some(&missing), CliOutputFormat::Text);
        let error = result.expect_err("missing explicit manifest dir should fail");
        let error_msg = error.to_string();
        assert!(error_msg.starts_with("missing_manifests:"));
        assert!(error_msg.contains(&missing.display().to_string()));
        assert!(!error_msg.contains("CLAUDE_CODE_UPSTREAM"));
        assert!(!error_msg.contains("src/commands.ts"));

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod alias_resolution_tests {
    fn ollama_env_lock() -> crate::test_lock::Guard {
        crate::test_lock::lock()
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<String>,
    }

    impl EnvVarGuard {
        fn unset(key: &'static str) -> Self {
            let previous = std::env::var(key).ok();
            std::env::remove_var(key);
            Self { key, previous }
        }

        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    use super::{resolve_model_alias_with_config, validate_model_syntax};

    #[test]
    fn test_alias_resolution_builtin() {
        // Built-in aliases should resolve to their full IDs
        assert_eq!(
            resolve_model_alias_with_config("opus"),
            "anthropic/claude-opus-4-7"
        );
        assert_eq!(
            resolve_model_alias_with_config("sonnet"),
            "anthropic/claude-sonnet-4-6"
        );
        assert_eq!(
            resolve_model_alias_with_config("haiku"),
            "anthropic/claude-haiku-4-5-20251213"
        );
    }

    #[test]
    fn test_alias_resolution_syntax_validation() {
        let _guard = ollama_env_lock();
        let _env = EnvVarGuard::unset("OLLAMA_HOST");
        // Resolved aliases should pass syntax validation
        let resolved = resolve_model_alias_with_config("opus");
        assert!(validate_model_syntax(&resolved).is_ok());

        // Raw aliases should FAIL syntax validation (this is why we resolve first!)
        assert!(validate_model_syntax("opus").is_err());
    }

    #[test]
    fn test_unknown_alias_fails_validation() {
        let _guard = ollama_env_lock();
        let _env = EnvVarGuard::unset("OLLAMA_HOST");
        // Unknown aliases resolve to themselves
        let resolved = resolve_model_alias_with_config("unknown-alias");
        assert_eq!(resolved, "unknown-alias");

        // And then fail validation with a helpful error
        let result = validate_model_syntax(&resolved);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("invalid model syntax"));
    }

    #[test]
    fn qwen_invalid_model_hint_mentions_local_ollama_openai_base_url() {
        let _guard = ollama_env_lock();
        let _ollama_env = EnvVarGuard::unset("OLLAMA_HOST");
        let _openai_env = EnvVarGuard::unset("OPENAI_BASE_URL");
        let result = validate_model_syntax("qwen3:8b");

        let error = result.expect_err("Ollama tag without local base URL should fail");
        assert!(
            error.contains("Ollama"),
            "Qwen Ollama tag error should mention Ollama: {error}"
        );
        assert!(
            error.contains("OPENAI_BASE_URL"),
            "Qwen Ollama tag error should mention OPENAI_BASE_URL: {error}"
        );
        assert!(
            error.contains("http://127.0.0.1:11434/v1"),
            "Qwen Ollama tag error should show local Ollama OpenAI URL: {error}"
        );
    }

    #[test]
    fn test_direct_provider_model_passes() {
        // Direct provider/model strings should remain unchanged and pass
        let model = "openai/gpt-4o";
        assert_eq!(resolve_model_alias_with_config(model), model);
        assert!(validate_model_syntax(model).is_ok());
    }
    #[test]
    fn test_ollama_host_bypasses_model_validation() {
        let _guard = ollama_env_lock();
        let _env = EnvVarGuard::set("OLLAMA_HOST", "http://127.0.0.1:11434");
        // Ollama model names with colons pass
        assert!(validate_model_syntax("qwen3:8b").is_ok());
        assert!(validate_model_syntax("gemma4:e2b").is_ok());
        assert!(validate_model_syntax("qwen3.6:27b-nvfp4").is_ok());
        // Empty model still rejected
        assert!(validate_model_syntax("").is_err());
    }
}
