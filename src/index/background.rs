use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use rusqlite::{Connection, params};

use super::journal::text_id;
use super::{JournalEntry, history};
use crate::model::Usage;
use crate::source::claude::parser::CostStateRun;

pub(super) const CREATE_COST_STATES: &str = "
    CREATE TABLE IF NOT EXISTS session_cost_states (
        session_id TEXT NOT NULL,
        run_at_ms INTEGER NOT NULL,
        model TEXT NOT NULL,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        cache_read_tokens INTEGER NOT NULL DEFAULT 0,
        cache_creation_5m INTEGER NOT NULL DEFAULT 0,
        cache_creation_1h INTEGER NOT NULL DEFAULT 0,
        agent TEXT NOT NULL,
        cwd TEXT,
        project_root TEXT,
        is_protected INTEGER NOT NULL DEFAULT 0,
        data_folder TEXT NOT NULL,
        reader_version INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (session_id, run_at_ms, model)
    ) WITHOUT ROWID;";

#[derive(Debug, Clone, Copy, Default)]
pub struct SessionProject<'a> {
    pub cwd: Option<&'a str>,
    pub project_root: Option<&'a str>,
    pub is_protected: bool,
}

pub struct BackgroundRuns<'a> {
    pub agent: &'a str,
    pub session_id: &'a str,
    pub data_folder: &'a str,
    pub runs: &'a [CostStateRun],
    pub project: SessionProject<'a>,
    pub reader_version: u32,
}

fn usage_from_row(r: &rusqlite::Row<'_>, from: usize) -> Usage {
    Usage {
        input_tokens: r.get::<_, u64>(from).unwrap_or(0),
        output_tokens: r.get::<_, u64>(from + 1).unwrap_or(0),
        cache_read_tokens: r.get::<_, u64>(from + 2).unwrap_or(0),
        cache_creation_5m: r.get::<_, u64>(from + 3).unwrap_or(0),
        cache_creation_1h: r.get::<_, u64>(from + 4).unwrap_or(0),
    }
}

