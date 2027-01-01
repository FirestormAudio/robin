mod common;
use common::{Report, Space};
use robin::budget::{Budget, Claims, Limits, cgroup_cap, size};
use robin::cache::Cache;
use robin::files::Hash;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const GB: u64 = 1 << 30;

/// A budget that does not go by the free memory of this computer.
fn budget(cache: &Cache, limits: Limits) -> Budget<'_> {
    Budget::with_free(cache, limits, 0, Box::new(|| None))
}

/// One of 8 cores and 16 GB, on a computer with `free` bytes left, which is to keep 1 GB.
fn on_computer(cache: &Cache, free: u64) -> Budget<'_> {
    Budget::with_free(cache, Limits { cores: 8, bytes: 16 * GB }, GB, Box::new(move || Some(free)))
}

/// Writes down an action of 2 GB by `lease`, with `more` in its entry.
fn in_budget(cache: &Cache, lease: &str, more: &str) {
    let entry = format!("[{{\"lease\":{lease:?},\"id\":77,\"bytes\":{}{more}}}]", 2 * GB);
    std::fs::write(cache.dir.join("budget.json"), entry).unwrap();
}

fn ms_ago(ms: i64) -> i64 {
    std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64 - ms
}

#[test]
fn leaves_room_for_other_programs() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    let budget = on_computer(&cache, 4 * GB);
    let first = budget.try_take(2 * GB).unwrap();
    assert!(first.is_some());
    // The first has not used its own yet.
    assert!(budget.try_take(2 * GB).unwrap().is_none());
    assert!(budget.try_take(GB).unwrap().is_some());
}

#[test]
fn counts_an_action_only_while_it_is_new() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    // One that is yet to come was written before the clock was set back.
    for (ms, fits) in [(1000, false), (4000, true), (-60_000, true)] {
        in_budget(&cache, cache.lease(), &format!(",\"since\":{}", ms_ago(ms)));
        assert_eq!(on_computer(&cache, 4 * GB).try_take(2 * GB).unwrap().is_some(), fits, "{ms}");
    }
}

#[test]
fn one_action_always_starts() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    let budget = on_computer(&cache, 0);
    let first = budget.try_take(2 * GB).unwrap();
    assert!(first.is_some());
    assert!(budget.try_take(1).unwrap().is_none());
    drop(first);
    assert!(budget.try_take(2 * GB).unwrap().is_some());
}

#[test]
fn a_dead_robin_is_not_running() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    in_budget(&cache, "nobody", &format!(",\"since\":{}", ms_ago(0)));
    assert!(on_computer(&cache, 0).try_take(2 * GB).unwrap().is_some());
}

#[test]
fn a_dead_robins_action_is_not_new() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    let entry = |lease: &str, id: u64, ms: i64| {
        format!("{{\"lease\":{lease:?},\"id\":{id},\"bytes\":{},\"since\":{}}}", 2 * GB, ms_ago(ms))
    };
    let both = format!("[{},{}]", entry("nobody", 1, 0), entry(cache.lease(), 77, 4000));
    std::fs::write(cache.dir.join("budget.json"), both).unwrap();
    assert!(on_computer(&cache, 4 * GB).try_take(2 * GB).unwrap().is_some());
}

/// Or one that another waits for, such as in a test, would wait for that in turn.
#[test]
fn one_action_of_each_robin_always_starts() {
    let dir = tempfile::tempdir().unwrap();
    let (outer, inner) = (Cache::open(dir.path()).unwrap(), Cache::open(dir.path()).unwrap());
    let (outer, inner) = (on_computer(&outer, 0), on_computer(&inner, 0));
    let _test = outer.try_take(2 * GB).unwrap().unwrap();
    let first = inner.try_take(2 * GB).unwrap();
    assert!(first.is_some());
    assert!(inner.try_take(1).unwrap().is_none());
    drop(first);
    assert!(inner.try_take(2 * GB).unwrap().is_some());
}

