use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use rusqlite::Connection;

use crate::index::rollouts::live_rollouts;
use crate::index::{all_quota, legacy_sessions};
use crate::model::Usage;
use crate::price::{CostSummary, PriceTable, RequestCost};
use crate::project::{OsFileSystem, resolve_project};
use crate::quota::AccountQuota;
pub use crate::source::claude::live::LiveSessionState;
use crate::source::claude::live::{RunningSession, scan_running_claude_sessions};
use crate::source::folders::{FolderAgent, ListedFolder};
use crate::source::process::PidChecker;

use super::accumulate::{CostAccumulator, project_key_and_name};
use super::filter::{Filter, FilterChoices};
use super::period::{epoch_ms_to_utc_date, local_today_start_ms};
use super::slice::{Slice, SliceScope, load_slices};
use super::sources::{folders_on, sources_notice_count, tilde_path};

const SPARKLINE_WINDOW_MS: i64 = 30 * 60 * 1000;

pub(super) struct LiveRun {
    pub session: RunningSession,
    pub agent: &'static str,
}

pub(super) fn live_runs<P: PidChecker>(
    conn: &Connection,
    dirs: &[PathBuf],
    checker: &P,
    now_ms: i64,
) -> rusqlite::Result<Vec<LiveRun>> {
    let (rollout_dirs, claude_dirs): (Vec<PathBuf>, Vec<PathBuf>) = dirs
        .iter()
        .cloned()
        .partition(|dir| FolderAgent::detect(dir).reads_rollouts());
    let mut runs: Vec<LiveRun> = scan_running_claude_sessions(&claude_dirs, checker)
        .into_iter()
        .map(|session| LiveRun {
            session,
            agent: FolderAgent::ClaudeCode.name(),
        })
        .collect();
    let rollout_folders: Vec<(String, &'static str)> = rollout_dirs
        .iter()
        .map(|dir| {
            (
                dir.to_string_lossy().into_owned(),
                FolderAgent::detect(dir).name(),
            )
        })
        .collect();
    let folder_keys: Vec<String> = rollout_folders.iter().map(|(key, _)| key.clone()).collect();
    for live in live_rollouts(conn, &folder_keys, now_ms)? {
        let agent = rollout_folders
            .iter()
            .find(|(key, _)| *key == live.data_folder)
            .map_or(FolderAgent::Codex.name(), |(_, agent)| agent);
        runs.push(LiveRun {
            session: RunningSession {
                pid: 0,
                session_id: live.session_id,
                cwd: live.cwd,
                state: if live.turn_open {
                    LiveSessionState::Working
                } else {
                    LiveSessionState::Idle
                },
                started_at_ms: None,
            },
            agent,
        });
    }
    Ok(runs)
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraySnapshot {
    pub today_cost: CostSummary,
    pub formatted_cost: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveSessionItem {
    pub session_id: String,
    pub agent: String,
    pub project_key: String,
    pub project_name: String,
    pub is_protected: bool,
    pub state: LiveSessionState,
    pub prompt_line: Option<String>,
    pub turn_usage: Usage,
    pub turn_cost: CostSummary,
    pub turn_duration_ms: i64,
    pub session_usage: Usage,
    pub session_cost: CostSummary,
    pub session_duration_ms: i64,
    pub sparkline_cost_per_minute: [f64; 30],
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveSnapshot {
    pub today_cost: CostSummary,
    pub formatted_today_cost: String,
    pub sessions: Vec<LiveSessionItem>,
    pub choices: FilterChoices,
    pub legacy_sessions_count: u64,
    pub sources_notices: usize,
    pub hidden: bool,
    pub quotas: Vec<AccountQuota>,
    pub now_ms: i64,
}

struct JournalRequest {
    model: String,
    timestamp: Option<i64>,
    is_long_context: bool,
    usage: Usage,
    cache_writes_unrecorded: bool,
}

const REQUEST_COLUMNS: &str =
    "m.value AS model, j.timestamp, j.is_long_context, j.input_tokens, j.output_tokens,
    j.cache_read_tokens, j.cache_creation_5m, j.cache_creation_1h,
    j.message_id LIKE 'antigravity:%' AS cache_writes_unrecorded";
const REQUEST_SOURCE: &str = "request_journal j JOIN journal_text m ON m.id = j.model_ref";
const SESSION_IS_1: &str = "j.session_ref = (SELECT id FROM journal_text WHERE value = ?1)";
const NOT_BACKGROUND_TURN: &str =
    "(SELECT value FROM journal_text WHERE id = j.turn_ref) NOT LIKE '%:background:%'";
const AGGREGATE_COLUMNS: &str =
    "model, block_start_utc AS timestamp, is_long_context, input_tokens, output_tokens,
    cache_read_tokens, cache_creation_5m, cache_creation_1h,
    agent = 'Antigravity' AS cache_writes_unrecorded";
const USES_TOKENS: &str = "input_tokens + output_tokens + cache_read_tokens
    + cache_creation_5m + cache_creation_1h > 0";

fn load_requests<P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
) -> rusqlite::Result<Vec<JournalRequest>> {
    let mut stmt = conn.prepare_cached(sql)?;
    stmt.query_map(params, |row| {
        Ok(JournalRequest {
            model: row.get(0)?,
            timestamp: row.get(1)?,
            is_long_context: row.get::<_, i64>(2)? != 0,
            usage: Usage {
                input_tokens: row.get(3)?,
                output_tokens: row.get(4)?,
                cache_read_tokens: row.get(5)?,
                cache_creation_5m: row.get(6)?,
                cache_creation_1h: row.get(7)?,
            },
            cache_writes_unrecorded: row.get::<_, i64>(8)? != 0,
        })
    })?
    .collect()
}

fn request_cost(table: &PriceTable, request: &JournalRequest) -> RequestCost {
    let date = epoch_ms_to_utc_date(request.timestamp.unwrap_or(0));
    table.request_cost(
        &request.model,
        &date,
        &request.usage,
        request.is_long_context,
        request.cache_writes_unrecorded,
    )
}

fn price_requests(
    requests: &[JournalRequest],
    table: &PriceTable,
    filter: &Filter,
) -> (Usage, CostSummary) {
    let mut usage = Usage::default();
    let mut cost = CostAccumulator::default();
    for request in requests.iter().filter(|r| filter.keeps_model(&r.model)) {
        usage.add(request.usage);
        cost.record(
            &request.model,
            request.usage.total_tokens(),
            request_cost(table, request),
        );
    }
    (usage, cost.finish().0)
}

pub fn query_today_cost(
    conn: &Connection,
    table: &PriceTable,
    now: DateTime<Local>,
) -> rusqlite::Result<CostSummary> {
    let sql = format!(
        "SELECT {AGGREGATE_COLUMNS} FROM turn_aggregates
         WHERE block_start_utc >= ?1 AND {USES_TOKENS}"
    );
    let rows = load_requests(conn, &sql, [local_today_start_ms(now)])?;
    Ok(price_requests(&rows, table, &Filter::default()).1)
}

pub(super) fn session_start_ms(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT MIN(ts) FROM (
            SELECT MIN(turn_start_ms) AS ts FROM turn_aggregates
             WHERE session_id = ?1 AND turn_start_ms IS NOT NULL
            UNION ALL
            SELECT MIN(timestamp) FROM request_journal
             WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?1)
            UNION ALL
            SELECT MIN(block_start_utc) FROM turn_aggregates
             WHERE session_id = ?1 AND turn_id LIKE '%:background:%'
        );",
        [session_id],
        |r| r.get(0),
    )
}

fn session_requests(conn: &Connection, session_id: &str) -> rusqlite::Result<Vec<JournalRequest>> {
    let sql = format!(
        "SELECT {REQUEST_COLUMNS} FROM {REQUEST_SOURCE} WHERE {SESSION_IS_1} AND {NOT_BACKGROUND_TURN}
         UNION ALL
         SELECT {AGGREGATE_COLUMNS} FROM turn_aggregates
         WHERE session_id = ?1 AND turn_id LIKE '%:background:%'"
    );
    load_requests(conn, &sql, [session_id])
}

fn turn_requests(
    conn: &Connection,
    session_id: &str,
    turn_id: &str,
) -> rusqlite::Result<Vec<JournalRequest>> {
    let sql = format!(
        "SELECT {REQUEST_COLUMNS} FROM {REQUEST_SOURCE} WHERE {SESSION_IS_1}
         AND j.turn_ref = (SELECT id FROM journal_text WHERE value = ?2)"
    );
    load_requests(conn, &sql, [session_id, turn_id])
}

fn query_session_sparkline(
    conn: &Connection,
    table: &PriceTable,
    filter: &Filter,
    session_id: &str,
    window_start_ms: i64,
    now_ms: i64,
) -> rusqlite::Result<[f64; 30]> {
    let sql = format!(
        "SELECT {REQUEST_COLUMNS} FROM {REQUEST_SOURCE}
         WHERE {SESSION_IS_1} AND j.timestamp >= ?2 AND j.timestamp <= ?3"
    );
    let requests = load_requests(
        conn,
        &sql,
        rusqlite::params![session_id, window_start_ms, now_ms],
    )?;
    let mut sparkline = [0.0f64; 30];
    for request in requests.iter().filter(|r| filter.keeps_model(&r.model)) {
        let (Some(cost), Some(ts)) = (request_cost(table, request).amount(), request.timestamp)
        else {
            continue;
        };
        if let Ok(bucket) = usize::try_from((ts - window_start_ms) / 60_000)
            && let Some(slot) = sparkline.get_mut(bucket)
            && ts >= window_start_ms
        {
            *slot += cost;
        }
    }
    Ok(sparkline)
}

struct LiveProject {
    key: String,
    name: String,
    is_protected: bool,
}

fn resolve_live_project(conn: &Connection, running: &RunningSession) -> LiveProject {
    let stored: Option<(Option<String>, Option<String>, i64)> = conn
        .query_row(
            "SELECT project_root, cwd, is_protected FROM turn_aggregates WHERE session_id = ?1 LIMIT 1;",
            [&running.session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();

    let (root, cwd, is_protected) = match stored {
        Some((root, cwd, protected)) => (root, cwd, protected == 1),
        None => match running.cwd.as_deref() {
            Some(cwd) => {
                let resolved = resolve_project(&OsFileSystem, cwd, None, None);
                (Some(resolved.root), None, resolved.is_protected)
            }
            None => (None, None, false),
        },
    };
    let (key, name) = project_key_and_name(root.as_deref(), cwd.as_deref());
    LiveProject {
        key,
        name,
        is_protected,
    }
}

fn query_live_turn(
    conn: &Connection,
    table: &PriceTable,
    filter: &Filter,
    session_id: &str,
    state: LiveSessionState,
    now_ms: i64,
    session_duration_ms: i64,
) -> rusqlite::Result<(Option<String>, Usage, CostSummary, i64)> {
    let latest_turn_info: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT turn_id, MIN(turn_start_ms) FROM turn_aggregates
             WHERE session_id = ?1 AND turn_id NOT LIKE '%:background:%'
             GROUP BY turn_id
             ORDER BY COALESCE(MIN(turn_start_ms), 0) DESC, turn_id DESC
             LIMIT 1;",
            [session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();

    let current_turn_id = latest_turn_info.map(|(tid, _)| tid).or_else(|| {
        conn.query_row(
            "SELECT t.value FROM request_journal j JOIN journal_text t ON t.id = j.turn_ref
                 WHERE j.session_ref = (SELECT id FROM journal_text WHERE value = ?1)
                 ORDER BY j.timestamp DESC LIMIT 1;",
            [session_id],
            |r| r.get(0),
        )
        .ok()
    });

    let Some(ref turn_id) = current_turn_id else {
        return Ok((None, Usage::default(), CostSummary::Known(0.0), 0));
    };

    let prompt_line: Option<String> = conn
        .query_row(
            "SELECT prompt_line FROM turn_aggregates WHERE session_id = ?1 AND turn_id = ?2 AND prompt_line IS NOT NULL LIMIT 1;",
            [session_id, turn_id],
            |r| r.get(0),
        )
        .ok();

    let requests = turn_requests(conn, session_id, turn_id)?;
    let (t_usage, t_cost) = price_requests(&requests, table, filter);
    let t_min_ts = requests.iter().filter_map(|r| r.timestamp).min();

    let t_start_agg: Option<i64> = conn
        .query_row(
            "SELECT MIN(turn_start_ms) FROM turn_aggregates WHERE session_id = ?1 AND turn_id = ?2 AND turn_start_ms IS NOT NULL;",
            [session_id, turn_id],
            |r| r.get(0),
        )
        .ok()
        .flatten();

    let t_start = t_start_agg.or(t_min_ts);

    let t_dur = if let Some(start) = t_start {
        if state == LiveSessionState::Idle {
            let t_last_req: Option<i64> = conn
                .query_row(
                    "SELECT MAX(timestamp) FROM request_journal
                     WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?1)
                       AND turn_ref = (SELECT id FROM journal_text WHERE value = ?2);",
                    [session_id, turn_id],
                    |r| r.get(0),
                )
                .ok()
                .flatten();
            let end = t_last_req.unwrap_or(start);
            (end - start).max(0)
        } else {
            (now_ms - start).max(0)
        }
    } else {
        0
    };

    let t_dur = t_dur.min(session_duration_ms);

    Ok((prompt_line, t_usage, t_cost, t_dur))
}

fn build_live_session_item(
    conn: &Connection,
    table: &PriceTable,
    filter: &Filter,
    run: &LiveRun,
    now_ms: i64,
) -> rusqlite::Result<Option<LiveSessionItem>> {
    let running = &run.session;
    let agent = run.agent;
    let has_work: bool = conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM turn_aggregates WHERE session_id = ?1);")?
        .query_row([&running.session_id], |r| r.get(0))?;
    if !has_work {
        return Ok(None);
    }
    let project = resolve_live_project(conn, running);
    if !filter.keeps_agent(agent) || !filter.keeps_project(&project.key) {
        return Ok(None);
    }

    let requests = session_requests(conn, &running.session_id)?;
    if !filter.models().is_empty() && !requests.iter().any(|r| filter.keeps_model(&r.model)) {
        return Ok(None);
    }
    let (session_usage, session_cost) = price_requests(&requests, table, filter);
    let session_start_ms = session_start_ms(conn, &running.session_id)?;
    let session_duration_ms = session_start_ms.map_or(0, |start| (now_ms - start).max(0));

    let (prompt_line, turn_usage, turn_cost, turn_duration_ms) = query_live_turn(
        conn,
        table,
        filter,
        &running.session_id,
        running.state,
        now_ms,
        session_duration_ms,
    )?;

    let sparkline = query_session_sparkline(
        conn,
        table,
        filter,
        &running.session_id,
        now_ms - SPARKLINE_WINDOW_MS,
        now_ms,
    )?;

    Ok(Some(LiveSessionItem {
        session_id: running.session_id.clone(),
        agent: agent.to_string(),
        project_key: project.key,
        project_name: project.name,
        is_protected: project.is_protected,
        state: running.state,
        prompt_line,
        turn_usage,
        turn_cost,
        turn_duration_ms,
        session_usage,
        session_cost,
        session_duration_ms,
        sparkline_cost_per_minute: sparkline,
    }))
}

pub fn query_account_quotas(
    conn: &Connection,
    listed: &[ListedFolder],
    home: Option<&Path>,
) -> rusqlite::Result<Vec<AccountQuota>> {
    let active: Vec<&ListedFolder> = listed
        .iter()
        .filter(|folder| !folder.off && !folder.gone && !folder.blocked)
        .collect();
    let mut counts: HashMap<FolderAgent, usize> = HashMap::new();
    for folder in &active {
        *counts.entry(folder.agent).or_insert(0) += 1;
    }
    let mut stored = all_quota(conn)?;
    let mut out = Vec::with_capacity(active.len());
    for folder in active {
        let count = counts.get(&folder.agent).copied().unwrap_or(0);
        let label = if count > 1 {
            tilde_path(&folder.path, home)
        } else {
            folder.agent.name().to_string()
        };
        let key = folder.path.to_string_lossy();
        let windows = stored.remove(key.as_ref()).unwrap_or_default();
        out.push(AccountQuota {
            agent: folder.agent.name().to_string(),
            data_folder: folder.path.clone(),
            label,
            windows,
        });
    }
    Ok(out)
}

pub fn query_live_snapshot<P: PidChecker>(
    conn: &Connection,
    table: &PriceTable,
    claude_dirs: &[PathBuf],
    checker: &P,
    filter: &Filter,
    now: DateTime<Local>,
) -> rusqlite::Result<LiveSnapshot> {
    let listed = folders_on(claude_dirs);
    query_live_snapshot_with_folders(
        conn,
        table,
        claude_dirs,
        &listed,
        None,
        checker,
        filter,
        now,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn query_live_snapshot_with_folders<P: PidChecker>(
    conn: &Connection,
    table: &PriceTable,
    claude_dirs: &[PathBuf],
    listed: &[ListedFolder],
    home: Option<&Path>,
    checker: &P,
    filter: &Filter,
    now: DateTime<Local>,
) -> rusqlite::Result<LiveSnapshot> {
    LiveInputs::load(conn, table, claude_dirs, listed, home, checker, now)?
        .snapshot(conn, table, filter)
}

pub(super) struct LiveInputs {
    today_cost: CostSummary,
    runs: Vec<LiveRun>,
    today: Vec<Slice>,
    legacy_sessions_count: u64,
    sources_notices: usize,
    quotas: Vec<AccountQuota>,
    now_ms: i64,
}

impl LiveInputs {
    pub(super) fn load<P: PidChecker>(
        conn: &Connection,
        table: &PriceTable,
        claude_dirs: &[PathBuf],
        listed: &[ListedFolder],
        home: Option<&Path>,
        checker: &P,
        now: DateTime<Local>,
    ) -> rusqlite::Result<Self> {
        let now_ms = now.timestamp_millis();
        let today = load_slices(
            conn,
            SliceScope::Period {
                start_ms: local_today_start_ms(now),
                end_ms: i64::MAX,
            },
        )?;
        let legacy_sessions_count = legacy_sessions(conn)?;
        Ok(Self {
            today_cost: query_today_cost(conn, table, now)?,
            runs: live_runs(conn, claude_dirs, checker, now_ms)?,
            today,
            legacy_sessions_count,
            sources_notices: sources_notice_count(conn, listed, legacy_sessions_count).unwrap_or(0),
            quotas: query_account_quotas(conn, listed, home)?,
            now_ms,
        })
    }

    pub(super) fn snapshot(
        &self,
        conn: &Connection,
        table: &PriceTable,
        filter: &Filter,
    ) -> rusqlite::Result<LiveSnapshot> {
        let mut sessions = Vec::new();
        for run in &self.runs {
            if let Some(item) = build_live_session_item(conn, table, filter, run, self.now_ms)? {
                sessions.push(item);
            }
        }
        Ok(LiveSnapshot {
            today_cost: self.today_cost.clone(),
            formatted_today_cost: self.today_cost.format_tray(),
            sessions,
            choices: FilterChoices::from_slices(&self.today, filter),
            legacy_sessions_count: self.legacy_sessions_count,
            sources_notices: self.sources_notices,
            hidden: false,
            quotas: self.quotas.clone(),
            now_ms: self.now_ms,
        })
    }
}
