use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeZone, Timelike};
use rusqlite::Connection;

use crate::model::Usage;
use crate::price::{CostSummary, PriceTable};

use super::accumulate::{CostAccumulator, TurnBlockDurations, UnpricedModelUsage};
use super::filter::{Filter, FilterChoices};
use super::period::{PeriodSelection, resolve_period_window};
use super::slice::{Slice, SliceScope, load_period_slices, load_slices};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryMeasure {
    #[default]
    Cost,
    Usage,
    ActiveDuration,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeltaResult {
    Percent(f64),
    NotEnoughData,
}

impl DeltaResult {
    #[must_use]
    pub fn format_short(&self) -> String {
        match self {
            DeltaResult::Percent(p) => {
                let rounded = p.round();
                if rounded >= 0.0 {
                    format!("▲ {rounded:.0}%")
                } else {
                    format!("▼ {:.0}%", rounded.abs())
                }
            }
            DeltaResult::NotEnoughData => "not enough data".to_string(),
        }
    }

    #[must_use]
    pub fn format_with_comparison(&self, comparison_label: &str) -> String {
        match self {
            DeltaResult::Percent(p) => {
                let rounded = p.round();
                if rounded >= 0.0 {
                    format!("▲ {rounded:.0}% {comparison_label}")
                } else {
                    format!("▼ {:.0}% {comparison_label}", rounded.abs())
                }
            }
            DeltaResult::NotEnoughData => "not enough data".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartBucket {
    pub label: String,
    pub is_now: bool,
    pub claude_cost: f64,
    pub codex_cost: f64,
    pub antigravity_cost: f64,
    pub claude_tokens: u64,
    pub codex_tokens: u64,
    pub antigravity_tokens: u64,
    pub claude_active_ms: u64,
    pub codex_active_ms: u64,
    pub antigravity_active_ms: u64,
}

impl ChartBucket {
    #[must_use]
    pub fn cost_for_agent(&self, agent: &str) -> f64 {
        match agent {
            "Claude Code" => self.claude_cost,
            "Codex CLI" => self.codex_cost,
            "Antigravity" => self.antigravity_cost,
            _ => 0.0,
        }
    }

    #[must_use]
    pub fn tokens_for_agent(&self, agent: &str) -> u64 {
        match agent {
            "Claude Code" => self.claude_tokens,
            "Codex CLI" => self.codex_tokens,
            "Antigravity" => self.antigravity_tokens,
            _ => 0,
        }
    }

    #[must_use]
    pub fn active_ms_for_agent(&self, agent: &str) -> u64 {
        match agent {
            "Claude Code" => self.claude_active_ms,
            "Codex CLI" => self.codex_active_ms,
            "Antigravity" => self.antigravity_active_ms,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentHistoryRow {
    pub agent: String,
    pub cost: CostSummary,
    pub unpriced_models: Vec<UnpricedModelUsage>,
    pub usage: Usage,
    pub active_duration_ms: u64,
    pub sessions_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistorySnapshot {
    pub period: PeriodSelection,
    pub total_cost: CostSummary,
    pub cost_delta: DeltaResult,
    pub total_usage: Usage,
    pub usage_delta: DeltaResult,
    pub total_active_duration_ms: u64,
    pub duration_delta: DeltaResult,
    pub comparison_label: String,
    pub chart_buckets: Vec<ChartBucket>,
    pub agent_rows: Vec<AgentHistoryRow>,
    pub choices: FilterChoices,
    pub hidden: bool,
}

const AGENTS: [&str; 3] = ["Claude Code", "Codex CLI", "Antigravity"];

#[derive(Default)]
struct AgentTotals {
    cost: CostAccumulator,
    usage: Usage,
    durations: TurnBlockDurations,
    sessions: HashSet<String>,
}

impl AgentTotals {
    fn add(&mut self, slice: &Slice, table: &PriceTable) -> Option<(u64, Option<f64>)> {
        self.sessions.insert(slice.session_id.clone());
        self.durations.add(slice);
        let (usage, cost_opt) = slice.priced(table)?;
        self.usage.add(usage);
        self.cost
            .record(&slice.model, usage.total_tokens(), cost_opt);
        Some((usage.total_tokens(), cost_opt.amount()))
    }
}

#[derive(Default)]
struct PeriodTotals {
    agents: HashMap<String, AgentTotals>,
}

impl PeriodTotals {
    fn from_slices(slices: &[Slice], table: &PriceTable) -> Self {
        let mut totals = Self::default();
        for slice in slices {
            totals.add(slice, table);
        }
        totals
    }

    fn add(&mut self, slice: &Slice, table: &PriceTable) -> Option<(u64, Option<f64>)> {
        self.agents
            .entry(slice.agent.clone())
            .or_default()
            .add(slice, table)
    }

    fn known_cost(&self) -> f64 {
        self.cost().known_amount().unwrap_or(0.0)
    }

    fn cost(&self) -> CostSummary {
        let mut all = CostAccumulator::default();
        for agent in self.agents.values() {
            all.merge(&agent.cost);
        }
        all.finish().0
    }

    fn usage(&self) -> Usage {
        let mut usage = Usage::default();
        for agent in self.agents.values() {
            usage.add(agent.usage);
        }
        usage
    }

    fn active_ms(&self) -> u64 {
        self.agents.values().map(|a| a.durations.totals().1).sum()
    }

    fn agent_rows(&self, filter: &Filter) -> Vec<AgentHistoryRow> {
        AGENTS
            .iter()
            .filter(|name| filter.keeps_agent(name))
            .map(|name| {
                let totals = self.agents.get(*name);
                let (cost, unpriced_models) = totals.map_or_else(
                    || (CostSummary::Known(0.0), Vec::new()),
                    |t| t.cost.clone().finish(),
                );
                AgentHistoryRow {
                    agent: (*name).to_string(),
                    cost,
                    unpriced_models,
                    usage: totals.map_or_else(Usage::default, |t| t.usage),
                    active_duration_ms: totals.map_or(0, |t| t.durations.totals().1),
                    sessions_count: totals.map_or(0, |t| t.sessions.len()),
                }
            })
            .collect()
    }
}

fn compute_bucket_index<Tz: TimeZone>(
    period: &PeriodSelection,
    tz: &Tz,
    block_start_utc: i64,
    current_start_date: chrono::NaiveDate,
) -> Option<usize> {
    let dt = tz.timestamp_millis_opt(block_start_utc).single()?;
    if *period == PeriodSelection::Today {
        Some(dt.hour() as usize)
    } else {
        let diff = (dt.date_naive() - current_start_date).num_days();
        usize::try_from(diff.max(0)).ok()
    }
}

fn fill_buckets<Tz: TimeZone>(
    buckets: &mut [ChartBucket],
    slices: &[Slice],
    table: &PriceTable,
    period: &PeriodSelection,
    tz: &Tz,
    start_date: chrono::NaiveDate,
) {
    let mut block_active: HashMap<(String, String, i64), u64> = HashMap::new();
    for slice in slices {
        let Some(bucket) = compute_bucket_index(period, tz, slice.block_start_utc, start_date)
            .and_then(|idx| buckets.get_mut(idx))
        else {
            continue;
        };
        if let Some((usage, cost_opt)) = slice.priced(table) {
            let tokens = usage.total_tokens();
            let cost = cost_opt.amount().unwrap_or(0.0);
            match slice.agent.as_str() {
                "Claude Code" => {
                    bucket.claude_tokens += tokens;
                    bucket.claude_cost += cost;
                }
                "Codex CLI" => {
                    bucket.codex_tokens += tokens;
                    bucket.codex_cost += cost;
                }
                "Antigravity" => {
                    bucket.antigravity_tokens += tokens;
                    bucket.antigravity_cost += cost;
                }
                _ => {}
            }
        }
        let key = (
            slice.agent.clone(),
            slice.turn_id.clone(),
            slice.block_start_utc,
        );
        let previous = block_active.get(&key).copied().unwrap_or(0);
        if slice.active_duration_ms > previous {
            let extra = slice.active_duration_ms - previous;
            block_active.insert(key, slice.active_duration_ms);
            match slice.agent.as_str() {
                "Claude Code" => bucket.claude_active_ms += extra,
                "Codex CLI" => bucket.codex_active_ms += extra,
                "Antigravity" => bucket.antigravity_active_ms += extra,
                _ => {}
            }
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn delta(current: f64, previous: f64) -> DeltaResult {
    if previous > 0.0 {
        DeltaResult::Percent((current - previous) / previous * 100.0)
    } else {
        DeltaResult::NotEnoughData
    }
}

#[allow(clippy::needless_pass_by_value, clippy::cast_precision_loss)]
pub fn query_history_snapshot<Tz: TimeZone>(
    conn: &Connection,
    table: &PriceTable,
    period: &PeriodSelection,
    filter: &Filter,
    now: DateTime<Tz>,
) -> rusqlite::Result<HistorySnapshot>
where
    Tz::Offset: std::fmt::Display,
{
    let window = resolve_period_window(period, &now, true);
    let prev_start_ms = window.prev_start.timestamp_millis();

    let load = |start_ms: i64, end_ms: i64| {
        if *period == PeriodSelection::Today {
            load_slices(conn, SliceScope::Period { start_ms, end_ms })
        } else {
            load_period_slices(conn, start_ms, end_ms, &now.timezone())
        }
    };
    let all = load(
        window.start.timestamp_millis(),
        window.end.timestamp_millis(),
    )?;
    let choices = FilterChoices::from_slices(&all, filter);
    let slices = filter.apply(all);
    let previous = filter.apply(load(prev_start_ms, window.prev_end.timestamp_millis())?);

    let current = PeriodTotals::from_slices(&slices, table);
    let prior = PeriodTotals::from_slices(&previous, table);

    let mut buckets = window.buckets;
    fill_buckets(
        &mut buckets,
        &slices,
        table,
        period,
        &now.timezone(),
        window.start.date_naive(),
    );

    let earliest: Option<i64> = conn.query_row(
        "SELECT MIN(block_start_utc) FROM turn_aggregates;",
        [],
        |r| r.get(0),
    )?;
    let not_enough_history = earliest.is_none_or(|e| e > prev_start_ms);

    let total_usage = current.usage();
    let total_active_duration_ms = current.active_ms();
    let (cost_delta, usage_delta, duration_delta) = if not_enough_history {
        (
            DeltaResult::NotEnoughData,
            DeltaResult::NotEnoughData,
            DeltaResult::NotEnoughData,
        )
    } else {
        (
            delta(current.known_cost(), prior.known_cost()),
            delta(
                total_usage.total_tokens() as f64,
                prior.usage().total_tokens() as f64,
            ),
            delta(total_active_duration_ms as f64, prior.active_ms() as f64),
        )
    };

    Ok(HistorySnapshot {
        period: period.clone(),
        total_cost: current.cost(),
        cost_delta,
        total_usage,
        usage_delta,
        total_active_duration_ms,
        duration_delta,
        comparison_label: window.comparison_label,
        chart_buckets: buckets,
        agent_rows: current.agent_rows(filter),
        choices,
        hidden: false,
    })
}
