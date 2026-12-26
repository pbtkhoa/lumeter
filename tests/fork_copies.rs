use lumeter::index::Index;
use lumeter::ingest::ingest_claude_folder_chunked;
use lumeter::price::PriceTable;
use lumeter::query::{Filter, query_live_snapshot};
use lumeter::source::claude::parser::WHOLE_FILE;
use lumeter::source::process::MockPidChecker;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const OPUS: &str = "claude-opus-5-5";
const HAIKU: &str = "claude-haiku-5-5";
const CHUNK_SIZES: [u64; 4] = [WHOLE_FILE, 1, 97, 400];

const ORIGINAL: &str = "s-original";
const FORK: &str = "s-fork";
const MID_FORK: &str = "s-mid-fork";
const EMPTY_FORK: &str = "s-empty-fork";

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

    fn db_path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn write(&self, session_id: &str, lines: &[String]) {
        let mut file = File::create(self.session_file(session_id)).unwrap();
        file.write_all(lines.concat().as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }

    fn set_age(&self, session_id: &str, seconds_ago: u64) {
        let file = OpenOptions::new()
            .append(true)
            .open(self.session_file(session_id))
            .unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(seconds_ago))
            .unwrap();
    }

    fn mark_running(&self, pid: u32, session_id: &str) {
        let dir = self.claude_dir.join("sessions");
        create_dir_all(&dir).unwrap();
        let body = format!(
            "{{\"pid\":{pid},\"sessionId\":\"{session_id}\",\"cwd\":\"/work/demo\",\"status\":\"idle\"}}"
        );
        std::fs::write(dir.join(format!("{pid}.json")), body).unwrap();
    }
}

fn queue_operation(session_id: &str, ts: &str) -> String {
    format!(
        "{{\"type\":\"queue-operation\",\"operation\":\"enqueue\",\"timestamp\":\"{ts}\",\"sessionId\":\"{session_id}\"}}\n"
    )
}

fn user(prompt_index: u64, prompt_id: &str, text: &str, ts: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"cwd\":\"/work/demo\",\"promptId\":\"{prompt_id}\",\"turnPosition\":{{\"promptIndex\":{prompt_index},\"turnIndex\":0}},\"message\":{{\"content\":\"{text}\"}}}}\n"
    )
}

fn tool_result(prompt_index: u64, prompt_id: &str, ts: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"promptId\":\"{prompt_id}\",\"turnPosition\":{{\"promptIndex\":{prompt_index},\"turnIndex\":1}},\"toolUseResult\":{{}},\"message\":{{\"content\":[{{\"type\":\"tool_result\"}}]}}}}\n"
    )
}

fn assistant(msg_id: &str, input: u64, output: u64, ts: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"cwd\":\"/work/demo\",\"requestId\":\"r-{msg_id}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":{input},\"output_tokens\":{output}}}}}}}\n"
    )
}

fn cost_state(opus: (u64, u64), haiku: (u64, u64)) -> String {
    format!(
        "{{\"type\":\"cost-state\",\"totalCostUSD\":1.0,\"modelUsage\":{{\"{OPUS}\":{{\"inputTokens\":{},\"outputTokens\":{},\"costUSD\":0.5}},\"{HAIKU}\":{{\"inputTokens\":{},\"outputTokens\":{},\"costUSD\":0.5}}}}}}\n",
        opus.0, opus.1, haiku.0, haiku.1
    )
}

fn original_lines() -> Vec<String> {
    vec![
        user(0, "po-0", "plan the cache", "2026-11-20T09:00:00.050Z"),
        assistant("c-1", 100, 40, "2026-11-20T09:01:00.000Z"),
        tool_result(0, "po-0", "2026-11-20T09:02:00.000Z"),
        assistant("c-2", 120, 60, "2026-11-20T09:05:00.000Z"),
        user(1, "po-1", "now write the tests", "2026-11-20T09:30:00.000Z"),
        assistant("c-3", 200, 80, "2026-11-20T09:31:00.000Z"),
        assistant("c-4", 50, 20, "2026-11-20T09:40:00.000Z"),
    ]
}