#[test]
fn an_action_begins_when_it_gets_its_slot() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    let budget = on_computer(&cache, 4 * GB);
    let lock = std::fs::File::create(cache.dir.join("budget.lock")).unwrap();
    lock.lock().unwrap();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| budget.try_take(GB).unwrap().unwrap());
        std::thread::sleep(Duration::from_millis(300));
        let released = ms_ago(0);
        lock.unlock().unwrap();
        let _slot = waiting.join().unwrap();
        let entries = std::fs::read(cache.dir.join("budget.json")).unwrap();
        let entries: serde_json::Value = serde_json::from_slice(&entries).unwrap();
        assert!(entries[0]["since"].as_i64().unwrap() >= released, "{entries} {released}");
    });
}

/// Those of an older Robin.
#[test]
fn reads_entries_without_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    in_budget(&cache, cache.lease(), "");
    let budget = on_computer(&cache, 4 * GB);
    assert_eq!(budget.in_use().unwrap(), (1, 2 * GB));
    assert!(budget.try_take(2 * GB).unwrap().is_some());
}

/// Run by the tests below as a program of its own: takes a claim and 3 GB, then sleeps until it is killed.
#[test]
#[ignore]
fn helper_holds() {
    let Some(dir) = std::env::var_os("HOLD_IN") else { return };
    let cache = Cache::open(Path::new(&dir)).unwrap();
    let budget = budget(&cache, Limits { cores: 4, bytes: 4 * GB });
    let claims = Claims::new(&cache);
    let _claim = claims.try_claim(Hash::of_bytes(b"key")).unwrap().unwrap();
    let _slot = budget.try_take(3 * GB).unwrap().unwrap();
    println!("\nholding");
    std::thread::sleep(Duration::from_secs(60));
}

fn holder(dir: &Path) -> Child {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_holds", "--ignored", "--nocapture"])
        .env("HOLD_IN", dir)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = BufReader::new(child.stdout.as_mut().unwrap()).lines();
    assert!(lines.map_while(|l| l.ok()).any(|l| l == "holding"));
    child
}

#[test]
fn dead_process_gives_back_its_budget() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    let budget = budget(&cache, Limits { cores: 4, bytes: 4 * GB });
    let mut child = holder(dir.path());
    assert!(budget.try_take(2 * GB).unwrap().is_none());
    assert!(budget.try_take(GB).unwrap().is_some());
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(budget.try_take(4 * GB).unwrap().is_some());
}

#[test]
fn dead_process_releases_its_claim() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    let claims = Claims::new(&cache);
    let key = Hash::of_bytes(b"key");
    let mut child = holder(dir.path());
    assert!(claims.try_claim(key).unwrap().is_none());
    assert!(claims.try_claim(Hash::of_bytes(b"other")).unwrap().is_some());
    child.kill().unwrap();
    child.wait().unwrap();
    let claim = claims.try_claim(key).unwrap();
    assert!(claim.is_some() && claims.try_claim(key).unwrap().is_none());
    drop(claim);
    assert!(claims.try_claim(key).unwrap().is_some());
}

/// A claim's file is removed when it is given back, just as others open it.
#[test]
fn a_claim_has_one_holder() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    let held = AtomicBool::new(false);
    let taken = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let claims = Claims::new(&cache);
                while taken.load(Ordering::Relaxed) < 20_000 {
                    let Some(claim) = claims.try_claim(Hash::of_bytes(b"key")).unwrap() else { continue };
                    assert!(!held.swap(true, Ordering::SeqCst), "two hold it");
                    taken.fetch_add(1, Ordering::Relaxed);
                    std::thread::yield_now();
                    held.store(false, Ordering::SeqCst);
                    drop(claim);
                }
            });
        }
    });
}

/// A full disk, here a missing folder, can keep a slot from being written off.
#[test]
fn a_slot_is_free_again_even_if_that_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    let budget = budget(&cache, Limits { cores: 1, bytes: GB });
    let slot = budget.try_take(1).unwrap().unwrap();
    let (tmp, aside) = (cache.dir.join("tmp"), cache.dir.join("aside"));
    std::fs::rename(&tmp, &aside).unwrap();
    drop(slot);
    std::fs::rename(&aside, &tmp).unwrap();
    assert!(budget.try_take(1).unwrap().is_some());
}

