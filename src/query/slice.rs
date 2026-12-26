use std::collections::BTreeMap;

use chrono::{Days, NaiveTime, TimeZone};
use rusqlite::{Connection, Row, params};

use crate::model::Usage;
use crate::price::{PriceTable, RequestCost};
use crate::source::antigravity::reader::AGENT as ANTIGRAVITY;

use super::accumulate::project_key_and_name;
use super::period::UtcDate;

const SLICE_COLUMNS: &str =
    "agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
    input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
    duration_ms, active_duration_ms, prompt_line, project_root, cwd, turn_start_ms";

#[derive(Debug, Clone)]
pub(super) struct Slice {
    pub(super) agent: String,
    pub(super) session_id: String,
    pub(super) turn_id: String,
    pub(super) model: String,
    pub(super) is_subagent: bool,
    pub(super) is_long_context: bool,
    pub(super) block_start_utc: i64,
    pub(super) price_ms: i64,
    pub(super) usage: Usage,
    pub(super) duration_ms: u64,
    pub(super) active_duration_ms: u64,
    pub(super) prompt_line: Option<String>,
    pub(super) project_key: String,
    pub(super) project_name: String,
    pub(super) turn_start_ms: Option<i64>,
    pub(super) counts_usage: bool,
}

impl Slice {
    pub(super) fn is_background(&self) -> bool {
        self.turn_id.contains(":background:")
    }

    pub(super) fn started_ms(&self) -> i64 {
        self.turn_start_ms.unwrap_or(self.block_start_utc)
    }

