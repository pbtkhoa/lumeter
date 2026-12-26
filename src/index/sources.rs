use std::collections::{BTreeMap, HashSet};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{Index, LONG_CONTEXT_READER_VERSION, day_rollup, journal};
use crate::model::FormatHealth;
use crate::source::folders::FolderAgent;

pub const READ_ERRORS_KEPT: usize = 50;
pub const UNKNOWN_VERSION: &str = "unknown";

pub(super) const CREATE_SOURCE_TABLES: &str = "
    CREATE TABLE IF NOT EXISTS data_folders (
        path TEXT PRIMARY KEY,
        last_read_ms INTEGER,
        read_errors_total INTEGER NOT NULL DEFAULT 0
    );

    CREATE TABLE IF NOT EXISTS format_sessions (
        agent TEXT NOT NULL,
        session_id TEXT NOT NULL,
        version TEXT NOT NULL,
        has_turns INTEGER NOT NULL DEFAULT 0,
        has_usage INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (agent, session_id)
    ) WITHOUT ROWID;";

pub(super) const CREATE_OTEL_RECEIPTS: &str = "
    CREATE TABLE IF NOT EXISTS otel_receipts (
        data_folder TEXT PRIMARY KEY,
        last_event_ms INTEGER NOT NULL
    ) WITHOUT ROWID;";

pub(super) const COUNT_KEPT_READ_ERRORS: &str = "
    INSERT INTO data_folders (path, read_errors_total)
    SELECT data_folder, COUNT(*) FROM read_errors GROUP BY data_folder
    ON CONFLICT(path) DO UPDATE SET read_errors_total = excluded.read_errors_total;";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadErrorLine {
    pub file_name: String,
    pub line: u64,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFolderState {
    pub path: String,
    pub sessions: u64,
    pub last_read_ms: Option<i64>,
    pub read_errors_total: u64,
    pub read_errors: Vec<ReadErrorLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderReads {
    pub last_read_ms: Option<i64>,
    pub read_errors_total: u64,
    pub read_errors: Vec<ReadErrorLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionFormat<'a> {
    pub agent: &'a str,
    pub session_id: &'a str,
    pub version: Option<&'a str>,
    pub has_turns: bool,
    pub has_usage: bool,
}

pub(super) fn insert_read_errors(
    conn: &Connection,
    data_folder: &str,
    file: &str,
    errors: &[(u64, String)],
    created_at: i64,
) -> Result<()> {
    if errors.is_empty() {
        return Ok(());
    }
    let newest = &errors[errors.len().saturating_sub(READ_ERRORS_KEPT)..];
    let mut added = errors.len() - newest.len();
    {
        let mut known = conn.prepare_cached(
            "SELECT 1 FROM read_errors
             WHERE data_folder = ?1 AND file = ?2 AND line = ?3 AND kind = ?4;",
        )?;
        let mut insert = conn.prepare_cached(
            "INSERT INTO read_errors (data_folder, file, line, kind, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5);",
        )?;
        for (line, kind) in newest {
            if known.exists(params![data_folder, file, line, kind])? {
                continue;
            }
            insert.execute(params![data_folder, file, line, kind, created_at])?;
            added += 1;
        }
    }
    if added == 0 {
        return Ok(());
    }
    conn.prepare_cached(
        "DELETE FROM read_errors WHERE data_folder = ?1 AND id NOT IN (
            SELECT id FROM read_errors WHERE data_folder = ?1 ORDER BY id DESC LIMIT ?2
         );",
    )?
    .execute(params![data_folder, READ_ERRORS_KEPT])?;
    conn.prepare_cached(
        "INSERT INTO data_folders (path, read_errors_total) VALUES (?1, ?2)
         ON CONFLICT(path) DO UPDATE SET
            read_errors_total = read_errors_total + excluded.read_errors_total;",
    )?
    .execute(params![data_folder, added])?;
    Ok(())
}

pub(super) fn note_session_format(conn: &Connection, format: &SessionFormat<'_>) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO format_sessions (agent, session_id, version, has_turns, has_usage)
         VALUES (?1, ?2, COALESCE(?3, ?4), ?5, ?6)
         ON CONFLICT(agent, session_id) DO UPDATE SET
            version = COALESCE(?3, version),
            has_turns = MAX(has_turns, excluded.has_turns),
            has_usage = MAX(has_usage, excluded.has_usage);",
    )?
    .execute(params![
        format.agent,
        format.session_id,
        format.version,
        UNKNOWN_VERSION,
        i32::from(format.has_turns),
        i32::from(format.has_usage),
    ])?;
    Ok(())
}

