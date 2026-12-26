use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{OptionalExtension, params};

use super::Index;
use crate::source::codex::header::RolloutHeader;
use crate::source::codex::reader::RolloutState;

pub(super) const CREATE_ROLLOUTS: &str = "
    CREATE TABLE IF NOT EXISTS codex_rollouts (
        path TEXT PRIMARY KEY,
        data_folder TEXT NOT NULL,
        inode INTEGER NOT NULL,
        thread_id TEXT NOT NULL,
        root_id TEXT,
        is_subagent INTEGER NOT NULL DEFAULT 0,
        cli_version TEXT,
        cwd TEXT,
        session_id TEXT,
        written_ms INTEGER NOT NULL DEFAULT 0,
        turn_open INTEGER NOT NULL DEFAULT 0,
        old_format INTEGER
    ) WITHOUT ROWID;";

pub const LIVE_FOR_MS: i64 = 10 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutLive {
    pub session_id: String,
    pub data_folder: String,
    pub written_ms: i64,
    pub turn_open: bool,
    pub cwd: Option<String>,
}

impl Index {
    pub fn rollout_headers(
        &self,
        data_folder: &str,
    ) -> Result<HashMap<String, (u64, RolloutHeader)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT path, inode, thread_id, root_id, is_subagent, cli_version, cwd
             FROM codex_rollouts WHERE data_folder = ?1;",
        )?;
        let rows = stmt.query_map([data_folder], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (
                    r.get::<_, u64>(1)?,
                    RolloutHeader {
                        thread_id: r.get(2)?,
                        root_id: r.get(3)?,
                        is_subagent: r.get::<_, i64>(4)? != 0,
                        cli_version: r.get(5)?,
                        cwd: r.get(6)?,
                    },
                ),
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn remember_rollout_header(
        &mut self,
        path: &str,
        data_folder: &str,
        inode: u64,
        header: &RolloutHeader,
    ) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO codex_rollouts
                    (path, data_folder, inode, thread_id, root_id, is_subagent, cli_version, cwd)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(path) DO UPDATE SET
                    data_folder = excluded.data_folder,
                    inode = excluded.inode,
                    thread_id = excluded.thread_id,
                    root_id = excluded.root_id,
                    is_subagent = excluded.is_subagent,
                    cli_version = excluded.cli_version,
                    cwd = excluded.cwd;",
            )?
            .execute(params![
                path,
                data_folder,
                inode,
                header.thread_id,
                header.root_id,
                i32::from(header.is_subagent),
                header.cli_version,
                header.cwd,
            ])?;
        Ok(())
    }

    pub fn note_rollout_read(
        &mut self,
        path: &str,
        session_id: &str,
        state: &RolloutState,
    ) -> Result<()> {
        self.conn
            .prepare_cached(
                "UPDATE codex_rollouts SET
                    session_id = ?2,
                    written_ms = MAX(written_ms, ?3),
                    turn_open = ?4,
                    old_format = CASE
                        WHEN old_format IS NULL THEN ?5
                        ELSE MIN(old_format, ?5) END
                 WHERE path = ?1;",
            )?
            .execute(params![
                path,
                session_id,
                state.written_ms,
                i32::from(state.turn_open),
                i32::from(state.old_format),
            ])?;
        Ok(())
    }

    pub fn rollout_session(&self, path: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT session_id FROM codex_rollouts WHERE path = ?1;")?
            .query_row([path], |r| r.get::<_, Option<String>>(0))
            .optional()?
            .flatten())
    }

    pub fn rollout_sessions_in(&self, data_folder: &str) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT session_id FROM codex_rollouts
             WHERE data_folder = ?1 AND session_id IS NOT NULL;",
        )?;
        let rows = stmt.query_map([data_folder], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn forget_rollouts(&mut self, paths: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for path in paths {
            tx.prepare_cached("DELETE FROM codex_rollouts WHERE path = ?1;")?
                .execute([path])?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub fn live_rollouts(
    conn: &rusqlite::Connection,
    data_folders: &[String],
    now_ms: i64,
) -> rusqlite::Result<Vec<RolloutLive>> {
    let mut stmt = conn.prepare_cached(
        "SELECT session_id, data_folder, MAX(written_ms),
                MAX(CASE WHEN is_subagent = 0 THEN turn_open ELSE 0 END),
                MAX(CASE WHEN is_subagent = 0 THEN cwd END)
         FROM codex_rollouts
         WHERE session_id IS NOT NULL AND written_ms >= ?1
         GROUP BY session_id
         ORDER BY MAX(written_ms) DESC;",
    )?;
    let rows = stmt.query_map([now_ms - LIVE_FOR_MS], |r| {
        Ok(RolloutLive {
            session_id: r.get(0)?,
            data_folder: r.get(1)?,
            written_ms: r.get(2)?,
            turn_open: r.get::<_, i64>(3)? != 0,
            cwd: r.get(4)?,
        })
    })?;
    let mut live = Vec::new();
    for row in rows {
        let row = row?;
        if data_folders.contains(&row.data_folder) {
            live.push(row);
        }
    }
    Ok(live)
}

pub fn sessions_not_counted(
    conn: &rusqlite::Connection,
    data_folder: &str,
) -> rusqlite::Result<u64> {
    conn.prepare_cached(
        "SELECT COUNT(*) FROM (
            SELECT COALESCE(session_id, thread_id) AS session
            FROM codex_rollouts
            WHERE data_folder = ?1 AND old_format IS NOT NULL
            GROUP BY session
            HAVING MIN(old_format) = 1
         );",
    )?
    .query_row([data_folder], |r| r.get(0))
}
