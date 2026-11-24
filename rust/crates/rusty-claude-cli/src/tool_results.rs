//! CliToolExecutor and what the model gets back from each tool (paged reads, outlines, caps).

#[allow(clippy::wildcard_imports)]
use super::*;

impl CliToolExecutor {
    /// The tool a call means: models trained on other agents call claw's
    /// tools by their names there (`Read`, `read`, `Bash`, `web_fetch`),
    /// which failed as unknown or "not enabled" tools. Like opencode's tool
    /// call repair, a known alias or a name that differs only in case or
    /// `_`/`-` is mapped to the real tool; anything else is left as is.
    pub(crate) fn resolve_tool_name(&self, requested: &str) -> String {
        let actual = self.tool_registry.actual_tool_names();
        if actual.iter().any(|name| name == requested)
            || self.tool_registry.has_runtime_tool(requested)
        {
            return requested.to_string();
        }
        if let Some(alias) = self.tool_registry.allowed_tool_aliases().get(requested) {
            if let Some(name) = actual
                .iter()
                .find(|name| canonical_allowed_tool_name(name) == *alias)
            {
                return name.clone();
            }
        }
        let key = |name: &str| name.to_ascii_lowercase().replace(['_', '-'], "");
        actual
            .into_iter()
            .find(|name| key(name) == key(requested))
            .unwrap_or_else(|| requested.to_string())
    }

    pub(crate) fn check_allowed(&self, tool_name: &str) -> Result<(), ToolError> {
        // ToolSearch only describes tools; deferring offers it even when the
        // allowed list does not name it.
        if tool_name == "ToolSearch" {
            return Ok(());
        }
        if self
            .allowed_tools
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&canonical_allowed_tool_name(tool_name)))
        {
            return Err(ToolError::new(format!(
                "tool `{tool_name}` is not enabled by the current --allowedTools setting"
            )));
        }
        Ok(())
    }

    /// Prints a finished tool's result and returns what the model receives.
    /// Tool output is printed as-is: rendering it as markdown would mangle
    /// command output (`#` lines, `*`, indentation).
    pub(crate) fn report_result(
        &self,
        tool_name: &str,
        input: &str,
        result: Result<String, ToolError>,
    ) -> Result<String, ToolError> {
        match &result {
            Ok(output) => desktop_agent::emit_tool_result(tool_name, output, false),
            Err(error) => desktop_agent::emit_tool_result(tool_name, &error.to_string(), true),
        }
        if self.emit_output {
            runtime::turn_keys::screen::focus_write(
                format!(
                    "{}\r\n",
                    focus_tool_summary(tool_name, input, result.is_ok())
                )
                .as_bytes(),
            );
        }
        match result {
            Ok(output) => {
                let is_read = matches!(tool_name, "read_file" | "Read");
                if !self.emit_output && !is_read {
                    // An engine turn draws the call itself, from the raw
                    // output (the model gets the condensed text below).
                    live_engine::keep_raw_result(tool_name, input, &output);
                }
                if self.emit_output && !is_read {
                    print_foldable(|| format_tool_result(tool_name, &output, false));
                }
                if matches!(
                    tool_name,
                    "write_file" | "Write" | "edit_file" | "Edit" | "NotebookEdit"
                ) {
                    diff_panel::refresh();
                }
                // read_file pages itself at line boundaries, sized to the
                // model's window; the flat cap would cut it mid-line again.
                let for_model = if is_read {
                    let budget =
                        read_file_budget(answering_model(self.model.as_deref()).as_deref());
                    let text = self
                        .outline_instead(input, &output, budget)
                        .unwrap_or_else(|| read_file_result_for_model(output, budget));
                    // What the model got (a page, or the outline), not the
                    // whole file the tool read: the display said "lines
                    // 1-1049" for a page that held 1-465.
                    if self.emit_output {
                        print_foldable(|| mark_first_result_line(&format_read_text_result(&text)));
                    }
                    text
                } else {
                    cap_tool_result_to(
                        tool_result_for_model(tool_name, output),
                        tool_output_budget(answering_model(self.model.as_deref()).as_deref()),
                    )
                };
                Ok(self.note_repeated_call(tool_name, input, for_model))
            }
            Err(error) => {
                if self.emit_output {
                    let error = error.to_string();
                    print_foldable(|| format_tool_result(tool_name, &error, true));
                }
                Err(error)
            }
        }
    }
}

/// WebFetch's page text as plain text with the HTTP status, instead of a JSON
/// string whose every newline is an escaped `\n`.
/// Smallest and largest `read_file` page, in characters.
pub(crate) const MIN_READ_FILE_PAGE_CHARS: usize = 4_000;
pub(crate) const MAX_READ_FILE_PAGE_CHARS: usize = 100_000;

