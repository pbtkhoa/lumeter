use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::answer::Tokens;
use crate::lines::LineFile;
use crate::shape;
use crate::time::iso_seconds;
use crate::writer::Writer;

pub const VERSION: &str = "2.4.1";
pub const APP_MODEL: &str = "gemini-3.8-flash-medium";
pub const UNKNOWN_MODEL: &str = "unknown";

#[must_use]
pub fn transcript_path(app_folder: &Path, conversation: &str) -> PathBuf {
    app_folder
        .join("brain")
        .join(conversation)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

fn step(at_ms: i64, step_index: u64, mut value: Value) -> String {
    value["step_index"] = json!(step_index);
    value["created_at"] = json!(iso_seconds(at_ms));
    value.to_string()
}

#[must_use]
pub fn prompt(at_ms: i64, step_index: u64, text: &str) -> String {
    let content = format!(
        "<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnow\n</ADDITIONAL_METADATA>"
    );
    step(
        at_ms,
        step_index,
        json!({"type": "USER_INPUT", "source": "USER_EXPLICIT", "status": "DONE", "content": content}),
    )
}

#[must_use]
pub fn model_call(
    at_ms: i64,
    step_index: u64,
    model: Option<&str>,
    tokens: Tokens,
    text: &str,
) -> String {
    let mut value = json!({
        "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE",
        "input_tokens": tokens.input, "output_tokens": tokens.output,
        "cache_read_tokens": tokens.cache_read,
        "content": text,
        "tool_calls": [{"name": "view_file", "args": {}}],
    });
    if let Some(model) = model {
        value["model"] = json!(model);
    }
    step(at_ms, step_index, value)
}

#[must_use]
pub fn tool_output(at_ms: i64, step_index: u64, text: &str) -> String {
    step(
        at_ms,
        step_index,
        json!({"type": "GENERIC", "source": "SYSTEM", "status": "DONE", "content": text}),
    )
}

pub fn write_model_call(
    writer: &mut Writer,
    file: &mut LineFile,
    at_ms: i64,
    step_index: u64,
    model: Option<&str>,
) -> Result<Tokens> {
    let tokens = shape::antigravity_tokens(&mut writer.rng);
    let text_bytes = shape::antigravity_call_text_bytes(&mut writer.rng);
    let call = model_call(at_ms, step_index, model, tokens, writer.text(text_bytes));
    file.line(&call, at_ms)?;
    let text_bytes = shape::antigravity_tool_text_bytes(&mut writer.rng);
    let output = tool_output(at_ms + 1000, step_index + 1, writer.text(text_bytes));
    file.line(&output, at_ms + 1000)?;
    Ok(tokens)
}

pub struct Workspace {
    pub session_id: String,
    pub cwd: String,
}

pub fn write_version(gemini: &Path) -> Result<()> {
    let bin = gemini.join("bin");
    std::fs::create_dir_all(&bin)?;
    std::fs::write(
        bin.join("agy.version.json"),
        json!({"schemaVersion": "1", "version": VERSION}).to_string(),
    )?;
    Ok(())
}

pub fn write_summaries(app_folder: &Path, sessions: &[Workspace]) -> Result<()> {
    std::fs::create_dir_all(app_folder)?;
    let conn = Connection::open(app_folder.join("conversation_summaries.db"))?;
    conn.execute_batch(
        "PRAGMA journal_mode=DELETE;
         CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY,
            title TEXT, workspace_uris TEXT, parent_conversation_id TEXT, nesting_depth INTEGER);",
    )?;
    for session in sessions {
        conn.execute(
            "INSERT OR REPLACE INTO conversation_summaries VALUES (?1, 'fake', ?2, '', 0);",
            rusqlite::params![
                session.session_id,
                json!([format!("file://{}", session.cwd)]).to_string()
            ],
        )?;
    }
    Ok(())
}
