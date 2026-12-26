#![allow(
    clippy::struct_field_names,
    clippy::too_many_arguments,
    clippy::similar_names
)]

use chrono::{DateTime, Local};
use lumeter::index::Index;
use lumeter::ingest::run_ingest_tick;
use lumeter::price::PriceTable;
use lumeter::query::{Filter, query_live_snapshot};
use lumeter::source::claude::live::LiveSessionState;
use lumeter::source::process::MockPidChecker;
use std::fs::{create_dir_all, write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct TestHome {
    #[allow(dead_code)]
    temp_dir: TempDir,
    home_dir: PathBuf,
    claude_dir: PathBuf,
    projects_dir: PathBuf,
    sessions_dir: PathBuf,
}

impl TestHome {
    fn new() -> Self {
        let temp_dir = tempfile::tempdir().unwrap();
        let home_dir = temp_dir.path().to_path_buf();
        let claude_dir = home_dir.join(".claude");
        let projects_dir = claude_dir.join("projects").join("my-project");
        let sessions_dir = claude_dir.join("sessions");
        create_dir_all(&projects_dir).unwrap();
        create_dir_all(&sessions_dir).unwrap();
        Self {
            temp_dir,
            home_dir,
            claude_dir,
            projects_dir,
            sessions_dir,
        }
    }

    fn claude_dir(&self) -> &Path {
        &self.claude_dir
    }

    fn write_session_log(&self, session_id: &str, content: &str) {
        let path = self.projects_dir.join(format!("{session_id}.jsonl"));
        write(path, content).unwrap();
    }

    fn write_pid_file(&self, pid: u32, session_id: &str, status: &str, started_at_ms: i64) {
        let path = self.sessions_dir.join(format!("{pid}.json"));
        let cwd_str = self.projects_dir.display().to_string();
        let val = serde_json::json!({
            "pid": pid,
            "sessionId": session_id,
            "cwd": cwd_str,
            "status": status,
            "startedAt": started_at_ms,
            "procStart": 1_700_000_000u64,
        });
        write(path, val.to_string()).unwrap();
    }
}

fn make_user_line(prompt_id: &str, text: &str, ts_ms: i64) -> String {
    let dt = DateTime::from_timestamp_millis(ts_ms)
        .unwrap_or_else(|| Local::now().into())
        .to_rfc3339();
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{dt}\",\"promptId\":\"{prompt_id}\",\"turnPosition\":{{\"promptIndex\":0,\"turnIndex\":0}},\"message\":{{\"content\":\"{text}\"}}}}\n"
    )
}

fn make_assistant_line(msg_id: &str, model: &str, in_tok: u64, out_tok: u64, ts_ms: i64) -> String {
    let dt = DateTime::from_timestamp_millis(ts_ms)
        .unwrap_or_else(|| Local::now().into())
        .to_rfc3339();
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{dt}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{model}\",\"usage\":{{\"input_tokens\":{in_tok},\"output_tokens\":{out_tok},\"cache_read_input_tokens\":0,\"cache_creation\":{{\"ephemeral_5m_input_tokens\":0,\"ephemeral_1h_input_tokens\":0}}}}}}}}\n"
    )
}

