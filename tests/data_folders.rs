use chrono::{Local, TimeZone, Utc};
use lumeter::index::Index;
use lumeter::ingest::{Holder, ScanFolders, ingest_folders_with_fs, ingest_scan_folders};
use lumeter::price::{CostSummary, PriceTable};
use lumeter::project::{OsFileSystem, ProtectedAccess};
use lumeter::query::{
    ExportKind, ExportRequest, Filter, HeavyQuery, HeavySort, HeavyTab, PeriodSelection,
    SourcesSnapshot, hide_data_folders, query_heavy_snapshot, query_history_snapshot,
    query_live_snapshot_with_folders, query_sources_snapshot, query_today_cost, write_export,
};
use lumeter::settings::{Settings, SettingsFile};
use lumeter::source::folders::{
    DataFolder, FolderAgent, FolderOrigin, FolderSet, Launch, ListedFolder, is_gone,
};
use lumeter::source::process::MockPidChecker;
use rusqlite::{Connection, OpenFlags};
use std::fmt::Write as _;
use std::fs::{File, OpenOptions, create_dir_all};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const OPUS: &str = "claude-opus-5-5";
const CHUNK: u64 = 16 * 1024 * 1024;

struct FakeHome {
    temp: TempDir,
}

impl FakeHome {
    fn new() -> Self {
        Self {
            temp: tempfile::tempdir().unwrap(),
        }
    }

    fn home(&self) -> &Path {
        self.temp.path()
    }

    fn folder(&self, name: &str) -> PathBuf {
        let dir = self.home().join(name);
        create_dir_all(dir.join("projects")).unwrap();
        dir
    }

    fn index(&self) -> Index {
        Index::open(&self.home().join("lumeter").join("index.db")).unwrap()
    }
}

fn session_file(data_folder: &Path, session_id: &str) -> PathBuf {
    let dir = data_folder.join("projects").join("-work-demo");
    create_dir_all(&dir).unwrap();
    dir.join(format!("{session_id}.jsonl"))
}

fn write_session(data_folder: &Path, session_id: &str, turns: u32) {
    let mut lines = String::new();
    for index in 0..turns {
        let _ = writeln!(
            lines,
            "{{\"type\":\"user\",\"timestamp\":\"2026-11-20T10:{index:02}:00.000Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"{session_id}\",\"promptId\":\"{session_id}-p{index}\",\"turnPosition\":{{\"promptIndex\":{index},\"turnIndex\":0}},\"message\":{{\"content\":\"turn {index}\"}}}}"
        );
        let _ = writeln!(
            lines,
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-11-20T10:{index:02}:30.000Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"{session_id}\",\"requestId\":\"r-{session_id}-{index}\",\"message\":{{\"id\":\"m-{session_id}-{index}\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":10,\"output_tokens\":5}}}}}}"
        );
    }
    File::create(session_file(data_folder, session_id))
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();
}

fn scan(index: &mut Index, folders: &[PathBuf]) {
    ingest_folders_with_fs(index, folders, &OsFileSystem, CHUNK).unwrap();
}

fn scan_with_holders(index: &mut Index, read: &[PathBuf], holders: Vec<Holder>) {
    ingest_scan_folders(
        index,
        &ScanFolders {
            read: read.to_vec(),
            holders,
        },
        &OsFileSystem,
        CHUNK,
        &Arc::new(ProtectedAccess::default()),
    )
    .unwrap();
}

fn append_turn(data_folder: &Path, session_id: &str, index: u32) {
    let line_user = format!(
        "{{\"type\":\"user\",\"timestamp\":\"2026-11-20T11:{index:02}:00.000Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"{session_id}\",\"promptId\":\"{session_id}-p{index}\",\"turnPosition\":{{\"promptIndex\":{index},\"turnIndex\":0}},\"message\":{{\"content\":\"turn {index}\"}}}}\n"
    );
    let line_answer = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-11-20T11:{index:02}:30.000Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"{session_id}\",\"requestId\":\"r-{session_id}-{index}\",\"message\":{{\"id\":\"m-{session_id}-{index}\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":10,\"output_tokens\":5}}}}}}\n"
    );
    OpenOptions::new()
        .append(true)
        .open(session_file(data_folder, session_id))
        .unwrap()
        .write_all(format!("{line_user}{line_answer}").as_bytes())
        .unwrap();
}

