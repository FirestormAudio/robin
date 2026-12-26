//! What is about GCC alone. These do nothing unless ROBIN_TEST_COMPILER=gcc.
#![cfg(target_os = "linux")]
mod common;
use common::{
    Space, compiler, compiler_in_braces, copy_program, copy_toolchain, files, gcc, program, stderr, toolchain,
    toolchain_at,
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
        let cc1plus = own_cc1plus(&tools);
        // GCC finds these by paths that name the checkout, if anything does.
        fs::write(own_specs(&tools).join("my.specs"), "*cc1plus:\n+ -DMORE=1\n\n").unwrap();
        wrap(&tools.join("own/cc1plus"), &cc1plus.canonicalize().unwrap(), 1);
        let include = tools.join("include");
        let real = include.canonicalize().unwrap();
        fs::remove_file(&include).unwrap();
        common::copy(&real.join("c++"), &include.join("c++"));
        use_toolchain(s, Path::new("tools"));
        s.edit("robin.toml", "[toolchain.host]\n", "[toolchain.host]\nflags = [\"-B{root}/own\"]\n");
        s.edit("robin.toml", "[\"-std=c++23\"", "[\"-specs=my.specs\", \"-std=c++23\"");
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
    let written = path.with_added_extension("text");
    fs::write(&written, format!("#!/bin/sh\n{text}")).unwrap();
    copy_program(&written, path);
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Has `s` build with the toolchain at `tools`.
fn use_toolchain(s: &Space, tools: &Path) {
    s.edit("robin.toml", &toolchain(), &toolchain_at(&format!("{:?}", tools.display().to_string())));
}

/// Where the driver in the toolchain `tools` finds `cc1plus`. Its folder of libraries, which can be another one,
/// becomes the toolchain's own as well.
fn own_cc1plus(tools: &Path) -> PathBuf {
    own_specs(tools);
    own_part(tools, "-print-prog-name=cc1plus")
}

/// Where that driver looks for specs files, beside its own library. Debian has `cc1plus` in another folder.
fn own_specs(tools: &Path) -> PathBuf {
    own_part(tools, "-print-file-name=libgcc.a").parent().unwrap().to_path_buf()
}

/// The path with which that driver answers `question`. The links on the way there become folders of links, so that the
/// file can be another one.
fn own_part(tools: &Path, question: &str) -> PathBuf {
    let driver = tools.join("bin").join(compiler());
    let out = Command::new(driver).args(["-no-canonical-prefixes", question]).output().unwrap();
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
    script(&tools.join("bin").join(compiler()), "echo 'gcc version 15.2.0 (GCC)' >&2\n");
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
         [platform.arm]\ntoolchain = \"arm\"\nflags = [\"-mcpu=cortex-m4\", \"-mthumb\"]\n\
         cxx_flags = [\"-std=c++23\"]\n\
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
    // Makes a folder of links of `lib`, which gets two more libraries. The assembler counts neither.
    own_cc1plus(&tools);
    let library = |name: &str, version: &str| fs::write(tools.join("lib").join(name), version).unwrap();
    library("libbfd-of-robin.so", "1 libctf-of-robin.so\0");
    library("libctf-of-robin.so", "1");
    library("libbfd-of-others.so", "1");
    script(
        &tools.join("bin/ld"),
        &format!("exec {} \"$@\"\nexit\n\0libbfd-of-robin.so\0", program("ld").canonicalize().unwrap().display()),
    );
    s.build(&["debug:prog"]);
    assert_eq!(s.build(&["debug:prog"]).list(), [""; 0]);
    library("libbfd-of-others.so", "2");
    assert_eq!(s.build(&["debug:prog"]).list(), [""; 0], "it does not load that one");
    library("libbfd-of-robin.so", "2 libctf-of-robin.so\0");
    assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"]);
    library("libctf-of-robin.so", "2");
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

/// A toolchain of the workspace's own whose folder for specs files can be changed, and that folder.
fn own_toolchain(s: &Space) -> (PathBuf, PathBuf) {
    let tools = s.dir.path().join("tools");
    copy_toolchain(&tools);
    own_cc1plus(&tools);
    let specs = own_specs(&tools);
    use_toolchain(s, &tools);
    (tools, specs)
}

/// Puts in `file` a specs file that has every C++ compile define MORE.
fn define_more(file: &Path, more: u32) {
    fs::write(file, format!("*cc1plus:\n+ -DMORE={more}\n\n")).unwrap();
}

/// Adds a library whose object has the value of MORE, which only GCC's own files give.
fn put_more(s: &Space, flags: &str) {
    s.put("more/robin.toml", &format!("[library.more]\nsources = [\"more.cpp\"]\n{flags}\n"));
    s.put("more/more.cpp", "int more = MORE;\n");
}

/// Builds the library `more` before and after `change`, which has to give it another object.
fn makes_another(s: &Space, change: impl Fn()) {
    s.build(&["debug:more"]);
    let first = s.outputs();
    assert_eq!(s.build(&["debug:more"]).list(), [""; 0]);
    change();
    assert_eq!(s.build(&["debug:more"]).list(), ["archive more", "compile more/more.cpp"]);
    assert!(first != s.outputs());
}

#[test]
fn a_driver_that_links_to_another_installation_builds_again() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    let main = s.dir.path().join("main");
    copy_toolchain(&main);
    let driver = main.join("bin").join(compiler());
    let use_installation = |name: &str| {
        let _ = fs::remove_file(&driver);
        std::os::unix::fs::symlink(s.dir.path().join(name).join("bin").join(compiler()), &driver).unwrap();
    };
    for (number, name) in ["a", "b"].into_iter().enumerate() {
        let tools = s.dir.path().join(name);
        copy_toolchain(&tools);
        let cc1plus = own_cc1plus(&tools);
        let real = cc1plus.canonicalize().unwrap();
        script(&cc1plus, &format!("exec {} -DMORE={number} \"$@\"\n", real.display()));
    }
    use_toolchain(&s, &main);
    put_more(&s, "");
    use_installation("a");
    makes_another(&s, || use_installation("b"));
}

#[test]
fn an_assembler_that_is_added_where_the_driver_looks_first_counts() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    let (tools, _) = own_toolchain(&s);
    let out = Command::new(program(&compiler())).arg("-dumpmachine").output().unwrap();
    let folder = tools.join(String::from_utf8(out.stdout).unwrap().trim());
    let _ = fs::remove_file(&folder);
    fs::create_dir(&folder).unwrap();
    let all = s.build(&["debug:text"]).list();
    assert_eq!(s.build(&["debug:text"]).list(), [""; 0]);
    wrap(&folder.join("bin/as"), &program("as"), 1);
    assert_eq!(s.build(&["debug:text"]).list(), all);
}

