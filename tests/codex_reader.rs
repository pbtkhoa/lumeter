use std::fmt::Write as _;
use std::fs::{File, OpenOptions, create_dir_all};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use lumeter::index::Index;
use lumeter::ingest::ingest_folders_with_fs;
use lumeter::price::PriceTable;
use lumeter::project::OsFileSystem;
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

const CHUNK: u64 = 16 * 1024 * 1024;
const NEW: &str = "0.171.0";
const OLD: &str = "0.152.1";
const MAIN: &str = "019a0000-0000-7000-8000-000000000001";
const CHILD: &str = "019a0000-0000-7000-8000-000000000002";
const GRANDCHILD: &str = "019a0000-0000-7000-8000-000000000003";
const FORK: &str = "019a0000-0000-7000-8000-000000000004";
const HELPER: &str = "019a0000-0000-7000-8000-000000000005";

struct Rollout {
    thread: String,
    lines: Vec<String>,
    minute: u32,
    second: u32,
}

impl Rollout {
    fn new(thread: &str, version: &str) -> Self {
        let mut rollout = Self::bare(thread);
        rollout.push(
            "session_meta",
            json!({"id": thread, "session_id": thread, "cwd": "/work/demo",
                   "cli_version": version, "source": "cli", "model_provider": "openai"}),
        );
        rollout
    }

    fn subagent(thread: &str, root: &str, parent: &str) -> Self {
        let mut rollout = Self::bare(thread);
        rollout.push(
            "session_meta",
            json!({"id": thread, "session_id": root, "cwd": "/work/demo", "cli_version": NEW,
                   "source": {"subagent": {"thread_spawn": {"parent_thread_id": parent, "depth": 1}}}}),
        );
        rollout
    }

    fn bare(thread: &str) -> Self {
        Self {
            thread: thread.to_string(),
            lines: Vec::new(),
            minute: 0,
            second: 0,
        }
    }

    fn at(mut self, minute: u32, second: u32) -> Self {
        self.minute = minute;
        self.second = second;
        self
    }

    fn push(&mut self, kind: &str, payload: Value) {
        let mut line = serde_json::Map::new();
        line.insert(
            "timestamp".to_string(),
            Value::String(format!(
                "2026-11-20T10:{:02}:{:02}.000Z",
                self.minute, self.second
            )),
        );
        line.insert("type".to_string(), Value::String(kind.to_string()));
        line.insert("payload".to_string(), payload);
        self.lines.push(Value::Object(line).to_string());
        self.second += 1;
        if self.second == 60 {
            self.second = 0;
            self.minute += 1;
        }
    }

    fn event(mut self, payload: Value) -> Self {
        self.push("event_msg", payload);
        self
    }

    fn context(mut self, turn: &str, model: &str) -> Self {
        self.push(
            "turn_context",
            json!({"turn_id": turn, "model": model, "cwd": "/work/demo"}),
        );
        self
    }

    fn started(self, turn: &str) -> Self {
        self.event(json!({"type": "task_started", "turn_id": turn}))
    }

    fn prompt(self, text: &str) -> Self {
        self.event(json!({"type": "user_message", "message": text}))
    }

    fn review(self, turn: &str, hint: &str) -> Self {
        self.event(
            json!({"type": "entered_review_mode", "turn_id": turn, "user_facing_hint": hint}),
        )
    }

    fn done(self, turn: &str) -> Self {
        self.event(json!({"type": "task_complete", "turn_id": turn}))
    }

    fn aborted(self, turn: &str) -> Self {
        self.event(json!({"type": "turn_aborted", "turn_id": turn, "reason": "interrupted"}))
    }

    fn turn(self, turn: &str, model: &str, text: &str) -> Self {
        self.started(turn).context(turn, model).prompt(text)
    }