fn append_answer(data_folder: &Path, session_id: &str) {
    let line = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"2026-11-20T10:00:40.000Z\",\"version\":\"2.1.400\",\"cwd\":\"/work/demo\",\"sessionId\":\"{session_id}\",\"requestId\":\"r-{session_id}-more\",\"message\":{{\"id\":\"m-{session_id}-more\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":10,\"output_tokens\":7}}}}}}\n"
    );
    OpenOptions::new()
        .append(true)
        .open(session_file(data_folder, session_id))
        .unwrap()
        .write_all(line.as_bytes())
        .unwrap();
}

fn mark_stale(index: &Index) {
    index
        .conn()
        .execute_batch(
            "UPDATE turn_aggregates SET reader_version = 1;
             UPDATE request_journal SET reader_version = 1;",
        )
        .unwrap();
}

fn make_newer(data_folder: &Path, session_id: &str) {
    File::options()
        .write(true)
        .open(session_file(data_folder, session_id))
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(3_600))
        .unwrap();
}

fn reader(home: &FakeHome, hidden: &[&Path]) -> Connection {
    let conn = Connection::open_with_flags(
        home.home().join("lumeter").join("index.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let hidden: Vec<String> = hidden.iter().map(|path| name(path)).collect();
    hide_data_folders(&conn, &hidden).unwrap();
    conn
}

fn november() -> PeriodSelection {
    PeriodSelection::Custom {
        start_date: "2026-11-01".to_string(),
        end_date: "2026-11-27".to_string(),
    }
}

fn after() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 28, 12, 0, 0)
        .single()
        .unwrap()
}

fn history_output(conn: &Connection) -> u64 {
    query_history_snapshot(
        conn,
        PriceTable::embedded(),
        &november(),
        &Filter::default(),
        after(),
    )
    .unwrap()
    .total_usage
    .output_tokens
}

fn heavy_sessions(conn: &Connection) -> Vec<String> {
    let mut ids: Vec<String> = query_heavy_snapshot(
        conn,
        PriceTable::embedded(),
        &HeavyQuery {
            tab: HeavyTab::Sessions,
            period: november(),
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: None,
        },
        after(),
    )
    .unwrap()
    .rows
    .into_iter()
    .map(|row| row.id)
    .collect();
    ids.sort();
    ids
}

fn today_cost(conn: &Connection) -> f64 {
    let now = Utc
        .with_ymd_and_hms(2026, 11, 20, 12, 0, 0)
        .single()
        .unwrap()
        .with_timezone(&Local);
    match query_today_cost(conn, PriceTable::embedded(), now).unwrap() {
        CostSummary::Known(value) | CostSummary::Partial(value) => value,
        CostSummary::Unknown => f64::NAN,
    }
}

fn exported(home: &FakeHome, conn: &Connection) -> String {
    let path = home.home().join("export.json");
    let outcome = write_export(
        conn,
        PriceTable::embedded(),
        &ExportRequest {
            kind: ExportKind::PeriodJson {
                period: november(),
                filter: Filter::default(),
            },
            path: path.clone(),
        },
        None,
        after(),
    );
    assert_eq!(outcome.error, None);
    std::fs::read_to_string(path).unwrap()
}

fn listed(path: &Path, off: bool, gone: bool) -> ListedFolder {
    ListedFolder {
        agent: FolderAgent::ClaudeCode,
        path: path.to_path_buf(),
        off,
        gone,
        blocked: false,
    }
}

fn source_rows(index: &Index, folders: &[ListedFolder]) -> Vec<(String, u64, bool, bool)> {
    query_sources_snapshot(index.conn(), folders)
        .unwrap()
        .folders
        .into_iter()
        .map(|row| (name(&row.path), row.sessions, row.off, row.gone))
        .collect()
}

