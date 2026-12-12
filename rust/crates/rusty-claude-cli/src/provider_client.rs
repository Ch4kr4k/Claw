//! The session's model client outside turns (turns run on the engine; see
//! `live_engine.rs`): it writes compaction summaries. Also builds the
//! provider client a session's turns use ([`turn_client`]).

#[allow(clippy::wildcard_imports)]
use crate::*;

/// The model client a session keeps for compaction summaries.
pub(crate) struct AnthropicRuntimeClient {
    pub(crate) runtime: tokio::runtime::Runtime,
    pub(crate) client: ApiProviderClient,
    pub(crate) model: String,
    pub(crate) emit_output: bool,
}

impl AnthropicRuntimeClient {
    pub(crate) fn new(
        session_id: &str,
        model: String,
        emit_output: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let client = turn_client(&model, session_id)?;
        Ok(Self {
            runtime: tokio::runtime::Runtime::new()?,
            client,
            model,
            emit_output,
        })
    }
}

impl ApiClient for AnthropicRuntimeClient {
    /// A compaction summary written by the model: the auxiliary model when
    /// one is set, else the session's own model, a local one included
    /// (`"localCompactionSummary": false` in settings.json turns that off).
    ///
    /// A local model used to keep the summary built from the messages,
    /// which lists the commands that ran but not what the model learned
    /// from them. Over a long task it re-derived facts after each
    /// compaction and got some wrong (a CTF solve stalled on `a+b-2(a&b)`
    /// read as `a+b` after it had once been noted as `a^b`); opencode,
    /// running the same model with model-written summaries, solved it.
    fn summarize(&mut self, system: &str, transcript: &str) -> Option<String> {
        let main_local = self.model.starts_with("local/");
        let local_writes = local_compaction_summary_enabled();
        if main_local && !local_writes && runtime::read_user_setting("auxiliaryModel").is_none() {
            return None;
        }
        let max_tokens = if main_local {
            LOCAL_SUMMARY_MAX_TOKENS
        } else {
            16_000
        };
        let max_tokens = max_tokens_for_model(&self.model).min(max_tokens);
        // The removed messages filled the window; with the summary request
        // around them they may no longer fit a local server's `-c`.
        let transcript = match known_context_window(&self.model).filter(|_| main_local) {
            Some(window) => fit_transcript(transcript, system, window, max_tokens),
            None => transcript.to_string(),
        };
        let request = MessageRequest {
            model: self.model.clone(),
            max_tokens,
            messages: vec![InputMessage::user_text(transcript)],
            system: Some(system.to_string()),
            stream: false,
            ..Default::default()
        };
        if self.emit_output {
            render::start_thinking("summarizing the conversation");
        }
        let fallback = (!main_local || local_writes).then_some((self.model.as_str(), &self.client));
        let text = side_task_text(&self.runtime, request, fallback);
        if self.emit_output {
            render::stop_thinking();
        }
        // A reply without a section heading is not a summary (a small model
        // may go on with the task instead); the one built from the messages
        // is better than that.
        text.ok().filter(|text| text.contains("## "))
    }
}

/// The longest summary asked of a local model: the template filled in for a
/// long task is 2-4k tokens, and every token is generated slowly.
const LOCAL_SUMMARY_MAX_TOKENS: u32 = 6_000;

/// Whether a local main model writes its own compaction summaries
/// (`localCompactionSummary` in `~/.claw/settings.json`, default on).
fn local_compaction_summary_enabled() -> bool {
    runtime::read_user_setting_value("localCompactionSummary")
        .and_then(|value| value.as_bool())
        .unwrap_or(true)
}

