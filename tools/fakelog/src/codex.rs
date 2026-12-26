use serde_json::{Value, json};

use anyhow::Result;

use crate::answer::Tokens;
use crate::lines::LineFile;
use crate::shape;
use crate::time::{iso_ms, rollout_stamp};
use crate::writer::Writer;

pub const VERSION: &str = "0.171.0";
pub const MAIN_MODEL: &str = "gpt-6.2-sol";
pub const SUBAGENT_MODEL: &str = "gpt-6.1-terra";

fn line(at_ms: i64, kind: &str, payload: &Value) -> String {
    json!({"timestamp": iso_ms(at_ms), "type": kind, "payload": payload}).to_string()
}

#[must_use]
pub fn file_name(start_ms: i64, thread: &str) -> String {
    format!("rollout-{}-{thread}.jsonl", rollout_stamp(start_ms))
}

#[must_use]
pub fn session_meta(at_ms: i64, thread: &str, cwd: &str) -> String {
    line(
        at_ms,
        "session_meta",
        &json!({"id": thread, "session_id": thread, "cwd": cwd, "cli_version": VERSION,
                "source": "cli", "model_provider": "openai"}),
    )
}

#[must_use]
pub fn subagent_meta(at_ms: i64, thread: &str, root: &str, cwd: &str) -> String {
    line(
        at_ms,
        "session_meta",
        &json!({"id": thread, "session_id": root, "cwd": cwd, "cli_version": VERSION,
                "source": {"subagent": {"thread_spawn": {"parent_thread_id": root, "depth": 1}}}}),
    )
}

#[must_use]
pub fn task_started(at_ms: i64, turn: &str) -> String {
    line(
        at_ms,
        "event_msg",
        &json!({"type": "task_started", "turn_id": turn}),
    )
}

#[must_use]
pub fn turn_context(at_ms: i64, turn: &str, model: &str, cwd: &str) -> String {
    line(
        at_ms,
        "turn_context",
        &json!({"turn_id": turn, "model": model, "cwd": cwd}),
    )
}

#[must_use]
pub fn user_message(at_ms: i64, text: &str) -> String {
    line(
        at_ms,
        "event_msg",
        &json!({"type": "user_message", "message": text}),
    )
}

#[must_use]
pub fn response_item(at_ms: i64, text: &str) -> String {
    line(
        at_ms,
        "response_item",
        &json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}),
    )
}

pub struct Thread<'a> {
    pub id: &'a str,
    pub turn: &'a str,
    pub root_turn: &'a str,
    pub model: &'a str,
}

#[must_use]
pub fn token_usage_record(at_ms: i64, thread: &Thread<'_>, response: &str, t: Tokens) -> String {
    let input = t.input + t.cache_read + t.cache_creation_5m;
    line(
        at_ms,
        "token_usage_record",
        &json!({"thread_id": thread.id, "turn_id": thread.turn, "session_id": thread.id,
                "root_turn_id": thread.root_turn, "response_id": response,
                "usage": {"input_tokens": input, "cached_input_tokens": t.cache_read,
                          "cache_write_input_tokens": t.cache_creation_5m,
                          "output_tokens": t.output, "reasoning_output_tokens": 0,
                          "total_tokens": input + t.output}}),
    )
}

pub fn write_response(
    writer: &mut Writer,
    file: &mut LineFile,
    at_ms: i64,
    thread: &Thread<'_>,
) -> Result<Tokens> {
    let text_bytes = shape::codex_text_bytes(&mut writer.rng);
    file.line(&response_item(at_ms, writer.text(text_bytes)), at_ms)?;
    let tokens = shape::codex_tokens(&mut writer.rng);
    let response = format!("resp_{}", writer.rng.hex(24));
    file.line(&token_usage_record(at_ms, thread, &response, tokens), at_ms)?;
    Ok(tokens)
}

#[must_use]
pub fn task_complete(at_ms: i64, turn: &str) -> String {
    line(
        at_ms,
        "event_msg",
        &json!({"type": "task_complete", "turn_id": turn}),
    )
}