/// How many characters one `read_file` result may hold; `None` sends files
/// whole. Only capped when `CLAW_TOOL_RESULT_MAX_CHARS` is set (the local
/// launcher sets it). Then a page is about a quarter of the model's window
/// (a token is roughly 4 characters), so a large-context machine reads a
/// whole source file at once instead of in 12k pieces; without a known
/// window it falls back to `CLAW_TOOL_RESULT_MAX_CHARS`.
pub(crate) fn read_file_budget(model: Option<&str>) -> Option<usize> {
    read_file_budget_from(
        tool_result_max_chars(),
        model.and_then(known_context_window),
    )
}

pub(crate) fn read_file_budget_from(
    configured: Option<usize>,
    window_tokens: Option<u32>,
) -> Option<usize> {
    let configured = configured?;
    Some(window_tokens.map_or(configured, |window| {
        // One character per window token (a page of ~a quarter of the
        // window). A small window spends half of itself on the system prompt,
        // tools and reply, so a page there is half that: a whole 32k-window
        // page of a large file forced a compaction that dropped it again.
        let page = if window <= DEFER_TOOLS_WINDOW {
            window as usize / 2
        } else {
            window as usize
        };
        page.clamp(MIN_READ_FILE_PAGE_CHARS, MAX_READ_FILE_PAGE_CHARS)
    }))
}

/// `CLAW_TOOL_RESULT_MAX_CHARS`, when set to a positive number.
pub(crate) fn tool_result_max_chars() -> Option<usize> {
    env::var("CLAW_TOOL_RESULT_MAX_CHARS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|max| *max > 0)
}

/// Marks a `read_file` result that is an outline, not the file's text.
pub(crate) const READ_OUTLINE_NOTE: &str = "so here is its outline instead of its first page";

/// For a read of a whole file (no `offset`, `limit` or `pages`) that does not
/// fit in one page: the lines that start its functions, types and sections,
/// numbered, instead of the first page. The model then reads the part it
/// needs. Paging through the whole file instead cost a 32k window all of
/// itself (37k characters for a 1,000-line file); compaction dropped it, and
/// the model read it all again, nine times in one run. Claude Code refuses
/// such a read and points at offset/limit and grep; the outline also says
/// where things are. `None` when the file fits, or has too few such lines
/// for an outline to help.
pub(crate) fn read_file_outline_for_model(
    input: &str,
    output: &str,
    max_chars: Option<usize>,
) -> Option<String> {
    const MAX_ENTRIES: usize = 150;
    const MAX_ENTRY_CHARS: usize = 110;
    let max_chars = max_chars?;
    let input = serde_json::from_str::<serde_json::Value>(input).ok()?;
    if ["offset", "limit", "pages", "sheet", "range"]
        .iter()
        .any(|key| input.get(*key).is_some_and(|value| !value.is_null()))
    {
        return None;
    }
    let parsed = serde_json::from_str::<serde_json::Value>(output).ok()?;
    let file = &parsed["file"];
    let (Some("text"), Some(path), Some(content)) = (
        parsed["type"].as_str(),
        file["filePath"].as_str(),
        file["content"].as_str(),
    ) else {
        return None;
    };
    if content.len() <= max_chars {
        return None;
    }
    let markdown = path.ends_with(".md") || path.ends_with(".markdown");
    let entries = content
        .split('\n')
        .enumerate()
        .filter(|(_, line)| outline_line(line, markdown))
        .collect::<Vec<_>>();
    if entries.len() < 3 {
        return None;
    }
    let total_lines = content.split('\n').count();
    let mut text = format!(
        "[{path}: {total_lines} lines, {} characters: more than one read_file page ({max_chars} \
         characters), {READ_OUTLINE_NOTE}. Read the part you need with offset and limit \
         (offset = the line number before it, e.g. offset={} limit=120), or grep_search for a \
         name. The same call again returns the first page.]\n",
        content.len(),
        entries[entries.len() / 2].0,
    );
    for (index, line) in entries.iter().take(MAX_ENTRIES) {
        let line = line.trim_end();
        let shown = if line.chars().count() > MAX_ENTRY_CHARS {
            format!(
                "{}…",
                line.chars().take(MAX_ENTRY_CHARS).collect::<String>()
            )
        } else {
            line.to_string()
        };
        text.push_str(&format!("{}\t{shown}\n", index + 1));
    }
    if entries.len() > MAX_ENTRIES {
        text.push_str(&format!(
            "[{} more entries not shown]\n",
            entries.len() - MAX_ENTRIES
        ));
    }
    Some(text)
}

/// A line that starts a definition or section: a definition keyword at
/// most one indent deep (methods), or an unindented line that opens a C-like
/// function (`void Compositor::paintGl() {`); markdown headings in `.md`.
pub(crate) fn outline_line(line: &str, markdown: bool) -> bool {
    const KEYWORDS: &[&str] = &[
        "fn ",
        "pub fn ",
        "pub(crate) fn ",
        "async fn ",
        "pub async fn ",
        "def ",
        "async def ",
        "class ",
        "struct ",
        "pub struct ",
        "enum ",
        "pub enum ",
        "union ",
        "impl ",
        "impl<",
        "trait ",
        "pub trait ",
        "interface ",
        "type ",
        "func ",
        "function ",
        "export ",
        "namespace ",
        "mod ",
        "pub mod ",
        "template",
        "#define ",
    ];
    if markdown {
        return line.starts_with('#');
    }
    let trimmed = line.trim();
    let indent = line.len() - line.trim_start().len();
    if trimmed.is_empty() || indent > 4 {
        return false;
    }
    if [
        "//", "/*", "*", "#include", "import ", "use ", "from ", "return", "}",
    ]
    .iter()
    .any(|prefix| trimmed.starts_with(prefix))
    {
        return false;
    }
    if trimmed.ends_with(',') || (indent > 0 && trimmed.ends_with(';')) {
        return false;
    }
    let keyword = KEYWORDS.iter().any(|keyword| trimmed.starts_with(keyword));
    let c_function = indent == 0
        && trimmed.contains('(')
        && !trimmed.ends_with(';')
        && trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '~');
    keyword || c_function
}

