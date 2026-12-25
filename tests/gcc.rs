//! What is about GCC alone. These do nothing unless ROBIN_TEST_COMPILER=gcc.
#![cfg(target_os = "linux")]
mod common;
use common::{
    Space, compiler, compiler_in_braces, copy_toolchain, files, gcc, program, stderr, toolchain, toolchain_at,
};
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

/// Each has the headers of C++ in its own folder, where a path that GCC has resolved would name the checkout.
#[test]
fn checkouts_with_toolchains_of_their_own_share() {
    if !gcc() {
        return;
    }
    let (first, mut second) = (checkout("w"), checkout("a-checkout-with-a-much-longer-path"));
    for s in [&first, &second] {
        let tools = s.root.join("tools");
        copy_toolchain(&tools);
        own_cc1plus(&tools);
        let include = tools.join("include");
        let real = include.canonicalize().unwrap();
        fs::remove_file(&include).unwrap();
        common::copy(&real.join("c++"), &include.join("c++"));
        use_toolchain(s, Path::new("tools"));
    }
    first.build(&["debug"]);
    second.build(&["debug"]);
    same(&first.outputs(), &second.outputs());
    same(&bmis(&first), &bmis(&second));
    second.cache = first.cache.clone();
    fs::remove_dir_all(second.root.join(".robin")).unwrap();
    let shared = second.build(&["debug"]);
    assert_eq!((shared.list(), shared.scans), (vec![], 0));
}

#[test]
fn modules_of_two_checkouts_compile_together() {
    if !gcc() {
        return;
    }
    let (first, mut second) = (checkout("w"), checkout("a-checkout-with-a-much-longer-path"));
    second.cache = first.cache.clone();
    for s in [&first, &second] {
        let library = |name: &str, deps: &str| {
            let text = format!("[library.{name}]\nsources = [\"{name}.cppm\"]\ndeps = [{deps}]\n");
            s.put(&format!("{name}/robin.toml"), &text);
        };
        library("low", "");
        library("mid", "\"low\"");
        library("top", "\"mid\", \"low\"");
        let low = "module;\n#include <vector>\nexport module low;\n\
                   export struct Low { std::vector<int> all; };\n\
                   export inline int low(const Low& l) { return int(l.all.size()); }\n";
        s.put("low/low.cppm", low);
        let mid =
            "export module mid;\nexport import low;\nexport inline int mid(const Low& l) { return low(l) + 1; }\n";
        s.put("mid/mid.cppm", mid);
        s.put(
            "top/top.cppm",
            "export module top;\nimport mid;\nimport low;\nexport int top() { Low l; return mid(l) + low(l); }\n",
        );
    }
    let ran = |s: &Space, target: &str| -> Vec<String> {
        let list = s.build(&[target]).list();
        list.into_iter().filter(|ran| !ran.starts_with("archive ")).collect()
    };
    assert_eq!(ran(&first, "debug:low"), ["compile low/low.cppm"]);
    assert_eq!(ran(&second, "debug:mid"), ["compile mid/mid.cppm"]);
    assert_eq!(ran(&first, "debug:top"), ["compile top/top.cppm"]);
}

/// GCC makes up names for the parts of such an object.
#[test]
fn objects_for_its_own_lto_are_the_same_each_time() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    s.edit("robin.toml", "flags = [\"-g\"]", "flags = [\"-g\", \"-flto\"]");
    s.build(&["debug:text"]);
    let first = s.outputs();
    fs::remove_dir_all(&s.cache).unwrap();
    s.build(&["debug:text"]);
    same(&first, &s.outputs());
}

