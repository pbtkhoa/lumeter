use chrono::{Local, TimeZone};
use rusqlite::{Connection, params};
use tempfile::tempdir;

use crate::index::migration::apply_migrations;
use crate::model::Usage;
use crate::price::PriceTable;
use crate::source::claude::live::PidFileBuilder;
use crate::source::process::MockPidChecker;

use super::*;

#[test]
fn test_format_duration_minutes() {
    assert_eq!(format_duration_minutes(0), "0m");
    assert_eq!(format_duration_minutes(59_000), "0m");
    assert_eq!(format_duration_minutes(60_000), "1m");
    assert_eq!(format_duration_minutes(119_000), "1m");
    assert_eq!(format_duration_minutes(3_600_000), "1h 00m");
    assert_eq!(format_duration_minutes(3_900_000), "1h 05m");
}

fn journal_request(
    conn: &Connection,
    claude_dir: &std::path::Path,
    message_id: &str,
    model: &str,
    (input_tokens, output_tokens): (u64, u64),
    at_ms: i64,
) {
    crate::index::journal::insert_row(
        conn,
        &crate::index::JournalEntry {
            message_id: message_id.into(),
            session_id: "sess-live-alpha".into(),
            turn_id: "sess-live-alpha:t1".into(),
            model: model.into(),
            input_tokens,
            output_tokens,
            timestamp: at_ms,
            block_start_utc: at_ms,
            cwd: Some("/Workspace/project/my-app".into()),
            data_folder: claude_dir.to_string_lossy().into_owned(),
            reader_version: 1,
            ..crate::index::JournalEntry::default()
        },
    )
    .unwrap();
}

fn seed_running_alpha(
    dir: &std::path::Path,
) -> (
    Connection,
    std::path::PathBuf,
    MockPidChecker,
    chrono::DateTime<Local>,
) {
    let db_path = dir.join("test_index.db");
    let mut conn = Connection::open(&db_path).unwrap();
    apply_migrations(&mut conn).unwrap();

    let claude_dir = dir.join("claude");
    std::fs::create_dir_all(&claude_dir).unwrap();

    let now = Local
        .with_ymd_and_hms(2026, 11, 24, 12, 0, 0)
        .single()
        .unwrap();
    let now_ms = now.timestamp_millis();
    let started_at_ms = now_ms - (15 * 60 * 1000);
    let turn_start_ms = now_ms - (2 * 60 * 1000);

    PidFileBuilder::new(&claude_dir, 2001, "sess-live-alpha")
        .cwd("/Workspace/project/my-app")
        .status("working")
        .started_at(started_at_ms)
        .proc_start(1_700_000_000)
        .write()
        .unwrap();

    PidFileBuilder::new(&claude_dir, 2002, "sess-dead-beta")
        .cwd("/Workspace/project/other-app")
        .status("idle")
        .started_at(started_at_ms)
        .proc_start(1_700_000_000)
        .write()
        .unwrap();

    let mut checker = MockPidChecker::new();
    checker.add_pid(2001, Some(1_700_000_000));

    journal_request(
        &conn,
        &claude_dir,
        "msg-1",
        "claude-sonnet-5-5",
        (100, 50),
        turn_start_ms,
    );

    conn.execute(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, data_folder_ref
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 1);",
        params![
            "Claude Code",
            "sess-live-alpha",
            "sess-live-alpha:t1",
            "claude-sonnet-5-5",
            0,
            turn_start_ms,
            100,
            50,
            0,
            0,
            0,
            120_000,
            120_000,
            "Implement user authentication flow",
            "/Workspace/project/my-app",
            "/Workspace/project/my-app",
            0,
        ],
    )
    .unwrap();

    (conn, claude_dir, checker, now)
}

