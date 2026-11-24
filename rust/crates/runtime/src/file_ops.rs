use std::cmp::Reverse;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use glob::Pattern;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use walkdir::{DirEntry, WalkDir};

/// Maximum file size that can be read (10 MB).
const MAX_READ_SIZE: u64 = 10 * 1024 * 1024;

/// Maximum file size that can be written (10 MB).
const MAX_WRITE_SIZE: usize = 10 * 1024 * 1024;

const GLOB_SEARCH_IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    ".build",
    "target",
    "dist",
    "coverage",
];

/// Check whether a file appears to contain binary content by examining
/// the first chunk for NUL bytes.
fn is_binary_file(path: &Path) -> io::Result<bool> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut buffer = [0u8; 8192];
    let bytes_read = file.read(&mut buffer)?;
    Ok(buffer[..bytes_read].contains(&0))
}

/// Validate that a resolved path stays within the given workspace root.
/// Returns the canonical path on success, or an error if the path escapes
/// the workspace boundary (e.g. via `../` traversal or symlink).
#[allow(dead_code)]
fn validate_workspace_boundary(resolved: &Path, workspace_root: &Path) -> io::Result<()> {
    if !resolved.starts_with(workspace_root) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "path {} escapes workspace boundary {}",
                resolved.display(),
                workspace_root.display()
            ),
        ));
    }
    Ok(())
}

/// Text payload returned by file-reading operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TextFilePayload {
    #[serde(rename = "filePath")]
    pub file_path: String,
    pub content: String,
    #[serde(rename = "numLines")]
    pub num_lines: usize,
    #[serde(rename = "startLine")]
    pub start_line: usize,
    #[serde(rename = "totalLines")]
    pub total_lines: usize,
}

/// Output envelope for the `read_file` tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadFileOutput {
    #[serde(rename = "type")]
    pub kind: String,
    pub file: TextFilePayload,
}

/// Structured patch hunk emitted by write and edit operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StructuredPatchHunk {
    #[serde(rename = "oldStart")]
    pub old_start: usize,
    #[serde(rename = "oldLines")]
    pub old_lines: usize,
    #[serde(rename = "newStart")]
    pub new_start: usize,
    #[serde(rename = "newLines")]
    pub new_lines: usize,
    pub lines: Vec<String>,
}

/// Output envelope for full-file write operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WriteFileOutput {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "filePath")]
    pub file_path: String,
    pub content: String,
    #[serde(rename = "structuredPatch")]
    pub structured_patch: Vec<StructuredPatchHunk>,
    #[serde(rename = "originalFile")]
    pub original_file: Option<String>,
    #[serde(rename = "gitDiff")]
    pub git_diff: Option<serde_json::Value>,
}

/// Output envelope for targeted string-replacement edits.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EditFileOutput {
    #[serde(rename = "filePath")]
    pub file_path: String,
    #[serde(rename = "oldString")]
    pub old_string: String,
    #[serde(rename = "newString")]
    pub new_string: String,
    #[serde(rename = "originalFile")]
    pub original_file: String,
    #[serde(rename = "structuredPatch")]
    pub structured_patch: Vec<StructuredPatchHunk>,
    #[serde(rename = "userModified")]
    pub user_modified: bool,
    #[serde(rename = "replaceAll")]
    pub replace_all: bool,
    #[serde(rename = "gitDiff")]
    pub git_diff: Option<serde_json::Value>,
}

/// Result of a glob-based filename search.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GlobSearchOutput {
    #[serde(rename = "durationMs")]
    pub duration_ms: u128,
    #[serde(rename = "numFiles")]
    pub num_files: usize,
    pub filenames: Vec<String>,
    pub truncated: bool,
}

/// Parameters accepted by the grep-style search tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GrepSearchInput {
    pub pattern: String,
    pub path: Option<String>,
    pub glob: Option<String>,
    #[serde(rename = "output_mode")]
    pub output_mode: Option<String>,
    #[serde(rename = "-B")]
    pub before: Option<usize>,
    #[serde(rename = "-A")]
    pub after: Option<usize>,
    #[serde(rename = "-C")]
    pub context_short: Option<usize>,
    pub context: Option<usize>,
    #[serde(rename = "-n")]
    pub line_numbers: Option<bool>,
    #[serde(rename = "-i")]
    pub case_insensitive: Option<bool>,
    #[serde(rename = "type")]
    pub file_type: Option<String>,
    pub head_limit: Option<usize>,
    pub offset: Option<usize>,
    pub multiline: Option<bool>,
}

/// Result payload returned by the grep-style search tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GrepSearchOutput {
    pub mode: Option<String>,
    #[serde(rename = "numFiles")]
    pub num_files: usize,
    pub filenames: Vec<String>,
    pub content: Option<String>,
    #[serde(rename = "numLines")]
    pub num_lines: Option<usize>,
    #[serde(rename = "numMatches")]
    pub num_matches: Option<usize>,
    #[serde(rename = "appliedLimit")]
    pub applied_limit: Option<usize>,
    #[serde(rename = "appliedOffset")]
    pub applied_offset: Option<usize>,
}

/// Reads a text file and returns a line-windowed payload.
pub fn read_file(
    path: &str,
    offset: Option<usize>,
    limit: Option<usize>,
) -> io::Result<ReadFileOutput> {
    let absolute_path = normalize_path(path)?;

    // Check file size before reading
    let metadata = fs::metadata(&absolute_path)?;
    if metadata.len() > MAX_READ_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "file is too large ({} bytes, max {} bytes)",
                metadata.len(),
                MAX_READ_SIZE
            ),
        ));
    }

    // Detect binary files
    if is_binary_file(&absolute_path)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file appears to be binary",
        ));
    }

    let content = fs::read_to_string(&absolute_path)?;
    let lines: Vec<&str> = content.lines().collect();
    let start_index = offset.unwrap_or(0).min(lines.len());
    let end_index = limit.map_or(lines.len(), |limit| {
        start_index.saturating_add(limit).min(lines.len())
    });
    let selected = lines[start_index..end_index].join("\n");

    Ok(ReadFileOutput {
        kind: String::from("text"),
        file: TextFilePayload {
            file_path: absolute_path.to_string_lossy().into_owned(),
            content: selected,
            num_lines: end_index.saturating_sub(start_index),
            start_line: start_index.saturating_add(1),
            total_lines: lines.len(),
        },
    })
}

