use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::background::{self, BackgroundRuns};
use super::fork::{self, SessionOrigin};
use super::history::{
    add_skipped_entries, clear_session_floor, history_floor_in_conn, session_floor_baseline,
};
use super::sources::insert_read_errors;
use super::turn_span::TurnSpan;
use super::{
    ClaimMode, Index, JournalEntry, TokenRow, TurnTokens, claim_requests_in_tx,
    load_session_journal_aggs, reconcile_subagent_turns_in_tx, refresh_stale_journal_rows,
    save_cursor_in_conn, sync_turn_metadata_in_tx, turn_slices_in_tx, upsert_turn_slice_in_tx,
};
use crate::model::FileCursor;
use crate::price::PriceTable;

pub const SKIPPED_AFTER_CRASHES: &str = "skipped after 3 crashes";

#[derive(Debug, Clone, Copy)]
pub enum CursorCheck<'a> {
    Any,
    Expect(Option<&'a FileCursor>),
}

pub struct ChunkWrite<'a> {
    pub agent: &'a str,
    pub session_id: &'a str,
    pub data_folder: &'a str,
    pub origin: SessionOrigin,
    pub turns: &'a [TurnSpan],
    pub prompt_to_turn: &'a HashMap<String, String>,
    pub entries: &'a [JournalEntry],
    pub cursor_check: CursorCheck<'a>,
    pub cursor: &'a FileCursor,
    pub read_errors: &'a [(u64, String)],
    pub read_at_ms: i64,
    pub malformed: Option<(&'a str, u64)>,
    pub background: Option<BackgroundRuns<'a>>,
}

pub struct SessionRebuild<'a> {
    pub agent: &'a str,
    pub session_id: &'a str,
    pub data_folder: &'a str,
    pub origin: SessionOrigin,
    pub turns: &'a [TurnSpan],
    pub prompt_to_turn: &'a HashMap<String, String>,
    pub entries: &'a [JournalEntry],
    pub background: BackgroundRuns<'a>,
    pub cursors: &'a [FileCursor],
    pub table: &'a PriceTable,
    pub target_version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanSkip {
    pub inode: u64,
    pub size: u64,
    pub reader_version: u32,
}

fn same_position(a: &FileCursor, b: &FileCursor) -> bool {
    a.inode == b.inode
        && a.size == b.size
        && a.mtime == b.mtime
        && a.offset == b.offset
        && a.counted_to == b.counted_to
}

fn cursor_in_conn(conn: &Connection, path: &str) -> Result<Option<FileCursor>> {
    Ok(conn
        .prepare_cached(
            "SELECT path, inode, size, mtime, offset, last_timestamp, COALESCE(counted_to, offset) FROM file_cursor WHERE path = ?1;")?.query_row(
            params![path],
            |row| {
                Ok(FileCursor {
                    path: row.get(0)?,
                    inode: row.get(1)?,
                    size: row.get(2)?,
                    mtime: row.get(3)?,
                    offset: row.get(4)?,
                    last_timestamp: row.get(5)?,
                    counted_to: row.get(6)?,
                })
            },
        )
        .optional()?)
}

pub(super) fn bump_malformed(
    conn: &Connection,
    agent: &str,
    version: &str,
    malformed_delta: u64,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO format_health (agent, version, malformed_lines)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(agent, version) DO UPDATE SET
            malformed_lines = malformed_lines + excluded.malformed_lines;",
    )?
    .execute(params![agent, version, malformed_delta])?;
    Ok(())
}

impl Index {
    pub fn record_chunk(&mut self, chunk: &ChunkWrite<'_>) -> Result<bool> {
        let tx = self.write_tx()?;
        if let CursorCheck::Expect(expected) = chunk.cursor_check {
            let current = cursor_in_conn(&tx, &chunk.cursor.path)?;
            let unchanged = match (expected, current.as_ref()) {
                (None, None) => true,
                (Some(a), Some(b)) => same_position(a, b),
                _ => false,
            };
            if !unchanged {
                return Ok(false);
            }
        }
        let floor_ms = history_floor_in_conn(&tx)?;
        fork::note_origin(&tx, chunk.session_id, chunk.origin)?;
        let mut touched = HashSet::new();
        for turn in chunk.turns {
            for slice in turn_slices_in_tx(&tx, turn, chunk.entries, floor_ms)? {
                upsert_turn_slice_in_tx(&tx, &slice)?;
            }
            if turn.above_floor(floor_ms).is_some() {
                touched.insert(turn.turn_id.as_str());
            }
        }
        for (pid, canonical) in chunk.prompt_to_turn {
            fork::register_prompt_turn(&tx, chunk.session_id, pid, canonical)?;
            reconcile_subagent_turns_in_tx(&tx, chunk.session_id, pid, canonical)?;
        }
        super::bind_empty_session_folder(&tx, chunk.session_id, chunk.data_folder)?;
        claim_requests_in_tx(&tx, chunk.entries, chunk.agent, ClaimMode::Chunk, floor_ms)?;
        for turn_id in touched {
            sync_turn_metadata_in_tx(&tx, chunk.session_id, turn_id)?;
        }
        insert_read_errors(
            &tx,
            chunk.data_folder,
            &chunk.cursor.path,
            chunk.read_errors,
            chunk.read_at_ms,
        )?;
        if let Some((version, malformed)) = chunk.malformed
            && malformed > 0
        {
            bump_malformed(&tx, chunk.agent, version, malformed)?;
        }
        if let Some(runs) = &chunk.background {
            background::record_runs(&tx, runs, chunk.entries, floor_ms)?;
        }
        if !session_floor_baseline(&tx, chunk.session_id)?.from_delete {
            add_skipped_entries(&tx, chunk.session_id, chunk.entries, floor_ms)?;
        }
        save_cursor_in_conn(&tx, chunk.cursor)?;
        tx.commit_with_days()?;
        Ok(true)
    }

