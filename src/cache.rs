//! The store every checkout of this user shares: file contents by hash, and small records by key.
use crate::files::Hash;
use crate::{Error, Result, fail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Actions,
    Scans,
    Stats,
}

pub struct Cache {
    /// The folder for this version of the layout.
    pub dir: PathBuf,
    /// Starts the names of this process's scratch files.
    id: String,
    next: AtomicU64,
}

impl Cache {
    pub fn open(dir: &Path) -> Result<Cache> {
        let dir = dir.join("v1");
        for folder in ["cas", "actions", "scans", "stats", "locks", "leases", "tmp"] {
            if let Err(e) = std::fs::create_dir_all(dir.join(folder)) {
                fail!("cannot create the cache folder {}: {e}", dir.join(folder).display());
            }
        }
        Ok(Cache { dir, id: std::process::id().to_string(), next: AtomicU64::new(0) })
    }

    /// Stores a file's contents.
    pub fn put_file(&self, path: &Path) -> Result<Hash> {
        let bytes = std::fs::read(path).map_err(|e| Error(format!("cannot read {}: {e}", path.display())))?;
        let hash = Hash::of_bytes(&bytes);
        if !self.has(hash) {
            self.publish(&self.blob(hash), &bytes)?;
        }
        Ok(hash)
    }

    /// Whether the contents are stored. They may still turn out to be damaged.
    pub fn has(&self, blob: Hash) -> bool {
        self.blob(blob).is_file()
    }

    /// Puts stored contents at `dst`, unless they are there already. False if the cache has lost or damaged them; a
    /// damaged copy is removed.
    pub fn copy_out(&self, blob: Hash, dst: &Path) -> Result<bool> {
        if std::fs::read(dst).is_ok_and(|b| Hash::of_bytes(&b) == blob) {
            return Ok(true);
        }
        let stored = self.blob(blob);
        let Ok(bytes) = std::fs::read(&stored) else { return Ok(false) };
        if Hash::of_bytes(&bytes) != blob {
            let _ = std::fs::remove_file(stored);
            return Ok(false);
        }
        write_whole(dst, &bytes, &self.scratch_name())?;
        Ok(true)
    }

    /// None if there is no record, or it is damaged.
    pub fn get<T: DeserializeOwned>(&self, kind: Kind, key: Hash) -> Option<T> {
        let bytes = std::fs::read(self.record(kind, key)).ok()?;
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
        self.publish(&self.record(kind, key), &bytes)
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

    /// Readers see all of a file or none of it.
    fn publish(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let aside = self.dir.join("tmp").join(self.scratch_name());
        let done = std::fs::write(&aside, bytes).and_then(|()| replace(&aside, path));
        done.map_err(|e| {
            let _ = std::fs::remove_file(&aside);
            Error(format!("cannot write to the cache at {}: {e}", path.display()))
        })
    }
}

/// Writes `path` in one step, by way of a file beside it.
pub fn write_whole(path: &Path, bytes: &[u8], unique: &str) -> Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let aside = parent.join(format!(".robin-{unique}"));
    let done = std::fs::create_dir_all(parent)
        .and_then(|()| std::fs::write(&aside, bytes))
        .and_then(|()| replace(&aside, path));
    done.map_err(|e| {
        let _ = std::fs::remove_file(&aside);
        Error(format!("cannot write {}: {e}", path.display()))
    })
}

/// Renames over `to`. Windows refuses while another process has `to` open, so there it tries for a while.
fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied && tries < 100 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            done => return done,
        }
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
        files_under(&cache.dir).into_iter().find(|p| fs::read_to_string(p).unwrap().contains(text)).unwrap()
    }

    #[test]
    fn a_file_and_a_record_come_back() {
        let f = fixture();
        let blob = f.cache.put_file(&f.dir.path().join("in")).unwrap();
        assert_eq!(blob, Hash::of_bytes(b"contents"));
        let out = f.dir.path().join("deep/er/out");
        assert!(f.cache.copy_out(blob, &out).unwrap());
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
        assert!(!f.cache.copy_out(blob, &out).unwrap());
        assert!(!out.exists() && !stored.exists());
        assert!(!f.cache.copy_out(blob, &out).unwrap());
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

    #[cfg(unix)]
    #[test]
    fn failed_write_publishes_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        let key = Hash::of_bytes(b"key");
        f.cache.put(Kind::Actions, key, &1).unwrap();
        let folder = stored(&f.cache, "\n1").parent().unwrap().to_path_buf();
        let set = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
        set(0o500);
        let failed = f.cache.put(Kind::Actions, key, &2);
        set(0o700);
        assert!(failed.is_err());
        assert_eq!(f.cache.get::<u64>(Kind::Actions, key), Some(1));
        assert!(files_under(&f.cache.dir.join("tmp")).is_empty());
    }

    #[test]
    fn copy_out_to_an_existing_correct_file_writes_nothing() {
        let f = fixture();
        let blob = f.cache.put_file(&f.dir.path().join("in")).unwrap();
        let out = f.dir.path().join("out");
        fs::write(&out, "contents").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(1000);
        fs::File::options().write(true).open(&out).unwrap().set_modified(old).unwrap();
        assert!(f.cache.copy_out(blob, &out).unwrap());
        assert_eq!(fs::metadata(&out).unwrap().modified().unwrap(), old);
        fs::write(&out, "wrong").unwrap();
        assert!(f.cache.copy_out(blob, &out).unwrap());
        assert_eq!(fs::read_to_string(&out).unwrap(), "contents");
    }
}
