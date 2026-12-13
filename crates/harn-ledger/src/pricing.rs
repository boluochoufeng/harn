//! Pluggable per-model USD pricing schedules with cache-hit and cache-write rate support.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::LedgerError;
use crate::usage::UsageTotals;

/// Number of tokens in one pricing unit (1,000,000 tokens).
const TOKENS_PER_MILLION: f64 = 1_000_000.0;

#[derive(Deserialize)]
struct RawModelPricing {
    #[serde(rename = "input_usd_per_million")]
    input: f64,
    #[serde(default, rename = "cached_input_usd_per_million")]
    cached_input: Option<f64>,
    #[serde(default, rename = "cache_write_usd_per_million")]
    cache_write: Option<f64>,
    #[serde(rename = "output_usd_per_million")]
    output: f64,
}

/// Per-million-token USD pricing schedule for a model.
///
/// Rates are validated at both construction and deserialization to be finite and non-negative.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawModelPricing")]
pub struct ModelPricing {
    #[serde(rename = "input_usd_per_million")]
    input: f64,
    #[serde(rename = "cached_input_usd_per_million")]
    cached_input: Option<f64>,
    #[serde(rename = "cache_write_usd_per_million")]
    cache_write: Option<f64>,
    #[serde(rename = "output_usd_per_million")]
    output: f64,
}

impl TryFrom<RawModelPricing> for ModelPricing {
    type Error = LedgerError;

    fn try_from(raw: RawModelPricing) -> Result<Self, Self::Error> {
        Self::try_new(raw.input, raw.cached_input, raw.cache_write, raw.output)
    }
}

impl ModelPricing {
    /// Constructs a validated [`ModelPricing`] schedule.
    ///
    /// When `cached_input_usd_per_million` or `cache_write_usd_per_million` is `None`, those token
    /// categories fall back to `input_usd_per_million`.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::InvalidPricing`] if any rate is negative, `NaN`, or infinite.
    pub fn try_new(
        input_usd_per_million: f64,
        cached_input_usd_per_million: Option<f64>,
        cache_write_usd_per_million: Option<f64>,
        output_usd_per_million: f64,
    ) -> Result<Self, LedgerError> {
        validate_rate("<unnamed>", "input rate", input_usd_per_million)?;
        if let Some(rate) = cached_input_usd_per_million {
            validate_rate("<unnamed>", "cached input rate", rate)?;
        }
        if let Some(rate) = cache_write_usd_per_million {
            validate_rate("<unnamed>", "cache write rate", rate)?;
        }
        validate_rate("<unnamed>", "output rate", output_usd_per_million)?;
        Ok(Self {
            input: input_usd_per_million,
            cached_input: cached_input_usd_per_million,
            cache_write: cache_write_usd_per_million,
            output: output_usd_per_million,
        })
    }

    /// Returns the uncached input price in USD per 1M tokens.
    #[must_use]
    pub const fn input_usd_per_million(&self) -> f64 {
        self.input
    }

    /// Returns the cached-input (cache hit) price in USD per 1M tokens, if configured.
    #[must_use]
    pub const fn cached_input_usd_per_million(&self) -> Option<f64> {
        self.cached_input
    }

    /// Returns the cache-write price in USD per 1M tokens, if configured.
    #[must_use]
    pub const fn cache_write_usd_per_million(&self) -> Option<f64> {
        self.cache_write
    }

    /// Returns the output price in USD per 1M tokens (covering reasoning tokens as well).
    #[must_use]
    pub const fn output_usd_per_million(&self) -> f64 {
        self.output
    }

