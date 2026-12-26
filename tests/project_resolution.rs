#![allow(
    clippy::struct_field_names,
    clippy::too_many_arguments,
    clippy::similar_names
)]

use lumeter::index::Index;
use lumeter::ingest::{ingest_claude_folder, ingest_claude_folder_with_fs};
use lumeter::project::{
    FileSystem, OsFileSystem, ProjectResolver, is_macos_protected_path, resolve_project,
};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use tempfile::TempDir;

struct GuardedFileSystem {
    inner: OsFileSystem,
    protected_prefixes: Vec<String>,
    access_count: Mutex<usize>,
}

impl GuardedFileSystem {
    fn new(fake_home: &Path) -> Self {
        let home_str = fake_home.to_string_lossy().to_lowercase();
        let protected_prefixes = vec![
            format!("{home_str}/desktop"),
            format!("{home_str}/documents"),
            format!("{home_str}/downloads"),
            format!("{home_str}/library/mobile documents"),
            format!("{home_str}/library/containers"),
            format!("{home_str}/library/group containers"),
            "/volumes".to_string(),
        ];
        Self {
            inner: OsFileSystem,
            protected_prefixes,
            access_count: Mutex::new(0),
        }
    }

    fn check_access(&self, path: &Path) {
        let path_str = path.to_string_lossy().to_lowercase();
        for prefix in &self.protected_prefixes {
            assert!(
                !(path_str == *prefix || path_str.starts_with(&format!("{prefix}/"))),
                "FORBIDDEN FILESYSTEM ACCESS on protected path: {}",
                path.display()
            );
        }
        let mut count = self.access_count.lock().unwrap();
        *count += 1;
    }
}

impl FileSystem for GuardedFileSystem {
    fn is_dir(&self, path: &Path) -> bool {
        self.check_access(path);
        self.inner.is_dir(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        self.check_access(path);
        self.inner.is_file(path)
    }

    fn read_to_string(&self, path: &Path) -> std::io::Result<String> {
        self.check_access(path);
        self.inner.read_to_string(path)
    }

    fn exists(&self, path: &Path) -> bool {
        self.check_access(path);
        self.inner.exists(path)
    }
}

fn create_session_log(
    file_path: &Path,
    cwd: &str,
    git_state_root: Option<&str>,
    prompt_id: &str,
    msg_id: &str,
) {
    if let Some(parent) = file_path.parent() {
        create_dir_all(parent).unwrap();
    }
    let now_iso = "2026-11-24T12:00:00Z";
    let git_state_json = if let Some(root) = git_state_root {
        format!(
            ",\"serverClassifierContext\":{{\"context\":{{\"git_state\":{{\"root\":\"{root}\"}}}}}}"
        )
    } else {
        String::new()
    };

    let user_line = format!(
        "{{\"type\":\"user\",\"timestamp\":\"{now_iso}\",\"promptId\":\"{prompt_id}\",\"turnPosition\":{{\"promptIndex\":0,\"turnIndex\":0}},\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"hello\"}}{git_state_json}}}\n"
    );
    let assistant_line = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{now_iso}\",\"cwd\":\"{cwd}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"claude-sonnet-5-5\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":50,\"cache_read_input_tokens\":0,\"cache_creation\":{{\"ephemeral_5m_input_tokens\":0,\"ephemeral_1h_input_tokens\":0}}}}}}}}\n"
    );

    let mut f = File::create(file_path).unwrap();
    f.write_all(user_line.as_bytes()).unwrap();
    f.write_all(assistant_line.as_bytes()).unwrap();
}

#[test]
fn test_repo_root_from_git_dir() {
    let temp = TempDir::new().unwrap();
    let repo_dir = temp.path().join("my-repo");
    create_dir_all(repo_dir.join(".git")).unwrap();

    let fs = OsFileSystem;
    let resolved = resolve_project(&fs, repo_dir.to_str().unwrap(), None, None);
    assert_eq!(resolved.root, repo_dir.to_str().unwrap());
    assert!(!resolved.is_protected);
}

#[test]
fn test_subfolder_resolves_to_repo_root() {
    let temp = TempDir::new().unwrap();
    let repo_dir = temp.path().join("my-repo");
    let sub_dir = repo_dir.join("src").join("deep").join("nested");
    create_dir_all(repo_dir.join(".git")).unwrap();
    create_dir_all(&sub_dir).unwrap();

    let fs = OsFileSystem;
    let resolved = resolve_project(&fs, sub_dir.to_str().unwrap(), None, None);
    assert_eq!(resolved.root, repo_dir.to_str().unwrap());
    assert!(!resolved.is_protected);
}

