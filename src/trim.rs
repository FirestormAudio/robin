//! Keeps the cache under its limit by removing what was not used for the longest time.
use crate::cache::{Cache, MARKED_EVERY, mark};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// What the limit covers. The rest is small and looks after itself.
const FOLDERS: [&str; 4] = ["cas", "actions", "scans", "stats"];
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What we take the cache's size to be, in the file `size`. Builds add what they store, so that only a cache that may
/// be too large is measured.
#[derive(Serialize, Deserialize)]
struct Size {
    bytes: u64,
    /// It is never too high for long: once a day, we measure anyway.
    measured: SystemTime,
}

/// To be called when all work with the cache is done, with a limit in bytes.
pub fn after_build(cache: &Cache, limit: u64) {
    let stored = cache.stored();
    // A build is no worse if this fails.
    if stored > 0
        && let Err(e) = lock_and_add(cache, stored, limit)
    {
        crate::progress::say(&format!("warning: {e}"));
    }
}

fn lock_and_add(cache: &Cache, stored: u64, limit: u64) -> Result<()> {
    let failed = |e| Error(format!("cannot lock the cache's size in {}: {e}", cache.dir.display()));
    let lock = File::options().write(true).create(true).truncate(false).open(cache.dir.join("size.lock"));
    let lock = lock.map_err(failed)?;
    lock.lock().map_err(failed)?;
    let done = add(cache, stored, limit);
    // By hand, since a process forked at this moment would hold a copy of the lock a little longer.
    let _ = lock.unlock();
    done
}

fn add(cache: &Cache, stored: u64, limit: u64) -> Result<()> {
    let path = cache.dir.join("size");
    let known = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<Size>(&bytes).ok());
    let is_recent = |size: &Size| size.measured.elapsed().is_ok_and(|age| age < DAY);
    let size = match known.filter(is_recent) {
        Some(Size { bytes, measured }) if bytes + stored <= limit => Size { bytes: bytes + stored, measured },
        _ => Size { bytes: shrink(cache, limit)?.0, measured: SystemTime::now() },
    };
    cache.publish(&path, &serde_json::to_vec(&size).map_err(|e| Error(e.to_string()))?)
}

/// If the cache holds more than `limit` bytes, brings it down to 80% of that. Returns how many bytes it removed.
pub fn trim(cache: &Cache, limit: u64) -> Result<u64> {
    shrink(cache, limit).map(|(_, removed)| removed)
}

/// How many bytes are left, and how many were removed.
fn shrink(cache: &Cache, limit: u64) -> Result<(u64, u64)> {
    let mut entries: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for folder in FOLDERS {
        let dir = cache.dir.join(folder);
        let list = std::fs::read_dir(&dir).map_err(|e| Error(format!("cannot list {}: {e}", dir.display())))?;
        for entry in list.flatten() {
            // Another may have removed it by now.
            let Ok(about) = entry.metadata() else { continue };
            entries.push((mark(&about), about.len(), entry.path()));
        }
    }
    let mut left: u64 = entries.iter().map(|(_, bytes, _)| bytes).sum();
    let mut removed = 0;
    if left <= limit {
        return Ok((left, 0));
    }
    // A build that still runs relies on what it has used, and may not have marked what was marked shortly before.
    let kept = cache.others_began().map(|began| began - MARKED_EVERY);
    entries.sort();
    for (used, bytes, path) in entries {
        if left <= limit / 5 * 4 || kept.is_some_and(|kept| used >= kept) {
            break;
        }
        // One that began since we listed them may use it.
        let is_unused = std::fs::metadata(&path).is_ok_and(|about| mark(&about) == used);
        if is_unused && std::fs::remove_file(&path).is_ok() {
            left -= bytes;
            removed += bytes;
        }
    }
    Ok((left, removed))
}
