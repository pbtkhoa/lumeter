use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::quota::{QuotaWindow, parse_timestamp_ms, value_to_i64};
use crate::source::claude::parser::parse_iso_timestamp;
use crate::source::codex::discovery::find_rollouts;
use crate::source::codex::header::open_rollout;

pub const DEFAULT_REFRESH_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Default)]
pub struct CodexRefreshController {
    in_flight: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl CodexRefreshController {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.in_flight.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn try_acquire(&self) -> Option<RefreshPermit> {
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            Some(RefreshPermit {
                in_flight: self.in_flight.clone(),
                child: self.child.clone(),
            })
        } else {
            None
        }
    }

    pub fn kill(&self) {
        if let Ok(mut guard) = self.child.lock()
            && let Some(child) = guard.as_mut()
        {
            let _ = child.kill();
        }
    }
}

pub struct RefreshPermit {
    in_flight: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl Drop for RefreshPermit {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.in_flight.store(false, Ordering::SeqCst);
    }
}

#[must_use]
pub fn parse_rate_limits_snapshot(
    rate_limits: &Value,
    fetched_at_ms: i64,
    bucket_order: i64,
    default_limit_id: Option<&str>,
) -> Vec<QuotaWindow> {
    let Some(obj) = rate_limits.as_object() else {
        return Vec::new();
    };
    let limit_id = obj
        .get("limit_id")
        .or_else(|| obj.get("limitId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(default_limit_id);
    let limit_name = obj
        .get("limit_name")
        .or_else(|| obj.get("limitName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut windows = Vec::new();
    for (slot_idx, slot) in ["primary", "secondary"].into_iter().enumerate() {
        let Some(entry) = obj.get(slot) else {
            continue;
        };
        if let Some(window) = parse_rate_limit_window(
            entry,
            slot,
            i64::try_from(slot_idx).unwrap_or(0),
            limit_id,
            limit_name,
            bucket_order,
            fetched_at_ms,
        ) && !windows
            .iter()
            .any(|existing: &QuotaWindow| existing.window_key == window.window_key)
        {
            windows.push(window);
        }
    }
    windows.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.window_key.cmp(&b.window_key))
    });
    windows
}

#[must_use]
pub fn parse_app_server_rate_limits(result: &Value, fetched_at_ms: i64) -> Vec<QuotaWindow> {
    let Some(obj) = result.as_object() else {
        return Vec::new();
    };
    let mut windows = Vec::new();
    if let Some(by_id) = obj
        .get("rateLimitsByLimitId")
        .or_else(|| obj.get("rate_limits_by_limit_id"))
        .and_then(Value::as_object)
        && !by_id.is_empty()
    {
        let mut ordered: BTreeMap<(u8, &str), &Value> = BTreeMap::new();
        for (key, value) in by_id {
            let group = u8::from(key != "codex");
            ordered.insert((group, key.as_str()), value);
        }
        for (bucket_idx, ((_, key), snapshot)) in ordered.into_iter().enumerate() {
            let parsed = parse_rate_limits_snapshot(
                snapshot,
                fetched_at_ms,
                i64::try_from(bucket_idx).unwrap_or(0),
                Some(key),
            );
            for window in parsed {
                if !windows
                    .iter()
                    .any(|existing: &QuotaWindow| existing.window_key == window.window_key)
                {
                    windows.push(window);
                }
            }
        }
    }
    if windows.is_empty()
        && let Some(single) = obj.get("rateLimits").or_else(|| obj.get("rate_limits"))
    {
        windows = parse_rate_limits_snapshot(single, fetched_at_ms, 0, None);
    }
    windows.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.window_key.cmp(&b.window_key))
    });
    windows
}

