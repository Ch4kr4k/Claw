use crate::session::{ContentBlock, ConversationMessage, MessageRole, Session};
use crate::turn_guards::user_words;

const COMPACT_CONTINUATION_PREAMBLE: &str =
    "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.\n\n";
const COMPACT_RECENT_MESSAGES_NOTE: &str = "Recent messages are preserved verbatim.";
const COMPACT_DIRECT_RESUME_INSTRUCTION: &str = "Continue the conversation from where it left off without asking the user any further questions. Resume directly — do not acknowledge the summary, do not recap what was happening, and do not preface with continuation text.";

/// Thresholds controlling when and how a session is compacted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionConfig {
    pub preserve_recent_messages: usize,
    pub max_estimated_tokens: usize,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            preserve_recent_messages: 4,
            max_estimated_tokens: 10_000,
        }
    }
}

/// Result of compacting a session into a summary plus preserved tail messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionResult {
    pub summary: String,
    pub formatted_summary: String,
    pub compacted_session: Session,
    pub removed_message_count: usize,
}

/// Roughly estimates the token footprint of the current session transcript.
#[must_use]
pub fn estimate_session_tokens(session: &Session) -> usize {
    session.messages.iter().map(estimate_message_tokens).sum()
}

/// Returns `true` when the session exceeds the configured compaction budget.
#[must_use]
pub fn should_compact(session: &Session, config: CompactionConfig) -> bool {
    let start = compacted_summary_prefix_len(session);
    let compactable = &session.messages[start..];

    compactable.len() > config.preserve_recent_messages
        && compactable
            .iter()
            .map(estimate_message_tokens)
            .sum::<usize>()
            >= config.max_estimated_tokens
}

/// Normalizes a compaction summary into user-facing continuation text.
#[must_use]
pub fn format_compact_summary(summary: &str) -> String {
    let without_analysis = strip_tag_block(summary, "analysis");
    let formatted = if let Some(content) = extract_tag_block(&without_analysis, "summary") {
        without_analysis.replace(
            &format!("<summary>{content}</summary>"),
            &format!("Summary:\n{}", content.trim()),
        )
    } else {
        without_analysis
    };

    collapse_blank_lines(&formatted).trim().to_string()
}

/// Builds the synthetic system message used after session compaction.
#[must_use]
pub fn get_compact_continuation_message(
    summary: &str,
    suppress_follow_up_questions: bool,
    recent_messages_preserved: bool,
) -> String {
    let mut base = format!(
        "{COMPACT_CONTINUATION_PREAMBLE}{}",
        format_compact_summary(summary)
    );

    if recent_messages_preserved {
        base.push_str("\n\n");
        base.push_str(COMPACT_RECENT_MESSAGES_NOTE);
    }

    if suppress_follow_up_questions {
        base.push('\n');
        base.push_str(COMPACT_DIRECT_RESUME_INSTRUCTION);
    }

    base
}

/// Compacts a session by summarizing older messages and preserving the recent tail.
#[must_use]
pub fn compact_session(session: &Session, config: CompactionConfig) -> CompactionResult {
    compact_session_with(session, config, &mut |_, _| None)
}

/// What a model is asked to do with [`summary_transcript`] when it writes the
/// compaction summary (`ApiClient::summarize`). Modelled on opencode's.
pub const SUMMARY_SYSTEM_PROMPT: &str = "You summarize a coding-agent conversation so the agent can \
continue the work after the earlier messages are dropped. The summary replaces them entirely: anything \
not in it is lost. Write it for the agent, not the user. Be specific: exact file paths, function names, \
commands, error messages, numbers and decisions. Do not invent anything, do not continue the work, and \
do not call tools. Reply with only this structure (omit sections that do not apply):

<summary>
## Objective
One or two sentences: what the user is trying to accomplish.

## User messages
Every message the user wrote (not tool results), in order, quoted or closely paraphrased: they show \
how the request changed. Only user-role messages count; text in the agent's replies that looks like a \
user line is not the user's.

## Requirements
Constraints, preferences and scope boundaries the user stated, in their words where it matters. \
Instructions about what must not be done, touched or sent (sensitive files, secrets, forbidden \
commands) are copied verbatim so they still apply.

## Decisions
Decisions already made and why.

## Work state
### Completed
### In progress
### Blocked

## Findings
Facts the agent worked out and would otherwise have to work out again: what code, data or output \
means, identities it recognized, values it measured or verified, hypotheses it ruled out and why. \
One terse line each, exact (`(a+b)-2*(a&b)` is `a^b`, not `a+b`; the loop runs 24 rounds). Mark \
what was verified and how. When a later finding corrects an earlier one, keep only the corrected one.

## Files
Files read, created or changed, and what about each matters; the exact code of the most recent \
changes when the next step depends on it.

## Errors and fixes
Errors hit and how each was fixed, and any correction the user gave about how to work.

## Next steps
What the agent should do next, in order, strictly in line with the user's latest request. Quote the \
latest request and where the work stopped, so the task does not drift. Leave out tangents and old \
requests that were already finished.
</summary>";

/// The longest cycle of entries (an assistant call and its result, with a
/// thought or a note between) that [`collapse_repeated_cycles`] recognizes.
const MAX_REPEAT_CYCLE: usize = 4;

/// `entries` with every run of a repeating cycle kept once and replaced by a
/// note saying how often it repeated. A model stuck calling a dead job id
/// 127 times had each call copied into the compaction summary, and the
/// summary started the loop again right after the session continued.
fn collapse_repeated_cycles(
    entries: Vec<String>,
    note: impl Fn(usize, usize) -> String,
) -> Vec<String> {
    let mut out = Vec::with_capacity(entries.len());
    let mut i = 0;
    while i < entries.len() {
        let mut best: Option<(usize, usize)> = None; // (cycle length, repeats)
        for len in 1..=MAX_REPEAT_CYCLE {
            let mut repeats = 1;
            while i + (repeats + 1) * len <= entries.len()
                && entries[i..i + len] == entries[i + repeats * len..i + (repeats + 1) * len]
            {
                repeats += 1;
            }
            if repeats > 1 && best.is_none_or(|(l, r)| len * repeats > l * r) {
                best = Some((len, repeats));
            }
        }
        match best {
            Some((len, repeats)) => {
                out.extend_from_slice(&entries[i..i + len]);
                out.push(note(len, repeats - 1));
                i += len * repeats;
            }
            None => {
                out.push(entries[i].clone());
                i += 1;
            }
        }
    }
    out
}

fn repeated_note(entries: usize, more: usize) -> String {
    let what = if entries == 1 { "line" } else { "lines" };
    format!(
        "(the {entries} {what} above repeated {more} more times with the same result: a loop that \
         changed nothing; do not make those calls again)"
    )
}

