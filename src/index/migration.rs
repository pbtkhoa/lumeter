use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, Result, Transaction};
use thiserror::Error;

use super::{aggregates, background, day_rollup, fork, history, journal, quota, rollouts, sources};

pub const CURRENT_SCHEMA_VERSION: u32 = 23;
pub const NEWER_INDEX_MESSAGE: &str = "index from a newer version, please upgrade";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IndexError {
    #[error("{NEWER_INDEX_MESSAGE}")]
    NewerVersion { found: u32, supported: u32 },
}

const CREATE_FILE_CURSOR: &str = "
    CREATE TABLE IF NOT EXISTS file_cursor (
        path TEXT PRIMARY KEY,
        inode INTEGER NOT NULL,
        size INTEGER NOT NULL,
        mtime INTEGER NOT NULL,
        offset INTEGER NOT NULL,
        last_timestamp INTEGER,
        counted_to INTEGER
    ) WITHOUT ROWID;";

fn migrate_v0(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(CREATE_FILE_CURSOR)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS format_health (
            agent TEXT NOT NULL,
            version TEXT NOT NULL,
            sessions_without_usage INTEGER NOT NULL DEFAULT 0,
            malformed_lines INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (agent, version)
        );

        CREATE TABLE IF NOT EXISTS read_errors (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            data_folder TEXT NOT NULL,
            file TEXT NOT NULL,
            line INTEGER NOT NULL,
            kind TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_read_errors_folder ON read_errors (data_folder, id DESC);",
    )?;
    tx.execute_batch(aggregates::CREATE_AGGREGATES)?;
    tx.execute_batch(journal::CREATE_JOURNAL)?;
    tx.execute_batch(CREATE_SCAN_SKIPS)?;
    tx.execute_batch(fork::CREATE_FORK_TABLES)?;
    tx.execute_batch(sources::CREATE_SOURCE_TABLES)?;
    tx.execute_batch(sources::CREATE_OTEL_RECEIPTS)?;
    tx.execute_batch(rollouts::CREATE_ROLLOUTS)?;
    tx.execute_batch(quota::CREATE_QUOTA)?;
    tx.execute_batch(history::CREATE_FLOOR_TABLE)?;
    tx.execute_batch(history::CREATE_SESSION_FLOOR_TABLE)?;
    tx.execute_batch(background::CREATE_COST_STATES)?;
    create_aggregate_indexes(&tx)?;
    create_project_labels(&tx)?;
    day_rollup::create(&tx)?;
    tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}

fn backup_database(conn: &Connection, suffix: &str) {
    let db_file: Option<String> = conn
        .query_row("PRAGMA database_list;", [], |row| row.get(2))
        .ok();
    let Some(db_file) = db_file.filter(|p| !p.is_empty()) else {
        return;
    };
    let db_path = Path::new(&db_file);
    let backup_path = PathBuf::from(format!("{db_file}.{suffix}.bak"));
    if write_private_backup(conn, &backup_path).is_ok() {
        remove_other_backups(db_path, &backup_path);
    }
}

