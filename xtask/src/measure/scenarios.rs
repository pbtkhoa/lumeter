use std::fs::OpenOptions;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::app::{App, megabytes};
use super::budget::{Sample, ceiling, p95, settled_median};
use super::home::{self, Tools};
use super::mac::{self, Point, Rect};

const POPOVER: &str = "Lumeter Popover";
const DASHBOARD: &str = "Lumeter";
const REST_SETTLE: Duration = Duration::from_secs(30);
const TIMED_ROUNDS: usize = 20;
const WRITE_SAMPLES: usize = 10;
const LEAK_ROUNDS: usize = 20;
const FAST_POLL: Duration = Duration::from_millis(5);
const DAYS_PER_MONTH: f64 = 30.44;

pub struct Outcome {
    pub rows: Vec<(&'static str, f64)>,
    pub detail: Value,
}

pub struct Bench<'a> {
    pub tools: &'a Tools,
    pub pristine: &'a Path,
    pub work: &'a Path,
    pub minutes: f64,
}

impl Bench<'_> {
    fn fresh(&self, name: &str) -> Result<PathBuf> {
        let home = self.work.join(name);
        home::clone(self.pristine, &home)?;
        Ok(home)
    }

    fn scanned(&self, run: usize) -> Result<PathBuf> {
        let source = self.work.join(format!("scanned-{run}"));
        if !source.join("index.db").is_file() {
            home::clone(self.pristine, &source)?;
            let app = App::launch_tray_only(&self.tools.lumeter, &source)?;
            app.wait_rest(Duration::ZERO)?;
            app.quit()?;
        }
        let home = self.work.join(format!("run-{run}"));
        home::clone(&source, &home)?;
        Ok(home)
    }

    fn replay(&self, home: &Path, minutes: f64, otel: bool) -> Result<Child> {
        let mut command = Command::new(&self.tools.replay);
        command
            .arg("--home")
            .arg(home)
            .args(["--minutes", &format!("{}", minutes.ceil() + 1.0)])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if otel {
            command.arg("--otel");
        }
        command.spawn().context("start replay")
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn stop(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

pub fn scan(bench: &Bench, run: usize) -> Result<Outcome> {
    let home = bench.fresh(&format!("scan-{run}"))?;
    let app = App::launch_tray_only(&bench.tools.lumeter, &home)?;
    let mut titles: Vec<(Duration, String)> = Vec::new();
    let watch = app.watch_scan(Duration::from_mins(15), |at| {
        if let Some(title) = app.tray_title()
            && titles.last().is_none_or(|(_, last)| *last != title)
        {
            titles.push((at, title));
        }
    })?;
    let scan_end = app.started + watch.done_after;
    sleep(Duration::from_secs(3));
    let final_title = app.tray_title().unwrap_or_default();
    let today_after = titles
        .iter()
        .find(|(_, title)| *title == final_title)
        .map_or(watch.done_after, |(at, _)| *at);
    let mut after: Vec<Sample> = Vec::new();
    while scan_end.elapsed() < Duration::from_secs(61) {
        after.push(Sample {
            at_seconds: scan_end.elapsed().as_secs_f64(),
            value: app.footprint_mb(),
        });
        sleep(Duration::from_secs(1));
    }
    let after_60 = after.last().map_or(f64::NAN, |sample| sample.value);
    let limit = ceiling("ram_after_scan").limit;
    let under_after = after
        .iter()
        .find(|sample| sample.value <= limit)
        .map(|sample| sample.at_seconds);
    app.quit()?;
    let index = megabytes(home::index_bytes(&home));
    let outside_journal = megabytes(home::outside_journal_bytes(&home)?);
    let detail = json!({
        "scan_seconds": watch.done_after.as_secs_f64(),
        "today_seconds": today_after.as_secs_f64(),
        "final_tray": final_title,
        "tray_titles": titles.iter().map(|(at, title)| json!([at.as_secs_f64(), title])).collect::<Vec<_>>(),
        "child_peak_mb": megabytes(watch.child_peak),
        "app_peak_mb": megabytes(watch.app_peak),
        "after_scan": after,
        "first_under_ceiling_s": under_after,
        "index_mb": index,
        "index_outside_journal_mb": outside_journal,
        "log_mb": megabytes(home::log_bytes(&home)),
    });
    let scanned = bench.work.join(format!("scanned-{run}"));
    if scanned.exists() {
        std::fs::remove_dir_all(&scanned)?;
    }
    std::fs::rename(&home, &scanned)?;
    Ok(Outcome {
        rows: vec![
            ("time_scan", watch.done_after.as_secs_f64()),
            ("time_scan_today", today_after.as_secs_f64()),
            ("ram_scan_peak", megabytes(watch.child_peak)),
            ("ram_after_scan", after_60),
            ("size_index", index),
        ],
        detail,
    })
}

pub fn reread(bench: &Bench, run: usize) -> Result<Outcome> {
    let home = bench.scanned(run)?;
    let stale = home::mark_reader_stale(&home)?;
    let app = App::launch_tray_only(&bench.tools.lumeter, &home)?;
    let watch = app.watch_scan(Duration::from_mins(15), |_| {})?;
    app.quit()?;
    Ok(Outcome {
        rows: vec![("ram_reread_peak", megabytes(watch.child_peak))],
        detail: json!({
            "stale_rows": stale,
            "reread_seconds": watch.done_after.as_secs_f64(),
            "child_peak_mb": megabytes(watch.child_peak),
            "app_peak_mb": megabytes(watch.app_peak),
        }),
    })
}

pub fn launch(bench: &Bench, run: usize) -> Result<Outcome> {
    let home = bench.scanned(run)?;
    let prime = App::launch_tray_only(&bench.tools.lumeter, &home)?;
    prime.wait_rest(Duration::ZERO)?;
    prime.quit()?;
    let mut samples = Vec::new();
    for _ in 0..TIMED_ROUNDS {
        let app = App::launch_tray_only(&bench.tools.lumeter, &home)?;
        let deadline = app.started + Duration::from_secs(10);
        let mut shown = None;
        while Instant::now() < deadline {
            if app
                .tray_title()
                .is_some_and(|title| mac::shows_money(&title))
            {
                shown = Some(app.started.elapsed());
                break;
            }
            sleep(FAST_POLL);
        }
        let shown = shown.context("the tray showed no Cost within 10 s")?;
        samples.push(millis(shown));
        app.wait_rest(Duration::ZERO)?;
        app.quit()?;
        sleep(Duration::from_secs(1));
    }
    Ok(Outcome {
        rows: vec![("time_launch", p95(&samples).unwrap_or(f64::NAN))],
        detail: json!({ "samples_ms": samples }),
    })
}

fn session_id(transcript: &Path) -> Result<String> {
    let file = std::fs::File::open(transcript)?;
    for line in BufReader::new(file).lines() {
        let value: Value = serde_json::from_str(&line?).unwrap_or(Value::Null);
        if let Some(id) = value.get("sessionId").and_then(Value::as_str) {
            return Ok(id.to_string());
        }
    }
    bail!("no sessionId in {}", transcript.display())
}

fn append_response(transcript: &Path, session: &str, tag: &str) -> Result<()> {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ");
    let line = json!({
        "type": "assistant",
        "timestamp": now.to_string(),
        "sessionId": session,
        "cwd": "/home/dev/measure",
        "version": "2.1.312",
        "isSidechain": false,
        "requestId": format!("req_measure_{tag}"),
        "message": {
            "id": format!("msg_measure_{tag}"),
            "type": "message",
            "role": "assistant",
            "model": "claude-opus-5-5",
            "content": [{"type": "text", "text": "measure"}],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 40_000,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0}
            }
        }
    });
    let mut file = OpenOptions::new().append(true).open(transcript)?;
    writeln!(file, "{line}")?;
    Ok(())
}

