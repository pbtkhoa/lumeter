use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::source::folders::FolderAgent;

pub const SETTINGS_FILE: &str = "settings.toml";
pub const UNREADABLE_SUFFIX: &str = "bad";
const TEMP_SUFFIX: &str = "tmp";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowSize {
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFolder {
    pub agent: FolderAgent,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtelFolder {
    pub path: PathBuf,
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub created_env: bool,
    #[serde(default)]
    pub created_file: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub hide: bool,
    pub start_at_login: bool,
    pub read_protected_folders: bool,
    pub off_folders: Vec<PathBuf>,
    pub added_folders: Vec<PathBuf>,
    pub window: Option<WindowSize>,
    pub environment_folders: Vec<SavedFolder>,
    pub otel_folders: Vec<OtelFolder>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hide: false,
            start_at_login: true,
            read_protected_folders: false,
            off_folders: Vec::new(),
            added_folders: Vec::new(),
            window: None,
            environment_folders: Vec::new(),
            otel_folders: Vec::new(),
        }
    }
}

impl Settings {
    #[must_use]
    pub fn read(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|contents| toml::from_str(&contents).ok())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn is_off(&self, folder: &Path) -> bool {
        self.off_folders.iter().any(|off| off == folder)
    }

    pub fn set_off(&mut self, folder: &Path, off: bool) {
        self.off_folders.retain(|known| known != folder);
        if off {
            self.off_folders.push(folder.to_path_buf());
        }
    }

    #[must_use]
    pub fn saved_environment(&self) -> Vec<(FolderAgent, PathBuf)> {
        self.environment_folders
            .iter()
            .map(|saved| (saved.agent, saved.path.clone()))
            .collect()
    }

    pub fn remember_environment(&mut self, found: &[(FolderAgent, PathBuf)]) {
        for (agent, path) in found {
            if !self
                .environment_folders
                .iter()
                .any(|saved| &saved.path == path)
            {
                self.environment_folders.push(SavedFolder {
                    agent: *agent,
                    path: path.clone(),
                });
            }
        }
    }

    #[must_use]
    pub fn any_otel_on(&self, read_folders: &[PathBuf]) -> bool {
        self.otel_folders
            .iter()
            .any(|entry| !self.is_off(&entry.path) && read_folders.contains(&entry.path))
    }

    pub fn forget_folder(&mut self, folder: &Path) {
        self.added_folders.retain(|known| known != folder);
        self.environment_folders
            .retain(|saved| saved.path != folder);
        self.off_folders.retain(|known| known != folder);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettingsFile {
    path: PathBuf,
    settings: Settings,
    was_unreadable: bool,
}

impl SettingsFile {
    #[must_use]
    pub fn load(app_dir: &Path) -> Self {
        let path = app_dir.join(SETTINGS_FILE);
        let (settings, was_unreadable) = match fs::read_to_string(&path) {
            Ok(contents) => {
                if let Ok(settings) = toml::from_str::<Settings>(&contents) {
                    (settings, false)
                } else {
                    let _ = fs::rename(&path, unreadable_path(&path));
                    (Settings::default(), true)
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (Settings::default(), false),
            Err(_) => (Settings::default(), true),
        };
        Self {
            path,
            settings,
            was_unreadable,
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    #[must_use]
    pub const fn was_unreadable(&self) -> bool {
        self.was_unreadable
    }

    pub fn update(&mut self, change: impl FnOnce(&mut Settings)) -> io::Result<()> {
        let before = self.settings.clone();
        change(&mut self.settings);
        if self.settings == before {
            return Ok(());
        }
        self.save()
    }

    fn save(&self) -> io::Result<()> {
        let contents = toml::to_string(&self.settings).map_err(io::Error::other)?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = self.path.with_extension(format!("toml.{TEMP_SUFFIX}"));
        write_private(&temp, contents.as_bytes())?;
        fs::rename(&temp, &self.path)
    }
}

#[must_use]
pub fn unreadable_path(path: &Path) -> PathBuf {
    path.with_extension(format!("toml.{UNREADABLE_SUFFIX}"))
}

fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(contents)?;
    file.sync_all()
}
