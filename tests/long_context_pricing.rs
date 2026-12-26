#![allow(clippy::too_many_arguments)]

use std::fmt::Write as _;
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::Path;

use chrono::{DateTime, Local, TimeZone};
use lumeter::index::{CURRENT_READER_VERSION, Index, LONG_CONTEXT_READER_VERSION};
use lumeter::ingest::ingest_claude_folder;
use lumeter::model::Usage;
use lumeter::price::{CostSummary, PriceTable};
use lumeter::query::{
    DetailQuery, DetailSnapshot, DetailTarget, Filter, FilterGroup, HeavyQuery, HeavySort,
    HeavyTab, PeriodSelection, query_detail_snapshot, query_heavy_snapshot, query_history_snapshot,
    query_live_snapshot, query_today_cost,
};
use lumeter::source::process::MockPidChecker;
use rusqlite::{Connection, params};
use tempfile::tempdir;

fn write_haiku_session(
    claude_dir: &Path,
    project_dir: &Path,
    session_id: &str,
    prompt: &str,
    requests: &[(u64, u64, u64)],
    base_ms: i64,
    pid: u32,
    checker: &mut MockPidChecker,
) {
    create_dir_all(project_dir.join(".git")).unwrap();
    let sessions_dir = claude_dir.join("sessions");
    create_dir_all(&sessions_dir).unwrap();
    let proj_logs = claude_dir
        .join("projects")
        .join(project_dir.file_name().unwrap());
    create_dir_all(&proj_logs).unwrap();

    let pid_json = format!(
        "{{\"pid\":{pid},\"sessionId\":\"{session_id}\",\"cwd\":\"{}\",\"status\":\"working\",\"startedAt\":{base_ms},\"procStart\":1700000000}}",
        project_dir.to_str().unwrap()
    );
    std::fs::write(sessions_dir.join(format!("{pid}.json")), pid_json).unwrap();
    checker.add_pid(pid, Some(1_700_000_000));

    let user_ts = DateTime::from_timestamp_millis(base_ms)
        .unwrap()
        .to_rfc3339();
    let cwd_str = project_dir.display().to_string();
    let mut lines = format!(
        "{{\"type\":\"user\",\"timestamp\":\"{user_ts}\",\"promptId\":\"{session_id}-p0\",\"turnPosition\":{{\"promptIndex\":0,\"turnIndex\":0}},\"cwd\":\"{cwd_str}\",\"message\":{{\"content\":\"{prompt}\"}}}}\n"
    );

    for (idx, &(input_tokens, output_tokens, cache_read_tokens)) in requests.iter().enumerate() {
        let req_ts =
            DateTime::from_timestamp_millis(base_ms + i64::try_from(idx + 1).unwrap() * 1_000)
                .unwrap()
                .to_rfc3339();
        let _ = writeln!(
            lines,
            "{{\"type\":\"assistant\",\"timestamp\":\"{req_ts}\",\"cwd\":\"{cwd_str}\",\"message\":{{\"id\":\"{session_id}-m-{idx}\",\"model\":\"claude-haiku-5-5\",\"usage\":{{\"input_tokens\":{input_tokens},\"output_tokens\":{output_tokens},\"cache_read_input_tokens\":{cache_read_tokens},\"cache_creation\":{{\"ephemeral_5m_input_tokens\":0,\"ephemeral_1h_input_tokens\":0}}}}}}}}"
        );
    }

    let mut file = File::create(proj_logs.join(format!("{session_id}.jsonl"))).unwrap();
    file.write_all(lines.as_bytes()).unwrap();
}

fn known_cost(summary: &CostSummary) -> f64 {
    match summary {
        CostSummary::Known(v) => *v,
        other => panic!("expected known cost, got {other:?}"),
    }
}

fn assert_close(lhs: f64, rhs: f64) {
    assert!(
        (lhs - rhs).abs() < 1e-9,
        "expected {lhs} to be within 1e-9 of {rhs}"
    );
}

