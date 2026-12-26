use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PlatformError {
    #[error("home directory not found")]
    HomeNotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    home_dir: PathBuf,
    app_dir: PathBuf,
    claude_managed_dir: PathBuf,
    is_custom_home: bool,
}

const CLAUDE_MANAGED_DIR: &str = "Library/Application Support/ClaudeCode";

impl Paths {
    pub fn from_env() -> Result<Self, PlatformError> {
        Self::resolve(
            std::env::var_os("LUMETER_HOME").map(PathBuf::from),
            std::env::var_os("HOME").map(PathBuf::from),
        )
    }

    pub fn resolve(
        lumeter_home: Option<PathBuf>,
        home: Option<PathBuf>,
    ) -> Result<Self, PlatformError> {
        if let Some(lumeter_home) = lumeter_home {
            return Ok(Self {
                home_dir: lumeter_home.clone(),
                claude_managed_dir: lumeter_home.join(CLAUDE_MANAGED_DIR),
                app_dir: lumeter_home,
                is_custom_home: true,
            });
        }

        let home_dir = home.ok_or(PlatformError::HomeNotFound)?;
        Ok(Self {
            app_dir: home_dir
                .join("Library")
                .join("Application Support")
                .join("Lumeter"),
            home_dir,
            claude_managed_dir: Path::new("/").join(CLAUDE_MANAGED_DIR),
            is_custom_home: false,
        })
    }

    #[must_use]
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    #[must_use]
    pub fn app_dir(&self) -> &Path {
        &self.app_dir
    }

    #[must_use]
    pub fn claude_managed_dir(&self) -> &Path {
        &self.claude_managed_dir
    }

    #[must_use]
    pub const fn is_custom_home(&self) -> bool {
        self.is_custom_home
    }
}

pub fn lower_scan_priority() {
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

pub fn lower_reread_priority() {
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0);
    }
}

pub fn open_in_system(target: &std::ffi::OsStr) {
    run_open(&[target]);
}

pub fn reveal_in_system(file: &Path) {
    run_open(&["-R".as_ref(), file.as_os_str()]);
}

fn run_open(args: &[&std::ffi::OsStr]) {
    let Ok(mut child) = std::process::Command::new("open")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return;
    };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}
