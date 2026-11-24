//! How tool calls and results are shown in the terminal.

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn slash_command_completion_candidates_with_sessions(
    model: &str,
    active_session_id: Option<&str>,
    recent_session_ids: Vec<String>,
) -> Vec<String> {
    let mut completions = BTreeSet::new();

    for spec in slash_command_specs() {
        if STUB_COMMANDS.contains(&spec.name) {
            continue;
        }
        completions.insert(format!("/{}", spec.name));
        for alias in spec.aliases {
            if !STUB_COMMANDS.contains(alias) {
                completions.insert(format!("/{alias}"));
            }
        }
    }

    for candidate in [
        "/bughunter ",
        "/clear --confirm",
        "/config ",
        "/config env",
        "/config hooks",
        "/config model",
        "/config plugins",
        "/mcp ",
        "/mcp list",
        "/mcp show ",
        "/export ",
        "/issue ",
        "/model ",
        "/model opus",
        "/model sonnet",
        "/model haiku",
        "/permissions ",
        "/permissions read-only",
        "/permissions workspace-write",
        "/permissions danger-full-access",
        "/plugin list",
        "/plugin install ",
        "/plugin enable ",
        "/plugin disable ",
        "/plugin uninstall ",
        "/plugin update ",
        "/plugins list",
        "/pr ",
        "/resume ",
        "/session list",
        "/session switch ",
        "/session fork ",
        "/teleport ",
        "/ultraplan ",
        "/agents help",
        "/mcp help",
        "/skills help",
    ] {
        completions.insert(candidate.to_string());
    }

    if !model.trim().is_empty() {
        completions.insert(format!("/model {}", resolve_model_alias(model)));
        completions.insert(format!("/model {model}"));
    }

    if let Some(active_session_id) = active_session_id.filter(|value| !value.trim().is_empty()) {
        completions.insert(format!("/resume {active_session_id}"));
        completions.insert(format!("/session switch {active_session_id}"));
    }

    for session_id in recent_session_ids
        .into_iter()
        .filter(|value| !value.trim().is_empty())
        .take(10)
    {
        completions.insert(format!("/resume {session_id}"));
        completions.insert(format!("/session switch {session_id}"));
    }

    completions.into_iter().collect()
}

pub(crate) const TOOL_LABEL_STYLE: &str = "\x1b[1;36m";
pub(crate) const TOOL_BULLET_STYLE: &str = "\x1b[38;5;70m";
pub(crate) const TOOL_TITLE_STYLE: &str = "\x1b[1m";
pub(crate) const TOOL_DIM_STYLE: &str = "\x1b[38;5;245m";
pub(crate) const TOOL_ERROR_STYLE: &str = "\x1b[38;5;203m";
pub(crate) const TOOL_ADDED_STYLE: &str = "\x1b[38;5;70m";
pub(crate) const STYLE_RESET: &str = "\x1b[0m";

/// One line per tool call, Claude Code style: `● Bash(uptime)`,
/// `● Read(/etc/hosts)`. Glyphs are limited to ones FiraCode Nerd Font has
/// (no `⏺`/`⎿`), so `●` and `└` stand in for them.
/// A tool call as one line for the focus view: what ran, whether it worked,
/// and for edits the lines added and removed.
pub(crate) fn focus_tool_summary(name: &str, input: &str, ok: bool) -> String {
    let (label, detail) = tool_call_parts(name, input);
    let title = tool_display_title(label);
    let detail: String = detail
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(60)
        .collect();
    let call = if detail.trim().is_empty() {
        title
    } else {
        format!("{title}({detail})")
    };
    let value: serde_json::Value = serde_json::from_str(input).unwrap_or_default();
    let lines = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map_or(0, |text| text.lines().count())
    };
    let stat = match name {
        "edit_file" | "Edit" => format!(" +{} -{}", lines("new_string"), lines("old_string")),
        "write_file" | "Write" => format!(" +{}", lines("content")),
        _ => String::new(),
    };
    let mark = if ok {
        "\x1b[32m✓\x1b[0m"
    } else {
        "\x1b[31m✗\x1b[0m"
    };
    format!("{TOOL_BULLET_STYLE}●{STYLE_RESET} {call} {mark}\x1b[2m{stat}\x1b[0m")
}

