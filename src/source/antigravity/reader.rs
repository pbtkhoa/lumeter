use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::index::{CURRENT_READER_VERSION, JournalEntry, SessionOrigin, TurnSpan};
use crate::model::{FileCursor, Usage};
use crate::price::PriceTable;
use crate::project::{FileSystem, ProjectCache, ProjectResolver, ProtectedAccess};
use crate::query::epoch_ms_to_utc_date;
use crate::quota::QuotaWindow;
use crate::quota::antigravity::parse_quota_exhausted;
use crate::source::claude::parser::{
    ParsedOutput, extract_prompt_line, parse_iso_timestamp, read_error_kind,
};
use crate::source::codex::header::RolloutHeader;
use crate::source::codex::reader::{RolloutRole, RolloutState};

pub const AGENT: &str = "Antigravity";
pub const UNKNOWN_MODEL: &str = "unknown";
const PROMPT_LINE_CHARS: usize = 200;
const BLOCK_MS: i64 = 900_000;
const USER_INPUT: &str = "USER_INPUT";
const USER_EXPLICIT: &str = "USER_EXPLICIT";
const PLANNER_RESPONSE: &str = "PLANNER_RESPONSE";
const CHECKPOINT: &str = "CHECKPOINT";
const TOKEN_FIELDS: [&str; 3] = ["input_tokens", "output_tokens", "cache_read_tokens"];
const REQUEST_OPEN: &str = "<USER_REQUEST>";
const REQUEST_CLOSE: &str = "</USER_REQUEST>";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentTurn {
    pub started_ms: i64,
    pub key: String,
}

#[must_use]
pub fn turn_key(step_index: Option<u64>, started_ms: i64) -> String {
    match step_index {
        Some(step) => format!("{step}@{started_ms}"),
        None => format!("@{started_ms}"),
    }
}

fn prompt_start(value: &Value) -> Option<(Option<u64>, i64)> {
    let is_prompt = value.get("type").and_then(Value::as_str) == Some(USER_INPUT)
        && value.get("source").and_then(Value::as_str) == Some(USER_EXPLICIT);
    if !is_prompt {
        return None;
    }
    let started = value
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(parse_iso_timestamp)?;
    Some((value.get("step_index").and_then(Value::as_u64), started))
}

#[must_use]
pub fn parent_turns(root_transcript: &Path) -> Vec<ParentTurn> {
    let Ok(bytes) = std::fs::read(root_transcript) else {
        return Vec::new();
    };
    let marker = memchr::memmem::Finder::new(USER_INPUT.as_bytes());
    bytes
        .split(|&b| b == b'\n')
        .filter(|line| marker.find(line).is_some())
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter_map(|value| prompt_start(&value))
        .map(|(step, started_ms)| ParentTurn {
            started_ms,
            key: turn_key(step, started_ms),
        })
        .collect()
}

fn first_line_ms(path: &Path) -> Option<i64> {
    let mut line = String::new();
    BufReader::new(File::open(path).ok()?)
        .read_line(&mut line)
        .ok()?;
    let value: Value = serde_json::from_str(&line).ok()?;
    value
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(parse_iso_timestamp)
}

fn joined_turn(parents: &[ParentTurn], started_ms: i64) -> Option<String> {
    parents
        .iter()
        .filter(|turn| turn.started_ms <= started_ms)
        .max_by_key(|turn| turn.started_ms)
        .map(|turn| turn.key.clone())
}

#[must_use]
pub fn prompt_line_of(content: &str) -> Option<String> {
    let request = content
        .find(REQUEST_OPEN)
        .map_or(content, |start| &content[start + REQUEST_OPEN.len()..]);
    let request = request
        .find(REQUEST_CLOSE)
        .map_or(request, |end| &request[..end]);
    let line = request
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let line = extract_prompt_line(line, PROMPT_LINE_CHARS);
    (!line.is_empty()).then_some(line)
}

fn is_answer(value: &Value, kind: &str) -> bool {
    let status = value.get("status").and_then(Value::as_str);
    if status == Some("ERROR") {
        return true;
    }
    kind == PLANNER_RESPONSE
        && status == Some("DONE")
        && value
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
}

enum Tokens {
    None,
    Malformed,
    Usage(Usage),
}

