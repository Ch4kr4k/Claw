//! Model lists and pickers, fallbacks, and the model/permissions/cost/compact reports.

#[allow(clippy::wildcard_imports)]
use super::*;

/// Hidden argument for [`print_model_list`].
pub(crate) const LIST_MODELS_ARG: &str = "__list-models";

/// Prints the `/model` rows for claw desktop as JSON lines
/// (`{"model": …, "notes": …}`), starting from the configured default.
pub(crate) fn print_model_list() {
    let current = config_model_for_current_dir()
        .map(|model| resolve_model_alias_with_config(&model))
        .unwrap_or_default();
    let aliases = env::current_dir()
        .ok()
        .and_then(|cwd| ConfigLoader::default_for(&cwd).load().ok())
        .map(|config| config.aliases().clone())
        .unwrap_or_default();
    let providers = cached_available_models();
    for (model, notes) in model_picker_options(&current, &aliases, &providers) {
        if model.is_empty() {
            continue;
        }
        println!(
            "{}",
            serde_json::json!({"model": model, "notes": notes.join(" · ")})
        );
    }
}

/// Saves `choice` (a model or alias, or "off") as the fallback model and
/// returns the report. Shared by the terminal and claw desktop.
pub(crate) fn apply_fallback_setting(choice: &str) -> Result<String, Box<dyn std::error::Error>> {
    let current = fallback_models_for("").into_iter().next();
    let choice = choice.trim();
    let off = matches!(choice, "off" | "none" | "");
    let fallback = (!off).then(|| resolve_model_alias_with_config(choice));
    if let Some(model) = &fallback {
        // A name that is neither provider/model, a Claude model nor an alias
        // (e.g. a removed alias) would only fail later, when it is needed.
        if !(model.contains('/') || model.starts_with("claude") || is_bare_provider_model(model)) {
            return Err(format!(
                "unknown model '{model}': use provider/model (e.g. local/qwen36-35b-a3b) or an alias from settings"
            )
            .into());
        }
    }
    let mut config = runtime::read_user_setting_value("providerFallbacks")
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    config["fallbacks"] = serde_json::json!(fallback.iter().collect::<Vec<_>>());
    setup_wizard::save_settings_value("providerFallbacks", config)?;
    // A switch made for the old setting no longer applies.
    *FALLBACK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    Ok(match fallback {
        Some(model) => {
            let note = if model.starts_with("local/") {
                " (its model server starts when it is needed)"
            } else {
                ""
            };
            format!(
                "Fallback\n  Previous         {}\n  Current          {model}{note}\n  Saved to         ~/.claw/settings.json",
                current.as_deref().unwrap_or("off")
            )
        }
        None => "Fallback\n  Current          off (failures are reported, no switch)".to_string(),
    })
}

/// `/fallback` without a model: "off" and every model `/model` offers, the
/// current fallback first. `None` when dismissed.
pub(crate) fn pick_fallback_model(
    current: Option<&str>,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let _ = runtime::turn_keys::screen::write_pane(b"\r  Fetching models \xe2\x80\xa6");
    let providers = cached_available_models();
    let _ = runtime::turn_keys::screen::write_pane(b"\r\x1b[2K");
    let aliases = env::current_dir()
        .ok()
        .and_then(|cwd| ConfigLoader::default_for(&cwd).load().ok())
        .map(|config| config.aliases().clone())
        .unwrap_or_default();
    let mut rows = model_picker_options(current.unwrap_or(""), &aliases, &providers)
        .into_iter()
        .filter(|(model, _)| !model.is_empty())
        .map(|(model, notes)| {
            let notes = notes
                .into_iter()
                .map(|note| {
                    if note == "current" {
                        "current fallback".to_string()
                    } else {
                        note
                    }
                })
                .collect::<Vec<_>>();
            (model, Some(notes.join(" · ")))
        })
        .collect::<Vec<_>>();
    rows.insert(
        usize::from(current.is_some()),
        (
            "off".to_string(),
            Some("no fallback: failures are reported".to_string()),
        ),
    );
    Ok(
        match ask::pick_filtered("Fallback model (type to filter)", &rows, 0)? {
            ask::Pick::Index(index) => Some(rows[index].0.clone()),
            ask::Pick::Typed(text) => Some(text),
            ask::Pick::Cancelled => None,
        },
    )
}

