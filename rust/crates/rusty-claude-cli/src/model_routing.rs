//! Approvals, side tasks, which tools a request sends, reply budgets, fallbacks and API error wording.

#[allow(clippy::wildcard_imports)]
use super::*;

/// Approvals given with "always (this session)": `tool:key`, where the key is
/// the risky command's first two words for bash and empty for other tools.
pub(crate) static SESSION_APPROVALS: std::sync::Mutex<BTreeSet<String>> =
    std::sync::Mutex::new(BTreeSet::new());

/// What an "always" answer covers for this request.
pub(crate) fn session_approval_key(tool_name: &str, command: Option<&str>) -> String {
    match command {
        Some(command) if tool_name == "bash" => {
            format!("bash:{}", runtime::bash_approval_key(command))
        }
        _ => format!("{tool_name}:"),
    }
}

pub(crate) fn permission_request_approval_key(
    request: &runtime::PermissionRequest,
    command: Option<&str>,
) -> String {
    if runtime::is_host_execution_request(&request.tool_name, &request.input) {
        // Serialize the tuple to avoid ambiguous delimiter-based scope keys.
        format!(
            "host:{}",
            serde_json::json!([std::env::current_dir().ok(), request.input])
        )
    } else {
        session_approval_key(&request.tool_name, command)
    }
}

/// What the permission box shows for a request: a title and a preview of
/// what the tool will do (the command, the file and its change, the query).
pub(crate) fn approval_request(
    request: &runtime::PermissionRequest,
    command: Option<&str>,
    session_scope: &str,
) -> approval::Request {
    let input = serde_json::from_str::<serde_json::Value>(&request.input).ok();
    let field = |key: &str| {
        input
            .as_ref()
            .and_then(|value| value.get(key))
            .and_then(serde_json::Value::as_str)
    };
    let lines_of = |text: &str, prefix: &str, max: usize| {
        let all = text.lines().collect::<Vec<_>>();
        let mut out = all
            .iter()
            .take(max)
            .map(|line| format!("{prefix}{line}"))
            .collect::<Vec<_>>();
        if all.len() > max {
            out.push(format!("… +{} lines", all.len() - max));
        }
        out
    };
    let path = field("file_path")
        .or_else(|| field("filePath"))
        .or_else(|| field("path"));
    let (title, subject) = match (request.tool_name.as_str(), command) {
        ("bash" | "Bash", Some(command)) => {
            let mut subject = command.lines().map(str::to_string).collect::<Vec<_>>();
            if let Some(description) = field("description").filter(|d| !d.trim().is_empty()) {
                subject.push(String::new());
                subject.push(description.to_string());
            }
            let title = if runtime::is_host_execution_request(&request.tool_name, &request.input) {
                "Host command (outside sandbox)"
            } else {
                "Bash command"
            };
            (title.to_string(), subject)
        }
        ("edit_file" | "Edit", _) => {
            let mut subject = vec![path.unwrap_or("?").to_string(), String::new()];
            subject.extend(lines_of(field("old_string").unwrap_or_default(), "- ", 6));
            subject.extend(lines_of(field("new_string").unwrap_or_default(), "+ ", 6));
            ("Edit file".to_string(), subject)
        }
        ("write_file" | "Write", _) => {
            let mut subject = vec![path.unwrap_or("?").to_string(), String::new()];
            subject.extend(lines_of(field("content").unwrap_or_default(), "", 8));
            ("Write file".to_string(), subject)
        }
        ("web_search" | "WebSearch", _) => (
            "Web search".to_string(),
            vec![field("query").unwrap_or("?").to_string()],
        ),
        ("web_fetch" | "WebFetch", _) => (
            "Fetch".to_string(),
            vec![field("url").unwrap_or("?").to_string()],
        ),
        ("com" | "COM", _) => (
            "Automate a Windows application (COM)".to_string(),
            vec![com_summary(&request.input)],
        ),
        ("x11" | "X11", _) => (
            "Control the desktop".to_string(),
            vec![x11_summary(&request.input)],
        ),
        ("download" | "Download", _) => (
            "Download".to_string(),
            vec![
                field("url").unwrap_or("?").to_string(),
                format!("to {}", field("save_to").unwrap_or("~/Downloads")),
            ],
        ),
        (name, _) => (
            format!("Tool: {name}"),
            truncate_for_summary(&request.input, 600)
                .lines()
                .map(str::to_string)
                .collect(),
        ),
    };
    approval::Request {
        title,
        subject,
        note: request.reason.clone(),
        session_scope: session_scope.to_string(),
    }
}

