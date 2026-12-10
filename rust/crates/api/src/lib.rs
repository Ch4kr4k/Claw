// `ApiError` carries rich diagnostics by design; boxing it would ripple through every caller.
#![allow(clippy::result_large_err)]

mod client;
mod error;
mod http_client;
mod json_repair;
mod prompt_cache;
mod providers;
mod sse;
mod types;

pub use client::{
    oauth_token_is_expired, read_base_url, read_xai_base_url, resolve_saved_oauth_token,
    resolve_startup_auth_source, MessageStream, OAuthTokenSet, ProviderClient,
};
pub use error::ApiError;
pub use http_client::{
    build_http_client, build_http_client_or_default, build_http_client_with,
    build_http_client_with_opts, ProxyConfig, TimeoutConfig,
};
pub use json_repair::repair_json;
pub use prompt_cache::{
    CacheBreakEvent, PromptCache, PromptCacheConfig, PromptCachePaths, PromptCacheRecord,
    PromptCacheStats,
};
pub use providers::anthropic::{AnthropicClient, AnthropicClient as ApiClient, AuthSource};
pub use providers::hosted::{
    all_hosted_providers, hosted_accepts_images, hosted_context_window, hosted_max_output_tokens,
    hosted_model_cost, hosted_openai_provider, hosted_openai_provider_for_model, list_models,
    model_price, HostedOpenAiProvider, HOSTED_OPENAI_PROVIDERS,
};
pub use providers::local_window::{
    local_context_window, local_max_output_tokens_for_window, note_local_context_window,
};
pub use providers::openai_compat::{
    build_chat_completion_request, check_request_body_size, estimate_request_body_size,
    flatten_tool_result_content, is_reasoning_model, model_rejects_is_error_field,
    model_requires_reasoning_content_in_history, translate_message, OpenAiCompatClient,
    OpenAiCompatConfig,
};
pub use providers::opencode;
pub use providers::responses::is_signature as is_responses_signature;
pub use providers::{
    detect_provider_kind, max_tokens_for_model, max_tokens_for_model_with_override,
    model_family_identity_for, model_family_identity_for_kind, model_token_limit,
    provider_diagnostics_for_model, resolve_model_alias, ProviderDiagnostics, ProviderKind,
};
pub use sse::{parse_frame, SseParser};
pub use types::{
    ContentBlockDelta, ContentBlockDeltaEvent, ContentBlockStartEvent, ContentBlockStopEvent,
    ImageSource, InputContentBlock, InputMessage, MessageDelta, MessageDeltaEvent, MessageRequest,
    MessageResponse, MessageStartEvent, MessageStopEvent, OutputContentBlock, StreamEvent,
    ToolChoice, ToolDefinition, ToolResultContentBlock, Usage,
};

pub use telemetry::{
    AnalyticsEvent, AnthropicRequestProfile, ClientIdentity, JsonlTelemetrySink,
    MemoryTelemetrySink, SessionTraceRecord, SessionTracer, TelemetryEvent, TelemetrySink,
    DEFAULT_ANTHROPIC_VERSION,
};

/// Called with (prompt tokens read so far, of how many) while a local
/// llama.cpp server reads a request's prompt (`return_progress`). A cold
/// server reads claw's ~10k-token prompt for about two minutes before the
/// first word; without this the app looked frozen.
static PROMPT_PROGRESS_HOOK: std::sync::OnceLock<fn(u64, u64)> = std::sync::OnceLock::new();

/// Sets the function that shows prompt-reading progress (once per process).
pub fn set_prompt_progress_hook(hook: fn(u64, u64)) {
    let _ = PROMPT_PROGRESS_HOOK.set(hook);
}

pub(crate) fn report_prompt_progress(done: u64, total: u64) {
    if let Some(hook) = PROMPT_PROGRESS_HOOK.get() {
        hook(done, total);
    }
}

/// Called with the model and the tokens of every finished model call, also of
/// sub-agents and summaries.
static USAGE_HOOK: std::sync::OnceLock<fn(&str, runtime::TokenUsage)> = std::sync::OnceLock::new();

/// Sets the function that keeps the usage log (once per process).
pub fn set_usage_hook(hook: fn(&str, runtime::TokenUsage)) {
    let _ = USAGE_HOOK.set(hook);
}

pub(crate) fn report_usage(model: &str, usage: runtime::TokenUsage) {
    if usage.total_tokens() == 0 {
        return;
    }
    if let Some(hook) = USAGE_HOOK.get() {
        hook(model, usage);
    }
}

/// Held by tests that change the environment, such as `CLAW_CONFIG_HOME`.
#[cfg(test)]
pub(crate) fn test_env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