    fn usage(
        mut self,
        thread: &str,
        turn: &str,
        root_turn: &str,
        response: &str,
        tokens: [u64; 4],
    ) -> Self {
        let [input, cached, write, output] = tokens;
        self.push(
            "token_usage_record",
            json!({"thread_id": thread, "turn_id": turn, "session_id": thread,
                   "root_turn_id": root_turn, "response_id": response,
                   "usage": {"input_tokens": input, "cached_input_tokens": cached,
                             "cache_write_input_tokens": write, "output_tokens": output,
                             "reasoning_output_tokens": 0, "total_tokens": input + output}}),
        );
        self
    }

    fn record(self, turn: &str, response: &str, tokens: [u64; 4]) -> Self {
        let thread = self.thread.clone();
        self.usage(&thread, turn, turn, response, tokens)
    }

    fn token_count(mut self, total: u64) -> Self {
        self.push(
            "event_msg",
            json!({"type": "token_count", "info": {"total_token_usage": {"input_tokens": total, "output_tokens": 1}}}),
        );
        self
    }

    fn raw(mut self, line: &str) -> Self {
        self.lines.push(line.to_string());
        self
    }

    fn text(&self) -> String {
        let mut text = String::new();
        for line in &self.lines {
            let _ = writeln!(text, "{line}");
        }
        text
    }

    fn file_name(&self, compressed: bool) -> String {
        let ext = if compressed { "jsonl.zst" } else { "jsonl" };
        format!("rollout-2026-11-20T10-00-00-{}.{ext}", self.thread)
    }

    fn write_in(&self, codex: &Path, root: &str, compressed: bool) -> PathBuf {
        let dir = codex.join(root).join("2026").join("11").join("20");
        create_dir_all(&dir).unwrap();
        let path = dir.join(self.file_name(compressed));
        let bytes = if compressed {
            ruzstd::encoding::compress_to_vec(
                self.text().as_bytes(),
                ruzstd::encoding::CompressionLevel::Fastest,
            )
        } else {
            self.text().into_bytes()
        };
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        path
    }

    fn write(&self, codex: &Path) -> PathBuf {
        self.write_in(codex, "sessions", false)
    }
}

struct FakeHome {
    temp: TempDir,
}

impl FakeHome {
    fn new() -> Self {
        Self {
            temp: tempfile::tempdir().unwrap(),
        }
    }

    fn codex(&self) -> PathBuf {
        let dir = self.temp.path().join(".codex");
        create_dir_all(dir.join("sessions")).unwrap();
        dir
    }

    fn index(&self) -> Index {
        Index::open(&self.temp.path().join("lumeter").join("index.db")).unwrap()
    }

    fn scan(&self) -> Index {
        let mut index = self.index();
        ingest_folders_with_fs(&mut index, &[self.codex()], &OsFileSystem, CHUNK).unwrap();
        index
    }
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

fn turn_duration(index: &Index, turn_id: &str) -> i64 {
    index
        .conn()
        .query_row(
            "SELECT COALESCE(SUM(duration_ms), 0) FROM turn_aggregates WHERE turn_id = ?1 AND is_subagent = 0;",
            [turn_id],
            |r| r.get(0),
        )
        .unwrap()
}

fn requests(index: &Index) -> Vec<String> {
    rows(
        index.conn(),
        "SELECT j.message_id, s.value, t.value, j.input_tokens, j.output_tokens
         FROM request_journal j
         JOIN journal_text s ON s.id = j.session_ref
         JOIN journal_text t ON t.id = j.turn_ref
         ORDER BY j.message_id;",
    )
}

fn sid_turn(session: &str, turn: &str) -> String {
    format!("{session}:{turn}")
}

#[test]
fn a_turn_counts_its_records_with_input_normalised() {
    let home = FakeHome::new();
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "Fix the login bug\nmore detail")
        .record("t1", "r1", [1_000, 400, 100, 50])
        .record("t1", "r2", [2_000, 1_500, 0, 70])
        .done("t1")
        .write(&home.codex());
    let index = home.scan();

