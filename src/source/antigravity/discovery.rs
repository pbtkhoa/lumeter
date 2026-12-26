use std::path::{Path, PathBuf};

use serde_json::Value;

pub const APP_FOLDERS: [&str; 2] = ["antigravity-cli", "antigravity"];
pub const DEFAULT_FOLDER: &str = ".gemini";
const BRAIN: &str = "brain";
const SYSTEM_GENERATED: &str = ".system_generated";
const LOGS: &str = "logs";
const TRANSCRIPT: &str = "transcript.jsonl";
const SUBAGENTS: &str = "subagents";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    pub conversation_id: String,
    pub path: PathBuf,
}

#[must_use]
pub fn app_folders(data_folder: &Path) -> Vec<PathBuf> {
    APP_FOLDERS
        .iter()
        .map(|name| data_folder.join(name))
        .collect()
}

#[must_use]
pub fn brain_folders(data_folder: &Path) -> Vec<PathBuf> {
    app_folders(data_folder)
        .into_iter()
        .map(|app| app.join(BRAIN))
        .filter(|brain| brain.is_dir())
        .collect()
}

#[must_use]
pub fn holds_records(data_folder: &Path) -> bool {
    !brain_folders(data_folder).is_empty()
}

#[must_use]
pub fn is_transcript(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == TRANSCRIPT)
}

#[must_use]
pub fn is_spawn_record(brain: &Path, path: &Path) -> bool {
    path.strip_prefix(brain).is_ok_and(|rest| {
        rest.components()
            .skip(1)
            .any(|c| c.as_os_str() == SUBAGENTS)
    })
}

#[must_use]
pub fn transcript_path(conversation_folder: &Path) -> PathBuf {
    conversation_folder
        .join(SYSTEM_GENERATED)
        .join(LOGS)
        .join(TRANSCRIPT)
}

fn conversations(brain: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(brain) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let id = entry.file_name().to_str()?.to_string();
            Some((id, entry.path()))
        })
        .collect();
    found.sort();
    found
}

#[must_use]
pub fn has_transcripts(data_folder: &Path) -> bool {
    brain_folders(data_folder).iter().any(|brain| {
        conversations(brain)
            .iter()
            .any(|(_, folder)| transcript_path(folder).is_file())
    })
}

#[must_use]
pub fn find_transcripts(data_folder: &Path) -> Vec<Transcript> {
    let mut transcripts = Vec::new();
    for brain in brain_folders(data_folder) {
        for (conversation_id, folder) in conversations(&brain) {
            let path = transcript_path(&folder);
            if path.is_file() {
                transcripts.push(Transcript {
                    conversation_id,
                    path,
                });
            }
        }
    }
    transcripts
}

#[must_use]
pub fn spawned_subagents(transcript: &Path) -> Vec<String> {
    let Some(folder) = transcript.parent().and_then(Path::parent) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(folder.join(SUBAGENTS)) else {
        return Vec::new();
    };
    let mut children: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                return None;
            }
            let named = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|value| {
                    value
                        .get("conversationId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            named.or_else(|| Some(path.file_stem()?.to_str()?.to_string()))
        })
        .collect();
    children.sort();
    children
}

#[must_use]
pub fn installed_version(data_folder: &Path) -> Option<String> {
    let bytes = std::fs::read(data_folder.join("bin").join("agy.version.json")).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("version")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcripts_are_found_under_both_app_folders_and_not_the_ide() {
        let home = tempfile::tempdir().unwrap();
        let gemini = home.path().join(".gemini");
        for (app, id) in [
            ("antigravity-cli", "c1"),
            ("antigravity", "a1"),
            ("antigravity-ide", "i1"),
        ] {
            let logs = gemini
                .join(app)
                .join("brain")
                .join(id)
                .join(".system_generated/logs");
            std::fs::create_dir_all(&logs).unwrap();
            std::fs::write(logs.join("transcript.jsonl"), "{}\n").unwrap();
        }
        std::fs::create_dir_all(gemini.join("antigravity/brain/empty")).unwrap();
        let ids: Vec<String> = find_transcripts(&gemini)
            .into_iter()
            .map(|t| t.conversation_id)
            .collect();
        assert_eq!(ids, ["c1", "a1"]);
        assert!(has_transcripts(&gemini));
        assert!(holds_records(&gemini));
        assert!(!holds_records(home.path()));
    }

    #[test]
    fn the_version_comes_from_the_installed_binary_file() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        assert_eq!(installed_version(home.path()), None);
        std::fs::write(
            bin.join("agy.version.json"),
            r#"{"schemaVersion":"1","version":"1.5.21"}"#,
        )
        .unwrap();
        assert_eq!(installed_version(home.path()).as_deref(), Some("1.5.21"));
    }
}
