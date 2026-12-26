use chrono::Local;
use lumeter::index::{Index, JournalEntry};
use lumeter::price::{CostSummary, PriceTable};
use lumeter::query::{Filter, local_today_start_ms, query_today_cost};
use tempfile::tempdir;

#[test]
fn test_query_today_cost_empty() {
    let dir = tempdir().expect("temp dir");
    let db_path = dir.path().join("index.db");
    let index = Index::open(&db_path).expect("open db");
    let table = PriceTable::embedded();

    let now = Local::now();
    let cost = query_today_cost(index.conn(), table, now).expect("query cost");
    assert_eq!(cost, CostSummary::Known(0.0));
    assert_eq!(cost.format_tray(), "$0.00");
}

#[test]
fn test_query_today_cost_priced_and_date_filter() {
    let dir = tempdir().expect("temp dir");
    let db_path = dir.path().join("index.db");
    let mut index = Index::open(&db_path).expect("open db");
    let table = PriceTable::embedded();

    let now = Local::now();
    let today_start = local_today_start_ms(now);

    let yesterday_ts = today_start - (12 * 3600 * 1000);
    let today_ts = today_start + (2 * 3600 * 1000);

    index
        .record_journal_entry(
            &JournalEntry {
                message_id: "msg-yesterday".into(),
                session_id: "sess-1".into(),
                turn_id: "turn-1".into(),
                model: "claude-opus-5-5".into(),
                input_tokens: 1_000_000,
                output_tokens: 1_000_000,
                timestamp: yesterday_ts,
                block_start_utc: yesterday_ts,
                data_folder: "/fake".into(),
                reader_version: 1,
                ..JournalEntry::default()
            },
            "Claude Code",
        )
        .expect("insert yesterday");

    index
        .record_journal_entry(
            &JournalEntry {
                message_id: "msg-today".into(),
                session_id: "sess-1".into(),
                turn_id: "turn-2".into(),
                model: "claude-opus-5-5".into(),
                input_tokens: 1_000_000,
                output_tokens: 1_000_000,
                timestamp: today_ts,
                block_start_utc: today_ts,
                data_folder: "/fake".into(),
                reader_version: 1,
                ..JournalEntry::default()
            },
            "Claude Code",
        )
        .expect("insert today");

    let cost = query_today_cost(index.conn(), table, now).expect("query cost");
    assert_eq!(cost, CostSummary::Known(24.0));
    assert_eq!(cost.format_tray(), "$24.00");
}

#[test]
fn test_query_today_cost_partial_and_unknown() {
    let dir = tempdir().expect("temp dir");
    let db_path = dir.path().join("index.db");
    let mut index = Index::open(&db_path).expect("open db");
    let table = PriceTable::embedded();

    let now = Local::now();
    let today_ts = local_today_start_ms(now) + 1000;

    index
        .record_journal_entry(
            &JournalEntry {
                message_id: "msg-unknown".into(),
                session_id: "sess-1".into(),
                turn_id: "turn-1".into(),
                model: "mystery-model-x".into(),
                input_tokens: 1000,
                output_tokens: 1000,
                timestamp: today_ts,
                block_start_utc: today_ts,
                data_folder: "/fake".into(),
                reader_version: 1,
                ..JournalEntry::default()
            },
            "Claude Code",
        )
        .expect("insert unknown");

    let cost = query_today_cost(index.conn(), table, now).expect("query cost");
    assert_eq!(cost, CostSummary::Unknown);
    assert_eq!(cost.format_tray(), "?");

    index
        .record_journal_entry(
            &JournalEntry {
                message_id: "msg-known".into(),
                session_id: "sess-1".into(),
                turn_id: "turn-2".into(),
                model: "claude-sonnet-5-5".into(),
                input_tokens: 1_000_000,
                output_tokens: 0,
                timestamp: today_ts + 10,
                block_start_utc: today_ts + 10,
                data_folder: "/fake".into(),
                reader_version: 1,
                ..JournalEntry::default()
            },
            "Claude Code",
        )
        .expect("insert known");

    let cost = query_today_cost(index.conn(), table, now).expect("query cost");
    assert_eq!(cost, CostSummary::Partial(2.0));
    assert_eq!(cost.format_tray(), "≥ $2.00");
}

