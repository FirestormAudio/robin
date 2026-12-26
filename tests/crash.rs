mod common;
use common::{Space, files, stderr};
use robin::cache::Cache;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::Duration;

fn count(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |all| all.count())
}

/// How much work a cache holds.
fn progress(s: &Space) -> usize {
    count(&s.cache.join("v1/scans")) + count(&s.cache.join("v1/actions"))
}

fn start(s: &Space, args: &[&str]) -> Child {
    s.command(args).stderr(Stdio::piped()).spawn().unwrap()
}

/// Starts a build and kills it once `amount` of work is stored and `delay` has passed. True if that interrupted an
/// action.
fn kill_at(s: &Space, amount: usize, delay: Duration) -> bool {
    let mut child = start(s, &["debug", "release"]);
    while progress(s) < amount && child.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(delay);
    let _ = child.kill();
    child.wait().unwrap();
    // The files of claims that were not given back.
    count(&s.cache.join("v1/locks")) > 0
}

#[test]
fn killed_builds_resume_to_clean_bytes() {
    // How many kills land inside an action depends on the machine, so go on until enough have.
    const KILLS: usize = 20;
    const HITS: usize = 15;
    const MOST_KILLS: usize = 100;
    let clean = Space::small();
    clean.build(&["debug", "release"]);
    let (all, wanted) = (progress(&clean), clean.outputs());
    let one = &|kill: usize| {
        let s = Space::small();
        let hit = kill_at(&s, all * (kill % KILLS) / KILLS, Duration::from_millis(kill as u64 * 5 % 8));
        s.build(&["debug", "release"]);
        assert_eq!(s.outputs(), wanted, "after kill {kill}");
        hit
    };
    let (mut kills, mut hits) = (0, 0);
    while kills < KILLS || (hits < HITS && kills < MOST_KILLS) {
        // A few at a time, so that they do not only wait for each other.
        std::thread::scope(|scope| {
            let running: Vec<_> = (kills..kills + 5).map(|kill| scope.spawn(move || one(kill))).collect();
            hits += running.into_iter().map(|r| r.join().unwrap() as usize).sum::<usize>();
        });
        kills += 5;
    }
    assert!(hits >= HITS, "only {hits} of {kills} kills interrupted an action");
}

/// The unfinished files of any run.
fn scratch(s: &Space) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for dir in [s.root.join(".robin/tmp"), s.cache.join("v1/tmp"), s.cache.join("v1/leases")] {
        found.extend(fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path().display().to_string()));
    }
    let all = files(&s.root.join(".robin")).into_iter().chain(files(&s.cache));
    found.extend(all.map(|f| f.display().to_string()).filter(|f| f.contains("/.robin-")));
    found
}

#[test]
fn next_run_clears_a_dead_runs_scratch() {
    // Not every kill lands inside an action, and at some amounts of work none can: nothing runs between two builds.
    let killed = |amount| Some(Space::small()).filter(|s| kill_at(s, amount, Duration::ZERO) && !scratch(s).is_empty());
    let s = (8..24).cycle().take(48).find_map(killed).expect("no kill interrupted an action");
    s.build(&["debug"]);
    // A Mac cannot tie compilers to Robin, so a killed run's go on for a while, and may write as the next run tidies.
    let mut tries = if cfg!(target_os = "macos") { 40 } else { 0 };
    while tries > 0 && !scratch(&s).is_empty() {
        std::thread::sleep(Duration::from_millis(500));
        s.build(&["debug"]);
        tries -= 1;
    }
    assert_eq!(scratch(&s), [""; 0]);
}

#[test]
fn a_run_that_goes_wrong_early_clears_scratch_too() {
    let s = Space::small();
    s.build(&["debug"]);
    // As a process that no longer runs would have named it.
    let left = s.root.join(".robin/tmp/1-1-0-5");
    fs::create_dir_all(&left).unwrap();
    // One that uses another cache may still be at it.
    assert_eq!(s.try_build(&["nonsense"]).status.code(), Some(2));
    assert!(left.exists());
    // Windows opens no folders this way.
    if cfg!(unix) {
        let old = std::time::SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60);
        fs::File::open(&left).unwrap().set_modified(old).unwrap();
        assert_eq!(s.try_build(&["nonsense"]).status.code(), Some(2));
        assert!(!left.exists());
    }
}

/// A run that was killed: the name of its scratch folder, and its lease.
fn killed_run(s: &Space) -> (String, std::path::PathBuf) {
    let dead = Cache::open(&s.cache).unwrap();
    let (name, lease) = (dead.scratch_name(), s.cache.join("v1/leases").join(dead.lease()));
    drop(dead);
    fs::write(&lease, "").unwrap();
    (name, lease)
}