/// Sends a text `read_file` result as plain text with a line-range header
/// instead of escaped JSON. When `max_chars` would cut the file, it is cut
/// at a line boundary and the model is told the exact `offset` to continue
/// from; a mid-line cut of the JSON left models unsure where they were, and
/// they re-read the whole file again and again.
pub(crate) fn read_file_result_for_model(output: String, max_chars: Option<usize>) -> String {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&output) else {
        return output;
    };
    let file = &parsed["file"];
    let (Some("text"), Some(path), Some(content)) = (
        parsed["type"].as_str(),
        file["filePath"].as_str(),
        file["content"].as_str(),
    ) else {
        return output;
    };
    let as_usize = |key: &str| file[key].as_u64().map_or(0, |n| n as usize);
    let (start_line, total_lines) = (as_usize("startLine").max(1), as_usize("totalLines"));
    if content.is_empty() {
        return if start_line > total_lines && total_lines > 0 {
            format!(
                "[{path}: offset {} is past the end; the file has {total_lines} lines. \
                 offset is a 0-based line number, not a character position.]",
                start_line - 1
            )
        } else {
            format!("[{path}: empty]")
        };
    }
    // The budget counts the file's text only: the line numbers and header
    // are on top. Counting them split a 16.1k-character file over a 16.4k
    // page, so the model got it in two parts and read it again for the end.
    let budget = max_chars;
    // Numbered as `cat -n` numbers them (Claude Code, opencode and hermes
    // all do): without numbers a model could not tell where a function it
    // had read was, and read the file from the top again to find it.
    let mut shown = String::new();
    let mut shown_lines = 0;
    let mut text_chars = 0;
    for line in content.split('\n') {
        if budget.is_some_and(|budget| shown_lines > 0 && text_chars + line.len() + 1 > budget) {
            break;
        }
        shown.push_str(&format!("{}\t{line}\n", start_line + shown_lines));
        text_chars += line.len() + 1;
        shown_lines += 1;
    }
    let end_line = start_line + shown_lines - 1;
    let mut text = format!("[{path}: lines {start_line}-{end_line} of {total_lines}]\n{shown}");
    if end_line < total_lines {
        text.push_str(&format!(
            "[{} more lines not shown. Continue with read_file offset={end_line}, \
             or grep_search for what you need.]",
            total_lines - end_line
        ));
    }
    text
}

