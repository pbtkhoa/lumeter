use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use lumeter::install::InstallChannel;
use lumeter::instance::{Claim, Message, claim};
use lumeter::otel::setup::{OtelPlan, OtelSetupPaths, plan_otel, turn_on_otel};
use lumeter::platform::Paths;
use lumeter::settings::SettingsFile;
use lumeter::uninstall::Uninstall;
use tempfile::TempDir;

const USER_CLAUDE_SETTINGS: &str = "{\n  \"model\": \"opus\",\n  \"env\": {\n    \"CLAUDE_CODE_AUTO_COMPACT_WINDOW\": \"200000\"\n  }\n}\n";

const LUMETER_LEFTOVERS: [&str; 2] = [
    "Library/LaunchAgents/io.github.pbtkhoa.lumeter.plist",
    "Applications/Lumeter.app/Contents/MacOS/lumeter",
];

const LUMETER_HISTORY: [&str; 6] = [
    "index.db",
    "index.db-wal",
    "index.db.v9.bak",
    "settings.toml.bad",
    "crash-20261201-101500.txt",
    "app.lock",
];

const OTHER_FILES: [&str; 8] = [
    "crash-notes.md",
    "index.dbx",
    "otel-backups-old/settings.json",
    "settings.toml.mine",
    "Library/LaunchAgents/com.example.other.plist",
    "Applications/Other.app/Contents/MacOS/other",
    ".claude/projects/-home-dev-p1/session.jsonl",
    "notes.txt",
];

struct FakeHome {
    dir: TempDir,
}