#[cfg(unix)]
#[test]
fn statistics_that_cannot_be_kept_do_not_fail_a_build() {
    use std::os::unix::fs::PermissionsExt;
    let s = Space::small();
    drop(Cache::open(&s.cache).unwrap());
    let stats = s.cache.join("v1/stats");
    std::fs::set_permissions(&stats, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = s.try_build(&["debug"]);
    std::fs::set_permissions(&stats, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(out.status.success(), "{}", common::stderr(&out));
}

#[test]
fn oversized_action_runs_alone() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path()).unwrap();
    let budget = budget(&cache, Limits { cores: 2, bytes: GB });
    let small = budget.try_take(1).unwrap().unwrap();
    assert!(budget.try_take(5 * GB).unwrap().is_none());
    drop(small);
    let large = budget.try_take(5 * GB).unwrap().unwrap();
    assert!(budget.try_take(1).unwrap().is_none());
    drop(large);
    let _two = (budget.try_take(1).unwrap().unwrap(), budget.try_take(1).unwrap().unwrap());
    assert!(budget.try_take(1).unwrap().is_none(), "cores count too");
}

#[test]
fn cgroup_cap_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let put = |path: &str, text: &str| {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    put("a/b/memory.max", "max\n");
    assert_eq!(cgroup_cap(dir.path(), "0::/a/b\n"), None);
    put("a/memory.max", "1073741824\n");
    assert_eq!(cgroup_cap(dir.path(), "0::/a/b\n"), Some(GB), "a parent's cap holds too");
    put("a/b/memory.max", "1048576\n");
    assert_eq!(cgroup_cap(dir.path(), "0::/a/b\n"), Some(1 << 20));
    assert_eq!(cgroup_cap(dir.path(), "1:name=x:/a/b\n"), None);
    put("a/b/memory.high", "4096\n");
    assert_eq!(cgroup_cap(dir.path(), "0::/a/b\n"), Some(4096), "above this it is slowed down");
    // The first version has a tree for each resource, and in a container the path may be the host's.
    put("memory/memory.limit_in_bytes", "9223372036854771712\n");
    put("memory/c/memory.limit_in_bytes", "8192\n");
    assert_eq!(cgroup_cap(dir.path(), "5:cpu:/c\n4:memory:/c/d\n"), Some(8192));
    put("memory/memory.limit_in_bytes", "2048\n");
    assert_eq!(cgroup_cap(dir.path(), "4:rdma,memory:/elsewhere\n"), Some(2048));
    assert_eq!((size("5"), size("2K"), size("3m"), size("4G")), (Some(5), Some(2048), Some(3 << 20), Some(4 * GB)));
    assert_eq!((size("x"), size(""), size("0")), (None, None, None));
}

/// Two builds started together, in checkouts of their own that share a cache.
fn two(a: &Space, b: &Space, env: &[(&str, &str)], during: impl Fn() + Sync) -> [Report; 2] {
    let running = AtomicBool::new(true);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while running.load(Ordering::Relaxed) {
                during();
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let start = |s: &Space, name: &str| {
            let report = a.dir.path().join(name);
            let mut command = s.command(&["debug", "release", "--report"]);
            command.arg(&report).env("ROBIN_CACHE", &a.cache).envs(env.iter().copied()).stderr(Stdio::piped());
            (command.spawn().unwrap(), report)
        };
        let builds = [start(a, "a.json"), start(b, "b.json")];
        let done = builds.map(|(child, report)| (child.wait_with_output().unwrap(), report));
        running.store(false, Ordering::Relaxed);
        done.map(|(out, report)| {
            assert!(out.status.success(), "{}", common::stderr(&out));
            serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap()
        })
    })
}

#[test]
fn two_cold_builds_run_each_action_once() {
    let alone = Space::small();
    let one = alone.build(&["debug", "release"]);
    let (a, b) = (Space::small(), Space::small());
    let both = two(&a, &b, &[], || {});
    let mut together: Vec<_> = both.iter().flat_map(|r| r.ran.clone()).collect();
    let mut wanted = one.ran.clone();
    together.sort();
    wanted.sort();
    assert_eq!(together, wanted);
    assert_eq!(both[0].scans + both[1].scans, one.scans);
    assert_eq!(a.outputs(), alone.outputs());
    assert_eq!(b.outputs(), alone.outputs());
}

