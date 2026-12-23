//! Static libraries that Cargo builds.
mod common;
use common::{Space, stderr};
#[cfg(unix)]
use std::process::Command;

/// The fixture with a Rust package `counter`, whose features change what it counts to.
fn counter() -> Space {
    let s = Space::small();
    s.put("rust/Cargo.toml", "[package]\nname = \"counter\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\ncrate-type = [\"staticlib\"]\n\n[features]\nmore = []\n\n[workspace]\n");
    s.put("rust/src/lib.rs", "#[unsafe(no_mangle)]\npub extern \"C\" fn count() -> i32 {\n    if cfg!(feature = \"more\") { 8 } else { 7 }\n}\n");
    s.put("rust/include/counter.h", "extern \"C\" int count();\n");
    s.put(
        "rust/robin.toml",
        "[cargo.counter]\npackage = \"counter\"\npublic.include_dirs = [\"include\"]\nwhen.more.on.features = [\"more\"]\n",
    );
    s.edit(
        "robin.toml",
        "[build.debug]",
        "[option.more]\nvalues = [\"off\", \"on\"]\ndefault = \"off\"\n\n[build.debug]",
    );
    s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\ndeps = [\"counter\"]\n");
    s.put("prog/main.cpp", "#include <counter.h>\nint main() { return count(); }\n");
    if cfg!(target_os = "linux") {
        s.edit(
            "rust/robin.toml",
            "package = \"counter\"",
            "package = \"counter\"\nsystem_libs = [\"pthread\", \"dl\", \"m\"]",
        );
    }
    s
}

#[cfg(unix)]
fn status(s: &Space) -> Option<i32> {
    Command::new(s.root.join(".robin/out/debug/prog")).status().unwrap().code()
}

#[cfg(unix)]
#[test]
fn cpp_calls_rust() {
    let s = counter();
    let list = s.build(&["debug:prog"]).list();
    assert!(list.contains(&"cargo counter".into()), "{list:?}");
    assert_eq!(status(&s), Some(7));
    s.build(&["debug:prog", "--option", "more=on"]);
    assert_eq!(status(&s), Some(8));
}

#[cfg(unix)]
#[test]
fn unchanged_library_does_not_relink() {
    let s = counter();
    s.build(&["debug:prog"]);
    assert_eq!(s.build(&["debug:prog"]).list(), Vec::<String>::new());
    let source = std::fs::File::options().append(true).open(s.root.join("rust/src/lib.rs")).unwrap();
    source.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(s.build(&["debug:prog"]).list(), ["cargo counter"]);
    s.edit("rust/src/lib.rs", "7", "9");
    assert_eq!(s.build(&["debug:prog"]).list(), ["cargo counter", "link prog"]);
    assert_eq!(status(&s), Some(9));
}

#[test]
fn feature_sets_have_separate_folders() {
    let s = counter();
    s.build(&["debug:counter"]);
    s.build(&["debug:counter", "--option", "more=on"]);
    // Neither has undone the other's work.
    assert_eq!(s.build(&["debug:counter"]).list(), Vec::<String>::new());
    assert_eq!(s.build(&["debug:counter", "--option", "more=on"]).list(), Vec::<String>::new());
    assert!(!s.root.join("rust/target").exists());
}

#[cfg(unix)]
#[test]
fn builds_at_once_link_their_own_library() {
    let first = counter();
    first.put("other/robin.toml", "[executable.other]\nsources = [\"main.cpp\"]\ndeps = [\"counter\"]\n");
    first.put("other/main.cpp", "#include <counter.h>\nint main() { return count(); }\n");
    let s = &first;
    for round in 0..3 {
        s.edit("rust/src/lib.rs", "pub extern", &format!("/* {round} */ pub extern"));
        std::thread::scope(|scope| {
            scope.spawn(|| s.build(&["debug:prog"]));
            scope.spawn(|| s.build(&["debug:other", "--option", "more=on"]));
        });
        assert_eq!(status(s), Some(7));
        assert_eq!(Command::new(s.root.join(".robin/out/debug/other")).status().unwrap().code(), Some(8));
    }
}

