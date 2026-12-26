use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::source::claude::discovery::has_session_files;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum FolderAgent {
    ClaudeCode,
    Codex,
    Antigravity,
}

impl FolderAgent {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex CLI",
            Self::Antigravity => crate::source::antigravity::reader::AGENT,
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|agent| agent.name() == name)
    }

    pub const ALL: [Self; 3] = [Self::ClaudeCode, Self::Codex, Self::Antigravity];

    const fn default_folder(self) -> &'static str {
        match self {
            Self::ClaudeCode => ".claude",
            Self::Codex => ".codex",
            Self::Antigravity => crate::source::antigravity::discovery::DEFAULT_FOLDER,
        }
    }

    #[must_use]
    pub const fn reads_rollouts(self) -> bool {
        matches!(self, Self::Codex | Self::Antigravity)
    }

    #[must_use]
    pub fn holds_records(self, folder: &Path) -> bool {
        match self {
            Self::ClaudeCode => folder.join("projects").is_dir(),
            Self::Codex => folder
                .join(crate::source::codex::discovery::SESSIONS)
                .is_dir(),
            Self::Antigravity => crate::source::antigravity::discovery::holds_records(folder),
        }
    }

    #[must_use]
    pub fn holds_sessions(self, folder: &Path) -> bool {
        match self {
            Self::ClaudeCode => has_session_files(folder),
            Self::Codex => crate::source::codex::discovery::has_rollouts(folder),
            Self::Antigravity => crate::source::antigravity::discovery::has_transcripts(folder),
        }
    }

    #[must_use]
    pub fn detect(folder: &Path) -> Self {
        use crate::source::codex::discovery::{ARCHIVED_SESSIONS, SESSIONS, is_rollout};
        if Self::Antigravity.holds_records(folder) {
            return Self::Antigravity;
        }
        if Self::ClaudeCode.holds_records(folder) {
            return Self::ClaudeCode;
        }
        let codex_name = folder
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(Self::Codex.default_folder()));
        if codex_name || folder.join(ARCHIVED_SESSIONS).is_dir() {
            return Self::Codex;
        }
        let rollout_layout = std::fs::read_dir(folder.join(SESSIONS)).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                let path = entry.path();
                let year_folder = path.is_dir()
                    && entry
                        .file_name()
                        .to_str()
                        .is_some_and(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()));
                year_folder || is_rollout(&path)
            })
        });
        if rollout_layout {
            Self::Codex
        } else {
            Self::ClaudeCode
        }
    }

    #[must_use]
    pub fn of_folder(folder: &Path) -> Option<Self> {
        [Self::Antigravity, Self::ClaudeCode, Self::Codex]
            .into_iter()
            .find(|agent| agent.holds_records(folder))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FolderOrigin {
    Default,
    Environment,
    Found,
    Added,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFolder {
    pub agent: FolderAgent,
    pub path: PathBuf,
    pub origin: FolderOrigin,
    pub protected_place: bool,
}

impl DataFolder {
    #[must_use]
    pub fn key(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

pub struct FolderSearch<'a> {
    pub home: &'a Path,
    pub claude_config_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub saved_environment: &'a [(FolderAgent, PathBuf)],
    pub added: &'a [PathBuf],
    pub known: &'a [(FolderAgent, PathBuf)],
    pub read_protected: bool,
    pub is_protected: &'a dyn Fn(&Path) -> bool,
}

struct Candidate {
    agent: FolderAgent,
    path: PathBuf,
    origin: FolderOrigin,
    rank: (u8, String),
    protected_place: bool,
}

impl FolderSearch<'_> {
    #[must_use]
    pub fn run(&self) -> Vec<DataFolder> {
        let mut candidates = Vec::new();
        for agent in FolderAgent::ALL {
            self.defaults(agent, &mut candidates);
            self.environment(agent, &mut candidates);
            self.home_listing(agent, &mut candidates);
            self.added(agent, &mut candidates);
            self.known(agent, &mut candidates);
        }
        candidates.sort_by(|a, b| (a.agent, a.origin, &a.rank).cmp(&(b.agent, b.origin, &b.rank)));
        let mut seen: HashSet<PathBuf> = HashSet::new();
        candidates
            .into_iter()
            .filter(|candidate| seen.insert(real_path(&candidate.path)))
            .map(|candidate| DataFolder {
                agent: candidate.agent,
                path: candidate.path,
                origin: candidate.origin,
                protected_place: candidate.protected_place,
            })
            .collect()
    }

    #[must_use]
    pub fn environment_folders(&self) -> Vec<(FolderAgent, PathBuf)> {
        [
            (FolderAgent::ClaudeCode, &self.claude_config_dir),
            (FolderAgent::Codex, &self.codex_home),
        ]
        .into_iter()
        .filter_map(|(agent, path)| path.as_ref().map(|path| (agent, path)))
        .filter(|(agent, path)| (self.is_protected)(path) || agent.holds_records(path))
        .map(|(agent, path)| (agent, path.clone()))
        .collect()
    }

    fn defaults(&self, agent: FolderAgent, out: &mut Vec<Candidate>) {
        let path = self.home.join(agent.default_folder());
        if agent.holds_sessions(&path) {
            out.push(candidate(agent, path, FolderOrigin::Default, 0, false));
        }
    }

    fn environment(&self, agent: FolderAgent, out: &mut Vec<Candidate>) {
        let variable = match agent {
            FolderAgent::ClaudeCode => &self.claude_config_dir,
            FolderAgent::Codex => &self.codex_home,
            FolderAgent::Antigravity => &None,
        };
        if let Some(path) = variable {
            self.push_named(agent, path, 0, out);
        }
        for (saved_agent, path) in self.saved_environment {
            if *saved_agent != agent {
                continue;
            }
            if is_gone(path) {
                if self.known.iter().any(|(a, p)| *a == agent && p == path) {
                    out.push(candidate(
                        agent,
                        path.clone(),
                        FolderOrigin::Environment,
                        1,
                        false,
                    ));
                }
                continue;
            }
            self.push_named(agent, path, 1, out);
        }
        if agent == FolderAgent::ClaudeCode {
            let config = self.home.join(".config").join("claude");
            if agent.holds_sessions(&config) {
                out.push(candidate(
                    agent,
                    config,
                    FolderOrigin::Environment,
                    2,
                    false,
                ));
            }
        }
    }

    fn push_named(&self, agent: FolderAgent, path: &Path, order: u8, out: &mut Vec<Candidate>) {
        let protected_place = (self.is_protected)(path);
        let found = if protected_place && !self.read_protected {
            self.belongs_to(agent, path)
        } else {
            agent.holds_records(path)
        };
        if found {
            out.push(candidate(
                agent,
                path.to_path_buf(),
                FolderOrigin::Environment,
                order,
                protected_place,
            ));
        }
    }

    fn belongs_to(&self, agent: FolderAgent, path: &Path) -> bool {
        let named = match agent {
            FolderAgent::ClaudeCode => self.claude_config_dir.as_deref(),
            FolderAgent::Codex => self.codex_home.as_deref(),
            FolderAgent::Antigravity => None,
        };
        named == Some(path)
            || self
                .saved_environment
                .iter()
                .any(|(a, p)| *a == agent && p == path)
    }

    fn home_listing(&self, agent: FolderAgent, out: &mut Vec<Candidate>) {
        let Ok(entries) = std::fs::read_dir(self.home) else {
            return;
        };
        let prefix = agent.default_folder();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(prefix) || name == prefix {
                continue;
            }
            let path = entry.path();
            if path.is_dir() && agent.holds_sessions(&path) {
                let is_link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
                out.push(Candidate {
                    agent,
                    path,
                    origin: FolderOrigin::Found,
                    rank: (u8::from(is_link), name),
                    protected_place: false,
                });
            }
        }
    }

    fn added(&self, agent: FolderAgent, out: &mut Vec<Candidate>) {
        for (order, path) in self.added.iter().enumerate() {
            if is_gone(path) && !self.known.iter().any(|(_, known)| known == path) {
                continue;
            }
            let kind = FolderAgent::of_folder(path)
                .or_else(|| self.known.iter().find(|(_, p)| p == path).map(|(a, _)| *a));
            if kind == Some(agent) {
                out.push(Candidate {
                    agent,
                    path: path.clone(),
                    origin: FolderOrigin::Added,
                    rank: (0, format!("{order:08}")),
                    protected_place: (self.is_protected)(path),
                });
            }
        }
    }

    fn known(&self, agent: FolderAgent, out: &mut Vec<Candidate>) {
        for (known_agent, path) in self.known {
            if *known_agent != agent || out.iter().any(|c| &c.path == path) {
                continue;
            }
            let origin = if *path == self.home.join(agent.default_folder()) {
                FolderOrigin::Default
            } else {
                FolderOrigin::Found
            };
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            out.push(Candidate {
                agent,
                path: path.clone(),
                origin,
                rank: (1, name),
                protected_place: (self.is_protected)(path),
            });
        }
    }
}

fn candidate(
    agent: FolderAgent,
    path: PathBuf,
    origin: FolderOrigin,
    order: u8,
    protected_place: bool,
) -> Candidate {
    Candidate {
        agent,
        path,
        origin,
        rank: (order, String::new()),
        protected_place,
    }
}

fn real_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[must_use]
pub fn watch_paths(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let records: Vec<PathBuf> = match FolderAgent::detect(dir) {
            FolderAgent::ClaudeCode => {
                paths.push(dir.clone());
                continue;
            }
            FolderAgent::Codex => [
                crate::source::codex::discovery::SESSIONS,
                crate::source::codex::discovery::ARCHIVED_SESSIONS,
            ]
            .iter()
            .map(|records| dir.join(records))
            .filter(|records| records.is_dir())
            .collect(),
            FolderAgent::Antigravity => crate::source::antigravity::discovery::brain_folders(dir),
        };
        if records.is_empty() {
            paths.push(dir.clone());
        } else {
            paths.extend(records);
        }
    }
    paths
}