    assert_eq!(
        turns(&index),
        [format!(
            "Codex CLI|{MAIN}|{}|gpt-5.5|0|1000|120|1900|100|Fix the login bug",
            sid_turn(MAIN, "t1")
        )]
    );
    let table = PriceTable::embedded();
    let usage = lumeter::model::Usage {
        input_tokens: 500,
        output_tokens: 50,
        cache_read_tokens: 400,
        cache_creation_5m: 100,
        cache_creation_1h: 0,
    };
    let cost = table
        .calculate_request_cost("gpt-5.5", "2026-11-20", &usage)
        .unwrap();
    assert!((cost - (500.0 * 5.0 + 50.0 * 30.0 + 400.0 * 0.5 + 100.0 * 5.0) / 1e6).abs() < 1e-12);
}

#[test]
fn only_records_of_the_files_own_thread_count_once() {
    let home = FakeHome::new();
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "go")
        .record("t1", "r1", [100, 0, 0, 10])
        .record("t1", "r1", [100, 0, 0, 10])
        .usage(FORK, "t1", "t1", "r-other", [9_999, 0, 0, 9_999])
        .done("t1")
        .write(&home.codex());
    let index = home.scan();

    assert_eq!(
        requests(&index),
        [format!(
            "codex:{MAIN}:r1|{MAIN}|{}|100|10",
            sid_turn(MAIN, "t1")
        )]
    );
}

#[test]
fn an_alias_model_has_no_price() {
    let table = PriceTable::embedded();
    let usage = lumeter::model::Usage {
        input_tokens: 10,
        ..Default::default()
    };
    assert!(
        table
            .calculate_request_cost("codex-auto-review", "2026-11-20", &usage)
            .is_none()
    );
    assert!(
        table
            .calculate_request_cost("gpt-5-2025-08-07", "2026-11-20", &usage)
            .is_some()
    );
    assert!(
        table
            .calculate_request_cost("gpt-5.6-sol", "2026-11-20", &usage)
            .is_some()
    );
}

#[test]
fn a_long_prompt_is_priced_at_the_long_context_tier() {
    let home = FakeHome::new();
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "big")
        .record("t1", "r1", [300_000, 0, 0, 10])
        .record("t1", "r2", [200_000, 0, 0, 10])
        .done("t1")
        .write(&home.codex());
    let index = home.scan();

    let flags = rows(
        index.conn(),
        "SELECT message_id, is_long_context FROM request_journal ORDER BY message_id;",
    );
    assert_eq!(
        flags,
        [format!("codex:{MAIN}:r1|1"), format!("codex:{MAIN}:r2|0")]
    );
    let table = PriceTable::embedded();
    let usage = lumeter::model::Usage {
        input_tokens: 300_000,
        output_tokens: 10,
        ..Default::default()
    };
    let cost = table
        .calculate_request_cost("gpt-5.5", "2026-11-20", &usage)
        .unwrap();
    assert!((cost - (300_000.0 * 10.0 + 10.0 * 45.0) / 1e6).abs() < 1e-9);
}

#[test]
fn a_subagent_joins_the_turn_that_spawned_it() {
    let home = FakeHome::new();
    let codex = home.codex();
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "plan it")
        .record("t1", "r1", [100, 0, 0, 10])
        .done("t1")
        .write(&codex);
    Rollout::subagent(CHILD, MAIN, MAIN)
        .at(0, 30)
        .started("c1")
        .context("c1", "gpt-5.4-mini")
        .prompt("spawned task")
        .usage(CHILD, "c1", "t1", "rc1", [40, 0, 0, 4])
        .done("c1")
        .write(&codex);
    Rollout::subagent(GRANDCHILD, MAIN, CHILD)
        .at(0, 40)
        .started("g1")
        .context("g1", "gpt-5.4-mini")
        .usage(GRANDCHILD, "g1", "t1", "rg1", [20, 0, 0, 2])
        .done("g1")
        .write(&codex);
    let index = home.scan();

    let t1 = sid_turn(MAIN, "t1");
    assert_eq!(
        turns(&index),
        [
            format!("Codex CLI|{MAIN}|{t1}|gpt-5.4-mini|1|60|6|0|0|plan it"),
            format!("Codex CLI|{MAIN}|{t1}|gpt-5.5|0|100|10|0|0|plan it"),
        ]
    );
    let sessions: i64 = index
        .conn()
        .query_row(
            "SELECT COUNT(DISTINCT session_id) FROM turn_aggregates;",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sessions, 1);
}

