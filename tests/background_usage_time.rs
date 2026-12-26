use lumeter::index::Index;
use lumeter::ingest::ingest_claude_folder;
use lumeter::source::claude::parser::parse_iso_timestamp;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const OPUS: &str = "claude-opus-5-5";
const BLOCK_MS: i64 = 900_000;
const YEAR_2000_MS: i64 = 946_684_800_000;

struct FakeHome {
    _temp: TempDir,
    claude_dir: PathBuf,
    projects: PathBuf,
}

impl FakeHome {
    fn new() -> Self {
        let temp_dir = tempfile::tempdir().unwrap();
        let claude_dir = temp_dir.path().join(".claude");
        let project_dir = claude_dir.join("projects").join("sample-project");
        create_dir_all(&project_dir).unwrap();
        Self {
            _temp: temp_dir,
            claude_dir,
            projects: project_dir,
        }
    }

    fn session_file(&self, session_id: &str) -> PathBuf {
        self.projects.join(format!("{session_id}.jsonl"))
    }

    fn subagent_file(&self, session_id: &str) -> PathBuf {
        let dir = self.projects.join(session_id).join("subagents");
        create_dir_all(&dir).unwrap();
        dir.join("agent-a1.jsonl")
    }

    fn write(path: &Path, lines: &[String]) {
        let mut file = File::create(path).unwrap();
        file.write_all(lines.concat().as_bytes()).unwrap();
    }

    fn append(path: &Path, lines: &[String]) {
        let mut file = OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(lines.concat().as_bytes()).unwrap();
    }
}

fn user(prompt_index: u64, ts: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"promptId\":\"p-{prompt_index}-{ts}\",\"turnPosition\":{{\"promptIndex\":{prompt_index},\"turnIndex\":0}},\"message\":{{\"content\":\"prompt {prompt_index}\"}}}}\n"
    )
}

fn assistant(msg_id: &str, input: u64, output: u64, ts: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":{input},\"output_tokens\":{output}}}}}}}\n"
    )
}

fn subagent_assistant(msg_id: &str, input: u64, output: u64, ts: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"isSidechain\":true,\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":{input},\"output_tokens\":{output}}}}}}}\n"
    )
}

fn system(ts: &str) -> String {
    format!("{{\"type\":\"system\",\"timestamp\":\"{ts}\"}}\n")
}

fn cost_state(input: u64, output: u64) -> String {
    format!(
        "{{\"type\":\"cost-state\",\"startTime\":0,\"totalCostUSD\":1.0,\"modelUsage\":{{\"{OPUS}\":{{\"inputTokens\":{input},\"outputTokens\":{output},\"costUSD\":1.0}}}}}}\n"
    )
}

fn block_of(ts: &str) -> i64 {
    let ms = parse_iso_timestamp(ts).unwrap();
    (ms / BLOCK_MS) * BLOCK_MS
}

