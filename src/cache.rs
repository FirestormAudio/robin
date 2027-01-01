//! The store every checkout of this user shares: file contents by hash, and small records by key.
use crate::files::{Hash, replace, write_whole};
use crate::{Error, Result, fail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// An entry's modification time says when it was last used, to within this. The time of its last access will not do,
/// since not every system keeps that, and backups change it.
pub const MARKED_EVERY: Duration = Duration::from_secs(60 * 60);

/// When an entry was last used.
pub fn mark(about: &Metadata) -> SystemTime {
    about.modified().unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Notes that the entry at `path` is used now.
fn used(path: &Path, about: &Metadata) {
    if !mark(about).elapsed().is_ok_and(|age| age < MARKED_EVERY) {
        // Failing that, it only goes sooner.
        let _ = File::options().write(true).open(path).and_then(|file| file.set_modified(SystemTime::now()));
    }
}

/// Reads an entry, which counts as a use of it.
fn read(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let about = file.metadata().ok()?;
    let mut bytes = Vec::with_capacity(about.len() as usize);
    file.read_to_end(&mut bytes).ok()?;
    used(path, &about);
    Some(bytes)
}

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Actions,
    Scans,
    Stats,
}

pub struct Cache {
    /// The folder for this version of the layout.
    pub dir: PathBuf,
    /// Names this use of the cache, and starts the names of its scratch files. It ends with `name`.
    id: String,
    /// What no other cache is called, so that scratch files show which one their run used.
    name: String,
    /// Locked for as long as this lasts, so that others can tell whether we are alive.
    lease: File,
    next: AtomicU64,
    /// How many bytes of entries this has stored.
    stored: AtomicU64,
}

impl Cache {
    pub fn open(dir: &Path) -> Result<Cache> {
        let dir = dir.join("v1");
        for folder in ["cas", "actions", "scans", "stats", "locks", "leases", "tmp"] {
            if let Err(e) = std::fs::create_dir_all(dir.join(folder)) {
                fail!("cannot create the cache folder {}: {e}", dir.join(folder).display());
            }
        }
        static OPENED: AtomicU64 = AtomicU64::new(0);
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
        // Never used twice, even if the system gives out our process number again.
        let id = format!("{}-{since:x}-{}", std::process::id(), OPENED.fetch_add(1, Ordering::Relaxed));
        let name = name(&dir, &id)?;
        let id = format!("{id}-{name}");
        let lease = take_lease(&dir, &id)?;
        Ok(Cache { dir, id, name, lease, next: AtomicU64::new(0), stored: AtomicU64::new(0) })
    }

    pub fn lease(&self) -> &str {
        &self.id
    }

    /// Whether the process that holds `lease` still runs. If in doubt, it does.
    pub fn is_alive(&self, lease: &str) -> bool {
        if lease == self.id {
            return true;
        }
        match File::open(self.dir.join("leases").join(lease)) {
            Ok(file) => file.try_lock().is_err(),
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
    }

    pub fn stored(&self) -> u64 {
        self.stored.load(Ordering::Relaxed)
    }

    /// When the first of the other processes that use the cache now began to.
    pub fn others_began(&self) -> Option<SystemTime> {
        let leases = std::fs::read_dir(self.dir.join("leases")).into_iter().flatten().flatten();
        let names = leases.filter_map(|entry| entry.file_name().into_string().ok());
        let others = names.filter(|lease| *lease != self.id && self.is_alive(lease));
        // A name that we cannot read is another version's.
        others.map(|lease| began(&lease).unwrap_or(SystemTime::UNIX_EPOCH)).min()
    }

    /// Stores a file's contents.
    pub fn put_file(&self, path: &Path) -> Result<Hash> {
        let bytes = std::fs::read(path).map_err(|e| Error(format!("cannot read {}: {e}", path.display())))?;
        let hash = Hash::of_bytes(&bytes);
        // A damaged copy would otherwise stay for good.
        if !self.verify(hash) {
            self.publish_entry(&self.blob(hash), &bytes)?;
        }
        Ok(hash)
    }

    /// Whether the contents are stored. They may still turn out to be damaged.
    pub fn has(&self, blob: Hash) -> bool {
        let path = self.blob(blob);
        let about = std::fs::metadata(&path).ok().filter(Metadata::is_file);
        about.inspect(|about| used(&path, about)).is_some()
    }

    /// Puts stored contents at `dst`, unless they are there already. False if the cache has lost or damaged them; a
    /// damaged copy is removed.
    ///
    /// `scratch` is a folder on the same disk as `dst`, for the unfinished file.
    pub fn copy_out(&self, blob: Hash, dst: &Path, scratch: &Path) -> Result<bool> {
        if std::fs::read(dst).is_ok_and(|b| Hash::of_bytes(&b) == blob) {
            return Ok(true);
        }
        let stored = self.blob(blob);
        let Some(bytes) = read(&stored) else { return Ok(false) };
        if Hash::of_bytes(&bytes) != blob {
            let _ = std::fs::remove_file(stored);
            return Ok(false);
        }
        let done = write_whole(dst, &bytes, &scratch.join(self.scratch_name()));
        // On Windows, another build that has just put it there may have it open.
        if done.is_err() && std::fs::read(dst).is_ok_and(|b| Hash::of_bytes(&b) == blob) {
            return Ok(true);
        }
        done.map(|()| true)
    }

    /// Like `has`, but reads the contents to be sure, and removes a damaged copy.
    pub fn verify(&self, blob: Hash) -> bool {
        let stored = self.blob(blob);
        let Some(bytes) = read(&stored) else { return false };
        let good = Hash::of_bytes(&bytes) == blob;
        if good {
            // Now, however recent the last use was: a build that removes what is unused may have begun before us, and
            // looks at this once more.
            let _ = File::options().write(true).open(stored).and_then(|file| file.set_modified(SystemTime::now()));
        } else {
            let _ = std::fs::remove_file(stored);
        }
        good
    }

    /// Removes what dead processes left here and in `scratch`, a folder of files and folders with scratch names. That
    /// may also hold those of processes with another cache, of which we cannot tell; they get a day.
    ///
    /// Something can be left without its lease: a dead process's compilers may go on for a moment, and
    /// clang-scan-deps even makes the folder of its output again. The name still says that it was ours.
    pub fn sweep(&self, scratch: &Path) {
        const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
        let own = self.dir.join("tmp");
        let leases = self.dir.join("leases");
        let list = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten().collect::<Vec<_>>();
        for entry in list(&own).into_iter().chain(list(scratch)) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let owner = name.rsplit_once('-').map_or("", |(owner, _)| owner);
            if owner.is_empty() || self.is_alive(owner) {
                continue;
            }
            let path = entry.path();
            let modified = entry.metadata().and_then(|meta| meta.modified());
            let is_old = modified.is_ok_and(|time| time.elapsed().is_ok_and(|age| age > DAY));
            let is_ours = path.starts_with(&own) || owner.rsplit('-').next() == Some(&self.name);
            if !is_ours && !leases.join(owner).exists() && !is_old {
                continue;
            }
            let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
        }
        // Last, since they say whose the rest was.
        for entry in list(&self.dir.join("leases")) {
            if entry.file_name().to_string_lossy() != self.id
                && let Ok(file) = File::open(entry.path())
                && file.try_lock().is_ok()
            {
                let _ = std::fs::remove_file(entry.path());
                let _ = file.unlock();
            }
        }
    }

    /// None if there is no record, or it is damaged.
    pub fn get<T: DeserializeOwned>(&self, kind: Kind, key: Hash) -> Option<T> {
        let bytes = read(&self.record(kind, key))?;
        let split = bytes.iter().position(|b| *b == b'\n')?;
        let (check, value) = (&bytes[..split], &bytes[split + 1..]);
        if check != Hash::of_bytes(value).to_string().as_bytes() {
            return None;
        }
        serde_json::from_slice(value).ok()
    }

    pub fn put<T: Serialize>(&self, kind: Kind, key: Hash, value: &T) -> Result<()> {
        let value = serde_json::to_vec(value).map_err(|e| Error(e.to_string()))?;
        let mut bytes = format!("{}\n", Hash::of_bytes(&value)).into_bytes();
        bytes.extend(value);
        self.publish_entry(&self.record(kind, key), &bytes)
    }

    fn blob(&self, blob: Hash) -> PathBuf {
        self.dir.join("cas").join(blob.to_string())
    }

    fn record(&self, kind: Kind, key: Hash) -> PathBuf {
        let folder = match kind {
            Kind::Actions => "actions",
            Kind::Scans => "scans",
            Kind::Stats => "stats",
        };
        self.dir.join(folder).join(key.to_string())
    }

    pub fn scratch_name(&self) -> String {
        format!("{}-{}", self.id, self.next.fetch_add(1, Ordering::Relaxed))
    }

    fn publish_entry(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.stored.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        self.publish(path, bytes)
    }

    /// Readers see all of a file or none of it.
    pub fn publish(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let aside = self.dir.join("tmp").join(self.scratch_name());
        let done = std::fs::write(&aside, bytes).and_then(|()| replace(&aside, path));
        done.map_err(|e| {
            let _ = std::fs::remove_file(&aside);
            Error(format!("cannot write to the cache at {}: {e}", path.display()))
        })
    }
}

/// A locked file that shows others that `id` runs.
fn take_lease(dir: &Path, id: &str) -> Result<File> {
    let path = dir.join("leases").join(id);
    loop {
        let lease = File::create(&path).and_then(|file| file.lock().map(|()| file));
        let lease = lease.map_err(|e| Error(format!("cannot lock {}: {e}", path.display())))?;
        // Another process may have taken it for a dead one's and removed it before we had the lock.
        if path.exists() {
            return Ok(lease);
        }
    }
}

/// What the cache in `dir` is called. If it has no name yet, it gets one made from `id`, which is never used twice.
fn name(dir: &Path, id: &str) -> Result<String> {
    let path = dir.join("name");
    let known =
        || std::fs::read_to_string(&path).ok().filter(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()));
    if let Some(name) = known() {
        return Ok(name);
    }
    let name = Hash::of_bytes(id.as_bytes()).to_string()[..16].to_string();
    // Without it, others may sweep our file away. Windows even removes a file that got another name since it was asked
    // to, and that would be the cache's name.
    let lease = take_lease(dir, id)?;
    let aside = dir.join("tmp").join(format!("{id}-name"));
    // Another process may do the same just now. With a lost name, all is well but for our leftovers, which may get a
    // day.
    let _ = std::fs::write(&aside, &name).and_then(|()| replace(&aside, &path));
    let _ = std::fs::remove_file(dir.join("leases").join(id));
    drop(lease);
    Ok(known().unwrap_or(name))
}