pub fn write(bench: &Bench, run: usize) -> Result<Outcome> {
    let home = bench.scanned(run)?;
    let app = App::launch_tray_only(&bench.tools.lumeter, &home)?;
    app.wait_rest(Duration::from_secs(10))?;
    let transcript = home::newest_main_transcript(&home)?;
    let session = session_id(&transcript)?;
    let mut samples = Vec::new();
    for sample in 0..WRITE_SAMPLES {
        let before = app.tray_title().unwrap_or_default();
        append_response(&transcript, &session, &format!("{run}_{sample}"))?;
        let written = Instant::now();
        let deadline = written + Duration::from_secs(15);
        let mut changed = None;
        while Instant::now() < deadline {
            if app.tray_title().is_some_and(|title| title != before) {
                changed = Some(written.elapsed());
                break;
            }
            sleep(Duration::from_millis(10));
        }
        samples.push(millis(changed.unwrap_or(Duration::from_secs(15))));
        sleep(Duration::from_secs(6));
    }
    app.quit()?;
    Ok(Outcome {
        rows: vec![("time_write", p95(&samples).unwrap_or(f64::NAN))],
        detail: json!({ "samples_ms": samples, "transcript": transcript.file_name().map(|name| name.to_string_lossy().into_owned()) }),
    })
}