#[test]
fn test_query_live_snapshot_with_pid_seam() {
    let dir = tempdir().unwrap();
    let (conn, claude_dir, checker, now) = seed_running_alpha(dir.path());
    let table = PriceTable::embedded();
    let snapshot = query_live_snapshot(
        &conn,
        table,
        &[claude_dir],
        &checker,
        &Filter::default(),
        now,
    )
    .unwrap();

    assert_eq!(snapshot.sessions.len(), 1);
    let live = &snapshot.sessions[0];
    assert_eq!(live.session_id, "sess-live-alpha");
    assert_eq!(live.agent, "Claude Code");
    assert_eq!(live.project_name, "my-app");
    assert_eq!(live.state, LiveSessionState::Working);
    assert_eq!(
        live.prompt_line.as_deref(),
        Some("Implement user authentication flow")
    );
    assert_eq!(live.turn_usage.input_tokens, 100);
    assert_eq!(live.turn_usage.output_tokens, 50);
    assert_eq!(live.session_duration_ms, 2 * 60 * 1000);
    assert_eq!(live.turn_duration_ms, 2 * 60 * 1000);

    let sum_spark: f64 = live.sparkline_cost_per_minute.iter().sum();
    assert!(sum_spark > 0.0);
}

fn live_with(
    conn: &Connection,
    claude_dir: &std::path::Path,
    checker: &MockPidChecker,
    now: chrono::DateTime<Local>,
    picks: &[(FilterGroup, &str)],
) -> LiveSnapshot {
    let mut filter = Filter::default();
    for (group, value) in picks {
        filter.toggle(*group, value);
    }
    query_live_snapshot(
        conn,
        PriceTable::embedded(),
        &[claude_dir.to_path_buf()],
        checker,
        &filter,
        now,
    )
    .unwrap()
}

#[test]
fn test_live_filter_hides_sessions_and_counts_only_selected_models() {
    let dir = tempdir().unwrap();
    let (conn, claude_dir, checker, now) = seed_running_alpha(dir.path());
    let opus_at = now.timestamp_millis() - 3 * 60 * 1000;
    journal_request(
        &conn,
        &claude_dir,
        "msg-0",
        "claude-opus-5-5",
        (1000, 500),
        opus_at,
    );

    let all = live_with(&conn, &claude_dir, &checker, now, &[]);
    assert_eq!(all.sessions[0].turn_usage.input_tokens, 1_100);
    assert_eq!(all.sessions[0].turn_duration_ms, 3 * 60 * 1000);
    assert!(
        all.choices
            .models
            .contains(&"claude-sonnet-5-5".to_string())
    );

    let sonnet = live_with(
        &conn,
        &claude_dir,
        &checker,
        now,
        &[(FilterGroup::Model, "claude-sonnet-5-5")],
    );
    let row = &sonnet.sessions[0];
    assert_eq!(row.turn_usage.input_tokens, 100);
    assert_eq!(row.session_usage.input_tokens, 100);
    assert_eq!(row.turn_duration_ms, 3 * 60 * 1000);
    assert_eq!(sonnet.formatted_today_cost, all.formatted_today_cost);

    for picks in [
        [(FilterGroup::Model, "gpt-5-codex")],
        [(FilterGroup::Agent, "Codex CLI")],
        [(FilterGroup::Project, "/Workspace/project/other-app")],
    ] {
        assert_eq!(
            live_with(&conn, &claude_dir, &checker, now, &picks)
                .sessions
                .len(),
            0
        );
    }
    let mine = live_with(
        &conn,
        &claude_dir,
        &checker,
        now,
        &[(FilterGroup::Project, "/Workspace/project/my-app")],
    );
    assert_eq!(mine.sessions.len(), 1);
}

