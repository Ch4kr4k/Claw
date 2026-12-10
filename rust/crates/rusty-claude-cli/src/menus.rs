//! Menus for slash commands typed without their argument (`/effort`,
//! `/mcp`, `/rewind`, …): the choices as a list instead of a usage text.
//!
//! A menu only picks the command line the user could have typed
//! (`/effort high`), which then runs like any other. So every command keeps
//! one implementation, and the typed forms work as before. Without a
//! terminal (the desktop app, pipes) the commands print their reports.

use std::collections::BTreeSet;
use std::env;
use std::io::{self, IsTerminal};

use commands::SlashCommand;
use serde_json::Value;

use crate::ask::{self, Pick};
use crate::LiveCli;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Longer menus are filtered by typing.
const FILTER_OVER: usize = 9;

#[derive(Debug)]
pub(crate) struct Menu {
    title: String,
    rows: Vec<Row>,
    /// The row the cursor starts on: the current setting.
    start: usize,
}

#[derive(Debug)]
struct Row {
    label: String,
    note: String,
    next: Next,
}

#[derive(Debug)]
enum Next {
    /// A slash command line to run.
    Run(String),
    Open(Menu),
    /// Leave without doing anything.
    Close,
}

impl Menu {
    fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            rows: Vec::new(),
            start: 0,
        }
    }

    fn row(mut self, label: impl Into<String>, note: impl Into<String>, next: Next) -> Self {
        self.rows.push(Row {
            label: label.into(),
            note: note.into(),
            next,
        });
        self
    }

    fn run(self, label: impl Into<String>, note: impl Into<String>, line: &str) -> Self {
        self.row(label, note, Next::Run(line.to_string()))
    }

    /// One row per `(value, note)`, each running `command value`, starting
    /// on `current`.
    fn values<'a>(
        mut self,
        command: &str,
        values: impl IntoIterator<Item = (&'a str, &'a str)>,
        current: &str,
    ) -> Self {
        for (value, note) in values {
            let mut note = note.to_string();
            if value == current {
                self.start = self.rows.len();
                note = if note.is_empty() {
                    "current".to_string()
                } else {
                    format!("current · {note}")
                };
            }
            self = self.run(value, note, &format!("{command} {value}"));
        }
        self
    }

    /// A yes/no step before something that cannot be undone.
    fn confirm(question: impl Into<String>, yes: &str, line: &str) -> Self {
        Self::new(question)
            .row("Cancel", "", Next::Close)
            .run(yes, "", line)
    }

    /// Shows the menu and its submenus. The command line to run, `None` when
    /// the user left.
    fn ask(self) -> io::Result<Option<String>> {
        let mut menu = self;
        loop {
            // The picker tells rows apart by label.
            let mut used = BTreeSet::new();
            let options: Vec<(String, Option<String>)> = menu
                .rows
                .iter()
                .map(|row| {
                    let mut label = row.label.clone();
                    let mut n = 2;
                    while !used.insert(label.clone()) {
                        label = format!("{} ({n})", row.label);
                        n += 1;
                    }
                    (label, (!row.note.is_empty()).then(|| row.note.clone()))
                })
                .collect();
            let picked = if options.len() > FILTER_OVER {
                let title = format!("{} (type to filter)", menu.title);
                ask::pick_filtered(&title, &options, menu.start)?
            } else {
                ask::pick(&menu.title, &options, menu.start, false)?
            };
            let Pick::Index(index) = picked else {
                return Ok(None);
            };
            match menu.rows.swap_remove(index).next {
                Next::Run(line) => return Ok(Some(line)),
                Next::Open(next) => menu = next,
                Next::Close => return Ok(None),
            }
        }
    }
}