/// It loads libbfd, which loads libsframe.
#[test]
fn the_libraries_of_the_assembler_count() {
    if !gcc() {
        return;
    }
    for name in ["libbfd-", "libsframe.so."] {
        let s = Space::small();
        let (tools, _) = own_toolchain(&s);
        let all = fs::read_dir(tools.join("lib")).unwrap().flatten().map(|entry| entry.path());
        let is_one = |path: &PathBuf| {
            let file = path.file_name().unwrap().to_string_lossy();
            file.starts_with(name) && file.contains(".so")
        };
        let libraries: Vec<PathBuf> = all.filter(is_one).collect();
        if libraries.is_empty() {
            println!("skipped: the assembler has no {name} of its own beside GCC");
            continue;
        }
        let all = s.build(&["debug:text"]).list();
        // The assembler itself still loads the system's.
        for library in libraries {
            let mut bytes = fs::read(&library).unwrap();
            bytes.push(0);
            fs::remove_file(&library).unwrap();
            fs::write(&library, bytes).unwrap();
        }
        assert_eq!(s.build(&["debug:text"]).list(), all, "{name}");
    }
}

#[test]
fn the_specs_in_gccs_own_folder_count() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    let (_, parts) = own_toolchain(&s);
    put_more(&s, "");
    define_more(&parts.join("specs"), 1);
    makes_another(&s, || define_more(&parts.join("specs"), 2));
}

/// Firmware is built so, with `nano.specs`.
#[test]
fn a_specs_file_that_only_gcc_can_find_counts() {
    if !gcc() {
        return;
    }
    let flags = "flags = [\"--specs=my.specs\"]";
    for place in ["toolchain", "platform", "profile", "target"] {
        let s = Space::small();
        let (_, parts) = own_toolchain(&s);
        put_more(&s, if place == "target" { flags } else { "" });
        match place {
            "toolchain" => s.edit("robin.toml", "[toolchain.host]\n", &format!("[toolchain.host]\n{flags}\n")),
            "platform" => {
                s.edit("robin.toml", "flags = [\"-std=c++23\"", "flags = [\"-specs=my.specs\", \"-std=c++23\"")
            }
            // As two arguments.
            "profile" => s.edit("robin.toml", "flags = [\"-g\"", "flags = [\"-specs\", \"my.specs\", \"-g\""),
            _ => {}
        }
        fs::write(parts.join("my.specs"), "%include <inner.specs>\n").unwrap();
        define_more(&parts.join("inner.specs"), 1);
        println!("{place}");
        makes_another(&s, || define_more(&parts.join("inner.specs"), 2));
    }
}

#[test]
fn a_specs_file_of_a_link_counts() {
    if !gcc() {
        return;
    }
    let s = checkout("w");
    let (_, parts) = own_toolchain(&s);
    s.edit("prog/robin.toml", "deps =", "link_flags = [\"-specs=my.specs\"]\ndeps =");
    let define = |value: u32| {
        fs::write(parts.join("my.specs"), format!("*lib:\n+ --defsym=more={value}\n\n")).unwrap();
    };
    define(1);
    s.build(&["debug:prog"]);
    assert_eq!(s.build(&["debug:prog"]).list(), [""; 0]);
    define(2);
    assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"]);
}

/// Another flag can say where GCC looks for it before it looks in the workspace.
#[test]
fn a_specs_file_in_a_sysroot_counts() {
    if !gcc() {
        return;
    }
    // The flags of the toolchain and of the platform, and whether the workspace has a file of that name as well.
    let cases = [
        ("", "\"--sysroot=sysroot\", \"-specs=my.specs\"", false),
        ("", "\"--sysroot=sysroot\", \"-specs=my.specs\"", true),
        // The toolchain by itself takes the one in the workspace.
        ("\"-specs=my.specs\"", "\"--sysroot=sysroot\"", true),
    ];
    for (toolchain, platform, has_another) in cases {
        let s = Space::small();
        put_more(&s, "");
        s.edit("robin.toml", "[toolchain.host]\n", &format!("[toolchain.host]\nflags = [{toolchain}]\n"));
        s.edit("robin.toml", "[\"-std=c++23\"", &format!("[{platform}, \"-std=c++23\""));
        if has_another {
            define_more(&s.root.join("my.specs"), 3);
        }
        let used = s.root.join("sysroot/lib/my.specs");
        fs::create_dir_all(used.parent().unwrap()).unwrap();
        define_more(&used, 1);
        makes_another(&s, || define_more(&used, 2));
    }
}

