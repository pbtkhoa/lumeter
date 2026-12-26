use std::fmt::Write as _;
use std::fs::{File, OpenOptions, create_dir_all, remove_dir_all};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::Duration;

use chrono::{Local, TimeZone};
use lumeter::index::{CURRENT_READER_VERSION, HistoryCut, Index};
use lumeter::ingest::{
    IngestEvent, IngestSetup, SCAN_COMMAND, ScanFolders, ingest_folders_with_fs, spawn_ingest,
};
use lumeter::price::PriceTable;
use lumeter::project::{OsFileSystem, ProtectedAccess};
use lumeter::query::{
    Filter, HeavyQuery, HeavySort, HeavyTab, PeriodSelection, ProjectLabels, hide_data_folders,
    query_heavy_snapshot, query_history_snapshot, query_sources_snapshot,
};
use lumeter::quota::QuotaWindow;
use lumeter::source::folders::{FolderAgent, ListedFolder};
use rusqlite::{Connection, OpenFlags};
use std::sync::Arc;
use tempfile::TempDir;

const OPUS: &str = "claude-opus-5-5";
const CHUNK: u64 = 16 * 1024 * 1024;

struct FakeHome {
    temp: TempDir,
}

impl FakeHome {
    fn new() -> Self {
        Self {
            temp: tempfile::tempdir().unwrap(),
        }
    }

    fn home(&self) -> &Path {
        self.temp.path()
    }

    fn folder(&self, name: &str) -> PathBuf {
        let dir = self.home().join(name);
        create_dir_all(dir.join("projects")).unwrap();
        dir
    }

    fn db_path(&self) -> PathBuf {
        self.home().join("lumeter").join("index.db")
    }

    fn index(&self) -> Index {
        Index::open(&self.db_path()).unwrap()
    }
}

fn session_file(data_folder: &Path, session_id: &str) -> PathBuf {
    let dir = data_folder.join("projects").join("-work-demo");
    create_dir_all(&dir).unwrap();
    dir.join(format!("{session_id}.jsonl"))
}

fn write_turn_session(
    data_folder: &Path,
    session_id: &str,
    turns: &[(&str, &str, &str, u64, u64)],
) {
    let mut lines = String::new();
    for (idx, (ts_user, ts_asst, prompt, input_tok, output_tok)) in turns.iter().enumerate() {
        let _ = writeln!(
            lines,
            "{{\"type\":\"user\",\"timestamp\":\"{ts_user}\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"{session_id}\",\"promptId\":\"{session_id}-p{idx}\",\"turnPosition\":{{\"promptIndex\":{idx},\"turnIndex\":0}},\"message\":{{\"content\":\"{prompt}\"}}}}"
        );
        let _ = writeln!(
            lines,
            "{{\"type\":\"assistant\",\"timestamp\":\"{ts_asst}\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"{session_id}\",\"requestId\":\"r-{session_id}-{idx}\",\"message\":{{\"id\":\"m-{session_id}-{idx}\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":{input_tok},\"output_tokens\":{output_tok}}}}}}}"
        );
    }
    File::create(session_file(data_folder, session_id))
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();
}

fn utc_ms(ts: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(ts)
        .unwrap()
        .timestamp_millis()
}

fn read_conn(db_path: &Path, hidden: &[&Path]) -> Connection {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let hidden: Vec<String> = hidden
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    hide_data_folders(&conn, &hidden).unwrap();
    conn
}

fn nov_period() -> PeriodSelection {
    PeriodSelection::Custom {
        start_date: "2026-11-01".to_string(),
        end_date: "2026-11-30".to_string(),
    }
}

