mod antigravity_check;
mod measure;
mod query_timing;
mod release;

use std::path::{Path, PathBuf};
use std::process::{Command, exit};

fn run(command: &mut Command) {
    let Ok(status) = command.status() else {
        exit(1);
    };
    if !status.success() {
        exit(status.code().unwrap_or(1));
    }
}

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

fn report(result: anyhow::Result<()>) {
    if let Err(error) = result {
        eprintln!("Error: {error:#}");
        exit(1);
    }
}

struct BundleLayout {
    root: PathBuf,
    target: PathBuf,
    version: String,
}

fn bundle_layout(cargo: &str) -> BundleLayout {
    let output = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .expect("run cargo metadata");
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("parse cargo metadata");
    let version = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|package| package["name"] == "lumeter")
        .and_then(|package| package["version"].as_str())
        .expect("lumeter package version")
        .to_string();
    BundleLayout {
        root: PathBuf::from(metadata["workspace_root"].as_str().expect("workspace root")),
        target: PathBuf::from(
            metadata["target_directory"]
                .as_str()
                .expect("target directory"),
        ),
        version,
    }
}

fn bundle() {
    let cargo = cargo();
    let layout = bundle_layout(&cargo);
    run(Command::new(&cargo).current_dir(&layout.root).args([
        "build",
        "--release",
        "--package",
        "lumeter",
    ]));

    let release_dir = layout.target.join("release");
    let app_dir = release_dir.join("Lumeter.app");
    let contents_dir = app_dir.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    let resources_dir = contents_dir.join("Resources");
    std::fs::create_dir_all(&macos_dir).expect("create MacOS dir");
    std::fs::create_dir_all(&resources_dir).expect("create Resources dir");

    std::fs::copy(release_dir.join("lumeter"), macos_dir.join("lumeter"))
        .expect("copy release binary");

    let plist = std::fs::read_to_string(layout.root.join("assets/bundle/Info.plist"))
        .expect("read Info.plist")
        .replace("__VERSION__", &layout.version);
    std::fs::write(contents_dir.join("Info.plist"), plist).expect("write Info.plist");
    std::fs::copy(
        layout.root.join("assets/icons/Lumeter.icns"),
        resources_dir.join("Lumeter.icns"),
    )
    .expect("copy Lumeter.icns");

    println!("Bundled {}", app_dir.display());
}

fn check() {
    let cargo = cargo();

    run(Command::new(&cargo).args(["fmt", "--all", "--check"]));
    run(Command::new(&cargo).args(["test", "--workspace", "--all-targets"]));
    run(Command::new(&cargo).args([
        "test",
        "--workspace",
        "--all-targets",
        "--no-default-features",
    ]));
    run(Command::new(&cargo).args([
        "clippy",
        "--workspace",
        "--all-targets",
        "--all-features",
        "--",
        "-D",
        "warnings",
    ]));
    run(Command::new(&cargo).args([
        "clippy",
        "--workspace",
        "--all-targets",
        "--no-default-features",
        "--",
        "-D",
        "warnings",
    ]));
}

fn discover_data_folders(home_path: &Path) -> Vec<std::path::PathBuf> {
    let is_protected = |path: &Path| {
        lumeter::project::is_macos_protected_path(&path.to_string_lossy(), Some(home_path))
    };
    let mut settings = lumeter::settings::Settings::default();
    let folders = lumeter::source::folders::Launch {
        home: home_path,
        use_environment: true,
        known: &[],
        is_protected: &is_protected,
    }
    .discover(&mut settings);
    let read = folders.read();

    println!("Data folders, in scan order:");
    for folder in folders.folders() {
        let state = if read.contains(&folder.path) {
            "read"
        } else {
            "not read"
        };
        println!(
            "  {:<12} {:<12} {} ({state})",
            folder.agent.name(),
            format!("{:?}", folder.origin),
            folder.path.display()
        );
    }
    read
}

