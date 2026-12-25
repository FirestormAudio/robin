//! The compile commands that `robin compdb` writes for editors and other tools.
mod common;
use common::{Space, files, stderr};
use serde_json::{Value, json};
use std::process::{Command, Output};

fn compdb(s: &Space, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_robin"));
    command.args(["compdb", "-C"]).arg(&s.root).args(args).env("ROBIN_CACHE", &s.cache).output().unwrap()
}

fn entries(s: &Space) -> Vec<Value> {
    serde_json::from_str(&s.read("compile_commands.json")).unwrap()
}

fn write(s: &Space, args: &[&str]) -> Vec<Value> {
    let out = compdb(s, args);
    assert!(out.status.success(), "{}", stderr(&out));
    entries(s)
}

/// The path of an entry's file from its folder.
fn name(entry: &Value) -> &str {
    let (folder, file) = (entry["directory"].as_str().unwrap(), entry["file"].as_str().unwrap());
    file.strip_prefix(folder).map_or(file, |rest| &rest[1..])
}

/// The files of the entries. Those of GCC's builds have the standard library's modules too, which are left out here.
fn sources(all: &[Value]) -> Vec<&str> {
    let is_std = |file: &str| file.rsplit('/').next().is_some_and(|f| f.starts_with("std."));
    let mut found: Vec<&str> = all.iter().map(name).filter(|file| !common::gcc() || !is_std(file)).collect();
    found.sort();
    found
}

/// Runs an entry's command as another program would.
fn run(entry: &Value) -> Output {
    let args: Vec<&str> = entry["arguments"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    let folder = entry["directory"].as_str().unwrap();
    // On Windows, a program's path is not looked up in the folder it is to run in.
    Command::new(std::path::Path::new(folder).join(args[0])).args(&args[1..]).current_dir(folder).output().unwrap()
}

fn entry<'v>(all: &'v [Value], file: &str) -> &'v Value {
    all.iter().find(|e| name(e) == file).unwrap_or_else(|| panic!("no {file} in {:?}", sources(all)))
}

fn bmis(s: &Space) -> usize {
    files(&s.root.join(".robin/bmi")).len()
}

/// Why some tests are for Clang only: the commands of GCC's builds are for editors, which make the modules themselves.
const NO_BMIS: &str = "its compile commands name no BMIs, and `robin compdb` builds none";

/// The modules are there twice, since `app` imports them without RTTI.
const ALL: [&str; 7] = [
    "app/app.cpp",
    "app/other.cpp",
    "text/src/length.cpp",
    "text/src/text.cppm",
    "text/src/text.cppm",
    "text/src/words.cppm",
    "text/src/words.cppm",
];

#[test]
fn every_command_runs_as_written() {
    if common::only_clang(NO_BMIS) {
        return;
    }
    let s = Space::small();
    s.put("prog/main.cpp", "import std;\nint main() {}\n");
    s.put("prog/plain.c", "int plain(void) { return sizeof 'a' == sizeof(int); }\n");
    s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\", \"plain.c\"]\ndeps = [\"text\"]\n");
    s.edit("robin.toml", "flags = [\"-std=c++23\", ", "cxx_flags = [\"-std=c++23\"]\nflags = [");
    let all = write(&s, &["debug"]);
    let mut expected = ALL.to_vec();
    expected.extend(["prog/main.cpp", "prog/plain.c"]);
    expected.sort();
    assert_eq!(sources(&all), expected);
    for entry in &all {
        let out = run(entry);
        assert!(out.status.success(), "{entry:#}\n{}", stderr(&out));
        let output = entry["output"].as_str().unwrap();
        assert!(s.root.join(output).is_file(), "{output}");
    }
    // Nothing is linked or placed among the outputs.
    assert!(!s.root.join(".robin/out").exists());
    // A build then has the modules already.
    if !cfg!(windows) {
        assert!(!s.build(&["debug"]).list().iter().any(|r| r.contains(".cppm")));
    }
}

