use std::io::Write;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use super::plan::{
    PlannedFile, RereadScope, ScanPlan, SessionPlan, pending_bytes, plan_reread_with_holders,
    plan_scan_with_scope,
};
use super::session::{ScanItem, ScanSink, ScanWriter, parse_file, parse_session, session_end};
use super::{
    MOST_SCAN_PASSES, SCAN_CHUNK_BYTES, folder_names, now_ms, rereads_left, rereads_planned,
    resolve_protected_folders,
};
use crate::index::{Index, keep_statement_journals_in_memory};
use crate::model::FileCursor;
use crate::project::{OsFileSystem, ProtectedAccess};
use crate::settings::Settings;
use crate::source::folders::Holder;

pub const SCAN_COMMAND: &str = "__scan";
pub const REREAD_COMMAND: &str = "__reread";
pub const RESOLVE_COMMAND: &str = "__resolve-protected";
pub const INDEX_FLAG: &str = "--index";
pub const READ_PROTECTED_FLAG: &str = "--read-protected";
pub const SKIP_VERSION_REREAD_FLAG: &str = "--skip-version-reread";
pub const SETTINGS_FLAG: &str = "--settings";
pub const HOLDER_FLAG: &str = "--holder";
pub const CURSOR_HOLDER_FLAG: &str = "--cursor-holder";
pub const ONE_PARSER_FLAG: &str = "--one-parser";
pub(super) const TOTAL: &str = "total";
pub(super) const FILE: &str = "file";
pub(super) const PROGRESS: &str = "progress";
pub(super) const CRASH: &str = "crash";
pub(super) const DENIED: &str = "denied";

const QUEUED_CHUNKS: usize = 2;
const FILES_AHEAD: usize = 32;
const MOST_PARSERS: usize = 4;
const SCAN_CHECKPOINT_PAGES: i64 = 16_384;
const SCAN_CACHE_KIB: i64 = 8 * 1024;
const FINAL_CHECKPOINT_WAIT: Duration = Duration::from_millis(200);
pub(crate) const BATCH_OPEN_AT_MOST: Duration = Duration::from_millis(250);

fn report(kind: &str, value: &dyn std::fmt::Display) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{kind} {value}").context("parent stopped reading")?;
    out.flush().context("parent stopped reading")?;
    Ok(())
}

enum Parsed {
    Item(ScanItem),
    Failed {
        error: anyhow::Error,
        crashed_file: Option<String>,
    },
}

struct ParseSink<'c> {
    cursors: &'c Mutex<Index>,
    items: &'c SyncSender<Parsed>,
    parent: libc::pid_t,
    names_files: bool,
}

impl ScanSink for ParseSink<'_> {
    fn cursor(&mut self, path: &str) -> Result<Option<FileCursor>> {
        lock(self.cursors).get_cursor(path)
    }

    fn push(&mut self, item: ScanItem) -> Result<()> {
        if parent_pid() != self.parent {
            bail!("parent is gone");
        }
        if self.names_files
            && let ScanItem::FileStart(path) = &item
        {
            report(FILE, path)?;
        }
        self.items
            .send(Parsed::Item(item))
            .map_err(|_| anyhow!("writer stopped"))
    }
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn parent_pid() -> libc::pid_t {
    unsafe { libc::getppid() }
}

struct ChildArgs {
    db_path: PathBuf,
    read_protected: bool,
    skip_version_reread: bool,
    one_parser: bool,
    settings: Option<PathBuf>,
    holders: Vec<Holder>,
    folders: Vec<PathBuf>,
}

