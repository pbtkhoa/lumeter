use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thiserror::Error;

use super::{OTEL_HOST, OTEL_LOGS_PATH, OTEL_PORT, OTEL_PROTOCOL};
use crate::platform::Paths;
use crate::settings::{OtelFolder, SettingsFile};

pub const CLAUDE_SETTINGS_FILE: &str = "settings.json";
pub const BACKUP_FOLDER: &str = "otel-backups";
pub const ENABLE_TELEMETRY: &str = "CLAUDE_CODE_ENABLE_TELEMETRY";
pub const LOGS_EXPORTER: &str = "OTEL_LOGS_EXPORTER";
pub const LOGS_PROTOCOL: &str = "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL";
pub const LOGS_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT";

const ENV: &str = "env";
const OTLP_PREFIX: &str = "OTEL_EXPORTER_OTLP_";
const HEADERS_HELPER: &str = "otelHeadersHelper";
const MANAGED_FILE: &str = "managed-settings.json";
const MANAGED_DROP_IN: &str = "managed-settings.d";
const SIGNAL_EXPORTERS: [&str; 2] = ["OTEL_METRICS_EXPORTER", "OTEL_TRACES_EXPORTER"];
const MANAGED_LOCKS: [&str; 7] = [
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
    "OTEL_EXPORTER_OTLP_HEADERS",
    "OTEL_EXPORTER_OTLP_LOGS_HEADERS",
    "OTEL_EXPORTER_OTLP_PROTOCOL",
    "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL",
    "OTEL_LOGS_EXPORTER",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtelSetupPaths {
    pub managed_dir: PathBuf,
    pub backup_dir: PathBuf,
}

impl OtelSetupPaths {
    #[must_use]
    pub fn from_paths(paths: &Paths) -> Self {
        Self {
            managed_dir: paths.claude_managed_dir().to_path_buf(),
            backup_dir: paths.app_dir().join(BACKUP_FOLDER),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtelLine {
    pub key: String,
    pub value: String,
}

impl OtelLine {
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{}: {}",
            Value::String(self.key.clone()),
            Value::String(self.value.clone())
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OtelRefusal {
    ManagedEndpoint,
    SendsElsewhere { endpoint: String },
    SetsExporter { key: String },
    TelemetryOff,
    Unreadable,
}

impl OtelRefusal {
    #[must_use]
    pub fn fact(&self) -> String {
        match self {
            Self::ManagedEndpoint => "A managed setting fixes the OTEL endpoint".to_string(),
            Self::SendsElsewhere { endpoint } => {
                format!("settings.json already sends OTEL to {endpoint}")
            }
            Self::SetsExporter { key } => format!("settings.json already sets {key}"),
            Self::TelemetryOff => "settings.json turns telemetry off".to_string(),
            Self::Unreadable => "settings.json could not be read".to_string(),
        }
    }

    #[must_use]
    pub const fn detail(&self) -> &'static str {
        match self {
            Self::ManagedEndpoint => "Only your admin can change where Claude Code sends OTEL.",
            Self::SendsElsewhere { .. } | Self::SetsExporter { .. } | Self::TelemetryOff => {
                "Lumeter left it alone, so your setup keeps working."
            }
            Self::Unreadable => "It is not valid JSON, so Lumeter left it alone.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OtelPlan {
    Add(Vec<OtelLine>),
    Refused(OtelRefusal),
}

#[derive(Debug, Error)]
pub enum OtelSetupError {
    #[error("{}", .0.fact())]
    Refused(OtelRefusal),
    #[error("settings.json changed after Lumeter showed its lines")]
    Changed(OtelPlan),
    #[error("{0}")]
    Io(#[from] io::Error),
}

#[must_use]
pub fn claude_settings_path(folder: &Path) -> PathBuf {
    folder.join(CLAUDE_SETTINGS_FILE)
}

#[must_use]
pub fn managed_endpoint_fixed(managed_dir: &Path) -> bool {
    managed_files(managed_dir)
        .iter()
        .any(|path| match read_json(path) {
            Ok(None) => false,
            Ok(Some(settings)) => {
                settings.get(HEADERS_HELPER).is_some()
                    || env_of(&settings).is_some_and(|env| {
                        MANAGED_LOCKS.iter().any(|key| env.contains_key(*key))
                            || env.get(ENABLE_TELEMETRY).is_some_and(is_falsy)
                    })
            }
            Err(_) => true,
        })
}

#[must_use]
pub fn plan_otel(folder: &Path, setup: &OtelSetupPaths) -> OtelPlan {
    if managed_endpoint_fixed(&setup.managed_dir) {
        return OtelPlan::Refused(OtelRefusal::ManagedEndpoint);
    }
    match read_settings(folder) {
        Ok((_, contents)) => plan_from(contents.as_deref()),
        Err(_) => OtelPlan::Refused(OtelRefusal::Unreadable),
    }
}

pub fn turn_on_otel(
    settings: &mut SettingsFile,
    folder: &Path,
    setup: &OtelSetupPaths,
    shown: &[OtelLine],
    now_ms: i64,
) -> Result<(), OtelSetupError> {
    if managed_endpoint_fixed(&setup.managed_dir) {
        return Err(OtelSetupError::Refused(OtelRefusal::ManagedEndpoint));
    }
    let (target, original) =
        read_settings(folder).map_err(|_| OtelSetupError::Refused(OtelRefusal::Unreadable))?;
    let lines = match plan_from(original.as_deref()) {
        OtelPlan::Refused(refusal) => return Err(OtelSetupError::Refused(refusal)),
        OtelPlan::Add(lines) if lines != shown => {
            return Err(OtelSetupError::Changed(OtelPlan::Add(lines)));
        }
        OtelPlan::Add(lines) => lines,
    };
    let mut document = match &original {
        Some(contents) => parse_object(contents)?,
        None => Map::new(),
    };
    let created_env = !document.contains_key(ENV);
    let env = document
        .entry(ENV)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or(OtelSetupError::Refused(OtelRefusal::Unreadable))?;
    for line in &lines {
        env.insert(line.key.clone(), Value::String(line.value.clone()));
    }
    if let Some(contents) = &original {
        write_backup(&setup.backup_dir, folder, contents, now_ms)?;
    }

    let record = OtelFolder {
        path: folder.to_path_buf(),
        keys: lines.into_iter().map(|line| line.key).collect(),
        created_env,
        created_file: original.is_none(),
    };
    settings.update(|settings| {
        settings
            .otel_folders
            .retain(|entry| entry.path != record.path);
        settings.otel_folders.push(record);
    })?;
    let written = match read_settings(folder) {
        Ok((_, now)) if now == original => {
            write_document(&target, &document, original.as_deref()).map_err(OtelSetupError::from)
        }
        Ok((_, now)) => Err(OtelSetupError::Changed(plan_from(now.as_deref()))),
        Err(err) => Err(err.into()),
    };
    if written.is_err() {
        let _ =
            settings.update(|settings| settings.otel_folders.retain(|entry| entry.path != folder));
    }
    written
}

pub fn turn_off_otel(settings: &mut SettingsFile, folder: &Path) -> Result<(), OtelSetupError> {
    let Some(record) = settings
        .settings()
        .otel_folders
        .iter()
        .find(|entry| entry.path == folder)
        .cloned()
    else {
        return Ok(());
    };
    remove_otel_keys(&record)?;
    settings.update(|settings| settings.otel_folders.retain(|entry| entry.path != folder))?;
    Ok(())
}

pub fn remove_otel_keys(record: &OtelFolder) -> Result<bool, OtelSetupError> {
    let (target, original) = read_settings(&record.path)?;
    let Some(original) = original else {
        return Ok(false);
    };
    let mut document = parse_object(&original)?;
    let Some(env) = document.get_mut(ENV).and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    let ours: Vec<&String> = record
        .keys
        .iter()
        .filter(|key| {
            env.get(key.as_str())
                .is_some_and(|value| is_lumeter_line(key, value))
        })
        .collect();
    if ours.is_empty() {
        return Ok(false);
    }
    for key in ours {
        env.shift_remove(key.as_str());
    }
    if record.created_env && env.is_empty() {
        document.shift_remove(ENV);
    }
    if record.created_file && document.is_empty() {
        fs::remove_file(&target)?;
        return Ok(true);
    }
    write_document(&target, &document, Some(&original))?;
    Ok(true)
}

fn plan_from(contents: Option<&str>) -> OtelPlan {
    let env = match contents.map(parse_settings) {
        None => None,
        Some(Ok(settings)) => settings.get(ENV).cloned(),
        Some(Err(())) => return OtelPlan::Refused(OtelRefusal::Unreadable),
    };
    let env = env.as_ref().and_then(Value::as_object);
    let mut lines = Vec::new();
    if let Some(env) = env {
        if let Some(refusal) = exporter_in(env) {
            return OtelPlan::Refused(refusal);
        }
        match env.get(ENABLE_TELEMETRY) {
            Some(value) if is_falsy(value) => {
                return OtelPlan::Refused(OtelRefusal::TelemetryOff);
            }
            Some(_) => {}
            None => lines.push(line(ENABLE_TELEMETRY, "1")),
        }
    } else {
        lines.push(line(ENABLE_TELEMETRY, "1"));
    }
    lines.push(line(LOGS_EXPORTER, "otlp"));
    lines.push(line(LOGS_PROTOCOL, OTEL_PROTOCOL));
    lines.push(line(LOGS_ENDPOINT, &lumeter_endpoint()));
    OtelPlan::Add(lines)
}

fn exporter_in(env: &Map<String, Value>) -> Option<OtelRefusal> {
    let foreign: Vec<(&String, &Value)> = env
        .iter()
        .filter(|(key, value)| !is_lumeter_line(key, value))
        .collect();
    if let Some((_, value)) = foreign
        .iter()
        .find(|(key, _)| key.starts_with(OTLP_PREFIX) && key.ends_with("ENDPOINT"))
    {
        return Some(OtelRefusal::SendsElsewhere {
            endpoint: value_text(value),
        });
    }
    let sets = |key: &str| OtelRefusal::SetsExporter {
        key: key.to_string(),
    };
    if let Some((key, _)) = foreign
        .iter()
        .find(|(key, _)| key.as_str() == LOGS_EXPORTER || key.starts_with(OTLP_PREFIX))
    {
        return Some(sets(key));
    }
    SIGNAL_EXPORTERS.iter().find_map(|key| {
        env.get(*key)
            .filter(|value| value_text(value) != "none")
            .map(|_| sets(key))
    })
}

fn is_lumeter_line(key: &str, value: &Value) -> bool {
    let ours = match key {
        ENABLE_TELEMETRY => "1".to_string(),
        LOGS_EXPORTER => "otlp".to_string(),
        LOGS_PROTOCOL => OTEL_PROTOCOL.to_string(),
        LOGS_ENDPOINT => lumeter_endpoint(),
        _ => return false,
    };
    value.as_str() == Some(ours.as_str())
}

fn line(key: &str, value: &str) -> OtelLine {
    OtelLine {
        key: key.to_string(),
        value: value.to_string(),
    }
}

fn lumeter_endpoint() -> String {
    format!("http://{OTEL_HOST}:{OTEL_PORT}{OTEL_LOGS_PATH}")
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn is_falsy(value: &Value) -> bool {
    matches!(
        value_text(value).trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

fn env_of(settings: &Value) -> Option<&Map<String, Value>> {
    settings.get(ENV)?.as_object()
}

fn parse_settings(contents: &str) -> Result<Value, ()> {
    match serde_json::from_str::<Value>(contents) {
        Ok(value) if value.is_object() && value.get(ENV).is_none_or(Value::is_object) => Ok(value),
        _ => Err(()),
    }
}

fn read_json(path: &Path) -> io::Result<Option<Value>> {
    match fs::read_to_string(path) {
        Ok(contents) => parse_settings(&contents)
            .map(Some)
            .map_err(|()| io::Error::other("settings is not a JSON object")),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn read_settings(folder: &Path) -> io::Result<(PathBuf, Option<String>)> {
    let path = claude_settings_path(folder);
    let target = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(&path)?,
        Ok(_) => path,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok((path, None)),
        Err(err) => return Err(err),
    };
    match fs::read_to_string(&target) {
        Ok(contents) => Ok((target, Some(contents))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok((target, None)),
        Err(err) => Err(err),
    }
}

fn parse_object(contents: &str) -> Result<Map<String, Value>, OtelSetupError> {
    match parse_settings(contents) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(OtelSetupError::Refused(OtelRefusal::Unreadable)),
    }
}

fn managed_files(managed_dir: &Path) -> Vec<PathBuf> {
    let mut files = vec![managed_dir.join(MANAGED_FILE)];
    if let Ok(entries) = fs::read_dir(managed_dir.join(MANAGED_DROP_IN)) {
        let mut drop_ins: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        drop_ins.sort();
        files.extend(drop_ins);
    }
    files
}

fn write_backup(
    backup_dir: &Path,
    folder: &Path,
    contents: &str,
    now_ms: i64,
) -> io::Result<PathBuf> {
    fs::create_dir_all(backup_dir)?;
    let name = folder
        .file_name()
        .map(|name| name.to_string_lossy().trim_start_matches('.').to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "claude".to_string());
    let path = backup_dir.join(format!("{name}-settings-{now_ms}.json"));
    write_private(&path, contents.as_bytes())?;
    Ok(path)
}

fn render(document: &Map<String, Value>, original: Option<&str>) -> io::Result<String> {
    let mut rendered = serde_json::to_string_pretty(document).map_err(io::Error::other)?;
    if original.is_none_or(|contents| contents.ends_with('\n')) {
        rendered.push('\n');
    }
    Ok(rendered)
}

fn write_document(
    target: &Path,
    document: &Map<String, Value>,
    original: Option<&str>,
) -> io::Result<()> {
    write_in_place(target, render(document, original)?.as_bytes())
}

fn write_in_place(target: &Path, contents: &[u8]) -> io::Result<()> {
    let mode = existing_mode(target);
    let temp = target.with_file_name(format!(
        ".{}.lumeter-tmp",
        target.file_name().map_or_else(
            || CLAUDE_SETTINGS_FILE.into(),
            |name| name.to_string_lossy()
        )
    ));
    let written = write_with_mode(&temp, contents, mode).and_then(|()| fs::rename(&temp, target));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

#[cfg(unix)]
fn existing_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).map_or(0o600, |meta| meta.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn existing_mode(_path: &Path) -> u32 {
    0o600
}

fn write_with_mode(path: &Path, contents: &[u8], mode: u32) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    file.write_all(contents)?;
    file.sync_all()
}

fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    write_with_mode(path, contents, 0o600)
}
