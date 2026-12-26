use anyhow::bail;
use lumeter::index::{Index, SKIPPED_AFTER_CRASHES};
use lumeter::ingest::{
    IngestEvent, SCAN_COMMAND, ScanItem, ScanSink, ScanWriter, ingest_claude_folder,
    ingest_claude_folder_chunked, parse_session, plan_scan, spawn_ingest_thread,
};
use lumeter::model::FileCursor;
use lumeter::project::OsFileSystem;
use lumeter::source::claude::parser::WHOLE_FILE;
use std::fs::{self, File, OpenOptions, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

const OPUS: &str = "claude-opus-5-5";
const HAIKU: &str = "claude-haiku-5-5";

struct FakeHome {
    temp: TempDir,
    claude_dir: PathBuf,
    projects: PathBuf,
}

impl FakeHome {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let claude_dir = temp.path().join(".claude");
        let projects = claude_dir.join("projects").join("-work-demo");
        create_dir_all(&projects).unwrap();
        Self {
            temp,
            claude_dir,
            projects,
        }
    }

    fn session_file(&self, session_id: &str) -> PathBuf {
        self.projects.join(format!("{session_id}.jsonl"))
    }

    fn subagent_file(&self, session_id: &str, agent: &str) -> PathBuf {
        let dir = self.projects.join(session_id).join("subagents");
        create_dir_all(&dir).unwrap();
        dir.join(format!("agent-{agent}.jsonl"))
    }

    fn db_path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }
}

fn write(path: &Path, lines: &[String]) {
    let mut file = File::create(path).unwrap();
    file.write_all(lines.concat().as_bytes()).unwrap();
}

fn append(path: &Path, lines: &[String]) {
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(lines.concat().as_bytes()).unwrap();
}

fn set_mtime(path: &Path, seconds_ago: u64) {
    let file = OpenOptions::new().append(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(seconds_ago))
        .unwrap();
}

fn user(prompt_index: u64, text: &str, ts: &str) -> String {
    user_under_prompt(prompt_index, prompt_index, text, ts)
}

fn prompt_id(prompt: u64, ts: &str) -> String {
    format!("p-{}-{prompt}", &ts[..10])
}

fn user_under_prompt(prompt_index: u64, prompt: u64, text: &str, ts: &str) -> String {
    let prompt = prompt_id(prompt, ts);
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"version\":\"2.1.300\",\"cwd\":\"/work/demo\",\"promptId\":\"{prompt}\",\"turnPosition\":{{\"promptIndex\":{prompt_index},\"turnIndex\":0}},\"message\":{{\"content\":\"{text}\"}}}}\n"
    )
}

fn tool_result(prompt_index: u64, ts: &str) -> String {
    let prompt = prompt_id(prompt_index, ts);
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"promptId\":\"{prompt}\",\"turnPosition\":{{\"promptIndex\":{prompt_index},\"turnIndex\":1}},\"toolUseResult\":{{}},\"message\":{{\"content\":[{{\"type\":\"tool_result\"}}]}}}}\n"
    )
}

fn assistant(msg_id: &str, model: &str, input: u64, output: u64, ts: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"cwd\":\"/work/demo\",\"requestId\":\"r-{msg_id}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{model}\",\"usage\":{{\"input_tokens\":{input},\"output_tokens\":{output},\"cache_read_input_tokens\":{input},\"cache_creation\":{{\"ephemeral_5m_input_tokens\":7,\"ephemeral_1h_input_tokens\":3}}}}}}}}\n"
    )
}

fn subagent_user(prompt_index: u64, ts: &str) -> String {
    let prompt = prompt_id(prompt_index, ts);
    format!(
        "{{\"type\":\"user\",\"isSidechain\":true,\"timestamp\":\"{ts}\",\"promptId\":\"{prompt}\",\"message\":{{\"content\":\"do part of it\"}}}}\n"
    )
}

fn subagent_assistant(msg_id: &str, input: u64, output: u64, ts: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"isSidechain\":true,\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{HAIKU}\",\"usage\":{{\"input_tokens\":{input},\"output_tokens\":{output}}}}}}}\n"
    )
}