#[test]
fn test_worktree_resolves_to_main_repo() {
    let temp = TempDir::new().unwrap();
    let main_repo = temp.path().join("main-repo");
    let wt_dir = temp.path().join("feature-wt");
    let wt_gitdir = main_repo.join(".git").join("worktrees").join("feature-wt");

    create_dir_all(&wt_gitdir).unwrap();
    create_dir_all(&wt_dir).unwrap();

    let mut commondir_file = File::create(wt_gitdir.join("commondir")).unwrap();
    commondir_file.write_all(b"../..\n").unwrap();

    let mut git_file = File::create(wt_dir.join(".git")).unwrap();
    let gitdir_line = format!("gitdir: {}\n", wt_gitdir.display());
    git_file.write_all(gitdir_line.as_bytes()).unwrap();

    let fs = OsFileSystem;
    let resolved = resolve_project(&fs, wt_dir.to_str().unwrap(), None, None);
    assert_eq!(resolved.root, main_repo.to_str().unwrap());
    assert!(!resolved.is_protected);
}

#[test]
fn test_folder_in_no_repo_is_own_project() {
    let temp = TempDir::new().unwrap();
    let standalone = temp.path().join("standalone-script");
    create_dir_all(&standalone).unwrap();

    let fs = OsFileSystem;
    let resolved = resolve_project(&fs, standalone.to_str().unwrap(), None, None);
    assert_eq!(resolved.root, standalone.to_str().unwrap());
    assert!(!resolved.is_protected);
}

#[test]
fn test_deleted_worktree_falls_back_gracefully() {
    let temp = TempDir::new().unwrap();
    let deleted_wt = temp.path().join("deleted-wt");

    let fs = OsFileSystem;
    let resolved = resolve_project(
        &fs,
        deleted_wt.to_str().unwrap(),
        Some("/Users/dev/repos/main-repo"),
        None,
    );
    assert_eq!(resolved.root, "/Users/dev/repos/main-repo");
    assert!(!resolved.is_protected);

    let cut_wt_path = "/Users/dev/repos/main-repo/.claude/worktrees/temp-branch";
    let resolved_cut = resolve_project(&fs, cut_wt_path, None, None);
    assert_eq!(resolved_cut.root, "/Users/dev/repos/main-repo");
    assert!(!resolved_cut.is_protected);
}

#[test]
fn test_macos_protected_path_string_matching() {
    let fake_home = Path::new("/Users/developer");

    assert!(is_macos_protected_path(
        "/Users/developer/Desktop/project",
        Some(fake_home)
    ));
    assert!(is_macos_protected_path(
        "/Users/developer/Documents/repo/sub",
        Some(fake_home)
    ));
    assert!(is_macos_protected_path(
        "/Users/developer/Downloads/temp",
        Some(fake_home)
    ));
    assert!(is_macos_protected_path(
        "/Users/developer/Library/Mobile Documents/com~apple~CloudDocs/project",
        Some(fake_home)
    ));
    assert!(is_macos_protected_path(
        "/Users/developer/Library/Containers/com.example/data",
        Some(fake_home)
    ));
    assert!(is_macos_protected_path(
        "/Users/developer/Library/Group Containers/group.example/shared",
        Some(fake_home)
    ));
    assert!(is_macos_protected_path(
        "/Volumes/ExternalDrive/repo",
        Some(fake_home)
    ));

    assert!(!is_macos_protected_path(
        "/Users/developer/Workspace/my-repo",
        Some(fake_home)
    ));
    assert!(!is_macos_protected_path("/tmp/build", Some(fake_home)));
}