/// Whoever has tried GCC's modules by hand has such a folder.
#[test]
fn modules_that_gcc_made_by_itself_are_not_used() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    let by_hand = |args: &[&str]| {
        let mut command = Command::new(program(&compiler()));
        command.args(["-std=c++23", "-fmodules"]).args(args).current_dir(&s.root);
        assert!(command.status().unwrap().success());
    };
    s.put("old.cpp", "export module text;\nexport int old();\n");
    by_hand(&["-c", "old.cpp"]);
    assert!(s.root.join("gcm.cache/text.gcm").is_file());
    s.build(&["debug:app"]);

    // GCC would take the header for a module, and not say what is in it.
    by_hand(&["-x", "c++-header", "-c", "text/include/shout.h"]);
    s.edit("text/src/words.cppm", "SHOUT;", "SHOUT == 1;");
    let said = stderr(&s.try_build(&["debug:app"]));
    assert!(said.contains("text/src/words.cppm") && said.contains("`gcm.cache`"), "{said}");
    fs::remove_dir_all(s.root.join("gcm.cache")).unwrap();
    s.build(&["debug:app"]);
}

#[test]
fn what_the_user_sets_for_gcc_changes_nothing() {
    if !gcc() {
        return;
    }
    let s = checkout("w");
    s.build(&["debug:app"]);
    let clean = (s.outputs(), bmis(&s));
    for folder in [&s.root.join(".robin"), &s.cache] {
        fs::remove_dir_all(folder).unwrap();
    }
    // One that comes first on the PATH, and would be taken for the assembler.
    script(&s.dir.path().join("own/as"), "exit 1\n");
    let path = format!("{}:/usr/bin:/bin", s.dir.path().join("own").display());
    let set = [("CXX_MODULE_MAPPER", "nowhere"), ("PWD", "/"), ("COMPILER_PATH", "/nowhere"), ("PATH", &path)];
    let out = s.command(&["debug:app"]).envs(set).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!((s.outputs(), bmis(&s)), clean);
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
        let out = s.try_build(&["debug", "-v"]);
        let said = stderr(&out);
        assert!(!out.status.success() && !said.contains(" -c "), "{name}: {said}");
        assert!(said.contains(&format!("`{name}`")) && said.contains("toolchain `host`"), "{name}: {said}");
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
    script(path, &format!("# {version}\nexec {} \"$@\"\n", real.display()));
}

/// Puts a program in the place of the one at `path`.
fn script(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = fs::remove_file(path);
    // Copied by another process, as `copy_toolchain` does and for its reason.
    let aside = path.with_added_extension("new");
    fs::write(&aside, format!("#!/bin/sh\n{text}")).unwrap();
    assert!(Command::new("cp").arg(&aside).arg(path).status().unwrap().success());
    fs::remove_file(aside).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Has `s` build with the toolchain at `tools`.
fn use_toolchain(s: &Space, tools: &Path) {
    s.edit("robin.toml", &toolchain(), &toolchain_at(&format!("{:?}", tools.display().to_string())));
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
    use_toolchain(&s, &tools);

    let compiles = |list: &[String]| list.iter().filter(|ran| ran.starts_with("compile ")).cloned().collect::<Vec<_>>();
    let all = s.build(&["debug"]).list();
    assert!(!compiles(&all).is_empty() && all.contains(&"link prog".into()), "{all:?}");
    assert_eq!(s.build(&["debug"]).list(), [""; 0]);
    wrap(&ld, &program("ld"), 2);
    assert_eq!(s.build(&["debug"]).list(), ["link prog"]);
    wrap(&cc1plus, &real, 2);
    assert_eq!(compiles(&s.build(&["debug"]).list()), compiles(&all));
}

#[test]
fn a_bmi_of_an_unknown_format_is_not_kept() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    let tools = s.dir.path().join("tools");
    copy_toolchain(&tools);
    let real = format!("{} \"$@\" || exit 1\n", program(&compiler()).display());
    let driver = tools.join("bin").join(compiler());
    script(&driver, &(real.clone() + "for f in .robin/tmp/*/*.gcm; do [ ! -f $f ] || echo more >> $f; done\n"));
    use_toolchain(&s, &tools);
    let said = stderr(&s.try_build(&["debug:text"]));
    assert!(said.contains("text/src/words.cppm: Robin does not know the module format"), "{said}");
    assert!(files(&s.root.join(".robin/bmi")).is_empty());
}