fn assert_session_cost_on_all_screens(
    conn: &Connection,
    claude_dir: &Path,
    checker: &MockPidChecker,
    now: DateTime<Local>,
    session_id: &str,
    project_dir: &Path,
    expected: f64,
) {
    let table = PriceTable::embedded();
    let live = query_live_snapshot(
        conn,
        table,
        std::slice::from_ref(&claude_dir.to_path_buf()),
        checker,
        &Filter::default(),
        now,
    )
    .unwrap();
    let live_item = live
        .sessions
        .iter()
        .find(|s| s.session_id == session_id)
        .unwrap();
    assert_close(known_cost(&live_item.session_cost), expected);
    assert_close(known_cost(&live_item.turn_cost), expected);

    let mut filter = Filter::default();
    filter.toggle(FilterGroup::Project, project_dir.to_str().unwrap());

    for tab in [HeavyTab::Projects, HeavyTab::Sessions, HeavyTab::Turns] {
        let heavy = query_heavy_snapshot(
            conn,
            table,
            &HeavyQuery {
                tab,
                period: PeriodSelection::Today,
                sort: HeavySort::Cost,
                limit: 50,
                filter: filter.clone(),
                search: None,
            },
            now,
        )
        .unwrap();
        assert_eq!(heavy.rows.len(), 1);
        assert_close(known_cost(&heavy.rows[0].cost), expected);
    }

    let hist = query_history_snapshot(conn, table, &PeriodSelection::Today, &filter, now).unwrap();
    assert_close(known_cost(&hist.total_cost), expected);

    let sess_detail = query_detail_snapshot(
        conn,
        table,
        &DetailQuery {
            target: DetailTarget::Session {
                session_id: session_id.to_string(),
            },
            period: Some(PeriodSelection::Today),
            filter: filter.clone(),
        },
        std::slice::from_ref(&claude_dir.to_path_buf()),
        checker,
        &now,
    )
    .unwrap()
    .unwrap();
    let DetailSnapshot::Session(sd) = sess_detail else {
        panic!("expected session detail");
    };
    assert_close(known_cost(&sd.summary.cost), expected);
    assert_close(known_cost(&sd.turns[0].cost), expected);

    let turn_detail = query_detail_snapshot(
        conn,
        table,
        &DetailQuery {
            target: DetailTarget::Turn {
                session_id: session_id.to_string(),
                turn_id: format!("{session_id}:t0"),
            },
            period: Some(PeriodSelection::Today),
            filter,
        },
        std::slice::from_ref(&claude_dir.to_path_buf()),
        checker,
        &now,
    )
    .unwrap()
    .unwrap();
    let DetailSnapshot::Turn(td) = turn_detail else {
        panic!("expected turn detail");
    };
    assert_eq!(td.main_models.len(), 1);
    assert_close(known_cost(&td.summary.cost), expected);
    assert_close(known_cost(&td.main_models[0].cost), expected);
}

