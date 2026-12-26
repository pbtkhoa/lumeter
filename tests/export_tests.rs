use chrono::{DateTime, FixedOffset, TimeZone};
use lumeter::index::migration::apply_migrations;
use lumeter::price::PriceTable;
use lumeter::query::{
    EXPORT_SCHEMA_VERSION, ExportKind, ExportRequest, Filter, FilterGroup, HeavyQuery, HeavySort,
    HeavyTab, PeriodSelection, ProjectLabels, PromptSearch, render_export, write_export,
};
use rusqlite::{Connection, params};
use serde_json::Value;
use tempfile::{TempDir, tempdir};

const SONNET: &str = "claude-sonnet-5-5";
const HAIKU: &str = "claude-haiku-5-5";
const UNPRICED: &str = "mystery-model";
const SHOP_PROMPT: &str = "fix the cart total, then \"ship\" it";
const SECRETS: [&str; 7] = [
    "cart",
    "linter",
    "release note",
    "shop",
    "tools",
    "notes",
    "/work",
];

struct Slice<'a> {
    session: &'a str,
    turn: &'a str,
    model: &'a str,
    subagent: bool,
    input: u64,
    output: u64,
    duration_ms: u64,
    active_ms: u64,
    prompt: Option<&'a str>,
    root: &'a str,
    at_ms: i64,
}

impl<'a> Slice<'a> {
    fn new(session: &'a str, turn: &'a str, model: &'a str, root: &'a str) -> Self {
        Self {
            session,
            turn,
            model,
            subagent: false,
            input: 0,
            output: 0,
            duration_ms: 0,
            active_ms: 0,
            prompt: None,
            root,
            at_ms: utc_ms(2026, 11, 20, 10),
        }
    }

    fn tokens(mut self, input: u64, output: u64) -> Self {
        self.input = input;
        self.output = output;
        self
    }

    fn durations(mut self, duration_ms: u64, active_ms: u64) -> Self {
        self.duration_ms = duration_ms;
        self.active_ms = active_ms;
        self
    }

    fn prompt(mut self, prompt: &'a str) -> Self {
        self.prompt = Some(prompt);
        self
    }

    fn subagent(mut self) -> Self {
        self.subagent = true;
        self
    }

    fn at(mut self, at_ms: i64) -> Self {
        self.at_ms = at_ms;
        self
    }

    fn insert(self, conn: &Connection) {
        conn.execute(
            "INSERT INTO turn_aggregates (
                agent, session_id, turn_id, model, is_subagent, block_start_utc,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_5m,
                cache_creation_1h, duration_ms, active_duration_ms, prompt_line, cwd,
                project_root, is_protected, turn_start_ms, data_folder_ref
            ) VALUES (
                'Claude Code', ?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, 0, ?8, ?9, ?10, ?11, ?11, 0, ?5,
                1
            );",
            params![
                self.session,
                self.turn,
                self.model,
                i32::from(self.subagent),
                self.at_ms,
                self.input,
                self.output,
                self.duration_ms,
                self.active_ms,
                self.prompt,
                self.root,
            ],
        )
        .expect("insert aggregate");
    }
}

fn utc_ms(year: i32, month: u32, day: u32, hour: u32) -> i64 {
    chrono::Utc
        .with_ymd_and_hms(year, month, day, hour, 0, 0)
        .single()
        .expect("valid time")
        .timestamp_millis()
}

fn now() -> DateTime<FixedOffset> {
    FixedOffset::east_opt(7 * 3600)
        .expect("offset")
        .with_ymd_and_hms(2026, 11, 28, 12, 0, 0)
        .single()
        .expect("fixed now")
}

fn november() -> PeriodSelection {
    PeriodSelection::Custom {
        start_date: "2026-11-01".to_string(),
        end_date: "2026-11-27".to_string(),
    }
}