pub fn format_health(conn: &Connection) -> Result<Vec<FormatHealth>> {
    let mut by_version: BTreeMap<(String, String), FormatHealth> = BTreeMap::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT agent, version, SUM(has_turns), SUM(has_turns AND NOT has_usage)
             FROM format_sessions GROUP BY agent, version;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u64>(2)?,
                r.get::<_, u64>(3)?,
            ))
        })?;
        for row in rows {
            let (agent, version, with_turns, without_usage) = row?;
            let health = health_entry(&mut by_version, agent, version);
            health.sessions_with_turns = with_turns;
            health.sessions_without_usage = without_usage;
        }
    }
    {
        let mut stmt = conn.prepare_cached(
            "SELECT agent, version, malformed_lines FROM format_health WHERE malformed_lines > 0;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u64>(2)?,
            ))
        })?;
        for row in rows {
            let (agent, version, malformed) = row?;
            health_entry(&mut by_version, agent, version).malformed_lines = malformed;
        }
    }
    Ok(by_version.into_values().collect())
}

fn health_entry(
    by_version: &mut BTreeMap<(String, String), FormatHealth>,
    agent: String,
    version: String,
) -> &mut FormatHealth {
    by_version
        .entry((agent.clone(), version.clone()))
        .or_insert_with(|| FormatHealth {
            agent,
            version,
            sessions_with_turns: 0,
            sessions_without_usage: 0,
            malformed_lines: 0,
        })
}

pub fn otel_last_event_ms(conn: &Connection, path: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT last_event_ms FROM otel_receipts WHERE data_folder = ?1;")?
        .query_row([path], |r| r.get(0))
        .optional()?)
}

pub(super) fn note_otel_receipt(conn: &Connection, path: &str, event_ms: i64) -> Result<bool> {
    if path.is_empty() {
        return Ok(false);
    }
    let changed = conn
        .prepare_cached(
            "INSERT INTO otel_receipts (data_folder, last_event_ms) VALUES (?1, ?2)
             ON CONFLICT(data_folder) DO UPDATE SET last_event_ms = excluded.last_event_ms
             WHERE excluded.last_event_ms > otel_receipts.last_event_ms;",
        )?
        .execute(params![path, event_ms])?;
    Ok(changed > 0)
}

pub fn data_folder_state(conn: &Connection, path: &str) -> Result<DataFolderState> {
    let sessions: u64 = conn
        .prepare_cached(
            "SELECT COUNT(DISTINCT session_id) FROM main.turn_aggregates
             WHERE data_folder_ref = (SELECT id FROM main.journal_text WHERE value = ?1);",
        )?
        .query_row([path], |r| r.get(0))?;
    let reads = folder_reads(conn, path)?;
    Ok(DataFolderState {
        path: path.to_string(),
        sessions,
        last_read_ms: reads.last_read_ms,
        read_errors_total: reads.read_errors_total,
        read_errors: reads.read_errors,
    })
}

pub fn folder_reads(conn: &Connection, path: &str) -> Result<FolderReads> {
    let (last_read_ms, read_errors_total) = conn
        .prepare_cached(
            "SELECT last_read_ms, read_errors_total FROM data_folders WHERE path = ?1;",
        )?
        .query_row([path], |r| {
            Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, u64>(1)?))
        })
        .optional()?
        .unwrap_or((None, 0));
    let mut stmt = conn.prepare_cached(
        "SELECT file, line, kind FROM read_errors WHERE data_folder = ?1 ORDER BY id DESC LIMIT ?2;",
    )?;
    let rows = stmt.query_map(params![path, READ_ERRORS_KEPT], |r| {
        let file: String = r.get(0)?;
        Ok(ReadErrorLine {
            file_name: file_name(&file),
            line: r.get(1)?,
            kind: r.get(2)?,
        })
    })?;
    let read_errors = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(FolderReads {
        last_read_ms,
        read_errors_total: read_errors_total.max(read_errors.len() as u64),
        read_errors,
    })
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map_or_else(
        || path.to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

pub fn legacy_sessions(conn: &Connection) -> rusqlite::Result<u64> {
    conn.prepare_cached(
        "SELECT COUNT(DISTINCT session_id) FROM turn_aggregates WHERE reader_version < ?1;",
    )?
    .query_row([LONG_CONTEXT_READER_VERSION], |r| r.get(0))
}

pub fn unresolved_protected_sessions(conn: &Connection) -> Result<u64> {
    Ok(conn
        .prepare_cached(
            "SELECT COUNT(DISTINCT session_id) FROM turn_aggregates WHERE is_protected = 1;",
        )?
        .query_row([], |r| r.get(0))?)
}

pub fn known_data_folders(conn: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT a.agent, f.value FROM main.turn_aggregates a
         JOIN main.journal_text f ON f.id = a.data_folder_ref
         GROUP BY a.agent, a.data_folder_ref ORDER BY 2;",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut out: Vec<(String, String)> = Vec::new();
    for row in rows {
        let (agent, path): (String, String) = row?;
        if !out.iter().any(|(_, known)| known == &path) {
            out.push((agent, path));
        }
    }
    Ok(out)
}

pub fn folder_holds_numbers(conn: &Connection, path: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM main.turn_aggregates
                            WHERE data_folder_ref = (SELECT id FROM main.journal_text WHERE value = ?1))
                 OR EXISTS (SELECT 1 FROM main.request_journal
                            WHERE data_folder_ref = (SELECT id FROM main.journal_text WHERE value = ?1));",
        )?
        .query_row([path], |r| r.get(0))?)
}

