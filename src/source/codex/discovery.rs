use std::path::{Path, PathBuf};

pub const SESSIONS: &str = "sessions";
pub const ARCHIVED_SESSIONS: &str = "archived_sessions";

const NAME_PREFIX: &str = "rollout-";
const NAME_TIMESTAMP_LEN: usize = "2026-01-01T00-00-00-".len();
const PLAIN: &str = ".jsonl";
const COMPRESSED: &str = ".jsonl.zst";

fn rollout_stem(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    if !name.starts_with(NAME_PREFIX) {
        return None;
    }
    name.strip_suffix(COMPRESSED)
        .or_else(|| name.strip_suffix(PLAIN))
}

#[must_use]
pub fn is_rollout(path: &Path) -> bool {
    rollout_stem(path).is_some()
}

#[must_use]
pub fn is_compressed(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(COMPRESSED))
}

#[must_use]
pub fn thread_id_from_name(path: &Path) -> Option<String> {
    let stem = rollout_stem(path)?;
    let rest = stem.get(NAME_PREFIX.len() + NAME_TIMESTAMP_LEN..)?;
    let thread_id = rest.split('_').next()?;
    (!thread_id.is_empty()).then(|| thread_id.to_string())
}

#[must_use]
pub fn has_rollouts(codex_dir: &Path) -> bool {
    let mut found = false;
    for root in [SESSIONS, ARCHIVED_SESSIONS] {
        walk(&codex_dir.join(root), &mut |path| {
            found = is_rollout(path);
            !found
        });
        if found {
            return true;
        }
    }
    false
}

#[must_use]
pub fn find_rollouts(codex_dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for root in [SESSIONS, ARCHIVED_SESSIONS] {
        walk(&codex_dir.join(root), &mut |path| {
            if is_rollout(path) {
                files.push(path.to_path_buf());
            }
            true
        });
    }
    files.sort();
    files
}

fn walk(dir: &Path, visit: &mut dyn FnMut(&Path) -> bool) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let keep_going = if file_type.is_dir() {
            walk(&path, visit)
        } else if file_type.is_file() {
            visit(&path)
        } else {
            true
        };
        if !keep_going {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_id_comes_from_the_file_name() {
        let id = "0199a213-81c0-7800-8aa1-bbab2a035a53";
        let plain = PathBuf::from(format!("/x/rollout-2026-11-20T10-00-00-{id}.jsonl"));
        let packed = PathBuf::from(format!("/x/rollout-2026-11-20T10-00-00-{id}.jsonl.zst"));
        let reverted = PathBuf::from(format!("/x/rollout-2026-11-20T10-00-00-{id}_r2.jsonl"));
        assert_eq!(thread_id_from_name(&plain).as_deref(), Some(id));
        assert_eq!(thread_id_from_name(&packed).as_deref(), Some(id));
        assert_eq!(thread_id_from_name(&reverted).as_deref(), Some(id));
        assert!(is_compressed(&packed));
        assert!(!is_compressed(&plain));
        assert!(!is_rollout(Path::new("/x/history.jsonl")));
    }
}
