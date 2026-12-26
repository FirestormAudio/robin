//! Executables. Robin only cross-compiles on Windows, so there is nothing to run there.
#![cfg(unix)]
mod common;
use common::{Space, stderr};
use std::process::Command;

/// The library that stands in for the real one on Windows has too little to print with.
fn small_std() -> bool {
    std::env::var_os("ROBIN_TEST_SMALL_STD").is_some()
}

/// The fixture, with a program `hello` that uses its two libraries.
fn hello() -> Space {
    let s = Space::small();
    s.put("hello/robin.toml", "[executable.hello]\nsources = [\"main.cpp\"]\ndeps = [\"app\"]\n");
    s.put("hello/main.cpp", "import std;\nstd::string greet();\nint main() {\n\tstd::println(\"{}\", greet());\n}\n");
    s
}

fn run(s: &Space, program: &str) -> String {
    let out = Command::new(s.root.join(".robin/out").join(program)).output().unwrap();
    assert!(out.status.success(), "{program}: {}", stderr(&out));
    String::from_utf8(out.stdout).unwrap()
}

fn links(s: &Space, args: &[&str]) -> Vec<String> {
    s.build(args).list().into_iter().filter(|r| r.starts_with("link ")).collect()
}

#[test]
fn hello_with_import_std_runs() {
    if small_std() {
        return;
    }
    let s = hello();
    let list = s.build(&["debug:hello"]).list();
    assert!(list.contains(&"link hello".into()) && list.contains(&"archive text".into()), "{list:?}");
    assert_eq!(run(&s, "debug/hello"), "hello 5 true\n");
    let again = s.build(&["debug:hello"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
    s.build(&["release"]);
    assert_eq!(run(&s, "release/hello"), "hello 5 true\n");
}

/// `one` is found only if `two`, which needs it, comes first.
fn chain(two: &str) -> Space {
    let s = Space::small();
    s.put("one/robin.toml", "[library.one]\nsources = [\"one.cpp\"]\npublic.include_dirs = [\"include\"]\n");
    s.put("one/include/one.h", "int one();\n");
    s.put("one/one.cpp", "#include \"one.h\"\nint one() { return 1; }\n");
    s.put("two/robin.toml", &format!("[library.two]\nsources = [\"two.cpp\"]\n{two} = [\"one\"]\n"));
    s.put("two/two.cpp", "int one();\nint two() { return one() + 1; }\n");
    s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\nprivate_deps = [\"two\"]\n");
    s.put("prog/main.cpp", "int two();\nint main() { return two() - 2; }\n");
    s
}

#[test]
fn archives_go_dependents_first() {
    for kind in ["deps", "private_deps", "link_deps"] {
        let s = chain(kind);
        s.build(&["debug:prog"]);
        run(&s, "debug/prog");
    }
}

#[test]
fn link_deps_do_not_give_headers() {
    let s = chain("link_deps");
    s.put("two/two.cpp", "#include \"one.h\"\nint two() { return one() + 1; }\n");
    let out = s.try_build(&["debug:prog"]);
    assert!(!out.status.success() && stderr(&out).contains("one.h"), "{}", stderr(&out));
}

#[test]
fn compile_deps_are_not_linked() {
    let s = chain("compile_deps");
    let out = s.try_build(&["debug:prog"]);
    assert!(!out.status.success() && stderr(&out).contains("one()"), "{}", stderr(&out));
}

#[test]
fn only_a_changed_object_relinks() {
    let s = chain("deps");
    s.build(&["release:prog"]);
    s.edit("one/one.cpp", "return 1;", "return 1; /* one */");
    assert_eq!(s.build(&["release:prog"]).list(), ["compile one/one.cpp"]);
    s.edit("one/one.cpp", "return 1;", "return 3;");
    assert_eq!(s.build(&["release:prog"]).list(), ["archive one", "compile one/one.cpp", "link prog"]);
    assert_eq!(Command::new(s.root.join(".robin/out/release/prog")).status().unwrap().code(), Some(2));
}

#[test]
fn second_checkout_links_nothing() {
    if small_std() {
        return;
    }
    let first = hello();
    let mut second = hello();
    second.cache = first.cache.clone();
    assert!(!first.build(&["debug"]).list().is_empty());
    assert_eq!(second.build(&["debug"]).list(), Vec::<String>::new());
    assert_eq!(first.outputs(), second.outputs());
    assert_eq!(run(&second, "debug/hello"), "hello 5 true\n");
}

#[test]
fn long_link_line_uses_a_response_file() {
    let s = chain("deps");
    let folders: Vec<String> = (0..400).map(|i| format!("\"-L{}{i}\"", "folder with a space/".repeat(5))).collect();
    s.edit("prog/robin.toml", "private_deps", &format!("link_flags = [{}]\nprivate_deps", folders.join(", ")));
    s.build(&["debug:prog"]);
    run(&s, "debug/prog");
}

#[test]
fn a_file_the_linker_finds_counts() {
    let s = chain("deps");
    // A library that no manifest lists, found through its folder.
    let make = |value: &str| {
        s.put("extra.c", &format!("int extra(void) {{ return {value}; }}\n"));
        let at = |name: &str| s.root.join(name);
        let ok = |c: &mut Command| assert!(c.status().unwrap().success());
        ok(Command::new(common::program(&common::compiler()))
            .args(["-x", "c", "-c"])
            .arg(at("extra.c"))
            .arg("-o")
            .arg(at("extra.o")));
        ok(Command::new(common::program(&common::archiver()))
            .arg("qcsD")
            .arg(at(&format!("lib{value}.a")))
            .arg(at("extra.o")));
        std::fs::create_dir_all(at("found")).unwrap();
        std::fs::rename(at(&format!("lib{value}.a")), at("found/libextra.a")).unwrap();
    };
    make("0");
    s.edit("two/robin.toml", "deps", "system_libs = [\"extra\"]\nlink_flags = [\"-Lfound\"]\ndeps");
    s.put("two/two.cpp", "extern \"C\" int extra();\nint one();\nint two() { return one() + 1 + extra(); }\n");
    assert_eq!(links(&s, &["debug:prog"]), ["link prog"]);
    run(&s, "debug/prog");
    assert_eq!(links(&s, &["debug:prog"]), Vec::<String>::new());
    make("5");
    assert_eq!(links(&s, &["debug:prog"]), ["link prog"]);
    assert_eq!(Command::new(s.root.join(".robin/out/debug/prog")).status().unwrap().code(), Some(5));
}

/// `lib<name>.a` in `folder`, whose `extra` returns `value`.
fn outside(s: &Space, folder: &str, value: u32) {
    let at = |name: &str| s.root.join(name);
    s.put("extra.c", &format!("int extra(void) {{ return {value}; }}\n"));
    std::fs::create_dir_all(at(folder)).unwrap();
    let ok = |c: &mut Command| assert!(c.status().unwrap().success());
    let compiler = common::program(&common::compiler());
    ok(Command::new(compiler).args(["-x", "c", "-c"]).arg(at("extra.c")).arg("-o").arg(at("extra.o")));
    let archive = at(folder).join("libextra.a");
    ok(Command::new(common::program(&common::archiver())).arg("qcsD").arg(archive).arg(at("extra.o")));
}

#[test]
fn a_library_that_comes_to_be_found_first_counts() {
    let all = [
        "\"-Lone\", \"-Ltwo_\"",
        "\"-L\", \"one\", \"-L\", \"two_\"",
        "\"-Wl,-Lone,-Ltwo_\"",
        "\"--library-directory=one\", \"-Ltwo_\"",
        "\"-Xlinker\", \"-Lone\", \"-Xlinker\", \"-Ltwo_\", \"-Wl,-lextra\"",
        "\"-Wl,--library-path=one,--library-path=two_\"",
    ];
    // Apple's linker does not have the last spelling.
    let count = if cfg!(target_os = "macos") { all.len() - 1 } else { all.len() };
    for flags in &all[..count] {
        let s = chain("deps");
        outside(&s, "two_", 4);
        let settings = format!("system_libs = [\"extra\"]\nlink_flags = [{flags}]\ndeps");
        s.edit("two/robin.toml", "deps", &settings);
        s.put("two/two.cpp", "extern \"C\" int extra();\nint one();\nint two() { return one() + 1 + extra(); }\n");
        let code = || Command::new(s.root.join(".robin/out/debug/prog")).status().unwrap().code();
        s.build(&["debug:prog"]);
        assert_eq!(code(), Some(4));
        assert_eq!(links(&s, &["debug:prog"]), Vec::<String>::new());
        outside(&s, "one", 7);
        // Not the file it had, whose time may be too recent.
        assert_eq!(links(&s, &["debug:prog"]), ["link prog"], "{flags}");
        assert_eq!(code(), Some(7));
    }
}

#[test]
fn nothing_can_depend_on_an_executable() {
    let s = hello();
    s.edit("app/robin.toml", "deps = [\"text\"]", "deps = [\"text\", \"hello\"]");
    let out = s.try_build(&["debug"]);
    assert!(out.status.code() == Some(2) && stderr(&out).contains("`hello`"), "{}", stderr(&out));
}

/// `parts` has an object that nothing calls, which adds to a count before `main` starts.
fn registered(program: &str) -> Space {
    let s = Space::small();
    s.put("parts/robin.toml", "[library.parts]\nsources = [\"*.cpp\"]\n");
    s.put("parts/count.cpp", "int count = 0;\n");
    s.put("parts/part.cpp", "extern int count;\nstatic int added = ++count;\n");
    s.put("prog/robin.toml", &format!("[executable.prog]\nsources = [\"main.cpp\"]\n{program}"));
    s.put("prog/main.cpp", "#include <cstdio>\nextern int count;\nint main() { std::printf(\"%d\", count); }\n");
    s
}

#[test]
fn link_whole_keeps_every_object() {
    let s = registered("deps = [\"parts\"]\n");
    s.build(&["debug:prog"]);
    assert_eq!(run(&s, "debug/prog"), "0");
    s.edit("prog/robin.toml", "deps", "link_whole");
    assert_eq!(links(&s, &["debug:prog"]), ["link prog"]);
    assert_eq!(run(&s, "debug/prog"), "1");
}

#[test]
fn link_whole_of_a_library_keeps_every_object_of_its_variant() {
    let s = registered("link_whole = [\"parts\"]\ndeps = [\"parts_fast\"]\n");
    s.put("fast/robin.toml", "[library.parts_fast]\nvariant_of = \"parts\"\nflags = [\"-O2\"]\n");
    // A program that lists both itself is refused, so one comes through another library.
    s.put("between/robin.toml", "[library.between]\nlink_deps = [\"parts_fast\"]\n");
    s.edit("prog/robin.toml", "\"parts_fast\"", "\"between\"");
    s.build(&["debug:prog"]);
    assert_eq!(run(&s, "debug/prog"), "1");
}

#[test]
fn only_a_program_can_link_a_library_whole() {
    let s = registered("deps = [\"parts\"]\n");
    s.put("other/robin.toml", "[library.other]\nlink_whole = [\"parts\"]\n");
    let out = s.try_build(&["debug:prog"]);
    assert!(stderr(&out).contains("library `other`: `link_whole` is for executables"), "{}", stderr(&out));
}

/// Linker scripts are named in flags, which nothing else reads.
#[cfg(target_os = "linux")]
#[test]
fn a_linker_script_counts() {
    let s = chain("deps");
    s.put("prog/value.x", "value_from_script = 3;\n");
    // After -T, GNU's linker does without its own script, and this one says nothing of where code goes.
    let script = if common::gcc() { "-Wl,prog/value.x" } else { "-Wl,-T,prog/value.x" };
    s.edit("prog/robin.toml", "private_deps", &format!("link_flags = [\"{script}\", \"-no-pie\"]\nprivate_deps"));
    let main = "extern char value_from_script;\nint main() { return (int)(long)&value_from_script; }\n";
    s.put("prog/main.cpp", main);
    s.edit("robin.toml", "\"-Wall\"", "\"-Wall\", \"-fno-pie\"");
    let code = || Command::new(s.root.join(".robin/out/debug/prog")).status().unwrap().code();
    s.build(&["debug:prog"]);
    assert_eq!(code(), Some(3));
    s.edit("prog/value.x", "3", "4");
    assert_eq!(links(&s, &["debug:prog"]), ["link prog"]);
    assert_eq!(code(), Some(4));
}

#[test]
fn a_file_that_the_link_writes_is_no_input() {
    let map = if cfg!(target_os = "macos") { "-Wl,-map,prog.map" } else { "-Wl,-Map=prog.map" };
    for flags in [format!("\"{map}\""), format!("\"{}\"", map.replace('=', ","))] {
        let s = chain("deps");
        s.edit("two/robin.toml", "deps", &format!("link_flags = [{flags}]\ndeps"));
        s.build(&["debug:prog"]);
        assert!(s.root.join("prog.map").is_file());
        assert_eq!(links(&s, &["debug:prog"]), Vec::<String>::new());
        s.edit("two/two.cpp", "+ 1", "+ 2");
        assert_eq!(links(&s, &["debug:prog"]), ["link prog"]);
    }
}
