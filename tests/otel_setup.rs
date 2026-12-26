use std::fs;
use std::path::{Path, PathBuf};

use lumeter::otel::setup::{
    OtelLine, OtelPlan, OtelRefusal, OtelSetupError, OtelSetupPaths, plan_otel, turn_off_otel,
    turn_on_otel,
};
use lumeter::settings::SettingsFile;
use serde_json::{Value, json};
use tempfile::TempDir;

const NOW_MS: i64 = 1_765_000_000_000;

struct Sandbox {
    home: TempDir,
    claude_dir: PathBuf,
    setup: OtelSetupPaths,
}

impl Sandbox {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let claude_dir = home.path().join(".claude");
        fs::create_dir_all(&claude_dir).unwrap();
        let setup = OtelSetupPaths {
            managed_dir: home.path().join("managed"),
            backup_dir: home.path().join("lumeter").join("otel-backups"),
        };
        Self {
            home,
            claude_dir,
            setup,
        }
    }

    fn settings_json(&self) -> PathBuf {
        self.claude_dir.join("settings.json")
    }

    fn write_settings_json(&self, contents: &str) {
        fs::write(self.settings_json(), contents).unwrap();
    }

    fn read_settings_json(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.settings_json()).unwrap()).unwrap()
    }

    fn lumeter_settings(&self) -> SettingsFile {
        SettingsFile::load(&self.app_dir())
    }

    fn app_dir(&self) -> PathBuf {
        self.home.path().join("lumeter")
    }

    fn backups(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.setup.backup_dir) else {
            return Vec::new();
        };
        entries.map(|entry| entry.unwrap().path()).collect()
    }
}

fn env_keys(settings: &Value) -> Vec<String> {
    settings["env"]
        .as_object()
        .map_or_else(Vec::new, |env| env.keys().cloned().collect())
}

fn shown_lines(sandbox: &Sandbox) -> Vec<OtelLine> {
    match plan_otel(&sandbox.claude_dir, &sandbox.setup) {
        OtelPlan::Add(lines) => lines,
        OtelPlan::Refused(_) => Vec::new(),
    }
}

fn turn_on_as_shown(settings: &mut SettingsFile, sandbox: &Sandbox) -> Result<(), OtelSetupError> {
    let shown = shown_lines(sandbox);
    turn_on_otel(
        settings,
        &sandbox.claude_dir,
        &sandbox.setup,
        &shown,
        NOW_MS,
    )
}

fn plan_lines(folder: &Path, setup: &OtelSetupPaths) -> Vec<String> {
    match plan_otel(folder, setup) {
        OtelPlan::Add(lines) => lines.iter().map(OtelLine::json).collect(),
        OtelPlan::Refused(refusal) => panic!("expected a plan, got {refusal:?}"),
    }
}

#[test]
fn turning_on_backs_up_settings_then_adds_only_lumeter_keys_and_records_them() {
    let sandbox = Sandbox::new();
    let original = "{\n  \"model\": \"opus\",\n  \"env\": {\n    \"CLAUDE_CODE_AUTO_COMPACT_WINDOW\": \"200000\"\n  },\n  \"theme\": \"dark\"\n}\n";
    sandbox.write_settings_json(original);

    assert_eq!(
        plan_lines(&sandbox.claude_dir, &sandbox.setup),
        vec![
            "\"CLAUDE_CODE_ENABLE_TELEMETRY\": \"1\"",
            "\"OTEL_LOGS_EXPORTER\": \"otlp\"",
            "\"OTEL_EXPORTER_OTLP_LOGS_PROTOCOL\": \"http/json\"",
            "\"OTEL_EXPORTER_OTLP_LOGS_ENDPOINT\": \"http://127.0.0.1:24318/v1/logs\"",
        ]
    );

    let mut settings = sandbox.lumeter_settings();
    turn_on_as_shown(&mut settings, &sandbox).unwrap();

    let after = sandbox.read_settings_json();
    assert_eq!(after["model"], json!("opus"));
    assert_eq!(after["theme"], json!("dark"));
    assert_eq!(
        env_keys(&after),
        vec![
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
            "CLAUDE_CODE_ENABLE_TELEMETRY",
            "OTEL_LOGS_EXPORTER",
            "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL",
            "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
        ]
    );
    assert_eq!(
        after["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"],
        json!("200000")
    );
    assert_eq!(
        after["env"]["OTEL_EXPORTER_OTLP_LOGS_ENDPOINT"],
        json!("http://127.0.0.1:24318/v1/logs")
    );
    assert_eq!(
        after["env"]["OTEL_EXPORTER_OTLP_LOGS_PROTOCOL"],
        json!("http/json")
    );

    let backups = sandbox.backups();
    assert_eq!(backups.len(), 1);
    assert_eq!(fs::read_to_string(&backups[0]).unwrap(), original);
    assert!(!sandbox.claude_dir.join("settings.json.bak").exists());
    assert_eq!(fs::read_dir(&sandbox.claude_dir).unwrap().count(), 1);

    let recorded = sandbox.lumeter_settings();
    let record = &recorded.settings().otel_folders;
    assert_eq!(record.len(), 1);
    assert_eq!(record[0].path, sandbox.claude_dir);
    assert_eq!(
        record[0].keys,
        vec![
            "CLAUDE_CODE_ENABLE_TELEMETRY",
            "OTEL_LOGS_EXPORTER",
            "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL",
            "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
        ]
    );
}

