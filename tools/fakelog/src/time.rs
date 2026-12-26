use chrono::{DateTime, Utc};

fn at(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

#[must_use]
pub fn iso_ms(ms: i64) -> String {
    at(ms).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

#[must_use]
pub fn iso_seconds(ms: i64) -> String {
    at(ms).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[must_use]
pub fn rollout_stamp(ms: i64) -> String {
    at(ms).format("%Y-%m-%dT%H-%M-%S").to_string()
}

#[must_use]
pub fn day_path(ms: i64) -> String {
    at(ms).format("%Y/%m/%d").to_string()
}

#[must_use]
pub fn date(ms: i64) -> String {
    at(ms).format("%Y-%m-%d").to_string()
}