fn parse_args(args: &[String]) -> Result<ChildArgs> {
    let mut args = args.iter();
    match args.next() {
        Some(flag) if flag == INDEX_FLAG => {}
        _ => bail!("missing {INDEX_FLAG}"),
    }
    let db_path = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("missing index path"))?;
    let mut read_protected = false;
    let mut skip_version_reread = false;
    let mut one_parser = false;
    let mut settings = None;
    let mut holders = Vec::new();
    let mut folders = Vec::new();
    while let Some(arg) = args.next() {
        if arg == READ_PROTECTED_FLAG {
            read_protected = true;
        } else if arg == SKIP_VERSION_REREAD_FLAG {
            skip_version_reread = true;
        } else if arg == ONE_PARSER_FLAG {
            one_parser = true;
        } else if arg == SETTINGS_FLAG {
            settings = args.next().map(PathBuf::from);
        } else if arg == HOLDER_FLAG || arg == CURSOR_HOLDER_FLAG {
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| anyhow!("missing path after {arg}"))?;
            holders.push(Holder {
                path,
                listable: arg == HOLDER_FLAG,
            });
        } else {
            folders.push(PathBuf::from(arg));
        }
    }
    Ok(ChildArgs {
        db_path,
        read_protected,
        skip_version_reread,
        one_parser,
        settings,
        holders,
        folders,
    })
}

struct OffFolders {
    settings: Option<PathBuf>,
    seen: Option<std::time::SystemTime>,
    off: Vec<PathBuf>,
}

impl OffFolders {
    fn new(settings: Option<PathBuf>) -> Self {
        Self {
            settings,
            seen: None,
            off: Vec::new(),
        }
    }

    fn contains(&mut self, folder: &std::path::Path) -> bool {
        let Some(path) = &self.settings else {
            return false;
        };
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if modified != self.seen {
            self.seen = modified;
            self.off = Settings::read(path).off_folders;
        }
        self.off.iter().any(|off| off == folder)
    }
}

fn reread_sessions(
    plan: &ScanPlan,
    sink: &mut RereadSink<'_, '_>,
    off: &mut OffFolders,
) -> Result<()> {
    for session in &plan.sessions {
        if off.contains(&plan.folders[session.folder].dir) {
            continue;
        }
        sink.current_file = None;
        let parsed = panic::catch_unwind(AssertUnwindSafe(|| {
            parse_session(plan, session, &OsFileSystem, SCAN_CHUNK_BYTES, sink)
        }));
        let Ok(result) = parsed else {
            if let Some(path) = &sink.current_file {
                report(CRASH, path)?;
            }
            bail!("parser panicked");
        };
        result?;
    }
    Ok(())
}

struct FileJob<'p> {
    session: &'p SessionPlan,
    file: &'p PlannedFile,
    ends_session: bool,
    items: SyncSender<Parsed>,
}

struct FileJobs<'p> {
    plan: &'p ScanPlan,
    session: usize,
    file: usize,
    off: OffFolders,
    in_order: Option<SyncSender<Receiver<Parsed>>>,
}

impl<'p> FileJobs<'p> {
    fn next(&mut self) -> Option<FileJob<'p>> {
        let plan = self.plan;
        loop {
            let session = plan.sessions.get(self.session)?;
            let is_skipped = self.file == 0 && self.off.contains(&plan.folders[session.folder].dir);
            if is_skipped || self.file >= session.files.len() {
                self.session += 1;
                self.file = 0;
                continue;
            }
            let file = &session.files[self.file];
            self.file += 1;
            let (items, received) = sync_channel(QUEUED_CHUNKS);
            self.in_order.as_ref()?.send(received).ok()?;
            return Some(FileJob {
                session,
                file,
                ends_session: self.file == session.files.len(),
                items,
            });
        }
    }

    fn stop(&mut self) {
        self.in_order = None;
        self.session = self.plan.sessions.len();
    }
}

struct FileParsers<'p> {
    plan: &'p ScanPlan,
    jobs: Mutex<FileJobs<'p>>,
    cursors: Mutex<Index>,
    parent: libc::pid_t,
    names_files: bool,
}