impl Index {
    pub fn known_data_folders(&self) -> Result<Vec<(String, String)>> {
        known_data_folders(&self.conn)
    }

    pub fn known_folders(&self) -> Result<Vec<(FolderAgent, std::path::PathBuf)>> {
        Ok(known_data_folders(&self.conn)?
            .into_iter()
            .filter_map(|(agent, path)| {
                FolderAgent::from_name(&agent).map(|agent| (agent, std::path::PathBuf::from(path)))
            })
            .collect())
    }

    pub fn sessions_in_folder(&self, data_folder: &str) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT session_id FROM turn_aggregates
             WHERE data_folder_ref = (SELECT id FROM journal_text WHERE value = ?1)
             UNION
             SELECT s.value FROM request_journal j
             JOIN journal_text s ON s.id = j.session_ref
             WHERE j.data_folder_ref = (SELECT id FROM journal_text WHERE value = ?1);",
        )?;
        let rows = stmt.query_map([data_folder], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn hand_over_session(&mut self, session_id: &str, from: &str, to: &str) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let to_ref = journal::text_id(&tx, to)?;
        tx.prepare_cached(
            "UPDATE turn_aggregates SET data_folder_ref = ?3
             WHERE session_id = ?1
               AND data_folder_ref = (SELECT id FROM journal_text WHERE value = ?2);",
        )?
        .execute(params![session_id, from, to_ref])?;
        tx.prepare_cached(
            "UPDATE request_journal SET data_folder_ref = ?3
             WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?1)
               AND data_folder_ref = (SELECT id FROM journal_text WHERE value = ?2);",
        )?
        .execute(params![session_id, from, to_ref])?;
        day_rollup::refresh(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn mark_folders_read(&mut self, data_folders: &[String], at_ms: i64) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for folder in data_folders {
            tx.prepare_cached(
                "INSERT INTO data_folders (path, last_read_ms) VALUES (?1, ?2)
                 ON CONFLICT(path) DO UPDATE SET last_read_ms = excluded.last_read_ms;",
            )?
            .execute(params![folder, at_ms])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn note_session_format(&mut self, format: &SessionFormat<'_>) -> Result<()> {
        note_session_format(&self.conn, format)
    }

    pub fn protected_folders(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT cwd FROM turn_aggregates
             WHERE is_protected = 1 AND cwd IS NOT NULL AND cwd != '' ORDER BY cwd;",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn resolve_protected_folder(&mut self, cwd: &str, root: &str) -> Result<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let turns: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT DISTINCT turn_id FROM turn_aggregates WHERE is_protected = 1 AND cwd = ?1;",
            )?;
            let rows = stmt.query_map([cwd], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if turns.is_empty() {
            return Ok(0);
        }
        let root_id = journal::text_id(&tx, root)?;
        for turn_id in &turns {
            tx.prepare_cached(
                "UPDATE turn_aggregates SET project_root = ?2, is_protected = 0
                 WHERE turn_id = ?1 AND is_protected = 1;",
            )?
            .execute(params![turn_id, root])?;
            tx.prepare_cached(
                "UPDATE request_journal SET project_root_ref = ?2, is_protected = 0
                 WHERE is_protected = 1
                   AND turn_ref = (SELECT id FROM journal_text WHERE value = ?1);",
            )?
            .execute(params![turn_id, root_id])?;
        }
        day_rollup::refresh(&tx)?;
        tx.commit()?;
        Ok(turns.len())
    }
}
