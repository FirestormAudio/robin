//! Removes Robin's own files that nobody needs any more.
use crate::cache::{Cache, write_whole};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, FileTimes};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Files that builds put there again whenever they need them.
const FOLDERS: [&str; 4] = [".robin/bmi", ".robin/gen", ".robin/link", ".robin/run"];
/// Says when we last looked for unused ones.
const SWEPT: &str = ".robin/swept";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long an unused file stays, so that going back and forth between branches costs nothing.
const UNUSED: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// For each build, what Robin has put in its folder of outputs, each with its target.
const PLACED: &str = ".robin/placed";

/// The files of a build's outputs, each with the target that made it.
pub type Placed = BTreeMap<String, String>;

/// How long ago `time` was; no time at all, if it is yet to come.
fn since(time: std::io::Result<SystemTime>) -> Duration {
    time.ok().and_then(|time| SystemTime::now().duration_since(time).ok()).unwrap_or_default()
}

/// Marks a file in one of `FOLDERS` as used. Once a day is enough.
pub fn used(path: &Path) {
    if since(std::fs::metadata(path).and_then(|about| about.accessed())) > DAY {
        // Failing that, it is only made again some day.
        let _ = File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_times(FileTimes::new().set_accessed(SystemTime::now())));
    }
}

/// Removes the files that no build has used for long. It does so once a day.
pub fn sweep(root: &Path) {
    let marker = root.join(SWEPT);
    if std::fs::metadata(&marker).is_ok_and(|about| since(about.modified()) < DAY) {
        return;
    }
    if std::fs::write(&marker, "").is_ok() {
        FOLDERS.iter().for_each(|folder| _ = sweep_folder(&root.join(folder)));
    }
}

/// True if nothing is left.
fn sweep_folder(folder: &Path) -> bool {
    let mut empty = true;
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        let gone = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            sweep_folder(&path) && std::fs::remove_dir(&path).is_ok()
        } else {
            let old = entry.metadata().is_ok_and(|about| since(about.accessed()) > UNUSED);
            old && std::fs::remove_file(&path).is_ok()
        };
        empty &= gone;
    }
    empty
}

/// Adds to the record of what is in a build's folder of outputs.
pub fn placed(root: &Path, cache: &Cache, build: &str, new: Placed) {
    if !new.is_empty() {
        outputs(root, cache, BTreeMap::from([(build.to_string(), new)]), |_| true, |_| true);
    }
}

/// Adds to the record of what is in the builds' folders of outputs, and removes what came from targets and builds
/// that the workspace no longer has.
pub fn outputs(
    root: &Path,
    cache: &Cache,
    mut new: BTreeMap<String, Placed>,
    has_build: impl Fn(&str) -> bool,
    has_target: impl Fn(&str) -> bool,
) {
    let records = root.join(PLACED);
    let mut builds: BTreeSet<String> = new.keys().cloned().collect();
    let listed = std::fs::read_dir(&records).into_iter().flatten().flatten();
    builds.extend(listed.filter_map(|entry| entry.file_name().into_string().ok()));
    for build in builds {
        let (record, folder) = (records.join(&build), root.join(".robin/out").join(&build));
        let read = |bytes: Vec<u8>| serde_json::from_slice::<Placed>(&bytes).ok();
        let before = std::fs::read(&record).ok().and_then(read).unwrap_or_default();
        let mut now = before.clone();
        now.extend(new.remove(&build).unwrap_or_default());
        now.retain(|file, target| {
            if has_build(&build) && has_target(target) {
                return true;
            }
            let path = folder.join(file);
            // One that cannot be removed now, such as a program that runs, stays on record.
            if std::fs::remove_file(&path).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
                return true;
            }
            // Its folders go too, if nothing else is in them.
            let inner = path.ancestors().skip(1).take_while(|dir| *dir != folder);
            inner.take_while(|dir| std::fs::remove_dir(dir).is_ok()).for_each(drop);
            false
        });
        if now.is_empty() {
            let _ = std::fs::remove_file(&record);
            // If anything else is in it, it stays.
            let _ = std::fs::remove_dir(&folder);
        } else if now != before {
            let aside = root.join(".robin/tmp").join(cache.scratch_name());
            let _ = write_whole(&record, &serde_json::to_vec(&now).unwrap_or_default(), &aside);
        }
    }
}
