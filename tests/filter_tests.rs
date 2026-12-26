use chrono::{DateTime, FixedOffset, TimeZone};
use lumeter::index::migration::apply_migrations;
use lumeter::price::PriceTable;
use lumeter::query::{
    DetailQuery, DetailSnapshot, DetailTarget, Filter, FilterGroup, HeavyQuery, HeavyRow,
    HeavySnapshot, HeavySort, HeavyTab, PeriodSelection, PromptSearch, query_detail_snapshot,
    query_heavy_snapshot, query_history_snapshot,
};
use lumeter::source::process::MockPidChecker;
use rusqlite::{Connection, params};
use tempfile::TempDir;

const OPUS: &str = "claude-opus-5-5";
const SONNET: &str = "claude-sonnet-5-5";
const HAIKU: &str = "claude-haiku-5-5";
const CODEX: &str = "gpt-5-codex";
const HOUR_MS: i64 = 3_600_000;
const BLOCK_MS: i64 = 900_000;
const DAY_MS: i64 = 86_400_000;

struct AggRow {
    agent: &'static str,
    session_id: &'static str,
    turn_id: &'static str,
    model: &'static str,
    block_start_utc: i64,
    input: u64,
    output: u64,
    duration_ms: u64,
    active_ms: u64,
    prompt_line: Option<&'static str>,
    project_root: &'static str,
}

impl AggRow {
    fn new(
        session_id: &'static str,
        turn_id: &'static str,
        model: &'static str,
        block: i64,
    ) -> Self {
        Self {
            agent: "Claude Code",
            session_id,
            turn_id,
            model,
            block_start_utc: block,
            input: 1_000,
            output: 100,
            duration_ms: 60_000,
            active_ms: 30_000,
            prompt_line: Some("a prompt"),
            project_root: "/work/alpha",
        }
    }

    fn agent(mut self, agent: &'static str) -> Self {
        self.agent = agent;
        self
    }

    fn tokens(mut self, input: u64, output: u64) -> Self {
        self.input = input;
        self.output = output;
        self
    }

    fn time(mut self, duration_ms: u64, active_ms: u64) -> Self {
        self.duration_ms = duration_ms;
        self.active_ms = active_ms;
        self
    }

    fn prompt(mut self, prompt_line: Option<&'static str>) -> Self {
        self.prompt_line = prompt_line;
        self
    }

    fn project(mut self, project_root: &'static str) -> Self {
        self.project_root = project_root;
        self
    }

    fn insert(&self, conn: &Connection) {
        conn.execute(
            "INSERT INTO turn_aggregates (
                agent, session_id, turn_id, model, is_subagent, block_start_utc,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_5m,
                cache_creation_1h, duration_ms, active_duration_ms, prompt_line, cwd,
                project_root, is_protected, turn_start_ms, data_folder_ref
            ) VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, 0, 0, 0, ?8, ?9, ?10, ?11, ?11, 0, ?5, 1);",
            params![
                self.agent,
                self.session_id,
                self.turn_id,
                self.model,
                self.block_start_utc,
                self.input,
                self.output,
                self.duration_ms,
                self.active_ms,
                self.prompt_line,
                self.project_root,
            ],
        )
        .expect("insert aggregate");
    }
}

