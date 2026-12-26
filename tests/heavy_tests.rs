use chrono::{FixedOffset, TimeZone};
use lumeter::index::migration::apply_migrations;
use lumeter::price::{CostSummary, PriceTable};
use lumeter::query::{
    Filter, HeavyQuery, HeavySort, HeavyTab, PeriodSelection, UnpricedModelUsage,
    query_heavy_snapshot, query_history_snapshot,
};
use rusqlite::{Connection, params};
use tempfile::tempdir;

fn setup_db() -> (tempfile::TempDir, Connection) {
    let dir = tempdir().expect("temp dir");
    let db_path = dir.path().join("index.db");
    let mut conn = Connection::open(&db_path).expect("open db");
    apply_migrations(&mut conn).expect("migrations");
    (dir, conn)
}

#[allow(clippy::too_many_arguments)]
fn insert_agg(
    conn: &Connection,
    agent: &str,
    session_id: &str,
    turn_id: &str,
    model: &str,
    is_subagent: i32,
    block_start_utc: i64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_short: u64,
    cache_hour: u64,
    duration_ms: u64,
    active_ms: u64,
    prompt_line: Option<&str>,
    project_root: Option<&str>,
    turn_start_ms: Option<i64>,
) {
    conn.execute(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected,
            turn_start_ms, data_folder_ref
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15, 0, ?16, 1);",
        params![
            agent,
            session_id,
            turn_id,
            model,
            is_subagent,
            block_start_utc,
            input,
            output,
            cache_read,
            cache_short,
            cache_hour,
            duration_ms,
            active_ms,
            prompt_line,
            project_root,
            turn_start_ms.unwrap_or(block_start_utc),
        ],
    )
    .expect("insert aggregate");
}