fn write_private_backup(conn: &Connection, backup_path: &Path) -> std::io::Result<()> {
    let _ = fs::remove_file(backup_path);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    drop(options.open(backup_path)?);
    let target = backup_path.to_string_lossy().replace('\'', "''");
    if conn
        .execute(&format!("VACUUM INTO '{target}';"), [])
        .is_err()
    {
        let _ = fs::remove_file(backup_path);
        return Err(std::io::Error::other("vacuum into backup failed"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(backup_path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn remove_other_backups(db_path: &Path, keep: &Path) {
    let (Some(dir), Some(db_name)) = (db_path.parent(), db_path.file_name()) else {
        return;
    };
    let prefix = format!("{}.v", db_name.to_string_lossy());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let is_backup = path.extension().is_some_and(|ext| ext == "bak");
        if is_backup && name.starts_with(&prefix) && path != keep {
            let _ = fs::remove_file(path);
        }
    }
}

fn migrate_v1_to_v2(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "ALTER TABLE turn_aggregates ADD COLUMN is_protected INTEGER NOT NULL DEFAULT 0;",
        [],
    )?;
    tx.pragma_update(None, "user_version", 2)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v2_to_v3(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "ALTER TABLE turn_aggregates ADD COLUMN turn_start_ms INTEGER;",
        [],
    )?;
    tx.pragma_update(None, "user_version", 3)?;
    tx.commit()?;
    Ok(())
}

fn create_aggregate_indexes(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_agg_block ON turn_aggregates (block_start_utc);
        CREATE INDEX IF NOT EXISTS idx_agg_session ON turn_aggregates (session_id);",
    )
}

fn migrate_v3_to_v4(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    create_aggregate_indexes(&tx)?;
    tx.pragma_update(None, "user_version", 4)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v4_to_v5(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "ALTER TABLE request_journal ADD COLUMN is_long_context INTEGER NOT NULL DEFAULT 0;

        CREATE TABLE turn_aggregates_new (
            agent TEXT NOT NULL,
            session_id TEXT NOT NULL,
            turn_id TEXT NOT NULL,
            model TEXT NOT NULL,
            is_subagent INTEGER NOT NULL DEFAULT 0,
            is_long_context INTEGER NOT NULL DEFAULT 0,
            block_start_utc INTEGER NOT NULL,
            input_tokens INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            cache_read_tokens INTEGER NOT NULL DEFAULT 0,
            cache_creation_5m INTEGER NOT NULL DEFAULT 0,
            cache_creation_1h INTEGER NOT NULL DEFAULT 0,
            duration_ms INTEGER NOT NULL DEFAULT 0,
            active_duration_ms INTEGER NOT NULL DEFAULT 0,
            prompt_line TEXT,
            cwd TEXT,
            project_root TEXT,
            is_protected INTEGER NOT NULL DEFAULT 0,
            turn_start_ms INTEGER,
            data_folder TEXT NOT NULL,
            reader_version INTEGER NOT NULL DEFAULT 1,
            PRIMARY KEY (turn_id, model, is_subagent, is_long_context, block_start_utc)
        );

        INSERT INTO turn_aggregates_new (
            agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms,
            data_folder, reader_version
        )
        SELECT
            agent, session_id, turn_id, model, is_subagent, 0, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms,
            data_folder, reader_version
        FROM turn_aggregates;

        DROP TABLE turn_aggregates;
        ALTER TABLE turn_aggregates_new RENAME TO turn_aggregates;",
    )?;
    create_aggregate_indexes(&tx)?;
    tx.pragma_update(None, "user_version", 5)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v5_to_v6(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "ALTER TABLE request_journal ADD COLUMN project_root TEXT;
        ALTER TABLE request_journal ADD COLUMN is_protected INTEGER NOT NULL DEFAULT 0;

        CREATE TEMP TABLE turn_projects (
            turn_id TEXT PRIMARY KEY,
            project_root TEXT NOT NULL,
            is_protected INTEGER NOT NULL
        );
        INSERT INTO turn_projects (turn_id, project_root, is_protected)
        SELECT turn_id,
               COALESCE(MAX(CASE WHEN is_subagent = 0 THEN project_root END), MAX(project_root)),
               COALESCE(MAX(CASE WHEN project_root IS NOT NULL THEN is_protected END), 0)
        FROM turn_aggregates
        GROUP BY turn_id
        HAVING MAX(project_root) IS NOT NULL;

        UPDATE turn_aggregates
        SET is_protected = MAX(is_protected, COALESCE(
                (SELECT p.is_protected FROM turn_projects p WHERE p.turn_id = turn_aggregates.turn_id),
                0
            )),
            project_root = COALESCE(
                (SELECT p.project_root FROM turn_projects p WHERE p.turn_id = turn_aggregates.turn_id),
                CASE WHEN instr(cwd, '/.claude/worktrees/') > 0
                     THEN substr(cwd, 1, instr(cwd, '/.claude/worktrees/') - 1)
                     ELSE cwd
                END
            )
        WHERE project_root IS NULL AND cwd IS NOT NULL;

        DROP TABLE turn_projects;",
    )?;
    tx.pragma_update(None, "user_version", 6)?;
    tx.commit()?;
    Ok(())
}

const PROJECT_KEY_OF_NEW: &str = "COALESCE(NULLIF(NEW.project_root, ''), NULLIF(NEW.cwd, ''))";

fn create_project_labels(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS project_labels (
            ordinal INTEGER PRIMARY KEY AUTOINCREMENT,
            project_key TEXT NOT NULL UNIQUE
        );

        INSERT OR IGNORE INTO project_labels (project_key)
        SELECT project_key FROM (
            SELECT COALESCE(NULLIF(project_root, ''), NULLIF(cwd, '')) AS project_key,
                   MIN(COALESCE(turn_start_ms, block_start_utc)) AS first_seen
            FROM turn_aggregates
            GROUP BY 1
        )
        WHERE project_key IS NOT NULL
        ORDER BY first_seen, project_key;

        CREATE TRIGGER IF NOT EXISTS project_labels_on_insert
        AFTER INSERT ON turn_aggregates
        WHEN {PROJECT_KEY_OF_NEW} IS NOT NULL
        BEGIN
            INSERT INTO project_labels (project_key)
            SELECT {PROJECT_KEY_OF_NEW}
            WHERE NOT EXISTS (
                SELECT 1 FROM project_labels WHERE project_key = {PROJECT_KEY_OF_NEW}
            );
        END;

        CREATE TRIGGER IF NOT EXISTS project_labels_on_update
        AFTER UPDATE OF project_root, cwd ON turn_aggregates
        WHEN {PROJECT_KEY_OF_NEW} IS NOT NULL
        BEGIN
            INSERT INTO project_labels (project_key)
            SELECT {PROJECT_KEY_OF_NEW}
            WHERE NOT EXISTS (
                SELECT 1 FROM project_labels WHERE project_key = {PROJECT_KEY_OF_NEW}
            );
        END;"
    ))?;
    Ok(())
}

fn migrate_v6_to_v7(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    create_project_labels(&tx)?;
    tx.pragma_update(None, "user_version", 7)?;
    tx.commit()?;
    Ok(())
}

const BEFORE_2000_MS: i64 = 946_684_800_000;

