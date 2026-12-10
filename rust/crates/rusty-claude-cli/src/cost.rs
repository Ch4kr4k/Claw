//! What a session cost: the real price of its model, or why there is none.

use runtime::{format_usd, ModelPricing, TokenUsage};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Price {
    /// Runs on the user's own machine.
    Local,
    /// Included in the OpenCode Go subscription; what it would cost otherwise.
    Plan(Option<ModelPricing>),
    Tokens(ModelPricing),
    Unknown,
}

impl Price {
    pub(crate) fn of(model: &str) -> Self {
        if model.starts_with("local/") || model.starts_with("ollama/") {
            return Self::Local;
        }
        let price = api::model_price(model);
        if api::opencode::plan_pays(model) {
            return Self::Plan(price);
        }
        price
            .or_else(|| runtime::pricing_for_model(model))
            .map_or(Self::Unknown, Self::Tokens)
    }

    /// Dollars to pay for `usage`; `None` when the price is not known.
    pub(crate) fn dollars(self, usage: TokenUsage) -> Option<f64> {
        match self {
            Self::Local | Self::Plan(_) => Some(0.0),
            Self::Tokens(price) => Some(total(usage, price)),
            Self::Unknown => None,
        }
    }

    pub(crate) fn describe(self, usage: TokenUsage) -> String {
        match self {
            Self::Local => "free (local model)".to_string(),
            Self::Plan(Some(price)) if total(usage, price) > 0.0 => format!(
                "included in your OpenCode Go plan ({} at the list price)",
                format_usd(total(usage, price))
            ),
            Self::Plan(_) => "included in your OpenCode Go plan".to_string(),
            Self::Tokens(price) => format_usd(total(usage, price)),
            Self::Unknown => "unknown (no price known for this model)".to_string(),
        }
    }

    const fn source(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Plan(_) => "plan",
            Self::Tokens(_) => "list-price",
            Self::Unknown => "unknown",
        }
    }
}

/// The cost of `usage` in words. Without tokens there is nothing to look up.
pub(crate) fn describe(model: Option<&str>, usage: TokenUsage) -> String {
    if usage.total_tokens() == 0 {
        return format_usd(0.0);
    }
    model.map_or(Price::Unknown, Price::of).describe(usage)
}

fn total(usage: TokenUsage, price: ModelPricing) -> f64 {
    usage.estimate_cost_usd_with_pricing(price).total_cost_usd()
}

/// Adds the cost fields of the JSON reports to `report`; the amounts are
/// `null` when the price is not known.
pub(crate) fn add_json(report: &mut Value, model: Option<&str>, usage: TokenUsage) {
    let (dollars, source) = if usage.total_tokens() == 0 {
        (Some(0.0), "unused")
    } else {
        let price = model.map_or(Price::Unknown, Price::of);
        (price.dollars(usage), price.source())
    };
    report["estimated_cost_usd"] = json!(dollars.map(format_usd));
    report["estimated_cost_usd_num"] = json!(dollars);
    report["pricing"] = json!(source);
}

#[cfg(test)]
mod tests {
    use super::*;

    const USAGE: TokenUsage = TokenUsage {
        input_tokens: 1_000_000,
        output_tokens: 100_000,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 2_000_000,
    };
    const PRICE: ModelPricing = ModelPricing {
        input_cost_per_million: 3.0,
        output_cost_per_million: 15.0,
        cache_creation_cost_per_million: 3.0,
        cache_read_cost_per_million: 0.3,
    };

    #[test]
    fn only_what_is_paid_per_token_costs_money() {
        assert_eq!(Price::of("local/qwen4"), Price::Local);
        assert_eq!(Price::Local.describe(USAGE), "free (local model)");
        assert_eq!(Price::Tokens(PRICE).describe(USAGE), "$5.1000");
        assert_eq!(Price::Plan(Some(PRICE)).dollars(USAGE), Some(0.0));
        assert_eq!(
            Price::Plan(Some(PRICE)).describe(USAGE),
            "included in your OpenCode Go plan ($5.1000 at the list price)"
        );
    }

    #[test]
    fn an_unknown_price_is_not_made_up() {
        assert_eq!(Price::of("nobody/has-this-model"), Price::Unknown);
        let mut report = json!({});
        add_json(&mut report, Some("nobody/has-this-model"), USAGE);
        assert_eq!(
            report,
            json!({"estimated_cost_usd": null, "estimated_cost_usd_num": null, "pricing": "unknown"})
        );
        assert_eq!(describe(None, TokenUsage::default()), "$0.0000");
    }
}