fn cost_state(opus_in: u64, opus_out: u64, haiku_in: u64, haiku_out: u64) -> String {
    format!(
        "{{\"type\":\"cost-state\",\"totalCostUSD\":1.0,\"modelUsage\":{{\"{OPUS}\":{{\"inputTokens\":{opus_in},\"outputTokens\":{opus_out},\"costUSD\":0.5}},\"{HAIKU}\":{{\"inputTokens\":{haiku_in},\"outputTokens\":{haiku_out},\"costUSD\":0.5}}}}}}\n"
    )
}

fn seed(home: &FakeHome) {
    write(
        &home.session_file("s-old"),
        &[
            user(0, "first look at the build", "2026-11-20T09:00:00.000Z"),
            assistant("o-1", OPUS, 100, 40, "2026-11-20T09:01:00.000Z"),
            user(1, "now fix it", "2026-11-20T09:30:00.000Z"),
            assistant("o-2", OPUS, 200, 80, "2026-11-20T09:44:00.000Z"),
            assistant("o-3", OPUS, 50, 10, "2026-11-20T09:52:00.000Z"),
        ],
    );
    set_mtime(&home.session_file("s-old"), 3_600);

    write(
        &home.session_file("s-big"),
        &[
            user(0, "plan the migration", "2026-11-29T10:00:00.000Z"),
            assistant("b-1", OPUS, 1_000, 300, "2026-11-29T10:02:00.000Z"),
            tool_result(0, "2026-11-29T10:03:00.000Z"),
            assistant("b-2", OPUS, 1_200, 400, "2026-11-29T10:14:00.000Z"),
            assistant("b-3", OPUS, 900, 100, "2026-11-29T10:31:00.000Z"),
            "{not json at all\n".to_string(),
            cost_state(3_500, 900, 0, 0),
            user(1, "spawn a helper", "2026-11-29T10:40:00.000Z"),
            assistant("b-4", OPUS, 700, 200, "2026-11-29T10:41:00.000Z"),
            tool_result(1, "2026-11-29T10:58:00.000Z"),
            assistant("b-5", OPUS, 600, 150, "2026-11-29T11:16:00.000Z"),
            user(2, "đổi tên module này 改名", "2026-11-29T12:00:00.000Z"),
            assistant("b-6", OPUS, 500, 120, "2026-11-29T12:00:30.000Z"),
            assistant("b-6", OPUS, 500, 180, "2026-11-29T12:00:31.000Z"),
            cost_state(6_000, 1_800, 900, 90),
            user(3, "last check", "2026-11-29T13:10:00.000Z"),
            assistant("b-7", OPUS, 300, 60, "2026-11-29T13:12:00.000Z"),
        ],
    );
    write(
        &home.subagent_file("s-big", "a1"),
        &[
            subagent_user(1, "2026-11-29T10:42:00.000Z"),
            subagent_assistant("h-1", 400, 40, "2026-11-29T10:43:00.000Z"),
            subagent_assistant("h-2", 300, 30, "2026-11-29T10:50:00.000Z"),
        ],
    );
    set_mtime(&home.subagent_file("s-big", "a1"), 60);
    set_mtime(&home.session_file("s-big"), 60);
}

