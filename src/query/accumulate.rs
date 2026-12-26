use std::collections::HashMap;

use crate::price::{CostSummary, RequestCost};

use super::slice::Slice;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpricedModelUsage {
    pub model: String,
    pub tokens: u64,
}

pub(super) fn project_key_and_name(
    project_root: Option<&str>,
    cwd: Option<&str>,
) -> (String, String) {
    let key = project_root
        .filter(|s| !s.is_empty())
        .or_else(|| cwd.filter(|s| !s.is_empty()))
        .unwrap_or("unknown")
        .to_string();
    let name = std::path::Path::new(&key)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map_or_else(|| key.clone(), String::from);
    (key, name)
}

#[derive(Default, Clone)]
pub(super) struct CostAccumulator {
    known_cost: f64,
    priced_count: u64,
    unpriced_count: u64,
    lower_bound: bool,
    unpriced_models: HashMap<String, u64>,
}

impl CostAccumulator {
    pub(super) fn record(&mut self, model: &str, tokens: u64, cost: RequestCost) {
        match cost {
            RequestCost::Exact(amount) => {
                self.known_cost += amount;
                self.priced_count += 1;
            }
            RequestCost::AtLeast(amount) => {
                self.known_cost += amount;
                self.priced_count += 1;
                self.lower_bound = true;
            }
            RequestCost::Unknown => {
                self.unpriced_count += 1;
                *self.unpriced_models.entry(model.to_string()).or_insert(0) += tokens;
            }
        }
    }

    pub(super) fn merge(&mut self, other: &Self) {
        self.known_cost += other.known_cost;
        self.priced_count += other.priced_count;
        self.unpriced_count += other.unpriced_count;
        self.lower_bound |= other.lower_bound;
        for (model, tokens) in &other.unpriced_models {
            *self.unpriced_models.entry(model.clone()).or_insert(0) += tokens;
        }
    }

    pub(super) fn finish(self) -> (CostSummary, Vec<UnpricedModelUsage>) {
        let cost = if self.priced_count == 0 && self.unpriced_count == 0 {
            CostSummary::Known(0.0)
        } else if self.unpriced_count == 0 && !self.lower_bound {
            CostSummary::Known(self.known_cost)
        } else if self.priced_count > 0 {
            CostSummary::Partial(self.known_cost)
        } else {
            CostSummary::Unknown
        };
        let mut unpriced_models: Vec<UnpricedModelUsage> = self
            .unpriced_models
            .into_iter()
            .filter(|(_, tokens)| *tokens > 0)
            .map(|(model, tokens)| UnpricedModelUsage { model, tokens })
            .collect();
        unpriced_models.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.model.cmp(&b.model)));
        (cost, unpriced_models)
    }
}

pub(super) fn compare_cost_then_usage(
    lhs_cost: &CostSummary,
    lhs_tokens: u64,
    rhs_cost: &CostSummary,
    rhs_tokens: u64,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let cost_cmp = match (lhs_cost.known_amount(), rhs_cost.known_amount()) {
        (Some(lv), Some(rv)) => rv.total_cmp(&lv),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    };
    cost_cmp.then_with(|| rhs_tokens.cmp(&lhs_tokens))
}

#[derive(Default)]
pub(super) struct TurnBlockDurations {
    blocks: HashMap<(String, i64), (u64, u64)>,
}

impl TurnBlockDurations {
    pub(super) fn add(&mut self, slice: &Slice) {
        let entry = self
            .blocks
            .entry((slice.turn_id.clone(), slice.block_start_utc))
            .or_insert((0, 0));
        entry.0 = entry.0.max(slice.duration_ms);
        entry.1 = entry.1.max(slice.active_duration_ms);
    }

    pub(super) fn totals(&self) -> (u64, u64) {
        self.blocks
            .values()
            .fold((0, 0), |(d, a), (bd, ba)| (d + bd, a + ba))
    }
}