struct Fixture {
    _dir: TempDir,
    conn: Connection,
    now: DateTime<FixedOffset>,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut conn = Connection::open(dir.path().join("index.db")).expect("open db");
    apply_migrations(&mut conn).expect("migrations");
    let tz = FixedOffset::east_opt(7 * 3600).unwrap();
    let now = tz
        .with_ymd_and_hms(2026, 11, 25, 14, 0, 0)
        .single()
        .unwrap();
    let today = tz
        .with_ymd_and_hms(2026, 11, 25, 0, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();
    let b1 = today + HOUR_MS;
    let b2 = today + 2 * HOUR_MS;

    AggRow::new("s1", "s1:t1", OPUS, b1)
        .tokens(1_000, 100)
        .time(600_000, 120_000)
        .prompt(Some("Sửa lỗi đăng nhập"))
        .insert(&conn);
    AggRow::new("s1", "s1:t1", SONNET, b1 + BLOCK_MS)
        .tokens(2_000, 200)
        .time(300_000, 60_000)
        .prompt(Some("Sửa lỗi đăng nhập"))
        .insert(&conn);
    AggRow::new("s1", "s1:t2", OPUS, b2)
        .tokens(5_000, 500)
        .time(300_000, 100_000)
        .prompt(Some("refactor parser"))
        .insert(&conn);
    AggRow::new("s1", "s1:background:0", HAIKU, b2)
        .tokens(700, 70)
        .time(0, 0)
        .prompt(None)
        .insert(&conn);
    AggRow::new("s2", "s2:t1", CODEX, b1)
        .agent("Codex CLI")
        .tokens(3_000, 300)
        .time(200_000, 150_000)
        .prompt(Some("codex task"))
        .project("/work/beta")
        .insert(&conn);
    AggRow::new("ctl", "ctl:t1", SONNET, b1 + BLOCK_MS)
        .tokens(2_000, 200)
        .time(300_000, 60_000)
        .prompt(Some("control turn"))
        .project("/work/gamma")
        .insert(&conn);
    AggRow::new("old", "old:t1", SONNET, today - 3 * DAY_MS + HOUR_MS)
        .tokens(400, 40)
        .prompt(Some("sửa test cũ"))
        .insert(&conn);

    Fixture {
        _dir: dir,
        conn,
        now,
    }
}

fn filter_of(picks: &[(FilterGroup, &str)]) -> Filter {
    let mut filter = Filter::default();
    for (group, value) in picks {
        filter.toggle(*group, value);
    }
    filter
}

fn heavy(
    fx: &Fixture,
    tab: HeavyTab,
    period: PeriodSelection,
    filter: Filter,
    search: Option<&str>,
) -> HeavySnapshot {
    let query = HeavyQuery {
        tab,
        period,
        sort: HeavySort::Cost,
        limit: 50,
        filter,
        search: search.and_then(PromptSearch::new),
    };
    query_heavy_snapshot(&fx.conn, PriceTable::embedded(), &query, fx.now).expect("heavy")
}

fn today_heavy(fx: &Fixture, tab: HeavyTab, filter: Filter) -> HeavySnapshot {
    heavy(fx, tab, PeriodSelection::Today, filter, None)
}

fn ids(snapshot: &HeavySnapshot) -> Vec<&str> {
    let mut ids: Vec<&str> = snapshot.rows.iter().map(|r| r.id.as_str()).collect();
    ids.sort_unstable();
    ids
}

fn row<'a>(snapshot: &'a HeavySnapshot, id: &str) -> &'a HeavyRow {
    snapshot
        .rows
        .iter()
        .find(|r| r.id == id)
        .unwrap_or_else(|| panic!("row {id} missing"))
}

fn known(cost: &lumeter::price::CostSummary) -> f64 {
    cost.known_amount().expect("known cost")
}

#[test]
fn agent_filter_keeps_only_that_agent() {
    let fx = fixture();
    let filter = filter_of(&[(FilterGroup::Agent, "Codex CLI")]);

    let sessions = today_heavy(&fx, HeavyTab::Sessions, filter.clone());
    assert_eq!(ids(&sessions), ["s2"]);

    let history = query_history_snapshot(
        &fx.conn,
        PriceTable::embedded(),
        &PeriodSelection::Today,
        &filter,
        fx.now,
    )
    .expect("history");
    assert_eq!(history.total_usage.input_tokens, 3_000);
    assert_eq!(history.total_active_duration_ms, 150_000);
}

#[test]
fn project_filter_keeps_only_that_project() {
    let fx = fixture();
    let filter = filter_of(&[(FilterGroup::Project, "/work/gamma")]);

    assert_eq!(
        ids(&today_heavy(&fx, HeavyTab::Sessions, filter.clone())),
        ["ctl"]
    );
    let projects = today_heavy(&fx, HeavyTab::Projects, filter);
    assert_eq!(projects.rows.len(), 1);
    assert_eq!(projects.rows[0].title, "gamma");
}

#[test]
fn filter_groups_combine_with_and() {
    let fx = fixture();
    let filter = filter_of(&[
        (FilterGroup::Agent, "Codex CLI"),
        (FilterGroup::Project, "/work/alpha"),
    ]);
    assert_eq!(today_heavy(&fx, HeavyTab::Sessions, filter).rows.len(), 0);
}

