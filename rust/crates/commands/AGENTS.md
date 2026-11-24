# commands crate

## OVERVIEW

REPL slash-command surface: parsing, spec registry, help rendering, and a handful of in-crate handlers. Deps: `plugins`, `runtime`, `serde_json` only. Note: `tools` depends on `commands`, not the reverse. Find things by name, not line number.

## MODULE MAP

Modules start with `use super::*;`; their items are `pub(crate)` and
re-exported from `lib.rs` (`pub use module::*`).

| File | What is there |
|---|---|
| `lib.rs` | Registry types (`CommandManifestEntry`, `CommandSource`, `CommandRegistry`, `SlashCommandSpec`, `SkillSlashDispatch`), the `SlashCommand` enum and `SlashCommandParseError`, result and definition types, `handle_slash_command` (only Compact and Help execute here) |
| `specs.rs` | `SLASH_COMMAND_SPECS`, declared most-useful-first (that order drives the REPL `/` menu) |
| `parse.rs` | `SlashCommand::parse`, `validate_slash_command_input`, per-command arg parsers, help rendering and suggestions (Levenshtein) |
| `handlers.rs` | `handle_plugins/agents/mcp/skills_slash_command(_json)`, skill dispatch/resolve, custom agents |
| `mcp_plugin_reports.rs` | MCP and plugin reports |
| `discovery.rs` | Skill/agent roots, install/uninstall, frontmatter parsing |
| `reports.rs` | Agent/skill/MCP text and JSON renderers, usage texts |
| `tests.rs` | unit tests (`mod tests;`) |

## ADDING A SLASH COMMAND

1. **Spec.** Add a `SlashCommandSpec` entry to `SLASH_COMMAND_SPECS` (`specs.rs`). Set `resume_supported` honestly.
2. **Enum + parse.** Add a variant to `SlashCommand`. Wire a match arm in `SlashCommand::parse`. If the command takes arguments, add a dedicated `parse_*_command` function in `parse.rs`.
3. **Handler.** Decide where execution lives:
   - In-crate (like Compact/Help): handle it inside `handle_slash_command`.
   - Returned to caller: just return the parsed variant. The REPL layer executes it in `rusty-claude-cli` (`handle_repl_command` in main.rs; REPL-only handlers in `repl_commands.rs`).
   - Don't add a spec without a working handler; the menu shows every spec.
6. **Docs.** Add the command to `MANUAL.md` §7.
4. **Help.** Make sure the spec's `summary` and `argument_hint` are set so help rendering and suggestion matching pick it up automatically.
5. **Tests.** Cover parsing (valid input, bad input, edge cases) in `tests.rs`.

## CONVENTIONS

- **Dual renderers.** Every report surface has a text variant and a `_json` variant: `handle_x` / `handle_x_json`, `render_*` / `render_*_json`. Keep them in sync.
- **Error style.** Handlers return `std::io::Result`. Parse failures use `SlashCommandParseError`.
- **Manifest registries.** Pattern is `entries: Vec<_Entry>` backed by the static spec table.
- **Dependency direction.** This crate knows nothing about `tools`. Don't import it.
- **No execution here.** Almost all commands pass through as parsed data. Only Compact and Help run inside this crate. Respect that boundary.
