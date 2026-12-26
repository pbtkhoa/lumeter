use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::plan::file_identity;
use super::{IngestEvent, ScanProgress, child};
use crate::index::{CURRENT_READER_VERSION, Index, ScanSkip};
use crate::source::folders::Holder;

pub type ChildSlot = Arc<Mutex<Option<Child>>>;

const CRASHES_BEFORE_SKIP: u32 = 3;
const MOST_RUNS: u32 = 30;
const REFRESH_EVERY: Duration = Duration::from_secs(1);

pub struct StartupScan<'a> {
    pub exe: &'a Path,
    pub db_path: &'a Path,
    pub claude_dirs: &'a [PathBuf],
    pub holders: &'a [Holder],
    pub settings_path: Option<&'a Path>,
    pub read_protected: bool,
    pub skip_version_reread: bool,
    pub child: &'a ChildSlot,
    pub stopping: &'a AtomicBool,
}

pub fn kill(slot: &ChildSlot) {
    if let Ok(mut guard) = slot.lock()
        && let Some(child) = guard.as_mut()
    {
        let _ = child.kill();
    }
}

enum Line {
    Total(u64),
    File(String),
    Crash(String),
    Progress(u64),
    Denied,
}

fn parse_line(line: &str) -> Option<Line> {
    let (kind, value) = line.split_once(' ')?;
    match kind {
        child::TOTAL => value.parse().ok().map(Line::Total),
        child::FILE => Some(Line::File(value.to_string())),
        child::CRASH => Some(Line::Crash(value.to_string())),
        child::PROGRESS => value.parse().ok().map(Line::Progress),
        child::DENIED => Some(Line::Denied),
        _ => None,
    }
}

struct Run {
    finished: bool,
    denied: bool,
    last_file: Option<String>,
}

fn spawn(
    mut command: Command,
    slot: &ChildSlot,
    stopping: &AtomicBool,
) -> Option<std::process::ChildStdout> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut process = command.spawn().ok()?;
    let stdout = process.stdout.take()?;
    let mut guard = slot.lock().ok()?;
    if stopping.load(Ordering::SeqCst) {
        let _ = process.kill();
        let _ = process.wait();
        return None;
    }
    *guard = Some(process);
    Some(stdout)
}

fn finish(slot: &ChildSlot) -> bool {
    let process = slot.lock().ok().and_then(|mut guard| guard.take());
    process
        .and_then(|mut p| p.wait().ok())
        .is_some_and(|status| status.success())
}

fn child_command(subcommand: &str, scan: &StartupScan<'_>, one_parser: bool) -> Command {
    let mut command = Command::new(scan.exe);
    command
        .arg(subcommand)
        .arg(child::INDEX_FLAG)
        .arg(scan.db_path);
    if scan.read_protected {
        command.arg(child::READ_PROTECTED_FLAG);
    }
    if scan.skip_version_reread && subcommand == child::SCAN_COMMAND {
        command.arg(child::SKIP_VERSION_REREAD_FLAG);
    }
    if one_parser {
        command.arg(child::ONE_PARSER_FLAG);
    }
    if let Some(settings) = scan.settings_path {
        command.arg(child::SETTINGS_FLAG).arg(settings);
    }
    for holder in scan.holders {
        let flag = if holder.listable {
            child::HOLDER_FLAG
        } else {
            child::CURSOR_HOLDER_FLAG
        };
        command.arg(flag).arg(&holder.path);
    }
    command.args(scan.claude_dirs);
    command
}

pub fn run_resolve_child(
    exe: &Path,
    db_path: &Path,
    slot: &ChildSlot,
    stopping: &AtomicBool,
) -> bool {
    let mut command = Command::new(exe);
    command
        .arg(child::RESOLVE_COMMAND)
        .arg(child::INDEX_FLAG)
        .arg(db_path);
    let Some(stdout) = spawn(command, slot, stopping) else {
        return false;
    };
    let denied = BufReader::new(stdout)
        .lines()
        .map_while(Result::ok)
        .any(|line| matches!(parse_line(&line), Some(Line::Denied)));
    finish(slot);
    denied
}

