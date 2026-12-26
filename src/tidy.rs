//! Removes Robin's own files that nobody needs any more.
use crate::budget::Claims;
use crate::cache::Cache;
use crate::files::{Hash, write_whole};
use crate::layout::{self, since};
use crate::manifest::Workspace;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

/// Files that builds put there again whenever they need them.
const FOLDERS: [&str; 4] = [layout::BMI, layout::GEN, layout::LINK, layout::RUN];
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long an unused file stays, so that going back and forth between branches costs nothing.
const UNUSED: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// How long what a link list named stays after that, for whoever still links by the list as it was.
const READ: Duration = Duration::from_secs(60 * 60);
/// The files of a build's outputs, each with the target that made it, or `of_test`.
pub type Placed = BTreeMap<String, String>;

const TEST: &str = "\0test ";

/// How the record names the test `name`, which may have the name of a target too.
pub fn of_test(name: &str) -> String {
    format!("{TEST}{name}")
}

/// The file in a folder of Cargo's that says when it was last used.
pub const CARGO_USED: &str = "used";

/// What whoever uses or removes that folder has to claim.
pub fn cargo_claim(folder: &Path) -> Hash {
    Hash::of(&[b"cargo", folder.display().to_string().as_bytes()])
}

/// Whether it is time to look for unused files, which is once a day.
pub fn is_due(root: &Path) -> bool {
    !std::fs::metadata(root.join(layout::SWEPT)).is_ok_and(|about| since(about.modified()) < DAY)
}

/// Removes the files that no build has used for long, if it is time for that.
pub fn sweep(root: &Path, cache: &Cache) {
    if !is_due(root) || std::fs::write(root.join(layout::SWEPT), "").is_err() {
        return;
    }
    FOLDERS.iter().for_each(|folder| _ = sweep_folder(&root.join(folder)));
    // A dependency is made again from the cache.
    for name in names(&root.join(layout::FETCHED)) {
        let record = root.join(layout::FETCHED).join(&name);
        if std::fs::metadata(&record).is_ok_and(|about| since(about.accessed()) > UNUSED)
            && is_removed(&root.join(layout::fetch(&name)))
        {
            let _ = std::fs::remove_file(record);
        }
    }
    let claims = Claims::new(cache);
    for name in names(&root.join(layout::CARGO)) {
        let folder = root.join(layout::CARGO).join(name);
        let Ok(Some(_claim)) = claims.try_claim(cargo_claim(&folder)) else { continue };
        let last = std::fs::metadata(folder.join(CARGO_USED)).and_then(|about| about.accessed());
        if since(last.or_else(|_| std::fs::metadata(&folder)?.modified())) > UNUSED {
            is_removed(&folder);
        }
    }
}

/// The file in the folder of a link list's archive or object that says since when no list names it.
const UNLISTED: &str = "unlisted";

/// What whoever lists or removes that folder has to claim.
pub fn listed_claim(folder: &Path) -> Hash {
    Hash::of(&[b"listed", folder.display().to_string().as_bytes()])
}

/// Keeps that folder for a list that is yet to be written. For whoever has claimed it.
pub fn will_list(folder: &Path) {
    let _ = std::fs::remove_file(folder.join(UNLISTED));
}

/// Removes the archives and objects that link lists named once and none does now. They are large, and there is a new one
/// after each change.
pub fn unlisted(root: &Path, cache: &Cache) {
    let mut listed = BTreeSet::new();
    // Without knowing all that is listed, nothing can go.
    if !add_listed(&root.join(layout::OUT), &mut listed) {
        return;
    }
    let claims = Claims::new(cache);
    // The other link inputs are files.
    for name in names(&root.join(layout::LINK)) {
        let path = format!("{}/{name}", layout::LINK);
        let folder = root.join(&path);
        if !folder.is_dir() {
            continue;
        }
        if listed.contains(&path) {
            will_list(&folder);
            continue;
        }
        let mark = folder.join(UNLISTED);
        if !mark.exists() {
            let _ = std::fs::write(&mark, "");
            continue;
        }
        let is_old = || std::fs::metadata(&mark).is_ok_and(|about| since(about.modified()) > READ);
        // Another build may be about to list it, and has then removed the mark.
        if is_old()
            && let Ok(Some(_claim)) = claims.try_claim(listed_claim(&folder))
            && is_old()
        {
            is_removed(&folder);
        }
    }
}

/// Adds the folders of all that the link lists in `folder` name. False if one cannot be read.
fn add_listed(folder: &Path, listed: &mut BTreeSet<String>) -> bool {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    entries.into_iter().all(|entry| {
        let Ok(entry) = entry else { return false };
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            return add_listed(&path, listed);
        }
        if !path.to_string_lossy().ends_with(layout::LIST_ENDING) {
            return true;
        }
        let Ok(bytes) = std::fs::read(&path) else { return false };
        let Ok(list) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return false };
        for key in ["archives", "objects"] {
            let paths = list[key].as_array().into_iter().flatten().filter_map(|named| named["path"].as_str());
            listed.extend(paths.filter_map(|path| Some(path.rsplit_once('/')?.0.to_string())));
        }
        true
    })
}

/// Removes the folders for the outputs of compile commands whose targets or builds the workspace no longer has.
pub fn compile_commands(ws: &Workspace) {
    let all = ws.root.join(layout::COMPDB);
    for build in names(&all) {
        if !has(ws.builds.keys(), &build) {
            is_removed(&all.join(build));
            continue;
        }
        for target in names(&all.join(&build)).into_iter().filter(|name| !has(ws.libraries.keys(), name)) {
            is_removed(&all.join(&build).join(target));
        }
    }
}

/// Whether the folder `folder` is that of one of `names`, or has it inside: a name may have a `/`.
fn has<'n>(mut names: impl Iterator<Item = &'n String>, folder: &str) -> bool {
    names.any(|name| name.split('/').next() == Some(folder))
}

/// The names in a folder; none, if it is not there.
fn names(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter_map(|entry| entry.file_name().into_string().ok()).collect()
}

/// Removes a folder. True if it is gone.
fn is_removed(folder: &Path) -> bool {
    std::fs::remove_dir_all(folder).is_ok() || !folder.exists()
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
    for build in names(&root.join(layout::WHY)).into_iter().filter(|build| !has_build(build)) {
        let _ = std::fs::remove_file(root.join(layout::WHY).join(build));
    }
    let records = root.join(layout::PLACED);
    let mut builds: BTreeSet<String> = new.keys().cloned().collect();
    builds.extend(names(&records));
    for build in builds {
        let (record, folder) = (records.join(&build), root.join(layout::OUT).join(&build));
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
            let aside = root.join(layout::TMP).join(cache.scratch_name());
            let _ = write_whole(&record, &serde_json::to_vec(&now).unwrap_or_default(), &aside);
        }
    }
}
