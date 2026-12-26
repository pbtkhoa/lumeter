use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Timelike};

use super::history::ChartBucket;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeriodSelection {
    Today,
    Last7Days,
    Last30Days,
    Custom {
        start_date: String,
        end_date: String,
    },
}

impl PeriodSelection {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            PeriodSelection::Today => "Today",
            PeriodSelection::Last7Days => "7 days",
            PeriodSelection::Last30Days => "30 days",
            PeriodSelection::Custom { .. } => "Custom",
        }
    }
}

#[must_use]
pub fn epoch_ms_to_utc_date(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms).map_or_else(
        || "1970-01-01".to_string(),
        |dt| dt.format("%Y-%m-%d").to_string(),
    )
}

pub(super) struct UtcDate([u8; 10]);

impl UtcDate {
    pub(super) fn of_ms(ms: i64) -> Self {
        let date = DateTime::from_timestamp_millis(ms)
            .unwrap_or(DateTime::UNIX_EPOCH)
            .date_naive();
        let year = u32::try_from(date.year()).unwrap_or(1970).min(9999);
        let mut text = *b"0000-00-00";
        for (slot, value, width) in [(0, year, 4), (5, date.month(), 2), (8, date.day(), 2)] {
            let mut rest = value;
            for position in (slot..slot + width).rev() {
                text[position] = b'0' + u8::try_from(rest % 10).unwrap_or(0);
                rest /= 10;
            }
        }
        Self(text)
    }

    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("1970-01-01")
    }
}

#[must_use]
pub fn parse_local_date_start_ms(date: &str) -> Option<i64> {
    let trimmed = date.trim();
    if trimmed.len() != 10 {
        return None;
    }
    let parsed = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").ok()?;
    if !(1970..=9999).contains(&parsed.year()) {
        return None;
    }
    let midnight = parsed.and_hms_opt(0, 0, 0)?;
    match Local.from_local_datetime(&midnight) {
        chrono::LocalResult::Single(dt) => Some(dt.timestamp_millis()),
        chrono::LocalResult::Ambiguous(earliest, _) => Some(earliest.timestamp_millis()),
        chrono::LocalResult::None => parsed
            .and_hms_opt(1, 0, 0)
            .and_then(|t| Local.from_local_datetime(&t).earliest())
            .map(|dt| dt.timestamp_millis()),
    }
}

#[must_use]
pub fn local_today_start_ms(now: DateTime<Local>) -> i64 {
    let midnight = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight time is valid");
    let local_midnight = now
        .timezone()
        .from_local_datetime(&midnight)
        .single()
        .unwrap_or(now);
    local_midnight.timestamp_millis()
}

#[must_use]
pub fn format_duration_minutes(duration_ms: i64) -> String {
    let total_mins = (duration_ms / 60_000).max(0);
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else {
        format!("{mins}m")
    }
}

pub(super) struct PeriodWindow<Tz: TimeZone> {
    pub(super) start: DateTime<Tz>,
    pub(super) end: DateTime<Tz>,
    pub(super) prev_start: DateTime<Tz>,
    pub(super) prev_end: DateTime<Tz>,
    pub(super) comparison_label: String,
    pub(super) buckets: Vec<ChartBucket>,
}