impl FileParsers<'_> {
    fn run(&self) {
        crate::platform::lower_scan_priority();
        loop {
            let Some(job) = lock(&self.jobs).next() else {
                break;
            };
            if let Err(failed) = self.parse(&job) {
                self.give_up(job, failed);
                return;
            }
        }
        lock(&self.jobs).stop();
    }

    fn give_up(&self, job: FileJob<'_>, failed: Parsed) {
        let _ = job.items.send(failed);
        drop(job);
        lock(&self.jobs).stop();
    }

    fn parse(&self, job: &FileJob<'_>) -> std::result::Result<(), Parsed> {
        let mut sink = ParseSink {
            cursors: &self.cursors,
            items: &job.items,
            parent: self.parent,
            names_files: self.names_files,
        };
        let parsed = panic::catch_unwind(AssertUnwindSafe(|| {
            parse_file(
                self.plan,
                job.session,
                job.file,
                &OsFileSystem,
                SCAN_CHUNK_BYTES,
                &mut sink,
            )?;
            if job.ends_session {
                sink.push(session_end(job.session))?;
            }
            anyhow::Ok(())
        }));
        match parsed {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(Parsed::Failed {
                error,
                crashed_file: None,
            }),
            Err(_) => Err(Parsed::Failed {
                error: anyhow!("parser panicked"),
                crashed_file: Some(job.file.path.to_string_lossy().to_string()),
            }),
        }
    }
}

fn parsers_for(pending: u64, one_parser: bool) -> usize {
    if one_parser {
        return 1;
    }
    let cores = thread::available_parallelism().map_or(1, usize::from);
    let worth_it = usize::try_from(pending / SCAN_CHUNK_BYTES).unwrap_or(usize::MAX);
    worth_it.min(cores / 2).clamp(1, MOST_PARSERS)
}

pub fn run_scan_child(args: &[String]) -> Result<()> {
    crate::platform::lower_scan_priority();
    let parent = parent_pid();
    let ChildArgs {
        db_path,
        read_protected,
        skip_version_reread,
        one_parser,
        settings,
        holders,
        folders,
    } = parse_args(args)?;
    let protected = Arc::new(ProtectedAccess::new(read_protected));
    let scope = if skip_version_reread {
        RereadScope::ForkOnly
    } else {
        RereadScope::All
    };

    keep_statement_journals_in_memory()?;
    let mut index = Index::open_fast(&db_path)?;
    index
        .conn()
        .pragma_update(None, "wal_autocheckpoint", SCAN_CHECKPOINT_PAGES)?;
    index
        .conn()
        .pragma_update(None, "cache_size", -SCAN_CACHE_KIB)?;
    let mut done = 0u64;
    for pass in 0..MOST_SCAN_PASSES {
        let mut plan = plan_scan_with_scope(&mut index, &folders, &holders, scope)?;
        plan.protected = protected.clone();
        if pass > 0 && !rereads_left(&plan) {
            break;
        }
        let pending = pending_bytes(&index, &plan)?;
        report(TOTAL, &(done + pending))?;
        run_pass(
            &db_path,
            &plan,
            &mut index,
            parent,
            &mut done,
            OffFolders::new(settings.clone()),
            parsers_for(pending, one_parser),
        )?;
        if !rereads_planned(&index, &plan)? {
            break;
        }
    }
    let mut off = OffFolders::new(settings);
    let read: Vec<PathBuf> = folders
        .into_iter()
        .filter(|folder| !off.contains(folder))
        .collect();
    index.mark_folders_read(&folder_names(&read), now_ms())?;
    index.conn().busy_timeout(FINAL_CHECKPOINT_WAIT)?;
    let _ = index
        .conn()
        .query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |_| Ok(()));
    if protected.take_denied() {
        report(DENIED, &1)?;
    }
    Ok(())
}

struct RereadSink<'i, 'p> {
    index: &'i mut Index,
    writer: ScanWriter<'p>,
    parent: libc::pid_t,
    current_file: Option<String>,
    done: &'i mut u64,
}