fn three_projects() -> (TempDir, Connection) {
    let dir = tempdir().expect("temp dir");
    let mut conn = Connection::open(dir.path().join("index.db")).expect("open db");
    apply_migrations(&mut conn).expect("migrations");

    let shop = "/work/shop";
    Slice::new("sess-a", "sess-a:t1", SONNET, shop)
        .tokens(1000, 100)
        .durations(60_000, 45_000)
        .prompt(SHOP_PROMPT)
        .insert(&conn);
    Slice::new("sess-a", "sess-a:t1", HAIKU, shop)
        .tokens(500, 50)
        .durations(60_000, 45_000)
        .prompt(SHOP_PROMPT)
        .subagent()
        .insert(&conn);
    Slice::new("sess-a", "sess-a:background:0", HAIKU, shop)
        .tokens(200, 0)
        .insert(&conn);

    let tools = "/work/tools";
    Slice::new("sess-b", "sess-b:t1", UNPRICED, tools)
        .tokens(3000, 0)
        .durations(30_500, 20_250)
        .prompt("bump the linter")
        .at(utc_ms(2026, 11, 10, 10))
        .insert(&conn);
    Slice::new("sess-b", "sess-b:t1", SONNET, tools)
        .tokens(100, 0)
        .durations(30_500, 20_250)
        .prompt("bump the linter")
        .at(utc_ms(2026, 11, 10, 10))
        .insert(&conn);

    Slice::new("sess-c", "sess-c:t1", SONNET, "/work/notes")
        .tokens(2000, 0)
        .durations(10_000, 10_000)
        .prompt("draft the release note")
        .at(utc_ms(2026, 11, 24, 10))
        .insert(&conn);

    (dir, conn)
}

fn heavy(tab: HeavyTab, sort: HeavySort) -> HeavyQuery {
    HeavyQuery {
        tab,
        period: november(),
        sort,
        limit: 1,
        filter: Filter::default(),
        search: None,
    }
}

fn render(conn: &Connection, kind: &ExportKind, hidden: bool) -> String {
    let labels = hidden.then(|| ProjectLabels::load(conn).expect("labels"));
    render_export(conn, PriceTable::embedded(), kind, labels.as_ref(), now()).expect("export")
}

fn csv_lines(csv: &str) -> Vec<String> {
    let body = csv.strip_prefix('\u{feff}').expect("UTF-8 BOM first");
    assert!(body.ends_with("\r\n"), "CSV rows end with CRLF");
    body.split("\r\n")
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn line_starting<'a>(lines: &'a [String], prefix: &str) -> &'a str {
    lines
        .iter()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("no row starts with {prefix}"))
}

fn json(conn: &Connection, filter: Filter, hidden: bool) -> (String, Value) {
    let text = render(
        conn,
        &ExportKind::PeriodJson {
            period: november(),
            filter,
        },
        hidden,
    );
    let value = serde_json::from_str(&text).expect("valid JSON");
    (text, value)
}

fn project<'a>(export: &'a Value, name: &str) -> &'a Value {
    export["projects"]
        .as_array()
        .expect("projects")
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("no project {name}"))
}

fn assert_no_secrets(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "export leaks {secret:?}");
    }
}

#[test]
fn heavy_csv_writes_every_matching_row_past_the_page_limit() {
    let (_dir, conn) = three_projects();
    let csv = render(
        &conn,
        &ExportKind::HeavyCsv(heavy(HeavyTab::Sessions, HeavySort::Cost)),
        false,
    );
    let lines = csv_lines(&csv);
    assert_eq!(
        lines[0],
        "Project,Prompt line,Agent,Cost (USD),Cost is lower bound,Unpriced models,\
         Usage (tokens),Active Duration (s),Duration (s)"
    );
    assert_eq!(lines.len(), 4, "header plus all three Sessions");
    let shop = line_starting(&lines, "shop,");
    assert!(
        shop.starts_with("shop,\"fix the cart total, then \"\"ship\"\" it\",Claude Code,"),
        "{shop}"
    );
    assert!(shop.ends_with(",false,,1850,45,60"), "{shop}");
}

#[test]
fn heavy_csv_cost_cells_flag_partly_priced_rows() {
    let (_dir, conn) = three_projects();
    let csv = render(
        &conn,
        &ExportKind::HeavyCsv(heavy(HeavyTab::Sessions, HeavySort::Cost)),
        false,
    );
    let lines = csv_lines(&csv);
    let tools: Vec<&str> = line_starting(&lines, "tools,").split(',').collect();
    let cost: f64 = tools[3].parse().expect("raw USD number");
    assert!(cost > 0.0);
    assert!(!tools[3].starts_with('$') && !tools[3].contains('≥'));
    assert_eq!(tools[4], "true");
    assert_eq!(tools[5], "mystery-model: 3000");
    assert_eq!(&tools[6..], ["3100", "20.25", "30.5"]);
}