fn seed(home: &FakeHome) {
    let copied = original_lines();
    let mut original = vec![queue_operation(ORIGINAL, "2026-11-20T09:00:00.000Z")];
    original.extend(copied.clone());
    original.extend([
        user(2, "po-2", "keep going on main", "2026-11-20T11:00:00.000Z"),
        assistant("c-5", 30, 30, "2026-11-20T11:01:00.000Z"),
        cost_state((500, 230), (400, 40)),
    ]);
    home.write(ORIGINAL, &original);

    let mut fork = copied.clone();
    fork.extend([
        queue_operation(FORK, "2026-11-20T10:00:00.000Z"),
        user(
            2,
            "pf-2",
            "try another approach",
            "2026-11-20T10:00:00.100Z",
        ),
        assistant("f-1", 300, 70, "2026-11-20T10:02:00.000Z"),
        tool_result(2, "pf-2", "2026-11-20T10:05:00.000Z"),
        assistant("f-2", 150, 90, "2026-11-20T10:20:00.000Z"),
        cost_state((450, 160), (300, 30)),
    ]);
    home.write(FORK, &fork);

    let mut mid_fork = copied[..6].to_vec();
    mid_fork.extend([
        tool_result(1, "po-1", "2026-11-20T10:30:00.000Z"),
        assistant("m-1", 80, 50, "2026-11-20T10:31:00.000Z"),
        assistant("m-2", 60, 25, "2026-11-20T10:45:00.000Z"),
        cost_state((140, 75), (0, 0)),
    ]);
    home.write(MID_FORK, &mid_fork);

    let mut empty_fork = copied[..4].to_vec();
    empty_fork.push(cost_state((0, 0), (0, 0)));
    home.write(EMPTY_FORK, &empty_fork);
}

fn forks_read_first(home: &FakeHome) {
    home.set_age(ORIGINAL, 7_200);
    for (n, fork) in [FORK, MID_FORK, EMPTY_FORK].iter().enumerate() {
        home.set_age(fork, 60 * (n as u64 + 1));
    }
}