pub(super) fn message_usage_up_to(
    conn: &Connection,
    session_id: &str,
    timestamp: i64,
) -> Result<HashMap<String, Usage>> {
    let mut stmt = conn.prepare_cached(
        "SELECT m.value,
                SUM(j.input_tokens),
                SUM(j.output_tokens),
                SUM(j.cache_read_tokens),
                SUM(j.cache_creation_5m),
                SUM(j.cache_creation_1h)
         FROM request_journal j
         JOIN journal_text m ON m.id = j.model_ref
         WHERE j.session_ref = (SELECT id FROM journal_text WHERE value = ?1)
           AND j.timestamp <= ?2
         GROUP BY j.model_ref;",
    )?;
    let rows = stmt.query_map(params![session_id, timestamp], |r| {
        Ok((r.get::<_, String>(0)?, usage_from_row(r, 1)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn last_activity(conn: &Connection, session_id: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached(
            "SELECT MAX(timestamp) FROM request_journal
         WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?1) AND timestamp > 0;",
        )?
        .query_row(params![session_id], |r| r.get(0))?)
}

pub(super) fn recorded(
    conn: &Connection,
    session_id: &str,
) -> Result<(usize, HashMap<String, Usage>)> {
    let next_run: usize = conn
        .prepare_cached(
            "SELECT COALESCE(MAX(CAST(substr(turn_id, length(?1) + 13) AS INTEGER)) + 1, 0)
         FROM turn_aggregates
         WHERE session_id = ?1 AND turn_id LIKE '%:background:%'
           AND turn_id NOT LIKE '%:background:otel';",
        )?
        .query_row(params![session_id], |r| r.get(0))?;
    let mut stmt = conn.prepare_cached(
        "SELECT model,
                SUM(input_tokens),
                SUM(output_tokens),
                SUM(cache_read_tokens),
                SUM(cache_creation_5m),
                SUM(cache_creation_1h)
         FROM turn_aggregates
         WHERE session_id = ?1 AND turn_id LIKE '%:background:%'
           AND turn_id NOT LIKE '%:background:otel'
         GROUP BY model;",
    )?;
    let rows = stmt.query_map(params![session_id], |r| {
        Ok((r.get::<_, String>(0)?, usage_from_row(r, 1)))
    })?;
    Ok((next_run, rows.collect::<rusqlite::Result<_>>()?))
}

pub(super) struct BackgroundSlice<'a> {
    pub agent: &'a str,
    pub session_id: &'a str,
    pub run_idx: usize,
    pub model: &'a str,
    pub block_start_utc: i64,
    pub usage: Usage,
    pub project: SessionProject<'a>,
    pub data_folder: &'a str,
    pub reader_version: u32,
}

pub(super) fn insert_slice(conn: &Connection, slice: &BackgroundSlice<'_>) -> Result<()> {
    let turn_id = format!("{}:background:{}", slice.session_id, slice.run_idx);
    let data_folder_ref = text_id(conn, slice.data_folder)?;
    conn.prepare_cached(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms, data_folder_ref, reader_version
        ) VALUES (?1, ?2, ?3, ?4, 0, 0, ?5, ?6, ?7, ?8, ?9, ?10, 0, 0, NULL, ?11, ?12, ?13, NULL, ?14, ?15)
        ON CONFLICT(turn_id, model, is_subagent, is_long_context, block_start_utc) DO UPDATE SET
            input_tokens = MAX(input_tokens, excluded.input_tokens),
            output_tokens = MAX(output_tokens, excluded.output_tokens),
            cache_read_tokens = MAX(cache_read_tokens, excluded.cache_read_tokens),
            cache_creation_5m = MAX(cache_creation_5m, excluded.cache_creation_5m),
            cache_creation_1h = MAX(cache_creation_1h, excluded.cache_creation_1h),
            cwd = COALESCE(excluded.cwd, cwd),
            project_root = COALESCE(excluded.project_root, project_root),
            is_protected = MAX(is_protected, excluded.is_protected),
            reader_version = MAX(reader_version, excluded.reader_version);")?.execute(
        params![
            slice.agent,
            slice.session_id,
            turn_id,
            slice.model,
            slice.block_start_utc,
            slice.usage.input_tokens,
            slice.usage.output_tokens,
            slice.usage.cache_read_tokens,
            slice.usage.cache_creation_5m,
            slice.usage.cache_creation_1h,
            slice.project.cwd,
            slice.project.project_root,
            i32::from(slice.project.is_protected),
            data_folder_ref,
            slice.reader_version,
        ],
    )?;
    Ok(())
}

fn add_usage(map: &mut HashMap<String, Usage>, model: &str, delta: Usage) {
    if delta.is_empty() {
        return;
    }
    let entry = map.entry(model.to_string()).or_default();
    entry.add(delta);
}

fn pending_usage_map(
    entries: &[JournalEntry],
    floor: Option<i64>,
    up_to: Option<i64>,
) -> HashMap<String, Usage> {
    let mut map = HashMap::new();
    let Some(floor_ms) = floor else {
        return map;
    };
    for entry in entries {
        if entry.timestamp < floor_ms && up_to.is_none_or(|limit| entry.timestamp <= limit) {
            add_usage(&mut map, &entry.model, entry.usage());
        }
    }
    map
}

fn merged_usage_maps(
    base: &HashMap<String, Usage>,
    extra: &HashMap<String, Usage>,
) -> HashMap<String, Usage> {
    let mut out = base.clone();
    for (model, usage) in extra {
        add_usage(&mut out, model, *usage);
    }
    out
}

pub(super) struct SavedRun {
    run_at_ms: i64,
    agent: String,
    cwd: Option<String>,
    project_root: Option<String>,
    is_protected: bool,
    data_folder: String,
    reader_version: u32,
    model_usage: HashMap<String, Usage>,
}

fn upsert_cost_states(
    conn: &Connection,
    background: &BackgroundRuns<'_>,
    last_activity: Option<i64>,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO session_cost_states (
            session_id, run_at_ms, model,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            agent, cwd, project_root, is_protected, data_folder, reader_version
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(session_id, run_at_ms, model) DO UPDATE SET
            input_tokens = MAX(input_tokens, excluded.input_tokens),
            output_tokens = MAX(output_tokens, excluded.output_tokens),
            cache_read_tokens = MAX(cache_read_tokens, excluded.cache_read_tokens),
            cache_creation_5m = MAX(cache_creation_5m, excluded.cache_creation_5m),
            cache_creation_1h = MAX(cache_creation_1h, excluded.cache_creation_1h),
            cwd = COALESCE(excluded.cwd, cwd),
            project_root = COALESCE(excluded.project_root, project_root),
            is_protected = MAX(is_protected, excluded.is_protected),
            reader_version = MAX(reader_version, excluded.reader_version);",
    )?;
    for run in background.runs {
        let run_at = run.timestamp.or(last_activity).unwrap_or(run.file_mtime_ms);
        for (model, usage) in &run.model_usage {
            stmt.execute(params![
                background.session_id,
                run_at,
                model,
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens,
                usage.cache_creation_5m,
                usage.cache_creation_1h,
                background.agent,
                background.project.cwd,
                background.project.project_root,
                i32::from(background.project.is_protected),
                background.data_folder,
                background.reader_version,
            ])?;
        }
    }
    Ok(())
}

fn load_saved_runs(conn: &Connection, session_id: &str) -> Result<Vec<SavedRun>> {
    let mut stmt = conn.prepare_cached(
        "SELECT run_at_ms, model,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
                agent, cwd, project_root, is_protected, data_folder, reader_version
         FROM session_cost_states
         WHERE session_id = ?1
         ORDER BY run_at_ms ASC, model ASC;",
    )?;
    let rows = stmt.query_map([session_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            usage_from_row(r, 2),
            r.get::<_, String>(7)?,
            r.get::<_, Option<String>>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, i32>(10)? != 0,
            r.get::<_, String>(11)?,
            r.get::<_, u32>(12)?,
        ))
    })?;
    let mut by_time: BTreeMap<i64, SavedRun> = BTreeMap::new();
    for row in rows {
        let (
            run_at_ms,
            model,
            usage,
            agent,
            cwd,
            project_root,
            is_protected,
            data_folder,
            reader_version,
        ) = row?;
        let entry = by_time.entry(run_at_ms).or_insert_with(|| SavedRun {
            run_at_ms,
            agent,
            cwd,
            project_root,
            is_protected,
            data_folder,
            reader_version,
            model_usage: HashMap::new(),
        });
        entry.model_usage.insert(model, usage);
    }
    Ok(by_time.into_values().collect())
}