/// `-v` alone would have GCC link, if there is a flag for the linker.
#[test]
fn a_toolchain_can_have_flags_for_the_linker() {
    if !gcc() {
        return;
    }
    for flag in ["-static-libstdc++", "-Wl,-O1"] {
        let s = Space::small();
        s.edit("robin.toml", "[toolchain.host]\n", &format!("[toolchain.host]\nflags = [\"{flag}\"]\n"));
        s.build(&["debug:text"]);
        assert_eq!(s.build(&["debug:text"]).list(), [""; 0]);
    }
}

#[test]
fn a_specs_file_of_a_command_counts() {
    if !gcc() {
        return;
    }
    for flags in ["\"-specs=my.specs\"", "\"-Bown\", \"-specs=my.specs\""] {
        let s = Space::small();
        let (_, parts) = own_toolchain(&s);
        let run = format!("[\"{{cxx}}\", {flags}, \"-E\", \"-P\", \"in.cpp\", \"-o\", \"{{out}}/flags.h\"]");
        let command = format!("\n[command.gen]\nrun = {run}\ninputs = [\"in.cpp\"]\noutputs = [\"flags.h\"]\n");
        s.put("robin.toml", &(s.read("robin.toml") + &command));
        s.put("in.cpp", "int made = MORE;\n");
        s.put("more/more.cpp", "#include \"flags.h\"\n");
        s.put("more/robin.toml", "[library.more]\nsources = [\"more.cpp\"]\ninclude_dirs = [\"{gen}\"]\n");
        let specs = if flags.contains("own") { s.root.join("own/my.specs") } else { parts.join("my.specs") };
        fs::create_dir_all(specs.parent().unwrap()).unwrap();
        define_more(&specs, 1);
        s.build(&["debug:more"]);
        assert_eq!(s.build(&["debug:more"]).list(), [""; 0]);
        define_more(&specs, 2);
        assert!(s.build(&["debug:more"]).list().contains(&"command gen".into()));
    }
}

#[test]
fn programs_in_a_folder_that_the_toolchain_names_count() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    put_more(&s, "");
    let real = Command::new(program(&compiler())).arg("-print-prog-name=cc1plus").output().unwrap();
    let real = String::from_utf8(real.stdout).unwrap();
    let put = |more: u32| {
        script(&s.root.join("own/cc1plus"), &format!("exec {} -DMORE={more} \"$@\"\n", real.trim()));
    };
    put(1);
    s.edit("robin.toml", "[toolchain.host]\n", "[toolchain.host]\nflags = [\"-Bown\"]\n");
    makes_another(&s, || put(2));
}

#[test]
fn a_folder_of_programs_is_only_taken_from_the_toolchain() {
    if !gcc() {
        return;
    }
    let refused = |flag: &str, edit: &dyn Fn(&Space, &str)| {
        let s = checkout("w");
        edit(&s, &format!("\"{flag}\""));
        let said = stderr(&s.try_build(&["debug", "-v"]));
        assert!(said.contains(&format!("`{flag}`")) && said.contains("the toolchain's `flags`"), "{said}");
        assert!(!said.contains(" -c "), "{said}");
    };
    refused("-Bown", &|s, flag| s.edit("robin.toml", "[\"-std=c++23\"", &format!("[{flag}, \"-std=c++23\"")));
    refused("-Bown", &|s, flag| s.edit("robin.toml", "[\"-g\"", &format!("[{flag}, \"-g\"")));
    refused("--prefix=own", &|s, flag| s.edit("app/robin.toml", "[\"-fno-rtti\"", &format!("[{flag}, \"-fno-rtti\"")));
    refused("-Bown", &|s, flag| s.edit("prog/robin.toml", "deps =", &format!("link_flags = [{flag}]\ndeps =")));
    // Another program's flag.
    let s = checkout("w");
    s.edit("prog/robin.toml", "deps =", "link_flags = [\"-Xlinker\", \"-Bsymbolic\"]\ndeps =");
    s.build(&["debug:prog"]);
}

#[test]
fn what_gcc_says_of_a_wrong_flag_is_shown() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    s.edit("robin.toml", "[\"-std=c++23\"", "[\"-specs=gone.specs\", \"-std=c++23\"");
    let said = stderr(&s.try_build(&["debug:text"]));
    assert!(said.contains("fatal error") && said.contains("gone.specs"), "{said}");
}

#[test]
fn odd_paths_and_partitions_compile() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    s.put("odd/robin.toml", "[library.odd]\nsources = [\"a b/*.cpp*\"]\ninclude_dirs = [\"a b/in $x\"]\n");
    s.put("odd/a b/in $x/h #1$.h", "#define ONE 1\n");
    s.put(
        "odd/a b/face #1$.cppm",
        "module;\n#include \"h #1$.h\"\nexport module odd;\nexport import :out;\nimport :in;\n\
         export int all() { return ONE + out() + in(); }\n",
    );
    s.put("odd/a b/out$.cppm", "export module odd:out;\nexport int out() { return 1; }\n");
    s.put("odd/a b/in #.cpp", "module odd:in;\nint in() { return 1; }\n");
    s.build(&["debug:odd"]);
    assert_eq!(s.build(&["debug:odd"]).list(), [""; 0]);
    s.put("odd/a b/in $x/h #1$.h", "#define ONE 2\n");
    assert_eq!(s.build(&["debug:odd"]).list(), ["archive odd", "compile odd/a b/face #1$.cppm"]);
}