/// The model for side tasks (compaction summaries, `/btw`): setting
/// `auxiliaryModel`, aliases resolved, so they do not spend the main
/// model's quota and keep working while it is rate-limited (hermes calls it
/// the auxiliary client). `None` when unset: the main model does them.
pub(crate) fn auxiliary_model() -> Option<(String, ApiProviderClient)> {
    let model = runtime::read_user_setting("auxiliaryModel")
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())?;
    let model = resolve_model_alias_with_config(&model);
    runtime::model_server::ensure_for_model(&model);
    let client = ApiProviderClient::from_model_with_anthropic_auth(&model, None).ok()?;
    Some((model, client))
}

pub(crate) const SIDE_TASK_TIMEOUT: Duration = Duration::from_secs(180);
/// For a `local/` model: a llama-server with `--parallel 1` queues the side
/// request behind the turn's running step, which can take minutes.
pub(crate) const SIDE_TASK_TIMEOUT_LOCAL: Duration = Duration::from_secs(900);

/// Sends a side-task `request` (no tools, not shown) to the auxiliary model
/// when one is set, else, or when that fails, to `fallback` with its model.
/// The reply's text, trimmed.
pub(crate) fn side_task_text(
    runtime: &tokio::runtime::Runtime,
    mut request: MessageRequest,
    fallback: Option<(&str, &ApiProviderClient)>,
) -> Result<String, String> {
    let send = |request: &MessageRequest, client: &ApiProviderClient| {
        // A local server with one slot answers it only after the running
        // step, so it waits longer there.
        let limit = if request.model.starts_with("local/") {
            SIDE_TASK_TIMEOUT_LOCAL
        } else {
            SIDE_TASK_TIMEOUT
        };
        runtime
            .block_on(async { tokio::time::timeout(limit, client.send_message(request)).await })
            .map_err(|_| "timed out".to_string())?
            .map_err(|error| error.to_string())
            .map(|response| {
                response
                    .content
                    .into_iter()
                    .filter_map(|block| match block {
                        OutputContentBlock::Text { text } => Some(text),
                        _ => None,
                    })
                    .collect::<String>()
                    .trim()
                    .to_string()
            })
    };
    let budget = request.max_tokens;
    let mut last_error = "no model for the side task".to_string();
    if let Some((model, client)) = auxiliary_model() {
        request.model.clone_from(&model);
        request.max_tokens = budget.min(max_tokens_for_model(&model));
        match send(&request, &client) {
            Ok(text) if !text.is_empty() => return Ok(text),
            Ok(_) => last_error = "the side-task model replied with nothing".to_string(),
            Err(error) => last_error = error,
        }
    }
    if let Some((model, client)) = fallback {
        request.model = model.to_string();
        request.max_tokens = budget.min(max_tokens_for_model(model));
        return send(&request, client);
    }
    Err(last_error)
}

