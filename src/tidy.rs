//! Removes Robin's own files that nobody needs any more.
use crate::cache::{Cache, write_whole};
use crate::manifest::Workspace;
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

/// The files of a build's outputs, each with the target that made it, or `of_test`.
pub type Placed = BTreeMap<String, String>;

const TEST: &str = "\0test ";

/// How the record names the test `name`, which may have the name of a target too.
pub fn of_test(name: &str) -> String {
    format!("{TEST}{name}")
}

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
        outputs(root, cache, BTreeMap::from([(build.to_string(), new)]), |_| true, |_, _, _| true);
    }
}

/// Whether `build` still has the file `path` from `owner`, as the record names it.
pub fn is_wanted(ws: &Workspace, build: &str, path: &str, owner: &str) -> bool {
    let has = |target: &str| ws.libraries.get(target).filter(|l| ws.is_in(build, &l.settings.only));
    let Some(test) = owner.strip_prefix(TEST) else { return has(owner).is_some_and(|l| l.output(owner) == path) };
    let has_program = |name: &str| has(name).is_some() || !ws.libraries.contains_key(name);
    let test = ws.tests.get(test).filter(|test| ws.is_in(build, &test.only) && has_program(&test.run));
    test.is_some_and(|test| test.output.as_deref() == Some(path))
}

/// Adds to the record of what is in the builds' folders of outputs, and removes what the workspace no longer has.
/// `is_wanted` gets a build, a file and its owner.
pub fn outputs(
    root: &Path,
    cache: &Cache,
    mut new: BTreeMap<String, Placed>,
    has_build: impl Fn(&str) -> bool,
    is_wanted: impl Fn(&str, &str, &str) -> bool,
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
        now.retain(|file, owner| {
            if has_build(&build) && is_wanted(&build, file, owner) {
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
