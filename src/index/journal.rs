use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Result, params};

use super::JournalEntry;

pub(super) const CREATE_JOURNAL: &str = "
    CREATE TABLE IF NOT EXISTS journal_text (
        id INTEGER PRIMARY KEY,
        value TEXT NOT NULL UNIQUE
    );

    CREATE TABLE IF NOT EXISTS request_journal (
        message_id TEXT PRIMARY KEY,
        request_id TEXT,
        session_ref INTEGER NOT NULL,
        turn_ref INTEGER NOT NULL,
        prompt_ref INTEGER,
        model_ref INTEGER NOT NULL,
        is_subagent INTEGER NOT NULL DEFAULT 0,
        is_long_context INTEGER NOT NULL DEFAULT 0,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        cache_read_tokens INTEGER NOT NULL DEFAULT 0,
        cache_creation_5m INTEGER NOT NULL DEFAULT 0,
        cache_creation_1h INTEGER NOT NULL DEFAULT 0,
        timestamp INTEGER NOT NULL,
        block_start_utc INTEGER NOT NULL,
        cwd_ref INTEGER,
        project_root_ref INTEGER,
        is_protected INTEGER NOT NULL DEFAULT 0,
        data_folder_ref INTEGER NOT NULL,
        reader_version INTEGER NOT NULL DEFAULT 1
    );

    CREATE INDEX IF NOT EXISTS idx_journal_session ON request_journal (session_ref, timestamp);
    CREATE INDEX IF NOT EXISTS idx_journal_request ON request_journal (substr(request_id, -8))
        WHERE request_id IS NOT NULL;";

pub(super) const REQUEST_ID_IS_1: &str =
    "substr(j.request_id, -8) = substr(?1, -8) AND j.request_id = ?1";

pub(super) const COPY_LEGACY_JOURNAL: &str = "
    INSERT INTO request_journal (
        message_id, request_id, session_ref, turn_ref, prompt_ref, model_ref, is_subagent,
        is_long_context, input_tokens, output_tokens, cache_read_tokens, cache_creation_5m,
        cache_creation_1h, timestamp, block_start_utc, cwd_ref, project_root_ref, is_protected,
        data_folder_ref, reader_version
    )
    SELECT message_id, request_id, session_ref, turn_ref, prompt_ref, model_ref, is_subagent,
           is_long_context, input_tokens, output_tokens, cache_read_tokens, cache_creation_5m,
           cache_creation_1h, timestamp, block_start_utc, cwd_ref, project_root_ref, is_protected,
           data_folder_ref, reader_version
    FROM legacy_journal
    ORDER BY session_ref, timestamp, message_id;

    DROP TABLE legacy_journal;";

pub(super) const SLIM_LEGACY_JOURNAL: &str = "
    INSERT OR IGNORE INTO journal_text (value)
    SELECT session_id FROM legacy_journal
    UNION SELECT turn_id FROM legacy_journal
    UNION SELECT prompt_id FROM legacy_journal WHERE prompt_id IS NOT NULL
    UNION SELECT model FROM legacy_journal
    UNION SELECT cwd FROM legacy_journal WHERE cwd IS NOT NULL
    UNION SELECT project_root FROM legacy_journal WHERE project_root IS NOT NULL
    UNION SELECT data_folder FROM legacy_journal;

    INSERT INTO request_journal (
        message_id, request_id, session_ref, turn_ref, prompt_ref, model_ref, is_subagent,
        is_long_context, input_tokens, output_tokens, cache_read_tokens, cache_creation_5m,
        cache_creation_1h, timestamp, block_start_utc, cwd_ref, project_root_ref, is_protected,
        data_folder_ref, reader_version
    )
    SELECT o.message_id, o.request_id, s.id, t.id, p.id, m.id, o.is_subagent,
           o.is_long_context, o.input_tokens, o.output_tokens, o.cache_read_tokens,
           o.cache_creation_5m, o.cache_creation_1h, o.timestamp, o.block_start_utc, c.id, r.id,
           o.is_protected, f.id, o.reader_version
    FROM legacy_journal o
    JOIN journal_text s ON s.value = o.session_id
    JOIN journal_text t ON t.value = o.turn_id
    JOIN journal_text m ON m.value = o.model
    JOIN journal_text f ON f.value = o.data_folder
    LEFT JOIN journal_text p ON p.value = o.prompt_id
    LEFT JOIN journal_text c ON c.value = o.cwd
    LEFT JOIN journal_text r ON r.value = o.project_root
    ORDER BY o.message_id;

    DROP TABLE legacy_journal;";