#[test]
fn a_helper_thread_without_its_root_is_background_usage_of_its_own_session() {
    let home = FakeHome::new();
    Rollout::subagent(HELPER, MAIN, MAIN)
        .started("h1")
        .context("h1", "gpt-5.4-mini")
        .prompt("consolidate memories")
        .usage(HELPER, "h1", "t-missing", "rh1", [30, 0, 0, 3])
        .done("h1")
        .write(&home.codex());
    let index = home.scan();

    assert_eq!(
        turns(&index),
        [format!(
            "Codex CLI|{HELPER}|{HELPER}:background:h1|gpt-5.4-mini|0|30|3|0|0|-"
        )]
    );
}

#[test]
fn compact_is_background_and_review_is_a_turn() {
    let home = FakeHome::new();
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "first")
        .record("t1", "r1", [100, 0, 0, 10])
        .done("t1")
        .started("t2")
        .context("t2", "gpt-5.5")
        .record("t2", "r2", [50, 0, 0, 5])
        .done("t2")
        .started("t3")
        .context("t3", "gpt-5.5")
        .review("t3", "current changes")
        .record("t3", "r3", [70, 0, 0, 7])
        .aborted("t3")
        .write(&home.codex());
    let index = home.scan();

    assert_eq!(
        turns(&index),
        [
            format!("Codex CLI|{MAIN}|{MAIN}:background:t2|gpt-5.5|0|50|5|0|0|-"),
            format!(
                "Codex CLI|{MAIN}|{}|gpt-5.5|0|100|10|0|0|first",
                sid_turn(MAIN, "t1")
            ),
            format!(
                "Codex CLI|{MAIN}|{}|gpt-5.5|0|70|7|0|0|/review current changes",
                sid_turn(MAIN, "t3")
            ),
        ]
    );
}

#[test]
fn a_fork_keeps_only_its_own_turns() {
    let home = FakeHome::new();
    let codex = home.codex();
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "original")
        .record("t1", "r1", [100, 0, 0, 10])
        .done("t1")
        .write(&codex);
    let mut fork = Rollout::new(FORK, NEW);
    fork.lines.extend(
        Rollout::bare(MAIN)
            .turn("t1", "gpt-5.5", "original")
            .record("t1", "r1", [100, 0, 0, 10])
            .done("t1")
            .lines,
    );
    fork.at(5, 0)
        .turn("f1", "gpt-5.5", "forked work")
        .record("f1", "rf1", [30, 0, 0, 3])
        .done("f1")
        .write(&codex);
    let index = home.scan();

    assert_eq!(
        turns(&index),
        [
            format!(
                "Codex CLI|{MAIN}|{}|gpt-5.5|0|100|10|0|0|original",
                sid_turn(MAIN, "t1")
            ),
            format!(
                "Codex CLI|{FORK}|{}|gpt-5.5|0|30|3|0|0|forked work",
                sid_turn(FORK, "f1")
            ),
        ]
    );
}

#[test]
fn old_rollouts_are_not_counted_and_a_resumed_one_counts_its_new_part() {
    let home = FakeHome::new();
    let codex = home.codex();
    Rollout::new(HELPER, OLD)
        .turn("o1", "gpt-5", "old prompt")
        .token_count(500)
        .done("o1")
        .write(&codex);
    Rollout::new(MAIN, OLD)
        .turn("o1", "gpt-5", "before the upgrade")
        .token_count(500)
        .done("o1")
        .at(30, 0)
        .turn("n1", "gpt-5.5", "after the upgrade")
        .record("n1", "r1", [100, 0, 0, 10])
        .done("n1")
        .write(&codex);
    let index = home.scan();

    assert_eq!(
        turns(&index),
        [format!(
            "Codex CLI|{MAIN}|{}|gpt-5.5|0|100|10|0|0|after the upgrade",
            sid_turn(MAIN, "n1")
        )]
    );
    let not_counted =
        lumeter::index::rollouts::sessions_not_counted(index.conn(), &codex.to_string_lossy())
            .unwrap();
    assert_eq!(not_counted, 1);
}

