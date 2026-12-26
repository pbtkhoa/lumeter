use std::fs::{File, create_dir_all, remove_file};
use std::io::Write;
use std::path::PathBuf;

use chrono::{DateTime, Local, SecondsFormat};
use lumeter::index::Index;
use lumeter::ingest::ingest_claude_folder;
use lumeter::otel::OtelApiRequest;
use lumeter::price::{CostSummary, PriceTable};
use lumeter::query::{Filter, PeriodSelection, query_history_snapshot, query_today_cost};
use serde_json::json;
use tempfile::TempDir;

const SONNET: &str = "claude-sonnet-5-5";

struct FakeHome {
    _temp: TempDir,
    claude: PathBuf,
}

impl FakeHome {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let claude = temp.path().join(".claude");
        create_dir_all(claude.join("projects").join("app")).unwrap();
        Self {
            _temp: temp,
            claude,
        }
    }

    fn write(&self, session: &str, lines: &[String]) -> PathBuf {
        let path = self
            .claude
            .join("projects")
            .join("app")
            .join(format!("{session}.jsonl"));
        let mut file = File::create(&path).unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
        path
    }

    fn scan(&self, index: &mut Index) {
        ingest_claude_folder(index, &self.claude).unwrap();
    }
}

fn utc(now: DateTime<Local>) -> String {
    now.to_utc().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn prompt(now: DateTime<Local>, id: &str) -> String {
    json!({
        "type": "user", "timestamp": utc(now), "promptId": id,
        "message": {"content": "go"}
    })
    .to_string()
}

fn answer(now: DateTime<Local>, id: &str) -> String {
    json!({
        "type": "assistant", "timestamp": utc(now),
        "message": {"id": id, "model": SONNET, "usage": {"input_tokens": 1_000_000, "output_tokens": 0}}
    })
    .to_string()
}

fn tray(index: &Index, now: DateTime<Local>) -> CostSummary {
    query_today_cost(index.conn(), PriceTable::embedded(), now).unwrap()
}

fn history(index: &Index, now: DateTime<Local>) -> CostSummary {
    query_history_snapshot(
        index.conn(),
        PriceTable::embedded(),
        &PeriodSelection::Today,
        &Filter::default(),
        now,
    )
    .unwrap()
    .total_cost
}

#[test]
fn a_session_deleted_today_still_counts_in_the_tray_as_it_does_in_history() {
    let now = Local::now();
    let home = FakeHome::new();
    let gone = home.write("s-gone", &[prompt(now, "p1"), answer(now, "m1")]);
    home.write("s-kept", &[prompt(now, "p2"), answer(now, "m2")]);
    let mut index = Index::open_in_memory().unwrap();
    home.scan(&mut index);

    remove_file(gone).unwrap();
    home.scan(&mut index);

    assert_eq!(history(&index, now), CostSummary::Known(4.0));
    assert_eq!(tray(&index, now), CostSummary::Known(4.0));
}

#[test]
fn a_prompt_with_no_answer_yet_leaves_the_tray_cost_exact() {
    let now = Local::now();
    let home = FakeHome::new();
    home.write("s-1", &[prompt(now, "p1"), answer(now, "m1")]);
    home.write("s-2", &[prompt(now, "p2")]);
    let mut index = Index::open_in_memory().unwrap();
    home.scan(&mut index);

    assert_eq!(tray(&index, now), CostSummary::Known(2.0));
}

#[test]
fn a_request_seen_by_otel_before_its_log_line_counts_once_in_the_tray() {
    let now = Local::now();
    let home = FakeHome::new();
    let mut index = Index::open_in_memory().unwrap();
    let folder = home.claude.to_string_lossy().into_owned();
    let request = OtelApiRequest {
        session_id: "s-1".into(),
        request_id: Some("req-1".into()),
        model: SONNET.into(),
        input_tokens: 1_000_000,
        timestamp_ms: now.timestamp_millis(),
        prompt_id: None,
        is_subagent: false,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_creation_5m: 0,
        cache_creation_1h: 0,
    };
    index
        .record_otel_requests(&[request], &|_| Some(folder.clone()))
        .unwrap();
    assert_eq!(tray(&index, now), CostSummary::Known(2.0));

    let mut logged: serde_json::Value = serde_json::from_str(&answer(now, "m1")).unwrap();
    logged["requestId"] = json!("req-1");
    home.write("s-1", &[prompt(now, "p1"), logged.to_string()]);
    home.scan(&mut index);

    assert_eq!(tray(&index, now), CostSummary::Known(2.0));
}