pub fn rest(bench: &Bench, run: usize) -> Result<Outcome> {
    let home = bench.scanned(run)?;
    let app = App::launch_tray_only(&bench.tools.lumeter, &home)?;
    app.wait_rest(REST_SETTLE)?;
    let window = app.window(bench.minutes, || {});
    app.quit()?;
    Ok(Outcome {
        rows: vec![
            ("cpu_rest", window.cpu_percent),
            ("wakeups_rest", window.interrupt_wakeups_per_second),
            (
                "ram_tray_rest",
                settled_median(&window.samples).unwrap_or(f64::NAN),
            ),
        ],
        detail: serde_json::to_value(&window)?,
    })
}

fn replay_window(
    bench: &Bench,
    run: usize,
    otel: bool,
) -> Result<(Value, super::app::Window, f64)> {
    let home = bench.scanned(run)?;
    if otel {
        home::turn_otel_on(&home)?;
    }
    let app = App::launch_tray_only(&bench.tools.lumeter, &home)?;
    app.wait_rest(REST_SETTLE)?;
    if otel && std::net::TcpStream::connect(("127.0.0.1", lumeter::otel::OTEL_PORT)).is_err() {
        bail!(
            "the OTEL receiver is not listening on {}",
            lumeter::otel::OTEL_PORT
        );
    }
    let index_before = home::index_logical_bytes(&home)?;
    let outside_before = home::outside_journal_bytes(&home)?;
    let requests_before = home::journal_requests(&home)?;
    let logs_before = home::log_bytes(&home);
    let replay = bench.replay(&home, bench.minutes, otel)?;
    let window = app.window(bench.minutes, || {});
    stop(replay);
    sleep(Duration::from_secs(8));
    let index_after = home::index_logical_bytes(&home)?;
    let outside_after = home::outside_journal_bytes(&home)?;
    let requests_after = home::journal_requests(&home)?;
    let logs_after = home::log_bytes(&home);
    app.quit()?;
    let span_days = home::index_span_days(&home)?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "byte and request counts fit an f64 well below 2^53"
    )]
    let (month_requests, per_request) = (
        home::answer_requests(bench.pristine)? as f64 / span_days * DAYS_PER_MONTH,
        outside_after.saturating_sub(outside_before) as f64
            / requests_after.saturating_sub(requests_before).max(1) as f64,
    );
    let month = per_request * month_requests / super::app::MB;
    let detail = json!({
        "window": window,
        "index_growth_bytes": index_after.saturating_sub(index_before),
        "outside_journal_growth_bytes": outside_after.saturating_sub(outside_before),
        "requests_added": requests_after.saturating_sub(requests_before),
        "log_growth_bytes": logs_after.saturating_sub(logs_before),
        "fake_log_span_days": span_days,
        "month_requests": month_requests,
        "outside_journal_bytes_per_request": per_request,
        "index_month_mb": month,
    });
    Ok((detail, window, month))
}

pub fn replay(bench: &Bench, run: usize) -> Result<Outcome> {
    let (detail, window, month) = replay_window(bench, run, false)?;
    Ok(Outcome {
        rows: vec![
            ("cpu_replay", window.cpu_percent),
            (
                "ram_tray_sessions",
                settled_median(&window.samples).unwrap_or(f64::NAN),
            ),
            ("size_index_month", month),
        ],
        detail,
    })
}

pub fn otel(bench: &Bench, run: usize) -> Result<Outcome> {
    let (detail, window, _) = replay_window(bench, run, true)?;
    Ok(Outcome {
        rows: vec![("cpu_replay_otel", window.cpu_percent)],
        detail,
    })
}

struct Tray {
    point: Point,
    pid: i32,
}

impl Tray {
    fn find(app: &App) -> Result<Self> {
        let main = mac::main_display();
        let deadline = Instant::now() + Duration::from_mins(2);
        let mut asked = false;
        loop {
            let center = mac::tray_frame(app.pid).map(|frame| frame.center());
            if let Some(point) = center.filter(|point| main.contains(*point))
                && mac::owner_at(point) == Some(app.pid)
            {
                return Ok(Self {
                    point,
                    pid: app.pid,
                });
            }
            if Instant::now() > deadline {
                bail!(
                    "Lumeter {}'s tray icon is not on the built-in Retina screen's active menu bar; refusing to click",
                    app.pid
                );
            }
            if !asked {
                println!(
                    "Waiting up to 2 minutes: click a window on the built-in Retina screen so its menu bar is the active one."
                );
                asked = true;
            }
            sleep(Duration::from_secs(1));
        }
    }

