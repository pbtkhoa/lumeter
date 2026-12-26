use std::path::{Component, Path};

pub const SCRIPT_BINARY: &str = ".local/bin/lumeter";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallChannel {
    Homebrew,
    CurlScript,
    Cargo,
    Tarball,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    DeleteBinary,
    Command(&'static str),
    DeleteByHand,
}

impl InstallChannel {
    #[must_use]
    pub fn detect(exe: &Path, home: &Path, cargo_home: Option<&Path>) -> Self {
        let in_cellar = exe
            .components()
            .any(|part| part == Component::Normal("Cellar".as_ref()));
        let cargo_bin = cargo_home.map_or_else(|| home.join(".cargo/bin"), |dir| dir.join("bin"));
        if in_cellar {
            Self::Homebrew
        } else if exe.starts_with(&cargo_bin) {
            Self::Cargo
        } else if exe.starts_with(home.join("Applications/Lumeter.app"))
            || exe.starts_with(home.join(".local/bin"))
        {
            Self::CurlScript
        } else {
            Self::Tarball
        }
    }

    #[must_use]
    pub fn of_this_binary(home: &Path) -> Self {
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .unwrap_or_default();
        let cargo_home = std::env::var_os("CARGO_HOME").map(std::path::PathBuf::from);
        Self::detect(&exe, home, cargo_home.as_deref())
    }

    #[must_use]
    pub const fn removal(self) -> Removal {
        match self {
            Self::Homebrew => Removal::Command("brew uninstall lumeter"),
            Self::Cargo => Removal::Command("cargo uninstall lumeter"),
            Self::CurlScript => Removal::DeleteBinary,
            Self::Tarball => Removal::DeleteByHand,
        }
    }
}
