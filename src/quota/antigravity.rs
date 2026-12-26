use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde_json::Value;

use crate::quota::{EXHAUSTED_WINDOW_PREFIX, QuotaWindow, parse_timestamp_ms};
use crate::source::antigravity::discovery::find_transcripts;

#[must_use]
pub fn parse_quota_exhausted(line: &Value, fallback_ts_ms: i64) -> Option<QuotaWindow> {
    if line.get("status").and_then(Value::as_str) != Some("ERROR") {
        return None;
    }
    let error_field = line.get("error")?;
    let parsed_body;
    let body = match error_field {
        Value::String(text) => {
            if !text.contains("QUOTA_EXHAUSTED") {
                return None;
            }
            parsed_body = parse_embedded_json(text)?;
            &parsed_body
        }
        Value::Object(_) => error_field,
        _ => return None,
    };

    let inner = body.get("error").unwrap_or(body);
    let details = inner.get("details").and_then(Value::as_array)?;
    let exhausted = details
        .iter()
        .find(|detail| detail.get("reason").and_then(Value::as_str) == Some("QUOTA_EXHAUSTED"))?;

    let metadata = exhausted.get("metadata");
    let model = metadata
        .and_then(|m| m.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty());

    let fetched_at_ms = line
        .get("created_at")
        .and_then(parse_timestamp_ms)
        .unwrap_or(fallback_ts_ms);

    let resets_at_ms = metadata
        .and_then(|m| m.get("quotaResetTimeStamp"))
        .and_then(parse_timestamp_ms)
        .or_else(|| {
            metadata
                .and_then(|m| m.get("quotaResetDelay"))
                .and_then(Value::as_str)
                .and_then(parse_duration_ms)
                .map(|delay_ms| fetched_at_ms.saturating_add(delay_ms))
        })
        .or_else(|| {
            details
                .iter()
                .filter_map(|d| d.get("retryDelay").and_then(Value::as_str))
                .find_map(parse_duration_ms)
                .map(|delay_ms| fetched_at_ms.saturating_add(delay_ms))
        })?;

    let key_suffix = model.unwrap_or("default").to_lowercase();
    let label = model.unwrap_or("Antigravity").to_string();

    Some(QuotaWindow {
        window_key: format!("{EXHAUSTED_WINDOW_PREFIX}{key_suffix}"),
        label,
        percent: 100.0,
        resets_at_ms,
        fetched_at_ms,
        sort_order: 0,
    })
}

