//! Limits that hold across every Robin this user runs, and claims that keep two of them from doing the same work.
use crate::cache::Cache;
use crate::files::{Hash, is_at};
use crate::{Error, Result, fail};
use serde::{Deserialize, Serialize};
use std::cell::OnceCell;
use std::collections::HashSet;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub cores: usize,
    pub bytes: u64,
}

/// `ROBIN_CORES` and `ROBIN_MEMORY`, or else every core, and 75% of the memory this process may use.
pub fn limits() -> Result<Limits> {
    let cores = match std::env::var("ROBIN_CORES") {
        Err(_) => std::thread::available_parallelism().map_or(1, |n| n.get()),
        Ok(text) => match text.parse() {
            Ok(n) if n > 0 => n,
            _ => fail!("ROBIN_CORES must be a number above 0, not `{text}`"),
        },
    };
    let bytes = match std::env::var("ROBIN_MEMORY") {
        Err(_) => {
            let own = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
            let cap = cgroup_cap(Path::new("/sys/fs/cgroup"), &own).unwrap_or(u64::MAX);
            memory().min(cap) / 4 * 3
        }
        Ok(text) => match size(&text) {
            Some(bytes) => bytes,
            None => fail!("ROBIN_MEMORY must be a size such as 8G or 500M, not `{text}`"),
        },
    };
    Ok(Limits { cores, bytes })
}

/// A number of bytes, with an optional K, M or G.
pub fn size(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_uppercase();
    let digits = text.trim_end_matches(['K', 'M', 'G']);
    let unit = match &text[digits.len()..] {
        "" => 1,
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        _ => return None,
    };
    digits.parse::<u64>().ok()?.checked_mul(unit).filter(|n| *n > 0)
}

/// The lowest memory cap on a process's control group and those around it, or the lowest use at which the system
/// slows them down. `own` is its `/proc/self/cgroup`.
pub fn cgroup_cap(mounted: &Path, own: &str) -> Option<u64> {
    let caps = own.lines().filter_map(|line| {
        let (_, rest) = line.split_once(':')?;
        let (resources, group) = rest.split_once(":/")?;
        // The first version of control groups has a tree for each resource, the second one for all.
        let (tree, files): (_, &[&str]) = if resources.is_empty() {
            (mounted.to_path_buf(), &["memory.max", "memory.high"])
        } else if resources.split(',').any(|r| r == "memory") {
            (mounted.join("memory"), &["memory.limit_in_bytes"])
        } else {
            return None;
        };
        let read = |path: PathBuf| std::fs::read_to_string(path).ok()?.trim().parse::<u64>().ok();
        let around = Path::new(group).ancestors();
        around.map(|dir| tree.join(dir)).flat_map(|dir| files.iter().map(move |f| dir.join(f))).filter_map(read).min()
    });
    // The first version's way to say that there is none.
    caps.filter(|cap| *cap < 1 << 60).min()
}

/// The computer's memory in bytes.
#[cfg(unix)]
fn memory() -> u64 {
    // SAFETY: sysconf only returns a number.
    let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    if pages > 0 && size > 0 { pages as u64 * size as u64 } else { 8 << 30 }
}

#[cfg(windows)]
fn memory() -> u64 {
    status().map_or(8 << 30, |status| status.ullTotalPhys)
}

#[cfg(windows)]
fn status() -> Option<windows_sys::Win32::System::SystemInformation::MEMORYSTATUSEX> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the structure is plain data, valid when zeroed, and holds its own size.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = std::mem::size_of_val(&status) as u32;
        (GlobalMemoryStatusEx(&mut status) != 0).then_some(status)
    }
}

/// How many bytes programs could still get without taking them from others, if the system says.
#[cfg(target_os = "linux")]
pub fn free() -> Option<u64> {
    listed(&std::fs::read_to_string("/proc/meminfo").ok()?, "MemAvailable:")
}

