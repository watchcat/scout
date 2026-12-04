//! One model at one provider.

use super::backend::{Backend, Rig};
use rig::client::CompletionClient;
use rig::providers::openai;
use serde::Deserialize;
use std::sync::Arc;

/// Something a role may need of a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Can {
    Tools,
    Images,
}

/// List prices, in USD per million tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub cached: f64,
    #[serde(default)]
    pub output: f64,
}

impl Price {
    /// What a call cost at list price. `cached` is the part of `input`
    /// the provider served from its cache; reasoning is already inside
    /// `output`, so a model that thinks pays for the thinking there.
    pub fn cost(&self, used: &rig::completion::Usage) -> f64 {
        let fresh = used.input_tokens.saturating_sub(used.cached_input_tokens);
        let cached = used.cached_input_tokens.min(used.input_tokens);
        (fresh as f64 * self.input + cached as f64 * self.cached + used.output_tokens as f64 * self.output) / 1_000_000.0
    }
}

/// One model at one provider, and how to reach it.
pub struct Target {
    /// The name the config file and the breaker know it by.
    pub name: String,
    /// The host it lives at, for the statistics.
    pub provider: String,
    pub model: String,
    pub can: Vec<Can>,
    pub price: Price,
    pub backend: Arc<dyn Backend>,
}

impl Target {
    /// A target that speaks OpenAI-shaped chat completions.
    pub fn chat(name: &str, base_url: &str, api_key: &str, model: &str, can: &[Can], price: Price) -> anyhow::Result<Self> {
        let client = openai::CompletionsClient::builder().api_key(api_key).base_url(base_url).build()?;
        Ok(Self {
            name: name.to_string(),
            provider: host_of(base_url),
            model: model.to_string(),
            can: can.to_vec(),
            price,
            backend: Arc::new(Rig(client.completion_model(model))),
        })
    }

    pub fn can(&self, what: Can) -> bool {
        self.can.contains(&what)
    }
}

fn host_of(base_url: &str) -> String {
    url::Url::parse(base_url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| base_url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_charges_cached_input_at_its_own_price_and_reasoning_inside_output() {
        let price = Price { input: 1.25, cached: 0.15, output: 4.25 };
        let mut used = rig::completion::Usage::new();
        used.input_tokens = 1_000_000;
        used.cached_input_tokens = 400_000;
        used.output_tokens = 100_000;
        used.reasoning_tokens = 60_000; // already inside output

        // 600k fresh at 1.25, 400k cached at 0.15, 100k out at 4.25.
        let expected = 0.6 * 1.25 + 0.4 * 0.15 + 0.1 * 4.25;
        assert!((price.cost(&used) - expected).abs() < 1e-9, "{}", price.cost(&used));
    }

    #[test]
    fn a_provider_reporting_more_cached_than_input_costs_nothing_negative() {
        let price = Price { input: 1.0, cached: 0.1, output: 1.0 };
        let mut used = rig::completion::Usage::new();
        used.input_tokens = 10;
        used.cached_input_tokens = 50;
        assert!(price.cost(&used) >= 0.0);
    }

    #[test]
    fn a_target_is_named_for_its_host() {
        let target = Target::chat("m3", "https://api.minimax.io/v1", "k", "minimax-m3", &[Can::Tools], Price::default()).unwrap();
        assert_eq!((target.name.as_str(), target.provider.as_str(), target.model.as_str()), ("m3", "api.minimax.io", "minimax-m3"));
        assert!(target.can(Can::Tools) && !target.can(Can::Images));
    }
}