/// Replaces a file's contents and returns patch metadata.
pub fn write_file(path: &str, content: &str) -> io::Result<WriteFileOutput> {
    if content.len() > MAX_WRITE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "content is too large ({} bytes, max {} bytes)",
                content.len(),
                MAX_WRITE_SIZE
            ),
        ));
    }

    let absolute_path = normalize_path_allow_missing(path)?;
    let original_file = fs::read_to_string(&absolute_path).ok();
    if let Some(parent) = absolute_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&absolute_path, content)?;

    Ok(WriteFileOutput {
        kind: if original_file.is_some() {
            String::from("update")
        } else {
            String::from("create")
        },
        file_path: absolute_path.to_string_lossy().into_owned(),
        content: content.to_owned(),
        structured_patch: make_patch(original_file.as_deref().unwrap_or(""), content),
        original_file,
        git_diff: None,
    })
}

/// Performs an in-file string replacement and returns patch metadata.
pub fn edit_file(
    path: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> io::Result<EditFileOutput> {
    let absolute_path = normalize_path(path)?;
    let original_file = fs::read_to_string(&absolute_path)?;
    if old_string == new_string {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "old_string and new_string must differ",
        ));
    }
    let mut matches = find_edit_matches(&original_file, old_string);
    // read_file shows each line as "<number>\t<text>"; models sometimes copy
    // the numbers into old_string (and new_string) with the text.
    let unnumbered;
    let (old_string, new_string) = match (
        matches.is_empty(),
        strip_line_numbers(old_string),
        strip_line_numbers(new_string),
    ) {
        (true, Some(old), new) => {
            matches = find_edit_matches(&original_file, &old);
            unnumbered = (old, new.unwrap_or_else(|| new_string.to_string()));
            (unnumbered.0.as_str(), unnumbered.1.as_str())
        }
        _ => (old_string, new_string),
    };
    if matches.is_empty() {
        // The closest lines, numbered, so the model can correct old_string
        // from them; without them it re-read the whole file after every miss
        // (aider shows the near miss the same way).
        let hint = closest_lines(&original_file, old_string).map_or_else(String::new, |lines| {
            format!("\n\nThe closest lines in the file are:\n{lines}")
        });
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "old_string not found in file. It must match the file's text, including \
                 indentation; copy the lines exactly, without the line numbers.{hint}"
            ),
        ));
    }
    if matches.len() > 1 && !replace_all {
        // Replacing the first of several silently edited whichever came first,
        // often not the one meant (opencode refuses the same way).
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "found {} matches for old_string; add surrounding lines to make it unique, \
                 or set replace_all to change every one",
                matches.len()
            ),
        ));
    }
    if !replace_all {
        let (start, end) = matches[0];
        reject_duplicated_context(&original_file, &original_file[start..end], new_string)?;
    }

    let mut updated = original_file.clone();
    for &(start, end) in matches.iter().rev() {
        let replacement = reindent(new_string, old_string, &original_file[start..end]);
        updated.replace_range(start..end, replacement.as_deref().unwrap_or(new_string));
    }
    fs::write(&absolute_path, &updated)?;

    Ok(EditFileOutput {
        file_path: absolute_path.to_string_lossy().into_owned(),
        old_string: old_string.to_owned(),
        new_string: new_string.to_owned(),
        original_file: original_file.clone(),
        structured_patch: make_patch(&original_file, &updated),
        user_modified: false,
        replace_all,
        git_diff: None,
    })
}

/// Where `search` occurs in `content`, as byte ranges, trying stricter matches
/// first (as opencode's edit tool does): exactly; then with typographic
/// quotes, dashes and odd spaces treated as plain ones; then line by line,
/// ignoring trailing whitespace and `\r`. Models often copy a line with its
/// trailing spaces dropped or a curly quote straightened; exact-only
/// matching failed those edits.
fn find_edit_matches(content: &str, search: &str) -> Vec<(usize, usize)> {
    if search.is_empty() {
        return Vec::new();
    }
    let exact = content
        .match_indices(search)
        .map(|(at, found)| (at, at + found.len()))
        .collect::<Vec<_>>();
    if !exact.is_empty() {
        return exact;
    }
    let normalized = find_normalized(content, search);
    if !normalized.is_empty() {
        return normalized;
    }
    let lines = find_lines(content, search, |line| {
        line.trim_end().chars().map(plain_char).collect()
    });
    if !lines.is_empty() {
        return lines;
    }
    // Last, opencode's line-trimmed match: indentation ignored too, but only
    // when that finds exactly one place, so a loose match never edits the
    // wrong one of several.
    let trimmed = find_lines(content, search, |line| {
        line.trim().chars().map(plain_char).collect()
    });
    if trimmed.len() == 1 {
        trimmed
    } else {
        Vec::new()
    }
}

/// `new_string` re-indented to the file, when `old_string` matched lines
/// whose indentation it got wrong (the indentation-ignoring match). Each
/// line moves by as much as the old line in the same place had to; lines
/// past the end of `old_string` by the most common shift. Pasting the
/// model's indentation as it was left code misindented: Nemotron started
/// `old_string` mid-line at a 0 indent and the rest 4 short, and the edit
/// moved all seven lines. `None` when nothing needs to move.
fn reindent(new_string: &str, old_string: &str, matched: &str) -> Option<String> {
    fn indent(line: &str) -> usize {
        line.len() - line.trim_start().len()
    }
    let old_lines = old_string.split('\n').collect::<Vec<_>>();
    let file_lines = matched.split('\n').collect::<Vec<_>>();
    if old_lines.len() != file_lines.len() {
        return None;
    }
    let shifts = old_lines
        .iter()
        .zip(&file_lines)
        .map(|(old, file)| {
            (!old.trim().is_empty()).then(|| {
                i64::try_from(indent(file)).unwrap_or(0) - i64::try_from(indent(old)).unwrap_or(0)
            })
        })
        .collect::<Vec<_>>();
    if shifts.iter().flatten().all(|shift| *shift == 0) {
        return None;
    }
    let mut counts = std::collections::BTreeMap::new();
    for shift in shifts.iter().flatten() {
        *counts.entry(*shift).or_insert(0) += 1;
    }
    let common = counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map_or(0, |(shift, _)| shift);
    let fill = file_lines
        .iter()
        .find_map(|line| line.chars().next().filter(|c| *c == '\t' || *c == ' '))
        .unwrap_or(' ');
    let lines = new_string
        .split('\n')
        .enumerate()
        .map(|(index, line)| {
            if line.trim().is_empty() {
                return line.to_string();
            }
            let shift = shifts.get(index).copied().flatten().unwrap_or(common);
            let width = (i64::try_from(indent(line)).unwrap_or(0) + shift).max(0);
            let width = usize::try_from(width).unwrap_or(0);
            format!("{}{}", fill.to_string().repeat(width), line.trim_start())
        })
        .collect::<Vec<_>>();
    Some(lines.join("\n"))
}

