use std::path::{Path, PathBuf};
use crate::report::TraversalError;

pub(crate) fn collect_audio_files(root: &Path, exts: &[String]) -> (Vec<PathBuf>, Vec<TraversalError>) {
    let mut files = Vec::new();
    let mut traversal = Vec::new();
    collect_into(root, root, exts, &mut files, &mut traversal);
    traversal.sort_by(|a, b| a.path.cmp(&b.path));
    files.sort();
    (files, traversal)
}

/// Follow aliases of regular files, never recurse into symlinked directories.
fn collect_into(
    root: &Path,
    dir: &Path,
    exts: &[String],
    out: &mut Vec<PathBuf>,
    errors: &mut Vec<TraversalError>,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            errors.push(TraversalError::new(root, dir, e));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                errors.push(TraversalError::new(root, dir, e));
                continue;
            }
        };
        let path = entry.path();
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(e) => {
                errors.push(TraversalError::new(root, &path, e));
                continue;
            }
        };
        if kind.is_dir() {
            collect_into(root, &path, exts, out, errors);
            continue;
        }
        if kind.is_symlink() {
            match path.metadata() {
                Ok(m) if m.is_file() => {}
                Ok(_) => continue,
                Err(e) => {
                    errors.push(TraversalError::new(root, &path, e));
                    continue;
                }
            }
        } else if !kind.is_file() {
            continue;
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if exts.iter().any(|want| want.eq_ignore_ascii_case(ext)) {
                out.push(path);
            }
        }
    }
}
