use crate::error::ApiError;
use crate::prompt_cache::{PromptCache, PromptCacheRecord, PromptCacheStats};
use crate::providers::anthropic::{self, AnthropicClient, AuthSource};
use crate::providers::openai_compat::{self, OpenAiCompatClient, OpenAiCompatConfig};
use crate::providers::{self, ProviderKind};
use crate::types::{MessageRequest, MessageResponse, StreamEvent, Usage};
use runtime::TokenUsage;

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum ProviderClient {
    Anthropic(AnthropicClient),
    Xai(OpenAiCompatClient),
    OpenAi(OpenAiCompatClient),
}

impl ProviderClient {
    /// Sets how often a failed request is retried (and the backoff between
    /// tries), whatever the provider.
    #[must_use]
    pub fn with_retry_policy(
        self,
        max_retries: u32,
        initial_backoff: std::time::Duration,
        max_backoff: std::time::Duration,
    ) -> Self {
        match self {
            Self::Anthropic(client) => {
                Self::Anthropic(client.with_retry_policy(max_retries, initial_backoff, max_backoff))
            }
            Self::Xai(client) => {
                Self::Xai(client.with_retry_policy(max_retries, initial_backoff, max_backoff))
            }
            Self::OpenAi(client) => {
                Self::OpenAi(client.with_retry_policy(max_retries, initial_backoff, max_backoff))
            }
        }
    }

    pub fn from_model(model: &str) -> Result<Self, ApiError> {
        Self::from_model_with_anthropic_auth(model, None)
    }

    pub fn from_model_with_anthropic_auth(
        model: &str,
        anthropic_auth: Option<AuthSource>,
    ) -> Result<Self, ApiError> {
        let resolved_model = providers::resolve_model_alias(model);
        match providers::detect_provider_kind(&resolved_model) {
            ProviderKind::Anthropic => Ok(Self::Anthropic(match anthropic_auth {
                Some(auth) => AnthropicClient::from_auth(auth),
                None => AnthropicClient::from_env()?,
            })),
            ProviderKind::Xai => Ok(Self::Xai(OpenAiCompatClient::from_env(
                OpenAiCompatConfig::xai(),
            )?)),
            ProviderKind::OpenAi => {
                // OLLAMA_HOST takes priority: local Ollama needs no API key
                // and ignores DashScope/OpenAI env-based dispatch.
                if std::env::var_os("OLLAMA_HOST").is_some() {
                    Ok(Self::OpenAi(
                        openai_compat::OpenAiCompatClient::from_ollama_env()
                            .expect("from_ollama_env always returns Some"),
                    ))
                } else {
                    // DashScope models (qwen-*) also return ProviderKind::OpenAi because they
                    // speak the OpenAI wire format, but they need the DashScope config which
                    // reads DASHSCOPE_API_KEY and points at dashscope.aliyuncs.com.
                    if resolved_model.starts_with("local/") {
                        return Ok(Self::OpenAi(OpenAiCompatClient::from_local_env()?));
                    }
                    let config = match providers::metadata_for_model(&resolved_model) {
                        Some(meta) if meta.auth_env == "DASHSCOPE_API_KEY" => {
                            OpenAiCompatConfig::dashscope()
                        }
                        _ => providers::hosted::hosted_openai_provider_for_model(&resolved_model)
                            .map_or_else(OpenAiCompatConfig::openai, |hosted| hosted.config),
                    };
                    Ok(Self::OpenAi(OpenAiCompatClient::from_env(config)?))
                }
            }
        }
    }

    #[must_use]
    pub const fn provider_kind(&self) -> ProviderKind {
        match self {
            Self::Anthropic(_) => ProviderKind::Anthropic,
            Self::Xai(_) => ProviderKind::Xai,
            Self::OpenAi(_) => ProviderKind::OpenAi,
        }
    }

    #[must_use]
    pub fn with_prompt_cache(self, prompt_cache: PromptCache) -> Self {
        match self {
            Self::Anthropic(client) => Self::Anthropic(client.with_prompt_cache(prompt_cache)),
            other => other,
        }
    }

    /// Names the conversation to providers that route requests by it.
    #[must_use]
    pub fn with_session_id(self, session_id: &str) -> Self {
        match self {
            Self::Xai(client) => Self::Xai(client.with_session_id(session_id)),
            Self::OpenAi(client) => Self::OpenAi(client.with_session_id(session_id)),
            Self::Anthropic(_) => self,
        }
    }