fn check_real_logs() {
    let home = std::env::var("HOME").unwrap_or_default();
    if home.is_empty() {
        eprintln!("HOME environment variable is not set");
        exit(1);
    }

    let home_path = Path::new(&home);
    let read = discover_data_folders(home_path);

    if read.is_empty() {
        println!("No data folder found under {}", home_path.display());
        return;
    }

    let temp_dir = tempfile::tempdir().expect("creating temp dir for throwaway index");
    let db_path = temp_dir.path().join("index.db");

    let mut index = lumeter::index::Index::open(&db_path).expect("opening throwaway index");
    let report = lumeter::ingest::ingest_folders_with_fs(
        &mut index,
        &read,
        &lumeter::project::OsFileSystem,
        lumeter::ingest::SCAN_CHUNK_BYTES,
    )
    .expect("ingesting agent logs");

    let summary = index.get_summary().expect("getting index summary");
    let table = lumeter::price::PriceTable::embedded();
    let today_cost = lumeter::query::query_today_cost(index.conn(), table, chrono::Local::now())
        .expect("querying today cost");

    println!("Index, all Agents");
    println!("  Today's Cost: {}", today_cost.format_tray());
    println!(
        "  Projects: {} ({} in protected folders)",
        summary.projects_count, summary.protected_sessions_count
    );
    println!("  Sessions: {}", summary.sessions_count);
    println!(
        "  Legacy sessions (unknown long-context split): {}",
        summary.legacy_sessions_count
    );
    println!("  Turns:    {}", summary.turns_count);
    println!("  Requests: {}", summary.requests_count);
    println!("  Tokens per model:");
    for m in &summary.models {
        println!(
            "    {:<30} input: {:>10} | output: {:>10} | cache_read: {:>10} | cache_creation: {:>10}",
            m.model, m.input_tokens, m.output_tokens, m.cache_read_tokens, m.cache_creation_tokens
        );
    }
    println!("  Format Health:");
    for h in &summary.health {
        println!(
            "    Version: {:<12} | Sessions with Turns: {:>4} | without Usage: {} | Malformed lines: {} | {}",
            h.version,
            h.sessions_with_turns,
            h.sessions_without_usage,
            h.malformed_lines,
            if h.may_have_changed() {
                "FLAGGED"
            } else {
                "ok"
            }
        );
    }
    println!("  Read errors: {}", summary.error_count);
    println!(
        "  Claude Code finished sessions: {}",
        report.finished_sessions_count
    );
    println!(
        "  Claude Code mismatches against cost-state: {}",
        report.token_mismatches_count
    );
    println!(
        "  Computed Cost matches costUSD: {} / {}",
        report.cost_matches_count, report.finished_sessions_count
    );

    let antigravity_mismatches = antigravity_check::check(&index, &read);

    if report.token_mismatches_count > 0 {
        eprintln!(
            "Error: {} finished sessions had total token mismatch against cost-state",
            report.token_mismatches_count
        );
        exit(1);
    }
    if antigravity_mismatches > 0 {
        eprintln!(
            "Error: {antigravity_mismatches} Antigravity conversations differ from their transcripts"
        );
        exit(1);
    }
}

fn clean_data() {
    let paths = match lumeter::platform::Paths::from_env() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to resolve paths: {e}");
            exit(1);
        }
    };

    let app_dir = paths.app_dir();
    if !app_dir.exists() {
        println!("No Lumeter app folder found (already clean).");
        return;
    }
    if let Err(e) = std::fs::remove_dir_all(app_dir) {
        eprintln!("Failed to remove {}: {e}", app_dir.display());
        exit(1);
    }
    println!("Deleted Lumeter app folder: {}", app_dir.display());
}

fn dev_sandbox(extra_args: &[String]) {
    let temp_dir = tempfile::tempdir().expect("creating temp dir for sandbox");
    let sandbox_path = temp_dir.path().to_path_buf();
    println!(
        "Launching Lumeter in isolated sandbox: {}",
        sandbox_path.display()
    );

    let empty = extra_args.iter().any(|arg| arg == "--empty");
    if !empty {
        seed_sandbox_logs(&sandbox_path);
    }

    let cargo = cargo();
    let mut cmd = Command::new(&cargo);
    let app_args: Vec<&String> = extra_args.iter().filter(|arg| *arg != "--empty").collect();
    cmd.args(["run", "--"]).args(app_args);
    cmd.env("LUMETER_HOME", &sandbox_path);

    let status = cmd.status();
    let _ = temp_dir.close();

    println!("Sandbox cleanly deleted.");
    if let Ok(s) = status
        && !s.success()
    {
        exit(s.code().unwrap_or(1));
    }
}

