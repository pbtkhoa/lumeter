use std::collections::HashMap;

use anyhow::{Context, Result};

use super::plan::{PlannedFile, ScanPlan, SessionPlan};
use super::{IngestReport, SessionVerification, compute_session_cost, now_ms};
use crate::index::{
    BackgroundRuns, CURRENT_READER_VERSION, ChunkWrite, CursorCheck, Index, JournalEntry,
    SessionFormat, SessionOrigin, SessionProject, SessionRebuild, TurnSpan,
};
use crate::model::{FileCursor, Usage};
use crate::price::PriceTable;
use crate::project::FileSystem;
use crate::quota::QuotaWindow;
use crate::source::antigravity::reader::AntigravityFileReader;
use crate::source::claude::parser::{ClaudeFileReader, CostStateRun, ParsedOutput};
use crate::source::codex::reader::CodexFileReader;

#[derive(Debug)]
pub struct ParsedChunk {
    pub folder: usize,
    pub session_id: String,
    pub is_subagent: bool,
    pub stale: bool,
    pub had_cursor: bool,
    pub expected: Option<FileCursor>,
    pub cursor: FileCursor,
    pub output: ParsedOutput,
    pub bytes: u64,
}

#[derive(Debug)]
pub enum ScanItem {
    FileStart(String),
    Chunk(Box<ParsedChunk>),
    SessionEnd {
        folder: usize,
        session_id: String,
        is_stale_reread: bool,
    },
}

pub trait ScanSink {
    fn cursor(&mut self, path: &str) -> Result<Option<FileCursor>>;
    fn push(&mut self, item: ScanItem) -> Result<()>;
}

enum FileReader<'a, FS: FileSystem> {
    Claude(ClaudeFileReader<'a, FS>),
    Codex(CodexFileReader<'a, FS>),
    Antigravity(AntigravityFileReader<'a, FS>),
}

impl<FS: FileSystem> FileReader<'_, FS> {
    fn bytes_left(&self) -> u64 {
        match self {
            Self::Claude(reader) => reader.bytes_left(),
            Self::Codex(reader) => reader.bytes_left(),
            Self::Antigravity(reader) => reader.bytes_left(),
        }
    }

    fn next_chunk(&mut self) -> Result<Option<(FileCursor, ParsedOutput)>> {
        match self {
            Self::Claude(reader) => reader.next_chunk(),
            Self::Codex(reader) => reader.next_chunk(),
            Self::Antigravity(reader) => reader.next_chunk(),
        }
    }
}

fn open_reader<'a, FS: FileSystem>(
    plan: &'a ScanPlan,
    session: &'a SessionPlan,
    file: &'a PlannedFile,
    cursor: Option<&FileCursor>,
    fs: &'a FS,
    chunk_bytes: u64,
) -> Result<Option<FileReader<'a, FS>>> {
    let data_folder = plan.folders[session.folder].data_folder.as_str();
    if let Some(antigravity) = &file.antigravity {
        let reader = AntigravityFileReader::open(
            &file.path,
            data_folder,
            &session.session_id,
            &antigravity.header,
            antigravity.role.clone(),
            antigravity.root_transcript.as_deref(),
            cursor,
            fs,
            chunk_bytes,
        )
        .with_context(|| format!("parsing Antigravity transcript {}", file.path.display()))?;
        return Ok(reader.map(|mut reader| {
            reader.set_protected_access(&plan.protected);
            reader.share_project_cache(&plan.projects);
            FileReader::Antigravity(reader)
        }));
    }
    if let Some(codex) = &file.codex {
        let reader = CodexFileReader::open(
            &file.path,
            data_folder,
            &session.session_id,
            &codex.header,
            codex.role.clone(),
            cursor,
            fs,
            chunk_bytes,
        )
        .with_context(|| format!("parsing Codex rollout {}", file.path.display()))?;
        return Ok(reader.map(|mut reader| {
            reader.set_protected_access(&plan.protected);
            reader.share_project_cache(&plan.projects);
            FileReader::Codex(reader)
        }));
    }
    let reader = ClaudeFileReader::open(
        &file.path,
        data_folder,
        &session.session_id,
        file.is_subagent,
        cursor,
        fs,
        chunk_bytes,
    )
    .with_context(|| format!("parsing Claude log file {}", file.path.display()))?;
    Ok(reader.map(|mut reader| {
        reader.set_protected_access(&plan.protected);
        reader.share_project_cache(&plan.projects);
        FileReader::Claude(reader)
    }))
}

