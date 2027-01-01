//! What is on disk: listings and content hashes.
use crate::{Error, Result, fail, layout};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Every file under `root`, relative, with `/` separators, sorted. Skips hidden folders and Cargo's `target` folders,
/// and does not follow links.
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
                    let cargos = || name == "target" && entry.path().join("CACHEDIR.TAG").is_file();
                    if !name.starts_with('.') && !cargos() {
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

/// `path` with `.` and `..` resolved by its spelling alone, for both relative and absolute paths.
pub fn normal(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." => {}
            "" if !parts.is_empty() => {}
            ".." if !matches!(parts.last(), None | Some(&"" | &"..")) => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

/// Whether `normal` would certainly leave `path` as it is. It may do so with others too.
pub fn is_normal(path: &str) -> bool {
    let odd = path.is_empty() || path.starts_with('.') || path.ends_with('/') || path.contains("//");
    !odd && !path.contains("/.")
}

/// As `normal`, but without a copy where `path` is that already.
pub fn normal_or_same(path: &str) -> Cow<'_, str> {
    if is_normal(path) { path.into() } else { normal(path).into() }
}

/// A BLAKE3 content hash, written as 64 hex digits.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, std::hash::Hash)]
pub struct Hash([u8; 32]);

impl Hash {
    /// Each part's length goes in too, so that no two lists of parts share a hash.
    pub fn of(parts: &[&[u8]]) -> Hash {
        let mut hasher = blake3::Hasher::new();
        for part in parts {
            hasher.update(&(part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
        Hash(*hasher.finalize().as_bytes())
    }
    pub fn of_bytes(bytes: &[u8]) -> Hash {
        Hash(*blake3::hash(bytes).as_bytes())
    }
}

impl std::fmt::Display for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(blake3::Hash::from_bytes(self.0).to_hex().as_str())
    }
}

impl Serialize for Hash {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Hash {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Hash, D::Error> {
        let text = <std::borrow::Cow<str>>::deserialize(d)?;
        match blake3::Hash::from_hex(text.as_bytes()) {
            Ok(hash) => Ok(Hash(*hash.as_bytes())),
            Err(e) => Err(serde::de::Error::custom(e)),
        }
    }
}

impl std::fmt::Debug for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self}")
    }
}

/// How a file looked to `stat`. If this is the same, so are the contents, unless the file was changed too recently
/// for its timestamp to show it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Stat {
    size: u64,
    modified: u128,
    /// When the inode last changed, which nothing can set back. Zero where the system has none.
    changed: u128,
    id: u64,
}

impl Stat {
    #[cfg(unix)]
    fn read(path: &Path) -> std::io::Result<Stat> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path)?;
        let modified = meta.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let changed = meta.ctime() as u128 * 1_000_000_000 + meta.ctime_nsec() as u128;
        Ok(Stat { size: meta.len(), modified, changed, id: meta.ino() })
    }

    #[cfg(windows)]
    fn read(path: &Path) -> std::io::Result<Stat> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::*;
        // Without asking to read it, it can be opened even while another program has it to itself.
        let file = std::fs::File::options().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)?;
        let meta = file.metadata()?;
        let modified = meta.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        // SAFETY: the structure is plain data, valid when zeroed, and its size is passed with it.
        let changed = unsafe {
            let mut times: FILE_BASIC_INFO = std::mem::zeroed();
            let size = std::mem::size_of_val(&times) as u32;
            let into = (&raw mut times).cast();
            let known = GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo, into, size) != 0;
            // In units of 100 ns since 1601. Some file systems have none.
            if known { (times.ChangeTime as u128 * 100).saturating_sub(11_644_473_600_000_000_000) } else { 0 }
        };
        Ok(Stat { size: meta.len(), modified, changed, id: id(&file).unwrap_or_default().1 })
    }
}