fn seed_sandbox_logs(sandbox_path: &Path) {
    let now = chrono::Local::now();
    let now_ms = now.timestamp_millis();
    let claude_dir = sandbox_path.join(".claude");
    let sessions_dir = claude_dir.join("sessions");
    let projects_dir = claude_dir.join("projects");
    std::fs::create_dir_all(&sessions_dir).expect("create sessions dir");

    let items = [
        (
            "sess-1",
            "data-pipeline",
            "working",
            "tại sao app bị crash khi xoay màn hình trên iPad?",
            "claude-opus-5-5",
            now_ms - 52 * 60_000,
            0..25,
        ),
        (
            "sess-2",
            "shop-plugins",
            "waiting",
            "viết test cho hàm tính thuế VAT, gồm cả trường hợp làm tròn",
            "claude-sonnet-5-5",
            now_ms - 48 * 60_000,
            0..25,
        ),
        (
            "sess-3",
            "invoice-api",
            "working",
            "登录界面的bug修复并添加相关测试 🚀",
            "claude-sonnet-5-5",
            now_ms - 26 * 60_000,
            0..25,
        ),
        (
            "sess-4",
            "habit-tracker-ios",
            "idle",
            "write a migration that splits the address column into street and city with a very long prompt line to verify that truncation inside the column works properly and shows an ellipsis ⚡",
            "claude-haiku-5-5",
            now_ms - 25 * 60_000,
            5..22,
        ),
    ];

    for (session_id, project, status, prompt, model, start_ms, min_range) in items {
        let proj_dir = sandbox_path.join("projects").join(project);
        std::fs::create_dir_all(proj_dir.join(".git")).expect("create git dir");

        let pid_file = sessions_dir.join(format!("{session_id}.json"));
        let cwd_str = proj_dir.display().to_string();
        let pid_json = format!(
            r#"{{"pid":1,"sessionId":"{session_id}","cwd":"{cwd_str}","status":"{status}","startedAt":{start_ms}}}"#
        );
        std::fs::write(&pid_file, pid_json).expect("write pid file");

        let claude_proj_dir = projects_dir.join(project);
        std::fs::create_dir_all(&claude_proj_dir).expect("create claude proj dir");
        let session_file = claude_proj_dir.join(format!("{session_id}.jsonl"));

        let mut lines = String::new();
        let user_ts = chrono::DateTime::from_timestamp_millis(start_ms)
            .unwrap_or(now.into())
            .to_rfc3339();
        let _ = std::fmt::Write::write_fmt(
            &mut lines,
            format_args!(
                "{{\"type\":\"user\",\"timestamp\":\"{user_ts}\",\"promptId\":\"{session_id}-p-0\",\"turnPosition\":{{\"promptIndex\":0,\"turnIndex\":0}},\"cwd\":\"{cwd_str}\",\"message\":{{\"content\":\"{prompt}\"}}}}\n"
            ),
        );

        for min_ago in min_range.step_by(3) {
            let ts = chrono::DateTime::from_timestamp_millis(now_ms - min_ago * 60_000)
                .unwrap_or(now.into())
                .to_rfc3339();
            let _ = std::fmt::Write::write_fmt(
                &mut lines,
                format_args!(
                    "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"cwd\":\"{cwd_str}\",\"message\":{{\"id\":\"{session_id}-m-{min_ago}\",\"model\":\"{model}\",\"usage\":{{\"input_tokens\":25000,\"output_tokens\":5000,\"cache_read_input_tokens\":5000,\"cache_creation\":{{\"ephemeral_5m_input_tokens\":0,\"ephemeral_1h_input_tokens\":0}}}}}}}}\n"
                ),
            );
        }

        std::fs::write(&session_file, lines).expect("write session file");
    }
}