fn background_rows(index: &Index, session_id: &str) -> BTreeMap<i64, (u64, u64)> {
    let mut stmt = index
        .conn()
        .prepare(
            "SELECT block_start_utc, SUM(input_tokens), SUM(output_tokens)
             FROM turn_aggregates
             WHERE session_id = ?1 AND turn_id LIKE '%:background:%'
             GROUP BY block_start_utc;",
        )
        .unwrap();
    stmt.query_map([session_id], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn background_total(index: &Index, session_id: &str) -> (u64, u64) {
    background_rows(index, session_id)
        .values()
        .fold((0, 0), |(i, o), (bi, bo)| (i + bi, o + bo))
}

fn rows_before_2000(index: &Index) -> u64 {
    index
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM turn_aggregates
             WHERE turn_id LIKE '%:background:%' AND block_start_utc < ?1;",
            [YEAR_2000_MS],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn cost_state_counts_in_the_period_of_the_line_before_it() {
    let home = FakeHome::new();
    FakeHome::write(
        &home.session_file("s-1"),
        &[
            user(0, "2026-11-24T10:00:00.000Z"),
            assistant("m-1", 100, 50, "2026-11-24T10:05:00.000Z"),
            system("2026-11-24T10:20:00.000Z"),
            cost_state(400, 250),
            user(1, "2026-11-24T13:00:00.000Z"),
        ],
    );

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();

    let rows = background_rows(&index, "s-1");
    assert_eq!(
        rows,
        BTreeMap::from([(block_of("2026-11-24T10:20:00.000Z"), (300, 200))])
    );
    assert_eq!(rows_before_2000(&index), 0);
}

#[test]
fn cost_state_with_no_earlier_time_uses_the_next_line() {
    let home = FakeHome::new();
    FakeHome::write(
        &home.session_file("s-1"),
        &[
            cost_state(300, 100),
            user(0, "2026-11-24T11:40:00.000Z"),
            assistant("m-1", 100, 50, "2026-11-24T11:41:00.000Z"),
        ],
    );

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();

    let rows = background_rows(&index, "s-1");
    assert_eq!(
        rows,
        BTreeMap::from([(block_of("2026-11-24T11:40:00.000Z"), (300, 100))])
    );
}

#[test]
fn incremental_read_starting_with_cost_state_uses_the_cursor_time() {
    let home = FakeHome::new();
    let path = home.session_file("s-1");
    FakeHome::write(
        &path,
        &[
            user(0, "2026-11-24T10:00:00.000Z"),
            assistant("m-1", 100, 50, "2026-11-24T10:35:00.000Z"),
        ],
    );
    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();

    FakeHome::append(&path, &[cost_state(160, 90)]);
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();

    assert_eq!(
        background_rows(&index, "s-1"),
        BTreeMap::from([(block_of("2026-11-24T10:35:00.000Z"), (60, 40))])
    );
}

#[test]
fn resumed_session_read_in_steps_matches_a_fresh_scan() {
    let first_run = [
        user(0, "2026-11-24T10:00:00.000Z"),
        assistant("m-1", 100, 50, "2026-11-24T10:01:00.000Z"),
        cost_state(150, 80),
    ];
    let second_run = [
        user(1, "2026-11-24T12:00:00.000Z"),
        assistant("m-2", 40, 20, "2026-11-24T12:01:00.000Z"),
        cost_state(230, 130),
    ];

    let stepped = FakeHome::new();
    let stepped_path = stepped.session_file("s-1");
    FakeHome::write(&stepped_path, &first_run);
    let mut stepped_index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut stepped_index, &stepped.claude_dir).unwrap();
    FakeHome::append(&stepped_path, &second_run);
    ingest_claude_folder(&mut stepped_index, &stepped.claude_dir).unwrap();

    let fresh = FakeHome::new();
    FakeHome::write(
        &fresh.session_file("s-1"),
        &[first_run.as_slice(), second_run.as_slice()].concat(),
    );
    let mut fresh_index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut fresh_index, &fresh.claude_dir).unwrap();

    let expected = BTreeMap::from([
        (block_of("2026-11-24T10:01:00.000Z"), (50, 30)),
        (block_of("2026-11-24T12:01:00.000Z"), (40, 30)),
    ]);
    assert_eq!(background_rows(&fresh_index, "s-1"), expected);
    assert_eq!(background_rows(&stepped_index, "s-1"), expected);
}

#[test]
fn file_without_timestamps_uses_the_session_last_activity() {
    let home = FakeHome::new();
    FakeHome::write(&home.session_file("s-1"), &[cost_state(500, 300)]);
    FakeHome::write(
        &home.subagent_file("s-1"),
        &[subagent_assistant(
            "m-1",
            100,
            50,
            "2026-11-24T12:05:00.000Z",
        )],
    );

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();

    assert_eq!(
        background_rows(&index, "s-1"),
        BTreeMap::from([(block_of("2026-11-24T12:05:00.000Z"), (400, 250))])
    );
}

#[test]
fn session_without_any_time_uses_the_file_mtime() {
    let home = FakeHome::new();
    let path = home.session_file("s-1");
    FakeHome::write(&path, &[cost_state(500, 300)]);
    let mtime_ms = fs::metadata(&path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mtime_block = (i64::try_from(mtime_ms).unwrap() * 1000 / BLOCK_MS) * BLOCK_MS;

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();

    assert_eq!(
        background_rows(&index, "s-1"),
        BTreeMap::from([(mtime_block, (500, 300))])
    );
}

fn reopen_as_v7(db_path: &Path) -> Index {
    let index = Index::open(db_path).unwrap();
    index
        .conn()
        .execute_batch(concat!(
            include_str!("legacy/downgrade_to_v21.sql"),
            "PRAGMA user_version = 7;"
        ))
        .unwrap();
    drop(index);
    Index::open(db_path).unwrap()
}

#[test]
fn reread_after_reader_upgrade_matches_a_fresh_scan() {
    let home = FakeHome::new();
    FakeHome::write(
        &home.session_file("s-1"),
        &[
            user(0, "2026-11-24T10:00:00.000Z"),
            assistant("m-1", 100, 50, "2026-11-24T10:01:00.000Z"),
            cost_state(150, 80),
            user(1, "2026-11-24T12:00:00.000Z"),
            assistant("m-2", 40, 20, "2026-11-24T12:01:00.000Z"),
            cost_state(230, 130),
        ],
    );
    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("index.db");

    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();
    let fresh = background_rows(&index, "s-1");
    index
        .conn()
        .execute_batch(
            "UPDATE turn_aggregates SET reader_version = 3;
             UPDATE request_journal SET reader_version = 3;
             UPDATE turn_aggregates SET block_start_utc = 0, input_tokens = input_tokens + 140,
                 output_tokens = output_tokens + 70
             WHERE turn_id LIKE '%:background:%';",
        )
        .unwrap();
    drop(index);

    let mut index = reopen_as_v7(&db_path);
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();

    assert_eq!(background_rows(&index, "s-1"), fresh);
    assert_eq!(background_total(&index, "s-1"), (90, 60));
    assert_eq!(rows_before_2000(&index), 0);
}

#[test]
fn session_indexed_before_cost_states_were_saved_keeps_its_run_times() {
    let first_run = [
        user(0, "2026-11-24T10:00:00.000Z"),
        assistant("m-1", 100, 50, "2026-11-24T10:01:00.000Z"),
        cost_state(150, 80),
    ];
    let second_run = [
        user(1, "2026-11-24T12:00:00.000Z"),
        assistant("m-2", 40, 20, "2026-11-24T12:01:00.000Z"),
        cost_state(230, 130),
    ];
    let home = FakeHome::new();
    let path = home.session_file("s-1");
    FakeHome::write(&path, &first_run);
    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("index.db");

    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();
    index
        .conn()
        .execute_batch(
            "DELETE FROM session_cost_states;
             UPDATE turn_aggregates SET reader_version = 6;
             UPDATE request_journal SET reader_version = 6;",
        )
        .unwrap();
    drop(index);

    FakeHome::append(&path, &second_run);
    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &home.claude_dir).unwrap();

    assert_eq!(
        background_rows(&index, "s-1"),
        BTreeMap::from([
            (block_of("2026-11-24T10:01:00.000Z"), (50, 30)),
            (block_of("2026-11-24T12:01:00.000Z"), (40, 30)),
        ])
    );
}

#[test]
fn session_whose_log_is_gone_keeps_only_its_real_background_usage() {
    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("index.db");
    let index = Index::open(&db_path).unwrap();
    let last_block = block_of("2026-11-20T18:40:00.000Z");
    index
        .conn()
        .execute(
            "INSERT INTO journal_text (value) VALUES ('/h/.claude');",
            [],
        )
        .unwrap();
    let folder_ref = index.conn().last_insert_rowid();
    index
        .conn()
        .execute(
            "INSERT INTO turn_aggregates (
                agent, session_id, turn_id, model, block_start_utc, input_tokens, output_tokens,
                cwd, project_root, data_folder_ref, reader_version
            ) VALUES
                ('Claude Code', 'gone', 'gone:t0', ?1, ?2, 1000, 400, '/w/shop', '/w/shop', ?4, 3),
                ('Claude Code', 'gone', 'gone:t1', ?1, ?3, 500, 100, '/w/shop', '/w/shop', ?4, 3),
                ('Claude Code', 'gone', 'gone:background:0', ?1, 0, 1200, 450, '/w/shop', '/w/shop', ?4, 3),
                ('Claude Code', 'gone', 'gone:background:1', ?1, 0, 400, 100, '/w/shop', '/w/shop', ?4, 3);",
            rusqlite::params![
                OPUS,
                block_of("2026-11-20T09:00:00.000Z"),
                last_block,
                folder_ref
            ],
        )
        .unwrap();
    drop(index);

    let index = reopen_as_v7(&db_path);

    assert_eq!(
        background_rows(&index, "gone"),
        BTreeMap::from([(last_block, (100, 50))])
    );
    let project: String = index
        .conn()
        .query_row(
            "SELECT project_root FROM turn_aggregates WHERE turn_id LIKE 'gone:background:%';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(project, "/w/shop");
    assert_eq!(rows_before_2000(&index), 0);
}

#[cfg(unix)]
#[test]
fn upgrades_keep_one_private_backup() {
    use std::os::unix::fs::PermissionsExt;

    let db_dir = tempfile::tempdir().unwrap();
    let db_path = db_dir.path().join("index.db");
    drop(Index::open(&db_path).unwrap());
    for old in ["v2", "v3", "v4", "v5"] {
        let path = db_dir.path().join(format!("index.db.{old}.bak"));
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    drop(reopen_as_v7(&db_path));
    drop(reopen_as_v7(&db_path));

    let backups: Vec<String> = fs::read_dir(db_dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("bak"))
        })
        .collect();
    assert_eq!(backups, ["index.db.v7.bak"]);
    let mode = fs::metadata(db_dir.path().join("index.db.v7.bak"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}