fn heavy_session_ids(conn: &Connection) -> Vec<String> {
    let snap = query_heavy_snapshot(
        conn,
        PriceTable::embedded(),
        &HeavyQuery {
            tab: HeavyTab::Sessions,
            period: nov_period(),
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        Local.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap(),
    )
    .unwrap();
    snap.rows.into_iter().map(|r| r.id).collect()
}

fn rescan_child(index: &Index, db_path: &Path, folders: &[&Path]) {
    index
        .conn()
        .execute("DELETE FROM file_cursor;", [])
        .unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_lumeter"));
    cmd.arg(SCAN_COMMAND).arg("--index").arg(db_path);
    for folder in folders {
        cmd.arg(folder);
    }
    assert!(cmd.status().unwrap().success());
}

fn sample_quota(fetched_at: &str, resets_at: &str, percent: f64) -> QuotaWindow {
    QuotaWindow {
        window_key: "five_hour".to_string(),
        label: "5-hour".to_string(),
        percent,
        resets_at_ms: utc_ms(resets_at),
        fetched_at_ms: utc_ms(fetched_at),
        sort_order: 0,
    }
}

fn seed_three_folders(home: &FakeHome) -> (PathBuf, PathBuf, PathBuf) {
    let claude_on = home.folder(".claude");
    let claude_off = home.folder(".claude-off");
    let claude_gone = home.folder(".claude-gone");

    for (folder, session_id, ts, label, in_tok, out_tok) in [
        (&claude_on, "s-old", "2026-11-10T10", "old on", 100, 50),
        (&claude_on, "s-keep", "2026-11-20T10", "new on", 200, 80),
        (
            &claude_off,
            "s-off-old",
            "2026-11-11T10",
            "old off",
            300,
            90,
        ),
        (
            &claude_off,
            "s-off-keep",
            "2026-11-21T10",
            "new off",
            400,
            100,
        ),
        (
            &claude_gone,
            "s-gone-old",
            "2026-11-12T10",
            "old gone",
            500,
            120,
        ),
    ] {
        let ts_user = format!("{ts}:00:00Z");
        let ts_asst = format!("{ts}:01:00Z");
        write_turn_session(
            folder,
            session_id,
            &[(&ts_user, &ts_asst, label, in_tok, out_tok)],
        );
    }
    (claude_on, claude_off, claude_gone)
}

#[test]
fn delete_before_removes_rows_across_on_off_and_gone_folders_and_blocks_rescan() {
    let home = FakeHome::new();
    let (claude_on, claude_off, claude_gone) = seed_three_folders(&home);

    let mut index = home.index();
    ingest_folders_with_fs(
        &mut index,
        &[claude_on.clone(), claude_off.clone(), claude_gone.clone()],
        &OsFileSystem,
        CHUNK,
    )
    .unwrap();
    index
        .replace_folder_quota(
            &claude_on.to_string_lossy(),
            "Claude Code",
            &[sample_quota(
                "2026-11-22T10:00:00Z",
                "2026-11-22T15:00:00Z",
                42.0,
            )],
        )
        .unwrap();
    let labels_before = ProjectLabels::load(index.conn()).unwrap();
    assert_eq!(labels_before.label("/work/demo"), "Project A");
    remove_dir_all(&claude_gone).unwrap();

    let cut = utc_ms("2026-11-15T00:00:00Z");
    index.delete_history(HistoryCut::Before(cut)).unwrap();
    assert_eq!(index.history_floor().unwrap(), Some(cut));
    assert_eq!(ProjectLabels::load(index.conn()).unwrap(), labels_before);
    assert_eq!(
        index
            .folder_quota(&claude_on.to_string_lossy())
            .unwrap()
            .len(),
        1
    );

    let listed = vec![
        ListedFolder {
            agent: FolderAgent::ClaudeCode,
            path: claude_on.clone(),
            off: false,
            gone: false,
            blocked: false,
        },
        ListedFolder {
            agent: FolderAgent::ClaudeCode,
            path: claude_off.clone(),
            off: true,
            gone: false,
            blocked: false,
        },
        ListedFolder {
            agent: FolderAgent::ClaudeCode,
            path: claude_gone,
            off: false,
            gone: true,
            blocked: false,
        },
    ];
    let conn = read_conn(&home.db_path(), &[&claude_off]);
    let hist = query_history_snapshot(
        &conn,
        PriceTable::embedded(),
        &nov_period(),
        &Filter::default(),
        Local.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap(),
    )
    .unwrap();
    assert_eq!(hist.total_usage.input_tokens, 200);
    assert_eq!(hist.total_usage.output_tokens, 80);

    let conn_all = read_conn(&home.db_path(), &[]);
    assert_eq!(heavy_session_ids(&conn_all), ["s-off-keep", "s-keep"]);

    let sources = query_sources_snapshot(&conn, &listed).unwrap();
    assert_eq!(sources.folders.len(), 2);
    assert_eq!(sources.folders[0].sessions, 1);
    assert_eq!(sources.folders[1].sessions, 1);
    assert!(sources.history.index_path.is_some());
    assert!(sources.history.index_size_bytes > 0);
    drop(conn);
    drop(conn_all);

    rescan_child(&index, &home.db_path(), &[&claude_on, &claude_off]);
    let reopened = home.index();
    let conn_after = read_conn(&home.db_path(), &[]);
    assert_eq!(heavy_session_ids(&conn_after), ["s-off-keep", "s-keep"]);
    assert_eq!(reopened.history_floor().unwrap(), Some(cut));
}

#[test]
fn delete_all_clears_everything_keeps_labels_and_quota_and_allows_future_work() {
    let home = FakeHome::new();
    let claude = home.folder(".claude");
    write_turn_session(
        &claude,
        "s-1",
        &[(
            "2026-11-20T10:02:00Z",
            "2026-11-20T10:03:00Z",
            "before delete",
            150,
            60,
        )],
    );

    let mut index = home.index();
    ingest_folders_with_fs(
        &mut index,
        std::slice::from_ref(&claude),
        &OsFileSystem,
        CHUNK,
    )
    .unwrap();
    index
        .record_read_error(
            &claude.to_string_lossy(),
            &session_file(&claude, "s-1").to_string_lossy(),
            9,
            "not valid JSON",
            utc_ms("2026-11-20T10:04:00Z"),
        )
        .unwrap();
    index
        .replace_folder_quota(
            &claude.to_string_lossy(),
            "Claude Code",
            &[sample_quota(
                "2026-11-20T10:05:00Z",
                "2026-11-20T15:00:00Z",
                25.0,
            )],
        )
        .unwrap();
    let labels_before = ProjectLabels::load(index.conn()).unwrap();
    let ro_conn = read_conn(&home.db_path(), &[]);

    let delete_at = utc_ms("2026-11-20T10:06:00Z");
    index.delete_history(HistoryCut::All(delete_at)).unwrap();
    assert_eq!(index.history_floor().unwrap(), Some(delete_at));
    assert_eq!(index.oldest_day_ms().unwrap(), None);
    assert_eq!(ProjectLabels::load(index.conn()).unwrap(), labels_before);
    assert_eq!(
        index.folder_quota(&claude.to_string_lossy()).unwrap().len(),
        1
    );

    let sources = query_sources_snapshot(
        &ro_conn,
        &[ListedFolder {
            agent: FolderAgent::ClaudeCode,
            path: claude.clone(),
            off: false,
            gone: false,
            blocked: false,
        }],
    )
    .unwrap();
    assert_eq!(sources.folders[0].sessions, 0);
    assert_eq!(sources.folders[0].read_errors_total, 0);
    assert_eq!(sources.history.oldest_day_ms, None);

    rescan_child(&index, &home.db_path(), &[&claude]);
    let hist_empty = query_history_snapshot(
        &ro_conn,
        PriceTable::embedded(),
        &nov_period(),
        &Filter::default(),
        Local.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap(),
    )
    .unwrap();
    assert_eq!(hist_empty.total_usage.total_tokens(), 0);

    OpenOptions::new()
        .append(true)
        .open(session_file(&claude, "s-1"))
        .unwrap()
        .write_all(
            b"{\"type\":\"user\",\"timestamp\":\"2026-11-20T10:07:00Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-1\",\"promptId\":\"s-1-p1\",\"turnPosition\":{\"promptIndex\":1,\"turnIndex\":0},\"message\":{\"content\":\"after delete\"}}\n{\"type\":\"assistant\",\"timestamp\":\"2026-11-20T10:08:00Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-1\",\"requestId\":\"r-s-1-1\",\"message\":{\"id\":\"m-s-1-1\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":50,\"output_tokens\":20}}}\n",
        )
        .unwrap();

    ingest_folders_with_fs(&mut index, &[claude], &OsFileSystem, CHUNK).unwrap();
    let hist_after = query_history_snapshot(
        &ro_conn,
        PriceTable::embedded(),
        &nov_period(),
        &Filter::default(),
        Local.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap(),
    )
    .unwrap();
    assert_eq!(hist_after.total_usage.input_tokens, 50);
    assert_eq!(hist_after.total_usage.output_tokens, 20);
}

#[test]
fn reader_version_reread_never_imports_below_the_floor() {
    let home = FakeHome::new();
    let claude = home.folder(".claude");
    write_turn_session(
        &claude,
        "s-span",
        &[
            (
                "2026-11-10T10:00:00Z",
                "2026-11-10T10:01:00Z",
                "before cut",
                100,
                40,
            ),
            (
                "2026-11-20T10:00:00Z",
                "2026-11-20T10:01:00Z",
                "after cut",
                250,
                75,
            ),
        ],
    );
    write_turn_session(
        &claude,
        "s-only-old",
        &[(
            "2026-11-10T09:00:00Z",
            "2026-11-10T09:01:00Z",
            "only old",
            300,
            90,
        )],
    );

    let mut index = home.index();
    ingest_folders_with_fs(
        &mut index,
        std::slice::from_ref(&claude),
        &OsFileSystem,
        CHUNK,
    )
    .unwrap();

    let cut = utc_ms("2026-11-15T00:00:00Z");
    index.delete_history(HistoryCut::Before(cut)).unwrap();

    index
        .conn()
        .execute_batch(
            "UPDATE turn_aggregates SET reader_version = 1;
             UPDATE request_journal SET reader_version = 1;
             INSERT OR IGNORE INTO session_rereads (session_id) VALUES ('s-only-old');",
        )
        .unwrap();

    ingest_folders_with_fs(&mut index, &[claude], &OsFileSystem, CHUNK).unwrap();

    let conn = read_conn(&home.db_path(), &[]);
    let hist = query_history_snapshot(
        &conn,
        PriceTable::embedded(),
        &PeriodSelection::Custom {
            start_date: "2026-11-01".to_string(),
            end_date: "2026-11-30".to_string(),
        },
        &Filter::default(),
        Local.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap(),
    )
    .unwrap();
    assert_eq!(hist.total_usage.input_tokens, 250);
    assert_eq!(hist.total_usage.output_tokens, 75);

    let version: u32 = conn
        .query_row(
            "SELECT MIN(reader_version) FROM turn_aggregates WHERE session_id = 's-span';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, CURRENT_READER_VERSION);
    let old_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM turn_aggregates WHERE session_id = 's-only-old';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_rows, 0);
}

#[test]
fn delete_before_clamps_straddling_turn_and_ignores_pre_floor_background_usage() {
    let home = FakeHome::new();
    let claude = home.folder(".claude");
    let path = session_file(&claude, "s-straddle");
    let lines = concat!(
        "{\"type\":\"user\",\"timestamp\":\"2026-11-14T23:55:00Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-straddle\",\"promptId\":\"p-0\",\"turnPosition\":{\"promptIndex\":0,\"turnIndex\":0},\"message\":{\"content\":\"late night\"}}\n",
        "{\"type\":\"assistant\",\"timestamp\":\"2026-11-15T00:05:00Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-straddle\",\"requestId\":\"r-0\",\"message\":{\"id\":\"m-0\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":25}}}\n",
        "{\"type\":\"cost-state\",\"timestamp\":\"2026-11-14T23:59:00Z\",\"modelUsage\":{\"claude-haiku-5-5\":{\"inputTokens\":500,\"outputTokens\":50}}}\n"
    );
    File::create(&path)
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();

    let mut index = home.index();
    ingest_folders_with_fs(
        &mut index,
        std::slice::from_ref(&claude),
        &OsFileSystem,
        CHUNK,
    )
    .unwrap();

    let cut = utc_ms("2026-11-15T00:00:00Z");
    index.delete_history(HistoryCut::Before(cut)).unwrap();

    let conn = read_conn(&home.db_path(), &[]);
    let bg_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM turn_aggregates WHERE turn_id LIKE '%:background:%';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bg_rows, 0);

    let min_start: i64 = conn
        .query_row("SELECT MIN(turn_start_ms) FROM turn_aggregates;", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(min_start >= cut);

    index
        .conn()
        .execute("DELETE FROM file_cursor;", [])
        .unwrap();
    ingest_folders_with_fs(&mut index, &[claude], &OsFileSystem, CHUNK).unwrap();

    let bg_rows_after: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM turn_aggregates WHERE turn_id LIKE '%:background:%';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bg_rows_after, 0);
}

