#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

mod plan;
mod rng;
mod shape;
mod words;
mod write;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Utc};
use lumeter::index::Index;
use lumeter::model::Agent;

pub use plan::{DAYS, JOURNAL_DAYS};
pub use rng::Rng;
pub use shape::{Shape, Sizes, describe};
pub use words::{SEARCH_WORD, project_names, prompt_line};

use plan::{END_MS, LIVE_SESSIONS, Planner, Session, journal_cutoff_ms};
use write::{DataFolders, Writer};

pub const DEFAULT_SEED: u64 = 0x4C55_4D45_5445_5231;

pub struct FakeIndex {
    pub db_path: PathBuf,
    pub claude_dir: PathBuf,
    pub live_sessions: usize,
}

#[must_use]
pub fn end_instant() -> DateTime<Utc> {
    DateTime::from_timestamp_millis(END_MS).unwrap_or_default()
}

#[must_use]
pub fn paths(out_dir: &Path) -> FakeIndex {
    let claude_dir = out_dir.join("claude");
    let live_sessions = fs::read_dir(claude_dir.join("sessions")).map_or(0, Iterator::count);
    FakeIndex {
        db_path: out_dir.join("index.db"),
        claude_dir,
        live_sessions,
    }
}

pub fn build(out_dir: &Path, scale: u32, seed: u64) -> Result<FakeIndex> {
    if out_dir.exists() {
        fs::remove_dir_all(out_dir)?;
    }
    let claude_dir = out_dir.join("claude");
    fs::create_dir_all(&claude_dir)?;
    let db_path = out_dir.join("index.db");

    let mut index = Index::open(&db_path)?;
    index.conn().pragma_update(None, "synchronous", "OFF")?;
    let folders = DataFolders {
        claude: "/home/fake/.claude".to_string(),
        codex: "/home/fake/.codex".to_string(),
        antigravity: "/home/fake/.gemini/antigravity".to_string(),
    };

    let mut planner = Planner::new(seed, scale);
    let mut last_day = Vec::new();
    {
        let mut writer = Writer::new(&mut index, &folders);
        for day in 0..DAYS {
            let sessions = planner.sessions_for_day(day);
            for session in &sessions {
                writer.write_session(session, &planner.projects[session.project])?;
            }
            if day == DAYS - 1 {
                last_day = sessions;
            }
        }
    }

    index.conn().execute(
        "DELETE FROM request_journal WHERE timestamp < ?1",
        [journal_cutoff_ms()],
    )?;
    lumeter::index::journal::drop_unused_text(index.conn())?;
    index
        .conn()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
    drop(index);

    let live_sessions = write_live_sessions(&claude_dir, &last_day)?;
    Ok(FakeIndex {
        db_path,
        claude_dir,
        live_sessions,
    })
}

fn write_live_sessions(claude_dir: &Path, last_day: &[Session]) -> Result<usize> {
    let sessions_dir = claude_dir.join("sessions");
    fs::create_dir_all(&sessions_dir)?;
    let mut claude: Vec<&Session> = last_day
        .iter()
        .filter(|s| s.agent == Agent::ClaudeCode)
        .collect();
    claude.sort_by_key(|s| std::cmp::Reverse(s.end()));
    let statuses = ["busy", "busy", "waiting", "idle", "idle"];
    for (position, session) in claude.iter().take(LIVE_SESSIONS).enumerate() {
        let pid = 41_000 + position as u32;
        let file = serde_json::json!({
            "pid": pid,
            "sessionId": session.id,
            "cwd": session.cwd,
            "status": statuses[position % statuses.len()],
            "startedAt": session.start(),
        });
        fs::write(sessions_dir.join(format!("{pid}.json")), file.to_string())?;
    }
    Ok(claude.len().min(LIVE_SESSIONS))
}