#[test]
fn a_toolchain_that_cannot_work_is_refused() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    let tools = s.dir.path().join("tools");
    copy_toolchain(&tools);
    use_toolchain(&s, &tools);
    let refused = |what: &str| {
        let said = stderr(&s.try_build(&["debug:text"]));
        assert!(said.contains("toolchain `host`") && said.contains(what), "{said}");
    };
    // The driver asks for it by its name alone, so another one could run.
    fs::remove_file(tools.join("bin/as")).unwrap();
    refused("bin/as");
    script(&tools.join("bin").join(compiler()), "echo 15.2.0\n");
    refused("GCC 15.2.0; Robin needs GCC 16.1 or newer");
    fs::remove_file(tools.join("bin").join(compiler())).unwrap();
    refused(&format!("there is no {}", tools.join("bin").join(compiler()).display()));
}

/// Its driver names its assembler and archiver by their paths, in a folder of their own.
#[test]
fn a_cross_compiler_builds_a_library() {
    if !gcc() {
        return;
    }
    if !Path::new("/usr/bin/arm-none-eabi-g++").is_file() {
        return println!("skipped: there is no arm-none-eabi-g++");
    }
    let s = Space::empty();
    s.put(
        "robin.toml",
        "[toolchain.arm]\nroot = \"/usr\"\ncompiler = \"arm-none-eabi-g++\"\n\
         [platform.arm]\ntoolchain = \"arm\"\nflags = [\"-mcpu=cortex-m4\", \"-mthumb\"]\ncxx_flags = [\"-std=c++23\"]\n\
         [profile.dev]\nflags = [\"-g\"]\n\
         [build.board]\nplatform = \"arm\"\nprofile = \"dev\"\n\
         [library.board]\nsources = [\"board.cppm\", \"clock.c\", \"start.S\"]\n",
    );
    s.put(
        "board.cppm",
        "module;\n#include <cstdint>\nexport module board;\nexport std::uint32_t pins() { return 1; }\n",
    );
    s.put("clock.c", "int clock_rate;\n");
    s.put("start.S", ".syntax unified\n.thumb\n.global start\nstart:\n\tbx lr\n");
    s.build(&["board"]);
    let archive = s.root.join(".robin/out/board/libboard.a");
    let out = Command::new("/usr/bin/arm-none-eabi-nm").arg(archive).output().unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(["pins", "clock_rate", "start"].iter().all(|name| said.contains(name)), "{said}");
}

#[test]
fn a_command_of_a_gcc_build_cannot_run_clang() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    let command = "\n[command.gen]\nrun = [\"{clang}\", \"-E\", \"-P\", \"-o\", \"{out}/flags.h\", \"in.h\"]\n\
                   inputs = [\"in.h\"]\noutputs = [\"flags.h\"]\n";
    s.put("robin.toml", &(s.read("robin.toml") + command));
    s.put("in.h", "#define MADE __VERSION__\n");
    s.edit("text/robin.toml", "public.include_dirs = [\"include\"]", "public.include_dirs = [\"include\", \"{gen}\"]");
    let said = stderr(&s.try_build(&["debug:text"]));
    assert!(said.contains("`{clang}`") && said.contains("`{cxx}`") && said.contains("toolchain `host`"), "{said}");
    s.edit("robin.toml", "{clang}", compiler_in_braces());
    s.build(&["debug:text"]);
}

#[test]
fn both_compilers_build_a_library_in_one_workspace() {
    if !gcc() {
        return;
    }
    let llvm = std::env::var("ROBIN_TEST_LLVM").unwrap_or("/usr".into());
    if !Path::new(&llvm).join("bin/clang-scan-deps").is_file() {
        return println!("skipped: there is no Clang");
    }
    let s = Space::small();
    let more = format!(
        "\n[toolchain.llvm]\nroot = {llvm:?}\n\
         [platform.llvm]\ntoolchain = \"llvm\"\nflags = [\"-std=c++23\", \"-Wall\", \"-Werror\"]\n\
         [build.other]\nplatform = \"llvm\"\nprofile = \"dev\"\n"
    );
    s.put("robin.toml", &(s.read("robin.toml") + &more));
    let list = s.build(&["debug:text", "other:text"]).list();
    assert_eq!(list.iter().filter(|ran| *ran == "compile text/src/text.cppm").count(), 2, "{list:?}");
    let names: Vec<String> = bmis(&s).into_keys().collect();
    for ending in [".gcm", ".pcm"] {
        assert_eq!(names.iter().filter(|name| name.ends_with(ending)).count(), 2, "{names:?}");
    }
    let outputs = s.outputs();
    assert_ne!(outputs["debug/libtext.a"], outputs["other/libtext.a"]);
    assert_eq!(s.build(&["debug:text", "other:text"]).list(), [""; 0]);
}

