//! `OpenAI`'s Responses API, spoken by translation: a chat-completions
//! request body becomes a Responses one, and the reply (streamed or not)
//! becomes chat completions again, so `openai_compat` reads both.
//!
//! Used for the `OpenCode` models the catalog lists with it. `OpenCode`
//! translates chat completions for most of them itself, but not well enough
//! for all: `SubQ` Savant refuses the tool results it passes on.

use serde_json::{json, Map, Value};

/// Where a chat message carries the reasoning items to send along.
pub(crate) const REASONING_ITEMS: &str = "responses_reasoning";
const SIGNATURE_PREFIX: &str = "responses:";

/// A reply's reasoning items as a thinking block's signature: the model has
/// to get them back as they were, or it plans anew after every tool call.
pub(crate) fn signature(model: &str, items: &[Value]) -> Option<String> {
    (!items.is_empty()).then(|| {
        let kept = json!({"model": bare(model), "items": items});
        format!("{SIGNATURE_PREFIX}{kept}")
    })
}

/// Whether a thinking block's signature holds reasoning items of the
/// Responses API rather than Anthropic's signature.
#[must_use]
pub fn is_signature(signature: &str) -> bool {
    signature.starts_with(SIGNATURE_PREFIX)
}

/// The reasoning items in `signature`, when `model` wrote them: no other can
/// read them.
pub(crate) fn signed_items(signature: &str, model: &str) -> Vec<Value> {
    let kept = signature
        .strip_prefix(SIGNATURE_PREFIX)
        .and_then(|kept| serde_json::from_str::<Value>(kept).ok())
        .filter(|kept| kept["model"] == bare(model));
    match kept {
        Some(mut kept) => match kept["items"].take() {
            Value::Array(items) => items,
            _ => Vec::new(),
        },
        None => Vec::new(),
    }
}

/// The model's name without its provider.
fn bare(model: &str) -> &str {
    model.split_once('/').map_or(model, |(_, id)| id)
}

/// A reasoning item as it is sent back; `None` when the server kept the
/// reasoning to itself, so there is nothing to send.
fn replayable(item: &Value) -> Option<Value> {
    let has_content = item["encrypted_content"].is_string()
        || item["content"]
            .as_array()
            .is_some_and(|parts| !parts.is_empty());
    has_content.then(|| {
        let mut item = item.clone();
        if let Some(fields) = item.as_object_mut() {
            fields.remove("status");
            fields
                .entry("summary")
                .or_insert_with(|| Value::Array(Vec::new()));
        }
        item
    })
}

pub(crate) fn endpoint(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let base = base.strip_suffix("/chat/completions").unwrap_or(base);
    format!("{base}/responses")
}

/// The Responses request for a chat-completions `body`.
pub(crate) fn request(body: Value) -> Value {
    let Value::Object(chat) = body else {
        return body;
    };
    let mut out = Map::new();
    // Nothing is kept on the server: every request carries the conversation.
    out.insert("store".to_string(), json!(false));
    out.insert(
        "include".to_string(),
        json!(["reasoning.encrypted_content"]),
    );
    for (key, value) in chat {
        match key.as_str() {
            "messages" => {
                let messages = value.as_array().map(Vec::as_slice).unwrap_or_default();
                let input = messages.iter().flat_map(input_items).collect();
                out.insert("input".to_string(), Value::Array(input));
            }
            "max_tokens" | "max_completion_tokens" => {
                out.insert("max_output_tokens".to_string(), value);
            }
            "reasoning_effort" => {
                out.insert(
                    "reasoning".to_string(),
                    json!({"effort": value, "summary": "auto"}),
                );
            }
            "tools" => {
                let tools = value.as_array().map(Vec::as_slice).unwrap_or_default();
                let tools = tools
                    .iter()
                    .map(|tool| {
                        let mut flat = tool["function"].clone();
                        flat["type"] = json!("function");
                        // The default would make every optional argument required.
                        flat["strict"] = json!(false);
                        flat
                    })
                    .collect();
                out.insert("tools".to_string(), Value::Array(tools));
            }
            "tool_choice" => {
                let choice = match value.pointer("/function/name") {
                    Some(name) => json!({"type": "function", "name": name}),
                    None => value,
                };
                out.insert(key, choice);
            }
            // Chat-completions settings this API does not have.
            "stop" | "stream_options" | "frequency_penalty" | "presence_penalty" | "thinking" => {}
            _ => {
                out.insert(key, value);
            }
        }
    }
    Value::Object(out)
}

