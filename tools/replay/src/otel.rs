use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use fakelog::answer::Tokens;
use fakelog::time::iso_ms;
use lumeter::otel::{OTEL_HOST, OTEL_LOGS_PATH, OTEL_PORT};
use serde_json::{Value, json};

pub struct Record {
    pub session_id: String,
    pub prompt_id: String,
    pub request_id: String,
    pub model: String,
    pub agent_id: Option<String>,
    pub at_ms: i64,
    pub tokens: Tokens,
}

fn attribute(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

fn log_record(record: &Record) -> Value {
    let t = record.tokens;
    let mut attributes = vec![
        attribute("event.name", "api_request"),
        attribute("event.timestamp", &iso_ms(record.at_ms)),
        attribute("session.id", &record.session_id),
        attribute("prompt.id", &record.prompt_id),
        attribute("request_id", &record.request_id),
        attribute("model", &record.model),
        attribute("input_tokens", &t.input.to_string()),
        attribute("output_tokens", &t.output.to_string()),
        attribute("cache_read_tokens", &t.cache_read.to_string()),
        attribute(
            "cache_creation_tokens",
            &(t.cache_creation_5m + t.cache_creation_1h).to_string(),
        ),
        attribute("cache_creation_5m_tokens", &t.cache_creation_5m.to_string()),
        attribute("cache_creation_1h_tokens", &t.cache_creation_1h.to_string()),
    ];
    if let Some(agent_id) = &record.agent_id {
        attributes.push(attribute("agent_id", agent_id));
    }
    json!({
        "timeUnixNano": (record.at_ms * 1_000_000).to_string(),
        "body": {"stringValue": "claude_code.api_request"},
        "attributes": attributes,
    })
}

#[must_use]
pub fn batch(records: &[Record]) -> String {
    json!({"resourceLogs": [{
        "resource": {"attributes": [attribute("service.name", "claude-code")]},
        "scopeLogs": [{"logRecords": records.iter().map(log_record).collect::<Vec<_>>()}],
    }]})
    .to_string()
}

pub fn post_batch(body: &str) -> Result<()> {
    let mut stream = TcpStream::connect((OTEL_HOST, OTEL_PORT))
        .with_context(|| format!("connecting to {OTEL_HOST}:{OTEL_PORT}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "POST {OTEL_LOGS_PATH} HTTP/1.1\r\nHost: {OTEL_HOST}:{OTEL_PORT}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    let status = response.split_whitespace().nth(1).unwrap_or("none");
    if status != "200" {
        bail!("OTEL receiver answered {status}");
    }
    Ok(())
}