/// Puts a linker at `path` that does what GNU's does, says that it is `version`, and adds its own path to the list `ran`.
fn put_linker(s: &Space, path: &Path, version: u32) {
    let ran = s.dir.path().join("ran");
    let real = program("ld").canonicalize().unwrap();
    script(path, &format!("# {version}\necho \"$0\" >> {}\nexec {} \"$@\"\n", ran.display(), real.display()));
}

/// Which of the linkers of `put_linker` ran since the last call, by their real paths.
fn linkers_that_ran(s: &Space) -> Vec<PathBuf> {
    let ran = s.dir.path().join("ran");
    let list = fs::read_to_string(&ran).unwrap_or_default();
    let _ = fs::remove_file(ran);
    list.lines().map(|path| s.root.join(path).canonicalize().unwrap()).collect()
}

/// A checkout that builds with a toolchain of its own, whose folder it gives too.
fn checkout_with_tools() -> (Space, PathBuf) {
    let s = checkout("w");
    let tools = s.dir.path().canonicalize().unwrap().join("tools");
    copy_toolchain(&tools);
    use_toolchain(&s, &tools);
    (s, tools)
}

/// Where the driver in `tools` looks for a linker before it looks in `bin`. Nothing is there.
fn first_place(tools: &Path) -> PathBuf {
    // From there on it goes by `..`, which has to stay in `tools`.
    own_cc1plus(tools);
    let out = Command::new(program(&compiler())).arg("-dumpmachine").output().unwrap();
    let folder = tools.join(String::from_utf8(out.stdout).unwrap().trim());
    if folder.is_symlink() {
        fs::remove_file(&folder).unwrap();
    }
    folder.join("bin/ld")
}

