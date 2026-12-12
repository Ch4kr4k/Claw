//! [`ClawModelProvider`]: claw's provider clients (`api::ProviderClient`:
//! Anthropic and every OpenAI-compatible backend) behind Infinity's
//! [`ModelProvider`] trait.
//!
//! Requests are translated from Infinity's [`CompletionRequest`] into claw's
//! [`MessageRequest`]; claw's streamed [`StreamEvent`]s are folded back into
//! Infinity [`StreamChunk`]s (text and reasoning as deltas, tool calls and
//! reasoning blocks whole once their content block stops).

use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::batch;

use api::{
    ApiError, ContentBlockDelta, ImageSource as ClawImageSource, InputContentBlock,
    InputMessage as ClawMessage, MessageRequest, MessageStream, OutputContentBlock, ProviderClient,
    StreamEvent, ToolChoice, ToolDefinition as ClawToolDefinition, ToolResultContentBlock,
    Usage as ClawUsage,
};
use async_trait::async_trait;
use futures_util::{stream, StreamExt};
use infinity_provider_protocol::{
    AssistantContent, CompletionError, CompletionRequest, ErrorClass, FinalResponse, Image,
    ImageSource, Message, ModelEntry, ModelProvider, ModelStream, Reasoning, ReasoningContent,
    StreamChunk, ToolCall, ToolCallDeltaContent, ToolDefinition, ToolResultContent, Usage,
    UserContent,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Context window assumed for models claw has no limit for.
const DEFAULT_CONTEXT_WINDOW: usize = 200_000;

/// One claw model, served through its provider client.
pub struct ClawModelProvider {
    client: ProviderClient,
    entry: ModelEntry,
    /// `/effort`: sent as `reasoning_effort` (each backend maps it).
    reasoning_effort: Option<String>,
    extra_body: Option<ExtraBody>,
    fallbacks: Option<Fallbacks>,
    observer: Option<RequestObserver>,
    error_text: Option<ErrorText>,
    affordable: Option<AffordableBudget>,
    image_text: Option<ImageText>,
}

/// The smaller reply budget to send a request to `model` again with after
/// `error` (a 402 naming what the account can afford); `None` for any
/// other error.
pub type AffordableBudget = std::sync::Arc<dyn Fn(&str, &str) -> Option<u32> + Send + Sync>;

/// How images reach a model that takes none (see
/// [`ClawModelProvider::with_image_text`]).
#[derive(Clone)]
pub struct ImageText {
    /// Whether `model` takes images (it may stop once it refused one).
    pub accepts: std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// Whether `error` is `model` refusing an image; notes it as text-only.
    pub refused: ImageRefused,
    /// Replaces the images in a request to `model` with text (a vision
    /// model's description, or a note). Blocking.
    pub convert: ImagesToText,
}

/// See [`ImageText::refused`].
pub type ImageRefused = std::sync::Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;
/// See [`ImageText::convert`].
pub type ImagesToText = std::sync::Arc<dyn Fn(&str, &mut [ClawMessage]) + Send + Sync>;

/// How a provider error reads to the user (recovery steps, request ids);
/// `ApiError`'s own text otherwise.
pub type ErrorText = std::sync::Arc<dyn Fn(&ApiError) -> String + Send + Sync>;

/// Sees each request as it is sent, with the client sending it (the CLI
/// keeps the last one to answer `/btw` side questions from).
pub type RequestObserver = std::sync::Arc<dyn Fn(&ProviderClient, &MessageRequest) + Send + Sync>;

/// Extra request fields for a model (a local server's thinking budget);
/// the flag says the request follows a reply cut off mid-thought, which is
/// best sent with thinking off.
pub type ExtraBody =
    std::sync::Arc<dyn Fn(&str, bool) -> BTreeMap<String, serde_json::Value> + Send + Sync>;

/// Another model, with its client.
pub type FallbackModel = (String, ProviderClient);
/// See [`Fallbacks::next`].
pub type NextFallback =
    std::sync::Arc<dyn Fn(&str, &[String]) -> Option<FallbackModel> + Send + Sync>;

/// Where requests go when the model fails (claw's `providerFallbacks`).
#[derive(Clone)]
pub struct Fallbacks {
    /// The fallback currently in use instead of the model, if any (a switch
    /// lasts a while, then the model is tried again).
    pub active: std::sync::Arc<dyn Fn() -> Option<FallbackModel> + Send + Sync>,
    /// The next fallback after `error`, skipping the models in `failed`.
    pub next: NextFallback,
    /// Whether an error is worth switching for (rate limits, outages).
    pub worthy: std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl ClawModelProvider {
    /// A provider for `model` (aliases such as `opus` are resolved), using
    /// the credentials claw would use for it.
    pub fn from_model(model: &str) -> Result<Self, ApiError> {
        let client = ProviderClient::from_model(model)?;
        Ok(Self::new(client, model))
    }

    /// A provider for `model` over an already configured `client`.
    #[must_use]
    pub fn new(client: ProviderClient, model: &str) -> Self {
        let model_id = api::resolve_model_alias(model);
        let limit = api::model_token_limit(&model_id);
        let entry = ModelEntry {
            display_name: model_id.clone(),
            context_window: limit.as_ref().map_or(DEFAULT_CONTEXT_WINDOW, |limit| {
                usize::try_from(limit.context_window_tokens).unwrap_or(DEFAULT_CONTEXT_WINDOW)
            }),
            max_output_tokens: Some(u64::from(api::max_tokens_for_model(&model_id))),
            // Image tool results are not wired through the engine yet (see
            // docs/infinity-engine.md); the runtime then sends placeholders.
            supports_image_input: false,
            model_id,
        };
        Self {
            client,
            entry,
            reasoning_effort: None,
            extra_body: None,
            fallbacks: None,
            observer: None,
            error_text: None,
            affordable: None,
            image_text: None,
        }
    }

    /// Sends a request again with a smaller reply budget when `affordable`
    /// names one for the error (instead of failing over to a fallback).
    #[must_use]
    pub fn with_affordable_budget(mut self, affordable: AffordableBudget) -> Self {
        self.affordable = Some(affordable);
        self
    }

    /// Hands every image to this provider, which turns them into text for
    /// a model that takes none (and for one that refuses an image), instead
    /// of Infinity's placeholder.
    #[must_use]
    pub fn with_image_text(mut self, image_text: ImageText) -> Self {
        self.entry.supports_image_input = true;
        self.image_text = Some(image_text);
        self
    }

    /// `request`'s images as text when its model takes none.
    async fn prepare_images(
        &self,
        request: &mut MessageRequest,
        force: bool,
    ) -> Result<(), ApiError> {
        let Some(image_text) = &self.image_text else {
            return Ok(());
        };
        if !has_images(request) || (!force && (image_text.accepts)(&request.model)) {
            return Ok(());
        }
        let convert = std::sync::Arc::clone(&image_text.convert);
        let model = request.model.clone();
        let mut messages = std::mem::take(&mut request.messages);
        request.messages = tokio::task::spawn_blocking(move || {
            convert(&model, &mut messages);
            messages
        })
        .await
        .map_err(|error| {
            ApiError::Io(std::io::Error::other(format!(
                "describing images failed: {error}"
            )))
        })?;
        Ok(())
    }

    /// `request` sent through `client`; once more after an error that a
    /// smaller reply budget or images as text get around.
    async fn send(
        &self,
        client: &ProviderClient,
        request: &mut MessageRequest,
    ) -> Result<MessageStream, ApiError> {
        self.prepare_images(request, false).await?;
        if let Some(observer) = &self.observer {
            observer(client, request);
        }
        let error = match client.stream_message(request).await {
            Ok(stream) => return Ok(stream),
            Err(error) => error,
        };
        let text = error.to_string();
        let budget = self
            .affordable
            .as_ref()
            .and_then(|affordable| affordable(&request.model, &text));
        let refused = self.image_text.as_ref().is_some_and(|image_text| {
            has_images(request) && (image_text.refused)(&request.model, &text)
        });
        if let Some(budget) = budget {
            request.max_tokens = budget;
        } else if refused {
            self.prepare_images(request, true).await?;
        } else {
            return Err(error);
        }
        if let Some(observer) = &self.observer {
            observer(client, request);
        }
        client.stream_message(request).await
    }

    /// Words provider errors with `error_text`.
    #[must_use]
    pub fn with_error_text(mut self, error_text: ErrorText) -> Self {
        self.error_text = Some(error_text);
        self
    }

    fn completion_error(&self, error: &ApiError) -> CompletionError {
        completion_error(error, self.error_text.as_ref())
    }

    /// Shows each request to `observer` as it is sent.
    #[must_use]
    pub fn with_request_observer(mut self, observer: RequestObserver) -> Self {
        self.observer = Some(observer);
        self
    }

    /// Adds `extra_body`'s fields to every request.
    #[must_use]
    pub fn with_extra_body(mut self, extra_body: ExtraBody) -> Self {
        self.extra_body = Some(extra_body);
        self
    }

    /// Sends requests to `fallbacks` when the model fails.
    #[must_use]
    pub fn with_fallbacks(mut self, fallbacks: Fallbacks) -> Self {
        self.fallbacks = Some(fallbacks);
        self
    }

    /// Sends `effort` (`low`, `medium`, `high`, …) with every request.
    #[must_use]
    pub fn with_reasoning_effort(mut self, effort: Option<String>) -> Self {
        self.reasoning_effort = effort;
        self
    }

    /// Caps replies at `tokens` output tokens (claw's reply budget, which
    /// leaves room in a local model's window).
    #[must_use]
    pub fn with_max_output_tokens(mut self, tokens: u32) -> Self {
        self.entry.max_output_tokens = Some(u64::from(tokens));
        self
    }

    /// Whether the model reads images. Without, Infinity sends a text
    /// placeholder in place of each image.
    #[must_use]
    pub fn with_image_input(mut self, supported: bool) -> Self {
        self.entry.supports_image_input = supported;
        self
    }

    /// The model this provider serves.
    #[must_use]
    pub fn entry(&self) -> &ModelEntry {
        &self.entry
    }
}

#[async_trait]
impl ModelProvider for ClawModelProvider {
    async fn list_models(&self) -> Result<Vec<ModelEntry>, BoxError> {
        Ok(vec![self.entry.clone()])
    }

    async fn invoke_model(
        &self,
        model_id: &str,
        request: CompletionRequest,
    ) -> Result<ModelStream, CompletionError> {
        let max_tokens = request
            .max_tokens
            .or(self.entry.max_output_tokens)
            .map_or_else(
                || api::max_tokens_for_model(model_id),
                |tokens| u32::try_from(tokens).unwrap_or(u32::MAX),
            );
        let follows_cut_off = crate::reply::follows_thinking_cut_off(&request);
        let mut message_request = to_message_request(model_id, max_tokens, request);
        message_request
            .reasoning_effort
            .clone_from(&self.reasoning_effort);
        let flags = crate::reply::REPLY_FLAGS
            .try_with(std::sync::Arc::clone)
            .ok();
        let fallback = self
            .fallbacks
            .as_ref()
            .and_then(|fallbacks| (fallbacks.active)());
        if let Some(fallback) = fallback {
            return self
                .stream_through_fallbacks(fallback, message_request, follows_cut_off, flags)
                .await;
        }
        let mut primary = message_request.clone();
        self.add_extra_body(&mut primary, follows_cut_off);
        match self.send(&self.client, &mut primary).await {
            Ok(message_stream) => Ok(into_chunk_stream(
                message_stream,
                flags,
                self.error_text.clone(),
            )),
            Err(error) => {
                let Some(fallbacks) = &self.fallbacks else {
                    return Err(self.completion_error(&error));
                };
                let text = error.to_string();
                match (fallbacks.worthy)(&text)
                    .then(|| (fallbacks.next)(&text, &[]))
                    .flatten()
                {
                    Some(fallback) => {
                        self.stream_through_fallbacks(
                            fallback,
                            message_request,
                            follows_cut_off,
                            flags,
                        )
                        .await
                    }
                    None => Err(self.completion_error(&error)),
                }
            }
        }
    }
}

impl ClawModelProvider {
    fn add_extra_body(&self, request: &mut MessageRequest, follows_cut_off: bool) {
        if let Some(extra_body) = &self.extra_body {
            request
                .extra_body
                .extend(extra_body(&request.model, follows_cut_off));
        }
    }

    /// `request` on `fallback`; when that one fails the same way, on the
    /// next fallback, until one answers or none is left.
    async fn stream_through_fallbacks(
        &self,
        mut fallback: FallbackModel,
        request: MessageRequest,
        follows_cut_off: bool,
        flags: Option<std::sync::Arc<crate::reply::ReplyFlags>>,
    ) -> Result<ModelStream, CompletionError> {
        let fallbacks = self
            .fallbacks
            .as_ref()
            .expect("bug: fallback without a fallback chain");
        let mut failed = Vec::new();
        loop {
            let (model, client) = fallback;
            let mut attempt = request.clone();
            attempt.model = api::resolve_model_alias(&model);
            attempt.max_tokens = attempt
                .max_tokens
                .min(api::max_tokens_for_model(&attempt.model));
            self.add_extra_body(&mut attempt, follows_cut_off);
            if let Some(flags) = &flags {
                *flags
                    .fallback
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some((attempt.model.clone(), tokio::time::Instant::now()));
            }
            let error = match self.send(&client, &mut attempt).await {
                Ok(message_stream) => {
                    return Ok(into_chunk_stream(
                        message_stream,
                        flags,
                        self.error_text.clone(),
                    ))
                }
                Err(error) => error,
            };
            let text = error.to_string();
            failed.push(model.clone());
            match (fallbacks.worthy)(&text)
                .then(|| (fallbacks.next)(&format!("{model}: {text}"), &failed))
                .flatten()
            {
                Some(next) => fallback = next,
                None => return Err(self.completion_error(&error)),
            }
        }
    }
}

/// Where Infinity's per-thread line starts in the preamble it builds.
const THREAD_INFO_MARKER: &str = "Your current thread ID is `";

/// `preamble` without Infinity's built-in base prompt. infinity-agent-core
/// always starts the preamble with the prompt of Infinity Code, which
/// describes tools claw does not have (`clone_repo`, `squash_sandbox`,
/// `list_steering`); claw supplies its own prompt (with the engine's thread
/// guidance) as the extra system prompt, after the thread-id line that is
/// kept here.
#[must_use]
pub fn strip_base_prompt(preamble: &str) -> String {
    preamble.find(THREAD_INFO_MARKER).map_or_else(
        || preamble.to_string(),
        |start| preamble[start..].to_string(),
    )
}

/// Any provider as the engine needs it: Infinity's base prompt is removed
/// from each request (see [`strip_base_prompt`]), and the tool calls of each
/// reply are held back and sent as one packed call when the reply ends (see
/// [`crate::batch`]). The engine wraps every provider in it.
pub struct ClawPrompt {
    pub inner: std::sync::Arc<dyn ModelProvider>,
    /// The claw tools to offer on each request, in place of every
    /// registered one (claw's deferred-tool list: rarely used tools stay
    /// behind `ToolSearch`). The engine's thread tools are always offered.
    /// Every tool stays registered, so a call to one not offered still runs.
    pub tool_list: Option<ToolList>,
    /// Maps the name a model called to the tool it means (models trained on
    /// other agents call `Read`, `Bash`, …), before the engine checks it.
    pub resolve_name: Option<NameResolver>,
    /// `false` sends no tools at all, the thread tools included: a plain
    /// answer (side questions, tool-free internal prompts).
    pub offer_tools: bool,
    /// Model calls allowed in all (a sub-agent's reply cap); a call past
    /// it fails, which ends the thread.
    pub max_completions: Option<usize>,
    /// Model calls made so far, shared with the engine.
    pub completions: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The turn's guards: each reply is reported to them.
    pub guards: Option<std::sync::Arc<crate::guards::TurnGuards>>,
    /// Reply text replaced in later requests (see [`crate::reply`]).
    pub rewrites: crate::reply::Rewrites,
    /// Stalls and context overflows (see [`crate::watch`]).
    pub watch: crate::watch::Watch,
    /// The harness's `hint` hook, asked before every request (see
    /// [`crate::harness`]).
    pub harness: Option<std::sync::Arc<crate::harness::Harness>>,
    /// Ends the turn early once the context is full (see [`crate::pause`]).
    pub pause: Option<std::sync::Arc<crate::pause::ContextPause>>,
}

/// See [`ClawPrompt::resolve_name`].
pub type NameResolver = std::sync::Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Computes the claw tools a request offers; see [`ClawPrompt::tool_list`].
pub type ToolList = std::sync::Arc<dyn Fn() -> Vec<ToolDefinition> + Send + Sync>;

/// The engine's own tools offered with a [`ToolList`]: the thread tools.
/// Its sleep and subscription tools are left out (claw has its own).
pub const THREAD_TOOLS: &[&str] = &[
    "spawn_thread",
    "report_to_parent",
    "close_thread",
    "send_message_to_child",
];

#[async_trait]
impl ModelProvider for ClawPrompt {
    async fn list_models(&self) -> Result<Vec<ModelEntry>, BoxError> {
        let mut models = self.inner.list_models().await?;
        if self.pause.is_some() {
            // claw pauses the turn and compacts its own session, which is
            // kept. Infinity's compaction, at 3/4 of the window it is told,
            // only changes the store's copy, which claw does not keep; on a
            // 200k model it came first (150k against claw's ~155k), a summary
            // request whose result was thrown away. A window of 0 turns it
            // off. Without a pause (claw's stopped helping) it stays, as the
            // turn's last resort.
            for model in &mut models {
                model.context_window = 0;
            }
        }
        Ok(models)
    }

    async fn invoke_model(
        &self,
        model_id: &str,
        mut request: CompletionRequest,
    ) -> Result<ModelStream, CompletionError> {
        // A thread looping on inline tools against a model that answers
        // at once never yields otherwise, and the turn's control task (stop,
        // queued prompts, a sub-agent's reply cap) would never run.
        tokio::task::yield_now().await;
        let thread = crate::reply::thread_of(request.preamble.as_deref());
        let stuck = self.guards.as_ref().and_then(|guards| guards.stuck());
        if stuck.is_none()
            && self
                .pause
                .as_ref()
                .is_some_and(|pause| pause.is_due(&thread, &request.chat_history))
        {
            return Ok(Box::pin(stream::iter([Ok(StreamChunk::Final(
                FinalResponse { usage: None },
            ))])));
        }
        let made = self
            .completions
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        // A thread stuck sending a blocked call gets no more replies; the
        // engine ends the turn with a note.
        if let Some(tool) = stuck {
            return Err(CompletionError::provider(
                ErrorClass::Fatal,
                format!("stopped: the model kept repeating a blocked `{tool}` call"),
            ));
        }
        if let Some(max) = self.max_completions.filter(|max| made > *max) {
            return Err(CompletionError::provider(
                ErrorClass::Fatal,
                format!("stopped: the turn reached its limit of {max} model replies"),
            ));
        }
        request.preamble = request
            .preamble
            .map(|preamble| strip_base_prompt(&preamble));
        crate::reply::prepare_history(&mut request.chat_history, &self.rewrites);
        if let Some(harness) = self
            .harness
            .clone()
            .filter(|harness| harness.has(crate::harness::Stage::Hint))
        {
            let (calls, results) = last_exchange(&request.chat_history);
            let asking = thread.clone();
            let hint =
                tokio::task::spawn_blocking(move || harness.hint(&asking, made, &calls, &results))
                    .await
                    .ok()
                    .flatten();
            if let Some(hint) = hint {
                add_user_text(&mut request.chat_history, format!("[harness hint] {hint}"));
            }
        }
        if let Some(tool_list) = &self.tool_list {
            let mut tools = tool_list();
            tools.extend(
                request
                    .tools
                    .into_iter()
                    .filter(|tool| THREAD_TOOLS.contains(&tool.name.as_str())),
            );
            request.tools = tools;
        }
        if !self.offer_tools {
            request.tools.clear();
        }
        let flags = std::sync::Arc::new(crate::reply::ReplyFlags::default());
        let retry = crate::reply::Retry {
            provider: std::sync::Arc::clone(&self.inner),
            model_id: model_id.to_string(),
            request: request.clone(),
        };
        self.watch.begin(&thread);
        let asked = tokio::time::Instant::now();
        let call = crate::reply::REPLY_FLAGS.scope(
            std::sync::Arc::clone(&flags),
            self.inner.invoke_model(model_id, request),
        );
        tokio::pin!(call);
        let mut deadline = first_chunk_due(model_id, asked, &flags);
        let inner = loop {
            let Some((at, waited)) = deadline else {
                break call.await;
            };
            if let Ok(inner) = tokio::time::timeout_at(at, &mut call).await {
                break inner;
            }
            // A fallback may have been asked meanwhile, with time of its own.
            deadline = first_chunk_due(model_id, asked, &flags);
            if deadline.is_some_and(|(later, _)| later <= at) {
                return Err(self.watch.stalled(waited));
            }
        }
        .inspect_err(|error| self.watch.note_error(&thread, error))?;
        let deadline = first_chunk_due(model_id, asked, &flags);
        let inner = self.watch.stream(inner, thread.clone(), deadline);
        let pause = self.pause.clone();
        let asking = thread.clone();
        let reply = crate::reply::reply_stream(
            inner,
            crate::reply::ReplyContext {
                thread,
                resolve_name: self.resolve_name.clone(),
                guards: self.guards.clone(),
                rewrites: std::sync::Arc::clone(&self.rewrites),
                flags,
                retry: Some(retry),
            },
        );
        Ok(Box::pin(reply.inspect(move |chunk| {
            if let (Some(pause), Ok(StreamChunk::Final(FinalResponse { usage: Some(usage) }))) =
                (&pause, chunk)
            {
                pause.note_reply(&asking, usage.input_tokens + usage.output_tokens);
            }
        })))
    }
}

/// When the model being asked has to have sent something, and how long that
/// gives it: `model_id` since `asked`, or the fallback asked instead since it
/// was (a local model may need minutes to read its first prompt).
fn first_chunk_due(
    model_id: &str,
    asked: tokio::time::Instant,
    flags: &crate::reply::ReplyFlags,
) -> Option<(tokio::time::Instant, std::time::Duration)> {
    let fallback = flags
        .fallback
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (model_id, asked) = fallback
        .as_ref()
        .map_or((model_id, asked), |(model, since)| (model.as_str(), *since));
    crate::watch::stall_timeout(model_id).map(|waited| (asked + waited, waited))
}

/// What the model did last and got back, for the harness's `hint`: the
/// calls of the last assistant message (batches unpacked) and the results
/// that answered them.
fn last_exchange(history: &[Message]) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    let batches = batch::batches_in(history);
    let mut calls = Vec::new();
    if let Some(Message::Assistant { content }) = history
        .iter()
        .rev()
        .find(|message| matches!(message, Message::Assistant { .. }))
    {
        for item in content {
            let AssistantContent::ToolCall(call) = item else {
                continue;
            };
            if call.function.name == batch::BATCH_TOOL {
                calls.extend(
                    batch::unpack_calls(&call.function.arguments)
                        .into_iter()
                        .map(
                            |inner| serde_json::json!({ "name": inner.name, "input": inner.input }),
                        ),
                );
            } else {
                calls.push(serde_json::json!({
                    "name": call.function.name,
                    "input": call.function.arguments,
                }));
            }
        }
    }
    let mut results = Vec::new();
    if let Some(Message::User { content }) = history.last() {
        for item in content {
            let UserContent::ToolResult(result) = item else {
                continue;
            };
            let text = result
                .content
                .iter()
                .filter_map(|part| match part {
                    ToolResultContent::Text(text) => Some(text.text.as_str()),
                    ToolResultContent::Image(_) => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let parts = match batches.get(&result.id) {
                Some(ids) => batch::decode_results(&text, ids)
                    .into_iter()
                    .map(|inner| (inner.output, inner.is_error))
                    .collect(),
                None => vec![(text.clone(), text.starts_with("Error:"))],
            };
            for (output, is_error) in parts {
                let output: String = output.chars().take(4_000).collect();
                results.push(serde_json::json!({ "output": output, "is_error": is_error }));
            }
        }
    }
    (calls, results)
}

/// `text` added to the request's last user message (a new one after an
/// assistant message): for this request only, never kept in history.
fn add_user_text(history: &mut Vec<Message>, text: String) {
    let item = UserContent::Text(infinity_provider_protocol::Text { text });
    match history.last_mut() {
        Some(Message::User { content }) => content.push(item),
        _ => history.push(Message::User {
            content: vec![item],
        }),
    }
}

/// Infinity's request in claw's wire form. Batches of tool calls (see
/// [`crate::batch`]) are unpacked into the calls and results the model made.
#[must_use]
pub fn to_message_request(
    model_id: &str,
    max_tokens: u32,
    request: CompletionRequest,
) -> MessageRequest {
    let tools = (!request.tools.is_empty()).then(|| {
        request
            .tools
            .into_iter()
            .filter(|tool| tool.name != batch::BATCH_TOOL)
            .map(|tool| ClawToolDefinition {
                name: tool.name,
                description: Some(tool.description),
                input_schema: tool.parameters,
            })
            .collect::<Vec<_>>()
    });
    let mut extra_body = BTreeMap::new();
    if let Some(serde_json::Value::Object(params)) = request.additional_params {
        extra_body.extend(params);
    }
    let batches = batch::batches_in(&request.chat_history);
    MessageRequest {
        model: model_id.to_string(),
        max_tokens,
        messages: without_bare_thinking(merge_same_role(
            request
                .chat_history
                .into_iter()
                .filter_map(|message| to_claw_message(message, &batches)),
        )),
        system: request.preamble.filter(|preamble| !preamble.is_empty()),
        tool_choice: tools.as_ref().map(|_| ToolChoice::Auto),
        tools,
        stream: true,
        extra_body,
        ..MessageRequest::default()
    }
}

/// One message per run of same-role messages: Infinity keeps each history
/// entry as its own message, and providers want roles to alternate (all
/// results of a run of tool calls in one user message).
fn merge_same_role(messages: impl Iterator<Item = ClawMessage>) -> Vec<ClawMessage> {
    let mut merged: Vec<ClawMessage> = Vec::new();
    for message in messages {
        match merged.last_mut() {
            Some(last) if last.role == message.role => last.content.extend(message.content),
            _ => merged.push(message),
        }
    }
    merged
}

/// Stands in for a missing signature inside the engine, which forgets
/// thinking without one. Models that want their reasoning back between the
/// steps of a turn (a local Qwen, Kimi, GLM, …) would never get it. Never sent
/// or saved.
const UNSIGNED: &str = "claw:unsigned";

/// Whether thinking signed like this only matters to the turn it belongs to:
/// later turns do not send it, so the session does not keep it.
pub(crate) fn is_for_this_turn_only(signature: &str) -> bool {
    signature == UNSIGNED || api::is_responses_signature(signature)
}

/// Leaves out replies that are nothing but unsigned thinking (one that was
/// cut off): no provider takes an assistant message without content.
fn without_bare_thinking(messages: Vec<ClawMessage>) -> Vec<ClawMessage> {
    let bare = |message: &ClawMessage| {
        message.content.iter().all(|block| {
            matches!(
                block,
                InputContentBlock::Thinking {
                    signature: None,
                    ..
                }
            )
        })
    };
    if !messages.iter().any(bare) {
        return messages;
    }
    merge_same_role(messages.into_iter().filter(|message| !bare(message)))
}

fn to_claw_message(
    message: Message,
    batches: &HashMap<String, Vec<String>>,
) -> Option<ClawMessage> {
    let (role, content) = match message {
        Message::User { content } => ("user", user_blocks(content, batches)),
        Message::Assistant { content } => ("assistant", assistant_blocks(content)),
    };
    (!content.is_empty()).then(|| ClawMessage {
        role: role.to_string(),
        content,
    })
}

fn user_blocks(
    content: Vec<UserContent>,
    batches: &HashMap<String, Vec<String>>,
) -> Vec<InputContentBlock> {
    let mut blocks = Vec::new();
    // Images a tool returned go after the run of tool results, so each
    // result stays paired with its call (claw's results carry text only).
    let mut trailing_images = Vec::new();
    for item in content {
        match item {
            UserContent::Text(text) => blocks.push(InputContentBlock::Text { text: text.text }),
            UserContent::Image(image) => blocks.push(image_block(image)),
            UserContent::ToolResult(result) => {
                let mut texts = Vec::new();
                for part in result.content {
                    match part {
                        ToolResultContent::Text(text) => texts.push(text.text),
                        ToolResultContent::Image(image) => trailing_images.push(image_block(image)),
                    }
                }
                let text = texts.join("\n");
                if let Some(calls) = batches.get(&result.id) {
                    blocks.extend(
                        batch::decode_results(&text, calls)
                            .into_iter()
                            .map(|inner| InputContentBlock::ToolResult {
                                tool_use_id: inner.id,
                                content: vec![ToolResultContentBlock::Text { text: inner.output }],
                                is_error: inner.is_error,
                            }),
                    );
                    continue;
                }
                let is_error = text.starts_with("Error:");
                blocks.push(InputContentBlock::ToolResult {
                    tool_use_id: result.id,
                    content: vec![ToolResultContentBlock::Text { text }],
                    is_error,
                });
            }
        }
    }
    blocks.extend(trailing_images);
    blocks
}

fn image_block(image: Image) -> InputContentBlock {
    match image.data {
        ImageSource::Base64(data) => InputContentBlock::Image {
            source: ClawImageSource::base64(
                image
                    .media_type
                    .map_or("image/png", |media_type| media_type.to_mime_type()),
                data,
            ),
        },
        ImageSource::Url(url) => InputContentBlock::Text {
            text: format!("[image: {url}]"),
        },
    }
}

fn assistant_blocks(content: Vec<AssistantContent>) -> Vec<InputContentBlock> {
    content
        .into_iter()
        .flat_map(|item| match item {
            AssistantContent::ToolCall(call) if call.function.name == batch::BATCH_TOOL => {
                batch::unpack_calls(&call.function.arguments)
                    .into_iter()
                    .map(|inner| InputContentBlock::ToolUse {
                        id: inner.id,
                        name: inner.name,
                        input: inner.input,
                    })
                    .collect::<Vec<_>>()
            }
            other => assistant_block(other).into_iter().collect(),
        })
        .collect()
}

fn assistant_block(item: AssistantContent) -> Option<InputContentBlock> {
    match item {
        AssistantContent::Text(text) if text.text.is_empty() => None,
        AssistantContent::Text(text) => Some(InputContentBlock::Text { text: text.text }),
        AssistantContent::ToolCall(call) => Some(InputContentBlock::ToolUse {
            id: call.id,
            name: call.function.name,
            input: call.function.arguments,
        }),
        AssistantContent::Reasoning(reasoning) => {
            let thinking = reasoning.first_text().unwrap_or_default().to_string();
            let signature = reasoning
                .first_signature()
                .filter(|signature| *signature != UNSIGNED)
                .map(ToOwned::to_owned);
            // Each backend picks what it can send back: Anthropic only its
            // own signed thinking, local and interleaved models the running
            // turn's text.
            (signature.is_some() || !thinking.is_empty()).then_some(InputContentBlock::Thinking {
                thinking,
                signature,
            })
        }
    }
}

fn has_images(request: &MessageRequest) -> bool {
    request.messages.iter().any(|message| {
        message
            .content
            .iter()
            .any(|block| matches!(block, InputContentBlock::Image { .. }))
    })
}

/// How the engine should treat a claw API error.
#[must_use]
pub fn error_class(error: &ApiError) -> ErrorClass {
    if error.is_context_window_failure() {
        return ErrorClass::ContextOverflow;
    }
    match error {
        // claw's client has already retried with backoff; retrying again
        // would multiply the wait.
        ApiError::RetriesExhausted { .. } => ErrorClass::Fatal,
        ApiError::Api { status, .. }
            if matches!(status.as_u16(), 429 | 529) && error.is_retryable() =>
        {
            ErrorClass::Throttled
        }
        _ if error.is_retryable() => ErrorClass::Transient,
        _ => ErrorClass::Fatal,
    }
}

fn completion_error(error: &ApiError, error_text: Option<&ErrorText>) -> CompletionError {
    let text = error_text.map_or_else(|| error.to_string(), |words| words(error));
    CompletionError::provider(error_class(error), text)
}

/// A content block being streamed.
enum OpenBlock {
    Text,
    Tool {
        id: String,
        name: String,
        json: String,
        initial: serde_json::Value,
    },
    Thinking {
        text: String,
        signature: Option<String>,
    },
    Redacted(serde_json::Value),
}

/// Folds claw stream events into Infinity chunks.
#[derive(Default)]
pub struct ChunkFolder {
    blocks: BTreeMap<u32, OpenBlock>,
    usage: ClawUsage,
    finished: bool,
    /// Where the reply's stop reason and malformed calls are noted.
    flags: Option<std::sync::Arc<crate::reply::ReplyFlags>>,
}

impl ChunkFolder {
    /// A folder that notes a cut-off and malformed calls in `flags`.
    #[must_use]
    pub fn with_flags(flags: Option<std::sync::Arc<crate::reply::ReplyFlags>>) -> Self {
        Self {
            flags,
            ..Self::default()
        }
    }

    /// The chunks `event` produces.
    pub fn push(&mut self, event: StreamEvent) -> Vec<StreamChunk> {
        match event {
            StreamEvent::MessageStart(start) => {
                self.usage = start.message.usage;
                Vec::new()
            }
            StreamEvent::MessageDelta(delta) => {
                if let Some(flags) = &self.flags {
                    if delta
                        .delta
                        .stop_reason
                        .as_deref()
                        .is_some_and(runtime::is_output_limit_stop_reason)
                    {
                        flags
                            .cut_off
                            .store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                let usage = delta.usage;
                // Providers report running totals here; keep the largest.
                self.usage.input_tokens = self.usage.input_tokens.max(usage.input_tokens);
                self.usage.output_tokens = self.usage.output_tokens.max(usage.output_tokens);
                self.usage.cache_read_input_tokens = self
                    .usage
                    .cache_read_input_tokens
                    .max(usage.cache_read_input_tokens);
                self.usage.cache_creation_input_tokens = self
                    .usage
                    .cache_creation_input_tokens
                    .max(usage.cache_creation_input_tokens);
                Vec::new()
            }
            StreamEvent::ContentBlockStart(start) => {
                self.start_block(start.index, start.content_block)
            }
            StreamEvent::ContentBlockDelta(delta) => self.delta(delta.index, delta.delta),
            StreamEvent::ContentBlockStop(stop) => self.stop_block(stop.index),
            StreamEvent::MessageStop(_) => self.finish(),
        }
    }

    /// Chunks still owed when the stream ends (open blocks, the final usage).
    pub fn finish(&mut self) -> Vec<StreamChunk> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let indexes = self.blocks.keys().copied().collect::<Vec<_>>();
        let mut chunks = indexes
            .into_iter()
            .flat_map(|index| self.stop_block(index))
            .collect::<Vec<_>>();
        chunks.push(StreamChunk::Final(FinalResponse {
            usage: Some(to_usage(&self.usage)),
        }));
        chunks
    }

    fn start_block(&mut self, index: u32, block: OutputContentBlock) -> Vec<StreamChunk> {
        let (open, chunks) = match block {
            OutputContentBlock::Text { text } => (
                OpenBlock::Text,
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![StreamChunk::Text(text)]
                },
            ),
            OutputContentBlock::ToolUse { id, name, input } => (
                OpenBlock::Tool {
                    id: id.clone(),
                    name: name.clone(),
                    json: String::new(),
                    initial: input,
                },
                vec![StreamChunk::ToolCallDelta {
                    id,
                    content: ToolCallDeltaContent::Name(name),
                }],
            ),
            OutputContentBlock::Thinking {
                thinking,
                signature,
            } => {
                let chunks = if thinking.is_empty() {
                    Vec::new()
                } else {
                    vec![StreamChunk::ReasoningDelta {
                        id: None,
                        text: thinking.clone(),
                    }]
                };
                (
                    OpenBlock::Thinking {
                        text: thinking,
                        signature,
                    },
                    chunks,
                )
            }
            OutputContentBlock::RedactedThinking { data } => {
                (OpenBlock::Redacted(data), Vec::new())
            }
        };
        self.blocks.insert(index, open);
        chunks
    }

    fn delta(&mut self, index: u32, delta: ContentBlockDelta) -> Vec<StreamChunk> {
        let block = self.blocks.entry(index).or_insert(OpenBlock::Text);
        match (block, delta) {
            (_, ContentBlockDelta::TextDelta { text }) if !text.is_empty() => {
                vec![StreamChunk::Text(text)]
            }
            (
                OpenBlock::Tool { id, json, .. },
                ContentBlockDelta::InputJsonDelta { partial_json },
            ) => {
                json.push_str(&partial_json);
                vec![StreamChunk::ToolCallDelta {
                    id: id.clone(),
                    content: ToolCallDeltaContent::Delta(partial_json),
                }]
            }
            (OpenBlock::Thinking { text, .. }, ContentBlockDelta::ThinkingDelta { thinking }) => {
                text.push_str(&thinking);
                vec![StreamChunk::ReasoningDelta {
                    id: None,
                    text: thinking,
                }]
            }
            (
                OpenBlock::Thinking { signature, .. },
                ContentBlockDelta::SignatureDelta { signature: part },
            ) => {
                signature.get_or_insert_with(String::new).push_str(&part);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn stop_block(&mut self, index: u32) -> Vec<StreamChunk> {
        match self.blocks.remove(&index) {
            None | Some(OpenBlock::Text) => Vec::new(),
            Some(OpenBlock::Tool {
                id,
                name,
                json,
                initial,
            }) => {
                if let Some(flags) = &self.flags {
                    if !json.trim().is_empty()
                        && serde_json::from_str::<serde_json::Value>(&json).is_err()
                    {
                        flags
                            .malformed_calls
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(id.clone());
                    }
                }
                let arguments = parse_tool_input(&json, initial);
                vec![StreamChunk::ToolCall(ToolCall::new(id, name, arguments))]
            }
            Some(OpenBlock::Thinking { text, signature }) => {
                let signature =
                    signature.or_else(|| (!text.is_empty()).then(|| UNSIGNED.to_string()));
                vec![StreamChunk::Reasoning(Reasoning::new_with_signature(
                    text, signature,
                ))]
            }
            Some(OpenBlock::Redacted(data)) => vec![StreamChunk::Reasoning(Reasoning {
                id: None,
                content: vec![ReasoningContent::Redacted {
                    data: data
                        .as_str()
                        .map_or_else(|| data.to_string(), ToOwned::to_owned),
                }],
            })],
        }
    }
}

/// The arguments of a finished tool call: the streamed JSON (repaired if a
/// local model left it malformed), else the block's initial `input`.
fn parse_tool_input(json: &str, initial: serde_json::Value) -> serde_json::Value {
    if json.trim().is_empty() {
        return if initial.is_null() {
            serde_json::json!({})
        } else {
            initial
        };
    }
    serde_json::from_str(json)
        .ok()
        .or_else(|| api::repair_json(json))
        .unwrap_or_else(|| serde_json::json!({ "_raw": json }))
}

fn to_usage(usage: &ClawUsage) -> Usage {
    let input = u64::from(usage.input_tokens)
        + u64::from(usage.cache_read_input_tokens)
        + u64::from(usage.cache_creation_input_tokens);
    let output = u64::from(usage.output_tokens);
    Usage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: input + output,
        cached_input_tokens: u64::from(usage.cache_read_input_tokens),
    }
}

fn into_chunk_stream(
    message_stream: MessageStream,
    flags: Option<std::sync::Arc<crate::reply::ReplyFlags>>,
    error_text: Option<ErrorText>,
) -> ModelStream {
    struct State {
        stream: MessageStream,
        folder: ChunkFolder,
        error_text: Option<ErrorText>,
        pending: VecDeque<StreamChunk>,
        done: bool,
    }
    let state = State {
        stream: message_stream,
        folder: ChunkFolder::with_flags(flags),
        error_text,
        pending: VecDeque::new(),
        done: false,
    };
    Box::pin(stream::unfold(state, |mut state| async move {
        loop {
            if let Some(chunk) = state.pending.pop_front() {
                return Some((Ok(chunk), state));
            }
            if state.done {
                return None;
            }
            match state.stream.next_event().await {
                Ok(Some(event)) => state.pending.extend(state.folder.push(event)),
                Ok(None) => {
                    state.done = true;
                    state.pending.extend(state.folder.finish());
                }
                Err(error) => {
                    state.done = true;
                    return Some((
                        Err(completion_error(&error, state.error_text.as_ref())),
                        state,
                    ));
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use api::{
        ContentBlockDeltaEvent, ContentBlockStartEvent, ContentBlockStopEvent, MessageStopEvent,
    };
    use infinity_provider_protocol::{Text, ToolDefinition, ToolResult};
    use serde_json::json;

    fn start(index: u32, block: OutputContentBlock) -> StreamEvent {
        StreamEvent::ContentBlockStart(ContentBlockStartEvent {
            index,
            content_block: block,
        })
    }

    fn delta(index: u32, delta: ContentBlockDelta) -> StreamEvent {
        StreamEvent::ContentBlockDelta(ContentBlockDeltaEvent { index, delta })
    }

    fn stop(index: u32) -> StreamEvent {
        StreamEvent::ContentBlockStop(ContentBlockStopEvent { index })
    }

    /// The engine library forgets thinking without a signature; models that
    /// want theirs back within the turn need it kept, unsigned as it came.
    #[test]
    fn unsigned_thinking_survives_the_turn_but_is_not_saved() {
        let mut folder = ChunkFolder::default();
        let block = OutputContentBlock::Thinking {
            thinking: "plan".into(),
            signature: None,
        };
        let chunks = [start(0, block), stop(0)]
            .into_iter()
            .flat_map(|event| folder.push(event))
            .collect::<Vec<_>>();
        let reasoning = chunks
            .into_iter()
            .find_map(|chunk| match chunk {
                StreamChunk::Reasoning(reasoning) => Some(reasoning),
                _ => None,
            })
            .expect("a reasoning block");
        assert!(reasoning.first_signature().is_some());
        assert!(is_for_this_turn_only(reasoning.first_signature().unwrap()));
        assert!(is_for_this_turn_only("responses:{}"));
        assert!(!is_for_this_turn_only("sig"));

        let thinking = assistant_block(AssistantContent::Reasoning(reasoning)).unwrap();
        assert_eq!(
            thinking,
            InputContentBlock::Thinking {
                thinking: "plan".into(),
                signature: None
            }
        );
        // A reply that was only thinking is no message.
        let message = |role: &str, content| ClawMessage {
            role: role.into(),
            content,
        };
        let text = |text: &str| InputContentBlock::Text { text: text.into() };
        let sent = without_bare_thinking(vec![
            message("user", vec![text("a")]),
            message("assistant", vec![thinking.clone()]),
            message("user", vec![text("b")]),
            message("assistant", vec![thinking.clone(), text("c")]),
        ]);
        assert_eq!(
            sent,
            [
                message("user", vec![text("a"), text("b")]),
                message("assistant", vec![thinking, text("c")]),
            ]
        );
    }

    #[test]
    fn a_fallback_gets_its_own_time_to_answer() {
        let flags = crate::reply::ReplyFlags::default();
        let asked = tokio::time::Instant::now();
        let (hosted, _) = first_chunk_due("opencode/kimi-k3", asked, &flags).unwrap();
        let since = asked + std::time::Duration::from_secs(5);
        *flags.fallback.lock().unwrap() = Some(("local/qwen".to_string(), since));
        let (local, waited) = first_chunk_due("opencode/kimi-k3", asked, &flags).unwrap();
        assert_eq!(local, since + waited);
        assert!(local > hosted);
    }

    #[test]
    fn folds_text_thinking_and_tool_use_into_chunks() {
        let mut folder = ChunkFolder::default();
        let events = vec![
            start(
                0,
                OutputContentBlock::Thinking {
                    thinking: String::new(),
                    signature: None,
                },
            ),
            delta(
                0,
                ContentBlockDelta::ThinkingDelta {
                    thinking: "hm".into(),
                },
            ),
            delta(
                0,
                ContentBlockDelta::SignatureDelta {
                    signature: "sig".into(),
                },
            ),
            stop(0),
            start(
                1,
                OutputContentBlock::Text {
                    text: String::new(),
                },
            ),
            delta(1, ContentBlockDelta::TextDelta { text: "Hi".into() }),
            stop(1),
            start(
                2,
                OutputContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "bash".into(),
                    input: json!({}),
                },
            ),
            delta(
                2,
                ContentBlockDelta::InputJsonDelta {
                    partial_json: "{\"command\":".into(),
                },
            ),
            delta(
                2,
                ContentBlockDelta::InputJsonDelta {
                    partial_json: "\"ls\"}".into(),
                },
            ),
            stop(2),
            StreamEvent::MessageStop(MessageStopEvent {}),
        ];
        let chunks = events
            .into_iter()
            .flat_map(|event| folder.push(event))
            .collect::<Vec<_>>();
        assert!(
            chunks.contains(&StreamChunk::Reasoning(Reasoning::new_with_signature(
                "hm",
                Some("sig".into())
            )))
        );
        assert!(chunks.contains(&StreamChunk::Text("Hi".into())));
        assert!(chunks.contains(&StreamChunk::ToolCall(ToolCall::new(
            "t1",
            "bash",
            json!({ "command": "ls" })
        ))));
        assert!(matches!(chunks.last(), Some(StreamChunk::Final(_))));
        assert!(folder.finish().is_empty(), "final is sent once");
    }

    #[test]
    fn unterminated_tool_call_is_closed_at_end_of_stream() {
        let mut folder = ChunkFolder::default();
        folder.push(start(
            0,
            OutputContentBlock::ToolUse {
                id: "t".into(),
                name: "read_file".into(),
                input: json!({ "path": "a" }),
            },
        ));
        let chunks = folder.finish();
        assert_eq!(
            chunks[0],
            StreamChunk::ToolCall(ToolCall::new("t", "read_file", json!({ "path": "a" })))
        );
    }

    #[test]
    fn request_keeps_tool_pairs_and_marks_errors() {
        let request = CompletionRequest {
            preamble: Some("sys".into()),
            chat_history: vec![
                Message::user("hi"),
                Message::Assistant {
                    content: vec![AssistantContent::ToolCall(ToolCall::new(
                        "c1",
                        "bash",
                        json!({ "command": "ls" }),
                    ))],
                },
                Message::User {
                    content: vec![UserContent::ToolResult(ToolResult {
                        id: "c1".into(),
                        call_id: None,
                        content: vec![ToolResultContent::Text(Text {
                            text: "Error: denied".into(),
                        })],
                    })],
                },
            ],
            tools: vec![ToolDefinition {
                name: "bash".into(),
                description: "run".into(),
                parameters: json!({ "type": "object" }),
            }],
            max_tokens: None,
            additional_params: None,
        };
        let message_request = to_message_request("m", 100, request);
        assert_eq!(message_request.system.as_deref(), Some("sys"));
        assert_eq!(message_request.messages.len(), 3);
        assert!(matches!(
            &message_request.messages[1].content[0],
            InputContentBlock::ToolUse { id, .. } if id == "c1"
        ));
        assert!(matches!(
            &message_request.messages[2].content[0],
            InputContentBlock::ToolResult { tool_use_id, is_error: true, .. } if tool_use_id == "c1"
        ));
        assert_eq!(message_request.tool_choice, Some(ToolChoice::Auto));
        assert!(message_request.stream);
    }

    #[test]
    fn batch_is_unpacked_into_the_models_own_calls_and_results() {
        let packed = batch::pack(vec![
            ToolCall::new("a", "read_file", json!({ "path": "x" })),
            ToolCall::new("b", "grep_search", json!({ "pattern": "y" })),
        ])
        .expect("packed");
        let results = batch::encode_results(&[
            batch::InnerResult {
                id: "a".into(),
                output: "x-content".into(),
                is_error: false,
            },
            batch::InnerResult {
                id: "b".into(),
                output: "Error: bad pattern".into(),
                is_error: true,
            },
        ]);
        let request = CompletionRequest {
            chat_history: vec![
                Message::user("go"),
                Message::Assistant {
                    content: vec![AssistantContent::ToolCall(packed)],
                },
                Message::User {
                    content: vec![UserContent::ToolResult(ToolResult {
                        id: "a".into(),
                        call_id: None,
                        content: vec![ToolResultContent::Text(Text { text: results })],
                    })],
                },
            ],
            tools: vec![ToolDefinition {
                name: batch::BATCH_TOOL.into(),
                description: String::new(),
                parameters: json!({}),
            }],
            ..CompletionRequest::default()
        };
        let message_request = to_message_request("m", 100, request);
        assert!(
            message_request.tools.as_ref().is_some_and(Vec::is_empty)
                || message_request.tools.is_none()
                || message_request
                    .tools
                    .as_ref()
                    .is_some_and(|tools| tools.iter().all(|tool| tool.name != batch::BATCH_TOOL))
        );
        let uses = &message_request.messages[1].content;
        assert!(
            matches!(&uses[0], InputContentBlock::ToolUse { id, name, .. } if id == "a" && name == "read_file")
        );
        assert!(
            matches!(&uses[1], InputContentBlock::ToolUse { id, name, .. } if id == "b" && name == "grep_search")
        );
        let answers = &message_request.messages[2].content;
        assert!(
            matches!(&answers[0], InputContentBlock::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == "a")
        );
        assert!(
            matches!(&answers[1], InputContentBlock::ToolResult { tool_use_id, is_error: true, .. } if tool_use_id == "b")
        );
    }

    #[test]
    fn strips_only_the_infinity_base_prompt() {
        let preamble = "You are Infinity...\n\nYour current thread ID is `t`. Root `t`.\n\nclaw";
        assert_eq!(
            strip_base_prompt(preamble),
            "Your current thread ID is `t`. Root `t`.\n\nclaw"
        );
        assert_eq!(strip_base_prompt("no marker"), "no marker");
    }

    #[test]
    fn context_window_errors_map_to_overflow() {
        let error = ApiError::ContextWindowExceeded {
            model: "m".into(),
            estimated_input_tokens: 10,
            requested_output_tokens: 10,
            estimated_total_tokens: 20,
            context_window_tokens: 5,
        };
        assert_eq!(error_class(&error), ErrorClass::ContextOverflow);
        assert_eq!(error_class(&ApiError::Auth("no".into())), ErrorClass::Fatal);
    }
}
