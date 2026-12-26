pub mod antigravity;
pub mod claude;
pub mod codex;

use std::path::PathBuf;

use chrono::{DateTime, Datelike, Local, TimeZone};
use serde_json::Value;

pub const EXHAUSTED_WINDOW_PREFIX: &str = "exhausted:";

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    pub window_key: String,
    pub label: String,
    pub percent: f64,
    pub resets_at_ms: i64,
    pub fetched_at_ms: i64,
    pub sort_order: i64,
}

impl QuotaWindow {
    #[must_use]
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn rounded_percent(&self) -> u8 {
        if !self.percent.is_finite() {
            return 0;
        }
        self.percent.round().clamp(0.0, 100.0) as u8
    }

    #[must_use]
    pub const fn is_expired(&self, now_ms: i64) -> bool {
        self.resets_at_ms <= now_ms
    }

    #[must_use]
    pub fn is_exhausted(&self) -> bool {
        self.window_key.starts_with(EXHAUSTED_WINDOW_PREFIX)
    }

    #[must_use]
    pub fn tightest_window(windows: &[Self], now_ms: i64) -> Option<&Self> {
        let has_active = windows
            .iter()
            .any(|w| !w.is_exhausted() && !w.is_expired(now_ms));
        windows
            .iter()
            .filter(|w| !w.is_exhausted() && (!has_active || !w.is_expired(now_ms)))
            .max_by(|a, b| {
                a.rounded_percent()
                    .cmp(&b.rounded_percent())
                    .then_with(|| a.percent.total_cmp(&b.percent))
                    .then_with(|| b.resets_at_ms.cmp(&a.resets_at_ms))
                    .then_with(|| b.sort_order.cmp(&a.sort_order))
                    .then_with(|| b.window_key.cmp(&a.window_key))
            })
    }

    #[must_use]
    pub fn active_exhausted(windows: &[Self], now_ms: i64) -> Option<&Self> {
        windows
            .iter()
            .filter(|w| w.is_exhausted() && w.resets_at_ms > now_ms)
            .max_by(|a, b| {
                a.fetched_at_ms
                    .cmp(&b.fetched_at_ms)
                    .then_with(|| b.resets_at_ms.cmp(&a.resets_at_ms))
                    .then_with(|| b.window_key.cmp(&a.window_key))
            })
    }
}

#[must_use]
pub fn active_quota_fetched_at_ms(windows: &[QuotaWindow], now_ms: i64) -> Option<i64> {
    windows
        .iter()
        .filter(|w| !w.is_exhausted() || w.resets_at_ms > now_ms)
        .map(|w| w.fetched_at_ms)
        .max()
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccountQuota {
    pub agent: String,
    pub data_folder: PathBuf,
    pub label: String,
    pub windows: Vec<QuotaWindow>,
}

#[must_use]
pub fn format_countdown(resets_at_ms: i64, now_ms: i64) -> String {
    let remaining_ms = resets_at_ms - now_ms;
    if remaining_ms <= 0 {
        return "resets in 0m".to_string();
    }
    let minutes = (remaining_ms / 60_000).max(1);
    let days = minutes / (24 * 60);
    let hours = (minutes % (24 * 60)) / 60;
    let mins = minutes % 60;
    if days > 0 {
        format!("resets in {days}d {hours}h")
    } else if hours > 0 {
        format!("resets in {hours}h {mins}m")
    } else {
        format!("resets in {mins}m")
    }
}

#[must_use]
pub fn format_local_time(ts_ms: i64, now: DateTime<Local>) -> String {
    let Some(dt) = Local.timestamp_millis_opt(ts_ms).single() else {
        return String::new();
    };
    let today = now.date_naive();
    let date = dt.date_naive();
    if date == today {
        format!("today {}", dt.format("%H:%M"))
    } else if (today - date).num_days().abs() <= 6 {
        dt.format("%a %H:%M").to_string()
    } else {
        format!("{} {}", date.day(), dt.format("%b %Y"))
    }
}

#[must_use]
pub fn format_updated_at(fetched_at_ms: i64, now: DateTime<Local>) -> String {
    format_local_time(fetched_at_ms, now)
}

#[must_use]
pub fn parse_timestamp_ms(value: &Value) -> Option<i64> {
    match value {
        Value::String(text) => DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|dt| dt.timestamp_millis()),
        Value::Number(_) => value_to_i64(value).map(|raw| {
            if raw.abs() < 10_000_000_000 {
                raw.saturating_mul(1_000)
            } else {
                raw
            }
        }),
        _ => None,
    }
}

#[must_use]
#[expect(clippy::cast_possible_truncation)]
pub fn value_to_i64(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        Some(n)
    } else if let Some(n) = value.as_u64() {
        i64::try_from(n).ok()
    } else {
        value
            .as_f64()
            .filter(|n| n.is_finite())
            .map(|n| n.round() as i64)
    }
}

