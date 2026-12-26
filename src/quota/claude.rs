use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;
use serde::Deserialize;
use serde_json::Value;

use crate::quota::{QuotaWindow, parse_timestamp_ms, value_to_i64};
use crate::source::folders::same_folder;

#[derive(Debug, Clone, PartialEq)]
pub enum ReadQuotaOutcome {
    Found(Vec<QuotaWindow>),
    Absent,
}

#[derive(Deserialize)]
struct ClaudeJsonRoot {
    #[serde(rename = "cachedUsageUtilization", default)]
    cached_usage_utilization: Option<Value>,
}

#[must_use]
pub fn claude_json_path(data_folder: &Path, home: Option<&Path>) -> PathBuf {
    if let Some(home) = home {
        let default_dir = home.join(".claude");
        if same_folder(data_folder, &default_dir) {
            return home.join(".claude.json");
        }
        return data_folder.join(".claude.json");
    }
    let inside = data_folder.join(".claude.json");
    if !inside.exists()
        && data_folder.file_name().and_then(|n| n.to_str()) == Some(".claude")
        && let Some(parent) = data_folder.parent()
    {
        return parent.join(".claude.json");
    }
    inside
}

pub fn read_claude_quota(path: &Path, fallback_now_ms: i64) -> Result<ReadQuotaOutcome> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ReadQuotaOutcome::Absent);
        }
        Err(err) => return Err(err.into()),
    };
    let mtime_ms = file
        .metadata()
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(system_time_ms);
    let root: ClaudeJsonRoot = serde_json::from_reader(BufReader::new(file))?;
    let Some(value) = root.cached_usage_utilization else {
        return Ok(ReadQuotaOutcome::Absent);
    };
    Ok(parse_cached_utilization(
        &value,
        mtime_ms.unwrap_or(fallback_now_ms),
    ))
}

#[must_use]
pub fn parse_cached_utilization(value: &Value, fallback_fetched_at_ms: i64) -> ReadQuotaOutcome {
    let Some(obj) = value.as_object() else {
        return ReadQuotaOutcome::Absent;
    };
    let fetched_at_ms = obj
        .get("fetchedAtMs")
        .and_then(value_to_i64)
        .unwrap_or(fallback_fetched_at_ms);

    let mut windows: Vec<QuotaWindow> = Vec::new();
    if let Some(limits) = obj.get("limits").and_then(Value::as_array) {
        for item in limits {
            if let Some(window) = parse_limit_item(item, fetched_at_ms)
                && !windows
                    .iter()
                    .any(|existing| existing.window_key == window.window_key)
            {
                windows.push(window);
            }
        }
    }

    if let Some(utilization) = obj.get("utilization").and_then(Value::as_object) {
        let fallbacks = [
            ("five_hour", "five_hour", "5-hour", 0_i64),
            ("seven_day", "weekly_all", "Weekly", 1_i64),
            (
                "seven_day_sonnet",
                "weekly_scoped:sonnet",
                "Weekly (Sonnet)",
                2_i64,
            ),
            (
                "seven_day_opus",
                "weekly_scoped:opus",
                "Weekly (Opus)",
                3_i64,
            ),
        ];
        for (field, key, label, sort_order) in fallbacks {
            if windows.iter().any(|existing| existing.window_key == key) {
                continue;
            }
            if let Some(entry) = utilization.get(field)
                && let Some(window) =
                    parse_utilization_entry(entry, key, label, fetched_at_ms, sort_order)
            {
                windows.push(window);
            }
        }
    }

    windows.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.window_key.cmp(&b.window_key))
    });
    if windows.is_empty() {
        ReadQuotaOutcome::Absent
    } else {
        ReadQuotaOutcome::Found(windows)
    }
}