fn parse_rate_limit_window(
    entry: &Value,
    slot: &str,
    slot_order: i64,
    limit_id: Option<&str>,
    limit_name: Option<&str>,
    bucket_order: i64,
    fetched_at_ms: i64,
) -> Option<QuotaWindow> {
    let obj = entry.as_object()?;
    let percent = obj
        .get("used_percent")
        .or_else(|| obj.get("usedPercent"))
        .and_then(Value::as_f64)
        .filter(|pct| pct.is_finite() && *pct >= 0.0)?;
    let window_minutes = obj
        .get("window_minutes")
        .or_else(|| obj.get("windowDurationMins"))
        .and_then(value_to_i64)
        .filter(|mins| *mins > 0);
    let resets_at_ms = match obj.get("resets_at").or_else(|| obj.get("resetsAt")) {
        None | Some(Value::Null) => obj
            .get("resets_in_seconds")
            .or_else(|| obj.get("resetsInSeconds"))
            .and_then(value_to_i64)
            .map_or(0, |secs| {
                fetched_at_ms.saturating_add(secs.saturating_mul(1_000))
            }),
        Some(value) => parse_timestamp_ms(value)?,
    };

    let (base_key, base_label, base_order) = match window_minutes {
        Some(300) => ("five_hour".to_string(), "5-hour".to_string(), 0_i64),
        Some(10_080) => ("weekly_all".to_string(), "Weekly".to_string(), 1_i64),
        Some(43_200) => ("monthly_all".to_string(), "30-day".to_string(), 2_i64),
        Some(minutes) => {
            let label = if minutes >= 1_440 && minutes % 1_440 == 0 {
                format!("{}-day", minutes / 1_440)
            } else if minutes >= 60 && minutes % 60 == 0 {
                format!("{}-hour", minutes / 60)
            } else {
                format!("{minutes}m")
            };
            (format!("window_{minutes}m"), label, 10 + minutes)
        }
        None => (
            slot.to_string(),
            if slot == "primary" {
                "Primary".to_string()
            } else {
                "Secondary".to_string()
            },
            slot_order,
        ),
    };

    let scoped = limit_id.filter(|id| *id != "codex");
    let (window_key, label, sort_order) = match scoped {
        Some(id) => {
            let scope = limit_name.unwrap_or(id);
            (
                format!("{id}:{base_key}"),
                format!("{base_label} ({scope})"),
                bucket_order * 10 + 100 + base_order,
            )
        }
        None => (base_key, base_label, base_order),
    };

    Some(QuotaWindow {
        window_key,
        label,
        percent,
        resets_at_ms,
        fetched_at_ms,
        sort_order,
    })
}

#[must_use]
pub fn read_latest_rollout_quota(codex_dir: &Path) -> Option<Vec<QuotaWindow>> {
    let mut files: Vec<(i64, PathBuf)> = find_rollouts(codex_dir)
        .into_iter()
        .filter_map(|path| {
            let mtime_ms = fs::metadata(&path)
                .ok()?
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|d| i64::try_from(d.as_millis()).ok())
                .unwrap_or(0);
            Some((mtime_ms, path))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut best: Option<(i64, Vec<QuotaWindow>)> = None;
    for (mtime_ms, path) in files {
        if let Some((best_ts, _)) = &best
            && mtime_ms < *best_ts
        {
            break;
        }
        if let Some((ts, windows)) = latest_rate_limits_in_file(&path, mtime_ms)
            && best.as_ref().is_none_or(|(prev, _)| ts > *prev)
        {
            best = Some((ts, windows));
        }
    }
    best.map(|(_, windows)| windows)
}

fn latest_rate_limits_in_file(path: &Path, fallback_ms: i64) -> Option<(i64, Vec<QuotaWindow>)> {
    let reader = BufReader::new(open_rollout(path).ok()?);
    let mut last_ts: Option<i64> = None;
    let mut best: Option<(i64, Vec<QuotaWindow>)> = None;
    let marker = memchr::memmem::Finder::new(b"rate_limits");
    for line in reader.split(b'\n') {
        let Ok(raw) = line else {
            break;
        };
        if marker.find(&raw).is_none() {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        if let Some(ts) = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_iso_timestamp)
        {
            last_ts = Some(ts);
        }
        if value.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        let Some(payload) = value.get("payload") else {
            continue;
        };
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let Some(rate_limits) = payload.get("rate_limits") else {
            continue;
        };
        let fetched_at_ms = last_ts.unwrap_or(fallback_ms);
        let windows = parse_rate_limits_snapshot(rate_limits, fetched_at_ms, 0, None);
        if !windows.is_empty() && best.as_ref().is_none_or(|(prev, _)| fetched_at_ms >= *prev) {
            best = Some((fetched_at_ms, windows));
        }
    }
    best
}

fn is_executable_codex(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn npm_prefix_from_npmrc(home: &Path) -> Option<PathBuf> {
    let npmrc = fs::read_to_string(home.join(".npmrc")).ok()?;
    for line in npmrc.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "prefix"
        {
            let trimmed = value.trim().trim_matches('"').trim_matches('\'');
            if !trimmed.is_empty() {
                let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
                    home.join(rest)
                } else {
                    PathBuf::from(trimmed)
                };
                return Some(expanded);
            }
        }
    }
    None
}