/// `text` without the "<number>\t" read_file puts before each line, when
/// every non-blank line has one.
fn strip_line_numbers(text: &str) -> Option<String> {
    fn numbered(line: &str) -> Option<&str> {
        let line = line.trim_start();
        let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        (digits > 0 && line[digits..].starts_with('\t')).then(|| &line[digits + 1..])
    }
    let mut any = false;
    let mut out = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            out.push(line);
            continue;
        }
        out.push(numbered(line)?);
        any = true;
    }
    any.then(|| out.join("\n"))
}

/// The run of lines in `content` most like `search` (scored line by line on
/// shared character pairs), numbered as read_file numbers them, with a line
/// of context on each side. `None` when nothing is even half alike.
fn closest_lines(content: &str, search: &str) -> Option<String> {
    const MAX_SHOWN: usize = 40;
    fn pairs(line: &str) -> Vec<(char, char)> {
        let chars = line
            .split_whitespace()
            .collect::<String>()
            .chars()
            .collect::<Vec<_>>();
        let mut pairs = chars.windows(2).map(|w| (w[0], w[1])).collect::<Vec<_>>();
        pairs.sort_unstable();
        pairs
    }
    fn similarity(a: &[(char, char)], b: &[(char, char)]) -> f64 {
        if a.is_empty() || b.is_empty() {
            return 0.0;
        }
        let (mut i, mut j, mut shared) = (0, 0, 0);
        while i < a.len() && j < b.len() {
            match a[i].cmp(&b[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    shared += 1;
                    i += 1;
                    j += 1;
                }
            }
        }
        2.0 * f64::from(shared) / (a.len() + b.len()) as f64
    }
    let file_lines = content.lines().collect::<Vec<_>>();
    let wanted = search
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(pairs)
        .collect::<Vec<_>>();
    if wanted.is_empty() || file_lines.is_empty() {
        return None;
    }
    // Bounded work on a huge file or old_string (a few million line pairs).
    if file_lines.len().saturating_mul(wanted.len()) > 2_000_000 {
        return None;
    }
    let have = file_lines
        .iter()
        .map(|line| pairs(line))
        .collect::<Vec<_>>();
    let span = wanted.len().min(file_lines.len());
    // (score, first and last line matched)
    let mut best = (0.0, 0, 0);
    for start in 0..=file_lines.len() - span {
        // Each wanted line against the best of the next few file lines, so a
        // blank line or one extra line in between does not sink the score.
        let mut score = 0.0;
        let mut at = start;
        let mut matched = Vec::with_capacity(wanted.len());
        for want in &wanted {
            let (line_score, found) = (at..(at + 3).min(file_lines.len()))
                .map(|index| (similarity(want, &have[index]), index))
                .fold((0.0, at), |a, b| if b.0 > a.0 { b } else { a });
            score += line_score;
            matched.push(found);
            at = (found + 1).min(file_lines.len().saturating_sub(1));
        }
        if score > best.0 {
            best = (score, matched[0], matched[matched.len() - 1]);
        }
    }
    if best.0 / (wanted.len() as f64) < 0.5 {
        return None;
    }
    let first = best.1.saturating_sub(1);
    let last = (best.2 + 2).min(file_lines.len()).min(first + MAX_SHOWN);
    Some(
        (first..last)
            .map(|index| format!("{}\t{}", index + 1, file_lines[index]))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Typographic characters as the plain ones a model types.
fn plain_char(ch: char) -> char {
    match ch {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
        other => other,
    }
}

fn find_normalized(content: &str, search: &str) -> Vec<(usize, usize)> {
    let chars = content.char_indices().collect::<Vec<_>>();
    let wanted = search.chars().map(plain_char).collect::<Vec<_>>();
    let mut found = Vec::new();
    let mut index = 0;
    while index + wanted.len() <= chars.len() {
        let hit = wanted
            .iter()
            .zip(&chars[index..])
            .all(|(want, (_, have))| plain_char(*have) == *want);
        if hit {
            let start = chars[index].0;
            let end = chars
                .get(index + wanted.len())
                .map_or(content.len(), |(at, _)| *at);
            found.push((start, end));
            index += wanted.len();
        } else {
            index += 1;
        }
    }
    found
}

/// Where `search` occurs as whole lines, comparing lines by `key` (which
/// drops the whitespace a model gets wrong).
fn find_lines(content: &str, search: &str, key: impl Fn(&str) -> String) -> Vec<(usize, usize)> {
    let trailing_newline = search.ends_with('\n');
    let mut wanted = search.split('\n').map(&key).collect::<Vec<_>>();
    if trailing_newline {
        wanted.pop();
    }
    if wanted.is_empty() {
        return Vec::new();
    }
    // (start, end of text, end with newline, has newline) for each line.
    let mut lines = Vec::new();
    let mut start = 0;
    for piece in content.split_inclusive('\n') {
        let has_newline = piece.ends_with('\n');
        let text = piece.trim_end_matches('\n').trim_end_matches('\r');
        lines.push((start, start + text.len(), start + piece.len(), has_newline));
        start += piece.len();
    }
    let mut found: Vec<(usize, usize)> = Vec::new();
    for first in 0..lines.len() {
        let Some(window) = lines.get(first..first + wanted.len()) else {
            break;
        };
        let same = window
            .iter()
            .zip(&wanted)
            .all(|((start, text_end, _, _), want)| key(&content[*start..*text_end]) == *want);
        let last = window[window.len() - 1];
        if !same || (trailing_newline && !last.3) {
            continue;
        }
        let range = (window[0].0, if trailing_newline { last.2 } else { last.1 });
        if found.last().is_none_or(|previous| previous.1 <= range.0) {
            found.push(range);
        }
    }
    found
}

/// Refuses an edit whose `new_string` repeats all of the file's text before
/// or after `old_string`. Weaker models sometimes pass a one-line `old_string`
/// with the whole rewritten file as `new_string`, which nests a second copy of
/// the file inside itself on every call.
fn reject_duplicated_context(original: &str, old_string: &str, new_string: &str) -> io::Result<()> {
    // Trimmed, non-blank lines, so re-indentation doesn't hide the duplicate.
    fn significant_lines(text: &str) -> Vec<&str> {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect()
    }
    fn contains_run(haystack: &[&str], needle: &[&str]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    let Some(start) = original.find(old_string) else {
        return Ok(());
    };
    let new_lines = significant_lines(new_string);
    let old_lines = significant_lines(old_string);
    let sides = [
        ("before", &original[..start]),
        ("after", &original[start + old_string.len()..]),
    ];
    for (side, context) in sides {
        let context_lines = significant_lines(context);
        // Lone braces and the like repeat legitimately; require real code.
        let substantive = context_lines
            .iter()
            .filter(|line| line.chars().any(char::is_alphanumeric))
            .count();
        if substantive < 2 || contains_run(&old_lines, &context_lines) {
            continue;
        }
        if contains_run(&new_lines, &context_lines) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "edit not applied: new_string repeats all {} lines of the file {side} \
                     old_string, so they would appear twice. new_string replaces only the \
                     old_string text. Pass just the replacement for old_string, or use \
                     write_file to rewrite the whole file.",
                    context_lines.len()
                ),
            ));
        }
    }
    Ok(())
}