fn create_v4_index_db(
    db_path: &Path,
    log_file: &Path,
    proj_disk: &Path,
    claude_dir: &Path,
    block_start: i64,
) {
    let meta = std::fs::metadata(log_file).unwrap();
    #[cfg(unix)]
    let (inode, mtime) = {
        use std::os::unix::fs::MetadataExt;
        (meta.ino(), meta.mtime())
    };
    #[cfg(not(unix))]
    let (inode, mtime) = (0u64, 0i64);
    let size = meta.len();

    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE file_cursor (
            path TEXT PRIMARY KEY,
            inode INTEGER NOT NULL,
            size INTEGER NOT NULL,
            mtime INTEGER NOT NULL,
            offset INTEGER NOT NULL
        );
        CREATE TABLE format_health (
            agent TEXT NOT NULL,
            version TEXT NOT NULL,
            sessions_without_usage INTEGER NOT NULL DEFAULT 0,
            malformed_lines INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (agent, version)
        );
        CREATE TABLE read_errors (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            data_folder TEXT NOT NULL,
            file TEXT NOT NULL,
            line INTEGER NOT NULL,
            kind TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE request_journal (
            message_id TEXT PRIMARY KEY,
            request_id TEXT,
            session_id TEXT NOT NULL,
            turn_id TEXT NOT NULL,
            prompt_id TEXT,
            model TEXT NOT NULL,
            is_subagent INTEGER NOT NULL DEFAULT 0,
            input_tokens INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            cache_read_tokens INTEGER NOT NULL DEFAULT 0,
            cache_creation_5m INTEGER NOT NULL DEFAULT 0,
            cache_creation_1h INTEGER NOT NULL DEFAULT 0,
            timestamp INTEGER NOT NULL,
            block_start_utc INTEGER NOT NULL,
            cwd TEXT,
            data_folder TEXT NOT NULL,
            reader_version INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE turn_aggregates (
            agent TEXT NOT NULL,
            session_id TEXT NOT NULL,
            turn_id TEXT NOT NULL,
            model TEXT NOT NULL,
            is_subagent INTEGER NOT NULL DEFAULT 0,
            block_start_utc INTEGER NOT NULL,
            input_tokens INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            cache_read_tokens INTEGER NOT NULL DEFAULT 0,
            cache_creation_5m INTEGER NOT NULL DEFAULT 0,
            cache_creation_1h INTEGER NOT NULL DEFAULT 0,
            duration_ms INTEGER NOT NULL DEFAULT 0,
            active_duration_ms INTEGER NOT NULL DEFAULT 0,
            prompt_line TEXT,
            cwd TEXT,
            project_root TEXT,
            is_protected INTEGER NOT NULL DEFAULT 0,
            turn_start_ms INTEGER,
            data_folder TEXT NOT NULL,
            reader_version INTEGER NOT NULL DEFAULT 1,
            PRIMARY KEY (turn_id, model, is_subagent, block_start_utc)
        );
        CREATE INDEX idx_agg_block ON turn_aggregates (block_start_utc);
        CREATE INDEX idx_agg_session ON turn_aggregates (session_id);
        PRAGMA user_version = 4;",
    )
    .unwrap();
    seed_v4_legacy_rows(
        &conn,
        log_file,
        inode,
        size,
        mtime,
        proj_disk,
        claude_dir,
        block_start,
    );
}

fn seed_v4_legacy_rows(
    conn: &Connection,
    log_file: &Path,
    inode: u64,
    size: u64,
    mtime: i64,
    proj_disk: &Path,
    claude_dir: &Path,
    block_start: i64,
) {
    conn.execute(
        "INSERT INTO file_cursor (path, inode, size, mtime, offset) VALUES (?1, ?2, ?3, ?4, ?5);",
        params![log_file.to_str().unwrap(), inode, size, mtime, size],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms,
            data_folder, reader_version
        ) VALUES ('Claude Code', 'sess-disk', 'sess-disk:t0', 'claude-haiku-5-5', 0, ?1,
            115000, 2000, 25000, 0, 0, 2000, 2000, 'on disk session', ?2, ?2, 0, ?3, ?4, 1);",
        params![
            block_start,
            proj_disk.to_str().unwrap(),
            block_start + 1_000,
            claude_dir.to_str().unwrap(),
        ],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms,
            data_folder, reader_version
        ) VALUES ('Claude Code', 'sess-gone', 'sess-gone:t0', 'claude-haiku-5-5', 0, ?1,
            150000, 5000, 50000, 0, 0, 2000, 2000, 'deleted log session', '/tmp/gone', '/tmp/gone', 0, ?2, ?3, 1);",
        params![block_start, block_start + 2_000, claude_dir.to_str().unwrap()],
    )
    .unwrap();
}

