//! Where Robin keeps its own files in a workspace. All paths are relative to the workspace.
use std::fmt::Display;
use std::fs::{File, FileTimes};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Unfinished files, in a folder for each run.
pub const TMP: &str = ".robin/tmp";
pub const IGNORE: &str = ".robin/.gitignore";
/// What the last run knew of the workspace's files.
pub const HASHES: &str = ".robin/hashes.json";
/// Links to toolchains.
pub const TOOLCHAINS: &str = ".robin/tc";
/// Dependencies, and for each a file that says what was last put in its folder.
pub const FETCH: &str = ".robin/fetch";
pub const FETCHED: &str = ".robin/fetched";
/// Generated sources, by their contents.
pub const GEN: &str = ".robin/gen";
/// BMIs, link inputs and programs, by their contents.
pub const BMI: &str = ".robin/bmi";
pub const LINK: &str = ".robin/link";
pub const RUN: &str = ".robin/run";
/// The folders in which Cargo works.
pub const CARGO: &str = ".robin/cargo";
/// Each build's folder of outputs, and for each a list of what Robin has put there.
pub const OUT: &str = ".robin/out";
pub const PLACED: &str = ".robin/placed";
/// How the name of a link list ends.
pub const LIST_ENDING: &str = ".link.json";
/// The folders for the outputs of compile commands.
pub const COMPDB: &str = ".robin/compdb";
pub const COMPDB_LOCK: &str = ".robin/compdb.lock";
/// What the last run of each build did, and from what.
pub const WHY: &str = ".robin/why";
/// Says when unused files were last looked for.
pub const SWEPT: &str = ".robin/swept";

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub fn is_own(path: &str) -> bool {
    path.starts_with(".robin/")
}

/// The folder of dependency `name`.
pub fn fetch(name: &str) -> String {
    format!("{FETCH}/{name}")
}

/// The folder in `kind`, one of those above, for something with the contents `hash`.
pub fn by_contents(kind: &str, hash: impl Display) -> String {
    format!("{kind}/{}", &hash.to_string()[..16])
}

/// Where the compiler can read a BMI. How its name has to end depends on the compiler.
pub fn bmi(hash: impl Display, ending: &str) -> String {
    format!("{BMI}/{hash}.{ending}")
}

pub fn link_input(hash: impl Display, ending: &str) -> String {
    format!("{LINK}/{hash}.{ending}")
}

/// Where an archive or an object that a link list may name is. Thin archives rely on that.
pub fn listed(hash: impl Display, name: &str) -> String {
    format!("{}/{name}", by_contents(LINK, hash))
}

/// Where a file in a build's folder of outputs is.
pub fn output(build: &str, file: &str) -> String {
    format!("{OUT}/{build}/{file}")
}

/// The path of a source without those parts of it that Robin made up.
pub fn own_name(source: &str) -> &str {
    let within = |folder: &str| source.strip_prefix(folder)?.strip_prefix('/');
    let generated = || Some(within(GEN)?.split_once('/')?.1);
    within(FETCH).or_else(generated).unwrap_or(source)
}

/// How long ago `time` was; no time at all, if it is yet to come.
pub fn since(time: std::io::Result<SystemTime>) -> Duration {
    time.ok().and_then(|time| SystemTime::now().duration_since(time).ok()).unwrap_or_default()
}

/// Marks a file as used, since those that nobody uses for long are removed. Once a day is enough.
pub fn used(path: &Path) {
    if since(std::fs::metadata(path).and_then(|about| about.accessed())) > DAY {
        // Failing that, it is only made again some day.
        let _ = File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_times(FileTimes::new().set_accessed(SystemTime::now())));
    }
}