/// The input items for one chat message.
fn input_items(message: &Value) -> Vec<Value> {
    let role = message["role"].as_str().unwrap_or("user");
    if role == "tool" {
        return vec![json!({
            "type": "function_call_output",
            "call_id": message["tool_call_id"],
            "output": message["content"],
        })];
    }
    let mut items = message[REASONING_ITEMS]
        .as_array()
        .cloned()
        .unwrap_or_default();
    match &message["content"] {
        Value::String(text) if !text.is_empty() => {
            items.push(json!({"role": role, "content": text}));
        }
        Value::Array(parts) => {
            let parts = parts
                .iter()
                .map(|part| match part.pointer("/image_url/url") {
                    Some(url) => json!({"type": "input_image", "image_url": url}),
                    None => json!({"type": "input_text", "text": part["text"]}),
                })
                .collect::<Vec<_>>();
            items.push(json!({"role": role, "content": parts}));
        }
        _ => {}
    }
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        items.push(json!({
            "type": "function_call",
            "call_id": call["id"],
            "name": call["function"]["name"],
            "arguments": call["function"]["arguments"],
        }));
    }
    items
}

/// The chat completion for a whole `response`, or `{"error": …}`.
pub(crate) fn completion(response: &Value) -> Value {
    if let Some(error) = failure(response) {
        return error;
    }
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut calls = Vec::new();
    let mut items = Vec::new();
    for item in response["output"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("message") => text.push_str(&joined(&item["content"])),
            Some("reasoning") => {
                reasoning.push_str(&reasoning_text(item));
                items.extend(replayable(item));
            }
            Some("function_call") => calls.push(json!({
                "id": item["call_id"],
                "function": {"name": item["name"], "arguments": item["arguments"]},
            })),
            _ => {}
        }
    }
    json!({
        "id": response["id"],
        "model": response["model"],
        "choices": [{
            "finish_reason": finish_reason(response, !calls.is_empty()),
            "message": {
                "role": "assistant",
                "content": text,
                "reasoning_content": reasoning,
                "tool_calls": calls,
                REASONING_ITEMS: items,
            },
        }],
        "usage": usage(response),
    })
}

/// Turns the frames of a Responses stream into chat-completions frames.
#[derive(Debug, Default)]
pub(crate) struct Reader {
    /// The calls so far, in order: the item's id, and whether any of its
    /// arguments have been passed on.
    calls: Vec<(String, bool)>,
    /// The reasoning item last heard from, to pass on what was not streamed.
    reasoned: Option<String>,
}