#[test]
fn heavy_csv_usage_column_follows_the_sorted_token_type() {
    let (_dir, conn) = three_projects();
    let csv = render(
        &conn,
        &ExportKind::HeavyCsv(heavy(HeavyTab::Sessions, HeavySort::UsageOutput)),
        false,
    );
    let lines = csv_lines(&csv);
    assert!(lines[0].contains(",Output (tokens),"), "{}", lines[0]);
    assert!(lines[1].starts_with("shop,"), "sorted by output first");
    assert!(line_starting(&lines, "shop,").ends_with(",150,45,60"));
}

#[test]
fn heavy_csv_projects_and_turns_tabs_keep_their_own_columns() {
    let (_dir, conn) = three_projects();
    let projects = csv_lines(&render(
        &conn,
        &ExportKind::HeavyCsv(heavy(HeavyTab::Projects, HeavySort::Cost)),
        false,
    ));
    assert!(projects[0].starts_with("Project,Sessions,Turns,Agent,"));
    assert!(line_starting(&projects, "shop,").starts_with("shop,1,1,Claude Code,"));

    let mut search = heavy(HeavyTab::Sessions, HeavySort::Cost);
    search.search = PromptSearch::new("linter");
    let turns = csv_lines(&render(&conn, &ExportKind::HeavyCsv(search), false));
    assert!(turns[0].starts_with("Started,Project,Prompt line,Agent,"));
    assert_eq!(turns.len(), 2, "search narrows the table to one Turn");
    assert!(
        turns[1].starts_with("2026-11-10T17:00:00+07:00,tools,bump the linter,"),
        "{}",
        turns[1]
    );
}

#[test]
fn heavy_csv_with_hide_writes_no_prompt_text_or_project_name() {
    let (_dir, conn) = three_projects();
    for tab in [HeavyTab::Projects, HeavyTab::Sessions, HeavyTab::Turns] {
        let csv = render(
            &conn,
            &ExportKind::HeavyCsv(heavy(tab, HeavySort::Cost)),
            true,
        );
        assert_no_secrets(&csv);
        assert!(csv.contains("Project A"), "{csv}");
        if tab != HeavyTab::Projects {
            assert_eq!(csv.matches("Prompt hidden").count(), 3, "{csv}");
        }
    }
}

#[test]
fn history_csv_has_one_row_per_agent_and_no_total_row() {
    let (_dir, conn) = three_projects();
    let csv = render(
        &conn,
        &ExportKind::HistoryCsv {
            period: november(),
            filter: Filter::default(),
        },
        true,
    );
    let lines = csv_lines(&csv);
    assert_eq!(
        lines[0],
        "Agent,Cost (USD),Cost is lower bound,Unpriced models,Usage (tokens),\
         Active Duration (s),Sessions"
    );
    assert_eq!(lines.len(), 4);
    let claude: Vec<&str> = line_starting(&lines, "Claude Code,").split(',').collect();
    assert_eq!(claude[2], "true");
    assert_eq!(claude[3], "mystery-model: 3000");
    assert_eq!(&claude[4..], ["6950", "75.25", "3"]);
    assert_eq!(
        line_starting(&lines, "Codex CLI,"),
        "Codex CLI,0,false,,0,0,0"
    );
}

#[test]
fn period_json_nests_project_session_turn_model_with_totals() {
    let (_dir, conn) = three_projects();
    let (_, export) = json(&conn, Filter::default(), false);

    assert_eq!(export["schema"], EXPORT_SCHEMA_VERSION);
    assert_eq!(export["hidden"], false);
    assert_eq!(export["period"]["start"], "2026-11-01T00:00:00+07:00");
    assert_eq!(export["period"]["end"], "2026-11-28T00:00:00+07:00");
    assert_eq!(export["period"]["timezone"], "+07:00");
    assert_eq!(export["cost_is_lower_bound"], true);
    assert_eq!(export["usage"]["input"], 6800);

    let shop = project(&export, "shop");
    assert_eq!(shop["path"], "/work/shop");
    assert_eq!(shop["usage"]["input"], 1700);
    let session = &shop["sessions"][0];
    assert_eq!(session["id"], "sess-a");
    assert_eq!(session["agent"], "Claude Code");
    assert_eq!(session["background"]["usage"]["input"], 200);
    assert_eq!(session["turns"].as_array().expect("turns").len(), 1);

    let turn = &session["turns"][0];
    assert_eq!(turn["prompt_line"], SHOP_PROMPT);
    assert_eq!(turn["usage"]["input"], 1500);
    assert_eq!(turn["duration_seconds"], 60.0);
    assert_eq!(turn["active_duration_seconds"], 45.0);
    let models: Vec<(&str, &str, u64)> = turn["models"]
        .as_array()
        .expect("models")
        .iter()
        .map(|m| {
            (
                m["model"].as_str().expect("model"),
                m["role"].as_str().expect("role"),
                m["usage"]["input"].as_u64().expect("input"),
            )
        })
        .collect();
    assert_eq!(models, [(SONNET, "main", 1000), (HAIKU, "subagent", 500)]);

    let parts: f64 = export["projects"]
        .as_array()
        .expect("projects")
        .iter()
        .map(|p| p["cost_usd"].as_f64().expect("cost"))
        .sum();
    let total = export["cost_usd"].as_f64().expect("total cost");
    assert!((parts - total).abs() < 1e-9, "{parts} vs {total}");

    let tools = project(&export, "tools");
    assert_eq!(tools["cost_is_lower_bound"], true);
    assert_eq!(tools["unpriced_models"][0]["model"], UNPRICED);
    assert_eq!(tools["unpriced_models"][0]["tokens"], 3000);
}