#[test]
fn test_seam_protected_path_zero_filesystem_access() {
    let temp = TempDir::new().unwrap();
    let fake_home = temp.path().join("home");
    let claude_dir = fake_home.join(".claude");
    let db_path = temp.path().join("index.db");

    let guarded_fs = GuardedFileSystem::new(&fake_home);

    let protected_cwd = fake_home
        .join("Documents")
        .join("secret-repo")
        .join("subfolder")
        .to_str()
        .unwrap()
        .to_string();

    let session_file = claude_dir
        .join("projects")
        .join("p-protected")
        .join("sess-1.jsonl");

    create_session_log(
        &session_file,
        &protected_cwd,
        Some("/Users/fake/Documents/secret-repo/.claude/worktrees/wt-1"),
        "p-1",
        "m-1",
    );

    let mut index = Index::open(&db_path).unwrap();
    let report = ingest_claude_folder_with_fs(&mut index, &claude_dir, &guarded_fs).unwrap();

    assert_eq!(report.finished_sessions_count, 0);

    let summary = index.get_summary().unwrap();
    assert_eq!(summary.sessions_count, 1);
    assert_eq!(summary.projects_count, 1);
    assert_eq!(summary.protected_sessions_count, 1);

    let mut stmt = index
        .conn()
        .prepare("SELECT project_root, is_protected FROM turn_aggregates LIMIT 1;")
        .unwrap();
    let (stored_root, is_prot): (String, i32) =
        stmt.query_row([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();

    assert_eq!(stored_root, "/Users/fake/Documents/secret-repo");
    assert_eq!(is_prot, 1);
}

#[test]
fn test_seam_multi_project_and_protected_counts() {
    let temp = TempDir::new().unwrap();
    let home_dir = temp.path().join("user");
    let claude_dir = home_dir.join(".claude");
    let db_path = temp.path().join("index.db");

    let docs_dir = home_dir.join("Documents").join("secret-project");
    let normal_repo = home_dir.join("workspace").join("open-project");
    create_dir_all(normal_repo.join(".git")).unwrap();

    let sess1 = claude_dir.join("projects").join("p1").join("s1.jsonl");
    create_session_log(&sess1, docs_dir.to_str().unwrap(), None, "p-1", "m-1");

    let sess2 = claude_dir.join("projects").join("p2").join("s2.jsonl");
    create_session_log(
        &sess2,
        normal_repo.join("subdir").to_str().unwrap(),
        None,
        "p-2",
        "m-2",
    );

    let mut index = Index::open(&db_path).unwrap();
    ingest_claude_folder(&mut index, &claude_dir).unwrap();

    let summary = index.get_summary().unwrap();
    assert_eq!(summary.sessions_count, 2);
    assert_eq!(summary.projects_count, 2);
    assert_eq!(summary.protected_sessions_count, 1);
}

#[test]
fn resolver_reads_each_folder_only_once() {
    let temp = TempDir::new().unwrap();
    let sub_dir = temp.path().join("my-repo").join("src");
    create_dir_all(temp.path().join("my-repo").join(".git")).unwrap();
    create_dir_all(&sub_dir).unwrap();
    let fs = GuardedFileSystem::new(temp.path());
    let mut resolver = ProjectResolver::new(&fs, Some(temp.path()));

    resolver.resolve(sub_dir.to_str().unwrap(), None);
    let after_first = *fs.access_count.lock().unwrap();
    resolver.resolve(sub_dir.to_str().unwrap(), None);

    assert_eq!(*fs.access_count.lock().unwrap(), after_first);
}

struct CountingFileSystem {
    inner: OsFileSystem,
    watched: String,
    lookups: Mutex<usize>,
}

impl CountingFileSystem {
    fn new(watched: &str) -> Self {
        Self {
            inner: OsFileSystem,
            watched: watched.to_string(),
            lookups: Mutex::new(0),
        }
    }

    fn count(&self, path: &Path) {
        if path.to_string_lossy().starts_with(&self.watched) {
            *self.lookups.lock().unwrap() += 1;
        }
    }

    fn lookups(&self) -> usize {
        *self.lookups.lock().unwrap()
    }
}

impl FileSystem for CountingFileSystem {
    fn is_dir(&self, path: &Path) -> bool {
        self.count(path);
        self.inner.is_dir(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        self.count(path);
        self.inner.is_file(path)
    }

    fn read_to_string(&self, path: &Path) -> std::io::Result<String> {
        self.count(path);
        self.inner.read_to_string(path)
    }

    fn exists(&self, path: &Path) -> bool {
        self.count(path);
        self.inner.exists(path)
    }
}

fn lookups_for_sessions(git_state_root: Option<&str>, sessions: usize) -> usize {
    let temp = TempDir::new().unwrap();
    let claude_dir = temp.path().join(".claude");
    let cwd = temp.path().join("gone").join("app");
    let cwd = cwd.to_str().unwrap();
    for n in 0..sessions {
        let file = claude_dir
            .join("projects")
            .join("p")
            .join(format!("s{n}.jsonl"));
        create_session_log(
            &file,
            cwd,
            git_state_root,
            &format!("p-{n}"),
            &format!("m-{n}"),
        );
    }
    let fs = CountingFileSystem::new(cwd);
    let mut index = Index::open(&temp.path().join("index.db")).unwrap();
    ingest_claude_folder_with_fs(&mut index, &claude_dir, &fs).unwrap();
    fs.lookups()
}

#[test]
fn a_scan_looks_up_each_cwd_once_across_sessions() {
    let one = lookups_for_sessions(None, 1);

    assert!(one > 0);
    assert_eq!(lookups_for_sessions(None, 3), one);
}

#[test]
fn a_scan_looks_up_each_cwd_once_when_lines_carry_a_git_root() {
    let one = lookups_for_sessions(Some("/elsewhere/repo"), 1);

    assert!(one > 0);
    assert_eq!(lookups_for_sessions(Some("/elsewhere/repo"), 3), one);
}
