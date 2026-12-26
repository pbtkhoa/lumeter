use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Megabytes,
    Percent,
    PerSecond,
    Millis,
    Seconds,
}

impl Unit {
    const fn suffix(self) -> &'static str {
        match self {
            Self::Megabytes => " MB",
            Self::Percent => "%",
            Self::PerSecond => "/s",
            Self::Millis => " ms",
            Self::Seconds => " s",
        }
    }

    const fn decimals(self) -> usize {
        match self {
            Self::Megabytes | Self::PerSecond => 2,
            Self::Percent => 3,
            Self::Millis => 0,
            Self::Seconds => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ceiling {
    pub id: &'static str,
    pub group: &'static str,
    pub state: &'static str,
    pub limit: f64,
    pub unit: Unit,
}

const fn row(
    id: &'static str,
    group: &'static str,
    state: &'static str,
    limit: f64,
    unit: Unit,
) -> Ceiling {
    Ceiling {
        id,
        group,
        state,
        limit,
        unit,
    }
}

pub const BUDGET: [Ceiling; 26] = [
    row(
        "ram_tray_rest",
        "RAM",
        "Tray only, at rest",
        50.0,
        Unit::Megabytes,
    ),
    row(
        "ram_tray_sessions",
        "RAM",
        "Tray only, with Sessions (replay)",
        50.0,
        Unit::Megabytes,
    ),
    row("ram_popover", "RAM", "Popover open", 70.0, Unit::Megabytes),
    row(
        "ram_dashboard",
        "RAM",
        "Dashboard open on Live",
        100.0,
        Unit::Megabytes,
    ),
    row(
        "ram_scan_peak",
        "RAM",
        "Peak of the first scan (child)",
        150.0,
        Unit::Megabytes,
    ),
    row(
        "ram_reread_peak",
        "RAM",
        "Peak of a re-read (child)",
        150.0,
        Unit::Megabytes,
    ),
    row(
        "ram_after_scan",
        "RAM",
        "App 60 s after the first scan",
        50.0,
        Unit::Megabytes,
    ),
    row(
        "cpu_rest",
        "CPU",
        "Tray only, nothing writing",
        0.1,
        Unit::Percent,
    ),
    row(
        "wakeups_rest",
        "CPU",
        "Interrupt wakeups, tray only at rest",
        2.5,
        Unit::PerSecond,
    ),
    row(
        "cpu_replay",
        "CPU",
        "Tray only, with replay",
        0.4,
        Unit::Percent,
    ),
    row(
        "cpu_replay_otel",
        "CPU",
        "Tray only, with replay and OTEL on",
        0.5,
        Unit::Percent,
    ),
    row(
        "cpu_popover",
        "CPU",
        "Popover open, no mouse",
        1.0,
        Unit::Percent,
    ),
    row(
        "cpu_dashboard",
        "CPU",
        "Dashboard open, no mouse",
        1.0,
        Unit::Percent,
    ),
    row(
        "time_launch",
        "Time (p95)",
        "Launch → tray icon with Cost",
        500.0,
        Unit::Millis,
    ),
    row(
        "time_popover",
        "Time (p95)",
        "Click icon → popover with numbers",
        200.0,
        Unit::Millis,
    ),
    row(
        "time_dashboard",
        "Time (p95)",
        "Open dashboard → first frame with numbers",
        300.0,
        Unit::Millis,
    ),
    row(
        "time_query",
        "Time (p95)",
        "Page / period / filter / sort, one-year index (worst query)",
        100.0,
        Unit::Millis,
    ),
    row(
        "time_write",
        "Time (p95)",
        "Agent writes → number on screen changes",
        6000.0,
        Unit::Millis,
    ),
    row(
        "time_scan",
        "Time (p95)",
        "First scan of the full fake logs",
        10.0,
        Unit::Seconds,
    ),
    row(
        "time_scan_today",
        "Time (p95)",
        "First scan: today's numbers on screen",
        2.0,
        Unit::Seconds,
    ),
    row(
        "size_binary",
        "Size",
        "Stripped binary (arm64)",
        20.0,
        Unit::Megabytes,
    ),
    row(
        "size_package",
        "Size",
        "Largest downloadable package",
        10.0,
        Unit::Megabytes,
    ),
    row(
        "size_index",
        "Size",
        "Index after scanning the full fake logs",
        50.0,
        Unit::Megabytes,
    ),
    row(
        "size_index_month",
        "Size",
        "Index growth per month (replay)",
        5.0,
        Unit::Megabytes,
    ),
    row(
        "leak_rounds",
        "Leak",
        "Tray RAM after 20 open / close rounds, above start",
        2.0,
        Unit::Megabytes,
    ),
    row(
        "leak_24h",
        "Leak",
        "RAM growth over 24 h of replay",
        5.0,
        Unit::Megabytes,
    ),
];

#[must_use]
pub fn ceiling(id: &str) -> &'static Ceiling {
    BUDGET
        .iter()
        .find(|ceiling| ceiling.id == id)
        .unwrap_or_else(|| panic!("no budget row {id}"))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    Pass(f64),
    Fail(f64),
    Missing,
}

#[must_use]
pub fn median(values: &[f64]) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    match sorted.len() {
        0 => None,
        len if len % 2 == 1 => Some(sorted[middle]),
        _ => Some(f64::midpoint(sorted[middle - 1], sorted[middle])),
    }
}

