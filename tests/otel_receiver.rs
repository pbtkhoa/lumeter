use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use lumeter::index::{Index, IndexSummary};
use lumeter::ingest::{IngestEvent, IngestSetup, ScanFolders, spawn_ingest_on_port};
use lumeter::otel::{OTEL_PORT, OtelApiRequest, spawn_otel};
use lumeter::price::PriceTable;
use lumeter::project::ProtectedAccess;
use lumeter::query::{
    DetailQuery, DetailSnapshot, DetailTarget, Filter, folders_on, query_detail_snapshot,
    query_sources_snapshot,
};
use lumeter::settings::{OtelFolder, Settings};
use lumeter::source::process::OsPidChecker;
use std::sync::Arc;
use tempfile::TempDir;

const SONNET: &str = "claude-sonnet-4-5-20250929";
const HAIKU: &str = "claude-haiku-5-5";

fn http_post(addr: SocketAddr, path: &str, content_type: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        addr.port(),
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, resp_body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, resp_body.to_string())
}

fn http_post_chunked(addr: SocketAddr, path: &str, body: &str) -> u16 {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mid = body.len() / 2;
    let part1 = &body[..mid];
    let part2 = &body[mid..];
    let payload = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        addr.port(),
        part1.len(),
        part1,
        part2.len(),
        part2
    );
    stream.write_all(payload.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    raw.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0)
}

fn otlp_batch(records_json: &str) -> String {
    format!(
        "{{\"resourceLogs\":[{{\"resource\":{{\"attributes\":[{{\"key\":\"service.name\",\"value\":{{\"stringValue\":\"claude-code\"}}}},{{\"key\":\"host.name\",\"value\":{{\"stringValue\":\"canary-host-name\"}}}},{{\"key\":\"user.email\",\"value\":{{\"stringValue\":\"secret-resource@example.com\"}}}}]}},\"scopeLogs\":[{{\"logRecords\":[{records_json}]}}]}}]}}"
    )
}

#[allow(clippy::too_many_arguments)]
fn api_request_record(
    session_id: &str,
    prompt_id: Option<&str>,
    request_id: &str,
    model: &str,
    ts: &str,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_create: u64,
) -> String {
    let prompt_attr = prompt_id.map_or_else(String::new, |pid| {
        format!("{{\"key\":\"prompt.id\",\"value\":{{\"stringValue\":\"{pid}\"}}}},")
    });
    format!(
        "{{\"attributes\":[\
         {{\"key\":\"event.name\",\"value\":{{\"stringValue\":\"claude_code.api_request\"}}}},\
         {{\"key\":\"event.timestamp\",\"value\":{{\"stringValue\":\"{ts}\"}}}},\
         {{\"key\":\"session.id\",\"value\":{{\"stringValue\":\"{session_id}\"}}}},\
         {prompt_attr}\
         {{\"key\":\"request_id\",\"value\":{{\"stringValue\":\"{request_id}\"}}}},\
         {{\"key\":\"model\",\"value\":{{\"stringValue\":\"{model}\"}}}},\
         {{\"key\":\"input_tokens\",\"value\":{{\"intValue\":\"{input}\"}}}},\
         {{\"key\":\"output_tokens\",\"value\":{{\"intValue\":{output}}}}},\
         {{\"key\":\"cache_read_tokens\",\"value\":{{\"intValue\":\"{cache_read}\"}}}},\
         {{\"key\":\"cache_creation_tokens\",\"value\":{{\"intValue\":\"{cache_create}\"}}}},\
         {{\"key\":\"user.email\",\"value\":{{\"stringValue\":\"canary.user@secret.invalid\"}}}},\
         {{\"key\":\"user.account_uuid\",\"value\":{{\"stringValue\":\"canary-acct-uuid-99\"}}}},\
         {{\"key\":\"user.account_id\",\"value\":{{\"stringValue\":\"canary-acct-id-88\"}}}},\
         {{\"key\":\"organization.id\",\"value\":{{\"stringValue\":\"canary-org-id-77\"}}}},\
         {{\"key\":\"user.id\",\"value\":{{\"stringValue\":\"canary-user-id-66\"}}}}\
         ]}}"
    )
}