#[test]
fn model_filter_counts_only_selected_usage_and_keeps_whole_duration() {
    let fx = fixture();
    let filter = filter_of(&[(FilterGroup::Model, SONNET)]);

    let turns = today_heavy(&fx, HeavyTab::Turns, filter.clone());
    assert_eq!(ids(&turns), ["ctl:t1", "s1:t1"]);
    let mixed = row(&turns, "s1:t1");
    let control = row(&turns, "ctl:t1");
    assert_eq!(mixed.usage.input_tokens, 2_000);
    assert_eq!(mixed.usage.output_tokens, 200);
    assert!((known(&mixed.cost) - known(&control.cost)).abs() < 1e-9);
    assert_eq!(mixed.duration_ms, 900_000);
    assert_eq!(mixed.active_duration_ms, 180_000);

    let sessions = today_heavy(&fx, HeavyTab::Sessions, filter.clone());
    let s1 = row(&sessions, "s1");
    assert_eq!(s1.usage.input_tokens, 2_000);
    assert_eq!(s1.duration_ms, 900_000);
    assert_eq!(s1.active_duration_ms, 180_000);

    let history = query_history_snapshot(
        &fx.conn,
        PriceTable::embedded(),
        &PeriodSelection::Today,
        &filter,
        fx.now,
    )
    .expect("history");
    assert_eq!(history.total_usage.input_tokens, 4_000);
    assert_eq!(history.total_active_duration_ms, 240_000);
    assert!((known(&history.total_cost) - 2.0 * known(&control.cost)).abs() < 1e-9);
}

#[test]
fn model_filter_unselected_whole_turn_is_hidden() {
    let fx = fixture();
    let filter = filter_of(&[(FilterGroup::Model, CODEX)]);
    assert_eq!(
        ids(&today_heavy(&fx, HeavyTab::Turns, filter.clone())),
        ["s2:t1"]
    );
    assert_eq!(ids(&today_heavy(&fx, HeavyTab::Sessions, filter)), ["s2"]);
}

#[test]
fn background_usage_counts_only_when_its_model_is_selected() {
    let fx = fixture();

    let sonnet = today_heavy(
        &fx,
        HeavyTab::Sessions,
        filter_of(&[(FilterGroup::Model, SONNET)]),
    );
    assert_eq!(row(&sonnet, "s1").usage.input_tokens, 2_000);

    let haiku = filter_of(&[(FilterGroup::Model, HAIKU)]);
    let sessions = today_heavy(&fx, HeavyTab::Sessions, haiku.clone());
    assert_eq!(ids(&sessions), ["s1"]);
    assert_eq!(row(&sessions, "s1").usage.input_tokens, 700);
    assert_eq!(
        today_heavy(&fx, HeavyTab::Turns, haiku.clone()).rows.len(),
        0
    );

    let detail = query_detail_snapshot(
        &fx.conn,
        PriceTable::embedded(),
        &DetailQuery {
            target: DetailTarget::Session {
                session_id: "s1".to_string(),
            },
            period: Some(PeriodSelection::Today),
            filter: haiku,
        },
        &[],
        &MockPidChecker::new(),
        &fx.now,
    )
    .expect("detail")
    .expect("session detail");
    let DetailSnapshot::Session(session) = detail else {
        panic!("expected Session detail");
    };
    assert_eq!(session.turns.len(), 0);
    assert_eq!(
        session
            .background
            .expect("background row")
            .usage
            .input_tokens,
        700
    );
    assert_eq!(session.summary.usage.input_tokens, 700);
}

