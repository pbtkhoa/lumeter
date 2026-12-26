#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

pub mod answer;
pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod filler;
mod generate;
pub mod lines;
pub mod shape;
pub mod time;
pub mod writer;

pub use generate::{ANSWER_FILE, Config, DEFAULT_SEED, generate};

use std::path::{Path, PathBuf};

#[must_use]
pub fn data_folders(home: &Path) -> Vec<PathBuf> {
    let never_protected = |_: &Path| false;
    lumeter::source::folders::Launch {
        home,
        use_environment: false,
        known: &[],
        is_protected: &never_protected,
    }
    .discover(&mut lumeter::settings::Settings::default())
    .read()
}
