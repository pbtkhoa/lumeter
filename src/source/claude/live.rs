use std::fs;
use std::path::PathBuf;

use serde::Deserialize;

use crate::source::process::PidChecker;

#[cfg(test)]
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveSessionState {
    Working,
    WaitingForYou,
    Idle,
}

impl LiveSessionState {
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "busy" | "working" => Self::Working,
            "waiting" => Self::WaitingForYou,
            _ => Self::Idle,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::WaitingForYou => "waiting for you",
            Self::Idle => "idle",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePidSession {
    pub pid: u32,
    pub session_id: String,
    pub cwd: Option<String>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub entrypoint: Option<String>,
    pub version: Option<String>,
    pub started_at: Option<serde_json::Value>,
    pub updated_at: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "proc_start_secs")]
    pub proc_start: Option<u64>,
}

fn proc_start_secs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Number(n)) => n.as_u64(),
        Some(serde_json::Value::String(text)) => parse_proc_start(&text),
        _ => None,
    })
}

fn parse_proc_start(text: &str) -> Option<u64> {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    chrono::NaiveDateTime::parse_from_str(&words, "%a %b %d %H:%M:%S %Y")
        .ok()
        .and_then(|t| u64::try_from(t.and_utc().timestamp()).ok())
}

#[must_use]
pub fn parse_timestamp_ms(val: &serde_json::Value) -> Option<i64> {
    match val {
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(s) => {
            if let Ok(n) = s.parse::<i64>() {
                Some(n)
            } else if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
                Some(dt.timestamp_millis())
            } else {
                None
            }
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunningSession {
    pub pid: u32,
    pub session_id: String,
    pub cwd: Option<String>,
    pub state: LiveSessionState,
    pub started_at_ms: Option<i64>,
}

#[must_use]
pub fn scan_running_claude_sessions<P: PidChecker>(
    claude_dirs: &[PathBuf],
    checker: &P,
) -> Vec<RunningSession> {
    let mut running = Vec::new();

    for claude_dir in claude_dirs {
        let sessions_dir = claude_dir.join("sessions");
        if !sessions_dir.is_dir() {
            continue;
        }

        let Ok(entries) = fs::read_dir(&sessions_dir) else {
            continue;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }

            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };

            let Ok(session_file) = serde_json::from_str::<ClaudePidSession>(&content) else {
                continue;
            };

            if !checker.is_alive(session_file.pid, session_file.proc_start) {
                continue;
            }

            let state = session_file
                .status
                .as_deref()
                .map_or(LiveSessionState::Idle, LiveSessionState::parse);

            let started_at_ms = session_file
                .started_at
                .as_ref()
                .and_then(parse_timestamp_ms);

            running.push(RunningSession {
                pid: session_file.pid,
                session_id: session_file.session_id,
                cwd: session_file.cwd,
                state,
                started_at_ms,
            });
        }
    }

    running
}

#[cfg(test)]
pub struct PidFileBuilder<'a> {
    dir: &'a Path,
    pid: u32,
    session_id: String,
    cwd: Option<String>,
    status: Option<String>,
    started_at: Option<serde_json::Value>,
    proc_start: Option<serde_json::Value>,
}

#[cfg(test)]
impl<'a> PidFileBuilder<'a> {
    #[must_use]
    pub fn new(dir: &'a Path, pid: u32, session_id: &str) -> Self {
        Self {
            dir,
            pid,
            session_id: session_id.to_string(),
            cwd: None,
            status: None,
            started_at: None,
            proc_start: None,
        }
    }

    #[must_use]
    pub fn cwd(mut self, cwd: &str) -> Self {
        self.cwd = Some(cwd.to_string());
        self
    }

    #[must_use]
    pub fn status(mut self, status: &str) -> Self {
        self.status = Some(status.to_string());
        self
    }

    #[must_use]
    pub fn started_at(mut self, started_at_ms: i64) -> Self {
        self.started_at = Some(serde_json::json!(started_at_ms));
        self
    }

    #[must_use]
    pub fn proc_start(mut self, proc_start: u64) -> Self {
        self.proc_start = Some(serde_json::json!(proc_start));
        self
    }

