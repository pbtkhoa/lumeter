use std::path::PathBuf;
use std::process::exit;
use std::thread::sleep;
use std::time::{Duration, Instant};

use replay::{DEFAULT_SEED, Options, Replay, describe, post_batch};

const USAGE: &str = "Usage: replay --home DIR [--otel] [--minutes N] [--tick-seconds N] [--seed N]";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return;
    }
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let Some(home) = value("--home").map(PathBuf::from) else {
        eprintln!("replay: --home is required\n{USAGE}");
        exit(2);
    };
    let options = Options {
        home,
        seed: value("--seed")
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_SEED),
        tick_seconds: value("--tick-seconds")
            .and_then(|s| s.parse().ok())
            .unwrap_or(5),
        otel: args.iter().any(|a| a == "--otel"),
    };
    let minutes: Option<u64> = value("--minutes").and_then(|s| s.parse().ok());

    let mut replay = match Replay::start(&options, now_ms()) {
        Ok(replay) => replay,
        Err(err) => {
            eprintln!("replay: {err:#}");
            exit(1);
        }
    };
    println!(
        "Replaying into {} as pid {}, a tick every {} s{}{}",
        replay.home().display(),
        std::process::id(),
        options.tick_seconds,
        if options.otel { ", with OTEL" } else { "" },
        minutes.map_or_else(
            || ", until Ctrl-C".to_string(),
            |m| format!(", for {m} min")
        )
    );

    let started = Instant::now();
    let tick = Duration::from_secs(options.tick_seconds.max(1));
    let mut otel_failures = 0u64;
    while minutes.is_none_or(|m| started.elapsed() < Duration::from_secs(m * 60)) {
        sleep(tick);
        match replay.tick(now_ms()) {
            Ok(tick) => {
                if let Some(batch) = tick.otel_batch
                    && post_batch(&batch).is_err()
                {
                    otel_failures += 1;
                }
            }
            Err(err) => {
                eprintln!("replay: {err:#}");
                exit(1);
            }
        }
    }
    println!("{}", describe(replay.totals()));
    if options.otel {
        println!("  OTEL batches not accepted: {otel_failures}");
    }
    if let Err(err) = replay.stop() {
        eprintln!("replay: {err:#}");
        exit(1);
    }
}
