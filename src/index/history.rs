use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{Index, JournalEntry, day_rollup, journal};
use crate::model::Usage;

pub(super) const CREATE_FLOOR_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS history_floor (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        floor_ms INTEGER NOT NULL
    ) WITHOUT ROWID;";

pub(super) const CREATE_SESSION_FLOOR_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS history_session_floor (
        session_id TEXT NOT NULL,
        model TEXT NOT NULL,
        msg_input INTEGER NOT NULL DEFAULT 0,
        msg_output INTEGER NOT NULL DEFAULT 0,
        msg_cache_read INTEGER NOT NULL DEFAULT 0,
        msg_cache_5m INTEGER NOT NULL DEFAULT 0,
        msg_cache_1h INTEGER NOT NULL DEFAULT 0,
        bg_input INTEGER NOT NULL DEFAULT 0,
        bg_output INTEGER NOT NULL DEFAULT 0,
        bg_cache_read INTEGER NOT NULL DEFAULT 0,
        bg_cache_5m INTEGER NOT NULL DEFAULT 0,
        bg_cache_1h INTEGER NOT NULL DEFAULT 0,
        from_delete INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (session_id, model)
    ) WITHOUT ROWID;";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryCut {
    Before(i64),
    All(i64),
}

pub(super) fn history_floor_in_conn(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT floor_ms FROM main.history_floor WHERE id = 1;")?
        .query_row([], |r| r.get(0))
        .optional()?)
}

pub fn oldest_day_ms(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT MIN(block_start_utc) FROM main.turn_aggregates;")?
        .query_row([], |r| r.get(0))?)
}

#[derive(Debug, Default)]
pub(super) struct SessionFloorBaseline {
    pub from_delete: bool,
    pub msg: HashMap<String, Usage>,
    pub bg: HashMap<String, Usage>,
}

pub(super) fn session_floor_baseline(
    conn: &Connection,
    session_id: &str,
) -> Result<SessionFloorBaseline> {
    let mut stmt = conn.prepare_cached(
        "SELECT model,
                msg_input, msg_output, msg_cache_read, msg_cache_5m, msg_cache_1h,
                bg_input, bg_output, bg_cache_read, bg_cache_5m, bg_cache_1h,
                from_delete
         FROM history_session_floor
         WHERE session_id = ?1;",
    )?;
    let mut out = SessionFloorBaseline::default();
    let rows = stmt.query_map([session_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            Usage {
                input_tokens: r.get(1)?,
                output_tokens: r.get(2)?,
                cache_read_tokens: r.get(3)?,
                cache_creation_5m: r.get(4)?,
                cache_creation_1h: r.get(5)?,
            },
            Usage {
                input_tokens: r.get(6)?,
                output_tokens: r.get(7)?,
                cache_read_tokens: r.get(8)?,
                cache_creation_5m: r.get(9)?,
                cache_creation_1h: r.get(10)?,
            },
            r.get::<_, i64>(11)? != 0,
        ))
    })?;
    for row in rows {
        let (model, msg, bg, from_del) = row?;
        out.from_delete |= from_del;
        if !msg.is_empty() {
            out.msg.insert(model.clone(), msg);
        }
        if !bg.is_empty() {
            out.bg.insert(model, bg);
        }
    }
    Ok(out)
}

pub(super) fn clear_session_floor(conn: &Connection, session_id: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM history_session_floor WHERE session_id = ?1;")?
        .execute([session_id])?;
    Ok(())
}