/// Sends an `edit_file`/`write_file` result as a short diff. The JSON
/// carries the whole original file (and for writes the new content too),
/// which on a small context window cost thousands of tokens per edit.
pub(crate) fn file_change_result_for_model(output: String) -> String {
    const MAX_DIFF_LINES: usize = 80;
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&output) else {
        return output;
    };
    let (Some(path), Some(hunks)) = (
        parsed["filePath"].as_str(),
        parsed["structuredPatch"].as_array(),
    ) else {
        return output;
    };
    let verb = match parsed["type"].as_str() {
        Some("create") => "Created",
        Some("update") => "Wrote",
        _ => "Edited",
    };
    let mut text = format!("{verb} {path}");
    if hunks.is_empty() {
        text.push_str(" (no changes)");
        return text;
    }
    let mut shown = 0;
    let mut hidden = 0;
    for hunk in hunks {
        let lines = hunk["lines"].as_array().map_or(&[][..], Vec::as_slice);
        if shown >= MAX_DIFF_LINES {
            hidden += lines.len();
            continue;
        }
        let number = |key: &str| hunk[key].as_u64().unwrap_or(0);
        text.push_str(&format!(
            "\n@@ -{},{} +{},{} @@",
            number("oldStart"),
            number("oldLines"),
            number("newStart"),
            number("newLines")
        ));
        for line in lines {
            if shown >= MAX_DIFF_LINES {
                hidden += 1;
                continue;
            }
            text.push('\n');
            text.push_str(line.as_str().unwrap_or_default());
            shown += 1;
        }
    }
    if hidden > 0 {
        text.push_str(&format!("\n[{hidden} more diff lines not shown]"));
    }
    if let Some(note) = partial_rewrite_note(&parsed, hunks) {
        text.push('\n');
        text.push_str(&note);
    }
    text
}

/// A nudge after `write_file` replaced a sizeable existing file to change
/// only part of it. Small local models fix one compiler error by resending
/// the whole file, which costs thousands of tokens each time and drops code
/// they no longer remember; Claude Code's tool descriptions steer the same
/// way. `None` for new files, short files and real rewrites.
pub(crate) fn partial_rewrite_note(
    parsed: &serde_json::Value,
    hunks: &[serde_json::Value],
) -> Option<String> {
    const MIN_LINES: usize = 40;
    if parsed["type"].as_str() != Some("update") {
        return None;
    }
    let original_lines = parsed["originalFile"].as_str()?.lines().count();
    if original_lines < MIN_LINES {
        return None;
    }
    let removed = hunks
        .iter()
        .filter_map(|hunk| hunk["lines"].as_array())
        .flatten()
        .filter(|line| line.as_str().is_some_and(|line| line.starts_with('-')))
        .count();
    // Most of the file survived unchanged: an edit would have done.
    (removed * 2 < original_lines).then(|| {
        format!(
            "[Rewrote all {original_lines} lines to change {removed}. For partial changes to an existing file use edit_file: it sends only the change, and a full rewrite can drop code.]"
        )
    })
}

pub(crate) fn web_fetch_result_for_model(output: String) -> String {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&output) else {
        return output;
    };
    let Some(result) = parsed.get("result").and_then(serde_json::Value::as_str) else {
        return output;
    };
    let code = parsed
        .get("code")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if code == 200 {
        result.to_string()
    } else {
        let status = parsed
            .get("codeText")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        format!("[HTTP {code} {status}: the page did not load; try another URL]\n{result}")
    }
}

/// WebSearch's results as plain text: the formatted text block it already
/// builds, without the JSON wrapper and duplicated link list.
pub(crate) fn web_search_result_for_model(output: String) -> String {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&output) else {
        return output;
    };
    let texts = parsed
        .get("results")
        .and_then(serde_json::Value::as_array)
        .map(|results| {
            results
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if texts.trim().is_empty() {
        output
    } else {
        texts
    }
}

/// The bash tool returns pretty JSON (stdout as one escaped string plus ~15
/// metadata fields and the sandbox status). Local models misread that: a
/// 300-line `ps` listing becomes a single `\n`-escaped line. Send them the
/// output as plain text with only the status that matters.
pub(crate) fn tool_result_for_model(tool_name: &str, output: String) -> String {
    match tool_name {
        "bash" | "Bash" => {}
        "WebFetch" | "web_fetch" => return web_fetch_result_for_model(output),
        "WebSearch" | "web_search" => return web_search_result_for_model(output),
        "read_file" | "Read" => {
            return read_file_result_for_model(output, tool_result_max_chars());
        }
        "edit_file" | "Edit" | "write_file" | "Write" => {
            return file_change_result_for_model(output);
        }
        _ => return output,
    }
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&output) else {
        return output;
    };
    let field = |key: &str| {
        parsed
            .get(key)
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.trim().is_empty())
    };
    let mut parts = Vec::new();
    if let Some(task_id) = field("backgroundTaskId") {
        parts.push(format!(
            "[running in the background as {task_id}; read it with bash_output]"
        ));
    }
    if let Some(stdout) = field("stdout") {
        parts.push(stdout.trim_end().to_string());
    }
    if let Some(stderr) = field("stderr") {
        parts.push(format!("[stderr]\n{}", stderr.trim_end()));
    }
    match field("returnCodeInterpretation") {
        Some(status) => match status.strip_prefix("exit_code:") {
            Some(code) => parts.push(format!("[exit code {code}]")),
            None => parts.push(format!("[{status}]")),
        },
        None if parsed.get("interrupted") == Some(&serde_json::Value::Bool(true)) => {
            parts.push("[interrupted]".to_string());
        }
        None if field("backgroundTaskId").is_none() => {
            if parts.is_empty() {
                parts.push("[no output, exit code 0]".to_string());
            } else {
                parts.push("[exit code 0]".to_string());
            }
        }
        None => {}
    }
    parts.join("\n")
}