pub fn parse_session<FS: FileSystem>(
    plan: &ScanPlan,
    session: &SessionPlan,
    fs: &FS,
    chunk_bytes: u64,
    sink: &mut dyn ScanSink,
) -> Result<()> {
    for file in &session.files {
        parse_file(plan, session, file, fs, chunk_bytes, sink)?;
    }
    sink.push(session_end(session))
}

pub(super) fn session_end(session: &SessionPlan) -> ScanItem {
    ScanItem::SessionEnd {
        folder: session.folder,
        session_id: session.session_id.clone(),
        is_stale_reread: session.stale,
    }
}

pub(super) fn parse_file<FS: FileSystem>(
    plan: &ScanPlan,
    session: &SessionPlan,
    file: &PlannedFile,
    fs: &FS,
    chunk_bytes: u64,
    sink: &mut dyn ScanSink,
) -> Result<()> {
    let path_str = file.path.to_string_lossy().to_string();
    let existing = sink.cursor(&path_str)?;
    let cursor_for_parse = if session.stale {
        None
    } else {
        existing.as_ref()
    };
    let Some(mut reader) = open_reader(plan, session, file, cursor_for_parse, fs, chunk_bytes)?
    else {
        return Ok(());
    };
    sink.push(ScanItem::FileStart(path_str))?;
    let mut expected = existing.clone();
    loop {
        let left_before = reader.bytes_left();
        let Some((cursor, output)) = reader
            .next_chunk()
            .with_context(|| format!("parsing log file {}", file.path.display()))?
        else {
            return Ok(());
        };
        let bytes = left_before - reader.bytes_left();
        let next_expected = Some(cursor.clone());
        sink.push(ScanItem::Chunk(Box::new(ParsedChunk {
            folder: session.folder,
            session_id: session.session_id.clone(),
            is_subagent: file.is_subagent,
            stale: session.stale,
            had_cursor: existing.is_some(),
            expected,
            cursor,
            output,
            bytes,
        })))?;
        expected = next_expected;
    }
}

#[derive(Default)]
struct SessionState {
    turns: usize,
    has_usage: bool,
    version: Option<String>,
    prompt_map: HashMap<String, String>,
    project: Option<(String, Option<String>, bool)>,
    first_cwd: Option<String>,
    last_cost_state: Option<CostStateRun>,
    stale_origin: SessionOrigin,
    stale_turns: Vec<TurnSpan>,
    stale_entries: Vec<JournalEntry>,
    stale_cost_states: Vec<CostStateRun>,
    stale_cursors: Vec<FileCursor>,
    stale_quota: Vec<QuotaWindow>,
    file_versions: HashMap<String, String>,
    clipped_by_floor: bool,
}

struct IngestCount {
    active: bool,
    count: usize,
}