#[must_use]
pub fn read_latest_antigravity_exhausted(data_folder: &Path, now_ms: i64) -> Vec<QuotaWindow> {
    let marker = memchr::memmem::Finder::new(b"QUOTA_EXHAUSTED");
    let mut by_key: std::collections::HashMap<String, QuotaWindow> =
        std::collections::HashMap::new();
    for transcript in find_transcripts(data_folder) {
        let Ok(file) = File::open(&transcript.path) else {
            continue;
        };
        let mtime_ms = file
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(0);
        for line in BufReader::new(file).split(b'\n') {
            let Ok(raw) = line else {
                break;
            };
            if marker.find(&raw).is_none() {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<Value>(&raw) else {
                continue;
            };
            if let Some(window) = parse_quota_exhausted(&value, mtime_ms)
                && window.resets_at_ms > now_ms
            {
                let replace = by_key
                    .get(&window.window_key)
                    .is_none_or(|existing| window.fetched_at_ms >= existing.fetched_at_ms);
                if replace {
                    by_key.insert(window.window_key.clone(), window);
                }
            }
        }
    }
    let mut windows: Vec<QuotaWindow> = by_key.into_values().collect();
    windows.sort_by(|a, b| a.window_key.cmp(&b.window_key));
    windows
}

fn parse_embedded_json(text: &str) -> Option<Value> {
    for (idx, ch) in text.char_indices() {
        if ch == '{'
            && let Ok(value) = serde_json::from_str::<Value>(&text[idx..])
        {
            return Some(value);
        }
    }
    None
}

#[must_use]
#[expect(clippy::cast_possible_truncation)]
pub fn parse_duration_ms(input: &str) -> Option<i64> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    let mut total_ms = 0.0_f64;
    let mut any = false;
    while pos < text.len() {
        let num_start = pos;
        while pos < text.len() {
            let b = text.as_bytes()[pos];
            if b.is_ascii_digit() || b == b'.' {
                pos += 1;
            } else {
                break;
            }
        }
        if pos == num_start || pos >= text.len() {
            return None;
        }
        let num: f64 = text[num_start..pos].parse().ok()?;
        if !num.is_finite() || num < 0.0 {
            return None;
        }
        let unit_start = pos;
        while pos < text.len() && text.as_bytes()[pos].is_ascii_alphabetic() {
            pos += 1;
        }
        let multiplier_ms = match &text[unit_start..pos] {
            "ms" => 1.0,
            "s" => 1_000.0,
            "m" => 60_000.0,
            "h" => 3_600_000.0,
            "d" => 86_400_000.0,
            _ => return None,
        };
        total_ms += num * multiplier_ms;
        any = true;
    }
    if any && total_ms.is_finite() {
        Some(total_ms.round() as i64)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_style_string_error_with_quota_exhausted() {
        let line = serde_json::json!({
            "step_index": 3,
            "source": "TOOL_CALL",
            "type": "GENERIC",
            "status": "ERROR",
            "created_at": "2026-12-06T14:54:33Z",
            "error": "image failed to generate: 429 Too Many Requests, body: {\n  \"error\": {\n    \"code\": 429,\n    \"status\": \"RESOURCE_EXHAUSTED\",\n    \"details\": [\n      {\n        \"@type\": \"type.googleapis.com/google.rpc.ErrorInfo\",\n        \"reason\": \"QUOTA_EXHAUSTED\",\n        \"domain\": \"cloudcode-pa.googleapis.com\",\n        \"metadata\": {\n          \"model\": \"gemini-3.1-flash-image\",\n          \"quotaResetDelay\": \"4h49m1.5s\",\n          \"quotaResetTimeStamp\": \"2026-12-06T19:43:36Z\"\n        }\n      }\n    ]\n  }\n}"
        });
        let window = parse_quota_exhausted(&line, 0).expect("parsed exhausted window");
        assert!(window.is_exhausted());
        assert_eq!(window.window_key, "exhausted:gemini-3.1-flash-image");
        assert_eq!(window.label, "gemini-3.1-flash-image");
        assert_eq!(
            window.resets_at_ms,
            chrono::DateTime::parse_from_rfc3339("2026-12-06T19:43:36Z")
                .unwrap()
                .timestamp_millis()
        );
        assert_eq!(
            window.fetched_at_ms,
            chrono::DateTime::parse_from_rfc3339("2026-12-06T14:54:33Z")
                .unwrap()
                .timestamp_millis()
        );
    }

    #[test]
    fn falls_back_to_delay_when_timestamp_is_missing() {
        let line = serde_json::json!({
            "type": "GENERIC",
            "status": "ERROR",
            "created_at": "2026-12-06T10:00:00Z",
            "error": {
                "error": {
                    "code": 429,
                    "details": [
                        {
                            "reason": "QUOTA_EXHAUSTED",
                            "metadata": {
                                "quotaResetDelay": "2h30m"
                            }
                        }
                    ]
                }
            }
        });
        let window = parse_quota_exhausted(&line, 0).expect("parsed with delay");
        assert_eq!(window.window_key, "exhausted:default");
        assert_eq!(window.label, "Antigravity");
        assert_eq!(window.resets_at_ms, window.fetched_at_ms + 150 * 60_000);
    }

    #[test]
    fn ignores_non_quota_errors() {
        let line = serde_json::json!({
            "type": "GENERIC",
            "status": "ERROR",
            "created_at": "2026-12-06T10:00:00Z",
            "error": "network timeout"
        });
        assert_eq!(parse_quota_exhausted(&line, 0), None);
    }
}