#[test]
fn memory_limit_holds_across_processes() {
    let (a, b) = (Space::small(), Space::small());
    let cache = Cache::open(&a.cache).unwrap();
    // Nothing is known of any compile yet, so each counts as 1 GB.
    let budget = budget(&cache, Limits { cores: 3, bytes: 2 * GB });
    let most = std::sync::Mutex::new((0, 0, 0));
    let seen = AtomicBool::new(false);
    two(&a, &b, &[("ROBIN_MEMORY", "2G"), ("ROBIN_CORES", "3")], || {
        let (cores, bytes) = budget.in_use().unwrap();
        let (running, any) = compilers(&[&a.root, &b.root]);
        seen.fetch_or(any, Ordering::Relaxed);
        let mut most = most.lock().unwrap();
        *most = (most.0.max(cores), most.1.max(bytes), most.2.max(running));
    });
    let (cores, bytes, running) = *most.lock().unwrap();
    assert!((1..=3).contains(&cores) && (1..=2 * GB).contains(&bytes), "{cores} cores, {bytes} bytes");
    assert!(running <= 3, "{running} compilers at once");
    assert!(seen.into_inner() || !cfg!(target_os = "linux"));
    assert_eq!(budget.in_use().unwrap(), (0, 0));
}

#[test]
fn second_checkout_runs_nothing() {
    let first = Space::small();
    let place = first.dir.path().join("other place #2 é");
    let mut second = Space::small();
    second.root = place.join("w");
    common::copy(&first.root, &second.root);
    second.cache = first.cache.clone();
    let toolchains = [first.dir.path().join("tools"), place.join("tools")];
    toolchains.iter().for_each(|t| common::copy_toolchain(t));
    let build = |s: &Space, toolchain: &Path| {
        let report = s.dir.path().join("report.json");
        let mut command = s.command(&["debug", "release", "--report"]);
        let out = command.arg(&report).env(common::root_variable(), toolchain).output().unwrap();
        assert!(out.status.success(), "{}", common::stderr(&out));
        serde_json::from_slice::<Report>(&std::fs::read(report).unwrap()).unwrap()
    };
    assert!(!build(&first, &toolchains[0]).ran.is_empty());
    let report = build(&second, &toolchains[1]);
    assert_eq!((report.list(), report.scans), (vec![], 0));
    assert_eq!(second.outputs(), first.outputs());
    // And it can build there, not only copy.
    second.cache = place.join("cache");
    assert!(!build(&second, &toolchains[1]).ran.is_empty());
    assert_eq!(second.outputs(), first.outputs());
}

/// Clang finds a C++ library beside itself, as in Homebrew's LLVM, without a flag that names it.
#[cfg(unix)]
#[test]
fn checkouts_with_toolchains_of_their_own_share() {
    if common::only_clang("libc++ and where Clang looks for it") {
        return;
    }
    let cache = tempfile::tempdir().unwrap();
    let build = |_| {
        let mut s = Space::empty();
        s.cache = cache.path().into();
        s.put(
            "robin.toml",
            "[toolchain.own]\nroot = \"llvm\"\n\n[platform.host]\ntoolchain = \"own\"\nflags = [\"-std=c++23\", \"-stdlib=libc++\"]\n\n[profile.dev]\nflags = [\"-g\"]\n\n[build.debug]\nplatform = \"host\"\nprofile = \"dev\"\n",
        );
        s.put("a/robin.toml", "[library.a]\nsources = [\"a.cpp\"]\n");
        s.put("a/a.cpp", "#include <vector>\nint a = in_vector();\n");
        common::copy_toolchain(&s.root.join("llvm"));
        s.put("llvm/include/c++/v1/vector", "#pragma once\ninline int in_vector() { return 1; }\n");
        let report = s.build(&["debug"]);
        // Windows tells a program where it really is, whatever it was started as.
        let folder = s.dir.path().file_name().unwrap().to_str().unwrap().as_bytes();
        for (path, bytes) in s.outputs() {
            assert!(
                cfg!(windows) || !bytes.windows(folder.len()).any(|w| w == folder),
                "{path} has the checkout's path"
            );
        }
        (report.list(), report.scans, s.outputs())
    };
    let [first, second] = [0, 1].map(build);
    assert_eq!((first.0, first.1), (vec!["archive a".to_string(), "compile a/a.cpp".into()], 1));
    assert_eq!((second.0, second.1), (vec![], 0));
    assert_eq!(first.2, second.2);
}