fn rows(conn: &rusqlite::Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn.prepare(sql).unwrap();
    let columns = stmt.column_count();
    stmt.query_map([], |row| {
        let mut cells = Vec::with_capacity(columns);
        for i in 0..columns {
            let cell: rusqlite::types::Value = row.get(i)?;
            cells.push(format!("{cell:?}"));
        }
        Ok(cells.join("|"))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn data_dump(index: &Index) -> Vec<String> {
    let conn = index.conn();
    let mut out = rows(
        conn,
        "SELECT agent, session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_5m, cache_creation_1h,
                duration_ms, active_duration_ms, prompt_line, cwd, project_root, is_protected,
                turn_start_ms, f.value, reader_version
         FROM turn_aggregates JOIN journal_text f ON f.id = data_folder_ref
         ORDER BY turn_id, model, is_subagent, is_long_context, block_start_utc;",
    );
    out.extend(rows(
        conn,
        "SELECT j.message_id, j.request_id, s.value, t.value, p.value, m.value, j.is_subagent,
                j.input_tokens, j.output_tokens, j.cache_read_tokens, j.cache_creation_5m,
                j.cache_creation_1h, j.timestamp, j.block_start_utc
         FROM request_journal j
         JOIN journal_text s ON s.id = j.session_ref
         JOIN journal_text t ON t.id = j.turn_ref
         LEFT JOIN journal_text p ON p.id = j.prompt_ref
         JOIN journal_text m ON m.id = j.model_ref
         ORDER BY j.message_id;",
    ));
    out.extend(rows(
        conn,
        "SELECT path, size, offset FROM file_cursor ORDER BY path;",
    ));
    out
}

fn full_dump(index: &Index) -> Vec<String> {
    let mut out = data_dump(index);
    out.extend(rows(
        index.conn(),
        "SELECT agent, version, sessions_without_usage, malformed_lines FROM format_health ORDER BY agent, version;",
    ));
    out.extend(rows(
        index.conn(),
        "SELECT data_folder, file, line, kind FROM read_errors ORDER BY id;",
    ));
    out.extend(rows(
        index.conn(),
        "SELECT agent, session_id, version, has_turns, has_usage FROM format_sessions ORDER BY agent, session_id;",
    ));
    out.extend(rows(
        index.conn(),
        "SELECT path, read_errors_total FROM data_folders ORDER BY path;",
    ));
    out.extend(day_dump(index));
    out
}

fn day_dump(index: &Index) -> Vec<String> {
    rows(
        index.conn(),
        "SELECT 'day', turn_id, model, is_subagent, day_start_utc, block_start_utc, input_tokens,
                output_tokens, duration_ms, active_duration_ms
         FROM turn_days
         ORDER BY turn_id, model, is_subagent, day_start_utc, block_start_utc;",
    )
}

fn assert_same(actual: &[String], expected: &[String], label: &str) {
    let missing: Vec<&String> = expected
        .iter()
        .filter(|row| !actual.contains(row))
        .collect();
    let extra: Vec<&String> = actual
        .iter()
        .filter(|row| !expected.contains(row))
        .collect();
    assert!(
        missing.is_empty() && extra.is_empty() && actual.len() == expected.len(),
        "{label}\nmissing: {missing:#?}\nextra: {extra:#?}"
    );
}

fn whole_file_dump(home: &FakeHome) -> Vec<String> {
    let mut index = Index::open(&home.db_path("whole.db")).unwrap();
    ingest_claude_folder_chunked(&mut index, &home.claude_dir, WHOLE_FILE).unwrap();
    full_dump(&index)
}

#[test]
fn chunked_reads_build_the_same_index_as_whole_file_reads() {
    let home = FakeHome::new();
    seed(&home);
    let expected = whole_file_dump(&home);
    assert!(expected.iter().any(|row| row.contains(":background:")));
    assert!(expected.iter().any(|row| row.contains("s-big:t0")));

    for chunk_bytes in [1, 97, 400, 1_500] {
        let mut index = Index::open(&home.db_path(&format!("chunk-{chunk_bytes}.db"))).unwrap();
        ingest_claude_folder_chunked(&mut index, &home.claude_dir, chunk_bytes).unwrap();
        assert_same(
            &full_dump(&index),
            &expected,
            &format!("chunk of {chunk_bytes} bytes"),
        );
    }
}

fn seed_prompt_over_two_turns(home: &FakeHome) {
    write(
        &home.session_file("s-span"),
        &[
            user(0, "start the review", "2026-11-28T09:00:00.000Z"),
            assistant("s-1", OPUS, 300, 90, "2026-11-28T09:01:00.000Z"),
            tool_result(0, "2026-11-28T09:20:00.000Z"),
            assistant("s-2", OPUS, 400, 120, "2026-11-28T09:30:00.000Z"),
            user_under_prompt(1, 0, "the helper finished", "2026-11-28T10:00:00.000Z"),
            assistant("s-3", OPUS, 200, 60, "2026-11-28T10:01:00.000Z"),
            tool_result(1, "2026-11-28T10:02:00.000Z"),
            assistant("s-4", OPUS, 100, 30, "2026-11-28T10:03:00.000Z"),
        ],
    );
    write(
        &home.subagent_file("s-span", "a2"),
        &[
            subagent_user(0, "2026-11-28T09:05:00.000Z"),
            subagent_assistant("sh-1", 500, 50, "2026-11-28T09:06:00.000Z"),
            subagent_assistant("sh-2", 600, 60, "2026-11-28T09:15:00.000Z"),
        ],
    );
}

#[test]
fn a_subagent_joins_the_first_turn_of_a_prompt_that_spans_several_turns() {
    let home = FakeHome::new();
    seed_prompt_over_two_turns(&home);
    let expected = whole_file_dump(&home);
    let subagent_rows: Vec<&String> = expected
        .iter()
        .filter(|row| row.contains("sh-") || row.contains(HAIKU))
        .collect();
    assert_eq!(subagent_rows.len(), 5, "{subagent_rows:#?}");
    assert!(
        subagent_rows.iter().all(|row| row.contains("s-span:t0")),
        "{subagent_rows:#?}"
    );

    for chunk_bytes in [1, 97, 400, 900] {
        let mut index = Index::open(&home.db_path(&format!("span-{chunk_bytes}.db"))).unwrap();
        ingest_claude_folder_chunked(&mut index, &home.claude_dir, chunk_bytes).unwrap();
        assert_same(
            &full_dump(&index),
            &expected,
            &format!("chunk of {chunk_bytes} bytes"),
        );
    }
}

struct CutSink<'i, 'p> {
    index: &'i mut Index,
    writer: ScanWriter<'p>,
    chunks_left: usize,
}

impl ScanSink for CutSink<'_, '_> {
    fn cursor(&mut self, path: &str) -> anyhow::Result<Option<FileCursor>> {
        self.index.get_cursor(path)
    }

    fn push(&mut self, item: ScanItem) -> anyhow::Result<()> {
        if matches!(item, ScanItem::Chunk(_)) {
            if self.chunks_left == 0 {
                bail!("scan cut off");
            }
            self.chunks_left -= 1;
        }
        self.writer.apply(self.index, item)?;
        Ok(())
    }
}

#[test]
fn a_scan_cut_off_mid_file_resumes_without_losing_or_doubling_anything() {
    let home = FakeHome::new();
    seed(&home);
    let mut whole = Index::open(&home.db_path("whole.db")).unwrap();
    ingest_claude_folder_chunked(&mut whole, &home.claude_dir, WHOLE_FILE).unwrap();
    let expected = data_dump(&whole);

    for cut_after in [1, 3, 5, 8, 13] {
        let mut index = Index::open(&home.db_path(&format!("cut-{cut_after}.db"))).unwrap();
        let dirs = [home.claude_dir.clone()];
        let plan = plan_scan(&mut index, &dirs).unwrap();
        let mut sink = CutSink {
            index: &mut index,
            writer: ScanWriter::new(&plan),
            chunks_left: cut_after,
        };
        let cut = plan
            .sessions
            .iter()
            .try_for_each(|session| parse_session(&plan, session, &OsFileSystem, 120, &mut sink));
        assert!(cut.is_err(), "cut after {cut_after} chunks");

        ingest_claude_folder_chunked(&mut index, &home.claude_dir, 120).unwrap();
        assert_same(
            &data_dump(&index),
            &expected,
            &format!("cut after {cut_after} chunks"),
        );
    }
}

struct CollectSink<'i> {
    index: &'i Index,
    items: Vec<ScanItem>,
}

impl ScanSink for CollectSink<'_> {
    fn cursor(&mut self, path: &str) -> anyhow::Result<Option<FileCursor>> {
        self.index.get_cursor(path)
    }

    fn push(&mut self, item: ScanItem) -> anyhow::Result<()> {
        self.items.push(item);
        Ok(())
    }
}

#[test]
fn a_chunk_read_before_another_writer_moved_the_cursor_is_dropped() {
    let home = FakeHome::new();
    seed(&home);
    let mut index = Index::open(&home.db_path("index.db")).unwrap();
    let dirs = [home.claude_dir.clone()];
    let plan = plan_scan(&mut index, &dirs).unwrap();
    let mut late = CollectSink {
        index: &index,
        items: Vec::new(),
    };
    for session in &plan.sessions {
        parse_session(&plan, session, &OsFileSystem, 200, &mut late).unwrap();
    }
    let late_items = late.items;
    assert!(
        late_items
            .iter()
            .filter(|item| matches!(item, ScanItem::Chunk(_)))
            .count()
            > 3
    );

    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();
    let after_first_writer = full_dump(&index);

    let mut writer = ScanWriter::new(&plan);
    for item in late_items {
        writer.apply(&mut index, item).unwrap();
    }
    assert_eq!(full_dump(&index), after_first_writer);
    assert_eq!(after_first_writer, whole_file_dump(&home));
}

fn run_child(home: &FakeHome, db: &Path) -> Vec<(String, String)> {
    run_child_with(home, db, &[])
}

fn run_child_with(home: &FakeHome, db: &Path, flags: &[&str]) -> Vec<(String, String)> {
    let output = Command::new(env!("CARGO_BIN_EXE_lumeter"))
        .arg(SCAN_COMMAND)
        .arg("--index")
        .arg(db)
        .args(flags)
        .arg(&home.claude_dir)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let (kind, value) = line.split_once(' ').unwrap();
            (kind.to_string(), value.to_string())
        })
        .collect()
}