#[test]
fn ten_small_requests_in_one_block_cost_ten_times_one_on_every_screen() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join(".claude");
    let proj_one = dir.path().join("proj-one");
    let proj_ten = dir.path().join("proj-ten");
    let mut checker = MockPidChecker::new();

    let now = Local
        .with_ymd_and_hms(2026, 11, 27, 10, 0, 0)
        .single()
        .unwrap();
    let block_start = (now.timestamp_millis() / 900_000) * 900_000;

    let one_req = [(15_000, 1_000, 5_000)];
    let ten_reqs = [(15_000, 1_000, 5_000); 10];

    write_haiku_session(
        &claude_dir,
        &proj_one,
        "sess-one",
        "single haiku request",
        &one_req,
        block_start + 1_000,
        3001,
        &mut checker,
    );
    write_haiku_session(
        &claude_dir,
        &proj_ten,
        "sess-ten",
        "ten haiku requests",
        &ten_reqs,
        block_start + 2_000,
        3002,
        &mut checker,
    );

    let db_path = dir.path().join("index.db");
    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &claude_dir).unwrap();

    let table = PriceTable::embedded();
    let single_expected = table
        .calculate_tier_cost(
            "claude-haiku-5-5",
            "2026-11-27",
            &Usage {
                input_tokens: 15_000,
                output_tokens: 1_000,
                cache_read_tokens: 5_000,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
            },
            false,
        )
        .unwrap();
    let ten_expected = 10.0 * single_expected;

    let today_cost = query_today_cost(index.conn(), table, now).unwrap();
    assert_close(known_cost(&today_cost), single_expected + ten_expected);

    assert_session_cost_on_all_screens(
        index.conn(),
        &claude_dir,
        &checker,
        now,
        "sess-one",
        &proj_one,
        single_expected,
    );
    assert_session_cost_on_all_screens(
        index.conn(),
        &claude_dir,
        &checker,
        now,
        "sess-ten",
        &proj_ten,
        ten_expected,
    );
}

#[test]
fn request_above_threshold_and_mixed_turn_priced_per_request_everywhere() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join(".claude");
    let proj_long = dir.path().join("proj-long");
    let mut checker = MockPidChecker::new();

    let now = Local
        .with_ymd_and_hms(2026, 11, 27, 10, 0, 0)
        .single()
        .unwrap();
    let block_start = (now.timestamp_millis() / 900_000) * 900_000;

    let mixed_reqs = [(15_000, 1_000, 5_000), (100_000, 1_000, 20_000)];
    write_haiku_session(
        &claude_dir,
        &proj_long,
        "sess-mixed",
        "mixed tier turn",
        &mixed_reqs,
        block_start + 1_000,
        3011,
        &mut checker,
    );

    let db_path = dir.path().join("index.db");
    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &claude_dir).unwrap();

    let table = PriceTable::embedded();
    let short_cost = table
        .calculate_tier_cost(
            "claude-haiku-5-5",
            "2026-11-27",
            &Usage {
                input_tokens: 15_000,
                output_tokens: 1_000,
                cache_read_tokens: 5_000,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
            },
            false,
        )
        .unwrap();
    let long_cost = table
        .calculate_tier_cost(
            "claude-haiku-5-5",
            "2026-11-27",
            &Usage {
                input_tokens: 100_000,
                output_tokens: 1_000,
                cache_read_tokens: 20_000,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
            },
            true,
        )
        .unwrap();

    assert_session_cost_on_all_screens(
        index.conn(),
        &claude_dir,
        &checker,
        now,
        "sess-mixed",
        &proj_long,
        short_cost + long_cost,
    );
}

#[test]
fn sandbox_habit_tracker_ios_agrees_across_live_and_drawer() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join(".claude");
    let proj_habit = dir.path().join("habit-tracker-ios");
    let mut checker = MockPidChecker::new();

    let now = Local
        .with_ymd_and_hms(2026, 11, 27, 10, 0, 0)
        .single()
        .unwrap();
    let block_start = (now.timestamp_millis() / 900_000) * 900_000;

    let habit_reqs = [(25_000, 5_000, 5_000); 6];
    write_haiku_session(
        &claude_dir,
        &proj_habit,
        "sess-habit",
        "sandbox pattern",
        &habit_reqs,
        block_start + 5_000,
        3012,
        &mut checker,
    );

    let db_path = dir.path().join("index.db");
    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &claude_dir).unwrap();

    let table = PriceTable::embedded();
    let habit_expected = 6.0
        * table
            .calculate_tier_cost(
                "claude-haiku-5-5",
                "2026-11-27",
                &Usage {
                    input_tokens: 25_000,
                    output_tokens: 5_000,
                    cache_read_tokens: 5_000,
                    cache_creation_5m: 0,
                    cache_creation_1h: 0,
                },
                false,
            )
            .unwrap();

    assert_session_cost_on_all_screens(
        index.conn(),
        &claude_dir,
        &checker,
        now,
        "sess-habit",
        &proj_habit,
        habit_expected,
    );
    let live = query_live_snapshot(
        index.conn(),
        table,
        std::slice::from_ref(&claude_dir),
        &checker,
        &Filter::default(),
        now,
    )
    .unwrap();
    let live_habit = live
        .sessions
        .iter()
        .find(|s| s.session_id == "sess-habit")
        .unwrap();
    assert_eq!(live_habit.session_cost.format_tray(), "$0.03");
}