pub const SETTLE_SECONDS: f64 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Sample {
    pub at_seconds: f64,
    pub value: f64,
}

#[must_use]
pub fn settled_median(samples: &[Sample]) -> Option<f64> {
    let settled: Vec<f64> = samples
        .iter()
        .filter(|sample| sample.at_seconds >= SETTLE_SECONDS)
        .map(|sample| sample.value)
        .collect();
    median(&settled)
}

#[must_use]
pub fn p95(values: &[f64]) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (sorted.len() * 95).div_ceil(100);
    rank.checked_sub(1).map(|index| sorted[index])
}

#[must_use]
pub fn verdict(ceiling: &Ceiling, runs: &[f64]) -> Verdict {
    match median(runs) {
        None => Verdict::Missing,
        Some(value) if value <= ceiling.limit => Verdict::Pass(value),
        Some(value) => Verdict::Fail(value),
    }
}

fn format_value(value: f64, unit: Unit) -> String {
    format!("{value:.precision$}", precision = unit.decimals())
}

#[must_use]
pub fn table(results: &BTreeMap<String, Vec<f64>>) -> String {
    let mut out = String::from(
        "| Group | State or action | Ceiling | Runs | Median | Result |\n|---|---|---:|---:|---:|---|\n",
    );
    for ceiling in &BUDGET {
        let runs = results.get(ceiling.id).map_or(&[][..], Vec::as_slice);
        let limit = format!(
            "{}{}",
            format_value(ceiling.limit, ceiling.unit),
            ceiling.unit.suffix()
        );
        let listed = if runs.is_empty() {
            "–".to_string()
        } else {
            runs.iter()
                .map(|value| format_value(*value, ceiling.unit))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (median, result) = match verdict(ceiling, runs) {
            Verdict::Pass(value) => (value, "pass"),
            Verdict::Fail(value) => (value, "**over**"),
            Verdict::Missing => (f64::NAN, "not run"),
        };
        let median = if median.is_nan() {
            "–".to_string()
        } else {
            format!(
                "{}{}",
                format_value(median, ceiling.unit),
                ceiling.unit.suffix()
            )
        };
        let _ = writeln!(
            out,
            "| {} | {} | {limit} | {listed} | {median} | {result} |",
            ceiling.group, ceiling.state
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_median_of_three_runs_decides_the_verdict() {
        let ceiling = ceiling("ram_tray_rest");
        assert_eq!(verdict(ceiling, &[48.0, 61.0, 49.5]), Verdict::Pass(49.5));
        assert_eq!(verdict(ceiling, &[51.0, 20.0, 52.0]), Verdict::Fail(51.0));
        assert_eq!(verdict(ceiling, &[]), Verdict::Missing);
    }

    #[test]
    fn p95_is_the_nearest_rank_sample() {
        let twenty: Vec<f64> = (1..=20).rev().map(f64::from).collect();
        assert_eq!(p95(&twenty), Some(19.0));
        let ten: Vec<f64> = (1..=10).map(f64::from).collect();
        assert_eq!(p95(&ten), Some(10.0));
        assert_eq!(p95(&[7.0]), Some(7.0));
        assert_eq!(p95(&[]), None);
    }

    #[test]
    fn footprint_drops_the_first_minute_before_the_median() {
        let samples = [
            Sample {
                at_seconds: 0.0,
                value: 90.0,
            },
            Sample {
                at_seconds: 10.0,
                value: 80.0,
            },
            Sample {
                at_seconds: 50.0,
                value: 70.0,
            },
            Sample {
                at_seconds: 60.0,
                value: 31.0,
            },
            Sample {
                at_seconds: 70.0,
                value: 30.0,
            },
            Sample {
                at_seconds: 80.0,
                value: 34.0,
            },
        ];
        assert_eq!(settled_median(&samples), Some(31.0));
        assert_eq!(settled_median(&samples[..3]), None);
    }

    #[test]
    fn the_table_lists_every_row_in_budget_order_with_runs_median_and_verdict() {
        let results = std::collections::BTreeMap::from([
            ("ram_tray_rest".to_string(), vec![48.0, 61.0, 49.5]),
            ("time_launch".to_string(), vec![612.4, 498.0, 530.9]),
        ]);
        let table = table(&results);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(
            lines[0],
            "| Group | State or action | Ceiling | Runs | Median | Result |"
        );
        assert_eq!(lines[1], "|---|---|---:|---:|---:|---|");
        assert_eq!(
            lines[2],
            "| RAM | Tray only, at rest | 50.00 MB | 48.00, 61.00, 49.50 | 49.50 MB | pass |"
        );
        assert_eq!(
            lines[3],
            "| RAM | Tray only, with Sessions (replay) | 50.00 MB | – | – | not run |"
        );
        assert!(lines.contains(
            &"| Time (p95) | Launch → tray icon with Cost | 500 ms | 612, 498, 531 | 531 ms | **over** |"
        ));
        assert_eq!(lines.len(), 2 + BUDGET.len());
    }
}