fn not_protected(_: &Path) -> bool {
    false
}

fn totals_by_folder(index: &Index) -> Vec<(String, u64, u64, u64)> {
    let mut stmt = index
        .conn()
        .prepare(
            "SELECT f.value, COUNT(DISTINCT a.session_id), COUNT(DISTINCT a.turn_id), SUM(a.output_tokens)
             FROM turn_aggregates a JOIN journal_text f ON f.id = a.data_folder_ref
             GROUP BY f.value ORDER BY f.value;",
        )
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn journal_by_folder(index: &Index) -> Vec<(String, u64)> {
    let mut stmt = index
        .conn()
        .prepare(
            "SELECT f.value, COUNT(*) FROM request_journal j
             JOIN journal_text f ON f.id = j.data_folder_ref
             GROUP BY f.value ORDER BY f.value;",
        )
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn name(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[test]
fn a_session_held_by_two_folders_counts_once_and_belongs_to_the_first() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let copy = home.folder(".claude.bak");
    write_session(&real, "s-shared", 3);
    write_session(&copy, "s-shared", 3);
    write_session(&copy, "s-only-copy", 1);
    make_newer(&copy, "s-shared");
    let mut index = home.index();

    scan(&mut index, &[real.clone(), copy.clone()]);

    assert_eq!(
        totals_by_folder(&index),
        vec![(name(&real), 1, 3, 15), (name(&copy), 1, 1, 5)]
    );
    assert_eq!(
        journal_by_folder(&index),
        vec![(name(&real), 3), (name(&copy), 1)]
    );
}

#[test]
fn a_reread_of_the_copy_never_takes_requests_from_the_first_folder() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let copy = home.folder(".claude.bak");
    write_session(&real, "s-shared", 2);
    write_session(&copy, "s-shared", 2);
    let mut index = home.index();
    scan(&mut index, &[real.clone(), copy.clone()]);

    mark_stale(&index);
    scan(&mut index, &[real.clone(), copy]);

    assert_eq!(totals_by_folder(&index), vec![(name(&real), 1, 2, 10)]);
    assert_eq!(journal_by_folder(&index), vec![(name(&real), 2)]);
}

#[test]
fn a_reread_of_a_session_shared_by_two_folders_counts_each_request_once() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let copy = home.folder(".claude.bak");
    write_session(&real, "s-shared", 2);
    write_session(&copy, "s-shared", 3);
    let mut index = home.index();
    scan(&mut index, &[real.clone(), copy.clone()]);

    mark_stale(&index);
    scan(&mut index, &[real.clone(), copy.clone()]);

    assert_eq!(history_output(&reader(&home, &[])), 15);
    assert_eq!(
        journal_by_folder(&index),
        vec![(name(&real), 2), (name(&copy), 1)]
    );
}

#[test]
fn a_reread_of_a_turn_split_between_two_folders_counts_each_request_once() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let copy = home.folder(".claude.bak");
    write_session(&real, "s-shared", 1);
    write_session(&copy, "s-shared", 1);
    append_answer(&copy, "s-shared");
    let mut index = home.index();
    scan(&mut index, &[real.clone(), copy.clone()]);

    mark_stale(&index);
    scan(&mut index, &[real, copy]);

    assert_eq!(history_output(&reader(&home, &[])), 12);
}