#[must_use]
pub fn format_quota_tooltip(
    windows: &[QuotaWindow],
    now_ms: i64,
    now: DateTime<Local>,
) -> Option<String> {
    let visible: Vec<&QuotaWindow> = windows
        .iter()
        .filter(|w| !w.is_exhausted() || w.resets_at_ms > now_ms)
        .collect();
    if visible.is_empty() {
        return None;
    }
    let mut lines: Vec<String> = visible
        .iter()
        .map(|window| {
            if window.is_exhausted() {
                let reset = format_local_time(window.resets_at_ms, now);
                if window.label.is_empty() || window.label == "Antigravity" {
                    format!("Used up, resets at {reset}")
                } else {
                    format!("{}: used up, resets at {reset}", window.label)
                }
            } else if window.resets_at_ms > 0 {
                format!(
                    "{}: {}% used, {}",
                    window.label,
                    window.rounded_percent(),
                    format_countdown(window.resets_at_ms, now_ms)
                )
            } else {
                format!("{}: {}% used", window.label, window.rounded_percent())
            }
        })
        .collect();
    if let Some(fetched_at_ms) = visible.iter().map(|window| window.fetched_at_ms).max() {
        let updated = format_updated_at(fetched_at_ms, now);
        if !updated.is_empty() {
            lines.push(format!("Updated at {updated}"));
        }
    }
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn window(
        key: &str,
        label: &str,
        percent: f64,
        resets_at_ms: i64,
        sort_order: i64,
    ) -> QuotaWindow {
        QuotaWindow {
            window_key: key.to_string(),
            label: label.to_string(),
            percent,
            resets_at_ms,
            fetched_at_ms: 1_764_500_000_000,
            sort_order,
        }
    }

    #[test]
    fn tightest_prefers_active_then_highest_percent_then_earliest_reset() {
        let now = 1_764_500_000_000;
        let expired_high = window("five_hour", "5-hour", 95.0, now - 1_000, 0);
        let active_low = window("weekly_all", "Weekly", 33.0, now + 3_600_000, 1);
        assert_eq!(
            QuotaWindow::tightest_window(&[expired_high.clone(), active_low], now)
                .map(|w| w.window_key.as_str()),
            Some("weekly_all")
        );

        let w1 = window("weekly_all", "Weekly", 0.0, now + 86_400_000, 1);
        let w2 = window("five_hour", "5-hour", 0.0, now + 3_600_000, 0);
        assert_eq!(
            QuotaWindow::tightest_window(&[w1, w2], now).map(|w| w.window_key.as_str()),
            Some("five_hour")
        );

        let expired_low = window("weekly_all", "Weekly", 20.0, now - 2_000, 1);
        assert_eq!(
            QuotaWindow::tightest_window(&[expired_low, expired_high], now)
                .map(|w| w.window_key.as_str()),
            Some("five_hour")
        );
    }

    #[test]
    fn countdown_uses_two_largest_units_and_clamps_past() {
        let now = 1_764_500_000_000;
        assert_eq!(format_countdown(now - 5_000, now), "resets in 0m");
        assert_eq!(format_countdown(now, now), "resets in 0m");
        assert_eq!(format_countdown(now + 20_000, now), "resets in 1m");
        assert_eq!(format_countdown(now + 45 * 60_000, now), "resets in 45m");
        assert_eq!(
            format_countdown(now + (60 + 12) * 60_000, now),
            "resets in 1h 12m"
        );
        assert_eq!(
            format_countdown(now + (3 * 24 + 4) * 3_600_000, now),
            "resets in 3d 4h"
        );
    }

    #[test]
    fn tooltip_lists_all_windows_and_local_update_time() {
        let now = Local.with_ymd_and_hms(2026, 12, 2, 15, 0, 0).unwrap();
        let now_ms = now.timestamp_millis();
        let fetched = Local
            .with_ymd_and_hms(2026, 12, 2, 14, 2, 0)
            .unwrap()
            .timestamp_millis();
        let windows = vec![
            QuotaWindow {
                window_key: "five_hour".to_string(),
                label: "5-hour".to_string(),
                percent: 87.2,
                resets_at_ms: now_ms + 72 * 60_000,
                fetched_at_ms: fetched,
                sort_order: 0,
            },
            QuotaWindow {
                window_key: "weekly_all".to_string(),
                label: "Weekly".to_string(),
                percent: 33.4,
                resets_at_ms: now_ms + 76 * 3_600_000,
                fetched_at_ms: fetched,
                sort_order: 1,
            },
        ];
        assert_eq!(
            format_quota_tooltip(&windows, now_ms, now).as_deref(),
            Some(
                "5-hour: 87% used, resets in 1h 12m\nWeekly: 33% used, resets in 3d 4h\nUpdated at today 14:02"
            )
        );
    }
}