/// Windows' object files have room for the time.
#[test]
fn objects_for_windows_do_not_say_when_they_were_made() {
    if common::only_clang("--target chooses the system for Clang alone") {
        return;
    }
    let build = || {
        let s = Space::empty();
        s.put(
            "robin.toml",
            &format!(
                "[toolchain.t]\n{}\n\n[platform.windows]\ntoolchain = \"t\"\nflags = [\"--target=thumbv7-pc-windows-msvc\", \"-Werror\"]\n\n[profile.dev]\n\n[build.debug]\nplatform = \"windows\"\nprofile = \"dev\"\n\n[library.a]\nsources = [\"a.cpp\", \"b.c\", \"c.S\", \"d.s\"]\n",
                common::toolchain()
            ),
        );
        s.put("a.cpp", "int a() { return 1; }\n");
        s.put("b.c", "int b(void) { return 1; }\n");
        s.put("c.S", ".globl c\nc: nop\n");
        s.put("d.s", ".globl d\nd: nop\n");
        s.build(&["debug"]);
        s.outputs()
    };
    let first = build();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert!(first == build(), "the bytes differ");
}

/// The first folder whose variable is set counts, for `root` and for each of the `links`.
#[test]
fn a_toolchain_can_be_found_from_a_folder_that_a_variable_names() {
    let s = Space::empty();
    s.put(
        "robin.toml",
        &format!(
            "[toolchain.own]\n{}\nlinks = {{ more = [\"$SHARED/tools/more\", \"tools/more\"] }}\n\n[platform.host]\ntoolchain = \"own\"\nflags = [\"-std=c++23\", \"-isystem\", \"{{more}}\"]\n\n[profile.dev]\n\n[build.debug]\nplatform = \"host\"\nprofile = \"dev\"\n",
            common::toolchain_at("[\"$OTHER_LLVM\", \"$SHARED/tools/llvm\", \"tools/llvm\"]")
        ),
    );
    s.put("a/robin.toml", "[library.a]\nsources = [\"a.cpp\"]\n");
    s.put("a/a.cpp", "#include <which.h>\nint a = WHICH;\n");
    let shared = s.dir.path().join("shared");
    common::copy_toolchain(&shared.join("tools/llvm"));
    std::fs::create_dir_all(shared.join("tools/more")).unwrap();
    std::fs::write(shared.join("tools/more/which.h"), "#define WHICH 1\n").unwrap();
    let compiled = ["archive a", "compile a/a.cpp"];

    // Without the variable, or if it is empty, the workspace is where they start.
    for base in [None, Some("")] {
        let mut command = s.command(&["debug"]);
        base.map(|base| command.env("SHARED", base));
        let out = command.output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).replace('\\', "/");
        assert!(!out.status.success() && said.contains("toolchain `own`: cannot open"), "{said}");
        assert!(said.contains("w/tools/llvm"), "{said}");
    }
    let run = |more: &[(&str, &std::path::Path)]| {
        let report = s.root.join("report.json");
        let mut command = s.command(&["debug", "--report"]);
        let out = command.arg(&report).env("SHARED", &shared).envs(more.iter().copied()).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<common::Report>(&std::fs::read(&report).unwrap()).unwrap().list()
    };
    assert_eq!(run(&[]), compiled);

    let other = s.dir.path().join("other");
    std::fs::rename(shared.join("tools/llvm"), &other).unwrap();
    assert_eq!(run(&[("OTHER_LLVM", &other)]), [""; 0]);
    std::fs::write(shared.join("tools/more/which.h"), "#define WHICH 2\n").unwrap();
    assert_eq!(run(&[("OTHER_LLVM", &other)]), compiled);

    // One that is set but wrong does not make way for the next.
    let failure = |variable: &str, value: &str| {
        let out = s.command(&["debug"]).env("SHARED", &shared).env(variable, value).output().unwrap();
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    std::fs::rename(&other, shared.join("tools/llvm")).unwrap();
    assert_eq!(run(&[]), [""; 0]);
    let said = failure("OTHER_LLVM", "nowhere");
    assert!(said.contains("cannot open") && said.contains("nowhere"), "{said}");
    s.edit("robin.toml", ", \"$SHARED/tools/llvm\", \"tools/llvm\"", ", \"$THIRD_LLVM\"");
    let said = failure("OTHER_LLVM", "");
    assert!(said.contains("set the environment variable OTHER_LLVM or THIRD_LLVM to a folder"), "{said}");
}