impl ScanSink for RereadSink<'_, '_> {
    fn cursor(&mut self, path: &str) -> Result<Option<FileCursor>> {
        self.index.get_cursor(path)
    }

    fn push(&mut self, item: ScanItem) -> Result<()> {
        if parent_pid() != self.parent {
            bail!("parent is gone");
        }
        let bytes = match &item {
            ScanItem::FileStart(path) => {
                report(FILE, path)?;
                self.current_file = Some(path.clone());
                0
            }
            ScanItem::Chunk(chunk) => chunk.bytes,
            ScanItem::SessionEnd { .. } => 0,
        };
        let is_chunk = matches!(item, ScanItem::Chunk(_));
        self.writer.apply(self.index, item)?;
        if is_chunk {
            *self.done += bytes;
            report(PROGRESS, self.done)?;
        }
        Ok(())
    }
}

pub fn run_reread_child(args: &[String]) -> Result<()> {
    crate::platform::lower_reread_priority();
    let parent = parent_pid();
    let ChildArgs {
        db_path,
        read_protected,
        settings,
        holders,
        folders,
        ..
    } = parse_args(args)?;
    let protected = Arc::new(ProtectedAccess::new(read_protected));

    let mut index = Index::open_fast(&db_path)?;
    let mut plan = plan_reread_with_holders(&mut index, &folders, &holders)?;
    plan.protected = protected.clone();
    let mut done = 0u64;
    report(TOTAL, &pending_bytes(&index, &plan)?)?;

    let mut off = OffFolders::new(settings);
    let mut sink = RereadSink {
        index: &mut index,
        writer: ScanWriter::new(&plan),
        parent,
        current_file: None,
        done: &mut done,
    };
    reread_sessions(&plan, &mut sink, &mut off)?;
    if protected.take_denied() {
        report(DENIED, &1)?;
    }
    Ok(())
}

pub fn run_resolve_child(args: &[String]) -> Result<()> {
    crate::platform::lower_scan_priority();
    let ChildArgs { db_path, .. } = parse_args(args)?;
    let mut index = Index::open_fast(&db_path)?;
    let outcome = resolve_protected_folders(&mut index, &OsFileSystem)?;
    if outcome.denied {
        report(DENIED, &1)?;
    }
    Ok(())
}

fn run_pass(
    db_path: &std::path::Path,
    plan: &ScanPlan,
    index: &mut Index,
    parent: libc::pid_t,
    done: &mut u64,
    off: OffFolders,
    parsers: usize,
) -> Result<()> {
    let files_ahead = if parsers == 1 { 1 } else { FILES_AHEAD };
    let (in_order, files) = sync_channel(files_ahead);
    let workers = FileParsers {
        plan,
        jobs: Mutex::new(FileJobs {
            plan,
            session: 0,
            file: 0,
            off,
            in_order: Some(in_order),
        }),
        cursors: Mutex::new(Index::open_fast(db_path)?),
        parent,
        names_files: parsers == 1,
    };
    thread::scope(|scope| {
        for _ in 0..parsers {
            scope.spawn(|| workers.run());
        }
        let mut items = ItemsInOrder {
            files,
            current: None,
        };
        let written = write_in_batches(index, plan, &mut items, done);
        drop(items);
        written.and(index.rollback_batch())
    })
}

struct ItemsInOrder {
    files: Receiver<Receiver<Parsed>>,
    current: Option<Receiver<Parsed>>,
}

fn receive<T>(
    from: &Receiver<T>,
    wait: Option<Duration>,
) -> std::result::Result<T, RecvTimeoutError> {
    match wait {
        Some(wait) => from.recv_timeout(wait),
        None => from.recv().map_err(|_| RecvTimeoutError::Disconnected),
    }
}

impl ItemsInOrder {
    fn next(&mut self, wait: Option<Duration>) -> std::result::Result<Parsed, RecvTimeoutError> {
        loop {
            if let Some(file) = &self.current {
                match receive(file, wait) {
                    Err(RecvTimeoutError::Disconnected) => self.current = None,
                    parsed => return parsed,
                }
            }
            self.current = Some(receive(&self.files, wait)?);
        }
    }
}

