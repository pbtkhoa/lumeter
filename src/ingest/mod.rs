pub mod child;
mod plan;
mod session;
mod supervisor;

use crate::index::{CURRENT_READER_VERSION, HistoryCut, Index};
use crate::model::Usage;
use crate::otel::{OTEL_PORT, OtelApiRequest, OtelHandle, spawn_otel};
use crate::price::PriceTable;
use crate::project::{FileSystem, OsFileSystem, ProjectCache, ProtectedAccess, read_git_root};
use crate::quota::QuotaWindow;
use crate::quota::antigravity::read_latest_antigravity_exhausted;
use crate::quota::claude::{ReadQuotaOutcome, claude_json_path, read_claude_quota};
use crate::quota::codex::read_latest_rollout_quota;
use crate::settings::Settings;
use crate::source::folders::FolderAgent;
use crate::source::watch::Changed;
use anyhow::Result;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

pub use crate::source::folders::{Holder, ScanFolders};
use child::BATCH_OPEN_AT_MOST;
pub use child::{REREAD_COMMAND, RESOLVE_COMMAND, SCAN_COMMAND};
pub use plan::{
    RereadScope, ScanPlan, SessionPlan, plan_reread_with_holders, plan_scan,
    plan_scan_with_holders, plan_scan_with_scope,
};
pub use session::{ScanItem, ScanSink, ScanWriter, parse_session};

pub const SCAN_CHUNK_BYTES: u64 = 16 * 1024 * 1024;
pub const MOST_SCAN_PASSES: usize = 3;
pub const RELIST_EVERY: Duration = Duration::from_mins(10);

#[derive(Debug, Clone, Default)]
pub struct SessionVerification {
    pub session_id: String,
    pub cost_state_usage: HashMap<String, Usage>,
    pub total_indexed_usage: HashMap<String, Usage>,
    pub cost_state_cost_usd: Option<f64>,
    pub computed_cost_usd: f64,
    pub tokens_match: bool,
    pub cost_matches: bool,
}

#[derive(Debug, Clone, Default)]
pub struct IngestReport {
    pub finished_sessions_count: usize,
    pub token_mismatches_count: usize,
    pub cost_matches_count: usize,
    pub entries_ingested: usize,
    pub quota_updated: bool,
    pub verifications: Vec<SessionVerification>,
}

impl IngestReport {
    fn absorb(&mut self, later: Self) {
        self.entries_ingested += later.entries_ingested;
        self.quota_updated |= later.quota_updated;
        for verification in later.verifications {
            self.verifications
                .retain(|v| v.session_id != verification.session_id);
            self.verifications.push(verification);
        }
        self.finished_sessions_count = self.verifications.len();
        self.token_mismatches_count = self
            .verifications
            .iter()
            .filter(|v| !v.tokens_match)
            .count();
        self.cost_matches_count = self.verifications.iter().filter(|v| v.cost_matches).count();
    }
}

#[must_use]
pub fn rereads_left(plan: &ScanPlan) -> bool {
    plan.sessions.iter().any(|session| session.stale)
}