pub(crate) fn format_tool_call_start(name: &str, input: &str) -> String {
    let (label, detail) = tool_call_parts(name, input);
    let title = tool_display_title(label);
    if detail.trim().is_empty() {
        return format!("{TOOL_BULLET_STYLE}●{STYLE_RESET} {TOOL_TITLE_STYLE}{title}{STYLE_RESET}");
    }
    format!("{TOOL_BULLET_STYLE}●{STYLE_RESET} {TOOL_TITLE_STYLE}{title}{STYLE_RESET}({detail})")
}

/// One line for a COM call: action, object, ProgID and member path, or the
/// script it runs.
pub(crate) fn com_summary(input: &str) -> String {
    let parsed: serde_json::Value = serde_json::from_str(input).unwrap_or_default();
    let field = |key: &str| parsed.get(key).and_then(serde_json::Value::as_str);
    let mut parts = vec![field("action").unwrap_or("?").to_string()];
    if let Some(object) = field("object") {
        parts.push(match field("path") {
            Some(path) => format!("{object}.{path}"),
            None => object.to_string(),
        });
    }
    for key in ["prog_id", "filter", "script"] {
        if let Some(value) = field(key) {
            parts.push(truncate_for_summary(value, 120));
        }
    }
    parts.join(" ")
}

/// One line for an X11 call: its action and what it acts on.
pub(crate) fn x11_summary(input: &str) -> String {
    let parsed: serde_json::Value = serde_json::from_str(input).unwrap_or_default();
    let field = |key: &str| parsed.get(key).filter(|value| !value.is_null());
    let mut parts = vec![field("action")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("?")
        .to_string()];
    for key in ["window", "command", "keys", "text", "x", "y", "direction"] {
        if let Some(value) = field(key) {
            let shown = value
                .as_str()
                .map_or_else(|| value.to_string(), |text| format!("{text:?}"));
            parts.push(format!("{key}={}", truncate_for_summary(&shown, 80)));
        }
    }
    parts.join(" ")
}

/// The capitalised name Claude Code shows for a tool (`bash` -> `Bash`).
pub(crate) fn tool_display_title(label: &str) -> String {
    match label {
        "bash" => "Bash".to_string(),
        "read" => "Read".to_string(),
        "write" => "Write".to_string(),
        "edit" => "Update".to_string(),
        "grep" => "Search".to_string(),
        "glob" => "Glob".to_string(),
        "web_search" => "Web Search".to_string(),
        "ask" => "Question".to_string(),
        "todos" => "Update Todos".to_string(),
        other => {
            let mut chars = other.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
    }
}

/// The activity-row label for a running tool: `Running bash · cargo test`.
pub(crate) fn tool_activity_label(name: &str, input: &str) -> String {
    let (label, detail) = tool_call_parts(name, input);
    let detail = detail.lines().next().unwrap_or_default().trim();
    if detail.is_empty() {
        format!("Running {label}")
    } else {
        format!("Running {label} · {detail}")
    }
}

/// The short tool name and one-line detail shown for a tool call.
pub(crate) fn tool_call_parts<'a>(name: &'a str, input: &str) -> (&'a str, String) {
    let parsed: serde_json::Value =
        serde_json::from_str(input).unwrap_or(serde_json::Value::String(input.to_string()));

    let (label, detail) = match name {
        "bash" | "Bash" => ("bash", format_bash_call(&parsed)),
        "read_file" | "Read" => ("read", extract_tool_path(&parsed)),
        "write_file" | "Write" => {
            let lines = parsed
                .get("content")
                .and_then(|value| value.as_str())
                .map_or(0, |content| content.lines().count());
            (
                "write",
                format!("{} ({lines} lines)", extract_tool_path(&parsed)),
            )
        }
        "edit_file" | "Edit" => ("edit", extract_tool_path(&parsed)),
        "AskUserQuestion" => (
            "ask",
            parsed
                .get("question")
                .and_then(|value| value.as_str())
                .unwrap_or("?")
                .to_string(),
        ),
        "glob_search" | "Glob" => ("glob", format_search_start(&parsed)),
        "grep_search" | "Grep" => ("grep", format_search_start(&parsed)),
        "TodoWrite" | "todo_write" => ("todos", String::new()),
        "web_search" | "WebSearch" => (
            "web_search",
            parsed
                .get("query")
                .and_then(|value| value.as_str())
                .unwrap_or("?")
                .to_string(),
        ),
        "X11" | "x11" => ("x11", x11_summary(input)),
        "COM" | "com" => ("com", com_summary(input)),
        "Download" | "download" => (
            "download",
            parsed
                .get("url")
                .and_then(|value| value.as_str())
                .unwrap_or("?")
                .to_string(),
        ),
        _ => (name, summarize_tool_payload(input)),
    };
    (label, detail)
}