    pub(super) fn priced(&self, table: &PriceTable) -> Option<(Usage, RequestCost)> {
        self.counts_usage.then(|| {
            let date = UtcDate::of_ms(self.price_ms);
            (
                self.usage,
                table.request_cost(
                    &self.model,
                    date.as_str(),
                    &self.usage,
                    self.is_long_context,
                    self.agent == ANTIGRAVITY,
                ),
            )
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum SliceScope<'a> {
    Period {
        start_ms: i64,
        end_ms: i64,
    },
    Session {
        session_id: &'a str,
        bounds: Option<(i64, i64)>,
    },
    Turn {
        turn_id: &'a str,
        bounds: Option<(i64, i64)>,
    },
}

pub(super) fn load_slices(
    conn: &Connection,
    scope: SliceScope<'_>,
) -> rusqlite::Result<Vec<Slice>> {
    let (key_column, key, bounds) = match scope {
        SliceScope::Period { start_ms, end_ms } => (None, None, Some((start_ms, end_ms))),
        SliceScope::Session { session_id, bounds } => {
            (Some("session_id"), Some(session_id), bounds)
        }
        SliceScope::Turn { turn_id, bounds } => (Some("turn_id"), Some(turn_id), bounds),
    };
    let (start_ms, end_ms) = bounds.unwrap_or((i64::MIN, i64::MAX));
    let key_clause = key_column.map_or_else(String::new, |column| format!(" AND {column} = ?3"));
    let sql = format!(
        "SELECT {SLICE_COLUMNS} FROM turn_aggregates
         WHERE block_start_utc >= ?1 AND block_start_utc < ?2{key_clause}"
    );
    let mut stmt = conn.prepare(&sql)?;
    match key {
        Some(key) => stmt
            .query_map(params![start_ms, end_ms, key], slice_from_row)?
            .collect(),
        None => stmt
            .query_map(params![start_ms, end_ms], slice_from_row)?
            .collect(),
    }
}

fn slice_from_row(r: &Row<'_>) -> rusqlite::Result<Slice> {
    let project_root: Option<String> = r.get(15)?;
    let cwd: Option<String> = r.get(16)?;
    let (project_key, project_name) = project_key_and_name(project_root.as_deref(), cwd.as_deref());
    Ok(Slice {
        agent: r.get(0)?,
        session_id: r.get(1)?,
        turn_id: r.get(2)?,
        model: r.get(3)?,
        is_subagent: r.get::<_, i64>(4)? != 0,
        is_long_context: r.get::<_, i64>(5)? != 0,
        block_start_utc: r.get(6)?,
        price_ms: r.get(6)?,
        usage: Usage {
            input_tokens: r.get(7)?,
            output_tokens: r.get(8)?,
            cache_read_tokens: r.get(9)?,
            cache_creation_5m: r.get(10)?,
            cache_creation_1h: r.get(11)?,
        },
        duration_ms: r.get(12)?,
        active_duration_ms: r.get(13)?,
        prompt_line: r.get(14)?,
        project_key,
        project_name,
        turn_start_ms: r.get(17)?,
        counts_usage: true,
    })
}

const DAY_COLUMNS: &str =
    "agent, session_id, turn_id, model, is_subagent, is_long_context, day_start_utc, day_end_utc,
    block_start_utc, price_day_utc, input_tokens, output_tokens, cache_read_tokens, cache_creation_5m,
    cache_creation_1h, duration_ms, active_duration_ms, prompt_line, project_root, cwd, turn_start_ms";
const LONGEST_DAY_MS: i64 = 2 * 86_400_000;

struct DayRow {
    day_start: i64,
    day_end: i64,
    slice: Slice,
}

pub(super) fn load_period_slices<Tz: TimeZone>(
    conn: &Connection,
    start_ms: i64,
    end_ms: i64,
    tz: &Tz,
) -> rusqlite::Result<Vec<Slice>> {
    let mut days = local_days(start_ms, end_ms, tz);
    if days.is_empty() {
        return load_slices(conn, SliceScope::Period { start_ms, end_ms });
    }

    let mut dirty = conn.prepare_cached(
        "SELECT block_start_utc FROM day_dirty WHERE block_start_utc >= ?1 AND block_start_utc < ?2",
    )?;
    let dirty_blocks = dirty
        .query_map(params![start_ms, end_ms], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for block in dirty_blocks {
        drop_days_overlapping(&mut days, block, block + 1);
    }

    let rows = load_day_rows(conn, start_ms, end_ms)?;
    for row in &rows {
        if days.get(&row.day_start) != Some(&row.day_end) {
            drop_days_overlapping(&mut days, row.day_start, row.day_end);
        }
    }

    let mut slices: Vec<Slice> = rows
        .into_iter()
        .filter(|row| days.get(&row.day_start) == Some(&row.day_end))
        .map(|row| row.slice)
        .collect();
    let mut cursor = start_ms;
    for (&day_start, &day_end) in &days {
        if cursor < day_start {
            slices.extend(load_slices(
                conn,
                SliceScope::Period {
                    start_ms: cursor,
                    end_ms: day_start,
                },
            )?);
        }
        cursor = day_end;
    }
    if cursor < end_ms {
        slices.extend(load_slices(
            conn,
            SliceScope::Period {
                start_ms: cursor,
                end_ms,
            },
        )?);
    }
    Ok(slices)
}

fn local_days<Tz: TimeZone>(start_ms: i64, end_ms: i64, tz: &Tz) -> BTreeMap<i64, i64> {
    let mut days = BTreeMap::new();
    let Some(first) = tz.timestamp_millis_opt(start_ms).single() else {
        return days;
    };
    let midnight_ms = |date: chrono::NaiveDate| {
        tz.from_local_datetime(&date.and_time(NaiveTime::MIN))
            .single()
            .map(|dt| dt.timestamp_millis())
    };
    let mut date = first.date_naive();
    while let Some(day_start) = midnight_ms(date) {
        if day_start >= end_ms {
            break;
        }
        let Some(next) = date.checked_add_days(Days::new(1)) else {
            break;
        };
        let Some(day_end) = midnight_ms(next) else {
            date = next;
            continue;
        };
        if day_start >= start_ms && day_end <= end_ms {
            days.insert(day_start, day_end);
        }
        date = next;
    }
    days
}

fn drop_days_overlapping(days: &mut BTreeMap<i64, i64>, start_ms: i64, end_ms: i64) {
    let overlapping: Vec<i64> = days
        .range(..end_ms)
        .filter(|&(_, &day_end)| day_end > start_ms)
        .map(|(&day_start, _)| day_start)
        .collect();
    for day_start in overlapping {
        days.remove(&day_start);
    }
}

fn load_day_rows(conn: &Connection, start_ms: i64, end_ms: i64) -> rusqlite::Result<Vec<DayRow>> {
    let sql = format!(
        "SELECT {DAY_COLUMNS} FROM turn_days
         WHERE day_start_utc >= ?1 AND day_start_utc < ?2 AND day_end_utc > ?3"
    );
    let mut stmt = conn.prepare(&sql)?;
    stmt.query_map(
        params![start_ms - LONGEST_DAY_MS, end_ms, start_ms],
        day_row_from_row,
    )?
    .collect()
}

fn day_row_from_row(r: &Row<'_>) -> rusqlite::Result<DayRow> {
    let project_root: Option<String> = r.get(18)?;
    let cwd: Option<String> = r.get(19)?;
    let (project_key, project_name) = project_key_and_name(project_root.as_deref(), cwd.as_deref());
    Ok(DayRow {
        day_start: r.get(6)?,
        day_end: r.get(7)?,
        slice: Slice {
            agent: r.get(0)?,
            session_id: r.get(1)?,
            turn_id: r.get(2)?,
            model: r.get(3)?,
            is_subagent: r.get::<_, i64>(4)? != 0,
            is_long_context: r.get::<_, i64>(5)? != 0,
            block_start_utc: r.get(8)?,
            price_ms: r.get(9)?,
            usage: Usage {
                input_tokens: r.get(10)?,
                output_tokens: r.get(11)?,
                cache_read_tokens: r.get(12)?,
                cache_creation_5m: r.get(13)?,
                cache_creation_1h: r.get(14)?,
            },
            duration_ms: r.get(15)?,
            active_duration_ms: r.get(16)?,
            prompt_line: r.get(17)?,
            project_key,
            project_name,
            turn_start_ms: Some(r.get(20)?),
            counts_usage: true,
        },
    })
}