/// The bytes that `about`, a `/proc/meminfo`, has after `name`.
#[cfg(target_os = "linux")]
fn listed(about: &str, name: &str) -> Option<u64> {
    let kilobytes = about.lines().find_map(|line| line.strip_prefix(name))?;
    Some(kilobytes.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? << 10)
}

/// What is to stay free: 5% of all memory. In a container, `free` may speak of that alone, and then so does this.
fn reserve() -> u64 {
    #[cfg(target_os = "linux")]
    if let Some(all) = std::fs::read_to_string("/proc/meminfo").ok().and_then(|about| listed(&about, "MemTotal:")) {
        return all / 20;
    }
    memory() / 20
}

#[cfg(windows)]
pub fn free() -> Option<u64> {
    status().map(|status| status.ullAvailPhys)
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn free() -> Option<u64> {
    None
}

/// Says how many bytes are free, if it can.
pub type Free = Box<dyn Fn() -> Option<u64> + Send + Sync>;

/// For how long an action may not have taken the memory that it will use, in milliseconds.
const NEW: u64 = 3000;

/// What is in use now, in `budget.json`, changed only while holding `budget.lock`.
pub struct Budget<'a> {
    cache: &'a Cache,
    limits: Limits,
    /// What is to stay free for other programs, and how much is.
    reserve: u64,
    free: Free,
    next: AtomicU64,
    /// Our slots that are free again. The file may not say so yet, if the disk was full.
    freed: Mutex<HashSet<u64>>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    /// Whose it is. When that process ends, however it ends, the entry no longer counts.
    lease: String,
    id: u64,
    bytes: u64,
    /// When it began, in milliseconds since 1970. An older Robin does not say.
    #[serde(default)]
    since: u64,
}

impl Entry {
    /// Whether it may still be going to take its memory.
    fn is_new(&self, now: u64) -> bool {
        self.since.abs_diff(now) < NEW
    }
}

/// A core and some memory, until dropped.
pub struct Slot<'a> {
    budget: &'a Budget<'a>,
    id: u64,
}

