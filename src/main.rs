use std::path::Path;
use std::process::ExitCode;

use anyhow::Result;
use lumeter::crash::{self, AfterCrash};
use lumeter::install::InstallChannel;
use lumeter::instance::{self, Claim, Instance};
use lumeter::login::{LOGIN_ARGUMENT, LoginEntry};
use lumeter::platform::Paths;
use lumeter::uninstall::{QUIT_WAIT, Uninstall};

fn print_version() {
    println!("lumeter {}", env!("CARGO_PKG_VERSION"));
}

fn print_help() {
    println!(
        "lumeter {}\n\
        Native, read-only monitor for coding agents on macOS\n\n\
        Usage: lumeter [OPTIONS] [COMMAND]\n\n\
        Commands:\n  \
          uninstall  Remove Lumeter, its login item and its OTEL lines\n\n\
        Options:\n  \
          -h, --help     Print help\n  \
          -V, --version  Print version",
        env!("CARGO_PKG_VERSION")
    );
}

fn exit_code(result: &Result<()>) -> ExitCode {
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_app(at_login: bool) -> ExitCode {
    let Ok(paths) = Paths::from_env() else {
        return ExitCode::FAILURE;
    };
    let app_dir = paths.app_dir().to_path_buf();
    if std::fs::create_dir_all(&app_dir).is_err() {
        return ExitCode::FAILURE;
    }
    crash::install_crash_hook(app_dir.clone());
    let result = match instance::claim(&app_dir) {
        Ok(Claim::Running) => {
            if !at_login {
                let _ = instance::show_running(&app_dir);
            }
            return ExitCode::SUCCESS;
        }
        Ok(Claim::First(instance)) => launch(&paths, instance, at_login),
        Err(error) => Err(error.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => match crash::record_startup_error(&app_dir, &error) {
            AfterCrash::Stop => ExitCode::SUCCESS,
            AfterCrash::Restart => ExitCode::FAILURE,
        },
    }
}

fn launch(paths: &Paths, instance: Instance, at_login: bool) -> Result<()> {
    let app_dir: &Path = paths.app_dir();
    let db_path = app_dir.join("index.db");

    let mut settings = lumeter::settings::SettingsFile::load(paths.app_dir());
    let login = LoginEntry::for_this_machine(paths);
    if let Some(entry) = &login {
        let _ = entry.sync(settings.settings().start_at_login);
    }
    let (known, corrupt_index, newer_index_version) =
        match lumeter::index::Index::read_at_launch(&db_path) {
            Ok(read) => (read.known_folders, read.recovered_bad_path, false),
            Err(err) if err.downcast_ref::<lumeter::index::IndexError>().is_some() => {
                (Vec::new(), None, true)
            }
            Err(err) => return Err(err),
        };
    let mut folders = lumeter::source::folders::FolderSet::default();
    if !newer_index_version {
        let _ = settings.update(|settings| {
            folders = lumeter::source::folders::Launch {
                home: paths.home_dir(),
                use_environment: !paths.is_custom_home(),
                known: &known,
                is_protected: &|path| {
                    lumeter::project::is_macos_protected_path(
                        &path.to_string_lossy(),
                        Some(paths.home_dir()),
                    )
                },
            }
            .discover(settings);
        });
    }

    #[cfg(feature = "gui")]
    {
        let index_status = if newer_index_version {
            lumeter::ui::sources::IndexStatus::NewerVersion
        } else if let Some(bad_path) = corrupt_index {
            lumeter::ui::sources::IndexStatus::Corrupt(bad_path)
        } else {
            lumeter::ui::sources::IndexStatus::Ok
        };
        lumeter::ui::run_tray_app(lumeter::ui::LaunchSetup {
            db_path,
            folders,
            initial_title: "Lumeter".to_string(),
            open_dashboard: !at_login,
            settings,
            home_dir: paths.home_dir().to_path_buf(),
            app_dir: app_dir.to_path_buf(),
            otel_paths: lumeter::otel::setup::OtelSetupPaths::from_paths(paths),
            login,
            instance,
            index_status,
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    #[cfg(not(feature = "gui"))]
    {
        let _ = (
            db_path,
            folders,
            settings,
            login,
            instance,
            at_login,
            corrupt_index,
            newer_index_version,
        );
    }
    Ok(())
}

fn run_uninstall() -> ExitCode {
    let paths = match Paths::from_env() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("lumeter uninstall: {error}");
            return ExitCode::FAILURE;
        }
    };
    let exe = match std::env::current_exe().and_then(std::fs::canonicalize) {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("lumeter uninstall: could not find the lumeter binary: {error}");
            return ExitCode::FAILURE;
        }
    };
    let uninstall = Uninstall {
        paths: &paths,
        exe: &exe,
        channel: InstallChannel::of_this_binary(paths.home_dir()),
        quit_wait: QUIT_WAIT,
    };
    match uninstall.run(&mut std::io::stdin().lock(), &mut std::io::stdout().lock()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("lumeter uninstall: {error}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("-V" | "--version") => {
            print_version();
            ExitCode::SUCCESS
        }
        Some("-h" | "--help") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some(lumeter::ingest::SCAN_COMMAND) => {
            crash::install_silent_hook();
            let rest: Vec<String> = args.collect();
            exit_code(&lumeter::ingest::child::run_scan_child(&rest))
        }
        Some(lumeter::ingest::REREAD_COMMAND) => {
            crash::install_silent_hook();
            let rest: Vec<String> = args.collect();
            exit_code(&lumeter::ingest::child::run_reread_child(&rest))
        }
        Some(lumeter::ingest::RESOLVE_COMMAND) => {
            crash::install_silent_hook();
            let rest: Vec<String> = args.collect();
            exit_code(&lumeter::ingest::child::run_resolve_child(&rest))
        }
        Some("uninstall") => run_uninstall(),
        Some(LOGIN_ARGUMENT) => run_app(true),
        Some(_) => {
            print_help();
            ExitCode::FAILURE
        }
        None => run_app(false),
    }
}