#[test]
fn outputs_contain_no_checkout_path() {
    let s = Space::small();
    s.build(&["debug", "release"]);
    let needle = s.dir.path().file_name().unwrap().to_str().unwrap().as_bytes().to_vec();
    let mut looked = 0;
    let folders = [s.root.join(".robin/out"), s.root.join(".robin/bmi"), s.cache.join("v1")];
    for file in folders.iter().flat_map(|f| common::files(f)) {
        let bytes = std::fs::read(&file).unwrap();
        assert!(!bytes.windows(needle.len()).any(|w| w == needle), "{}", file.display());
        looked += 1;
    }
    assert!(looked > 20, "{looked}");
}

/// Neither gets anything from the other, and still all their files are the same.
#[test]
fn checkouts_build_the_same_bytes() {
    let build = || {
        let s = Space::small();
        s.edit("robin.toml", "speed = [\"-O2\"]", "speed = [\"-O2\"]\nflags = [\"-g\"]");
        // Robin has it for Clang only.
        if !common::gcc() {
            s.edit("robin.toml", "[profile.opt]", "[profile.opt]\nlto = \"thin\"");
        }
        s.edit("robin.toml", "flags = [\"-std=c++23\",", "cxx_flags = [\"-std=c++23\"]\nflags = [");
        let python = "\n[tool.python]\nfind = [\"python3\", \"python\"]\n\n[command.gen]\nrun = [\"{python}\", \"gen.py\", \"{out}\"]\ninputs = [\"gen.py\"]\noutputs = [\"made.cpp\"]\n";
        s.put("robin.toml", &(s.read("robin.toml") + python));
        s.put("gen.py", "import sys\nopen(sys.argv[1] + '/made.cpp', 'w').write('int made() { return 1; }\\n')\n");
        s.put(
            "many/robin.toml",
            "[library.many]\nsources = [\"*.cpp\", \"low.c\", \"big.S\", \"{gen}/made.cpp\"]\nunity = 2\n",
        );
        for name in ["a", "b", "c"] {
            s.put(&format!("many/{name}.cpp"), &format!("const char* {name}() {{ return __FILE__; }}\n"));
        }
        s.put("many/low.c", "const char* low(void) { return __FILE__; }\n");
        s.put("many/big.S", ".data\n.globl big\nbig: .long 1\n");
        // Robin links nothing on Windows, and a Mac's linker signs what it makes.
        if cfg!(target_os = "linux") {
            s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\ndeps = [\"many\"]\n");
            s.put("prog/main.cpp", "int made();\nint main() { return made(); }\n");
        }
        s.build(&["debug", "release"]);
        s
    };
    let (first, second) = (build(), build());
    let (all, others) = (first.outputs(), second.outputs());
    assert!(all.keys().eq(others.keys()) && all.len() >= 6, "{:?}", all.keys());
    for (path, bytes) in &all {
        assert!(*bytes == others[path], "{path} differs");
    }
    #[cfg(target_os = "linux")]
    assert_eq!(Command::new(second.root.join(".robin/out/release/prog")).status().unwrap().code(), Some(1));
}

