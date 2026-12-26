use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;

use super::extract_session_id_and_subagent;
use crate::index::{CURRENT_READER_VERSION, Index, ScanSkip};
use crate::model::FileCursor;
use crate::project::{ProjectCache, ProtectedAccess};
use crate::source::antigravity::discovery::{
    app_folders, brain_folders, find_transcripts, installed_version, is_spawn_record,
    is_transcript, spawned_subagents,
};
use crate::source::antigravity::summaries::{Summary, read_summaries};
use crate::source::claude::discovery::find_all_session_files;
use crate::source::codex::discovery::find_rollouts;
use crate::source::codex::header::{RolloutHeader, header_from_name, read_header};
use crate::source::codex::reader::RolloutRole;
use crate::source::folders::{FolderAgent, Holder, is_gone};
use crate::source::watch::Changed;

const DEEPEST_SUBAGENT: usize = 32;

#[derive(Debug, Clone)]
pub struct CodexFile {
    pub header: RolloutHeader,
    pub role: RolloutRole,
}

#[derive(Debug, Clone)]
pub struct AntigravityFile {
    pub header: RolloutHeader,
    pub role: RolloutRole,
    pub root_transcript: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct PlannedFile {
    pub path: PathBuf,
    pub is_subagent: bool,
    pub codex: Option<CodexFile>,
    pub antigravity: Option<AntigravityFile>,
}

#[derive(Debug, Clone)]
pub struct SessionPlan {
    pub folder: usize,
    pub session_id: String,
    pub files: Vec<PlannedFile>,
    pub newest_mtime_ms: i64,
    pub stale: bool,
}

#[derive(Debug, Clone)]
pub struct FolderPlan {
    pub dir: PathBuf,
    pub data_folder: String,
    pub agent: FolderAgent,
}

#[derive(Debug, Clone, Default)]
pub struct ScanPlan {
    pub folders: Vec<FolderPlan>,
    pub sessions: Vec<SessionPlan>,
    pub protected: Arc<ProtectedAccess>,
    pub projects: Arc<ProjectCache>,
    pub floor_ms: Option<i64>,
}

impl ScanPlan {
    #[must_use]
    pub fn data_folders(&self) -> Vec<String> {
        self.folders.iter().map(|f| f.data_folder.clone()).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    pub inode: u64,
    pub size: u64,
    pub mtime_ms: i64,
    pub mtime_secs: i64,
}

#[must_use]
pub fn file_identity(path: &Path) -> Option<FileIdentity> {
    let metadata = std::fs::metadata(path).ok()?;
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    #[cfg(unix)]
    let (inode, seconds) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.ino(), metadata.mtime())
    };
    #[cfg(not(unix))]
    let (inode, seconds) = (0u64, mtime_ms / 1000);
    Some(FileIdentity {
        inode,
        size: metadata.len(),
        mtime_ms,
        mtime_secs: seconds,
    })
}

#[must_use]
pub fn nothing_new(cursor: Option<&FileCursor>, identity: FileIdentity) -> bool {
    cursor.is_some_and(|c| {
        c.inode == identity.inode && c.size == identity.size && c.mtime == identity.mtime_secs
    })
}

#[must_use]
pub fn is_skipped(skip: Option<&ScanSkip>, identity: FileIdentity) -> bool {
    skip.is_some_and(|skip| {
        skip.inode == identity.inode
            && skip.size == identity.size
            && skip.reader_version == CURRENT_READER_VERSION
    })
}

#[derive(Debug, Clone)]
struct Listed {
    session_id: String,
    file: PlannedFile,
    header_from_name: bool,
}

#[must_use]
pub fn folder_agent(dir: &Path) -> FolderAgent {
    FolderAgent::detect(dir)
}

fn session_ids(listed: &[Listed]) -> HashSet<String> {
    listed.iter().map(|l| l.session_id.clone()).collect()
}