impl SessionState {
    fn session_project(&self) -> SessionProject<'_> {
        match &self.project {
            Some((cwd, root, protected)) => SessionProject {
                cwd: Some(cwd.as_str()),
                project_root: root.as_deref(),
                is_protected: *protected,
            },
            None => SessionProject {
                cwd: self.first_cwd.as_deref(),
                project_root: None,
                is_protected: false,
            },
        }
    }

    fn note_project(&mut self, output: &ParsedOutput) {
        if self.project.is_some() {
            return;
        }
        if let Some(turn) = output.turns.iter().find(|t| t.cwd.is_some())
            && let Some(cwd) = &turn.cwd
        {
            self.project = Some((cwd.clone(), turn.project_root.clone(), turn.is_protected));
        } else {
            self.project.clone_from(&output.open_turn_project);
        }
    }

    fn prepare_chunk(&mut self, path: &str, output: &ParsedOutput) -> String {
        for (pid, tid) in &output.prompt_to_turn {
            self.prompt_map
                .entry(pid.clone())
                .or_insert_with(|| tid.clone());
        }
        if self.first_cwd.is_none() {
            self.first_cwd = output.journal_entries.first().and_then(|j| j.cwd.clone());
        }
        self.note_project(output);
        self.file_version(path, output)
    }

    fn count_ingested(
        &mut self,
        output: &ParsedOutput,
        floor_ms: Option<i64>,
        is_subagent: bool,
    ) -> IngestCount {
        let clipped = output
            .turns
            .iter()
            .any(|turn| turn.has_below_floor(floor_ms))
            || floor_ms.is_some_and(|floor| {
                output
                    .journal_entries
                    .iter()
                    .any(|entry| entry.timestamp < floor)
            });
        self.clipped_by_floor |= clipped;
        let turns_kept = output
            .turns
            .iter()
            .filter(|turn| turn.has_above_floor(floor_ms))
            .count();
        let entries_kept = output
            .journal_entries
            .iter()
            .filter(|entry| floor_ms.is_none_or(|floor| entry.timestamp >= floor))
            .count();
        let active = turns_kept > 0 || entries_kept > 0 || floor_ms.is_none();
        if !is_subagent && active {
            self.turns += if floor_ms.is_some() {
                turns_kept
            } else {
                output.turns_count
            };
        }
        self.has_usage |= if floor_ms.is_some() {
            entries_kept > 0
        } else {
            output.has_usage
        };
        IngestCount {
            active,
            count: turns_kept + entries_kept,
        }
    }

    fn file_version(&mut self, path: &str, output: &ParsedOutput) -> String {
        if let Some(latest) = output.versions.last() {
            self.file_versions.insert(path.to_string(), latest.clone());
            self.version = Some(latest.clone());
        }
        self.file_versions
            .get(path)
            .cloned()
            .unwrap_or_else(|| "unknown".to_string())
    }
}

fn apply_quota_windows(
    index: &mut Index,
    agent: &str,
    data_folder: &str,
    windows: &[QuotaWindow],
) -> Result<bool> {
    if agent == crate::source::antigravity::reader::AGENT {
        index.merge_exhausted_quota(data_folder, agent, windows)
    } else {
        index.update_folder_quota_if_newer(data_folder, agent, windows)
    }
}

fn remap_placeholder_turns(
    session_id: &str,
    prompt_map: &HashMap<String, String>,
    entries: &mut [JournalEntry],
) {
    let placeholder = format!("{session_id}:p:");
    for entry in entries {
        if entry.turn_id.starts_with(&placeholder)
            && let Some(pid) = &entry.prompt_id
            && let Some(canonical) = prompt_map.get(pid)
        {
            entry.turn_id.clone_from(canonical);
        }
    }
}

pub struct ScanWriter<'p> {
    plan: &'p ScanPlan,
    table: &'static PriceTable,
    sessions: HashMap<(usize, String), SessionState>,
    pub report: IngestReport,
}

