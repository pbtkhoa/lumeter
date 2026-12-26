use std::path::Path;

use lumeter::install::InstallChannel;

#[test]
fn the_install_channel_comes_from_the_binary_path() {
    let home = Path::new("/Users/dev");
    let cases = [
        (
            "/opt/homebrew/Cellar/lumeter/0.1.0/bin/lumeter",
            InstallChannel::Homebrew,
        ),
        ("/Users/dev/.cargo/bin/lumeter", InstallChannel::Cargo),
        (
            "/Users/dev/Applications/Lumeter.app/Contents/MacOS/lumeter",
            InstallChannel::CurlScript,
        ),
        ("/Users/dev/.local/bin/lumeter", InstallChannel::CurlScript),
        ("/opt/lumeter-0.1.0/lumeter", InstallChannel::Tarball),
    ];
    for (path, channel) in cases {
        assert_eq!(
            InstallChannel::detect(Path::new(path), home, None),
            channel,
            "{path}"
        );
    }
    assert_eq!(
        InstallChannel::detect(
            Path::new("/opt/cargo/bin/lumeter"),
            home,
            Some(Path::new("/opt/cargo"))
        ),
        InstallChannel::Cargo
    );
}
