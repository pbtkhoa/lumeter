use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use lumeter::index::{AggregateSlice, CURRENT_READER_VERSION, Index, JournalEntry};
use lumeter::model::{Agent, FileCursor, Usage};
use lumeter::price::PriceTable;
use lumeter::query::epoch_ms_to_utc_date;

use crate::plan::{Project, Session, Tracker, Turn, journal_cutoff_ms};

const BLOCK_MS: i64 = 900_000;
const IDLE_GAP_MS: i64 = 300_000;

pub struct DataFolders {
    pub claude: String,
    pub codex: String,
    pub antigravity: String,
}

impl DataFolders {
    fn for_agent(&self, agent: Agent) -> &str {
        match agent {
            Agent::ClaudeCode => &self.claude,
            Agent::CodexCli => &self.codex,
            Agent::Antigravity => &self.antigravity,
        }
    }
}

pub struct Writer<'a> {
    index: &'a mut Index,
    folders: &'a DataFolders,
    table: &'a PriceTable,
    next_id: u64,
}

struct Place<'a> {
    agent: Agent,
    session_id: &'a str,
    cwd: &'a str,
    project: &'a Project,
    data_folder: &'a str,
}

impl<'a> Writer<'a> {
    pub fn new(index: &'a mut Index, folders: &'a DataFolders) -> Self {
        Self {
            index,
            folders,
            table: PriceTable::embedded(),
            next_id: 0,
        }
    }

    pub fn write_session(&mut self, session: &Session, project: &Project) -> Result<()> {
        let place = Place {
            agent: session.agent,
            session_id: &session.id,
            cwd: &session.cwd,
            project,
            data_folder: self.folders.for_agent(session.agent),
        };
        let file_stem = format!(
            "{}/projects/{}/{}",
            place.data_folder,
            slug(&session.cwd),
            session.id
        );

        let mut main_slices = Vec::new();
        let mut main_entries = Vec::new();
        for turn in &session.turns {
            if let Some(main) = turn.trackers.iter().find(|t| !t.is_subagent) {
                main_slices.extend(slices(&place, turn, main));
                main_entries.extend(self.entries(&place, turn, main));
            }
        }
        let cursor = self.cursor(&format!("{file_stem}.jsonl"), session.end());
        self.index.record_parsed_file(
            place.agent.as_str(),
            place.session_id,
            &main_slices,
            &HashMap::new(),
            &main_entries,
            &cursor,
        )?;

        for turn in &session.turns {
            for (position, tracker) in turn.trackers.iter().enumerate() {
                if !tracker.is_subagent {
                    continue;
                }
                let tracker_slices = slices(&place, turn, tracker);
                let tracker_entries = self.entries(&place, turn, tracker);
                let path = format!(
                    "{file_stem}/subagents/agent-t{}-{position}.jsonl",
                    turn.index
                );
                let end = tracker.requests.last().map_or(turn.prompt_at, |r| r.at);
                let cursor = self.cursor(&path, end);
                self.index.record_parsed_file(
                    place.agent.as_str(),
                    place.session_id,
                    &tracker_slices,
                    &HashMap::new(),
                    &tracker_entries,
                    &cursor,
                )?;
            }
        }

        for (run_index, run) in session.background.iter().enumerate() {
            self.index.record_background_slice(
                place.agent.as_str(),
                place.session_id,
                run_index,
                run.model,
                run.at / BLOCK_MS * BLOCK_MS,
                run.usage,
                Some(place.cwd),
                place.project.root.as_deref(),
                place.project.is_protected,
                place.data_folder,
                CURRENT_READER_VERSION,
            )?;
        }
        Ok(())
    }

    fn entries(&mut self, place: &Place<'_>, turn: &Turn, tracker: &Tracker) -> Vec<JournalEntry> {
        let cutoff = journal_cutoff_ms();
        let mut collapsed: BTreeMap<(i64, bool), (i64, Usage)> = BTreeMap::new();
        let mut entries = Vec::new();
        for request in &tracker.requests {
            let date = epoch_ms_to_utc_date(request.at);
            let is_long_context = self
                .table
                .is_long_context(tracker.model, &date, &request.usage);
            if request.at >= cutoff {
                entries.push(self.entry(
                    place,
                    turn,
                    tracker,
                    request.at,
                    is_long_context,
                    request.usage,
                ));
            } else {
                let slot = collapsed
                    .entry((request.at / BLOCK_MS * BLOCK_MS, is_long_context))
                    .or_insert((request.at, Usage::default()));
                slot.1.add(request.usage);
            }
        }
        for ((_, is_long_context), (at, usage)) in collapsed {
            entries.push(self.entry(place, turn, tracker, at, is_long_context, usage));
        }
        entries
    }