/// Builds `prog` of `s` before and after `define` changes a specs file, which has to change the program.
fn links_another(s: &Space, define: impl Fn(u32)) {
    define(1);
    s.build(&["debug:prog"]);
    let first = s.outputs();
    assert_eq!(s.build(&["debug:prog"]).list(), [""; 0]);
    define(2);
    assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"]);
    assert!(first != s.outputs());
}

/// GCC reads these when it links, though no flag names a file.
#[test]
fn the_specs_files_of_a_link_by_itself_count() {
    if !gcc() {
        return;
    }
    for (flag, file, name) in [("-fopenmp", "libgomp.spec", "link_gomp"), ("-fgnu-tm", "libitm.spec", "link_itm")] {
        let s = checkout("w");
        s.edit("robin.toml", "[toolchain.host]\n", "[toolchain.host]\nflags = [\"-Bown\"]\n");
        s.edit("prog/robin.toml", "deps =", &format!("link_flags = [\"{flag}\"]\ndeps ="));
        println!("{flag}");
        links_another(&s, |value| s.put(&format!("own/{file}"), &format!("*{name}:\n--defsym=more={value}\n\n")));
    }
}

#[test]
fn a_specs_file_of_a_link_in_a_sysroot_counts() {
    if !gcc() {
        return;
    }
    let s = checkout("w");
    s.edit(
        "prog/robin.toml",
        "deps =",
        "link_flags = [\"--sysroot=sysroot\", \"-specs=my.specs\", \"-Wl,--sysroot=/\"]\ndeps =",
    );
    // It is not the one that counts.
    s.put("my.specs", "*lib:\n+ --defsym=more=3\n\n");
    links_another(&s, |value| s.put("sysroot/lib/my.specs", &format!("*lib:\n+ --defsym=more={value}\n\n")));
}

/// Each has a toolchain in it, so that GCC names all that it finds by paths of the checkout, if it can.
#[test]
fn checkouts_with_toolchains_of_their_own_share_links() {
    if !gcc() {
        return;
    }
    let (first, mut second) = (checkout("w"), checkout("a-checkout-with-a-much-longer-path"));
    second.cache = first.cache.clone();
    for s in [&first, &second] {
        let tools = s.root.join("tools");
        copy_toolchain(&tools);
        // Its folders are links to one system otherwise.
        own_cc1plus(&tools);
        script(&tools.join("own/ld"), &format!("exec {} \"$@\"\n", program("ld").canonicalize().unwrap().display()));
        fs::write(tools.join("own/libgomp.spec"), "*link_gomp:\n--defsym=more=1\n\n").unwrap();
        use_toolchain(s, Path::new("tools"));
        s.edit("robin.toml", "[toolchain.host]\n", "[toolchain.host]\nflags = [\"-B{root}/own\"]\n");
        s.edit("prog/robin.toml", "deps =", "link_flags = [\"-fopenmp\"]\ndeps =");
    }
    assert!(first.build(&["debug:prog"]).list().contains(&"link prog".into()));
    assert_eq!(second.build(&["debug:prog"]).list(), [""; 0]);
    same(&first.outputs(), &second.outputs());
}

/// GCC answers some of them without its version.
#[test]
fn a_command_can_ask_gcc_with_a_specs_file() {
    if !gcc() {
        return;
    }
    let questions = [
        "-print-file-name=libc.a",
        "-print-search-dirs",
        "-print-multi-lib",
        "-print-multi-directory",
        "-print-sysroot",
        "-dumpmachine",
        "-dumpversion",
        "-dumpspecs",
    ];
    let s = Space::small();
    define_more(&s.root.join("my.specs"), 1);
    s.edit("robin.toml", "[\"-std=c++23\"", "[\"-specs=my.specs\", \"-std=c++23\"");
    let mut text = s.read("robin.toml");
    let mut folders = Vec::new();
    for (i, question) in questions.iter().enumerate() {
        for (kind, flags) in [("own", "\"-specs=my.specs\""), ("all", "\"{flags}\"")] {
            let name = format!("{kind}{i}");
            let shell = "\"/bin/sh\", \"-c\", \"\\\"$@\\\" > {out}/x.h && : > {out}/x.h\", \"sh\"";
            let run = format!("[{shell}, \"{{cxx}}\", {flags}, \"{question}\"]");
            text += &format!("\n[command.{name}]\nrun = {run}\noutputs = [\"x.h\"]\n");
            folders.push(format!("\"{{{name}}}\""));
        }
    }
    s.put("robin.toml", &text);
    s.put("more/more.cpp", "#include \"x.h\"\n");
    let folders = folders.join(", ");
    s.put("more/robin.toml", &format!("[library.more]\nsources = [\"more.cpp\"]\ninclude_dirs = [{folders}]\n"));
    s.build(&["debug:more"]);
    assert_eq!(s.build(&["debug:more"]).list(), [""; 0]);
    define_more(&s.root.join("my.specs"), 2);
    assert!(s.build(&["debug:more"]).list().contains(&"command own0".into()));
}