fn original_read_first(home: &FakeHome) {
    home.set_age(ORIGINAL, 60);
    for (n, fork) in [FORK, MID_FORK, EMPTY_FORK].iter().enumerate() {
        home.set_age(fork, 7_200 + 60 * n as u64);
    }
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

fn dump(index: &Index) -> Vec<String> {
    let conn = index.conn();
    let mut out = rows(
        conn,
        "SELECT session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
                input_tokens, output_tokens, cache_read_tokens, duration_ms, active_duration_ms,
                prompt_line, project_root, turn_start_ms, reader_version
         FROM turn_aggregates ORDER BY turn_id, model, is_subagent, is_long_context, block_start_utc;",
    );
    out.extend(rows(
        conn,
        "SELECT j.message_id, s.value, t.value, p.value, j.input_tokens, j.output_tokens, j.timestamp
         FROM request_journal j
         JOIN journal_text s ON s.id = j.session_ref
         JOIN journal_text t ON t.id = j.turn_ref
         LEFT JOIN journal_text p ON p.id = j.prompt_ref
         ORDER BY j.message_id;",
    ));
    out.extend(rows(
        conn,
        "SELECT session_id, turn_id, model, day_start_utc, block_start_utc, input_tokens,
                output_tokens, duration_ms, active_duration_ms, prompt_line, turn_start_ms
         FROM turn_days ORDER BY turn_id, model, block_start_utc;",
    ));
    out
}

fn scan(home: &FakeHome, name: &str, chunk_bytes: u64) -> Index {
    let mut index = Index::open(&home.db_path(name)).unwrap();
    ingest_claude_folder_chunked(&mut index, &home.claude_dir, chunk_bytes).unwrap();
    index
}

fn assert_same(actual: &[String], expected: &[String], label: &str) {
    let missing: Vec<&String> = expected.iter().filter(|r| !actual.contains(r)).collect();
    let extra: Vec<&String> = actual.iter().filter(|r| !expected.contains(r)).collect();
    assert!(
        missing.is_empty() && extra.is_empty() && actual.len() == expected.len(),
        "{label}\nmissing: {missing:#?}\nextra: {extra:#?}"
    );
}

fn journal_owner(index: &Index, message_id: &str) -> (String, String) {
    index
        .conn()
        .query_row(
            "SELECT s.value, t.value FROM request_journal j
             JOIN journal_text s ON s.id = j.session_ref
             JOIN journal_text t ON t.id = j.turn_ref
             WHERE j.message_id = ?1;",
            [message_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

fn turn_ids(index: &Index, session_id: &str) -> Vec<String> {
    let mut stmt = index
        .conn()
        .prepare(
            "SELECT DISTINCT turn_id FROM turn_aggregates
             WHERE session_id = ?1 AND turn_id NOT LIKE '%:background:%' ORDER BY turn_id;",
        )
        .unwrap();
    stmt.query_map([session_id], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn turn_totals(index: &Index, turn_id: &str) -> (u64, u64, Option<i64>, Option<String>) {
    index
        .conn()
        .query_row(
            "SELECT SUM(output_tokens), SUM(duration_ms), MIN(turn_start_ms), MAX(prompt_line)
             FROM turn_aggregates WHERE turn_id = ?1;",
            [turn_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

fn background_output(index: &Index, session_id: &str) -> BTreeMap<String, u64> {
    let mut stmt = index
        .conn()
        .prepare(
            "SELECT model, SUM(output_tokens) FROM turn_aggregates
             WHERE session_id = ?1 AND turn_id LIKE '%:background:%' GROUP BY model;",
        )
        .unwrap();
    stmt.query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn ms(ts: &str) -> i64 {
    lumeter::source::claude::parser::parse_iso_timestamp(ts).unwrap()
}

fn assert_journal_matches_aggregates(index: &Index) {
    let from_journal = rows(
        index.conn(),
        "SELECT s.value, t.value, m.value, j.is_subagent, j.is_long_context, j.block_start_utc,
                SUM(j.input_tokens), SUM(j.output_tokens)
         FROM request_journal j
         JOIN journal_text s ON s.id = j.session_ref
         JOIN journal_text t ON t.id = j.turn_ref
         JOIN journal_text m ON m.id = j.model_ref
         GROUP BY 1, 2, 3, 4, 5, 6 ORDER BY 1, 2, 3, 4, 5, 6;",
    );
    let from_aggregates = rows(
        index.conn(),
        "SELECT session_id, turn_id, model, is_subagent, is_long_context, block_start_utc,
                SUM(input_tokens), SUM(output_tokens)
         FROM turn_aggregates
         WHERE turn_id NOT LIKE '%:background:%' AND (input_tokens > 0 OR output_tokens > 0)
         GROUP BY 1, 2, 3, 4, 5, 6 ORDER BY 1, 2, 3, 4, 5, 6;",
    );
    assert_eq!(from_journal, from_aggregates);
}

#[test]
fn copies_stay_with_the_original_in_any_read_order_and_chunk_size() {
    let home = FakeHome::new();
    seed(&home);
    forks_read_first(&home);
    let expected = dump(&scan(&home, "expected.db", WHOLE_FILE));

    for (label, order) in [
        ("forks first", forks_read_first as fn(&FakeHome)),
        ("original first", original_read_first as fn(&FakeHome)),
    ] {
        order(&home);
        for chunk_bytes in CHUNK_SIZES {
            let index = scan(&home, &format!("{label}-{chunk_bytes}.db"), chunk_bytes);
            assert_same(
                &dump(&index),
                &expected,
                &format!("{label}, chunks of {chunk_bytes} bytes"),
            );
            assert_journal_matches_aggregates(&index);
        }
    }
}

#[test]
fn copied_requests_and_turns_stay_with_the_original() {
    let home = FakeHome::new();
    seed(&home);
    forks_read_first(&home);
    let index = scan(&home, "index.db", 400);

    for message_id in ["c-1", "c-2", "c-3", "c-4"] {
        assert_eq!(
            journal_owner(&index, message_id).0,
            ORIGINAL,
            "{message_id} moved away from the original"
        );
    }
    assert_eq!(
        turn_ids(&index, ORIGINAL),
        ["s-original:t0", "s-original:t1", "s-original:t2"]
    );
    assert_eq!(turn_totals(&index, "s-original:t0").0, 100);
    assert_eq!(turn_totals(&index, "s-original:t1").0, 100);

    assert_eq!(turn_ids(&index, FORK), ["s-fork:t2"]);
    let (output, duration, start, prompt) = turn_totals(&index, "s-fork:t2");
    assert_eq!(output, 160);
    assert_eq!(start, Some(ms("2026-11-20T10:00:00.100Z")));
    assert_eq!(
        duration,
        u64::try_from(ms("2026-11-20T10:20:00.000Z") - ms("2026-11-20T10:00:00.100Z")).unwrap()
    );
    assert_eq!(prompt.as_deref(), Some("try another approach"));
}

#[test]
fn a_fork_made_mid_turn_keeps_only_its_new_requests_in_its_own_turn() {
    let home = FakeHome::new();
    seed(&home);
    forks_read_first(&home);
    let index = scan(&home, "index.db", 97);

    assert_eq!(journal_owner(&index, "c-3").0, ORIGINAL);
    assert_eq!(
        journal_owner(&index, "m-1"),
        (MID_FORK.to_string(), "s-mid-fork:t1".to_string())
    );
    assert_eq!(turn_ids(&index, MID_FORK), ["s-mid-fork:t1"]);
    let (output, duration, start, prompt) = turn_totals(&index, "s-mid-fork:t1");
    assert_eq!(output, 75);
    assert_eq!(start, Some(ms("2026-11-20T10:31:00.000Z")));
    assert_eq!(
        duration,
        u64::try_from(ms("2026-11-20T10:45:00.000Z") - ms("2026-11-20T10:31:00.000Z")).unwrap()
    );
    assert_eq!(prompt.as_deref(), Some("now write the tests"));
    assert_eq!(turn_totals(&index, "s-original:t1").0, 100);
}

#[test]
fn background_usage_of_a_fork_counts_only_its_own_process() {
    let home = FakeHome::new();
    seed(&home);
    for order in [
        forks_read_first as fn(&FakeHome),
        original_read_first as fn(&FakeHome),
    ] {
        order(&home);
        let index = scan(&home, &format!("bg-{}.db", rand_name()), 97);
        assert_eq!(
            background_output(&index, FORK),
            BTreeMap::from([(HAIKU.to_string(), 30)])
        );
        assert_eq!(
            background_output(&index, ORIGINAL),
            BTreeMap::from([(HAIKU.to_string(), 40)])
        );
        assert!(background_output(&index, MID_FORK).is_empty());
    }
}

fn rand_name() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

#[test]
fn a_fork_with_nothing_of_its_own_is_left_out_everywhere() {
    let home = FakeHome::new();
    seed(&home);
    forks_read_first(&home);
    home.mark_running(4_101, EMPTY_FORK);
    home.mark_running(4_102, FORK);
    let index = scan(&home, "index.db", 400);

    let leftovers: i64 = index
        .conn()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM turn_aggregates WHERE session_id = ?1)
                  + (SELECT COUNT(*) FROM turn_days WHERE session_id = ?1)
                  + (SELECT COUNT(*) FROM request_journal
                     WHERE session_ref = (SELECT id FROM journal_text WHERE value = ?1));",
            [EMPTY_FORK],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leftovers, 0);
    assert_eq!(index.get_summary().unwrap().sessions_count, 3);

    let mut checker = MockPidChecker::new();
    checker.add_pid(4_101, None);
    checker.add_pid(4_102, None);
    let live = query_live_snapshot(
        index.conn(),
        PriceTable::embedded(),
        std::slice::from_ref(&home.claude_dir),
        &checker,
        &Filter::default(),
        chrono::Local::now(),
    )
    .unwrap();
    let live_ids: Vec<&str> = live
        .sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert_eq!(live_ids, [FORK]);
}

#[test]
fn the_older_file_keeps_copies_when_two_forks_start_at_the_same_line() {
    let home = FakeHome::new();
    let copied = original_lines();
    let mut first = copied.clone();
    first.push(user(
        2,
        "pz-2",
        "first fork's own work",
        "2026-11-20T10:00:00.000Z",
    ));
    home.write("z-first-fork", &first);
    let mut second = copied;
    second.push(user(
        2,
        "pa-2",
        "second fork's own work",
        "2026-11-20T10:10:00.000Z",
    ));
    home.write("a-second-fork", &second);

    for (first_age, second_age) in [(7_200, 60), (60, 7_200)] {
        home.set_age("z-first-fork", first_age);
        home.set_age("a-second-fork", second_age);
        let index = scan(&home, &format!("twins-{first_age}.db"), 97);
        for message_id in ["c-1", "c-2", "c-3", "c-4"] {
            assert_eq!(journal_owner(&index, message_id).0, "z-first-fork");
        }
        assert_eq!(turn_ids(&index, "a-second-fork"), ["a-second-fork:t2"]);
    }
}

#[test]
fn a_larger_copy_moves_the_request_with_its_usage() {
    let home = FakeHome::new();
    home.write(
        ORIGINAL,
        &[
            queue_operation(ORIGINAL, "2026-11-20T09:00:00.000Z"),
            user(0, "po-0", "plan the cache", "2026-11-20T09:00:00.050Z"),
            assistant("c-1", 100, 40, "2026-11-20T09:01:00.000Z"),
        ],
    );
    home.write(
        FORK,
        &[
            user(0, "po-0", "plan the cache", "2026-11-20T09:00:00.050Z"),
            assistant("c-1", 100, 55, "2026-11-20T09:01:00.000Z"),
            user(1, "pf-1", "own work", "2026-11-20T10:00:00.000Z"),
            assistant("f-1", 10, 5, "2026-11-20T10:01:00.000Z"),
        ],
    );
    for (original_age, fork_age) in [(7_200, 60), (60, 7_200)] {
        home.set_age(ORIGINAL, original_age);
        home.set_age(FORK, fork_age);
        let index = scan(&home, &format!("larger-{original_age}.db"), 97);
        assert_eq!(
            journal_owner(&index, "c-1"),
            (FORK.to_string(), "s-fork:t0".to_string())
        );
        assert_eq!(turn_totals(&index, "s-original:t0").0, 0);
        assert_journal_matches_aggregates(&index);
    }
}

fn mark_index_as_old_reader(db_path: &Path) {
    let index = Index::open(db_path).unwrap();
    index
        .conn()
        .execute_batch(
            "UPDATE turn_aggregates SET reader_version = 4;
             UPDATE request_journal SET reader_version = 4;
             DELETE FROM session_origin;
             DELETE FROM turn_prompts;
             INSERT OR IGNORE INTO journal_text (value) VALUES ('s-fork'), ('s-fork:t0');
             UPDATE request_journal
                SET session_ref = (SELECT id FROM journal_text WHERE value = 's-fork'),
                    turn_ref = (SELECT id FROM journal_text WHERE value = 's-fork:t0')
              WHERE message_id IN ('c-1', 'c-2');",
        )
        .unwrap();
}

#[test]
fn an_index_from_the_old_reader_is_corrected_on_the_next_scan() {
    let home = FakeHome::new();
    seed(&home);
    forks_read_first(&home);
    let expected = dump(&scan(&home, "expected.db", WHOLE_FILE));

    let db_path = home.db_path("old.db");
    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder_chunked(&mut index, &home.claude_dir, 400).unwrap();
    drop(index);
    mark_index_as_old_reader(&db_path);

    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder_chunked(&mut index, &home.claude_dir, 400).unwrap();
    assert_same(&dump(&index), &expected, "old index after the next scan");
    assert_journal_matches_aggregates(&index);
}

#[test]
fn the_scan_child_rereads_forks_and_builds_the_same_index() {
    let home = FakeHome::new();
    seed(&home);
    forks_read_first(&home);
    let expected = dump(&scan(&home, "expected.db", WHOLE_FILE));

    let db_path = home.db_path("child.db");
    Index::open(&db_path).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_lumeter"))
        .arg(lumeter::ingest::SCAN_COMMAND)
        .arg("--index")
        .arg(&db_path)
        .arg(&home.claude_dir)
        .output()
        .unwrap();
    assert!(output.status.success());
    let totals: Vec<u64> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("total "))
        .map(|value| value.parse().unwrap())
        .collect();
    assert_eq!(totals.len(), 2, "a second pass rereads the forks");
    assert!(totals[1] > totals[0]);

    let index = Index::open(&db_path).unwrap();
    assert_same(&dump(&index), &expected, "scan child");
    assert!(index.sessions_to_reread().unwrap().is_empty());
}