#[must_use]
pub fn find_codex_binary(home: Option<&Path>) -> Option<PathBuf> {
    let npm_prefix =
        std::env::var_os("NPM_CONFIG_PREFIX").or_else(|| std::env::var_os("npm_config_prefix"));
    find_codex_binary_with(
        None,
        home,
        npm_prefix.as_deref(),
        &[Path::new("/opt/homebrew/bin"), Path::new("/usr/local/bin")],
    )
}

#[must_use]
pub fn find_codex_binary_with(
    path_env: Option<&OsStr>,
    home: Option<&Path>,
    npm_prefix_env: Option<&OsStr>,
    homebrew_dirs: &[&Path],
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for dir in homebrew_dirs {
        candidates.push(dir.join("codex"));
    }
    if let Some(home) = home {
        candidates.push(home.join(".local").join("bin").join("codex"));
        if let Some(prefix) = npm_prefix_from_npmrc(home) {
            candidates.push(prefix.join("bin").join("codex"));
        }
        candidates.push(home.join(".npm-global").join("bin").join("codex"));
        candidates.push(home.join(".npm").join("bin").join("codex"));
    }
    if let Some(prefix) = npm_prefix_env
        && !prefix.is_empty()
    {
        candidates.push(PathBuf::from(prefix).join("bin").join("codex"));
    }
    if let Some(path_env) = path_env {
        for dir in std::env::split_paths(path_env) {
            candidates.push(dir.join("codex"));
        }
    }
    candidates
        .into_iter()
        .find(|candidate| is_executable_codex(candidate))
}

pub fn refresh_codex_quota(
    codex_bin: &Path,
    data_folder: Option<&Path>,
    timeout: Duration,
    controller: &CodexRefreshController,
    now_ms: impl Fn() -> i64,
) -> Result<Vec<QuotaWindow>> {
    let Some(permit) = controller.try_acquire() else {
        bail!("codex app-server refresh is already running");
    };
    let mut command = Command::new(codex_bin);
    command
        .args(["-s", "read-only", "-a", "never", "app-server"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(folder) = data_folder {
        command.env("CODEX_HOME", folder);
    }

    let mut process = command
        .spawn()
        .with_context(|| format!("spawning {}", codex_bin.display()))?;
    let mut stdin = process
        .stdin
        .take()
        .ok_or_else(|| anyhow!("missing codex app-server stdin"))?;
    let stdout = process
        .stdout
        .take()
        .ok_or_else(|| anyhow!("missing codex app-server stdout"))?;
    {
        let mut guard = permit
            .child
            .lock()
            .map_err(|_| anyhow!("codex refresh lock poisoned"))?;
        *guard = Some(process);
    }

    let (tx, rx) = mpsc::channel::<Value>();
    let reader_handle = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else {
                break;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(trimmed)
                && tx.send(value).is_err()
            {
                break;
            }
        }
    });

    let result = drive_app_server(&mut stdin, &rx, timeout, &now_ms);
    drop(stdin);
    drop(permit);
    let _ = reader_handle.join();
    result
}