/// A side question (`/btw`, `/recap`) about `session`, answered by the
/// auxiliary model without tools. `None` when no auxiliary model is set or
/// it fails, so the caller asks the main model instead.
pub(crate) fn auxiliary_side_answer(
    session: &runtime::Session,
    system_prompt: &[String],
    prompt: &str,
) -> Option<String> {
    runtime::read_user_setting("auxiliaryModel")?;
    let mut messages = convert_messages(&session.messages);
    let question = InputContentBlock::Text {
        text: prompt.to_string(),
    };
    match messages.last_mut() {
        Some(last) if last.role == "user" => last.content.push(question),
        _ => messages.push(InputMessage {
            role: "user".to_string(),
            content: vec![question],
        }),
    }
    let request = MessageRequest {
        model: String::new(),
        max_tokens: 8_192,
        messages,
        system: (!system_prompt.is_empty()).then(|| system_prompt.join("\n\n")),
        stream: false,
        ..Default::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    side_task_text(&runtime, request, None)
        .ok()
        .filter(|text| !text.is_empty())
}

/// The launcher's short tool list for local models (`CLAW_LOCAL_CORE_TOOLS`),
/// used when a session that started on a hosted model (with every tool)
/// falls back to a local one: a local model reads all ~60 tool descriptions
/// about five times slower. `None` for hosted models or without the list.
pub(crate) fn local_core_tools(
    model: &str,
    registry: &GlobalToolRegistry,
) -> Option<AllowedToolSet> {
    if !model.starts_with("local/") {
        return None;
    }
    let list = env::var("CLAW_LOCAL_CORE_TOOLS").ok()?;
    let names = list
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    registry.normalize_allowed_tools(&names).ok().flatten()
}

/// Context windows up to this size get the specialised tools deferred: on
/// a 32k local window the full descriptions of every tool took ~7k tokens of
/// each request, leaving so little room that every file read forced a
/// compaction and the model read the file again.
pub(crate) const DEFER_TOOLS_WINDOW: u32 = 65_536;

/// Tools always sent with their full description; the rest of the enabled
/// tools are listed by name in `ToolSearch` until it loads them.
pub(crate) const ALWAYS_LOADED_TOOLS: &[&str] = &[
    "bash",
    "bash_output",
    "kill_shell",
    "read_file",
    "write_file",
    "edit_file",
    "glob_search",
    "grep_search",
    "todo_write",
    "ask_user_question",
    "skill",
    "agent",
    "web_search",
    "web_fetch",
    "tool_search",
    // Seeing and acting on the web and the desktop: a model that saw these
    // only by name told the user it had no way to fetch images.
    "browser",
    "download",
    "social_media",
    "x11",
    "vision_analyze",
    "monitor",
    "code_search",
    "notebook_edit",
];

/// Tools never sent to a model (they exist for claw's own tests).
pub(crate) const NEVER_SENT_TOOLS: &[&str] = &["TestingPermission"];

/// Models that refused an image in this process (the catalog did not say,
/// or was wrong); later requests send them images as text.
pub(crate) static NO_IMAGE_MODELS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Whether requests to `model` carry images: not when the catalog lists it
/// as text only, or it refused one before. A screenshot sent to Nemotron 3
/// Ultra (text only) got "404 No endpoints found that support image input",
/// and the turn stopped there.
pub(crate) fn sends_images(model: &str) -> bool {
    if NO_IMAGE_MODELS
        .lock()
        .is_ok_and(|models| models.contains(model))
    {
        return false;
    }
    api::hosted_accepts_images(model) != Some(false)
}

/// Reply budgets lowered to what the account can pay for (OpenRouter's 402
/// "can only afford N"), by model, for the rest of the process.
pub(crate) static AFFORDABLE_REPLY_BUDGETS: Mutex<std::collections::BTreeMap<String, u32>> =
    Mutex::new(std::collections::BTreeMap::new());

/// The `max_tokens` a request to `model` asks for: the model's budget, or
/// less when the account could not pay for that much.
pub(crate) fn reply_budget(model: &str) -> u32 {
    let budget = max_tokens_for_model(model);
    AFFORDABLE_REPLY_BUDGETS
        .lock()
        .ok()
        .and_then(|budgets| budgets.get(model).copied())
        .map_or(budget, |affordable| budget.min(affordable))
}

/// A local server's thinking controls: a thinking budget (half the reply
/// budget, `CLAW_THINKING_BUDGET` to change), and thinking off for a request
/// that follows a reply cut off mid-thought. Thinking off sets both template
/// switches: Qwen4's template raises "Conflicting thinking settings" when
/// `enable_thinking` is false but the server's default `reasoning_effort`
/// (llama-gpu sets "high") is not "off"; templates without the key ignore it.
pub(crate) fn local_thinking_extra_body(
    model: &str,
    follows_thinking_cut_off: bool,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    let mut extra_body = std::collections::BTreeMap::new();
    if !model.starts_with("local/") {
        return extra_body;
    }
    if follows_thinking_cut_off {
        extra_body.insert(
            "chat_template_kwargs".to_string(),
            serde_json::json!({ "enable_thinking": false, "reasoning_effort": "off" }),
        );
        return extra_body;
    }
    let reply = i64::from(reply_budget(model));
    let budget = env::var("CLAW_THINKING_BUDGET")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(reply / 2);
    if budget >= 0 {
        // Leave at least 1k tokens of the reply for the answer itself.
        let budget = budget.min((reply - 1_024).max(0));
        extra_body.insert(
            "thinking_budget_tokens".to_string(),
            serde_json::json!(budget),
        );
    }
    extra_body
}

/// Deferred tools `ToolSearch` has loaded in this process (canonical names).
pub(crate) static LOADED_TOOLS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Whether the specialised tools go by name only (in `ToolSearch`) for
/// every model, as Claude Code does, unless `CLAW_DEFER_TOOLS=0`. Hosted
/// models used to get all 87 in full (~15k tokens a request): Nemotron
/// picked from them poorly and told the user it had no tool for the web.
pub(crate) fn defers_tools(_model: &str) -> bool {
    env::var("CLAW_DEFER_TOOLS").map_or(true, |value| {
        !matches!(value.trim(), "0" | "false" | "off" | "no")
    })
}

/// The tool definitions a request to `model` carries: the allowed tools
/// (the launcher's short list for a local fallback model), without the
/// test-only ones, deferred into `ToolSearch` unless that is turned off.
/// Shared by the request and `/context`, so the report matches what is sent.
pub(crate) fn sent_tool_definitions(
    registry: &GlobalToolRegistry,
    model: &str,
    allowed_tools: Option<&AllowedToolSet>,
) -> Vec<ToolDefinition> {
    let local = local_core_tools(model, registry);
    let definitions = filter_tool_specs(registry, local.as_ref().or(allowed_tools))
        .into_iter()
        .filter(|tool| !NEVER_SENT_TOOLS.contains(&tool.name.as_str()))
        .collect();
    if defers_tools(model) {
        defer_tool_definitions(definitions)
    } else {
        definitions
    }
}

/// For a small window: the always-loaded and already loaded tools in full,
/// plus `ToolSearch` naming the others. Unchanged when nothing is deferred.
pub(crate) fn defer_tool_definitions(definitions: Vec<ToolDefinition>) -> Vec<ToolDefinition> {
    let loaded = LOADED_TOOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let (mut sent, deferred): (Vec<_>, Vec<_>) = definitions.into_iter().partition(|tool| {
        let name = canonical_allowed_tool_name(&tool.name);
        ALWAYS_LOADED_TOOLS.contains(&name.as_str()) || loaded.contains(&name)
    });
    if deferred.is_empty() {
        return sent;
    }
    let listed = deferred
        .iter()
        .map(|tool| {
            let summary = tool
                .description
                .as_deref()
                .unwrap_or("")
                .split(['.', ':', '('])
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .take(70)
                .collect::<String>();
            format!("- {}: {summary}", tool.name)
        })
        .collect::<Vec<_>>()
        .join("\n");
    sent.retain(|tool| tool.name != "ToolSearch");
    sent.push(ToolDefinition {
        name: "ToolSearch".to_string(),
        description: Some(format!(
            "Load more tools. These are available but not yet loaded:\n{listed}\n\
             Call ToolSearch with query \"select:<name>[,<name>]\" (or keywords) to load \
             them; their full description comes back and they can be called from then on."
        )),
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "max_results": { "type": "integer", "minimum": 1 }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    });
    sent
}

/// How long the main session stays on its fallback model before trying the
/// configured one again.
pub(crate) const FALLBACK_COOLDOWN: Duration = Duration::from_secs(10 * 60);

/// The main session's switch to a fallback model: from which model, to which,
/// until when, and the client for it. Global so it outlives the runtime,
/// which is rebuilt for every turn and model change.
pub(crate) struct FallbackSwitch {
    pub(crate) primary: String,
    pub(crate) fallback: String,
    pub(crate) until: Instant,
    pub(crate) client: ApiProviderClient,
}

pub(crate) static FALLBACK: Mutex<Option<FallbackSwitch>> = Mutex::new(None);

pub(crate) fn format_user_visible_api_error(session_id: &str, error: &api::ApiError) -> String {
    if error.is_context_window_failure() {
        format_context_window_blocked_error(session_id, error)
    } else if error.is_generic_fatal_wrapper() {
        let mut qualifiers = vec![format!("session {session_id}")];
        if let Some(request_id) = error.request_id() {
            qualifiers.push(format!("trace {request_id}"));
        }
        format!(
            "{} ({}): {}",
            error.safe_failure_class(),
            qualifiers.join(", "),
            error
        )
    } else {
        error.to_string()
    }
}

pub(crate) fn format_context_window_blocked_error(
    session_id: &str,
    error: &api::ApiError,
) -> String {
    let mut lines = vec![
        "Context window blocked".to_string(),
        "  Failure class    context_window_blocked".to_string(),
        format!("  Session          {session_id}"),
    ];

    if let Some(request_id) = error.request_id() {
        lines.push(format!("  Trace            {request_id}"));
    }

    match error {
        api::ApiError::ContextWindowExceeded {
            model,
            estimated_input_tokens,
            requested_output_tokens,
            estimated_total_tokens,
            context_window_tokens,
        } => {
            lines.push(format!("  Model            {model}"));
            lines.push(format!(
                "  Input estimate   ~{estimated_input_tokens} tokens (heuristic)"
            ));
            lines.push(format!(
                "  Requested output {requested_output_tokens} tokens"
            ));
            lines.push(format!(
                "  Total estimate   ~{estimated_total_tokens} tokens (heuristic)"
            ));
            lines.push(format!("  Context window   {context_window_tokens} tokens"));
        }
        api::ApiError::Api { message, body, .. } => {
            let detail = message.as_deref().unwrap_or(body).trim();
            if !detail.is_empty() {
                lines.push(format!(
                    "  Detail           {}",
                    truncate_for_summary(detail, 120)
                ));
            }
        }
        api::ApiError::RetriesExhausted { last_error, .. } => {
            let detail = match last_error.as_ref() {
                api::ApiError::Api { message, body, .. } => message.as_deref().unwrap_or(body),
                other => return format_context_window_blocked_error(session_id, other),
            }
            .trim();
            if !detail.is_empty() {
                lines.push(format!(
                    "  Detail           {}",
                    truncate_for_summary(detail, 120)
                ));
            }
        }
        _ => {}
    }

    lines.push(String::new());
    lines.push("Recovery".to_string());
    lines.push("  Compact          /compact".to_string());
    lines.push(format!(
        "  Resume compact   claw --resume {session_id} /compact"
    ));
    lines.push("  Fresh session    /clear --confirm".to_string());
    lines.push(
        "  Reduce scope     remove large pasted context/files or ask for a smaller slice"
            .to_string(),
    );
    lines.push("  Retry            rerun after compacting or reducing the request".to_string());

    lines.join("\n")
}

/// Extract the server-reported context window size from an error message.
/// Returns `None` if no window size can be parsed.  The server must
/// mention something like "context size (81920 tokens)" or "available
/// context size (81920 tokens)" — the number inside parens after the
/// parenthesised phrase is taken as the window.
///
/// Known formats:
///   - "exceeds the available context size (81920 tokens)"
///   - "context size (128000 tokens)"
///   - "maximum context length is 200000 tokens"
pub(crate) fn extract_context_window_tokens_from_error(error_str: &str) -> Option<u32> {
    // Pattern: "(NNNNNN tokens)" appearing after context-size markers
    for line in error_str.lines() {
        let lowered = line.to_ascii_lowercase();
        let marker = ["context size", "context length", "context window"]
            .iter()
            .filter_map(|marker| lowered.find(marker))
            .min();
        if let Some(marker) = marker {
            // Try parenthesised form: (81920 tokens). Only after the marker:
            // llama.cpp puts the request's size first, "request (40010
            // tokens) exceeds the available context size (16384 tokens)".
            if let Some(start) = lowered[marker..].find('(').map(|i| marker + i) {
                if let Some(end) = lowered[start..].find(')').map(|i| start + i) {
                    if start < end {
                        let inner = &line[start + 1..end];
                        let digits: String =
                            inner.chars().take_while(|c| c.is_ascii_digit()).collect();
                        if let Ok(n) = digits.parse::<u32>() {
                            if n > 1000 {
                                return Some(n);
                            }
                        }
                    }
                }
            }
            // Try "maximum context length is NNNNNN tokens"
            if let Some(pos) = lowered[marker..].find("is ").map(|i| marker + i) {
                let rest = &line[pos + 3..];
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<u32>() {
                    if n > 1000 {
                        return Some(n);
                    }
                }
            }
            // Try "configured limit of NNNNNN tokens"
            if let Some(pos) = lowered[marker..].find("of ").map(|i| marker + i) {
                let rest = &line[pos + 3..];
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<u32>() {
                    if n > 1000 {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

/// The fallback models for `model`: `providerFallbacks.fallbacks` in
/// settings, aliases resolved, without `model` itself.
pub(crate) fn fallback_models_for(model: &str) -> Vec<String> {
    let Some(config) = env::current_dir()
        .ok()
        .and_then(|cwd| ConfigLoader::default_for(&cwd).load().ok())
    else {
        return Vec::new();
    };
    config
        .provider_fallbacks()
        .fallbacks()
        .iter()
        .map(|fallback| resolve_model_alias_with_config(fallback))
        .filter(|fallback| fallback != model)
        .collect()
}

/// The model that answers for `configured` right now: its fallback while a
/// switch is active, else itself. Tool results are sized for this one: a
/// 1M-token model's 100k-character reads overflow its 32k local fallback.
pub(crate) fn answering_model(configured: Option<&str>) -> Option<String> {
    let configured = configured?;
    let state = FALLBACK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Some(
        state
            .as_ref()
            .filter(|switch| switch.primary == configured && Instant::now() < switch.until)
            .map_or_else(|| configured.to_string(), |switch| switch.fallback.clone()),
    )
}

/// The fallback in use for `primary`, if its cooldown is still running.
/// Once it ends, says so and returns `None` so the configured model is
/// tried again.
pub(crate) fn active_fallback(
    primary: &str,
    announce: bool,
) -> Option<(String, ApiProviderClient)> {
    let mut state = FALLBACK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let switch = state.as_ref().filter(|switch| switch.primary == primary)?;
    if Instant::now() < switch.until {
        return Some((switch.fallback.clone(), switch.client.clone()));
    }
    if announce {
        eprintln!("\x1b[2m  Trying {primary} again (the fallback cooldown ended).\x1b[0m");
    }
    *state = None;
    None
}

/// Switches the main session from `primary` to its first fallback model
/// that can be reached, starting its model server (llama-gpu for `local/`
/// models) when needed. `None` when no fallback is configured or none works.
pub(crate) fn switch_to_fallback(
    primary: &str,
    reason: &str,
    skip: &[String],
    announce: bool,
) -> Option<(String, ApiProviderClient)> {
    for fallback in fallback_models_for(primary)
        .into_iter()
        .filter(|fallback| !skip.contains(fallback))
    {
        runtime::model_server::ensure_for_model(&fallback);
        let Ok(client) = ApiProviderClient::from_model_with_anthropic_auth(&fallback, None) else {
            continue;
        };
        if announce {
            let reason: String = reason
                .lines()
                .next()
                .unwrap_or(reason)
                .chars()
                .take(160)
                .collect();
            eprintln!(
                "\x1b[33m  {primary} failed ({reason}); using {fallback} for the next {} minutes.\x1b[0m",
                FALLBACK_COOLDOWN.as_secs() / 60
            );
        }
        *FALLBACK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(FallbackSwitch {
            primary: primary.to_string(),
            fallback: fallback.clone(),
            until: Instant::now() + FALLBACK_COOLDOWN,
            client: client.clone(),
        });
        return Some((fallback, client));
    }
    None
}

/// Failures another model can get past: rate limits, no credit, server
/// errors, timeouts and stalls, dropped connections. Not a stop by the
/// user, and not a full context window (compaction handles that).
pub(crate) fn is_fallback_worthy(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    if error.contains(INTERRUPTED_BY_USER)
        || lower.contains("context_window")
        || lower.contains("context window")
        || lower.contains("context size")
        || lower.contains("exceed_context_size")
    {
        return false;
    }
    [
        "returned 429",
        "rate limit",
        "rate-limit",
        "ratelimit",
        "returned 402",
        "payment required",
        "more credits",
        "returned 500",
        "returned 502",
        "returned 503",
        "returned 504",
        "returned 529",
        "overloaded",
        "timed out",
        "timeout",
        "stall",
        "retries exhausted",
        "retry_exhausted",
        "error sending request",
        "connection",
        "no content",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

pub(crate) fn resolve_cli_auth_source() -> Result<AuthSource, Box<dyn std::error::Error>> {
    Ok(resolve_cli_auth_source_for_cwd()?)
}

#[allow(clippy::result_large_err)]
pub(crate) fn resolve_cli_auth_source_for_cwd() -> Result<AuthSource, api::ApiError> {
    resolve_startup_auth_source(|| Ok(None))
}

/// The model's context window in tokens: for a `local/` model, what the
/// server reports at `/props` (llama.cpp's `-c`), else `CLAW_CONTEXT_WINDOW`;
/// otherwise the model's known limit, else what its hosted provider's
/// `/models` list says (e.g. OpenRouter's `context_length`).
pub(crate) fn known_context_window(model: &str) -> Option<u32> {
    if model.starts_with("local/") {
        api::local_context_window(model)
    } else {
        api::model_token_limit(model)
            .map(|limit| limit.context_window_tokens)
            .or_else(|| api::hosted_context_window(model))
    }
}

pub(crate) fn final_assistant_text(summary: &runtime::TurnSummary) -> String {
    summary
        .assistant_messages
        .last()
        .map(|message| {
            message
                .blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

pub(crate) fn collect_tool_uses(summary: &runtime::TurnSummary) -> Vec<serde_json::Value> {
    summary
        .assistant_messages
        .iter()
        .flat_map(|message| message.blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, name, input } => Some(json!({
                "id": id,
                "name": name,
                "input": input,
            })),
            _ => None,
        })
        .collect()
}

pub(crate) fn collect_tool_results(summary: &runtime::TurnSummary) -> Vec<serde_json::Value> {
    summary
        .tool_results
        .iter()
        .flat_map(|message| message.blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                tool_name,
                output,
                is_error,
            } => Some(json!({
                "tool_use_id": tool_use_id,
                "tool_name": tool_name,
                "output": output,
                "is_error": is_error,
            })),
            _ => None,
        })
        .collect()
}

pub(crate) fn collect_prompt_cache_events(
    summary: &runtime::TurnSummary,
) -> Vec<serde_json::Value> {
    summary
        .prompt_cache_events
        .iter()
        .map(|event| {
            json!({
                "unexpected": event.unexpected,
                "reason": event.reason,
                "previous_cache_read_input_tokens": event.previous_cache_read_input_tokens,
                "current_cache_read_input_tokens": event.current_cache_read_input_tokens,
                "token_drop": event.token_drop,
            })
        })
        .collect()
}

/// Slash commands that are registered in the spec list but not yet implemented
/// in this build. Used to filter both REPL completions and help output so the
/// discovery surface only shows commands that actually work (ROADMAP #39).
pub(crate) const STUB_COMMANDS: &[&str] = &[];