impl Reader {
    /// The chat-completions frame for `frame`; empty when it has nothing to
    /// say. Frames that are no Responses event (an error page) stay as is.
    pub(crate) fn frame(&mut self, frame: String) -> String {
        let data = frame
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim_start)
            .collect::<Vec<_>>()
            .join("\n");
        let Ok(event) = serde_json::from_str::<Value>(&data) else {
            return frame;
        };
        let Some(kind) = event["type"].as_str() else {
            return frame;
        };
        self.chunk(kind, &event)
            .map(|chunk| format!("data: {chunk}"))
            .unwrap_or_default()
    }

    fn chunk(&mut self, kind: &str, event: &Value) -> Option<Value> {
        let delta = |delta: Value| Some(json!({"choices": [{"delta": delta}]}));
        match kind {
            "response.created" => Some(json!({
                "id": event["response"]["id"],
                "model": event["response"]["model"],
            })),
            "response.output_text.delta" | "response.refusal.delta" => {
                delta(json!({"content": event["delta"]}))
            }
            "response.reasoning_text.delta" | "response.reasoning_summary_text.delta" => {
                self.reasoned = event["item_id"].as_str().map(str::to_string);
                delta(json!({"reasoning_content": event["delta"]}))
            }
            "response.reasoning_summary_part.added"
                if event["summary_index"].as_u64().unwrap_or(0) > 0 =>
            {
                delta(json!({"reasoning_content": "\n\n"}))
            }
            "response.output_item.added" if event["item"]["type"] == "function_call" => {
                let item = &event["item"];
                let index = self.calls.len();
                let id = item["id"].as_str().unwrap_or_default().to_string();
                self.calls.push((id, false));
                delta(json!({"tool_calls": [{
                    "index": index,
                    "id": item["call_id"],
                    "function": {"name": item["name"]},
                }]}))
            }
            "response.function_call_arguments.delta" => {
                let index = self.call(&event["item_id"])?;
                self.calls[index].1 = true;
                delta(json!({"tool_calls": [{
                    "index": index,
                    "function": {"arguments": event["delta"]},
                }]}))
            }
            "response.output_item.done" => {
                let item = &event["item"];
                match item["type"].as_str()? {
                    // Arguments that only come whole.
                    "function_call" => {
                        let index = self.call(&item["id"])?;
                        if std::mem::replace(&mut self.calls[index].1, true) {
                            return None;
                        }
                        delta(json!({"tool_calls": [{
                            "index": index,
                            "function": {"arguments": item["arguments"]},
                        }]}))
                    }
                    "reasoning" => {
                        let streamed = self.reasoned.as_deref() == item["id"].as_str();
                        let text = if streamed {
                            String::new()
                        } else {
                            reasoning_text(item)
                        };
                        let item = replayable(item);
                        if text.is_empty() && item.is_none() {
                            return None;
                        }
                        delta(json!({"reasoning_content": text, REASONING_ITEMS: item}))
                    }
                    _ => None,
                }
            }
            "response.completed" | "response.incomplete" => {
                let response = &event["response"];
                Some(json!({
                    "choices": [{
                        "delta": {},
                        "finish_reason": finish_reason(response, !self.calls.is_empty()),
                    }],
                    "usage": usage(response),
                }))
            }
            "response.failed" => Some(
                failure(&event["response"])
                    .unwrap_or_else(|| json!({"error": {"message": "the response failed"}})),
            ),
            "error" => Some(failure(event).unwrap_or_else(
                || json!({"error": {"type": event["code"], "message": event["message"]}}),
            )),
            _ => None,
        }
    }

    fn call(&self, item_id: &Value) -> Option<usize> {
        let id = item_id.as_str()?;
        self.calls.iter().rposition(|(call, _)| call == id)
    }
}

fn failure(response: &Value) -> Option<Value> {
    let error = response.get("error").filter(|error| !error.is_null())?;
    let kind = error.get("type").or_else(|| error.get("code"));
    Some(json!({"error": {"type": kind, "message": error["message"]}}))
}

fn finish_reason(response: &Value, called: bool) -> &str {
    if response["status"] == "incomplete" {
        return match response["incomplete_details"]["reason"].as_str() {
            Some("max_output_tokens") | None => "length",
            Some(reason) => reason,
        };
    }
    if called {
        "tool_calls"
    } else {
        "stop"
    }
}

fn usage(response: &Value) -> Value {
    let usage = &response["usage"];
    let count = |path: &str| usage.pointer(path).and_then(Value::as_u64).unwrap_or(0);
    json!({
        "prompt_tokens": count("/input_tokens"),
        "completion_tokens": count("/output_tokens"),
        "prompt_tokens_details": {
            "cached_tokens": count("/input_tokens_details/cached_tokens"),
        },
    })
}

