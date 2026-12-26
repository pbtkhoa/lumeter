use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use lumeter::install::InstallChannel;
use tempfile::TempDir;

const ARCHIVE: &str = "lumeter-aarch64-apple-darwin";

struct Machine {
    root: TempDir,
}

impl Machine {
    fn new() -> Self {
        let machine = Self {
            root: tempfile::tempdir().expect("temp dir"),
        };
        fs::create_dir_all(machine.home()).expect("home");
        fs::create_dir_all(machine.release()).expect("release");
        machine
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home dir")
    }

    fn release(&self) -> PathBuf {
        self.root.path().join("release")
    }

    fn binary(&self) -> PathBuf {
        self.home().join(".local/bin/lumeter")
    }

    fn app(&self) -> PathBuf {
        self.home().join("Applications/Lumeter.app")
    }

    fn publish(&self, version: &str) {
        let stage = self.root.path().join("stage");
        let folder = stage.join(ARCHIVE);
        fs::create_dir_all(&folder).expect("archive folder");
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        for asset in ["bundle/Info.plist", "icons/Lumeter.icns"] {
            let source = assets.join(asset);
            let name = source.file_name().expect("asset name").to_owned();
            fs::copy(source, folder.join(name)).expect("copy asset");
        }
        let binary = folder.join("lumeter");
        fs::write(&binary, format!("#!/bin/sh\necho 'lumeter {version}'\n")).expect("binary");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("mode");

        let archive = self.release().join(format!("{ARCHIVE}.tar.xz"));
        let packed = Command::new("tar")
            .arg("-cJf")
            .arg(&archive)
            .arg("-C")
            .arg(&stage)
            .arg(ARCHIVE)
            .status()
            .expect("run tar");
        assert!(packed.success());
        let digest = Command::new("shasum")
            .args(["-a", "256", "-b", &format!("{ARCHIVE}.tar.xz")])
            .current_dir(self.release())
            .output()
            .expect("run shasum");
        let mut line = digest.stdout;
        line.push(b'\n');
        fs::write(self.checksum(), line).expect("checksum");
    }

    fn checksum(&self) -> PathBuf {
        self.release().join(format!("{ARCHIVE}.tar.xz.sha256"))
    }

    fn install(&self) -> Output {
        Command::new("sh")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh"))
            .env("HOME", self.home())
            .env(
                "LUMETER_RELEASE_URL",
                format!("file://{}", self.release().display()),
            )
            .output()
            .expect("run install.sh")
    }
}

fn build_waiting_program(path: &Path) {
    let source = path.with_extension("c");
    fs::write(
        &source,
        "int pause(void); int main(void) { return pause(); }",
    )
    .expect("source");
    fs::remove_file(path).expect("remove the old binary");
    let built = Command::new("cc")
        .arg(&source)
        .arg("-o")
        .arg(path)
        .status()
        .expect("run cc");
    assert!(built.success());
}

fn printed_version(binary: &Path) -> String {
    let output = Command::new(binary)
        .arg("--version")
        .output()
        .expect("run installed binary");
    String::from_utf8(output.stdout)
        .expect("utf-8")
        .trim()
        .to_string()
}

fn plist_value(app: &Path, key: &str) -> String {
    let output = Command::new("plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"))
        .output()
        .expect("run plutil");
    String::from_utf8(output.stdout)
        .expect("utf-8")
        .trim()
        .to_string()
}

#[test]
fn installs_the_binary_and_the_app() {
    let machine = Machine::new();
    machine.publish("1.4.2");

    let output = machine.install();

    assert!(output.status.success(), "{output:?}");
    assert_eq!(printed_version(&machine.binary()), "lumeter 1.4.2");
    let app = machine.app();
    assert_eq!(
        printed_version(&app.join("Contents/MacOS/lumeter")),
        "lumeter 1.4.2"
    );
    assert_eq!(plist_value(&app, "CFBundleShortVersionString"), "1.4.2");
    assert_eq!(plist_value(&app, "CFBundleVersion"), "1.4.2");
    assert_eq!(plist_value(&app, "LSUIElement"), "true");
    assert!(app.join("Contents/Resources/Lumeter.icns").is_file());
}

#[test]
fn a_download_that_does_not_match_its_checksum_installs_nothing() {
    let machine = Machine::new();
    machine.publish("1.4.2");
    let wrong = format!("{} *{ARCHIVE}.tar.xz\n", "0".repeat(64));
    fs::write(machine.checksum(), wrong).expect("checksum");

    let output = machine.install();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("checksum"));
    assert!(!machine.binary().exists());
    assert!(!machine.app().exists());
}

#[test]
fn a_second_install_replaces_the_app_and_leaves_no_old_file_behind() {
    let machine = Machine::new();
    machine.publish("1.4.2");
    assert!(machine.install().status.success());
    let old_file = machine.app().join("Contents/Resources/old.txt");
    fs::write(&old_file, "old").expect("old file");
    let running = fs::File::open(machine.binary()).expect("old binary");
    let old_inode = running.metadata().expect("metadata").ino();

    machine.publish("1.5.0");
    let output = machine.install();

    assert!(output.status.success(), "{output:?}");
    assert_eq!(printed_version(&machine.binary()), "lumeter 1.5.0");
    assert_eq!(
        plist_value(&machine.app(), "CFBundleShortVersionString"),
        "1.5.0"
    );
    assert!(!old_file.exists());
    let new_inode = fs::metadata(machine.binary()).expect("metadata").ino();
    assert_ne!(old_inode, new_inode);
}

#[test]
fn both_installed_binaries_are_seen_as_the_curl_script_channel() {
    let machine = Machine::new();
    machine.publish("1.4.2");
    assert!(machine.install().status.success());

    for binary in [
        machine.binary(),
        machine.app().join("Contents/MacOS/lumeter"),
    ] {
        assert!(binary.is_file());
        assert_eq!(
            InstallChannel::detect(&binary, &machine.home(), None),
            InstallChannel::CurlScript
        );
    }
}

#[test]
fn an_upgrade_waits_until_the_running_lumeter_is_quit() {
    let machine = Machine::new();
    machine.publish("1.4.2");
    assert!(machine.install().status.success());
    let app_binary = machine.app().join("Contents/MacOS/lumeter");
    build_waiting_program(&app_binary);
    let mut running = Command::new(&app_binary)
        .arg0("lumeter")
        .spawn()
        .expect("start the app");

    machine.publish("1.5.0");
    let refused = machine.install();
    let quit = Command::new("kill")
        .arg(running.id().to_string())
        .status()
        .expect("quit the app");
    running.wait().expect("the app ended");
    let version_while_running = printed_version(&machine.binary());
    let accepted = machine.install();

    assert!(quit.success());
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Quit it from the menu bar"));
    assert_eq!(version_while_running, "lumeter 1.4.2");
    assert!(accepted.status.success(), "{accepted:?}");
    assert_eq!(printed_version(&machine.binary()), "lumeter 1.5.0");
}
