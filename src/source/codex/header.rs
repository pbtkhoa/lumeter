use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use serde_json::Value;

use super::discovery::{is_compressed, thread_id_from_name};

const FIRST_VERSION_WITH_RECORDS: (u64, u64) = (0, 153);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutHeader {
    pub thread_id: String,
    pub root_id: Option<String>,
    pub is_subagent: bool,
    pub cli_version: Option<String>,
    pub cwd: Option<String>,
}

impl RolloutHeader {
    #[must_use]
    pub fn writes_records(&self) -> bool {
        self.cli_version.as_deref().is_none_or(writes_records)
    }
}

#[must_use]
pub fn writes_records(version: &str) -> bool {
    let mut parts = version
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u64>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) => (major, minor) >= FIRST_VERSION_WITH_RECORDS,
        _ => true,
    }
}

pub fn open_rollout(path: &Path) -> std::io::Result<Box<dyn Read>> {
    let file = File::open(path)?;
    if is_compressed(path) {
        let decoder = ruzstd::decoding::StreamingDecoder::new(BufReader::new(file))
            .map_err(std::io::Error::other)?;
        Ok(Box::new(decoder))
    } else {
        Ok(Box::new(file))
    }
}

fn subagent_root(meta: &Value, thread_id: &str) -> Option<String> {
    let declared = meta
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| *id != thread_id);
    let parent = meta
        .get("source")
        .and_then(|s| s.get("subagent"))
        .and_then(|s| s.get("thread_spawn"))
        .and_then(|s| s.get("parent_thread_id"))
        .and_then(Value::as_str);
    declared.or(parent).map(str::to_string)
}

#[must_use]
pub fn header_from_meta(meta: &Value, thread_id: &str) -> RolloutHeader {
    let is_subagent = meta
        .get("source")
        .is_some_and(|s| s.get("subagent").is_some());
    RolloutHeader {
        thread_id: thread_id.to_string(),
        root_id: if is_subagent {
            subagent_root(meta, thread_id)
        } else {
            None
        },
        is_subagent,
        cli_version: meta
            .get("cli_version")
            .and_then(Value::as_str)
            .map(str::to_string),
        cwd: meta.get("cwd").and_then(Value::as_str).map(str::to_string),
    }
}

#[must_use]
pub fn session_meta_payload<'v>(line: &'v Value, thread_id: Option<&str>) -> Option<&'v Value> {
    if line.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    let payload = line.get("payload")?;
    let meta = payload.get("meta").unwrap_or(payload);
    let id = meta.get("id").and_then(Value::as_str)?;
    thread_id.is_none_or(|wanted| wanted == id).then_some(meta)
}

#[must_use]
pub fn read_header(path: &Path) -> Option<RolloutHeader> {
    let named = thread_id_from_name(path);
    let reader = BufReader::new(open_rollout(path).ok()?);
    for line in reader.split(b'\n') {
        let Ok(line) = line else {
            break;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if let Some(meta) = session_meta_payload(&value, named.as_deref()) {
            let thread_id = meta.get("id").and_then(Value::as_str)?;
            return Some(header_from_meta(meta, thread_id));
        }
    }
    None
}

#[must_use]
pub fn header_from_name(path: &Path) -> Option<RolloutHeader> {
    thread_id_from_name(path).map(|thread_id| RolloutHeader {
        thread_id,
        root_id: None,
        is_subagent: false,
        cli_version: None,
        cwd: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_from_0_153_write_records() {
        assert!(writes_records("0.153.0"));
        assert!(writes_records("0.153.0-alpha.1"));
        assert!(writes_records("0.171.2"));
        assert!(writes_records("1.0.0"));
        assert!(!writes_records("0.152.1"));
        assert!(!writes_records("0.40.0"));
        assert!(writes_records("test_version"));
    }

    #[test]
    fn a_subagent_names_its_root() {
        let meta: Value = serde_json::json!({
            "id": "child",
            "session_id": "root",
            "source": {"subagent": {"thread_spawn": {"parent_thread_id": "parent", "depth": 2}}}
        });
        let header = header_from_meta(&meta, "child");
        assert!(header.is_subagent);
        assert_eq!(header.root_id.as_deref(), Some("root"));

        let meta: Value = serde_json::json!({
            "id": "child",
            "source": {"subagent": {"thread_spawn": {"parent_thread_id": "parent", "depth": 1}}}
        });
        assert_eq!(
            header_from_meta(&meta, "child").root_id.as_deref(),
            Some("parent")
        );

        let meta: Value = serde_json::json!({"id": "main", "session_id": "main", "source": "cli"});
        let header = header_from_meta(&meta, "main");
        assert!(!header.is_subagent);
        assert_eq!(header.root_id, None);
    }
}
