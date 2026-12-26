#![allow(
    clippy::struct_field_names,
    clippy::too_many_arguments,
    clippy::similar_names
)]

use chrono::Local;
use lumeter::index::Index;
use lumeter::ingest::{IngestEvent, run_ingest_tick, spawn_ingest_thread};
use lumeter::price::PriceTable;
use lumeter::query::query_today_cost;
use lumeter::source::watch::spawn_watch_thread;
use std::fs::{File, OpenOptions, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

struct FakeClaudeEnv {
    #[allow(dead_code)]
    temp_dir: TempDir,
    claude_dir: PathBuf,
    projects_dir: PathBuf,
}

impl FakeClaudeEnv {
    fn new() -> Self {
        let temp_dir = tempfile::tempdir().unwrap();
        let claude_dir = temp_dir.path().join(".claude");
        let projects_dir = claude_dir.join("projects").join("sample-project");
        create_dir_all(&projects_dir).unwrap();
        Self {
            temp_dir,
            claude_dir,
            projects_dir,
        }
    }

    fn claude_dir(&self) -> &Path {
        &self.claude_dir
    }

    fn create_session_file(&self, session_id: &str) -> PathBuf {
        self.projects_dir.join(format!("{session_id}.jsonl"))
    }
}

fn user_line(prompt_index: u64, prompt_id: &str, text: &str, ts: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"promptId\":\"{prompt_id}\",\"turnPosition\":{{\"promptIndex\":{prompt_index},\"turnIndex\":0}},\"message\":{{\"content\":\"{text}\"}}}}\n"
    )
}

fn assistant_line(
    msg_id: &str,
    model: &str,
    in_tok: u64,
    out_tok: u64,
    cr_tok: u64,
    c5m_tok: u64,
    c1h_tok: u64,
    ts: &str,
) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{model}\",\"usage\":{{\"input_tokens\":{in_tok},\"output_tokens\":{out_tok},\"cache_read_input_tokens\":{cr_tok},\"cache_creation\":{{\"ephemeral_5m_input_tokens\":{c5m_tok},\"ephemeral_1h_input_tokens\":{c1h_tok}}}}}}}}}\n"
    )
}

#[test]
fn test_seam_append_ingest_tick_changes_snapshot() {
    let env = FakeClaudeEnv::new();
    let session_file = env.create_session_file("sess-live-1");

    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("index.db");
    let mut index = Index::open(&db_path).unwrap();

    let initial_report = run_ingest_tick(&mut index, env.claude_dir()).unwrap();
    assert_eq!(initial_report.entries_ingested, 0);

    let table = PriceTable::embedded();
    let now = Local::now();
    let snapshot1 = query_today_cost(index.conn(), table, now).unwrap();
    assert_eq!(snapshot1.format_tray(), "$0.00");

    let now_iso = now.to_rfc3339();
    let mut f = File::create(&session_file).unwrap();
    write!(
        f,
        "{}{}",
        user_line(0, "p-0", "hello agent", &now_iso),
        assistant_line("m-1", "claude-sonnet-5-5", 1_000_000, 0, 0, 0, 0, &now_iso),
    )
    .unwrap();
    drop(f);

    let second_report = run_ingest_tick(&mut index, env.claude_dir()).unwrap();
    assert!(second_report.entries_ingested > 0);

    let snapshot2 = query_today_cost(index.conn(), table, now).unwrap();
    assert_eq!(snapshot2.format_tray(), "$2.00");

    let now_plus = now.to_rfc3339();
    let mut f2 = OpenOptions::new().append(true).open(&session_file).unwrap();
    write!(
        f2,
        "{}{}",
        user_line(1, "p-1", "second prompt", &now_plus),
        assistant_line("m-2", "claude-sonnet-5-5", 1_000_000, 0, 0, 0, 0, &now_plus),
    )
    .unwrap();
    drop(f2);

    let third_report = run_ingest_tick(&mut index, env.claude_dir()).unwrap();
    assert!(third_report.entries_ingested > 0);

    let snapshot3 = query_today_cost(index.conn(), table, now).unwrap();
    assert_eq!(snapshot3.format_tray(), "$4.00");
}