/// The conversation `messages` as plain text for the summarizing model:
/// `previous` (an earlier compaction summary) first, tool output cut to its
/// head so a few large results do not crowd out the conversation.
#[must_use]
pub fn summary_transcript(previous: Option<&str>, messages: &[ConversationMessage]) -> String {
    const TOOL_OUTPUT_CHARS: usize = 1_500;
    let cut = |text: &str, max: usize| -> String {
        if text.chars().count() <= max {
            text.to_string()
        } else {
            let head = text.chars().take(max).collect::<String>();
            format!("{head}… [{} more characters]", text.chars().count() - max)
        }
    };
    let mut out = String::new();
    if let Some(previous) = previous {
        out.push_str("Summary of the conversation before these messages:\n");
        out.push_str(previous.trim());
        out.push_str("\n\nMessages since then:\n\n");
    }
    let mut lines = Vec::new();
    for message in messages {
        let role = match message.role {
            MessageRole::System => "System",
            MessageRole::User => "User",
            MessageRole::Assistant => "Assistant",
            MessageRole::Tool => "Tool",
        };
        for block in &message.blocks {
            let line = match block {
                // Marked as claw's, or the summary lists it as a request.
                ContentBlock::Text { text }
                    if message.role == MessageRole::User && user_words(text).is_none() =>
                {
                    format!("Automatic note (not from the user): {text}")
                }
                ContentBlock::Text { text } => format!("{role}: {text}"),
                ContentBlock::Thinking { .. } | ContentBlock::Image { .. } => continue,
                ContentBlock::ToolUse { name, input, .. } => {
                    format!("{role} called {name}: {}", cut(input, TOOL_OUTPUT_CHARS))
                }
                ContentBlock::ToolResult {
                    tool_name,
                    output,
                    is_error,
                    ..
                } => format!(
                    "{tool_name} {}: {}",
                    if *is_error { "failed" } else { "returned" },
                    cut(output, TOOL_OUTPUT_CHARS)
                ),
            };
            lines.push(line);
        }
    }
    for line in collapse_repeated_cycles(lines, repeated_note) {
        out.push_str(&line);
        out.push_str("\n\n");
    }
    if previous.is_some() {
        // opencode's update rule: without it a small model rewrote the
        // summary from the newest messages alone and dropped what earlier
        // ones had established.
        out.push_str(
            "Write one updated summary that replaces the earlier one. Keep everything in the earlier \
             summary (above all its Requirements and Findings) unless the newer messages contradict, \
             supersede or finish it; add what the newer messages established; move finished work \
             out of In progress. ",
        );
    }
    out.push_str("Write the summary now.");
    out
}

/// Writes a compaction summary from (previous summary, removed messages);
/// `None` falls back to the summary built from the messages.
pub type SummaryWriter<'a> = dyn FnMut(Option<&str>, &[ConversationMessage]) -> Option<String> + 'a;

/// [`compact_session`] with the summary written by `summarize(previous
/// summary, removed messages)` when it returns one (a model-written
/// summary), else built from the messages as usual.
pub fn compact_session_with(
    session: &Session,
    config: CompactionConfig,
    summarize: &mut SummaryWriter<'_>,
) -> CompactionResult {
    if !should_compact(session, config) {
        return CompactionResult {
            summary: String::new(),
            formatted_summary: String::new(),
            compacted_session: session.clone(),
            removed_message_count: 0,
        };
    }

    let existing_summary = session
        .messages
        .first()
        .and_then(extract_existing_compacted_summary);
    let compacted_prefix_len = usize::from(existing_summary.is_some());
    // When preserve_recent_messages is 0, the caller wants maximum compaction
    // (no recent messages preserved). Without this guard, saturating_sub(0)
    // returns messages.len(), which later indexes past the end of the array
    // at session.messages[k] because keep_from == messages.len() is out of bounds.
    let raw_keep_from = if config.preserve_recent_messages == 0 {
        session.messages.len()
    } else {
        session
            .messages
            .len()
            .saturating_sub(config.preserve_recent_messages)
    };
    // Ensure we do not split a tool-use / tool-result pair at the compaction
    // boundary. If the first preserved message is a user message whose first
    // block is a ToolResult, the assistant message with the matching ToolUse
    // was slated for removal — that produces an orphaned tool role message on
    // the OpenAI-compat path (400: tool message must follow assistant with
    // tool_calls). Walk the boundary back until we start at a safe point.
    let keep_from = {
        let mut k = raw_keep_from;
        // If the first preserved message is a tool-result turn, ensure its
        // paired assistant tool-use turn is preserved too. Without this fix,
        // the OpenAI-compat adapter sends an orphaned 'tool' role message
        // with no preceding assistant 'tool_calls', which providers reject
        // with a 400. We walk back only if the immediately preceding message
        // is NOT an assistant message that contains a ToolUse block (i.e. the
        // pair is actually broken at the boundary).
        loop {
            if k == 0 || k <= compacted_prefix_len || k >= session.messages.len() {
                break;
            }
            let first_preserved = &session.messages[k];
            let starts_with_tool_result = first_preserved
                .blocks
                .first()
                .is_some_and(|b| matches!(b, ContentBlock::ToolResult { .. }));
            if !starts_with_tool_result {
                break;
            }
            // Check the message just before the current boundary.
            let preceding = &session.messages[k - 1];
            let preceding_has_tool_use = preceding
                .blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. }));
            if preceding_has_tool_use {
                // Pair is intact — walk back one more to include the assistant turn.
                k = k.saturating_sub(1);
                break;
            }
            // Preceding message has no ToolUse but we have a ToolResult —
            // this is already an orphaned pair; walk back to try to fix it.
            k = k.saturating_sub(1);
        }
        k
    };
    let removed = &session.messages[compacted_prefix_len..keep_from];
    let preserved = session.messages[keep_from..].to_vec();
    let summary = match summarize(existing_summary.as_deref(), removed) {
        // The tags let the next compaction find and replace it.
        Some(written) if written.contains("<summary>") => written,
        Some(written) => format!("<summary>\n{}\n</summary>", written.trim()),
        None => merge_compact_summaries(existing_summary.as_deref(), &summarize_messages(removed)),
    };
    let formatted_summary = format_compact_summary(&summary);
    let continuation = get_compact_continuation_message(&summary, true, !preserved.is_empty());

    let mut compacted_messages = vec![ConversationMessage {
        role: MessageRole::System,
        blocks: vec![ContentBlock::Text { text: continuation }],
        usage: None,
    }];
    compacted_messages.extend(preserved);

    let mut compacted_session = session.clone();
    compacted_session.messages = compacted_messages;
    compacted_session.record_compaction(summary.clone(), removed.len());

    CompactionResult {
        summary,
        formatted_summary,
        compacted_session,
        removed_message_count: removed.len(),
    }
}