#[test]
fn a_module_has_an_entry_for_each_way_it_is_built() {
    let s = Space::small();
    let of = |all: &[Value], file: &str| -> Vec<Value> { all.iter().filter(|e| name(e) == file).cloned().collect() };
    let without_rtti = |e: &Value| e["arguments"].as_array().unwrap().iter().any(|a| a == "-fno-rtti");
    let all = write(&s, &["debug"]);
    for file in ["text/src/text.cppm", "text/src/words.cppm"] {
        let both = of(&all, file);
        // clangd takes the first, which is the module's own.
        assert_eq!(both.iter().map(without_rtti).collect::<Vec<_>>(), [false, true]);
        assert_ne!(both[0]["output"], both[1]["output"]);
    }
    // Naming the module replaces both, though no one names `app`.
    let again = write(&s, &["debug", "text/src/text.cppm"]);
    assert_eq!(sources(&again), ALL);
    assert_eq!(of(&again, "text/src/text.cppm"), of(&all, "text/src/text.cppm"));
    // With the same flags, one is enough.
    s.edit("app/robin.toml", "flags = [\"-fno-rtti\"]\n", "");
    let all = write(&s, &["debug"]);
    assert_eq!(of(&all, "text/src/text.cppm").len(), 1);
}

#[test]
fn a_source_in_a_unity_batch_has_its_own_entry() {
    let s = Space::small();
    s.edit("app/robin.toml", "[library.app]", "[library.app]\nunity = 8");
    let all = write(&s, &["debug"]);
    assert_eq!(sources(&all), ALL);
    if common::only_clang(NO_BMIS) {
        return;
    }
    let out = run(entry(&all, "app/app.cpp"));
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn naming_a_file_builds_only_the_modules_it_needs() {
    let s = Space::small();
    s.put("more/more.cppm", "export module more;\n");
    s.put("more/use.cpp", "import more;\n");
    s.put("more/robin.toml", "[library.more]\nsources = [\"*.cpp*\"]\n");
    let all = write(&s, &["debug", "app/other.cpp"]);
    assert_eq!((sources(&all), bmis(&s)), (vec!["app/other.cpp"], 0));
    if common::only_clang(NO_BMIS) {
        return;
    }
    let all = write(&s, &["debug", "more/use.cpp"]);
    assert_eq!((sources(&all), bmis(&s)), (vec!["app/other.cpp", "more/use.cpp"], 1));
    let out = run(entry(&all, "more/use.cpp"));
    assert!(out.status.success(), "{}", stderr(&out));
    // Also those that are only imported by what it imports, however far that goes.
    s.put("more/more.cppm", "export module more;\nexport import more.a;\n");
    s.put("more/a.cppm", "export module more.a;\nexport import more.b;\n");
    s.put("more/b.cppm", "export module more.b;\nexport int b();\n");
    s.put("more/use.cpp", "import more;\nint use() { return b(); }\n");
    let all = write(&s, &["debug", "more/use.cpp"]);
    let out = run(entry(&all, "more/use.cpp"));
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn other_entries_survive_when_files_are_named() {
    let s = Space::small();
    let old = json!([
        {"directory": "/elsewhere", "file": "mine.cpp", "command": "cc -c mine.cpp"},
        {"directory": s.root, "file": s.root.join("app/other.cpp"), "command": "cc -c other.cpp"},
    ]);
    s.put("compile_commands.json", &old.to_string());
    let all = write(&s, &["debug", "app/other.cpp"]);
    assert_eq!(all.len(), 2, "{all:#?}");
    assert_eq!(all[0], old[0]);
    assert!(entry(&all, "app/other.cpp")["arguments"].is_array());
    // An absolute path will do too, and another file as the output.
    let path = s.root.join("text/src/length.cpp");
    let other = s.root.join("other.json");
    let out = compdb(&s, &["debug", path.to_str().unwrap(), "--output", other.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(entries(&s), all);
    let other: Vec<Value> = serde_json::from_str(&s.read("other.json")).unwrap();
    assert_eq!(sources(&other), ["text/src/length.cpp"]);
    // Without files, it starts anew.
    assert_eq!(sources(&write(&s, &["debug"])), ALL);
    // What it cannot read stays as it is.
    s.put("compile_commands.json", "mine");
    let out = compdb(&s, &["debug", "app/other.cpp"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(s.read("compile_commands.json"), "mine");
}

#[test]
fn a_broken_module_does_not_stop_the_rest() {
    if common::only_clang(NO_BMIS) {
        return;
    }
    let s = Space::small();
    let good = write(&s, &["debug"]);
    // One module does not compile, and what is included in another file is not there.
    s.edit("text/src/text.cppm", "export int length", "export itn length");
    s.put("app/other.cpp", "#include \"missing.h\"\nint other() {\n\treturn 1;\n}\n");
    let out = compdb(&s, &["debug"]);
    assert_eq!(out.status.code(), Some(3));
    let said = stderr(&out);
    assert!(said.contains("text/src/text.cppm") && said.contains("unknown type name 'itn'"), "{said}");
    assert!(said.contains("app/other.cpp") && said.contains("missing.h"), "{said}");
    let all = entries(&s);
    assert_eq!(sources(&all), ALL);
    assert_eq!(entry(&all, "text/src/words.cppm"), entry(&good, "text/src/words.cppm"));
    assert_eq!(entry(&all, "app/other.cpp"), entry(&good, "app/other.cpp"));
    // It gets the modules that there are.
    let app = entry(&all, "app/app.cpp").to_string();
    assert!(app.contains("-fmodule-file=std=") && !app.contains("-fmodule-file=text="), "{app}");
}

#[test]
fn a_module_that_cannot_be_scanned_does_not_stop_the_rest() {
    let s = Space::small();
    s.edit("text/include/shout.h", "", "#include \"missing.h\"\n");
    let out = compdb(&s, &["debug"]);
    assert_eq!(out.status.code(), Some(3));
    let said = stderr(&out);
    assert!(said.contains("missing.h") && !said.contains("nothing in this build provides"), "{said}");
    // Nobody can tell that `text` imports `words`, and so that this is also built for `app`.
    let mut expected = ALL.to_vec();
    expected.pop();
    assert_eq!(sources(&entries(&s)), expected);

    // One that nothing provides is named.
    let s = Space::small();
    s.put("app/other.cpp", "import nowhere;\n");
    let out = compdb(&s, &["debug"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(stderr(&out).contains("app/other.cpp imports `nowhere`"), "{}", stderr(&out));
    assert_eq!(sources(&entries(&s)), ALL);
}

#[test]
fn a_file_of_no_target_is_a_mistake() {
    let s = Space::small();
    s.put("lost.cpp", "");
    let out = compdb(&s, &["debug", "lost.cpp"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("no target has the source lost.cpp"), "{}", stderr(&out));
    assert!(!s.root.join("compile_commands.json").exists());
}

#[test]
fn runs_at_once_keep_each_others_commands() {
    let s = Space::small();
    write(&s, &["debug"]);
    for _ in 0..3 {
        std::fs::remove_file(s.root.join("compile_commands.json")).unwrap();
        std::thread::scope(|scope| {
            for file in ALL {
                let s = &s;
                scope.spawn(move || {
                    let out = compdb(s, &["debug", file]);
                    assert!(out.status.success(), "{}", stderr(&out));
                });
            }
        });
        assert_eq!(sources(&entries(&s)), ALL);
    }
}

/// clice makes the modules itself, from the sources in the list and the toolchain's `std`. For `app` it needs the
/// entries that have the flags of `app`.
#[test]
#[ignore = "needs clice, whose path is in ROBIN_TEST_CLICE"]
fn clice_follows_imports() {
    let clice = std::env::var_os("ROBIN_TEST_CLICE").expect("ROBIN_TEST_CLICE is the path of clice");
    let s = Space::small();
    write(&s, &["debug"]);
    if !common::gcc() {
        std::fs::remove_dir_all(s.root.join(".robin/bmi")).unwrap();
    }
    let lint = || {
        let mut command = Command::new(&clice);
        command.args(["lint", "--workspace"]).arg(&s.root).current_dir(&s.root);
        // It keeps files there.
        command.env("HOME", s.dir.path()).env("XDG_CACHE_HOME", s.dir.path().join("clice"));
        let out = command.output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned() + &stderr(&out))
    };
    let (code, said) = lint();
    assert_eq!(code, Some(0), "{said}");
    // It would find nothing either if it had looked at nothing.
    s.put("app/other.cpp", "import text;\nimport std;\nint other() { return std::string(\"a\").nope; }\n");
    let (code, said) = lint();
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("app/other.cpp:3:") && said.contains("no member named 'nope'"), "{said}");
}
