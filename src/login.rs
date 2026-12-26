use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use crate::platform::Paths;

pub const LOGIN_ARGUMENT: &str = "__login";
pub const APP_ID: &str = "io.github.pbtkhoa.lumeter";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginChange {
    Unchanged,
    Written,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginEntry {
    path: PathBuf,
    contents: String,
}

impl LoginEntry {
    #[must_use]
    pub fn launch_agent(home: &Path, program: &Path) -> Self {
        Self {
            path: launch_agent_path(home),
            contents: launch_agent_plist(program),
        }
    }

    #[must_use]
    pub fn for_program(paths: &Paths, program: &Path) -> Option<Self> {
        if paths.is_custom_home() {
            return None;
        }
        let program = stable_program(program)?;
        Some(Self::launch_agent(paths.home_dir(), &program))
    }

    #[must_use]
    pub fn for_this_machine(paths: &Paths) -> Option<Self> {
        let program = std::env::current_exe().ok()?;
        Self::for_program(paths, &program)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn contents(&self) -> &str {
        &self.contents
    }

    pub fn sync(&self, on: bool) -> io::Result<LoginChange> {
        if !on {
            return match fs::remove_file(&self.path) {
                Ok(()) => Ok(LoginChange::Removed),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(LoginChange::Unchanged),
                Err(error) => Err(error),
            };
        }
        if fs::read_to_string(&self.path).is_ok_and(|current| current == self.contents) {
            return Ok(LoginChange::Unchanged);
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = self.path.with_extension("tmp");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o644)
            .open(&temp)?;
        file.write_all(self.contents.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, &self.path)?;
        Ok(LoginChange::Written)
    }
}

#[must_use]
pub fn launch_agent_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{APP_ID}.plist"))
}

#[must_use]
pub fn stable_program(exe: &Path) -> Option<PathBuf> {
    let parts: Vec<&OsStr> = exe
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part),
            _ => None,
        })
        .collect();
    if is_cargo_build(&parts) {
        return None;
    }
    if let Some(prefix) = homebrew_prefix(exe, &parts) {
        return Some(prefix.join("bin").join("lumeter"));
    }
    Some(exe.to_path_buf())
}

fn is_cargo_build(parts: &[&OsStr]) -> bool {
    parts.iter().enumerate().any(|(index, part)| {
        *part == "target"
            && parts[index + 1..]
                .iter()
                .take(2)
                .any(|next| *next == "debug" || *next == "release")
    })
}

fn homebrew_prefix(exe: &Path, parts: &[&OsStr]) -> Option<PathBuf> {
    let cellar = parts.iter().rposition(|part| *part == "Cellar")?;
    let rest = &parts[cellar + 1..];
    if rest.len() != 4 || rest[0] != "lumeter" || rest[2] != "bin" || rest[3] != "lumeter" {
        return None;
    }
    let mut prefix = exe.to_path_buf();
    for _ in 0..=rest.len() {
        prefix.pop();
    }
    Some(prefix)
}

fn launch_agent_plist(program: &Path) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
\t<key>Label</key>\n\
\t<string>{APP_ID}</string>\n\
\t<key>ProgramArguments</key>\n\
\t<array>\n\
\t\t<string>{}</string>\n\
\t\t<string>{LOGIN_ARGUMENT}</string>\n\
\t</array>\n\
\t<key>RunAtLoad</key>\n\
\t<true/>\n\
\t<key>KeepAlive</key>\n\
\t<dict>\n\
\t\t<key>SuccessfulExit</key>\n\
\t\t<false/>\n\
\t</dict>\n\
\t<key>ProcessType</key>\n\
\t<string>Interactive</string>\n\
\t<key>LimitLoadToSessionType</key>\n\
\t<string>Aqua</string>\n\
</dict>\n\
</plist>\n",
        xml_escape(&program.to_string_lossy())
    )
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