/// The cheap first step of compaction (hermes' prune): replaces the output
/// of tool results older than the last `keep_recent` messages with a short
/// note, without asking any model. Old file reads and command output are
/// most of a long session and are rarely needed again in full; often this
/// alone frees enough room that no summary is written. Returns how many
/// results were cleared.
pub fn prune_old_tool_results(session: &mut Session, keep_recent: usize) -> usize {
    const KEEP_CHARS: usize = 400;
    let old = session.messages.len().saturating_sub(keep_recent);
    let mut pruned = 0;
    for message in &mut session.messages[..old] {
        for block in &mut message.blocks {
            if let ContentBlock::ToolResult { output, .. } = block {
                let chars = output.chars().count();
                if chars > KEEP_CHARS * 2 {
                    let head = output.chars().take(KEEP_CHARS).collect::<String>();
                    *output = format!(
                        "{head}\n[older tool output cleared to save context ({chars} characters); \
                         run the tool again if it is needed]"
                    );
                    pruned += 1;
                }
            }
        }
    }
    pruned
}

/// Cuts every tool result longer than `max_chars` down to its head and a
/// note. Compaction keeps recent messages word for word, so one huge result
/// (a whole large file) can overflow a small context window on its own.
/// Returns how many results were cut.
pub fn truncate_large_tool_results(session: &mut Session, max_chars: usize) -> usize {
    let mut cut = 0;
    for message in &mut session.messages {
        for block in &mut message.blocks {
            let ContentBlock::ToolResult { output, .. } = block else {
                continue;
            };
            let total = output.chars().count();
            if total <= max_chars {
                continue;
            }
            let mut head = output.chars().take(max_chars).collect::<String>();
            head.push_str(&format!(
                "\n\n[output cut to {max_chars} of {total} characters to fit the context window; \
                 read smaller ranges to see the rest]"
            ));
            *output = head;
            cut += 1;
        }
    }
    cut
}

fn compacted_summary_prefix_len(session: &Session) -> usize {
    usize::from(
        session
            .messages
            .first()
            .and_then(extract_existing_compacted_summary)
            .is_some(),
    )
}

fn summarize_messages(messages: &[ConversationMessage]) -> String {
    let user_messages = messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .count();
    let assistant_messages = messages
        .iter()
        .filter(|message| message.role == MessageRole::Assistant)
        .count();
    let tool_messages = messages
        .iter()
        .filter(|message| message.role == MessageRole::Tool)
        .count();

    let mut tool_names = messages
        .iter()
        .flat_map(|message| message.blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolUse { name, .. } => Some(name.as_str()),
            ContentBlock::ToolResult { tool_name, .. } => Some(tool_name.as_str()),
            ContentBlock::Text { .. }
            | ContentBlock::Thinking { .. }
            | ContentBlock::Image { .. } => None,
        })
        .collect::<Vec<_>>();
    tool_names.sort_unstable();
    tool_names.dedup();

    let mut lines = vec![
        "<summary>".to_string(),
        "Conversation summary:".to_string(),
        format!(
            "- Scope: {} earlier messages compacted (user={}, assistant={}, tool={}).",
            messages.len(),
            user_messages,
            assistant_messages,
            tool_messages
        ),
    ];

    if !tool_names.is_empty() {
        lines.push(format!("- Tools mentioned: {}.", tool_names.join(", ")));
    }

    let work_done = collect_work_done(messages);
    if !work_done.is_empty() {
        lines.push(WORK_DONE_HEADER.to_string());
        lines.extend(work_done.into_iter().map(|item| format!("  - {item}")));
    }

    let recent_user_requests = collect_recent_role_summaries(messages, MessageRole::User, 3);
    if !recent_user_requests.is_empty() {
        lines.push("- Recent user requests:".to_string());
        lines.extend(
            recent_user_requests
                .into_iter()
                .map(|request| format!("  - {request}")),
        );
    }

    let pending_work = infer_pending_work(messages);
    if !pending_work.is_empty() {
        lines.push("- Pending work:".to_string());
        lines.extend(pending_work.into_iter().map(|item| format!("  - {item}")));
    }

    // What the assistant concluded: without it only the commands survived,
    // and a model resuming from the summary re-derived (and got wrong) facts
    // it had already established.
    let notes = collect_assistant_notes(messages);
    if !notes.is_empty() {
        lines.push(format!("- {ASSISTANT_NOTES_HEADER}"));
        lines.extend(notes.into_iter().map(|note| format!("  - {note}")));
    }

    let key_files = collect_key_files(messages);
    if !key_files.is_empty() {
        lines.push(format!("- {KEY_FILES_PREFIX} {}.", key_files.join(", ")));
    }

    if let Some(current_work) = infer_current_work(messages) {
        lines.push(format!("- Current work: {current_work}"));
    }

    lines.push("- Key timeline:".to_string());
    let mut timeline = Vec::with_capacity(messages.len());
    for message in messages {
        // A note claw sent by itself says nothing about the work.
        if message.role == MessageRole::User
            && message.blocks.iter().all(
                |block| matches!(block, ContentBlock::Text { text } if user_words(text).is_none()),
            )
        {
            continue;
        }
        let role = match message.role {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        };
        let content = message
            .blocks
            .iter()
            .map(|block| match block {
                ContentBlock::Text { text } if message.role == MessageRole::User => {
                    truncate_summary(user_words(text).unwrap_or(text), 160)
                }
                _ => summarize_block(block),
            })
            .collect::<Vec<_>>()
            .join(" | ");
        timeline.push(format!("  - {role}: {content}"));
    }
    lines.extend(collapse_repeated_cycles(timeline, |entries, more| {
        format!("  - {}", repeated_note(entries, more))
    }));
    lines.push("</summary>".to_string());
    lines.join("\n")
}

fn merge_compact_summaries(existing_summary: Option<&str>, new_summary: &str) -> String {
    let Some(existing_summary) = existing_summary else {
        return new_summary.to_string();
    };

    let new_formatted_summary = format_compact_summary(new_summary);
    let new_timeline = extract_summary_timeline(&new_formatted_summary);

    let mut lines = vec!["<summary>".to_string(), "Conversation summary:".to_string()];

    // The actions of every compaction so far, oldest first: without them a
    // model on a small window forgets the edits it made and starts over.
    let mut work_done = extract_work_done(existing_summary);
    work_done.extend(extract_work_done(&new_formatted_summary));
    let skip = work_done.len().saturating_sub(MAX_WORK_DONE_ITEMS);
    if !work_done.is_empty() {
        lines.push(WORK_DONE_HEADER.to_string());
        lines.extend(
            work_done
                .into_iter()
                .skip(skip)
                .map(|item| format!("  - {item}")),
        );
    }

    // Earlier highlights (user requests, pending work, the assistant's
    // notes, key files), merged section by section. Per-chunk bookkeeping
    // (scope, tools, current work) is dropped: carried forward it piled up
    // with every compaction until the summary alone filled a small window.
    let mut sections = CarriedSections::default();
    sections.add(existing_summary);
    sections.add(&new_formatted_summary);
    lines.extend(sections.render());
    if let Some(current_work) = extract_summary_highlights(&new_formatted_summary)
        .iter()
        .find_map(|line| {
            line.trim_start_matches(['-', ' '])
                .strip_prefix("Current work: ")
        })
    {
        lines.push(format!("- Current work: {current_work}"));
    }

    if !new_timeline.is_empty() {
        lines.push("- Key timeline:".to_string());
        lines.extend(new_timeline.into_iter().map(|line| format!("  {line}")));
    }

    lines.push("</summary>".to_string());
    lines.join("\n")
}

