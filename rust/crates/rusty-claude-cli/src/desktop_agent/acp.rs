//! `claw acp serve`: the desktop agent speaking the Agent Client Protocol
//! (<https://agentclientprotocol.com>, version 1), so an editor such as Zed
//! can run claw as its agent.
//!
//! JSON-RPC 2.0, one message per line on stdin and stdout. The desktop
//! agent runs unchanged: its JSON-lines events are translated here
//! ([`translate`]) into `session/update` notifications and
//! `session/request_permission` requests, and the editor's requests into its
//! commands ([`spawn_reader`]). One session per process: the editor starts
//! one `claw acp serve` per agent thread.
//!
//! Supported: `initialize`, `session/new` (its `cwd`; claw's own MCP
//! servers, not the editor's), `session/prompt` (text, resource links and
//! embedded text resources), `session/cancel`, permission requests, and
//! claw's slash commands typed as a prompt. Not supported: `session/load`,
//! modes, images in prompts, the editor's file system and terminals.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};

use serde_json::{json, Value};

use super::{Command, Reply, CURRENT_ABORT, TURN_RUNNING};

/// The ACP version claw speaks.
pub(super) const PROTOCOL_VERSION: u64 = 1;

/// What the model should know about the client it is talking through.
pub(super) const ACP_PROMPT: &str = "# Editor\nThe user is talking to you through their editor (an Agent Client Protocol client such as Zed), which renders your replies as Markdown and shows your tool calls. The editor asks the user before risky commands. It cannot show questions: decide yourself and say what you chose.";

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The real stdout: protocol messages only. Everything else claw prints
/// goes to stderr (see [`take_stdout`]).
static OUT: Mutex<Option<File>> = Mutex::new(None);
static SESSION_ID: Mutex<String> = Mutex::new(String::new());
/// Tool calls shown to the editor whose result has not come yet:
/// `(toolCallId, name, input)`, in the order they were made.
static OPEN_CALLS: Mutex<VecDeque<(String, String, String)>> = Mutex::new(VecDeque::new());
/// The id of the `session/prompt` request being worked on.
static PROMPT_REQUEST: Mutex<Option<Value>> = Mutex::new(None);
/// Set by `session/cancel` during the prompt being worked on.
static CANCELLED: AtomicBool = AtomicBool::new(false);
static NEXT_CALL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keeps the real stdout for protocol messages and points fd 1 at stderr,
/// so nothing else claw prints (notices, a hook's output) can corrupt the
/// stream.
#[cfg(unix)]
pub(super) fn take_stdout() -> io::Result<()> {
    use std::os::fd::{AsFd, AsRawFd};
    io::stdout().flush()?;
    let saved = io::stdout().as_fd().try_clone_to_owned()?;
    nix::unistd::dup2(io::stderr().as_raw_fd(), 1).map_err(io::Error::from)?;
    *lock(&OUT) = Some(File::from(saved));
    ACTIVE.store(true, Ordering::Relaxed);
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn take_stdout() -> io::Result<()> {
    Err(io::Error::other("claw acp serve needs a Unix system"))
}

/// Writes one protocol message.
pub(super) fn send(message: &Value) {
    let line = message.to_string();
    let mut out = lock(&OUT);
    if let Some(out) = out.as_mut() {
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn respond(id: &Value, result: Value) {
    send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn respond_error(id: &Value, code: i64, message: &str) {
    send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
}

fn update(update: Value) {
    let session_id = lock(&SESSION_ID).clone();
    send(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": session_id, "update": update},
    }));
}

/// What the agent's capabilities are, for `initialize`.
fn initialize_result(requested: Option<u64>) -> Value {
    json!({
        "protocolVersion": requested.filter(|v| *v == PROTOCOL_VERSION).unwrap_or(PROTOCOL_VERSION),
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
            "mcpCapabilities": {"http": true, "sse": false},
        },
        "agentInfo": {"name": "claw", "title": "claw", "version": crate::VERSION},
        "authMethods": [],
    })
}

/// What the editor asked for before claw starts: a new session or an
/// earlier one to load, in `cwd`.
pub(super) struct Opening {
    /// The `session/new` or `session/load` request, answered once claw is
    /// ready.
    pub request: Value,
    pub cwd: PathBuf,
    /// The session `session/load` names; `None` for `session/new`.
    pub load: Option<String>,
}

/// Answers `initialize` and waits for `session/new` or `session/load`. The
/// editor's MCP servers are handed to claw's config here, before it is
/// read. `None` when stdin closes first.
pub(super) fn handshake() -> Option<Opening> {
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { return None };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            send(
                &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}}),
            );
            continue;
        };
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let method = message.get("method").and_then(Value::as_str);
        match method {
            Some("initialize") => {
                let requested = message
                    .pointer("/params/protocolVersion")
                    .and_then(Value::as_u64);
                respond(&id, initialize_result(requested));
            }
            Some(method @ ("session/new" | "session/load")) => {
                let cwd = message
                    .pointer("/params/cwd")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
                    .filter(|cwd| cwd.is_absolute());
                let Some(cwd) = cwd else {
                    respond_error(&id, -32602, &format!("{method} needs an absolute cwd"));
                    continue;
                };
                let load = if method == "session/load" {
                    match message.pointer("/params/sessionId").and_then(Value::as_str) {
                        Some(session) => Some(session.to_string()),
                        None => {
                            respond_error(&id, -32602, "session/load needs a sessionId");
                            continue;
                        }
                    }
                } else {
                    None
                };
                let servers = message
                    .pointer("/params/mcpServers")
                    .and_then(Value::as_array)
                    .map(|servers| mcp_servers(servers))
                    .unwrap_or_default();
                runtime::set_session_mcp_servers(servers);
                return Some(Opening {
                    request: id,
                    cwd,
                    load,
                });
            }
            Some(_) => respond_error(&id, -32600, "create a session first (session/new)"),
            None => {}
        }
    }
    None
}

