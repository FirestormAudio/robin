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

/// Those in the source itself, also of what a module declares.
#[test]
fn an_ordinary_redefinition_gets_no_hint() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    s.put("late/robin.toml", "[library.late]\nsources = [\"held.cppm\", \"use.cpp\"]\n");
    s.put("late/held.cppm", "export module held;\nexport extern \"C++\" struct Held { int one; };\n");
    for (text, what) in [
        ("import held;\nint twice() { return 1; }\nint twice() { return 2; }\n", "redefinition of 'int twice()'"),
        ("import held;\nstruct Held { long two; };\n", "of module held, imported at late/use.cpp:1"),
    ] {
        s.put("late/use.cpp", text);
        let said = stderr(&s.try_build(&["debug:late"]));
        // GCC starts the line with "In" or "of".
        let said = said.replace("In module", "of module");
        assert!(said.contains(what) && said.contains("redefinition of"), "{said}");
        assert!(!said.contains("include standard headers"), "{said}");
    }
}

#[test]
fn a_build_that_needs_nothing_that_gcc_lacks_is_not_refused() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    let lto = "\n[profile.linked]\nlto = \"full\"\n[build.small]\nplatform = \"host\"\nprofile = \"linked\"\n";
    s.put("robin.toml", &(s.read("robin.toml") + lto));
    // Together with one that is refused, it does not start either.
    let out = s.try_build(&["debug:text", "small:text", "-v"]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(said.contains("build `small`") && !said.contains(&common::shown_compiler()), "{said}");
    s.build(&["debug:text"]);
}

#[test]
fn only_the_gcc_build_of_a_workspace_is_refused_lto() {
    if !gcc() {
        return;
    }
    let Some(llvm) = llvm() else { return };
    let s = Space::small();
    let more = format!(
        "\n[toolchain.llvm]\nroot = {llvm:?}\n\
         [platform.llvm]\ntoolchain = \"llvm\"\nflags = [\"-std=c++23\"]\n\
         [profile.linked]\nlto = \"thin\"\n\
         [build.small]\nplatform = \"host\"\nprofile = \"linked\"\n\
         [build.other]\nplatform = \"llvm\"\nprofile = \"linked\"\n"
    );
    s.put("robin.toml", &(s.read("robin.toml") + &more));
    s.build(&["other:text"]);
    let said = stderr(&s.try_build(&["small:text"]));
    assert!(said.contains("toolchain `host`") && said.contains("`lto`"), "{said}");
}

#[test]
fn programs_import_the_standard_library() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    s.put(
        "say/robin.toml",
        "[library.words]\nsources = [\"words.cppm\"]\n\
         [executable.new]\nsources = [\"new.cpp\"]\ndeps = [\"words\"]\n\
         [executable.old]\nsources = [\"old.cpp\"]\ndeps = [\"words\"]\n",
    );
    s.put(
        "say/words.cppm",
        "export module words;\nimport std;\n\
         export std::vector<std::string> words() { return {\"one\", \"two\"}; }\n",
    );
    let new = "#include <cstdio>\nimport std;\nimport words;\n\
               int main() { for (const auto& word : words()) std::println(\"{}\", word); std::fflush(stdout); }\n";
    s.put("say/new.cpp", new);
    // Only `std.compat` has the names of C outside `std`.
    let old = "import std.compat;\nimport words;\nint main() { ::printf(\"%zu\\n\", words().size()); }\n";
    s.put("say/old.cpp", old);
    let said = |name: &str| {
        let out = Command::new(s.root.join(".robin/out/debug").join(name)).output().unwrap();
        assert!(out.status.success(), "{name}: {}", stderr(&out));
        String::from_utf8(out.stdout).unwrap()
    };
    let targets = ["debug:new", "debug:old"];
    let list = s.build(&targets).list();
    assert_eq!((said("new"), said("old")), ("one\ntwo\n".into(), "2\n".into()));
    assert!(list.iter().any(|ran| ran.ends_with("/std.compat.cc")), "{list:?}");
    assert_eq!(s.build(&targets).list(), [""; 0]);

    // By its name, it is another path to the same files.
    let out = Command::new(program(&compiler())).arg("-print-file-name=libstdc++.modules.json").output().unwrap();
    let manifest = fs::canonicalize(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
    s.edit("robin.toml", "manifest = \"auto\"", &format!("manifest = {:?}", manifest.display().to_string()));
    fs::remove_dir_all(s.root.join(".robin/out")).unwrap();
    s.build(&targets);
    assert_eq!((said("new"), said("old")), ("one\ntwo\n".into(), "2\n".into()));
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
    fs::write(path, format!("#!/bin/sh\n{text}")).unwrap();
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

/// Where Clang is, for a test that needs both.
fn llvm() -> Option<String> {
    let llvm = std::env::var("ROBIN_TEST_LLVM").unwrap_or("/usr".into());
    let is_there = Path::new(&llvm).join("bin/clang-scan-deps").is_file();
    if !is_there {
        println!("skipped: there is no Clang");
    }
    is_there.then_some(llvm)
}

#[test]
fn both_compilers_build_a_library_in_one_workspace() {
    if !gcc() {
        return;
    }
    let Some(llvm) = llvm() else { return };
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
