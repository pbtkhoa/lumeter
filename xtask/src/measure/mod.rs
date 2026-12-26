mod app;
mod budget;
mod home;
mod mac;
mod scenarios;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub use app::megabytes;
pub use budget::ceiling;
use scenarios::{Bench, Outcome};

const USAGE: &str = "Usage: cargo xtask measure <phase>... [--runs N] [--size reference|ci] [--minutes M] [--hours H] [--lumeter PATH]\n\
Phases: auto (sizes scan reread launch write rest replay otel queries), windows, leak24h, report,\n\
or any single phase: sizes scan reread launch write rest replay otel queries\n\
--lumeter measures a built binary, such as the one in a draft release; its sizes are checked by the release job,\n\
and queries times the query code of this checkout";
const AUTO: [&str; 9] = [
    "sizes", "scan", "reread", "launch", "write", "rest", "replay", "otel", "queries",
];

const FLAGS: [&str; 5] = ["--runs", "--size", "--minutes", "--hours", "--lumeter"];

type Scenario = fn(&Bench, usize) -> Result<Outcome>;

struct Options {
    phases: Vec<String>,
    runs: usize,
    size: String,
    minutes: f64,
    hours: f64,
    lumeter: Option<PathBuf>,
}

fn refuse_malformed_flags(args: &[String]) -> Result<()> {
    for (index, arg) in args.iter().enumerate() {
        if !arg.starts_with("--") {
            continue;
        }
        if !FLAGS.contains(&arg.as_str()) {
            bail!("unknown option {arg}");
        }
        if args
            .get(index + 1)
            .is_none_or(|value| value.is_empty() || value.starts_with("--"))
        {
            bail!("{arg} needs a value");
        }
    }
    Ok(())
}

fn build_name(size: &str, lumeter: Option<&Path>) -> Result<String> {
    let Some(lumeter) = lumeter else {
        return Ok(size.to_string());
    };
    let output = Command::new("shasum")
        .args(["-a", "256"])
        .arg(lumeter)
        .output()?;
    let digest = String::from_utf8_lossy(&output.stdout);
    let Some(short) = digest.get(..12).filter(|_| output.status.success()) else {
        bail!("could not hash {}", lumeter.display());
    };
    Ok(format!("{size}-{short}"))
}

fn options(args: &[String]) -> Result<Options> {
    refuse_malformed_flags(args)?;
    let value = |flag: &str| {
        args.iter()
            .position(|arg| arg == flag)
            .and_then(|index| args.get(index + 1))
            .cloned()
    };
    let lumeter = value("--lumeter").map(PathBuf::from);
    let mut phases = Vec::new();
    let mut skip = false;
    for arg in args {
        if skip {
            skip = false;
            continue;
        }
        if arg.starts_with("--") {
            skip = true;
            continue;
        }
        if arg == "auto" {
            phases.extend(
                AUTO.iter()
                    .filter(|phase| lumeter.is_none() || **phase != "sizes")
                    .map(ToString::to_string),
            );
        } else if arg == "sizes" && lumeter.is_some() {
            bail!("the release job checks the sizes of a given binary");
        } else {
            phases.push(arg.clone());
        }
    }
    if phases.is_empty() {
        bail!("no phase given");
    }
    Ok(Options {
        phases,
        runs: value("--runs").map_or(Ok(3), |runs| runs.parse())?,
        size: value("--size").unwrap_or_else(|| "reference".to_string()),
        minutes: value("--minutes").map_or(Ok(10.0), |minutes| minutes.parse())?,
        hours: value("--hours").map_or(Ok(24.0), |hours| hours.parse())?,
        lumeter,
    })
}