#[test]
fn the_scan_child_reports_files_and_progress_and_writes_the_same_index() {
    let home = FakeHome::new();
    seed(&home);
    let db = home.db_path("child.db");
    Index::open(&db).unwrap();

    let lines = run_child(&home, &db);
    let total: u64 = lines[0].1.parse().unwrap();
    assert_eq!(lines[0].0, "total");
    let on_disk: u64 = [
        home.session_file("s-old"),
        home.session_file("s-big"),
        home.subagent_file("s-big", "a1"),
    ]
    .iter()
    .map(|p| fs::metadata(p).unwrap().len())
    .sum();
    assert_eq!(total, on_disk);
    let files: Vec<&str> = lines
        .iter()
        .filter(|(kind, _)| kind == "file")
        .map(|(_, path)| path.as_str())
        .collect();
    assert_eq!(
        files,
        [
            home.subagent_file("s-big", "a1").to_string_lossy().as_ref(),
            home.session_file("s-big").to_string_lossy().as_ref(),
            home.session_file("s-old").to_string_lossy().as_ref(),
        ]
    );
    let last_progress = lines.iter().rev().find(|(kind, _)| kind == "progress");
    assert_eq!(
        last_progress.map(|(_, v)| v.as_str()),
        Some(total.to_string().as_str())
    );

    let index = Index::open(&db).unwrap();
    assert_eq!(full_dump(&index), whole_file_dump(&home));

    let again = run_child(&home, &db);
    assert_eq!(again, [("total".to_string(), "0".to_string())]);
    assert_eq!(
        full_dump(&Index::open(&db).unwrap()),
        whole_file_dump(&home)
    );
}