/// The editor's MCP servers as claw's config has them: stdio ones and,
/// since claw advertises `mcpCapabilities.http`, HTTP ones. Others are
/// skipped.
fn mcp_servers(servers: &[Value]) -> std::collections::BTreeMap<String, runtime::McpServerConfig> {
    let pairs = |value: Option<&Value>| -> std::collections::BTreeMap<String, String> {
        value
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some((
                            item.get("name")?.as_str()?.to_string(),
                            item.get("value")?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut out = std::collections::BTreeMap::new();
    for server in servers {
        let Some(name) = server.get("name").and_then(Value::as_str) else {
            continue;
        };
        let config = match server.get("type").and_then(Value::as_str) {
            None | Some("stdio") => {
                let Some(command) = server.get("command").and_then(Value::as_str) else {
                    continue;
                };
                runtime::McpServerConfig::Stdio(runtime::McpStdioServerConfig {
                    command: command.to_string(),
                    args: server
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|args| {
                            args.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    env: pairs(server.get("env")),
                    tool_call_timeout_ms: None,
                })
            }
            Some("http") => {
                let Some(url) = server.get("url").and_then(Value::as_str) else {
                    continue;
                };
                runtime::McpServerConfig::Http(runtime::McpRemoteServerConfig {
                    url: url.to_string(),
                    headers: pairs(server.get("headers")),
                    headers_helper: None,
                    oauth: None,
                })
            }
            Some(_) => continue,
        };
        out.insert(name.to_string(), config);
    }
    out
}

/// Answers `session/new` once claw's session exists.
pub(super) fn session_created(request: &Value, session_id: &str) {
    session_id.clone_into(&mut lock(&SESSION_ID));
    respond(request, json!({"sessionId": session_id}));
}

/// Answers `session/load`: the conversation so far is sent again as
/// updates (prompts, replies, tool calls with their results), then the
/// request is answered.
pub(super) fn session_loaded(
    request: &Value,
    session_id: &str,
    messages: &[runtime::ConversationMessage],
) {
    session_id.clone_into(&mut lock(&SESSION_ID));
    for message in messages {
        for update_value in replay(message) {
            update(update_value);
        }
    }
    respond(request, json!({}));
}

/// Answers a `session/load` that could not be done.
pub(super) fn session_load_failed(request: &Value, session_id: &str, error: &str) {
    send(&json!({"jsonrpc": "2.0", "id": request, "error": {
        "code": -32002,
        "message": format!("could not load session {session_id}: {error}"),
        "data": {"sessionId": session_id},
    }}));
}

/// The updates that show one saved message again.
fn replay(message: &runtime::ConversationMessage) -> Vec<Value> {
    use runtime::{ContentBlock, MessageRole};
    let user = message.role == MessageRole::User;
    let mut updates = Vec::new();
    for block in &message.blocks {
        match block {
            ContentBlock::Text { text } if text.trim().is_empty() => {}
            ContentBlock::Text { text } => updates.push(json!({
                "sessionUpdate": if user { "user_message_chunk" } else { "agent_message_chunk" },
                "content": {"type": "text", "text": text},
            })),
            ContentBlock::ToolUse { id, name, input } => {
                let input: Value = serde_json::from_str(input).unwrap_or(Value::Null);
                updates.push(json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": id,
                    "title": tool_title(name, &input),
                    "kind": tool_kind(name),
                    "status": "completed",
                    "rawInput": input,
                }));
            }
            ContentBlock::ToolResult {
                tool_use_id,
                output,
                is_error,
                ..
            } => updates.push(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": tool_use_id,
                "status": if *is_error { "failed" } else { "completed" },
                "content": [{"type": "content", "content": {"type": "text", "text": output}}],
            })),
            ContentBlock::Thinking { .. } | ContentBlock::Image { .. } => {}
        }
    }
    updates
}