const DROP_UNUSED_TEXT: &str = "
    DELETE FROM journal_text WHERE id NOT IN (
        SELECT session_ref FROM request_journal
        UNION SELECT turn_ref FROM request_journal
        UNION SELECT prompt_ref FROM request_journal WHERE prompt_ref IS NOT NULL
        UNION SELECT model_ref FROM request_journal
        UNION SELECT cwd_ref FROM request_journal WHERE cwd_ref IS NOT NULL
        UNION SELECT project_root_ref FROM request_journal WHERE project_root_ref IS NOT NULL
        UNION SELECT data_folder_ref FROM request_journal
        UNION SELECT data_folder_ref FROM turn_aggregates
        UNION SELECT prompt_ref FROM turn_prompts
        UNION SELECT session_ref FROM turn_prompts
        UNION SELECT turn_ref FROM turn_prompts WHERE turn_ref IS NOT NULL
    );";

fn stored_text_id(conn: &Connection, value: &str) -> Result<Option<i64>> {
    conn.prepare_cached("SELECT id FROM journal_text WHERE value = ?1;")?
        .query_row([value], |r| r.get(0))
        .optional()
}

pub(super) fn text_id(conn: &Connection, value: &str) -> Result<i64> {
    if let Some(id) = stored_text_id(conn, value)? {
        return Ok(id);
    }
    conn.prepare_cached("INSERT INTO journal_text (value) VALUES (?1);")?
        .execute([value])?;
    Ok(conn.last_insert_rowid())
}

#[derive(Default)]
pub(super) struct TextIds {
    known: HashMap<String, i64>,
}

impl TextIds {
    fn id(&mut self, conn: &Connection, value: &str) -> Result<i64> {
        if let Some(&id) = self.known.get(value) {
            return Ok(id);
        }
        let id = text_id(conn, value)?;
        self.known.insert(value.to_string(), id);
        Ok(id)
    }

    fn optional_id(&mut self, conn: &Connection, value: Option<&str>) -> Result<Option<i64>> {
        value.map(|v| self.id(conn, v)).transpose()
    }
}

pub fn insert_row(conn: &Connection, entry: &JournalEntry) -> Result<bool> {
    insert_row_with(conn, &mut TextIds::default(), entry)
}

pub(super) fn insert_row_with(
    conn: &Connection,
    texts: &mut TextIds,
    entry: &JournalEntry,
) -> Result<bool> {
    let session_ref = texts.id(conn, &entry.session_id)?;
    let turn_ref = texts.id(conn, &entry.turn_id)?;
    let prompt_ref = texts.optional_id(conn, entry.prompt_id.as_deref())?;
    let model_ref = texts.id(conn, &entry.model)?;
    let cwd_ref = texts.optional_id(conn, entry.cwd.as_deref())?;
    let project_root_ref = texts.optional_id(conn, entry.project_root.as_deref())?;
    let data_folder_ref = texts.id(conn, &entry.data_folder)?;
    let added = conn.prepare_cached(
        "INSERT INTO request_journal (
            message_id, request_id, session_ref, turn_ref, prompt_ref, model_ref, is_subagent,
            is_long_context, input_tokens, output_tokens, cache_read_tokens,
            cache_creation_5m, cache_creation_1h, timestamp, block_start_utc, cwd_ref,
            project_root_ref, is_protected, data_folder_ref, reader_version
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
        ON CONFLICT (message_id) DO NOTHING;",
    )?
    .execute(params![
        entry.message_id,
        entry.request_id,
        session_ref,
        turn_ref,
        prompt_ref,
        model_ref,
        i32::from(entry.is_subagent),
        i32::from(entry.is_long_context),
        entry.input_tokens,
        entry.output_tokens,
        entry.cache_read_tokens,
        entry.cache_creation_5m,
        entry.cache_creation_1h,
        entry.timestamp,
        entry.block_start_utc,
        cwd_ref,
        project_root_ref,
        i32::from(entry.is_protected),
        data_folder_ref,
        entry.reader_version,
    ])?;
    Ok(added > 0)
}

