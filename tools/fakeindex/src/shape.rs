use std::fmt;
use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OpenFlags};

use crate::plan::{DAYS, JOURNAL_DAYS};

const TOKENS: &str =
    "(input_tokens + output_tokens + cache_read_tokens + cache_creation_5m + cache_creation_1h)";
const MB: f64 = 1_048_576.0;

pub struct Sizes {
    pub file: u64,
    pub journal: u64,
    pub aggregates: u64,
    pub day_rows: u64,
}

impl Sizes {
    #[must_use]
    pub fn other(&self) -> u64 {
        self.file
            .saturating_sub(self.journal + self.aggregates + self.day_rows)
    }

    #[must_use]
    pub fn aggregate_growth_per_month(&self) -> u64 {
        (self.aggregates + self.day_rows) * 30 / DAYS as u64
    }
}

pub struct Shape {
    pub sessions: u64,
    pub turns: u64,
    pub rows: u64,
    pub busiest_day_turns: u64,
    pub projects: u64,
    pub subagent_share: f64,
    pub models: Vec<(String, f64)>,
    pub agent_sessions: Vec<(String, u64)>,
    pub journal_rows: u64,
    pub background_rows: u64,
    pub day_row_count: u64,
    pub sizes: Sizes,
}

pub fn describe(db_path: &Path) -> Result<Shape> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let count = |sql: &str| -> Result<u64> { Ok(conn.query_row(sql, [], |r| r.get(0))?) };
    let not_background = "turn_id NOT LIKE '%:background:%'";

    let sessions = count(&format!(
        "SELECT COUNT(DISTINCT session_id) FROM turn_aggregates WHERE {not_background}"
    ))?;
    let turns = count(&format!(
        "SELECT COUNT(DISTINCT turn_id) FROM turn_aggregates WHERE {not_background}"
    ))?;
    let rows = count("SELECT COUNT(*) FROM turn_aggregates")?;
    let background_rows = count(&format!(
        "SELECT COUNT(*) FROM turn_aggregates WHERE NOT ({not_background})"
    ))?;
    let busiest_day_turns = count(&format!(
        "SELECT MAX(n) FROM (SELECT COUNT(DISTINCT turn_id) AS n FROM turn_aggregates
         WHERE {not_background} GROUP BY turn_start_ms / 86400000)"
    ))?;
    let projects = count(
        "SELECT COUNT(DISTINCT COALESCE(NULLIF(project_root, ''), cwd)) FROM turn_aggregates",
    )?;
    let journal_rows = count("SELECT COUNT(*) FROM request_journal")?;
    let day_row_count = count("SELECT COUNT(*) FROM turn_days")?;

    let total: f64 = conn.query_row(
        &format!("SELECT CAST(SUM({TOKENS}) AS REAL) FROM turn_aggregates"),
        [],
        |r| r.get(0),
    )?;
    let subagent: f64 = conn.query_row(
        &format!(
            "SELECT CAST(COALESCE(SUM({TOKENS}), 0) AS REAL) FROM turn_aggregates WHERE is_subagent = 1"
        ),
        [],
        |r| r.get(0),
    )?;

    let mut stmt = conn.prepare(&format!(
        "SELECT model, CAST(SUM({TOKENS}) AS REAL) FROM turn_aggregates GROUP BY model ORDER BY 2 DESC"
    ))?;
    let models = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)? / total))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut stmt = conn.prepare(
        "SELECT agent, COUNT(DISTINCT session_id) FROM turn_aggregates GROUP BY agent ORDER BY 2 DESC",
    )?;
    let agent_sessions = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;

    let table_bytes = |table: &str| -> Result<u64> {
        Ok(conn.query_row(
            "SELECT COALESCE(SUM(d.pgsize), 0) FROM dbstat d
             JOIN sqlite_master m ON m.name = d.name WHERE m.tbl_name = ?1",
            [table],
            |r| r.get(0),
        )?)
    };
    let sizes = Sizes {
        file: std::fs::metadata(db_path)?.len(),
        journal: table_bytes("request_journal")? + table_bytes("journal_text")?,
        aggregates: table_bytes("turn_aggregates")?,
        day_rows: table_bytes("day_sums")?,
    };

    Ok(Shape {
        sessions,
        turns,
        rows,
        busiest_day_turns,
        projects,
        subagent_share: subagent / total,
        models,
        agent_sessions,
        journal_rows,
        background_rows,
        day_row_count,
        sizes,
    })
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let days = DAYS as f64;
        writeln!(
            f,
            "  per day: {:.1} Sessions, {:.1} Turns, {:.1} aggregate rows (busiest day {} Turns)",
            self.sessions as f64 / days,
            self.turns as f64 / days,
            self.rows as f64 / days,
            self.busiest_day_turns
        )?;
        writeln!(
            f,
            "  day rows: {} ({:.1} a day)",
            self.day_row_count,
            self.day_row_count as f64 / days
        )?;
        writeln!(f, "  Projects: {}", self.projects)?;
        writeln!(
            f,
            "  Subagents: {:.1}% of Usage",
            self.subagent_share * 100.0
        )?;
        let models: Vec<String> = self
            .models
            .iter()
            .map(|(model, share)| format!("{model} {:.1}%", share * 100.0))
            .collect();
        writeln!(f, "  Models by Usage: {}", models.join(", "))?;
        let agents: Vec<String> = self
            .agent_sessions
            .iter()
            .map(|(agent, n)| {
                format!(
                    "{agent} {:.1}%",
                    *n as f64 * 100.0 / self.sessions.max(1) as f64
                )
            })
            .collect();
        writeln!(f, "  Sessions by Agent: {}", agents.join(", "))?;
        writeln!(
            f,
            "  Background Usage rows: {}; journal: {} requests over {JOURNAL_DAYS} days ({:.0} a day)",
            self.background_rows,
            self.journal_rows,
            self.journal_rows as f64 / JOURNAL_DAYS as f64
        )?;
        write!(
            f,
            "  Size: {:.1} MB (journal {:.1} MB, aggregates {:.1} MB, day rows {:.1} MB, other {:.1} MB); aggregates and day rows grow {:.2} MB a month",
            self.sizes.file as f64 / MB,
            self.sizes.journal as f64 / MB,
            self.sizes.aggregates as f64 / MB,
            self.sizes.day_rows as f64 / MB,
            self.sizes.other() as f64 / MB,
            self.sizes.aggregate_growth_per_month() as f64 / MB
        )
    }
}
