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
        fs::write(cc1plus.with_file_name("my.specs"), "*cc1plus:\n+ -DMORE=1\n\n").unwrap();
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

/// A toolchain of the workspace's own whose folder for GCC's parts can be changed, and that folder.
fn own_toolchain(s: &Space) -> (PathBuf, PathBuf) {
    let tools = s.dir.path().join("tools");
    copy_toolchain(&tools);
    let parts = own_cc1plus(&tools).parent().unwrap().to_path_buf();
    use_toolchain(s, &tools);
    (tools, parts)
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
    use std::os::unix::fs::PermissionsExt;
    if !gcc() {
        return;
    }
    let s = Space::small();
    s.build(&["debug:text"]);
    define_more(&s.root.join("my.specs"), 1);
    let long = "x".repeat(20_000);
    let flags = format!("flags = [\"-specs=my.specs\", \"-DA={long}\", \"-DB={long}\"]");
    put_more(&s, &flags);
    let may = |mode: u32| fs::set_permissions(&s.root, fs::Permissions::from_mode(mode)).unwrap();
    may(0o555);
    let out = s.try_build(&["debug:more"]);
    may(0o755);
    assert!(out.status.success(), "{}", stderr(&out));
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
