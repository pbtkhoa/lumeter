use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{TimeDelta, TimeZone, Utc};
use lumeter::crash::{
    AfterCrash, CrashReport, KEPT_CRASHES, after_crash, crash_file_name, crashes,
    install_crash_hook, newest_crash, parse_crash_file_name, recent_crash, without_home,
    write_crash,
};
use tempfile::TempDir;

const CHILD_DIR: &str = "LUMETER_TEST_CRASH_DIR";

fn report_at(at: chrono::DateTime<Utc>) -> CrashReport {
    CrashReport {
        version: "0.1.0".to_string(),
        os: "macOS 26.3 (aarch64)".to_string(),
        at,
        thread: "main".to_string(),
        cause: "Panicked at src/ui/tray.rs:10:5".to_string(),
        backtrace: Some("   0: lumeter::main\n".to_string()),
    }
}

fn base() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 14, 2, 0).unwrap()
}

#[test]
fn the_file_name_carries_the_time() {
    let at = base() + TimeDelta::milliseconds(123);
    let name = crash_file_name(at);
    assert_eq!(name, "crash-2026-12-01T14-02-00.123Z.txt");
    assert_eq!(parse_crash_file_name(&name), Some(at));
    assert_eq!(parse_crash_file_name("crash-notes.txt"), None);
    assert_eq!(parse_crash_file_name("index.db"), None);
}

#[test]
fn only_the_five_newest_are_kept() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("index.db"), b"").unwrap();
    for minute in 0..8 {
        write_crash(dir.path(), &report_at(base() + TimeDelta::minutes(minute))).unwrap();
    }

    let kept = crashes(dir.path());
    assert_eq!(kept.len(), KEPT_CRASHES);
    assert_eq!(kept[0].at, base() + TimeDelta::minutes(7));
    assert_eq!(kept[4].at, base() + TimeDelta::minutes(3));
    assert!(dir.path().join("index.db").exists());
    assert_eq!(
        newest_crash(dir.path()).unwrap().at,
        base() + TimeDelta::minutes(7)
    );
}

#[test]
fn the_report_has_no_data() {
    let text = report_at(base()).render();
    assert_eq!(
        text,
        "Lumeter 0.1.0 crashed\nTime: 2026-12-01T14:02:00.000Z\nOS: macOS 26.3 (aarch64)\nThread: main\nPanicked at src/ui/tray.rs:10:5\n\nBacktrace:\n   0: lumeter::main\n"
    );
    assert_eq!(
        without_home(
            "/Users/someone/.cargo/registry/x.rs",
            Some(Path::new("/Users/someone"))
        ),
        "~/.cargo/registry/x.rs"
    );
}

#[test]
fn the_third_crash_in_five_minutes_stops_the_restarts() {
    let dir = TempDir::new().unwrap();
    write_crash(dir.path(), &report_at(base())).unwrap();
    assert_eq!(after_crash(dir.path(), base()), AfterCrash::Restart);

    write_crash(dir.path(), &report_at(base() + TimeDelta::seconds(10))).unwrap();
    assert_eq!(
        after_crash(dir.path(), base() + TimeDelta::seconds(10)),
        AfterCrash::Restart
    );

    write_crash(dir.path(), &report_at(base() + TimeDelta::seconds(20))).unwrap();
    assert_eq!(
        after_crash(dir.path(), base() + TimeDelta::seconds(20)),
        AfterCrash::Stop
    );

    let later = base() + TimeDelta::minutes(30);
    write_crash(dir.path(), &report_at(later)).unwrap();
    assert_eq!(after_crash(dir.path(), later), AfterCrash::Restart);
}

#[test]
fn the_notice_shows_the_newest_crash_for_seven_days() {
    let dir = TempDir::new().unwrap();
    assert_eq!(recent_crash(dir.path(), base()), None);

    write_crash(dir.path(), &report_at(base())).unwrap();
    let crash = recent_crash(dir.path(), base() + TimeDelta::days(6)).unwrap();
    assert_eq!(crash.at, base());
    assert_eq!(recent_crash(dir.path(), base() + TimeDelta::days(7)), None);
}

fn run_crashing_child(dir: &Path) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child", "--nocapture", "--test-threads=1"])
        .env(CHILD_DIR, dir)
        .env("RUST_BACKTRACE", "0")
        .output()
        .unwrap()
}

#[test]
fn crash_child() {
    let Some(dir) = std::env::var_os(CHILD_DIR).map(PathBuf::from) else {
        return;
    };
    install_crash_hook(dir);
    let worker = std::thread::Builder::new()
        .name("watch".to_string())
        .spawn(|| {
            let secret = std::env::var("LUMETER_TEST_NEVER_SET").ok();
            secret.expect("prompt text that must stay out of the file");
        })
        .unwrap();
    let _ = worker.join();
    std::thread::sleep(std::time::Duration::from_secs(5));
}

#[test]
fn a_panic_on_any_thread_writes_a_file_and_ends_the_process() {
    use std::os::unix::process::ExitStatusExt;

    let dir = TempDir::new().unwrap();
    let output = run_crashing_child(dir.path());

    assert_eq!(output.status.signal(), Some(libc::SIGABRT));
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let files = crashes(dir.path());
    assert_eq!(files.len(), 1);
    let text = fs::read_to_string(&files[0].path).unwrap();
    assert!(text.starts_with(&format!("Lumeter {} crashed\n", env!("CARGO_PKG_VERSION"))));
    assert!(text.contains("Thread: watch\n"));
    assert!(text.contains("Panicked at tests/crash_files.rs:"));
    assert!(text.contains("\nBacktrace:\n"));
    assert!(!text.contains("prompt text"));

    let second = run_crashing_child(dir.path());
    assert_eq!(second.status.signal(), Some(libc::SIGABRT));

    let third = run_crashing_child(dir.path());
    assert_eq!(third.status.code(), Some(0));
    assert_eq!(crashes(dir.path()).len(), 3);
}