fn interactive() -> bool {
    io::stdin().is_terminal() && runtime::turn_keys::stdout_is_terminal()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The first line of `text`, cut to fit a menu note.
fn short(text: &str) -> String {
    const MAX: usize = 100;
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() <= MAX {
        return line.to_string();
    }
    let cut: String = line.chars().take(MAX - 1).collect();
    format!("{}…", cut.trim_end())
}

impl LiveCli {
    /// Asks for the argument a command was typed without. The command to
    /// run, `None` when the user left the menu.
    pub(crate) fn ask_for_argument(
        &self,
        mut command: SlashCommand,
    ) -> Result<Option<SlashCommand>> {
        if !interactive() {
            return Ok(Some(command));
        }
        // A menu may lead to a command with a menu (`/help` to `/effort`).
        while let Some(menu) = self.menu_for(&command)? {
            let Some(line) = menu.ask()? else {
                return Ok(None);
            };
            let Some(chosen) = SlashCommand::parse(&line)? else {
                return Ok(None);
            };
            command = chosen;
        }
        Ok(Some(command))
    }

    /// The menu for a bare command. `None` runs it as it is: it has its
    /// argument, needs none, or has its own picker (`/model`, `/resume`).
    #[allow(clippy::too_many_lines)]
    fn menu_for(&self, command: &SlashCommand) -> Result<Option<Menu>> {
        let menu = match command {
            SlashCommand::Help => help_menu(),
            SlashCommand::Permissions { mode: None } => {
                permissions_menu(self.permission_mode.as_str())
            }
            SlashCommand::Effort { level: None } => Menu::new("Reasoning effort").values(
                "/effort",
                [
                    ("low", "quickest replies"),
                    ("medium", ""),
                    ("high", "thinks longest"),
                    ("default", "whatever the model does by itself"),
                ],
                self.reasoning_effort.as_deref().unwrap_or("default"),
            ),
            SlashCommand::Theme { name: None } => Menu::new("Theme").values(
                "/theme",
                crate::render::ThemeName::ALL
                    .into_iter()
                    .map(|theme| (theme.as_str(), theme.description())),
                crate::render::current_theme().as_str(),
            ),
            SlashCommand::OutputStyle { style: None } => {
                let styles = crate::claude_commands::all_styles();
                let current = self
                    .output_style
                    .as_ref()
                    .map_or("default", |style| style.name.as_str());
                Menu::new("Output style").values(
                    "/output-style",
                    styles
                        .iter()
                        .map(|style| (style.name.as_str(), style.description.as_str())),
                    current,
                )
            }
            SlashCommand::Color { color: None } => Menu::new("Input box color").values(
                "/color",
                runtime::turn_keys::PROMPT_COLORS
                    .iter()
                    .map(|(name, _)| (*name, ""))
                    .chain([("default", "")]),
                runtime::turn_keys::prompt_color_name(),
            ),
            SlashCommand::Tui { mode: None } => Menu::new("View").values(
                "/tui",
                [
                    (
                        "fullscreen",
                        "claw draws the window, the input stays at the bottom",
                    ),
                    ("default", "inline, output stays in the terminal's history"),
                ],
                if runtime::turn_keys::screen::active() {
                    "fullscreen"
                } else {
                    "default"
                },
            ),
            SlashCommand::ScrollSpeed { rows: None } => Menu::new("Rows per mouse wheel step")
                .values(
                    "/scroll-speed",
                    ["1", "2", "3", "5", "8", "12", "20"].map(|rows| (rows, "")),
                    &runtime::turn_keys::wheel_rows().to_string(),
                ),
            SlashCommand::Autocompact { value: None } => Menu::new(format!(
                "Summarize older messages when the context reaches (now {} tokens)",
                crate::effective_auto_compaction_threshold(&self.model)
            ))
            .values(
                "/autocompact",
                [
                    ("auto", "sized to the model"),
                    ("50k", ""),
                    ("100k", ""),
                    ("150k", ""),
                    ("200k", ""),
                    ("500k", ""),
                ],
                "",
            ),
            SlashCommand::Advisor { model: None } => self.advisor_menu(),
            SlashCommand::Rewind { steps: None } => match self.rewind_menu() {
                Some(menu) => menu,
                None => return Ok(None),
            },
            SlashCommand::Clear { confirm: false } => Menu::new("Start a fresh conversation?")
                .run(
                    "Start fresh",
                    "this one is saved; /resume opens it again",
                    "/clear --confirm",
                )
                .row("Keep going", "", Next::Close),
            SlashCommand::Session { action: None, .. } => self.session_menu()?,
            SlashCommand::Memory => memory_menu(),
            SlashCommand::Sandbox => sandbox_menu()?,
            SlashCommand::LocalAction { name, args }
                if args.as_deref().is_none_or(|args| args.trim().is_empty()) =>
            {
                match *name {
                    "/memory" => memory_menu(),
                    "/sandbox" => sandbox_menu()?,
                    "/auto-mode-setup" => auto_mode_menu(),
                    "/rate-limit-options" => Menu::new("Rate limits")
                        .run(
                            "Usage and credits",
                            "opens claude.ai",
                            "/rate-limit-options usage",
                        )
                        .run(
                            "Upgrade the plan",
                            "opens claude.ai",
                            "/rate-limit-options upgrade",
                        )
                        .row("Wait for the limit to reset", "", Next::Close),
                    _ => return Ok(None),
                }
            }
            SlashCommand::Config { section: None } => config_menu(),
            SlashCommand::Mcp { action: None, .. } => {
                let config = runtime::ConfigLoader::default_for(env::current_dir()?).load()?;
                let off = crate::command_actions::disabled_servers(&config);
                let names = config.mcp().servers().keys().map(String::as_str);
                match mcp_menu(names, &off) {
                    Some(menu) => menu,
                    None => return Ok(None),
                }
            }
            SlashCommand::Plugins { action: None, .. } => {
                let payload = crate::plugins_command_payload_for(
                    &env::current_dir()?,
                    None,
                    None,
                    crate::ConfigWarningMode::SuppressStderr,
                )?;
                match plugins_menu(&payload.plugins) {
                    Some(menu) => menu,
                    None => return Ok(None),
                }
            }
            SlashCommand::Skills { args: None } => {
                let report =
                    commands::handle_skills_slash_command_json(None, &env::current_dir()?)?;
                match skills_menu(&report["skills"]) {
                    Some(menu) => menu,
                    None => return Ok(None),
                }
            }
            SlashCommand::Agents { args: None } => {
                let report =
                    commands::handle_agents_slash_command_json(None, &env::current_dir()?)?;
                match agents_menu(&report["agents"]) {
                    Some(menu) => menu,
                    None => return Ok(None),
                }
            }
            SlashCommand::Tasks { args: None }
            | SlashCommand::Stop { id: None }
            | SlashCommand::ListAgents => match background_menu() {
                Some(menu) => menu,
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        Ok(Some(menu))
    }

    fn advisor_menu(&self) -> Menu {
        let current = self.advisor.as_deref().unwrap_or("off");
        let models = crate::cached_available_models();
        let rows = models.iter().flat_map(|(provider, models)| {
            models.iter().map(move |model| (model.as_str(), *provider))
        });
        Menu::new("Advisor: a second model consulted at key moments").values(
            "/advisor",
            [("off", "no advisor")].into_iter().chain(rows),
            current,
        )
    }

    /// `None` without checkpoints: the command says why there are none.
    fn rewind_menu(&self) -> Option<Menu> {
        let stack = runtime::CheckpointStack::load(&self.session.path);
        if stack.is_empty() {
            return None;
        }
        let menu = Menu::new(
            "Go back to before which request? Its file changes and all later ones are undone",
        );
        Some(
            stack
                .checkpoints
                .iter()
                .rev()
                .enumerate()
                .fold(menu, |menu, (index, checkpoint)| {
                    let files = match checkpoint.changed_files.len() {
                        0 => "no file changes".to_string(),
                        1 => "1 file".to_string(),
                        n => format!("{n} files"),
                    };
                    menu.run(
                        short(&checkpoint.label),
                        files,
                        &format!("/rewind {}", index + 1),
                    )
                }),
        )
    }

    fn session_menu(&self) -> Result<Menu> {
        let mut sessions = crate::list_managed_sessions()?;
        sessions.sort_by_key(|session| std::cmp::Reverse(session.modified_epoch_millis));
        let mut seen = BTreeSet::from([self.session.id.clone()]);
        sessions.retain(|session| seen.insert(session.id.clone()));
        let delete = sessions
            .iter()
            .fold(Menu::new("Delete which session?"), |menu, session| {
                let label = crate::session_first_request(&session.path)
                    .map_or_else(|| session.id.clone(), |request| short(&request));
                let confirm = Menu::confirm(
                    format!("Delete \"{label}\"? This cannot be undone"),
                    "Delete it",
                    &format!("/session delete {} --force", session.id),
                );
                let note = format!("{} messages · {}", session.message_count, session.id);
                menu.row(label, note, Next::Open(confirm))
            });
        let mut menu = Menu::new(format!("Session {}", self.session.id))
            .run("Resume another session", "", "/resume")
            .run(
                "Fork this session",
                "continue in a copy, the original stays",
                "/session fork",
            );
        if !sessions.is_empty() {
            menu = menu.row("Delete a session", "", Next::Open(delete));
        }
        Ok(menu.run("List all sessions", "", "/session list"))
    }
}

fn permissions_menu(current: &str) -> Menu {
    Menu::new("What may the model do?")
        .values(
            "/permissions",
            [
                ("read-only", "look at files, change nothing"),
                ("workspace-write", "edit files in this folder"),
                (
                    "danger-full-access",
                    "anything; asks only before destructive actions",
                ),
            ],
            current,
        )
        .run(
            "Approval presets",
            "how much runs without asking",
            "/auto-mode-setup",
        )
        .run("Show the rules", "allow, ask and deny", "/permissions list")
}

fn auto_mode_menu() -> Menu {
    Menu::new("How much runs without asking?")
        .values(
            "/auto-mode-setup",
            [
                ("careful", "every shell command asks"),
                (
                    "balanced",
                    "only risky shell commands ask; common read-only and build commands are allowed",
                ),
                (
                    "autonomous",
                    "full access; risky commands ask, destructive ones are denied",
                ),
            ],
            "",
        )
        .run("Show the current rules", "", "/permissions list")
}

fn memory_menu() -> Menu {
    Menu::new("Memory")
        .run("Show what is loaded", "", "/memory list")
        .run("Edit project memory", "CLAUDE.md", "/memory edit project")
        .run(
            "Edit your own memory",
            "~/.claw/CLAUDE.md",
            "/memory edit user",
        )
        .run("Edit automatic memory", "MEMORY.md", "/memory edit auto")
        .run("Turn automatic memory on", "", "/memory on")
        .run("Turn automatic memory off", "", "/memory off")
}

fn sandbox_menu() -> Result<Menu> {
    let cwd = env::current_dir()?;
    let config = runtime::ConfigLoader::default_for(&cwd).load()?;
    let on = runtime::resolve_sandbox_status(config.sandbox(), &cwd).enabled;
    Ok(Menu::new("Sandbox for shell commands")
        .values(
            "/sandbox",
            [
                ("on", "commands run isolated from the rest of the system"),
                ("off", "commands run as you"),
            ],
            if on { "on" } else { "off" },
        )
        .run("Show details", "", "/sandbox status"))
}

fn config_menu() -> Menu {
    Menu::new("Settings")
        .run("Model", "", "/model")
        .run("Provider and sign-in", "", "/login")
        .run("Permissions", "", "/permissions")
        .run("Theme", "", "/theme")
        .run("Reasoning effort", "", "/effort")
        .run("Sandbox", "", "/sandbox")
        .run(
            "Edit this project's settings file",
            ".claw/settings.local.json",
            "/config edit",
        )
        .row(
            "Show the effective settings",
            "",
            Next::Open(Menu::new("Which settings?").values(
                "/config",
                [("env", ""), ("hooks", ""), ("model", ""), ("plugins", "")],
                "",
            )),
        )
}

fn mcp_menu<'a>(names: impl Iterator<Item = &'a str>, off: &BTreeSet<String>) -> Option<Menu> {
    let mut menu = Menu::new("MCP servers");
    for name in names {
        let disabled = off.contains(name);
        let (toggle, action) = if disabled {
            ("Enable", "enable")
        } else {
            ("Disable", "disable")
        };
        let server = Menu::new(format!("MCP server {name}"))
            .run(toggle, "", &format!("/mcp {action} {name}"))
            .run("Reconnect", "", &format!("/mcp reconnect {name}"))
            .run("Show details", "", &format!("/mcp show {name}"));
        let state = if disabled { "off" } else { "on" };
        menu = menu.row(name, state, Next::Open(server));
    }
    if menu.rows.is_empty() {
        return None;
    }
    Some(menu.run("Reconnect all", "", "/mcp reconnect all").run(
        "Show the report",
        "",
        "/mcp list",
    ))
}

fn plugins_menu(plugins: &[Value]) -> Option<Menu> {
    let mut menu = Menu::new("Plugins");
    for plugin in plugins {
        let (id, name) = (text(plugin, "id"), text(plugin, "name"));
        if id.is_empty() || id.contains(char::is_whitespace) {
            continue;
        }
        let enabled = plugin["enabled"].as_bool() == Some(true);
        let (toggle, action) = if enabled {
            ("Disable", "disable")
        } else {
            ("Enable", "enable")
        };
        let mut actions =
            Menu::new(format!("Plugin {name}")).run(toggle, "", &format!("/plugin {action} {id}"));
        if text(plugin, "kind") != "bundled" {
            let remove = Menu::confirm(
                format!("Uninstall {name}?"),
                "Uninstall it",
                &format!("/plugin uninstall {id}"),
            );
            actions = actions
                .run("Update", "", &format!("/plugin update {id}"))
                .row("Uninstall", "", Next::Open(remove));
        }
        let state = if enabled { "on" } else { "off" };
        let note = format!("{state} · {}", short(text(plugin, "description")));
        menu = menu.row(name, note, Next::Open(actions));
    }
    (!menu.rows.is_empty()).then(|| menu.run("Show the report", "", "/plugin list"))
}

/// Rows for the named, not shadowed entries of a skills or agents report.
fn named(entries: &Value) -> impl Iterator<Item = (&str, String)> {
    entries
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["active"].as_bool() != Some(false))
        .map(|entry| (text(entry, "name"), short(text(entry, "description"))))
        .filter(|(name, _)| !name.is_empty() && !name.contains(char::is_whitespace))
}

fn skills_menu(skills: &Value) -> Option<Menu> {
    let menu = named(skills).fold(Menu::new("Skills"), |menu, (name, about)| {
        let skill = Menu::new(format!("Skill {name}"))
            .run("Use it now", "", &format!("/skills {name}"))
            .run("Show details", "", &format!("/skills show {name}"));
        menu.row(name, about, Next::Open(skill))
    });
    (!menu.rows.is_empty()).then_some(menu)
}

fn agents_menu(agents: &Value) -> Option<Menu> {
    let menu = named(agents).fold(Menu::new("Agents"), |menu, (name, about)| {
        menu.run(name, about, &format!("/agents show {name}"))
    });
    (!menu.rows.is_empty()).then_some(menu)
}

/// Background sessions and shell jobs. `None` when there are none.
fn background_menu() -> Option<Menu> {
    let mut menu = Menu::new("Background work");
    for entry in crate::background::entries() {
        let running = entry.status == "running";
        let mut actions = Menu::new(format!("Background session {}", entry.id));
        if running {
            actions = actions.run("Stop it", "", &format!("/stop {}", entry.id));
        }
        actions = actions.run(
            "Open the conversation",
            "",
            &format!("/resume {}", entry.session_id),
        );
        let note = format!("session · {}", entry.status);
        menu = menu.row(entry.id.clone(), note, Next::Open(actions));
    }
    for job in runtime::global_background_jobs().list() {
        let mut actions = Menu::new(format!("Job {}", job.id)).run(
            "Show its output",
            "",
            &format!("/tasks view {}", job.id),
        );
        if job.state == runtime::JobState::Running {
            actions = actions.run("Stop it", "", &format!("/tasks stop {}", job.id));
        }
        let note = format!("{} · {}", job.state, short(&job.command));
        menu = menu.row(job.id.clone(), note, Next::Open(actions));
    }
    (!menu.rows.is_empty()).then_some(menu)
}

/// Every command, to search and run. Those that cannot run without an
/// argument are left to the `/` menu of the input line.
fn help_menu() -> Menu {
    commands::slash_command_specs()
        .iter()
        .filter(|spec| !matches!(spec.name, "help" | "exit"))
        .filter(|spec| spec.argument_hint.is_none_or(|hint| !hint.starts_with('<')))
        .map(|spec| (spec, format!("/{}", spec.name)))
        .filter(|(_, line)| {
            matches!(SlashCommand::parse(line), Ok(Some(command))
                if !matches!(command, SlashCommand::Unknown(_)))
        })
        .fold(Menu::new("Run a command"), |menu, (spec, line)| {
            let note = match spec.argument_hint {
                Some(hint) => format!("{} · {hint}", spec.summary),
                None => spec.summary.to_string(),
            };
            menu.run(line.clone(), note, &line)
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Every command line a menu can lead to.
    fn lines(menu: &Menu) -> Vec<String> {
        menu.rows
            .iter()
            .flat_map(|row| match &row.next {
                Next::Run(line) => vec![line.clone()],
                Next::Open(menu) => lines(menu),
                Next::Close => Vec::new(),
            })
            .collect()
    }

    fn assert_all_parse(menu: &Menu) {
        let lines = lines(menu);
        assert!(!lines.is_empty(), "{}", menu.title);
        for line in lines {
            match SlashCommand::parse(&line) {
                Ok(Some(SlashCommand::Unknown(_)) | None) | Err(_) => {
                    panic!("{}: `{line}` is not a command", menu.title)
                }
                Ok(Some(_)) => {}
            }
        }
    }

    #[test]
    fn every_menu_row_is_a_valid_command() {
        let off = BTreeSet::from(["wiki".to_string()]);
        let plugins = [
            json!({"id": "a@bundled", "name": "a", "kind": "bundled", "enabled": false}),
            json!({"id": "b@x", "name": "b", "kind": "external", "enabled": true}),
        ];
        let entries = json!([{"name": "review", "description": "Reviews"}]);
        for menu in [
            help_menu(),
            permissions_menu("read-only"),
            auto_mode_menu(),
            memory_menu(),
            sandbox_menu().unwrap(),
            config_menu(),
            mcp_menu(["wiki", "db"].into_iter(), &off).unwrap(),
            plugins_menu(&plugins).unwrap(),
            skills_menu(&entries).unwrap(),
            agents_menu(&entries).unwrap(),
        ] {
            assert_all_parse(&menu);
        }
    }

    #[test]
    fn menus_start_on_the_current_value() {
        let menu = permissions_menu("workspace-write");
        assert_eq!(menu.rows[menu.start].label, "workspace-write");
        assert!(menu.rows[menu.start].note.starts_with("current · "));
        assert!(!menu.rows[0].note.contains("current"));
    }

    #[test]
    fn toggles_offer_the_opposite_state() {
        let off = BTreeSet::from(["wiki".to_string()]);
        let menu = mcp_menu(["wiki", "db"].into_iter(), &off).unwrap();
        let lines = lines(&menu);
        assert!(lines.contains(&"/mcp enable wiki".to_string()));
        assert!(lines.contains(&"/mcp disable db".to_string()));
        assert!(mcp_menu(std::iter::empty(), &off).is_none());
    }

    #[test]
    fn destructive_steps_start_on_cancel() {
        let menu = Menu::confirm("Delete?", "Delete it", "/session delete x --force");
        assert_eq!(menu.start, 0);
        assert!(matches!(menu.rows[0].next, Next::Close));
    }

    #[test]
    fn inactive_skills_are_left_out_and_long_notes_cut() {
        let entries = json!([
            {"name": "old", "description": "", "active": false},
            {"name": "new", "description": "x".repeat(300), "active": true}
        ]);
        let menu = skills_menu(&entries).unwrap();
        assert_eq!(menu.rows.len(), 1);
        assert!(menu.rows[0].note.chars().count() <= 100);
    }
}
