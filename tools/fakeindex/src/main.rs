use std::path::PathBuf;
use std::process::exit;
use std::time::Instant;

use fakeindex::{DEFAULT_SEED, build, describe};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let scale: u32 = value("--scale").and_then(|s| s.parse().ok()).unwrap_or(1);
    let seed: u64 = value("--seed")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_SEED);
    let out = value("--out").map_or_else(
        || PathBuf::from(format!("target/fakeindex/{scale}x")),
        PathBuf::from,
    );

    let started = Instant::now();
    let built = match build(&out, scale, seed) {
        Ok(built) => built,
        Err(err) => {
            eprintln!("fakeindex: {err:#}");
            exit(1);
        }
    };
    println!(
        "{scale}x index at {} in {:.1} s, {} Live Sessions",
        built.db_path.display(),
        started.elapsed().as_secs_f64(),
        built.live_sessions
    );
    match describe(&built.db_path) {
        Ok(shape) => println!("{shape}"),
        Err(err) => {
            eprintln!("fakeindex: {err:#}");
            exit(1);
        }
    }
}
