use std::process::Command;

#[test]
fn cli_version_flag() {
    let output = Command::new(env!("CARGO_BIN_EXE_lumeter"))
        .arg("--version")
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.starts_with("lumeter 0.1.0"));
}

#[test]
fn cli_help_flag_does_not_mention_lumeter_home() {
    let output = Command::new(env!("CARGO_BIN_EXE_lumeter"))
        .arg("--help")
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Usage: lumeter"));
    assert!(!stdout.contains("LUMETER_HOME"));
}

#[test]
fn cli_unknown_flag_fails() {
    let output = Command::new(env!("CARGO_BIN_EXE_lumeter"))
        .arg("--invalid-flag")
        .output()
        .unwrap();

    assert!(!output.status.success());
}