fn scenario(phase: &str) -> Option<Scenario> {
    Some(match phase {
        "sizes" => scenarios::sizes,
        "scan" => scenarios::scan,
        "reread" => scenarios::reread,
        "launch" => scenarios::launch,
        "write" => scenarios::write,
        "rest" => scenarios::rest,
        "replay" => scenarios::replay,
        "otel" => scenarios::otel,
        "queries" => scenarios::queries,
        "windows" => scenarios::windows,
        _ => return None,
    })
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn reexec_in_release(args: &[String]) -> ! {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = Command::new(cargo)
        .args([
            "run",
            "--quiet",
            "--release",
            "--package",
            "xtask",
            "--",
            "measure",
        ])
        .args(args)
        .status();
    exit(status.ok().and_then(|status| status.code()).unwrap_or(1));
}

fn build_release() -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = Command::new(cargo)
        .current_dir(workspace())
        .args([
            "build",
            "--release",
            "--package",
            "lumeter",
            "--package",
            "fakelog",
            "--package",
            "replay",
        ])
        .status()?;
    if !status.success() {
        bail!("release build failed");
    }
    Ok(())
}

struct Results {
    path: PathBuf,
    value: Value,
}

impl Results {
    fn load(path: PathBuf) -> Self {
        let value = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| json!({ "rows": {}, "details": {} }));
        Self { path, value }
    }

    fn rows(&self) -> BTreeMap<String, Vec<f64>> {
        let rows: BTreeMap<String, Vec<Option<f64>>> =
            serde_json::from_value(self.value["rows"].clone()).unwrap_or_default();
        rows.into_iter()
            .map(|(id, values)| (id, values.into_iter().flatten().collect()))
            .collect()
    }

    fn record(&mut self, phase: &str, rows: &BTreeMap<String, Vec<f64>>, details: &[Value]) {
        for (id, values) in rows {
            self.value["rows"][id] = json!(values);
        }
        self.value["details"][phase] = json!(details);
        self.value["conditions"] = conditions();
        self.save();
    }

    fn save(&self) {
        if let Ok(text) = serde_json::to_string_pretty(&self.value) {
            let _ = std::fs::write(&self.path, text);
        }
    }
}

fn command_text(program: &str, args: &[&str]) -> String {
    Command::new(program).args(args).output().map_or_else(
        |_| String::new(),
        |output| String::from_utf8_lossy(&output.stdout).trim().to_string(),
    )
}

fn conditions() -> Value {
    let main = mac::main_display();
    json!({
        "machine": command_text("sysctl", &["-n", "hw.model"]),
        "cpu": command_text("sysctl", &["-n", "machdep.cpu.brand_string"]),
        "memory_gb": command_text("sysctl", &["-n", "hw.memsize"]).parse::<u64>().unwrap_or(0) / (1 << 30),
        "macos": command_text("sw_vers", &["-productVersion"]),
        "displays": mac::displays().len(),
        "main_display_points": [main.size.width, main.size.height],
        "cache": "warm",
        "updated": chrono::Local::now().to_rfc3339(),
    })
}

fn report(results: &Results, name: &str, root: &Path) -> String {
    let table = budget::table(&results.rows());
    let path = root.join(format!("report-{name}.md"));
    let _ = std::fs::write(&path, &table);
    table
}

fn run_phase(bench: &Bench, phase: &str, runs: usize, results: &mut Results) -> Result<()> {
    let scenario = scenario(phase).with_context(|| format!("unknown phase {phase}"))?;
    let runs = if phase == "sizes" { 1 } else { runs };
    if phase == "windows" {
        println!(
            "Hands off the mouse and keyboard: the windows phase clicks Lumeter's tray icon and takes about {:.0} minutes a run.",
            bench.minutes * 2.0 + 8.0
        );
    }
    let mut rows: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut details = Vec::new();
    for run in 1..=runs {
        println!("{phase} run {run} of {runs}");
        let outcome = scenario(bench, run).with_context(|| format!("{phase} run {run}"))?;
        for (id, value) in &outcome.rows {
            if value.is_finite() {
                println!("  {id}: {value:.3}");
                rows.entry((*id).to_string()).or_default().push(*value);
            } else {
                println!("  {id}: not measured");
            }
        }
        details.push(outcome.detail);
        results.record(phase, &rows, &details);
    }
    Ok(())
}

