use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use lumeter::login::{LOGIN_ARGUMENT, LoginChange, LoginEntry, stable_program};
use lumeter::platform::Paths;
use lumeter::settings::{SETTINGS_FILE, SettingsFile};
use tempfile::TempDir;

fn real_paths(home: &Path) -> Paths {
    Paths::resolve(None, Some(home.to_path_buf())).unwrap()
}

#[test]
fn homebrew_cellar_paths_point_at_the_prefix_bin() {
    assert_eq!(
        stable_program(Path::new("/opt/homebrew/Cellar/lumeter/0.4.1/bin/lumeter")),
        Some(PathBuf::from("/opt/homebrew/bin/lumeter"))
    );
}

#[test]
fn other_install_paths_are_kept() {
    for path in [
        "/opt/homebrew/bin/lumeter",
        "/Users/someone/.cargo/bin/lumeter",
        "/Users/someone/Applications/Lumeter.app/Contents/MacOS/lumeter",
        "/Users/someone/.local/bin/lumeter",
    ] {
        assert_eq!(stable_program(Path::new(path)), Some(PathBuf::from(path)));
    }
}

#[test]
fn cargo_builds_never_register() {
    for path in [
        "/work/lumeter/target/debug/lumeter",
        "/work/lumeter/target/release/lumeter",
        "/work/lumeter/target/aarch64-apple-darwin/release/lumeter",
        "/work/lumeter/target/debug/deps/lumeter-1a2b3c",
    ] {
        assert_eq!(stable_program(Path::new(path)), None, "{path}");
    }
}

#[test]
fn lumeter_home_never_registers() {
    let home = TempDir::new().unwrap();
    let paths = Paths::resolve(
        Some(home.path().to_path_buf()),
        Some(PathBuf::from("/Users/someone")),
    )
    .unwrap();
    assert_eq!(
        LoginEntry::for_program(&paths, Path::new("/opt/homebrew/bin/lumeter")),
        None
    );
}

#[test]
fn the_launch_agent_restarts_only_after_a_crash() {
    let home = TempDir::new().unwrap();
    let entry = LoginEntry::for_program(
        &real_paths(home.path()),
        Path::new("/opt/homebrew/Cellar/lumeter/0.4.1/bin/lumeter"),
    )
    .unwrap();

    assert_eq!(
        entry.path(),
        home.path()
            .join("Library/LaunchAgents/io.github.pbtkhoa.lumeter.plist")
    );
    let plist = entry.contents();
    assert!(plist.contains("<string>/opt/homebrew/bin/lumeter</string>"));
    assert!(plist.contains(&format!("<string>{LOGIN_ARGUMENT}</string>")));
    assert!(plist.contains("<key>RunAtLoad</key>\n\t<true/>"));
    assert!(plist.contains("<key>SuccessfulExit</key>\n\t\t<false/>"));
}

#[test]
fn a_drifted_entry_is_rewritten_and_a_current_one_is_left_alone() {
    let home = TempDir::new().unwrap();
    let paths = real_paths(home.path());
    let old = LoginEntry::for_program(
        &paths,
        Path::new("/opt/homebrew/Cellar/lumeter/0.4.1/bin/lumeter"),
    )
    .unwrap();
    let fs_entry = home
        .path()
        .join("Library/LaunchAgents/io.github.pbtkhoa.lumeter.plist");
    fs::create_dir_all(fs_entry.parent().unwrap()).unwrap();
    fs::write(
        &fs_entry,
        old.contents()
            .replace("/opt/homebrew/bin", "/usr/local/Cellar/lumeter/0.3.0/bin"),
    )
    .unwrap();

    assert_eq!(old.sync(true).unwrap(), LoginChange::Written);
    assert_eq!(fs::read_to_string(&fs_entry).unwrap(), old.contents());
    assert_eq!(
        fs::metadata(&fs_entry).unwrap().permissions().mode() & 0o777,
        0o644
    );

    assert_eq!(old.sync(true).unwrap(), LoginChange::Unchanged);

    let moved = LoginEntry::launch_agent(
        home.path(),
        Path::new("/Users/someone/Applications/Lumeter.app/Contents/MacOS/lumeter"),
    );
    assert_eq!(moved.sync(true).unwrap(), LoginChange::Written);
    assert!(
        fs::read_to_string(&fs_entry)
            .unwrap()
            .contains("Lumeter.app/Contents/MacOS/lumeter")
    );
}

#[test]
fn turning_it_off_removes_the_entry() {
    let home = TempDir::new().unwrap();
    let entry = LoginEntry::launch_agent(home.path(), Path::new("/opt/homebrew/bin/lumeter"));

    assert_eq!(entry.sync(true).unwrap(), LoginChange::Written);
    assert!(entry.path().exists());
    assert_eq!(entry.sync(false).unwrap(), LoginChange::Removed);
    assert!(!entry.path().exists());
    assert_eq!(entry.sync(false).unwrap(), LoginChange::Unchanged);
    assert!(!entry.path().with_extension("tmp").exists());
}

#[test]
fn start_at_login_is_on_by_default_and_survives_older_settings_files() {
    let config = TempDir::new().unwrap();
    assert!(SettingsFile::load(config.path()).settings().start_at_login);

    fs::write(config.path().join(SETTINGS_FILE), "hide = true\n").unwrap();
    let older = SettingsFile::load(config.path());
    assert!(older.settings().start_at_login);
    assert!(older.settings().hide);

    let mut settings = older;
    settings
        .update(|settings| settings.start_at_login = false)
        .unwrap();
    assert!(!SettingsFile::load(config.path()).settings().start_at_login);
}