fn claude_listing(dir: &Path) -> Vec<Listed> {
    find_all_session_files(dir)
        .into_iter()
        .map(|path| {
            let (session_id, is_subagent) = extract_session_id_and_subagent(&path);
            Listed {
                session_id,
                file: PlannedFile {
                    path,
                    is_subagent,
                    codex: None,
                    antigravity: None,
                },
                header_from_name: false,
            }
        })
        .collect()
}

struct ListedHeader {
    path: PathBuf,
    header: RolloutHeader,
    from_name: bool,
}

fn codex_headers(index: &mut Index, dir: &Path) -> Result<Vec<ListedHeader>> {
    let data_folder = dir.to_string_lossy().into_owned();
    let known = index.rollout_headers(&data_folder)?;
    let mut headers = Vec::new();
    for path in find_rollouts(dir) {
        let Some(identity) = file_identity(&path) else {
            continue;
        };
        let key = path.to_string_lossy().into_owned();
        let (header, from_name) = match known.get(&key) {
            Some((inode, header)) if *inode == identity.inode => (header.clone(), false),
            _ => {
                if let Some(header) = read_header(&path) {
                    index.remember_rollout_header(&key, &data_folder, identity.inode, &header)?;
                    (header, false)
                } else if let Some(header) = header_from_name(&path) {
                    (header, true)
                } else {
                    continue;
                }
            }
        };
        headers.push(ListedHeader {
            path,
            header,
            from_name,
        });
    }
    Ok(headers)
}

fn root_of(header: &RolloutHeader, parents: &HashMap<&str, &str>) -> Option<String> {
    let mut root = header.root_id.as_deref()?;
    for _ in 0..DEEPEST_SUBAGENT {
        match parents.get(root) {
            Some(parent) if *parent != root => root = parent,
            _ => break,
        }
    }
    Some(root.to_string())
}

fn codex_listing(index: &mut Index, dir: &Path) -> Result<Vec<Listed>> {
    let headers = codex_headers(index, dir)?;
    let threads: HashSet<&str> = headers
        .iter()
        .map(|listed| listed.header.thread_id.as_str())
        .collect();
    let parents: HashMap<&str, &str> = headers
        .iter()
        .filter_map(|listed| {
            Some((
                listed.header.thread_id.as_str(),
                listed.header.root_id.as_deref()?,
            ))
        })
        .collect();
    let mut listed = Vec::with_capacity(headers.len());
    for ListedHeader {
        path,
        header,
        from_name,
    } in &headers
    {
        let (session_id, role) = if header.is_subagent {
            match root_of(header, &parents) {
                Some(root) if threads.contains(root.as_str()) => {
                    (root.clone(), RolloutRole::Subagent { root_id: root })
                }
                _ => (header.thread_id.clone(), RolloutRole::Orphan),
            }
        } else {
            (header.thread_id.clone(), RolloutRole::Root)
        };
        listed.push(Listed {
            session_id,
            file: PlannedFile {
                path: path.clone(),
                is_subagent: role != RolloutRole::Root,
                codex: Some(CodexFile {
                    header: header.clone(),
                    role,
                }),
                antigravity: None,
            },
            header_from_name: *from_name,
        });
    }
    Ok(listed)
}

fn transcript_summaries(dir: &Path, transcripts: &[(String, PathBuf)]) -> HashMap<String, Summary> {
    let mut summaries = read_summaries(&app_folders(dir));
    for (conversation_id, path) in transcripts {
        for child in spawned_subagents(path) {
            summaries
                .entry(child)
                .or_default()
                .parent
                .get_or_insert_with(|| conversation_id.clone());
        }
    }
    summaries
}