#[test]
fn test_live_answer_with_filter_matches_each_snapshot_asked_alone() {
    let dir = tempdir().unwrap();
    let (conn, claude_dir, checker, now) = seed_running_alpha(dir.path());
    journal_request(
        &conn,
        &claude_dir,
        "msg-0",
        "claude-opus-5-5",
        (1000, 500),
        now.timestamp_millis() - 3 * 60 * 1000,
    );

    for (group, value) in [
        (FilterGroup::Agent, "Claude Code"),
        (FilterGroup::Agent, "Codex CLI"),
        (FilterGroup::Model, "claude-sonnet-5-5"),
        (FilterGroup::Project, "/Workspace/project/other-app"),
    ] {
        let mut filter = Filter::default();
        filter.toggle(group, value);
        let answer = answer_request(
            &conn,
            PriceTable::embedded(),
            &checker,
            QueryRequest::Live {
                claude_dirs: vec![claude_dir.clone()],
                filter,
            },
            false,
            now,
        );
        let Some(QueryResponse::Live(live)) = answer else {
            panic!("no Live answer");
        };
        assert_eq!(live.all, live_with(&conn, &claude_dir, &checker, now, &[]));
        assert_eq!(
            live.filtered,
            Some(live_with(
                &conn,
                &claude_dir,
                &checker,
                now,
                &[(group, value)]
            ))
        );
    }
}

#[test]
fn test_live_drawer_duration_follows_live_row_while_running() {
    let dir = tempdir().unwrap();
    let (conn, claude_dir, checker, now) = seed_running_alpha(dir.path());
    let later = now + chrono::Duration::minutes(5);
    let table = PriceTable::embedded();
    let dirs = [claude_dir];

    let live =
        query_live_snapshot(&conn, table, &dirs, &checker, &Filter::default(), later).unwrap();
    let row = &live.sessions[0];
    assert_eq!(row.session_duration_ms, 7 * 60 * 1000);

    let target = DetailTarget::Session {
        session_id: "sess-live-alpha".to_string(),
    };
    let detail = query_detail_snapshot(
        &conn,
        table,
        &DetailQuery {
            target,
            period: None,
            filter: Filter::default(),
        },
        &dirs,
        &checker,
        &later,
    )
    .unwrap()
    .expect("session detail exists");
    let DetailSnapshot::Session(session) = detail else {
        panic!("expected Session detail");
    };
    assert_eq!(
        session.summary.duration_ms,
        u64::try_from(row.session_duration_ms).unwrap()
    );
    assert_eq!(
        session.turns[0].duration_ms,
        u64::try_from(row.turn_duration_ms).unwrap()
    );
    assert!(session.turns[0].still_running);
}

fn insert_breakdown_row(
    conn: &Connection,
    model: &str,
    is_sub: i64,
    block: i64,
    [inp, out, cr, c5, c1]: [i64; 5],
    [dur, act, turn_start]: [i64; 3],
) {
    conn.execute(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms, data_folder_ref
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 0, ?17, 1);",
        params![
            "Claude Code",
            "sess-1",
            "sess-1:t1",
            model,
            is_sub,
            block,
            inp,
            out,
            cr,
            c5,
            c1,
            dur,
            act,
            "Refactor pricing module",
            "/repo/app",
            "/repo/app",
            turn_start,
        ],
    )
    .unwrap();
}