pub(super) fn clear_session(conn: &Connection, session_id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached("DELETE FROM session_cost_states WHERE session_id = ?1;")?
        .execute([session_id])?;
    Ok(())
}

fn apply_saved_run(
    conn: &Connection,
    session_id: &str,
    cost_run: &SavedRun,
    msg_usage_map: &HashMap<String, Usage>,
    prev_cum_bg_map: &HashMap<String, Usage>,
    is_below_floor: bool,
    next_run: usize,
) -> Result<(HashMap<String, Usage>, bool)> {
    let all_models: BTreeSet<&String> = cost_run
        .model_usage
        .keys()
        .chain(msg_usage_map.keys())
        .collect();
    let mut cum_bg_map = HashMap::new();
    let mut run_written = false;
    for model in all_models {
        let target = cost_run.model_usage.get(model).copied().unwrap_or_default();
        let msg = msg_usage_map.get(model).copied().unwrap_or_default();
        let cum_bg = target.saturating_sub(msg);
        cum_bg_map.insert(model.clone(), cum_bg);

        if is_below_floor {
            continue;
        }
        let prev = prev_cum_bg_map.get(model).copied().unwrap_or_default();
        let run_bg = cum_bg.saturating_sub(prev);
        if !run_bg.is_empty() {
            insert_slice(
                conn,
                &BackgroundSlice {
                    agent: &cost_run.agent,
                    session_id,
                    run_idx: next_run,
                    model,
                    block_start_utc: (cost_run.run_at_ms / 900_000) * 900_000,
                    usage: run_bg,
                    project: SessionProject {
                        cwd: cost_run.cwd.as_deref(),
                        project_root: cost_run.project_root.as_deref(),
                        is_protected: cost_run.is_protected,
                    },
                    data_folder: &cost_run.data_folder,
                    reader_version: cost_run.reader_version,
                },
            )?;
            run_written = true;
        }
    }
    Ok((cum_bg_map, run_written))
}