impl<'a> Budget<'a> {
    pub fn new(cache: &'a Cache, limits: Limits) -> Budget<'a> {
        Budget::with_free(cache, limits, reserve(), Box::new(free))
    }

    /// One that keeps `reserve` bytes of those that `free` says there are.
    pub fn with_free(cache: &'a Cache, limits: Limits, reserve: u64, free: Free) -> Budget<'a> {
        Budget { cache, limits, reserve, free, next: AtomicU64::new(0), freed: Mutex::default() }
    }

    /// A slot for an action that needs `bytes`, or None if there is no room now. One that needs more than there is
    /// waits until it can run alone. One for which other programs leave no room waits until this Robin runs nothing
    /// else.
    pub fn try_take(&'a self, bytes: u64) -> Result<Option<Slot<'a>>> {
        let bytes = bytes.min(self.limits.bytes);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.change(|entries| {
            // Only now, since others may have held the lock for long.
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
            let free = OnceCell::new();
            let fits = |entries: &[Entry]| {
                let used = entries.iter().map(|e| e.bytes).sum::<u64>();
                if entries.len() >= self.limits.cores || used.saturating_add(bytes) > self.limits.bytes {
                    return false;
                }
                // One of this Robin's can always run, or a build would never end. An action of another may wait for it.
                if !entries.iter().any(|e| e.lease == self.cache.lease()) {
                    return true;
                }
                let new = entries.iter().filter(|e| e.is_new(now)).map(|e| e.bytes).sum::<u64>();
                free.get_or_init(|| (self.free)())
                    .is_none_or(|free| free.saturating_sub(new) >= bytes.saturating_add(self.reserve))
            };
            if !fits(entries) {
                self.drop_dead(entries);
            }
            let fits = fits(entries);
            if fits {
                entries.push(Entry { lease: self.cache.lease().into(), id, bytes, since: now });
            }
            fits
        })
        .map(|taken| taken.then_some(Slot { budget: self, id }))
    }

    /// How many cores all builds share.
    pub fn cores(&self) -> usize {
        self.limits.cores
    }

    /// The cores and bytes in use, by every process.
    pub fn in_use(&self) -> Result<(usize, u64)> {
        self.change(|entries| {
            self.drop_dead(entries);
            (entries.len(), entries.iter().map(|e| e.bytes).sum())
        })
    }

    fn drop_dead(&self, entries: &mut Vec<Entry>) {
        let mut dead: Vec<String> = Vec::new();
        let mut alive: Vec<String> = Vec::new();
        entries.retain(|e| {
            if !dead.contains(&e.lease) && !alive.contains(&e.lease) {
                let to = if self.cache.is_alive(&e.lease) { &mut alive } else { &mut dead };
                to.push(e.lease.clone());
            }
            alive.contains(&e.lease)
        });
    }

    fn change<T>(&self, f: impl FnOnce(&mut Vec<Entry>) -> T) -> Result<T> {
        let failed = |e| Error(format!("cannot use the cache's budget in {}: {e}", self.cache.dir.display()));
        let lock = open(&self.cache.dir.join("budget.lock")).map_err(failed)?;
        lock.lock().map_err(failed)?;
        let path = self.cache.dir.join("budget.json");
        let before = std::fs::read(&path).unwrap_or_default();
        let mut entries: Vec<Entry> = serde_json::from_slice(&before).unwrap_or_default();
        let own = self.cache.lease();
        let mut freed = self.freed.lock().unwrap();
        entries.retain(|e| e.lease != own || !freed.contains(&e.id));
        let result = f(&mut entries);
        let after = serde_json::to_vec(&entries).map_err(|e| Error(e.to_string()))?;
        let written = if after == before { Ok(()) } else { self.cache.publish(&path, &after) };
        // By hand, since a process forked at this moment would hold a copy of the lock a little longer.
        let _ = lock.unlock();
        if written.is_ok() {
            freed.clear();
        }
        written.map(|()| result)
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.budget.freed.lock().unwrap().insert(self.id);
        let _ = self.budget.change(|_| ());
    }
}

/// Who is working on what: a lock on a file named for each action.
pub struct Claims {
    dir: PathBuf,
}

pub struct Claim {
    path: PathBuf,
    file: File,
}

impl Claims {
    pub fn new(cache: &Cache) -> Claims {
        Claims { dir: cache.dir.join("locks") }
    }

    /// None if someone has claimed `key`. The system releases a dead process's claims.
    pub fn try_claim(&self, key: Hash) -> Result<Option<Claim>> {
        let path = self.dir.join(key.to_string());
        let failed = |e| Error(format!("cannot lock {}: {e}", path.display()));
        let file = match open(&path) {
            Ok(file) => file,
            // Windows says so of a file that is just being removed.
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied => return Ok(None),
            Err(e) => return Err(failed(e)),
        };
        match file.try_lock() {
            // The last holder may have removed the file after we opened it, and another may have made a new one.
            Ok(()) => Ok(if is_at(&file, &path) { Some(Claim { path, file }) } else { None }),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(failed(e)),
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = self.file.unlock();
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    File::options().read(true).write(true).create(true).truncate(false).open(path)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn some_of_the_memory_is_free() {
        let free = free().unwrap();
        assert!(free > 0 && free <= memory(), "{free}");
    }

    #[test]
    fn the_reserve_is_part_of_the_memory_that_free_speaks_of() {
        let about = "MemTotal:        3145728 kB\nMemFree:          100 kB\nMemAvailable:    2097152 kB\n";
        assert_eq!(listed(about, "MemTotal:"), Some(3 << 30));
        assert_eq!(listed(about, "MemAvailable:"), Some(2 << 30));
        assert_eq!(listed(about, "SwapFree:"), None);
        assert_eq!(reserve(), listed(&std::fs::read_to_string("/proc/meminfo").unwrap(), "MemTotal:").unwrap() / 20);
    }
}