#[test]
fn archived_and_compressed_rollouts_keep_their_session() {
    let home = FakeHome::new();
    let codex = home.codex();
    let rollout = Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "archive me")
        .record("t1", "r1", [100, 0, 0, 10])
        .done("t1");
    let live_path = rollout.write(&codex);
    let index = home.scan();
    let before = turns(&index);
    drop(index);

    std::fs::remove_file(&live_path).unwrap();
    rollout.write_in(&codex, "archived_sessions", true);
    let index = home.scan();

    assert_eq!(turns(&index), before);
    assert_eq!(requests(&index).len(), 1);
}

#[test]
fn an_open_turn_grows_when_lines_are_appended() {
    let home = FakeHome::new();
    let codex = home.codex();
    let path = Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "long task")
        .record("t1", "r1", [100, 0, 0, 10])
        .write(&codex);
    let mut index = home.scan();
    let t1 = sid_turn(MAIN, "t1");
    let first = turn_duration(&index, &t1);

    let more = Rollout::bare(MAIN)
        .at(3, 0)
        .record("t1", "r2", [100, 0, 0, 10])
        .done("t1");
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(more.text().as_bytes())
        .unwrap();
    ingest_folders_with_fs(&mut index, &[codex], &OsFileSystem, CHUNK).unwrap();

    assert_eq!(
        turns(&index),
        [format!(
            "Codex CLI|{MAIN}|{t1}|gpt-5.5|0|200|20|0|0|long task"
        )]
    );
    assert!(turn_duration(&index, &t1) > first);
    assert_eq!(turn_duration(&index, &t1), 180_000);
}

#[test]
fn small_chunks_give_the_same_index() {
    let home = FakeHome::new();
    let codex = home.codex();
    let mut rollout = Rollout::new(MAIN, NEW);
    for n in 0..20 {
        let turn = format!("t{n}");
        rollout = rollout
            .turn(&turn, "gpt-5.5", &format!("prompt {n}"))
            .record(&turn, &format!("r{n}"), [100 + n, 0, 0, 10])
            .done(&turn);
    }
    rollout.write(&codex);
    let whole = home.scan();
    let expected = turns(&whole);
    drop(whole);

    let other = FakeHome::new();
    let other_codex = other.codex();
    let mut copy = Rollout::new(MAIN, NEW);
    copy.lines.clone_from(&rollout.lines);
    copy.write(&other_codex);
    let mut index = other.index();
    ingest_folders_with_fs(&mut index, &[other_codex], &OsFileSystem, 300).unwrap();
    assert_eq!(turns(&index), expected);
}

#[test]
fn malformed_lines_count_per_cli_version() {
    let home = FakeHome::new();
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "go")
        .record("t1", "r1", [100, 0, 0, 10])
        .raw(r#"{"timestamp":"2026-11-20T10:00:09.000Z","type":"token_usage_record","payload":{"thread_id":"x","usage":{}}}"#)
        .raw(r#"{"timestamp":"2026-11-20T10:00:10.000Z","type":"event_msg","payload":{"type":"task_started"}}"#)
        .done("t1")
        .write(&home.codex());
    let index = home.scan();

    let health = rows(
        index.conn(),
        "SELECT agent, version, malformed_lines FROM format_health ORDER BY agent, version;",
    );
    assert_eq!(health, [format!("Codex CLI|{NEW}|2")]);
}

#[test]
fn codex_sqlite_and_other_files_are_never_read() {
    let home = FakeHome::new();
    let codex = home.codex();
    std::fs::write(codex.join("state_5.sqlite"), b"not a database").unwrap();
    std::fs::write(codex.join("sessions").join("notes.jsonl"), b"{}\n").unwrap();
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "go")
        .record("t1", "r1", [100, 0, 0, 10])
        .done("t1")
        .write(&codex);
    let index = home.scan();

    let cursors = rows(index.conn(), "SELECT path FROM file_cursor;");
    assert_eq!(cursors.len(), 1);
    assert!(cursors[0].ends_with(&format!("{MAIN}.jsonl")));
}