fn seed_big_sessions(home: &FakeHome) {
    seed(home);
    let output = "x".repeat(5 * 1024 * 1024);
    for session in 1..9u64 {
        let id = format!("s-wide-{session}");
        let hour = 10 + session;
        let lines = [
            user(
                0,
                "read it all",
                &format!("2026-11-2{session}T{hour}:00:00.000Z"),
            ),
            format!("{{\"type\":\"progress\",\"output\":\"{output}\"}}\n"),
            assistant(
                &format!("w-{session}-1"),
                OPUS,
                100 + session,
                20,
                &format!("2026-11-2{session}T{hour}:05:00.000Z"),
            ),
            assistant(
                &format!("w-{session}-1"),
                OPUS,
                100 + session,
                70,
                &format!("2026-11-2{session}T{hour}:05:01.000Z"),
            ),
            assistant(
                &format!("w-{session}-2"),
                HAIKU,
                30,
                10,
                &format!("2026-11-2{session}T{hour}:40:00.000Z"),
            ),
        ];
        write(&home.session_file(&id), &lines);
        write(
            &home.subagent_file(&id, "w"),
            &[
                subagent_user(0, &format!("2026-11-2{session}T{hour}:01:00.000Z")),
                subagent_assistant(
                    &format!("ws-{session}"),
                    40,
                    4,
                    &format!("2026-11-2{session}T{hour}:02:00.000Z"),
                ),
            ],
        );
    }
}