    fn click(&self) -> Result<()> {
        if mac::owner_at(self.point) != Some(self.pid) {
            bail!("the tray point no longer belongs to Lumeter; refusing to click");
        }
        mac::click(self.point);
        park_pointer(None);
        Ok(())
    }
}

fn park_pointer(avoid: Option<Rect>) {
    let main = mac::main_display();
    let candidates = [
        Point {
            x: main.origin.x + 40.0,
            y: main.origin.y + main.size.height / 2.0,
        },
        Point {
            x: main.max_x() - 40.0,
            y: main.origin.y + main.size.height / 2.0,
        },
        Point {
            x: main.origin.x + main.size.width / 2.0,
            y: main.origin.y + main.size.height - 120.0,
        },
    ];
    let point = candidates
        .into_iter()
        .find(|point| avoid.is_none_or(|rect| !rect.contains(*point)))
        .unwrap_or(candidates[0]);
    mac::park_pointer(point);
}

fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> Option<Duration> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if done() {
            return Some(start.elapsed());
        }
        sleep(FAST_POLL);
    }
    None
}

fn display_of(rect: Option<Rect>) -> &'static str {
    match rect {
        Some(rect) if mac::main_display().contains(rect.center()) => "main (built-in Retina)",
        Some(_) => "another display",
        None => "unknown",
    }
}

fn close_popover(tray: &Tray, app: &App) -> Result<()> {
    sleep(Duration::from_millis(400));
    tray.click()?;
    wait_until(Duration::from_secs(3), || {
        !mac::has_window(app.pid, POPOVER)
    })
    .context("the popover did not close")?;
    Ok(())
}

fn close_dashboard(app: &App) -> Result<()> {
    if !mac::close_window(app.pid, DASHBOARD) {
        bail!("could not press the dashboard close button");
    }
    wait_until(Duration::from_secs(3), || {
        !mac::has_window(app.pid, DASHBOARD)
    })
    .context("the dashboard did not close")?;
    Ok(())
}

fn timed_windows(bench: &Bench, home: &Path) -> Result<(Vec<f64>, Vec<f64>, Value)> {
    let app = App::launch_tray_only(&bench.tools.lumeter, home)?;
    app.wait_rest(Duration::from_secs(10))?;
    let tray = Tray::find(&app)?;
    let mut popover = Vec::new();
    let mut popover_display = "unknown";
    for round in 0..TIMED_ROUNDS {
        let clicked = Instant::now();
        tray.click()?;
        wait_until(Duration::from_secs(5), || {
            mac::window_shows_money(app.pid, POPOVER)
        })
        .context("the popover showed no numbers within 5 s")?;
        popover.push(millis(clicked.elapsed()));
        if round == 0 {
            popover_display = display_of(mac::window_frame(app.pid, POPOVER));
        }
        close_popover(&tray, &app)?;
        sleep(Duration::from_secs(1));
    }
    let mut dashboard = Vec::new();
    let mut dashboard_display = "unknown";
    for round in 0..TIMED_ROUNDS {
        let asked = Instant::now();
        app.show()?;
        wait_until(Duration::from_secs(5), || {
            mac::window_shows_money(app.pid, DASHBOARD)
        })
        .context("the dashboard showed no numbers within 5 s")?;
        dashboard.push(millis(asked.elapsed()));
        if round == 0 {
            dashboard_display = display_of(mac::window_frame(app.pid, DASHBOARD));
        }
        close_dashboard(&app)?;
        sleep(Duration::from_secs(1));
    }
    app.quit()?;
    let detail = json!({
        "popover_ms": popover,
        "dashboard_ms": dashboard,
        "popover_display": popover_display,
        "dashboard_display": dashboard_display,
        "click_point": [tray.point.x, tray.point.y],
    });
    Ok((popover, dashboard, detail))
}

fn tray_baseline(app: &App) -> (f64, Vec<Sample>) {
    let window = app.window(2.0, || {});
    (
        settled_median(&window.samples).unwrap_or(f64::NAN),
        window.samples,
    )
}