fn parse_limit_item(item: &Value, fetched_at_ms: i64) -> Option<QuotaWindow> {
    let obj = item.as_object()?;
    if obj.get("is_active").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let kind = obj.get("kind").and_then(Value::as_str)?;
    let percent = obj
        .get("percent")
        .and_then(Value::as_f64)
        .filter(|pct| pct.is_finite() && *pct >= 0.0)?;
    let resets_at_ms = obj.get("resets_at").and_then(parse_timestamp_ms)?;

    let (window_key, label, sort_order) = match kind {
        "five_hour" => ("five_hour".to_string(), "5-hour".to_string(), 0_i64),
        "weekly_all" | "seven_day" => ("weekly_all".to_string(), "Weekly".to_string(), 1_i64),
        "weekly_scoped" => {
            let model_name = obj
                .get("scope")
                .and_then(|s| s.get("model"))
                .and_then(|m| m.get("display_name").or_else(|| m.get("id")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty());
            match model_name {
                Some(name) => (
                    format!("weekly_scoped:{}", name.to_lowercase()),
                    format!("Weekly ({name})"),
                    2_i64,
                ),
                None => (
                    "weekly_scoped".to_string(),
                    "Weekly (model)".to_string(),
                    2_i64,
                ),
            }
        }
        "seven_day_sonnet" => (
            "weekly_scoped:sonnet".to_string(),
            "Weekly (Sonnet)".to_string(),
            2_i64,
        ),
        "seven_day_opus" => (
            "weekly_scoped:opus".to_string(),
            "Weekly (Opus)".to_string(),
            3_i64,
        ),
        _ => return None,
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

fn parse_utilization_entry(
    entry: &Value,
    window_key: &str,
    label: &str,
    fetched_at_ms: i64,
    sort_order: i64,
) -> Option<QuotaWindow> {
    let obj = entry.as_object()?;
    let percent = obj
        .get("utilization")
        .or_else(|| obj.get("percent"))
        .and_then(Value::as_f64)
        .filter(|pct| pct.is_finite() && *pct >= 0.0)?;
    let resets_at_ms = obj.get("resets_at").and_then(parse_timestamp_ms)?;
    Some(QuotaWindow {
        window_key: window_key.to_string(),
        label: label.to_string(),
        percent,
        resets_at_ms,
        fetched_at_ms,
        sort_order,
    })
}

fn system_time_ms(time: SystemTime) -> Option<i64> {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn merges_limits_and_utilization_and_ignores_extra_usage_and_oauth() {
        let dir = tempdir().unwrap();
        let json_path = dir.path().join(".claude.json");
        let payload = serde_json::json!({
            "oauthAccount": { "emailAddress": "secret@example.com" },
            "cachedUsageUtilization": {
                "fetchedAtMs": 1_764_500_000_000_i64,
                "utilization": {
                    "five_hour": { "utilization": 87.2, "resets_at": "2026-12-01T12:00:00Z" },
                    "seven_day": { "utilization": 99.0, "resets_at": "2026-12-05T00:00:00Z" },
                    "extra_usage": { "is_enabled": true, "used_credits": 12.5 }
                },
                "limits": [
                    {
                        "kind": "weekly_all",
                        "percent": 33,
                        "resets_at": 1_764_800_000_i64,
                        "is_active": true
                    },
                    {
                        "kind": "weekly_scoped",
                        "percent": 0,
                        "resets_at": null,
                        "is_active": false,
                        "scope": { "model": { "display_name": "Sonnet" } }
                    },
                    {
                        "kind": "weekly_scoped",
                        "percent": 41,
                        "resets_at": "2026-12-05T00:00:00Z",
                        "is_active": true,
                        "scope": { "model": { "display_name": "Opus" } }
                    }
                ]
            }
        });
        std::fs::write(&json_path, serde_json::to_vec(&payload).unwrap()).unwrap();

        let ReadQuotaOutcome::Found(windows) = read_claude_quota(&json_path, 0).unwrap() else {
            panic!("expected quota windows");
        };
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].window_key, "five_hour");
        assert_eq!(windows[0].label, "5-hour");
        assert_eq!(windows[0].rounded_percent(), 87);
        assert_eq!(windows[1].window_key, "weekly_all");
        assert_eq!(windows[1].rounded_percent(), 33);
        assert_eq!(windows[1].resets_at_ms, 1_764_800_000_000);
        assert_eq!(windows[2].window_key, "weekly_scoped:opus");
        assert_eq!(windows[2].label, "Weekly (Opus)");
        assert_eq!(windows[2].rounded_percent(), 41);
    }

    #[test]
    fn resolves_default_and_custom_claude_json_paths() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let default_dir = home.join(".claude");
        let work_dir = home.join(".claude-work");
        std::fs::create_dir_all(&default_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();

        assert_eq!(
            claude_json_path(&default_dir, Some(home)),
            home.join(".claude.json")
        );
        assert_eq!(
            claude_json_path(&work_dir, Some(home)),
            work_dir.join(".claude.json")
        );
        assert_eq!(
            claude_json_path(&default_dir, None),
            home.join(".claude.json")
        );
    }

    #[test]
    fn absent_and_malformed_files_behave_distinctly() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        assert_eq!(
            read_claude_quota(&missing, 0).unwrap(),
            ReadQuotaOutcome::Absent
        );

        let no_key = dir.path().join("no_key.json");
        std::fs::write(&no_key, r#"{"numStartups": 3}"#).unwrap();
        assert_eq!(
            read_claude_quota(&no_key, 0).unwrap(),
            ReadQuotaOutcome::Absent
        );

        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, r#"{"cachedUsageUtilization": {"#).unwrap();
        assert!(read_claude_quota(&broken, 0).is_err());
    }
}
