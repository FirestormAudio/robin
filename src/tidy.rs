//! Removes Robin's own files that nobody needs any more.
use crate::budget::{Claim, Claims};
use crate::cache::Cache;
use crate::files::{Hash, write_whole};
use crate::layout::{self, since};
use crate::manifest::{Product, Workspace};
use crate::schedule::AGAIN;
use crate::{Error, Result, thin};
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
/// The files of a build's outputs, each with the target that made it, `of_test` or `of_product`.
pub type Placed = BTreeMap<String, String>;

const TEST: &str = "\0test ";

/// How the record names the test `name`, which may have the name of a target too.
pub fn of_test(name: &str) -> String {
    format!("{TEST}{name}")
}

const PRODUCT: &str = "\0product ";

/// How the record names the product `name`.
pub fn of_product(name: &str) -> String {
    format!("{PRODUCT}{name}")
}

pub fn is_product(owner: &str) -> bool {
    owner.starts_with(PRODUCT)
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
fn listed_claim(folder: &Path) -> Hash {
    Hash::of(&[b"listed", folder.display().to_string().as_bytes()])
}

/// Keeps the folder of `path`, an archive or object for a link list, for as long as whoever reads a list may take, even if
/// no list names it yet. If this returns a claim, hold it until the file is there.
pub fn keep(claims: &Claims, path: &Path) -> Result<Option<Claim>> {
    let folder = path.parent().expect("it has a folder of its own");
    let mark = folder.join(UNLISTED);
    // It goes only some time after it got a mark. Others hold the claim for as long as it takes to move or copy a file.
    while mark.exists() {
        if let Some(claim) = claims.try_claim(listed_claim(folder))? {
            let _ = std::fs::remove_file(mark);
            return Ok(Some(claim));
        }
        std::thread::sleep(AGAIN);
    }
    Ok(None)
}

/// Removes the archives and objects that link lists named once and none does now. They are large, and there is a new one
/// after each change.
pub fn unlisted(root: &Path, cache: &Cache) {
    let mut listed = BTreeSet::new();
    // Without knowing all that is listed, nothing can go.
    if !add_listed(root, &root.join(layout::OUT), &mut listed) {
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
            let _ = std::fs::remove_file(folder.join(UNLISTED));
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
            // All at once, so that nobody finds a part of it.
            let aside = root.join(layout::TMP).join(cache.scratch_name());
            if std::fs::rename(&folder, &aside).is_ok() {
                is_removed(&aside);
            }
        }
    }
}

