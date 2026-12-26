use crate::index::{CURRENT_READER_VERSION, JournalEntry, SessionOrigin, TurnSpan};
use crate::model::{FileCursor, Usage};
use crate::price::PriceTable;
use crate::project::{ProjectCache, ProjectResolver};
use crate::query::epoch_ms_to_utc_date;
use crate::source::chunk_lines::ChunkLines;
use crate::source::fields::{Fields, Pick, read_fields};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;

const LINE_FIELDS: Fields = &[
    ("type", Pick::All),
    ("timestamp", Pick::All),
    ("version", Pick::All),
    ("cwd", Pick::All),
    ("promptId", Pick::All),
    ("requestId", Pick::All),
    ("isSidechain", Pick::All),
    ("isMeta", Pick::All),
    ("isCompactSummary", Pick::All),
    ("toolUseResult", Pick::Exists),
    ("turnPosition", Pick::Of(&[("promptIndex", Pick::All)])),
    (
        "serverClassifierContext",
        Pick::Of(&[(
            "context",
            Pick::Of(&[("git_state", Pick::Of(&[("root", Pick::All)]))]),
        )]),
    ),
    (
        "message",
        Pick::Of(&[
            ("id", Pick::All),
            ("model", Pick::All),
            ("usage", Pick::Of(USAGE_FIELDS)),
            (
                "content",
                Pick::Of(&[("type", Pick::All), ("text", Pick::All)]),
            ),
        ]),
    ),
    ("modelUsage", Pick::All),
    ("totalCostUSD", Pick::All),
];
const USAGE_FIELDS: Fields = &[
    ("input_tokens", Pick::All),
    ("output_tokens", Pick::All),
    ("cache_read_input_tokens", Pick::All),
    ("cache_creation_input_tokens", Pick::All),
    (
        "cache_creation",
        Pick::Of(&[
            ("ephemeral_5m_input_tokens", Pick::All),
            ("ephemeral_1h_input_tokens", Pick::All),
        ]),
    ),
];

fn days_from_civil(mut y: i64, m: i64, d: i64) -> i64 {
    y -= i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[must_use]
#[allow(clippy::many_single_char_names)]
pub fn parse_iso_timestamp(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> {
        std::str::from_utf8(&b[from..to]).ok()?.parse().ok()
    };
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, se) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let mut ms = 0i64;
    if b.len() > 20 && b[19] == b'.' {
        let mut scale = 100;
        for &c in &b[20..] {
            if !c.is_ascii_digit() {
                break;
            }
            ms += i64::from(c - b'0') * scale;
            scale /= 10;
        }
    }
    Some((((days_from_civil(y, mo, d) * 24 + h) * 60 + mi) * 60 + se) * 1000 + ms)
}

#[must_use]
pub fn extract_prompt_line(content: &str, max_len: usize) -> String {
    let line = if let Some(idx) = content.find(['\r', '\n', '\u{0085}', '\u{2028}', '\u{2029}']) {
        &content[..idx]
    } else {
        content
    };

    let mut cleaned = String::with_capacity(line.len());
    for c in line.chars() {
        if ('\u{202A}'..='\u{202E}').contains(&c) || ('\u{2066}'..='\u{2069}').contains(&c) {
            continue;
        }
        if c == '\u{200D}'
            || ('\u{FE00}'..='\u{FE0F}').contains(&c)
            || ('\u{E0100}'..='\u{E01EF}').contains(&c)
        {
            cleaned.push(c);
            continue;
        }
        if c == '\t' || c.is_control() {
            cleaned.push(' ');
            continue;
        }
        cleaned.push(c);
    }

    let trimmed = cleaned.trim();
    let mut total_chars = 0;
    let mut cut_idx = 0;
    for (idx, cluster) in trimmed.grapheme_indices(true) {
        let count = cluster.chars().count();
        if total_chars + count > max_len {
            break;
        }
        total_chars += count;
        cut_idx = idx + cluster.len();
    }
    trimmed[..cut_idx].trim_end().to_string()
}

