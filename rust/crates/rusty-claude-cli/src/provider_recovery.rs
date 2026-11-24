//! What the engine's provider asks the CLI when a request fails in a way a
//! changed request gets around (see `claw_engine::ClawModelProvider`):
//!
//! - a 402 naming the reply size the account can afford: the request goes
//!   again with that budget, and later turns keep it;
//! - a model that takes no images (or refused one): each image becomes
//!   text, what the `visionModel` setting's model says it shows, or a note.

use std::sync::Arc;
use std::time::Duration;

use api::{ImageSource, InputContentBlock, InputMessage, MessageRequest, OutputContentBlock};

#[allow(clippy::wildcard_imports)]
use crate::*;

/// What `visionModel` said about each image (by a hash of its data), so an
/// image that stays in the conversation is described once, not per request.
static IMAGE_DESCRIPTIONS: Mutex<std::collections::BTreeMap<u64, String>> =
    Mutex::new(std::collections::BTreeMap::new());

/// The engine provider's hook for 402s; see [`note_affordable_reply_budget`].
pub(crate) fn affordable_budget() -> claw_engine::AffordableBudget {
    Arc::new(|model: &str, error: &str| {
        note_affordable_reply_budget(model, error).then(|| reply_budget(model))
    })
}

/// The engine provider's hooks for images; see the module docs.
pub(crate) fn image_text() -> claw_engine::ImageText {
    claw_engine::ImageText {
        accepts: Arc::new(sends_images),
        refused: Arc::new(|model: &str, error: &str| {
            let refused = is_image_refusal(error);
            if refused {
                note_no_images(model);
            }
            refused
        }),
        convert: Arc::new(images_as_text),
    }
}

/// Records the reply budget a 402 says the account can afford, so the
/// request can be sent again within it. A 64k budget on an OpenRouter key
/// with little credit failed outright, and the turn went to the fallback
/// model for ten minutes. `false` when `error` is not such a 402 or the
/// amount is too small to be worth a reply.
pub(crate) fn note_affordable_reply_budget(model: &str, error: &str) -> bool {
    const MIN_USEFUL: u32 = 2_048;
    let Some((_, rest)) = error.split_once("can only afford") else {
        return false;
    };
    let digits = rest
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    let Ok(affordable) = digits.parse::<u32>() else {
        return false;
    };
    // A little under, as the price of the prompt moves with every step.
    let affordable = affordable.saturating_mul(9) / 10;
    if affordable < MIN_USEFUL || affordable >= reply_budget(model) {
        return false;
    }
    AFFORDABLE_REPLY_BUDGETS
        .lock()
        .map(|mut budgets| {
            budgets.insert(model.to_string(), affordable);
        })
        .is_ok()
}

fn note_no_images(model: &str) {
    if let Ok(mut models) = NO_IMAGE_MODELS.lock() {
        models.insert(model.to_string());
    }
}

/// An error saying the model or server takes no images (OpenRouter's 404,
/// llama-server without a vision projector, OpenAI-style 400s).
pub(crate) fn is_image_refusal(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "support image input",
        "image input is not supported",
        "does not support image",
        "images are not supported",
        "image_url is not supported",
        "mmproj",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Replaces the images in `messages` with text for `model`, which takes
/// none: what `visionModel` says each shows, or a note that it was left
/// out. Blocking (it may ask the vision model).
pub(crate) fn images_as_text(model: &str, messages: &mut [InputMessage]) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok();
    for message in messages.iter_mut() {
        for block in &mut message.content {
            let InputContentBlock::Image { source } = block else {
                continue;
            };
            let description = runtime
                .as_ref()
                .and_then(|runtime| describe_image(runtime, source));
            *block = InputContentBlock::Text {
                text: image_note(model, description.as_deref()),
            };
        }
    }
}

fn image_note(model: &str, description: Option<&str>) -> String {
    match description {
        Some(description) => format!(
            "[An image was attached here; {model} takes no images, so this is a description \
             of it by another model:]\n{description}"
        ),
        None => format!(
            "[An image was attached here, but {model} takes no images, so it was left out. \
             Work from the text of the tool result; claw can describe images when \
             `visionModel` is set in settings to a model that reads them.]"
        ),
    }
}

/// What the `visionModel` setting's model says the image shows; `None`
/// when no vision model is set or it fails.
fn describe_image(runtime: &tokio::runtime::Runtime, source: &ImageSource) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.data.hash(&mut hasher);
    let key = hasher.finish();
    if let Some(known) = IMAGE_DESCRIPTIONS
        .lock()
        .ok()
        .and_then(|known| known.get(&key).cloned())
    {
        return Some(known);
    }
    let vision_model = runtime::read_user_setting("visionModel")
        .map(|model| resolve_model_alias_with_config(model.trim()))
        .filter(|model| !model.is_empty())?;
    runtime::model_server::ensure_for_model(&vision_model);
    let client = ApiProviderClient::from_model_with_anthropic_auth(&vision_model, None).ok()?;
    let request = MessageRequest {
        model: vision_model.clone(),
        max_tokens: max_tokens_for_model(&vision_model).min(2_000),
        messages: vec![InputMessage {
            role: "user".to_string(),
            content: vec![
                InputContentBlock::Text {
                    text: "Describe this image for an assistant that cannot see it: what it \
                           shows, any text in it word for word, and the layout (what is where). \
                           Be concrete and complete; no preamble."
                        .to_string(),
                },
                InputContentBlock::Image {
                    source: source.clone(),
                },
            ],
        }],
        stream: false,
        ..Default::default()
    };
    let response = runtime
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(120), client.send_message(&request)).await
        })
        .ok()?
        .ok()?;
    let text = response
        .content
        .into_iter()
        .filter_map(|block| match block {
            OutputContentBlock::Text { text } => Some(text),
            _ => None,
        })
        .collect::<String>()
        .trim()
        .to_string();
    if text.is_empty() {
        return None;
    }
    if let Ok(mut known) = IMAGE_DESCRIPTIONS.lock() {
        known.insert(key, text.clone());
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_402_naming_an_affordable_budget_lowers_it() {
        let model = "openrouter/test-affordable-model";
        let full = reply_budget(model);
        assert!(!note_affordable_reply_budget(model, "500 internal error"));
        let error = format!(
            "402: requires more credits, or fewer max_tokens. You requested up to {full} tokens, but can only afford {}",
            full / 2
        );
        assert!(note_affordable_reply_budget(model, &error));
        assert_eq!(reply_budget(model), (full / 2) * 9 / 10);
    }

    #[test]
    fn a_402_with_too_little_credit_is_not_retried() {
        assert!(!note_affordable_reply_budget(
            "openrouter/test-poor-model",
            "can only afford 100"
        ));
    }

    #[test]
    fn image_refusals_are_recognized() {
        assert!(is_image_refusal(
            "404 No endpoints found that support image input"
        ));
        assert!(is_image_refusal(
            "image input is not supported - hint: you may need to provide the mmproj"
        ));
        assert!(!is_image_refusal("429 rate limited"));
    }

    #[test]
    fn images_become_a_note_without_a_vision_model() {
        assert!(image_note("local/x", None).contains("visionModel"));
        assert!(image_note("local/x", Some("a cat")).ends_with("a cat"));
    }
}
