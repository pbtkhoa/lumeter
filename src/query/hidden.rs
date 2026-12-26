use rusqlite::{Connection, params};

const RESET: &str = "
    CREATE TEMP TABLE IF NOT EXISTS hidden_folders (path TEXT PRIMARY KEY);
    DELETE FROM temp.hidden_folders;
    DROP VIEW IF EXISTS temp.turn_aggregates;
    DROP VIEW IF EXISTS temp.turn_days;
    DROP VIEW IF EXISTS temp.request_journal;";

const VIEWS: &str = "
    CREATE TEMP VIEW turn_aggregates AS
        SELECT * FROM main.turn_aggregates
        WHERE data_folder_ref NOT IN (
            SELECT id FROM main.journal_text
            WHERE value IN (SELECT path FROM temp.hidden_folders)
        );
    CREATE TEMP VIEW turn_days AS
        SELECT * FROM main.turn_days
        WHERE data_folder_ref NOT IN (
            SELECT id FROM main.journal_text
            WHERE value IN (SELECT path FROM temp.hidden_folders)
        );
    CREATE TEMP VIEW request_journal AS
        SELECT * FROM main.request_journal
        WHERE data_folder_ref NOT IN (
            SELECT id FROM main.journal_text
            WHERE value IN (SELECT path FROM temp.hidden_folders)
        );";

pub fn hide_data_folders(conn: &Connection, folders: &[String]) -> rusqlite::Result<()> {
    conn.execute_batch(RESET)?;
    if folders.is_empty() {
        return Ok(());
    }
    {
        let mut insert =
            conn.prepare("INSERT OR IGNORE INTO temp.hidden_folders (path) VALUES (?1);")?;
        for folder in folders {
            insert.execute(params![folder])?;
        }
    }
    conn.execute_batch(VIEWS)
}