#[test]
fn each_program_counts_the_linker_that_its_flags_name() {
    if !gcc() {
        return;
    }
    let (s, tools) = checkout_with_tools();
    let bin = |name: &str| tools.join("bin").join(name);
    let names = ["ld", "ld.bfd", "ld.gold", "ld.lld"];
    for name in names {
        put_linker(&s, &bin(name), 1);
    }
    s.put("lld.specs", "*link:\n+ -fuse-ld=lld\n\n");
    // GCC's own order is not always that of the flags.
    let all = [
        ("none", "", "ld"),
        ("last", "\"-fuse-ld=gold\", \"-fuse-ld=bfd\"", "ld.bfd"),
        ("passed", "\"-Wl,-fuse-ld=gold\"", "ld.gold"),
        ("passed_alone", "\"-Xlinker\", \"-fuse-ld=gold\"", "ld.gold"),
        ("long", "\"--use-ld=gold\"", "ld.gold"),
        ("specs", "\"-specs=lld.specs\"", "ld.lld"),
        ("mixed", "\"-Wl,-fuse-ld=lld\", \"-fuse-ld=gold\"", "ld.lld"),
        ("quoted", "\"-Wl,-rpath,a \\\"b\\\\ $c -fuse-ld=lld\", \"-fuse-ld=gold\"", "ld.gold"),
    ];
    let manifest: String = all
        .iter()
        .map(|(name, flags, _)| format!("[executable.{name}]\nsources = [\"main.cpp\"]\nlink_flags = [{flags}]\n"))
        .collect();
    s.put(
        "all/robin.toml",
        &(manifest + "[plugin.loaded]\nsources = [\"main.cpp\"]\nlink_flags = [\"-Wl,-fuse-ld=gold\"]\n"),
    );
    s.put("all/main.cpp", "int main() {}\n");
    s.edit("robin.toml", "\"-Wall\"", "\"-Wall\", \"-fPIC\"");
    let all: Vec<_> = all.into_iter().chain([("loaded", "", "ld.gold")]).collect();
    for (name, _, linker) in &all {
        let list = s.build(&[&format!("debug:{name}")]).list();
        assert!(list.contains(&format!("link {name}")), "{list:?}");
        assert_eq!(linkers_that_ran(&s), [bin(linker)], "{name}");
    }
    let targets: Vec<String> = all.iter().map(|(name, ..)| format!("debug:{name}")).collect();
    let build = || s.build(&targets.iter().map(String::as_str).collect::<Vec<_>>()).list();
    assert_eq!(build(), [""; 0]);
    for changed in names {
        put_linker(&s, &bin(changed), 2);
        let mut expected: Vec<String> =
            all.iter().filter(|(.., linker)| *linker == changed).map(|(name, ..)| format!("link {name}")).collect();
        expected.sort();
        assert_eq!(build(), expected, "{changed}");
    }
    linkers_that_ran(&s);

    // The toolchain's flags come first, and count for those that name none.
    let root = format!("root = {:?}", tools.display().to_string());
    s.edit("robin.toml", &root, &format!("{root}\nflags = [\"-fuse-ld=gold\"]"));
    s.build(&["debug:none"]);
    assert_eq!(linkers_that_ran(&s), [bin("ld.gold")]);
    s.build(&["debug:last"]);
    assert_eq!(linkers_that_ran(&s), [bin("ld.bfd")]);
    put_linker(&s, &bin("ld.gold"), 3);
    assert_eq!(s.build(&["debug:none", "debug:last"]).list(), ["link none"]);
}

/// They come before any that a flag names.
#[test]
fn a_linker_that_only_gcc_knows_of_counts() {
    if !gcc() {
        return;
    }
    let (s, tools) = checkout_with_tools();
    let folder = first_place(&tools).parent().unwrap().to_path_buf();
    s.edit("prog/robin.toml", "deps", "link_flags = [\"-fuse-ld=bfd\"]\ndeps");
    put_linker(&s, &tools.join("bin/ld.bfd"), 1);
    s.build(&["debug:prog"]);
    assert_eq!(linkers_that_ran(&s), [tools.join("bin/ld.bfd")]);
    for name in ["collect-ld", "real-ld"] {
        for version in [1, 2] {
            // `collect-ld` gets the flag too, which GNU's linker does not know.
            let real = program("ld").canonicalize().unwrap();
            let ran = s.dir.path().join("ran");
            let without = "for arg; do shift; [ \"$arg\" = -fuse-ld=bfd ] || set -- \"$@\" \"$arg\"; done";
            let text = format!(
                "# {name} {version}\n{without}\necho \"$0\" >> {}\nexec {} \"$@\"\n",
                ran.display(),
                real.display()
            );
            script(&folder.join(name), &text);
            assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"], "{name} {version}");
            assert_eq!(linkers_that_ran(&s), [folder.join(name)]);
        }
    }
}

#[test]
fn a_linker_that_is_not_there_is_named() {
    if !gcc() {
        return;
    }
    let (s, tools) = checkout_with_tools();
    let refused = |name: &str| {
        let out = s.try_build(&["debug:prog", "-v"]);
        let said = stderr(&out);
        assert!(!out.status.success() && !said.contains(" -c "), "{said}");
        assert!(said.contains("toolchain `host`") && said.contains(&format!("bin/{name} to link with")), "{said}");
    };
    // One that is elsewhere on PATH, as this can be, is not the toolchain's.
    s.edit("prog/robin.toml", "deps", "link_flags = [\"-fuse-ld=bfd\"]\ndeps");
    refused("ld.bfd");
    s.edit("prog/robin.toml", "-fuse-ld=bfd", "-O1");
    fs::remove_file(tools.join("bin/ld")).unwrap();
    refused("ld");
    s.edit("prog/robin.toml", "-O1", "-specs=/none");
    let said = stderr(&s.try_build(&["debug:prog"]));
    assert!(said.contains("toolchain `host`") && said.contains("/none") && !said.contains("to link with"), "{said}");
    // Nothing is linked for a library.
    s.build(&["debug:text"]);
}

