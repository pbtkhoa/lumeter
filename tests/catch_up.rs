use std::fs::{File, OpenOptions, create_dir_all, remove_file};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Local;
use lumeter::index::Index;
use lumeter::ingest::{CatchUp, ScanFolders};
use lumeter::price::PriceTable;
use lumeter::project::ProtectedAccess;
use lumeter::query::query_today_cost;
use lumeter::source::watch::Changed;
use serde_json::json;
use tempfile::TempDir;

const MODEL: &str = "claude-sonnet-5-5";
const CODEX_MODEL: &str = "gpt-5.5";

struct FakeHome {
    temp: TempDir,
    folders: Vec<PathBuf>,
}

impl FakeHome {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let claude = temp.path().join(".claude");
        create_dir_all(claude.join("projects").join("demo")).unwrap();
        Self {
            folders: vec![claude],
            temp,
        }
    }

    fn with_codex(mut self) -> Self {
        let codex = self.temp.path().join(".codex");
        create_dir_all(codex.join("sessions").join("2026").join("12").join("21")).unwrap();
        self.folders.push(codex);
        self
    }

    fn with_antigravity(mut self) -> Self {
        let gemini = self.temp.path().join(".gemini");
        create_dir_all(gemini.join("antigravity").join("brain")).unwrap();
        self.folders.push(gemini);
        self
    }

    fn antigravity_app(&self) -> PathBuf {
        self.temp.path().join(".gemini").join("antigravity")
    }

    fn transcript(&self, conversation: &str) -> PathBuf {
        self.antigravity_app()
            .join("brain")
            .join(conversation)
            .join(".system_generated/logs/transcript.jsonl")
    }

    fn summaries(&self, rows: &[(&str, &str)]) {
        let conn =
            rusqlite::Connection::open(self.antigravity_app().join("conversation_summaries.db"))
                .unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=DELETE;
             CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY,
                title TEXT, workspace_uris TEXT, parent_conversation_id TEXT, nesting_depth INTEGER);",
        )
        .unwrap();
        for (conversation, workspace) in rows {
            conn.execute(
                "INSERT OR REPLACE INTO conversation_summaries VALUES (?1, 'title', ?2, '', 0);",
                rusqlite::params![
                    conversation,
                    json!([format!("file://{workspace}")]).to_string()
                ],
            )
            .unwrap();
        }
    }

    fn spawn_record(&self, parent: &str, child: &str) -> PathBuf {
        let path = self
            .antigravity_app()
            .join("brain")
            .join(parent)
            .join(".system_generated/subagents")
            .join(format!("{child}.json"));
        append(
            &path,
            &json!({"conversationId": child, "spawnStepIndex": 1}).to_string(),
        );
        path
    }

    fn claude(&self) -> &Path {
        &self.folders[0]
    }

    fn session(&self, session_id: &str) -> PathBuf {
        self.claude()
            .join("projects")
            .join("demo")
            .join(format!("{session_id}.jsonl"))
    }

    fn rollout(&self, thread: &str) -> PathBuf {
        self.temp
            .path()
            .join(".codex/sessions/2026/12/21")
            .join(format!("rollout-2026-12-21T10-00-00-{thread}.jsonl"))
    }

    fn scan_folders(&self) -> ScanFolders {
        ScanFolders::reading(self.folders.clone())
    }

    fn index(&self, name: &str) -> Index {
        Index::open(&self.temp.path().join("lumeter").join(name)).unwrap()
    }
}