impl<'p> ScanWriter<'p> {
    fn agent(&self, folder: usize) -> &'static str {
        self.plan.folders[folder].agent.name()
    }

    #[must_use]
    pub fn new(plan: &'p ScanPlan) -> Self {
        Self {
            plan,
            table: PriceTable::embedded(),
            sessions: HashMap::new(),
            report: IngestReport::default(),
        }
    }

    pub fn apply(&mut self, index: &mut Index, item: ScanItem) -> Result<bool> {
        match item {
            ScanItem::FileStart(_) => Ok(false),
            ScanItem::Chunk(chunk) if chunk.stale => {
                self.hold_stale_chunk(index, *chunk)?;
                Ok(false)
            }
            ScanItem::Chunk(chunk) => self.write_chunk(index, *chunk),
            ScanItem::SessionEnd {
                folder,
                session_id,
                is_stale_reread,
            } => {
                self.finish_session(index, folder, &session_id, is_stale_reread)?;
                Ok(true)
            }
        }
    }

    fn write_chunk(&mut self, index: &mut Index, chunk: ParsedChunk) -> Result<bool> {
        let agent = self.agent(chunk.folder);
        let data_folder = self.plan.folders[chunk.folder].data_folder.as_str();
        let state = self
            .sessions
            .entry((chunk.folder, chunk.session_id.clone()))
            .or_default();
        let ParsedChunk {
            session_id,
            is_subagent,
            expected,
            cursor,
            mut output,
            ..
        } = chunk;

        let version = state.prepare_chunk(&cursor.path, &output);
        remap_placeholder_turns(&session_id, &state.prompt_map, &mut output.journal_entries);

        let background = (!is_subagent && !output.cost_states.is_empty()).then(|| BackgroundRuns {
            agent,
            session_id: &session_id,
            data_folder,
            runs: &output.cost_states,
            project: state.session_project(),
            reader_version: CURRENT_READER_VERSION,
        });

        let written = index.record_chunk(&ChunkWrite {
            agent,
            session_id: &session_id,
            data_folder,
            origin: output.origin,
            turns: &output.turns,
            prompt_to_turn: &output.prompt_to_turn,
            entries: &output.journal_entries,
            cursor_check: CursorCheck::Expect(expected.as_ref()),
            cursor: &cursor,
            read_errors: &output.parse_errors,
            read_at_ms: now_ms(),
            malformed: Some((version.as_str(), output.malformed_lines)),
            background,
        })?;
        if !written {
            return Ok(false);
        }
        if let Some(rollout) = &output.rollout {
            index.note_rollout_read(&cursor.path, &session_id, rollout)?;
        }
        if !output.quota_windows.is_empty() {
            self.report.quota_updated |=
                apply_quota_windows(index, agent, data_folder, &output.quota_windows)?;
        }

        let ingested = state.count_ingested(&output, self.plan.floor_ms, is_subagent);
        if ingested.active
            && !is_subagent
            && let Some(last) = output.cost_states.pop()
        {
            state.last_cost_state = Some(last);
        }
        self.report.entries_ingested += ingested.count;
        Ok(true)
    }

    fn hold_stale_chunk(&mut self, index: &mut Index, chunk: ParsedChunk) -> Result<()> {
        let agent = self.agent(chunk.folder);
        let data_folder = self.plan.folders[chunk.folder].data_folder.clone();
        let state = self
            .sessions
            .entry((chunk.folder, chunk.session_id.clone()))
            .or_default();
        let ParsedChunk {
            session_id: chunk_session,
            is_subagent,
            had_cursor,
            cursor,
            output,
            ..
        } = chunk;
        let version = state.prepare_chunk(&cursor.path, &output);
        if !had_cursor {
            let now = now_ms();
            for (line, err) in &output.parse_errors {
                index.record_read_error(&data_folder, &cursor.path, *line, err, now)?;
            }
            if output.malformed_lines > 0 {
                index.bump_malformed_lines(agent, &version, output.malformed_lines)?;
            }
        }
        if let Some(rollout) = &output.rollout {
            index.note_rollout_read(&cursor.path, &chunk_session, rollout)?;
        }
        let ingested = state.count_ingested(&output, self.plan.floor_ms, is_subagent);
        self.report.entries_ingested += ingested.count;
        state.stale_origin = state.stale_origin.merge(output.origin);
        state.stale_turns.extend(output.turns);
        state.stale_entries.extend(output.journal_entries);
        if !is_subagent {
            state.stale_cost_states.extend(output.cost_states);
        }
        if let Some(last) = state
            .stale_cursors
            .iter_mut()
            .find(|c| c.path == cursor.path)
        {
            *last = cursor;
        } else {
            state.stale_cursors.push(cursor);
        }
        state.stale_quota.extend(output.quota_windows);
        Ok(())
    }

    fn rebuild_stale_session(
        &self,
        index: &mut Index,
        folder: usize,
        session_id: &str,
        state: &mut SessionState,
    ) -> Result<()> {
        let agent = self.agent(folder);
        let data_folder = self.plan.folders[folder].data_folder.as_str();
        let mut entries = std::mem::take(&mut state.stale_entries);
        remap_placeholder_turns(session_id, &state.prompt_map, &mut entries);
        let runs = std::mem::take(&mut state.stale_cost_states);
        index.rebuild_session(&SessionRebuild {
            agent,
            session_id,
            data_folder,
            origin: state.stale_origin,
            turns: &state.stale_turns,
            prompt_to_turn: &state.prompt_map,
            entries: &entries,
            background: BackgroundRuns {
                agent,
                session_id,
                data_folder,
                runs: &runs,
                project: state.session_project(),
                reader_version: CURRENT_READER_VERSION,
            },
            cursors: &state.stale_cursors,
            table: self.table,
            target_version: CURRENT_READER_VERSION,
        })?;
        if let Some(last) = runs.last() {
            state.last_cost_state = Some(last.clone());
        }
        if !state.stale_quota.is_empty() {
            let quota = std::mem::take(&mut state.stale_quota);
            let _ = apply_quota_windows(index, agent, data_folder, &quota)?;
        }
        Ok(())
    }

    fn finish_session(
        &mut self,
        index: &mut Index,
        folder: usize,
        session_id: &str,
        is_stale_reread: bool,
    ) -> Result<()> {
        let Some(mut state) = self.sessions.remove(&(folder, session_id.to_string())) else {
            return Ok(());
        };
        if is_stale_reread {
            self.rebuild_stale_session(index, folder, session_id, &mut state)?;
        }

        if state.turns > 0 || state.has_usage {
            index.note_session_format(&SessionFormat {
                agent: self.agent(folder),
                session_id,
                version: state.version.as_deref(),
                has_turns: state.turns > 0,
                has_usage: state.has_usage,
            })?;
        }

        if !state.clipped_by_floor
            && let Some(final_cs) = state.last_cost_state
        {
            let verification = self.verify(index, session_id, &final_cs)?;
            if !verification.tokens_match {
                self.report.token_mismatches_count += 1;
            }
            if verification.cost_matches {
                self.report.cost_matches_count += 1;
            }
            self.report.verifications.push(verification);
            self.report.finished_sessions_count = self.report.verifications.len();
        }
        Ok(())
    }

    fn verify(
        &self,
        index: &Index,
        session_id: &str,
        final_cs: &CostStateRun,
    ) -> Result<SessionVerification> {
        let total_indexed = index.get_session_total_usage(session_id)?;
        let tokens_match = final_cs.model_usage.iter().all(|(model, expected)| {
            let actual: Usage = total_indexed.get(model).copied().unwrap_or_default();
            actual.input_tokens >= expected.input_tokens
                && actual.output_tokens >= expected.output_tokens
                && actual.cache_read_tokens >= expected.cache_read_tokens
                && actual.cache_creation_5m >= expected.cache_creation_5m
                && actual.cache_creation_1h >= expected.cache_creation_1h
        });
        let computed_cost = compute_session_cost(index.conn(), self.table, session_id)?;
        let cost_matches = final_cs
            .total_cost_usd
            .is_some_and(|usd| (usd - computed_cost).abs() < 0.01);
        Ok(SessionVerification {
            session_id: session_id.to_string(),
            cost_state_usage: final_cs.model_usage.clone(),
            total_indexed_usage: total_indexed,
            cost_state_cost_usd: final_cs.total_cost_usd,
            computed_cost_usd: computed_cost,
            tokens_match,
            cost_matches,
        })
    }
}
