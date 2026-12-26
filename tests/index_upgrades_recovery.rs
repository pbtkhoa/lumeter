use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use lumeter::index::{
    CURRENT_READER_VERSION, CURRENT_SCHEMA_VERSION, Index, IndexError, NEWER_INDEX_MESSAGE,
};
use lumeter::ingest::{
    IngestEvent, REREAD_COMMAND, SCAN_COMMAND, ingest_claude_folder, spawn_ingest_thread,
};
use lumeter::price::PriceTable;
use lumeter::query::{
    QueryRequest, QueryResponse, QuerySlot, query_today_cost, spawn_query_thread,
};
use lumeter::source::folders::FolderAgent;
use rusqlite::Connection;
use tempfile::tempdir;

#[test]
fn newer_schema_index_is_refused_and_never_modified() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("index.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE future_data (id INTEGER PRIMARY KEY, note TEXT);
         INSERT INTO future_data (id, note) VALUES (1, 'from future');
         PRAGMA user_version = 999;",
    )
    .unwrap();
    drop(conn);

    let before = fs::read(&db_path).unwrap();
    let Err(err) = Index::open(&db_path) else {
        panic!("expected newer schema index to be refused");
    };

    assert_eq!(
        err.downcast_ref::<IndexError>(),
        Some(&IndexError::NewerVersion {
            found: 999,
            supported: CURRENT_SCHEMA_VERSION,
        })
    );
    assert!(err.to_string().contains(NEWER_INDEX_MESSAGE));
    assert_eq!(fs::read(&db_path).unwrap(), before);
    assert!(!dir.path().join("index.db-wal").exists());
    assert!(!dir.path().join("index.db-shm").exists());
    assert!(!dir.path().join("index.db.bad").exists());

    let output = Command::new(env!("CARGO_BIN_EXE_lumeter"))
        .arg(SCAN_COMMAND)
        .arg("--index")
        .arg(&db_path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(fs::read(&db_path).unwrap(), before);
}

#[test]
fn upgrade_backs_up_with_vacuum_into_and_keeps_only_latest_copy() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("index.db");
    let old_bak = dir.path().join("index.db.v4.bak");
    fs::write(&old_bak, b"stale backup").unwrap();

    let index = Index::open(&db_path).unwrap();
    index
        .conn()
        .execute_batch(
            "INSERT INTO turn_aggregates (agent, session_id, turn_id, model, block_start_utc, input_tokens, data_folder_ref)
             VALUES ('Claude Code', 's-keep', 's-keep:t0', 'claude-opus-5-5', 1000, 42, 1);
             DROP TABLE history_session_floor;
             DROP TABLE history_floor;
             PRAGMA user_version = 16;",
        )
        .unwrap();
    drop(index);

    let upgraded = Index::open(&db_path).unwrap();
    assert_eq!(upgraded.recovered_bad_path(), None);
    let version: u32 = upgraded
        .conn()
        .query_row("PRAGMA user_version;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, CURRENT_SCHEMA_VERSION);

    assert!(!old_bak.exists(), "older v4 backup should be pruned");
    let latest_bak = dir.path().join("index.db.v16.bak");
    assert!(latest_bak.exists(), "v16 backup should exist");

    let bak_conn = Connection::open(&latest_bak).unwrap();
    let bak_version: u32 = bak_conn
        .query_row("PRAGMA user_version;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(bak_version, 16);
    let tokens: u64 = bak_conn
        .query_row(
            "SELECT input_tokens FROM turn_aggregates WHERE session_id = 's-keep';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tokens, 42);
}

fn write_claude_session(
    claude_dir: &Path,
    session_id: &str,
    model: &str,
    input_tokens: u64,
    ts: &str,
) {
    let projects = claude_dir.join("projects").join("-work-demo");
    fs::create_dir_all(&projects).unwrap();
    let lines = [
        format!(
            "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"version\":\"2.1.300\",\"cwd\":\"/work/demo\",\"promptId\":\"p-{session_id}\",\"turnPosition\":{{\"promptIndex\":0,\"turnIndex\":0}},\"message\":{{\"content\":\"work\"}}}}\n"
        ),
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"cwd\":\"/work/demo\",\"requestId\":\"r-{session_id}\",\"message\":{{\"id\":\"m-{session_id}\",\"model\":\"{model}\",\"usage\":{{\"input_tokens\":{input_tokens},\"output_tokens\":100}}}}}}\n"
        ),
    ];
    let mut file = fs::File::create(projects.join(format!("{session_id}.jsonl"))).unwrap();
    for line in lines {
        file.write_all(line.as_bytes()).unwrap();
    }
}

#[test]
fn corrupt_non_sqlite_index_is_renamed_bad_rebuilt_and_rescans_logs() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join(".claude");
    write_claude_session(
        &claude_dir,
        "s-recover",
        "claude-opus-5-5",
        100,
        "2026-12-01T10:00:00.000Z",
    );

    let db_path = dir.path().join("index.db");
    let garbage = b"not a sqlite database at all";
    fs::write(&db_path, garbage).unwrap();
    fs::write(dir.path().join("index.db-wal"), b"stale wal").unwrap();

    let mut index = Index::open(&db_path).unwrap();
    let bad = dir.path().join("index.db.bad");
    assert_eq!(index.recovered_bad_path(), Some(bad.as_path()));
    assert_eq!(fs::read(&bad).unwrap(), garbage);

    let report = ingest_claude_folder(&mut index, &claude_dir).unwrap();
    assert!(report.entries_ingested > 0);
    let summary = index.get_summary().unwrap();
    assert_eq!(summary.sessions_count, 1);
}

