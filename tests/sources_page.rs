use lumeter::index::{Index, READ_ERRORS_KEPT, data_folder_state};
use lumeter::ingest::{
    SCAN_COMMAND, ScanFolders, ingest_claude_folder, ingest_folders_with_access,
    resolve_protected_folders,
};
use lumeter::project::{EntryKind, FileSystem, OsFileSystem, ProtectedAccess};
use lumeter::query::{SourcesSnapshot, folders_on, format_report_url, query_sources_snapshot};
use std::fs::{File, OpenOptions, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;

const OPUS: &str = "claude-opus-5-5";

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

    fn data_folder(&self, name: &str) -> PathBuf {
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

struct SessionLog {
    version: String,
    cwd: String,
    lines: Vec<String>,
    turns: u64,
}

impl SessionLog {
    fn new(version: &str) -> Self {
        Self {
            version: version.to_string(),
            cwd: "/work/demo".to_string(),
            lines: Vec::new(),
            turns: 0,
        }
    }

    fn in_folder(mut self, cwd: &Path) -> Self {
        self.cwd = cwd.to_string_lossy().into_owned();
        self
    }

    fn turn(mut self, text: &str) -> Self {
        let index = self.turns;
        self.turns += 1;
        self.lines.push(format!(
            "{{\"type\":\"user\",\"timestamp\":\"2026-11-20T10:{index:02}:00.000Z\",\"version\":\"{}\",\"cwd\":\"{}\",\"promptId\":\"p-{index}\",\"turnPosition\":{{\"promptIndex\":{index},\"turnIndex\":0}},\"message\":{{\"content\":\"{text}\"}}}}\n",
            self.version, self.cwd
        ));
        self
    }

    fn answer(mut self, message_id: &str) -> Self {
        let index = self.turns.saturating_sub(1);
        self.lines.push(format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-11-20T10:{index:02}:30.000Z\",\"version\":\"{}\",\"cwd\":\"{}\",\"requestId\":\"r-{message_id}\",\"message\":{{\"id\":\"{message_id}\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":10,\"output_tokens\":5}}}}}}\n",
            self.version, self.cwd
        ));
        self
    }

    fn answer_without_timestamp(mut self, message_id: &str) -> Self {
        self.lines.push(format!(
            "{{\"type\":\"assistant\",\"version\":\"{}\",\"message\":{{\"id\":\"{message_id}\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}}}\n",
            self.version
        ));
        self
    }

    fn garbage(mut self, count: usize) -> Self {
        for n in 0..count {
            self.lines
                .push(format!("{{\"type\":\"user\",\"broken\":{n}\n"));
        }
        self
    }

    fn write(&self, path: &Path) {
        File::create(path)
            .unwrap()
            .write_all(self.lines.concat().as_bytes())
            .unwrap();
    }

    fn append_to(&self, path: &Path) {
        OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(self.lines.concat().as_bytes())
            .unwrap();
    }
}

fn snapshot(index: &Index, folders: &[PathBuf]) -> SourcesSnapshot {
    query_sources_snapshot(index.conn(), &folders_on(folders)).unwrap()
}

fn flagged(snapshot: &SourcesSnapshot) -> Vec<(String, u64, u64, u64)> {
    snapshot
        .changed_formats
        .iter()
        .map(|health| {
            (
                health.version.clone(),
                health.sessions_with_turns,
                health.sessions_without_usage,
                health.malformed_lines,
            )
        })
        .collect()
}

#[test]
fn a_version_is_flagged_at_three_sessions_without_usage_that_are_half_or_more() {
    let home = FakeHome::new();
    let claude = home.data_folder(".claude");
    let write = |id: &str, log: SessionLog| log.write(&session_file(&claude, id));

    write("a1", SessionLog::new("2.1.400").turn("one").answer("a1-m"));
    write("a2", SessionLog::new("2.1.400").turn("two").answer("a2-m"));
    write(
        "a3",
        SessionLog::new("2.1.400").turn("three").answer("a3-m"),
    );
    write(
        "a4",
        SessionLog::new("2.1.400").turn("stopped before any answer"),
    );

    write("b1", SessionLog::new("2.1.401").turn("one").answer("b1-m"));
    for id in ["b2", "b3", "b4"] {
        write(id, SessionLog::new("2.1.401").turn("no usage"));
    }

    for id in ["c1", "c2", "c3", "c4"] {
        write(
            id,
            SessionLog::new("2.1.402")
                .turn("answered")
                .answer(&format!("{id}-m")),
        );
    }
    for id in ["c5", "c6", "c7"] {
        write(id, SessionLog::new("2.1.402").turn("no usage"));
    }

    write(
        "d1",
        SessionLog::new("2.1.403")
            .turn("one")
            .answer("d1-m")
            .answer_without_timestamp("d1-x"),
    );

    let mut index = home.index();
    ingest_claude_folder(&mut index, &claude).unwrap();
    let snap = snapshot(&index, std::slice::from_ref(&claude));
    assert_eq!(
        flagged(&snap),
        [
            ("2.1.401".to_string(), 4, 3, 0),
            ("2.1.403".to_string(), 1, 0, 1),
        ]
    );
    assert_eq!(snap.notices(), 2);
}

#[test]
fn a_session_read_in_pieces_counts_once_and_usage_arriving_later_clears_it() {
    let home = FakeHome::new();
    let claude = home.data_folder(".claude");
    let mut index = home.index();
    let late = session_file(&claude, "late");
    let silent = session_file(&claude, "silent");
    for id in ["x1", "x2"] {
        SessionLog::new("2.1.500")
            .turn("never answered")
            .write(&session_file(&claude, id));
    }
    SessionLog::new("2.1.500").turn("first").write(&late);
    SessionLog::new("2.1.500").turn("first").write(&silent);
    ingest_claude_folder(&mut index, &claude).unwrap();
    assert_eq!(
        flagged(&snapshot(&index, std::slice::from_ref(&claude))),
        [("2.1.500".to_string(), 4, 4, 0)]
    );

    let mut more = SessionLog::new("2.1.500");
    more.turns = 1;
    more.turn("second").append_to(&silent);
    let mut answer = SessionLog::new("2.1.500");
    answer.turns = 1;
    answer.answer("late-m").append_to(&late);
    ingest_claude_folder(&mut index, &claude).unwrap();
    assert_eq!(
        flagged(&snapshot(&index, std::slice::from_ref(&claude))),
        [("2.1.500".to_string(), 4, 3, 0)]
    );
}

#[test]
fn the_report_link_carries_counters_and_versions_but_no_paths_or_log_data() {
    let home = FakeHome::new();
    let claude = home.data_folder(".claude");
    for id in ["n1", "n2", "n3"] {
        SessionLog::new("2.1.316")
            .turn("secret prompt text")
            .write(&session_file(&claude, id));
    }
    let mut index = home.index();
    ingest_claude_folder(&mut index, &claude).unwrap();
    let snap = snapshot(&index, std::slice::from_ref(&claude));
    let url = format_report_url(&snap.changed_formats[0], "0.1.0", "macOS (aarch64)");
    assert!(url.starts_with("https://github.com/pbtkhoa/lumeter/issues/new?title="));
    assert!(url.contains("Format%20may%20have%20changed%20in%20Claude%20Code%202.1.316"));
    assert!(url.contains("Sessions%20with%20Turns%3A%203"));
    assert!(url.contains("Sessions%20with%20Turns%20but%20no%20Usage%3A%203"));
    assert!(url.contains("Lumeter%3A%200.1.0"));
    assert!(url.contains("OS%3A%20macOS%20%28aarch64%29"));
    assert!(!url.contains("secret"));
    assert!(!url.contains("work"));
    assert!(!url.to_lowercase().contains("jsonl"));
}

#[test]
fn the_read_error_list_keeps_the_newest_fifty_by_file_name_only() {
    let home = FakeHome::new();
    let claude = home.data_folder(".claude");
    let file = session_file(&claude, "noisy");
    SessionLog::new("2.1.300")
        .turn("start")
        .answer("noisy-m")
        .garbage(60)
        .write(&file);
    let mut index = home.index();
    ingest_claude_folder(&mut index, &claude).unwrap();

    let state = data_folder_state(index.conn(), &claude.to_string_lossy()).unwrap();
    assert_eq!(state.read_errors_total, 60);
    assert_eq!(state.read_errors.len(), READ_ERRORS_KEPT);
    let lines: Vec<u64> = state.read_errors.iter().map(|e| e.line).collect();
    let expected: Vec<u64> = (13..=62).rev().collect();
    assert_eq!(lines, expected);
    assert!(
        state
            .read_errors
            .iter()
            .all(|e| e.file_name == "noisy.jsonl")
    );
    assert!(state.read_errors.iter().all(|e| e.kind == "line cut off"));

    let mut once_more = SessionLog::new("2.1.300");
    once_more.turns = 1;
    once_more.answer("noisy-n").append_to(&file);
    ingest_claude_folder(&mut index, &claude).unwrap();
    let again = data_folder_state(index.conn(), &claude.to_string_lossy()).unwrap();
    assert_eq!(again.read_errors_total, 60);
    assert_eq!(again.read_errors, state.read_errors);

    let snap = snapshot(&index, std::slice::from_ref(&claude));
    assert_eq!(snap.folders[0].read_errors_total, 60);
    assert_eq!(snap.notices(), 2);
}

#[test]
fn last_read_is_kept_per_data_folder_and_moves_even_when_nothing_is_new() {
    let home = FakeHome::new();
    let claude = home.data_folder(".claude");
    let work = home.data_folder(".claude-work");
    SessionLog::new("2.1.300")
        .turn("one")
        .answer("m1")
        .write(&session_file(&claude, "s1"));
    SessionLog::new("2.1.300")
        .turn("two")
        .answer("m2")
        .write(&session_file(&work, "s2"));
    let folders = [claude.clone(), work];
    let mut index = home.index();

    let before = snapshot(&index, &folders);
    assert_eq!(before.folders[0].last_read_ms, None);
    assert_eq!(before.folders[1].last_read_ms, None);

    ingest_claude_folder(&mut index, &claude).unwrap();
    let first = snapshot(&index, &folders);
    let first_read = first.folders[0].last_read_ms.unwrap();
    assert_eq!(first.folders[0].sessions, 1);
    assert_eq!(first.folders[1].last_read_ms, None);
    assert_eq!(first.folders[1].sessions, 0);

    std::thread::sleep(std::time::Duration::from_millis(5));
    ingest_claude_folder(&mut index, &claude).unwrap();
    let second = snapshot(&index, &folders);
    assert!(second.folders[0].last_read_ms.unwrap() > first_read);
    assert_eq!(second.folders[0].sessions, 1);
}

#[test]
fn a_rescan_through_the_scan_child_reads_only_its_data_folder() {
    let home = FakeHome::new();
    let claude = home.data_folder(".claude");
    let work = home.data_folder(".claude-work");
    SessionLog::new("2.1.300")
        .turn("one")
        .answer("m1")
        .write(&session_file(&claude, "s1"));
    SessionLog::new("2.1.300")
        .turn("two")
        .answer("m2")
        .write(&session_file(&work, "s2"));
    let db = home.home().join("lumeter").join("index.db");
    drop(home.index());

    let status = Command::new(env!("CARGO_BIN_EXE_lumeter"))
        .arg(SCAN_COMMAND)
        .arg("--index")
        .arg(&db)
        .arg(&work)
        .output()
        .unwrap();
    assert!(status.status.success());

    let index = Index::open(&db).unwrap();
    let snap = snapshot(&index, &[claude, work]);
    assert_eq!(snap.folders[0].sessions, 0);
    assert_eq!(snap.folders[0].last_read_ms, None);
    assert_eq!(snap.folders[1].sessions, 1);
    assert!(snap.folders[1].last_read_ms.is_some());
}

mod protected {
    use super::*;

    struct DenyingFs {
        denied: PathBuf,
    }

    impl FileSystem for DenyingFs {
        fn is_dir(&self, path: &Path) -> bool {
            OsFileSystem.is_dir(path)
        }

        fn is_file(&self, path: &Path) -> bool {
            OsFileSystem.is_file(path)
        }

        fn read_to_string(&self, path: &Path) -> std::io::Result<String> {
            OsFileSystem.read_to_string(path)
        }

        fn exists(&self, path: &Path) -> bool {
            OsFileSystem.exists(path)
        }

        fn entry_kind(&self, path: &Path) -> std::io::Result<EntryKind> {
            if path.starts_with(&self.denied) && path != self.denied {
                return Err(std::io::Error::from_raw_os_error(EPERM));
            }
            OsFileSystem.entry_kind(path)
        }
    }

    const EPERM: i32 = 1;

    struct Protected {
        home: FakeHome,
        claude: PathBuf,
        alpha: PathBuf,
        beta: PathBuf,
    }

    fn seed() -> Protected {
        let home = FakeHome::new();
        let claude = home.data_folder(".claude");
        let documents = home.home().join("Documents");
        let alpha = documents.join("alpha");
        let beta = documents.join("beta");
        create_dir_all(alpha.join(".git")).unwrap();
        create_dir_all(alpha.join("src")).unwrap();
        create_dir_all(beta.join(".git")).unwrap();
        SessionLog::new("2.1.300")
            .in_folder(&alpha.join("src"))
            .turn("alpha")
            .answer("alpha-m")
            .write(&session_file(&claude, "alpha"));
        SessionLog::new("2.1.300")
            .in_folder(&beta)
            .turn("beta")
            .answer("beta-m")
            .write(&session_file(&claude, "beta"));
        SessionLog::new("2.1.300")
            .in_folder(&documents.join("gone"))
            .turn("gone")
            .answer("gone-m")
            .write(&session_file(&claude, "gone"));
        Protected {
            home,
            claude,
            alpha,
            beta,
        }
    }

    fn roots(index: &Index, session_id: &str) -> Vec<(String, i64)> {
        let mut stmt = index
            .conn()
            .prepare(
                "SELECT DISTINCT project_root, is_protected FROM turn_aggregates
                 WHERE session_id = ?1 ORDER BY project_root;",
            )
            .unwrap();
        stmt.query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn unresolved(index: &Index, claude: &Path) -> u64 {
        snapshot(index, &[claude.to_path_buf()]).unresolved_protected_sessions
    }

    #[test]
    fn an_eperm_stops_the_switch_and_keeps_what_was_already_resolved() {
        let p = seed();
        let mut index = p.home.index();
        ingest_claude_folder(&mut index, &p.claude).unwrap();
        assert_eq!(unresolved(&index, &p.claude), 3);
        let alpha_src = p.alpha.join("src").to_string_lossy().into_owned();
        assert_eq!(roots(&index, "alpha"), [(alpha_src, 1)]);

        let outcome = resolve_protected_folders(
            &mut index,
            &DenyingFs {
                denied: p.beta.clone(),
            },
        )
        .unwrap();
        assert!(outcome.denied);
        assert_eq!(outcome.folders_resolved, 1);
        assert_eq!(unresolved(&index, &p.claude), 2);
        let alpha_root = p.alpha.to_string_lossy().into_owned();
        assert_eq!(roots(&index, "alpha"), [(alpha_root.clone(), 0)]);

        let outcome = resolve_protected_folders(&mut index, &OsFileSystem).unwrap();
        assert!(!outcome.denied);
        assert_eq!(outcome.folders_resolved, 1);
        assert_eq!(unresolved(&index, &p.claude), 1);
        assert_eq!(
            roots(&index, "beta"),
            [(p.beta.to_string_lossy().into_owned(), 0)]
        );

        let mut more = SessionLog::new("2.1.300").in_folder(&p.alpha.join("src"));
        more.turns = 1;
        more.turn("after the switch is off")
            .answer("alpha-n")
            .append_to(&session_file(&p.claude, "alpha"));
        ingest_claude_folder(&mut index, &p.claude).unwrap();
        let after = roots(&index, "alpha");
        assert!(after.contains(&(alpha_root, 0)));
    }

    #[test]
    fn new_protected_sessions_read_git_while_the_switch_is_on() {
        let p = seed();
        let mut index = p.home.index();
        let access = Arc::new(ProtectedAccess::new(true));
        ingest_folders_with_access(
            &mut index,
            std::slice::from_ref(&p.claude),
            &OsFileSystem,
            u64::MAX,
            &access,
        )
        .unwrap();
        assert!(!access.take_denied());
        assert_eq!(unresolved(&index, &p.claude), 1);
        assert_eq!(
            roots(&index, "alpha"),
            [(p.alpha.to_string_lossy().into_owned(), 0)]
        );
    }

    #[test]
    fn an_eperm_while_reading_new_sessions_turns_the_switch_off() {
        let p = seed();
        let mut index = p.home.index();
        let access = Arc::new(ProtectedAccess::new(true));
        ingest_folders_with_access(
            &mut index,
            std::slice::from_ref(&p.claude),
            &DenyingFs {
                denied: p.home.home().join("Documents"),
            },
            u64::MAX,
            &access,
        )
        .unwrap();
        assert!(!access.allowed());
        assert!(access.take_denied());
        assert_eq!(unresolved(&index, &p.claude), 3);
    }

    #[test]
    fn the_resolve_child_reports_a_denial_and_resolves_the_rest() {
        use std::os::unix::fs::PermissionsExt;
        let p = seed();
        let mut index = p.home.index();
        ingest_claude_folder(&mut index, &p.claude).unwrap();
        drop(index);
        let db = p.home.home().join("lumeter").join("index.db");
        std::fs::set_permissions(&p.beta, std::fs::Permissions::from_mode(0o000)).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_lumeter"))
            .arg(lumeter::ingest::RESOLVE_COMMAND)
            .arg("--index")
            .arg(&db)
            .output()
            .unwrap();
        std::fs::set_permissions(&p.beta, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "denied 1\n");
        let index = Index::open(&db).unwrap();
        assert_eq!(unresolved(&index, &p.claude), 2);
        assert_eq!(
            roots(&index, "alpha"),
            [(p.alpha.to_string_lossy().into_owned(), 0)]
        );
    }

    #[test]
    fn the_ingest_thread_rescans_one_folder_and_reports_a_denial_to_the_app() {
        use lumeter::ingest::{IngestEvent, IngestSetup, spawn_ingest};
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc::channel;
        use std::time::{Duration, Instant};

        let p = seed();
        let db = p.home.home().join("lumeter").join("index.db");
        let access = Arc::new(ProtectedAccess::new(false));
        let (events, received) = channel();
        let mut handle = spawn_ingest(
            IngestSetup {
                db_path: db.clone(),
                folders: ScanFolders::reading(vec![p.claude.clone()]),
                settings_path: None,
                scan_exe: PathBuf::from(env!("CARGO_BIN_EXE_lumeter")),
                protected: access.clone(),
                home_dir: None,
            },
            move |event| {
                let _ = events.send(event);
            },
        );
        let wait_for = |wanted: &IngestEvent| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if received.recv_timeout(Duration::from_millis(200)).as_ref() == Ok(wanted) {
                    return true;
                }
            }
            false
        };
        assert!(wait_for(&IngestEvent::Scan(None)));

        handle.sender().rescan(p.claude.clone());
        assert!(wait_for(&IngestEvent::Rescanned(p.claude.clone())));

        std::fs::set_permissions(&p.beta, std::fs::Permissions::from_mode(0o000)).unwrap();
        access.set_allowed(true);
        handle.sender().resolve_protected();
        let denied = wait_for(&IngestEvent::ProtectedDenied);
        std::fs::set_permissions(&p.beta, std::fs::Permissions::from_mode(0o755)).unwrap();
        handle.stop();
        assert!(denied);
        assert!(!access.allowed());

        let index = Index::open(&db).unwrap();
        assert_eq!(unresolved(&index, &p.claude), 2);
    }
}
