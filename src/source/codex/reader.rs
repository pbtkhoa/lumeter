use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use super::discovery::is_compressed;
use super::header::{RolloutHeader, open_rollout, session_meta_payload};
use crate::index::{CURRENT_READER_VERSION, JournalEntry, SessionOrigin, TurnSpan};
use crate::model::{FileCursor, Usage};
use crate::price::PriceTable;
use crate::project::{FileSystem, ProjectCache, ProjectResolver, ProtectedAccess};
use crate::query::epoch_ms_to_utc_date;
use crate::quota::QuotaWindow;
use crate::quota::codex::parse_rate_limits_snapshot;
use crate::source::chunk_lines::ChunkLines;
use crate::source::claude::parser::{
    ParsedOutput, extract_prompt_line, parse_iso_timestamp, read_error_kind,
};
use crate::source::fields::{Fields, Pick, read_fields};

const LINE_FIELDS: Fields = &[
    ("type", Pick::All),
    ("timestamp", Pick::All),
    ("payload", Pick::Of(PAYLOAD_FIELDS)),
];
const PAYLOAD_FIELDS: Fields = &[
    ("type", Pick::All),
    ("id", Pick::All),
    ("cli_version", Pick::All),
    (
        "meta",
        Pick::Of(&[("id", Pick::All), ("cli_version", Pick::All)]),
    ),
    ("turn_id", Pick::All),
    ("root_turn_id", Pick::All),
    ("thread_id", Pick::All),
    ("response_id", Pick::All),
    ("model", Pick::All),
    ("cwd", Pick::All),
    (
        "usage",
        Pick::Of(&[
            ("input_tokens", Pick::All),
            ("cached_input_tokens", Pick::All),
            ("cache_write_input_tokens", Pick::All),
            ("output_tokens", Pick::All),
        ]),
    ),
    ("message", Pick::Of(TEXT_FIELDS)),
    (
        "item",
        Pick::Of(&[("type", Pick::All), ("content", Pick::Of(TEXT_FIELDS))]),
    ),
    ("user_facing_hint", Pick::All),
    (
        "review_request",
        Pick::Of(&[("user_facing_hint", Pick::All)]),
    ),
    ("rate_limits", Pick::All),
];
const TEXT_FIELDS: Fields = &[("text", Pick::All)];

pub const AGENT: &str = "Codex CLI";
const PROMPT_LINE_CHARS: usize = 200;
const BLOCK_MS: i64 = 900_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RolloutRole {
    Root,
    Subagent { root_id: String },
    Orphan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutState {
    pub thread_id: String,
    pub root_id: Option<String>,
    pub is_subagent: bool,
    pub inode: u64,
    pub written_ms: i64,
    pub turn_open: bool,
    pub old_format: bool,
}

enum Content {
    File(File),
    Memory(Cursor<Vec<u8>>),
}

impl Read for Content {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::File(file) => file.read(into),
            Self::Memory(bytes) => bytes.read(into),
        }
    }
}

impl Seek for Content {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::File(file) => file.seek(to),
            Self::Memory(bytes) => bytes.seek(to),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct CodexTurn {
    turn_id: String,
    prompt_line: Option<String>,
    is_turn: bool,
    timestamps: Vec<i64>,
    records: usize,
    model: Option<String>,
    cwd: Option<String>,
    is_long_context: bool,
    legacy: bool,
}

struct OpenTurn {
    turn: CodexTurn,
    line_offset: u64,
    last_ts_before: Option<i64>,
}

struct Record {
    turn_id: String,
    root_turn_id: Option<String>,
    response_id: String,
    usage: Usage,
}

pub struct CodexFileReader<'a, FS: FileSystem> {
    path: &'a Path,
    data_folder: &'a str,
    session_id: &'a str,
    header: &'a RolloutHeader,
    role: RolloutRole,
    content: Content,
    inode: u64,
    size: u64,
    mtime: i64,
    mtime_ms: i64,
    birth_ms: Option<i64>,
    offset: u64,
    counted_to: u64,
    chunk_bytes: u64,
    line_number: u64,
    last_ts: Option<i64>,
    legacy: bool,
    any_record: bool,
    current_model: Option<String>,
    turn_models: HashMap<String, String>,
    turn_cwds: HashMap<String, String>,
    known_turns: HashSet<String>,
    pending_prompt: Option<String>,
    open: Option<OpenTurn>,
    latest_quota: Option<(i64, Vec<QuotaWindow>)>,
    projects: ProjectResolver<'a, FS>,
    finished: bool,
}

