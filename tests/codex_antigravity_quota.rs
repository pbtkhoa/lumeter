use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use chrono::{Local, TimeZone};
use lumeter::index::Index;
use lumeter::ingest::{
    IngestEvent, IngestSetup, SCAN_CHUNK_BYTES, ScanFolders, ingest_folders_with_fs, spawn_ingest,
};
use lumeter::price::PriceTable;
use lumeter::project::{OsFileSystem, ProtectedAccess};
use lumeter::query::{Filter, query_live_snapshot_with_folders, query_sources_snapshot};
use lumeter::quota::codex::{
    CodexRefreshController, DEFAULT_REFRESH_TIMEOUT, find_codex_binary_with, refresh_codex_quota,
};
use lumeter::quota::{QuotaWindow, active_quota_fetched_at_ms, format_quota_tooltip};
use lumeter::source::folders::{FolderAgent, ListedFolder};
use lumeter::source::process::PidChecker;
use tempfile::tempdir;

struct NoPids;

impl PidChecker for NoPids {
    fn is_alive(&self, _pid: u32, _expected_start_ms: Option<u64>) -> bool {
        false
    }
}

fn write_executable(dir: &Path, name: &str, script: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn is_pid_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn codex_rollout_rate_limits_and_null_snapshots_update_index_and_queries() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let codex_dir = home.join(".codex");
    let sess_dir = codex_dir.join("sessions/2026/12/06");
    fs::create_dir_all(&sess_dir).unwrap();
    let rollout = sess_dir.join("rollout-2026-12-06T10-00-00-t1.jsonl");

    let lines = concat!(
        "{\"timestamp\":\"2026-12-06T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"t1\",\"cli_version\":\"0.171.0\",\"cwd\":\"/tmp/p\"}}\n",
        "{\"timestamp\":\"2026-12-06T10:01:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":null,\"rate_limits\":{\"limit_id\":\"codex\",\"primary\":{\"used_percent\":18.0,\"window_minutes\":300,\"resets_at\":1796565600},\"secondary\":{\"used_percent\":42.0,\"window_minutes\":10080,\"resets_at\":1797170400}}}}\n",
        "{\"timestamp\":\"2026-12-06T10:02:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":null,\"rate_limits\":null}}\n"
    );
    fs::write(&rollout, lines).unwrap();

    let mut index = Index::open(&home.join("index.db")).unwrap();
    let dirs = vec![codex_dir.clone()];
    let report =
        ingest_folders_with_fs(&mut index, &dirs, &OsFileSystem, SCAN_CHUNK_BYTES).unwrap();
    assert!(report.quota_updated);

    let listed = vec![ListedFolder {
        agent: FolderAgent::Codex,
        path: codex_dir.clone(),
        off: false,
        gone: false,
        blocked: false,
    }];
    let now = Local.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap();
    let now_ms = now.timestamp_millis();
    let live = query_live_snapshot_with_folders(
        index.conn(),
        PriceTable::embedded(),
        &dirs,
        &listed,
        Some(home),
        &NoPids,
        &Filter::default(),
        now,
    )
    .unwrap();
    assert_eq!(live.quotas.len(), 1);
    assert_eq!(live.quotas[0].label, "Codex CLI");
    assert_eq!(live.quotas[0].windows.len(), 2);
    let tightest = QuotaWindow::tightest_window(&live.quotas[0].windows, now_ms).unwrap();
    assert_eq!(tightest.label, "Weekly");
    assert_eq!(tightest.rounded_percent(), 42);

    let sources = query_sources_snapshot(index.conn(), &listed).unwrap();
    assert_eq!(sources.folders[0].quota_windows.len(), 2);

    let mut f = OpenOptions::new().append(true).open(&rollout).unwrap();
    writeln!(
        f,
        "{{\"timestamp\":\"2026-12-06T10:05:00Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":null,\"rate_limits\":{{\"limit_id\":\"codex\",\"primary\":{{\"used_percent\":81.0,\"window_minutes\":300,\"resets_at\":1796565600}}}}}}}}"
    )
    .unwrap();
    let report2 =
        ingest_folders_with_fs(&mut index, &dirs, &OsFileSystem, SCAN_CHUNK_BYTES).unwrap();
    assert!(report2.quota_updated);
    let windows = index.folder_quota(&codex_dir.to_string_lossy()).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].rounded_percent(), 81);
}