/// Expands a glob pattern and returns matching filenames.
pub fn glob_search(pattern: &str, path: Option<&str>) -> io::Result<GlobSearchOutput> {
    glob_search_impl(pattern, path, None)
}

fn glob_search_impl(
    pattern: &str,
    path: Option<&str>,
    workspace_root: Option<&Path>,
) -> io::Result<GlobSearchOutput> {
    let started = Instant::now();
    let base_dir = path
        .map(normalize_path)
        .transpose()?
        .unwrap_or(std::env::current_dir()?);
    let canonical_root = workspace_root.map(canonicalize_workspace_root);
    if let Some(root) = canonical_root.as_deref() {
        validate_workspace_boundary(&base_dir, root)?;
    }
    let search_pattern = if Path::new(pattern).is_absolute() {
        pattern.to_owned()
    } else {
        base_dir.join(pattern).to_string_lossy().into_owned()
    };

    // The `glob` crate does not support brace expansion ({a,b,c}).
    // Expand braces into multiple patterns so patterns like
    // `Assets/**/*.{cs,uxml,uss}` work correctly.
    let expanded = expand_braces(&search_pattern);

    let mut seen = HashSet::new();
    let mut matches = Vec::new();
    for pat in &expanded {
        let compiled = Pattern::new(pat)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        let walk_root = derive_glob_walk_root(pat);
        if let Some(root) = canonical_root.as_deref() {
            let canonical_walk_root = walk_root
                .canonicalize()
                .unwrap_or_else(|_| walk_root.clone());
            validate_workspace_boundary(&canonical_walk_root, root)?;
        }
        let entries = WalkDir::new(&walk_root)
            .into_iter()
            .filter_entry(|entry| !should_skip_glob_dir(entry));
        for entry in entries.flatten() {
            let candidate = entry.path();
            if entry.file_type().is_file()
                && compiled.matches_path(candidate)
                && seen.insert(candidate.to_path_buf())
            {
                if let Some(root) = canonical_root.as_deref() {
                    let canonical_candidate = candidate.canonicalize()?;
                    validate_workspace_boundary(&canonical_candidate, root)?;
                }
                matches.push(candidate.to_path_buf());
            }
        }
    }

    matches.sort_by_key(|path| {
        fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .map(Reverse)
    });

    let truncated = matches.len() > 100;
    let filenames = matches
        .into_iter()
        .take(100)
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();

    Ok(GlobSearchOutput {
        duration_ms: started.elapsed().as_millis(),
        num_files: filenames.len(),
        filenames,
        truncated,
    })
}

/// Runs a regex search over workspace files with optional context lines.
pub fn grep_search(input: &GrepSearchInput) -> io::Result<GrepSearchOutput> {
    grep_search_impl(input, None)
}

fn grep_search_impl(
    input: &GrepSearchInput,
    workspace_root: Option<&Path>,
) -> io::Result<GrepSearchOutput> {
    let base_path = input
        .path
        .as_deref()
        .map(normalize_path)
        .transpose()?
        .unwrap_or(std::env::current_dir()?);
    let canonical_root = workspace_root.map(canonicalize_workspace_root);
    if let Some(root) = canonical_root.as_deref() {
        validate_workspace_boundary(&base_path, root)?;
    }

    let regex = RegexBuilder::new(&input.pattern)
        .case_insensitive(input.case_insensitive.unwrap_or(false))
        .dot_matches_new_line(input.multiline.unwrap_or(false))
        .build()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;

    let glob_filter = input
        .glob
        .as_deref()
        .map(Pattern::new)
        .transpose()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let file_type = input.file_type.as_deref();
    let output_mode = input
        .output_mode
        .clone()
        .unwrap_or_else(|| String::from("files_with_matches"));
    if !matches!(
        output_mode.as_str(),
        "content" | "files_with_matches" | "count"
    ) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "unknown output_mode `{output_mode}`: use \"content\" (matching lines), \
                 \"files_with_matches\" (file names, the default) or \"count\""
            ),
        ));
    }
    let context = input.context.or(input.context_short).unwrap_or(0);

    let mut filenames = Vec::new();
    let mut content_lines = Vec::new();
    let mut total_matches = 0usize;

    for file_path in collect_search_files(&base_path)? {
        if let Some(root) = canonical_root.as_deref() {
            let canonical_file = file_path.canonicalize()?;
            validate_workspace_boundary(&canonical_file, root)?;
        }
        if !matches_optional_filters(&file_path, glob_filter.as_ref(), file_type) {
            continue;
        }

        let Ok(file_contents) = fs::read_to_string(&file_path) else {
            continue;
        };

        if output_mode == "count" {
            let count = regex.find_iter(&file_contents).count();
            if count > 0 {
                filenames.push(file_path.to_string_lossy().into_owned());
                total_matches += count;
            }
            continue;
        }

        let lines: Vec<&str> = file_contents.lines().collect();
        let mut matched_lines = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if regex.is_match(line) {
                total_matches += 1;
                matched_lines.push(index);
            }
        }

        if matched_lines.is_empty() {
            continue;
        }

        filenames.push(file_path.to_string_lossy().into_owned());
        if output_mode == "content" {
            for index in matched_lines {
                let start = index.saturating_sub(input.before.unwrap_or(context));
                let end = (index + input.after.unwrap_or(context) + 1).min(lines.len());
                for (current, line) in lines.iter().enumerate().take(end).skip(start) {
                    let prefix = if input.line_numbers.unwrap_or(true) {
                        format!("{}:{}:", file_path.to_string_lossy(), current + 1)
                    } else {
                        format!("{}:", file_path.to_string_lossy())
                    };
                    content_lines.push(format!("{prefix}{line}"));
                }
            }
        }
    }

    let (filenames, applied_limit, applied_offset) =
        apply_limit(filenames, input.head_limit, input.offset);
    if output_mode == "content" {
        return Ok(build_grep_content_output(
            output_mode,
            filenames,
            content_lines,
            input.head_limit,
            input.offset,
        ));
    }

    Ok(GrepSearchOutput {
        mode: Some(output_mode.clone()),
        num_files: filenames.len(),
        filenames,
        content: None,
        num_lines: None,
        num_matches: (output_mode == "count").then_some(total_matches),
        applied_limit,
        applied_offset,
    })
}