struct OtelSandbox {
    dir: TempDir,
    claude_dir: PathBuf,
    project_dir: PathBuf,
    db_path: PathBuf,
    settings_path: PathBuf,
}

impl OtelSandbox {
    fn new(otel_on: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join(".claude");
        let project_dir = claude_dir.join("projects").join("-work-app");
        fs::create_dir_all(&project_dir).unwrap();
        let db_path = dir.path().join("lumeter").join("index.db");
        let settings_path = dir.path().join("lumeter").join("settings.toml");
        fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
        drop(Index::open(&db_path).unwrap());

        let mut settings = Settings::default();
        if otel_on {
            settings.otel_folders.push(OtelFolder {
                path: claude_dir.clone(),
                keys: vec!["CLAUDE_CODE_ENABLE_TELEMETRY".to_string()],
                ..OtelFolder::default()
            });
        }
        fs::write(&settings_path, toml::to_string(&settings).unwrap()).unwrap();

        Self {
            dir,
            claude_dir,
            project_dir,
            db_path,
            settings_path,
        }
    }

    fn set_otel(&self, otel_on: bool) {
        let mut settings = Settings::read(&self.settings_path);
        settings.otel_folders.clear();
        if otel_on {
            settings.otel_folders.push(OtelFolder {
                path: self.claude_dir.clone(),
                keys: vec!["CLAUDE_CODE_ENABLE_TELEMETRY".to_string()],
                ..OtelFolder::default()
            });
        }
        fs::write(&self.settings_path, toml::to_string(&settings).unwrap()).unwrap();
    }

    fn session_file(&self, session_id: &str) -> PathBuf {
        self.project_dir.join(format!("{session_id}.jsonl"))
    }

    fn write_session(&self, session_id: &str, lines: &[String]) {
        let mut file = File::create(self.session_file(session_id)).unwrap();
        file.write_all(lines.concat().as_bytes()).unwrap();
        file.flush().unwrap();
    }

    fn spawn(&self) -> (lumeter::ingest::IngestHandle, Receiver<IngestEvent>) {
        let (tx, rx) = channel();
        let handle = spawn_ingest_on_port(
            IngestSetup {
                db_path: self.db_path.clone(),
                folders: ScanFolders::reading(vec![self.claude_dir.clone()]),
                settings_path: Some(self.settings_path.clone()),
                scan_exe: PathBuf::from(env!("CARGO_BIN_EXE_lumeter")),
                protected: Arc::new(ProtectedAccess::default()),
                home_dir: Some(self.dir.path().to_path_buf()),
            },
            0,
            move |ev| {
                let _ = tx.send(ev);
            },
        );
        handle.sender().rescan(self.claude_dir.clone());
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(IngestEvent::Rescanned(_)) = rx.recv_timeout(Duration::from_millis(100)) {
                break;
            }
        }
        while rx.try_recv().is_ok() {}
        (handle, rx)
    }
}

fn wait_for_index_changed(rx: &Receiver<IngestEvent>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(IngestEvent::IndexChanged) = rx.recv_timeout(Duration::from_millis(100)) {
            return;
        }
    }
    panic!("timed out waiting for IndexChanged");
}

fn wait_for_otel_addr(handle: &lumeter::ingest::IngestHandle) -> SocketAddr {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(addr) = handle.otel_addr() {
            return addr;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for OTEL listener to bind");
}

fn user_line(session_id: &str, prompt_id: &str, ts: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"version\":\"2.1.319\",\"cwd\":\"/work/app\",\"sessionId\":\"{session_id}\",\"promptId\":\"{prompt_id}\",\"turnPosition\":{{\"promptIndex\":0,\"turnIndex\":0}},\"message\":{{\"content\":\"fix tests\"}}}}\n"
    )
}

