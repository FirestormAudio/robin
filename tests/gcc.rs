//! What is about GCC alone. These do nothing unless ROBIN_TEST_COMPILER=gcc.
#![cfg(target_os = "linux")]
mod common;
use common::{Space, compiler, copy_toolchain, files, gcc, program, stderr};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The fixture and a program, in a folder of this name.
fn checkout(name: &str) -> Space {
    let mut s = Space::small();
    let root = s.dir.path().join(name);
    fs::rename(&s.root, &root).unwrap();
    s.root = root;
    s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\ndeps = [\"text\"]\n");
    s.put(
        "prog/main.cpp",
        "#include <cstdio>\nimport text;\nint main() { std::printf(\"%d\\n\", length(\"four\")); }\n",
    );
    s
}

fn bmis(s: &Space) -> BTreeMap<String, Vec<u8>> {
    let folder = s.root.join(".robin/bmi");
    let name = |file: &Path| file.strip_prefix(&folder).unwrap().display().to_string();
    let all: BTreeMap<_, _> = files(&folder).iter().map(|file| (name(file), fs::read(file).unwrap())).collect();
    assert!(!all.is_empty());
    all
}

fn same(one: &BTreeMap<String, Vec<u8>>, other: &BTreeMap<String, Vec<u8>>) {
    assert!(one.keys().eq(other.keys()), "{:?} and {:?}", one.keys(), other.keys());
    for (path, bytes) in one {
        assert!(*bytes == other[path], "{path} differs");
    }
}

/// The profile of `debug` has `-g`, which writes paths into objects.
#[test]
fn checkouts_make_the_same_files_and_share_them() {
    if !gcc() {
        return;
    }
    let (first, mut second) = (checkout("w"), checkout("a-checkout-with-a-much-longer-path"));
    let all = first.build(&["debug"]).list();
    assert_eq!(second.build(&["debug"]).list(), all, "each has a cache of its own");
    assert!(first.outputs().contains_key("debug/prog"));
    same(&first.outputs(), &second.outputs());
    same(&bmis(&first), &bmis(&second));

    second.cache = first.cache.clone();
    fs::remove_dir_all(second.root.join(".robin")).unwrap();
    let shared = second.build(&["debug"]);
    assert_eq!((shared.list(), shared.scans), (vec![], 0));
    same(&first.outputs(), &second.outputs());
}

/// GCC writes the time into them.
#[test]
fn bmis_do_not_say_when_they_were_made() {
    if !gcc() {
        return;
    }
    let s = checkout("w");
    s.build(&["debug"]);
    let first = bmis(&s);
    for folder in [&s.root.join(".robin"), &s.cache] {
        fs::remove_dir_all(folder).unwrap();
    }
    std::thread::sleep(Duration::from_millis(1100));
    s.build(&["debug"]);
    same(&first, &bmis(&s));
}

#[test]
fn what_gcc_cannot_do_is_refused_before_anything_is_compiled() {
    if !gcc() {
        return;
    }
    for (name, settings) in
        [("lto", "lto = \"thin\""), ("sanitize_ignore", "sanitize = [\"undefined\"]\nsanitize_ignore = \"ignore.txt\"")]
    {
        let s = checkout("w");
        s.put("ignore.txt", "");
        s.edit("robin.toml", "[profile.dev]", &format!("[profile.dev]\n{settings}"));
        let out = s.try_build(&["debug"]);
        let said = stderr(&out);
        assert!(!out.status.success(), "{name}: {said}");
        assert!(said.contains(&format!("`{name}`")) && said.contains("toolchain `host`"), "{name}: {said}");
        assert!(!s.root.join(".robin/bmi").exists(), "{name}");
    }
}

#[test]
fn a_standard_header_after_an_import_gives_a_hint() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    s.put("late/robin.toml", "[library.late]\nsources = [\"held.cppm\", \"use.cpp\"]\n");
    s.put(
        "late/held.cppm",
        "module;\n#include <vector>\nexport module held;\nexport inline std::vector<int> held() { return {1}; }\n",
    );
    s.put("late/use.cpp", "import held;\n#include <vector>\nstd::vector<int> all = held();\n");
    let out = s.try_build(&["debug:late"]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("late/use.cpp"), "{said}");
    assert!(said.replace('`', "").contains("include standard headers before the first import"), "{said}");
    s.put("late/use.cpp", "#include <vector>\nimport held;\nstd::vector<int> all = held();\n");
    s.build(&["debug:late"]);
}

/// Puts a program in the place of the one at `path`, which does the same and says that it is `version`.
fn wrap(path: &Path, real: &Path, version: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::remove_file(path);
    fs::write(path, format!("#!/bin/sh\n# {version}\nexec {} \"$@\"\n", real.display())).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Where the driver in the toolchain `tools` finds `cc1plus`. The links on the way there become folders of links, so
/// that the file can be another one.
fn own_cc1plus(tools: &Path) -> PathBuf {
    let driver = tools.join("bin").join(compiler());
    let out = Command::new(driver).args(["-no-canonical-prefixes", "-print-prog-name=cc1plus"]).output().unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    let inside = said.trim().strip_prefix(&format!("{}/bin/../", tools.display())).expect("it is in the toolchain");
    let path = tools.join(inside);
    let above: Vec<&Path> = path.ancestors().skip(1).take_while(|folder| *folder != tools).collect();
    for folder in above.into_iter().rev().filter(|folder| folder.is_symlink()) {
        let real = folder.canonicalize().unwrap();
        fs::remove_file(folder).unwrap();
        fs::create_dir(folder).unwrap();
        for entry in fs::read_dir(real).unwrap().flatten() {
            std::os::unix::fs::symlink(entry.path(), folder.join(entry.file_name())).unwrap();
        }
    }
    path
}

#[test]
fn another_program_behind_the_same_driver_builds_again() {
    if !gcc() {
        return;
    }
    let s = checkout("w");
    let tools = s.dir.path().join("tools");
    copy_toolchain(&tools);
    let cc1plus = own_cc1plus(&tools);
    let real = cc1plus.canonicalize().unwrap();
    let ld = tools.join("bin/ld");
    wrap(&cc1plus, &real, 1);
    wrap(&ld, &program("ld"), 1);
    s.edit("robin.toml", &common::toolchain(), &common::toolchain_at(&format!("{:?}", tools.display().to_string())));

    let compiles = |list: &[String]| list.iter().filter(|ran| ran.starts_with("compile ")).cloned().collect::<Vec<_>>();
    let all = s.build(&["debug"]).list();
    assert!(!compiles(&all).is_empty() && all.contains(&"link prog".into()), "{all:?}");
    assert_eq!(s.build(&["debug"]).list(), [""; 0]);
    wrap(&ld, &program("ld"), 2);
    assert_eq!(s.build(&["debug"]).list(), ["link prog"]);
    wrap(&cc1plus, &real, 2);
    assert_eq!(compiles(&s.build(&["debug"]).list()), compiles(&all));
}