#[test]
fn period_json_with_hide_writes_labels_and_no_prompts_or_paths() {
    let (_dir, conn) = three_projects();
    let mut filter = Filter::default();
    filter.toggle(FilterGroup::Project, "/work/shop");
    filter.toggle(FilterGroup::Project, "/work/notes");
    let (text, export) = json(&conn, filter, true);

    assert_no_secrets(&text);
    assert_eq!(export["hidden"], true);
    let projects = export["projects"].as_array().expect("projects");
    assert_eq!(projects.len(), 2);
    for project in projects {
        assert!(project.get("path").is_none());
        assert!(
            project["name"]
                .as_str()
                .is_some_and(|n| n.starts_with("Project "))
        );
        for session in project["sessions"].as_array().expect("sessions") {
            for turn in session["turns"].as_array().expect("turns") {
                assert!(turn["prompt_line"].is_null());
            }
        }
    }
    let filter_labels: Vec<&str> = export["filter"]["projects"]
        .as_array()
        .expect("filter projects")
        .iter()
        .map(|p| p.as_str().expect("label"))
        .collect();
    assert!(filter_labels.iter().all(|l| l.starts_with("Project ")));
}

#[test]
fn period_json_ignores_heavy_search_and_follows_the_model_filter() {
    let (_dir, conn) = three_projects();
    let mut filter = Filter::default();
    filter.toggle(FilterGroup::Model, HAIKU);
    let (_, export) = json(&conn, filter, false);

    assert_eq!(export["filter"]["models"][0], HAIKU);
    let projects = export["projects"].as_array().expect("projects");
    assert_eq!(projects.len(), 1);
    let turn = &projects[0]["sessions"][0]["turns"][0];
    assert_eq!(turn["usage"]["input"], 500);
    assert_eq!(turn["models"].as_array().expect("models").len(), 1);
    assert_eq!(turn["models"][0]["role"], "subagent");
}

#[test]
fn file_names_carry_the_page_and_the_period_dates() {
    let custom = ExportKind::HeavyCsv(heavy(HeavyTab::Sessions, HeavySort::Cost));
    assert_eq!(
        custom.file_name(&now()),
        "lumeter-heavy-sessions-2026-11-01-to-2026-11-27.csv"
    );
    let today = ExportKind::HistoryCsv {
        period: PeriodSelection::Today,
        filter: Filter::default(),
    };
    assert_eq!(today.file_name(&now()), "lumeter-history-2026-11-28.csv");
    let week = ExportKind::PeriodJson {
        period: PeriodSelection::Last7Days,
        filter: Filter::default(),
    };
    assert_eq!(
        week.file_name(&now()),
        "lumeter-2026-11-22-to-2026-11-28.json"
    );
}

#[test]
fn write_export_saves_the_file_and_reports_a_failure() {
    let (dir, conn) = three_projects();
    let kind = ExportKind::PeriodJson {
        period: november(),
        filter: Filter::default(),
    };
    let saved = write_export(
        &conn,
        PriceTable::embedded(),
        &ExportRequest {
            kind: kind.clone(),
            path: dir.path().join("out.json"),
        },
        None,
        now(),
    );
    assert_eq!(saved.error, None);
    let written = std::fs::read_to_string(dir.path().join("out.json")).expect("file");
    assert!(written.contains("\"schema\": 1"));

    let failed = write_export(
        &conn,
        PriceTable::embedded(),
        &ExportRequest {
            kind,
            path: dir.path().join("missing").join("out.json"),
        },
        None,
        now(),
    );
    assert!(failed.error.is_some());
}
