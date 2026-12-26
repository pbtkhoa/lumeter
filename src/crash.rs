use std::backtrace::Backtrace;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};

pub const CRASH_PREFIX: &str = "crash-";
pub const CRASH_EXTENSION: &str = "txt";
pub const KEPT_CRASHES: usize = 5;
pub const LOOP_CRASHES: usize = 3;
pub const LOOP_WINDOW: TimeDelta = TimeDelta::minutes(5);
pub const NOTICE_WINDOW: TimeDelta = TimeDelta::days(7);
const NAME_TIME: &str = "%Y-%m-%dT%H-%M-%S%.3fZ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crash {
    pub path: PathBuf,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashReport {
    pub version: String,
    pub os: String,
    pub at: DateTime<Utc>,
    pub thread: String,
    pub cause: String,
    pub backtrace: Option<String>,
}

impl CrashReport {
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = format!(
            "Lumeter {} crashed\nTime: {}\nOS: {}\nThread: {}\n{}\n",
            self.version,
            self.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            self.os,
            self.thread,
            self.cause,
        );
        if let Some(backtrace) = &self.backtrace {
            out.push_str("\nBacktrace:\n");
            out.push_str(backtrace);
            if !backtrace.ends_with('\n') {
                out.push('\n');
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterCrash {
    Restart,
    Stop,
}

#[must_use]
pub fn crash_file_name(at: DateTime<Utc>) -> String {
    format!("{CRASH_PREFIX}{}.{CRASH_EXTENSION}", at.format(NAME_TIME))
}

#[must_use]
pub fn parse_crash_file_name(name: &str) -> Option<DateTime<Utc>> {
    let stamp = name
        .strip_prefix(CRASH_PREFIX)?
        .strip_suffix(CRASH_EXTENSION)?
        .strip_suffix('.')?;
    NaiveDateTime::parse_from_str(stamp, NAME_TIME)
        .ok()
        .map(|naive| naive.and_utc())
}

#[must_use]
pub fn crashes(dir: &Path) -> Vec<Crash> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<Crash> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let at = parse_crash_file_name(name.to_str()?)?;
            Some(Crash {
                path: entry.path(),
                at,
            })
        })
        .collect();
    found.sort_by_key(|crash| std::cmp::Reverse(crash.at));
    found
}

#[must_use]
pub fn newest_crash(dir: &Path) -> Option<Crash> {
    crashes(dir).into_iter().next()
}

#[must_use]
pub fn recent_crash(dir: &Path, now: DateTime<Utc>) -> Option<Crash> {
    newest_crash(dir).filter(|crash| now - crash.at < NOTICE_WINDOW)
}

pub fn write_crash(dir: &Path, report: &CrashReport) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join(crash_file_name(report.at));
    fs::write(&path, report.render())?;
    for old in crashes(dir).into_iter().skip(KEPT_CRASHES) {
        let _ = fs::remove_file(old.path);
    }
    Ok(path)
}

#[must_use]
pub fn after_crash(dir: &Path, now: DateTime<Utc>) -> AfterCrash {
    let within_window = crashes(dir)
        .iter()
        .filter(|crash| now - crash.at <= LOOP_WINDOW)
        .count();
    if within_window >= LOOP_CRASHES {
        AfterCrash::Stop
    } else {
        AfterCrash::Restart
    }
}

#[must_use]
pub fn record_startup_error(dir: &Path, error: &anyhow::Error) -> AfterCrash {
    let kind = error
        .root_cause()
        .downcast_ref::<io::Error>()
        .map_or_else(|| "other".to_string(), |io| format!("{:?}", io.kind()));
    let report = CrashReport {
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: os_description(),
        at: Utc::now(),
        thread: thread_name(),
        cause: format!("Startup failed: {kind}"),
        backtrace: None,
    };
    let _ = write_crash(dir, &report);
    after_crash(dir, report.at)
}

pub fn install_crash_hook(dir: PathBuf) {
    let os = os_description();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    std::panic::set_hook(Box::new(move |info| {
        let place = info.location().map_or_else(
            || "unknown place".to_string(),
            |location| {
                format!(
                    "{}:{}:{}",
                    without_home(location.file(), home.as_deref()),
                    location.line(),
                    location.column()
                )
            },
        );
        let backtrace = Backtrace::force_capture().to_string();
        let report = CrashReport {
            version: env!("CARGO_PKG_VERSION").to_string(),
            os: os.clone(),
            at: Utc::now(),
            thread: thread_name(),
            cause: format!("Panicked at {place}"),
            backtrace: Some(without_home(&backtrace, home.as_deref())),
        };
        let _ = write_crash(&dir, &report);
        finish(after_crash(&dir, report.at));
    }));
}

pub fn install_silent_hook() {
    std::panic::set_hook(Box::new(|_| {}));
}

fn finish(after: AfterCrash) -> ! {
    match after {
        AfterCrash::Stop => unsafe { libc::_exit(0) },
        AfterCrash::Restart => std::process::abort(),
    }
}

fn thread_name() -> String {
    std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_string()
}

#[must_use]
pub fn without_home(text: &str, home: Option<&Path>) -> String {
    let Some(home) = home.and_then(Path::to_str).filter(|home| home.len() > 1) else {
        return text.to_string();
    };
    text.replace(home, "~")
}

#[must_use]
pub fn os_description() -> String {
    let version = os_version().map_or_else(String::new, |version| format!(" {version}"));
    format!("macOS{version} ({})", std::env::consts::ARCH)
}

fn os_version() -> Option<String> {
    let plist = fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").ok()?;
    let after_key = plist.split("<key>ProductVersion</key>").nth(1)?;
    let value = after_key
        .split("<string>")
        .nth(1)?
        .split("</string>")
        .next()?;
    Some(value.trim().to_string())
}
