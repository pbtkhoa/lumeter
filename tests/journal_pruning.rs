use lumeter::index::Index;
use lumeter::ingest::ingest_claude_folder;
use std::fs::{self, File, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const OPUS: &str = "claude-opus-5-5";

struct FakeHome {
    _temp: TempDir,
    claude_dir: PathBuf,
    project_dir: PathBuf,
}

impl FakeHome {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects").join("sample-project");
        create_dir_all(&project_dir).unwrap();
        Self {
            _temp: temp,
            claude_dir,
            project_dir,
        }
    }

    fn session_file(&self, session_id: &str) -> PathBuf {
        self.project_dir.join(format!("{session_id}.jsonl"))
    }

    fn subagent_file(&self, session_id: &str) -> PathBuf {
        let dir = self.project_dir.join(session_id).join("subagents");
        create_dir_all(&dir).unwrap();
        dir.join("agent-a1.jsonl")
    }

    fn write_session(path: &Path, msg_prefix: &str, sidechain: bool) {
        let mut lines: Vec<String> = Vec::new();
        if !sidechain {
            lines.push(format!(
                "{{\"type\":\"user\",\"timestamp\":\"2026-11-24T10:00:00.000Z\",\"promptId\":\"p-{msg_prefix}\",\"turnPosition\":{{\"promptIndex\":0,\"turnIndex\":0}},\"message\":{{\"content\":\"prompt\"}}}}\n"
            ));
        }
        for n in 0..3 {
            lines.push(format!(
                "{{\"type\":\"assistant\",\"isSidechain\":{sidechain},\"timestamp\":\"2026-11-24T10:0{n}:30.000Z\",\"message\":{{\"id\":\"{msg_prefix}-{n}\",\"model\":\"{OPUS}\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":10}}}}}}\n"
            ));
        }
        File::create(path)
            .unwrap()
            .write_all(lines.concat().as_bytes())
            .unwrap();
    }

    fn scan(&self, index: &mut Index) {
        ingest_claude_folder(index, &self.claude_dir).unwrap();
    }
}

fn journal_rows(index: &Index, session_id: &str) -> i64 {
    index
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM request_journal j
             JOIN journal_text s ON s.id = j.session_ref
             WHERE s.value = ?1;",
            [session_id],
            |r| r.get(0),
        )
        .unwrap()
}

fn aggregate_tokens(index: &Index, session_id: &str) -> i64 {
    index
        .conn()
        .query_row(
            "SELECT COALESCE(SUM(input_tokens + output_tokens), 0) FROM turn_aggregates
             WHERE session_id = ?1;",
            [session_id],
            |r| r.get(0),
        )
        .unwrap()
}

fn text_known(index: &Index, value: &str) -> bool {
    index
        .conn()
        .query_row(
            "SELECT COUNT(*) > 0 FROM journal_text WHERE value = ?1;",
            [value],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn gone_session_leaves_the_journal_and_keeps_its_numbers() {
    let home = FakeHome::new();
    FakeHome::write_session(&home.session_file("s-1"), "a", false);
    FakeHome::write_session(&home.session_file("s-2"), "b", false);
    let mut index = Index::open_in_memory().unwrap();
    home.scan(&mut index);
    assert_eq!(journal_rows(&index, "s-1"), 3);
    let tokens_before = aggregate_tokens(&index, "s-1");

    fs::remove_file(home.session_file("s-1")).unwrap();
    home.scan(&mut index);

    assert_eq!(journal_rows(&index, "s-1"), 0);
    assert_eq!(journal_rows(&index, "s-2"), 3);
    assert_eq!(aggregate_tokens(&index, "s-1"), tokens_before);
    assert!(!text_known(&index, "s-1"));
    assert!(text_known(&index, "s-2"));
}

#[test]
fn session_keeps_its_journal_while_any_of_its_files_is_left() {
    let home = FakeHome::new();
    FakeHome::write_session(&home.session_file("s-1"), "a", false);
    FakeHome::write_session(&home.subagent_file("s-1"), "sub", true);
    let mut index = Index::open_in_memory().unwrap();
    home.scan(&mut index);
    assert_eq!(journal_rows(&index, "s-1"), 6);

    fs::remove_file(home.session_file("s-1")).unwrap();
    home.scan(&mut index);
    assert_eq!(journal_rows(&index, "s-1"), 6);

    fs::remove_file(home.subagent_file("s-1")).unwrap();
    home.scan(&mut index);
    assert_eq!(journal_rows(&index, "s-1"), 0);
}

#[test]
fn projects_folder_that_cannot_be_listed_prunes_nothing() {
    let home = FakeHome::new();
    FakeHome::write_session(&home.session_file("s-1"), "a", false);
    let mut index = Index::open_in_memory().unwrap();
    home.scan(&mut index);

    let projects = home.claude_dir.join("projects");
    let moved = home.claude_dir.join("projects-away");
    fs::rename(&projects, &moved).unwrap();
    home.scan(&mut index);
    assert_eq!(journal_rows(&index, "s-1"), 3);

    fs::rename(&moved, &projects).unwrap();
    home.scan(&mut index);
    assert_eq!(journal_rows(&index, "s-1"), 3);
}

#[cfg(unix)]
#[test]
fn unreadable_project_folder_prunes_nothing() {
    use std::os::unix::fs::PermissionsExt;

    let home = FakeHome::new();
    FakeHome::write_session(&home.session_file("s-1"), "a", false);
    let mut index = Index::open_in_memory().unwrap();
    home.scan(&mut index);

    fs::set_permissions(&home.project_dir, fs::Permissions::from_mode(0o000)).unwrap();
    home.scan(&mut index);
    let rows_while_locked = journal_rows(&index, "s-1");
    fs::set_permissions(&home.project_dir, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(rows_while_locked, 3);
    home.scan(&mut index);
    assert_eq!(journal_rows(&index, "s-1"), 3);
}

#[test]
fn rescanning_after_a_prune_counts_each_request_once() {
    let home = FakeHome::new();
    FakeHome::write_session(&home.session_file("s-1"), "a", false);
    FakeHome::write_session(&home.session_file("s-2"), "b", false);
    let mut index = Index::open_in_memory().unwrap();
    home.scan(&mut index);
    let s2_tokens = aggregate_tokens(&index, "s-2");

    fs::remove_file(home.session_file("s-1")).unwrap();
    home.scan(&mut index);
    home.scan(&mut index);

    assert_eq!(aggregate_tokens(&index, "s-2"), s2_tokens);
    assert_eq!(journal_rows(&index, "s-2"), 3);
}