#[test]
fn a_big_scan_on_several_parsers_writes_the_same_index_as_one_parser() {
    let home = FakeHome::new();
    seed_big_sessions(&home);
    let (several, one) = (home.db_path("several.db"), home.db_path("one.db"));

    let several_lines = run_child(&home, &several);
    let one_lines = run_child_with(&home, &one, &["--one-parser"]);

    let named = |lines: &[(String, String)]| lines.iter().filter(|(k, _)| k == "file").count();
    assert_eq!((named(&several_lines), named(&one_lines)), (0, 19));
    assert_eq!(several_lines.first(), one_lines.first());
    assert_eq!(several_lines.last(), one_lines.last());
    assert_same(
        &full_dump(&Index::open(&several).unwrap()),
        &full_dump(&Index::open(&one).unwrap()),
        "several parsers",
    );
}

#[test]
fn the_app_and_the_child_over_the_same_files_count_nothing_twice() {
    let home = FakeHome::new();
    seed(&home);
    let expected = whole_file_dump(&home);

    for round in 0..6 {
        let db = home.db_path(&format!("race-{round}.db"));
        let mut index = Index::open(&db).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_lumeter"))
            .arg(SCAN_COMMAND)
            .arg("--index")
            .arg(&db)
            .arg(&home.claude_dir)
            .stdout(std::process::Stdio::null())
            .spawn();
        let mut child = child.unwrap();
        ingest_claude_folder_chunked(&mut index, &home.claude_dir, 150 * (round + 1)).unwrap();
        assert!(child.wait().unwrap().success());
        ingest_claude_folder(&mut index, &home.claude_dir).unwrap();
        assert_same(&full_dump(&index), &expected, &format!("round {round}"));
    }
}

#[test]
fn sessions_are_planned_newest_first_with_subagent_files_before_the_main_file() {
    let home = FakeHome::new();
    seed(&home);
    write(
        &home.session_file("s-mid"),
        &[
            user(0, "middle", "2026-11-25T09:00:00.000Z"),
            assistant("m-1", OPUS, 10, 5, "2026-11-25T09:01:00.000Z"),
        ],
    );
    set_mtime(&home.session_file("s-mid"), 600);

    let mut index = Index::open(&home.db_path("plan.db")).unwrap();
    let plan = plan_scan(&mut index, std::slice::from_ref(&home.claude_dir)).unwrap();
    let order: Vec<&str> = plan
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert_eq!(order, ["s-big", "s-mid", "s-old"]);
    let big_files: Vec<bool> = plan.sessions[0]
        .files
        .iter()
        .map(|f| f.is_subagent)
        .collect();
    assert_eq!(big_files, [true, false]);
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn session_ids(index: &Index) -> Vec<String> {
    rows(
        index.conn(),
        "SELECT DISTINCT session_id FROM turn_aggregates ORDER BY session_id;",
    )
}

#[test]
fn a_file_that_crashes_the_scan_three_times_is_skipped_until_it_changes() {
    let home = FakeHome::new();
    seed(&home);
    let crashing = home.session_file("s-old");
    let runs = home.temp.path().join("runs");
    let exe = script(
        home.temp.path(),
        "crashing-scan",
        &format!(
            "echo run >> '{runs}'\nif [ $(wc -l < '{runs}') -gt 3 ]; then echo 'total 0'; exit 0; fi\necho 'total 10'\necho 'file {file}'\nexit 3",
            runs = runs.display(),
            file = crashing.display()
        ),
    );
    let db = home.db_path("crash.db");
    let (events, received) = channel();
    let mut handle = spawn_ingest_thread(
        db.clone(),
        vec![home.claude_dir.clone()],
        exe,
        move |event| {
            let _ = events.send(event);
        },
    );
    let mut scan_ended = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        match received.recv_timeout(Duration::from_millis(200)) {
            Ok(IngestEvent::Scan(None)) => scan_ended = true,
            Ok(IngestEvent::IndexChanged) if scan_ended => break,
            _ => {}
        }
    }
    handle.stop();
    assert!(scan_ended);
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 4);

    let mut index = Index::open(&db).unwrap();
    let crashing_path = crashing.to_string_lossy().to_string();
    assert!(index.scan_skips().unwrap().contains_key(&crashing_path));
    let errors = rows(index.conn(), "SELECT file, kind FROM read_errors;");
    assert!(
        errors
            .iter()
            .any(|row| row.contains(&crashing_path) && row.contains(SKIPPED_AFTER_CRASHES))
    );
    assert_eq!(session_ids(&index), ["Text(\"s-big\")"]);

    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();
    assert_eq!(session_ids(&index), ["Text(\"s-big\")"]);

    append(
        &crashing,
        &[assistant("o-4", OPUS, 5, 5, "2026-11-20T10:00:00.000Z")],
    );
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();
    assert_eq!(session_ids(&index), ["Text(\"s-big\")", "Text(\"s-old\")"]);
}