#[test]
fn antigravity_quota_exhausted_and_expiry_without_running_agy() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let ag_dir = home.join(".gemini");
    let logs = ag_dir.join("antigravity/brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let transcript = logs.join("transcript.jsonl");

    let created = "2026-12-06T12:00:00Z";
    let reset = "2026-12-06T16:30:00Z";
    let line = serde_json::json!({
        "step_index": 1,
        "type": "GENERIC",
        "status": "ERROR",
        "created_at": created,
        "error": format!("429 Too Many Requests, body: {{\"error\":{{\"code\":429,\"status\":\"RESOURCE_EXHAUSTED\",\"details\":[{{\"reason\":\"QUOTA_EXHAUSTED\",\"metadata\":{{\"model\":\"gemini-3.1-flash-image\",\"quotaResetTimeStamp\":\"{reset}\"}}}}]}}}}")
    });
    fs::write(&transcript, format!("{line}\n")).unwrap();

    let mut index = Index::open(&home.join("index.db")).unwrap();
    let dirs = vec![ag_dir.clone()];
    let report =
        ingest_folders_with_fs(&mut index, &dirs, &OsFileSystem, SCAN_CHUNK_BYTES).unwrap();
    assert!(report.quota_updated);

    let listed = vec![ListedFolder {
        agent: FolderAgent::Antigravity,
        path: ag_dir,
        off: false,
        gone: false,
        blocked: false,
    }];
    let before_reset = chrono::DateTime::parse_from_rfc3339("2026-12-06T13:00:00Z")
        .unwrap()
        .with_timezone(&Local);
    let live_active = query_live_snapshot_with_folders(
        index.conn(),
        PriceTable::embedded(),
        &dirs,
        &listed,
        Some(home),
        &NoPids,
        &Filter::default(),
        before_reset,
    )
    .unwrap();
    let active_ms = before_reset.timestamp_millis();
    assert!(QuotaWindow::active_exhausted(&live_active.quotas[0].windows, active_ms).is_some());
    assert!(active_quota_fetched_at_ms(&live_active.quotas[0].windows, active_ms).is_some());
    let tip = format_quota_tooltip(&live_active.quotas[0].windows, active_ms, before_reset)
        .expect("active exhausted tooltip");
    assert!(tip.contains("gemini-3.1-flash-image: used up, resets at"));
    assert!(tip.contains("Updated at"));

    let after_reset = chrono::DateTime::parse_from_rfc3339("2026-12-06T17:00:00Z")
        .unwrap()
        .with_timezone(&Local);
    let after_ms = after_reset.timestamp_millis();
    assert!(QuotaWindow::active_exhausted(&live_active.quotas[0].windows, after_ms).is_none());
    assert!(active_quota_fetched_at_ms(&live_active.quotas[0].windows, after_ms).is_none());
    assert_eq!(
        format_quota_tooltip(&live_active.quotas[0].windows, after_ms, after_reset),
        None
    );
}

#[test]
fn agents_without_quota_return_empty_windows_for_no_quota_line() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let codex_dir = home.join(".codex");
    let ag_dir = home.join(".gemini");
    fs::create_dir_all(codex_dir.join("sessions")).unwrap();
    fs::create_dir_all(ag_dir.join("antigravity/brain")).unwrap();

    let mut index = Index::open(&home.join("index.db")).unwrap();
    let dirs = vec![codex_dir.clone(), ag_dir.clone()];
    ingest_folders_with_fs(&mut index, &dirs, &OsFileSystem, SCAN_CHUNK_BYTES).unwrap();

    let listed = vec![
        ListedFolder {
            agent: FolderAgent::Codex,
            path: codex_dir,
            off: false,
            gone: false,
            blocked: false,
        },
        ListedFolder {
            agent: FolderAgent::Antigravity,
            path: ag_dir,
            off: false,
            gone: false,
            blocked: false,
        },
    ];
    let now = Local.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap();
    let live = query_live_snapshot_with_folders(
        index.conn(),
        PriceTable::embedded(),
        &dirs,
        &listed,
        Some(home),
        &NoPids,
        &Filter::default(),
        now,
    )
    .unwrap();
    assert_eq!(live.quotas.len(), 2);
    assert_eq!(live.quotas[0].windows, []);
    assert_eq!(live.quotas[1].windows, []);
}