#[test]
fn turning_on_refuses_when_settings_already_export_otel_elsewhere() {
    let sandbox = Sandbox::new();
    let original = "{\n  \"env\": {\n    \"CLAUDE_CODE_ENABLE_TELEMETRY\": \"1\",\n    \"OTEL_LOGS_EXPORTER\": \"otlp\",\n    \"OTEL_EXPORTER_OTLP_ENDPOINT\": \"https://otel.corp.example:4318\"\n  }\n}\n";
    sandbox.write_settings_json(original);

    let refusal = OtelRefusal::SendsElsewhere {
        endpoint: "https://otel.corp.example:4318".to_string(),
    };
    assert_eq!(
        plan_otel(&sandbox.claude_dir, &sandbox.setup),
        OtelPlan::Refused(refusal.clone())
    );
    assert_eq!(
        refusal.fact(),
        "settings.json already sends OTEL to https://otel.corp.example:4318"
    );

    let mut settings = sandbox.lumeter_settings();
    let result = turn_on_as_shown(&mut settings, &sandbox);
    assert!(matches!(result, Err(OtelSetupError::Refused(found)) if found == refusal));
    assert_eq!(
        fs::read_to_string(sandbox.settings_json()).unwrap(),
        original
    );
    assert_eq!(sandbox.backups().len(), 0);
    assert_eq!(sandbox.lumeter_settings().settings().otel_folders.len(), 0);
}

#[test]
fn turning_on_refuses_when_only_a_metrics_exporter_is_set() {
    let sandbox = Sandbox::new();
    sandbox.write_settings_json("{\"env\":{\"OTEL_METRICS_EXPORTER\":\"prometheus\"}}");
    assert_eq!(
        plan_otel(&sandbox.claude_dir, &sandbox.setup),
        OtelPlan::Refused(OtelRefusal::SetsExporter {
            key: "OTEL_METRICS_EXPORTER".to_string(),
        })
    );
}

#[test]
fn turning_on_refuses_when_a_managed_setting_fixes_the_endpoint() {
    let sandbox = Sandbox::new();
    let original = "{\"model\": \"opus\"}";
    sandbox.write_settings_json(original);
    let drop_in = sandbox.setup.managed_dir.join("managed-settings.d");
    fs::create_dir_all(&drop_in).unwrap();
    fs::write(
        drop_in.join("10-telemetry.json"),
        "{\"env\":{\"CLAUDE_CODE_ENABLE_TELEMETRY\":\"1\",\"OTEL_EXPORTER_OTLP_ENDPOINT\":\"https://otel.corp.example\"}}",
    )
    .unwrap();

    assert_eq!(
        plan_otel(&sandbox.claude_dir, &sandbox.setup),
        OtelPlan::Refused(OtelRefusal::ManagedEndpoint)
    );
    let mut settings = sandbox.lumeter_settings();
    let result = turn_on_as_shown(&mut settings, &sandbox);
    assert!(matches!(
        result,
        Err(OtelSetupError::Refused(OtelRefusal::ManagedEndpoint))
    ));
    assert_eq!(
        fs::read_to_string(sandbox.settings_json()).unwrap(),
        original
    );
    assert_eq!(sandbox.backups().len(), 0);
    assert_eq!(sandbox.lumeter_settings().settings().otel_folders.len(), 0);
}

#[test]
fn a_managed_file_without_otel_keys_leaves_the_option_available() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(&sandbox.setup.managed_dir).unwrap();
    fs::write(
        sandbox.setup.managed_dir.join("managed-settings.json"),
        "{\"permissions\":{\"deny\":[\"Bash(rm:*)\"]}}",
    )
    .unwrap();
    assert!(matches!(
        plan_otel(&sandbox.claude_dir, &sandbox.setup),
        OtelPlan::Add(_)
    ));
}

