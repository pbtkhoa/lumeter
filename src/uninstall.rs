use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::crash::CRASH_PREFIX;
use crate::install::{InstallChannel, Removal, SCRIPT_BINARY};
use crate::instance::{self, LOCK_FILE, SOCKET_FILE, Stopped};
use crate::login::launch_agent_path;
use crate::otel::setup::{BACKUP_FOLDER, claude_settings_path, remove_otel_keys};
use crate::platform::Paths;
use crate::settings::{SETTINGS_FILE, SettingsFile, unreadable_path};

pub const QUIT_WAIT: Duration = Duration::from_secs(10);
const DELETE_QUESTION: &str = "Delete history and settings too? [y/N] ";
const APP_BUNDLE: &str = "Lumeter.app";
const INDEX_FILE: &str = "index.db";
const CRASH_FILE_END: &str = ".txt";
const OWN_ENTRIES: [&str; 3] = [LOCK_FILE, SOCKET_FILE, BACKUP_FOLDER];
const FILES_WITH_SIDECARS: [&str; 2] = [INDEX_FILE, SETTINGS_FILE];
const SIDECARS: [&str; 5] = ["-wal", "-shm", "-journal", ".bad", ".tmp"];

pub struct Uninstall<'a> {
    pub paths: &'a Paths,
    pub exe: &'a Path,
    pub channel: InstallChannel,
    pub quit_wait: Duration,
}

struct Report<'a, W: Write> {
    out: &'a mut W,
    clean: bool,
}

impl<W: Write> Report<'_, W> {
    fn line(&mut self, text: &str) -> io::Result<()> {
        writeln!(self.out, "{text}")
    }

    fn problem(&mut self, text: &str) -> io::Result<()> {
        self.clean = false;
        self.line(text)
    }

    fn ask(&mut self, question: &str, answers: &mut impl BufRead) -> io::Result<bool> {
        write!(self.out, "{question}")?;
        self.out.flush()?;
        let yes = answered_yes(answers);
        self.line("")?;
        Ok(yes)
    }
}

impl Uninstall<'_> {
    pub fn run(&self, answers: &mut impl BufRead, out: &mut impl Write) -> io::Result<bool> {
        let mut report = Report { out, clean: true };
        match instance::quit_running(self.paths.app_dir(), self.quit_wait) {
            Ok(Stopped::Quit) => report.line("Quit the running Lumeter.")?,
            Ok(Stopped::NotRunning) => {}
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                report.problem(
                    "Lumeter is still running. Quit it from the menu bar, then run lumeter uninstall again.",
                )?;
                return Ok(false);
            }
            Err(error) => {
                report.problem(&format!("Could not ask Lumeter to quit: {error}"))?;
                return Ok(false);
            }
        }
        let mut settings = SettingsFile::load(self.paths.app_dir());
        remove_otel_lines(&mut settings, &mut report)?;
        for leftover in self.leftovers() {
            match remove_path(&leftover) {
                Ok(true) => report.line(&format!("Removed {}", leftover.display()))?,
                Ok(false) => {}
                Err(error) => {
                    report.problem(&format!("Could not remove {}: {error}", leftover.display()))?;
                }
            }
        }
        if report.ask(DELETE_QUESTION, answers)? {
            match self.delete_history() {
                Ok(()) => report.line("Deleted history and settings.")?,
                Err(error) => {
                    report.problem(&format!("Could not delete history and settings: {error}"))?;
                }
            }
        } else {
            report.line(&format!(
                "Kept history and settings in {}",
                self.paths.app_dir().display()
            ))?;
        }
        self.remove_binary(&mut report)?;
        Ok(report.clean)
    }

    fn leftovers(&self) -> [PathBuf; 2] {
        let home = self.paths.home_dir();
        [
            launch_agent_path(home),
            home.join("Applications").join(APP_BUNDLE),
        ]
    }

    fn delete_history(&self) -> io::Result<()> {
        if self.paths.is_custom_home() {
            return delete_own_entries(self.paths.app_dir());
        }
        remove_path(self.paths.app_dir())?;
        Ok(())
    }

    fn remove_binary(&self, report: &mut Report<'_, impl Write>) -> io::Result<()> {
        match self.channel.removal() {
            Removal::DeleteBinary => {
                delete_binary(self.exe, report)?;
                let terminal_binary = self.paths.home_dir().join(SCRIPT_BINARY);
                if terminal_binary.exists() {
                    delete_binary(&terminal_binary, report)?;
                }
                Ok(())
            }
            Removal::Command(command) => {
                report.line(&format!("To remove the binary, run: {command}"))
            }
            Removal::DeleteByHand => report.line(&format!(
                "To remove the binary, delete {}",
                self.exe.display()
            )),
        }
    }
}

fn remove_otel_lines(
    settings: &mut SettingsFile,
    report: &mut Report<'_, impl Write>,
) -> io::Result<()> {
    if settings.was_unreadable() {
        report.problem(&format!(
            "Lumeter's settings could not be read (kept as {}), so any OTEL lines it added to Claude Code settings are left in place.",
            unreadable_path(settings.path()).display()
        ))?;
        return Ok(());
    }
    let mut cleaned = Vec::new();
    for record in &settings.settings().otel_folders {
        let file = claude_settings_path(&record.path);
        match remove_otel_keys(record) {
            Ok(removed) => {
                if removed {
                    report.line(&format!(
                        "Removed Lumeter's OTEL lines from {}",
                        file.display()
                    ))?;
                }
                cleaned.push(record.path.clone());
            }
            Err(error) => report.problem(&format!(
                "Could not remove Lumeter's OTEL lines from {}: {error}",
                file.display()
            ))?,
        }
    }
    if let Err(error) = settings.update(|settings| {
        settings
            .otel_folders
            .retain(|record| !cleaned.contains(&record.path));
    }) {
        report.problem(&format!(
            "Could not update {}: {error}",
            settings.path().display()
        ))?;
    }
    Ok(())
}

fn answered_yes(answers: &mut impl BufRead) -> bool {
    let mut answer = String::new();
    if answers.read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn delete_binary(binary: &Path, report: &mut Report<'_, impl Write>) -> io::Result<()> {
    match remove_path(binary) {
        Ok(_) => report.line(&format!("Removed {}", binary.display())),
        Err(error) => report.problem(&format!("Could not remove {}: {error}", binary.display())),
    }
}

fn remove_path(path: &Path) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if metadata.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(true)
}

fn is_own_entry(name: &str) -> bool {
    if OWN_ENTRIES.contains(&name) {
        return true;
    }
    if name.starts_with(CRASH_PREFIX) && name.ends_with(CRASH_FILE_END) {
        return true;
    }
    FILES_WITH_SIDECARS.iter().any(|file| {
        name.strip_prefix(file).is_some_and(|rest| {
            rest.is_empty() || SIDECARS.contains(&rest) || is_index_upgrade_backup(rest)
        })
    })
}

fn is_index_upgrade_backup(rest: &str) -> bool {
    rest.strip_prefix(".v")
        .and_then(|rest| rest.strip_suffix(".bak"))
        .is_some_and(|version| {
            !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn delete_own_entries(dir: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if is_own_entry(&entry.file_name().to_string_lossy()) {
            remove_path(&entry.path())?;
        }
    }
    Ok(())
}