/// More flags than fit on a command line go into a file.
#[test]
fn a_long_question_leaves_the_workspace_alone() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    s.build(&["debug:text"]);
    define_more(&s.root.join("my.specs"), 1);
    let long = "x".repeat(20_000);
    let flags = format!("flags = [\"-specs=my.specs\", \"-DA={long}\", \"-DB={long}\"]");
    put_more(&s, &flags);
    let tools = s.dir.path().join("tools");
    copy_toolchain(&tools);
    use_toolchain(&s, &tools);
    // Says where each file with arguments is. That no such file could be made would not stop root.
    let named = s.dir.path().join("named");
    let text = format!(
        "case \"$1\" in @*) echo \"$1\" >> {};; esac\nexec {} \"$@\"\n",
        named.display(),
        program(&compiler()).display()
    );
    script(&tools.join("bin").join(compiler()), &text);
    s.build(&["debug:more"]);
    let named = fs::read_to_string(named).unwrap();
    let scratch = format!("@{}/", s.root.canonicalize().unwrap().join(".robin/tmp").display());
    // One for the question, and one each for the scan and the compile.
    assert!(named.lines().count() >= 3 && named.lines().all(|path| path.starts_with(&scratch)), "{named}");
}

/// Those that the flags for compiles name are no matter for whoever links.
#[test]
fn a_link_list_has_the_specs_files_of_its_link_flags() {
    if !gcc() {
        return;
    }
    let s = Space::small();
    let (_, parts) = own_toolchain(&s);
    for file in ["specs", "inner.specs", "hidden.specs", "platform.specs"] {
        define_more(&parts.join(file), 1);
    }
    let outer = "%include <inner.specs>\n%include <inner.specs>\n";
    s.put("near.specs", outer);
    s.edit("robin.toml", "[\"-std=c++23\"", "[\"-specs=platform.specs\", \"-std=c++23\"");
    let files = |flags: &str| -> Vec<String> {
        s.put("list/robin.toml", &format!("[link_list.bundle]\ndeps = [\"text\"]\nlink_flags = [{flags}]\n"));
        s.build(&["debug:bundle"]);
        let list: serde_json::Value = serde_json::from_str(&s.read(".robin/out/debug/bundle.link.json")).unwrap();
        let name = |file: &serde_json::Value| file["path"].as_str().unwrap().rsplit('/').next().unwrap().to_string();
        list["files"].as_array().unwrap().iter().map(name).collect()
    };
    assert_eq!(files("\"-Wl,-O1\""), [""; 0]);
    assert_eq!(files("\"-specs=hidden.specs\""), ["hidden.specs"]);
    assert_eq!(files("\"-specs\", \"near.specs\""), ["near.specs", "inner.specs"]);
}

/// GCC takes one without a look at the header, which may have changed since, and says nothing of either.
#[test]
fn precompiled_headers_are_not_used() {
    if !gcc() {
        return;
    }
    // Each folder with its way to include `h.h`, the flags for that, and where the precompiled one is.
    let ways = [
        ("quoted", "#include \"h.h\"", "", "h.h.gch"),
        ("searched", "#include <h.h>", "include_dirs = [\".\"]", "h.h.gch"),
        ("first", "", "flags = [\"-include\", \"first/h.h\"]", "h.h.gch"),
        ("macros", "", "flags = [\"-imacros\", \"macros/h.h\"]", "h.h.gch"),
        ("nested", "#include \"outer.h\"", "", "h.h.gch"),
        ("in_folder", "#include \"h.h\"", "", "h.h.gch/any"),
        ("earlier", "#include <h.h>", "include_dirs = [\"other\", \".\"]", "other/h.h.gch"),
    ];
    let driver = |s: &Space, args: &[&str]| {
        let out = Command::new(program(&compiler())).args(args).current_dir(&s.root).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
    };
    for (language, ending) in [("c", "c"), ("c++", "cpp"), ("c", "S")] {
        for more in ["", ", \"-save-temps=obj\""] {
            // The one checkout has precompiled headers, and the other has none.
            let (s, clean) = (Space::small(), Space::small());
            for s in [&s, &clean] {
                s.edit(
                    "robin.toml",
                    "flags = [\"-std=c++23\", \"-Wall\", \"-Werror\"]",
                    "cxx_flags = [\"-std=c++23\"]",
                );
                s.edit("robin.toml", "flags = [\"-g\"]\nspeed = [\"-Og\"]", &format!("flags = [\"-g\"{more}]"));
                for (name, include, flags, _) in ways {
                    s.put(&format!("{name}/robin.toml"), &format!("[library.{name}]\nsources = [\"u.*\"]\n{flags}\n"));
                    let value =
                        if ending == "S" { ".data\n.globl value\nvalue: .long V\n" } else { "int value = V;\n" };
                    s.put(&format!("{name}/u.{ending}"), &format!("{include}\n{value}"));
                    s.put(&format!("{name}/outer.h"), "#include \"h.h\"\n");
                    s.put(&format!("{name}/other/none.h"), "");
                    s.put(&format!("{name}/h.h"), "#define V 2\n");
                }
            }
            for (name, .., precompiled) in ways {
                let (header, to) = (format!("{name}/h.h"), format!("{name}/{precompiled}"));
                s.put(&header, "#define V 1\n");
                fs::create_dir_all(s.root.join(&to).parent().unwrap()).unwrap();
                let std: &[&str] = if language == "c" { &[] } else { &["-std=c++23"] };
                // For `-imacros`, GCC only takes one that has no header of the C library in it.
                let empty: &[&str] = if name == "macros" { &["-imacros", "/dev/null"] } else { &[] };
                let kind = format!("{language}-header");
                driver(&s, &[std, empty, &["-g", "-x", &kind, &header, "-o", &to]].concat());
                s.put(&header, "#define V 2\n");
            }
            if ending == "c" {
                // GCC by itself does take it.
                driver(&s, &["-g", "-x", "c", "-c", "quoted/u.c", "-o", "with.o"]);
                driver(&clean, &["-g", "-x", "c", "-c", "quoted/u.c", "-o", "with.o"]);
                assert!(fs::read(s.root.join("with.o")).unwrap() != fs::read(clean.root.join("with.o")).unwrap());
            }
            let targets: Vec<String> = ways.iter().map(|(name, ..)| format!("debug:{name}")).collect();
            let targets: Vec<&str> = targets.iter().map(String::as_str).collect();
            s.build(&targets);
            clean.build(&targets);
            println!("{ending} {more}");
            same(&s.outputs(), &clean.outputs());
            // The header counts, whatever is beside it.
            s.put("quoted/h.h", "#define V 3\n");
            assert_eq!(s.build(&targets).list(), ["archive quoted", &format!("compile quoted/u.{ending}")]);
        }
    }
}

