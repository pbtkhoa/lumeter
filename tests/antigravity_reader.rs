use std::fs::{OpenOptions, create_dir_all};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use lumeter::index::Index;
use lumeter::ingest::ingest_folders_with_fs;
use lumeter::price::{CostSummary, PriceTable};
use lumeter::project::OsFileSystem;
use lumeter::query::{
    Filter, HeavyQuery, HeavySort, HeavyTab, PeriodSelection, query_heavy_snapshot,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

const CHUNK: u64 = 16 * 1024 * 1024;
const MAIN: &str = "a1000000-0000-4000-8000-000000000001";
const CHILD: &str = "a1000000-0000-4000-8000-000000000002";
const HELPER: &str = "a1000000-0000-4000-8000-000000000003";
const ORPHAN: &str = "a1000000-0000-4000-8000-000000000004";
const OTHER: &str = "a1000000-0000-4000-8000-000000000005";
const FLASH: &str = "gemini-3.8-flash-high";
const OPUS: &str = "claude-opus-4-6-thinking";
const BASE_MS: i64 = 1_795_168_800_000;

fn ms(minute: u32, second: u32) -> i64 {
    BASE_MS + i64::from(minute * 60 + second) * 1000
}

fn stamp(minute: u32, second: u32) -> String {
    let total = minute * 60 + second;
    format!(
        "2026-11-20T{:02}:{:02}:{:02}Z",
        10 + total / 3600,
        (total / 60) % 60,
        total % 60
    )
}

struct Transcript {
    id: String,
    lines: Vec<String>,
    step: u64,
    minute: u32,
    second: u32,
}

impl Transcript {
    fn new(id: &str) -> Self {
        Self {
            id: id.to_string(),
            lines: Vec::new(),
            step: 0,
            minute: 0,
            second: 0,
        }
    }

    fn at(mut self, minute: u32, second: u32) -> Self {
        self.minute = minute;
        self.second = second;
        self
    }

    fn line(mut self, mut value: Value, same_step: bool) -> Self {
        let step = if same_step {
            self.step.saturating_sub(1)
        } else {
            self.step
        };
        value["step_index"] = json!(step);
        value["created_at"] = json!(stamp(self.minute, self.second));
        self.lines.push(value.to_string());
        if !same_step {
            self.step += 1;
        }
        self.second += 1;
        self
    }

    fn prompt(self, text: &str) -> Self {
        let content = format!(
            "<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnow\n</ADDITIONAL_METADATA>"
        );
        self.line(
            json!({"type": "USER_INPUT", "source": "USER_EXPLICIT", "status": "DONE", "content": content}),
            false,
        )
    }

    fn model_call(model: Option<&str>, tokens: [u64; 3], tools: bool) -> Value {
        let mut value = json!({
            "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE",
            "input_tokens": tokens[0], "output_tokens": tokens[1], "cache_read_tokens": tokens[2],
            "tool_calls": if tools { json!([{"name": "view_file", "args": {}}]) } else { json!([]) },
        });
        if let Some(model) = model {
            value["model"] = json!(model);
        }
        value
    }

    fn call(self, model: Option<&str>, tokens: [u64; 3]) -> Self {
        self.line(Self::model_call(model, tokens, true), false)
    }

    fn parallel_call(self, model: Option<&str>, tokens: [u64; 3]) -> Self {
        self.line(Self::model_call(model, tokens, true), true)
    }

    fn answer(self, model: Option<&str>, tokens: [u64; 3]) -> Self {
        self.line(Self::model_call(model, tokens, false), false)
    }

    fn tool(self) -> Self {
        self.line(
            json!({"type": "GENERIC", "source": "SYSTEM", "status": "DONE", "content": "ok"}),
            false,
        )
    }

    fn checkpoint(self, tokens: [u64; 3]) -> Self {
        self.line(
            json!({"type": "CHECKPOINT", "source": "SYSTEM", "status": "DONE", "content": "summary",
                   "input_tokens": tokens[0], "output_tokens": tokens[1], "cache_read_tokens": tokens[2]}),
            false,
        )
    }

    fn raw(mut self, line: &str) -> Self {
        self.lines.push(line.to_string());
        self
    }

    fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        text.push('\n');
        text
    }

    fn path_in(&self, app: &Path) -> PathBuf {
        app.join("brain")
            .join(&self.id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl")
    }

    fn write(&self, app: &Path) -> PathBuf {
        let path = self.path_in(app);
        create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, self.text()).unwrap();
        path
    }
}

