use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use fakeindex::{DEFAULT_SEED, FakeIndex, Shape, describe};
use lumeter::price::PriceTable;
use lumeter::query::{
    DetailQuery, DetailTarget, Filter, FilterGroup, HeavyQuery, HeavySort, HeavyTab,
    PeriodSelection, PromptSearch, QueryRequest, QueryResponse, answer_request,
};
use lumeter::source::process::PidChecker;
use rusqlite::{Connection, OpenFlags};

const CEILING: Duration = Duration::from_millis(100);
const WARMUPS: usize = 2;
const RUNS: usize = 20;
const SCALES: [u32; 2] = [1, 3];
const HEAVY_PAGE_SIZE: usize = 50;
const TABS: [HeavyTab; 3] = [HeavyTab::Projects, HeavyTab::Sessions, HeavyTab::Turns];
const SORTS: [HeavySort; 8] = [
    HeavySort::Cost,
    HeavySort::UsageTotal,
    HeavySort::UsageInput,
    HeavySort::UsageOutput,
    HeavySort::UsageCacheRead,
    HeavySort::UsageCacheWrite,
    HeavySort::ActiveDuration,
    HeavySort::Duration,
];

struct AlwaysRunning;

impl PidChecker for AlwaysRunning {
    fn is_alive(&self, _pid: u32, _proc_start: Option<u64>) -> bool {
        true
    }
}

struct Case {
    label: String,
    request: QueryRequest,
    hide: bool,
}

struct Targets {
    session: String,
    turn: (String, String),
    project: String,
}

struct Timing {
    p50: Duration,
    p95: Duration,
}

struct ScaleRun {
    scale: u32,
    shape: Shape,
    timings: Vec<Timing>,
}

pub fn run(args: &[String]) {
    if cfg!(debug_assertions) {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let status = Command::new(cargo)
            .args([
                "run",
                "--quiet",
                "--release",
                "--package",
                "xtask",
                "--",
                "query-timing",
            ])
            .args(args)
            .status();
        exit(status.ok().and_then(|s| s.code()).unwrap_or(1));
    }

    let rebuild = args.iter().any(|a| a == "--rebuild");
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let only = value("--only");
    let scales: Vec<u32> = value("--scale")
        .and_then(|s| s.parse().ok())
        .map_or_else(|| SCALES.to_vec(), |scale| vec![scale]);
    let root = fake_index_root();
    let now = fakeindex::end_instant().with_timezone(&Local);

    let mut runs = Vec::new();
    let mut labels = Vec::new();
    for &scale in &scales {
        let (scale_labels, run) = time_scale(&root, scale, rebuild, only.as_deref(), now);
        labels = scale_labels;
        runs.push(run);
    }

    let report = report(&labels, &runs);
    println!("{report}");
    if only.is_none() && scales.len() == SCALES.len() {
        let report_path = root.join("query-timing.md");
        if let Err(err) = std::fs::write(&report_path, &report) {
            fail(&err);
        }
        println!("Report written to {}", report_path.display());
    }

    let over = runs
        .iter()
        .filter(|run| run.scale == 1)
        .flat_map(|run| run.timings.iter())
        .filter(|t| t.p95 > CEILING)
        .count();
    if over > 0 {
        eprintln!("{over} queries are over {} ms at 1x", CEILING.as_millis());
        exit(1);
    }
}

fn fake_index_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        .join("target")
        .join("fakeindex")
}

pub fn p95_at_1x() -> Vec<(String, Duration)> {
    let now = fakeindex::end_instant().with_timezone(&Local);
    let (labels, run) = time_scale(&fake_index_root(), 1, false, None, now);
    labels
        .into_iter()
        .zip(run.timings.iter().map(|timing| timing.p95))
        .collect()
}