#[test]
fn discovery_finds_every_folder_once_in_scan_order() {
    let home = FakeHome::new();
    let default = home.folder(".claude");
    write_session(&default, "s-1", 1);
    let work = home.folder(".claude-work");
    write_session(&work, "s-2", 1);
    home.folder(".claude-empty");
    File::create(home.home().join(".claude.json")).unwrap();
    let config = home.folder(".config/claude");
    write_session(&config, "s-3", 1);
    let custom = home.folder("custom-claude");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&work, home.home().join(".claude-link")).unwrap();
    let codex = home
        .home()
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("11");
    create_dir_all(&codex).unwrap();
    File::create(codex.join("rollout-1.jsonl")).unwrap();
    let mut settings = Settings::default();

    let folders = Launch {
        home: home.home(),
        use_environment: false,
        known: &[],
        is_protected: &not_protected,
    }
    .discover_with(&mut settings, Some(custom.clone()), None);

    let found: Vec<(FolderAgent, String, FolderOrigin)> = folders
        .folders()
        .iter()
        .map(|folder| (folder.agent, name(&folder.path), folder.origin))
        .collect();
    assert_eq!(
        found,
        vec![
            (
                FolderAgent::ClaudeCode,
                name(&default),
                FolderOrigin::Default
            ),
            (
                FolderAgent::ClaudeCode,
                name(&custom),
                FolderOrigin::Environment
            ),
            (
                FolderAgent::ClaudeCode,
                name(&config),
                FolderOrigin::Environment
            ),
            (FolderAgent::ClaudeCode, name(&work), FolderOrigin::Found),
            (
                FolderAgent::Codex,
                name(&home.home().join(".codex")),
                FolderOrigin::Default
            ),
        ]
    );
    let codex_folder = home.home().join(".codex");
    let listed: Vec<String> = folders.listed().iter().map(|f| name(&f.path)).collect();
    assert_eq!(
        listed,
        vec![
            name(&default),
            name(&custom),
            name(&config),
            name(&work),
            name(&codex_folder)
        ]
    );
    assert_eq!(
        folders.read(),
        vec![default, custom.clone(), config, work, codex_folder]
    );
    assert_eq!(settings.environment_folders.len(), 1);
    assert_eq!(settings.environment_folders[0].path, custom);
}

#[test]
fn a_saved_environment_folder_is_still_read_without_the_variable() {
    let home = FakeHome::new();
    let custom = home.folder("custom-claude");
    let mut settings = Settings::default();
    let launch = Launch {
        home: home.home(),
        use_environment: false,
        known: &[],
        is_protected: &not_protected,
    };
    let _ = launch.discover_with(&mut settings, Some(custom.clone()), None);

    let again = launch.discover_with(&mut settings, None, None);

    assert_eq!(again.read(), vec![custom]);
}

#[test]
fn an_environment_folder_macos_protects_waits_for_the_switch() {
    let home = FakeHome::new();
    let documents = home.home().join("Documents");
    let custom = documents.join("claude-config");
    create_dir_all(custom.join("projects")).unwrap();
    let is_protected = |path: &Path| path.starts_with(&documents);
    let mut settings = Settings::default();
    let launch = Launch {
        home: home.home(),
        use_environment: false,
        known: &[],
        is_protected: &is_protected,
    };

    let mut folders = launch.discover_with(&mut settings, Some(custom.clone()), None);

    assert_eq!(folders.read(), [] as [std::path::PathBuf; 0]);
    assert_eq!(folders.listed()[0].path, custom);
    assert!(folders.listed()[0].blocked);
    assert_eq!(
        folders.scan_folders().holders,
        vec![Holder {
            path: custom.clone(),
            listable: false
        }]
    );
    folders.set_read_protected(true);
    assert_eq!(folders.read(), vec![custom]);
}

#[test]
fn several_folders_pool_their_usage_under_one_agent() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let work = home.folder(".claude-work");
    write_session(&real, "s-real", 2);
    write_session(&work, "s-work", 1);
    let mut index = home.index();
    scan(&mut index, &[real, work]);

    let history = query_history_snapshot(
        &reader(&home, &[]),
        PriceTable::embedded(),
        &november(),
        &Filter::default(),
        after(),
    )
    .unwrap();

    let used: Vec<_> = history
        .agent_rows
        .iter()
        .filter(|row| row.usage.output_tokens > 0)
        .collect();
    assert_eq!(used.len(), 1);
    assert_eq!(used[0].agent, "Claude Code");
    assert_eq!(used[0].usage.output_tokens, 15);
    assert_eq!(used[0].sessions_count, 2);
    assert_eq!(history.choices.agents, vec!["Claude Code".to_string()]);
}