/// The prompt's content as the text claw sends the model: text as it is,
/// files the editor attached by reference or with their text.
fn prompt_text(blocks: &[Value]) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        let field = |key: &str| block.get(key).and_then(Value::as_str).unwrap_or_default();
        match field("type") {
            "text" => parts.push(field("text").to_string()),
            "resource_link" => parts.push(format!("[file: {}]", file_path(field("uri")))),
            // Saved to a private file and attached the way the desktop app
            // attaches pictures (`[Attached file: …]`).
            "image" => match save_image(field("data"), field("mimeType")) {
                Ok(path) => parts.push(format!("[Attached file: {}]", path.display())),
                Err(error) => parts.push(format!("[an image could not be attached: {error}]")),
            },
            "resource" => {
                let resource = block.get("resource").cloned().unwrap_or_default();
                let uri = resource
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match resource.get("text").and_then(Value::as_str) {
                    Some(text) => parts.push(format!(
                        "[file: {}]\n```\n{}\n```",
                        file_path(uri),
                        text.trim_end()
                    )),
                    None => parts.push(format!("[file: {}]", file_path(uri))),
                }
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

/// Where this process keeps the pictures the editor sent; removed when it
/// exits (see [`remove_images`]).
fn image_dir() -> PathBuf {
    std::env::temp_dir().join(format!("claw-acp-images-{}", std::process::id()))
}

fn save_image(data: &str, mime_type: &str) -> Result<PathBuf, String> {
    let bytes = base64_decode(data).ok_or("it is not valid base64")?;
    let ext = match mime_type {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    };
    let dir = image_dir();
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!(
        "image-{}.{ext}",
        NEXT_CALL.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
    Ok(path)
}

pub(super) fn remove_images() {
    let _ = std::fs::remove_dir_all(image_dir());
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn file_path(uri: &str) -> &str {
    uri.strip_prefix("file://").unwrap_or(uri)
}

/// Reads the editor's messages until stdin closes: prompts go to the turn
/// loop, cancels and permission answers to the running turn.
pub(super) fn spawn_reader(commands: mpsc::Sender<Command>, replies: mpsc::Sender<Reply>) {
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                send(
                    &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}}),
                );
                continue;
            };
            if !handle(&message, &commands, &replies) {
                break;
            }
        }
        // The editor is gone: stop whatever runs.
        cancel_turn(&replies);
    });
}