    /// Estimates USD cost for `usage`, accounting for cached-input and cache-write discounts.
    ///
    /// Returns `None` if `usage` reports non-zero `total_tokens` without directional input/output
    /// token counts (preventing misleading `$0.00` estimates on total-only driver reports).
    ///
    /// Treats `cached_input_tokens` and `cache_write_input_tokens` as subsets of `input_tokens`
    /// (clamped safely against underflow) and `reasoning_output_tokens` as a subset of
    /// `output_tokens` (matching Codex / `OpenAI` token accounting).
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "token counts in practical LLM usage are far below 2^53 where f64 loses integer precision"
    )]
    pub fn estimate_cost_usd(&self, usage: &UsageTotals) -> Option<f64> {
        if usage.has_unattributed_total() {
            return None;
        }

        let cached_read = usage.cached_input_tokens.min(usage.input_tokens);
        let after_read = usage.input_tokens.saturating_sub(cached_read);
        let cache_write = usage.cache_write_input_tokens;
        let uncached_input = after_read.saturating_sub(cache_write);
        let billed_output = usage.output_tokens.max(usage.reasoning_output_tokens);

        let cached_rate = self.cached_input.unwrap_or(self.input);
        let cache_write_rate = self.cache_write.unwrap_or(self.input);

        Some(
            ((uncached_input as f64) * self.input
                + (cached_read as f64) * cached_rate
                + (cache_write as f64) * cache_write_rate
                + (billed_output as f64) * self.output)
                / TOKENS_PER_MILLION,
        )
    }
}

fn validate_rate(model_id: &str, label: &'static str, rate: f64) -> Result<(), LedgerError> {
    if !rate.is_finite() || rate < 0.0 {
        return Err(LedgerError::InvalidPricing {
            model_id: model_id.to_owned(),
            reason: match label {
                "input rate" => "input USD rate must be finite and non-negative",
                "cached input rate" => "cached input USD rate must be finite and non-negative",
                "cache write rate" => "cache write USD rate must be finite and non-negative",
                _ => "output USD rate must be finite and non-negative",
            },
        });
    }
    Ok(())
}

#[derive(Deserialize)]
struct RawPricingTable {
    entries: BTreeMap<String, ModelPricing>,
}

/// Configurable lookup table mapping model identifiers to [`ModelPricing`] schedules.
///
/// Unknown models and unattributable total-only usage honestly evaluate to `None` rather than
/// fabricating `$0.00`. Deserialization validates all model keys and pricing entries.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawPricingTable")]
pub struct PricingTable {
    entries: BTreeMap<String, ModelPricing>,
}

impl TryFrom<RawPricingTable> for PricingTable {
    type Error = LedgerError;

    fn try_from(raw: RawPricingTable) -> Result<Self, Self::Error> {
        let mut table = Self::new();
        for (model_id, pricing) in raw.entries {
            table.insert(model_id, pricing)?;
        }
        Ok(table)
    }
}

impl PricingTable {
    /// Creates an empty [`PricingTable`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces pricing for `model_id`.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::InvalidPricing`] if `model_id` is empty or whitespace-only.
    pub fn insert(
        &mut self,
        model_id: impl Into<String>,
        pricing: ModelPricing,
    ) -> Result<Option<ModelPricing>, LedgerError> {
        let key = model_id.into();
        if key.trim().is_empty() {
            return Err(LedgerError::InvalidPricing {
                model_id: key,
                reason: "model identifier must not be empty",
            });
        }
        Ok(self.entries.insert(key, pricing))
    }

    /// Removes pricing for `model_id`, returning the previous schedule if present.
    pub fn remove(&mut self, model_id: &str) -> Option<ModelPricing> {
        self.entries.remove(model_id)
    }

    /// Looks up pricing for `model_id`, falling back to the bare slug of a valid
    /// `<provider>/<slug>` alias when no exact match exists.
    #[must_use]
    pub fn get(&self, model_id: &str) -> Option<&ModelPricing> {
        if let Some(exact) = self.entries.get(model_id) {
            return Some(exact);
        }
        let bare = strip_provider_prefix(model_id)?;
        self.entries.get(bare)
    }

    /// Estimates USD cost for `usage` under `model_id`, returning `None` when `model_id` has no
    /// configured pricing entry or when `usage` lacks directional token counts.
    #[must_use]
    pub fn estimate_cost_usd(&self, model_id: &str, usage: &UsageTotals) -> Option<f64> {
        self.get(model_id)
            .and_then(|pricing| pricing.estimate_cost_usd(usage))
    }

    /// Returns the number of configured model pricing entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no model pricing entries are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn strip_provider_prefix(model_id: &str) -> Option<&str> {
    let (provider, slug) = model_id.split_once('/')?;
    if provider.is_empty()
        || slug.is_empty()
        || slug.contains('/')
        || !provider
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return None;
    }
    Some(slug)
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ModelPricing>();
    assert_send_sync::<PricingTable>();
};