#[test]
fn codex_and_antigravity_respect_history_floor_on_rescan() {
    let home = FakeHome::new();
    let codex = home.home().join(".codex");
    create_dir_all(codex.join("sessions/2026/11/10")).unwrap();
    let thread = "019a0000-0000-7000-8000-000000000001";
    let rollout = codex.join(format!(
        "sessions/2026/11/10/rollout-2026-11-10T10-00-00-{thread}.jsonl"
    ));
    let codex_lines = concat!(
        "{\"timestamp\":\"2026-11-10T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"019a0000-0000-7000-8000-000000000001\",\"session_id\":\"019a0000-0000-7000-8000-000000000001\",\"cwd\":\"/work/demo\",\"cli_version\":\"0.171.0\",\"source\":\"cli\",\"model_provider\":\"openai\"}}\n",
        "{\"timestamp\":\"2026-11-10T10:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"cx-0\"}}\n",
        "{\"timestamp\":\"2026-11-10T10:00:02Z\",\"type\":\"turn_context\",\"payload\":{\"turn_id\":\"cx-0\",\"cwd\":\"/work/demo\",\"model\":\"gpt-5.4\"}}\n",
        "{\"timestamp\":\"2026-11-10T10:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"old codex\"}}\n",
        "{\"timestamp\":\"2026-11-10T10:00:10Z\",\"type\":\"token_usage_record\",\"payload\":{\"thread_id\":\"019a0000-0000-7000-8000-000000000001\",\"turn_id\":\"cx-0\",\"session_id\":\"019a0000-0000-7000-8000-000000000001\",\"root_turn_id\":\"cx-0\",\"response_id\":\"resp-0\",\"usage\":{\"input_tokens\":100,\"cached_input_tokens\":0,\"cache_write_input_tokens\":0,\"output_tokens\":20,\"reasoning_output_tokens\":0,\"total_tokens\":120}}}\n",
        "{\"timestamp\":\"2026-11-10T10:00:15Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"cx-0\"}}\n",
        "{\"timestamp\":\"2026-11-20T10:00:01Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"cx-1\"}}\n",
        "{\"timestamp\":\"2026-11-20T10:00:02Z\",\"type\":\"turn_context\",\"payload\":{\"turn_id\":\"cx-1\",\"cwd\":\"/work/demo\",\"model\":\"gpt-5.4\"}}\n",
        "{\"timestamp\":\"2026-11-20T10:00:03Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"new codex\"}}\n",
        "{\"timestamp\":\"2026-11-20T10:00:10Z\",\"type\":\"token_usage_record\",\"payload\":{\"thread_id\":\"019a0000-0000-7000-8000-000000000001\",\"turn_id\":\"cx-1\",\"session_id\":\"019a0000-0000-7000-8000-000000000001\",\"root_turn_id\":\"cx-1\",\"response_id\":\"resp-1\",\"usage\":{\"input_tokens\":300,\"cached_input_tokens\":0,\"cache_write_input_tokens\":0,\"output_tokens\":60,\"reasoning_output_tokens\":0,\"total_tokens\":360}}}\n",
        "{\"timestamp\":\"2026-11-20T10:00:15Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"cx-1\"}}\n"
    );
    File::create(&rollout)
        .unwrap()
        .write_all(codex_lines.as_bytes())
        .unwrap();

    let ag = home.home().join(".gemini");
    let transcript = ag.join("antigravity/brain/c-1/.system_generated/logs/transcript.jsonl");
    create_dir_all(transcript.parent().unwrap()).unwrap();
    let ag_lines = concat!(
        "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"status\":\"DONE\",\"step_index\":0,\"created_at\":\"2026-11-10T10:00:00Z\",\"content\":\"<USER_REQUEST>\\nold ag\\n</USER_REQUEST>\"}\n",
        "{\"type\":\"PLANNER_RESPONSE\",\"source\":\"MODEL\",\"status\":\"DONE\",\"step_index\":1,\"created_at\":\"2026-11-10T10:00:10Z\",\"model\":\"gemini-3.8-flash-high\",\"input_tokens\":400,\"output_tokens\":80,\"cache_read_tokens\":0,\"tool_calls\":[]}\n",
        "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"status\":\"DONE\",\"step_index\":2,\"created_at\":\"2026-11-20T10:00:00Z\",\"content\":\"<USER_REQUEST>\\nnew ag\\n</USER_REQUEST>\"}\n",
        "{\"type\":\"PLANNER_RESPONSE\",\"source\":\"MODEL\",\"status\":\"DONE\",\"step_index\":3,\"created_at\":\"2026-11-20T10:00:10Z\",\"model\":\"gemini-3.8-flash-high\",\"input_tokens\":700,\"output_tokens\":90,\"cache_read_tokens\":0,\"tool_calls\":[]}\n"
    );
    File::create(&transcript)
        .unwrap()
        .write_all(ag_lines.as_bytes())
        .unwrap();

    let mut index = home.index();
    ingest_folders_with_fs(
        &mut index,
        &[codex.clone(), ag.clone()],
        &OsFileSystem,
        CHUNK,
    )
    .unwrap();

    let cut = utc_ms("2026-11-15T00:00:00Z");
    index.delete_history(HistoryCut::Before(cut)).unwrap();
    index
        .conn()
        .execute("DELETE FROM file_cursor;", [])
        .unwrap();

    ingest_folders_with_fs(&mut index, &[codex, ag], &OsFileSystem, CHUNK).unwrap();

    let conn = read_conn(&home.db_path(), &[]);
    let hist = query_history_snapshot(
        &conn,
        PriceTable::embedded(),
        &PeriodSelection::Custom {
            start_date: "2026-11-01".to_string(),
            end_date: "2026-11-30".to_string(),
        },
        &Filter::default(),
        Local.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap(),
    )
    .unwrap();
    assert_eq!(hist.total_usage.input_tokens, 1_000);
    assert_eq!(hist.total_usage.output_tokens, 150);
}