fn resolve_custom_window<Tz: TimeZone>(
    start_date: &str,
    end_date: &str,
    now: &DateTime<Tz>,
    today_naive: NaiveDate,
    today_midnight: DateTime<Tz>,
    next_midnight: DateTime<Tz>,
    build_buckets: bool,
) -> PeriodWindow<Tz> {
    let s_naive = NaiveDate::parse_from_str(start_date, "%Y-%m-%d")
        .unwrap_or(today_naive - chrono::Duration::days(6));
    let e_naive = NaiveDate::parse_from_str(end_date, "%Y-%m-%d")
        .unwrap_or(today_naive)
        .max(s_naive);
    let s_local = s_naive
        .and_hms_opt(0, 0, 0)
        .expect("start date time is valid");
    let e_local = (e_naive + chrono::Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .expect("end date time is valid");
    let start = now
        .timezone()
        .from_local_datetime(&s_local)
        .single()
        .unwrap_or(today_midnight);
    let end = now
        .timezone()
        .from_local_datetime(&e_local)
        .single()
        .unwrap_or(next_midnight);
    let days = (e_naive - s_naive).num_days() + 1;
    let p_start = start.clone() - chrono::Duration::days(days);
    let p_end = start.clone();
    let comp = format!("against the previous {days} days");
    let mut b = Vec::new();
    if build_buckets {
        let num_buckets = days.min(60);
        b.reserve(usize::try_from(num_buckets).unwrap_or(0));
        for d in 0..num_buckets {
            let b_start = start.clone() + chrono::Duration::days(d);
            let is_now = b_start.date_naive() == today_naive;
            let label = if is_now {
                "Today".to_string()
            } else {
                b_start.date_naive().format("%d %b").to_string()
            };
            b.push(empty_bucket(label, is_now));
        }
    }
    PeriodWindow {
        start,
        end,
        prev_start: p_start,
        prev_end: p_end,
        comparison_label: comp,
        buckets: b,
    }
}

pub(super) fn resolve_period_window<Tz: TimeZone>(
    period: &PeriodSelection,
    now: &DateTime<Tz>,
    build_buckets: bool,
) -> PeriodWindow<Tz> {
    let today_naive = now.date_naive();
    let midnight_local = today_naive
        .and_hms_opt(0, 0, 0)
        .expect("midnight time is valid");
    let today_midnight = match now.timezone().from_local_datetime(&midnight_local).single() {
        Some(dt) => dt,
        None => now.clone(),
    };
    let next_midnight = today_midnight.clone() + chrono::Duration::days(1);

    match period {
        PeriodSelection::Today => {
            let start = today_midnight.clone();
            let end = next_midnight;
            let p_start = today_midnight.clone() - chrono::Duration::days(1);
            let p_end = today_midnight;
            let comp = "against yesterday".to_string();
            let mut b = Vec::new();
            if build_buckets {
                b.reserve(24);
                let current_hour = i64::from(now.hour());
                for h in 0..24 {
                    b.push(empty_bucket(format!("{h:02}"), h == current_hour));
                }
            }
            PeriodWindow {
                start,
                end,
                prev_start: p_start,
                prev_end: p_end,
                comparison_label: comp,
                buckets: b,
            }
        }
        PeriodSelection::Last7Days => {
            let start = today_midnight - chrono::Duration::days(6);
            let p_start = start.clone() - chrono::Duration::days(7);
            let p_end = start.clone();
            let buckets = if build_buckets {
                build_day_buckets(&start, 7, "%a %d")
            } else {
                Vec::new()
            };
            PeriodWindow {
                start,
                end: next_midnight,
                prev_start: p_start,
                prev_end: p_end,
                comparison_label: "against the previous 7 days".to_string(),
                buckets,
            }
        }
        PeriodSelection::Last30Days => {
            let start = today_midnight - chrono::Duration::days(29);
            let p_start = start.clone() - chrono::Duration::days(30);
            let p_end = start.clone();
            let buckets = if build_buckets {
                build_day_buckets(&start, 30, "%d")
            } else {
                Vec::new()
            };
            PeriodWindow {
                start,
                end: next_midnight,
                prev_start: p_start,
                prev_end: p_end,
                comparison_label: "against the previous 30 days".to_string(),
                buckets,
            }
        }
        PeriodSelection::Custom {
            start_date,
            end_date,
        } => resolve_custom_window(
            start_date,
            end_date,
            now,
            today_naive,
            today_midnight,
            next_midnight,
            build_buckets,
        ),
    }
}

pub(super) fn empty_bucket(label: String, is_now: bool) -> ChartBucket {
    ChartBucket {
        label,
        is_now,
        claude_cost: 0.0,
        codex_cost: 0.0,
        antigravity_cost: 0.0,
        claude_tokens: 0,
        codex_tokens: 0,
        antigravity_tokens: 0,
        claude_active_ms: 0,
        codex_active_ms: 0,
        antigravity_active_ms: 0,
    }
}

pub(super) fn build_day_buckets<Tz: TimeZone>(
    start: &DateTime<Tz>,
    days: i64,
    date_format: &str,
) -> Vec<ChartBucket> {
    let mut buckets = Vec::with_capacity(usize::try_from(days).unwrap_or(0));
    for d in 0..days {
        let b_start = start.clone() + chrono::Duration::days(d);
        let is_now = d == days - 1;
        let label = if is_now {
            "Today".to_string()
        } else {
            b_start.date_naive().format(date_format).to_string()
        };
        buckets.push(empty_bucket(label, is_now));
    }
    buckets
}