fn text_of(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(text) = value.as_str() {
        return Some(text.to_string());
    }
    let mut text = String::new();
    for part in value.as_array()? {
        if let Some(t) = part.get("text").and_then(Value::as_str) {
            text.push_str(t);
            text.push('\n');
        }
    }
    (!text.is_empty()).then_some(text)
}

fn prompt_line_of(text: &str) -> Option<String> {
    let line = extract_prompt_line(text, PROMPT_LINE_CHARS);
    (!line.is_empty()).then_some(line)
}

fn read_record(payload: &Value) -> Option<Record> {
    let usage = payload.get("usage")?;
    if !usage.is_object() {
        return None;
    }
    let tokens = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let input = tokens("input_tokens");
    let cached = tokens("cached_input_tokens");
    let cache_write = tokens("cache_write_input_tokens");
    Some(Record {
        turn_id: payload.get("turn_id")?.as_str()?.to_string(),
        root_turn_id: payload
            .get("root_turn_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        response_id: payload.get("response_id")?.as_str()?.to_string(),
        usage: Usage {
            input_tokens: input.saturating_sub(cached).saturating_sub(cache_write),
            output_tokens: tokens("output_tokens"),
            cache_read_tokens: cached,
            cache_creation_5m: cache_write,
            cache_creation_1h: 0,
        },
    })
}

fn file_times(metadata: &std::fs::Metadata) -> (u64, i64, i64, Option<i64>) {
    #[cfg(unix)]
    let (inode, mtime) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.ino(), metadata.mtime())
    };
    let to_ms = |t: std::time::SystemTime| {
        t.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
    };
    let mtime_ms = metadata.modified().ok().and_then(to_ms).unwrap_or(0);
    #[cfg(not(unix))]
    let (inode, mtime) = (0u64, mtime_ms / 1000);
    let birth_ms = metadata.created().ok().and_then(to_ms);
    (inode, mtime, mtime_ms, birth_ms)
}