#[test]
fn ingest_thread_executes_delete_history_and_notifies() {
    let home = FakeHome::new();
    let claude = home.folder(".claude");
    write_turn_session(
        &claude,
        "s-thread",
        &[(
            "2026-11-20T10:00:00Z",
            "2026-11-20T10:01:00Z",
            "in thread",
            100,
            20,
        )],
    );
    drop(home.index());

    let (tx, rx) = channel();
    let mut handle = spawn_ingest(
        IngestSetup {
            db_path: home.db_path(),
            folders: ScanFolders::reading(vec![claude]),
            settings_path: None,
            scan_exe: PathBuf::from(env!("CARGO_BIN_EXE_lumeter")),
            protected: Arc::new(ProtectedAccess::default()),
            home_dir: Some(home.home().to_path_buf()),
        },
        move |event| {
            let _ = tx.send(event);
        },
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if rx
            .recv_timeout(Duration::from_millis(200))
            .is_ok_and(|e| e == IngestEvent::IndexChanged)
        {
            break;
        }
    }

    let cut_all = utc_ms("2026-11-25T00:00:00Z");
    handle.sender().delete_history(HistoryCut::All(cut_all));

    let mut saw_deleted = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Ok(IngestEvent::HistoryDeleted) = rx.recv_timeout(Duration::from_millis(200)) {
            saw_deleted = true;
            break;
        }
    }
    handle.stop();
    assert!(saw_deleted);

    let reopened = home.index();
    assert_eq!(reopened.history_floor().unwrap(), Some(cut_all));
    assert_eq!(reopened.oldest_day_ms().unwrap(), None);
}