pub fn rereads_planned(index: &Index, plan: &ScanPlan) -> Result<bool> {
    let marked = index.sessions_to_reread()?;
    Ok(plan
        .sessions
        .iter()
        .any(|session| marked.contains(&session.session_id)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanProgress {
    pub done: u64,
    pub total: u64,
    pub started: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestEvent {
    IndexChanged,
    IndexRecovered(PathBuf),
    QuotaChanged,
    Scan(Option<ScanProgress>),
    Rescanned(PathBuf),
    HistoryDeleted,
    ProtectedDenied,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IngestCommand {
    Trigger(Changed),
    CheckQuota,
    StoreQuota {
        folder: PathBuf,
        agent: &'static str,
        windows: Vec<QuotaWindow>,
    },
    Rescan(PathBuf),
    SetFolders(ScanFolders),
    ResolveProtected,
    DeleteHistory(HistoryCut),
    RereadChanged,
    RereadDone(bool),
    OtelRequests(Vec<OtelApiRequest>),
    SyncOtel,
    Stop,
}

#[derive(Clone)]
pub struct IngestSender {
    sender: Sender<IngestCommand>,
}

impl IngestSender {
    pub fn trigger(&self) {
        self.changed(Changed::Everything);
    }

    pub fn changed(&self, changed: Changed) {
        let _ = self.sender.send(IngestCommand::Trigger(changed));
    }

    pub fn check_quota(&self) {
        let _ = self.sender.send(IngestCommand::CheckQuota);
    }

    pub fn store_quota(&self, folder: PathBuf, agent: &'static str, windows: Vec<QuotaWindow>) {
        let _ = self.sender.send(IngestCommand::StoreQuota {
            folder,
            agent,
            windows,
        });
    }

    pub fn rescan(&self, data_folder: PathBuf) {
        let _ = self.sender.send(IngestCommand::Rescan(data_folder));
    }

    pub fn set_folders(&self, folders: ScanFolders) {
        let _ = self.sender.send(IngestCommand::SetFolders(folders));
    }

    pub fn resolve_protected(&self) {
        let _ = self.sender.send(IngestCommand::ResolveProtected);
    }

    pub fn delete_history(&self, cut: HistoryCut) {
        let _ = self.sender.send(IngestCommand::DeleteHistory(cut));
    }

    pub fn otel_requests(&self, requests: Vec<OtelApiRequest>) {
        let _ = self.sender.send(IngestCommand::OtelRequests(requests));
    }

    pub fn sync_otel(&self) {
        let _ = self.sender.send(IngestCommand::SyncOtel);
    }

    pub fn stop(&self) {
        let _ = self.sender.send(IngestCommand::Stop);
    }
}

pub struct IngestHandle {
    sender: IngestSender,
    stopping: Arc<AtomicBool>,
    reread_stopping: Arc<AtomicBool>,
    child: supervisor::ChildSlot,
    reread_child: supervisor::ChildSlot,
    otel_addr: Arc<Mutex<Option<SocketAddr>>>,
    join_handle: Option<JoinHandle<()>>,
}

impl IngestHandle {
    #[must_use]
    pub fn sender(&self) -> IngestSender {
        self.sender.clone()
    }

    #[must_use]
    pub fn otel_addr(&self) -> Option<SocketAddr> {
        self.otel_addr.lock().ok().and_then(|addr| *addr)
    }

    pub fn stop(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.reread_stopping.store(true, Ordering::SeqCst);
        supervisor::kill(&self.child);
        supervisor::kill(&self.reread_child);
        self.sender.stop();
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for IngestHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct InProcessSink<'i, 'p> {
    index: &'i mut Index,
    writer: ScanWriter<'p>,
}

impl ScanSink for InProcessSink<'_, '_> {
    fn cursor(&mut self, path: &str) -> Result<Option<crate::model::FileCursor>> {
        self.index.get_cursor(path)
    }

    fn push(&mut self, item: ScanItem) -> Result<()> {
        self.writer.apply(self.index, item)?;
        Ok(())
    }
}

pub fn ingest_folders_with_fs<FS: FileSystem>(
    index: &mut Index,
    claude_dirs: &[PathBuf],
    fs: &FS,
    chunk_bytes: u64,
) -> Result<IngestReport> {
    ingest_folders_with_access(
        index,
        claude_dirs,
        fs,
        chunk_bytes,
        &Arc::new(ProtectedAccess::default()),
    )
}

pub fn ingest_folders_with_access<FS: FileSystem>(
    index: &mut Index,
    claude_dirs: &[PathBuf],
    fs: &FS,
    chunk_bytes: u64,
    protected: &Arc<ProtectedAccess>,
) -> Result<IngestReport> {
    ingest_scan_folders(
        index,
        &ScanFolders::reading(claude_dirs.to_vec()),
        fs,
        chunk_bytes,
        protected,
    )
}

pub fn ingest_scan_folders<FS: FileSystem>(
    index: &mut Index,
    folders: &ScanFolders,
    fs: &FS,
    chunk_bytes: u64,
    protected: &Arc<ProtectedAccess>,
) -> Result<IngestReport> {
    let claude_dirs = folders.read.as_slice();
    let mut report = IngestReport::default();
    for pass in 0..MOST_SCAN_PASSES {
        let mut plan =
            plan_scan_with_scope(index, claude_dirs, &folders.holders, RereadScope::All)?;
        plan.protected = protected.clone();
        if pass > 0 && !rereads_left(&plan) {
            break;
        }
        let mut sink = InProcessSink {
            index: &mut *index,
            writer: ScanWriter::new(&plan),
        };
        for session in &plan.sessions {
            parse_session(&plan, session, fs, chunk_bytes, &mut sink)?;
        }
        report.absorb(sink.writer.report);
        if !rereads_planned(index, &plan)? {
            break;
        }
    }
    index.mark_folders_read(&folder_names(claude_dirs), now_ms())?;
    Ok(report)
}

#[must_use]
pub fn folder_names(claude_dirs: &[PathBuf]) -> Vec<String> {
    claude_dirs
        .iter()
        .map(|dir| dir.to_string_lossy().into_owned())
        .collect()
}

#[must_use]
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProtectedResolution {
    pub folders_resolved: usize,
    pub denied: bool,
}

pub fn resolve_protected_folders<FS: FileSystem>(
    index: &mut Index,
    fs: &FS,
) -> Result<ProtectedResolution> {
    let mut outcome = ProtectedResolution::default();
    for cwd in index.protected_folders()? {
        match read_git_root(fs, &cwd) {
            Ok(Some(root)) => {
                if index.resolve_protected_folder(&cwd, &root)? > 0 {
                    outcome.folders_resolved += 1;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                outcome.denied = true;
                break;
            }
            Ok(None) | Err(_) => {}
        }
    }
    Ok(outcome)
}

pub fn ingest_claude_folder_chunked(
    index: &mut Index,
    claude_dir: &Path,
    chunk_bytes: u64,
) -> Result<IngestReport> {
    ingest_folders_with_fs(
        index,
        &[claude_dir.to_path_buf()],
        &OsFileSystem,
        chunk_bytes,
    )
}

pub fn ingest_claude_folder(index: &mut Index, claude_dir: &Path) -> Result<IngestReport> {
    ingest_claude_folder_chunked(index, claude_dir, SCAN_CHUNK_BYTES)
}

pub fn ingest_claude_folder_with_fs<FS: FileSystem>(
    index: &mut Index,
    claude_dir: &Path,
    fs: &FS,
) -> Result<IngestReport> {
    ingest_folders_with_fs(index, &[claude_dir.to_path_buf()], fs, SCAN_CHUNK_BYTES)
}

pub fn run_ingest_tick(index: &mut Index, claude_dir: &Path) -> Result<IngestReport> {
    ingest_claude_folder(index, claude_dir)
}

#[derive(Default)]
pub struct CatchUp {
    listings: plan::Listings,
    projects: Arc<ProjectCache>,
    relisted_at: Option<Instant>,
}

impl CatchUp {
    pub fn forget(&mut self) {
        self.listings.clear();
        self.projects = Arc::default();
    }

    pub fn run(
        &mut self,
        index: &mut Index,
        folders: &ScanFolders,
        protected: &Arc<ProtectedAccess>,
        changed: &Changed,
    ) -> Result<IngestReport> {
        let due = self
            .relisted_at
            .is_none_or(|at| at.elapsed() >= RELIST_EVERY);
        if *changed == Changed::Everything || due {
            self.forget();
        }
        if self.listings.is_empty() {
            self.relisted_at = Some(Instant::now());
        }
        let read = self.read_passes(index, folders, protected, changed);
        if read.is_err() {
            self.forget();
        }
        read
    }

    fn read_passes(
        &mut self,
        index: &mut Index,
        folders: &ScanFolders,
        protected: &Arc<ProtectedAccess>,
        changed: &Changed,
    ) -> Result<IngestReport> {
        let nothing = Changed::nothing();
        let mut report = IngestReport::default();
        for pass in 0..MOST_SCAN_PASSES {
            let pass_changes = if pass == 0 { changed } else { &nothing };
            let mut plan = plan::plan_catch_up(
                index,
                &folders.read,
                &folders.holders,
                &mut self.listings,
                pass_changes,
            )?;
            plan.protected = protected.clone();
            plan.projects = self.projects.clone();
            if pass > 0 && !rereads_left(&plan) {
                break;
            }
            let mut sink = InProcessSink {
                index: &mut *index,
                writer: ScanWriter::new(&plan),
            };
            let parsed = parse_in_batches(&plan, &mut sink);
            let ended = sink.index.rollback_batch();
            parsed.and(ended)?;
            report.absorb(sink.writer.report);
            if !rereads_planned(index, &plan)? {
                break;
            }
        }
        index.mark_folders_read(&folder_names(&folders.read), now_ms())?;
        Ok(report)
    }

    fn catch_up(
        &mut self,
        index: &mut Index,
        folders: &ScanFolders,
        protected: &Arc<ProtectedAccess>,
        changed: &Changed,
    ) -> bool {
        self.run(index, folders, protected, changed)
            .is_ok_and(|report| {
                report.entries_ingested > 0
                    || report.finished_sessions_count > 0
                    || report.quota_updated
            })
    }
}

fn parse_in_batches(plan: &ScanPlan, sink: &mut InProcessSink<'_, '_>) -> Result<()> {
    let mut opened = Instant::now();
    sink.index.begin_batch()?;
    for session in &plan.sessions {
        parse_session(plan, session, &OsFileSystem, SCAN_CHUNK_BYTES, sink)?;
        if opened.elapsed() >= BATCH_OPEN_AT_MOST {
            sink.index.commit_batch()?;
            sink.index.begin_batch()?;
            opened = Instant::now();
        }
    }
    sink.index.commit_batch()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuotaFileStat {
    Missing,
    Present { mtime: Option<SystemTime>, len: u64 },
}

#[derive(Default)]
struct QuotaSyncCache {
    claude: HashMap<PathBuf, QuotaFileStat>,
    backfilled: std::collections::HashSet<PathBuf>,
}

pub fn sync_claude_quota(index: &mut Index, dirs: &[PathBuf], home: Option<&Path>) -> Result<bool> {
    let mut cache = HashMap::new();
    Ok(sync_claude_quota_cached(index, dirs, home, &mut cache))
}

fn sync_all_quota_cached(
    index: &mut Index,
    dirs: &[PathBuf],
    home: Option<&Path>,
    cache: &mut QuotaSyncCache,
) -> bool {
    let mut changed = sync_claude_quota_cached(index, dirs, home, &mut cache.claude);
    cache
        .backfilled
        .retain(|path| dirs.iter().any(|dir| dir == path));
    for dir in dirs {
        let agent = FolderAgent::detect(dir);
        if agent == FolderAgent::ClaudeCode || cache.backfilled.contains(dir) {
            continue;
        }
        cache.backfilled.insert(dir.clone());
        let key = dir.to_string_lossy();
        if !index.folder_quota(&key).is_ok_and(|w| w.is_empty()) {
            continue;
        }
        match agent {
            FolderAgent::Codex => {
                if let Some(windows) = read_latest_rollout_quota(dir)
                    && index
                        .update_folder_quota_if_newer(&key, agent.name(), &windows)
                        .unwrap_or(false)
                {
                    changed = true;
                }
            }
            FolderAgent::Antigravity => {
                let windows = read_latest_antigravity_exhausted(dir, now_ms());
                if !windows.is_empty()
                    && index
                        .merge_exhausted_quota(&key, agent.name(), &windows)
                        .unwrap_or(false)
                {
                    changed = true;
                }
            }
            FolderAgent::ClaudeCode => {}
        }
    }
    changed
}

fn sync_claude_quota_cached(
    index: &mut Index,
    dirs: &[PathBuf],
    home: Option<&Path>,
    cache: &mut HashMap<PathBuf, QuotaFileStat>,
) -> bool {
    cache.retain(|path, _| dirs.iter().any(|dir| dir == path));
    let mut changed = false;
    for dir in dirs {
        if FolderAgent::detect(dir) != FolderAgent::ClaudeCode {
            continue;
        }
        let json_path = claude_json_path(dir, home);
        let stat = match std::fs::metadata(&json_path) {
            Ok(meta) => QuotaFileStat::Present {
                mtime: meta.modified().ok(),
                len: meta.len(),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => QuotaFileStat::Missing,
            Err(_) => continue,
        };
        if cache.get(dir) == Some(&stat) {
            continue;
        }
        let key = dir.to_string_lossy();
        match stat {
            QuotaFileStat::Missing => {
                cache.insert(dir.clone(), QuotaFileStat::Missing);
                if index.clear_folder_quota(&key).unwrap_or(false) {
                    changed = true;
                }
            }
            QuotaFileStat::Present { .. } => match read_claude_quota(&json_path, now_ms()) {
                Ok(ReadQuotaOutcome::Found(windows)) => {
                    cache.insert(dir.clone(), stat);
                    if index
                        .replace_folder_quota(&key, FolderAgent::ClaudeCode.name(), &windows)
                        .unwrap_or(false)
                    {
                        changed = true;
                    }
                }
                Ok(ReadQuotaOutcome::Absent) => {
                    cache.insert(dir.clone(), stat);
                    if index.clear_folder_quota(&key).unwrap_or(false) {
                        changed = true;
                    }
                }
                Err(_) => {}
            },
        }
    }
    changed
}

pub struct IngestSetup {
    pub db_path: PathBuf,
    pub folders: ScanFolders,
    pub settings_path: Option<PathBuf>,
    pub scan_exe: PathBuf,
    pub protected: Arc<ProtectedAccess>,
    pub home_dir: Option<PathBuf>,
}

#[must_use]
pub fn spawn_ingest_thread<F>(
    db_path: PathBuf,
    claude_dirs: Vec<PathBuf>,
    scan_exe: PathBuf,
    on_event: F,
) -> IngestHandle
where
    F: Fn(IngestEvent) + Send + 'static,
{
    spawn_ingest(
        IngestSetup {
            db_path,
            folders: ScanFolders::reading(claude_dirs),
            settings_path: None,
            scan_exe,
            protected: Arc::new(ProtectedAccess::default()),
            home_dir: None,
        },
        on_event,
    )
}

struct RereadWorker {
    slot: supervisor::ChildSlot,
    stopping: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RereadWorker {
    fn new(slot: supervisor::ChildSlot, stopping: Arc<AtomicBool>) -> Self {
        Self {
            slot,
            stopping,
            handle: None,
        }
    }

    fn stop(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        supervisor::kill(&self.slot);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    fn maybe_start(
        &mut self,
        index: &mut Index,
        setup: &IngestSetup,
        folders: &ScanFolders,
        parent_stopping: &Arc<AtomicBool>,
        tx: &Sender<IngestCommand>,
    ) {
        if self.handle.is_some() || parent_stopping.load(Ordering::SeqCst) {
            return;
        }
        let has_stale = index
            .has_stale_reader_version(CURRENT_READER_VERSION)
            .unwrap_or(false);
        if !has_stale {
            return;
        }
        let has_on_disk = plan_reread_with_holders(index, &folders.read, &folders.holders)
            .is_ok_and(|plan| !plan.sessions.is_empty());
        if !has_on_disk {
            return;
        }

        self.stopping.store(false, Ordering::SeqCst);
        let db_path = setup.db_path.clone();
        let scan_exe = setup.scan_exe.clone();
        let settings_path = setup.settings_path.clone();
        let claude_dirs = folders.read.clone();
        let holders = folders.holders.clone();
        let read_protected = setup.protected.allowed();
        let child_slot = self.slot.clone();
        let worker_stopping = self.stopping.clone();
        let tx = tx.clone();

        self.handle = Some(thread::spawn(move || {
            let Ok(mut reread_index) = Index::open_fast(&db_path) else {
                let _ = tx.send(IngestCommand::RereadDone(false));
                return;
            };
            let scan = supervisor::StartupScan {
                exe: &scan_exe,
                db_path: &db_path,
                claude_dirs: &claude_dirs,
                holders: &holders,
                settings_path: settings_path.as_deref(),
                read_protected,
                skip_version_reread: false,
                child: &child_slot,
                stopping: &worker_stopping,
            };
            let progress_tx = tx.clone();
            let denied = supervisor::run_reread(&scan, &mut reread_index, &move |event| {
                if matches!(event, IngestEvent::IndexChanged) {
                    let _ = progress_tx.send(IngestCommand::RereadChanged);
                }
            });
            let _ = tx.send(IngestCommand::RereadDone(denied));
        }));
    }
}

struct OtelWorker {
    port: u16,
    addr_slot: Arc<Mutex<Option<SocketAddr>>>,
    handle: Option<OtelHandle>,
}

impl OtelWorker {
    fn new(port: u16, addr_slot: Arc<Mutex<Option<SocketAddr>>>) -> Self {
        Self {
            port,
            addr_slot,
            handle: None,
        }
    }

    fn stop(&mut self) {
        if let Some(mut handle) = self.handle.take() {
            handle.stop();
        }
        if let Ok(mut guard) = self.addr_slot.lock() {
            *guard = None;
        }
    }

    fn sync(
        &mut self,
        settings_path: Option<&Path>,
        folders: &ScanFolders,
        tx: &Sender<IngestCommand>,
        stopping: &Arc<AtomicBool>,
    ) {
        if stopping.load(Ordering::SeqCst) {
            self.stop();
            return;
        }
        let should_run =
            settings_path.is_some_and(|path| Settings::read(path).any_otel_on(&folders.read));
        if should_run {
            if self.handle.is_none() {
                let otel_tx = tx.clone();
                if let Ok(handle) = spawn_otel(self.port, move |requests| {
                    let _ = otel_tx.send(IngestCommand::OtelRequests(requests));
                }) {
                    if let Ok(mut guard) = self.addr_slot.lock() {
                        *guard = Some(handle.addr());
                    }
                    self.handle = Some(handle);
                }
            }
        } else {
            self.stop();
        }
    }
}

fn find_claude_session_folder(
    read_folders: &[PathBuf],
    settings_path: Option<&Path>,
    session_id: &str,
) -> Option<String> {
    let jsonl_name = format!("{session_id}.jsonl");
    for dir in read_folders {
        if FolderAgent::detect(dir) != FolderAgent::ClaudeCode {
            continue;
        }
        let projects_dir = dir.join("projects");
        let Ok(entries) = std::fs::read_dir(&projects_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && (path.join(&jsonl_name).is_file() || path.join(session_id).is_dir())
            {
                return Some(dir.to_string_lossy().into_owned());
            }
        }
    }
    let settings = settings_path.map(Settings::read)?;
    let mut otel_on = settings
        .otel_folders
        .iter()
        .filter(|entry| !settings.is_off(&entry.path) && read_folders.contains(&entry.path));
    let first = otel_on.next()?;
    if otel_on.next().is_none() {
        return Some(first.path.to_string_lossy().into_owned());
    }
    None
}

#[derive(Clone, Copy)]
enum ScanProgressMode {
    Show,
    Hide,
}

struct IngestState {
    index: Index,
    catch_up: CatchUp,
    folders: ScanFolders,
    quota_cache: QuotaSyncCache,
    reread: RereadWorker,
    otel: OtelWorker,
}

struct IngestLoop<'a, F> {
    setup: &'a IngestSetup,
    child: &'a supervisor::ChildSlot,
    stopping: &'a Arc<AtomicBool>,
    parent_stopping: &'a Arc<AtomicBool>,
    tx: &'a Sender<IngestCommand>,
    on_event: &'a F,
}

impl<F: Fn(IngestEvent)> IngestLoop<'_, F> {
    fn scan(
        &self,
        index: &mut Index,
        folders: &ScanFolders,
        progress: ScanProgressMode,
        reread_scope: RereadScope,
    ) {
        let scan = supervisor::StartupScan {
            exe: &self.setup.scan_exe,
            db_path: &self.setup.db_path,
            claude_dirs: &folders.read,
            holders: &folders.holders,
            settings_path: self.setup.settings_path.as_deref(),
            read_protected: self.setup.protected.allowed(),
            skip_version_reread: matches!(reread_scope, RereadScope::ForkOnly),
            child: self.child,
            stopping: self.stopping,
        };
        let denied = match progress {
            ScanProgressMode::Show => supervisor::run_startup_scan(&scan, index, self.on_event),
            ScanProgressMode::Hide => supervisor::run_startup_scan(&scan, index, &|event| {
                if !matches!(event, IngestEvent::Scan(_)) {
                    (self.on_event)(event);
                }
            }),
        };
        if denied {
            self.setup.protected.deny();
        }
    }

    fn report_denial(&self) {
        if self.setup.protected.take_denied() {
            (self.on_event)(IngestEvent::ProtectedDenied);
        }
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    fn rescan_folder(&self, state: &mut IngestState, folder: PathBuf) {
        if !state.folders.read.contains(&folder) {
            (self.on_event)(IngestEvent::Rescanned(folder));
            return;
        }
        state.reread.stop();
        state.catch_up.forget();
        self.scan(
            &mut state.index,
            &state.folders.only(&folder),
            ScanProgressMode::Hide,
            RereadScope::All,
        );
        state.quota_cache.claude.remove(&folder);
        state.quota_cache.backfilled.remove(&folder);
        sync_all_quota_cached(
            &mut state.index,
            std::slice::from_ref(&folder),
            self.setup.home_dir.as_deref(),
            &mut state.quota_cache,
        );
        if !self.stopping() {
            (self.on_event)(IngestEvent::IndexChanged);
            (self.on_event)(IngestEvent::Rescanned(folder));
            state.reread.maybe_start(
                &mut state.index,
                self.setup,
                &state.folders,
                self.parent_stopping,
                self.tx,
            );
        }
    }

    fn resolve_protected(&self, state: &mut IngestState) {
        if !self.setup.protected.allowed() {
            return;
        }
        state.catch_up.forget();
        let denied = supervisor::run_resolve_child(
            &self.setup.scan_exe,
            &self.setup.db_path,
            self.child,
            self.stopping,
        );
        if denied {
            self.setup.protected.deny();
        }
        (self.on_event)(IngestEvent::IndexChanged);
    }

    fn handle_otel_requests(&self, state: &mut IngestState, requests: &[OtelApiRequest]) {
        let folders = &state.folders.read;
        let settings_path = self.setup.settings_path.as_deref();
        if state
            .index
            .record_otel_requests(requests, &|session_id| {
                find_claude_session_folder(folders, settings_path, session_id)
            })
            .is_ok_and(|changed| changed > 0)
        {
            (self.on_event)(IngestEvent::IndexChanged);
        }
    }

    fn sync_otel_worker(&self, state: &mut IngestState) {
        state.otel.sync(
            self.setup.settings_path.as_deref(),
            &state.folders,
            self.tx,
            self.parent_stopping,
        );
    }

    fn handle_trigger(&self, state: &mut IngestState, changed: &Changed) {
        let logs_changed = state.catch_up.catch_up(
            &mut state.index,
            &state.folders,
            &self.setup.protected,
            changed,
        );
        let quota_changed = sync_all_quota_cached(
            &mut state.index,
            &state.folders.read,
            self.setup.home_dir.as_deref(),
            &mut state.quota_cache,
        );
        if logs_changed || quota_changed {
            (self.on_event)(IngestEvent::IndexChanged);
        }
    }

    fn handle(&self, state: &mut IngestState, command: IngestCommand) {
        match command {
            IngestCommand::Trigger(changed) => self.handle_trigger(state, &changed),
            IngestCommand::CheckQuota => {
                if sync_all_quota_cached(
                    &mut state.index,
                    &state.folders.read,
                    self.setup.home_dir.as_deref(),
                    &mut state.quota_cache,
                ) {
                    (self.on_event)(IngestEvent::QuotaChanged);
                }
            }
            IngestCommand::StoreQuota {
                folder,
                agent,
                windows,
            } => {
                let key = folder.to_string_lossy();
                let updated = if windows.is_empty() {
                    state.index.clear_folder_quota(&key).unwrap_or(false)
                } else {
                    state
                        .index
                        .replace_folder_quota(&key, agent, &windows)
                        .unwrap_or(false)
                };
                if updated {
                    (self.on_event)(IngestEvent::QuotaChanged);
                }
            }
            IngestCommand::SetFolders(next) => {
                state.folders = next;
                state.catch_up.forget();
                self.sync_otel_worker(state);
                if sync_all_quota_cached(
                    &mut state.index,
                    &state.folders.read,
                    self.setup.home_dir.as_deref(),
                    &mut state.quota_cache,
                ) {
                    (self.on_event)(IngestEvent::QuotaChanged);
                }
            }
            IngestCommand::Rescan(folder) => self.rescan_folder(state, folder),
            IngestCommand::ResolveProtected => self.resolve_protected(state),
            IngestCommand::DeleteHistory(cut) => {
                state.reread.stop();
                state.catch_up.forget();
                let ok = state.index.delete_history(cut).is_ok();
                (self.on_event)(IngestEvent::HistoryDeleted);
                if ok {
                    (self.on_event)(IngestEvent::IndexChanged);
                }
                state.reread.maybe_start(
                    &mut state.index,
                    self.setup,
                    &state.folders,
                    self.parent_stopping,
                    self.tx,
                );
            }
            IngestCommand::RereadChanged => {
                (self.on_event)(IngestEvent::IndexChanged);
            }
            IngestCommand::RereadDone(denied) => {
                if let Some(handle) = state.reread.handle.take() {
                    let _ = handle.join();
                }
                if denied {
                    self.setup.protected.deny();
                }
                if !self.stopping() {
                    state.catch_up.catch_up(
                        &mut state.index,
                        &state.folders,
                        &self.setup.protected,
                        &Changed::Everything,
                    );
                    (self.on_event)(IngestEvent::IndexChanged);
                }
            }
            IngestCommand::OtelRequests(requests) => self.handle_otel_requests(state, &requests),
            IngestCommand::SyncOtel => self.sync_otel_worker(state),
            IngestCommand::Stop => {}
        }
        self.report_denial();
    }

    fn run_command_loop(
        &self,
        rx: &std::sync::mpsc::Receiver<IngestCommand>,
        state: &mut IngestState,
    ) {
        while let Ok(command) = rx.recv() {
            let mut queued = vec![command];
            queued.extend(rx.try_iter());
            if queued.contains(&IngestCommand::Stop) {
                break;
            }
            let mut changed: Option<Changed> = None;
            for command in &queued {
                if let IngestCommand::Trigger(more) = command {
                    match &mut changed {
                        Some(changed) => changed.merge(more.clone()),
                        None => changed = Some(more.clone()),
                    }
                }
            }
            let mut checked_quota = false;
            let mut reread_changed = false;
            let mut synced_otel = false;
            for command in queued {
                let command = match command {
                    IngestCommand::Trigger(_) => match changed.take() {
                        Some(changed) => IngestCommand::Trigger(changed),
                        None => continue,
                    },
                    other => other,
                };
                if command == IngestCommand::CheckQuota {
                    if checked_quota {
                        continue;
                    }
                    checked_quota = true;
                } else if command == IngestCommand::RereadChanged {
                    if reread_changed {
                        continue;
                    }
                    reread_changed = true;
                } else if command == IngestCommand::SyncOtel {
                    if synced_otel {
                        continue;
                    }
                    synced_otel = true;
                }
                self.handle(state, command);
                if self.stopping() {
                    return;
                }
            }
        }
    }
}

#[must_use]
pub fn spawn_ingest<F>(setup: IngestSetup, on_event: F) -> IngestHandle
where
    F: Fn(IngestEvent) + Send + 'static,
{
    spawn_ingest_on_port(setup, OTEL_PORT, on_event)
}

fn open_verified(db_path: &Path, on_event: &impl Fn(IngestEvent)) -> Option<Index> {
    let index = Index::open(db_path)
        .or_else(|_| Index::open_fast(db_path))
        .ok()?;
    if let Some(bad_path) = index.recovered_bad_path() {
        on_event(IngestEvent::IndexRecovered(bad_path.to_path_buf()));
    }
    Some(index)
}

#[must_use]
pub fn spawn_ingest_on_port<F>(setup: IngestSetup, otel_port: u16, on_event: F) -> IngestHandle
where
    F: Fn(IngestEvent) + Send + 'static,
{
    let (tx, rx) = channel::<IngestCommand>();
    let stopping = Arc::new(AtomicBool::new(false));
    let reread_stopping = Arc::new(AtomicBool::new(false));
    let child: supervisor::ChildSlot = Arc::new(Mutex::new(None));
    let reread_child: supervisor::ChildSlot = Arc::new(Mutex::new(None));
    let otel_addr = Arc::new(Mutex::new(None));
    let thread_stopping = stopping.clone();
    let thread_reread_stopping = reread_stopping.clone();
    let thread_child = child.clone();
    let thread_reread_child = reread_child.clone();
    let thread_otel_addr = otel_addr.clone();
    let thread_tx = tx.clone();
    let join_handle = thread::spawn(move || {
        let Some(mut index) = open_verified(&setup.db_path, &on_event) else {
            return;
        };
        let ingest = IngestLoop {
            setup: &setup,
            child: &thread_child,
            stopping: &thread_stopping,
            parent_stopping: &thread_stopping,
            tx: &thread_tx,
            on_event: &on_event,
        };

        let mut folders = setup.folders.clone();
        if let Some(settings) = &setup.settings_path {
            let off = Settings::read(settings).off_folders;
            folders.read.retain(|folder| !off.contains(folder));
        }
        let mut otel = OtelWorker::new(otel_port, thread_otel_addr);
        otel.sync(
            setup.settings_path.as_deref(),
            &folders,
            &thread_tx,
            &thread_stopping,
        );

        let mut quota_cache = QuotaSyncCache::default();
        if sync_all_quota_cached(
            &mut index,
            &folders.read,
            setup.home_dir.as_deref(),
            &mut quota_cache,
        ) {
            on_event(IngestEvent::QuotaChanged);
        }
        ingest.scan(
            &mut index,
            &folders,
            ScanProgressMode::Show,
            RereadScope::ForkOnly,
        );
        if ingest.stopping() {
            otel.stop();
            return;
        }
        if let Some(settings) = &setup.settings_path {
            let off = Settings::read(settings).off_folders;
            folders.read.retain(|folder| !off.contains(folder));
        }
        otel.sync(
            setup.settings_path.as_deref(),
            &folders,
            &thread_tx,
            &thread_stopping,
        );
        let mut catch_up = CatchUp::default();
        catch_up.catch_up(&mut index, &folders, &setup.protected, &Changed::Everything);
        sync_all_quota_cached(
            &mut index,
            &folders.read,
            setup.home_dir.as_deref(),
            &mut quota_cache,
        );
        on_event(IngestEvent::IndexChanged);
        ingest.report_denial();

        let mut reread = RereadWorker::new(thread_reread_child, thread_reread_stopping);
        reread.maybe_start(&mut index, &setup, &folders, &thread_stopping, &thread_tx);
        let mut state = IngestState {
            index,
            catch_up,
            folders,
            quota_cache,
            reread,
            otel,
        };
        ingest.run_command_loop(&rx, &mut state);
        state.otel.stop();
        state.reread.stop();
    });

    IngestHandle {
        sender: IngestSender { sender: tx },
        stopping,
        reread_stopping,
        child,
        reread_child,
        otel_addr,
        join_handle: Some(join_handle),
    }
}

#[must_use]
pub fn extract_session_id_and_subagent(path: &Path) -> (String, bool) {
    let comps: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();

    let sub_pos = comps.iter().position(|p| p == "subagents");
    if let Some(pos) = sub_pos
        && pos > 0
    {
        return (comps[pos - 1].clone(), true);
    }

    let stem = path
        .file_stem()
        .map_or_default(|s| s.to_string_lossy().to_string());

    let clean_stem = stem
        .split(".orphaned-")
        .next()
        .unwrap_or(&stem)
        .split(".superseded-")
        .next()
        .unwrap_or(&stem)
        .to_string();

    (clean_stem, false)
}

fn compute_session_cost(
    conn: &rusqlite::Connection,
    table: &PriceTable,
    session_id: &str,
) -> Result<f64> {
    let mut stmt = conn.prepare(
        "SELECT m.value, j.timestamp, j.is_long_context, j.input_tokens, j.output_tokens,
                j.cache_read_tokens, j.cache_creation_5m, j.cache_creation_1h
         FROM request_journal j
         JOIN journal_text m ON m.id = j.model_ref
         WHERE j.session_ref = (SELECT id FROM journal_text WHERE value = ?1)
         UNION ALL
         SELECT model, block_start_utc AS timestamp, is_long_context, input_tokens, output_tokens, cache_read_tokens,
                cache_creation_5m, cache_creation_1h
         FROM turn_aggregates
         WHERE session_id = ?1 AND turn_id LIKE '%:background:%';",
    )?;
    let mut total_cost = 0.0f64;
    let rows = stmt.query_map([session_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)? != 0,
            Usage {
                input_tokens: row.get(3)?,
                output_tokens: row.get(4)?,
                cache_read_tokens: row.get(5)?,
                cache_creation_5m: row.get(6)?,
                cache_creation_1h: row.get(7)?,
            },
        ))
    })?;
    for r in rows {
        let (model, ts, is_long_context, usage) = r?;
        let dt = crate::query::epoch_ms_to_utc_date(ts);
        if let Some(cost) = table.calculate_tier_cost(&model, &dt, &usage, is_long_context) {
            total_cost += cost;
        }
    }
    Ok(total_cost)
}