/// What tells `file` from every other: its disk's number and its own.
#[cfg(unix)]
fn id(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    file.metadata().map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn id(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::*;
    // SAFETY: the structure is plain data, valid when zeroed, and the handle is open.
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(file.as_raw_handle(), &mut info) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let number = (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64;
        Ok((info.dwVolumeSerialNumber as u64, number))
    }
}

/// Whether `path` still leads to `file`, which was opened there.
pub fn is_at(file: &std::fs::File, path: &Path) -> bool {
    let there = std::fs::File::open(path).and_then(|there| id(&there));
    // Some network drives of Windows have no such numbers.
    let ours = id(file);
    (ours.is_err() && cfg!(windows)) || there.is_ok_and(|there| ours.is_ok_and(|ours| ours == there))
}

/// Timestamps can be this coarse, so a file changed more recently than this may change again unseen.
const SETTLED: Duration = Duration::from_secs(2);

/// How far the clock behind timestamps may lag the one programs read.
const COARSE: Duration = Duration::from_millis(20);

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Known {
    stat: Stat,
    hash: Hash,
    /// Whether the file had settled when it was hashed, so its stat can be trusted.
    settled: bool,
}

/// For maps by path, where the standard library's takes much of the time a check takes.
pub type FastHasher = foldhash::fast::RandomState;

/// A map by path that many threads use at once. A check of all sources asks it for every header of every source, so with
/// one lock the threads would mostly wait for each other.
struct Paths<T> {
    parts: [Part<T>; 64],
    hasher: FastHasher,
}

/// Alone in its cache lines, so that taking one lock does not slow down its neighbours.
#[repr(align(128))]
struct Part<T>(Mutex<PathMap<T>>);

type PathMap<T> = HashMap<String, T, FastHasher>;

impl<T> Default for Paths<T> {
    fn default() -> Paths<T> {
        Paths { parts: std::array::from_fn(|_| Part(Mutex::default())), hasher: FastHasher::default() }
    }
}

impl<T> Paths<T> {
    /// The part that has `path`, if any does. Nobody else can use it meanwhile.
    fn of(&self, path: &str) -> MutexGuard<'_, PathMap<T>> {
        self.parts[self.hasher.hash_one(path) as usize % self.parts.len()].0.lock().unwrap()
    }

    fn parts(&self) -> impl Iterator<Item = MutexGuard<'_, PathMap<T>>> {
        self.parts.iter().map(|part| part.0.lock().unwrap())
    }
}

/// Content hashes of the files a build reads, remembered between runs. Within a run each file has one answer.
pub struct Files {
    root: PathBuf,
    before: HashMap<String, Known>,
    now: Paths<Known>,
    listing: OnceLock<Vec<String>>,
    /// The same of the folder with the dependencies.
    fetched: OnceLock<Vec<String>>,
    folders: Paths<Folder>,
}

/// The names in one folder, and which of them are folders.
pub type Folder = Arc<HashMap<String, bool, FastHasher>>;

impl Files {
    /// With `rehash`, nothing remembered from earlier runs is used.
    pub fn open(root: &Path, rehash: bool) -> Files {
        let load = || serde_json::from_slice(&std::fs::read(root.join(layout::HASHES)).ok()?).ok();
        let before = if rehash { None } else { load() };
        Files {
            root: root.into(),
            before: before.unwrap_or_default(),
            now: Paths::default(),
            listing: OnceLock::new(),
            fetched: OnceLock::new(),
            folders: Paths::default(),
        }
    }

    pub fn hash(&self, path: &str) -> Result<Hash> {
        if let Some(known) = self.now.of(path).get(path) {
            return Ok(known.hash);
        }
        let known = match self.look(path) {
            Ok(known) => known,
            Err(e) => fail!("cannot read {path}: {e}"),
        };
        Ok(self.now.of(path).entry(path.into()).or_insert(known).hash)
    }

    fn look(&self, path: &str) -> std::io::Result<Known> {
        let full = self.root.join(path);
        let mut stat = Stat::read(&full)?;
        if let Some(known) = self.before.get(path)
            && known.stat == stat
        {
            return Ok(known.clone());
        }
        loop {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            let hash = Hash::of_bytes(&std::fs::read(&full)?);
            let after = Stat::read(&full)?;
            if after == stat {
                let settled = stat.modified.max(stat.changed) + SETTLED.as_nanos() <= now.as_nanos();
                return Ok(Known { stat, hash, settled });
            }
            stat = after; // it changed while we read it
        }
    }