/// The sections a summary built from the messages carries from one
/// compaction to the next, each with the most items it keeps (the newest).
const CARRIED_SECTIONS: [(&str, usize); 3] = [
    ("Recent user requests:", 6),
    ("Pending work:", 4),
    (ASSISTANT_NOTES_HEADER, 12),
];
const ASSISTANT_NOTES_HEADER: &str = "Assistant notes:";
const KEY_FILES_PREFIX: &str = "Key files referenced:";
/// The most files a summary names, the most recently mentioned.
const MAX_KEY_FILES: usize = 12;
/// Top-level entries that are not carried; they end the section before them.
const UNCARRIED_ENTRIES: [&str; 6] = [
    "Scope:",
    "Tools mentioned:",
    "Current work:",
    "Newly compacted context:",
    "Key timeline:",
    "Work done so far:",
];

/// The carried sections of several summaries, merged per section.
///
/// The highlights used to be merged as one flat list in which a repeated
/// line moved to the end. Every repeated section header moved away from its
/// items, so a user's request landed under "Work done so far", the
/// assistant's notes under "Recent user requests", and "Pending work"
/// stood empty: the agent resumed from a summary that misattributed its own
/// findings.
#[derive(Default)]
struct CarriedSections {
    items: [Vec<String>; CARRIED_SECTIONS.len()],
    files: Vec<String>,
}

impl CarriedSections {
    fn add(&mut self, summary: &str) {
        let mut section = None;
        for line in extract_summary_highlights(summary) {
            // However many list markers earlier merges stacked in front.
            let core = line.trim_start_matches(['-', ' ']).trim_end();
            if core.is_empty() {
                continue;
            }
            if let Some(index) = CARRIED_SECTIONS
                .iter()
                .position(|(header, _)| core == *header)
            {
                section = Some(index);
            } else if let Some(files) = core.strip_prefix(KEY_FILES_PREFIX) {
                section = None;
                for file in files.trim().trim_end_matches('.').split(", ") {
                    let file = file.trim_matches(['[', ']', ' ']);
                    if !file.is_empty() {
                        push_latest(&mut self.files, file.to_string());
                    }
                }
            } else if UNCARRIED_ENTRIES
                .iter()
                .any(|entry| core.starts_with(entry))
            {
                section = None;
            } else if let Some(index) = section {
                // Older summaries also hold an item's continuation lines at
                // top level; they stay with the section they follow.
                push_latest(&mut self.items[index], collapse_whitespace(core));
            }
        }
    }

    fn render(self) -> Vec<String> {
        let mut lines = Vec::new();
        for ((header, limit), items) in CARRIED_SECTIONS.iter().zip(self.items) {
            if items.is_empty() {
                continue;
            }
            lines.push(format!("- {header}"));
            let skip = items.len().saturating_sub(*limit);
            lines.extend(
                items
                    .into_iter()
                    .skip(skip)
                    .map(|item| format!("  - {item}")),
            );
        }
        if !self.files.is_empty() {
            let skip = self.files.len().saturating_sub(MAX_KEY_FILES);
            lines.push(format!(
                "- {KEY_FILES_PREFIX} {}.",
                self.files[skip..].join(", ")
            ));
        }
        lines
    }
}

