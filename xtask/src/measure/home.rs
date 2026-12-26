use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};

const TODAY_MARK: &str = "measure-today";
const TODAY_REPLAY_MINUTES: &str = "2";

pub struct Tools {
    pub lumeter: PathBuf,
    pub fakelog: PathBuf,
    pub replay: PathBuf,
}

impl Tools {
    pub fn in_release(target: &Path) -> Self {
        let release = target.join("release");
        Self {
            lumeter: release.join("lumeter"),
            fakelog: release.join("fakelog"),
            replay: release.join("replay"),
        }
    }
}

fn run(command: &mut Command, what: &str) -> Result<()> {
    let status = command
        .stdout(Stdio::null())
        .status()
        .with_context(|| what.to_string())?;
    if !status.success() {
        bail!("{what} failed with {status}");
    }
    Ok(())
}

pub fn pristine(tools: &Tools, root: &Path, size: &str) -> Result<PathBuf> {
    let home = root.join(format!("{size}-pristine"));
    if !home.join("answer.json").is_file() {
        std::fs::create_dir_all(&home)?;
        println!("Writing the {size} fake logs into {}", home.display());
        run(
            Command::new(&tools.fakelog)
                .args(["--size", size, "--out"])
                .arg(&home),
            "fakelog",
        )?;
    }
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mark = home.join(TODAY_MARK);
    if std::fs::read_to_string(&mark).ok().as_deref() != Some(today.as_str()) {
        println!("Replaying {TODAY_REPLAY_MINUTES} minutes so today has Sessions");
        run(
            Command::new(&tools.replay)
                .arg("--home")
                .arg(&home)
                .args(["--minutes", TODAY_REPLAY_MINUTES]),
            "replay for today",
        )?;
        std::fs::write(&mark, &today)?;
    }
    Ok(home)
}

pub fn clone(source: &Path, destination: &Path) -> Result<()> {
    let _ = std::fs::remove_file(source.join("app.sock"));
    if destination.exists() {
        std::fs::remove_dir_all(destination)?;
    }
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    run(
        Command::new("cp")
            .arg("-c")
            .arg("-R")
            .arg(source)
            .arg(destination),
        "APFS clone",
    )
}

pub fn claude_folder(home: &Path) -> PathBuf {
    home.join(".claude")
}

pub fn turn_otel_on(home: &Path) -> Result<()> {
    let mut file = lumeter::settings::SettingsFile::load(home);
    let folder = claude_folder(home);
    file.update(|settings| {
        if !settings
            .otel_folders
            .iter()
            .any(|entry| entry.path == folder)
        {
            settings.otel_folders.push(lumeter::settings::OtelFolder {
                path: folder.clone(),
                keys: Vec::new(),
                created_env: false,
                created_file: false,
            });
        }
    })?;
    Ok(())
}

pub fn mark_reader_stale(home: &Path) -> Result<usize> {
    let conn = Connection::open(home.join("index.db"))?;
    let turns = conn.execute("UPDATE turn_aggregates SET reader_version = 0;", [])?;
    conn.execute("UPDATE request_journal SET reader_version = 0;", [])?;
    Ok(turns)
}

pub fn index_bytes(home: &Path) -> u64 {
    ["index.db", "index.db-wal"]
        .iter()
        .filter_map(|name| std::fs::metadata(home.join(name)).ok())
        .map(|meta| meta.len())
        .sum()
}

pub fn index_logical_bytes(home: &Path) -> Result<u64> {
    let conn = Connection::open_with_flags(
        home.join("index.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let pages: u64 = conn.query_row("PRAGMA page_count;", [], |row| row.get(0))?;
    let free: u64 = conn.query_row("PRAGMA freelist_count;", [], |row| row.get(0))?;
    let size: u64 = conn.query_row("PRAGMA page_size;", [], |row| row.get(0))?;
    Ok(pages.saturating_sub(free) * size)
}

pub fn outside_journal_bytes(home: &Path) -> Result<u64> {
    let conn = Connection::open_with_flags(
        home.join("index.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat WHERE name NOT LIKE '%journal%';",
        [],
        |row| row.get(0),
    )?)
}

pub fn journal_requests(home: &Path) -> Result<u64> {
    let conn = Connection::open_with_flags(
        home.join("index.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    Ok(
        conn.query_row("SELECT COUNT(*) FROM request_journal;", [], |row| {
            row.get(0)
        })?,
    )
}

pub fn answer_requests(home: &Path) -> Result<u64> {
    let answer: serde_json::Value =
        serde_json::from_slice(&std::fs::read(home.join("answer.json"))?)?;
    Ok(answer["agents"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, agent)| agent["requests"].as_u64())
        .sum())
}

pub fn index_span_days(home: &Path) -> Result<f64> {
    let conn = Connection::open_with_flags(
        home.join("index.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let (first, last): (i64, i64) = conn.query_row(
        "SELECT MIN(block_start_utc), MAX(block_start_utc) FROM turn_aggregates;",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "a millisecond span of a year fits an f64"
    )]
    Ok((last - first) as f64 / 86_400_000.0)
}

pub fn log_bytes(home: &Path) -> u64 {
    fn walk(path: &Path) -> u64 {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return 0;
        };
        if meta.is_file() {
            return meta.len();
        }
        if !meta.is_dir() {
            return 0;
        }
        std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| walk(&entry.path()))
            .sum()
    }
    [".claude", ".codex", ".gemini"]
        .iter()
        .map(|name| walk(&home.join(name)))
        .sum()
}

pub fn newest_main_transcript(home: &Path) -> Result<PathBuf> {
    let projects = claude_folder(home).join("projects");
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for project in std::fs::read_dir(&projects)?.flatten() {
        for entry in std::fs::read_dir(project.path())?.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "jsonl") {
                continue;
            }
            let modified = entry.metadata()?.modified()?;
            if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
                newest = Some((modified, path));
            }
        }
    }
    newest
        .map(|(_, path)| path)
        .context("no Claude Code transcript in the fake HOME")
}