    /// The hash of a file that some program has read since `start`, or None if that program may have read other
    /// contents.
    pub fn hash_read(&self, path: &str, start: SystemTime) -> Result<Option<Hash>> {
        if self.now.of(path).contains_key(path) {
            return if self.unchanged(path) { self.hash(path).map(Some) } else { Ok(None) };
        }
        let known = self.look(path).map_err(|e| crate::Error(format!("cannot read {path}: {e}")))?;
        let start = start.duration_since(UNIX_EPOCH).unwrap_or_default();
        let last = known.stat.modified.max(known.stat.changed);
        // Robin's own files are named by their contents, and new ones are often read at once.
        if last + COARSE.as_nanos() >= start.as_nanos() && !layout::is_own(path) {
            return Ok(None);
        }
        Ok(Some(self.now.of(path).entry(path.into()).or_insert(known).hash))
    }

    /// Whether `path` still has the contents this run hashed.
    pub fn unchanged(&self, path: &str) -> bool {
        let Some(known) = self.now.of(path).get(path).cloned() else { return false };
        let full = self.root.join(path);
        match Stat::read(&full) {
            Ok(stat) if stat == known.stat => {
                known.settled || std::fs::read(&full).is_ok_and(|b| Hash::of_bytes(&b) == known.hash)
            }
            Ok(_) => std::fs::read(&full).is_ok_and(|b| Hash::of_bytes(&b) == known.hash),
            Err(_) => false,
        }
    }

    /// Whether this run has hashed `path`.
    pub fn is_known(&self, path: &str) -> bool {
        self.now.of(path).contains_key(path)
    }

    /// Takes back what this run knows of `path`, which Robin itself is about to change.
    pub fn forget(&self, path: &str) {
        self.now.of(path).remove(path);
    }

    /// What is in the folder `dir`, whatever its name and wherever it is; nothing if there is no such folder.
    pub fn folder(&self, dir: &str) -> Folder {
        if let Some(known) = self.folders.of(dir).get(dir) {
            return known.clone();
        }
        let mut found = HashMap::default();
        for entry in std::fs::read_dir(self.root.join(dir)).into_iter().flatten().flatten() {
            let is_dir = match entry.file_type() {
                Ok(kind) if !kind.is_symlink() => kind.is_dir(),
                _ => entry.path().is_dir(),
            };
            if let Ok(name) = entry.file_name().into_string() {
                found.insert(name, is_dir);
            }
        }
        self.folders.of(dir).entry(dir.into()).or_insert(Arc::new(found)).clone()
    }

    /// Whether there is a file `path`, going by `folder`.
    pub fn is_file(&self, path: &str) -> bool {
        let (dir, name) = match path.rsplit_once('/') {
            Some(("", name)) => ("/", name),
            Some(parts) => parts,
            None => (".", path),
        };
        self.folder(dir).get(name) == Some(&false)
    }

    /// Takes back what this run knows of the folders `dirs` if one has got or lost a file since `start`. True if so.
    pub fn forget_changed(&self, dirs: &[String], start: SystemTime) -> bool {
        let new = |d: &String| {
            let modified = std::fs::metadata(self.root.join(d)).and_then(|m| m.modified());
            modified.is_ok_and(|m| m + COARSE >= start)
        };
        let changed = dirs.iter().any(new);
        if changed {
            dirs.iter().for_each(|d| drop(self.folders.of(d).remove(d)));
        }
        changed
    }

    /// Every file of the workspace anywhere under `dirs`.
    pub fn under(&self, dirs: &[String]) -> Vec<String> {
        let mut all: Vec<&String> = self.listing.get_or_init(|| walk(&self.root).unwrap_or_default()).iter().collect();
        if dirs.iter().any(|d| inside(d, layout::FETCH).is_some()) {
            // A walk from the root leaves those out.
            let found = || walk(&self.root.join(layout::FETCH)).unwrap_or_default();
            let named = || found().into_iter().map(|f| format!("{}/{f}", layout::FETCH)).collect();
            all.extend(self.fetched.get_or_init(named));
        }
        all.into_iter().filter(|f| dirs.iter().any(|d| inside(f, d).is_some())).cloned().collect()
    }