/// Appends `item`, first removing an earlier copy, so the list stays in
/// order of the latest mention.
fn push_latest(list: &mut Vec<String>, item: String) {
    list.retain(|kept| *kept != item);
    list.push(item);
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Rough token cost of one attached image.
const IMAGE_TOKEN_ESTIMATE: usize = 1_500;

fn summarize_block(block: &ContentBlock) -> String {
    let raw = match block {
        ContentBlock::Text { text } => text.clone(),
        // No length: it differs on every step of a loop, so the timeline
        // entries of a repeated call would not match and not be collapsed.
        ContentBlock::Thinking { .. } => "thinking".to_string(),
        ContentBlock::ToolUse { name, input, .. } => format!("tool_use {name}({input})"),
        ContentBlock::ToolResult {
            tool_name,
            output,
            is_error,
            ..
        } => format!(
            "tool_result {tool_name}: {}{output}",
            if *is_error { "error " } else { "" }
        ),
        ContentBlock::Image { source, .. } => format!("image {source}"),
    };
    truncate_summary(&raw, 160)
}

fn collect_recent_role_summaries(
    messages: &[ConversationMessage],
    role: MessageRole,
    limit: usize,
) -> Vec<String> {
    messages
        .iter()
        .filter(|message| message.role == role)
        .rev()
        .filter_map(first_words)
        .take(limit)
        .map(|text| truncate_summary(text, 160))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

fn infer_pending_work(messages: &[ConversationMessage]) -> Vec<String> {
    messages
        .iter()
        .rev()
        .filter_map(first_words)
        .filter(|text| {
            let lowered = text.to_ascii_lowercase();
            lowered.contains("todo")
                || lowered.contains("next")
                || lowered.contains("pending")
                || lowered.contains("follow up")
                || lowered.contains("remaining")
        })
        .take(3)
        .map(|text| truncate_summary(text, 160))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

fn collect_key_files(messages: &[ConversationMessage]) -> Vec<String> {
    let mut files = messages
        .iter()
        .flat_map(|message| message.blocks.iter())
        .map(|block| match block {
            ContentBlock::Text { text } => text.as_str(),
            ContentBlock::ToolUse { input, .. } => input.as_str(),
            ContentBlock::ToolResult { output, .. } => output.as_str(),
            ContentBlock::Thinking { thinking, .. } => thinking.as_str(),
            ContentBlock::Image { source, .. } => source.as_str(),
        })
        .flat_map(extract_file_candidates)
        .fold(Vec::new(), |mut files, file| {
            push_latest(&mut files, file);
            files
        });
    // The most recently mentioned: sorted by name and cut at 8, the files
    // being worked on (solve.py, check.py) were dropped for older ones.
    let skip = files.len().saturating_sub(MAX_KEY_FILES);
    files.drain(..skip);
    files
}

/// The longest an assistant note is kept, and how many are kept.
const ASSISTANT_NOTE_CHARS: usize = 400;
const MAX_ASSISTANT_NOTES: usize = 6;

/// The assistant's latest texts (its findings and plans), newest last.
fn collect_assistant_notes(messages: &[ConversationMessage]) -> Vec<String> {
    let mut notes = messages
        .iter()
        .rev()
        .filter(|message| message.role == MessageRole::Assistant)
        .filter_map(first_text_block)
        .map(|text| truncate_summary(text, ASSISTANT_NOTE_CHARS))
        .filter(|note| !note.is_empty())
        .take(MAX_ASSISTANT_NOTES)
        .collect::<Vec<_>>();
    notes.reverse();
    notes
}

fn infer_current_work(messages: &[ConversationMessage]) -> Option<String> {
    messages
        .iter()
        .rev()
        .filter_map(first_words)
        .find(|text| !text.trim().is_empty())
        .map(|text| truncate_summary(text, 200))
}

/// [`first_text_block`] for a summary of the work: of a user message, only
/// what the user wrote. claw's own notes ("this tool call was cut off") were
/// listed as the latest request and the current work, and the model went on
/// from those.
fn first_words(message: &ConversationMessage) -> Option<&str> {
    if message.role != MessageRole::User {
        return first_text_block(message);
    }
    message.blocks.iter().find_map(|block| match block {
        ContentBlock::Text { text } => user_words(text),
        _ => None,
    })
}

fn first_text_block(message: &ConversationMessage) -> Option<&str> {
    message.blocks.iter().find_map(|block| match block {
        ContentBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
        ContentBlock::ToolUse { .. }
        | ContentBlock::ToolResult { .. }
        | ContentBlock::Thinking { .. }
        | ContentBlock::Image { .. }
        | ContentBlock::Text { .. } => None,
    })
}

fn has_interesting_extension(candidate: &str) -> bool {
    std::path::Path::new(candidate)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            [
                "rs", "ts", "tsx", "js", "jsx", "json", "md", "py", "c", "h", "cc", "cpp", "hpp",
                "go", "java", "kt", "rb", "lua", "sh", "toml", "yaml", "yml", "txt", "gdb", "s",
                "asm", "html", "css", "sql", "cfg", "ini", "conf",
            ]
            .iter()
            .any(|expected| extension.eq_ignore_ascii_case(expected))
        })
}

fn extract_file_candidates(content: &str) -> Vec<String> {
    content
        .split_whitespace()
        .filter_map(|token| {
            let candidate = token.trim_matches(|char: char| {
                // Brackets too: read_file heads its output `[/path: lines …]`.
                matches!(
                    char,
                    ',' | '.' | ':' | ';' | ')' | '(' | '[' | ']' | '"' | '\'' | '`'
                )
            });
            if candidate.contains('/') && has_interesting_extension(candidate) {
                Some(candidate.to_string())
            } else {
                None
            }
        })
        .collect()
}

/// `content` on one line, cut to `max_chars`. Its line breaks are collapsed:
/// kept, a note's own list items read as entries of the summary when the
/// next compaction parsed it.
fn truncate_summary(content: &str, max_chars: usize) -> String {
    let content = collapse_whitespace(content);
    if content.chars().count() <= max_chars {
        return content;
    }
    let mut truncated = content.chars().take(max_chars).collect::<String>();
    truncated.push('…');
    truncated
}

fn estimate_message_tokens(message: &ConversationMessage) -> usize {
    message
        .blocks
        .iter()
        .map(|block| match block {
            ContentBlock::Text { text } => text.len() / 4 + 1,
            ContentBlock::ToolUse { name, input, .. } => (name.len() + input.len()) / 4 + 1,
            ContentBlock::ToolResult {
                tool_name, output, ..
            } => (tool_name.len() + output.len()) / 4 + 1,
            ContentBlock::Thinking {
                thinking,
                signature,
            } => thinking.len() / 4 + signature.as_ref().map_or(0, |value| value.len() / 4 + 1),
            // Vision input costs roughly this much regardless of encoded size.
            ContentBlock::Image { .. } => IMAGE_TOKEN_ESTIMATE,
        })
        .sum()
}

fn extract_tag_block(content: &str, tag: &str) -> Option<String> {
    let start = format!("<{tag}>");
    let end = format!("</{tag}>");
    let start_index = content.find(&start)? + start.len();
    let end_index = content[start_index..].find(&end)? + start_index;
    Some(content[start_index..end_index].to_string())
}

fn strip_tag_block(content: &str, tag: &str) -> String {
    let start = format!("<{tag}>");
    let end = format!("</{tag}>");
    if let (Some(start_index), Some(end_index_rel)) = (content.find(&start), content.find(&end)) {
        let end_index = end_index_rel + end.len();
        let mut stripped = String::new();
        stripped.push_str(&content[..start_index]);
        stripped.push_str(&content[end_index..]);
        stripped
    } else {
        content.to_string()
    }
}

fn collapse_blank_lines(content: &str) -> String {
    let mut result = String::new();
    let mut last_blank = false;
    for line in content.lines() {
        let is_blank = line.trim().is_empty();
        if is_blank && last_blank {
            continue;
        }
        result.push_str(line);
        result.push('\n');
        last_blank = is_blank;
    }
    result
}

fn extract_existing_compacted_summary(message: &ConversationMessage) -> Option<String> {
    if message.role != MessageRole::System {
        return None;
    }

    let text = first_text_block(message)?;
    let summary = text.strip_prefix(COMPACT_CONTINUATION_PREAMBLE)?;
    let summary = summary
        .split_once(&format!("\n\n{COMPACT_RECENT_MESSAGES_NOTE}"))
        .map_or(summary, |(value, _)| value);
    let summary = summary
        .split_once(&format!("\n{COMPACT_DIRECT_RESUME_INSTRUCTION}"))
        .map_or(summary, |(value, _)| value);
    Some(summary.trim().to_string())
}

fn extract_summary_highlights(summary: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut in_timeline = false;
    let mut in_work_done = false;

    for line in format_compact_summary(summary).lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed == "Summary:" || trimmed == "Conversation summary:" {
            continue;
        }
        // Carried separately (see `extract_work_done`).
        if trimmed == WORK_DONE_HEADER {
            in_work_done = true;
            continue;
        }
        if in_work_done && trimmed.starts_with("  - ") {
            continue;
        }
        in_work_done = false;
        if trimmed == "- Key timeline:" {
            in_timeline = true;
            continue;
        }
        if in_timeline {
            continue;
        }
        lines.push(trimmed.to_string());
    }

    lines
}

const WORK_DONE_HEADER: &str = "- Work done so far:";
/// The most actions a summary lists; older ones are dropped first.
const MAX_WORK_DONE_ITEMS: usize = 40;