#[test]
fn corrupt_sqlite_btree_fails_integrity_check_and_recovers() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join(".claude");
    write_claude_session(
        &claude_dir,
        "s-btree",
        "claude-opus-5-5",
        100,
        "2026-12-01T10:00:00.000Z",
    );

    let db_path = dir.path().join("index.db");
    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &claude_dir).unwrap();
    index
        .conn()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")
        .unwrap();
    drop(index);

    let mut bytes = fs::read(&db_path).unwrap();
    assert!(bytes.len() >= 8192);
    for b in &mut bytes[4096..8192] {
        *b ^= 0xFF;
    }
    fs::write(&db_path, &bytes).unwrap();

    let mut recovered = Index::open(&db_path).unwrap();
    let bad = dir.path().join("index.db.bad");
    assert_eq!(recovered.recovered_bad_path(), Some(bad.as_path()));
    assert_eq!(fs::read(&bad).unwrap(), bytes);

    ingest_claude_folder(&mut recovered, &claude_dir).unwrap();
    assert_eq!(recovered.get_summary().unwrap().sessions_count, 1);
}

#[test]
fn reader_version_bump_rereads_on_disk_and_keeps_gone_sessions() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join(".claude");
    write_claude_session(
        &claude_dir,
        "s-disk",
        "claude-haiku-5-5",
        220_000,
        "2026-12-01T10:00:00.000Z",
    );
    write_claude_session(
        &claude_dir,
        "s-gone",
        "claude-haiku-5-5",
        220_000,
        "2026-12-01T09:00:00.000Z",
    );

    let db_path = dir.path().join("index.db");
    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &claude_dir).unwrap();

    let gone_file = claude_dir
        .join("projects")
        .join("-work-demo")
        .join("s-gone.jsonl");
    fs::remove_file(&gone_file).unwrap();

    index
        .conn()
        .execute_batch(
            "UPDATE turn_aggregates SET reader_version = 1, is_long_context = 0;
             UPDATE request_journal SET reader_version = 1, is_long_context = 0;",
        )
        .unwrap();
    drop(index);

    let output = Command::new(env!("CARGO_BIN_EXE_lumeter"))
        .arg(REREAD_COMMAND)
        .arg("--index")
        .arg(&db_path)
        .arg(&claude_dir)
        .output()
        .unwrap();
    assert!(output.status.success());

    let index = Index::open(&db_path).unwrap();
    let (disk_ver, disk_long): (u32, i64) = index
        .conn()
        .query_row(
            "SELECT reader_version, is_long_context FROM turn_aggregates WHERE session_id = 's-disk';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(disk_ver, CURRENT_READER_VERSION);
    assert_eq!(disk_long, 1);

    let (gone_ver, gone_tokens): (u32, u64) = index
        .conn()
        .query_row(
            "SELECT reader_version, input_tokens FROM turn_aggregates WHERE session_id = 's-gone';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(gone_ver, 1);
    assert_eq!(gone_tokens, 220_000);
}

#[cfg(unix)]
fn write_paused_reread_wrapper(
    dir: &Path,
    reread_started: &Path,
    release_reread: &Path,
) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let wrapper = dir.join("lumeter-wrapper");
    let real_bin = env!("CARGO_BIN_EXE_lumeter");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"{REREAD_COMMAND}\" ]; then\n  touch '{started}'\n  while [ ! -f '{release}' ]; do sleep 0.05; done\nfi\nexec '{real_bin}' \"$@\"\n",
            started = reread_started.display(),
            release = release_reread.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

#[cfg(unix)]
fn wait_for_session_reader_version(db_path: &Path, session_id: &str, expected: u32) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ver = 0;
    while Instant::now() < deadline {
        let check = Index::open_fast(db_path).unwrap();
        ver = check
            .conn()
            .query_row(
                "SELECT reader_version FROM turn_aggregates WHERE session_id = ?1;",
                [session_id],
                |r| r.get(0),
            )
            .unwrap();
        if ver == expected {
            return ver;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    ver
}

#[cfg(unix)]
#[test]
fn live_numbers_update_while_background_reread_is_running() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join(".claude");
    let today_ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    write_claude_session(
        &claude_dir,
        "s-disk",
        "claude-haiku-5-5",
        220_000,
        "2026-12-01T10:00:00.000Z",
    );

    let db_path = dir.path().join("index.db");
    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &claude_dir).unwrap();
    index
        .conn()
        .execute_batch(
            "UPDATE turn_aggregates SET reader_version = 1, is_long_context = 0;
             UPDATE request_journal SET reader_version = 1, is_long_context = 0;",
        )
        .unwrap();
    drop(index);

    let reread_started = dir.path().join("reread_started");
    let release_reread = dir.path().join("release_reread");
    let wrapper = write_paused_reread_wrapper(dir.path(), &reread_started, &release_reread);

    let (tx, rx) = channel();
    let mut handle = spawn_ingest_thread(
        db_path.clone(),
        vec![claude_dir.clone()],
        wrapper,
        move |ev| {
            let _ = tx.send(ev);
        },
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while !reread_started.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(reread_started.exists(), "background reread should start");
    while rx.try_recv().is_ok() {}

    write_claude_session(
        &claude_dir,
        "s-live-now",
        "claude-haiku-5-5",
        220_000,
        &today_ts,
    );
    let triggered = Instant::now();
    handle.sender().trigger();

    let mut live_updated = false;
    while triggered.elapsed() < Duration::from_secs(4) {
        if let Ok(IngestEvent::IndexChanged) = rx.recv_timeout(Duration::from_millis(100)) {
            let check = Index::open_fast(&db_path).unwrap();
            let cost = query_today_cost(check.conn(), PriceTable::embedded(), chrono::Local::now())
                .unwrap();
            if cost.known_amount().is_some_and(|usd| usd > 0.0) {
                live_updated = true;
                break;
            }
        }
    }
    assert!(
        live_updated,
        "live numbers must update while background reread child is still running"
    );
    assert!(!release_reread.exists());

    fs::write(&release_reread, b"go").unwrap();
    let disk_ver = wait_for_session_reader_version(&db_path, "s-disk", CURRENT_READER_VERSION);
    assert_eq!(disk_ver, CURRENT_READER_VERSION);
    handle.stop();
}

fn damage_page_of(db_path: &Path, name: &str) {
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let page: usize = conn
        .query_row(
            "SELECT rootpage FROM sqlite_master WHERE name = ?1;",
            [name],
            |r| r.get(0),
        )
        .unwrap();
    let page_size: usize = conn
        .query_row("PRAGMA page_size;", [], |r| r.get(0))
        .unwrap();
    drop(conn);
    let mut bytes = fs::read(db_path).unwrap();
    for b in &mut bytes[(page - 1) * page_size..page * page_size] {
        *b ^= 0xFF;
    }
    fs::write(db_path, &bytes).unwrap();
}

fn index_with_one_session(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let claude_dir = dir.join(".claude");
    let today = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    write_claude_session(&claude_dir, "s-launch", "claude-opus-5-5", 100, &today);
    let db_path = dir.join("index.db");
    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &claude_dir).unwrap();
    (db_path, claude_dir)
}

