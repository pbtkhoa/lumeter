use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File,
    Other,
}

pub trait FileSystem: Send + Sync {
    fn is_dir(&self, path: &Path) -> bool;
    fn is_file(&self, path: &Path) -> bool;
    fn read_to_string(&self, path: &Path) -> io::Result<String>;
    fn exists(&self, path: &Path) -> bool;

    fn entry_kind(&self, path: &Path) -> io::Result<EntryKind> {
        if self.is_dir(path) {
            Ok(EntryKind::Dir)
        } else if self.is_file(path) {
            Ok(EntryKind::File)
        } else if self.exists(path) {
            Ok(EntryKind::Other)
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }
}

#[derive(Debug, Default)]
pub struct ProtectedAccess {
    allowed: AtomicBool,
    denied: AtomicBool,
}

impl ProtectedAccess {
    #[must_use]
    pub fn new(allowed: bool) -> Self {
        Self {
            allowed: AtomicBool::new(allowed),
            denied: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn allowed(&self) -> bool {
        self.allowed.load(Ordering::SeqCst)
    }

    pub fn set_allowed(&self, allowed: bool) {
        self.allowed.store(allowed, Ordering::SeqCst);
        if allowed {
            self.denied.store(false, Ordering::SeqCst);
        }
    }

    pub fn deny(&self) {
        self.allowed.store(false, Ordering::SeqCst);
        self.denied.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn take_denied(&self) -> bool {
        self.denied.swap(false, Ordering::SeqCst)
    }
}

pub fn read_git_root<FS: FileSystem>(fs: &FS, cwd: &str) -> io::Result<Option<String>> {
    let clean = if cwd.len() > 1 && cwd.ends_with('/') {
        &cwd[..cwd.len() - 1]
    } else {
        cwd
    };
    let start = Path::new(clean);
    match fs.entry_kind(start) {
        Ok(EntryKind::Dir) => {}
        Ok(EntryKind::File | EntryKind::Other) => return Ok(None),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }
    let mut current = start;
    loop {
        let git_entry = current.join(".git");
        match fs.entry_kind(&git_entry) {
            Ok(EntryKind::Dir) => return Ok(Some(current.to_string_lossy().into_owned())),
            Ok(EntryKind::File) => {
                let content = fs.read_to_string(&git_entry)?;
                return Ok(Some(
                    parse_worktree_root(fs, current, &content)
                        .unwrap_or_else(|| current.to_string_lossy().into_owned()),
                ));
            }
            Ok(EntryKind::Other) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => return Ok(Some(clean.to_string())),
        }
    }
}

pub struct OsFileSystem;

impl FileSystem for OsFileSystem {
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn entry_kind(&self, path: &Path) -> io::Result<EntryKind> {
        let file_type = std::fs::metadata(path)?.file_type();
        Ok(if file_type.is_dir() {
            EntryKind::Dir
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProject {
    pub root: String,
    pub is_protected: bool,
}

#[must_use]
pub fn is_macos_protected_path(path_str: &str, home_dir: Option<&Path>) -> bool {
    let lower_path = path_str.to_lowercase();
    let lower_path = lower_path.trim_end_matches('/');

    if lower_path.starts_with("/volumes") {
        if lower_path.len() == 8 {
            return true;
        }
        if lower_path.as_bytes().get(8) == Some(&b'/') {
            return true;
        }
    }

    let mut candidate_homes = Vec::new();
    if let Some(h) = home_dir {
        candidate_homes.push(h.to_string_lossy().to_string());
    }
    if let Ok(lh) = std::env::var("LUMETER_HOME")
        && !lh.is_empty()
    {
        candidate_homes.push(lh);
    }
    if let Ok(h) = std::env::var("HOME")
        && !h.is_empty()
    {
        candidate_homes.push(h);
    }

    let protected_suffixes = [
        "/desktop",
        "/documents",
        "/downloads",
        "/library/mobile documents",
        "/library/containers",
        "/library/group containers",
    ];

    for home in candidate_homes {
        let lower_home = home.to_lowercase();
        let lower_home = lower_home.trim_end_matches('/');
        for suffix in &protected_suffixes {
            let prefix = format!("{lower_home}{suffix}");
            if lower_path == prefix || lower_path.starts_with(&format!("{prefix}/")) {
                return true;
            }
        }
    }

    false
}

type ProjectKey = (String, Option<String>);

#[derive(Debug, Default)]
pub struct ProjectCache {
    known: Mutex<HashMap<ProjectKey, ResolvedProject>>,
}

impl ProjectCache {
    fn get(&self, cwd: &str, agent_git_root: Option<&str>) -> Option<ResolvedProject> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known
            .get(&(cwd.to_string(), agent_git_root.map(str::to_string)))
            .cloned()
    }

    fn insert(&self, cwd: &str, agent_git_root: Option<&str>, resolved: ResolvedProject) {
        self.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                (cwd.to_string(), agent_git_root.map(str::to_string)),
                resolved,
            );
    }
}

pub struct ProjectResolver<'a, FS: FileSystem> {
    fs: &'a FS,
    home_dir: Option<&'a Path>,
    protected: Option<&'a ProtectedAccess>,
    own: ProjectCache,
    shared: Option<&'a ProjectCache>,
}

impl<'a, FS: FileSystem> ProjectResolver<'a, FS> {
    #[must_use]
    pub fn new(fs: &'a FS, home_dir: Option<&'a Path>) -> Self {
        Self {
            fs,
            home_dir,
            protected: None,
            own: ProjectCache::default(),
            shared: None,
        }
    }

    pub fn set_protected_access(&mut self, access: &'a ProtectedAccess) {
        self.protected = Some(access);
    }

    pub fn share_cache(&mut self, cache: &'a ProjectCache) {
        self.shared = Some(cache);
    }

    fn cache(&self) -> &ProjectCache {
        self.shared.unwrap_or(&self.own)
    }

    pub fn resolve(&mut self, cwd: &str, agent_git_root: Option<&str>) -> ResolvedProject {
        if let Some(known) = self.cache().get(cwd, agent_git_root) {
            return known;
        }
        let resolved = self.resolve_once(cwd, agent_git_root);
        self.cache().insert(cwd, agent_git_root, resolved.clone());
        resolved
    }

    fn resolve_once(&self, cwd: &str, agent_git_root: Option<&str>) -> ResolvedProject {
        let resolved = resolve_project(self.fs, cwd, agent_git_root, self.home_dir);
        if !resolved.is_protected {
            return resolved;
        }
        let Some(access) = self.protected.filter(|access| access.allowed()) else {
            return resolved;
        };
        match read_git_root(self.fs, cwd) {
            Ok(Some(root)) => ResolvedProject {
                root,
                is_protected: false,
            },
            Ok(None) => resolved,
            Err(err) => {
                if err.kind() == io::ErrorKind::PermissionDenied {
                    access.deny();
                }
                resolved
            }
        }
    }
}

#[must_use]
pub fn cut_claude_worktree(path_str: &str) -> Option<&str> {
    const WT_MARKER: &str = "/.claude/worktrees/";
    path_str.find(WT_MARKER).map(|idx| &path_str[..idx])
}

#[must_use]
pub fn resolve_project<FS: FileSystem>(
    fs: &FS,
    cwd: &str,
    agent_git_root: Option<&str>,
    home_dir: Option<&Path>,
) -> ResolvedProject {
    let clean_cwd = if cwd.len() > 1 && cwd.ends_with('/') {
        &cwd[..cwd.len() - 1]
    } else {
        cwd
    };

    if is_macos_protected_path(clean_cwd, home_dir) {
        let candidate = if let Some(git_root) = agent_git_root {
            cut_claude_worktree(git_root)
                .unwrap_or(git_root)
                .to_string()
        } else if let Some(cut) = cut_claude_worktree(clean_cwd) {
            cut.to_string()
        } else {
            clean_cwd.to_string()
        };
        return ResolvedProject {
            root: candidate,
            is_protected: true,
        };
    }

    let start_path = Path::new(clean_cwd);
    if !fs.exists(start_path) {
        let candidate = if let Some(git_root) = agent_git_root {
            cut_claude_worktree(git_root)
                .unwrap_or(git_root)
                .to_string()
        } else if let Some(cut) = cut_claude_worktree(clean_cwd) {
            cut.to_string()
        } else {
            clean_cwd.to_string()
        };
        return ResolvedProject {
            root: candidate,
            is_protected: false,
        };
    }

    let mut current = start_path;
    loop {
        let git_entry = current.join(".git");
        if fs.is_dir(&git_entry) {
            return ResolvedProject {
                root: current.to_string_lossy().to_string(),
                is_protected: false,
            };
        }

        if fs.is_file(&git_entry) {
            if let Ok(content) = fs.read_to_string(&git_entry)
                && let Some(resolved_root) = parse_worktree_root(fs, current, &content)
            {
                return ResolvedProject {
                    root: resolved_root,
                    is_protected: false,
                };
            }
            return ResolvedProject {
                root: current.to_string_lossy().to_string(),
                is_protected: false,
            };
        }

        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }

    ResolvedProject {
        root: clean_cwd.to_string(),
        is_protected: false,
    }
}

fn parse_worktree_root<FS: FileSystem>(
    fs: &FS,
    worktree_dir: &Path,
    git_file_content: &str,
) -> Option<String> {
    for line in git_file_content.lines() {
        let trimmed = line.trim();
        if let Some(gitdir_raw) = trimmed.strip_prefix("gitdir:") {
            let gitdir_path_str = gitdir_raw.trim();
            let gitdir = if Path::new(gitdir_path_str).is_absolute() {
                PathBuf::from(gitdir_path_str)
            } else {
                worktree_dir.join(gitdir_path_str)
            };

            let commondir_file = gitdir.join("commondir");
            if fs.is_file(&commondir_file)
                && let Ok(common_content) = fs.read_to_string(&commondir_file)
            {
                let common_str = common_content.trim();
                let common_git = if Path::new(common_str).is_absolute() {
                    PathBuf::from(common_str)
                } else {
                    gitdir.join(common_str)
                };

                let clean_common = normalize_path(&common_git);
                if let Some(parent) = clean_common.parent() {
                    return Some(parent.to_string_lossy().to_string());
                }
            }

            let clean_gitdir = normalize_path(&gitdir);
            let mut cur = clean_gitdir.as_path();
            while let Some(parent) = cur.parent() {
                if parent.file_name().and_then(|n| n.to_str()) == Some(".git")
                    && let Some(repo_root) = parent.parent()
                {
                    return Some(repo_root.to_string_lossy().to_string());
                }
                cur = parent;
            }
        }
    }
    None
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::ParentDir => {
                components.pop();
            }
            std::path::Component::CurDir => {}
            c => components.push(c),
        }
    }
    components.into_iter().collect()
}