/// A reasoning item's text: its summary, else the reasoning itself.
fn reasoning_text(item: &Value) -> String {
    let summary = joined(&item["summary"]);
    if summary.is_empty() {
        joined(&item["content"])
    } else {
        summary
    }
}

fn joined(parts: &Value) -> String {
    let parts = parts.as_array().into_iter().flatten();
    parts
        .filter_map(|part| part["text"].as_str().or(part["refusal"].as_str()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_carry_tools_calls_and_results_in_responses_form() {
        let body = request(json!({
            "model": "subq-savant-1.4-free",
            "max_tokens": 100,
            "stream": true,
            "stream_options": {"include_usage": true},
            "reasoning_effort": "low",
            "tool_choice": {"type": "function", "function": {"name": "read"}},
            "tools": [{"type": "function", "function": {
                "name": "read", "description": "Read", "parameters": {"type": "object"}
            }}],
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "Look"},
                {"role": "assistant", "content": "", REASONING_ITEMS: [{"type": "reasoning"}],
                 "tool_calls": [
                    {"id": "c1", "type": "function",
                     "function": {"name": "read", "arguments": "{}"}}
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "marzipan", "is_error": false},
                {"role": "user", "content": [
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA"}}
                ]},
            ],
        }));
        assert_eq!(
            body,
            json!({
                "model": "subq-savant-1.4-free",
                "max_output_tokens": 100,
                "stream": true,
                "store": false,
                "include": ["reasoning.encrypted_content"],
                "reasoning": {"effort": "low", "summary": "auto"},
                "tool_choice": {"type": "function", "name": "read"},
                "tools": [{"type": "function", "name": "read", "description": "Read",
                    "parameters": {"type": "object"}, "strict": false}],
                "input": [
                    {"role": "system", "content": "Be brief."},
                    {"role": "user", "content": "Look"},
                    {"type": "reasoning"},
                    {"type": "function_call", "call_id": "c1", "name": "read", "arguments": "{}"},
                    {"type": "function_call_output", "call_id": "c1", "output": "marzipan"},
                    {"role": "user", "content": [
                        {"type": "input_image", "image_url": "data:image/png;base64,AA"}
                    ]},
                ],
            })
        );
    }

    fn read(events: &[Value]) -> Vec<Value> {
        let mut reader = Reader::default();
        events
            .iter()
            .map(|event| {
                let kind = event["type"].as_str().unwrap();
                reader.frame(format!("event: {kind}\ndata: {event}"))
            })
            .filter(|frame| !frame.is_empty())
            .map(|frame| serde_json::from_str(frame.strip_prefix("data: ").unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn streams_become_chat_chunks() {
        let call = |id: &str, arguments: &str| {
            json!({"id": id, "type": "function_call", "call_id": format!("call_{id}"),
                "name": "read", "arguments": arguments})
        };
        let chunks = read(&[
            json!({"type": "response.created", "response": {"id": "r", "model": "m", "error": null}}),
            json!({"type": "response.in_progress", "response": {"id": "r"}}),
            json!({"type": "response.output_item.done", "item":
                {"id": "rs", "type": "reasoning", "summary": [],
                 "content": [{"type": "reasoning_text", "text": "Hm."}]}}),
            json!({"type": "response.output_text.delta", "delta": "Reading."}),
            json!({"type": "response.output_item.added", "output_index": 2, "item": call("a", "")}),
            json!({"type": "response.function_call_arguments.delta", "item_id": "a", "delta": "{}"}),
            json!({"type": "response.output_item.done", "item": call("a", "{}")}),
            json!({"type": "response.output_item.added", "output_index": 3, "item": call("b", "")}),
            json!({"type": "response.output_item.done", "item": call("b", "{\"x\":1}")}),
            json!({"type": "response.completed", "response": {"status": "completed", "usage":
                {"input_tokens": 9, "output_tokens": 4,
                 "input_tokens_details": {"cached_tokens": 5}}}}),
        ]);
        let deltas = chunks
            .iter()
            .filter_map(|chunk| chunk.pointer("/choices/0/delta").cloned())
            .collect::<Vec<_>>();
        assert_eq!(chunks[0], json!({"id": "r", "model": "m"}));
        assert_eq!(
            deltas,
            [
                json!({"reasoning_content": "Hm.", REASONING_ITEMS: {"id": "rs", "type": "reasoning",
                    "summary": [], "content": [{"type": "reasoning_text", "text": "Hm."}]}}),
                json!({"content": "Reading."}),
                json!({"tool_calls": [{"index": 0, "id": "call_a", "function": {"name": "read"}}]}),
                json!({"tool_calls": [{"index": 0, "function": {"arguments": "{}"}}]}),
                json!({"tool_calls": [{"index": 1, "id": "call_b", "function": {"name": "read"}}]}),
                json!({"tool_calls": [{"index": 1, "function": {"arguments": "{\"x\":1}"}}]}),
                json!({}),
            ]
        );
        let last = chunks.last().unwrap();
        assert_eq!(last["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(last["usage"]["prompt_tokens"], 9);
        assert_eq!(last["usage"]["prompt_tokens_details"]["cached_tokens"], 5);
    }

    #[test]
    fn cut_off_and_failed_streams_say_so() {
        let chunks = read(&[
            json!({"type": "response.incomplete", "response": {"status": "incomplete",
                "incomplete_details": {"reason": "max_output_tokens"}}}),
            json!({"type": "response.failed", "response":
                {"error": {"code": "server_error", "message": "Overloaded"}}}),
            json!({"type": "error", "code": "bad", "message": "Broken"}),
        ]);
        assert_eq!(chunks[0]["choices"][0]["finish_reason"], "length");
        assert_eq!(
            chunks[1]["error"],
            json!({"type": "server_error", "message": "Overloaded"})
        );
        assert_eq!(
            chunks[2]["error"],
            json!({"type": "bad", "message": "Broken"})
        );
        // Not an event: left for the caller to report.
        let page = "<html>Bad gateway</html>".to_string();
        assert_eq!(Reader::default().frame(page.clone()), page);
    }

    #[test]
    fn whole_responses_become_completions() {
        let completion = completion(&json!({
            "id": "r", "model": "m", "status": "completed", "error": null,
            "output": [
                {"type": "reasoning", "summary": [{"type": "summary_text", "text": "Plan"}]},
                {"type": "message", "content": [{"type": "output_text", "text": "pong"}]},
            ],
            "usage": {"input_tokens": 3, "output_tokens": 1},
        }));
        let choice = &completion["choices"][0];
        assert_eq!(choice["message"]["content"], "pong");
        assert_eq!(choice["message"]["reasoning_content"], "Plan");
        assert_eq!(choice["finish_reason"], "stop");
        assert_eq!(completion["usage"]["completion_tokens"], 1);
    }

    #[test]
    fn reasoning_goes_back_only_to_the_model_that_wrote_it() {
        let items = [json!({"id": "rs", "type": "reasoning", "encrypted_content": "x"})];
        let signed = signature("opencode/gpt-6-luna", &items).unwrap();
        assert!(is_signature(&signed));
        assert_eq!(signed_items(&signed, "opencode-go/gpt-6-luna"), items);
        assert!(signed_items(&signed, "opencode/grok-4.7").is_empty());
        assert!(signed_items("an Anthropic signature", "opencode/gpt-6-luna").is_empty());
        assert_eq!(signature("m", &[]), None);
        // Reasoning the server did not hand out cannot be sent back.
        assert_eq!(
            replayable(&json!({"id": "rs", "type": "reasoning", "summary": []})),
            None
        );
    }

    #[test]
    fn endpoint_sits_next_to_chat_completions() {
        for base in [
            "https://x/v1",
            "https://x/v1/",
            "https://x/v1/chat/completions",
        ] {
            assert_eq!(endpoint(base), "https://x/v1/responses");
        }
    }
}