fn time_scale(
    root: &Path,
    scale: u32,
    rebuild: bool,
    only: Option<&str>,
    now: DateTime<Local>,
) -> (Vec<String>, ScaleRun) {
    let out_dir = root.join(format!("{scale}x"));
    let fake = prepare(&out_dir, scale, rebuild);
    let shape = describe(&fake.db_path).unwrap_or_else(|err| fail(&err));
    println!(
        "{scale}x index, {} Live Sessions\n{shape}",
        fake.live_sessions
    );
    let conn = Connection::open_with_flags(
        &fake.db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap_or_else(|err| fail(&err));
    let targets = targets(&conn).unwrap_or_else(|err| fail(&err));
    let mut cases = cases(&fake, &targets, now);
    if let Some(only) = only {
        cases.retain(|c| c.label.contains(only));
    }
    let started = Instant::now();
    let timings: Vec<Timing> = cases.iter().map(|case| time(&conn, case, now)).collect();
    println!(
        "  timed {} queries in {:.0} s\n",
        cases.len(),
        started.elapsed().as_secs_f64()
    );
    let labels = cases.into_iter().map(|c| c.label).collect();
    (
        labels,
        ScaleRun {
            scale,
            shape,
            timings,
        },
    )
}

fn fail(err: &dyn std::fmt::Display) -> ! {
    eprintln!("query-timing: {err:#}");
    exit(1);
}

fn has_current_schema(db_path: &Path) -> bool {
    Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|conn| conn.query_row("PRAGMA user_version;", [], |row| row.get::<_, u32>(0)))
        .is_ok_and(|version| version == lumeter::index::CURRENT_SCHEMA_VERSION)
}

fn prepare(out_dir: &Path, scale: u32, rebuild: bool) -> FakeIndex {
    let db_path = out_dir.join("index.db");
    if !rebuild && db_path.is_file() && has_current_schema(&db_path) {
        return fakeindex::paths(out_dir);
    }
    let started = Instant::now();
    let fake = fakeindex::build(out_dir, scale, DEFAULT_SEED).unwrap_or_else(|err| fail(&err));
    println!(
        "Built the {scale}x index in {:.0} s",
        started.elapsed().as_secs_f64()
    );
    fake
}