/// The driver takes such a flag for a start of names too, but what starts the linker only for a folder.
#[test]
fn a_linker_in_a_folder_that_the_toolchain_names_counts() {
    if !gcc() {
        return;
    }
    let s = checkout("w");
    s.edit("robin.toml", "[toolchain.host]\n", "[toolchain.host]\nflags = [\"-Bmy tools/x-\", \"-Bmy tools\"]\n");
    let folder = s.root.canonicalize().unwrap().join("my tools");
    let (used, unused) = (folder.join("ld"), folder.join("x-ld"));
    put_linker(&s, &used, 1);
    put_linker(&s, &unused, 1);
    s.build(&["debug:prog"]);
    assert_eq!(linkers_that_ran(&s), std::slice::from_ref(&used));
    put_linker(&s, &unused, 2);
    assert_eq!(s.build(&["debug:prog"]).list(), [""; 0]);
    put_linker(&s, &used, 2);
    assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"]);
}

#[test]
fn flags_that_hide_the_linker_are_refused() {
    if !gcc() {
        return;
    }
    let s = checkout("w");
    s.put("more.txt", "-fuse-ld=bfd\n");
    s.put("own.specs", "*linker:\nown-linker\n\n");
    s.edit("prog/robin.toml", "deps", "link_flags = [\"-O1\"]\ndeps");
    let mut flags = "\"-O1\"".to_string();
    for (others, what) in [
        ("\"-Wl,@more.txt\"", "`@more.txt` takes more flags from a file"),
        ("\"-wrapper\", \"env,A=1\"", "starts `env` to link"),
        ("\"-specs=own.specs\"", "starts `own-linker` to link"),
        ("\"-c\"", "does not link"),
        ("\"-dumpversion\"", "does not link"),
    ] {
        s.edit("prog/robin.toml", &flags, others);
        flags = others.to_string();
        let said = stderr(&s.try_build(&["debug:prog"]));
        assert!(said.contains("toolchain `host`") && said.contains(what) && !said.contains("x.o"), "{others}: {said}");
    }
}

/// Neither changes the driver, by which alone an answer of the last build could be known.
#[test]
fn the_linker_is_looked_for_in_every_build() {
    if !gcc() {
        return;
    }
    let (s, tools) = checkout_with_tools();
    let (in_bin, first) = (tools.join("bin/ld"), first_place(&tools));
    put_linker(&s, &in_bin, 1);
    s.build(&["debug:prog"]);
    assert_eq!(linkers_that_ran(&s), [in_bin]);
    put_linker(&s, &first, 2);
    assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"]);
    assert_eq!(linkers_that_ran(&s), [first]);

    // The driver becomes a link to that of another toolchain, which has the rest beside it.
    let others = s.dir.path().canonicalize().unwrap().join("others");
    copy_toolchain(&others);
    let first = first_place(&others);
    put_linker(&s, &first, 3);
    let driver = tools.join("bin").join(compiler());
    fs::remove_file(&driver).unwrap();
    std::os::unix::fs::symlink(others.join("bin").join(compiler()), driver).unwrap();
    assert!(s.build(&["debug:prog"]).list().contains(&"link prog".into()));
    assert_eq!(linkers_that_ran(&s), std::slice::from_ref(&first));
    put_linker(&s, &first, 4);
    assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"]);
}