fn assistant_line(
    session_id: &str,
    msg_id: &str,
    request_id: &str,
    model: &str,
    input: u64,
    output: u64,
    ts: &str,
) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"version\":\"2.1.319\",\"cwd\":\"/work/app\",\"sessionId\":\"{session_id}\",\"requestId\":\"{request_id}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{model}\",\"usage\":{{\"input_tokens\":{input},\"output_tokens\":{output}}}}}}}\n"
    )
}

fn cost_state_line(sonnet: (u64, u64), haiku: (u64, u64), ts: &str) -> String {
    format!(
        "{{\"type\":\"cost-state\",\"timestamp\":\"{ts}\",\"totalCostUSD\":1.0,\"modelUsage\":{{\"{SONNET}\":{{\"inputTokens\":{},\"outputTokens\":{},\"costUSD\":0.5}},\"{HAIKU}\":{{\"inputTokens\":{},\"outputTokens\":{},\"costUSD\":0.5}}}}}}\n",
        sonnet.0, sonnet.1, haiku.0, haiku.1
    )
}

fn recv_batches(rx: &Receiver<Vec<OtelApiRequest>>) -> Vec<OtelApiRequest> {
    let mut out = Vec::new();
    while let Ok(batch) = rx.recv_timeout(Duration::from_millis(50)) {
        out.extend(batch);
    }
    out
}

#[test]
fn otel_http_server_accepts_logs_json_refuses_metrics_and_drops_non_request_events() {
    assert_eq!(OTEL_PORT, 24318);
    let (tx, rx) = channel();
    let mut server = spawn_otel(0, move |batch| {
        let _ = tx.send(batch);
    })
    .unwrap();
    let addr = server.addr();
    assert!(addr.ip().is_loopback());

    let (metrics_status, _) = http_post(
        addr,
        "/v1/metrics",
        "application/json",
        "{\"resourceMetrics\":[]}",
    );
    assert_eq!(metrics_status, 404);

    let (proto_status, _) = http_post(addr, "/v1/logs", "application/x-protobuf", "binary");
    assert_eq!(proto_status, 415);

    let dropped_events = concat!(
        "{\"timeUnixNano\":\"1764600000000000000\",\"attributes\":[",
        "{\"key\":\"event.name\",\"value\":{\"stringValue\":\"claude_code.user_prompt\"}},",
        "{\"key\":\"session.id\",\"value\":{\"stringValue\":\"s-1\"}},",
        "{\"key\":\"prompt\",\"value\":{\"stringValue\":\"secret prompt\"}}",
        "]},",
        "{\"timeUnixNano\":\"1764600001000000000\",\"attributes\":[",
        "{\"key\":\"event.name\",\"value\":{\"stringValue\":\"claude_code.api_error\"}},",
        "{\"key\":\"session.id\",\"value\":{\"stringValue\":\"s-1\"}}",
        "]},"
    );
    let kept_event = api_request_record(
        "s-1",
        Some("p-1"),
        "req_011",
        HAIKU,
        "2026-12-01T10:00:02.000Z",
        1174,
        14,
        0,
        50,
    );
    let payload = otlp_batch(&format!("{dropped_events}{kept_event}"));
    let (logs_status, logs_body) = http_post(addr, "/v1/logs", "application/json", &payload);
    assert_eq!(logs_status, 200);
    assert!(logs_body.contains("partialSuccess"));

    let chunked_payload = otlp_batch(&api_request_record(
        "s-1",
        Some("p-1"),
        "req_012",
        HAIKU,
        "2026-12-01T10:00:03.000Z",
        20,
        5,
        0,
        0,
    ));
    assert_eq!(http_post_chunked(addr, "/v1/logs", &chunked_payload), 200);

    let received = recv_batches(&rx);
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].request_id.as_deref(), Some("req_011"));
    assert_eq!(received[0].input_tokens, 1174);
    assert_eq!(received[0].output_tokens, 14);
    assert_eq!(received[0].cache_creation_5m, 50);
    assert_eq!(received[1].request_id.as_deref(), Some("req_012"));

    server.stop();
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err());
}