#[test]
fn test_detail_turn_breakdown_sums_to_totals() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("detail_turn.db");
    let mut conn = Connection::open(&db_path).unwrap();
    apply_migrations(&mut conn).unwrap();

    let now = Local
        .with_ymd_and_hms(2026, 11, 24, 15, 0, 0)
        .single()
        .unwrap();
    let block1 = now.timestamp_millis() - 900_000;
    let block2 = now.timestamp_millis();

    let rows = [
        (
            "claude-opus-5-5",
            0,
            block1,
            [1000, 500, 20_000, 300, 0],
            60_000,
            60_000,
        ),
        (
            "claude-opus-5-5",
            0,
            block2,
            [500, 250, 10_000, 100, 0],
            120_000,
            90_000,
        ),
        (
            "claude-haiku-5-5",
            0,
            block1,
            [200, 100, 5_000, 0, 50],
            60_000,
            60_000,
        ),
        (
            "claude-sonnet-5-5",
            1,
            block1,
            [800, 400, 15_000, 200, 0],
            60_000,
            60_000,
        ),
        (
            "claude-opus-5-5",
            1,
            block2,
            [400, 300, 8_000, 0, 100],
            120_000,
            90_000,
        ),
    ];
    for (model, is_sub, blk, tokens, dur, act) in rows {
        insert_breakdown_row(&conn, model, is_sub, blk, tokens, [dur, act, block1]);
    }

    let table = PriceTable::embedded();
    let checker = MockPidChecker::new();
    let detail = query_detail_snapshot(
        &conn,
        table,
        &DetailQuery {
            target: DetailTarget::Turn {
                session_id: "sess-1".to_string(),
                turn_id: "sess-1:t1".to_string(),
            },
            period: None,
            filter: Filter::default(),
        },
        &[],
        &checker,
        &now,
    )
    .unwrap()
    .expect("turn detail exists");

    let DetailSnapshot::Turn(turn) = detail else {
        panic!("expected Turn detail");
    };

    assert_eq!(turn.summary.duration_ms, 180_000);
    assert_eq!(turn.summary.active_duration_ms, 150_000);
    assert_eq!(turn.main_models.len(), 2);
    assert_eq!(turn.subagent_models.len(), 2);

    let mut sum_usage = Usage::default();
    let mut sum_cost = 0.0f64;
    for row in turn.main_models.iter().chain(turn.subagent_models.iter()) {
        sum_usage.add(row.usage);
        sum_cost += row.cost.known_amount().unwrap();
    }

    assert_eq!(sum_usage, turn.summary.usage);
    let total_cost = turn.summary.cost.known_amount().unwrap();
    assert!((sum_cost - total_cost).abs() < 1e-9);
}

