use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{DateTime, TimeZone};
use rusqlite::Connection;

use crate::model::Usage;
use crate::price::{CostSummary, PriceTable};
use crate::source::claude::live::LiveSessionState;
use crate::source::process::PidChecker;

use super::accumulate::{
    CostAccumulator, TurnBlockDurations, UnpricedModelUsage, compare_cost_then_usage,
};
use super::filter::Filter;
use super::live::session_start_ms;
use super::period::{PeriodSelection, resolve_period_window};
use super::slice::{Slice, SliceScope, load_slices};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailTarget {
    Session { session_id: String },
    Turn { session_id: String, turn_id: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetailSummary {
    pub project_key: String,
    pub project_name: String,
    pub hidden: bool,
    pub agent: String,
    pub started_ms: Option<i64>,
    pub still_running: bool,
    pub cost: CostSummary,
    pub unpriced_models: Vec<UnpricedModelUsage>,
    pub usage: Usage,
    pub active_duration_ms: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetailTurnRow {
    pub turn_id: String,
    pub started_ms: Option<i64>,
    pub prompt_line: Option<String>,
    pub cost: CostSummary,
    pub unpriced_models: Vec<UnpricedModelUsage>,
    pub usage: Usage,
    pub active_duration_ms: u64,
    pub duration_ms: u64,
    pub still_running: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetailBackgroundRow {
    pub usage: Usage,
    pub cost: CostSummary,
    pub unpriced_models: Vec<UnpricedModelUsage>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionDetailSnapshot {
    pub session_id: String,
    pub summary: DetailSummary,
    pub turns: Vec<DetailTurnRow>,
    pub background: Option<DetailBackgroundRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TurnRoleModelRow {
    pub model: String,
    pub usage: Usage,
    pub cost: CostSummary,
    pub unpriced_models: Vec<UnpricedModelUsage>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TurnDetailSnapshot {
    pub session_id: String,
    pub turn_id: String,
    pub prompt_line: Option<String>,
    pub summary: DetailSummary,
    pub main_models: Vec<TurnRoleModelRow>,
    pub subagent_models: Vec<TurnRoleModelRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DetailSnapshot {
    Session(SessionDetailSnapshot),
    Turn(TurnDetailSnapshot),
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetailQuery {
    pub target: DetailTarget,
    pub period: Option<PeriodSelection>,
    pub filter: Filter,
}

struct DetailContext<'a> {
    conn: &'a Connection,
    table: &'a PriceTable,
    bounds: Option<(i64, i64)>,
    running_state: Option<LiveSessionState>,
    now_ms: i64,
}

impl DetailContext<'_> {
    fn opened_from_live(&self) -> bool {
        self.bounds.is_none()
    }

    fn running_turn_id(&self, session_id: &str) -> Option<String> {
        matches!(
            self.running_state,
            Some(LiveSessionState::Working | LiveSessionState::WaitingForYou)
        )
        .then(|| find_latest_non_bg_turn_id(self.conn, session_id))
        .flatten()
    }
}

fn find_latest_non_bg_turn_id(conn: &Connection, session_id: &str) -> Option<String> {
    conn.query_row(
        "SELECT turn_id FROM turn_aggregates
         WHERE session_id = ?1 AND turn_id NOT LIKE '%:background:%'
         GROUP BY turn_id
         ORDER BY COALESCE(MIN(turn_start_ms), MIN(block_start_utc)) DESC, turn_id DESC
         LIMIT 1;",
        [session_id],
        |r| r.get(0),
    )
    .ok()
}

fn elapsed_ms(start_ms: i64, now_ms: i64) -> u64 {
    u64::try_from(now_ms - start_ms).unwrap_or(0)
}

#[derive(Default)]
struct UsageCost {
    usage: Usage,
    cost: CostAccumulator,
}

impl UsageCost {
    fn add(&mut self, slice: &Slice, table: &PriceTable) {
        if let Some((usage, cost_opt)) = slice.priced(table) {
            self.usage.add(usage);
            self.cost
                .record(&slice.model, usage.total_tokens(), cost_opt);
        }
    }
}

#[derive(Default)]
struct Identity {
    project: Option<(String, String)>,
    agent: Option<String>,
    started_ms: Option<i64>,
    prompt_line: Option<String>,
}

impl Identity {
    fn add(&mut self, slice: &Slice) {
        if self.project.is_none() && slice.project_name != "unknown" {
            self.project = Some((slice.project_key.clone(), slice.project_name.clone()));
        }
        if self.agent.is_none() && !slice.agent.is_empty() {
            self.agent = Some(slice.agent.clone());
        }
        let ts = slice.started_ms();
        self.started_ms = Some(self.started_ms.map_or(ts, |prev| prev.min(ts)));
        if self.prompt_line.is_none() && !slice.is_background() {
            self.prompt_line.clone_from(&slice.prompt_line);
        }
    }

    fn summary(
        self,
        totals: UsageCost,
        (duration_ms, active_duration_ms): (u64, u64),
        still_running: bool,
    ) -> (DetailSummary, Option<String>) {
        let (cost, unpriced_models) = totals.cost.finish();
        let (project_key, project_name) = self
            .project
            .unwrap_or_else(|| ("unknown".to_string(), "unknown".to_string()));
        let summary = DetailSummary {
            project_key,
            project_name,
            hidden: false,
            agent: self.agent.unwrap_or_else(|| "Claude Code".to_string()),
            started_ms: self.started_ms,
            still_running,
            cost,
            unpriced_models,
            usage: totals.usage,
            active_duration_ms,
            duration_ms,
        };
        (summary, self.prompt_line)
    }
}

#[derive(Default)]
struct TurnAcc {
    identity: Identity,
    totals: UsageCost,
    durations: TurnBlockDurations,
}

impl TurnAcc {
    fn into_row(
        self,
        turn_id: String,
        running: bool,
        live_ms: Option<(u64, i64)>,
    ) -> DetailTurnRow {
        let (mut duration_ms, active_duration_ms) = self.durations.totals();
        let started_ms = self.identity.started_ms;
        if running && let (Some((session_dur, now_ms)), Some(start)) = (live_ms, started_ms) {
            duration_ms = duration_ms.max(elapsed_ms(start, now_ms)).min(session_dur);
        }
        let (cost, unpriced_models) = self.totals.cost.finish();
        DetailTurnRow {
            turn_id,
            started_ms,
            prompt_line: self.identity.prompt_line,
            cost,
            unpriced_models,
            usage: self.totals.usage,
            active_duration_ms,
            duration_ms,
            still_running: running,
        }
    }
}

fn build_session_detail(
    ctx: &DetailContext<'_>,
    session_id: &str,
    slices: &[Slice],
) -> rusqlite::Result<SessionDetailSnapshot> {
    let mut identity = Identity::default();
    let mut totals = UsageCost::default();
    let mut durations = TurnBlockDurations::default();
    let mut background = UsageCost::default();
    let mut turn_map: HashMap<String, TurnAcc> = HashMap::new();

    for slice in slices {
        identity.add(slice);
        totals.add(slice, ctx.table);
        durations.add(slice);
        if slice.is_background() {
            background.add(slice, ctx.table);
        } else {
            let turn = turn_map.entry(slice.turn_id.clone()).or_default();
            turn.identity.add(slice);
            turn.totals.add(slice, ctx.table);
            turn.durations.add(slice);
        }
    }

    let still_running = ctx.running_state.is_some();
    let (mut session_dur_ms, session_active_ms) = durations.totals();
    if ctx.opened_from_live()
        && still_running
        && let Some(start) = session_start_ms(ctx.conn, session_id)?
    {
        session_dur_ms = session_dur_ms.max(elapsed_ms(start, ctx.now_ms));
    }
    let live_ms = ctx
        .opened_from_live()
        .then_some((session_dur_ms, ctx.now_ms));
    let running_turn = ctx.running_turn_id(session_id);

    let mut turns: Vec<DetailTurnRow> = turn_map
        .into_iter()
        .map(|(turn_id, acc)| {
            let running = running_turn.as_deref() == Some(turn_id.as_str());
            acc.into_row(turn_id, running, live_ms)
        })
        .collect();
    turns.sort_by(|a, b| {
        compare_cost_then_usage(
            &a.cost,
            a.usage.total_tokens(),
            &b.cost,
            b.usage.total_tokens(),
        )
        .then_with(|| a.turn_id.cmp(&b.turn_id))
    });

    let background = (background.usage.total_tokens() > 0).then(|| {
        let (cost, unpriced_models) = background.cost.finish();
        DetailBackgroundRow {
            usage: background.usage,
            cost,
            unpriced_models,
        }
    });

    let (summary, _) = identity.summary(totals, (session_dur_ms, session_active_ms), still_running);
    Ok(SessionDetailSnapshot {
        session_id: session_id.to_string(),
        summary,
        turns,
        background,
    })
}

fn role_rows(map: HashMap<String, UsageCost>) -> Vec<TurnRoleModelRow> {
    let mut rows: Vec<TurnRoleModelRow> = map
        .into_iter()
        .filter(|(_, acc)| acc.usage.total_tokens() > 0)
        .map(|(model, acc)| {
            let (cost, unpriced_models) = acc.cost.finish();
            TurnRoleModelRow {
                model,
                usage: acc.usage,
                cost,
                unpriced_models,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        compare_cost_then_usage(
            &a.cost,
            a.usage.total_tokens(),
            &b.cost,
            b.usage.total_tokens(),
        )
        .then_with(|| a.model.cmp(&b.model))
    });
    rows
}

fn build_turn_detail(
    ctx: &DetailContext<'_>,
    turn_id: &str,
    slices: &[Slice],
) -> TurnDetailSnapshot {
    let session_id = slices[0].session_id.clone();
    let mut identity = Identity::default();
    let mut totals = UsageCost::default();
    let mut durations = TurnBlockDurations::default();
    let mut main_models: HashMap<String, UsageCost> = HashMap::new();
    let mut subagent_models: HashMap<String, UsageCost> = HashMap::new();

    for slice in slices.iter().filter(|s| !s.is_background()) {
        identity.add(slice);
        totals.add(slice, ctx.table);
        durations.add(slice);
        let role = if slice.is_subagent {
            &mut subagent_models
        } else {
            &mut main_models
        };
        role.entry(slice.model.clone())
            .or_default()
            .add(slice, ctx.table);
    }

    let still_running = ctx.running_turn_id(&session_id).as_deref() == Some(turn_id);
    let (mut duration_ms, active_ms) = durations.totals();
    if still_running
        && ctx.opened_from_live()
        && let Some(start) = identity.started_ms
    {
        duration_ms = duration_ms.max(elapsed_ms(start, ctx.now_ms));
    }
    let (summary, prompt_line) = identity.summary(totals, (duration_ms, active_ms), still_running);
    TurnDetailSnapshot {
        session_id,
        turn_id: turn_id.to_string(),
        prompt_line,
        summary,
        main_models: role_rows(main_models),
        subagent_models: role_rows(subagent_models),
    }
}

pub fn query_detail_snapshot<P: PidChecker, Tz: TimeZone>(
    conn: &Connection,
    table: &PriceTable,
    query: &DetailQuery,
    claude_dirs: &[PathBuf],
    checker: &P,
    now: &DateTime<Tz>,
) -> rusqlite::Result<Option<DetailSnapshot>> {
    let bounds = query.period.as_ref().map(|p| {
        let w = resolve_period_window(p, now, false);
        (w.start.timestamp_millis(), w.end.timestamp_millis())
    });
    let scope = match &query.target {
        DetailTarget::Session { session_id } => SliceScope::Session { session_id, bounds },
        DetailTarget::Turn { turn_id, .. } => SliceScope::Turn { turn_id, bounds },
    };
    let slices = query.filter.apply(load_slices(conn, scope)?);
    let Some(first) = slices.first() else {
        return Ok(None);
    };
    let running_state = super::live::live_runs(conn, claude_dirs, checker, now.timestamp_millis())?
        .into_iter()
        .find(|r| r.session.session_id == first.session_id)
        .map(|r| r.session.state);
    let ctx = DetailContext {
        conn,
        table,
        bounds,
        running_state,
        now_ms: now.timestamp_millis(),
    };
    Ok(Some(match &query.target {
        DetailTarget::Session { session_id } => {
            DetailSnapshot::Session(build_session_detail(&ctx, session_id, &slices)?)
        }
        DetailTarget::Turn { turn_id, .. } => {
            let turn_slices: Vec<Slice> =
                slices.into_iter().filter(|s| !s.is_background()).collect();
            if turn_slices.is_empty() {
                return Ok(None);
            }
            DetailSnapshot::Turn(build_turn_detail(&ctx, turn_id, &turn_slices))
        }
    }))
}
