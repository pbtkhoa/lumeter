use std::cmp::Ordering;

use rusqlite::{Connection, OptionalExtension, Result, params};

use super::journal::text_id;

pub(super) const CREATE_FORK_TABLES: &str = "
    CREATE TABLE IF NOT EXISTS session_origin (
        session_id TEXT PRIMARY KEY,
        first_line_ms INTEGER,
        birth_ms INTEGER
    ) WITHOUT ROWID;

    CREATE TABLE IF NOT EXISTS turn_prompts (
        prompt_ref INTEGER NOT NULL,
        session_ref INTEGER NOT NULL,
        turn_ref INTEGER,
        PRIMARY KEY (prompt_ref, session_ref)
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS idx_turn_prompts_session ON turn_prompts (session_ref);

    CREATE TABLE IF NOT EXISTS session_rereads (
        session_id TEXT PRIMARY KEY
    ) WITHOUT ROWID;";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionOrigin {
    pub first_line_ms: Option<i64>,
    pub birth_ms: Option<i64>,
}

impl SessionOrigin {
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        Self {
            first_line_ms: match (self.first_line_ms, other.first_line_ms) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
            birth_ms: self.birth_ms.or(other.birth_ms),
        }
    }
}

pub(super) fn note_origin(
    conn: &Connection,
    session_id: &str,
    origin: SessionOrigin,
) -> Result<()> {
    if origin.first_line_ms.is_none() && origin.birth_ms.is_none() {
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO session_origin (session_id, first_line_ms, birth_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT(session_id) DO UPDATE SET
            first_line_ms = CASE
                WHEN first_line_ms IS NULL THEN excluded.first_line_ms
                WHEN excluded.first_line_ms IS NULL THEN first_line_ms
                ELSE MIN(first_line_ms, excluded.first_line_ms) END,
            birth_ms = COALESCE(excluded.birth_ms, birth_ms);",
    )?
    .execute(params![session_id, origin.first_line_ms, origin.birth_ms])?;
    Ok(())
}

fn origin_of(conn: &Connection, session_id: &str) -> Result<SessionOrigin> {
    Ok(conn
        .prepare_cached(
            "SELECT first_line_ms, birth_ms FROM session_origin WHERE session_id = ?1;",
        )?
        .query_row([session_id], |r| {
            Ok(SessionOrigin {
                first_line_ms: r.get(0)?,
                birth_ms: r.get(1)?,
            })
        })
        .optional()?
        .unwrap_or_default())
}

pub(super) fn started_first(conn: &Connection, a: &str, b: &str) -> Result<bool> {
    let (oa, ob) = (origin_of(conn, a)?, origin_of(conn, b)?);
    let key = |o: SessionOrigin| {
        (
            o.first_line_ms.unwrap_or(i64::MAX),
            o.birth_ms.unwrap_or(i64::MAX),
        )
    };
    Ok(key(oa).cmp(&key(ob)).then_with(|| a.cmp(b)) == Ordering::Less)
}

pub(super) fn mark_reread(conn: &Connection, session_id: &str) -> Result<()> {
    conn.prepare_cached("INSERT OR IGNORE INTO session_rereads (session_id) VALUES (?1);")?
        .execute([session_id])?;
    Ok(())
}

pub(super) fn clear_reread(conn: &Connection, session_id: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM session_rereads WHERE session_id = ?1;")?
        .execute([session_id])?;
    Ok(())
}

pub(super) fn sessions_to_reread(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached("SELECT session_id FROM session_rereads;")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    rows.collect()
}

fn sessions_with_prompt(conn: &Connection, prompt_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT s.value FROM turn_prompts tp
         JOIN journal_text s ON s.id = tp.session_ref
         WHERE tp.prompt_ref = (SELECT id FROM journal_text WHERE value = ?1);",
    )?;
    let rows = stmt.query_map([prompt_id], |r| r.get(0))?;
    rows.collect()
}

pub(super) fn register_prompt_turn(
    conn: &Connection,
    session_id: &str,
    prompt_id: &str,
    turn_id: &str,
) -> Result<()> {
    let prompt_ref = text_id(conn, prompt_id)?;
    let session_ref = text_id(conn, session_id)?;
    let turn_ref = text_id(conn, turn_id)?;
    conn.prepare_cached(
        "INSERT INTO turn_prompts (prompt_ref, session_ref, turn_ref) VALUES (?1, ?2, ?3)
         ON CONFLICT(prompt_ref, session_ref) DO UPDATE SET
            turn_ref = COALESCE(turn_ref, excluded.turn_ref);",
    )?
    .execute(params![prompt_ref, session_ref, turn_ref])?;
    Ok(())
}

pub(super) fn resolve_prompt_turn(
    conn: &Connection,
    session_id: &str,
    prompt_id: &str,
) -> Result<Option<String>> {
    let from_prompts: Option<String> = conn
        .prepare_cached(
            "SELECT t.value FROM turn_prompts tp
             JOIN journal_text t ON t.id = tp.turn_ref
             WHERE tp.prompt_ref = (SELECT id FROM journal_text WHERE value = ?1)
               AND tp.session_ref = (SELECT id FROM journal_text WHERE value = ?2)
               AND t.value NOT LIKE '%:p:%'
             LIMIT 1;",
        )?
        .query_row(params![prompt_id, session_id], |r| r.get(0))
        .optional()?;
    if from_prompts.is_some() {
        return Ok(from_prompts);
    }
    conn.prepare_cached(
        "SELECT t.value FROM request_journal j
         JOIN journal_text t ON t.id = j.turn_ref
         WHERE j.session_ref = (SELECT id FROM journal_text WHERE value = ?1)
           AND j.prompt_ref = (SELECT id FROM journal_text WHERE value = ?2)
           AND t.value NOT LIKE '%:p:%'
         LIMIT 1;",
    )?
    .query_row(params![session_id, prompt_id], |r| r.get(0))
    .optional()
}

pub(super) fn register_prompt(conn: &Connection, session_id: &str, prompt_id: &str) -> Result<()> {
    let prompt_ref = text_id(conn, prompt_id)?;
    let session_ref = text_id(conn, session_id)?;
    let added = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO turn_prompts (prompt_ref, session_ref) VALUES (?1, ?2);",
        )?
        .execute(params![prompt_ref, session_ref])?;
    if added == 0 {
        return Ok(());
    }
    for other in sessions_with_prompt(conn, prompt_id)? {
        if other != session_id && started_first(conn, session_id, &other)? {
            mark_reread(conn, &other)?;
        }
    }
    Ok(())
}

pub(super) fn prompt_started_elsewhere(
    conn: &Connection,
    session_id: &str,
    prompt_id: &str,
) -> Result<bool> {
    for other in sessions_with_prompt(conn, prompt_id)? {
        if other != session_id && started_first(conn, &other, session_id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn forget_session(conn: &Connection, session_id: &str) -> Result<()> {
    conn.prepare_cached(
        "DELETE FROM turn_prompts
         WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?1);",
    )?
    .execute([session_id])?;
    conn.prepare_cached("DELETE FROM session_origin WHERE session_id = ?1;")?
        .execute([session_id])?;
    super::background::clear_session(conn, session_id)?;
    clear_reread(conn, session_id)
}