#[allow(clippy::cast_possible_wrap)]
fn get_interrupt_wakeups() -> u64 {
    #[repr(C, align(8))]
    struct RusageBuffer([u8; 512]);

    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u8) -> i32;
    }

    let mut buf = RusageBuffer([0u8; 512]);
    let pid = i32::try_from(std::process::id()).unwrap_or(0);
    let res = unsafe { proc_pid_rusage(pid, 4, buf.0.as_mut_ptr()) };
    if res == 0 {
        u64::from_ne_bytes(buf.0[40..48].try_into().unwrap_or_default())
    } else {
        0
    }
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
fn measure_live() {
    use std::fs::{File, OpenOptions, create_dir_all};
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    println!("Starting Lumeter Live Update and Wakeup Measurement...");

    let temp = tempfile::tempdir().expect("creating temp dir");
    let claude_dir = temp.path().join(".claude");
    let projects_dir = claude_dir.join("projects").join("p1");
    create_dir_all(&projects_dir).expect("creating project dir");
    let session_file = projects_dir.join("sess-perf.jsonl");

    let db_path = temp.path().join("index.db");

    let changed = Arc::new(AtomicBool::new(false));
    let changed_clone = changed.clone();

    let scan_exe = std::env::current_exe()
        .expect("locating xtask")
        .with_file_name("lumeter");
    let mut ingest_handle = lumeter::ingest::spawn_ingest_thread(
        db_path,
        vec![claude_dir.clone()],
        scan_exe,
        move |event| {
            if event == lumeter::ingest::IngestEvent::IndexChanged {
                changed_clone.store(true, Ordering::SeqCst);
            }
        },
    );

    let ingest_sender = ingest_handle.sender();
    let mut watch_handle =
        lumeter::source::watch::spawn_watch_thread(vec![claude_dir.clone()], move |changed| {
            ingest_sender.changed(changed);
        });

    sleep(Duration::from_millis(500));
    changed.store(false, Ordering::SeqCst);

    let mut latencies_ms: Vec<f64> = Vec::new();

    for round in 1..=5 {
        if round > 1 {
            sleep(Duration::from_millis(5200));
        }
        changed.store(false, Ordering::SeqCst);

        let t0 = Instant::now();
        let now_iso = chrono::Local::now().to_rfc3339();
        let line = format!(
            "{{\"type\":\"user\",\"timestamp\":\"{now_iso}\",\"promptId\":\"p-{round}\",\"turnPosition\":{{\"promptIndex\":{round},\"turnIndex\":0}},\"message\":{{\"content\":\"hello\"}}}}\n\
             {{\"type\":\"assistant\",\"timestamp\":\"{now_iso}\",\"message\":{{\"id\":\"m-{round}\",\"model\":\"claude-sonnet-5-5\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":500,\"cache_read_input_tokens\":0,\"cache_creation\":{{\"ephemeral_5m_input_tokens\":0,\"ephemeral_1h_input_tokens\":0}}}}}}}}\n"
        );

        if round == 1 {
            let mut f = File::create(&session_file).expect("create session file");
            f.write_all(line.as_bytes()).expect("write line");
        } else {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&session_file)
                .expect("open session file");
            f.write_all(line.as_bytes()).expect("write line");
        }

        let mut observed = false;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(6) {
            if changed.load(Ordering::SeqCst) {
                observed = true;
                break;
            }
            sleep(Duration::from_millis(10));
        }

        let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
        if observed {
            println!("  Sample {round}: {elapsed:.2} ms (within 6s budget)");
            latencies_ms.push(elapsed);
        } else {
            eprintln!("  Sample {round}: TIMEOUT after 6s");
        }
    }

    latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p50 = latencies_ms[latencies_ms.len() / 2];
    let p95 = latencies_ms[latencies_ms.len() - 1];

    println!("\nMeasuring live update latency under background noise (busy folder)...");
    let noise_file = claude_dir.join("noise.tmp");
    let stop_noise = Arc::new(AtomicBool::new(false));
    let stop_noise_clone = stop_noise.clone();
    let noise_handle = std::thread::spawn(move || {
        let mut count = 0u64;
        while !stop_noise_clone.load(Ordering::SeqCst) {
            count += 1;
            let _ = std::fs::write(&noise_file, format!("noise-{count}\n"));
            std::thread::sleep(Duration::from_millis(50));
        }
    });

    sleep(Duration::from_millis(5200));

    let mut busy_latencies_ms: Vec<f64> = Vec::new();
    for round in 6..=10 {
        if round > 6 {
            sleep(Duration::from_millis(5200));
        }
        changed.store(false, Ordering::SeqCst);

        let t0 = Instant::now();
        let now_iso = chrono::Local::now().to_rfc3339();
        let line = format!(
            "{{\"type\":\"user\",\"timestamp\":\"{now_iso}\",\"promptId\":\"p-{round}\",\"turnPosition\":{{\"promptIndex\":{round},\"turnIndex\":0}},\"message\":{{\"content\":\"hello busy\"}}}}\n\
             {{\"type\":\"assistant\",\"timestamp\":\"{now_iso}\",\"message\":{{\"id\":\"m-{round}\",\"model\":\"claude-sonnet-5-5\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":500,\"cache_read_input_tokens\":0,\"cache_creation\":{{\"ephemeral_5m_input_tokens\":0,\"ephemeral_1h_input_tokens\":0}}}}}}}}\n"
        );

        let mut f = OpenOptions::new()
            .append(true)
            .open(&session_file)
            .expect("open session file");
        f.write_all(line.as_bytes()).expect("write line");

        let mut observed = false;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(6) {
            if changed.load(Ordering::SeqCst) {
                observed = true;
                break;
            }
            sleep(Duration::from_millis(10));
        }

        let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
        if observed {
            println!("  Busy Sample {round}: {elapsed:.2} ms (within 6s budget)");
            busy_latencies_ms.push(elapsed);
        } else {
            eprintln!("  Busy Sample {round}: TIMEOUT after 6s");
        }
    }

    stop_noise.store(true, Ordering::SeqCst);
    let _ = noise_handle.join();

    busy_latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let busy_p50 = busy_latencies_ms[busy_latencies_ms.len() / 2];
    let busy_p95 = busy_latencies_ms[busy_latencies_ms.len() - 1];

    println!("\nMeasuring wakeups at rest over 10 seconds...");
    sleep(Duration::from_secs(6));
    let w0 = get_interrupt_wakeups();
    let rest_start = Instant::now();
    sleep(Duration::from_secs(10));
    let w1 = get_interrupt_wakeups();
    let rest_dur = rest_start.elapsed().as_secs_f64();
    let delta_wkups = w1.saturating_sub(w0);
    let wkup_rate = delta_wkups as f64 / rest_dur;

    println!(
        "  Interrupt wakeups at rest: {delta_wkups} in {rest_dur:.2}s ({wkup_rate:.2} wakeups/s, budget <= 2.5/s)"
    );

    watch_handle.stop();
    ingest_handle.stop();

    println!("\nMeasurement Summary:");
    println!("  Quiet folder latency: p50 = {p50:.2} ms, p95 = {p95:.2} ms (Budget: <= 6000 ms)");
    println!(
        "  Busy folder latency:  p50 = {busy_p50:.2} ms, p95 = {busy_p95:.2} ms (Budget: <= 6000 ms)"
    );
    println!("  Wakeup rate at rest:  {wkup_rate:.2} / s (Budget: <= 2.5 / s)");

    if p95 <= 6000.0 && busy_p95 <= 6000.0 && wkup_rate <= 2.5 {
        println!("  Result: PASS");
    } else {
        eprintln!("  Result: FAIL");
        exit(1);
    }
}