fn leak_rounds(bench: &Bench, home: &Path) -> Result<(f64, Value)> {
    let app = App::launch_tray_only(&bench.tools.lumeter, home)?;
    app.wait_rest(REST_SETTLE)?;
    let tray = Tray::find(&app)?;
    let (before, before_samples) = tray_baseline(&app);
    let round = || -> Result<()> {
        tray.click()?;
        wait_until(Duration::from_secs(5), || mac::has_window(app.pid, POPOVER))
            .context("the popover did not open")?;
        sleep(Duration::from_millis(1500));
        close_popover(&tray, &app)?;
        sleep(Duration::from_secs(1));
        app.show()?;
        wait_until(Duration::from_secs(5), || {
            mac::has_window(app.pid, DASHBOARD)
        })
        .context("the dashboard did not open")?;
        sleep(Duration::from_secs(2));
        close_dashboard(&app)?;
        sleep(Duration::from_secs(1));
        Ok(())
    };
    round()?;
    sleep(REST_SETTLE);
    let (warm, warm_samples) = tray_baseline(&app);
    for _ in 1..LEAK_ROUNDS {
        round()?;
    }
    sleep(REST_SETTLE);
    let (after, after_samples) = tray_baseline(&app);
    app.quit()?;
    Ok((
        after - before,
        json!({
            "before_mb": before,
            "after_first_round_mb": warm,
            "after_mb": after,
            "growth_after_first_round_mb": after - warm,
            "before": before_samples,
            "after_first_round": warm_samples,
            "after": after_samples,
        }),
    ))
}

fn open_windows(bench: &Bench, home: &Path) -> Result<(super::app::Window, super::app::Window)> {
    let app = App::launch_tray_only(&bench.tools.lumeter, home)?;
    app.wait_rest(REST_SETTLE)?;
    let tray = Tray::find(&app)?;
    tray.click()?;
    wait_until(Duration::from_secs(5), || mac::has_window(app.pid, POPOVER))
        .context("the popover did not open")?;
    let popover = app.window(bench.minutes, || {});
    if !mac::has_window(app.pid, POPOVER) {
        bail!("the popover closed during its CPU window; was the Mac used meanwhile?");
    }
    close_popover(&tray, &app)?;
    sleep(Duration::from_secs(5));
    app.show()?;
    wait_until(Duration::from_secs(5), || {
        mac::has_window(app.pid, DASHBOARD)
    })
    .context("the dashboard did not open")?;
    park_pointer(mac::window_frame(app.pid, DASHBOARD));
    let dashboard = app.window(bench.minutes, || {});
    close_dashboard(&app)?;
    app.quit()?;
    Ok((popover, dashboard))
}

pub fn windows(bench: &Bench, run: usize) -> Result<Outcome> {
    let home = bench.scanned(run)?;
    let pointer = mac::pointer();
    let result = (|| {
        let (popover_ms, dashboard_ms, timing) = timed_windows(bench, &home)?;
        let (leak, leak_detail) = leak_rounds(bench, &home)?;
        let (popover, dashboard) = open_windows(bench, &home)?;
        Ok::<_, anyhow::Error>(Outcome {
            rows: vec![
                ("time_popover", p95(&popover_ms).unwrap_or(f64::NAN)),
                ("time_dashboard", p95(&dashboard_ms).unwrap_or(f64::NAN)),
                ("leak_rounds", leak),
                ("cpu_popover", popover.cpu_percent),
                (
                    "ram_popover",
                    settled_median(&popover.samples).unwrap_or(f64::NAN),
                ),
                ("cpu_dashboard", dashboard.cpu_percent),
                (
                    "ram_dashboard",
                    settled_median(&dashboard.samples).unwrap_or(f64::NAN),
                ),
            ],
            detail: json!({
                "timing": timing,
                "leak": leak_detail,
                "popover_window": popover,
                "dashboard_window": dashboard,
            }),
        })
    })();
    mac::park_pointer(pointer);
    result
}

pub fn queries(_bench: &Bench, _run: usize) -> Result<Outcome> {
    let timings = crate::query_timing::p95_at_1x();
    let worst = timings
        .iter()
        .max_by_key(|(_, p95)| *p95)
        .context("no queries timed")?;
    let over: Vec<&String> = timings
        .iter()
        .filter(|(_, p95)| *p95 > Duration::from_millis(100))
        .map(|(label, _)| label)
        .collect();
    Ok(Outcome {
        rows: vec![("time_query", millis(worst.1))],
        detail: json!({
            "queries": timings.len(),
            "worst": worst.0,
            "over_100ms": over,
        }),
    })
}

