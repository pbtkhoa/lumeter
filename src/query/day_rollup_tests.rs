use chrono::{DateTime, FixedOffset, Local, TimeZone};
use rusqlite::{Connection, params};

use crate::index::day_rollup;
use crate::index::migration::apply_migrations;
use crate::price::PriceTable;

use super::slice::{SliceScope, load_period_slices, load_slices};
use super::*;

const BLOCK_MS: i64 = 900_000;
const MODELS: [&str; 4] = [
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "unknown",
];
const PLACES: [(&str, Option<&str>); 4] = [
    ("/repo/app", Some("/repo/app")),
    ("/repo/app/packages/core", Some("/repo/app")),
    ("/repo/site", Some("/repo/site")),
    ("/scratch/notes", None),
];

struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below.max(1)
    }
}

struct Row<'a> {
    agent: &'a str,
    session: String,
    turn: String,
    model: &'a str,
    is_subagent: bool,
    is_long_context: bool,
    block: i64,
    tokens: [u64; 5],
    duration: u64,
    active: u64,
    prompt: Option<String>,
    cwd: &'a str,
    root: Option<&'a str>,
    turn_start: Option<i64>,
}

fn insert(conn: &Connection, row: &Row<'_>) {
    conn.execute(
        "INSERT INTO turn_aggregates (
            agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
            duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected,
            turn_start_ms, data_folder_ref
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 0, ?18, 1)
        ON CONFLICT(turn_id, model, is_subagent, is_long_context, block_start_utc) DO UPDATE SET
            input_tokens = input_tokens + excluded.input_tokens;",
        params![
            row.agent,
            row.session,
            row.turn,
            row.model,
            i32::from(row.is_subagent),
            i32::from(row.is_long_context),
            row.block,
            row.tokens[0],
            row.tokens[1],
            row.tokens[2],
            row.tokens[3],
            row.tokens[4],
            row.duration,
            row.active,
            row.prompt,
            row.cwd,
            row.root,
            row.turn_start,
        ],
    )
    .unwrap();
}

fn fixed_now() -> DateTime<Local> {
    Local
        .with_ymd_and_hms(2026, 11, 24, 15, 7, 0)
        .single()
        .unwrap()
}

#[allow(clippy::too_many_lines)]
fn seeded_index(now_ms: i64) -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    apply_migrations(&mut conn).unwrap();
    let mut rng = Lcg(42);
    let first_block = (now_ms - 13 * 86_400_000) / BLOCK_MS * BLOCK_MS;
    for turn_index in 0..90 {
        let session_index = turn_index / 4;
        let session = format!("sess-{session_index}");
        let turn = format!("{session}:t{turn_index}");
        let agent = if session_index % 5 == 4 {
            "Codex CLI"
        } else {
            "Claude Code"
        };
        let (cwd, root) = PLACES[usize::try_from(session_index % 4).unwrap()];
        let start = first_block + i64::try_from(rng.next(13 * 96)).unwrap() * BLOCK_MS;
        let blocks = 1 + i64::try_from(rng.next(9)).unwrap();
        let main_model = MODELS[usize::try_from(rng.next(4)).unwrap()];
        let turn_start = start + i64::try_from(rng.next(BLOCK_MS as u64)).unwrap();
        let prompt = format!("prompt {turn_index} pagination {}", rng.next(1000));
        for block_index in 0..blocks {
            let block = start + block_index * BLOCK_MS;
            if block >= now_ms {
                break;
            }
            let duration = 60_000 + rng.next(840_000);
            let active = duration - rng.next(duration);
            let drifting_cwd = if root.is_none() && block_index % 3 == 2 {
                "/scratch/notes/drafts"
            } else {
                cwd
            };
            insert(
                &conn,
                &Row {
                    agent,
                    session: session.clone(),
                    turn: turn.clone(),
                    model: main_model,
                    is_subagent: false,
                    is_long_context: rng.next(12) == 0,
                    block,
                    tokens: [
                        rng.next(5_000),
                        rng.next(3_000),
                        rng.next(200_000),
                        rng.next(9_000),
                        rng.next(4_000),
                    ],
                    duration,
                    active,
                    prompt: Some(prompt.clone()),
                    cwd: drifting_cwd,
                    root,
                    turn_start: Some(turn_start),
                },
            );
            if agent == "Claude Code" && rng.next(3) == 0 {
                insert(
                    &conn,
                    &Row {
                        agent,
                        session: session.clone(),
                        turn: turn.clone(),
                        model: MODELS[usize::try_from(rng.next(3)).unwrap()],
                        is_subagent: true,
                        is_long_context: false,
                        block,
                        tokens: [rng.next(800), rng.next(900), rng.next(30_000), 0, 0],
                        duration: duration + rng.next(200_000),
                        active: active / 2,
                        prompt: None,
                        cwd,
                        root,
                        turn_start: (rng.next(4) != 0).then_some(turn_start),
                    },
                );
            }
        }
        if turn_index % 4 == 3 {
            insert(
                &conn,
                &Row {
                    agent,
                    session: session.clone(),
                    turn: format!("{session}:background:0"),
                    model: "claude-haiku-4-5",
                    is_subagent: false,
                    is_long_context: false,
                    block: start + blocks * BLOCK_MS,
                    tokens: [rng.next(2_000), rng.next(500), 0, 0, 0],
                    duration: 0,
                    active: 0,
                    prompt: None,
                    cwd,
                    root,
                    turn_start: None,
                },
            );
        }
    }
    day_rollup::refresh(&conn).unwrap();
    conn
}