/// `transcript` cut to fit a `window`-token context with `system` and a
/// `max_tokens` reply. The earlier summary at its head and the newest
/// messages are kept; the oldest messages after the summary go first.
/// Counts about 3 characters per token, on the safe side for code and logs.
fn fit_transcript(transcript: &str, system: &str, window: u32, max_tokens: u32) -> String {
    const CHARS_PER_TOKEN: usize = 3;
    const MARGIN_TOKENS: usize = 1_024;
    let budget_tokens = (window as usize)
        .saturating_sub(max_tokens as usize)
        .saturating_sub(system.chars().count() / CHARS_PER_TOKEN)
        .saturating_sub(MARGIN_TOKENS);
    let budget = budget_tokens * CHARS_PER_TOKEN;
    let total = transcript.chars().count();
    if total <= budget {
        return transcript.to_string();
    }
    const MESSAGES_START: &str = "\n\nMessages since then:\n\n";
    let head_chars = transcript.find(MESSAGES_START).map_or(0, |at| {
        transcript[..at + MESSAGES_START.len()].chars().count()
    });
    let note = "[… the oldest of these messages were left out to fit the context window …]\n\n";
    // An earlier summary larger than the budget keeps only its own start.
    let head_chars = head_chars.min(budget / 2);
    let tail_chars = budget.saturating_sub(head_chars + note.len());
    let head = transcript.chars().take(head_chars).collect::<String>();
    let tail = transcript
        .chars()
        .skip(total.saturating_sub(tail_chars))
        .collect::<String>();
    format!("{head}{note}{tail}")
}

/// The provider client for a session's turns on `model`: Anthropic with
/// claw's base URL and a session-scoped prompt cache, the OpenAI-compatible
/// backends from their env; with a fallback configured, a failing provider
/// is given up on quickly instead of retried for minutes.
pub(crate) fn turn_client(
    model: &str,
    session_id: &str,
) -> Result<ApiProviderClient, Box<dyn std::error::Error>> {
    let resolved_model = api::resolve_model_alias(model);
    let client = match detect_provider_kind(&resolved_model) {
        ProviderKind::Anthropic => {
            let auth = resolve_cli_auth_source()?;
            let inner = AnthropicClient::from_auth(auth)
                .with_base_url(api::read_base_url())
                .with_prompt_cache(PromptCache::new(session_id));
            ApiProviderClient::Anthropic(inner)
        }
        ProviderKind::Xai | ProviderKind::OpenAi => {
            // The api crate's `ProviderClient::from_model_with_anthropic_auth`
            // with `None` for the anthropic auth routes via
            // `detect_provider_kind` and builds an
            // `OpenAiCompatClient::from_env` with the matching
            // `OpenAiCompatConfig` (openai / xai / dashscope).
            // That reads the correct API-key env var and BASE_URL
            // override internally, so this one call covers OpenAI,
            // OpenRouter, xAI, DashScope, Ollama, and any other
            // OpenAI-compat endpoint users configure via
            // `OPENAI_BASE_URL` / `XAI_BASE_URL` / `DASHSCOPE_BASE_URL`.
            ApiProviderClient::from_model_with_anthropic_auth(&resolved_model, None)?
                .with_session_id(session_id)
        }
    };
    // With a fallback model, a failing provider is not retried for
    // minutes (8 tries, up to 128s apart): two quick tries, then the
    // fallback takes over.
    let client = if fallback_models_for(&resolved_model).is_empty() {
        client
    } else {
        client.with_retry_policy(2, Duration::from_secs(1), Duration::from_secs(4))
    };
    Ok(client)
}

#[cfg(test)]
mod summary_tests {
    use super::fit_transcript;

    #[test]
    fn a_transcript_that_fits_is_unchanged() {
        assert_eq!(fit_transcript("short", "system", 32_768, 4_000), "short");
    }

    #[test]
    fn an_oversized_transcript_keeps_the_earlier_summary_and_newest_messages() {
        let transcript = format!(
            "Summary of the conversation before these messages:\nFINDINGS\n\nMessages since then:\n\n{}NEWEST\n\nWrite the summary now.",
            "old message\n\n".repeat(20_000)
        );
        let fitted = fit_transcript(&transcript, "system", 16_384, 4_000);
        assert!(fitted.chars().count() < transcript.chars().count());
        assert!(fitted.chars().count() <= (16_384 - 4_000 - 1_024) * 3);
        assert!(fitted.starts_with("Summary of the conversation before these messages:\nFINDINGS"));
        assert!(fitted.contains("were left out to fit the context window"));
        assert!(fitted.ends_with("NEWEST\n\nWrite the summary now."));
    }
}