#[test]
fn otel_thread_runs_only_while_some_folder_has_otel_on() {
    let box_off = OtelSandbox::new(false);
    let (mut handle, _rx) = box_off.spawn();
    assert_eq!(handle.otel_addr(), None);

    box_off.set_otel(true);
    handle.sender().sync_otel();
    let addr = wait_for_otel_addr(&handle);
    assert!(addr.ip().is_loopback());

    handle.sender().set_folders(ScanFolders::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    while handle.otel_addr().is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(handle.otel_addr(), None);
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err());

    box_off.set_otel(false);
    handle
        .sender()
        .set_folders(ScanFolders::reading(vec![box_off.claude_dir]));
    handle.sender().sync_otel();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(handle.otel_addr(), None);
    handle.stop();
}

#[test]
fn request_seen_in_both_otel_and_file_counts_once_in_either_order() {
    let sb = OtelSandbox::new(true);
    sb.write_session(
        "s-file-first",
        &[
            user_line("s-file-first", "p-a", "2026-12-01T10:00:00.000Z"),
            assistant_line(
                "s-file-first",
                "msg-a",
                "req_shared_a",
                SONNET,
                100,
                50,
                "2026-12-01T10:00:01.000Z",
            ),
        ],
    );

    let (mut handle, rx) = sb.spawn();
    let addr = wait_for_otel_addr(&handle);

    let batch_a = otlp_batch(&api_request_record(
        "s-file-first",
        Some("p-a"),
        "req_shared_a",
        SONNET,
        "2026-12-01T10:00:01.000Z",
        100,
        50,
        0,
        0,
    ));
    assert_eq!(
        http_post(addr, "/v1/logs", "application/json", &batch_a).0,
        200
    );
    wait_for_index_changed(&rx);

    let batch_b = otlp_batch(&api_request_record(
        "s-otel-first",
        Some("p-b"),
        "req_shared_b",
        SONNET,
        "2026-12-01T11:00:01.000Z",
        200,
        80,
        0,
        0,
    ));
    assert_eq!(
        http_post(addr, "/v1/logs", "application/json", &batch_b).0,
        200
    );
    wait_for_index_changed(&rx);

    sb.write_session(
        "s-otel-first",
        &[
            user_line("s-otel-first", "p-b", "2026-12-01T11:00:00.000Z"),
            assistant_line(
                "s-otel-first",
                "msg-b",
                "req_shared_b",
                SONNET,
                200,
                80,
                "2026-12-01T11:00:01.000Z",
            ),
        ],
    );
    handle.sender().trigger();
    wait_for_index_changed(&rx);

    let index = Index::open_fast(&sb.db_path).unwrap();
    let summary: IndexSummary = index.get_summary().unwrap();
    assert_eq!(summary.requests_count, 2);
    let u_a = index.get_session_total_usage("s-file-first").unwrap();
    assert_eq!(u_a[SONNET].input_tokens, 100);
    assert_eq!(u_a[SONNET].output_tokens, 50);
    let u_b = index.get_session_total_usage("s-otel-first").unwrap();
    assert_eq!(u_b[SONNET].input_tokens, 200);
    assert_eq!(u_b[SONNET].output_tokens, 80);

    let turn_b_rows: u64 = index
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM turn_aggregates WHERE session_id = 's-otel-first' AND turn_id = 's-otel-first:t0';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(turn_b_rows, 1);

    let msg_b_present: bool = index
        .conn()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM request_journal WHERE message_id = 'msg-b');",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(msg_b_present);
    handle.stop();
}