/// `collect2` passes over it.
#[test]
fn a_linker_that_cannot_be_run_is_not_the_one_that_counts() {
    use std::os::unix::fs::PermissionsExt;
    if !gcc() {
        return;
    }
    let s = checkout("w");
    s.edit("robin.toml", "[toolchain.host]\n", "[toolchain.host]\nflags = [\"-Bown\"]\n");
    let own = s.root.canonicalize().unwrap().join("own/ld");
    put_linker(&s, &own, 1);
    let may = |mode: u32| fs::set_permissions(&own, fs::Permissions::from_mode(mode)).unwrap();
    may(0o644);
    s.build(&["debug:prog"]);
    assert_eq!(linkers_that_ran(&s), Vec::<PathBuf>::new());
    may(0o755);
    assert_eq!(s.build(&["debug:prog"]).list(), ["link prog"]);
    assert_eq!(linkers_that_ran(&s), std::slice::from_ref(&own));

    // In `bin`, GCC would pass over them too, and take others from PATH.
    let (s, tools) = checkout_with_tools();
    for (name, what) in [("ld", "bin/ld to link with"), ("as", "bin/as, which")] {
        let place = tools.join("bin").join(name);
        wrap(&place, &program(name).canonicalize().unwrap(), 1);
        fs::set_permissions(&place, fs::Permissions::from_mode(0o644)).unwrap();
        let said = stderr(&s.try_build(&["debug:prog"]));
        assert!(said.contains("there is no") && said.contains(what), "{said}");
    }
}

/// The second build finds the report of the first.
#[test]
fn reports_that_gcc_writes_are_no_inputs() {
    if !gcc() {
        return;
    }
    for flag in [
        "-fopt-info-vec=report.txt",
        "-fdump-tree-optimized=report.txt",
        "-fdiagnostics-add-output=sarif:file=report.txt",
    ] {
        let s = Space::small();
        s.put("one/robin.toml", &format!("[library.one]\nsources = [\"one.cpp\"]\nflags = [\"-O3\", \"{flag}\"]\n"));
        for value in 1..4 {
            let loops = "void one(int* a) { for (int i = 0; i < 1000; i++) a[i] += ";
            s.put("one/one.cpp", &format!("{loops}{value}; }}\n"));
            assert_eq!(s.build(&["debug:one"]).list(), ["archive one", "compile one/one.cpp"], "{flag}");
            assert!(s.root.join("report.txt").is_file(), "{flag}");
            assert_eq!(s.build(&["debug:one"]).list(), [""; 0], "{flag}");
        }
    }
}

#[test]
fn a_link_that_cannot_be_prepared_stops_no_others() {
    if !gcc() {
        return;
    }
    let s = checkout("w");
    s.put("robin.toml", &(s.read("robin.toml") + "\n[command.gen]\nrun = [\"/bin/false\"]\noutputs = [\"x.specs\"]\n"));
    s.put("good/robin.toml", "[library.good]\nsources = [\"good.cpp\"]\n");
    s.put("good/good.cpp", "int good;\n");
    s.put("bad/bad.cpp", "int main() {}\n");
    for (kind, flag) in
        [("executable", "-specs={gen}/x.specs"), ("plugin", "-specs={gen}/x.specs"), ("executable", "-fuse-ld=nothere")]
    {
        s.put("bad/robin.toml", &format!("[{kind}.bad]\nsources = [\"bad.cpp\"]\nlink_flags = [\"{flag}\"]\n"));
        let _ = fs::remove_dir_all(s.root.join(".robin/out"));
        let out = s.try_build(&["debug", "-k"]);
        let said = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{said}");
        assert!(said.contains(": 1 error\n") && !said.contains("cannot read spec file"), "{kind} {flag}: {said}");
        let made = s.outputs();
        assert!(made.contains_key("debug/libgood.a") && made.contains_key("debug/prog"), "{:?}", made.keys());
        assert!(!made.keys().any(|path| path.contains("bad")), "{:?}", made.keys());
    }
    // Without `-k`, it fails before anything is compiled.
    s.put("good/good.cpp", "int good = 2;\n");
    let said = stderr(&s.try_build(&["debug", "-v"]));
    assert!(said.contains("nothere") && !said.contains(" -c "), "{said}");
}