#[test]
fn cargo_gets_a_job_limit() {
    let s = counter();
    s.put("rust/build.rs", "fn main() {\n    let jobs = std::env::var(\"NUM_JOBS\").unwrap();\n    assert!(jobs == \"1\" || jobs == \"2\", \"{jobs} jobs\");\n}\n");
    let out = s.command(&["debug:counter"]).env("ROBIN_CORES", "2").output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn cargo_error_is_shown() {
    let s = counter();
    s.edit("rust/src/lib.rs", "7", "nonsense");
    let out = s.try_build(&["debug:counter"]);
    assert_eq!(out.status.code(), Some(1));
    let said = stderr(&out);
    assert!(said.contains("cannot find value `nonsense`") && said.contains("cargo counter failed"), "{said}");
}

#[test]
fn package_without_a_static_library_is_an_error() {
    let s = counter();
    s.edit("rust/Cargo.toml", "\"staticlib\"", "\"rlib\"");
    let said = stderr(&s.try_build(&["debug:counter"]));
    assert!(said.contains("crate-type = [\"staticlib\"]"), "{said}");
}

#[test]
fn settings_of_the_wrong_kind_are_refused() {
    let s = counter();
    s.edit("rust/robin.toml", "package = \"counter\"", "package = \"counter\"\ncxx_flags = [\"-O3\"]");
    let out = s.try_build(&["debug:counter"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("cargo target `counter`: `cxx_flags`"), "{}", stderr(&out));
    let s = counter();
    s.edit("prog/robin.toml", "deps =", "features = [\"x\"]\ndeps =");
    assert!(stderr(&s.try_build(&["debug:prog"])).contains("executable `prog`: `features`"));
}

#[test]
fn cargo_is_given_the_memory_it_used_before() {
    let s = counter();
    s.build(&["debug:counter"]);
    let kept = std::fs::read_dir(s.cache.join("v1/stats")).unwrap().count();
    assert_eq!(kept, 1);
}

/// They share its folder, so only one can work at a time.
#[test]
fn two_builds_of_one_feature_set_take_turns() {
    let first = counter();
    for round in 0..3 {
        first.edit("rust/src/lib.rs", "pub extern", &format!("/* {round} */ pub extern"));
        std::thread::scope(|scope| {
            scope.spawn(|| first.build(&["debug:counter"]));
            scope.spawn(|| first.build(&["release:counter"]));
        });
        let outputs = first.outputs();
        assert!(outputs["debug/libcounter.a"] == outputs["release/libcounter.a"]);
    }
}

/// rustup installs the toolchain that a folder names when it is first used, and fails if it is used again meanwhile.
#[cfg(unix)]
#[test]
fn cargo_targets_wait_for_the_toolchain() {
    use std::os::unix::fs::PermissionsExt;
    let s = counter();
    s.put("again/robin.toml", "[cargo.again]\npackage = \"again\"\n");
    s.put("again/Cargo.toml", &s.read("rust/Cargo.toml").replace("counter", "again"));
    s.put("again/src/lib.rs", "");
    let bin = s.dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let path = std::env::var("PATH").unwrap();
    let state = s.dir.path().join("state").display().to_string();
    let script = format!(
        "#!/bin/sh\nif ! [ -e {state} ]; then\n  mkdir {state}.lock || exit 1\n  sleep 0.5\n  touch {state}\n  \
         rmdir {state}.lock\nfi\necho \"$1\" >> {state}.calls\nPATH='{path}' exec cargo \"$@\"\n"
    );
    std::fs::write(bin.join("cargo"), script).unwrap();
    std::fs::set_permissions(bin.join("cargo"), PermissionsExt::from_mode(0o755)).unwrap();
    let out = s
        .command(&["debug:counter", "debug:again"])
        .env("PATH", format!("{}:{path}", bin.display()))
        // While one builds, the other has to wait.
        .env("ROBIN_MEMORY", "1G")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let calls = std::fs::read_to_string(format!("{state}.calls")).unwrap();
    assert!(calls.lines().count() <= 4, "{} calls", calls.lines().count());
}

#[test]
fn a_link_list_can_have_a_cargo_target() {
    let s = counter();
    s.put("list/robin.toml", "[link_list.bundle]\ndeps = [\"counter\"]\n");
    s.build(&["debug:bundle"]);
    let list: serde_json::Value = serde_json::from_str(&s.read(".robin/out/debug/bundle.link.json")).unwrap();
    let archive = &list["archives"][0];
    assert_eq!((&archive["target"], &archive["kind"]), (&"counter".into(), &"cargo target".into()));
    assert!(s.root.join(archive["path"].as_str().unwrap()).is_file());
}

#[test]
fn a_folder_of_cargos_nobody_used_for_long_is_removed() {
    let s = counter();
    s.build(&["debug:counter"]);
    s.build(&["debug:counter", "--option", "more=on"]);
    let folders = || {
        let all = std::fs::read_dir(s.root.join(".robin/cargo")).unwrap();
        all.map(|entry| entry.unwrap().path()).collect::<Vec<_>>()
    };
    let all = folders();
    assert_eq!(all.len(), 2);
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(20 * 24 * 60 * 60);
    let age = |path: std::path::PathBuf| {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_accessed(then).set_modified(then)).unwrap();
    };
    all.iter().for_each(|folder| age(folder.join("used")));
    age(s.root.join(".robin/swept"));
    s.build(&["debug:counter"]);
    assert_eq!(folders().len(), 1);
    // It is the one in use that is left: Cargo has nothing to do.
    assert_eq!(s.build(&["debug:counter"]).list(), Vec::<String>::new());
}