#[test]
fn cumulative_cost_state_does_not_leak_deleted_pre_floor_usage_into_background() {
    let home = FakeHome::new();
    let claude = home.folder(".claude");
    let path = session_file(&claude, "s-bg-leak");
    let lines = concat!(
        "{\"type\":\"user\",\"timestamp\":\"2026-11-10T10:00:00Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-bg-leak\",\"promptId\":\"p0\",\"turnPosition\":{\"promptIndex\":0,\"turnIndex\":0},\"message\":{\"content\":\"before\"}}\n",
        "{\"type\":\"assistant\",\"timestamp\":\"2026-11-10T10:00:30Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-bg-leak\",\"requestId\":\"r-0\",\"message\":{\"id\":\"m-0\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":100}}}\n",
        "{\"type\":\"cost-state\",\"timestamp\":\"2026-11-10T10:01:00Z\",\"modelUsage\":{\"claude-opus-5-5\":{\"inputTokens\":1200,\"outputTokens\":120}}}\n",
        "{\"type\":\"user\",\"timestamp\":\"2026-11-20T10:00:00Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-bg-leak\",\"promptId\":\"p1\",\"turnPosition\":{\"promptIndex\":1,\"turnIndex\":0},\"message\":{\"content\":\"after\"}}\n",
        "{\"type\":\"assistant\",\"timestamp\":\"2026-11-20T10:00:30Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-bg-leak\",\"requestId\":\"r-1\",\"message\":{\"id\":\"m-1\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":500,\"output_tokens\":50}}}\n",
        "{\"type\":\"cost-state\",\"timestamp\":\"2026-11-20T10:01:00Z\",\"modelUsage\":{\"claude-opus-5-5\":{\"inputTokens\":1750,\"outputTokens\":180}}}\n"
    );
    File::create(&path)
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();

    let mut index = home.index();
    ingest_folders_with_fs(
        &mut index,
        std::slice::from_ref(&claude),
        &OsFileSystem,
        CHUNK,
    )
    .unwrap();
    index
        .delete_history(HistoryCut::Before(utc_ms("2026-11-15T00:00:00Z")))
        .unwrap();

    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(
            concat!(
                "{\"type\":\"user\",\"timestamp\":\"2026-11-21T10:00:00Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-bg-leak\",\"promptId\":\"p2\",\"turnPosition\":{\"promptIndex\":2,\"turnIndex\":0},\"message\":{\"content\":\"tail\"}}\n",
                "{\"type\":\"assistant\",\"timestamp\":\"2026-11-21T10:00:30Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"s-bg-leak\",\"requestId\":\"r-2\",\"message\":{\"id\":\"m-2\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":300,\"output_tokens\":30}}}\n",
                "{\"type\":\"cost-state\",\"timestamp\":\"2026-11-21T10:01:00Z\",\"modelUsage\":{\"claude-opus-5-5\":{\"inputTokens\":2100,\"outputTokens\":220}}}\n"
            )
            .as_bytes(),
        )
        .unwrap();
    ingest_folders_with_fs(
        &mut index,
        std::slice::from_ref(&claude),
        &OsFileSystem,
        CHUNK,
    )
    .unwrap();

    let conn = read_conn(&home.db_path(), &[]);
    let hist_tail = query_history_snapshot(
        &conn,
        PriceTable::embedded(),
        &nov_period(),
        &Filter::default(),
        Local.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap(),
    )
    .unwrap();
    assert_eq!(hist_tail.total_usage.input_tokens, 900);
    assert_eq!(hist_tail.total_usage.output_tokens, 100);

    index
        .conn()
        .execute("UPDATE turn_aggregates SET reader_version = 1;", [])
        .unwrap();
    ingest_folders_with_fs(&mut index, &[claude], &OsFileSystem, CHUNK).unwrap();
    let hist_reread = query_history_snapshot(
        &conn,
        PriceTable::embedded(),
        &nov_period(),
        &Filter::default(),
        Local.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap(),
    )
    .unwrap();
    assert_eq!(hist_reread.total_usage.input_tokens, 900);
    assert_eq!(hist_reread.total_usage.output_tokens, 100);
}