/// `/model` without a name: a filterable list of the current model, the
/// configured aliases and the models of every provider claw can reach
/// ([`setup_wizard::available_models`]). `None` when cancelled.
pub(crate) fn pick_model(current: &str) -> Result<Option<String>, Box<dyn std::error::Error>> {
    // Shown in the input pane (not the conversation) while the lists load.
    let _ = runtime::turn_keys::screen::write_pane(b"\r  Fetching models \xe2\x80\xa6");
    let providers = cached_available_models();
    let _ = runtime::turn_keys::screen::write_pane(b"\r\x1b[2K");
    let aliases = env::current_dir()
        .ok()
        .and_then(|cwd| ConfigLoader::default_for(&cwd).load().ok())
        .map(|config| config.aliases().clone())
        .unwrap_or_default();
    let options = model_picker_options(current, &aliases, &providers);
    let labels = options
        .iter()
        .map(|(label, notes)| (label.clone(), Some(notes.join(" · "))))
        .collect::<Vec<_>>();
    Ok(
        match ask::pick_filtered("Switch model (type to filter)", &labels, 0)? {
            ask::Pick::Index(index) => Some(labels[index].0.clone()),
            ask::Pick::Typed(text) => Some(text),
            ask::Pick::Cancelled => None,
        },
    )
}