fn migrate_v7_to_v8(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    let has_last_timestamp: bool = tx.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('file_cursor') WHERE name = 'last_timestamp';",
        [],
        |r| r.get(0),
    )?;
    tx.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS file_cursor (
            path TEXT PRIMARY KEY,
            inode INTEGER NOT NULL,
            size INTEGER NOT NULL,
            mtime INTEGER NOT NULL,
            offset INTEGER NOT NULL
        );

        CREATE TEMP TABLE undated_background AS
        SELECT session_id, model,
               MAX(agent) AS agent, MAX(data_folder) AS data_folder,
               MAX(cwd) AS cwd, MAX(project_root) AS project_root,
               MAX(is_protected) AS is_protected, MIN(reader_version) AS reader_version,
               SUM(input_tokens) AS input_tokens, SUM(output_tokens) AS output_tokens,
               SUM(cache_read_tokens) AS cache_read_tokens,
               SUM(cache_creation_5m) AS cache_creation_5m,
               SUM(cache_creation_1h) AS cache_creation_1h
        FROM turn_aggregates
        WHERE turn_id LIKE '%:background:%' AND block_start_utc < {BEFORE_2000_MS}
        GROUP BY session_id, model;

        CREATE TEMP TABLE turn_usage AS
        SELECT session_id, model,
               SUM(input_tokens) AS input_tokens, SUM(output_tokens) AS output_tokens,
               SUM(cache_read_tokens) AS cache_read_tokens,
               SUM(cache_creation_5m) AS cache_creation_5m,
               SUM(cache_creation_1h) AS cache_creation_1h
        FROM turn_aggregates
        WHERE turn_id NOT LIKE '%:background:%'
          AND session_id IN (SELECT session_id FROM undated_background)
        GROUP BY session_id, model;

        CREATE TEMP TABLE last_activity AS
        SELECT u.session_id,
               COALESCE(
                   (SELECT MAX(block_start_utc) FROM turn_aggregates t
                    WHERE t.session_id = u.session_id
                      AND t.turn_id NOT LIKE '%:background:%'
                      AND t.block_start_utc >= {BEFORE_2000_MS}),
                   (SELECT (MAX(c.mtime) * 1000 / 900000) * 900000 FROM file_cursor c
                    WHERE c.path LIKE '%/' || u.session_id || '.jsonl')
               ) AS block_start_utc
        FROM (SELECT DISTINCT session_id FROM undated_background) u;

        DELETE FROM turn_aggregates
        WHERE turn_id LIKE '%:background:%' AND block_start_utc < {BEFORE_2000_MS};

        INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected,
            turn_start_ms, data_folder, reader_version
        )
        SELECT agent, session_id, session_id || ':background:0', model, 0, 0, block_start_utc,
               input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
               0, 0, NULL, cwd, project_root, is_protected, NULL, data_folder, reader_version
        FROM (
            SELECT b.agent, b.session_id, b.model, a.block_start_utc,
                   MAX(0, b.input_tokens - COALESCE(t.input_tokens, 0)) AS input_tokens,
                   MAX(0, b.output_tokens - COALESCE(t.output_tokens, 0)) AS output_tokens,
                   MAX(0, b.cache_read_tokens - COALESCE(t.cache_read_tokens, 0)) AS cache_read_tokens,
                   MAX(0, b.cache_creation_5m - COALESCE(t.cache_creation_5m, 0)) AS cache_creation_5m,
                   MAX(0, b.cache_creation_1h - COALESCE(t.cache_creation_1h, 0)) AS cache_creation_1h,
                   b.cwd, b.project_root, b.is_protected, b.data_folder, b.reader_version
            FROM undated_background b
            JOIN last_activity a ON a.session_id = b.session_id
            LEFT JOIN turn_usage t ON t.session_id = b.session_id AND t.model = b.model
            WHERE a.block_start_utc IS NOT NULL
        )
        WHERE input_tokens + output_tokens + cache_read_tokens
              + cache_creation_5m + cache_creation_1h > 0;

        DROP TABLE undated_background;
        DROP TABLE turn_usage;
        DROP TABLE last_activity;"
    ))?;
    if !has_last_timestamp {
        tx.execute(
            "ALTER TABLE file_cursor ADD COLUMN last_timestamp INTEGER;",
            [],
        )?;
    }
    tx.pragma_update(None, "user_version", 8)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v8_to_v9(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.pragma_update(None, "user_version", 9)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v9_to_v10(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    let journal_is_legacy: bool = tx.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('request_journal') WHERE name = 'session_id';",
        [],
        |r| r.get(0),
    )?;
    if journal_is_legacy {
        tx.execute_batch(
            "ALTER TABLE request_journal RENAME TO legacy_journal;
            DROP INDEX IF EXISTS idx_journal_session;
            DROP INDEX IF EXISTS idx_journal_turn;
            DROP INDEX IF EXISTS idx_journal_prompt;",
        )?;
    }
    tx.execute_batch(journal::CREATE_JOURNAL)?;
    if journal_is_legacy {
        tx.execute_batch(journal::SLIM_LEGACY_JOURNAL)?;
    }
    tx.pragma_update(None, "user_version", 10)?;
    tx.commit()?;
    conn.execute_batch("VACUUM;")
}

const CREATE_SCAN_SKIPS: &str = "CREATE TABLE IF NOT EXISTS scan_skips (
    path TEXT PRIMARY KEY,
    inode INTEGER NOT NULL,
    size INTEGER NOT NULL,
    reader_version INTEGER NOT NULL
);";

fn migrate_v10_to_v11(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(CREATE_SCAN_SKIPS)?;
    let has_counted_to: bool = tx.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('file_cursor') WHERE name = 'counted_to';",
        [],
        |r| r.get(0),
    )?;
    if !has_counted_to {
        tx.execute_batch("ALTER TABLE file_cursor ADD COLUMN counted_to INTEGER;")?;
    }
    tx.pragma_update(None, "user_version", 11)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v11_to_v12(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(fork::CREATE_FORK_TABLES)?;
    tx.pragma_update(None, "user_version", 12)?;
    tx.commit()?;
    Ok(())
}

fn has_table(conn: &Connection, name: &str) -> Result<bool> {
    conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1;",
        [name],
        |r| r.get(0),
    )
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    conn.query_row(
        &format!("SELECT COUNT(*) > 0 FROM pragma_table_info('{table}') WHERE name = ?1;"),
        [column],
        |r| r.get(0),
    )
}