/// clang-scan-deps makes the folder of the file it writes, and a killed run's may go on for a moment.
#[test]
fn scratch_that_comes_back_is_removed_again() {
    let s = Space::empty();
    let (name, lease) = killed_run(&s);
    let tmp = s.root.join(".robin/tmp");
    let cache = Cache::open(&s.cache).unwrap();
    for _ in 0..2 {
        fs::create_dir_all(tmp.join(&name)).unwrap();
        fs::write(tmp.join(&name).join("x.d"), "").unwrap();
        cache.sweep(&tmp);
        assert_eq!(count(&tmp), 0);
        assert!(!lease.exists());
    }
}

/// Those compilers may also write to a folder just as it is removed, which then fails.
#[cfg(unix)]
#[test]
fn scratch_that_could_not_be_removed_goes_later() {
    use std::os::unix::fs::PermissionsExt;
    let s = Space::empty();
    let (name, lease) = killed_run(&s);
    let tmp = s.root.join(".robin/tmp");
    let folder = tmp.join(name).join("busy");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("x.o"), "unfinished").unwrap();
    let cache = Cache::open(&s.cache).unwrap();
    // Nothing can be removed from such a folder, except by root.
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    cache.sweep(&tmp);
    if folder.exists() {
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    }
    cache.sweep(&tmp);
    assert_eq!(count(&tmp), 0);
    assert!(!lease.exists());
}

#[test]
fn a_new_cache_can_be_opened_by_many_at_once() {
    for _ in 0..20 {
        let s = Space::empty();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| Cache::open(&s.cache).unwrap().sweep(&s.root.join(".robin/tmp")));
            }
        });
        assert!(s.cache.join("v1/name").is_file());
        assert_eq!(scratch(&s), [""; 0]);
    }
}

/// Two caches can serve one workspace, and neither knows whether the other's runs are alive.
#[test]
fn scratch_of_another_caches_run_is_left_alone() {
    let s = Space::empty();
    let other = Cache::open(&s.dir.path().join("other")).unwrap();
    let theirs = s.root.join(".robin/tmp").join(other.scratch_name());
    fs::create_dir_all(&theirs).unwrap();
    Cache::open(&s.cache).unwrap().sweep(&s.root.join(".robin/tmp"));
    assert!(theirs.exists());
}

#[test]
fn live_runs_scratch_is_left_alone() {
    let s = Space::small();
    let alive = Cache::open(&s.cache).unwrap();
    let name = alive.scratch_name();
    let ours = [s.root.join(".robin/tmp").join(&name).join("x.o"), s.cache.join("v1/tmp").join(&name)];
    for file in &ours {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "unfinished").unwrap();
    }
    s.build(&["debug"]);
    assert!(ours.iter().all(|f| f.exists()));
    // What it says of itself stays behind if it is killed.
    let lease = s.cache.join("v1/leases").join(alive.lease());
    drop(alive);
    fs::write(lease, "").unwrap();
    s.build(&["debug"]);
    assert!(!ours.iter().any(|f| f.exists()));
}

#[test]
fn source_edited_during_its_compile_is_not_cached() {
    // An edit may come too late for the build to notice, but it must never spoil the cache.
    assert!((0..10).any(|_| edit_during_a_build()), "no build noticed the edit");
}

/// Edits a source while a build runs, and checks what the cache then holds. True if that build noticed.
fn edit_during_a_build() -> bool {
    let s = Space::small();
    let old = s.read("app/app.cpp");
    let mut child = start(&s, &["debug", "-v"]);
    // The first compile starts after every scan, and app.cpp has to wait for `std`.
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines().map_while(|l| l.ok());
    assert!(lines.any(|l| l.contains(&common::shown_compiler())));
    s.edit("app/app.cpp", "{} {} {}", "{} {}, {}");
    let said: Vec<String> = lines.collect();
    let noticed = !child.wait().unwrap().success();
    assert_eq!(said.iter().any(|l| l.contains("app/app.cpp") && l.contains("changed")), noticed, "{said:#?}");

    for text in [s.read("app/app.cpp"), old] {
        s.put("app/app.cpp", &text);
        s.build(&["debug"]);
        let clean = Space::small();
        clean.put("app/app.cpp", &text);
        clean.build(&["debug"]);
        assert_eq!(s.outputs(), clean.outputs());
    }
    noticed
}

#[test]
fn damaged_cache_entry_is_rebuilt() {
    let s = Space::small();
    s.build(&["debug"]);
    let wanted = s.outputs();
    for (folder, damage) in [("cas", 0), ("cas", 1), ("actions", 0), ("scans", 1)] {
        for file in files(&s.cache.join("v1").join(folder)) {
            let mut bytes = fs::read(&file).unwrap();
            if damage == 0 {
                bytes.pop();
            } else {
                let middle = bytes.len() / 2;
                bytes[middle] ^= 1;
            }
            fs::write(file, bytes).unwrap();
        }
        fs::remove_dir_all(s.root.join(".robin")).unwrap();
        s.build(&["debug"]);
        assert_eq!(s.outputs(), wanted, "{folder} {damage}");
    }
}