#[must_use]
pub fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || real_path(a) == real_path(b)
}

#[must_use]
pub fn is_gone(path: &Path) -> bool {
    std::fs::metadata(path).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub path: PathBuf,
    pub listable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanFolders {
    pub read: Vec<PathBuf>,
    pub holders: Vec<Holder>,
}

impl ScanFolders {
    #[must_use]
    pub fn reading(read: Vec<PathBuf>) -> Self {
        Self {
            read,
            holders: Vec::new(),
        }
    }

    #[must_use]
    pub fn only(&self, folder: &Path) -> Self {
        let mut holders = self.holders.clone();
        holders.extend(
            self.read
                .iter()
                .filter(|other| other.as_path() != folder)
                .map(|other| Holder {
                    path: other.clone(),
                    listable: true,
                }),
        );
        Self {
            read: vec![folder.to_path_buf()],
            holders,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedFolder {
    pub agent: FolderAgent,
    pub path: PathBuf,
    pub off: bool,
    pub gone: bool,
    pub blocked: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderSet {
    folders: Vec<DataFolder>,
    off: Vec<PathBuf>,
    gone: HashSet<PathBuf>,
    read_protected: bool,
}

impl FolderSet {
    #[must_use]
    pub fn new(folders: Vec<DataFolder>, off: Vec<PathBuf>, read_protected: bool) -> Self {
        let gone = folders
            .iter()
            .filter(|folder| is_gone(&folder.path))
            .map(|folder| folder.path.clone())
            .collect();
        Self {
            folders,
            off,
            gone,
            read_protected,
        }
    }

    #[must_use]
    pub fn folders(&self) -> &[DataFolder] {
        &self.folders
    }

    #[must_use]
    pub fn contains(&self, path: &Path) -> bool {
        self.folders.iter().any(|folder| folder.path == path)
    }

    #[must_use]
    pub fn find(&self, path: &Path) -> Option<&DataFolder> {
        self.folders
            .iter()
            .find(|folder| same_folder(&folder.path, path))
    }

    pub fn set_off(&mut self, off: Vec<PathBuf>) {
        self.off = off;
    }

    pub fn set_read_protected(&mut self, on: bool) {
        self.read_protected = on;
    }

    pub fn add(&mut self, folder: DataFolder) {
        if !self.contains(&folder.path) {
            self.folders.push(folder);
        }
    }

    pub fn remove(&mut self, path: &Path) {
        self.folders.retain(|folder| folder.path != path);
        self.gone.remove(path);
    }

    #[must_use]
    pub fn is_off(&self, path: &Path) -> bool {
        self.off.iter().any(|off| off == path)
    }

    #[must_use]
    pub fn is_gone(&self, path: &Path) -> bool {
        self.gone.contains(path)
    }

    #[must_use]
    pub fn is_blocked(&self, folder: &DataFolder) -> bool {
        folder.protected_place && folder.origin == FolderOrigin::Environment && !self.read_protected
    }

    pub fn check(&mut self) -> Vec<PathBuf> {
        let mut returned = Vec::new();
        for folder in &self.folders {
            let now_gone = is_gone(&folder.path);
            if now_gone {
                self.gone.insert(folder.path.clone());
            } else if self.gone.remove(&folder.path) {
                returned.push(folder.path.clone());
            }
        }
        returned
    }

    #[must_use]
    pub fn gone_paths(&self) -> Vec<PathBuf> {
        let mut gone: Vec<PathBuf> = self.gone.iter().cloned().collect();
        gone.sort();
        gone
    }

    #[must_use]
    pub fn reads(&self, folder: &DataFolder) -> bool {
        !self.is_off(&folder.path) && !self.is_gone(&folder.path) && !self.is_blocked(folder)
    }

    #[must_use]
    pub fn read(&self) -> Vec<PathBuf> {
        self.folders
            .iter()
            .filter(|folder| self.reads(folder))
            .map(|folder| folder.path.clone())
            .collect()
    }

    #[must_use]
    pub fn scan_folders(&self) -> ScanFolders {
        let holders = self
            .folders
            .iter()
            .filter(|folder| !self.reads(folder) && !self.is_gone(&folder.path))
            .map(|folder| Holder {
                path: folder.path.clone(),
                listable: !self.is_blocked(folder),
            })
            .collect();
        ScanFolders {
            read: self.read(),
            holders,
        }
    }

    #[must_use]
    pub fn hidden(&self) -> Vec<String> {
        self.folders
            .iter()
            .filter(|folder| self.is_off(&folder.path))
            .map(DataFolder::key)
            .collect()
    }

    #[must_use]
    pub fn listed(&self) -> Vec<ListedFolder> {
        self.folders
            .iter()
            .map(|folder| ListedFolder {
                agent: folder.agent,
                path: folder.path.clone(),
                off: self.is_off(&folder.path),
                gone: self.is_gone(&folder.path),
                blocked: self.is_blocked(folder),
            })
            .collect()
    }
}

pub struct Launch<'a> {
    pub home: &'a Path,
    pub use_environment: bool,
    pub known: &'a [(FolderAgent, PathBuf)],
    pub is_protected: &'a dyn Fn(&Path) -> bool,
}

impl Launch<'_> {
    #[must_use]
    pub fn discover(&self, settings: &mut crate::settings::Settings) -> FolderSet {
        let variable = |name: &str| {
            self.use_environment
                .then(|| std::env::var_os(name))
                .flatten()
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        self.discover_with(
            settings,
            variable("CLAUDE_CONFIG_DIR"),
            variable("CODEX_HOME"),
        )
    }

    #[must_use]
    pub fn discover_with(
        &self,
        settings: &mut crate::settings::Settings,
        claude_config_dir: Option<PathBuf>,
        codex_home: Option<PathBuf>,
    ) -> FolderSet {
        let saved = settings.saved_environment();
        let added = settings.added_folders.clone();
        let search = FolderSearch {
            home: self.home,
            claude_config_dir,
            codex_home,
            saved_environment: &saved,
            added: &added,
            known: self.known,
            read_protected: settings.read_protected_folders,
            is_protected: self.is_protected,
        };
        let found = search.run();
        settings.remember_environment(&search.environment_folders());
        let listed = |path: &PathBuf| found.iter().any(|folder| &folder.path == path);
        settings.added_folders.retain(listed);
        settings
            .environment_folders
            .retain(|saved| listed(&saved.path));
        settings.off_folders.retain(listed);
        FolderSet::new(
            found,
            settings.off_folders.clone(),
            settings.read_protected_folders,
        )
    }
}