fn extract_text_from_content(content_val: Option<&Value>) -> Option<String> {
    let val = content_val?;
    if let Some(s) = val.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = val.as_array() {
        let mut text = String::new();
        for item in arr {
            if item.get("type").and_then(Value::as_str) == Some("text")
                && let Some(t) = item.get("text").and_then(Value::as_str)
            {
                text.push_str(t);
                text.push('\n');
            }
        }
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostStateRun {
    pub timestamp: Option<i64>,
    pub file_mtime_ms: i64,
    pub model_usage: HashMap<String, Usage>,
    pub model_cost_usd: HashMap<String, f64>,
    pub total_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedOutput {
    pub journal_entries: Vec<JournalEntry>,
    pub turns: Vec<TurnSpan>,
    pub origin: SessionOrigin,
    pub prompt_to_turn: HashMap<String, String>,
    pub versions: Vec<String>,
    pub turns_count: usize,
    pub has_usage: bool,
    pub malformed_lines: u64,
    pub parse_errors: Vec<(u64, String)>,
    pub cost_states: Vec<CostStateRun>,
    pub open_turn_project: Option<(String, Option<String>, bool)>,
    pub rollout: Option<crate::source::codex::reader::RolloutState>,
    pub quota_windows: Vec<crate::quota::QuotaWindow>,
}

#[derive(Debug, Clone)]
struct TurnTracker {
    turn_id: String,
    prompt_id: Option<String>,
    prompt_line: Option<String>,
    timestamps: Vec<i64>,
    model: String,
    is_long_context: bool,
    cwd: Option<String>,
    project_root: Option<String>,
    is_protected: bool,
}

pub fn parse_claude_file(
    path: &Path,
    data_folder: &str,
    session_id: &str,
    is_subagent_file: bool,
    cursor: Option<&FileCursor>,
) -> Result<Option<(FileCursor, ParsedOutput)>> {
    parse_claude_file_with_fs(
        path,
        data_folder,
        session_id,
        is_subagent_file,
        cursor,
        &crate::project::OsFileSystem,
    )
}

pub const WHOLE_FILE: u64 = u64::MAX;

#[must_use]
pub fn read_error_kind(error: &serde_json::Error) -> &'static str {
    match error.classify() {
        serde_json::error::Category::Eof => "line cut off",
        serde_json::error::Category::Syntax => "not valid JSON",
        serde_json::error::Category::Data => "unexpected value",
        serde_json::error::Category::Io => "could not read",
    }
}

struct OpenTurn {
    tracker: TurnTracker,
    line_offset: u64,
    last_ts_before: Option<i64>,
}

pub struct ClaudeFileReader<'a, FS: crate::project::FileSystem> {
    path: &'a Path,
    data_folder: &'a str,
    session_id: &'a str,
    is_subagent_file: bool,
    file: File,
    inode: u64,
    size: u64,
    mtime: i64,
    birth_ms: Option<i64>,
    offset: u64,
    counted_to: u64,
    chunk_bytes: u64,
    buffer: Vec<u8>,
    line_number: u64,
    last_ts: Option<i64>,
    current_prompt_id: Option<String>,
    prompt_mark: Option<(u64, Option<i64>)>,
    open_turn: Option<OpenTurn>,
    turns_opened: usize,
    pending_runs: Vec<CostStateRun>,
    mapped_prompts: HashSet<String>,
    projects: ProjectResolver<'a, FS>,
    finished: bool,
}

#[allow(clippy::similar_names, clippy::too_many_lines)]
impl<'a, FS: crate::project::FileSystem> ClaudeFileReader<'a, FS> {
    pub fn open(
        path: &'a Path,
        data_folder: &'a str,
        session_id: &'a str,
        is_subagent_file: bool,
        cursor: Option<&FileCursor>,
        fs: &'a FS,
        chunk_bytes: u64,
    ) -> Result<Option<Self>> {
        let metadata = std::fs::metadata(path)
            .with_context(|| format!("reading metadata for {}", path.display()))?;

        #[cfg(unix)]
        let (inode, mtime) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.ino(), metadata.mtime())
        };
        #[cfg(not(unix))]
        let (inode, mtime) = (
            0u64,
            metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64),
        );

        let size = metadata.len();
        let birth_ms = if is_subagent_file {
            None
        } else {
            metadata
                .created()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_millis()).ok())
        };

        let mut offset = 0u64;
        let mut counted_to = 0u64;
        let mut last_ts: Option<i64> = None;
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

        let file = File::open(path).with_context(|| format!("opening file {}", path.display()))?;
        Ok(Some(Self {
            path,
            data_folder,
            session_id,
            is_subagent_file,
            file,
            inode,
            size,
            mtime,
            birth_ms,
            offset,
            counted_to,
            chunk_bytes: chunk_bytes.max(1),
            buffer: Vec::new(),
            line_number: 0,
            last_ts,
            current_prompt_id: None,
            prompt_mark: None,
            open_turn: None,
            turns_opened: 0,
            pending_runs: Vec::new(),
            mapped_prompts: HashSet::new(),
            projects: ProjectResolver::new(fs, Path::new(data_folder).parent()),
            finished: false,
        }))
    }

    pub fn set_protected_access(&mut self, access: &'a crate::project::ProtectedAccess) {
        self.projects.set_protected_access(access);
    }

    pub fn share_project_cache(&mut self, cache: &'a ProjectCache) {
        self.projects.share_cache(cache);
    }

    #[must_use]
    pub fn bytes_left(&self) -> u64 {
        self.size.saturating_sub(self.offset)
    }

    #[must_use]
    pub fn position(&self) -> (u64, u64) {
        (self.inode, self.size)
    }

    pub fn next_chunk(&mut self) -> Result<Option<(FileCursor, ParsedOutput)>> {
        if self.finished {
            return Ok(None);
        }
        let mut lines = ChunkLines::open(
            &mut self.file,
            std::mem::take(&mut self.buffer),
            self.offset,
            self.size,
            self.chunk_bytes,
        )?;

        let session_id = self.session_id;
        let data_folder = self.data_folder;
        let is_subagent_file = self.is_subagent_file;
        let mut output = ParsedOutput {
            cost_states: std::mem::take(&mut self.pending_runs),
            ..ParsedOutput::default()
        };
        let mut runs_waiting_for_time: Vec<usize> = (0..output.cost_states.len()).collect();
        let mut last_ts = self.last_ts;
        let mut current_prompt_id = self.current_prompt_id.take();
        let mut prompt_mark = self.prompt_mark;
        let mut turns: Vec<TurnTracker> = Vec::new();
        let mut turn_marks: Vec<(u64, Option<i64>)> = Vec::new();
        let mut current_turn_idx: Option<usize> = None;
        if let Some(open) = self.open_turn.take() {
            turns.push(open.tracker);
            turn_marks.push((open.line_offset, open.last_ts_before));
            current_turn_idx = Some(0);
        }
        let carried_turns = turns.len();
        let mut turns_opened = self.turns_opened;
        let mut line_number = self.line_number;
        let mut line_start = self.offset;

        let mut uncount_from: Option<(u64, usize)> = None;
        let mut earliest: Option<i64> = None;
        while let Some(raw_line) = lines.next(&mut self.file)? {
            if let Some((malformed, errors)) = uncount_from.take() {
                output.malformed_lines = malformed;
                output.parse_errors.truncate(errors);
            }
            if line_start < self.counted_to {
                uncount_from = Some((output.malformed_lines, output.parse_errors.len()));
            }
            line_number += 1;
            let this_line_start = line_start;
            line_start += raw_line.len() as u64 + 1;
            let line_start = this_line_start;
            let last_ts_before_line = last_ts;
            let mut line = raw_line;
            if let [rest @ .., b'\r'] = line {
                line = rest;
            }
            if line.is_empty() {
                continue;
            }

            let parsed = match read_fields(line, LINE_FIELDS) {
                Ok(v) => v,
                Err(e) => {
                    output.malformed_lines += 1;
                    output
                        .parse_errors
                        .push((line_number, read_error_kind(&e).to_string()));
                    continue;
                }
            };

            if let Some(v) = parsed.get("version").and_then(Value::as_str)
                && !output.versions.contains(&v.to_string())
            {
                output.versions.push(v.to_string());
            }

            let Some(kind) = parsed.get("type").and_then(Value::as_str) else {
                continue;
            };

            let ts_str = parsed.get("timestamp").and_then(Value::as_str);
            let ts = ts_str.and_then(parse_iso_timestamp);
            if let Some(t) = ts {
                earliest = Some(earliest.map_or(t, |e: i64| e.min(t)));
                last_ts = Some(t);
                for run_idx in runs_waiting_for_time.drain(..) {
                    output.cost_states[run_idx].timestamp = Some(t);
                }
            }

            match kind {
                "user" => {
                    if ts.is_none() {
                        output.malformed_lines += 1;
                    }

                    let pid = parsed
                        .get("promptId")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if pid.is_some() {
                        current_prompt_id.clone_from(&pid);
                        prompt_mark = Some((line_start, last_ts_before_line));
                    }

                    let is_sub = is_subagent_file
                        || parsed
                            .get("isSidechain")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);

                    let tool_use_result = parsed.get("toolUseResult");
                    let is_meta = parsed
                        .get("isMeta")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let is_compact = parsed
                        .get("isCompactSummary")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let content_text = extract_text_from_content(
                        parsed.get("message").and_then(|m| m.get("content")),
                    );

                    let prompt_index = parsed
                        .get("turnPosition")
                        .and_then(|tp| tp.get("promptIndex"))
                        .and_then(Value::as_u64);

                    let opens_turn = if is_sub {
                        false
                    } else if let Some(pi) = prompt_index {
                        let expected_id = format!("{session_id}:t{pi}");
                        turns.last().is_none_or(|t| t.turn_id != expected_id)
                    } else {
                        tool_use_result.is_none()
                            && !is_meta
                            && !is_compact
                            && content_text.is_some()
                    };

                    if opens_turn {
                        let pi_str = prompt_index
                            .map_or_else(|| turns_opened.to_string(), |pi| pi.to_string());
                        let turn_id = format!("{session_id}:t{pi_str}");
                        let prompt_line =
                            content_text.as_deref().map(|t| extract_prompt_line(t, 200));

                        if let Some(ref p) = pid {
                            output
                                .prompt_to_turn
                                .entry(p.clone())
                                .or_insert_with(|| turn_id.clone());
                        }

                        let cwd = parsed
                            .get("cwd")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let git_state_root = parsed
                            .get("serverClassifierContext")
                            .and_then(|c| c.get("context"))
                            .and_then(|c| c.get("git_state"))
                            .and_then(|g| g.get("root"))
                            .and_then(Value::as_str);

                        let (project_root, is_protected) = if let Some(ref cwd_str) = cwd {
                            let resolved = self.projects.resolve(cwd_str, git_state_root);
                            (Some(resolved.root), resolved.is_protected)
                        } else {
                            (None, false)
                        };

                        let mut timestamps = Vec::new();
                        if let Some(t) = ts {
                            timestamps.push(t);
                        }

                        turns.push(TurnTracker {
                            turn_id,
                            prompt_id: pid.clone(),
                            prompt_line,
                            timestamps,
                            model: "unknown".to_string(),
                            is_long_context: false,
                            cwd,
                            project_root,
                            is_protected,
                        });
                        turn_marks.push((line_start, last_ts_before_line));
                        turns_opened += 1;
                        current_turn_idx = Some(turns.len() - 1);
                    } else if !is_sub {
                        if let (Some(p), Some(idx)) = (&pid, current_turn_idx) {
                            output
                                .prompt_to_turn
                                .entry(p.clone())
                                .or_insert_with(|| turns[idx].turn_id.clone());
                        }
                        if let (Some(t), Some(idx)) = (ts, current_turn_idx) {
                            turns[idx].timestamps.push(t);
                        }
                        if let Some(idx) = current_turn_idx
                            && turns[idx].cwd.is_none()
                        {
                            let cwd = parsed
                                .get("cwd")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            let git_state_root = parsed
                                .get("serverClassifierContext")
                                .and_then(|c| c.get("context"))
                                .and_then(|c| c.get("git_state"))
                                .and_then(|g| g.get("root"))
                                .and_then(Value::as_str);
                            if let Some(ref cwd_str) = cwd {
                                let resolved = self.projects.resolve(cwd_str, git_state_root);
                                turns[idx].cwd = cwd;
                                turns[idx].project_root = Some(resolved.root);
                                turns[idx].is_protected = resolved.is_protected;
                            }
                        }
                    }
                }
                "assistant" => {
                    if ts.is_none() || parsed.get("message").is_none() {
                        output.malformed_lines += 1;
                    }

                    let Some(msg) = parsed.get("message") else {
                        continue;
                    };

                    let model = msg
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    if model == "<synthetic>" {
                        continue;
                    }

                    let message_id = match msg.get("id").and_then(Value::as_str) {
                        Some(id) if !id.is_empty() => id.to_string(),
                        _ => continue,
                    };

                    let usage = msg.get("usage");
                    let input_tokens = usage
                        .and_then(|u| u.get("input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let output_tokens = usage
                        .and_then(|u| u.get("output_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let cache_read_tokens = usage
                        .and_then(|u| u.get("cache_read_input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);

                    let cc = usage.and_then(|u| u.get("cache_creation"));
                    let cache_creation_5m = cc
                        .and_then(|c| c.get("ephemeral_5m_input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let cache_creation_1h = cc
                        .and_then(|c| c.get("ephemeral_1h_input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);

                    let total_cc = usage
                        .and_then(|u| u.get("cache_creation_input_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);

                    let cache_creation_5m = if cache_creation_5m == 0 && cache_creation_1h == 0 {
                        total_cc
                    } else {
                        cache_creation_5m
                    };

                    if input_tokens > 0
                        || output_tokens > 0
                        || cache_read_tokens > 0
                        || cache_creation_5m > 0
                        || cache_creation_1h > 0
                    {
                        output.has_usage = true;
                    }

                    let req_ts = ts.unwrap_or(0);
                    let block_start_utc = (req_ts / 900_000) * 900_000;
                    let is_sub = is_subagent_file
                        || parsed
                            .get("isSidechain")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);

                    let turn_id = if is_sub {
                        current_prompt_id.as_ref().map_or_else(
                            || format!("{session_id}:subagent"),
                            |p| format!("{session_id}:p:{p}"),
                        )
                    } else {
                        current_turn_idx.map_or_else(
                            || format!("{session_id}:t0"),
                            |idx| turns[idx].turn_id.clone(),
                        )
                    };

                    let cwd = parsed
                        .get("cwd")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let request_project = cwd.as_deref().map(|c| self.projects.resolve(c, None));
                    let request_id = parsed
                        .get("requestId")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let req_usage = Usage {
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        cache_creation_5m,
                        cache_creation_1h,
                    };
                    let request_date = epoch_ms_to_utc_date(req_ts);
                    let is_long_context =
                        PriceTable::embedded().is_long_context(model, &request_date, &req_usage);

                    output.journal_entries.push(JournalEntry {
                        message_id,
                        request_id,
                        session_id: session_id.to_string(),
                        turn_id,
                        prompt_id: current_prompt_id.clone(),
                        model: model.to_string(),
                        is_subagent: is_sub,
                        is_long_context,
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        cache_creation_5m,
                        cache_creation_1h,
                        timestamp: req_ts,
                        block_start_utc,
                        cwd,
                        is_protected: request_project.as_ref().is_some_and(|p| p.is_protected),
                        project_root: request_project.map(|p| p.root),
                        data_folder: data_folder.to_string(),
                        reader_version: CURRENT_READER_VERSION,
                    });

                    if let Some(idx) = current_turn_idx
                        && !is_sub
                    {
                        turns[idx].model = model.to_string();
                        turns[idx].is_long_context = is_long_context;
                        if let Some(t) = ts {
                            turns[idx].timestamps.push(t);
                        }
                    }
                }
                "cost-state" => {
                    let has_mu = parsed.get("modelUsage").is_some();
                    let has_cost = parsed.get("totalCostUSD").is_some();
                    if !has_mu && !has_cost {
                        output.malformed_lines += 1;
                        continue;
                    }
                    if is_subagent_file {
                        continue;
                    }
                    let mut model_usage = HashMap::new();
                    let mut model_cost_usd = HashMap::new();
                    if let Some(obj) = parsed.get("modelUsage").and_then(Value::as_object) {
                        for (model_name, mu) in obj {
                            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                            let get_u64 = |key: &str| -> u64 {
                                mu.get(key)
                                    .and_then(Value::as_u64)
                                    .or_else(|| {
                                        mu.get(key).and_then(Value::as_f64).and_then(|f| {
                                            if f >= 0.0 { Some(f as u64) } else { None }
                                        })
                                    })
                                    .unwrap_or(0)
                            };
                            let in_tok = get_u64("inputTokens");
                            let out_tok = get_u64("outputTokens");
                            let cr_tok = get_u64("cacheReadInputTokens");
                            let c5_tok = get_u64("cacheCreationEphemeral5mInputTokens");
                            let c1_tok = get_u64("cacheCreationEphemeral1hInputTokens");
                            let total_cc = get_u64("cacheCreationInputTokens");
                            let c5m = if c5_tok == 0 && c1_tok == 0 {
                                total_cc
                            } else {
                                c5_tok
                            };
                            let cost_usd = mu.get("costUSD").and_then(Value::as_f64).unwrap_or(0.0);
                            let u = Usage {
                                input_tokens: in_tok,
                                output_tokens: out_tok,
                                cache_read_tokens: cr_tok,
                                cache_creation_5m: c5m,
                                cache_creation_1h: c1_tok,
                            };
                            if !u.is_empty() {
                                output.has_usage = true;
                            }
                            model_usage.insert(model_name.clone(), u);
                            model_cost_usd.insert(model_name.clone(), cost_usd);
                        }
                    }
                    let total_cost_usd = parsed.get("totalCostUSD").and_then(Value::as_f64);
                    if last_ts.is_none() {
                        runs_waiting_for_time.push(output.cost_states.len());
                    }
                    output.cost_states.push(CostStateRun {
                        timestamp: last_ts,
                        file_mtime_ms: self.mtime.saturating_mul(1000),
                        model_usage,
                        model_cost_usd,
                        total_cost_usd,
                    });
                }
                _ => {}
            }
        }

        if let Some((malformed, errors)) = uncount_from {
            output.malformed_lines = malformed;
            output.parse_errors.truncate(errors);
        }
        let new_offset = lines.next_line_at();
        let is_final = lines.is_final();
        output.turns_count = turns.len() - carried_turns;
        output.origin = SessionOrigin {
            first_line_ms: earliest,
            birth_ms: self.birth_ms,
        };

        if !is_final {
            if !runs_waiting_for_time.is_empty() {
                self.pending_runs = std::mem::take(&mut output.cost_states);
            }
            if let (Some(tracker), Some((line_offset, last_ts_before))) =
                (turns.pop(), turn_marks.pop())
            {
                output.open_turn_project = tracker
                    .cwd
                    .clone()
                    .map(|cwd| (cwd, tracker.project_root.clone(), tracker.is_protected));
                self.open_turn = Some(OpenTurn {
                    tracker,
                    line_offset,
                    last_ts_before,
                });
            }
        }

        for tracker in turns {
            if tracker.timestamps.is_empty() {
                continue;
            }
            output.turns.push(TurnSpan {
                agent: "Claude Code".to_string(),
                session_id: session_id.to_string(),
                turn_id: tracker.turn_id,
                prompt_id: tracker.prompt_id,
                prompt_line: tracker.prompt_line,
                timestamps: tracker.timestamps,
                model: tracker.model,
                is_long_context: tracker.is_long_context,
                cwd: tracker.cwd,
                project_root: tracker.project_root,
                is_protected: tracker.is_protected,
                data_folder: data_folder.to_string(),
                reader_version: CURRENT_READER_VERSION,
            });
        }

        let resume_at = [
            self.open_turn
                .as_ref()
                .map(|open| (open.line_offset, open.last_ts_before)),
            prompt_mark,
        ]
        .into_iter()
        .flatten()
        .min_by_key(|(offset, _)| *offset);
        let (cursor_offset, cursor_size, cursor_ts) = match (resume_at, is_final) {
            (_, true) => (new_offset, self.size, last_ts),
            (Some((offset, ts)), false) => (offset, offset, ts),
            (None, false) => (new_offset, new_offset, last_ts),
        };
        let new_cursor = FileCursor {
            path: self.path.to_string_lossy().to_string(),
            inode: self.inode,
            size: cursor_size,
            mtime: self.mtime,
            offset: cursor_offset,
            counted_to: new_offset.max(self.counted_to),
            last_timestamp: cursor_ts,
        };

        self.offset = new_offset;
        self.line_number = line_number;
        self.last_ts = last_ts;
        self.current_prompt_id = current_prompt_id;
        self.prompt_mark = prompt_mark;
        self.turns_opened = turns_opened;
        self.finished = is_final;
        self.buffer = lines.into_buffer();
        output
            .prompt_to_turn
            .retain(|pid, _| self.mapped_prompts.insert(pid.clone()));

        Ok(Some((new_cursor, output)))
    }
}

pub fn parse_claude_file_with_fs<FS: crate::project::FileSystem>(
    path: &Path,
    data_folder: &str,
    session_id: &str,
    is_subagent_file: bool,
    cursor: Option<&FileCursor>,
    fs: &FS,
) -> Result<Option<(FileCursor, ParsedOutput)>> {
    let Some(mut reader) = ClaudeFileReader::open(
        path,
        data_folder,
        session_id,
        is_subagent_file,
        cursor,
        fs,
        WHOLE_FILE,
    )?
    else {
        return Ok(None);
    };
    reader.next_chunk()
}