pub(super) fn upsert_floor_usage(
    conn: &Connection,
    session_id: &str,
    model: &str,
    msg_delta: Usage,
    bg_override: Option<Usage>,
) -> Result<()> {
    let bg = bg_override.unwrap_or_default();
    let replace_bg = i64::from(bg_override.is_some());
    conn.prepare_cached(
        "INSERT INTO history_session_floor (
            session_id, model,
            msg_input, msg_output, msg_cache_read, msg_cache_5m, msg_cache_1h,
            bg_input, bg_output, bg_cache_read, bg_cache_5m, bg_cache_1h,
            from_delete
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0)
        ON CONFLICT(session_id, model) DO UPDATE SET
            msg_input = msg_input + excluded.msg_input,
            msg_output = msg_output + excluded.msg_output,
            msg_cache_read = msg_cache_read + excluded.msg_cache_read,
            msg_cache_5m = msg_cache_5m + excluded.msg_cache_5m,
            msg_cache_1h = msg_cache_1h + excluded.msg_cache_1h,
            bg_input = CASE WHEN ?13 = 1 THEN excluded.bg_input ELSE bg_input END,
            bg_output = CASE WHEN ?13 = 1 THEN excluded.bg_output ELSE bg_output END,
            bg_cache_read = CASE WHEN ?13 = 1 THEN excluded.bg_cache_read ELSE bg_cache_read END,
            bg_cache_5m = CASE WHEN ?13 = 1 THEN excluded.bg_cache_5m ELSE bg_cache_5m END,
            bg_cache_1h = CASE WHEN ?13 = 1 THEN excluded.bg_cache_1h ELSE bg_cache_1h END;",
    )?
    .execute(params![
        session_id,
        model,
        msg_delta.input_tokens,
        msg_delta.output_tokens,
        msg_delta.cache_read_tokens,
        msg_delta.cache_creation_5m,
        msg_delta.cache_creation_1h,
        bg.input_tokens,
        bg.output_tokens,
        bg.cache_read_tokens,
        bg.cache_creation_5m,
        bg.cache_creation_1h,
        replace_bg,
    ])?;
    Ok(())
}

pub(super) fn add_skipped_entries(
    conn: &Connection,
    session_id: &str,
    entries: &[JournalEntry],
    floor_ms: Option<i64>,
) -> Result<()> {
    let Some(floor) = floor_ms else {
        return Ok(());
    };
    let mut by_model: HashMap<&str, Usage> = HashMap::new();
    for entry in entries {
        if entry.timestamp < floor {
            let total = by_model.entry(&entry.model).or_default();
            total.add(entry.usage());
        }
    }
    for (model, usage) in by_model {
        if !usage.is_empty() {
            upsert_floor_usage(conn, session_id, model, usage, None)?;
        }
    }
    Ok(())
}

fn advance_floor(conn: &Connection, floor_ms: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO history_floor (id, floor_ms) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET floor_ms = MAX(floor_ms, excluded.floor_ms);",
    )?
    .execute([floor_ms])?;
    Ok(())
}