/// Adds the folders of all that the link lists in `folder` name, and of what their archives name. False if one cannot be
/// read.
fn add_listed(root: &Path, folder: &Path, listed: &mut BTreeSet<String>) -> bool {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    entries.into_iter().all(|entry| {
        let Ok(entry) = entry else { return false };
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            return add_listed(root, &path, listed);
        }
        if !path.to_string_lossy().ends_with(layout::LIST_ENDING) {
            return true;
        }
        let Ok(bytes) = std::fs::read(&path) else { return false };
        let Ok(list) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return false };
        for key in ["archives", "objects"] {
            for path in list[key].as_array().into_iter().flatten().filter_map(|named| named["path"].as_str()) {
                let Some((folder, _)) = path.rsplit_once('/') else { continue };
                // Several builds may list it.
                if !listed.insert(folder.to_string()) || key == "objects" {
                    continue;
                }
                let Some(members) = thin::members(&root.join(path)) else { return false };
                listed.extend(members.iter().filter_map(|path| {
                    let (folder, _) = path.strip_prefix("../")?.split_once('/')?;
                    Some(format!("{}/{folder}", layout::LINK))
                }));
            }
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

/// Waits until nobody else changes the record of `build`, or moves or removes what is on it, and keeps others from it.
pub fn placing(root: &Path, claims: &Claims, build: &str) -> Result<Claim> {
    let folder = root.join(layout::OUT).join(build);
    let key = Hash::of(&[b"placing", folder.display().to_string().as_bytes()]);
    loop {
        if let Some(claim) = claims.try_claim(key)? {
            return Ok(claim);
        }
        std::thread::sleep(AGAIN);
    }
}

fn read_record(root: &Path, build: &str) -> Placed {
    let bytes = std::fs::read(root.join(layout::PLACED).join(build)).ok();
    bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn write_record(root: &Path, cache: &Cache, build: &str, now: &Placed) -> Result<()> {
    let _ = std::fs::create_dir_all(root.join(layout::TMP));
    let aside = root.join(layout::TMP).join(cache.scratch_name());
    let bytes = serde_json::to_vec(now).expect("it is only text");
    write_whole(&root.join(layout::PLACED).join(build), &bytes, &aside)
}

/// Puts `new` on the record of `build`, for whoever holds the claim of `placing`.
pub fn record(root: &Path, cache: &Cache, build: &str, new: Placed) -> Result<()> {
    let before = read_record(root, build);
    let mut now = before.clone();
    now.extend(new);
    if now == before { Ok(()) } else { write_record(root, cache, build, &now) }
}

/// Removes the outputs of `build` for which `is_old` holds, given the path and the owner, and takes them off the
/// record. `also` may be there without being on it.
pub fn clear(root: &Path, cache: &Cache, build: &str, also: Placed, is_old: impl Fn(&str, &str) -> bool) -> Result<()> {
    let _claim = placing(root, &Claims::new(cache), build)?;
    let before = read_record(root, build);
    let mut all = also;
    all.extend(before.clone());
    let (old, now): (Placed, Placed) = all.into_iter().partition(|(file, owner)| is_old(file, owner));
    for file in old.keys() {
        let removed = remove_output(&root.join(layout::OUT).join(build), file);
        removed.map_err(|e| Error(format!("cannot remove {}: {e}", layout::output(build, file))))?;
    }
    if now == before { Ok(()) } else { write_record(root, cache, build, &now) }
}

/// Removes `file` from `folder`, and its own folders too if nothing else is in them. It may not be there.
fn remove_output(folder: &Path, file: &str) -> std::io::Result<()> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let path = folder.join(file);
    // Where a file was, there may be a folder now.
    if !path.symlink_metadata().is_ok_and(|about| about.is_dir()) {
        match std::fs::remove_file(&path) {
            Err(e) if ![NotFound, NotADirectory].contains(&e.kind()) => return Err(e),
            _ => {}
        }
    }
    let inner = path.ancestors().take_while(|dir| *dir != folder);
    // Neither is a folder that is not there a reason to leave the one around it.
    inner.for_each(|dir| _ = std::fs::remove_dir(dir));
    Ok(())
}

/// Whether `build` still has the file `path` from `owner`, as the record names it.
pub fn is_wanted(ws: &Workspace, build: &str, path: &str, owner: &str) -> bool {
    let has = |target: &str| ws.libraries.get(target).filter(|l| ws.is_in(build, &l.settings.only));
    if let Some(name) = owner.strip_prefix(PRODUCT) {
        let product = ws.products.get(name).filter(|product| ws.is_in(build, &product.only));
        let has_all = |product: &Product| product.needs(ws).iter().all(|need| has(need).is_some());
        return product.is_some_and(|p| has_all(p) && p.outputs.iter().any(|output| output == path));
    }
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
    let claims = Claims::new(cache);
    let mut builds: BTreeSet<String> = new.keys().cloned().collect();
    builds.extend(names(&records));
    for build in builds {
        let Ok(_claim) = placing(root, &claims, &build) else { continue };
        let folder = root.join(layout::OUT).join(&build);
        let before = read_record(root, &build);
        let mut now = before.clone();
        now.extend(new.remove(&build).unwrap_or_default());
        now.retain(|file, owner| {
            if has_build(&build) && is_wanted(&build, file, owner) {
                return true;
            }
            // One that cannot be removed now, such as a program that runs, stays on record.
            remove_output(&folder, file).is_err()
        });
        if now.is_empty() {
            let _ = std::fs::remove_file(records.join(&build));
            // If anything else is in it, it stays.
            let _ = std::fs::remove_dir(&folder);
        } else if now != before {
            let _ = write_record(root, cache, &build, &now);
        }
    }
}