fn run_once<F: Fn(IngestEvent)>(
    subcommand: &str,
    scan: &StartupScan<'_>,
    one_parser: bool,
    started: Instant,
    last_refresh: &mut Option<Instant>,
    on_event: &F,
) -> Option<Run> {
    let stdout = spawn(
        child_command(subcommand, scan, one_parser),
        scan.child,
        scan.stopping,
    )?;
    let mut total = 0u64;
    let mut last_file = None;
    let mut crashed_file = None;
    let mut denied = false;
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else {
            break;
        };
        match parse_line(&line) {
            Some(Line::Total(bytes)) => total = bytes,
            Some(Line::File(path)) => last_file = Some(path),
            Some(Line::Crash(path)) => crashed_file = Some(path),
            Some(Line::Denied) => denied = true,
            Some(Line::Progress(done))
                if last_refresh.is_none_or(|at| at.elapsed() >= REFRESH_EVERY) =>
            {
                *last_refresh = Some(Instant::now());
                on_event(IngestEvent::Scan(Some(ScanProgress {
                    done,
                    total,
                    started,
                })));
                on_event(IngestEvent::IndexChanged);
            }
            Some(Line::Progress(_)) | None => {}
        }
    }
    let finished = finish(scan.child);
    Some(Run {
        finished,
        denied,
        last_file: crashed_file.or(last_file),
    })
}

fn record_skip(index: &mut Index, claude_dirs: &[PathBuf], path: &str) {
    let Some(identity) = file_identity(Path::new(path)) else {
        return;
    };
    let data_folder = claude_dirs
        .iter()
        .find(|dir| Path::new(path).starts_with(dir))
        .map_or_else(String::new, |dir| dir.to_string_lossy().to_string());
    let at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let _ = index.record_scan_skip(
        &data_folder,
        path,
        ScanSkip {
            inode: identity.inode,
            size: identity.size,
            reader_version: CURRENT_READER_VERSION,
        },
        at_ms,
    );
}

#[derive(Clone, Copy)]
enum ScanReportMode {
    WithProgress,
    BackgroundOnly,
}

pub fn run_startup_scan<F: Fn(IngestEvent)>(
    scan: &StartupScan<'_>,
    index: &mut Index,
    on_event: &F,
) -> bool {
    run_child_loop(
        child::SCAN_COMMAND,
        ScanReportMode::WithProgress,
        scan,
        index,
        on_event,
    )
}

pub fn run_reread<F: Fn(IngestEvent)>(
    scan: &StartupScan<'_>,
    index: &mut Index,
    on_event: &F,
) -> bool {
    run_child_loop(
        child::REREAD_COMMAND,
        ScanReportMode::BackgroundOnly,
        scan,
        index,
        on_event,
    )
}

fn run_child_loop<F: Fn(IngestEvent)>(
    subcommand: &str,
    report_mode: ScanReportMode,
    scan: &StartupScan<'_>,
    index: &mut Index,
    on_event: &F,
) -> bool {
    let started = Instant::now();
    let mut last_refresh = None;
    let mut crashes: HashMap<Option<String>, u32> = HashMap::new();
    let mut runs = 0;
    let mut denied = false;
    let mut one_parser = false;
    while runs < MOST_RUNS && !scan.stopping.load(Ordering::SeqCst) {
        runs += 1;
        let Some(run) = run_once(
            subcommand,
            scan,
            one_parser,
            started,
            &mut last_refresh,
            on_event,
        ) else {
            break;
        };
        denied |= run.denied;
        if run.finished || scan.stopping.load(Ordering::SeqCst) {
            break;
        }
        if run.last_file.is_none() && !one_parser {
            one_parser = true;
            continue;
        }
        let count = crashes.entry(run.last_file.clone()).or_insert(0);
        *count += 1;
        if *count < CRASHES_BEFORE_SKIP {
            continue;
        }
        if *count > CRASHES_BEFORE_SKIP {
            break;
        }
        match run.last_file {
            Some(path) => record_skip(index, scan.claude_dirs, &path),
            None => break,
        }
    }
    if matches!(report_mode, ScanReportMode::WithProgress) {
        on_event(IngestEvent::Scan(None));
    }
    denied
}