type CachedModels = Option<(Instant, Vec<(&'static str, Vec<String>)>)>;
static AVAILABLE_MODELS: Mutex<CachedModels> = Mutex::new(None);

/// Fetches the model lists again next time: the sign-ins changed.
pub(crate) fn forget_available_models() {
    *AVAILABLE_MODELS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// The provider model lists, fetched once per 10 minutes.
pub(crate) fn cached_available_models() -> Vec<(&'static str, Vec<String>)> {
    let mut cache = AVAILABLE_MODELS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, models)) = cache.as_ref() {
        if at.elapsed() < Duration::from_secs(600) {
            return models.clone();
        }
    }
    let models = setup_wizard::available_models();
    *cache = Some((Instant::now(), models.clone()));
    models
}

/// The `/model` picker's rows, as (model, notes): the current model first,
/// then the aliases' models, then every provider's; each model once, with
/// what is known about it (alias names, provider, context size, free).
pub(crate) fn model_picker_options(
    current: &str,
    aliases: &std::collections::BTreeMap<String, String>,
    providers: &[(&str, Vec<String>)],
) -> Vec<(String, Vec<String>)> {
    let mut rows: Vec<(String, Vec<String>)> = Vec::new();
    let mut add = |model: &str, note: Option<String>| {
        let index = rows
            .iter()
            .position(|(known, _)| known == model)
            .unwrap_or_else(|| {
                rows.push((model.to_string(), Vec::new()));
                rows.len() - 1
            });
        if let Some(note) = note {
            rows[index].1.push(note);
        }
    };
    add(current, Some("current".to_string()));
    for (alias, model) in aliases {
        add(resolve_model_alias(model), Some(format!("alias {alias}")));
    }
    for (label, models) in providers {
        for model in models {
            add(model, Some((*label).to_string()));
        }
    }
    for (model, notes) in &mut rows {
        if model.starts_with("local/") {
            continue;
        }
        if let Some(window) = known_context_window(model) {
            notes.push(format!("{}k context", window / 1000));
        }
        // The catalog's price is what the balance would pay.
        if notes.iter().any(|note| note == setup_wizard::OPENCODE_GO) {
            continue;
        }
        match api::hosted_model_cost(model) {
            _ if model.ends_with(":free") => notes.push("free".to_string()),
            Some((input, output)) if input == 0.0 && output == 0.0 => {
                notes.push("free".to_string());
            }
            Some((input, output)) => notes.push(format!("paid ${input}/${output} per M tokens")),
            None => {}
        }
    }
    rows
}

pub(crate) fn format_model_report(model: &str, message_count: usize, turns: u32) -> String {
    format!(
        "Model
  Current model    {model}
  Session messages {message_count}
  Session turns    {turns}

Usage
  Inspect current model with /model
  Switch models with /model <name>"
    )
}

pub(crate) fn format_model_switch_report(
    previous: &str,
    next: &str,
    message_count: usize,
) -> String {
    format!(
        "Model updated
  Previous         {previous}
  Current          {next}
  Preserved msgs   {message_count}"
    )
}

pub(crate) fn format_permissions_report(mode: &str) -> String {
    let modes = [
        ("read-only", "Read/search tools only", mode == "read-only"),
        (
            "workspace-write",
            "Edit files inside the workspace",
            mode == "workspace-write",
        ),
        (
            "danger-full-access",
            "Unrestricted tool access",
            mode == "danger-full-access",
        ),
    ]
    .into_iter()
    .map(|(name, description, is_current)| {
        let marker = if is_current {
            "● current"
        } else {
            "○ available"
        };
        format!("  {name:<18} {marker:<11} {description}")
    })
    .collect::<Vec<_>>()
    .join(
        "
",
    );

    format!(
        "Permissions
  Active mode      {mode}
  Mode status      live session default

Modes
{modes}

Usage
  Inspect current mode with /permissions
  Switch modes with /permissions <mode>"
    )
}

pub(crate) fn format_permissions_switch_report(previous: &str, next: &str) -> String {
    format!(
        "Permissions updated
  Result           mode switched
  Previous mode    {previous}
  Active mode      {next}
  Applies to       subsequent tool calls
  Usage            /permissions to inspect current mode"
    )
}

pub(crate) fn format_cost_report(usage: TokenUsage) -> String {
    let estimated_cost = usage.estimate_cost_usd();
    format!(
        "Cost
  Input tokens     {}
  Output tokens    {}
  Cache create     {}
  Cache read       {}
  Total tokens     {}
  Estimated cost   {}",
        usage.input_tokens,
        usage.output_tokens,
        usage.cache_creation_input_tokens,
        usage.cache_read_input_tokens,
        usage.total_tokens(),
        format_usd(estimated_cost.total_cost_usd()),
    )
}

pub(crate) fn format_resume_report(session_path: &str, message_count: usize, turns: u32) -> String {
    format!(
        "Session resumed
  Session file     {session_path}
  Messages         {message_count}
  Turns            {turns}"
    )
}

pub(crate) fn render_resume_usage() -> String {
    format!(
        "Resume
  Usage            /resume <session-path|session-id|{LATEST_SESSION_REFERENCE}>
  Auto-save        .claw/sessions/<workspace-fingerprint>/<session-id>.{PRIMARY_SESSION_EXTENSION}
  Tip              use /session list to inspect saved sessions"
    )
}

pub(crate) fn format_compact_report(
    removed: usize,
    resulting_messages: usize,
    skipped: bool,
) -> String {
    if skipped {
        format!(
            "Compact
  Result           skipped
  Reason           session below compaction threshold
  Messages kept    {resulting_messages}"
        )
    } else {
        format!(
            "Compact
  Result           compacted
  Messages removed {removed}
  Messages kept    {resulting_messages}"
        )
    }
}

pub(crate) fn format_auto_compaction_notice(removed: usize) -> String {
    format!("[auto-compacted: removed {removed} messages]")
}

/// The notice for an automatic compaction: messages summarized away, or
/// only old tool output cleared.
pub(crate) fn auto_compaction_notice(event: &runtime::AutoCompactionEvent) -> String {
    if event.removed_message_count == 0 {
        format!(
            "[auto-compacted: cleared {} old tool results, no messages removed]",
            event.pruned_tool_results
        )
    } else {
        format_auto_compaction_notice(event.removed_message_count)
    }
}