fn mark_every_block_dirty(conn: &Connection) {
    conn.execute(
        "INSERT OR IGNORE INTO day_dirty (turn_id, block_start_utc)
         SELECT turn_id, block_start_utc FROM turn_aggregates;",
        [],
    )
    .unwrap();
}

#[derive(Debug)]
enum Token {
    Text(String),
    Number(f64),
}

impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Number(a), Self::Number(b)) => {
                (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
            }
            _ => false,
        }
    }
}

fn tokens(debug: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut number = String::new();
    for ch in debug.chars() {
        if ch.is_ascii_digit() || (ch == '.' && !number.is_empty()) {
            if !text.is_empty() {
                out.push(Token::Text(std::mem::take(&mut text)));
            }
            number.push(ch);
        } else {
            if !number.is_empty() {
                out.push(Token::Number(number.parse().unwrap_or_default()));
                number.clear();
            }
            text.push(ch);
        }
    }
    if !number.is_empty() {
        out.push(Token::Number(number.parse().unwrap_or_default()));
    }
    if !text.is_empty() {
        out.push(Token::Text(text));
    }
    out
}

fn periods<Tz: TimeZone>(now: &DateTime<Tz>) -> Vec<PeriodSelection> {
    let end = now.date_naive();
    vec![
        PeriodSelection::Today,
        PeriodSelection::Last7Days,
        PeriodSelection::Last30Days,
        PeriodSelection::Custom {
            start_date: (end - chrono::Days::new(9)).format("%Y-%m-%d").to_string(),
            end_date: (end - chrono::Days::new(2)).format("%Y-%m-%d").to_string(),
        },
    ]
}

fn every_answer<Tz: TimeZone>(conn: &Connection, now: &DateTime<Tz>) -> Vec<String>
where
    Tz::Offset: std::fmt::Display,
{
    let table = PriceTable::embedded();
    let mut project = Filter::default();
    project.toggle(FilterGroup::Project, "/scratch/notes");
    let mut agent = Filter::default();
    agent.toggle(FilterGroup::Agent, "Claude Code");
    let mut model = Filter::default();
    model.toggle(FilterGroup::Model, "claude-sonnet-5-5");
    let mut answers = Vec::new();
    for period in periods(now) {
        for filter in [
            Filter::default(),
            project.clone(),
            agent.clone(),
            model.clone(),
        ] {
            let history =
                query_history_snapshot(conn, table, &period, &filter, now.clone()).unwrap();
            answers.push(format!("{history:?}"));
            for tab in [HeavyTab::Projects, HeavyTab::Sessions, HeavyTab::Turns] {
                for sort in [
                    HeavySort::Cost,
                    HeavySort::UsageTotal,
                    HeavySort::ActiveDuration,
                    HeavySort::Duration,
                ] {
                    for search in [None, PromptSearch::new("pagination 1")] {
                        let query = HeavyQuery {
                            tab,
                            period: period.clone(),
                            sort,
                            limit: 50,
                            filter: filter.clone(),
                            search,
                        };
                        let heavy = query_heavy_snapshot(conn, table, &query, now.clone()).unwrap();
                        answers.push(format!("{heavy:?}"));
                    }
                }
            }
        }
    }
    answers
}