pub(super) fn recompute_session(
    conn: &Connection,
    session_id: &str,
    pending_entries: &[JournalEntry],
    floor_ms: Option<i64>,
) -> Result<usize> {
    let saved_runs = load_saved_runs(conn, session_id)?;
    if saved_runs.is_empty() {
        return Ok(0);
    }
    if let Some(floor) = floor_ms {
        conn.prepare_cached(
            "DELETE FROM turn_aggregates
             WHERE session_id = ?1 AND turn_id LIKE '%:background:%'
               AND turn_id NOT LIKE '%:background:otel'
               AND block_start_utc >= ?2;",
        )?
        .execute(params![session_id, floor])?;
    } else {
        conn.prepare_cached(
            "DELETE FROM turn_aggregates
             WHERE session_id = ?1 AND turn_id LIKE '%:background:%'
               AND turn_id NOT LIKE '%:background:otel';",
        )?
        .execute([session_id])?;
    }

    let baseline = history::session_floor_baseline(conn, session_id)?;
    let (mut next_run, recorded_bg) = recorded(conn, session_id)?;
    let mut prev_cum_bg_map = merged_usage_maps(&recorded_bg, &baseline.bg);
    let post_floor_extra = if baseline.from_delete {
        HashMap::new()
    } else {
        pending_usage_map(pending_entries, floor_ms, None)
    };
    let post_floor_baseline = merged_usage_maps(&baseline.msg, &post_floor_extra);

    let mut floor_bg_snapshot: Option<HashMap<String, Usage>> = None;
    let mut written = 0usize;
    for cost_run in &saved_runs {
        let run_at = cost_run.run_at_ms;
        let is_below_floor = floor_ms.is_some_and(|floor| run_at < floor);
        if is_below_floor && baseline.from_delete {
            continue;
        }
        let msg_base = if is_below_floor {
            let chunk_pre = pending_usage_map(pending_entries, floor_ms, Some(run_at));
            merged_usage_maps(&baseline.msg, &chunk_pre)
        } else {
            post_floor_baseline.clone()
        };
        let msg_usage_map =
            merged_usage_maps(&message_usage_up_to(conn, session_id, run_at)?, &msg_base);
        let (cum_bg_map, run_written) = apply_saved_run(
            conn,
            session_id,
            cost_run,
            &msg_usage_map,
            &prev_cum_bg_map,
            is_below_floor,
            next_run,
        )?;
        if is_below_floor {
            floor_bg_snapshot = Some(cum_bg_map.clone());
        } else if run_written {
            next_run += 1;
            written += 1;
        }
        prev_cum_bg_map = cum_bg_map;
    }
    if let Some(bg_map) = floor_bg_snapshot {
        for (model, bg) in bg_map {
            history::upsert_floor_usage(conn, session_id, &model, Usage::default(), Some(bg))?;
        }
    }
    Ok(written)
}

pub(super) fn record_runs(
    conn: &Connection,
    background: &BackgroundRuns<'_>,
    pending_entries: &[JournalEntry],
    floor_ms: Option<i64>,
) -> Result<usize> {
    if background.runs.is_empty() {
        return Ok(0);
    }
    let last_activity = last_activity(conn, background.session_id)?;
    upsert_cost_states(conn, background, last_activity)?;
    recompute_session(conn, background.session_id, pending_entries, floor_ms)
}