    /// Remembers this run's hashes for the next one, except those of files too new to trust. `aside` is a path for the
    /// unfinished file. With `prune`, it forgets files that are gone.
    pub fn save(&self, aside: &Path, prune: bool) -> Result<()> {
        let mut all = self.before.clone();
        for part in self.now.parts() {
            for (path, known) in part.iter() {
                if known.settled {
                    all.insert(path.clone(), known.clone())
                } else {
                    all.remove(path)
                };
            }
        }
        if prune {
            all.retain(|path, _| self.root.join(path).exists());
        }
        if all == self.before {
            return Ok(());
        }
        let text = serde_json::to_vec(&all).map_err(|e| crate::Error(e.to_string()))?;
        write_whole(&self.root.join(layout::HASHES), &text, aside)
    }

    #[cfg(test)]
    fn remembered(&self) -> Vec<String> {
        self.before.keys().cloned().collect()
    }
}

/// Whether a file can be run. On Windows, that is nothing a file says of itself.
pub fn is_executable(path: &Path, otherwise: bool) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = otherwise;
        std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        otherwise
    }
}

/// Lets a file be run, where the system asks for that.
pub fn make_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let failed = |e| crate::Error(format!("cannot make {} executable: {e}", path.display()));
        let mut mode = std::fs::metadata(path).map_err(failed)?.permissions();
        if mode.mode() & 0o111 == 0 {
            mode.set_mode(mode.mode() | 0o755);
            std::fs::set_permissions(path, mode).map_err(failed)?;
        }
    }
    let _ = path;
    Ok(())
}

/// Writes `path` in one step, by way of the file `aside` on the same disk.
pub fn write_whole(path: &Path, bytes: &[u8], aside: &Path) -> Result<()> {
    let done = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))
        .and_then(|()| std::fs::write(aside, bytes))
        .and_then(|()| replace(aside, path));
    done.map_err(|e| {
        let _ = std::fs::remove_file(aside);
        Error(format!("cannot write {}: {e}", path.display()))
    })
}

/// Like `write_whole`, for a file that is there and keeps its permissions.
pub fn rewrite(path: &Path, bytes: &[u8], aside: &Path) -> Result<()> {
    let done = std::fs::write(aside, bytes)
        .and_then(|()| std::fs::set_permissions(aside, path.metadata()?.permissions()))
        .and_then(|()| replace(aside, path));
    done.map_err(|e| {
        let _ = std::fs::remove_file(aside);
        Error(format!("cannot write {}: {e}", path.display()))
    })
}

/// Renames over `to`. Windows refuses while another process has `to` open, so there it tries for a while.
pub fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    // Access denied, sharing violation, lock violation.
    let in_use = |e: &std::io::Error| cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33));
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if in_use(&e) && tries < 100 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            done => return done,
        }
    }
}

/// Windows' canonical paths start with `\\?\`, which clang does not accept.
pub fn plain(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(p) if !p.starts_with("UNC") => PathBuf::from(p),
        _ => path,
    }
}

/// Whether `path` is for others to include, going by its ending.
pub fn is_header(path: &str) -> bool {
    const ENDINGS: [&str; 11] = ["h", "hh", "hpp", "hxx", "h++", "inc", "inl", "ipp", "tpp", "txx", "tcc"];
    name(path).rsplit_once('.').is_some_and(|(_, ending)| ENDINGS.contains(&ending))
}

