//! `Agent` sub-agents on the engine.
//!
//! The `tools` crate owns sub-agents (manifests, background jobs,
//! `SendMessage` resumes) and runs each turn through a
//! [`tools::SubagentRunner`] when one is installed. [`runner`] is that
//! runner: each turn runs on its own engine, so a sub-agent gets the same
//! asynchronous tools, parallel batches and child threads as the main
//! conversation, limited to the agent's tools.

use std::sync::Arc;

use runtime::Session;
use tools::{GlobalToolRegistry, SubagentRunner, SubagentTurn};

use crate::engine::{Engine, EngineConfig, TurnControl};
use crate::provider::ClawModelProvider;

/// Builds the provider for a sub-agent's model; the second argument is the
/// agent's id (its session, for a prompt cache).
pub type ProviderFactory =
    Arc<dyn Fn(&str, &str) -> Result<ClawModelProvider, String> + Send + Sync>;

/// The context size, in tokens, at which a sub-agent on this model pauses to
/// compact its session (the main turn's threshold); `None` never does.
pub type CompactAt = Arc<dyn Fn(&str) -> Option<u64> + Send + Sync>;

/// Compactions one sub-agent turn may go through. Each needs the run before
/// it to have made progress; past this the next full context ends the turn.
const MAX_COMPACTIONS: usize = 8;

/// The runner the CLI installs with [`tools::set_subagent_runner`]: the
/// agent's model through `provider` (claw's client, thinking budget and
/// fallback chain), the built-in tools, and the sub-agent permission policy
/// (no one to ask, so calls needing approval are denied). A turn whose
/// context reaches `compact_at` pauses, compacts the agent's session and
/// goes on, as the main conversation does.
#[must_use]
pub fn runner(provider: ProviderFactory, compact_at: CompactAt) -> SubagentRunner {
    Arc::new(move |turn: SubagentTurn| {
        let threshold = compact_at(&turn.model);
        let system_prompt = turn.system_prompt.join("\n\n");
        let model = turn.model.clone();
        let agent_id = turn.agent_id.clone();
        let mut make = || {
            let provider = provider(&model, &agent_id)?;
            Ok(EngineConfig::for_provider(
                provider,
                system_prompt.clone(),
                GlobalToolRegistry::builtin(),
                tools::subagent_permission_policy(),
            ))
        };
        run_turn_with(&mut make, threshold, turn)
    })
}

/// One sub-agent turn on `config`: only the agent's tools are offered and
/// run, and the turn stops after `max_iterations` model replies.
pub fn run_turn(config: EngineConfig, turn: SubagentTurn) -> (Result<String, String>, Session) {
    let mut config = Some(config);
    let mut make = || {
        config
            .take()
            .ok_or_else(|| "sub-agent config used twice".to_string())
    };
    run_turn_with(&mut make, None, turn)
}

/// [`run_turn`] with a new config from `make` for each run: when the
/// context reaches `compact_at`, the run pauses, the agent's session is
/// compacted and a run with the rest of the reply budget goes on.
pub fn run_turn_with(
    make: &mut dyn FnMut() -> Result<EngineConfig, String>,
    compact_at: Option<u64>,
    turn: SubagentTurn,
) -> (Result<String, String>, Session) {
    let SubagentTurn {
        agent_id,
        allowed_tools,
        max_iterations,
        mut session,
        prompt,
        ..
    } = turn;
    let abort = runtime::current_turn_abort();
    let mut replies_left = max_iterations;
    let mut compactions = 0;
    let mut input = prompt.clone();
    loop {
        let mut config = match make() {
            Ok(config) => config,
            Err(error) => return (Err(error), session),
        };
        config.allowed_tools = Some(allowed_tools.clone());
        if config.executor.is_none() {
            let allowed = allowed_tools.clone();
            config.executor = Some(Arc::new(move |name: &str, input: &serde_json::Value| {
                tools::run_subagent_tool(&allowed, name, input)
            }));
        }
        config.max_completions = Some(replies_left);
        config.compact_at = compact_at.filter(|_| compactions < MAX_COMPACTIONS);
        let control = TurnControl {
            // Esc on the parent's turn stops the sub-agent too.
            abort: abort.clone(),
            // A resumed agent keeps its system prompt, and a prompt cache.
            thread_id: Some(agent_id.clone()),
            ..TurnControl::default()
        };
        let result =
            Engine::new(config).run_turn_blocking(&session.messages, &input, control, |_| {});
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => return (Err(error.to_string()), session),
        };
        for message in outcome.messages {
            if let Err(error) = session.push_message(message) {
                return (Err(error.to_string()), session);
            }
        }
        if outcome.interrupted
            && abort
                .as_ref()
                .is_some_and(runtime::HookAbortSignal::is_aborted)
        {
            return (Err("sub-agent stopped by the user".to_string()), session);
        }
        if let (Some(tokens), Some(threshold)) = (outcome.context_full, compact_at) {
            replies_left = replies_left.saturating_sub(outcome.summary.completions);
            if replies_left > 0 {
                let compacted = runtime::auto_compact_session(
                    &mut session,
                    &prompt,
                    u32::try_from(tokens).unwrap_or(u32::MAX),
                    u32::try_from(threshold).unwrap_or(u32::MAX),
                    &mut |_, _| None,
                );
                // Nothing left to compact: run on without pausing again.
                compactions = if compacted.is_some() {
                    compactions + 1
                } else {
                    MAX_COMPACTIONS
                };
                input = runtime::turn_guards::COMPACTED_CONTINUE_PROMPT.to_string();
                continue;
            }
        }
        if outcome.interrupted || outcome.context_full.is_some() {
            return (
                Err(format!(
                    "sub-agent stopped after {max_iterations} model replies without finishing"
                )),
                session,
            );
        }
        return (Ok(outcome.summary.final_text), session);
    }
}