/// How many questions about links run at once, at most, if GCC takes a while for each.
#[test]
fn gcc_is_asked_about_links_side_by_side() {
    if !gcc() {
        return;
    }
    let (s, tools) = checkout_with_tools();
    let log = s.dir.path().join("asked");
    let note = |sign: &str| format!("echo {sign} >> {}", log.display());
    let (begin, end) = (note("+"), note("-"));
    let real = program(&compiler());
    let text = format!(
        "case \"$*\" in *-###*x.o) {begin}; sleep 0.1; {0} \"$@\"; code=$?; {end}; exit $code;; esac\n\
         exec {0} \"$@\"\n",
        real.display()
    );
    script(&tools.join("bin").join(compiler()), &text);
    let program = |i: usize| {
        let flags = format!("link_flags = [\"-Wl,--defsym=more={}\"]", i % 8);
        format!("[executable.p{i}]\nsources = [\"main.cpp\"]\n{flags}\n")
    };
    s.put("all/robin.toml", &(0..16).map(program).collect::<String>());
    s.put("all/main.cpp", "int main() {}\n");
    let targets: Vec<String> = (0..16).map(|i| format!("debug:p{i}")).collect();
    let mut args: Vec<&str> = targets.iter().map(String::as_str).collect();
    args.extend(["-j", "3"]);
    s.build(&args);
    let _ = fs::remove_file(&log);
    assert_eq!(s.build(&args).list(), [""; 0]);
    let (mut now, mut most, mut asked) = (0, 0, 0);
    for line in fs::read_to_string(&log).unwrap().lines() {
        now += if line == "+" { 1 } else { -1 };
        most = most.max(now);
        asked += usize::from(line == "+");
    }
    assert_eq!((asked, most), (8, 3), "questions, and how many at once");
}

/// The folder of GCC's own temporary files has another name in every run.
#[test]
fn temporary_files_change_no_output() {
    if !gcc() {
        return;
    }
    for flags in
        ["\"-g\"", "\"-g\", \"-flto\"", "\"-g\", \"-save-temps=obj\"", "\"-g3\", \"-flto\", \"-save-temps=obj\""]
    {
        let (first, mut second) = (checkout("w"), checkout("a-checkout-with-a-much-longer-path"));
        for s in [&first, &second] {
            s.edit("robin.toml", "flags = [\"-g\"]", &format!("flags = [{flags}]"));
            s.put("low/robin.toml", "[library.low]\nsources = [\"low.S\"]\n");
            s.put("low/low.S", ".data\n.globl low\nlow: .long 1\n");
            s.edit("prog/robin.toml", "\"text\"", "\"text\", \"low\"");
            println!("{flags}");
            assert!(s.build(&["debug:prog"]).list().contains(&"link prog".into()));
        }
        same(&first.outputs(), &second.outputs());
        same(&bmis(&first), &bmis(&second));
        second.cache = first.cache.clone();
        fs::remove_dir_all(second.root.join(".robin")).unwrap();
        let shared = second.build(&["debug:prog"]);
        assert_eq!((shared.list(), shared.scans), (vec![], 0));
    }
}

