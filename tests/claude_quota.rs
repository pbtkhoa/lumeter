use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use chrono::{Local, TimeZone};
use lumeter::index::{Index, folder_holds_numbers};
use lumeter::ingest::{IngestEvent, IngestSetup, ScanFolders, spawn_ingest, sync_claude_quota};
use lumeter::price::PriceTable;
use lumeter::project::ProtectedAccess;
use lumeter::query::{Filter, query_live_snapshot_with_folders, query_sources_snapshot};
use lumeter::source::folders::{FolderAgent, ListedFolder};
use lumeter::source::process::PidChecker;
use tempfile::tempdir;

struct NoPids;

impl PidChecker for NoPids {
    fn is_alive(&self, _pid: u32, _expected_start_ms: Option<u64>) -> bool {
        false
    }
}

fn write_claude_session(folder: &std::path::Path, session_id: &str) {
    let project_dir = folder.join("projects").join("-tmp-demo");
    std::fs::create_dir_all(&project_dir).unwrap();
    let line = serde_json::json!({
        "type": "user",
        "sessionId": session_id,
        "timestamp": "2026-12-02T10:00:00.000Z",
        "uuid": "u1",
        "message": { "role": "user", "content": "hi" }
    });
    std::fs::write(
        project_dir.join(format!("{session_id}.jsonl")),
        format!("{line}\n"),
    )
    .unwrap();
}

#[test]
fn several_windows_and_sources_and_no_email_leaked() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let claude = home.join(".claude");
    write_claude_session(&claude, "s1");

    let now = Local.with_ymd_and_hms(2026, 12, 2, 15, 0, 0).unwrap();
    let now_ms = now.timestamp_millis();
    let fetched_ms = now_ms - 2 * 60_000;
    let five_hour_reset = now_ms + 72 * 60_000;
    let weekly_reset = now_ms + (3 * 24 + 4) * 3_600_000;

    let payload = serde_json::json!({
        "oauthAccount": {
            "emailAddress": "private-owner@example.com",
            "displayName": "Private Owner"
        },
        "cachedUsageUtilization": {
            "fetchedAtMs": fetched_ms,
            "utilization": {
                "five_hour": { "utilization": 74.6, "resets_at": five_hour_reset / 1000 },
                "seven_day": { "utilization": 99.0, "resets_at": weekly_reset / 1000 },
                "extra_usage": { "is_enabled": true, "used_credits": 50.0 }
            },
            "limits": [
                {
                    "kind": "weekly_all",
                    "percent": 33,
                    "resets_at": weekly_reset / 1000,
                    "is_active": true
                },
                {
                    "kind": "weekly_scoped",
                    "percent": 91,
                    "resets_at": weekly_reset / 1000,
                    "is_active": true,
                    "scope": { "model": { "display_name": "Opus" } }
                },
                {
                    "kind": "weekly_scoped",
                    "percent": 0,
                    "resets_at": null,
                    "is_active": false,
                    "scope": { "model": { "display_name": "Sonnet" } }
                }
            ]
        }
    });
    std::fs::write(
        home.join(".claude.json"),
        serde_json::to_vec(&payload).unwrap(),
    )
    .unwrap();

    let db_path = home.join("index.db");
    let mut index = Index::open(&db_path).unwrap();
    let dirs = vec![claude.clone()];
    assert!(sync_claude_quota(&mut index, &dirs, Some(home)).unwrap());
    assert!(!sync_claude_quota(&mut index, &dirs, Some(home)).unwrap());

    let listed = vec![ListedFolder {
        agent: FolderAgent::ClaudeCode,
        path: claude,
        off: false,
        gone: false,
        blocked: false,
    }];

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
    assert_eq!(live.quotas[0].label, "Claude Code");
    assert_eq!(live.quotas[0].windows.len(), 3);
    assert!(!live.quotas[0].label.contains("private-owner@example.com"));

    let tightest =
        lumeter::quota::QuotaWindow::tightest_window(&live.quotas[0].windows, now_ms).unwrap();
    assert_eq!(tightest.label, "Weekly (Opus)");
    assert_eq!(tightest.rounded_percent(), 91);

    let tooltip =
        lumeter::quota::format_quota_tooltip(&live.quotas[0].windows, now_ms, now).unwrap();
    assert!(tooltip.contains("5-hour: 75% used, resets in 1h 12m"));
    assert!(tooltip.contains("Weekly: 33% used, resets in 3d 4h"));
    assert!(tooltip.contains("Weekly (Opus): 91% used, resets in 3d 4h"));
    assert!(tooltip.contains("Updated at today 14:58"));
    assert!(!tooltip.contains("Sonnet"));

    let sources = query_sources_snapshot(index.conn(), &listed).unwrap();
    assert_eq!(sources.folders[0].quota_fetched_at_ms, Some(fetched_ms));
    assert_eq!(sources.folders[0].quota_windows.len(), 3);
}

