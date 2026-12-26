use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeZone};
use rusqlite::Connection;

use crate::model::Usage;
use crate::price::{CostSummary, PriceTable};

use super::accumulate::{CostAccumulator, TurnBlockDurations, UnpricedModelUsage};
use super::filter::{Filter, FilterChoices, PromptSearch};
use super::period::{PeriodSelection, resolve_period_window};
use super::slice::{Slice, load_period_slices};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeavyTab {
    Projects,
    #[default]
    Sessions,
    Turns,
}

impl HeavyTab {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Projects => "Projects",
            Self::Sessions => "Sessions",
            Self::Turns => "Turns",
        }
    }

    #[must_use]
    pub fn column_label(self) -> &'static str {
        match self {
            Self::Projects => "Project",
            Self::Sessions => "Session",
            Self::Turns => "Turn",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeavySort {
    #[default]
    Cost,
    UsageTotal,
    UsageInput,
    UsageOutput,
    UsageCacheRead,
    UsageCacheWrite,
    ActiveDuration,
    Duration,
}

impl HeavySort {
    #[must_use]
    pub fn is_usage(self) -> bool {
        matches!(
            self,
            Self::UsageTotal
                | Self::UsageInput
                | Self::UsageOutput
                | Self::UsageCacheRead
                | Self::UsageCacheWrite
        )
    }

    #[must_use]
    pub fn usage_header_label(self) -> &'static str {
        match self {
            Self::UsageInput => "Input",
            Self::UsageOutput => "Output",
            Self::UsageCacheRead => "Cache read",
            Self::UsageCacheWrite => "Cache write",
            Self::Cost | Self::UsageTotal | Self::ActiveDuration | Self::Duration => "Usage",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeavyRow {
    pub id: String,
    pub project_key: String,
    pub title: String,
    pub subtitle: String,
    pub timestamp_ms: Option<i64>,
    pub agent: String,
    pub agent_count: usize,
    pub agents: Vec<String>,
    pub sessions_count: usize,
    pub turns_count: usize,
    pub cost: CostSummary,
    pub unpriced_models: Vec<UnpricedModelUsage>,
    pub usage: Usage,
    pub active_duration_ms: u64,
    pub duration_ms: u64,
}

impl HeavyRow {
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn sort_metric(&self, sort: HeavySort) -> Option<f64> {
        match sort {
            HeavySort::Cost => self.cost.known_amount(),
            HeavySort::UsageTotal => Some(self.usage.total_tokens() as f64),
            HeavySort::UsageInput => Some(self.usage.input_tokens as f64),
            HeavySort::UsageOutput => Some(self.usage.output_tokens as f64),
            HeavySort::UsageCacheRead => Some(self.usage.cache_read_tokens as f64),
            HeavySort::UsageCacheWrite => Some(self.usage.cache_write_tokens() as f64),
            HeavySort::ActiveDuration => Some(self.active_duration_ms as f64),
            HeavySort::Duration => Some(self.duration_ms as f64),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeavySnapshot {
    pub tab: HeavyTab,
    pub period: PeriodSelection,
    pub sort: HeavySort,
    pub search: Option<String>,
    pub total_count: usize,
    pub rows: Vec<HeavyRow>,
    pub max_sort_value: f64,
    pub choices: FilterChoices,
    pub hidden: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeavyQuery {
    pub tab: HeavyTab,
    pub period: PeriodSelection,
    pub sort: HeavySort,
    pub limit: usize,
    pub filter: Filter,
    pub search: Option<PromptSearch>,
}

impl HeavyQuery {
    #[must_use]
    pub fn effective_tab(&self) -> HeavyTab {
        if self.search.is_some() {
            HeavyTab::Turns
        } else {
            self.tab
        }
    }
}

struct HeavyAccumulator<'a> {
    id: &'a str,
    project: Option<(&'a str, &'a str)>,
    prompt_line: Option<&'a str>,
    prompt_sort_key: (i64, &'a str, i64),
    min_timestamp_ms: Option<i64>,
    sessions: HashSet<&'a str>,
    turns: HashSet<&'a str>,
    agent_stats: HashMap<&'a str, (f64, u64)>,
    usage: Usage,
    cost: CostAccumulator,
    durations: TurnBlockDurations,
}

impl<'a> HeavyAccumulator<'a> {
    fn new(id: &'a str) -> Self {
        Self {
            id,
            project: None,
            prompt_line: None,
            prompt_sort_key: (i64::MAX, "", i64::MAX),
            min_timestamp_ms: None,
            sessions: HashSet::new(),
            turns: HashSet::new(),
            agent_stats: HashMap::new(),
            usage: Usage::default(),
            cost: CostAccumulator::default(),
            durations: TurnBlockDurations::default(),
        }
    }

    fn push_slice(&mut self, slice: &'a Slice, table: &PriceTable) {
        if self.project.is_none() && slice.project_name != "unknown" {
            self.project = Some((&slice.project_key, &slice.project_name));
        }

        self.sessions.insert(&slice.session_id);
        if !slice.is_background() {
            self.turns.insert(&slice.turn_id);
            let ts = slice.started_ms();
            self.min_timestamp_ms = Some(self.min_timestamp_ms.map_or(ts, |prev| prev.min(ts)));

            if let Some(prompt) = &slice.prompt_line {
                let candidate_key = (ts, slice.turn_id.as_str(), slice.block_start_utc);
                if self.prompt_line.is_none() || candidate_key < self.prompt_sort_key {
                    self.prompt_line = Some(prompt);
                    self.prompt_sort_key = candidate_key;
                }
            }
        }

        if let Some((usage, cost_opt)) = slice.priced(table) {
            self.usage.add(usage);
            let entry = self.agent_stats.entry(&slice.agent).or_insert((0.0, 0));
            entry.0 += cost_opt.amount().unwrap_or(0.0);
            entry.1 += usage.total_tokens();
            self.cost
                .record(&slice.model, usage.total_tokens(), cost_opt);
        }
        self.durations.add(slice);
    }

    fn into_row(self, tab: HeavyTab) -> HeavyRow {
        let (total_duration_ms, total_active_ms) = self.durations.totals();
        let (cost, unpriced_models) = self.cost.finish();

        let mut agents_ranked: Vec<(&str, f64, u64)> = self
            .agent_stats
            .into_iter()
            .map(|(name, (c, t))| (name, c, t))
            .collect();
        agents_ranked.sort_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.cmp(b.0))
        });

        let agent = agents_ranked.first().map_or_else(
            || "Claude Code".to_string(),
            |(name, _, _)| (*name).to_string(),
        );
        let agents: Vec<String> = agents_ranked
            .into_iter()
            .map(|(n, _, _)| n.to_string())
            .collect();
        let agent_count = agents.len();

        let (project_key, project_name) = self.project.unwrap_or(("unknown", "unknown"));
        let (project_key, project_name) = (project_key.to_string(), project_name.to_string());
        let sessions_n = self.sessions.len();
        let turns_n = self.turns.len();
        let (title, subtitle, timestamp_ms) = match tab {
            HeavyTab::Projects => {
                let s_word = if sessions_n == 1 {
                    "Session"
                } else {
                    "Sessions"
                };
                let t_word = if turns_n == 1 { "Turn" } else { "Turns" };
                (
                    project_name,
                    format!("{sessions_n} {s_word} · {turns_n} {t_word}"),
                    None,
                )
            }
            HeavyTab::Sessions => (
                project_name,
                self.prompt_line.unwrap_or("—").to_string(),
                None,
            ),
            HeavyTab::Turns => (
                project_name,
                self.prompt_line.unwrap_or("—").to_string(),
                self.min_timestamp_ms,
            ),
        };

        HeavyRow {
            id: self.id.to_string(),
            project_key,
            title,
            subtitle,
            timestamp_ms,
            agent,
            agent_count,
            agents,
            sessions_count: sessions_n,
            turns_count: turns_n,
            cost,
            unpriced_models,
            usage: self.usage,
            active_duration_ms: total_active_ms,
            duration_ms: total_duration_ms,
        }
    }
}

fn compare_heavy_rows(a: &HeavyRow, b: &HeavyRow, sort: HeavySort) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    let cost_cmp = |lhs: &HeavyRow, rhs: &HeavyRow| -> Ordering {
        let lhs_known = lhs.cost.known_amount();
        let rhs_known = rhs.cost.known_amount();
        match (lhs_known, rhs_known) {
            (Some(lv), Some(rv)) => rv.total_cmp(&lv),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    };

    let primary = match sort {
        HeavySort::Cost => cost_cmp(a, b),
        HeavySort::UsageTotal => b.usage.total_tokens().cmp(&a.usage.total_tokens()),
        HeavySort::UsageInput => b.usage.input_tokens.cmp(&a.usage.input_tokens),
        HeavySort::UsageOutput => b.usage.output_tokens.cmp(&a.usage.output_tokens),
        HeavySort::UsageCacheRead => b.usage.cache_read_tokens.cmp(&a.usage.cache_read_tokens),
        HeavySort::UsageCacheWrite => b
            .usage
            .cache_write_tokens()
            .cmp(&a.usage.cache_write_tokens()),
        HeavySort::ActiveDuration => b.active_duration_ms.cmp(&a.active_duration_ms),
        HeavySort::Duration => b.duration_ms.cmp(&a.duration_ms),
    };

    primary
        .then_with(|| cost_cmp(a, b))
        .then_with(|| b.usage.total_tokens().cmp(&a.usage.total_tokens()))
        .then_with(|| a.id.cmp(&b.id))
}

fn resolve_session_start_prompts(conn: &Connection, rows: &mut [HeavyRow]) -> rusqlite::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let placeholders: Vec<String> = (1..=rows.len()).map(|i| format!("?{i}")).collect();
    let sql = format!(
        "SELECT session_id, prompt_line, COALESCE(turn_start_ms, block_start_utc) AS ts, turn_id
         FROM turn_aggregates
         WHERE session_id IN ({})
           AND prompt_line IS NOT NULL
           AND turn_id NOT LIKE '%:background:%';",
        placeholders.join(", ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let params = rusqlite::params_from_iter(rows.iter().map(|r| r.id.as_str()));
    let mut best: HashMap<String, ((i64, String), String)> = HashMap::new();
    let query_rows = stmt.query_map(params, |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for item in query_rows {
        let (sid, prompt, ts, turn_id) = item?;
        let key = (ts, turn_id);
        match best.get(&sid) {
            Some((prev_key, _)) if *prev_key <= key => {}
            _ => {
                best.insert(sid, (key, prompt));
            }
        }
    }
    for row in rows {
        if let Some((_, prompt)) = best.get(&row.id) {
            row.subtitle.clone_from(prompt);
        }
    }
    Ok(())
}

fn first_prompt_lines(slices: &[Slice]) -> HashMap<&str, &str> {
    let mut firsts: HashMap<&str, ((i64, i64), &str)> = HashMap::new();
    for slice in slices.iter().filter(|s| !s.is_background()) {
        let Some(prompt) = slice.prompt_line.as_deref() else {
            continue;
        };
        let key = (slice.started_ms(), slice.block_start_utc);
        firsts
            .entry(slice.turn_id.as_str())
            .and_modify(|first| {
                if key < first.0 {
                    *first = (key, prompt);
                }
            })
            .or_insert((key, prompt));
    }
    firsts
        .into_iter()
        .map(|(turn_id, (_, prompt))| (turn_id, prompt))
        .collect()
}

#[allow(clippy::needless_pass_by_value)]
pub fn query_heavy_snapshot<Tz: TimeZone>(
    conn: &Connection,
    table: &PriceTable,
    query: &HeavyQuery,
    now: DateTime<Tz>,
) -> rusqlite::Result<HeavySnapshot> {
    let window = resolve_period_window(&query.period, &now, false);
    let all = load_period_slices(
        conn,
        window.start.timestamp_millis(),
        window.end.timestamp_millis(),
        &now.timezone(),
    )?;
    let choices = FilterChoices::from_slices(&all, &query.filter);
    let mut slices = query.filter.apply(all);

    let tab = query.effective_tab();
    if tab == HeavyTab::Turns {
        slices.retain(|s| !s.is_background());
    }
    if let Some(search) = &query.search {
        let matching: HashSet<String> = first_prompt_lines(&slices)
            .into_iter()
            .filter(|(_, prompt)| search.matches(prompt))
            .map(|(turn_id, _)| turn_id.to_string())
            .collect();
        slices.retain(|s| matching.contains(&s.turn_id));
    }

    let mut groups: HashMap<&str, HeavyAccumulator> = HashMap::new();
    for slice in &slices {
        let group_key = match tab {
            HeavyTab::Projects => &slice.project_key,
            HeavyTab::Sessions => &slice.session_id,
            HeavyTab::Turns => &slice.turn_id,
        };
        groups
            .entry(group_key)
            .or_insert_with(|| HeavyAccumulator::new(group_key))
            .push_slice(slice, table);
    }

    let mut rows: Vec<HeavyRow> = groups.into_values().map(|acc| acc.into_row(tab)).collect();
    let total_count = rows.len();
    if query.limit > 0 && query.limit < rows.len() {
        rows.select_nth_unstable_by(query.limit - 1, |a, b| compare_heavy_rows(a, b, query.sort));
        rows.truncate(query.limit);
    }
    rows.sort_by(|a, b| compare_heavy_rows(a, b, query.sort));

    let max_sort_value = rows
        .first()
        .and_then(|r| r.sort_metric(query.sort))
        .unwrap_or(0.0);

    rows.truncate(query.limit);
    if tab == HeavyTab::Sessions {
        resolve_session_start_prompts(conn, &mut rows)?;
    }

    Ok(HeavySnapshot {
        tab,
        period: query.period.clone(),
        sort: query.sort,
        search: query.search.as_ref().map(|s| s.text().to_string()),
        total_count,
        rows,
        max_sort_value,
        choices,
        hidden: false,
    })
}