fn build_grep_content_output(
    output_mode: String,
    filenames: Vec<String>,
    content_lines: Vec<String>,
    head_limit: Option<usize>,
    offset: Option<usize>,
) -> GrepSearchOutput {
    let (lines, limit, offset) = apply_limit(content_lines, head_limit, offset);
    GrepSearchOutput {
        mode: Some(output_mode),
        num_files: filenames.len(),
        filenames,
        num_lines: Some(lines.len()),
        content: Some(lines.join("\n")),
        num_matches: None,
        applied_limit: limit,
        applied_offset: offset,
    }
}

fn canonicalize_workspace_root(workspace_root: &Path) -> PathBuf {
    workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf())
}

fn should_skip_glob_dir(entry: &DirEntry) -> bool {
    entry.file_type().is_dir()
        && entry
            .file_name()
            .to_str()
            .is_some_and(|name| GLOB_SEARCH_IGNORED_DIRS.contains(&name))
}

fn derive_glob_walk_root(pattern: &str) -> PathBuf {
    let path = Path::new(pattern);
    let mut prefix = PathBuf::new();
    let mut saw_component = false;

    for component in path.components() {
        let text = component.as_os_str().to_string_lossy();
        if component_contains_glob(&text) {
            break;
        }
        prefix.push(component.as_os_str());
        saw_component = true;
    }

    if saw_component {
        prefix
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }
}

fn component_contains_glob(component: &str) -> bool {
    component.contains('*') || component.contains('?') || component.contains('[')
}

fn collect_search_files(base_path: &Path) -> io::Result<Vec<PathBuf>> {
    if base_path.is_file() {
        return Ok(vec![base_path.to_path_buf()]);
    }

    let mut files = Vec::new();
    // Build output, dependencies, VCS internals and claw's own state (its
    // session logs hold whole conversations) are skipped below the searched
    // folder; searching inside one of them directly still works.
    let walk = WalkDir::new(base_path).into_iter().filter_entry(|entry| {
        entry.depth() == 0
            || !(should_skip_glob_dir(entry)
                || (entry.file_type().is_dir() && entry.file_name() == ".claw"))
    });
    for entry in walk {
        let entry = entry.map_err(|error| io::Error::other(error.to_string()))?;
        if entry.file_type().is_file() {
            files.push(entry.path().to_path_buf());
        }
    }
    Ok(files)
}

fn matches_optional_filters(
    path: &Path,
    glob_filter: Option<&Pattern>,
    file_type: Option<&str>,
) -> bool {
    if let Some(glob_filter) = glob_filter {
        let path_string = path.to_string_lossy();
        if !glob_filter.matches(&path_string) && !glob_filter.matches_path(path) {
            return false;
        }
    }

    if let Some(file_type) = file_type {
        let extension = path.extension().and_then(|extension| extension.to_str());
        if extension != Some(file_type) {
            return false;
        }
    }

    true
}

fn apply_limit<T>(
    items: Vec<T>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> (Vec<T>, Option<usize>, Option<usize>) {
    let offset_value = offset.unwrap_or(0);
    let mut items = items.into_iter().skip(offset_value).collect::<Vec<_>>();
    let explicit_limit = limit.unwrap_or(250);
    if explicit_limit == 0 {
        return (items, None, (offset_value > 0).then_some(offset_value));
    }

    let truncated = items.len() > explicit_limit;
    items.truncate(explicit_limit);
    (
        items,
        truncated.then_some(explicit_limit),
        (offset_value > 0).then_some(offset_value),
    )
}

fn make_patch(original: &str, updated: &str) -> Vec<StructuredPatchHunk> {
    crate::line_diff::unified_hunks(original, updated, crate::line_diff::DEFAULT_CONTEXT)
}

fn normalize_path(path: &str) -> io::Result<PathBuf> {
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        std::env::current_dir()?.join(path)
    };
    candidate.canonicalize()
}

fn normalize_path_allow_missing(path: &str) -> io::Result<PathBuf> {
    let candidate = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        std::env::current_dir()?.join(path)
    };

    if let Ok(canonical) = candidate.canonicalize() {
        return Ok(canonical);
    }

    if let Some(parent) = candidate.parent() {
        let canonical_parent = parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf());
        if let Some(name) = candidate.file_name() {
            return Ok(canonical_parent.join(name));
        }
    }

    Ok(candidate)
}

/// Read a file with workspace boundary enforcement.
#[allow(dead_code)]
pub fn read_file_in_workspace(
    path: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    workspace_root: &Path,
) -> io::Result<ReadFileOutput> {
    let absolute_path = normalize_path(path)?;
    let canonical_root = canonicalize_workspace_root(workspace_root);
    validate_workspace_boundary(&absolute_path, &canonical_root)?;
    read_file(path, offset, limit)
}

/// Write a file with workspace boundary enforcement.
#[allow(dead_code)]
pub fn write_file_in_workspace(
    path: &str,
    content: &str,
    workspace_root: &Path,
) -> io::Result<WriteFileOutput> {
    let absolute_path = normalize_path_allow_missing(path)?;
    let canonical_root = canonicalize_workspace_root(workspace_root);
    validate_workspace_boundary(&absolute_path, &canonical_root)?;
    write_file(path, content)
}