fn seed_two_claude_and_codex(
    home: &std::path::Path,
    now_ms: i64,
) -> (Index, PathBuf, PathBuf, PathBuf) {
    let claude_main = home.join(".claude");
    let claude_work = home.join(".claude-work");
    let codex = home.join(".codex");
    write_claude_session(&claude_main, "s1");
    write_claude_session(&claude_work, "s2");
    std::fs::create_dir_all(codex.join("sessions")).unwrap();
    let reset = now_ms + 3_600_000;
    std::fs::write(
        home.join(".claude.json"),
        serde_json::to_vec(&serde_json::json!({
            "cachedUsageUtilization": {
                "fetchedAtMs": now_ms - 60_000,
                "limits": [{ "kind": "five_hour", "percent": 25, "resets_at": reset }]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        claude_work.join(".claude.json"),
        serde_json::to_vec(&serde_json::json!({
            "cachedUsageUtilization": {
                "fetchedAtMs": now_ms - 120_000,
                "limits": [{ "kind": "five_hour", "percent": 82, "resets_at": reset }]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut index = Index::open(&home.join("index.db")).unwrap();
    let dirs = vec![claude_main.clone(), claude_work.clone()];
    sync_claude_quota(&mut index, &dirs, Some(home)).unwrap();
    (index, claude_main, claude_work, codex)
}

#[test]
fn several_accounts_label_with_tilde_path_and_include_other_agents() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let now = Local.with_ymd_and_hms(2026, 12, 2, 15, 0, 0).unwrap();
    let (index, claude_main, claude_work, codex) =
        seed_two_claude_and_codex(home, now.timestamp_millis());
    let dirs = vec![claude_main.clone(), claude_work.clone()];
    let all_on = vec![
        ListedFolder {
            agent: FolderAgent::ClaudeCode,
            path: claude_main,
            off: false,
            gone: false,
            blocked: false,
        },
        ListedFolder {
            agent: FolderAgent::ClaudeCode,
            path: claude_work,
            off: false,
            gone: false,
            blocked: false,
        },
        ListedFolder {
            agent: FolderAgent::Codex,
            path: codex,
            off: false,
            gone: false,
            blocked: false,
        },
    ];
    let live = query_live_snapshot_with_folders(
        index.conn(),
        PriceTable::embedded(),
        &dirs,
        &all_on,
        Some(home),
        &NoPids,
        &Filter::default(),
        now,
    )
    .unwrap();
    assert_eq!(live.quotas.len(), 3);
    assert_eq!(live.quotas[0].label, "~/.claude");
    assert_eq!(live.quotas[0].windows[0].rounded_percent(), 25);
    assert_eq!(live.quotas[1].label, "~/.claude-work");
    assert_eq!(live.quotas[1].windows[0].rounded_percent(), 82);
    assert_eq!(live.quotas[2].label, "Codex CLI");
    assert_eq!(live.quotas[2].windows.len(), 0);
}

#[test]
fn off_gone_and_blocked_folders_hide_from_live_but_stay_in_sources() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let now = Local.with_ymd_and_hms(2026, 12, 2, 15, 0, 0).unwrap();
    let now_ms = now.timestamp_millis();
    let (index, claude_main, claude_work, codex) = seed_two_claude_and_codex(home, now_ms);

    let work_off = vec![
        ListedFolder {
            agent: FolderAgent::ClaudeCode,
            path: claude_main.clone(),
            off: false,
            gone: false,
            blocked: false,
        },
        ListedFolder {
            agent: FolderAgent::ClaudeCode,
            path: claude_work.clone(),
            off: true,
            gone: false,
            blocked: false,
        },
        ListedFolder {
            agent: FolderAgent::Codex,
            path: codex,
            off: false,
            gone: false,
            blocked: false,
        },
    ];
    let live_off = query_live_snapshot_with_folders(
        index.conn(),
        PriceTable::embedded(),
        std::slice::from_ref(&claude_main),
        &work_off,
        Some(home),
        &NoPids,
        &Filter::default(),
        now,
    )
    .unwrap();
    assert_eq!(live_off.quotas.len(), 2);
    assert_eq!(live_off.quotas[0].label, "Claude Code");
    assert_eq!(live_off.quotas[1].label, "Codex CLI");

    let sources_off = query_sources_snapshot(index.conn(), &work_off).unwrap();
    assert_eq!(
        sources_off.folders[1].quota_fetched_at_ms,
        Some(now_ms - 120_000)
    );

    let work_gone = vec![
        work_off[0].clone(),
        ListedFolder {
            gone: true,
            ..work_off[1].clone()
        },
    ];
    let live_gone = query_live_snapshot_with_folders(
        index.conn(),
        PriceTable::embedded(),
        std::slice::from_ref(&claude_main),
        &work_gone,
        Some(home),
        &NoPids,
        &Filter::default(),
        now,
    )
    .unwrap();
    assert_eq!(live_gone.quotas.len(), 1);
    assert_eq!(live_gone.quotas[0].label, "Claude Code");
    assert!(!folder_holds_numbers(index.conn(), &claude_work.to_string_lossy()).unwrap());

    let work_blocked = vec![
        work_off[0].clone(),
        ListedFolder {
            blocked: true,
            ..work_off[1].clone()
        },
    ];
    let live_blocked = query_live_snapshot_with_folders(
        index.conn(),
        PriceTable::embedded(),
        std::slice::from_ref(&claude_main),
        &work_blocked,
        Some(home),
        &NoPids,
        &Filter::default(),
        now,
    )
    .unwrap();
    assert_eq!(live_blocked.quotas.len(), 1);
}

#[test]
fn stale_and_past_reset_values_stay_honest() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let claude = home.join(".claude");
    write_claude_session(&claude, "s1");

    let now = Local.with_ymd_and_hms(2026, 12, 2, 15, 0, 0).unwrap();
    let now_ms = now.timestamp_millis();
    let stale_fetched = now_ms - 10 * 86_400_000;
    let past_reset = now_ms - 2 * 3_600_000;

    std::fs::write(
        home.join(".claude.json"),
        serde_json::to_vec(&serde_json::json!({
            "cachedUsageUtilization": {
                "fetchedAtMs": stale_fetched,
                "limits": [
                    { "kind": "five_hour", "percent": 94, "resets_at": past_reset },
                    { "kind": "weekly_all", "percent": 40, "resets_at": past_reset }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut index = Index::open(&home.join("index.db")).unwrap();
    sync_claude_quota(&mut index, std::slice::from_ref(&claude), Some(home)).unwrap();
    let windows = index.folder_quota(&claude.to_string_lossy()).unwrap();
    let tightest = lumeter::quota::QuotaWindow::tightest_window(&windows, now_ms).unwrap();
    assert_eq!(tightest.rounded_percent(), 94);
    assert_eq!(
        lumeter::quota::format_countdown(tightest.resets_at_ms, now_ms),
        "resets in 0m"
    );
    let tooltip = lumeter::quota::format_quota_tooltip(&windows, now_ms, now).unwrap();
    assert!(tooltip.contains("5-hour: 94% used, resets in 0m"));
    assert!(tooltip.contains("Updated at 22 Nov 2026"));
}

#[test]
fn ingest_thread_updates_keeps_on_malformed_and_clears_when_absent() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let claude = home.join(".claude");
    write_claude_session(&claude, "s1");
    let db_path = home.join("index.db");
    let claude_json = home.join(".claude.json");
    let reset = 1_764_800_000_000_i64;

    std::fs::write(
        &claude_json,
        serde_json::to_vec(&serde_json::json!({
            "cachedUsageUtilization": {
                "fetchedAtMs": 1_764_500_000_000_i64,
                "limits": [{ "kind": "five_hour", "percent": 15, "resets_at": reset }]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (tx, rx) = channel();
    let mut handle = spawn_ingest(
        IngestSetup {
            db_path: db_path.clone(),
            folders: ScanFolders::reading(vec![claude.clone()]),
            settings_path: None,
            scan_exe: PathBuf::from(env!("CARGO_BIN_EXE_lumeter")),
            protected: Arc::new(ProtectedAccess::default()),
            home_dir: Some(home.to_path_buf()),
        },
        move |event| {
            let _ = tx.send(event);
        },
    );

    let wait_for = |wanted: &IngestEvent| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(event) = rx.recv_timeout(Duration::from_millis(100))
                && &event == wanted
            {
                return true;
            }
        }
        false
    };

    assert!(wait_for(&IngestEvent::Scan(None)));
    assert!(wait_for(&IngestEvent::IndexChanged));
    let reader = Index::open(&db_path).unwrap();
    let initial = reader.folder_quota(&claude.to_string_lossy()).unwrap();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].rounded_percent(), 15);

    std::fs::write(&claude_json, br#"{"cachedUsageUtilization": {"#).unwrap();
    handle.sender().check_quota();
    std::thread::sleep(Duration::from_millis(150));
    let kept = reader.folder_quota(&claude.to_string_lossy()).unwrap();
    assert_eq!(kept[0].rounded_percent(), 15);

    std::fs::write(
        &claude_json,
        serde_json::to_vec(&serde_json::json!({
            "cachedUsageUtilization": {
                "fetchedAtMs": 1_764_500_600_000_i64,
                "limits": [{ "kind": "five_hour", "percent": 62, "resets_at": reset }]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    handle.sender().check_quota();
    assert!(wait_for(&IngestEvent::QuotaChanged));
    let updated = reader.folder_quota(&claude.to_string_lossy()).unwrap();
    assert_eq!(updated[0].rounded_percent(), 62);

    std::fs::write(&claude_json, br#"{"numStartups": 5}"#).unwrap();
    handle.sender().check_quota();
    assert!(wait_for(&IngestEvent::QuotaChanged));
    let cleared = reader.folder_quota(&claude.to_string_lossy()).unwrap();
    assert_eq!(cleared.len(), 0);

    handle.stop();
}
