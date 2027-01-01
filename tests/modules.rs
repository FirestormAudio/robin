mod common;
use common::{Space, program, stderr};
use std::fs;
use std::time::{Duration, SystemTime};

#[test]
fn builds_the_fixture() {
    let s = Space::small();
    s.build(&["debug", "release"]);
    let outputs = s.outputs();
    let names: Vec<&str> = outputs.keys().map(|k| k.as_str()).collect();
    assert_eq!(names, ["debug/libapp.a", "debug/libtext.a", "release/libapp.a", "release/libtext.a"]);
    let list = |lib: &str| {
        let out = std::process::Command::new(program(&common::archiver()))
            .arg("t")
            .arg(s.root.join(".robin/out").join(lib))
            .output();
        String::from_utf8(out.unwrap().stdout).unwrap().lines().map(String::from).collect::<Vec<_>>()
    };
    let text = ["text__src__length.cpp.o", "text__src__text.cppm.o", "text__src__words.cppm.o"];
    assert_eq!(list("debug/libtext.a"), text);
    assert_eq!(list("debug/libapp.a"), ["app__app.cpp.o", "app__other.cpp.o"]);
}

#[test]
fn second_build_runs_nothing() {
    let s = Space::small();
    let first = s.build(&["debug"]);
    // Text's two interfaces and `std` again without RTTI, for app.
    let expected = [
        "archive app",
        "archive text",
        "bmi text/src/text.cppm",
        "bmi text/src/words.cppm",
        "compile app/app.cpp",
        "compile app/other.cpp",
        "compile text/src/length.cpp",
        "compile text/src/text.cppm",
        "compile text/src/words.cppm",
    ];
    let mut list = first.list();
    let std = list.iter().position(|r| r.starts_with("bmi ") && r.contains("std")).expect("std is built");
    list.remove(std);
    assert_eq!(list, expected);
    let second = s.build(&["debug"]);
    assert_eq!((second.list(), second.scans), (vec![], 0));
    // The cache is enough: a fresh checkout state runs nothing either.
    let before = s.outputs();
    fs::remove_dir_all(s.root.join(".robin")).unwrap();
    let third = s.build(&["debug"]);
    assert_eq!((third.list(), third.scans), (vec![], 0));
    assert_eq!(s.outputs(), before);
}