fn drive_app_server(
    stdin: &mut impl Write,
    rx: &mpsc::Receiver<Value>,
    timeout: Duration,
    now_ms: &dyn Fn() -> i64,
) -> Result<Vec<QuotaWindow>> {
    let init = serde_json::json!({
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": "lumeter",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {
                "experimentalApi": true,
            }
        }
    });
    writeln!(stdin, "{init}")?;
    stdin.flush()?;

    let deadline = Instant::now() + timeout;
    let mut initialized = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("codex app-server timed out");
        }
        let msg = match rx.recv_timeout(remaining) {
            Ok(msg) => msg,
            Err(mpsc::RecvTimeoutError::Timeout) => bail!("codex app-server timed out"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                bail!("codex app-server closed before returning rate limits")
            }
        };

        let msg_id = msg.get("id").and_then(value_to_i64);
        if !initialized && msg_id == Some(1) {
            if let Some(error) = msg.get("error") {
                bail!("codex app-server initialize failed: {error}");
            }
            initialized = true;
            writeln!(stdin, r#"{{"method":"initialized","params":{{}}}}"#)?;
            writeln!(stdin, r#"{{"id":2,"method":"account/rateLimits/read"}}"#)?;
            stdin.flush()?;
        } else if initialized && msg_id == Some(2) {
            if let Some(error) = msg.get("error") {
                bail!("codex app-server account/rateLimits/read failed: {error}");
            }
            let Some(result) = msg.get("result") else {
                bail!("codex app-server response missing result");
            };
            return Ok(parse_app_server_rate_limits(result, now_ms()));
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn parses_rollout_rate_limits_with_unix_rfc3339_and_resets_in_seconds() {
        let fetched = 1_764_500_000_000_i64;
        let payload = serde_json::json!({
            "limit_id": "codex",
            "limit_name": null,
            "primary": {
                "used_percent": 15.6,
                "window_minutes": 300,
                "resets_at": 1_764_504_320_i64
            },
            "secondary": {
                "used_percent": 33.2,
                "window_minutes": 10_080,
                "resets_at": "2026-12-05T12:00:00Z"
            },
            "credits": { "has_credits": true, "balance": "12.00" }
        });
        let windows = parse_rate_limits_snapshot(&payload, fetched, 0, None);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window_key, "five_hour");
        assert_eq!(windows[0].label, "5-hour");
        assert_eq!(windows[0].rounded_percent(), 16);
        assert_eq!(windows[0].resets_at_ms, 1_764_504_320_000);
        assert_eq!(windows[1].window_key, "weekly_all");
        assert_eq!(windows[1].label, "Weekly");
        assert_eq!(windows[1].rounded_percent(), 33);

        let relative = serde_json::json!({
            "primary": {
                "used_percent": 78,
                "window_minutes": 300,
                "resets_in_seconds": 1800
            }
        });
        let rel_windows = parse_rate_limits_snapshot(&relative, fetched, 0, None);
        assert_eq!(rel_windows.len(), 1);
        assert_eq!(rel_windows[0].resets_at_ms, fetched + 1_800_000);
    }

    #[test]
    fn parses_app_server_multi_bucket_response() {
        let fetched = 1_764_500_000_000_i64;
        let response = serde_json::json!({
            "rateLimits": {
                "limitId": "codex",
                "primary": { "usedPercent": 22.0, "windowDurationMins": 300, "resetsAt": 1_764_504_000 }
            },
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "primary": { "usedPercent": 22.0, "windowDurationMins": 300, "resetsAt": 1_764_504_000 },
                    "secondary": { "usedPercent": 41.0, "windowDurationMins": 10080, "resetsAt": 1_764_800_000 }
                },
                "codex_spark": {
                    "limitId": "codex_spark",
                    "limitName": "GPT-5.3-Codex-Spark",
                    "primary": { "usedPercent": 89.0, "windowDurationMins": 300, "resetsAt": 1_764_504_000 }
                }
            }
        });
        let windows = parse_app_server_rate_limits(&response, fetched);
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].label, "5-hour");
        assert_eq!(windows[0].rounded_percent(), 22);
        assert_eq!(windows[1].label, "Weekly");
        assert_eq!(windows[1].rounded_percent(), 41);
        assert_eq!(windows[2].label, "5-hour (GPT-5.3-Codex-Spark)");
        assert_eq!(windows[2].rounded_percent(), 89);
    }

    #[test]
    fn finds_codex_binary_only_in_usual_locations_and_path() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        assert_eq!(find_codex_binary_with(None, Some(home), None, &[]), None);

        let npm_prefix = home.join("custom-npm");
        let npm_bin = npm_prefix.join("bin");
        fs::create_dir_all(&npm_bin).unwrap();
        let codex = npm_bin.join("codex");
        fs::write(&codex, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(
            home.join(".npmrc"),
            format!("prefix={}\n", npm_prefix.display()),
        )
        .unwrap();
        assert_eq!(
            find_codex_binary_with(None, Some(home), None, &[]),
            Some(codex)
        );
    }

    #[test]
    fn compressed_rollout_provides_rate_limits() {
        let dir = tempdir().unwrap();
        let codex_dir = dir.path().join(".codex");
        let sess_dir = codex_dir.join("sessions/2026/12/01");
        fs::create_dir_all(&sess_dir).unwrap();
        let zst_path = sess_dir.join("rollout-2026-12-01T10-00-00-t1.jsonl.zst");
        let lines = concat!(
            "{\"timestamp\":\"2026-12-01T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"t1\",\"cli_version\":\"0.171.0\"}}\n",
            "{\"timestamp\":\"2026-12-01T10:01:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":null,\"rate_limits\":{\"primary\":{\"used_percent\":44.0,\"window_minutes\":300,\"resets_at\":1764600000}}}}\n"
        );
        let compressed = ruzstd::encoding::compress_to_vec(
            lines.as_bytes(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        fs::write(&zst_path, compressed).unwrap();
        let windows = read_latest_rollout_quota(&codex_dir).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "5-hour");
        assert_eq!(windows[0].rounded_percent(), 44);
    }
}
