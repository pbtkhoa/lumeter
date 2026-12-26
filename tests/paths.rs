use lumeter::platform::{Paths, PlatformError};
use std::path::PathBuf;

#[test]
fn the_app_folder_sits_in_application_support() {
    let home = PathBuf::from("/Users/dev");
    let paths = Paths::resolve(None, Some(home.clone())).unwrap();

    assert_eq!(paths.home_dir(), &home);
    assert_eq!(
        paths.app_dir(),
        &home.join("Library/Application Support/Lumeter")
    );
    assert!(!paths.is_custom_home());
}

#[test]
fn lumeter_home_replaces_home_and_holds_the_app_folder() {
    let custom_home = PathBuf::from("/tmp/custom_lumeter");
    let paths =
        Paths::resolve(Some(custom_home.clone()), Some(PathBuf::from("/Users/dev"))).unwrap();

    assert_eq!(paths.home_dir(), &custom_home);
    assert_eq!(paths.app_dir(), &custom_home);
    assert!(paths.is_custom_home());
}

#[test]
fn resolve_missing_home_returns_error() {
    let result = Paths::resolve(None, None);
    assert_eq!(result, Err(PlatformError::HomeNotFound));
}

#[test]
fn claude_managed_settings_folder_follows_lumeter_home() {
    let real = Paths::resolve(None, Some(PathBuf::from("/Users/dev"))).unwrap();
    assert_eq!(
        real.claude_managed_dir(),
        PathBuf::from("/Library/Application Support/ClaudeCode")
    );
    let custom = Paths::resolve(
        Some(PathBuf::from("/tmp/lh")),
        Some(PathBuf::from("/Users/dev")),
    )
    .unwrap();
    assert_eq!(
        custom.claude_managed_dir(),
        PathBuf::from("/tmp/lh/Library/Application Support/ClaudeCode")
    );
}
