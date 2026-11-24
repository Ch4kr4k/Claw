# AGENTS.md — rust/crates/tools

## OVERVIEW

Single-crate tool surface: registry, ~60 tool specs, permission-gated dispatch, all implementations. Office/PDF/notebook formats are delegated to the `documents` crate. Find things by name (`grep -n "fn name" src/*.rs`), not by line number.

## MODULE MAP

`lib.rs` keeps the registry and dispatch; each family of tools has a module.
Modules start with `use super::*;` and their items are `pub(crate)`,
re-exported from `lib.rs` (`pub use module::*`), so code moves between them
without changing callers.

| File | What is there |
|---|---|
| `lib.rs` | `global_*_registry()` singletons, registry API (`ToolSpec`, `GlobalToolRegistry`, `canonical_allowed_tool_name`, `normalize_allowed_tools`), `execute_tool()` string-match dispatch, the serde input/output structs |
| `specs.rs` | `mvp_tool_specs()`: the static table of tools with inline JSON schemas |
| `runners.rs` | `run_*` for AskUserQuestion, tasks, workers, teams, cron, MCP resources/auth, RemoteTrigger, git tools |
| `builtin_runners.rs` | `run_*` for bash, read/write/edit, documents, apply_patch, glob/grep, Agent; bash/path/PowerShell permission classification, workspace roots (`add_workspace_root`) |
| `web.rs` | WebFetch / WebSearch: HTTP client, private-host checks, readable text, search providers |
| `todo_skill.rs` | TodoWrite store, Skill lookup across skill roots |
| `agent.rs` | Agent jobs and `SubagentRunner` (`set_subagent_runner`, `run_subagent_tool`), lane summaries, ToolSearch |
| `session_tools.rs` | NotebookEdit, Sleep, Brief, Config, plan mode, StructuredOutput, REPL |
| `shell.rs` | PowerShell / REPL shell execution with test timeouts |
| `tests.rs` | `lib.rs`'s unit tests (`mod tests;`) |
| other modules | one per tool or service: `browser`, `download`, `github`, `huggingface`, `code_search`, `pty_tool`, `x11` (only with the `x11` feature), … |

## ADDING A TOOL

1. Add a `ToolSpec` entry in `mvp_tool_specs()` (`specs.rs`). Include `name`, `description`, `input_schema` (inline JSON), and `required_permission: PermissionMode`.
2. Add a dispatch arm in `execute_tool()` matching the tool name string.
3. Write a `run_<tool>()` wrapper. Deserialize input from a dedicated serde struct.
4. Implement the logic in the module of its family, or a new module for a new kind of tool (or call into another crate).
5. Add tests in `tests.rs` (or the tool module's own `mod tests`). Follow BDD naming: `given_x_when_y_then_z`.
6. Permission gating is automatic: `GlobalToolRegistry` holds an optional `PermissionEnforcer` checked pre-dispatch; `run_subagent_tool` applies the sub-agent policy.

## CONVENTIONS

- **Tool boundary signature**: `Result<String, String>`. Always.
- **Tool naming**: snake_case for file/shell tools, PascalCase otherwise. `canonical_allowed_tool_name` normalizes aliases.
- **State**: OnceLock registries for global singletons. JSON state files under config dirs for persistence.
- **Input validation**: reject empty strings for todos, descriptions, prompts, messages, code. ~12 validation sites across the runner modules. Keep that contract.
- **Test naming**: BDD style (`given_x_when_y_then_z`).
- **Env-mutating tests**: acquire `env_lock()` mutex first.
- **Dependencies**: runtime, api, plugins, commands, documents, reqwest(blocking), aspect-*, tokio.
- **Paths**: file tools expand a leading `~` and may reach paths outside the workspace; whether such a call runs is the permission policy's job (writes outside the cwd need approval). `/add-dir` roots (`add_workspace_root`) widen the workspace.
- **Background bash**: `run_in_background: true` registers the process with `runtime::global_background_jobs()`; `BashOutput`/`KillShell` read and stop it.

## ANTI-PATTERNS

- **Don't add more `#[allow(clippy::...)]` suppressions.** ~50 `needless_pass_by_value` and several `too_many_lines` allows exist as legacy debt. Don't extend.
- **Don't skip input validation.** Empty-string rejection is a contract across all user-facing text fields.
- **Don't grow `lib.rs` again.** It holds the registry and dispatch; tool code goes in the module of its family.
- **Don't duplicate tool names.** The canonical name mapping already handles aliases.
- **Don't bypass `enforce_permission_check`.** Every tool dispatch goes through permission gating. No exceptions.

## API TOOLS

- `github.rs`: `GitHub` (read-only) and `GitHubWrite` (full access) over the REST API with reqwest; token from `GITHUB_TOKEN`/`GH_TOKEN`/`gh auth token`. Results are compact text lines, not raw JSON.
- `huggingface.rs`: `HuggingFace` (read-only) over the Hub API; token from `HF_TOKEN`/`HUGGING_FACE_HUB_TOKEN`/`$HF_HOME/token`. Downloads go through the `Download` tool using the `resolve/` URLs it prints.
- Live check (network): `cargo test -p tools --lib live_hub -- --ignored --nocapture`.