    fn entry(
        &mut self,
        place: &Place<'_>,
        turn: &Turn,
        tracker: &Tracker,
        at: i64,
        is_long_context: bool,
        usage: Usage,
    ) -> JournalEntry {
        self.next_id += 1;
        JournalEntry {
            message_id: format!("msg_{:024x}", self.next_id),
            request_id: Some(format!("req_{:024x}", self.next_id)),
            session_id: place.session_id.to_string(),
            turn_id: turn_id(place.session_id, turn.index),
            prompt_id: Some(turn.prompt_id.clone()),
            model: tracker.model.to_string(),
            is_subagent: tracker.is_subagent,
            is_long_context,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_creation_5m: usage.cache_creation_5m,
            cache_creation_1h: usage.cache_creation_1h,
            timestamp: at,
            block_start_utc: at / BLOCK_MS * BLOCK_MS,
            cwd: Some(place.cwd.to_string()),
            project_root: place.project.root.clone(),
            is_protected: place.project.is_protected,
            data_folder: place.data_folder.to_string(),
            reader_version: CURRENT_READER_VERSION,
        }
    }

    fn cursor(&mut self, path: &str, last_timestamp: i64) -> FileCursor {
        self.next_id += 1;
        let size = 4_096 + self.next_id % 900_000;
        FileCursor {
            path: path.to_string(),
            inode: self.next_id,
            size,
            mtime: last_timestamp / 1_000,
            offset: size,
            counted_to: size,
            last_timestamp: Some(last_timestamp),
        }
    }
}

fn turn_id(session_id: &str, index: usize) -> String {
    format!("{session_id}:t{index}")
}

fn slug(cwd: &str) -> String {
    cwd.replace('/', "-")
}

fn slices(place: &Place<'_>, turn: &Turn, tracker: &Tracker) -> Vec<AggregateSlice> {
    let mut timestamps: Vec<i64> = tracker.requests.iter().map(|r| r.at).collect();
    if !tracker.is_subagent {
        timestamps.push(turn.prompt_at);
    }
    timestamps.sort_unstable();
    let (Some(&start), Some(&end)) = (timestamps.first(), timestamps.last()) else {
        return Vec::new();
    };
    let gaps: Vec<(i64, i64)> = timestamps
        .windows(2)
        .filter(|pair| pair[1] - pair[0] > IDLE_GAP_MS)
        .map(|pair| (pair[0], pair[1]))
        .collect();

    let mut out = Vec::new();
    let mut block = start / BLOCK_MS * BLOCK_MS;
    while block <= end / BLOCK_MS * BLOCK_MS {
        let slice_start = start.max(block);
        let slice_end = end.min(block + BLOCK_MS);
        if slice_end >= slice_start {
            let idle: i64 = gaps
                .iter()
                .map(|&(gap_start, gap_end)| {
                    (gap_end.min(slice_end) - gap_start.max(slice_start)).max(0)
                })
                .sum();
            let duration = slice_end - slice_start;
            out.push(AggregateSlice {
                agent: place.agent.as_str().to_string(),
                session_id: place.session_id.to_string(),
                turn_id: turn_id(place.session_id, turn.index),
                model: tracker.model.to_string(),
                is_subagent: tracker.is_subagent,
                is_long_context: false,
                block_start_utc: block,
                duration_ms: duration as u64,
                active_duration_ms: (duration - idle).max(0) as u64,
                prompt_line: (!tracker.is_subagent).then(|| turn.prompt_line.clone()),
                cwd: Some(place.cwd.to_string()),
                project_root: place.project.root.clone(),
                is_protected: place.project.is_protected,
                turn_start_ms: Some(start),
                data_folder: place.data_folder.to_string(),
                reader_version: CURRENT_READER_VERSION,
            });
        }
        block += BLOCK_MS;
    }
    out
}