struct Batch<'i> {
    index: &'i mut Index,
    opened: Option<Instant>,
    bytes: u64,
}

impl Batch<'_> {
    fn time_left(&self) -> Option<Duration> {
        self.opened
            .map(|opened| BATCH_OPEN_AT_MOST.saturating_sub(opened.elapsed()))
    }

    fn commit(&mut self, done: u64) -> Result<()> {
        self.index.commit_batch()?;
        self.opened = None;
        if self.bytes > 0 {
            self.bytes = 0;
            report(PROGRESS, &done)?;
        }
        Ok(())
    }
}

fn write_in_batches(
    index: &mut Index,
    plan: &ScanPlan,
    items: &mut ItemsInOrder,
    done: &mut u64,
) -> Result<()> {
    let mut writer = ScanWriter::new(plan);
    let mut batch = Batch {
        index,
        opened: None,
        bytes: 0,
    };
    loop {
        let item = match items.next(batch.time_left()) {
            Ok(Parsed::Item(item)) => item,
            Ok(Parsed::Failed {
                error,
                crashed_file,
            }) => {
                batch.commit(*done)?;
                if let Some(path) = crashed_file {
                    report(CRASH, &path)?;
                }
                return Err(error);
            }
            Err(RecvTimeoutError::Timeout) => {
                batch.commit(*done)?;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let bytes = match &item {
            ScanItem::Chunk(chunk) => chunk.bytes,
            _ => 0,
        };
        batch.index.begin_batch()?;
        batch.opened.get_or_insert_with(Instant::now);
        writer.apply(batch.index, item)?;
        *done += bytes;
        batch.bytes += bytes;
        if batch.time_left() == Some(Duration::ZERO) {
            batch.commit(*done)?;
        }
    }
    batch.commit(*done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::plan_scan;

    #[test]
    fn a_failed_file_reaches_the_writer_while_the_queue_behind_it_is_full() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(".claude");
        let project = folder.join("projects").join("-work-demo");
        std::fs::create_dir_all(&project).unwrap();
        for session in 0..FILES_AHEAD + 8 {
            let line = "{\"type\":\"user\",\"timestamp\":\"2026-11-20T09:00:00.000Z\"}\n";
            std::fs::write(project.join(format!("s-{session}.jsonl")), line).unwrap();
        }
        let db = home.path().join("index.db");
        let mut index = Index::open(&db).unwrap();
        let plan = plan_scan(&mut index, &[folder]).unwrap();
        let (in_order, files) = sync_channel(FILES_AHEAD);
        let workers = FileParsers {
            plan: &plan,
            jobs: Mutex::new(FileJobs {
                plan: &plan,
                session: 0,
                file: 0,
                off: OffFolders::new(None),
                in_order: Some(in_order),
            }),
            cursors: Mutex::new(index),
            parent: parent_pid(),
            names_files: false,
        };
        let mut items = ItemsInOrder {
            files,
            current: None,
        };

        thread::scope(|scope| {
            let failing = lock(&workers.jobs).next().unwrap();
            assert!(items.next(Some(Duration::ZERO)).is_err());
            let (locked, is_locked) = sync_channel(1);
            let queue = &workers.jobs;
            scope.spawn(move || {
                let mut jobs = lock(queue);
                locked.send(()).unwrap();
                while jobs.next().is_some() {}
            });
            is_locked.recv().unwrap();
            let failed = Parsed::Failed {
                error: anyhow!("unreadable"),
                crashed_file: None,
            };
            scope.spawn(|| workers.give_up(failing, failed));
            let received = items.next(Some(Duration::from_secs(10)));
            drop(items);
            assert!(matches!(received, Ok(Parsed::Failed { .. })));
        });
    }
}