#[test]
fn a_crash_that_names_no_file_is_run_again_with_one_parser() {
    let home = FakeHome::new();
    seed(&home);
    let crashing = home.session_file("s-old");
    let runs = home.temp.path().join("runs");
    let exe = script(
        home.temp.path(),
        "crashing-scan",
        &format!(
            "echo \"$*\" >> '{runs}'\necho 'total 10'\nif [ $(wc -l < '{runs}') -gt 4 ]; then exit 0; fi\ncase \"$*\" in *--one-parser*) echo 'file {file}';; esac\nexit 3",
            runs = runs.display(),
            file = crashing.display()
        ),
    );
    let db = home.db_path("crash.db");
    let (events, received) = channel();
    let mut handle = spawn_ingest_thread(db.clone(), vec![home.claude_dir], exe, move |event| {
        let _ = events.send(event);
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut scan_ended = false;
    while !scan_ended && Instant::now() < deadline {
        scan_ended = matches!(
            received.recv_timeout(Duration::from_millis(200)),
            Ok(IngestEvent::Scan(None))
        );
    }
    handle.stop();
    assert!(scan_ended);

    let with_one_parser: Vec<bool> = fs::read_to_string(&runs)
        .unwrap()
        .lines()
        .map(|arguments| arguments.contains("--one-parser"))
        .collect();
    assert_eq!(with_one_parser, [false, true, true, true, true]);
    let index = Index::open(&db).unwrap();
    assert!(
        index
            .scan_skips()
            .unwrap()
            .contains_key(crashing.to_string_lossy().as_ref())
    );
}

#[test]
fn stopping_the_app_stops_a_running_scan() {
    let home = FakeHome::new();
    seed(&home);
    let pid_file = home.temp.path().join("pid");
    let exe = script(
        home.temp.path(),
        "slow-scan",
        &format!("echo $$ > '{}'\nexec sleep 30", pid_file.display()),
    );
    let mut handle =
        spawn_ingest_thread(home.db_path("stop.db"), vec![home.claude_dir], exe, |_| {});
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pid_file.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = fs::read_to_string(&pid_file).unwrap().trim().to_string();

    let started = Instant::now();
    handle.stop();
    assert!(started.elapsed() < Duration::from_secs(3));
    let alive = Command::new("kill")
        .args(["-0", &pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(!alive);
}

#[test]
fn the_query_thread_answers_once_the_index_appears_after_it_started() {
    use lumeter::query::{QueryRequest, QueryResponse, QuerySlot, spawn_query_thread};
    use std::sync::Arc;

    let home = FakeHome::new();
    let db = home.db_path("late.db");
    let slot = Arc::new(QuerySlot::new());
    let (sender, receiver) = channel();
    let handle = spawn_query_thread(db.clone(), slot.clone(), move |response| {
        let _ = sender.send(response);
    });

    slot.request(QueryRequest::TodayCost);
    assert!(receiver.recv_timeout(Duration::from_millis(300)).is_err());

    drop(Index::open(&db).unwrap());
    slot.request(QueryRequest::TodayCost);
    let answer = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("an answer once the index exists");
    assert!(matches!(answer, QueryResponse::Tray(_)));

    slot.stop();
    handle.join().unwrap();
}

#[test]
fn a_side_request_is_answered_next_to_the_page_request() {
    use lumeter::query::{Filter, QueryRequest, QueryResponse, QuerySlot, spawn_query_thread};
    use std::sync::Arc;

    let home = FakeHome::new();
    seed(&home);
    let db = home.db_path("side.db");
    let mut index = Index::open(&db).unwrap();
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();
    drop(index);

    let slot = Arc::new(QuerySlot::new());
    let (sender, receiver) = channel();
    let handle = spawn_query_thread(db, slot.clone(), move |response| {
        let _ = sender.send(response);
    });
    slot.request(QueryRequest::TodayCost);
    slot.request_side(QueryRequest::Live {
        claude_dirs: vec![home.claude_dir.clone()],
        filter: Filter::default(),
    });

    let mut answers = Vec::new();
    while answers.len() < 2 {
        answers.push(
            receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("two answers"),
        );
    }
    assert!(answers.iter().any(|a| matches!(a, QueryResponse::Tray(_))));
    assert!(answers.iter().any(|a| matches!(a, QueryResponse::Live(_))));

    slot.stop();
    handle.join().unwrap();
}

fn codex_rollout(codex: &Path, thread: &str) -> PathBuf {
    let dir = codex.join("sessions").join("2026").join("11").join("28");
    create_dir_all(&dir).unwrap();
    let path = dir.join(format!("rollout-2026-11-28T10-00-00-{thread}.jsonl"));
    let meta = format!(
        "{{\"timestamp\":\"2026-11-28T10:00:00.000Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{thread}\",\"session_id\":\"{thread}\",\"cwd\":\"/work/demo\",\"cli_version\":\"0.171.0\",\"source\":\"cli\"}}}}\n"
    );
    write(&path, &[meta]);
    path
}

fn claude_session(claude_dir: &Path, session_id: &str, seconds_ago: u64) {
    let projects = claude_dir.join("projects").join("-work-demo");
    create_dir_all(&projects).unwrap();
    let path = projects.join(format!("{session_id}.jsonl"));
    write(
        &path,
        &[
            user(0, "look", "2026-11-28T09:00:00.000Z"),
            assistant(
                &format!("{session_id}-m"),
                OPUS,
                10,
                5,
                "2026-11-28T09:01:00.000Z",
            ),
        ],
    );
    set_mtime(&path, seconds_ago);
}

#[test]
fn agents_are_merged_newest_first_while_each_agent_keeps_its_folder_order() {
    let home = FakeHome::new();
    let first = home.temp.path().join(".claude");
    let second = home.temp.path().join(".claude-work");
    let codex = home.temp.path().join(".codex");
    claude_session(&first, "a-hour", 3_600);
    claude_session(&first, "a-two-days", 2 * 86_400);
    claude_session(&second, "b-ten-minutes", 600);
    let thread = "019a0000-0000-7000-8000-0000000000c1";
    set_mtime(&codex_rollout(&codex, thread), 86_400);

    let mut index = Index::open(&home.db_path("merge.db")).unwrap();
    let plan = plan_scan(&mut index, &[first, second, codex]).unwrap();
    let order: Vec<&str> = plan
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();

    assert_eq!(order, ["a-hour", thread, "a-two-days", "b-ten-minutes"]);
}

#[test]
fn a_batch_of_chunks_is_hidden_until_its_commit_and_then_matches_a_plain_scan() {
    let home = FakeHome::new();
    seed(&home);
    let mut unbatched = Index::open(&home.db_path("unbatched.db")).unwrap();
    ingest_claude_folder(&mut unbatched, &home.claude_dir).unwrap();
    let expected = full_dump(&unbatched);

    let db = home.db_path("batched.db");
    let mut index = Index::open(&db).unwrap();
    let dirs = [home.claude_dir.clone()];
    let plan = plan_scan(&mut index, &dirs).unwrap();
    let mut collected = CollectSink {
        index: &index,
        items: Vec::new(),
    };
    for session in &plan.sessions {
        parse_session(&plan, session, &OsFileSystem, 200, &mut collected).unwrap();
    }
    let items = collected.items;
    let before_commit = full_dump(&Index::open(&home.db_path("empty.db")).unwrap());
    let reader = Index::open(&db).unwrap();

    index.begin_batch().unwrap();
    let mut writer = ScanWriter::new(&plan);
    for item in items {
        writer.apply(&mut index, item).unwrap();
    }
    assert_same(&full_dump(&reader), &before_commit, "before the commit");
    assert_eq!(day_dump(&index), Vec::<String>::new());
    index.commit_batch().unwrap();
    assert_ne!(day_dump(&reader), Vec::<String>::new());

    assert_same(&full_dump(&reader), &expected, "seen by another connection");
    assert_same(&full_dump(&index), &expected, "batched");
}
