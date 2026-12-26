use rusqlite::{Connection, Result};

const LOCAL_DAY_START: &str = "CAST(strftime('%s', date(a.block_start_utc / 1000, 'unixepoch', 'localtime'), 'utc') AS INTEGER) * 1000";
const INSERT_COLUMNS: &str = "agg_id, day_start_utc, day_end_utc, block_start_utc, price_day_utc,
    input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
    duration_ms, active_duration_ms, turn_start_ms";
const LOCAL_DAY_END: &str = "CAST(strftime('%s', date(a.block_start_utc / 1000, 'unixepoch', 'localtime', '+1 day'), 'utc') AS INTEGER) * 1000";

pub(super) fn create(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS day_sums (
            agg_id INTEGER PRIMARY KEY,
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
            turn_start_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_days_start ON day_sums (day_start_utc);
        CREATE VIEW IF NOT EXISTS turn_days AS
            SELECT a.agent, a.session_id, a.turn_id, a.model, a.is_subagent, a.is_long_context,
                d.day_start_utc, d.day_end_utc, d.block_start_utc, d.price_day_utc,
                d.input_tokens, d.output_tokens, d.cache_read_tokens,
                d.cache_creation_5m, d.cache_creation_1h,
                d.duration_ms, d.active_duration_ms, a.prompt_line, a.project_root, a.cwd,
                d.turn_start_ms, a.data_folder_ref
            FROM day_sums d
            JOIN turn_aggregates a ON a.id = d.agg_id;
        CREATE TABLE IF NOT EXISTS day_dirty (
            turn_id TEXT NOT NULL,
            block_start_utc INTEGER NOT NULL,
            PRIMARY KEY (turn_id, block_start_utc)
        ) WITHOUT ROWID;
        CREATE TRIGGER IF NOT EXISTS day_dirty_on_insert AFTER INSERT ON turn_aggregates
        BEGIN
            INSERT INTO day_dirty (turn_id, block_start_utc)
            SELECT NEW.turn_id, NEW.block_start_utc
            WHERE NOT EXISTS (
                SELECT 1 FROM day_dirty
                WHERE turn_id = NEW.turn_id AND block_start_utc = NEW.block_start_utc
            );
        END;
        CREATE TRIGGER IF NOT EXISTS day_dirty_on_update AFTER UPDATE ON turn_aggregates
        BEGIN
            INSERT INTO day_dirty (turn_id, block_start_utc)
            SELECT OLD.turn_id, OLD.block_start_utc
            WHERE NOT EXISTS (
                SELECT 1 FROM day_dirty
                WHERE turn_id = OLD.turn_id AND block_start_utc = OLD.block_start_utc
            );
            INSERT INTO day_dirty (turn_id, block_start_utc)
            SELECT NEW.turn_id, NEW.block_start_utc
            WHERE NOT EXISTS (
                SELECT 1 FROM day_dirty
                WHERE turn_id = NEW.turn_id AND block_start_utc = NEW.block_start_utc
            );
        END;
        CREATE TRIGGER IF NOT EXISTS day_dirty_on_delete AFTER DELETE ON turn_aggregates
        BEGIN
            DELETE FROM day_sums WHERE agg_id = OLD.id;
            INSERT INTO day_dirty (turn_id, block_start_utc)
            SELECT OLD.turn_id, OLD.block_start_utc
            WHERE NOT EXISTS (
                SELECT 1 FROM day_dirty
                WHERE turn_id = OLD.turn_id AND block_start_utc = OLD.block_start_utc
            );
        END;",
    )?;
    Ok(())
}

pub(super) fn mark_every_turn(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM day_dirty;
         INSERT INTO day_dirty (turn_id, block_start_utc)
         SELECT turn_id, MIN(block_start_utc) FROM turn_aggregates GROUP BY turn_id;",
    )?;
    Ok(())
}

pub(crate) fn refresh(conn: &Connection) -> Result<()> {
    let dirty: bool = conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM day_dirty);")?
        .query_row([], |r| r.get(0))?;
    if !dirty {
        return Ok(());
    }
    let with = format!(
        "WITH fine AS (
            SELECT a.*, {LOCAL_DAY_START} AS day_start, {LOCAL_DAY_END} AS day_end,
                COALESCE(NULLIF(a.project_root, ''), NULLIF(a.cwd, ''), 'unknown') AS project_key
            FROM turn_aggregates a
            WHERE a.turn_id IN (SELECT turn_id FROM day_dirty)
        ),
        blocks AS (
            SELECT turn_id, day_start, MAX(duration_ms) AS d, MAX(active_duration_ms) AS ad
            FROM fine GROUP BY turn_id, day_start, block_start_utc
        ),
        spans AS (
            SELECT turn_id, day_start, SUM(d) AS d, SUM(ad) AS ad FROM blocks
            GROUP BY turn_id, day_start
        ),
        places AS (
            SELECT turn_id, day_start, COUNT(DISTINCT project_key) AS projects FROM fine
            GROUP BY turn_id, day_start
        )"
    );
    let rolled = format!(
        "INSERT INTO day_sums ({INSERT_COLUMNS})
        {with}
        SELECT MIN(f.id), f.day_start, f.day_end, f.day_start, f.block_start_utc / 86400000 * 86400000,
            SUM(f.input_tokens), SUM(f.output_tokens), SUM(f.cache_read_tokens),
            SUM(f.cache_creation_5m), SUM(f.cache_creation_1h),
            s.d, s.ad, MIN(COALESCE(f.turn_start_ms, f.block_start_utc))
        FROM fine f
        JOIN spans s ON s.turn_id = f.turn_id AND s.day_start = f.day_start
        JOIN places p ON p.turn_id = f.turn_id AND p.day_start = f.day_start
        WHERE p.projects = 1
        GROUP BY f.agent, f.session_id, f.turn_id, f.model, f.is_subagent, f.is_long_context,
            f.day_start, f.day_end, f.block_start_utc / 86400000,
            f.prompt_line, f.project_root, f.cwd, f.data_folder_ref"
    );
    let copied = format!(
        "INSERT INTO day_sums ({INSERT_COLUMNS})
        {with}
        SELECT f.id, f.day_start, f.day_end, f.block_start_utc, f.block_start_utc / 86400000 * 86400000,
            f.input_tokens, f.output_tokens, f.cache_read_tokens,
            f.cache_creation_5m, f.cache_creation_1h,
            f.duration_ms, f.active_duration_ms,
            COALESCE(f.turn_start_ms, f.block_start_utc)
        FROM fine f
        JOIN places p ON p.turn_id = f.turn_id AND p.day_start = f.day_start
        WHERE p.projects > 1"
    );
    for sql in [
        "DELETE FROM day_sums WHERE agg_id IN (
            SELECT id FROM turn_aggregates WHERE turn_id IN (SELECT turn_id FROM day_dirty)
        )",
        rolled.as_str(),
        copied.as_str(),
        "DELETE FROM day_dirty",
    ] {
        conn.prepare_cached(sql)?.execute([])?;
    }
    Ok(())
}