fn cancel_turn(replies: &mpsc::Sender<Reply>) {
    if let Some(signal) = lock(&CURRENT_ABORT).as_ref() {
        signal.abort();
    }
    let _ = replies.send(Reply::Cancel);
}

/// Handles one message from the editor; false when the agent should stop.
fn handle(
    message: &Value,
    commands: &mpsc::Sender<Command>,
    replies: &mpsc::Sender<Reply>,
) -> bool {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str);
    let session_ok = || {
        message.pointer("/params/sessionId").and_then(Value::as_str)
            == Some(lock(&SESSION_ID).as_str())
    };
    match (method, id) {
        // The answer to a permission request claw sent.
        (None, Some(id)) => {
            let Some(id) = id.as_u64() else { return true };
            let outcome = message.pointer("/result/outcome");
            let decision = match (
                outcome
                    .and_then(|o| o.get("outcome"))
                    .and_then(Value::as_str),
                outcome
                    .and_then(|o| o.get("optionId"))
                    .and_then(Value::as_str),
            ) {
                (Some("selected"), Some(option @ ("allow" | "always"))) => option,
                _ => "deny",
            };
            replies
                .send(Reply::Permission {
                    id,
                    decision: decision.to_string(),
                })
                .is_ok()
        }
        (Some("session/cancel"), None) => {
            if session_ok() {
                CANCELLED.store(true, Ordering::SeqCst);
                cancel_turn(replies);
            }
            true
        }
        (Some(_), None) => true,
        (Some("initialize"), Some(id)) => {
            let requested = message
                .pointer("/params/protocolVersion")
                .and_then(Value::as_u64);
            respond(&id, initialize_result(requested));
            true
        }
        (Some("session/prompt"), Some(id)) => {
            if !session_ok() {
                send(&json!({"jsonrpc": "2.0", "id": id, "error": {
                    "code": -32002, "message": "unknown session",
                    "data": {"sessionId": message.pointer("/params/sessionId")},
                }}));
                return true;
            }
            let busy = TURN_RUNNING.load(Ordering::SeqCst) || lock(&PROMPT_REQUEST).is_some();
            if busy {
                respond_error(&id, -32600, "a prompt is already running in this session");
                return true;
            }
            let blocks = message
                .pointer("/params/prompt")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let text = prompt_text(&blocks);
            if text.trim().is_empty() {
                respond_error(&id, -32602, "the prompt has no text");
                return true;
            }
            CANCELLED.store(false, Ordering::SeqCst);
            *lock(&PROMPT_REQUEST) = Some(id);
            commands.send(Command::Prompt(text)).is_ok()
        }
        (Some("session/new" | "session/load"), Some(id)) => {
            respond_error(
                &id,
                -32601,
                "claw serves one session per process: start another `claw acp serve`",
            );
            true
        }
        (Some(_), Some(id)) => {
            respond_error(&id, -32601, "method not found");
            true
        }
        (None, None) => true,
    }
}

/// Answers the `session/prompt` being worked on once claw is done with it.
pub(super) fn finish_prompt() {
    let Some(id) = lock(&PROMPT_REQUEST).take() else {
        return;
    };
    // Calls left open (a stopped turn) are closed for the editor.
    let open: Vec<_> = lock(&OPEN_CALLS).drain(..).collect();
    let cancelled = CANCELLED.swap(false, Ordering::SeqCst);
    for (call, _, _) in open {
        update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": call, "status": "failed"}),
        );
    }
    let reason = if cancelled { "cancelled" } else { "end_turn" };
    respond(&id, json!({"stopReason": reason}));
}

