DROP VIEW turn_days;
ALTER TABLE turn_aggregates RENAME TO slim_aggregates;
CREATE TABLE turn_aggregates (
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
INSERT INTO turn_aggregates
SELECT a.agent, a.session_id, a.turn_id, a.model, a.is_subagent, a.is_long_context,
       a.block_start_utc, a.input_tokens, a.output_tokens, a.cache_read_tokens,
       a.cache_creation_5m, a.cache_creation_1h, a.duration_ms, a.active_duration_ms,
       a.prompt_line, a.cwd, a.project_root, a.is_protected, a.turn_start_ms, f.value,
       a.reader_version
FROM slim_aggregates a
JOIN journal_text f ON f.id = a.data_folder_ref
ORDER BY a.id;
DROP TABLE slim_aggregates;
DROP TABLE day_sums;
CREATE INDEX idx_agg_block ON turn_aggregates (block_start_utc);
CREATE INDEX idx_agg_session ON turn_aggregates (session_id);

CREATE TABLE turn_days (
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    model TEXT NOT NULL,
    is_subagent INTEGER NOT NULL,
    is_long_context INTEGER NOT NULL,
    day_start_utc INTEGER NOT NULL,
    day_end_utc INTEGER NOT NULL,
    block_start_utc INTEGER NOT NULL,
    price_day_utc INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_creation_5m INTEGER NOT NULL,
    cache_creation_1h INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    active_duration_ms INTEGER NOT NULL,
    prompt_line TEXT,
    project_root TEXT,
    cwd TEXT,
    turn_start_ms INTEGER NOT NULL,
    data_folder TEXT NOT NULL DEFAULT ''
);
CREATE INDEX idx_days_start ON turn_days (day_start_utc);
CREATE INDEX idx_days_turn ON turn_days (turn_id);

DROP INDEX idx_journal_session;
DROP INDEX idx_journal_request;
ALTER TABLE request_journal RENAME TO slim_journal;
CREATE TABLE request_journal (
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
) WITHOUT ROWID;
INSERT INTO request_journal SELECT * FROM slim_journal;
DROP TABLE slim_journal;
CREATE INDEX idx_journal_session ON request_journal (session_ref, timestamp);
CREATE INDEX idx_journal_request ON request_journal (request_id) WHERE request_id IS NOT NULL;

ALTER TABLE file_cursor RENAME TO slim_cursor;
CREATE TABLE file_cursor (
    path TEXT PRIMARY KEY,
    inode INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    offset INTEGER NOT NULL,
    last_timestamp INTEGER,
    counted_to INTEGER
);
INSERT INTO file_cursor SELECT * FROM slim_cursor;
DROP TABLE slim_cursor;

CREATE TABLE session_last_request (
    session_ref INTEGER PRIMARY KEY,
    last_timestamp INTEGER NOT NULL
);
CREATE INDEX idx_session_last_request ON session_last_request (last_timestamp);
INSERT INTO session_last_request (session_ref, last_timestamp)
SELECT session_ref, MAX(timestamp) FROM request_journal GROUP BY session_ref;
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
PRAGMA user_version = 21;