pub(super) fn overwrite_row_for_id(
    conn: &Connection,
    texts: &mut TextIds,
    old_message_id: &str,
    entry: &JournalEntry,
) -> Result<()> {
    if old_message_id == entry.message_id {
        return overwrite_row(conn, texts, entry);
    }
    conn.prepare_cached("DELETE FROM request_journal WHERE message_id = ?1;")?
        .execute([old_message_id])?;
    insert_row_with(conn, texts, entry)?;
    Ok(())
}

fn overwrite_row(conn: &Connection, texts: &mut TextIds, entry: &JournalEntry) -> Result<()> {
    let session_ref = texts.id(conn, &entry.session_id)?;
    let turn_ref = texts.id(conn, &entry.turn_id)?;
    let prompt_ref = texts.optional_id(conn, entry.prompt_id.as_deref())?;
    let model_ref = texts.id(conn, &entry.model)?;
    let cwd_ref = texts.optional_id(conn, entry.cwd.as_deref())?;
    let project_root_ref = texts.optional_id(conn, entry.project_root.as_deref())?;
    let data_folder_ref = texts.id(conn, &entry.data_folder)?;
    conn.prepare_cached(
        "UPDATE request_journal SET
            request_id = COALESCE(?2, request_id),
            session_ref = ?3,
            turn_ref = ?4,
            prompt_ref = ?5,
            model_ref = ?6,
            is_subagent = ?7,
            is_long_context = ?8,
            input_tokens = ?9,
            output_tokens = ?10,
            cache_read_tokens = ?11,
            cache_creation_5m = ?12,
            cache_creation_1h = ?13,
            timestamp = ?14,
            block_start_utc = ?15,
            cwd_ref = ?16,
            project_root_ref = ?17,
            is_protected = ?18,
            data_folder_ref = ?19,
            reader_version = ?20
         WHERE message_id = ?1;",
    )?
    .execute(params![
        entry.message_id,
        entry.request_id,
        session_ref,
        turn_ref,
        prompt_ref,
        model_ref,
        i32::from(entry.is_subagent),
        i32::from(entry.is_long_context),
        entry.input_tokens,
        entry.output_tokens,
        entry.cache_read_tokens,
        entry.cache_creation_5m,
        entry.cache_creation_1h,
        entry.timestamp,
        entry.block_start_utc,
        cwd_ref,
        project_root_ref,
        i32::from(entry.is_protected),
        data_folder_ref,
        entry.reader_version,
    ])?;
    Ok(())
}

pub(super) fn reassign_turn(
    conn: &Connection,
    session_id: &str,
    placeholder_turn_id: &str,
    canonical_turn_id: &str,
) -> Result<()> {
    let Some(placeholder_ref) = stored_text_id(conn, placeholder_turn_id)? else {
        return Ok(());
    };
    let canonical_ref = text_id(conn, canonical_turn_id)?;
    conn.prepare_cached(
        "UPDATE request_journal SET turn_ref = ?1
         WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?2)
           AND turn_ref = ?3;",
    )?
    .execute(params![canonical_ref, session_id, placeholder_ref])?;
    Ok(())
}

pub(super) fn forget_sessions(
    conn: &Connection,
    data_folder: &str,
    session_ids: &[String],
) -> Result<usize> {
    let mut removed = 0;
    let mut stmt = conn.prepare_cached(
        "DELETE FROM request_journal
         WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?1)
           AND data_folder_ref = (SELECT id FROM journal_text WHERE value = ?2);",
    )?;
    for session_id in session_ids {
        removed += stmt.execute(params![session_id, data_folder])?;
    }
    if removed > 0 {
        drop_unused_text(conn)?;
    }
    Ok(removed)
}

pub fn drop_unused_text(conn: &Connection) -> Result<()> {
    conn.execute_batch(DROP_UNUSED_TEXT)
}