/// Edit a file with workspace boundary enforcement.
#[allow(dead_code)]
pub fn edit_file_in_workspace(
    path: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
    workspace_root: &Path,
) -> io::Result<EditFileOutput> {
    let absolute_path = normalize_path(path)?;
    let canonical_root = canonicalize_workspace_root(workspace_root);
    validate_workspace_boundary(&absolute_path, &canonical_root)?;
    edit_file(path, old_string, new_string, replace_all)
}

/// Expand a glob pattern with workspace boundary enforcement.
#[allow(dead_code)]
pub fn glob_search_in_workspace(
    pattern: &str,
    path: Option<&str>,
    workspace_root: &Path,
) -> io::Result<GlobSearchOutput> {
    glob_search_impl(pattern, path, Some(workspace_root))
}

/// Search file contents with workspace boundary enforcement.
#[allow(dead_code)]
pub fn grep_search_in_workspace(
    input: &GrepSearchInput,
    workspace_root: &Path,
) -> io::Result<GrepSearchOutput> {
    grep_search_impl(input, Some(workspace_root))
}

/// Check whether a path is a symlink that resolves outside the workspace.
#[allow(dead_code)]
pub fn is_symlink_escape(path: &Path, workspace_root: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_symlink() {
        return Ok(false);
    }
    let resolved = path.canonicalize()?;
    let canonical_root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    Ok(!resolved.starts_with(&canonical_root))
}