/// The tool's output indented under the tool line, the first line marked
/// with `└` like Claude Code's `⎿` (errors in red).
pub(crate) fn format_tool_result(name: &str, output: &str, is_error: bool) -> String {
    mark_first_result_line(&format_tool_result_body(name, output, is_error))
}

pub(crate) const RESULT_FIRST_PREFIX: &str = "  └ ";
pub(crate) const RESULT_PREFIX: &str = "    ";

pub(crate) fn mark_first_result_line(body: &str) -> String {
    body.replacen(
        &format!("{TOOL_DIM_STYLE}{RESULT_PREFIX}"),
        &format!("{TOOL_DIM_STYLE}{RESULT_FIRST_PREFIX}"),
        1,
    )
}

pub(crate) fn format_tool_result_body(name: &str, output: &str, is_error: bool) -> String {
    if is_error {
        let summary = truncate_output_for_display(output.trim(), 6, 1_000);
        return result_block(&summary, TOOL_ERROR_STYLE);
    }

    let parsed: serde_json::Value =
        serde_json::from_str(output).unwrap_or(serde_json::Value::String(output.to_string()));
    match name {
        "bash" | "Bash" => format_bash_result(&parsed),
        "read_file" | "Read" => format_read_result(&parsed),
        "write_file" | "Write" => format_write_result(&parsed),
        "edit_file" | "Edit" => format_edit_result(&parsed),
        "glob_search" | "Glob" => format_glob_result(&parsed),
        "grep_search" | "Grep" => format_grep_result(&parsed),
        "TodoWrite" | "todo_write" => format_todo_result(&parsed),
        "ReportFindings" => format_findings_result(&parsed),
        "SendUserFile" => format_user_files_result(&parsed),
        _ => format_generic_tool_result(&parsed),
    }
}

pub(crate) const DISPLAY_TRUNCATION_NOTICE: &str = "full result preserved in session";
pub(crate) const READ_DISPLAY_MAX_LINES: usize = 6;
pub(crate) const READ_DISPLAY_MAX_CHARS: usize = 2_000;
pub(crate) const WRITE_DISPLAY_MAX_LINES: usize = 6;
pub(crate) const DIFF_DISPLAY_MAX_LINES: usize = 16;
pub(crate) const TOOL_OUTPUT_DISPLAY_MAX_LINES: usize = 12;
pub(crate) const TOOL_OUTPUT_DISPLAY_MAX_CHARS: usize = 4_000;