fn antigravity_headers(index: &mut Index, dir: &Path) -> Result<Vec<(PathBuf, RolloutHeader)>> {
    let data_folder = dir.to_string_lossy().into_owned();
    let known = index.rollout_headers(&data_folder)?;
    let transcripts: Vec<(String, PathBuf)> = find_transcripts(dir)
        .into_iter()
        .map(|t| (t.conversation_id, t.path))
        .collect();
    let summaries = transcript_summaries(dir, &transcripts);
    let version = installed_version(dir);
    let mut headers = Vec::with_capacity(transcripts.len());
    for (conversation_id, path) in transcripts {
        let Some(identity) = file_identity(&path) else {
            continue;
        };
        let key = path.to_string_lossy().into_owned();
        let summary = summaries.get(&conversation_id).cloned().unwrap_or_default();
        let earlier = known
            .get(&key)
            .filter(|(inode, _)| *inode == identity.inode)
            .map(|(_, header)| header);
        let parent = summary
            .parent
            .or_else(|| earlier.and_then(|h| h.root_id.clone()));
        let header = RolloutHeader {
            is_subagent: parent.is_some(),
            root_id: parent,
            cli_version: earlier.map_or_else(|| version.clone(), |h| h.cli_version.clone()),
            cwd: summary
                .workspace
                .or_else(|| earlier.and_then(|h| h.cwd.clone())),
            thread_id: conversation_id,
        };
        if earlier != Some(&header) {
            index.remember_rollout_header(&key, &data_folder, identity.inode, &header)?;
        }
        headers.push((path, header));
    }
    Ok(headers)
}

fn antigravity_listing(index: &mut Index, dir: &Path) -> Result<Vec<Listed>> {
    let headers = antigravity_headers(index, dir)?;
    let paths: HashMap<&str, &PathBuf> = headers
        .iter()
        .map(|(path, h)| (h.thread_id.as_str(), path))
        .collect();
    let parents: HashMap<&str, &str> = headers
        .iter()
        .filter_map(|(_, h)| Some((h.thread_id.as_str(), h.root_id.as_deref()?)))
        .collect();
    let mut listed = Vec::with_capacity(headers.len());
    for (path, header) in &headers {
        let (session_id, role, root_transcript) = if header.is_subagent {
            match root_of(header, &parents) {
                Some(root) if paths.contains_key(root.as_str()) => (
                    root.clone(),
                    RolloutRole::Subagent {
                        root_id: root.clone(),
                    },
                    paths.get(root.as_str()).map(|p| (*p).clone()),
                ),
                _ => (header.thread_id.clone(), RolloutRole::Orphan, None),
            }
        } else {
            (header.thread_id.clone(), RolloutRole::Root, None)
        };
        listed.push(Listed {
            session_id,
            file: PlannedFile {
                path: path.clone(),
                is_subagent: role != RolloutRole::Root,
                codex: None,
                antigravity: Some(AntigravityFile {
                    header: header.clone(),
                    role,
                    root_transcript,
                }),
            },
            header_from_name: false,
        });
    }
    Ok(listed)
}

fn listing(index: &mut Index, dir: &Path) -> Result<Vec<Listed>> {
    match folder_agent(dir) {
        FolderAgent::ClaudeCode => Ok(claude_listing(dir)),
        FolderAgent::Codex => codex_listing(index, dir),
        FolderAgent::Antigravity => antigravity_listing(index, dir),
    }
}

fn folder_prefix(folder: &Path) -> String {
    let mut prefix = match folder_agent(folder) {
        FolderAgent::ClaudeCode => folder.join("projects").to_string_lossy().into_owned(),
        FolderAgent::Codex | FolderAgent::Antigravity => folder.to_string_lossy().into_owned(),
    };
    prefix.push(MAIN_SEPARATOR);
    prefix
}

fn holder_sessions(index: &mut Index, holder: &Holder) -> Result<HashSet<String>> {
    if folder_agent(&holder.path).reads_rollouts() {
        return index.rollout_sessions_in(&holder.path.to_string_lossy());
    }
    if holder.listable && std::fs::read_dir(holder.path.join("projects")).is_ok() {
        return Ok(session_ids(&claude_listing(&holder.path)));
    }
    Ok(index
        .cursor_paths_under(&folder_prefix(&holder.path))?
        .iter()
        .map(|p| extract_session_id_and_subagent(Path::new(p)).0)
        .collect())
}

fn records_readable(dir: &Path) -> bool {
    match folder_agent(dir) {
        FolderAgent::ClaudeCode => std::fs::read_dir(dir.join("projects")).is_ok(),
        FolderAgent::Codex | FolderAgent::Antigravity => std::fs::read_dir(dir).is_ok(),
    }
}

