mod aggregates;
mod background;
mod chunk;
pub(crate) mod day_rollup;
mod fork;
mod history;
pub mod journal;
pub mod migration;
pub mod quota;
pub mod rollouts;
mod sources;
mod turn_span;
mod turn_tokens;

use crate::model::{Agent, FileCursor, FormatHealth, Usage};
use crate::price::PriceTable;
use crate::query::epoch_ms_to_utc_date;
use crate::source::folders::FolderAgent;
use anyhow::{Context, Result};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

pub use background::{BackgroundRuns, SessionProject};
pub use chunk::{ChunkWrite, CursorCheck, SKIPPED_AFTER_CRASHES, ScanSkip, SessionRebuild};
pub use fork::SessionOrigin;
pub use history::{HistoryCut, oldest_day_ms};
use journal::TextIds;
pub use migration::{CURRENT_SCHEMA_VERSION, IndexError, NEWER_INDEX_MESSAGE};
pub use quota::{all_quota, folder_quota};
pub use sources::{
    DataFolderState, FolderReads, READ_ERRORS_KEPT, ReadErrorLine, SessionFormat, UNKNOWN_VERSION,
    data_folder_state, folder_holds_numbers, folder_reads, format_health, known_data_folders,
    legacy_sessions, otel_last_event_ms, unresolved_protected_sessions,
};
pub use turn_span::TurnSpan;
use turn_tokens::{TokenRow, TurnTokens};

pub const CURRENT_READER_VERSION: u32 = 7;
pub const LONG_CONTEXT_READER_VERSION: u32 = 2;
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const STATEMENT_CACHE: usize = 64;

pub struct Index {
    conn: Connection,
    recovered_bad_path: Option<PathBuf>,
    in_batch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRead {
    pub known_folders: Vec<(FolderAgent, PathBuf)>,
    pub recovered_bad_path: Option<PathBuf>,
}

impl LaunchRead {
    fn of(index: Index) -> Result<Self> {
        Ok(Self {
            known_folders: index.known_folders()?,
            recovered_bad_path: index.recovered_bad_path,
        })
    }
}

pub(crate) fn keep_statement_journals_in_memory() -> Result<()> {
    let code =
        unsafe { rusqlite::ffi::sqlite3_config(rusqlite::ffi::SQLITE_CONFIG_STMTJRNL_SPILL, -1) };
    anyhow::ensure!(
        code == rusqlite::ffi::SQLITE_OK,
        "SQLite refused the statement journal setting with code {code}"
    );
    Ok(())
}

pub(crate) enum WriteTx<'c> {
    Alone(Transaction<'c>),
    InBatch(&'c Connection),
}

impl std::ops::Deref for WriteTx<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match self {
            Self::Alone(tx) => tx,
            Self::InBatch(conn) => conn,
        }
    }
}