fn read_tokens(value: &Value) -> Tokens {
    if !TOKEN_FIELDS.iter().any(|field| value.get(field).is_some()) {
        return Tokens::None;
    }
    let mut counts = [0u64; 3];
    for (slot, field) in counts.iter_mut().zip(TOKEN_FIELDS) {
        match value.get(field) {
            None | Some(Value::Null) => {}
            Some(found) => match found.as_u64() {
                Some(n) => *slot = n,
                None => return Tokens::Malformed,
            },
        }
    }
    Tokens::Usage(Usage {
        input_tokens: counts[0],
        output_tokens: counts[1],
        cache_read_tokens: counts[2],
        cache_creation_5m: 0,
        cache_creation_1h: 0,
    })
}

#[derive(Debug, Clone, Default)]
struct Turn {
    key: String,
    prompt_line: Option<String>,
    timestamps: Vec<i64>,
    model: Option<String>,
    is_long_context: bool,
}

struct OpenTurn {
    turn: Turn,
    line_offset: u64,
    last_ts_before: Option<i64>,
}

pub struct AntigravityFileReader<'a, FS: FileSystem> {
    path: &'a Path,
    data_folder: &'a str,
    session_id: &'a str,
    header: &'a RolloutHeader,
    role: RolloutRole,
    file: File,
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
    open: Option<OpenTurn>,
    answered: bool,
    subagent_turn: Option<String>,
    exhausted_quota: Vec<QuotaWindow>,
    projects: ProjectResolver<'a, FS>,
    finished: bool,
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