    #[must_use]
    pub fn prompt_cache_stats(&self) -> Option<PromptCacheStats> {
        match self {
            Self::Anthropic(client) => client.prompt_cache_stats(),
            Self::Xai(_) | Self::OpenAi(_) => None,
        }
    }

    #[must_use]
    pub fn take_last_prompt_cache_record(&self) -> Option<PromptCacheRecord> {
        match self {
            Self::Anthropic(client) => client.take_last_prompt_cache_record(),
            Self::Xai(_) | Self::OpenAi(_) => None,
        }
    }

    pub async fn send_message(
        &self,
        request: &MessageRequest,
    ) -> Result<MessageResponse, ApiError> {
        let response = match self {
            Self::Anthropic(client) => client.send_message(request).await,
            Self::Xai(client) | Self::OpenAi(client) => client.send_message(request).await,
        }?;
        crate::report_usage(&request.model, response.usage.token_usage());
        Ok(response)
    }

    pub async fn stream_message(
        &self,
        request: &MessageRequest,
    ) -> Result<MessageStream, ApiError> {
        let source = match self {
            Self::Anthropic(client) => client.stream_message(request).await.map(Source::Anthropic),
            Self::Xai(client) | Self::OpenAi(client) => client
                .stream_message(request)
                .await
                .map(Source::OpenAiCompat),
        }?;
        Ok(MessageStream {
            source,
            meter: Meter {
                model: request.model.clone(),
                usage: TokenUsage::default(),
            },
        })
    }
}

#[derive(Debug)]
enum Source {
    Anthropic(anthropic::MessageStream),
    OpenAiCompat(openai_compat::MessageStream),
}

/// A reply as it streams in.
#[derive(Debug)]
pub struct MessageStream {
    source: Source,
    meter: Meter,
}

impl MessageStream {
    #[must_use]
    pub fn request_id(&self) -> Option<&str> {
        match &self.source {
            Source::Anthropic(stream) => stream.request_id(),
            Source::OpenAiCompat(stream) => stream.request_id(),
        }
    }

    pub async fn next_event(&mut self) -> Result<Option<StreamEvent>, ApiError> {
        let event = match &mut self.source {
            Source::Anthropic(stream) => stream.next_event().await,
            Source::OpenAiCompat(stream) => stream.next_event().await,
        }?;
        match &event {
            Some(StreamEvent::MessageStart(start)) => self.meter.read(&start.message.usage),
            Some(StreamEvent::MessageDelta(delta)) => self.meter.read(&delta.usage),
            _ => {}
        }
        Ok(event)
    }
}

/// Counts a stream's tokens and reports them when it ends, also when the
/// reply is cut short.
#[derive(Debug)]
struct Meter {
    model: String,
    usage: TokenUsage,
}

impl Meter {
    /// Each event carries totals so far, some of them only part of the counts.
    fn read(&mut self, usage: &Usage) {
        let seen = &mut self.usage;
        seen.input_tokens = seen.input_tokens.max(usage.input_tokens);
        seen.output_tokens = seen.output_tokens.max(usage.output_tokens);
        seen.cache_creation_input_tokens = seen
            .cache_creation_input_tokens
            .max(usage.cache_creation_input_tokens);
        seen.cache_read_input_tokens = seen
            .cache_read_input_tokens
            .max(usage.cache_read_input_tokens);
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        crate::report_usage(&self.model, self.usage);
    }
}

pub use anthropic::{
    oauth_token_is_expired, resolve_saved_oauth_token, resolve_startup_auth_source, OAuthTokenSet,
};
#[must_use]
pub fn read_base_url() -> String {
    anthropic::read_base_url()
}