/// Expand shell-style brace groups in a glob pattern.
///
/// Handles one level of braces: `foo.{a,b,c}` → `["foo.a", "foo.b", "foo.c"]`.
/// Nested braces are not expanded (uncommon in practice).
/// Patterns without braces pass through unchanged.
fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_owned()];
    };
    let Some(close) = pattern[open..].find('}').map(|i| open + i) else {
        // Unmatched brace — treat as literal.
        return vec![pattern.to_owned()];
    };
    let prefix = &pattern[..open];
    let suffix = &pattern[close + 1..];
    let alternatives = &pattern[open + 1..close];
    alternatives
        .split(',')
        .flat_map(|alt| expand_braces(&format!("{prefix}{alt}{suffix}")))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        component_contains_glob, derive_glob_walk_root, edit_file, expand_braces, glob_search,
        grep_search, is_symlink_escape, read_file, read_file_in_workspace, write_file,
        write_file_in_workspace, GrepSearchInput, MAX_WRITE_SIZE,
    };

    fn temp_path(name: &str) -> std::path::PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time should move forward")
            .as_nanos();
        std::env::temp_dir().join(format!("clawd-native-{name}-{unique}"))
    }

    #[test]
    fn edits_match_past_trailing_spaces_curly_quotes_and_crlf() {
        let path = temp_path("edit-tiers.txt");
        let path_str = path.to_string_lossy().into_owned();
        // Trailing spaces in the file, none in old_string.
        std::fs::write(&path, "fn main() {   \n    let x = 1;\n}\n").expect("write");
        edit_file(
            &path_str,
            "fn main() {\n    let x = 1;",
            "fn main() {\n    let x = 2;",
            false,
        )
        .expect("trailing spaces ignored");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "fn main() {\n    let x = 2;\n}\n"
        );
        // A curly quote in the file, a plain one in old_string.
        std::fs::write(&path, "say(\u{201C}hi\u{201D});\n").expect("write");
        edit_file(&path_str, "say(\"hi\");", "say(\"bye\");", false).expect("quotes");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "say(\"bye\");\n");
        // CRLF file, LF old_string.
        std::fs::write(&path, "a\r\nb\r\nc\r\n").expect("write");
        edit_file(&path_str, "a\nb", "a\nB", false).expect("crlf");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nB\r\nc\r\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn edits_match_past_line_numbers_and_indentation() {
        let path = temp_path("edit-numbered.txt");
        let path_str = path.to_string_lossy().into_owned();
        std::fs::write(&path, "int f() {\n    return 1;\n}\n").expect("write");
        // Copied from read_file output, numbers and all.
        edit_file(&path_str, "2\t    return 1;", "2\t    return 2;", false)
            .expect("line numbers stripped");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "int f() {\n    return 2;\n}\n"
        );
        // Indentation wrong, but only one place it can mean: the new text
        // is moved to the file's indentation.
        edit_file(&path_str, "        return 2;", "        return 3;", false).expect("indentation");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "int f() {\n    return 3;\n}\n"
        );
        // Started mid-line at no indent, the rest 4 short (Nemotron's edit).
        std::fs::write(
            &path,
            "    if (ok) {\n            int inv = 0;\n            get(&inv);\n            flag = inv != 0;\n    }\n",
        )
        .expect("write");
        edit_file(
            &path_str,
            "int inv = 0;\n        get(&inv);\n        flag = inv != 0;",
            "int inv = 0;\n        get(&inv);\n        // why\n        flag = inv == 0;",
            false,
        )
        .expect("reindented");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "    if (ok) {\n            int inv = 0;\n            get(&inv);\n            // why\n            flag = inv == 0;\n    }\n"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_missed_edit_shows_the_closest_lines() {
        let path = temp_path("edit-closest.txt");
        let path_str = path.to_string_lossy().into_owned();
        let mut text = (0..50)
            .map(|n| format!("int filler{n} = {n};\n"))
            .collect::<String>();
        text.push_str("void paint() {\n    gl->draw(w->tex, w->x, w->y);\n    if (w->blur > 0)\n        gl->blur(w->tex);\n}\n");
        std::fs::write(&path, &text).expect("write");
        let error = edit_file(
            &path_str,
            "    gl_->draw(w->tex, w->x, w->y);\n    if (w->blur)\n        gl_->blur(w->tex);",
            "x",
            false,
        )
        .expect_err("not in the file");
        let message = error.to_string();
        assert!(message.contains("The closest lines"), "{message}");
        assert!(
            message.contains("52\t    gl->draw(w->tex, w->x, w->y);"),
            "{message}"
        );
        assert!(
            message.contains("54\t        gl->blur(w->tex);"),
            "{message}"
        );
        assert!(!message.contains("filler10"), "{message}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn edits_refuse_ambiguous_old_strings() {
        let path = temp_path("edit-ambiguous.txt");
        let path_str = path.to_string_lossy().into_owned();
        std::fs::write(&path, "x = 1\ny = 2\nx = 1\n").expect("write");
        let error = edit_file(&path_str, "x = 1", "x = 3", false).expect_err("two matches");
        assert!(error.to_string().contains("found 2 matches"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "x = 1\ny = 2\nx = 1\n"
        );
        edit_file(&path_str, "x = 1", "x = 3", true).expect("replace all");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "x = 3\ny = 2\nx = 3\n"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reads_and_writes_files() {
        let path = temp_path("read-write.txt");
        let write_output = write_file(path.to_string_lossy().as_ref(), "one\ntwo\nthree")
            .expect("write should succeed");
        assert_eq!(write_output.kind, "create");

        let read_output = read_file(path.to_string_lossy().as_ref(), Some(1), Some(1))
            .expect("read should succeed");
        assert_eq!(read_output.file.content, "two");
    }

    #[test]
    fn edits_file_contents() {
        let path = temp_path("edit.txt");
        write_file(path.to_string_lossy().as_ref(), "alpha beta alpha")
            .expect("initial write should succeed");
        let output = edit_file(path.to_string_lossy().as_ref(), "alpha", "omega", true)
            .expect("edit should succeed");
        assert!(output.replace_all);
    }

    #[test]
    fn rejects_new_string_that_repeats_the_whole_file() {
        let path = temp_path("edit-whole-file.rs");
        let original = "use std::fs;\n\nfn main() {\n    let path = \"/a\";\n    fs::write(path, \"1\").unwrap();\n}\n";
        write_file(path.to_string_lossy().as_ref(), original).expect("write should succeed");
        let whole_file = original.replace("\"/a\"", "\"/b\"");
        let error = edit_file(
            path.to_string_lossy().as_ref(),
            "let path = \"/a\";",
            &whole_file,
            false,
        )
        .expect_err("whole-file new_string should be refused");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("write_file"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn allows_edits_that_keep_neighbouring_lines() {
        let path = temp_path("edit-neighbours.rs");
        let original = "fn a() {\n    one();\n}\n\nfn b() {\n    two();\n}\n";
        write_file(path.to_string_lossy().as_ref(), original).expect("write should succeed");
        // Adds a line and repeats one neighbouring line, but not all the context.
        edit_file(
            path.to_string_lossy().as_ref(),
            "    two();",
            "    two();\n    one();",
            false,
        )
        .expect("ordinary edit should succeed");
    }

    #[test]
    fn rejects_binary_files() {
        let path = temp_path("binary-test.bin");
        std::fs::write(&path, b"\x00\x01\x02\x03binary content").expect("write should succeed");
        let result = read_file(path.to_string_lossy().as_ref(), None, None);
        assert!(result.is_err());
        let error = result.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("binary"));
    }

    #[test]
    fn rejects_oversized_writes() {
        let path = temp_path("oversize-write.txt");
        let huge = "x".repeat(MAX_WRITE_SIZE + 1);
        let result = write_file(path.to_string_lossy().as_ref(), &huge);
        assert!(result.is_err());
        let error = result.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("too large"));
    }

    #[test]
    fn enforces_workspace_boundary() {
        let workspace = temp_path("workspace-boundary");
        std::fs::create_dir_all(&workspace).expect("workspace dir should be created");
        let inside = workspace.join("inside.txt");
        write_file(inside.to_string_lossy().as_ref(), "safe content")
            .expect("write inside workspace should succeed");

        // Reading inside workspace should succeed
        let result =
            read_file_in_workspace(inside.to_string_lossy().as_ref(), None, None, &workspace);
        assert!(result.is_ok());

        // Reading outside workspace should fail
        let outside = temp_path("outside-boundary.txt");
        write_file(outside.to_string_lossy().as_ref(), "unsafe content")
            .expect("write outside should succeed");
        let result =
            read_file_in_workspace(outside.to_string_lossy().as_ref(), None, None, &workspace);
        assert!(result.is_err());
        let error = result.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("escapes workspace"));
    }

    #[test]
    fn detects_symlink_escape() {
        let workspace = temp_path("symlink-workspace");
        std::fs::create_dir_all(&workspace).expect("workspace dir should be created");
        let outside = temp_path("symlink-target.txt");
        std::fs::write(&outside, "target content").expect("target should write");

        let link_path = workspace.join("escape-link.txt");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, &link_path).expect("symlink should create");
            assert!(is_symlink_escape(&link_path, &workspace).expect("check should succeed"));
        }

        // Non-symlink file should not be an escape
        let normal = workspace.join("normal.txt");
        std::fs::write(&normal, "normal content").expect("normal file should write");
        assert!(!is_symlink_escape(&normal, &workspace).expect("check should succeed"));
    }

    #[test]
    #[cfg(unix)]
    fn workspace_read_rejects_symlink_escape_regression_3007_class() {
        let workspace = temp_path("workspace-read-symlink-escape");
        let outside = temp_path("workspace-read-symlink-target");
        std::fs::create_dir_all(&workspace).expect("workspace dir should be created");
        std::fs::create_dir_all(&outside).expect("outside dir should be created");
        let outside_file = outside.join("secret.txt");
        std::fs::write(&outside_file, "outside secret").expect("outside file should write");

        let link_path = workspace.join("linked-secret.txt");
        std::os::unix::fs::symlink(&outside_file, &link_path).expect("symlink should create");

        let result =
            read_file_in_workspace(link_path.to_string_lossy().as_ref(), None, None, &workspace);

        assert!(result.is_err(), "symlink escape must be rejected");
        let error = result.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(
            error.to_string().contains("escapes workspace"),
            "error should explain workspace escape: {error}"
        );

        let _ = std::fs::remove_dir_all(&workspace);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    #[cfg(unix)]
    fn workspace_write_rejects_parent_symlink_escape_regression_3007_class() {
        let workspace = temp_path("workspace-write-symlink-escape");
        let outside = temp_path("workspace-write-symlink-target");
        std::fs::create_dir_all(&workspace).expect("workspace dir should be created");
        std::fs::create_dir_all(&outside).expect("outside dir should be created");

        let link_dir = workspace.join("linked-outside");
        std::os::unix::fs::symlink(&outside, &link_dir).expect("symlink dir should create");
        let escaped_child = link_dir.join("created.txt");

        let result = write_file_in_workspace(
            escaped_child.to_string_lossy().as_ref(),
            "must not escape",
            &workspace,
        );

        assert!(result.is_err(), "parent symlink escape must be rejected");
        let error = result.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(
            error.to_string().contains("escapes workspace"),
            "error should explain workspace escape: {error}"
        );
        assert!(
            !outside.join("created.txt").exists(),
            "write should not create through an escaping symlink"
        );

        let _ = std::fs::remove_dir_all(&workspace);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn grep_rejects_an_unknown_output_mode() {
        let error = grep_search(&GrepSearchInput {
            pattern: String::from("x"),
            path: None,
            glob: None,
            output_mode: Some(String::from("text")),
            before: None,
            after: None,
            context_short: None,
            context: None,
            line_numbers: None,
            case_insensitive: None,
            file_type: None,
            head_limit: None,
            offset: None,
            multiline: None,
        })
        .expect_err("unknown mode should fail");
        assert!(error.to_string().contains("unknown output_mode `text`"));
    }

    #[test]
    fn globs_and_greps_directory() {
        let dir = temp_path("search-dir");
        std::fs::create_dir_all(&dir).expect("directory should be created");
        let file = dir.join("demo.rs");
        write_file(
            file.to_string_lossy().as_ref(),
            "fn main() {\n println!(\"hello\");\n}\n",
        )
        .expect("file write should succeed");

        let globbed = glob_search("**/*.rs", Some(dir.to_string_lossy().as_ref()))
            .expect("glob should succeed");
        assert_eq!(globbed.num_files, 1);

        let grep_output = grep_search(&GrepSearchInput {
            pattern: String::from("hello"),
            path: Some(dir.to_string_lossy().into_owned()),
            glob: Some(String::from("**/*.rs")),
            output_mode: Some(String::from("content")),
            before: None,
            after: None,
            context_short: None,
            context: None,
            line_numbers: Some(true),
            case_insensitive: Some(false),
            file_type: None,
            head_limit: Some(10),
            offset: Some(0),
            multiline: Some(false),
        })
        .expect("grep should succeed");
        assert!(grep_output.content.unwrap_or_default().contains("hello"));
    }

    #[test]
    fn grep_skips_claw_state_and_vcs_internals_below_the_searched_folder() {
        let dir = temp_path("grep-skips");
        for sub in [".claw/sessions", ".git", "target", "src"] {
            std::fs::create_dir_all(dir.join(sub)).expect("directory should be created");
        }
        for file in [
            ".claw/sessions/s.jsonl",
            ".git/COMMIT_EDITMSG",
            "target/out.txt",
            "src/lib.rs",
        ] {
            std::fs::write(dir.join(file), "needle\n").expect("write");
        }
        let search = |path: &std::path::Path| {
            grep_search(&GrepSearchInput {
                pattern: String::from("needle"),
                path: Some(path.to_string_lossy().into_owned()),
                glob: None,
                output_mode: None,
                before: None,
                after: None,
                context_short: None,
                context: None,
                line_numbers: None,
                case_insensitive: None,
                file_type: None,
                head_limit: None,
                offset: None,
                multiline: None,
            })
            .expect("grep should succeed")
            .filenames
        };
        let found = search(&dir);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].ends_with("src/lib.rs"));
        // Searching inside claw's folder directly still works.
        assert_eq!(search(&dir.join(".claw")).len(), 1);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn expand_braces_no_braces() {
        assert_eq!(expand_braces("*.rs"), vec!["*.rs"]);
    }

    #[test]
    fn expand_braces_single_group() {
        let mut result = expand_braces("Assets/**/*.{cs,uxml,uss}");
        result.sort();
        assert_eq!(
            result,
            vec!["Assets/**/*.cs", "Assets/**/*.uss", "Assets/**/*.uxml",]
        );
    }

    #[test]
    fn expand_braces_nested() {
        let mut result = expand_braces("src/{a,b}.{rs,toml}");
        result.sort();
        assert_eq!(
            result,
            vec!["src/a.rs", "src/a.toml", "src/b.rs", "src/b.toml"]
        );
    }

    #[test]
    fn expand_braces_unmatched() {
        assert_eq!(expand_braces("foo.{bar"), vec!["foo.{bar"]);
    }

    #[test]
    fn glob_search_with_braces_finds_files() {
        let dir = temp_path("glob-braces");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.join("b.toml"), "[package]").unwrap();
        std::fs::write(dir.join("c.txt"), "hello").unwrap();

        let result =
            glob_search("*.{rs,toml}", Some(dir.to_str().unwrap())).expect("glob should succeed");
        assert_eq!(
            result.num_files, 2,
            "should match .rs and .toml but not .txt"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn glob_search_skips_common_heavy_directories() {
        let dir = temp_path("glob-ignored-dirs");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(dir.join(".build/checkouts/pkg")).unwrap();
        std::fs::create_dir_all(dir.join("target/debug/deps")).unwrap();

        std::fs::write(dir.join("src/AGENTS.md"), "src").unwrap();
        std::fs::write(dir.join("docs/AGENTS.md"), "docs").unwrap();
        std::fs::write(dir.join("node_modules/pkg/AGENTS.md"), "node_modules").unwrap();
        std::fs::write(dir.join(".build/checkouts/pkg/AGENTS.md"), ".build").unwrap();
        std::fs::write(dir.join("target/debug/deps/AGENTS.md"), "target").unwrap();

        let result =
            glob_search("**/AGENTS.md", Some(dir.to_str().unwrap())).expect("glob should succeed");

        assert_eq!(result.num_files, 2, "ignored dirs should be pruned");
        assert!(result
            .filenames
            .iter()
            .any(|path| path.ends_with("src/AGENTS.md")));
        assert!(result
            .filenames
            .iter()
            .any(|path| path.ends_with("docs/AGENTS.md")));
        assert!(!result
            .filenames
            .iter()
            .any(|path| path.contains("node_modules")
                || path.contains(".build")
                || path.contains("/target/")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn derive_glob_walk_root_stops_at_first_glob_component() {
        let root = derive_glob_walk_root("/tmp/demo/**/AGENTS.md");
        assert_eq!(root, PathBuf::from("/tmp/demo"));
        assert!(component_contains_glob("**"));
        assert!(component_contains_glob("*.rs"));
        assert!(!component_contains_glob("src"));
    }
}