fn migrate_v12_to_v13(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(sources::CREATE_SOURCE_TABLES)?;
    if has_table(&tx, "read_errors")? {
        tx.execute_batch(sources::COUNT_KEPT_READ_ERRORS)?;
    }
    if has_table(&tx, "format_health")? {
        tx.execute_batch("UPDATE format_health SET sessions_without_usage = 0;")?;
    }
    tx.pragma_update(None, "user_version", 13)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v13_to_v14(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.pragma_update(None, "user_version", 14)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v14_to_v15(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(rollouts::CREATE_ROLLOUTS)?;
    tx.pragma_update(None, "user_version", 15)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v15_to_v16(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(quota::CREATE_QUOTA)?;
    tx.pragma_update(None, "user_version", 16)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v16_to_v17(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(history::CREATE_FLOOR_TABLE)?;
    tx.pragma_update(None, "user_version", 17)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v17_to_v18(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(history::CREATE_SESSION_FLOOR_TABLE)?;
    tx.pragma_update(None, "user_version", 18)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v18_to_v19(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_journal_request
         ON request_journal (request_id) WHERE request_id IS NOT NULL;",
    )?;
    if !has_column(&tx, "turn_prompts", "turn_ref")? {
        tx.execute("ALTER TABLE turn_prompts ADD COLUMN turn_ref INTEGER;", [])?;
    }
    tx.execute_batch(
        "UPDATE turn_prompts
         SET turn_ref = COALESCE(
             turn_ref,
             (SELECT j.turn_ref FROM request_journal j
              JOIN journal_text t ON t.id = j.turn_ref
              WHERE j.prompt_ref = turn_prompts.prompt_ref
                AND j.session_ref = turn_prompts.session_ref
                AND t.value NOT LIKE '%:p:%'
              LIMIT 1)
         )
         WHERE turn_ref IS NULL;",
    )?;
    tx.execute_batch(background::CREATE_COST_STATES)?;
    tx.pragma_update(None, "user_version", 19)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v19_to_v20(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(sources::CREATE_OTEL_RECEIPTS)?;
    tx.pragma_update(None, "user_version", 20)?;
    tx.commit()?;
    Ok(())
}

fn migrate_v20_to_v21(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.pragma_update(None, "user_version", 21)?;
    tx.commit()?;
    Ok(())
}

fn rebuild_with_data_folder_refs(tx: &Transaction<'_>) -> Result<()> {
    if has_column(tx, "turn_aggregates", "data_folder_ref")? {
        return Ok(());
    }
    tx.execute_batch("ALTER TABLE turn_aggregates RENAME TO legacy_aggregates;")?;
    tx.execute_batch(aggregates::CREATE_AGGREGATES)?;
    tx.execute_batch(aggregates::REFERENCE_LEGACY_DATA_FOLDERS)?;
    create_aggregate_indexes(tx)?;
    create_project_labels(tx)
}

fn rebuild_day_rows(tx: &Transaction<'_>) -> Result<()> {
    if has_table(tx, "turn_days")? {
        tx.execute_batch("DROP TABLE turn_days;")?;
    }
    day_rollup::create(tx)?;
    day_rollup::mark_every_turn(tx)?;
    day_rollup::refresh(tx)
}

fn rebuild_journal(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "DROP INDEX IF EXISTS idx_journal_session;
        DROP INDEX IF EXISTS idx_journal_request;
        ALTER TABLE request_journal RENAME TO legacy_journal;",
    )?;
    tx.execute_batch(journal::CREATE_JOURNAL)?;
    tx.execute_batch(journal::COPY_LEGACY_JOURNAL)
}

fn rebuild_path_tables(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "ALTER TABLE file_cursor RENAME TO legacy_cursor;
        ALTER TABLE codex_rollouts RENAME TO legacy_rollouts;",
    )?;
    tx.execute_batch(CREATE_FILE_CURSOR)?;
    tx.execute_batch(rollouts::CREATE_ROLLOUTS)?;
    tx.execute_batch(
        "INSERT INTO file_cursor (path, inode, size, mtime, offset, last_timestamp, counted_to)
        SELECT path, inode, size, mtime, offset, last_timestamp, counted_to FROM legacy_cursor
        ORDER BY path;
        DROP TABLE legacy_cursor;

        INSERT INTO codex_rollouts (path, data_folder, inode, thread_id, root_id, is_subagent,
            cli_version, cwd, session_id, written_ms, turn_open, old_format)
        SELECT path, data_folder, inode, thread_id, root_id, is_subagent,
            cli_version, cwd, session_id, written_ms, turn_open, old_format FROM legacy_rollouts
        ORDER BY path;
        DROP TABLE legacy_rollouts;",
    )
}

fn drop_session_last_request(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DROP TRIGGER IF EXISTS session_last_request_on_insert;
        DROP TRIGGER IF EXISTS session_last_request_on_update;
        DROP TABLE IF EXISTS session_last_request;",
    )
}

fn migrate_v21_to_v22(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    rebuild_with_data_folder_refs(&tx)?;
    rebuild_day_rows(&tx)?;
    drop_session_last_request(&tx)?;
    rebuild_journal(&tx)?;
    rebuild_path_tables(&tx)?;
    tx.pragma_update(None, "user_version", 22)?;
    tx.commit()?;
    conn.execute_batch("VACUUM;")
}

fn migrate_v22_to_v23(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    drop_session_last_request(&tx)?;
    tx.pragma_update(None, "user_version", 23)?;
    tx.commit()?;
    Ok(())
}

type Migration = fn(&mut Connection) -> Result<()>;

const MIGRATIONS_FROM_V1: [Migration; CURRENT_SCHEMA_VERSION as usize - 1] = [
    migrate_v1_to_v2,
    migrate_v2_to_v3,
    migrate_v3_to_v4,
    migrate_v4_to_v5,
    migrate_v5_to_v6,
    migrate_v6_to_v7,
    migrate_v7_to_v8,
    migrate_v8_to_v9,
    migrate_v9_to_v10,
    migrate_v10_to_v11,
    migrate_v11_to_v12,
    migrate_v12_to_v13,
    migrate_v13_to_v14,
    migrate_v14_to_v15,
    migrate_v15_to_v16,
    migrate_v16_to_v17,
    migrate_v17_to_v18,
    migrate_v18_to_v19,
    migrate_v19_to_v20,
    migrate_v20_to_v21,
    migrate_v21_to_v22,
    migrate_v22_to_v23,
];

pub fn apply_migrations(conn: &mut Connection) -> anyhow::Result<()> {
    let user_version: u32 = conn.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
    if user_version == 0 {
        migrate_v0(conn)?;
        return Ok(());
    }
    if user_version > CURRENT_SCHEMA_VERSION {
        return Err(IndexError::NewerVersion {
            found: user_version,
            supported: CURRENT_SCHEMA_VERSION,
        }
        .into());
    }
    if user_version < CURRENT_SCHEMA_VERSION {
        backup_database(conn, &format!("v{user_version}"));
    }
    for migrate in &MIGRATIONS_FROM_V1[user_version as usize - 1..] {
        migrate(conn)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use tempfile::tempdir;

    use super::*;

    const DOWNGRADE_TO_V21: &str = include_str!("../../tests/legacy/downgrade_to_v21.sql");

    fn index_names(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'turn_aggregates' AND name LIKE 'idx_%' ORDER BY name;")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn fresh_index_has_aggregate_indexes() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_migrations(&mut conn).unwrap();
        let version: u32 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        assert_eq!(index_names(&conn), ["idx_agg_block", "idx_agg_session"]);
    }

    #[test]
    fn v3_index_gains_aggregate_indexes() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE request_journal (
                message_id TEXT PRIMARY KEY,
                request_id TEXT,
                session_id TEXT NOT NULL,
                turn_id TEXT NOT NULL,
                prompt_id TEXT,
                model TEXT NOT NULL,
                is_subagent INTEGER NOT NULL DEFAULT 0,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_creation_5m INTEGER NOT NULL DEFAULT 0,
                cache_creation_1h INTEGER NOT NULL DEFAULT 0,
                timestamp INTEGER NOT NULL,
                block_start_utc INTEGER NOT NULL,
                cwd TEXT,
                data_folder TEXT NOT NULL,
                reader_version INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE turn_aggregates (
                agent TEXT NOT NULL,
                session_id TEXT NOT NULL,
                turn_id TEXT NOT NULL,
                model TEXT NOT NULL,
                is_subagent INTEGER NOT NULL DEFAULT 0,
                block_start_utc INTEGER NOT NULL,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_creation_5m INTEGER NOT NULL DEFAULT 0,
                cache_creation_1h INTEGER NOT NULL DEFAULT 0,
                duration_ms INTEGER NOT NULL DEFAULT 0,
                active_duration_ms INTEGER NOT NULL DEFAULT 0,
                prompt_line TEXT,
                cwd TEXT,
                project_root TEXT,
                is_protected INTEGER NOT NULL DEFAULT 0,
                turn_start_ms INTEGER,
                data_folder TEXT NOT NULL,
                reader_version INTEGER NOT NULL DEFAULT 1,
                PRIMARY KEY (turn_id, model, is_subagent, block_start_utc)
            );
            PRAGMA user_version = 3;",
        )
        .unwrap();
        apply_migrations(&mut conn).unwrap();
        let version: u32 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        assert_eq!(index_names(&conn), ["idx_agg_block", "idx_agg_session"]);
    }

    #[test]
    fn v4_to_v5_backs_up_and_preserves_legacy_rows() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("index.db");
        let mut conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE request_journal (
                message_id TEXT PRIMARY KEY,
                request_id TEXT,
                session_id TEXT NOT NULL,
                turn_id TEXT NOT NULL,
                prompt_id TEXT,
                model TEXT NOT NULL,
                is_subagent INTEGER NOT NULL DEFAULT 0,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_creation_5m INTEGER NOT NULL DEFAULT 0,
                cache_creation_1h INTEGER NOT NULL DEFAULT 0,
                timestamp INTEGER NOT NULL,
                block_start_utc INTEGER NOT NULL,
                cwd TEXT,
                data_folder TEXT NOT NULL,
                reader_version INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE turn_aggregates (
                agent TEXT NOT NULL,
                session_id TEXT NOT NULL,
                turn_id TEXT NOT NULL,
                model TEXT NOT NULL,
                is_subagent INTEGER NOT NULL DEFAULT 0,
                block_start_utc INTEGER NOT NULL,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_creation_5m INTEGER NOT NULL DEFAULT 0,
                cache_creation_1h INTEGER NOT NULL DEFAULT 0,
                duration_ms INTEGER NOT NULL DEFAULT 0,
                active_duration_ms INTEGER NOT NULL DEFAULT 0,
                prompt_line TEXT,
                cwd TEXT,
                project_root TEXT,
                is_protected INTEGER NOT NULL DEFAULT 0,
                turn_start_ms INTEGER,
                data_folder TEXT NOT NULL,
                reader_version INTEGER NOT NULL DEFAULT 1,
                PRIMARY KEY (turn_id, model, is_subagent, block_start_utc)
            );
            CREATE INDEX idx_agg_block ON turn_aggregates (block_start_utc);
            CREATE INDEX idx_agg_session ON turn_aggregates (session_id);
            INSERT INTO request_journal (
                message_id, session_id, turn_id, model, is_subagent, input_tokens, output_tokens,
                cache_read_tokens, cache_creation_5m, cache_creation_1h, timestamp, block_start_utc,
                data_folder, reader_version
            ) VALUES ('m-1', 's-1', 's-1:t0', 'claude-haiku-5-5', 0, 20000, 100, 0, 0, 0, 1000, 0, '/tmp/.claude', 1);
            INSERT INTO turn_aggregates (
                agent, session_id, turn_id, model, is_subagent, block_start_utc,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
                duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms,
                data_folder, reader_version
            ) VALUES ('Claude Code', 's-1', 's-1:t0', 'claude-haiku-5-5', 0, 0, 200000, 1000, 0, 0, 0, 1000, 1000, 'hi', '/p', '/p', 0, 1000, '/tmp/.claude', 1);
            PRAGMA user_version = 4;",
        )
        .unwrap();

        apply_migrations(&mut conn).unwrap();

        let version: u32 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        assert!(dir.path().join("index.db.v4.bak").exists());
        assert_eq!(index_names(&conn), ["idx_agg_block", "idx_agg_session"]);

        let (is_long, r_ver): (i64, u32) = conn
            .query_row(
                "SELECT is_long_context, reader_version FROM turn_aggregates WHERE turn_id = 's-1:t0';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(is_long, 0);
        assert_eq!(r_ver, 1);

        conn.execute(
            "INSERT INTO turn_aggregates (
                agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
                input_tokens, data_folder_ref, reader_version
            ) VALUES ('Claude Code', 's-1', 's-1:t0', 'claude-haiku-5-5', 0, 1, 0, 120000, 1, 2);",
            [],
        )
        .unwrap();
    }

    fn v5_index_with_rows(db_path: &std::path::Path) -> Connection {
        let mut conn = Connection::open(db_path).unwrap();
        apply_migrations(&mut conn).unwrap();
        conn.execute_batch(DOWNGRADE_TO_V21).unwrap();
        replace_with_legacy_journal(&conn);
        conn.execute_batch(
            "ALTER TABLE request_journal DROP COLUMN project_root;
            ALTER TABLE request_journal DROP COLUMN is_protected;
            PRAGMA user_version = 5;
            INSERT INTO turn_aggregates (agent, session_id, turn_id, model, is_subagent, block_start_utc, cwd, project_root, is_protected, data_folder)
            VALUES
                ('Claude Code', 's-1', 's-1:t0', 'claude-haiku-5-5', 0, 0, '/work/shop', '/work/shop', 1, '/h/.claude'),
                ('Claude Code', 's-1', 's-1:t0', 'claude-haiku-5-5', 1, 0, '/work/shop/.claude/worktrees/agent-a1', NULL, 0, '/h/.claude'),
                ('Claude Code', 's-2', 's-2:subagent', 'claude-haiku-5-5', 1, 0, '/work/shop/.claude/worktrees/agent-b2', NULL, 0, '/h/.claude'),
                ('Claude Code', 's-3', 's-3:t0', 'claude-haiku-5-5', 0, 0, '/work/notes/drafts', NULL, 0, '/h/.claude');",
        )
        .unwrap();
        apply_migrations(&mut conn).unwrap();
        conn
    }

    fn root_and_protected(conn: &Connection, turn_id: &str, is_subagent: i32) -> (String, i32) {
        conn.query_row(
            "SELECT project_root, is_protected FROM turn_aggregates WHERE turn_id = ?1 AND is_subagent = ?2;",
            rusqlite::params![turn_id, is_subagent],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    #[test]
    fn v5_to_v6_backs_up_first() {
        let dir = tempdir().unwrap();
        v5_index_with_rows(&dir.path().join("index.db"));
        assert!(dir.path().join("index.db.v5.bak").exists());
    }

    #[test]
    fn v5_to_v6_gives_subagent_rows_their_turn_project() {
        let dir = tempdir().unwrap();
        let conn = v5_index_with_rows(&dir.path().join("index.db"));
        assert_eq!(
            root_and_protected(&conn, "s-1:t0", 1),
            ("/work/shop".to_string(), 1)
        );
    }

    #[test]
    fn v5_to_v6_cuts_worktree_when_turn_has_no_project() {
        let dir = tempdir().unwrap();
        let conn = v5_index_with_rows(&dir.path().join("index.db"));
        assert_eq!(
            root_and_protected(&conn, "s-2:subagent", 1),
            ("/work/shop".to_string(), 0)
        );
    }

    #[test]
    fn v5_to_v6_falls_back_to_cwd() {
        let dir = tempdir().unwrap();
        let conn = v5_index_with_rows(&dir.path().join("index.db"));
        assert_eq!(
            root_and_protected(&conn, "s-3:t0", 0),
            ("/work/notes/drafts".to_string(), 0)
        );
    }

    #[test]
    fn v5_journal_ends_slim() {
        let dir = tempdir().unwrap();
        let conn = v5_index_with_rows(&dir.path().join("index.db"));
        let columns: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('request_journal')
                 WHERE name IN ('project_root_ref', 'is_protected', 'session_ref');",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(columns, 3);
    }

    fn replace_with_legacy_journal(conn: &Connection) {
        conn.execute_batch(
            "DROP TABLE request_journal;
            DROP TABLE journal_text;
            CREATE TABLE request_journal (
                message_id TEXT PRIMARY KEY,
                request_id TEXT,
                session_id TEXT NOT NULL,
                turn_id TEXT NOT NULL,
                prompt_id TEXT,
                model TEXT NOT NULL,
                is_subagent INTEGER NOT NULL DEFAULT 0,
                is_long_context INTEGER NOT NULL DEFAULT 0,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_creation_5m INTEGER NOT NULL DEFAULT 0,
                cache_creation_1h INTEGER NOT NULL DEFAULT 0,
                timestamp INTEGER NOT NULL,
                block_start_utc INTEGER NOT NULL,
                cwd TEXT,
                project_root TEXT,
                is_protected INTEGER NOT NULL DEFAULT 0,
                data_folder TEXT NOT NULL,
                reader_version INTEGER NOT NULL DEFAULT 1
            );
            CREATE INDEX idx_journal_session ON request_journal (session_id);
            CREATE INDEX idx_journal_turn ON request_journal (turn_id);
            CREATE INDEX idx_journal_prompt ON request_journal (prompt_id);",
        )
        .unwrap();
    }

    fn v9_index_with_requests(db_path: &std::path::Path) -> Connection {
        let mut conn = Connection::open(db_path).unwrap();
        apply_migrations(&mut conn).unwrap();
        replace_with_legacy_journal(&conn);
        conn.execute_batch(
            "PRAGMA user_version = 9;
            INSERT INTO request_journal (
                message_id, request_id, session_id, turn_id, prompt_id, model, is_subagent,
                is_long_context, input_tokens, output_tokens, cache_read_tokens,
                cache_creation_5m, cache_creation_1h, timestamp, block_start_utc, cwd,
                project_root, is_protected, data_folder, reader_version
            ) VALUES
                ('m-1', 'r-1', 's-1', 's-1:t0', 'p-1', 'claude-opus-5-5', 0, 0, 10, 20, 30, 40, 50, 1000, 900, '/work/shop', '/work/shop', 1, '/h/.claude', 4),
                ('m-2', NULL, 's-1', 's-1:t0', 'p-1', 'claude-haiku-5-5', 1, 1, 1, 2, 3, 4, 5, 2000, 900, '/work/shop/sub', NULL, 0, '/h/.claude', 3),
                ('m-3', 'r-3', 's-2', 's-2:t0', NULL, 'claude-opus-5-5', 0, 0, 7, 8, 9, 0, 0, 3000, 2700, NULL, NULL, 0, '/h/.claude', 4);",
        )
        .unwrap();
        apply_migrations(&mut conn).unwrap();
        conn
    }

    #[test]
    fn v9_journal_keeps_every_request_through_interned_text() {
        let dir = tempdir().unwrap();
        let conn = v9_index_with_requests(&dir.path().join("index.db"));
        let mut stmt = conn
            .prepare(
                "SELECT j.message_id, j.request_id, s.value, t.value, p.value, m.value,
                        j.is_subagent, j.is_long_context,
                        j.input_tokens + j.output_tokens + j.cache_read_tokens
                            + j.cache_creation_5m + j.cache_creation_1h,
                        j.timestamp, j.block_start_utc, c.value, r.value, j.is_protected,
                        f.value, j.reader_version
                 FROM request_journal j
                 JOIN journal_text s ON s.id = j.session_ref
                 JOIN journal_text t ON t.id = j.turn_ref
                 JOIN journal_text m ON m.id = j.model_ref
                 JOIN journal_text f ON f.id = j.data_folder_ref
                 LEFT JOIN journal_text p ON p.id = j.prompt_ref
                 LEFT JOIN journal_text c ON c.id = j.cwd_ref
                 LEFT JOIN journal_text r ON r.id = j.project_root_ref
                 ORDER BY j.message_id;",
            )
            .unwrap();
        let rows: Vec<String> = stmt
            .query_map([], |r| {
                Ok((0..16)
                    .map(|i| match r.get_ref(i).unwrap() {
                        rusqlite::types::ValueRef::Null => "-".to_string(),
                        rusqlite::types::ValueRef::Integer(n) => n.to_string(),
                        other => other.as_str().unwrap().to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(" "))
            })
            .unwrap()
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                "m-1 r-1 s-1 s-1:t0 p-1 claude-opus-5-5 0 0 150 1000 900 /work/shop /work/shop 1 /h/.claude 4",
                "m-2 - s-1 s-1:t0 p-1 claude-haiku-5-5 1 1 15 2000 900 /work/shop/sub - 0 /h/.claude 3",
                "m-3 r-3 s-2 s-2:t0 - claude-opus-5-5 0 0 24 3000 2700 - - 0 /h/.claude 4",
            ]
        );
    }

    #[test]
    fn v9_journal_stores_each_text_once_and_keeps_one_index() {
        let dir = tempdir().unwrap();
        let conn = v9_index_with_requests(&dir.path().join("index.db"));
        let texts: i64 = conn
            .query_row("SELECT COUNT(*) FROM journal_text;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(texts, 10);
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'request_journal' AND sql IS NOT NULL ORDER BY name;")
            .unwrap();
        let indexes: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(indexes, ["idx_journal_request", "idx_journal_session"]);
        let legacy_tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'legacy_journal';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy_tables, 0);
    }

    #[test]
    fn v10_index_gains_scan_skips() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_migrations(&mut conn).unwrap();
        conn.execute_batch(
            "DROP TABLE scan_skips;
            ALTER TABLE file_cursor DROP COLUMN counted_to;
            INSERT INTO file_cursor (path, inode, size, mtime, offset) VALUES ('/a.jsonl', 1, 9, 0, 7);
            PRAGMA user_version = 10;",
        )
        .unwrap();
        apply_migrations(&mut conn).unwrap();
        let version: u32 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        conn.execute(
            "INSERT INTO scan_skips (path, inode, size, reader_version) VALUES ('/a.jsonl', 1, 2, 4);",
            [],
        )
        .unwrap();
        let counted_to: u64 = conn
            .query_row(
                "SELECT COALESCE(counted_to, offset) FROM file_cursor WHERE path = '/a.jsonl';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(counted_to, 7);
    }

    #[test]
    fn v9_to_v10_backs_up_and_gives_back_freed_space() {
        let dir = tempdir().unwrap();
        let conn = v9_index_with_requests(&dir.path().join("index.db"));
        assert!(dir.path().join("index.db.v9.bak").exists());
        let free_pages: i64 = conn
            .query_row("PRAGMA freelist_count;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(free_pages, 0);
    }

    #[test]
    fn v6_to_v7_labels_projects_by_first_seen_turn() {
        let dir = tempdir().unwrap();
        let mut conn = Connection::open(dir.path().join("index.db")).unwrap();
        apply_migrations(&mut conn).unwrap();
        conn.execute_batch(DOWNGRADE_TO_V21).unwrap();
        conn.execute_batch(
            "DROP TABLE project_labels;
            PRAGMA user_version = 6;
            INSERT INTO turn_aggregates (agent, session_id, turn_id, model, block_start_utc, cwd, project_root, turn_start_ms, data_folder)
            VALUES
                ('Claude Code', 's-1', 's-1:t0', 'm', 300, '/work/shop', '/work/shop', 300, '/h/.claude'),
                ('Claude Code', 's-2', 's-2:t0', 'm', 100, '/work/tools', '/work/tools', NULL, '/h/.claude'),
                ('Claude Code', 's-3', 's-3:t0', 'm', 200, '/work/notes/drafts', NULL, 200, '/h/.claude'),
                ('Claude Code', 's-4', 's-4:t0', 'm', 50, NULL, NULL, 50, '/h/.claude');",
        )
        .unwrap();
        apply_migrations(&mut conn).unwrap();

        let mut stmt = conn
            .prepare("SELECT project_key FROM project_labels ORDER BY ordinal;")
            .unwrap();
        let keys: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(keys, ["/work/tools", "/work/notes/drafts", "/work/shop"]);
    }

    #[test]
    fn v15_index_gains_quota_windows() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_migrations(&mut conn).unwrap();
        conn.execute_batch(
            "DROP TABLE quota_windows;
            PRAGMA user_version = 15;",
        )
        .unwrap();
        apply_migrations(&mut conn).unwrap();
        let version: u32 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        conn.execute(
            "INSERT INTO quota_windows (data_folder, window_key, agent, label, percent, resets_at_ms, fetched_at_ms, sort_order)
             VALUES ('/h/.claude', 'five_hour', 'Claude Code', '5-hour', 42.0, 1000, 500, 0);",
            [],
        )
        .unwrap();
    }

    #[test]
    fn v16_index_gains_history_floor() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_migrations(&mut conn).unwrap();
        conn.execute_batch(
            "DROP TABLE history_session_floor;
            DROP TABLE history_floor;
            PRAGMA user_version = 16;",
        )
        .unwrap();
        apply_migrations(&mut conn).unwrap();
        let version: u32 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        conn.execute(
            "INSERT INTO history_floor (id, floor_ms) VALUES (1, 12345);",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO history_session_floor (session_id, model, from_delete) VALUES ('s-1', 'm', 1);",
            [],
        )
        .unwrap();
    }

    #[test]
    fn v18_index_gains_otel_matching_and_cost_states() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_migrations(&mut conn).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_journal_request;
            DROP TABLE session_cost_states;
            DROP TABLE turn_prompts;
            CREATE TABLE turn_prompts (
                prompt_ref INTEGER NOT NULL,
                session_ref INTEGER NOT NULL,
                PRIMARY KEY (prompt_ref, session_ref)
            ) WITHOUT ROWID;
            PRAGMA user_version = 18;",
        )
        .unwrap();
        apply_migrations(&mut conn).unwrap();
        let version: u32 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        assert!(has_column(&conn, "turn_prompts", "turn_ref").unwrap());
        assert!(has_table(&conn, "session_cost_states").unwrap());
        let has_req_idx: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'index' AND name = 'idx_journal_request';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(has_req_idx);
    }

    #[test]
    fn v22_index_drops_the_latest_request_table_and_still_takes_requests() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_migrations(&mut conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_last_request (
                session_ref INTEGER PRIMARY KEY,
                last_timestamp INTEGER NOT NULL
            );
            CREATE INDEX idx_session_last_request ON session_last_request (last_timestamp);
            CREATE TRIGGER session_last_request_on_insert AFTER INSERT ON request_journal
            BEGIN
                INSERT INTO session_last_request (session_ref, last_timestamp)
                VALUES (NEW.session_ref, NEW.timestamp)
                ON CONFLICT (session_ref) DO UPDATE
                SET last_timestamp = MAX(last_timestamp, excluded.last_timestamp);
            END;
            CREATE TRIGGER session_last_request_on_update AFTER UPDATE ON request_journal
            BEGIN
                INSERT INTO session_last_request (session_ref, last_timestamp)
                VALUES (NEW.session_ref, NEW.timestamp)
                ON CONFLICT (session_ref) DO UPDATE
                SET last_timestamp = MAX(last_timestamp, excluded.last_timestamp);
            END;
            PRAGMA user_version = 22;",
        )
        .unwrap();

        apply_migrations(&mut conn).unwrap();

        let version: u32 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        let left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE '%session_last_request%';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
        conn.execute_batch(
            "INSERT INTO request_journal (message_id, session_ref, turn_ref, model_ref, timestamp,
                block_start_utc, data_folder_ref)
            VALUES ('m1', 1, 10, 20, 1000, 0, 30);
            UPDATE request_journal SET timestamp = 9000 WHERE message_id = 'm1';",
        )
        .unwrap();
    }

    fn rows_of(conn: &Connection, sql: &str) -> Vec<Vec<rusqlite::types::Value>> {
        let mut stmt = conn.prepare(sql).unwrap();
        let columns = stmt.column_count();
        stmt.query_map([], |r| (0..columns).map(|i| r.get(i)).collect())
            .unwrap()
            .collect::<Result<_>>()
            .unwrap()
    }

    #[test]
    fn v21_index_gets_slimmer_and_keeps_every_number() {
        let dir = tempdir().unwrap();
        let mut conn = Connection::open(dir.path().join("index.db")).unwrap();
        apply_migrations(&mut conn).unwrap();
        conn.execute_batch(DOWNGRADE_TO_V21).unwrap();
        conn.execute_batch(
            "INSERT INTO turn_aggregates (agent, session_id, turn_id, model, block_start_utc,
                input_tokens, duration_ms, prompt_line, cwd, project_root, turn_start_ms, data_folder)
            VALUES
                ('Claude Code', 's-1', 's-1:t0', 'm', 0, 10, 60, 'fix it', '/w', '/w', 5, '/h/.claude'),
                ('Claude Code', 's-1', 's-1:t0', 'm', 900000, 20, 70, 'fix it', '/w', '/w', 5, '/h/.claude'),
                ('Codex CLI', 's-2', 's-2:t0', 'g', 0, 40, 80, NULL, NULL, NULL, NULL, '/h/.codex');
            INSERT INTO request_journal (message_id, request_id, session_ref, turn_ref, model_ref,
                input_tokens, timestamp, block_start_utc, data_folder_ref)
            VALUES ('m-2', 'req_aaaaaaaa', 1, 10, 20, 7, 3000, 0, 30),
                   ('m-1', 'req_bbbbbbbb', 1, 10, 20, 8, 1000, 0, 30),
                   ('m-3', NULL, 2, 11, 20, 9, 2000, 0, 30);
            INSERT INTO file_cursor (path, inode, size, mtime, offset, last_timestamp, counted_to)
            VALUES ('/b.jsonl', 2, 9, 1, 9, 77, 8), ('/a.jsonl', 1, 5, 1, 5, NULL, NULL);
            INSERT INTO codex_rollouts (path, data_folder, inode, thread_id) VALUES ('/r', '/h/.codex', 3, 't');",
        )
        .unwrap();
        let journal = "SELECT * FROM request_journal ORDER BY message_id;";
        let cursors = "SELECT * FROM file_cursor ORDER BY path;";
        let rollouts = "SELECT * FROM codex_rollouts;";
        let before = [journal, cursors, rollouts].map(|sql| rows_of(&conn, sql));
        let turns_before = rows_of(
            &conn,
            "SELECT turn_id, block_start_utc, input_tokens, duration_ms, prompt_line, data_folder
             FROM turn_aggregates ORDER BY 1, 2;",
        );

        apply_migrations(&mut conn).unwrap();

        assert_eq!(
            [journal, cursors, rollouts].map(|sql| rows_of(&conn, sql)),
            before
        );
        assert_eq!(
            rows_of(
                &conn,
                "SELECT a.turn_id, a.block_start_utc, a.input_tokens, a.duration_ms, a.prompt_line, f.value
                 FROM turn_aggregates a JOIN journal_text f ON f.id = a.data_folder_ref ORDER BY 1, 2;",
            ),
            turns_before
        );
        let days: (i64, i64) = conn
            .query_row(
                "SELECT SUM(input_tokens), SUM(duration_ms) FROM turn_days;",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(days, (70, 210));
        assert!(dir.path().join("index.db.v21.bak").exists());
        let free_pages: i64 = conn
            .query_row("PRAGMA freelist_count;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(free_pages, 0);
        let plan: String = conn
            .query_row(
                &format!(
                    "EXPLAIN QUERY PLAN SELECT 1 FROM request_journal j WHERE {};",
                    journal::REQUEST_ID_IS_1
                ),
                ["req_aaaaaaaa"],
                |r| r.get(3),
            )
            .unwrap();
        assert!(plan.contains("idx_journal_request"), "{plan}");
    }

    #[test]
    fn v19_index_gains_otel_receipts() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply_migrations(&mut conn).unwrap();
        conn.execute_batch("DROP TABLE otel_receipts; PRAGMA user_version = 19;")
            .unwrap();
        apply_migrations(&mut conn).unwrap();
        let version: u32 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, CURRENT_SCHEMA_VERSION);
        assert!(has_table(&conn, "otel_receipts").unwrap());
    }
}