#[test]
fn touching_everything_runs_nothing() {
    let s = Space::small();
    s.build(&["debug"]);
    let archive = s.root.join(".robin/out/debug/libapp.a");
    let built = fs::metadata(&archive).unwrap().modified().unwrap();
    for file in common::files(&s.root).iter().filter(|f| !f.starts_with(s.root.join(".robin"))) {
        let file = fs::File::options().write(true).open(file).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(5)).unwrap();
    }
    let again = s.build(&["debug"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
    assert_eq!(fs::metadata(&archive).unwrap().modified().unwrap(), built);
}

#[test]
fn editing_an_implementation_unit_runs_one_compile_and_one_archive() {
    let s = Space::small();
    s.build(&["debug"]);
    s.edit("text/src/length.cpp", "int n = 0;", "int n = 0;\n");
    assert_eq!(s.build(&["debug"]).list(), ["archive text", "compile text/src/length.cpp"]);
}

#[test]
fn editing_an_interface_rebuilds_its_importers_only() {
    let s = Space::small();
    s.build(&["debug"]);
    s.edit("text/src/text.cppm", "export int length", "export int width();\nexport int length");
    let expected = [
        "archive app",
        "archive text",
        "bmi text/src/text.cppm",
        "compile app/app.cpp",
        "compile text/src/length.cpp",
        "compile text/src/text.cppm",
    ];
    assert_eq!(s.build(&["debug"]).list(), expected);
}

#[test]
fn a_header_edit_reaches_every_context() {
    let s = Space::small();
    s.build(&["debug"]);
    s.edit("text/include/shout.h", "SHOUT 1", "SHOUT 0");
    let list = s.build(&["debug"]).list();
    assert!(
        list.contains(&"bmi text/src/words.cppm".into()) && list.contains(&"compile app/app.cpp".into()),
        "{list:?}"
    );
    assert!(!list.contains(&"compile app/other.cpp".into()), "{list:?}");
}

#[test]
fn command_outputs_feed_a_scan() {
    let s = Space::small();
    let rules = "\n[tool.python]\nfind = [\"python3\", \"python\"]\n\n[command.numbers]\nrun = [\"{python}\", \"gen.py\", \"numbers.txt\", \"{out}\"]\ninputs = [\"gen.py\", \"numbers.txt\"]\noutputs = [\"numbers.h\", \"numbers.cppm\"]\n";
    s.put("robin.toml", &(s.read("robin.toml") + rules));
    s.put("numbers.txt", "7");
    s.put(
        "gen.py",
        "import sys\nn = open(sys.argv[1]).read()\nopen(sys.argv[2] + '/numbers.h', 'w').write(f'#define N {n}\\n')\nopen(sys.argv[2] + '/numbers.cppm', 'w').write('export module numbers;\\n')\n",
    );
    s.edit(
        "app/robin.toml",
        "\"other.cpp\"]",
        "\"other.cpp\", \"{numbers}/numbers.cppm\"]\ninclude_dirs = [\"{numbers}\"]",
    );
    s.edit(
        "app/other.cpp",
        "int other() {\n\treturn 1;",
        "import numbers;\n#include \"numbers.h\"\nint other() {\n\treturn N;",
    );
    let first = s.build(&["debug"]).list();
    assert!(first.contains(&"command numbers".into()) && first.contains(&"compile app/other.cpp".into()), "{first:?}");
    assert_eq!(s.build(&["debug"]).list(), [""; 0]);
    s.put("numbers.txt", "8");
    let second = s.build(&["debug"]).list();
    assert!(
        second.contains(&"command numbers".into()) && second.contains(&"compile app/other.cpp".into()),
        "{second:?}"
    );
    assert!(!second.iter().any(|r| r.contains("text/src")), "{second:?}");
    s.put("numbers.txt", "7");
    assert_eq!(s.build(&["debug"]).list(), [""; 0], "both versions are cached");
}

#[test]
fn a_commands_depfile_adds_inputs() {
    let s = Space::small();
    let rules = "\n[tool.python]\nfind = [\"python3\", \"python\"]\n\n[command.gen]\nrun = [\"{python}\", \"gen.py\", \"{out}\"]\ninputs = [\"gen.py\"]\noutputs = [\"gen.h\"]\ndepfile = \"gen.d\"\n";
    s.put("robin.toml", &(s.read("robin.toml") + rules));
    s.put("extra.txt", "1");
    s.put(
        "gen.py",
        "import sys\no = sys.argv[1]\nopen(o + '/gen.h', 'w').write('#define N ' + open('extra.txt').read() + '\\n')\nopen(o + '/gen.d', 'w').write('x: extra.txt\\n')\n",
    );
    s.edit("app/robin.toml", "deps =", "include_dirs = [\"{gen}\"]\ndeps =");
    s.edit("app/other.cpp", "int other() {\n\treturn 1;", "#include \"gen.h\"\nint other() {\n\treturn N;");
    s.build(&["debug"]);
    assert_eq!(s.build(&["debug"]).list(), [""; 0]);
    s.put("extra.txt", "2");
    let list = s.build(&["debug"]).list();
    // The folder is named by its contents, so everything that searches it is compiled again.
    assert_eq!(list, ["archive app", "command gen", "compile app/app.cpp", "compile app/other.cpp"]);
}

#[test]
fn compile_error_prints_command_and_message_and_exits_1() {
    let s = Space::small();
    s.put("app/other.cpp", "int other() {\n\treturn nonsense;\n}\n");
    let out = s.try_build(&["debug"]);
    let text = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("nonsense") && text.contains("app/other.cpp") && text.contains(&common::shown_compiler()),
        "{text}"
    );
    assert!(!text.contains("text/src"), "only the failure is shown: {text}");
}

