//! Runners of bash, the file tools and PowerShell, with their permission and workspace checks.

#[allow(clippy::wildcard_imports)]
use super::*;

/// Classify bash command permission based on command type and path.
/// ROADMAP #50: Read-only commands targeting CWD paths get `WorkspaceWrite`,
/// all others remain `DangerFullAccess`.
pub(crate) fn classify_bash_permission(command: &str) -> PermissionMode {
    // Read-only commands that are safe when targeting workspace paths
    const READ_ONLY_COMMANDS: &[&str] = &[
        "cat", "head", "tail", "less", "more", "ls", "ll", "dir", "find", "test", "[", "[[",
        "grep", "rg", "awk", "sed", "file", "stat", "readlink", "wc", "sort", "uniq", "cut", "tr",
        "pwd", "echo", "printf",
    ];

    // Get the base command (first word before any args or pipes)
    let base_cmd = command.split_whitespace().next().unwrap_or("");
    let base_cmd = base_cmd.split('|').next().unwrap_or("").trim();
    let base_cmd = base_cmd.split(';').next().unwrap_or("").trim();
    let base_cmd = base_cmd.split('>').next().unwrap_or("").trim();
    let base_cmd = base_cmd.split('<').next().unwrap_or("").trim();

    // Check if it's a read-only command
    let cmd_name = base_cmd.split('/').next_back().unwrap_or(base_cmd);
    let is_read_only = READ_ONLY_COMMANDS.contains(&cmd_name);

    if !is_read_only {
        return PermissionMode::DangerFullAccess;
    }

    // Check if any path argument is outside workspace
    // Simple heuristic: check for absolute paths not starting with CWD
    if has_dangerous_paths(command) {
        return PermissionMode::DangerFullAccess;
    }

    PermissionMode::WorkspaceWrite
}

/// Check if command has dangerous paths (outside workspace).
pub(crate) fn has_dangerous_paths(command: &str) -> bool {
    // Look for absolute paths
    let tokens: Vec<&str> = command.split_whitespace().collect();
    let cwd = std::env::current_dir()
        .ok()
        .map(|cwd| cwd.canonicalize().unwrap_or(cwd));

    for token in tokens {
        let token = token.trim_matches(|ch: char| {
            matches!(
                ch,
                '"' | '\'' | '`' | ',' | ';' | ')' | '(' | '[' | ']' | '{' | '}'
            )
        });
        // Skip flags/options
        if token.starts_with('-') {
            continue;
        }

        if token.contains('$') {
            return true;
        }

        if looks_like_windows_absolute_path(token) {
            return true;
        }

        // Check for absolute paths
        if token.starts_with('/') || token.starts_with("~/") {
            // Check if it's within CWD
            let path =
                PathBuf::from(token.replace('~', &std::env::var("HOME").unwrap_or_default()));
            if let Some(cwd) = cwd.as_ref() {
                let resolved = path.canonicalize().unwrap_or(path);
                if !resolved.starts_with(cwd) {
                    return true; // Path outside workspace
                }
            }
        }

        // Check for parent directory traversal that escapes workspace
        if token.contains("../..") || token.starts_with("../") && !token.starts_with("./") {
            return true;
        }

        if let Some(cwd) = cwd.as_ref() {
            if token.starts_with('.') || token.contains('/') || Path::new(token).exists() {
                let candidate = if Path::new(token).is_absolute() {
                    PathBuf::from(token)
                } else {
                    cwd.join(token)
                };
                if let Ok(canonical) = candidate.canonicalize() {
                    if !canonical.starts_with(cwd) {
                        return true;
                    }
                }
            }
        }
    }

    false
}

pub(crate) fn looks_like_windows_absolute_path(token: &str) -> bool {
    let bytes = token.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\'))
        || token.starts_with(r"\\")
}

