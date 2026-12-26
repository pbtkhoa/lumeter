use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Display;
use std::path::PathBuf;

use chrono::{DateTime, SecondsFormat, TimeZone};
use rusqlite::Connection;
use serde::Serialize;

use crate::model::Usage;
use crate::price::{CostSummary, PriceTable};

use super::accumulate::{
    CostAccumulator, TurnBlockDurations, UnpricedModelUsage, compare_cost_then_usage,
};
use super::filter::Filter;
use super::heavy::{HeavyQuery, HeavySnapshot, HeavySort, HeavyTab, query_heavy_snapshot};
use super::hide::ProjectLabels;
use super::history::{HistorySnapshot, query_history_snapshot};
use super::period::{PeriodSelection, resolve_period_window};
use super::slice::{Slice, SliceScope, load_slices};

pub const EXPORT_SCHEMA_VERSION: u32 = 1;
const UNKNOWN_PROJECT: &str = "unknown";
const NO_PROMPT: &str = "—";
const UTF8_BOM: &str = "\u{feff}";
const CSV_LINE_END: &str = "\r\n";

#[derive(Debug, Clone, PartialEq)]
pub enum ExportKind {
    HistoryCsv {
        period: PeriodSelection,
        filter: Filter,
    },
    HeavyCsv(HeavyQuery),
    PeriodJson {
        period: PeriodSelection,
        filter: Filter,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportRequest {
    pub kind: ExportKind,
    pub path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("Could not read the index: {0}.")]
    Query(#[from] rusqlite::Error),
    #[error("Could not build the JSON: {0}.")]
    Json(#[from] serde_json::Error),
    #[error("Could not write the file: {0}.")]
    Write(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOutcome {
    pub path: PathBuf,
    pub error: Option<String>,
}

impl ExportKind {
    #[must_use]
    pub fn extension(&self) -> &'static str {
        match self {
            Self::HistoryCsv { .. } | Self::HeavyCsv(_) => "csv",
            Self::PeriodJson { .. } => "json",
        }
    }

    #[must_use]
    pub fn period(&self) -> &PeriodSelection {
        match self {
            Self::HistoryCsv { period, .. } | Self::PeriodJson { period, .. } => period,
            Self::HeavyCsv(query) => &query.period,
        }
    }

    #[must_use]
    pub fn file_name<Tz: TimeZone>(&self, now: &DateTime<Tz>) -> String {
        let window = resolve_period_window(self.period(), now, false);
        let first = window.start.date_naive();
        let last = (window.end - chrono::Duration::days(1))
            .date_naive()
            .max(first);
        let dates = if first == last {
            first.format("%Y-%m-%d").to_string()
        } else {
            format!(
                "{}-to-{}",
                first.format("%Y-%m-%d"),
                last.format("%Y-%m-%d")
            )
        };
        let page = match self {
            Self::HistoryCsv { .. } => "history-".to_string(),
            Self::HeavyCsv(query) => {
                format!("heavy-{}-", query.effective_tab().label().to_lowercase())
            }
            Self::PeriodJson { .. } => String::new(),
        };
        format!("lumeter-{page}{dates}.{}", self.extension())
    }
}

pub fn render_export<Tz: TimeZone>(
    conn: &Connection,
    table: &PriceTable,
    kind: &ExportKind,
    labels: Option<&ProjectLabels>,
    now: DateTime<Tz>,
) -> Result<String, ExportError>
where
    Tz::Offset: Display,
{
    match kind {
        ExportKind::HistoryCsv { period, filter } => {
            let snapshot = query_history_snapshot(conn, table, period, filter, now)?;
            Ok(history_csv(&snapshot))
        }
        ExportKind::HeavyCsv(query) => {
            let full = HeavyQuery {
                limit: usize::MAX,
                ..query.clone()
            };
            let tz = now.timezone();
            let mut snapshot = query_heavy_snapshot(conn, table, &full, now)?;
            if let Some(labels) = labels {
                snapshot.hide(labels);
            }
            Ok(heavy_csv(&snapshot, &tz))
        }
        ExportKind::PeriodJson { period, filter } => {
            period_json(conn, table, period, filter, labels, &now)
        }
    }
}

pub fn write_export<Tz: TimeZone>(
    conn: &Connection,
    table: &PriceTable,
    request: &ExportRequest,
    labels: Option<&ProjectLabels>,
    now: DateTime<Tz>,
) -> ExportOutcome
where
    Tz::Offset: Display,
{
    let written = render_export(conn, table, &request.kind, labels, now)
        .and_then(|contents| Ok(std::fs::write(&request.path, contents)?));
    ExportOutcome {
        path: request.path.clone(),
        error: written.err().map(|err| err.to_string()),
    }
}

struct CsvTable {
    out: String,
}

impl CsvTable {
    fn new(header: &[&str]) -> Self {
        let mut table = Self {
            out: UTF8_BOM.to_string(),
        };
        table.row(header.iter().map(|cell| (*cell).to_string()));
        table
    }

    fn row(&mut self, cells: impl IntoIterator<Item = String>) {
        for (idx, cell) in cells.into_iter().enumerate() {
            if idx > 0 {
                self.out.push(',');
            }
            self.out.push_str(&csv_field(&cell));
        }
        self.out.push_str(CSV_LINE_END);
    }

    fn finish(self) -> String {
        self.out
    }
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

fn cost_cells(cost: &CostSummary, unpriced: &[UnpricedModelUsage]) -> [String; 3] {
    [
        cost.known_amount().map_or_else(String::new, usd),
        matches!(cost, CostSummary::Partial(_)).to_string(),
        unpriced
            .iter()
            .map(|entry| format!("{}: {}", entry.model, entry.tokens))
            .collect::<Vec<_>>()
            .join("; "),
    ]
}

fn usd(amount: f64) -> String {
    let fixed = format!("{amount:.6}");
    let trimmed = fixed.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn seconds_text(ms: u64) -> String {
    let whole = ms / 1000;
    let rest = ms % 1000;
    if rest == 0 {
        whole.to_string()
    } else {
        format!("{whole}.{rest:03}")
            .trim_end_matches('0')
            .to_string()
    }
}

#[allow(clippy::cast_precision_loss)]
fn seconds_value(ms: u64) -> f64 {
    ms as f64 / 1000.0
}

fn iso_in<Tz: TimeZone>(tz: &Tz, ms: i64) -> String
where
    Tz::Offset: Display,
{
    tz.timestamp_millis_opt(ms)
        .single()
        .map_or_else(String::new, |dt| {
            dt.to_rfc3339_opts(SecondsFormat::Secs, false)
        })
}

fn history_csv(snapshot: &HistorySnapshot) -> String {
    let mut table = CsvTable::new(&[
        "Agent",
        "Cost (USD)",
        "Cost is lower bound",
        "Unpriced models",
        "Usage (tokens)",
        "Active Duration (s)",
        "Sessions",
    ]);
    for row in &snapshot.agent_rows {
        let [cost, lower_bound, unpriced] = cost_cells(&row.cost, &row.unpriced_models);
        table.row([
            row.agent.clone(),
            cost,
            lower_bound,
            unpriced,
            row.usage.total_tokens().to_string(),
            seconds_text(row.active_duration_ms),
            row.sessions_count.to_string(),
        ]);
    }
    table.finish()
}

fn heavy_csv<Tz: TimeZone>(snapshot: &HeavySnapshot, tz: &Tz) -> String
where
    Tz::Offset: Display,
{
    let usage_header = format!("{} (tokens)", snapshot.sort.usage_header_label());
    let leading: &[&str] = match snapshot.tab {
        HeavyTab::Projects => &["Project", "Sessions", "Turns"],
        HeavyTab::Sessions => &["Project", "Prompt line"],
        HeavyTab::Turns => &["Started", "Project", "Prompt line"],
    };
    let mut header: Vec<&str> = leading.to_vec();
    header.extend([
        "Agent",
        "Cost (USD)",
        "Cost is lower bound",
        "Unpriced models",
        usage_header.as_str(),
        "Active Duration (s)",
        "Duration (s)",
    ]);
    let mut table = CsvTable::new(&header);
    for row in &snapshot.rows {
        let prompt = if row.subtitle == NO_PROMPT {
            String::new()
        } else {
            row.subtitle.clone()
        };
        let mut cells: Vec<String> = match snapshot.tab {
            HeavyTab::Projects => vec![
                row.title.clone(),
                row.sessions_count.to_string(),
                row.turns_count.to_string(),
            ],
            HeavyTab::Sessions => vec![row.title.clone(), prompt],
            HeavyTab::Turns => vec![
                row.timestamp_ms
                    .map_or_else(String::new, |ms| iso_in(tz, ms)),
                row.title.clone(),
                prompt,
            ],
        };
        let usage = usage_for_sort(row.usage, snapshot.sort).to_string();
        cells.push(if row.agents.is_empty() {
            row.agent.clone()
        } else {
            row.agents.join(", ")
        });
        cells.extend(cost_cells(&row.cost, &row.unpriced_models));
        cells.extend([
            usage,
            seconds_text(row.active_duration_ms),
            seconds_text(row.duration_ms),
        ]);
        table.row(cells);
    }
    table.finish()
}

fn usage_for_sort(usage: Usage, sort: HeavySort) -> u64 {
    match sort {
        HeavySort::UsageInput => usage.input_tokens,
        HeavySort::UsageOutput => usage.output_tokens,
        HeavySort::UsageCacheRead => usage.cache_read_tokens,
        HeavySort::UsageCacheWrite => usage.cache_write_tokens(),
        HeavySort::Cost
        | HeavySort::UsageTotal
        | HeavySort::ActiveDuration
        | HeavySort::Duration => usage.total_tokens(),
    }
}

#[derive(Serialize)]
struct PeriodExport {
    schema: u32,
    generated_at: String,
    period: PeriodInfo,
    filter: FilterInfo,
    hidden: bool,
    #[serde(flatten)]
    totals: Measures,
    projects: Vec<ProjectExport>,
}

#[derive(Serialize)]
struct PeriodInfo {
    label: &'static str,
    start: String,
    end: String,
    timezone: String,
}

#[derive(Serialize)]
struct FilterInfo {
    agents: Vec<String>,
    projects: Vec<String>,
    models: Vec<String>,
}

#[derive(Serialize)]
struct UnpricedExport {
    model: String,
    tokens: u64,
}

#[derive(Serialize)]
struct UsageExport {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

#[derive(Serialize)]
struct CostUsage {
    cost_usd: Option<f64>,
    cost_is_lower_bound: bool,
    unpriced_models: Vec<UnpricedExport>,
    usage: UsageExport,
}

#[derive(Serialize)]
struct Measures {
    #[serde(flatten)]
    cost_usage: CostUsage,
    duration_seconds: f64,
    active_duration_seconds: f64,
}

#[derive(Serialize)]
struct ProjectExport {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(flatten)]
    measures: Measures,
    sessions: Vec<SessionExport>,
}

#[derive(Serialize)]
struct SessionExport {
    id: String,
    agent: String,
    started: String,
    #[serde(flatten)]
    measures: Measures,
    turns: Vec<TurnExport>,
    background: Option<CostUsage>,
}

#[derive(Serialize)]
struct TurnExport {
    id: String,
    started: String,
    prompt_line: Option<String>,
    #[serde(flatten)]
    measures: Measures,
    models: Vec<ModelExport>,
}

#[derive(Serialize)]
struct ModelExport {
    model: String,
    role: &'static str,
    #[serde(flatten)]
    cost_usage: CostUsage,
}

#[derive(Default)]
struct CostTally {
    cost: CostAccumulator,
    usage: Usage,
}

impl CostTally {
    fn add(&mut self, slice: &Slice, table: &PriceTable) {
        if let Some((usage, cost)) = slice.priced(table) {
            self.usage.add(usage);
            self.cost.record(&slice.model, usage.total_tokens(), cost);
        }
    }

    fn summary(&self) -> CostSummary {
        self.cost.clone().finish().0
    }

    fn export(self) -> CostUsage {
        let (cost, unpriced) = self.cost.finish();
        CostUsage {
            cost_usd: cost.known_amount(),
            cost_is_lower_bound: matches!(cost, CostSummary::Partial(_)),
            unpriced_models: unpriced
                .into_iter()
                .map(|entry| UnpricedExport {
                    model: entry.model,
                    tokens: entry.tokens,
                })
                .collect(),
            usage: UsageExport {
                input: self.usage.input_tokens,
                output: self.usage.output_tokens,
                cache_read: self.usage.cache_read_tokens,
                cache_write: self.usage.cache_write_tokens(),
            },
        }
    }
}

#[derive(Default)]
struct Tally {
    cost: CostTally,
    durations: TurnBlockDurations,
}

impl Tally {
    fn add(&mut self, slice: &Slice, table: &PriceTable) {
        self.cost.add(slice, table);
        self.durations.add(slice);
    }

    fn rank(&self) -> (CostSummary, u64) {
        (self.cost.summary(), self.cost.usage.total_tokens())
    }

    fn export(self) -> Measures {
        let (duration_ms, active_ms) = self.durations.totals();
        Measures {
            cost_usage: self.cost.export(),
            duration_seconds: seconds_value(duration_ms),
            active_duration_seconds: seconds_value(active_ms),
        }
    }
}

struct TurnNode {
    started_ms: i64,
    prompt: Option<((i64, i64), String)>,
    tally: Tally,
    models: HashMap<(String, bool), CostTally>,
}

struct SessionNode {
    agent: String,
    started_ms: i64,
    tally: Tally,
    turns: HashMap<String, TurnNode>,
    background: Option<CostTally>,
}

struct ProjectNode {
    tally: Tally,
    sessions: HashMap<String, SessionNode>,
}

fn by_rank(lhs: &(CostSummary, u64), rhs: &(CostSummary, u64)) -> Ordering {
    compare_cost_then_usage(&lhs.0, lhs.1, &rhs.0, rhs.1)
}

fn build_projects(slices: &[Slice], table: &PriceTable) -> (Tally, HashMap<String, ProjectNode>) {
    let mut totals = Tally::default();
    let mut projects: HashMap<String, ProjectNode> = HashMap::new();
    for slice in slices {
        totals.add(slice, table);
        let project = projects
            .entry(slice.project_key.clone())
            .or_insert_with(|| ProjectNode {
                tally: Tally::default(),
                sessions: HashMap::new(),
            });
        project.tally.add(slice, table);
        let session = project
            .sessions
            .entry(slice.session_id.clone())
            .or_insert_with(|| SessionNode {
                agent: slice.agent.clone(),
                started_ms: slice.started_ms(),
                tally: Tally::default(),
                turns: HashMap::new(),
                background: None,
            });
        session.tally.add(slice, table);
        if slice.is_background() {
            session
                .background
                .get_or_insert_with(CostTally::default)
                .add(slice, table);
            continue;
        }
        session.started_ms = session.started_ms.min(slice.started_ms());
        let turn = session
            .turns
            .entry(slice.turn_id.clone())
            .or_insert_with(|| TurnNode {
                started_ms: slice.started_ms(),
                prompt: None,
                tally: Tally::default(),
                models: HashMap::new(),
            });
        turn.started_ms = turn.started_ms.min(slice.started_ms());
        turn.tally.add(slice, table);
        if let Some(line) = &slice.prompt_line {
            let key = (slice.started_ms(), slice.block_start_utc);
            if turn.prompt.as_ref().is_none_or(|(prev, _)| key < *prev) {
                turn.prompt = Some((key, line.clone()));
            }
        }
        if slice.counts_usage {
            turn.models
                .entry((slice.model.clone(), slice.is_subagent))
                .or_default()
                .add(slice, table);
        }
    }
    (totals, projects)
}

fn export_turn<Tz: TimeZone>(id: String, turn: TurnNode, hidden: bool, tz: &Tz) -> TurnExport
where
    Tz::Offset: Display,
{
    let mut models: Vec<((String, bool), CostTally)> = turn.models.into_iter().collect();
    models.sort_by(|((lhs_model, lhs_sub), lhs), ((rhs_model, rhs_sub), rhs)| {
        lhs_sub
            .cmp(rhs_sub)
            .then_with(|| {
                compare_cost_then_usage(
                    &lhs.summary(),
                    lhs.usage.total_tokens(),
                    &rhs.summary(),
                    rhs.usage.total_tokens(),
                )
            })
            .then_with(|| lhs_model.cmp(rhs_model))
    });
    TurnExport {
        id,
        started: iso_in(tz, turn.started_ms),
        prompt_line: if hidden {
            None
        } else {
            turn.prompt.map(|(_, line)| line)
        },
        measures: turn.tally.export(),
        models: models
            .into_iter()
            .map(|((model, is_subagent), tally)| ModelExport {
                model,
                role: if is_subagent { "subagent" } else { "main" },
                cost_usage: tally.export(),
            })
            .collect(),
    }
}

fn export_session<Tz: TimeZone>(
    id: String,
    session: SessionNode,
    hidden: bool,
    tz: &Tz,
) -> SessionExport
where
    Tz::Offset: Display,
{
    let mut turns: Vec<(String, TurnNode)> = session.turns.into_iter().collect();
    turns.sort_by(|(lhs_id, lhs), (rhs_id, rhs)| {
        lhs.started_ms
            .cmp(&rhs.started_ms)
            .then_with(|| lhs_id.cmp(rhs_id))
    });
    SessionExport {
        id,
        agent: session.agent,
        started: iso_in(tz, session.started_ms),
        measures: session.tally.export(),
        turns: turns
            .into_iter()
            .map(|(turn_id, turn)| export_turn(turn_id, turn, hidden, tz))
            .collect(),
        background: session.background.map(CostTally::export),
    }
}

fn export_project<Tz: TimeZone>(
    key: &str,
    project: ProjectNode,
    labels: Option<&ProjectLabels>,
    tz: &Tz,
) -> ProjectExport
where
    Tz::Offset: Display,
{
    let hidden = labels.is_some();
    let name = match labels {
        Some(labels) => labels.label(key),
        None => project_name(key),
    };
    let path = (!hidden && key != UNKNOWN_PROJECT).then(|| key.to_string());
    let mut sessions: Vec<(String, SessionNode)> = project.sessions.into_iter().collect();
    sessions.sort_by(|(lhs_id, lhs), (rhs_id, rhs)| {
        by_rank(&lhs.tally.rank(), &rhs.tally.rank()).then_with(|| lhs_id.cmp(rhs_id))
    });
    ProjectExport {
        name,
        path,
        measures: project.tally.export(),
        sessions: sessions
            .into_iter()
            .map(|(id, session)| export_session(id, session, hidden, tz))
            .collect(),
    }
}

fn project_name(key: &str) -> String {
    std::path::Path::new(key)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map_or_else(|| key.to_string(), String::from)
}

fn period_json<Tz: TimeZone>(
    conn: &Connection,
    table: &PriceTable,
    period: &PeriodSelection,
    filter: &Filter,
    labels: Option<&ProjectLabels>,
    now: &DateTime<Tz>,
) -> Result<String, ExportError>
where
    Tz::Offset: Display,
{
    let window = resolve_period_window(period, now, false);
    let slices = filter.apply(load_slices(
        conn,
        SliceScope::Period {
            start_ms: window.start.timestamp_millis(),
            end_ms: window.end.timestamp_millis(),
        },
    )?);
    let (totals, projects) = build_projects(&slices, table);
    let mut projects: Vec<(String, ProjectNode)> = projects.into_iter().collect();
    projects.sort_by(|(lhs_key, lhs), (rhs_key, rhs)| {
        by_rank(&lhs.tally.rank(), &rhs.tally.rank()).then_with(|| lhs_key.cmp(rhs_key))
    });

    let filter_projects = filter
        .projects()
        .iter()
        .map(|key| labels.map_or_else(|| key.clone(), |labels| labels.label(key)))
        .collect();
    let export = PeriodExport {
        schema: EXPORT_SCHEMA_VERSION,
        generated_at: now.to_rfc3339_opts(SecondsFormat::Secs, false),
        period: PeriodInfo {
            label: period.as_str(),
            start: window.start.to_rfc3339_opts(SecondsFormat::Secs, false),
            end: window.end.to_rfc3339_opts(SecondsFormat::Secs, false),
            timezone: now.offset().to_string(),
        },
        filter: FilterInfo {
            agents: filter.agents().iter().cloned().collect(),
            projects: filter_projects,
            models: filter.models().iter().cloned().collect(),
        },
        hidden: labels.is_some(),
        totals: totals.export(),
        projects: projects
            .into_iter()
            .map(|(key, project)| export_project(&key, project, labels, &now.timezone()))
            .collect(),
    };
    Ok(serde_json::to_string_pretty(&export)?)
}