fn not_found(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
}

fn forget_gone_sessions(
    index: &mut Index,
    dir: &Path,
    listed: &[Listed],
    held_elsewhere: &mut dyn FnMut(&mut Index) -> Result<HashSet<String>>,
) -> Result<()> {
    if !records_readable(dir) {
        return Ok(());
    }
    let data_folder = dir.to_string_lossy().into_owned();
    let on_disk: HashSet<String> = listed
        .iter()
        .map(|l| l.file.path.to_string_lossy().into_owned())
        .collect();
    if folder_agent(dir).reads_rollouts() {
        let gone_rollouts: Vec<String> = index
            .rollout_headers(&data_folder)?
            .into_keys()
            .filter(|path| !on_disk.contains(path) && not_found(path))
            .collect();
        let gone_paths: Vec<String> = index
            .cursor_paths_under(&folder_prefix(dir))?
            .into_iter()
            .filter(|path| !on_disk.contains(path) && not_found(path))
            .collect();
        let live_sessions = session_ids(listed);
        let held_elsewhere = if gone_rollouts.is_empty() {
            HashSet::new()
        } else {
            held_elsewhere(index)?
        };
        let mut gone_sessions = BTreeSet::new();
        for path in &gone_rollouts {
            if let Some(session_id) = index.rollout_session(path)?
                && !live_sessions.contains(&session_id)
                && !held_elsewhere.contains(&session_id)
            {
                gone_sessions.insert(session_id);
            }
        }
        let gone_sessions: Vec<String> = gone_sessions.into_iter().collect();
        if !gone_paths.is_empty() || !gone_sessions.is_empty() {
            index.forget_gone_files(&data_folder, &gone_paths, &gone_sessions)?;
        }
        if !gone_rollouts.is_empty() {
            index.forget_rollouts(&gone_rollouts)?;
        }
        return Ok(());
    }
    let gone_paths: Vec<String> = index
        .cursor_paths_under(&folder_prefix(dir))?
        .into_iter()
        .filter(|path| !on_disk.contains(path) && not_found(path))
        .collect();
    if gone_paths.is_empty() {
        return Ok(());
    }
    let live_sessions = session_ids(listed);
    let held_elsewhere = held_elsewhere(index)?;
    let gone_sessions: Vec<String> = gone_paths
        .iter()
        .map(|p| extract_session_id_and_subagent(Path::new(p)).0)
        .filter(|session_id| {
            !live_sessions.contains(session_id) && !held_elsewhere.contains(session_id)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    index.forget_gone_files(&data_folder, &gone_paths, &gone_sessions)?;
    Ok(())
}

fn hand_over_from_gone_folders(
    index: &mut Index,
    dirs: &[PathBuf],
    listings: &[&[Listed]],
) -> Result<()> {
    let reading: HashSet<String> = dirs
        .iter()
        .map(|dir| dir.to_string_lossy().into_owned())
        .collect();
    let mut gone: Vec<(String, HashSet<String>)> = Vec::new();
    for (_, folder) in index.known_data_folders()? {
        if reading.contains(&folder) || !is_gone(Path::new(&folder)) {
            continue;
        }
        let sessions = index.sessions_in_folder(&folder)?;
        gone.push((folder, sessions));
    }
    if gone.is_empty() {
        return Ok(());
    }
    for (dir, listed) in dirs.iter().zip(listings) {
        let to = dir.to_string_lossy().into_owned();
        for session_id in session_ids(listed) {
            for (from, sessions) in &mut gone {
                if sessions.remove(&session_id) {
                    index.hand_over_session(&session_id, from, &to)?;
                }
            }
        }
    }
    Ok(())
}

pub fn plan_scan(index: &mut Index, dirs: &[PathBuf]) -> Result<ScanPlan> {
    plan_scan_with_holders(index, dirs, &[])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RereadScope {
    All,
    ForkOnly,
}

pub fn plan_scan_with_holders(
    index: &mut Index,
    dirs: &[PathBuf],
    holders: &[Holder],
) -> Result<ScanPlan> {
    plan_scan_with_scope(index, dirs, holders, RereadScope::All)
}

pub fn plan_scan_with_scope(
    index: &mut Index,
    dirs: &[PathBuf],
    holders: &[Holder],
    reread_scope: RereadScope,
) -> Result<ScanPlan> {
    let skips = index.scan_skips()?;
    let mut plan = ScanPlan {
        floor_ms: index.history_floor()?,
        ..ScanPlan::default()
    };
    let mut listings: Vec<Vec<Listed>> = Vec::with_capacity(dirs.len());
    for dir in dirs {
        listings.push(listing(index, dir)?);
    }
    let borrowed: Vec<&[Listed]> = listings.iter().map(Vec::as_slice).collect();
    hand_over_from_gone_folders(index, dirs, &borrowed)?;
    let mut holder_ids: HashSet<String> = HashSet::new();
    for holder in holders {
        holder_ids.extend(holder_sessions(index, holder)?);
    }
    let listed_ids: Vec<HashSet<String>> = listings.iter().map(|l| session_ids(l)).collect();
    for (folder, (dir, listed)) in dirs.iter().zip(listings).enumerate() {
        let data_folder = dir.to_string_lossy().to_string();
        let mut held_elsewhere = holder_ids.clone();
        for (other, ids) in listed_ids.iter().enumerate() {
            if other != folder {
                held_elsewhere.extend(ids.iter().cloned());
            }
        }
        forget_gone_sessions(index, dir, &listed, &mut |_| Ok(held_elsewhere.clone()))?;
        let target_version = match reread_scope {
            RereadScope::All => Some(CURRENT_READER_VERSION),
            RereadScope::ForkOnly => None,
        };
        let stale_sessions =
            index.get_stale_sessions_for_folder_with_version(&data_folder, target_version)?;

        let mut by_session: HashMap<String, SessionPlan> = HashMap::new();
        for entry in listed {
            let Some(identity) = file_identity(&entry.file.path) else {
                continue;
            };
            if is_skipped(
                skips.get(entry.file.path.to_string_lossy().as_ref()),
                identity,
            ) {
                continue;
            }
            add_file(&mut by_session, folder, &stale_sessions, entry, identity);
        }
        let agent = folder_agent(dir);
        push_sessions(&mut plan, agent, by_session);
        plan.folders.push(FolderPlan {
            dir: dir.clone(),
            data_folder,
            agent,
        });
    }
    order_sessions(&mut plan);
    Ok(plan)
}

fn add_file(
    by_session: &mut HashMap<String, SessionPlan>,
    folder: usize,
    stale_sessions: &HashSet<String>,
    entry: Listed,
    identity: FileIdentity,
) {
    let session = by_session
        .entry(entry.session_id.clone())
        .or_insert_with(|| SessionPlan {
            folder,
            stale: stale_sessions.contains(&entry.session_id),
            session_id: entry.session_id,
            files: Vec::new(),
            newest_mtime_ms: i64::MIN,
        });
    session.newest_mtime_ms = session.newest_mtime_ms.max(identity.mtime_ms);
    session.files.push(entry.file);
}

fn push_sessions(
    plan: &mut ScanPlan,
    agent: FolderAgent,
    by_session: HashMap<String, SessionPlan>,
) {
    for mut session in by_session.into_values() {
        match agent {
            FolderAgent::ClaudeCode => session
                .files
                .sort_by(|a, b| b.is_subagent.cmp(&a.is_subagent).then(a.path.cmp(&b.path))),
            FolderAgent::Codex | FolderAgent::Antigravity => session
                .files
                .sort_by(|a, b| a.is_subagent.cmp(&b.is_subagent).then(a.path.cmp(&b.path))),
        }
        plan.sessions.push(session);
    }
}

fn order_sessions(plan: &mut ScanPlan) {
    plan.sessions.sort_by(|a, b| {
        a.folder
            .cmp(&b.folder)
            .then_with(|| b.newest_mtime_ms.cmp(&a.newest_mtime_ms))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    plan.sessions = merge_agents_newest_first(std::mem::take(&mut plan.sessions), &plan.folders);
}

struct FolderListing {
    agent: FolderAgent,
    listed: Vec<Listed>,
    at: HashMap<PathBuf, usize>,
    inodes: HashMap<usize, u64>,
}

impl FolderListing {
    fn new(agent: FolderAgent, listed: Vec<Listed>) -> Self {
        let at = listed
            .iter()
            .enumerate()
            .map(|(at, entry)| (entry.file.path.clone(), at))
            .collect();
        Self {
            agent,
            listed,
            at,
            inodes: HashMap::new(),
        }
    }
}

#[derive(Default)]
pub struct Listings {
    folders: HashMap<PathBuf, FolderListing>,
    real_dirs: HashMap<PathBuf, Option<PathBuf>>,
}

impl Listings {
    pub fn clear(&mut self) {
        self.folders.clear();
        self.real_dirs.clear();
    }

    fn real_dir(&mut self, dir: &Path) -> Option<PathBuf> {
        self.real_dirs
            .entry(dir.to_path_buf())
            .or_insert_with(|| std::fs::canonicalize(dir).ok())
            .clone()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.folders.is_empty()
    }
}

enum FolderWork {
    Untouched,
    Files(Vec<usize>),
    Relist,
}

fn record_roots(agent: FolderAgent, dir: &Path) -> Vec<PathBuf> {
    match agent {
        FolderAgent::ClaudeCode => vec![dir.join("projects")],
        FolderAgent::Codex => vec![
            dir.join(crate::source::codex::discovery::SESSIONS),
            dir.join(crate::source::codex::discovery::ARCHIVED_SESSIONS),
        ],
        FolderAgent::Antigravity => brain_folders(dir),
    }
}

fn is_record_name(agent: FolderAgent, path: &Path) -> bool {
    match agent {
        FolderAgent::ClaudeCode => path.extension().is_some_and(|ext| ext == "jsonl"),
        FolderAgent::Codex => crate::source::codex::discovery::is_rollout(path),
        FolderAgent::Antigravity => is_transcript(path),
    }
}

fn header_settled(entry: &Listed) -> bool {
    !entry.header_from_name
        && entry
            .file
            .antigravity
            .as_ref()
            .is_none_or(|antigravity| antigravity.header.cwd.is_some())
}

fn changed_by_folder(
    dirs: &[PathBuf],
    listings: &mut Listings,
    changed: &Changed,
) -> Option<Vec<Vec<PathBuf>>> {
    let Changed::Paths(paths) = changed else {
        return None;
    };
    let real: Vec<Option<PathBuf>> = dirs.iter().map(|dir| listings.real_dir(dir)).collect();
    let mut by_folder = vec![Vec::new(); dirs.len()];
    for path in paths {
        let found = dirs
            .iter()
            .zip(&real)
            .enumerate()
            .filter_map(|(at, (dir, real))| {
                if path.starts_with(dir) {
                    return Some((at, dir.components().count(), path.clone()));
                }
                let rest = path.strip_prefix(real.as_ref()?).ok()?;
                Some((at, dir.components().count(), dir.join(rest)))
            })
            .max_by_key(|(_, depth, _)| *depth);
        let (at, _, path) = found?;
        by_folder[at].push(path);
    }
    Some(by_folder)
}

fn folder_work(
    agent: FolderAgent,
    dir: &Path,
    listing: Option<&FolderListing>,
    paths: &[PathBuf],
) -> FolderWork {
    let Some(listing) = listing else {
        return FolderWork::Relist;
    };
    if paths.is_empty() {
        return FolderWork::Untouched;
    }
    let roots = record_roots(agent, dir);
    let mut files = Vec::new();
    for path in paths {
        let Some(root) = roots.iter().find(|root| path.starts_with(root)) else {
            continue;
        };
        if agent == FolderAgent::Antigravity && is_spawn_record(root, path) {
            return FolderWork::Relist;
        }
        if let Some(&at) = listing.at.get(path) {
            match file_identity(path) {
                Some(identity)
                    if listing.inodes.get(&at) == Some(&identity.inode)
                        && header_settled(&listing.listed[at]) =>
                {
                    files.push(at);
                }
                _ => return FolderWork::Relist,
            }
            continue;
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() && !is_record_name(agent, path) => {}
            _ => return FolderWork::Relist,
        }
    }
    if files.is_empty() {
        FolderWork::Untouched
    } else {
        FolderWork::Files(files)
    }
}

pub fn plan_catch_up(
    index: &mut Index,
    dirs: &[PathBuf],
    holders: &[Holder],
    listings: &mut Listings,
    changed: &Changed,
) -> Result<ScanPlan> {
    listings.folders.retain(|dir, _| dirs.contains(dir));
    let by_folder = changed_by_folder(dirs, listings, changed);
    let mut work = Vec::with_capacity(dirs.len());
    for (at, dir) in dirs.iter().enumerate() {
        let agent = listings
            .folders
            .get(dir)
            .map_or_else(|| folder_agent(dir), |listing| listing.agent);
        let folder_work = match &by_folder {
            None => FolderWork::Relist,
            Some(paths) => folder_work(agent, dir, listings.folders.get(dir), &paths[at]),
        };
        if matches!(folder_work, FolderWork::Relist) {
            let listed = listing(index, dir)?;
            listings
                .folders
                .insert(dir.clone(), FolderListing::new(agent, listed));
        }
        work.push(folder_work);
    }
    if work.iter().any(|w| matches!(w, FolderWork::Relist)) {
        forget_gone_in_relisted(index, dirs, holders, listings, &work)?;
    }

    let all_skips = if work.iter().any(|w| matches!(w, FolderWork::Relist)) {
        Some(index.scan_skips()?)
    } else {
        None
    };
    let mut plan = ScanPlan {
        floor_ms: index.history_floor()?,
        ..ScanPlan::default()
    };
    for (folder, (dir, work)) in dirs.iter().zip(&work).enumerate() {
        let data_folder = dir.to_string_lossy().into_owned();
        let stale_sessions =
            index.get_stale_sessions_for_folder_with_version(&data_folder, None)?;
        let Some(listing) = listings.folders.get_mut(dir) else {
            continue;
        };
        let agent = listing.agent;
        let mut picked: BTreeSet<usize> = match work {
            FolderWork::Untouched => BTreeSet::new(),
            FolderWork::Files(files) => files.iter().copied().collect(),
            FolderWork::Relist => (0..listing.listed.len()).collect(),
        };
        if !stale_sessions.is_empty() {
            picked.extend(
                listing
                    .listed
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| stale_sessions.contains(&entry.session_id))
                    .map(|(at, _)| at),
            );
        }
        let cursors = match work {
            FolderWork::Relist => Some(index.cursors_under(&folder_prefix(dir))?),
            FolderWork::Untouched | FolderWork::Files(_) => None,
        };
        let mut by_session: HashMap<String, SessionPlan> = HashMap::new();
        for at in picked {
            let entry = &listing.listed[at];
            let Some(identity) = file_identity(&entry.file.path) else {
                continue;
            };
            listing.inodes.insert(at, identity.inode);
            let path = entry.file.path.to_string_lossy();
            let skip = match &all_skips {
                Some(skips) => skips.get(path.as_ref()).copied(),
                None => index.scan_skip(&path)?,
            };
            if is_skipped(skip.as_ref(), identity) {
                continue;
            }
            if !stale_sessions.contains(&entry.session_id) {
                let cursor = match &cursors {
                    Some(cursors) => cursors.get(path.as_ref()).cloned(),
                    None => index.get_cursor(&path)?,
                };
                if nothing_new(cursor.as_ref(), identity) {
                    continue;
                }
            }
            add_file(
                &mut by_session,
                folder,
                &stale_sessions,
                entry.clone(),
                identity,
            );
        }
        push_sessions(&mut plan, agent, by_session);
        plan.folders.push(FolderPlan {
            dir: dir.clone(),
            data_folder,
            agent,
        });
    }
    order_sessions(&mut plan);
    Ok(plan)
}

fn forget_gone_in_relisted(
    index: &mut Index,
    dirs: &[PathBuf],
    holders: &[Holder],
    listings: &Listings,
    work: &[FolderWork],
) -> Result<()> {
    let listed: Vec<&[Listed]> = dirs
        .iter()
        .map(|dir| {
            listings
                .folders
                .get(dir)
                .map_or(&[][..], |listing| listing.listed.as_slice())
        })
        .collect();
    if work.iter().all(|w| matches!(w, FolderWork::Relist)) {
        hand_over_from_gone_folders(index, dirs, &listed)?;
    }
    let listed_ids: Vec<HashSet<String>> = listed.iter().map(|l| session_ids(l)).collect();
    let mut holder_ids: Option<HashSet<String>> = None;
    for (folder, dir) in dirs.iter().enumerate() {
        if !matches!(work[folder], FolderWork::Relist) {
            continue;
        }
        forget_gone_sessions(index, dir, listed[folder], &mut |index| {
            if holder_ids.is_none() {
                let mut ids = HashSet::new();
                for holder in holders {
                    ids.extend(holder_sessions(index, holder)?);
                }
                holder_ids = Some(ids);
            }
            let mut held = holder_ids.clone().unwrap_or_default();
            for (other, ids) in listed_ids.iter().enumerate() {
                if other != folder {
                    held.extend(ids.iter().cloned());
                }
            }
            Ok(held)
        })?;
    }
    Ok(())
}

fn merge_agents_newest_first(
    sessions: Vec<SessionPlan>,
    folders: &[FolderPlan],
) -> Vec<SessionPlan> {
    let mut streams: Vec<(FolderAgent, VecDeque<SessionPlan>)> = Vec::new();
    let total = sessions.len();
    for session in sessions {
        let agent = folders[session.folder].agent;
        match streams.iter_mut().find(|(a, _)| *a == agent) {
            Some((_, stream)) => stream.push_back(session),
            None => streams.push((agent, VecDeque::from([session]))),
        }
    }
    let mut merged = Vec::with_capacity(total);
    while let Some(newest) = streams
        .iter()
        .enumerate()
        .filter_map(|(at, (_, stream))| stream.front().map(|head| (at, head.newest_mtime_ms)))
        .min_by_key(|(_, mtime)| std::cmp::Reverse(*mtime))
        .map(|(at, _)| at)
    {
        merged.extend(streams[newest].1.pop_front());
    }
    merged
}

pub fn plan_reread_with_holders(
    index: &mut Index,
    dirs: &[PathBuf],
    holders: &[Holder],
) -> Result<ScanPlan> {
    let mut plan = plan_scan_with_scope(index, dirs, holders, RereadScope::All)?;
    plan.sessions.retain(|session| session.stale);
    plan.sessions.sort_by(|a, b| {
        b.newest_mtime_ms
            .cmp(&a.newest_mtime_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    Ok(plan)
}

#[must_use]
pub fn bytes_to_read(cursor: Option<&FileCursor>, identity: FileIdentity, stale: bool) -> u64 {
    match cursor {
        Some(c) if !stale && c.inode == identity.inode && identity.size >= c.size => {
            if c.size == identity.size && c.offset >= identity.size {
                0
            } else {
                identity.size.saturating_sub(c.offset)
            }
        }
        _ => identity.size,
    }
}

pub fn pending_bytes(index: &Index, plan: &ScanPlan) -> Result<u64> {
    let mut total = 0u64;
    for session in &plan.sessions {
        for file in &session.files {
            let Some(identity) = file_identity(&file.path) else {
                continue;
            };
            let cursor = index.get_cursor(&file.path.to_string_lossy())?;
            total += bytes_to_read(cursor.as_ref(), identity, session.stale);
        }
    }
    Ok(total)
}
