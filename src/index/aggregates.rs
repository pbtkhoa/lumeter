pub(super) const CREATE_AGGREGATES: &str = "
    CREATE TABLE IF NOT EXISTS turn_aggregates (
        id INTEGER PRIMARY KEY,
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
        data_folder_ref INTEGER NOT NULL,
        reader_version INTEGER NOT NULL DEFAULT 1,
        UNIQUE (turn_id, model, is_subagent, is_long_context, block_start_utc)
    );";

pub(super) const REFERENCE_LEGACY_DATA_FOLDERS: &str = "
    INSERT OR IGNORE INTO journal_text (value)
    SELECT DISTINCT data_folder FROM legacy_aggregates;

    INSERT INTO turn_aggregates (
        agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
        input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
        duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected,
        turn_start_ms, data_folder_ref, reader_version
    )
    SELECT a.agent, a.session_id, a.turn_id, a.model, a.is_subagent, a.is_long_context,
           a.block_start_utc, a.input_tokens, a.output_tokens, a.cache_read_tokens,
           a.cache_creation_5m, a.cache_creation_1h, a.duration_ms, a.active_duration_ms,
           a.prompt_line, a.cwd, a.project_root, a.is_protected, a.turn_start_ms, f.id,
           a.reader_version
    FROM legacy_aggregates a
    JOIN journal_text f ON f.value = a.data_folder
    ORDER BY a.rowid;

    DROP TABLE legacy_aggregates;";
