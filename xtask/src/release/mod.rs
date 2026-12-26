mod formula;

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::measure::{ceiling, megabytes};

const TARGET: &str = "aarch64-apple-darwin";

pub fn package(root: &Path, target_dir: &Path, args: &[String]) -> Result<()> {
    let [tag] = args else {
        bail!("usage: cargo xtask package TAG");
    };
    let status = Command::new("dist")
        .current_dir(root)
        .args(["build", "--artifacts=all"])
        .arg(format!("--tag={tag}"))
        .arg(format!("--target={TARGET}"))
        .status()
        .context("running dist (install cargo-dist first)")?;
    if !status.success() {
        bail!("dist could not build {tag}");
    }

    let packages = target_dir.join("distrib");
    let formula = packages.join("lumeter.rb");
    let finished = formula::finish(&fs::read_to_string(&formula)?)?;
    fs::write(&formula, finished)?;

    check_size(
        "size_package",
        &packages.join(format!("lumeter-{TARGET}.tar.xz")),
    )?;
    check_size(
        "size_binary",
        &target_dir.join(TARGET).join("dist").join("lumeter"),
    )
}

fn check_size(budget_row: &str, file: &Path) -> Result<()> {
    let ceiling = ceiling(budget_row);
    let bytes = fs::metadata(file)
        .with_context(|| format!("reading {}", file.display()))?
        .len();
    let size = megabytes(bytes);
    println!("{}: {size:.2} MB of {:.0} MB", ceiling.state, ceiling.limit);
    if size > ceiling.limit {
        bail!("{} is over its ceiling", ceiling.state);
    }
    Ok(())
}
