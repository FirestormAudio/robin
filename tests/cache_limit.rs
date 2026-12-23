//! The cache's limit: what goes, when, and that no build suffers from it.
mod common;
use common::{Report, Space, files, stderr};
use robin::cache::{Cache, Kind};
use robin::files::Hash;
use robin::trim::trim;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MINUTE: Duration = Duration::from_secs(60);

struct Fixture {
    dir: tempfile::TempDir,
    cache: Cache,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(&dir.path().join("cache")).unwrap();
        Fixture { dir, cache }
    }

    /// Stores 1000 bytes that were last used so many minutes ago.
    fn store(&self, letter: char, minutes: u32) -> Hash {
        let file = self.dir.path().join("in");
        fs::write(&file, letter.to_string().repeat(1000)).unwrap();
        let blob = self.cache.put_file(&file).unwrap();
        age(&self.cache.dir.join("cas").join(blob.to_string()), MINUTE * minutes);
        blob
    }
}

fn age(path: &Path, by: Duration) {
    fs::File::options().write(true).open(path).unwrap().set_modified(SystemTime::now() - by).unwrap();
}

fn size(s: &Space) -> u64 {
    files(&s.cache).iter().map(|f| f.metadata().unwrap().len()).sum()
}

fn build(s: &Space, limit: &str) -> Report {
    let report = s.root.join("../report.json");
    let out = s.command(&["debug"]).env("ROBIN_CACHE_SIZE", limit).arg("--report").arg(&report).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    serde_json::from_slice(&fs::read(report).unwrap()).unwrap()
}

#[test]
fn the_least_recently_used_go_first() {
    let f = Fixture::new();
    let (old, older, new) = (f.store('a', 200), f.store('b', 300), f.store('c', 100));
    // Every kind of use counts.
    let (asked, copied, again) = (f.store('d', 400), f.store('e', 400), f.store('f', 400));
    assert!(f.cache.has(asked));
    assert!(f.cache.copy_out(copied, &f.dir.path().join("out"), f.dir.path()).unwrap());
    fs::write(f.dir.path().join("in"), "f".repeat(1000)).unwrap();
    f.cache.put_file(&f.dir.path().join("in")).unwrap();
    assert_eq!(trim(&f.cache, 5500).unwrap(), 2000);
    assert_eq!([old, older, new, asked, copied, again].map(|b| f.cache.has(b)), [false, false, true, true, true, true]);
}

#[test]
fn a_record_that_is_read_counts_as_used() {
    let f = Fixture::new();
    let (read, unread) = (Hash::of_bytes(b"1"), Hash::of_bytes(b"2"));
    for key in [read, unread] {
        f.cache.put(Kind::Actions, key, &"x".repeat(1000)).unwrap();
        age(&f.cache.dir.join("actions").join(key.to_string()), MINUTE * 200);
    }
    assert!(f.cache.get::<String>(Kind::Actions, read).is_some());
    trim(&f.cache, 1500).unwrap();
    let left = [read, unread].map(|key| f.cache.get::<String>(Kind::Actions, key).is_some());
    assert_eq!(left, [true, false]);
}

#[test]
fn trimming_stops_at_80_percent() {
    let f = Fixture::new();
    for (i, letter) in ('a'..='k').enumerate() {
        f.store(letter, 100 + i as u32);
    }
    assert_eq!(trim(&f.cache, 11_000).unwrap(), 0);
    assert_eq!(trim(&f.cache, 10_000).unwrap(), 3000);
    assert_eq!(fs::read_dir(f.cache.dir.join("cas")).unwrap().count(), 8);
}

#[test]
fn nothing_a_running_build_uses_is_removed() {
    let f = Fixture::new();
    let running = Cache::open(&f.dir.path().join("cache")).unwrap();
    // It may not have marked the first as used again, since that was done less than an hour before it began.
    let (maybe, unused) = (f.store('a', 50), f.store('b', 70));
    trim(&f.cache, 100).unwrap();
    assert_eq!([maybe, unused].map(|b| f.cache.has(b)), [true, false]);
    drop(running);
    trim(&f.cache, 100).unwrap();
    assert!(!f.cache.has(maybe));
}

#[test]
fn a_trimmed_result_is_built_again() {
    let s = Space::small();
    let all = build(&s, "1G");
    let outputs = s.outputs();
    let whole = size(&s);
    s.put("app/more.cpp", "int more;\n");
    s.edit("app/robin.toml", "\"app.cpp\"", "\"app.cpp\", \"more.cpp\"");
    build(&s, "10K");
    assert!(size(&s) < whole / 10, "{} of {whole}", size(&s));
    s.edit("app/robin.toml", "\"app.cpp\", \"more.cpp\"", "\"app.cpp\"");
    fs::remove_dir_all(s.root.join(".robin")).unwrap();
    assert_eq!(build(&s, "1G").list(), all.list());
    assert_eq!(s.outputs(), outputs);
}

#[test]
fn a_build_with_nothing_to_do_does_not_measure() {
    let s = Space::small();
    build(&s, "1G");
    let before = files(&s.cache);
    assert!(build(&s, "10K").list().is_empty());
    let gone: Vec<&PathBuf> = before.iter().filter(|f| !f.exists()).collect();
    assert!(gone.is_empty(), "{gone:?}");
}

#[test]
fn a_failed_build_trims_too() {
    let s = Space::small();
    build(&s, "1G");
    let whole = size(&s);
    s.put("app/more.cpp", "int more;\n");
    s.put("app/wrong.cpp", "wrong\n");
    s.edit("app/robin.toml", "\"app.cpp\"", "\"app.cpp\", \"more.cpp\", \"wrong.cpp\"");
    let out = s.command(&["debug", "-k"]).env("ROBIN_CACHE_SIZE", "10K").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(size(&s) < whole / 10, "{} of {whole}", size(&s));
}

/// A limit below what one of them needs, so each takes away what the others have just made.
#[test]
fn builds_that_trim_at_once_all_succeed() {
    let shared = tempfile::tempdir().unwrap();
    std::thread::scope(|scope| {
        for i in 0..4 {
            let shared = shared.path();
            scope.spawn(move || {
                let mut s = Space::small();
                s.cache = shared.into();
                s.edit("app/robin.toml", "\"app.cpp\"", "\"app.cpp\", \"more.cpp\"");
                for round in 0..4 {
                    s.put("app/more.cpp", &format!("int more_{i}_{round};\n"));
                    build(&s, "1K");
                }
            });
        }
    });
}

#[test]
fn a_wrong_size_is_an_error() {
    let s = Space::small();
    let out = s.command(&["debug"]).env("ROBIN_CACHE_SIZE", "plenty").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("ROBIN_CACHE_SIZE must be a size such as 20G or 500M, not `plenty`"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn an_empty_size_is_none() {
    let s = Space::small();
    build(&s, "");
}

/// One that began before this build may still think that it is unused.
#[test]
fn what_is_verified_counts_as_used_at_once() {
    let f = Fixture::new();
    let blob = f.store('a', 10);
    let path = f.cache.dir.join("cas").join(blob.to_string());
    assert!(f.cache.verify(blob));
    let marked = fs::metadata(path).unwrap().modified().unwrap();
    assert!(marked.elapsed().unwrap() < MINUTE, "{marked:?}");
}