fn append(path: &Path, more: &Transcript) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(more.text().as_bytes())
        .unwrap();
}

struct FakeHome {
    temp: TempDir,
}

impl FakeHome {
    fn new() -> Self {
        let home = Self {
            temp: tempfile::tempdir().unwrap(),
        };
        create_dir_all(home.cli().join("brain")).unwrap();
        create_dir_all(home.app().join("brain")).unwrap();
        home
    }

    fn gemini(&self) -> PathBuf {
        self.temp.path().join(".gemini")
    }

    fn cli(&self) -> PathBuf {
        self.gemini().join("antigravity-cli")
    }

    fn app(&self) -> PathBuf {
        self.gemini().join("antigravity")
    }

    fn version(&self, version: &str) {
        let bin = self.gemini().join("bin");
        create_dir_all(&bin).unwrap();
        std::fs::write(
            bin.join("agy.version.json"),
            json!({"schemaVersion": "1", "version": version}).to_string(),
        )
        .unwrap();
    }

    fn index(&self) -> Index {
        Index::open(&self.temp.path().join("lumeter").join("index.db")).unwrap()
    }

    fn rescan(&self, index: &mut Index, chunk: u64) {
        ingest_folders_with_fs(index, &[self.gemini()], &OsFileSystem, chunk).unwrap();
    }

    fn scan(&self) -> Index {
        let mut index = self.index();
        self.rescan(&mut index, CHUNK);
        index
    }
}

fn write_summaries(app: &Path, rows: &[(&str, Option<&str>, Option<&str>)]) {
    let conn = Connection::open(app.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=DELETE;
         CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY,
            title TEXT, workspace_uris TEXT, parent_conversation_id TEXT, nesting_depth INTEGER);",
    )
    .unwrap();
    for (id, workspace, parent) in rows {
        let uris = workspace.map_or_else(
            || "[]".to_string(),
            |w| json!([format!("file://{w}")]).to_string(),
        );
        conn.execute(
            "INSERT OR REPLACE INTO conversation_summaries VALUES (?1, 'title', ?2, ?3, ?4);",
            rusqlite::params![id, uris, parent.unwrap_or(""), i32::from(parent.is_some())],
        )
        .unwrap();
    }
}

fn write_spawned(app: &Path, parent: &str, child: &str) {
    let folder = app
        .join("brain")
        .join(parent)
        .join(".system_generated")
        .join("subagents");
    create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join(format!("{child}.json")),
        json!({"conversationId": child, "spawnStepIndex": 2}).to_string(),
    )
    .unwrap();
}