fn targets(conn: &Connection) -> rusqlite::Result<Targets> {
    let session = conn.query_row(
        "SELECT session_id FROM turn_aggregates
         WHERE agent = 'Claude Code' AND turn_id NOT LIKE '%:background:%'
         GROUP BY session_id ORDER BY COUNT(DISTINCT turn_id) DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let turn = conn.query_row(
        "SELECT session_id, turn_id FROM turn_aggregates
         WHERE agent = 'Claude Code' AND turn_id NOT LIKE '%:background:%'
         GROUP BY turn_id ORDER BY COUNT(*) DESC LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let project = conn.query_row(
        "SELECT COALESCE(NULLIF(project_root, ''), cwd) AS project FROM turn_aggregates
         WHERE turn_id NOT LIKE '%:background:%'
         GROUP BY project ORDER BY COUNT(DISTINCT turn_id) DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    Ok(Targets {
        session,
        turn,
        project,
    })
}

fn periods(now: DateTime<Local>) -> [(&'static str, PeriodSelection); 4] {
    let end = now.date_naive();
    let start = end - chrono::Days::new(364);
    [
        ("Today", PeriodSelection::Today),
        ("7 days", PeriodSelection::Last7Days),
        ("30 days", PeriodSelection::Last30Days),
        (
            "365 days",
            PeriodSelection::Custom {
                start_date: start.format("%Y-%m-%d").to_string(),
                end_date: end.format("%Y-%m-%d").to_string(),
            },
        ),
    ]
}

fn cases(fake: &FakeIndex, targets: &Targets, now: DateTime<Local>) -> Vec<Case> {
    let mut agent_filter = Filter::default();
    agent_filter.toggle(FilterGroup::Agent, "Claude Code");
    let passes = [
        ("", Filter::default(), false),
        (" · Agent Filter", agent_filter, false),
        (" · Hide", Filter::default(), true),
    ];
    let periods = periods(now);
    let year = periods[3].1.clone();
    let claude_dirs = vec![fake.claude_dir.clone()];

    let mut cases = Vec::new();
    for (suffix, filter, hide) in passes {
        let mut push = |label: String, request: QueryRequest| {
            cases.push(Case {
                label: format!("{label}{suffix}"),
                request,
                hide,
            });
        };
        if filter.is_empty() && !hide {
            push("Tray text".to_string(), QueryRequest::TodayCost);
        }
        push(
            "Live".to_string(),
            QueryRequest::Live {
                claude_dirs: claude_dirs.clone(),
                filter: filter.clone(),
            },
        );
        for (name, period) in &periods {
            push(
                format!("History {name}"),
                QueryRequest::History {
                    period: period.clone(),
                    filter: filter.clone(),
                },
            );
        }
        for (name, period) in &periods {
            for tab in TABS {
                for sort in SORTS {
                    push(
                        format!("Heavy {name} {} by {sort:?}", tab.label()),
                        heavy(tab, period.clone(), sort, filter.clone(), None),
                    );
                }
            }
        }
        push(
            "Drawer: Session with most Turns, 365 days".to_string(),
            QueryRequest::Detail {
                query: DetailQuery {
                    target: DetailTarget::Session {
                        session_id: targets.session.clone(),
                    },
                    period: Some(year.clone()),
                    filter: filter.clone(),
                },
                claude_dirs: claude_dirs.clone(),
            },
        );
        push(
            "Drawer: Turn with most rows, 365 days".to_string(),
            QueryRequest::Detail {
                query: DetailQuery {
                    target: DetailTarget::Turn {
                        session_id: targets.turn.0.clone(),
                        turn_id: targets.turn.1.clone(),
                    },
                    period: Some(year.clone()),
                    filter: filter.clone(),
                },
                claude_dirs: claude_dirs.clone(),
            },
        );
        let mut project_filter = filter.clone();
        project_filter.toggle(FilterGroup::Project, &targets.project);
        push(
            "Heavy 365 days Sessions, Project with most Turns".to_string(),
            heavy(
                HeavyTab::Sessions,
                year.clone(),
                HeavySort::Cost,
                project_filter,
                None,
            ),
        );
        push(
            format!("Prompt search \"{}\", 365 days", fakeindex::SEARCH_WORD),
            heavy(
                HeavyTab::Turns,
                year.clone(),
                HeavySort::Cost,
                filter,
                PromptSearch::new(fakeindex::SEARCH_WORD),
            ),
        );
    }
    cases
}

fn heavy(
    tab: HeavyTab,
    period: PeriodSelection,
    sort: HeavySort,
    filter: Filter,
    search: Option<PromptSearch>,
) -> QueryRequest {
    QueryRequest::Heavy(HeavyQuery {
        tab,
        period,
        sort,
        limit: HEAVY_PAGE_SIZE,
        filter,
        search,
    })
}

fn time(conn: &Connection, case: &Case, now: DateTime<Local>) -> Timing {
    let table = PriceTable::embedded();
    let mut samples = Vec::with_capacity(RUNS);
    for run in 0..WARMUPS + RUNS {
        let started = Instant::now();
        let response = answer_request(
            conn,
            table,
            &AlwaysRunning,
            case.request.clone(),
            case.hide,
            now,
        );
        let elapsed = started.elapsed();
        let answered = match &response {
            Some(QueryResponse::Detail(detail)) => detail.snapshot.is_some(),
            Some(_) => true,
            None => false,
        };
        if !answered {
            fail(&format!("{} returned nothing", case.label));
        }
        if run >= WARMUPS {
            samples.push(elapsed);
        }
    }
    samples.sort_unstable();
    Timing {
        p50: samples[samples.len() / 2],
        p95: samples[(samples.len() * 95).div_ceil(100) - 1],
    }
}

fn millis(duration: Duration) -> String {
    format!("{:.1}", duration.as_secs_f64() * 1_000.0)
}

fn report(labels: &[String], runs: &[ScaleRun]) -> String {
    let mut out = String::new();
    let mut header = String::from("| Query |");
    let mut rule = String::from("|---|");
    for run in runs {
        let _ = write!(header, " {0}x p50 ms | {0}x p95 ms |", run.scale);
        rule.push_str("---:|---:|");
    }
    let _ = writeln!(out, "{header} 1x vs {} ms |", CEILING.as_millis());
    let _ = writeln!(out, "{rule}---|");
    for (index, label) in labels.iter().enumerate() {
        let mut line = format!("| {label} |");
        for run in runs {
            let timing = &run.timings[index];
            let _ = write!(line, " {} | {} |", millis(timing.p50), millis(timing.p95));
        }
        let verdict = runs.iter().find(|run| run.scale == 1).map_or("-", |run| {
            if run.timings[index].p95 > CEILING {
                "over"
            } else {
                "ok"
            }
        });
        let _ = writeln!(out, "{line} {verdict} |");
    }
    let _ = writeln!(out);
    for run in runs {
        let sizes = &run.shape.sizes;
        #[allow(clippy::cast_precision_loss)]
        let mb = |bytes: u64| bytes as f64 / 1_048_576.0;
        let _ = writeln!(
            out,
            "{}x size: {:.1} MB (ceiling 50 MB), journal {:.1} MB, aggregates {:.1} MB, day rows {:.1} MB, other {:.1} MB; aggregates and day rows grow {:.2} MB a month (ceiling 5 MB)",
            run.scale,
            mb(sizes.file),
            mb(sizes.journal),
            mb(sizes.aggregates),
            mb(sizes.day_rows),
            mb(sizes.other()),
            mb(sizes.aggregate_growth_per_month())
        );
    }
    out
}