impl FakeHome {
    fn new() -> Self {
        let home = Self {
            dir: TempDir::new().unwrap(),
        };
        for file in LUMETER_LEFTOVERS
            .iter()
            .chain(&LUMETER_HISTORY)
            .chain(&OTHER_FILES)
        {
            home.write(file, file);
        }
        home.write(".claude/settings.json", USER_CLAUDE_SETTINGS);
        home.turn_on_otel();
        home
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.path().join(relative)).unwrap()
    }

    fn exists(&self, relative: &str) -> bool {
        self.path().join(relative).exists()
    }

    fn claude_dir(&self) -> PathBuf {
        self.path().join(".claude")
    }

    fn turn_on_otel(&self) {
        let setup = OtelSetupPaths {
            managed_dir: self.path().join("Library/Application Support/ClaudeCode"),
            backup_dir: self.path().join("otel-backups"),
        };
        let OtelPlan::Add(shown) = plan_otel(&self.claude_dir(), &setup) else {
            panic!("OTEL can be turned on");
        };
        let mut settings = SettingsFile::load(self.path());
        turn_on_otel(&mut settings, &self.claude_dir(), &setup, &shown, 0).unwrap();
        assert!(
            self.read(".claude/settings.json")
                .contains("OTEL_LOGS_EXPORTER")
        );
    }

    fn other_files(&self) -> BTreeMap<String, String> {
        OTHER_FILES
            .iter()
            .map(|file| ((*file).to_string(), self.read(file)))
            .collect()
    }

    fn uninstall(&self, answer: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lumeter"))
            .arg("uninstall")
            .env("LUMETER_HOME", self.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(answer.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn uninstall_removes_every_trace_and_keeps_history_by_default() {
    let home = FakeHome::new();
    let others = home.other_files();

    let output = home.uninstall("\n");

    assert!(output.status.success(), "{}", stdout(&output));
    for leftover in LUMETER_LEFTOVERS {
        assert!(!home.exists(leftover), "{leftover} is still there");
    }
    assert!(!home.exists("Applications/Lumeter.app"));
    assert_eq!(home.read(".claude/settings.json"), USER_CLAUDE_SETTINGS);
    assert_eq!(home.other_files(), others);
    for kept in LUMETER_HISTORY {
        assert!(home.exists(kept), "{kept} was deleted without asking");
    }
    assert_eq!(
        SettingsFile::load(home.path()).settings().otel_folders,
        Vec::new()
    );
    let printed = stdout(&output);
    assert!(printed.contains("Delete history and settings too? [y/N]"));
    assert!(printed.contains("Kept history and settings"));
}

#[test]
fn uninstall_deletes_history_and_settings_when_asked() {
    let home = FakeHome::new();
    let others = home.other_files();

    let output = home.uninstall("y\n");

    assert!(output.status.success(), "{}", stdout(&output));
    for gone in LUMETER_HISTORY
        .iter()
        .chain(&["settings.toml", "otel-backups"])
    {
        assert!(!home.exists(gone), "{gone} is still there");
    }
    assert_eq!(home.read(".claude/settings.json"), USER_CLAUDE_SETTINGS);
    assert_eq!(home.other_files(), others);
    assert!(stdout(&output).contains("Deleted history and settings"));
}

#[test]
fn uninstall_without_an_answer_keeps_history() {
    let home = FakeHome::new();

    let output = home.uninstall("");

    assert!(output.status.success(), "{}", stdout(&output));
    assert!(home.exists("index.db"));
    assert!(home.exists("settings.toml"));
}

#[test]
fn uninstall_asks_the_running_app_to_quit_first() {
    let home = FakeHome::new();
    let Claim::First(instance) = claim(home.path()).unwrap() else {
        panic!("no app is running yet");
    };
    let (asked, quit_seen) = mpsc::channel();
    instance
        .serve(move |message| {
            let _ = asked.send(message);
        })
        .unwrap();
    let app = std::thread::spawn(move || {
        let message = quit_seen.recv_timeout(Duration::from_secs(10)).unwrap();
        drop(instance);
        message
    });

    let output = home.uninstall("\n");

    assert_eq!(app.join().unwrap(), Message::Quit);
    assert!(output.status.success(), "{}", stdout(&output));
    assert!(stdout(&output).contains("Quit the running Lumeter"));
    assert!(!home.exists(LUMETER_LEFTOVERS[0]));
}

#[test]
fn help_lists_uninstall() {
    let output = Command::new(env!("CARGO_BIN_EXE_lumeter"))
        .arg("--help")
        .output()
        .unwrap();

    assert!(stdout(&output).contains("uninstall"));
}

fn uninstall_in(paths: &Paths, exe: &Path, channel: InstallChannel, answer: &str) -> String {
    let mut printed = Vec::new();
    let clean = Uninstall {
        paths,
        exe,
        channel,
        quit_wait: Duration::from_secs(1),
    }
    .run(&mut answer.as_bytes(), &mut printed)
    .unwrap();
    let printed = String::from_utf8(printed).unwrap();
    assert!(clean, "{printed}");
    printed
}

#[test]
fn a_real_home_loses_the_app_folder_and_the_curl_binary() {
    let home = TempDir::new().unwrap();
    let paths = Paths::resolve(None, Some(home.path().to_path_buf())).unwrap();
    let files = [
        "Library/Application Support/Lumeter/index.db",
        "Library/Application Support/Lumeter/later-file",
        "Library/Application Support/Lumeter/settings.toml",
        "Library/LaunchAgents/io.github.pbtkhoa.lumeter.plist",
        ".local/bin/lumeter",
        "Library/Application Support/Other/keep",
        ".local/bin/other",
    ];
    for file in files {
        let path = home.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let contents = if file.ends_with("settings.toml") {
            "hide = false\n"
        } else {
            file
        };
        fs::write(path, contents).unwrap();
    }
    let exe = home.path().join(".local/bin/lumeter");
    let channel = InstallChannel::detect(&exe, home.path(), None);

    let printed = uninstall_in(&paths, &exe, channel, "yes\n");

    for gone in [
        "Library/Application Support/Lumeter",
        "Library/LaunchAgents/io.github.pbtkhoa.lumeter.plist",
        ".local/bin/lumeter",
    ] {
        assert!(!home.path().join(gone).exists(), "{gone} is still there");
    }
    for kept in ["Library/Application Support/Other/keep", ".local/bin/other"] {
        assert!(home.path().join(kept).exists(), "{kept} was deleted");
    }
    assert!(printed.contains(&format!("Removed {}", exe.display())));
}

#[test]
fn uninstalling_from_the_app_also_removes_the_terminal_binary_the_script_placed() {
    let home = TempDir::new().unwrap();
    let paths = Paths::resolve(None, Some(home.path().to_path_buf())).unwrap();
    let app_binary = home
        .path()
        .join("Applications/Lumeter.app/Contents/MacOS/lumeter");
    let terminal_binary = home.path().join(".local/bin/lumeter");
    for binary in [&app_binary, &terminal_binary] {
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(binary, "binary").unwrap();
    }
    let channel = InstallChannel::detect(&app_binary, home.path(), None);

    let printed = uninstall_in(&paths, &app_binary, channel, "n\n");

    assert!(!home.path().join("Applications/Lumeter.app").exists());
    assert!(!terminal_binary.exists(), "{printed}");
}

#[test]
fn a_real_macos_home_keeps_its_folder_when_the_answer_is_no() {
    let home = TempDir::new().unwrap();
    let paths = Paths::resolve(None, Some(home.path().to_path_buf())).unwrap();
    let index = home
        .path()
        .join("Library/Application Support/Lumeter/index.db");
    fs::create_dir_all(index.parent().unwrap()).unwrap();
    fs::write(&index, "index").unwrap();
    let exe = home
        .path()
        .join("Applications/Lumeter.app/Contents/MacOS/lumeter");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "binary").unwrap();
    let channel = InstallChannel::detect(&exe, home.path(), None);

    let printed = uninstall_in(&paths, &exe, channel, "n\n");

    assert!(index.exists());
    assert!(!home.path().join("Applications/Lumeter.app").exists());
    assert!(printed.contains(&format!(
        "Kept history and settings in {}",
        home.path().join("Library/Application Support/Lumeter").display()
    )));
}

#[test]
fn package_installs_get_the_exact_command_and_the_binary_stays() {
    let home = TempDir::new().unwrap();
    let paths = Paths::resolve(None, Some(home.path().to_path_buf())).unwrap();
    let exe = home.path().join("bin/lumeter");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "binary").unwrap();

    for (channel, line) in [
        (
            InstallChannel::Homebrew,
            "To remove the binary, run: brew uninstall lumeter".to_string(),
        ),
        (
            InstallChannel::Cargo,
            "To remove the binary, run: cargo uninstall lumeter".to_string(),
        ),
        (
            InstallChannel::Tarball,
            format!("To remove the binary, delete {}", exe.display()),
        ),
    ] {
        let printed = uninstall_in(&paths, &exe, channel, "\n");
        assert!(printed.contains(&line), "{channel:?}: {printed}");
        assert!(exe.exists(), "{channel:?} deleted the binary");
    }
}

#[test]
fn uninstall_says_nothing_about_otel_lines_that_are_already_gone() {
    let home = FakeHome::new();
    home.write(".claude/settings.json", USER_CLAUDE_SETTINGS);

    let output = home.uninstall("\n");

    assert!(output.status.success(), "{}", stdout(&output));
    assert!(!stdout(&output).contains("OTEL"), "{}", stdout(&output));
    assert_eq!(home.read(".claude/settings.json"), USER_CLAUDE_SETTINGS);
    assert_eq!(
        SettingsFile::load(home.path()).settings().otel_folders,
        Vec::new()
    );
}