impl<'a, FS: FileSystem> AntigravityFileReader<'a, FS> {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        path: &'a Path,
        data_folder: &'a str,
        session_id: &'a str,
        header: &'a RolloutHeader,
        role: RolloutRole,
        root_transcript: Option<&Path>,
        cursor: Option<&FileCursor>,
        fs: &'a FS,
        chunk_bytes: u64,
    ) -> Result<Option<Self>> {
        let metadata = std::fs::metadata(path)
            .with_context(|| format!("reading metadata for {}", path.display()))?;
        let (inode, mtime, mtime_ms, birth_ms) = file_times(&metadata);
        let size = metadata.len();

        let mut offset = 0u64;
        let mut counted_to = 0u64;
        let mut last_ts = None;
        if let Some(c) = cursor {
            if c.inode == inode && c.size == size && c.mtime == mtime {
                return Ok(None);
            }
            if c.inode == inode && size >= c.size {
                offset = c.offset;
                counted_to = c.counted_to;
                last_ts = c.last_timestamp;
            }
        }

        let subagent_turn = match (&role, root_transcript) {
            (RolloutRole::Subagent { .. }, Some(root)) => {
                first_line_ms(path).and_then(|started| joined_turn(&parent_turns(root), started))
            }
            _ => None,
        };
        let file = File::open(path).with_context(|| format!("opening file {}", path.display()))?;
        Ok(Some(Self {
            path,
            data_folder,
            session_id,
            header,
            role,
            file,
            inode,
            size,
            mtime,
            mtime_ms,
            birth_ms,
            offset,
            counted_to,
            chunk_bytes: chunk_bytes.max(1),
            line_number: 0,
            last_ts,
            open: None,
            answered: false,
            subagent_turn,
            exhausted_quota: Vec::new(),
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

    fn read_chunk(&mut self, buffer: &mut Vec<u8>) -> Result<bool> {
        buffer.clear();
        self.file.seek(SeekFrom::Start(self.offset))?;
        loop {
            let read_so_far = buffer.len() as u64;
            let left = self.size.saturating_sub(self.offset + read_so_far);
            if left == 0 {
                return Ok(true);
            }
            let want = left.min(self.chunk_bytes);
            let before = buffer.len();
            (&mut self.file).take(want).read_to_end(buffer)?;
            if buffer.len() == before {
                return Ok(true);
            }
            if memchr::memchr(b'\n', &buffer[before..]).is_some() {
                return Ok(self.offset + buffer.len() as u64 >= self.size);
            }
        }
    }

    fn session_turn_id(&self, key: &str) -> String {
        format!("{}:{key}", self.session_id)
    }

    fn background_turn_id(&self) -> String {
        format!("{}:background:{}", self.session_id, self.header.thread_id)
    }

    fn resolved_project(&mut self) -> (Option<String>, Option<String>, bool) {
        let cwd = self.header.cwd.clone();
        let resolved = cwd.as_deref().map(|c| self.projects.resolve(c, None));
        let is_protected = resolved.as_ref().is_some_and(|r| r.is_protected);
        (cwd, resolved.map(|r| r.root), is_protected)
    }

    fn turn_span(&mut self, turn: Turn) -> Option<TurnSpan> {
        if turn.timestamps.is_empty() || self.role != RolloutRole::Root {
            return None;
        }
        let (cwd, project_root, is_protected) = self.resolved_project();
        Some(TurnSpan {
            agent: AGENT.to_string(),
            session_id: self.session_id.to_string(),
            turn_id: self.session_turn_id(&turn.key),
            prompt_id: Some(turn.key),
            prompt_line: turn.prompt_line,
            timestamps: turn.timestamps,
            model: turn.model.unwrap_or_else(|| UNKNOWN_MODEL.to_string()),
            is_long_context: turn.is_long_context,
            cwd,
            is_protected,
            project_root,
            data_folder: self.data_folder.to_string(),
            reader_version: CURRENT_READER_VERSION,
        })
    }

    fn entry_turn(&self) -> (String, Option<String>, bool) {
        match &self.role {
            RolloutRole::Root => match &self.open {
                Some(open) => (
                    self.session_turn_id(&open.turn.key),
                    Some(open.turn.key.clone()),
                    false,
                ),
                None => (self.background_turn_id(), None, false),
            },
            RolloutRole::Subagent { .. } => match &self.subagent_turn {
                Some(key) => (self.session_turn_id(key), Some(key.clone()), true),
                None => (self.background_turn_id(), None, false),
            },
            RolloutRole::Orphan => (self.background_turn_id(), None, false),
        }
    }

    fn request_entry(&mut self, value: &Value, usage: &Usage, timestamp: i64) -> JournalEntry {
        let model = value
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .unwrap_or(UNKNOWN_MODEL)
            .to_string();
        let is_long_context =
            PriceTable::embedded().is_long_context(&model, &epoch_ms_to_utc_date(timestamp), usage);
        if let Some(open) = &mut self.open {
            open.turn.is_long_context |= is_long_context;
            if model != UNKNOWN_MODEL {
                open.turn.model.get_or_insert_with(|| model.clone());
            }
        }
        let step = value
            .get("step_index")
            .and_then(Value::as_u64)
            .map_or_else(|| "-".to_string(), |s| s.to_string());
        let created = value
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let (turn_id, prompt_id, is_subagent) = self.entry_turn();
        let (cwd, project_root, is_protected) = self.resolved_project();
        JournalEntry {
            message_id: format!(
                "antigravity:{}:{step}:{created}:{}:{}:{}",
                self.header.thread_id,
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens
            ),
            request_id: None,
            session_id: self.session_id.to_string(),
            turn_id,
            prompt_id,
            model,
            is_subagent,
            is_long_context,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_creation_5m: 0,
            cache_creation_1h: 0,
            timestamp,
            block_start_utc: (timestamp / BLOCK_MS) * BLOCK_MS,
            cwd,
            is_protected,
            project_root,
            data_folder: self.data_folder.to_string(),
            reader_version: CURRENT_READER_VERSION,
        }
    }

    fn read_line(
        &mut self,
        value: &Value,
        line_start: u64,
        last_ts_before: Option<i64>,
        output: &mut ParsedOutput,
        finished: &mut Vec<Turn>,
    ) {
        let kind = value.get("type").and_then(Value::as_str);
        let created = value.get("created_at").and_then(Value::as_str);
        let (Some(kind), Some(created)) = (kind, created) else {
            output.malformed_lines += 1;
            return;
        };
        let ts = parse_iso_timestamp(created);
        if self.role == RolloutRole::Root
            && let Some((step, started)) = prompt_start(value)
        {
            if let Some(open) = self.open.take() {
                finished.push(open.turn);
            }
            self.answered = false;
            self.open = Some(OpenTurn {
                turn: Turn {
                    key: turn_key(step, started),
                    prompt_line: value
                        .get("content")
                        .and_then(Value::as_str)
                        .and_then(prompt_line_of),
                    ..Turn::default()
                },
                line_offset: line_start,
                last_ts_before,
            });
        }
        match read_tokens(value) {
            Tokens::None => {}
            Tokens::Malformed => output.malformed_lines += 1,
            Tokens::Usage(usage) => {
                if !usage.is_empty() {
                    output.has_usage = true;
                }
                let timestamp = ts.or(self.last_ts).unwrap_or(0);
                let entry = self.request_entry(value, &usage, timestamp);
                output.journal_entries.push(entry);
            }
        }
        if is_answer(value, kind) {
            self.answered = true;
        } else if kind == PLANNER_RESPONSE || kind == CHECKPOINT {
            self.answered = false;
        }
        if let Some(window) = parse_quota_exhausted(value, self.mtime_ms) {
            if let Some(existing) = self
                .exhausted_quota
                .iter_mut()
                .find(|w| w.window_key == window.window_key)
            {
                if window.fetched_at_ms >= existing.fetched_at_ms {
                    *existing = window;
                }
            } else {
                self.exhausted_quota.push(window);
            }
        }
        if let (Some(open), Some(t)) = (&mut self.open, ts) {
            open.turn.timestamps.push(t);
        }
    }

    fn read_lines(
        &mut self,
        lines: &[u8],
        output: &mut ParsedOutput,
        finished: &mut Vec<Turn>,
    ) -> Option<i64> {
        let mut earliest: Option<i64> = None;
        let mut line_start = self.offset;
        for raw in lines.split(|&b| b == b'\n') {
            let this_start = line_start;
            line_start += raw.len() as u64 + 1;
            self.line_number += 1;
            let counted = this_start >= self.counted_to;
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            if raw.is_empty() {
                continue;
            }
            let value: Value = match serde_json::from_slice(raw) {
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
                .get("created_at")
                .and_then(Value::as_str)
                .and_then(parse_iso_timestamp);
            let last_ts_before = self.last_ts;
            if let Some(t) = ts {
                earliest = Some(earliest.map_or(t, |e: i64| e.min(t)));
                self.last_ts = Some(self.last_ts.map_or(t, |last| last.max(t)));
            }
            let malformed_before = output.malformed_lines;
            self.read_line(&value, this_start, last_ts_before, output, finished);
            if !counted {
                output.malformed_lines = malformed_before;
            }
        }
        earliest
    }

    fn emit_turns(&mut self, finished: Vec<Turn>, is_final: bool, output: &mut ParsedOutput) {
        let open_turn = if is_final {
            self.open.as_ref().map(|o| o.turn.clone())
        } else {
            None
        };
        output.turns_count = finished.len() + usize::from(open_turn.is_some());
        for turn in finished.into_iter().chain(open_turn) {
            if let Some(span) = self.turn_span(turn) {
                output
                    .prompt_to_turn
                    .entry(span.prompt_id.clone().unwrap_or_default())
                    .or_insert_with(|| span.turn_id.clone());
                output.turns.push(span);
            }
        }
        if self.open.is_some()
            && let (Some(cwd), project_root, is_protected) = self.resolved_project()
        {
            output.open_turn_project = Some((cwd, project_root, is_protected));
        }
    }

    fn cursor_after(&self, new_offset: u64, is_final: bool) -> FileCursor {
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
            path: self.path.to_string_lossy().into_owned(),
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
            turn_open: self.role == RolloutRole::Root && self.open.is_some() && !self.answered,
            old_format: false,
        }
    }

    pub fn next_chunk(&mut self) -> Result<Option<(FileCursor, ParsedOutput)>> {
        if self.finished {
            return Ok(None);
        }
        let mut buffer = Vec::new();
        let is_final = self.read_chunk(&mut buffer)?;
        let last_newline = memchr::memrchr(b'\n', &buffer);
        let mut output = ParsedOutput {
            versions: self.header.cli_version.iter().cloned().collect(),
            ..ParsedOutput::default()
        };
        let mut finished: Vec<Turn> = Vec::new();
        let (earliest, new_offset) = match last_newline {
            Some(pos) => (
                self.read_lines(&buffer[..pos], &mut output, &mut finished),
                self.offset + pos as u64 + 1,
            ),
            None => (None, self.offset),
        };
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
        output.quota_windows = std::mem::take(&mut self.exhausted_quota);
        self.offset = new_offset;
        self.counted_to = self.counted_to.max(new_offset);
        self.finished = is_final;
        Ok(Some((cursor, output)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_line_comes_from_inside_the_user_request() {
        let content = "<USER_REQUEST>\n\n  Fix the login bug\nmore\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>";
        assert_eq!(
            prompt_line_of(content).as_deref(),
            Some("Fix the login bug")
        );
        assert_eq!(
            prompt_line_of("plain prompt").as_deref(),
            Some("plain prompt")
        );
        assert_eq!(prompt_line_of("<USER_REQUEST>\n</USER_REQUEST>"), None);
    }

    #[test]
    fn a_subagent_joins_the_turn_open_when_it_started() {
        let parents = vec![
            ParentTurn {
                started_ms: 1_000,
                key: "a".into(),
            },
            ParentTurn {
                started_ms: 5_000,
                key: "b".into(),
            },
        ];
        assert_eq!(joined_turn(&parents, 500), None);
        assert_eq!(joined_turn(&parents, 1_000).as_deref(), Some("a"));
        assert_eq!(joined_turn(&parents, 4_999).as_deref(), Some("a"));
        assert_eq!(joined_turn(&parents, 9_000).as_deref(), Some("b"));
    }
}
