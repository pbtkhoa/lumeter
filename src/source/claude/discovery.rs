use std::path::{Path, PathBuf};

#[must_use]
pub fn has_session_files(claude_dir: &Path) -> bool {
    let projects_dir = claude_dir.join("projects");
    if !projects_dir.is_dir() {
        return false;
    }

    let mut found = false;
    walk_for_jsonl(&projects_dir, &mut |p| {
        if p.extension().is_some_and(|ext| ext == "jsonl") {
            found = true;
            return false;
        }
        true
    });
    found
}

#[must_use]
pub fn find_all_session_files(claude_dir: &Path) -> Vec<PathBuf> {
    let projects_dir = claude_dir.join("projects");
    let mut files = Vec::new();
    if !projects_dir.is_dir() {
        return files;
    }

    walk_for_jsonl(&projects_dir, &mut |p| {
        if p.extension().is_some_and(|ext| ext == "jsonl") {
            files.push(p.to_path_buf());
        }
        true
    });
    files.sort();
    files
}

fn walk_for_jsonl(dir: &Path, callback: &mut dyn FnMut(&Path) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            walk_for_jsonl(&path, callback);
        } else if file_type.is_file() && !callback(&path) {
            return;
        }
    }
}