#[test]
fn a_folder_switched_off_is_hidden_everywhere_and_catches_up_when_back_on() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let work = home.folder(".claude-work");
    write_session(&real, "s-real", 2);
    write_session(&work, "s-work", 1);
    let mut index = home.index();
    scan(&mut index, &[real.clone(), work.clone()]);
    let all = reader(&home, &[]);
    let full_cost = today_cost(&all);

    let off = reader(&home, &[&work]);
    assert_eq!(history_output(&off), 10);
    assert_eq!(heavy_sessions(&off), vec!["s-real".to_string()]);
    assert!(today_cost(&off) > 0.0);
    assert!(today_cost(&off) < full_cost);
    assert!(!exported(&home, &off).contains("s-work"));
    assert!(exported(&home, &all).contains("s-work"));
    assert_eq!(
        source_rows(
            &index,
            &[listed(&real, false, false), listed(&work, true, false)]
        ),
        vec![
            (name(&real), 1, false, false),
            (name(&work), 1, true, false)
        ]
    );

    append_turn(&work, "s-work", 5);
    scan_with_holders(
        &mut index,
        std::slice::from_ref(&real),
        vec![Holder {
            path: work.clone(),
            listable: true,
        }],
    );
    assert_eq!(history_output(&reader(&home, &[])), 15);

    scan(&mut index, &[real, work]);
    let back = reader(&home, &[]);
    assert_eq!(history_output(&back), 20);
    assert_eq!(
        heavy_sessions(&back),
        vec!["s-real".to_string(), "s-work".to_string()]
    );
}

#[test]
fn a_gone_folder_keeps_its_numbers_and_its_row() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let work = home.folder(".claude-work");
    write_session(&real, "s-real", 1);
    write_session(&work, "s-work", 2);
    let mut index = home.index();
    scan(&mut index, &[real.clone(), work.clone()]);
    let mut folders = FolderSet::new(
        vec![data_folder(&real), data_folder(&work)],
        Vec::new(),
        false,
    );

    std::fs::remove_dir_all(&work).unwrap();
    assert_eq!(folders.check(), [] as [std::path::PathBuf; 0]);
    scan_with_holders(&mut index, &folders.read(), folders.scan_folders().holders);

    assert!(folders.is_gone(&work));
    assert_eq!(folders.read(), vec![real.clone()]);
    assert_eq!(history_output(&reader(&home, &[])), 15);
    assert_eq!(
        source_rows(&index, &folders.listed()),
        vec![
            (name(&real), 1, false, false),
            (name(&work), 1, false, true)
        ]
    );
    let snapshot = query_sources_snapshot(index.conn(), &folders.listed()).unwrap();
    assert_eq!(snapshot.notices(), 1);

    create_dir_all(work.join("projects")).unwrap();
    assert_eq!(folders.check(), vec![work.clone()]);
    assert_eq!(folders.read(), vec![real, work]);
}

fn live_notices(conn: &Connection, folders: &[ListedFolder]) -> usize {
    query_live_snapshot_with_folders(
        conn,
        PriceTable::embedded(),
        &[],
        folders,
        None,
        &MockPidChecker::new(),
        &Filter::default(),
        after().with_timezone(&Local),
    )
    .unwrap()
    .sources_notices
}