impl WriteTx<'_> {
    pub(crate) fn commit(self) -> rusqlite::Result<()> {
        match self {
            Self::Alone(tx) => tx.commit(),
            Self::InBatch(_) => Ok(()),
        }
    }

    pub(crate) fn commit_with_days(self) -> rusqlite::Result<()> {
        if let Self::Alone(tx) = &self {
            day_rollup::refresh(tx)?;
        }
        self.commit()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ModelStats {
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
}

#[derive(Debug, Clone, Default)]
pub struct IndexSummary {
    pub sessions_count: usize,
    pub turns_count: usize,
    pub requests_count: usize,
    pub projects_count: usize,
    pub protected_sessions_count: usize,
    pub legacy_sessions_count: u64,
    pub models: Vec<ModelStats>,
    pub health: Vec<FormatHealth>,
    pub error_count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct JournalEntry {
    pub message_id: String,
    pub request_id: Option<String>,
    pub session_id: String,
    pub turn_id: String,
    pub prompt_id: Option<String>,
    pub model: String,
    pub is_subagent: bool,
    pub is_long_context: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_5m: u64,
    pub cache_creation_1h: u64,
    pub timestamp: i64,
    pub block_start_utc: i64,
    pub cwd: Option<String>,
    pub project_root: Option<String>,
    pub is_protected: bool,
    pub data_folder: String,
    pub reader_version: u32,
}

#[derive(Debug, Clone)]
pub struct AggregateSlice {
    pub agent: String,
    pub session_id: String,
    pub turn_id: String,
    pub model: String,
    pub is_subagent: bool,
    pub is_long_context: bool,
    pub block_start_utc: i64,
    pub duration_ms: u64,
    pub active_duration_ms: u64,
    pub prompt_line: Option<String>,
    pub cwd: Option<String>,
    pub project_root: Option<String>,
    pub is_protected: bool,
    pub turn_start_ms: Option<i64>,
    pub data_folder: String,
    pub reader_version: u32,
}

#[derive(Clone, Copy)]
enum IntegrityMode {
    Verify,
    VerifyBeforeUpgrade,
    Fast,
}

impl Index {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_mode(path, IntegrityMode::Verify)
    }

    pub fn open_fast(path: &Path) -> Result<Self> {
        Self::open_with_mode(path, IntegrityMode::Fast)
    }

    pub fn read_at_launch(path: &Path) -> Result<LaunchRead> {
        let read =
            Self::open_with_mode(path, IntegrityMode::VerifyBeforeUpgrade).and_then(LaunchRead::of);
        match read {
            Err(err) if err.downcast_ref::<IndexError>().is_none() => {
                LaunchRead::of(Self::open(path)?)
            }
            read => read,
        }
    }

    fn open_with_mode(path: &Path, integrity: IntegrityMode) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating directory {}", parent.display()))?;
        }

        let mut recovered_bad_path = None;
        if path.exists() {
            if let Some(version) = header_user_version_without_wal(path)
                && version > CURRENT_SCHEMA_VERSION
            {
                return Err(IndexError::NewerVersion {
                    found: version,
                    supported: CURRENT_SCHEMA_VERSION,
                }
                .into());
            }
            let verify = match integrity {
                IntegrityMode::Verify => true,
                IntegrityMode::Fast | IntegrityMode::VerifyBeforeUpgrade => {
                    let version = open_read_only_checked(path)?.map(|(_conn, version)| version);
                    if let Some(found) = version
                        && found > CURRENT_SCHEMA_VERSION
                    {
                        return Err(IndexError::NewerVersion {
                            found,
                            supported: CURRENT_SCHEMA_VERSION,
                        }
                        .into());
                    }
                    matches!(integrity, IntegrityMode::VerifyBeforeUpgrade)
                        && version != Some(CURRENT_SCHEMA_VERSION)
                }
            };
            if verify {
                recovered_bad_path = inspect_existing_db(path)?;
            }
        } else {
            create_private_db_file(path)?;
        }

        let mut conn =
            Connection::open(path).with_context(|| format!("opening db at {}", path.display()))?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        migration::apply_migrations(&mut conn)?;

        Ok(Self {
            conn,
            recovered_bad_path,
            in_batch: false,
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory()?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        migration::apply_migrations(&mut conn)?;
        Ok(Self {
            conn,
            recovered_bad_path: None,
            in_batch: false,
        })
    }

    #[must_use]
    pub fn recovered_bad_path(&self) -> Option<&Path> {
        self.recovered_bad_path.as_deref()
    }

    pub fn begin_batch(&mut self) -> Result<()> {
        if !self.in_batch {
            self.conn.execute_batch("BEGIN IMMEDIATE;")?;
            self.in_batch = true;
        }
        Ok(())
    }

    pub fn commit_batch(&mut self) -> Result<()> {
        if self.in_batch {
            day_rollup::refresh(&self.conn)?;
            self.conn.execute_batch("COMMIT;")?;
            self.in_batch = false;
        }
        Ok(())
    }

    pub fn rollback_batch(&mut self) -> Result<()> {
        if self.in_batch {
            self.in_batch = false;
            self.conn.execute_batch("ROLLBACK;")?;
        }
        Ok(())
    }

    pub(crate) fn write_tx(&mut self) -> Result<WriteTx<'_>> {
        Ok(if self.in_batch {
            WriteTx::InBatch(&self.conn)
        } else {
            WriteTx::Alone(
                self.conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)?,
            )
        })
    }

    #[must_use]
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn get_cursor(&self, path: &str) -> Result<Option<FileCursor>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT path, inode, size, mtime, offset, last_timestamp, COALESCE(counted_to, offset)
             FROM file_cursor WHERE path = ?1;",
        )?;
        Ok(stmt.query_row(params![path], cursor_from_row).optional()?)
    }

    pub fn cursors_under(&self, folder: &str) -> Result<HashMap<String, FileCursor>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT path, inode, size, mtime, offset, last_timestamp, COALESCE(counted_to, offset)
             FROM file_cursor
             WHERE path >= ?1 AND (?2 IS NULL OR path < ?2) AND substr(path, 1, length(?1)) = ?1;",
        )?;
        let rows = stmt.query_map(params![folder, prefix_end(folder)], cursor_from_row)?;
        rows.map(|row| row.map(|cursor| (cursor.path.clone(), cursor)))
            .collect::<rusqlite::Result<_>>()
            .map_err(Into::into)
    }

    pub fn save_cursor(&mut self, cursor: &FileCursor) -> Result<()> {
        save_cursor_in_conn(&self.conn, cursor)
    }

    pub fn record_parsed_file(
        &mut self,
        agent: &str,
        session_id: &str,
        slices: &[AggregateSlice],
        prompt_to_turn: &HashMap<String, String>,
        entries: &[JournalEntry],
        cursor: &FileCursor,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let floor_ms = history::history_floor_in_conn(&tx)?;
        let mut touched = HashSet::new();
        for slice in slices {
            let Some(adjusted) = clamp_slice_to_floor(slice, floor_ms) else {
                continue;
            };
            upsert_turn_slice_in_tx(&tx, &adjusted)?;
            touched.insert(adjusted.turn_id);
        }
        for (pid, canonical) in prompt_to_turn {
            fork::register_prompt_turn(&tx, session_id, pid, canonical)?;
            reconcile_subagent_turns_in_tx(&tx, session_id, pid, canonical)?;
        }
        claim_requests_in_tx(&tx, entries, agent, ClaimMode::Chunk, floor_ms)?;
        if !history::session_floor_baseline(&tx, session_id)?.from_delete {
            history::add_skipped_entries(&tx, session_id, entries, floor_ms)?;
        }
        for turn_id in touched {
            sync_turn_metadata_in_tx(&tx, session_id, &turn_id)?;
        }
        save_cursor_in_conn(&tx, cursor)?;
        day_rollup::refresh(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_read_error(
        &mut self,
        data_folder: &str,
        file: &str,
        line: u64,
        kind: &str,
        created_at: i64,
    ) -> Result<()> {
        let tx = self.write_tx()?;
        sources::insert_read_errors(
            &tx,
            data_folder,
            file,
            &[(line, kind.to_string())],
            created_at,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn bump_malformed_lines(
        &mut self,
        agent: &str,
        version: &str,
        malformed_delta: u64,
    ) -> Result<()> {
        chunk::bump_malformed(&self.conn, agent, version, malformed_delta)
    }

    pub fn record_turn_slice(&mut self, slice: &AggregateSlice) -> Result<()> {
        let tx = self.conn.transaction()?;
        let floor_ms = history::history_floor_in_conn(&tx)?;
        let Some(adjusted) = clamp_slice_to_floor(slice, floor_ms) else {
            return Ok(());
        };
        upsert_turn_slice_in_tx(&tx, &adjusted)?;
        sync_turn_metadata_in_tx(&tx, &adjusted.session_id, &adjusted.turn_id)?;
        day_rollup::refresh(&tx)?;
        tx.commit()?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_background_slice(
        &mut self,
        agent: &str,
        session_id: &str,
        run_idx: usize,
        model: &str,
        block_start_utc: i64,
        usage: Usage,
        cwd: Option<&str>,
        project_root: Option<&str>,
        is_protected: bool,
        data_folder: &str,
        reader_version: u32,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let floor_ms = history::history_floor_in_conn(&tx)?;
        if floor_ms.is_some_and(|floor| block_start_utc + 900_000 <= floor) {
            return Ok(());
        }
        background::insert_slice(
            &tx,
            &background::BackgroundSlice {
                agent,
                session_id,
                run_idx,
                model,
                block_start_utc,
                usage,
                project: SessionProject {
                    cwd,
                    project_root,
                    is_protected,
                },
                data_folder,
                reader_version,
            },
        )?;
        day_rollup::refresh(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_stale_sessions_for_folder(
        &self,
        data_folder: &str,
        target_version: u32,
    ) -> Result<HashSet<String>> {
        self.get_stale_sessions_for_folder_with_version(data_folder, Some(target_version))
    }

    pub fn get_stale_sessions_for_folder_with_version(
        &self,
        data_folder: &str,
        target_version: Option<u32>,
    ) -> Result<HashSet<String>> {
        let mut out = HashSet::new();
        if let Some(version) = target_version {
            let mut stmt = self.conn.prepare(
                "SELECT DISTINCT session_id FROM turn_aggregates
                 WHERE data_folder_ref = (SELECT id FROM journal_text WHERE value = ?1)
                   AND reader_version < ?2
                 UNION
                 SELECT s.value FROM request_journal j
                 JOIN journal_text s ON s.id = j.session_ref
                 WHERE j.data_folder_ref = (SELECT id FROM journal_text WHERE value = ?1)
                   AND j.reader_version < ?2
                 UNION
                 SELECT session_id FROM session_rereads;",
            )?;
            let rows = stmt.query_map(params![data_folder, version], |r| r.get(0))?;
            for row in rows {
                out.insert(row?);
            }
        } else {
            let mut stmt = self
                .conn
                .prepare("SELECT session_id FROM session_rereads;")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            for row in rows {
                out.insert(row?);
            }
        }
        Ok(out)
    }

    pub fn has_stale_reader_version(&self, target_version: u32) -> Result<bool> {
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM turn_aggregates WHERE reader_version < ?1
                UNION ALL
                SELECT 1 FROM request_journal WHERE reader_version < ?1
            );",
            params![target_version],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    pub fn cursor_paths_under(&self, folder: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT path FROM file_cursor
             WHERE path >= ?1 AND (?2 IS NULL OR path < ?2) AND substr(path, 1, length(?1)) = ?1;",
        )?;
        let rows = stmt.query_map(params![folder, prefix_end(folder)], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn forget_gone_files(
        &mut self,
        data_folder: &str,
        gone_paths: &[String],
        gone_sessions: &[String],
    ) -> Result<usize> {
        let tx = self.conn.transaction()?;
        for path in gone_paths {
            tx.prepare_cached("DELETE FROM file_cursor WHERE path = ?1;")?
                .execute([path])?;
        }
        for session_id in gone_sessions {
            fork::forget_session(&tx, session_id)?;
        }
        let removed = journal::forget_sessions(&tx, data_folder, gone_sessions)?;
        tx.commit()?;
        Ok(removed)
    }

    pub fn sessions_to_reread(&self) -> Result<HashSet<String>> {
        Ok(fork::sessions_to_reread(&self.conn)?.into_iter().collect())
    }

    pub fn get_session_total_usage(&self, session_id: &str) -> Result<HashMap<String, Usage>> {
        let mut stmt = self.conn.prepare(
            "SELECT model,
                    SUM(input_tokens),
                    SUM(output_tokens),
                    SUM(cache_read_tokens),
                    SUM(cache_creation_5m),
                    SUM(cache_creation_1h)
             FROM turn_aggregates
             WHERE session_id = ?1
             GROUP BY model;",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Usage {
                    input_tokens: r.get::<_, u64>(1).unwrap_or(0),
                    output_tokens: r.get::<_, u64>(2).unwrap_or(0),
                    cache_read_tokens: r.get::<_, u64>(3).unwrap_or(0),
                    cache_creation_5m: r.get::<_, u64>(4).unwrap_or(0),
                    cache_creation_1h: r.get::<_, u64>(5).unwrap_or(0),
                },
            ))
        })?;
        let mut result = HashMap::new();
        for row in rows {
            let (m, u) = row?;
            result.insert(m, u);
        }
        Ok(result)
    }

    pub fn record_journal_entry(&mut self, entry: &JournalEntry, agent: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        let floor_ms = history::history_floor_in_conn(&tx)?;
        claim_requests_in_tx(
            &tx,
            std::slice::from_ref(entry),
            agent,
            ClaimMode::Chunk,
            floor_ms,
        )?;
        day_rollup::refresh(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn reconcile_subagent_turns(
        &mut self,
        session_id: &str,
        prompt_id: &str,
        canonical_turn_id: &str,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        reconcile_subagent_turns_in_tx(&tx, session_id, prompt_id, canonical_turn_id)?;
        day_rollup::refresh(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_otel_requests(
        &mut self,
        requests: &[crate::otel::OtelApiRequest],
        resolve_folder: &dyn Fn(&str) -> Option<String>,
    ) -> Result<usize> {
        if requests.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let floor_ms = history::history_floor_in_conn(&tx)?;
        let table = PriceTable::embedded();
        let mut modified = 0usize;
        let mut affected_sessions = HashSet::new();

        for req in requests {
            let folder = session_context_in_tx(&tx, &req.session_id, resolve_folder)?.data_folder;
            if sources::note_otel_receipt(&tx, &folder, req.timestamp_ms)? {
                modified += 1;
            }
            if floor_ms.is_some_and(|floor| req.timestamp_ms < floor) {
                continue;
            }
            if record_single_otel_request(&tx, req, table, resolve_folder)? {
                modified += 1;
                affected_sessions.insert(req.session_id.clone());
            }
        }
        for session_id in affected_sessions {
            background::recompute_session(&tx, &session_id, &[], floor_ms)?;
        }
        if modified > 0 {
            day_rollup::refresh(&tx)?;
        }
        tx.commit()?;
        Ok(modified)
    }

    pub fn get_summary(&self) -> Result<IndexSummary> {
        let sessions_count: usize = self
            .conn
            .prepare_cached("SELECT COUNT(DISTINCT session_id) FROM turn_aggregates;")?
            .query_row([], |r| r.get(0))?;

        let turns_count: usize = self.conn.prepare_cached(
            "SELECT COUNT(DISTINCT turn_id) FROM turn_aggregates WHERE turn_id NOT LIKE '%:background:%';")?.query_row(
            [],
            |r| r.get(0),
        )?;

        let requests_count: usize = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM request_journal;")?
            .query_row([], |r| r.get(0))?;

        let projects_count: usize = self.conn.prepare_cached(
            "SELECT COUNT(DISTINCT project_root) FROM turn_aggregates WHERE project_root IS NOT NULL AND project_root != '';")?.query_row(
            [],
            |r| r.get(0),
        )?;

        let protected_sessions_count: usize = self
            .conn
            .prepare_cached(
                "SELECT COUNT(DISTINCT session_id) FROM turn_aggregates WHERE is_protected = 1;",
            )?
            .query_row([], |r| r.get(0))?;

        let legacy_sessions_count = legacy_sessions(&self.conn)?;

        let mut stmt = self.conn.prepare(
            "SELECT model,
                    SUM(input_tokens),
                    SUM(output_tokens),
                    SUM(cache_read_tokens),
                    SUM(cache_creation_5m + cache_creation_1h)
             FROM turn_aggregates
             GROUP BY model
             ORDER BY model ASC;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ModelStats {
                model: r.get(0)?,
                input_tokens: r.get(1)?,
                output_tokens: r.get(2)?,
                cache_read_tokens: r.get(3)?,
                cache_creation_tokens: r.get(4)?,
            })
        })?;

        let mut models = Vec::new();
        for row in rows {
            models.push(row?);
        }

        let health = sources::format_health(&self.conn)?;

        let error_count: usize = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM read_errors;")?
            .query_row([], |r| r.get(0))?;

        Ok(IndexSummary {
            sessions_count,
            turns_count,
            requests_count,
            projects_count,
            protected_sessions_count,
            legacy_sessions_count,
            models,
            health,
            error_count,
        })
    }
}

struct ExistingJournalRow {
    message_id: String,
    session_id: String,
    usage: Usage,
    is_long_context: bool,
    turn_id: String,
    model: String,
    is_subagent: bool,
    block_start_utc: i64,
}

struct JournalAggRow {
    turn_id: String,
    model: String,
    is_subagent: bool,
    is_long_context: bool,
    block_start_utc: i64,
    usage: Usage,
    cwd: Option<String>,
    project_root: Option<String>,
    is_protected: bool,
    reader_version: u32,
}

impl JournalEntry {
    fn usage(&self) -> Usage {
        Usage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_creation_5m: self.cache_creation_5m,
            cache_creation_1h: self.cache_creation_1h,
        }
    }
}

struct PlaceholderAggRow {
    model: String,
    is_subagent: i32,
    is_long_context: i32,
    block_start_utc: i64,
    usage: Usage,
    duration_ms: u64,
    active_duration_ms: u64,
    cwd: Option<String>,
    project_root: Option<String>,
    is_protected: i32,
    turn_start_ms: Option<i64>,
    data_folder_ref: i64,
    reader_version: u32,
}

#[derive(Default)]
struct TurnMeta {
    prompt_line: Option<String>,
    cwd: Option<String>,
    project_root: Option<String>,
    is_protected: i32,
    turn_start_ms: Option<i64>,
}

fn existing_journal_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ExistingJournalRow> {
    Ok(ExistingJournalRow {
        usage: Usage {
            input_tokens: r.get(0)?,
            output_tokens: r.get(1)?,
            cache_read_tokens: r.get(2)?,
            cache_creation_5m: r.get(3)?,
            cache_creation_1h: r.get(4)?,
        },
        is_long_context: r.get::<_, i64>(5)? != 0,
        turn_id: r.get(6)?,
        model: r.get(7)?,
        is_subagent: r.get::<_, i64>(8)? != 0,
        block_start_utc: r.get(9)?,
        session_id: r.get(10)?,
        message_id: r.get(11)?,
    })
}

fn query_existing_journal_conn(
    conn: &Connection,
    message_id: &str,
) -> Result<Option<ExistingJournalRow>> {
    match conn
        .prepare_cached(
            "SELECT j.input_tokens, j.output_tokens, j.cache_read_tokens, j.cache_creation_5m,
                j.cache_creation_1h, j.is_long_context, t.value, m.value, j.is_subagent,
                j.block_start_utc, s.value, j.message_id
         FROM request_journal j
         JOIN journal_text t ON t.id = j.turn_ref
         JOIN journal_text m ON m.id = j.model_ref
         JOIN journal_text s ON s.id = j.session_ref
         WHERE j.message_id = ?1;",
        )?
        .query_row(params![message_id], existing_journal_from_row)
    {
        Ok(row) => Ok(Some(row)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn query_existing_journal_by_request_id(
    conn: &Connection,
    request_id: &str,
) -> Result<Option<ExistingJournalRow>> {
    match conn
        .prepare_cached(&format!(
            "SELECT j.input_tokens, j.output_tokens, j.cache_read_tokens, j.cache_creation_5m,
                j.cache_creation_1h, j.is_long_context, t.value, m.value, j.is_subagent,
                j.block_start_utc, s.value, j.message_id
         FROM request_journal j
         JOIN journal_text t ON t.id = j.turn_ref
         JOIN journal_text m ON m.id = j.model_ref
         JOIN journal_text s ON s.id = j.session_ref
         WHERE j.message_id = (SELECT MIN(j.message_id) FROM request_journal j WHERE {});",
            journal::REQUEST_ID_IS_1
        ))?
        .query_row(params![request_id], existing_journal_from_row)
    {
        Ok(row) => Ok(Some(row)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn find_existing_journal(
    conn: &Connection,
    message_id: &str,
    request_id: Option<&str>,
) -> Result<Option<ExistingJournalRow>> {
    if let Some(found) = query_existing_journal_conn(conn, message_id)? {
        return Ok(Some(found));
    }
    if let Some(rid) = request_id {
        return query_existing_journal_by_request_id(conn, rid);
    }
    Ok(None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClaimMode {
    Chunk,
    Rebuild,
}

struct RequestWriter<'c> {
    tx: &'c Connection,
    texts: TextIds,
    tokens: TurnTokens<'c>,
}

impl<'c> RequestWriter<'c> {
    fn new(tx: &'c Connection) -> Self {
        Self {
            tx,
            texts: TextIds::default(),
            tokens: TurnTokens::new(tx),
        }
    }

    fn insert(&mut self, entry: &JournalEntry, agent: &str) -> Result<bool> {
        let is_new = journal::insert_row_with(self.tx, &mut self.texts, entry)?;
        if is_new {
            self.tokens.add(&TokenRow::from_entry(entry, agent))?;
        }
        Ok(is_new)
    }

    fn insert_unless_known(
        &mut self,
        entry: &JournalEntry,
        agent: &str,
    ) -> Result<Option<ExistingJournalRow>> {
        let same_request = match entry.request_id.as_deref() {
            Some(request_id) => query_existing_journal_by_request_id(self.tx, request_id)?,
            None => None,
        };
        match same_request {
            None if self.insert(entry, agent)? => Ok(None),
            Some(old) if old.message_id == entry.message_id => Ok(Some(old)),
            same_request => {
                let same_message = query_existing_journal_conn(self.tx, &entry.message_id)?;
                Ok(same_message.or(same_request))
            }
        }
    }

    fn overwrite(&mut self, old_message_id: &str, entry: &JournalEntry) -> Result<()> {
        journal::overwrite_row_for_id(self.tx, &mut self.texts, old_message_id, entry)?;
        Ok(())
    }

    fn replace(
        &mut self,
        old: &ExistingJournalRow,
        entry: &JournalEntry,
        agent: &str,
    ) -> Result<()> {
        self.tokens.write()?;
        remove_old_tokens_in_tx(self.tx, old)?;
        self.overwrite(&old.message_id, entry)?;
        self.tokens.add(&TokenRow::from_entry(entry, agent))
    }

    fn claim(
        &mut self,
        entry: &JournalEntry,
        agent: &str,
        mode: ClaimMode,
        floor_ms: Option<i64>,
    ) -> Result<()> {
        let tx = self.tx;
        if floor_ms.is_some_and(|floor| entry.timestamp < floor) {
            return Ok(());
        }
        let Some(old) = self.insert_unless_known(entry, agent)? else {
            return Ok(());
        };
        let replaced_otel =
            old.message_id != entry.message_id && old.message_id.starts_with("otel:");
        if old.session_id == entry.session_id {
            let mode = if mode == ClaimMode::Rebuild
                && belongs_to_another_folder(tx, &old.message_id, &entry.data_folder)?
            {
                ClaimMode::Chunk
            } else {
                mode
            };
            if replaced_otel && entry.output_tokens >= old.usage.output_tokens {
                match mode {
                    ClaimMode::Chunk => self.replace(&old, entry, agent)?,
                    ClaimMode::Rebuild => {
                        self.overwrite(&old.message_id, entry)?;
                    }
                }
                return Ok(());
            }
            match mode {
                ClaimMode::Chunk if entry.output_tokens > old.usage.output_tokens => {
                    self.replace(&old, entry, agent)?;
                }
                ClaimMode::Rebuild if entry.output_tokens >= old.usage.output_tokens => {
                    self.overwrite(&old.message_id, entry)?;
                }
                ClaimMode::Chunk | ClaimMode::Rebuild => {}
            }
            return Ok(());
        }
        if takes_request(tx, entry, &old)? {
            self.replace(&old, entry, agent)?;
            fork::mark_reread(tx, &old.session_id)?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.tokens.write()
    }
}

pub(super) fn claim_requests_in_tx(
    tx: &Connection,
    entries: &[JournalEntry],
    agent: &str,
    mode: ClaimMode,
    floor_ms: Option<i64>,
) -> Result<()> {
    let mut writer = RequestWriter::new(tx);
    for entry in entries {
        writer.claim(entry, agent, mode, floor_ms)?;
    }
    writer.finish()
}

fn belongs_to_another_folder(
    conn: &Connection,
    message_id: &str,
    data_folder: &str,
) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT f.value NOT IN ('', ?2)
             FROM request_journal j
             JOIN journal_text f ON f.id = j.data_folder_ref
             WHERE j.message_id = ?1;",
        )?
        .query_row(params![message_id, data_folder], |r| r.get(0))?)
}

fn takes_request(
    conn: &Connection,
    entry: &JournalEntry,
    old: &ExistingJournalRow,
) -> Result<bool> {
    Ok(entry.output_tokens > old.usage.output_tokens
        || (entry.output_tokens == old.usage.output_tokens
            && fork::started_first(conn, &entry.session_id, &old.session_id)?))
}

fn owns_request(conn: &Connection, entry: &JournalEntry) -> Result<bool> {
    Ok(
        match query_existing_journal_conn(conn, &entry.message_id)? {
            None => true,
            Some(old) if old.session_id == entry.session_id => true,
            Some(old) => takes_request(conn, entry, &old)?,
        },
    )
}

fn remove_old_tokens_in_tx(tx: &Connection, old: &ExistingJournalRow) -> Result<()> {
    tx.prepare_cached(
        "UPDATE turn_aggregates SET
            input_tokens = MAX(0, input_tokens - ?1),
            output_tokens = MAX(0, output_tokens - ?2),
            cache_read_tokens = MAX(0, cache_read_tokens - ?3),
            cache_creation_5m = MAX(0, cache_creation_5m - ?4),
            cache_creation_1h = MAX(0, cache_creation_1h - ?5)
         WHERE turn_id = ?6 AND model = ?7 AND is_subagent = ?8
           AND is_long_context = ?9 AND block_start_utc = ?10;",
    )?
    .execute(params![
        old.usage.input_tokens,
        old.usage.output_tokens,
        old.usage.cache_read_tokens,
        old.usage.cache_creation_5m,
        old.usage.cache_creation_1h,
        old.turn_id,
        old.model,
        i32::from(old.is_subagent),
        i32::from(old.is_long_context),
        old.block_start_utc,
    ])?;
    tx.prepare_cached(
        "DELETE FROM turn_aggregates
         WHERE turn_id = ?1 AND model = ?2 AND is_subagent = ?3
           AND is_long_context = ?4 AND block_start_utc = ?5
           AND input_tokens = 0 AND output_tokens = 0 AND cache_read_tokens = 0
           AND cache_creation_5m = 0 AND cache_creation_1h = 0
           AND duration_ms = 0 AND active_duration_ms = 0;",
    )?
    .execute(params![
        old.turn_id,
        old.model,
        i32::from(old.is_subagent),
        i32::from(old.is_long_context),
        old.block_start_utc,
    ])?;
    Ok(())
}

struct SessionContext {
    data_folder: String,
    cwd: Option<String>,
    project_root: Option<String>,
    is_protected: bool,
}

fn session_context_in_tx(
    tx: &Connection,
    session_id: &str,
    resolve_folder: &dyn Fn(&str) -> Option<String>,
) -> Result<SessionContext> {
    let from_turns: Option<(String, Option<String>, Option<String>, i32)> = tx
        .prepare_cached(
            "SELECT f.value, a.cwd, a.project_root, a.is_protected
             FROM turn_aggregates a
             JOIN journal_text f ON f.id = a.data_folder_ref
             WHERE a.session_id = ?1 AND a.turn_id NOT LIKE '%:background:%'
             ORDER BY (f.value != '') DESC, (a.project_root IS NOT NULL) DESC
             LIMIT 1;",
        )?
        .query_row([session_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    if let Some((stored_folder, cwd, project_root, is_protected)) = from_turns {
        let data_folder = if stored_folder.is_empty() {
            resolve_folder(session_id).unwrap_or_default()
        } else {
            stored_folder
        };
        return Ok(SessionContext {
            data_folder,
            cwd,
            project_root,
            is_protected: is_protected != 0,
        });
    }
    let from_journal: Option<String> = tx
        .prepare_cached(
            "SELECT f.value FROM request_journal j
             JOIN journal_text s ON s.id = j.session_ref
             JOIN journal_text f ON f.id = j.data_folder_ref
             WHERE s.value = ?1 AND f.value != ''
             LIMIT 1;",
        )?
        .query_row([session_id], |r| r.get(0))
        .optional()?;
    Ok(SessionContext {
        data_folder: from_journal
            .or_else(|| resolve_folder(session_id))
            .unwrap_or_default(),
        cwd: None,
        project_root: None,
        is_protected: false,
    })
}

pub(super) fn bind_empty_session_folder(
    tx: &Connection,
    session_id: &str,
    data_folder: &str,
) -> Result<()> {
    if data_folder.is_empty() {
        return Ok(());
    }
    let empty_ref: Option<i64> = tx
        .prepare_cached("SELECT id FROM journal_text WHERE value = '';")?
        .query_row([], |r| r.get(0))
        .optional()?;
    if let Some(empty_id) = empty_ref {
        let folder_ref = journal::text_id(tx, data_folder)?;
        tx.prepare_cached(
            "UPDATE turn_aggregates SET data_folder_ref = ?1
             WHERE session_id = ?2 AND data_folder_ref = ?3;",
        )?
        .execute(params![folder_ref, session_id, empty_id])?;
        tx.prepare_cached(
            "UPDATE request_journal SET data_folder_ref = ?1
             WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?2)
               AND data_folder_ref = ?3;",
        )?
        .execute(params![folder_ref, session_id, empty_id])?;
    }
    Ok(())
}

fn otel_message_id(req: &crate::otel::OtelApiRequest) -> String {
    match req.request_id.as_deref() {
        Some(rid) => format!("otel:{rid}"),
        None => format!(
            "otel:{}:{}:{}:{}:{}",
            req.session_id, req.timestamp_ms, req.model, req.input_tokens, req.output_tokens
        ),
    }
}

struct OtelEntryIds {
    message_id: String,
    session_id: String,
    turn_id: String,
    is_subagent: bool,
}

fn otel_journal_entry(
    req: &crate::otel::OtelApiRequest,
    ids: OtelEntryIds,
    session: SessionContext,
    table: &PriceTable,
) -> JournalEntry {
    let usage = req.usage();
    JournalEntry {
        message_id: ids.message_id,
        request_id: req.request_id.clone(),
        session_id: ids.session_id,
        turn_id: ids.turn_id,
        prompt_id: req.prompt_id.clone(),
        model: req.model.clone(),
        is_subagent: ids.is_subagent,
        is_long_context: table.is_long_context(
            &req.model,
            &epoch_ms_to_utc_date(req.timestamp_ms),
            &usage,
        ),
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_creation_5m: usage.cache_creation_5m,
        cache_creation_1h: usage.cache_creation_1h,
        timestamp: req.timestamp_ms,
        block_start_utc: (req.timestamp_ms / 900_000) * 900_000,
        cwd: session.cwd,
        project_root: session.project_root,
        is_protected: session.is_protected,
        data_folder: session.data_folder,
        reader_version: CURRENT_READER_VERSION,
    }
}

fn record_single_otel_request(
    tx: &Connection,
    req: &crate::otel::OtelApiRequest,
    table: &PriceTable,
    resolve_folder: &dyn Fn(&str) -> Option<String>,
) -> Result<bool> {
    let agent = Agent::ClaudeCode.as_str();
    let message_id = otel_message_id(req);
    if let Some(old) = find_existing_journal(tx, &message_id, req.request_id.as_deref())? {
        if req.output_tokens <= old.usage.output_tokens {
            return Ok(false);
        }
        let session = session_context_in_tx(tx, &old.session_id, resolve_folder)?;
        let ids = OtelEntryIds {
            message_id: old.message_id.clone(),
            session_id: old.session_id.clone(),
            turn_id: old.turn_id.clone(),
            is_subagent: old.is_subagent,
        };
        let upgraded = otel_journal_entry(req, ids, session, table);
        let mut writer = RequestWriter::new(tx);
        writer.replace(&old, &upgraded, agent)?;
        writer.finish()?;
        return Ok(true);
    }

    let session = session_context_in_tx(tx, &req.session_id, resolve_folder)?;
    let turn_id = if let Some(pid) = req.prompt_id.as_deref() {
        fork::resolve_prompt_turn(tx, &req.session_id, pid)?
            .unwrap_or_else(|| format!("{}:p:{pid}", req.session_id))
    } else {
        format!("{}:background:otel", req.session_id)
    };
    let ids = OtelEntryIds {
        message_id,
        session_id: req.session_id.clone(),
        turn_id: turn_id.clone(),
        is_subagent: req.is_subagent,
    };
    let entry = otel_journal_entry(req, ids, session, table);
    let mut writer = RequestWriter::new(tx);
    writer.insert(&entry, agent)?;
    writer.finish()?;
    sync_turn_metadata_in_tx(tx, &req.session_id, &turn_id)?;
    Ok(true)
}

pub(super) fn clamp_slice_to_floor(
    slice: &AggregateSlice,
    floor_ms: Option<i64>,
) -> Option<AggregateSlice> {
    let Some(floor) = floor_ms else {
        return Some(slice.clone());
    };
    if slice.block_start_utc < floor {
        return None;
    }
    let mut adjusted = slice.clone();
    if adjusted.turn_start_ms.is_some_and(|start| start < floor) {
        adjusted.turn_start_ms = Some(floor);
    }
    Some(adjusted)
}

fn create_private_db_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("creating db file with 0600 mode at {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::File::create(path)
            .with_context(|| format!("creating db file at {}", path.display()))?;
    }
    Ok(())
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn has_non_empty_wal(path: &Path) -> bool {
    std::fs::metadata(sidecar_path(path, "-wal")).is_ok_and(|meta| meta.len() > 0)
}

fn header_user_version_without_wal(path: &Path) -> Option<u32> {
    if has_non_empty_wal(path) {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 64];
    file.read_exact(&mut header).ok()?;
    if &header[..16] != b"SQLite format 3\0" {
        return None;
    }
    Some(u32::from_be_bytes([
        header[60], header[61], header[62], header[63],
    ]))
}

fn is_corruption_error(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt,
                ..
            },
            _
        )
    )
}

fn open_read_only_checked(path: &Path) -> Result<Option<(Connection, u32)>> {
    let conn = match Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(conn) => conn,
        Err(err) if is_corruption_error(&err) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let _ = conn.busy_timeout(BUSY_TIMEOUT);
    match conn.query_row("PRAGMA user_version;", [], |r| r.get::<_, u32>(0)) {
        Ok(version) => Ok(Some((conn, version))),
        Err(err) if is_corruption_error(&err) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn check_integrity(path: &Path) -> Result<bool> {
    let Some((conn, version)) = open_read_only_checked(path)? else {
        return Ok(false);
    };
    if version > CURRENT_SCHEMA_VERSION {
        return Err(IndexError::NewerVersion {
            found: version,
            supported: CURRENT_SCHEMA_VERSION,
        }
        .into());
    }
    let mut stmt = match conn.prepare("PRAGMA integrity_check(1);") {
        Ok(stmt) => stmt,
        Err(err) if is_corruption_error(&err) => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    let mut rows = match stmt.query([]) {
        Ok(rows) => rows,
        Err(err) if is_corruption_error(&err) => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    match rows.next() {
        Ok(Some(row)) => Ok(row.get::<_, String>(0).is_ok_and(|msg| msg == "ok")),
        Ok(None) => Ok(false),
        Err(err) if is_corruption_error(&err) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn inspect_existing_db(path: &Path) -> Result<Option<PathBuf>> {
    if check_integrity(path)? {
        return Ok(None);
    }
    let bad = sidecar_path(path, ".bad");
    std::fs::rename(path, &bad)
        .with_context(|| format!("renaming corrupt index to {}", bad.display()))?;
    let _ = std::fs::remove_file(sidecar_path(path, "-wal"));
    let _ = std::fs::remove_file(sidecar_path(path, "-shm"));
    create_private_db_file(path)?;
    Ok(Some(bad))
}

#[must_use]
pub fn index_db_path(conn: &Connection) -> Option<PathBuf> {
    conn.query_row("PRAGMA database_list;", [], |row| row.get::<_, String>(2))
        .ok()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

pub(super) fn turn_slices_in_tx(
    tx: &Connection,
    turn: &TurnSpan,
    pending: &[JournalEntry],
    floor_ms: Option<i64>,
) -> Result<Vec<AggregateSlice>> {
    let Some(turn) = turn.above_floor(floor_ms) else {
        return Ok(Vec::new());
    };
    let Some(prompt_id) = &turn.prompt_id else {
        return Ok(turn.slices());
    };
    fork::register_prompt(tx, &turn.session_id, prompt_id)?;
    if !fork::prompt_started_elsewhere(tx, &turn.session_id, prompt_id)? {
        return Ok(turn.slices());
    }
    let placeholder = format!("{}:p:{prompt_id}", turn.session_id);
    let mut first_own: Option<i64> = tx
        .prepare_cached(
            "SELECT MIN(timestamp) FROM request_journal
             WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?1)
               AND turn_ref IN (SELECT id FROM journal_text WHERE value IN (?2, ?3));",
        )?
        .query_row(params![turn.session_id, turn.turn_id, placeholder], |r| {
            r.get(0)
        })?;
    for entry in pending {
        if floor_ms.is_some_and(|floor| entry.timestamp < floor) {
            continue;
        }
        if (entry.turn_id == turn.turn_id || entry.turn_id == placeholder)
            && first_own.is_none_or(|t| entry.timestamp < t)
            && owns_request(tx, entry)?
        {
            first_own = Some(entry.timestamp);
        }
    }
    let first_line = turn.timestamps.iter().copied().min();
    Ok(first_own.map_or_else(Vec::new, |from| {
        turn.slices_from(Some(first_line.map_or(from, |line| from.max(line))))
    }))
}

fn refresh_stale_journal_rows(
    tx: &Connection,
    session_id: &str,
    data_folder: &str,
    table: &PriceTable,
    target_version: u32,
) -> Result<()> {
    let rows: Vec<(String, String, i64, Usage)> = {
        let mut stmt = tx.prepare(
            "SELECT j.message_id, m.value, j.timestamp, j.input_tokens, j.output_tokens,
                    j.cache_read_tokens, j.cache_creation_5m, j.cache_creation_1h
             FROM request_journal j
             JOIN journal_text m ON m.id = j.model_ref
             WHERE j.session_ref = (SELECT id FROM journal_text WHERE value = ?1)
               AND j.data_folder_ref = (SELECT id FROM journal_text WHERE value = ?2)
               AND j.reader_version < ?3;",
        )?;
        let mapped = stmt.query_map(params![session_id, data_folder, target_version], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                Usage {
                    input_tokens: r.get(3)?,
                    output_tokens: r.get(4)?,
                    cache_read_tokens: r.get(5)?,
                    cache_creation_5m: r.get(6)?,
                    cache_creation_1h: r.get(7)?,
                },
            ))
        })?;
        mapped.collect::<std::result::Result<Vec<_>, _>>()?
    };

    for (msg_id, model, ts, usage) in rows {
        let dt = epoch_ms_to_utc_date(ts);
        let is_long = table.is_long_context(&model, &dt, &usage);
        tx.prepare_cached(
            "UPDATE request_journal
             SET is_long_context = ?1, reader_version = ?2
             WHERE message_id = ?3;",
        )?
        .execute(params![i32::from(is_long), target_version, msg_id])?;
    }
    Ok(())
}

fn load_session_journal_aggs(
    tx: &Connection,
    session_id: &str,
    data_folder: &str,
) -> Result<Vec<JournalAggRow>> {
    let mut stmt = tx.prepare(
        "SELECT t.value, m.value, j.is_subagent, j.is_long_context, j.block_start_utc,
                SUM(j.input_tokens), SUM(j.output_tokens), SUM(j.cache_read_tokens),
                SUM(j.cache_creation_5m), SUM(j.cache_creation_1h), MAX(c.value),
                MAX(j.reader_version), MAX(r.value), MAX(j.is_protected)
         FROM request_journal j
         JOIN journal_text t ON t.id = j.turn_ref
         JOIN journal_text m ON m.id = j.model_ref
         LEFT JOIN journal_text c ON c.id = j.cwd_ref
         LEFT JOIN journal_text r ON r.id = j.project_root_ref
         WHERE j.session_ref = (SELECT id FROM journal_text WHERE value = ?1)
           AND j.data_folder_ref = (SELECT id FROM journal_text WHERE value = ?2)
         GROUP BY j.turn_ref, j.model_ref, j.is_subagent, j.is_long_context, j.block_start_utc;",
    )?;
    let mapped = stmt.query_map(params![session_id, data_folder], |r| {
        Ok(JournalAggRow {
            turn_id: r.get(0)?,
            model: r.get(1)?,
            is_subagent: r.get::<_, i64>(2)? != 0,
            is_long_context: r.get::<_, i64>(3)? != 0,
            block_start_utc: r.get(4)?,
            usage: Usage {
                input_tokens: r.get(5)?,
                output_tokens: r.get(6)?,
                cache_read_tokens: r.get(7)?,
                cache_creation_5m: r.get(8)?,
                cache_creation_1h: r.get(9)?,
            },
            cwd: r.get(10)?,
            reader_version: r.get(11)?,
            project_root: r.get(12)?,
            is_protected: r.get::<_, i64>(13)? != 0,
        })
    })?;
    Ok(mapped.collect::<std::result::Result<Vec<_>, _>>()?)
}

fn load_placeholder_aggregates(
    tx: &Connection,
    session_id: &str,
    placeholder_turn_id: &str,
) -> Result<Vec<PlaceholderAggRow>> {
    let mut stmt = tx.prepare(
        "SELECT model, is_subagent, is_long_context, block_start_utc, input_tokens, output_tokens,
                cache_read_tokens, cache_creation_5m, cache_creation_1h,
                duration_ms, active_duration_ms, cwd, project_root, is_protected, turn_start_ms,
                data_folder_ref, reader_version
         FROM turn_aggregates WHERE session_id = ?1 AND turn_id = ?2;",
    )?;
    let mapped = stmt.query_map(params![session_id, placeholder_turn_id], |r| {
        Ok(PlaceholderAggRow {
            model: r.get(0)?,
            is_subagent: r.get(1)?,
            is_long_context: r.get(2)?,
            block_start_utc: r.get(3)?,
            usage: Usage {
                input_tokens: r.get(4)?,
                output_tokens: r.get(5)?,
                cache_read_tokens: r.get(6)?,
                cache_creation_5m: r.get(7)?,
                cache_creation_1h: r.get(8)?,
            },
            duration_ms: r.get(9)?,
            active_duration_ms: r.get(10)?,
            cwd: r.get(11)?,
            project_root: r.get(12)?,
            is_protected: r.get(13)?,
            turn_start_ms: r.get(14)?,
            data_folder_ref: r.get(15)?,
            reader_version: r.get(16)?,
        })
    })?;
    Ok(mapped.collect::<std::result::Result<Vec<_>, _>>()?)
}

fn merge_reconciled_aggregate(
    tx: &Connection,
    session_id: &str,
    canonical_turn_id: &str,
    row: &PlaceholderAggRow,
) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms, data_folder_ref, reader_version
        ) VALUES ('Claude Code', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, ?14, ?15, ?16, ?17, ?18, ?19)
        ON CONFLICT(turn_id, model, is_subagent, is_long_context, block_start_utc) DO UPDATE SET
            input_tokens = input_tokens + excluded.input_tokens,
            output_tokens = output_tokens + excluded.output_tokens,
            cache_read_tokens = cache_read_tokens + excluded.cache_read_tokens,
            cache_creation_5m = cache_creation_5m + excluded.cache_creation_5m,
            cache_creation_1h = cache_creation_1h + excluded.cache_creation_1h,
            duration_ms = MAX(duration_ms, excluded.duration_ms),
            active_duration_ms = MAX(active_duration_ms, excluded.active_duration_ms),
            project_root = COALESCE(project_root, excluded.project_root),
            is_protected = MAX(is_protected, excluded.is_protected),
            turn_start_ms = COALESCE(turn_aggregates.turn_start_ms, excluded.turn_start_ms),
            reader_version = MAX(reader_version, excluded.reader_version);")?.execute(
        params![
            session_id,
            canonical_turn_id,
            row.model,
            row.is_subagent,
            row.is_long_context,
            row.block_start_utc,
            row.usage.input_tokens,
            row.usage.output_tokens,
            row.usage.cache_read_tokens,
            row.usage.cache_creation_5m,
            row.usage.cache_creation_1h,
            row.duration_ms,
            row.active_duration_ms,
            row.cwd,
            row.project_root,
            row.is_protected,
            row.turn_start_ms,
            row.data_folder_ref,
            row.reader_version,
        ],
    )?;
    Ok(())
}

fn query_turn_meta(tx: &Connection, _session_id: &str, turn_id: &str) -> Option<TurnMeta> {
    if turn_id.contains(":background:") {
        return None;
    }
    tx.prepare_cached(
        "SELECT MAX(prompt_line), MAX(cwd),
                COALESCE(
                    MAX(CASE WHEN is_subagent = 0 AND is_protected = 0 THEN project_root END),
                    MAX(CASE WHEN is_subagent = 0 THEN project_root END)
                ),
                MIN(CASE WHEN is_subagent = 0 AND project_root IS NOT NULL THEN is_protected END),
                MIN(turn_start_ms)
         FROM turn_aggregates
         WHERE turn_id = ?1;",
    )
    .ok()?
    .query_row(params![turn_id], |r| {
        Ok(TurnMeta {
            prompt_line: r.get(0)?,
            cwd: r.get(1)?,
            project_root: r.get(2)?,
            is_protected: r.get::<_, Option<i32>>(3)?.unwrap_or(0),
            turn_start_ms: r.get(4)?,
        })
    })
    .ok()
}

fn upsert_turn_slice_in_tx(tx: &Connection, slice: &AggregateSlice) -> Result<()> {
    let data_folder_ref = journal::text_id(tx, &slice.data_folder)?;
    tx.prepare_cached(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms, data_folder_ref, reader_version
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, 0, 0, 0, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
        ON CONFLICT(turn_id, model, is_subagent, is_long_context, block_start_utc) DO UPDATE SET
            duration_ms = MAX(duration_ms, excluded.duration_ms),
            active_duration_ms = MAX(active_duration_ms, excluded.active_duration_ms),
            prompt_line = COALESCE(excluded.prompt_line, prompt_line),
            cwd = COALESCE(excluded.cwd, cwd),
            project_root = COALESCE(excluded.project_root, project_root),
            is_protected = MAX(is_protected, excluded.is_protected),
            turn_start_ms = COALESCE(turn_aggregates.turn_start_ms, excluded.turn_start_ms),
            reader_version = MAX(reader_version, excluded.reader_version);")?.execute(
        params![
            slice.agent,
            slice.session_id,
            slice.turn_id,
            slice.model,
            i32::from(slice.is_subagent),
            i32::from(slice.is_long_context),
            slice.block_start_utc,
            slice.duration_ms,
            slice.active_duration_ms,
            slice.prompt_line,
            slice.cwd,
            slice.project_root,
            i32::from(slice.is_protected),
            slice.turn_start_ms,
            data_folder_ref,
            slice.reader_version,
        ],
    )?;
    Ok(())
}

fn sync_turn_metadata_in_tx(tx: &Connection, session_id: &str, turn_id: &str) -> Result<()> {
    if let Some(meta) = query_turn_meta(tx, session_id, turn_id) {
        tx.prepare_cached(
            "UPDATE turn_aggregates
             SET prompt_line = COALESCE(prompt_line, ?2),
                 cwd = COALESCE(cwd, ?3),
                 project_root = COALESCE(?4, project_root),
                 is_protected = CASE WHEN ?4 IS NULL THEN is_protected ELSE ?5 END,
                 turn_start_ms = COALESCE(turn_start_ms, ?6)
             WHERE turn_id = ?1;",
        )?
        .execute(params![
            turn_id,
            meta.prompt_line,
            meta.cwd,
            meta.project_root,
            meta.is_protected,
            meta.turn_start_ms
        ])?;
    }
    Ok(())
}

fn save_cursor_in_conn(conn: &Connection, cursor: &FileCursor) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO file_cursor (path, inode, size, mtime, offset, last_timestamp, counted_to)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(path) DO UPDATE SET
            inode = excluded.inode,
            size = excluded.size,
            mtime = excluded.mtime,
            offset = excluded.offset,
            last_timestamp = excluded.last_timestamp,
            counted_to = excluded.counted_to;",
    )?
    .execute(params![
        cursor.path,
        cursor.inode,
        cursor.size,
        cursor.mtime,
        cursor.offset,
        cursor.last_timestamp,
        cursor.counted_to
    ])?;
    Ok(())
}

fn reconcile_subagent_turns_in_tx(
    tx: &Connection,
    session_id: &str,
    prompt_id: &str,
    canonical_turn_id: &str,
) -> Result<()> {
    let placeholder_turn_id = format!("{session_id}:p:{prompt_id}");
    journal::reassign_turn(tx, session_id, &placeholder_turn_id, canonical_turn_id)?;

    for row in load_placeholder_aggregates(tx, session_id, &placeholder_turn_id)? {
        merge_reconciled_aggregate(tx, session_id, canonical_turn_id, &row)?;
    }

    tx.prepare_cached("DELETE FROM turn_aggregates WHERE session_id = ?1 AND turn_id = ?2;")?
        .execute(params![session_id, placeholder_turn_id])?;
    sync_turn_metadata_in_tx(tx, session_id, canonical_turn_id)?;
    Ok(())
}

fn cursor_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FileCursor> {
    Ok(FileCursor {
        path: row.get(0)?,
        inode: row.get(1)?,
        size: row.get(2)?,
        mtime: row.get(3)?,
        offset: row.get(4)?,
        last_timestamp: row.get(5)?,
        counted_to: row.get(6)?,
    })
}

fn prefix_end(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        if let Some(next) = char::from_u32(u32::from(last) + 1) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}
