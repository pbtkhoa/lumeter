use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{Connection, params};

use super::{JournalEntry, journal};
use crate::model::Usage;

pub(super) struct TokenRow<'a> {
    pub agent: &'a str,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub model: &'a str,
    pub is_subagent: bool,
    pub is_long_context: bool,
    pub block_start_utc: i64,
    pub usage: Usage,
    pub cwd: Option<&'a str>,
    pub project_root: Option<&'a str>,
    pub is_protected: bool,
    pub data_folder: &'a str,
    pub reader_version: u32,
}

impl<'a> TokenRow<'a> {
    pub fn from_entry(entry: &'a JournalEntry, agent: &'a str) -> Self {
        Self {
            agent,
            session_id: &entry.session_id,
            turn_id: &entry.turn_id,
            model: &entry.model,
            is_subagent: entry.is_subagent,
            is_long_context: entry.is_long_context,
            block_start_utc: entry.block_start_utc,
            usage: entry.usage(),
            cwd: entry.cwd.as_deref(),
            project_root: entry.project_root.as_deref(),
            is_protected: entry.is_protected,
            data_folder: &entry.data_folder,
            reader_version: entry.reader_version,
        }
    }
}

#[derive(Clone, Default)]
struct RowMeta {
    prompt_line: Option<String>,
    cwd: Option<String>,
    project_root: Option<String>,
    is_protected: bool,
    turn_start_ms: Option<i64>,
}

impl RowMeta {
    fn fill_from(&mut self, new: Self) -> bool {
        let gains = (self.prompt_line.is_none() && new.prompt_line.is_some())
            || (self.cwd.is_none() && new.cwd.is_some())
            || (self.project_root.is_none() && new.project_root.is_some())
            || (!self.is_protected && new.is_protected)
            || (self.turn_start_ms.is_none() && new.turn_start_ms.is_some());
        if gains {
            self.prompt_line = self.prompt_line.take().or(new.prompt_line);
            self.cwd = self.cwd.take().or(new.cwd);
            self.project_root = self.project_root.take().or(new.project_root);
            self.is_protected |= new.is_protected;
            self.turn_start_ms = self.turn_start_ms.or(new.turn_start_ms);
        }
        gains
    }
}

struct Pending {
    agent: String,
    session_id: String,
    data_folder: String,
    usage: Usage,
    reader_version: u32,
}

struct Row {
    model: String,
    is_subagent: bool,
    is_long_context: bool,
    block_start_utc: i64,
    meta: RowMeta,
    pending: Option<Pending>,
}

impl Row {
    fn holds(&self, tokens: &TokenRow<'_>) -> bool {
        self.block_start_utc == tokens.block_start_utc
            && self.is_subagent == tokens.is_subagent
            && self.is_long_context == tokens.is_long_context
            && self.model == tokens.model
    }
}

struct Turn {
    id: String,
    rows: Vec<Row>,
    shared: RowMeta,
}

fn shared_meta(turn_id: &str, rows: &[Row]) -> RowMeta {
    if turn_id.contains(":background:") {
        return RowMeta::default();
    }
    let rooted = || {
        rows.iter()
            .filter(|row| !row.is_subagent && row.meta.project_root.is_some())
    };
    let is_protected = rooted().count() > 0 && rooted().all(|row| row.meta.is_protected);
    RowMeta {
        prompt_line: rows.iter().filter_map(|r| r.meta.prompt_line.clone()).max(),
        cwd: rows.iter().filter_map(|r| r.meta.cwd.clone()).max(),
        project_root: rooted()
            .filter(|row| is_protected || !row.meta.is_protected)
            .filter_map(|row| row.meta.project_root.clone())
            .max(),
        is_protected,
        turn_start_ms: rows.iter().filter_map(|r| r.meta.turn_start_ms).min(),
    }
}