#[test]
fn mistakes_in_the_request_exit_2() {
    let s = Space::small();
    for (args, wanted) in [
        (vec!["nope"], "nope"),
        (vec!["debug:nope"], "nope"),
        (vec!["debug", "--option", "greeting=hi"], "hi"),
        (vec!["debug", "--option", "greeting"], "name=value"),
        (vec![], "BUILD"),
    ] {
        let out = s.try_build(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(stderr(&out).contains(wanted), "{}", stderr(&out));
    }
}

#[test]
fn option_override_is_not_remembered() {
    let s = Space::small();
    let first = s.build(&["debug"]);
    let hello = s.outputs();
    let other = s.build(&["debug", "--option", "greeting=goodbye"]);
    assert_eq!(other.list(), ["archive app", "compile app/app.cpp", "compile app/other.cpp"]);
    assert_ne!(s.outputs()["debug/libapp.a"], hello["debug/libapp.a"]);
    let back = s.build(&["debug"]);
    assert_eq!((back.list(), back.units), (vec![], first.units));
    assert_eq!(s.outputs(), hello);
}

#[test]
fn a_target_builds_only_what_it_needs() {
    let s = Space::small();
    let list = s.build(&["debug:text"]).list();
    assert!(!list.iter().any(|r| r.contains("app")), "{list:?}");
    assert_eq!(s.outputs().keys().collect::<Vec<_>>(), ["debug/libtext.a"]);
}

#[test]
fn a_cxx_flag_on_c_says_where_it_belongs() {
    let s = Space::small();
    s.put("app/x.c", "int x;\n");
    s.edit("app/robin.toml", "\"other.cpp\"", "\"other.cpp\", \"x.c\"");
    let said = stderr(&s.try_build(&["debug"]));
    assert!(said.contains("app/x.c") && said.contains("-std=c++23") && said.contains("cxx_flags"), "{said}");
}

#[test]
fn headers_beside_sources_are_not_compiled() {
    let s = Space::small();
    s.put("text/src/deep/helper.hpp", "#pragma once\n");
    s.edit("text/robin.toml", "src/*", "src/**");
    s.build(&["debug:text"]);
    let units = |r: common::Report| r.units;
    assert_eq!(units(s.build(&["debug:text"])), 3);
}

#[test]
fn a_command_gets_the_flags_every_compile_starts_with() {
    let s = Space::small();
    let rules = "\n[tool.python]\nfind = [\"python3\", \"python\"]\n\n[command.gen]\nrun = [\"{python}\", \"gen.py\", \"{out}\", \"{flags}\"]\ninputs = [\"gen.py\"]\noutputs = [\"flags.h\"]\n";
    s.put("robin.toml", &(s.read("robin.toml") + rules));
    s.put("gen.py", "import sys\nopen(sys.argv[1] + '/flags.h', 'w').write('// ' + ' '.join(sys.argv[2:]))\n");
    s.edit("app/robin.toml", "deps =", "include_dirs = [\"{gen}\"]\ndeps =");
    s.edit("app/other.cpp", "int other", "#include \"flags.h\"\nint other");
    s.build(&["debug"]);
    let made = common::files(&s.root.join(".robin/gen"));
    let text = fs::read_to_string(&made[0]).unwrap();
    let own = if common::gcc() { "-ffile-prefix-map=" } else { "-resource-dir" };
    assert!(text.contains(own) && text.contains("-std=c++23"), "{text}");
}

/// On a system that ignores case, both names open the file, so only the folder's listing tells.
#[test]
fn case_only_rename_is_seen() {
    let s = Space::small();
    s.build(&["debug:text"]);
    fs::rename(s.root.join("text/src/length.cpp"), s.root.join("text/src/Length.cpp")).unwrap();
    assert_eq!(s.build(&["debug:text"]).list(), ["archive text", "compile text/src/Length.cpp"]);
}

#[test]
fn backslash_and_slash_give_one_key() {
    let s = Space::small();
    s.build(&["debug"]);
    s.edit("text/robin.toml", "\"src/*\"", "'.\\src\\*'");
    s.edit("text/robin.toml", "[\"include\"]", "['.\\include\\']");
    let again = s.build(&["debug"]);
    assert_eq!((again.list(), again.scans), (vec![], 0));
}

/// The fixture with one more library, `extra`, of one source.
fn with_extra(manifest: &str, source: &str, text: &str) -> Space {
    let s = Space::small();
    s.put("extra/robin.toml", &format!("[library.extra]\n{manifest}"));
    s.put(&format!("extra/{source}"), text);
    s
}

#[test]
fn a_file_a_flag_names_is_an_input() {
    let (flag, file, before, after) = if common::gcc() {
        ("-specs", "extra/my.specs", "*cc1plus:\n+ -DX=1\n", "*cc1plus:\n+ -DX=2\n")
    } else {
        ("-fprofile-sample-use", "extra/profile.txt", "f:100:0\n 0: 100\n", "f:200:0\n 0: 200\n")
    };
    let manifest = format!("sources = [\"a.cpp\"]\nflags = [\"{flag}={file}\"]\n");
    let s = with_extra(&manifest, "a.cpp", "int a;\n");
    s.put(file, before);
    s.build(&["debug:extra"]);
    assert_eq!(s.build(&["debug:extra"]).list(), [""; 0]);
    // The compiler does not say that it read this.
    s.put(file, after);
    assert_eq!(s.build(&["debug:extra"]).list(), ["compile extra/a.cpp"]);
}

#[test]
fn an_included_file_does_not_reach_the_modules_that_are_imported() {
    let manifest = "sources = [\"a.cpp\"]\nflags = [\"-include\", \"extra/first.h\"]\ndeps = [\"text\"]\n";
    let s = with_extra(manifest, "a.cpp", "import text;\nint a = first();\n");
    s.put("extra/first.h", "inline int first() { return 1; }\n");
    let list = s.build(&["debug:extra"]).list();
    // The modules are those of `text` itself.
    assert!(list.contains(&"compile extra/a.cpp".into()) && !list.iter().any(|a| a.starts_with("bmi ")), "{list:?}");
}

#[test]
fn every_way_to_include_a_file_stays_with_the_source() {
    for flags in ["\"-includeextra/first.h\"", "\"--include=extra/first.h\"", "\"--include\", \"extra/first.h\""] {
        let manifest = format!("sources = [\"a.cpp\"]\nflags = [{flags}]\ndeps = [\"text\"]\n");
        let s = with_extra(&manifest, "a.cpp", "import text;\nint a = first();\n");
        s.put("extra/first.h", "inline int first() { return 1; }\n");
        let list = s.build(&["debug:extra"]).list();
        assert!(!list.iter().any(|a| a.starts_with("bmi ")), "{flags}: {list:?}");
    }
}

#[test]
fn a_fetched_header_can_ask_for_a_file_by_a_macro() {
    let s = with_extra(
        "sources = [\"a.cpp\"]\ninclude_dirs = [\"{gen}\", \".\"]\n",
        "a.cpp",
        "#include \"gen.h\"\n#if HAS\n#include \"config.h\"\n#endif\nint a = VALUE;\n",
    );
    let python = "\n[tool.python]\nfind = [\"python3\", \"python\"]\n\n[command.gen]\nrun = [\"{python}\", \"gen.py\", \"{out}\"]\noutputs = [\"gen.h\"]\n";
    s.put("robin.toml", &(s.read("robin.toml") + python));
    let header =
        "#define CONFIG <config.h>\\n#if __has_include(CONFIG)\\n#define HAS 1\\n#else\\n#define VALUE 1\\n#endif\\n";
    s.put("gen.py", &format!("import sys\nopen(sys.argv[1] + '/gen.h', 'w').write('{header}')\n"));
    s.build(&["debug:extra"]);
    s.put("extra/config.h", "#define VALUE 2\n");
    assert!(s.build(&["debug:extra"]).list().contains(&"compile extra/a.cpp".into()));
}

/// Without a word, the target would not be optimised at all.
#[test]
fn a_profile_that_lacks_the_chosen_optimisation_is_an_error() {
    let s = with_extra("sources = [\"a.cpp\"]\noptimize = \"size\"\n", "a.cpp", "int a;\n");
    let out = s.try_build(&["debug:extra"]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert!(said.contains("extra") && said.contains("profile `dev`") && said.contains("`size`"), "{said}");
    // It may say that this is meant, and one that optimises nothing has nothing to say.
    s.edit("robin.toml", "speed = [\"-Og\"]", "speed = [\"-Og\"]\nsize = []");
    s.build(&["debug:extra"]);
    s.edit("robin.toml", "speed = [\"-Og\"]\nsize = []", "");
    s.build(&["debug:extra"]);
}

#[test]
fn a_module_keeps_its_included_file_for_every_importer() {
    let s = with_extra(
        "sources = [\"m.cppm\"]\nflags = [\"-include\", \"extra/size.h\"]\n",
        "m.cppm",
        "export module m;\nexport constexpr int size = SIZE;\n",
    );
    s.put("extra/size.h", "#define SIZE 3\n");
    s.put("user/robin.toml", "[library.user]\nsources = [\"u.cpp\"]\nflags = [\"-O1\"]\ndeps = [\"extra\"]\n");
    s.put("user/u.cpp", "import m;\nstatic_assert(size == 3);\n");
    assert!(s.build(&["debug:user"]).list().contains(&"bmi extra/m.cppm".into()));
}

#[test]
fn flags_that_hide_other_flags_are_refused() {
    for flag in ["@flags.txt", "--config=flags.cfg"] {
        let s = with_extra(&format!("sources = [\"a.cpp\"]\nflags = [{flag:?}]\n"), "a.cpp", "int a;\n");
        s.put("flags.txt", "");
        s.put("flags.cfg", "");
        let out = s.try_build(&["debug:extra"]);
        let said = stderr(&out);
        assert!(!out.status.success() && said.contains(flag) && said.contains("extra"), "{said}");
    }
}

#[test]
fn a_folder_called_target_is_searched_unless_it_is_cargos() {
    let s = with_extra("sources = [\"target/*.cpp\", \".gen/b.cpp\"]\n", "target/a.cpp", "int a;\n");
    s.put("extra/.gen/b.cpp", "int b;\n");
    s.put("target/debug/robin.toml", "this is not TOML");
    s.put("target/CACHEDIR.TAG", "");
    let list = s.build(&["debug:extra"]).list();
    assert_eq!(list, ["archive extra", "compile extra/.gen/b.cpp", "compile extra/target/a.cpp"]);
}

#[test]
fn warnings_are_shown_by_every_build() {
    let s = with_extra(
        "sources = [\"a.cpp\"]\nflags = [\"-Wno-error\"]\n",
        "a.cpp",
        "static int unused_one() { return 1; }\n",
    );
    for turn in ["cold", "nothing to do", "from the cache"] {
        if turn == "from the cache" {
            fs::remove_dir_all(s.root.join(".robin")).unwrap();
        }
        let said = stderr(&s.try_build(&["debug:extra"]));
        assert_eq!(said.matches("compile extra/a.cpp:").count(), 1, "{turn}: {said}");
        assert!(said.contains("unused_one"), "{turn}: {said}");
    }
}

/// Whatever makes a stored scan wrong, a build must get over it.
#[test]
fn a_scan_that_missed_a_file_is_made_again() {
    let s = with_extra("sources = [\"a.cpp\"]\n", "a.cpp", "#include \"h.h\"\nint a = H;\n");
    s.put("extra/h.h", "#define H 1\n");
    s.build(&["debug:extra"]);
    let cache = robin::cache::Cache::open(&s.cache).unwrap();
    let mut spoiled = 0;
    for file in fs::read_dir(s.cache.join("v1/scans")).unwrap() {
        let path = file.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        let mut records: serde_json::Value = serde_json::from_str(text.split_once('\n').unwrap().1).unwrap();
        for record in records.as_array_mut().unwrap() {
            let deps = record["scan"]["deps"].as_array_mut().unwrap();
            let before = deps.len();
            deps.retain(|d| d[0] != "extra/h.h");
            spoiled += before - deps.len();
        }
        let key = serde_json::from_value(path.file_name().unwrap().to_str().unwrap().into()).unwrap();
        cache.put(robin::cache::Kind::Scans, key, &records).unwrap();
    }
    assert_eq!(spoiled, 1);
    s.put("extra/h.h", "#define H 2\n");
    s.build(&["debug:extra"]);
    let clean = with_extra("sources = [\"a.cpp\"]\n", "a.cpp", "#include \"h.h\"\nint a = H;\n");
    clean.put("extra/h.h", "#define H 2\n");
    clean.build(&["debug:extra"]);
    assert_eq!(s.outputs(), clean.outputs());
}

/// As with Homebrew's LLVM on a Mac.
#[cfg(target_os = "linux")]
#[test]
fn std_is_found_where_clang_does_not_look() {
    use std::os::unix::fs::PermissionsExt;
    if common::only_clang("libc++ and where Clang looks for it") {
        return;
    }
    let s = Space::small();
    let tools = s.dir.path().join("llvm");
    fs::create_dir_all(tools.join("bin")).unwrap();
    for tool in ["clang++", "clang-scan-deps", "llvm-ar"] {
        let path = tools.join("bin").join(tool);
        let lost = "case \"$*\" in *-print-file-name=*) echo libc++.modules.json; exit;; *-print-library*) echo '<NOT PRESENT>'; exit;; esac";
        fs::write(&path, format!("#!/bin/sh\n{lost}\nexec {} \"$@\"\n", program(tool).display())).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    common::copy(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/small-std"),
        &tools.join("lib/c++"),
    );
    fs::rename(tools.join("lib/c++/modules.json"), tools.join("lib/c++/libc++.modules.json")).unwrap();
    s.edit("robin.toml", "\"-std=c++23\"", "\"-std=c++23\", \"-stdlib=libc++\"");
    s.put("alone/robin.toml", "[library.alone]\nsources = [\"a.cpp\"]\n");
    s.put("alone/a.cpp", "int a;\n");
    let out = s.command(&["debug:alone"]).env("ROBIN_TEST_LLVM", &tools).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn a_missing_include_folder_is_an_error() {
    let build = |setting: &str, target: &str| {
        let s = Space::small();
        s.put("a/robin.toml", &format!("[library.a]\nsources = [\"a.cpp\"]\n{setting}\n"));
        s.put("a/a.cpp", "int a;\n");
        s.put("a/inc/a.h", "");
        s.try_build(&[target])
    };
    for setting in [
        "include_dirs = [\"inc\", \"icn\"]",
        "public.system_include_dirs = [\"icn\"]",
        "when.debug.include_dirs = [\"icn\"]",
    ] {
        let said = stderr(&build(setting, "debug:a"));
        assert!(said.contains("a/robin.toml: library `a`: there is no folder `a/icn`"), "{said}");
    }
    // It may be there on another system, or for whoever wants that library.
    for (setting, target) in [
        ("when.release.system_include_dirs = [\"/nowhere/include\"]", "debug:a"),
        ("system_include_dirs = [\"/nowhere/include\"]", "debug:app"),
        ("include_dirs = [\"inc\"]", "debug:a"),
    ] {
        let out = build(setting, target);
        assert!(out.status.success(), "{}", stderr(&out));
    }
}

/// Ubuntu's libstdc++ names its sources so.
#[test]
fn std_manifest_can_have_absolute_paths() {
    let s = Space::small();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/small-std");
    let source = |name: &str| fixture.join(name).display().to_string().replace('\\', "/");
    let module = |name: &str| format!("{{\"logical-name\": \"{name}\", \"source-path\": \"{}.cppm\"}}", source(name));
    s.put("far/modules.json", &format!("{{\"modules\": [{}, {}]}}", module("std"), module("std.compat")));
    let toml = s.read("robin.toml");
    let manifest = toml.lines().find(|l| l.starts_with("manifest")).unwrap();
    s.edit("robin.toml", manifest, "manifest = \"far/modules.json\"");
    let list = s.build(&["debug"]).list();
    assert!(list.iter().any(|ran| ran.ends_with(&source("std.cppm"))), "{list:?}");
}

#[test]
fn a_dependencys_new_file_counts_for_a_macro() {
    let s = with_extra(
        "sources = [\"a.cpp\"]\ninclude_dirs = [\"{dep}\"]\n",
        "a.cpp",
        "#include \"dep.h\"\n#if __has_include(CONFIG)\n#include CONFIG\n#endif\nint a = VALUE;\n",
    );
    let git = |args: &[&str]| {
        let mut command = std::process::Command::new("git");
        command.args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-C"]).arg(s.root.join("dep"));
        let out = command.args(args).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let text = s.read("robin.toml");
    let pin = |commit: &str| {
        s.put("deps/dep.toml", "");
        s.put(
            "robin.toml",
            &format!("{text}\n[fetch.dep]\ngit = \"dep\"\ncommit = \"{commit}\"\nmanifest = \"deps/dep.toml\"\n"),
        );
    };
    let header = "#define CONFIG <config.h>\n#if !__has_include(CONFIG)\n#define VALUE 1\n#endif\n";
    s.put("dep/dep.h", header);
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    pin(&git(&["rev-parse", "HEAD"]));
    s.build(&["debug:extra"]);
    s.put("dep/config.h", "#define VALUE 2\n");
    git(&["add", "."]);
    git(&["commit", "-qm", "two"]);
    pin(&git(&["rev-parse", "HEAD"]));
    assert!(s.build(&["debug:extra"]).list().contains(&"compile extra/a.cpp".into()));
}

#[test]
fn include_directory_keeps_its_value() {
    let s = with_extra(
        "sources = [\"a.cpp\"]\nflags = [\"--include-directory\", \"extra/hd\"]\n",
        "a.cpp",
        "#include <hd.h>\n",
    );
    s.put("extra/hd/hd.h", "int hd;\n");
    s.build(&["debug:extra"]);
}

#[test]
fn a_profile_that_optimises_says_what_targets_get_by_default() {
    let s = Space::small();
    s.edit("robin.toml", "speed = [\"-Og\"]", "size = [\"-Oz\"]");
    let out = s.try_build(&["debug"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("profile `dev`") && stderr(&out).contains("`speed`"), "{}", stderr(&out));
}

/// So many that the flags which name them do not fit on a command line of Windows. Here, the tools say if one is longer.
#[test]
fn a_source_can_import_very_many_modules() {
    const COUNT: usize = 130;
    let s = with_extra("sources = [\"*.cppm\", \"use.cpp\"]\n", "use.cpp", "");
    let name = |i: usize| format!("m{i}_{}", "long".repeat(40));
    for i in 0..COUNT {
        s.put(&format!("extra/m{i}.cppm"), &format!("export module {};\nexport constexpr int v{i} = 1;\n", name(i)));
    }
    let imports: String = (0..COUNT).map(|i| format!("export import {};\n", name(i))).collect();
    s.put("extra/all.cppm", &format!("export module all;\n{imports}"));
    let sum: String = (0..COUNT).map(|i| format!(" + v{i}")).collect();
    s.put("extra/use.cpp", &format!("import all;\nstatic_assert(0{sum} == {COUNT});\n"));
    let mut command = s.command(&["debug:extra"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let tools = s.dir.path().join("llvm/bin");
        fs::create_dir_all(&tools).unwrap();
        for tool in common::programs() {
            let path = tools.join(&tool);
            let limit = "all=\"$*\"\nif [ ${#all} -gt 32767 ]; then echo too long >&2; exit 1; fi";
            fs::write(&path, format!("#!/bin/sh\n{limit}\nexec {} \"$@\"\n", program(&tool).display())).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        // Homebrew's clang does not find its own C++ library's modules, so Robin looks for them beside `bin`.
        let library = tools.parent().unwrap().join("lib/c++");
        fs::create_dir_all(library.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(program("clang++").parent().unwrap().join("../lib/c++"), library).unwrap();
        command.env(common::root_variable(), tools.parent().unwrap());
    }
    let out = command.output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn import_problems_come_together() {
    let s = Space::small();
    for name in ["a", "b"] {
        s.put(
            &format!("l{name}/{name}.cppm"),
            &format!("export module {name};\nexport int {name}() {{ return 1; }}\n"),
        );
        s.put(&format!("l{name}/robin.toml"), &format!("[library.{name}]\nsources = [\"{name}.cppm\"]\n"));
    }
    s.put("lc/c.cpp", "import a;\nint c() { return a(); }\n");
    s.put("lc/d.cpp", "import b;\nint d() { return b(); }\n");
    s.put("lc/e.cpp", "import nowhere;\n");
    s.put("lc/robin.toml", "[library.c]\nsources = [\"*.cpp\"]\n");
    let out = s.try_build(&["debug:c"]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{said}");
    for line in [
        "error: lc/c.cpp imports `a` from library `a`, which library `c` does not list; add it in lc/robin.toml: deps = [\"a\"]",
        "error: lc/d.cpp imports `b` from library `b`, which library `c` does not list; add it in lc/robin.toml: deps = [\"b\"]",
        "error: lc/e.cpp imports `nowhere`, which nothing in this build provides",
    ] {
        assert_eq!(said.lines().filter(|l| *l == line).count(), 1, "{said}");
    }
}
