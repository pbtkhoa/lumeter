use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

const DATABASE: &str = "conversation_summaries.db";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub workspace: Option<String>,
    pub parent: Option<String>,
}

fn uri_escape(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'%' | b'?' | b'#' | b' ' => {
                let _ = write!(escaped, "%{byte:02X}");
            }
            _ => escaped.push(char::from(byte)),
        }
    }
    escaped
}

fn open_immutable(path: &Path) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let uri = format!(
        "file:{}?mode=ro&immutable=1",
        uri_escape(&path.to_string_lossy())
    );
    Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = text.get(i + 1..i + 3)
            && let Ok(value) = u8::from_str_radix(hex, 16)
        {
            out.push(value);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[must_use]
pub fn workspace_path(uri: &str) -> Option<String> {
    let path = uri
        .strip_prefix("file://localhost")
        .or_else(|| uri.strip_prefix("file://"))
        .unwrap_or(uri);
    let path = percent_decode(path);
    let path = path.trim_end_matches('/');
    (path.starts_with('/') && path.len() > 1).then(|| path.to_string())
}

fn first_workspace(workspace_uris: Option<&str>) -> Option<String> {
    let value: Value = serde_json::from_str(workspace_uris?).ok()?;
    value
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find_map(workspace_path)
}

fn read_table(database: &Path, into: &mut HashMap<String, Summary>) {
    let Some(conn) = open_immutable(database) else {
        return;
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, workspace_uris, parent_conversation_id
         FROM conversation_summaries;",
    ) else {
        return;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    }) else {
        return;
    };
    for (id, uris, parent) in rows.flatten() {
        let Some(id) = id.filter(|id| !id.is_empty()) else {
            continue;
        };
        let summary = into.entry(id).or_default();
        if summary.workspace.is_none() {
            summary.workspace = first_workspace(uris.as_deref());
        }
        if summary.parent.is_none() {
            summary.parent = parent.filter(|p| !p.is_empty());
        }
    }
}

#[must_use]
pub fn read_summaries(app_folders: &[std::path::PathBuf]) -> HashMap<String, Summary> {
    let mut summaries = HashMap::new();
    for app in app_folders {
        read_table(&app.join(DATABASE), &mut summaries);
    }
    summaries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_uri_becomes_a_plain_path() {
        assert_eq!(
            workspace_path("file:///Users/me/My%20Repo/").as_deref(),
            Some("/Users/me/My Repo")
        );
        assert_eq!(workspace_path("/work/demo").as_deref(), Some("/work/demo"));
        assert_eq!(workspace_path("file:///"), None);
        assert_eq!(workspace_path("https://example.com"), None);
    }

    #[test]
    fn both_tables_merge_and_the_database_gets_no_side_files() {
        let home = tempfile::tempdir().unwrap();
        let cli = home.path().join("antigravity-cli");
        let app = home.path().join("antigravity");
        for (folder, rows) in [
            (&cli, vec![("c1", r#"["file:///work/cli"]"#, "")]),
            (
                &app,
                vec![("c1", r#"["file:///work/other"]"#, ""), ("s1", "[]", "c1")],
            ),
        ] {
            std::fs::create_dir_all(folder).unwrap();
            let conn = Connection::open(folder.join(DATABASE)).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode=DELETE;
                 CREATE TABLE conversation_summaries (conversation_id TEXT,
                    workspace_uris TEXT, parent_conversation_id TEXT, title TEXT);",
            )
            .unwrap();
            for (id, uris, parent) in rows {
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 'x');",
                    [id, uris, parent],
                )
                .unwrap();
            }
        }
        let before = std::fs::read_dir(&app).unwrap().count();
        let summaries = read_summaries(&[cli, app.clone()]);
        assert_eq!(summaries["c1"].workspace.as_deref(), Some("/work/cli"));
        assert_eq!(summaries["s1"].parent.as_deref(), Some("c1"));
        assert_eq!(summaries["s1"].workspace, None);
        let after = std::fs::read_dir(&app).unwrap().count();
        assert_eq!(before, after);
    }
}