fn measure(options: &Options) -> Result<()> {
    build_release()?;
    let target = workspace().join("target");
    let root = target.join("measure");
    std::fs::create_dir_all(&root)?;
    let mut tools = home::Tools::in_release(&target);
    if let Some(lumeter) = &options.lumeter {
        tools.lumeter = lumeter
            .canonicalize()
            .with_context(|| format!("finding {}", lumeter.display()))?;
        println!("Measuring {}", tools.lumeter.display());
    }
    let name = build_name(&options.size, options.lumeter.as_deref())?;
    let mut results = Results::load(root.join(format!("results-{name}.json")));
    let only_report = options.phases.iter().all(|phase| phase == "report");
    if only_report {
        println!("{}", report(&results, &name, &root));
        return Ok(());
    }
    let pristine = home::pristine(&tools, &root, &options.size)?;
    let work = root.join(format!("work-{name}"));
    std::fs::create_dir_all(&work)?;
    let bench = Bench {
        tools: &tools,
        pristine: &pristine,
        work: &work,
        minutes: options.minutes,
    };
    for phase in &options.phases {
        match phase.as_str() {
            "report" => {}
            "leak24h" => {
                let detail_path = root.join(format!("leak24h-{name}.json"));
                let outcome = scenarios::leak_24h(&bench, options.hours, |detail| {
                    let _ = std::fs::write(&detail_path, detail.to_string());
                })?;
                let mut rows = BTreeMap::new();
                for (id, value) in &outcome.rows {
                    rows.entry((*id).to_string())
                        .or_insert_with(Vec::new)
                        .push(*value);
                }
                results.record(
                    "leak24h",
                    &rows,
                    &[json!({ "hours": options.hours, "growth": rows.get("leak_24h") })],
                );
            }
            other => run_phase(&bench, other, options.runs, &mut results)?,
        }
    }
    println!("{}", report(&results, &name, &root));
    Ok(())
}

pub fn run(args: &[String]) {
    if cfg!(debug_assertions) {
        reexec_in_release(args);
    }
    let options = match options(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("measure: {error}\n{USAGE}");
            exit(2);
        }
    };
    if let Err(error) = measure(&options) {
        eprintln!("measure: {error:#}");
        exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Options {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        options(&args).expect("valid options")
    }

    fn refusal(args: &[&str]) -> String {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        options(&args).err().expect("refused options").to_string()
    }

    #[test]
    fn auto_on_a_given_binary_leaves_the_sizes_to_the_release_job() {
        let options = parsed(&["auto", "--lumeter", "/draft/lumeter"]);
        assert_eq!(
            options.lumeter.as_deref(),
            Some(Path::new("/draft/lumeter"))
        );
        assert!(!options.phases.iter().any(|phase| phase == "sizes"));
        assert!(options.phases.iter().any(|phase| phase == "scan"));
    }

    #[test]
    fn auto_on_the_local_build_measures_the_sizes() {
        let options = parsed(&["auto"]);
        assert_eq!(options.lumeter, None);
        assert_eq!(options.phases, AUTO);
    }

    #[test]
    fn a_malformed_option_is_refused_instead_of_measuring_the_local_build() {
        assert_eq!(refusal(&["auto", "--lumeter"]), "--lumeter needs a value");
        assert_eq!(
            refusal(&["auto", "--lumeter", "--runs", "1"]),
            "--lumeter needs a value"
        );
        assert_eq!(
            refusal(&["auto", "--lumeter=/draft/lumeter"]),
            "unknown option --lumeter=/draft/lumeter"
        );
    }

    #[test]
    fn asking_for_the_sizes_of_a_given_binary_is_refused() {
        assert_eq!(
            refusal(&["sizes", "--lumeter", "/draft/lumeter"]),
            "the release job checks the sizes of a given binary"
        );
    }

    #[test]
    fn each_given_binary_keeps_its_results_apart() {
        let folder = tempfile::tempdir().expect("temp folder");
        let first = folder.path().join("first");
        let second = folder.path().join("second");
        std::fs::write(&first, "draft 1").expect("write first");
        std::fs::write(&second, "draft 2").expect("write second");

        let local = build_name("reference", None).expect("local name");
        let first = build_name("reference", Some(&first)).expect("first name");
        let second = build_name("reference", Some(&second)).expect("second name");

        assert_eq!(local, "reference");
        assert!(first.starts_with("reference-"));
        assert_ne!(first, second);
    }
}