/// GCC would read that file before the empty one that keeps it from precompiled headers.
#[test]
fn a_specs_file_that_lets_precompiled_headers_in_is_refused() {
    if !gcc() {
        return;
    }
    let space = |ending: &str, flags: &str| {
        let s = Space::small();
        let (_, parts) = own_toolchain(&s);
        s.edit("robin.toml", "flags = [\"-std=c++23\", \"-Wall\", \"-Werror\"]", "cxx_flags = [\"-std=c++23\"]");
        s.edit("robin.toml", "flags = [\"-g\"]", &format!("flags = [\"-g\"{flags}]"));
        s.put("low/robin.toml", "[library.low]\nsources = [\"u.*\"]\n");
        let value = if ending == "S" { ".data\n.globl value\nvalue: .long V\n" } else { "int value = V;\n" };
        s.put(&format!("low/u.{ending}"), value);
        s.put("low/h.h", "#define V 2\n");
        (s, parts)
    };
    let run = |s: &Space, args: &[&str]| {
        assert!(Command::new(program(&compiler())).args(args).current_dir(&s.root).status().unwrap().success());
    };
    let precompile = |s: &Space| {
        s.put("low/h.h", "#define V 1\n");
        // Without the empty file, GCC only takes it for an `-include`, as it has a header of the C library in it.
        run(s, &["-imacros", "/dev/null", "-g", "-Og", "-x", "c-header", "low/h.h", "-o", "low/h.h.gch"]);
        s.put("low/h.h", "#define V 2\n");
    };
    let refused = |s: &Space, file: &str| {
        let said = stderr(&s.try_build(&["debug:low", "-v"]));
        assert!(said.contains(file) && said.contains("precompiled header") && !said.contains(" -c "), "{said}");
        assert!(said.contains("toolchain `host`") && said.contains("`flags`"), "{said}");
    };
    // GCC itself refuses `-Wp,` and `-Xpreprocessor` there.
    let named = ", \"-specs=outer.specs\", \"-save-temps=obj\"";
    for how in ["-imacros low/h.h", "-imacroslow/h.h", "--imacros low/h.h", "--imacros=low/h.h", "--im low/h.h"] {
        println!("{how}");
        for ending in ["c", "S", "cpp"] {
            let (s, _) = space(ending, named);
            s.put("outer.specs", "%include <inner.specs>\n");
            s.put("inner.specs", &format!("*cpp:\n+ {how}\n\n"));
            if ending == "cpp" {
                // C++ takes no precompiled header. GCC itself does not know every spelling there.
                if how.starts_with("-imacros ") {
                    s.build(&["debug:low"]);
                }
                continue;
            }
            refused(&s, "inner.specs");
            precompile(&s);
            refused(&s, "inner.specs");
        }
    }
    // One that GCC finds by itself.
    let (s, parts) = space("c", "");
    fs::write(parts.join("specs"), "*cpp:\n+ -imacros low/h.h\n\n").unwrap();
    refused(&s, "/specs");
    // One that keeps the empty file from the compiler.
    let (s, _) = space("c", ", \"-specs=few.specs\"");
    s.put("few.specs", "*cpp_unique_options:\n-quiet %i\n\n");
    refused(&s, "few.specs");

    // Those that only do so in the very command that compiles, or that have GCC refuse any other.
    let refuse_others = "%{!MD:%{!M:%{!fsyntax-only:%eno list}}} -imacros low/h.h";
    let conditions = ["MD", "MF*", "MT*", "o*", "c", "frandom-seed*"];
    let conditions = conditions.map(|flag| format!("%{{{flag}:-imacros low/h.h}}"));
    for text in conditions.iter().map(String::as_str).chain([refuse_others]) {
        eprintln!("{text}");
        let (s, _) = space("c", ", \"-specs=some.specs\"");
        s.put("some.specs", &format!("*cpp:\n+ {text}\n\n"));
        precompile(&s);
        refused(&s, "some.specs");
    }
    // One that only scans or only one of the sources sees, one that has it in another file, and one that comes after the
    // empty file.
    for text in [
        "*self_spec:\n+ %{E:%<imacros*}",
        "*self_spec:\n+ %{E:%<i*}",
        "*self_spec:\n+ %{E:%>im*}",
        "*cpp:\n+ %{frandom-seed=v.c:-imacros low/h.h}",
        "*cpp:\n+ %{MD:@more.txt}",
        "*cc1:\n+ -imacros low/h.h",
    ] {
        println!("{text}");
        let (s, _) = space("c", ", \"-specs=some.specs\", \"-save-temps=obj\"");
        s.put("more.txt", "-imacros low/h.h\n");
        s.put("robin.toml", &(s.read("robin.toml") + "\n[library.two]\nsources = [\"first.c\", \"v.c\"]\n"));
        s.put("first.c", "int first;\n");
        s.put("v.c", "int value = V;\n");
        s.put("some.specs", &format!("{text}\n\n"));
        precompile(&s);
        refused(&s, "some.specs");
        let said = stderr(&s.try_build(&["debug:two", "-j", "1"]));
        assert!(said.contains("some.specs") && said.contains("precompiled header"), "{said}");
    }
    // Flags that only look like it do no harm.
    let (s, _) = space("c", ", \"-specs=other.specs\"");
    s.put("other.specs", "*cpp:\n+ -DV=2 %<i %<include* %{i*:-DI}\n\n*link:\n+ --image-base=0\n\n");
    s.build(&["debug:low"]);

    // The user's own flag comes after the empty file.
    let own = ", \"-imacros\", \"low/h.h\"";
    let ((s, _), (clean, _)) = (space("c", own), space("c", own));
    precompile(&s);
    // GCC by itself does take the precompiled one.
    let object = |s: &Space| {
        run(s, &["-imacros", "low/h.h", "-g", "-Og", "-x", "c", "-c", "low/u.c", "-o", "u.o"]);
        fs::read(s.root.join("u.o")).unwrap()
    };
    assert!(object(&s) != object(&clean));
    s.build(&["debug:low"]);
    clean.build(&["debug:low"]);
    same(&s.outputs(), &clean.outputs());
}

/// What is stored of a scan goes by the text that the file had before it.
#[test]
fn a_scan_with_a_specs_file_that_changes_meanwhile_is_not_kept() {
    if !gcc() {
        return;
    }
    let (s, tools) = checkout_with_tools();
    s.edit("robin.toml", "flags = [\"-g\"]", "flags = [\"-g\", \"-specs=my.specs\"]");
    s.put("one/robin.toml", "[library.one]\nsources = [\"one.cpp\"]\n");
    s.put("one/one.cpp", "int one = 1;\n");
    let specs = "*cc1plus:\n+ -DMORE=1\n\n";
    s.put("my.specs", specs);
    let driver = tools.join("bin").join(compiler());
    let real = program(&compiler());
    let with = |change: &str| {
        // The same text each time, so that the toolchain stays the same.
        s.put("change", change);
        let text = "case \"$*\" in *-fdeps-file=*) . ./change;; esac\nexec";
        script(&driver, &format!("{text} {} \"$@\"\n", real.display()));
    };
    with("printf '*cc1plus:\\n+ -DMORE=2\\n\\n' > my.specs\n");
    let said = stderr(&s.try_build(&["debug:one"]));
    assert!(said.contains("my.specs changed during the build"), "{said}");
    s.put("my.specs", specs);
    with("");
    assert_eq!(s.build(&["debug:one"]).scans, 1);
}