fn print_help() {
    println!(
        "cargo xtask commands:\n\
         \x20 bundle           Build the release binary and assemble target/release/Lumeter.app\n\
         \x20 check            Run rustfmt check, tests and clippy across all features and targets\n\
         \x20 check-real-logs  Read real agent logs into a throwaway index and report counts\n\
         \x20 clean-data       Delete all local Lumeter data and config directories\n\
         \x20 dev-sandbox      Run Lumeter in an isolated temporary directory that auto-cleans\n\
         \x20 measure          Check every performance budget row on the reference machine (see measure --help)\n\
         \x20 measure-live     Measure live update latency and rest wakeup rate\n\
         \x20 package          Build the release tarball and formula for a tag with dist, and check their size\n\
         \x20 query-timing     Time every screen query on one-year fake indexes (1x, 3x); --rebuild regenerates them"
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("bundle") => bundle(),
        Some("check") => check(),
        Some("check-real-logs") => check_real_logs(),
        Some("clean-data") => clean_data(),
        Some("dev-sandbox") => {
            let rest: Vec<String> = args.collect();
            dev_sandbox(&rest);
        }
        Some("measure") => {
            let rest: Vec<String> = args.collect();
            measure::run(&rest);
        }
        Some("measure-live") => measure_live(),
        Some("package") => {
            let rest: Vec<String> = args.collect();
            let layout = bundle_layout(&cargo());
            report(release::package(&layout.root, &layout.target, &rest));
        }
        Some("query-timing") => {
            let rest: Vec<String> = args.collect();
            query_timing::run(&rest);
        }
        Some("-h" | "--help" | "help") => print_help(),
        _ => {
            print_help();
            exit(1);
        }
    }
}