#[test]
fn live_counts_the_same_notices_as_the_sources_page() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let broken = home.folder(".claude-broken");
    let gone = home.folder(".claude-gone");
    let blocked = home.folder(".claude-blocked");
    let off = home.folder(".claude-off");
    let never_read = home.home().join(".claude-never-read");
    write_session(&real, "s-real", 1);
    write_session(&broken, "s-broken", 1);
    write_session(&gone, "s-gone", 1);
    write_session(&blocked, "s-blocked", 1);
    write_session(&off, "s-off", 1);
    OpenOptions::new()
        .append(true)
        .open(session_file(&broken, "s-broken"))
        .unwrap()
        .write_all(b"{broken\n")
        .unwrap();
    let mut index = home.index();
    scan(
        &mut index,
        &[
            real.clone(),
            broken.clone(),
            gone.clone(),
            blocked.clone(),
            off.clone(),
        ],
    );
    let notices = |folders: &[ListedFolder]| {
        let conn = reader(&home, &[&off]);
        let live = live_notices(&conn, folders);
        let sources = query_sources_snapshot(&conn, folders).unwrap().notices();
        assert_eq!(live, sources);
        live
    };

    let mut folders = vec![
        listed(&real, false, false),
        listed(&off, true, true),
        listed(&never_read, false, true),
    ];
    let changed_format = 1;
    assert_eq!(notices(&folders), changed_format);
    folders.push(listed(&broken, false, false));
    assert_eq!(notices(&folders), 2);
    folders.push(listed(&gone, false, true));
    assert_eq!(notices(&folders), 3);
    folders.push(ListedFolder {
        blocked: true,
        ..listed(&blocked, false, false)
    });
    assert_eq!(notices(&folders), 4);

    let mark_legacy = |session_id: &str| {
        index
            .conn()
            .execute(
                "UPDATE turn_aggregates SET reader_version = 1 WHERE session_id = ?1;",
                [session_id],
            )
            .unwrap();
    };
    mark_legacy("s-off");
    assert_eq!(notices(&folders), 4);
    mark_legacy("s-real");
    assert_eq!(notices(&folders), 5);
}

#[test]
fn a_renamed_folder_hands_every_session_to_the_new_name() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let work = home.folder(".claude-work");
    write_session(&real, "s-real", 1);
    write_session(&work, "s-a", 2);
    write_session(&work, "s-b", 1);
    let mut index = home.index();
    scan(&mut index, &[real.clone(), work.clone()]);

    let job = home.home().join(".claude-job");
    std::fs::rename(&work, &job).unwrap();
    scan(&mut index, &[real.clone(), job.clone()]);

    assert_eq!(
        totals_by_folder(&index),
        vec![(name(&real), 1, 1, 5), (name(&job), 2, 3, 15)]
    );
    assert_eq!(history_output(&reader(&home, &[])), 20);
    let folders = vec![
        listed(&real, false, false),
        listed(&work, false, true),
        listed(&job, false, false),
    ];
    let snapshot = query_sources_snapshot(index.conn(), &folders).unwrap();
    assert_eq!(snapshot.folders.len(), 2);
    assert_eq!(
        SourcesSnapshot::emptied_folders(&folders, &snapshot),
        vec![work]
    );
}

#[test]
fn a_folder_switched_off_then_deleted_hands_over_to_a_folder_that_holds_its_sessions() {
    let home = FakeHome::new();
    let first = home.folder(".claude-a");
    write_session(&first, "s-a", 2);
    let mut index = home.index();
    scan(&mut index, std::slice::from_ref(&first));
    let second = home.folder(".claude-b");
    write_session(&second, "s-a", 2);
    scan_with_holders(
        &mut index,
        std::slice::from_ref(&second),
        vec![Holder {
            path: first.clone(),
            listable: true,
        }],
    );
    assert_eq!(totals_by_folder(&index), vec![(name(&first), 1, 2, 10)]);
    let off_and_gone = listed(&first, true, true);
    assert_eq!(
        source_rows(&index, std::slice::from_ref(&off_and_gone)),
        vec![(name(&first), 1, true, true)]
    );
    let snapshot =
        query_sources_snapshot(index.conn(), std::slice::from_ref(&off_and_gone)).unwrap();
    assert_eq!(snapshot.notices(), 0);

    std::fs::remove_dir_all(&first).unwrap();
    scan(&mut index, std::slice::from_ref(&second));

    assert_eq!(totals_by_folder(&index), vec![(name(&second), 1, 2, 10)]);
    assert_eq!(journal_by_folder(&index), vec![(name(&second), 2)]);
    assert_eq!(
        source_rows(&index, &[off_and_gone]),
        [] as [(std::string::String, u64, bool, bool); 0]
    );
}