/// ACP's tool kind for one of claw's tools.
fn tool_kind(name: &str) -> &'static str {
    match name {
        "read_file" | "Read" | "NotebookRead" | "ReadDocument" => "read",
        "write_file" | "Write" | "edit_file" | "Edit" | "MultiEdit" | "NotebookEdit" => "edit",
        "bash" | "Bash" | "PowerShell" | "REPL" | "Pty" => "execute",
        "grep_search" | "Grep" | "glob_search" | "Glob" | "CodeSearch" | "ToolSearch" => "search",
        "WebFetch" | "WebSearch" | "Download" => "fetch",
        _ => "other",
    }
}

/// A one-line title for a tool call, as the editor lists it.
fn tool_title(name: &str, input: &Value) -> String {
    let field = |key: &str| input.get(key).and_then(Value::as_str);
    let detail = field("command")
        .or_else(|| field("file_path"))
        .or_else(|| field("path"))
        .or_else(|| field("pattern"))
        .or_else(|| field("url"))
        .or_else(|| field("query"))
        .or_else(|| field("description"));
    match detail {
        Some(detail) => {
            let detail: String = detail
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect();
            format!("{name}: {detail}")
        }
        None => name.to_string(),
    }
}

fn locations(input: &Value) -> Vec<Value> {
    let path = input
        .get("file_path")
        .or_else(|| input.get("path"))
        .and_then(Value::as_str);
    path.map(|path| {
        let path = PathBuf::from(path);
        let path = if path.is_absolute() {
            path
        } else {
            std::env::current_dir().unwrap_or_default().join(path)
        };
        vec![json!({"path": path})]
    })
    .unwrap_or_default()
}