fn append(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        create_dir_all(parent).unwrap();
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

fn claude_turn(prompt: &str, message_id: &str, input_tokens: u64) -> String {
    let ts = Local::now().to_rfc3339();
    let user = json!({
        "type": "user", "timestamp": ts, "promptId": prompt,
        "message": {"content": format!("prompt {prompt}")}
    });
    let assistant = json!({
        "type": "assistant", "timestamp": ts,
        "message": {"id": message_id, "model": MODEL, "usage": {
            "input_tokens": input_tokens, "output_tokens": 0,
            "cache_read_input_tokens": 0,
            "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0}
        }}
    });
    format!("{user}\n{assistant}\n")
}

fn codex_line(kind: &str, payload: &serde_json::Value) -> String {
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    format!(
        "{}\n",
        json!({"timestamp": ts, "type": kind, "payload": payload})
    )
}

fn codex_start(thread: &str) -> String {
    codex_line(
        "session_meta",
        &json!({"id": thread, "session_id": thread, "cwd": "/work/demo",
               "cli_version": "0.171.0", "source": "cli", "model_provider": "openai"}),
    )
}

fn codex_subagent_start(thread: &str, root: &str) -> String {
    codex_line(
        "session_meta",
        &json!({"id": thread, "session_id": root, "cwd": "/work/demo", "cli_version": "0.171.0",
               "source": {"subagent": {"thread_spawn": {"parent_thread_id": root, "depth": 1}}},
               "model_provider": "openai"}),
    )
}

fn codex_turn(thread: &str, turn: &str, input_tokens: u64) -> String {
    [
        codex_line(
            "event_msg",
            &json!({"type": "task_started", "turn_id": turn}),
        ),
        codex_line(
            "turn_context",
            &json!({"turn_id": turn, "model": CODEX_MODEL, "cwd": "/work/demo"}),
        ),
        codex_line(
            "event_msg",
            &json!({"type": "user_message", "message": "go"}),
        ),
        codex_line(
            "token_usage_record",
            &json!({"thread_id": thread, "turn_id": turn, "session_id": thread,
                   "root_turn_id": turn, "response_id": format!("r-{turn}"),
                   "usage": {"input_tokens": input_tokens, "cached_input_tokens": 0,
                             "cache_write_input_tokens": 0, "output_tokens": 0,
                             "reasoning_output_tokens": 0, "total_tokens": input_tokens}}),
        ),
        codex_line(
            "event_msg",
            &json!({"type": "task_complete", "turn_id": turn}),
        ),
    ]
    .concat()
}

fn antigravity_steps(first_step: u64, input_tokens: u64) -> String {
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let prompt = json!({
        "type": "USER_INPUT", "source": "USER_EXPLICIT", "status": "DONE",
        "step_index": first_step, "created_at": at,
        "content": "<USER_REQUEST>\ngo\n</USER_REQUEST>"
    });
    let answer = json!({
        "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE",
        "step_index": first_step + 1, "created_at": at, "model": "gemini-3.8-flash-high",
        "input_tokens": input_tokens, "output_tokens": 0, "cache_read_tokens": 0, "tool_calls": []
    });
    format!("{prompt}\n{answer}\n")
}

fn turns(index: &Index) -> Vec<String> {
    let mut stmt = index
        .conn()
        .prepare(
            "SELECT agent, session_id, turn_id, model, input_tokens, output_tokens,
                    COALESCE(project_root, ''), COALESCE(cwd, '')
             FROM turn_aggregates ORDER BY 1, 2, 3, 4",
        )
        .unwrap();
    stmt.query_map([], |r| {
        Ok(format!(
            "{}|{}|{}|{}|{}|{}|{}|{}",
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?
        ))
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

fn today(index: &Index) -> String {
    query_today_cost(index.conn(), PriceTable::embedded(), Local::now())
        .unwrap()
        .format_tray()
}

fn paths(paths: &[&Path]) -> Changed {
    Changed::paths(paths.iter().map(|p| p.to_path_buf()))
}

struct Live {
    index: Index,
    catch_up: CatchUp,
    folders: ScanFolders,
}

impl Live {
    fn start(home: &FakeHome) -> Self {
        let mut live = Self {
            index: home.index("live.db"),
            catch_up: CatchUp::default(),
            folders: home.scan_folders(),
        };
        live.tick(&Changed::Everything);
        live
    }

    fn tick(&mut self, changed: &Changed) -> usize {
        self.catch_up
            .run(
                &mut self.index,
                &self.folders,
                &Arc::new(ProtectedAccess::default()),
                changed,
            )
            .unwrap()
            .entries_ingested
    }
}

fn plain_index(home: &FakeHome) -> Index {
    let name = format!("plain-{}.db", std::process::id());
    let path = home.temp.path().join("lumeter").join(&name);
    let _ = remove_file(&path);
    let mut index = home.index(&name);
    CatchUp::default()
        .run(
            &mut index,
            &home.scan_folders(),
            &Arc::new(ProtectedAccess::default()),
            &Changed::Everything,
        )
        .unwrap();
    index
}

fn plain_scan(home: &FakeHome) -> String {
    today(&plain_index(home))
}

fn plain_turns(home: &FakeHome) -> Vec<String> {
    turns(&plain_index(home))
}

#[test]
fn a_tick_reads_only_the_files_the_watcher_named_and_a_full_pass_reads_the_rest() {
    let home = FakeHome::new();
    let a = home.session("sess-a");
    let b = home.session("sess-b");
    append(&a, &claude_turn("p1", "m1", 1_000_000));
    append(&b, &claude_turn("p1", "m2", 1_000_000));
    let mut live = Live::start(&home);
    assert_eq!(today(&live.index), "$4.00");

    append(&a, &claude_turn("p2", "m3", 1_000_000));
    append(&b, &claude_turn("p2", "m4", 1_000_000));
    let reported = std::fs::canonicalize(&a).unwrap();
    assert!(live.tick(&paths(&[&reported])) > 0);
    assert_eq!(today(&live.index), "$6.00");

    live.tick(&Changed::Everything);
    assert_eq!(today(&live.index), "$8.00");
    assert_eq!(today(&live.index), plain_scan(&home));
}

#[test]
fn a_new_session_named_by_the_watcher_is_read() {
    let home = FakeHome::new();
    append(&home.session("sess-a"), &claude_turn("p1", "m1", 1_000_000));
    let mut live = Live::start(&home);

    let c = home.session("sess-c");
    append(&c, &claude_turn("p1", "m2", 1_000_000));
    live.tick(&paths(&[&c]));

    assert_eq!(today(&live.index), "$4.00");
    assert_eq!(today(&live.index), plain_scan(&home));
}

#[test]
fn a_subagent_file_named_by_the_watcher_is_read_with_its_session() {
    let home = FakeHome::new();
    let main = home.session("sess-a");
    append(&main, &claude_turn("p1", "m1", 1_000_000));
    let mut live = Live::start(&home);

    let subagent = main
        .with_extension("")
        .join("subagents")
        .join("agent-a1.jsonl");
    append(&subagent, &claude_turn("p1", "m2", 1_000_000));
    live.tick(&paths(&[subagent.parent().unwrap(), &subagent]));
    append(&subagent, &claude_turn("p1", "m3", 1_000_000));
    live.tick(&paths(&[&subagent]));

    assert_eq!(today(&live.index), plain_scan(&home));
}

#[test]
fn a_deleted_session_named_by_the_watcher_leaves_the_journal_and_keeps_its_cost() {
    let home = FakeHome::new();
    let a = home.session("sess-a");
    append(&a, &claude_turn("p1", "m1", 1_000_000));
    append(&home.session("sess-b"), &claude_turn("p1", "m2", 1_000_000));
    let mut live = Live::start(&home);

    remove_file(&a).unwrap();
    live.tick(&paths(&[&a]));

    assert_eq!(live.index.get_summary().unwrap().requests_count, 1);
    assert_eq!(today(&live.index), "$4.00");
}

#[test]
fn files_beside_the_logs_change_nothing() {
    let home = FakeHome::new();
    let b = home.session("sess-b");
    append(&b, &claude_turn("p1", "m1", 1_000_000));
    let mut live = Live::start(&home);

    append(&b, &claude_turn("p2", "m2", 1_000_000));
    let history = home.claude().join("history.jsonl");
    append(&history, "{}\n");
    let tool_result = b.with_extension("").join("tool-results").join("t1.txt");
    append(&tool_result, "output");

    assert_eq!(live.tick(&paths(&[&history, &tool_result])), 0);
    assert_eq!(today(&live.index), "$2.00");
}

#[test]
fn a_path_outside_every_folder_reads_everything() {
    let home = FakeHome::new();
    let b = home.session("sess-b");
    append(&b, &claude_turn("p1", "m1", 1_000_000));
    let mut live = Live::start(&home);

    append(&b, &claude_turn("p2", "m2", 1_000_000));
    let elsewhere = home.temp.path().join("elsewhere.txt");
    File::create(&elsewhere).unwrap();
    live.tick(&paths(&[&elsewhere]));

    assert_eq!(today(&live.index), "$4.00");
}

#[test]
fn a_codex_rollout_named_by_the_watcher_is_read_alone() {
    let home = FakeHome::new().with_codex();
    let main = "019b0000-0000-7000-8000-000000000001";
    let other = "019b0000-0000-7000-8000-000000000002";
    let first = home.rollout(main);
    let second = home.rollout(other);
    append(
        &first,
        &[codex_start(main), codex_turn(main, "t1", 1_000)].concat(),
    );
    append(
        &second,
        &[codex_start(other), codex_turn(other, "t1", 1_000)].concat(),
    );
    let mut live = Live::start(&home);
    let at_start = live.tick(&paths(&[]));
    assert_eq!(at_start, 0);

    append(&first, &codex_turn(main, "t2", 1_000));
    append(&second, &codex_turn(other, "t2", 1_000));
    let read_one = live.tick(&paths(&[&first]));
    let read_rest = live.tick(&Changed::Everything);

    assert!(read_one > 0);
    assert_eq!(read_one, read_rest);
    assert_eq!(today(&live.index), plain_scan(&home));
}

#[test]
fn a_codex_subagent_listed_before_its_header_joins_its_parent_once_the_header_is_written() {
    let home = FakeHome::new().with_codex();
    let main = "019b0000-0000-7000-8000-000000000001";
    let child = "019b0000-0000-7000-8000-000000000003";
    let parent = home.rollout(main);
    let subagent = home.rollout(child);
    append(
        &parent,
        &[codex_start(main), codex_turn(main, "t1", 1_000)].concat(),
    );
    append(&subagent, "");
    let mut live = Live::start(&home);

    append(
        &subagent,
        &[
            codex_subagent_start(child, main),
            codex_turn(child, "t1", 1_000),
        ]
        .concat(),
    );
    live.tick(&paths(&[&subagent]));

    assert_eq!(turns(&live.index), plain_turns(&home));
}

#[test]
fn an_antigravity_transcript_named_by_the_watcher_is_read_alone() {
    let home = FakeHome::new().with_antigravity();
    let first = home.transcript("a1000000-0000-4000-8000-000000000001");
    let second = home.transcript("a1000000-0000-4000-8000-000000000002");
    home.summaries(&[
        ("a1000000-0000-4000-8000-000000000001", "/work/one"),
        ("a1000000-0000-4000-8000-000000000002", "/work/two"),
    ]);
    append(&first, &antigravity_steps(0, 1_000));
    append(&second, &antigravity_steps(0, 1_000));
    let mut live = Live::start(&home);

    append(&first, &antigravity_steps(2, 1_000));
    append(&second, &antigravity_steps(2, 1_000));
    let read_one = live.tick(&paths(&[&first]));
    let read_rest = live.tick(&Changed::Everything);

    assert!(read_one > 0);
    assert_eq!(read_one, read_rest);
    assert_eq!(turns(&live.index), plain_turns(&home));
}

#[test]
fn a_spawn_record_named_by_the_watcher_moves_the_child_into_its_parents_session() {
    let home = FakeHome::new().with_antigravity();
    let parent = "a1000000-0000-4000-8000-000000000001";
    let child = "a1000000-0000-4000-8000-000000000002";
    home.summaries(&[(parent, "/work/one"), (child, "/work/one")]);
    append(&home.transcript(parent), &antigravity_steps(0, 1_000));
    let child_transcript = home.transcript(child);
    append(&child_transcript, &antigravity_steps(0, 1_000));
    let mut live = Live::start(&home);

    let record = home.spawn_record(parent, child);
    append(&child_transcript, &antigravity_steps(2, 1_000));
    live.tick(&paths(&[&record, &child_transcript]));

    assert_eq!(turns(&live.index), plain_turns(&home));
}

#[test]
fn a_conversation_waiting_for_its_workspace_takes_it_once_the_summary_names_it() {
    let home = FakeHome::new().with_antigravity();
    let conversation = "a1000000-0000-4000-8000-000000000001";
    let transcript = home.transcript(conversation);
    append(&transcript, &antigravity_steps(0, 1_000));
    let mut live = Live::start(&home);

    home.summaries(&[(conversation, "/work/one")]);
    append(&transcript, &antigravity_steps(2, 1_000));
    live.tick(&paths(&[&transcript]));
    append(&transcript, &antigravity_steps(4, 1_000));
    live.tick(&paths(&[&transcript]));

    let live_turns = turns(&live.index);
    assert!(live_turns.iter().any(|turn| turn.ends_with("/work/one")));
    assert_eq!(live_turns, plain_turns(&home));
}