#[test]
fn test_history_period_slicing_india_timezone_and_invariants() {
    use chrono::{FixedOffset, TimeZone};
    use lumeter::index::migration::apply_migrations;
    use lumeter::query::{DeltaResult, PeriodSelection, query_history_snapshot};

    let dir = tempdir().expect("temp dir");
    let db_path = dir.path().join("index.db");
    let mut conn = rusqlite::Connection::open(&db_path).expect("open db");
    apply_migrations(&mut conn).expect("migrations");
    let table = PriceTable::embedded();

    let tz_india = FixedOffset::east_opt(5 * 3600 + 30 * 60).unwrap();
    let now = tz_india
        .with_ymd_and_hms(2026, 11, 25, 14, 30, 0)
        .single()
        .unwrap();

    let today_midnight = tz_india
        .with_ymd_and_hms(2026, 11, 25, 0, 0, 0)
        .single()
        .unwrap();
    let today_midnight_utc = today_midnight.timestamp_millis();
    let yesterday_start_utc = today_midnight_utc - (24 * 3600 * 1000);
    let yesterday_block_utc = today_midnight_utc - 900_000;
    let today_block_utc = today_midnight_utc + (10 * 3600 * 1000);
    let tomorrow_block_utc = today_midnight_utc + (25 * 3600 * 1000);

    conn.execute(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, data_folder_ref
        ) VALUES
        ('Claude Code', 's-yest-start', 't-yest-start', 'claude-sonnet-5-5', 0, ?1, 500000, 0, 0, 0, 0, 30000, 30000, 1),
        ('Claude Code', 's-yest', 't-yest', 'claude-sonnet-5-5', 0, ?2, 1000000, 0, 0, 0, 0, 60000, 60000, 1),
        ('Claude Code', 's-today', 't-today', 'claude-sonnet-5-5', 0, ?3, 2000000, 0, 0, 0, 0, 120000, 120000, 1),
        ('Codex CLI', 's-today-cx', 't-today-cx', 'gpt-5-codex', 0, ?3, 500000, 0, 0, 0, 0, 30000, 30000, 1),
        ('Claude Code', 's-tom', 't-tom', 'claude-sonnet-5-5', 0, ?4, 4000000, 0, 0, 0, 0, 180000, 180000, 1);",
        rusqlite::params![yesterday_start_utc, yesterday_block_utc, today_block_utc, tomorrow_block_utc],
    )
    .expect("insert aggregates");

    let snapshot = query_history_snapshot(
        &conn,
        table,
        &PeriodSelection::Today,
        &Filter::default(),
        now,
    )
    .expect("history snapshot");

    assert_eq!(snapshot.chart_buckets.len(), 24);
    assert_eq!(snapshot.total_usage.input_tokens, 2_500_000);
    assert_eq!(snapshot.total_active_duration_ms, 150_000);

    let sum_chart_cost: f64 = snapshot
        .chart_buckets
        .iter()
        .map(|b| b.claude_cost + b.codex_cost + b.antigravity_cost)
        .sum();
    let sum_chart_tokens: u64 = snapshot
        .chart_buckets
        .iter()
        .map(|b| b.claude_tokens + b.codex_tokens + b.antigravity_tokens)
        .sum();
    let sum_chart_active_ms: u64 = snapshot
        .chart_buckets
        .iter()
        .map(|b| b.claude_active_ms + b.codex_active_ms + b.antigravity_active_ms)
        .sum();

    assert_eq!(sum_chart_tokens, snapshot.total_usage.total_tokens());
    assert_eq!(sum_chart_active_ms, snapshot.total_active_duration_ms);
    assert!((sum_chart_cost - 4.625).abs() < 1e-4);

    let sum_agent_cost: f64 = snapshot
        .agent_rows
        .iter()
        .map(|r| match r.cost {
            CostSummary::Known(v) | CostSummary::Partial(v) => v,
            CostSummary::Unknown => 0.0,
        })
        .sum();
    let sum_agent_tokens: u64 = snapshot
        .agent_rows
        .iter()
        .map(|r| r.usage.total_tokens())
        .sum();
    let sum_agent_active_ms: u64 = snapshot
        .agent_rows
        .iter()
        .map(|r| r.active_duration_ms)
        .sum();

    assert_eq!(sum_agent_tokens, snapshot.total_usage.total_tokens());
    assert_eq!(sum_agent_active_ms, snapshot.total_active_duration_ms);
    assert!((sum_agent_cost - sum_chart_cost).abs() < 1e-4);

    match snapshot.cost_delta {
        DeltaResult::Percent(p) => {
            assert!(p > 0.0);
        }
        DeltaResult::NotEnoughData => panic!("expected percentage comparison"),
    }
}

#[test]
fn test_history_period_slicing_nepal_timezone_and_not_enough_data() {
    use chrono::{FixedOffset, TimeZone};
    use lumeter::index::migration::apply_migrations;
    use lumeter::query::{DeltaResult, PeriodSelection, query_history_snapshot};

    let dir = tempdir().expect("temp dir");
    let db_path = dir.path().join("index.db");
    let mut conn = rusqlite::Connection::open(&db_path).expect("open db");
    apply_migrations(&mut conn).expect("migrations");
    let table = PriceTable::embedded();

    let tz_nepal = FixedOffset::east_opt(5 * 3600 + 45 * 60).unwrap();
    let now = tz_nepal
        .with_ymd_and_hms(2026, 11, 25, 10, 0, 0)
        .single()
        .unwrap();

    let today_midnight = tz_nepal
        .with_ymd_and_hms(2026, 11, 25, 0, 0, 0)
        .single()
        .unwrap();
    let today_midnight_utc = today_midnight.timestamp_millis();
    let today_block_utc = today_midnight_utc + (2 * 3600 * 1000);

    conn.execute(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, data_folder_ref
        ) VALUES
        ('Claude Code', 's-today', 't-today', 'claude-sonnet-5-5', 0, ?1, 1000000, 0, 0, 0, 0, 60000, 60000, 1);",
        rusqlite::params![today_block_utc],
    )
    .expect("insert aggregate");

    let snapshot = query_history_snapshot(
        &conn,
        table,
        &PeriodSelection::Last7Days,
        &Filter::default(),
        now,
    )
    .expect("history snapshot");

    assert_eq!(snapshot.chart_buckets.len(), 7);
    assert_eq!(snapshot.comparison_label, "against the previous 7 days");
    assert_eq!(snapshot.cost_delta, DeltaResult::NotEnoughData);
    assert_eq!(snapshot.usage_delta, DeltaResult::NotEnoughData);
    assert_eq!(snapshot.duration_delta, DeltaResult::NotEnoughData);
}