fn live_states(index: &Index, codex: &Path, minutes_later: i64) -> Vec<String> {
    let now = chrono::Local::now() + chrono::Duration::minutes(minutes_later);
    let snapshot = lumeter::query::query_live_snapshot(
        index.conn(),
        PriceTable::embedded(),
        &[codex.to_path_buf()],
        &lumeter::source::process::MockPidChecker::new(),
        &lumeter::query::Filter::default(),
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
fn a_session_is_live_for_ten_minutes_after_its_file_was_written() {
    let home = FakeHome::new();
    let codex = home.codex();
    let path = Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "still working")
        .record("t1", "r1", [100, 0, 0, 10])
        .write(&codex);
    let mut index = home.scan();
    assert_eq!(
        live_states(&index, &codex, 0),
        [format!("Codex CLI|{MAIN}|working|still working")]
    );

    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(Rollout::bare(MAIN).at(1, 0).done("t1").text().as_bytes())
        .unwrap();
    ingest_folders_with_fs(
        &mut index,
        std::slice::from_ref(&codex),
        &OsFileSystem,
        CHUNK,
    )
    .unwrap();
    assert_eq!(
        live_states(&index, &codex, 0),
        [format!("Codex CLI|{MAIN}|idle|still working")]
    );
    assert_eq!(
        live_states(&index, &codex, 9),
        [format!("Codex CLI|{MAIN}|idle|still working")]
    );
    assert_eq!(live_states(&index, &codex, 11), Vec::<String>::new());
}

#[test]
fn live_counts_background_usage_once() {
    let home = FakeHome::new();
    let codex = home.codex();
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "first")
        .record("t1", "r1", [100, 0, 0, 10])
        .done("t1")
        .started("t2")
        .context("t2", "gpt-5.5")
        .record("t2", "r2", [50, 0, 0, 5])
        .done("t2")
        .write(&codex);
    let index = home.scan();
    let snapshot = lumeter::query::query_live_snapshot(
        index.conn(),
        PriceTable::embedded(),
        std::slice::from_ref(&codex),
        &lumeter::source::process::MockPidChecker::new(),
        &lumeter::query::Filter::default(),
        chrono::Local::now(),
    )
    .unwrap();

    let session = &snapshot.sessions[0];
    assert_eq!(
        (
            session.session_usage.input_tokens,
            session.session_usage.output_tokens
        ),
        (150, 15)
    );
    let that_day = chrono::DateTime::parse_from_rfc3339("2026-11-20T10:30:00Z")
        .unwrap()
        .with_timezone(&chrono::Local);
    assert_eq!(
        lumeter::query::query_today_cost(index.conn(), PriceTable::embedded(), that_day).unwrap(),
        session.session_cost
    );
}

#[test]
fn sources_counts_sessions_left_out_for_the_old_format() {
    let home = FakeHome::new();
    let codex = home.codex();
    Rollout::new(HELPER, OLD)
        .turn("o1", "gpt-5", "old prompt")
        .token_count(500)
        .done("o1")
        .write(&codex);
    Rollout::new(MAIN, NEW)
        .turn("t1", "gpt-5.5", "new prompt")
        .record("t1", "r1", [100, 0, 0, 10])
        .done("t1")
        .write(&codex);
    let index = home.scan();

    let snapshot = lumeter::query::query_sources_snapshot(
        index.conn(),
        &lumeter::query::folders_on(std::slice::from_ref(&codex)),
    )
    .unwrap();
    let folder = &snapshot.folders[0];
    assert_eq!(folder.agent, "Codex CLI");
    assert_eq!(folder.sessions, 1);
    assert_eq!(folder.sessions_not_counted, 1);
}