/// The last part of a path.
pub fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The path of `file` from the folder `dir`, if it is anywhere in it.
pub fn inside<'a>(file: &'a str, dir: &str) -> Option<&'a str> {
    if dir == "." { Some(file) } else { file.strip_prefix(dir)?.strip_prefix('/') }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn put(root: &Path, path: &str, text: &str, age: Option<Duration>) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        if let Some(age) = age {
            let hour = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000) + age;
            fs::File::options().write(true).open(&path).unwrap().set_modified(hour).unwrap();
        }
    }

    #[test]
    fn part_boundaries_change_the_hash() {
        assert_ne!(Hash::of(&[b"ab", b"c"]), Hash::of(&[b"a", b"bc"]));
        assert_ne!(Hash::of(&[b"a"]), Hash::of(&[b"a", b""]));
        assert_eq!(Hash::of(&[b"ab", b"c"]), Hash::of(&[b"ab", b"c"]));
    }

    #[test]
    fn same_size_edit_within_two_seconds_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "x", "one", None);
        let first = Files::open(dir.path(), false);
        assert_eq!(first.hash("x").unwrap(), Hash::of_bytes(b"one"));
        first.save(&dir.path().join("aside"), false).unwrap();
        assert!(Files::open(dir.path(), false).remembered().is_empty(), "too new to trust its timestamp");
        put(dir.path(), "x", "two", None);
        assert_eq!(first.hash("x").unwrap(), Hash::of_bytes(b"one"), "one answer per run");
        assert!(!first.unchanged("x"));
        assert_eq!(Files::open(dir.path(), false).hash("x").unwrap(), Hash::of_bytes(b"two"));
    }

    #[test]
    fn edit_with_restored_mtime_is_seen_after_rehash() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "x", "one", Some(Duration::ZERO));
        let first = Files::open(dir.path(), false);
        first.hash("x").unwrap();
        assert!(first.unchanged("x"));
        first.save(&dir.path().join("aside"), false).unwrap();
        put(dir.path(), "x", "two", Some(Duration::ZERO));
        assert_eq!(Files::open(dir.path(), true).hash("x").unwrap(), Hash::of_bytes(b"two"));
    }

    #[test]
    fn an_old_file_is_remembered_and_a_missing_one_named() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "x", "one", Some(Duration::ZERO));
        let first = Files::open(dir.path(), false);
        // A file is trusted by its status-change time too, and that is now: wait it out.
        std::thread::sleep(Duration::from_millis(2100));
        first.hash("x").unwrap();
        first.save(&dir.path().join("aside"), false).unwrap();
        assert_eq!(Files::open(dir.path(), false).remembered(), ["x"]);
        assert!(Files::open(dir.path(), true).remembered().is_empty());
        assert!(first.hash("gone").unwrap_err().to_string().contains("gone"));
        assert!(!first.unchanged("gone"));
    }

    #[test]
    fn a_file_changed_since_it_was_read_has_no_hash() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "old", "1", Some(Duration::from_secs(100)));
        put(dir.path(), "new", "1", None);
        std::thread::sleep(COARSE * 2);
        let start = SystemTime::now();
        std::thread::sleep(COARSE * 2);
        let files = Files::open(dir.path(), false);
        assert!(files.hash_read("old", start).unwrap().is_some());
        assert!(files.hash_read("new", start).unwrap().is_some());
        put(dir.path(), "late", "1", None);
        put(dir.path(), "old", "2", None);
        assert_eq!(files.hash_read("late", start).unwrap(), None, "changed since the start");
        assert_eq!(files.hash_read("old", start).unwrap(), None, "not what this run hashed");
        assert!(files.hash_read("late", SystemTime::now() + COARSE * 2).unwrap().is_some());
    }

    #[test]
    fn normal_paths_have_no_dots() {
        let cases = [("a/../b/./c", "b/c"), ("/usr/bin/../lib//x", "/usr/lib/x"), ("../a", "../a"), ("a/..", ".")];
        for (path, wanted) in cases {
            assert_eq!(normal(path), wanted);
        }
    }

    #[test]
    fn under_finds_files_in_folders() {
        let dir = tempfile::tempdir().unwrap();
        for f in
            ["a/x.h", "a/deep/x.h", "ab/x.h", "x.h", ".robin/x.h", "a/target/y.h", "target/z.h", "target/CACHEDIR.TAG"]
        {
            put(dir.path(), f, "", None);
        }
        let files = Files::open(dir.path(), false);
        assert_eq!(files.under(&["a".into()]), ["a/deep/x.h", "a/target/y.h", "a/x.h"]);
        assert_eq!(files.under(&[".".into()]), ["a/deep/x.h", "a/target/y.h", "a/x.h", "ab/x.h", "x.h"]);
    }

    #[test]
    fn is_file_goes_anywhere() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["w/.a/target/x.h", "w/y.h", "out/z.h"] {
            put(dir.path(), f, "", None);
        }
        let files = Files::open(&dir.path().join("w"), false);
        let outside = dir.path().join("out/z.h").display().to_string().replace('\\', "/");
        for (path, wanted) in [(".a/target/x.h", true), ("y.h", true), (&outside, true), (".a", false), ("no/x", false)]
        {
            assert_eq!(files.is_file(path), wanted, "{path}");
        }
    }
}