/// Indents every line of `text` under the tool line, in `style`;
/// `format_tool_result` turns the first indent into `└`.
pub(crate) fn result_block(text: &str, style: &str) -> String {
    let text = if text.trim().is_empty() {
        "(no output)"
    } else {
        text
    };
    text.lines()
        .map(|line| {
            format!("{TOOL_DIM_STYLE}{RESULT_PREFIX}{STYLE_RESET}{style}{line}{STYLE_RESET}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn extract_tool_path(parsed: &serde_json::Value) -> String {
    parsed
        .get("file_path")
        .or_else(|| parsed.get("filePath"))
        .or_else(|| parsed.get("path"))
        .and_then(|value| value.as_str())
        .unwrap_or("?")
        .to_string()
}

pub(crate) fn format_search_start(parsed: &serde_json::Value) -> String {
    let pattern = parsed
        .get("pattern")
        .and_then(|value| value.as_str())
        .unwrap_or("?");
    let scope = parsed
        .get("path")
        .and_then(|value| value.as_str())
        .unwrap_or(".");
    format!("{pattern} {TOOL_DIM_STYLE}in {scope}{STYLE_RESET}")
}

pub(crate) fn format_bash_call(parsed: &serde_json::Value) -> String {
    let command = parsed
        .get("command")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    // Up to three lines of the command, aligned under the first.
    let lines = command.lines().collect::<Vec<_>>();
    let mut shown = lines
        .iter()
        .take(if full_display() { usize::MAX } else { 3 })
        .map(|line| truncate_for_summary(line, 160))
        .collect::<Vec<_>>()
        .join("\n       ");
    if lines.len() > 3 && !full_display() {
        shown.push_str(&format!(
            "\n       {TOOL_DIM_STYLE}... +{} lines{STYLE_RESET}",
            lines.len() - 3
        ));
    }
    shown
}

pub(crate) fn first_visible_line(text: &str) -> &str {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(text)
}

/// The todo list as a checklist, like Claude Code's: `[x]` done (dim),
/// `[>]` in progress (bold), `[ ]` pending.
pub(crate) fn format_todo_result(parsed: &serde_json::Value) -> String {
    let Some(todos) = parsed.get("newTodos").and_then(serde_json::Value::as_array) else {
        return format_generic_tool_result(parsed);
    };
    if todos.is_empty() {
        return result_block("(todo list cleared)", TOOL_DIM_STYLE);
    }
    todos
        .iter()
        .map(|todo| {
            let content = todo
                .get("content")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            let (mark, style) = match todo.get("status").and_then(serde_json::Value::as_str) {
                Some("completed") => ("[x]", TOOL_DIM_STYLE),
                Some("in_progress") => ("[>]", TOOL_TITLE_STYLE),
                _ => ("[ ]", ""),
            };
            result_block(&format!("{mark} {content}"), style)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn format_bash_result(parsed: &serde_json::Value) -> String {
    let mut blocks = Vec::new();
    if let Some(task_id) = parsed
        .get("backgroundTaskId")
        .and_then(|value| value.as_str())
    {
        blocks.push(result_block(
            &format!("running in the background ({task_id})"),
            "",
        ));
    }
    let text = |key: &str| {
        parsed
            .get(key)
            .and_then(|value| value.as_str())
            .filter(|text| !text.trim().is_empty())
            .map(|text| {
                truncate_output_for_display(
                    text,
                    TOOL_OUTPUT_DISPLAY_MAX_LINES,
                    TOOL_OUTPUT_DISPLAY_MAX_CHARS,
                )
            })
    };
    if let Some(stdout) = text("stdout") {
        blocks.push(result_block(&stdout, ""));
    }
    if let Some(stderr) = text("stderr") {
        blocks.push(result_block(&stderr, TOOL_ERROR_STYLE));
    }
    if let Some(status) = parsed
        .get("returnCodeInterpretation")
        .and_then(|value| value.as_str())
        .filter(|status| !status.is_empty() && !status.contains("success"))
    {
        let status = status
            .strip_prefix("exit_code:")
            .map_or_else(|| status.to_string(), |code| format!("exit code {code}"));
        blocks.push(result_block(&status, TOOL_ERROR_STYLE));
    }
    if blocks.is_empty() {
        blocks.push(result_block("", ""));
    }
    blocks.join("\n")
}

pub(crate) fn format_read_result(parsed: &serde_json::Value) -> String {
    let file = parsed.get("file").unwrap_or(parsed);
    let path = extract_tool_path(file);
    let number = |key: &str| file.get(key).and_then(serde_json::Value::as_u64);
    let start_line = number("startLine").unwrap_or(1);
    let num_lines = number("numLines").unwrap_or(0);
    let total_lines = number("totalLines").unwrap_or(num_lines);
    let content = file
        .get("content")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let end_line = start_line.saturating_add(num_lines.saturating_sub(1));

    let header = format!(
        "read {path} (lines {start_line}-{} of {total_lines})",
        end_line.max(start_line)
    );
    let preview =
        truncate_output_for_display(content, READ_DISPLAY_MAX_LINES, READ_DISPLAY_MAX_CHARS);
    format!(
        "{}\n{}",
        result_block(&header, TOOL_DIM_STYLE),
        result_block(&preview, "")
    )
}

/// A `read_file` result as the model got it ("[path: lines a-b of n]" or an
/// outline): its first line as the header, then a short preview.
pub(crate) fn format_read_text_result(text: &str) -> String {
    let (header, body) = text.split_once('\n').unwrap_or((text, ""));
    let header = header.trim_start_matches('[').trim_end_matches(']');
    // An outline's header carries instructions for the model; show its
    // first part ("path: N lines, C characters") and say what it is.
    let outline;
    let header = match header.split_once(": more than one read_file page") {
        Some((head, _)) => {
            outline = format!("{head} (outline)");
            outline.as_str()
        }
        None => header,
    };
    let preview = truncate_output_for_display(body, READ_DISPLAY_MAX_LINES, READ_DISPLAY_MAX_CHARS);
    format!(
        "{}\n{}",
        result_block(&format!("read {header}"), TOOL_DIM_STYLE),
        result_block(&preview, "")
    )
}

pub(crate) fn format_write_result(parsed: &serde_json::Value) -> String {
    let path = extract_tool_path(parsed);
    let kind = parsed
        .get("type")
        .and_then(|value| value.as_str())
        .unwrap_or("write");
    let content = parsed
        .get("content")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    if kind == "create" {
        // Like Claude Code: the line count, then the start of the file.
        let header = result_block(
            &format!("Wrote {} lines to {path}", content.lines().count()),
            TOOL_DIM_STYLE,
        );
        if content.trim().is_empty() {
            return header;
        }
        let preview = diff_view::Hunk {
            old_start: 0,
            new_start: 1,
            lines: content.lines().map(|line| format!(" {line}")).collect(),
        };
        return format!(
            "{header}\n{}",
            inline_diff_rows(&[preview], &path, WRITE_DISPLAY_MAX_LINES)
        );
    }
    format_patch_result(parsed, &path, false)
}

/// `Added 3 lines, removed 1 line` and the numbered, coloured diff, from
/// the structured patch when the tool returned one, otherwise from the old
/// and new strings.
pub(crate) fn format_edit_result(parsed: &serde_json::Value) -> String {
    let path = extract_tool_path(parsed);
    let replace_all = parsed
        .get("replaceAll")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    format_patch_result(parsed, &path, replace_all)
}

pub(crate) fn format_patch_result(
    parsed: &serde_json::Value,
    path: &str,
    replace_all: bool,
) -> String {
    let text = |key: &str| {
        parsed
            .get(key)
            .and_then(|value| value.as_str())
            .unwrap_or_default()
    };
    let mut hunks = parsed
        .get("structuredPatch")
        .map(diff_view::Hunk::from_structured_patch)
        .unwrap_or_default();
    if hunks.iter().all(|hunk| hunk.lines.is_empty()) && !text("oldString").is_empty() {
        hunks = vec![diff_view::Hunk {
            old_start: 1,
            new_start: 1,
            lines: text("oldString")
                .lines()
                .map(|line| format!("-{line}"))
                .chain(text("newString").lines().map(|line| format!("+{line}")))
                .collect(),
        }];
    }
    let (added, removed) = diff_view::line_counts(&hunks);
    let header = result_block(
        &format!(
            "{}{}",
            diff_view::change_summary(added, removed),
            if replace_all { ", all occurrences" } else { "" }
        ),
        TOOL_DIM_STYLE,
    );
    if hunks.is_empty() {
        return header;
    }
    format!(
        "{header}\n{}",
        inline_diff_rows(&hunks, path, DIFF_DISPLAY_MAX_LINES)
    )
}

/// Diff rows under a tool line, as wide as the conversation. The padding
/// is no-break spaces: the margin writer drops trailing plain spaces, and
/// the coloured backgrounds must run to the end of the row.
pub(crate) fn inline_diff_rows(hunks: &[diff_view::Hunk], path: &str, max_rows: usize) -> String {
    let width = diff_panel::output_cols_with_panel()
        .unwrap_or(100)
        .saturating_sub(2 * render::OUTPUT_MARGIN)
        .max(40);
    diff_view::render(
        hunks,
        diff_view::Layout {
            width,
            indent: RESULT_PREFIX.len(),
            path,
            max_rows: (!full_display()).then_some(max_rows),
        },
    )
    .iter()
    .map(|row| keep_trailing_spaces(row))
    .collect::<Vec<_>>()
    .join("\n")
}

/// Turns the spaces at the end of `row` (before its final reset) into
/// no-break spaces.
pub(crate) fn keep_trailing_spaces(row: &str) -> String {
    let body = row.strip_suffix(STYLE_RESET).unwrap_or(row);
    let kept = body.trim_end_matches(' ');
    let padding = body.len() - kept.len();
    format!("{kept}{}{STYLE_RESET}", "\u{a0}".repeat(padding))
}

/// Review findings as a numbered list: where, what, and how it fails.
pub(crate) fn format_findings_result(parsed: &serde_json::Value) -> String {
    let findings = parsed
        .get("findings")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    if findings.is_empty() {
        return result_block("No findings", TOOL_DIM_STYLE);
    }
    let text = |finding: &serde_json::Value, key: &str| {
        finding
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let mut lines = vec![result_block(
        &format!(
            "{} finding{}",
            findings.len(),
            if findings.len() == 1 { "" } else { "s" }
        ),
        TOOL_DIM_STYLE,
    )];
    for (index, finding) in findings.iter().enumerate() {
        let location = match finding.get("line").and_then(serde_json::Value::as_i64) {
            Some(line) => format!("{}:{line}", text(finding, "file")),
            None => text(finding, "file"),
        };
        let tags: Vec<String> = ["category", "verdict", "outcome"]
            .iter()
            .map(|key| text(finding, key))
            .filter(|tag| !tag.is_empty())
            .collect();
        let tags = if tags.is_empty() {
            String::new()
        } else {
            format!(" {TOOL_DIM_STYLE}[{}]{STYLE_RESET}", tags.join(", "))
        };
        lines.push(format!(
            "{RESULT_PREFIX}{}. \x1b[1m{location}\x1b[0m{tags}",
            index + 1
        ));
        lines.push(format!("{RESULT_PREFIX}   {}", text(finding, "summary")));
        lines.push(format!(
            "{RESULT_PREFIX}   {TOOL_DIM_STYLE}fails when: {}{STYLE_RESET}",
            text(finding, "failure_scenario")
        ));
    }
    lines.join("\n")
}

/// Files handed to the user: path, size, and whether they were opened.
pub(crate) fn format_user_files_result(parsed: &serde_json::Value) -> String {
    let mut lines = Vec::new();
    if let Some(caption) = parsed.get("caption").and_then(serde_json::Value::as_str) {
        lines.push(result_block(caption, ""));
    }
    for file in parsed
        .get("files")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let path = file
            .get("path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("?");
        let bytes = file
            .get("bytes")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let opened = file
            .get("opened")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        lines.push(result_block(
            &format!(
                "→ {path} ({bytes} bytes){}",
                if opened { ", opened" } else { "" }
            ),
            TOOL_ADDED_STYLE,
        ));
    }
    lines.join("\n")
}

pub(crate) fn format_glob_result(parsed: &serde_json::Value) -> String {
    let num_files = parsed
        .get("numFiles")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let filenames = parsed
        .get("filenames")
        .and_then(|value| value.as_array())
        .map(|files| {
            files
                .iter()
                .filter_map(|value| value.as_str())
                .take(8)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let header = result_block(&format!("{num_files} files"), TOOL_DIM_STYLE);
    if filenames.is_empty() {
        header
    } else {
        format!("{header}\n{}", result_block(&filenames, ""))
    }
}

pub(crate) fn format_grep_result(parsed: &serde_json::Value) -> String {
    let number = |key: &str| {
        parsed
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    let content = parsed
        .get("content")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let filenames = parsed
        .get("filenames")
        .and_then(|value| value.as_array())
        .map(|files| {
            files
                .iter()
                .filter_map(|value| value.as_str())
                .take(8)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let header = result_block(
        &format!(
            "{} matches in {} files",
            number("numMatches"),
            number("numFiles")
        ),
        TOOL_DIM_STYLE,
    );
    let body = if content.trim().is_empty() {
        filenames
    } else {
        truncate_output_for_display(
            content,
            TOOL_OUTPUT_DISPLAY_MAX_LINES,
            TOOL_OUTPUT_DISPLAY_MAX_CHARS,
        )
    };
    if body.is_empty() {
        header
    } else {
        format!("{header}\n{}", result_block(&body, ""))
    }
}

pub(crate) fn format_generic_tool_result(parsed: &serde_json::Value) -> String {
    let rendered_output = match parsed {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => String::new(),
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
            serde_json::to_string_pretty(parsed).unwrap_or_else(|_| parsed.to_string())
        }
        _ => parsed.to_string(),
    };
    let preview = truncate_output_for_display(
        &rendered_output,
        TOOL_OUTPUT_DISPLAY_MAX_LINES,
        TOOL_OUTPUT_DISPLAY_MAX_CHARS,
    );
    result_block(&preview, "")
}

pub(crate) fn summarize_tool_payload(payload: &str) -> String {
    let compact = match serde_json::from_str::<serde_json::Value>(payload) {
        Ok(value) => value.to_string(),
        Err(_) => payload.trim().to_string(),
    };
    truncate_for_summary(&compact, 96)
}

thread_local! {
    /// Set while the full form of collapsible output is rendered (see
    /// [`print_foldable`]): display truncation is off.
    static FULL_DISPLAY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn full_display() -> bool {
    FULL_DISPLAY.with(std::cell::Cell::get)
}

/// `render` with display truncation off.
pub(crate) fn render_full(render: impl Fn() -> String) -> String {
    FULL_DISPLAY.with(|flag| flag.set(true));
    let full = render();
    FULL_DISPLAY.with(|flag| flag.set(false));
    full
}

pub(crate) const EXPAND_HINT: &str = "(ctrl+o to expand)";

/// `render`'s output as a fold in full-screen mode: its short form, and its
/// untruncated form shown instead on a click or Ctrl+O. Without full-screen
/// mode, or when nothing was cut, just the short form.
pub(crate) fn foldable(render: impl Fn() -> String) -> (String, Option<String>) {
    let brief = render();
    if !runtime::turn_keys::screen::active() {
        return (brief, None);
    }
    let full = render_full(render);
    if full == brief {
        return (brief, None);
    }
    let brief = format!("{brief} {TOOL_DIM_STYLE}{EXPAND_HINT}{STYLE_RESET}");
    (brief, Some(full))
}

/// Writes `brief`, with `full` as its expanded form when given. Both are
/// written as whole lines.
pub(crate) fn write_folded(
    out: &mut (impl Write + ?Sized),
    brief: &str,
    full: Option<&str>,
) -> io::Result<()> {
    use runtime::turn_keys::screen;
    let Some(full) = full else {
        writeln!(out, "{brief}")?;
        return out.flush();
    };
    out.flush()?;
    screen::fold_begin();
    writeln!(out, "{brief}")?;
    out.flush()?;
    screen::fold_full();
    writeln!(out, "{full}")?;
    out.flush()?;
    screen::fold_end();
    Ok(())
}

/// [`render::print_with_margins`] for collapsible output (see [`foldable`]).
pub(crate) fn print_foldable(render: impl Fn() -> String) {
    let (brief, full) = foldable(render);
    let mut out = render::MarginWriter::for_stdout(io::stdout());
    let _ = write_folded(&mut out, &brief, full.as_deref());
}

pub(crate) fn truncate_for_summary(value: &str, limit: usize) -> String {
    if full_display() {
        return value.to_string();
    }
    let mut chars = value.chars();
    let truncated = chars.by_ref().take(limit).collect::<String>();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

pub(crate) fn truncate_output_for_display(
    content: &str,
    max_lines: usize,
    max_chars: usize,
) -> String {
    let original = content.trim_end_matches('\n');
    if original.is_empty() {
        return String::new();
    }
    if full_display() {
        return original.to_string();
    }

    let total_lines = original.lines().count();
    let mut preview_lines = Vec::new();
    let mut used_chars = 0usize;
    let mut truncated = false;

    for (index, line) in original.lines().enumerate() {
        if index >= max_lines {
            truncated = true;
            break;
        }

        let newline_cost = usize::from(!preview_lines.is_empty());
        let available = max_chars.saturating_sub(used_chars + newline_cost);
        if available == 0 {
            truncated = true;
            break;
        }

        let line_chars = line.chars().count();
        if line_chars > available {
            preview_lines.push(line.chars().take(available).collect::<String>());
            truncated = true;
            break;
        }

        preview_lines.push(line.to_string());
        used_chars += newline_cost + line_chars;
    }

    let mut preview = preview_lines.join("\n");
    if truncated {
        let hidden = total_lines.saturating_sub(preview_lines.len());
        if !preview.is_empty() {
            preview.push('\n');
        }
        if hidden > 0 {
            preview.push_str(&format!(
                "... +{hidden} lines ({DISPLAY_TRUNCATION_NOTICE})"
            ));
        } else {
            preview.push_str(&format!("... ({DISPLAY_TRUNCATION_NOTICE})"));
        }
    }
    preview
}