#[test]
fn launch_leaves_a_damaged_page_to_the_ingest_thread_which_recovers_the_index() {
    let dir = tempdir().unwrap();
    let (db_path, claude_dir) = index_with_one_session(dir.path());
    damage_page_of(&db_path, "idx_journal_session");
    let bad = dir.path().join("index.db.bad");

    let launch = Index::read_at_launch(&db_path).unwrap();
    assert_eq!(launch.recovered_bad_path, None);
    assert_eq!(
        launch.known_folders,
        [(FolderAgent::ClaudeCode, claude_dir.clone())]
    );
    assert!(!bad.exists());

    let (tx, rx) = channel();
    let mut handle = spawn_ingest_thread(
        db_path.clone(),
        vec![claude_dir],
        env!("CARGO_BIN_EXE_lumeter").into(),
        move |event| {
            let _ = tx.send(event);
        },
    );
    let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(first, IngestEvent::IndexRecovered(bad.clone()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline
        && rx.recv_timeout(Duration::from_secs(10)) != Ok(IngestEvent::IndexChanged)
    {}
    handle.stop();

    assert!(bad.exists());
    let index = Index::open(&db_path).unwrap();
    assert_eq!(index.recovered_bad_path(), None);
    assert_eq!(index.get_summary().unwrap().sessions_count, 1);
}

#[test]
fn launch_recovers_at_once_when_its_own_reads_hit_the_damage() {
    let dir = tempdir().unwrap();
    let (db_path, _) = index_with_one_session(dir.path());
    damage_page_of(&db_path, "turn_aggregates");
    let bad = dir.path().join("index.db.bad");

    let launch = Index::read_at_launch(&db_path).unwrap();
    assert_eq!(launch.recovered_bad_path, Some(bad.clone()));
    assert_eq!(launch.known_folders, []);
    assert!(bad.exists());
}

#[test]
fn launch_recovers_at_once_from_a_file_that_is_not_an_index() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("index.db");
    fs::write(&db_path, b"not a sqlite database at all").unwrap();

    let launch = Index::read_at_launch(&db_path).unwrap();
    assert_eq!(
        launch.recovered_bad_path,
        Some(dir.path().join("index.db.bad"))
    );
}

#[test]
fn launch_recovers_at_once_when_a_damaged_row_cannot_be_read() {
    let dir = tempdir().unwrap();
    let (db_path, _) = index_with_one_session(dir.path());
    let rewrite_schema = |from: &str, to: &str| {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA writable_schema = ON;").unwrap();
        let changed = conn
            .execute(
                "UPDATE sqlite_master SET sql = replace(sql, ?1, ?2) WHERE name = 'turn_aggregates';",
                [from, to],
            )
            .unwrap();
        assert_eq!(changed, 1);
    };
    rewrite_schema("agent TEXT NOT NULL", "agent TEXT");
    Connection::open(&db_path)
        .unwrap()
        .execute_batch("UPDATE turn_aggregates SET agent = NULL;")
        .unwrap();
    rewrite_schema("agent TEXT", "agent TEXT NOT NULL");

    let launch = Index::read_at_launch(&db_path).unwrap();
    assert_eq!(
        launch.recovered_bad_path,
        Some(dir.path().join("index.db.bad"))
    );
}

#[test]
fn launch_checks_an_older_index_in_full_before_upgrading_it() {
    let dir = tempdir().unwrap();
    let (db_path, _) = index_with_one_session(dir.path());
    Connection::open(&db_path)
        .unwrap()
        .execute_batch("PRAGMA user_version = 20;")
        .unwrap();
    damage_page_of(&db_path, "idx_agg_block");

    let launch = Index::read_at_launch(&db_path).unwrap();
    assert_eq!(
        launch.recovered_bad_path,
        Some(dir.path().join("index.db.bad"))
    );
}

#[test]
fn launch_refuses_a_newer_index() {
    let dir = tempdir().unwrap();
    let (db_path, _) = index_with_one_session(dir.path());
    Connection::open(&db_path)
        .unwrap()
        .execute_batch("PRAGMA user_version = 999;")
        .unwrap();
    let Err(err) = Index::read_at_launch(&db_path) else {
        panic!("expected newer schema index to be refused");
    };
    assert!(err.downcast_ref::<IndexError>().is_some());
}

#[test]
fn queries_answer_from_the_new_index_after_a_recovery() {
    let dir = tempdir().unwrap();
    let (db_path, _) = index_with_one_session(dir.path());
    let slot = Arc::new(QuerySlot::new());
    let (tx, rx) = channel();
    let thread = spawn_query_thread(db_path.clone(), slot.clone(), move |response| {
        let _ = tx.send(response);
    });
    let today = || {
        slot.request(QueryRequest::TodayCost);
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            QueryResponse::Tray(tray) => tray.today_cost.known_amount(),
            other => panic!("expected the tray Cost, got {other:?}"),
        }
    };
    assert!(today().is_some_and(|usd| usd > 0.0));

    fs::rename(&db_path, dir.path().join("index.db.bad")).unwrap();
    let _ = fs::remove_file(dir.path().join("index.db-wal"));
    let _ = fs::remove_file(dir.path().join("index.db-shm"));
    drop(Index::open(&db_path).unwrap());
    slot.reopen_index();

    assert!(today().is_none_or(|usd| usd == 0.0));
    slot.stop();
    thread.join().unwrap();
}