#[test]
fn turn_detail_lists_only_selected_models_and_matches_its_row() {
    let fx = fixture();
    let filter = filter_of(&[(FilterGroup::Model, SONNET)]);
    let turns = today_heavy(&fx, HeavyTab::Turns, filter.clone());
    let turn_row = row(&turns, "s1:t1");

    let detail = query_detail_snapshot(
        &fx.conn,
        PriceTable::embedded(),
        &DetailQuery {
            target: DetailTarget::Turn {
                session_id: "s1".to_string(),
                turn_id: "s1:t1".to_string(),
            },
            period: Some(PeriodSelection::Today),
            filter,
        },
        &[],
        &MockPidChecker::new(),
        &fx.now,
    )
    .expect("detail")
    .expect("turn detail");
    let DetailSnapshot::Turn(turn) = detail else {
        panic!("expected Turn detail");
    };
    let models: Vec<&str> = turn.main_models.iter().map(|m| m.model.as_str()).collect();
    assert_eq!(models, [SONNET]);
    assert_eq!(turn.summary.usage, turn_row.usage);
    assert!((known(&turn.summary.cost) - known(&turn_row.cost)).abs() < 1e-9);
    assert_eq!(turn.summary.duration_ms, turn_row.duration_ms);
}

#[test]
fn search_matches_unicode_case_inside_period_and_filter() {
    let fx = fixture();

    let today = heavy(
        &fx,
        HeavyTab::Sessions,
        PeriodSelection::Today,
        Filter::default(),
        Some("SỬA LỖI"),
    );
    assert_eq!(today.tab, HeavyTab::Turns);
    assert_eq!(today.search.as_deref(), Some("SỬA LỖI"));
    assert_eq!(ids(&today), ["s1:t1"]);

    let week = heavy(
        &fx,
        HeavyTab::Turns,
        PeriodSelection::Last7Days,
        Filter::default(),
        Some("sửa"),
    );
    assert_eq!(ids(&week), ["old:t1", "s1:t1"]);
    assert_eq!(week.total_count, 2);

    let codex_only = heavy(
        &fx,
        HeavyTab::Turns,
        PeriodSelection::Last7Days,
        filter_of(&[(FilterGroup::Agent, "Codex CLI")]),
        Some("sửa"),
    );
    assert_eq!(codex_only.rows.len(), 0);

    let no_diacritics = heavy(
        &fx,
        HeavyTab::Turns,
        PeriodSelection::Last7Days,
        Filter::default(),
        Some("sua"),
    );
    assert_eq!(no_diacritics.rows.len(), 0);
}

#[test]
fn blank_search_is_no_search() {
    assert!(PromptSearch::new("   ").is_none());
    assert_eq!(PromptSearch::new("  parser ").unwrap().text(), "parser");
}

#[test]
fn choices_come_from_the_period_and_keep_selected_values() {
    let fx = fixture();
    let filter = filter_of(&[
        (FilterGroup::Project, "/work/zeta"),
        (FilterGroup::Model, "retired-model"),
    ]);
    let snapshot = today_heavy(&fx, HeavyTab::Sessions, filter);
    let choices = &snapshot.choices;

    assert_eq!(choices.agents, ["Claude Code", "Codex CLI"]);
    assert_eq!(
        choices.models,
        [HAIKU, OPUS, SONNET, CODEX, "retired-model"]
    );
    let projects: Vec<(&str, &str)> = choices
        .projects
        .iter()
        .map(|p| (p.key.as_str(), p.name.as_str()))
        .collect();
    assert_eq!(
        projects,
        [
            ("/work/alpha", "alpha"),
            ("/work/beta", "beta"),
            ("/work/gamma", "gamma"),
            ("/work/zeta", "zeta"),
        ]
    );
    assert_eq!(snapshot.rows.len(), 0);
}

#[test]
fn search_reads_only_the_first_prompt_line_of_a_turn() {
    let fx = fixture();
    let late = fx.now.timestamp_millis() - HOUR_MS;
    AggRow::new("s9", "s9:t1", OPUS, late - 2 * BLOCK_MS)
        .prompt(Some("first ask about caching"))
        .insert(&fx.conn);
    AggRow::new("s9", "s9:t1", OPUS, late - BLOCK_MS)
        .prompt(Some("Another message arrived"))
        .insert(&fx.conn);

    let first = heavy(
        &fx,
        HeavyTab::Turns,
        PeriodSelection::Today,
        Filter::default(),
        Some("caching"),
    );
    assert_eq!(ids(&first), ["s9:t1"]);
    assert_eq!(first.rows[0].subtitle, "first ask about caching");

    let later = heavy(
        &fx,
        HeavyTab::Turns,
        PeriodSelection::Today,
        Filter::default(),
        Some("another"),
    );
    assert_eq!(later.rows.len(), 0);
}