fn assert_same(rolled_up: &[String], fine: &[String]) {
    assert_eq!(rolled_up.len(), fine.len());
    for (index, (left, right)) in rolled_up.iter().zip(fine).enumerate() {
        assert!(
            tokens(left) == tokens(right),
            "answer {index} differs:\n{left}\n{right}"
        );
    }
}

#[test]
fn day_rows_answer_exactly_like_the_fifteen_minute_rows() {
    let now = fixed_now();
    let conn = seeded_index(now.timestamp_millis());
    let rolled_up = every_answer(&conn, &now);
    mark_every_block_dirty(&conn);
    let fine = every_answer(&conn, &now);
    assert_same(&rolled_up, &fine);
}

#[test]
fn long_periods_read_day_rows_instead_of_blocks() {
    let now = fixed_now();
    let conn = seeded_index(now.timestamp_millis());
    let start = now.timestamp_millis() - 20 * 86_400_000;
    let end = now.timestamp_millis() + 86_400_000;
    let fine = load_slices(
        &conn,
        SliceScope::Period {
            start_ms: start,
            end_ms: end,
        },
    )
    .unwrap();
    let rolled_up = load_period_slices(&conn, start, end, &Local).unwrap();
    assert!(
        rolled_up.len() * 3 < fine.len() * 2,
        "{} day rows against {} blocks",
        rolled_up.len(),
        fine.len()
    );
    let tokens = |slices: &[super::slice::Slice]| -> u64 {
        slices.iter().map(|s| s.usage.total_tokens()).sum()
    };
    assert_eq!(tokens(&rolled_up), tokens(&fine));
}

#[test]
fn day_rows_from_another_timezone_fall_back_to_blocks() {
    let now = fixed_now();
    let conn = seeded_index(now.timestamp_millis());
    let fine = {
        mark_every_block_dirty(&conn);
        let answers = every_answer(&conn, &now);
        conn.execute("DELETE FROM day_dirty;", []).unwrap();
        answers
    };
    conn.execute(
        "UPDATE day_sums SET day_start_utc = day_start_utc + 3600000,
         day_end_utc = day_end_utc + 3600000;",
        [],
    )
    .unwrap();
    assert_same(&every_answer(&conn, &now), &fine);
}

#[test]
fn a_viewer_in_a_half_hour_timezone_gets_the_same_answers() {
    let india = FixedOffset::east_opt(5 * 3600 + 1800).unwrap();
    let now = fixed_now().with_timezone(&india);
    let conn = seeded_index(now.timestamp_millis());
    let rolled_up = every_answer(&conn, &now);
    mark_every_block_dirty(&conn);
    assert_same(&rolled_up, &every_answer(&conn, &now));
}