pub(crate) fn run_bash(input: BashCommandInput) -> Result<String, String> {
    if let Some(output) = workspace_test_branch_preflight(&input.command) {
        return serde_json::to_string_pretty(&output).map_err(|error| error.to_string());
    }
    serde_json::to_string_pretty(&execute_bash(input).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}

pub(crate) fn workspace_test_branch_preflight(command: &str) -> Option<BashCommandOutput> {
    if !is_workspace_test_command(command) {
        return None;
    }

    let branch = git_stdout(&["branch", "--show-current"])?;
    let main_ref = resolve_main_ref(&branch)?;
    let freshness = check_freshness(&branch, &main_ref);
    match freshness {
        BranchFreshness::Fresh => None,
        BranchFreshness::Stale {
            commits_behind,
            missing_fixes,
        } => Some(branch_divergence_output(
            command,
            &branch,
            &main_ref,
            commits_behind,
            None,
            &missing_fixes,
        )),
        BranchFreshness::Diverged {
            ahead,
            behind,
            missing_fixes,
        } => Some(branch_divergence_output(
            command,
            &branch,
            &main_ref,
            behind,
            Some(ahead),
            &missing_fixes,
        )),
    }
}

pub(crate) fn is_workspace_test_command(command: &str) -> bool {
    let normalized = normalize_shell_command(command);
    [
        "cargo test --workspace",
        "cargo test --all",
        "cargo nextest run --workspace",
        "cargo nextest run --all",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
}

pub(crate) fn normalize_shell_command(command: &str) -> String {
    command
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

pub(crate) fn resolve_main_ref(branch: &str) -> Option<String> {
    let has_local_main = git_ref_exists("main");
    let has_remote_main = git_ref_exists("origin/main");

    if branch == "main" && has_remote_main {
        Some("origin/main".to_string())
    } else if has_local_main {
        Some("main".to_string())
    } else if has_remote_main {
        Some("origin/main".to_string())
    } else {
        None
    }
}

pub(crate) fn git_ref_exists(reference: &str) -> bool {
    Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .is_ok_and(|output| output.status.success())
}

pub(crate) fn git_stdout(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!stdout.is_empty()).then_some(stdout)
}

pub(crate) fn branch_divergence_output(
    command: &str,
    branch: &str,
    main_ref: &str,
    commits_behind: usize,
    commits_ahead: Option<usize>,
    missing_fixes: &[String],
) -> BashCommandOutput {
    let relation = commits_ahead.map_or_else(
        || format!("is {commits_behind} commit(s) behind"),
        |ahead| format!("has diverged ({ahead} ahead, {commits_behind} behind)"),
    );
    let missing_summary = if missing_fixes.is_empty() {
        "(none surfaced)".to_string()
    } else {
        missing_fixes.join("; ")
    };
    let stderr = format!(
        "branch divergence detected before workspace tests: `{branch}` {relation} `{main_ref}`. Missing commits: {missing_summary}. Merge or rebase `{main_ref}` before re-running `{command}`."
    );

    BashCommandOutput {
        stdout: String::new(),
        stderr: stderr.clone(),
        raw_output_path: None,
        interrupted: false,
        is_image: None,
        background_task_id: None,
        backgrounded_by_user: None,
        assistant_auto_backgrounded: None,
        dangerously_disable_sandbox: None,
        return_code_interpretation: Some("preflight_blocked:branch_divergence".to_string()),
        no_output_expected: Some(false),
        structured_content: Some(vec![serde_json::to_value(
            LaneEvent::new(
                LaneEventName::BranchStaleAgainstMain,
                LaneEventStatus::Blocked,
                iso8601_now(),
            )
            .with_failure_class(LaneFailureClass::BranchDivergence)
            .with_detail(stderr.clone())
            .with_data(json!({
                "branch": branch,
                "mainRef": main_ref,
                "commitsBehind": commits_behind,
                "commitsAhead": commits_ahead,
                "missingCommits": missing_fixes,
                "blockedCommand": command,
                "recommendedAction": format!("merge or rebase {main_ref} before workspace tests")
            })),
        )
        .expect("lane event should serialize")]),
        persisted_output_path: None,
        persisted_output_size: None,
        sandbox_status: None,
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_read_file(input: ReadFileInput) -> Result<String, String> {
    let workspace = tool_workspace(&input.path, false)?;
    if let Some(output) = read_document_file(&input, &workspace)? {
        note_file_seen(&input.path);
        return to_pretty_json(output);
    }
    let output = read_file_in_workspace(&input.path, input.offset, input.limit, &workspace)
        .map_err(io_to_string)?;
    note_file_seen(&input.path);
    to_pretty_json(output)
}

/// Largest document `read_file` will open.
pub(crate) const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;

/// Canonical form of a document path, rejecting paths outside `workspace`.
pub(crate) fn document_path_in_workspace(
    path: &str,
    workspace: &Path,
    allow_missing: bool,
) -> Result<PathBuf, String> {
    let absolute = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path)
    };
    let resolved = match absolute.canonicalize() {
        Ok(canonical) => canonical,
        Err(error) if !allow_missing => return Err(format!("{}: {error}", absolute.display())),
        Err(_) => {
            let name = absolute
                .file_name()
                .ok_or_else(|| format!("invalid path: {path}"))?;
            absolute
                .parent()
                .and_then(|parent| parent.canonicalize().ok())
                .map_or_else(|| absolute.clone(), |parent| parent.join(name))
        }
    };
    let root = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    if !resolved.starts_with(&root) {
        return Err(format!(
            "path {} escapes workspace boundary {}",
            resolved.display(),
            root.display()
        ));
    }
    Ok(resolved)
}

/// Renders Office documents, PDFs and notebooks for `read_file`; `None` for
/// plain files (and notebooks that are not nbformat 4).
pub(crate) fn read_document_file(
    input: &ReadFileInput,
    workspace: &Path,
) -> Result<Option<runtime::ReadFileOutput>, String> {
    if documents::DocumentKind::from_path(Path::new(&input.path)).is_none() {
        return Ok(None);
    }
    let path = document_path_in_workspace(&input.path, workspace, false)?;
    let size = std::fs::metadata(&path)
        .map_err(|error| error.to_string())?
        .len();
    if size > MAX_DOCUMENT_BYTES {
        return Err(format!(
            "document is too large ({size} bytes, max {MAX_DOCUMENT_BYTES} bytes)"
        ));
    }
    let options = documents::ReadOptions {
        sheet: input.sheet.clone(),
        range: input.range.clone(),
        max_rows: None,
        formulas: input.formulas.unwrap_or(false),
        pages: input.pages.clone(),
    };
    let Some(text) = documents::read_document(&path, &options)? else {
        return Ok(None);
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = input.offset.unwrap_or(0).min(lines.len());
    let end = input.limit.map_or(lines.len(), |limit| {
        start.saturating_add(limit).min(lines.len())
    });
    Ok(Some(runtime::ReadFileOutput {
        kind: "document".to_string(),
        file: runtime::TextFilePayload {
            file_path: path.to_string_lossy().into_owned(),
            content: lines[start..end].join("\n"),
            num_lines: end - start,
            start_line: start + 1,
            total_lines: lines.len(),
        },
    }))
}

pub(crate) fn document_write_result(
    path: &Path,
    existed: bool,
    summary: &str,
) -> Result<String, String> {
    to_pretty_json(json!({
        "type": if existed { "update" } else { "create" },
        "filePath": path.to_string_lossy(),
        "summary": summary,
    }))
}

pub(crate) fn run_write_docx(input: &WriteDocxInput) -> Result<String, String> {
    if !input.path.to_ascii_lowercase().ends_with(".docx") {
        return Err("Path must end with .docx".to_string());
    }
    let workspace = tool_workspace(&input.path, true)?;
    let path = document_path_in_workspace(&input.path, &workspace, true)?;
    let existed = path.exists();
    let letter = input
        .page_size
        .as_deref()
        .is_some_and(|size| size.eq_ignore_ascii_case("letter"));
    documents::write_docx(&path, &input.markdown, input.title.as_deref(), letter)?;
    let kb = std::fs::metadata(&path).map_or(0, |m| m.len() / 1024);
    document_write_result(
        &path,
        existed,
        &format!(
            "{} {} ({kb} KB).",
            if existed { "Overwrote" } else { "Created" },
            path.display()
        ),
    )
}

pub(crate) fn run_write_pptx(input: &WritePptxInput) -> Result<String, String> {
    if !input.path.to_ascii_lowercase().ends_with(".pptx") {
        return Err("Path must end with .pptx".to_string());
    }
    let workspace = tool_workspace(&input.path, true)?;
    let path = document_path_in_workspace(&input.path, &workspace, true)?;
    let slides = input
        .slides
        .iter()
        .map(|slide| {
            let image = slide
                .image
                .as_deref()
                .map(|image| {
                    let root = tool_workspace(image, false)?;
                    document_path_in_workspace(image, &root, false)
                })
                .transpose()?;
            Ok(documents::SlideSpec {
                title: slide.title.clone(),
                bullets: slide.bullets.clone(),
                table_headers: slide.table_headers.clone(),
                table_rows: slide.table_rows.clone(),
                image,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let existed = path.exists();
    let count = documents::write_pptx(
        &path,
        input.title.as_deref(),
        input.subtitle.as_deref(),
        &slides,
    )?;
    document_write_result(
        &path,
        existed,
        &format!(
            "{} {}: {count} slide(s).",
            if existed { "Overwrote" } else { "Created" },
            path.display()
        ),
    )
}

pub(crate) fn run_write_xlsx(input: &WriteXlsxInput) -> Result<String, String> {
    let workspace = tool_workspace(&input.path, true)?;
    let path = document_path_in_workspace(&input.path, &workspace, true)?;
    let edit = documents::XlsxEdit {
        sheet: input.sheet.clone(),
        cells: input
            .cells
            .iter()
            .map(|(address, value)| (address.clone(), value.clone()))
            .collect(),
        rows: input.rows.clone(),
        start_cell: input.start_cell.clone(),
        bold_first_row: input.bold_first_row.unwrap_or(false),
        delete_sheet: input.delete_sheet.clone(),
    };
    let summary = documents::write_xlsx(&path, &edit)?;
    document_write_result(
        &path,
        !summary.created,
        &format!(
            "{} {}: wrote {} cell(s) on sheet '{}'.",
            if summary.created {
                "Created"
            } else {
                "Updated"
            },
            path.display(),
            summary.cells_written,
            summary.sheet
        ),
    )
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_write_file(input: WriteFileInput) -> Result<String, String> {
    let workspace = tool_workspace(&input.path, true)?;
    require_file_seen(&input.path)?;
    let output =
        write_file_in_workspace(&input.path, &input.content, &workspace).map_err(io_to_string)?;
    note_file_seen(&input.path);
    to_pretty_json(output)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_edit_file(input: EditFileInput) -> Result<String, String> {
    let workspace = tool_workspace(&input.path, false)?;
    require_file_seen_for_edit(&input.path, &input.old_string)?;
    let output = edit_file_in_workspace(
        &input.path,
        &input.old_string,
        &input.new_string,
        input.replace_all.unwrap_or(false),
        &workspace,
    )
    .map_err(io_to_string)?;
    note_file_seen(&input.path);
    to_pretty_json(output)
}

/// A file's size and modification time when the model last saw it.
pub(crate) type FileStamp = (u64, Option<std::time::SystemTime>);

/// Files the model has read (or written) in this process, keyed by
/// canonical path, as Claude Code does: `write_file` and `edit_file` refuse
/// an existing file it has not read, or one that changed since, so it does
/// not rewrite code it has not seen or clobber the user's changes.
pub(crate) fn seen_files() -> &'static Mutex<HashMap<PathBuf, FileStamp>> {
    static SEEN: OnceLock<Mutex<HashMap<PathBuf, FileStamp>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The canonical path and stamp of an existing file; `None` when `path` is
/// not a file (a new one may be created without reading anything).
pub(crate) fn file_stamp(path: &str) -> Option<(PathBuf, FileStamp)> {
    let path = runtime::expand_home(path);
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let path = path.canonicalize().ok()?;
    let meta = std::fs::metadata(&path)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    Some((path, (meta.len(), meta.modified().ok())))
}

pub(crate) fn note_file_seen(path: &str) {
    if let Some((path, stamp)) = file_stamp(path) {
        seen_files()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path, stamp);
    }
}

/// `apply_patch`: every file is checked (permission, read before change,
/// the hunks match) before any is written, so a patch applies whole or not
/// at all.
pub(crate) fn run_apply_patch(
    enforcer: Option<&PermissionEnforcer>,
    input: &Value,
) -> Result<String, String> {
    use apply_patch::PatchOp;
    let patch = input
        .get("patch")
        .or_else(|| input.get("input"))
        .and_then(Value::as_str)
        .ok_or("apply_patch needs `patch`: the text from *** Begin Patch to *** End Patch")?;
    let ops = apply_patch::parse_patch(patch)?;
    let paths = ops
        .iter()
        .flat_map(|op| match op {
            PatchOp::Add { path, .. } | PatchOp::Delete { path } => vec![path.as_str()],
            PatchOp::Update { path, move_to, .. } => std::iter::once(path.as_str())
                .chain(move_to.as_deref())
                .collect(),
        })
        .collect::<Vec<_>>();
    let required_mode = paths
        .iter()
        .map(|path| classify_file_path_permission(path, true))
        .max()
        .unwrap_or(PermissionMode::WorkspaceWrite);
    maybe_enforce_permission_check_with_mode(enforcer, "apply_patch", input, required_mode)?;

    let mut writes: Vec<(String, Option<String>)> = Vec::new();
    let mut summary = Vec::new();
    for op in &ops {
        match op {
            PatchOp::Add { path, content } => {
                if runtime::expand_home(path).exists() {
                    require_file_seen(path)?;
                }
                writes.push((path.clone(), Some(content.clone())));
                summary.push(format!("A {path} (+{})", content.lines().count()));
            }
            PatchOp::Delete { path } => {
                require_file_seen(path)?;
                writes.push((path.clone(), None));
                summary.push(format!("D {path}"));
            }
            PatchOp::Update {
                path,
                move_to,
                hunks,
            } => {
                require_file_seen(path)?;
                let old = std::fs::read_to_string(runtime::expand_home(path))
                    .map_err(|error| format!("{path}: {error}"))?;
                let new = apply_patch::apply_hunks(&old, hunks)
                    .map_err(|error| format!("{path}: {error}"))?;
                let (added, removed) = line_delta(&old, &new);
                let target = move_to.clone().unwrap_or_else(|| path.clone());
                writes.push((target.clone(), Some(new)));
                if move_to.is_some() {
                    writes.push((path.clone(), None));
                    summary.push(format!("R {path} -> {target} (+{added} -{removed})"));
                } else {
                    summary.push(format!("M {path} (+{added} -{removed})"));
                }
            }
        }
    }
    for (path, content) in writes {
        match content {
            Some(content) => {
                let workspace = tool_workspace(&path, true)?;
                write_file_in_workspace(&path, &content, &workspace).map_err(io_to_string)?;
                note_file_seen(&path);
                leangate::record_edit(&path);
                runtime::touch_memory(&path);
            }
            None => std::fs::remove_file(runtime::expand_home(&path))
                .map_err(|error| format!("{path}: {error}"))?,
        }
    }
    Ok(format!("Applied the patch:\n{}", summary.join("\n")))
}

/// Lines added and removed between two versions of a file.
pub(crate) fn line_delta(old: &str, new: &str) -> (usize, usize) {
    let mut old_lines = old.lines().collect::<Vec<_>>();
    let mut added = 0;
    for line in new.lines() {
        if let Some(at) = old_lines.iter().position(|old| *old == line) {
            old_lines.swap_remove(at);
        } else {
            added += 1;
        }
    }
    (added, old_lines.len())
}

pub(crate) fn require_file_seen(path: &str) -> Result<(), String> {
    match file_seen_state(path) {
        SeenState::Seen => Ok(()),
        SeenState::Changed(canonical) => Err(refusal_with_contents(
            path,
            &format!(
                "{} changed since you last read it (the user, a formatter or a command changed it).",
                canonical.display()
            ),
        )),
        SeenState::Unread(canonical) => Err(refusal_with_contents(
            path,
            &format!(
                "{} exists but you have not read it with read_file yet. Output of cat or other bash commands does not count.",
                canonical.display()
            ),
        )),
    }
}

/// [`require_file_seen`] for `edit_file`: a file never read with
/// `read_file` may still be edited when `old_string` is in it exactly, as
/// the text being replaced is then exactly what the model saw (by `cat`,
/// say). A model that had read a file with `cat` wrote a 3,000-token edit,
/// was refused, and lost the edit to the compaction that followed. A file
/// changed since it was read is still refused.
fn require_file_seen_for_edit(path: &str, old_string: &str) -> Result<(), String> {
    if let SeenState::Unread(canonical) = file_seen_state(path) {
        if !old_string.is_empty()
            && std::fs::read_to_string(&canonical)
                .is_ok_and(|contents| contents.contains(old_string))
        {
            return Ok(());
        }
    }
    require_file_seen(path)
}

enum SeenState {
    /// Read (or written) and unchanged since, or not an existing file.
    Seen,
    Changed(PathBuf),
    Unread(PathBuf),
}

fn file_seen_state(path: &str) -> SeenState {
    let Some((canonical, stamp)) = file_stamp(path) else {
        return SeenState::Seen;
    };
    let seen = seen_files()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&canonical)
        .copied();
    match seen {
        Some(seen) if seen == stamp => SeenState::Seen,
        Some(_) => SeenState::Changed(canonical),
        None => SeenState::Unread(canonical),
    }
}

/// The most of a refused file's text shown in the refusal.
const REFUSAL_CONTENT_LINES: usize = 400;
const REFUSAL_CONTENT_CHARS: usize = 24_000;

/// `reason`, then the file's current text (as read_file numbers it), which
/// counts as reading it: the model can redo the change at once instead of
/// spending a step (and, on a small window, its context) on a read.
fn refusal_with_contents(path: &str, reason: &str) -> String {
    let Some((canonical, _)) = file_stamp(path) else {
        return reason.to_string();
    };
    let Ok(contents) = std::fs::read_to_string(&canonical) else {
        return format!("{reason} Read it with read_file, then make the change again.");
    };
    let total = contents.lines().count();
    let mut shown = String::new();
    let mut lines = 0;
    for (number, line) in contents.lines().enumerate() {
        if lines == REFUSAL_CONTENT_LINES || shown.len() + line.len() > REFUSAL_CONTENT_CHARS {
            break;
        }
        shown.push_str(&format!("{}\t{line}\n", number + 1));
        lines += 1;
    }
    note_file_seen(path);
    let rest = if lines < total {
        format!(" Lines 1-{lines} of {total} are below; read_file with an offset shows the rest.")
    } else {
        String::new()
    };
    format!(
        "{reason} Its current text is below and now counts as read: make the change again against it, \
         copying old_string exactly (without the line numbers).{rest}\n\n{shown}"
    )
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_glob_search(input: GlobSearchInputValue) -> Result<String, String> {
    // Without a search path, an absolute pattern (`/etc/*.conf`) sets the scope.
    let scope = input.path.as_deref().unwrap_or_else(|| {
        if Path::new(&input.pattern).is_absolute() {
            &input.pattern
        } else {
            "."
        }
    });
    let workspace = tool_workspace(scope, true)?;
    to_pretty_json(
        glob_search_in_workspace(&input.pattern, input.path.as_deref(), &workspace)
            .map_err(io_to_string)?,
    )
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_grep_search(input: GrepSearchInput) -> Result<String, String> {
    let workspace = tool_workspace(input.path.as_deref().unwrap_or("."), false)?;
    to_pretty_json(grep_search_in_workspace(&input, &workspace).map_err(io_to_string)?)
}

/// Esc returns at once from a fetch or search; the request runs out its
/// own timeout in the background and its answer is dropped.
const STOPPED: &str = "stopped by the user";

pub(crate) fn run_web_fetch(input: WebFetchInput) -> Result<String, String> {
    let output = runtime::unless_stopped(move || execute_web_fetch(&input))
        .ok_or_else(|| STOPPED.to_string())??;
    to_pretty_json(output)
}

pub(crate) fn run_web_search(input: WebSearchInput) -> Result<String, String> {
    let output = runtime::unless_stopped(move || execute_web_search(&input))
        .ok_or_else(|| STOPPED.to_string())??;
    to_pretty_json(output)
}

pub(crate) fn run_todo_write(input: TodoWriteInput) -> Result<String, String> {
    to_pretty_json(execute_todo_write(input)?)
}

pub(crate) fn run_skill(input: SkillInput) -> Result<String, String> {
    to_pretty_json(execute_skill(input)?)
}

pub(crate) fn run_agent(input: AgentInput) -> Result<String, String> {
    if input.run_in_background {
        return to_pretty_json(execute_agent(input)?);
    }
    to_pretty_json(execute_agent_foreground(input)?)
}

/// Runs a sub-agent on the calling thread and returns its result, the way a
/// foreground agent call works in Claude Code.
pub(crate) fn execute_agent_foreground(input: AgentInput) -> Result<serde_json::Value, String> {
    let mut outcome: Option<Result<String, String>> = None;
    let manifest = execute_agent_with_spawn(input, |job| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_agent_job(&job)))
            .unwrap_or_else(|_| Err(String::from("sub-agent panicked")));
        if let Err(error) = &result {
            let _ =
                persist_agent_terminal_state(&job.manifest, "failed", None, Some(error.clone()));
        }
        outcome = Some(result);
        Ok(())
    })?;
    Ok(match outcome {
        Some(Ok(result)) => json!({
            "agentId": manifest.agent_id,
            "name": manifest.name,
            "status": "completed",
            "result": result,
        }),
        Some(Err(error)) => json!({
            "agentId": manifest.agent_id,
            "name": manifest.name,
            "status": "failed",
            "error": error,
        }),
        None => json!({
            "agentId": manifest.agent_id,
            "name": manifest.name,
            "status": "failed",
            "error": "sub-agent did not run",
        }),
    })
}

/// The sub-agent model when the call names none: the session's model (set by
/// the CLI), so local setups do not fall back to a hosted model.
pub(crate) static DEFAULT_AGENT_MODEL_OVERRIDE: std::sync::Mutex<Option<String>> =
    std::sync::Mutex::new(None);

/// Makes sub-agents default to `model` (the session's current model).
pub fn set_default_agent_model(model: &str) {
    *DEFAULT_AGENT_MODEL_OVERRIDE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(model.to_string());
}

/// Keeps a notice's result short enough for the context window.
pub(crate) fn truncate_for_notice(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(limit).collect();
    cut.push_str("\n[... truncated; full result in the agent's output file]");
    cut
}

pub(crate) fn run_tool_search(input: ToolSearchInput) -> Result<String, String> {
    to_pretty_json(execute_tool_search(input))
}

pub(crate) fn run_notebook_edit(input: NotebookEditInput) -> Result<String, String> {
    to_pretty_json(execute_notebook_edit(input)?)
}

pub(crate) fn run_sleep(input: SleepInput) -> Result<String, String> {
    to_pretty_json(execute_sleep(input)?)
}

pub(crate) fn run_brief(input: BriefInput) -> Result<String, String> {
    to_pretty_json(execute_brief(input)?)
}

pub(crate) fn run_config(input: ConfigInput) -> Result<String, String> {
    to_pretty_json(execute_config(input)?)
}

pub(crate) fn run_enter_plan_mode(input: EnterPlanModeInput) -> Result<String, String> {
    to_pretty_json(execute_enter_plan_mode(input)?)
}

pub(crate) fn run_exit_plan_mode(input: ExitPlanModeInput) -> Result<String, String> {
    to_pretty_json(execute_exit_plan_mode(input)?)
}

pub(crate) fn run_structured_output(input: StructuredOutputInput) -> Result<String, String> {
    to_pretty_json(execute_structured_output(input)?)
}

pub(crate) fn run_repl(input: ReplInput) -> Result<String, String> {
    to_pretty_json(execute_repl(input)?)
}

pub(crate) fn classify_file_path_permission(path: &str, allow_missing: bool) -> PermissionMode {
    if path_within_current_workspace(path, allow_missing) {
        PermissionMode::WorkspaceWrite
    } else {
        PermissionMode::DangerFullAccess
    }
}

pub(crate) fn classify_read_path_permission(path: &str, allow_missing: bool) -> PermissionMode {
    // Saved long tool output (see runtime::tool_spill) is read like the
    // workspace: the model was told to read it there.
    if path_within_current_workspace(path, allow_missing) || runtime::is_spill_path(path) {
        PermissionMode::ReadOnly
    } else {
        PermissionMode::DangerFullAccess
    }
}

pub(crate) fn classify_glob_permission(input: &GlobSearchInputValue) -> PermissionMode {
    let base_allowed = input
        .path
        .as_deref()
        .is_none_or(|path| path_within_current_workspace(path, false));
    let pattern_allowed = path_within_current_workspace(&input.pattern, true);
    if base_allowed && pattern_allowed {
        PermissionMode::ReadOnly
    } else {
        PermissionMode::DangerFullAccess
    }
}

pub(crate) fn classify_grep_permission(input: &GrepSearchInput) -> PermissionMode {
    if input.path.as_deref().is_none_or(|path| {
        path_within_current_workspace(path, false) || runtime::is_spill_path(path)
    }) {
        PermissionMode::ReadOnly
    } else {
        PermissionMode::DangerFullAccess
    }
}

pub(crate) fn path_within_current_workspace(path: &str, allow_missing: bool) -> bool {
    workspace_root_for(path, allow_missing).is_some()
}

/// Workspace root containing `path`: the current directory, or a directory
/// added with `/add-dir`. `None` if the path is outside all of them.
pub(crate) fn workspace_root_for(path: &str, allow_missing: bool) -> Option<PathBuf> {
    let trimmed = path.trim_matches(|ch: char| {
        matches!(
            ch,
            '"' | '\'' | '`' | ',' | ';' | ')' | '(' | '[' | ']' | '{' | '}'
        )
    });
    if looks_like_windows_absolute_path(trimmed) {
        return None;
    }

    let cwd = std::env::current_dir().ok()?;
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    let candidate = PathBuf::from(trimmed);
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        cwd.join(candidate)
    };

    let resolved = if allow_missing {
        absolute
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .map(|parent| parent.join(absolute.file_name().unwrap_or_default()))
            .unwrap_or(absolute)
    } else {
        match absolute.canonicalize() {
            Ok(path) => path,
            Err(_) => absolute,
        }
    };

    if resolved.starts_with(&cwd) {
        return Some(cwd);
    }
    additional_workspace_roots()
        .into_iter()
        .find(|root| resolved.starts_with(root))
}

/// Root to enforce the workspace boundary against for a file tool call: the
/// workspace containing `path`, or `/` for paths outside every workspace.
/// Whether such a call may run at all is decided by the permission policy
/// before the tool executes (writes outside the workspace need approval).
pub(crate) fn tool_workspace(path: &str, allow_missing: bool) -> Result<PathBuf, String> {
    Ok(workspace_root_for(path, allow_missing).unwrap_or_else(|| PathBuf::from("/")))
}

/// Expands a leading `~` in the path-like fields of a tool input, so
/// `~/notes.txt` means the home directory rather than a folder named `~`.
pub(crate) fn expand_home_in_paths(input: &Value) -> Value {
    let mut input = input.clone();
    if let Value::Object(fields) = &mut input {
        for key in ["path", "file_path", "filePath", "notebook_path", "pattern"] {
            if let Some(Value::String(value)) = fields.get_mut(key) {
                if value == "~" || value.starts_with("~/") {
                    *value = runtime::expand_home(value).display().to_string();
                }
            }
        }
    }
    input
}

pub(crate) fn additional_roots_store() -> &'static Mutex<Vec<PathBuf>> {
    static ROOTS: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    ROOTS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Directories added with `/add-dir`. File tools treat paths inside them like
/// paths inside the current workspace when classifying permissions.
#[must_use]
pub fn additional_workspace_roots() -> Vec<PathBuf> {
    additional_roots_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Adds a directory to the workspace roots. Returns the canonical path.
pub fn add_workspace_root(path: &Path) -> Result<PathBuf, String> {
    let canonical = path
        .canonicalize()
        .map_err(|error| format!("cannot add {}: {error}", path.display()))?;
    if !canonical.is_dir() {
        return Err(format!("not a directory: {}", canonical.display()));
    }
    let mut roots = additional_roots_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !roots.contains(&canonical) {
        roots.push(canonical.clone());
    }
    Ok(canonical)
}

/// Classify `PowerShell` command permission based on command type and path.
/// ROADMAP #50: Read-only commands targeting CWD paths get `WorkspaceWrite`,
/// all others remain `DangerFullAccess`.
pub(crate) fn classify_powershell_permission(command: &str) -> PermissionMode {
    // Read-only commands that are safe when targeting workspace paths
    const READ_ONLY_COMMANDS: &[&str] = &[
        "Get-Content",
        "Get-ChildItem",
        "Test-Path",
        "Get-Item",
        "Get-ItemProperty",
        "Get-FileHash",
        "Select-String",
    ];

    // Check if command starts with a read-only cmdlet
    let cmd_lower = command.trim().to_lowercase();
    let is_read_only_cmd = READ_ONLY_COMMANDS
        .iter()
        .any(|cmd| cmd_lower.starts_with(&cmd.to_lowercase()));

    if !is_read_only_cmd {
        return PermissionMode::DangerFullAccess;
    }

    // Check if the path is within workspace (CWD or subdirectory)
    // Extract path from command - look for -Path or positional parameter
    let path = extract_powershell_path(command);
    match path {
        Some(p) if is_within_workspace(&p) => PermissionMode::WorkspaceWrite,
        _ => PermissionMode::DangerFullAccess,
    }
}

/// Extract the path argument from a `PowerShell` command.
pub(crate) fn extract_powershell_path(command: &str) -> Option<String> {
    // Look for -Path parameter
    if let Some(idx) = command.to_lowercase().find("-path") {
        let after_path = &command[idx + 5..];
        let path = after_path.split_whitespace().next()?;
        return Some(path.trim_matches('"').trim_matches('\'').to_string());
    }

    // Look for positional path parameter (after command name)
    let parts: Vec<&str> = command.split_whitespace().collect();
    if parts.len() >= 2 {
        // Skip the cmdlet name and take the first argument
        let first_arg = parts[1];
        // Check if it looks like a path (contains \, /, or .)
        if first_arg.contains(['\\', '/', '.']) {
            return Some(first_arg.trim_matches('"').trim_matches('\'').to_string());
        }
    }

    None
}

/// Check if a path is within the current workspace.
pub(crate) fn is_within_workspace(path: &str) -> bool {
    let trimmed = path.trim_matches(|ch: char| {
        matches!(
            ch,
            '"' | '\'' | '`' | ',' | ';' | ')' | '(' | '[' | ']' | '{' | '}'
        )
    });
    if looks_like_windows_absolute_path(trimmed) {
        return false;
    }

    let path = PathBuf::from(trimmed);

    // Reject any parent-directory traversal. Callers never need `..` to refer
    // to files inside the workspace, and `..` defeats both checks below: the
    // relative branch only inspects the leading component, and the absolute
    // branch's `canonicalize()` silently falls back to the literal `..` path
    // when the target does not exist yet (e.g. a file about to be created).
    // Returning false here is the safe direction: it classifies the command as
    // requiring full-access permission rather than workspace-write.
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return false;
    }

    // If path is absolute, check if it starts with CWD
    if path.is_absolute() {
        if let Ok(cwd) = std::env::current_dir() {
            let cwd = cwd.canonicalize().unwrap_or(cwd);
            let resolved = path.canonicalize().unwrap_or(path);
            return resolved.starts_with(&cwd);
        }
    }

    // Relative paths are assumed to be within workspace
    !path.starts_with("/") && !path.starts_with("\\") && !path.starts_with("..")
}

pub(crate) fn run_powershell(input: PowerShellInput) -> Result<String, String> {
    to_pretty_json(execute_powershell(input).map_err(|error| error.to_string())?)
}

#[cfg(test)]
mod workspace_traversal_guard_tests {
    use super::is_within_workspace;

    #[test]
    fn rejects_parent_traversal_components() {
        // Leading and embedded `..` must both be rejected (was previously a hole
        // because only the leading component was inspected).
        assert!(!is_within_workspace("../secrets"));
        assert!(!is_within_workspace("src/../../etc/passwd"));
        assert!(!is_within_workspace("a/b/../../../etc/crontab"));
    }

    #[test]
    fn allows_plain_relative_paths() {
        assert!(is_within_workspace("src/main.rs"));
        assert!(is_within_workspace("Cargo.toml"));
    }
}