/// Most of a linker can be in one.
#[test]
fn the_shared_libraries_of_a_linker_count() {
    if !gcc() {
        return;
    }
    let (s, tools) = checkout_with_tools();
    // Makes a folder of links of `lib`, which gets two more libraries.
    own_cc1plus(&tools);
    let library = |name: &str, version: &str| fs::write(tools.join("lib").join(name), version).unwrap();
    library("libbfd-of-robin.so", "1 libsframe-of-robin.so\0");
    library("libsframe-of-robin.so", "1");
    library("libbfd-of-others.so", "1");
    script(
        &tools.join("bin/ld"),
        &format!("exec {} \"$@\"\nexit\n\0libbfd-of-robin.so\0", program("ld").canonicalize().unwrap().display()),
    );
    s.build(&["debug:prog"]);
    assert_eq!(s.build(&["debug:prog"]).list(), [""; 0]);
    library("libbfd-of-others.so", "2");
    assert_eq!(s.build(&["debug:prog"]).list(), [""; 0], "it does not load that one");
    library("libbfd-of-robin.so", "2 libsframe-of-robin.so\0");
    assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"]);
    library("libsframe-of-robin.so", "2");
    assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"], "the other library loads it");
}

/// With `-g`, by the profile of `debug`.
#[test]
fn checkouts_link_the_same_program_with_every_linker() {
    if !gcc() {
        return;
    }
    for flags in ["-fuse-ld=bfd", "-fuse-ld=lld", "-fuse-ld=gold", "-fuse-ld=mold", "-flto"] {
        if let Some(name) = flags.strip_prefix("-fuse-ld=").map(|name| format!("ld.{name}"))
            && !program(&name).is_file()
        {
            println!("skipped: there is no {name}");
            continue;
        }
        let (first, mut second) = (checkout("w"), checkout("a-checkout-with-a-much-longer-path"));
        for s in [&first, &second] {
            s.edit("prog/robin.toml", "deps", &format!("link_flags = [{flags:?}]\ndeps"));
            if flags == "-flto" {
                s.edit("robin.toml", "flags = [\"-g\"]", "flags = [\"-g\", \"-flto\"]");
            }
            assert!(s.build(&["debug:prog"]).list().contains(&"link prog".into()), "{flags}");
            assert_eq!(s.build(&["debug:prog"]).list(), [""; 0], "{flags}");
        }
        let program = first.root.join(".robin/out/debug/prog");
        assert_eq!(Command::new(program).output().unwrap().stdout, b"4\n", "{flags}");
        assert!(first.outputs() == second.outputs(), "{flags}");
        second.cache = first.cache.clone();
        fs::remove_dir_all(second.root.join(".robin")).unwrap();
        assert_eq!(second.build(&["debug:prog"]).list(), [""; 0], "{flags}");
        assert!(first.outputs() == second.outputs(), "{flags}");
    }
}

/// A program for a board: a module, C, assembly, a part of the C library, and a linker script.
fn board() -> Space {
    let s = Space::empty();
    s.put(
        "robin.toml",
        "[toolchain.arm]\nroot = \"/usr\"\ncompiler = \"arm-none-eabi-g++\"\n\
         [platform.arm]\ntoolchain = \"arm\"\nflags = [\"-mcpu=cortex-m4\", \"-mthumb\", \"-ffreestanding\"]\n\
         cxx_flags = [\"-std=c++23\", \"-fno-exceptions\", \"-fno-rtti\"]\n\
         link_flags = [\"-nostartfiles\", \"-Wl,-T,board.ld\"]\n\
         [profile.dev]\nflags = [\"-g\"]\n\
         [build.board]\nplatform = \"arm\"\nprofile = \"dev\"\n\
         [library.clock]\nsources = [\"clock.c\"]\n\
         [executable.image]\nsources = [\"start.S\", \"main.cpp\", \"pins.cppm\"]\n\
         deps = [\"clock\"]\n",
    );
    s.put(
        "board.ld",
        "ENTRY(start)\nSECTIONS {\n  .text 0x08000000 : { KEEP(*(.vectors)) *(.text* .rodata*) }\n  \
         .ARM.exidx : { *(.ARM.exidx*) }\n  .data 0x20000000 : { *(.data*) *(.bss* COMMON) }\n}\n",
    );
    s.put(
        "start.S",
        ".syntax unified\n.thumb\n.section .vectors, \"a\"\n.word 0x20010000\n.word start\n\
         .text\n.global start\n.thumb_func\nstart:\n\tbl run\n\tb start\n",
    );
    s.put("clock.c", "int clock_rate = 16;\nint clock(void) { return clock_rate; }\n");
    s.put("pins.cppm", "export module pins;\nexport int pins() { return 3; }\n");
    s.put(
        "main.cpp",
        "#include <string.h>\nimport pins;\nextern \"C\" int clock();\nconst char* volatile name = \"board\";\n\
         volatile unsigned result;\nextern \"C\" void run() { result = strlen(name) + pins() + clock(); }\n",
    );
    s
}