#[test]
fn gone_session_read_with_long_context_split_is_not_legacy() {
    let dir = tempdir().unwrap();
    let index = Index::open(&dir.path().join("index.db")).unwrap();
    index
        .conn()
        .execute(
            "INSERT INTO turn_aggregates (agent, session_id, turn_id, model, block_start_utc, data_folder_ref, reader_version)
             VALUES ('Claude Code', 'sess-v2', 'sess-v2:t0', 'claude-haiku-5-5', 0, 1, ?1);",
            [LONG_CONTEXT_READER_VERSION],
        )
        .unwrap();
    assert_eq!(index.get_summary().unwrap().legacy_sessions_count, 0);
}

#[test]
fn migration_v5_rereads_on_disk_sessions_and_flags_gone_legacy_sessions() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join(".claude");
    let proj_disk = dir.path().join("proj-disk");
    let mut checker = MockPidChecker::new();

    let now = Local
        .with_ymd_and_hms(2026, 11, 27, 10, 0, 0)
        .single()
        .unwrap();
    let block_start = (now.timestamp_millis() / 900_000) * 900_000;

    let mixed_reqs = [(15_000, 1_000, 5_000), (100_000, 1_000, 20_000)];
    write_haiku_session(
        &claude_dir,
        &proj_disk,
        "sess-disk",
        "on disk session",
        &mixed_reqs,
        block_start + 1_000,
        3021,
        &mut checker,
    );

    let log_file = claude_dir
        .join("projects")
        .join("proj-disk")
        .join("sess-disk.jsonl");
    let db_path = dir.path().join("index.db");
    create_v4_index_db(&db_path, &log_file, &proj_disk, &claude_dir, block_start);

    let mut index = Index::open(&db_path).unwrap();
    assert!(dir.path().join("index.db.v4.bak").exists());

    ingest_claude_folder(&mut index, &claude_dir).unwrap();

    let summary = index.get_summary().unwrap();
    assert_eq!(summary.legacy_sessions_count, 1);

    let disk_rows: Vec<(bool, u32, u64)> = {
        let mut stmt = index
            .conn()
            .prepare(
                "SELECT is_long_context, reader_version, input_tokens
                 FROM turn_aggregates WHERE session_id = 'sess-disk'
                 ORDER BY is_long_context ASC;",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get::<_, i64>(0)? != 0, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let v = CURRENT_READER_VERSION;
    assert_eq!(disk_rows, vec![(false, v, 15_000), (true, v, 100_000)]);

    let (gone_long, gone_ver): (i64, u32) = index
        .conn()
        .query_row(
            "SELECT is_long_context, reader_version FROM turn_aggregates WHERE session_id = 'sess-gone';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(gone_long, 0);
    assert_eq!(gone_ver, 1);

    let table = PriceTable::embedded();
    let live = query_live_snapshot(
        index.conn(),
        table,
        std::slice::from_ref(&claude_dir),
        &checker,
        &Filter::default(),
        now,
    )
    .unwrap();
    assert_eq!(live.legacy_sessions_count, 1);

    let gone_expected = table
        .calculate_tier_cost(
            "claude-haiku-5-5",
            "2026-11-27",
            &Usage {
                input_tokens: 150_000,
                output_tokens: 5_000,
                cache_read_tokens: 50_000,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
            },
            false,
        )
        .unwrap();
    let mut filter_gone = Filter::default();
    filter_gone.toggle(FilterGroup::Project, "/tmp/gone");
    let heavy_gone = query_heavy_snapshot(
        index.conn(),
        table,
        &HeavyQuery {
            tab: HeavyTab::Sessions,
            period: PeriodSelection::Today,
            sort: HeavySort::Cost,
            limit: 50,
            filter: filter_gone,
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(heavy_gone.rows.len(), 1);
    assert_close(known_cost(&heavy_gone.rows[0].cost), gone_expected);
}
