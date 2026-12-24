//! What Robin removes of its own once nobody needs it.
mod common;
use common::Space;
use std::fs;
use std::time::{Duration, SystemTime};

fn age(s: &Space, path: &str, days: u64) {
    let then = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
    let file = fs::File::options().write(true).open(s.root.join(path)).unwrap();
    file.set_times(fs::FileTimes::new().set_accessed(then).set_modified(then)).unwrap();
}

#[test]
fn working_files_nobody_used_for_long_are_removed() {
    let s = Space::small();
    s.edit("app/robin.toml", "[library.app]", "[library.app]\nunity = 2");
    s.put("app/more.cpp", "int more;\n");
    s.edit("app/robin.toml", "\"app.cpp\"", "\"app.cpp\", \"more.cpp\"");
    s.build(&["debug"]);
    let find = |folder: &str| {
        let file = common::files(&s.root.join(folder)).pop().unwrap();
        file.strip_prefix(&s.root).unwrap().to_str().unwrap().replace('\\', "/")
    };
    let batch = find(".robin/gen");
    let old = [".robin/bmi/old.pcm", ".robin/link/old.a", ".robin/run/old/program", ".robin/gen/old/x.cpp"];
    for path in old {
        s.put(path, "x");
        age(&s, path, 20);
    }
    s.put(".robin/bmi/recent.pcm", "x");
    age(&s, ".robin/bmi/recent.pcm", 5);
    age(&s, &batch, 20);
    // It looks once a day.
    s.build(&["debug"]);
    assert!(old.iter().all(|path| s.root.join(path).exists()));
    age(&s, ".robin/swept", 2);
    s.build(&["debug"]);
    for path in old {
        assert!(!s.root.join(path).exists(), "{path}");
    }
    assert!(!s.root.join(".robin/gen/old").exists());
    assert!(s.root.join(".robin/bmi/recent.pcm").exists() && s.root.join(&batch).exists());
}

#[test]
fn outputs_of_removed_targets_go_too() {
    let s = Space::small();
    s.put("low/robin.toml", "[library.low]\nsources = [\"low.cpp\"]\n");
    s.put("low/low.cpp", "int low;\n");
    s.build(&["debug", "release"]);
    s.put(".robin/out/debug/mine.txt", "x");
    fs::remove_dir_all(s.root.join("low")).unwrap();
    s.build(&["debug"]);
    for build in ["debug", "release"] {
        assert!(!s.root.join(format!(".robin/out/{build}/liblow.a")).exists(), "{build}");
        assert!(s.root.join(format!(".robin/out/{build}/libapp.a")).exists(), "{build}");
    }
    // Robin did not make that.
    assert!(s.root.join(".robin/out/debug/mine.txt").exists());
    s.edit("robin.toml", "[build.release]", "[build.other]");
    s.build(&["debug"]);
    assert!(!s.root.join(".robin/out/release").exists());
}

/// Apple's debugger finds debug information in the files that were linked, and wants them to be as old as they were.
#[cfg(target_os = "macos")]
#[test]
fn a_program_from_the_cache_can_be_debugged() {
    let first = Space::small();
    first.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\n");
    first.put("prog/main.cpp", "int main() { return 0; }\n");
    let mut second = Space::small();
    second.cache = first.cache.clone();
    common::copy(&first.root.join("prog"), &second.root.join("prog"));
    first.build(&["debug:prog"]);
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(second.build(&["debug:prog"]).list(), Vec::<String>::new());
    let tool = |args: &[&str]| {
        let out = std::process::Command::new("xcrun").args(args).current_dir(&second.root).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned() + &common::stderr(&out);
        assert!(out.status.success(), "{said}");
        said
    };
    let said = tool(&["dsymutil", ".robin/out/debug/prog", "-o", "prog.dSYM"]);
    assert!(!said.contains("warning"), "{said}");
    let found = tool(&["dwarfdump", "--name", "main", "prog.dSYM"]);
    assert!(found.contains("DW_TAG_subprogram"), "{found}");
}

#[test]
fn a_target_may_be_named_like_a_test() {
    let s = Space::small();
    s.put("extra/robin.toml", "[library.\"test foo\"]\nsources = [\"a.cpp\"]\n");
    s.put("extra/a.cpp", "int a;\n");
    s.build(&["debug"]);
    s.build(&["debug"]);
    assert!(s.root.join(".robin/out/debug/libtest foo.a").exists());
}

#[test]
fn outputs_go_when_a_target_changes_kind_or_leaves_a_build() {
    let s = Space::small();
    s.put("prog/robin.toml", "[library.prog]\nsources = [\"main.cpp\"]\n");
    s.put("prog/main.cpp", "int main() { return 0; }\n");
    s.build(&["debug", "release"]);
    let is_there = |path: &str| s.root.join(".robin/out").join(path).exists();
    assert!(is_there("debug/libprog.a") && is_there("release/libprog.a"));
    s.edit("prog/robin.toml", "[library.prog]", "[library.prog]\nonly = [\"release\"]");
    s.build(&["debug", "release"]);
    assert!(!is_there("debug/libprog.a") && is_there("release/libprog.a"));
    s.put("prog/robin.toml", "[link_list.prog]\ndeps = [\"text\"]\n");
    s.build(&["debug"]);
    assert!(is_there("debug/prog.link.json") && !is_there("release/libprog.a"));
}

#[test]
fn hashes_of_files_that_are_gone_are_forgotten() {
    let s = Space::small();
    s.put("app/more.cpp", "int more;\n");
    s.edit("app/robin.toml", "\"app.cpp\"", "\"app.cpp\", \"more.cpp\"");
    // One that has just changed is not remembered.
    std::thread::sleep(Duration::from_millis(2100));
    s.build(&["debug"]);
    assert!(s.read(".robin/hashes.json").contains("app/more.cpp"));
    s.edit("app/robin.toml", ", \"more.cpp\"", "");
    fs::remove_file(s.root.join("app/more.cpp")).unwrap();
    age(&s, ".robin/swept", 2);
    s.build(&["debug"]);
    let left = s.read(".robin/hashes.json");
    assert!(!left.contains("app/more.cpp") && left.contains("app/app.cpp"));
}

#[test]
fn folders_for_compile_commands_go_with_their_targets() {
    let s = Space::small();
    s.put("low/robin.toml", "[library.low]\nsources = [\"low.cpp\"]\n");
    s.put("low/low.cpp", "int low;\n");
    for build in ["debug", "release"] {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_robin"));
        command.args(["compdb", build, "-C"]).arg(&s.root).env("ROBIN_CACHE", &s.cache);
        assert!(command.output().unwrap().status.success());
    }
    fs::remove_dir_all(s.root.join("low")).unwrap();
    s.edit("robin.toml", "[build.release]", "[build.other]");
    s.build(&["debug"]);
    let is_there = |path: &str| s.root.join(".robin/compdb").join(path).exists();
    assert!(is_there("debug/app") && !is_there("debug/low") && !is_there("release"));
}

#[test]
fn a_dependency_nobody_used_for_long_goes_and_comes_back() {
    let s = Space::small();
    s.build(&["debug"]);
    for name in ["old", "new"] {
        s.put(&format!(".robin/fetch/{name}/deep/x.h"), "x");
        s.put(&format!(".robin/fetched/{name}"), "x");
    }
    age(&s, ".robin/fetched/old", 20);
    age(&s, ".robin/swept", 2);
    s.build(&["debug"]);
    assert!(!s.root.join(".robin/fetch/old").exists() && !s.root.join(".robin/fetched/old").exists());
    assert!(s.root.join(".robin/fetch/new/deep/x.h").exists());
}