    #[must_use]
    pub fn proc_start_text(mut self, proc_start: &str) -> Self {
        self.proc_start = Some(serde_json::json!(proc_start));
        self
    }

    pub fn write(self) -> std::io::Result<PathBuf> {
        let sessions_dir = self.dir.join("sessions");
        fs::create_dir_all(&sessions_dir)?;
        let path = sessions_dir.join(format!("{}.json", self.pid));
        let val = serde_json::json!({
            "pid": self.pid,
            "sessionId": self.session_id,
            "cwd": self.cwd,
            "status": self.status,
            "startedAt": self.started_at,
            "procStart": self.proc_start,
        });
        fs::write(&path, val.to_string())?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::process::MockPidChecker;
    use tempfile::tempdir;

    #[test]
    fn test_scan_running_sessions_filters_dead_processes() {
        let dir = tempdir().unwrap();
        let claude_dir = dir.path().to_path_buf();

        PidFileBuilder::new(&claude_dir, 1001, "sess-live-1")
            .cwd("/tmp/proj-1")
            .status("working")
            .started_at(1_700_000_000_000)
            .proc_start(1_700_000_000)
            .write()
            .unwrap();

        PidFileBuilder::new(&claude_dir, 1002, "sess-dead")
            .cwd("/tmp/proj-2")
            .status("busy")
            .started_at(1_700_000_000_000)
            .proc_start(1_700_000_000)
            .write()
            .unwrap();

        PidFileBuilder::new(&claude_dir, 1003, "sess-recycled")
            .cwd("/tmp/proj-3")
            .status("waiting")
            .started_at(1_700_000_000_000)
            .proc_start(1_700_000_000)
            .write()
            .unwrap();

        let mut checker = MockPidChecker::new();
        checker.add_pid(1001, Some(1_700_000_000));
        checker.add_pid(1003, Some(1_700_005_000));

        let sessions = scan_running_claude_sessions(&[claude_dir], &checker);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].pid, 1001);
        assert_eq!(sessions[0].session_id, "sess-live-1");
        assert_eq!(sessions[0].state, LiveSessionState::Working);
        assert_eq!(sessions[0].cwd.as_deref(), Some("/tmp/proj-1"));
        assert_eq!(sessions[0].started_at_ms, Some(1_700_000_000_000));
    }

    #[test]
    fn a_proc_start_written_as_a_date_still_matches_the_process() {
        let dir = tempdir().unwrap();
        let claude_dir = dir.path().to_path_buf();
        PidFileBuilder::new(&claude_dir, 2001, "sess-dated")
            .status("busy")
            .proc_start_text("Tue Dec  1 12:15:16 2026")
            .write()
            .unwrap();
        PidFileBuilder::new(&claude_dir, 2002, "sess-odd")
            .status("idle")
            .proc_start_text("not a date")
            .write()
            .unwrap();

        let mut checker = MockPidChecker::new();
        checker.add_pid(2001, Some(1_796_127_316));
        checker.add_pid(2002, None);

        let mut found: Vec<(String, LiveSessionState)> =
            scan_running_claude_sessions(&[claude_dir], &checker)
                .into_iter()
                .map(|s| (s.session_id, s.state))
                .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            found,
            [
                ("sess-dated".to_string(), LiveSessionState::Working),
                ("sess-odd".to_string(), LiveSessionState::Idle),
            ]
        );
    }

    #[test]
    fn test_state_normalization() {
        assert_eq!(LiveSessionState::parse("busy"), LiveSessionState::Working);
        assert_eq!(
            LiveSessionState::parse("working"),
            LiveSessionState::Working
        );
        assert_eq!(
            LiveSessionState::parse("waiting"),
            LiveSessionState::WaitingForYou
        );
        assert_eq!(LiveSessionState::parse("idle"), LiveSessionState::Idle);
        assert_eq!(LiveSessionState::parse("unknown"), LiveSessionState::Idle);

        assert_eq!(LiveSessionState::Working.as_str(), "working");
        assert_eq!(LiveSessionState::WaitingForYou.as_str(), "waiting for you");
        assert_eq!(LiveSessionState::Idle.as_str(), "idle");
    }
}