/// Sends what one desktop-agent event means to the editor.
pub(super) fn translate(event: &Value) {
    let field = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
    match field("ev") {
        "text" => update(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": field("text")},
        })),
        "thinking" => update(json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": field("text")},
        })),
        "tool_call" => {
            let name = field("name").to_string();
            let raw = field("input").to_string();
            let input: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            let id = match field("id") {
                "" => format!("call-{}", NEXT_CALL.fetch_add(1, Ordering::Relaxed)),
                id => id.to_string(),
            };
            lock(&OPEN_CALLS).push_back((id.clone(), name.clone(), raw));
            update(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "title": tool_title(&name, &input),
                "kind": tool_kind(&name),
                "status": "in_progress",
                "rawInput": input,
                "locations": locations(&input),
            }));
        }
        "tool_result" => {
            let name = field("name");
            // Results arrive in the order of the calls.
            let id = {
                let mut open = lock(&OPEN_CALLS);
                let index = open.iter().position(|(_, call, _)| call == name);
                index
                    .and_then(|index| open.remove(index))
                    .map(|(id, _, _)| id)
            };
            let Some(id) = id else { return };
            let failed = event
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": if failed { "failed" } else { "completed" },
                "content": [{"type": "content", "content": {"type": "text", "text": field("output")}}],
            }));
        }
        "permission" => {
            let name = field("tool");
            let raw = field("input");
            let input: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
            let call = lock(&OPEN_CALLS)
                .iter()
                .find(|(_, call, call_input)| call == name && call_input == raw)
                .map(|(id, _, _)| id.clone())
                .unwrap_or_else(|| format!("call-{}", NEXT_CALL.fetch_add(1, Ordering::Relaxed)));
            let session_id = lock(&SESSION_ID).clone();
            send(&json!({
                "jsonrpc": "2.0",
                "id": event.get("id"),
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": {
                        "toolCallId": call,
                        "title": tool_title(name, &input),
                        "kind": tool_kind(name),
                        "rawInput": input,
                    },
                    "options": [
                        {"optionId": "allow", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "always", "name": "Always allow", "kind": "allow_always"},
                        {"optionId": "deny", "name": "Deny", "kind": "reject_once"},
                    ],
                },
            }));
        }
        // What claw says besides the reply: a slash command's output, a
        // child thread's report, an error.
        "notice" | "info" => update(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": format!("\n{}\n", field("text"))},
        })),
        "error" => update(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": format!("\n**Error:** {}\n", field("message"))},
        })),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{prompt_text, tool_kind, tool_title};
    use serde_json::json;

    #[test]
    fn prompt_blocks_become_one_text() {
        // A PNG signature, base64.
        let png = "iVBORw0KGgo=";
        let text = prompt_text(&[
            json!({"type": "text", "text": "fix this"}),
            json!({"type": "resource_link", "uri": "file:///w/a.rs", "name": "a.rs"}),
            json!({"type": "resource", "resource": {"uri": "file:///w/b.rs", "text": "fn b() {}\n"}}),
            json!({"type": "image", "data": png, "mimeType": "image/png"}),
        ]);
        let (head, image) = text.rsplit_once("\n\n").unwrap();
        assert_eq!(
            head,
            "fix this\n\n[file: /w/a.rs]\n\n[file: /w/b.rs]\n```\nfn b() {}\n```"
        );
        // The picture is saved and attached as the desktop app attaches one.
        let path = image
            .strip_prefix("[Attached file: ")
            .and_then(|rest| rest.strip_suffix(']'))
            .expect(image);
        assert_eq!(
            std::fs::read(path).unwrap(),
            [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
        );
        super::remove_images();
        assert!(!std::path::Path::new(path).exists());
    }

    #[test]
    fn base64_decodes_what_editors_send() {
        assert_eq!(super::base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(
            super::base64_decode("aGVsbG8gd29ybGQ").unwrap(),
            b"hello world"
        );
        assert!(super::base64_decode("not*base64").is_none());
    }

    #[test]
    fn editor_mcp_servers_become_claws() {
        let servers = super::mcp_servers(&[
            json!({"name": "fs", "command": "/bin/mcp-fs", "args": ["--root", "/w"], "env": [{"name": "A", "value": "1"}]}),
            json!({"type": "http", "name": "web", "url": "https://x/mcp", "headers": []}),
            json!({"type": "sse", "name": "old", "url": "https://y"}),
            json!({"name": "broken"}),
        ]);
        assert_eq!(servers.keys().collect::<Vec<_>>(), ["fs", "web"]);
        match &servers["fs"] {
            runtime::McpServerConfig::Stdio(stdio) => {
                assert_eq!(stdio.args, ["--root", "/w"]);
                assert_eq!(stdio.env["A"], "1");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_saved_conversation_replays_as_updates() {
        use runtime::{ContentBlock, ConversationMessage};
        let user = ConversationMessage::user_text("fix it".to_string());
        let assistant = ConversationMessage::assistant(vec![
            ContentBlock::Text {
                text: "on it".to_string(),
            },
            ContentBlock::ToolUse {
                id: "t1".to_string(),
                name: "bash".to_string(),
                input: r#"{"command":"ls"}"#.to_string(),
            },
        ]);
        let kinds: Vec<_> = [user, assistant]
            .iter()
            .flat_map(super::replay)
            .map(|u| u["sessionUpdate"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            kinds,
            ["user_message_chunk", "agent_message_chunk", "tool_call"]
        );
    }

    #[test]
    fn tools_get_a_kind_and_a_short_title() {
        assert_eq!(tool_kind("bash"), "execute");
        assert_eq!(tool_kind("edit_file"), "edit");
        assert_eq!(tool_kind("SomethingElse"), "other");
        assert_eq!(
            tool_title("bash", &json!({"command": "cargo test\necho done"})),
            "bash: cargo test"
        );
        assert_eq!(tool_title("TodoWrite", &json!({})), "TodoWrite");
    }
}