#[test]
fn keep_going_finishes_unrelated_work() {
    let s = Space::small();
    s.put("app/other.cpp", "int other() {\n\treturn nonsense;\n}\n");
    let out = s.try_build(&["debug", "-k"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stderr(&out).matches(" failed (").count(), 1, "{}", stderr(&out));
    assert_eq!(s.outputs().keys().collect::<Vec<_>>(), ["debug/libtext.a"]);
    // app.cpp was compiled all the same.
    s.put("app/other.cpp", "");
    assert_eq!(s.build(&["debug"]).list(), ["archive app", "compile app/other.cpp"]);
}

/// It is easy to start a build in one of the workspace's folders.
#[test]
fn a_folder_inside_the_workspace_is_pointed_out() {
    let s = Space::small();
    let mut inside = Space::empty();
    inside.root = s.root.join("app");
    let out = inside.try_build(&["debug"]);
    assert_eq!(out.status.code(), Some(2));
    let root = s.root.canonicalize().unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    assert!(stderr(&out).contains(&format!("{name} looks like the workspace")), "{}", stderr(&out));
    assert!(!stderr(&s.try_build(&["nonsense"])).contains("looks like"));
}

#[cfg(unix)]
#[test]
fn ctrl_c_exits_promptly_and_leaves_no_children() {
    let s = Space::small();
    let mut child = start(&s, &["debug", "release"]);
    while progress(&s) < 12 {
        assert!(child.try_wait().unwrap().is_none(), "the build ended early");
        std::thread::sleep(Duration::from_millis(1));
    }
    let pressed = std::time::Instant::now();
    // SAFETY: it only sends a signal, to a child we have not waited for.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let status = child.wait().unwrap();
    assert!(pressed.elapsed() < Duration::from_secs(2), "{:?}", pressed.elapsed());
    assert_eq!(status.code(), Some(130));
    // A killed process takes a moment to go, and longer on a busy machine.
    let left = || {
        let all = fs::read_dir("/proc").into_iter().flatten().flatten();
        all.filter(|p| fs::read_link(p.path().join("cwd")).is_ok_and(|dir| dir == s.root)).count()
    };
    let killed = std::time::Instant::now();
    while left() > 0 {
        assert!(killed.elapsed() < Duration::from_secs(20), "{} still run", left());
        std::thread::sleep(Duration::from_millis(10));
    }
    s.build(&["debug"]);
}

#[test]
fn keep_going_goes_past_a_missing_header() {
    let s = Space::small();
    s.put("app/other.cpp", "#include \"nope.h\"\n");
    s.put("low/robin.toml", "[library.low]\nsources = [\"low.cpp\", \"odd.cpp\"]\n");
    s.put("low/low.cpp", "int low() { return nonsense; }\n");
    s.put("low/odd.cpp", "import nowhere;\n");
    let out = s.try_build(&["debug", "release", "-k"]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{said}");
    for part in ["nope.h", "nonsense", "low/odd.cpp imports `nowhere`"] {
        assert!(said.contains(part), "no {part} in {said}");
    }
    assert_eq!(s.outputs().keys().collect::<Vec<_>>(), ["debug/libtext.a", "release/libtext.a"]);
    // The rest of `app` was compiled all the same.
    s.put("app/other.cpp", "");
    assert_eq!(s.build(&["debug:app"]).list(), ["archive app", "compile app/other.cpp"]);
}

/// Whoever imports a module that cannot be read has done nothing wrong.
#[test]
fn keep_going_blames_a_broken_module_only() {
    let s = Space::small();
    let words = s.read("text/src/words.cppm");
    s.put("text/src/words.cppm", &format!("module;\n#include \"nope.h\"\n{words}"));
    s.put("low/robin.toml", "[library.low]\nsources = [\"low.cpp\"]\n");
    s.put("low/low.cpp", "int low;\n");
    let said = stderr(&s.try_build(&["debug", "-k"]));
    assert_eq!(said.matches("cannot scan").count(), 1, "{said}");
    assert!(said.contains("nope.h") && !said.contains("nothing in this build provides"), "{said}");
    assert!(said.contains(": 1 error\n"), "{said}");
    assert_eq!(s.outputs().keys().collect::<Vec<_>>(), ["debug/liblow.a"]);
}

/// GCC's driver has its programs hand their work on in files, and cannot remove them if it is killed.
#[cfg(target_os = "linux")]
#[test]
fn an_interrupted_gcc_leaves_its_files_where_the_next_run_clears_them() {
    if !common::gcc() {
        return;
    }
    let s = Space::small();
    let mut child = start(&s, &["debug"]);
    let left = || {
        let all = files(&s.root.join(".robin/tmp"));
        all.into_iter().filter(|file| file.file_name().unwrap().to_string_lossy().starts_with("cc")).count()
    };
    while left() == 0 {
        assert!(child.try_wait().unwrap().is_none(), "GCC put none there");
        std::thread::sleep(Duration::from_millis(1));
    }
    // SAFETY: it only sends a signal, to a child we have not waited for.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    child.wait().unwrap();
    s.build(&["debug"]);
    assert_eq!((left(), scratch(&s)), (0, vec![]));
}