/// When the process with this lease opened the cache.
fn began(lease: &str) -> Option<SystemTime> {
    let since = u128::from_str_radix(lease.split('-').nth(1)?, 16).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_nanos(since.try_into().ok()?))
}

impl Drop for Cache {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.join("leases").join(&self.id));
        let _ = self.lease.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture {
        dir: tempfile::TempDir,
        cache: Cache,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("in"), "contents").unwrap();
        let cache = Cache::open(&dir.path().join("cache")).unwrap();
        Fixture { dir, cache }
    }

    fn files_under(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).unwrap().flatten() {
            if entry.path().is_dir() { found.extend(files_under(&entry.path())) } else { found.push(entry.path()) }
        }
        found
    }

    /// The one stored file that holds `text`.
    fn stored(cache: &Cache, text: &str) -> PathBuf {
        files_under(&cache.dir).into_iter().find(|p| fs::read_to_string(p).is_ok_and(|t| t.contains(text))).unwrap()
    }

    #[test]
    fn a_name_in_the_making_is_left_alone() {
        let f = fixture();
        let dir = f.dir.path().join("cache/v1");
        let aside = dir.join("tmp/1-2-3-name");
        let lease = take_lease(&dir, "1-2-3").unwrap();
        fs::write(&aside, "").unwrap();
        f.cache.sweep(f.dir.path().join("none").as_path());
        assert!(aside.exists());
        drop(lease);
        f.cache.sweep(f.dir.path().join("none").as_path());
        assert!(!aside.exists());
    }

    #[test]
    fn naming_a_cache_leaves_nothing_else() {
        let f = fixture();
        let dir = f.dir.path().join("cache/v1");
        assert!(dir.join("name").is_file());
        assert_eq!(fs::read_dir(dir.join("tmp")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(dir.join("leases")).unwrap().count(), 1);
    }

    #[test]
    fn a_file_and_a_record_come_back() {
        let f = fixture();
        let blob = f.cache.put_file(&f.dir.path().join("in")).unwrap();
        assert_eq!(blob, Hash::of_bytes(b"contents"));
        let out = f.dir.path().join("deep/er/out");
        assert!(f.cache.copy_out(blob, &out, f.dir.path()).unwrap());
        assert_eq!(fs::read_to_string(out).unwrap(), "contents");
        f.cache.put(Kind::Actions, blob, &vec!["a", "b"]).unwrap();
        assert_eq!(f.cache.get::<Vec<String>>(Kind::Actions, blob).unwrap(), ["a", "b"]);
        assert!(f.cache.get::<Vec<String>>(Kind::Scans, blob).is_none());
    }

    #[test]
    fn damaged_blob_is_removed_and_reported_missing() {
        let f = fixture();
        let blob = f.cache.put_file(&f.dir.path().join("in")).unwrap();
        let stored = stored(&f.cache, "contents");
        fs::write(&stored, "c0ntents").unwrap();
        let out = f.dir.path().join("out");
        assert!(!f.cache.copy_out(blob, &out, f.dir.path()).unwrap());
        assert!(!out.exists() && !stored.exists());
        assert!(!f.cache.copy_out(blob, &out, f.dir.path()).unwrap());
    }

    /// A linker or a debugger can have an output open.
    #[cfg(windows)]
    #[test]
    fn replacing_an_open_archive_retries() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = fixture();
        let out = f.dir.path().join("lib.a");
        fs::write(&out, "old").unwrap();
        const FILE_SHARE_READ: u32 = 1;
        let open = fs::File::options().read(true).share_mode(FILE_SHARE_READ).open(&out).unwrap();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(open);
        });
        write_whole(&out, b"new", &f.dir.path().join("aside")).unwrap();
        reader.join().unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"new");
    }

    /// Another build can be placing the same file, and have it open once it is there.
    #[cfg(windows)]
    #[test]
    fn a_file_someone_else_put_there_will_do() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = fixture();
        let blob = f.cache.put_file(&f.dir.path().join("in")).unwrap();
        let out = f.dir.path().join("out");
        fs::write(&out, "old").unwrap();
        const FILE_SHARE_READ: u32 = 1;
        let mut open = fs::File::options().write(true).share_mode(FILE_SHARE_READ).open(&out).unwrap();
        let other = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            std::io::Write::write_all(&mut open, b"contents").unwrap();
            std::thread::sleep(std::time::Duration::from_secs(4));
        });
        assert!(f.cache.copy_out(blob, &out, f.dir.path()).unwrap());
        other.join().unwrap();
    }

    #[test]
    fn storing_again_repairs_a_damaged_blob() {
        let f = fixture();
        let blob = f.cache.put_file(&f.dir.path().join("in")).unwrap();
        fs::write(stored(&f.cache, "contents"), "c0ntents").unwrap();
        assert_eq!(f.cache.put_file(&f.dir.path().join("in")).unwrap(), blob);
        assert!(f.cache.copy_out(blob, &f.dir.path().join("out"), f.dir.path()).unwrap());
    }

    #[test]
    fn truncated_entry_reads_as_none() {
        let f = fixture();
        let key = Hash::of_bytes(b"key");
        f.cache.put(Kind::Actions, key, &12345678).unwrap();
        let stored = stored(&f.cache, "12345678");
        let text = fs::read_to_string(&stored).unwrap();
        fs::write(&stored, &text[..text.len() - 1]).unwrap(); // 1234567 is valid JSON too
        assert_eq!(f.cache.get::<u64>(Kind::Actions, key), None);
    }

    // Permissions would be simpler, but they do not stop root, and CI runs as root.
    #[test]
    fn failed_write_publishes_nothing() {
        let f = fixture();
        let (key, tmp, aside) = (Hash::of_bytes(b"key"), f.cache.dir.join("tmp"), f.cache.dir.join("aside"));
        f.cache.put(Kind::Actions, key, &1).unwrap();

        // The unfinished file cannot be written: its folder is a file.
        fs::rename(&tmp, &aside).unwrap();
        fs::write(&tmp, "").unwrap();
        let failed = f.cache.put(Kind::Actions, key, &2);
        fs::remove_file(&tmp).unwrap();
        fs::rename(&aside, &tmp).unwrap();
        assert!(failed.is_err());
        assert_eq!(f.cache.get::<u64>(Kind::Actions, key), Some(1));

        // The finished file cannot be moved into place: a folder is there.
        let entry = stored(&f.cache, "\n1");
        fs::remove_file(&entry).unwrap();
        fs::create_dir(&entry).unwrap();
        fs::write(entry.join("full"), "").unwrap();
        assert!(f.cache.put(Kind::Actions, key, &2).is_err());
        assert_eq!(f.cache.get::<u64>(Kind::Actions, key), None);
        assert!(files_under(&tmp).is_empty());
    }

    #[test]
    fn copy_out_to_an_existing_correct_file_writes_nothing() {
        let f = fixture();
        let blob = f.cache.put_file(&f.dir.path().join("in")).unwrap();
        let out = f.dir.path().join("out");
        fs::write(&out, "contents").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(1000);
        fs::File::options().write(true).open(&out).unwrap().set_modified(old).unwrap();
        assert!(f.cache.copy_out(blob, &out, f.dir.path()).unwrap());
        assert_eq!(fs::metadata(&out).unwrap().modified().unwrap(), old);
        fs::write(&out, "wrong").unwrap();
        assert!(f.cache.copy_out(blob, &out, f.dir.path()).unwrap());
        assert_eq!(fs::read_to_string(&out).unwrap(), "contents");
    }
}
