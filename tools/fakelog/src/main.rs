#![allow(clippy::cast_precision_loss)]

use std::path::PathBuf;
use std::process::exit;
use std::time::Instant;

use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use fakelog::shape::{MIB, parse_size};
use fakelog::{Config, DEFAULT_SEED, generate};

const USAGE: &str =
    "Usage: fakelog [--size ci|reference|<MiB>] [--seed N] [--end RFC3339] [--out DIR]";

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
    let size = value("--size").unwrap_or_else(|| "ci".to_string());
    let Some(target_bytes) = parse_size(&size) else {
        eprintln!("fakelog: unknown size {size}\n{USAGE}");
        exit(2);
    };
    let seed = value("--seed")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_SEED);
    let end = match value("--end") {
        Some(text) => match DateTime::parse_from_rfc3339(&text) {
            Ok(end) => end.with_timezone(&Utc),
            Err(err) => {
                eprintln!("fakelog: --end {text}: {err}\n{USAGE}");
                exit(2);
            }
        },
        None => Utc::now()
            .duration_trunc(TimeDelta::hours(1))
            .unwrap_or_else(|_| Utc::now()),
    };
    let out = value("--out").map_or_else(
        || PathBuf::from(format!("target/fakelog/{size}")),
        PathBuf::from,
    );

    let started = Instant::now();
    let config = Config {
        out: out.clone(),
        target_bytes,
        seed,
        end_ms: end.timestamp_millis(),
    };
    let answer = match generate(&config) {
        Ok(answer) => answer,
        Err(err) => {
            eprintln!("fakelog: {err:#}");
            exit(1);
        }
    };
    let bytes = answer.bytes;
    let mib = |bytes: u64| bytes as f64 / MIB as f64;
    println!(
        "Fake HOME at {} in {:.1} s, ending {}",
        out.display(),
        started.elapsed().as_secs_f64(),
        answer.end
    );
    println!(
        "  {:.1} MiB: Claude Code {:.1} (Subagent {:.0}%), Codex {:.2}, Antigravity {:.2}",
        mib(bytes.total()),
        mib(bytes.claude_main + bytes.claude_subagent),
        100.0 * bytes.claude_subagent as f64
            / (bytes.claude_main + bytes.claude_subagent).max(1) as f64,
        mib(bytes.codex),
        mib(bytes.antigravity)
    );
    for (agent, totals) in &answer.agents {
        println!(
            "  {agent}: {} Sessions, {} Turns, {} requests",
            totals.sessions, totals.turns, totals.requests
        );
    }
    println!("  Run Lumeter on it with LUMETER_HOME={}", out.display());
}