pub fn sizes(bench: &Bench, _run: usize) -> Result<Outcome> {
    let release = bench.tools.lumeter.parent().context("release folder")?;
    let stripped = bench.work.join("lumeter-stripped");
    std::fs::copy(&bench.tools.lumeter, &stripped)?;
    let status = Command::new("strip").arg(&stripped).status()?;
    if !status.success() {
        bail!("strip failed");
    }
    let binary = std::fs::metadata(&stripped)?.len();
    crate::bundle();
    let packages = [
        ("lumeter-binary.tar.gz", release, "lumeter"),
        ("lumeter-stripped.tar.gz", bench.work, "lumeter-stripped"),
        ("Lumeter.app.tar.gz", release, "Lumeter.app"),
    ];
    let mut sizes = serde_json::Map::new();
    let mut largest = 0;
    for (name, folder, entry) in packages {
        let archive = bench.work.join(name);
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(folder)
            .arg(entry)
            .status()?;
        if !status.success() {
            bail!("tar {name} failed");
        }
        let bytes = std::fs::metadata(&archive)?.len();
        largest = largest.max(bytes);
        sizes.insert(name.to_string(), json!(megabytes(bytes)));
    }
    Ok(Outcome {
        rows: vec![
            ("size_binary", megabytes(binary)),
            ("size_package", megabytes(largest)),
        ],
        detail: json!({
            "stripped_binary_mb": megabytes(binary),
            "unstripped_binary_mb": megabytes(std::fs::metadata(&bench.tools.lumeter)?.len()),
            "packages_mb": sizes,
        }),
    })
}

pub fn leak_24h(bench: &Bench, hours: f64, mut save: impl FnMut(&Value)) -> Result<Outcome> {
    let homes: Vec<PathBuf> = (1..=3)
        .map(|index| bench.fresh(&format!("leak24-{index}")))
        .collect::<Result<_>>()?;
    let apps: Vec<App> = homes
        .iter()
        .map(|home| App::launch_tray_only(&bench.tools.lumeter, home))
        .collect::<Result<_>>()?;
    for app in &apps {
        app.wait_rest(REST_SETTLE)?;
    }
    let minutes = hours * 60.0;
    let replays: Vec<Child> = homes
        .iter()
        .map(|home| bench.replay(home, minutes, false))
        .collect::<Result<_>>()?;
    let start = Instant::now();
    let length = Duration::from_secs_f64(minutes * 60.0);
    let mut samples: Vec<Vec<Sample>> = vec![Vec::new(); apps.len()];
    let mut last_save = Instant::now();
    while start.elapsed() < length {
        for (app, series) in apps.iter().zip(samples.iter_mut()) {
            series.push(Sample {
                at_seconds: start.elapsed().as_secs_f64(),
                value: app.footprint_mb(),
            });
        }
        if last_save.elapsed() > Duration::from_secs(600) {
            save(
                &json!({ "hours": hours, "elapsed_hours": start.elapsed().as_secs_f64() / 3600.0, "samples": samples }),
            );
            last_save = Instant::now();
        }
        sleep(Duration::from_secs(10));
    }
    for replay in replays {
        stop(replay);
    }
    for app in apps {
        app.quit()?;
    }
    let hour = 3600.0_f64.min(length.as_secs_f64() / 4.0);
    let end = length.as_secs_f64();
    let growth: Vec<f64> = samples
        .iter()
        .map(|series| {
            let first = super::budget::median(
                &series
                    .iter()
                    .filter(|sample| sample.at_seconds >= 60.0 && sample.at_seconds < 60.0 + hour)
                    .map(|sample| sample.value)
                    .collect::<Vec<_>>(),
            );
            let last = super::budget::median(
                &series
                    .iter()
                    .filter(|sample| sample.at_seconds >= end - hour)
                    .map(|sample| sample.value)
                    .collect::<Vec<_>>(),
            );
            match (first, last) {
                (Some(first), Some(last)) => last - first,
                _ => f64::NAN,
            }
        })
        .collect();
    let detail = json!({ "hours": hours, "growth_mb": growth, "samples": samples });
    save(&detail);
    Ok(Outcome {
        rows: growth
            .into_iter()
            .map(|value| ("leak_24h", value))
            .collect(),
        detail,
    })
}