#[test]
#[allow(clippy::too_many_lines)]
fn test_detail_session_turns_and_background_conservation() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("detail_session.db");
    let mut conn = Connection::open(&db_path).unwrap();
    apply_migrations(&mut conn).unwrap();

    let claude_dir = dir.path().join("claude");
    std::fs::create_dir_all(&claude_dir).unwrap();

    let now = Local
        .with_ymd_and_hms(2026, 11, 24, 15, 0, 0)
        .single()
        .unwrap();
    let today_ts = now.timestamp_millis() - 3_600_000;
    let yesterday_ts = today_ts - 86_400_000;

    PidFileBuilder::new(&claude_dir, 3001, "sess-bg")
        .cwd("/repo/app")
        .status("working")
        .started_at(yesterday_ts)
        .proc_start(1_700_000_000)
        .write()
        .unwrap();

    let mut checker = MockPidChecker::new();
    checker.add_pid(3001, Some(1_700_000_000));

    let insert = |conn: &Connection,
                  turn_id: &str,
                  model: &str,
                  ts: i64,
                  inp: i64,
                  out: i64,
                  dur: i64,
                  act: i64,
                  prompt: Option<&str>| {
        conn.execute(
            "INSERT INTO turn_aggregates (
                agent, session_id, turn_id, model, is_subagent, block_start_utc,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
                duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms, data_folder_ref
            ) VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, 0, 0, 0, ?8, ?9, ?10, ?11, ?12, 0, ?13, 1);",
            params![
                "Claude Code",
                "sess-bg",
                turn_id,
                model,
                ts,
                inp,
                out,
                dur,
                act,
                prompt,
                "/repo/app",
                "/repo/app",
                prompt.map(|_| ts),
            ],
        )
        .unwrap();
    };

    insert(
        &conn,
        "sess-bg:t1",
        "claude-sonnet-5-5",
        yesterday_ts,
        1_000,
        500,
        120_000,
        60_000,
        Some("Yesterday turn"),
    );
    insert(
        &conn,
        "sess-bg:t2",
        "claude-opus-5-5",
        today_ts,
        2_000,
        1_000,
        180_000,
        120_000,
        Some("Today turn"),
    );
    insert(
        &conn,
        "sess-bg:background:0",
        "claude-haiku-5-5",
        today_ts,
        500,
        200,
        0,
        0,
        None,
    );

    let table = PriceTable::embedded();
    let claude_dirs = [claude_dir];

    let today_detail = query_detail_snapshot(
        &conn,
        table,
        &DetailQuery {
            target: DetailTarget::Session {
                session_id: "sess-bg".to_string(),
            },
            period: Some(PeriodSelection::Today),
            filter: Filter::default(),
        },
        &claude_dirs,
        &checker,
        &now,
    )
    .unwrap()
    .expect("today detail exists");

    let DetailSnapshot::Session(sess_today) = today_detail else {
        panic!("expected Session detail");
    };
    assert!(sess_today.summary.still_running);
    assert_eq!(sess_today.turns.len(), 1);
    assert_eq!(sess_today.turns[0].turn_id, "sess-bg:t2");
    assert!(sess_today.turns[0].still_running);

    let bg = sess_today
        .background
        .as_ref()
        .expect("background usage present");
    assert_eq!(bg.usage.input_tokens, 500);
    assert_eq!(bg.usage.output_tokens, 200);

    let mut turns_plus_bg_usage = bg.usage;
    let mut turns_plus_bg_cost = bg.cost.known_amount().unwrap();
    for t in &sess_today.turns {
        turns_plus_bg_usage.add(t.usage);
        turns_plus_bg_cost += t.cost.known_amount().unwrap();
    }
    assert_eq!(turns_plus_bg_usage, sess_today.summary.usage);
    assert!((turns_plus_bg_cost - sess_today.summary.cost.known_amount().unwrap()).abs() < 1e-9);

    let heavy_today = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Sessions,
            period: PeriodSelection::Today,
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(heavy_today.rows.len(), 1);
    assert_eq!(heavy_today.rows[0].usage, sess_today.summary.usage);
    assert!(
        (heavy_today.rows[0].cost.known_amount().unwrap()
            - sess_today.summary.cost.known_amount().unwrap())
        .abs()
            < 1e-9
    );

    let full_detail = query_detail_snapshot(
        &conn,
        table,
        &DetailQuery {
            target: DetailTarget::Session {
                session_id: "sess-bg".to_string(),
            },
            period: None,
            filter: Filter::default(),
        },
        &claude_dirs,
        &checker,
        &now,
    )
    .unwrap()
    .expect("full detail exists");
    let DetailSnapshot::Session(sess_full) = full_detail else {
        panic!("expected Session detail");
    };
    assert_eq!(sess_full.turns.len(), 2);
    assert!(
        !sess_full
            .turns
            .iter()
            .any(|t| t.turn_id.contains(":background:"))
    );
    assert_eq!(sess_full.summary.usage.input_tokens, 3_500);
}

#[test]
fn test_detail_session_omits_zero_background() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("detail_no_bg.db");
    let mut conn = Connection::open(&db_path).unwrap();
    apply_migrations(&mut conn).unwrap();

    let now = Local
        .with_ymd_and_hms(2026, 11, 24, 15, 0, 0)
        .single()
        .unwrap();
    let ts = now.timestamp_millis();

    conn.execute(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected, turn_start_ms, data_folder_ref
        ) VALUES (?1, ?2, ?3, ?4, 0, ?5, 100, 50, 0, 0, 0, 60000, 60000, 'Hello', '/repo/app', '/repo/app', 0, ?5, 1);",
        params!["Claude Code", "sess-clean", "sess-clean:t1", "claude-sonnet-5-5", ts],
    )
    .unwrap();

    let detail = query_detail_snapshot(
        &conn,
        PriceTable::embedded(),
        &DetailQuery {
            target: DetailTarget::Session {
                session_id: "sess-clean".to_string(),
            },
            period: None,
            filter: Filter::default(),
        },
        &[],
        &MockPidChecker::new(),
        &now,
    )
    .unwrap()
    .unwrap();

    let DetailSnapshot::Session(sess) = detail else {
        panic!("expected Session detail");
    };
    assert!(sess.background.is_none());
}