/// Flags that Robin lets a BMI and its importer differ in. The compiler must agree, and the object must not depend on
/// it.
#[test]
fn ignorable_flags_are_safe() {
    let dir = tempfile::tempdir().unwrap();
    let put = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    put(
        "m.cppm",
        "export module m;\nexport template <class T> struct S { T v; virtual ~S() {} };\nexport inline int f(int x) { return x + 1; }\n",
    );
    put("u.cpp", "import m;\nint g() { S<int> s{}; return f(s.v); }\n");
    // GCC finds the BMI of `m` in a file that a variable names.
    let compile = |args: &[&str], bmi: &str| {
        put("modules.map", &format!("m {bmi}\n"));
        let mut command = Command::new(common::program(&common::compiler()));
        command.args(args).env("CXX_MODULE_MAPPER", "modules.map").current_dir(dir.path());
        let out = command.output().unwrap();
        // A module's templates are judged by the warnings its own BMI was built with, so -Weverything may speak up.
        let quiet =
            out.stderr.is_empty() || args.contains(&"-Weverything") || args.contains(&"-fmodule-file=m=with.pcm");
        assert!(out.status.success() && quiet, "{args:?}: {}", common::stderr(&out));
    };
    let gcc = common::gcc();
    let base = ["-std=c++23", "-g", "-O1", "-Werror"];
    let bmi = |flag: &[&str], out: &str| {
        let how: &[&str] = if gcc {
            &["-fmodules", "-fmodule-only", "-x", "c++", "-c", "m.cppm"]
        } else {
            &["--precompile-reduced-bmi", "m.cppm", "-o", out]
        };
        compile(&[&base[..], flag, how].concat(), out);
    };
    let object_with = |base: &[&str], flag: &[&str], bmi: &str| {
        let how = if gcc { "-fmodules" } else { &format!("-fmodule-file=m={bmi}") };
        compile(&[base, flag, &[how, "-c", "u.cpp", "-o", "u.o"]].concat(), bmi);
        std::fs::read(dir.path().join("u.o")).unwrap()
    };
    let object = |flag: &[&str], bmi: &str| object_with(&base, flag, bmi);
    bmi(&[], "plain.pcm");
    let wanted = object(&[], "plain.pcm");
    for flag in [
        "-Wall",
        "-Wextra",
        "-Weverything",
        "-Wno-everything",
        "-Wconversion",
        "-Wno-error=shadow",
        "-Wsystem-headers",
        "-fcolor-diagnostics",
        "-fdiagnostics-color=always",
        "-fdiagnostics-absolute-paths",
        "-fdiagnostics-show-template-tree",
        "-fmessage-length=80",
    ] {
        // These are Clang's.
        if gcc && ["-Weverything", "-fcolor-diagnostics", "-fdiagnostics-absolute-paths"].contains(&flag) {
            continue;
        }
        assert!(robin::flags::context_flags(&[flag.into()]).is_empty(), "{flag} is not ignorable");
        // -Weverything objects to the test itself.
        let flag: &[&str] = if flag == "-Weverything" { &[flag, "-Wno-error"] } else { &[flag] };
        bmi(flag, "with.pcm");
        assert!(object(&[], "with.pcm") == wanted, "{flag:?} on the BMI");
        if gcc {
            // With -g, its objects name the flags they were made with.
            let base = base.map(|f| if f == "-g" { "-g0" } else { f });
            let [without, with] = [&[], flag].map(|flag| object_with(&base, flag, "plain.pcm"));
            assert!(without == with, "{flag:?} on the importer");
        } else {
            assert!(object(flag, "plain.pcm").len() == wanted.len(), "{flag:?} on the importer");
        }
    }
}

/// How many compilers and scanners work in `roots` at one moment. Only Linux can tell. Asking one for a path does
/// not count: Robin does that once in a build, outside the budget, and it takes milliseconds.
///
/// Looking at every process takes a while, in which one may end and the next begin. Those seen both times ran at the
/// moment between. Also says whether any was seen at all.
fn compilers(roots: &[&Path]) -> (usize, bool) {
    let look = || -> std::collections::BTreeSet<std::ffi::OsString> {
        let all = std::fs::read_dir("/proc").into_iter().flatten().flatten();
        let ours = all.filter(|process| {
            let read = |link: &str| std::fs::read_link(process.path().join(link)).unwrap_or_default();
            // GCC's driver starts the others, and waits for them.
            let wanted = if common::gcc() { "g++" } else { "clang" };
            read("exe").file_name().is_some_and(|n| n.to_string_lossy().contains(wanted))
                && roots.contains(&read("cwd").as_path())
                && !std::fs::read_to_string(process.path().join("cmdline"))
                    .is_ok_and(|line| line.contains("-print-") || line.contains("-fsyntax-only"))
        });
        ours.map(|process| process.file_name()).collect()
    };
    let (first, second) = (look(), look());
    (first.intersection(&second).count(), !(first.is_empty() && second.is_empty()))
}