#[test]
fn turning_off_removes_exactly_the_added_keys_and_restores_the_file() {
    let sandbox = Sandbox::new();
    let original = "{\n  \"model\": \"opus\",\n  \"env\": {\n    \"CLAUDE_CODE_AUTO_COMPACT_WINDOW\": \"200000\"\n  },\n  \"theme\": \"dark\"\n}\n";
    sandbox.write_settings_json(original);
    let mut settings = sandbox.lumeter_settings();
    turn_on_as_shown(&mut settings, &sandbox).unwrap();

    let mut settings = sandbox.lumeter_settings();
    turn_off_otel(&mut settings, &sandbox.claude_dir).unwrap();

    assert_eq!(
        fs::read_to_string(sandbox.settings_json()).unwrap(),
        original
    );
    assert_eq!(sandbox.lumeter_settings().settings().otel_folders.len(), 0);
}

#[test]
fn turning_off_after_the_user_edited_other_keys_keeps_their_edits() {
    let sandbox = Sandbox::new();
    sandbox.write_settings_json(
        "{\n  \"env\": {\n    \"CLAUDE_CODE_ENABLE_TELEMETRY\": \"1\"\n  }\n}\n",
    );
    let mut settings = sandbox.lumeter_settings();
    turn_on_as_shown(&mut settings, &sandbox).unwrap();
    assert_eq!(
        sandbox.lumeter_settings().settings().otel_folders[0].keys,
        vec![
            "OTEL_LOGS_EXPORTER",
            "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL",
            "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
        ]
    );

    let mut edited = sandbox.read_settings_json();
    edited["model"] = json!("sonnet");
    edited["env"]["MAX_THINKING_TOKENS"] = json!("8000");
    edited["env"]
        .as_object_mut()
        .unwrap()
        .remove("CLAUDE_CODE_AUTO_COMPACT_WINDOW");
    sandbox.write_settings_json(&serde_json::to_string_pretty(&edited).unwrap());

    let mut settings = sandbox.lumeter_settings();
    turn_off_otel(&mut settings, &sandbox.claude_dir).unwrap();

    let after = sandbox.read_settings_json();
    assert_eq!(
        after,
        json!({
            "env": {
                "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
                "MAX_THINKING_TOKENS": "8000"
            },
            "model": "sonnet"
        })
    );
    assert_eq!(
        env_keys(&after),
        vec!["CLAUDE_CODE_ENABLE_TELEMETRY", "MAX_THINKING_TOKENS"]
    );
    assert_eq!(sandbox.lumeter_settings().settings().otel_folders.len(), 0);
}

#[test]
fn turning_on_without_a_settings_file_creates_one_and_turning_off_removes_it() {
    let sandbox = Sandbox::new();
    let mut settings = sandbox.lumeter_settings();
    turn_on_as_shown(&mut settings, &sandbox).unwrap();
    assert_eq!(env_keys(&sandbox.read_settings_json()).len(), 4);
    assert_eq!(sandbox.backups().len(), 0);

    let mut settings = sandbox.lumeter_settings();
    turn_off_otel(&mut settings, &sandbox.claude_dir).unwrap();
    assert!(!sandbox.settings_json().exists());
}