#[test]
fn test_live_watch_ingest_thread_pipeline() {
    let env = FakeClaudeEnv::new();
    let session_file = env.create_session_file("sess-live-pipe");

    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("index.db");

    let changed_signal = Arc::new(AtomicBool::new(false));
    let changed_clone = changed_signal.clone();

    let mut ingest_handle = spawn_ingest_thread(
        db_path.clone(),
        vec![env.claude_dir().to_path_buf()],
        PathBuf::from(env!("CARGO_BIN_EXE_lumeter")),
        move |event| {
            if event == IngestEvent::IndexChanged {
                changed_clone.store(true, Ordering::SeqCst);
            }
        },
    );

    let ingest_sender = ingest_handle.sender();
    let mut watch_handle =
        spawn_watch_thread(vec![env.claude_dir().to_path_buf()], move |changed| {
            ingest_sender.changed(changed);
        });

    thread::sleep(Duration::from_millis(100));
    changed_signal.store(false, Ordering::SeqCst);

    let now = Local::now();
    let now_iso = now.to_rfc3339();
    let mut f = File::create(&session_file).unwrap();
    write!(
        f,
        "{}{}",
        user_line(0, "p-0", "start pipeline", &now_iso),
        assistant_line(
            "m-pipe-1",
            "claude-opus-5-5",
            1_000_000,
            0,
            0,
            0,
            0,
            &now_iso
        ),
    )
    .unwrap();
    drop(f);

    let start = std::time::Instant::now();
    let mut received = false;
    while start.elapsed() < Duration::from_secs(6) {
        if changed_signal.load(Ordering::SeqCst) {
            received = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(received);

    let readonly_conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    let table = PriceTable::embedded();
    let snapshot = query_today_cost(&readonly_conn, table, now).unwrap();
    assert_eq!(snapshot.format_tray(), "$4.00");

    watch_handle.stop();
    ingest_handle.stop();
}

#[test]
fn test_live_watch_under_constant_writes_triggers_within_six_seconds() {
    let env = FakeClaudeEnv::new();
    let session_file = env.create_session_file("sess-live-busy");
    let noise_file = env.claude_dir().join("noise.tmp");

    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("index.db");

    let changed_signal = Arc::new(AtomicBool::new(false));
    let changed_clone = changed_signal.clone();

    let mut ingest_handle = spawn_ingest_thread(
        db_path.clone(),
        vec![env.claude_dir().to_path_buf()],
        PathBuf::from(env!("CARGO_BIN_EXE_lumeter")),
        move |event| {
            if event == IngestEvent::IndexChanged {
                changed_clone.store(true, Ordering::SeqCst);
            }
        },
    );

    let ingest_sender = ingest_handle.sender();
    let mut watch_handle =
        spawn_watch_thread(vec![env.claude_dir().to_path_buf()], move |changed| {
            ingest_sender.changed(changed);
        });

    let stop_noise = Arc::new(AtomicBool::new(false));
    let stop_noise_clone = stop_noise.clone();
    let noise_handle = thread::spawn(move || {
        let mut count = 0u64;
        while !stop_noise_clone.load(Ordering::SeqCst) {
            count += 1;
            let _ = std::fs::write(&noise_file, format!("noise-{count}\n"));
            thread::sleep(Duration::from_millis(50));
        }
    });

    thread::sleep(Duration::from_millis(300));
    changed_signal.store(false, Ordering::SeqCst);

    let now = Local::now();
    let now_iso = now.to_rfc3339();
    let mut f = File::create(&session_file).unwrap();
    write!(
        f,
        "{}{}",
        user_line(0, "p-busy", "busy prompt", &now_iso),
        assistant_line(
            "m-busy-1",
            "claude-opus-5-5",
            1_000_000,
            0,
            0,
            0,
            0,
            &now_iso
        ),
    )
    .unwrap();
    drop(f);

    let start = std::time::Instant::now();
    let mut received = false;
    while start.elapsed() < Duration::from_secs(6) {
        if changed_signal.load(Ordering::SeqCst) {
            received = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    stop_noise.store(true, Ordering::SeqCst);
    let _ = noise_handle.join();

    assert!(received);

    let readonly_conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    let table = PriceTable::embedded();
    let snapshot = query_today_cost(&readonly_conn, table, now).unwrap();
    assert_eq!(snapshot.format_tray(), "$4.00");

    watch_handle.stop();
    ingest_handle.stop();
}