#[test]
fn otel_only_request_joins_turn_via_prompt_id_and_prunes_with_transcript_file() {
    let sb = OtelSandbox::new(true);
    sb.write_session(
        "s-helper",
        &[
            user_line("s-helper", "p-helper", "2026-12-01T10:00:00.000Z"),
            assistant_line(
                "s-helper",
                "msg-main",
                "req_main",
                SONNET,
                100,
                50,
                "2026-12-01T10:00:01.000Z",
            ),
        ],
    );

    let (mut handle, rx) = sb.spawn();
    let addr = wait_for_otel_addr(&handle);

    let helper_batch = otlp_batch(&api_request_record(
        "s-helper",
        Some("p-helper"),
        "req_title",
        HAIKU,
        "2026-12-01T10:00:02.000Z",
        1174,
        14,
        0,
        0,
    ));
    assert_eq!(
        http_post(addr, "/v1/logs", "application/json", &helper_batch).0,
        200
    );
    wait_for_index_changed(&rx);

    let index = Index::open_fast(&sb.db_path).unwrap();
    let detail = query_detail_snapshot(
        index.conn(),
        PriceTable::embedded(),
        &DetailQuery {
            target: DetailTarget::Turn {
                session_id: "s-helper".to_string(),
                turn_id: "s-helper:t0".to_string(),
            },
            period: None,
            filter: Filter::default(),
        },
        std::slice::from_ref(&sb.claude_dir),
        &OsPidChecker,
        &chrono::Local::now(),
    )
    .unwrap()
    .unwrap();
    let DetailSnapshot::Turn(turn) = detail else {
        panic!("expected turn detail");
    };
    assert_eq!(turn.main_models.len(), 2);
    assert_eq!(turn.summary.usage.input_tokens, 1274);
    assert_eq!(turn.summary.usage.output_tokens, 64);

    let otel_folder: String = index
        .conn()
        .query_row(
            "SELECT f.value FROM request_journal j
             JOIN journal_text f ON f.id = j.data_folder_ref
             WHERE j.message_id = 'otel:req_title';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(otel_folder, sb.claude_dir.to_string_lossy());
    drop(index);

    fs::remove_file(sb.session_file("s-helper")).unwrap();
    handle.sender().rescan(sb.claude_dir.clone());
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(IngestEvent::Rescanned(_)) = rx.recv_timeout(Duration::from_millis(100)) {
            break;
        }
    }

    let after = Index::open_fast(&sb.db_path).unwrap();
    let journal_left: u64 = after
        .conn()
        .query_row("SELECT COUNT(*) FROM request_journal;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal_left, 0);
    let u = after.get_session_total_usage("s-helper").unwrap();
    assert_eq!(u[HAIKU].input_tokens, 1174);
    handle.stop();
}

#[test]
fn late_otel_event_recomputes_and_shrinks_background_usage() {
    let sb = OtelSandbox::new(true);
    sb.write_session(
        "s-late",
        &[
            user_line("s-late", "p-late", "2026-12-01T10:00:00.000Z"),
            assistant_line(
                "s-late",
                "msg-main",
                "req_main",
                SONNET,
                100,
                50,
                "2026-12-01T10:00:05.000Z",
            ),
            cost_state_line((100, 50), (1500, 50), "2026-12-01T10:00:10.000Z"),
        ],
    );

    let (mut handle, rx) = sb.spawn();
    let addr = wait_for_otel_addr(&handle);

    let initial = Index::open_fast(&sb.db_path).unwrap();
    let (bg_in, bg_out): (u64, u64) = initial
        .conn()
        .query_row(
            "SELECT COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0)
             FROM turn_aggregates WHERE session_id = 's-late' AND turn_id LIKE '%:background:%';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((bg_in, bg_out), (1500, 50));
    drop(initial);

    let late_partial = otlp_batch(&api_request_record(
        "s-late",
        Some("p-late"),
        "req_haiku_1",
        HAIKU,
        "2026-12-01T10:00:08.000Z",
        1000,
        30,
        0,
        0,
    ));
    assert_eq!(
        http_post(addr, "/v1/logs", "application/json", &late_partial).0,
        200
    );
    wait_for_index_changed(&rx);

    let mid = Index::open_fast(&sb.db_path).unwrap();
    let (bg_in, bg_out): (u64, u64) = mid
        .conn()
        .query_row(
            "SELECT COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0)
             FROM turn_aggregates WHERE session_id = 's-late' AND turn_id LIKE '%:background:%';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((bg_in, bg_out), (500, 20));
    let total_mid = mid.get_session_total_usage("s-late").unwrap();
    assert_eq!(total_mid[HAIKU].input_tokens, 1500);
    assert_eq!(total_mid[HAIKU].output_tokens, 50);
    drop(mid);

    let late_rest = otlp_batch(&api_request_record(
        "s-late",
        Some("p-late"),
        "req_haiku_2",
        HAIKU,
        "2026-12-01T10:00:09.000Z",
        500,
        20,
        0,
        0,
    ));
    assert_eq!(
        http_post(addr, "/v1/logs", "application/json", &late_rest).0,
        200
    );
    wait_for_index_changed(&rx);

    let final_idx = Index::open_fast(&sb.db_path).unwrap();
    let bg_rows: u64 = final_idx
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM turn_aggregates
             WHERE session_id = 's-late' AND turn_id LIKE '%:background:%';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bg_rows, 0);
    let total_final = final_idx.get_session_total_usage("s-late").unwrap();
    assert_eq!(total_final[HAIKU].input_tokens, 1500);
    assert_eq!(total_final[HAIKU].output_tokens, 50);
    handle.stop();
}

#[test]
fn personal_fields_are_dropped_and_never_stored_in_index() {
    let sb = OtelSandbox::new(true);
    let (mut handle, rx) = sb.spawn();
    let addr = wait_for_otel_addr(&handle);

    let payload = otlp_batch(&api_request_record(
        "s-privacy",
        Some("p-priv"),
        "req_priv",
        HAIKU,
        "2026-12-01T10:00:02.000Z",
        100,
        10,
        0,
        0,
    ));
    assert_eq!(
        http_post(addr, "/v1/logs", "application/json", &payload).0,
        200
    );
    wait_for_index_changed(&rx);
    handle.stop();

    let index = Index::open_fast(&sb.db_path).unwrap();
    index
        .conn()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    drop(index);

    let mut combined = fs::read(&sb.db_path).unwrap();
    for suffix in ["-wal", "-shm"] {
        let mut p = sb.db_path.as_os_str().to_os_string();
        p.push(suffix);
        if let Ok(bytes) = fs::read(Path::new(&p)) {
            combined.extend(bytes);
        }
    }
    let haystack = String::from_utf8_lossy(&combined);
    for forbidden in [
        "canary.user@secret.invalid",
        "secret-resource@example.com",
        "canary-acct-uuid-99",
        "canary-acct-id-88",
        "canary-org-id-77",
        "canary-user-id-66",
        "canary-host-name",
    ] {
        assert!(
            !haystack.contains(forbidden),
            "personal field leaked into index files: {forbidden}"
        );
    }
}

#[test]
fn real_style_body_with_short_event_name_and_unprompted_otel_background_work() {
    let sb = OtelSandbox::new(true);
    sb.write_session(
        "s-unprompted",
        &[
            user_line("s-unprompted", "p-1", "2026-12-01T10:00:00.000Z"),
            assistant_line(
                "s-unprompted",
                "msg-1",
                "req_main_1",
                SONNET,
                100,
                50,
                "2026-12-01T10:00:01.000Z",
            ),
            cost_state_line((100, 50), (400, 30), "2026-12-01T10:00:05.000Z"),
        ],
    );

    let (mut handle, rx) = sb.spawn();
    let addr = wait_for_otel_addr(&handle);

    let real_style_payload = otlp_batch(
        "{\"body\":{\"stringValue\":\"claude_code.user_prompt\"},\"attributes\":[\
         {\"key\":\"event.name\",\"value\":{\"stringValue\":\"user_prompt\"}},\
         {\"key\":\"session.id\",\"value\":{\"stringValue\":\"s-unprompted\"}}\
         ]},\
         {\"body\":{\"stringValue\":\"claude_code.api_request\"},\"attributes\":[\
         {\"key\":\"event.name\",\"value\":{\"stringValue\":\"api_request\"}},\
         {\"key\":\"event.timestamp\",\"value\":{\"stringValue\":\"2026-12-01T10:00:04.000Z\"}},\
         {\"key\":\"session.id\",\"value\":{\"stringValue\":\"s-unprompted\"}},\
         {\"key\":\"request_id\",\"value\":{\"stringValue\":\"req_bg_otel\"}},\
         {\"key\":\"model\",\"value\":{\"stringValue\":\"claude-haiku-5-5\"}},\
         {\"key\":\"input_tokens\",\"value\":{\"intValue\":\"400\"}},\
         {\"key\":\"output_tokens\",\"value\":{\"intValue\":\"30\"}}\
         ]}",
    );
    assert_eq!(
        http_post(addr, "/v1/logs", "application/json", &real_style_payload).0,
        200
    );
    wait_for_index_changed(&rx);

    let index = Index::open_fast(&sb.db_path).unwrap();
    let summary = index.get_summary().unwrap();
    assert_eq!(summary.turns_count, 1);
    let total = index.get_session_total_usage("s-unprompted").unwrap();
    assert_eq!(total[HAIKU].input_tokens, 400);
    assert_eq!(total[HAIKU].output_tokens, 30);

    let cost_state_bg_rows: u64 = index
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM turn_aggregates
             WHERE session_id = 's-unprompted'
               AND turn_id LIKE '%:background:%'
               AND turn_id NOT LIKE '%:background:otel';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cost_state_bg_rows, 0);
    handle.stop();
}

fn otel_last_event_ms(sb: &OtelSandbox) -> Option<i64> {
    let index = Index::open(&sb.db_path).unwrap();
    let snapshot = query_sources_snapshot(
        index.conn(),
        &folders_on(std::slice::from_ref(&sb.claude_dir)),
    )
    .unwrap();
    snapshot.folders[0].otel_last_event_ms
}

#[test]
fn otel_status_on_sources_follows_events_received_not_settings_json() {
    let sb = OtelSandbox::new(true);
    fs::write(
        sb.claude_dir.join("settings.json"),
        "{\"env\":{\"CLAUDE_CODE_ENABLE_TELEMETRY\":\"1\",\"OTEL_LOGS_EXPORTER\":\"otlp\",\"OTEL_EXPORTER_OTLP_LOGS_ENDPOINT\":\"http://127.0.0.1:24318/v1/logs\"}}",
    )
    .unwrap();
    sb.write_session(
        "s-status",
        &[
            user_line("s-status", "p-s", "2026-12-01T10:00:00.000Z"),
            assistant_line(
                "s-status",
                "msg-s",
                "req_status",
                SONNET,
                100,
                50,
                "2026-12-01T10:00:01.000Z",
            ),
        ],
    );

    let (mut handle, rx) = sb.spawn();
    assert_eq!(otel_last_event_ms(&sb), None);

    let addr = wait_for_otel_addr(&handle);
    let seen_in_file = otlp_batch(&api_request_record(
        "s-status",
        Some("p-s"),
        "req_status",
        SONNET,
        "2026-12-01T10:00:01.000Z",
        100,
        50,
        0,
        0,
    ));
    assert_eq!(
        http_post(addr, "/v1/logs", "application/json", &seen_in_file).0,
        200
    );
    wait_for_index_changed(&rx);
    assert_eq!(otel_last_event_ms(&sb), Some(1_796_119_201_000));

    let older = otlp_batch(&api_request_record(
        "s-status",
        None,
        "req_status_older",
        HAIKU,
        "2026-12-01T09:00:00.000Z",
        10,
        2,
        0,
        0,
    ));
    assert_eq!(
        http_post(addr, "/v1/logs", "application/json", &older).0,
        200
    );
    wait_for_index_changed(&rx);
    assert_eq!(otel_last_event_ms(&sb), Some(1_796_119_201_000));
    handle.stop();
}
