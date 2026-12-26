use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;

use crate::index::rollouts::sessions_not_counted;
use crate::index::{
    ReadErrorLine, all_quota, data_folder_state, folder_holds_numbers, folder_reads, format_health,
    index_db_path, legacy_sessions, oldest_day_ms, otel_last_event_ms,
    unresolved_protected_sessions,
};
use crate::model::FormatHealth;
use crate::quota::QuotaWindow;
use crate::source::folders::{FolderAgent, ListedFolder};

pub const REPORT_ISSUE_URL: &str = "https://github.com/pbtkhoa/lumeter/issues/new";

#[derive(Debug, Clone, PartialEq)]
pub struct SourceFolder {
    pub agent: String,
    pub path: PathBuf,
    pub off: bool,
    pub gone: bool,
    pub blocked: bool,
    pub sessions: u64,
    pub last_read_ms: Option<i64>,
    pub read_errors_total: u64,
    pub read_errors: Vec<ReadErrorLine>,
    pub sessions_not_counted: u64,
    pub quota_fetched_at_ms: Option<i64>,
    pub quota_windows: Vec<QuotaWindow>,
    pub otel_last_event_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryInfo {
    pub index_path: Option<PathBuf>,
    pub index_size_bytes: u64,
    pub oldest_day_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourcesSnapshot {
    pub folders: Vec<SourceFolder>,
    pub changed_formats: Vec<FormatHealth>,
    pub unresolved_protected_sessions: u64,
    pub legacy_sessions: u64,
    pub history: HistoryInfo,
}

impl SourceFolder {
    #[must_use]
    pub fn needs_attention(&self) -> bool {
        folder_needs_attention(self.read_errors_total, self.off, self.gone, self.blocked)
    }

    #[must_use]
    pub fn dimmed(&self) -> bool {
        self.off || self.blocked
    }
}

impl SourcesSnapshot {
    #[must_use]
    pub fn emptied_folders(listed: &[ListedFolder], snapshot: &Self) -> Vec<PathBuf> {
        listed
            .iter()
            .filter(|folder| {
                folder.gone && !snapshot.folders.iter().any(|row| row.path == folder.path)
            })
            .map(|folder| folder.path.clone())
            .collect()
    }

    #[must_use]
    pub fn notices(&self) -> usize {
        let flagged_folders = self
            .folders
            .iter()
            .filter(|folder| folder.needs_attention())
            .count();
        count_notices(
            flagged_folders,
            self.changed_formats.len(),
            self.legacy_sessions,
        )
    }

    #[must_use]
    pub fn last_folder_of(&self, agent: &str) -> Option<usize> {
        self.folders
            .iter()
            .rposition(|folder| folder.agent == agent)
    }
}

fn gone_and_empty(conn: &Connection, folder: &ListedFolder) -> Result<bool> {
    Ok(folder.gone && !folder_holds_numbers(conn, &folder.path.to_string_lossy())?)
}

fn folder_needs_attention(read_errors_total: u64, off: bool, gone: bool, blocked: bool) -> bool {
    read_errors_total > 0 || (!off && (gone || blocked))
}

fn count_notices(flagged_folders: usize, changed_formats: usize, legacy_sessions: u64) -> usize {
    flagged_folders + changed_formats + usize::from(legacy_sessions > 0)
}

#[must_use]
pub fn folders_on(claude_dirs: &[PathBuf]) -> Vec<ListedFolder> {
    claude_dirs
        .iter()
        .map(|path| ListedFolder {
            agent: FolderAgent::detect(path),
            path: path.clone(),
            off: false,
            gone: false,
            blocked: false,
        })
        .collect()
}

pub fn query_sources_snapshot(
    conn: &Connection,
    listed: &[ListedFolder],
) -> Result<SourcesSnapshot> {
    let mut quotas = all_quota(conn)?;
    let mut folders = Vec::with_capacity(listed.len());
    for folder in listed {
        let key = folder.path.to_string_lossy();
        if gone_and_empty(conn, folder)? {
            continue;
        }
        let state = data_folder_state(conn, &key)?;
        let sessions_not_counted = if folder.agent == FolderAgent::Codex {
            sessions_not_counted(conn, &key)?
        } else {
            0
        };
        let quota_windows = quotas.remove(key.as_ref()).unwrap_or_default();
        let quota_fetched_at_ms = quota_windows.iter().map(|w| w.fetched_at_ms).max();
        folders.push(SourceFolder {
            agent: folder.agent.name().to_string(),
            path: folder.path.clone(),
            off: folder.off,
            gone: folder.gone,
            blocked: folder.blocked,
            sessions: state.sessions,
            last_read_ms: state.last_read_ms,
            read_errors_total: state.read_errors_total,
            read_errors: state.read_errors,
            sessions_not_counted,
            quota_fetched_at_ms,
            quota_windows,
            otel_last_event_ms: otel_last_event_ms(conn, &key)?,
        });
    }
    let history = query_history_info(conn)?;
    Ok(SourcesSnapshot {
        folders,
        changed_formats: changed_formats(conn)?,
        unresolved_protected_sessions: unresolved_protected_sessions(conn)?,
        legacy_sessions: legacy_sessions(conn)?,
        history,
    })
}

fn changed_formats(conn: &Connection) -> Result<Vec<FormatHealth>> {
    Ok(format_health(conn)?
        .into_iter()
        .filter(FormatHealth::may_have_changed)
        .collect())
}

fn query_history_info(conn: &Connection) -> Result<HistoryInfo> {
    let index_path = index_db_path(conn);
    let index_size_bytes = index_path.as_deref().map_or(0, index_file_size_bytes);
    let oldest_day_ms = oldest_day_ms(conn)?;
    Ok(HistoryInfo {
        index_path,
        index_size_bytes,
        oldest_day_ms,
    })
}

fn index_file_size_bytes(db_path: &Path) -> u64 {
    let main_len = std::fs::metadata(db_path).map_or(0, |m| m.len());
    let mut wal_name = db_path.as_os_str().to_os_string();
    wal_name.push("-wal");
    let wal_len = std::fs::metadata(Path::new(&wal_name)).map_or(0, |m| m.len());
    main_len.saturating_add(wal_len)
}

pub fn sources_notice_count(
    conn: &Connection,
    listed: &[ListedFolder],
    legacy_sessions: u64,
) -> Result<usize> {
    let mut flagged_folders = 0;
    for folder in listed {
        let key = folder.path.to_string_lossy();
        let read_errors_total = folder_reads(conn, &key)?.read_errors_total;
        if folder_needs_attention(read_errors_total, folder.off, folder.gone, folder.blocked)
            && !gone_and_empty(conn, folder)?
        {
            flagged_folders += 1;
        }
    }
    Ok(count_notices(
        flagged_folders,
        changed_formats(conn)?.len(),
        legacy_sessions,
    ))
}

#[must_use]
pub fn format_report_url(health: &FormatHealth, lumeter_version: &str, os: &str) -> String {
    let title = format!(
        "Format may have changed in {} {}",
        health.agent, health.version
    );
    let body = format!(
        "Agent: {}\nVersion: {}\nSessions with Turns: {}\nSessions with Turns but no Usage: {}\nMalformed lines: {}\nLumeter: {}\nOS: {}\n",
        health.agent,
        health.version,
        health.sessions_with_turns,
        health.sessions_without_usage,
        health.malformed_lines,
        lumeter_version,
        os,
    );
    format!(
        "{REPORT_ISSUE_URL}?title={}&body={}",
        percent_encode(&title),
        percent_encode(&body)
    )
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 3);
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[must_use]
pub fn tilde_path(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home
        && let Ok(rest) = path.strip_prefix(home)
    {
        if rest.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rest.to_string_lossy());
    }
    path.to_string_lossy().into_owned()
}