#[test]
fn test_seam_live_turn_and_session_duration_rules() {
    let test_home = TestHome::new();
    unsafe {
        std::env::set_var("LUMETER_HOME", &test_home.home_dir);
    }

    let db_path = test_home.home_dir.join("index.db");
    let mut index = Index::open(&db_path).unwrap();

    let now = Local::now();
    let now_ms = now.timestamp_millis();

    let t = now_ms - (20 * 60 * 1000);
    let t_plus_3m = t + (3 * 60 * 1000);
    let t_plus_10m = t + (10 * 60 * 1000);

    let session_id = "sess-duration-test";
    let log_content = format!(
        "{}{}{}",
        make_user_line("p-0", "build the feature", t),
        make_assistant_line("m-1", "claude-sonnet-5-5", 100, 50, t_plus_3m),
        make_assistant_line("m-2", "claude-sonnet-5-5", 200, 80, t_plus_10m),
    );

    test_home.write_session_log(session_id, &log_content);
    let report = run_ingest_tick(&mut index, test_home.claude_dir()).unwrap();
    assert!(report.entries_ingested > 0);

    let mut checker = MockPidChecker::new();
    checker.add_pid(3001, Some(1_700_000_000));

    test_home.write_pid_file(3001, session_id, "idle", t);
    let table = PriceTable::embedded();
    let snapshot_idle = query_live_snapshot(
        index.conn(),
        table,
        &[test_home.claude_dir().to_path_buf()],
        &checker,
        &Filter::default(),
        now,
    )
    .unwrap();

    assert_eq!(snapshot_idle.sessions.len(), 1);
    let sess_idle = &snapshot_idle.sessions[0];
    assert_eq!(sess_idle.state, LiveSessionState::Idle);
    assert_eq!(sess_idle.turn_duration_ms, 10 * 60 * 1000);
    assert_eq!(sess_idle.session_duration_ms, 20 * 60 * 1000);
    assert!(sess_idle.turn_duration_ms <= sess_idle.session_duration_ms);

    test_home.write_pid_file(3001, session_id, "working", t);
    let snapshot_working = query_live_snapshot(
        index.conn(),
        table,
        &[test_home.claude_dir().to_path_buf()],
        &checker,
        &Filter::default(),
        now,
    )
    .unwrap();

    let sess_working = &snapshot_working.sessions[0];
    assert_eq!(sess_working.state, LiveSessionState::Working);
    assert_eq!(sess_working.turn_duration_ms, now_ms - t);
    assert_eq!(sess_working.session_duration_ms, now_ms - t);
    assert!(sess_working.turn_duration_ms <= sess_working.session_duration_ms);

    let pid_started_later = t + (5 * 60 * 1000);
    test_home.write_pid_file(3001, session_id, "working", pid_started_later);
    let snapshot_later_pid = query_live_snapshot(
        index.conn(),
        table,
        &[test_home.claude_dir().to_path_buf()],
        &checker,
        &Filter::default(),
        now,
    )
    .unwrap();

    let sess_later_pid = &snapshot_later_pid.sessions[0];
    assert_eq!(sess_later_pid.session_duration_ms, now_ms - t);
    assert!(sess_later_pid.turn_duration_ms <= sess_later_pid.session_duration_ms);
}

#[test]
fn test_dev_sandbox_seed_turn_le_session_duration() {
    let test_home = TestHome::new();
    let db_path = test_home.home_dir.join("index.db");
    let mut index = Index::open(&db_path).unwrap();

    let now = Local::now();
    let now_ms = now.timestamp_millis();

    let items = [
        (
            "sess-1",
            "data-pipeline",
            "working",
            "tại sao app bị crash khi xoay màn hình trên iPad?",
            "claude-opus-5-5",
            now_ms - 52 * 60_000,
            0..25,
        ),
        (
            "sess-2",
            "shop-plugins",
            "waiting",
            "viết test cho hàm tính thuế VAT, gồm cả trường hợp làm tròn",
            "claude-sonnet-5-5",
            now_ms - 48 * 60_000,
            0..25,
        ),
        (
            "sess-3",
            "invoice-api",
            "working",
            "登录界面的bug修复并添加相关测试 🚀",
            "claude-sonnet-5-5",
            now_ms - 26 * 60_000,
            0..25,
        ),
        (
            "sess-4",
            "habit-tracker-ios",
            "idle",
            "write a migration...",
            "claude-haiku-5-5",
            now_ms - 25 * 60_000,
            5..22,
        ),
    ];

    let mut checker = MockPidChecker::new();
    let mut pid = 1000;

    for (session_id, _proj, status, prompt, model, start_ms, min_range) in items {
        pid += 1;
        checker.add_pid(pid, Some(1_700_000_000));
        test_home.write_pid_file(pid, session_id, status, start_ms);

        let mut lines = String::new();
        lines.push_str(&make_user_line(
            &format!("{session_id}-p-0"),
            prompt,
            start_ms,
        ));
        for min_ago in min_range.step_by(3) {
            lines.push_str(&make_assistant_line(
                &format!("{session_id}-m-{min_ago}"),
                model,
                25000,
                5000,
                now_ms - min_ago * 60_000,
            ));
        }
        test_home.write_session_log(session_id, &lines);
    }

    let report = run_ingest_tick(&mut index, test_home.claude_dir()).unwrap();
    assert!(report.entries_ingested > 0);

    let table = PriceTable::embedded();
    let snapshot = query_live_snapshot(
        index.conn(),
        table,
        &[test_home.claude_dir().to_path_buf()],
        &checker,
        &Filter::default(),
        now,
    )
    .unwrap();
    assert_eq!(snapshot.sessions.len(), 4);

    for session in &snapshot.sessions {
        assert!(session.turn_duration_ms <= session.session_duration_ms);
        if session.session_id == "sess-4" {
            assert_eq!(session.state, LiveSessionState::Idle);
            assert!(session.turn_duration_ms < session.session_duration_ms);
            assert_eq!(session.turn_duration_ms / 60_000, 20);
            assert_eq!(session.session_duration_ms / 60_000, 25);
        }
    }
}