    pub fn rebuild_session(&mut self, rebuild: &SessionRebuild<'_>) -> Result<()> {
        let tx = self.write_tx()?;
        let floor_ms = history_floor_in_conn(&tx)?;
        let session_id = rebuild.session_id;
        clear_session_floor(&tx, session_id)?;
        fork::note_origin(&tx, session_id, rebuild.origin)?;
        claim_requests_in_tx(
            &tx,
            rebuild.entries,
            rebuild.agent,
            ClaimMode::Rebuild,
            floor_ms,
        )?;
        for (pid, canonical) in rebuild.prompt_to_turn {
            fork::register_prompt_turn(&tx, session_id, pid, canonical)?;
            reconcile_subagent_turns_in_tx(&tx, session_id, pid, canonical)?;
        }
        super::bind_empty_session_folder(&tx, session_id, rebuild.data_folder)?;
        refresh_stale_journal_rows(
            &tx,
            session_id,
            rebuild.data_folder,
            rebuild.table,
            rebuild.target_version,
        )?;
        tx.prepare_cached(
            "DELETE FROM turn_aggregates WHERE session_id = ?1
               AND data_folder_ref = (SELECT id FROM journal_text WHERE value = ?2);",
        )?
        .execute(params![session_id, rebuild.data_folder])?;

        let mut touched: HashSet<String> = HashSet::new();
        for turn in rebuild.turns {
            for slice in turn_slices_in_tx(&tx, turn, &[], floor_ms)? {
                upsert_turn_slice_in_tx(&tx, &slice)?;
            }
            if turn.above_floor(floor_ms).is_some() {
                touched.insert(turn.turn_id.clone());
            }
        }
        let mut tokens = TurnTokens::new(&tx);
        for row in load_session_journal_aggs(&tx, session_id, rebuild.data_folder)? {
            tokens.add(&TokenRow {
                agent: rebuild.agent,
                session_id,
                turn_id: &row.turn_id,
                model: &row.model,
                is_subagent: row.is_subagent,
                is_long_context: row.is_long_context,
                block_start_utc: row.block_start_utc,
                usage: row.usage,
                cwd: row.cwd.as_deref(),
                project_root: row.project_root.as_deref(),
                is_protected: row.is_protected,
                data_folder: rebuild.data_folder,
                reader_version: row.reader_version.max(rebuild.target_version),
            })?;
            touched.insert(row.turn_id);
        }
        tokens.write()?;
        for turn_id in &touched {
            sync_turn_metadata_in_tx(&tx, session_id, turn_id)?;
        }
        background::clear_session(&tx, session_id)?;
        background::record_runs(&tx, &rebuild.background, rebuild.entries, floor_ms)?;
        add_skipped_entries(&tx, session_id, rebuild.entries, floor_ms)?;
        for cursor in rebuild.cursors {
            save_cursor_in_conn(&tx, cursor)?;
        }
        fork::clear_reread(&tx, session_id)?;
        tx.commit_with_days()?;
        Ok(())
    }

    pub fn scan_skips(&self) -> Result<HashMap<String, ScanSkip>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, inode, size, reader_version FROM scan_skips;")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                ScanSkip {
                    inode: r.get(1)?,
                    size: r.get(2)?,
                    reader_version: r.get(3)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn scan_skip(&self, path: &str) -> Result<Option<ScanSkip>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT inode, size, reader_version FROM scan_skips WHERE path = ?1;",
        )?;
        Ok(stmt
            .query_row([path], |r| {
                Ok(ScanSkip {
                    inode: r.get(0)?,
                    size: r.get(1)?,
                    reader_version: r.get(2)?,
                })
            })
            .optional()?)
    }

    pub fn record_scan_skip(
        &mut self,
        data_folder: &str,
        path: &str,
        skip: ScanSkip,
        at_ms: i64,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.prepare_cached(
            "INSERT INTO scan_skips (path, inode, size, reader_version) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET
                inode = excluded.inode,
                size = excluded.size,
                reader_version = excluded.reader_version;",
        )?
        .execute(params![path, skip.inode, skip.size, skip.reader_version])?;
        insert_read_errors(
            &tx,
            data_folder,
            path,
            &[(0, SKIPPED_AFTER_CRASHES.to_string())],
            at_ms,
        )?;
        tx.commit()?;
        Ok(())
    }
}
