use std::collections::HashMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::model::Usage;

pub static EMBEDDED_PRICES_JSON: &str = include_str!("prices.json");

pub static EMBEDDED_TABLE: LazyLock<PriceTable> = LazyLock::new(|| {
    PriceTable::from_json(EMBEDDED_PRICES_JSON).expect("embedded prices.json is valid")
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LongContextTier {
    pub above_prompt_tokens: u64,
    pub input: f64,
    pub output: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_read: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPriceEntry {
    pub effective_date: String,
    pub input: f64,
    pub output: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_read: f64,
    #[serde(default)]
    pub long_context: Option<LongContextTier>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceTable {
    pub models: HashMap<String, Vec<ModelPriceEntry>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CostSummary {
    Known(f64),
    Partial(f64),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RequestCost {
    Exact(f64),
    AtLeast(f64),
    Unknown,
}

impl RequestCost {
    #[must_use]
    pub const fn amount(self) -> Option<f64> {
        match self {
            Self::Exact(val) | Self::AtLeast(val) => Some(val),
            Self::Unknown => None,
        }
    }
}

impl CostSummary {
    #[must_use]
    pub fn format_tray(&self) -> String {
        match self {
            CostSummary::Known(val) => format_cost_amount(*val),
            CostSummary::Partial(val) => format!("≥ {}", format_cost_amount(*val)),
            CostSummary::Unknown => "?".to_string(),
        }
    }

    #[must_use]
    pub fn known_amount(&self) -> Option<f64> {
        match self {
            CostSummary::Known(val) | CostSummary::Partial(val) => Some(*val),
            CostSummary::Unknown => None,
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn format_cost_amount(val: f64) -> String {
    let rounded = (val.max(0.0) * 100.0).round() / 100.0;
    let int_part = rounded.trunc() as u64;
    let frac_part = ((rounded - rounded.trunc()) * 100.0).round() as u64;
    let int_str = int_part.to_string();
    let mut with_commas = String::with_capacity(int_str.len() + int_str.len() / 3 + 4);
    for (i, c) in int_str.chars().enumerate() {
        if i > 0 && (int_str.len() - i).is_multiple_of(3) {
            with_commas.push(',');
        }
        with_commas.push(c);
    }
    format!("${with_commas}.{frac_part:02}")
}

impl PriceTable {
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[must_use]
    pub fn embedded() -> &'static Self {
        &EMBEDDED_TABLE
    }

    #[must_use]
    pub fn find_pricing(&self, model: &str, request_date: &str) -> Option<&ModelPriceEntry> {
        let entries = if let Some(found) = self.models.get(model) {
            found
        } else {
            let normalized = normalize_model_name(model);
            self.models.get(&normalized)?
        };

        if entries.is_empty() {
            return None;
        }

        entries
            .iter()
            .rev()
            .filter(|e| e.effective_date.as_str() <= request_date)
            .max_by_key(|e| e.effective_date.as_str())
            .or_else(|| entries.iter().min_by_key(|e| e.effective_date.as_str()))
    }

    #[must_use]
    pub fn is_long_context(&self, model: &str, request_date: &str, usage: &Usage) -> bool {
        let Some(pricing) = self.find_pricing(model, request_date) else {
            return false;
        };
        let Some(long_tier) = &pricing.long_context else {
            return false;
        };
        let prompt_tokens = usage.input_tokens
            + usage.cache_read_tokens
            + usage.cache_creation_5m
            + usage.cache_creation_1h;
        prompt_tokens > long_tier.above_prompt_tokens
    }

    #[allow(clippy::cast_precision_loss)]
    #[must_use]
    pub fn calculate_tier_cost(
        &self,
        model: &str,
        request_date: &str,
        usage: &Usage,
        is_long_context: bool,
    ) -> Option<f64> {
        let pricing = self.find_pricing(model, request_date)?;
        let (in_rate, out_rate, read_rate, short_cache_write, hour_cache_write) =
            if is_long_context && let Some(long_tier) = &pricing.long_context {
                (
                    long_tier.input,
                    long_tier.output,
                    long_tier.cache_read,
                    long_tier.cache_write_5m,
                    long_tier.cache_write_1h,
                )
            } else {
                (
                    pricing.input,
                    pricing.output,
                    pricing.cache_read,
                    pricing.cache_write_5m,
                    pricing.cache_write_1h,
                )
            };

        let cost = (usage.input_tokens as f64 * in_rate
            + usage.output_tokens as f64 * out_rate
            + usage.cache_read_tokens as f64 * read_rate
            + usage.cache_creation_5m as f64 * short_cache_write
            + usage.cache_creation_1h as f64 * hour_cache_write)
            / 1_000_000.0;

        Some(cost)
    }

    #[must_use]
    pub fn request_cost(
        &self,
        model: &str,
        request_date: &str,
        usage: &Usage,
        is_long_context: bool,
        cache_writes_unrecorded: bool,
    ) -> RequestCost {
        let Some(cost) = self.calculate_tier_cost(model, request_date, usage, is_long_context)
        else {
            return RequestCost::Unknown;
        };
        let charges_writes = self
            .find_pricing(model, request_date)
            .is_some_and(|p| p.cache_write_5m > 0.0 || p.cache_write_1h > 0.0);
        if cache_writes_unrecorded && charges_writes {
            RequestCost::AtLeast(cost)
        } else {
            RequestCost::Exact(cost)
        }
    }

    #[allow(clippy::cast_precision_loss)]
    #[must_use]
    pub fn calculate_request_cost(
        &self,
        model: &str,
        request_date: &str,
        usage: &Usage,
    ) -> Option<f64> {
        let is_long = self.is_long_context(model, request_date, usage);
        self.calculate_tier_cost(model, request_date, usage, is_long)
    }
}

const THINKING_LEVELS: [&str; 4] = ["-low", "-medium", "-high", "-xhigh"];

fn without_thinking_level(name: &str) -> &str {
    let name = THINKING_LEVELS
        .iter()
        .find_map(|level| name.strip_suffix(level))
        .unwrap_or(name);
    name.strip_suffix("-thinking").unwrap_or(name)
}

fn normalize_model_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let lower = without_thinking_level(&lower).to_string();
    if lower.starts_with("claude-opus-5-5") {
        "claude-opus-5-5".to_string()
    } else if lower.starts_with("claude-opus-5") {
        "claude-opus-5".to_string()
    } else if lower.starts_with("claude-sonnet-5-5") {
        "claude-sonnet-5-5".to_string()
    } else if lower.starts_with("claude-haiku-5-5") {
        "claude-haiku-5-5".to_string()
    } else if lower.starts_with("claude-haiku-4-5") {
        "claude-haiku-4-5".to_string()
    } else if lower.starts_with("claude-fable-5-2") {
        "claude-fable-5-2".to_string()
    } else {
        lower
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thinking_level_is_stripped_before_the_lookup() {
        let table = PriceTable::embedded();
        for model in [
            "gemini-3.8-flash-high",
            "gemini-3.8-flash-xhigh",
            "gemini-4-hydrogen-medium",
            "claude-opus-4-6-thinking",
        ] {
            assert!(table.find_pricing(model, "2026-11-20").is_some(), "{model}");
        }
        assert!(
            table
                .find_pricing("MODEL_PLACEHOLDER_M318", "2026-11-20")
                .is_none()
        );
        let flash = table
            .find_pricing("gemini-3.8-flash-low", "2027-01-02")
            .unwrap();
        assert!((flash.input - 1.5).abs() < f64::EPSILON);
    }

    #[test]
    fn unrecorded_cache_writes_make_a_lower_bound_only_where_writes_cost_money() {
        let table = PriceTable::embedded();
        let usage = Usage {
            input_tokens: 1_000,
            ..Usage::default()
        };
        let cost = |model: &str, unrecorded: bool| {
            table.request_cost(model, "2026-11-20", &usage, false, unrecorded)
        };
        assert!(matches!(
            cost("claude-opus-4-6-thinking", true),
            RequestCost::AtLeast(_)
        ));
        assert!(matches!(
            cost("claude-opus-4-6", false),
            RequestCost::Exact(_)
        ));
        assert!(matches!(
            cost("gemini-3.8-flash-high", true),
            RequestCost::Exact(_)
        ));
        assert_eq!(cost("unknown", true), RequestCost::Unknown);
    }
}