#[test]
fn rows_written_without_a_refresh_still_count() {
    let now = fixed_now();
    let conn = seeded_index(now.timestamp_millis());
    let before = every_answer(&conn, &now);
    insert(
        &conn,
        &Row {
            agent: "Claude Code",
            session: "sess-late".to_string(),
            turn: "sess-late:t0".to_string(),
            model: "claude-opus-5-5",
            is_subagent: false,
            is_long_context: false,
            block: (now.timestamp_millis() - 3 * 86_400_000) / BLOCK_MS * BLOCK_MS,
            tokens: [1_000, 2_000, 3_000, 0, 0],
            duration: 600_000,
            active: 500_000,
            prompt: Some("late prompt".to_string()),
            cwd: "/repo/site",
            root: Some("/repo/site"),
            turn_start: None,
        },
    );
    let unrefreshed = every_answer(&conn, &now);
    assert_ne!(unrefreshed, before);
    day_rollup::refresh(&conn).unwrap();
    assert_same(&every_answer(&conn, &now), &unrefreshed);
    let dirty: i64 = conn
        .query_row("SELECT COUNT(*) FROM day_dirty;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dirty, 0);
}

#[test]
#[allow(clippy::too_many_lines)]
fn every_index_write_leaves_the_day_rows_complete() {
    use crate::index::{AggregateSlice, Index, JournalEntry};
    use crate::model::FileCursor;
    use std::collections::HashMap;

    let now = fixed_now().timestamp_millis();
    let block = now / BLOCK_MS * BLOCK_MS - 4 * 86_400_000;
    let mut index = Index::open_in_memory().unwrap();
    let entry = |id: &str, turn: &str, offset: i64, is_subagent: bool| JournalEntry {
        message_id: id.to_string(),
        request_id: None,
        session_id: "sess-w".to_string(),
        turn_id: turn.to_string(),
        prompt_id: Some("p-1".to_string()),
        model: "claude-opus-5-5".to_string(),
        is_subagent,
        is_long_context: false,
        input_tokens: 100,
        output_tokens: 50,
        cache_read_tokens: 1_000,
        cache_creation_5m: 10,
        cache_creation_1h: 0,
        timestamp: block + offset,
        block_start_utc: (block + offset) / BLOCK_MS * BLOCK_MS,
        cwd: Some("/repo/app".to_string()),
        project_root: Some("/repo/app".to_string()),
        is_protected: false,
        data_folder: "/home/.claude".to_string(),
        reader_version: 4,
    };
    let slice = AggregateSlice {
        agent: "Claude Code".to_string(),
        session_id: "sess-w".to_string(),
        turn_id: "sess-w:t0".to_string(),
        model: "claude-opus-5-5".to_string(),
        is_subagent: false,
        is_long_context: false,
        block_start_utc: block,
        duration_ms: 600_000,
        active_duration_ms: 400_000,
        prompt_line: Some("write path".to_string()),
        cwd: Some("/repo/app".to_string()),
        project_root: Some("/repo/app".to_string()),
        is_protected: false,
        turn_start_ms: Some(block),
        data_folder: "/home/.claude".to_string(),
        reader_version: 4,
    };
    let cursor = FileCursor {
        path: "/home/.claude/projects/app/sess-w.jsonl".to_string(),
        inode: 1,
        size: 10,
        mtime: 0,
        offset: 10,
        counted_to: 10,
        last_timestamp: None,
    };
    let sums = |index: &Index| -> (i64, i64, i64) {
        let conn = index.conn();
        let total = |table: &str| -> i64 {
            conn.query_row(
                &format!("SELECT COALESCE(SUM(input_tokens + cache_read_tokens), 0) FROM {table}"),
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let dirty = conn
            .query_row("SELECT COUNT(*) FROM day_dirty", [], |r| r.get(0))
            .unwrap();
        (total("turn_aggregates"), total("turn_days"), dirty)
    };

    index
        .record_parsed_file(
            "Claude Code",
            "sess-w",
            std::slice::from_ref(&slice),
            &HashMap::new(),
            &[entry("m-1", "sess-w:t0", 1_000, false)],
            &cursor,
        )
        .unwrap();
    index
        .record_journal_entry(&entry("m-2", "sess-w:p:p-1", 2_000, true), "Claude Code")
        .unwrap();
    index
        .reconcile_subagent_turns("sess-w", "p-1", "sess-w:t0")
        .unwrap();
    index.record_turn_slice(&slice).unwrap();
    index
        .record_background_slice(
            "Claude Code",
            "sess-w",
            0,
            "claude-haiku-4-5",
            block + BLOCK_MS,
            crate::model::Usage {
                input_tokens: 70,
                ..crate::model::Usage::default()
            },
            Some("/repo/app"),
            Some("/repo/app"),
            false,
            "/home/.claude",
            4,
        )
        .unwrap();

    let (fine, rolled, dirty) = sums(&index);
    assert_eq!(fine, 2 * 1_100 + 70);
    assert_eq!(rolled, fine);
    assert_eq!(dirty, 0);
    let stray: i64 = index
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM turn_days WHERE turn_id = 'sess-w:p:p-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stray, 0);
}
