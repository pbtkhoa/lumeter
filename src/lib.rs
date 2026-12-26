#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
compile_error!("Lumeter runs on macOS on Apple silicon only.");

pub mod crash;
pub mod index;
pub mod ingest;
pub mod install;
pub mod instance;
pub mod login;
pub mod model;
pub mod otel;
pub mod platform;
pub mod price;
pub mod project;
pub mod query;
pub mod quota;
pub mod settings;
pub mod source;
#[cfg(feature = "gui")]
pub mod ui;
pub mod uninstall;