#[cfg(unix)]
#[test]
fn turning_on_writes_through_a_symlinked_settings_file() {
    let sandbox = Sandbox::new();
    let dotfiles = sandbox.home.path().join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    let real = dotfiles.join("claude-settings.json");
    fs::write(&real, "{\"model\": \"opus\"}").unwrap();
    std::os::unix::fs::symlink(&real, sandbox.settings_json()).unwrap();

    let mut settings = sandbox.lumeter_settings();
    turn_on_as_shown(&mut settings, &sandbox).unwrap();

    assert!(
        fs::symlink_metadata(sandbox.settings_json())
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(env_keys(&sandbox.read_settings_json()).len(), 4);
}

#[test]
fn turning_on_refuses_when_the_file_changed_since_the_lines_were_shown() {
    let sandbox = Sandbox::new();
    sandbox.write_settings_json("{\"env\":{\"CLAUDE_CODE_ENABLE_TELEMETRY\":\"1\"}}");
    let shown = shown_lines(&sandbox);
    assert_eq!(shown.len(), 3);

    let edited = "{\"env\":{}}";
    sandbox.write_settings_json(edited);
    let mut settings = sandbox.lumeter_settings();
    let result = turn_on_otel(
        &mut settings,
        &sandbox.claude_dir,
        &sandbox.setup,
        &shown,
        NOW_MS,
    );

    match result {
        Err(OtelSetupError::Changed(OtelPlan::Add(lines))) => assert_eq!(lines.len(), 4),
        other => panic!("expected a changed plan, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(sandbox.settings_json()).unwrap(), edited);
    assert_eq!(sandbox.backups().len(), 0);
    assert_eq!(sandbox.lumeter_settings().settings().otel_folders.len(), 0);
}

#[test]
fn lumeter_keys_left_in_the_file_are_taken_back_not_refused() {
    let sandbox = Sandbox::new();
    sandbox.write_settings_json(
        "{\"env\":{\"CLAUDE_CODE_ENABLE_TELEMETRY\":\"1\",\"OTEL_LOGS_EXPORTER\":\"otlp\",\"OTEL_EXPORTER_OTLP_LOGS_PROTOCOL\":\"http/json\",\"OTEL_EXPORTER_OTLP_LOGS_ENDPOINT\":\"http://127.0.0.1:24318/v1/logs\"}}",
    );
    assert_eq!(
        plan_lines(&sandbox.claude_dir, &sandbox.setup),
        vec![
            "\"OTEL_LOGS_EXPORTER\": \"otlp\"",
            "\"OTEL_EXPORTER_OTLP_LOGS_PROTOCOL\": \"http/json\"",
            "\"OTEL_EXPORTER_OTLP_LOGS_ENDPOINT\": \"http://127.0.0.1:24318/v1/logs\"",
        ]
    );
    let mut settings = sandbox.lumeter_settings();
    turn_on_as_shown(&mut settings, &sandbox).unwrap();
    let mut settings = sandbox.lumeter_settings();
    turn_off_otel(&mut settings, &sandbox.claude_dir).unwrap();
    assert_eq!(
        sandbox.read_settings_json(),
        json!({"env": {"CLAUDE_CODE_ENABLE_TELEMETRY": "1"}})
    );
}

#[test]
fn turning_off_keeps_a_lumeter_key_whose_value_the_user_changed() {
    let sandbox = Sandbox::new();
    sandbox.write_settings_json("{\"model\":\"opus\"}");
    let mut settings = sandbox.lumeter_settings();
    turn_on_as_shown(&mut settings, &sandbox).unwrap();

    let mut edited = sandbox.read_settings_json();
    edited["env"]["OTEL_EXPORTER_OTLP_LOGS_ENDPOINT"] = json!("https://collector.example/v1/logs");
    sandbox.write_settings_json(&serde_json::to_string_pretty(&edited).unwrap());

    let mut settings = sandbox.lumeter_settings();
    turn_off_otel(&mut settings, &sandbox.claude_dir).unwrap();
    assert_eq!(
        sandbox.read_settings_json(),
        json!({
            "model": "opus",
            "env": {"OTEL_EXPORTER_OTLP_LOGS_ENDPOINT": "https://collector.example/v1/logs"}
        })
    );
    assert_eq!(sandbox.lumeter_settings().settings().otel_folders.len(), 0);
}

#[test]
fn a_managed_file_that_cannot_be_read_or_sets_a_headers_helper_fixes_the_endpoint() {
    for contents in [
        "{ not json",
        "{\"otelHeadersHelper\": \"/usr/local/bin/otel-headers\"}",
    ] {
        let sandbox = Sandbox::new();
        fs::create_dir_all(&sandbox.setup.managed_dir).unwrap();
        fs::write(
            sandbox.setup.managed_dir.join("managed-settings.json"),
            contents,
        )
        .unwrap();
        assert_eq!(
            plan_otel(&sandbox.claude_dir, &sandbox.setup),
            OtelPlan::Refused(OtelRefusal::ManagedEndpoint),
            "{contents}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_dangling_symlinked_settings_file_is_left_alone() {
    let sandbox = Sandbox::new();
    std::os::unix::fs::symlink(
        sandbox.home.path().join("dotfiles/missing.json"),
        sandbox.settings_json(),
    )
    .unwrap();
    assert_eq!(
        plan_otel(&sandbox.claude_dir, &sandbox.setup),
        OtelPlan::Refused(OtelRefusal::Unreadable)
    );
    let mut settings = sandbox.lumeter_settings();
    assert!(turn_on_as_shown(&mut settings, &sandbox).is_err());
    assert!(
        fs::symlink_metadata(sandbox.settings_json())
            .unwrap()
            .file_type()
            .is_symlink()
    );
}