#[cfg(unix)]
#[test]
fn a_permission_error_is_not_gone() {
    use std::os::unix::fs::PermissionsExt;
    let home = FakeHome::new();
    let locked = home.home().join("locked");
    let inside = locked.join(".claude");
    create_dir_all(inside.join("projects")).unwrap();
    write_session(&inside, "s-locked", 1);
    let real = home.folder(".claude");
    write_session(&real, "s-locked", 1);
    let mut index = home.index();
    scan(&mut index, std::slice::from_ref(&inside));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

    let gone = is_gone(&inside);
    let mut folders = FolderSet::new(vec![data_folder(&inside)], Vec::new(), false);
    let returned = folders.check();
    scan(&mut index, std::slice::from_ref(&real));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(!gone);
    assert_eq!(returned, [] as [std::path::PathBuf; 0]);
    assert!(!folders.is_gone(&inside));
    assert_eq!(totals_by_folder(&index), vec![(name(&inside), 1, 1, 5)]);
}

#[test]
fn a_session_still_held_by_an_off_folder_keeps_its_dedupe_keys() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let copy = home.folder(".claude.bak");
    write_session(&real, "s-old", 2);
    write_session(&copy, "s-old", 2);
    let mut index = home.index();
    scan(&mut index, std::slice::from_ref(&real));
    std::fs::remove_file(session_file(&real, "s-old")).unwrap();

    scan_with_holders(
        &mut index,
        std::slice::from_ref(&real),
        vec![Holder {
            path: copy.clone(),
            listable: true,
        }],
    );
    assert_eq!(journal_by_folder(&index), vec![(name(&real), 2)]);

    index
        .conn()
        .execute("UPDATE turn_aggregates SET reader_version = 1;", [])
        .unwrap();
    scan(&mut index, &[real.clone(), copy]);

    assert_eq!(history_output(&reader(&home, &[])), 10);
    assert_eq!(journal_by_folder(&index), vec![(name(&real), 2)]);
}

#[test]
fn without_a_holder_the_deleted_session_is_pruned() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    write_session(&real, "s-old", 2);
    let mut index = home.index();
    scan(&mut index, std::slice::from_ref(&real));
    std::fs::remove_file(session_file(&real, "s-old")).unwrap();

    scan(&mut index, std::slice::from_ref(&real));

    assert_eq!(
        journal_by_folder(&index),
        [] as [(std::string::String, u64); 0]
    );
    assert_eq!(history_output(&reader(&home, &[])), 10);
}

#[test]
fn a_folder_that_cannot_be_listed_holds_what_its_cursors_recorded() {
    let home = FakeHome::new();
    let real = home.folder(".claude");
    let protected = home.folder("Documents/claude-config");
    write_session(&real, "s-shared", 2);
    write_session(&protected, "s-shared", 2);
    let mut index = home.index();
    scan(&mut index, &[real.clone(), protected.clone()]);
    std::fs::remove_file(session_file(&real, "s-shared")).unwrap();

    scan_with_holders(
        &mut index,
        std::slice::from_ref(&real),
        vec![Holder {
            path: protected,
            listable: false,
        }],
    );

    assert_eq!(journal_by_folder(&index), vec![(name(&real), 2)]);
}

#[test]
fn folder_lists_survive_a_settings_round_trip() {
    let home = FakeHome::new();
    let config = home.home().join("config");
    let mut file = SettingsFile::load(&config);
    file.update(|settings| {
        settings.window = Some(lumeter::settings::WindowSize {
            width: 1040.0,
            height: 680.0,
        });
        settings.set_off(Path::new("/x/.claude-work"), true);
        settings
            .added_folders
            .push(PathBuf::from("/Volumes/Work/.claude"));
        settings.remember_environment(&[(FolderAgent::Codex, PathBuf::from("/y/codex"))]);
    })
    .unwrap();

    let again = SettingsFile::load(&config);

    assert_eq!(again.settings(), file.settings());
    assert!(again.settings().is_off(Path::new("/x/.claude-work")));
}

fn data_folder(path: &Path) -> DataFolder {
    DataFolder {
        agent: FolderAgent::ClaudeCode,
        path: path.to_path_buf(),
        origin: FolderOrigin::Found,
        protected_place: false,
    }
}