fn rows(conn: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn.prepare(sql).unwrap();
    let columns = stmt.column_count();
    stmt.query_map([], |r| {
        let mut cells = Vec::with_capacity(columns);
        for i in 0..columns {
            let cell: rusqlite::types::Value = r.get(i)?;
            cells.push(match cell {
                rusqlite::types::Value::Null => "-".to_string(),
                rusqlite::types::Value::Integer(n) => n.to_string(),
                rusqlite::types::Value::Real(f) => f.to_string(),
                rusqlite::types::Value::Text(t) => t,
                rusqlite::types::Value::Blob(_) => "blob".to_string(),
            });
        }
        Ok(cells.join("|"))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn turns(index: &Index) -> Vec<String> {
    rows(
        index.conn(),
        "SELECT agent, session_id, turn_id, model, is_subagent, SUM(input_tokens), SUM(output_tokens),
                SUM(cache_read_tokens), SUM(cache_creation_5m), COALESCE(MAX(prompt_line), '-')
         FROM turn_aggregates GROUP BY session_id, turn_id, model, is_subagent
         ORDER BY session_id, turn_id, model, is_subagent;",
    )
}

fn turn_of(session: &str, step: u64, minute: u32, second: u32) -> String {
    format!("{session}:{step}@{}", ms(minute, second))
}

fn totals(index: &Index) -> String {
    rows(
        index.conn(),
        "SELECT COUNT(*), SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens)
         FROM request_journal;",
    )
    .remove(0)
}

fn session_costs(index: &Index) -> Vec<(String, CostSummary)> {
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-20T12:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Local);
    let heavy = query_heavy_snapshot(
        index.conn(),
        PriceTable::embedded(),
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
    let mut costs: Vec<(String, CostSummary)> = heavy
        .rows
        .into_iter()
        .map(|row| (row.id, row.cost))
        .collect();
    costs.sort_by(|a, b| a.0.cmp(&b.0));
    costs
}

#[test]
fn a_turn_counts_its_model_calls_and_the_prompt_comes_from_the_request() {
    let home = FakeHome::new();
    write_summaries(&home.app(), &[(MAIN, Some("/work/demo"), None)]);
    Transcript::new(MAIN)
        .prompt("Fix the login bug\nwith more detail")
        .call(Some(FLASH), [100, 10, 1_000])
        .tool()
        .answer(Some(FLASH), [50, 5, 2_000])
        .write(&home.cli());
    let index = home.scan();

    let turn = turn_of(MAIN, 0, 0, 0);
    assert_eq!(
        turns(&index),
        [format!(
            "Antigravity|{MAIN}|{turn}|{FLASH}|0|150|15|3000|0|Fix the login bug"
        )]
    );
    assert_eq!(
        rows(
            index.conn(),
            "SELECT DISTINCT cwd, project_root FROM turn_aggregates;"
        ),
        ["/work/demo|/work/demo"]
    );
    let flash_cost = (150.0 * 0.75 + 15.0 * 3.75 + 3_000.0 * 0.075) / 1_000_000.0;
    let costs = session_costs(&index);
    assert_eq!(costs.len(), 1);
    match costs[0].1 {
        CostSummary::Known(cost) => assert!((cost - flash_cost).abs() < 1e-12),
        ref other => panic!("expected an exact Cost, got {other:?}"),
    }
}

#[test]
fn parallel_calls_under_one_step_both_count_and_a_copy_counts_once() {
    let home = FakeHome::new();
    let transcript = Transcript::new(MAIN)
        .prompt("go")
        .call(Some(FLASH), [100, 10, 0])
        .parallel_call(Some(FLASH), [7_000, 70, 0])
        .answer(Some(FLASH), [1, 1, 0]);
    transcript.write(&home.cli());
    let mut index = home.scan();
    assert_eq!(totals(&index), "3|7101|81|0");

    transcript.write(&home.app());
    home.rescan(&mut index, CHUNK);
    assert_eq!(totals(&index), "3|7101|81|0");
    assert_eq!(
        rows(
            index.conn(),
            "SELECT SUM(input_tokens) FROM turn_aggregates;"
        ),
        ["7101"]
    );
}

#[test]
fn claude_rows_are_a_lower_bound_and_calls_without_a_model_are_unknown() {
    let home = FakeHome::new();
    Transcript::new(MAIN)
        .prompt("claude work")
        .call(Some(OPUS), [100, 10, 1_000])
        .answer(Some(FLASH), [10, 1, 0])
        .write(&home.app());
    Transcript::new(OTHER)
        .prompt("gemini work")
        .answer(Some("gemini-4-hydrogen-medium"), [100, 10, 1_000])
        .write(&home.app());
    Transcript::new(HELPER)
        .prompt("old build")
        .call(None, [100, 10, 0])
        .checkpoint([5, 2, 250_000])
        .answer(Some("MODEL_PLACEHOLDER_M318"), [1, 1, 0])
        .write(&home.app());
    let index = home.scan();

    let costs = session_costs(&index);
    assert_eq!(costs.len(), 3);
    assert!(matches!(costs[0], (ref id, CostSummary::Partial(_)) if id == MAIN));
    assert!(matches!(costs[1], (ref id, CostSummary::Unknown) if id == HELPER));
    let hydrogen = (100.0 * 1.5 + 10.0 * 7.5 + 1_000.0 * 0.075) / 1_000_000.0;
    match &costs[2] {
        (id, CostSummary::Known(cost)) if id == OTHER => {
            assert!((cost - hydrogen).abs() < 1e-12);
        }
        other => panic!("expected Gemini to be exact, got {other:?}"),
    }

    let checkpoint_turn = turn_of(HELPER, 0, 0, 0);
    assert!(turns(&index).contains(&format!(
        "Antigravity|{HELPER}|{checkpoint_turn}|unknown|0|105|12|250000|0|old build"
    )));
}

#[test]
fn a_subagent_joins_the_parent_turn_open_when_it_started() {
    let home = FakeHome::new();
    let cli = home.cli();
    write_summaries(
        &home.app(),
        &[
            (MAIN, Some("/work/demo"), None),
            (CHILD, Some("/work/demo"), Some(MAIN)),
            (ORPHAN, Some("/work/demo"), Some("gone-parent")),
        ],
    );
    Transcript::new(MAIN)
        .prompt("first")
        .answer(Some(FLASH), [10, 1, 0])
        .at(5, 0)
        .prompt("second")
        .call(Some(FLASH), [20, 2, 0])
        .answer(Some(FLASH), [20, 2, 0])
        .write(&cli);
    Transcript::new(CHILD)
        .at(5, 30)
        .answer(Some(FLASH), [300, 30, 0])
        .write(&cli);
    write_spawned(&cli, MAIN, HELPER);
    Transcript::new(HELPER)
        .at(0, 30)
        .answer(Some(FLASH), [4_000, 400, 0])
        .write(&cli);
    Transcript::new(ORPHAN)
        .answer(Some(FLASH), [9, 9, 0])
        .write(&cli);
    let index = home.scan();

    let first = turn_of(MAIN, 0, 0, 0);
    let second = turn_of(MAIN, 2, 5, 0);
    assert_eq!(
        turns(&index),
        [
            format!("Antigravity|{MAIN}|{first}|{FLASH}|0|10|1|0|0|first"),
            format!("Antigravity|{MAIN}|{first}|{FLASH}|1|4000|400|0|0|first"),
            format!("Antigravity|{MAIN}|{second}|{FLASH}|0|40|4|0|0|second"),
            format!("Antigravity|{MAIN}|{second}|{FLASH}|1|300|30|0|0|second"),
            format!("Antigravity|{ORPHAN}|{ORPHAN}:background:{ORPHAN}|{FLASH}|0|9|9|0|0|-"),
        ]
    );
}

#[test]
fn the_project_comes_from_either_folders_table_and_waits_for_a_late_row() {
    let home = FakeHome::new();
    write_summaries(&home.cli(), &[(OTHER, Some("/work/other"), None)]);
    write_summaries(&home.app(), &[(MAIN, Some("/work/demo"), None)]);
    Transcript::new(MAIN)
        .prompt("cli conversation")
        .answer(Some(FLASH), [10, 1, 0])
        .write(&home.cli());
    let late = Transcript::new(HELPER)
        .prompt("brand new")
        .call(Some(FLASH), [10, 1, 0]);
    let late_path = late.write(&home.app());
    let mut index = home.scan();
    let projects = |index: &Index| {
        rows(
            index.conn(),
            "SELECT session_id, COALESCE(MAX(project_root), '-') FROM turn_aggregates
             GROUP BY session_id ORDER BY session_id;",
        )
    };
    assert_eq!(
        projects(&index),
        [format!("{MAIN}|/work/demo"), format!("{HELPER}|-")]
    );

    write_summaries(&home.app(), &[(HELPER, Some("/work/late"), None)]);
    append(
        &late_path,
        &Transcript::new(HELPER)
            .at(1, 0)
            .answer(Some(FLASH), [1, 1, 0]),
    );
    home.rescan(&mut index, CHUNK);
    assert_eq!(
        projects(&index),
        [format!("{MAIN}|/work/demo"), format!("{HELPER}|/work/late")]
    );
}

#[test]
fn a_shorter_or_replaced_file_is_read_again_and_numbers_never_drop() {
    let home = FakeHome::new();
    let full = Transcript::new(MAIN)
        .prompt("long task")
        .call(Some(FLASH), [100, 10, 0])
        .call(Some(FLASH), [200, 20, 0])
        .answer(Some(FLASH), [300, 30, 0]);
    let path = full.write(&home.app());
    let mut index = home.scan();
    assert_eq!(totals(&index), "3|600|60|0");

    let mut compacted = Transcript::new(MAIN);
    compacted.lines = full.lines[..2].to_vec();
    let compacted = compacted.at(0, 10).checkpoint([5, 5, 50]);
    std::fs::remove_file(&path).unwrap();
    compacted.write(&home.app());
    home.rescan(&mut index, CHUNK);
    assert_eq!(totals(&index), "4|605|65|50");
    assert_eq!(
        rows(
            index.conn(),
            "SELECT SUM(input_tokens), SUM(output_tokens) FROM turn_aggregates;"
        ),
        ["605|65"]
    );
}

#[test]
fn small_chunks_give_the_same_index() {
    let home = FakeHome::new();
    let mut transcript = Transcript::new(MAIN);
    for n in 0..20u64 {
        transcript = transcript
            .prompt(&format!("prompt {n}"))
            .call(Some(FLASH), [100 + n, 10, 5])
            .tool()
            .answer(Some(FLASH), [1, 1, 1]);
    }
    transcript.write(&home.cli());
    let expected = turns(&home.scan());

    let other = FakeHome::new();
    transcript.write(&other.cli());
    let mut index = other.index();
    other.rescan(&mut index, 300);
    assert_eq!(turns(&index), expected);
}

#[test]
fn health_uses_the_version_installed_at_first_read_and_counts_malformed_lines() {
    let home = FakeHome::new();
    home.version("1.5.21");
    let path = Transcript::new(MAIN)
        .prompt("go")
        .answer(Some(FLASH), [10, 1, 0])
        .raw("{not json")
        .raw(r#"{"type":"PLANNER_RESPONSE","step_index":9}"#)
        .raw(r#"{"type":"PLANNER_RESPONSE","step_index":10,"created_at":"2026-11-20T10:00:09Z","input_tokens":"many"}"#)
        .raw(r#"{"type":"PLANNER_RESPONSE","step_index":11,"created_at":"2026-11-20T10:00:10Z","input_tokens":3,"output_tokens":1,"cache_read_tokens":0}"#)
        .write(&home.app());
    let mut index = home.scan();
    let health = |index: &Index| {
        rows(
            index.conn(),
            "SELECT agent, version, malformed_lines FROM format_health ORDER BY agent, version;",
        )
    };
    assert_eq!(health(&index), ["Antigravity|1.5.21|3"]);

    home.version("1.6.0");
    append(&path, &Transcript::new(MAIN).raw("{still not json"));
    home.rescan(&mut index, CHUNK);
    assert_eq!(health(&index), ["Antigravity|1.5.21|4"]);
    assert_eq!(totals(&index), "2|13|2|0");
}

#[test]
fn the_ide_folder_and_other_files_are_never_read_and_the_tables_get_no_side_files() {
    let home = FakeHome::new();
    write_summaries(&home.app(), &[(MAIN, Some("/work/demo"), None)]);
    let ide = home.gemini().join("antigravity-ide");
    Transcript::new(OTHER)
        .prompt("ide")
        .answer(Some(FLASH), [999, 9, 0])
        .write(&ide);
    Transcript::new(MAIN)
        .prompt("app")
        .answer(Some(FLASH), [10, 1, 0])
        .write(&home.app());
    let logs = home
        .app()
        .join("brain")
        .join(MAIN)
        .join(".system_generated/logs");
    std::fs::write(logs.join("transcript_full.jsonl"), "{}\n").unwrap();
    let index = home.scan();

    let cursors = rows(index.conn(), "SELECT path FROM file_cursor;");
    assert_eq!(cursors.len(), 1);
    assert!(cursors[0].ends_with(&format!(
        "antigravity/brain/{MAIN}/.system_generated/logs/transcript.jsonl"
    )));
    let side_files: Vec<String> = std::fs::read_dir(home.app())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with("-wal") || name.ends_with("-shm"))
        .collect();
    assert!(side_files.is_empty(), "{side_files:?}");
}

fn live_states(index: &Index, gemini: &Path, minutes_later: i64) -> Vec<String> {
    let now = chrono::Local::now() + chrono::Duration::minutes(minutes_later);
    let snapshot = lumeter::query::query_live_snapshot(
        index.conn(),
        PriceTable::embedded(),
        &[gemini.to_path_buf()],
        &lumeter::source::process::MockPidChecker::new(),
        &Filter::default(),
        now,
    )
    .unwrap();
    snapshot
        .sessions
        .iter()
        .map(|s| {
            format!(
                "{}|{}|{}|{}",
                s.agent,
                s.session_id,
                s.state.as_str(),
                s.prompt_line.clone().unwrap_or_default()
            )
        })
        .collect()
}

#[test]
fn a_session_is_live_for_ten_minutes_working_until_the_answer() {
    let home = FakeHome::new();
    let gemini = home.gemini();
    let path = Transcript::new(MAIN)
        .prompt("still working")
        .call(Some(FLASH), [100, 10, 0])
        .tool()
        .write(&home.cli());
    let mut index = home.scan();
    assert_eq!(
        live_states(&index, &gemini, 0),
        [format!("Antigravity|{MAIN}|working|still working")]
    );

    append(
        &path,
        &Transcript::new(MAIN)
            .at(1, 0)
            .answer(Some(FLASH), [10, 1, 0])
            .tool(),
    );
    home.rescan(&mut index, CHUNK);
    assert_eq!(
        live_states(&index, &gemini, 0),
        [format!("Antigravity|{MAIN}|idle|still working")]
    );
    assert_eq!(
        live_states(&index, &gemini, 9),
        [format!("Antigravity|{MAIN}|idle|still working")]
    );
    assert_eq!(live_states(&index, &gemini, 11), Vec::<String>::new());
}

#[test]
fn an_error_line_also_ends_the_working_state() {
    let home = FakeHome::new();
    Transcript::new(MAIN)
        .prompt("hit the limit")
        .call(Some(FLASH), [100, 10, 0])
        .line(
            json!({"type": "GENERIC", "source": "SYSTEM", "status": "ERROR", "error": "{}"}),
            false,
        )
        .write(&home.cli());
    let index = home.scan();
    assert_eq!(
        live_states(&index, &home.gemini(), 0),
        [format!("Antigravity|{MAIN}|idle|hit the limit")]
    );
}

#[test]
fn gemini_is_one_data_folder_with_one_sources_row() {
    let home = FakeHome::new();
    Transcript::new(MAIN)
        .prompt("cli")
        .answer(Some(FLASH), [10, 1, 0])
        .write(&home.cli());
    Transcript::new(OTHER)
        .prompt("app")
        .answer(Some(FLASH), [10, 1, 0])
        .write(&home.app());
    let index = home.scan();

    let mut settings = lumeter::settings::Settings::default();
    let folders = lumeter::source::folders::Launch {
        home: home.temp.path(),
        use_environment: false,
        known: &[],
        is_protected: &|_| false,
    }
    .discover(&mut settings);
    let found: Vec<(String, PathBuf)> = folders
        .folders()
        .iter()
        .map(|f| (f.agent.name().to_string(), f.path.clone()))
        .collect();
    assert_eq!(found, [("Antigravity".to_string(), home.gemini())]);

    let snapshot = lumeter::query::query_sources_snapshot(index.conn(), &folders.listed()).unwrap();
    assert_eq!(snapshot.folders.len(), 1);
    assert_eq!(snapshot.folders[0].agent, "Antigravity");
    assert_eq!(snapshot.folders[0].sessions, 2);
}

#[test]
fn live_and_today_show_a_lower_bound_for_claude_through_antigravity() {
    let home = FakeHome::new();
    Transcript::new(MAIN)
        .prompt("opus at work")
        .call(Some(OPUS), [100, 10, 1_000])
        .write(&home.cli());
    Transcript::new(OTHER)
        .prompt("flash at work")
        .call(Some(FLASH), [100, 10, 1_000])
        .write(&home.cli());
    let index = home.scan();
    let snapshot = lumeter::query::query_live_snapshot(
        index.conn(),
        PriceTable::embedded(),
        &[home.gemini()],
        &lumeter::source::process::MockPidChecker::new(),
        &Filter::default(),
        chrono::Local::now(),
    )
    .unwrap();
    let cost_of = |id: &str| {
        let session = snapshot
            .sessions
            .iter()
            .find(|s| s.session_id == id)
            .unwrap();
        (session.session_cost.clone(), session.turn_cost.clone())
    };
    assert!(matches!(
        cost_of(MAIN),
        (CostSummary::Partial(_), CostSummary::Partial(_))
    ));
    assert!(matches!(
        cost_of(OTHER),
        (CostSummary::Known(_), CostSummary::Known(_))
    ));
    let that_day = chrono::DateTime::parse_from_rfc3339("2026-11-20T10:30:00Z")
        .unwrap()
        .with_timezone(&chrono::Local);
    assert!(matches!(
        lumeter::query::query_today_cost(index.conn(), PriceTable::embedded(), that_day).unwrap(),
        CostSummary::Partial(_)
    ));
}