/// How long one (non-`read_file`) tool result may be; `None` leaves it
/// whole. Only capped when `CLAW_TOOL_RESULT_MAX_CHARS` is set (the local
/// launcher sets it): a local model keeps that cap, a hosted model gets a
/// quarter of its window like `read_file` ([`read_file_budget`]), so a
/// 1M-token model is not held to a small local model's 12k.
pub(crate) fn tool_output_budget(model: Option<&str>) -> Option<usize> {
    match model {
        Some(model) if !model.starts_with("local/") => read_file_budget(Some(model)),
        _ => tool_result_max_chars(),
    }
}

/// Caps what one tool call sends back to the model at
/// `CLAW_TOOL_RESULT_MAX_CHARS` (unset: no cap).
pub(crate) fn cap_tool_result_for_model(output: String) -> String {
    cap_tool_result_to(output, tool_result_max_chars())
}

/// Cuts `output` to `max_chars` (at a line end when one is near) so it
/// cannot overflow the context window. Nothing is lost: the whole output is
/// saved under `~/.claw/tool-output/` and the note tells the model where,
/// so it can page through it with read_file or search it (as opencode does).
pub(crate) fn cap_tool_result_to(output: String, max_chars: Option<usize>) -> String {
    let Some(max_chars) = max_chars else {
        return output;
    };
    if output.len() <= max_chars {
        return output;
    }
    let mut end = max_chars;
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(newline) = output[..end].rfind('\n').filter(|at| *at > end / 2) {
        end = newline;
    }
    let shown_lines = output[..end].lines().count();
    let total_lines = output.lines().count();
    let saved = save_full_tool_output(&output);
    let note = match saved {
        Some(path) => format!(
            "[output cut: showing lines 1-{shown_lines} of {total_lines} ({end} of {} \
             characters). The full output is saved in {}: read the rest with read_file \
             (offset {shown_lines}) or search it with grep_search.]",
            output.len(),
            path.display()
        ),
        None => format!(
            "[output cut: showing {end} of {} characters. Read less at once: use \
             read_file with offset/limit, grep_search, or filter command output with \
             head, tail or grep.]",
            output.len()
        ),
    };
    format!("{}\n\n{note}", &output[..end])
}

/// Writes a cut tool result to `~/.claw/tool-output/` (see
/// [`runtime::tool_spill`]). `None` when it cannot be saved.
pub(crate) fn save_full_tool_output(output: &str) -> Option<PathBuf> {
    runtime::tool_spill::save(output, "tool")
}

/// Records the current folder in `~/.claw/workspaces.txt` (once), so the
/// desktop app can list sessions started here from the terminal.
pub(crate) fn remember_workspace() {
    let Ok(cwd) = env::current_dir() else { return };
    let cwd = fs::canonicalize(&cwd).unwrap_or(cwd);
    let path = runtime::default_config_home().join("workspaces.txt");
    let known = fs::read_to_string(&path).unwrap_or_default();
    let line = cwd.display().to_string();
    if known.lines().any(|known| known == line) {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{line}");
    }
}

/// `claw desktop`: starts the desktop app (`claw-desktop`, installed next to
/// the claw binary or on PATH) detached from this terminal.
pub(crate) fn launch_desktop_app() -> Result<(), Box<dyn std::error::Error>> {
    let beside = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("claw-desktop")))
        .filter(|path| path.is_file());
    let program = beside.unwrap_or_else(|| PathBuf::from("claw-desktop"));
    let mut command = std::process::Command::new(&program);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own session, so closing the terminal does not close the app.
        command.process_group(0);
    }
    command.spawn().map_err(|error| {
        format!(
            "could not start {}: {error}. Install it with scripts/install-claw.sh",
            program.display()
        )
    })?;
    println!("Started claw desktop.");
    Ok(())
}