fn record_deleted_baseline(tx: &Connection, before_ms: Option<i64>) -> Result<()> {
    let msg_sql = if before_ms.is_some() {
        "INSERT INTO history_session_floor (
            session_id, model,
            msg_input, msg_output, msg_cache_read, msg_cache_5m, msg_cache_1h,
            from_delete
         )
         SELECT s.value, m.value,
                SUM(j.input_tokens), SUM(j.output_tokens), SUM(j.cache_read_tokens),
                SUM(j.cache_creation_5m), SUM(j.cache_creation_1h), 1
         FROM request_journal j
         JOIN journal_text s ON s.id = j.session_ref
         JOIN journal_text m ON m.id = j.model_ref
         WHERE j.timestamp < ?1
         GROUP BY s.value, m.value
         ON CONFLICT(session_id, model) DO UPDATE SET
            msg_input = msg_input + excluded.msg_input,
            msg_output = msg_output + excluded.msg_output,
            msg_cache_read = msg_cache_read + excluded.msg_cache_read,
            msg_cache_5m = msg_cache_5m + excluded.msg_cache_5m,
            msg_cache_1h = msg_cache_1h + excluded.msg_cache_1h,
            from_delete = 1;"
    } else {
        "INSERT INTO history_session_floor (
            session_id, model,
            msg_input, msg_output, msg_cache_read, msg_cache_5m, msg_cache_1h,
            from_delete
         )
         SELECT s.value, m.value,
                SUM(j.input_tokens), SUM(j.output_tokens), SUM(j.cache_read_tokens),
                SUM(j.cache_creation_5m), SUM(j.cache_creation_1h), 1
         FROM request_journal j
         JOIN journal_text s ON s.id = j.session_ref
         JOIN journal_text m ON m.id = j.model_ref
         GROUP BY s.value, m.value
         ON CONFLICT(session_id, model) DO UPDATE SET
            msg_input = msg_input + excluded.msg_input,
            msg_output = msg_output + excluded.msg_output,
            msg_cache_read = msg_cache_read + excluded.msg_cache_read,
            msg_cache_5m = msg_cache_5m + excluded.msg_cache_5m,
            msg_cache_1h = msg_cache_1h + excluded.msg_cache_1h,
            from_delete = 1;"
    };
    let bg_sql = if before_ms.is_some() {
        "INSERT INTO history_session_floor (
            session_id, model,
            bg_input, bg_output, bg_cache_read, bg_cache_5m, bg_cache_1h,
            from_delete
         )
         SELECT session_id, model,
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens),
                SUM(cache_creation_5m), SUM(cache_creation_1h), 1
         FROM turn_aggregates
         WHERE turn_id LIKE '%:background:%' AND block_start_utc < ?1
         GROUP BY session_id, model
         ON CONFLICT(session_id, model) DO UPDATE SET
            bg_input = bg_input + excluded.bg_input,
            bg_output = bg_output + excluded.bg_output,
            bg_cache_read = bg_cache_read + excluded.bg_cache_read,
            bg_cache_5m = bg_cache_5m + excluded.bg_cache_5m,
            bg_cache_1h = bg_cache_1h + excluded.bg_cache_1h,
            from_delete = 1;"
    } else {
        "INSERT INTO history_session_floor (
            session_id, model,
            bg_input, bg_output, bg_cache_read, bg_cache_5m, bg_cache_1h,
            from_delete
         )
         SELECT session_id, model,
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens),
                SUM(cache_creation_5m), SUM(cache_creation_1h), 1
         FROM turn_aggregates
         WHERE turn_id LIKE '%:background:%'
         GROUP BY session_id, model
         ON CONFLICT(session_id, model) DO UPDATE SET
            bg_input = bg_input + excluded.bg_input,
            bg_output = bg_output + excluded.bg_output,
            bg_cache_read = bg_cache_read + excluded.bg_cache_read,
            bg_cache_5m = bg_cache_5m + excluded.bg_cache_5m,
            bg_cache_1h = bg_cache_1h + excluded.bg_cache_1h,
            from_delete = 1;"
    };
    if let Some(cut) = before_ms {
        tx.prepare_cached(msg_sql)?.execute([cut])?;
        tx.prepare_cached(bg_sql)?.execute([cut])?;
    } else {
        tx.prepare_cached(msg_sql)?.execute([])?;
        tx.prepare_cached(bg_sql)?.execute([])?;
    }
    Ok(())
}