#[test]
fn fake_codex_on_path_refreshes_and_stores_quota() {
    assert_eq!(DEFAULT_REFRESH_TIMEOUT, Duration::from_secs(15));

    let dir = tempdir().unwrap();
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let codex_home = dir.path().join(".codex");
    fs::create_dir_all(codex_home.join("sessions")).unwrap();
    let args_log = dir.path().join("args.txt");

    let script = format!(
        "#!/bin/sh\n\
         echo \"$*\" > \"{}\"\n\
         echo \"CODEX_HOME=$CODEX_HOME\" >> \"{}\"\n\
         IFS= read -r _init\n\
         printf '{{\"id\":1,\"result\":{{}}}}\\n'\n\
         IFS= read -r _initialized\n\
         IFS= read -r _req\n\
         printf '{{\"id\":2,\"result\":{{\"rateLimitsByLimitId\":{{\"codex\":{{\"limitId\":\"codex\",\"primary\":{{\"usedPercent\":29,\"windowDurationMins\":300,\"resetsAt\":1796565600}},\"secondary\":{{\"usedPercent\":54,\"windowDurationMins\":10080,\"resetsAt\":1797170400}}}}}}}}}}\\n'\n",
        args_log.display(),
        args_log.display(),
    );
    write_executable(&bin_dir, "codex", &script);

    let found = find_codex_binary_with(Some(OsStr::new(&bin_dir)), Some(dir.path()), None, &[])
        .expect("finds fake codex on test PATH");
    let controller = CodexRefreshController::new();
    let fixed_now = 1_765_000_000_000_i64;
    let windows = refresh_codex_quota(
        &found,
        Some(&codex_home),
        DEFAULT_REFRESH_TIMEOUT,
        &controller,
        || fixed_now,
    )
    .expect("refresh succeeds");
    assert!(!controller.is_running());
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].rounded_percent(), 29);
    assert_eq!(windows[1].rounded_percent(), 54);
    let logged = fs::read_to_string(&args_log).unwrap();
    assert!(logged.contains("-s read-only -a never app-server"));
    assert!(logged.contains(&format!("CODEX_HOME={}", codex_home.display())));

    let db_path = dir.path().join("index.db");
    let _ = Index::open(&db_path).unwrap();
    let (tx, rx) = channel();
    let mut ingest = spawn_ingest(
        IngestSetup {
            db_path: db_path.clone(),
            folders: ScanFolders::reading(vec![codex_home.clone()]),
            settings_path: None,
            scan_exe: std::env::current_exe().unwrap(),
            protected: Arc::new(ProtectedAccess::default()),
            home_dir: Some(dir.path().to_path_buf()),
        },
        move |event| {
            let _ = tx.send(event);
        },
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if matches!(
            rx.recv_timeout(Duration::from_millis(200)),
            Ok(IngestEvent::IndexChanged)
        ) {
            break;
        }
    }
    ingest
        .sender()
        .store_quota(codex_home.clone(), FolderAgent::Codex.name(), windows);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stored_event = false;
    while Instant::now() < deadline {
        if matches!(
            rx.recv_timeout(Duration::from_millis(200)),
            Ok(IngestEvent::QuotaChanged)
        ) {
            stored_event = true;
            break;
        }
    }
    assert!(stored_event);
    let reader = Index::open(&db_path).unwrap();
    assert_eq!(
        reader
            .folder_quota(&codex_home.to_string_lossy())
            .unwrap()
            .len(),
        2
    );
    ingest.stop();
}

#[test]
fn fake_codex_on_path_enforces_timeout_and_single_process_guard() {
    let dir = tempdir().unwrap();
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let codex_home = dir.path().join(".codex");
    fs::create_dir_all(codex_home.join("sessions")).unwrap();
    let pid_file = dir.path().join("hung.pid");
    let hung_script = format!(
        "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n",
        pid_file.display()
    );
    let found = write_executable(&bin_dir, "codex", &hung_script);
    assert_eq!(
        find_codex_binary_with(Some(OsStr::new(&bin_dir)), Some(dir.path()), None, &[]),
        Some(found.clone())
    );

    let controller = CodexRefreshController::new();
    let fixed_now = 1_765_000_000_000_i64;
    let held_permit = controller.try_acquire().unwrap();
    assert!(
        refresh_codex_quota(
            &found,
            Some(&codex_home),
            Duration::from_millis(200),
            &controller,
            || fixed_now,
        )
        .is_err()
    );
    drop(held_permit);

    let start = Instant::now();
    let err = refresh_codex_quota(
        &found,
        Some(&codex_home),
        Duration::from_millis(1500),
        &controller,
        || fixed_now,
    )
    .unwrap_err();
    assert!(err.to_string().contains("timed out"));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(!controller.is_running());

    let pid: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(!is_pid_alive(pid));
}