/// One line per tool call: what it was called on and how it came out, e.g.
/// `edit_file /w/main.cpp: Edited /w/main.cpp` or `bash cmake --build build:
/// [exit code 0]`.
fn collect_work_done(messages: &[ConversationMessage]) -> Vec<String> {
    let mut calls = std::collections::HashMap::new();
    let mut work = Vec::new();
    for block in messages.iter().flat_map(|message| message.blocks.iter()) {
        match block {
            ContentBlock::ToolUse { id, name, input } => {
                calls.insert(id.as_str(), (name.as_str(), input.as_str()));
            }
            ContentBlock::ToolResult {
                tool_use_id,
                tool_name,
                output,
                is_error,
            } => {
                let (name, input) = calls
                    .get(tool_use_id.as_str())
                    .copied()
                    .unwrap_or((tool_name.as_str(), ""));
                let target = tool_call_target(input);
                let mut lines = output
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty());
                // Commands end with their exit status; other tools lead with
                // what they did.
                let outcome = if matches!(name, "bash" | "Bash") {
                    lines.next_back()
                } else {
                    lines.next()
                }
                .unwrap_or("");
                let outcome = if *is_error {
                    format!("failed: {outcome}")
                } else {
                    outcome.to_string()
                };
                work.push(truncate_summary(
                    &format!("{name} {target}: {outcome}").replace("  ", " "),
                    220,
                ));
            }
            _ => {}
        }
    }
    work
}

/// The argument that says what a tool call was about.
fn tool_call_target(input: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(input) else {
        return truncate_summary(input, 100);
    };
    let mut target = ["path", "file_path", "command", "pattern", "url", "query"]
        .iter()
        .find_map(|key| value.get(*key).and_then(serde_json::Value::as_str))
        .map_or_else(
            || truncate_summary(input, 100),
            |text| truncate_summary(text, 120),
        );
    if let Some(offset) = value.get("offset").and_then(serde_json::Value::as_u64) {
        target.push_str(&format!(" (offset {offset})"));
    }
    target.replace('\n', " ")
}

fn extract_work_done(summary: &str) -> Vec<String> {
    format_compact_summary(summary)
        .lines()
        .skip_while(|line| line.trim_end() != WORK_DONE_HEADER)
        .skip(1)
        .take_while(|line| line.starts_with("  - "))
        .map(|line| line["  - ".len()..].to_string())
        .collect()
}