impl Turn {
    fn load(tx: &Connection, turn_id: &str) -> Result<Self> {
        let mut stmt = tx.prepare_cached(
            "SELECT model, is_subagent, is_long_context, block_start_utc,
                    prompt_line, cwd, project_root, is_protected, turn_start_ms
             FROM turn_aggregates WHERE turn_id = ?1;",
        )?;
        let rows = stmt
            .query_map([turn_id], |r| {
                Ok(Row {
                    model: r.get(0)?,
                    is_subagent: r.get(1)?,
                    is_long_context: r.get(2)?,
                    block_start_utc: r.get(3)?,
                    meta: RowMeta {
                        prompt_line: r.get(4)?,
                        cwd: r.get(5)?,
                        project_root: r.get(6)?,
                        is_protected: r.get(7)?,
                        turn_start_ms: r.get(8)?,
                    },
                    pending: None,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Self {
            id: turn_id.to_string(),
            shared: shared_meta(turn_id, &rows),
            rows,
        })
    }

    fn meta_for(&self, tokens: &TokenRow<'_>) -> RowMeta {
        let mut meta = self.shared.clone();
        if let Some(cwd) = tokens.cwd {
            meta.cwd = Some(cwd.to_string());
        }
        if meta.project_root.is_none() {
            meta.project_root = tokens.project_root.map(str::to_string);
            meta.is_protected = tokens.is_protected;
        }
        meta
    }

    fn add(&mut self, tokens: &TokenRow<'_>) -> (usize, bool) {
        let meta = self.meta_for(tokens);
        let found = self.rows.iter().position(|row| row.holds(tokens));
        let (at, meta_changed) = if let Some(at) = found {
            (at, self.rows[at].meta.fill_from(meta))
        } else {
            self.rows.push(Row {
                model: tokens.model.to_string(),
                is_subagent: tokens.is_subagent,
                is_long_context: tokens.is_long_context,
                block_start_utc: tokens.block_start_utc,
                meta,
                pending: None,
            });
            (self.rows.len() - 1, true)
        };
        if meta_changed {
            self.shared = shared_meta(&self.id, &self.rows);
        }
        let row = &mut self.rows[at];
        let is_first = row.pending.is_none();
        let pending = row.pending.get_or_insert_with(|| Pending {
            agent: tokens.agent.to_string(),
            session_id: tokens.session_id.to_string(),
            data_folder: tokens.data_folder.to_string(),
            usage: Usage::default(),
            reader_version: tokens.reader_version,
        });
        pending.usage.add(tokens.usage);
        pending.reader_version = pending.reader_version.max(tokens.reader_version);
        (at, is_first)
    }
}

pub(super) struct TurnTokens<'c> {
    tx: &'c Connection,
    turns: Vec<Turn>,
    by_id: HashMap<String, usize>,
    changed: Vec<(usize, usize)>,
}

impl<'c> TurnTokens<'c> {
    pub fn new(tx: &'c Connection) -> Self {
        Self {
            tx,
            turns: Vec::new(),
            by_id: HashMap::new(),
            changed: Vec::new(),
        }
    }

    pub fn add(&mut self, tokens: &TokenRow<'_>) -> Result<()> {
        let turn = if let Some(&at) = self.by_id.get(tokens.turn_id) {
            at
        } else {
            self.turns.push(Turn::load(self.tx, tokens.turn_id)?);
            let at = self.turns.len() - 1;
            self.by_id.insert(tokens.turn_id.to_string(), at);
            at
        };
        let (row, is_first) = self.turns[turn].add(tokens);
        if is_first {
            self.changed.push((turn, row));
        }
        Ok(())
    }

    pub fn write(&mut self) -> Result<()> {
        for (turn, row) in std::mem::take(&mut self.changed) {
            let turn = &mut self.turns[turn];
            if let Some(pending) = turn.rows[row].pending.take() {
                upsert_row(self.tx, &turn.id, &turn.rows[row], &pending)?;
            }
        }
        self.turns.clear();
        self.by_id.clear();
        Ok(())
    }
}

fn upsert_row(tx: &Connection, turn_id: &str, row: &Row, pending: &Pending) -> Result<()> {
    let data_folder_ref = journal::text_id(tx, &pending.data_folder)?;
    tx.prepare_cached(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms, data_folder_ref, reader_version
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0, 0, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
        ON CONFLICT(turn_id, model, is_subagent, is_long_context, block_start_utc) DO UPDATE SET
            input_tokens = input_tokens + excluded.input_tokens,
            output_tokens = output_tokens + excluded.output_tokens,
            cache_read_tokens = cache_read_tokens + excluded.cache_read_tokens,
            cache_creation_5m = cache_creation_5m + excluded.cache_creation_5m,
            cache_creation_1h = cache_creation_1h + excluded.cache_creation_1h,
            prompt_line = COALESCE(prompt_line, excluded.prompt_line),
            cwd = COALESCE(cwd, excluded.cwd),
            project_root = COALESCE(project_root, excluded.project_root),
            is_protected = MAX(is_protected, excluded.is_protected),
            turn_start_ms = COALESCE(turn_aggregates.turn_start_ms, excluded.turn_start_ms),
            reader_version = MAX(reader_version, excluded.reader_version);",
    )?
    .execute(params![
        pending.agent,
        pending.session_id,
        turn_id,
        row.model,
        row.is_subagent,
        row.is_long_context,
        row.block_start_utc,
        pending.usage.input_tokens,
        pending.usage.output_tokens,
        pending.usage.cache_read_tokens,
        pending.usage.cache_creation_5m,
        pending.usage.cache_creation_1h,
        row.meta.prompt_line,
        row.meta.cwd,
        row.meta.project_root,
        row.meta.is_protected,
        row.meta.turn_start_ms,
        data_folder_ref,
        pending.reader_version,
    ])?;
    Ok(())
}