impl<'a, FS: FileSystem> CodexFileReader<'a, FS> {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        path: &'a Path,
        data_folder: &'a str,
        session_id: &'a str,
        header: &'a RolloutHeader,
        role: RolloutRole,
        cursor: Option<&FileCursor>,
        fs: &'a FS,
        chunk_bytes: u64,
    ) -> Result<Option<Self>> {
        let metadata = std::fs::metadata(path)
            .with_context(|| format!("reading metadata for {}", path.display()))?;
        let (inode, mtime, mtime_ms, birth_ms) = file_times(&metadata);
        let size = metadata.len();
        let compressed = is_compressed(path);

        let mut offset = 0u64;
        let mut counted_to = 0u64;
        let mut last_ts = None;
        if let Some(c) = cursor {
            if c.inode == inode && c.size == size && c.mtime == mtime {
                return Ok(None);
            }
            if !compressed && c.inode == inode && size >= c.size {
                offset = c.offset;
                counted_to = c.counted_to;
                last_ts = c.last_timestamp;
            }
        }

        let (content, size, chunk_bytes) = if compressed {
            let mut bytes = Vec::new();
            open_rollout(path)
                .and_then(|mut r| r.read_to_end(&mut bytes))
                .with_context(|| format!("decompressing {}", path.display()))?;
            if bytes.last().is_some_and(|b| *b != b'\n') {
                bytes.push(b'\n');
            }
            let len = bytes.len() as u64;
            (Content::Memory(Cursor::new(bytes)), len, u64::MAX)
        } else {
            let file =
                File::open(path).with_context(|| format!("opening file {}", path.display()))?;
            (Content::File(file), size, chunk_bytes.max(1))
        };

        Ok(Some(Self {
            path,
            data_folder,
            session_id,
            header,
            role,
            content,
            inode,
            size,
            mtime,
            mtime_ms,
            birth_ms,
            offset,
            counted_to,
            chunk_bytes,
            line_number: 0,
            last_ts,
            legacy: !header.writes_records(),
            any_record: false,
            current_model: None,
            turn_models: HashMap::new(),
            turn_cwds: HashMap::new(),
            known_turns: HashSet::new(),
            pending_prompt: None,
            open: None,
            latest_quota: None,
            projects: ProjectResolver::new(fs, Path::new(data_folder).parent()),
            finished: false,
        }))
    }

    pub fn set_protected_access(&mut self, access: &'a ProtectedAccess) {
        self.projects.set_protected_access(access);
    }

    pub fn share_project_cache(&mut self, cache: &'a ProjectCache) {
        self.projects.share_cache(cache);
    }

    #[must_use]
    pub fn bytes_left(&self) -> u64 {
        self.size.saturating_sub(self.offset)
    }

    fn session_turn_id(&self, codex_turn: &str) -> String {
        format!("{}:{codex_turn}", self.session_id)
    }

    fn background_turn_id(&self, codex_turn: &str) -> String {
        format!("{}:background:{codex_turn}", self.session_id)
    }

    fn turn_cwd(&self, codex_turn: &str) -> Option<String> {
        self.turn_cwds
            .get(codex_turn)
            .cloned()
            .or_else(|| self.header.cwd.clone())
    }

    fn is_turn(&self, codex_turn: &str) -> bool {
        self.open
            .as_ref()
            .is_some_and(|o| o.turn.turn_id == codex_turn && o.turn.is_turn)
            || self.known_turns.contains(codex_turn)
    }

    fn close_turn(&mut self, finished: &mut Vec<CodexTurn>) {
        if let Some(open) = self.open.take() {
            if open.turn.is_turn {
                self.known_turns.insert(open.turn.turn_id.clone());
            }
            finished.push(open.turn);
        }
    }

    fn turn_span(&mut self, turn: CodexTurn) -> Option<TurnSpan> {
        if !turn.is_turn
            || turn.timestamps.is_empty()
            || (turn.legacy && turn.records == 0)
            || self.role != RolloutRole::Root
        {
            return None;
        }
        let cwd = turn.cwd.clone().or_else(|| self.turn_cwd(&turn.turn_id));
        let resolved = cwd.as_deref().map(|c| self.projects.resolve(c, None));
        let model = turn
            .model
            .clone()
            .or_else(|| self.turn_models.get(&turn.turn_id).cloned())
            .or_else(|| self.current_model.clone())
            .unwrap_or_else(|| "unknown".to_string());
        Some(TurnSpan {
            agent: AGENT.to_string(),
            session_id: self.session_id.to_string(),
            turn_id: self.session_turn_id(&turn.turn_id),
            prompt_id: Some(turn.turn_id),
            prompt_line: turn.prompt_line,
            timestamps: turn.timestamps,
            model,
            is_long_context: turn.is_long_context,
            cwd,
            is_protected: resolved.as_ref().is_some_and(|r| r.is_protected),
            project_root: resolved.map(|r| r.root),
            data_folder: self.data_folder.to_string(),
            reader_version: CURRENT_READER_VERSION,
        })
    }

    fn start_turn(&mut self, turn_id: String, line_start: u64, last_ts_before: Option<i64>) {
        let prompt_line = self.pending_prompt.take();
        self.open = Some(OpenTurn {
            turn: CodexTurn {
                is_turn: prompt_line.is_some(),
                prompt_line,
                model: self.turn_models.get(&turn_id).cloned(),
                cwd: self.turn_cwds.get(&turn_id).cloned(),
                legacy: self.legacy,
                turn_id,
                ..CodexTurn::default()
            },
            line_offset: line_start,
            last_ts_before,
        });
    }

    fn note_prompt(&mut self, turn_id: Option<&str>, prompt_line: Option<String>) {
        let Some(prompt_line) = prompt_line else {
            return;
        };
        match &mut self.open {
            Some(open) if turn_id.is_none_or(|t| t == open.turn.turn_id) => {
                if !open.turn.is_turn {
                    open.turn.is_turn = true;
                    open.turn.prompt_line = Some(prompt_line);
                }
            }
            Some(_) => {}
            None => self.pending_prompt = Some(prompt_line),
        }
    }

    fn record_entry(&mut self, record: &Record, timestamp: i64) -> JournalEntry {
        let (turn_id, prompt_id, is_subagent) = match &self.role {
            RolloutRole::Root if self.is_turn(&record.turn_id) => (
                self.session_turn_id(&record.turn_id),
                Some(record.turn_id.clone()),
                false,
            ),
            RolloutRole::Root | RolloutRole::Orphan => {
                (self.background_turn_id(&record.turn_id), None, false)
            }
            RolloutRole::Subagent { .. } => {
                let root_turn = record
                    .root_turn_id
                    .clone()
                    .unwrap_or_else(|| record.turn_id.clone());
                (self.session_turn_id(&root_turn), Some(root_turn), true)
            }
        };
        let model = self
            .turn_models
            .get(&record.turn_id)
            .cloned()
            .or_else(|| self.current_model.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let is_long_context = PriceTable::embedded().is_long_context(
            &model,
            &epoch_ms_to_utc_date(timestamp),
            &record.usage,
        );
        let cwd = self.turn_cwd(&record.turn_id);
        let resolved = cwd.as_deref().map(|c| self.projects.resolve(c, None));
        if let Some(open) = &mut self.open
            && open.turn.turn_id == record.turn_id
        {
            open.turn.records += 1;
            open.turn.is_long_context = is_long_context;
            open.turn.model.get_or_insert_with(|| model.clone());
        }
        JournalEntry {
            message_id: format!("codex:{}:{}", self.header.thread_id, record.response_id),
            request_id: None,
            session_id: self.session_id.to_string(),
            turn_id,
            prompt_id,
            model,
            is_subagent,
            is_long_context,
            input_tokens: record.usage.input_tokens,
            output_tokens: record.usage.output_tokens,
            cache_read_tokens: record.usage.cache_read_tokens,
            cache_creation_5m: record.usage.cache_creation_5m,
            cache_creation_1h: 0,
            timestamp,
            block_start_utc: (timestamp / BLOCK_MS) * BLOCK_MS,
            cwd,
            is_protected: resolved.as_ref().is_some_and(|r| r.is_protected),
            project_root: resolved.map(|r| r.root),
            data_folder: self.data_folder.to_string(),
            reader_version: CURRENT_READER_VERSION,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn read_line(
        &mut self,
        value: &Value,
        ts: Option<i64>,
        line_start: u64,
        last_ts_before: Option<i64>,
        output: &mut ParsedOutput,
        finished: &mut Vec<CodexTurn>,
    ) {
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = value.get("payload");
        let thread_id = self.header.thread_id.as_str();
        match kind {
            "session_meta" => {
                let has_id = payload
                    .and_then(|p| p.get("meta").unwrap_or(p).get("id"))
                    .is_some();
                if !has_id {
                    output.malformed_lines += 1;
                }
                if let Some(meta) = session_meta_payload(value, Some(thread_id))
                    && let Some(version) = meta.get("cli_version").and_then(Value::as_str)
                    && !output.versions.iter().any(|v| v == version)
                {
                    output.versions.push(version.to_string());
                }
            }
            "turn_context" => {
                let Some(payload) = payload else {
                    return;
                };
                let turn_id = payload
                    .get("turn_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| self.open.as_ref().map(|o| o.turn.turn_id.clone()));
                if let Some(model) = payload.get("model").and_then(Value::as_str) {
                    self.current_model = Some(model.to_string());
                    if let Some(turn_id) = &turn_id {
                        self.turn_models.insert(turn_id.clone(), model.to_string());
                    }
                }
                if let (Some(cwd), Some(turn_id)) =
                    (payload.get("cwd").and_then(Value::as_str), &turn_id)
                {
                    self.turn_cwds.insert(turn_id.clone(), cwd.to_string());
                }
                if let Some(open) = &mut self.open
                    && turn_id.as_deref() == Some(open.turn.turn_id.as_str())
                {
                    if let Some(model) = payload.get("model").and_then(Value::as_str) {
                        open.turn.model = Some(model.to_string());
                    }
                    if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
                        open.turn.cwd = Some(cwd.to_string());
                    }
                }
            }
            "token_usage_record" => {
                let Some(record) = payload.and_then(read_record) else {
                    output.malformed_lines += 1;
                    return;
                };
                let Some(record_thread) = payload
                    .and_then(|p| p.get("thread_id"))
                    .and_then(Value::as_str)
                else {
                    output.malformed_lines += 1;
                    return;
                };
                if record_thread != thread_id {
                    return;
                }
                self.any_record = true;
                self.legacy = false;
                if !record.usage.is_empty() {
                    output.has_usage = true;
                }
                let timestamp = ts.or(self.last_ts).unwrap_or(0);
                let entry = self.record_entry(&record, timestamp);
                output.journal_entries.push(entry);
            }
            "event_msg" => {
                let Some(payload) = payload else {
                    return;
                };
                let event = payload.get("type").and_then(Value::as_str).unwrap_or("");
                let event_turn = payload.get("turn_id").and_then(Value::as_str);
                match event {
                    "task_started" | "turn_started" => {
                        let Some(turn_id) = event_turn else {
                            output.malformed_lines += 1;
                            return;
                        };
                        if self.role != RolloutRole::Root {
                            return;
                        }
                        self.close_turn(finished);
                        self.start_turn(turn_id.to_string(), line_start, last_ts_before);
                    }
                    "task_complete" | "turn_complete" | "turn_aborted" => {
                        let closes = self
                            .open
                            .as_ref()
                            .is_some_and(|o| event_turn.is_none_or(|t| t == o.turn.turn_id));
                        if closes {
                            if let (Some(open), Some(t)) = (&mut self.open, ts) {
                                open.turn.timestamps.push(t);
                            }
                            self.close_turn(finished);
                        }
                        return;
                    }
                    "user_message" => {
                        let prompt =
                            text_of(payload.get("message")).and_then(|t| prompt_line_of(&t));
                        self.note_prompt(event_turn, prompt);
                    }
                    "item_completed" => {
                        let item = payload.get("item");
                        let item_kind = item.and_then(|i| i.get("type")).and_then(Value::as_str);
                        if matches!(item_kind, Some("UserMessage" | "user_message")) {
                            let prompt = text_of(item.and_then(|i| i.get("content")))
                                .and_then(|t| prompt_line_of(&t));
                            self.note_prompt(event_turn, prompt);
                        }
                    }
                    "entered_review_mode" => {
                        let hint = payload
                            .get("user_facing_hint")
                            .or_else(|| {
                                payload
                                    .get("review_request")
                                    .and_then(|r| r.get("user_facing_hint"))
                            })
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let prompt = prompt_line_of(&format!("/review {hint}"));
                        self.note_prompt(event_turn, prompt);
                    }
                    "token_count" => {
                        if let Some(rate_limits) = payload.get("rate_limits") {
                            let fetched_at_ms = ts.or(self.last_ts).unwrap_or(self.mtime_ms);
                            let windows =
                                parse_rate_limits_snapshot(rate_limits, fetched_at_ms, 0, None);
                            if !windows.is_empty()
                                && self
                                    .latest_quota
                                    .as_ref()
                                    .is_none_or(|(prev, _)| fetched_at_ms >= *prev)
                            {
                                self.latest_quota = Some((fetched_at_ms, windows));
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        if let (Some(open), Some(t)) = (&mut self.open, ts) {
            open.turn.timestamps.push(t);
        }
    }

    fn read_lines(
        &mut self,
        lines: &mut ChunkLines,
        output: &mut ParsedOutput,
        finished: &mut Vec<CodexTurn>,
    ) -> Result<Option<i64>> {
        let mut earliest: Option<i64> = None;
        let mut line_start = self.offset;
        while let Some(raw) = lines.next(&mut self.content)? {
            let this_start = line_start;
            line_start += raw.len() as u64 + 1;
            self.line_number += 1;
            let counted = this_start >= self.counted_to;
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            if raw.is_empty() {
                continue;
            }
            let value = match read_fields(raw, LINE_FIELDS) {
                Ok(v) => v,
                Err(e) => {
                    if counted {
                        output.malformed_lines += 1;
                        output
                            .parse_errors
                            .push((self.line_number, read_error_kind(&e).to_string()));
                    }
                    continue;
                }
            };
            let ts = value
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_iso_timestamp);
            let last_ts_before = self.last_ts;
            if let Some(t) = ts {
                earliest = Some(earliest.map_or(t, |e: i64| e.min(t)));
                self.last_ts = Some(t);
            }
            let malformed_before = output.malformed_lines;
            self.read_line(&value, ts, this_start, last_ts_before, output, finished);
            if !counted {
                output.malformed_lines = malformed_before;
            }
        }
        Ok(earliest)
    }

    fn emit_turns(&mut self, finished: Vec<CodexTurn>, is_final: bool, output: &mut ParsedOutput) {
        let open_span = if is_final {
            self.open.as_ref().map(|o| o.turn.clone())
        } else {
            None
        };
        output.turns_count = finished.iter().filter(|t| t.is_turn).count()
            + usize::from(open_span.as_ref().is_some_and(|t| t.is_turn));
        for turn in finished.into_iter().chain(open_span) {
            if let Some(span) = self.turn_span(turn) {
                output
                    .prompt_to_turn
                    .entry(span.prompt_id.clone().unwrap_or_default())
                    .or_insert_with(|| span.turn_id.clone());
                output.turns.push(span);
            }
        }
        if let Some(open) = &self.open
            && let Some(cwd) = open.turn.cwd.clone().or_else(|| self.header.cwd.clone())
        {
            let resolved = self.projects.resolve(&cwd, None);
            output.open_turn_project = Some((cwd, Some(resolved.root), resolved.is_protected));
        }
    }

    fn cursor_after(&self, new_offset: u64, is_final: bool) -> FileCursor {
        let path = self.path.to_string_lossy().into_owned();
        if matches!(self.content, Content::Memory(_)) {
            let file_size = std::fs::metadata(self.path).map_or(self.size, |m| m.len());
            return FileCursor {
                path,
                inode: self.inode,
                size: file_size,
                mtime: self.mtime,
                offset: file_size,
                counted_to: file_size,
                last_timestamp: self.last_ts,
            };
        }
        let resume = self
            .open
            .as_ref()
            .map(|o| (o.line_offset, o.last_ts_before));
        let (offset, size, last_timestamp) = match (resume, is_final) {
            (Some((offset, ts)), true) => (offset, self.size, ts),
            (None, true) => (new_offset, self.size, self.last_ts),
            (Some((offset, ts)), false) => (offset, offset, ts),
            (None, false) => (new_offset, new_offset, self.last_ts),
        };
        FileCursor {
            path,
            inode: self.inode,
            size,
            mtime: self.mtime,
            offset,
            counted_to: new_offset.max(self.counted_to),
            last_timestamp,
        }
    }

    fn rollout_state(&self) -> RolloutState {
        RolloutState {
            thread_id: self.header.thread_id.clone(),
            root_id: self.header.root_id.clone(),
            is_subagent: self.header.is_subagent,
            inode: self.inode,
            written_ms: self.mtime_ms,
            turn_open: self.role == RolloutRole::Root
                && self.open.as_ref().is_some_and(|o| o.turn.is_turn),
            old_format: !self.any_record && !self.header.writes_records(),
        }
    }

    pub fn next_chunk(&mut self) -> Result<Option<(FileCursor, ParsedOutput)>> {
        if self.finished {
            return Ok(None);
        }
        let mut lines = ChunkLines::open(
            &mut self.content,
            Vec::new(),
            self.offset,
            self.size,
            self.chunk_bytes,
        )?;
        let mut output = ParsedOutput {
            versions: self.header.cli_version.iter().cloned().collect(),
            ..ParsedOutput::default()
        };
        let mut finished: Vec<CodexTurn> = Vec::new();
        let earliest = self.read_lines(&mut lines, &mut output, &mut finished)?;
        let new_offset = lines.next_line_at();
        let is_final = lines.is_final();
        self.emit_turns(finished, is_final, &mut output);
        output.origin = SessionOrigin {
            first_line_ms: earliest,
            birth_ms: if self.role == RolloutRole::Root {
                self.birth_ms
            } else {
                None
            },
        };
        let cursor = self.cursor_after(new_offset, is_final);
        if is_final {
            output.rollout = Some(self.rollout_state());
        }
        if let Some((_, windows)) = self.latest_quota.take() {
            output.quota_windows = windows;
        }
        self.offset = new_offset;
        self.counted_to = self.counted_to.max(new_offset);
        self.finished = is_final;
        Ok(Some((cursor, output)))
    }
}