#[must_use]
pub fn read_xai_base_url() -> String {
    openai_compat::read_base_url(OpenAiCompatConfig::xai())
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, OnceLock};

    use super::ProviderClient;
    use crate::providers::{detect_provider_kind, resolve_model_alias, ProviderKind};

    /// Serializes every test in this module that mutates process-wide
    /// environment variables so concurrent test threads cannot observe
    /// each other's partially-applied state.
    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn resolves_existing_and_grok_aliases() {
        assert_eq!(resolve_model_alias("opus"), "claude-opus-5-5");
        assert_eq!(resolve_model_alias("sonnet"), "claude-sonnet-5-5");
        assert_eq!(resolve_model_alias("haiku"), "claude-haiku-5-5");
        assert_eq!(resolve_model_alias("grok"), "grok-3");
        assert_eq!(resolve_model_alias("grok-mini"), "grok-3-mini");
    }

    #[test]
    fn provider_detection_prefers_model_family() {
        assert_eq!(detect_provider_kind("grok-3"), ProviderKind::Xai);
        assert_eq!(
            detect_provider_kind("claude-sonnet-4-6"),
            ProviderKind::Anthropic
        );
    }

    /// Snapshot-restore guard for a single environment variable. Mirrors
    /// the pattern used in `providers/mod.rs` tests: captures the original
    /// value on construction, applies the override, and restores on drop so
    /// tests leave the process env untouched even when they panic.
    struct EnvVarGuard {
        key: &'static str,
        original: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: Option<&str>) -> Self {
            let original = std::env::var_os(key);
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.original.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn dashscope_model_uses_dashscope_config_not_openai() {
        // Regression: qwen-plus was being routed to OpenAiCompatConfig::openai()
        // which reads OPENAI_API_KEY and points at api.openai.com, when it should
        // use OpenAiCompatConfig::dashscope() which reads DASHSCOPE_API_KEY and
        // points at dashscope.aliyuncs.com.
        let _lock = env_lock();
        let _dashscope = EnvVarGuard::set("DASHSCOPE_API_KEY", Some("test-dashscope-key"));
        let _openai = EnvVarGuard::set("OPENAI_API_KEY", None);

        let client = ProviderClient::from_model("qwen-plus");

        // Must succeed (not fail with "missing OPENAI_API_KEY")
        assert!(
            client.is_ok(),
            "qwen-plus with DASHSCOPE_API_KEY set should build successfully, got: {:?}",
            client.err()
        );

        // Verify it's the OpenAi variant pointed at the DashScope base URL.
        match client.unwrap() {
            ProviderClient::OpenAi(openai_client) => {
                assert!(
                    openai_client.base_url().contains("dashscope.aliyuncs.com"),
                    "qwen-plus should route to DashScope base URL (contains 'dashscope.aliyuncs.com'), got: {}",
                    openai_client.base_url()
                );
            }
            other => panic!("Expected ProviderClient::OpenAi for qwen-plus, got: {other:?}"),
        }
    }

    #[test]
    fn local_openai_base_url_routes_authless_ollama_models() {
        let _lock = env_lock();
        let _base_url = EnvVarGuard::set("OPENAI_BASE_URL", Some("http://127.0.0.1:11434/v1"));
        let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", None);
        let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", Some("test-anthropic-key"));
        let _anthropic_token = EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", None);

        let client = ProviderClient::from_model("qwen2.5-coder:7b")
            .expect("local model should route to OpenAI-compatible client without auth");
        match client {
            ProviderClient::OpenAi(openai_client) => {
                assert_eq!(openai_client.base_url(), "http://127.0.0.1:11434/v1")
            }
            other => panic!("Expected ProviderClient::OpenAi for local model, got: {other:?}"),
        }
    }

    #[test]
    fn local_models_and_openai_models_use_separate_endpoints() {
        let _lock = env_lock();
        let _ollama = EnvVarGuard::set("OLLAMA_HOST", None);
        let _local_url = EnvVarGuard::set("CLAW_LOCAL_BASE_URL", Some("http://127.0.0.1:8080/v1"));
        let _local_key = EnvVarGuard::set("CLAW_LOCAL_API_KEY", None);
        let _base_url = EnvVarGuard::set("OPENAI_BASE_URL", None);
        let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", Some("sk-test-openai"));

        let base_url_of = |model: &str| match ProviderClient::from_model(model)
            .unwrap_or_else(|error| panic!("{model}: {error}"))
        {
            ProviderClient::OpenAi(client) => client.base_url().to_string(),
            other => panic!("Expected ProviderClient::OpenAi for {model}, got: {other:?}"),
        };
        assert_eq!(
            base_url_of("local/qwen3.6-35b-a3b"),
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(
            base_url_of("gpt-4.1"),
            crate::providers::openai_compat::DEFAULT_OPENAI_BASE_URL
        );

        // A remote CLAW_LOCAL_BASE_URL needs its own key, never OPENAI_API_KEY.
        let _remote = EnvVarGuard::set("CLAW_LOCAL_BASE_URL", Some("https://openrouter.ai/api/v1"));
        assert!(ProviderClient::from_model("local/meta-llama/llama-3.3-70b").is_err());
    }
}