#[test]
#[allow(clippy::too_many_lines)]
fn test_heavy_ranking_all_sort_keys_and_tabs() {
    let (_dir, conn) = setup_db();
    let table = PriceTable::embedded();
    let tz = FixedOffset::east_opt(7 * 3600).unwrap();
    let now = tz
        .with_ymd_and_hms(2026, 11, 25, 14, 0, 0)
        .single()
        .unwrap();
    let today_start = tz
        .with_ymd_and_hms(2026, 11, 25, 0, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();

    let b1 = today_start + 3_600_000;
    let b2 = today_start + 7_200_000;

    insert_agg(
        &conn,
        "Claude Code",
        "s1",
        "s1:t1",
        "claude-opus-5-5",
        0,
        b1,
        1_000_000,
        500_000,
        100_000,
        10_000,
        0,
        600_000,
        120_000,
        Some("first prompt"),
        Some("/work/alpha"),
        Some(b1),
    );
    insert_agg(
        &conn,
        "Claude Code",
        "s1",
        "s1:t2",
        "claude-sonnet-5-5",
        0,
        b2,
        200_000,
        100_000,
        10_000_000,
        500_000,
        100_000,
        180_000,
        180_000,
        Some("second prompt"),
        Some("/work/alpha"),
        Some(b2),
    );
    insert_agg(
        &conn,
        "Codex CLI",
        "s2",
        "s2:t1",
        "gpt-5-codex",
        0,
        b1,
        5_000_000,
        10_000,
        0,
        0,
        0,
        300_000,
        250_000,
        Some("codex input heavy"),
        Some("/work/alpha"),
        Some(b1 + 60_000),
    );
    insert_agg(
        &conn,
        "Claude Code",
        "s3",
        "s3:t1",
        "claude-sonnet-5-5",
        0,
        b1,
        100_000,
        2_000_000,
        0,
        0,
        0,
        900_000,
        60_000,
        Some("output heavy"),
        Some("/work/beta"),
        Some(b1 + 120_000),
    );

    let by_cost = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(by_cost.total_count, 4);
    assert_eq!(by_cost.rows[0].id, "s3:t1");
    assert_eq!(by_cost.rows[1].id, "s1:t1");

    let by_input = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::UsageInput,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(by_input.rows[0].id, "s2:t1");

    let by_output = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::UsageOutput,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(by_output.rows[0].id, "s3:t1");

    let by_cache_read = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::UsageCacheRead,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(by_cache_read.rows[0].id, "s1:t2");

    let by_cache_write = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::UsageCacheWrite,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(by_cache_write.rows[0].id, "s1:t2");
    assert_eq!(by_cache_write.rows[0].usage.cache_write_tokens(), 600_000);

    let by_total = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::UsageTotal,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(by_total.rows[0].id, "s1:t2");

    let by_active = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::ActiveDuration,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(by_active.rows[0].id, "s2:t1");

    let by_duration = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::Duration,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(by_duration.rows[0].id, "s3:t1");

    let projects = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Projects,
            period: PeriodSelection::Today,
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(projects.total_count, 2);
    let alpha = projects
        .rows
        .iter()
        .find(|r| r.title == "alpha")
        .expect("alpha project");
    assert_eq!(alpha.agent_count, 2);
    assert_eq!(alpha.agent, "Claude Code");
    assert_eq!(alpha.subtitle, "2 Sessions · 3 Turns");
}

#[test]
#[allow(clippy::too_many_lines)]
fn test_heavy_partly_priced_and_unknown_ordering() {
    let (_dir, conn) = setup_db();
    let table = PriceTable::embedded();
    let tz = FixedOffset::east_opt(0).unwrap();
    let now = tz
        .with_ymd_and_hms(2026, 11, 25, 12, 0, 0)
        .single()
        .unwrap();
    let b1 = tz
        .with_ymd_and_hms(2026, 11, 25, 8, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();

    insert_agg(
        &conn,
        "Claude Code",
        "s-known-high",
        "s-known-high:t1",
        "claude-opus-5-5",
        0,
        b1,
        10_000_000,
        0,
        0,
        0,
        0,
        60_000,
        60_000,
        Some("known high"),
        Some("/work/p"),
        None,
    );

    insert_agg(
        &conn,
        "Claude Code",
        "s-partial",
        "s-partial:t1",
        "claude-opus-5-5",
        0,
        b1,
        5_000_000,
        0,
        0,
        0,
        0,
        60_000,
        60_000,
        Some("partial"),
        Some("/work/p"),
        None,
    );
    insert_agg(
        &conn,
        "Claude Code",
        "s-partial",
        "s-partial:t1",
        "mystery-subagent-model",
        1,
        b1,
        120_000,
        30_000,
        0,
        0,
        0,
        60_000,
        60_000,
        None,
        Some("/work/p"),
        None,
    );

    insert_agg(
        &conn,
        "Claude Code",
        "s-known-low",
        "s-known-low:t1",
        "claude-sonnet-5-5",
        0,
        b1,
        1_000_000,
        0,
        0,
        0,
        0,
        60_000,
        60_000,
        Some("known low"),
        Some("/work/p"),
        None,
    );

    insert_agg(
        &conn,
        "Claude Code",
        "s-zero",
        "s-zero:t1",
        "claude-sonnet-5-5",
        0,
        b1,
        0,
        0,
        0,
        0,
        0,
        60_000,
        60_000,
        Some("zero cost"),
        Some("/work/p"),
        None,
    );

    insert_agg(
        &conn,
        "Codex CLI",
        "s-unknown",
        "s-unknown:t1",
        "codex-auto-review",
        0,
        b1,
        9_000_000,
        1_000_000,
        0,
        0,
        0,
        60_000,
        60_000,
        Some("unknown only"),
        Some("/work/p"),
        None,
    );

    let snap = query_heavy_snapshot(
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

    let ids: Vec<&str> = snap.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "s-known-high",
            "s-partial",
            "s-known-low",
            "s-zero",
            "s-unknown"
        ]
    );
    assert!(matches!(snap.rows[1].cost, CostSummary::Partial(_)));
    assert_eq!(
        snap.rows[1].unpriced_models,
        vec![UnpricedModelUsage {
            model: "mystery-subagent-model".to_string(),
            tokens: 150_000,
        }]
    );
    assert_eq!(snap.rows[4].cost, CostSummary::Unknown);
    assert_eq!(snap.rows[4].usage.total_tokens(), 10_000_000);
}

#[test]
#[allow(clippy::too_many_lines)]
fn test_heavy_in_period_slicing_background_and_history_agreement() {
    let (_dir, conn) = setup_db();
    let table = PriceTable::embedded();

    let tz_nepal = FixedOffset::east_opt(5 * 3600 + 45 * 60).unwrap();
    let now = tz_nepal
        .with_ymd_and_hms(2026, 11, 25, 10, 0, 0)
        .single()
        .unwrap();
    let today_midnight = tz_nepal
        .with_ymd_and_hms(2026, 11, 25, 0, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();

    let yesterday_block = today_midnight - 900_000;
    let today_block_1 = today_midnight;
    let today_block_2 = today_midnight + 900_000;

    insert_agg(
        &conn,
        "Claude Code",
        "s-cross",
        "s-cross:t0",
        "claude-sonnet-5-5",
        0,
        yesterday_block,
        1_000_000,
        0,
        0,
        0,
        0,
        300_000,
        300_000,
        Some("session start prompt"),
        Some("/work/repo-a"),
        Some(yesterday_block),
    );
    insert_agg(
        &conn,
        "Claude Code",
        "s-cross",
        "s-cross:t1",
        "claude-sonnet-5-5",
        0,
        yesterday_block,
        500_000,
        0,
        0,
        0,
        0,
        200_000,
        100_000,
        Some("cross edge turn"),
        Some("/work/repo-a"),
        Some(yesterday_block + 600_000),
    );
    insert_agg(
        &conn,
        "Claude Code",
        "s-cross",
        "s-cross:t1",
        "claude-sonnet-5-5",
        0,
        today_block_1,
        2_000_000,
        0,
        0,
        0,
        0,
        400_000,
        250_000,
        Some("cross edge turn"),
        Some("/work/repo-a"),
        Some(yesterday_block + 600_000),
    );
    insert_agg(
        &conn,
        "Claude Code",
        "s-cross",
        "s-cross:t1",
        "claude-haiku-5-5",
        1,
        today_block_1,
        100_000,
        0,
        0,
        0,
        0,
        400_000,
        250_000,
        None,
        Some("/work/repo-a"),
        Some(yesterday_block + 600_000),
    );
    insert_agg(
        &conn,
        "Claude Code",
        "s-cross",
        "s-cross:background:0",
        "claude-haiku-5-5",
        0,
        today_block_2,
        300_000,
        0,
        0,
        0,
        0,
        0,
        0,
        None,
        Some("/work/repo-a"),
        None,
    );

    let history = query_history_snapshot(
        &conn,
        table,
        &PeriodSelection::Today,
        &Filter::default(),
        now,
    )
    .unwrap();
    let heavy_projects = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Projects,
            period: PeriodSelection::Today,
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    let heavy_sessions = query_heavy_snapshot(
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
    let heavy_turns = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();

    assert_eq!(heavy_sessions.rows.len(), 1);
    let sess = &heavy_sessions.rows[0];
    assert_eq!(sess.subtitle, "session start prompt");
    assert_eq!(sess.usage.input_tokens, 2_400_000);
    assert_eq!(sess.active_duration_ms, 250_000);
    assert_eq!(sess.duration_ms, 400_000);

    assert_eq!(heavy_turns.rows.len(), 1);
    assert_eq!(heavy_turns.rows[0].id, "s-cross:t1");
    assert_eq!(heavy_turns.rows[0].usage.input_tokens, 2_100_000);

    let proj_tokens: u64 = heavy_projects
        .rows
        .iter()
        .map(|r| r.usage.total_tokens())
        .sum();
    let sess_tokens: u64 = heavy_sessions
        .rows
        .iter()
        .map(|r| r.usage.total_tokens())
        .sum();
    let proj_active: u64 = heavy_projects
        .rows
        .iter()
        .map(|r| r.active_duration_ms)
        .sum();
    let sess_active: u64 = heavy_sessions
        .rows
        .iter()
        .map(|r| r.active_duration_ms)
        .sum();
    let proj_cost: f64 = heavy_projects
        .rows
        .iter()
        .filter_map(|r| r.cost.known_amount())
        .sum();
    let sess_cost: f64 = heavy_sessions
        .rows
        .iter()
        .filter_map(|r| r.cost.known_amount())
        .sum();

    assert_eq!(proj_tokens, history.total_usage.total_tokens());
    assert_eq!(sess_tokens, history.total_usage.total_tokens());
    assert_eq!(proj_active, history.total_active_duration_ms);
    assert_eq!(sess_active, history.total_active_duration_ms);
    assert!((proj_cost - history.total_cost.known_amount().unwrap()).abs() < 1e-9);
    assert!((sess_cost - history.total_cost.known_amount().unwrap()).abs() < 1e-9);
}

#[test]
fn test_heavy_pagination_limit_50_and_show_more() {
    let (_dir, conn) = setup_db();
    let table = PriceTable::embedded();
    let tz = FixedOffset::east_opt(0).unwrap();
    let now = tz
        .with_ymd_and_hms(2026, 11, 25, 12, 0, 0)
        .single()
        .unwrap();
    let b1 = tz
        .with_ymd_and_hms(2026, 11, 25, 9, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();

    for i in 0..65u64 {
        let tid = format!("s1:t{i}");
        let prompt = format!("prompt {i}");
        insert_agg(
            &conn,
            "Claude Code",
            "s1",
            &tid,
            "claude-sonnet-5-5",
            0,
            b1,
            (i + 1) * 1000,
            0,
            0,
            0,
            0,
            60_000,
            60_000,
            Some(&prompt),
            Some("/work/p"),
            Some(b1 + i.cast_signed() * 1000),
        );
    }

    let page1 = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(page1.total_count, 65);
    assert_eq!(page1.rows.len(), 50);
    assert_eq!(page1.rows[0].id, "s1:t64");

    let page2 = query_heavy_snapshot(
        &conn,
        table,
        &HeavyQuery {
            tab: HeavyTab::Turns,
            period: PeriodSelection::Today,
            sort: HeavySort::Cost,
            limit: 100,
            filter: Filter::default(),
            search: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(page2.total_count, 65);
    assert_eq!(page2.rows.len(), 65);
    assert_eq!(page2.max_sort_value, page1.max_sort_value);
}
