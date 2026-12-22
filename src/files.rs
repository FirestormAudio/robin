//! What is on disk: listings and content hashes.
use crate::{Result, fail};
use std::path::Path;

/// Every file under `root`, relative, with `/` separators, sorted. Skips hidden folders and Cargo's `target`, and does
/// not follow links.
pub fn walk(root: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut pending = vec![String::new()];
    while let Some(dir) = pending.pop() {
        let entries = match std::fs::read_dir(root.join(&dir)) {
            Ok(entries) => entries,
            Err(e) => fail!("cannot list {}: {e}", root.join(&dir).display()),
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let path = if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {
                    if !name.starts_with('.') && name != "target" {
                        pending.push(path);
                    }
                }
                Ok(_) => found.push(path),
                Err(_) => {}
            }
        }
    }
    found.sort();
    Ok(found)
}

/// `path` as seen from `dir`, relative to the root, with `.` and `..` resolved. None if it leaves the root.
/// Absolute paths, and paths that start with a `{placeholder}`, come back unchanged.
pub fn join(dir: &str, path: &str) -> Option<String> {
    if path.starts_with('{') || Path::new(path).is_absolute() || path.starts_with('/') {
        return Some(path.to_string());
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(if parts.is_empty() { ".".into() } else { parts.join("/") })
}
