use std::io::Write as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::budget::Sample;
use super::mac;

const POLL: Duration = Duration::from_millis(50);
const QUIET_FOR: Duration = Duration::from_secs(2);
const QUIT_WAIT: Duration = Duration::from_secs(15);
pub const MB: f64 = 1_000_000.0;

#[expect(
    clippy::cast_precision_loss,
    reason = "byte counts fit an f64 well below 2^53"
)]
#[must_use]
pub fn megabytes(bytes: u64) -> f64 {
    bytes as f64 / MB
}

pub struct App {
    child: Child,
    pub pid: i32,
    home: PathBuf,
    pub started: Instant,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ScanWatch {
    pub done_after: Duration,
    pub child_peak: u64,
    pub app_peak: u64,
}

impl App {
    pub fn launch_tray_only(binary: &Path, home: &Path) -> Result<Self> {
        let mut command = Command::new(binary);
        command
            .env("LUMETER_HOME", home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .arg(lumeter::login::LOGIN_ARGUMENT);
        let started = Instant::now();
        let child = command
            .spawn()
            .with_context(|| format!("launch {}", binary.display()))?;
        let pid = i32::try_from(child.id()).context("pid")?;
        Ok(Self {
            child,
            pid,
            home: home.to_path_buf(),
            started,
        })
    }

    fn send(&self, message: &[u8]) -> Result<()> {
        let socket = self.home.join("app.sock");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match UnixStream::connect(&socket) {
                Ok(mut stream) => return Ok(stream.write_all(message)?),
                Err(_) if Instant::now() < deadline => sleep(POLL),
                Err(error) => return Err(error).context("connect to app.sock"),
            }
        }
    }

    pub fn show(&self) -> Result<()> {
        self.send(b"show\n")
    }

    #[must_use]
    pub fn usage(&self) -> mac::Usage {
        mac::usage(self.pid).unwrap_or_default()
    }

    #[must_use]
    pub fn footprint_mb(&self) -> f64 {
        megabytes(self.usage().footprint)
    }

    #[must_use]
    pub fn tray_title(&self) -> Option<String> {
        mac::tray_title(self.pid)
    }

    pub fn watch_scan(
        &self,
        timeout: Duration,
        mut each: impl FnMut(Duration),
    ) -> Result<ScanWatch> {
        let mut watch = ScanWatch::default();
        let mut seen_child = false;
        let mut last_child = Instant::now();
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let now = Instant::now();
            each(now - self.started);
            watch.app_peak = watch.app_peak.max(self.usage().footprint);
            let kids = mac::children(self.pid);
            for kid in &kids {
                if let Some(usage) = mac::usage(*kid) {
                    watch.child_peak = watch
                        .child_peak
                        .max(usage.lifetime_peak)
                        .max(usage.footprint);
                }
            }
            if kids.is_empty() {
                if seen_child && now - last_child >= QUIET_FOR {
                    watch.done_after = last_child - self.started;
                    return Ok(watch);
                }
                if !seen_child && now - self.started > Duration::from_secs(20) {
                    watch.done_after = Duration::ZERO;
                    return Ok(watch);
                }
            } else {
                seen_child = true;
                last_child = now;
            }
            sleep(POLL);
        }
        bail!("the scan did not finish within {timeout:?}")
    }

    pub fn wait_rest(&self, settle: Duration) -> Result<ScanWatch> {
        let watch = self.watch_scan(Duration::from_mins(15), |_| {})?;
        sleep(settle);
        Ok(watch)
    }

    pub fn window(&self, minutes: f64, mut during: impl FnMut()) -> Window {
        let length = Duration::from_secs_f64(minutes * 60.0);
        let start = Instant::now();
        let first = self.usage();
        let mut samples = Vec::new();
        let mut next = start;
        while start.elapsed() < length {
            if Instant::now() >= next {
                samples.push(Sample {
                    at_seconds: start.elapsed().as_secs_f64(),
                    value: self.footprint_mb(),
                });
                next += Duration::from_secs(10);
            }
            during();
            sleep(Duration::from_millis(250));
        }
        let last = self.usage();
        let wall = start.elapsed().as_secs_f64();
        Window::new(first, last, wall, samples)
    }

    pub fn quit(mut self) -> Result<()> {
        let _ = self.send(b"quit\n");
        let deadline = Instant::now() + QUIT_WAIT;
        while Instant::now() < deadline {
            if self.child.try_wait()?.is_some() {
                return Ok(());
            }
            sleep(POLL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        bail!("Lumeter did not quit within {QUIT_WAIT:?} and was killed")
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Window {
    pub cpu_percent: f64,
    pub interrupt_wakeups_per_second: f64,
    pub idle_wakeups_per_second: f64,
    pub samples: Vec<Sample>,
}

impl Window {
    #[expect(
        clippy::cast_precision_loss,
        reason = "counters over ten minutes fit an f64"
    )]
    fn new(first: mac::Usage, last: mac::Usage, wall: f64, samples: Vec<Sample>) -> Self {
        let cpu = last.cpu_ns.saturating_sub(first.cpu_ns) as f64 / 1e9;
        let interrupts = last
            .interrupt_wakeups
            .saturating_sub(first.interrupt_wakeups) as f64;
        let idle = last.idle_wakeups.saturating_sub(first.idle_wakeups) as f64;
        Self {
            cpu_percent: cpu / wall * 100.0,
            interrupt_wakeups_per_second: interrupts / wall,
            idle_wakeups_per_second: idle / wall,
            samples,
        }
    }
}