#[test]
fn a_cross_compiler_links_a_firmware() {
    if !gcc() {
        return;
    }
    if !Path::new("/usr/bin/arm-none-eabi-g++").is_file() {
        return println!("skipped: there is no arm-none-eabi-g++");
    }
    let (first, second) = (board(), board());
    first.build(&["board"]);
    let addresses = || -> BTreeMap<String, u32> {
        let image = first.root.join(".robin/out/board/image");
        let out = Command::new("/usr/bin/arm-none-eabi-nm").arg(image).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let symbol = |line: &str| {
            let mut words = line.split(' ');
            Some((u32::from_str_radix(words.next()?, 16).ok()?, words.nth(1)?.to_string()))
        };
        text.lines().filter_map(symbol).map(|(address, name)| (name, address)).collect()
    };
    let at = addresses();
    for (name, memory) in [("start", 0x0800), ("run", 0x0800), ("strlen", 0x0800), ("clock_rate", 0x2000)] {
        assert_eq!(at[name] >> 16, memory, "{name}: {at:x?}");
    }
    assert_eq!(first.build(&["board"]).list(), [""; 0]);
    second.build(&["board"]);
    same(&first.outputs(), &second.outputs());
    first.edit("board.ld", "0x20000000", "0x10000000");
    assert_eq!(first.build(&["board"]).list(), ["link image"]);
    assert_eq!(addresses()["clock_rate"] >> 16, 0x1000);
}

/// Of some linkers it takes the host's from PATH, and of others only one that has the target in its name.
#[test]
fn a_cross_compiler_counts_the_linker_that_it_takes_from_path() {
    if !gcc() {
        return;
    }
    if !Path::new("/usr/bin/arm-none-eabi-g++").is_file() {
        return println!("skipped: there is no arm-none-eabi-g++");
    }
    let s = board();
    let tools = s.dir.path().canonicalize().unwrap().join("tools");
    fs::create_dir_all(tools.join("bin")).unwrap();
    for name in ["arm-none-eabi-g++", "arm-none-eabi-gcc-ar"] {
        let real = Path::new("/usr/bin").join(name);
        assert!(Command::new("cp").arg(real).arg(tools.join("bin")).status().unwrap().success());
    }
    for folder in ["lib", "arm-none-eabi"] {
        std::os::unix::fs::symlink(Path::new("/usr").join(folder), tools.join(folder)).unwrap();
    }
    s.edit("robin.toml", "root = \"/usr\"", &format!("root = {:?}", tools.display().to_string()));
    let ld = |name: &str, version: u32| {
        let ran = s.dir.path().join("ran");
        let text = format!("# {version}\necho \"$0\" >> {}\nexec /usr/bin/arm-none-eabi-ld \"$@\"\n", ran.display());
        script(&tools.join("bin").join(name), &text);
    };
    for (flag, taken, other) in
        [("gold", "arm-none-eabi-ld.gold", "ld.gold"), ("lld", "ld.lld", "arm-none-eabi-ld.lld")]
    {
        s.edit("robin.toml", "\"-nostartfiles\"", &format!("\"-fuse-ld={flag}\", \"-nostartfiles\""));
        ld(other, 1);
        ld(taken, 1);
        s.build(&["board"]);
        assert_eq!(linkers_that_ran(&s), [tools.join("bin").join(taken)]);
        ld(other, 2);
        assert_eq!(s.build(&["board"]).list(), [""; 0], "{other}");
        ld(taken, 2);
        assert_eq!(s.build(&["board"]).list(), ["link image"], "{taken}");
        linkers_that_ran(&s);
    }
}