fn delete_before_in_tx(tx: &Connection, cutoff_ms: i64) -> Result<()> {
    advance_floor(tx, cutoff_ms)?;
    record_deleted_baseline(tx, Some(cutoff_ms))?;
    tx.prepare_cached("DELETE FROM turn_aggregates WHERE block_start_utc < ?1;")?
        .execute([cutoff_ms])?;
    tx.prepare_cached(
        "UPDATE turn_aggregates SET turn_start_ms = ?1
         WHERE turn_start_ms IS NOT NULL AND turn_start_ms < ?1;",
    )?
    .execute([cutoff_ms])?;
    tx.prepare_cached("DELETE FROM request_journal WHERE timestamp < ?1;")?
        .execute([cutoff_ms])?;
    day_rollup::refresh(tx)?;
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS _surviving_sessions (
            session_id TEXT PRIMARY KEY
         ) WITHOUT ROWID;
         DELETE FROM _surviving_sessions;
         INSERT OR IGNORE INTO _surviving_sessions
         SELECT DISTINCT session_id FROM turn_aggregates
         UNION
         SELECT s.value FROM request_journal j JOIN journal_text s ON s.id = j.session_ref;

         DELETE FROM turn_prompts
         WHERE session_ref NOT IN (
             SELECT id FROM journal_text WHERE value IN (SELECT session_id FROM _surviving_sessions)
         );
         DELETE FROM session_origin
         WHERE session_id NOT IN (SELECT session_id FROM _surviving_sessions);
         DELETE FROM session_rereads
         WHERE session_id NOT IN (SELECT session_id FROM _surviving_sessions);
         DELETE FROM session_cost_states
         WHERE session_id NOT IN (SELECT session_id FROM _surviving_sessions);
         DELETE FROM format_sessions
         WHERE session_id NOT IN (SELECT session_id FROM _surviving_sessions);
         DELETE FROM _surviving_sessions;",
    )?;
    tx.prepare_cached("DELETE FROM read_errors WHERE created_at < ?1;")?
        .execute([cutoff_ms])?;
    tx.execute_batch(
        "WITH kept AS (
             SELECT data_folder, COUNT(*) AS cnt FROM read_errors GROUP BY data_folder
         )
         UPDATE data_folders
         SET read_errors_total = CASE
             WHEN COALESCE((SELECT cnt FROM kept WHERE kept.data_folder = data_folders.path), 0) = 0 THEN 0
             ELSE MIN(read_errors_total, (SELECT cnt FROM kept WHERE kept.data_folder = data_folders.path))
         END;",
    )?;
    tx.prepare_cached("UPDATE codex_rollouts SET turn_open = 0 WHERE written_ms < ?1;")?
        .execute([cutoff_ms])?;
    journal::drop_unused_text(tx)?;
    Ok(())
}

fn delete_all_in_tx(tx: &Connection, now_ms: i64) -> Result<()> {
    let max_ts: Option<i64> = tx.query_row(
        "SELECT MAX(ts) FROM (
            SELECT MAX(turn_start_ms) AS ts FROM turn_aggregates
            UNION ALL
            SELECT MAX(block_start_utc) AS ts FROM turn_aggregates
            UNION ALL
            SELECT MAX(timestamp) AS ts FROM request_journal
        );",
        [],
        |r| r.get(0),
    )?;
    let floor = now_ms.max(max_ts.map_or(0, |ts| {
        if ts >= now_ms {
            ts.saturating_add(1)
        } else {
            0
        }
    }));
    advance_floor(tx, floor)?;
    record_deleted_baseline(tx, None)?;
    tx.execute_batch(
        "DELETE FROM turn_aggregates;
         DELETE FROM day_sums;
         DELETE FROM day_dirty;
         DELETE FROM request_journal;
         DELETE FROM journal_text;
         DELETE FROM turn_prompts;
         DELETE FROM session_origin;
         DELETE FROM session_rereads;
         DELETE FROM session_cost_states;
         DELETE FROM format_sessions;
         DELETE FROM format_health;
         DELETE FROM read_errors;
         UPDATE data_folders SET read_errors_total = 0;
         UPDATE codex_rollouts SET turn_open = 0;",
    )?;
    Ok(())
}

impl Index {
    pub fn history_floor(&self) -> Result<Option<i64>> {
        history_floor_in_conn(&self.conn)
    }

    pub fn oldest_day_ms(&self) -> Result<Option<i64>> {
        oldest_day_ms(&self.conn)
    }

    pub fn delete_history(&mut self, cut: HistoryCut) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match cut {
            HistoryCut::Before(cutoff_ms) => delete_before_in_tx(&tx, cutoff_ms)?,
            HistoryCut::All(now_ms) => delete_all_in_tx(&tx, now_ms)?,
        }
        tx.commit()?;
        if super::index_db_path(&self.conn).is_some() {
            self.conn
                .execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
        Ok(())
    }
}