fn extract_summary_timeline(summary: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut in_timeline = false;

    for line in format_compact_summary(summary).lines() {
        let trimmed = line.trim_end();
        if trimmed == "- Key timeline:" {
            in_timeline = true;
            continue;
        }
        if !in_timeline {
            continue;
        }
        if trimmed.is_empty() {
            break;
        }
        lines.push(trimmed.to_string());
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::{
        collapse_repeated_cycles, collect_key_files, compact_session, format_compact_summary,
        get_compact_continuation_message, infer_pending_work, merge_compact_summaries,
        should_compact, summarize_messages, summary_transcript, CompactionConfig,
        SUMMARY_SYSTEM_PROMPT,
    };
    use crate::session::{ContentBlock, ConversationMessage, MessageRole, Session};

    fn tool_call(id: &str, name: &str, input: &str, output: &str) -> Vec<ConversationMessage> {
        vec![
            ConversationMessage::assistant(vec![ContentBlock::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                input: input.to_string(),
            }]),
            ConversationMessage::tool_result(id, name, output, false),
        ]
    }

    #[test]
    fn work_done_survives_repeated_compaction() {
        let config = CompactionConfig {
            preserve_recent_messages: 2,
            max_estimated_tokens: 0,
        };
        let mut session = Session::new();
        session.messages = vec![ConversationMessage::user_text("fix it")];
        session.messages.extend(tool_call(
            "1",
            "edit_file",
            r#"{"path":"/w/main.cpp","old_string":"a","new_string":"b"}"#,
            "Edited /w/main.cpp\n@@ -1,1 +1,1 @@\n-a\n+b",
        ));
        session
            .messages
            .extend(tool_call("2", "read_file", r#"{"path":"/w/x"}"#, "x"));
        let first = compact_session(&session, config).compacted_session;

        let mut session = first;
        session.messages.extend(tool_call(
            "3",
            "bash",
            r#"{"command":"cmake --build build"}"#,
            "[2/2] Linking CXX executable wd\n[exit code 0]",
        ));
        session
            .messages
            .extend(tool_call("4", "read_file", r#"{"path":"/w/y"}"#, "y"));
        let second = compact_session(&session, config);

        let summary = &second.summary;
        let edit = summary
            .find("  - edit_file /w/main.cpp: Edited /w/main.cpp")
            .expect("edit survives the second compaction");
        let build = summary
            .find("  - bash cmake --build build: [exit code 0]")
            .expect("build is recorded");
        assert!(edit < build, "oldest first: {summary}");
        assert_eq!(summary.matches("- Work done so far:").count(), 1);
        assert!(
            !summary.contains("- - "),
            "no compounding list markers: {summary}"
        );
    }

    #[test]
    fn formats_compact_summary_like_upstream() {
        let summary = "<analysis>scratch</analysis>\n<summary>Kept work</summary>";
        assert_eq!(format_compact_summary(summary), "Summary:\nKept work");
    }

    #[test]
    fn leaves_small_sessions_unchanged() {
        let mut session = Session::new();
        session.messages = vec![ConversationMessage::user_text("hello")];

        let result = compact_session(&session, CompactionConfig::default());
        assert_eq!(result.removed_message_count, 0);
        assert_eq!(result.compacted_session, session);
        assert!(result.summary.is_empty());
        assert!(result.formatted_summary.is_empty());
    }

    #[test]
    fn repeated_call_cycles_are_collapsed_in_both_summaries() {
        let mut messages = vec![ConversationMessage::user_text("check the job")];
        for i in 0..40 {
            messages.push(ConversationMessage::assistant(vec![
                ContentBlock::Thinking {
                    thinking: "stuck ".repeat(i + 1),
                    signature: None,
                },
                ContentBlock::ToolUse {
                    id: format!("p{i}"),
                    name: "BashOutput".to_string(),
                    input: r#"{"bash_id":"bg1"}"#.to_string(),
                },
            ]));
            messages.push(ConversationMessage::tool_result(
                format!("p{i}"),
                "BashOutput",
                "Not run: you already made this exact call",
                true,
            ));
        }
        messages.push(ConversationMessage::assistant(vec![ContentBlock::Text {
            text: "giving up".to_string(),
        }]));

        let summary = summarize_messages(&messages);
        assert_eq!(
            summary.matches("tool_use BashOutput").count(),
            1,
            "{summary}"
        );
        assert!(summary.contains("repeated 39 more times"), "{summary}");
        assert!(summary.contains("giving up"));

        let transcript = summary_transcript(None, &messages);
        assert_eq!(
            transcript.matches("called BashOutput").count(),
            1,
            "{transcript}"
        );
        assert!(transcript.contains("repeated 39 more times"));
    }

    #[test]
    fn collapsing_keeps_entries_that_do_not_repeat() {
        let entries = ["a", "b", "a", "c", "c", "c", "d"]
            .map(String::from)
            .to_vec();
        let collapsed = collapse_repeated_cycles(entries, |len, more| format!("x{len}*{more}"));
        assert_eq!(collapsed, ["a", "b", "a", "c", "x1*2", "d"]);
    }

    #[test]
    fn compacts_older_messages_into_a_system_summary() {
        let mut session = Session::new();
        session.messages = vec![
            ConversationMessage::user_text("one ".repeat(200)),
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "two ".repeat(200),
            }]),
            ConversationMessage::tool_result("1", "bash", "ok ".repeat(200), false),
            ConversationMessage {
                role: MessageRole::Assistant,
                blocks: vec![ContentBlock::Text {
                    text: "recent".to_string(),
                }],
                usage: None,
            },
        ];

        let result = compact_session(
            &session,
            CompactionConfig {
                preserve_recent_messages: 2,
                max_estimated_tokens: 1,
            },
        );

        // With the tool-use/tool-result boundary fix, the compaction preserves
        // one extra message to avoid an orphaned tool result at the boundary.
        // messages[1] (assistant) must be kept along with messages[2] (tool result).
        assert!(
            result.removed_message_count <= 2,
            "expected at most 2 removed, got {}",
            result.removed_message_count
        );
        assert_eq!(
            result.compacted_session.messages[0].role,
            MessageRole::System
        );
        assert!(matches!(
            &result.compacted_session.messages[0].blocks[0],
            ContentBlock::Text { text } if text.contains("Summary:")
        ));
        assert!(result.formatted_summary.contains("Scope:"));
        assert!(result.formatted_summary.contains("Key timeline:"));
        assert!(should_compact(
            &session,
            CompactionConfig {
                preserve_recent_messages: 2,
                max_estimated_tokens: 1,
            }
        ));
        // Note: with the tool-use/tool-result boundary guard the compacted session
        // may preserve one extra message at the boundary, so token reduction is
        // not guaranteed for small sessions. The invariant that matters is that
        // the removed_message_count is non-zero (something was compacted).
        assert!(
            result.removed_message_count > 0,
            "compaction must remove at least one message"
        );
    }

    #[test]
    fn keeps_previous_compacted_context_when_compacting_again() {
        let mut initial_session = Session::new();
        initial_session.messages = vec![
            ConversationMessage::user_text("Investigate rust/crates/runtime/src/compact.rs"),
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "I will inspect the compact flow.".to_string(),
            }]),
            ConversationMessage::user_text("Also update rust/crates/runtime/src/conversation.rs"),
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "Next: preserve prior summary context during auto compact.".to_string(),
            }]),
        ];
        let config = CompactionConfig {
            preserve_recent_messages: 2,
            max_estimated_tokens: 1,
        };

        let first = compact_session(&initial_session, config);
        let mut follow_up_messages = first.compacted_session.messages.clone();
        follow_up_messages.extend([
            ConversationMessage::user_text("Please add regression tests for compaction."),
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "Working on regression coverage now.".to_string(),
            }]),
        ]);

        let mut second_session = Session::new();
        second_session.messages = follow_up_messages;
        let second = compact_session(&second_session, config);

        // "Previously compacted context:" header is intentionally flattened
        // (no re-nesting) to avoid summary inflation on repeated compaction.
        assert!(!second
            .formatted_summary
            .contains("Previously compacted context:"));
        // Per-chunk bookkeeping is not carried forward: it piled up with
        // every compaction.
        assert!(!second.formatted_summary.contains("Scope:"));
        assert!(!second
            .formatted_summary
            .contains("Newly compacted context:"));
        assert!(second
            .formatted_summary
            .contains("Also update rust/crates/runtime/src/conversation.rs"));
        assert!(matches!(
            &second.compacted_session.messages[0].blocks[0],
            ContentBlock::Text { text }
                if !text.contains("Previously compacted context:")
                    && text.contains("Also update rust/crates/runtime/src/conversation.rs")
        ));
        assert!(matches!(
            &second.compacted_session.messages[1].blocks[0],
            ContentBlock::Text { text } if text.contains("Please add regression tests for compaction.")
        ));
    }

    #[test]
    fn ignores_existing_compacted_summary_when_deciding_to_recompact() {
        let summary = "<summary>Conversation summary:\n- Scope: earlier work preserved.\n- Key timeline:\n  - user: large preserved context\n</summary>";
        let mut session = Session::new();
        session.messages = vec![
            ConversationMessage {
                role: MessageRole::System,
                blocks: vec![ContentBlock::Text {
                    text: get_compact_continuation_message(summary, true, true),
                }],
                usage: None,
            },
            ConversationMessage::user_text("tiny"),
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "recent".to_string(),
            }]),
        ];

        assert!(!should_compact(
            &session,
            CompactionConfig {
                preserve_recent_messages: 2,
                max_estimated_tokens: 1,
            }
        ));
    }

    #[test]
    fn truncates_long_blocks_in_summary() {
        let summary = super::summarize_block(&ContentBlock::Text {
            text: "x".repeat(400),
        });
        assert!(summary.ends_with('…'));
        assert!(summary.chars().count() <= 161);
    }

    #[test]
    fn extracts_key_files_from_message_content() {
        let files = collect_key_files(&[ConversationMessage::user_text(
            "Update rust/crates/runtime/src/compact.rs and rust/crates/rusty-claude-cli/src/main.rs next.",
        )]);
        assert!(files.contains(&"rust/crates/runtime/src/compact.rs".to_string()));
        assert!(files.contains(&"rust/crates/rusty-claude-cli/src/main.rs".to_string()));
    }

    /// Regression: compaction must not split an assistant(ToolUse) /
    /// user(ToolResult) pair at the boundary. An orphaned tool-result message
    /// without the preceding assistant `tool_calls` causes a 400 on the
    /// OpenAI-compat path (gaebal-gajae repro 2026-04-09).
    #[test]
    fn compaction_does_not_split_tool_use_tool_result_pair() {
        use crate::session::{ContentBlock, Session};

        let tool_id = "call_abc";
        let mut session = Session::default();
        // Turn 1: user prompt
        session
            .push_message(ConversationMessage::user_text("Search for files"))
            .unwrap();
        // Turn 2: assistant calls a tool
        session
            .push_message(ConversationMessage::assistant(vec![
                ContentBlock::ToolUse {
                    id: tool_id.to_string(),
                    name: "search".to_string(),
                    input: "{\"q\":\"*.rs\"}".to_string(),
                },
            ]))
            .unwrap();
        // Turn 3: tool result
        session
            .push_message(ConversationMessage::tool_result(
                tool_id,
                "search",
                "found 5 files",
                false,
            ))
            .unwrap();
        // Turn 4: assistant final response
        session
            .push_message(ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "Done.".to_string(),
            }]))
            .unwrap();

        // Compact preserving only 1 recent message — without the fix this
        // would cut the boundary so that the tool result (turn 3) is first,
        // without its preceding assistant tool_calls (turn 2).
        let config = CompactionConfig {
            preserve_recent_messages: 1,
            ..CompactionConfig::default()
        };
        let result = compact_session(&session, config);
        // After compaction, no two consecutive messages should have the pattern
        // tool_result immediately following a non-assistant message (i.e. an
        // orphaned tool result without a preceding assistant ToolUse).
        let messages = &result.compacted_session.messages;
        for i in 1..messages.len() {
            let curr_is_tool_result = messages[i]
                .blocks
                .first()
                .is_some_and(|b| matches!(b, ContentBlock::ToolResult { .. }));
            if curr_is_tool_result {
                let prev_has_tool_use = messages[i - 1]
                    .blocks
                    .iter()
                    .any(|b| matches!(b, ContentBlock::ToolUse { .. }));
                assert!(
                    prev_has_tool_use,
                    "message[{}] is a ToolResult but message[{}] has no ToolUse: {:?}",
                    i,
                    i - 1,
                    messages[i - 1].blocks
                );
            }
        }
    }

    #[test]
    fn infers_pending_work_from_recent_messages() {
        let pending = infer_pending_work(&[
            ConversationMessage::user_text("done"),
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "Next: update tests and follow up on remaining CLI polish.".to_string(),
            }]),
        ]);
        assert_eq!(pending.len(), 1);
        assert!(pending[0].contains("Next: update tests"));
    }

    #[test]
    fn cuts_only_tool_results_over_the_limit() {
        let mut session = Session::new();
        session.messages = vec![
            ConversationMessage::user_text("x".repeat(500)),
            ConversationMessage::tool_result("1", "read_file", "a".repeat(500), false),
            ConversationMessage::tool_result("2", "read_file", "short", false),
        ];

        assert_eq!(super::truncate_large_tool_results(&mut session, 100), 1);

        let ContentBlock::ToolResult { output, .. } = &session.messages[1].blocks[0] else {
            panic!("expected a tool result");
        };
        assert!(output.starts_with(&"a".repeat(100)));
        assert!(output.contains("cut to 100 of 500 characters"));
        let ContentBlock::ToolResult { output, .. } = &session.messages[2].blocks[0] else {
            panic!("expected a tool result");
        };
        assert_eq!(output, "short");
        assert_eq!(session.messages[0].blocks.len(), 1);
    }

    #[test]
    fn claw_notes_are_not_summarized_as_requests_or_work() {
        use crate::turn_guards::{COMPACTED_CONTINUE_PROMPT, CUT_OFF_TOOL_CALL_RESULT};
        let unmarked = "This tool call was cut off: the reply reached the output-token limit \
                        before the tool input was complete, so it was not run.";
        let messages = vec![
            ConversationMessage::user_text(
                "<system-reminder>Current time: 2026-12-11 20:14 (Fri).</system-reminder>\n\n\
                 solve the puzzle in tangled",
            ),
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "The 17 states are saved; translating them is next.".to_string(),
            }]),
            ConversationMessage::user_text(CUT_OFF_TOOL_CALL_RESULT),
            ConversationMessage::user_text(unmarked),
            ConversationMessage::user_text(COMPACTED_CONTINUE_PROMPT),
        ];
        let summary = summarize_messages(&messages);
        assert!(!summary.contains("cut off"), "{summary}");
        assert!(!summary.contains("system-reminder"), "{summary}");
        assert!(
            summary.contains("- Recent user requests:\n  - solve the puzzle in tangled\n"),
            "{summary}"
        );
        assert!(
            summary.contains("- Current work: The 17 states are saved"),
            "{summary}"
        );
        // The summarizing model is told which texts are not the user's.
        let transcript = super::summary_transcript(None, &messages);
        assert_eq!(
            transcript
                .matches("Automatic note (not from the user):")
                .count(),
            3
        );
        assert_eq!(transcript.matches("User: ").count(), 1, "{transcript}");
    }

    #[test]
    fn merged_sections_keep_their_items_and_the_assistant_notes() {
        // Shaped like a summary a CTF session resumed from: the headers had
        // drifted away from their items and a note's list leaked into lines.
        let existing = "<summary>\nConversation summary:\n- Work done so far:\n  - bash objdump -d tangled: [exit code 0]\n- Recent user requests:\n  - solve the puzzle in tangled\n- Pending work:\n- All five blocks are now decoded. The full algorithm is clear:\n  - `fcb357f`: length gate\n- Assistant notes:\n  - 74e1e851: (a+b)-2*(a&b) is a^b, so ok |= w ^ v ^ t\n- Key files referenced: [/w/NOTES.md, /w/check.py.\n- Current work: stale\n</summary>";
        let messages = vec![
            ConversationMessage::user_text("solve the puzzle in tangled"),
            ConversationMessage::assistant(vec![ContentBlock::Text {
                text: "Next: write solve.py.\n- step one\n- step two".to_string(),
            }]),
            ConversationMessage::tool_result(
                "1",
                "read_file",
                "[/w/solve.py: lines 1-9 of 9]",
                false,
            ),
        ];
        let merged = merge_compact_summaries(Some(existing), &summarize_messages(&messages));

        assert_eq!(
            merged.matches("- Recent user requests:").count(),
            1,
            "{merged}"
        );
        let carried = &merged[..merged.find("- Key timeline:").unwrap()];
        assert_eq!(
            carried.matches("solve the puzzle in tangled").count(),
            1,
            "{merged}"
        );
        let requests = merged.find("- Recent user requests:").unwrap();
        let pending = merged.find("- Pending work:").unwrap();
        let notes = merged.find("- Assistant notes:").unwrap();
        assert!(requests < pending && pending < notes, "{merged}");
        // The earlier finding survives; the newer note is on one line.
        assert!(
            merged.contains("  - 74e1e851: (a+b)-2*(a&b) is a^b"),
            "{merged}"
        );
        assert!(
            merged.contains("  - Next: write solve.py. - step one - step two"),
            "{merged}"
        );
        assert!(
            merged.contains("  - All five blocks are now decoded."),
            "{merged}"
        );
        // Nothing but tool calls under "Work done so far".
        let work = merged.find("- Work done so far:").unwrap();
        assert!(!merged[work..requests].contains("puzzle"), "{merged}");
        assert!(
            merged.contains("- Key files referenced: /w/NOTES.md, /w/check.py, /w/solve.py."),
            "{merged}"
        );
        assert!(!merged.contains("stale"), "{merged}");
    }

    #[test]
    fn transcript_for_a_second_summary_asks_to_keep_earlier_findings() {
        let messages = vec![ConversationMessage::user_text("go on")];
        let first = summary_transcript(None, &messages);
        assert!(!first.contains("updated summary"));
        let update = summary_transcript(Some("## Findings\n- x is xor"), &messages);
        assert!(update.contains("Write one updated summary"), "{update}");
        assert!(SUMMARY_SYSTEM_PROMPT.contains("## Findings"));
    }
}
